//! The app's side of lemmata-shell: the shell's calls run off the UI thread, and their results
//! and the shell's events come back as messages, each one waking the UI.

use crate::paths::FileKey;
use eframe::egui;
use lemmata_shell::{Dirs, Event, Shell, TexStatus};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

/// A job's result to apply to the open project on the UI thread.
pub type Job = Box<dyn FnOnce(&mut crate::workspace::Workspace, &Backend) + Send>;

/// What the Preferences dialog waits for.
pub enum PrefsMsg {
    Dictionaries(Vec<lemmata_spell::Available>),
    Downloaded(String, Result<(), String>),
    Grammar(Result<(), String>),
    /// Result of loading or removing a word from `<app_data>/personal.dic` via `Shell` (`WR-8`).
    PersonalWords {
        op: u64,
        removed: bool,
        result: Result<Vec<String>, String>,
    },
}

/// The self-updater's answers.
pub enum UpdateMsg {
    /// Whether the user asked (Preferences' "Check now"), and what was found.
    Checked(bool, Result<Option<lemmata_shell::update::Update>, String>),
    Progress(f32),
    Ready(Result<lemmata_shell::update::AfterExit, String>),
}

pub enum Msg {
    /// Work and events belonging to one project generation.
    Project(u64, Box<Msg>),
    Event(Event),
    /// A job's result, applied to the open project on the UI thread (see `Workspace::job`).
    Apply(u64, Job),
    Tex(TexStatus),
    /// Answers for the Preferences dialog.
    Prefs(PrefsMsg),
    Update(UpdateMsg),
    /// A folder or file the user picked, for the job that asked.
    Picked(Pick, Option<PathBuf>),
    Opened(String, Result<lemmata_shell::ProjectAnalysis, String>),
    OpenPreflight(
        u64,
        lemmata_shell::open_with::OpenTarget,
        Result<(), String>,
    ),
    Trashed(String, Result<(), String>),
    Tectonic(Result<(), String>),
    Terminal(Result<(), String>),
    Example(Result<PathBuf, String>),
    /// The template list; `refreshed` once the online collection has been fetched (or failed).
    Templates(
        Result<Vec<lemmata_shell::projects::Template>, String>,
        Option<Result<(), String>>,
    ),
    TemplateDeleted(String, Result<(), String>),
    Created(Result<PathBuf, String>),
    Cloned(Result<String, String>),
    ZipInfo(Result<lemmata_shell::projects::ZipInfo, String>),
    Imported(Result<Vec<PathBuf>, String>),
    TemplateSaved(String, bool, Result<String, String>),
    /// A file of the open project, read to show it.
    FileRead(FileKey, Result<String, String>),
    /// A file read again because another program changed it.
    DiskText(FileKey, Result<String, String>),
    FileWritten {
        /// `Backend::project` when the write started.
        project: u64,
        path: String,
        written: String,
        result: Result<(), String>,
    },
    Analysis(u64, Result<lemmata_shell::ProjectAnalysis, String>),
    /// The project's info again: after a config change, or new files.
    Info(Result<lemmata_shell::ProjectInfo, String>),
    /// A command's result that only matters when it failed.
    Done(Result<(), String>),
    /// A build finished (the number is the workspace's build sequence).
    Built(u64, Result<lemmata_tex::Outcome, String>),
    /// The project's PDF, read to show it for one build sequence.
    Pdf {
        seq: u64,
        result: Result<Vec<u8>, String>,
    },
    /// The first pass's PDF of build `seq`; dropped once that build has finished.
    EarlyPdf {
        seq: u64,
        result: Result<Vec<u8>, String>,
    },
    Synced(Result<Vec<lemmata_synctex::PdfBox>, String>),
    SourceHit(Result<Option<lemmata_shell::SourceHit>, String>),
    /// The raw TeX log, read after this build.
    Log(u64, Result<String, String>),
    Cleaned(Result<usize, String>),
    /// Where to save an export, or None when the dialog was cancelled.
    SaveTo(u64, Save, Option<PathBuf>),
    /// An export finished: what, the file name, and how many files went in.
    Exported(Save, String, Result<usize, String>),
    PackageAdded(Result<(), String>),
    Packages(Vec<String>),
    /// Whether the main file loads a package something just inserted needs.
    HasPackage(String, bool),
    /// texlab started (its generation) or why it didn't.
    LspStarted(Result<u64, String>),
    /// A message to texlab couldn't be sent: it stopped.
    LspLost(u64),
    /// The spell checker loaded a language (None: off), or failed to.
    SpellLoaded(Option<String>, Result<(), String>),
    /// The dictionary for a language isn't here yet: offer it.
    Dictionary(lemmata_spell::Available),
    SpellDownloaded(String, Result<(), String>),
    /// LanguageTool's findings for a paragraph text, asked of this server and language.
    GrammarFound(
        (String, String),
        String,
        Result<Vec<lemmata_grammar::Match>, String>,
    ),
    /// An image or PDF of the project, read for its viewer tab.
    Viewed(String, Result<Viewed, String>),
}

