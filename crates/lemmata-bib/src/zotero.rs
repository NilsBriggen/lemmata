//! Zotero through the Better BibTeX plugin's local server (127.0.0.1:23119).
//! Nothing leaves the computer.

use crate::{BodyError, Error, MAX_RESPONSE_BYTES, read_body_limited};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

const BASE: &str = "http://127.0.0.1:23119/better-bibtex";

/// Shared localhost HTTP client for Zotero/BBT (bypasses system proxies).
/// Caches only `Ok(reqwest::Client)` so a build failure is never latched.
fn client() -> Result<&'static reqwest::Client, Error> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = crate::client_builder()
        .no_proxy()
        .build()
        .map_err(|e| Error(e.to_string()))?;
    Ok(CLIENT.get_or_init(|| built))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Ready,
    /// Zotero is running but Better BibTeX is still starting.
    Starting,
    /// Zotero isn't running, or Better BibTeX isn't installed.
    Unavailable,
}

pub async fn status() -> Status {
    status_at(BASE).await
}

async fn status_at(base: &str) -> Status {
    let Ok(c) = client() else {
        return Status::Unavailable;
    };
    match c
        .get(format!("{base}/cayw?probe=true"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match read_body_limited(r, MAX_RESPONSE_BYTES).await {
            Ok(bytes) => match String::from_utf8_lossy(&bytes).trim() {
                "ready" => Status::Ready,
                _ => Status::Starting,
            },
            Err(_) => Status::Unavailable,
        },
        Ok(_) | Err(_) => Status::Unavailable,
    }
}

static CITE_KEYS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^}]*)\}").unwrap());

/// Opens Zotero's citation picker and waits for the user's choice.
/// Returns the chosen citation keys (empty if they cancelled).
pub async fn pick() -> Result<Vec<String>, Error> {
    pick_at(BASE).await
}

async fn pick_at(base: &str) -> Result<Vec<String>, Error> {
    let res = client()?
        .get(format!("{base}/cayw?format=latex&command=cite"))
        .timeout(Duration::from_secs(600))
        .send()
        .await
        .map_err(|_| Error("Zotero isn't running, or Better BibTeX isn't installed.".into()))?;
    if !res.status().is_success() {
        return Err(Error(format!(
            "Zotero answered {} — make sure Better BibTeX is installed and running.",
            res.status()
        )));
    }
    let bytes = read_body_limited(res, MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| match e {
            BodyError::TooLarge(limit) => {
                Error(format!("Zotero's response exceeded {} MB.", limit >> 20))
            }
            BodyError::Transport(err) => Error(err.to_string()),
        })?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(parse_keys(&text))
}

pub fn parse_keys(cite: &str) -> Vec<String> {
    CITE_KEYS
        .captures_iter(cite)
        .flat_map(|c| {
            c[1].split(',')
                .map(|k| k.trim().to_string())
                .collect::<Vec<_>>()
        })
        .filter(|k| !k.is_empty())
        .collect()
}

/// BibLaTeX for the given keys, exported by Better BibTeX. Keys Zotero
/// doesn't know are returned in the second list.
pub async fn export(keys: &[String]) -> Result<(String, Vec<String>), Error> {
    export_for(keys, lemmata_project::Bib::Biber).await
}

