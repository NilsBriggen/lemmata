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
/// A request line or header line longer than this is refused instead of buffered.
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
/// Concurrent loopback connections; excess ones are dropped immediately.
const MAX_CONNECTIONS: usize = 16;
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
        let connections = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        // Backpressure without an unbounded task per connection.
                        let Ok(permit) = connections.clone().try_acquire_owned() else {
                            continue;
                        };
                        let b = bridge.clone();
                        let t = srv_token.clone();
                        let p = srv_policy.clone();
                        let f = failed_auth.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let _ = handle_connection(stream, b, &t, p, f, port).await;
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
        if let Ok(bytes) = serde_json::to_vec(&desc) {
            // Stage beside the target, restrict the temp file to 0600 *before* the rename,
            // then commit: the token is never world-readable, not even briefly.
            let written = lemmata_env::fs::stage(&path, &bytes).and_then(|staged| {
                #[cfg(unix)]
                let mut staged = staged;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    staged.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                }
                staged.commit()
            });
            if written.is_ok() {
                self.descriptor_path = Some(path);
            }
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
    port: u16,
) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.split();
    let mut reader = BufReader::new(read_half);
    // One deadline for reading the whole request, so a stalled client can't hold a task.
    let deadline = tokio::time::Instant::now() + READ_TIMEOUT;

    let req_line = match timed(
        tokio::time::timeout_at(
            deadline,
            read_line_capped(&mut reader, MAX_HEADER_LINE_BYTES),
        )
        .await,
    )? {
        Some(line) => line,
        None => return Ok(()),
    };
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 || parts[0] != "POST" || parts[1] != "/mcp" {
        return write_http(&mut write_half, "404 Not Found", r#"{"error":"not found"}"#).await;
    }

    let mut content_len: usize = 0;
    let mut auth_header = String::new();
    let mut host = String::new();
    let mut content_type = String::new();
    let mut has_origin = false;
    loop {
        let Some(line) = timed(
            tokio::time::timeout_at(
                deadline,
                read_line_capped(&mut reader, MAX_HEADER_LINE_BYTES),
            )
            .await,
        )?
        else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let v = v.trim();
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("authorization") {
                auth_header = v.to_owned();
            } else if k.eq_ignore_ascii_case("host") {
                host = v.to_owned();
            } else if k.eq_ignore_ascii_case("content-type") {
                content_type = v.to_owned();
            } else if k.eq_ignore_ascii_case("origin") {
                has_origin = true;
            }
        }
    }

    // DNS-rebinding defence in depth: only a loopback Host is accepted, and browser
    // pages (which always send Origin on cross-site POSTs) are refused.
    if !host_is_loopback(&host, port) || has_origin {
        return write_http(
            &mut write_half,
            "403 Forbidden",
            "{\"error\":\"forbidden\"}",
        )
        .await;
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

    if !content_type
        .split(';')
        .next()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
    {
        return write_http(
            &mut write_half,
            "415 Unsupported Media Type",
            r#"{"error":"content-type must be application/json"}"#,
        )
        .await;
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

    match dispatch_rpc(rpc, bridge.as_ref(), &policy).await {
        Some(resp) => {
            let payload = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
            write_http(&mut write_half, "200 OK", &payload).await
        }
        // JSON-RPC notifications get no body (MCP expects 202 Accepted).
        None => write_http(&mut write_half, "202 Accepted", "").await,
    }
}

fn host_is_loopback(host: &str, port: u16) -> bool {
    let host = host.trim();
    [format!("127.0.0.1:{port}"), format!("localhost:{port}")]
        .iter()
        .any(|expected| host.eq_ignore_ascii_case(expected))
}

/// Collapses a timeout into an I/O error so the caller can just `?` it.
fn timed<T>(
    r: std::result::Result<std::io::Result<T>, tokio::time::error::Elapsed>,
) -> std::io::Result<T> {
    r.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

/// Reads one `\n`-terminated line, refusing to buffer more than `limit` bytes: a local
/// client must not be able to grow the header buffer without bound.
async fn read_line_capped<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> std::io::Result<Option<String>> {
    let mut line = String::new();
    let n = reader.take(limit as u64).read_line(&mut line).await?;
    if n == 0 {
        return Ok(None);
    }
    if n >= limit && !line.ends_with('\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "header line too long",
        ));
    }
    Ok(Some(line))
}

