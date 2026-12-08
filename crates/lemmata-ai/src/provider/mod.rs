//! Unified provider dispatcher, system prompt builder, and local CLI harness detection.

pub mod acp;
pub mod api;
pub mod claude;
mod harness;
pub mod models;

pub use models::{ModelInfo, immediate_models, list_models};

use crate::config::{ComposerMode, ProviderKind, effective_mode};
use crate::tools::{ToolBridge, ToolPolicy, policy_for};
use crate::types::{ApprovalDecision, ApprovalRequest, Attachment, StreamEvent, TurnRequest};
use crate::{Error, Result};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

/// A local CLI harness detected on the host `PATH`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedHarness {
    pub id: &'static str,
    pub label: &'static str,
    pub binary: &'static str,
    pub kind: ProviderKind,
    pub default_args: &'static [&'static str],
    pub path: Option<PathBuf>,
}

/// Probes host `PATH` (with AppImage entries stripped) for known local AI CLI harnesses.
pub fn detect_harnesses() -> Vec<DetectedHarness> {
    let host_path = lemmata_env::host_path();
    let find = |bin: &str| -> Option<PathBuf> {
        match &host_path {
            Some(p) => which::which_in(bin, Some(p), ".").ok(),
            None => which::which(bin).ok(),
        }
    };
    vec![
        DetectedHarness {
            id: "claude-code",
            label: "Claude Code",
            binary: "claude",
            kind: ProviderKind::ClaudeCode,
            default_args: &[],
            path: find("claude"),
        },
        DetectedHarness {
            id: "gemini-cli",
            label: "Gemini CLI (ACP)",
            binary: "gemini",
            kind: ProviderKind::Acp,
            default_args: &["--experimental-acp"],
            path: find("gemini"),
        },
        DetectedHarness {
            id: "codex-cli",
            label: "Codex CLI (ACP)",
            binary: "codex",
            kind: ProviderKind::Acp,
            default_args: &["acp"],
            path: find("codex"),
        },
        DetectedHarness {
            id: "opencode",
            label: "OpenCode (ACP)",
            binary: "opencode",
            kind: ProviderKind::Acp,
            default_args: &["acp"],
            path: find("opencode"),
        },
    ]
}

/// Builds the LaTeX-aware system prompt with lightweight automatic workspace context.
pub fn build_system_prompt(req: &TurnRequest) -> String {
    let ctx = &req.auto_context;
    let mode_desc = match req.mode {
        ComposerMode::Ask => {
            "Mode: ASK (read-only). Answer questions and explain fixes without modifying files."
        }
        ComposerMode::Agent => {
            "Mode: AGENT. You may inspect files, edit live buffers via edit_file/create_file, compile via build_project, look up citations, inspect rendered PDF pages, and navigate via SyncTeX. Destructive or config/Git/shell actions require user approval."
        }
    };
    let mut s = format!(
        "You are Lemmata's integrated LaTeX assistant.\n\
         {mode_desc}\n\
         Project: {name}\n\
         Main file: {main}\n\
         Active file: {active}{cursor}\n\
         Open tabs: {tabs}\n\
         Build status: {build} ({errs} errors, {warns} warnings)\n",
        name = ctx.project_name,
        main = ctx.main_file.as_deref().unwrap_or("(unknown)"),
        active = ctx.active_file.as_deref().unwrap_or("(none)"),
        cursor = ctx
            .cursor_line
            .map(|l| format!(" (line {l})"))
            .unwrap_or_default(),
        tabs = if ctx.open_tabs.is_empty() {
            "(none)".into()
        } else {
            ctx.open_tabs.join(", ")
        },
        build = ctx.build_status,
        errs = ctx.error_count,
        warns = ctx.warning_count,
    );
    if !ctx.outline_summary.is_empty() {
        s.push_str("Outline:\n");
        for item in ctx.outline_summary.iter().take(40) {
            s.push_str("- ");
            s.push_str(item);
            s.push('\n');
        }
    }
    if let Some(instr) = &ctx.project_instructions {
        s.push_str("\nProject instructions:\n");
        s.push_str(instr);
        s.push('\n');
    }
    s.push_str(
        "\nGuidelines:\n\
         - Always read live buffers via tools rather than guessing file contents.\n\
         - Keep edits minimal and idiomatic for LaTeX; preserve macros, labels, and citations.\n\
         - After editing LaTeX, call build_project if needed to verify compilation; stop after at most 3 fix iterations.\n\
         - Cite file paths and line numbers clearly in your final response.\n",
    );
    s
}

/// Formats text attachments into a concise prefix for the user prompt.
pub fn format_attachments_text(attachments: &[Attachment]) -> String {
    let mut out = String::new();
    for att in attachments {
        match att {
            Attachment::File { path } => {
                out.push_str(&format!("[Attached file: {path}]\n"));
            }
            Attachment::Selection {
                path,
                start_line,
                end_line,
                text,
            } => {
                out.push_str(&format!(
                    "[Selected lines {start_line}-{end_line} of {path}]\n```latex\n{text}\n```\n"
                ));
            }
            Attachment::Diagnostic {
                file,
                line,
                severity,
                message,
            } => {
                let loc = match (file, line) {
                    (Some(f), Some(l)) => format!("{f}:{l}"),
                    (Some(f), None) => f.clone(),
                    _ => "project".into(),
                };
                out.push_str(&format!("[Diagnostic ({severity}) at {loc}]: {message}\n"));
            }
            Attachment::Section { file, title, line } => {
                out.push_str(&format!(
                    "[Attached section: \"{title}\" in {file}:{line}]\n"
                ));
            }
            Attachment::PdfPage { page, .. } => {
                out.push_str(&format!("[Attached rendered PDF page {page}]\n"));
            }
        }
    }
    out
}

