//! The app: which screen shows, and what the screens' actions do. This is what App.svelte did.

use crate::backend::{Backend, Msg, Pick, PrefsMsg, UpdateMsg};
use crate::paths::FileKey;
use crate::screens::{
    dialogs, library, onboarding, prefs, relay, report, update, welcome, whats_new,
};
use crate::store::{Dirs, Groups, Recents, Settings};
use crate::theme::{self, Palette};
use crate::widgets;
use crate::workspace::{self, Workspace};
use eframe::egui::{self, FontId};
use lemmata_shell::open_with::Request;
use lemmata_shell::{Event, InstallRequest, TexStatus};

pub struct App {
    dirs: Dirs,
    pub(crate) settings: Settings,
    settings_dirty: Option<std::time::Instant>,
    recents: Recents,
    groups: Groups,
    palette: Palette,
    pub(crate) backend: Backend,
    tex: Option<TexStatus>,
    /// Cached result of `lemmata_tex::tectonic::installed_path().is_some()` so we don't stat disk every frame.
    tectonic_on_disk: Option<bool>,
    checking: bool,
    was_focused: Option<bool>,
    /// The first-run welcome, and its step.
    welcome: Option<usize>,
    onboarding: Option<onboarding::State>,
    /// "Continue without compiling": projects can be edited, nothing compiles until TeX is found.
    without_tex: bool,
    library: library::State,
    open_error: Option<String>,
    no_main_in: Option<String>,
    pub(crate) project: Option<Workspace>,
    /// The latest project open request; older answers are discarded.
    open_generation: u64,
    /// Whether the project being opened is trusted (the answer `open_project_as` went by).
    open_trusted: bool,
    open_request: u64,
    /// Startup has decided between the welcome, the last project and the library.
    started: bool,
    dialog: Option<Dialog>,
    prefs: Option<prefs::Prefs>,
    /// "Report a problem": the system summary and the errors.
    report: Option<(String, String)>,
    /// The one-time privacy card (optional cloud tools): the two switches as the user sets them.
    relay_card: relay::Onboarding,
    /// A crash report the user may send: offered at the start after a crash (when crash reports
    /// are switched on), or inside "Report a problem".
    crash: Option<relay::CrashPrompt>,
    /// A file the OS asked to open, once its project has opened.
    open_file_after: Option<String>,
    /// What's new since the version used last, once after an update.
    whats_new: Vec<&'static whats_new::Release>,
    update: Option<update::Toast>,
    momentum: crate::scroll::Momentum,
    #[cfg(target_os = "linux")]
    pinches: Option<crate::wayland::Pinches>,
    /// When updates were last looked for.
    update_checked: Option<std::time::Instant>,
    quit: Quit,
    /// Leaving the project (the window, the library, another project): the saving or asking
    /// dialog's title, and what happens after.
    leaving: Option<(&'static str, Leaving)>,
    /// Results of app-level filesystem tasks dispatched off the UI thread (`BUG-158`).
    task_tx: std::sync::mpsc::Sender<AppTask>,
    task_rx: std::sync::mpsc::Receiver<AppTask>,
    /// The window was asked to close while another leave flow was still running: close once it ends.
    close_when_left: bool,
    /// The legacy lists still being copied before the store is first read (`SH-18`).
    migrating: Option<crate::migrate::Running>,
}

/// Results of app-level background filesystem work dispatched via `Backend::spawn` (`BUG-158`).
enum AppTask {
    MainCreated(String, Result<(), String>),
    CreatedTrustChecked {
        path: std::path::PathBuf,
        safe_root: Option<String>,
    },
    ExampleTrustChecked {
        dir: std::path::PathBuf,
        safe_root: Option<String>,
    },
    /// The relay answered a crash report the user sent: its id, or what went wrong.
    CrashSent(Result<String, String>),
    /// A folder that would not open is a real folder without a `main.tex`: offer to create one.
    NoMainFound(String),
}

/// Checks on a background thread whether a freshly created/example project is safe to auto-trust.
fn check_made_safe(dir: &std::path::Path) -> Option<String> {
    let p = lemmata_project::Project::open(dir).ok()?;
    (!lemmata_project::runs_programs(&p.root, &p.config))
        .then(|| p.root.to_string_lossy().into_owned())
}

/// What runs once the window has closed: an installed update (main.rs starts it).
pub static AFTER_EXIT: std::sync::Mutex<Option<lemmata_shell::update::AfterExit>> =
    std::sync::Mutex::new(None);

const LEAVE_PROJECT: &str = "Close the project?";

/// Automatic update checks, every six hours.
const UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Closing the window with unsaved files (App.svelte onCloseRequested).
#[derive(Default, PartialEq)]
enum Quit {
    #[default]
    No,
    /// Saving first; the window closes once everything is on disk.
    Saving,
    /// Asking: these files aren't saved (and why, when saving failed).
    Asking(Vec<FileKey>, Option<String>),
    /// Closing now.
    Closing,
}

/// What follows once the open project is closed, everything saved or let go.
type Then = Box<dyn FnOnce(&mut App)>;

/// Next action queued while an open project finishes saving and closes (BUG-019).
enum Leaving {
    /// Open another project once the current workspace has finished writing and closed.
    OpenProject {
        path: std::path::PathBuf,
        trusted: Option<bool>,
        open_file_after: Option<String>,
    },
    /// Any other continuation (return to library, close window, open start-screen dialog).
    Then(Then),
}

/// The dialog open over the welcome or the library.
enum Dialog {
    NewProject(Box<dialogs::NewProject>),
    Clone(dialogs::Clone),
    Import(dialogs::Import),
    SaveTemplate(dialogs::SaveTemplate),
    Trust(dialogs::Trust),
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let dirs = Dirs::system();
        // The one-time copy of the Tauri lists runs on a worker, so the first frame is not
        // held up by the search and the SQLite read: the window shows a brief state instead
        // and the store is read when the copy is done (`SH-18`).
        let migrating = crate::migrate::start(&dirs);
        #[allow(unused_mut)]
        let mut app = Self::with_dirs_migration(cc, dirs, migrating);
        #[cfg(target_os = "linux")]
        {
            app.pinches = crate::wayland::listen(cc, &cc.egui_ctx);
        }
        app
    }

    /// [`App::new`] with a store that needs nothing copied (tests).
    #[cfg(test)]
    pub fn with_dirs(cc: &eframe::CreationContext<'_>, dirs: Dirs) -> Self {
        Self::with_dirs_migration(cc, dirs, None)
    }

