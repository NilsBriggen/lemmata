//! Grammar checking against a LanguageTool HTTP server. Nothing here talks to
//! any host but the URL the caller passes: the app never defaults to a public
//! server, so text leaves the machine only when the user chose an address.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// One finding. `offset` and `length` count UTF-16 code units, as LanguageTool
/// reports them, which is what JavaScript string indices use too.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Match {
    pub offset: usize,
    pub length: usize,
    pub message: String,
    pub short_message: String,
    pub replacements: Vec<String>,
    pub rule_id: String,
    pub category: String,
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    matches: Vec<Raw>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    offset: usize,
    length: usize,
    #[serde(default)]
    message: String,
    #[serde(default)]
    short_message: String,
    #[serde(default)]
    replacements: Vec<Replacement>,
    rule: Rule,
}

#[derive(Deserialize)]
struct Replacement {
    value: String,
}

#[derive(Deserialize)]
struct Rule {
    id: String,
    category: Option<Category>,
}

#[derive(Deserialize)]
struct Category {
    id: String,
}

/// Parses a `/v2/check` response body.
pub fn parse(json: &str) -> Result<Vec<Match>, String> {
    let r: Response =
        serde_json::from_str(json).map_err(|e| format!("Unexpected LanguageTool answer: {e}"))?;
    Ok(r.matches
        .into_iter()
        .map(|m| Match {
            offset: m.offset,
            length: m.length,
            message: m.message,
            short_message: m.short_message,
            replacements: m
                .replacements
                .into_iter()
                .map(|r| r.value)
                .take(5)
                .collect(),
            rule_id: m.rule.id,
            category: m.rule.category.map(|c| c.id).unwrap_or_default(),
        })
        .collect())
}

/// Converts a UTF-16 code unit offset (as LanguageTool returns) into a UTF-8 byte offset in `text`.
pub fn utf16_to_byte(text: &str, utf16_offset: usize) -> usize {
    let mut u16_pos = 0;
    for (byte_idx, ch) in text.char_indices() {
        if u16_pos >= utf16_offset {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    text.len()
}

/// Maximum response body accepted from a LanguageTool server (10 MiB).
const MAX_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// reqwest is built without a TLS crypto provider; install ring (once) so a
/// self-hosted https server works without a second crypto stack, and reuse a single client pool.
/// Caches only `Ok(reqwest::Client)` so a transient build error is never latched.
fn client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let built = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    Ok(CLIENT.get_or_init(|| built))
}

async fn read_body_limited(mut res: reqwest::Response, limit: usize) -> Result<String, String> {
    if res.content_length().is_some_and(|n| n > limit as u64) {
        return Err(format!(
            "LanguageTool's response exceeded {} MB.",
            limit >> 20
        ));
    }
    let cap = res
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map_or(0, |n| n.min(limit).min(64 * 1024));
    let mut buf = Vec::with_capacity(cap);
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(format!(
                "LanguageTool's response exceeded {} MB.",
                limit >> 20
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn endpoint(url: &str, path: &str) -> Result<String, String> {
    let base = url.trim().trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err("The LanguageTool address must start with http:// or https://.".into());
    }
    Ok(format!("{base}{path}"))
}

fn unreachable(url: &str, e: &reqwest::Error) -> String {
    if e.is_timeout() {
        format!("LanguageTool at {url} took too long to answer.")
    } else {
        format!("No LanguageTool server at {url}. Start one, or change the address in Preferences.")
    }
}

/// Checks `text` (plain prose) in `language` (en-US, de-DE, fr, ...).
pub async fn check(url: &str, language: &str, text: &str) -> Result<Vec<Match>, String> {
    let res = client()?
        .post(endpoint(url, "/v2/check")?)
        // Spelling is the spell checker's job.
        .form(&[
            ("text", text),
            ("language", language),
            ("disabledCategories", "TYPOS"),
        ])
        .send()
        .await
        .map_err(|e| unreachable(url, &e))?;
    let status = res.status();
    let body = read_body_limited(res, MAX_RESPONSE_BYTES).await?;
    if !status.is_success() {
        let detail = body.lines().next().unwrap_or("").trim();
        return Err(format!("LanguageTool answered {status}: {detail}"));
    }
    parse(&body)
}

/// Ok when a LanguageTool server answers at `url`.
pub async fn status(url: &str) -> Result<(), String> {
    let res = client()?
        .get(endpoint(url, "/v2/languages")?)
        .send()
        .await
        .map_err(|e| unreachable(url, &e))?;
    if res.status().is_success() {
        Ok(())
    } else {
        Err(format!(
            "{url} answered {}; is it a LanguageTool server?",
            res.status()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../tests/sample.json");

    #[test]
    fn parses_matches() {
        let m = parse(SAMPLE).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].offset, 3);
        assert_eq!(m[0].length, 5);
        assert_eq!(m[0].rule_id, "EN_A_VS_AN");
        assert_eq!(m[0].category, "GRAMMAR");
        assert_eq!(m[0].short_message, "Wrong article");
        assert_eq!(m[0].replacements, ["an"]);
        // At most five replacements, no short message is fine.
        assert_eq!(m[1].replacements.len(), 5);
        assert_eq!(m[1].short_message, "");
    }

    #[test]
    fn rejects_garbage_and_bad_urls() {
        assert!(parse("<html>").is_err());
        assert!(endpoint("localhost:8081", "/v2/check").is_err());
        assert_eq!(
            endpoint(" http://localhost:8081/ ", "/v2/check").unwrap(),
            "http://localhost:8081/v2/check"
        );
    }

    #[tokio::test]
    async fn reports_missing_server() {
        // Port 1 is never a LanguageTool server.
        let e = status("http://127.0.0.1:1").await.unwrap_err();
        assert!(
            e.starts_with("No LanguageTool server at http://127.0.0.1:1."),
            "{e}"
        );
    }

    #[tokio::test]
    async fn client_is_cached_and_read_body_limited_enforces_cap() {
        // BUG-099: client is cached once without latching Err, and oversized bodies are rejected.
        let c1 = client().unwrap();
        let c2 = client().unwrap();
        assert!(std::ptr::eq(c1, c2));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut req);
                let first = String::from_utf8_lossy(&req);
                let path = first.split_whitespace().nth(1).unwrap_or("");
                if path == "/ok" {
                    let resp = "HTTP/1.1 200 OK\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"matches\":[]}";
                    let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                } else {
                    let chunk = "x".repeat(80);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{chunk}\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
                        chunk.len(),
                        chunk.len()
                    );
                    let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                }
            }
        });

        let c = reqwest::Client::builder().no_proxy().build().unwrap();
        let ok = c.get(format!("http://{addr}/ok")).send().await.unwrap();
        assert_eq!(
            read_body_limited(ok, 100).await.unwrap(),
            "{\"matches\":[]}"
        );

        let big = c.get(format!("http://{addr}/big")).send().await.unwrap();
        let err = read_body_limited(big, 100).await.unwrap_err();
        assert!(err.contains("exceeded"), "{err}");
    }
}
