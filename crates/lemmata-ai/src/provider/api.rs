//! Direct HTTP SSE streaming + tool-calling agent loop for:
//! - Anthropic Messages API
//! - OpenAI Chat Completions API (+ OpenAI-compatible endpoints: Ollama, LM Studio, vLLM, OpenRouter)
//! - Google Gemini GenerateContent API

use super::{build_system_prompt, execute_with_policy, format_attachments_text, summarize_tool};
use crate::config::ProviderKind;
use crate::tools::{ToolBridge, ToolSpec, tools_for};
use crate::types::{Attachment, Role, StreamEvent, ToolCallEntry, ToolCallStatus, TurnRequest};
use crate::{Error, Result};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

const MAX_AGENT_STEPS: usize = 12;
const MAX_BUILD_CALLS_PER_TURN: usize = 3;

// Connect + idle limits instead of a total one: long replies and slow local models can
// stream for many minutes, but a connection that stops sending is dead.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
const TRUNCATED: &str = "The reply hit the model's output limit and was cut off. Ask for a shorter reply or smaller edits.";

fn client_builder(
    connect: std::time::Duration,
    idle: std::time::Duration,
) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(connect)
        .read_timeout(idle)
}

fn http_client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    client_builder(CONNECT_TIMEOUT, IDLE_TIMEOUT)
        .build()
        .map_err(|e| Error::Provider(format!("HTTP client error: {e}")))
}

/// Claude 3 and 3.5 cap output at 4096 and 8192 tokens; later models allow at least 32k.
fn anthropic_max_tokens(model: &str) -> u32 {
    // `contains`: proxies and gateways prefix ids (`anthropic.claude-3-5-sonnet…`).
    if model.contains("claude-3-5") {
        8192
    } else if model.contains("claude-3-") && !model.contains("claude-3-7") {
        4096
    } else {
        32000
    }
}

/// Pops the next complete line off an SSE byte buffer. Decoding whole lines (never single
/// network chunks) keeps multi-byte characters that a chunk boundary splits intact.
fn next_line(buf: &mut Vec<u8>) -> Option<String> {
    let pos = buf.iter().position(|&b| b == b'\n')?;
    let line: Vec<u8> = buf.drain(..=pos).collect();
    Some(String::from_utf8_lossy(&line).trim().to_owned())
}

/// The message of an in-stream error event (all three APIs put it under `error`).
fn stream_error(ev: &Value) -> Option<String> {
    let err = ev.get("error").filter(|e| !e.is_null())?;
    Some(
        err.get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| err.to_string()),
    )
}

fn step_cap_error() -> Error {
    Error::Provider(format!(
        "Stopped after {MAX_AGENT_STEPS} tool steps. Send a follow-up to let the assistant continue."
    ))
}

pub async fn run_api_turn(
    mut req: TurnRequest,
    bridge: Arc<dyn ToolBridge>,
    tx: UnboundedSender<StreamEvent>,
    cancel: watch::Receiver<bool>,
) -> Result<()> {
    if req.profile.kind.needs_api_key() && req.api_key.as_deref().unwrap_or("").is_empty() {
        return Err(Error::MissingKey(req.profile.name.clone()));
    }
    if req.profile.model.trim().is_empty() || req.profile.model == "default" {
        let models = super::models::list_models(&req.profile, req.api_key.as_deref()).await?;
        let first = models.into_iter().next().ok_or_else(|| {
            Error::Provider(format!("No models returned by {}", req.profile.name))
        })?;
        req.profile.model = first.id;
    }
    let client = http_client()?;
    let system = build_system_prompt(&req);
    let tools = tools_for(req.mode, req.trusted, req.profile.allow_shell, true);

    match req.profile.kind {
        ProviderKind::Anthropic => {
            run_anthropic_loop(&client, &req, &system, &tools, bridge, &tx, cancel).await
        }
        ProviderKind::OpenAi | ProviderKind::OpenAiCompatible => {
            run_openai_loop(&client, &req, &system, &tools, bridge, &tx, cancel).await
        }
        ProviderKind::Gemini => {
            run_gemini_loop(&client, &req, &system, &tools, bridge, &tx, cancel).await
        }
        ProviderKind::ClaudeCode | ProviderKind::Acp => unreachable!(),
    }
}

