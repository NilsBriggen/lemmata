//! The app's backend without a UI: everything the Tauri shell's commands did, as methods on
//! [`Shell`], so the native app can call it directly. All file paths the UI passes are relative
//! to the open project's root.

pub mod bib;
pub mod export;
pub mod figures;
pub mod files;

/// What `lsp_start` answers when a newer start took its place: not a failure to show.
pub const LSP_SUPERSEDED: &str = "A newer language server was started.";
pub mod git;
pub mod grammar;
pub mod history;
pub mod lsp;
pub mod online_templates;
pub mod open_with;
pub mod overleaf;
pub mod projects;
pub mod spell;
pub mod tectonic;
pub mod terminal;
pub mod tools;
pub mod update;

use lemmata_project::{Config, Entry, Project};
use lemmata_tex::detect::Detection;
use lemmata_tex::os::{Instructions, OsInfo};
use lemmata_tex::{BuildOptions, Outcome};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::oneshot;

/// Locking that survives a poisoned mutex. One panicking thread would
/// otherwise make every later command that touches the same state panic too,
/// leaving the app unusable; the guarded values are plain data, so carrying
/// on with what is there is the better outcome.
pub(crate) trait LockSafe<T> {
    fn lock_safe(&self) -> std::sync::MutexGuard<'_, T>;
}

impl<T> LockSafe<T> for Mutex<T> {
    fn lock_safe(&self) -> std::sync::MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Where the app keeps its files.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// Shipped with the app: has `templates/` and `dictionaries/`.
    pub resources: PathBuf,
    /// The app's data folder: user templates, downloaded dictionaries, Tectonic, the example.
    pub data: PathBuf,
    /// The app's cache folder: thumbnails and the template collection.
    pub cache: PathBuf,
    pub home: Option<PathBuf>,
}

/// What the backend tells the UI without being asked.
#[derive(Debug, Clone)]
pub enum Event {
    /// An event from one project generation.
    Project(u64, Box<Event>),
    BuildStarted,
    /// What the build status says now (Tectonic fetching packages).
    BuildProgress(String),
    /// A copy of the running build's first-pass PDF, to show while it runs more passes.
    EarlyPdf(PathBuf),
    /// The active compiler changed from a `% !TeX program` directive (`BD-5`).
    EngineChanged(lemmata_project::Engine),
    /// Files changed or removed by another program.
    FilesChanged {
        changed: Vec<PathBuf>,
        removed: Vec<PathBuf>,
        /// Git's index, HEAD or branches changed.
        git: bool,
        /// Shared review comments changed.
        comments: bool,
    },
    /// A message from texlab, tagged with the server's generation.
    LspMessage {
        generation: u64,
        body: String,
    },
    LspExit {
        generation: u64,
    },
    /// A second launch or the OS asked to open something.
    OpenRequest(open_with::Request),
}

pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

type BibCacheEntry = (u64, std::time::SystemTime, Arc<Vec<lemmata_bib::Entry>>);
type BibCache = std::collections::HashMap<PathBuf, BibCacheEntry>;

pub struct Shell {
    pub dirs: Dirs,
    sink: Sink,
    /// Held for the whole length of a build, so a new build starts only after
    /// the one it replaced (and its child processes) has fully stopped.
    build_lock: tokio::sync::Mutex<()>,
    detection: Mutex<Option<Detection>>,
    /// The detection started at launch, handed to the first `tex_status` (or
    /// build) so the UI doesn't start a second one.
    startup_detection: Mutex<Option<Arc<OnceLock<Detection>>>>,
    /// latexmk could not run earlier: builds go straight to the engine. Reset by every new detection.
    latexmk_broken: AtomicBool,
    /// Folders the user pointed us at in onboarding.
    extra_tex_dirs: Mutex<Vec<PathBuf>>,
    pub(crate) project: Mutex<Option<Project>>,
    /// Sending on this cancels the build in progress.
    cancel_build: Mutex<Option<oneshot::Sender<()>>>,
    /// Bumped by every build request and by Stop: a build still waiting for the lock gives up when it's no longer the latest.
    build_generation: std::sync::atomic::AtomicU64,
    lsp: tokio::sync::Mutex<Option<lsp::Server>>,
    lsp_generation: std::sync::atomic::AtomicU64,
    pub(crate) speller: Mutex<spell::SpellerState>,
    /// Stops when dropped, i.e. when another project opens.
    watcher: Mutex<Option<notify_debouncer_mini::Debouncer<notify::RecommendedWatcher>>>,
    /// What the app last wrote to each file, so its own saves aren't reported as outside edits.
    written: files::Written,
    /// Files opened as Windows-1252: one saved with only plain letters left keeps that encoding
    /// for the next umlaut instead of turning UTF-8 halfway.
    latin1: Mutex<std::collections::HashSet<PathBuf>>,
    /// Parsed `.bib` entries cached by `(abs_path, len, mtime)` so `.tex` autosaves do not
    /// re-read and re-parse unchanged bibliographies.
    bib_cache: Mutex<BibCache>,
    /// The open request from the command line or a second launch, until the UI takes it.
    open_request: open_with::OpenRequest,
    /// Project jobs share a read guard; opening another project takes the write guard.
    operation: tokio::sync::RwLock<()>,
    generation: std::sync::atomic::AtomicU64,
    /// Unified mutex shared across `git.rs`, `history.rs`, and `overleaf.rs` so concurrent Git
    /// and History operations never race on `.git/index.lock` (`BUG-129`).
    pub(crate) git_lock: Arc<Mutex<()>>,
    /// Overleaf Git token store (OS keychain with session-memory fallback, `OV-5`).
    pub(crate) overleaf_tokens: Arc<overleaf::TokenStore>,
    /// Tracks whether `overleaf_sync(StashAndSync)` pushed a stash that paused on rebase
    /// conflicts, so `overleaf_abort_sync` can restore it.
    pub(crate) overleaf_stashed: Arc<Mutex<Option<PathBuf>>>,
    /// Folder URL the template collection is fetched from, when not the published one (tests).
    templates_base: Mutex<Option<String>>,
}

impl Shell {
    /// Also remembers what this launch's command line asks to open, and tells detection where a
    /// downloaded Tectonic lives.
    pub fn new(dirs: Dirs, sink: Sink) -> Self {
        // The history stores Lemmata made here; one a project brings isn't on the list.
        lemmata_history::set_registry(dirs.data.join("history-stores"));
        let shell = Shell {
            dirs,
            sink,
            build_lock: Default::default(),
            detection: Default::default(),
            startup_detection: Default::default(),
            latexmk_broken: Default::default(),
            extra_tex_dirs: Default::default(),
            project: Default::default(),
            cancel_build: Default::default(),
            build_generation: Default::default(),
            lsp: Default::default(),
            lsp_generation: Default::default(),
            speller: Default::default(),
            watcher: Default::default(),
            written: Default::default(),
            latin1: Default::default(),
            bib_cache: Default::default(),
            open_request: open_with::OpenRequest::from_command_line(),
            operation: Default::default(),
            generation: Default::default(),
            git_lock: Arc::new(Mutex::new(())),
            overleaf_tokens: Arc::new(overleaf::TokenStore::new_os()),
            overleaf_stashed: Arc::new(Mutex::new(None)),
            templates_base: Default::default(),
        };
        tectonic::init(&shell);
        shell
    }

    fn emit(&self, event: Event) {
        (self.sink)(event)
    }

    fn emit_project(&self, generation: u64, event: Event) {
        self.emit(Event::Project(generation, Box::new(event)));
    }

    pub fn current_project(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn project_blocking_read(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.operation.blocking_read()
    }

    pub async fn project_read(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.operation.read().await
    }

    /// Starts detecting in the background at launch, so it's done or under way
    /// when the UI asks.
    pub fn start_detection(self: &Arc<Self>) {
        let cell = Arc::new(OnceLock::new());
        *self.startup_detection.lock_safe() = Some(cell.clone());
        let shell = self.clone();
        std::thread::spawn(move || {
            cell.get_or_init(|| run_detection(&shell));
        });
    }
}

pub(crate) type CmdResult<T> = Result<T, String>;

pub(crate) fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Serialize)]
pub struct TexStatus {
    pub detection: Detection,
    pub os: OsInfo,
    /// Every platform's instructions, keyed by family, so the user can
    /// switch tabs.
    pub instructions: BTreeMap<String, Instructions>,
}

