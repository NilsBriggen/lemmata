//! Generic Agent Client Protocol (ACP) adapter over stdio JSON-RPC 2.0.
//!
//! Works with Gemini CLI (`gemini --experimental-acp`), Codex (`codex acp`), OpenCode
//! (`opencode acp`), and custom ACP binaries. Implements ACP client callbacks
//! (`fs/read_text_file`, `fs/write_text_file`, `session/request_permission`) routed directly
//! through Lemmata's live buffers and attaches Lemmata's loopback HTTP MCP server on `session/new`.

use super::harness;
use super::{build_system_prompt, format_attachments_text};
use crate::config::ComposerMode;
use crate::tools::ToolBridge;
use crate::types::{
    ApprovalDecision, ApprovalRequest, ApprovalRisk, StreamEvent, ToolCallEntry, ToolCallStatus,
    TurnRequest,
};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

pub async fn run_acp_turn(
    req: TurnRequest,
    bridge: Arc<dyn ToolBridge>,
    tx: UnboundedSender<StreamEvent>,
    mut cancel: watch::Receiver<bool>,
) -> Result<()> {
    let bin = req
        .profile
        .binary
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("gemini");

    let mut cmd = Command::new(bin);
    lemmata_env::host(cmd.as_std_mut());
    lemmata_env::proc::isolate(cmd.as_std_mut());
    cmd.current_dir(&req.project_root);
    for a in &req.profile.args {
        cmd.arg(a);
    }
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = lemmata_env::proc::retry_executable_busy(|| cmd.spawn())
        .map_err(|e| Error::Harness(format!("Could not start ACP harness `{bin}`: {e}")))?;
    // Kills the isolated process group (or job object) on any early `?` return.
    let mut tree = harness::attach_tree_guard(&child);
    let stderr_task = child.stderr.take().map(harness::drain_stderr);

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::Harness("Failed to open ACP stdin".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Harness("Failed to open ACP stdout".into()))?;
    let mut lines = BufReader::new(stdout).lines();

    // 1. initialize
    send_rpc(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {
                        "readTextFile": true,
                        "writeTextFile": true
                    }
                },
                "clientInfo": { "name": "lemmata", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
    )
    .await?;

    let _init_resp =
        read_until_id(&mut lines, &mut stdin, &bridge, &req, &tx, &mut cancel, 1).await?;

    // 2. session/new (attaching Lemmata's authenticated loopback HTTP MCP server)
    let mut mcp_servers = Vec::new();
    if let (Some(url), Some(token)) = (&req.mcp_url, &req.mcp_token) {
        mcp_servers.push(json!({
            "name": "lemmata",
            "type": "http",
            "url": url,
            "headers": [{ "name": "Authorization", "value": format!("Bearer {token}") }]
        }));
    }
    send_rpc(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": req.project_root.to_string_lossy(),
                "mcpServers": mcp_servers
            }
        }),
    )
    .await?;

    let session_resp =
        read_until_id(&mut lines, &mut stdin, &bridge, &req, &tx, &mut cancel, 2).await?;
    let session_id = session_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap_or("default")
        .to_owned();
    let _ = tx.send(StreamEvent::HarnessSessionId(session_id.clone()));

    let mut next_id = 3u64;
    if !req.profile.model.trim().is_empty() && req.profile.model != "default" {
        send_rpc(
            &mut stdin,
            json!({
                "jsonrpc": "2.0",
                "id": next_id,
                "method": "session/set_model",
                "params": {
                    "sessionId": session_id,
                    "modelId": req.profile.model
                }
            }),
        )
        .await?;
        let _ = read_until_id(
            &mut lines,
            &mut stdin,
            &bridge,
            &req,
            &tx,
            &mut cancel,
            next_id,
        )
        .await;
        next_id += 1;
    }

    // 3. session/prompt
    let system = build_system_prompt(&req);
    let att_text = format_attachments_text(&req.attachments);
    let prompt_text = format!("{system}\n\n{att_text}\n{}", req.user_prompt);
    send_rpc(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": next_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{ "type": "text", "text": prompt_text }]
            }
        }),
    )
    .await?;

    let prompt_res = read_until_id(
        &mut lines,
        &mut stdin,
        &bridge,
        &req,
        &tx,
        &mut cancel,
        next_id,
    )
    .await;
    harness::stop(&mut child, tree.as_mut()).await;
    let tail = harness::stderr_tail(stderr_task).await;
    match prompt_res {
        Ok(_) => Ok(()),
        Err(Error::Harness(msg)) if !tail.is_empty() => {
            Err(Error::Harness(format!("{msg} (harness stderr: {tail})")))
        }
        Err(e) => Err(e),
    }
}

