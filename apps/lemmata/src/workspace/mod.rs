//! The editor screen for one open project: what App.svelte did once a project was open. The tabs
//! and their editors, saving with conflict checks, outside changes, the session, and the layout
//! of toolbar, sidebar, code column and PDF pane.

pub mod ai;
mod ai_markdown;
mod analysis;
mod arxiv;
mod bib;
pub mod buffers;
mod build;
mod chapters;
mod checks;
mod chrome;
pub mod dock;
pub mod files;
mod frame;
mod history;
mod insert;
mod language;
mod lifecycle;
mod nav;
mod notices;
mod overlays;
pub mod palette;
pub mod panels;
mod pdf_compare;
mod preamble;
pub mod preflight;
mod presentation;
pub mod project_settings;
mod quick_diff;
mod rename;
mod saves;
mod search;
pub mod session;
mod share;
mod sheets;
mod shortcuts;
mod sidebar;
mod spelling;
mod symbols;
mod tabs;
mod timers;
pub mod tree;
pub mod viewer;

use crate::backend::{Backend, Msg};
use crate::editor::commands::Indent;
use crate::editor::view::{self, Editor};
use crate::icons;
pub(crate) use crate::paths::{FileKey, FolderKey};
use crate::store::{Dirs, Settings};
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind};
use buffers::{Buffers, OutsideChange, WriteResult};
use eframe::egui::{self, FontId, Rect, Stroke, Ui, pos2, vec2};
use lemmata_project::Heading;
use lemmata_shell::ProjectInfo;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// What the editor screen asks of the app.
#[derive(Debug, PartialEq)]
pub enum Action {
    /// Back to all projects.
    Library,
    /// A setting changed (layout, widths, tree sort…); save it.
    Settings,
    Preferences,
    /// Preferences opened on the section of one setting (an index of `prefs_search::INDEX`).
    PreferencesAt(usize),
    /// Preferences' snippet editor on its own.
    Snippets,
    /// "Report a problem…".
    Report,
    /// "Save as template…" for this project's folder.
    SaveTemplate(String),
    /// Switch directly to another project folder (`OV-11`).
    SwitchProject(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Info,
    Ok,
    Error,
}

pub struct Notice {
    pub text: String,
    pub tone: Tone,
    pub at: Instant,
    /// A button that does something about it; such notices stay until dismissed, like errors.
    pub action: Option<NoticeAction>,
    /// A second choice beside it.
    pub also: Option<NoticeAction>,
}

impl Notice {
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            at: Instant::now(),
            action: None,
            also: None,
        }
    }
    pub fn action(mut self, a: NoticeAction) -> Self {
        self.action = Some(a);
        self
    }
    pub fn also(mut self, a: NoticeAction) -> Self {
        self.also = Some(a);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NoticeAction {
    /// Adds `\usepackage{…}` for something just inserted.
    AddPackage(String),
    /// Downloads a spell-check dictionary.
    Download(String),
    /// Export for arXiv although the build failed (`OV-6`).
    ArxivAnyway {
        flatten: bool,
        include_readme: bool,
    },
    BuildExport(crate::backend::Save),
    ExportOlder(crate::backend::Save),
    /// Export the PDF of the latest build although it has errors.
    ExportAnyway(crate::backend::Save),
    /// Build normally again after a draft export.
    DraftOff,
    /// Clear `include_only` chapter filtering and rebuild all chapters (`OV-8`).
    IncludeAllChapters,
    /// Retry a failed `latexdiff` build with safer flags (`OV-3`).
    RetryDiff {
        git_rev: Option<String>,
        snapshot_id: Option<String>,
        label: String,
        mode: lemmata_history::DiffMode,
    },
    /// Loads zotero.bib in the main file.
    LinkZotero,
    /// Puts back the pasted text a table was made from: the file, where, the table, the text.
    PasteAsText(String, usize, String, String),
    /// Undoes the last file operation in the tree.
    UndoFiles,
    /// Opens project settings (shell escape, trust).
    ProjectSettings,
}

impl NoticeAction {
    fn label(&self) -> &'static str {
        match self {
            NoticeAction::AddPackage(_) => "Add it",
            NoticeAction::Download(_) => "Download",
            NoticeAction::ArxivAnyway { .. } => "Export anyway",
            NoticeAction::BuildExport(_) => "Build and export",
            NoticeAction::ExportOlder(_) => "Export older PDF",
            NoticeAction::ExportAnyway(_) => "Export anyway",
            NoticeAction::DraftOff => "Switch to Normal",
            NoticeAction::IncludeAllChapters => "Include all chapters",
            NoticeAction::RetryDiff { mode, .. } => match mode {
                lemmata_history::DiffMode::SafeMath => "Retry (safe math)",
                lemmata_history::DiffMode::NoFlatten => "Retry (non-flattened)",
                lemmata_history::DiffMode::Default => "Retry diff",
            },
            NoticeAction::LinkZotero => "Add it",
            NoticeAction::PasteAsText(..) => "Paste as text instead",
            NoticeAction::UndoFiles => "Undo",
            NoticeAction::ProjectSettings => "Project settings",
        }
    }
}