/// Installs rustls's ring crypto provider once per process.
pub(crate) fn install_rustls_provider() {
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Pooled HTTPS client with rustls on ring, reused per timeout so TLS roots and connection pools
/// are shared across requests. Only `Ok` clients are cached (never latching a transient `Err`).
pub(crate) fn http_client(timeout: std::time::Duration) -> Result<reqwest::Client, String> {
    static CLIENTS: OnceLock<
        Mutex<std::collections::HashMap<std::time::Duration, reqwest::Client>>,
    > = OnceLock::new();
    install_rustls_provider();
    let pool = CLIENTS.get_or_init(Default::default);
    if let Some(client) = pool.lock_safe().get(&timeout).cloned() {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(timeout)
        .user_agent(concat!("Lemmata/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let mut map = pool.lock_safe();
    if map.len() >= 16 && !map.contains_key(&timeout) {
        map.clear();
    }
    map.insert(timeout, client.clone());
    Ok(client)
}

fn run_detection(state: &Shell) -> Detection {
    let extra = state.extra_tex_dirs.lock_safe().clone();
    let detection = lemmata_tex::detect(&extra);
    *state.detection.lock_safe() = Some(detection.clone());
    state.latexmk_broken.store(false, Ordering::Relaxed);
    detection
}

/// The launch detection if it hasn't been used yet (waiting for it when it's
/// still running), otherwise a fresh one.
fn first_or_fresh_detection(state: &Shell, take: bool) -> Detection {
    let cell = {
        let mut slot = state.startup_detection.lock_safe();
        if take { slot.take() } else { slot.clone() }
    };
    match cell {
        Some(cell) => cell.get_or_init(|| run_detection(state)).clone(),
        None => run_detection(state),
    }
}

impl Shell {
    pub fn tex_status(&self, extra_dir: Option<String>) -> TexStatus {
        self.tex_status_path(extra_dir.as_deref().map(Path::new))
    }

    /// [`Shell::tex_status`] for an exact extra TeX folder.
    pub fn tex_status_path(&self, extra_dir: Option<&Path>) -> TexStatus {
        let mut fresh = false;
        if let Some(dir) = extra_dir {
            let mut extra = self.extra_tex_dirs.lock_safe();
            let dir = dir.to_path_buf();
            if !extra.contains(&dir) {
                extra.insert(0, dir);
            }
            fresh = true;
        }
        if fresh {
            self.startup_detection.lock_safe().take();
        }
        let detection = first_or_fresh_detection(self, true);
        TexStatus {
            detection,
            os: lemmata_tex::os::detect(),
            instructions: lemmata_tex::os::all_instructions(),
        }
    }
}

#[derive(Clone, Serialize)]
pub struct ProjectInfo {
    pub root: PathBuf,
    pub name: String,
    pub main: String,
    pub main_candidates: Vec<String>,
    pub config: Config,
    pub tree: Vec<Entry>,
    /// `main` as an exact path, skipped in JSON: `main` stays the UTF-8 boundary and
    /// `None` means it isn't UTF-8 (the JSON/MCP consumer sees the lossy text).
    #[serde(skip)]
    pub main_path: Option<lemmata_project::RelPath>,
    /// `main_candidates` as exact paths, same JSON rule.
    #[serde(skip)]
    pub main_candidate_paths: Vec<lemmata_project::RelPath>,
}

#[derive(Serialize)]
pub struct ProjectAnalysis {
    pub info: ProjectInfo,
    pub outline: lemmata_project::Outline,
    pub labels: Vec<lemmata_project::extras::Label>,
    /// The preamble's text for the maths previews' macros (see `lemmata_project::Analysis`).
    pub macro_text: String,
    pub cites: Vec<lemmata_bib::Entry>,
    pub pdf_current: bool,
    /// Packages loaded across the project's preamble (`\input`, `.sty`, `.cls`) for `ED-3`.
    pub loaded_packages: Vec<String>,
}

pub(crate) fn rel_string(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn project_info(p: &Project) -> ProjectInfo {
    project_info_with_tree(
        p,
        lemmata_project::tree_all_with_trust(&p.root, &p.config.outdir, p.trusted),
    )
}

fn project_info_with_tree(p: &Project, tree: Vec<Entry>) -> ProjectInfo {
    ProjectInfo {
        root: p.root.clone(),
        name: p
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        main: rel_string(&p.main),
        main_candidates: p.main_candidates.iter().map(|c| rel_string(c)).collect(),
        main_path: lemmata_project::RelPath::parse(&p.main),
        main_candidate_paths: p
            .main_candidates
            .iter()
            .filter_map(lemmata_project::RelPath::parse)
            .collect(),
        config: p.config.clone(),
        tree,
    }
}

fn analysis_of(p: &Project, tree: Vec<Entry>) -> ProjectAnalysis {
    analysis_of_with(p, tree, |path| {
        let rel = path.strip_prefix(&p.root).unwrap_or(path);
        lemmata_env::fs::read_project_text(&p.root, p.trusted, rel, lemmata_env::fs::TEXT_LIMIT)
    })
}

fn analysis_of_with(
    p: &Project,
    tree: Vec<Entry>,
    read: impl FnMut(&Path) -> std::io::Result<String>,
) -> ProjectAnalysis {
    let sources = lemmata_project::source_snapshot_with(p, &tree, read);
    let analysis = lemmata_project::analyze_with_sources(p, &tree, &sources);
    let files = lemmata_bib::bib_files_with_sources(p, &tree, &sources);
    let cites = lemmata_bib::entries(&p.root, p.trusted, &files);
    let pdf_current = lemmata_tex::up_to_date_with_tree(p, &tree);
    let loaded_packages = lemmata_project::loaded_packages(p);
    ProjectAnalysis {
        info: project_info_with_tree(p, tree),
        outline: analysis.outline,
        labels: analysis.labels,
        macro_text: analysis.macro_text,
        cites,
        pdf_current,
        loaded_packages,
    }
}

fn analysis_of_cached(shell: &Shell, p: &Project, tree: Vec<Entry>) -> ProjectAnalysis {
    let sources = lemmata_project::source_snapshot_with(p, &tree, |path| {
        let rel = path.strip_prefix(&p.root).unwrap_or(path);
        lemmata_env::fs::read_project_text(&p.root, p.trusted, rel, lemmata_env::fs::TEXT_LIMIT)
    });
    let analysis = lemmata_project::analyze_with_sources(p, &tree, &sources);
    let files = lemmata_bib::bib_files_with_sources(p, &tree, &sources);
    let cites = shell.cached_bib_entries(&p.root, p.trusted, &files);
    let pdf_current = lemmata_tex::up_to_date_with_tree(p, &tree);
    let loaded_packages = lemmata_project::loaded_packages(p);
    ProjectAnalysis {
        info: project_info_with_tree(p, tree),
        outline: analysis.outline,
        labels: analysis.labels,
        macro_text: analysis.macro_text,
        cites,
        pdf_current,
        loaded_packages,
    }
}

impl Shell {
    fn cached_bib_entries(
        &self,
        root: &Path,
        trusted: bool,
        files: &[String],
    ) -> Vec<lemmata_bib::Entry> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for rel in files {
            if !trusted
                && Path::new(rel).components().any(|c| {
                    !matches!(
                        c,
                        std::path::Component::Normal(_) | std::path::Component::CurDir
                    )
                })
            {
                continue;
            }
            let abs = root.join(rel);
            if !lemmata_env::fs::may_read(root, trusted, &abs) {
                continue;
            }
            let stat = std::fs::metadata(&abs)
                .ok()
                .filter(|m| m.is_file())
                .and_then(|m| Some((m.len(), m.modified().ok()?)));
            let cached = stat.and_then(|(len, mtime)| {
                self.bib_cache
                    .lock_safe()
                    .get(&abs)
                    .filter(|(cl, cm, _)| *cl == len && *cm == mtime)
                    .map(|(_, _, entries)| entries.clone())
            });
            let entries = match cached {
                Some(entries) => entries,
                None => {
                    let parsed = Arc::new(lemmata_bib::entries(
                        root,
                        trusted,
                        std::slice::from_ref(rel),
                    ));
                    if let Some((len, mtime)) = stat {
                        self.bib_cache
                            .lock_safe()
                            .insert(abs, (len, mtime, parsed.clone()));
                    }
                    parsed
                }
            };
            for e in entries.iter() {
                if seen.insert(e.key.clone()) {
                    out.push(e.clone());
                }
            }
        }
        out
    }

    pub fn analyze_project(&self) -> CmdResult<ProjectAnalysis> {
        let _ = self.sync_magic_engine();
        let p = project(self)?;
        let tree = lemmata_project::tree_all_with_trust(&p.root, &p.config.outdir, p.trusted);
        Ok(analysis_of_cached(self, &p, tree))
    }

    /// `trusted`: the user said the project may run programs (its latexmkrc, shell escape, git
    /// hooks). Without it nothing in the project gets to run code; see `Project::trusted`.
    pub fn open_project(
        &self,
        generation: u64,
        path: String,
        trusted: bool,
    ) -> CmdResult<ProjectAnalysis> {
        self.open_project_path(generation, Path::new(&path), trusted)
    }

    /// [`Shell::open_project`] for an exact OS path.
    pub fn open_project_path(
        &self,
        generation: u64,
        path: &Path,
        trusted: bool,
    ) -> CmdResult<ProjectAnalysis> {
        // Opening a project through a lossy name would open a different folder (F10).
        exact_path(path)?;
        self.generation
            .fetch_max(generation, std::sync::atomic::Ordering::Relaxed);
        // Before the lock: a running build holds it for its whole run. An open already
        // superseded leaves the newer project's build alone.
        if self.current_project() != generation {
            return Err("A newer project open superseded this one.".into());
        }
        cancel_running(self);
        let _opening = self.operation.blocking_write();
        if self.current_project() != generation {
            return Err("A newer project open superseded this one.".into());
        }
        lemmata_synctex::forget_all();
        let (project, tree) = Project::open_with_tree_all_trusted(path, trusted).map_err(err)?;
        let analysis = analysis_of(&project, tree);
        if self.current_project() != generation {
            return Err("A newer project open superseded this one.".into());
        }
        let sink = self.sink.clone();
        let watcher_sink: Sink = Arc::new(move |event| {
            sink(Event::Project(generation, Box::new(event)));
        });
        // Clear per-project caches so they do not grow unboundedly across project switches.
        self.written.lock_safe().clear();
        self.latin1.lock_safe().clear();
        self.bib_cache.lock_safe().clear();
        // Without a watcher the app still works; it just won't notice outside edits.
        let watcher = files::watch(
            watcher_sink,
            project.root.clone(),
            project.config.outdir.clone(),
            self.written.clone(),
        )
        .ok();
        // A cached tree is only safe while the watcher reports its changes (`F6`).
        let watching = watcher.is_some();
        *self.watcher.lock_safe() = watcher;
        {
            let mut slot = self.project.lock_safe();
            // Unwatch the old root first: reopening the same project would otherwise drop the
            // cache the new watcher just enabled (and leave it unwatched until the next open).
            if let Some(old) = slot.take() {
                lemmata_project::set_tree_watched(&old.root, false);
            }
            lemmata_project::set_tree_watched(&project.root, watching);
            *slot = Some(project);
        }
        Ok(analysis)
    }
}

/// Why the Git panel is off in a restricted project.
pub const NEEDS_TRUST_GIT: &str = "Git is off for this restricted project: a repository can bring hooks and filters that run programs. Trust the project in its settings to use Git here.";

/// Refuses a path whose last component the UI may only know in lossy form: a non-UTF-8
/// sibling that reads the same would be the file actually opened or deleted (F10).
fn exact_path(path: &Path) -> CmdResult<PathBuf> {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Some(shadow) = lemmata_env::fs::lossy_shadow(parent, name)
    {
        return Err(lemmata_env::fs::non_utf8_error(&shadow));
    }
    Ok(path.to_path_buf())
}

/// Opens a file or a web address with the system's program for it. From an AppImage it goes
/// through xdg-open with the user's environment: the plain opener would hand the AppImage's
/// libraries on to the PDF viewer or browser, which can then crash.
fn open_external(target: impl AsRef<std::ffi::OsStr>) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some() {
        let mut child = lemmata_env::host(&mut std::process::Command::new("xdg-open"))
            .arg(target.as_ref())
            .spawn()
            .map_err(|e| e.to_string())?;
        std::thread::spawn(move || child.wait());
        return Ok(());
    }
    open::that_detached(target).map_err(|e| e.to_string())
}

impl Shell {
    /// Opens a web page (the guide, a link in the PDF, a bug report) in the browser.
    pub fn open_url(&self, url: String) -> CmdResult<()> {
        // A mailto: link in a PDF opens the mail program; one with a query could attach files.
        let mail = url.starts_with("mailto:") && !url.contains('?');
        if !(url.starts_with("https://") || url.starts_with("http://") || mail) {
            return Err("Only web and email addresses can be opened.".into());
        }
        open_external(&url).map_err(|e| format!("Could not open {url}: {e}"))
    }

    /// Opens the project's PDF with the system's default viewer. The path comes from the project, never the page.
    pub fn open_pdf_externally(&self) -> CmdResult<()> {
        let p = project(self)?;
        let pdf = lemmata_tex::usable_pdf(&p)
            .ok_or("There is no PDF yet. Compile the document first.")?;
        open_external(&pdf).map_err(|e| format!("Could not open the PDF: {e}"))
    }

    /// Opens a file inside the project (e.g. the PDF of tracked changes) with the system's default
    /// program, for an exact OS path.
    pub fn open_project_file_path(&self, path: &Path) -> CmdResult<()> {
        let root = project(self)?.root;
        files::refuse_lossy(&root, path)?;
        let shown = lemmata_env::fs::display_escaped(path);
        let full =
            lemmata_project::canonical(path).map_err(|e| format!("Could not open {shown}: {e}"))?;
        // Only files of the open project, never an arbitrary path the page sends.
        if !full.starts_with(&root) || !full.is_file() {
            return Err(format!("{shown} is not a file of this project."));
        }
        open_external(&full).map_err(|e| format!("Could not open {shown}: {e}"))
    }

    /// The user trusted the open project, or took the trust back. The caller restarts texlab
    /// and rebuilds.
    pub fn set_trusted(&self, trusted: bool) {
        if let Some(p) = self.project.lock_safe().as_mut() {
            p.trusted = trusted;
        }
    }

    pub(crate) fn trusted(&self) -> bool {
        self.project.lock_safe().as_ref().is_some_and(|p| p.trusted)
    }

    pub fn project_info_cmd(&self) -> CmdResult<ProjectInfo> {
        let _ = self.sync_magic_engine();
        // Clone under the lock, but walk the tree after releasing it: a big project must not
        // block every other command (saves, builds) while its tree is read.
        let p = project(self)?;
        Ok(project_info(&p))
    }

    pub fn set_config(&self, config: Config) -> CmdResult<ProjectInfo> {
        let (p, old_outdir) = {
            let mut guard = self.project.lock_safe();
            let p = guard.as_mut().ok_or("No project is open.")?;
            if !lemmata_project::valid_outdir(&config.outdir) {
                return Err("The build folder must stay inside the project.".into());
            }
            if !lemmata_project::valid_outdir(&config.figures_dir) {
                return Err("The figures folder must stay inside the project.".into());
            }
            // Mutate and persist a clone first so a failed `save_config()` never mutates in-memory state (`BUG-044`).
            let mut candidate = p.clone();
            if let Some(main) = &config.main {
                let main_path = lemmata_project::tidy_main(Path::new(main));
                if !lemmata_project::main_inside(&candidate.root, &main_path) {
                    return Err(format!(
                        "The main file {main} does not exist inside the project."
                    ));
                }
                candidate.main = main_path;
            }
            candidate.config = config;
            candidate.save_config().map_err(err)?;
            let old_outdir = p.config.outdir.clone();
            *p = candidate;
            (p.clone(), old_outdir)
        };
        // lemmata.toml (or the main file) changed: the cached tree is stale (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        // The watcher's build-folder filter is fixed when it starts: after an outdir change it
        // would report artifacts in the new folder as outside edits (full rescan, buffer reloads).
        if p.config.outdir != old_outdir {
            let sink = self.sink.clone();
            let generation = self.current_project();
            let watcher_sink: Sink =
                Arc::new(move |event| sink(Event::Project(generation, Box::new(event))));
            let watcher = files::watch(
                watcher_sink,
                p.root.clone(),
                p.config.outdir.clone(),
                self.written.clone(),
            )
            .ok();
            lemmata_project::set_tree_watched(&p.root, watcher.is_some());
            *self.watcher.lock_safe() = watcher;
        }
        Ok(project_info(&p))
    }

    /// Re-evaluates `% !TeX program` under `BD-5` precedence (`lemmata.toml` > `% !TeX program` >
    /// `Engine::Pdflatex`). Returns `Some(new_engine)` and emits `Event::EngineChanged` if the
    /// open project's effective engine changed.
    pub fn sync_magic_engine(&self) -> Option<lemmata_project::Engine> {
        let changed = {
            let mut guard = self.project.lock_safe();
            let p = guard.as_mut()?;
            if lemmata_project::config_sets_key(&p.root, "engine") {
                return None;
            }
            let desired = lemmata_project::magic_engine(&p.main_abs())
                .unwrap_or(lemmata_project::Engine::Pdflatex);
            if p.config.engine != desired {
                p.config.engine = desired;
                Some(desired)
            } else {
                None
            }
        };
        if let Some(engine) = changed {
            self.emit_project(self.current_project(), Event::EngineChanged(engine));
        }
        changed
    }

    /// Resolves a `% !TeX root` directive chain starting from `path` (project-relative), returning
    /// the resolved project-relative root file if declared (`BD-5`).
    pub fn resolve_root_for(&self, path: &str) -> CmdResult<Option<String>> {
        Ok(self
            .resolve_root_for_path(Path::new(path))?
            .map(|r| r.display().into_owned()))
    }

    /// [`Shell::resolve_root_for`] for an exact project-relative path.
    pub fn resolve_root_for_path(
        &self,
        path: &Path,
    ) -> CmdResult<Option<lemmata_project::RelPath>> {
        let p = project(self)?;
        let rel = files::safe_rel_os(path)?;
        Ok(lemmata_project::resolve_root_for(&p.root, &rel)
            .and_then(lemmata_project::RelPath::parse))
    }
}

/// Resolves a project-relative path and refuses anything outside the project.
/// The open project, cloned so the lock is released before any slow work.
pub(crate) fn project(state: &Shell) -> CmdResult<Project> {
    state
        .project
        .lock_safe()
        .clone()
        .ok_or_else(|| "No project is open.".into())
}

fn resolve(state: &Shell, rel: &Path) -> CmdResult<PathBuf> {
    let guard = state.project.lock_safe();
    let root = &guard.as_ref().ok_or("No project is open.")?.root;
    Ok(root.join(files::safe_project_rel_os(root, rel)?))
}

/// The open project's root and trust, cloned so the lock is released before any file work.
fn project_root(state: &Shell) -> CmdResult<(PathBuf, bool)> {
    let guard = state.project.lock_safe();
    let p = guard.as_ref().ok_or("No project is open.")?;
    Ok((p.root.clone(), p.trusted))
}

impl Shell {
    pub fn read_text(&self, path: String) -> CmdResult<String> {
        self.read_text_path(Path::new(&path))
    }

    /// [`Shell::read_text`] for an exact project-relative path.
    pub fn read_text_path(&self, path: &Path) -> CmdResult<String> {
        // A data file of hundreds of megabytes would make the editor unusable, not editable.
        const MAX_TEXT: u64 = 32 * 1024 * 1024;
        let (root, trusted) = project_root(self)?;
        let rel = files::safe_project_rel_os(&root, path)?;
        let shown = lemmata_env::fs::display_escaped(path);
        // Same sandbox as the write path: in an untrusted project a link out of it is refused.
        let bytes = match lemmata_env::fs::read_project_bytes(&root, trusted, &rel, MAX_TEXT) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                return Err(format!(
                    "{shown} is larger than 32 MB, too large to edit here. Open it in another program."
                ));
            }
            Err(e) => return Err(format!("Could not open {shown}: {e}")),
        };
        let (text, latin1) = lemmata_env::fs::decode_text(bytes);
        if latin1 {
            self.latin1.lock_safe().insert(root.join(rel));
        }
        Ok(text)
    }
}

/// Starts the error of a save refused because the file changed on disk since Lemmata last read or wrote it.
const CONFLICT: &str = "conflict:";

impl Shell {
    /// `expected` is the hash of the text Lemmata last read or wrote. If the file
    /// on disk is different, another program changed it, and nothing is written.
    /// `root` is the project the text belongs to: a save that runs after another
    /// project opened still lands in its own.
    pub fn write_text(
        &self,
        root: &Path,
        path: String,
        content: String,
        expected: Option<u32>,
    ) -> CmdResult<()> {
        self.write_text_path(root, Path::new(&path), content, expected)
    }

    /// [`Shell::write_text`] for an exact project-relative path.
    pub fn write_text_path(
        &self,
        root: &Path,
        path: &Path,
        content: String,
        expected: Option<u32>,
    ) -> CmdResult<()> {
        let rel = files::safe_project_rel_os(root, path)?;
        let abs = root.join(&rel);
        // A save may create a file: no cached tree may outlive it (`F6`).
        lemmata_project::invalidate_tree(root);
        let shown = lemmata_env::fs::display_escaped(path);
        // Check trust/symlink boundaries BEFORE creating any parent directories so an untrusted
        // project cannot create folders outside itself through a symlinked directory.
        let trusted = self
            .project
            .lock_safe()
            .as_ref()
            .is_some_and(|p| p.trusted && p.root == root);
        lemmata_env::fs::may_write(root, trusted, &abs)
            .map_err(|e| format!("Could not save {shown}: {e}."))?;
        // A file that is in Windows-1252 (see `read_text`) stays in it.
        let disk_text = lemmata_env::fs::read_text(&abs).ok();
        // Check external edits AND external deletion before touching disk.
        if let Some(expected) = expected {
            match &disk_text {
                Some(disk) if files::content_hash(disk.as_bytes()) != expected => {
                    return Err(format!(
                        "{CONFLICT} {shown} was changed by another program."
                    ));
                }
                None => {
                    return Err(format!(
                        "{CONFLICT} {shown} was deleted or moved by another program."
                    ));
                }
                _ => {}
            }
        }
        // A file in a folder that doesn't exist yet (e.g. .lemmata/comments.json before the first build).
        if let Some(dir) = abs.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let latin1 = self.latin1.lock_safe().contains(&abs)
            && lemmata_env::fs::read(&abs).is_ok_and(|b| b.is_ascii());
        let bytes = if latin1 {
            lemmata_env::fs::encode_cp1252(&content).map_err(|c| {
                format!("Could not save {shown}: it is written in Windows-1252 (latin1), which has no {c:?}. Remove the character, or convert the file to UTF-8.")
            })?
        } else {
            lemmata_env::fs::encode_like_disk(&abs, &content)
                .map_err(|e| format!("Could not save {shown}: {e}."))?
        };
        let staged = lemmata_env::fs::stage(&abs, &bytes)
            .map_err(|e| format!("Could not save {shown}: {e}"))?;
        let written = staged
            .commit()
            .map_err(|e| format!("Could not save {shown}: {e}"))?;
        // From here on, an event for this exact content is our own doing.
        self.written
            .lock_safe()
            .insert(written, files::hash_bytes(&bytes));
        let is_open_main = self
            .project
            .lock_safe()
            .as_ref()
            .is_some_and(|p| p.root == root && (p.main_abs() == abs || p.main == rel));
        if is_open_main {
            let _ = self.sync_magic_engine();
        }
        Ok(())
    }
}

/// Cancels the running build and any waiting one; returns the new generation.
fn cancel_running(state: &Shell) -> u64 {
    let generation = state
        .build_generation
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        + 1;
    if let Some(tx) = state.cancel_build.lock_safe().take() {
        let _ = tx.send(());
    }
    generation
}

/// Evicts cached SyncTeX indexes after a build wrote a fresh PDF or became stale (`BD-12`).
fn forget_synctex_after_build(project: &Project, outcome: &Outcome) {
    if let Some(pdf) = outcome.pdf.as_deref() {
        lemmata_synctex::forget(pdf);
        if let Some(lg) = outcome.last_good_pdf.as_deref() {
            lemmata_synctex::forget(lg);
        }
    } else if outcome.pdf_freshness == lemmata_tex::PdfFreshness::Stale {
        lemmata_synctex::forget(&project.pdf_path());
    }
}

/// Stops any background precompiled-preamble builds under `root` and awaits their cleanup (`BUG-045`).
fn stop_background_blocking(root: &Path) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.block_on(lemmata_tex::stop_background_async(root));
    } else if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        rt.block_on(lemmata_tex::stop_background_async(root));
    } else {
        lemmata_tex::stop_background(root);
    }
}

