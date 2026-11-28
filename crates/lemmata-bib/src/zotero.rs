//! Zotero through the Better BibTeX plugin's local server (127.0.0.1:23119).
//! Nothing leaves the computer.

use crate::{BodyError, Error, MAX_RESPONSE_BYTES, read_body_limited};
use regex::Regex;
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
    let Ok(c) = client() else {
        return Status::Unavailable;
    };
    match c
        .get(format!("{BASE}/cayw?probe=true"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
    {
        Ok(r) => match read_body_limited(r, MAX_RESPONSE_BYTES).await {
            Ok(bytes) => match String::from_utf8_lossy(&bytes).trim() {
                "ready" => Status::Ready,
                _ => Status::Starting,
            },
            Err(_) => Status::Unavailable,
        },
        Err(_) => Status::Unavailable,
    }
}

static CITE_KEYS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^}]*)\}").unwrap());

/// Opens Zotero's citation picker and waits for the user's choice.
/// Returns the chosen citation keys (empty if they cancelled).
pub async fn pick() -> Result<Vec<String>, Error> {
    let res = client()?
        .get(format!("{BASE}/cayw?format=latex&command=cite"))
        .timeout(Duration::from_secs(600))
        .send()
        .await
        .map_err(|_| Error("Zotero isn't running, or Better BibTeX isn't installed.".into()))?;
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

/// Exports the given keys from Zotero using Better BibLaTeX (for `Bib::Biber`) or Better BibTeX
/// (for `Bib::Bibtex`). Keys Zotero doesn't know are returned in the second list.
pub async fn export_for(
    keys: &[String],
    bib: lemmata_project::Bib,
) -> Result<(String, Vec<String>), Error> {
    let translator = match bib {
        lemmata_project::Bib::Bibtex => "Better BibTeX",
        lemmata_project::Bib::Biber => "Better BibLaTeX",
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
}
