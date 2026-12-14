//! Integrated AI sidebar panel, workspace tool bridge, live-buffer hunk review,
//! and embedded loopback MCP lifecycle.
//!
//! Completely dormant when `Settings::ai.enabled == false` or disabled for the project.

use super::{Tone, Workspace, ai_markdown, panels};
use crate::backend::{Backend, Msg};
use crate::icons;
use crate::panels::hunks::{self, Hunk};
use crate::paths::FileKey;
use crate::store::{Dirs, Settings};
use crate::theme::{self, Palette};
use crate::widgets::{Button, Kind, Size};
use eframe::egui::{
    self, CornerRadius, FontId, Margin, Rect, RichText, Stroke, StrokeKind, Ui, pos2, vec2,
};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use lemmata_ai::mcp::McpPolicy;
use lemmata_ai::tools::{BoxFuture, ToolBridge, ToolOutput};
use lemmata_ai::{
    ApprovalDecision, ApprovalRequest, Attachment, Checkpoint, ComposerMode, McpHandle, Message,
    Role, SecretStore, SessionStore, StreamEvent, Thread, ToolCallStatus, TurnRequest,
    effective_mode,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::{mpsc, oneshot, watch};

/// Process-wide OS keychain + session-memory secret store shared between Prefs and Workspace.
pub fn secret_store() -> Arc<SecretStore> {
    static STORE: OnceLock<Arc<SecretStore>> = OnceLock::new();
    STORE.get_or_init(|| Arc::new(SecretStore::new())).clone()
}

pub struct PendingApproval {
    pub req: ApprovalRequest,
    pub responder: Option<oneshot::Sender<ApprovalDecision>>,
}

/// Hunks for one file, keyed by the document version and baseline they were computed from.
pub struct HunkCache {
    path: FileKey,
    /// The editor instance the hunks were computed for: `Doc::version` is only unique within
    /// one `Doc`, so a re-opened file at the same version must not reuse them (F-05).
    editor_id: u64,
    doc_version: u64,
    base: String,
    hunks: Arc<Vec<Hunk>>,
    /// The editor lines the hunks cover, shared with the editor's `ai_diff_lines`.
    lines: Arc<HashSet<usize>>,
    /// Unique per computation, so a consumer can tell a reused list from a rebuilt one.
    generation: u64,
}

/// The editor lines (0-based) the hunks cover, for the in-editor shading set.
fn hunk_lines(hunks: &[Hunk]) -> HashSet<usize> {
    let mut lines = HashSet::new();
    for h in hunks {
        let count = h.new_text.lines().count().max(1);
        let start0 = h.line.saturating_sub(1);
        lines.extend(start0..start0 + count);
    }
    lines
}

/// Sends `StreamEvent::Done` when the turn task ends for any reason, including a panic or an
/// abort on shutdown, so the composer never stays stuck in the streaming state (AI-15).
struct DoneGuard(mpsc::UnboundedSender<StreamEvent>);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(StreamEvent::Done);
    }
}

pub struct AiState {
    pub threads: Vec<Thread>,
    pub active: usize,
    pub history_open: bool,
    pub composer: String,
    pub focus_composer: bool,
    pub attachments: Vec<Attachment>,
    pub mode: ComposerMode,
    pub streaming: bool,
    pub stream_rx: Option<mpsc::UnboundedReceiver<StreamEvent>>,
    pub cancel_tx: Option<watch::Sender<bool>>,
    pub approvals: Vec<PendingApproval>,
    /// Unreviewed AI edits: relative file path -> pre-edit baseline text for live hunk review.
    pub pending_edits: BTreeMap<FileKey, String>,
    /// Last computed hunks for one file, reused until its document or baseline changes (SH-03).
    pub hunk_cache: std::cell::RefCell<Option<HunkCache>>,
    /// Where `hunk_gen` is: bumped whenever `hunk_cache` is rebuilt (SH-03).
    hunk_gen: std::cell::Cell<u64>,
    /// The hunk generation last written into each file's editor `ai_diff_lines` (SH-03).
    hunk_lines_applied: std::cell::RefCell<BTreeMap<FileKey, u64>>,
    /// Pre-turn baseline captured before the first edit in the current turn (`None` = newly created).
    pub turn_checkpoint: BTreeMap<FileKey, Option<String>>,
    pub changed_tray_open: bool,
    pub expanded_tools: HashSet<String>,
    pub attach_menu_open: bool,
    pub mcp: Option<McpHandle>,
    pub mcp_external_published: bool,
    /// A `McpHandle::start` is in flight on the runtime; don't spawn another.
    pub mcp_starting: bool,
    /// When a start last failed, so a failing bind is retried on a timer, not every frame.
    pub mcp_retry_at: Option<std::time::Instant>,
    /// Bumped when AI is disabled so a late start result can't re-enable the server.
    pub mcp_epoch: u64,
    /// Shared trust flag read dynamically by `WorkspaceToolBridge` so revoking trust takes effect immediately.
    pub bridge_trusted: Arc<AtomicBool>,
    pub sessions: SessionStore,
    pub app_cache_dir: PathBuf,
    pub trust_key: String,
    /// Project data dir, so thread files can be listed off the UI thread (AI-25).
    pub data_dir: PathBuf,
    /// Whether thread files have been read from disk; they load on a worker after open.
    pub threads_loaded: bool,
}

impl AiState {
    /// Background work the AI panel still has in flight, named for a test's settle timeout.
    #[cfg(test)]
    pub(crate) fn pending_work(&self) -> Vec<&'static str> {
        let mut pending = Vec::new();
        if self.streaming || self.stream_rx.is_some() {
            pending.push("an AI turn streaming");
        }
        if self.mcp_starting {
            pending.push("the AI tool server starting");
        }
        pending
    }

    pub fn new(dirs: &Dirs, project_root: &std::path::Path) -> Self {
        let trust_key = crate::store::trust_key(project_root);
        let sessions = SessionStore::for_project(&dirs.data, &trust_key);
        // Reading and parsing every thread file is deferred to a worker (AI-25): start with
        // one empty thread so the panel is usable immediately.
        let threads = vec![Thread::new(new_id("t"), now_unix())];
        Self {
            threads,
            active: 0,
            history_open: false,
            composer: String::new(),
            focus_composer: false,
            attachments: Vec::new(),
            mode: ComposerMode::Agent,
            streaming: false,
            stream_rx: None,
            cancel_tx: None,
            approvals: Vec::new(),
            pending_edits: BTreeMap::new(),
            hunk_cache: std::cell::RefCell::new(None),
            hunk_gen: std::cell::Cell::new(0),
            hunk_lines_applied: std::cell::RefCell::new(BTreeMap::new()),
            turn_checkpoint: BTreeMap::new(),
            changed_tray_open: true,
            expanded_tools: HashSet::new(),
            attach_menu_open: false,
            mcp: None,
            mcp_external_published: false,
            mcp_starting: false,
            mcp_retry_at: None,
            mcp_epoch: 0,
            bridge_trusted: Arc::new(AtomicBool::new(false)),
            sessions,
            app_cache_dir: dirs.cache.clone(),
            trust_key,
            data_dir: dirs.data.clone(),
            threads_loaded: false,
        }
    }

    pub fn current_thread(&self) -> &Thread {
        &self.threads[self.active.min(self.threads.len().saturating_sub(1))]
    }

    pub fn current_thread_mut(&mut self) -> &mut Thread {
        let idx = self.active.min(self.threads.len().saturating_sub(1));
        &mut self.threads[idx]
    }

    pub fn new_thread(&mut self) {
        self.cancel_stream();
        let t = Thread::new(new_id("t"), now_unix());
        self.threads.insert(0, t);
        self.active = 0;
        self.attachments.clear();
        self.history_open = false;
    }

    pub fn cancel_stream(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.streaming = false;
        self.stream_rx = None;
        for mut a in self.approvals.drain(..) {
            if let Some(r) = a.responder.take() {
                let _ = r.send(ApprovalDecision::Deny);
            }
        }
    }

    pub fn save_current(&self) {
        let t = self.current_thread();
        if !t.messages.is_empty() {
            let _ = self.sessions.save(t);
        }
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn new_id(prefix: &str) -> String {
    let mut buf = [0u8; 6];
    let _ = getrandom::fill(&mut buf);
    format!(
        "{prefix}_{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5]
    )
}

fn collect_tree_paths(entries: &[lemmata_project::Entry], out: &mut Vec<String>) {
    for e in entries {
        if e.is_dir {
            collect_tree_paths(&e.children, out);
        } else {
            out.push(e.path.clone());
        }
    }
}

fn render_pdf_bytes_page(bytes: Vec<u8>, page_1based: usize) -> Result<String, String> {
    let pdf = Pdf::new(Arc::new(bytes)).map_err(|_| "Could not parse compiled PDF.".to_owned())?;
    let idx = page_1based.saturating_sub(1);
    let page = pdf
        .pages()
        .get(idx)
        .ok_or_else(|| format!("Page {page_1based} out of range."))?;
    let cache = RenderCache::new();
    let pix = PixmapSettings {
        x_scale: 1.5,
        y_scale: 1.5,
        ..Default::default()
    };
    let pixmap = render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &pix,
    );
    let png = pixmap
        .into_png()
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    use base64::Engine as _;
    Ok(base64::engine::general_purpose::STANDARD.encode(png))
}

/// Bridges async `lemmata_ai::ToolBridge` calls into the UI thread's live `Workspace`.
struct WorkspaceToolBridge {
    project_gen: u64,
    project_root: PathBuf,
    trusted: Arc<AtomicBool>,
    apply_tx: std::sync::mpsc::Sender<Msg>,
    egui_ctx: egui::Context,
    shell: Arc<lemmata_shell::Shell>,
}

impl WorkspaceToolBridge {
    fn run_on_ui<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Workspace, &Backend) -> T + Send + 'static,
    ) -> BoxFuture<'_, Result<T, String>> {
        let (tx, rx) = oneshot::channel();
        let job: crate::backend::Job = Box::new(move |ws, backend| {
            let _ = tx.send(f(ws, backend));
        });
        let _ = self.apply_tx.send(Msg::Apply(self.project_gen, job));
        self.egui_ctx.request_repaint();
        Box::pin(async move {
            rx.await
                .map_err(|_| "Workspace closed before tool completed.".to_owned())
        })
    }
}

impl ToolBridge for WorkspaceToolBridge {
    fn execute(&self, name: &str, args: Value) -> BoxFuture<'_, ToolOutput> {
        let name = name.to_owned();
        let root = self.project_root.clone();
        let trusted = self.trusted.load(Ordering::Relaxed);
        let shell = self.shell.clone();