impl Shell {
    pub async fn build(&self, force: bool) -> CmdResult<Outcome> {
        self.build_focus(force, None).await
    }

    /// Builds only the chapter `focus` (an `\include` name, as `include_only` takes it) when
    /// given and the project doesn't filter chapters itself: the app's builds while typing.
    /// `lemmata.toml` is not touched. Tectonic builds ignore `focus`.
    pub async fn build_focus(&self, force: bool, focus: Option<String>) -> CmdResult<Outcome> {
        let generation = cancel_running(self);
        // Wait for the cancelled build to kill latexmk and its children before starting another in the same folder.
        let _running = self.build_lock.lock().await;
        // Reachable by Stop before the check below: a Stop between the two still cancels.
        let (tx, rx) = oneshot::channel();
        *self.cancel_build.lock_safe() = Some(tx);
        // A newer build or Stop came while this one waited: don't run it at all.
        if self
            .build_generation
            .load(std::sync::atomic::Ordering::SeqCst)
            != generation
        {
            return Ok(Outcome {
                status: lemmata_tex::Status::Cancelled,
                duration_ms: 0,
                pdf: None,
                pdf_freshness: lemmata_tex::PdfFreshness::None,
                last_good_pdf: None,
                last_good_synctex: None,
                diagnostics: Vec::new(),
                latexmk_failed: false,
                profile: Default::default(),
            });
        }
        let _ = self.sync_magic_engine();
        let project = self
            .project
            .lock_safe()
            .clone()
            .ok_or("No project is open.")?;
        // `lemmata-tex` captures `had_shell_escape` BEFORE calling `restrict()`, so untrusted
        // projects still never get shell escape while still reporting why it was disabled (`BD-6`).
        let known = self.detection.lock_safe().clone();
        let detection = match known {
            Some(d) => d,
            None => first_or_fresh_detection(self, false),
        };
        // Tectonic when chosen, or as the fallback on a machine without TeX (no latexmk and no
        // matching TeX engine binary).
        let has_engine = detection.tool(project.config.engine.binary()).is_some();
        if project.config.engine == lemmata_project::Engine::Tectonic
            || (detection.tool("latexmk").is_none() && !has_engine && detection.tectonic.is_some())
        {
            let exe = detection.tectonic.as_deref().ok_or(
            "Tectonic is not installed. Install it from the start screen, or choose another compiler in the project settings.",
        )?;
            self.emit_project(self.current_project(), Event::BuildStarted);
            let outcome = lemmata_tex::tectonic::build(&project, exe, rx, force, &|n| {
                self.emit_project(
                    self.current_project(),
                    Event::BuildProgress(tectonic::fetch_message(n)),
                );
            })
            .await
            .map_err(err)?;
            forget_synctex_after_build(&project, &outcome);
            return Ok(outcome);
        }
        let latexmk = match detection.tool("latexmk") {
            Some(p) => p,
            None if has_engine => Path::new(""),
            None => return Err("latexmk was not found. Install TeX Live first.".into()),
        };

        self.emit_project(self.current_project(), Event::BuildStarted);
        let opts = BuildOptions {
            latexmk,
            bin_dir: detection.bin_dir.as_deref(),
            installer: Some(detection.installer(lemmata_tex::os::detect().family)),
            miktex: matches!(
                detection.distribution,
                lemmata_tex::Distribution::Miktex { .. }
            ),
            perl_dir: detection.tool("perl").and_then(|p| p.parent()),
        };
        let skip_latexmk = self.latexmk_broken.load(Ordering::Relaxed) || !latexmk.is_file();
        let mut project = project;
        if let Some(chapter) = focus
            && project.config.include_only.is_empty()
        {
            project.config.include_only = vec![chapter];
        }
        let sink = Arc::clone(&self.sink);
        let generation = self.current_project();
        let outcome =
            lemmata_tex::build_with_early(&project, &opts, rx, skip_latexmk, force, move |pdf| {
                sink(Event::Project(generation, Box::new(Event::EarlyPdf(pdf))))
            })
            .await
            .map_err(err)?;
        forget_synctex_after_build(&project, &outcome);
        if outcome.latexmk_failed {
            self.latexmk_broken.store(true, Ordering::Relaxed);
        }
        Ok(outcome)
    }

    /// "Clear cached files": removes aux files and logs so the next build starts clean.
    pub fn clean_build(&self) -> CmdResult<usize> {
        cancel_running(self);
        // Wait for any cancelled build to finish and exit before touching build files (`BUG-045`).
        let _running = self.build_lock.blocking_lock();
        let p = project(self)?;
        stop_background_blocking(&p.root);
        lemmata_synctex::forget(&p.pdf_path());
        lemmata_synctex::forget(&lemmata_tex::last_good_pdf_path(&p));
        lemmata_tex::clean(&p).map_err(err)
    }

    pub fn read_pdf(&self) -> CmdResult<Vec<u8>> {
        let pdf = {
            let guard = self.project.lock_safe();
            let p = guard.as_ref().ok_or("No project is open.")?;
            lemmata_tex::usable_pdf(p)
                .ok_or_else(|| "No PDF yet. Build the project first.".to_string())?
        };
        let bytes = lemmata_env::fs::read(&pdf)
            .map_err(|_| "No PDF yet. Build the project first.".to_string())?;
        Ok(bytes)
    }

    /// True when the open project's PDF is up to date, so opening it needn't build.
    pub fn pdf_is_current(&self) -> CmdResult<bool> {
        // The build's own check: compared with when the last good build began, so an edit saved while it ran isn't taken as built.
        let project = self
            .project
            .lock_safe()
            .clone()
            .ok_or("No project is open.")?;
        let r = lemmata_tex::up_to_date(&project);
        Ok(r)
    }
}

fn synctex_and_pdf(state: &Shell) -> CmdResult<(PathBuf, PathBuf, PathBuf, PathBuf)> {
    let synctex = state
        .detection
        .lock_safe()
        .as_ref()
        .and_then(|d| d.tool("synctex").map(Path::to_path_buf))
        // The .synctex.gz is read in process; the program is only a fallback when that fails.
        .unwrap_or_else(|| PathBuf::from("synctex"));
    let guard = state.project.lock_safe();
    let p = guard.as_ref().ok_or("No project is open.")?;
    let pdf = lemmata_tex::usable_pdf(p).unwrap_or_else(|| p.pdf_path());
    Ok((synctex, pdf, p.root.clone(), p.outdir_abs()))
}