/// Exports the given keys from Zotero using Better BibLaTeX (for `Bib::Biber` or `Bib::Auto`) or
/// Better BibTeX (for `Bib::Bibtex`). Callers with a [`lemmata_project::Project`] can resolve
/// `Bib::Auto` via [`lemmata_project::detect_bib_style`] first. Keys Zotero doesn't know are
/// returned in the second list.
pub async fn export_for(
    keys: &[String],
    bib: lemmata_project::Bib,
) -> Result<(String, Vec<String>), Error> {
    let translator = match bib {
        lemmata_project::Bib::Bibtex => "Better BibTeX",
        lemmata_project::Bib::Biber | lemmata_project::Bib::Auto => "Better BibLaTeX",
    };
    let c = client()?;
    let offline = || Error("Zotero isn't running, or Better BibTeX isn't installed.".into());
    let slow = || Error("Zotero took too long to answer. Try again in a moment.".into());
    // Zotero couldn't be reached at all, took too long, or answered with an error.
    enum Fail {
        Offline,
        Slow,
        Answered,
    }
    let call = |keys: Vec<String>| async move {
        let body = serde_json::json!({
            "jsonrpc": "2.0", "method": "item.export", "id": 1,
            "params": [keys, translator]
        });
        let raw = c
            .post(format!("{BASE}/json-rpc"))
            .timeout(Duration::from_secs(30))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    Fail::Slow
                } else {
                    Fail::Offline
                }
            })?;
        if !raw.status().is_success() {
            return Err(Fail::Answered);
        }
        let bytes = read_body_limited(raw, MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| match e {
                BodyError::Transport(err) if err.is_timeout() => Fail::Slow,
                BodyError::TooLarge(_) | BodyError::Transport(_) => Fail::Answered,
            })?;
        let res: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| Fail::Answered)?;
        match res.get("result") {
            // Older Better BibTeX versions answer [status, format, text].
            Some(serde_json::Value::Array(a)) => {
                Ok(a.last().and_then(|v| v.as_str()).unwrap_or("").to_string())
            }
            Some(v) => Ok(v.as_str().unwrap_or("").to_string()),
            None => Err(Fail::Answered),
        }
    };
    // One call for everything; if a key is unknown, fall back to one by one.
    match call(keys.to_vec()).await {
        Ok(all) => return Ok((all, Vec::new())),
        // Unreachable: every key would come back "unknown", and zotero.bib be emptied.
        Err(Fail::Offline) => return Err(offline()),
        Err(Fail::Slow) => return Err(slow()),
        Err(Fail::Answered) => {}
    }
    let mut text = String::new();
    let mut missing = Vec::new();
    for k in keys {
        match call(vec![k.clone()]).await {
            Ok(t) => {
                text.push_str(t.trim_end());
                text.push_str("\n\n");
            }
            Err(Fail::Offline) => return Err(offline()),
            Err(Fail::Slow) => return Err(slow()),
            Err(Fail::Answered) => missing.push(k.clone()),
        }
    }
    Ok((text, missing))
}

/// A collection inside a Zotero user or group library returned by Better BibTeX.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoteroCollection {
    pub library_id: u64,
    pub key: String,
    pub name: String,
    pub parent_key: Option<String>,
}

impl ZoteroCollection {
    /// Hierarchical display path within the same library (e.g. `"Papers / ML / 2025"`),
    /// guarding against missing parents or parent cycles.
    pub fn display_path(&self, all: &[ZoteroCollection]) -> String {
        let mut parts = vec![self.name.as_str()];
        let mut visited = HashSet::new();
        visited.insert(self.key.as_str());
        let mut cur = self.parent_key.as_deref();
        while let Some(pk) = cur {
            if !visited.insert(pk) {
                break;
            }
            let Some(parent) = all
                .iter()
                .find(|c| c.library_id == self.library_id && c.key == pk)
            else {
                break;
            };
            parts.push(parent.name.as_str());
            cur = parent.parent_key.as_deref();
        }
        parts.reverse();
        parts.join(" / ")
    }
}

/// Validates a Zotero collection key (`[A-Za-z0-9_-]+`) to prevent URL/path traversal.
pub fn valid_collection_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Lists all Zotero collections via Better BibTeX's JSON-RPC `user.groups` endpoint.
pub async fn collections() -> Result<Vec<ZoteroCollection>, Error> {
    collections_at(BASE).await
}

