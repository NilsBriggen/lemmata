//! The editor screen for one open project: what App.svelte did once a project was open. The tabs
//! and their editors, saving with conflict checks, outside changes, the session, and the layout
//! of toolbar, sidebar, code column and PDF pane.

pub mod ai;
mod bib;
pub mod buffers;
mod build;
mod checks;
mod chrome;
pub mod files;
mod history;
mod insert;
mod language;
pub mod palette;
pub mod panels;
pub mod project_settings;
mod rename;
mod search;
pub mod session;
mod sheets;
mod symbols;
pub mod tree;
pub mod viewer;

use crate::backend::{Backend, Msg};
use crate::editor::commands::Indent;
use crate::editor::view::{self, Editor};
use crate::icons;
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
    Tree(Option<String>, Rect),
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
    pub file: String,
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
        if self.navigating || loc.file.is_empty() {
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
    pub root: String,
    pub tabs: Vec<String>,
    pub active: Option<String>,
    pub pinned: Vec<String>,
    /// Recently closed tabs, newest first.
    pub closed: Vec<String>,
    pub editors: HashMap<String, Editor>,
    /// Images and PDFs open in tabs.
    pub viewers: HashMap<String, viewer::Viewer>,
    /// Pending `latexdiff` banners to attach when `Msg::Viewed` loads/reloads a diff PDF (`OV-3`).
    pending_diff_banners: HashMap<String, viewer::DiffBanner>,
    /// Most recently focused `.tex` editor tab, targeted by `"Insert in editor"` from `Viewer::Image` (`OV-7`).
    last_tex_editor: Option<String>,
    pub buffers: Buffers,
    /// Writes under way, so a file is never written twice at once.
    in_flight: HashSet<String>,
    /// Tabs that close once their save succeeds.
    closing_after_save: HashSet<String>,
    /// The project is read and analysed again at this time: saves come in bursts while typing.
    analysis_due: Option<Instant>,
    /// Debounced 400 ms live preamble macro sync deadline for unsaved `.tex`/`.sty` edits (`WR-1`).
    macro_sync_due: Option<(String, Instant)>,
    /// Last project-analysis `macro_text` (included preamble files + main preamble, `WR-1`).
    analysis_macro_text: String,
    /// On-disk preamble of `info.main` so live main edits replace it cleanly while preserving
    /// `\input`'d preamble files (`WR-1`).
    disk_main_preamble: Option<String>,
    /// Last on-disk contents of non-main `.tex`/`.sty`/`.cls` preamble buffers (`WR-1`).
    disk_preamble_files: HashMap<String, String>,
    /// Non-main buffers that have contributed live macro definitions (so deleting their last
    /// definition still re-syncs cleanly, `WR-1`).
    live_preamble_paths: HashSet<String>,
    /// Last combined macro source sent to `writing::render::set_macro_defs` (`WR-1`).
    last_synced_macro_text: String,
    pub headings: Vec<Heading>,
    /// Precomputed O(N) outline subtree totals and fold keys (`BUG-162`).
    pub outline_meta: chrome::OutlineMeta,
    pub total_words: u32,
    /// Cached `\include` chapters from `info.main` so Project Settings and the Chapters menu avoid
    /// UI-thread disk I/O when `main.tex` is closed (`BUG-163`, `OV-8`).
    cached_main_chapters: Option<Vec<String>>,
    /// Cached detection of an uncommented `\includeonly{...}` in `info.main` when closed (`OV-8`).
    cached_main_has_includeonly: bool,
    /// Per-version cache of `(main_path, doc_version, included_chapters, has_live_includeonly)`
    /// for an open `main.tex` buffer (`OV-8`).
    live_main_scan: std::cell::RefCell<Option<LiveMainScan>>,
    pub collapsed: HashSet<String>,
    /// The file tree's rows as last drawn, until the tree, its order or the open folders change.
    pub tree_rows: Option<tree::Rows>,
    pub tree_cursor: Option<String>,
    pub sel: files::TreeSel,
    pub tree_drag: Option<files::TreeDrag>,
    /// The tree folder files dragged in from the computer are over ("" is the root).
    pub os_drop: Option<String>,
    pub files: files::FileActions,
    pub outline_folded: HashSet<String>,
    pub open_error: Option<String>,
    pub save_error: Option<(String, String)>,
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
    pub deleted_conflicts: HashSet<String>,
    /// Conflicts temporarily dismissed via Escape/X; resurfaced on Save/Close/Retry.
    pub conflict_deferred: HashSet<String>,
    /// The line the cursor is on, for the status bar and the outline.
    pub cursor: (String, usize),
    /// The 1-based char column on the cursor's line, for the status bar.
    pub cursor_col: usize,
    /// Lines and optional 0-based char columns the session or LSP wants the cursor on, applied when the file opens.
    pending_line: HashMap<String, usize>,
    pending_col: HashMap<String, usize>,
    /// Folds the session remembers for files not open yet (first lines, 1-based).
    pending_folds: HashMap<String, Vec<usize>>,
    session_pdf: serde_json::Value,
    /// Files to open when the session is restored, in order, and which is active.
    restoring: Option<(Vec<String>, Option<String>)>,
    pub pane: crate::pdf::pane::Pane,
    pub build: build::BuildState,
    analysis_seq: u64,
    pub pdf_current: bool,
    /// TeX was found, so builds can run; and whether it's an old TeX Live.
    pub tex_ready: bool,
    /// The TeX check has answered (it runs while the last project opens at start).
    pub tex_known: bool,
    pub tex_outdated: bool,
    /// Whether the Tectonic engine binary is available on this machine.
    pub tectonic_installed: bool,
    /// Saves that don't start a build (Recompile, exports and settings changes build themselves).
    no_build: HashSet<String>,
    /// Saves the autosave timer started; their build waits a little longer.
    auto_writes: HashSet<String>,
    /// A `\usepackage` to add once the main file is saved.
    adding_package: Option<String>,
    /// The indentation setting, for edits made from outside the editor (toolbar, dialogs).
    pub indent: Indent,
    /// Labels, citation keys, packages, files and snippets, for completion and hover cards.
    pub lookups: crate::editor::complete::Lookups,
    /// Packages already offered this session, so the offer comes once.
    offered: HashSet<String>,
    /// Files whose disk version the user chose over theirs, until it's read.
    reloading: HashSet<String>,
    /// A lemmata.toml write is under way, and pending writes waiting behind it.
    config_writing: bool,
    config_queued: VecDeque<ConfigWrite>,
    /// A settings change made on screen whose write waits for the saves before it.
    config_waiting: bool,
    /// The symbol palette, while open.
    pub symbols: Option<symbols::SymbolPalette>,
    pub cite: Option<bib::CitePicker>,
    /// Project search, in the sidebar's place.
    pub search: Option<search::ProjectSearch>,
    pub bib_manager: Option<bib::BibManager>,
    pub figure: Option<insert::FigureDialog>,
    pub rename: Option<rename::RenameSymbol>,
    pub project_settings: Option<project_settings::ProjectSettings>,
    /// Unified `Export for arXiv…` submission preflight modal (`OV-6`).
    pub arxiv_preflight: Option<ArxivPreflight>,
    arxiv_preflight_seq: u64,
    /// Set once the project's linked Zotero collection has auto-synced on open (`OV-1`).
    pub(super) zotero_auto_synced: bool,
    /// Set once an async project-settings save finishes, so the unified Settings window closes.
    pub project_settings_saved: bool,
    /// True while an app-level modal (Settings, Snippets, SaveTemplate, Report, Quit) is open.
    pub app_modal_open: bool,
    pub palette: Option<palette::Palette>,
    /// Presenting the PDF full screen.
    pub presentation: Option<crate::pdf::present::Presentation>,
    /// Deferred off-thread load of Beamer `\note{...}` / `% NOTE:` speaker notes (`BUG-163`).
    pending_present_notes: bool,
    /// Prompt shown after ending a presentation when annotations/notes were created.
    pub post_present_export: Option<PostPresentExport>,
    /// Snapshot of PDF bytes & presenter store held while the native save dialog is open.
    pub(crate) pending_annotated_export:
        Option<(std::sync::Arc<Vec<u8>>, crate::pdf::present::PresenterStore)>,
    pub words: Option<sheets::Words>,
    /// The shortcuts sheet, with its search.
    pub shortcut_sheet: Option<String>,
    pub table: Option<insert::TableDialog>,
    /// Run once every write in flight has finished (changes on disk that must not lose edits).
    pub after_writes: Vec<AfterWrites>,
    /// The user trusts the project: it may run programs (see `Settings::trusted_projects`).
    pub trusted: bool,
    /// `Backend::project` for this project: results tagged otherwise are dropped.
    pub project: u64,
    /// Spelling and grammar, shared by the editors.
    pub checks: crate::writing::Checks,
    /// The spell-check language last asked for, with the project's words then.
    spell_asked: Option<(String, Vec<String>)>,
    /// The open file's `% !TeX spellcheck`, and the (path, text version) it came from.
    spell_magic: Option<((String, u64), Option<String>)>,
    /// Languages whose missing dictionary was offered this session.
    dictionaries_offered: HashSet<String>,
    /// The main file's language from babel or polyglossia, for "auto".
    detected: &'static str,
    /// The active tool or navigation panel in the left sidebar.
    pub side_panel: panels::SidePanel,
    side_panel_loaded: bool,
    pub comments: panels::Comments,
    pub todos: panels::Todos,
    pub git: panels::Git,
    pub history: history::History,
    /// Paragraphs waiting for LanguageTool, and how many requests are out.
    grammar_queue: Vec<String>,
    grammar_out: usize,
    /// texlab: completion, hover, definitions and references.
    pub lsp: crate::lsp::Lsp,
    /// Find references' list: file, line (1-based), column, and the line's text.
    pub references: Option<Vec<(String, usize, usize, String)>>,
    /// Generation counter for off-thread LSP reference resolution (`BUG-163`).
    references_seq: u64,
    /// Active row index in the References panel (`WF-1`).
    pub references_selected: usize,
    /// Scroll the selected row of the References panel into view on the next frame.
    references_scroll: bool,
    /// True while arrow/Enter keys drive the References panel (`WF-1`).
    references_focused: bool,
    /// Symbol `(kind, name)` shown in the References panel header (`WF-1`).
    references_symbol: Option<(lemmata_project::symbols::Kind, String)>,
    /// Pending LSP definition/references query `(file, 0-based line, 0-based col, is_refs)` so an
    /// empty LSP answer falls back to offline resolution (`WF-1`).
    pending_goto: Option<(String, usize, usize, bool)>,
    /// Cached `\input`/`\include`/`\subfile` include graph of `info.main` for offline duplicate-label
    /// tie-breaking without UI-thread disk I/O (`WF-1`).
    target_include_graph: HashSet<String>,
    /// Bounded editor back/forward navigation history (`WF-2`).
    pub nav_history: NavHistory,
    /// Recently opened projects mirrored from `App::recents` for `~` project switching (`OV-11`).
    pub(super) recent_projects: Vec<crate::store::Recent>,
    /// Pending project path chosen in the palette to emit `Action::SwitchProject` (`OV-11`).
    pub(super) pending_switch_project: Option<String>,
    /// Most-recently-used project files for palette MRU boost (cap 20, `WF-3`).
    pub(super) recent_files: VecDeque<String>,
    /// Most-recently-used command palette IDs for palette MRU boost (cap 15, `WF-3`).
    pub(super) recent_commands: VecDeque<String>,
    /// Messages to texlab go through one task, so they arrive in the order they were made.
    lsp_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    /// Optional AI assistant state (dormant unless enabled in settings and allowed for this project).
    pub ai: ai::AiState,
}

/// Live preamble macro sync debounce after a `.tex`/`.sty` edit (`WR-1`).
const PREAMBLE_SYNC_DEBOUNCE: Duration = Duration::from_millis(400);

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

impl Workspace {
    /// Older entry point: stats for Tectonic itself. Callers that already cache it (the app)
    /// use `open_with_tectonic` instead.
    #[allow(dead_code)]
    pub fn open(
        analysis: lemmata_shell::ProjectAnalysis,
        dirs: &Dirs,
        backend: &Backend,
        tex_ready: bool,
        project: u64,
        trusted: bool,
    ) -> Self {
        // Older entry point: stats for Tectonic itself. Callers that already cache it (the app)
        // use `open_with_tectonic` instead.
        Self::open_with_tectonic(
            analysis,
            dirs,
            backend,
            tex_ready,
            project,
            trusted,
            lemmata_tex::tectonic::installed_path().is_some(),
        )
    }

    pub fn open_with_tectonic(
        analysis: lemmata_shell::ProjectAnalysis,
        dirs: &Dirs,
        backend: &Backend,
        tex_ready: bool,
        project: u64,
        trusted: bool,
        tectonic_installed: bool,
    ) -> Self {
        // Drop thumbnails belonging to any previously open project (`WR-6`).
        crate::writing::images::invalidate_all();
        let info = analysis.info.clone();
        let root = info.root.to_string_lossy().into_owned();
        let root_for_lsp = root.clone();
        let saved = session::load(dirs, &root);
        let mut ws = Self {
            info,
            root,
            tabs: Vec::new(),
            active: None,
            pinned: Vec::new(),
            closed: Vec::new(),
            editors: HashMap::new(),
            viewers: HashMap::new(),
            pending_diff_banners: HashMap::new(),
            last_tex_editor: None,
            buffers: Buffers::default(),
            in_flight: HashSet::new(),
            closing_after_save: HashSet::new(),
            analysis_due: None,
            macro_sync_due: None,
            analysis_macro_text: String::new(),
            disk_main_preamble: None,
            disk_preamble_files: HashMap::new(),
            live_preamble_paths: HashSet::new(),
            last_synced_macro_text: String::new(),
            headings: Vec::new(),
            outline_meta: chrome::OutlineMeta::default(),
            total_words: 0,
            cached_main_chapters: None,
            cached_main_has_includeonly: false,
            live_main_scan: std::cell::RefCell::new(None),
            collapsed: HashSet::new(),
            tree_rows: None,
            tree_cursor: None,
            sel: Default::default(),
            tree_drag: None,
            os_drop: None,
            files: Default::default(),
            outline_folded: HashSet::new(),
            open_error: None,
            save_error: None,
            selection_words: 0,
            focus_mode: false,
            menu: None,
            notices: Vec::new(),
            notice_log: Vec::new(),
            unread_notices: 0,
            pending_trust: None,
            pending_save_template: false,
            deleted_conflicts: HashSet::new(),
            conflict_deferred: HashSet::new(),
            cursor: (String::new(), 1),
            cursor_col: 1,
            pending_line: HashMap::new(),
            pending_col: HashMap::new(),
            pending_folds: HashMap::new(),
            session_pdf: serde_json::Value::Null,
            restoring: None,
            pane: crate::pdf::pane::Pane::new(backend.ctx()),
            build: build::BuildState::default(),
            analysis_seq: 0,
            pdf_current: true,
            tex_ready,
            // Until the app's next frame says otherwise: ready means the check has answered.
            tex_known: tex_ready,
            tex_outdated: false,
            tectonic_installed,
            no_build: HashSet::new(),
            auto_writes: HashSet::new(),
            adding_package: None,
            indent: Indent::Spaces(2),
            lookups: Default::default(),
            offered: HashSet::new(),
            reloading: HashSet::new(),
            config_writing: false,
            config_queued: VecDeque::new(),
            config_waiting: false,
            symbols: None,
            cite: None,
            search: None,
            bib_manager: None,
            figure: None,
            rename: None,
            project_settings: None,
            arxiv_preflight: None,
            arxiv_preflight_seq: 0,
            zotero_auto_synced: false,
            project_settings_saved: false,
            app_modal_open: false,
            palette: None,
            presentation: None,
            pending_present_notes: false,
            post_present_export: None,
            pending_annotated_export: None,
            words: None,
            shortcut_sheet: None,
            table: None,
            after_writes: Vec::new(),
            trusted,
            project,
            checks: crate::writing::Checks::default(),
            spell_asked: None,
            spell_magic: None,
            dictionaries_offered: HashSet::new(),
            detected: "en",
            side_panel: panels::SidePanel::Files,
            side_panel_loaded: false,
            comments: Default::default(),
            todos: Default::default(),
            git: Default::default(),
            history: Default::default(),
            grammar_queue: Vec::new(),
            grammar_out: 0,
            lsp: crate::lsp::Lsp::new(&root_for_lsp),
            references: None,
            references_seq: 0,
            references_selected: 0,
            references_scroll: false,
            references_focused: false,
            references_symbol: None,
            pending_goto: None,
            target_include_graph: HashSet::new(),
            nav_history: NavHistory::default(),
            recent_projects: Vec::new(),
            pending_switch_project: None,
            recent_files: VecDeque::new(),
            recent_commands: VecDeque::new(),
            lsp_tx: None,
            ai: ai::AiState::new(dirs, &root_for_lsp),
        };
        // Where you left off, or the main file.
        let (tabs, active) = match saved {
            Some(s) if !s.tabs.is_empty() => {
                ws.collapsed = s.collapsed.unwrap_or_default().into_iter().collect();
                ws.pinned = s.pinned.unwrap_or_default();
                ws.pending_folds = s.folds.clone().unwrap_or_default().into_iter().collect();
                ws.session_pdf = s.pdf;
                if let Some(a) = &s.active {
                    ws.pending_line.insert(a.clone(), s.line);
                }
                // Files deleted since aren't reopened.
                let exists = |p: &String| tree::find(&ws.info.tree, p).is_some();
                let tabs: Vec<String> = s.tabs.into_iter().filter(exists).collect();
                let active = s.active.filter(exists).or_else(|| tabs.last().cloned());
                (tabs, active)
            }
            _ => (vec![ws.info.main.clone()], Some(ws.info.main.clone())),
        };
        for t in &tabs {
            ws.load(backend, t);
        }
        ws.restoring = Some((tabs, active));
        // A session of images and PDFs only has no text file to wait for.
        ws.finish_restore();
        ws.apply_analysis(backend, analysis, true);
        ws.check_minted(backend);
        ws.spawn(backend, |shell| Msg::Packages(shell.package_names()));
        // Deleted files wait a week in the project's trash, as the delete dialog says.
        ws.spawn(backend, |shell| Msg::Done(shell.purge_trash(7).map(|_| ())));
        // texlab starts in the background (downloaded the first time); completion and hover
        // gain its answers once it's ready.
        ws.lsp.state = crate::lsp::State::Starting;
        backend.spawn_async(move |shell| async move {
            Msg::Project(project, Box::new(Msg::LspStarted(shell.lsp_start().await)))
        });
        // Seed document language and `\include` chapters off-thread if `main` wasn't already
        // opened above (`BUG-163`); `apply_analysis` already detected language from `macro_text`.
        let main_rel = ws.info.main.clone();
        let main_path = ws.info.root.join(&main_rel);
        Self::job(
            backend,
            move |_| {
                lemmata_env::fs::read_text(main_path).ok().map(|text| {
                    let detected = crate::writing::spell::detect_language(&text);
                    let chapters = lemmata_project::included_chapters(&text);
                    let has_includeonly = has_live_includeonly(&text);
                    let preamble = crate::writing::math::preamble_of(&text)
                        .unwrap_or(&text)
                        .to_owned();
                    (detected, chapters, has_includeonly, preamble)
                })
            },
            move |ws, _, info| {
                if ws.info.main != main_rel {
                    return;
                }
                if let Some((detected, chapters, has_includeonly, preamble)) = info {
                    if detected != "en" || ws.detected == "en" {
                        ws.detected = detected;
                    }
                    ws.cached_main_chapters = Some(chapters);
                    ws.cached_main_has_includeonly = has_includeonly;
                    if ws.disk_main_preamble.is_none() {
                        ws.disk_main_preamble = Some(preamble);
                    }
                }
            },
        );
        ws.checks.spell.shell = Some(backend.shell.clone());
        ws.load_comments(backend);
        ws.ensure_history(backend);
        ws.refresh_git_status(backend);
        ws.pane.view.set_position(&ws.session_pdf);
        ws.target_include_graph.insert(ws.info.main.clone());
        ws.refresh_include_graph(backend);
        ws.refresh_synctex_flag(backend);
        // The PDF on disk shows right away; it is only built again when something changed since.
        let seq = ws.build.seq;
        ws.spawn(backend, move |shell| Msg::Pdf {
            seq,
            result: shell.read_pdf(),
        });
        ws
    }

    /// Updates the in-memory recent projects mirror used by `~` palette switching (`OV-11`).
    pub fn set_recent_projects(&mut self, recents: &[crate::store::Recent]) {
        if self.recent_projects.as_slice() != recents {
            self.recent_projects = recents.to_vec();
        }
    }

    /// Records `path` as most recently used in the workspace (cap 20, `WF-3`).
    pub(super) fn record_recent_file(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        self.recent_files.retain(|p| p != path);
        self.recent_files.push_front(path.to_owned());
        while self.recent_files.len() > 20 {
            self.recent_files.pop_back();
        }
    }

    /// Records command `id` as most recently run in the palette (cap 15, `WF-3`).
    pub(super) fn record_recent_command(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        self.recent_commands.retain(|c| c != id);
        self.recent_commands.push_front(id.to_owned());
        while self.recent_commands.len() > 15 {
            self.recent_commands.pop_back();
        }
    }

    /// Opens Project Search and prefills it with the active single-line selection (`WF-4`).
    pub(super) fn open_search_with_selection(&mut self, _backend: &Backend) {
        let selected = self
            .active
            .as_deref()
            .and_then(|p| self.editors.get(p))
            .map(|ed| ed.selected_text())
            .filter(|s| !s.is_empty() && !s.contains('\n') && !s.contains('\r'));
        self.open_search(None);
        if let (Some(q), Some(search)) = (selected, &mut self.search) {
            search.prefill_query(q);
        }
    }

    fn read(&self, backend: &Backend, path: String) {
        self.spawn(backend, move |shell| {
            Msg::FileRead(path.clone(), shell.read_text(path))
        });
    }

    /// Reads a file for its tab: text for the editor, or an image or PDF for a viewer.
    fn load(&mut self, backend: &Backend, path: &str) {
        if !tree::is_viewer_file(path) {
            self.read(backend, path.into());
            return;
        }
        self.viewers.insert(path.into(), viewer::Viewer::Loading);
        self.read_viewer(backend, path);
    }

    /// Reads an image or PDF tab's file; the old picture stays until the new one is in.
    fn read_viewer(&mut self, backend: &Backend, path: &str) {
        let p = path.to_owned();
        self.spawn(backend, move |shell| {
            let r = shell.read_binary(p.clone()).and_then(|bytes| {
                if p.to_lowercase().ends_with(".pdf") {
                    Ok(crate::backend::Viewed::Pdf(bytes))
                } else {
                    let size_bytes = bytes.len();
                    viewer::decode_sized(&p, &bytes)
                        .map(|(image, size)| crate::backend::Viewed::Image(image, size, size_bytes))
                }
            });
            Msg::Viewed(p, r)
        });
    }

    /// Opens or focuses a generated `latexdiff` PDF tab, remembers its `DiffBanner`, and reloads
    /// its bytes so an already-open diff tab refreshes in place while preserving its banner (`OV-3`).
    pub(super) fn open_diff_viewer(
        &mut self,
        backend: &Backend,
        pdf_rel: &str,
        banner: viewer::DiffBanner,
    ) {
        self.pending_diff_banners
            .insert(pdf_rel.to_owned(), banner.clone());
        if let Some(v) = self.viewers.get_mut(pdf_rel) {
            v.set_diff_banner(Some(banner));
        } else {
            self.viewers
                .insert(pdf_rel.to_owned(), viewer::Viewer::Loading);
        }
        if !self.tabs.iter().any(|t| t == pdf_rel) {
            self.tabs.push(pdf_rel.to_owned());
        }
        self.active = Some(pdf_rel.to_owned());
        self.read_viewer(backend, pdf_rel);
    }