#[derive(Clone)]
pub struct NoticeEntry {
    pub text: String,
    pub tone: Tone,
    pub time_ms: f64,
}

/// Which drop-down is open in the editor screen.
#[derive(Clone, PartialEq)]
pub enum Menu {
    Main(Rect),
    Compile(Rect),
    Chapters(Rect),
    Targets(Rect),
    Notices(Rect),
    Sort(Rect),
    Heading(Rect),
    /// The edit bar's code-block languages.
    Code(Rect),
    /// Overflow actions from the edit bar at narrow editor widths.
    EditMore(Rect),
    Tab(String, Rect),
    /// The tree's right-click menu: on a row, or on its empty space.
    Tree(Option<FileKey>, Rect),
}

/// Work that waits for the writes in flight.
pub type AfterWrites = Box<dyn FnOnce(&mut Workspace, &Backend)>;

/// Callback run when a serialized `lemmata.toml` write completes.
pub(super) type ConfigDone =
    Box<dyn FnOnce(&mut Workspace, &Backend, Result<lemmata_shell::ProjectInfo, String>) + Send>;

/// One pending `lemmata.toml` write queued behind an in-flight `write_config` (`BUG-082`).
pub(super) struct ConfigWrite {
    pub(super) config: lemmata_project::Config,
    pub(super) on_done: Option<ConfigDone>,
}

/// Per-version cache of `\include` chapters and live `\includeonly` detection for an open `main.tex` (`OV-8`).
struct LiveMainScan {
    path: String,
    version: u64,
    chapters: Vec<String>,
    has_includeonly: bool,
}

/// Maximum entries retained in [`NavHistory`] back/forward stacks (`WF-2`).
const NAV_HISTORY_CAP: usize = 100;

/// One saved editor location in the bounded navigation history (`WF-2`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavLoc {
    pub file: FileKey,
    /// 1-based line number.
    pub line: usize,
    /// 0-based char column on `line`.
    pub col: usize,
    /// 0-based char offset in the buffer (mapped through `Doc::journal` on edits).
    pub offset: usize,
}

/// Bounded browser-style editor navigation history (`WF-2`).
#[derive(Default, Debug)]
pub struct NavHistory {
    back: VecDeque<NavLoc>,
    forward: Vec<NavLoc>,
    /// Suppresses recording while replaying a back/forward step.
    navigating: bool,
}

impl NavHistory {
    pub fn record(&mut self, loc: NavLoc) {
        if self.navigating || loc.file.as_str().is_empty() {
            return;
        }
        if let Some(last) = self.back.back_mut()
            && last.file == loc.file
            && last.line == loc.line
        {
            *last = loc;
            self.forward.clear();
            return;
        }
        self.back.push_back(loc);
        while self.back.len() > NAV_HISTORY_CAP {
            self.back.pop_front();
        }
        self.forward.clear();
    }

    pub fn go_back(&mut self, current: Option<NavLoc>) -> Option<NavLoc> {
        let target = loop {
            let candidate = self.back.pop_back()?;
            if current
                .as_ref()
                .is_some_and(|cur| cur.file == candidate.file && cur.line == candidate.line)
            {
                continue;
            }
            break candidate;
        };
        if let Some(cur) = current
            && self
                .forward
                .last()
                .is_none_or(|top| top.file != cur.file || top.line != cur.line)
        {
            self.forward.push(cur);
            if self.forward.len() > NAV_HISTORY_CAP {
                self.forward.remove(0);
            }
        }
        Some(target)
    }

