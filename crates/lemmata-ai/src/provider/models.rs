//! Dynamic runtime model discovery for API providers and local CLI harnesses.
//!
//! Queries live `/models` endpoints (Anthropic, OpenAI, OpenAI-compatible/Ollama, Google Gemini)
//! and ACP `session/new` capabilities at runtime so Lemmata never relies on a hardcoded model list
//! that goes stale between releases.

use crate::config::{AiProfile, ProviderKind};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// A model dynamically discovered from a provider or local CLI harness.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
}

impl ModelInfo {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
        }
    }
}

/// Immediate, zero-I/O baseline options available before any network or subprocess probe completes.
/// Contains only versionless CLI aliases (`default`, `sonnet`, `opus`, `haiku`), never hardcoded
/// model version numbers.
pub fn immediate_models(kind: ProviderKind) -> Vec<ModelInfo> {
    match kind {
        ProviderKind::ClaudeCode => vec![
            ModelInfo::new("default", "Default (CLI recommended)"),
            ModelInfo::new("sonnet", "Sonnet (latest)"),
            ModelInfo::new("opus", "Opus (latest)"),
            ModelInfo::new("haiku", "Haiku (latest)"),
            ModelInfo::new("opusplan", "Opus Plan + Sonnet"),
        ],
        ProviderKind::Acp => vec![ModelInfo::new("default", "Default (harness configured)")],
        ProviderKind::Anthropic
        | ProviderKind::OpenAi
        | ProviderKind::OpenAiCompatible
        | ProviderKind::Gemini => Vec::new(),
    }
}

/// Dynamically fetches currently available models for `profile`.
pub async fn list_models(profile: &AiProfile, api_key: Option<&str>) -> Result<Vec<ModelInfo>> {
    let key = api_key.map(str::trim).filter(|k| !k.is_empty());
    if profile.kind.needs_api_key() && key.is_none() {
        return Err(Error::MissingKey(profile.name.clone()));
    }

    match profile.kind {
        ProviderKind::Anthropic => fetch_anthropic_models(profile, key.unwrap_or("")).await,
        ProviderKind::OpenAi => fetch_openai_models(profile, key, true).await,
        ProviderKind::OpenAiCompatible => fetch_openai_models(profile, key, false).await,
        ProviderKind::Gemini => fetch_gemini_models(profile, key.unwrap_or("")).await,
        ProviderKind::ClaudeCode => {
            let mut out = immediate_models(ProviderKind::ClaudeCode);
            if let Some(k) = key
                && let Ok(live) = fetch_anthropic_models(profile, k).await
            {
                for m in live {
                    if !out.iter().any(|existing| existing.id == m.id) {
                        out.push(m);
                    }
                }
            }
            Ok(out)
        }
        ProviderKind::Acp => fetch_acp_models(profile).await,
    }
}

fn http_client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| Error::Provider(format!("HTTP client error: {e}")))
}

async fn fetch_anthropic_models(profile: &AiProfile, api_key: &str) -> Result<Vec<ModelInfo>> {
    let base = profile
        .base_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("https://api.anthropic.com")
        .trim_end_matches('/');
    let url = format!("{base}/v1/models?limit=100");
    let resp = http_client()?
        .get(&url)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .map_err(|e| Error::Provider(format!("Anthropic models request failed: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(Error::Provider(format!(
            "Anthropic /v1/models HTTP {status}: {body}"
        )));
    }
    let body: Value = serde_json::from_str(
        &resp
            .text()
            .await
            .map_err(|e| Error::Provider(format!("Failed reading Anthropic response: {e}")))?,
    )?;
    Ok(parse_anthropic_models(&body))
}

pub(crate) fn parse_anthropic_models(body: &Value) -> Vec<ModelInfo> {
    let mut out = Vec::new();
    if let Some(arr) = body.get("data").and_then(Value::as_array) {
        for item in arr {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let display = item
                .get("display_name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            let label = match display {
                Some(d) if d != id => format!("{d} ({id})"),
                _ => id.to_owned(),
            };
            out.push(ModelInfo::new(id, label));
        }
    }
    out
}

