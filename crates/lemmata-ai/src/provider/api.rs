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
/// One SSE line (or an unterminated fragment) may be at most this long.
const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
/// Total bytes accepted from the streams of one turn before it is aborted.
const MAX_TURN_STREAM_BYTES: usize = 16 * 1024 * 1024;
/// Highest `tool_calls[].index` accepted from an OpenAI-compatible server.
const MAX_TOOL_CALL_INDEX: u64 = 64;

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

/// Appends a network chunk to the SSE buffer, enforcing the per-line and per-turn caps.
fn push_stream_bytes(buf: &mut Vec<u8>, turn_bytes: &mut usize, chunk: &[u8]) -> Result<()> {
    *turn_bytes = turn_bytes.saturating_add(chunk.len());
    if *turn_bytes > MAX_TURN_STREAM_BYTES {
        return Err(Error::Provider(format!(
            "The streamed reply exceeded {} MiB and was aborted.",
            MAX_TURN_STREAM_BYTES / (1024 * 1024)
        )));
    }
    buf.extend_from_slice(chunk);
    Ok(())
}

/// Fails when an unterminated SSE line grows past the cap (a slow-drip or hostile server).
fn check_stream_buffer(buf: &[u8]) -> Result<()> {
    if buf.len() > MAX_SSE_LINE_BYTES {
        return Err(Error::Provider(
            "A streamed line exceeded 1 MiB without a newline; aborting.".into(),
        ));
    }
    Ok(())
}

/// Parses streamed tool arguments, failing closed: a malformed non-empty payload is an
/// error the model must see, never silently `{}` (which would run a different command).
fn parse_tool_args(name: &str, raw: &str) -> std::result::Result<Value, String> {
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(raw).map_err(|e| {
        format!("Malformed arguments for tool `{name}`: {e}. The call was not executed.")
    })
}

type RawToolCall = (String, String, String);