    pub fn go_forward(&mut self, current: Option<NavLoc>) -> Option<NavLoc> {
        let target = loop {
            let candidate = self.forward.pop()?;
            if current
                .as_ref()
                .is_some_and(|cur| cur.file == candidate.file && cur.line == candidate.line)
            {
                continue;
            }
            break candidate;
        };
        if let Some(cur) = current
            && self
                .back
                .back()
                .is_none_or(|top| top.file != cur.file || top.line != cur.line)
        {
            self.back.push_back(cur);
            while self.back.len() > NAV_HISTORY_CAP {
                self.back.pop_front();
            }
        }
        Some(target)
    }

    /// Maps stored offsets (and recomputes 1-based `line` and 0-based `col`) for `file` across
    /// `journal` edits against the post-edit `doc` (`WF-2`).
    pub fn map_edits(
        &mut self,
        file: &str,
        journal: &[crate::editor::buffer::ChangeSet],
        doc: &crate::editor::buffer::Doc,
    ) {
        if journal.is_empty() {
            return;
        }
        let max_len = doc.len();
        for loc in self.back.iter_mut().chain(self.forward.iter_mut()) {
            if loc.file != file {
                continue;
            }
            let mapped =
                crate::editor::buffer::Doc::map_through(journal, loc.offset, 1).min(max_len);
            loc.offset = mapped;
            let n = doc.line_of(mapped);
            loc.line = n + 1;
            loc.col = mapped.saturating_sub(doc.line_start(n));
        }
    }

    #[allow(dead_code)]
    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    #[allow(dead_code)]
    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    #[cfg(test)]
    pub fn back_len(&self) -> usize {
        self.back.len()
    }

    #[cfg(test)]
    pub fn forward_len(&self) -> usize {
        self.forward.len()
    }
}