    /// Runs `work` off the UI thread, then `then` with its result on the open project.
    pub fn job<T: Send + 'static>(
        backend: &Backend,
        work: impl FnOnce(&lemmata_shell::Shell) -> T + Send + 'static,
        then: impl FnOnce(&mut Workspace, &Backend, T) + Send + 'static,
    ) {
        let project = backend.project();
        backend.spawn_project(project, move |shell| {
            let r = work(shell);
            Msg::Apply(project, Box::new(move |ws, b| then(ws, b, r)))
        });
    }

    /// The same for the shell's async calls.
    pub fn job_async<T: Send + 'static, Fut: std::future::Future<Output = T> + Send + 'static>(
        backend: &Backend,
        work: impl FnOnce(std::sync::Arc<lemmata_shell::Shell>) -> Fut + Send + 'static,
        then: impl FnOnce(&mut Workspace, &Backend, T) + Send + 'static,
    ) {
        let project = backend.project();
        backend.spawn_async_project(project, move |shell| async move {
            let r = work(shell).await;
            Msg::Apply(
                project,
                Box::new(move |ws: &mut Workspace, b: &Backend| then(ws, b, r))
                    as crate::backend::Job,
            )
        });
    }

    fn spawn(
        &self,
        backend: &Backend,
        job: impl FnOnce(&lemmata_shell::Shell) -> Msg + Send + 'static,
    ) {
        backend.spawn_project(self.project, job);
    }

    fn spawn_async<F, Fut>(&self, backend: &Backend, job: F)
    where
        F: FnOnce(std::sync::Arc<lemmata_shell::Shell>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Msg> + Send + 'static,
    {
        backend.spawn_async_project(self.project, job);
    }

    /// Something just inserted needs `pkg`: offer to load it, once, if the document doesn't.
    pub fn needs_package(&mut self, backend: &Backend, pkg: String) {
        let loads = |set: &HashSet<String>| {
            set.contains(&pkg) || (pkg == "graphicx" && set.contains("beamer"))
        };
        if loads(&self.lookups.loaded_packages) {
            return;
        }
        if let Some(ed) = self.editors.get(&self.info.main)
            && loads(&crate::editor::complete::buffer_loaded_packages(
                &ed.doc, None,
            ))
        {
            return;
        }
        if self.offered.insert(pkg.clone()) {
            self.spawn(backend, move |shell| {
                let has = shell.has_package(pkg.clone()).unwrap_or(true);
                Msg::HasPackage(pkg, has)
            });
        }
    }

    /// Reads project-derived state again; the package list only once.
    pub fn refresh_lookups(&mut self, backend: &Backend, packages: bool) {
        self.refresh_analysis(backend);
        if packages {
            self.spawn(backend, |shell| Msg::Packages(shell.package_names()));
        }
    }

    /// Trusts the project, or takes the trust back: remembered, then texlab starts again (with or
    /// without the stand-in latexmk) and the document is built again.
    pub fn set_trusted(&mut self, backend: &Backend, settings: &mut Settings, trusted: bool) {
        settings.set_trust(&self.root, Some(trusted));
        self.trusted = trusted;
        self.lookups.trusted = trusted;
        self.lookups.generation += 1;
        // Before any job below starts, so none runs with the old answer.
        backend.shell.set_trusted(trusted);
        let project = self.project;
        self.lsp.state = crate::lsp::State::Starting;
        backend.spawn_async(move |shell| async move {
            Msg::Project(project, Box::new(Msg::LspStarted(shell.lsp_start().await)))
        });
        if trusted {
            self.refresh_git_status(backend);
        } else {
            self.git.clear_repo();
        }
        // A store the project brought (or its own repository) may be used now, or no longer.
        self.ensure_history(backend);
        self.build_soon(false, true);
    }

    /// Warns once, before a build fails, when the document loads minted but it can't run here.
    fn check_minted(&mut self, backend: &Backend) {
        const KEY: &str = "minted needs shell escape";
        let Some(problem) = minted_problem(&self.info.config, self.trusted) else {
            return;
        };
        if self.offered.contains(KEY) {
            return;
        }
        Self::job(
            backend,
            |shell| shell.has_package("minted".into()).unwrap_or(false),
            move |ws, _, minted| {
                if minted && ws.offered.insert(KEY.into()) {
                    let n = Notice::new(problem, Tone::Info);
                    ws.push_notice(if problem.contains("Tectonic") {
                        n
                    } else {
                        n.action(NoticeAction::ProjectSettings)
                    });
                }
            },
        );
    }

    /// The project's state read again (after a settings write or a change on disk).
    fn on_info(&mut self, backend: &Backend, r: Result<lemmata_shell::ProjectInfo, String>) {
        match r {
            Ok(mut info) => {
                // Read while a settings write is under way: the choices made since stay.
                if self.config_writing || !self.config_queued.is_empty() || self.config_waiting {
                    info.config = self.info.config.clone();
                }
                let main_changed = self.info.main != info.main;
                self.info = info;
                self.tree_rows = None;
                if main_changed {
                    self.live_main_scan.borrow_mut().take();
                    self.cached_main_chapters = None;
                    self.cached_main_has_includeonly = false;
                    if !self.editors.contains_key(&self.info.main) {
                        self.refresh_main_chapters_async(backend);
                    }
                    self.target_include_graph.clear();
                    self.target_include_graph.insert(self.info.main.clone());
                    self.refresh_include_graph(backend);
                    self.refresh_synctex_flag(backend);
                }
                self.refresh_lookups(backend, false);
                if self.arxiv_preflight.is_some() {
                    self.refresh_arxiv_preflight(backend);
                }
                if std::mem::take(&mut self.build.after_config) {
                    self.build_soon(false, false);
                }
            }
            Err(e) => self.notice(e, Tone::Error),
        }
    }

    pub fn refresh_analysis(&mut self, backend: &Backend) {
        self.analysis_seq += 1;
        let seq = self.analysis_seq;
        self.spawn(backend, move |shell| {
            Msg::Analysis(seq, shell.analyze_project())
        });
    }

    fn apply_analysis(
        &mut self,
        backend: &Backend,
        analysis: lemmata_shell::ProjectAnalysis,
        build: bool,
    ) {
        // The settings stay: an analysis started before a Compile menu change would put the old
        // ones back. Settings come from the opening analysis, settings writes and on_info, except
        // `% !TeX program` engine updates when `lemmata.toml` does not pin `engine` (`BD-5`).
        let config = std::mem::take(&mut self.info.config);
        let magic_engine = analysis.info.config.engine;
        let root = analysis.info.root.clone();
        self.info = analysis.info;
        self.info.config = config;
        if self.info.config.engine != magic_engine {
            Self::job(
                backend,
                move |_| !lemmata_project::config_sets_key(&root, "engine"),
                move |ws, _, may_apply| {
                    if may_apply {
                        ws.apply_magic_engine(magic_engine);
                    }
                },
            );
        }
        self.headings = analysis.outline.headings;
        self.outline_meta = chrome::OutlineMeta::from_headings(&self.headings);
        self.total_words = analysis.outline.total_words;
        self.lookups.labels = analysis.labels;
        self.lookups.cites = analysis.cites;
        // Preserve live entry line numbers for any dirty open `.bib` buffers (`WF-1`).
        let dirty_bibs: Vec<(String, String)> = self
            .editors
            .iter()
            .filter(|(p, _)| p.to_ascii_lowercase().ends_with(".bib") && self.buffers.is_dirty(p))
            .map(|(p, ed)| (p.clone(), ed.doc.text()))
            .collect();
        for (p, text) in dirty_bibs {
            self.lookups.sync_dirty_bib(&p, &text);
        }
        for h in &self.headings {
            self.target_include_graph.insert(h.file.clone());
        }
        self.target_include_graph.insert(self.info.main.clone());
        self.refresh_include_graph(backend);
        self.lookups.loaded_packages = analysis.loaded_packages.into_iter().collect();
        self.analysis_macro_text = analysis.macro_text;
        let has_dirty_preamble = self.buffers.is_dirty(&self.info.main)
            || self
                .live_preamble_paths
                .iter()
                .chain(self.disk_preamble_files.keys())
                .any(|p| self.buffers.is_dirty(p));
        if has_dirty_preamble {
            let main = self.info.main.clone();
            self.sync_live_macros(&main);
        } else {
            self.last_synced_macro_text = self.analysis_macro_text.clone();
            crate::writing::render::set_macro_defs(crate::writing::math::collect_macro_defs(
                &self.analysis_macro_text,
            ));
        }
        self.lookups.graphicspaths =
            parse_graphicspaths(&self.last_synced_macro_text, &self.info.main);
        if !self.analysis_macro_text.is_empty() {
            let detected = crate::writing::spell::detect_language(&self.analysis_macro_text);
            if detected != "en" || self.detected == "en" {
                self.detected = detected;
            }
        }
        self.pdf_current = analysis.pdf_current;
        fn files(list: &[lemmata_project::Entry], out: &mut Vec<String>) {
            for e in list {
                if e.is_dir {
                    files(&e.children, out);
                } else {
                    out.push(e.path.clone());
                }
            }
        }
        let mut f = Vec::new();
        files(&self.info.tree, &mut f);
        self.lookups.files = f;
        self.lookups.root = self.info.root.clone();
        self.lookups.trusted = self.trusted;
        self.lookups.generation += 1;
        if build && !self.pdf_current {
            self.build_soon(false, false);
        }
    }

    /// Schedules a 400 ms debounced live preamble macro sync after a `.tex`/`.sty`/`.cls` edit
    /// (`WR-1`) so custom `\newcommand`/`\providecommand`/`\DeclarePairedDelimiter` edits take
    /// effect in inline math preview without waiting for a save or full project analysis.
    pub(crate) fn schedule_macro_sync(&mut self, path: &str, now: Instant) {
        if tree::is_tex(path) {
            self.macro_sync_due = Some((path.to_owned(), now + PREAMBLE_SYNC_DEBOUNCE));
        }
    }

    /// Fires the debounced live preamble macro sync once its 400 ms deadline expires (`WR-1`).
    /// Returns `true` if a sync ran on this tick.
    pub(crate) fn poll_macro_sync(&mut self, ctx: &egui::Context, now: Instant) -> bool {
        let Some((_, due)) = self.macro_sync_due.as_ref() else {
            return false;
        };
        if now >= *due {
            let (path, _) = self.macro_sync_due.take().unwrap();
            self.sync_live_macros(&path);
            return true;
        }
        ctx.request_repaint_after(due.saturating_duration_since(now));
        false
    }

    fn record_disk_tex_snapshot(&mut self, path: &str, text: &str) {
        if path == self.info.main {
            self.disk_main_preamble = Some(
                crate::writing::math::preamble_of(text)
                    .unwrap_or(text)
                    .to_owned(),
            );
            self.cached_main_chapters = Some(lemmata_project::included_chapters(text));
            self.cached_main_has_includeonly = has_live_includeonly(text);
        } else if tree::is_tex(path) && text.len() <= 256 * 1024 {
            let snap = crate::writing::math::preamble_of(text).unwrap_or(text);
            if path.ends_with(".sty")
                || path.ends_with(".cls")
                || (!snap.is_empty() && self.analysis_macro_text.contains(snap))
                || contains_macro_def_keyword(snap)
            {
                self.disk_preamble_files
                    .insert(path.to_owned(), snap.to_owned());
            }
        }
    }

    fn included_macro_prefix(&self) -> String {
        if let Some(disk_main) = &self.disk_main_preamble
            && let Some(prefix) = self.analysis_macro_text.strip_suffix(disk_main.as_str())
        {
            return prefix.to_owned();
        }
        if let Some(idx) = self.analysis_macro_text.rfind("\\documentclass") {
            return self.analysis_macro_text[..idx].to_owned();
        }
        String::new()
    }

    fn sync_live_macros(&mut self, edited_path: &str) {
        let mut combined = self.included_macro_prefix();
        let mut non_main: Vec<String> = self
            .editors
            .keys()
            .filter(|p| {
                p.as_str() != self.info.main
                    && tree::is_tex(p)
                    && (p.as_str() == edited_path
                        || self.live_preamble_paths.contains(p.as_str())
                        || self.disk_preamble_files.contains_key(p.as_str()))
            })
            .cloned()
            .collect();
        non_main.sort();
        for path in non_main {
            let Some(ed) = self.editors.get(&path) else {
                continue;
            };
            let is_style_or_known = path.ends_with(".sty")
                || path.ends_with(".cls")
                || self.live_preamble_paths.contains(&path)
                || self.disk_preamble_files.contains_key(&path);
            let Some(live_part) = extract_live_preamble(&ed.doc, false, is_style_or_known) else {
                continue;
            };
            self.live_preamble_paths.insert(path.clone());
            if let Some(old_disk) = self.disk_preamble_files.get(&path)
                && !old_disk.is_empty()
                && let Some(pos) = combined.find(old_disk.as_str())
            {
                combined.replace_range(pos..pos + old_disk.len(), &live_part);
            } else {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&live_part);
                combined.push('\n');
            }
        }
        if let Some(main_ed) = self.editors.get(&self.info.main) {
            if let Some(live_main) = extract_live_preamble(&main_ed.doc, true, true) {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&live_main);
            }
        } else if let Some(disk_main) = &self.disk_main_preamble {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(disk_main);
        } else if combined.is_empty() {
            combined = self.analysis_macro_text.clone();
        }
        if combined == self.last_synced_macro_text {
            return;
        }
        self.last_synced_macro_text = combined;
        let defs = crate::writing::math::collect_macro_defs(&self.last_synced_macro_text);
        crate::writing::render::set_macro_defs(defs);
        let gpaths = parse_graphicspaths(&self.last_synced_macro_text, &self.info.main);
        if gpaths != self.lookups.graphicspaths {
            self.lookups.graphicspaths = gpaths;
            self.lookups.generation += 1;
        }
    }

    /// Aligns `&` and `\\` columns inside the `tabular`-family environment around the cursor as
    /// a single undoable edit (`WR-5`). Returns `true` when the active document was updated.
    pub fn align_table_columns(&mut self, settings: &Settings) -> bool {
        let Some(active) = self.active.clone() else {
            return false;
        };
        let Some(ed) = self.editors.get_mut(&active) else {
            return false;
        };
        let cursor_line = ed.doc.line_of(ed.doc.selection.main().head);
        let text = ed.doc.text();
        let Some((from, to, replacement)) =
            crate::writing::table::align_table_columns(&text, cursor_line)
        else {
            ed.refocus = true;
            return false;
        };
        let cs = crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change {
            from,
            to,
            insert: replacement,
        }]);
        let sel = crate::editor::buffer::Selection::normalized(
            ed.doc
                .selection
                .ranges
                .iter()
                .map(|r| crate::editor::buffer::Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
                .collect(),
            ed.doc.selection.main,
        );
        ed.doc.break_group();
        ed.doc
            .apply(cs, sel, crate::editor::buffer::EditKind::Other);
        ed.doc.break_group();
        crate::editor::view::after_command(ed);
        ed.mark_reported();
        ed.refocus = true;
        self.buffers
            .edit(&active, Instant::now(), Self::autosave_ms(settings));
        true
    }

    /// Checks off-thread whether a conflicted file was deleted on disk (`BUG-163`).
    fn check_deleted_conflict(&self, backend: &Backend, path: String) {
        let full = self.info.root.join(&path);
        Self::job(
            backend,
            move |_| full.exists(),
            move |ws, _, exists| {
                if !exists && ws.buffers.conflicts.iter().any(|c| c == &path) {
                    ws.deleted_conflicts.insert(path);
                }
            },
        );
    }

    /// Applies an off-thread disk text reload result (from `Msg::DiskText` or `Workspace::reload`).
    pub(super) fn on_disk_text(
        &mut self,
        backend: &Backend,
        path: String,
        result: Result<String, String>,
    ) {
        match result {
            Ok(disk) => {
                self.reloading.remove(&path);
                let current = self.editors.get(&path).map(|e| e.doc.text());
                if self
                    .buffers
                    .outside_change(&path, &disk, current.as_deref())
                    == OutsideChange::Reload
                    && let Some(ed) = self.editors.get_mut(&path)
                {
                    // One undo step, so an outside change can be undone like any edit.
                    ed.doc.replace_all(&disk);
                    ed.doc.break_group();
                    ed.mark_reported();
                    self.buffers.loaded(&path, &disk);
                    self.buffers.dirty.remove(&path);
                    self.record_disk_tex_snapshot(&path, &disk);
                    if path == self.info.main {
                        self.detected = crate::writing::spell::detect_language(&disk);
                        // Reads main.tex: on a worker, whose `EngineChanged` event applies it.
                        backend.spawn(|shell| {
                            shell.sync_magic_engine();
                            Msg::Done(Ok(()))
                        });
                    }
                    if tree::is_tex(&path) {
                        self.sync_live_macros(&path);
                    }
                    self.sync_dirty_bib_lookups(&path);
                    self.sync_nav_history_edits();
                }
            }
            Err(e) => {
                // "Load the version on disk" that can't be read: the editor still has the user's
                // text, so it is theirs again to keep or (if deleted) discard.
                if self.reloading.remove(&path) {
                    self.buffers.dirty.insert(path.clone());
                    self.buffers.conflict(&path);
                    self.conflict_deferred.remove(&path);
                    self.check_deleted_conflict(backend, path.clone());
                }
                self.notice(
                    format!("{path} changed outside Lemmata but could not be read: {e}"),
                    Tone::Error,
                );
            }
        }
    }

    pub fn push_notice(&mut self, notice: Notice) {
        let should_log = self
            .notice_log
            .first()
            .is_none_or(|prev| prev.text != notice.text);
        if should_log {
            self.notice_log.insert(
                0,
                NoticeEntry {
                    text: notice.text.clone(),
                    tone: notice.tone,
                    time_ms: crate::when::now_ms(),
                },
            );
            self.notice_log.truncate(50);
            if !matches!(self.menu, Some(Menu::Notices(_))) {
                self.unread_notices = (self.unread_notices + 1).min(99);
            }
        }
        // BUG-165: replace an existing notice with identical text instead of dropping the newer
        // one so updated `NoticeAction` payloads, `also`, `tone`, and fresh `at` timestamps survive.
        if let Some(pos) = self.notices.iter().position(|n| n.text == notice.text) {
            self.notices.remove(pos);
        }
        self.notices.push(notice);
        if self.notices.len() > 8 {
            self.notices.remove(0);
        }
    }

    pub fn notice(&mut self, text: impl Into<String>, tone: Tone) {
        self.push_notice(Notice::new(text, tone));
    }

    /// Switches to a configured build target (`main` file and optional compiler override).
    pub fn select_target(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        target: lemmata_project::Target,
    ) {
        let main = target.main.clone();
        let engine = target.engine;
        self.set_config(backend, settings, move |c| {
            c.main = Some(main);
            if let Some(e) = engine {
                c.engine = e;
            }
        });
        if tree::is_text_file(&target.main) {
            self.open_file(backend, &target.main);
        }
    }

    /// Shows a file: its tab if it's open, otherwise it's read first.
    pub fn open_file(&mut self, backend: &Backend, path: &str) {
        self.open_file_inner(backend, path, true);
    }

    fn open_file_inner(&mut self, backend: &Backend, path: &str, record_nav: bool) {
        let switching = self.active.as_deref() != Some(path);
        if path.to_ascii_lowercase().ends_with(".tex") {
            self.last_tex_editor = Some(path.into());
        }
        if self.editors.contains_key(path) || self.viewers.contains_key(path) {
            if record_nav && switching && self.restoring.is_none() {
                self.sync_nav_history_edits();
                self.record_nav_location();
            }
            if !self.tabs.iter().any(|t| t == path) {
                self.tabs.push(path.into());
            }
            self.active = Some(path.into());
            self.record_recent_file(path);
            return;
        }
        if !tree::is_text_file(path) && !tree::is_viewer_file(path) {
            return;
        }
        if record_nav && switching && self.restoring.is_none() {
            self.sync_nav_history_edits();
            self.record_nav_location();
        }
        if !self.tabs.iter().any(|t| t == path) {
            self.tabs.push(path.into());
        }
        self.active = Some(path.into());
        self.record_recent_file(path);
        self.load(backend, path);
    }

    /// The session's tabs, shown in their order once every text file of it is in (or couldn't be read).
    fn finish_restore(&mut self) {
        if let Some((tabs, active)) = &self.restoring
            && tabs
                .iter()
                .all(|t| self.editors.contains_key(t) || !tree::is_text_file(t))
        {
            let mut merged = tabs.clone();
            for t in &self.tabs {
                if !merged.contains(t) {
                    merged.push(t.clone());
                }
            }
            let active = self.active.clone().or_else(|| active.clone());
            self.tabs = merged;
            self.active = active.clone();
            if let Some(a) = active {
                self.record_recent_file(&a);
            }
            self.pin_first();
            self.restoring = None;
        }
    }

    /// A file the OS asked to open with the project: it joins the session's tabs being restored
    /// and is the one shown.
    pub fn open_requested(&mut self, backend: &Backend, path: &str) {
        if let Some((tabs, active)) = &mut self.restoring {
            if !tabs.iter().any(|t| t == path) {
                tabs.push(path.into());
            }
            *active = Some(path.into());
        }
        self.open_file(backend, path);
    }

    /// Current cursor position in the active open editor, for [`NavHistory`] (`WF-2`).
    fn current_nav_loc(&self) -> Option<NavLoc> {
        let file = self.active.as_ref()?;
        let ed = self.editors.get(file)?;
        let offset = ed.doc.selection.main().head;
        let n = ed.doc.line_of(offset);
        let col = offset.saturating_sub(ed.doc.line_start(n));
        Some(NavLoc {
            file: file.clone(),
            line: n + 1,
            col,
            offset,
        })
    }

    fn record_nav_location(&mut self) {
        if let Some(loc) = self.current_nav_loc() {
            self.nav_history.record(loc);
        }
    }

    /// Maps every stored [`NavHistory`] offset/line/col through pending `Doc::journal` edits
    /// for all open buffers (`WF-2`).
    pub fn sync_nav_history_edits(&mut self) {
        for (path, ed) in &mut self.editors {
            if !ed.doc.journal.is_empty() {
                view::flush_journal(ed);
            }
            if !ed.nav_journal.is_empty() {
                let journal = std::mem::take(&mut ed.nav_journal);
                self.nav_history.map_edits(path, &journal, &ed.doc);
            }
        }
    }

    /// Navigates backward in editor [`NavHistory`] (`WF-2`).
    pub fn nav_back(&mut self, backend: &Backend) -> bool {
        self.sync_nav_history_edits();
        let current = self.current_nav_loc();
        while let Some(target) = self.nav_history.go_back(current.clone()) {
            if !self.editors.contains_key(&target.file)
                && tree::find(&self.info.tree, &target.file).is_none()
            {
                continue;
            }
            self.nav_history.navigating = true;
            self.goto_col(backend, &target.file, target.line, target.col);
            self.nav_history.navigating = false;
            return true;
        }
        false
    }

    /// Navigates forward in editor [`NavHistory`] (`WF-2`).
    pub fn nav_forward(&mut self, backend: &Backend) -> bool {
        self.sync_nav_history_edits();
        let current = self.current_nav_loc();
        while let Some(target) = self.nav_history.go_forward(current.clone()) {
            if !self.editors.contains_key(&target.file)
                && tree::find(&self.info.tree, &target.file).is_none()
            {
                continue;
            }
            self.nav_history.navigating = true;
            self.goto_col(backend, &target.file, target.line, target.col);
            self.nav_history.navigating = false;
            return true;
        }
        false
    }

    /// Refreshes `.bib` entry lines in `self.lookups` when `path` is an open `.bib` buffer (`WF-1`).
    fn sync_dirty_bib_lookups(&mut self, path: &str) {
        if path.to_ascii_lowercase().ends_with(".bib")
            && let Some(ed) = self.editors.get(path)
        {
            let text = ed.doc.text();
            self.lookups.sync_dirty_bib(path, &text);
        }
    }

    /// Computes the active target's `\input`/`\include`/`\subfile` include graph off-thread (`WF-1`).
    fn refresh_include_graph(&self, backend: &Backend) {
        let root = self.info.root.clone();
        let trusted = self.trusted;
        let main_rel = self.info.main.clone();
        // Only buffers with unsaved edits differ from the disk: the worker reads the rest itself.
        let open_editors: HashMap<String, String> = self
            .editors
            .iter()
            .filter(|(k, _)| tree::is_tex(k) && self.buffers.is_dirty(k))
            .map(|(k, e)| (k.clone(), e.doc.text()))
            .collect();
        let main_for_job = main_rel.clone();
        Self::job(
            backend,
            move |_| {
                collect_include_graph_with(&root, trusted, &main_for_job, |rel| {
                    open_editors.get(rel).cloned()
                })
            },
            move |ws, _, graph| {
                if ws.info.main == main_rel {
                    ws.target_include_graph = graph;
                }
            },
        );
    }

    /// Live active target include graph combining the cached off-thread graph, headings, and any
    /// open editor buffers (zero UI-thread disk I/O, `WF-1`).
    fn active_include_graph(&self) -> HashSet<String> {
        let mut graph = self.target_include_graph.clone();
        graph.insert(self.info.main.clone());
        for h in &self.headings {
            graph.insert(h.file.clone());
        }
        // Overlay live `\input`/`\include`/`\subfile` edges from open editors in memory.
        let mut queue: VecDeque<String> = VecDeque::new();
        queue.push_back(self.info.main.clone());
        let mut visited: HashSet<String> = HashSet::new();
        while let Some(cur) = queue.pop_front() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            graph.insert(cur.clone());
            if let Some(ed) = self.editors.get(&cur) {
                for child in extract_include_targets(&ed.doc.text()) {
                    if let Some(resolved) = crate::editor::hover::resolve_file(
                        &child,
                        Some(cur.as_str()),
                        &[],
                        &self.lookups.files,
                        crate::editor::hover::INPUT_EXTS,
                    ) {
                        if graph.insert(resolved.clone()) {
                            queue.push_back(resolved);
                        }
                    } else if graph.insert(child.clone()) {
                        queue.push_back(child);
                    }
                }
            }
        }
        graph
    }

    fn symbol_at_pos(
        &self,
        path: &str,
        line_0based: usize,
        col_0based: usize,
    ) -> Option<(lemmata_project::symbols::Kind, String)> {
        let ed = self.editors.get(path)?;
        if line_0based >= ed.doc.line_count() {
            return None;
        }
        let line_text = ed.doc.line(line_0based);
        let is_bib = path.to_ascii_lowercase().ends_with(".bib");
        rename::symbol_at(&line_text, col_0based, is_bib).or_else(|| {
            if is_bib {
                return None;
            }
            crate::editor::hover::target_at(&line_text, col_0based).and_then(|t| match t.kind {
                crate::editor::hover::Kind::Ref => {
                    Some((lemmata_project::symbols::Kind::Label, t.name))
                }
                crate::editor::hover::Kind::Cite => {
                    Some((lemmata_project::symbols::Kind::Cite, t.name))
                }
                _ => None,
            })
        })
    }

    /// Offline fallback for Go to Definition (`F12`) when texlab is absent or returns empty (`WF-1`).
    /// Returns `true` if a target was resolved (jumped directly or opened the disambiguation picker).
    pub fn offline_definition(
        &mut self,
        backend: &Backend,
        path: &str,
        line_0based: usize,
        col_0based: usize,
    ) -> bool {
        let Some(line_text) = self
            .editors
            .get(path)
            .filter(|ed| line_0based < ed.doc.line_count())
            .map(|ed| ed.doc.line(line_0based))
        else {
            return false;
        };
        let is_bib = path.to_ascii_lowercase().ends_with(".bib");
        let target = if is_bib {
            None
        } else {
            crate::editor::hover::target_at(&line_text, col_0based).or_else(|| {
                rename::symbol_at(&line_text, col_0based, false).map(|(kind, name)| {
                    crate::editor::hover::Target {
                        kind: match kind {
                            lemmata_project::symbols::Kind::Label => {
                                crate::editor::hover::Kind::Ref
                            }
                            lemmata_project::symbols::Kind::Cite => {
                                crate::editor::hover::Kind::Cite
                            }
                        },
                        name,
                        extra_keys: Vec::new(),
                        from: col_0based,
                        to: col_0based,
                    }
                })
            })
        };
        let Some(target) = target else {
            return false;
        };
        match target.kind {
            crate::editor::hover::Kind::Ref => {
                let matches: Vec<lemmata_project::extras::Label> = self
                    .lookups
                    .labels
                    .iter()
                    .filter(|l| l.label == target.name)
                    .cloned()
                    .collect();
                if matches.is_empty() {
                    return false;
                }
                if matches.len() == 1 {
                    let m = &matches[0];
                    self.goto(backend, &m.file, (m.line as usize).max(1));
                    return true;
                }
                // Duplicate-label tie-breaking: active file > active target include graph > picker.
                let in_active: Vec<lemmata_project::extras::Label> =
                    matches.iter().filter(|l| l.file == path).cloned().collect();
                if in_active.len() == 1 {
                    let m = &in_active[0];
                    self.goto(backend, &m.file, (m.line as usize).max(1));
                    return true;
                }
                let graph = self.active_include_graph();
                let in_graph: Vec<lemmata_project::extras::Label> = matches
                    .iter()
                    .filter(|l| graph.contains(&l.file))
                    .cloned()
                    .collect();
                if in_graph.len() == 1 {
                    let m = &in_graph[0];
                    self.goto(backend, &m.file, (m.line as usize).max(1));
                    return true;
                }
                let pick = if in_active.len() > 1 {
                    in_active
                } else if in_graph.len() > 1 {
                    in_graph
                } else {
                    matches
                };
                let rows = pick
                    .into_iter()
                    .map(|l| {
                        let preview = if !l.context.is_empty() {
                            l.context
                        } else if !l.snippet.is_empty() {
                            l.snippet
                        } else {
                            format!("\\label{{{}}}", l.label)
                        };
                        (l.file, (l.line as usize).max(1), 0, preview)
                    })
                    .collect();
                self.references = Some(rows);
                self.references_selected = 0;
                self.references_focused = true;
                self.references_scroll = true;
                self.references_symbol = Some((lemmata_project::symbols::Kind::Label, target.name));
                true
            }
            crate::editor::hover::Kind::Cite => {
                let exact: Vec<lemmata_bib::Entry> = self
                    .lookups
                    .cites
                    .iter()
                    .filter(|e| e.key == target.name)
                    .cloned()
                    .collect();
                let matches = if !exact.is_empty() {
                    exact
                } else {
                    self.lookups
                        .cites
                        .iter()
                        .filter(|e| e.key.eq_ignore_ascii_case(&target.name))
                        .cloned()
                        .collect()
                };
                if matches.is_empty() {
                    return false;
                }
                if matches.len() == 1 {
                    let e = &matches[0];
                    self.goto(backend, &e.file, (e.line as usize).max(1));
                    return true;
                }
                let rows = matches
                    .into_iter()
                    .map(|e| {
                        let preview = if e.title.is_empty() {
                            format!("@{}{{{},}}", e.kind, e.key)
                        } else {
                            format!("{} — {}", e.key, e.title)
                        };
                        (e.file, (e.line as usize).max(1), 0, preview)
                    })
                    .collect();
                self.references = Some(rows);
                self.references_selected = 0;
                self.references_focused = true;
                self.references_scroll = true;
                self.references_symbol = Some((lemmata_project::symbols::Kind::Cite, target.name));
                true
            }
            crate::editor::hover::Kind::Input => {
                let Some(f) = crate::editor::hover::resolve_file(
                    &target.name,
                    Some(path),
                    &[],
                    &self.lookups.files,
                    crate::editor::hover::INPUT_EXTS,
                ) else {
                    return false;
                };
                self.open_file(backend, &f);
                true
            }
            crate::editor::hover::Kind::Graphic => {
                let Some(f) = crate::editor::hover::resolve_file(
                    &target.name,
                    Some(path),
                    &self.lookups.graphicspaths,
                    &self.lookups.files,
                    crate::editor::hover::GRAPHIC_EXTS,
                ) else {
                    return false;
                };
                self.open_file(backend, &f);
                true
            }
        }
    }

    /// Offline fallback for Find References (`Shift+F12`) via `rename::symbol_at` +
    /// `shell.symbol_uses`, overlaying unsaved open editor buffers (`WF-1`).
    pub fn offline_references(
        &mut self,
        backend: &Backend,
        path: &str,
        line_0based: usize,
        col_0based: usize,
    ) -> bool {
        let Some((kind, name)) = self.symbol_at_pos(path, line_0based, col_0based) else {
            return false;
        };
        self.references_seq = self.references_seq.wrapping_add(1);
        let seq = self.references_seq;
        let dirty_open: HashMap<String, String> = self
            .editors
            .iter()
            .filter(|(p, _)| self.buffers.is_dirty(p))
            .map(|(p, ed)| (p.clone(), ed.doc.text()))
            .collect();
        let name_for_cb = name.clone();
        Self::job(
            backend,
            move |shell| {
                let mut occs = shell.symbol_uses(kind, name.clone())?;
                if !dirty_open.is_empty() {
                    occs.retain(|o| !dirty_open.contains_key(&o.file));
                    for (file, text) in &dirty_open {
                        let is_bib = file.to_ascii_lowercase().ends_with(".bib");
                        let is_tex = file.to_ascii_lowercase().ends_with(".tex");
                        if !is_bib && !is_tex {
                            continue;
                        }
                        for o in lemmata_project::symbols::scan_text(file, text, is_bib) {
                            if o.kind == kind && o.name == name {
                                occs.push(o);
                            }
                        }
                    }
                    occs.sort_by(|a, b| {
                        a.file
                            .cmp(&b.file)
                            .then_with(|| a.line.cmp(&b.line))
                            .then_with(|| a.col.cmp(&b.col))
                    });
                }
                Ok::<_, String>(occs)
            },
            move |ws, _, res| {
                if ws.references_seq != seq {
                    return;
                }
                match res {
                    Ok(occs) if occs.is_empty() => {
                        ws.notice(
                            format!("No references found for \"{name_for_cb}\"."),
                            Tone::Info,
                        );
                    }
                    Ok(occs) => {
                        let rows = occs
                            .into_iter()
                            .map(|o| (o.file, (o.line as usize).max(1), o.col as usize, o.text))
                            .collect();
                        ws.references = Some(rows);
                        ws.references_selected = 0;
                        ws.references_focused = true;
                        ws.references_scroll = true;
                        ws.references_symbol = Some((kind, name_for_cb));
                    }
                    Err(e) => ws.notice(e, Tone::Error),
                }
            },
        );
        true
    }

    /// Goes to a line and 0-based char column of a file, opening it first when needed.
    pub fn goto_col(&mut self, backend: &Backend, file: &str, line: usize, col: usize) {
        self.sync_nav_history_edits();
        if self.restoring.is_none() {
            self.record_nav_location();
        }
        match self.editors.get_mut(file) {
            Some(ed) => ed.goto_line_col(line, col),
            None => {
                self.pending_line.insert(file.into(), line);
                if col > 0 {
                    self.pending_col.insert(file.into(), col);
                } else {
                    self.pending_col.remove(file);
                }
            }
        }
        self.open_file_inner(backend, file, false);
        if let Some(ed) = self.editors.get(file) {
            self.cursor = (file.to_owned(), ed.cursor_line());
            self.cursor_col = ed.cursor_col();
        }
    }

    /// Goes to a line of a file, opening it first when needed.
    pub fn goto(&mut self, backend: &Backend, file: &str, line: usize) {
        self.goto_col(backend, file, line, 0);
    }

    /// Pinned tabs always come first, in the order they were pinned.
    fn pin_first(&mut self) {
        let pinned: Vec<String> = self
            .pinned
            .iter()
            .filter(|p| self.tabs.contains(p))
            .cloned()
            .collect();
        let rest: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| !self.pinned.contains(t))
            .cloned()
            .collect();
        self.tabs = pinned.into_iter().chain(rest).collect();
    }

    pub fn toggle_pin(&mut self, path: &str) {
        if self.pinned.iter().any(|p| p == path) {
            self.pinned.retain(|p| p != path);
        } else {
            self.pinned.push(path.into());
        }
        self.pin_first();
    }

    /// Closes a tab, saving it first; a failed save keeps the tab and its text.
    pub fn close_tab(&mut self, backend: &Backend, path: &str, settings: &Settings) {
        if self.buffers.is_dirty(path) {
            if self.buffers.conflicts.iter().any(|c| c == path) {
                self.conflict_deferred.remove(path);
                self.notice(
                    format!(
                        "{path} changed on disk: choose which version to keep before closing it."
                    ),
                    Tone::Info,
                );
                return;
            }
            // Saved now; the tab closes once the write succeeds.
            self.write(backend, path, settings);
            self.closing_after_save.insert(path.into());
            return;
        }
        self.drop_tab(backend, path);
    }

    fn drop_tab(&mut self, backend: &Backend, path: &str) {
        if self.tabs.iter().any(|t| t == path) {
            self.closed.retain(|c| c != path);
            self.closed.insert(0, path.into());
            self.closed.truncate(10);
        }
        self.pinned.retain(|p| p != path);
        let at = self.tabs.iter().position(|t| t == path).unwrap_or(0);
        self.tabs.retain(|t| t != path);
        self.buffers.forget(path);
        self.editors.remove(path);
        self.viewers.remove(path);
        self.pending_diff_banners.remove(path);
        if self.active.as_deref() == Some(path) {
            self.active = None;
            // The neighbour that took its place, not the last tab.
            if let Some(next) = self
                .tabs
                .get(at.min(self.tabs.len().saturating_sub(1)))
                .cloned()
            {
                self.open_file(backend, &next);
            }
        }
    }

    pub fn reopen_closed(&mut self, backend: &Backend) {
        while !self.closed.is_empty() {
            let path = self.closed.remove(0);
            // A file deleted since can't come back.
            if tree::find(&self.info.tree, &path).is_some() {
                self.open_file(backend, &path);
                return;
            }
        }
        self.notice("No closed tab to reopen.", Tone::Info);
    }

    fn autosave_ms(settings: &Settings) -> u64 {
        settings.autosave_ms.max(0.0) as u64
    }

    /// Starts writing `path` if it has unsaved edits and isn't in conflict.
    pub fn write(&mut self, backend: &Backend, path: &str, settings: &Settings) {
        if self.in_flight.contains(path) {
            // Saved again once the write under way ends.
            self.buffers
                .schedule(path, Instant::now(), Self::autosave_ms(settings).max(50));
            return;
        }
        let Some(ed) = self.editors.get(path) else {
            return;
        };
        let Some(expected) = self.buffers.begin_write(path) else {
            return;
        };
        let text = ed.doc.text();
        self.in_flight.insert(path.into());
        let p = path.to_owned();
        let (root, project) = (self.info.root.clone(), self.project);
        backend.spawn_project_write(project, p.clone(), move |shell| {
            let result = shell.write_text(&root, p.clone(), text.clone(), expected);
            Msg::FileWritten {
                project,
                path: p,
                written: text,
                result,
            }
        });
    }

    pub fn retry_save(&mut self, backend: &Backend, settings: &Settings) {
        let Some((path, _)) = &self.save_error else {
            return;
        };
        if self.in_flight.contains(path) {
            return;
        }
        let path = path.clone();
        if self.buffers.conflicts.iter().any(|c| c == &path) {
            self.conflict_deferred.remove(&path);
            self.save_error = None;
            self.open_error = None;
            self.no_build.remove(&path);
            self.closing_after_save.remove(&path);
            return;
        }
        self.no_build.insert(path.clone());
        self.write(backend, &path, settings);
    }

    /// Ctrl+S: every unsaved file now.
    pub fn save_all(&mut self, backend: &Backend, settings: &Settings) {
        self.conflict_deferred.clear();
        let unsaved = self.buffers.unsaved();
        // Everything was saved already, but the PDF covers one chapter: build them all now.
        if unsaved.is_empty() && self.build.partial.is_some() {
            self.build_soon(false, false);
        }
        for p in unsaved {
            self.write(backend, &p, settings);
        }
    }

    /// A write is under way.
    pub fn writing(&self) -> bool {
        !self.in_flight.is_empty()
    }

    /// The session to remember for this project.
    pub fn session(&self) -> session::Session {
        let line = self
            .active
            .as_ref()
            .and_then(|a| self.editors.get(a))
            .map_or(1, |e| e.cursor_line());
        session::Session {
            tabs: self.tabs.clone(),
            active: self.active.clone(),
            line,
            collapsed: Some(self.collapsed.iter().cloned().collect()),
            pinned: Some(self.pinned.clone()),
            folds: Some(
                self.editors
                    .iter()
                    .map(|(p, e)| (p.clone(), e.folds.lines(&e.doc)))
                    .chain(self.pending_folds.clone())
                    .filter(|(_, l)| !l.is_empty())
                    .collect(),
            ),
            pdf: if self.pane.has_pdf() {
                self.pane.view.position()
            } else {
                self.session_pdf.clone()
            },
        }
    }

    /// A message for the open project; others are handed back.
    pub fn on_msg(&mut self, backend: &Backend, settings: &Settings, msg: Msg) -> Option<Msg> {
        let msg = match msg {
            Msg::Project(generation, _) if generation != self.project => return None,
            Msg::Project(_, inner) => *inner,
            Msg::Event(lemmata_shell::Event::Project(generation, _))
                if generation != self.project =>
            {
                return None;
            }
            Msg::Event(lemmata_shell::Event::Project(_, event)) => Msg::Event(*event),
            other => other,
        };
        match msg {
            // Read twice (two quick opens): the editor from the first read keeps what was typed in it.
            Msg::FileRead(path, Ok(_)) if self.editors.contains_key(&path) => {}
            // Tab was closed or deleted externally (`close_gone`) while `FileRead` was in flight:
            // ignore both late `Ok` (no zombie editor) and late `Err` (no stale `open_error`, `BUG-083`).
            Msg::FileRead(path, _)
                if !self.tabs.iter().any(|t| t == &path)
                    && !self
                        .restoring
                        .as_ref()
                        .is_some_and(|(tabs, _)| tabs.iter().any(|t| t == &path)) => {}
            Msg::FileRead(path, Ok(text)) => {
                let tex = tree::is_tex(&path);
                let mut ed = Editor::new(&text, tex);
                ed.path = path.clone();
                if let Some(lines) = self.pending_folds.remove(&path) {
                    ed.set_folds(&lines);
                }
                if let Some(line) = self.pending_line.remove(&path) {
                    let col = self.pending_col.remove(&path).unwrap_or(0);
                    ed.goto_line_col(line.max(1), col);
                } else {
                    self.pending_col.remove(&path);
                }
                self.buffers.loaded(&path, &text);
                self.record_disk_tex_snapshot(&path, &text);
                if path == self.info.main {
                    self.detected = crate::writing::spell::detect_language(&text);
                }
                self.editors.insert(path.clone(), ed);
                self.finish_restore();
            }
            Msg::Viewed(path, result) => {
                if self.viewers.contains_key(&path) {
                    match result {
                        Ok(crate::backend::Viewed::Pdf(bytes)) => {
                            let pending_banner = self.pending_diff_banners.remove(&path);
                            if let Some(v @ viewer::Viewer::Pdf { .. }) =
                                self.viewers.get_mut(&path)
                            {
                                v.reload_pdf_bytes(bytes);
                                if let Some(b) = pending_banner {
                                    v.set_diff_banner(Some(b));
                                }
                            } else {
                                let mut view = crate::pdf::view::PdfView::new(
                                    backend.ctx(),
                                    egui::Id::unique(("viewer", &path)),
                                );
                                view.load(bytes);
                                self.viewers.insert(
                                    path,
                                    viewer::Viewer::Pdf {
                                        view: Box::new(view),
                                        banner: pending_banner,
                                    },
                                );
                            }
                        }
                        Ok(crate::backend::Viewed::Image(img, size, size_bytes)) => {
                            let actual = matches!(
                                self.viewers.get(&path),
                                Some(viewer::Viewer::Image { actual: true, .. })
                            );
                            let uses = self.image_uses(&path);
                            self.viewers.insert(
                                path.clone(),
                                viewer::Viewer::Image {
                                    size,
                                    size_bytes,
                                    uses,
                                    uses_open: false,
                                    image: Some(img),
                                    tex: None,
                                    actual,
                                },
                            );
                            self.refresh_image_uses_async(backend, &path);
                        }
                        Err(e) => {
                            self.pending_diff_banners.remove(&path);
                            self.viewers.insert(path, viewer::Viewer::Error(e));
                        }
                    }
                }
            }
            Msg::FileRead(path, Err(e)) => {
                self.tabs.retain(|t| t != &path);
                if self.active.as_deref() == Some(path.as_str()) {
                    self.active = self.tabs.last().cloned();
                }
                if let Some((tabs, active)) = &mut self.restoring {
                    tabs.retain(|t| t != &path);
                    if active.as_deref() == Some(path.as_str()) {
                        *active = tabs.last().cloned();
                    }
                }
                self.open_error = Some(e);
                // The others may all be in already.
                self.finish_restore();
            }
            Msg::FileWritten { project, .. } if project != self.project => {}
            Msg::FileWritten {
                path,
                written,
                result,
                ..
            } => {
                self.in_flight.remove(&path);
                let current = self
                    .editors
                    .get(&path)
                    .map(|e| e.doc.text())
                    .unwrap_or_else(|| written.clone());
                match self.buffers.finish_write(
                    &path,
                    &written,
                    &current,
                    result,
                    Instant::now(),
                    Self::autosave_ms(settings),
                ) {
                    WriteResult::Saved => {
                        if self.save_error.as_ref().is_some_and(|(p, _)| p == &path) {
                            self.save_error = None;
                            self.open_error = None;
                        }
                        self.after_save(backend, settings, &path);
                        self.move_comments(backend, &path, &written);
                        self.snapshot_after_save(backend);
                        self.refresh_git_status(backend);
                        if path.ends_with(".tex") || path.ends_with(".bib") {
                            // Reading the whole project after every pause in typing would be
                            // most of the work: once, a moment after the last save.
                            self.analysis_due = Some(Instant::now() + Duration::from_secs(2));
                        }
                        if path.ends_with(".tex") {
                            self.refresh_open_image_viewers_uses(backend);
                        }
                        self.record_disk_tex_snapshot(&path, &written);
                        if path == self.info.main {
                            self.detected = crate::writing::spell::detect_language(&written);
                            // `% !TeX program` is re-read by `write_text` itself, on the worker
                            // that wrote the file; its `EngineChanged` event applies it here.
                        }
                        if self.closing_after_save.contains(&path) {
                            if self.buffers.is_dirty(&path) {
                                // Typed while it saved: once more, then it closes.
                                self.write(backend, &path, settings);
                            } else {
                                self.closing_after_save.remove(&path);
                                self.drop_tab(backend, &path);
                            }
                        }
                    }
                    WriteResult::Conflict => {
                        self.conflict_deferred.remove(&path);
                        self.check_deleted_conflict(backend, path.clone());
                        self.save_error = None;
                        self.open_error = None;
                        self.no_build.remove(&path);
                        self.closing_after_save.remove(&path);
                    }
                    WriteResult::Error(e) => {
                        self.no_build.remove(&path);
                        self.adding_package = None;
                        self.closing_after_save.remove(&path);
                        self.notice(format!("{path} was not saved: {e}"), Tone::Error);
                        self.save_error = Some((path.clone(), e.clone()));
                        self.open_error = Some(e);
                    }
                }
            }
            Msg::DiskText(path, result) => self.on_disk_text(backend, path, result),
            Msg::Analysis(seq, Ok(analysis)) if seq == self.analysis_seq => {
                self.apply_analysis(
                    backend,
                    analysis,
                    settings.auto_compile || self.build.outcome.is_none(),
                );
                self.check_minted(backend);
            }
            Msg::Analysis(_, _) => {}
            // Started for a project that has closed since.
            Msg::Apply(project, _) if project != self.project => {}
            Msg::Apply(_, f) => f(self, backend),
            Msg::Event(lemmata_shell::Event::LspMessage { generation, body }) => {
                if Some(generation) == self.lsp.generation {
                    let (answer, replies) = self.lsp.on_message(&body);
                    self.lsp_send(backend, replies);
                    if let Some(a) = answer {
                        match a {
                            crate::lsp::Answer::Locations { references, places } => {
                                let pending = if self
                                    .pending_goto
                                    .as_ref()
                                    .is_some_and(|p| p.3 == references)
                                {
                                    self.pending_goto.take()
                                } else {
                                    None
                                };
                                if places.is_empty() {
                                    if let Some((path, line, col, is_refs)) = pending {
                                        if is_refs {
                                            if !self.offline_references(backend, &path, line, col) {
                                                self.notice(
                                                    "No references found at cursor.",
                                                    Tone::Info,
                                                );
                                            }
                                        } else if !self
                                            .offline_definition(backend, &path, line, col)
                                        {
                                            self.notice(
                                                "No definition found at cursor.",
                                                Tone::Info,
                                            );
                                        }
                                    }
                                } else {
                                    if references {
                                        self.references_selected = 0;
                                        self.references_focused = true;
                                        self.references_scroll = true;
                                        if let Some((path, line, col, _)) = pending {
                                            self.references_symbol =
                                                self.symbol_at_pos(&path, line, col);
                                        }
                                    }
                                    self.on_lsp(
                                        backend,
                                        crate::lsp::Answer::Locations { references, places },
                                    );
                                }
                            }
                            other => self.on_lsp(backend, other),
                        }
                    }
                }
            }
            msg @ (Msg::LspStarted(_)
            | Msg::LspLost(_)
            | Msg::Event(lemmata_shell::Event::LspExit { .. })) => self.on_lsp_msg(backend, msg),
            msg @ (Msg::SpellLoaded(..)
            | Msg::Dictionary(_)
            | Msg::SpellDownloaded(..)
            | Msg::GrammarFound(..)) => self.on_check_msg(backend, msg),
            Msg::Packages(p) => {
                self.lookups.packages = p;
                self.lookups.generation += 1;
            }
            Msg::HasPackage(pkg, has) => {
                if !has {
                    self.push_notice(
                        Notice::new(format!("This needs the {pkg} package, which your document doesn't load yet."), Tone::Info)
                            .action(NoticeAction::AddPackage(pkg)),
                    );
                }
            }
            Msg::Info(r) => self.on_info(backend, r),
            Msg::Event(lemmata_shell::Event::FilesChanged {
                changed,
                removed,
                git: _, // the status refresh below covers it
                comments,
            }) => {
                if comments {
                    self.load_comments(backend);
                }
                // Edits made outside change git status too, not only commits and checkouts.
                self.refresh_git_status(backend);
                if changed.is_empty() && removed.is_empty() {
                    return None;
                }
                self.spawn(backend, |shell| Msg::Info(shell.project_info_cmd()));
                for path in &removed {
                    if tree::is_viewer_file(path) || tree::kind(path) == tree::Kind::Image {
                        crate::writing::images::invalidate_path(&self.info.root.join(path));
                        crate::writing::images::invalidate_path(std::path::Path::new(path));
                    }
                }
                self.removed_outside(backend, &removed);
                for path in changed {
                    if tree::is_viewer_file(&path) || tree::kind(&path) == tree::Kind::Image {
                        crate::writing::images::invalidate_path(&self.info.root.join(&path));
                        crate::writing::images::invalidate_path(std::path::Path::new(&path));
                    }
                    if self.editors.contains_key(&path) {
                        let p = path.clone();
                        self.spawn(backend, move |shell| {
                            Msg::DiskText(p.clone(), shell.read_text(p))
                        });
                    } else if self.viewers.contains_key(&path) {
                        // A figure regenerated by a script, or a PDF exported again.
                        self.read_viewer(backend, &path);
                    }
                }
                // A build or a `git checkout` writes many files at once: analyze once, a moment
                // after the last event, like after a save.
                self.analysis_due = Some(Instant::now() + Duration::from_secs(2));
            }
            other => return self.on_build_msg(backend, settings, other),
        }
        None
    }

    /// Files or folders deleted by another program: their tabs close quietly, without saving.
    /// A file with unsaved edits stays open as a conflict: keeping them writes it back.
    fn removed_outside(&mut self, backend: &Backend, removed: &[String]) {
        if !self.close_gone(backend, removed, true) {
            return;
        }
        let text = if removed.len() == 1 {
            format!("{} was removed outside Lemmata.", removed[0])
        } else {
            format!(
                "{} files or folders were removed outside Lemmata.",
                removed.len()
            )
        };
        self.notice(text, Tone::Info);
    }

    /// Closes the tabs of files that are gone, without saving; with `keep_dirty`, ones with
    /// unsaved edits become conflicts instead. False when none was open.
    fn close_gone(&mut self, backend: &Backend, removed: &[String], keep_dirty: bool) -> bool {
        let in_removed = |p: &str| {
            removed
                .iter()
                .any(|r| p == r || p.starts_with(&format!("{r}/")))
        };
        let kept: Vec<String> = self
            .editors
            .keys()
            .filter(|p| keep_dirty && in_removed(p) && self.buffers.is_dirty(p))
            .cloned()
            .collect();
        for p in &kept {
            self.buffers.conflict(p);
            self.deleted_conflicts.insert(p.clone());
            self.conflict_deferred.remove(p);
        }
        let gone = |p: &str| in_removed(p) && !kept.iter().any(|k| k == p);
        let mut restoring_removed = false;
        if let Some((tabs, active)) = &mut self.restoring {
            let before = tabs.len();
            tabs.retain(|t| !gone(t));
            if active.as_deref().is_some_and(gone) {
                *active = tabs.last().cloned();
            }
            restoring_removed = tabs.len() != before;
        }
        let closing: Vec<String> = self
            .editors
            .keys()
            .chain(self.viewers.keys())
            .chain(self.tabs.iter())
            .chain(self.pinned.iter())
            .filter(|p| gone(p))
            .cloned()
            .collect();
        if closing.is_empty() {
            if restoring_removed {
                self.finish_restore();
            }
            return !kept.is_empty() || restoring_removed;
        }
        for p in &closing {
            self.buffers.forget(p);
            self.editors.remove(p);
            self.viewers.remove(p);
            self.pending_diff_banners.remove(p);
        }
        self.pinned.retain(|t| !gone(t));
        let was_active = self.active.clone();
        let at = self
            .tabs
            .iter()
            .position(|t| Some(t) == was_active.as_ref())
            .unwrap_or(0);
        let before = self.tabs[..at].iter().filter(|t| gone(t)).count();
        self.tabs.retain(|t| !gone(t));
        if was_active.as_deref().is_some_and(gone) {
            self.active = None;
            let at = at - before;
            if let Some(next) = self
                .tabs
                .get(at.min(self.tabs.len().saturating_sub(1)))
                .cloned()
            {
                self.open_file(backend, &next);
            }
        }
        if restoring_removed {
            self.finish_restore();
        }
        true
    }

    /// Index of the heading the cursor is under.
    pub fn current_heading(&self) -> Option<usize> {
        let (file, line) = &self.cursor;
        self.headings
            .iter()
            .enumerate()
            .rfind(|(_, h)| &h.file == file && h.line as usize <= *line)
            .map(|(i, _)| i)
    }

    /// Autosave deadlines that passed.
    fn run_autosaves(&mut self, ui: &Ui, backend: &Backend, settings: &Settings) {
        let now = Instant::now();
        for p in self.buffers.due(now) {
            self.auto_writes.insert(p.clone());
            self.write(backend, &p, settings);
        }
        if let Some(t) = self.buffers.next_deadline() {
            ui.ctx()
                .request_repaint_after(t.saturating_duration_since(now));
        }
    }

    /// A dialog is open over the workspace.
    pub fn modal_open(&self) -> bool {
        self.symbols.is_some()
            || self.cite.is_some()
            || self.bib_manager.is_some()
            || self.figure.is_some()
            || self.table.is_some()
            || self.rename.is_some()
            || self.files.dialog.is_some()
            || self.project_settings.is_some()
            || self.arxiv_preflight.is_some()
            || self.palette.is_some()
            || self.presentation.is_some()
            || self.post_present_export.is_some()
            || self.words.is_some()
            || self.shortcut_sheet.is_some()
            || self.history.label.is_some()
            || self
                .search
                .as_ref()
                .is_some_and(|s| s.confirm_replace.is_some())
            || self
                .buffers
                .conflicts
                .iter()
                .any(|c| !self.conflict_deferred.contains(c))
    }

    fn shortcuts(
        &mut self,
        ctx: &egui::Context,
        backend: &Backend,
        settings: &mut Settings,
        action: &mut Option<Action>,
    ) {
        let ctx = ctx.clone();
        if crate::shortcuts::consume(&ctx, "save") {
            if settings.auto_compile {
                self.save_all(backend, settings);
            } else {
                self.recompile(backend, settings);
            }
        }
        if crate::shortcuts::consume(&ctx, "close-tab")
            && let Some(a) = self.active.clone()
        {
            self.close_tab(backend, &a, settings);
        }
        if crate::shortcuts::consume(&ctx, "recompile") {
            self.recompile(backend, settings);
        }
        let has_editor = self
            .active
            .as_deref()
            .is_some_and(|a| self.editors.contains_key(a));
        if has_editor && crate::shortcuts::consume(&ctx, "symbols") {
            self.symbols = Some(Default::default());
        }
        if crate::shortcuts::consume(&ctx, "snapshot") {
            self.history.label = Some(String::new());
        }
        if has_editor
            && crate::shortcuts::consume(&ctx, "add-comment")
            && self.add_comment(backend, settings)
        {
            *action = Some(Action::Settings);
        }
        if has_editor && crate::shortcuts::consume(&ctx, "cite") {
            self.open_cite(backend, None);
        }
        if has_editor && crate::shortcuts::consume(&ctx, "rename") {
            self.open_rename(backend);
        }
        for (id, kind) in [
            ("palette", palette::Kind::Commands),
            ("quick-open", palette::Kind::Files),
            ("goto-heading", palette::Kind::Headings),
            ("goto-symbol", palette::Kind::Symbols),
        ] {
            if crate::shortcuts::consume(&ctx, id) {
                self.open_palette(kind, settings);
            }
        }
        if crate::shortcuts::consume(&ctx, "shortcuts") {
            self.shortcut_sheet = Some(String::new());
        }
        if crate::shortcuts::consume(&ctx, "search") {
            self.open_search_with_selection(backend);
        }
        for (id, delta) in [("next-search-result", 1isize), ("prev-search-result", -1)] {
            if crate::shortcuts::consume(&ctx, id)
                && let Some((file, line, col, _)) =
                    self.search.as_mut().and_then(|s| s.step_result(delta))
            {
                self.goto_col(backend, &file, line, col);
            }
        }
        let (mouse_back, mouse_fwd) = ctx.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Extra1),
                i.pointer.button_pressed(egui::PointerButton::Extra2),
            )
        });
        let nav_back = crate::shortcuts::consume(&ctx, "nav-back") || mouse_back;
        let nav_fwd = crate::shortcuts::consume(&ctx, "nav-forward") || mouse_fwd;
        if nav_back {
            if self.pane.is_hovered_or_focused() {
                self.pane.view.nav_back();
            } else {
                self.nav_back(backend);
            }
        } else if nav_fwd {
            if self.pane.is_hovered_or_focused() {
                self.pane.view.nav_forward();
            } else {
                self.nav_forward(backend);
            }
        }
        if crate::shortcuts::consume(&ctx, "sync") {
            self.sync_forward(backend);
        }
        if crate::shortcuts::consume(&ctx, "reopen-tab") {
            self.reopen_closed(backend);
        }
        if crate::shortcuts::consume(&ctx, "focus") {
            self.focus_mode = !self.focus_mode;
        }
        for (id, step) in [("next-tab", 1isize), ("prev-tab", -1)] {
            if crate::shortcuts::consume(&ctx, id)
                && let Some(a) = &self.active
                && let Some(i) = self.tabs.iter().position(|t| t == a)
            {
                let n = self.tabs.len() as isize;
                let next = self.tabs[((i as isize + step).rem_euclid(n)) as usize].clone();
                self.open_file(backend, &next);
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        settings: &mut Settings,
        backend: &Backend,
    ) -> Option<Action> {
        let mut action = None;
        if let Some(trust) = self.pending_trust.take() {
            self.set_trusted(backend, settings, trust);
            action = Some(Action::Settings);
        }
        if std::mem::take(&mut self.pending_save_template) {
            action = Some(Action::SaveTemplate(self.root.clone()));
        }
        if let Some(path) = self.pending_switch_project.take() {
            action = Some(Action::SwitchProject(path));
        }
        self.sync_nav_history_edits();
        self.indent = Indent::from_setting(&settings.indent);
        self.apply_language(backend, settings);
        self.maybe_auto_sync_zotero(backend, settings);
        if self
            .project_settings
            .as_ref()
            .is_some_and(|ps| ps.chapters_pending)
        {
            self.load_project_settings_chapters(backend);
        }
        if self.pending_present_notes {
            self.load_present_notes(backend);
        }
        if self.lookups.snippets != settings.snippets {
            self.lookups.snippets = settings.snippets.clone();
            self.lookups.generation += 1;
        }
        self.run_autosaves(ui, backend, settings);
        self.poll_macro_sync(ui.ctx(), Instant::now());
        if let Some(due) = self.analysis_due {
            let now = Instant::now();
            if now >= due {
                self.analysis_due = None;
                if self.side_panel == panels::SidePanel::Todos {
                    self.load_todos(backend);
                }
                self.refresh_analysis(backend);
            } else {
                ui.ctx().request_repaint_after(due - now);
            }
        }
        let ctx = ui.ctx().clone();
        self.poll_build(&ctx, backend);
        self.poll_ai();
        self.sync_ai_mcp(backend, settings);
        self.pane.problems.ai_enabled = self.ai_enabled(settings);
        if self.side_panel == panels::SidePanel::Ai && !self.ai_enabled(settings) {
            self.side_panel = panels::SidePanel::Files;
        }

        // Restore persisted sidebar panel on first frame.
        if !self.side_panel_loaded {
            self.side_panel = panels::SidePanel::from_str(&settings.side_panel);
            self.side_panel_loaded = true;
            if settings.sidebar_open {
                match self.side_panel {
                    panels::SidePanel::Todos => self.load_todos(backend),
                    panels::SidePanel::Git => self.load_git(backend),
                    panels::SidePanel::History => self.load_history(backend),
                    _ => {}
                }
            }
        }
        if std::mem::take(&mut self.build.want_problems) {
            self.open_side(panels::SidePanel::Problems, backend, settings);
            action = Some(Action::Settings);
        }
        if std::mem::take(&mut self.comments.want_sidebar) {
            self.open_side(panels::SidePanel::Comments, backend, settings);
            action = Some(Action::Settings);
        }

        // The app's own keys come before the editor's; an open dialog or menu keeps them.
        if !self.modal_open() && !self.app_modal_open && self.menu.is_none() {
            if self.ai_enabled(settings)
                && ctx.input(|i| {
                    i.modifiers.command && !i.modifiers.shift && i.key_pressed(egui::Key::K)
                })
            {
                self.ai_attach_selection_and_open(backend, settings);
                action = Some(Action::Settings);
            }
            self.tree_keys(&ctx, backend, settings);
            self.shortcuts(&ctx, backend, settings, &mut action);
        }
        self.snapshot_timer(backend);
        if !self.writing() && !self.after_writes.is_empty() {
            for then in std::mem::take(&mut self.after_writes) {
                then(self, backend);
            }
        }

        // Search lives in the sidebar: ensure it is open and active when just triggered.
        if self.search.as_ref().is_some_and(|s| s.wants_sidebar()) {
            self.side_panel = panels::SidePanel::Search;
            self.side_panel_loaded = true;
            if !settings.sidebar_open || settings.side_panel != "search" {
                settings.sidebar_open = true;
                settings.side_panel = "search".into();
                action = Some(Action::Settings);
            }
        }

        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0, p.app);
        // Every problem count this frame (rail, status bar, PDF chip, Problems) reads one list.
        self.ensure_panel_diagnostics();

        let rail_w = if self.focus_mode { 0.0 } else { 52.0 };
        if !self.focus_mode {
            let rail_rect = Rect::from_min_size(full.min, vec2(rail_w, full.height()));
            if let Some(a) = chrome::rail(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(rail_rect)),
                p,
                self,
                settings,
                backend,
            ) {
                action = Some(a);
            }
        }

        let toolbar = Rect::from_min_size(
            pos2(full.left() + rail_w, full.top()),
            vec2(full.width() - rail_w, 48.0),
        );
        if let Some(a) = chrome::toolbar(
            &mut ui.new_child(egui::UiBuilder::new().max_rect(toolbar)),
            p,
            self,
            settings,
            backend,
        ) {
            action = Some(a);
        }

        // The panes under the toolbar: quiet stone ground with elevated white Editor & PDF cards.
        let panes = Rect::from_min_max(pos2(full.left() + rail_w, toolbar.bottom()), full.max);
        let show_editor = settings.layout != "pdf" || self.focus_mode;
        let show_pdf = settings.layout != "editor" && !self.focus_mode;
        let show_sidebar = settings.sidebar_open && !self.focus_mode;
        let drawer_mode = full.width() <= 1000.0;
        let wide_side = self.side_panel.is_wide();
        let side_min_w = if wide_side { 240.0 } else { 180.0 };
        let side_max_w = 480.0_f32
            .min((panes.width() - 360.0).max(side_min_w))
            .min((panes.width() * 0.45).max(side_min_w));
        let raw_side_w = if self.side_panel == panels::SidePanel::Ai {
            settings.ai.sidebar_width as f32
        } else if wide_side {
            settings.tool_sidebar_width as f32
        } else {
            settings.sidebar_width as f32
        };
        let side_w = if show_sidebar {
            raw_side_w.clamp(side_min_w, side_max_w)
        } else {
            0.0
        };
        let card_pad = 8.0;
        let cards_left = if show_sidebar && !drawer_mode {
            panes.left() + side_w + card_pad
        } else if self.focus_mode {
            panes.left() + card_pad
        } else {
            panes.left()
        };
        let cards_rect = Rect::from_min_max(
            pos2(cards_left, panes.top()),
            pos2(panes.right() - card_pad, panes.bottom() - card_pad),
        );
        let gap = if show_pdf && show_editor {
            card_pad
        } else {
            0.0
        };
        let pdf_w = if show_pdf && show_editor {
            // The editor keeps at least 320 px.
            (settings.pdf_width as f32)
                .min((cards_rect.width() - gap - 320.0).max(0.0))
                .max(0.0)
        } else if show_pdf {
            cards_rect.width()
        } else {
            0.0
        };
        let side = Rect::from_min_size(panes.min, vec2(side_w, panes.height()));
        let code = Rect::from_min_max(
            cards_rect.min,
            pos2(
                (cards_rect.right() - pdf_w - gap).max(cards_rect.left()),
                cards_rect.bottom(),
            ),
        );
        let pdf = Rect::from_min_max(
            pos2(cards_rect.right() - pdf_w, cards_rect.top()),
            cards_rect.max,
        );

        if show_sidebar
            && !drawer_mode
            && self.show_side_panel(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(side)),
                p,
                backend,
                settings,
            )
        {
            action = Some(Action::Settings);
        }
        if show_editor && code.width() > 2.0 {
            widgets::paint_card_bg(ui, p, code);
            if self.code_column(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(code.shrink(1.0))),
                p,
                settings,
                backend,
            ) {
                action = Some(Action::Settings);
            }
            widgets::finish_card_corners(ui, p, code);
        }
        if show_pdf && pdf.width() > 2.0 {
            widgets::paint_card_bg(ui, p, pdf);
            let inner = pdf.shrink(1.0);
            if self.history.has_viewer() {
                self.show_history_viewer(
                    &mut ui.new_child(egui::UiBuilder::new().max_rect(inner)),
                    p,
                    backend,
                    settings,
                );
            } else if self.pdf_pane(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(inner)),
                p,
                backend,
                settings,
            ) {
                action = Some(Action::Settings);
            }
            widgets::finish_card_corners(ui, p, pdf);
        }
        // Splitters in the quiet 8 px gaps between panes.
        if show_sidebar && !drawer_mode {
            match widgets::splitter(
                ui,
                p,
                egui::Id::unique("split-side"),
                side.right() + card_pad / 2.0,
                cards_rect.y_range(),
                side_w,
                side_min_w,
                side_max_w,
                false,
                "Resize the file panel",
            ) {
                widgets::SplitterChange::Reset => {
                    if self.side_panel == panels::SidePanel::Ai {
                        settings.ai.sidebar_width = Settings::default().ai.sidebar_width;
                    } else if wide_side {
                        settings.tool_sidebar_width = Settings::default().tool_sidebar_width;
                    } else {
                        settings.sidebar_width = Settings::default().sidebar_width;
                    }
                    action = Some(Action::Settings);
                }
                widgets::SplitterChange::Dragged(w) => {
                    if self.side_panel == panels::SidePanel::Ai {
                        settings.ai.sidebar_width = w as f64;
                    } else if wide_side {
                        settings.tool_sidebar_width = w as f64;
                    } else {
                        settings.sidebar_width = w as f64;
                    }
                    action = Some(Action::Settings);
                }
                widgets::SplitterChange::None => {}
            }
        }
        if show_pdf && show_editor {
            match widgets::splitter(
                ui,
                p,
                egui::Id::unique("split-pdf"),
                code.right() + gap / 2.0,
                cards_rect.y_range(),
                pdf_w,
                300.0,
                1400.0_f32
                    .min((cards_rect.width() - gap - 320.0).max(300.0))
                    .max(300.0),
                true,
                "Resize the PDF panel",
            ) {
                widgets::SplitterChange::Reset => {
                    settings.pdf_width = Settings::default().pdf_width;
                    action = Some(Action::Settings);
                }
                widgets::SplitterChange::Dragged(w) => {
                    settings.pdf_width = w as f64;
                    action = Some(Action::Settings);
                }
                widgets::SplitterChange::None => {}
            }
        }
        // Responsive overlay drawer at narrow window widths (<= 1000 px).
        if show_sidebar && drawer_mode {
            let drawer_w = side_w.min((panes.width() - 44.0).max(200.0));
            let drawer = Rect::from_min_size(panes.min, vec2(drawer_w, panes.height()));
            let scrim = Rect::from_min_max(pos2(drawer.right(), panes.top()), panes.max);
            let scrim_resp = ui.interact(
                scrim,
                egui::Id::unique("drawer-scrim"),
                egui::Sense::click(),
            );
            // Swallow pointer events on empty drawer space so clicks never hit the editor/PDF behind.
            let _ = ui.interact(
                drawer,
                egui::Id::unique("drawer-bg"),
                egui::Sense::click_and_drag(),
            );
            ui.painter().rect_filled(
                scrim,
                0,
                egui::Color32::from_rgba_unmultiplied(12, 17, 22, 48),
            );
            ui.painter()
                .add(p.shadow_lg.as_shape(drawer, egui::CornerRadius::ZERO));
            ui.painter().rect_filled(drawer, 0, p.app);
            ui.painter().vline(
                drawer.right() - 0.5,
                drawer.y_range(),
                Stroke::new(1.0, p.border),
            );
            let before_nav = (self.active.clone(), self.pending_line.clone());
            if self.show_side_panel(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(drawer)),
                p,
                backend,
                settings,
            ) {
                action = Some(Action::Settings);
            }
            let navigated = self.active != before_nav.0 || self.pending_line != before_nav.1;
            let esc = !self.modal_open()
                && !self.app_modal_open
                && self.menu.is_none()
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            if scrim_resp.clicked() || esc || navigated {
                settings.sidebar_open = false;
                action = Some(Action::Settings);
            }
        }

        self.dialogs(&ctx, p, backend, settings);
        self.search_dialog(&ctx, p, backend, settings);
        if self.bib_dialogs(&ctx, p, backend, settings) {
            action = Some(Action::Settings);
        }
        self.insert_dialogs(&ctx, p, backend);
        self.rename_dialog(&ctx, p, backend, settings);
        self.file_dialogs(&ctx, p, backend, settings);
        self.show_git_overlays(&ctx, p, backend);
        self.arxiv_preflight_dialog(&ctx, p, backend, settings);
        self.sheets(&ctx, p, settings, &mut action);
        if let Some(show) = &mut self.presentation {
            let keep = show.show(&ctx, p);
            let pres_actions = show.take_actions();
            let mut export_req = None;
            for pa in pres_actions {
                match pa {
                    crate::pdf::present::PresentAction::ExportPdf { include_notes } => {
                        export_req = Some((include_notes, show.bytes(), show.export_store()));
                    }
                }
            }
            if !keep {
                let ended = self.presentation.take().unwrap();
                let rehearsal = ended.rehearsal_summary();
                let has_export = ended.dirty_for_export
                    && (ended.store.annotated_slide_count() > 0
                        || ended.store.has_any_custom_notes());
                let has_rehearsal =
                    rehearsal.total_secs > 0 && !rehearsal.top_over_budget(3).is_empty();
                if has_export || has_rehearsal {
                    let include_notes = ended.store.has_any_custom_notes() || ended.has_any_notes;
                    self.post_present_export = Some(PostPresentExport {
                        bytes: ended.bytes(),
                        store: ended.export_store(),
                        include_notes,
                        rehearsal: (rehearsal.total_secs > 0).then_some(rehearsal),
                    });
                }
            }
            if let Some((include_notes, bytes, store)) = export_req {
                // In single-screen mode, leave fullscreen so the OS Save dialog isn't hidden behind
                // the fullscreen audience viewport.
                if self.presentation.as_ref().is_some_and(|p| !p.presenter) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                self.pending_annotated_export = Some((bytes, store));
                let what = crate::backend::Save::AnnotatedPdf { include_notes };
                let name = if include_notes {
                    format!("{}-annotated-notes.pdf", self.info.name)
                } else {
                    format!("{}-annotated.pdf", self.info.name)
                };
                backend.save(self.project, what, name);
            }
        }
        self.post_present_export_dialog(&ctx, p, backend);
        if let Some(a) = self.palette_ui(&ctx, p, backend, settings) {
            action = Some(a);
        }
        if let Some(path) = self.pending_switch_project.take() {
            action = Some(Action::SwitchProject(path));
        }
        self.snapshot_dialog(&ctx, p, backend);
        if let Some(pal) = &mut self.symbols {
            match pal.show(&ctx, p) {
                symbols::Picked::None => {}
                symbols::Picked::Close => self.symbols = None,
                symbols::Picked::Insert(tex, pkg, keep) => {
                    let template = crate::editor::complete::template_of(&tex);
                    let indent = self.indent;
                    if let Some(active) = self.active.clone()
                        && let Some(ed) = self.editors.get_mut(&active)
                    {
                        let before = ed.doc.version;
                        ed.insert_template(&template, indent);
                        if ed.doc.version != before {
                            ed.mark_reported();
                            self.buffers
                                .edit(&active, Instant::now(), Self::autosave_ms(settings));
                        }
                    }
                    if let Some(pkg) = pkg {
                        self.needs_package(backend, pkg.to_owned());
                    }
                    if !keep {
                        self.symbols = None;
                    }
                }
            }
        }
        chrome::menus(&ctx, p, self, settings, backend, &mut action);
        self.toasts(&ctx, p, backend, settings);
        action
    }

    fn code_column(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        settings: &mut Settings,
        backend: &Backend,
    ) -> bool {
        let mut changed = false;
        let rect = ui.max_rect();
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(theme::R_LG - 1), p.code_bg);
        let mut y = rect.top();
        if !self.focus_mode {
            let strip = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), 40.0));
            chrome::tabs(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(strip)),
                p,
                self,
                settings,
                backend,
            );
            y = strip.bottom();
        }
        let is_viewer = self
            .active
            .as_ref()
            .is_some_and(|a| self.viewers.contains_key(a));
        if !is_viewer {
            let bar = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), 40.0));
            let (sync, comment, cite) = chrome::edit_bar(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(bar)),
                p,
                self,
            );
            if sync {
                self.sync_forward(backend);
            }
            if comment && self.add_comment(backend, settings) {
                changed = true;
            }
            if cite {
                self.open_cite(backend, None);
            }
            y = bar.bottom();
        }
        // In-editor AI hunk review bar + line diff shading when the active file has unreviewed AI edits.
        if let Some(active_path) = self.active.clone() {
            let hunks = self.ai_hunks_for(&active_path);
            if let Some(ed) = self.editors.get_mut(&active_path) {
                ed.ai_diff_lines.clear();
                for h in &hunks {
                    let count = h.new_text.lines().count().max(1);
                    let start0 = h.line.saturating_sub(1);
                    for l in start0..start0 + count {
                        ed.ai_diff_lines.insert(l);
                    }
                }
            }
            if !hunks.is_empty() {
                let first = hunks[0].clone();
                let r = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), 32.0));
                ui.painter().rect_filled(r, 0, p.accent_soft);
                ui.painter()
                    .hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, p.border));
                let mut bar_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(r.shrink2(vec2(10.0, 0.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                bar_ui.label(
                    egui::RichText::new(format!(
                        "AI edit · {} hunk(s) · line {}",
                        hunks.len(),
                        first.line
                    ))
                    .size(12.0)
                    .color(p.accent_text),
                );
                let mut do_jump = false;
                let mut do_keep = false;
                let mut do_reject = false;
                let mut do_keep_all = false;
                let mut do_revert_all = false;
                bar_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if Button::new("Revert all")
                        .kind(Kind::Ghost)
                        .size(widgets::Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        do_revert_all = true;
                    }
                    if Button::new("Keep all")
                        .kind(Kind::Ghost)
                        .size(widgets::Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        do_keep_all = true;
                    }
                    if Button::new("Reject hunk")
                        .kind(Kind::Ghost)
                        .size(widgets::Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        do_reject = true;
                    }
                    if Button::new("Keep hunk")
                        .kind(Kind::Primary)
                        .size(widgets::Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        do_keep = true;
                    }
                    if Button::new("Jump")
                        .kind(Kind::Ghost)
                        .size(widgets::Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        do_jump = true;
                    }
                });
                if do_jump {
                    self.goto(backend, &active_path, first.line);
                } else if do_keep {
                    self.ai_keep_hunk(&active_path, &first.key);
                } else if do_reject {
                    self.ai_reject_hunk(&active_path, &first.key, backend);
                } else if do_keep_all {
                    self.ai_keep_all();
                } else if do_revert_all {
                    self.ai_revert_all(backend);
                }
                y = r.bottom();
            }
        }
        if let Some(e) = self.open_error.clone() {
            // .err-bar
            let r = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), 32.0));
            ui.painter().rect_filled(r, 0, p.error_soft);
            ui.painter()
                .hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, p.border));
            let mut c = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(r.shrink2(vec2(8.0, 0.0)))
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            if let Some((path, _)) = self.save_error.clone() {
                let writing = self.in_flight.contains(&path);
                if Button::new("Retry save")
                    .size(widgets::Size::Sm)
                    .enabled(!writing)
                    .show(&mut c, p)
                    .clicked()
                {
                    self.retry_save(backend, settings);
                }
            }
            if Button::icon(crate::icons::X, "Dismiss")
                .size(widgets::Size::Sm)
                .show_icon(&mut c, p)
                .on_hover_text("Dismiss")
                .clicked()
            {
                self.open_error = None;
                self.save_error = None;
            }
            c.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(&e).color(p.error));
            });
            y = r.bottom();
        }
        let status = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 30.0), rect.max);
        let mut body = Rect::from_min_max(pos2(rect.left(), y), pos2(rect.right(), status.top()));
        // .cm-lsp-reference-panel: Find references' list, under the text (`WF-1`).
        // Taken (not cloned) and put back below: the list holds a line of text per match, and a
        // deep clone of it every frame is pure copy.
        if let Some(refs) = self.references.take() {
            let row = 13.0 * 1.4;
            let header_h = 24.0;
            let mut files = refs.iter().map(|r| &r.0).collect::<Vec<_>>();
            files.dedup();
            let body_h = ((refs.len() + files.len()) as f32 * row + 6.0).min(144.0);
            let h = header_h + body_h;
            let panel = Rect::from_min_max(pos2(body.left(), body.bottom() - h), body.max);
            body.max.y = panel.top();
            ui.painter().rect_filled(panel, 0, p.surface_2);
            ui.painter().hline(
                panel.x_range(),
                panel.top() + 0.5,
                Stroke::new(1.0, p.border),
            );
            let mut go = None;
            let mut close_refs = false;
            let mut trigger_rename = false;
            if !refs.is_empty() {
                self.references_selected = self.references_selected.min(refs.len() - 1);
            } else {
                self.references_selected = 0;
            }

            // Clicking inside the editor body outside the references panel returns arrow keys to
            // the editor while leaving the panel open.
            if ui.input(|i| {
                i.pointer.primary_pressed()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|pt| body.contains(pt) && !panel.contains(pt))
            }) {
                self.references_focused = false;
            }

            // 24 px header with title, Rename (F2) button, and close button.
            let head = Rect::from_min_size(panel.min, vec2(panel.width(), header_h));
            ui.painter().hline(
                head.x_range(),
                head.bottom() - 0.5,
                Stroke::new(1.0, p.border),
            );
            let mut hc = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(head.shrink2(vec2(8.0, 0.0)))
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            hc.spacing_mut().item_spacing.x = 6.0;
            if Button::icon(icons::X, "Close references")
                .size(widgets::Size::Sm)
                .icon_size(13.0)
                .show_icon(&mut hc, p)
                .on_hover_text("Close (Esc)")
                .clicked()
            {
                close_refs = true;
            }
            if Button::new("Rename (F2)")
                .kind(Kind::Ghost)
                .size(widgets::Size::Sm)
                .show(&mut hc, p)
                .clicked()
            {
                trigger_rename = true;
            }
            hc.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let title = match &self.references_symbol {
                    Some((_, name)) if !name.is_empty() => {
                        format!("References ({}) · {name}", refs.len())
                    }
                    _ => format!("References ({})", refs.len()),
                };
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(title)
                            .font(FontId::new(11.5, theme::font::sans_600()))
                            .color(p.muted),
                    )
                    .truncate(),
                );
            });

            if !self.modal_open()
                && !self.app_modal_open
                && self.menu.is_none()
                && self.references_focused
                && !refs.is_empty()
            {
                if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
                    self.references_selected = (self.references_selected + 1) % refs.len();
                    self.references_scroll = true;
                } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp))
                {
                    self.references_selected = if self.references_selected == 0 {
                        refs.len() - 1
                    } else {
                        self.references_selected - 1
                    };
                    self.references_scroll = true;
                } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
                    && let Some((path, line, col, _)) = refs.get(self.references_selected)
                {
                    go = Some((path.clone(), *line, *col));
                }
            }

            let list_rect = Rect::from_min_max(pos2(panel.left(), head.bottom()), panel.max);
            let mut c =
                ui.new_child(egui::UiBuilder::new().max_rect(list_rect.shrink2(vec2(6.0, 3.0))));
            let selected = self.references_selected;
            let want_scroll = std::mem::take(&mut self.references_scroll);
            egui::ScrollArea::vertical()
                .id_salt("references")
                .auto_shrink([false, false])
                .show(&mut c, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut cur: Option<&String> = None;
                    for (i, (path, line, col, text)) in refs.iter().enumerate() {
                        if cur != Some(path) {
                            cur = Some(path);
                            ui.label(
                                egui::RichText::new(path)
                                    .font(FontId::new(13.0, theme::font::mono_500()))
                                    .color(p.ink),
                            );
                        }
                        let (r, resp) = ui.allocate_exact_size(
                            vec2(ui.available_width(), row),
                            egui::Sense::click(),
                        );
                        if i == selected {
                            ui.painter().rect_filled(r, 0, p.accent_soft);
                            if want_scroll {
                                resp.scroll_to_me(Some(egui::Align::Center));
                            }
                        } else if resp.hovered() {
                            ui.painter().rect_filled(r, 0, p.surface_3);
                        }
                        let mut job = egui::text::LayoutJob::default();
                        let f = |c: egui::Color32| egui::TextFormat {
                            font_id: FontId::monospace(13.0),
                            color: c,
                            ..Default::default()
                        };
                        job.append(
                            &format!("{:>5}", format!("{line}: ")),
                            0.0,
                            f(p.ink.gamma_multiply(0.7)),
                        );
                        job.append(text, 0.0, f(p.ink));
                        let g = ui.fonts_mut(|fo| fo.layout_job(job));
                        ui.painter().galley(
                            pos2(r.left(), r.center().y - g.size().y / 2.0),
                            g,
                            p.ink,
                        );
                        if resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.references_selected = i;
                            self.references_focused = true;
                            go = Some((path.clone(), *line, *col));
                        }
                    }
                });
            if close_refs {
                self.references_focused = false;
                self.references_symbol = None;
            } else {
                // Back for the next frame (see the `take` above).
                self.references = Some(refs);
            }
            if let Some((path, line, col)) = go {
                self.goto_col(backend, &path, line, col);
            }
            if trigger_rename {
                if let Some((kind, name)) = self
                    .references_symbol
                    .clone()
                    .filter(|(_, n)| !n.is_empty())
                {
                    self.open_rename_symbol(backend, kind, name);
                } else {
                    self.open_rename(backend);
                }
            }
        }
        let mut editor_consumed_escape = false;
        match self
            .active
            .clone()
            .and_then(|a| self.editors.contains_key(&a).then_some(a))
        {
            Some(path) => {
                if path.to_ascii_lowercase().ends_with(".tex") {
                    self.last_tex_editor = Some(path.clone());
                }
                let style = editor_style(ui.ctx(), settings, self.focus_mode);
                if self.editors[&path].problems_gen != self.build.diag_gen {
                    let list = self.problems_of(&path);
                    let generation = self.build.diag_gen;
                    self.editors
                        .get_mut(&path)
                        .unwrap()
                        .set_problems(generation, &list);
                }
                let key = (self.comments.generation, self.editors[&path].doc.version);
                if self.editors[&path].comments_key != key {
                    let ranges = self.comment_ranges(&path);
                    let ed = self.editors.get_mut(&path).unwrap();
                    ed.comments = ranges;
                    ed.comments_key = key;
                }
                let conflict_operation = self.git_operation();
                let prev_loc = self.current_nav_loc().filter(|l| l.file == path);
                let ed = self.editors.get_mut(&path).unwrap();
                ed.conflict_operation = conflict_operation;
                if self.build.problem_focus.as_deref() == Some(path.as_str()) {
                    ed.refocus = true;
                    self.build.problem_focus = None;
                }
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body));
                let out = view::show(
                    &mut c,
                    p,
                    ed,
                    &style,
                    egui::Id::unique(("editor", &path)),
                    &format!("Text of {}", tree::base_name(&path)),
                    &self.lookups,
                    &mut self.checks,
                );
                editor_consumed_escape = out.consumed_escape;
                let needs = out.needs_package.clone();
                let comment_click = out.comment_click.clone();
                let hover_search = out.hover_search.clone();
                let hover_action = out.hover_action.clone();
                let wrap_environment = out.wrap_environment;
                let pasted_table = out.pasted_table.clone();
                let pasted_image = out.pasted_image.clone();
                let dropped_files = out.dropped_files.clone();
                let (add_word, add_project_word, ignore_rule, grammar_check) = (
                    out.add_word.clone(),
                    out.add_project_word.clone(),
                    out.ignore_rule.clone(),
                    out.grammar_check.clone(),
                );
                let lsp_asks = (
                    out.server_complete,
                    out.server_hover,
                    out.server_goto,
                    out.server_code_actions,
                    out.apply_code_action,
                );
                let cur_line_after = ed.cursor_line();
                let cur_col_after = ed.cursor_col();
                let changed_now = out.changed.then(Instant::now);
                if let Some(now) = changed_now {
                    self.buffers.edit(&path, now, Self::autosave_ms(settings));
                }
                if let Some(line) = out.cursor_line {
                    self.cursor = (path.clone(), line);
                } else if self.cursor.0 != path {
                    self.cursor = (path.clone(), cur_line_after);
                    self.cursor_col = cur_col_after;
                }
                if let Some(col) = out.cursor_col {
                    self.cursor_col = col;
                }
                if let Some(sel) = out.selection {
                    self.selection_words = if sel.is_empty() { 0 } else { count_words(&sel) };
                }
                self.sync_nav_history_edits();
                if changed_now.is_none()
                    && let Some(prev) = prev_loc
                    && cur_line_after.abs_diff(prev.line) > 15
                {
                    self.nav_history.record(prev);
                }
                if let Some(now) = changed_now {
                    self.schedule_macro_sync(&path, now);
                    self.sync_dirty_bib_lookups(&path);
                }
                if let Some(pkg) = needs {
                    self.needs_package(backend, pkg);
                }
                if let Some((files, at)) = dropped_files {
                    self.drop_figures(backend, &path, files, at);
                }
                if let Some(img) = pasted_image {
                    self.paste_image(backend, &path, &img);
                }
                if let Some((from, table, text)) = pasted_table {
                    self.push_notice(
                        Notice::new("Pasted as a table.", Tone::Info)
                            .action(NoticeAction::PasteAsText(path.clone(), from, table, text)),
                    );
                }
                if wrap_environment {
                    self.open_palette(palette::Kind::Environments, settings);
                }
                match hover_search {
                    Some(crate::editor::hover::Search::Online(key)) => {
                        self.open_cite(backend, Some(key))
                    }
                    Some(crate::editor::hover::Search::Project(name)) => {
                        self.open_search(Some(name))
                    }
                    None => {}
                }
                match hover_action {
                    Some(crate::editor::hover::HoverAction::Goto(file, line)) => {
                        self.goto(backend, &file, line);
                    }
                    Some(crate::editor::hover::HoverAction::Open(file)) => {
                        self.open_file(backend, &file);
                    }
                    None => {}
                }
                if let Some(id) = comment_click {
                    self.comments.active = Some(id);
                    self.comments.generation += 1;
                    if self.open_side(panels::SidePanel::Comments, backend, settings) {
                        changed = true;
                    }
                }
                // User-global dictionary additions persist in `<app_data>/personal.dic` (`WR-8`).
                if let Some(w) = add_word {
                    self.add_user_word(backend, w);
                }
                // Project-scoped dictionary additions persist in `lemmata.toml` (`WR-8`).
                if let Some(w) = add_project_word {
                    self.add_project_word(backend, w);
                }
                if let Some(id) = ignore_rule {
                    self.checks.grammar.ignored.insert(id.clone());
                    self.checks.grammar.generation += 1;
                    self.update_config(backend, |c| {
                        c.grammar_ignore.push(id);
                        c.grammar_ignore.sort();
                        c.grammar_ignore.dedup();
                    });
                }
                for t in grammar_check {
                    if self.checks.grammar.asked.insert(t.clone()) {
                        self.grammar_queue.push(t);
                    }
                }
                self.pump_grammar(backend);
                if let Some(action) = lsp_asks.4 {
                    for (rel, edits) in action.edits {
                        if let Some(target_ed) = self.editors.get_mut(&rel) {
                            let mut changes = Vec::new();
                            for e in edits {
                                let lines = target_ed.doc.line_count();
                                let sl = e.start.0.min(lines.saturating_sub(1));
                                let el = e.end.0.min(lines.saturating_sub(1));
                                let sc =
                                    crate::lsp::utf16_to_char(&target_ed.doc.line(sl), e.start.1);
                                let ec =
                                    crate::lsp::utf16_to_char(&target_ed.doc.line(el), e.end.1);
                                let from = target_ed.doc.line_start(sl) + sc;
                                let to = target_ed.doc.line_start(el) + ec;
                                changes.push(crate::editor::buffer::Change {
                                    from,
                                    to,
                                    insert: e.new_text,
                                });
                            }
                            let cs = crate::editor::buffer::ChangeSet::new(changes);
                            if !cs.is_empty() {
                                let sel = target_ed.doc.selection.clone();
                                target_ed.doc.apply(
                                    cs,
                                    sel,
                                    crate::editor::buffer::EditKind::Other,
                                );
                                let now = Instant::now();
                                self.buffers.edit(&rel, now, Self::autosave_ms(settings));
                                self.schedule_macro_sync(&rel, now);
                            }
                        }
                    }
                    self.lookups.code_actions = None;
                }
                self.lsp_sync(backend);
                let ed = &self.editors[&path];
                let doc_ver = ed.doc.version;
                let at = |line: usize, col: usize| crate::lsp::utf16_col(&ed.doc.line(line), col);
                let mut msgs = Vec::new();
                if let Some((head, from)) = lsp_asks.0 {
                    let n = ed.doc.line_of(head);
                    let u = at(n, head - ed.doc.line_start(n));
                    msgs.extend(self.lsp.complete(&path, n, u, head, from));
                }
                if let Some((line, col)) = lsp_asks.1
                    && self
                        .lookups
                        .hover
                        .as_ref()
                        .is_none_or(|h| h.0 != path || h.1 != doc_ver || h.2 != line || h.3 != col)
                {
                    let u = at(line, col);
                    let hover_msgs = self.lsp.hover(&path, doc_ver, line, u, col);
                    if !hover_msgs.is_empty() {
                        self.lookups.hover =
                            Some((path.clone(), doc_ver, line, col, String::new()));
                        msgs.extend(hover_msgs);
                    }
                }
                if let Some((line, c0, c1)) = lsp_asks.3
                    && self
                        .lookups
                        .code_actions
                        .as_ref()
                        .is_none_or(|ca| ca.0 != path || ca.1 != doc_ver || ca.2 != line)
                {
                    let (u0, u1) = (at(line, c0), at(line, c1));
                    if let Some(msg) = self.lsp.code_actions(&path, doc_ver, line, u0, u1) {
                        self.lookups.code_actions = Some((path.clone(), doc_ver, line, Vec::new()));
                        msgs.push(msg);
                    }
                }
                if let Some((line, col, references)) = lsp_asks.2 {
                    let is_bib = path.to_ascii_lowercase().ends_with(".bib");
                    let asked = if is_bib {
                        None
                    } else if references {
                        self.lsp.references(&path, line, at(line, col))
                    } else {
                        self.lsp.definition(&path, line, at(line, col))
                    };
                    if let Some(msg) = asked {
                        self.pending_goto = Some((path.clone(), line, col, references));
                        msgs.push(msg);
                    } else {
                        let handled = if references {
                            self.offline_references(backend, &path, line, col)
                        } else {
                            self.offline_definition(backend, &path, line, col)
                        };
                        if !handled {
                            let why = match self.lsp.state {
                                crate::lsp::State::Starting => "texlab is still starting",
                                crate::lsp::State::Ready => {
                                    "no matching definition or reference was found at the cursor"
                                }
                                _ => "texlab isn't running",
                            };
                            self.notice(
                                format!(
                                    "{why}. Press {} to go to a label or citation by name.",
                                    crate::shortcuts::display(crate::shortcuts::keys_of(
                                        "goto-symbol"
                                    ))
                                ),
                                Tone::Info,
                            );
                        }
                    }
                }
                self.lsp_send(backend, msgs);
                if let Some(direction) = out.next_problem {
                    self.next_build_problem(backend, direction);
                }
            }
            None if self
                .active
                .as_ref()
                .is_some_and(|a| self.viewers.contains_key(a)) =>
            {
                let path = self.active.clone().unwrap();
                let viewer_action = {
                    let v = self.viewers.get_mut(&path).unwrap();
                    viewer::show_actions(
                        &mut ui.new_child(egui::UiBuilder::new().max_rect(body)),
                        p,
                        &path,
                        v,
                    )
                };
                if let Some(act) = viewer_action {
                    self.handle_viewer_action(backend, settings, act);
                }
            }
            None if self.active.is_none() => {
                // .no-file
                let mut c = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(body)
                        .layout(egui::Layout::top_down(egui::Align::Center)),
                );
                c.add_space(body.height() / 2.0 - 22.0);
                c.label(egui::RichText::new("No file is open.").color(p.ink));
                c.label(
                    egui::RichText::new(format!(
                        "Pick one in the file tree, or press {} to find it.",
                        crate::shortcuts::display(crate::shortcuts::keys_of("quick-open"))
                    ))
                    .color(p.muted),
                );
            }
            // Still being read.
            None => {}
        }
        if !editor_consumed_escape
            && self.references.is_some()
            && !self.modal_open()
            && !self.app_modal_open
            && self.menu.is_none()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.references = None;
            self.references_focused = false;
            self.references_symbol = None;
        }
        if chrome::status_bar(
            &mut ui.new_child(egui::UiBuilder::new().max_rect(status)),
            p,
            self,
            settings,
            backend,
        ) {
            changed = true;
        }
        changed
    }

    fn dialogs(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) {
        // Another program changed or deleted a file with unsaved edits: the user picks a version.
        if let Some(path) = self
            .buffers
            .conflicts
            .iter()
            .find(|c| !self.conflict_deferred.contains(*c))
            .cloned()
        {
            let deleted = self.deleted_conflicts.contains(&path);
            let title = if deleted {
                format!("{path} was deleted on disk")
            } else {
                format!("{path} changed on disk")
            };
            let body = if deleted {
                "Another program removed this file while it had unsaved edits in Lemmata. Save your version to recreate it, or close the tab and discard the edits."
            } else {
                "Another program changed this file while it had unsaved edits in Lemmata. Nothing is saved until you choose which version to keep."
            };
            let mut choice: Option<u8> = None;
            let r = widgets::modal(
                ctx,
                p,
                &title,
                480.0,
                |ui| {
                    widgets::paragraph(
                        ui,
                        body,
                        FontId::proportional(13.0),
                        p.ink,
                        1.45,
                        ui.available_width(),
                    );
                },
                Some(&mut |ui: &mut Ui| {
                    if Button::new(if deleted {
                        "Save my version"
                    } else {
                        "Keep my version"
                    })
                    .kind(Kind::Primary)
                    .show(ui, p)
                    .clicked()
                    {
                        choice = Some(1);
                    }
                    if deleted {
                        if Button::new("Close tab and discard")
                            .kind(Kind::Danger)
                            .show(ui, p)
                            .clicked()
                        {
                            choice = Some(2);
                        }
                    } else if Button::new("Load the version on disk")
                        .show(ui, p)
                        .clicked()
                    {
                        choice = Some(0);
                    }
                }),
            );
            if r.closed && choice.is_none() {
                self.conflict_deferred.insert(path.clone());
                self.notice(
                    format!(
                        "{path} still has an unresolved conflict. Press Save to choose which version to keep."
                    ),
                    Tone::Info,
                );
                return;
            }
            match choice {
                Some(1) => {
                    self.deleted_conflicts.remove(&path);
                    self.conflict_deferred.remove(&path);
                    self.buffers.resolve(&path, true);
                    self.write(backend, &path, settings);
                }
                Some(2) => {
                    self.deleted_conflicts.remove(&path);
                    self.conflict_deferred.remove(&path);
                    self.buffers.resolve(&path, false);
                    self.drop_tab(backend, &path);
                }
                Some(0) => {
                    self.reloading.insert(path.clone());
                    self.deleted_conflicts.remove(&path);
                    self.conflict_deferred.remove(&path);
                    self.buffers.resolve(&path, false);
                    // Read again; the editor takes the disk's text as one undo step.
                    self.buffers.dirty.remove(&path);
                    let pth = path.clone();
                    self.spawn(backend, move |shell| {
                        Msg::DiskText(pth.clone(), shell.read_text(pth))
                    });
                }
                _ => {}
            }
        }
    }

    /// `.toast`: the newest notice at the bottom centre. Errors and offers to act stay until
    /// dismissed; the rest go after 8 seconds.
    fn toasts(&mut self, ctx: &egui::Context, p: &Palette, backend: &Backend, settings: &Settings) {
        self.notices.retain(|n| {
            n.action.is_some() || n.tone == Tone::Error || n.at.elapsed() < Duration::from_secs(8)
        });
        let Some(n) = self.notices.last() else { return };
        if n.action.is_none() && n.tone != Tone::Error {
            let left = Duration::from_secs(8)
                .saturating_sub(n.at.elapsed())
                .max(Duration::from_millis(50));
            ctx.request_repaint_after(left);
        }
        let (text, tone, acts) = (n.text.clone(), n.tone, [n.action.clone(), n.also.clone()]);
        let screen = ctx.content_rect();
        let mut dismissed = false;
        let mut run = None;
        egui::Area::new(egui::Id::unique("toast"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(pos2(screen.center().x, screen.bottom() - 48.0))
            .show(ctx, |ui| {
                ui.set_max_width((screen.width() - 32.0).min(480.0));
                let border = if tone == Tone::Error {
                    p.error.gamma_multiply(0.45)
                } else {
                    p.border
                };
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(theme::R_LG)
                    .shadow(p.shadow_lg)
                    .inner_margin(egui::Margin {
                        left: 14,
                        right: 10,
                        top: 10,
                        bottom: 10,
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (icon, color) = match tone {
                                Tone::Ok => (crate::icons::CIRCLE_CHECK, p.ok),
                                Tone::Error => (crate::icons::CIRCLE_X, p.error),
                                Tone::Info => (crate::icons::INFO, p.accent),
                            };
                            crate::icons::show(ui, icon, 16.0, color);
                            let mut job = egui::text::LayoutJob::default();
                            if let Some((lead, rest)) = text.split_once(": ") {
                                job.append(
                                    &format!("{lead}: "),
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::new(13.0, theme::font::sans_600()),
                                        color: p.ink,
                                        ..Default::default()
                                    },
                                );
                                job.append(
                                    rest,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(13.0),
                                        color: p.ink,
                                        ..Default::default()
                                    },
                                );
                            } else {
                                job.append(
                                    &text,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(13.0),
                                        color: p.ink,
                                        ..Default::default()
                                    },
                                );
                            }
                            ui.add(egui::Label::new(job).wrap());
                            for a in acts.iter().flatten() {
                                if Button::new(a.label())
                                    .kind(Kind::Ghost)
                                    .size(widgets::Size::Sm)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    run = Some(a.clone());
                                }
                            }
                            if Button::icon(crate::icons::X, "Dismiss")
                                .size(widgets::Size::Sm)
                                .icon_size(14.0)
                                .show_icon(ui, p)
                                .on_hover_text("Dismiss")
                                .clicked()
                            {
                                dismissed = true;
                            }
                        });
                    });
            });
        if dismissed || run.is_some() {
            self.notices.pop();
        }
        if let Some(a) = run {
            self.notice_action(backend, settings, a);
        }
    }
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