        Box::pin(async move {
            match name.as_str() {
                "read_file" => {
                    let path = args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let start = args
                        .get("start_line")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize);
                    let end = args
                        .get("end_line")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize);
                    let res = self
                        .run_on_ui(move |ws, _| ws.ai_read_live_or_disk(&path))
                        .await;
                    match res {
                        Ok(Ok(text)) => ToolOutput::ok(slice_lines(&text, start, end)),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e),
                    }
                }
                "list_files" => match self
                    .run_on_ui(|ws, _| {
                        let mut paths = Vec::new();
                        collect_tree_paths(&ws.info.tree, &mut paths);
                        paths
                    })
                    .await
                {
                    Ok(list) => ToolOutput::ok(list.join("\n")),
                    Err(e) => ToolOutput::err(e),
                },
                "search_project" => {
                    let query = args
                        .get("query")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let case_sens = args
                        .get("case_sensitive")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    // Snapshot what the worker needs on the UI thread (live buffers win over
                    // disk), then do every file read off it.
                    let gathered = self
                        .run_on_ui(|ws, _| {
                            let mut paths = Vec::new();
                            collect_tree_paths(&ws.info.tree, &mut paths);
                            let live: std::collections::HashMap<String, String> = ws
                                .tabs
                                .editors
                                .iter()
                                .map(|(p, e)| (p.as_str().to_owned(), e.doc.text()))
                                .collect();
                            (ws.info.root.clone(), paths, live)
                        })
                        .await;
                    match gathered {
                        Ok((root, paths, live)) => {
                            let hits = tokio::task::spawn_blocking(move || {
                                search_project_text(&root, &paths, &live, &query, case_sens)
                            })
                            .await
                            .unwrap_or_else(|e| format!("Search failed: {e}"));
                            ToolOutput::ok(hits)
                        }
                        Err(e) => ToolOutput::err(e),
                    }
                }
                "get_outline" => match self
                    .run_on_ui(|ws, _| {
                        ws.analysis
                            .headings
                            .iter()
                            .map(|h| format!("{}:{}  {}", h.file, h.line, h.title))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .await
                {
                    Ok(s) if s.is_empty() => ToolOutput::ok("(no outline headings)"),
                    Ok(s) => ToolOutput::ok(s),
                    Err(e) => ToolOutput::err(e),
                },
                "get_diagnostics" => match self
                    .run_on_ui(|ws, _| {
                        let diags = &ws.build.diagnostics;
                        if diags.is_empty() {
                            return "No build errors or warnings.".to_owned();
                        }
                        diags
                            .iter()
                            .take(40)
                            .map(|d| {
                                let loc = match (&d.file, d.line) {
                                    (Some(f), Some(l)) => format!("{f}:{l}"),
                                    (Some(f), None) => f.clone(),
                                    _ => "project".into(),
                                };
                                format!("[{:?}] {loc}: {}", d.severity, d.message)
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .await
                {
                    Ok(s) => ToolOutput::ok(s),
                    Err(e) => ToolOutput::err(e),
                },
                "get_raw_log" => {
                    let max_lines = args
                        .get("max_lines")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(150) as usize;
                    let res = tokio::task::spawn_blocking(move || shell.read_log())
                        .await
                        .ok()
                        .and_then(|r| r.ok());
                    match res {
                        Some(log) => {
                            let lines: Vec<&str> = log.lines().collect();
                            let start = lines.len().saturating_sub(max_lines);
                            ToolOutput::ok(lines[start..].join("\n"))
                        }
                        None => ToolOutput::err("No build log available yet."),
                    }
                }
                "render_pdf_page" => {
                    let page = args.get("page").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                    let res = tokio::task::spawn_blocking(move || {
                        let bytes = shell.read_pdf()?;
                        render_pdf_bytes_page(bytes, page)
                    })
                    .await;
                    match res {
                        Ok(Ok(b64)) => ToolOutput::ok_with_image(
                            format!("Rendered PDF page {page} as PNG."),
                            b64,
                        ),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "synctex_lookup" => {
                    let path = args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                    let res =
                        tokio::task::spawn_blocking(move || shell.synctex_forward(path, line, 1))
                            .await;
                    match res {
                        Ok(Ok(boxes)) if !boxes.is_empty() => {
                            let pages: Vec<String> = boxes
                                .iter()
                                .take(5)
                                .map(|b| format!("page {}", b.page))
                                .collect();
                            ToolOutput::ok(format!("SyncTeX matches: {}", pages.join(", ")))
                        }
                        Ok(Ok(_)) => ToolOutput::ok("No SyncTeX boxes found for that line."),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "search_bib" => {
                    let q = args
                        .get("query")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_lowercase();
                    let res = tokio::task::spawn_blocking(move || shell.bib_entries()).await;
                    match res {
                        Ok(Ok(bib)) => {
                            let hits: Vec<String> = bib
                                .entries
                                .iter()
                                .filter(|e| {
                                    e.key.to_lowercase().contains(&q)
                                        || e.title.to_lowercase().contains(&q)
                                        || e.authors.to_lowercase().contains(&q)
                                })
                                .take(20)
                                .map(|e| format!("@{} - {} ({})", e.key, e.title, e.year))
                                .collect();
                            if hits.is_empty() {
                                ToolOutput::ok("No matching bibliography entries.")
                            } else {
                                ToolOutput::ok(hits.join("\n"))
                            }
                        }
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "lookup_citation" => {
                    let q = args
                        .get("query")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    if let Some(doi) = lemmata_bib::to_doi(&q) {
                        match lemmata_bib::fetch_bibtex(&doi).await {
                            Ok(bib) => ToolOutput::ok(bib),
                            Err(e) => ToolOutput::err(e.to_string()),
                        }
                    } else {
                        ToolOutput::err(
                            "Pass a DOI or arXiv ID (e.g. 10.48550/arXiv.1706.03762) to fetch BibTeX.",
                        )
                    }
                }
                "get_git_status" => {
                    if !trusted {
                        return ToolOutput::err("Git is disabled in restricted projects.");
                    }
                    let res = tokio::task::spawn_blocking(move || shell.git_status()).await;
                    match res {
                        Ok(Ok(st)) => ToolOutput::ok(format!("{st:?}")),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "get_git_diff" => {
                    if !trusted {
                        return ToolOutput::err("Git is disabled in restricted projects.");
                    }
                    let path = args.get("path").and_then(|v| v.as_str()).map(str::to_owned);
                    // `lemmata_git::diff` runs under the git guard (`--no-ext-diff --no-textconv`
                    // and disabled filters), so a repo-configured diff driver can't execute here.
                    let res = tokio::task::spawn_blocking(move || {
                        lemmata_git::diff(&root, path.as_deref(), false)
                    })
                    .await;
                    match res {
                        Ok(Ok(text)) => {
                            if text.trim().is_empty() {
                                ToolOutput::ok("No unstaged Git diff.")
                            } else {
                                ToolOutput::ok(text.chars().take(12_000).collect::<String>())
                            }
                        }
                        Ok(Err(e)) => ToolOutput::err(e.to_string()),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "list_comments" => match self
                    .run_on_ui(|ws, _| {
                        if ws.panels.comments.threads.is_empty() {
                            return "No review comments.".into();
                        }
                        ws.panels
                            .comments
                            .threads
                            .iter()
                            .map(|t| {
                                let status = if t.resolved { "resolved" } else { "open" };
                                format!("[{}] {}:{} ({}): {}", status, t.file, t.line, t.id, t.body)
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .await
                {
                    Ok(s) => ToolOutput::ok(s),
                    Err(e) => ToolOutput::err(e),
                },
                "edit_file" => {
                    let path = args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let old_text = args
                        .get("old_text")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                    let new_text = args
                        .get("new_text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    match self
                        .run_on_ui(move |ws, backend| {
                            ws.ai_apply_file_edit(&path, old_text.as_deref(), &new_text, backend)
                        })
                        .await
                    {
                        Ok(Ok(msg)) => ToolOutput::ok(msg),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e),
                    }
                }
                "create_file" => {
                    let path = args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let content = args
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    match self
                        .run_on_ui(move |ws, backend| ws.ai_create_file(&path, &content, backend))
                        .await
                    {
                        Ok(Ok(msg)) => ToolOutput::ok(msg),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e),
                    }
                }
                "build_project" => {
                    // Building files that failed to save would report on stale text.
                    if let Ok(Err(e)) = self
                        .run_on_ui(|ws, backend| ws.ai_flush_dirty_to_disk(backend))
                        .await
                    {
                        return ToolOutput::err(format!("{e}. Nothing was built."));
                    }
                    // Not forced: unchanged sources reuse the last good build, and a warm
                    // rebuild may start from the precompiled preamble.
                    match shell.build(false).await {
                        Ok(outcome) => {
                            let mut lines = vec![format!(
                                "Build {:?} ({} diagnostics)",
                                outcome.status,
                                outcome.diagnostics.len()
                            )];
                            for d in outcome.diagnostics.iter().take(25) {
                                lines.push(format!("[{:?}] {}", d.severity, d.message));
                            }
                            ToolOutput::ok(lines.join("\n"))
                        }
                        Err(e) => ToolOutput::err(e),
                    }
                }
                "insert_citation" => {
                    let bibtex = args
                        .get("bibtex")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let bib_file = args
                        .get("bib_file")
                        .and_then(|v| v.as_str())
                        .unwrap_or("refs.bib")
                        .to_owned();
                    let res =
                        tokio::task::spawn_blocking(move || shell.bib_add_bibtex(bibtex, bib_file))
                            .await;
                    match res {
                        Ok(Ok(added)) => {
                            let keys: Vec<String> = added.into_iter().map(|a| a.key).collect();
                            ToolOutput::ok(format!("Added citation key(s): {}", keys.join(", ")))
                        }
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "add_package" => {
                    let pkg = args
                        .get("package")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let res = tokio::task::spawn_blocking(move || shell.add_package(pkg)).await;
                    match res {
                        Ok(Ok(())) => ToolOutput::ok("Added \\usepackage to preamble."),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "navigate" => {
                    let path = args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let line = args
                        .get("line")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize);
                    let _ = self
                        .run_on_ui(move |ws, backend| {
                            ws.goto(backend, &path, line.unwrap_or(1));
                        })
                        .await;
                    ToolOutput::ok("Navigated editor.")
                }
                "add_comment" => {
                    let path = args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                    let text = args
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    match self
                        .run_on_ui(move |ws, backend| {
                            ws.ai_add_review_comment(&path, line, &text, backend)
                        })
                        .await
                    {
                        Ok(Ok(msg)) => ToolOutput::ok(msg),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e),
                    }
                }
                "delete_file" => {
                    let path = args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let res = tokio::task::spawn_blocking(move || shell.trash_path(path)).await;
                    match res {
                        Ok(Ok(())) => ToolOutput::ok("Moved file to project trash."),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "edit_project_config" => match self
                    .run_on_ui(move |ws, backend| ws.ai_update_project_config(&args, backend))
                    .await
                {
                    Ok(Ok(msg)) => ToolOutput::ok(msg),
                    Ok(Err(e)) => ToolOutput::err(e),
                    Err(e) => ToolOutput::err(e),
                },
                "create_snapshot" => {
                    let label = args
                        .get("label")
                        .and_then(|v| v.as_str())
                        .unwrap_or("AI snapshot")
                        .to_owned();
                    let res =
                        tokio::task::spawn_blocking(move || shell.history_snapshot(label)).await;
                    match res {
                        Ok(Ok(_)) => ToolOutput::ok("Created History snapshot."),
                        Ok(Err(e)) => ToolOutput::err(e),
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                "git_commit" => {
                    let message = args
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("AI edits")
                        .to_owned();
                    if let Err(e) = shell.git_stage_all().await {
                        return ToolOutput::err(e);
                    }
                    match shell.git_commit(message).await {
                        Ok(()) => ToolOutput::ok("Created Git commit."),
                        Err(e) => ToolOutput::err(e),
                    }
                }
                "run_shell" => {
                    if !trusted {
                        return ToolOutput::err(
                            "Shell commands are blocked in restricted projects.",
                        );
                    }
                    let command = args
                        .get("command")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let res = tokio::task::spawn_blocking(move || {
                        let mut cmd = if cfg!(windows) {
                            let mut c = std::process::Command::new("cmd");
                            c.args(["/C", &command]);
                            c
                        } else {
                            let mut c = std::process::Command::new("sh");
                            c.args(["-c", &command]);
                            c
                        };
                        lemmata_env::host(&mut cmd);
                        cmd.current_dir(&root);
                        run_shell_capped(cmd)
                    })
                    .await;
                    match res {
                        Ok(Ok((status, stdout, stderr, timed_out))) => {
                            let mut s = stdout;
                            if !stderr.is_empty() {
                                s.push_str("\n[stderr]\n");
                                s.push_str(&stderr);
                            }
                            if timed_out {
                                ToolOutput::err(format!(
                                    "Command timed out after {}s and was stopped.\n{}",
                                    SHELL_TIMEOUT.as_secs(),
                                    s.chars().take(4_000).collect::<String>()
                                ))
                            } else if status.success() {
                                ToolOutput::ok(s.chars().take(12_000).collect::<String>())
                            } else {
                                ToolOutput::err(format!(
                                    "Exit {status}: {}",
                                    s.chars().take(4_000).collect::<String>()
                                ))
                            }
                        }
                        Ok(Err(e)) => {
                            ToolOutput::err(format!("Failed to execute shell command: {e}"))
                        }
                        Err(e) => ToolOutput::err(e.to_string()),
                    }
                }
                other => ToolOutput::err(format!("Unknown tool: {other}")),
            }
        })
    }

    fn request_approval(&self, req: ApprovalRequest) -> BoxFuture<'_, ApprovalDecision> {
        let (tx, rx) = oneshot::channel();
        let job: crate::backend::Job = Box::new(move |ws, _backend| {
            ws.ai.approvals.push(PendingApproval {
                req,
                responder: Some(tx),
            });
        });
        let _ = self.apply_tx.send(Msg::Apply(self.project_gen, job));
        self.egui_ctx.request_repaint();
        Box::pin(async move { rx.await.unwrap_or(ApprovalDecision::Deny) })
    }
}

/// Wall-clock limit for one `run_shell` command before its process tree is stopped.
const SHELL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Bytes kept per stream from `run_shell`; the rest is drained and dropped.
const SHELL_OUTPUT_CAP: u64 = 256 * 1024;

/// Minimum wait between failed MCP server starts.
const MCP_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether the loopback MCP server may be started again given the last failure time.
fn mcp_retry_due(retry_at: Option<std::time::Instant>) -> bool {
    retry_at.is_none_or(|at| at.elapsed() >= MCP_RETRY)
}

/// Runs an AI-requested shell command with a byte cap per stream and a wall-clock timeout that
/// stops the whole process tree (`yes` or a hung build must neither OOM nor wedge the turn).
/// Returns `(status, stdout, stderr, timed_out)`.
fn run_shell_capped(
    cmd: std::process::Command,
) -> std::io::Result<(std::process::ExitStatus, String, String, bool)> {
    run_shell_capped_with(cmd, SHELL_TIMEOUT, SHELL_OUTPUT_CAP)
}

/// [`run_shell_capped`] with explicit limits, so the caps and the timeout are testable.
fn run_shell_capped_with(
    mut cmd: std::process::Command,
    timeout: std::time::Duration,
    cap: u64,
) -> std::io::Result<(std::process::ExitStatus, String, String, bool)> {
    use std::io::Read as _;
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    lemmata_env::proc::isolate(&mut cmd);
    let mut child = cmd.spawn()?;
    let mut guard = lemmata_env::proc::TreeGuard::attach(&child);

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let drain = |mut r: Box<dyn std::io::Read + Send>, tag: u8| {
        let tx = done_tx.clone();
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = r.by_ref().take(cap).read_to_end(&mut v);
            let truncated = v.len() as u64 == cap && {
                let mut probe = [0u8; 1];
                matches!(r.read(&mut probe), Ok(n) if n > 0)
            };
            // Keep draining so the child never blocks on a full pipe, but drop the rest.
            let _ = std::io::copy(&mut r, &mut std::io::sink());
            let mut s = String::from_utf8_lossy(&v).into_owned();
            if truncated {
                s.push_str("\n… (output truncated)");
            }
            let _ = tx.send((tag, s));
        })
    };
    drain(Box::new(child.stdout.take().unwrap()), 0);
    drain(Box::new(child.stderr.take().unwrap()), 1);
    drop(done_tx);

    let start = std::time::Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            // Reaped normally: don't SIGKILL a possibly reused group on drop.
            guard.disarm();
            break st;
        }
        if start.elapsed() > timeout {
            timed_out = true;
            guard.kill_child(&mut child, std::time::Duration::from_secs(3));
            break child.wait()?;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    };

    let (mut stdout, mut stderr) = (String::new(), String::new());
    // A grandchild still holding the pipe open must not hang the turn after the leader exits.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match done_rx.recv_timeout(left) {
            Ok((0, s)) => stdout = s,
            Ok((_, s)) => stderr = s,
            Err(_) => break,
        }
    }
    Ok((status, stdout, stderr, timed_out))
}

/// Searches `paths` under `root` for `query` (at most 60 matching lines), preferring the live
/// editor text in `live` over disk. Runs on a worker, never the UI thread (AI-17).
fn search_project_text(
    root: &std::path::Path,
    paths: &[String],
    live: &std::collections::HashMap<String, String>,
    query: &str,
    case_sensitive: bool,
) -> String {
    if query.is_empty() {
        return "Empty query.".into();
    }
    let needle = if case_sensitive {
        query.to_owned()
    } else {
        query.to_lowercase()
    };
    let mut out = Vec::new();
    for p in paths {
        if out.len() >= 60 {
            break;
        }
        let text = match live.get(p) {
            Some(t) => t.clone(),
            None => {
                if lemmata_env::fs::inside_rel(p).is_none() {
                    continue;
                }
                // Always enforce containment under the project root for AI reads.
                match lemmata_env::fs::read_project_text(
                    root,
                    false,
                    std::path::Path::new(p),
                    2 * 1024 * 1024,
                ) {
                    Ok(t) => t,
                    Err(_) => continue,
                }
            }
        };
        for (idx, line) in text.lines().enumerate() {
            let hay = if case_sensitive {
                line.to_owned()
            } else {
                line.to_lowercase()
            };
            if hay.contains(&needle) {
                out.push(format!("{p}:{}: {}", idx + 1, line.trim()));
                if out.len() >= 60 {
                    break;
                }
            }
        }
    }
    if out.is_empty() {
        "No matches found.".into()
    } else {
        out.join("\n")
    }
}

fn slice_lines(text: &str, start: Option<usize>, end: Option<usize>) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if start.is_none() && end.is_none() {
        return text.chars().take(32_000).collect();
    }
    let s = start.unwrap_or(1).saturating_sub(1).min(lines.len());
    let e = end.unwrap_or(lines.len()).min(lines.len()).max(s);
    lines[s..e]
        .iter()
        .enumerate()
        .map(|(i, l)| format!("{}: {l}", s + i + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Workspace {
    /// Returns true when AI is active for this project (master switch on, not disabled locally or in `lemmata.toml`).
    pub fn ai_enabled(&self, settings: &Settings) -> bool {
        settings
            .ai
            .is_enabled_for(&self.ai.trust_key, self.info.config.ai.disabled)
    }

    /// Ensures the loopback MCP server is running when AI is enabled and synced with current policy.
    pub fn sync_ai_mcp(&mut self, backend: &Backend, settings: &Settings) {
        self.ai
            .bridge_trusted
            .store(self.trusted, Ordering::Relaxed);
        let enabled = self.ai_enabled(settings);
        if !enabled {
            self.ai.mcp = None;
            self.ai.mcp_external_published = false;
            self.ai.mcp_starting = false;
            self.ai.mcp_retry_at = None;
            self.ai.mcp_epoch = self.ai.mcp_epoch.wrapping_add(1);
            return;
        }
        // Thread files load once, on a worker, after the project opens (AI-25).
        if !self.ai.threads_loaded {
            self.ai.threads_loaded = true;
            let data = self.ai.data_dir.clone();
            let key = self.ai.trust_key.clone();
            let tx = backend.apply_sender();
            let project = backend.project();
            let ctx = backend.egui_ctx();
            backend.runtime_handle().spawn(async move {
                let loaded = tokio::task::spawn_blocking(move || {
                    SessionStore::for_project(&data, &key).list()
                })
                .await
                .unwrap_or_default();
                if loaded.is_empty() {
                    return;
                }
                let job: crate::backend::Job = Box::new(move |ws, _| {
                    // Keep a conversation already started in the placeholder thread.
                    let current = ws.ai.current_thread().clone();
                    let mut merged = loaded;
                    if !current.messages.is_empty() {
                        merged.insert(0, current);
                    }
                    ws.ai.threads = merged;
                    ws.ai.active = 0;
                });
                let _ = tx.send(Msg::Apply(project, job));
                ctx.request_repaint();
            });
        }
        let allow_shell = settings.ai.active().is_some_and(|p| p.allow_shell);
        let (eff_mode, _) = effective_mode(self.ai.mode, self.trusted, None);
        let policy = McpPolicy {
            enabled,
            mode: eff_mode,
            trusted: self.trusted,
            allow_shell,
            allow_gated: settings.ai.external_mcp_allow_gated || self.ai.streaming,
        };
        if let Some(handle) = &mut self.ai.mcp {
            handle.update_policy(policy);
            if settings.ai.external_mcp != self.ai.mcp_external_published {
                handle.set_external_published(
                    &self.ai.app_cache_dir,
                    &self.info.root,
                    settings.ai.external_mcp,
                );
                self.ai.mcp_external_published = settings.ai.external_mcp;
            }
            return;
        }
        // Start the loopback server off the UI thread, at most once at a time: a failing bind
        // used to be retried with `block_on` every frame, each attempt blocking the UI and
        // spawning another server task.
        if self.ai.mcp_starting || !mcp_retry_due(self.ai.mcp_retry_at) {
            return;
        }
        let bridge = Arc::new(WorkspaceToolBridge {
            project_gen: backend.project(),
            project_root: self.info.root.clone(),
            trusted: self.ai.bridge_trusted.clone(),
            apply_tx: backend.apply_sender(),
            egui_ctx: backend.egui_ctx(),
            shell: backend.shell.clone(),
        });
        let cache = self.ai.app_cache_dir.clone();
        let root = self.info.root.clone();
        let publish = settings.ai.external_mcp;
        let epoch = self.ai.mcp_epoch;
        self.ai.mcp_starting = true;
        let tx = backend.apply_sender();
        let project = backend.project();
        let ctx = backend.egui_ctx();
        backend.runtime_handle().spawn(async move {
            let outcome: Result<McpHandle, String> =
                match tokio::spawn(async move { McpHandle::start(bridge, policy).await }).await {
                    Ok(Ok(handle)) => Ok(handle),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(e) => Err(format!("MCP start task failed: {e}")),
                };
            let job: crate::backend::Job = Box::new(move |ws, _backend| {
                ws.ai.mcp_starting = false;
                if ws.ai.mcp_epoch != epoch {
                    return;
                }
                match outcome {
                    Ok(mut handle) => {
                        if publish {
                            handle.set_external_published(&cache, &root, true);
                        }
                        ws.ai.mcp_external_published = publish;
                        ws.ai.mcp = Some(handle);
                        ws.ai.mcp_retry_at = None;
                    }
                    Err(e) => {
                        ws.ai.mcp_retry_at = Some(std::time::Instant::now());
                        eprintln!("AI MCP server failed to start: {e}");
                    }
                }
            });
            let _ = tx.send(Msg::Apply(project, job));
            ctx.request_repaint();
        });
    }

    /// Drains streaming events from an active AI turn on every UI frame.
    pub fn poll_ai(&mut self) {
        let mut finished = false;
        let mut disconnected = false;
        let mut events = Vec::new();
        if let Some(rx) = &mut self.ai.stream_rx {
            loop {
                match rx.try_recv() {
                    Ok(ev) => {
                        if matches!(ev, StreamEvent::Done) {
                            finished = true;
                        }
                        events.push(ev);
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    // The turn task (and every sender) is gone without a Done: treat it as one.
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if events.is_empty() && !disconnected {
            return;
        }
        if disconnected {
            finished = true;
        }
        for ev in events {
            match ev {
                StreamEvent::TextDelta(t) => {
                    if let Some(m) = self.ai.current_thread_mut().messages.last_mut()
                        && m.role == Role::Assistant
                    {
                        m.text.push_str(&t);
                    }
                }
                StreamEvent::ThinkingDelta(t) => {
                    if let Some(m) = self.ai.current_thread_mut().messages.last_mut()
                        && m.role == Role::Assistant
                    {
                        m.thinking.push_str(&t);
                    }
                }
                StreamEvent::ToolStarted(entry) => {
                    if let Some(m) = self.ai.current_thread_mut().messages.last_mut()
                        && m.role == Role::Assistant
                    {
                        m.tool_calls.push(entry);
                    }
                }
                StreamEvent::ToolFinished {
                    id,
                    status,
                    output_preview,
                } => {
                    if let Some(m) = self.ai.current_thread_mut().messages.last_mut()
                        && let Some(tc) = m.tool_calls.iter_mut().find(|c| c.id == id)
                    {
                        tc.status = status;
                        tc.output_preview = output_preview;
                    }
                }
                StreamEvent::HarnessSessionId(sid) => {
                    self.ai.current_thread_mut().harness_session_id = Some(sid);
                }
                StreamEvent::Error(e) => {
                    if let Some(m) = self.ai.current_thread_mut().messages.last_mut()
                        && m.role == Role::Assistant
                    {
                        m.error = Some(e);
                    }
                }
                StreamEvent::Done => {}
            }
        }
        if finished {
            self.ai.streaming = false;
            self.ai.stream_rx = None;
            self.ai.cancel_tx = None;
            let cp = std::mem::take(&mut self.ai.turn_checkpoint);
            if !cp.is_empty()
                && let Some(m) = self.ai.current_thread_mut().messages.last_mut()
                && m.role == Role::Assistant
            {
                m.checkpoint = Some(Checkpoint {
                    id: new_id("cp"),
                    label: format!("{} file(s) changed", cp.len()),
                    // The history file is JSON: keys are the exact text of a UTF-8 path, which
                    // every AI edit already is (tool arguments are strings).
                    files: cp
                        .into_iter()
                        .map(|(k, v)| (k.as_str().to_owned(), v))
                        .collect(),
                });
            }
            self.ai.current_thread_mut().updated_unix_secs = now_unix();
            self.ai.save_current();
        }
    }

    /// Opens the AI sidebar with the current editor selection attached (`Mod-k`).
    pub fn ai_attach_selection_and_open(&mut self, backend: &Backend, settings: &mut Settings) {
        if !self.ai_enabled(settings) {
            return;
        }
        if let Some(path) = self.tabs.active.clone()
            && self.tabs.editors.contains_key(&path)
        {
            // The AI tools take paths as JSON strings: a non-UTF-8 name can't cross that
            // boundary exactly, so refuse instead of handing over a look-alike name (§7.8).
            let Some(path_text) = path.rel().to_str().map(str::to_owned) else {
                self.notice(lemmata_env::fs::NON_UTF8_PATH, Tone::Error);
                self.open_side(panels::SidePanel::Ai, backend, settings);
                self.ai.focus_composer = true;
                return;
            };
            if let Some(ed) = self.tabs.editors.get(&path) {
                let sel = ed.doc.selection.main();
                if sel.from() != sel.to() {
                    let start_line = ed.doc.rope.char_to_line(sel.from()) + 1;
                    let end_line = ed.doc.rope.char_to_line(sel.to()) + 1;
                    let text = ed.doc.slice(sel.from(), sel.to());
                    self.ai.attachments.push(Attachment::Selection {
                        path: path_text,
                        start_line,
                        end_line,
                        text,
                    });
                } else {
                    self.ai
                        .attachments
                        .push(Attachment::File { path: path_text });
                }
            }
        }
        self.open_side(panels::SidePanel::Ai, backend, settings);
        self.ai.focus_composer = true;
    }

    /// Opens the AI sidebar with a build diagnostic pre-attached ("Fix with AI").
    pub fn ai_fix_diagnostic(
        &mut self,
        diag: &lemmata_log::Diagnostic,
        backend: &Backend,
        settings: &mut Settings,
    ) {
        if !self.ai_enabled(settings) {
            return;
        }
        self.ai.attachments.push(Attachment::Diagnostic {
            file: diag.file.clone(),
            line: diag.line,
            severity: format!("{:?}", diag.severity),
            message: diag.message.clone(),
        });
        if self.ai.composer.trim().is_empty() {
            self.ai.composer = "Explain and fix this LaTeX build issue.".into();
        }
        self.open_side(panels::SidePanel::Ai, backend, settings);
        self.ai.focus_composer = true;
    }

    fn ai_read_live_or_disk(&self, path: &str) -> Result<String, String> {
        if lemmata_env::fs::inside_rel(path).is_none() {
            return Err(format!("Path `{path}` escapes project root."));
        }
        if let Some(ed) = self.tabs.editors.get(path) {
            return Ok(ed.doc.text());
        }
        // Always enforce containment under project_root for AI reads, even in trusted projects.
        lemmata_env::fs::read_project_text(
            &self.info.root,
            false,
            std::path::Path::new(path),
            2 * 1024 * 1024,
        )
        .map_err(|e| format!("Could not read `{path}`: {e}"))
    }

    /// Saves every unsaved buffer; the first failure is returned after trying them all.
    fn ai_flush_dirty_to_disk(&mut self, backend: &Backend) -> Result<(), String> {
        let mut first_err = Ok(());
        for p in self.saves.buffers.unsaved() {
            if let Err(e) = self.ai_write_buffer_to_disk(&p, backend) {
                first_err = first_err.and(Err(e));
            }
        }
        first_err
    }

    /// On failure the buffer stays dirty, so autosave retries and the tab shows it unsaved.
    fn ai_write_buffer_to_disk(&mut self, path: &str, backend: &Backend) -> Result<(), String> {
        let _ = backend;
        let Some(ed) = self.tabs.editors.get(path) else {
            return Ok(());
        };
        let text = ed.doc.text();
        let full = self.info.root.join(path);
        // A symlinked directory could otherwise stage the atomic temp file outside the project.
        lemmata_env::fs::may_write(&self.info.root, self.trusted, &full)
            .map_err(|e| format!("Could not save `{path}`: {e}"))?;
        lemmata_env::fs::write_atomic(&full, text.as_bytes())
            .map_err(|e| format!("Could not save `{path}`: {e}"))?;
        self.saves.buffers.loaded(path, &text);
        self.saves.buffers.dirty.remove(path);
        Ok(())
    }

    fn ai_apply_file_edit(
        &mut self,
        path: &str,
        old_text: Option<&str>,
        new_text: &str,
        backend: &Backend,
    ) -> Result<String, String> {
        if lemmata_env::fs::inside_rel(path).is_none() {
            return Err(format!("Path `{path}` escapes project root."));
        }
        let current = self.ai_read_live_or_disk(path)?;
        let updated = match old_text {
            Some(old) if !old.is_empty() => {
                if !current.contains(old) {
                    return Err(format!(
                        "Could not find exact `old_text` in `{path}`. Read the file first."
                    ));
                }
                current.replacen(old, new_text, 1)
            }
            _ => new_text.to_owned(),
        };

        self.ai
            .turn_checkpoint
            .entry(FileKey::from(path))
            .or_insert_with(|| Some(current.clone()));
        self.ai
            .pending_edits
            .entry(FileKey::from(path))
            .or_insert_with(|| current.clone());

        if !self.tabs.editors.contains_key(path) {
            self.tabs.editors.insert(
                path.into(),
                crate::editor::view::Editor::new(&current, true),
            );
            self.saves.buffers.loaded(path, &current);
        }
        if let Some(ed) = self.tabs.editors.get_mut(path) {
            ed.doc.replace_all(&updated);
        }
        if !self.tabs.list.iter().any(|t| t == path) {
            self.tabs.list.push(path.into());
        }
        self.saves.buffers.edit(
            path,
            std::time::Instant::now(),
            self.saves.buffers.autosave_ms,
        );
        self.ai_write_buffer_to_disk(path, backend)
            .map_err(|e| format!("{e}. The change is in the editor buffer but not on disk."))?;
        Ok(format!("Updated `{path}` in live editor buffer."))
    }

    fn ai_create_file(
        &mut self,
        path: &str,
        content: &str,
        backend: &Backend,
    ) -> Result<String, String> {
        if lemmata_env::fs::inside_rel(path).is_none() {
            return Err(format!("Path `{path}` escapes project root."));
        }
        let full = self.info.root.join(path);
        // Resolve through existing ancestors first: a `figures -> ~/x` symlink must not let the
        // atomic write stage its temp file outside the project.
        lemmata_env::fs::may_write(&self.info.root, self.trusted, &full)
            .map_err(|e| format!("Could not write `{path}`: {e}"))?;
        if full.exists() {
            return Err(format!(
                "`{path}` already exists; use edit_file to modify existing files."
            ));
        }
        self.ai
            .turn_checkpoint
            .entry(FileKey::from(path))
            .or_insert(None);
        self.ai
            .pending_edits
            .entry(FileKey::from(path))
            .or_default();
        if let Some(parent) = full.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        lemmata_env::fs::write_atomic(&full, content.as_bytes())
            .map_err(|e| format!("Could not write `{path}`: {e}"))?;
        self.tabs
            .editors
            .insert(path.into(), crate::editor::view::Editor::new(content, true));
        self.saves.buffers.loaded(path, content);
        if !self.tabs.list.iter().any(|t| t == path) {
            self.tabs.list.push(path.into());
        }
        self.tabs.active = Some(path.into());
        self.spawn(backend, |s| Msg::Info(s.project_info_cmd()));
        Ok(format!("Created `{path}`."))
    }

    fn ai_add_review_comment(
        &mut self,
        path: &str,
        line: usize,
        text: &str,
        backend: &Backend,
    ) -> Result<String, String> {
        // `path` is model-controlled: never build a `FileKey` from it unguarded.
        if lemmata_env::fs::inside_rel(path).is_none() {
            return Err(format!("Path `{path}` escapes project root."));
        }
        let thread = crate::panels::review::Thread {
            id: new_id("c"),
            file: crate::paths::FileKey::from(path),
            line,
            quote: String::new(),
            body: text.to_owned(),
            author: Some("AI".into()),
            created: now_unix() as f64 * 1000.0,
            replies: Vec::new(),
            resolved: false,
        };
        self.panels.comments.threads.push(thread.clone());
        let root = self.info.root.clone();
        let trusted = self.trusted;
        Self::job(
            backend,
            move |_| {
                let _ = crate::panels::review::save_thread(&root, trusted, &thread);
            },
            |_, _, _| {},
        );
        Ok(format!("Added review comment at {path}:{line}."))
    }

    fn ai_update_project_config(
        &mut self,
        args: &Value,
        backend: &Backend,
    ) -> Result<String, String> {
        let engine = args
            .get("engine")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let draft = args.get("draft").and_then(|v| v.as_bool());
        let spellcheck = args
            .get("spellcheck")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let include_only: Option<Vec<String>> = args
            .get("include_only")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            });
        self.update_config(backend, move |cfg| {
            if let Some(e) = engine.as_deref() {
                cfg.engine = match e {
                    "xelatex" => lemmata_project::Engine::Xelatex,
                    "lualatex" => lemmata_project::Engine::Lualatex,
                    "tectonic" => lemmata_project::Engine::Tectonic,
                    _ => lemmata_project::Engine::Pdflatex,
                };
            }
            if let Some(d) = draft {
                cfg.draft = d;
            }
            if let Some(sp) = spellcheck {
                cfg.spellcheck = Some(sp);
            }
            if let Some(inc) = include_only {
                cfg.include_only = inc;
            }
        });
        Ok("Updated lemmata.toml.".into())
    }

    // ── Live-buffer hunk review (reusing panels/hunks.rs) ──────────────────

    pub fn ai_hunks_for(&self, path: &str) -> Arc<Vec<Hunk>> {
        let Some(base) = self.ai.pending_edits.get(path) else {
            return Arc::new(Vec::new());
        };
        let Some(ed) = self.tabs.editors.get(path) else {
            return Arc::new(Vec::new());
        };
        let version = ed.doc.version;
        // The diff is O(document): reuse it while neither the text nor the baseline moved.
        if let Some(c) = self.ai.hunk_cache.borrow().as_ref()
            && c.path == path
            && c.editor_id == ed.id
            && c.doc_version == version
            && c.base == *base
        {
            return c.hunks.clone();
        }
        let current = ed.doc.text();
        let hunks = Arc::new(hunks::compute(base, &current));
        let lines = hunk_lines(&hunks);
        let generation = self.ai.hunk_gen.get() + 1;
        self.ai.hunk_gen.set(generation);
        *self.ai.hunk_cache.borrow_mut() = Some(HunkCache {
            path: FileKey::from(path),
            editor_id: ed.id,
            doc_version: version,
            base: base.clone(),
            hunks: hunks.clone(),
            lines: Arc::new(lines),
            generation,
        });
        hunks
    }

    /// Forgets a finished hunk review: the editor's AI shading and the cached generation.
    /// Left behind after the last hunk was kept/reverted (or all of them, or a checkpoint
    /// restore), they would keep the green diff lines forever (F-02).
    fn ai_forget_hunks(&mut self, path: &str) {
        if let Some(ed) = self.tabs.editors.get_mut(path) {
            ed.ai_diff_lines.clear();
        }
        self.ai.hunk_lines_applied.borrow_mut().remove(path);
        let mut cache = self.ai.hunk_cache.borrow_mut();
        if cache.as_ref().is_some_and(|c| c.path == path) {
            *cache = None;
        }
    }

    /// The active file's hunks, writing their lines into its editor shading only when the cached
    /// hunk list changed (SH-03): the diff and the per-line set are rebuilt per edit, not per frame.
    pub fn sync_ai_diff_lines(&mut self, path: &str) -> Arc<Vec<Hunk>> {
        let hunks = self.ai_hunks_for(path);
        let (generation, lines) = {
            let cache = self.ai.hunk_cache.borrow();
            match cache.as_ref().filter(|c| c.path == path) {
                Some(c) => (c.generation, Some(c.lines.clone())),
                None => (0, None),
            }
        };
        let applied = self.ai.hunk_lines_applied.borrow().get(path).copied();
        if applied != Some(generation) {
            if let Some(ed) = self.tabs.editors.get_mut(path) {
                ed.ai_diff_lines.clear();
                if let Some(lines) = &lines {
                    ed.ai_diff_lines.extend(lines.iter().copied());
                }
            }
            self.ai
                .hunk_lines_applied
                .borrow_mut()
                .insert(FileKey::from(path), generation);
        }
        hunks
    }

    pub fn ai_keep_hunk(&mut self, path: &str, key: &str) {
        let Some(base) = self.ai.pending_edits.get(path).cloned() else {
            return;
        };
        let Some(ed) = self.tabs.editors.get(path) else {
            return;
        };
        let current = ed.doc.text();
        let list = hunks::compute(&base, &current);
        if let Some(h) = list.iter().find(|h| h.key == key) {
            let mut next_base = String::with_capacity(base.len() + h.new_text.len());
            next_base.push_str(&base[..h.old_from]);
            next_base.push_str(&h.new_text);
            next_base.push_str(&base[h.old_to..]);
            if next_base == current {
                self.ai.pending_edits.remove(path);
                self.ai_forget_hunks(path);
            } else {
                self.ai.pending_edits.insert(FileKey::from(path), next_base);
            }
        }
    }

    pub fn ai_reject_hunk(&mut self, path: &str, key: &str, backend: &Backend) {
        let Some(base) = self.ai.pending_edits.get(path).cloned() else {
            return;
        };
        let Some(ed) = self.tabs.editors.get_mut(path) else {
            return;
        };
        let current = ed.doc.text();
        let list = hunks::compute(&base, &current);
        if let Some(h) = list.iter().find(|h| h.key == key)
            && let Ok(restored) = hunks::try_reject(&current, std::slice::from_ref(h))
        {
            ed.doc.replace_all(&restored);
            if restored == base {
                self.ai.pending_edits.remove(path);
                self.ai_forget_hunks(path);
            }
            self.saves.buffers.edit(
                path,
                std::time::Instant::now(),
                self.saves.buffers.autosave_ms,
            );
            let _ = self.ai_write_buffer_to_disk(path, backend);
        }
    }

    pub fn ai_keep_all(&mut self) {
        for path in self.ai.pending_edits.keys().cloned().collect::<Vec<_>>() {
            self.ai_forget_hunks(path.as_str());
        }
        self.ai.pending_edits.clear();
    }

    pub fn ai_revert_all(&mut self, backend: &Backend) {
        let edits = std::mem::take(&mut self.ai.pending_edits);
        for (path, orig) in edits {
            if let Some(ed) = self.tabs.editors.get_mut(&path) {
                ed.doc.replace_all(&orig);
                self.saves.buffers.edit(
                    &path,
                    std::time::Instant::now(),
                    self.saves.buffers.autosave_ms,
                );
                let _ = self.ai_write_buffer_to_disk(&path, backend);
            }
            self.ai_forget_hunks(path.as_str());
        }
    }

    pub fn ai_restore_checkpoint(&mut self, cp: &Checkpoint, backend: &Backend) {
        for (path, orig) in &cp.files {
            match orig {
                Some(text) => {
                    if let Some(ed) = self.tabs.editors.get_mut(path) {
                        ed.doc.replace_all(text);
                        self.saves.buffers.edit(
                            path,
                            std::time::Instant::now(),
                            self.saves.buffers.autosave_ms,
                        );
                        let _ = self.ai_write_buffer_to_disk(path, backend);
                    } else {
                        let full = self.info.root.join(path);
                        let _ = lemmata_env::fs::write_atomic(&full, text.as_bytes());
                    }
                    self.ai.pending_edits.remove(path);
                }
                None => {
                    let full = self.info.root.join(path);
                    let _ = std::fs::remove_file(full);
                    self.ai.pending_edits.remove(path);
                }
            }
            self.ai_forget_hunks(path.as_str());
        }
        self.notice("Restored files from AI checkpoint.", Tone::Info);
    }

    fn ai_start_turn(&mut self, backend: &Backend, settings: &Settings) {
        let prompt = self.ai.composer.trim().to_owned();
        if prompt.is_empty() || self.ai.streaming {
            return;
        }
        let Some(profile) = settings.ai.active().cloned() else {
            self.notice(
                "Add an AI provider profile in Preferences -> AI first.",
                Tone::Error,
            );
            return;
        };
        let (eff_mode, block_msg) = effective_mode(self.ai.mode, self.trusted, Some(profile.kind));
        if !self.trusted && profile.kind.is_local_harness() {
            self.notice(
                block_msg.unwrap_or("Local harnesses require a trusted project."),
                Tone::Error,
            );
            return;
        }

        self.sync_ai_mcp(backend, settings);

        let attachments = std::mem::take(&mut self.ai.attachments);
        self.ai.composer.clear();
        self.ai.turn_checkpoint.clear();

        let history = self.ai.current_thread().messages.clone();
        let harness_session_id = self.ai.current_thread().harness_session_id.clone();

        {
            let t = self.ai.current_thread_mut();
            if t.messages.is_empty() {
                t.title = prompt.chars().take(48).collect();
            }
            t.messages
                .push(Message::user(prompt.clone(), attachments.clone()));
            t.messages.push(Message::assistant());
            t.updated_unix_secs = now_unix();
        }

        let api_key = secret_store()
            .get(&profile.id, profile.env_var.as_deref())
            .map(|(k, _)| k);

        let active_cursor = self.tabs.active.as_deref().and_then(|p| {
            self.tabs
                .editors
                .get(p)
                .map(|ed| ed.doc.rope.char_to_line(ed.doc.selection.main().head) + 1)
        });
        let build_status = if self.build.building {
            "Building".to_owned()
        } else if let Some(out) = &self.build.outcome {
            format!("{:?}", out.status)
        } else {
            "Not built yet".to_owned()
        };
        let auto_context = lemmata_ai::types::AutoContext {
            project_name: self.info.name.clone(),
            main_file: Some(self.info.main.clone()),
            active_file: self.tabs.active.as_ref().map(|f| f.to_string()),
            cursor_line: active_cursor,
            open_tabs: self.tabs.list.iter().map(|f| f.to_string()).collect(),
            outline_summary: self
                .analysis
                .headings
                .iter()
                .map(|h| format!("{} ({}:{})", h.title, h.file, h.line))
                .collect(),
            build_status,
            error_count: self.build.errors(),
            warning_count: self.build.warnings(),
            project_instructions: lemmata_ai::read_project_instructions(
                &self.info.root,
                self.trusted,
            ),
        };

        let (mcp_url, mcp_token) = self
            .ai
            .mcp
            .as_ref()
            .map(|m| (Some(m.url.clone()), Some(m.token.clone())))
            .unwrap_or((None, None));

        let req = TurnRequest {
            profile,
            api_key,
            mode: eff_mode,
            trusted: self.trusted,
            project_root: self.info.root.clone(),
            auto_context,
            history,
            user_prompt: prompt,
            attachments,
            harness_session_id,
            mcp_url,
            mcp_token,
        };

        let bridge = Arc::new(WorkspaceToolBridge {
            project_gen: backend.project(),
            project_root: self.info.root.clone(),
            trusted: self.ai.bridge_trusted.clone(),
            apply_tx: backend.apply_sender(),
            egui_ctx: backend.egui_ctx(),
            shell: backend.shell.clone(),
        });

        let (tx, rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.ai.stream_rx = Some(rx);
        self.ai.cancel_tx = Some(cancel_tx);
        self.ai.streaming = true;

        let wake_ctx = backend.egui_ctx();
        let (fwd_tx, mut fwd_rx) = mpsc::unbounded_channel();
        let rt = backend.runtime_handle();
        rt.spawn(async move {
            while let Some(ev) = fwd_rx.recv().await {
                let _ = tx.send(ev);
                wake_ctx.request_repaint();
            }
        });
        rt.spawn(async move {
            let _done = DoneGuard(fwd_tx.clone());
            let _ = lemmata_ai::run_turn(req, bridge, fwd_tx, cancel_rx).await;
        });
    }

    // ── Sidebar UI ─────────────────────────────────────────────────────────

    pub fn ai_panel(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        let mut settings_changed = false;
        let mut close_clicked = false;
        let mut new_thread_clicked = false;
        let mut toggle_history = false;

        let body_rect = panels::side_head(ui, p, "AI", |acts| {
            if Button::icon(icons::X, "Close AI panel")
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .icon_size(14.0)
                .show_icon(acts, p)
                .on_hover_text("Close AI panel")
                .clicked()
            {
                close_clicked = true;
            }
            if Button::icon(icons::HISTORY, "Thread history")
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .icon_size(14.0)
                .on(self.ai.history_open)
                .show_icon(acts, p)
                .on_hover_text("Thread history")
                .clicked()
            {
                toggle_history = true;
            }
            if Button::icon(icons::PLUS, "New thread")
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .icon_size(14.0)
                .show_icon(acts, p)
                .on_hover_text("New thread")
                .clicked()
            {
                new_thread_clicked = true;
            }
        });

        if close_clicked {
            settings.sidebar_open = false;
            return true;
        }
        if new_thread_clicked {
            self.ai.new_thread();
        }
        if toggle_history {
            self.ai.history_open = !self.ai.history_open;
        }

        let inner = body_rect.shrink2(vec2(10.0, 6.0));
        if self.info.config.ai.disabled {
            let mut body = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            body.add_space(16.0);
            body.label(
                RichText::new(
                    "AI is disabled for this project in lemmata.toml ([ai] disabled = true).",
                )
                .size(12.5)
                .color(p.muted),
            );
            return settings_changed;
        }

        let mut top_y = inner.top();
        if self.ai.history_open {
            let mut hist_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(theme::R_MD))
                .inner_margin(Margin::same(8))
                .show(&mut hist_ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Recent threads").size(11.5).color(p.muted));
                    ui.add_space(4.0);
                    let mut pick = None;
                    for (i, t) in self.ai.threads.iter().enumerate() {
                        let sel = i == self.ai.active;
                        if ui
                            .selectable_label(sel, RichText::new(&t.title).size(12.0))
                            .clicked()
                        {
                            pick = Some(i);
                        }
                    }
                    if let Some(i) = pick {
                        self.ai.active = i;
                        self.ai.history_open = false;
                    }
                });
            top_y = hist_ui.min_rect().bottom() + 8.0;
        }

        // Bottom-anchored dock: thread fills everything above, and the optional changed-files tray,
        // @-mention picker, attach menu, and composer card sit flush against the bottom edge.
        let dock_h_id = ui.make_persistent_id("ai_dock_height");
        let last_dock_h = ui
            .data(|d| d.get_temp::<f32>(dock_h_id))
            .unwrap_or(148.0)
            .clamp(110.0, (inner.height() - 60.0).max(110.0));

        let thread_bottom = (inner.bottom() - last_dock_h - 8.0).max(top_y + 40.0);
        let thread_rect = Rect::from_min_max(
            pos2(inner.left(), top_y),
            pos2(inner.right(), thread_bottom),
        );
        let mut thread_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(thread_rect)
                .layout(egui::Layout::top_down(egui::Align::LEFT)),
        );

        let mut restore_cp: Option<Checkpoint> = None;
        let mut starter_prompt: Option<&'static str> = None;
        let mut open_first_changed = false;
        let mut insert_snippet: Option<String> = None;

        egui::ScrollArea::vertical()
            .id_salt("ai_thread_scroll")
            .auto_shrink([false, false])
            .max_height(thread_rect.height())
            .stick_to_bottom(true)
            .show(&mut thread_ui, |ui| {
                // Everything in the thread wraps or truncates inside this width; a long token or
                // code line may never widen the content past the panel.
                let thread_w = ui.available_width();
                ui.set_max_width(thread_w);
                let is_empty = self.ai.current_thread().messages.is_empty();
                if is_empty {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new(
                            "Ask about your manuscript, fix build errors, or edit LaTeX.",
                        )
                        .size(12.5)
                        .color(p.muted),
                    );
                    ui.add_space(12.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        for label in ["Fix build errors", "Review this section", "Find a citation"]
                        {
                            if Button::new(label)
                                .kind(Kind::Ghost)
                                .size(Size::Sm)
                                .show(ui, p)
                                .clicked()
                            {
                                starter_prompt = Some(label);
                            }
                        }
                    });
                } else {
                    let msgs = self.ai.current_thread().messages.clone();
                    for msg in &msgs {
                        match msg.role {
                            Role::User => {
                                egui::Frame::new()
                                    .fill(p.surface_3)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        if !msg.attachments.is_empty() {
                                            ui.horizontal_wrapped(|ui| {
                                                for att in &msg.attachments {
                                                    chip_badge(ui, p, &att.chip_label());
                                                }
                                            });
                                            ui.add_space(4.0);
                                        }
                                        ui.label(RichText::new(&msg.text).size(12.5).color(p.ink));
                                    });
                            }
                            Role::Assistant => {
                                for tc in &msg.tool_calls {
                                    let expanded = self.ai.expanded_tools.contains(&tc.id);
                                    let tone = match tc.status {
                                        ToolCallStatus::Running => p.accent,
                                        ToolCallStatus::Done => p.ok,
                                        ToolCallStatus::Error | ToolCallStatus::Denied => p.error,
                                    };
                                    let chev_icon = if expanded {
                                        icons::CHEVRON_DOWN
                                    } else {
                                        icons::CHEVRON_RIGHT
                                    };
                                    // One line: a long summary is cut with an ellipsis (full text
                                    // on hover), not allowed to run past the panel edge.
                                    let clicked = ui
                                        .horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            icons::show(ui, chev_icon, 12.0, tone);
                                            ui.add(
                                                egui::Button::new(
                                                    RichText::new(&tc.summary)
                                                        .size(11.5)
                                                        .color(tone),
                                                )
                                                .frame(false)
                                                .truncate(),
                                            )
                                            .on_hover_text(&tc.summary)
                                            .clicked()
                                        })
                                        .inner;
                                    if clicked {
                                        if expanded {
                                            self.ai.expanded_tools.remove(&tc.id);
                                        } else {
                                            self.ai.expanded_tools.insert(tc.id.clone());
                                        }
                                    }
                                    if expanded && !tc.output_preview.is_empty() {
                                        egui::Frame::new()
                                            .fill(p.surface)
                                            .stroke(Stroke::new(1.0, p.border))
                                            .corner_radius(CornerRadius::same(4))
                                            .inner_margin(Margin::same(6))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.add(egui::Label::new(wrapped_mono(
                                                    &tc.output_preview,
                                                    11.0,
                                                    p.muted,
                                                    ui.available_width(),
                                                )));
                                            });
                                    }
                                }
                                if !msg.text.is_empty() {
                                    ui.add_space(2.0);
                                    if let Some(code) = ai_markdown::render(ui, p, &msg.text) {
                                        insert_snippet = Some(code);
                                    }
                                }
                                if let Some(err) = &msg.error {
                                    ui.add_space(4.0);
                                    egui::Frame::new()
                                        .fill(p.error_soft)
                                        .stroke(Stroke::new(1.0, p.error))
                                        .corner_radius(CornerRadius::same(5))
                                        .inner_margin(Margin::same(6))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.label(RichText::new(err).size(12.0).color(p.error));
                                        });
                                }
                                if let Some(cp) = &msg.checkpoint {
                                    ui.add_space(4.0);
                                    egui::Frame::new()
                                        .fill(p.surface)
                                        .stroke(Stroke::new(1.0, p.border))
                                        .corner_radius(CornerRadius::same(5))
                                        .inner_margin(Margin::symmetric(8, 4))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.label(
                                                RichText::new(format!("Checkpoint · {}", cp.label))
                                                    .size(11.5)
                                                    .color(p.muted),
                                            );
                                            // Wrapped, so the two buttons drop to a second row
                                            // in a narrow panel instead of running off its edge.
                                            ui.horizontal_wrapped(|ui| {
                                                if Button::new("View changes")
                                                    .kind(Kind::Ghost)
                                                    .size(Size::Sm)
                                                    .show(ui, p)
                                                    .clicked()
                                                {
                                                    open_first_changed = true;
                                                }
                                                if Button::new("Restore")
                                                    .kind(Kind::Ghost)
                                                    .size(Size::Sm)
                                                    .show(ui, p)
                                                    .clicked()
                                                {
                                                    restore_cp = Some(cp.clone());
                                                }
                                            });
                                        });
                                }
                            }
                        }
                        ui.add_space(8.0);
                    }
                }

                if self.ai.streaming {
                    let status = turn_status(
                        self.ai.current_thread().messages.last(),
                        !self.ai.approvals.is_empty(),
                    );
                    working_row(ui, p, &status);
                }

                let mut decided: Vec<(usize, ApprovalDecision)> = Vec::new();
                for (i, appr) in self.ai.approvals.iter().enumerate() {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.warn))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(&appr.req.summary)
                                    .size(12.0)
                                    .strong()
                                    .color(p.ink),
                            );
                            if !appr.req.detail.is_empty() {
                                ui.add_space(4.0);
                                ui.add(egui::Label::new(wrapped_mono(
                                    &appr.req.detail,
                                    11.0,
                                    p.muted,
                                    ui.available_width(),
                                )));
                            }
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if Button::new("Allow")
                                    .kind(Kind::Primary)
                                    .size(Size::Sm)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    decided.push((i, ApprovalDecision::Allow));
                                }
                                if Button::new("Deny")
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    decided.push((i, ApprovalDecision::Deny));
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
                for (idx, dec) in decided.into_iter().rev() {
                    let mut item = self.ai.approvals.remove(idx);
                    if let Some(r) = item.responder.take() {
                        let _ = r.send(dec);
                    }
                }
            });

        let mut send_now = false;
        let mut stop_now = false;
        let mut keep_all = false;
        let mut revert_all = false;
        let mut jump_file: Option<String> = None;

        let dock_top = (inner.bottom() - last_dock_h).max(top_y + 48.0);
        let dock_rect = Rect::from_min_max(pos2(inner.left(), dock_top), inner.max);
        let mut dock_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(dock_rect)
                .layout(egui::Layout::top_down(egui::Align::LEFT)),
        );
        dock_ui.spacing_mut().item_spacing.y = 6.0;

        // Changed-files review tray directly above the composer.
        if !self.ai.pending_edits.is_empty() {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(theme::R_MD))
                .inner_margin(Margin::symmetric(8, 6))
                .show(&mut dock_ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let chev_icon = if self.ai.changed_tray_open {
                                icons::CHEVRON_DOWN
                            } else {
                                icons::CHEVRON_RIGHT
                            };
                            icons::show(ui, chev_icon, 13.0, p.muted);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!(
                                            "{} file(s) changed",
                                            self.ai.pending_edits.len()
                                        ))
                                        .size(11.5)
                                        .color(p.ink),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                self.ai.changed_tray_open = !self.ai.changed_tray_open;
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if Button::new("Revert all")
                                        .kind(Kind::Ghost)
                                        .size(Size::Sm)
                                        .show(ui, p)
                                        .clicked()
                                    {
                                        revert_all = true;
                                    }
                                    if Button::new("Keep all")
                                        .kind(Kind::Primary)
                                        .size(Size::Sm)
                                        .show(ui, p)
                                        .clicked()
                                    {
                                        keep_all = true;
                                    }
                                },
                            );
                        });
                        if self.ai.changed_tray_open {
                            ui.add_space(4.0);
                            for path in self.ai.pending_edits.keys() {
                                let hs = self.ai_hunks_for(path);
                                let added: usize =
                                    hs.iter().map(|h| h.new_text.lines().count()).sum();
                                let removed: usize =
                                    hs.iter().map(|h| h.old_text.lines().count()).sum();
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(path.as_str())
                                                    .size(11.5)
                                                    .color(p.ink),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        jump_file = Some(path.as_str().to_owned());
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(format!("-{removed}"))
                                                    .size(11.0)
                                                    .color(p.error),
                                            );
                                            ui.label(
                                                RichText::new(format!("+{added}"))
                                                    .size(11.0)
                                                    .color(p.ok),
                                            );
                                        },
                                    );
                                });
                            }
                        }
                    });
                });
        }

        // Inline @-mention picker docked directly above the composer when typing `@...`.
        if let Some((prefix_start, query)) = trailing_mention(&self.ai.composer) {
            let q = query.to_lowercase();
            let mut paths = Vec::new();
            collect_tree_paths(&self.info.tree, &mut paths);
            let mut picked: Option<Attachment> = None;
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border_strong))
                .corner_radius(CornerRadius::same(theme::R_MD))
                .inner_margin(Margin::same(6))
                .show(&mut dock_ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        if "page".contains(&q) {
                            let cur_page = self.pane.view.current_page.max(1);
                            if ui
                                .selectable_label(
                                    false,
                                    RichText::new(format!("@page (PDF page {cur_page})"))
                                        .size(11.5),
                                )
                                .clicked()
                            {
                                let png = backend
                                    .shell
                                    .read_pdf()
                                    .ok()
                                    .and_then(|b| render_pdf_bytes_page(b, cur_page).ok());
                                picked = Some(Attachment::PdfPage {
                                    page: cur_page,
                                    png_base64: png,
                                });
                            }
                        }
                        for fp in paths
                            .iter()
                            .filter(|fp| q.is_empty() || fp.to_lowercase().contains(&q))
                            .take(5)
                        {
                            if ui
                                .selectable_label(false, RichText::new(fp).size(11.5))
                                .clicked()
                            {
                                picked = Some(Attachment::File { path: fp.clone() });
                            }
                        }
                        for h in self
                            .analysis
                            .headings
                            .iter()
                            .filter(|h| q.is_empty() || h.title.to_lowercase().contains(&q))
                            .take(3)
                        {
                            if ui
                                .selectable_label(
                                    false,
                                    RichText::new(format!("§ {}", h.title)).size(11.5),
                                )
                                .clicked()
                            {
                                picked = Some(Attachment::Section {
                                    file: h.file.clone(),
                                    title: h.title.clone(),
                                    line: h.line as usize,
                                });
                            }
                        }
                    });
                });
            if let Some(att) = picked {
                self.ai.composer.truncate(prefix_start);
                self.ai.attachments.push(att);
            }
        }

        // Optional attach popover directly above the composer.
        if self.ai.attach_menu_open {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(theme::R_MD))
                .inner_margin(Margin::symmetric(8, 6))
                .show(&mut dock_ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        if Button::new("Attach PDF page")
                            .kind(Kind::Ghost)
                            .size(Size::Sm)
                            .show(ui, p)
                            .clicked()
                        {
                            let page = self.pane.view.current_page.max(1);
                            let png = backend
                                .shell
                                .read_pdf()
                                .ok()
                                .and_then(|bytes| render_pdf_bytes_page(bytes, page).ok());
                            self.ai.attachments.push(Attachment::PdfPage {
                                page,
                                png_base64: png,
                            });
                            self.ai.attach_menu_open = false;
                        }
                        if Button::new("Attach build errors")
                            .kind(Kind::Ghost)
                            .size(Size::Sm)
                            .show(ui, p)
                            .clicked()
                        {
                            for d in self.build.diagnostics.iter().take(5) {
                                self.ai.attachments.push(Attachment::Diagnostic {
                                    file: d.file.clone(),
                                    line: d.line,
                                    severity: format!("{:?}", d.severity),
                                    message: d.message.clone(),
                                });
                            }
                            self.ai.attach_menu_open = false;
                        }
                    });
                });
        }

        let composer_id = dock_ui.make_persistent_id("ai_composer_input");
        let composer_focused = dock_ui.ctx().memory(|m| m.has_focus(composer_id));
        let composer_stroke = if composer_focused {
            p.accent
        } else {
            p.border_strong
        };

        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, composer_stroke))
            .corner_radius(CornerRadius::same(theme::R_MD))
            .inner_margin(Margin::same(10))
            .show(&mut dock_ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 6.0;

                    // Context row: active file chip on the left, compact `+` attach icon on the right.
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if let Some(active) = &self.tabs.active {
                            let base = active.rsplit(['/', '\\']).next().unwrap_or(active);
                            chip_badge(ui, p, base);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if Button::icon(icons::PLUS, "Attach PDF page or build errors")
                                .kind(Kind::Ghost)
                                .size(Size::Sm)
                                .icon_size(14.0)
                                .on(self.ai.attach_menu_open)
                                .show_icon(ui, p)
                                .on_hover_text("Attach PDF page or build errors")
                                .clicked()
                            {
                                self.ai.attach_menu_open = !self.ai.attach_menu_open;
                            }
                        });
                    });

                    if !self.ai.attachments.is_empty() {
                        let mut remove_att: Option<usize> = None;
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                            for (i, att) in self.ai.attachments.iter().enumerate() {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(format!("{} ×", att.chip_label()))
                                                .size(11.0)
                                                .color(p.accent_text),
                                        )
                                        .fill(p.accent_soft)
                                        .corner_radius(CornerRadius::same(4)),
                                    )
                                    .clicked()
                                {
                                    remove_att = Some(i);
                                }
                            }
                        });
                        if let Some(i) = remove_att {
                            self.ai.attachments.remove(i);
                        }
                    }

                    let edit = egui::TextEdit::multiline(&mut self.ai.composer)
                        .id(composer_id)
                        .hint_text(
                            RichText::new("Ask or edit… (@ for files, sections, pages)")
                                .color(p.faint),
                        )
                        .text_color(p.ink)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .frame(egui::Frame::NONE)
                        .font(FontId::proportional(13.0));
                    let resp = ui.add(edit);
                    if self.ai.focus_composer {
                        resp.request_focus();
                        self.ai.focus_composer = false;
                    }
                    if resp.has_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift)
                    {
                        self.ai.composer = self.ai.composer.trim_end_matches('\n').to_owned();
                        send_now = true;
                    }

                    // Footer row: exact pixel budget across [Ask|Agent] [Profile ▾] [Send] — all 26 px tall.
                    let row_w = ui.available_width();
                    let mode_w = 88.0;
                    let send_w = 54.0;
                    let gap = 6.0;
                    let combo_w = (row_w - mode_w - send_w - gap * 2.0).max(60.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        compact_mode_toggle(ui, p, &mut self.ai.mode, self.trusted, mode_w);
                        if compact_profile_select(ui, p, settings, combo_w) {
                            settings_changed = true;
                        }
                        if self.ai.streaming {
                            if Button::new("Stop")
                                .kind(Kind::Ghost)
                                .size(Size::Sm)
                                .min_width(send_w)
                                .show(ui, p)
                                .clicked()
                            {
                                stop_now = true;
                            }
                        } else if Button::new("Send")
                            .kind(Kind::Primary)
                            .size(Size::Sm)
                            .min_width(send_w)
                            .enabled(!self.ai.composer.trim().is_empty())
                            .show(ui, p)
                            .clicked()
                        {
                            send_now = true;
                        }
                    });
                });
            });

        let actual_dock_h = dock_ui.min_rect().height();
        if (actual_dock_h - last_dock_h).abs() > 0.5 && actual_dock_h > 40.0 {
            ui.data_mut(|d| d.insert_temp(dock_h_id, actual_dock_h));
            ui.ctx().request_repaint();
        }

        if keep_all {
            self.ai_keep_all();
        } else if revert_all {
            self.ai_revert_all(backend);
        } else if let Some(path) = jump_file {
            self.goto(backend, &path, 1);
        }

        if let Some(cp) = restore_cp {
            self.ai_restore_checkpoint(&cp, backend);
        }
        if let Some(code) = insert_snippet
            && let Some(path) = self.tabs.active.clone()
        {
            let indent = self.indent;
            if let Some(ed) = self.tabs.editors.get_mut(&path) {
                ed.insert_literal_block(&code, indent);
                self.saves.buffers.edit(
                    &path,
                    std::time::Instant::now(),
                    self.saves.buffers.autosave_ms,
                );
            }
        }
        if open_first_changed && let Some(first) = self.ai.pending_edits.keys().next().cloned() {
            self.goto(backend, first.as_str(), 1);
        }
        if let Some(st) = starter_prompt {
            self.ai.composer = st.into();
            self.ai_start_turn(backend, settings);
        }

        if stop_now {
            self.ai.cancel_stream();
        } else if send_now {
            self.ai_start_turn(backend, settings);
        }

        settings_changed
    }
}