pub struct Workspace {
    pub info: ProjectInfo,
    /// The exact project root (same as `info.root`): every shell call and session key gets it as
    /// a path, never a lossy string. UI shows it with `display()`/`display_escaped()`.
    pub root: std::path::PathBuf,
    /// The open-file set: tabs, editors, viewers and session restore.
    pub tabs: tabs::Tabs,
    /// Write lifecycle: buffers, in-flight saves, deferred closes and reloads.
    pub saves: saves::Saves,
    /// The project is read and analysed again at this time: saves come in bursts while typing.
    timers: timers::Timers,
    /// Derived project analysis: headings, outline, word count, lookups and caches.
    pub analysis: analysis::Analysis,
    pub collapsed: std::collections::HashSet<FileKey>,
    /// The file tree's rows as last drawn, until the tree, its order or the open folders change.
    pub tree_rows: Option<tree::Rows>,
    pub tree_cursor: Option<FileKey>,
    pub sel: files::TreeSel,
    pub tree_drag: Option<files::TreeDrag>,
    /// The tree folder files dragged in from the computer are over (`None` is the root;
    /// the outer `None` means no drop).
    pub os_drop: Option<FolderKey>,
    pub files: files::FileActions,
    pub outline_folded: HashSet<String>,
    pub open_error: Option<String>,
    pub selection_words: usize,
    pub focus_mode: bool,
    pub menu: Option<Menu>,
    pub notices: Vec<Notice>,
    /// History of recent notices for the status-bar notification center (newest first).
    pub notice_log: Vec<NoticeEntry>,
    pub unread_notices: usize,
    /// Deferred trust update from Project Settings (applied only after `set_config` succeeds).
    pub(crate) pending_trust: Option<bool>,
    /// Deferred "Save as template…" action (opened only once all dirty files are saved).
    pub(crate) pending_save_template: bool,
    /// Conflicted files that were deleted on disk (offer Save vs Close instead of Reload).
    pub deleted_conflicts: HashSet<FileKey>,
    /// Conflicts temporarily dismissed via Escape/X; resurfaced on Save/Close/Retry.
    pub conflict_deferred: HashSet<FileKey>,
    /// The line the cursor is on, for the status bar and the outline.
    pub cursor: (String, usize),
    /// The 1-based char column on the cursor's line, for the status bar.
    pub cursor_col: usize,
    session_pdf: serde_json::Value,
    pub pane: crate::pdf::pane::Pane,
    /// The side-by-side PDF comparison and what it compares with (`v4.9.0`).
    pub compare: pdf_compare::CompareState,
    pub build: build::BuildState,
    pub pdf_current: bool,
    /// TeX was found, so builds can run; and whether it's an old TeX Live.
    pub tex_ready: bool,
    /// The TeX check has answered (it runs while the last project opens at start).
    pub tex_known: bool,
    pub tex_outdated: bool,
    /// Whether the Tectonic engine binary is available on this machine.
    pub tectonic_installed: bool,
    /// A `\usepackage` to add once the main file is saved.
    adding_package: Option<String>,
    /// The indentation setting, for edits made from outside the editor (toolbar, dialogs).
    pub indent: Indent,
    /// Packages already offered this session, so the offer comes once.
    offered: HashSet<String>,
    /// A lemmata.toml write is under way, and pending writes waiting behind it.
    config_writing: bool,
    config_queued: VecDeque<ConfigWrite>,
    /// A settings change made on screen whose write waits for the saves before it.
    config_waiting: bool,
    /// Modal dialogs and pickers drawn over the editor.
    pub overlays: overlays::Overlays,
    /// Left-sidebar tool state: active panel, its data and the References selection.
    pub panels: sidebar::Panels,
    /// Set once the project's linked Zotero collection has auto-synced on open (`OV-1`).
    pub(super) zotero_auto_synced: bool,
    /// Set once an async project-settings save finishes, so the unified Settings window closes.
    pub project_settings_saved: bool,
    /// True while an app-level modal (Settings, Snippets, SaveTemplate, Report, Quit) is open.
    pub app_modal_open: bool,
    /// Presentation mode and its follow-up export.
    pub presenting: presentation::Presenting,
    /// The user trusts the project: it may run programs (see `Settings::trusted_projects`).
    pub trusted: bool,
    /// `Backend::project` for this project: results tagged otherwise are dropped.
    pub project: u64,
    /// Spelling and grammar state shared by the editors.
    pub spelling: spelling::Spelling,
    /// texlab: completion, hover, definitions and references.
    pub lsp: crate::lsp::Lsp,
    /// Bounded editor back/forward navigation history, palette MRU lists and project switching.
    pub nav: nav::Nav,
    /// Messages to texlab go through one task, so they arrive in the order they were made.
    lsp_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    /// Optional AI assistant state (dormant unless enabled in settings and allowed for this project).
    pub ai: ai::AiState,
    /// Share for review: the create dialog, the active share's popover and their jobs.
    pub share: share::ShareUi,
}

/// Live preamble macro sync debounce after a `.tex`/`.sty` edit (`WR-1`).
const PREAMBLE_SYNC_DEBOUNCE: Duration = Duration::from_millis(400);

impl Workspace {
    /// Everything the workspace still has in flight, named for a test's settle timeout.
    ///
    /// The snapshot tests step the harness until this is empty (and no frame asks for an
    /// immediate repaint), so a screen is never compared while a background job's result is
    /// still on its way in. Only asynchronous work belongs here: animations and one-shot
    /// next-frame state are part of the deterministic frame the snapshot shows.
    #[cfg(test)]
    pub(crate) fn pending_work(&self) -> Vec<&'static str> {
        let mut pending = Vec::new();
        pending.extend(self.saves.pending_work());
        pending.extend(self.build.pending_work());
        pending.extend(self.pane.pending_work());
        pending.extend(self.ai.pending_work());
        if let Some(presentation) = &self.presenting.presentation {
            pending.extend(presentation.pending_work());
        }
        if self.presenting.pending_present_notes {
            pending.push("the presenter notes loading");
        }
        if self.config_writing || self.config_waiting || !self.config_queued.is_empty() {
            pending.push("a project settings write");
        }
        pending
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // Clear project-scoped image thumbnails on project close/switch (`WR-6`).
        crate::writing::images::invalidate_all();
    }
}