/// Offered after exiting presentation mode when the user drew annotations, edited notes, or
/// completed a timed rehearsal (`WF-8`).
pub struct PostPresentExport {
    pub bytes: std::sync::Arc<Vec<u8>>,
    pub store: crate::pdf::present::PresenterStore,
    pub include_notes: bool,
    pub rehearsal: Option<crate::pdf::present::RehearsalSummary>,
}

fn format_rehearsal_secs(secs: u64) -> String {
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

impl Workspace {
    /// "Present full screen": the built PDF, from the page on show.
    /// Speaker notes from `\note{...}` / `% NOTE:` across `\input`/`\include` files are gathered
    /// off-thread via [`Self::load_present_notes`] (`BUG-163`).
    #[cfg(test)]
    pub fn present(&mut self, ctx: &egui::Context) {
        self.present_mode(ctx, false);
    }

    fn present_mode(&mut self, ctx: &egui::Context, open_presenter: bool) {
        match self.pane.view.shown_bytes() {
            Some(bytes) => {
                let page = self.pane.view.current_page.max(1);
                let root = std::path::PathBuf::from(&self.info.root);
                let mut pres = if root.as_os_str().is_empty() {
                    crate::pdf::present::Presentation::new_with_console(
                        ctx,
                        bytes,
                        page,
                        open_presenter,
                    )
                } else {
                    let mut p = crate::pdf::present::Presentation::with_project(
                        ctx,
                        bytes,
                        page,
                        Some(root),
                        None,
                    );
                    p.presenter = open_presenter;
                    p
                };
                pres.presenter = open_presenter;
                self.presentation = Some(pres);
                self.pending_present_notes = true;
            }
            None => self.notice(
                "There is no PDF to present yet. Build the project first.",
                Tone::Info,
            ),
        }
    }

    /// Starts presentation mode and immediately kicks off the off-thread speaker-note scan.
    pub(super) fn present_with(&mut self, ctx: &egui::Context, backend: &Backend) {
        self.present_mode(ctx, false);
        if self.pending_present_notes {
            self.load_present_notes(backend);
        }
    }

    /// Starts presentation mode directly with the Presenter Console window open (`WF-8`).
    pub(super) fn present_with_console(&mut self, ctx: &egui::Context, backend: &Backend) {
        self.present_mode(ctx, true);
        if self.pending_present_notes {
            self.load_present_notes(backend);
        }
    }

    /// Reads `\note{...}` / `% NOTE:` speaker notes across `\input`/`\include` children off the
    /// UI thread (`BUG-163`) and merges them into the active presentation.
    fn load_present_notes(&mut self, backend: &Backend) {
        self.pending_present_notes = false;
        if self.presentation.is_none() {
            return;
        }
        let root = self.info.root.clone();
        let trusted = self.trusted;
        let main_rel = self.info.main.clone();
        let outdir = self.info.config.outdir.clone();
        let open_editors: HashMap<String, String> = self
            .editors
            .iter()
            .filter(|(k, _)| tree::is_tex(k))
            .map(|(k, e)| (k.clone(), e.doc.text()))
            .collect();
        Self::job(
            backend,
            move |_| {
                let combined = gather_tex_sources_with(&root, trusted, &main_rel, |rel| {
                    open_editors.get(rel).cloned()
                });
                let notes = combined
                    .as_deref()
                    .map(crate::pdf::present::extract_tex_notes)
                    .unwrap_or_default();
                // Beamer's `.nav` (kept in the output folder by both engines) says which pages
                // each frame became.
                let stem = std::path::Path::new(&main_rel)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("main");
                let nav = root
                    .join(outdir.trim_start_matches("./"))
                    .join(format!("{stem}.nav"));
                let nav = lemmata_env::fs::may_read(&root, trusted, &nav)
                    .then(|| std::fs::read_to_string(&nav).ok())
                    .flatten();
                crate::pdf::present::notes_by_page(notes, nav.as_deref())
            },
            |ws, _, notes| {
                if let Some(pres) = &mut ws.presentation {
                    pres.set_tex_notes(notes);
                }
            },
        );
    }

    /// Exports the built PDF together with any saved presenter annotations and speaker notes,
    /// loading `.lemmata/presenter.json` off the UI thread (`BUG-163`).
    pub fn export_annotated_pdf(&mut self, backend: &Backend, include_notes: bool) {
        let Some(bytes) = self.pane.view.shown_bytes() else {
            self.notice(
                "There is no PDF to export yet. Build the project first.",
                Tone::Info,
            );
            return;
        };
        let root = self.info.root.clone();
        let what = crate::backend::Save::AnnotatedPdf { include_notes };
        let name = if include_notes {
            format!("{}-annotated-notes.pdf", self.info.name)
        } else {
            format!("{}-annotated.pdf", self.info.name)
        };
        Self::job(
            backend,
            move |_| crate::pdf::present::PresenterStore::load(&root),
            move |ws, b, store| {
                ws.pending_annotated_export = Some((bytes, store));
                b.save(ws.project, what, name);
            },
        );
    }

    fn post_present_export_dialog(&mut self, ctx: &egui::Context, p: &Palette, backend: &Backend) {
        let Some(mut state) = self.post_present_export.take() else {
            return;
        };
        let ann = state.store.annotated_slide_count();
        let has_notes = state.store.has_any_custom_notes();
        let has_export = ann > 0 || has_notes;
        let top_slides = state
            .rehearsal
            .as_ref()
            .map(|r| r.top_over_budget(3))
            .unwrap_or_default();
        let title = if has_export {
            "Save annotated PDF?"
        } else {
            "Rehearsal summary"
        };
        let summary = if ann > 0 {
            format!(
                "You annotated {ann} slide{} during your presentation.",
                if ann == 1 { "" } else { "s" }
            )
        } else if has_notes {
            "You updated speaker notes during your presentation.".to_owned()
        } else if let Some(r) = &state.rehearsal {
            format!(
                "Total rehearsal time: {}.",
                format_rehearsal_secs(r.total_secs)
            )
        } else {
            "Presentation finished.".to_owned()
        };
        let mut save = false;
        let mut dismiss = false;
        let mut jump_slide: Option<usize> = None;
        let r = widgets::modal_with(
            ctx,
            p,
            title,
            Some(&summary),
            480.0,
            |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
                if !top_slides.is_empty() {
                    let heading = if state
                        .rehearsal
                        .as_ref()
                        .and_then(|r| r.target_minutes)
                        .is_some_and(|m| m > 0)
                    {
                        "Top over-budget slides"
                    } else {
                        "Longest timed slides"
                    };
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.label(
                            egui::RichText::new(heading)
                                .font(FontId::new(12.5, theme::font::sans_600()))
                                .color(p.ink),
                        );
                        for &(page, actual, budget) in &top_slides {
                            let label = if budget > 0 {
                                format!(
                                    "Slide {page} — {} (budget {})",
                                    format_rehearsal_secs(actual),
                                    format_rehearsal_secs(budget)
                                )
                            } else {
                                format!("Slide {page} — {}", format_rehearsal_secs(actual))
                            };
                            if Button::new(&label)
                                .kind(Kind::Ghost)
                                .size(widgets::Size::Sm)
                                .with_icon(icons::FILE_TEXT)
                                .show(ui, p)
                                .on_hover_text("Jump to slide source")
                                .clicked()
                            {
                                jump_slide = Some(page);
                            }
                        }
                    });
                }
                if has_export {
                    widgets::checkbox(
                        ui,
                        p,
                        &mut state.include_notes,
                        "Include speaker notes below each slide (handout layout)",
                    );
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "Your original .tex files are untouched. Annotations and speaker notes stay saved in .lemmata/presenter.json so you can also export later from the command palette.",
                            )
                            .size(12.5)
                            .color(p.muted),
                        )
                        .wrap(),
                    );
                }
            },
            Some(&mut |ui: &mut Ui| {
                if has_export {
                    if Button::new("Save PDF…")
                        .kind(Kind::Primary)
                        .with_icon(crate::icons::DOWNLOAD)
                        .show(ui, p)
                        .clicked()
                    {
                        save = true;
                    }
                    if Button::new("Not now").show(ui, p).clicked() {
                        dismiss = true;
                    }
                } else if Button::new("Done")
                    .kind(Kind::Primary)
                    .show(ui, p)
                    .clicked()
                {
                    dismiss = true;
                }
            }),
        );
        if let Some(page) = jump_slide {
            Self::job(
                backend,
                move |shell| shell.synctex_backward(page as u32, 72.0, 72.0),
                |ws, b, res| {
                    match res {
                    Ok(Some(hit)) => ws.goto(b, &hit.path, hit.line as usize),
                    Ok(None) => ws.notice(
                        "No source location matches that slide. Compile with SyncTeX and try again.",
                        Tone::Info,
                    ),
                    Err(e) => ws.notice(format!("Couldn't jump to slide source: {e}"), Tone::Info),
                }
                },
            );
        } else if save {
            let include_notes = state.include_notes;
            self.pending_annotated_export = Some((state.bytes, state.store));
            let what = crate::backend::Save::AnnotatedPdf { include_notes };
            let name = if include_notes {
                format!("{}-annotated-notes.pdf", self.info.name)
            } else {
                format!("{}-annotated.pdf", self.info.name)
            };
            backend.save(self.project, what, name);
        } else if !r.closed && !dismiss {
            self.post_present_export = Some(state);
        }
    }

    /// The editor of the open file.
    pub fn active_editor(&mut self) -> Option<&mut Editor> {
        let a = self.active.clone()?;
        self.editors.get_mut(&a)
    }

    // ── OV-7: Image viewer usages & actions ───────────────────────────────────

    /// Finds `\includegraphics` / `\includesvg` references to `path` across currently open `.tex`
    /// editors (instantaneous, zero UI-thread disk I/O). Closed `.tex` files are scanned off-thread
    /// by [`Self::refresh_image_uses_async`].
    pub(crate) fn image_uses(&self, path: &str) -> Vec<viewer::ImageUse> {
        let mut uses = Vec::new();
        let mut open_tex: Vec<&String> = self
            .editors
            .keys()
            .filter(|k| k.to_ascii_lowercase().ends_with(".tex"))
            .collect();
        open_tex.sort();
        for file in open_tex {
            let text = self.editors[file].doc.text();
            uses.extend(scan_image_uses_in_text(
                path,
                file,
                &text,
                &self.lookups.graphicspaths,
                &self.lookups.files,
            ));
        }
        uses.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
        uses.dedup();
        uses
    }

    /// Scans all project `.tex` files off-thread (preferring unsaved open editor buffers) and
    /// updates `Viewer::Image`'s `"Used in N places"` list without blocking the UI thread (`OV-7`).
    fn refresh_image_uses_async(&self, backend: &Backend, image_path: &str) {
        let target = image_path.to_owned();
        let root = self.info.root.clone();
        let trusted = self.trusted;
        let graphicspaths = self.lookups.graphicspaths.clone();
        let project_files = self.lookups.files.clone();
        let open_tex: HashMap<String, String> = self
            .editors
            .iter()
            .filter(|(k, _)| k.to_ascii_lowercase().ends_with(".tex"))
            .map(|(k, ed)| (k.clone(), ed.doc.text()))
            .collect();
        let mut tex_files: Vec<String> = project_files
            .iter()
            .filter(|f| f.to_ascii_lowercase().ends_with(".tex"))
            .cloned()
            .collect();
        for k in open_tex.keys() {
            if !tex_files.contains(k) {
                tex_files.push(k.clone());
            }
        }
        tex_files.sort();
        Self::job(
            backend,
            move |_| {
                let mut uses = Vec::new();
                for file in &tex_files {
                    let text = if let Some(open) = open_tex.get(file) {
                        open.clone()
                    } else {
                        let Ok(disk) = lemmata_env::fs::read_project_text(
                            &root,
                            trusted,
                            std::path::Path::new(file),
                            lemmata_env::fs::TEXT_LIMIT,
                        ) else {
                            continue;
                        };
                        disk
                    };
                    uses.extend(scan_image_uses_in_text(
                        &target,
                        file,
                        &text,
                        &graphicspaths,
                        &project_files,
                    ));
                }
                uses.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
                uses.dedup();
                (target, uses)
            },
            move |ws, _, (path, uses)| {
                if let Some(v) = ws.viewers.get_mut(&path) {
                    v.set_image_uses(uses);
                }
            },
        );
    }

    fn refresh_open_image_viewers_uses(&self, backend: &Backend) {
        let image_tabs: Vec<String> = self
            .viewers
            .iter()
            .filter(|(_, v)| matches!(v, viewer::Viewer::Image { .. }))
            .map(|(k, _)| k.clone())
            .collect();
        for path in image_tabs {
            self.refresh_image_uses_async(backend, &path);
        }
    }

    /// Last active `.tex` editor tab (falling back to open `info.main` or the latest open `.tex`
    /// tab) for `"Insert in editor"` from an image viewer (`OV-7`).
    fn target_tex_editor(&self) -> Option<String> {
        if let Some(p) = &self.last_tex_editor
            && self.editors.contains_key(p)
            && p.to_ascii_lowercase().ends_with(".tex")
        {
            return Some(p.clone());
        }
        if self.editors.contains_key(&self.info.main)
            && self.info.main.to_ascii_lowercase().ends_with(".tex")
        {
            return Some(self.info.main.clone());
        }
        self.tabs
            .iter()
            .rev()
            .find(|t| self.editors.contains_key(*t) && t.to_ascii_lowercase().ends_with(".tex"))
            .cloned()
    }

    /// Dispatches actions returned by [`viewer::show_actions`] (`OV-3`, `OV-7`).
    pub(crate) fn handle_viewer_action(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        action: viewer::Action,
    ) {
        match action {
            viewer::Action::OpenUrl(url) => {
                self.spawn(backend, move |shell| Msg::Done(shell.open_url(url)));
            }
            viewer::Action::OpenDiffTex(tex_rel) => {
                self.open_file(backend, &tex_rel);
            }
            viewer::Action::JumpToUse { file, line } => {
                self.goto(backend, &file, line);
            }
            viewer::Action::InsertInEditor { path: _, snippet } => {
                let Some(target) = self.target_tex_editor() else {
                    self.notice("Open a .tex file first to insert this figure.", Tone::Info);
                    return;
                };
                let indent = self.indent;
                if let Some(ed) = self.editors.get_mut(&target) {
                    let before = ed.doc.version;
                    ed.insert_literal_block(&snippet, indent);
                    if ed.doc.version != before {
                        ed.mark_reported();
                        self.buffers
                            .edit(&target, Instant::now(), Self::autosave_ms(settings));
                    }
                }
                if !self.tabs.iter().any(|t| t == &target) {
                    self.tabs.push(target.clone());
                }
                self.active = Some(target.clone());
                self.last_tex_editor = Some(target);
                self.needs_package(backend, "graphicx".into());
            }
        }
    }

    // ── OV-8: Chapters, live `\includeonly`, and build targets ───────────────

    /// `\include` chapters declared in `info.main` without blocking UI-thread disk I/O (`OV-8`).
    pub(crate) fn main_included_chapters(&self) -> Vec<String> {
        if let Some(ed) = self.editors.get(&self.info.main) {
            self.ensure_live_main_scan(ed);
            return self
                .live_main_scan
                .borrow()
                .as_ref()
                .map(|scan| scan.chapters.clone())
                .unwrap_or_default();
        }
        self.cached_main_chapters.clone().unwrap_or_default()
    }

    /// True if `info.main` contains an uncommented `\includeonly{...}` command (`OV-8`).
    pub(crate) fn main_has_live_includeonly(&self) -> bool {
        if let Some(ed) = self.editors.get(&self.info.main) {
            self.ensure_live_main_scan(ed);
            return self
                .live_main_scan
                .borrow()
                .as_ref()
                .is_some_and(|scan| scan.has_includeonly);
        }
        self.cached_main_has_includeonly
    }

    fn ensure_live_main_scan(&self, ed: &Editor) {
        let needs = self
            .live_main_scan
            .borrow()
            .as_ref()
            .is_none_or(|scan| scan.path != self.info.main || scan.version != ed.doc.version);
        if needs {
            let text = ed.doc.text();
            let chapters = lemmata_project::included_chapters(&text);
            let has_includeonly = has_live_includeonly(&text);
            *self.live_main_scan.borrow_mut() = Some(LiveMainScan {
                path: self.info.main.clone(),
                version: ed.doc.version,
                chapters,
                has_includeonly,
            });
        }
    }

    fn refresh_main_chapters_async(&self, backend: &Backend) {
        let main_rel = self.info.main.clone();
        let main_path = self.info.root.join(&main_rel);
        Self::job(
            backend,
            move |_| {
                lemmata_env::fs::read_text(main_path).ok().map(|text| {
                    (
                        lemmata_project::included_chapters(&text),
                        has_live_includeonly(&text),
                    )
                })
            },
            move |ws, _, info| {
                if ws.info.main != main_rel {
                    return;
                }
                if let Some((chapters, has_inc)) = info {
                    ws.cached_main_chapters = Some(chapters);
                    ws.cached_main_has_includeonly = has_inc;
                }
            },
        );
    }

    /// Clears `config.include_only` (back to `"All chapters"`), writes `lemmata.toml`, and
    /// triggers a recompile (`OV-8`, shared with `OV-6`).
    pub(crate) fn clear_include_only(&mut self, backend: &Backend, settings: &Settings) {
        self.set_config(backend, settings, |c| c.include_only.clear());
    }

    /// Toggles `chapter` inside `config.include_only` (preserving chapter order and normalizing
    /// selecting-all back to empty `"All chapters"`), writes `lemmata.toml`, and recompiles (`OV-8`).
    pub(crate) fn toggle_include_only_chapter(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        chapter: &str,
    ) {
        let all_chapters = self.main_included_chapters();
        let target = chapter.to_owned();
        self.set_config(backend, settings, move |c| {
            if c.include_only.iter().any(|x| x == &target) {
                c.include_only.retain(|x| x != &target);
            } else {
                c.include_only.push(target);
            }
            if all_chapters.len() > 1
                && all_chapters
                    .iter()
                    .all(|ch| c.include_only.iter().any(|x| x == ch))
            {
                c.include_only.clear();
            }
        });
    }

    /// Whether `path` can be added via `"Add as build target"` in the file-tree context menu (`OV-8`).
    pub(crate) fn can_add_build_target(&self, path: &str) -> bool {
        path.to_ascii_lowercase().ends_with(".tex")
            && path != self.info.main
            && !self.info.config.targets.iter().any(|t| t.main == path)
    }

    /// Appends `path` as a named `Target` in `config.targets`, persists via serialized
    /// `write_config`, and confirms with a notice (`OV-8`).
    pub(crate) fn add_build_target(&mut self, backend: &Backend, path: &str) -> bool {
        if !self.can_add_build_target(path) {
            return false;
        }
        let stem = std::path::Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(path);
        let mut name = stem.to_owned();
        let mut suffix = 2usize;
        while self
            .info
            .config
            .targets
            .iter()
            .any(|t| t.name.eq_ignore_ascii_case(&name))
        {
            name = format!("{stem} {suffix}");
            suffix += 1;
        }
        let target_main = path.to_owned();
        let target_name = name.clone();
        self.update_config(backend, move |c| {
            c.targets.push(lemmata_project::Target {
                name: target_name,
                main: target_main,
                engine: None,
            });
        });
        self.notice(
            format!("Added \"{name}\" ({path}) as a build target."),
            Tone::Ok,
        );
        true
    }

    // ── OV-6: Unified `Export for arXiv…` preflight modal ────────────────────

    /// Opens the unified `Export for arXiv…` preflight modal and runs `shell.preflight_arxiv()`
    /// off the UI thread (`OV-6`).
    pub fn open_arxiv_export(&mut self, backend: &Backend, flatten: bool) {
        self.arxiv_preflight_seq += 1;
        let seq = self.arxiv_preflight_seq;
        let include_readme = lemmata_project::export::should_include_readme_from_tree(
            self.info.config.engine,
            &self.info.tree,
        );
        self.arxiv_preflight = Some(ArxivPreflight {
            report: None,
            flatten,
            include_readme,
            include_readme_touched: false,
            files_open: false,
            seq,
        });
        self.spawn_arxiv_preflight_job(backend, seq);
    }

    fn refresh_arxiv_preflight(&mut self, backend: &Backend) {
        self.arxiv_preflight_seq += 1;
        let seq = self.arxiv_preflight_seq;
        if let Some(p) = &mut self.arxiv_preflight {
            p.report = None;
            p.seq = seq;
            self.spawn_arxiv_preflight_job(backend, seq);
        }
    }

    fn spawn_arxiv_preflight_job(&self, backend: &Backend, seq: u64) {
        Self::job(
            backend,
            |shell| shell.preflight_arxiv(),
            move |ws, _, res| {
                if let Some(p) = &mut ws.arxiv_preflight
                    && p.seq == seq
                {
                    if let Ok(ref rep) = res
                        && !p.include_readme_touched
                    {
                        p.include_readme = rep.recommend_readme;
                    }
                    p.report = Some(res);
                }
            },
        );
    }

    pub(crate) fn arxiv_preflight_dialog(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) {
        let Some(mut state) = self.arxiv_preflight.take() else {
            return;
        };
        let draft_active = self.info.config.draft;
        let include_only = self.info.config.include_only.clone();
        let chapters = self.main_included_chapters();
        let live_includeonly = self.main_has_live_includeonly();
        let live_open_comments = self.comments.threads.iter().filter(|t| !t.resolved).count();
        let build_errors = self.build.errors();
        let build_failed = self.build.failed();
        let building = self.build.building;
        let build_succeeded = self
            .build
            .outcome
            .as_ref()
            .is_some_and(|o| o.status == lemmata_tex::Status::Success);
        let has_pdf = self.pane.has_pdf();
        let has_unsaved = !self.buffers.unsaved().is_empty();
        let pdf_current = self.pdf_current;

        let mut do_export = false;
        let mut cancel = false;
        let mut turn_off_draft = false;
        let mut include_all = false;

        let r = widgets::modal_with(
            ctx,
            p,
            "Export for arXiv",
            Some(
                "Review submission checks and packaging options before creating the .zip archive.",
            ),
            560.0,
            |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;

                // 1. Live build health summary strip.
                let (bh_icon, bh_color, bh_bg, bh_title, bh_detail) = if building {
                    (
                        icons::REFRESH_CW,
                        p.accent,
                        p.accent_soft,
                        "Build in progress",
                        "Wait for compilation to finish or export to queue after the build."
                            .to_owned(),
                    )
                } else if build_errors > 0 || build_failed {
                    (
                        icons::CIRCLE_X,
                        p.error,
                        p.error_soft,
                        "Build has errors",
                        if build_errors > 0 {
                            format!(
                                "The last build reported {build_errors} error{}. Fix errors before uploading to arXiv.",
                                if build_errors == 1 { "" } else { "s" }
                            )
                        } else {
                            "The last build did not produce a clean PDF.".to_owned()
                        },
                    )
                } else if build_succeeded {
                    if has_unsaved || !pdf_current {
                        (
                            icons::TRIANGLE_ALERT,
                            p.warn,
                            p.warn_soft,
                            "Build succeeded (edits pending)",
                            "Unsaved or unbuilt edits will be saved and recompiled before creating the zip."
                                .to_owned(),
                        )
                    } else {
                        (
                            icons::CIRCLE_CHECK,
                            p.ok,
                            p.ok_soft,
                            "Build healthy",
                            "Current PDF built cleanly without errors.".to_owned(),
                        )
                    }
                } else if has_pdf {
                    (
                        icons::CIRCLE_CHECK,
                        p.ok,
                        p.ok_soft,
                        "Compiled PDF present",
                        "Exporting will verify the build is up to date before zipping.".to_owned(),
                    )
                } else {
                    (
                        icons::INFO,
                        p.muted,
                        p.surface_2,
                        "Not built in this session",
                        "Exporting will compile the project first so Lemmata can collect used files."
                            .to_owned(),
                    )
                };
                egui::Frame::new()
                    .fill(bh_bg)
                    .stroke(Stroke::new(1.0, bh_color.gamma_multiply(0.3)))
                    .corner_radius(theme::R_MD)
                    .inner_margin(egui::Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width().max(80.0));
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            icons::show(ui, bh_icon, 16.0, bh_color);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    egui::RichText::new(bh_title)
                                        .font(FontId::new(13.0, theme::font::sans_600()))
                                        .color(p.ink),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&bh_detail).size(12.0).color(p.ink_2),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                    });

                // 2. Submission checks (live guards + preflight report) in a bounded scroll area
                // so the collapsible file list and packaging options stay visible on laptop heights.
                let report_has_draft = matches!(
                    &state.report,
                    Some(Ok(rep))
                        if rep.checks.iter().any(|c| c.label == "Draft mode enabled")
                );
                let report_has_include_only = matches!(
                    &state.report,
                    Some(Ok(rep))
                        if rep.checks.iter().any(|c| c.label.contains("include_only"))
                );
                egui::ScrollArea::vertical()
                    .id_salt("arxiv-preflight-checks")
                    .max_height(if state.files_open { 160.0 } else { 220.0 })
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width().max(80.0));
                        ui.spacing_mut().item_spacing.y = 6.0;
                        if draft_active && !report_has_draft {
                            preflight_action_row(
                                ui,
                                p,
                                icons::CIRCLE_X,
                                p.error,
                                "Draft mode enabled",
                                "Fast (draft) mode omits figures from the build. Turn draft off before exporting.",
                                Some(("Turn off draft", &mut turn_off_draft)),
                            );
                        }
                        if !include_only.is_empty() && !report_has_include_only {
                            let detail = if !chapters.is_empty() {
                                format!(
                                    "Only {} of {} chapters are selected ({}); omitted chapters may be missing from the submission.",
                                    include_only.len(),
                                    chapters.len(),
                                    include_only.join(", ")
                                )
                            } else {
                                format!(
                                    "Only {} chapter(s) are selected via include_only ({}); omitted chapters may be missing from the submission.",
                                    include_only.len(),
                                    include_only.join(", ")
                                )
                            };
                            preflight_action_row(
                                ui,
                                p,
                                icons::TRIANGLE_ALERT,
                                p.warn,
                                "Partial build (include_only active)",
                                &detail,
                                Some(("Include all chapters", &mut include_all)),
                            );
                        }

                        match &state.report {
                            None => {
                                ui.label(
                                    egui::RichText::new("Running submission checks…")
                                        .size(12.5)
                                        .color(p.muted),
                                );
                            }
                            Some(Err(err)) => {
                                egui::Frame::new()
                                    .fill(p.error_soft)
                                    .stroke(Stroke::new(1.0, p.error.gamma_multiply(0.35)))
                                    .corner_radius(theme::R_MD)
                                    .inner_margin(egui::Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(format!(
                                                    "Could not run preflight checks: {err}"
                                                ))
                                                .size(12.5)
                                                .color(p.error),
                                            )
                                            .wrap(),
                                        );
                                    });
                            }
                            Some(Ok(rep)) => {
                                for check in &rep.checks {
                                    // Skip stale disk checks that the user already cleared in memory.
                                    if check.label == "Draft mode enabled" && !draft_active {
                                        continue;
                                    }
                                    if check.label.contains("include_only")
                                        && include_only.is_empty()
                                    {
                                        continue;
                                    }
                                    let (icon, color) = match check.severity {
                                        lemmata_project::export::PreflightSeverity::Ok => {
                                            (icons::CIRCLE_CHECK, p.ok)
                                        }
                                        lemmata_project::export::PreflightSeverity::Warning => {
                                            (icons::TRIANGLE_ALERT, p.warn)
                                        }
                                        lemmata_project::export::PreflightSeverity::Error => {
                                            (icons::CIRCLE_X, p.error)
                                        }
                                    };
                                    if check.label == "Draft mode enabled" && draft_active {
                                        preflight_action_row(
                                            ui,
                                            p,
                                            icon,
                                            color,
                                            &check.label,
                                            &check.detail,
                                            Some(("Turn off draft", &mut turn_off_draft)),
                                        );
                                    } else if check.label.contains("include_only")
                                        && !include_only.is_empty()
                                    {
                                        preflight_action_row(
                                            ui,
                                            p,
                                            icon,
                                            color,
                                            &check.label,
                                            &check.detail,
                                            Some(("Include all chapters", &mut include_all)),
                                        );
                                    } else {
                                        preflight_action_row(
                                            ui,
                                            p,
                                            icon,
                                            color,
                                            &check.label,
                                            &check.detail,
                                            None,
                                        );
                                    }
                                }
                                if live_open_comments > 0
                                    && !rep
                                        .checks
                                        .iter()
                                        .any(|c| c.label == "Open review comments")
                                {
                                    let detail = format!(
                                        "{live_open_comments} unresolved review comment thread(s) remain."
                                    );
                                    preflight_action_row(
                                        ui,
                                        p,
                                        icons::TRIANGLE_ALERT,
                                        p.warn,
                                        "Open review comments",
                                        &detail,
                                        None,
                                    );
                                }
                            }
                        }

                        if live_includeonly {
                            preflight_action_row(
                                ui,
                                p,
                                icons::TRIANGLE_ALERT,
                                p.warn,
                                "Live \\includeonly{…} in main file",
                                "Your main .tex file contains an uncommented \\includeonly{…} command, which may exclude chapters on arXiv.",
                                None,
                            );
                        }
                    });

                // 3. Collapsible included-files preview (with byte sizes).
                if let Some(Ok(rep)) = &state.report {
                    let n_files = rep.files.len();
                    let arrow = if state.files_open { "▾" } else { "▸" };
                    let summary = format!(
                        "{arrow} Included files ({n_files} file{} · {})",
                        if n_files == 1 { "" } else { "s" },
                        tree::format_size(rep.total_bytes)
                    );
                    if Button::new(&summary)
                        .kind(Kind::Ghost)
                        .size(widgets::Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        state.files_open = !state.files_open;
                    }
                    if state.files_open {
                        egui::Frame::new()
                            .fill(p.surface_2)
                            .stroke(Stroke::new(1.0, p.border))
                            .corner_radius(theme::R)
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width().max(80.0));
                                if rep.files.is_empty() && !state.include_readme {
                                    ui.label(
                                        egui::RichText::new("No files collected yet.")
                                            .size(12.0)
                                            .color(p.muted),
                                    );
                                } else {
                                    egui::ScrollArea::vertical()
                                        .id_salt("arxiv-preflight-files")
                                        .max_height(90.0)
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            ui.spacing_mut().item_spacing.y = 3.0;
                                            for (name, bytes) in &rep.files {
                                                let big = *bytes
                                                    > lemmata_project::export::ARXIV_MAX_FILE_BYTES;
                                                ui.horizontal(|ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(name)
                                                                .font(FontId::monospace(11.5))
                                                                .color(p.ink),
                                                        )
                                                        .truncate(),
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.label(
                                                                egui::RichText::new(
                                                                    tree::format_size(*bytes),
                                                                )
                                                                .font(FontId::monospace(11.5))
                                                                .color(if big {
                                                                    p.warn
                                                                } else {
                                                                    p.muted
                                                                }),
                                                            );
                                                        },
                                                    );
                                                });
                                            }
                                            if state.include_readme {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        egui::RichText::new("00README.json")
                                                            .font(FontId::monospace(11.5))
                                                            .color(p.accent_text),
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.label(
                                                                egui::RichText::new("generated")
                                                                    .font(FontId::monospace(11.0))
                                                                    .color(p.muted),
                                                            );
                                                        },
                                                    );
                                                });
                                            }
                                        });
                                }
                            });
                    }
                }

                // 4. Packaging options.
                let sep_y = ui.cursor().top();
                ui.painter()
                    .hline(ui.max_rect().x_range(), sep_y, Stroke::new(1.0, p.border));
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    widgets::checkbox(
                        ui,
                        p,
                        &mut state.flatten,
                        "Flatten sources into one .tex",
                    );
                    let prev_readme = state.include_readme;
                    widgets::checkbox(
                        ui,
                        p,
                        &mut state.include_readme,
                        "Include 00README.json (arXiv v2)",
                    );
                    if state.include_readme != prev_readme {
                        state.include_readme_touched = true;
                    }
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "Comments are stripped from .tex files and the compiled .bbl is included. 00README.json declares the top-level file and compiler for arXiv.",
                            )
                            .size(12.0)
                            .color(p.muted),
                        )
                        .wrap(),
                    );
                });
            },
            Some(&mut |ui: &mut Ui| {
                let exp_btn = Button::new("Export…")
                    .kind(Kind::Primary)
                    .with_icon(crate::icons::DOWNLOAD)
                    .enabled(!draft_active)
                    .show(ui, p);
                let exp_btn = if draft_active {
                    exp_btn.on_disabled_hover_text(
                        "Turn off Fast (draft) mode before exporting for arXiv",
                    )
                } else {
                    exp_btn
                };
                if exp_btn.clicked() {
                    do_export = true;
                }
                if Button::new("Cancel").show(ui, p).clicked() {
                    cancel = true;
                }
            }),
        );

        if turn_off_draft {
            self.set_config(backend, settings, |c| c.draft = false);
            self.arxiv_preflight = Some(state);
        } else if include_all {
            self.clear_include_only(backend, settings);
            self.arxiv_preflight = Some(state);
        } else if do_export {
            self.export(
                backend,
                settings,
                crate::backend::Save::Arxiv {
                    flatten: state.flatten,
                    include_readme: state.include_readme,
                },
            );
        } else if !r.closed && !cancel {
            self.arxiv_preflight = Some(state);
        }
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

