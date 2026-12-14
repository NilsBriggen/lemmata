//! Unified tool definitions, policy classification, and the `ToolBridge` trait shared by
//! direct API agents, the loopback MCP server, and ACP client callbacks.

use crate::config::ComposerMode;
use crate::types::{ApprovalDecision, ApprovalRequest, ApprovalRisk};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;

/// Policy tier for a Lemmata tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolPolicy {
    /// Allowed in both Ask and Agent modes (and in Restricted projects via Direct APIs).
    ReadOnly,
    /// Allowed automatically in Agent mode for Trusted projects; blocked in Ask / Restricted.
    AgentAuto,
    /// Requires explicit user approval in Trusted projects; blocked in Ask / Restricted.
    ApprovalGated(ApprovalRisk),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    #[serde(skip)]
    pub policy: Option<ToolPolicy>,
}

/// Output of a tool invocation.
#[derive(Clone, Debug)]
pub struct ToolOutput {
    pub text: String,
    /// Optional PNG base64 image (e.g. from `render_pdf_page`) for vision-capable models.
    pub image_png_base64: Option<String>,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            image_png_base64: None,
            is_error: false,
        }
    }

    pub fn ok_with_image(text: impl Into<String>, png_base64: String) -> Self {
        Self {
            text: text.into(),
            image_png_base64: Some(png_base64),
            is_error: false,
        }
    }

    pub fn err(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            image_png_base64: None,
            is_error: true,
        }
    }
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Implemented by the Lemmata workspace to execute tool calls against live buffers and crates.
pub trait ToolBridge: Send + Sync {
    fn execute(&self, name: &str, args: Value) -> BoxFuture<'_, ToolOutput>;
    fn request_approval(&self, req: ApprovalRequest) -> BoxFuture<'_, ApprovalDecision>;
}

/// Returns `true` if writing to `rel_path` could influence builds, Git hooks, project config,
/// or agent instructions (matched case-insensitively at any depth, matching `runs_programs`).
pub fn is_sensitive_write_path(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    // Normalize `.`/`..` lexically first: `x/../.git/hooks/pre-commit` must be classified
    // like `.git/hooks/pre-commit`, and a path escaping the root is never "safe".
    let mut parts: Vec<&str> = Vec::new();
    for seg in norm.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return true;
                }
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return true;
    }
    for seg in &parts {
        if seg.eq_ignore_ascii_case(".git")
            || seg.eq_ignore_ascii_case(".lemmata")
            || seg.eq_ignore_ascii_case(".claude")
        {
            return true;
        }
    }
    for seg in &parts {
        if seg.eq_ignore_ascii_case("latexmkrc")
            || seg.eq_ignore_ascii_case(".latexmkrc")
            || seg.eq_ignore_ascii_case("lemmata.toml")
            || seg.eq_ignore_ascii_case(".mcp.json")
            || seg.eq_ignore_ascii_case("agents.md")
            || seg.eq_ignore_ascii_case("claude.md")
        {
            return true;
        }
    }
    false
}

pub fn policy_for(name: &str) -> ToolPolicy {
    match name {
        "read_file" | "list_files" | "search_project" | "get_outline" | "get_diagnostics"
        | "get_raw_log" | "render_pdf_page" | "synctex_lookup" | "search_bib"
        | "lookup_citation" | "get_git_status" | "get_git_diff" | "list_comments" => {
            ToolPolicy::ReadOnly
        }

        "edit_file" | "create_file" | "build_project" | "insert_citation" | "add_package"
        | "navigate" | "add_comment" | "reply_comment" | "resolve_comment" => ToolPolicy::AgentAuto,

        "delete_file" => ToolPolicy::ApprovalGated(ApprovalRisk::Delete),
        "edit_project_config" => ToolPolicy::ApprovalGated(ApprovalRisk::Config),
        "create_snapshot" | "git_commit" => ToolPolicy::ApprovalGated(ApprovalRisk::Git),
        "run_shell" => ToolPolicy::ApprovalGated(ApprovalRisk::Shell),

        _ => ToolPolicy::ApprovalGated(ApprovalRisk::Shell),
    }
}