/// Rough word count of a selection: words outside comments and commands (App.svelte countWords).
pub fn count_words(text: &str) -> usize {
    let stripped: String = text
        .lines()
        .map(|l| match crate::editor::commands::comment_start(l) {
            Some(i) => l.chars().take(i).collect::<String>(),
            None => l.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    // Commands go, then the special characters.
    let mut out = String::with_capacity(stripped.len());
    let chars: Vec<char> = stripped.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && chars.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic()) {
            i += 1;
            while chars.get(i).is_some_and(|c| c.is_ascii_alphabetic()) {
                i += 1;
            }
            if chars.get(i) == Some(&'*') {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        out.push(if "{}$&_^~\\[]".contains(chars[i]) {
            ' '
        } else {
            chars[i]
        });
        i += 1;
    }
    out.split_whitespace()
        .filter(|w| w.chars().any(|c| c.is_alphanumeric()))
        .count()
}

/// The editor's look from the settings: Plex Mono at the font size, the line height, indentation.
pub fn editor_style(ctx: &egui::Context, s: &Settings, focus: bool) -> view::Style {
    let size = s.font_size as f32;
    view::Style {
        font: FontId::new(size, crate::theme::editor_family(ctx, &s.font_family)),
        line_height: size * s.line_height as f32,
        indent: Indent::from_setting(&s.indent),
        wrap: s.word_wrap,
        auto_close: s.auto_close,
        auto_item: s.auto_item,
        folding: s.folding,
        env_sync: s.env_sync,
        autocomplete: s.autocomplete,
        math_preview: s.math_preview,
        focus,
        line_numbers: s.line_numbers,
    }
}

/// State of the unified `Export for arXiv…` preflight modal (`OV-6`).
pub struct ArxivPreflight {
    pub report: Option<Result<lemmata_project::export::PreflightReport, String>>,
    pub flatten: bool,
    pub include_readme: bool,
    include_readme_touched: bool,
    pub files_open: bool,
    seq: u64,
}

/// Returns `true` if `tex` contains an uncommented, non-verbatim `\includeonly{...}` command (`OV-8`).
pub(crate) fn has_live_includeonly(tex: &str) -> bool {
    let mut scanner = lemmata_project::CodeScanner::default();
    let needle = "\\includeonly";
    for raw in tex.lines() {
        let masked = scanner.mask_line(raw);
        let code = masked.as_ref();
        let bytes = code.as_bytes();
        let mut at = 0;
        while let Some(rel) = code[at..].find(needle) {
            let pos = at + rel;
            let preceding = bytes[..pos]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            let after = pos + needle.len();
            let next_alpha = code[after..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic());
            if preceding % 2 == 0 && !next_alpha && code[after..].trim_start().starts_with('{') {
                return true;
            }
            at = after;
        }
    }
    false
}

/// Skips zero or more optional `[...]` arguments at the start of `s` (balancing nested `[]`/`{}`).
fn skip_optional_brackets(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        let Some(rest) = trimmed.strip_prefix('[') else {
            return trimmed;
        };
        let mut b_depth = 1usize;
        let mut c_depth = 0usize;
        let mut found = None;
        let mut chars = rest.char_indices();
        while let Some((i, ch)) = chars.next() {
            match ch {
                '\\' => {
                    chars.next();
                }
                '{' => c_depth += 1,
                '}' => c_depth = c_depth.saturating_sub(1),
                '[' if c_depth == 0 => b_depth += 1,
                ']' if c_depth == 0 => {
                    b_depth -= 1;
                    if b_depth == 0 {
                        found = Some(&rest[i + 1..]);
                        break;
                    }
                }
                _ => {}
            }
        }
        match found {
            Some(next) => s = next,
            None => return "",
        }
    }
}

fn norm_rel_path(path: &str) -> Option<String> {
    let replaced = path.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn strip_image_ext(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((stem, ext))
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "svg"
                    | "pdf"
                    | "eps"
                    | "tif"
                    | "tiff"
                    | "bmp"
            ) =>
        {
            stem
        }
        _ => path,
    }
}