async fn fetch_openai_models(
    profile: &AiProfile,
    api_key: Option<&str>,
    filter_non_chat: bool,
) -> Result<Vec<ModelInfo>> {
    let default_base = profile
        .kind
        .default_base_url()
        .unwrap_or("https://api.openai.com/v1");
    let base = profile
        .base_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_base)
        .trim_end_matches('/');
    let url = format!("{base}/models");
    let mut req = http_client()?.get(&url);
    if let Some(k) = api_key {
        req = req.header("Authorization", format!("Bearer {k}"));
    }
    let resp = req
        .send()
        .await
        .map_err(|e| Error::Provider(format!("Models request to {url} failed: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(Error::Provider(format!("HTTP {status} from {url}: {body}")));
    }
    let body: Value = serde_json::from_str(
        &resp
            .text()
            .await
            .map_err(|e| Error::Provider(format!("Failed reading models response: {e}")))?,
    )?;
    Ok(parse_openai_models(&body, filter_non_chat))
}

pub(crate) fn parse_openai_models(body: &Value, filter_non_chat: bool) -> Vec<ModelInfo> {
    let mut items: Vec<(i64, String, String)> = Vec::new();
    let arr = body
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| body.get("models").and_then(Value::as_array));
    if let Some(arr) = arr {
        for item in arr {
            let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if filter_non_chat && is_non_chat_openai_model(id) {
                continue;
            }
            let created = item.get("created").and_then(Value::as_i64).unwrap_or(0);
            let display = item
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != id);
            let label = match display {
                Some(d) => format!("{d} ({id})"),
                None => id.to_owned(),
            };
            items.push((created, id.to_owned(), label));
        }
    }
    // Newest (`created` descending) first; alphabetical tie-breaker.
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|(_, id, _)| seen.insert(id.clone()))
        .map(|(_, id, label)| ModelInfo::new(id, label))
        .collect()
}

fn is_non_chat_openai_model(id: &str) -> bool {
    let s = id.to_ascii_lowercase();
    const SKIP: &[&str] = &[
        "whisper",
        "tts-",
        "-tts",
        "dall-e",
        "gpt-image",
        "embedding",
        "moderation",
        "babbage",
        "davinci",
        "curie",
        "ada",
        "sora",
        "realtime",
        "-audio",
        "transcribe",
        "canary",
    ];
    SKIP.iter().any(|pat| s.contains(pat))
}

async fn fetch_gemini_models(profile: &AiProfile, api_key: &str) -> Result<Vec<ModelInfo>> {
    let base = profile
        .base_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("https://generativelanguage.googleapis.com")
        .trim_end_matches('/');
    let url = format!("{base}/v1beta/models?pageSize=100");
    let resp = http_client()?
        .get(&url)
        .header("x-goog-api-key", api_key)
        .send()
        .await
        .map_err(|e| Error::Provider(format!("Gemini models request failed: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(Error::Provider(format!(
            "Gemini /v1beta/models HTTP {status}: {body}"
        )));
    }
    let body: Value = serde_json::from_str(
        &resp
            .text()
            .await
            .map_err(|e| Error::Provider(format!("Failed reading Gemini response: {e}")))?,
    )?;
    Ok(parse_gemini_models(&body))
}

pub(crate) fn parse_gemini_models(body: &Value) -> Vec<ModelInfo> {
    let mut out = Vec::new();
    if let Some(arr) = body.get("models").and_then(Value::as_array) {
        for item in arr {
            let supports_generate = item
                .get("supportedGenerationMethods")
                .and_then(Value::as_array)
                .is_none_or(|methods| {
                    methods
                        .iter()
                        .any(|m| m.as_str() == Some("generateContent"))
                });
            if !supports_generate {
                continue;
            }
            let Some(raw_name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
            let lower = id.to_ascii_lowercase();
            if lower.contains("embedding") || lower.contains("imagen") || lower.starts_with("aqa") {
                continue;
            }
            let display = item
                .get("displayName")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            let label = match display {
                Some(d) if d != id => format!("{d} ({id})"),
                _ => id.to_owned(),
            };
            out.push(ModelInfo::new(id, label));
        }
    }
    // Put newest / primary Gemini models ahead of older legacy variants cleanly by reverse-id order.
    out.sort_by(|a, b| b.id.cmp(&a.id));
    out
}

async fn fetch_acp_models(profile: &AiProfile) -> Result<Vec<ModelInfo>> {
    let mut out = immediate_models(ProviderKind::Acp);
    let bin = profile
        .binary
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("gemini");

    if let Ok(discovered) = tokio::time::timeout(
        Duration::from_secs(6),
        probe_acp_session_models(bin, &profile.args),
    )
    .await
        && let Ok(list) = discovered
    {
        for m in list {
            if !out.iter().any(|e| e.id == m.id) {
                out.push(m);
            }
        }
    }

    // OpenCode CLI also provides `opencode models` with one `provider/model` per line.
    if out.len() <= 1
        && bin.rsplit(['/', '\\']).next() == Some("opencode")
        && let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(5), async {
            let mut cmd = Command::new(bin);
            lemmata_env::host(cmd.as_std_mut());
            lemmata_env::proc::isolate(cmd.as_std_mut());
            cmd.arg("models").output().await
        })
        .await
        && output.status.success()
    {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let id = line.trim();
            if !id.is_empty() && !id.starts_with('#') && !out.iter().any(|e| e.id == id) {
                out.push(ModelInfo::new(id, id));
            }
        }
    }

    Ok(out)
}