/// Whether `f` is an editable project source file (inside `root`, outside `outdir`, and not a
/// `.sty`/`.cls` macro wrapper or generated TeX artifact) for inverse SyncTeX escaping (`BD-11`).
fn is_inside_project(f: &Path, root: &Path, outdir_abs: &Path) -> bool {
    let file = lemmata_project::canonical(f).unwrap_or_else(|_| f.to_path_buf());
    if !file.starts_with(root) {
        return false;
    }
    if outdir_abs != root && file.starts_with(outdir_abs) {
        return false;
    }
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    !matches!(
        ext.as_deref(),
        Some(
            "sty"
                | "cls"
                | "aux"
                | "toc"
                | "bbl"
                | "out"
                | "nav"
                | "snm"
                | "vrb"
                | "lof"
                | "lot"
                | "bcf"
                | "idx"
                | "ind"
                | "glo"
                | "gls"
                | "acn"
                | "acr"
        )
    )
}

impl Shell {
    pub fn synctex_forward(
        &self,
        path: String,
        line: u32,
        column: u32,
    ) -> CmdResult<Vec<lemmata_synctex::PdfBox>> {
        self.synctex_forward_path(Path::new(&path), line, column)
    }

    /// [`Shell::synctex_forward`] for an exact project-relative path.
    pub fn synctex_forward_path(
        &self,
        path: &Path,
        line: u32,
        column: u32,
    ) -> CmdResult<Vec<lemmata_synctex::PdfBox>> {
        self.synctex_forward_hint_path(path, line, column, lemmata_synctex::ForwardHint::default())
    }

    pub fn synctex_forward_hint(
        &self,
        path: String,
        line: u32,
        column: u32,
        hint: lemmata_synctex::ForwardHint,
    ) -> CmdResult<Vec<lemmata_synctex::PdfBox>> {
        self.synctex_forward_hint_path(Path::new(&path), line, column, hint)
    }

    /// [`Shell::synctex_forward_hint`] for an exact project-relative path.
    pub fn synctex_forward_hint_path(
        &self,
        path: &Path,
        line: u32,
        column: u32,
        hint: lemmata_synctex::ForwardHint,
    ) -> CmdResult<Vec<lemmata_synctex::PdfBox>> {
        let (synctex, pdf, root, _) = synctex_and_pdf(self)?;
        let abs = resolve(self, path)?;
        lemmata_synctex::forward_with_hint(&synctex, &pdf, &root, &abs, line, column, hint)
            .map_err(err)
    }
}

#[derive(Serialize)]
pub struct SourceHit {
    /// Relative to the project root, or absolute when the source is outside it.
    pub path: String,
    pub line: u32,
    pub inside_project: bool,
}

impl Shell {
    pub fn synctex_backward(&self, page: u32, x: f64, y: f64) -> CmdResult<Option<SourceHit>> {
        let (synctex, pdf, root, outdir_abs) = synctex_and_pdf(self)?;
        let Some(loc) =
            lemmata_synctex::backward_preferring(&synctex, &pdf, &root, page, x, y, |f| {
                is_inside_project(f, &root, &outdir_abs)
            })
            .map_err(err)?
        else {
            return Ok(None);
        };
        // Plain form, like the project root: with `\\?\` it would never be inside the project on Windows.
        let file = lemmata_project::canonical(&loc.file).unwrap_or(loc.file);
        let rel = file.strip_prefix(&root).ok();
        // A jump to a file whose name isn't UTF-8 has no exact tab path: refuse
        // loudly instead of opening the file its lossy name points at (F10).
        let Some(shown) = rel.unwrap_or(&file).to_str() else {
            return Err(lemmata_env::fs::non_utf8_error(&file));
        };
        let path = if cfg!(windows) {
            shown.replace('\\', "/")
        } else {
            shown.to_string()
        };
        Ok(Some(SourceHit {
            path,
            line: loc.line,
            inside_project: rel.is_some(),
        }))
    }
}

fn templates_dir(state: &Shell) -> CmdResult<PathBuf> {
    Ok(state.dirs.resources.join("templates"))
}

/// Templates the user saved from their own projects.
fn user_templates_dir(state: &Shell) -> CmdResult<PathBuf> {
    Ok(state.dirs.data.join("templates"))
}

/// The template collection's templates, kept so they work offline once seen.
fn online_templates_dir(state: &Shell) -> CmdResult<PathBuf> {
    Ok(state.dirs.cache.join("templates"))
}

impl Shell {
    pub fn list_templates(&self) -> CmdResult<Vec<projects::Template>> {
        Ok(projects::list_all(
            &templates_dir(self)?,
            &online_templates_dir(self)?,
            &user_templates_dir(self)?,
        ))
    }

    /// Brings the template collection's templates up to date; list_templates then includes them.
    pub async fn refresh_templates(&self) -> CmdResult<usize> {
        let base = self
            .templates_base
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        online_templates::refresh_from(&online_templates_dir(self)?, base.as_deref()).await
    }

    /// Fetches the template collection from `base` (a folder URL) instead of GitHub. Per shell,
    /// so tests can stay off the network without `set_var`, which races between threads.
    pub fn set_templates_base(&self, base: impl Into<String>) {
        *self
            .templates_base
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(base.into());
    }

    /// Saves a project (the open one, or one from the library) as a template for new projects,
    /// reusing its cached page-1 thumbnail as `.lemmata-preview.png` when available (`OV-9`).
    pub fn save_as_template(
        &self,
        path: String,
        name: String,
        description: String,
    ) -> CmdResult<String> {
        self.save_as_template_with_preview(path, name, description, None)
    }

    /// [`Shell::save_as_template`] for an exact project path.
    pub fn save_as_template_path(
        &self,
        path: &Path,
        name: String,
        description: String,
    ) -> CmdResult<String> {
        self.save_as_template_with_preview_path(path, name, description, None)
    }

    /// Like [`Shell::save_as_template`], optionally writing explicit PNG preview bytes to
    /// `.lemmata-preview.png` (or falling back to the project's cached thumbnail PNG if `None`).
    pub fn save_as_template_with_preview(
        &self,
        path: String,
        name: String,
        description: String,
        preview_png: Option<Vec<u8>>,
    ) -> CmdResult<String> {
        self.save_as_template_with_preview_path(Path::new(&path), name, description, preview_png)
    }

    /// [`Shell::save_as_template_with_preview`] for an exact project path.
    pub fn save_as_template_with_preview_path(
        &self,
        path: &Path,
        name: String,
        description: String,
        preview_png: Option<Vec<u8>>,
    ) -> CmdResult<String> {
        let p = Project::open(path).map_err(err)?;
        let trusted = self
            .project
            .lock_safe()
            .as_ref()
            .is_some_and(|open| open.trusted && open.root == p.root);
        let preview = match preview_png {
            Some(bytes) if !bytes.is_empty() => Some(bytes),
            _ => existing_thumbnail_bytes(self, &p.root),
        };
        projects::save_as_template_with_preview(
            &user_templates_dir(self)?,
            &p.root,
            &p.config.outdir,
            trusted,
            &name,
            &description,
            preview.as_deref(),
        )
    }

    pub fn delete_template(&self, id: String) -> CmdResult<()> {
        projects::delete_user_template(&user_templates_dir(self)?, &id)
    }

    pub fn create_project(
        &self,
        template: String,
        parent: String,
        name: String,
    ) -> CmdResult<PathBuf> {
        self.create_project_path(template, Path::new(&parent), name)
    }

    /// [`Shell::create_project`] for an exact parent folder.
    pub fn create_project_path(
        &self,
        template: String,
        parent: &Path,
        name: String,
    ) -> CmdResult<PathBuf> {
        let dir = projects::create_from_template(
            &templates_dir(self)?,
            &online_templates_dir(self)?,
            &user_templates_dir(self)?,
            &template,
            parent,
            &name,
        )?;
        // Only Tectonic can build here, so the project should say so.
        let detection = match self.detection.lock_safe().clone() {
            Some(d) => d,
            None => first_or_fresh_detection(self, false),
        };
        if !detection.tex_ready && detection.tectonic.is_some() {
            projects::use_tectonic(&dir)?;
        }
        Ok(dir)
    }

    /// Starts a folder that has no main document: writes a minimal main.tex, never over an existing one.
    pub fn create_main(&self, dir: String) -> CmdResult<()> {
        self.create_main_path(Path::new(&dir))
    }

    /// [`Shell::create_main`] for an exact folder.
    pub fn create_main_path(&self, dir: &Path) -> CmdResult<()> {
        if !dir.is_dir() {
            return Err(format!("{} is not a folder.", dir.display()));
        }
        let main = dir.join("main.tex");
        // The folder gains a file: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(dir);
        std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&main)
        .and_then(|mut f| {
            std::io::Write::write_all(
                &mut f,
                b"\\documentclass{article}\n\n\\begin{document}\n\nStart writing here.\n\n\\end{document}\n",
            )
        })
        .map_err(|e| format!("Could not create {}: {e}", main.display()))
    }

    /// The example document, created in Lemmata's data folder on first use.
    pub fn create_example(&self) -> CmdResult<PathBuf> {
        let dir = self.dirs.data.join(projects::EXAMPLE);
        projects::ensure_example(&templates_dir(self)?, &dir)
    }

    /// Stops the build in progress, if any.
    pub fn stop_build(&self) {
        cancel_running(self);
    }

    /// The full TeX log of the last build, for the "Raw log" view.
    pub fn read_log(&self) -> CmdResult<String> {
        let path = self
            .project
            .lock_safe()
            .as_ref()
            .map(|p| p.log_path())
            .ok_or("No project is open.")?;
        // One selectable label lays out the whole text: a long log keeps its first and last 512 KiB.
        let log = lemmata_tex::build::read_capped(&path, 1 << 20);
        if log.is_empty() {
            return Err("There's no log yet. Build the project first.".into());
        }
        Ok(String::from_utf8_lossy(&log).into_owned())
    }

    /// Copies files chosen by the user into a project folder (`folder` is
    /// project-relative; empty for the root). Returns the new relative paths.
    pub fn add_files(&self, paths: Vec<String>, folder: String) -> CmdResult<Vec<String>> {
        let exact: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        self.add_files_paths(&exact, Path::new(&folder))?
            .into_iter()
            .map(|r| match r.to_str() {
                Some(text) => Ok(text.to_owned()),
                None => Err(lemmata_env::fs::non_utf8_error(r.as_path())),
            })
            .collect()
    }

    /// [`Shell::add_files`] for exact paths: the sources may be non-UTF-8, and the added
    /// project-relative paths come back exact.
    pub fn add_files_paths(
        &self,
        paths: &[PathBuf],
        folder: &Path,
    ) -> CmdResult<Vec<lemmata_project::RelPath>> {
        let p = project(self)?;
        let rel = if folder.as_os_str().is_empty() {
            PathBuf::new()
        } else {
            files::safe_project_rel_os(&p.root, folder)?
        };
        let dest_dir = p.root.join(&rel);
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        // Check symlink/trust boundaries before creating destination directories or copying.
        for src in paths {
            let name = src.file_name().ok_or("Not a file.")?;
            let dest = dest_dir.join(name);
            lemmata_env::fs::may_write(&p.root, p.trusted, &dest).map_err(|e| {
                format!(
                    "Could not add {}: {e}.",
                    lemmata_env::fs::display_escaped(Path::new(name))
                )
            })?;
            if dest.exists() {
                return Err(format!(
                    "{} already exists in the project.",
                    lemmata_env::fs::display_escaped(Path::new(name))
                ));
            }
        }
        std::fs::create_dir_all(&dest_dir).map_err(err)?;
        let mut added = Vec::new();
        for src in paths {
            let name = src.file_name().ok_or("Not a file.")?;
            let dest = dest_dir.join(name);
            lemmata_env::fs::copy(src, &dest).map_err(|e| {
                format!(
                    "Could not copy {}: {e}",
                    lemmata_env::fs::display_escaped(src)
                )
            })?;
            let added_rel = dest.strip_prefix(&p.root).unwrap_or(&dest);
            added.push(lemmata_project::RelPath::parse(added_rel).ok_or_else(|| {
                format!(
                    "{} isn't a path inside the project.",
                    lemmata_env::fs::display_escaped(added_rel)
                )
            })?);
        }
        Ok(added)
    }

    pub fn import_overleaf_zip(
        &self,
        zip: String,
        parent: String,
        name: String,
    ) -> CmdResult<Vec<PathBuf>> {
        self.import_overleaf_zip_paths(Path::new(&zip), Path::new(&parent), name)
    }

    /// [`Shell::import_overleaf_zip`] for exact paths.
    pub fn import_overleaf_zip_paths(
        &self,
        zip: &Path,
        parent: &Path,
        name: String,
    ) -> CmdResult<Vec<PathBuf>> {
        projects::import_zip(zip, parent, &name)
    }

    pub fn inspect_zip(&self, zip: String) -> CmdResult<projects::ZipInfo> {
        self.inspect_zip_path(Path::new(&zip))
    }

    /// [`Shell::inspect_zip`] for an exact path.
    pub fn inspect_zip_path(&self, zip: &Path) -> CmdResult<projects::ZipInfo> {
        projects::inspect_zip(zip)
    }
}