/// Compact 26 px tall `Ask | Agent` segmented pill sized to `total_w`.
fn compact_mode_toggle(
    ui: &mut Ui,
    p: &Palette,
    mode: &mut ComposerMode,
    trusted: bool,
    total_w: f32,
) {
    let ask_active = *mode == ComposerMode::Ask || !trusted;
    let (track, _) = ui.allocate_exact_size(vec2(total_w, 26.0), egui::Sense::hover());
    let painter = ui.painter().clone();
    painter.rect_filled(track, CornerRadius::same(theme::R), p.surface_3);

    let inner_h = 22.0;
    let pad = 2.0;
    let ask_w = ((total_w - pad * 3.0) * 0.44).round();
    let agent_w = total_w - pad * 3.0 - ask_w;
    let ask_rect = Rect::from_min_size(
        pos2(track.left() + pad, track.top() + pad),
        vec2(ask_w, inner_h),
    );
    let agent_rect = Rect::from_min_size(
        pos2(ask_rect.right() + pad, track.top() + pad),
        vec2(agent_w, inner_h),
    );

    let font = FontId::new(11.5, theme::font::sans_500());
    let draw_tab = |rect: Rect, label: &str, active: bool, enabled: bool| -> egui::Response {
        let id = ui.scope_id().with(("ai_mode_tab", label));
        let sense = if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let resp = ui.interact(rect, id, sense);
        if active {
            painter.rect(
                rect,
                CornerRadius::same(theme::R.saturating_sub(2)),
                p.surface,
                Stroke::new(1.0, p.card_hairline),
                StrokeKind::Inside,
            );
        }
        let color = if !enabled {
            p.faint
        } else if active || resp.hovered() {
            p.ink
        } else {
            p.muted
        };
        let galley = painter.layout_no_wrap(label.to_owned(), font.clone(), color);
        let pos = pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(pos, galley, color);
        resp
    };

    if draw_tab(ask_rect, "Ask", ask_active, true).clicked() {
        *mode = ComposerMode::Ask;
    }
    let agent_resp = draw_tab(agent_rect, "Agent", !ask_active, trusted);
    if !trusted {
        agent_resp.on_hover_text(
            "Restricted project: trust this folder to use Agent edits or local harnesses.",
        );
    } else if agent_resp.clicked() {
        *mode = ComposerMode::Agent;
    }
}