pub enum Viewed {
    Pdf(Vec<u8>),
    /// The decoded picture (maybe scaled down), its size in pixels, and its raw file byte length (`OV-7`).
    Image(egui::ColorImage, [usize; 2], usize),
}

/// The exports that ask where to save.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Save {
    Pdf,
    AnnotatedPdf { include_notes: bool },
    Zip,
    Arxiv { flatten: bool, include_readme: bool },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pick {
    ProjectFolder,
    TexFolder,
    OverleafZip,
    /// Where a new, cloned or imported project goes.
    Parent,
}

impl Drop for Backend {
    /// A runtime dropped as it is waits for every blocking job to return, and a job waiting on a
    /// program that never ends (a stuck TeX tool) would then keep the app from quitting. Saves
    /// are done by then (quitting waits for them); anything else gets a moment.
    fn drop(&mut self) {
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_timeout(std::time::Duration::from_secs(2));
        }
    }
}

pub struct Backend {
    pub shell: Arc<Shell>,
    /// Always Some; taken only by `drop`.
    runtime: Option<tokio::runtime::Runtime>,
    tx: Sender<Msg>,
    pub rx: Receiver<Msg>,
    ctx: egui::Context,
    /// Counts the projects opened: a result started for one is dropped once another is open.
    pub project: std::sync::atomic::AtomicU64,
    /// Active `spawn_project` worker jobs per project generation (incremented before spawn,
    /// decremented by `JobGuard::drop` *after* sending the result message).
    project_jobs: Arc<std::sync::Mutex<std::collections::HashMap<u64, usize>>>,
}

/// Where the bundled templates/ and dictionaries/ are: where each package puts resources, or the
/// repository's own folders (through apps/lemmata/resources) in a development build.
pub fn resources_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("LEMMATA_RESOURCES") {
        return dir.into();
    }
    let exe = std::env::current_exe().ok();
    let dir = exe.as_deref().and_then(|e| e.parent());
    // Windows: beside the program. macOS: Contents/Resources. Linux packages: /usr/lib/<name>.
    let candidates = dir.into_iter().flat_map(|d| {
        [
            d.to_path_buf(),
            d.join("../Resources"),
            d.join("../lib/lemmata-app"),
            d.join("../lib/Lemmata"),
        ]
    });
    candidates
        .into_iter()
        .find(|d| d.join("templates").is_dir())
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources"))
}

/// Message shown when a background job panics before returning a result.
pub(crate) const PANIC_MESSAGE: &str =
    "Lemmata hit an internal error while doing that. Please try again.";

/// What the UI is told when a job panicked: without it the job would never answer, and whatever
/// waits for it (opening a project, a save) would wait for good.
fn panicked() -> Msg {
    Msg::Done(Err(PANIC_MESSAGE.into()))
}

fn run_caught(job: impl FnOnce(&Shell) -> Msg, shell: &Shell) -> Msg {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(shell)))
        .unwrap_or_else(|_| panicked())
}