fn preflight_action_row(
    ui: &mut Ui,
    p: &Palette,
    icon: crate::icons::Icon,
    color: egui::Color32,
    label: &str,
    detail: &str,
    action: Option<(&str, &mut bool)>,
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        crate::icons::show(ui, icon, 14.5, color);
        ui.vertical(|ui| {
            ui.set_width(ui.available_width().max(80.0));
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(label)
                        .font(FontId::new(12.5, theme::font::sans_500()))
                        .color(p.ink),
                );
                if let Some((btn_label, flag)) = action {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if Button::new(btn_label)
                            .size(widgets::Size::Sm)
                            .show(ui, p)
                            .clicked()
                        {
                            *flag = true;
                        }
                    });
                }
            });
            ui.add(egui::Label::new(egui::RichText::new(detail).size(12.0).color(p.muted)).wrap());
        });
    });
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
mod tests {
    #[test]
    fn counts_prose_words_like_the_svelte_app() {
        assert_eq!(super::count_words(""), 0);
        assert_eq!(
            super::count_words("\\section{Two words} and $x$ % not this"),
            4
        );
        assert_eq!(super::count_words("Grüße, \\emph{Welt}!"), 2);
    }

    #[test]
    fn gather_tex_sources_blocks_traversal_unc_and_untrusted_symlinks() {
        // BUG-014: untrusted gather_tex_sources must reject absolute paths, `..`, Windows UNC,
        // and external symlinks while still expanding valid relative children and open editors.
        let d = crate::testing::tempdir().unwrap();
        let root = d.path().join("proj");
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        let secret = d.path().join("secret.tex");
        std::fs::write(&secret, "% NOTE: TOP SECRET\n").unwrap();
        std::fs::write(root.join("chapters/ok.tex"), "% NOTE: OK NOTE\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, root.join("chapters/leak.tex")).unwrap();

        let abs_secret = secret.to_string_lossy().replace('\\', "/");
        let main = format!(
            "\\documentclass{{beamer}}\n\\begin{{document}}\n\\input{{./chapters/ok}}\n\\input{{chapters/leak}}\n\\input{{../secret}}\n\\input{{{abs_secret}}}\n\\input{{\\\\attacker.example\\share\\s}}\n\\end{{document}}\n"
        );
        std::fs::write(root.join("main.tex"), &main).unwrap();

        let gathered = super::gather_tex_sources_with(&root, false, "main.tex", |_| None).unwrap();
        assert!(gathered.contains("OK NOTE"), "{gathered}");
        assert!(!gathered.contains("TOP SECRET"), "{gathered}");

        // Open editor buffers are preferred for safe relative paths.
        let with_ed = super::gather_tex_sources_with(&root, false, "main.tex", |rel| {
            (rel == "chapters/ok.tex").then(|| "% NOTE: UNSAVED EDIT\n".into())
        })
        .unwrap();
        assert!(with_ed.contains("UNSAVED EDIT"), "{with_ed}");
        assert!(!with_ed.contains("TOP SECRET"), "{with_ed}");
    }

    #[test]
    fn close_gone_removes_deleted_loading_tabs_and_retains_unrelated_loading_tabs() {
        // BUG-083: a still-loading tab (in `tabs`/`pinned`, not yet in `editors`/`viewers`) must
        // be removed when deleted externally, retained when unaffected, and not resurrected by a
        // late `Msg::FileRead`.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("keep.tex"), "keep").unwrap();
        std::fs::write(proj.join("loading.tex"), "gone soon").unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = crate::store::Settings::default();

        // Simulate two still-loading tabs (not in `editors` or `viewers` yet).
        ws.restoring = None;
        ws.editors.clear();
        ws.tabs = vec!["keep.tex".into(), "loading.tex".into()];
        ws.pinned = vec!["keep.tex".into(), "loading.tex".into()];
        ws.active = Some("loading.tex".into());

        // Deleting `loading.tex` must evict it from `tabs`, `pinned`, and `active`, while
        // retaining `keep.tex` (which is also still loading).
        let changed = ws.close_gone(&backend, &["loading.tex".into()], true);
        assert!(changed);
        assert_eq!(ws.tabs, vec!["keep.tex".to_owned()]);
        assert_eq!(ws.pinned, vec!["keep.tex".to_owned()]);
        assert_eq!(ws.active.as_deref(), Some("keep.tex"));

        // A late `FileRead` (Ok or Err) for the already-evicted tab must neither insert a zombie
        // editor nor flash a stale `open_error`.
        ws.on_msg(
            &backend,
            &settings,
            crate::backend::Msg::FileRead("loading.tex".into(), Ok("stale".into())),
        );
        assert!(!ws.editors.contains_key("loading.tex"));
        ws.open_error = None;
        ws.on_msg(
            &backend,
            &settings,
            crate::backend::Msg::FileRead("loading.tex".into(), Err("No such file".into())),
        );
        assert!(ws.open_error.is_none());

        // While the retained still-loading tab loads normally when its `FileRead` arrives.
        ws.on_msg(
            &backend,
            &settings,
            crate::backend::Msg::FileRead("keep.tex".into(), Ok("keep".into())),
        );
        assert!(ws.editors.contains_key("keep.tex"));
    }

    #[test]
    fn needs_package_short_circuits_on_loaded_packages_and_dirty_main() {
        // ED-3: `needs_package` must not spawn/offer when `lookups.loaded_packages` or an open
        // dirty `main.tex` already loads the package (including `beamer` -> `graphicx`).
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);

        // 1. Short-circuit via `lookups.loaded_packages` (direct and `beamer` -> `graphicx`).
        ws.lookups.loaded_packages.insert("booktabs".into());
        ws.lookups.loaded_packages.insert("beamer".into());
        ws.needs_package(&backend, "booktabs".into());
        ws.needs_package(&backend, "graphicx".into());
        assert!(!ws.offered.contains("booktabs"));
        assert!(!ws.offered.contains("graphicx"));

        // 2. Short-circuit via dirty open `main.tex` (direct and `beamer` -> `graphicx`).
        ws.lookups.loaded_packages.clear();
        let mut ed = super::Editor::new(
            "\\documentclass{beamer}\n\\usepackage{siunitx}\n\\begin{document}\nHi\n\\end{document}\n",
            true,
        );
        ed.path = "main.tex".into();
        ws.editors.insert("main.tex".into(), ed);
        ws.buffers.edit("main.tex", std::time::Instant::now(), 1000);
        ws.needs_package(&backend, "siunitx".into());
        ws.needs_package(&backend, "graphicx".into());
        assert!(!ws.offered.contains("siunitx"));
        assert!(!ws.offered.contains("graphicx"));

        // 3. A package loaded nowhere still queues a check and marks `offered`.
        ws.needs_package(&backend, "minted".into());
        assert!(ws.offered.contains("minted"));
    }