/// Compact 26 px tall profile dropdown styled to match `widgets::select`, eliding long names.
fn compact_profile_select(ui: &mut Ui, p: &Palette, settings: &mut Settings, width: f32) -> bool {
    let mut changed = false;
    let active_label = settings
        .ai
        .active()
        .map(|pr| pr.name.as_str())
        .unwrap_or("No profile")
        .to_owned();
    ui.allocate_ui(vec2(width, 26.0), |ui| {
        ui.spacing_mut().interact_size.y = 26.0;
        ui.spacing_mut().button_padding = vec2(8.0, 0.0);
        let w = &mut ui.visuals_mut().widgets;
        for state in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            state.weak_bg_fill = p.surface;
            state.bg_fill = p.surface;
            state.expansion = 0.0;
            state.corner_radius = CornerRadius::same(theme::R);
        }
        w.inactive.bg_stroke = Stroke::new(1.0, p.border_strong);
        w.hovered.bg_stroke = Stroke::new(1.0, p.faint);
        w.active.bg_stroke = Stroke::new(1.0, p.accent);
        w.open.bg_stroke = Stroke::new(1.0, p.accent);
        let ink = p.ink;
        egui::ComboBox::from_id_salt("ai_profile_pick")
            .width(width)
            .truncate()
            .icon(move |ui, rect, _, _| {
                icons::paint(
                    ui.painter(),
                    Rect::from_center_size(rect.center(), vec2(14.0, 14.0)),
                    icons::CHEVRON_DOWN,
                    ink,
                )
            })
            .selected_text(RichText::new(&active_label).size(11.5).color(p.ink))
            .show_ui(ui, |ui| {
                for prof in &settings.ai.profiles {
                    let selected = settings.ai.active_profile.as_deref() == Some(&prof.id);
                    if ui.selectable_label(selected, &prof.name).clicked() {
                        settings.ai.active_profile = Some(prof.id.clone());
                        changed = true;
                    }
                }
            });
    });
    changed
}