async fn collections_at(base: &str) -> Result<Vec<ZoteroCollection>, Error> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "user.groups",
        "params": [true],
        "id": 1
    });
    let res = client()?
        .post(format!("{base}/json-rpc"))
        .timeout(Duration::from_secs(15))
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                Error("Zotero took too long to answer. Try again in a moment.".into())
            } else {
                Error("Zotero isn't running, or Better BibTeX isn't installed.".into())
            }
        })?;
    if !res.status().is_success() {
        return Err(Error(format!(
            "Zotero answered {} — make sure Better BibTeX is installed and running.",
            res.status()
        )));
    }
    let bytes = read_body_limited(res, MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| match e {
            BodyError::TooLarge(limit) => {
                Error(format!("Zotero's response exceeded {} MB.", limit >> 20))
            }
            BodyError::Transport(err) if err.is_timeout() => {
                Error("Zotero took too long to answer. Try again in a moment.".into())
            }
            BodyError::Transport(err) => Error(err.to_string()),
        })?;
    let text = String::from_utf8_lossy(&bytes);
    parse_collections(&text)
}

/// Exports a Zotero collection as BibLaTeX or BibTeX via Better BibTeX's pull-export endpoint.
pub async fn export_collection(
    library_id: u64,
    collection_key: &str,
    style: lemmata_project::BibStyle,
) -> Result<String, Error> {
    export_collection_at(BASE, library_id, collection_key, style).await
}

async fn export_collection_at(
    base: &str,
    library_id: u64,
    collection_key: &str,
    style: lemmata_project::BibStyle,
) -> Result<String, Error> {
    if !valid_collection_key(collection_key) {
        return Err(Error(format!(
            "Invalid Zotero collection key: {collection_key}"
        )));
    }
    let ext = match style {
        lemmata_project::BibStyle::Biblatex => "biblatex",
        lemmata_project::BibStyle::Bibtex => "bibtex",
    };
    let url = format!("{base}/export/collection?/{library_id}/{collection_key}.{ext}");
    let res = client()?
        .get(url)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                Error("Zotero took too long to answer. Try again in a moment.".into())
            } else {
                Error("Zotero isn't running, or Better BibTeX isn't installed.".into())
            }
        })?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(Error(
            "Zotero couldn't find that collection (404). Make sure it still exists in Zotero."
                .into(),
        ));
    }
    if !res.status().is_success() {
        return Err(Error(format!(
            "Zotero answered {} — make sure Better BibTeX is installed and running.",
            res.status()
        )));
    }
    let bytes = read_body_limited(res, MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| match e {
            BodyError::TooLarge(limit) => {
                Error(format!("Zotero's response exceeded {} MB.", limit >> 20))
            }
            BodyError::Transport(err) if err.is_timeout() => {
                Error("Zotero took too long to answer. Try again in a moment.".into())
            }
            BodyError::Transport(err) => Error(err.to_string()),
        })?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Defensively parses Better BibTeX 6 and 7 `user.groups(true)` JSON-RPC responses into a flat
/// list of [`ZoteroCollection`] records (handling array or URI-keyed object maps, nested or flat
/// collection trees, string/URI parent references, and numeric or string library IDs).
pub fn parse_collections(json: &str) -> Result<Vec<ZoteroCollection>, Error> {
    let val: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| Error(format!("Zotero sent an unexpected response: {e}")))?;
    if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
        let msg = err
            .get("message")
            .and_then(|m| m.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown JSON-RPC error");
        return Err(Error(format!("Zotero returned an error: {msg}")));
    }
    let Some(result) = val.get("result").filter(|v| !v.is_null()) else {
        return Err(Error(
            "Zotero returned an unexpected response without a result.".into(),
        ));
    };

    let mut state = CollectionParseState::default();
    match result {
        serde_json::Value::Array(libs) => {
            for lib in libs {
                collect_library(lib, None, &mut state);
            }
        }
        serde_json::Value::Object(libs) => {
            for (k, lib) in libs {
                collect_library(lib, Some(k.as_str()), &mut state);
            }
        }
        _ => {
            return Err(Error(
                "Zotero returned an unexpected collection list format.".into(),
            ));
        }
    }

    for col in &mut state.out {
        if col.parent_key.is_none()
            && let Some(parent) = state.child_parents.get(&(col.library_id, col.key.clone()))
            && parent != &col.key
        {
            col.parent_key = Some(parent.clone());
        }
    }
    Ok(state.out)
}

