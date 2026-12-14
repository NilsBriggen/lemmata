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

/// Maps any spell-check language code supported by `lemmata-spell` (all 19 languages) to its
/// LanguageTool `/v2/check` language code (`WR-7`).
pub fn lt_language(spell: &str) -> Option<&'static str> {
    Some(match spell {
        "en" => "en-US",
        "en-GB" => "en-GB",
        "de" => "de-DE",
        "de-CH" => "de-CH",
        "fr" => "fr",
        "es" => "es",
        "it" => "it",
        "pt-PT" => "pt-PT",
        "pt-BR" => "pt-BR",
        "nl" => "nl",
        "pl" => "pl-PL",
        "sv" => "sv",
        "da" => "da-DK",
        "nb" => "no",
        "cs" => "cs-CZ",
        "ru" => "ru-RU",
        "uk" => "uk-UA",
        "tr" => "tr",
        "el" => "el-GR",
        _ => return None,
    })
}

fn endpoint(url: &str, path: &str) -> Result<reqwest::Url, String> {
    let raw = url.trim();
    let mut parsed = reqwest::Url::parse(raw)
        .map_err(|_| "The LanguageTool address must start with http:// or https://.".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return Err("The LanguageTool address must start with http:// or https://.".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("The LanguageTool address must not include a query string or fragment.".into());
    }
    let base_path = parsed.path().trim_end_matches('/');
    let suffix = path.trim_start_matches('/');
    let joined = if base_path.is_empty() {
        format!("/{suffix}")
    } else {
        format!("{base_path}/{suffix}")
    };
    parsed.set_path(&joined);
    Ok(parsed)
}

fn validate_languages_body(body: &str, url: &str) -> Result<(), String> {
    let parsed: serde_json::Value = serde_json::from_str(body)
        .map_err(|_| format!("{url} did not return JSON; is it a LanguageTool server?"))?;
    if parsed.is_array() {
        Ok(())
    } else {
        Err(format!(
            "{url} did not return a LanguageTool language list; is it a LanguageTool server?"
        ))
    }
}

fn unreachable(url: &str, e: &reqwest::Error) -> String {
    if e.is_timeout() {
        format!("LanguageTool at {url} took too long to answer.")
    } else {
        format!("No LanguageTool server at {url}. Start one, or change the address in Preferences.")
    }
}

/// LanguageTool's `/v2/check` accepts at most 20 000 characters per request.
const MAX_CHECK_CHARS: usize = 20_000;

/// Splits `text` into pieces of at most [`MAX_CHECK_CHARS`] bytes, preferring a
/// paragraph, then line, sentence or word break near the limit. Returns each
/// piece with its start offset in UTF-16 code units (LanguageTool's offsets).
fn chunks(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut start_u16 = 0;
    while start < text.len() {
        let remaining = &text[start..];
        if remaining.len() <= MAX_CHECK_CHARS {
            out.push((start_u16, remaining));
            break;
        }
        let mut end = start + MAX_CHECK_CHARS;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let window = &text[start..end];
        let cut = window
            .rfind("\n\n")
            .map(|i| i + 2)
            .or_else(|| window.rfind('\n').map(|i| i + 1))
            .or_else(|| window.rfind(['.', '!', '?']).map(|i| i + 1))
            // `rfind` returns the first byte of the whitespace char: step over the whole char,
            // or the cut lands inside a multi-byte space (U+00A0, U+2003, ...).
            .or_else(|| {
                window
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map(|(i, c)| i + c.len_utf8())
            })
            // No break in the second half: keep the full window rather than a tiny piece.
            .filter(|c| *c > MAX_CHECK_CHARS / 2)
            .unwrap_or(window.len());
        let piece = &text[start..start + cut];
        out.push((start_u16, piece));
        start_u16 += piece.encode_utf16().count();
        start += cut;
    }
    out
}

/// Plain http:// to another machine sends the manuscript unencrypted; warn on stderr.
fn warn_plaintext(url: &str) {
    let Ok(u) = reqwest::Url::parse(url.trim()) else {
        return;
    };
    if u.scheme() != "http" {
        return;
    }
    let Some(host) = u.host_str() else {
        return;
    };
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !loopback {
        eprintln!(
            "LanguageTool at {url} is plain http:// on another machine: your text is sent unencrypted. Use https:// or a local server."
        );
    }
}

/// Checks `text` (plain prose) in `language` (en-US, de-DE, fr, ...).
pub async fn check(url: &str, language: &str, text: &str) -> Result<Vec<Match>, String> {
    warn_plaintext(url);
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let ep = endpoint(url, "/v2/check")?;
    let mut all = Vec::new();
    for (start_u16, piece) in chunks(text) {
        let res = client()?
            .post(ep.clone())
            // Spelling is the spell checker's job.
            .form(&[
                ("text", piece),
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
        let mut matches = parse(&body)?;
        for m in &mut matches {
            m.offset += start_u16;
        }
        all.extend(matches);
    }
    Ok(all)
}

/// Ok when a LanguageTool server answers at `url` with a JSON array on `/v2/languages`.
pub async fn status(url: &str) -> Result<(), String> {
    let res = client()?
        .get(endpoint(url, "/v2/languages")?)
        .send()
        .await
        .map_err(|e| unreachable(url, &e))?;
    if !res.status().is_success() {
        return Err(format!(
            "{url} answered {}; is it a LanguageTool server?",
            res.status()
        ));
    }
    let body = read_body_limited(res, MAX_RESPONSE_BYTES).await?;
    validate_languages_body(&body, url)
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
        assert!(endpoint("ftp://localhost:8081", "/v2/check").is_err());
        assert!(endpoint("http://", "/v2/check").is_err());
        assert!(endpoint("", "/v2/check").is_err());
        // BUG-139: query strings and fragments must be rejected rather than concatenated.
        assert!(endpoint("http://localhost:8081?x=1", "/v2/check").is_err());
        assert!(endpoint("http://localhost:8081#frag", "/v2/check").is_err());
        assert_eq!(
            endpoint(" http://localhost:8081/ ", "/v2/check")
                .unwrap()
                .as_str(),
            "http://localhost:8081/v2/check"
        );
        assert_eq!(
            endpoint("https://lt.example.org/api/", "/v2/languages")
                .unwrap()
                .as_str(),
            "https://lt.example.org/api/v2/languages"
        );
    }

    #[test]
    fn maps_all_19_spell_languages() {
        let all = [
            ("en", "en-US"),
            ("en-GB", "en-GB"),
            ("de", "de-DE"),
            ("de-CH", "de-CH"),
            ("fr", "fr"),
            ("es", "es"),
            ("it", "it"),
            ("pt-PT", "pt-PT"),
            ("pt-BR", "pt-BR"),
            ("nl", "nl"),
            ("pl", "pl-PL"),
            ("sv", "sv"),
            ("da", "da-DK"),
            ("nb", "no"),
            ("cs", "cs-CZ"),
            ("ru", "ru-RU"),
            ("uk", "uk-UA"),
            ("tr", "tr"),
            ("el", "el-GR"),
        ];
        assert_eq!(all.len(), 19);
        for (spell, want) in all {
            assert_eq!(lt_language(spell), Some(want), "{spell}");
        }
        assert_eq!(lt_language("off"), None);
        assert_eq!(lt_language("zz"), None);
    }

    #[test]
    fn chunks_long_text_without_splitting_characters() {
        // Paragraphs bigger than half the limit, with a multi-byte char at the edge.
        let para = format!("{}ü. ", "wort ".repeat(3000));
        let text = format!("{para}\n\n{para}\n\n{para}");
        assert!(text.len() > 2 * MAX_CHECK_CHARS);
        let parts = chunks(&text);
        assert!(parts.len() >= 2);
        let mut rebuilt = String::new();
        let mut u16 = 0;
        for (start_u16, piece) in &parts {
            assert_eq!(*start_u16, u16, "offsets are UTF-16 code units");
            assert!(!piece.is_empty());
            assert!(piece.len() <= MAX_CHECK_CHARS);
            u16 += piece.encode_utf16().count();
            rebuilt.push_str(piece);
        }
        assert_eq!(rebuilt, text, "every byte is checked exactly once");
    }

    #[test]
    fn chunks_cuts_after_a_multibyte_space() {
        // U+00A0 is two bytes: cutting at `rfind(char::is_whitespace) + 1` landed inside it.
        let text = "wort\u{a0}".repeat(MAX_CHECK_CHARS / 2);
        assert!(text.len() > MAX_CHECK_CHARS);
        let mut rebuilt = String::new();
        let mut u16 = 0;
        for (start_u16, piece) in chunks(&text) {
            assert!(!piece.is_empty());
            assert!(piece.len() <= MAX_CHECK_CHARS);
            assert_eq!(start_u16, u16);
            u16 += piece.encode_utf16().count();
            rebuilt.push_str(piece);
        }
        assert_eq!(rebuilt, text);
    }

    #[tokio::test]
    async fn status_validates_languages_json_array() {
        // BUG-139: `/v2/languages` must return a JSON array, not HTML or an arbitrary JSON object.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let mut stream = stream.unwrap();
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut req);
                let first = String::from_utf8_lossy(&req);
                let path = first.split_whitespace().nth(1).unwrap_or("");
                let (code, body) = match path {
                    "/good/v2/languages" => (
                        "200 OK",
                        r#"[{"name":"English","code":"en","longCode":"en-US"}]"#,
                    ),
                    "/html/v2/languages" => ("200 OK", "<html><body>hello</body></html>"),
                    "/obj/v2/languages" => ("200 OK", r#"{"ok":true}"#),
                    _ => ("404 Not Found", "not found"),
                };
                let resp = format!(
                    "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
            }
        });

        assert!(status(&format!("http://{addr}/good")).await.is_ok());
        assert!(status(&format!("http://{addr}/html")).await.is_err());
        assert!(status(&format!("http://{addr}/obj")).await.is_err());
        assert!(status(&format!("http://{addr}/missing")).await.is_err());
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