/// Ensures every `spawn_project` worker decrements `project_jobs` *after* sending its message,
/// and that a file-write job that panics or aborts always resolves `Workspace::in_flight` via
/// `Msg::FileWritten { result: Err(..) }` instead of hanging `Quit::Saving` (BUG-019).
struct JobGuard {
    jobs: Arc<std::sync::Mutex<std::collections::HashMap<u64, usize>>>,
    project: u64,
    tx: Sender<Msg>,
    ctx: egui::Context,
    write_path: Option<String>,
    sent: bool,
}

impl JobGuard {
    fn send(mut self, msg: Msg) {
        self.sent = true;
        let _ = self.tx.send(msg);
        self.ctx.request_repaint();
    }

    fn dismiss(mut self) {
        self.sent = true;
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        if !self.sent
            && let Some(path) = self.write_path.take()
        {
            let _ = self.tx.send(Msg::Project(
                self.project,
                Box::new(Msg::FileWritten {
                    project: self.project,
                    path,
                    written: String::new(),
                    result: Err(PANIC_MESSAGE.into()),
                }),
            ));
            self.ctx.request_repaint();
        }
        let mut map = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = map.get_mut(&self.project) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(&self.project);
                self.ctx.request_repaint();
            }
        }
    }
}

impl Backend {
    pub fn new(ctx: egui::Context, dirs: &crate::store::Dirs) -> Self {
        let (tx, rx) = channel();
        let sink_tx = tx.clone();
        let sink_ctx = ctx.clone();
        let shell = Arc::new(Shell::new(
            Dirs {
                resources: resources_dir(),
                data: dirs.data.clone(),
                cache: dirs.cache.clone(),
                home: dirs::home_dir(),
            },
            Arc::new(move |e| {
                let _ = sink_tx.send(Msg::Event(e));
                sink_ctx.request_repaint();
            }),
        ));
        shell.start_detection();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            // `spawn_blocking` jobs (file work, git, TeX tools) would otherwise start up to 512
            // threads when a disk or mount stalls; past this they queue.
            .max_blocking_threads(32)
            .enable_all()
            .build()
            .expect("tokio runtime");
        Self {
            shell,
            runtime: Some(runtime),
            tx,
            rx,
            ctx,
            project: Default::default(),
            project_jobs: Default::default(),
        }
    }