fn thumbnail_key(canonical_root: &str) -> String {
    use std::fmt::Write;
    let digest = ring::digest::digest(&ring::digest::SHA256, canonical_root.as_bytes());
    let mut out = String::with_capacity(digest.as_ref().len() * 2);
    for b in digest.as_ref() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn thumbnail_file_for(state: &Shell, root: &Path) -> CmdResult<PathBuf> {
    // The library asks with the path as it was opened, the project saves with its canonical root:
    // on Windows a short name (RUNNER~1) or another case would otherwise miss the thumbnail.
    let root = lemmata_project::canonical(root).unwrap_or_else(|_| root.to_path_buf());
    // A lossy key would let one project show (or overwrite) another's thumbnail.
    let exact = root
        .to_str()
        .ok_or_else(|| lemmata_env::fs::non_utf8_error(&root))?;
    Ok(state
        .dirs
        .cache
        .join("thumbnails")
        .join(format!("{}.png", thumbnail_key(exact))))
}

fn thumbnail_path(state: &Shell, root: &Path) -> CmdResult<PathBuf> {
    let path = thumbnail_file_for(state, root)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(err)?;
    }
    Ok(path)
}

fn existing_thumbnail_bytes(state: &Shell, root: &Path) -> Option<Vec<u8>> {
    let path = thumbnail_file_for(state, root).ok()?;
    lemmata_env::fs::read(path).ok().filter(|b| !b.is_empty())
}

impl Shell {
    /// [`Shell::save_thumbnail_path`] for an exact project root.
    pub fn save_thumbnail_path(&self, root: &Path, png: &[u8]) -> CmdResult<()> {
        // Atomic: a crash mid-write must not leave a truncated PNG shown as a broken preview.
        lemmata_env::fs::write_atomic(&thumbnail_path(self, root)?, png)
            .map(|_| ())
            .map_err(err)
    }

    /// Kept for the library screen, whose project list (`recent.json`) is still text-keyed:
    /// the root arrives as the UTF-8 string it was stored as. Prefer
    /// [`Shell::save_thumbnail_path`] / [`Shell::load_thumbnail_path`] with a real path.
    pub fn load_thumbnail(&self, root: String) -> CmdResult<Vec<u8>> {
        self.load_thumbnail_path(Path::new(&root))
    }

    /// [`Shell::load_thumbnail`] for an exact project root.
    pub fn load_thumbnail_path(&self, root: &Path) -> CmdResult<Vec<u8>> {
        let bytes = lemmata_env::fs::read(thumbnail_path(self, root)?)
            .map_err(|_| "No thumbnail yet.".to_string())?;
        Ok(bytes)
    }

    /// Moves a whole project folder to the system trash, from the library.
    pub fn trash_project(&self, path: String) -> CmdResult<()> {
        self.trash_project_path(Path::new(&path))
    }

    /// [`Shell::trash_project`] for an exact project path.
    pub fn trash_project_path(&self, path: &Path) -> CmdResult<()> {
        // Deleting through a lossy name could delete a different project (F10).
        exact_path(path)?;
        let dir = projects::deletable_project(path, self.dirs.home.as_deref())?;
        let is_open = || {
            self.project
                .lock_safe()
                .as_ref()
                .is_some_and(|p| p.root == dir)
        };
        if is_open() {
            cancel_running(self);
        }
        // Wait for any in-flight build to exit and release file handles (`BUG-045`).
        let build_guard = self.build_lock.blocking_lock();
        if is_open() {
            cancel_running(self);
            *self.watcher.lock_safe() = None;
            if let Some(p) = self.project.lock_safe().take() {
                // No watcher any more: drop the cached tree with the project (`F6`).
                lemmata_project::set_tree_watched(&p.root, false);
            }
            lemmata_synctex::forget_all();
            // texlab works in the folder. The app stops it on closing only once it has started,
            // so one still starting when the project closed runs on; dropping it kills it, and a
            // start still under way finds the project gone (see lsp_start) and drops its own.
            drop(self.lsp.blocking_lock().take());
        }
        drop(build_guard);
        // A precompiled preamble may still be in the making there, open or not.
        stop_background_blocking(&dir);
        // Its thumbnail's name comes from the folder, which is gone afterwards.
        let thumb = thumbnail_path(self, path);
        // Windows refuses while a process still has a file in the folder open: the language server
        // was only just told to quit, and virus scanners and the indexer open new files for a moment.
        // About two seconds in all: this runs on an app thread, and the UI can retry.
        let mut tries = 0;
        while let Err(e) = trash::delete(&dir) {
            tries += 1;
            if tries == 20 {
                return Err(format!(
                    "Could not move {} to the trash: {e}. Close any program using it and try again.",
                    dir.display()
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if let Ok(thumb) = thumb {
            let _ = std::fs::remove_file(thumb);
        }
        Ok(())
    }

    /// Adds `\usepackage{name}` to the main file's preamble, after the last
    /// \usepackage (or after \documentclass).
    pub fn add_package(&self, package: String) -> CmdResult<()> {
        self.add_package_with(package, |p| {
            lemmata_env::fs::read_text(p.main_abs()).map_err(err)
        })
    }

    fn add_package_with(
        &self,
        package: String,
        read: impl FnOnce(&lemmata_project::Project) -> CmdResult<String>,
    ) -> CmdResult<()> {
        if package.is_empty()
            || !package
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err("Not a package name.".into());
        }
        let p = project(self)?;
        let text = read(&p)?;
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let lines: Vec<&str> = text.lines().collect();
        let begin = lines
            .iter()
            .position(|l| lemmata_project::strip_comment(l).contains("\\begin{document}"))
            .unwrap_or(lines.len());
        let preamble = &lines[..begin];
        let (start, cmd) = preamble
            .iter()
            .rposition(|l| {
                lemmata_project::strip_comment(l)
                    .trim_start()
                    .starts_with("\\usepackage")
            })
            .map(|i| (i, "\\usepackage"))
            .or_else(|| {
                preamble
                    .iter()
                    .position(|l| lemmata_project::strip_comment(l).contains("\\documentclass"))
                    .map(|i| (i, "\\documentclass"))
            })
            .ok_or("The main file has no \\documentclass.")?;
        let after = command_end_line(preamble, start, cmd);
        let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        out.insert(after + 1, format!("\\usepackage{{{package}}}"));
        let mut joined = out.join(eol);
        if text.ends_with('\n') {
            joined.push_str(eol);
        }
        self.write_text(
            &p.root,
            rel_string(&p.main),
            joined,
            Some(files::content_hash(text.as_bytes())),
        )
    }
}

/// Finds the line index where `cmd`'s required `{...}` argument ends (starting at `start`,
/// stepping past any optional multi-line `[...]` option list and comments, `BUG-130`).
fn command_end_line(lines: &[&str], start: usize, cmd: &str) -> usize {
    enum Phase {
        BeforeOptOrArg,
        InOpt(usize),
        BeforeArg,
        InArg(usize),
    }
    let mut phase = Phase::BeforeOptOrArg;
    for (idx, raw) in lines.iter().enumerate().skip(start) {
        let code = lemmata_project::strip_comment(raw);
        let slice = if idx == start {
            let Some(pos) = code.rfind(cmd) else {
                return start;
            };
            let rest = &code[pos + cmd.len()..];
            rest.strip_prefix('*').unwrap_or(rest)
        } else {
            code
        };
        let mut escaped = false;
        for ch in slice.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            match phase {
                Phase::BeforeOptOrArg => {
                    if ch.is_whitespace() {
                        continue;
                    }
                    if ch == '[' {
                        phase = Phase::InOpt(1);
                    } else if ch == '{' {
                        phase = Phase::InArg(1);
                    } else {
                        return start;
                    }
                }
                Phase::InOpt(depth) => {
                    if ch == '[' {
                        phase = Phase::InOpt(depth + 1);
                    } else if ch == ']' {
                        if depth == 1 {
                            phase = Phase::BeforeArg;
                        } else {
                            phase = Phase::InOpt(depth - 1);
                        }
                    }
                }
                Phase::BeforeArg => {
                    if ch.is_whitespace() {
                        continue;
                    }
                    if ch == '{' {
                        phase = Phase::InArg(1);
                    } else {
                        return start;
                    }
                }
                Phase::InArg(depth) => {
                    if ch == '{' {
                        phase = Phase::InArg(depth + 1);
                    } else if ch == '}' {
                        if depth == 1 {
                            return idx;
                        } else {
                            phase = Phase::InArg(depth - 1);
                        }
                    }
                }
            }
        }
    }
    start
}

impl Shell {
    pub fn outline(&self) -> CmdResult<lemmata_project::Outline> {
        Ok(lemmata_project::outline(&project(self)?))
    }

    pub fn labels(&self) -> CmdResult<Vec<lemmata_project::extras::Label>> {
        Ok(lemmata_project::extras::labels(&project(self)?))
    }

    pub fn word_count(&self) -> CmdResult<lemmata_project::extras::Counts> {
        Ok(lemmata_project::extras::counts(&project(self)?))
    }

    pub fn package_names(&self) -> Vec<String> {
        lemmata_pkgmap::package_names().to_vec()
    }

    /// Starts (or restarts) texlab for the open project. Returns the server's
    /// generation, which tags every `lsp-message` event it sends.
    pub async fn lsp_start(&self) -> CmdResult<u64> {
        let project = self.current_project();
        let root = self
            .project
            .lock_safe()
            .as_ref()
            .map(|p| p.root.clone())
            .ok_or("No project is open.")?;
        let bin = self
            .detection
            .lock_safe()
            .as_ref()
            .and_then(|d| d.bin_dir.clone());
        let trusted = self.trusted();
        let generation = self
            .lsp_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        // Take the server and release the lock before waiting for it to die: stopping texlab
        // must not block `lsp_send` or `lsp_stop`.
        let old = self.lsp.lock().await.take();
        if let Some(old) = old {
            old.stop().await;
        }
        if self.current_project() != project {
            return Err("The project was closed.".into());
        }
        let sink = self.sink.clone();
        let lsp_sink: Sink = Arc::new(move |event| {
            sink(Event::Project(project, Box::new(event)));
        });
        let server = lsp::start(
            lsp_sink,
            &root,
            &self.dirs.data,
            bin.as_deref(),
            trusted,
            generation,
        )
        .await?;
        // Checked under the slot's lock, which trash_project takes after clearing the project:
        // either this sees the project gone, or trash_project finds the server and drops it.
        let mut slot = self.lsp.lock().await;
        let still_open = self
            .project
            .lock_safe()
            .as_ref()
            .is_some_and(|p| p.root == root);
        if self.current_project() != project || !still_open {
            drop(server);
            return Err("The project was closed.".into());
        }
        // A start made after this one (the trust answer changed) has the say, not the last to finish.
        if self
            .lsp_generation
            .load(std::sync::atomic::Ordering::SeqCst)
            != generation
        {
            drop(server);
            return Err(LSP_SUPERSEDED.into());
        }
        *slot = Some(server);
        Ok(generation)
    }

    /// Stops texlab when its project closes, unless a newer one has started since.
    pub async fn lsp_stop(&self, generation: u64) -> CmdResult<()> {
        let mut slot = self.lsp.lock().await;
        if slot.as_ref().is_some_and(|s| s.generation == generation)
            && let Some(server) = slot.take()
        {
            server.stop().await;
        }
        Ok(())
    }

    pub async fn lsp_send(&self, generation: u64, body: String) -> CmdResult<()> {
        let slot = self.lsp.lock().await;
        match slot.as_ref() {
            Some(server) if server.generation == generation => server.send(&body).await,
            _ => Err("The language server was restarted.".into()),
        }
    }
}

/// Closed allowlist of helper tools Lemmata can offer to install or configure in a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolInstall {
    Perl,
    MiktexAutoInstall,
    MiktexUpdateDb,
    Pygments,
}

impl ToolInstall {
    /// The fixed shell command for this tool, resolved purely in Rust.
    pub const fn command(self) -> &'static str {
        match self {
            Self::Perl => "winget install StrawberryPerl.StrawberryPerl",
            Self::MiktexAutoInstall => "initexmf --set-config-value [MPM]AutoInstall=1",
            Self::MiktexUpdateDb => "miktex packages update-package-database",
            Self::Pygments => "pip install Pygments",
        }
    }

    /// Maps one of Lemmata's known diagnostic `fix.command` strings back to its allowlisted tool.
    pub fn from_command(cmd: &str) -> Option<Self> {
        match cmd.trim() {
            "winget install StrawberryPerl.StrawberryPerl" => Some(Self::Perl),
            "initexmf --set-config-value [MPM]AutoInstall=1" => Some(Self::MiktexAutoInstall),
            "miktex packages update-package-database" => Some(Self::MiktexUpdateDb),
            "pip install Pygments" => Some(Self::Pygments),
            _ => None,
        }
    }
}

/// What to install in a terminal. The command itself is always built here
/// from Lemmata's own data, never taken as an arbitrary string from callers.
#[derive(serde::Deserialize)]
#[serde(tag = "what", rename_all = "lowercase")]
pub enum InstallRequest {
    /// The onboarding command for a platform ("recommended" or "full").
    Tex { platform: String, full: bool },
    /// The package providing a missing file, e.g. `pgfplots.sty`.
    Package { file: String },
    /// One of Lemmata's allowlisted helper tool commands (Perl, MiKTeX, Pygments).
    Tool(ToolInstall),
}