async fn dispatch_rpc(rpc: Value, bridge: &dyn ToolBridge, policy: &McpPolicy) -> Option<Value> {
    let has_id = rpc.get("id").is_some();
    let id = rpc.get("id").cloned().unwrap_or(Value::Null);
    let method = rpc.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = rpc.get("params").cloned().unwrap_or_else(|| json!({}));

    if !policy.enabled && method != "ping" {
        return has_id.then(|| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32001, "message": "AI is disabled for this Lemmata project." }
            })
        });
    }

    Some(match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "lemmata", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        // A notification must not be answered; with an id it is an (unusual) request.
        "notifications/initialized" => {
            if !has_id {
                return None;
            }
            json!({ "jsonrpc": "2.0", "id": id, "result": {} })
        }
        "ping" => json!({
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
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("Tool `{name}` is not allowed under the current Lemmata MCP policy.") }],
                        "isError": true
                    }
                }));
            }
            if matches!(name, "edit_file" | "create_file")
                && let Some(path) = args.get("path").and_then(|v| v.as_str())
                && crate::tools::is_sensitive_write_path(path)
                && !policy.allow_gated
            {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("Writing sensitive path `{path}` requires gated tools to be enabled.") }],
                        "isError": true
                    }
                }));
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
        other => {
            if !has_id {
                return None;
            }
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {other}") }
            })
        }
    })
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
                .header("content-type", "application/json")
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

    #[tokio::test]
    async fn notifications_get_no_body_and_browser_or_foreign_hosts_are_refused() {
        let handle = McpHandle::start(Arc::new(DummyBridge), ask_policy())
            .await
            .unwrap();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::new();
        let post = |body: Value| {
            client
                .post(&handle.url)
                .header("authorization", format!("Bearer {}", handle.token))
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&body).unwrap())
        };

        // A JSON-RPC notification must not be answered.
        let note = post(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap();
        assert_eq!(note.status(), 202);
        assert!(note.text().await.unwrap().is_empty());

        // A request still is.
        let ping = post(json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .await
            .unwrap();
        assert_eq!(ping.status(), 200);

        // Missing content-type is refused once authenticated.
        let no_type = client
            .post(&handle.url)
            .header("authorization", format!("Bearer {}", handle.token))
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(no_type.status(), 415);

        // An Origin header means a browser page: refused (DNS rebinding).
        let origin = post(json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .header("origin", "http://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(origin.status(), 403);

        // Foreign Host header: refused before the token is even looked at.
        let mut sock = TcpStream::connect(("127.0.0.1", handle.port))
            .await
            .unwrap();
        sock.write_all(b"POST /mcp HTTP/1.1\r\nHost: evil.example\r\nContent-Length: 2\r\n\r\n{}")
            .await
            .unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn published_descriptor_is_private_from_the_start() {
        use std::os::unix::fs::PermissionsExt;
        let mut handle = McpHandle::start(Arc::new(DummyBridge), ask_policy())
            .await
            .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        handle.set_external_published(cache.path(), project.path(), true);
        let entry = std::fs::read_dir(cache.path().join("mcp"))
            .unwrap()
            .flatten()
            .next()
            .expect("descriptor written");
        let mode = std::fs::metadata(entry.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "descriptor must never be world-readable"
        );
    }

    #[tokio::test]
    async fn oversized_header_lines_are_refused_not_buffered() {
        let handle = McpHandle::start(Arc::new(DummyBridge), ask_policy())
            .await
            .unwrap();
        let mut sock = TcpStream::connect(("127.0.0.1", handle.port))
            .await
            .unwrap();
        sock.write_all(b"POST /mcp HTTP/1.1\r\nX-Big: ")
            .await
            .unwrap();
        // One header line far past the cap, with no newline.
        sock.write_all(&vec![b'a'; MAX_HEADER_LINE_BYTES + 1024])
            .await
            .unwrap();
        let mut buf = Vec::new();
        let read = tokio::time::timeout(
            READ_TIMEOUT + std::time::Duration::from_secs(2),
            sock.read_to_end(&mut buf),
        )
        .await;
        assert!(
            read.is_ok(),
            "server kept buffering an oversized header line"
        );
        assert!(buf.is_empty(), "server answered an oversized header line");
    }
}