async fn send_rpc(stdin: &mut tokio::process::ChildStdin, msg: Value) -> Result<()> {
    let mut line = serde_json::to_string(&msg)?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

async fn read_until_id(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    stdin: &mut tokio::process::ChildStdin,
    bridge: &Arc<dyn ToolBridge>,
    req: &TurnRequest,
    tx: &UnboundedSender<StreamEvent>,
    cancel: &mut watch::Receiver<bool>,
    expect_id: u64,
) -> Result<Value> {
    loop {
        tokio::select! {
            res = cancel.changed() => {
                if harness::cancel_requested(res, cancel) {
                    return Err(Error::Cancelled);
                }
            }
            line = harness::next_line(lines) => {
                let Some(raw) = line? else {
                    return Err(Error::Harness("ACP harness closed stdout unexpectedly".into()));
                };
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                // Response to our request?
                if msg.get("method").is_none()
                    && msg.get("id").and_then(|v| v.as_u64()) == Some(expect_id)
                {
                    if let Some(err) = msg.get("error") {
                        return Err(Error::Harness(format!("ACP error: {err}")));
                    }
                    return Ok(msg);
                }
                // Incoming server -> client request or notification
                handle_acp_incoming(msg, stdin, bridge, req, tx).await?;
            }
        }
    }
}

async fn handle_acp_incoming(
    msg: Value,
    stdin: &mut tokio::process::ChildStdin,
    bridge: &Arc<dyn ToolBridge>,
    req: &TurnRequest,
    tx: &UnboundedSender<StreamEvent>,
) -> Result<()> {
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id = msg.get("id").cloned();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "session/update" => {
            if let Some(update) = params.get("update") {
                match update.get("sessionUpdate").and_then(|v| v.as_str()) {
                    Some("agent_message_chunk") => {
                        if let Some(t) = update
                            .get("content")
                            .and_then(|c| c.get("text"))
                            .and_then(|v| v.as_str())
                        {
                            let _ = tx.send(StreamEvent::TextDelta(t.to_owned()));
                        }
                    }
                    Some("agent_thought_chunk") => {
                        if let Some(t) = update
                            .get("content")
                            .and_then(|c| c.get("text"))
                            .and_then(|v| v.as_str())
                        {
                            let _ = tx.send(StreamEvent::ThinkingDelta(t.to_owned()));
                        }
                    }
                    Some("tool_call") => {
                        let cid = update
                            .get("toolCallId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_owned();
                        let title = update
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Tool call")
                            .to_owned();
                        let _ = tx.send(StreamEvent::ToolStarted(ToolCallEntry {
                            id: cid,
                            name: title.clone(),
                            summary: title,
                            args_preview: String::new(),
                            output_preview: String::new(),
                            status: ToolCallStatus::Running,
                        }));
                    }
                    Some("tool_call_update") => {
                        let cid = update
                            .get("toolCallId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_owned();
                        let status = match update.get("status").and_then(|v| v.as_str()) {
                            Some("completed") => ToolCallStatus::Done,
                            Some("failed") => ToolCallStatus::Error,
                            _ => ToolCallStatus::Running,
                        };
                        if status != ToolCallStatus::Running {
                            let _ = tx.send(StreamEvent::ToolFinished {
                                id: cid,
                                status,
                                output_preview: String::new(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        "fs/read_text_file" => {
            if let Some(req_id) = id {
                let raw_path = params.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let Some(rel) = to_rel_path(&req.project_root, raw_path) else {
                    send_rpc(
                        stdin,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32001, "message": "Path is outside the project." }
                        }),
                    )
                    .await?;
                    return Ok(());
                };
                let out = bridge.execute("read_file", json!({ "path": rel })).await;
                if out.is_error {
                    send_rpc(
                        stdin,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32000, "message": out.text }
                        }),
                    )
                    .await?;
                } else {
                    send_rpc(
                        stdin,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "content": out.text }
                        }),
                    )
                    .await?;
                }
            }
        }
        "fs/write_text_file" => {
            if let Some(req_id) = id {
                if !req.trusted || req.mode != ComposerMode::Agent {
                    send_rpc(
                        stdin,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32001, "message": "File edits are disabled in Ask mode or restricted projects." }
                        }),
                    )
                    .await?;
                } else {
                    let raw_path = params.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let content = params.get("content").and_then(|v| v.as_str()).unwrap_or("");
                    let Some(rel) = to_rel_path(&req.project_root, raw_path) else {
                        send_rpc(
                            stdin,
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": { "code": -32001, "message": "Path is outside the project." }
                            }),
                        )
                        .await?;
                        return Ok(());
                    };
                    if crate::tools::is_sensitive_write_path(&rel) {
                        let decision = bridge
                            .request_approval(ApprovalRequest {
                                id: format!("acp-write-{req_id}"),
                                tool_name: "edit_file".into(),
                                summary: format!("Write sensitive file {rel}"),
                                detail: format!("ACP harness requested writing to `{rel}`."),
                                risk: ApprovalRisk::Config,
                            })
                            .await;
                        if decision != ApprovalDecision::Allow {
                            send_rpc(
                                stdin,
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "error": { "code": -32001, "message": "User denied write to sensitive file." }
                                }),
                            )
                            .await?;
                            return Ok(());
                        }
                    }
                    let out = bridge
                        .execute("edit_file", json!({ "path": rel, "new_text": content }))
                        .await;
                    if out.is_error {
                        send_rpc(
                            stdin,
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": { "code": -32000, "message": out.text }
                            }),
                        )
                        .await?;
                    } else {
                        send_rpc(
                            stdin,
                            json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
                        )
                        .await?;
                    }
                }
            }
        }
        "session/request_permission" => {
            if let Some(req_id) = id {
                let title = params
                    .get("toolCall")
                    .and_then(|t| t.get("title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("ACP permission request");
                let decision = bridge
                    .request_approval(ApprovalRequest {
                        id: format!("acp-{req_id}"),
                        tool_name: "acp_action".into(),
                        summary: title.to_owned(),
                        detail: serde_json::to_string_pretty(&params).unwrap_or_default(),
                        risk: ApprovalRisk::Shell,
                    })
                    .await;
                let outcome = match decision {
                    ApprovalDecision::Allow => {
                        let allow_id = params
                            .get("options")
                            .and_then(|o| o.as_array())
                            .and_then(|arr| {
                                arr.iter().find(|opt| {
                                    opt.get("kind")
                                        .and_then(|k| k.as_str())
                                        .is_some_and(|k| k.contains("allow"))
                                })
                            })
                            .and_then(|opt| opt.get("optionId"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("allow_once");
                        json!({ "outcome": "selected", "optionId": allow_id })
                    }
                    ApprovalDecision::Deny => json!({ "outcome": "cancelled" }),
                };
                send_rpc(
                    stdin,
                    json!({ "jsonrpc": "2.0", "id": req_id, "result": { "outcome": outcome } }),
                )
                .await?;
            }
        }
        other => {
            // A request with an id must be answered, or the harness waits forever.
            if let Some(req_id) = id {
                send_rpc(
                    stdin,
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32601, "message": format!("Method not found: {other}") }
                    }),
                )
                .await?;
            }
        }
    }
    Ok(())
}