impl Shell {
    pub fn open_install_terminal(&self, request: InstallRequest) -> CmdResult<()> {
        let command = match request {
            InstallRequest::Tool(tool) => tool.command().to_string(),
            InstallRequest::Tex { platform, full } => {
                let all = lemmata_tex::os::all_instructions();
                let i = all.get(&platform).ok_or("Unknown platform.")?;
                let cmd = if full { &i.full } else { &i.recommended };
                if cmd.starts_with("Install ") {
                    return Err(
                        "There's no single command for this platform. Follow the link instead."
                            .into(),
                    );
                }
                cmd.clone()
            }
            InstallRequest::Package { file } => {
                let detection = self
                    .detection
                    .lock_safe()
                    .clone()
                    .ok_or("TeX hasn't been detected yet.")?;
                let installer = detection.installer(lemmata_tex::os::detect().family);
                lemmata_pkgmap::fix_for(&file, installer)
                    .and_then(|f| f.command)
                    .ok_or_else(|| format!("No install command is known for {file}."))?
            }
        };
        terminal::open_with_command(&command)
    }
}

#[cfg(test)]
mod tests {
    /// A latin1 document opens, and its saves stay latin1: no false conflict, no re-encoding.
    #[test]
    fn a_windows_1252_file_reads_and_saves_as_it_is() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path();
        std::fs::write(
            root.join("main.tex"),
            b"\\documentclass{article}\n% Gr\xfc\xdfe \x80\n",
        )
        .unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let dirs = crate::Dirs {
            resources: data.path().into(),
            data: data.path().into(),
            cache: data.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        let text = shell.read_text("main.tex".into()).unwrap();
        assert!(text.contains("Grüße €"), "{text}");
        let expected = Some(crate::files::content_hash(text.as_bytes()));
        shell
            .write_text(root, "main.tex".into(), format!("{text}% Ä\n"), expected)
            .unwrap();
        let bytes = std::fs::read(root.join("main.tex")).unwrap();
        assert!(bytes.ends_with(b"% \xc4\n"), "{bytes:?}");
        assert!(
            bytes.windows(2).any(|w| w == b"\xfc\xdf"),
            "the rest stays as it was"
        );
        let text = shell.read_text("main.tex".into()).unwrap();
        let e = shell
            .write_text(
                root,
                "main.tex".into(),
                format!("{text}🙂"),
                Some(crate::files::content_hash(text.as_bytes())),
            )
            .unwrap_err();
        assert!(e.contains("Windows-1252"), "{e}");
    }

    /// A link in an untrusted project that points out of it is not read, like the write path.
    #[cfg(unix)]
    #[test]
    fn untrusted_read_text_refuses_external_symlink() {
        let d = crate::test_support::tempdir().unwrap();
        let outside = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let secret = outside.path().join("secret.tex");
        std::fs::write(&secret, "SECRET\n").unwrap();
        std::os::unix::fs::symlink(&secret, root.join("notes.tex")).unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        let e = shell.read_text("notes.tex".into()).unwrap_err();
        assert!(e.contains("outside the project"), "{e}");
        assert!(shell.read_binary("notes.tex".into()).is_err());
        // A trusted project may read through the link.
        shell.set_trusted(true);
        assert_eq!(shell.read_text("notes.tex".into()).unwrap(), "SECRET\n");
    }

    /// A non-UTF-8 file is listed, opened, edited+saved, renamed and trashed/restored
    /// exactly; the JSON and lemmata.toml boundaries refuse it instead of writing U+FFFD.
    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_utf8_file_is_opened_saved_renamed_and_trashed_exactly() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::path::PathBuf;
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let name = OsStr::from_bytes(b"bad\xff.tex");
        std::fs::write(root.join(name), "one").unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell.open_project_path(1, &root, false).unwrap();

        let rel = PathBuf::from(name);
        // Listed exactly (the String tree still leaves it out: the app isn't migrated yet).
        let all = lemmata_project::tree_all(&root, ".lemmata/build");
        assert!(
            all.iter()
                .any(|e| e.path_exact().is_some_and(|p| p.as_path() == rel.as_path())),
            "{all:?}"
        );

        // Open.
        assert_eq!(shell.read_text_path(&rel).unwrap(), "one");
        // Edit + save, with the conflict check the editor uses.
        let expected = crate::files::content_hash(b"one");
        shell
            .write_text_path(&root, &rel, "two".into(), Some(expected))
            .unwrap();
        assert_eq!(std::fs::read(root.join(&rel)).unwrap(), b"two");
        // A stale hash is refused, not written.
        assert!(
            shell
                .write_text_path(&root, &rel, "three".into(), Some(expected))
                .is_err()
        );
        assert_eq!(std::fs::read(root.join(&rel)).unwrap(), b"two");

        // Rename to another non-UTF-8 name, exactly.
        let renamed = PathBuf::from(OsStr::from_bytes(b"renamed\xfe.tex"));
        shell.rename_path_os(&rel, &renamed, false).unwrap();
        assert!(!root.join(&rel).exists());
        assert_eq!(shell.read_text_path(&renamed).unwrap(), "two");

        // Trash and restore.
        let batch = shell
            .trash_paths_os(std::slice::from_ref(&renamed))
            .unwrap();
        assert!(!root.join(&renamed).exists());
        assert_eq!(
            shell.restore_trash_paths(batch.id.clone()).unwrap(),
            vec![renamed.clone()]
        );
        assert_eq!(std::fs::read(root.join(&renamed)).unwrap(), b"two");