/// Resolves the slot of a streamed OpenAI tool-call fragment, rejecting absurd indices
/// and appending a new call when a server omits `index`.
fn tool_call_slot(
    tool_calls: &mut Vec<RawToolCall>,
    index: Option<u64>,
    starts_new: bool,
) -> Result<usize> {
    let idx = match index {
        Some(i) => {
            if i > MAX_TOOL_CALL_INDEX {
                return Err(Error::Provider(format!(
                    "The server sent tool_calls[].index {i}, which is out of range."
                )));
            }
            i as usize
        }
        // Argument-only fragments continue the last call; an id/name starts a new one.
        None => {
            if starts_new || tool_calls.is_empty() {
                tool_calls.len()
            } else {
                tool_calls.len() - 1
            }
        }
    };
    while tool_calls.len() <= idx {
        tool_calls.push(RawToolCall::default());
    }
    Ok(idx)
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
        let mut turn_bytes = 0usize;
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            push_stream_bytes(&mut buf, &mut turn_bytes, &bytes)?;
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
            check_stream_buffer(&buf)?;
        }

        if cur_tool.is_some() {
            return Err(Error::Provider(
                "The Anthropic stream ended in the middle of a tool call; the reply is incomplete."
                    .into(),
            ));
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
            let args: Value = match parse_tool_args(&name, &raw_args) {
                Ok(args) => args,
                Err(msg) => {
                    // Fail closed: echo a placeholder block (the protocol requires a
                    // matching tool_result) but never execute the broken call.
                    assistant_blocks.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": {}
                    }));
                    let _ = tx.send(StreamEvent::ToolStarted(ToolCallEntry {
                        id: id.clone(),
                        name: name.clone(),
                        summary: format!("{name} (invalid arguments)"),
                        args_preview: truncate(&raw_args, 240),
                        output_preview: String::new(),
                        status: ToolCallStatus::Running,
                    }));
                    let _ = tx.send(StreamEvent::ToolFinished {
                        id: id.clone(),
                        status: ToolCallStatus::Error,
                        output_preview: msg.clone(),
                    });
                    tool_results.push(json!({
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": [{ "type": "text", "text": msg }],
                        "is_error": true
                    }));
                    continue;
                }
            };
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
        let mut turn_bytes = 0usize;
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            push_stream_bytes(&mut buf, &mut turn_bytes, &bytes)?;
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
                        let idx = tool_call_slot(
                            &mut tool_calls,
                            tc.get("index").and_then(|v| v.as_u64()),
                            tc.get("id").is_some()
                                || tc
                                    .get("function")
                                    .and_then(|f| f.get("name"))
                                    .and_then(|v| v.as_str())
                                    .is_some(),
                        )?;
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
            check_stream_buffer(&buf)?;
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
            let args: Value = match parse_tool_args(&name, &raw_args) {
                Ok(args) => args,
                Err(msg) => {
                    let _ = tx.send(StreamEvent::ToolStarted(ToolCallEntry {
                        id: cid.clone(),
                        name: name.clone(),
                        summary: format!("{name} (invalid arguments)"),
                        args_preview: truncate(&raw_args, 240),
                        output_preview: String::new(),
                        status: ToolCallStatus::Running,
                    }));
                    let _ = tx.send(StreamEvent::ToolFinished {
                        id: cid.clone(),
                        status: ToolCallStatus::Error,
                        output_preview: msg.clone(),
                    });
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": cid,
                        "content": msg
                    }));
                    continue;
                }
            };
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
        let mut turn_bytes = 0usize;
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            push_stream_bytes(&mut buf, &mut turn_bytes, &bytes)?;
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
            check_stream_buffer(&buf)?;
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

    #[tokio::test]
    async fn anthropic_stream_ending_mid_tool_call_fails_the_turn() {
        let body = concat!(
            "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"read_file\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"ma\"}}\n\n",
        );
        let (res, events) = anthropic_turn(vec![body.as_bytes().to_vec()]).await;
        let err = res.unwrap_err().to_string();
        assert!(err.contains("middle of a tool call"), "{err}");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolStarted(_))),
            "an incomplete tool call must not run"
        );
    }

    #[tokio::test]
    async fn anthropic_malformed_tool_arguments_are_not_executed() {
        let body = concat!(
            "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"read_file\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\n\n",
            "data: {\"type\":\"content_block_stop\"}\n\n",
        );
        let (_res, events) = anthropic_turn(vec![body.as_bytes().to_vec()]).await;
        let finished: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolFinished {
                    status,
                    output_preview,
                    ..
                } => Some((*status, output_preview.clone())),
                _ => None,
            })
            .collect();
        assert!(!finished.is_empty());
        assert!(
            finished.iter().all(|(s, _)| *s == ToolCallStatus::Error),
            "malformed arguments must never run: {finished:?}"
        );
        assert!(
            finished.iter().all(|(_, out)| !out.contains("ran:")),
            "the tool was executed with fallback arguments"
        );
    }

    #[tokio::test]
    async fn unterminated_sse_line_is_capped() {
        let (res, _) = anthropic_turn(vec![vec![b'a'; MAX_SSE_LINE_BYTES + 1]]).await;
        let err = res.unwrap_err().to_string();
        assert!(err.contains("1 MiB"), "{err}");
    }

    #[test]
    fn tool_call_slots_are_bounded_and_merge_argument_fragments() {
        let mut calls: Vec<RawToolCall> = Vec::new();
        // Absurd index from a hostile proxy is rejected instead of allocating.
        assert!(tool_call_slot(&mut calls, Some(1_000_000_000), true).is_err());
        // Missing index: an id starts a new call, argument-only fragments merge.
        let a = tool_call_slot(&mut calls, None, true).unwrap();
        let b = tool_call_slot(&mut calls, None, false).unwrap();
        assert_eq!((a, b), (0, 0));
        let c = tool_call_slot(&mut calls, None, true).unwrap();
        assert_eq!(c, 1);
        assert_eq!(calls.len(), 2);
        // An explicit index still bounds the vector.
        assert_eq!(tool_call_slot(&mut calls, Some(3), false).unwrap(), 3);
        assert_eq!(calls.len(), 4);
    }

    #[test]
    fn parse_tool_args_fails_closed_on_malformed_json() {
        assert_eq!(parse_tool_args("read_file", "").unwrap(), json!({}));
        assert_eq!(parse_tool_args("read_file", "  ").unwrap(), json!({}));
        assert_eq!(
            parse_tool_args("read_file", r#"{"path":"a.tex"}"#).unwrap(),
            json!({ "path": "a.tex" })
        );
        let err = parse_tool_args("read_file", r#"{"path":"#).unwrap_err();
        assert!(
            err.contains("read_file") && err.contains("not executed"),
            "{err}"
        );
    }
}
