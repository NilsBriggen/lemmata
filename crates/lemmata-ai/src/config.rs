//! AI configuration, provider profiles, disablement checks, and trust-boundary enforcement.

use serde::{Deserialize, Serialize};

/// Which backend transport a profile uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    /// Direct Anthropic Messages API.
    Anthropic,
    /// Direct OpenAI API.
    OpenAi,
    /// Any OpenAI-compatible HTTP endpoint (Ollama, LM Studio, vLLM, OpenRouter, institutional proxy).
    OpenAiCompatible,
    /// Direct Google Gemini API.
    Gemini,
    /// Local Claude Code CLI (`claude -p --input-format stream-json --output-format stream-json`).
    ClaudeCode,
    /// Generic Agent Client Protocol (ACP) harness over stdio JSON-RPC (Gemini CLI, Codex, OpenCode, custom).
    Acp,
}

impl ProviderKind {
    pub const ALL: [Self; 6] = [
        Self::ClaudeCode,
        Self::Acp,
        Self::Anthropic,
        Self::OpenAi,
        Self::OpenAiCompatible,
        Self::Gemini,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic API",
            Self::OpenAi => "OpenAI API",
            Self::OpenAiCompatible => "OpenAI-compatible (Ollama / custom)",
            Self::Gemini => "Google Gemini API",
            Self::ClaudeCode => "Claude Code (local CLI)",
            Self::Acp => "ACP harness (Gemini CLI / Codex / custom)",
        }
    }

    pub fn is_local_harness(self) -> bool {
        matches!(self, Self::ClaudeCode | Self::Acp)
    }

    pub fn needs_api_key(self) -> bool {
        matches!(self, Self::Anthropic | Self::OpenAi | Self::Gemini)
    }

    pub fn default_env_var(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::OpenAi => Some("OPENAI_API_KEY"),
            // Local/custom OpenAI-compatible servers (e.g. Ollama over plain http://localhost)
            // must not inherit OPENAI_API_KEY by default.
            Self::OpenAiCompatible => None,
            Self::Gemini => Some("GEMINI_API_KEY"),
            Self::ClaudeCode | Self::Acp => None,
        }
    }

    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("https://api.anthropic.com"),
            Self::OpenAi => Some("https://api.openai.com/v1"),
            Self::OpenAiCompatible => Some("http://localhost:11434/v1"),
            Self::Gemini => Some("https://generativelanguage.googleapis.com"),
            Self::ClaudeCode | Self::Acp => None,
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-sonnet-4-6",
            Self::OpenAi => "gpt-5",
            Self::OpenAiCompatible => "qwen2.5:14b",
            Self::Gemini => "gemini-2.5-pro",
            Self::ClaudeCode => "default",
            Self::Acp => "default",
        }
    }

    pub fn default_binary(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => Some("claude"),
            Self::Acp => Some("gemini"),
            _ => None,
        }
    }
}

/// Composer autonomy mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComposerMode {
    /// Strictly read-only: no buffer edits, file mutations, builds, or shell execution.
    Ask,
    /// Auto-runs reads, reversible live-buffer edits (with hunk review), builds, and citations;
    /// prompts before file delete, lemmata.toml edits, Git commits, snapshots, or shell commands.
    #[default]
    Agent,
}

/// One configured provider or local harness profile.
/// API keys are never serialized here; they live in the OS keychain via [`crate::SecretStore`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiProfile {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Override binary path for local harnesses (e.g. `/usr/local/bin/claude` or `opencode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// Extra CLI args for ACP harnesses (e.g. `["--experimental-acp"]` or `["acp"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Optional environment variable name for API key fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
    /// Allow approval-gated shell commands in trusted projects.
    #[serde(default)]
    pub allow_shell: bool,
}

impl AiProfile {
    pub fn preset(id: impl Into<String>, kind: ProviderKind) -> Self {
        let name = match kind {
            ProviderKind::ClaudeCode => "Claude Code",
            ProviderKind::Acp => "ACP Harness",
            ProviderKind::Anthropic => "Anthropic",
            ProviderKind::OpenAi => "OpenAI",
            ProviderKind::OpenAiCompatible => "Local / Ollama",
            ProviderKind::Gemini => "Google Gemini",
        };
        let args = match kind {
            ProviderKind::Acp => vec!["--experimental-acp".into()],
            _ => Vec::new(),
        };
        Self {
            id: id.into(),
            name: name.into(),
            kind,
            model: kind.default_model().into(),
            base_url: kind.default_base_url().map(str::to_owned),
            binary: kind.default_binary().map(str::to_owned),
            args,
            env_var: kind.default_env_var().map(str::to_owned),
            allow_shell: false,
        }
    }
}

