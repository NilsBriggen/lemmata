//! Native Claude Code CLI adapter (`claude -p --output-format stream-json --verbose`).
//!
//! Routes file reads/edits and LaTeX actions through Lemmata's embedded loopback MCP server
//! by passing `--mcp-config` with a per-session bearer token and disabling Claude Code's
//! raw disk file tools (`--disallowedTools Read,Edit,Write,MultiEdit,NotebookEdit`).

use super::harness;
use super::{build_system_prompt, format_attachments_text};
use crate::types::{StreamEvent, ToolCallEntry, ToolCallStatus, TurnRequest};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

pub async fn run_claude_turn(
    req: TurnRequest,
    tx: UnboundedSender<StreamEvent>,
    mut cancel: watch::Receiver<bool>,
) -> Result<()> {
    let bin = req
        .profile
        .binary
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("claude");

    let system = build_system_prompt(&req);
    let att_text = format_attachments_text(&req.attachments);
    let prompt = if att_text.is_empty() {
        req.user_prompt.clone()
    } else {
        format!("{att_text}\n{}", req.user_prompt)
    };

    // Private temp files (0600, removed on drop) for the system prompt and the MCP config
    // carrying the bearer token: never argv, which is world-readable in /proc.
    let mut _temps: Vec<PrivateTemp> = Vec::new();
    let mut cmd = Command::new(bin);
    lemmata_env::host(cmd.as_std_mut());
    lemmata_env::proc::isolate(cmd.as_std_mut());
    cmd.current_dir(&req.project_root);

    cmd.arg("-p")
        .arg("--output-format")
        .arg("stream-json")
        .arg("--verbose");

    let system_file = PrivateTemp::create("lemmata-system", "txt", system.as_bytes())?;
    cmd.arg("--append-system-prompt-file")
        .arg(system_file.path());
    _temps.push(system_file);

    if let Some(sid) = &req.harness_session_id
        && !sid.is_empty()
    {
        cmd.arg("--resume").arg(sid);
    }

    if req.profile.model != "default" && !req.profile.model.is_empty() {
        cmd.arg("--model").arg(&req.profile.model);
    }

    // Route all file reads/edits through Lemmata's live-buffer MCP server.
    let disallowed = if req.profile.allow_shell {
        "Read,Edit,Write,MultiEdit,NotebookEdit"
    } else {
        "Read,Edit,Write,MultiEdit,NotebookEdit,Bash"
    };
    cmd.arg("--disallowedTools").arg(disallowed);

    if let (Some(url), Some(token)) = (&req.mcp_url, &req.mcp_token) {
        let cfg = json!({
            "mcpServers": {
                "lemmata": {
                    "type": "http",
                    "url": url,
                    "headers": {
                        "Authorization": format!("Bearer {token}")
                    }
                }
            }
        });
        let bytes = serde_json::to_vec(&cfg)?;
        let mcp_file = PrivateTemp::create("lemmata-mcp", "json", &bytes)?;
        cmd.arg("--mcp-config").arg(mcp_file.path());
        _temps.push(mcp_file);
    }

    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = lemmata_env::proc::retry_executable_busy(|| cmd.spawn())
        .map_err(|e| Error::Harness(format!("Could not start `{bin}`: {e}")))?;
    let mut tree = harness::attach_tree_guard(&child);
    let stderr_task = child.stderr.take().map(harness::drain_stderr);

    // The prompt goes over stdin, not argv (E2BIG, /proc/<pid>/cmdline).
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(prompt.as_bytes()).await?;
        stdin.shutdown().await?;
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Harness("Failed to capture Claude Code stdout".into()))?;
    let mut lines = BufReader::new(stdout).lines();

    let result: Result<()> = loop {
        tokio::select! {
            res = cancel.changed() => {
                if harness::cancel_requested(res, &cancel) {
                    harness::stop(&mut child, tree.as_mut()).await;
                    break Err(Error::Cancelled);
                }
            }
            line = harness::next_line(&mut lines) => {
                match line {
                    Ok(Some(raw)) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(ev) = serde_json::from_str::<Value>(trimmed) {
                            handle_claude_event(&ev, &tx);
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(e) => break Err(e),
                }
            }
        }
    };

    if result.is_err() {
        harness::stop(&mut child, tree.as_mut()).await;
        return result;
    }

    let status = child.wait().await;
    if let Some(g) = tree.as_mut() {
        g.disarm();
    }
    let tail = harness::stderr_tail(stderr_task).await;
    if let Ok(st) = status
        && !st.success()
    {
        let detail = if tail.is_empty() {
            String::new()
        } else {
            format!(": {tail}")
        };
        return Err(Error::Harness(format!(
            "`{bin}` exited with status {st}{detail}"
        )));
    }
    result
}

/// A private (`0600`) temporary file that deletes itself on drop, so early returns
/// can't leave the MCP bearer token or project instructions behind.
struct PrivateTemp {
    path: PathBuf,
}