/// Splits a harness path as text: `(root, absolute, segments)`. The root is a drive (`C:`)
/// or a UNC share (`//server/share`); `absolute` says the path starts at one. `/` and `\`
/// both separate on every OS, and the `\\?\` verbatim prefix `canonicalize` adds is dropped,
/// so the Windows forms can be tested anywhere.
fn split_harness_path(raw: &str) -> (Option<String>, bool, Vec<String>) {
    let mut s = raw.replace('\\', "/");
    let mut forced_absolute = false;
    if let Some(rest) = s.strip_prefix("//?/") {
        forced_absolute = true;
        s = match rest.strip_prefix("UNC/") {
            Some(unc) => format!("//{unc}"),
            None => rest.to_string(),
        };
    } else if let Some(rest) = s.strip_prefix("//./") {
        forced_absolute = true;
        s = rest.to_string();
    }
    let mut root = None;
    let mut absolute = forced_absolute || s.starts_with('/');
    if s.starts_with("//") {
        // `//server/share` is one root, like `C:`.
        let mut parts = s[2..].splitn(3, '/');
        let (server, share) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if !server.is_empty() && !share.is_empty() {
            root = Some(format!("//{server}/{share}"));
            s = parts.next().unwrap_or("").to_string();
            absolute = true;
        }
    } else if s.len() >= 2 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic() {
        root = Some(s[..2].to_string());
        absolute = s[2..].starts_with('/');
        s = s[2..].to_string();
    }
    let segments = s
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .map(str::to_string)
        .collect();
    (root, absolute, segments)
}