/// App-wide AI settings stored in `settings.json`.
/// Off by default (`enabled: false`), producing zero UI footprint or network activity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSettings {
    /// Master kill switch. False by default.
    #[serde(default)]
    pub enabled: bool,
    /// Machine-local list of canonical project keys (`trust_key`) where AI is disabled.
    #[serde(default)]
    pub disabled_projects: Vec<String>,
    /// Configured provider/harness profiles.
    #[serde(default)]
    pub profiles: Vec<AiProfile>,
    /// Currently selected profile id.
    #[serde(default)]
    pub active_profile: Option<String>,
    /// Expose the live window's MCP bridge to external `lemmata mcp` CLI processes via a 0600 token file.
    #[serde(default)]
    pub external_mcp: bool,
    /// When external MCP is enabled, also allow gated tools (delete, git commit, lemmata.toml, shell) via in-app prompt.
    #[serde(default)]
    pub external_mcp_allow_gated: bool,
    /// Width of the left AI sidebar panel in logical pixels.
    #[serde(default = "default_ai_sidebar_width")]
    pub sidebar_width: f64,
}

fn default_ai_sidebar_width() -> f64 {
    360.0
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            disabled_projects: Vec::new(),
            profiles: Vec::new(),
            active_profile: None,
            external_mcp: false,
            external_mcp_allow_gated: false,
            sidebar_width: default_ai_sidebar_width(),
        }
    }
}

/// Why AI is unavailable in a given workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisableReason {
    /// Master switch in Preferences -> AI is off.
    AppDisabled,
    /// Disabled machine-locally for this project in settings.json.
    ProjectLocalDisabled,
    /// Locked off in the repository's `lemmata.toml` (`[ai] disabled = true`).
    ProjectConfigDisabled,
}

impl AiSettings {
    /// Returns `None` if AI is enabled for this project, or the specific reason it is disabled.
    pub fn disabled_reason(
        &self,
        project_trust_key: &str,
        project_toml_disabled: bool,
    ) -> Option<DisableReason> {
        if !self.enabled {
            return Some(DisableReason::AppDisabled);
        }
        if project_toml_disabled {
            return Some(DisableReason::ProjectConfigDisabled);
        }
        if self
            .disabled_projects
            .iter()
            .any(|k| k == project_trust_key)
        {
            return Some(DisableReason::ProjectLocalDisabled);
        }
        None
    }

    pub fn is_enabled_for(&self, project_trust_key: &str, project_toml_disabled: bool) -> bool {
        self.disabled_reason(project_trust_key, project_toml_disabled)
            .is_none()
    }

    pub fn active(&self) -> Option<&AiProfile> {
        if let Some(id) = &self.active_profile
            && let Some(p) = self.profiles.iter().find(|p| &p.id == id)
        {
            return Some(p);
        }
        self.profiles.first()
    }

    pub fn set_project_disabled(&mut self, project_trust_key: &str, disabled: bool) {
        self.disabled_projects.retain(|k| k != project_trust_key);
        if disabled {
            self.disabled_projects.push(project_trust_key.to_owned());
        }
    }
}

/// Enforces Lemmata's Restricted project trust boundary.
///
/// In a Restricted (untrusted) project:
/// - Composer mode is forced to [`ComposerMode::Ask`] (read-only).
/// - Local CLI harnesses (`ClaudeCode`, `Acp`) are blocked because they may load untrusted
///   project hooks or config files in the working directory.
pub fn effective_mode(
    requested: ComposerMode,
    trusted: bool,
    provider: Option<ProviderKind>,
) -> (ComposerMode, Option<&'static str>) {
    if !trusted {
        if provider.is_some_and(ProviderKind::is_local_harness) {
            return (
                ComposerMode::Ask,
                Some(
                    "Local harnesses are disabled in restricted projects. Trust this project or pick a direct API profile.",
                ),
            );
        }
        if requested == ComposerMode::Agent {
            return (
                ComposerMode::Ask,
                Some(
                    "Restricted project: AI is locked to read-only Ask mode until you trust this folder.",
                ),
            );
        }
    }
    (requested, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_by_default() {
        let s = AiSettings::default();
        assert!(!s.enabled);
        assert_eq!(
            s.disabled_reason("/proj", false),
            Some(DisableReason::AppDisabled)
        );
    }

    #[test]
    fn toml_lock_overrides_enabled() {
        let s = AiSettings {
            enabled: true,
            ..Default::default()
        };
        assert_eq!(
            s.disabled_reason("/proj", true),
            Some(DisableReason::ProjectConfigDisabled)
        );
        assert!(!s.is_enabled_for("/proj", true));
    }

    #[test]
    fn machine_local_disable_works() {
        let mut s = AiSettings {
            enabled: true,
            ..Default::default()
        };
        s.set_project_disabled("/proj", true);
        assert_eq!(
            s.disabled_reason("/proj", false),
            Some(DisableReason::ProjectLocalDisabled)
        );
        assert!(s.is_enabled_for("/other", false));
    }

    #[test]
    fn restricted_project_locks_to_ask_and_blocks_harnesses() {
        let (mode, msg) = effective_mode(ComposerMode::Agent, false, Some(ProviderKind::Anthropic));
        assert_eq!(mode, ComposerMode::Ask);
        assert!(msg.is_some());

        let (mode, msg) = effective_mode(ComposerMode::Ask, false, Some(ProviderKind::ClaudeCode));
        assert_eq!(mode, ComposerMode::Ask);
        assert!(msg.unwrap().contains("Local harnesses"));
    }
}