/// Enforces tool policy and asks the user for approval when a tool is gated.
pub(crate) async fn execute_with_policy(
    bridge: &dyn ToolBridge,
    mode: ComposerMode,
    trusted: bool,
    allow_shell: bool,
    name: &str,
    args: serde_json::Value,
    call_id: &str,
) -> (crate::tools::ToolOutput, bool) {
    if name == "run_shell" && !allow_shell {
        return (
            crate::tools::ToolOutput::err(
                "Shell commands are disabled for this AI profile. Enable 'Allow shell commands' in Preferences -> AI.",
            ),
            true,
        );
    }
    let mut policy = policy_for(name);
    if matches!(name, "edit_file" | "create_file")
        && let Some(path) = args.get("path").and_then(|v| v.as_str())
        && crate::tools::is_sensitive_write_path(path)
    {
        policy = ToolPolicy::ApprovalGated(crate::types::ApprovalRisk::Config);
    }
    match policy {
        ToolPolicy::ReadOnly => (bridge.execute(name, args).await, false),
        ToolPolicy::AgentAuto => {
            if !trusted || mode != ComposerMode::Agent {
                return (
                    crate::tools::ToolOutput::err(
                        "Write/build tools are blocked in Ask mode or restricted projects.",
                    ),
                    true,
                );
            }
            (bridge.execute(name, args).await, false)
        }
        ToolPolicy::ApprovalGated(risk) => {
            if !trusted || mode != ComposerMode::Agent {
                return (
                    crate::tools::ToolOutput::err(
                        "Gated tools require Agent mode in a trusted project.",
                    ),
                    true,
                );
            }
            let detail = serde_json::to_string_pretty(&args).unwrap_or_default();
            let summary = summarize_tool(name, &args);
            let decision = bridge
                .request_approval(ApprovalRequest {
                    id: call_id.to_owned(),
                    tool_name: name.to_owned(),
                    summary,
                    detail,
                    risk,
                })
                .await;
            match decision {
                ApprovalDecision::Allow => (bridge.execute(name, args).await, false),
                ApprovalDecision::Deny => (
                    crate::tools::ToolOutput::err("User denied this action."),
                    true,
                ),
            }
        }
    }
}

pub(crate) fn summarize_tool(name: &str, args: &serde_json::Value) -> String {
    let str_arg = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("");
    match name {
        "read_file" => format!("Read {}", str_arg("path")),
        "edit_file" => format!("Edit {}", str_arg("path")),
        "create_file" => format!("Create {}", str_arg("path")),
        "delete_file" => format!("Delete {}", str_arg("path")),
        "list_files" => "List project files".into(),
        "search_project" => format!("Search \"{}\"", str_arg("query")),
        "get_outline" => "Read document outline".into(),
        "get_diagnostics" => "Inspect build diagnostics".into(),
        "get_raw_log" => "Read TeX log".into(),
        "build_project" => "Compile LaTeX project".into(),
        "render_pdf_page" => format!(
            "Render PDF page {}",
            args.get("page").and_then(|v| v.as_u64()).unwrap_or(1)
        ),
        "synctex_lookup" => format!("SyncTeX {}", str_arg("path")),
        "search_bib" => format!("Search .bib for \"{}\"", str_arg("query")),
        "lookup_citation" => format!("Look up citation \"{}\"", str_arg("query")),
        "insert_citation" => "Insert citation into .bib".into(),
        "add_package" => format!("Add \\usepackage{{{}}}", str_arg("package")),
        "navigate" => format!("Open {}", str_arg("path")),
        "add_comment" => format!("Add review comment in {}", str_arg("path")),
        "edit_project_config" => "Update lemmata.toml".into(),
        "create_snapshot" => format!("Create snapshot \"{}\"", str_arg("label")),
        "git_commit" => format!("Git commit \"{}\"", str_arg("message")),
        "run_shell" => format!("Run `{}`", str_arg("command")),
        _ => name.to_owned(),
    }
}

/// Runs a single conversational/agentic turn against whichever backend the profile specifies.
pub async fn run_turn(
    mut req: TurnRequest,
    bridge: Arc<dyn ToolBridge>,
    tx: UnboundedSender<StreamEvent>,
    cancel: watch::Receiver<bool>,
) -> Result<()> {
    let (eff_mode, reason) = effective_mode(req.mode, req.trusted, Some(req.profile.kind));
    if !req.trusted && req.profile.kind.is_local_harness() {
        return Err(Error::Disabled(
            reason
                .unwrap_or("Local harnesses are disabled in restricted projects.")
                .into(),
        ));
    }
    req.mode = eff_mode;

    let res = match req.profile.kind {
        ProviderKind::Anthropic
        | ProviderKind::OpenAi
        | ProviderKind::OpenAiCompatible
        | ProviderKind::Gemini => api::run_api_turn(req, bridge, tx.clone(), cancel).await,
        ProviderKind::ClaudeCode => claude::run_claude_turn(req, tx.clone(), cancel).await,
        ProviderKind::Acp => acp::run_acp_turn(req, bridge, tx.clone(), cancel).await,
    };

    match res {
        Ok(()) => {
            let _ = tx.send(StreamEvent::Done);
            Ok(())
        }
        Err(Error::Cancelled) => {
            let _ = tx.send(StreamEvent::Done);
            Err(Error::Cancelled)
        }
        Err(e) => {
            let _ = tx.send(StreamEvent::Error(e.to_string()));
            let _ = tx.send(StreamEvent::Done);
            Err(e)
        }
    }
}
