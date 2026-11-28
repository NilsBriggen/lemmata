//! The editor screen for one open project: what App.svelte did once a project was open. The tabs
//! and their editors, saving with conflict checks, outside changes, the session, and the layout
//! of toolbar, sidebar, code column and PDF pane.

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
    /// Export for arXiv although the build failed (flattened or not).
    ArxivAnyway(bool),
    BuildExport(crate::backend::Save),
    ExportOlder(crate::backend::Save),
    /// Export the PDF of the latest build although it has errors.
    ExportAnyway(crate::backend::Save),
    /// Build normally again after a draft export.
    DraftOff,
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
            NoticeAction::ArxivAnyway(_) => "Export anyway",
            NoticeAction::BuildExport(_) => "Build and export",
            NoticeAction::ExportOlder(_) => "Export older PDF",
            NoticeAction::ExportAnyway(_) => "Export anyway",
            NoticeAction::DraftOff => "Switch to Normal",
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
    /// Cached `\include` chapters from `info.main` so Project Settings avoids UI-thread disk I/O
    /// when `main.tex` is closed (`BUG-163`).
    cached_main_chapters: Option<Vec<String>>,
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
    /// Messages to texlab go through one task, so they arrive in the order they were made.
    lsp_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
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
    pub fn open(
        analysis: lemmata_shell::ProjectAnalysis,
        dirs: &Dirs,
        backend: &Backend,
        tex_ready: bool,
        project: u64,
        trusted: bool,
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
            tectonic_installed: lemmata_tex::tectonic::installed_path().is_some(),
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
            lsp_tx: None,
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
                    let preamble = crate::writing::math::preamble_of(&text)
                        .unwrap_or(&text)
                        .to_owned();
                    (detected, chapters, preamble)
                })
            },
            move |ws, _, info| {
                if ws.info.main != main_rel {
                    return;
                }
                if let Some((detected, chapters, preamble)) = info {
                    if detected != "en" || ws.detected == "en" {
                        ws.detected = detected;
                    }
                    ws.cached_main_chapters = Some(chapters);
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
        // The PDF on disk shows right away; it is only built again when something changed since.
        let seq = ws.build.seq;
        ws.spawn(backend, move |shell| Msg::Pdf {
            seq,
            result: shell.read_pdf(),
        });
        ws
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
                    viewer::decode_sized(&p, &bytes)
                        .map(|(image, size)| crate::backend::Viewed::Image(image, size))
                }
            });
            Msg::Viewed(p, r)
        });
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

    pub fn refresh_outline(&mut self, backend: &Backend) {
        self.refresh_analysis(backend);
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
                self.info = info;
                self.tree_rows = None;
                self.refresh_lookups(backend, false);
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
                        if let Some(engine) = backend.shell.sync_magic_engine() {
                            self.apply_magic_engine(engine);
                        }
                    }
                    if tree::is_tex(&path) {
                        self.sync_live_macros(&path);
                    }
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
        if self.notices.iter().any(|n| n.text == notice.text) {
            return;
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
        if self.editors.contains_key(path) || self.viewers.contains_key(path) {
            if !self.tabs.iter().any(|t| t == path) {
                self.tabs.push(path.into());
            }
            self.active = Some(path.into());
            return;
        }
        if !tree::is_text_file(path) && !tree::is_viewer_file(path) {
            return;
        }
        if !self.tabs.iter().any(|t| t == path) {
            self.tabs.push(path.into());
        }
        self.active = Some(path.into());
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
            self.active = active;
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

    /// Goes to a line and 0-based char column of a file, opening it first when needed.
    pub fn goto_col(&mut self, backend: &Backend, file: &str, line: usize, col: usize) {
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
        self.open_file(backend, file);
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
        for p in self.buffers.unsaved() {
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
                    let v = match result {
                        Ok(crate::backend::Viewed::Pdf(bytes)) => {
                            let mut view = crate::pdf::view::PdfView::new(
                                backend.ctx(),
                                egui::Id::unique(("viewer", &path)),
                            );
                            view.load(bytes);
                            viewer::Viewer::Pdf(Box::new(view))
                        }
                        Ok(crate::backend::Viewed::Image(img, size)) => viewer::Viewer::Image {
                            size,
                            image: Some(img),
                            tex: None,
                            actual: false,
                        },
                        Err(e) => viewer::Viewer::Error(e),
                    };
                    self.viewers.insert(path, v);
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
                        self.record_disk_tex_snapshot(&path, &written);
                        if path == self.info.main {
                            self.detected = crate::writing::spell::detect_language(&written);
                            if let Some(engine) = backend.shell.sync_magic_engine() {
                                self.apply_magic_engine(engine);
                            }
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
            msg @ (Msg::LspStarted(_)
            | Msg::LspLost(_)
            | Msg::Event(
                lemmata_shell::Event::LspMessage { .. } | lemmata_shell::Event::LspExit { .. },
            )) => self.on_lsp_msg(backend, msg),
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
            Msg::Event(lemmata_shell::Event::FilesChanged { changed, removed }) => {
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
                self.refresh_outline(backend);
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
        ] {
            if crate::shortcuts::consume(&ctx, id) {
                self.open_palette(kind, settings);
            }
        }
        if crate::shortcuts::consume(&ctx, "shortcuts") {
            self.shortcut_sheet = Some(String::new());
        }
        if crate::shortcuts::consume(&ctx, "search") {
            self.open_search(None);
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
        self.indent = Indent::from_setting(&settings.indent);
        self.apply_language(backend, settings);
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

        // The app's own keys come before the editor's; an open dialog or menu keeps them.
        if !self.modal_open() && !self.app_modal_open && self.menu.is_none() {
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
        let raw_side_w = if wide_side {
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
            widgets::paint_card(ui, p, code);
            if self.code_column(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(code.shrink(1.0))),
                p,
                settings,
                backend,
            ) {
                action = Some(Action::Settings);
            }
        }
        if show_pdf && pdf.width() > 2.0 {
            widgets::paint_card(ui, p, pdf);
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
                Some(w) if w.is_nan() => {
                    if wide_side {
                        settings.tool_sidebar_width = Settings::default().tool_sidebar_width;
                    } else {
                        settings.sidebar_width = Settings::default().sidebar_width;
                    }
                    action = Some(Action::Settings);
                }
                Some(w) => {
                    if wide_side {
                        settings.tool_sidebar_width = w as f64;
                    } else {
                        settings.sidebar_width = w as f64;
                    }
                    action = Some(Action::Settings);
                }
                None => {}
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
                Some(w) if w.is_nan() => {
                    settings.pdf_width = Settings::default().pdf_width;
                    action = Some(Action::Settings);
                }
                Some(w) => {
                    settings.pdf_width = w as f64;
                    action = Some(Action::Settings);
                }
                None => {}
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
        self.bib_dialogs(&ctx, p, backend, settings);
        self.insert_dialogs(&ctx, p, backend);
        self.rename_dialog(&ctx, p, backend, settings);
        self.file_dialogs(&ctx, p, backend, settings);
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
                if ended.dirty_for_export
                    && (ended.store.annotated_slide_count() > 0
                        || ended.store.has_any_custom_notes())
                {
                    let include_notes = ended.store.has_any_custom_notes() || ended.has_any_notes;
                    self.post_present_export = Some(PostPresentExport {
                        bytes: ended.bytes(),
                        store: ended.export_store(),
                        include_notes,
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
        ui.painter().rect_filled(rect, 0, p.code_bg);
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
        // .cm-lsp-reference-panel: Find references' list, under the text.
        if let Some(refs) = self.references.clone() {
            let row = 13.0 * 1.4;
            let mut files = refs.iter().map(|r| &r.0).collect::<Vec<_>>();
            files.dedup();
            let h = ((refs.len() + files.len()) as f32 * row + 6.0).min(120.0);
            let panel = Rect::from_min_max(pos2(body.left(), body.bottom() - h), body.max);
            body.max.y = panel.top();
            ui.painter().rect_filled(panel, 0, p.surface_2);
            ui.painter().hline(
                panel.x_range(),
                panel.top() + 0.5,
                Stroke::new(1.0, p.border),
            );
            let mut c =
                ui.new_child(egui::UiBuilder::new().max_rect(panel.shrink2(vec2(6.0, 3.0))));
            let mut go = None;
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
                        if i == 0 {
                            ui.painter().rect_filled(
                                r,
                                0,
                                egui::Color32::from_rgba_unmultiplied(0x00, 0x77, 0xee, 0x44),
                            );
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
                            go = Some((path.clone(), *line, *col));
                        }
                    }
                });
            if let Some((path, line, col)) = go {
                self.goto_col(backend, &path, line, col);
            }
            if !self.modal_open()
                && !self.app_modal_open
                && self.menu.is_none()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                self.references = None;
            }
        }
        match self
            .active
            .clone()
            .and_then(|a| self.editors.contains_key(&a).then_some(a))
        {
            Some(path) => {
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
                let ed = self.editors.get_mut(&path).unwrap();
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
                let needs = out.needs_package.clone();
                let comment_click = out.comment_click.clone();
                let hover_search = out.hover_search.clone();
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
                let changed_now = out.changed.then(Instant::now);
                if let Some(now) = changed_now {
                    self.buffers.edit(&path, now, Self::autosave_ms(settings));
                }
                if let Some(line) = out.cursor_line {
                    self.cursor = (path.clone(), line);
                } else if self.cursor.0 != path {
                    self.cursor = (path.clone(), ed.cursor_line());
                    self.cursor_col = ed.cursor_col();
                }
                if let Some(col) = out.cursor_col {
                    self.cursor_col = col;
                }
                if let Some(sel) = out.selection {
                    self.selection_words = if sel.is_empty() { 0 } else { count_words(&sel) };
                }
                if let Some(now) = changed_now {
                    self.schedule_macro_sync(&path, now);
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
                    let u = at(line, col);
                    let asked = if references {
                        self.lsp.references(&path, line, u)
                    } else {
                        self.lsp.definition(&path, line, u)
                    };
                    // F12 needs texlab: say so rather than do nothing.
                    if asked.is_none() {
                        let why = match self.lsp.state {
                            crate::lsp::State::Starting => "texlab is still starting",
                            crate::lsp::State::Ready => "texlab hasn't read this file yet",
                            _ => "texlab isn't running",
                        };
                        self.notice(
                            format!("{why}, so this can't be answered now. \"Go to a label or citation…\" in the command palette finds them by name."),
                            Tone::Info,
                        );
                    }
                    msgs.extend(asked);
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
                let v = self.viewers.get_mut(&path).unwrap();
                if let Some(url) = viewer::show(
                    &mut ui.new_child(egui::UiBuilder::new().max_rect(body)),
                    p,
                    &path,
                    v,
                ) {
                    self.spawn(backend, move |shell| Msg::Done(shell.open_url(url)));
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
        math_preview: true,
        focus,
        line_numbers: s.line_numbers,
    }
}

/// Offered after exiting presentation mode when the user drew annotations or edited notes.
pub struct PostPresentExport {
    pub bytes: std::sync::Arc<Vec<u8>>,
    pub store: crate::pdf::present::PresenterStore,
    pub include_notes: bool,
}

impl Workspace {
    /// "Present full screen": the built PDF, from the page on show.
    /// Speaker notes from `\note{...}` / `% NOTE:` across `\input`/`\include` files are gathered
    /// off-thread via [`Self::load_present_notes`] (`BUG-163`).
    pub fn present(&mut self, ctx: &egui::Context) {
        match self.pane.view.shown_bytes() {
            Some(bytes) => {
                let page = self.pane.view.current_page.max(1);
                let root = std::path::PathBuf::from(&self.info.root);
                self.presentation = Some(crate::pdf::present::Presentation::with_project(
                    ctx,
                    bytes,
                    page,
                    Some(root),
                    None,
                ));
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
        self.present(ctx);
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
                combined
                    .as_deref()
                    .map(crate::pdf::present::extract_tex_notes)
                    .unwrap_or_default()
            },
            |ws, _, notes| {
                if !notes.is_empty()
                    && let Some(pres) = &mut ws.presentation
                {
                    pres.tex_notes = notes;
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
        let summary = if ann > 0 {
            format!(
                "You annotated {ann} slide{} during your presentation.",
                if ann == 1 { "" } else { "s" }
            )
        } else {
            "You updated speaker notes during your presentation.".to_owned()
        };
        let mut save = false;
        let mut dismiss = false;
        let r = widgets::modal_with(
            ctx,
            p,
            "Save annotated PDF?",
            Some(&summary),
            480.0,
            |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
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
            },
            Some(&mut |ui: &mut Ui| {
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
            }),
        );
        if save {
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

/// Expands `\input{...}` / `\include{...}` recursively (cycle-safe), reading disk files through
/// `lemmata_env::fs::read_project_text` so untrusted projects cannot traverse outside `root` or
/// follow external symlinks (or trigger Windows UNC lookups).
fn gather_tex_sources_with(
    root: &std::path::Path,
    trusted: bool,
    main_rel: &str,
    mut open_editor: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    fn walk(
        root: &std::path::Path,
        trusted: bool,
        rel: &str,
        depth: usize,
        seen: &mut std::collections::HashSet<String>,
        open_editor: &mut impl FnMut(&str) -> Option<String>,
        out: &mut String,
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
        for line in src.lines() {
            out.push_str(line);
            out.push('\n');
            let code = lemmata_project::strip_comment(line);
            for cmd in ["\\input{", "\\include{"] {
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
                            walk(root, trusted, &child, depth + 1, seen, open_editor, out);
                        }
                        rest = &rest[end + 1..];
                    } else {
                        break;
                    }
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = String::new();
    walk(
        root,
        trusted,
        main_rel,
        0,
        &mut seen,
        &mut open_editor,
        &mut out,
    );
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
        let d = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