    /// Number of `spawn_project` jobs currently queued or running for `project`.
    pub fn pending_project_jobs(&self, project: u64) -> usize {
        self.project_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&project)
            .copied()
            .unwrap_or(0)
    }

    /// The project now open, to tag work started for it.
    pub fn project(&self) -> u64 {
        self.project.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn next_project(&self) -> u64 {
        self.project
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
    }

    /// Runs `job` on a blocking worker and sends what it returns.
    fn rt(&self) -> &tokio::runtime::Runtime {
        self.runtime.as_ref().expect("the runtime lives until drop")
    }

    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.rt().handle().clone()
    }

    pub fn egui_ctx(&self) -> egui::Context {
        self.ctx.clone()
    }

    pub fn apply_sender(&self) -> Sender<Msg> {
        self.tx.clone()
    }

    pub fn spawn(&self, job: impl FnOnce(&Shell) -> Msg + Send + 'static) {
        let (shell, tx, ctx) = (self.shell.clone(), self.tx.clone(), self.ctx.clone());
        self.rt().spawn_blocking(move || {
            let _ = tx.send(run_caught(job, &shell));
            ctx.request_repaint();
        });
    }

    pub fn spawn_project(&self, project: u64, job: impl FnOnce(&Shell) -> Msg + Send + 'static) {
        self.spawn_project_inner(project, None, job);
    }

    /// Spawns a file-write job for `project`/`path` with an explicit panic/drop guard that always
    /// resolves `Msg::FileWritten` even if the job panics or is cancelled by a project change.
    pub fn spawn_project_write(
        &self,
        project: u64,
        path: String,
        job: impl FnOnce(&Shell) -> Msg + Send + 'static,
    ) {
        self.spawn_project_inner(project, Some(path), job);
    }

    fn spawn_project_inner(
        &self,
        project: u64,
        write_path: Option<String>,
        job: impl FnOnce(&Shell) -> Msg + Send + 'static,
    ) {
        {
            let mut map = self.project_jobs.lock().unwrap_or_else(|e| e.into_inner());
            *map.entry(project).or_insert(0) += 1;
        }
        let (shell, tx, ctx, jobs) = (
            self.shell.clone(),
            self.tx.clone(),
            self.ctx.clone(),
            self.project_jobs.clone(),
        );
        // Construct the guard *before* spawning so even if the blocking task is dropped before it
        // starts executing, `JobGuard::drop` still emits `FileWritten(Err)` and drains the count.
        let mut guard = JobGuard {
            jobs,
            project,
            tx,
            ctx,
            write_path,
            sent: false,
        };
        self.rt().spawn_blocking(move || {
            let _lock = shell.project_blocking_read();
            if shell.current_project() != project {
                if let Some(path) = guard.write_path.take() {
                    guard.send(Msg::Project(
                        project,
                        Box::new(Msg::FileWritten {
                            project,
                            path,
                            written: String::new(),
                            result: Err(
                                "The project changed before the file could be saved.".into()
                            ),
                        }),
                    ));
                } else {
                    guard.dismiss();
                }
                return;
            }
            let msg = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&shell))) {
                Ok(m) => m,
                Err(_) => match guard.write_path.take() {
                    Some(path) => Msg::FileWritten {
                        project,
                        path,
                        written: String::new(),
                        result: Err(PANIC_MESSAGE.into()),
                    },
                    None => panicked(),
                },
            };
            guard.send(Msg::Project(project, Box::new(msg)));
        });
    }

    pub fn spawn_async_project<F, Fut>(&self, project: u64, job: F)
    where
        F: FnOnce(Arc<Shell>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Msg> + Send + 'static,
    {
        let (shell, tx, ctx) = (self.shell.clone(), self.tx.clone(), self.ctx.clone());
        self.rt().spawn(async move {
            let _guard = shell.project_read().await;
            if shell.current_project() != project {
                return;
            }
            let s = shell.clone();
            let msg = tokio::spawn(async move { job(s).await }).await;
            let _ = tx.send(Msg::Project(
                project,
                Box::new(msg.unwrap_or_else(|_| panicked())),
            ));
            ctx.request_repaint();
        });
    }

    /// Runs one of the shell's async calls and sends what it returns.
    pub fn spawn_async<F, Fut>(&self, job: F)
    where
        F: FnOnce(Arc<Shell>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Msg> + Send + 'static,
    {
        let (shell, tx, ctx) = (self.shell.clone(), self.tx.clone(), self.ctx.clone());
        self.rt().spawn(async move {
            let msg = tokio::spawn(async move { job(shell).await }).await;
            let _ = tx.send(msg.unwrap_or_else(|_| panicked()));
            ctx.request_repaint();
        });
    }

    /// Sends messages from work that reports more than once (a download's progress).
    pub fn sender(&self) -> impl Fn(Msg) + Send + Sync + 'static {
        let (tx, ctx) = (std::sync::Mutex::new(self.tx.clone()), self.ctx.clone());
        move |m| {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(m);
            }
            ctx.request_repaint();
        }
    }

    /// A native folder or file chooser, without blocking the UI.
    pub fn pick(&self, what: Pick) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.rt().spawn(async move {
            let dialog = rfd::AsyncFileDialog::new();
            let picked = match what {
                Pick::ProjectFolder => {
                    dialog
                        .set_title("Open a LaTeX project folder")
                        .pick_folder()
                        .await
                }
                Pick::TexFolder => {
                    dialog
                        .set_title("Choose the folder that contains pdflatex and latexmk")
                        .pick_folder()
                        .await
                }
                Pick::Parent => {
                    dialog
                        .set_title("Choose where to put the project")
                        .pick_folder()
                        .await
                }
                Pick::OverleafZip => {
                    dialog
                        .set_title("Choose a zip downloaded from Overleaf")
                        .add_filter("Zip", &["zip"])
                        .pick_file()
                        .await
                }
            };
            let _ = tx.send(Msg::Picked(what, picked.map(|h| h.path().to_path_buf())));
            ctx.request_repaint();
        });
    }

    /// A native save dialog for an export, without blocking the UI.
    pub fn save(&self, project: u64, what: Save, name: String) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.rt().spawn(async move {
            let (title, filter, ext) = match what {
                Save::Pdf => ("Export PDF", "PDF", "pdf"),
                Save::AnnotatedPdf {
                    include_notes: true,
                } => ("Export annotated slides with notes", "PDF", "pdf"),
                Save::AnnotatedPdf {
                    include_notes: false,
                } => ("Export annotated slides", "PDF", "pdf"),
                Save::Zip => ("Export the project as a zip", "Zip", "zip"),
                Save::Arxiv { .. } => ("Export for arXiv", "Zip", "zip"),
            };
            let picked = rfd::AsyncFileDialog::new()
                .set_title(title)
                .set_file_name(name)
                .add_filter(filter, &[ext])
                .save_file()
                .await;
            let _ = tx.send(Msg::SaveTo(
                project,
                what,
                picked.map(|h| h.path().to_path_buf()),
            ));
            ctx.request_repaint();
        });
    }

    pub fn ctx(&self) -> &egui::Context {
        &self.ctx
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stale_project_jobs_never_run() {
        let tmp = crate::testing::tempdir().unwrap();
        for name in ["a", "b"] {
            let root = tmp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("main.tex"), "\\documentclass{article}").unwrap();
        }
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let b = super::Backend::new(eframe::egui::Context::default(), &dirs);
        b.shell
            .open_project(
                1,
                tmp.path().join("a").to_string_lossy().into_owned(),
                false,
            )
            .unwrap();
        b.shell
            .open_project(
                2,
                tmp.path().join("b").to_string_lossy().into_owned(),
                false,
            )
            .unwrap();
        b.spawn_project(1, |_| -> super::Msg {
            panic!("a job for the old project ran")
        });
        b.spawn_project(2, |_| super::Msg::Done(Ok(())));
        let super::Msg::Project(2, msg) =
            b.rx.recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
        else {
            panic!("the current project's job did not report")
        };
        assert!(matches!(*msg, super::Msg::Done(Ok(()))));
    }

    #[test]
    fn a_job_that_panics_reports_an_error() {
        let tmp = crate::testing::tempdir().unwrap();
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let b = super::Backend::new(eframe::egui::Context::default(), &dirs);
        b.spawn(|_| -> super::Msg { panic!("a job went wrong") });
        let got =
            b.rx.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        assert!(matches!(got, super::Msg::Done(Err(_))));
        b.spawn_async(|_| async { panic!("an async job went wrong") });
        let got =
            b.rx.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        assert!(matches!(got, super::Msg::Done(Err(_))));
    }

    #[test]
    fn a_job_that_never_ends_does_not_hold_up_quitting() {
        let tmp = crate::testing::tempdir().unwrap();
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let b = super::Backend::new(eframe::egui::Context::default(), &dirs);
        b.spawn(|_| {
            std::thread::sleep(std::time::Duration::from_secs(600));
            super::Msg::Done(Ok(()))
        });
        let t = std::time::Instant::now();
        drop(b);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn panicking_file_write_emits_file_written_error_and_drains_job_count() {
        let tmp = crate::testing::tempdir().unwrap();
        let root = tmp.path().join("paper");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}").unwrap();
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let b = super::Backend::new(eframe::egui::Context::default(), &dirs);
        b.shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        b.spawn_project_write(1, "main.tex".into(), |_| -> super::Msg {
            panic!("write exploded")
        });
        let got =
            b.rx.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        match got {
            super::Msg::Project(1, inner) => match *inner {
                super::Msg::FileWritten {
                    project: 1,
                    path,
                    result: Err(_),
                    ..
                } => assert_eq!(path, "main.tex"),
                _ => panic!("expected FileWritten(Err)"),
            },
            _ => panic!("expected Project(1, FileWritten(Err))"),
        }
        // Wait briefly for JobGuard::drop to finish decrementing after tx.send.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while b.pending_project_jobs(1) > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(b.pending_project_jobs(1), 0);
    }

    #[test]
    fn stale_project_file_write_emits_file_written_error() {
        let tmp = crate::testing::tempdir().unwrap();
        for name in ["a", "b"] {
            let root = tmp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("main.tex"), "\\documentclass{article}").unwrap();
        }
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let b = super::Backend::new(eframe::egui::Context::default(), &dirs);
        b.shell
            .open_project(
                1,
                tmp.path().join("a").to_string_lossy().into_owned(),
                false,
            )
            .unwrap();
        b.shell
            .open_project(
                2,
                tmp.path().join("b").to_string_lossy().into_owned(),
                false,
            )
            .unwrap();

        b.spawn_project_write(1, "main.tex".into(), |_| -> super::Msg {
            panic!("stale project write should not execute")
        });
        let got =
            b.rx.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        match got {
            super::Msg::Project(1, inner) => match *inner {
                super::Msg::FileWritten {
                    project: 1,
                    path,
                    result: Err(_),
                    ..
                } => assert_eq!(path, "main.tex"),
                _ => panic!("expected FileWritten(Err) for stale project write"),
            },
            _ => panic!("expected Project(1, FileWritten(Err))"),
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while b.pending_project_jobs(1) > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(b.pending_project_jobs(1), 0);
    }

    #[test]
    fn spawn_project_write_does_not_affect_sibling_jobs_and_job_guard_drop_resolves_write() {
        let tmp = crate::testing::tempdir().unwrap();
        let root = tmp.path().join("paper");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}").unwrap();
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let b = super::Backend::new(eframe::egui::Context::default(), &dirs);
        b.shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();

        b.spawn_project_write(1, "main.tex".into(), |_| super::Msg::FileWritten {
            project: 1,
            path: "main.tex".into(),
            written: "new".into(),
            result: Ok(()),
        });
        b.spawn_project(1, |_| -> super::Msg { panic!("unrelated job panic") });

        let mut saw_ok_write = false;
        let mut saw_done_err = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !(saw_ok_write && saw_done_err) && std::time::Instant::now() < deadline {
            let msg =
                b.rx.recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
            if let super::Msg::Project(1, inner) = msg {
                match *inner {
                    super::Msg::FileWritten {
                        path,
                        result: Ok(()),
                        ..
                    } if path == "main.tex" => saw_ok_write = true,
                    super::Msg::Done(Err(_)) => saw_done_err = true,
                    super::Msg::FileWritten {
                        path,
                        result: Err(_),
                        ..
                    } => {
                        panic!("unrelated job leaked write_path for {path}")
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_ok_write && saw_done_err);

        // Dropping a `JobGuard` without calling `send`/`dismiss` (e.g. cancelled before execution)
        // must still emit `FileWritten(Err)` and decrement `project_jobs`.
        let (tx, rx) = std::sync::mpsc::channel();
        let jobs = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::from([(
            7u64, 1usize,
        )])));
        let guard = super::JobGuard {
            jobs: jobs.clone(),
            project: 7,
            tx,
            ctx: eframe::egui::Context::default(),
            write_path: Some("cancelled.tex".into()),
            sent: false,
        };
        drop(guard);
        let msg = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
        assert!(matches!(
            msg,
            super::Msg::Project(7, inner)
                if matches!(
                    *inner,
                    super::Msg::FileWritten {
                        project: 7,
                        ref path,
                        result: Err(_),
                        ..
                    } if path == "cancelled.tex"
                )
        ));
        assert!(jobs.lock().unwrap().is_empty());
    }
}
