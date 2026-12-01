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

fn http_client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| Error::Provider(format!("HTTP client error: {e}")))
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
            "max_tokens": 4096,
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
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim().to_owned();
                buf.drain(..=pos);
                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                if data == "[DONE]" {
                    continue;
                }
                let Ok(ev) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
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

    Ok(())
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
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim().to_owned();
                buf.drain(..=pos);
                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                if data == "[DONE]" {
                    continue;
                }
                let Ok(ev) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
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

    Ok(())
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
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            if *cancel.borrow() {
                return Err(Error::Cancelled);
            }
            let bytes = chunk.map_err(|e| Error::Provider(format!("Stream error: {e}")))?;
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim().to_owned();
                buf.drain(..=pos);
                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                let Ok(ev) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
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

    Ok(())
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