#[derive(Default)]
struct CollectionParseState {
    out: Vec<ZoteroCollection>,
    index: HashMap<(u64, String), usize>,
    child_parents: HashMap<(u64, String), String>,
}

fn parse_u64_field(v: &serde_json::Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn extract_key_ref(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if valid_collection_key(trimmed) {
        return Some(trimmed.to_string());
    }
    if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        && let Some((_, tail)) = trimmed.rsplit_once("/collections/")
        && valid_collection_key(tail)
    {
        return Some(tail.to_string());
    }
    None
}

fn collect_library(
    lib: &serde_json::Value,
    fallback_id: Option<&str>,
    state: &mut CollectionParseState,
) {
    let Some(obj) = lib.as_object() else {
        return;
    };
    let library_id = obj
        .get("id")
        .and_then(parse_u64_field)
        .or_else(|| obj.get("libraryID").and_then(parse_u64_field))
        .or_else(|| obj.get("library_id").and_then(parse_u64_field))
        .or_else(|| fallback_id.and_then(|s| s.trim().parse::<u64>().ok()));
    let Some(library_id) = library_id else {
        return;
    };
    let Some(cols) = obj.get("collections") else {
        return;
    };
    match cols {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_item(library_id, item, None, None, state, 0);
            }
        }
        serde_json::Value::Object(map) => {
            for (k, item) in map {
                collect_item(library_id, item, Some(k.as_str()), None, state, 0);
            }
        }
        _ => {}
    }
}