// ── Anthropic Messages API ──────────────────────────────────────────────────

async fn run_anthropic_loop(
    client: &reqwest::Client,
    req: &TurnRequest,
    system: &str,
    tools: &[ToolSpec],
    bridge: Arc<dyn ToolBridge>,
    tx: &UnboundedSender<StreamEvent>,
    cancel: watch::Receiver<bool>,
) -> Result<()> {
    let base = req
        .profile
        .base_url
        .as_deref()
        .unwrap_or("https://api.anthropic.com")
        .trim_end_matches('/');
    let url = format!("{base}/v1/messages");
    let api_key = req.api_key.as_deref().unwrap_or("");

    let mut messages: Vec<Value> = Vec::new();
    for m in &req.history {
        if m.text.is_empty() {
            continue;
        }
        messages.push(json!({
            "role": match m.role { Role::User => "user", Role::Assistant => "assistant" },
            "content": m.text
        }));
    }

    let mut user_blocks: Vec<Value> = Vec::new();
    let att_text = format_attachments_text(&req.attachments);
    let combined = if att_text.is_empty() {
        req.user_prompt.clone()
    } else {
        format!("{att_text}\n{}", req.user_prompt)
    };
    user_blocks.push(json!({ "type": "text", "text": combined }));
    for att in &req.attachments {
        if let Attachment::PdfPage {
            png_base64: Some(b64),
            ..
        } = att
        {
            user_blocks.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": "image/png", "data": b64 }
            }));
        }
    }
    messages.push(json!({ "role": "user", "content": user_blocks }));

    let tool_defs: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema
            })
        })
        .collect();

    let mut build_calls = 0usize;

    for _step in 0..MAX_AGENT_STEPS {
        if *cancel.borrow() {
            return Err(Error::Cancelled);
        }

        let mut body = json!({
            "model": req.profile.model,
            "max_tokens": anthropic_max_tokens(&req.profile.model),
            "system": system,
            "messages": messages,
            "stream": true
        });
        if !tool_defs.is_empty() {
            body["tools"] = Value::Array(tool_defs.clone());
        }

        let payload = serde_json::to_vec(&body)?;
        let resp = client
            .post(&url)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .body(payload)
            .send()
            .await
            .map_err(|e| Error::Provider(format!("Anthropic request failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(Error::Provider(format!(
                "Anthropic HTTP {status}: {}",
                truncate(&err_body, 400)
            )));
        }

        let mut assistant_text = String::new();
        let mut tool_uses: Vec<(String, String, String)> = Vec::new(); // (id, name, json_str)
        let mut cur_tool: Option<(String, String, String)> = None;

        let mut stream = resp.bytes_stream();
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            buf.extend_from_slice(&bytes);
            while let Some(line) = next_line(&mut buf) {
                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                if data == "[DONE]" {
                    continue;
                }
                let Ok(ev) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                if let Some(msg) = stream_error(&ev) {
                    return Err(Error::Provider(format!("Anthropic error: {msg}")));
                }
                match ev.get("type").and_then(|v| v.as_str()) {
                    Some("content_block_start") => {
                        if let Some(cb) = ev.get("content_block")
                            && cb.get("type").and_then(|v| v.as_str()) == Some("tool_use")
                        {
                            let id = cb
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            let name = cb
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            cur_tool = Some((id, name, String::new()));
                        }
                    }
                    Some("content_block_delta") => {
                        if let Some(delta) = ev.get("delta") {
                            match delta.get("type").and_then(|v| v.as_str()) {
                                Some("text_delta") => {
                                    if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                                        assistant_text.push_str(t);
                                        let _ = tx.send(StreamEvent::TextDelta(t.to_owned()));
                                    }
                                }
                                Some("thinking_delta") => {
                                    if let Some(t) = delta.get("thinking").and_then(|v| v.as_str())
                                    {
                                        let _ = tx.send(StreamEvent::ThinkingDelta(t.to_owned()));
                                    }
                                }
                                Some("input_json_delta") => {
                                    if let Some(part) =
                                        delta.get("partial_json").and_then(|v| v.as_str())
                                        && let Some((_, _, ref mut j)) = cur_tool
                                    {
                                        j.push_str(part);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("message_delta")
                        if ev.pointer("/delta/stop_reason").and_then(Value::as_str)
                            == Some("max_tokens") =>
                    {
                        return Err(Error::Provider(TRUNCATED.into()));
                    }
                    Some("content_block_stop") => {
                        if let Some(t) = cur_tool.take() {
                            tool_uses.push(t);
                        }
                    }
                    _ => {}
                }
            }
        }

        if tool_uses.is_empty() {
            return Ok(());
        }

        let mut assistant_blocks = Vec::new();
        if !assistant_text.is_empty() {
            assistant_blocks.push(json!({ "type": "text", "text": assistant_text }));
        }
        let mut tool_results = Vec::new();

        for (id, name, raw_args) in tool_uses {
            let args: Value = serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({}));
            assistant_blocks.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": args
            }));

            let summary = summarize_tool(&name, &args);
            let _ = tx.send(StreamEvent::ToolStarted(ToolCallEntry {
                id: id.clone(),
                name: name.clone(),
                summary,
                args_preview: truncate(&raw_args, 240),
                output_preview: String::new(),
                status: ToolCallStatus::Running,
            }));

            let (output, denied) = if name == "build_project"
                && build_calls >= MAX_BUILD_CALLS_PER_TURN
            {
                (
                    crate::tools::ToolOutput::err(
                        "Build retry cap reached for this turn. Summarize remaining diagnostics for the user.",
                    ),
                    false,
                )
            } else {
                if name == "build_project" {
                    build_calls += 1;
                }
                execute_with_policy(
                    bridge.as_ref(),
                    req.mode,
                    req.trusted,
                    req.profile.allow_shell,
                    &name,
                    args,
                    &id,
                )
                .await
            };

            let status = if denied {
                ToolCallStatus::Denied
            } else if output.is_error {
                ToolCallStatus::Error
            } else {
                ToolCallStatus::Done
            };
            let _ = tx.send(StreamEvent::ToolFinished {
                id: id.clone(),
                status,
                output_preview: truncate(&output.text, 280),
            });

            let mut content_blocks = vec![json!({ "type": "text", "text": output.text })];
            if let Some(png) = output.image_png_base64 {
                content_blocks.push(json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": "image/png", "data": png }
                }));
            }
            tool_results.push(json!({
                "type": "tool_result",
                "tool_use_id": id,
                "content": content_blocks,
                "is_error": output.is_error
            }));
        }

        messages.push(json!({ "role": "assistant", "content": assistant_blocks }));
        messages.push(json!({ "role": "user", "content": tool_results }));
    }

    Err(step_cap_error())
}

