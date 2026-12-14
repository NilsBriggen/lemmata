//! Opt-in `lemmata mcp` stdio bridge connecting an external terminal agent
//! (Claude Code, Codex, Gemini CLI) to a live running Lemmata window's loopback MCP server.
//!
//! Uses raw `tokio::net::TcpStream` HTTP/1.1 so `lemmata-cli` adds zero extra crate dependencies.

use anyhow::{Context, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeDescriptor {
    project_root: String,
    port: u16,
    token: String,
}

fn cache_mcp_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join("Library/Caches"));
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")));

    base.unwrap_or_else(std::env::temp_dir)
        .join("dev.briggen.lemmata")
        .join("mcp")
}

fn find_descriptor(project_dir: &Path) -> anyhow::Result<RuntimeDescriptor> {
    let target = std::fs::canonicalize(project_dir)
        .with_context(|| format!("could not resolve {}", project_dir.display()))?;
    let target_str = target.to_string_lossy();
    let dir = cache_mcp_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        bail!(
            "No running Lemmata MCP server found. Open this project in Lemmata and enable \
             'External MCP bridge (lemmata mcp)' in Preferences -> AI."
        );
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(desc) = serde_json::from_str::<RuntimeDescriptor>(&raw) else {
            continue;
        };
        if desc.project_root == target_str {
            return Ok(desc);
        }
    }
    bail!(
        "No live Lemmata window with External MCP enabled matched {}.",
        target.display()
    )
}

/// The HTTP request head and body sent to the running Lemmata MCP server. Separate from
/// [`post_mcp`] so the framing can be tested without a socket.
fn request(desc: &RuntimeDescriptor, body: &str) -> String {
    format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        desc.port,
        desc.token,
        body.len()
    )
}

async fn post_mcp(desc: &RuntimeDescriptor, body: &str) -> anyhow::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", desc.port))
        .await
        .with_context(|| {
            format!(
                "Could not connect to Lemmata MCP on 127.0.0.1:{}",
                desc.port
            )
        })?;
    let req = request(desc, body);
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let text = String::from_utf8_lossy(&raw);
    let Some((_, resp_body)) = text.split_once("\r\n\r\n") else {
        bail!("Malformed HTTP response from Lemmata MCP server");
    };
    Ok(resp_body.trim().to_owned())
}

pub async fn run(project_dir: &Path) -> anyhow::Result<()> {
    let desc = find_descriptor(project_dir)?;
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = stdin.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let reply = match post_mcp(&desc, trimmed).await {
            Ok(r) => r,
            Err(e) => {
                let id = serde_json::from_str::<serde_json::Value>(trimmed)
                    .ok()
                    .and_then(|v| v.get("id").cloned())
                    .unwrap_or(serde_json::Value::Null);
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": e.to_string() }
                })
                .to_string()
            }
        };
        stdout.write_all(reply.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The request head is well-formed HTTP: every header line has a name and a value, and the
    /// content type is the JSON one (a `...ype:` typo once slipped through untested).
    #[test]
    fn request_head_is_well_formed() {
        let desc = RuntimeDescriptor {
            project_root: "/p".into(),
            port: 4242,
            token: "tok".into(),
        };
        let req = request(&desc, "{\"id\":1}");
        let (head, body) = req.split_once("\r\n\r\n").unwrap();
        assert_eq!(body, "{\"id\":1}");
        let mut lines = head.split("\r\n");
        assert_eq!(lines.next(), Some("POST /mcp HTTP/1.1"));
        let headers: Vec<(&str, &str)> = lines.map(|l| l.split_once(": ").unwrap()).collect();
        assert!(headers.contains(&("Host", "127.0.0.1:4242")));
        assert!(headers.contains(&("Authorization", "Bearer tok")));
        assert!(headers.contains(&("Content-Type", "application/json")));
        let len = body.len().to_string();
        assert!(headers.contains(&("Content-Length", len.as_str())));
        assert!(headers.iter().all(|(name, _)| !name.is_empty()));
    }
}