fn chip_badge(ui: &mut Ui, p: &Palette, text: &str) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.0), p.muted);
    let size = galley.size() + vec2(10.0, 4.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(4), p.surface_3);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    ui.painter()
        .galley(pos2(rect.left() + 5.0, rect.top() + 2.0), galley, p.muted);
}

fn trailing_mention(s: &str) -> Option<(usize, &str)> {
    let start = s
        .rfind(|c: char| c.is_whitespace())
        .map(|i| i + 1)
        .unwrap_or(0);
    let tok = &s[start..];
    tok.strip_prefix('@').map(|q| (start, q))
}

/// Monospace text that wraps at `width`, breaking inside a word when one is wider than the line
/// (tool output, shell commands, paths).
fn wrapped_mono(text: &str, size: f32, color: egui::Color32, width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id: FontId::monospace(size),
            color,
            ..Default::default()
        },
    );
    job.wrap.max_width = width;
    job.wrap.break_anywhere = true;
    job
}

/// What the assistant is doing while a turn streams: the line beside the throbber. A pending
/// approval wins (nothing moves until the user answers), then a running tool, then whether any
/// text has arrived yet.
fn turn_status(last: Option<&Message>, awaiting_approval: bool) -> String {
    if awaiting_approval {
        return "Waiting for your approval…".into();
    }
    let Some(m) = last.filter(|m| m.role == Role::Assistant) else {
        return "Thinking…".into();
    };
    if let Some(tc) = m
        .tool_calls
        .iter()
        .rev()
        .find(|c| matches!(c.status, ToolCallStatus::Running))
    {
        return format!("Running {}", tc.summary);
    }
    if m.text.is_empty() {
        "Thinking…".into()
    } else {
        "Writing…".into()
    }
}

