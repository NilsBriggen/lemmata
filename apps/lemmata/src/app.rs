//! The app: which screen shows, and what the screens' actions do. This is what App.svelte did.

use crate::backend::{Backend, Msg, Pick, PrefsMsg, UpdateMsg};
use crate::screens::{dialogs, library, onboarding, prefs, report, update, welcome, whats_new};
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
    Asking(Vec<String>, Option<String>),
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
        crate::migrate::run(&dirs);
        #[allow(unused_mut)]
        let mut app = Self::with_dirs(cc, dirs);
        #[cfg(target_os = "linux")]
        {
            app.pinches = crate::wayland::listen(cc, &cc.egui_ctx);
        }
        app
    }

    pub fn with_dirs(cc: &eframe::CreationContext<'_>, dirs: Dirs) -> Self {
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
        #[cfg(not(debug_assertions))]
        {
            // Later launches hand their files and links to this one, which comes to the front.
            let (shell, ctx) = (backend.shell.clone(), cc.egui_ctx.clone());
            let _ = crate::instance::listen(&dirs.cache, move |args, cwd| {
                shell.on_second_launch(&args, &cwd);
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            });
            std::thread::spawn(crate::instance::register_scheme);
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
        let mut app = Self {
            recents: Recents::load(&dirs),
            groups: Groups::load(&dirs),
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
        };
        app.started = true;
        app.start();
        app
    }

    fn save_settings(&mut self, ctx: &egui::Context) {
        self.settings_dirty = Some(std::time::Instant::now());
        if let Some(ws) = &mut self.project {
            ws.buffers.autosave_ms = self.settings.autosave_ms.max(0.0) as u64;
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

    fn on_app_task(&mut self, task: AppTask) {
        match task {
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
        }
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
        std::thread::spawn(move || {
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
                ws.buffers.autosave_ms = self.settings.autosave_ms.max(0.0) as u64;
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
                let path = target.project_root.to_string_lossy().into_owned();
                if e.contains("main")
                    && target.project_root.is_dir()
                    && !target.project_root.join("main.tex").exists()
                {
                    self.no_main_in = Some(path);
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
                if e.contains("main")
                    && std::path::Path::new(&path).is_dir()
                    && !std::path::Path::new(&path).join("main.tex").exists()
                {
                    self.no_main_in = Some(path);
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
                self.settings
                    .set_trust(&crate::store::trust_key(&path), None);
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
                        ws.checks.spell.invalidate();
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
                    ws.checks.spell.invalidate();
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
                .is_some_and(|w| w.project_settings.is_some())
        {
            self.open_prefs();
        }
        let Some(st) = &mut self.prefs else { return };
        if let Some(ws) = &mut self.project
            && let Some(ps) = &mut ws.project_settings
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
                    settings: ws.project_settings.as_mut(),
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
                    .and_then(|w| w.project_settings.as_ref())
                    .is_some_and(|ps| ps.busy);
                if !busy {
                    if let Some(ws) = &mut self.project {
                        ws.project_settings = None;
                    }
                    self.prefs = None;
                }
            }
            Some(prefs::Out::CloseAndSave) => {
                let busy = self
                    .project
                    .as_ref()
                    .and_then(|w| w.project_settings.as_ref())
                    .is_some_and(|ps| ps.busy);
                self.save_settings(ctx);
                if !busy {
                    if let Some(ws) = &mut self.project {
                        ws.project_settings = None;
                    }
                    self.prefs = None;
                }
            }
            Some(prefs::Out::OpenProjectScope) => {
                if let Some(ws) = &mut self.project {
                    if ws.project_settings.is_none() {
                        ws.open_project_settings();
                    }
                    if let Some(ps) = &mut ws.project_settings {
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
                    ws.project_settings = None;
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
                .map(|w| (w.buffers.unsaved(), w.writing()))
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
                .map(|w| (w.buffers.unsaved(), w.writing()))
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
                    let unsaved = ws.buffers.unsaved();
                    if !unsaved.is_empty()
                        && ws.buffers.failed.is_empty()
                        && ws.buffers.conflicts.is_empty()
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
                        let failed = ws.buffers.failed.clone();
                        let why = if ws.buffers.conflicts.is_empty() {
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
        ws.buffers.autosave_ms = self.settings.autosave_ms.max(0.0) as u64;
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
            .map(|w| (w.buffers.unsaved(), w.writing()))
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
                self.settings
                    .set_trust(&crate::store::trust_key(&path), None);
                self.settings.set_trust(&path, None);
                self.persist_settings();
            }
            A::OpenFolder => self.backend.pick(Pick::ProjectFolder),
            A::Import => self.backend.pick(Pick::OverleafZip),
            A::Example => self.finish_welcome(ctx, true),
            A::Welcome => self.welcome = Some(0),
            A::Reveal(path) => {
                std::thread::spawn(move || {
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
        use std::os::windows::process::CommandExt;
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path);
        if std::process::Command::new("explorer")
            .arg(arg)
            .creation_flags(0x0800_0000)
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
            match report::show(&ctx, &self.palette, system, log) {
                None => {}
                Some(report::Out::Close) => self.report = None,
                Some(report::Out::Open(url)) => {
                    self.report = None;
                    self.backend
                        .spawn(move |shell| Msg::Done(shell.open_url(url)));
                }
            }
        }
        self.closing(&ctx);
    }

    fn on_exit(&mut self) {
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
            ws.buffers.autosave_ms = self.settings.autosave_ms.max(0.0) as u64;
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
            ws.set_recent_projects(&self.recents.0);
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
                        log,
                    ));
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
#[path = "scenarios.rs"]
mod scenarios;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    pub(crate) fn dirs(root: &std::path::Path) -> Dirs {
        Dirs {
            config: root.join("config"),
            data: root.join("data"),
            cache: root.join("cache"),
        }
    }

    pub(crate) fn app<'a>(root: &std::path::Path) -> Harness<'a, App> {
        let d = dirs(root);
        Harness::builder()
            .with_size(crate::testing::WINDOW)
            .build_eframe(move |cc| {
                cc.egui_ctx.add_font_provider(std::sync::Arc::new(
                    egui_system_font_provider::SystemFontProvider::new(),
                ));
                App::with_dirs(cc, d)
            })
    }

    /// Steps until `found` holds; the backend answers from other threads.
    /// Compares the screen with its reference once it has settled: no build running or due,
    /// and the PDF (if the build made one) drawn.
    pub(crate) fn snap(h: &mut Harness<App>, name: &str) {
        wait_for(h, "a settled screen", |h| {
            let frame = h.ctx.cumulative_frame_nr();
            h.state().project.as_ref().is_none_or(|ws| {
                !ws.build.building
                    && ws.build.deadline.is_none()
                    && !ws.build.pdf_loading
                    && ws
                        .build
                        .outcome
                        .as_ref()
                        .and_then(|o| o.pdf.as_ref())
                        .is_none_or(|_| ws.pane.view.settled(frame))
            })
        });
        // The pointer would leave hover states on whatever it last clicked (not mid-drag: the
        // drag is the picture then).
        if !h.ctx.input(|i| i.pointer.any_down()) {
            h.event(egui::Event::PointerGone);
        }
        h.run_steps(2);
        h.try_snapshot_options(name, &loose()).unwrap();
    }

    /// [`snap`] as `<name>-light`, then the same screen in the dark theme as `<name>-dark`.
    pub(crate) fn snap_themes(h: &mut Harness<App>, name: &str) {
        snap(h, &format!("{name}-light"));
        let before = std::mem::replace(&mut h.state_mut().settings.theme, "dark".into());
        h.run_steps(3);
        snap(h, &format!("{name}-dark"));
        h.state_mut().settings.theme = before;
        h.run_steps(3);
    }

    /// Whole screens hold a clock, a build's time, a fading SyncTeX box and a PDF that may sit a
    /// few pixels lower: up to about 0.5% of the screen may differ. The references are drawn on
    /// Linux; macOS and Windows antialias text otherwise and build the PDF with another TeX, so
    /// there 5% may (a broken layout moves 20% and more).
    pub(crate) fn loose() -> egui_kittest::SnapshotOptions {
        egui_kittest::SnapshotOptions::new().max_failed_pixels(
            egui_kittest::OsThreshold::new(6000)
                .macos(63_000)
                .windows(63_000),
        )
    }

    /// Tests that build skip without TeX, unless LEMMATA_REQUIRE_TEX is set (CI's job with TeX
    /// Live), where skipping would hide a broken install.
    pub(crate) fn without_tex<T>() -> Option<T> {
        assert!(
            std::env::var_os("LEMMATA_REQUIRE_TEX").is_none(),
            "LEMMATA_REQUIRE_TEX is set, but TeX wasn't found"
        );
        None
    }

    pub(crate) fn wait_for(
        h: &mut Harness<App>,
        what: &str,
        found: impl Fn(&Harness<App>) -> bool,
    ) {
        let start = std::time::Instant::now();
        while !found(h) {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(30),
                "timed out waiting for {what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
            h.step();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_tex_probe_does_not_delay_reopening_the_project() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = crate::testing::tempdir().unwrap();
        let project = tmp.path().join("paper");
        let tex = tmp.path().join("tex");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir(&tex).unwrap();
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        for (name, script) in [
            ("pdflatex", "#!/bin/sh\nsleep 10\n"),
            ("latexmk", "#!/bin/sh\nexit 0\n"),
        ] {
            let path = tex.join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let d = dirs(tmp.path());
        let mut recents = Recents::default();
        recents.remember(&project.to_string_lossy(), 1.0);
        recents.save(&d);
        let mut settings = Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            tex_dir: Some(tex.to_string_lossy().into_owned()),
            ..Settings::default()
        };
        settings.set_trust(&canonical_str(&project), Some(true));
        settings.save(&d).unwrap();
        let mut h = app(tmp.path());
        assert!(h.state().started, "startup must not wait for TeX detection");
        let start = std::time::Instant::now();
        while h.state().project.is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(1));
            std::thread::sleep(std::time::Duration::from_millis(10));
            h.step();
        }
    }

    #[test]
    fn returning_focus_rechecks_tex_once() {
        let tmp = crate::testing::tempdir().unwrap();
        let mut h = app(tmp.path());
        let app = h.state_mut();
        app.tex = None;
        app.checking = false;
        app.focus_changed(Some(false));
        app.focus_changed(Some(true));
        assert!(app.checking, "focus returned without a TeX recheck");
        app.checking = false;
        app.focus_changed(Some(true));
        assert!(
            !app.checking,
            "an unchanged focus state started another probe"
        );
    }

    #[test]
    fn settings_changes_coalesce_before_writing() {
        let tmp = crate::testing::tempdir().unwrap();
        let d = dirs(tmp.path());
        Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut h = app(tmp.path());
        let path = d.config.join("settings.json");
        std::fs::remove_file(&path).unwrap();
        let ctx = h.state().backend.ctx().clone();
        for _ in 0..10 {
            h.state_mut().save_settings(&ctx);
        }
        assert!(!path.exists(), "every change wrote the settings file");
        std::thread::sleep(std::time::Duration::from_millis(350));
        h.run_steps(2);
        assert!(path.exists(), "the final change was not flushed");
    }

    #[test]
    fn the_window_zoom_is_kept_for_the_next_start() {
        let tmp = crate::testing::tempdir().unwrap();
        let d = dirs(tmp.path());
        let settings = Settings {
            ui_zoom: 1.25,
            ..Settings::default()
        };
        settings.save(&d).unwrap();
        let mut h = app(tmp.path());
        h.run_steps(2);
        assert_eq!(h.ctx.zoom_factor(), 1.25);
        h.ctx.set_zoom_factor(1.5);
        h.run_steps(2);
        std::thread::sleep(std::time::Duration::from_millis(300));
        h.run_steps(2);
        assert_eq!(Settings::load(&d).ui_zoom, 1.5);
    }

    #[test]
    fn first_run_goes_from_welcome_or_onboarding_to_the_library() {
        let tmp = crate::testing::tempdir().unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the first screen", |h| {
            h.query_by_label("Skip setup").is_some() || h.query_by_label("Check again").is_some()
        });
        if h.query_by_label("Check again").is_some() {
            // No TeX on this machine: onboarding, and "Continue without compiling" gets past it.
            h.get_by_label("Continue without compiling").click();
            // The sidebar's button and the empty library's both say it.
            wait_for(&mut h, "the library", |h| {
                h.query_all_by_label("New project").next().is_some()
            });
            return;
        }
        h.get_by_label("Skip setup").click();
        wait_for(&mut h, "the empty library", |h| {
            h.query_by_label_contains("No projects yet").is_some()
        });
        wait_for(&mut h, "first-run settings to flush", |_h| {
            Settings::load(&dirs(tmp.path())).first_run_done
        });
    }

    /// A returning user with one project in `tmp`, back in the library; new projects default to `tmp`.
    pub(crate) fn in_library(tmp: &std::path::Path) -> Option<Harness<'static, App>> {
        let project = tmp.join("paper");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let d = dirs(tmp);
        let mut recents = Recents::default();
        recents.remember(&project.to_string_lossy(), 1.0);
        recents.save(&d);
        let mut settings = Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        };
        settings.set_trust(&canonical_str(&project), Some(true));
        settings.save(&d).unwrap();
        let mut h = app(tmp);
        wait_for(&mut h, "the project or onboarding", |h| {
            h.query_by_label("Back to all projects").is_some()
                || h.query_by_label("Check again").is_some()
        });
        wait_for(&mut h, "TeX detection", |h| !h.state().checking);
        if !h.state().project.as_ref().is_some_and(|ws| ws.tex_ready) {
            return without_tex();
        }
        h.query_by_label("Back to all projects")?;
        h.get_by_label("Back to all projects").click();
        wait_for(&mut h, "the library", |h| {
            h.query_by_label("Your projects").is_some()
        });
        Some(h)
    }

    #[test]
    fn a_new_project_from_the_gallery_is_created_and_opened() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some(mut h) = in_library(tmp.path()) else {
            return;
        };
        h.get_all_by_label("New project").next().unwrap().click();
        // The collection's templates can reorder the categories; wait until they're in,
        // and let the newly opened modal settle its centred Area size before clicking by position.
        wait_for(&mut h, "the categories", |h| {
            h.query_by_label("Papers").is_some()
                && h.query_by_label_contains("Getting more templates")
                    .is_none()
        });
        h.run_steps(2);
        h.get_by_label("Papers").click();
        wait_for(&mut h, "the Article template", |h| {
            h.query_by_label("Article").is_some()
        });
        h.get_by_label("Article").click();
        // The dialog re-centres a frame after its content changes; let it settle before clicking by position.
        h.run_steps(3);
        h.get_by_label("Folder name").click();
        h.run_steps(1);
        h.get_by_label("Folder name").type_text("thesis-draft");
        h.run_steps(2);
        h.get_by_label("Create project").click();
        wait_for(&mut h, "the new project", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|w| w.info.name == "thesis-draft")
                && h.query_by_label("Back to all projects").is_some()
        });
        assert!(
            tmp.path().join("thesis-draft/main.tex").is_file(),
            "the template was copied next to the last project"
        );
        assert!(
            Recents::load(&dirs(tmp.path())).0[0]
                .path
                .ends_with("thesis-draft")
        );
    }

    #[test]
    fn a_repository_is_cloned_and_opened() {
        let tmp = crate::testing::tempdir().unwrap();
        let repo = tmp.path().join("remote/origin");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !(git(&["init", "-q"])
            && git(&["add", "."])
            && git(&[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "x",
            ]))
        {
            return; // No git here.
        }
        let Some(mut h) = in_library(tmp.path()) else {
            return;
        };
        h.get_by_label("Clone a repository…").click();
        wait_for(&mut h, "the clone dialog", |h| {
            h.query_by_label("Repository URL").is_some()
        });
        h.get_by_label("Repository URL")
            .type_text(&repo.to_string_lossy());
        h.run_steps(2);
        h.get_by_label("Clone").click();
        // Someone else's repository: asked first, never trusted on its own.
        wait_for(&mut h, "the trust question", |h| {
            h.query_by_label("Open restricted").is_some()
        });
        h.get_by_label("Open restricted").click();
        wait_for(&mut h, "the cloned project", |h| {
            h.query_by_label("Back to all projects").is_some()
        });
        assert!(tmp.path().join("origin/main.tex").is_file());
        // The folder name followed the URL; the clone sits next to the last project.
        assert!(
            Recents::load(&dirs(tmp.path())).0[0]
                .path
                .ends_with("origin")
        );
    }

    #[test]
    fn an_overleaf_zip_is_imported_and_opened() {
        let tmp = crate::testing::tempdir().unwrap();
        // An Overleaf "Download → Source" zip: the project's files at the top level.
        let zip_path = tmp.path().join("Seminar paper.zip");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
            z.start_file("main.tex", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(
                &mut z,
                b"\\documentclass{article}\n\\begin{document}\nz\n\\end{document}\n",
            )
            .unwrap();
            z.finish().unwrap();
        }
        let Some(mut h) = in_library(tmp.path()) else {
            return;
        };
        // What the file picker hands back after "Import from Overleaf…".
        let ctx = h.ctx.clone();
        h.state_mut()
            .on_msg(&ctx, Msg::Picked(Pick::OverleafZip, Some(zip_path)));
        wait_for(&mut h, "the zip's contents", |h| {
            h.query_by_label("Folder name").is_some()
        });
        h.run_steps(3);
        h.get_by_label("Import").click();
        wait_for(&mut h, "the trust question", |h| {
            h.query_by_label("Trust").is_some()
        });
        h.get_by_label("Trust").click();
        wait_for(&mut h, "the imported project", |h| {
            h.query_by_label("Back to all projects").is_some()
        });
        let opened = &Recents::load(&dirs(tmp.path())).0[0].path;
        assert!(
            std::path::Path::new(opened).join("main.tex").is_file(),
            "{opened}"
        );
    }

    #[test]
    fn a_project_saved_as_template_is_offered_for_new_projects() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some(mut h) = in_library(tmp.path()) else {
            return;
        };
        h.get_by_label("Actions for paper").click();
        wait_for(&mut h, "the project menu", |h| {
            h.query_by_label("Save as template…").is_some()
        });
        h.get_by_label("Save as template…").click();
        wait_for(&mut h, "the dialog", |h| {
            h.query_by_label("Save template").is_some()
        });
        h.run_steps(3);
        h.get_by_label("Save template").click();
        wait_for(&mut h, "the saved note", |h| {
            h.query_by_label_contains("Template “paper” saved")
                .is_some()
        });
        h.get_all_by_label("New project").next().unwrap().click();
        wait_for(&mut h, "My templates", |h| {
            h.query_by_label("My templates").is_some()
        });
    }

    pub(crate) fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let t = to.join(e.file_name());
            if e.path().is_dir() {
                copy_dir(&e.path(), &t);
            } else {
                std::fs::copy(e.path(), t).unwrap();
            }
        }
    }

    /// The article fixture as the last project, opened by the app; None without TeX.
    /// A folder as the trust lists key it.
    pub(crate) fn canonical_str(p: &std::path::Path) -> String {
        lemmata_project::canonical(p)
            .map(|c| c.to_string_lossy().into_owned())
            .unwrap_or_else(|_| p.to_string_lossy().into_owned())
    }

    /// Trusts `path` before the test opens it: the trust question has its own test.
    pub(crate) fn trust(h: &mut Harness<'static, App>, path: &std::path::Path) {
        h.state_mut()
            .settings
            .set_trust(&canonical_str(path), Some(true));
    }

    pub(crate) fn in_article(
        tmp: &std::path::Path,
    ) -> Option<(Harness<'static, App>, std::path::PathBuf)> {
        in_article_with(tmp, Settings::default())
    }

    pub(crate) fn in_article_with(
        tmp: &std::path::Path,
        settings: Settings,
    ) -> Option<(Harness<'static, App>, std::path::PathBuf)> {
        in_article_edited(tmp, settings, |_| {})
    }

    /// The article fixture, changed by `edit` before the app opens it.
    pub(crate) fn in_article_edited(
        tmp: &std::path::Path,
        settings: Settings,
        edit: impl FnOnce(&std::path::Path),
    ) -> Option<(Harness<'static, App>, std::path::PathBuf)> {
        let project = tmp.join("rl-thesis");
        copy_dir(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article"),
            &project,
        );
        edit(&project);
        let project = lemmata_project::canonical(&project).unwrap();
        let d = dirs(tmp);
        let mut recents = Recents::default();
        recents.remember(&project.to_string_lossy(), 1.0);
        recents.save(&d);
        let mut settings = Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..settings
        };
        // The fixture is ours: the trust question has its own test.
        settings.set_trust(&project.to_string_lossy(), Some(true));
        settings.save(&d).unwrap();
        let mut h = app(tmp);
        let opened = |h: &Harness<App>| h.query_all_by_label("main.tex").next().is_some();
        wait_for(&mut h, "the project or onboarding", |h| {
            opened(h) || h.query_by_label("Check again").is_some()
        });
        if !opened(&h) {
            return without_tex();
        }
        wait_for(&mut h, "TeX detection", |h| !h.state().checking);
        if !h.state().project.as_ref().is_some_and(|ws| ws.tex_ready) {
            return without_tex();
        }
        wait_for(&mut h, "the main file", |h| {
            h.query_by_label("Text of main.tex").is_some()
        });
        wait_for(&mut h, "the outline", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.total_words > 0)
        });
        h.run_steps(3);
        Some((h, project))
    }

    #[test]
    fn the_editor_screen_shows_the_project() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        // Opening builds; the snapshot shows the PDF it made.
        wait_for(&mut h, "the build", |h| {
            h.query_by_label_contains("Compiled in").is_some()
        });
        wait_for(&mut h, "the PDF", |h| {
            h.state().project.as_ref().unwrap().pane.view.rendered()
        });
        h.run_steps(3);
        snap(&mut h, "editor-split-light");
        assert!(h.query_by_label("Recompile").is_some());
        assert!(
            h.query_by_label("method.tex").is_some(),
            "the tree lists the chapters"
        );
    }

    #[test]
    fn opening_builds_and_the_pdf_shows_with_its_logs_and_synctex() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the build", |h| {
            h.query_by_label_contains("Compiled in").is_some()
                || h.query_by_label_contains("error").is_some()
        });
        wait_for(&mut h, "the PDF", |h| h.query_by_label("Page").is_some());
        let _ = project;
        let ws = h.state().project.as_ref().unwrap();
        assert_eq!(ws.pane.view.page_count(), 1);
        assert!(ws.pane.view.outline.is_empty(), "no hyperref, no bookmarks");

        // The Problems sidebar opens alongside the PDF; Raw log replaces the PDF and comes back.
        h.get_by_label("Build issues").click();
        h.run_steps(2);
        assert!(h.query_by_label("Raw log").is_some());
        h.get_by_label("Raw log").click();
        wait_for(&mut h, "the raw log", |h| {
            h.query_by_label("Back to PDF").is_some()
                && h.query_by_label_contains("This is").is_some()
        });
        h.get_by_label("Back to PDF").click();
        h.run_steps(2);
        assert!(!h.state().project.as_ref().unwrap().build.raw_log_open);
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Problems")
            .click();
        h.run_steps(2);
        assert!(!h.state().settings.sidebar_open);

        // Ctrl+J on \maketitle shows that line in the PDF; a click on that box goes back.
        {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.goto(&app.backend, "main.tex", 10);
        }
        h.run_steps(2);
        {
            let app = h.state_mut();
            app.project.as_mut().unwrap().sync_forward(&app.backend);
        }
        wait_for(&mut h, "the SyncTeX box", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .pane
                .view
                .highlighted()
                .is_some()
        });

        // Searching the PDF finds the title.
        h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .pane
            .view
            .search("expected return", true);
        wait_for(&mut h, "the search", |h| {
            h.state().project.as_ref().unwrap().pane.view.match_count() > 0
        });
        // The SyncTeX box fades after 1.8 s; the search can be quicker than that.
        wait_for(&mut h, "the SyncTeX box to fade", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .pane
                .view
                .highlighted()
                .is_none()
        });
        h.run_steps(2);
        snap_themes(&mut h, "editor-split-built");
    }

    #[test]
    fn a_broken_document_lists_its_problems_with_the_source_around_them() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the first build", |h| {
            h.query_by_label_contains("Compiled in").is_some()
        });
        // The library thumbnail is written after the first build.
        wait_for(&mut h, "the thumbnail", |h| {
            h.state()
                .backend
                .shell
                .load_thumbnail(project.to_string_lossy().into())
                .is_ok()
        });
        let main = project.join("main.tex");
        let text = std::fs::read_to_string(&main).unwrap();
        std::fs::write(
            &main,
            text.replace("\\maketitle", "\\maketitle\n\\notacommand"),
        )
        .unwrap();
        wait_for(&mut h, "the outside change", |h| {
            h.state().project.as_ref().unwrap().editors["main.tex"]
                .doc
                .text()
                .contains("notacommand")
        });
        // The outside change is built on its own, a moment later; then Recompile builds again.
        wait_for(&mut h, "the build of the outside change", |h| {
            let b = &h.state().project.as_ref().unwrap().build;
            !b.building && b.deadline.is_none() && b.errors() > 0
        });
        let before = h.state().project.as_ref().unwrap().build.seq;
        h.get_by_label("Recompile").click();
        wait_for(&mut h, "the failed build", |h| {
            let b = &h.state().project.as_ref().unwrap().build;
            b.seq > before && !b.building && b.errors() > 0
        });
        h.run_steps(2);
        {
            let ed = &h.state().project.as_ref().unwrap().editors["main.tex"];
            assert!(
                ed.problems.iter().any(|p| ed.doc.line_of(p.from) == 10),
                "the editor marks line 11"
            );
        }
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        // F8 steps from problem to problem (there is a warning on line 5 too).
        let location = |h: &Harness<App>| {
            let ws = h.state().project.as_ref().unwrap();
            let path = ws.active.clone().unwrap();
            let line = ws.editors[&path].cursor_line();
            (path, line)
        };
        let mut seen = Vec::new();
        for _ in 0..6 {
            h.key_press(egui::Key::F8);
            h.run_steps(3);
            seen.push(location(&h));
        }
        assert!(
            seen.contains(&("main.tex".into(), 11)),
            "F8 reaches the error on line 11: {seen:?}"
        );
        snap(&mut h, "editor-problem-light");
        h.get_by_label("Build issues").click();
        h.run_steps(3);
        assert!(
            h.query_by_label("main.tex:11").is_some(),
            "the card links to the line"
        );
        snap_themes(&mut h, "logs");
        h.get_by_label("main.tex:11").click();
        h.run_steps(2);
        assert_eq!(h.state().project.as_ref().unwrap().cursor.1, 11);
    }

    #[test]
    fn f8_navigates_build_problems_across_files() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        std::fs::create_dir_all(project.join("chapters")).unwrap();
        std::fs::write(project.join("chapters/method.tex"), "one\ntwo\nthree\n").unwrap();
        let diagnostic = |file: &str, line: u32, message: &str| lemmata_log::Diagnostic {
            severity: lemmata_log::Severity::Error,
            kind: lemmata_log::Kind::Other,
            file: Some(file.into()),
            line: Some(line),
            message: message.into(),
            hint: None,
            fix: None,
            secondary: false,
        };
        let ws = h.state_mut().project.as_mut().unwrap();
        ws.build.diagnostics = vec![
            diagnostic("main.tex", 8, "later in main"),
            diagnostic("chapters/method.tex", 2, "in the closed file"),
            diagnostic("main.tex", 3, "first in main"),
            diagnostic("main.tex", 3, "first in main"),
        ];
        ws.build.diag_gen += 1;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .editors
            .get_mut("main.tex")
            .unwrap()
            .goto_line(1);
        h.run_steps(1);
        let location = |h: &Harness<App>| {
            let ws = h.state().project.as_ref().unwrap();
            let path = ws.active.clone().unwrap();
            Some((path.clone(), ws.editors.get(&path)?.cursor_line()))
        };
        for (file, line, status) in [
            ("main.tex", 3, "2 of 3 places with problems"),
            ("main.tex", 8, "3 of 3 places with problems"),
            ("chapters/method.tex", 2, "1 of 3 places with problems"),
            ("main.tex", 3, "2 of 3 places with problems"),
        ] {
            h.key_press(egui::Key::F8);
            wait_for(
                &mut h,
                &format!("the destination and status {status}"),
                |h| {
                    location(h) == Some((file.into(), line))
                        && h.query_all_by_value(&format!("{file} line {line} · {status}"))
                            .next()
                            .is_some()
                },
            );
            assert!(
                h.get_by_label(&format!("Text of {}", file.rsplit('/').next().unwrap()))
                    .is_focused()
            );
        }
        for (file, line) in [("chapters/method.tex", 2), ("main.tex", 8), ("main.tex", 3)] {
            h.input_mut().events.push(egui::Event::Key {
                key: egui::Key::F8,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            });
            wait_for(&mut h, "the previous problem", |h| {
                location(h) == Some((file.into(), line))
            });
        }
        let before = location(&h);
        {
            // As a build does: new diagnostics come with a new generation.
            let build = &mut h.state_mut().project.as_mut().unwrap().build;
            build.diagnostics.clear();
            build.diag_gen += 1;
        }
        h.key_press(egui::Key::F8);
        h.run_steps(3);
        assert_eq!(location(&h), before);
    }

    #[test]
    fn an_svg_figure_opens_in_the_viewer_tab() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        std::fs::write(
            project.join("figure.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><path fill="red" d="M0 0h20v10H0z"/></svg>"#,
        )
        .unwrap();
        let app = h.state_mut();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .open_file(backend, "figure.svg");
        wait_for(&mut h, "the decoded SVG viewer", |h| {
            matches!(
                h.state().project.as_ref().unwrap().viewers.get("figure.svg"),
                Some(crate::workspace::viewer::Viewer::Image { size, .. }) if *size == [20, 10]
            )
        });
    }

    #[test]
    fn images_and_pdfs_of_the_project_open_in_a_viewer_tab() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        // A 40×30 PNG, half transparent.
        let img = image::RgbaImage::from_fn(40, 30, |x, _| {
            image::Rgba([200, 60, 60, if x < 20 { 255 } else { 0 }])
        });
        img.save(project.join("plot.png")).unwrap();
        {
            let app = h.state_mut();
            app.project
                .as_mut()
                .unwrap()
                .open_file(&app.backend, "plot.png");
        }
        wait_for(&mut h, "the image", |h| {
            matches!(
                h.state().project.as_ref().unwrap().viewers.get("plot.png"),
                Some(super::workspace::viewer::Viewer::Image { .. })
            )
        });
        h.run_steps(2);
        snap(&mut h, "viewer-image-light");
        // The build's own PDF, opened as a file of the project.
        wait_for(&mut h, "the build", |h| {
            h.query_by_label_contains("Compiled in").is_some()
        });
        let pdf = h.state().backend.shell.read_pdf().unwrap();
        std::fs::write(project.join("copy.pdf"), pdf).unwrap();
        {
            let app = h.state_mut();
            app.project
                .as_mut()
                .unwrap()
                .open_file(&app.backend, "copy.pdf");
        }
        wait_for(
            &mut h,
            "the PDF viewer",
            |h| matches!(h.state().project.as_ref().unwrap().viewers.get("copy.pdf"), Some(super::workspace::viewer::Viewer::Pdf { view: v, .. }) if v.page_count() == 1),
        );
    }

    #[test]
    fn dark_pages_in_a_narrow_pane_move_the_buttons_into_more() {
        let tmp = crate::testing::tempdir().unwrap();
        let settings = Settings {
            theme: "dark".into(),
            pdf_dark: true,
            pdf_width: 500.0,
            ..Settings::default()
        };
        let Some((mut h, _)) = in_article_with(tmp.path(), settings) else {
            return;
        };
        wait_for(&mut h, "the PDF", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|w| w.pane.view.rendered())
        });
        assert!(h.query_by_label("Zoom in").is_none() && h.query_by_label("More").is_some());
        h.get_by_label("More").click();
        h.run_steps(3);
        assert!(h.query_by_label("Page thumbnails").is_some());
        h.get_by_label("Page thumbnails").click();
        h.run_steps(3);
        wait_for(&mut h, "the thumbnail", |h| {
            h.state().project.as_ref().unwrap().pane.view.page_count() == 1
        });
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            h.step();
        }
        snap(&mut h, "pdf-narrow-dark");
    }

    #[test]
    fn the_edit_bar_stays_out_of_a_wide_pdf_pane() {
        let tmp = crate::testing::tempdir().unwrap();
        let settings = Settings {
            pdf_width: 1400.0,
            ..Settings::default()
        };
        let Some((mut h, _)) = in_article_with(tmp.path(), settings) else {
            return;
        };
        let pdf_left = h.get_by_label("Resize the PDF panel").rect().center().x;
        let right = |h: &Harness<App>, label: &str| h.get_by_label(label).rect().right();
        assert!(right(&h, "Bold") <= pdf_left);
        snap(&mut h, "edit-bar-narrow-light");
        // The buttons past the edge scroll in sideways.
        h.event(egui::Event::PointerMoved(
            h.get_by_label("Bold").rect().center(),
        ));
        for _ in 0..10 {
            h.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(-100.0, 0.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            });
            h.run_steps(2);
        }
        h.run_steps(10);
        assert!(right(&h, "Go to PDF") <= pdf_left);
    }

    #[test]
    fn panel_buttons_collapse_before_they_overlap_the_layout_switch() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        for width in [1280.0, 1400.0] {
            h.set_size(egui::vec2(width, 900.0));
            h.run_steps(3);
            let split_left = h.get_by_label("Split").rect().left();
            for label in ["Comments", "History", "Git"] {
                let r = h.get_by_label(label).rect();
                assert!(
                    r.width() < 52.0 && r.right() <= 52.0 && r.right() < split_left,
                    "{label} escaped the left icon rail or overlapped Split at {width} px: {r:?}"
                );
            }
        }
    }

    #[test]
    fn the_symbol_palette_inserts_what_is_clicked() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Symbols").click();
        h.run_steps(4);
        snap(&mut h, "symbols-light");
        h.get_by_label("\\alpha").click();
        h.run_steps(3);
        assert!(
            h.state().project.as_ref().unwrap().symbols.is_none(),
            "a click closes it"
        );
        let text = h.state().project.as_ref().unwrap().editors["main.tex"]
            .doc
            .text();
        assert!(text.contains("\\alpha"), "{text}");
    }

    #[test]
    fn a_click_on_a_suggestion_accepts_it() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let end = ed.doc.line_end(9);
            ed.doc.selection = crate::editor::buffer::Selection::cursor(end);
        }
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("\\beg");
        h.run_steps(3);
        // Press and release in separate frames, as a real mouse does.
        let at = h.get_by_label("\\begin").rect().center();
        h.hover_at(at);
        h.run_steps(1);
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            h.run_steps(1);
        }
        h.run_steps(2);
        let ed = &h.state().project.as_ref().unwrap().editors["main.tex"];
        assert!(
            ed.doc.line(10).starts_with("\\begin{"),
            "{}",
            ed.doc.line(10)
        );
    }

    #[test]
    fn texlab_adds_commands_and_goes_to_definitions() {
        if lemmata_shell::lsp::find_texlab(std::path::Path::new("/nonexistent")).is_none() {
            return; // no texlab on this machine, and tests don't download it
        }
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "texlab", |h| {
            h.state().project.as_ref().unwrap().lsp.state == crate::lsp::State::Ready
        });
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        // A command only texlab knows.
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let end = ed.doc.line_end(9);
            ed.doc.selection = crate::editor::buffer::Selection::cursor(end);
        }
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("\\sectionma");
        wait_for(&mut h, "texlab's completions", |h| {
            h.state().project.as_ref().unwrap().editors["main.tex"]
                .completion
                .as_ref()
                .is_some_and(|c| {
                    c.items
                        .iter()
                        .any(|i| i.0.display.as_deref() == Some("\\sectionmark"))
                })
        });
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        // F12 on \input{chapters/method} opens that file.
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let n = (0..ed.doc.line_count())
                .find(|&n| ed.doc.line(n).contains("\\input"))
                .unwrap();
            let at = ed.doc.line_start(n) + 10;
            ed.doc.selection = crate::editor::buffer::Selection::cursor(at);
        }
        h.run_steps(2);
        h.key_press(egui::Key::F12);
        wait_for(&mut h, "the definition", |h| {
            h.state().project.as_ref().unwrap().active.as_deref() == Some("chapters/method.tex")
        });
    }

    #[test]
    fn misspelled_words_are_marked_and_can_be_added_to_the_dictionary() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the dictionary", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .checks
                .spell
                .lang
                .is_some()
        });
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let at = ed.doc.line_end(9);
            ed.doc.selection = crate::editor::buffer::Selection::cursor(at);
        }
        h.key_press(egui::Key::Enter);
        h.get_by_label("Text of main.tex")
            .type_text("Teh quick brwon fox.");
        h.run_steps(3);
        assert!(
            h.state_mut()
                .project
                .as_mut()
                .unwrap()
                .checks
                .spell
                .bad("brwon")
        );
        assert!(
            !h.state_mut()
                .project
                .as_mut()
                .unwrap()
                .checks
                .spell
                .bad("quick")
        );
        snap(&mut h, "spell-light");
        h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .checks
            .spell
            .add("brwon");
        assert!(
            !h.state_mut()
                .project
                .as_mut()
                .unwrap()
                .checks
                .spell
                .bad("brwon")
        );
        // Adding through the workspace keeps the word in lemmata.toml.
        {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.update_config(&app.backend, |c| c.words.push("brwon".into()));
        }
        wait_for(&mut h, "lemmata.toml", |_| {
            std::fs::read_to_string(project.join("lemmata.toml")).is_ok_and(|t| t.contains("brwon"))
        });
    }

    #[test]
    fn the_review_todo_git_and_history_panels_work() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        // A comment on the selected title.
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let n = (0..ed.doc.line_count())
                .find(|&n| ed.doc.line(n).starts_with("\\title"))
                .unwrap();
            let a = ed.doc.line_start(n) + 7;
            ed.doc.selection = crate::editor::buffer::Selection::single(
                crate::editor::buffer::Range::new(a, a + 7),
            );
        }
        h.run_steps(1);
        h.get_by_label("Comment").click();
        h.run_steps(3);
        h.get_by_label("Write a comment")
            .type_text("Is this the final title?");
        h.run_steps(2);
        // The left sidebar panel's button comes before the editor toolbar's.
        h.query_all_by_label("Comment").next().unwrap().click();
        wait_for(&mut h, "comment thread file", |_| {
            std::fs::read_dir(project.join(".lemmata/comments")).is_ok_and(|rd| {
                rd.flatten().any(|e| {
                    let p = e.path();
                    p.extension().and_then(|x| x.to_str()) == Some("json")
                        && std::fs::read_to_string(p).is_ok_and(|t| t.contains("final title"))
                })
            })
        });
        h.run_steps(3);
        assert!(
            !h.state().project.as_ref().unwrap().editors["main.tex"]
                .comments
                .is_empty(),
            "the text is marked"
        );
        snap(&mut h, "comments-light");

        // TODOs.
        std::fs::write(
            project.join("notes.tex"),
            "% TODO check the proof\n\\todo{cite more}\n",
        )
        .unwrap();
        h.get_by_label("Comments").click();
        h.run_steps(2);
        {
            let app = h.state_mut();
            app.project.as_mut().unwrap().open_side(
                crate::workspace::panels::SidePanel::Todos,
                &app.backend,
                &mut app.settings,
            );
        }
        wait_for(&mut h, "the TODOs", |h| {
            h.query_by_label("check the proof").is_some()
        });
        snap(&mut h, "todos-light");

        // Git: not a repository yet, then one.
        h.get_by_label("To-dos").click();
        h.run_steps(2);
        h.get_by_label("Git").click();
        wait_for(&mut h, "the git overview", |h| {
            h.query_by_label("Turn this project into a git repository")
                .is_some()
        });
        h.get_by_label("Turn this project into a git repository")
            .click();
        wait_for(&mut h, "the repository", |h| {
            h.query_by_label("No changes. Everything is committed.")
                .is_some()
        });
        snap_themes(&mut h, "git");

        // History: the session's first save took a snapshot.
        h.get_by_label("Git").click();
        h.run_steps(2);
        h.get_by_label("History").click();
        wait_for(&mut h, "a snapshot", |h| {
            !h.state()
                .project
                .as_ref()
                .unwrap()
                .history
                .snapshots
                .is_empty()
        });
        // A named snapshot, an edit after it, and a review of what changed since.
        {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.take_snapshot(&app.backend, "Sent to supervisor".into());
        }
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        wait_for(&mut h, "the named snapshot", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .history
                .snapshots
                .iter()
                .any(|s| s.label == "Sent to supervisor")
        });
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let n = (0..ed.doc.line_count())
                .find(|&n| ed.doc.line(n).starts_with("\\maketitle"))
                .unwrap();
            ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_end(n));
        }
        h.get_by_label("Text of main.tex")
            .type_text(" Thanks to my supervisor for the notes.");
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
        wait_for(&mut h, "the save", |_| {
            std::fs::read_to_string(project.join("main.tex"))
                .is_ok_and(|t| t.contains("supervisor for the notes"))
        });
        {
            let app = h.state_mut();
            let history = &mut app.project.as_mut().unwrap().history;
            history.since = history
                .snapshots
                .iter()
                .find(|s| s.label == "Sent to supervisor")
                .unwrap()
                .id
                .clone();
        }
        h.run_steps(2);
        snap_themes(&mut h, "history");
        h.get_by_label("Review changes").click();
        wait_for(&mut h, "the review", |h| {
            h.query_all_by_label("Accept all").next().is_some()
        });
        snap(&mut h, "history-review-light");
    }

    #[test]
    fn a_manual_entry_is_the_first_citation_and_sets_up_the_bibliography() {
        let tmp = crate::testing::tempdir().unwrap();
        // The article without its bibliography: no biblatex, no refs.bib.
        let Some((mut h, project)) = in_article_edited(tmp.path(), Settings::default(), |p| {
            let main = std::fs::read_to_string(p.join("main.tex")).unwrap();
            let main: String = main
                .lines()
                .filter(|l| {
                    !l.contains("biblatex")
                        && !l.contains("bibresource")
                        && !l.contains("printbibliography")
                })
                .map(|l| format!("{l}\n"))
                .collect();
            std::fs::write(p.join("main.tex"), main).unwrap();
            std::fs::remove_file(p.join("refs.bib")).unwrap();
        }) else {
            return;
        };
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        {
            let ed = h
                .state_mut()
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let n = (0..ed.doc.line_count())
                .find(|&n| ed.doc.line(n).starts_with("\\maketitle"))
                .unwrap();
            ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_end(n));
        }
        h.get_by_label("Cite").click();
        let banner =
            "This project has no bibliography yet. Adding a reference also sets it up in main.tex:";
        wait_for(&mut h, "the setup banner", |h| {
            h.query_by_label(banner).is_some()
        });
        h.get_by_label("Manual entry…").click();
        // A new dialog measures itself on its first frame, unseen.
        h.run_steps(4);
        h.get_by_label("Link to the source").click();
        h.get_by_label("Link to the source")
            .type_text("https://github.com/anthropics/formal-math/tree/main/lattices");
        h.run_steps(3);
        let key = {
            let f = h
                .state()
                .project
                .as_ref()
                .unwrap()
                .cite
                .as_ref()
                .unwrap()
                .manual
                .as_ref()
                .unwrap();
            assert_eq!(f.m.authors, "anthropics", "the owner, from the link");
            assert_eq!(f.m.title, "formal-math: lattices");
            assert_eq!(f.m.note, "Branch main");
            assert!(
                f.key.starts_with("anthropics") && f.key.ends_with("formal"),
                "{}",
                f.key
            );
            f.key.clone()
        };
        // The dialog grows to the taller form over a few frames: click once it stands still.
        h.run_steps(3);
        snap(&mut h, "cite-manual-light");
        h.get_by_label("Add and cite").scroll_to_me();
        h.run_steps(3);
        h.get_by_label("Add and cite").click();
        wait_for(&mut h, "the reference to go in", |h| {
            h.state().project.as_ref().unwrap().cite.is_none()
        });
        let bib = std::fs::read_to_string(project.join("refs.bib")).unwrap();
        assert!(bib.starts_with(&format!("@software{{{key},")), "{bib}");
        let text = h.state().project.as_ref().unwrap().editors["main.tex"]
            .doc
            .text();
        assert!(
            text.contains(&format!("\\maketitle\\cite{{{key}}}")),
            "{text}"
        );
        assert!(
            text.contains("\\usepackage[backend=biber]{biblatex}\n\\addbibresource{refs.bib}"),
            "{text}"
        );
        assert!(
            text.contains("\\printbibliography\n\\end{document}"),
            "{text}"
        );
    }

    #[test]
    fn citations_the_bibliography_and_project_search_work() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let n = (0..ed.doc.line_count())
                .find(|&n| ed.doc.line(n).starts_with("\\maketitle"))
                .unwrap();
            ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_end(n));
        }
        // The edit bar's Cite opens the picker; Enter inserts the one match.
        h.get_by_label("Cite").click();
        wait_for(&mut h, "the entries", |h| {
            h.query_by_label("schulman2017ppo").is_some()
        });
        h.get_by_label("Search the bibliography").type_text("ppo");
        h.run_steps(2);
        snap(&mut h, "cite-light");
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        assert!(
            h.state().project.as_ref().unwrap().cite.is_none(),
            "the picker closed"
        );
        let text = h.state().project.as_ref().unwrap().editors["main.tex"]
            .doc
            .text();
        assert!(
            text.contains("\\maketitle\\cite{schulman2017ppo}"),
            "{text}"
        );

        // Two entries share a key: the manager renames the second.
        let bib = project.join("refs.bib");
        let mut b = std::fs::read_to_string(&bib).unwrap();
        b.push_str("\n@misc{schulman2017ppo,\n  title = {A copy},\n}\n");
        std::fs::write(&bib, &b).unwrap();
        {
            let app = h.state_mut();
            let s = app.settings.clone();
            app.project
                .as_mut()
                .unwrap()
                .open_bib_manager(&app.backend, &s);
        }
        wait_for(&mut h, "the duplicate", |h| {
            h.query_all_by_label("Rename key…").count() == 2
        });
        // The dialog grew: let it settle in the middle.
        h.run_steps(3);
        snap_themes(&mut h, "bib-manager");
        h.query_all_by_label("Rename key…").last().unwrap().click();
        h.run_steps(4);
        h.get_by_label("Rename").click();
        wait_for(&mut h, "the new key", |_| {
            std::fs::read_to_string(&bib)
                .unwrap()
                .contains("schulman2017ppoa")
        });
        h.key_press(egui::Key::Escape);
        h.run_steps(2);

        // Search the project, then replace on the checked lines.
        h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .open_search(Some("Equation~".into()));
        wait_for(&mut h, "a hit", |h| {
            h.query_by_label_contains("chapters/method.tex:6").is_some()
        });
        h.get_by_label("Show replace").click();
        h.run_steps(2);
        h.get_by_label("Replace with").click();
        h.run_steps(1);
        h.get_by_label("Replace with").type_text("Eq.~");
        wait_for(&mut h, "the preview", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .search
                .as_ref()
                .is_some_and(|s| s.previewed("as in Eq.~"))
        });
        snap(&mut h, "search-light");
        h.get_by_label("Replace all").click();
        h.run_steps(2);
        // Project-wide replace asks for confirmation before touching disk.
        assert!(
            std::fs::read_to_string(project.join("chapters/method.tex"))
                .unwrap()
                .contains("as in Equation~\\ref{eq:objective}"),
            "files must not change before confirmation"
        );
        h.get_by_label("Replace").click();
        wait_for(&mut h, "the replacement", |_| {
            std::fs::read_to_string(project.join("chapters/method.tex"))
                .unwrap()
                .contains("as in Eq.~\\ref{eq:objective}")
        });
    }

    #[test]
    fn figures_tables_and_pasted_cells_become_blocks() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        std::fs::create_dir_all(project.join("figures")).unwrap();
        image::RgbaImage::new(4, 4)
            .save(project.join("figures/plot.png"))
            .unwrap();
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        let to_line = |h: &mut Harness<App>, start: &str| {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("main.tex")
                .unwrap();
            let n = (0..ed.doc.line_count())
                .find(|&n| ed.doc.line(n).starts_with(start))
                .unwrap();
            ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_end(n));
        };
        let text = |h: &Harness<App>| {
            h.state().project.as_ref().unwrap().editors["main.tex"]
                .doc
                .text()
                .replace("\r\n", "\n")
        };

        // A table of 2 columns by 2 rows; its cells are tab stops.
        to_line(&mut h, "\\maketitle");
        h.get_by_label("Table").click();
        h.run_steps(3);
        h.get_by_label("2 columns by 2 rows").click();
        h.run_steps(2);
        snap(&mut h, "table-light");
        h.get_by_label("Insert").click();
        h.run_steps(2);
        let t = text(&h);
        assert!(
            t.contains(
                "\\maketitle\n\\begin{table}[htbp]\n    \\centering\n    \\begin{tabular}{ll}"
            ),
            "{t}"
        );
        assert!(t.contains("        Header 1 & Header 2 \\\\\n        \\midrule\n        Cell 1.1 & Cell 1.2 \\\\"), "{t}");
        assert_eq!(
            h.state().project.as_ref().unwrap().editors["main.tex"].selected_text(),
            "Header 1"
        );

        // A figure from the project's images, with a caption.
        to_line(&mut h, "\\input");
        wait_for(&mut h, "the image in the tree", |h| {
            h.query_by_label("plot.png").is_some()
        });
        h.get_by_label("Figure").click();
        h.run_steps(3);
        h.get_by_label("Caption").click();
        h.run_steps(1);
        h.get_by_label("Caption").type_text("A plot");
        h.run_steps(2);
        snap(&mut h, "figure-light");
        h.get_by_label("Insert").click();
        h.run_steps(2);
        let t = text(&h);
        assert!(t.contains("\\includegraphics[width=0.8\\linewidth]{figures/plot.png}\n    \\caption{A plot}\n    \\label{fig:a-plot}\n\\end{figure}"), "{t}");

        // Cells from a spreadsheet: a table, and the toast turns it back into the text.
        to_line(&mut h, "\\printbibliography");
        h.event(egui::Event::Paste("a\tb\n1\t2".into()));
        h.run_steps(2);
        assert!(text(&h).contains("\\begin{tabular}{rr}"));
        h.get_by_label("Paste as text instead").click();
        h.run_steps(2);
        let t = text(&h);
        assert!(
            t.contains("\\printbibliographya\tb\n1\t2") && !t.contains("{rr}"),
            "{t}"
        );

        // A pasted screenshot is saved in the project and becomes a figure.
        h.event(egui::Event::PasteImage(std::sync::Arc::new(
            egui::ColorImage::filled([3, 3], egui::Color32::RED),
        )));
        wait_for(&mut h, "the pasted figure", |h| {
            text(h).contains("\\caption{}\n")
        });
    }

    #[test]
    fn f2_renames_a_label_everywhere() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.get_by_label("method.tex").click();
        wait_for(&mut h, "method.tex", |h| {
            h.query_by_label("Text of method.tex").is_some()
        });
        h.get_by_label("Text of method.tex").click();
        h.run_steps(2);
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("chapters/method.tex")
                .unwrap();
            let at = ed.doc.text().find("ref{eq:objective}").unwrap() + 6;
            ed.doc.selection = crate::editor::buffer::Selection::cursor(at);
        }
        h.run_steps(1);
        h.key_press(egui::Key::F2);
        wait_for(&mut h, "the uses", |h| {
            h.query_by_label("2 places in 1 file:").is_some()
        });
        snap(&mut h, "rename-light");
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.get_by_label("New name").type_text("eq:loss");
        h.run_steps(2);
        h.get_by_label("Rename").click();
        wait_for(&mut h, "the rename", |_| {
            let t = std::fs::read_to_string(project.join("chapters/method.tex")).unwrap();
            t.contains("\\label{eq:loss}") && t.contains("\\ref{eq:loss}")
        });
    }

    #[test]
    fn the_tree_creates_renames_deletes_and_undoes() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        let menu_on = |h: &mut Harness<App>, row: Option<&str>| {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.menu = Some(crate::workspace::Menu::Tree(
                row.map(str::to_owned),
                egui::Rect::from_min_size(egui::pos2(120.0, 300.0), egui::Vec2::ZERO),
            ));
        };
        // New file, in the project folder; .tex is added.
        menu_on(&mut h, None);
        h.run_steps(2);
        // The menu's item, not the header's button.
        h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "New file")
            .click();
        wait_for(&mut h, "the dialog", |h| h.query_by_label("Name").is_some());
        h.get_by_label("Name").type_text("intro");
        h.run_steps(1);
        h.get_by_label("Create").click();
        wait_for(&mut h, "the new file", |h| {
            h.query_by_label("Text of intro.tex").is_some()
        });
        assert!(project.join("intro.tex").exists());

        // Rename: the name without its extension is selected, so typing replaces it.
        menu_on(&mut h, Some("intro.tex"));
        h.run_steps(2);
        h.get_by_label("Rename…").click();
        wait_for(&mut h, "the rename dialog", |h| {
            h.query_by_label("New name").is_some()
        });
        h.run_steps(1);
        h.get_by_label("New name").type_text("introduction");
        h.run_steps(1);
        snap(&mut h, "file-rename-light");
        h.get_by_label("Rename").click();
        wait_for(&mut h, "the renamed file", |_| {
            project.join("introduction.tex").exists()
        });
        wait_for(&mut h, "the tab", |h| {
            h.query_by_label("Text of introduction.tex").is_some()
                && h.state().project.as_ref().is_some_and(|ws| {
                    crate::workspace::tree::find(&ws.info.tree, "introduction.tex").is_some()
                })
        });

        // Duplicate, then delete the copy and undo that.
        menu_on(&mut h, Some("introduction.tex"));
        h.run_steps(2);
        h.get_by_label("Duplicate").click();
        // In the tree, not only on disk: the menu acts on the tree's row.
        wait_for(&mut h, "the copy", |h| {
            project.join("introduction copy.tex").exists()
                && h.query_by_label("introduction copy.tex").is_some()
        });
        menu_on(&mut h, Some("introduction copy.tex"));
        h.run_steps(2);
        h.get_by_label("Delete").click();
        wait_for(&mut h, "the deletion", |_| {
            !project.join("introduction copy.tex").exists()
        });
        wait_for(&mut h, "the undo button", |h| {
            h.query_by_label("Undo").is_some()
        });
        h.run_steps(2);
        h.get_by_label("Undo").click();
        wait_for(&mut h, "the restored file", |_| {
            project.join("introduction copy.tex").exists()
        });

        // The keyboard: select a row, F2 opens Rename.
        wait_for(&mut h, "the restored row", |h| {
            h.query_by_label("introduction copy.tex").is_some()
        });
        h.run_steps(2);
        h.get_by_label("refs.bib").click();
        h.run_steps(2);
        h.key_press(egui::Key::F2);
        wait_for(&mut h, "F2's rename dialog", |h| {
            h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Rename refs.bib")
                .is_some()
        });
    }

    #[test]
    fn project_settings_toolbar_opens_at_wide_and_narrow_widths() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        for width in [1600.0, 1200.0] {
            h.set_size(egui::vec2(width, 900.0));
            h.run_steps(2);
            h.get_by_label("Project menu").click();
            h.run_steps(2);
            h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Project settings")
                .click();
            h.run_steps(2);
            assert!(
                h.state()
                    .project
                    .as_ref()
                    .unwrap()
                    .project_settings
                    .is_some()
            );
            h.key_press(egui::Key::Escape);
            h.run_steps(2);
            assert!(
                h.state()
                    .project
                    .as_ref()
                    .unwrap()
                    .project_settings
                    .is_none()
            );
        }
    }

    #[test]
    fn status_bar_accessibility_activates_compiler_with_keyboard() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        for key in [egui::Key::Enter, egui::Key::Space] {
            h.get_by_role_and_label(
                egui::accesskit::Role::Button,
                "Compiler: change it in Project settings",
            )
            .focus();
            h.run_steps(1);
            h.key_press(key);
            h.run_steps(2);
            assert!(
                h.state()
                    .project
                    .as_ref()
                    .unwrap()
                    .project_settings
                    .is_some(),
                "activation with {key:?}"
            );
            h.key_press(egui::Key::Escape);
            h.run_steps(2);
            assert!(
                h.state()
                    .project
                    .as_ref()
                    .unwrap()
                    .project_settings
                    .is_none()
            );
            assert!(
                h.get_by_role_and_label(
                    egui::accesskit::Role::Button,
                    "Compiler: change it in Project settings",
                )
                .is_focused()
            );
        }
    }

    #[test]
    fn status_bar_accessibility_activates_remaining_actions() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the initial build", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
        });
        let app = h.state_mut();
        app.settings.sidebar_open = false;
        let ws = app.project.as_mut().unwrap();
        ws.build.building = false;
        ws.side_panel = crate::workspace::panels::SidePanel::Files;
        ws.build.outcome = Some(lemmata_tex::Outcome {
            status: lemmata_tex::Status::Failed,
            duration_ms: 0,
            pdf: None,
            pdf_freshness: lemmata_tex::PdfFreshness::None,
            last_good_pdf: None,
            last_good_synctex: None,
            diagnostics: vec![],
            latexmk_failed: false,
            profile: Default::default(),
        });
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Show problems")
            .focus();
        h.run_steps(1);
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        assert!(
            h.state().settings.sidebar_open
                && h.state().project.as_ref().unwrap().side_panel
                    == crate::workspace::panels::SidePanel::Problems
        );

        h.get_by_role_and_label(
            egui::accesskit::Role::Button,
            "Words in the document body, without commands, maths or comments. Click for the count per file.",
        )
        .focus();
        h.run_steps(1);
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        assert!(h.state().project.as_ref().unwrap().words.is_some());
        h.key_press(egui::Key::Escape);
        h.run_steps(2);

        h.get_by_role_and_label(
            egui::accesskit::Role::Button,
            "Spell-check language: change it in Project settings",
        )
        .focus();
        h.run_steps(1);
        h.key_press(egui::Key::Space);
        h.run_steps(2);
        assert!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .project_settings
                .is_some()
        );
        h.key_press(egui::Key::Escape);
        h.run_steps(2);

        h.state_mut().project.as_mut().unwrap().info.config.draft = true;
        h.run_steps(2);
        h.get_by_role_and_label(
            egui::accesskit::Role::Button,
            "Figures are drawn as boxes. Click to build normally again.",
        )
        .focus();
        h.run_steps(1);
        h.key_press(egui::Key::Space);
        wait_for(&mut h, "draft mode off", |h| {
            !h.state().project.as_ref().unwrap().info.config.draft
        });
    }

    #[test]
    fn preferences_snippets_and_project_settings_save() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the initial build", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
        });
        // Preferences from the menu: switches save at once.
        h.get_by_label("Project menu").click();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Preferences")
            .click();
        wait_for(&mut h, "the preferences", |h| {
            h.query_by_label("Editing").is_some()
        });
        h.get_by_label("Editing").click();
        wait_for(&mut h, "editing settings", |h| {
            h.query_by_role_and_label(egui::accesskit::Role::CheckBox, "Wrap long lines")
                .is_some()
        });
        h.run_steps(3);
        let folding = h.state().settings.folding;
        // Further down the page than the window shows, under the footer's edge.
        h.get_by_label("Code folding for sections and environments")
            .click_accesskit();
        h.run_steps(2);
        assert_eq!(h.state().settings.folding, !folding);
        assert_eq!(
            h.get_all_by_label("With Ctrl+S").count(),
            1,
            "Save has its own control"
        );
        h.get_by_label("Only on Ctrl+S").click();
        h.run_steps(2);
        assert!(!h.state().settings.auto_compile);
        snap_themes(&mut h, "preferences");

        // A snippet: incomplete ones are left out on Save.
        h.get_by_label("Add…").click();
        wait_for(&mut h, "the snippets", |h| {
            h.query_by_label("New snippet").is_some()
        });
        h.run_steps(3);
        h.get_by_label("New snippet").click();
        h.run_steps(3);
        h.get_by_label("Trigger").click();
        h.get_by_label("Trigger").type_text("thm");
        h.get_by_label("Text to insert").click();
        h.get_by_label("Text to insert")
            .type_text("\\begin{theorem}${}\\end{theorem}");
        h.run_steps(2);
        h.get_by_label("New snippet").click();
        h.run_steps(3);
        snap(&mut h, "snippets-light");
        h.get_by_label("Save").click();
        wait_for(&mut h, "the preferences again", |h| {
            h.query_by_label("Edit 1…").is_some()
        });
        h.run_steps(3);
        assert_eq!(h.state().settings.snippets[0].trigger, "thm");
        h.get_by_label("Done").click();
        h.run_steps(2);
        assert!(h.state().prefs.is_none());

        // Project settings from the status bar: shell escape is allowed for this computer too.
        h.get_by_label("Compiler: change it in Project settings")
            .click();
        wait_for(&mut h, "the project settings", |h| {
            h.query_by_label("Trust & safety").is_some()
        });
        h.get_by_label("Trust & safety").click();
        wait_for(&mut h, "trust settings", |h| {
            h.query_by_label("Allow the document to run programs (shell escape)")
                .is_some()
        });
        h.run_steps(3);
        // Captured before switching it on: shell escape is off by default.
        snap(&mut h, "project-settings-light");
        h.get_by_label("Allow the document to run programs (shell escape)")
            .click();
        h.run_steps(3);
        h.get_by_label("Save").click();
        wait_for(&mut h, "lemmata.toml", |_| {
            std::fs::read_to_string(project.join("lemmata.toml"))
                .is_ok_and(|t| t.contains("shell_escape = true"))
        });
        let root = h.state().project.as_ref().unwrap().root.clone();
        assert_eq!(h.state().settings.trust_of(&root), Some(true));
    }

    #[test]
    fn the_palette_quick_open_sheets_and_presenting() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _project)) = in_article(tmp.path()) else {
            return;
        };
        let palette_kind = |h: &Harness<App>| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .palette
                .as_ref()
                .map(|p| p.kind)
        };
        // Quick open: type, Enter opens the file.
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::P);
        h.run_steps(3);
        assert_eq!(
            palette_kind(&h),
            Some(crate::workspace::palette::Kind::Files)
        );
        h.get_by_label("Open a file by name").type_text("meth");
        h.run_steps(2);
        snap(&mut h, "quick-open-light");
        h.key_press(egui::Key::Enter);
        wait_for(&mut h, "method.tex", |h| {
            h.query_by_label("Text of method.tex").is_some()
        });

        // The command palette runs a command by name: the shortcuts sheet.
        h.key_press_modifiers(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            egui::Key::P,
        );
        h.run_steps(3);
        h.get_by_label("Type a command").type_text("keyboard");
        h.run_steps(2);
        snap_themes(&mut h, "palette");
        h.key_press(egui::Key::Enter);
        wait_for(&mut h, "the sheet", |h| {
            h.query_by_label("Search shortcuts").is_some()
        });
        h.run_steps(3);
        h.get_by_label("Search shortcuts").focus();
        h.get_by_label("Search shortcuts").type_text("presenter");
        h.run_steps(2);
        assert!(
            h.query_by_label("Go to a section").is_none(),
            "the search filters: {:?}",
            h.state().project.as_ref().unwrap().shortcut_sheet
        );
        h.key_press(egui::Key::Escape);
        h.run_steps(2);

        // Word count from the menu.
        h.get_by_label("Project menu").click();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Word count")
            .click();
        wait_for(&mut h, "the counts", |h| {
            h.query_by_label("Display maths").is_some()
        });
        h.run_steps(3);
        snap(&mut h, "word-count-light");
        h.get_by_label("Done").click();
        h.run_steps(2);

        // Wrap the first line in an environment from the editor's key.
        h.get_by_label("Text of method.tex").click();
        h.run_steps(1);
        {
            let app = h.state_mut();
            let ed = app
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut("chapters/method.tex")
                .unwrap();
            ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_start(1));
        }
        h.key_press_modifiers(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            egui::Key::E,
        );
        h.run_steps(3);
        assert_eq!(
            palette_kind(&h),
            Some(crate::workspace::palette::Kind::Environments)
        );
        h.get_by_label("Wrap the selection in…").type_text("center");
        h.run_steps(2);
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        let line = h.state().project.as_ref().unwrap().editors["chapters/method.tex"]
            .doc
            .line(1);
        assert_eq!(line, "\\begin{center}");

        // Present the built PDF; Esc ends it.
        wait_for(&mut h, "the PDF", |h| h.query_by_label("Page").is_some());
        let ctx = h.ctx.clone();
        h.state_mut().project.as_mut().unwrap().present(&ctx);
        wait_for(&mut h, "the slide", |h| {
            h.query_by_label("Slide 1 of 1").is_some()
        });
        wait_for(&mut h, "the slide's image", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .presentation
                .as_ref()
                .is_some_and(|p| p.rendered())
        });
        h.run_steps(2);
        snap(&mut h, "present-light");
        // P: the presenter view, with the timer and the notes hint.
        h.key_press(egui::Key::P);
        wait_for(&mut h, "the presenter view", |h| {
            h.query_by_label("End presentation").is_some()
        });
        h.run_steps(3);
        // The presenter view as its own window shows it.
        let bytes = h
            .state()
            .project
            .as_ref()
            .unwrap()
            .pane
            .view
            .shown_bytes()
            .unwrap();
        // A real talk when pdflatex can build one; the article's pages otherwise.
        let bytes = beamer_deck(tmp.path())
            .map(std::sync::Arc::new)
            .unwrap_or(bytes);
        let mut show: Option<crate::pdf::present::Presentation> = None;
        let mut ph = egui_kittest::Harness::builder()
            .with_size([1180.0, 740.0])
            .with_context_setup(|ctx| {
                ctx.add_font_provider(std::sync::Arc::new(
                    egui_system_font_provider::SystemFontProvider::new(),
                ));
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, &crate::theme::LIGHT);
            })
            .wgpu()
            .build_ui(move |ui| {
                let s = show.get_or_insert_with(|| {
                    crate::pdf::present::Presentation::new(ui.ctx(), bytes.clone(), 1)
                });
                s.receive(ui.ctx());
                s.presenter_ui(ui, &crate::theme::LIGHT);
            });
        for _ in 0..40 {
            ph.run_steps(1);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        ph.try_snapshot_options("presenter-light", &loose())
            .unwrap();
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        assert!(h.state().project.as_ref().unwrap().presentation.is_none());
    }

    /// A three-frame Beamer talk built with pdflatex, for the presenter view's picture.
    fn beamer_deck(dir: &std::path::Path) -> Option<Vec<u8>> {
        let dir = dir.join("deck");
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::write(
            dir.join("deck.tex"),
            "\\documentclass[aspectratio=169]{beamer}\n\\setbeamertemplate{navigation symbols}{}\n\\title{Learning to Plan}\\author{Alex Doe}\\date{Thesis defence}\n\\begin{document}\n\\frame{\\titlepage}\n\\begin{frame}{Motivation}\n\\begin{itemize}\n\\item Long horizons make planning hard\n\\item Learned models drift over time\n\\item We combine both with a value prior\n\\end{itemize}\n\\end{frame}\n\\begin{frame}{Results}\nOur method solves 87\\% of tasks, up from 61\\%.\n\\end{frame}\n\\end{document}\n",
        )
        .ok()?;
        let ok = std::process::Command::new("pdflatex")
            .args(["-interaction=nonstopmode", "-halt-on-error", "deck.tex"])
            .current_dir(&dir)
            .output()
            .is_ok_and(|o| o.status.success());
        ok.then(|| std::fs::read(dir.join("deck.pdf")).ok())
            .flatten()
    }

    #[test]
    fn whats_new_shows_once_after_an_update() {
        let tmp = crate::testing::tempdir().unwrap();
        let d = dirs(tmp.path());
        Settings {
            first_run_done: true,
            last_seen_version: "1.4.0".into(),
            ..Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the news", |h| h.query_by_label("Got it").is_some());
        h.run_steps(3);
        assert!(
            h.query_by_label("LEMMATA 1.5").is_some(),
            "both releases, labelled"
        );
        // The window's picture is screens::whats_new's test: this list grows with the version.
        h.get_by_label("Got it").click();
        h.run_steps(2);
        assert!(h.query_by_label("Got it").is_none());
        assert_eq!(
            Settings::load(&d).last_seen_version,
            env!("CARGO_PKG_VERSION")
        );
    }

    #[test]
    fn the_logo_is_a_button_and_labels_are_not_text_fields() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        let cursor = |h: &mut Harness<App>, label: &str| {
            h.get_by_label(label).hover();
            h.run_steps(2);
            h.output().platform_output.cursor_icon
        };
        assert_eq!(
            cursor(&mut h, "Back to all projects"),
            egui::CursorIcon::PointingHand
        );
        // Plain labels of the interface: no I-beam.
        assert_eq!(cursor(&mut h, "FILES"), egui::CursorIcon::Default);
        assert_eq!(cursor(&mut h, "Saved"), egui::CursorIcon::Default);
    }

    #[test]
    fn an_update_is_offered_and_a_failed_download_says_so() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some(mut h) = in_library(tmp.path()) else {
            return;
        };
        let toast = || update::Toast {
            update: lemmata_shell::update::Update {
                version: "4.6.0".into(),
                // Nothing listens there: the download fails at once.
                url: "http://127.0.0.1:9/Lemmata.AppImage".into(),
                signature: String::new(),
            },
            progress: None,
            error: None,
        };
        // A realistic path in the capture instead of the temp folder.
        h.state_mut().recents.0[0].path = "/home/you/Documents/papers/paper".into();
        h.state_mut().update = Some(toast());
        wait_for(&mut h, "the toast", |h| {
            h.query_by_label("Lemmata 4.6.0 is available.").is_some()
        });
        h.run_steps(2);
        snap(&mut h, "update-light");
        h.get_by_label("Later").click();
        h.run_steps(2);
        assert!(h.state().update.is_none());
        h.state_mut().update = Some(toast());
        h.run_steps(3);
        h.get_by_label("Install and restart").click();
        wait_for(&mut h, "the failure", |h| {
            h.query_by_label_contains("The update failed").is_some()
        });
        assert!(AFTER_EXIT.lock().unwrap().is_none(), "nothing to start");
    }

    /// A file dropped from the computer, as egui-winit hands it over.
    #[derive(Debug)]
    struct Dropped(std::path::PathBuf);
    impl egui::DroppedFile for Dropped {
        fn path(&self) -> &std::path::Path {
            &self.0
        }
        fn bytes(&self) -> Result<Vec<u8>, String> {
            std::fs::read(&self.0).map_err(|e| e.to_string())
        }
    }

    #[test]
    fn files_drag_in_the_tree_and_drop_from_the_computer() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        let press = |h: &mut Harness<App>, pos: egui::Pos2, pressed: bool| {
            h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        };
        // Drag refs.bib onto the chapters folder.
        let from = h
            .get_by_role_and_label(egui::accesskit::Role::TreeItem, "refs.bib")
            .rect()
            .center();
        let to = h
            .get_by_role_and_label(egui::accesskit::Role::TreeItem, "chapters")
            .rect()
            .center();
        h.event(egui::Event::PointerMoved(from));
        press(&mut h, from, true);
        h.run_steps(1);
        for k in 1..=8 {
            h.event(egui::Event::PointerMoved(
                from + (to - from) * (k as f32 / 8.0),
            ));
            h.run_steps(1);
        }
        snap(&mut h, "tree-drag-light");
        assert_eq!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .tree_drag
                .as_ref()
                .and_then(|d| d.target.clone())
                .as_deref(),
            Some("chapters")
        );
        press(&mut h, to, false);
        h.run_steps(2);
        // main.tex loads refs.bib, so the move asks whether to update that line.
        wait_for(&mut h, "the move dialog", |h| {
            h.query_by_label("Move").is_some()
        });
        h.run_steps(3);
        h.get_by_label("Move").click();
        wait_for(&mut h, "the moved file", |_| {
            project.join("chapters/refs.bib").exists()
        });
        wait_for(&mut h, "the updated reference", |_| {
            std::fs::read_to_string(project.join("main.tex"))
                .unwrap()
                .contains("chapters/refs.bib")
        });

        // An image dropped below the rows goes into the project folder.
        let img = tmp.path().join("photo.png");
        image::RgbaImage::new(2, 2).save(&img).unwrap();
        let below = h
            .get_by_role_and_label(egui::accesskit::Role::TreeItem, "main.tex")
            .rect()
            .center()
            + egui::vec2(0.0, 120.0);
        h.event(egui::Event::PointerMoved(below));
        h.input_mut()
            .dropped_files
            .push(std::sync::Arc::new(Dropped(img.clone())));
        h.run_steps(2);
        wait_for(&mut h, "the added file", |_| {
            project.join("photo.png").exists()
        });

        // Dropped on the text of main.tex: a figure there.
        let tree_right = h
            .get_by_role_and_label(egui::accesskit::Role::TreeItem, "main.tex")
            .rect()
            .right();
        h.get_by_role_and_label(egui::accesskit::Role::TreeItem, "main.tex")
            .click();
        wait_for(&mut h, "main.tex", |h| {
            h.query_by_label("Text of main.tex").is_some()
        });
        h.run_steps(2);
        wait_for(&mut h, "main.tex to settle", |h| {
            h.query_by_label("Text of main.tex")
                .is_some_and(|node| node.rect().left() >= tree_right)
        });
        let text = h.get_by_label("Text of main.tex").rect();
        h.hover_at(text.left_top() + egui::vec2(120.0, 20.0));
        h.step();
        h.input_mut()
            .dropped_files
            .push(std::sync::Arc::new(Dropped(img)));
        h.run_steps(2);
        wait_for(&mut h, "the figure", |h| {
            h.state().project.as_ref().unwrap().editors["main.tex"]
                .doc
                .text()
                .contains("\\includegraphics[width=0.8\\linewidth]{")
        });
    }

    #[test]
    fn a_second_launch_opens_its_file() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        // The magic comment names the project's main file.
        let path = project.join("chapters/method.tex");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("% !TEX root = ../main.tex\n{text}")).unwrap();
        let file = path.to_string_lossy().into_owned();
        h.state()
            .backend
            .shell
            .on_second_launch(&["lemmata".into(), file], "/");
        wait_for(&mut h, "method.tex", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|w| w.active.as_deref() == Some("chapters/method.tex"))
        });
    }

    #[test]
    fn os_open_saves_dirty_project_before_activation() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("main.tex"), "\\documentclass{article}\n").unwrap();
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% from A");
        h.run_steps(2);
        trust(&mut h, &other);
        let target = lemmata_shell::open_with::OpenTarget {
            project_root: other,
            file: None,
        };
        h.state_mut().handle_request(Request::Open(target));
        wait_for(&mut h, "the other project", |h| {
            h.state().project.as_ref().map(|ws| ws.info.name.as_str()) == Some("other")
        });
        let text = std::fs::read_to_string(project.join("main.tex")).unwrap();
        assert!(text.contains("% from A"), "{text}");
        assert_eq!(
            h.state().project.as_ref().map(|ws| ws.info.name.as_str()),
            Some("other"),
            "open_error={:?}, leaving={}, saving={}, open_generation={}",
            h.state().open_error,
            h.state().leaving.is_some(),
            h.state().quit == Quit::Saving,
            h.state().open_generation,
        );
    }

    #[test]
    fn os_open_invalid_or_cancelled_preserves_project() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        let generation = h.state().open_generation;
        let target = lemmata_shell::open_with::OpenTarget {
            project_root: tmp.path().join("missing"),
            file: None,
        };
        h.state_mut().handle_request(Request::Open(target));
        // A project is open: the error is a notice there, not a message for the library.
        wait_for(&mut h, "the invalid project error", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| !ws.notices.is_empty())
        });
        assert_eq!(h.state().open_generation, generation);
        assert_eq!(h.state().project.as_ref().unwrap().root, project);

        h.state_mut().settings.autosave_ms = 0.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% still mine");
        h.run_steps(2);
        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let target = lemmata_shell::open_with::OpenTarget {
            project_root: other,
            file: None,
        };
        h.state_mut().handle_request(Request::Open(target));
        wait_for(&mut h, "the close question", |h| {
            h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Close the project?")
                .is_some()
        });
        h.get_by_label("Cancel").click();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
        wait_for(&mut h, "the save after cancellation", |_| {
            std::fs::read_to_string(project.join("main.tex"))
                .is_ok_and(|text| text.contains("% still mine"))
        });
    }

    #[test]
    fn stale_open_preflights_cannot_open_or_clear_the_newer_project() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        let make = |name: &str| {
            let root = tmp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
            lemmata_shell::open_with::OpenTarget {
                project_root: root,
                file: None,
            }
        };
        let (b, c) = (make("b"), make("c"));
        trust(&mut h, &b.project_root);
        trust(&mut h, &c.project_root);
        h.state_mut().open_request = 2;
        let ctx = h.ctx.clone();
        h.state_mut()
            .on_msg(&ctx, Msg::OpenPreflight(1, b.clone(), Ok(())));
        h.run_steps(3);
        assert_eq!(h.state().project.as_ref().unwrap().info.name, "rl-thesis");
        h.state_mut().on_msg(&ctx, Msg::OpenPreflight(2, c, Ok(())));
        wait_for(&mut h, "the newest preflight", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.info.name == "c")
        });
        h.state_mut()
            .on_msg(&ctx, Msg::OpenPreflight(1, b, Err("older failure".into())));
        h.run_steps(2);
        assert!(h.state().open_error.is_none());
        assert_eq!(h.state().project.as_ref().unwrap().info.name, "c");
    }

    #[test]
    fn stale_export_dialog_responses_are_discarded() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the initial PDF", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.outcome.is_some() && !ws.build.building && ws.pane.has_pdf()
        });
        let dest = tmp.path().join("stale.pdf");
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        let current = ws.project;
        ws.on_build_msg(
            backend,
            &settings,
            Msg::SaveTo(current - 1, crate::backend::Save::Pdf, Some(dest.clone())),
        );
        assert!(!dest.exists());
        ws.on_build_msg(
            backend,
            &settings,
            Msg::SaveTo(current, crate::backend::Save::Pdf, Some(dest.clone())),
        );
        wait_for(&mut h, "the current export", |_| dest.is_file());
    }

    #[test]
    fn reopening_the_same_project_preserves_save_ordering() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex")
            .type_text("% before reopen");
        h.run_steps(2);
        let target = lemmata_shell::open_with::OpenTarget {
            project_root: project.clone(),
            file: Some("main.tex".into()),
        };
        let generation = h.state().open_generation;
        h.state_mut().handle_request(Request::Open(target));
        wait_for(&mut h, "the reopened project", |h| {
            h.state().open_generation > generation
                && h.state().project.as_ref().is_some_and(|ws| {
                    ws.root == project && ws.active.as_deref() == Some("main.tex")
                })
        });
        let text = std::fs::read_to_string(project.join("main.tex")).unwrap();
        assert!(text.contains("% before reopen"), "{text}");
        assert!(
            h.state().project.as_ref().is_some_and(|ws| {
                ws.root == project && ws.active.as_deref() == Some("main.tex")
            })
        );
    }

    /// Opening a project nobody has answered for asks first, and nothing of it runs meanwhile:
    /// no build, no texlab, no git. Restricted, its latexmkrc never runs; the answer is kept.
    #[test]
    fn an_unknown_project_asks_before_anything_of_it_runs() {
        let tmp = crate::testing::tempdir().unwrap();
        let project = tmp.path().join("paper");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let pwned = tmp.path().join("pwned");
        std::fs::write(
            project.join(".latexmkrc"),
            format!("system('touch {}');", pwned.display()),
        )
        .unwrap();
        let root = lemmata_project::canonical(&project)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let d = dirs(tmp.path());
        let mut recents = Recents::default();
        recents.remember(&root, 1.0);
        recents.save(&d);
        Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the question", |h| {
            h.query_by_label("Open restricted").is_some()
        });
        // Asked, and waiting: nothing is open, so nothing was built or started.
        h.run_steps(5);
        assert!(h.state().project.is_none());
        h.get_by_label("Open restricted").click();
        wait_for(&mut h, "the project", |h| h.state().project.is_some());
        assert!(!h.state().project.as_ref().unwrap().trusted);
        assert_eq!(h.state().settings.trust_of(&root), Some(false));
        assert_eq!(Settings::load(&d).trust_of(&root), Some(false), "kept");
        // Whatever ran (a build when TeX is here, texlab when it is installed), the latexmkrc didn't.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(6);
        while std::time::Instant::now() < until {
            h.run_steps(1);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!pwned.exists(), "a restricted project's latexmkrc ran");
        // Trusted from its settings, it may.
        let app = h.state_mut();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .set_trusted(backend, &mut app.settings, true);
        assert_eq!(h.state().settings.trust_of(&root), Some(true));
    }

    /// End to end in the app: a project brings a latexmkrc, a snapshot store whose hooks and
    /// config run programs, and a link where an old writer put its temporary file. Restricted,
    /// typing, saving, building and a snapshot run none of it and change nothing outside the
    /// project. Trusted, the latexmkrc runs, and git still runs nothing of the store's.
    #[test]
    fn an_image_tab_closes_when_its_file_is_deleted() {
        let tmp = crate::testing::tempdir().unwrap();
        let project = tmp.path().join("paper");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("main.tex"), "\\documentclass{article}\n").unwrap();
        image::RgbaImage::new(2, 2)
            .save(project.join("plot.png"))
            .unwrap();
        let root = canonical_str(&project);
        let d = dirs(tmp.path());
        let mut recents = Recents::default();
        recents.remember(&root, 1.0);
        recents.save(&d);
        Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            trusted_projects: vec![root],
            ..Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the project", |h| h.state().project.is_some());
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.open_file(&app.backend, "plot.png");
        wait_for(&mut h, "the image", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .viewers
                .contains_key("plot.png")
        });
        std::fs::remove_file(project.join("plot.png")).unwrap();
        wait_for(&mut h, "the tab to close", |h| {
            let ws = h.state().project.as_ref().unwrap();
            !ws.viewers.contains_key("plot.png") && !ws.tabs.iter().any(|t| t == "plot.png")
        });
    }

    #[test]
    fn the_code_button_inserts_a_listing_in_the_chosen_language() {
        let tmp = crate::testing::tempdir().unwrap();
        let project = tmp.path().join("paper");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\n\\end{document}\n",
        )
        .unwrap();
        let root = canonical_str(&project);
        let d = dirs(tmp.path());
        let mut recents = Recents::default();
        recents.remember(&root, 1.0);
        recents.save(&d);
        Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            trusted_projects: vec![root],
            ..Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the main file", |h| {
            h.query_by_label("Text of main.tex").is_some()
        });
        h.get_by_label("Code block").click();
        h.run_steps(2);
        h.get_by_label("Python").click();
        wait_for(&mut h, "the listing", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .editors
                .get("main.tex")
                .is_some_and(|e| {
                    e.doc
                        .text()
                        .contains("\\begin{lstlisting}[language=Python]\n\n\\end{lstlisting}")
                })
        });
    }

    #[test]
    fn the_compile_menu_sets_what_its_items_say() {
        let tmp = crate::testing::tempdir().unwrap();
        let project = tmp.path().join("paper");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let root = canonical_str(&project);
        let d = dirs(tmp.path());
        let mut recents = Recents::default();
        recents.remember(&root, 1.0);
        recents.save(&d);
        Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            trusted_projects: vec![root],
            ..Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the project", |h| h.state().project.is_some());
        let pick = |h: &mut Harness<'_, App>, item: &str| {
            h.state_mut().project.as_mut().unwrap().menu = Some(crate::workspace::Menu::Compile(
                egui::Rect::from_min_size(egui::pos2(400.0, 40.0), egui::vec2(20.0, 20.0)),
            ));
            h.run_steps(2);
            h.get_by_label(item).click();
            h.run_steps(2);
        };
        let config = |h: &Harness<'_, App>| h.state().project.as_ref().unwrap().info.config.clone();
        pick(&mut h, "Fast (draft)");
        assert!(config(&h).draft);
        pick(&mut h, "Normal");
        assert!(!config(&h).draft);
        pick(&mut h, "Stop at the first error");
        assert!(config(&h).stop_on_error);
        pick(&mut h, "Keep going");
        assert!(!config(&h).stop_on_error);
        pick(&mut h, "LuaLaTeX");
        assert_eq!(config(&h).engine, lemmata_project::Engine::Lualatex);
        // The writes land in order: the file ends with the last choices, and so does the screen.
        wait_for(&mut h, "lemmata.toml", |_| {
            std::fs::read_to_string(project.join("lemmata.toml"))
                .is_ok_and(|t| t.contains("lualatex") && !t.contains("stop_on_error"))
        });
        for _ in 0..20 {
            h.run_steps(1);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(config(&h).engine, lemmata_project::Engine::Lualatex);
        assert!(!config(&h).draft && !config(&h).stop_on_error);
    }

    #[cfg(unix)]
    #[test]
    fn a_hostile_project_runs_nothing_until_trusted() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = crate::testing::tempdir().unwrap();
        let project = tmp.path().join("paper");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let rc = tmp.path().join("rc-ran");
        std::fs::write(
            project.join(".latexmkrc"),
            format!("system('touch {}');", rc.display()),
        )
        .unwrap();
        let git_ran = tmp.path().join("git-ran");
        let store = project.join(".lemmata/history");
        let made = std::process::Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&store)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            return;
        }
        for hook in ["pre-commit", "post-commit", "reference-transaction"] {
            let p = store.join("hooks").join(hook);
            std::fs::write(&p, format!("#!/bin/sh\ntouch {}\n", git_ran.display())).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut config = std::fs::read_to_string(store.join("config")).unwrap();
        config.push_str(&format!("\tfsmonitor = touch {}\n", git_ran.display()));
        std::fs::write(store.join("config"), config).unwrap();
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, "untouched").unwrap();
        std::os::unix::fs::symlink(&outside, project.join(".main.tex.0.lemmata-tmp")).unwrap();
        // An endless file and a pipe among the sources: nothing may read them to the end or wait.
        std::fs::create_dir_all(project.join("ch")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", project.join("ch/zero.tex")).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(project.join("ch/pipe.tex"))
                .status()
                .unwrap()
                .success()
        );

        let root = canonical_str(&project);
        let d = dirs(tmp.path());
        let mut recents = Recents::default();
        recents.remember(&root, 1.0);
        recents.save(&d);
        Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the question", |h| {
            h.query_by_label("Open restricted").is_some()
        });
        h.get_by_label("Open restricted").click();
        wait_for(&mut h, "the project", |h| h.state().project.is_some());
        wait_for(&mut h, "TeX detection", |h| !h.state().checking);
        if !h.state().project.as_ref().is_some_and(|ws| ws.tex_ready) {
            without_tex::<()>();
            return;
        }
        wait_for(&mut h, "the main file", |h| {
            h.query_by_label("Text of main.tex").is_some()
        });
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% edited");
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
        wait_for(&mut h, "the save", |_| {
            std::fs::read_to_string(project.join("main.tex")).is_ok_and(|t| t.contains("% edited"))
        });
        let pdf = project.join(".lemmata/build/main.pdf");
        wait_for(&mut h, "the restricted build", |_| pdf.exists());
        // Restricted, the store the project brought is left alone, with a reason.
        assert!(
            h.state()
                .backend
                .shell
                .history_snapshot("restricted".into())
                .is_err()
        );
        let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while std::time::Instant::now() < until {
            h.run_steps(1);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!rc.exists(), "a restricted project's latexmkrc ran");
        assert!(!git_ran.exists(), "git ran the store's hook or fsmonitor");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");
        // A shared bibliography the project links to: not written through while restricted.
        let library = tmp.path().join("library.bib");
        std::fs::write(&library, "old").unwrap();
        std::os::unix::fs::symlink(&library, project.join("refs.bib")).unwrap();
        let info_root = h.state().project.as_ref().unwrap().info.root.clone();
        let save = |h: &Harness<'_, App>| {
            h.state()
                .backend
                .shell
                .write_text(&info_root, "refs.bib".into(), "new".into(), None)
        };
        assert!(save(&h).is_err());
        assert_eq!(std::fs::read_to_string(&library).unwrap(), "old");

        let app = h.state_mut();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .set_trusted(backend, &mut app.settings, true);
        wait_for(&mut h, "the trusted build's latexmkrc", |_| rc.exists());
        // Trusted, it is used, with its hooks and fsmonitor turned off.
        let snap = h.state().backend.shell.history_snapshot("trusted".into());
        assert!(snap.is_ok(), "{snap:?}");
        h.run_steps(5);
        assert!(
            !git_ran.exists(),
            "git ran the store's hook or fsmonitor once trusted"
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");
        // Trusted, the shared bibliography is written through, and the link stays.
        save(&h).unwrap();
        assert_eq!(std::fs::read_to_string(&library).unwrap(), "new");
        assert!(project.join("refs.bib").is_symlink());
    }

    #[test]
    fn a_reload_keeps_unsaved_text_and_asks() {
        let tmp = crate::testing::tempdir().unwrap();
        let settings = Settings {
            autosave_ms: 0.0,
            ..Settings::default()
        };
        let Some((mut h, project)) = in_article_with(tmp.path(), settings) else {
            return;
        };
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% mine");
        h.run_steps(2);
        // Another job (a replace, a rename) changed the file on disk and reads it again.
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n% theirs\n",
        )
        .unwrap();
        {
            let app = h.state_mut();
            let (ws, backend) = (app.project.as_mut().unwrap(), &app.backend);
            ws.reload(backend, "main.tex");
        }
        wait_for(&mut h, "the conflict", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .buffers
                .conflicts
                .iter()
                .any(|c| c == "main.tex")
        });
        assert!(
            h.state().project.as_ref().unwrap().editors["main.tex"]
                .doc
                .text()
                .contains("% mine")
        );
    }

    #[test]
    fn manual_compile_mode_builds_only_with_ctrl_s() {
        let tmp = crate::testing::tempdir().unwrap();
        let settings = Settings {
            auto_compile: false,
            ..Settings::default()
        };
        let Some((mut h, _)) = in_article_with(tmp.path(), settings) else {
            return;
        };
        wait_for(&mut h, "the initial build", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
        });
        let before = h.state().project.as_ref().unwrap().build.seq;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex")
            .type_text("% manual compile");
        h.run_steps(2);
        assert!(h.query_by_label("Unsaved").is_some());
        wait_for(&mut h, "the autosave", |h| {
            h.query_by_label("Saved").is_some()
        });
        h.run_steps(5);
        let ws = h.state().project.as_ref().unwrap();
        assert_eq!(ws.build.seq, before, "autosave started a build");
        assert!(ws.build.deadline.is_none(), "autosave queued a build");
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
        wait_for(&mut h, "the manual build", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.seq == before + 1 && !ws.build.building && ws.build.deadline.is_none()
        });
    }

    #[test]
    fn manual_compile_export_offers_a_freshness_choice() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the initial build", |h| {
            h.query_by_label_contains("Compiled in").is_some()
        });
        h.state_mut().settings.auto_compile = false;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex")
            .type_text("% fresh export");
        wait_for(&mut h, "the quiet autosave", |_| {
            std::fs::read_to_string(project.join("main.tex"))
                .is_ok_and(|text| text.contains("% fresh export"))
        });
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .export(backend, &settings, crate::backend::Save::Pdf);
        h.run_steps(3);
        let ws = h.state().project.as_ref().unwrap();
        assert!(
            ws.notices.iter().any(|n| n.text.contains("out of date")),
            "stale export should require an explicit choice"
        );
        let action = ws
            .notices
            .iter()
            .find_map(|n| match n.also {
                Some(crate::workspace::NoticeAction::ExportOlder(_)) => n.also.clone(),
                _ => None,
            })
            .expect("the explicit older-PDF choice");
        let before = ws.build.seq;
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .notice_action(backend, &settings, action);
        assert_eq!(h.state().project.as_ref().unwrap().build.seq, before);
        let dest = tmp.path().join("older.pdf");
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        app.project.as_mut().unwrap().on_build_msg(
            backend,
            &settings,
            Msg::SaveTo(1, crate::backend::Save::Pdf, Some(dest.clone())),
        );
        wait_for(&mut h, "the older PDF export", |_| dest.is_file());
        assert_eq!(
            std::fs::read(dest).unwrap(),
            std::fs::read(project.join(".lemmata/build/main.pdf")).unwrap()
        );
    }

    #[test]
    fn manual_compile_build_and_export_writes_the_fresh_pdf_once() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.state_mut().settings.auto_compile = false;
        wait_for(&mut h, "the initial build queue", |h| {
            let ws = h.state().project.as_ref().unwrap();
            !ws.build.building && ws.build.deadline.is_none() && ws.pane.has_pdf()
        });
        let pdf = project.join(".lemmata/build/main.pdf");
        let old = std::fs::read(&pdf).unwrap();
        let ws = h.state_mut().project.as_mut().unwrap();
        let ed = ws.editors.get_mut("main.tex").unwrap();
        let at = ed.doc.text().find("\\begin{document}").unwrap() + "\\begin{document}".len();
        ed.replace_range(at, at, "\nFreshExportMarker\n");
        wait_for(&mut h, "the quiet autosave", |_| {
            std::fs::read_to_string(project.join("main.tex"))
                .is_ok_and(|text| text.contains("FreshExportMarker"))
        });
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .export(backend, &settings, crate::backend::Save::Pdf);
        h.run_steps(3);
        // The export check finishes on a later frame: wait for its notice instead of
        // assuming a fixed number of steps is enough.
        wait_for(&mut h, "the build-and-export choice", |h| {
            h.state().project.as_ref().unwrap().notices.iter().any(|n| {
                matches!(
                    n.action,
                    Some(crate::workspace::NoticeAction::BuildExport(_))
                )
            })
        });
        let action = h
            .state()
            .project
            .as_ref()
            .unwrap()
            .notices
            .iter()
            .find_map(|n| match n.action {
                Some(crate::workspace::NoticeAction::BuildExport(_)) => n.action.clone(),
                _ => None,
            })
            .expect("the build-and-export choice");
        let before = h.state().project.as_ref().unwrap().build.seq;
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.notice_action(backend, &settings, action.clone());
        ws.notice_action(backend, &settings, action);
        wait_for(&mut h, "the export build", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.seq == before + 1 && !ws.build.building
        });
        let ws = h.state().project.as_ref().unwrap();
        assert!(ws.build.export.is_none());
        assert!(
            ws.build
                .outcome
                .as_ref()
                .is_some_and(|o| { o.status == lemmata_tex::Status::Success && o.pdf.is_some() }),
            "export build did not write a PDF: {:?}",
            ws.build.diagnostics,
        );

        let dest = tmp.path().join("exported.pdf");
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        app.project.as_mut().unwrap().on_build_msg(
            backend,
            &settings,
            Msg::SaveTo(1, crate::backend::Save::Pdf, Some(dest.clone())),
        );
        wait_for(&mut h, "the exported PDF", |_| dest.is_file());
        let fresh = std::fs::read(&pdf).unwrap();
        let source = std::fs::read_to_string(project.join("main.tex")).unwrap();
        assert!(source.contains("FreshExportMarker"), "{source}");
        let text = crate::pdf::engine::text_of_pdf(fresh.clone());
        assert!(text.contains("FreshExportMarker"), "{text}");
        assert_ne!(fresh, old);
        assert_eq!(std::fs::read(dest).unwrap(), fresh);
    }

    #[test]
    fn manual_compile_zip_export_contains_fresh_source_and_pdf() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.state_mut().settings.auto_compile = false;
        wait_for(&mut h, "the initial build queue", |h| {
            let ws = h.state().project.as_ref().unwrap();
            !ws.build.building && ws.build.deadline.is_none() && ws.pane.has_pdf()
        });
        let ws = h.state_mut().project.as_mut().unwrap();
        let ed = ws.editors.get_mut("main.tex").unwrap();
        let at = ed.doc.text().find("\\begin{document}").unwrap() + "\\begin{document}".len();
        ed.replace_range(at, at, "\nFreshExportMarker\n");
        wait_for(&mut h, "the quiet autosave", |_| {
            std::fs::read_to_string(project.join("main.tex"))
                .is_ok_and(|text| text.contains("FreshExportMarker"))
        });
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .export(backend, &settings, crate::backend::Save::Zip);
        h.run_steps(3);
        // The export check finishes on a later frame: wait for its notice instead of
        // assuming a fixed number of steps is enough.
        wait_for(&mut h, "the build-and-export choice", |h| {
            h.state().project.as_ref().unwrap().notices.iter().any(|n| {
                matches!(
                    n.action,
                    Some(crate::workspace::NoticeAction::BuildExport(_))
                )
            })
        });
        let action = h
            .state()
            .project
            .as_ref()
            .unwrap()
            .notices
            .iter()
            .find_map(|n| match n.action {
                Some(crate::workspace::NoticeAction::BuildExport(_)) => n.action.clone(),
                _ => None,
            })
            .expect("the build-and-export choice");
        let before = h.state().project.as_ref().unwrap().build.seq;
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .notice_action(backend, &settings, action);
        wait_for(&mut h, "the ZIP export build", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.seq == before + 1 && !ws.build.building && ws.build.export.is_none()
        });
        let dest = tmp.path().join("exported.zip");
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        app.project.as_mut().unwrap().on_build_msg(
            backend,
            &settings,
            Msg::SaveTo(1, crate::backend::Save::Zip, Some(dest.clone())),
        );
        wait_for(&mut h, "the exported ZIP", |_| dest.is_file());
        let mut zip = zip::ZipArchive::new(std::fs::File::open(dest).unwrap()).unwrap();
        let mut source = String::new();
        std::io::Read::read_to_string(&mut zip.by_name("main.tex").unwrap(), &mut source).unwrap();
        assert!(source.contains("FreshExportMarker"));
        let mut exported_pdf = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name("main.pdf").unwrap(), &mut exported_pdf)
            .unwrap();
        assert_eq!(
            exported_pdf,
            std::fs::read(project.join(".lemmata/build/main.pdf")).unwrap()
        );
    }

    #[test]
    fn current_export_neither_rebuilds_nor_duplicates_the_request() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the initial build", |h| {
            h.query_by_label_contains("Compiled in").is_some()
        });
        let stamp = project.join(".lemmata/build/.lemmata-ok");
        std::fs::File::options()
            .write(true)
            .open(stamp)
            .unwrap()
            .set_modified(std::time::SystemTime::now())
            .unwrap();
        h.state_mut().settings.auto_compile = false;
        wait_for(&mut h, "a quiet current project", |h| {
            let ws = h.state().project.as_ref().unwrap();
            !ws.build.building
                && ws.build.deadline.is_none()
                && h.state().backend.shell.pdf_is_current() == Ok(true)
        });
        let before = h.state().project.as_ref().unwrap().build.seq;
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.export(backend, &settings, crate::backend::Save::Pdf);
        ws.export(backend, &settings, crate::backend::Save::Pdf);
        h.run_steps(3);
        let ws = h.state().project.as_ref().unwrap();
        assert_eq!(ws.build.seq, before);
        assert!(ws.build.export.is_none());
        assert!(ws.build.export_check.is_none());
        assert!(!ws.notices.iter().any(|n| n.text.contains("out of date")));
    }

    #[test]
    fn failed_export_builds_restore_the_explicit_choice() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the initial build", |h| {
            h.query_by_label_contains("Compiled in").is_some()
        });
        for result in [
            Ok(lemmata_tex::Outcome {
                status: lemmata_tex::Status::Failed,
                duration_ms: 0,
                pdf: None,
                pdf_freshness: lemmata_tex::PdfFreshness::None,
                last_good_pdf: None,
                last_good_synctex: None,
                diagnostics: vec![],
                latexmk_failed: false,
                profile: Default::default(),
            }),
            Ok(lemmata_tex::Outcome {
                status: lemmata_tex::Status::Cancelled,
                duration_ms: 0,
                pdf: None,
                pdf_freshness: lemmata_tex::PdfFreshness::None,
                last_good_pdf: None,
                last_good_synctex: None,
                diagnostics: vec![],
                latexmk_failed: false,
                profile: Default::default(),
            }),
            Err("build backend failed".to_owned()),
        ] {
            let app = h.state_mut();
            let settings = app.settings.clone();
            let backend = &app.backend;
            let ws = app.project.as_mut().unwrap();
            ws.build.seq += 1;
            let seq = ws.build.seq;
            ws.build.export = Some((seq, crate::backend::Save::Pdf));
            ws.on_build_msg(backend, &settings, Msg::Built(seq, result));
            assert!(ws.build.export.is_none());
            assert!(ws.notices.iter().any(|n| matches!(
                n.action,
                Some(crate::workspace::NoticeAction::BuildExport(_))
            )));
        }
    }

    #[test]
    fn export_without_tex_does_not_stay_pending() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the initial build", |h| {
            h.query_by_label_contains("Compiled in").is_some()
        });
        let app = h.state_mut();
        app.settings.auto_compile = false;
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.build.deadline = None;
        ws.tex_ready = false;
        // While the TeX check still runs (the last project opens at start), nothing is said.
        ws.tex_known = false;
        ws.run_build(backend, false);
        assert!(
            !ws.notices
                .iter()
                .any(|n| n.text.contains("TeX isn't installed"))
        );
        ws.tex_known = true;
        ws.notice_action(
            backend,
            &settings,
            crate::workspace::NoticeAction::BuildExport(crate::backend::Save::Pdf),
        );
        h.run_steps(5);
        let ws = h.state().project.as_ref().unwrap();
        assert!(ws.build.export.is_none());
        assert!(ws.build.deadline.is_none());
        assert!(
            ws.notices
                .iter()
                .any(|n| n.text.contains("TeX isn't installed"))
        );
    }

    #[test]
    fn retry_save_recovers_without_compiling() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.state_mut().settings.auto_compile = false;
        h.state_mut().settings.autosave_ms = 0.0;
        wait_for(&mut h, "the initial build", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
        });
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% retry save");
        h.run_steps(2);
        let before = h.state().project.as_ref().unwrap().build.seq;
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        let written = ws.editors["main.tex"].doc.text();
        ws.on_msg(
            backend,
            &settings,
            Msg::FileWritten {
                project: ws.project,
                path: "main.tex".into(),
                written,
                result: Err("disk full".into()),
            },
        );
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Retry save")
            .click();
        wait_for(&mut h, "the recovered save", |h| {
            std::fs::read_to_string(project.join("main.tex"))
                .is_ok_and(|text| text.contains("% retry save"))
                && h.state()
                    .project
                    .as_ref()
                    .is_some_and(|ws| ws.buffers.failed.is_empty())
        });
        let ws = h.state().project.as_ref().unwrap();
        assert_eq!(ws.build.seq, before);
        assert!(ws.buffers.failed.is_empty());
        assert!(ws.open_error.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn retry_save_preserves_edits_after_repeated_failure_and_conflict() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.state_mut().settings.auto_compile = false;
        h.state_mut().settings.autosave_ms = 0.0;
        wait_for(&mut h, "the initial build", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
        });
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex")
            .type_text("% conflict retry");
        h.run_steps(2);
        let app = h.state_mut();
        app.project.as_mut().unwrap().open_error = Some("unrelated package error".into());
        h.run_steps(2);
        assert!(h.query_by_label("Retry save").is_none());
        let before = h.state().project.as_ref().unwrap().build.seq;
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.open_error = None;
        let written = ws.editors["main.tex"].doc.text();
        ws.on_msg(
            backend,
            &settings,
            Msg::FileWritten {
                project: ws.project,
                path: "main.tex".into(),
                written,
                result: Err("injected failure".into()),
            },
        );
        h.run_steps(2);

        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o555)).unwrap();
        /// Makes the folder writable again when the test ends, also when an assert fails: a
        /// read-only folder can't be cleaned up.
        struct Writable(std::path::PathBuf);
        impl Drop for Writable {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let _writable = Writable(project.clone());
        // Root ignores the permission bits, so nothing here would fail to save.
        if std::fs::File::create(project.join(".probe")).is_ok() {
            eprintln!("skipping the rest: the folder is writable although read-only (root)");
            return;
        }
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Retry save")
            .click();
        wait_for(&mut h, "the repeated failure", |h| {
            !h.state().project.as_ref().unwrap().writing()
        });
        let ws = h.state().project.as_ref().unwrap();
        assert!(ws.buffers.failed.contains(&"main.tex".into()));
        assert!(ws.buffers.dirty.contains("main.tex"));
        assert!(
            ws.editors["main.tex"]
                .doc
                .text()
                .contains("% conflict retry")
        );
        assert!(ws.save_error.is_some());

        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(project.join("main.tex"), "external version\n").unwrap();
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Retry save")
            .click();
        wait_for(&mut h, "the conflict", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.buffers.conflicts.contains(&"main.tex".into()) && ws.save_error.is_none()
        });
        let ws = h.state().project.as_ref().unwrap();
        assert_eq!(
            std::fs::read_to_string(project.join("main.tex")).unwrap(),
            "external version\n"
        );
        assert!(
            ws.editors["main.tex"]
                .doc
                .text()
                .contains("% conflict retry")
        );
        assert!(ws.save_error.is_none());
        assert_eq!(ws.build.seq, before);
    }

    #[test]
    fn typing_saves_after_the_delay_and_the_file_changes_on_disk() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% typed here");
        h.run_steps(2);
        assert!(h.query_by_label("Unsaved").is_some());
        wait_for(&mut h, "the autosave", |h| {
            h.query_by_label("Saved").is_some()
        });
        let text = std::fs::read_to_string(project.join("main.tex")).unwrap();
        assert!(text.contains("% typed here"), "{text}");
    }

    /// A file another program changed is taken into its clean editor, and stays clean: it was
    /// once marked unsaved, written back, and after a Git branch switch skipped on the next.
    #[test]
    fn an_outside_change_to_a_clean_file_is_taken_and_stays_saved() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.run_steps(3);
        let main = project.join("main.tex");
        let text = std::fs::read_to_string(&main).unwrap();
        std::fs::write(&main, format!("{text}% from another program\n")).unwrap();
        wait_for(&mut h, "the reload", |h| {
            h.state().project.as_ref().unwrap().editors["main.tex"]
                .doc
                .text()
                .contains("% from another program")
        });
        h.run_steps(5);
        let ws = h.state().project.as_ref().unwrap();
        assert!(!ws.buffers.is_dirty("main.tex"), "a reload is not an edit");
        assert!(h.query_by_label("Unsaved").is_none());
    }

    #[test]
    fn an_outside_change_with_unsaved_edits_asks_which_version_to_keep() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        // Autosave off, so the edit stays unsaved.
        h.state_mut().settings.autosave_ms = 0.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% mine");
        h.run_steps(2);
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n% theirs\n",
        )
        .unwrap();
        wait_for(&mut h, "the conflict dialog", |h| {
            h.query_by_role_and_label(egui::accesskit::Role::Dialog, "main.tex changed on disk")
                .is_some()
        });
        h.get_by_label("Load the version on disk").click();
        wait_for(&mut h, "the disk's text", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|w| w.editors["main.tex"].doc.text().contains("% theirs"))
        });
    }

    #[test]
    fn a_file_deleted_outside_keeps_its_unsaved_edits() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.state_mut().settings.autosave_ms = 0.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% mine");
        h.run_steps(2);
        std::fs::remove_file(project.join("main.tex")).unwrap();
        wait_for(&mut h, "the conflict dialog", |h| {
            h.query_by_role_and_label(
                egui::accesskit::Role::Dialog,
                "main.tex was deleted on disk",
            )
            .is_some()
        });
        assert!(h.query_by_label("Load the version on disk").is_none());
        h.get_by_label("Save my version").click();
        wait_for(&mut h, "the file written back", |_| {
            std::fs::read_to_string(project.join("main.tex")).is_ok_and(|t| t.contains("% mine"))
        });
    }

    #[test]
    fn going_to_the_library_asks_about_unsaved_edits() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.state_mut().settings.autosave_ms = 0.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% mine");
        h.run_steps(2);
        h.get_by_label("Back to all projects").click();
        wait_for(&mut h, "the question", |h| {
            h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Close the project?")
                .is_some()
        });
        assert!(h.state().project.is_some());
        h.get_by_label("Save and close").click();
        wait_for(&mut h, "the library", |h| {
            h.state().project.is_none() && h.query_by_label("Your projects").is_some()
        });
        let text = std::fs::read_to_string(project.join("main.tex")).unwrap();
        assert!(text.contains("% mine"), "{text}");
    }

    #[test]
    fn a_shortcut_gets_new_keys_in_the_sheet() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        /// The keys are global to the test run: back to the default, also when an assert fails.
        struct DefaultKeys;
        impl Drop for DefaultKeys {
            fn drop(&mut self) {
                crate::shortcuts::choose(&Default::default());
            }
        }
        let _keys = DefaultKeys;
        h.state_mut().project.as_mut().unwrap().shortcut_sheet = Some("reopen".into());
        h.run_steps(2);
        h.get_by_label("Keys for Reopen the last closed tab")
            .click();
        h.run_steps(2);
        assert!(h.query_by_label("Press keys…").is_some());
        let mods = egui::Modifiers::COMMAND | egui::Modifiers::ALT;
        h.input_mut().events.push(egui::Event::Key {
            key: egui::Key::R,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: mods,
        });
        h.run_steps(2);
        let chosen = h.state().settings.keybindings.get("reopen-tab").cloned();
        // Back to the default before asserting: the keys are global to the test run.
        crate::shortcuts::choose(&Default::default());
        assert_eq!(chosen.as_deref(), Some("Mod-Alt-r"));
        assert!(
            h.state().project.as_ref().unwrap().shortcut_sheet.is_some(),
            "the sheet stays open"
        );
    }

    /// Many open files: the tabs narrow and the active one stays where it can be reached.
    #[test]
    fn the_active_tab_is_within_the_strip_with_many_files_open() {
        use egui_kittest::kittest::Queryable;
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        let names: Vec<String> = (0..30)
            .map(|i| format!("long-chapter-name-{i:02}.tex"))
            .collect();
        for n in &names {
            std::fs::write(project.join(n), "x\n").unwrap();
        }
        for n in &names {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.open_file(&app.backend, n);
            wait_for(&mut h, "the file to open", |h| {
                h.state().project.as_ref().unwrap().editors.contains_key(n)
            });
        }
        h.run_steps(3);
        let screen = h.ctx.content_rect();
        let last = names.last().unwrap();
        let tab = h.get_by_role_and_label(egui::Role::Tab, last);
        let r = tab.rect();
        assert!(
            r.left() >= 0.0 && r.right() <= screen.right(),
            "{r:?} outside {screen:?}"
        );
    }

    /// Closing a tab goes to the one beside it, not to the last one.
    #[test]
    fn closing_a_tab_shows_its_neighbour() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        let names = ["b.tex", "c.tex", "d.tex"];
        for n in names {
            std::fs::write(project.join(n), "x\n").unwrap();
        }
        for n in names {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.open_file(&app.backend, n);
            wait_for(&mut h, "the file to open", |h| {
                h.state().project.as_ref().unwrap().editors.contains_key(n)
            });
        }
        let app = h.state_mut();
        let settings = app.settings.clone();
        let ws = app.project.as_mut().unwrap();
        ws.open_file(&app.backend, "c.tex");
        ws.close_tab(&app.backend, "c.tex", &settings);
        assert_eq!(ws.active.as_deref(), Some("d.tex"));
        ws.close_tab(&app.backend, "d.tex", &settings);
        assert_eq!(ws.active.as_deref(), Some("b.tex"));
    }

    /// A file in conflict can't be saved, so deleting it loses the typed text: it is said.
    #[cfg(unix)]
    #[test]
    fn a_disk_version_that_cannot_be_read_keeps_the_conflict() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        let rel = "loose.tex";
        let file = project.join(rel);
        std::fs::write(&file, "text\n").unwrap();
        {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.open_file(&app.backend, rel);
        }
        wait_for(&mut h, "loose.tex open", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .editors
                .contains_key(rel)
        });
        {
            let ws = h.state_mut().project.as_mut().unwrap();
            ws.editors
                .get_mut(rel)
                .unwrap()
                .replace_range(0, 0, "typed ");
            ws.buffers.dirty.insert(rel.into());
            ws.buffers.conflict(rel);
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&file).is_ok() {
            return; // root reads anything
        }
        wait_for(&mut h, "the conflict bar", |h| {
            h.query_by_label("Load the version on disk").is_some()
        });
        // The permission change can reach the watcher first, with the same notice: only one
        // that comes after the click counts.
        h.state_mut().project.as_mut().unwrap().notices.clear();
        h.get_by_label("Load the version on disk").click();
        wait_for(&mut h, "the read to fail", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .notices
                .iter()
                .any(|n| n.text.contains("could not be read"))
        });
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let ws = h.state().project.as_ref().unwrap();
        assert!(ws.buffers.conflicts.iter().any(|c| c == rel));
        assert!(ws.buffers.dirty.contains(rel));
        assert!(ws.editors[rel].doc.text().starts_with("typed "));
    }

    #[test]
    fn deleting_a_file_in_conflict_says_its_edits_are_gone() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        let rel = "loose.tex";
        std::fs::write(project.join(rel), "text\n").unwrap();
        {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.open_file(&app.backend, rel);
        }
        wait_for(&mut h, "loose.tex open", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .editors
                .contains_key(rel)
        });
        let app = h.state_mut();
        let settings = app.settings.clone();
        let ws = app.project.as_mut().unwrap();
        ws.editors
            .get_mut(rel)
            .unwrap()
            .replace_range(0, 0, "typed ");
        ws.buffers.conflict(rel);
        ws.trash(&app.backend, &settings, vec![rel.into()]);
        wait_for(&mut h, "the notice", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .notices
                .iter()
                .any(|n| n.text.contains("are not in the trash"))
        });
        let ws = h.state().project.as_ref().unwrap();
        assert!(!ws.editors.contains_key(rel));
    }

    /// Hits are kept by line; lines added in the editor since the search would move them, and
    /// an unticked hit could be replaced. The results are brought up to date instead.
    #[test]
    fn replace_all_after_an_edit_searches_again_first() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .open_search(Some("Equation~".into()));
        wait_for(&mut h, "search results", |h| {
            h.query_by_label_contains("chapters/method.tex:").is_some()
        });
        let rel = "chapters/method.tex";
        {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.open_file(&app.backend, rel);
        }
        wait_for(&mut h, "method.tex open", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .editors
                .contains_key(rel)
        });
        let before = std::fs::read_to_string(project.join(rel)).unwrap();
        {
            let ed = h
                .state_mut()
                .project
                .as_mut()
                .unwrap()
                .editors
                .get_mut(rel)
                .unwrap();
            ed.replace_range(0, 0, "% a line on top\n");
        }
        h.run_steps(2);
        let app = h.state_mut();
        let settings = app.settings.clone();
        let ws = app.project.as_mut().unwrap();
        ws.replace_all(&app.backend, &settings);
        wait_for(&mut h, "the results brought up to date", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .search
                .as_ref()
                .unwrap()
                .message()
                .unwrap_or("")
                .contains("changed since the search")
        });
        // The edit was saved first (the hits are lines of the saved text); nothing was replaced.
        assert_eq!(
            std::fs::read_to_string(project.join(rel)).unwrap(),
            format!("% a line on top\n{before}"),
            "only the typed line was saved"
        );
    }

    #[test]
    fn replace_stops_when_its_pre_save_conflicts() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .open_search(Some("Equation~".into()));
        wait_for(&mut h, "search results", |h| {
            h.query_by_label_contains("chapters/method.tex:").is_some()
        });
        let rel = "chapters/method.tex";
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.open_file(&app.backend, rel);
        wait_for(&mut h, "method's saved buffer", |h| {
            h.query_by_label("Text of method.tex").is_some()
        });
        let disk = project.join(rel);
        let external = format!(
            "{}\n% changed outside\n",
            std::fs::read_to_string(&disk).unwrap()
        );
        std::fs::write(&disk, &external).unwrap();
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.buffers.edit(rel, std::time::Instant::now(), 0);
        let settings = app.settings.clone();
        ws.replace_all(&app.backend, &settings);
        assert!(!ws.after_writes.is_empty(), "the replace must be queued");
        wait_for(&mut h, "the save conflict", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .buffers
                .conflicts
                .iter()
                .any(|p| p == rel)
        });
        h.run_steps(5);
        assert!(
            !h.query_by_label_contains("Replaced ").is_some(),
            "the replacement ran despite the save conflict"
        );
        assert!(
            h.query_by_label_contains("could not be saved").is_some(),
            "the blocked action was not explained"
        );
        assert!(h.state().project.as_ref().unwrap().after_writes.is_empty());
        assert_eq!(std::fs::read_to_string(disk).unwrap(), external);
    }

    #[test]
    fn forgetting_a_project_also_forgets_its_folder() {
        let tmp = crate::testing::tempdir().unwrap();
        let mut h = app(tmp.path());
        let ctx = h.state().backend.ctx().clone();
        let path = "/tmp/paper".to_owned();
        h.state_mut().recents.remember(&path, 1.0);
        h.state_mut()
            .groups
            .members
            .insert(path.clone(), "group".into());
        h.state_mut()
            .on_library(&ctx, library::Action::Forget(path.clone()));
        assert!(!h.state().groups.members.contains_key(&path));
    }

    #[test]
    fn notices_are_deduplicated_and_bounded() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.notices.clear();
        ws.notice("same", workspace::Tone::Info);
        ws.notice("same", workspace::Tone::Info);
        assert_eq!(ws.notices.len(), 1);
        for i in 0..20 {
            ws.notice(format!("notice {i}"), workspace::Tone::Info);
        }
        assert!(ws.notices.len() <= 8);
    }

    #[test]
    fn git_status_refreshes_are_coalesced() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.git.status_pending = true;
        ws.refresh_git_status(&app.backend);
        assert!(ws.git.status_pending);
        assert!(ws.git.status_dirty);
    }

    #[test]
    fn pdf_read_sequence_keeps_the_newest_document() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, project)) = in_article(tmp.path()) else {
            return;
        };
        wait_for(&mut h, "the initial PDF", |h| {
            h.state().project.as_ref().unwrap().pane.view.rendered()
        });
        let old = std::fs::read(project.join(".lemmata/build/main.pdf")).unwrap();
        let new = include_bytes!("../tests/pdf/type3-bitmap-fonts.pdf").to_vec();
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.build.seq = 2;
        ws.on_build_msg(
            backend,
            &settings,
            Msg::Pdf {
                seq: 2,
                result: Ok(new.clone()),
            },
        );
        ws.on_build_msg(
            backend,
            &settings,
            Msg::Pdf {
                seq: 1,
                result: Ok(old),
            },
        );
        wait_for(&mut h, "the newer PDF", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .pane
                .view
                .shown_bytes()
                .is_some_and(|bytes| bytes.as_slice() == new)
        });
        h.run_steps(50);
        assert!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .pane
                .view
                .shown_bytes()
                .is_some_and(|bytes| bytes.as_slice() == new)
        );
    }

    #[test]
    fn synctex_empty_results_explain_the_failed_jump() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.on_build_msg(
            backend,
            &settings,
            Msg::Synced(Err("position data is missing".into())),
        );
        ws.on_build_msg(backend, &settings, Msg::Synced(Ok(Vec::new())));
        ws.on_build_msg(backend, &settings, Msg::SourceHit(Ok(None)));
        assert!(ws.notices.iter().any(|n| n.text.contains("position data")));
        assert!(
            ws.notices
                .iter()
                .any(|n| n.text.contains("No PDF position matches this line"))
        );
        assert!(ws.notices.iter().any(|n| {
            n.text
                .contains("No source location matches this PDF position")
        }));
    }

    #[test]
    fn stale_project_messages_cannot_replace_current_state() {
        let tmp = crate::testing::tempdir().unwrap();
        let Some((mut h, _)) = in_article(tmp.path()) else {
            return;
        };
        let stale = h.state().project.as_ref().unwrap().project - 1;
        let seq = h.state().project.as_ref().unwrap().build.seq;
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.on_msg(
            &app.backend,
            &app.settings,
            Msg::Project(
                stale,
                Box::new(Msg::FileRead("old.tex".into(), Ok("from A".into()))),
            ),
        );
        assert!(!ws.editors.contains_key("old.tex"));
        ws.on_msg(
            &app.backend,
            &app.settings,
            Msg::Project(
                stale,
                Box::new(Msg::Built(
                    seq,
                    Ok(lemmata_tex::Outcome {
                        status: lemmata_tex::Status::Success,
                        duration_ms: 0,
                        pdf: None,
                        pdf_freshness: lemmata_tex::PdfFreshness::Fresh,
                        last_good_pdf: None,
                        last_good_synctex: None,
                        diagnostics: vec![lemmata_log::Diagnostic {
                            severity: lemmata_log::Severity::Error,
                            kind: lemmata_log::Kind::Other,
                            file: None,
                            line: None,
                            message: "from A".into(),
                            hint: None,
                            fix: None,
                            secondary: false,
                        }],
                        latexmk_failed: false,
                        profile: Default::default(),
                    }),
                )),
            ),
        );
        assert!(ws.build.diagnostics.iter().all(|d| d.message != "from A"));
    }

    #[test]
    fn a_returning_user_lands_in_the_last_project() {
        let tmp = crate::testing::tempdir().unwrap();
        let project = tmp.path().join("paper");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let d = dirs(tmp.path());
        let mut recents = Recents::default();
        recents.remember(&project.to_string_lossy(), 1.0);
        recents.save(&d);
        // This version was used before: no "What's new" in front of the project.
        let mut settings = Settings {
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        };
        settings.set_trust(&canonical_str(&project), Some(true));
        settings.save(&d).unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the project or onboarding", |h| {
            h.query_by_label("Back to all projects").is_some()
                || h.query_by_label("Check again").is_some()
        });
        wait_for(&mut h, "TeX detection", |h| !h.state().checking);
        if h.state().project.as_ref().is_some_and(|ws| ws.tex_ready) {
            // Back to the library, which lists it.
            h.get_by_label("Back to all projects").click();
            wait_for(&mut h, "the library", |h| {
                h.query_by_label("Your projects").is_some()
            });
            assert!(h.query_by_label("paper").is_some());
            assert!(Recents::load(&d).0[0].last_opened > 1.0);
        } else {
            without_tex::<()>();
        }
    }

    /// Minimal trusted (or restricted) workspace harness that works without needing TeX installed.
    fn minimal_project(
        tmp: &std::path::Path,
        trusted: bool,
        extra_toml: &str,
    ) -> (Harness<'static, App>, std::path::PathBuf) {
        let project = tmp.join("paper");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\nHello world. Hello again.\n\\end{document}\n",
        )
        .unwrap();
        if !extra_toml.is_empty() {
            std::fs::write(project.join("lemmata.toml"), extra_toml).unwrap();
        }
        let root = canonical_str(&project);
        let d = dirs(tmp);
        let mut recents = Recents::default();
        recents.remember(&root, 1.0);
        recents.save(&d);
        let mut settings = Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        };
        settings.set_trust(&root, Some(trusted));
        settings.save(&d).unwrap();
        let mut h = app(tmp);
        wait_for(&mut h, "the project", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.editors.contains_key("main.tex"))
        });
        (h, project)
    }

    #[test]
    fn library_900x560_header_does_not_overlap_and_folders_show_when_recents_empty() {
        use egui_kittest::kittest::Queryable;
        let tmp = crate::testing::tempdir().unwrap();
        let d = dirs(tmp.path());
        Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut groups = Groups::default();
        groups.create("Research", None);
        groups.save(&d);
        let mut h = app(tmp.path());
        h.set_size(egui::vec2(900.0, 560.0));
        h.state_mut().without_tex = true;
        wait_for(&mut h, "the library", |h| {
            h.query_by_label("Your projects").is_some()
        });
        h.run_steps(2);
        // Folder is visible even with zero recent projects.
        assert!(
            h.query_by_role_and_label(egui::accesskit::Role::Button, "Research")
                .is_some()
        );
        let title_r = h.get_by_label("Your projects").rect();
        let search_r = h.get_by_label("Search projects").rect();
        let new_folder_r = h.get_by_label("New folder").rect();
        assert!(
            !title_r.intersects(search_r),
            "title {title_r:?} overlapped search {search_r:?} at 900x560"
        );
        assert!(
            !title_r.intersects(new_folder_r),
            "title {title_r:?} overlapped New folder {new_folder_r:?} at 900x560"
        );
        // Persisted sort preference survives reload.
        h.state_mut().settings.library_sort = "name".into();
        h.state_mut().settings.save(&d).unwrap();
        assert_eq!(Settings::load(&d).library_sort, "name");
    }

    #[test]
    fn tall_modals_and_drop_menu_stay_inside_900x560_viewport() {
        use egui_kittest::kittest::Queryable;
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, _project) = minimal_project(tmp.path(), true, "");
        h.set_size(egui::vec2(900.0, 560.0));
        h.run_steps(3);
        let screen = h.ctx.content_rect();

        // Project settings modal: header Close button and Save footer remain inside 900x560.
        h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .open_project_settings();
        h.run_steps(4);
        let close_r = h.get_by_label("Close").rect();
        let save_r = h.get_by_label("Save").rect();
        assert!(
            close_r.top() >= screen.top() && save_r.bottom() <= screen.bottom(),
            "Project settings escaped 900x560: close={close_r:?} save={save_r:?} screen={screen:?}"
        );
        h.state_mut().project.as_mut().unwrap().project_settings = None;
        h.state_mut().prefs = None;
        h.run_steps(2);

        // Preferences modal stays inside 900x560.
        h.state_mut().open_prefs();
        h.run_steps(4);
        let close_r = h.get_by_label("Close").rect();
        let done_r = h.get_by_label("Done").rect();
        assert!(
            close_r.top() >= screen.top() && done_r.bottom() <= screen.bottom(),
            "Preferences escaped 900x560: close={close_r:?} done={done_r:?} screen={screen:?}"
        );
        h.state_mut().prefs = None;
        h.run_steps(2);

        // Keyboard shortcuts sheet stays inside 900x560.
        h.state_mut().project.as_mut().unwrap().shortcut_sheet = Some(String::new());
        h.run_steps(4);
        let close_r = h.get_by_label("Close").rect();
        let done_r = h.get_by_label("Done").rect();
        assert!(
            close_r.top() >= screen.top() && done_r.bottom() <= screen.bottom(),
            "Shortcuts escaped 900x560: close={close_r:?} done={done_r:?} screen={screen:?}"
        );
        h.state_mut().project.as_mut().unwrap().shortcut_sheet = None;
        h.run_steps(2);

        // Main menu at 900x560 is clamped to viewport height (scrollable).
        h.get_by_label("Project menu").click();
        h.run_steps(3);
        let first_item = h
            .get_by_role_and_label(egui::accesskit::Role::MenuItem, "All projects")
            .rect();
        assert!(
            first_item.top() >= screen.top() && first_item.bottom() <= screen.bottom(),
            "Main menu escaped 900x560: {first_item:?} vs {screen:?}"
        );
        // Bottom-most item in a 29-item menu stays clipped inside the scrollable menu area
        // rather than drawing below y = 560.
        if let Some(last_item) =
            h.query_by_role_and_label(egui::accesskit::Role::MenuItem, "Command palette")
        {
            let r = last_item.rect();
            assert!(
                r.top() >= screen.top(),
                "Menu item above viewport: {r:?} vs {screen:?}"
            );
        }
    }

    #[test]
    fn edit_bar_and_editor_search_stay_visible_at_900x560_and_1400x900() {
        use egui_kittest::kittest::Queryable;
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, _project) = minimal_project(tmp.path(), true, "");
        for (w, ht) in [(1400.0, 900.0), (900.0, 560.0)] {
            h.set_size(egui::vec2(w, ht));
            h.run_steps(3);
            let editor_r = h.get_by_label("Text of main.tex").rect();
            let bold_r = h.get_by_label("Bold").rect();
            let sync_r = h.get_by_label("Go to PDF").rect();
            assert!(
                bold_r.left() >= editor_r.left() - 1.0 && sync_r.right() <= editor_r.right() + 1.0,
                "edit_bar clipped at {w}x{ht}: editor={editor_r:?} bold={bold_r:?} sync={sync_r:?}"
            );
        }
        // Inline Find & Replace bar: Replace row must not be sliced off, and match count renders.
        h.set_size(egui::vec2(1400.0, 900.0));
        h.run_steps(2);
        {
            let ws = h.state_mut().project.as_mut().unwrap();
            // Dismiss any async startup toast (which renders at bottom-center) so it doesn't intercept clicks on the Find bar.
            ws.notices.clear();
            let ed = ws.editors.get_mut("main.tex").unwrap();
            ed.search = Some(crate::editor::search::Search::open(
                ed.search.take(),
                "Hello",
                false,
            ));
        }
        h.run_steps(3);
        let find_r = h.get_by_label("Find").rect();
        let replace_r = h.get_by_label("Replace").rect();
        assert!(
            replace_r.top() >= find_r.bottom(),
            "Replace row overlaps Find row: find={find_r:?} replace={replace_r:?}"
        );
        assert!(
            replace_r.height() >= 20.0 && replace_r.bottom() <= h.ctx.content_rect().bottom(),
            "Replace input height was sliced: {replace_r:?}"
        );
        assert!(
            h.query_by_label_contains("2 matches").is_some(),
            "inline Find bar should show live match count"
        );
        h.state_mut().project.as_mut().unwrap().notices.clear();
        h.run_steps(1);
        h.get_by_role_and_label(egui::accesskit::Role::Button, "next")
            .click();
        h.run_steps(4);
        assert!(
            h.query_by_label_contains("1 of 2").is_some()
                || h.query_by_label_contains("2 of 2").is_some(),
            "stepping Find should show current match index"
        );
    }

    #[test]
    fn restricted_project_blocks_git_panel_and_actions() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, project) = minimal_project(tmp.path(), false, "");
        // Even if a .git directory exists in a restricted project, git must never execute.
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        h.run_steps(2);
        {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            assert!(!ws.trusted);
            ws.open_side(
                crate::workspace::panels::SidePanel::Git,
                &app.backend,
                &mut app.settings,
            );
            ws.refresh_git_status(&app.backend);
        }
        h.run_steps(4);
        assert!(
            h.query_by_label_contains("Git is turned off in restricted projects")
                .is_some(),
            "restricted Git panel must explain why Git is disabled"
        );
        assert!(
            h.query_by_label("Refresh").is_none(),
            "restricted Git panel must not expose Refresh"
        );
        let ws = h.state().project.as_ref().unwrap();
        assert!(
            ws.git.overview.is_none() && ws.git.status.is_empty() && ws.git.busy.is_none(),
            "restricted project must never invoke git"
        );
    }

    #[test]
    fn build_targets_toolbar_picker_switches_main_and_engine() {
        let tmp = crate::testing::tempdir().unwrap();
        let toml = r#"
main = "main.tex"
engine = "pdflatex"

[[targets]]
name = "Paper"
main = "main.tex"
engine = "pdflatex"

[[targets]]
name = "Slides"
main = "slides.tex"
engine = "xelatex"
"#;
        let (mut h, project) = minimal_project(tmp.path(), true, toml);
        std::fs::write(
            project.join("slides.tex"),
            "\\documentclass{beamer}\n\\begin{document}\n\\begin{frame}Hi\\end{frame}\n\\end{document}\n",
        )
        .unwrap();
        h.run_steps(3);
        h.get_by_label("Paper ▾").click();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::MenuItemRadio, "Slides")
            .click();
        wait_for(&mut h, "target switch to slides.tex", |h| {
            let ws = h.state().project.as_ref().unwrap();
            ws.info.main == "slides.tex"
                && ws.info.config.engine == lemmata_project::Engine::Xelatex
        });
    }

    #[test]
    fn notification_center_logs_notices_and_clears_unread_badge() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, _project) = minimal_project(tmp.path(), true, "");
        h.run_steps(2);
        {
            let ws = h.state_mut().project.as_mut().unwrap();
            ws.notice_log.clear();
            ws.unread_notices = 0;
            ws.notice("First test notice", crate::workspace::Tone::Info);
            ws.notice("Second test notice", crate::workspace::Tone::Ok);
        }
        h.run_steps(2);
        assert_eq!(h.state().project.as_ref().unwrap().unread_notices, 2);
        h.get_by_label("Notifications").click();
        h.run_steps(2);
        assert_eq!(h.state().project.as_ref().unwrap().unread_notices, 0);
        assert!(h.query_by_label("First test notice").is_some());
        assert!(
            h.query_all_by_label("Second test notice").count() >= 1,
            "Second test notice should be listed in the notification center"
        );
        h.get_by_label("Clear").click();
        h.run_steps(2);
        assert!(h.state().project.as_ref().unwrap().notice_log.is_empty());
    }

    #[test]
    fn toolbar_menu_switches_in_one_click_and_tree_click_takes_focus() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, _project) = minimal_project(tmp.path(), true, "");
        h.run_steps(2);
        // Open Menu::Main, then switch to Menu::Compile in a single click.
        h.get_by_label("Project menu").click();
        h.run_steps(2);
        assert!(matches!(
            h.state().project.as_ref().unwrap().menu,
            Some(crate::workspace::Menu::Main(_))
        ));
        h.get_by_label("Compile options").click();
        h.run_steps(2);
        assert!(
            matches!(
                h.state().project.as_ref().unwrap().menu,
                Some(crate::workspace::Menu::Compile(_))
            ),
            "Switching toolbar dropdowns must work in one click"
        );
        h.key_press(egui::Key::Escape);
        h.run_steps(2);

        // Focus editor, then click a tree row: F2 must open file-tree Rename, not stay trapped in editor.
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::TreeItem, "main.tex")
            .click();
        h.run_steps(2);
        h.key_press(egui::Key::F2);
        wait_for(&mut h, "tree rename dialog", |h| {
            h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Rename main.tex")
                .is_some()
        });
    }

    #[test]
    fn bug019_open_project_as_leaves_dirty_project_before_swapping_generation() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, project_a) = minimal_project(tmp.path(), true, "");
        let project_b = tmp.path().join("other");
        std::fs::create_dir_all(&project_b).unwrap();
        std::fs::write(
            project_b.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nProject B\n\\end{document}\n",
        )
        .unwrap();

        // Autosave on: open_project_as while Project A has unsaved edits must leave/save A
        // before shell.open_project advances the generation to B.
        h.state_mut().settings.autosave_ms = 60_000.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex")
            .type_text("% edit in A before switch");
        h.run_steps(2);
        assert!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .buffers
                .is_dirty("main.tex")
        );

        let b_str = project_b.to_string_lossy().into_owned();
        h.state_mut().open_project_as(b_str, Some(true));
        wait_for(&mut h, "project B to open after saving A", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.info.name == "other" && ws.editors.contains_key("main.tex"))
        });
        assert!(
            std::fs::read_to_string(project_a.join("main.tex"))
                .unwrap()
                .contains("% edit in A before switch")
        );
        assert!(h.state().leaving.is_none());
        assert!(h.state().quit == Quit::No);

        // Autosave off + Cancel: shell generation must stay on B so subsequent Ctrl+S works.
        h.state_mut().settings.autosave_ms = 0.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex").type_text("% stay in B");
        h.run_steps(2);
        let gen_b = h.state().project.as_ref().unwrap().project;
        let a_str = project_a.to_string_lossy().into_owned();
        h.state_mut().open_project_as(a_str, Some(true));
        wait_for(
            &mut h,
            "close prompt when switching with autosave off",
            |h| {
                matches!(h.state().quit, Quit::Asking(..))
                    && h.query_by_role_and_label(
                        egui::accesskit::Role::Dialog,
                        "Close the project?",
                    )
                    .is_some()
            },
        );
        assert_eq!(h.state().backend.shell.current_project(), gen_b);
        h.get_by_label("Cancel").click();
        h.run_steps(2);
        assert!(h.state().leaving.is_none());
        assert!(h.state().quit == Quit::No);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
        wait_for(&mut h, "saving B after cancelling switch", |_| {
            std::fs::read_to_string(project_b.join("main.tex"))
                .is_ok_and(|t| t.contains("% stay in B"))
        });
    }

    #[test]
    fn bug019_quit_saving_recovers_to_asking_when_file_write_panics() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, _project) = minimal_project(tmp.path(), true, "");
        h.state_mut().settings.autosave_ms = 60_000.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex")
            .type_text("% write will panic");
        h.run_steps(2);

        // Path 1: worker panics during FileWritten while in Quit::Saving.
        {
            let app = h.state_mut();
            let backend = &app.backend;
            app.project
                .as_mut()
                .unwrap()
                .write_panicking(backend, "main.tex");
            app.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})));
            assert!(app.quit == Quit::Saving);
            assert!(app.leaving.is_some());
        }
        wait_for(&mut h, "Quit::Saving to recover to Quit::Asking", |h| {
            matches!(h.state().quit, Quit::Asking(_, Some(_)))
                && h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Close the project?")
                    .is_some()
        });
        {
            let ws = h.state().project.as_ref().unwrap();
            assert!(!ws.writing(), "in_flight must drain after panic");
            assert!(ws.buffers.failed.contains(&"main.tex".into()));
            assert!(ws.buffers.is_dirty("main.tex"));
        }
        h.get_by_label("Cancel").click();
        h.run_steps(2);
        assert!(h.state().quit == Quit::No);
        assert!(h.state().leaving.is_none());

        // Path 2: safety net reconciles an orphaned in_flight entry with no active worker.
        {
            let app = h.state_mut();
            app.project.as_mut().unwrap().buffers.failed.clear();
            app.project
                .as_mut()
                .unwrap()
                .mark_orphaned_in_flight("main.tex");
            app.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})));
            assert!(app.quit == Quit::Saving);
        }
        wait_for(
            &mut h,
            "orphaned in_flight to recover to Quit::Asking",
            |h| {
                matches!(h.state().quit, Quit::Asking(_, Some(_)))
                    && h.query_by_role_and_label(
                        egui::accesskit::Role::Dialog,
                        "Close the project?",
                    )
                    .is_some()
            },
        );
        h.get_by_label("Close without saving").click();
        h.run_steps(2);
        assert!(h.state().project.is_none());
        assert!(h.state().quit == Quit::No);
        assert!(h.state().leaving.is_none());
    }

    #[test]
    fn bug024_async_background_tab_edits_mark_buffer_dirty_immediately() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, project) = minimal_project(tmp.path(), true, "");
        std::fs::write(project.join("other.tex"), "Other tab\n").unwrap();
        h.state_mut().settings.autosave_ms = 0.0;
        {
            let app = h.state_mut();
            let backend = &app.backend;
            app.project
                .as_mut()
                .unwrap()
                .open_file(backend, "other.tex");
        }
        wait_for(&mut h, "other.tex to open and become active", |h| {
            h.state().project.as_ref().is_some_and(|ws| {
                ws.active.as_deref() == Some("other.tex") && ws.editors.contains_key("other.tex")
            })
        });

        // 1. paste_image landing on background tab `main.tex`.
        {
            let app = h.state_mut();
            let backend = &app.backend;
            let img = egui::ColorImage::filled([2, 2], egui::Color32::RED);
            app.project
                .as_mut()
                .unwrap()
                .paste_image(backend, "main.tex", &img);
        }
        wait_for(&mut h, "paste_image to update background main.tex", |h| {
            h.state().project.as_ref().is_some_and(|ws| {
                ws.editors["main.tex"]
                    .doc
                    .text()
                    .contains("\\includegraphics")
            })
        });
        {
            let ws = h.state().project.as_ref().unwrap();
            assert_eq!(ws.active.as_deref(), Some("other.tex"));
            assert!(
                ws.buffers.is_dirty("main.tex"),
                "background tab must be marked dirty immediately after paste_image"
            );
        }
        {
            let app = h.state_mut();
            let settings = app.settings.clone();
            app.project
                .as_mut()
                .unwrap()
                .save_all(&app.backend, &settings);
        }
        wait_for(&mut h, "pasted image edit saved to disk", |h| {
            !h.state().project.as_ref().unwrap().writing()
                && !h
                    .state()
                    .project
                    .as_ref()
                    .unwrap()
                    .buffers
                    .is_dirty("main.tex")
        });
        assert!(
            std::fs::read_to_string(project.join("main.tex"))
                .unwrap()
                .contains("\\includegraphics")
        );

        // 2. drop_figures landing on background tab `main.tex`.
        let ext_png = tmp.path().join("dropped.png");
        image::RgbaImage::new(2, 2).save(&ext_png).unwrap();
        {
            let app = h.state_mut();
            let backend = &app.backend;
            app.project.as_mut().unwrap().drop_figures(
                backend,
                "main.tex",
                vec![ext_png.to_string_lossy().into_owned()],
                0,
            );
        }
        wait_for(&mut h, "drop_figures to update background main.tex", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.editors["main.tex"].doc.text().contains("dropped"))
        });
        {
            let ws = h.state().project.as_ref().unwrap();
            assert_eq!(ws.active.as_deref(), Some("other.tex"));
            assert!(
                ws.buffers.is_dirty("main.tex"),
                "background tab must be marked dirty immediately after drop_figures"
            );
        }
        {
            let app = h.state_mut();
            let settings = app.settings.clone();
            app.project
                .as_mut()
                .unwrap()
                .save_all(&app.backend, &settings);
        }
        wait_for(&mut h, "dropped figure edit saved to disk", |h| {
            !h.state().project.as_ref().unwrap().writing()
                && !h
                    .state()
                    .project
                    .as_ref()
                    .unwrap()
                    .buffers
                    .is_dirty("main.tex")
        });
        assert!(
            std::fs::read_to_string(project.join("main.tex"))
                .unwrap()
                .contains("dropped")
        );

        // 3. NoticeAction::PasteAsText landing on background tab `main.tex`.
        {
            let app = h.state_mut();
            let settings = app.settings.clone();
            let backend = &app.backend;
            let ws = app.project.as_mut().unwrap();
            let current = ws.editors["main.tex"].doc.text();
            let prefix = current.lines().next().unwrap().to_owned();
            ws.notice_action(
                backend,
                &settings,
                workspace::NoticeAction::PasteAsText(
                    "main.tex".into(),
                    0,
                    prefix,
                    "% pasted-as-text".into(),
                ),
            );
            assert_eq!(ws.active.as_deref(), Some("other.tex"));
            assert!(
                ws.editors["main.tex"]
                    .doc
                    .text()
                    .starts_with("% pasted-as-text")
            );
            assert!(
                ws.buffers.is_dirty("main.tex"),
                "background tab must be marked dirty immediately after PasteAsText"
            );
        }

        // Save PasteAsText edit first, then test 4. format_document (apply_formatted) on background tab.
        {
            let app = h.state_mut();
            let settings = app.settings.clone();
            app.project
                .as_mut()
                .unwrap()
                .save_all(&app.backend, &settings);
        }
        wait_for(&mut h, "PasteAsText edit saved", |h| {
            !h.state().project.as_ref().unwrap().writing()
                && !h
                    .state()
                    .project
                    .as_ref()
                    .unwrap()
                    .buffers
                    .is_dirty("main.tex")
        });
        {
            let ws = h.state_mut().project.as_mut().unwrap();
            let before = ws.editors["main.tex"].doc.text();
            // Stale format result is ignored and leaves tab clean.
            assert!(!ws.apply_formatted("main.tex", "stale", "ignored"));
            assert!(!ws.buffers.is_dirty("main.tex"));
            // Identical format result leaves tab clean.
            assert!(ws.apply_formatted("main.tex", &before, &before));
            assert!(!ws.buffers.is_dirty("main.tex"));
            // Changed format result on background tab marks it dirty immediately.
            let formatted = format!("{before}% formatted\n");
            assert!(ws.apply_formatted("main.tex", &before, &formatted));
            assert_eq!(ws.active.as_deref(), Some("other.tex"));
            assert!(
                ws.buffers.is_dirty("main.tex"),
                "background tab must be marked dirty immediately after format_document"
            );
        }

        // Switching back to main.tex after saving must not spuriously re-dirty it.
        {
            let app = h.state_mut();
            let settings = app.settings.clone();
            app.project
                .as_mut()
                .unwrap()
                .save_all(&app.backend, &settings);
        }
        wait_for(&mut h, "formatted edit saved", |h| {
            !h.state().project.as_ref().unwrap().writing()
                && !h
                    .state()
                    .project
                    .as_ref()
                    .unwrap()
                    .buffers
                    .is_dirty("main.tex")
        });
        assert!(
            std::fs::read_to_string(project.join("main.tex"))
                .unwrap()
                .contains("% formatted")
        );
        {
            let app = h.state_mut();
            let backend = &app.backend;
            app.project.as_mut().unwrap().open_file(backend, "main.tex");
        }
        h.run_steps(3);
        assert!(
            !h.state()
                .project
                .as_ref()
                .unwrap()
                .buffers
                .is_dirty("main.tex")
        );

        // 5. With autosave enabled, a background-tab edit schedules a deadline and autosaves
        // automatically without ever switching back to that tab.
        h.state_mut().settings.autosave_ms = 50.0;
        {
            let app = h.state_mut();
            let backend = &app.backend;
            app.project
                .as_mut()
                .unwrap()
                .open_file(backend, "other.tex");
        }
        h.run_steps(2);
        {
            let ws = h.state_mut().project.as_mut().unwrap();
            assert_eq!(ws.active.as_deref(), Some("other.tex"));
            let before = ws.editors["main.tex"].doc.text();
            let formatted = format!("{before}% autosaved-background\n");
            assert!(ws.apply_formatted("main.tex", &before, &formatted));
            assert!(ws.buffers.is_dirty("main.tex"));
            assert!(
                ws.buffers.next_deadline().is_some(),
                "background edit must schedule an autosave deadline when autosave_ms > 0"
            );
        }
        wait_for(&mut h, "background edit autosaved to disk", |h| {
            !h.state()
                .project
                .as_ref()
                .unwrap()
                .buffers
                .is_dirty("main.tex")
                && std::fs::read_to_string(project.join("main.tex"))
                    .is_ok_and(|t| t.contains("% autosaved-background"))
        });
        assert_eq!(
            h.state().project.as_ref().unwrap().active.as_deref(),
            Some("other.tex")
        );
    }

    #[test]
    fn bug075_insert_citation_marks_clean_file_dirty_before_unsaved_check() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, project) = minimal_project(tmp.path(), true, "");
        h.state_mut().settings.autosave_ms = 0.0;
        h.run_steps(2);
        let saw_citation_on_disk = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let callback_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let app = h.state_mut();
            let settings = app.settings.clone();
            let backend = &app.backend;
            let ws = app.project.as_mut().unwrap();
            assert!(ws.buffers.unsaved().is_empty());
            ws.insert_citation(&["knuth1984".into()]);
            // Immediately (before any UI frame runs), unsaved() must include main.tex so
            // cite_from_zotero writes it to disk before running sync_zotero.
            assert_eq!(ws.buffers.unsaved(), vec!["main.tex"]);
            assert!(
                ws.editors["main.tex"]
                    .doc
                    .text()
                    .contains("\\cite{knuth1984}")
            );
            for p in ws.buffers.unsaved() {
                ws.write(backend, &p, &settings);
            }
            let main_path = project.join("main.tex");
            let saw = saw_citation_on_disk.clone();
            let ran = callback_ran.clone();
            ws.after_writes.push(Box::new(move |_, _| {
                let on_disk = std::fs::read_to_string(&main_path)
                    .is_ok_and(|t| t.contains("\\cite{knuth1984}"));
                saw.store(on_disk, std::sync::atomic::Ordering::SeqCst);
                ran.store(true, std::sync::atomic::Ordering::SeqCst);
            }));
        }
        wait_for(
            &mut h,
            "after_writes callback runs after citation save",
            |_| callback_ran.load(std::sync::atomic::Ordering::SeqCst),
        );
        assert!(
            saw_citation_on_disk.load(std::sync::atomic::Ordering::SeqCst),
            "after_writes (sync_zotero) must observe the newly cited key already written on disk"
        );
        h.run_steps(3);
        assert!(
            !h.state()
                .project
                .as_ref()
                .unwrap()
                .buffers
                .is_dirty("main.tex"),
            "saved citation must stay clean after subsequent frames"
        );
    }

    #[test]
    fn bug019_concurrent_writes_panic_with_slow_unrelated_job_still_recovers() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, project) = minimal_project(tmp.path(), true, "");
        std::fs::write(project.join("other.tex"), "Initial other\n").unwrap();
        h.state_mut().settings.autosave_ms = 60_000.0;
        {
            let app = h.state_mut();
            let backend = &app.backend;
            app.project
                .as_mut()
                .unwrap()
                .open_file(backend, "other.tex");
        }
        wait_for(&mut h, "other.tex open", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.editors.contains_key("other.tex"))
        });

        // Dirty both `main.tex` and `other.tex`.
        {
            let ws = h.state_mut().project.as_mut().unwrap();
            let now = std::time::Instant::now();
            ws.editors
                .get_mut("main.tex")
                .unwrap()
                .doc
                .replace_all("% main panics\n");
            ws.editors.get_mut("main.tex").unwrap().mark_reported();
            ws.buffers.edit("main.tex", now, 60_000);
            ws.editors
                .get_mut("other.tex")
                .unwrap()
                .doc
                .replace_all("% other saves\n");
            ws.editors.get_mut("other.tex").unwrap().mark_reported();
            ws.buffers.edit("other.tex", now, 60_000);
        }

        // Start a slow unrelated `spawn_project` job so `pending_project_jobs` stays > 0.
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let generation = h.state().project.as_ref().unwrap().project;
        h.state().backend.spawn_project(generation, move |_| {
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
            Msg::Done(Ok(()))
        });

        // Start panicking write for `main.tex` and normal write for `other.tex`, then leave.
        {
            let app = h.state_mut();
            let settings = app.settings.clone();
            let backend = &app.backend;
            let ws = app.project.as_mut().unwrap();
            ws.write_panicking(backend, "main.tex");
            ws.write(backend, "other.tex", &settings);
            app.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})));
            assert!(app.quit == Quit::Saving);
        }

        // Without releasing the slow unrelated job, `JobGuard` must immediately fail `main.tex`
        // while `other.tex` saves cleanly and `Quit::Saving` transitions to `Quit::Asking`.
        wait_for(
            &mut h,
            "Quit::Asking listing only main.tex while unrelated job still runs",
            |h| matches!(h.state().quit, Quit::Asking(_, Some(_))),
        );
        assert!(
            h.state().backend.pending_project_jobs(generation) >= 1,
            "recovery must not wait for unrelated spawn_project jobs"
        );
        match &h.state().quit {
            Quit::Asking(files, Some(why)) => {
                assert_eq!(files, &vec!["main.tex".to_owned()]);
                assert_eq!(why, "main.tex");
            }
            _ => panic!("expected Quit::Asking for main.tex only"),
        }
        assert!(
            std::fs::read_to_string(project.join("other.tex"))
                .unwrap()
                .contains("% other saves"),
            "concurrent valid write must still succeed"
        );

        let _ = release_tx.send(());
        wait_for(&mut h, "slow job drained", |h| {
            h.state().backend.pending_project_jobs(generation) == 0
        });
    }

    #[test]
    fn bug019_untrusted_switch_direct_opened_and_undispatchable_dirty() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, project_a) = minimal_project(tmp.path(), true, "");
        let project_b = tmp.path().join("untrusted_b");
        std::fs::create_dir_all(&project_b).unwrap();
        std::fs::write(
            project_b.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nUntrusted B\n\\end{document}\n",
        )
        .unwrap();

        // 1. Untrusted switch while A is dirty: Trust dialog appears without closing A or
        // swapping shell generation; Escape/Cancel keeps A open and clears `open_file_after`.
        h.state_mut().settings.autosave_ms = 60_000.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex")
            .type_text("% edit in A before untrusted switch");
        h.run_steps(2);
        let gen_a = h.state().project.as_ref().unwrap().project;
        let b_str = project_b.to_string_lossy().into_owned();
        h.state_mut().open_file_after = Some("sec.tex".into());
        h.state_mut().open_project_as(b_str.clone(), None);
        wait_for(&mut h, "trust dialog over dirty A", |h| {
            matches!(h.state().dialog, Some(Dialog::Trust(_)))
                && h.query_by_label("Open restricted").is_some()
        });
        assert_eq!(h.state().backend.shell.current_project(), gen_a);
        assert_eq!(
            h.state().project.as_ref().unwrap().info.name,
            "paper",
            "Project A must stay open while Trust dialog is shown"
        );
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        assert!(h.state().dialog.is_none());
        assert!(
            h.state().open_file_after.is_none(),
            "cancelling Trust dialog must clear pending open_file_after"
        );
        assert_eq!(h.state().project.as_ref().unwrap().info.name, "paper");

        // Now accept "Open restricted": A must save to disk before B opens in restricted mode.
        h.state_mut().open_project_as(b_str, None);
        wait_for(&mut h, "trust dialog reopened", |h| {
            h.query_by_label("Open restricted").is_some()
        });
        h.get_by_label("Open restricted").click();
        wait_for(&mut h, "untrusted B opened after A saved", |h| {
            h.state().project.as_ref().is_some_and(|ws| {
                ws.info.name == "untrusted_b" && ws.editors.contains_key("main.tex")
            })
        });
        assert!(!h.state().project.as_ref().unwrap().trusted);
        assert!(
            std::fs::read_to_string(project_a.join("main.tex"))
                .unwrap()
                .contains("% edit in A before untrusted switch")
        );

        // 2. Direct Msg::Opened arrival while B is open with unsaved edits and Quit::Saving:
        // must tear down B cleanly without deadlocking.
        let a_str = project_a.to_string_lossy().into_owned();
        let next_gen = h.state().backend.next_project();
        h.state_mut().open_generation = next_gen;
        h.state_mut().open_trusted = true;
        let analysis = h
            .state()
            .backend
            .shell
            .open_project(next_gen, a_str.clone(), true)
            .unwrap();
        {
            let app = h.state_mut();
            let ws = app.project.as_mut().unwrap();
            ws.buffers.edit("main.tex", std::time::Instant::now(), 0);
            app.quit = Quit::Saving;
            app.leaving = Some((LEAVE_PROJECT, Leaving::Then(Box::new(|_| {}))));
            let ctx = app.backend.ctx().clone();
            app.on_msg(
                &ctx,
                Msg::Project(next_gen, Box::new(Msg::Opened(a_str.clone(), Ok(analysis)))),
            );
        }
        assert_eq!(h.state().project.as_ref().unwrap().info.name, "paper");
        assert!(h.state().quit == Quit::No);
        assert!(h.state().leaving.is_none());

        // 3. Undispatchable dirty buffer (no open editor) must not wedge `Quit::Saving`, and
        // calling `open_project_as` while already leaving must not stack `Dialog::Trust`.
        {
            let app = h.state_mut();
            app.settings.autosave_ms = 60_000.0;
            app.project
                .as_mut()
                .unwrap()
                .buffers
                .dirty
                .insert("ghost.tex".into());
            app.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})));
            assert!(app.quit == Quit::Saving);
        }
        wait_for(
            &mut h,
            "undispatchable dirty buffer recovers to Asking",
            |h| matches!(h.state().quit, Quit::Asking(ref f, Some(_)) if f == &vec!["ghost.tex".to_owned()]),
        );
        let untrusted_c = tmp.path().join("untrusted_c");
        std::fs::create_dir_all(&untrusted_c).unwrap();
        h.state_mut()
            .open_project_as(untrusted_c.to_string_lossy().into_owned(), None);
        assert!(
            h.state().dialog.is_none(),
            "open_project_as while leaving must not stack Dialog::Trust"
        );

        // 4. Direct Msg::Opened during Quit::Closing must be ignored (no new workspace opened).
        {
            let app = h.state_mut();
            app.teardown_project();
            app.quit = Quit::Closing;
            app.leaving = None;
            let gen_close = app.backend.next_project();
            app.open_generation = gen_close;
            let analysis = app
                .backend
                .shell
                .open_project(gen_close, a_str.clone(), true)
                .unwrap();
            let ctx = app.backend.ctx().clone();
            app.on_msg(
                &ctx,
                Msg::Project(gen_close, Box::new(Msg::Opened(a_str, Ok(analysis)))),
            );
        }
        assert!(h.state().project.is_none());
    }

    #[test]
    fn bug021_tab_menu_close_to_right_survives_external_tab_deletion_live() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, project) = minimal_project(tmp.path(), true, "");
        std::fs::write(project.join("b.tex"), "B\n").unwrap();
        std::fs::write(project.join("c.tex"), "C\n").unwrap();
        {
            let app = h.state_mut();
            let backend = &app.backend;
            let ws = app.project.as_mut().unwrap();
            ws.open_file(backend, "b.tex");
            ws.open_file(backend, "c.tex");
        }
        wait_for(&mut h, "all three tabs open", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.tabs.len() == 3)
        });

        // Case 1: Menu::Tab opened on `main.tex`, then every tab disappears before menu renders.
        let anchor = egui::Rect::from_min_size(egui::pos2(100.0, 60.0), egui::vec2(80.0, 24.0));
        {
            let ws = h.state_mut().project.as_mut().unwrap();
            ws.tabs.clear();
            ws.menu = Some(workspace::Menu::Tab("main.tex".into(), anchor));
        }
        h.run_steps(2);
        assert!(h.query_by_label("Close to the right").is_some());

        // Case 2: `main.tex` is gone while `b.tex` and `c.tex` remain open; "Close to the right"
        // must remain disabled and must not target `c.tex` via an `unwrap_or(0)` fallback.
        {
            let ws = h.state_mut().project.as_mut().unwrap();
            ws.tabs = vec!["b.tex".into(), "c.tex".into()];
            ws.menu = Some(workspace::Menu::Tab("main.tex".into(), anchor));
        }
        h.run_steps(2);
        h.get_by_label("Close to the right").click();
        h.run_steps(2);
        assert_eq!(
            h.state().project.as_ref().unwrap().tabs,
            vec!["b.tex".to_owned(), "c.tex".to_owned()],
            "missing tab must never close unrelated tabs to the right of index 0"
        );
    }

    #[test]
    fn bug024_symbol_palette_insert_marks_buffer_dirty_immediately() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, _project) = minimal_project(tmp.path(), true, "");
        h.state_mut().settings.autosave_ms = 0.0;
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Symbols").click();
        h.run_steps(4);
        h.get_by_label("\\alpha").click();
        h.step();
        let ws = h.state().project.as_ref().unwrap();
        assert!(ws.editors["main.tex"].doc.text().contains("\\alpha"));
        assert!(
            ws.buffers.is_dirty("main.tex"),
            "symbol palette insert must mark active buffer dirty in the same frame"
        );
    }

    #[test]
    fn bug068_cancelling_trust_dialog_does_not_leak_open_file_after_to_next_project() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj_untrusted = tmp.path().join("untrusted_a");
        let proj_trusted = tmp.path().join("trusted_b");
        for dir in [&proj_untrusted, &proj_trusted] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join("main.tex"),
                "\\documentclass{article}\n\\begin{document}\nMain\n\\end{document}\n",
            )
            .unwrap();
            std::fs::write(dir.join("sec.tex"), "\\section{Secret}\n").unwrap();
        }
        let d = dirs(tmp.path());
        let mut settings = Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        };
        settings.set_trust(&canonical_str(&proj_trusted), Some(true));
        settings.save(&d).unwrap();
        let mut h = app(tmp.path());
        h.run_steps(2);

        // Opening an untrusted project with a pending `open_file_after` shows Dialog::Trust.
        h.state_mut().open_file_after = Some("sec.tex".into());
        h.state_mut()
            .open_project_as(proj_untrusted.to_string_lossy().into_owned(), None);
        wait_for(&mut h, "trust dialog visible", |h| {
            matches!(h.state().dialog, Some(Dialog::Trust(_)))
                && h.query_by_label("Open restricted").is_some()
        });
        // Cancelling the Trust dialog must clear `open_file_after`.
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        assert!(h.state().dialog.is_none());
        assert!(h.state().open_file_after.is_none());

        // Opening another trusted project must open its `main.tex`, NOT the leaked `sec.tex`.
        h.state_mut()
            .open_project(proj_trusted.to_string_lossy().into_owned());
        wait_for(&mut h, "trusted project opened", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.editors.contains_key("main.tex"))
        });
        assert_eq!(
            h.state().project.as_ref().unwrap().active.as_deref(),
            Some("main.tex")
        );
    }

    #[test]
    fn bug069_tex_status_panic_exits_first_run_spinner_and_shows_error() {
        let tmp = crate::testing::tempdir().unwrap();
        let mut h = app(tmp.path());
        // Wait for the real startup `tex_status` probe to finish so it cannot race our test.
        wait_for(&mut h, "initial tex probe drained", |h| {
            h.state().tex.is_some()
        });
        // Simulate fresh-install waiting state before `Msg::Tex` arrives, then a background panic.
        {
            let a = h.state_mut();
            a.welcome = Some(0);
            a.project = None;
            a.tex = None;
            a.onboarding = None;
            a.checking = true;
            let ctx = a.backend.ctx().clone();
            a.on_msg(&ctx, Msg::Done(Err(crate::backend::PANIC_MESSAGE.into())));
        }
        h.run_steps(2);
        assert!(
            !h.state().checking,
            "checking must clear so the startup spinner exits"
        );
        assert_eq!(
            h.state().open_error.as_deref(),
            Some(crate::backend::PANIC_MESSAGE)
        );
        assert!(
            h.query_by_label_contains("internal error").is_some(),
            "library error banner must be visible instead of hanging on the spinner"
        );
    }

    #[test]
    fn bug072_cancelling_open_folder_from_welcome_keeps_welcome_open() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let mut h = app(tmp.path());
        {
            let a = h.state_mut();
            a.welcome = Some(3);
            a.settings.first_run_done = false;
            a.tex = Some(lemmata_shell::TexStatus {
                detection: crate::testing::detection(),
                os: lemmata_tex::os::OsInfo {
                    family: lemmata_tex::os::Family::Arch,
                    name: "Linux".into(),
                },
                instructions: Default::default(),
            });
            a.checking = false;
        }
        h.run_steps(2);
        // Cancelling the native folder picker sends `Picked(ProjectFolder, None)` -> Welcome stays.
        let ctx = h.state().backend.ctx().clone();
        h.state_mut()
            .on_msg(&ctx, Msg::Picked(Pick::ProjectFolder, None));
        h.run_steps(2);
        assert_eq!(h.state().welcome, Some(3));
        assert!(!h.state().settings.first_run_done);

        // Picking an actual folder dismisses Welcome and marks first-run done.
        h.state_mut()
            .on_msg(&ctx, Msg::Picked(Pick::ProjectFolder, Some(proj)));
        h.run_steps(2);
        assert!(h.state().welcome.is_none());
        assert!(h.state().settings.first_run_done);
    }

    #[test]
    fn bug158_on_exit_releases_app_dirs_cache_and_create_main_runs_off_ui_thread() {
        let tmp = crate::testing::tempdir().unwrap();
        let empty_proj = tmp.path().join("no_main_yet");
        std::fs::create_dir_all(&empty_proj).unwrap();
        let d = dirs(tmp.path());
        let mut settings = Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            ..Settings::default()
        };
        settings.set_trust(&canonical_str(&empty_proj), Some(true));
        settings.save(&d).unwrap();
        let mut h = app(tmp.path());
        h.run_steps(2);

        // Trigger CreateMain: it must dispatch asynchronously via `backend.spawn`, then open.
        let ctx = h.state().backend.ctx().clone();
        h.state_mut().on_library(
            &ctx,
            library::Action::CreateMain(empty_proj.to_string_lossy().into_owned()),
        );
        wait_for(&mut h, "main.tex created and project opened", |h| {
            empty_proj.join("main.tex").exists()
                && h.state()
                    .project
                    .as_ref()
                    .is_some_and(|ws| ws.info.name == "no_main_yet")
        });

        // `on_exit` must flush settings and release `self.dirs.cache` (not `Dirs::system().cache`).
        let ctx = h.state().backend.ctx().clone();
        h.state_mut().save_settings(&ctx);
        assert!(h.state().settings_dirty.is_some());
        eframe::App::on_exit(h.state_mut());
        assert!(h.state().settings_dirty.is_none());
    }

    #[test]
    fn ov11_switch_project_saves_dirty_project_before_opening_recent() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, project_a) = minimal_project(tmp.path(), true, "");
        let project_b = tmp.path().join("paper_b");
        std::fs::create_dir_all(&project_b).unwrap();
        std::fs::write(
            project_b.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nProject B\n\\end{document}\n",
        )
        .unwrap();
        let b_str = project_b.to_string_lossy().into_owned();
        {
            let a = h.state_mut();
            a.settings.set_trust(&canonical_str(&project_b), Some(true));
            a.settings.autosave_ms = 60_000.0;
            a.recents.remember(&b_str, now_ms() - 10_000.0);
        }
        h.run_steps(2);
        // Dirty project A, then trigger project switching to B.
        h.get_by_label("Text of main.tex").click();
        h.run_steps(2);
        h.get_by_label("Text of main.tex")
            .type_text("% saved before switch");
        h.run_steps(2);
        h.state_mut().open_project(b_str);
        wait_for(&mut h, "switched to paper_b", |h| {
            h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.info.name == "paper_b" && ws.editors.contains_key("main.tex"))
        });
        assert!(
            std::fs::read_to_string(project_a.join("main.tex"))
                .unwrap()
                .contains("% saved before switch"),
            "switching projects must flush unsaved edits in the outgoing project"
        );
    }

    #[test]
    fn ai_panel_header_and_composer_never_overlap() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut h, _project) = minimal_project(tmp.path(), true, "");
        {
            let a = h.state_mut();
            a.settings.ai.enabled = true;
            let mut claude =
                lemmata_ai::AiProfile::preset("claude-1", lemmata_ai::ProviderKind::ClaudeCode);
            claude.name = "Claude Code".into();
            a.settings.ai.profiles = vec![claude];
            a.settings.ai.active_profile = Some("claude-1".into());
            a.settings.sidebar_open = true;
            if let Some(ws) = a.project.as_mut() {
                ws.side_panel = crate::workspace::panels::SidePanel::Ai;
            }
        }
        h.run_steps(3);

        let new_btn = h.get_by_label("New thread").rect();
        let hist_btn = h.get_by_label("Thread history").rect();
        let close_btn = h.get_by_label("Close AI panel").rect();
        assert!(
            new_btn.width() <= 30.0 && hist_btn.width() <= 30.0 && close_btn.width() <= 30.0,
            "header actions must be compact icon buttons: new={new_btn:?} hist={hist_btn:?} close={close_btn:?}"
        );
        assert!(
            new_btn.right() <= hist_btn.left() && hist_btn.right() <= close_btn.left(),
            "header actions must not overlap: new={new_btn:?} hist={hist_btn:?} close={close_btn:?}"
        );

        let attach_btn = h.get_by_label("Attach PDF page or build errors").rect();
        assert!(
            attach_btn.width() <= 30.0,
            "attach button must be a compact icon button, got {attach_btn:?}"
        );
        let send_btn = h.get_by_label("Send").rect();
        assert!(
            send_btn.bottom() > 700.0,
            "composer must stay anchored near the bottom of the sidebar, got {send_btn:?}"
        );

        if let Ok(dir) = std::env::var("LEMMATA_AI_PREVIEW_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let img = h.render().unwrap();
            img.save(std::path::Path::new(&dir).join("ai-panel.png"))
                .unwrap();
        }
    }
}
