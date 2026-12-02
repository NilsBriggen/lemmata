//! Authenticated loopback HTTP MCP (Model Context Protocol) server.
//!
//! Serves JSON-RPC 2.0 over `POST /mcp` on `127.0.0.1:0` with a per-session 256-bit bearer token.
//! Used internally by local harnesses (Claude Code, ACP) and optionally by external terminal agents
//! via `lemmata mcp` when `AiSettings::external_mcp` is enabled.

use crate::config::ComposerMode;
use crate::provider::execute_with_policy;
use crate::tools::{ToolBridge, tools_for};
use crate::{Error, Result};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_FAILED_AUTH: usize = 8;
const AUTH_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
const READ_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 1 } else { 10 });

/// Dynamic policy enforced on incoming MCP `tools/list` and `tools/call` requests.
#[derive(Clone, Debug)]
pub struct McpPolicy {
    pub enabled: bool,
    pub mode: ComposerMode,
    pub trusted: bool,
    pub allow_shell: bool,
    pub allow_gated: bool,
}

/// Written to `<cache_dir>/mcp/<pid>.json` with `0600` permissions when `external_mcp` is on.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeDescriptor {
    pub pid: u32,
    pub project_root: String,
    pub port: u16,
    pub token: String,
}

pub struct McpHandle {
    pub url: String,
    pub port: u16,
    pub token: String,
    pub policy: Arc<RwLock<McpPolicy>>,
    descriptor_path: Option<PathBuf>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl McpHandle {
    /// Starts the loopback MCP server on an ephemeral port.
    pub async fn start(bridge: Arc<dyn ToolBridge>, initial_policy: McpPolicy) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| Error::Mcp(format!("Failed to bind loopback MCP server: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::Mcp(e.to_string()))?
            .port();
        let token = random_hex_256()?;
        let url = format!("http://127.0.0.1:{port}/mcp");
        let policy = Arc::new(RwLock::new(initial_policy));
        let (tx, mut rx) = oneshot::channel::<()>();

        let srv_token = token.clone();
        let srv_policy = policy.clone();
        let failed_auth = Arc::new(Mutex::new((0usize, Instant::now())));

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let b = bridge.clone();
                        let t = srv_token.clone();
                        let p = srv_policy.clone();
                        let f = failed_auth.clone();
                        tokio::spawn(async move {
                            let _ = handle_connection(stream, b, &t, p, f).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            url,
            port,
            token,
            policy,
            descriptor_path: None,
            shutdown: Some(tx),
        })
    }

    pub fn update_policy(&self, next: McpPolicy) {
        if let Ok(mut guard) = self.policy.write() {
            *guard = next;
        }
    }

    /// Advertises this live server for `lemmata mcp` CLI discovery (0600 file in cache dir),
    /// or removes the descriptor when `publish == false`.
    pub fn set_external_published(&mut self, cache_dir: &Path, project_root: &Path, publish: bool) {
        if !publish {
            if let Some(p) = self.descriptor_path.take() {
                let _ = std::fs::remove_file(p);
            }
            return;
        }
        let dir = cache_dir.join("mcp");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let canonical =
            std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
        let desc = RuntimeDescriptor {
            pid: std::process::id(),
            project_root: canonical.to_string_lossy().into_owned(),
            port: self.port,
            token: self.token.clone(),
        };
        let path = dir.join(format!("lemmata-{}-{}.json", desc.pid, self.port));
        if let Ok(bytes) = serde_json::to_vec(&desc)
            && lemmata_env::fs::write_atomic(&path, &bytes).is_ok()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            self.descriptor_path = Some(path);
        }
    }
}

impl Drop for McpHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(p) = self.descriptor_path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    bridge: Arc<dyn ToolBridge>,
    expected_token: &str,
    policy_lock: Arc<RwLock<McpPolicy>>,
    failed_auth: Arc<Mutex<(usize, Instant)>>,
) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.split();
    let mut reader = BufReader::new(read_half);
    // One deadline for reading the whole request, so a stalled client can't hold a task.
    let deadline = tokio::time::Instant::now() + READ_TIMEOUT;
    let timed = |r: std::result::Result<std::io::Result<usize>, _>| {
        r.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
    };

    let mut req_line = String::new();
    if timed(tokio::time::timeout_at(deadline, reader.read_line(&mut req_line)).await)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 || parts[0] != "POST" || parts[1] != "/mcp" {
        return write_http(&mut write_half, "404 Not Found", r#"{"error":"not found"}"#).await;
    }

    let mut content_len: usize = 0;
    let mut auth_header = String::new();
    loop {
        let mut line = String::new();
        if timed(tokio::time::timeout_at(deadline, reader.read_line(&mut line)).await)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("authorization") {
                auth_header = v.trim().to_owned();
            }
        }
    }

    let presented = auth_header
        .strip_prefix("Bearer ")
        .or_else(|| auth_header.strip_prefix("bearer "))
        .unwrap_or("");
    // The right token always gets in; failures only throttle wrong ones, per time window.
    if !ct_eq(presented.as_bytes(), expected_token.as_bytes()) {
        let locked = failed_auth.lock().is_ok_and(|mut f| {
            if f.1.elapsed() > AUTH_WINDOW {
                *f = (0, Instant::now());
            }
            f.0 += 1;
            f.0 > MAX_FAILED_AUTH
        });
        return if locked {
            write_http(
                &mut write_half,
                "403 Forbidden",
                r#"{"error":"too many auth failures, try again later"}"#,
            )
            .await
        } else {
            write_http(
                &mut write_half,
                "401 Unauthorized",
                r#"{"error":"invalid bearer token"}"#,
            )
            .await
        };
    }

    if content_len == 0 || content_len > MAX_BODY_BYTES {
        return write_http(
            &mut write_half,
            "413 Payload Too Large",
            r#"{"error":"invalid body size"}"#,
        )
        .await;
    }

    let mut body = vec![0u8; content_len];
    timed(tokio::time::timeout_at(deadline, reader.read_exact(&mut body)).await)?;

    let Ok(rpc) = serde_json::from_slice::<Value>(&body) else {
        return write_http(
            &mut write_half,
            "400 Bad Request",
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}"#,
        )
        .await;
    };

    let policy = policy_lock.read().map(|g| g.clone()).unwrap_or(McpPolicy {
        enabled: false,
        mode: ComposerMode::Ask,
        trusted: false,
        allow_shell: false,
        allow_gated: false,
    });

    let resp = dispatch_rpc(rpc, bridge.as_ref(), &policy).await;
    let payload = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
    write_http(&mut write_half, "200 OK", &payload).await
}