impl PrivateTemp {
    fn create(prefix: &str, ext: &str, bytes: &[u8]) -> std::io::Result<Self> {
        static N: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}.{ext}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        write_private_temp(&path, bytes)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateTemp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn handle_claude_event(ev: &Value, tx: &UnboundedSender<StreamEvent>) {
    if let Some(sid) = ev.get("session_id").and_then(|v| v.as_str()) {
        let _ = tx.send(StreamEvent::HarnessSessionId(sid.to_owned()));
    }
    match ev.get("type").and_then(|v| v.as_str()) {
        Some("assistant") => {
            if let Some(blocks) = ev
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            {
                for b in blocks {
                    match b.get("type").and_then(|v| v.as_str()) {
                        Some("text") => {
                            if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                                let _ = tx.send(StreamEvent::TextDelta(t.to_owned()));
                            }
                        }
                        Some("thinking") => {
                            if let Some(t) = b.get("thinking").and_then(|v| v.as_str()) {
                                let _ = tx.send(StreamEvent::ThinkingDelta(t.to_owned()));
                            }
                        }
                        Some("tool_use") => {
                            let id = b
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            let name = b
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_owned();
                            let input = b.get("input").cloned().unwrap_or(Value::Null);
                            let _ = tx.send(StreamEvent::ToolStarted(ToolCallEntry {
                                id,
                                summary: name.clone(),
                                name,
                                args_preview: input.to_string(),
                                output_preview: String::new(),
                                status: ToolCallStatus::Running,
                            }));
                        }
                        _ => {}
                    }
                }
            }
        }
        Some("user") => {
            if let Some(blocks) = ev
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            {
                for b in blocks {
                    if b.get("type").and_then(|v| v.as_str()) == Some("tool_result") {
                        let id = b
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_owned();
                        let is_err = b.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
                        let content = b
                            .get("content")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_owned();
                        let _ = tx.send(StreamEvent::ToolFinished {
                            id,
                            status: if is_err {
                                ToolCallStatus::Error
                            } else {
                                ToolCallStatus::Done
                            },
                            output_preview: content,
                        });
                    }
                }
            }
        }
        Some("result") => {
            if ev
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                && let Some(msg) = ev.get("result").and_then(|v| v.as_str())
            {
                let _ = tx.send(StreamEvent::Error(msg.to_owned()));
            }
        }
        _ => {}
    }
}

fn write_private_temp(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AiProfile, ComposerMode, ProviderKind};
    use crate::types::AutoContext;

    fn request(binary: PathBuf) -> TurnRequest {
        TurnRequest {
            profile: AiProfile {
                id: "t".into(),
                name: "Test".into(),
                kind: ProviderKind::ClaudeCode,
                model: "default".into(),
                base_url: None,
                binary: Some(binary.to_string_lossy().into_owned()),
                args: Vec::new(),
                env_var: None,
                allow_shell: false,
            },
            api_key: None,
            mode: ComposerMode::Ask,
            trusted: true,
            project_root: std::env::temp_dir(),
            auto_context: AutoContext::default(),
            history: Vec::new(),
            user_prompt: "SECRET_PROMPT_MARKER".into(),
            attachments: Vec::new(),
            harness_session_id: None,
            mcp_url: None,
            mcp_token: None,
        }
    }

    #[cfg(unix)]
    fn script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-claude.sh");
        // Write, flush and close before chmod: a child forked by another test thread
        // while the write handle is open inherits it, and exec of the script then
        // fails with ETXTBSY until that child execs or exits.
        let mut file = std::fs::File::create(&path).unwrap();
        use std::io::Write;
        file.write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        file.sync_all().unwrap();
        drop(file);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn prompt_travels_on_stdin_not_argv() {
        let dir = tempfile::tempdir().unwrap();
        let args_out = dir.path().join("args.txt");
        let stdin_out = dir.path().join("stdin.txt");
        let bin = script(
            dir.path(),
            &format!(
                "printf '%s\\n' \"$@\" > '{}'; cat > '{}'; echo '{{\"type\":\"result\"}}'",
                args_out.display(),
                stdin_out.display()
            ),
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        run_claude_turn(request(bin), tx, cancel).await.unwrap();

        let args = std::fs::read_to_string(args_out).unwrap();
        assert!(
            !args.contains("SECRET_PROMPT_MARKER"),
            "prompt leaked into argv: {args}"
        );
        assert!(args.contains("--append-system-prompt-file"));
        assert_eq!(
            std::fs::read_to_string(stdin_out).unwrap(),
            "SECRET_PROMPT_MARKER"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropped_cancel_sender_stops_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "sleep 30");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (cancel_tx, cancel) = watch::channel(false);
        drop(cancel_tx);
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_claude_turn(request(bin), tx, cancel),
        )
        .await
        .expect("turn spun after the cancel sender was dropped");
        assert!(matches!(res, Err(Error::Cancelled)), "{res:?}");
    }

    #[test]
    fn private_temp_files_are_removed_on_drop() {
        let t = PrivateTemp::create("lemmata-test", "tmp", b"secret").unwrap();
        let path = t.path().to_path_buf();
        assert!(path.exists());
        drop(t);
        assert!(!path.exists());
    }
}