async fn probe_acp_session_models(bin: &str, args: &[String]) -> Result<Vec<ModelInfo>> {
    let mut cmd = Command::new(bin);
    lemmata_env::host(cmd.as_std_mut());
    lemmata_env::proc::isolate(cmd.as_std_mut());
    cmd.current_dir(std::env::temp_dir());
    for a in args {
        cmd.arg(a);
    }
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    let mut child = lemmata_env::proc::retry_executable_busy(|| cmd.spawn())
        .map_err(|e| Error::Harness(format!("Could not start `{bin}`: {e}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::Harness("Missing ACP stdin".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Harness("Missing ACP stdout".into()))?;
    let mut lines = BufReader::new(stdout).lines();

    async fn send(stdin: &mut tokio::process::ChildStdin, v: Value) -> std::io::Result<()> {
        let mut line = v.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await
    }

    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": { "name": "lemmata", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
    )
    .await?;

    while let Some(line) = lines.next_line().await? {
        if let Ok(msg) = serde_json::from_str::<Value>(line.trim())
            && msg.get("id").and_then(Value::as_i64) == Some(1)
        {
            break;
        }
    }

    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": std::env::temp_dir().to_string_lossy(),
                "mcpServers": []
            }
        }),
    )
    .await?;

    let mut discovered = Vec::new();
    while let Some(line) = lines.next_line().await? {
        if let Ok(msg) = serde_json::from_str::<Value>(line.trim())
            && msg.get("id").and_then(Value::as_i64) == Some(2)
        {
            discovered = parse_acp_session_models(&msg);
            break;
        }
    }
    let _ = child.kill().await;
    Ok(discovered)
}

pub(crate) fn parse_acp_session_models(msg: &Value) -> Vec<ModelInfo> {
    let mut out = Vec::new();
    if let Some(arr) = msg
        .get("result")
        .and_then(|r| r.get("models"))
        .and_then(|m| m.get("availableModels"))
        .and_then(Value::as_array)
    {
        for item in arr {
            let Some(id) = item
                .get("modelId")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            let label = match name {
                Some(n) if n != id => format!("{n} ({id})"),
                _ => id.to_owned(),
            };
            out.push(ModelInfo::new(id, label));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_anthropic_models_payload() {
        let body = json!({
            "data": [
                { "id": "claude-opus-live", "display_name": "Claude Opus Live" },
                { "id": "claude-sonnet-live", "display_name": "Claude Sonnet Live" }
            ]
        });
        let models = parse_anthropic_models(&body);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "claude-opus-live");
        assert_eq!(models[0].label, "Claude Opus Live (claude-opus-live)");
    }

    #[test]
    fn parses_and_filters_openai_models_payload() {
        let body = json!({
            "data": [
                { "id": "whisper-1", "created": 999 },
                { "id": "text-embedding-3-large", "created": 998 },
                { "id": "gpt-older", "created": 100 },
                { "id": "gpt-newer", "created": 200 }
            ]
        });
        let filtered = parse_openai_models(&body, true);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].id, "gpt-newer");
        assert_eq!(filtered[1].id, "gpt-older");

        // OpenAI-compatible (e.g. Ollama) keeps all local models without OpenAI name filtering.
        let unfiltered = parse_openai_models(&body, false);
        assert_eq!(unfiltered.len(), 4);
    }

    #[test]
    fn parses_gemini_generate_content_models_only() {
        let body = json!({
            "models": [
                {
                    "name": "models/text-embedding-004",
                    "displayName": "Text Embedding",
                    "supportedGenerationMethods": ["embedContent"]
                },
                {
                    "name": "models/gemini-live-pro",
                    "displayName": "Gemini Live Pro",
                    "supportedGenerationMethods": ["generateContent", "countTokens"]
                }
            ]
        });
        let models = parse_gemini_models(&body);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gemini-live-pro");
        assert_eq!(models[0].label, "Gemini Live Pro (gemini-live-pro)");
    }

    #[test]
    fn parses_acp_session_available_models() {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "sessionId": "s1",
                "models": {
                    "currentModelId": "m1",
                    "availableModels": [
                        { "modelId": "m1", "name": "Fast Model" },
                        { "modelId": "m2", "name": "m2" }
                    ]
                }
            }
        });
        let models = parse_acp_session_models(&msg);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0], ModelInfo::new("m1", "Fast Model (m1)"));
        assert_eq!(models[1], ModelInfo::new("m2", "m2"));
    }
}