/// Scans `text` (belonging to `file`) for `\includegraphics` / `\includesvg` references matching
/// `image_path` (normalized slashes, with or without extension, honoring `\graphicspath`, `OV-7`).
pub(crate) fn scan_image_uses_in_text(
    image_path: &str,
    file: &str,
    text: &str,
    graphicspaths: &[String],
    project_files: &[String],
) -> Vec<viewer::ImageUse> {
    const GRAPHIC_EXTS: &[&str] = &[
        "", ".png", ".jpg", ".jpeg", ".svg", ".pdf", ".gif", ".webp", ".eps", ".tif", ".tiff",
        ".bmp",
    ];
    let Some(target_norm) = norm_rel_path(image_path) else {
        return Vec::new();
    };
    let target_stem = strip_image_ext(&target_norm);
    let file_parent = file
        .replace('\\', "/")
        .rsplit_once('/')
        .map(|(d, _)| d.to_owned())
        .unwrap_or_default();

    let mut uses = Vec::new();
    let mut scanner = lemmata_project::CodeScanner::default();
    for (idx, raw) in text.lines().enumerate() {
        let masked = scanner.mask_line(raw);
        let code = masked.as_ref();
        let bytes = code.as_bytes();
        let mut matched_line = false;
        let mut at = 0;
        while let Some(rel) = code[at..].find('\\') {
            let pos = at + rel;
            let preceding = bytes[..pos]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            if preceding % 2 == 1 {
                at = pos + 1;
                continue;
            }
            let rest = &code[pos + 1..];
            let name_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
            let name = &rest[..name_len];
            at = pos + 1 + name_len;
            if !matches!(name, "includegraphics" | "includesvg") {
                continue;
            }
            let after = rest[name_len..].trim_start_matches('*');
            let after_opt = skip_optional_brackets(after);
            let Some((arg, _)) = extract_braced_group(after_opt, 0) else {
                continue;
            };
            let arg = arg.trim();
            if arg.is_empty() {
                continue;
            }
            let direct_match = norm_rel_path(arg)
                .is_some_and(|arg_norm| arg_norm == target_norm || arg_norm == target_stem)
                || (!file_parent.is_empty()
                    && norm_rel_path(&format!("{file_parent}/{arg}"))
                        .is_some_and(|joined| joined == target_norm || joined == target_stem))
                || graphicspaths.iter().any(|gp| {
                    norm_rel_path(&format!("{gp}/{arg}"))
                        .is_some_and(|joined| joined == target_norm || joined == target_stem)
                });
            let resolved_match = crate::editor::hover::resolve_file(
                arg,
                Some(file),
                graphicspaths,
                project_files,
                GRAPHIC_EXTS,
            )
            .and_then(|resolved| norm_rel_path(&resolved))
            .is_some_and(|resolved| resolved == target_norm);
            if direct_match || resolved_match {
                matched_line = true;
                break;
            }
        }
        if matched_line {
            uses.push(viewer::ImageUse {
                file: file.to_owned(),
                line: idx + 1,
            });
        }
    }
    uses
}

fn contains_macro_def_keyword(s: &str) -> bool {
    s.contains("\\newcommand")
        || s.contains("\\renewcommand")
        || s.contains("\\providecommand")
        || s.contains("\\DeclareMathOperator")
        || s.contains("\\DeclarePairedDelimiter")
        || s.contains("\\graphicspath")
}

/// Extracts a balanced `{...}` group starting at `start`, returning its inner slice and the
/// byte index immediately after the closing `}`.
fn extract_braced_group(s: &str, start: usize) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 1;
                if i < bytes.len() {
                    i += s[i..].chars().next().map_or(1, char::len_utf8);
                }
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&s[start + 1..i], i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn normalize_graphics_dir(main_dir: &str, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.as_bytes().get(1) == Some(&b':')
    {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    if !main_dir.is_empty() {
        for seg in main_dir.split(['/', '\\']) {
            if !seg.is_empty() && seg != "." {
                parts.push(seg);
            }
        }
    }
    for seg in trimmed.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| format!("{}/", parts.join("/")))
}