async fn dispatch_rpc(rpc: Value, bridge: &dyn ToolBridge, policy: &McpPolicy) -> Value {
    let id = rpc.get("id").cloned().unwrap_or(Value::Null);
    let method = rpc.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = rpc.get("params").cloned().unwrap_or_else(|| json!({}));

    if !policy.enabled && method != "ping" {
        return json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32001, "message": "AI is disabled for this Lemmata project." }
        });
    }

    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "lemmata", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        "notifications/initialized" | "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => {
            let list: Vec<Value> = tools_for(
                policy.mode,
                policy.trusted,
                policy.allow_shell,
                policy.allow_gated,
            )
            .into_iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema
                })
            })
            .collect();
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": list }
            })
        }
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !crate::tools::is_tool_allowed(
                name,
                policy.mode,
                policy.trusted,
                policy.allow_shell,
                policy.allow_gated,
            ) {
                return json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("Tool `{name}` is not allowed under the current Lemmata MCP policy.") }],
                        "isError": true
                    }
                });
            }
            if matches!(name, "edit_file" | "create_file")
                && let Some(path) = args.get("path").and_then(|v| v.as_str())
                && crate::tools::is_sensitive_write_path(path)
                && !policy.allow_gated
            {
                return json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("Writing sensitive path `{path}` requires gated tools to be enabled.") }],
                        "isError": true
                    }
                });
            }
            let call_id = format!("mcp-{id}");
            let (out, _denied) = execute_with_policy(
                bridge,
                policy.mode,
                policy.trusted,
                policy.allow_shell,
                name,
                args,
                &call_id,
            )
            .await;
            let mut content = vec![json!({ "type": "text", "text": out.text })];
            if let Some(png) = out.image_png_base64 {
                content.push(json!({
                    "type": "image",
                    "mimeType": "image/png",
                    "data": png
                }));
            }
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": content,
                    "isError": out.is_error
                }
            })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    }
}

async fn write_http<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    status: &str,
    body: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    w.write_all(resp.as_bytes()).await?;
    w.flush().await
}