// ── OpenAI & OpenAI-compatible (Ollama, LM Studio, vLLM, OpenRouter) ────────

async fn run_openai_loop(
    client: &reqwest::Client,
    req: &TurnRequest,
    system: &str,
    tools: &[ToolSpec],
    bridge: Arc<dyn ToolBridge>,
    tx: &UnboundedSender<StreamEvent>,
    cancel: watch::Receiver<bool>,
) -> Result<()> {
    let base = req
        .profile
        .base_url
        .as_deref()
        .unwrap_or("https://api.openai.com/v1")
        .trim_end_matches('/');
    let url = format!("{base}/chat/completions");

    let mut messages: Vec<Value> = vec![json!({ "role": "system", "content": system })];
    for m in &req.history {
        if m.text.is_empty() {
            continue;
        }
        messages.push(json!({
            "role": match m.role { Role::User => "user", Role::Assistant => "assistant" },
            "content": m.text
        }));
    }

    let att_text = format_attachments_text(&req.attachments);
    let combined = if att_text.is_empty() {
        req.user_prompt.clone()
    } else {
        format!("{att_text}\n{}", req.user_prompt)
    };
    let has_images = req.attachments.iter().any(|a| {
        matches!(
            a,
            Attachment::PdfPage {
                png_base64: Some(_),
                ..
            }
        )
    });
    if has_images {
        let mut parts = vec![json!({ "type": "text", "text": combined })];
        for att in &req.attachments {
            if let Attachment::PdfPage {
                png_base64: Some(b64),
                ..
            } = att
            {
                parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:image/png;base64,{b64}") }
                }));
            }
        }
        messages.push(json!({ "role": "user", "content": parts }));
    } else {
        messages.push(json!({ "role": "user", "content": combined }));
    }

    let tool_defs: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema
                }
            })
        })
        .collect();

    let mut build_calls = 0usize;

    for _step in 0..MAX_AGENT_STEPS {
        if *cancel.borrow() {
            return Err(Error::Cancelled);
        }

        let mut body = json!({
            "model": req.profile.model,
            "messages": messages,
            "stream": true
        });
        if !tool_defs.is_empty() {
            body["tools"] = Value::Array(tool_defs.clone());
        }

        let payload = serde_json::to_vec(&body)?;
        let mut builder = client
            .post(&url)
            .header("content-type", "application/json")
            .body(payload);
        if let Some(key) = req.api_key.as_deref()
            && !key.is_empty()
        {
            builder = builder.header("authorization", format!("Bearer {key}"));
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| Error::Provider(format!("OpenAI request failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(Error::Provider(format!(
                "OpenAI HTTP {status}: {}",
                truncate(&err_body, 400)
            )));
        }

        let mut assistant_text = String::new();
        let mut tool_calls: Vec<(String, String, String)> = Vec::new();

        let mut stream = resp.bytes_stream();
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            buf.extend_from_slice(&bytes);
            while let Some(line) = next_line(&mut buf) {
                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                if data == "[DONE]" {
                    continue;
                }
                let Ok(ev) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                if let Some(msg) = stream_error(&ev) {
                    return Err(Error::Provider(format!("OpenAI error: {msg}")));
                }
                if ev
                    .pointer("/choices/0/finish_reason")
                    .and_then(Value::as_str)
                    == Some("length")
                {
                    return Err(Error::Provider(TRUNCATED.into()));
                }
                let Some(delta) = ev
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("delta"))
                else {
                    continue;
                };
                if let Some(t) = delta.get("content").and_then(|v| v.as_str()) {
                    assistant_text.push_str(t);
                    let _ = tx.send(StreamEvent::TextDelta(t.to_owned()));
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    for tc in tcs {
                        let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        while tool_calls.len() <= idx {
                            tool_calls.push((String::new(), String::new(), String::new()));
                        }
                        if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                            tool_calls[idx].0 = id.to_owned();
                        }
                        if let Some(f) = tc.get("function") {
                            if let Some(n) = f.get("name").and_then(|v| v.as_str()) {
                                tool_calls[idx].1.push_str(n);
                            }
                            if let Some(a) = f.get("arguments").and_then(|v| v.as_str()) {
                                tool_calls[idx].2.push_str(a);
                            }
                        }
                    }
                }
            }
        }

        if tool_calls.is_empty() {
            return Ok(());
        }

        let tc_json: Vec<Value> = tool_calls
            .iter()
            .enumerate()
            .map(|(i, (id, name, args))| {
                let cid = if id.is_empty() {
                    format!("call_{i}")
                } else {
                    id.clone()
                };
                json!({
                    "id": cid,
                    "type": "function",
                    "function": { "name": name, "arguments": args }
                })
            })
            .collect();
        messages.push(json!({
            "role": "assistant",
            "content": if assistant_text.is_empty() { Value::Null } else { Value::String(assistant_text) },
            "tool_calls": tc_json
        }));

        for (i, (id, name, raw_args)) in tool_calls.into_iter().enumerate() {
            let cid = if id.is_empty() {
                format!("call_{i}")
            } else {
                id
            };
            let args: Value = serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({}));
            let summary = summarize_tool(&name, &args);
            let _ = tx.send(StreamEvent::ToolStarted(ToolCallEntry {
                id: cid.clone(),
                name: name.clone(),
                summary,
                args_preview: truncate(&raw_args, 240),
                output_preview: String::new(),
                status: ToolCallStatus::Running,
            }));

            let (output, denied) = if name == "build_project"
                && build_calls >= MAX_BUILD_CALLS_PER_TURN
            {
                (
                    crate::tools::ToolOutput::err(
                        "Build retry cap reached for this turn. Summarize remaining diagnostics for the user.",
                    ),
                    false,
                )
            } else {
                if name == "build_project" {
                    build_calls += 1;
                }
                execute_with_policy(
                    bridge.as_ref(),
                    req.mode,
                    req.trusted,
                    req.profile.allow_shell,
                    &name,
                    args,
                    &cid,
                )
                .await
            };

            let status = if denied {
                ToolCallStatus::Denied
            } else if output.is_error {
                ToolCallStatus::Error
            } else {
                ToolCallStatus::Done
            };
            let _ = tx.send(StreamEvent::ToolFinished {
                id: cid.clone(),
                status,
                output_preview: truncate(&output.text, 280),
            });

            messages.push(json!({
                "role": "tool",
                "tool_call_id": cid,
                "content": output.text
            }));
            if let Some(png) = output.image_png_base64 {
                messages.push(json!({
                    "role": "user",
                    "content": [
                        { "type": "text", "text": "Rendered PDF page image from tool output:" },
                        { "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{png}") } }
                    ]
                }));
            }
        }
    }

    Err(step_cap_error())
}

