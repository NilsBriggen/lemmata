//! The HTTP side: one method per relay route, nothing else. Binary bodies are ciphertext made
//! by [`crate::crypto`]; the key never reaches this module.

use crate::comments::EncryptedComment;
use crate::share::normalize_relay_url;
use crate::{Error, crypto};
use serde::{Deserialize, Deserializer};
use std::time::Duration;

/// The relay's cap on one encrypted PDF.
pub const MAX_BLOB_BYTES: usize = 25 * 1024 * 1024;

pub const HEADER_TTL_DAYS: &str = "X-Ttl-Days";
pub const HEADER_NONCE: &str = "X-Nonce";
pub const HEADER_PASSWORD_SALT: &str = "X-Password-Salt";

/// What `POST`/`PUT /api/v1/shares` take: the ciphertext as the body and the rest as headers.
#[derive(Debug, Clone)]
pub struct ShareUpload {
    /// AES-256-GCM output: ciphertext followed by the tag.
    pub ciphertext: Vec<u8>,
    pub nonce: [u8; 12],
    pub ttl_days: u32,
    /// base64url; set when the author chose a password.
    pub password_salt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ShareCreated {
    pub share_id: String,
    pub owner_token: String,
    pub revision: u32,
    #[serde(deserialize_with = "time_secs")]
    pub expires_at: i64,
    /// Not read by the app (it keeps the lifetime the author picked); the relay sends it.
    #[serde(default)]
    pub ttl_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ShareUpdated {
    pub revision: u32,
    #[serde(deserialize_with = "time_secs")]
    pub expires_at: i64,
    #[serde(default)]
    pub ttl_days: Option<u32>,
}

/// `GET /api/v1/shares/{id}/comments`: the relay's `{comments, next_cursor, revision, expires_at}`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct CommentPage {
    #[serde(default)]
    pub comments: Vec<EncryptedComment>,
    /// The `seq` of the last comment (a JSON integer on the live relay; text is accepted too).
    /// Pass it back as `since` to get only what came after.
    #[serde(default, alias = "next_cursor", deserialize_with = "cursor_text")]
    pub cursor: Option<String>,
    /// The share's current revision, so a caller can tell a comment is from an older draft.
    #[serde(default)]
    pub revision: Option<u32>,
    #[serde(default, deserialize_with = "opt_time_secs")]
    pub expires_at: Option<i64>,
}

#[derive(Deserialize)]
struct CrashAck {
    #[serde(default)]
    crash_id: serde_json::Value,
}

/// A cursor from a JSON integer (the relay's `seq`) or from text; `null` and "" are none.
fn cursor_text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    use serde::de::Error as _;
    match Option::<serde_json::Value>::deserialize(d)? {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(serde_json::Value::String(s)) => Ok(Some(s).filter(|s| !s.is_empty())),
        Some(_) => Err(D::Error::custom("not a cursor")),
    }
}

fn opt_time_secs<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    #[derive(Deserialize)]
    struct Secs(#[serde(deserialize_with = "time_secs")] i64);
    Ok(Option::<Secs>::deserialize(d)?.map(|s| s.0))
}

/// Unix seconds, from a number or an RFC 3339 string.
fn time_secs<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    use serde::de::Error as _;
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::Number(n) => n
            .as_i64()
            // Seconds as a float.
            .or_else(|| n.as_f64().map(|f| f as i64))
            .ok_or_else(|| D::Error::custom("not a time")),
        serde_json::Value::String(s) => s
            .parse::<i64>()
            .or_else(|_| {
                chrono::DateTime::parse_from_rfc3339(&s)
                    .map(|t| t.timestamp())
                    .map_err(|_| ())
            })
            .map_err(|()| D::Error::custom("not a time")),
        _ => Err(D::Error::custom("not a time")),
    }
}

pub struct Client {
    http: reqwest::Client,
    base: String,
}

