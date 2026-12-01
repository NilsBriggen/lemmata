//! Optional AI integration for Lemmata.
//!
//! Disabled by default at runtime (`AiSettings::default().enabled == false`).
//! Supports direct HTTP APIs (Anthropic, OpenAI, OpenAI-compatible/Ollama, Gemini),
//! local CLI harnesses (native Claude Code `stream-json` and generic ACP over stdio),
//! and an authenticated loopback HTTP MCP server for routing harness tool calls through
//! Lemmata's live buffers and project sandbox.

pub mod config;
pub mod mcp;
pub mod provider;
pub mod secrets;
pub mod sessions;
pub mod tools;
pub mod types;

pub use config::{
    AiProfile, AiSettings, ComposerMode, DisableReason, ProviderKind, effective_mode,
};
pub use mcp::{McpHandle, RuntimeDescriptor};
pub use provider::{
    DetectedHarness, ModelInfo, detect_harnesses, immediate_models, list_models, run_turn,
};
pub use secrets::{SecretStorage, SecretStore};
pub use sessions::{SessionStore, read_project_instructions};
pub use tools::{ToolBridge, ToolPolicy, ToolSpec, all_tools, policy_for};
pub use types::{
    ApprovalDecision, ApprovalRequest, ApprovalRisk, Attachment, Checkpoint, Message, Role,
    StreamEvent, Thread, ToolCallEntry, ToolCallStatus, TurnRequest,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("AI is disabled: {0}")]
    Disabled(String),
    #[error("No AI provider profile is configured")]
    NoProfile,
    #[error("Missing API key for {0}")]
    MissingKey(String),
    #[error("Provider error: {0}")]
    Provider(String),
    #[error("Harness error: {0}")]
    Harness(String),
    #[error("MCP error: {0}")]
    Mcp(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;
