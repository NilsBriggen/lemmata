//! Native Claude Code CLI adapter (`claude -p --output-format stream-json --verbose`).
//!
//! Routes file reads/edits and LaTeX actions through Lemmata's embedded loopback MCP server
//! by passing `--mcp-config` with a per-session bearer token and disabling Claude Code's
//! raw disk file tools (`--disallowedTools Read,Edit,Write,MultiEdit,NotebookEdit`).

use super::{build_system_prompt, format_attachments_text};
use crate::types::{StreamEvent, ToolCallEntry, ToolCallStatus, TurnRequest};
use crate::{Error, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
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

    // Write a temporary MCP config file pointing at Lemmata's authenticated loopback MCP bridge.
    let mut _mcp_temp: Option<std::path::PathBuf> = None;
    let mut cmd = Command::new(bin);
    lemmata_env::host(cmd.as_std_mut());
    lemmata_env::proc::isolate(cmd.as_std_mut());
    cmd.current_dir(&req.project_root);

    cmd.arg("-p")
        .arg(&prompt)
        .arg("--output-format")
        .arg("stream-json")
        .arg("--verbose")
        .arg("--append-system-prompt")
        .arg(&system);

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
        let path = std::env::temp_dir().join(format!(
            "lemmata-mcp-{}-{}.json",
            std::process::id(),
            token.get(..12).unwrap_or("0")
        ));
        let bytes = serde_json::to_vec(&cfg)?;
        write_private_temp(&path, &bytes)?;
        cmd.arg("--mcp-config").arg(&path);
        _mcp_temp = Some(path);
    }

    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null());

    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Harness(format!("Could not start `{bin}`: {e}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Harness("Failed to capture Claude Code stdout".into()))?;
    let mut lines = BufReader::new(stdout).lines();

    let result: Result<()> = loop {
        tokio::select! {
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    let _ = child.kill().await;
                    break Err(Error::Cancelled);
                }
            }
            line = lines.next_line() => {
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
                    Err(e) => break Err(Error::Harness(format!("Error reading Claude Code output: {e}"))),
                }
            }
        }
    };

    if let Some(p) = _mcp_temp {
        let _ = std::fs::remove_file(p);
    }

    let status = child.wait().await;
    if result.is_ok()
        && let Ok(st) = status
        && !st.success()
    {
        return Err(Error::Harness(format!("`{bin}` exited with status {st}")));
    }
    result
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
