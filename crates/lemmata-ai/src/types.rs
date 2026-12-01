//! Shared conversation, attachment, tool activity, approval, checkpoint, and streaming types.

use crate::config::{AiProfile, ComposerMode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Attachment {
    File {
        path: String,
    },
    Selection {
        path: String,
        start_line: usize,
        end_line: usize,
        text: String,
    },
    Diagnostic {
        file: Option<String>,
        line: Option<u32>,
        severity: String,
        message: String,
    },
    Section {
        file: String,
        title: String,
        line: usize,
    },
    PdfPage {
        /// 1-based page number.
        page: usize,
        /// Base64-encoded PNG image rendered by `hayro` (omitted when serialized to disk history).
        #[serde(default, skip_serializing)]
        png_base64: Option<String>,
    },
}

impl Attachment {
    pub fn chip_label(&self) -> String {
        match self {
            Self::File { path } => basename(path).to_owned(),
            Self::Selection {
                path,
                start_line,
                end_line,
                ..
            } => {
                if start_line == end_line {
                    format!("{}:{start_line}", basename(path))
                } else {
                    format!("{}:{start_line}-{end_line}", basename(path))
                }
            }
            Self::Diagnostic {
                file,
                line,
                severity,
                ..
            } => match (file, line) {
                (Some(f), Some(l)) => format!("{severity} {}:{l}", basename(f)),
                (Some(f), None) => format!("{severity} {}", basename(f)),
                _ => severity.clone(),
            },
            Self::Section { title, .. } => format!("§ {title}"),
            Self::PdfPage { page, .. } => format!("Page {page}"),
        }
    }
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolCallStatus {
    Running,
    Done,
    Error,
    Denied,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    #[serde(default)]
    pub args_preview: String,
    #[serde(default)]
    pub output_preview: String,
    pub status: ToolCallStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalRisk {
    Delete,
    Config,
    Git,
    Shell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub id: String,
    pub tool_name: String,
    pub summary: String,
    pub detail: String,
    pub risk: ApprovalRisk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    Allow,
    Deny,
}

/// Snapshot of touched files immediately before a turn mutates them, enabling one-click Restore.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    pub id: String,
    pub label: String,
    /// Relative path -> original file content before the turn (`None` if the file was newly created).
    pub files: BTreeMap<String, Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub role: Role,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thinking: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<Checkpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Message {
    pub fn user(text: impl Into<String>, attachments: Vec<Attachment>) -> Self {
        Self {
            role: Role::User,
            text: text.into(),
            thinking: String::new(),
            attachments,
            tool_calls: Vec::new(),
            checkpoint: None,
            error: None,
        }
    }

    pub fn assistant() -> Self {
        Self {
            role: Role::Assistant,
            text: String::new(),
            thinking: String::new(),
            attachments: Vec::new(),
            tool_calls: Vec::new(),
            checkpoint: None,
            error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub title: String,
    pub updated_unix_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session_id: Option<String>,
    pub messages: Vec<Message>,
}

impl Thread {
    pub fn new(id: impl Into<String>, now_unix_secs: u64) -> Self {
        Self {
            id: id.into(),
            title: "New thread".into(),
            updated_unix_secs: now_unix_secs,
            harness_session_id: None,
            messages: Vec::new(),
        }
    }
}

/// Lightweight automatic project context sent with each turn.
#[derive(Clone, Debug, Default)]
pub struct AutoContext {
    pub project_name: String,
    pub main_file: Option<String>,
    pub active_file: Option<String>,
    pub cursor_line: Option<usize>,
    pub open_tabs: Vec<String>,
    pub outline_summary: Vec<String>,
    pub build_status: String,
    pub error_count: usize,
    pub warning_count: usize,
    pub project_instructions: Option<String>,
}

/// Input to [`crate::run_turn`].
#[derive(Clone, Debug)]
pub struct TurnRequest {
    pub profile: AiProfile,
    pub api_key: Option<String>,
    pub mode: ComposerMode,
    pub trusted: bool,
    pub project_root: std::path::PathBuf,
    pub auto_context: AutoContext,
    pub history: Vec<Message>,
    pub user_prompt: String,
    pub attachments: Vec<Attachment>,
    pub harness_session_id: Option<String>,
    /// URL + bearer token of Lemmata's embedded MCP bridge (for local harnesses).
    pub mcp_url: Option<String>,
    pub mcp_token: Option<String>,
}

/// Streaming events emitted from an active turn back to the UI thread.
#[derive(Clone, Debug)]
pub enum StreamEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolStarted(ToolCallEntry),
    ToolFinished {
        id: String,
        status: ToolCallStatus,
        output_preview: String,
    },
    HarnessSessionId(String),
    Error(String),
    Done,
}