/// Maps a path from the harness to a plain project-relative one, rejecting anything that
/// escapes the project root (the read/write callbacks run without approval).
fn to_rel_path(project_root: &Path, raw: &str) -> Option<String> {
    let (root_prefix, _, root_segments) = split_harness_path(&project_root.to_string_lossy());
    let (raw_prefix, raw_absolute, raw_segments) = split_harness_path(raw);
    // A drive with no root (`C:foo`) names something under that drive's current directory:
    // there is no root to check it against, so refuse it.
    if raw_prefix.is_some() && !raw_absolute {
        return None;
    }
    let rel: &[String] = if raw_absolute {
        match (&root_prefix, &raw_prefix) {
            // The same drive or share (case doesn't matter on Windows, and the prefix is only
            // stripped, never used to reach a file), or a rooted path without a drive, which
            // Windows reads as the current drive.
            (Some(a), Some(b)) if !a.eq_ignore_ascii_case(b) => return None,
            (None, Some(_)) => return None,
            _ => {}
        }
        let n = root_segments.len();
        let inside_root = raw_segments.len() >= n
            && raw_segments[..n]
                .iter()
                .zip(&root_segments)
                .all(|(a, b)| a.eq_ignore_ascii_case(b));
        if !inside_root {
            return None;
        }
        &raw_segments[n..]
    } else {
        &raw_segments
    };
    if rel.iter().any(|seg| seg == "..") {
        return None;
    }
    let normalized = rel.join("/");
    lemmata_env::fs::inside_rel(&normalized)?;
    Some(normalized)
}

#[cfg(test)]
mod tests {
    use super::to_rel_path;
    use std::path::Path;

    #[test]
    fn harness_paths_must_stay_inside_the_project() {
        let root = Path::new("/home/user/thesis");
        assert_eq!(
            to_rel_path(root, "/home/user/thesis/chapters/a.tex").as_deref(),
            Some("chapters/a.tex")
        );
        assert_eq!(to_rel_path(root, "./main.tex").as_deref(), Some("main.tex"));
        assert_eq!(
            to_rel_path(root, "figures/plot.pdf").as_deref(),
            Some("figures/plot.pdf")
        );
        assert_eq!(to_rel_path(root, "/etc/passwd"), None);
        assert_eq!(to_rel_path(root, "../outside.tex"), None);
        assert_eq!(to_rel_path(root, "a/../../outside.tex"), None);
        assert_eq!(to_rel_path(root, ""), None);
    }

    /// The Windows forms: `\` separators, any case, a drive and the `\\?\` verbatim prefix
    /// `canonicalize` adds. Pure text, so this runs on every OS.
    #[test]
    fn windows_harness_paths_stay_inside_the_project() {
        let root = Path::new(r"C:\Users\user\thesis");
        for raw in [
            r"C:\Users\user\thesis\chapters\a.tex",
            r"c:\users\USER\thesis\chapters\a.tex",
            r"\\?\C:\Users\user\thesis\chapters\a.tex",
            r"C:/Users/user/thesis/chapters/a.tex",
            r"\Users\user\thesis\chapters\a.tex",
        ] {
            assert_eq!(
                to_rel_path(root, raw).as_deref(),
                Some("chapters/a.tex"),
                "{raw}"
            );
        }
        for raw in [
            r"C:\Users\user\other\a.tex",
            r"D:\Users\user\thesis\a.tex",
            r"\\?\C:\Windows\system32\drivers\etc\hosts",
            r"\\?\Volume{4c1b02c1-d990-11dc-8801-0019d11a795f}\a.tex",
            r"C:chapters\a.tex", // drive-relative: no root to check
        ] {
            assert_eq!(to_rel_path(root, raw), None, "{raw}");
        }
    }

    #[test]
    fn a_verbatim_unc_root_matches_its_plain_form() {
        let root = Path::new(r"\\server\share\thesis");
        assert_eq!(
            to_rel_path(root, r"\\?\UNC\server\share\thesis\a.tex").as_deref(),
            Some("a.tex")
        );
        assert_eq!(to_rel_path(root, r"\\server\share\other\a.tex"), None);
    }
}