    #[test]
    fn wr1_live_preamble_macro_sync_debounces_400ms_and_updates_render_macros() {
        // WR-1: editing macros above `\begin{document}` in `main.tex` (or an `\input`'d preamble
        // file) debounces 400 ms and updates `writing::render::set_macro_defs` without saving.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        let initial =
            "\\documentclass{article}\n\\input{macros}\n\\begin{document}\n$x$\n\\end{document}\n";
        let macros_initial = "\\newcommand{\\R}{\\mathbb{R}}\n";
        std::fs::write(proj.join("main.tex"), initial).unwrap();
        std::fs::write(proj.join("macros.tex"), macros_initial).unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);

        // Simulate `main.tex` loaded from disk, then edited in-memory with custom macros.
        ws.record_disk_tex_snapshot("main.tex", initial);
        ws.record_disk_tex_snapshot("macros.tex", macros_initial);
        let edited_main = "\\documentclass{article}\n\\input{macros}\n\\providecommand{\\E}{\\mathbb{E}}\n\\DeclarePairedDelimiter{\\set}{\\{}{\\}}\n\\begin{document}\n$x$\n\\end{document}\n";
        let mut ed = super::Editor::new(edited_main, true);
        ed.path = "main.tex".into();
        ws.editors.insert("main.tex".into(), ed);