    fn with_dirs_migration(
        cc: &eframe::CreationContext<'_>,
        dirs: Dirs,
        migrating: Option<crate::migrate::Running>,
    ) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        let settings = Settings::load(&dirs);
        let damaged = settings.damaged;
        let kept = settings.keep_file;
        let palette = palette_for(&cc.egui_ctx, &settings);
        theme::apply(&cc.egui_ctx, &palette);
        theme::reduce_motion(&cc.egui_ctx, settings.reduce_motion);
        cc.egui_ctx
            .set_zoom_factor(settings.ui_zoom.clamp(0.5, 3.0) as f32);
        let backend = Backend::new(cc.egui_ctx.clone(), &dirs);
        // Tests never reach the live collection: a refused connection fails at once, so the
        // dialog's "couldn't reach the collection" state is deterministic.
        #[cfg(test)]
        backend.shell.set_templates_base("http://127.0.0.1:9/");
        #[cfg(not(debug_assertions))]
        {
            // Later launches hand their files and links to this one, which comes to the front.
            let (shell, ctx) = (backend.shell.clone(), cc.egui_ctx.clone());
            let _ = crate::instance::listen(&dirs.cache, move |args, cwd| {
                shell.on_second_launch(&args, &cwd);
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            });
            crate::jobs::spawn_detached(crate::jobs::Lane::Slow, crate::instance::register_scheme);
        }
        #[cfg(target_os = "macos")]
        {
            let (shell, ctx) = (backend.shell.clone(), cc.egui_ctx.clone());
            crate::macos::on_opened(move |urls| {
                shell.on_opened(&urls);
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            });
        }
        let tex_dir = settings.tex_dir.clone();
        backend.spawn(move |shell| Msg::Tex(shell.tex_status(tex_dir)));
        let (task_tx, task_rx) = std::sync::mpsc::channel();
        // Read the store only after the legacy copy: an early read would miss it and the
        // first save would overwrite the migrated lists (`SH-18`).
        let (recents, groups) = if migrating.is_some() {
            (Recents::default(), Groups::default())
        } else {
            (Recents::load(&dirs), Groups::load(&dirs))
        };
        let mut app = Self {
            recents,
            groups,
            dirs,
            settings,
            settings_dirty: None,
            palette,
            backend,
            tex: None,
            tectonic_on_disk: None,
            checking: true,
            was_focused: None,
            welcome: None,
            onboarding: None,
            without_tex: false,
            library: library::State::default(),
            open_error: damaged.then(|| {
                if kept {
                    "Your settings file couldn't be read, so Lemmata started with the defaults. The file is left untouched: it is only replaced once it can be read again.".to_owned()
                } else {
                    "Some of your settings couldn't be read, so those are back at their defaults. The old file is kept beside them as settings.json.bak.".to_owned()
                }
            }),
            no_main_in: None,
            project: None,
            open_generation: 0,
            open_trusted: false,
            open_request: 0,
            started: false,
            dialog: None,
            prefs: None,
            report: None,
            relay_card: relay::Onboarding::default(),
            crash: None,
            open_file_after: None,
            whats_new: Vec::new(),
            update: None,
            momentum: Default::default(),
            #[cfg(target_os = "linux")]
            pinches: None,
            update_checked: None,
            quit: Quit::No,
            leaving: None,
            task_tx,
            task_rx,
            close_when_left: false,
            migrating,
        };
        if app.migrating.is_none() {
            app.started = true;
            app.start();
        }
        app
    }

    fn save_settings(&mut self, ctx: &egui::Context) {
        self.settings_dirty = Some(std::time::Instant::now());
        if let Some(ws) = &mut self.project {
            ws.saves.buffers.autosave_ms = self.settings.autosave_ms.max(0.0) as u64;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        theme::reduce_motion(ctx, self.settings.reduce_motion);
        let palette = palette_for(ctx, &self.settings);
        if palette != self.palette {
            self.palette = palette;
            theme::apply(ctx, &palette);
        }
    }

    fn flush_settings(&mut self) {
        if self.settings_dirty.take().is_none() || self.settings.keep_file {
            // An unreadable settings file is left alone; the startup banner already says why.
            return;
        }
        if let Err(e) = self.settings.save(&self.dirs) {
            // A full disk or a read-only config folder must not lose the change without a word.
            let text = format!("Your settings couldn't be saved: {e}.");
            if self.open_error.as_deref() != Some(text.as_str()) {
                self.open_error = Some(text);
            }
        }
    }

    /// Saves the settings now; a failure shows in the error bar instead of being dropped.
    fn persist_settings(&mut self) {
        if self.settings.keep_file {
            return;
        }
        if let Err(e) = self.settings.save(&self.dirs) {
            let text = format!("Your settings couldn't be saved: {e}.");
            if self.open_error.as_deref() != Some(text.as_str()) {
                self.open_error = Some(text);
            }
        }
    }

    fn focus_changed(&mut self, focused: Option<bool>) {
        if focused == Some(true)
            && self.was_focused == Some(false)
            && !self.tex.as_ref().is_some_and(|t| t.detection.ready)
            && !self.checking
        {
            self.recheck(None);
        }
        if focused.is_some() {
            self.was_focused = focused;
        }
    }

    fn recheck(&mut self, dir: Option<String>) {
        self.checking = true;
        self.backend
            .spawn(move |shell| Msg::Tex(shell.tex_status(dir)));
    }

    /// Persists trust for a project that an off-thread `check_made_safe` check confirmed runs no programs.
    fn apply_safe_trust(&mut self, safe_root: Option<String>) {
        if let Some(root) = safe_root {
            self.settings.set_trust(&root, Some(true));
            self.persist_settings();
        }
    }

    /// A folder that failed to open for want of a main document can get one. Whether it is such
    /// a folder is checked on the I/O lane: it may sit on a slow or stale mount.
    fn probe_no_main(&self, ctx: &egui::Context, dir: std::path::PathBuf) {
        let (tx, ctx) = (self.task_tx.clone(), ctx.clone());
        let _ = crate::jobs::submit(crate::jobs::Lane::Io, move || {
            if dir.is_dir() && !dir.join("main.tex").exists() {
                let _ = tx.send(AppTask::NoMainFound(dir.to_string_lossy().into_owned()));
                ctx.request_repaint();
            }
        });
    }

    fn on_app_task(&mut self, task: AppTask) {
        match task {
            AppTask::NoMainFound(path) => {
                // Only the library offers it, and only for the error still on screen.
                if self.project.is_none() && self.open_error.is_some() {
                    self.no_main_in = Some(path);
                }
            }
            AppTask::MainCreated(dir, Ok(())) => {
                self.no_main_in = None;
                self.open_error = None;
                self.open_project(dir);
            }
            AppTask::MainCreated(_, Err(e)) => {
                self.open_error = Some(e);
            }
            AppTask::CreatedTrustChecked { path, safe_root } => {
                self.apply_safe_trust(safe_root);
                self.added(vec![path.to_string_lossy().into_owned()]);
            }
            AppTask::ExampleTrustChecked { dir, safe_root } => {
                self.apply_safe_trust(safe_root);
                self.open_project(dir.to_string_lossy().into_owned());
            }
            AppTask::CrashSent(result) => {
                let dir = crate::crash::log_dir(&self.dirs.data);
                if let Some(c) = &mut self.crash {
                    c.state = match result {
                        Ok(_) => {
                            // Sent: it is not offered again at the next start.
                            crate::crash::mark_answered(&dir, &c.file);
                            relay::SendState::Sent
                        }
                        Err(e) => relay::SendState::Failed(e),
                    };
                }
            }
        }
    }

    /// Whether the one-time privacy card is due: not on top of the welcome, the TeX setup or the
    /// what's-new window, and only once the start has decided what to show. That includes the TeX
    /// check: shown before its answer, the card vanished under the TeX setup on a machine without
    /// TeX, and a click on it went nowhere.
    fn relay_card_due(&self) -> bool {
        self.started
            && !self.checking
            && !self.settings.relay_onboarding_seen
            && self.welcome.is_none()
            && !self.onboarding_shown()
            && self.whats_new.is_empty()
    }

    /// Whether the TeX setup fills the window. `onboarding` keeps its state after "Continue
    /// without compiling" or once a project is open, where the screen is no longer drawn: gating
    /// on `onboarding.is_some()` alone hid the privacy card for good on a machine without TeX.
    fn onboarding_shown(&self) -> bool {
        self.onboarding.is_some() && !self.without_tex && self.project.is_none()
    }

    /// Whether the startup crash dialog is up: a crash report to answer, after the other first
    /// things (the welcome, what's new, the privacy card).
    fn startup_crash_open(&self) -> bool {
        self.crash.as_ref().is_some_and(|c| !c.in_report)
            && self.started
            && self.welcome.is_none()
            && self.whats_new.is_empty()
            && !self.relay_card_due()
    }

    /// At the start: a crash report the user has not answered yet, if they switched crash reports
    /// on. Nothing is read or built when they have not.
    fn offer_crash_report(&mut self) {
        if !self.settings.crash_reporting_enabled || self.crash.is_some() {
            return;
        }
        let dir = crate::crash::log_dir(&self.dirs.data);
        if let Some((file, text)) = crate::crash::unreported(&dir)
            && let Some(payload) = crate::crash::relay_payload(&text, None)
        {
            self.crash = Some(relay::CrashPrompt::new(
                file,
                &payload,
                dir.display().to_string(),
                false,
            ));
        }
    }

    /// The newest report, inside "Report a problem", when crash reports are switched on.
    fn crash_for_report(&mut self, log: &str) {
        if !self.settings.crash_reporting_enabled || self.crash.is_some() {
            return;
        }
        let dir = crate::crash::log_dir(&self.dirs.data);
        if let Some((file, text)) = crate::crash::newest_report(&dir)
            && let Some(payload) = crate::crash::relay_payload(&text, Some(log))
        {
            self.crash = Some(relay::CrashPrompt::new(
                file,
                &payload,
                dir.display().to_string(),
                true,
            ));
        }
    }

    fn on_crash_out(&mut self, ctx: &egui::Context, out: relay::CrashOut) {
        let dir = crate::crash::log_dir(&self.dirs.data);
        match out {
            relay::CrashOut::Send => {
                let Some(c) = &mut self.crash else { return };
                if !c.can_send() {
                    return;
                }
                c.state = relay::SendState::Sending;
                let (json, relay_url) = (c.json.clone(), self.settings.relay_base());
                let (tx, ctx) = (self.task_tx.clone(), ctx.clone());
                self.backend.runtime_handle().spawn(async move {
                    let sent = match lemmata_relay::Client::new(&relay_url) {
                        Ok(client) => client.post_crash(&json).await,
                        Err(e) => Err(e),
                    };
                    let _ = tx.send(AppTask::CrashSent(sent.map_err(|e| e.to_string())));
                    ctx.request_repaint();
                });
            }
            relay::CrashOut::Decline | relay::CrashOut::Close => {
                // Answered: it stays on this computer and is not asked about again.
                if let Some(c) = self.crash.take()
                    && !c.in_report
                {
                    crate::crash::mark_answered(&dir, &c.file);
                }
            }
            relay::CrashOut::OpenPrivacy => {
                self.open_web(lemmata_relay::privacy_url(&self.settings.relay_base()))
            }
            relay::CrashOut::OpenFolder => {
                self.backend.spawn(move |_| {
                    Msg::Done(
                        open::that(&dir).map_err(|e| format!("Could not open the folder: {e}")),
                    )
                });
            }
        }
    }

    fn open_web(&self, url: String) {
        self.backend
            .spawn(move |shell| Msg::Done(shell.open_url(url)));
    }

    /// Opens the project in `path`, first asking whether to trust it when the user hasn't said.
    fn open_project(&mut self, path: String) {
        self.open_project_as(path, None);
    }

    /// `trusted`: the answer, when it is already known (just given, or a project Lemmata made).
    fn open_project_as(&mut self, path: String, trusted: Option<bool>) {
        // Already leaving an open project: don't stack a Trust modal or clobber `open_file_after`.
        if self.project.is_some() && self.leaving.is_some() {
            return;
        }
        let root = lemmata_project::canonical(std::path::Path::new(&path))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.clone());
        let Some(trusted) = trusted.or_else(|| self.settings.trust_of(&root)) else {
            // Nothing of the project is read or run until the user answers.
            self.dialog = Some(Dialog::Trust(dialogs::Trust { path, root }));
            return;
        };
        if self.project.is_some() {
            // Always leave (save & close) the open project *before* `shell.open_project`
            // swaps the active project generation, so saves are never dropped (BUG-019).
            let open_file_after = self.open_file_after.take();
            self.leave(
                LEAVE_PROJECT,
                Leaving::OpenProject {
                    path: std::path::PathBuf::from(path),
                    trusted: Some(trusted),
                    open_file_after,
                },
            );
            return;
        }
        self.open_error = None;
        self.no_main_in = None;
        let generation = self.backend.next_project();
        self.open_generation = generation;
        self.open_trusted = trusted;
        let p = path.clone();
        self.backend.spawn(move |shell| {
            Msg::Project(
                generation,
                Box::new(Msg::Opened(
                    p.clone(),
                    shell.open_project(generation, p, trusted),
                )),
            )
        });
    }

    fn handle_request(&mut self, request: Request) {
        match request {
            Request::Open(target) => {
                self.open_request += 1;
                let request = self.open_request;
                self.open_error = None;
                self.no_main_in = None;
                self.backend.spawn(move |_| {
                    let result = lemmata_project::Project::open_with_tree(&target.project_root)
                        .map(|_| ())
                        .map_err(|e| e.to_string());
                    Msg::OpenPreflight(request, target, result)
                });
            }
            // The dialogs live on the start screen: the project closes (saving) first.
            Request::Clone { url } => self.leave(
                LEAVE_PROJECT,
                Leaving::Then(Box::new(move |app| app.open_clone_dialog(url))),
            ),
            Request::NewProject { template } => self.leave(
                LEAVE_PROJECT,
                Leaving::Then(Box::new(move |app| app.open_new_project(template))),
            ),
        }
    }

    /// A sensible place for new projects: next to the last one, else Documents.
    fn default_parent(&self) -> String {
        match self.recents.0.first() {
            Some(r) => {
                let p = r.path.trim_end_matches(['/', '\\']);
                p.rfind(['/', '\\'])
                    .map_or(String::new(), |i| p[..i].to_owned())
            }
            None => dirs::document_dir()
                .map(|d| d.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    fn open_clone_dialog(&mut self, url: String) {
        if matches!(self.dialog, Some(Dialog::Trust(_))) {
            self.open_file_after = None;
        }
        let probe = std::sync::Arc::new(std::sync::Mutex::new(None));
        let probe_bg = probe.clone();
        let shell = self.backend.shell.clone();
        let ctx = self.backend.ctx().clone();
        // The keyring can wait on a desktop prompt: the slow lane, not the UI thread.
        crate::jobs::spawn_detached(crate::jobs::Lane::Slow, move || {
            let has = shell.overleaf_has_token().has_token;
            if let Ok(mut g) = probe_bg.lock() {
                *g = Some(has);
            }
            ctx.request_repaint();
        });
        self.dialog = Some(Dialog::Clone(
            dialogs::Clone::new(self.default_parent(), url).with_token_probe(probe),
        ));
    }

    fn open_new_project(&mut self, initial: String) {
        if matches!(self.dialog, Some(Dialog::Trust(_))) {
            self.open_file_after = None;
        }
        self.dialog = Some(Dialog::NewProject(Box::new(dialogs::NewProject::new(
            self.default_parent(),
            initial,
        ))));
        // The list on disk first, then the collection's templates arrive in the background.
        self.backend
            .spawn(|shell| Msg::Templates(shell.list_templates(), None));
        self.backend.spawn_async(|shell| async move {
            let refreshed = shell.refresh_templates().await.map(|_| ());
            Msg::Templates(shell.list_templates(), Some(refreshed))
        });
    }

    /// New, cloned and imported projects land in the folder the library shows, and open.
    fn added(&mut self, paths: Vec<String>) {
        self.recents.remember_all(&paths, now_ms());
        self.recents.save(&self.dirs);
        if self.library.file(&mut self.groups, &paths) {
            self.groups.save(&self.dirs);
        }
        self.welcome = None;
        if !self.settings.first_run_done {
            self.settings.first_run_done = true;
            self.persist_settings();
        }
        if paths.len() == 1 {
            self.open_project(paths[0].clone());
        } else {
            self.library.toast = Some((
                format!("Imported {} projects.", paths.len()),
                std::time::Instant::now(),
            ));
        }
    }

    /// A clone left with Cancel that finished anyway: listed in the library, not opened.
    fn cloned_after_cancel(&mut self, path: String) {
        let paths = [path];
        self.recents.remember_all(&paths, now_ms());
        self.recents.save(&self.dirs);
        if self.library.file(&mut self.groups, &paths) {
            self.groups.save(&self.dirs);
        }
    }

    fn on_dialog_msg(&mut self, msg: Msg) -> Option<Msg> {
        let d = self.dialog.as_mut();
        match (msg, d) {
            (Msg::Templates(list, refreshed), Some(Dialog::NewProject(st))) => {
                let first = st.templates.is_empty();
                if let Ok(list) = list {
                    st.set_templates(list, first);
                }
                if let Some(r) = refreshed {
                    st.online_loading = false;
                    st.online_error = r.err();
                }
            }
            (Msg::TemplateDeleted(id, r), Some(Dialog::NewProject(st))) => match r {
                Ok(()) => st.removed(&id),
                Err(e) => st.error = Some(e),
            },
            (Msg::Created(r), Some(Dialog::NewProject(st))) => match r {
                Ok(path) => {
                    self.dialog = None;
                    let tx = self.task_tx.clone();
                    self.backend.spawn(move |_| {
                        let safe_root = check_made_safe(&path);
                        let _ = tx.send(AppTask::CreatedTrustChecked { path, safe_root });
                        Msg::Done(Ok(()))
                    });
                }
                Err(e) => {
                    st.busy = false;
                    st.error = Some(e);
                }
            },
            (Msg::Cloned(r), Some(Dialog::Clone(st))) => match r {
                Ok(path) => {
                    self.dialog = None;
                    self.added(vec![path]);
                }
                Err(e) => {
                    st.busy = false;
                    st.error = Some(e);
                }
            },
            (Msg::ZipInfo(r), Some(Dialog::Import(st))) => match r {
                Ok(info) => st.set_info(info),
                Err(e) => st.error = Some(e),
            },
            (Msg::Imported(r), Some(Dialog::Import(st))) => match r {
                Ok(paths) => {
                    self.dialog = None;
                    self.added(
                        paths
                            .iter()
                            .map(|p| p.to_string_lossy().into_owned())
                            .collect(),
                    );
                }
                Err(e) => {
                    st.busy = false;
                    st.error = Some(e);
                }
            },
            (Msg::TemplateSaved(path, trash, r), Some(Dialog::SaveTemplate(st))) => match r {
                Ok(_) => {
                    let name = st.name.trim().to_owned();
                    self.dialog = None;
                    self.library.template_note = Some((
                        format!(
                            "Template “{name}” saved. It's offered under My templates when you create a project."
                        ),
                        std::time::Instant::now(),
                    ));
                    if trash {
                        self.library.deleting = Some(library::Deleting {
                            path: path.clone(),
                            busy: true,
                            error: None,
                        });
                        self.backend.spawn(move |shell| {
                            Msg::Trashed(path.clone(), shell.trash_project(path))
                        });
                    }
                }
                Err(e) => {
                    st.busy = false;
                    st.error = Some(e);
                }
            },
            (Msg::Picked(Pick::Parent, Some(dir)), Some(d)) => {
                let dir = dir.to_string_lossy().into_owned();
                match d {
                    Dialog::NewProject(st) => st.parent = dir,
                    Dialog::Clone(st) => st.parent = dir,
                    Dialog::Import(st) => st.parent = dir,
                    Dialog::SaveTemplate(_) | Dialog::Trust(_) => {}
                }
            }
            (Msg::Cloned(Ok(path)), _) => self.cloned_after_cancel(path),
            // A dialog closed since: its answer has nowhere to go.
            (
                Msg::Templates(..)
                | Msg::TemplateDeleted(..)
                | Msg::Created(_)
                | Msg::Cloned(_)
                | Msg::ZipInfo(_)
                | Msg::Imported(_)
                | Msg::TemplateSaved(..)
                | Msg::Picked(Pick::Parent, _),
                _,
            ) => {}
            (other, _) => return Some(other),
        }
        None
    }

    fn show_dialog(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let Some(d) = &mut self.dialog else { return };
        let action = match d {
            Dialog::NewProject(st) => dialogs::new_project(ctx, &p, st),
            Dialog::Clone(st) => dialogs::clone(ctx, &p, st),
            Dialog::Import(st) => dialogs::import(ctx, &p, st),
            Dialog::SaveTemplate(st) => dialogs::save_template(ctx, &p, st),
            Dialog::Trust(st) => dialogs::trust(ctx, &p, st),
        };
        let Some(action) = action else { return };
        match (action, d) {
            // The job goes on and its result has nowhere to go once the dialog is gone.
            // Cloning can still be cancelled while busy: if it finishes, `cloned_after_cancel`
            // adds it to the library without opening it.
            (dialogs::Action::Close, Dialog::NewProject(st)) if st.busy => {}
            (
                dialogs::Action::Close,
                Dialog::Import(dialogs::Import { busy: true, .. })
                | Dialog::SaveTemplate(dialogs::SaveTemplate { busy: true, .. }),
            ) => {}
            (dialogs::Action::Close, Dialog::Trust(_)) => {
                self.dialog = None;
                self.open_file_after = None;
            }
            (dialogs::Action::Close, _) => self.dialog = None,
            (dialogs::Action::Trust(trusted), Dialog::Trust(st)) => {
                let (path, root) = (st.path.clone(), st.root.clone());
                self.dialog = None;
                self.settings.set_trust(&root, Some(trusted));
                self.persist_settings();
                self.open_project_as(path, Some(trusted));
            }
            (dialogs::Action::Trust(_), _) | (dialogs::Action::Submit, Dialog::Trust(_)) => {}
            (dialogs::Action::ChooseParent, _) => self.backend.pick(Pick::Parent),
            (dialogs::Action::DeleteTemplate(id), _) => {
                self.backend.spawn(move |shell| {
                    Msg::TemplateDeleted(id.clone(), shell.delete_template(id))
                });
            }
            (dialogs::Action::RetryOnline, _) => {
                self.backend.spawn_async(|shell| async move {
                    let refreshed = shell.refresh_templates().await.map(|_| ());
                    Msg::Templates(shell.list_templates(), Some(refreshed))
                });
            }
            (dialogs::Action::Submit, Dialog::NewProject(st)) => {
                st.busy = true;
                st.error = None;
                let (t, parent, name) = (st.chosen.clone(), st.parent.clone(), st.name.clone());
                self.backend
                    .spawn(move |shell| Msg::Created(shell.create_project(t, parent, name)));
            }
            (dialogs::Action::Submit, Dialog::Clone(st)) => {
                st.busy = true;
                st.error = None;
                let (url, parent, name) = (st.url.clone(), st.parent.clone(), st.name());
                let overleaf = dialogs::is_overleaf(&url);
                let token = st.submitted_token();
                self.backend.spawn_async(move |shell| async move {
                    if overleaf {
                        if let Some(tok) = token {
                            let sh = shell.clone();
                            let saved =
                                tokio::task::spawn_blocking(move || sh.overleaf_set_token(tok))
                                    .await
                                    .map_err(|e| e.to_string())
                                    .and_then(|r| r);
                            if let Err(e) = saved {
                                return Msg::Cloned(Err(e));
                            }
                        }
                        Msg::Cloned(shell.overleaf_clone(url, parent, name).await)
                    } else {
                        Msg::Cloned(shell.git_clone(url, parent, name).await)
                    }
                });
            }
            (dialogs::Action::Submit, Dialog::Import(st)) => {
                st.busy = true;
                st.error = None;
                let (zip, parent, name) = (st.zip.clone(), st.parent.clone(), st.name.clone());
                self.backend.spawn(move |shell| {
                    Msg::Imported(shell.import_overleaf_zip(zip, parent, name))
                });
            }
            (dialogs::Action::Submit, Dialog::SaveTemplate(st)) => {
                st.busy = true;
                st.error = None;
                let (path, name, desc, trash) = (
                    st.path.clone(),
                    st.name.clone(),
                    st.description.clone(),
                    st.trash,
                );
                self.backend.spawn(move |shell| {
                    Msg::TemplateSaved(
                        path.clone(),
                        trash,
                        shell.save_as_template(path, name, desc),
                    )
                });
            }
        }
    }

    fn on_msg(&mut self, ctx: &egui::Context, msg: Msg) {
        let msg = match msg {
            Msg::Project(generation, inner) if matches!(&*inner, Msg::Opened(..)) => {
                if generation != self.open_generation {
                    return;
                }
                *inner
            }
            other => other,
        };
        let Some(msg) = self.on_dialog_msg(msg) else {
            return;
        };
        // The open project's answers go to it.
        let msg = match &mut self.project {
            Some(ws) => {
                ws.saves.buffers.autosave_ms = self.settings.autosave_ms.max(0.0) as u64;
                match ws.on_msg(&self.backend, &self.settings, msg) {
                    Some(m) => m,
                    None => return,
                }
            }
            None => msg,
        };
        match msg {
            Msg::OpenPreflight(request, target, Ok(())) if request == self.open_request => {
                self.leave(
                    LEAVE_PROJECT,
                    Leaving::OpenProject {
                        path: target.project_root,
                        trusted: None,
                        open_file_after: target.file,
                    },
                );
            }
            Msg::OpenPreflight(request, target, Err(e)) if request == self.open_request => {
                self.open_file_after = None;
                if e.contains("main") {
                    self.probe_no_main(ctx, target.project_root.clone());
                }
                // Only the library shows these: with a project open, say it there.
                match &mut self.project {
                    Some(ws) => ws.notice(e, workspace::Tone::Error),
                    None => self.open_error = Some(e),
                }
            }
            Msg::Tex(status) => {
                self.tectonic_on_disk = None;
                self.checking = false;
                if status.detection.ready {
                    self.onboarding = None;
                } else if let Some(o) = &mut self.onboarding {
                    o.refresh(&status);
                } else {
                    self.onboarding = Some(onboarding::State::new(&status));
                }
                self.tex = Some(status);
            }
            Msg::Opened(path, Ok(info)) => {
                if self.quit == Quit::Closing {
                    return;
                }
                self.recents.remember(&path, now_ms());
                self.recents.save(&self.dirs);
                // `open_project_as` always leaves any open project *before* calling
                // `shell.open_project`. Never call `leave()` here: `shell.current_project()`
                // has already swapped to the new generation, so saves for an old workspace
                // would be rejected and deadlock `Quit::Saving` (BUG-019).
                if self.project.is_some() {
                    self.teardown_project();
                    self.quit = Quit::No;
                    self.leaving = None;
                }
                self.opened(info);
            }
            Msg::Opened(path, Err(e)) => {
                self.open_file_after = None;
                // A folder without a main document can get one.
                if e.contains("main") {
                    self.probe_no_main(ctx, std::path::PathBuf::from(&path));
                }
                self.open_error = Some(e);
            }
            Msg::Picked(Pick::ProjectFolder, Some(dir)) => {
                let dir = dir.to_string_lossy().into_owned();
                self.welcome = None;
                if !self.settings.first_run_done {
                    self.settings.first_run_done = true;
                    self.persist_settings();
                }
                // A project already in the library stays in its folder.
                let known = self.recents.0.iter().any(|r| r.path == dir)
                    || self.groups.members.contains_key(&dir);
                if !known
                    && self
                        .library
                        .file(&mut self.groups, std::slice::from_ref(&dir))
                {
                    self.groups.save(&self.dirs);
                }
                // The dialog can answer while a project is open: that one is saved and closed first.
                if self.project.is_some() {
                    self.leave(
                        LEAVE_PROJECT,
                        Leaving::OpenProject {
                            path: std::path::PathBuf::from(dir),
                            trusted: None,
                            open_file_after: None,
                        },
                    );
                } else {
                    self.open_project(dir);
                }
            }
            Msg::Picked(Pick::TexFolder, Some(dir)) => {
                let dir = dir.to_string_lossy().into_owned();
                self.settings.tex_dir = Some(dir.clone());
                self.save_settings(ctx);
                self.recheck(Some(dir));
            }
            Msg::Picked(Pick::OverleafZip, Some(zip)) => {
                let zip = zip.to_string_lossy().into_owned();
                self.dialog = Some(Dialog::Import(dialogs::Import::new(
                    zip.clone(),
                    self.default_parent(),
                )));
                self.backend
                    .spawn(move |shell| Msg::ZipInfo(shell.inspect_zip(zip)));
            }
            Msg::Picked(..) => {}
            Msg::Cloned(Ok(path)) => self.cloned_after_cancel(path),
            // Dialog answers arrive here only when no dialog is open.
            Msg::Templates(..)
            | Msg::TemplateDeleted(..)
            | Msg::Created(_)
            | Msg::Cloned(_)
            | Msg::ZipInfo(_)
            | Msg::Imported(_)
            | Msg::TemplateSaved(..) => {}
            Msg::Trashed(path, Ok(())) => {
                self.library.deleting = None;
                self.library.thumbs.remove(&path);
                self.groups.forget(&path);
                self.groups.save(&self.dirs);
                self.recents.forget(&path);
                self.recents.save(&self.dirs);
                // A project put in the same folder later must be asked about again.
                self.settings.set_trust(&path, None);
                self.persist_settings();
            }
            Msg::Trashed(path, Err(e)) => {
                self.library.deleting = Some(library::Deleting {
                    path,
                    busy: false,
                    error: Some(e),
                });
            }
            Msg::Tectonic(r) => {
                self.tectonic_on_disk = None;
                if let Some(o) = &mut self.onboarding {
                    o.installing = false;
                    o.tectonic_error = r.as_ref().err().cloned();
                }
                if r.is_ok() {
                    self.recheck(None);
                }
            }
            Msg::Terminal(r) => {
                if let Some(o) = &mut self.onboarding {
                    o.terminal_error = r.err();
                }
            }
            Msg::Example(Ok(dir)) => {
                let tx = self.task_tx.clone();
                self.backend.spawn(move |_| {
                    let safe_root = check_made_safe(&dir);
                    let _ = tx.send(AppTask::ExampleTrustChecked { dir, safe_root });
                    Msg::Done(Ok(()))
                });
            }
            Msg::Example(Err(e)) => self.open_error = Some(e),
            Msg::Event(Event::OpenRequest(r)) => {
                if !self.settings.first_run_done {
                    self.settings.first_run_done = true;
                    self.save_settings(ctx);
                }
                self.welcome = None;
                self.handle_request(r);
            }
            Msg::Done(Err(e)) => {
                if self.checking && (self.tex.is_none() || self.project.is_none()) {
                    self.checking = false;
                }
                match &mut self.project {
                    Some(ws) => ws.notice(e, workspace::Tone::Error),
                    // No project yet (one that is opening): the start screen shows it.
                    None => self.open_error = Some(e),
                }
            }
            Msg::Event(_) | Msg::Done(Ok(())) => {}
            // Answers for a project that has closed since.
            Msg::FileRead(..)
            | Msg::DiskText(..)
            | Msg::FileWritten { .. }
            | Msg::Analysis(..)
            | Msg::Info(_)
            | Msg::Built(..)
            | Msg::Pdf { .. }
            | Msg::EarlyPdf { .. }
            | Msg::Synced(_)
            | Msg::SourceHit(_)
            | Msg::Log(..)
            | Msg::Cleaned(_)
            | Msg::SaveTo(..)
            | Msg::Exported(..)
            | Msg::PackageAdded(_)
            | Msg::Viewed(..)
            | Msg::Packages(_)
            | Msg::HasPackage(..)
            | Msg::LspStarted(_)
            | Msg::LspLost(_)
            | Msg::SpellLoaded(..)
            | Msg::Dictionary(_)
            | Msg::SpellDownloaded(..)
            | Msg::GrammarFound(..)
            | Msg::Apply(..)
            | Msg::Project(..) => {}
            Msg::OpenPreflight(..) => {}
            Msg::Prefs(m) => self.on_prefs_msg(ctx, m),
            Msg::Update(m) => self.on_update_msg(ctx, m),
        }
    }

    fn check_updates(&mut self, asked: bool) {
        self.update_checked = Some(std::time::Instant::now());
        let beta = self.settings.beta_updates;
        self.backend.spawn_async(move |_| async move {
            let r = lemmata_shell::update::check(env!("CARGO_PKG_VERSION"), beta).await;
            Msg::Update(UpdateMsg::Checked(asked, r))
        });
    }

    fn on_update_msg(&mut self, ctx: &egui::Context, m: UpdateMsg) {
        match m {
            UpdateMsg::Checked(asked, r) => {
                let text = match r {
                    Ok(None) => "Lemmata is up to date.".to_owned(),
                    Ok(Some(u)) => {
                        let text = format!("Lemmata {} is available.", u.version);
                        if self.update.as_ref().is_none_or(|t| t.progress.is_none()) {
                            self.update = Some(update::Toast {
                                update: u,
                                progress: None,
                                error: None,
                            });
                        }
                        text
                    }
                    // Automatic checks fail quietly (offline, a package-manager install).
                    Err(e) => format!("Couldn't check for updates: {e}"),
                };
                if asked && let Some(st) = &mut self.prefs {
                    st.checking_updates = false;
                    st.update_message = Some(text);
                }
            }
            UpdateMsg::Progress(f) => {
                if let Some(t) = &mut self.update {
                    t.progress = Some(f);
                }
            }
            UpdateMsg::Ready(Ok(after)) => {
                // Quitting saves everything first; main.rs then starts the new version.
                if let Ok(mut a) = AFTER_EXIT.lock() {
                    *a = Some(after);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            UpdateMsg::Ready(Err(e)) => {
                if let Some(t) = &mut self.update {
                    t.progress = None;
                    t.error = Some(e);
                }
            }
        }
    }

    fn show_update(&mut self, ctx: &egui::Context) {
        if !cfg!(test)
            && self.settings.check_for_updates
            && self.update.is_none()
            && self
                .update_checked
                .is_none_or(|t| t.elapsed() > UPDATE_INTERVAL)
        {
            self.check_updates(false);
        }
        let Some(t) = &mut self.update else { return };
        let bottom_offset = if self.project.as_ref().is_some_and(|w| !w.notices.is_empty())
            || self.library.has_toast()
        {
            64.0
        } else {
            0.0
        };
        match update::show(ctx, &self.palette, t, bottom_offset) {
            None => {}
            Some(update::Out::Later) => self.update = None,
            Some(update::Out::Install) => {
                t.progress = Some(0.0);
                t.error = None;
                let (u, send) = (t.update.clone(), self.backend.sender());
                self.backend.spawn_async(move |_| async move {
                    let progress = |f| send(Msg::Update(UpdateMsg::Progress(f)));
                    let r = lemmata_shell::update::install(&u, progress).await;
                    Msg::Update(UpdateMsg::Ready(r))
                });
            }
        }
    }

    fn open_prefs(&mut self) {
        let mut st = prefs::Prefs::default();
        let op = st.begin_personal_words_op();
        self.prefs = Some(st);
        self.backend.spawn(|shell| {
            Msg::Prefs(PrefsMsg::Dictionaries(
                shell.spell_available().unwrap_or_default(),
            ))
        });
        self.backend.spawn(move |shell| {
            Msg::Prefs(PrefsMsg::PersonalWords {
                op,
                removed: false,
                result: shell.spell_user_words(),
            })
        });
    }

    fn on_prefs_msg(&mut self, ctx: &egui::Context, m: PrefsMsg) {
        let Some(st) = &mut self.prefs else {
            // Preferences were closed meanwhile: completed dictionary ops still take effect.
            match m {
                PrefsMsg::Downloaded(code, Ok(())) => self.dictionary_ready(ctx, code),
                PrefsMsg::PersonalWords {
                    removed: true,
                    result: Ok(_),
                    ..
                } => {
                    if let Some(ws) = &mut self.project {
                        ws.spelling.checks.spell.invalidate();
                    }
                }
                _ => {}
            }
            return;
        };
        match m {
            PrefsMsg::Dictionaries(d) => st.dicts = d,
            PrefsMsg::Downloaded(code, Ok(())) => {
                st.downloading = None;
                self.dictionary_ready(ctx, code);
            }
            PrefsMsg::Downloaded(_, Err(e)) => {
                st.downloading = None;
                st.spell_error = Some(e);
            }
            PrefsMsg::Grammar(r) => {
                st.grammar_status = Some(r.err().unwrap_or_else(|| "connected".into()))
            }
            PrefsMsg::PersonalWords {
                op,
                removed,
                result,
            } => {
                let ok = result.is_ok();
                st.apply_personal_words(op, result);
                if removed
                    && ok
                    && let Some(ws) = &mut self.project
                {
                    ws.spelling.checks.spell.invalidate();
                }
            }
        }
    }

    fn dictionary_ready(&mut self, ctx: &egui::Context, code: String) {
        self.settings.spell_default = code;
        self.save_settings(ctx);
        self.backend.spawn(|shell| {
            Msg::Prefs(PrefsMsg::Dictionaries(
                shell.spell_available().unwrap_or_default(),
            ))
        });
    }

    fn show_prefs(&mut self, ctx: &egui::Context) {
        if self
            .project
            .as_mut()
            .is_some_and(|w| std::mem::take(&mut w.project_settings_saved))
        {
            if self
                .prefs
                .as_ref()
                .is_none_or(|st| st.close_after_project_save)
            {
                widgets::modal_focus_restore_by_salt(ctx, "settings-modal");
                self.prefs = None;
                return;
            } else if let Some(st) = &mut self.prefs {
                st.scope = prefs::Scope::App;
                st.unsaved_prompt = false;
                st.close_after_project_save = true;
            }
        }
        if self.prefs.is_none()
            && self
                .project
                .as_ref()
                .is_some_and(|w| w.overlays.project_settings.is_some())
        {
            self.open_prefs();
        }
        let Some(st) = &mut self.prefs else { return };
        if let Some(ws) = &mut self.project
            && let Some(ps) = &mut ws.overlays.project_settings
            && std::mem::take(&mut ps.focus_project_scope)
        {
            st.scope = prefs::Scope::Project;
            st.project_section = ps.initial_section;
            st.unsaved_prompt = false;
        }
        let system_dark = ctx.system_theme() == Some(egui::Theme::Dark);
        let p = self.palette;
        let project_meta = self.project.as_ref().map(|ws| {
            (
                ws.info.name.clone(),
                ws.main_candidates(),
                ws.trusted,
                ws.info.config.shell_escape,
            )
        });
        let project_ctx = match (&mut self.project, &project_meta) {
            (Some(ws), Some((name, candidates, trusted, was_shell_escape))) => {
                Some(prefs::ProjectCtx {
                    name,
                    trust_key: &ws.ai.trust_key,
                    settings: ws.overlays.project_settings.as_mut(),
                    candidates,
                    trusted: *trusted,
                    was_shell_escape: *was_shell_escape,
                })
            }
            _ => None,
        };
        let out = prefs::show(
            ctx,
            &p,
            st,
            &mut self.settings,
            self.tex.as_ref(),
            system_dark,
            project_ctx,
        );
        match out {
            None => {}
            Some(prefs::Out::Changed) => self.save_settings(ctx),
            Some(prefs::Out::Close) => {
                let busy = self
                    .project
                    .as_ref()
                    .and_then(|w| w.overlays.project_settings.as_ref())
                    .is_some_and(|ps| ps.busy);
                if !busy {
                    if let Some(ws) = &mut self.project {
                        ws.overlays.project_settings = None;
                    }
                    self.prefs = None;
                }
            }
            Some(prefs::Out::CloseAndSave) => {
                let busy = self
                    .project
                    .as_ref()
                    .and_then(|w| w.overlays.project_settings.as_ref())
                    .is_some_and(|ps| ps.busy);
                self.save_settings(ctx);
                if !busy {
                    if let Some(ws) = &mut self.project {
                        ws.overlays.project_settings = None;
                    }
                    self.prefs = None;
                }
            }
            Some(prefs::Out::OpenProjectScope) => {
                if let Some(ws) = &mut self.project {
                    if ws.overlays.project_settings.is_none() {
                        ws.open_project_settings();
                    }
                    if let Some(ps) = &mut ws.overlays.project_settings {
                        ps.focus_project_scope = false;
                    }
                    if let Some(st) = &mut self.prefs {
                        st.scope = prefs::Scope::Project;
                        st.project_section = workspace::project_settings::ProjectSection::Build;
                        st.unsaved_prompt = false;
                    }
                }
            }
            Some(prefs::Out::SaveProject) => {
                if let Some(ws) = &mut self.project {
                    ws.save_project_settings(&self.backend, &mut self.settings);
                }
            }
            Some(prefs::Out::DiscardProjectAndSwitchApp) => {
                if let Some(ws) = &mut self.project {
                    ws.overlays.project_settings = None;
                }
                if let Some(st) = &mut self.prefs {
                    st.scope = prefs::Scope::App;
                    st.unsaved_prompt = false;
                }
            }
            Some(prefs::Out::ChooseTex) => self.backend.pick(Pick::TexFolder),
            Some(prefs::Out::AutoTex) => {
                self.settings.tex_dir = None;
                self.save_settings(ctx);
                self.recheck(None);
            }
            Some(prefs::Out::Download(code)) => self.backend.spawn_async(move |shell| async move {
                let r = shell.spell_download(code.clone()).await;
                Msg::Prefs(PrefsMsg::Downloaded(code, r))
            }),
            Some(prefs::Out::LoadPersonalWords) => {
                if let Some(st) = &mut self.prefs {
                    let op = st.begin_personal_words_op();
                    self.backend.spawn(move |shell| {
                        Msg::Prefs(PrefsMsg::PersonalWords {
                            op,
                            removed: false,
                            result: shell.spell_user_words(),
                        })
                    });
                }
            }
            Some(prefs::Out::RemovePersonalWord(word)) => {
                if let Some(st) = &mut self.prefs {
                    let op = st.begin_personal_words_op();
                    self.backend.spawn(move |shell| {
                        Msg::Prefs(PrefsMsg::PersonalWords {
                            op,
                            removed: true,
                            result: shell.spell_remove_user_word(word),
                        })
                    });
                }
            }
            Some(prefs::Out::OpenUrl(url)) => self.open_web(url),
            Some(prefs::Out::CheckUpdates) => {
                if let Some(st) = &mut self.prefs {
                    st.checking_updates = true;
                    st.update_message = None;
                }
                self.check_updates(true);
            }
            Some(prefs::Out::TestGrammar) => {
                let url = if self.settings.grammar == "custom" {
                    self.settings.grammar_url.trim().to_owned()
                } else {
                    crate::writing::grammar::LOCAL_URL.to_owned()
                };
                self.backend.spawn_async(move |shell| async move {
                    Msg::Prefs(PrefsMsg::Grammar(shell.grammar_status(url).await))
                });
            }
        }
    }

    /// Existing users (with projects) never see the welcome. A file or folder opened from the OS
    /// wins over the last project.
    fn start(&mut self) {
        // A crash report from the last run, if the user switched crash reports on.
        self.offer_crash_report();
        // Once after an update, what the new version can do. A fresh install gets the welcome instead.
        let used_before = self.settings.first_run_done || !self.recents.0.is_empty();
        let version = env!("CARGO_PKG_VERSION");
        if self.settings.last_seen_version != version {
            self.whats_new =
                whats_new::to_show(&self.settings.last_seen_version, version, used_before);
            self.settings.last_seen_version = version.into();
            self.persist_settings();
        }
        let request = self.backend.shell.take_open_request();
        if let Some(r) = request {
            self.settings.first_run_done = true;
            self.persist_settings();
            self.handle_request(r);
        } else if !self.settings.first_run_done && self.recents.0.is_empty() {
            self.welcome = Some(0);
        } else {
            if !self.settings.first_run_done {
                self.settings.first_run_done = true;
                self.persist_settings();
            }
            if let Some(last) = self.recents.0.first() {
                let path = last.path.clone();
                self.open_project(path);
            }
        }
    }

    /// Closing the window saves first. With autosave on that is silent; otherwise, or when saving
    /// fails, it asks.
    fn closing(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        // A close asked for while another leave flow ran: it happens once that flow is over.
        if self.close_when_left && self.leaving.is_none() {
            self.close_when_left = false;
            let (unsaved, writing) = self
                .project
                .as_ref()
                .map(|w| (w.saves.buffers.unsaved(), w.writing()))
                .unwrap_or_default();
            if unsaved.is_empty() && !writing {
                self.quit = Quit::Closing;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                // The flow in between may have opened another project with edits of its own.
                let ctx = ctx.clone();
                self.leave(
                    "Close Lemmata?",
                    Leaving::Then(Box::new(move |app| {
                        app.quit = Quit::Closing;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    })),
                );
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.quit != Quit::Closing {
            let (unsaved, writing) = self
                .project
                .as_ref()
                .map(|w| (w.saves.buffers.unsaved(), w.writing()))
                .unwrap_or_default();
            if !unsaved.is_empty() || writing {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if self.leaving.is_some() {
                    // `leave` would ignore this second request: queue it instead of dropping it.
                    self.close_when_left = true;
                    return;
                }
                let ctx = ctx.clone();
                self.leave(
                    "Close Lemmata?",
                    Leaving::Then(Box::new(move |app| {
                        app.quit = Quit::Closing;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    })),
                );
            } else {
                self.close_project();
            }
        }
        if self.quit == Quit::Saving {
            match &mut self.project {
                None => self.finish_leaving(true),
                Some(ws) if !ws.writing() => {
                    let unsaved = ws.saves.buffers.unsaved();
                    if !unsaved.is_empty()
                        && ws.saves.buffers.failed.is_empty()
                        && ws.saves.buffers.conflicts.is_empty()
                    {
                        // Typed while the last save ran: save that too.
                        ws.save_all(&self.backend, &self.settings);
                        if !ws.writing() {
                            // No write could be started (e.g. dirty path with no open editor):
                            // never stay wedged in `Quit::Saving` (BUG-019).
                            self.quit =
                                Quit::Asking(unsaved, Some("could not start saving".into()));
                        }
                    } else if unsaved.is_empty() {
                        self.finish_leaving(true);
                    } else {
                        let failed = ws.saves.buffers.failed.clone();
                        let why = if ws.saves.buffers.conflicts.is_empty() {
                            failed.join(", ")
                        } else {
                            "they changed on disk".into()
                        };
                        self.quit = Quit::Asking(unsaved, Some(why));
                    }
                }
                Some(_) => {}
            }
        }
        let Quit::Asking(files, error) = &self.quit else {
            return;
        };
        let (files, error) = (files.clone(), error.clone());
        let title = self.leaving.as_ref().map_or(LEAVE_PROJECT, |(t, _)| *t);
        let mut choice = None;
        let r = widgets::modal_placed_with_id(
            ctx,
            &p,
            "app-closing-modal",
            title,
            None,
            480.0,
            false,
            |ui| {
                let text = match &error {
                    Some(e) => format!("These files could not be saved: {e}"),
                    None => "These files have changes that aren't saved:".into(),
                };
                ui.label(egui::RichText::new(text).color(p.ink));
                for f in &files {
                    ui.label(
                        egui::RichText::new(format!("• {f}"))
                            .font(FontId::monospace(12.0))
                            .color(p.ink),
                    );
                }
            },
            Some(&mut |ui: &mut egui::Ui| {
                if error.is_none()
                    && widgets::Button::new("Save and close")
                        .kind(widgets::Kind::Primary)
                        .show(ui, &p)
                        .clicked()
                {
                    choice = Some(2);
                }
                if widgets::Button::new("Close without saving")
                    .kind(widgets::Kind::Primary)
                    .fill(p.error)
                    .ink(egui::Color32::WHITE)
                    .show(ui, &p)
                    .clicked()
                {
                    choice = Some(1);
                }
                if widgets::Button::new("Cancel").show(ui, &p).clicked() {
                    choice = Some(0);
                }
            }),
        );
        if r.closed && choice.is_none() {
            choice = Some(0);
        }
        match choice {
            Some(0) => {
                // Staying: any already-staged update stays queued in `AFTER_EXIT` for when the
                // user does eventually quit.
                self.quit = Quit::No;
                self.leaving = None;
                self.close_when_left = false;
            }
            Some(1) => self.finish_leaving(false),
            Some(_) => {
                if let Some(ws) = &mut self.project {
                    ws.save_all(&self.backend, &self.settings);
                }
                self.quit = Quit::Saving;
            }
            None => {}
        }
    }

    /// Shows a project that has just been opened.
    fn opened(&mut self, analysis: lemmata_shell::ProjectAnalysis) {
        // A welcome left armed (no TeX then) would take over the window when TeX turns up.
        self.welcome = None;
        let ready = self.tex.as_ref().is_some_and(|t| t.detection.ready);
        let tectonic = *self
            .tectonic_on_disk
            .get_or_insert_with(|| lemmata_tex::tectonic::installed_path().is_some());
        let mut ws = Workspace::open_with_tectonic(
            analysis,
            &self.dirs,
            &self.backend,
            ready,
            self.open_generation,
            self.open_trusted,
            tectonic,
        );
        ws.saves.buffers.autosave_ms = self.settings.autosave_ms.max(0.0) as u64;
        if let Some(file) = self.open_file_after.take() {
            ws.open_requested(&self.backend, &file);
        }
        self.project = Some(ws);
    }

    /// Leaves the open project, then runs `next`. Unsaved files are saved first; when that can't
    /// happen silently (autosave off, a failed save, a conflict), `closing` asks.
    fn leave(&mut self, title: &'static str, next: Leaving) {
        // Already asked what to do with the unsaved files: that answer stays about the first request.
        if self.leaving.is_some() {
            return;
        }
        let (unsaved, writing) = self
            .project
            .as_ref()
            .map(|w| (w.saves.buffers.unsaved(), w.writing()))
            .unwrap_or_default();
        if unsaved.is_empty() && !writing {
            self.close_project();
            self.run_leaving(next);
            return;
        }
        self.leaving = Some((title, next));
        if self.settings.autosave_ms > 0.0 || unsaved.is_empty() {
            if let Some(ws) = &mut self.project {
                ws.save_all(&self.backend, &self.settings);
            }
            self.quit = Quit::Saving;
        } else {
            self.quit = Quit::Asking(unsaved, None);
        }
    }

    fn run_leaving(&mut self, next: Leaving) {
        match next {
            Leaving::OpenProject {
                path,
                trusted,
                open_file_after,
            } => {
                self.open_file_after = open_file_after;
                self.open_project_as(path.to_string_lossy().into_owned(), trusted);
            }
            Leaving::Then(then) => then(self),
        }
    }

    /// Everything is saved, or the user let it go: the project closes and what waited runs.
    fn finish_leaving(&mut self, save: bool) {
        self.quit = Quit::No;
        if save {
            self.close_project();
        } else {
            self.teardown_project();
        }
        if let Some((_, next)) = self.leaving.take() {
            self.run_leaving(next);
        }
    }

    /// Stops background work and saves session state without writing any unsaved buffers.
    fn teardown_project(&mut self) {
        if let Some(mut ws) = self.project.take() {
            // Nothing more is saved; running builds and LSP still stop, and the session is kept.
            ws.stop_build(&self.backend);
            ws.stop_lsp(&self.backend);
            workspace::session::save(&self.dirs, &ws.root, &ws.session());
            // It may have been built since: the library loads the first pages again.
            self.library.clear_thumbs();
        }
    }

    /// Saves what's unsaved and remembers where the user was, then shows the library.
    fn close_project(&mut self) {
        if let Some(mut ws) = self.project.take() {
            ws.save_all(&self.backend, &self.settings);
            ws.stop_build(&self.backend);
            ws.stop_lsp(&self.backend);
            workspace::session::save(&self.dirs, &ws.root, &ws.session());
            self.library.clear_thumbs();
        }
    }

    /// Safety net for BUG-019: if a workspace still thinks writes are in flight even though every
    /// backend worker for its project generation has exited and every queued message has been
    /// processed, fail the orphaned writes so `Quit::Saving` cannot hang indefinitely.
    fn reconcile_stuck_writes(&mut self, ctx: &egui::Context) {
        let Some(project) = self
            .project
            .as_ref()
            .filter(|ws| ws.writing())
            .map(|ws| ws.project)
        else {
            return;
        };
        if self.backend.pending_project_jobs(project) > 0 {
            return;
        }
        // Workers send their message before decrementing `project_jobs`, so observing 0 guarantees
        // every message from completed workers is already in `rx`. Drain once more to close any
        // window between the prior drain and the count reaching 0.
        while let Ok(msg) = self.backend.rx.try_recv() {
            self.on_msg(ctx, msg);
        }
        if self.backend.pending_project_jobs(project) > 0 {
            return;
        }
        if let Some(ws) = &mut self.project
            && ws.project == project
            && ws.writing()
        {
            ws.fail_stuck_writes(&self.backend, &self.settings, crate::backend::PANIC_MESSAGE);
        }
    }

    fn finish_welcome(&mut self, ctx: &egui::Context, example: bool) {
        self.welcome = None;
        self.settings.first_run_done = true;
        self.save_settings(ctx);
        if example {
            self.backend
                .spawn(|shell| Msg::Example(shell.create_example()));
        }
    }

    fn on_library(&mut self, ctx: &egui::Context, action: library::Action) {
        use library::Action as A;
        match action {
            A::Open(path) => self.open_project(path),
            A::Forget(path) => {
                self.recents.forget(&path);
                self.recents.save(&self.dirs);
                self.groups.forget(&path);
                self.groups.save(&self.dirs);
                self.settings.set_trust(&path, None);
                self.persist_settings();
            }
            A::OpenFolder => self.backend.pick(Pick::ProjectFolder),
            A::Import => self.backend.pick(Pick::OverleafZip),
            A::Example => self.finish_welcome(ctx, true),
            A::Welcome => self.welcome = Some(0),
            A::Reveal(path) => {
                crate::jobs::spawn_detached(crate::jobs::Lane::Slow, move || {
                    let _ = reveal_in_file_manager(std::path::Path::new(&path));
                });
            }
            A::Trash(path) => {
                let p = path.clone();
                self.backend
                    .spawn(move |shell| Msg::Trashed(p.clone(), shell.trash_project(p)));
            }
            A::CreateMain(dir) => {
                let tx = self.task_tx.clone();
                self.backend.spawn(move |shell| {
                    let res = shell.create_main(dir.clone());
                    let _ = tx.send(AppTask::MainCreated(dir, res));
                    Msg::Done(Ok(()))
                });
            }
            A::Settings => self.save_settings(ctx),
            A::Groups => self.groups.save(&self.dirs),
            A::NewProject => self.open_new_project(String::new()),
            A::Clone => self.open_clone_dialog(String::new()),
            A::SaveTemplate(path) => {
                let name = library::name_of(&path).to_owned();
                self.dialog = Some(Dialog::SaveTemplate(dialogs::SaveTemplate::new(path, name)));
            }
            A::Preferences => self.open_prefs(),
        }
    }
}

/// Selects `path` in its parent folder in the system file manager when possible, falling back
/// to opening the folder itself.
pub(crate) fn reveal_in_file_manager(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        if std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }
    #[cfg(target_os = "windows")]
    {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path);
        let mut explorer = std::process::Command::new("explorer");
        if lemmata_env::platform::no_window(explorer.arg(arg))
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(abs) =
            std::fs::canonicalize(path).or_else(|_| Ok::<_, std::io::Error>(path.to_path_buf()))
        {
            let mut uri = String::from("file://");
            for b in abs.as_os_str().as_encoded_bytes() {
                if b.is_ascii_alphanumeric() || matches!(*b, b'/' | b'-' | b'_' | b'.' | b'~') {
                    uri.push(*b as char);
                } else {
                    uri.push_str(&format!("%{:02X}", b));
                }
            }
            let mut cmd = std::process::Command::new("dbus-send");
            lemmata_env::host(&mut cmd)
                .args([
                    "--session",
                    "--print-reply",
                    "--reply-timeout=1500",
                    "--dest=org.freedesktop.FileManager1",
                    "--type=method_call",
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1.ShowItems",
                    &format!("array:string:{uri}"),
                    "string:",
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if let Ok(st) = cmd.status()
                && st.success()
            {
                return Ok(());
            }
        }
    }
    let dir = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    open::that_detached(dir)
}

/// The palette the theme setting asks for, given the system's scheme.
fn palette_for(ctx: &egui::Context, s: &Settings) -> Palette {
    if s.dark(ctx.system_theme() == Some(egui::Theme::Dark)) {
        theme::DARK
    } else {
        theme::LIGHT
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.momentum.filter(raw_input, ctx);
        #[cfg(target_os = "linux")]
        if let Some(p) = &self.pinches {
            p.drain_into(&mut raw_input.events);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.focus_changed(ctx.input(|i| i.viewport().focused));
        // egui zooms on Ctrl+plus and Ctrl+minus; the next start keeps it.
        let zoom = f64::from(ctx.zoom_factor());
        if (zoom - self.settings.ui_zoom).abs() > 1e-3 {
            self.settings.ui_zoom = zoom;
            self.save_settings(&ctx);
        }
        while let Ok(msg) = self.backend.rx.try_recv() {
            self.on_msg(&ctx, msg);
        }
        while let Ok(task) = self.task_rx.try_recv() {
            self.on_app_task(task);
        }
        self.reconcile_stuck_writes(&ctx);
        if self
            .settings_dirty
            .is_some_and(|at| at.elapsed() >= std::time::Duration::from_millis(250))
        {
            self.flush_settings();
        }
        // The system's scheme can change while the app runs.
        let palette = palette_for(&ctx, &self.settings);
        let want_theme = if palette.dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        };
        if palette != self.palette || ctx.theme() != want_theme {
            self.palette = palette;
            theme::apply(&ctx, &palette);
        }
        let app_modal_open = self.prefs.is_some()
            || self.dialog.is_some()
            || self.report.is_some()
            || self.relay_card_due()
            || self.startup_crash_open()
            || (!self.whats_new.is_empty() && self.welcome.is_none())
            || matches!(self.quit, Quit::Asking(..));
        if let Some(ws) = &mut self.project {
            ws.app_modal_open = app_modal_open;
        }
        self.screen(ui);
        self.show_update(&ctx);
        self.show_dialog(&ctx);
        self.show_prefs(&ctx);
        if !self.whats_new.is_empty()
            && self.welcome.is_none()
            && whats_new::show(
                &ctx,
                &self.palette,
                &self.whats_new,
                env!("CARGO_PKG_VERSION"),
            )
        {
            self.whats_new.clear();
        }
        if let Some((system, log)) = &self.report {
            let in_report = self.crash.as_mut().filter(|c| c.in_report);
            match report::show(&ctx, &self.palette, system, log, in_report) {
                None => {}
                Some(report::Out::Close) => {
                    self.report = None;
                    self.crash = self.crash.take().filter(|c| !c.in_report);
                }
                Some(report::Out::Open(url)) => {
                    self.report = None;
                    self.crash = self.crash.take().filter(|c| !c.in_report);
                    self.backend
                        .spawn(move |shell| Msg::Done(shell.open_url(url)));
                }
                Some(report::Out::Relay(out)) => self.on_crash_out(&ctx, out),
            }
        }
        if self.relay_card_due()
            && let Some(out) = relay::show_onboarding(&ctx, &self.palette, &mut self.relay_card)
        {
            if out == relay::OnboardingOut::OpenPrivacy {
                self.open_web(relay::hosted_privacy_url());
            } else {
                relay::apply_onboarding(&mut self.settings, &self.relay_card, out);
                self.persist_settings();
                // Crash reports were just switched on: a report from the last run may be waiting.
                self.offer_crash_report();
            }
        }
        if self.startup_crash_open()
            && let Some(prompt) = &mut self.crash
            && let Some(out) = relay::show_crash_prompt(&ctx, &self.palette, prompt)
        {
            self.on_crash_out(&ctx, out);
        }
        self.closing(&ctx);
    }

    fn on_exit(&mut self) {
        // This session ends on purpose (a plain quit, or the quit before a self-update restart):
        // without this the next start would report a crash that did not happen.
        crate::crash::end_session(&crate::crash::log_dir(&self.dirs.data));
        // From here a new launch is no longer handed to this window.
        crate::instance::release(&self.dirs.cache);
        self.flush_settings();
        #[cfg(target_os = "linux")]
        if let Some(p) = &mut self.pinches {
            p.stop();
        }
        // Quitting mid-build must not leave latexmk, pdflatex and biber running.
        self.backend.shell.stop_build();
    }
}

impl App {
    fn screen(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let p = self.palette;
        let rect = ui.max_rect();
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        let ui = &mut ui;

        // The legacy lists are still being copied: the store is read only once that is done
        // (`SH-18`), so nothing here may act on an empty recents/groups list yet.
        if self.migrating.is_some() {
            ui.centered_and_justified(|ui| {
                ui.label(egui::RichText::new("Updating settings…").color(p.ink));
            });
            ui.ctx().request_repaint_after(theme::ANIMATION_FRAME);
            if self.migrating.as_ref().is_some_and(|m| m.finished()) {
                self.migrating = None;
                self.recents = Recents::load(&self.dirs);
                self.groups = Groups::load(&self.dirs);
                self.started = true;
                self.start();
            }
            return;
        }

        // A first launch waits for TeX detection before the welcome or the TeX setup replaces the
        // window: an empty library with live buttons would show meanwhile. If detection failed or
        // panicked (`!self.checking`), fall through so the error and library are visible (`BUG-069`).
        if self.welcome.is_some() && self.project.is_none() && self.tex.is_none() && self.checking {
            ui.centered_and_justified(|ui| {
                let r = ui
                    .allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover())
                    .0;
                let t = ui.input(|i| i.time) as f32 * 4.5;
                let pts: Vec<egui::Pos2> = (0..=14)
                    .map(|k| {
                        let a = t + (k as f32 / 14.0) * std::f32::consts::PI * 1.45;
                        r.center() + egui::vec2(a.cos(), a.sin()) * 9.0
                    })
                    .collect();
                ui.painter()
                    .add(egui::Shape::line(pts, egui::Stroke::new(2.0, p.accent)));
            });
            ui.ctx().request_repaint_after(theme::ANIMATION_FRAME);
            return;
        }
        if let Some(step) = &mut self.welcome
            && let Some(tex) = self.tex.as_ref().filter(|t| t.detection.ready)
        {
            {
                if let Some(a) = welcome::show(ui, &p, &tex.detection, step, &mut self.settings) {
                    match a {
                        welcome::Action::Done => self.finish_welcome(&ctx, false),
                        welcome::Action::Example => self.finish_welcome(&ctx, true),
                        welcome::Action::OpenFolder => self.backend.pick(Pick::ProjectFolder),
                        welcome::Action::Import => self.backend.pick(Pick::OverleafZip),
                        welcome::Action::Settings => self.save_settings(&ctx),
                        welcome::Action::NewProject => self.open_new_project(String::new()),
                    }
                }
                return;
            }
        }
        if self.project.is_none()
            && !self.without_tex
            && let Some(tex) = self.tex.as_ref().filter(|t| !t.detection.ready)
        {
            let st = self
                .onboarding
                .get_or_insert_with(|| onboarding::State::new(tex));
            let action = onboarding::show(ui, &p, tex, self.checking, true, st);
            match action {
                Some(onboarding::Action::Recheck(dir)) => self.recheck(dir),
                Some(onboarding::Action::ChooseFolder) => self.backend.pick(Pick::TexFolder),
                Some(onboarding::Action::Skip) => {
                    self.without_tex = true;
                    self.welcome = None;
                }
                Some(onboarding::Action::UseTectonic) => {
                    st.installing = true;
                    self.backend
                        .spawn(|shell| Msg::Tectonic(shell.tectonic_install().map(|_| ())));
                }
                Some(onboarding::Action::OpenUrl(url)) => {
                    self.backend
                        .spawn(move |shell| Msg::Done(shell.open_url(url)));
                }
                Some(onboarding::Action::OpenTerminal { platform, full }) => {
                    self.backend.spawn(move |shell| {
                        Msg::Terminal(shell.open_install_terminal(InstallRequest::Tex {
                            platform: platform.clone(),
                            full,
                        }))
                    });
                }
                None => {}
            }
            return;
        }

        if let Some(ws) = &mut self.project {
            ws.saves.buffers.autosave_ms = self.settings.autosave_ms.max(0.0) as u64;
            let ready = self.tex.as_ref().is_some_and(|t| t.detection.ready);
            let became_ready = ready && !ws.tex_ready;
            ws.tex_ready = ready;
            ws.tex_known = self.tex.is_some();
            ws.tex_outdated = self.tex.as_ref().is_some_and(|t| t.detection.outdated);
            let tectonic_on_disk = *self
                .tectonic_on_disk
                .get_or_insert_with(|| lemmata_tex::tectonic::installed_path().is_some());
            ws.tectonic_installed = tectonic_on_disk
                || self.tex.as_ref().is_some_and(|t| {
                    t.detection
                        .tools
                        .iter()
                        .any(|tool| tool.name == "tectonic" && tool.path.is_some())
                });
            if became_ready && !ws.pdf_current {
                ws.build_soon(false, false);
            }
            ws.nav.set_recent_projects(&self.recents.0);
            match ws.show(ui, &p, &mut self.settings, &self.backend) {
                Some(workspace::Action::Library) => {
                    self.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})))
                }
                Some(workspace::Action::SwitchProject(path)) => {
                    if self.project.as_ref().is_none_or(|ws| ws.root != path) {
                        self.open_project(path);
                    }
                }
                Some(workspace::Action::Settings) => self.save_settings(&ctx),
                Some(workspace::Action::Preferences) => self.open_prefs(),
                Some(workspace::Action::PreferencesAt(setting)) => {
                    self.open_prefs();
                    if let Some(st) = &mut self.prefs {
                        st.jump_to_setting(setting);
                    }
                }
                Some(workspace::Action::Snippets) => {
                    self.open_prefs();
                    if let Some(st) = &mut self.prefs {
                        st.snippets = Some(self.settings.snippets.clone());
                        st.only_snippets = true;
                    }
                }
                Some(workspace::Action::Report) => {
                    let log = self
                        .project
                        .as_ref()
                        .map(|w| report::error_summary(&w.build.diagnostics))
                        .unwrap_or_default();
                    self.report = Some((
                        report::system_summary(env!("CARGO_PKG_VERSION"), self.tex.as_ref()),
                        log.clone(),
                    ));
                    self.crash_for_report(&log);
                }
                Some(workspace::Action::SaveTemplate(path)) => {
                    let name = library::name_of(&path).to_owned();
                    let mut st = dialogs::SaveTemplate::new(path, name);
                    st.open = true;
                    self.dialog = Some(Dialog::SaveTemplate(st));
                }
                None => {}
            }
            return;
        }

        let shell = self.backend.shell.clone();
        let thumbnail =
            std::sync::Arc::new(move |root: &str| shell.load_thumbnail(root.into()).ok());
        let mut c = library::Ctx {
            recents: &self.recents,
            groups: &mut self.groups,
            settings: &mut self.settings,
            error: self.open_error.as_deref(),
            no_main_in: self.no_main_in.as_deref(),
            thumbnail,
            now_ms: now_ms(),
        };
        if let Some(a) = library::show(ui, &p, &mut self.library, &mut c) {
            self.on_library(&ctx, a);
        }
    }
}

#[cfg(test)]
#[path = "../scenarios.rs"]
mod scenarios;

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod migration_tests {
    use super::*;
    use egui_kittest::Harness;

    /// The store is read only after the copied lists are on disk: the first frame shows the
    /// waiting state and neither list is lost to an early save (`SH-18`).
    #[test]
    fn the_store_is_read_after_the_legacy_copy_so_nothing_is_lost() {
        let tmp = crate::testing::tempdir().unwrap();
        let d = crate::app::tests::dirs(tmp.path());
        std::fs::create_dir_all(&d.config).unwrap();
        // What the worker copies out of the Tauri app's localStorage.
        std::fs::write(
            d.config.join("recent.json"),
            r#"[{"path":"/home/ada/thesis","lastOpened":7.0}]"#,
        )
        .unwrap();
        std::fs::write(
            d.config.join("groups.json"),
            r#"{"groups":[{"id":"g1","name":"Course"}],"members":{"/home/ada/notes":"g1"}}"#,
        )
        .unwrap();
        let (running, done) = crate::migrate::Running::pending();
        let mut h = Harness::builder()
            .with_size(crate::testing::WINDOW)
            .build_eframe(move |cc| App::with_dirs_migration(cc, d, Some(running)));
        h.step();
        // While the copy runs, nothing is read (an empty list here would be saved over it).
        assert!(h.state().migrating.is_some());
        assert!(h.state().recents.0.is_empty());
        assert!(h.state().groups.groups.is_empty());
        done.send(()).unwrap();
        h.step();
        // Then the migrated lists are loaded, and a save keeps them.
        assert!(h.state().migrating.is_none());
        assert_eq!(h.state().recents.0[0].path, "/home/ada/thesis");
        assert_eq!(h.state().groups.groups[0].name, "Course");
        h.state().recents.save(&h.state().dirs);
        h.state().groups.save(&h.state().dirs);
        let reloaded = Recents::load(&h.state().dirs);
        assert_eq!(reloaded.0[0].path, "/home/ada/thesis");
        assert_eq!(
            Groups::load(&h.state().dirs).members["/home/ada/notes"],
            "g1"
        );
    }
}