// ── Google Gemini API ───────────────────────────────────────────────────────

async fn run_gemini_loop(
    client: &reqwest::Client,
    req: &TurnRequest,
    system: &str,
    tools: &[ToolSpec],
    bridge: Arc<dyn ToolBridge>,
    tx: &UnboundedSender<StreamEvent>,
    cancel: watch::Receiver<bool>,
) -> Result<()> {
    let base = req
        .profile
        .base_url
        .as_deref()
        .unwrap_or("https://generativelanguage.googleapis.com")
        .trim_end_matches('/');
    let api_key = req.api_key.as_deref().unwrap_or("");
    let url = format!(
        "{base}/v1beta/models/{}:streamGenerateContent?alt=sse",
        req.profile.model
    );

    let mut contents: Vec<Value> = Vec::new();
    for m in &req.history {
        if m.text.is_empty() {
            continue;
        }
        contents.push(json!({
            "role": match m.role { Role::User => "user", Role::Assistant => "model" },
            "parts": [{ "text": m.text }]
        }));
    }

    let att_text = format_attachments_text(&req.attachments);
    let combined = if att_text.is_empty() {
        req.user_prompt.clone()
    } else {
        format!("{att_text}\n{}", req.user_prompt)
    };
    let mut user_parts = vec![json!({ "text": combined })];
    for att in &req.attachments {
        if let Attachment::PdfPage {
            png_base64: Some(b64),
            ..
        } = att
        {
            user_parts.push(json!({
                "inline_data": { "mime_type": "image/png", "data": b64 }
            }));
        }
    }
    contents.push(json!({ "role": "user", "parts": user_parts }));

    let fn_decls: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema
            })
        })
        .collect();

    let mut build_calls = 0usize;

    for step in 0..MAX_AGENT_STEPS {
        if *cancel.borrow() {
            return Err(Error::Cancelled);
        }
        let mut body = json!({
            "system_instruction": { "parts": [{ "text": system }] },
            "contents": contents
        });
        if !fn_decls.is_empty() {
            body["tools"] = json!([{ "function_declarations": fn_decls }]);
        }

        let payload = serde_json::to_vec(&body)?;
        let resp = client
            .post(&url)
            .header("x-goog-api-key", api_key)
            .header("content-type", "application/json")
            .body(payload)
            .send()
            .await
            .map_err(|e| Error::Provider(format!("Gemini request failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(Error::Provider(format!(
                "Gemini HTTP {status}: {}",
                truncate(&err_body, 400)
            )));
        }

        let mut model_parts: Vec<Value> = Vec::new();
        let mut fn_calls: Vec<(String, Value)> = Vec::new();

        let mut stream = resp.bytes_stream();
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            buf.extend_from_slice(&bytes);
            while let Some(line) = next_line(&mut buf) {
                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                let Ok(ev) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                if let Some(msg) = stream_error(&ev) {
                    return Err(Error::Provider(format!("Gemini error: {msg}")));
                }
                if ev
                    .pointer("/candidates/0/finishReason")
                    .and_then(Value::as_str)
                    == Some("MAX_TOKENS")
                {
                    return Err(Error::Provider(TRUNCATED.into()));
                }
                let Some(parts) = ev
                    .get("candidates")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("content"))
                    .and_then(|c| c.get("parts"))
                    .and_then(|p| p.as_array())
                else {
                    continue;
                };
                for p in parts {
                    if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                        let _ = tx.send(StreamEvent::TextDelta(t.to_owned()));
                        model_parts.push(json!({ "text": t }));
                    }
                    if let Some(fc) = p.get("functionCall")
                        && let Some(name) = fc.get("name").and_then(|v| v.as_str())
                    {
                        let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                        fn_calls.push((name.to_owned(), args));
                        model_parts.push(p.clone());
                    }
                }
            }
        }

        if fn_calls.is_empty() {
            return Ok(());
        }

        contents.push(json!({ "role": "model", "parts": model_parts }));
        let mut resp_parts: Vec<Value> = Vec::new();

        for (i, (name, args)) in fn_calls.into_iter().enumerate() {
            let cid = format!("gem_{step}_{i}");
            let summary = summarize_tool(&name, &args);
            let _ = tx.send(StreamEvent::ToolStarted(ToolCallEntry {
                id: cid.clone(),
                name: name.clone(),
                summary,
                args_preview: truncate(&args.to_string(), 240),
                output_preview: String::new(),
                status: ToolCallStatus::Running,
            }));

            let (output, denied) = if name == "build_project"
                && build_calls >= MAX_BUILD_CALLS_PER_TURN
            {
                (
                    crate::tools::ToolOutput::err(
                        "Build retry cap reached for this turn. Summarize remaining diagnostics for the user.",
                    ),
                    false,
                )
            } else {
                if name == "build_project" {
                    build_calls += 1;
                }
                execute_with_policy(
                    bridge.as_ref(),
                    req.mode,
                    req.trusted,
                    req.profile.allow_shell,
                    &name,
                    args,
                    &cid,
                )
                .await
            };

            let status = if denied {
                ToolCallStatus::Denied
            } else if output.is_error {
                ToolCallStatus::Error
            } else {
                ToolCallStatus::Done
            };
            let _ = tx.send(StreamEvent::ToolFinished {
                id: cid,
                status,
                output_preview: truncate(&output.text, 280),
            });

            resp_parts.push(json!({
                "functionResponse": {
                    "name": name,
                    "response": { "result": output.text, "is_error": output.is_error }
                }
            }));
            if let Some(png) = output.image_png_base64 {
                resp_parts.push(json!({
                    "inline_data": { "mime_type": "image/png", "data": png }
                }));
            }
        }

        contents.push(json!({ "role": "user", "parts": resp_parts }));
    }

    Err(step_cap_error())
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AiProfile, ComposerMode};
    use crate::tools::{BoxFuture, ToolOutput};
    use crate::types::{ApprovalDecision, ApprovalRequest, AutoContext};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct EchoBridge;
    impl ToolBridge for EchoBridge {
        fn execute(&self, name: &str, _args: Value) -> BoxFuture<'_, ToolOutput> {
            let n = name.to_owned();
            Box::pin(async move { ToolOutput::ok(format!("ran:{n}")) })
        }
        fn request_approval(&self, _req: ApprovalRequest) -> BoxFuture<'_, ApprovalDecision> {
            Box::pin(async { ApprovalDecision::Allow })
        }
    }

    /// Serves every request with the same body, written in separate chunks `gap` apart.
    async fn server(chunks: Vec<Vec<u8>>, gap: Duration) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let chunks = chunks.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut b = [0u8; 4096];
                    loop {
                        let n = sock.read(&mut b).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&b[..n]);
                        let text = String::from_utf8_lossy(&req).to_lowercase();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let len = text
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            if req.len() >= end + 4 + len {
                                break;
                            }
                        }
                    }
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                    let _ = sock.write_all(head.as_bytes()).await;
                    for c in chunks {
                        let _ = sock.write_all(&c).await;
                        let _ = sock.flush().await;
                        tokio::time::sleep(gap).await;
                    }
                });
            }
        });
        format!("http://{addr}")
    }

    async fn anthropic_turn(chunks: Vec<Vec<u8>>) -> (Result<()>, Vec<StreamEvent>) {
        let base = server(chunks, Duration::from_millis(15)).await;
        let req = TurnRequest {
            profile: AiProfile {
                id: "t".into(),
                name: "Test".into(),
                kind: ProviderKind::Anthropic,
                model: "claude-test".into(),
                base_url: Some(base),
                binary: None,
                args: Vec::new(),
                env_var: None,
                allow_shell: false,
            },
            api_key: Some("k".into()),
            mode: ComposerMode::Ask,
            trusted: false,
            project_root: std::env::temp_dir(),
            auto_context: AutoContext::default(),
            history: Vec::new(),
            user_prompt: "hi".into(),
            attachments: Vec::new(),
            harness_session_id: None,
            mcp_url: None,
            mcp_token: None,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let res = run_api_turn(req, Arc::new(EchoBridge), tx, cancel).await;
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        (res, events)
    }

    fn text_of(events: &[StreamEvent]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn sse_lines_keep_characters_split_across_chunks() {
        let line = "data: {\"t\":\"é€\"}\n".as_bytes();
        let mut buf = Vec::new();
        let mut out = Vec::new();
        // Feed one byte at a time, so every multi-byte character is split.
        for b in line {
            buf.push(*b);
            while let Some(l) = next_line(&mut buf) {
                out.push(l);
            }
        }
        assert_eq!(out, vec!["data: {\"t\":\"é€\"}".to_owned()]);
    }

    #[tokio::test]
    async fn anthropic_text_split_inside_a_character_arrives_intact() {
        let ev = "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Grüße\"}}\n\n";
        let bytes = ev.as_bytes();
        let split = ev.find('ü').unwrap() + 1; // inside the two-byte 'ü'
        let (res, events) =
            anthropic_turn(vec![bytes[..split].to_vec(), bytes[split..].to_vec()]).await;
        res.unwrap();
        assert_eq!(text_of(&events), "Grüße");
    }

    #[test]
    fn null_error_fields_are_not_errors() {
        assert_eq!(stream_error(&json!({ "error": null, "choices": [] })), None);
        assert_eq!(
            stream_error(&json!({ "error": { "message": "quota" } })).as_deref(),
            Some("quota")
        );
    }

    #[tokio::test]
    async fn anthropic_error_event_fails_the_turn() {
        let ev = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        let (res, _) = anthropic_turn(vec![ev.as_bytes().to_vec()]).await;
        let err = res.unwrap_err().to_string();
        assert!(err.contains("Overloaded"), "{err}");
    }

    #[tokio::test]
    async fn anthropic_truncated_tool_call_fails_the_turn() {
        let body = concat!(
            "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"read_file\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"ma\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}\n\n",
        );
        let (res, events) = anthropic_turn(vec![body.as_bytes().to_vec()]).await;
        let err = res.unwrap_err().to_string();
        assert!(err.contains("output limit"), "{err}");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolStarted(_))),
            "a cut-off tool call must not run"
        );
    }

    #[tokio::test]
    async fn anthropic_step_cap_is_reported() {
        let body = concat!(
            "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"get_outline\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\n",
            "data: {\"type\":\"content_block_stop\"}\n\n",
        );
        let (res, _) = anthropic_turn(vec![body.as_bytes().to_vec()]).await;
        let err = res.unwrap_err().to_string();
        assert!(err.contains("steps"), "{err}");
    }

    #[test]
    fn anthropic_output_limit_fits_the_model() {
        assert_eq!(anthropic_max_tokens("claude-3-haiku-20240307"), 4096);
        assert_eq!(anthropic_max_tokens("claude-3-5-sonnet-latest"), 8192);
        assert_eq!(
            anthropic_max_tokens("anthropic.claude-3-5-haiku-20241022-v1:0"),
            8192
        );
        assert!(anthropic_max_tokens("claude-sonnet-4-5") > 8192);
        assert!(anthropic_max_tokens("claude-3-7-sonnet-latest") > 8192);
    }

    #[tokio::test]
    async fn slow_streams_outlive_the_idle_timeout_but_stalls_do_not() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let idle = Duration::from_millis(400);
        let client = client_builder(Duration::from_secs(5), idle)
            .build()
            .unwrap();
        let read_all = |url: String| {
            let client = client.clone();
            async move {
                let resp = client.get(url).send().await?;
                resp.bytes().await
            }
        };
        // Ten chunks 150 ms apart: well past the idle timeout in total, never idle that long.
        let trickle = server(vec![b"x".to_vec(); 10], Duration::from_millis(150)).await;
        assert_eq!(read_all(trickle).await.unwrap().len(), 10);
        let stall = server(vec![b"x".to_vec(); 2], Duration::from_millis(1200)).await;
        assert!(read_all(stall).await.is_err());
    }
}