fn collect_item(
    library_id: u64,
    item: &serde_json::Value,
    fallback_key: Option<&str>,
    inherited_parent: Option<&str>,
    state: &mut CollectionParseState,
    depth: usize,
) {
    const MAX_DEPTH: usize = 64;
    if depth > MAX_DEPTH {
        return;
    }
    let Some(obj) = item.as_object() else {
        return;
    };
    let key = obj
        .get("key")
        .and_then(|v| v.as_str())
        .and_then(extract_key_ref)
        .or_else(|| {
            obj.get("collectionKey")
                .and_then(|v| v.as_str())
                .and_then(extract_key_ref)
        })
        .or_else(|| {
            obj.get("id")
                .and_then(|v| v.as_str())
                .and_then(extract_key_ref)
        })
        .or_else(|| fallback_key.and_then(extract_key_ref));
    let Some(key) = key else {
        return;
    };

    let explicit_name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let name = match explicit_name {
        Some(n) => n.to_string(),
        None if obj.contains_key("key") || obj.contains_key("collectionKey") => key.clone(),
        None => return,
    };

    let explicit_parent = ["parent", "parentCollection", "parent_key", "parentKey"]
        .iter()
        .find_map(|field| {
            obj.get(*field)
                .and_then(|v| v.as_str())
                .and_then(extract_key_ref)
        })
        .filter(|p| p != &key);
    let parent_key =
        explicit_parent.or_else(|| inherited_parent.filter(|p| *p != key).map(str::to_string));

    let id_key = (library_id, key.clone());
    if let Some(&idx) = state.index.get(&id_key) {
        if state.out[idx].parent_key.is_none() && parent_key.is_some() {
            state.out[idx].parent_key = parent_key;
        }
        if state.out[idx].name == state.out[idx].key && name != key {
            state.out[idx].name = name;
        }
    } else {
        let idx = state.out.len();
        state.out.push(ZoteroCollection {
            library_id,
            key: key.clone(),
            name,
            parent_key,
        });
        state.index.insert(id_key, idx);
    }

    if let Some(children) = obj.get("collections") {
        match children {
            serde_json::Value::Array(items) => {
                for child in items {
                    if let Some(child_ref) = child.as_str() {
                        if let Some(child_key) = extract_key_ref(child_ref)
                            && child_key != key
                        {
                            state
                                .child_parents
                                .entry((library_id, child_key))
                                .or_insert_with(|| key.clone());
                        }
                    } else {
                        collect_item(library_id, child, None, Some(&key), state, depth + 1);
                    }
                }
            }
            serde_json::Value::Object(map) => {
                for (ck, child) in map {
                    collect_item(
                        library_id,
                        child,
                        Some(ck.as_str()),
                        Some(&key),
                        state,
                        depth + 1,
                    );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    /// With Zotero closed the export used to report every key "unknown" and succeed, so the
    /// sync emptied zotero.bib. It fails instead.
    #[tokio::test]
    async fn an_unreachable_zotero_is_an_error_not_an_empty_export() {
        if std::net::TcpStream::connect("127.0.0.1:23119").is_ok() {
            return; // Zotero runs on this computer
        }
        let e = super::export(&["a".to_string(), "b".to_string()])
            .await
            .unwrap_err();
        assert!(e.0.contains("isn't running"), "{}", e.0);
    }

    #[test]
    fn parses_cayw_output() {
        assert_eq!(
            super::parse_keys("\\cite{knuth1984, lamport1994}"),
            ["knuth1984", "lamport1994"]
        );
        assert!(super::parse_keys("").is_empty());
    }

    #[tokio::test]
    async fn status_and_pick_check_http_2xx() {
        // BUG-055: non-2xx responses (e.g. Zotero without Better BibTeX returning 404) must report
        // `Status::Unavailable` in `status` and `Err` in `pick` rather than parsing error bodies.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let responses = [
            ("200 OK", "ready"),
            ("200 OK", "starting"),
            ("404 Not Found", "No endpoint for /better-bibtex/cayw"),
            ("500 Internal Server Error", "boom"),
            ("200 OK", "\\cite{knuth1984, lamport1994}"),
            ("404 Not Found", "error {not_a_key}"),
            ("503 Service Unavailable", "loading {still_not_a_key}"),
        ];
        std::thread::spawn(move || {
            for (code, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut req);
                let resp = format!(
                    "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
            }
        });

        let base = format!("http://{addr}/better-bibtex");
        assert_eq!(super::status_at(&base).await, super::Status::Ready);
        assert_eq!(super::status_at(&base).await, super::Status::Starting);
        assert_eq!(super::status_at(&base).await, super::Status::Unavailable);
        assert_eq!(super::status_at(&base).await, super::Status::Unavailable);

        assert_eq!(
            super::pick_at(&base).await.unwrap(),
            ["knuth1984", "lamport1994"]
        );
        assert!(super::pick_at(&base).await.is_err());
        assert!(super::pick_at(&base).await.is_err());
    }

    #[test]
    fn parses_bbt7_flat_and_nested_collections() {
        let json = r#"{
            "jsonrpc": "2.0",
            "id": 1,
            "result": [
                {
                    "id": 1,
                    "name": "My Library",
                    "collections": [
                        {
                            "key": "ROOT0001",
                            "name": "Papers",
                            "parent": false,
                            "collections": ["CHILD002"]
                        },
                        {
                            "key": "CHILD002",
                            "name": "ML",
                            "parent": "ROOT0001",
                            "collections": [
                                {
                                    "key": "LEAF0003",
                                    "name": "2025"
                                }
                            ]
                        }
                    ]
                },
                {
                    "id": 42,
                    "name": "Lab Group",
                    "collections": [
                        {
                            "key": "ROOT0001",
                            "name": "Shared",
                            "parent": null
                        }
                    ]
                }
            ]
        }"#;
        let cols = super::parse_collections(json).unwrap();
        assert_eq!(
            cols,
            vec![
                super::ZoteroCollection {
                    library_id: 1,
                    key: "ROOT0001".into(),
                    name: "Papers".into(),
                    parent_key: None,
                },
                super::ZoteroCollection {
                    library_id: 1,
                    key: "CHILD002".into(),
                    name: "ML".into(),
                    parent_key: Some("ROOT0001".into()),
                },
                super::ZoteroCollection {
                    library_id: 1,
                    key: "LEAF0003".into(),
                    name: "2025".into(),
                    parent_key: Some("CHILD002".into()),
                },
                super::ZoteroCollection {
                    library_id: 42,
                    key: "ROOT0001".into(),
                    name: "Shared".into(),
                    parent_key: None,
                },
            ]
        );
        assert_eq!(cols[0].display_path(&cols), "Papers");
        assert_eq!(cols[1].display_path(&cols), "Papers / ML");
        assert_eq!(cols[2].display_path(&cols), "Papers / ML / 2025");
        // Same key in another library stays isolated.
        assert_eq!(cols[3].display_path(&cols), "Shared");
    }

    #[test]
    fn parses_bbt6_uri_map_and_inferred_parents() {
        let json = r#"{
            "jsonrpc": "2.0",
            "id": 1,
            "result": [
                {
                    "id": "2",
                    "name": "Group",
                    "collections": {
                        "http://zotero.org/groups/2/collections/AAA111": {
                            "name": "Top",
                            "parent": false,
                            "collections": ["http://zotero.org/groups/2/collections/BBB222"]
                        },
                        "http://zotero.org/groups/2/collections/BBB222": {
                            "key": "BBB222",
                            "name": "Inferred Child"
                        },
                        "http://zotero.org/groups/2/collections/CCC333": {
                            "key": "CCC333",
                            "name": "Explicit URI Parent",
                            "parentCollection": "http://zotero.org/groups/2/collections/AAA111"
                        },
                        "http://zotero.org/groups/2/collections/../evil": {
                            "name": "Ignored Traversal"
                        }
                    }
                }
            ]
        }"#;
        let cols = super::parse_collections(json).unwrap();
        assert_eq!(
            cols,
            vec![
                super::ZoteroCollection {
                    library_id: 2,
                    key: "AAA111".into(),
                    name: "Top".into(),
                    parent_key: None,
                },
                super::ZoteroCollection {
                    library_id: 2,
                    key: "BBB222".into(),
                    name: "Inferred Child".into(),
                    parent_key: Some("AAA111".into()),
                },
                super::ZoteroCollection {
                    library_id: 2,
                    key: "CCC333".into(),
                    name: "Explicit URI Parent".into(),
                    parent_key: Some("AAA111".into()),
                },
            ]
        );
    }

    #[test]
    fn parse_collections_handles_errors_and_cycles() {
        let err = super::parse_collections(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"Method not found"}}"#,
        )
        .unwrap_err();
        assert!(err.0.contains("Method not found"), "{}", err.0);
        assert!(super::parse_collections(r#"{"jsonrpc":"2.0","id":1}"#).is_err());
        assert!(super::parse_collections("not json").is_err());

        // Cyclic parent_key in display_path terminates cleanly.
        let cyclic = vec![
            super::ZoteroCollection {
                library_id: 1,
                key: "A".into(),
                name: "Alpha".into(),
                parent_key: Some("B".into()),
            },
            super::ZoteroCollection {
                library_id: 1,
                key: "B".into(),
                name: "Beta".into(),
                parent_key: Some("A".into()),
            },
        ];
        assert_eq!(cyclic[0].display_path(&cyclic), "Beta / Alpha");
    }

    #[test]
    fn validates_collection_keys_against_traversal() {
        assert!(super::valid_collection_key("ABCD1234"));
        assert!(super::valid_collection_key("col_1-a"));
        assert!(!super::valid_collection_key(""));
        assert!(!super::valid_collection_key(".."));
        assert!(!super::valid_collection_key("../secret"));
        assert!(!super::valid_collection_key("a/b"));
        assert!(!super::valid_collection_key("a\\b"));
        assert!(!super::valid_collection_key("a?x=1"));
        assert!(!super::valid_collection_key("a.biblatex"));
        assert!(!super::valid_collection_key("a b"));
    }

    #[tokio::test]
    async fn collections_and_export_collection_http_round_trip() {
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen_requests);
        let responses = vec![
            (
                "200 OK",
                r#"{"jsonrpc":"2.0","id":1,"result":[{"id":1,"name":"My Library","collections":[{"key":"COL_1","name":"Thesis","parent":false}]}]}"#,
            ),
            ("500 Internal Server Error", "boom"),
            ("200 OK", "@article{k2025, title={Hello}}\n"),
            ("200 OK", "@article{k2025, title={BibTeX}}\n"),
            ("404 Not Found", "Collection not found"),
        ];
        std::thread::spawn(move || {
            for (code, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let first_line = String::from_utf8_lossy(&req[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                seen_bg.lock().unwrap().push(first_line);
                let resp = format!(
                    "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}/better-bibtex");
        let cols = super::collections_at(&base).await.unwrap();
        assert_eq!(cols.len(), 1);
        assert_eq!(cols[0].key, "COL_1");
        assert_eq!(cols[0].name, "Thesis");

        assert!(super::collections_at(&base).await.is_err());

        // Path traversal rejected locally without hitting the server.
        let bad =
            super::export_collection_at(&base, 1, "../evil", lemmata_project::BibStyle::Biblatex)
                .await
                .unwrap_err();
        assert!(bad.0.contains("Invalid Zotero collection key"), "{}", bad.0);

        let biblatex =
            super::export_collection_at(&base, 1, "COL_1", lemmata_project::BibStyle::Biblatex)
                .await
                .unwrap();
        assert!(biblatex.contains("Hello"), "{biblatex}");

        let bibtex =
            super::export_collection_at(&base, 7, "GRP-2", lemmata_project::BibStyle::Bibtex)
                .await
                .unwrap();
        assert!(bibtex.contains("BibTeX"), "{bibtex}");

        let missing =
            super::export_collection_at(&base, 1, "MISSING", lemmata_project::BibStyle::Biblatex)
                .await
                .unwrap_err();
        assert!(missing.0.contains("404"), "{}", missing.0);

        let reqs = seen_requests.lock().unwrap().clone();
        assert_eq!(
            reqs,
            vec![
                "POST /better-bibtex/json-rpc HTTP/1.1",
                "POST /better-bibtex/json-rpc HTTP/1.1",
                "GET /better-bibtex/export/collection?/1/COL_1.biblatex HTTP/1.1",
                "GET /better-bibtex/export/collection?/7/GRP-2.bibtex HTTP/1.1",
                "GET /better-bibtex/export/collection?/1/MISSING.biblatex HTTP/1.1",
            ]
        );
    }

    #[tokio::test]
    async fn collections_and_export_collection_enforce_10mib_cap() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let over_limit = crate::MAX_RESPONSE_BYTES + 1;
        std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0u8; 1024];
                let _ = stream.read(&mut req);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {over_limit}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}/better-bibtex");
        let err1 = super::collections_at(&base).await.unwrap_err();
        assert!(err1.0.contains("exceeded 10 MB"), "{}", err1.0);
        let err2 =
            super::export_collection_at(&base, 1, "COL1", lemmata_project::BibStyle::Biblatex)
                .await
                .unwrap_err();
        assert!(err2.0.contains("exceeded 10 MB"), "{}", err2.0);
    }
}