        let gen0 = crate::writing::render::macro_gen();
        let t0 = std::time::Instant::now();
        ws.schedule_macro_sync("main.tex", t0);

        // Before 400 ms: debounce has NOT fired yet.
        assert!(!ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(399)));
        assert_eq!(crate::writing::render::macro_gen(), gen0);

        // At 400 ms: sync fires and updates `render::set_macro_defs` with both `macros.tex` and
        // live `main.tex` definitions.
        assert!(ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(400)));
        let gen1 = crate::writing::render::macro_gen();
        assert!(
            gen1 > gen0,
            "expected macro_gen to advance after 400 ms debounce"
        );
        let synced_defs = crate::writing::math::collect_macro_defs(&ws.last_synced_macro_text);
        assert!(synced_defs.contains_key("\\R"), "kept included macros.tex");
        assert!(
            synced_defs.contains_key("\\E"),
            "added live \\providecommand"
        );
        assert!(
            synced_defs.contains_key("\\set"),
            "added live \\DeclarePairedDelimiter"
        );

        // Editing ONLY body text after `\begin{document}` must not bump `macro_gen`.
        let body_only = "\\documentclass{article}\n\\input{macros}\n\\providecommand{\\E}{\\mathbb{E}}\n\\DeclarePairedDelimiter{\\set}{\\{}{\\}}\n\\begin{document}\n$x + y + z$\n\\end{document}\n";
        ws.editors
            .get_mut("main.tex")
            .unwrap()
            .doc
            .replace_all(body_only);
        ws.schedule_macro_sync("main.tex", t0);
        assert!(ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(400)));
        assert_eq!(
            crate::writing::render::macro_gen(),
            gen1,
            "body-only edits must not invalidate macro_gen"
        );

        // Editing the included `macros.tex` buffer live (without saving) updates macros too!
        let mut mac_ed = super::Editor::new("\\newcommand{\\Z}{\\mathbb{Z}}\n", true);
        mac_ed.path = "macros.tex".into();
        ws.editors.insert("macros.tex".into(), mac_ed);
        ws.schedule_macro_sync("macros.tex", t0);
        assert!(ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(400)));
        let gen2 = crate::writing::render::macro_gen();
        assert!(gen2 > gen1);
        let synced_defs = crate::writing::math::collect_macro_defs(&ws.last_synced_macro_text);
        assert!(
            synced_defs.contains_key("\\Z"),
            "new live macro from macros.tex"
        );
        assert!(
            !synced_defs.contains_key("\\R"),
            "removed macro from macros.tex must be dropped"
        );
        assert!(synced_defs.contains_key("\\E"), "kept main.tex live macro");
    }

    #[test]
    fn wr6_image_cache_invalidates_on_files_changed_and_workspace_drop() {
        // WR-6: image `FilesChanged` calls `images::invalidate_path`, and dropping/switching a
        // `Workspace` calls `images::invalidate_all`.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let plot = proj.join("plot.png");
        image::RgbaImage::new(4, 2).save(&plot).unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = crate::store::Settings::default();

        let wait_size = |want: [usize; 2]| {
            let start = std::time::Instant::now();
            loop {
                if let crate::writing::images::State::Ready(tex) =
                    crate::writing::images::state_with_gen(&ctx, &proj, true, &plot, 1)
                    && tex.size() == want
                {
                    return;
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(5));
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        wait_size([4, 2]);

        // Overwrite plot.png and deliver `FilesChanged` — must reload under the same generation 1
        // without waiting for the 2 s `STAT_TTL`.
        image::RgbaImage::new(10, 2).save(&plot).unwrap();
        ws.on_msg(
            &backend,
            &settings,
            crate::backend::Msg::Event(lemmata_shell::Event::FilesChanged {
                changed: vec!["plot.png".into()],
                removed: Vec::new(),
                git: false,
                comments: false,
            }),
        );
        wait_size([10, 2]);

        // Dropping the workspace invalidates all cached thumbnails (`invalidate_all`).
        drop(ws);
        image::RgbaImage::new(14, 2).save(&plot).unwrap();
        wait_size([14, 2]);
    }

    #[test]
    fn ed13_parse_graphicspaths_handles_multiple_dirs_comments_and_subdirs() {
        assert_eq!(
            super::parse_graphicspaths(
                "\\documentclass{article}\n\\graphicspath{{figs/}{plots/}}\n",
                "main.tex"
            ),
            vec!["figs/".to_owned(), "plots/".to_owned()]
        );

        let multiline = "\
% \\graphicspath{{commented/}}
\\\\graphicspath{{line_break_not_cmd/}}
\\graphicspathfoo{{wrong_cmd/}}
\\graphicspath{
  {./figs/} % primary figures
  {sub/plots}
  {figs/}
  {/abs/ignored/}
  {../escape/}
}
";
        assert_eq!(
            super::parse_graphicspaths(multiline, "main.tex"),
            vec!["figs/".to_owned(), "sub/plots/".to_owned()]
        );

        // Relative to a nested main file directory.
        assert_eq!(
            super::parse_graphicspaths("\\graphicspath{{figs/}{../shared/}}", "paper/main.tex"),
            vec!["paper/figs/".to_owned(), "shared/".to_owned()]
        );
    }

    #[test]
    fn ed13_workspace_populates_graphicspaths_on_open_and_live_sync_for_hover() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(proj.join("figs")).unwrap();
        std::fs::create_dir_all(proj.join("plots")).unwrap();
        std::fs::create_dir_all(proj.join("extra")).unwrap();
        std::fs::create_dir_all(proj.join("chapters")).unwrap();
        let initial = "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{figs/}{plots/}}\n\\begin{document}\n\\includegraphics{fig1}\n\\end{document}\n";
        std::fs::write(proj.join("main.tex"), initial).unwrap();
        std::fs::write(proj.join("chapters/ch1.tex"), "\\includegraphics{chart}\n").unwrap();
        std::fs::write(proj.join("figs/fig1.png"), b"").unwrap();
        std::fs::write(proj.join("plots/chart.pdf"), b"").unwrap();
        std::fs::write(proj.join("extra/diag.png"), b"").unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);

        assert_eq!(
            ws.lookups.graphicspaths,
            vec!["figs/".to_owned(), "plots/".to_owned()]
        );
        let exts = &["", ".png", ".pdf"];
        assert_eq!(
            crate::editor::hover::resolve_file(
                "fig1",
                Some("chapters/ch1.tex"),
                &ws.lookups.graphicspaths,
                &ws.lookups.files,
                exts,
            )
            .as_deref(),
            Some("figs/fig1.png")
        );
        assert_eq!(
            crate::editor::hover::resolve_file(
                "chart",
                Some("chapters/ch1.tex"),
                &ws.lookups.graphicspaths,
                &ws.lookups.files,
                exts,
            )
            .as_deref(),
            Some("plots/chart.pdf")
        );

        // Live preamble edit without saving updates `lookups.graphicspaths` and `lookups.generation`.
        ws.record_disk_tex_snapshot("main.tex", initial);
        let edited = "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{extra/}}\n\\begin{document}\n\\includegraphics{diag}\n\\end{document}\n";
        let mut ed = super::Editor::new(edited, true);
        ed.path = "main.tex".into();
        ws.editors.insert("main.tex".into(), ed);

        let gen_before = ws.lookups.generation;
        let t0 = std::time::Instant::now();
        ws.schedule_macro_sync("main.tex", t0);
        assert!(ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(400)));
        assert_eq!(ws.lookups.graphicspaths, vec!["extra/".to_owned()]);
        assert!(ws.lookups.generation > gen_before);
        assert_eq!(
            crate::editor::hover::resolve_file(
                "diag",
                Some("chapters/ch1.tex"),
                &ws.lookups.graphicspaths,
                &ws.lookups.files,
                exts,
            )
            .as_deref(),
            Some("extra/diag.png")
        );
    }

    #[test]
    fn ov3_open_diff_viewer_reload_preserves_and_updates_diff_banner() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(proj.join(".lemmata/build/latexdiff")).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            proj.join(".lemmata/build/latexdiff/diff.tex"),
            "\\documentclass{article}\n\\begin{document}\nDiff\n\\end{document}\n",
        )
        .unwrap();
        let pdf1 = b"%PDF-1.4\n%v1\n%%EOF\n".to_vec();
        let pdf2 = b"%PDF-1.4\n%v2\n%%EOF\n".to_vec();
        let pdf3 = b"%PDF-1.4\n%v3\n%%EOF\n".to_vec();
        std::fs::write(proj.join(".lemmata/build/latexdiff/diff.pdf"), &pdf1).unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = crate::store::Settings::default();

        let diff_rel = ".lemmata/build/latexdiff/diff.pdf";
        let banner1 = super::viewer::DiffBanner {
            label: "Changes since v1.0".into(),
            diff_tex: ".lemmata/build/latexdiff/diff.tex".into(),
        };
        ws.open_diff_viewer(&backend, diff_rel, banner1.clone());
        assert_eq!(ws.active.as_deref(), Some(diff_rel));
        assert!(ws.tabs.iter().any(|t| t == diff_rel));
        assert!(matches!(
            ws.viewers.get(diff_rel),
            Some(super::viewer::Viewer::Loading)
        ));

        // Initial PDF bytes arrive: constructs Viewer::Pdf with banner1 attached.
        ws.on_msg(
            &backend,
            &settings,
            crate::backend::Msg::Viewed(
                diff_rel.into(),
                Ok(crate::backend::Viewed::Pdf(pdf1.clone())),
            ),
        );
        let first_view_ptr = match ws.viewers.get(diff_rel) {
            Some(super::viewer::Viewer::Pdf { view, banner }) => {
                assert_eq!(banner.as_ref(), Some(&banner1));
                assert!(ws.pending_diff_banners.is_empty());
                std::ptr::from_ref(view.as_ref())
            }
            _ => panic!("expected Viewer::Pdf with banner1"),
        };

        // Subsequent rebuild/external reload (`Msg::Viewed`) without a new banner reloads bytes
        // in place (`reload_pdf_bytes` on the same `PdfView`) while preserving `banner1`!
        ws.on_msg(
            &backend,
            &settings,
            crate::backend::Msg::Viewed(
                diff_rel.into(),
                Ok(crate::backend::Viewed::Pdf(pdf2.clone())),
            ),
        );
        match ws.viewers.get(diff_rel) {
            Some(super::viewer::Viewer::Pdf { view, banner }) => {
                assert_eq!(
                    banner.as_ref(),
                    Some(&banner1),
                    "OV-3: reload_pdf_bytes must preserve DiffBanner"
                );
                assert_eq!(
                    std::ptr::from_ref(view.as_ref()),
                    first_view_ptr,
                    "OV-3: reload must update Viewer::Pdf in place rather than recreating it"
                );
            }
            _ => panic!("expected Viewer::Pdf after reload"),
        }

        // Re-running `open_diff_viewer` against a new revision updates the banner in place
        // without flashing `Loading`, and the arriving PDF bytes reload in place.
        let banner2 = super::viewer::DiffBanner {
            label: "Changes since v2.0".into(),
            diff_tex: ".lemmata/build/latexdiff/diff.tex".into(),
        };
        ws.open_diff_viewer(&backend, diff_rel, banner2.clone());
        match ws.viewers.get(diff_rel) {
            Some(super::viewer::Viewer::Pdf { view, banner }) => {
                assert_eq!(banner.as_ref(), Some(&banner2));
                assert_eq!(std::ptr::from_ref(view.as_ref()), first_view_ptr);
            }
            _ => panic!("expected existing Viewer::Pdf to stay open with updated banner2"),
        }
        ws.on_msg(
            &backend,
            &settings,
            crate::backend::Msg::Viewed(
                diff_rel.into(),
                Ok(crate::backend::Viewed::Pdf(pdf3.clone())),
            ),
        );
        match ws.viewers.get(diff_rel) {
            Some(super::viewer::Viewer::Pdf { view, banner }) => {
                assert_eq!(banner.as_ref(), Some(&banner2));
                assert_eq!(std::ptr::from_ref(view.as_ref()), first_view_ptr);
                assert!(ws.pending_diff_banners.is_empty());
            }
            _ => panic!("expected Viewer::Pdf with banner2"),
        }

        // `OpenDiffTex` viewer action opens and activates `diff.tex`.
        ws.handle_viewer_action(
            &backend,
            &settings,
            super::viewer::Action::OpenDiffTex(banner2.diff_tex.clone()),
        );
        assert_eq!(
            ws.active.as_deref(),
            Some(".lemmata/build/latexdiff/diff.tex")
        );
    }

    #[test]
    fn ov7_image_viewer_size_uses_jump_and_insert_in_editor() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(proj.join("figures")).unwrap();
        std::fs::create_dir_all(proj.join("chapters")).unwrap();
        let main_tex = "\
\\documentclass{article}
\\usepackage{graphicx}
\\graphicspath{{figures/}}
\\begin{document}
% \\includegraphics{figures/plot.png}
\\includegraphics[width=0.5\\linewidth]{figures/plot}
\\end{document}
";
        let sec_tex = "See figure:\\\\\n\\includegraphics{plot.png}\n";
        std::fs::write(proj.join("main.tex"), main_tex).unwrap();
        std::fs::write(proj.join("chapters/sec.tex"), sec_tex).unwrap();

        let mut raw_png = Vec::new();
        image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]))
            .write_to(
                &mut std::io::Cursor::new(&mut raw_png),
                image::ImageFormat::Png,
            )
            .unwrap();
        std::fs::write(proj.join("figures/plot.png"), &raw_png).unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = crate::store::Settings::default();

        // Open `main.tex` as an editor so it is the last active `.tex` buffer.
        let mut ed = super::Editor::new(main_tex, true);
        ed.path = "main.tex".into();
        ed.goto_line(6);
        ws.buffers.loaded("main.tex", main_tex);
        ws.editors.insert("main.tex".into(), ed);
        ws.tabs = vec!["main.tex".into()];
        ws.active = Some("main.tex".into());
        ws.last_tex_editor = Some("main.tex".into());

        // Open `figures/plot.png` and let `read_viewer` + `refresh_image_uses_async` finish.
        ws.open_file(&backend, "figures/plot.png");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            if let Some(super::viewer::Viewer::Image {
                size,
                size_bytes,
                uses,
                ..
            }) = ws.viewers.get("figures/plot.png")
                && uses.len() >= 2
            {
                assert_eq!(*size, [4, 3]);
                assert_eq!(*size_bytes, raw_png.len());
                assert!(uses.contains(&super::viewer::ImageUse {
                    file: "main.tex".into(),
                    line: 6,
                }));
                assert!(uses.contains(&super::viewer::ImageUse {
                    file: "chapters/sec.tex".into(),
                    line: 2,
                }));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out loading image viewer size/uses"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // `JumpToUse` queues line and opens the target `.tex` file.
        ws.handle_viewer_action(
            &backend,
            &settings,
            super::viewer::Action::JumpToUse {
                file: "chapters/sec.tex".into(),
                line: 2,
            },
        );
        assert_eq!(ws.active.as_deref(), Some("chapters/sec.tex"));
        assert_eq!(ws.pending_line.get("chapters/sec.tex").copied(), Some(2));

        // Switch back to the image viewer and test `InsertInEditor`.
        ws.last_tex_editor = Some("main.tex".into());
        ws.active = Some("figures/plot.png".into());
        assert!(!ws.buffers.is_dirty("main.tex"));
        let snippet = super::viewer::includegraphics_snippet("figures/plot.png");
        ws.handle_viewer_action(
            &backend,
            &settings,
            super::viewer::Action::InsertInEditor {
                path: "figures/plot.png".into(),
                snippet: snippet.clone(),
            },
        );
        assert_eq!(ws.active.as_deref(), Some("main.tex"));
        assert!(ws.buffers.is_dirty("main.tex"));
        assert!(
            ws.editors["main.tex"].doc.text().contains(&snippet),
            "expected snippet inserted into main.tex"
        );

        // When no `.tex` editor tab is open, `InsertInEditor` notifies cleanly.
        ws.editors.clear();
        ws.last_tex_editor = None;
        ws.notices.clear();
        ws.handle_viewer_action(
            &backend,
            &settings,
            super::viewer::Action::InsertInEditor {
                path: "figures/plot.png".into(),
                snippet,
            },
        );
        assert!(
            ws.notices
                .iter()
                .any(|n| n.text.contains("Open a .tex file")),
            "expected info notice when no .tex tab is open"
        );
    }

    #[test]
    fn ov6_arxiv_preflight_modal_renders_checks_options_and_triggers_export() {
        use egui_kittest::kittest::Queryable;

        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(proj.join(".lemmata/build")).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\setmainfont{Helvetica}\n% TODO: check appendix\n\\begin{document}\n\\include{ch1}\n\\include{ch2}\nSee \\ref{missing}.\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("ch1.tex"), "Ch 1\n").unwrap();
        std::fs::write(proj.join("ch2.tex"), "Ch 2\n").unwrap();
        std::fs::write(
            proj.join("lemmata.toml"),
            "engine = \"xelatex\"\ndraft = true\ninclude_only = [\"ch1\"]\n",
        )
        .unwrap();
        std::fs::write(
            proj.join(".lemmata/build/main.fls"),
            format!(
                "PWD {}\nINPUT ./main.tex\nINPUT ./ch1.tex\n",
                proj.to_string_lossy().replace('\\', "/")
            ),
        )
        .unwrap();
        std::fs::write(proj.join(".lemmata/build/main.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        let mut settings = crate::store::Settings::default();

        // Command palette routes both `export-arxiv` and `export-arxiv-flat` to the unified modal.
        ws.run_command(&ctx, "export-arxiv-flat", &backend, &mut settings);
        assert!(ws.modal_open());
        assert!(ws.arxiv_preflight.as_ref().unwrap().flatten);
        assert!(
            ws.arxiv_preflight.as_ref().unwrap().include_readme,
            "OV-6: include_readme defaults to true"
        );

        ws.run_command(&ctx, "export-arxiv", &backend, &mut settings);
        assert!(!ws.arxiv_preflight.as_ref().unwrap().flatten);
        assert!(ws.arxiv_preflight.as_ref().unwrap().include_readme);

        // Wait for the off-thread `shell.preflight_arxiv()` job to deliver its report.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ws
            .arxiv_preflight
            .as_ref()
            .is_some_and(|p| p.report.is_none())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for preflight_arxiv"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let rep = ws
            .arxiv_preflight
            .as_ref()
            .unwrap()
            .report
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        assert!(rep.checks.iter().any(|c| c.label == "Draft mode enabled"));
        assert!(rep.checks.iter().any(|c| c.label.contains("include_only")));
        assert!(
            rep.checks
                .iter()
                .any(|c| c.label == "Unresolved references")
        );
        assert!(rep.checks.iter().any(|c| c.label == "Remaining TODOs"));
        assert!(
            rep.checks
                .iter()
                .any(|c| c.label == "System fonts in XeLaTeX/LuaLaTeX")
        );

        // Render modal interactively: expand file preview, clear draft & include_only, toggle
        // flatten, and click `Export…`.
        let mut h = crate::testing::cpu_harness_state(
            [900.0, 700.0],
            crate::theme::LIGHT,
            |ui,
             (ws, backend, settings): &mut (
                super::Workspace,
                crate::backend::Backend,
                crate::store::Settings,
            )| {
                ws.arxiv_preflight_dialog(ui.ctx(), &crate::theme::LIGHT, backend, settings);
            },
            (ws, backend, settings),
        );
        h.run_steps(3);
        crate::testing::assert_ui_geometry(&h, "arxiv preflight modal open");

        // Expand collapsible included-files preview.
        h.get_by_label_contains("Included files").click();
        h.run_steps(2);
        assert!(h.state().0.arxiv_preflight.as_ref().unwrap().files_open);
        crate::testing::assert_ui_geometry(&h, "arxiv preflight modal files expanded");

        // Click "Include all chapters" & "Turn off draft".
        h.get_by_label("Include all chapters").click();
        h.run_steps(2);
        assert!(h.state().0.info.config.include_only.is_empty());

        h.get_by_label("Turn off draft").click();
        h.run_steps(2);
        assert!(!h.state().0.info.config.draft);

        // Toggle flatten checkbox on, keep 00README.json checked, then click "Export…".
        h.get_by_label("Flatten sources into one .tex").click();
        h.run_steps(2);
        assert!(h.state().0.arxiv_preflight.as_ref().unwrap().flatten);

        h.get_by_label("Export…").click();
        h.run_steps(2);
        assert!(
            h.state().0.arxiv_preflight.is_none(),
            "Export… closes modal"
        );
        assert!(
            !h.state().0.after_writes.is_empty(),
            "Export… queues Save::Arxiv build/export flow"
        );
    }

    #[test]
    fn ov8_live_includeonly_detector_ignores_comments_and_verbatim() {
        assert!(!super::has_live_includeonly(
            "\\documentclass{book}\n% \\includeonly{ch1}\n\\\\includeonly{ch1}\n\\includeonlyfoo{ch1}\n\\begin{verbatim}\n\\includeonly{ch1}\n\\end{verbatim}\n\\verb|\\includeonly{ch1}|\n\\begin{document}\n\\include{ch1}\n\\end{document}\n"
        ));
        assert!(super::has_live_includeonly(
            "\\documentclass{book}\n\\includeonly{ch1,ch2}\n\\begin{document}\n\\include{ch1}\n\\end{document}\n"
        ));
        assert!(super::has_live_includeonly(
            "\\documentclass{book}\n\\includeonly {ch1}\n\\begin{document}\n\\end{document}\n"
        ));
    }

    fn mk_nav_workspace(
        files: &[(&str, &str)],
    ) -> (
        crate::testing::TempDir,
        eframe::egui::Context,
        crate::backend::Backend,
        super::Workspace,
    ) {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        for (rel, content) in files {
            let full = proj.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(full, content).unwrap();
        }
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        ws.restoring = None;
        (tmp, ctx, backend, ws)
    }

    #[test]
    fn bug165_push_notice_replaces_matching_text_preserving_latest_action_and_timestamp() {
        let (_tmp, _ctx, _backend, mut ws) = mk_nav_workspace(&[(
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )]);
        ws.notices.clear();

        let old_time = std::time::Instant::now() - std::time::Duration::from_secs(7);
        let mut first = super::Notice::new("Pasted as a table.", super::Tone::Info).action(
            super::NoticeAction::PasteAsText("main.tex".into(), 10, "table1".into(), "raw1".into()),
        );
        first.at = old_time;
        ws.push_notice(first);

        let second = super::Notice::new("Pasted as a table.", super::Tone::Info)
            .action(super::NoticeAction::PasteAsText(
                "main.tex".into(),
                42,
                "table2".into(),
                "raw2".into(),
            ))
            .also(super::NoticeAction::DraftOff);
        ws.push_notice(second);

        assert_eq!(ws.notices.len(), 1, "duplicate text must be deduplicated");
        let kept = &ws.notices[0];
        assert_eq!(
            kept.action,
            Some(super::NoticeAction::PasteAsText(
                "main.tex".into(),
                42,
                "table2".into(),
                "raw2".into(),
            )),
            "BUG-165: newer NoticeAction payload must replace the older one"
        );
        assert_eq!(kept.also, Some(super::NoticeAction::DraftOff));
        assert!(
            kept.at > old_time,
            "BUG-165: replacement notice must refresh timestamp"
        );
    }

    #[test]
    fn wf1_offline_definition_tie_breaks_labels_jumps_citations_and_resolves_files() {
        let main_tex = "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{figs/}}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\input{chapters/inc}\nSee \\ref{dup:active}, \\ref{dup:graph}, \\ref{dup:ambig}, \\cite{knuth84}, \\includegraphics{plot}.\n\\label{dup:active}\n\\end{document}\n";
        let inc_tex =
            "\\section{Included}\n\\label{dup:active}\n\\label{dup:graph}\n\\label{dup:ambig}\n";
        let other_tex = "\\section{Unincluded}\n\\label{dup:graph}\n\\label{dup:ambig}\n";
        let other2_tex = "\\section{Also Unincluded}\n\\label{dup:ambig}\n";
        let refs_bib = "% header\n\n@book{knuth84,\n  author = {Knuth, Donald},\n  title = {The TeXbook},\n  year = {1984}\n}\n";
        let (_tmp, _ctx, backend, mut ws) = mk_nav_workspace(&[
            ("main.tex", main_tex),
            ("chapters/inc.tex", inc_tex),
            ("unused/other.tex", other_tex),
            ("unused/other2.tex", other2_tex),
            ("refs.bib", refs_bib),
            ("figs/plot.png", "png"),
        ]);

        // Open `main.tex` in memory.
        let mut ed = super::Editor::new(main_tex, true);
        ed.path = "main.tex".into();
        ws.editors.insert("main.tex".into(), ed);
        ws.tabs = vec!["main.tex".into()];
        ws.active = Some("main.tex".into());

        // Line 5 (0-based): `\input{chapters/inc}` -> opens `chapters/inc.tex`.
        assert!(ws.offline_definition(&backend, "main.tex", 5, 10));
        assert_eq!(ws.active.as_deref(), Some("chapters/inc.tex"));

        // Back to `main.tex`, line 6 (0-based):
        ws.active = Some("main.tex".into());
        let line6 = ws.editors["main.tex"].doc.line(6);

        // 1. Duplicate label `dup:active` exists in `main.tex` AND `chapters/inc.tex` -> active file wins!
        let col_active = line6.find("dup:active").unwrap() + 2;
        assert!(ws.offline_definition(&backend, "main.tex", 6, col_active));
        assert_eq!(ws.active.as_deref(), Some("main.tex"));
        assert_eq!(ws.editors["main.tex"].cursor_line(), 8);

        // 2. Duplicate label `dup:graph` exists in `chapters/inc.tex` (in include graph) AND `unused/other.tex` -> include graph wins!
        let col_graph = line6.find("dup:graph").unwrap() + 2;
        assert!(ws.offline_definition(&backend, "main.tex", 6, col_graph));
        assert_eq!(ws.active.as_deref(), Some("chapters/inc.tex"));
        assert_eq!(ws.pending_line.get("chapters/inc.tex").copied(), Some(3));

        // 3. Ambiguous label `dup:ambig` when two unincluded files compete (remove inc's copy) -> opens `self.references` picker!
        ws.active = Some("main.tex".into());
        ws.lookups
            .labels
            .retain(|l| !(l.label == "dup:ambig" && l.file == "chapters/inc.tex"));
        let col_ambig = line6.find("dup:ambig").unwrap() + 2;
        ws.references = None;
        assert!(ws.offline_definition(&backend, "main.tex", 6, col_ambig));
        let picker = ws
            .references
            .as_ref()
            .expect("expected disambiguation picker");
        assert_eq!(picker.len(), 2);

        // 4. Citation `knuth84` jumps directly to `refs.bib` line 3!
        ws.active = Some("main.tex".into());
        let col_cite = line6.find("knuth84").unwrap() + 2;
        assert!(ws.offline_definition(&backend, "main.tex", 6, col_cite));
        assert_eq!(ws.active.as_deref(), Some("refs.bib"));
        assert_eq!(ws.pending_line.get("refs.bib").copied(), Some(3));

        // 5. Dirty `.bib` edit shifts `knuth84` to line 6 -> offline F12 jumps to fresh line 6!
        let shifted_bib = "\n\n\n\n\n@book{knuth84,\n  title = {The TeXbook}\n}\n";
        let mut bib_ed = super::Editor::new(shifted_bib, false);
        bib_ed.path = "refs.bib".into();
        ws.editors.insert("refs.bib".into(), bib_ed);
        ws.sync_dirty_bib_lookups("refs.bib");
        ws.active = Some("main.tex".into());
        assert!(ws.offline_definition(&backend, "main.tex", 6, col_cite));
        assert_eq!(ws.active.as_deref(), Some("refs.bib"));
        assert_eq!(ws.editors["refs.bib"].cursor_line(), 6);

        // 6. `\includegraphics{plot}` resolves via `\graphicspath{{figs/}}` to `figs/plot.png`.
        ws.active = Some("main.tex".into());
        let col_img = line6.find("plot").unwrap() + 1;
        assert!(ws.offline_definition(&backend, "main.tex", 6, col_img));
        assert_eq!(ws.active.as_deref(), Some("figs/plot.png"));
    }

    #[test]
    fn wf1_offline_references_finds_uses_across_disk_and_dirty_buffers() {
        let main_tex = "\\documentclass{article}\n\\begin{document}\n\\label{sec:a}\nSee \\ref{sec:a}.\n\\end{document}\n";
        let ch1_tex = "Also \\cref{sec:a} here.\n";
        let (_tmp, _ctx, backend, mut ws) =
            mk_nav_workspace(&[("main.tex", main_tex), ("ch1.tex", ch1_tex)]);
        let settings = crate::store::Settings::default();

        // Dirty buffer adds a second `\ref{sec:a}` in `main.tex` before saving.
        let dirty_main = "\\documentclass{article}\n\\begin{document}\n\\label{sec:a}\nSee \\ref{sec:a} and \\eqref{sec:a}.\n\\end{document}\n";
        let mut ed = super::Editor::new(dirty_main, true);
        ed.path = "main.tex".into();
        ws.editors.insert("main.tex".into(), ed);
        ws.buffers.edit("main.tex", std::time::Instant::now(), 1000);
        ws.active = Some("main.tex".into());

        // Line 3 (0-based): `See \ref{sec:a} and \eqref{sec:a}.`
        assert!(ws.offline_references(&backend, "main.tex", 3, 10));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ws.references.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for offline references"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let refs = ws.references.as_ref().unwrap();
        // 3 in dirty `main.tex` (`\label`, `\ref`, `\eqref`) + 1 in `ch1.tex` (`\cref`).
        assert_eq!(refs.len(), 4, "{refs:?}");
        assert!(refs.iter().any(|r| r.0 == "ch1.tex" && r.1 == 1));
        assert_eq!(
            ws.references_symbol,
            Some((lemmata_project::symbols::Kind::Label, "sec:a".into()))
        );
    }

    #[test]
    fn wf1_references_panel_supports_keyboard_navigation_and_rename_button() {
        use egui_kittest::kittest::Queryable;

        let main_tex = "\\documentclass{article}\n\\label{sec:a}\nline 3\n\\ref{sec:a}\n";
        let ch1_tex = "ch1 line 1\n\\ref{sec:a}\n";
        let (_tmp, _ctx, backend, mut ws) =
            mk_nav_workspace(&[("main.tex", main_tex), ("ch1.tex", ch1_tex)]);
        let settings = crate::store::Settings::default();

        for (p, t) in [("main.tex", main_tex), ("ch1.tex", ch1_tex)] {
            let mut ed = super::Editor::new(t, true);
            ed.path = p.into();
            ws.editors.insert(p.into(), ed);
        }
        ws.tabs = vec!["main.tex".into(), "ch1.tex".into()];
        ws.active = Some("main.tex".into());
        ws.references = Some(vec![
            ("main.tex".into(), 2, 7, "\\label{sec:a}".into()),
            ("ch1.tex".into(), 2, 5, "\\ref{sec:a}".into()),
        ]);
        ws.references_selected = 0;
        ws.references_focused = true;
        ws.references_symbol = Some((lemmata_project::symbols::Kind::Label, "sec:a".into()));

        let mut h = crate::testing::cpu_harness_state(
            [900.0, 600.0],
            crate::theme::LIGHT,
            |ui,
             (ws, backend, settings): &mut (
                super::Workspace,
                crate::backend::Backend,
                crate::store::Settings,
            )| {
                ws.code_column(ui, &crate::theme::LIGHT, settings, backend);
            },
            (ws, backend, settings),
        );
        h.run_steps(2);

        // ArrowDown selects row 1 (`ch1.tex:2`) and Enter jumps there!
        h.key_press(eframe::egui::Key::ArrowDown);
        h.run_steps(2);
        assert_eq!(h.state().0.references_selected, 1);

        h.key_press(eframe::egui::Key::Enter);
        h.run_steps(2);
        assert_eq!(h.state().0.active.as_deref(), Some("ch1.tex"));
        assert_eq!(h.state().0.editors["ch1.tex"].cursor_line(), 2);

        // Clicking `Rename (F2)` opens the RenameSymbol modal!
        h.get_by_label("Rename (F2)").click();
        h.run_steps(2);
        assert!(h.state().0.rename.is_some());
    }

    #[test]
    fn wf1_references_rename_prefills_panel_symbol_and_escape_defers_to_editor_popup() {
        use egui_kittest::kittest::Queryable;

        let main_tex = "\\documentclass{article}\nPlain text without symbols\n\\cite{knuth84}\n";
        let (_tmp, _ctx, backend, mut ws) = mk_nav_workspace(&[("main.tex", main_tex)]);
        let settings = crate::store::Settings::default();

        let mut ed = super::Editor::new(main_tex, true);
        ed.path = "main.tex".into();
        // Put cursor at line 1 col 0 (nowhere near `\cite{knuth84}`).
        ed.goto_line_col(1, 0);
        ws.editors.insert("main.tex".into(), ed);
        ws.tabs = vec!["main.tex".into()];
        ws.active = Some("main.tex".into());
        ws.references = Some(vec![("main.tex".into(), 3, 0, "\\cite{knuth84}".into())]);
        ws.references_selected = 0;
        ws.references_focused = false;
        ws.references_symbol = Some((lemmata_project::symbols::Kind::Cite, "knuth84".into()));

        let mut h = crate::testing::cpu_harness_state(
            [900.0, 600.0],
            crate::theme::LIGHT,
            |ui,
             (ws, backend, settings): &mut (
                super::Workspace,
                crate::backend::Backend,
                crate::store::Settings,
            )| {
                ws.code_column(ui, &crate::theme::LIGHT, settings, backend);
            },
            (ws, backend, settings),
        );
        h.run_steps(2);

        // Clicking `Rename (F2)` while cursor is at line 1 col 0 must still prefill the References
        // panel symbol (`Cite`, `"knuth84"`), not an empty Label.
        h.get_by_label("Rename (F2)").click();
        h.run_steps(2);
        {
            let rename = h
                .state()
                .0
                .rename
                .as_ref()
                .expect("Rename dialog should open");
            assert_eq!(rename.kind, lemmata_project::symbols::Kind::Cite);
            assert_eq!(rename.old, "knuth84");
            assert_eq!(rename.new, "knuth84");
        }
        // Close Rename modal and open the editor Find popup (which focuses the search box) while
        // the References panel stays open.
        {
            let ws = &mut h.state_mut().0;
            ws.rename = None;
            ws.editors.get_mut("main.tex").unwrap().search =
                Some(crate::editor::search::Search::open(None, "", false));
        }
        h.run_steps(2);

        // First Escape closes the editor's Find popup while keeping the References panel open.
        h.key_press(eframe::egui::Key::Escape);
        h.run_steps(2);
        assert!(
            h.state().0.editors["main.tex"].search.is_none(),
            "first Escape should close the editor Find popup"
        );
        assert!(
            h.state().0.references.is_some(),
            "first Escape must not close References when an editor popup consumed it"
        );

        // Second Escape closes the References panel.
        h.key_press(eframe::egui::Key::Escape);
        h.run_steps(2);
        assert!(
            h.state().0.references.is_none(),
            "second Escape should close the References panel"
        );
    }

    #[test]
    fn wf2_nav_history_cap_back_forward_and_doc_journal_tracking() {
        let mut lines = String::from("\\documentclass{article}\n");
        for i in 2..=40 {
            lines.push_str(&format!("Line {i} content\n"));
        }
        let (_tmp, _ctx, backend, mut ws) =
            mk_nav_workspace(&[("main.tex", &lines), ("b.tex", "B1\nB2\nB3\n")]);

        let mut ed_a = super::Editor::new(&lines, true);
        ed_a.path = "main.tex".into();
        let mut ed_b = super::Editor::new("B1\nB2\nB3\n", true);
        ed_b.path = "b.tex".into();
        ws.editors.insert("main.tex".into(), ed_a);
        ws.editors.insert("b.tex".into(), ed_b);
        ws.tabs = vec!["main.tex".into(), "b.tex".into()];
        ws.active = Some("main.tex".into());

        // Start at main.tex line 10, col 5 -> goto_col to b.tex line 2 -> records main.tex:10:5.
        ws.editors.get_mut("main.tex").unwrap().goto_line_col(10, 5);
        ws.goto_col(&backend, "b.tex", 2, 1);
        assert_eq!(ws.active.as_deref(), Some("b.tex"));
        assert_eq!(ws.nav_history.back_len(), 1);

        // Insert 3 new lines at the TOP of `main.tex` via `Doc::apply` (pushes to `Doc::journal`)
        // AND flush through `editor::view::flush_journal` to verify `nav_journal` preserves edits!
        {
            let ed = ws.editors.get_mut("main.tex").unwrap();
            let cs =
                crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change::insert(
                    0,
                    "New1\nNew2\nNew3\n",
                )]);
            let sel = ed.doc.selection.clone();
            ed.doc
                .apply(cs, sel, crate::editor::buffer::EditKind::Input);
            crate::editor::view::flush_journal(ed);
        }

        // Navigating back maps the stored offset/line/col cleanly from line 10 -> line 13, col 5!
        assert!(ws.nav_back(&backend));
        assert_eq!(ws.active.as_deref(), Some("main.tex"));
        assert_eq!(ws.editors["main.tex"].cursor_line(), 13);
        assert_eq!(ws.editors["main.tex"].cursor_col(), 6); // 1-based col == 0-based 5 + 1
        assert_eq!(ws.nav_history.forward_len(), 1);

        // Navigating forward returns to `b.tex` line 2, col 1.
        assert!(ws.nav_forward(&backend));
        assert_eq!(ws.active.as_deref(), Some("b.tex"));
        assert_eq!(ws.editors["b.tex"].cursor_line(), 2);

        // Cap enforcement: recording 120 distinct locations caps `back` at 100.
        let mut hist = super::NavHistory::default();
        for i in 1..=120 {
            hist.record(super::NavLoc {
                file: "main.tex".into(),
                line: i,
                col: 0,
                offset: i * 10,
            });
        }
        assert_eq!(hist.back_len(), 100);
        // Oldest retained entry should be line 21 (1..=20 evicted).
        let mut popped = Vec::new();
        while let Some(loc) = hist.go_back(None) {
            popped.push(loc.line);
        }
        assert_eq!(popped.first().copied(), Some(120));
        assert_eq!(popped.last().copied(), Some(21));

        // Recent files cap (20) & recent commands cap (15) & recent projects mirror.
        for i in 0..25 {
            ws.record_recent_file(&format!("f{i}.tex"));
        }
        assert_eq!(ws.recent_files.len(), 20);
        assert_eq!(ws.recent_files.front().map(String::as_str), Some("f24.tex"));

        for i in 0..20 {
            ws.record_recent_command(&format!("cmd-{i}"));
        }
        assert_eq!(ws.recent_commands.len(), 15);
        assert_eq!(
            ws.recent_commands.front().map(String::as_str),
            Some("cmd-19")
        );

        let rec = vec![crate::store::Recent {
            path: "/tmp/proj-a".into(),
            last_opened: 1234.0,
        }];
        ws.set_recent_projects(&rec);
        assert_eq!(ws.recent_projects, rec);
    }
}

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