/// Checks whether a tool is visible/callable under the current mode, trust, and shell opt-in.
pub fn is_tool_allowed(
    name: &str,
    mode: ComposerMode,
    trusted: bool,
    allow_shell: bool,
    allow_gated: bool,
) -> bool {
    let policy = policy_for(name);
    if name == "run_shell" && !allow_shell {
        return false;
    }
    match policy {
        ToolPolicy::ReadOnly => true,
        ToolPolicy::AgentAuto => trusted && mode == ComposerMode::Agent,
        ToolPolicy::ApprovalGated(_) => trusted && mode == ComposerMode::Agent && allow_gated,
    }
}

/// Returns the full catalog of Lemmata tools filtered by the active policy.
pub fn tools_for(
    mode: ComposerMode,
    trusted: bool,
    allow_shell: bool,
    allow_gated: bool,
) -> Vec<ToolSpec> {
    all_tools()
        .into_iter()
        .filter(|t| is_tool_allowed(t.name, mode, trusted, allow_shell, allow_gated))
        .collect()
}

pub fn all_tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read_file",
            description: "Read a project file from Lemmata's live buffer (includes unsaved edits), optionally sliced by 1-based line range.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative path inside the project" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                },
                "required": ["path"]
            }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "list_files",
            description: "List all files in the current Lemmata project.",
            input_schema: json!({ "type": "object", "properties": {} }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "search_project",
            description: "Search across live buffers and project text files for a query string.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "case_sensitive": { "type": "boolean" }
                },
                "required": ["query"]
            }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "get_outline",
            description: "Return the LaTeX section outline, labels, and word counts of the project.",
            input_schema: json!({ "type": "object", "properties": {} }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "get_diagnostics",
            description: "Return parsed LaTeX build errors, warnings, and plain-language fix hints from the latest build.",
            input_schema: json!({ "type": "object", "properties": {} }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "get_raw_log",
            description: "Return the tail of the raw TeX build log from the latest build.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "max_lines": { "type": "integer", "minimum": 10, "maximum": 1000 }
                }
            }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "render_pdf_page",
            description: "Render a 1-based page of the compiled PDF as a PNG image so you can inspect layout, math, figures, or overflows visually.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "page": { "type": "integer", "minimum": 1 }
                },
                "required": ["page"]
            }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "synctex_lookup",
            description: "Jump or map between a source file:line and its compiled PDF page via SyncTeX.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer", "minimum": 1 }
                },
                "required": ["path", "line"]
            }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "search_bib",
            description: "Search existing entries in the project's .bib files.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" }
                },
                "required": ["query"]
            }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "lookup_citation",
            description: "Look up a reference by DOI, arXiv ID, or Crossref title/author query using lemmata-bib.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "DOI, arXiv ID, or search query" }
                },
                "required": ["query"]
            }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "get_git_status",
            description: "Return the current Git branch and modified/untracked files in the project.",
            input_schema: json!({ "type": "object", "properties": {} }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "get_git_diff",
            description: "Return the current Git diff for the project or a specific file.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                }
            }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "list_comments",
            description: "List review comment threads in the project.",
            input_schema: json!({ "type": "object", "properties": {} }),
            policy: Some(ToolPolicy::ReadOnly),
        },
        ToolSpec {
            name: "edit_file",
            description: "Edit a project file in Lemmata's live buffer by replacing an exact old_text snippet with new_text (or replacing the entire file when old_text is omitted). Changes are immediately visible with Keep/Reject hunk review.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string", "description": "Exact existing snippet to replace. Omit to replace full content." },
                    "new_text": { "type": "string", "description": "Replacement text." }
                },
                "required": ["path", "new_text"]
            }),
            policy: Some(ToolPolicy::AgentAuto),
        },
        ToolSpec {
            name: "create_file",
            description: "Create a new text file in the project and open it in Lemmata.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
            policy: Some(ToolPolicy::AgentAuto),
        },
        ToolSpec {
            name: "build_project",
            description: "Save live buffers and compile the LaTeX project, returning the build status and diagnostics.",
            input_schema: json!({ "type": "object", "properties": {} }),
            policy: Some(ToolPolicy::AgentAuto),
        },
        ToolSpec {
            name: "insert_citation",
            description: "Append a BibTeX entry to the project's .bib file (avoiding duplicates) and return its citation key.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "bibtex": { "type": "string" },
                    "bib_file": { "type": "string", "description": "Optional target .bib path" }
                },
                "required": ["bibtex"]
            }),
            policy: Some(ToolPolicy::AgentAuto),
        },
        ToolSpec {
            name: "add_package",
            description: "Insert \\usepackage{name} into the main LaTeX file preamble if not already present.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "package": { "type": "string" }
                },
                "required": ["package"]
            }),
            policy: Some(ToolPolicy::AgentAuto),
        },
        ToolSpec {
            name: "navigate",
            description: "Open a file in Lemmata and jump to a 1-based line (and optionally sync the PDF view).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer", "minimum": 1 },
                    "sync_pdf": { "type": "boolean" }
                },
                "required": ["path"]
            }),
            policy: Some(ToolPolicy::AgentAuto),
        },
        ToolSpec {
            name: "add_comment",
            description: "Add a review comment thread anchored to a file and 1-based line.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer", "minimum": 1 },
                    "text": { "type": "string" }
                },
                "required": ["path", "line", "text"]
            }),
            policy: Some(ToolPolicy::AgentAuto),
        },
        ToolSpec {
            name: "delete_file",
            description: "Move a project file to trash (requires user approval).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                },
                "required": ["path"]
            }),
            policy: Some(ToolPolicy::ApprovalGated(ApprovalRisk::Delete)),
        },
        ToolSpec {
            name: "edit_project_config",
            description: "Update safe lemmata.toml settings such as engine, draft, spellcheck, or include_only (requires user approval; never enables shell_escape).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "engine": { "type": "string", "enum": ["pdflatex", "xelatex", "lualatex", "tectonic"] },
                    "draft": { "type": "boolean" },
                    "spellcheck": { "type": "string" },
                    "include_only": { "type": "array", "items": { "type": "string" } }
                }
            }),
            policy: Some(ToolPolicy::ApprovalGated(ApprovalRisk::Config)),
        },
        ToolSpec {
            name: "create_snapshot",
            description: "Create a named Lemmata History snapshot of the project (requires user approval).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "label": { "type": "string" }
                },
                "required": ["label"]
            }),
            policy: Some(ToolPolicy::ApprovalGated(ApprovalRisk::Git)),
        },
        ToolSpec {
            name: "git_commit",
            description: "Stage project changes and create a Git commit (requires user approval).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string" }
                },
                "required": ["message"]
            }),
            policy: Some(ToolPolicy::ApprovalGated(ApprovalRisk::Git)),
        },
        ToolSpec {
            name: "run_shell",
            description: "Run a local shell command in the project directory (trusted projects only, opt-in, requires user approval).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" }
                },
                "required": ["command"]
            }),
            policy: Some(ToolPolicy::ApprovalGated(ApprovalRisk::Shell)),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_write_paths_are_detected_case_insensitively() {
        for p in [
            "lemmata.toml",
            "LEMMATA.TOML",
            "latexmkrc",
            ".latexmkrc",
            "chapters/LaTeXmKrC",
            "sub\\.latexmkrc",
            ".git/config",
            ".git/hooks/pre-commit",
            ".lemmata/build/foo",
            ".claude/settings.json",
            "AGENTS.md",
            "CLAUDE.md",
            ".mcp.json",
        ] {
            assert!(is_sensitive_write_path(p), "expected sensitive: {p}");
        }
        for safe in [
            "main.tex",
            "chapters/method.tex",
            "refs.bib",
            "figures/plot.tex",
            "chapters/../main.tex",
        ] {
            assert!(!is_sensitive_write_path(safe), "expected safe: {safe}");
        }
    }

    #[test]
    fn sensitive_paths_are_normalized_segment_wise() {
        for p in [
            "x/../.git/hooks/pre-commit",
            "chapters/../../.claude/settings.json",
            "/etc/.git/config",
            ".git/../.git/config",
            "a/../../outside", // escapes the root: treated as sensitive
            "sub/.lemmata/build",
        ] {
            assert!(is_sensitive_write_path(p), "expected sensitive: {p}");
        }
    }
}