/// A spinning arc over a faint ring, in the palette's accent: the "working" mark of a turn in flight.
fn throbber(ui: &mut Ui, p: &Palette, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let center = rect.center();
    let radius = size * 0.5 - 1.5;
    let painter = ui.painter();
    painter.circle_stroke(center, radius, Stroke::new(2.0, p.border_strong));
    let tau = std::f32::consts::TAU;
    let start = (ui.input(|i| i.time) as f32 * tau / 0.9).rem_euclid(tau);
    let steps = 14;
    let points = (0..=steps)
        .map(|k| {
            let a = start + tau * 0.28 * k as f32 / steps as f32;
            center + radius * vec2(a.cos(), a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(2.5, p.accent)));
}

/// The throbber row at the end of the thread while a turn streams.
fn working_row(ui: &mut Ui, p: &Palette, status: &str) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        throbber(ui, p, 16.0);
        ui.add(
            egui::Label::new(RichText::new(status).size(12.0).color(p.muted))
                .truncate()
                .selectable(false),
        );
    });
    ui.add_space(6.0);
    // The arc turns on its own clock: keep frames coming while it is on screen.
    ui.ctx().request_repaint_after(theme::ANIMATION_FRAME);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::store::Dirs;

    #[test]
    fn edit_file_reports_a_failed_disk_write() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        let doc = "\\documentclass{article}\n\\begin{document}\nHello.\n\\end{document}\n";
        std::fs::write(proj.join("main.tex"), doc).unwrap();
        let dirs = Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let backend = Backend::new(eframe::egui::Context::default(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);

        // A read-only folder makes the atomic write (temp file + rename) fail.
        std::fs::set_permissions(&proj, std::fs::Permissions::from_mode(0o555)).unwrap();
        let res = ws.ai_apply_file_edit("main.tex", Some("Hello."), "Bye.", &backend);
        std::fs::set_permissions(&proj, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = res.expect_err("a failed save must not be reported as success");
        assert!(err.contains("main.tex"), "{err}");
        assert_eq!(std::fs::read_to_string(proj.join("main.tex")).unwrap(), doc);
    }

    #[test]
    fn create_file_refuses_a_symlinked_directory_escape() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, proj.join("figures")).unwrap();
        let dirs = Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let backend = Backend::new(eframe::egui::Context::default(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        // Untrusted: a symlinked directory must not let the write land outside the project.
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, false);

        let err = ws
            .ai_create_file("figures/escape.tex", "x", &backend)
            .expect_err("a write through a symlinked directory must be refused");
        assert!(err.contains("figures/escape.tex"), "{err}");
        assert!(
            !outside.join("escape.tex").exists(),
            "the file was created outside the project"
        );
    }

    #[test]
    fn run_shell_caps_output() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "head -c 1000000 /dev/zero"]);
        let (status, out, _err, timed_out) =
            run_shell_capped_with(cmd, std::time::Duration::from_secs(30), 1024).unwrap();
        assert!(status.success());
        assert!(!timed_out);
        assert!(out.contains("output truncated"), "{out:?}");
        assert!(out.len() < 1200, "cap was {out:?}");
    }

    #[test]
    fn run_shell_times_out_and_stops_the_tree() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 30"]);
        let start = std::time::Instant::now();
        let (_status, _out, _err, timed_out) =
            run_shell_capped_with(cmd, std::time::Duration::from_millis(150), 1024).unwrap();
        assert!(timed_out);
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn mcp_retry_backs_off_after_a_failure() {
        assert!(mcp_retry_due(None));
        assert!(!mcp_retry_due(Some(std::time::Instant::now())));
        assert!(mcp_retry_due(Some(std::time::Instant::now() - MCP_RETRY)));
    }

    #[test]
    fn ai_hunks_follow_the_document() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\na\nb\n\\end{document}\n",
        )
        .unwrap();
        let dirs = Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let backend = Backend::new(eframe::egui::Context::default(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        ws.tabs.editors.insert(
            "main.tex".into(),
            crate::editor::view::Editor::new("a\nb\n", false),
        );
        ws.ai.pending_edits.insert("main.tex".into(), "a\n".into());

        let first = ws.ai_hunks_for("main.tex");
        assert_eq!(first.len(), 1);
        assert!(first[0].new_text.contains('b'));

        // The editor shading is rebuilt when the hunks change, not on every frame (SH-03).
        let synced = ws.sync_ai_diff_lines("main.tex");
        assert!(std::sync::Arc::ptr_eq(&synced, &first));
        let shaded = ws.tabs.editors["main.tex"].ai_diff_lines.clone();
        assert!(!shaded.is_empty());
        let again = ws.sync_ai_diff_lines("main.tex");
        assert!(
            std::sync::Arc::ptr_eq(&again, &synced),
            "an unchanged hunk list must not be recomputed"
        );
        assert_eq!(ws.tabs.editors["main.tex"].ai_diff_lines, shaded);

        ws.tabs
            .editors
            .get_mut("main.tex")
            .unwrap()
            .doc
            .replace_all("a\nc\n");
        let second = ws.ai_hunks_for("main.tex");
        assert!(
            second.iter().any(|h| h.new_text.contains('c')),
            "the cache must follow the edited document: {second:?}"
        );
        let resynced = ws.sync_ai_diff_lines("main.tex");
        assert!(
            !std::sync::Arc::ptr_eq(&resynced, &synced),
            "an edit must rebuild the hunk list and the shading"
        );
    }

    /// A workspace over a one-file project, with the tempdir outliving every other value.
    fn ai_workspace() -> (crate::testing::TempDir, Dirs, Backend, Workspace) {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let dirs = Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let backend = Backend::new(eframe::egui::Context::default(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        (tmp, dirs, backend, ws)
    }

    /// F-02: keeping the last hunk ends the review, so its green shading must be cleared, not
    /// left behind by the cached generation.
    #[test]
    fn keeping_the_last_ai_hunk_clears_the_diff_shading() {
        let (_tmp, _dirs, _backend, mut ws) = ai_workspace();
        ws.tabs.editors.insert(
            "main.tex".into(),
            crate::editor::view::Editor::new("a\nb\n", false),
        );
        ws.ai.pending_edits.insert("main.tex".into(), "a\n".into());
        let hunks = ws.ai_hunks_for("main.tex");
        assert_eq!(hunks.len(), 1);
        ws.sync_ai_diff_lines("main.tex");
        assert!(!ws.tabs.editors["main.tex"].ai_diff_lines.is_empty());

        ws.ai_keep_hunk("main.tex", &hunks[0].key);
        assert!(!ws.ai.pending_edits.contains_key("main.tex"));
        ws.sync_ai_diff_lines("main.tex");
        assert!(
            ws.tabs.editors["main.tex"].ai_diff_lines.is_empty(),
            "the kept hunk's shading must not survive the end of the review"
        );
    }

    /// F-02, the other way: rejecting the last hunk restores the baseline and clears the shading.
    #[test]
    fn rejecting_the_last_ai_hunk_clears_the_diff_shading() {
        let (_tmp, _dirs, backend, mut ws) = ai_workspace();
        ws.tabs.editors.insert(
            "main.tex".into(),
            crate::editor::view::Editor::new("a\nb\n", false),
        );
        ws.ai.pending_edits.insert("main.tex".into(), "a\n".into());
        let hunks = ws.ai_hunks_for("main.tex");
        assert_eq!(hunks.len(), 1);
        ws.sync_ai_diff_lines("main.tex");
        assert!(!ws.tabs.editors["main.tex"].ai_diff_lines.is_empty());

        ws.ai_reject_hunk("main.tex", &hunks[0].key, &backend);
        assert!(!ws.ai.pending_edits.contains_key("main.tex"));
        assert_eq!(ws.tabs.editors["main.tex"].doc.text(), "a\n");
        ws.sync_ai_diff_lines("main.tex");
        assert!(
            ws.tabs.editors["main.tex"].ai_diff_lines.is_empty(),
            "the rejected hunk's shading must not survive the end of the review"
        );
    }

    /// F-05: `Doc::version` restarts at 0 for a new editor, so a cache keyed by path, version
    /// and baseline alone would hand the old editor's hunks to the new one.
    #[test]
    fn the_hunk_cache_does_not_leak_between_editors_of_the_same_path() {
        let (_tmp, _dirs, _backend, mut ws) = ai_workspace();
        let first = crate::editor::view::Editor::new("a\nb\n", false);
        let first_id = first.id;
        ws.tabs.editors.insert("main.tex".into(), first);
        ws.ai.pending_edits.insert("main.tex".into(), "a\n".into());
        let before = ws.ai_hunks_for("main.tex");
        assert!(before.iter().any(|h| h.new_text.contains('b')));

        // Same path, same document version and baseline: only the editor id differs.
        let second = crate::editor::view::Editor::new("a\nc\n", false);
        assert_ne!(second.id, first_id);
        assert_eq!(second.doc.version, 0);
        ws.tabs.editors.insert("main.tex".into(), second);
        let after = ws.ai_hunks_for("main.tex");
        assert!(
            after.iter().any(|h| h.new_text.contains('c')),
            "the old editor's hunks leaked: {after:?}"
        );
        assert!(!after.iter().any(|h| h.new_text.contains('b')));
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;
    use lemmata_ai::ToolCallEntry;

    fn tool(summary: &str, status: ToolCallStatus) -> ToolCallEntry {
        ToolCallEntry {
            id: summary.into(),
            name: "t".into(),
            summary: summary.into(),
            args_preview: String::new(),
            output_preview: String::new(),
            status,
        }
    }

    #[test]
    fn status_follows_the_turn() {
        assert_eq!(turn_status(None, false), "Thinking…");
        let user = Message::user("hi", Vec::new());
        assert_eq!(turn_status(Some(&user), false), "Thinking…");

        let mut m = Message::assistant();
        assert_eq!(turn_status(Some(&m), false), "Thinking…");
        m.text = "partial".into();
        assert_eq!(turn_status(Some(&m), false), "Writing…");

        m.tool_calls
            .push(tool("Read main.tex", ToolCallStatus::Done));
        assert_eq!(turn_status(Some(&m), false), "Writing…");
        m.tool_calls
            .push(tool("Edit main.tex", ToolCallStatus::Running));
        assert_eq!(turn_status(Some(&m), false), "Running Edit main.tex");

        assert_eq!(turn_status(Some(&m), true), "Waiting for your approval…");
    }
}