        // lemmata.toml is UTF-8: a non-UTF-8 main is refused, not stored as U+FFFD.
        let mut config = lemmata_project::Config::default();
        assert!(config.set_main(Some(&renamed)).is_err());
        assert!(config.main.is_none());
        // JSON can't carry it either.
        let exact = lemmata_project::RelPath::parse(&renamed).unwrap();
        assert!(serde_json::to_string(&exact).is_err());
    }

    /// A latin1 thesis: its chapters are still used, and a rename keeps them latin1.
    #[test]
    fn project_wide_readers_and_renames_handle_windows_1252_files() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path();
        std::fs::write(
            root.join("main.tex"),
            b"\\documentclass{article}\\usepackage[latin1]{inputenc}\n\\input{ch}\n",
        )
        .unwrap();
        std::fs::write(root.join("ch.tex"), b"\\label{sec:a} Gr\xfc\xdfe\n").unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let dirs = crate::Dirs {
            resources: data.path().into(),
            data: data.path().into(),
            cache: data.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        assert!(
            !shell
                .unused_files_exact()
                .unwrap()
                .iter()
                .any(|p| p.eq_path(std::path::Path::new("ch.tex")))
        );
        shell
            .rename_symbol(
                lemmata_project::symbols::Kind::Label,
                "sec:a".into(),
                "sec:b".into(),
            )
            .unwrap();
        assert_eq!(
            std::fs::read(root.join("ch.tex")).unwrap(),
            b"\\label{sec:b} Gr\xfc\xdfe\n"
        );
    }

    /// Saving a latin1 file as it was is byte-exact, and one whose umlauts were all deleted
    /// stays latin1 for the next one.
    #[test]
    fn a_latin1_file_stays_latin1_through_saves() {
        let d = crate::test_support::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        std::fs::write(root.join("main.tex"), b"\\documentclass{article}\n").unwrap();
        std::fs::write(root.join("ch.tex"), b"Gr\xfc\xdfe\n").unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let dirs = crate::Dirs {
            resources: data.path().into(),
            data: data.path().into(),
            cache: data.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        // The project's own root, as the app passes it (on Windows it may be spelt differently).
        let root = shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap()
            .info
            .root;
        let text = shell.read_text("ch.tex".into()).unwrap();
        let save = |t: &str| shell.write_text(&root, "ch.tex".into(), t.into(), None);
        save(&text).unwrap();
        assert_eq!(
            std::fs::read(root.join("ch.tex")).unwrap(),
            b"Gr\xfc\xdfe\n"
        );
        save("Grosse\n").unwrap();
        save("Gr\u{fc}n\n").unwrap();
        assert_eq!(std::fs::read(root.join("ch.tex")).unwrap(), b"Gr\xfcn\n");
    }

    #[test]
    fn analysis_reads_each_source_once_and_keeps_one_snapshot() {
        let d = crate::test_support::tempdir().unwrap();
        std::fs::create_dir(d.path().join("chapters")).unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\section{Intro}\\label{sec:i}\n\\input{chapters/method}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("chapters/method.tex"),
            "\\section{Method}\\label{sec:m}\n",
        )
        .unwrap();
        std::fs::write(d.path().join("broken.tex"), [0xff]).unwrap();
        std::fs::write(d.path().join("refs.bib"), "@misc{key, title={Title}}\n").unwrap();
        let p = lemmata_project::Project::open(d.path()).unwrap();
        let tree = lemmata_project::tree(&p.root, &p.config.outdir);
        let pdf_current = lemmata_tex::up_to_date_with_tree(&p, &tree);
        let mut reads = Vec::new();
        let analysis = crate::analysis_of_with(&p, tree, |path| {
            reads.push(path.to_owned());
            let text = std::fs::read_to_string(path)?;
            if path.ends_with("main.tex") {
                std::fs::write(path, "changed during analysis\n").unwrap();
            }
            Ok(text)
        });
        reads.sort();
        assert_eq!(
            reads,
            [
                p.root.join("broken.tex"),
                p.root.join("chapters/method.tex"),
                p.root.join("main.tex"),
            ]
        );
        assert_eq!(analysis.outline.headings.len(), 2);
        assert_eq!(analysis.labels.len(), 2);
        assert_eq!(analysis.cites.len(), 1);
        assert_eq!(analysis.cites[0].key, "key");
        assert_eq!(analysis.pdf_current, pdf_current);
    }

    #[test]
    fn a_thumbnail_is_found_under_any_spelling_of_its_folder() {
        let d = crate::test_support::tempdir().unwrap();
        let project = d.path().join("paper");
        std::fs::create_dir(&project).unwrap();
        let dirs = crate::Dirs {
            resources: d.path().into(),
            data: d.path().into(),
            cache: d.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        let canonical = lemmata_project::canonical(&project).unwrap();
        shell.save_thumbnail_path(&canonical, b"png").unwrap();
        // As the library may have it: not canonical (here `.` and `..` in it).
        let other = project.join(".").join("..").join("paper");
        assert_eq!(
            shell
                .load_thumbnail(other.to_string_lossy().into_owned())
                .unwrap(),
            b"png"
        );
    }

    #[test]
    fn add_package_conflicts_preserve_the_external_version() {
        let d = crate::test_support::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let shell = crate::Shell::new(
            crate::Dirs {
                resources: d.path().into(),
                data: d.path().into(),
                cache: d.path().into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        );
        shell
            .open_project(1, d.path().to_string_lossy().into_owned(), false)
            .unwrap();
        let error = shell
            .add_package_with("amsmath".into(), |project| {
                let main = project.main_abs();
                let original = std::fs::read_to_string(&main).unwrap();
                std::fs::write(&main, "external version\n").unwrap();
                Ok(original)
            })
            .unwrap_err();
        assert!(error.starts_with("conflict:"), "{error}");
        assert_eq!(
            std::fs::read_to_string(d.path().join("main.tex")).unwrap(),
            "external version\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn add_package_write_failure_preserves_the_original_file() {
        use std::os::unix::fs::PermissionsExt;

        let d = crate::test_support::tempdir().unwrap();
        let original = "\\documentclass{article}\n";
        std::fs::write(d.path().join("main.tex"), original).unwrap();
        let shell = crate::Shell::new(
            crate::Dirs {
                resources: d.path().into(),
                data: d.path().into(),
                cache: d.path().into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        );
        shell
            .open_project(1, d.path().to_string_lossy().into_owned(), false)
            .unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = shell.add_package("amsmath".into());
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(d.path().join("main.tex")).unwrap(),
            original
        );
    }

    #[test]
    fn add_package_inserts_after_documentclass_and_keeps_the_final_newline() {
        let d = crate::test_support::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let shell = crate::Shell::new(
            crate::Dirs {
                resources: d.path().into(),
                data: d.path().into(),
                cache: d.path().into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        );
        shell
            .open_project(1, d.path().to_string_lossy().into_owned(), false)
            .unwrap();
        shell.add_package("amsmath".into()).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("main.tex")).unwrap(),
            "\\documentclass{article}\n\\usepackage{amsmath}\n"
        );
    }

    #[test]
    fn an_older_open_cannot_replace_a_newer_project() {
        let d = crate::test_support::tempdir().unwrap();
        for name in ["a", "b"] {
            let root = d.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("main.tex"), "\\documentclass{article}").unwrap();
        }
        let dirs = crate::Dirs {
            resources: d.path().into(),
            data: d.path().into(),
            cache: d.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(2, d.path().join("b").to_string_lossy().into_owned(), false)
            .unwrap();
        assert!(
            shell
                .open_project(1, d.path().join("a").to_string_lossy().into_owned(), false)
                .is_err()
        );
        assert_eq!(shell.current_project(), 2);
        assert_eq!(
            crate::project(&shell).unwrap().root,
            lemmata_project::canonical(&d.path().join("b")).unwrap()
        );
    }

    /// A restricted project can't point a file at one outside it and have a save, a settings
    /// change or a bibliography edit overwrite that; trusted, a shared file is written through.
    #[cfg(unix)]
    #[test]
    fn a_restricted_project_writes_through_no_link_out_of_it() {
        let d = crate::test_support::tempdir().unwrap();
        let outside = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, root.join("refs.bib")).unwrap();
        let toml = outside.path().join("settings.toml");
        std::fs::write(&toml, "# mine\n").unwrap();
        std::os::unix::fs::symlink(&toml, root.join("lemmata.toml")).unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let dirs = crate::Dirs {
            resources: data.path().into(),
            data: data.path().into(),
            cache: data.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        let e = shell
            .write_text(&root, "refs.bib".into(), "@misc{x}".into(), None)
            .unwrap_err();
        assert!(e.contains("outside the project"), "{e}");
        let config = shell.project_info_cmd().unwrap().config;
        assert!(shell.set_config(config).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&toml).unwrap(), "# mine\n");
        shell.set_trusted(true);
        shell
            .write_text(&root, "refs.bib".into(), "@misc{x}".into(), None)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "@misc{x}");
    }

    /// Every shell mutation drops the cached tree walk (`F6`): with the cache marked watched
    /// (and the real watcher dropped, so no asynchronous event can mask a missing call), the
    /// tree seen right after each mutation must already show its effect.
    #[test]
    fn every_shell_mutation_invalidates_the_cached_tree() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(root.join("a.tex"), "a").unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let dirs = crate::Dirs {
            resources: data.path().into(),
            data: data.path().into(),
            cache: data.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        *shell.watcher.lock().unwrap() = None;
        lemmata_project::set_tree_watched(&root, true);
        let tree = || lemmata_project::tree(&root, "build");
        let names = || tree().iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        let has = |name: &str| names().iter().any(|n| n == name);
        assert!(has("a.tex") && has("main.tex"));
        let first = names();
        assert_eq!(names(), first, "a watched walk is cached");

        shell.create_path("b.tex".into(), false).unwrap();
        assert!(has("b.tex"), "create: {:?}", names());
        shell
            .write_text(&root, "c.tex".into(), "c".into(), None)
            .unwrap();
        assert!(has("c.tex"), "write: {:?}", names());
        shell
            .rename_path("b.tex".into(), "d.tex".into(), false)
            .unwrap();
        assert!(has("d.tex") && !has("b.tex"), "rename: {:?}", names());
        shell.copy_path("d.tex".into(), "e.tex".into()).unwrap();
        assert!(has("e.tex"), "copy: {:?}", names());
        let batch = shell.trash_paths(vec!["e.tex".into()]).unwrap();
        assert!(!has("e.tex"), "trash: {:?}", names());
        shell.restore_trash(batch.id).unwrap();
        assert!(has("e.tex"), "restore: {:?}", names());
        shell.create_path("sub".into(), true).unwrap();
        shell
            .move_paths(vec!["d.tex".into()], "sub".into(), false)
            .unwrap();
        let sub = tree().into_iter().find(|e| e.name == "sub").unwrap();
        assert!(
            sub.children.iter().any(|e| e.name == "d.tex"),
            "move: {:?}",
            sub.children
        );
        // The bibliography writes go through their own helpers.
        shell
            .bib_add_manual(
                "@misc{f6,\n  title = {x},\n}\n".into(),
                "f6".into(),
                "refs.bib".into(),
            )
            .unwrap();
        assert!(has("refs.bib"), "bib write: {:?}", names());
        lemmata_project::set_tree_watched(&root, false);
    }

    #[test]
    fn tool_install_allowlist_maps_only_known_commands() {
        use crate::ToolInstall;
        for tool in [
            ToolInstall::Perl,
            ToolInstall::MiktexAutoInstall,
            ToolInstall::MiktexUpdateDb,
            ToolInstall::Pygments,
        ] {
            let cmd = tool.command();
            assert_eq!(ToolInstall::from_command(cmd), Some(tool));
            assert!(!cmd.chars().any(char::is_control));
        }
        assert_eq!(ToolInstall::from_command("rm -rf /"), None);
        assert_eq!(
            ToolInstall::from_command("pip install Pygments\ndo shell script \"id\""),
            None
        );
    }

    #[test]
    fn http_client_pools_clients_per_timeout() {
        let a = crate::http_client(std::time::Duration::from_secs(30)).unwrap();
        let b = crate::http_client(std::time::Duration::from_secs(30)).unwrap();
        let c = crate::http_client(std::time::Duration::from_secs(120)).unwrap();
        // Both return valid pooled clients without error.
        let _ = (a, b, c);
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_symlinks_blocked_across_analysis_bib_cache_and_shell_ops() {
        let proj = crate::test_support::tempdir().unwrap();
        let outside = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(proj.path()).unwrap();

        let secret_bib = outside.path().join("secret.bib");
        std::fs::write(
            &secret_bib,
            "@article{secretkey, title={Secret Bib Entry}, author={Eve}}\n",
        )
        .unwrap();
        let secret_tex = outside.path().join("secret.tex");
        std::fs::write(
            &secret_tex,
            "% TODO secret todo\n\\addbibresource{refs.bib}\n\\input{target.tex}\n\\cite{secretcite}\nSECRET_SEARCH_TOKEN\n",
        )
        .unwrap();

        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::os::unix::fs::symlink(&secret_bib, root.join("refs.bib")).unwrap();
        std::os::unix::fs::symlink(&secret_tex, root.join("chapters/leak.tex")).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\cite{localcite}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(root.join("target.tex"), "local target\n").unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = crate::Shell::new(
            crate::Dirs {
                resources: data.path().into(),
                data: data.path().into(),
                cache: data.path().into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        );

        // 1. Open untrusted: ProjectAnalysis.cites, bib_entries, bib_library all block external symlinks.
        let opened = shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        assert!(opened.cites.is_empty(), "untrusted open leaked cites");
        assert!(shell.analyze_project().unwrap().cites.is_empty());
        assert!(shell.bib_entries().unwrap().entries.is_empty());
        let lib = shell.bib_library().unwrap();
        assert!(lib.entries.is_empty());
        assert_eq!(lib.missing, vec!["localcite"]);

        // 2. Shell hardening: todos, search, find_references, unused_files, copy_path, edit_bib, zotero_link.
        assert!(shell.todos().unwrap().is_empty());
        let hits = shell
            .search_project(
                crate::files::SearchOptions {
                    query: "SECRET_SEARCH_TOKEN".into(),
                    regex: false,
                    case_sensitive: true,
                    whole_word: false,
                },
                None,
            )
            .unwrap();
        assert!(hits.is_empty(), "search_project leaked external symlink");
        assert!(
            shell
                .find_references("target.tex".into())
                .unwrap()
                .is_empty(),
            "find_references leaked external symlink"
        );
        let unused = shell.unused_files_exact().unwrap();
        assert!(
            unused
                .iter()
                .any(|p| p.eq_path(std::path::Path::new("target.tex"))),
            "unused_files should ignore references from external symlink"
        );
        assert!(
            shell
                .copy_path("refs.bib".into(), "copied.bib".into())
                .is_err()
        );
        assert!(!root.join("copied.bib").exists());
        shell
            .copy_path("chapters".into(), "chapters_copy".into())
            .unwrap();
        assert!(
            !root.join("chapters_copy/leak.tex").exists(),
            "copy_path on folder must skip external symlinks"
        );
        // edit_bib checks writable() before reading (also blocks FIFO without hanging).
        let fifo = root.join("pipe.bib");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let outside_fifo_link = root.join("ext_pipe.bib");
        let outside_fifo = outside.path().join("ext_pipe.bib");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&outside_fifo)
                .status()
                .unwrap()
                .success()
        );
        std::os::unix::fs::symlink(&outside_fifo, &outside_fifo_link).unwrap();
        let edit_err = shell
            .bib_remove_entry("ext_pipe.bib".into(), "k".into(), 1)
            .unwrap_err();
        assert!(
            edit_err.contains("outside the project"),
            "edit_bib must reject external link before reading: {edit_err}"
        );
        // zotero_link must skip external symlink chapters/leak.tex (main.tex has addbibresource,
        // so test with a main.tex that does NOT declare a bibliography).
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\end{document}\n",
        )
        .unwrap();
        assert!(shell.zotero_link().is_err());
        assert!(
            !std::fs::read_to_string(&secret_tex)
                .unwrap()
                .contains("zotero.bib")
        );

        // 3. Trust the project -> warms `bib_cache` with `secretkey`.
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\cite{localcite}\n\\end{document}\n",
        )
        .unwrap();
        shell.set_trusted(true);
        let trusted_analysis = shell.analyze_project().unwrap();
        assert_eq!(trusted_analysis.cites.len(), 1);
        assert_eq!(trusted_analysis.cites[0].key, "secretkey");
        assert!(
            !shell.bib_cache.lock().unwrap().is_empty(),
            "trusted analyze_project should warm bib_cache"
        );

        // 4. Revoke trust -> `cached_bib_entries` and `analyze_project` must NOT serve cached external entries!
        shell.set_trusted(false);
        assert!(
            shell
                .cached_bib_entries(&root, false, &["refs.bib".to_string()])
                .is_empty(),
            "cached_bib_entries served cached external entry after trust revocation"
        );
        assert!(
            shell.analyze_project().unwrap().cites.is_empty(),
            "analyze_project served cached external entry after trust revocation"
        );
    }

    fn test_shell(base: &std::path::Path) -> crate::Shell {
        crate::Shell::new(
            crate::Dirs {
                resources: base.to_path_buf(),
                data: base.to_path_buf(),
                cache: base.to_path_buf(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        )
    }

    fn valid_pdf_bytes(tag: &str) -> Vec<u8> {
        let body = format!(
            "%PDF-1.4\n% {tag}\n1 0 obj << /Type /Catalog >> endobj\n% padding to exceed 64 bytes for is_valid_pdf\n%%EOF\n"
        );
        assert!(body.len() >= 64);
        body.into_bytes()
    }

    /// BUG-044: failed `save_config()` must not mutate in-memory `project.main` or `project.config`.
    #[cfg(unix)]
    #[test]
    fn set_config_failed_save_does_not_mutate_in_memory_project() {
        let d = crate::test_support::tempdir().unwrap();
        let outside = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(root.join("other.tex"), "\\documentclass{article}\n").unwrap();
        let ext_toml = outside.path().join("external.toml");
        std::fs::write(&ext_toml, "# external\n").unwrap();
        std::os::unix::fs::symlink(&ext_toml, root.join("lemmata.toml")).unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();

        let before = shell.project_info_cmd().unwrap();
        let mut next = before.config.clone();
        next.main = Some("other.tex".into());
        next.engine = lemmata_project::Engine::Xelatex;
        next.draft = true;

        assert!(shell.set_config(next).is_err());
        let after = shell.project_info_cmd().unwrap();
        assert_eq!(after.main, before.main);
        assert_eq!(after.config, before.config);
    }

    /// BUG-045: `clean_build` waits for `build_lock` before deleting build artifacts.
    #[test]
    fn clean_build_waits_for_in_flight_build_lock() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let outdir = root.join(".lemmata/build");
        std::fs::create_dir_all(&outdir).unwrap();
        let aux = outdir.join("main.aux");
        std::fs::write(&aux, "\\relax\n").unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = std::sync::Arc::new(test_shell(data.path()));
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let guard = shell.build_lock.lock().await;
            let shell_bg = shell.clone();
            let cleaner = tokio::task::spawn_blocking(move || shell_bg.clean_build());
            // Give `clean_build` a moment to block on `build_lock`.
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            assert!(
                aux.is_file(),
                "clean_build deleted build artifacts while build_lock was still held"
            );
            drop(guard);
            let removed = cleaner.await.unwrap().unwrap();
            assert!(removed >= 1);
            assert!(!aux.exists());
        });

        // Also works cleanly from a plain synchronous thread outside any Tokio runtime.
        std::fs::write(&aux, "\\relax\n").unwrap();
        assert!(shell.clean_build().unwrap() >= 1);
        assert!(!aux.exists());
    }

    /// BUG-130: reject empty package names and advance past multi-line `\documentclass[...]{...}`
    /// and multi-line `\usepackage[...]{...}`.
    #[test]
    fn add_package_rejects_empty_and_handles_multiline_commands() {
        let d = crate::test_support::tempdir().unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());

        let multiline_cls = "\
\\documentclass[
  12pt,
  a4paper % ] comment with bracket
]{article}
\\begin{document}
Hi
\\end{document}
";
        std::fs::write(d.path().join("main.tex"), multiline_cls).unwrap();
        shell
            .open_project(1, d.path().to_string_lossy().into_owned(), false)
            .unwrap();

        assert!(shell.add_package(String::new()).is_err());
        assert_eq!(
            std::fs::read_to_string(d.path().join("main.tex")).unwrap(),
            multiline_cls
        );

        shell.add_package("amsmath".into()).unwrap();
        let got = std::fs::read_to_string(d.path().join("main.tex")).unwrap();
        assert_eq!(
            got,
            "\
\\documentclass[
  12pt,
  a4paper % ] comment with bracket
]{article}
\\usepackage{amsmath}
\\begin{document}
Hi
\\end{document}
"
        );

        // Multi-line `\usepackage[...]{...}`: insert after its closing `}`.
        let multiline_pkg = "\
\\documentclass{article}
\\usepackage[
  margin=1in
]{geometry}
\\begin{document}
\\end{document}
";
        std::fs::write(d.path().join("main.tex"), multiline_pkg).unwrap();
        shell.add_package("booktabs".into()).unwrap();
        let got = std::fs::read_to_string(d.path().join("main.tex")).unwrap();
        assert_eq!(
            got,
            "\
\\documentclass{article}
\\usepackage[
  margin=1in
]{geometry}
\\usepackage{booktabs}
\\begin{document}
\\end{document}
"
        );
    }

    /// BD-5: `lemmata.toml` > `% !TeX program` > `Engine::Pdflatex`, plus `resolve_root_for`.
    #[test]
    fn magic_engine_precedence_and_root_resolution() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("chapters/ch1.tex"),
            "% !TeX root = ../main.tex\n\\section{One}\n",
        )
        .unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        assert_eq!(
            shell.project_info_cmd().unwrap().config.engine,
            lemmata_project::Engine::Pdflatex
        );
        assert_eq!(
            shell.resolve_root_for("chapters/ch1.tex").unwrap(),
            Some("main.tex".to_string())
        );

        // Saving `main.tex` with `% !TeX program = xelatex` switches effective engine.
        shell
            .write_text(
                &root,
                "main.tex".into(),
                "% !TeX program = xelatex\n\\documentclass{article}\n\\begin{document}\n\\end{document}\n".into(),
                None,
            )
            .unwrap();
        assert_eq!(
            shell.project_info_cmd().unwrap().config.engine,
            lemmata_project::Engine::Xelatex
        );

        // Removing the directive falls back to Pdflatex when `lemmata.toml` has no `engine`.
        shell
            .write_text(
                &root,
                "main.tex".into(),
                "\\documentclass{article}\n\\begin{document}\n\\end{document}\n".into(),
                None,
            )
            .unwrap();
        assert_eq!(
            shell.project_info_cmd().unwrap().config.engine,
            lemmata_project::Engine::Pdflatex
        );

        // Explicit `lemmata.toml` `engine` overrides `% !TeX program`.
        let mut cfg = shell.project_info_cmd().unwrap().config;
        cfg.engine = lemmata_project::Engine::Lualatex;
        shell.set_config(cfg).unwrap();
        shell
            .write_text(
                &root,
                "main.tex".into(),
                "% !TeX program = xelatex\n\\documentclass{article}\n\\begin{document}\n\\end{document}\n".into(),
                None,
            )
            .unwrap();
        assert_eq!(
            shell.project_info_cmd().unwrap().config.engine,
            lemmata_project::Engine::Lualatex
        );
    }

    /// BD-9, BD-10, BD-11A, BD-12: `read_pdf`, `export_pdf`, `synctex_forward_hint`, and
    /// `synctex_backward` fall back to `.last-good.*`, resolve relative inputs against
    /// `project_root`, honor `ForwardHint`, and escape `.sty` wrapper hits.
    #[test]
    fn read_pdf_and_synctex_fall_back_to_last_good_and_escape_sty() {
        let bp = |pt: f64| (pt * 65781.76).round() as i64;
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        let build = root.join(".lemmata/build");
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(root.join("chapters/intro.tex"), "\\section{Intro}\n").unwrap();
        std::fs::write(root.join("local.sty"), "% local wrapper\n").unwrap();

        // Simulate a failed build that truncated `main.pdf` to 0 bytes while `.last-good.*` survived.
        let good_pdf = valid_pdf_bytes("last-good-v1");
        std::fs::write(build.join("main.pdf"), b"").unwrap();
        std::fs::write(build.join("main.last-good.pdf"), &good_pdf).unwrap();

        let synctex_text = format!(
            "SyncTeX Version:1\n\
             Input:1:./main.tex\n\
             Input:2:./chapters/intro.tex\n\
             Input:3:/usr/share/texlive/texmf-dist/tex/latex/beamer/beamerbaseframe.sty\n\
             Input:4:./local.sty\n\
             Output:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\n\
             Content:\n\
             {{1\n\
             [1,12:{h0},{v0}:{w},{ht},0\n\
             (3,99:{h0},{v1}:{w},{lht},0\nx3,99:{h1},{v1}\n)\n\
             (4,55:{h0},{v2}:{w},{lht},0\nx4,55:{h1},{v2}\n)\n\
             (2,20:{h0},{v3}:{w},{lht},0\nx2,20:{h1},{v3}\n)\n\
             ]\n\
             }}1\n\
             {{2\n\
             [2,20:{h0},{v0}:{w},{ht},0\n\
             (2,20:{h0},{v3}:{w},{lht},0\nx2,20:{h1},{v3}\n)\n\
             ]\n\
             }}2\n",
            h0 = bp(72.0),
            h1 = bp(100.0),
            w = bp(400.0),
            v0 = bp(700.0),
            ht = bp(650.0),
            lht = bp(12.0),
            v1 = bp(100.0),
            v2 = bp(140.0),
            v3 = bp(200.0),
        );
        std::fs::write(build.join("main.last-good.synctex"), synctex_text).unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();

        // `read_pdf` and `export_pdf` serve the surviving `.last-good.pdf`.
        assert_eq!(shell.read_pdf().unwrap(), good_pdf);
        let exported = data.path().join("out.pdf");
        shell
            .export_pdf(exported.to_string_lossy().into_owned())
            .unwrap();
        assert_eq!(std::fs::read(&exported).unwrap(), good_pdf);

        // `synctex_backward` escapes both system `beamerbaseframe.sty` and local `local.sty`
        // to the enclosing `main.tex` line 12.
        let hit_sys = shell.synctex_backward(1, 100.0, 96.0).unwrap().unwrap();
        assert_eq!(hit_sys.path, "main.tex");
        assert_eq!(hit_sys.line, 12);
        assert!(hit_sys.inside_project);

        let hit_local = shell.synctex_backward(1, 100.0, 136.0).unwrap().unwrap();
        assert_eq!(hit_local.path, "main.tex");
        assert_eq!(hit_local.line, 12);
        assert!(hit_local.inside_project);

        // `synctex_forward_hint` resolves relative `chapters/intro.tex` against `project_root`,
        // applies `fallback_line`, and prefers `preferred_page`.
        let boxes = shell
            .synctex_forward_hint(
                "chapters/intro.tex".into(),
                18,
                0,
                lemmata_synctex::ForwardHint {
                    fallback_line: Some(20),
                    preferred_page: Some(2),
                },
            )
            .unwrap();
        assert!(!boxes.is_empty());
        assert!(boxes.iter().all(|b| b.page == 2), "{boxes:?}");

        // Plain `synctex_forward` still delegates cleanly.
        let plain_boxes = shell
            .synctex_forward("chapters/intro.tex".into(), 20, 0)
            .unwrap();
        assert!(!plain_boxes.is_empty());
    }

    /// BD-6: `Shell::build` no longer pre-strips `shell_escape` on untrusted projects, so
    /// `lemmata-tex` both enforces `-no-shell-escape` AND emits the Info diagnostic explaining why.
    #[cfg(unix)]
    #[test]
    fn untrusted_build_keeps_shell_escape_for_lemmata_tex_reporting() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(root.join("lemmata.toml"), "shell_escape = true\n").unwrap();

        let bin = d.path().join("fakebin");
        std::fs::create_dir(&bin).unwrap();
        let args_file = d.path().join("pdflatex-args.txt");
        let fake_pdflatex = bin.join("pdflatex");
        let pdf_payload = String::from_utf8(valid_pdf_bytes("built")).unwrap();
        crate::test_support::write_exe(&(fake_pdflatex),
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nmkdir -p .lemmata/build\nprintf '%s' '{}' > .lemmata/build/main.pdf\nprintf 'Output written on main.pdf.\\n' > .lemmata/build/main.log\nexit 0\n",
                args_file.display(),
                pdf_payload.replace('\'', "'\\''")
            ),
        )
        .unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        *shell.detection.lock().unwrap() = Some(lemmata_tex::Detection {
            bin_dir: Some(bin),
            distribution: lemmata_tex::Distribution::TexLive { year: Some(2024) },
            tools: vec![lemmata_tex::detect::Tool {
                name: "pdflatex".into(),
                path: Some(fake_pdflatex),
                required: true,
            }],
            ready: true,
            tex_ready: true,
            tectonic: None,
            outdated: false,
        });

        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let outcome = rt.block_on(shell.build(true)).unwrap();
        assert_eq!(outcome.status, lemmata_tex::Status::Success);
        let invoked = std::fs::read_to_string(&args_file).unwrap();
        assert!(invoked.contains("-no-shell-escape"), "{invoked}");
        assert!(
            !invoked.contains(" -shell-escape") && !invoked.starts_with("-shell-escape"),
            "{invoked}"
        );
        assert!(
            outcome
                .diagnostics
                .iter()
                .any(|diag| diag.message.to_lowercase().contains("shell")),
            "expected restricted shell-escape Info diagnostic, got: {:?}",
            outcome.diagnostics
        );
    }

    /// BUG-093: `history_status` reports `HistoryStatus::UntrustedRepo` for an untrusted git repo
    /// and `history_enable` refuses without creating a shadow `.lemmata/history` store.
    #[test]
    fn untrusted_git_repo_history_status_and_enable_never_create_shadow_store() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        let status = shell.history_status().unwrap();
        if matches!(status, crate::history::HistoryStatus::NoGit { .. }) {
            return;
        }
        assert_eq!(status, crate::history::HistoryStatus::UntrustedRepo);
        assert!(
            shell.history_enable().is_err(),
            "history_enable must refuse inside an untrusted git repo"
        );
        assert!(
            !root.join(lemmata_history::STORE).exists(),
            "must not create shadow .lemmata/history inside an untrusted git repo"
        );
    }

    /// BD-5: `sync_magic_engine` emits `Event::EngineChanged` on `% !TeX program` changes while
    /// never overriding an explicit `engine` in `lemmata.toml`.
    #[test]
    fn sync_magic_engine_emits_event_and_respects_lemmata_toml() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink_events = events.clone();
        let dirs = crate::Dirs {
            resources: data.path().into(),
            data: data.path().into(),
            cache: data.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(
            dirs,
            std::sync::Arc::new(move |ev| {
                sink_events.lock().unwrap().push(ev);
            }),
        );
        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();

        shell
            .write_text(
                &root,
                "main.tex".into(),
                "% !TeX program = xelatex\n\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n".into(),
                None,
            )
            .unwrap();
        assert_eq!(
            shell.project_info_cmd().unwrap().config.engine,
            lemmata_project::Engine::Xelatex
        );
        assert!(events.lock().unwrap().iter().any(|ev| matches!(
            ev,
            crate::Event::Project(1, inner)
                if matches!(inner.as_ref(), crate::Event::EngineChanged(lemmata_project::Engine::Xelatex))
        )));

        // Pin `engine` in `lemmata.toml`: subsequent `% !TeX program` change must not override it.
        events.lock().unwrap().clear();
        std::fs::write(root.join("lemmata.toml"), "engine = \"xelatex\"\n").unwrap();
        shell
            .write_text(
                &root,
                "main.tex".into(),
                "% !TeX program = lualatex\n\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n".into(),
                None,
            )
            .unwrap();
        assert_eq!(
            shell.project_info_cmd().unwrap().config.engine,
            lemmata_project::Engine::Xelatex
        );
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn thumbnail_key_is_deterministic_sha256() {
        // Known SHA-256 test vector for "abc" confirms deterministic, Rust-version-independent hashing (`BUG-193`).
        assert_eq!(
            super::thumbnail_key("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            super::thumbnail_key("/tmp/project"),
            super::thumbnail_key("/tmp/project")
        );
        assert_ne!(
            super::thumbnail_key("/tmp/project-a"),
            super::thumbnail_key("/tmp/project-b")
        );
    }
}

/// Helpers shared by the crate's inline test modules.
#[cfg(test)]
pub(crate) mod test_support {
    use std::io::Write;
    use std::path::Path;

    pub(crate) use ::tempfile::*;

    /// Writes a fake executable, flushes it to disk and closes it, then makes it executable.
    ///
    /// Closing before the chmod keeps the ETXTBSY window small: a child forked by another
    /// test thread while the write handle is open would inherit it, and exec of the file
    /// would fail until that child execs or exits.
    pub(crate) fn write_exe(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
        let mut file = std::fs::File::create(path)?;
        file.write_all(contents.as_ref())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    /// Test directories still on disk, removed when the test binary exits.
    static KEPT: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

    extern "C" fn remove_kept() {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        for path in kept.drain(..) {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    /// A temporary directory that lives until the test binary exits.
    ///
    /// This TeX Live's kpathsea walks every ancestor of a TeX program's working directory
    /// when it starts, and exits fatally if a directory entry vanishes between listing it and
    /// looking it up. Tests run in parallel and drop their temporary directories all the
    /// time, so a TeX run in one test would die when another test's directory disappeared.
    /// Keeping the directories until exit leaves nothing to vanish; an `atexit` handler
    /// removes them at the end.
    pub(crate) fn tempdir() -> std::io::Result<TempDir> {
        // SAFETY: declares libc's `int atexit(void (*)(void))`; libc is always linked.
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
        }
        static REGISTER: std::sync::Once = std::sync::Once::new();
        REGISTER.call_once(|| {
            // SAFETY: the handler only touches a static list and the filesystem, and runs
            // after the test harness has joined every test thread.
            unsafe {
                atexit(remove_kept);
            }
        });
        let mut dir = ::tempfile::tempdir()?;
        dir.disable_cleanup(true);
        KEPT.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(dir.path().to_path_buf());
        Ok(dir)
    }
}