impl Client {
    pub fn new(relay_url: &str) -> Result<Self, Error> {
        let base = normalize_relay_url(relay_url)?;
        static PROVIDER: std::sync::Once = std::sync::Once::new();
        // Err means another provider is already installed, which is fine.
        PROVIDER.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(180))
            .user_agent(concat!("Lemmata/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Error::Network(e.to_string()))?;
        Ok(Self { http, base })
    }

    #[cfg(test)]
    pub(crate) fn without_proxy(relay_url: &str) -> Self {
        let mut c = Self::new(relay_url).unwrap();
        c.http = reqwest::Client::builder().no_proxy().build().unwrap();
        c
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn share_url(&self, share_id: &str) -> Result<String, Error> {
        valid_id(share_id)?;
        Ok(self.url(&format!("/api/v1/shares/{share_id}")))
    }

    /// `POST /api/v1/crashes` with the exact text the user inspected. Returns the crash id.
    pub async fn post_crash(&self, json: &str) -> Result<String, Error> {
        let resp = self
            .http
            .post(self.url("/api/v1/crashes"))
            .header("Content-Type", "application/json")
            .body(json.to_owned())
            .send()
            .await
            .map_err(net)?;
        let ack: CrashAck = parse(resp).await?;
        Ok(match ack.crash_id {
            serde_json::Value::String(s) => s,
            serde_json::Value::Null => String::new(),
            other => other.to_string(),
        })
    }

    /// `POST /api/v1/shares`: a new share.
    pub async fn create_share(&self, upload: ShareUpload) -> Result<ShareCreated, Error> {
        check_size(&upload)?;
        let req = with_upload_headers(self.http.post(self.url("/api/v1/shares")), upload);
        parse(req.send().await.map_err(net)?).await
    }

    /// `PUT /api/v1/shares/{id}`: replaces the ciphertext in place (same link, revision + 1).
    pub async fn update_share(
        &self,
        share_id: &str,
        owner_token: &str,
        upload: ShareUpload,
    ) -> Result<ShareUpdated, Error> {
        check_size(&upload)?;
        let req = self
            .http
            .put(self.share_url(share_id)?)
            .bearer_auth(owner_token);
        parse(with_upload_headers(req, upload).send().await.map_err(net)?).await
    }

    /// `DELETE /api/v1/shares/{id}`: the relay deletes the blob and every comment at once.
    /// A share that is already gone counts as revoked.
    pub async fn delete_share(&self, share_id: &str, owner_token: &str) -> Result<(), Error> {
        let resp = self
            .http
            .delete(self.share_url(share_id)?)
            .bearer_auth(owner_token)
            .send()
            .await
            .map_err(net)?;
        match parse::<serde_json::Value>(resp).await {
            Ok(_) | Err(Error::Gone) => Ok(()),
            // An empty 204 has no JSON to parse.
            Err(Error::Protocol(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// `GET /api/v1/shares/{id}/comments?since={cursor}`: encrypted, decrypted by the caller.
    /// The relay needs no authentication for it (the ciphertext is useless without the key),
    /// so the owner token is not sent.
    pub async fn fetch_comments(
        &self,
        share_id: &str,
        since: Option<&str>,
    ) -> Result<CommentPage, Error> {
        valid_id(share_id)?;
        let mut url = url::Url::parse(&self.url(&format!("/api/v1/shares/{share_id}/comments")))
            .map_err(|e| Error::BadUrl(e.to_string()))?;
        if let Some(cursor) = since.filter(|c| !c.is_empty()) {
            url.query_pairs_mut().append_pair("since", cursor);
        }
        let resp = self.http.get(url).send().await.map_err(net)?;
        parse(resp).await
    }
}

fn with_upload_headers(req: reqwest::RequestBuilder, up: ShareUpload) -> reqwest::RequestBuilder {
    let req = req
        .header("Content-Type", "application/octet-stream")
        .header(HEADER_TTL_DAYS, up.ttl_days.to_string())
        .header(HEADER_NONCE, crypto::encode_b64(&up.nonce));
    let req = match &up.password_salt {
        Some(salt) => req.header(HEADER_PASSWORD_SALT, salt),
        None => req,
    };
    req.body(up.ciphertext)
}

fn check_size(up: &ShareUpload) -> Result<(), Error> {
    if up.ciphertext.len() > MAX_BLOB_BYTES {
        return Err(Error::TooLarge(format!(
            "The PDF is {:.1} MB; the relay takes up to 25 MB.",
            up.ciphertext.len() as f64 / (1024.0 * 1024.0)
        )));
    }
    Ok(())
}

/// A share id goes into a URL path: only what the relay itself makes (letters, digits, `-`, `_`).
fn valid_id(id: &str) -> Result<(), Error> {
    if !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Ok(())
    } else {
        Err(Error::Protocol("the share id is not valid".into()))
    }
}

fn net(e: reqwest::Error) -> Error {
    // The URL can name the server, never a key: the key is not in any URL this client builds.
    Error::Network(e.without_url().to_string())
}

async fn parse<T: for<'de> Deserialize<'de>>(resp: reqwest::Response) -> Result<T, Error> {
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(net)?;
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
        return Err(Error::Gone);
    }
    if !status.is_success() {
        let text = String::from_utf8_lossy(&bytes);
        // A JSON `{ "error": "…" }` or plain text, both kept short.
        let message = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .or_else(|| v.get("message"))
                    .and_then(|m| m.as_str().map(str::to_owned))
            })
            .unwrap_or_else(|| text.trim().chars().take(200).collect());
        return Err(Error::Http {
            status: status.as_u16(),
            message: if message.is_empty() {
                status.canonical_reason().unwrap_or("error").to_owned()
            } else {
                message
            },
        });
    }
    serde_json::from_slice(&bytes).map_err(|e| Error::Protocol(e.to_string()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::comments::{CommentBody, encrypt_comment};
    use crate::crypto::{Key, effective_key, open, random_salt, seal};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Debug, Clone, Default)]
    pub(crate) struct Seen {
        pub(crate) method: String,
        pub(crate) target: String,
        pub(crate) headers: Vec<(String, String)>,
        pub(crate) body: Vec<u8>,
    }

    impl Seen {
        pub(crate) fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    /// A relay stand-in: answers each connection with the next canned response, records requests.
    pub(crate) async fn relay(responses: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        tokio::spawn(async move {
            for (status, body) in responses {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let head_end = loop {
                    let mut chunk = [0_u8; 4096];
                    let n = s.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let mut lines = head.lines();
                let mut first = lines.next().unwrap().split(' ');
                let (method, target) = (
                    first.next().unwrap().to_owned(),
                    first.next().unwrap().to_owned(),
                );
                let headers: Vec<(String, String)> = lines
                    .filter_map(|l| l.split_once(": "))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect();
                let len = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.parse::<usize>().ok())
                    .unwrap_or(0);
                while buf.len() < head_end + len {
                    let mut chunk = [0_u8; 4096];
                    let n = s.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                }
                seen.lock().unwrap().push(Seen {
                    method,
                    target,
                    headers,
                    body: buf[head_end..head_end + len].to_vec(),
                });
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (format!("http://{addr}"), log)
    }

    pub(crate) fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn creating_a_share_sends_only_ciphertext_and_the_documented_headers() {
        rt().block_on(async {
            let (url, log) = relay(vec![(
                201,
                r#"{"share_id":"Sh4re_1","owner_token":"owner-secret","revision":1,"expires_at":1800000000,"ttl_days":14}"#.into(),
            )])
            .await;
            let key = Key::random().unwrap();
            let sealed = seal(&key, b"%PDF-1.7 the whole thesis").unwrap();
            let created = Client::without_proxy(&url)
                .create_share(ShareUpload {
                    ciphertext: sealed.ciphertext.clone(),
                    nonce: sealed.nonce,
                    ttl_days: 14,
                    password_salt: Some("c2FsdA".into()),
                })
                .await
                .unwrap();
            assert_eq!((created.share_id.as_str(), created.revision, created.expires_at), ("Sh4re_1", 1, 1_800_000_000));
            let req = log.lock().unwrap()[0].clone();
            assert_eq!((req.method.as_str(), req.target.as_str()), ("POST", "/api/v1/shares"));
            assert_eq!(req.header("content-type"), Some("application/octet-stream"));
            assert_eq!(req.header(HEADER_TTL_DAYS), Some("14"));
            assert_eq!(req.header(HEADER_PASSWORD_SALT), Some("c2FsdA"));
            let nonce = crypto::decode_b64(req.header(HEADER_NONCE).unwrap()).unwrap();
            assert_eq!(nonce, sealed.nonce);
            assert_eq!(req.body, sealed.ciphertext);
            // The server could not read it, and nothing it received contains the key.
            assert!(!String::from_utf8_lossy(&req.body).contains("thesis"));
            let everything = format!("{:?}", req);
            assert!(!everything.contains(&key.to_base64url()));
            // What was sent opens with the key the link carries.
            assert_eq!(open(&key, &nonce, &req.body).unwrap(), b"%PDF-1.7 the whole thesis");
        });
    }

    #[test]
    fn updating_keeps_the_key_and_authenticates_as_the_owner() {
        rt().block_on(async {
            let (url, log) = relay(vec![(
                200,
                r#"{"share_id":"Sh4re_1","revision":2,"expires_at":1798761600,"ttl_days":7}"#
                    .into(),
            )])
            .await;
            let key = Key::random().unwrap();
            let salt = random_salt().unwrap();
            let eff = effective_key(&key, Some(("pw", &salt)));
            let sealed = seal(&eff, b"draft 2").unwrap();
            let up = Client::without_proxy(&url)
                .update_share(
                    "Sh4re_1",
                    "owner-secret",
                    ShareUpload {
                        ciphertext: sealed.ciphertext,
                        nonce: sealed.nonce,
                        ttl_days: 7,
                        password_salt: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                up,
                ShareUpdated {
                    revision: 2,
                    expires_at: 1_798_761_600,
                    ttl_days: Some(7)
                }
            );
            let req = log.lock().unwrap()[0].clone();
            assert_eq!(
                (req.method.as_str(), req.target.as_str()),
                ("PUT", "/api/v1/shares/Sh4re_1")
            );
            assert_eq!(req.header("authorization"), Some("Bearer owner-secret"));
            assert_eq!(req.header(HEADER_TTL_DAYS), Some("7"));
        });
    }

    #[test]
    fn revoking_is_a_delete_and_an_already_gone_share_is_fine() {
        rt().block_on(async {
            let (url, log) = relay(vec![
                (204, String::new()),
                (404, r#"{"error":"no such share"}"#.into()),
            ])
            .await;
            let c = Client::without_proxy(&url);
            c.delete_share("abc", "tok").await.unwrap();
            c.delete_share("abc", "tok").await.unwrap();
            let log = log.lock().unwrap();
            assert_eq!(
                (log[0].method.as_str(), log[0].target.as_str()),
                ("DELETE", "/api/v1/shares/abc")
            );
            assert_eq!(log[0].header("authorization"), Some("Bearer tok"));
        });
    }

    #[test]
    fn comments_are_fetched_since_the_cursor_and_decrypt_locally() {
        rt().block_on(async {
            let key = Key::random().unwrap();
            let enc = encrypt_comment(
                &key,
                "c-1",
                1,
                &CommentBody {
                    author: "R".into(),
                    page: 2,
                    x: 0.25,
                    y: 0.5,
                    quote: None,
                    body: "typo".into(),
                    created_at: 1.0,
                },
            )
            .unwrap();
            let body = serde_json::json!({
                "comments": [{
                    "seq": 42, "comment_id": enc.comment_id, "revision": 1, "nonce": enc.nonce,
                    "ciphertext": enc.ciphertext, "created_at": 1_800_000_000
                }],
                "next_cursor": 42, "revision": 2, "expires_at": 1_801_000_000
            })
            .to_string();
            let (url, log) = relay(vec![(200, body)]).await;
            let c = Client::without_proxy(&url);
            let page = c.fetch_comments("abc", Some("41")).await.unwrap();
            let req = log.lock().unwrap()[0].clone();
            assert_eq!(req.target, "/api/v1/shares/abc/comments?since=41");
            // Public on the relay: no owner token goes along.
            assert_eq!(req.header("authorization"), None);
            // The relay's cursor is a JSON integer; it comes back as text to send as `since`.
            assert_eq!(page.cursor.as_deref(), Some("42"));
            assert_eq!(
                (page.revision, page.expires_at),
                (Some(2), Some(1_801_000_000))
            );
            assert_eq!(page.comments[0].seq, Some(42));
            let done = crate::comments::decrypt_all(&key, &page.comments);
            assert_eq!(done.comments[0].body, "typo");
        });
    }

    #[test]
    fn a_cursor_may_be_a_number_text_or_missing() {
        for (json, want) in [
            (r#"{"comments":[],"next_cursor":0}"#, Some("0")),
            (r#"{"comments":[],"next_cursor":42}"#, Some("42")),
            (r#"{"comments":[],"next_cursor":"42"}"#, Some("42")),
            (r#"{"comments":[],"cursor":"abc"}"#, Some("abc")),
            (r#"{"comments":[],"next_cursor":null}"#, None),
            (r#"{"comments":[]}"#, None),
        ] {
            let page: CommentPage = serde_json::from_str(json).unwrap();
            assert_eq!(page.cursor.as_deref(), want, "{json}");
        }
        assert!(serde_json::from_str::<CommentPage>(r#"{"next_cursor":[1]}"#).is_err());
    }

    #[test]
    fn a_since_that_needs_escaping_is_escaped() {
        rt().block_on(async {
            let (url, log) = relay(vec![(200, r#"{"comments":[]}"#.into())]).await;
            Client::without_proxy(&url)
                .fetch_comments("abc", Some("a b&c"))
                .await
                .unwrap();
            assert_eq!(
                log.lock().unwrap()[0].target,
                "/api/v1/shares/abc/comments?since=a+b%26c"
            );
        });
    }

    #[test]
    fn a_crash_report_is_posted_verbatim() {
        rt().block_on(async {
            let (url, log) = relay(vec![(200, r#"{"crash_id":"cr_9"}"#.into())]).await;
            let json = "{\n  \"version\": \"4.6.0\"\n}";
            let id = Client::without_proxy(&url).post_crash(json).await.unwrap();
            assert_eq!(id, "cr_9");
            let req = log.lock().unwrap()[0].clone();
            assert_eq!(
                (req.method.as_str(), req.target.as_str()),
                ("POST", "/api/v1/crashes")
            );
            assert_eq!(req.header("content-type"), Some("application/json"));
            assert_eq!(req.body, json.as_bytes());
        });
    }

    #[test]
    fn failures_say_what_happened() {
        rt().block_on(async {
            let (url, _) = relay(vec![
                (429, r#"{"error":"slow down"}"#.into()),
                (404, String::new()),
                (200, "not json".into()),
            ])
            .await;
            let c = Client::without_proxy(&url);
            let up = || ShareUpload { ciphertext: vec![1], nonce: [0; 12], ttl_days: 14, password_salt: None };
            assert!(matches!(c.create_share(up()).await, Err(Error::Http { status: 429, ref message }) if message == "slow down"));
            assert!(matches!(c.update_share("x", "t", up()).await, Err(Error::Gone)));
            assert!(matches!(c.fetch_comments("x", None).await, Err(Error::Protocol(_))));
            // Nothing is listening: a network error, not a panic.
            let dead = Client::without_proxy("http://127.0.0.1:9");
            assert!(matches!(dead.post_crash("{}").await, Err(Error::Network(_))));
        });
    }

    #[test]
    fn oversized_pdfs_and_odd_ids_never_reach_the_network() {
        rt().block_on(async {
            let c = Client::without_proxy("http://127.0.0.1:9");
            let big = ShareUpload {
                ciphertext: vec![0; MAX_BLOB_BYTES + 1],
                nonce: [0; 12],
                ttl_days: 14,
                password_salt: None,
            };
            assert!(matches!(c.create_share(big).await, Err(Error::TooLarge(_))));
            for bad in ["", "../etc", "a/b", "a?b", "a b"] {
                assert!(
                    matches!(c.delete_share(bad, "t").await, Err(Error::Protocol(_))),
                    "{bad}"
                );
            }
        });
    }

    #[test]
    fn expiry_times_may_be_numbers_or_text() {
        for (json, want) in [
            (r#"{"revision":1,"expires_at":5}"#, 5),
            (r#"{"revision":1,"expires_at":"5"}"#, 5),
            (r#"{"revision":1,"expires_at":5.0}"#, 5),
            (r#"{"revision":1,"expires_at":"1970-01-01T00:00:09Z"}"#, 9),
        ] {
            assert_eq!(
                serde_json::from_str::<ShareUpdated>(json)
                    .unwrap()
                    .expires_at,
                want,
                "{json}"
            );
        }
        assert!(
            serde_json::from_str::<ShareUpdated>(r#"{"revision":1,"expires_at":"soon"}"#).is_err()
        );
    }
}