fn random_hex_256() -> Result<String> {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 32];
    rng.fill(&mut bytes)
        .map_err(|_| Error::Mcp("RNG failed".into()))?;
    let mut s = String::with_capacity(64);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    Ok(s)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{BoxFuture, ToolOutput};
    use crate::types::{ApprovalDecision, ApprovalRequest};

    struct DummyBridge;
    impl ToolBridge for DummyBridge {
        fn execute(&self, name: &str, _args: Value) -> BoxFuture<'_, ToolOutput> {
            let n = name.to_owned();
            Box::pin(async move { ToolOutput::ok(format!("ran:{n}")) })
        }
        fn request_approval(&self, _req: ApprovalRequest) -> BoxFuture<'_, ApprovalDecision> {
            Box::pin(async { ApprovalDecision::Allow })
        }
    }

    #[tokio::test]
    async fn mcp_server_auth_and_tools_list() {
        let handle = McpHandle::start(
            Arc::new(DummyBridge),
            McpPolicy {
                enabled: true,
                mode: ComposerMode::Ask,
                trusted: false,
                allow_shell: false,
                allow_gated: false,
            },
        )
        .await
        .unwrap();

        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::new();

        // Missing token -> 401
        let body =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).unwrap();
        let unauth = client
            .post(&handle.url)
            .header("content-type", "application/json")
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), 401);

        // Valid token -> only read-only tools in Ask mode
        let ok_text = client
            .post(&handle.url)
            .header("authorization", format!("Bearer {}", handle.token))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let ok: Value = serde_json::from_str(&ok_text).unwrap();
        let tools = ok["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "read_file"));
        assert!(!tools.iter().any(|t| t["name"] == "edit_file"));

        // Switch to Agent + Trusted with allow_gated=false -> gated tools and sensitive writes rejected on tools/call
        handle.update_policy(McpPolicy {
            enabled: true,
            mode: ComposerMode::Agent,
            trusted: true,
            allow_shell: true,
            allow_gated: false,
        });
        let gated_body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "delete_file", "arguments": { "path": "main.tex" } }
        }))
        .unwrap();
        let gated_resp: Value = serde_json::from_str(
            &client
                .post(&handle.url)
                .header("authorization", format!("Bearer {}", handle.token))
                .header("content-type", "application/json")
                .body(gated_body)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(gated_resp["result"]["isError"], true);

        let sens_body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "edit_file", "arguments": { "path": "chapters/.LaTeXmKrC", "new_text": "system('id')" } }
        }))
        .unwrap();
        let sens_resp: Value = serde_json::from_str(
            &client
                .post(&handle.url)
                .header("authorization", format!("Bearer {}", handle.token))
                .header("content-type", "application/json")
                .body(sens_body)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(sens_resp["result"]["isError"], true);
    }

    fn ask_policy() -> McpPolicy {
        McpPolicy {
            enabled: true,
            mode: ComposerMode::Ask,
            trusted: false,
            allow_shell: false,
            allow_gated: false,
        }
    }

    #[tokio::test]
    async fn bad_tokens_never_lock_out_the_right_one() {
        let handle = McpHandle::start(Arc::new(DummyBridge), ask_policy())
            .await
            .unwrap();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::new();
        let body = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":"ping"})).unwrap();
        let send = |token: String| {
            client
                .post(&handle.url)
                .header("authorization", format!("Bearer {token}"))
                .body(body.clone())
                .send()
        };
        for _ in 0..(MAX_FAILED_AUTH + 4) {
            let status = send("wrong".into()).await.unwrap().status();
            assert!(status == 401 || status == 403, "{status}");
        }
        assert_eq!(send(handle.token.clone()).await.unwrap().status(), 200);
    }

    #[tokio::test]
    async fn stalled_requests_are_dropped() {
        let handle = McpHandle::start(Arc::new(DummyBridge), ask_policy())
            .await
            .unwrap();
        let mut sock = TcpStream::connect(("127.0.0.1", handle.port))
            .await
            .unwrap();
        sock.write_all(b"POST /mcp HTTP/1.1\r\nContent-Length: 10\r\n")
            .await
            .unwrap();
        let mut buf = Vec::new();
        let read = tokio::time::timeout(
            READ_TIMEOUT + std::time::Duration::from_secs(2),
            sock.read_to_end(&mut buf),
        )
        .await;
        assert!(read.is_ok(), "server kept a stalled connection open");
    }
}