/// Extracts normalized project-relative directories from `\graphicspath{{dir1/}{dir2/}}`
/// declarations in preamble text, resolved relative to `main_file`'s parent directory (`ED-13`).
pub(crate) fn parse_graphicspaths(text: &str, main_file: &str) -> Vec<String> {
    let mut stripped = String::with_capacity(text.len());
    for line in text.lines() {
        stripped.push_str(lemmata_project::strip_comment(line));
        stripped.push('\n');
    }

    let main_dir = main_file
        .replace('\\', "/")
        .rsplit_once('/')
        .map(|(dir, _)| dir.to_owned())
        .unwrap_or_default();

    let mut out = Vec::new();
    let bytes = stripped.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        i += 1;
        if i >= bytes.len() {
            break;
        }
        if !bytes[i].is_ascii_alphabetic() {
            i += stripped[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if &stripped[start..i] != "graphicspath" {
            continue;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some((outer, next_i)) = extract_braced_group(&stripped, i) else {
            continue;
        };
        i = next_i;

        let mut p = 0;
        let obytes = outer.as_bytes();
        while p < obytes.len() {
            while p < obytes.len() && obytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p >= obytes.len() {
                break;
            }
            let Some((raw_dir, next_p)) = extract_braced_group(outer, p) else {
                p += outer[p..].chars().next().map_or(1, char::len_utf8);
                continue;
            };
            p = next_p;
            if let Some(norm) = normalize_graphics_dir(&main_dir, raw_dir)
                && !out.contains(&norm)
            {
                out.push(norm);
            }
        }
    }
    out
}

/// Extracts the preamble portion of an open `.tex`/`.sty`/`.cls` buffer without cloning the body
/// of huge documents past `\begin{document}` (`WR-1`).
fn extract_live_preamble(
    doc: &crate::editor::buffer::Doc,
    is_main: bool,
    is_style_or_known: bool,
) -> Option<String> {
    let lines = doc.line_count();
    for i in 0..lines {
        let slice = doc.rope.line(i);
        let maybe_begin_doc = match slice.as_str() {
            Some(s) => s.contains("\\begin") && s.contains("document"),
            None => {
                let s = slice.to_string();
                s.contains("\\begin") && s.contains("document")
            }
        };
        if maybe_begin_doc {
            let end = doc.line_start(i) + doc.line_len(i);
            let head = doc.slice(0, end);
            if let Some(pre) = crate::writing::math::preamble_of(&head) {
                return Some(pre.to_owned());
            }
        }
    }
    if is_main || is_style_or_known {
        return Some(doc.text());
    }
    if doc.len() <= 128 * 1024 {
        let mut has_macro = false;
        for i in 0..lines {
            let slice = doc.rope.line(i);
            let hit = match slice.as_str() {
                Some(s) => contains_macro_def_keyword(s),
                None => contains_macro_def_keyword(&slice.to_string()),
            };
            if hit {
                has_macro = true;
                break;
            }
        }
        if has_macro {
            return Some(doc.text());
        }
    }
    None
}

/// Extracts uncommented `\input{...}`, `\include{...}`, and `\subfile{...}` target names from
/// TeX source (`WF-1`).
fn extract_include_targets(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut scanner = lemmata_project::CodeScanner::default();
    for line in src.lines() {
        let masked = scanner.mask_line(line);
        let code = masked.as_ref();
        for cmd in ["\\input{", "\\include{", "\\subfile{"] {
            let mut rest = code;
            while let Some(idx) = rest.find(cmd) {
                rest = &rest[idx + cmd.len()..];
                if let Some(end) = rest.find('}') {
                    let target = rest[..end].trim();
                    if !target.is_empty() {
                        let child = if target.ends_with(".tex") {
                            target.to_owned()
                        } else {
                            format!("{target}.tex")
                        };
                        out.push(child);
                    }
                    rest = &rest[end + 1..];
                } else {
                    break;
                }
            }
        }
    }
    out
}

/// Walks `main_rel` and every file reachable from it via `\input`/`\include`/`\subfile`,
/// depth-capped and cycle-safe, reading disk files through `lemmata_env::fs::read_project_text`
/// so untrusted projects cannot traverse outside `root` or follow external symlinks (or trigger
/// Windows UNC lookups). `open_editor` overlays unsaved buffers; `visit` sees each file once as
/// its project-relative key and source.
fn walk_tex_tree(
    root: &std::path::Path,
    trusted: bool,
    main_rel: &str,
    mut open_editor: impl FnMut(&str) -> Option<String>,
    mut visit: impl FnMut(&str, &str),
) {
    fn walk(
        root: &std::path::Path,
        trusted: bool,
        rel: &str,
        depth: usize,
        seen: &mut HashSet<String>,
        open_editor: &mut impl FnMut(&str) -> Option<String>,
        visit: &mut impl FnMut(&str, &str),
    ) {
        let rel = rel.trim();
        if rel.is_empty() || depth > 12 || (!trusted && rel.contains('\\')) {
            return;
        }
        let norm: std::path::PathBuf = std::path::Path::new(rel)
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect();
        let key = norm
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if !trusted && lemmata_env::fs::inside_rel(&key).is_none() {
            return;
        }
        if !seen.insert(key.clone()) {
            return;
        }
        let Some(src) = open_editor(&key).or_else(|| {
            lemmata_env::fs::read_project_text(root, trusted, &norm, lemmata_env::fs::TEXT_LIMIT)
                .ok()
        }) else {
            return;
        };
        visit(&key, &src);
        let parent = key.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        for child in extract_include_targets(&src) {
            walk(root, trusted, &child, depth + 1, seen, open_editor, visit);
            if !parent.is_empty() && !child.starts_with('/') {
                let rel_child = format!("{parent}/{child}");
                walk(
                    root,
                    trusted,
                    &rel_child,
                    depth + 1,
                    seen,
                    open_editor,
                    visit,
                );
            }
        }
    }
    let mut seen = HashSet::new();
    walk(
        root,
        trusted,
        main_rel,
        0,
        &mut seen,
        &mut open_editor,
        &mut visit,
    );
}

/// Collects the set of project-relative `.tex` files reachable from `main_rel` via
/// `\input`/`\include`/`\subfile` without traversing outside untrusted projects (`WF-1`).
fn collect_include_graph_with(
    root: &std::path::Path,
    trusted: bool,
    main_rel: &str,
    open_editor: impl FnMut(&str) -> Option<String>,
) -> HashSet<String> {
    let mut graph = HashSet::new();
    walk_tex_tree(root, trusted, main_rel, open_editor, |key, _| {
        graph.insert(key.to_owned());
    });
    graph
}

/// Expands `\input{...}` / `\include{...}` recursively (cycle-safe) into one source text.
fn gather_tex_sources_with(
    root: &std::path::Path,
    trusted: bool,
    main_rel: &str,
    open_editor: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    let mut out = String::new();
    walk_tex_tree(root, trusted, main_rel, open_editor, |_, src| {
        for line in src.lines() {
            out.push_str(line);
            out.push('\n');
        }
    });
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests;

/// Why minted can't highlight code in this project, if it can't.
fn minted_problem(config: &lemmata_project::Config, trusted: bool) -> Option<&'static str> {
    if config.engine == lemmata_project::Engine::Tectonic {
        Some(
            "minted can't highlight code with Tectonic, which never allows shell escape. Use the Code button for listings instead, or another compiler.",
        )
    } else if !trusted {
        Some(
            "minted needs shell escape to highlight code, and this project isn't trusted, so the build will fail. Trust the project and turn on shell escape in Project settings.",
        )
    } else if !config.shell_escape {
        Some(
            "minted needs shell escape to highlight code, and it's off for this project, so the build will fail. Turn it on in Project settings.",
        )
    } else {
        None
    }
}

#[cfg(test)]
mod minted_tests {
    use super::*;

    #[test]
    fn minted_is_warned_about_unless_shell_escape_can_run() {
        let mut c = lemmata_project::Config::default();
        assert!(minted_problem(&c, true).unwrap().contains("off"));
        assert!(minted_problem(&c, false).unwrap().contains("trusted"));
        c.shell_escape = true;
        assert!(minted_problem(&c, true).is_none());
        c.engine = lemmata_project::Engine::Tectonic;
        assert!(minted_problem(&c, true).unwrap().contains("Tectonic"));
    }
}
