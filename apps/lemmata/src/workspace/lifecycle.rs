//! Opening, closing and restoring projects and tabs, and the backend message
//! pump that keeps their state in sync.

use super::*;
use std::path::Path;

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
        let root = info.root.clone();
        let saved = session::load(dirs, &root);
        let mut ws = Self {
            info,
            root: root.clone(),
            tabs: tabs::Tabs::default(),
            saves: saves::Saves::default(),
            timers: timers::Timers::default(),
            analysis: analysis::Analysis {
                detected: "en",
                ..Default::default()
            },
            collapsed: HashSet::new(),
            tree_rows: None,
            tree_cursor: None,
            sel: Default::default(),
            tree_drag: None,
            os_drop: None,
            files: Default::default(),
            outline_folded: HashSet::new(),
            open_error: None,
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
            session_pdf: serde_json::Value::Null,
            pane: crate::pdf::pane::Pane::new(backend.ctx()),
            compare: Default::default(),
            build: build::BuildState::default(),
            pdf_current: true,
            tex_ready,
            // Until the app's next frame says otherwise: ready means the check has answered.
            tex_known: tex_ready,
            tex_outdated: false,
            tectonic_installed,
            adding_package: None,
            indent: Indent::Spaces(2),
            offered: HashSet::new(),
            config_writing: false,
            config_queued: VecDeque::new(),
            config_waiting: false,
            overlays: overlays::Overlays::default(),
            panels: sidebar::Panels::default(),
            zotero_auto_synced: false,
            project_settings_saved: false,
            app_modal_open: false,
            presenting: presentation::Presenting::default(),
            trusted,
            project,
            spelling: spelling::Spelling::default(),
            lsp: crate::lsp::Lsp::new(&root),
            nav: nav::Nav::default(),
            lsp_tx: None,
            ai: ai::AiState::new(dirs, &root),
            share: share::ShareUi::default(),
        };
        // Where you left off, or the main file.
        let (tabs, active) = match saved {
            Some(s) if !s.tabs.is_empty() => {
                ws.collapsed = s.collapsed.unwrap_or_default().into_iter().collect();
                ws.tabs.pinned = s.pinned.unwrap_or_default();
                ws.tabs.pending_folds = s.folds.clone().unwrap_or_default().into_iter().collect();
                ws.session_pdf = s.pdf;
                if let Some(a) = &s.active {
                    ws.tabs.pending_line.insert(a.clone(), s.line);
                }
                // Files deleted since aren't reopened.
                let exists =
                    |p: &crate::paths::FileKey| tree::find_exact(&ws.info.tree, p).is_some();
                let tabs: Vec<_> = s.tabs.into_iter().filter(exists).collect();
                let active = s.active.filter(exists).or_else(|| tabs.last().cloned());
                (tabs, active)
            }
            _ => {
                let main = crate::paths::FileKey::from(ws.info.main.as_str());
                (vec![main.clone()], Some(main))
            }
        };
        for t in &tabs {
            ws.load(backend, t);
        }
        ws.tabs.restoring = Some((tabs, active));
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
                    if detected != "en" || ws.analysis.detected == "en" {
                        ws.analysis.detected = detected;
                    }
                    ws.analysis.cached_main_chapters = Some(chapters);
                    ws.analysis.cached_main_has_includeonly = has_includeonly;
                    if ws.analysis.disk_main_preamble.is_none() {
                        ws.analysis.disk_main_preamble = Some(preamble);
                    }
                }
            },
        );
        ws.spelling.checks.spell.shell = Some(backend.shell.clone());
        ws.load_comments(backend);
        ws.ensure_history(backend);
        ws.refresh_git_status(backend);
        ws.pane.view.set_position(&ws.session_pdf);
        ws.analysis
            .target_include_graph
            .insert(ws.info.main.clone());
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

    /// Opens Project Search and prefills it with the active single-line selection (`WF-4`).
    pub(super) fn open_search_with_selection(&mut self, _backend: &Backend) {
        let selected = self
            .tabs
            .active
            .as_deref()
            .and_then(|p| self.tabs.editors.get(p))
            .map(|ed| ed.selected_text())
            .filter(|s| !s.is_empty() && !s.contains('\n') && !s.contains('\r'));
        self.open_search(None);
        if let (Some(q), Some(search)) = (selected, &mut self.panels.search) {
            search.prefill_query(q);
        }
    }

    fn read(&self, backend: &Backend, key: FileKey) {
        self.spawn(backend, move |shell| {
            // The shell's path API is project-relative (an absolute path is refused).
            let r = shell.read_text_path(key.rel().as_path());
            Msg::FileRead(key, r)
        });
    }

    /// Reads a file for its tab: text for the editor, or an image or PDF for a viewer.
    fn load(&mut self, backend: &Backend, path: &str) {
        self.load_key(backend, &FileKey::from(path));
    }

    /// [`Workspace::load`] by exact key: a non-UTF-8 name is read, never lost to its display form.
    fn load_key(&mut self, backend: &Backend, key: &FileKey) {
        if !tree::is_viewer_file_path(key.rel().as_path()) {
            self.read(backend, key.clone());
            return;
        }
        self.tabs
            .viewers
            .insert(key.clone(), viewer::Viewer::Loading);
        self.read_viewer_key(backend, key);
    }

    /// Reads an image or PDF tab's file; the old picture stays until the new one is in.
    pub(crate) fn read_viewer(&mut self, backend: &Backend, path: &str) {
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

    /// [`Workspace::read_viewer`] by exact key.
    fn read_viewer_key(&mut self, backend: &Backend, key: &FileKey) {
        let key = key.clone();
        self.spawn(backend, move |shell| {
            // The shell's path API is project-relative (an absolute path is refused).
            let r = shell
                .read_binary_path(key.rel().as_path())
                .and_then(|bytes| {
                    let ext = key
                        .rel()
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if ext == "pdf" {
                        Ok(crate::backend::Viewed::Pdf(bytes))
                    } else {
                        let size_bytes = bytes.len();
                        // The extension is only a hint for the decoder; the exact name isn't
                        // needed to read the bytes.
                        viewer::decode_sized(&key.rel().display(), &bytes).map(|(image, size)| {
                            crate::backend::Viewed::Image(image, size, size_bytes)
                        })
                    }
                });
            Msg::Viewed(key.as_str().to_owned(), r)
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
        self.tabs
            .pending_diff_banners
            .insert(pdf_rel.into(), banner.clone());
        if let Some(v) = self.tabs.viewers.get_mut(pdf_rel) {
            v.set_diff_banner(Some(banner));
        } else {
            self.tabs
                .viewers
                .insert(pdf_rel.into(), viewer::Viewer::Loading);
        }
        if !self.tabs.list.iter().any(|t| t == pdf_rel) {
            self.tabs.list.push(pdf_rel.into());
        }
        self.tabs.active = Some(pdf_rel.into());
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

    pub(crate) fn spawn(
        &self,
        backend: &Backend,
        job: impl FnOnce(&lemmata_shell::Shell) -> Msg + Send + 'static,
    ) {
        backend.spawn_project(self.project, job);
    }

    pub(crate) fn spawn_async<F, Fut>(&self, backend: &Backend, job: F)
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
        if loads(&self.analysis.lookups.loaded_packages) {
            return;
        }
        if let Some(ed) = self.tabs.editors.get(&self.info.main)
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
        self.analysis.lookups.trusted = trusted;
        self.analysis.lookups.generation += 1;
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
            self.panels.git.clear_repo();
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
    pub(crate) fn on_info(
        &mut self,
        backend: &Backend,
        r: Result<lemmata_shell::ProjectInfo, String>,
    ) {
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
                    self.analysis.live_main_scan.borrow_mut().take();
                    self.analysis.cached_main_chapters = None;
                    self.analysis.cached_main_has_includeonly = false;
                    if !self.tabs.editors.contains_key(&self.info.main) {
                        self.refresh_main_chapters_async(backend);
                    }
                    self.analysis.target_include_graph.clear();
                    self.analysis
                        .target_include_graph
                        .insert(self.info.main.clone());
                    self.refresh_include_graph(backend);
                    self.refresh_synctex_flag(backend);
                }
                self.refresh_lookups(backend, false);
                if self.overlays.arxiv_preflight.is_some() {
                    self.refresh_arxiv_preflight(backend);
                }
                if std::mem::take(&mut self.build.after_config) {
                    self.build_soon(false, false);
                }
            }
            Err(e) => self.notice(e, Tone::Error),
        }
    }

    /// Shows a file: its tab if it's open, otherwise it's read first.
    pub fn open_file(&mut self, backend: &Backend, path: &str) {
        let Some(key) = FileKey::parse(path) else {
            self.notice(
                format!("Can't open `{path}`: not a project-relative path."),
                Tone::Error,
            );
            return;
        };
        self.open_file_inner(backend, &key, true);
    }

    /// [`Workspace::open_file`] by exact key.
    pub fn open_file_key(&mut self, backend: &Backend, key: &FileKey) {
        self.open_file_inner(backend, key, true);
    }

    fn open_file_inner(&mut self, backend: &Backend, key: &FileKey, record_nav: bool) {
        let switching = self.tabs.active.as_ref() != Some(key);
        if tree::is_tex_path(key.rel().as_path()) {
            self.tabs.last_tex_editor = Some(key.clone());
        }
        if self.tabs.editors.contains_key(key) || self.tabs.viewers.contains_key(key) {
            if record_nav && switching && self.tabs.restoring.is_none() {
                self.sync_nav_history_edits();
                self.record_nav_location();
            }
            if !self.tabs.list.iter().any(|t| t == key) {
                self.tabs.list.push(key.clone());
            }
            self.tabs.active = Some(key.clone());
            self.nav.record_recent_file(key.as_str());
            return;
        }
        if !tree::is_text_file_path(key.rel().as_path())
            && !tree::is_viewer_file_path(key.rel().as_path())
        {
            return;
        }
        if record_nav && switching && self.tabs.restoring.is_none() {
            self.sync_nav_history_edits();
            self.record_nav_location();
        }
        if !self.tabs.list.iter().any(|t| t == key) {
            self.tabs.list.push(key.clone());
        }
        self.tabs.active = Some(key.clone());
        self.nav.record_recent_file(key.as_str());
        self.load_key(backend, key);
    }

    /// The session's tabs, shown in their order once every text file of it is in (or couldn't be read).
    fn finish_restore(&mut self) {
        if let Some((tabs, active)) = &self.tabs.restoring
            && tabs
                .iter()
                .all(|t| self.tabs.editors.contains_key(t) || !tree::is_text_file(t))
        {
            let mut merged = tabs.clone();
            for t in &self.tabs.list {
                if !merged.contains(t) {
                    merged.push(t.clone());
                }
            }
            let active = self.tabs.active.clone().or_else(|| active.clone());
            self.tabs.list = merged;
            self.tabs.active = active.clone();
            if let Some(a) = active {
                self.nav.record_recent_file(&a);
            }
            self.pin_first();
            self.tabs.restoring = None;
        }
    }

    /// A file the OS asked to open with the project: it joins the session's tabs being restored
    /// and is the one shown.
    pub fn open_requested(&mut self, backend: &Backend, path: &str) {
        let Some(key) = FileKey::parse(path) else {
            self.notice(
                format!("Can't open `{path}`: not a project-relative path."),
                Tone::Error,
            );
            return;
        };
        if let Some((tabs, active)) = &mut self.tabs.restoring {
            if !tabs.contains(&key) {
                tabs.push(key.clone());
            }
            *active = Some(key.clone());
        }
        self.open_file_inner(backend, &key, true);
    }

    /// Current cursor position in the active open editor, for [`NavHistory`] (`WF-2`).
    pub(crate) fn current_nav_loc(&self) -> Option<NavLoc> {
        let file = self.tabs.active.as_ref()?;
        let ed = self.tabs.editors.get(file)?;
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
            self.nav.history.record(loc);
        }
    }

    /// Maps every stored [`NavHistory`] offset/line/col through pending `Doc::journal` edits
    /// for all open buffers (`WF-2`).
    pub fn sync_nav_history_edits(&mut self) {
        for (path, ed) in &mut self.tabs.editors {
            if !ed.doc.journal.is_empty() {
                view::flush_journal(ed);
            }
            if !ed.nav_journal.is_empty() {
                let journal = std::mem::take(&mut ed.nav_journal);
                self.nav.history.map_edits(path, &journal, &ed.doc);
            }
        }
    }

    /// Navigates backward in editor [`NavHistory`] (`WF-2`).
    pub fn nav_back(&mut self, backend: &Backend) -> bool {
        self.sync_nav_history_edits();
        let current = self.current_nav_loc();
        while let Some(target) = self.nav.history.go_back(current.clone()) {
            if !self.tabs.editors.contains_key(&target.file)
                && tree::find(&self.info.tree, &target.file).is_none()
            {
                continue;
            }
            self.nav.history.navigating = true;
            self.goto_col(backend, &target.file, target.line, target.col);
            self.nav.history.navigating = false;
            return true;
        }
        false
    }

    /// Navigates forward in editor [`NavHistory`] (`WF-2`).
    pub fn nav_forward(&mut self, backend: &Backend) -> bool {
        self.sync_nav_history_edits();
        let current = self.current_nav_loc();
        while let Some(target) = self.nav.history.go_forward(current.clone()) {
            if !self.tabs.editors.contains_key(&target.file)
                && tree::find(&self.info.tree, &target.file).is_none()
            {
                continue;
            }
            self.nav.history.navigating = true;
            self.goto_col(backend, &target.file, target.line, target.col);
            self.nav.history.navigating = false;
            return true;
        }
        false
    }

    /// Goes to a line and 0-based char column of a file, opening it first when needed.
    pub fn goto_col(&mut self, backend: &Backend, file: &str, line: usize, col: usize) {
        // A path from outside the app (an AI tool argument, a stale link) may not be a key:
        // report it instead of panicking in `FileKey::from`.
        if FileKey::parse(file).is_none() {
            self.notice(
                format!("Can't open `{file}`: not a project-relative path."),
                Tone::Error,
            );
            return;
        }
        self.sync_nav_history_edits();
        if self.tabs.restoring.is_none() {
            self.record_nav_location();
        }
        match self.tabs.editors.get_mut(file) {
            Some(ed) => ed.goto_line_col(line, col),
            None => {
                self.tabs.pending_line.insert(file.into(), line);
                if col > 0 {
                    self.tabs.pending_col.insert(file.into(), col);
                } else {
                    self.tabs.pending_col.remove(file);
                }
            }
        }
        self.open_file_inner(backend, &FileKey::from(file), false);
        if let Some(ed) = self.tabs.editors.get(file) {
            self.cursor = (file.to_owned(), ed.cursor_line());
            self.cursor_col = ed.cursor_col();
        }
    }

    /// Goes to a line of a file, opening it first when needed.
    pub fn goto(&mut self, backend: &Backend, file: &str, line: usize) {
        self.goto_col(backend, file, line, 0);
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
            Msg::FileRead(path, Ok(_)) if self.tabs.editors.contains_key(&path) => {}
            // Tab was closed or deleted externally (`close_gone`) while `FileRead` was in flight:
            // ignore both late `Ok` (no zombie editor) and late `Err` (no stale `open_error`, `BUG-083`).
            Msg::FileRead(path, _)
                if !self.tabs.list.iter().any(|t| t == path.as_str())
                    && !self
                        .tabs
                        .restoring
                        .as_ref()
                        .is_some_and(|(tabs, _)| tabs.iter().any(|t| t == path.as_str())) => {}
            Msg::FileRead(path, Ok(text)) => {
                let tex = tree::is_tex_path(path.rel().as_path());
                let mut ed = Editor::new(&text, tex);
                ed.path = path.as_str().to_owned();
                if let Some(lines) = self.tabs.pending_folds.remove(path.as_str()) {
                    ed.set_folds(&lines);
                }
                if let Some(line) = self.tabs.pending_line.remove(path.as_str()) {
                    let col = self.tabs.pending_col.remove(path.as_str()).unwrap_or(0);
                    ed.goto_line_col(line.max(1), col);
                } else {
                    self.tabs.pending_col.remove(path.as_str());
                }
                self.saves.buffers.loaded(path.as_str(), &text);
                self.record_disk_tex_snapshot(path.as_str(), &text);
                if path == self.info.main {
                    self.analysis.detected = crate::writing::spell::detect_language(&text);
                }
                self.tabs.editors.insert(path, ed);
                self.finish_restore();
            }
            Msg::Viewed(path, result) => {
                if self.tabs.viewers.contains_key(&path) {
                    match result {
                        Ok(crate::backend::Viewed::Pdf(bytes)) => {
                            let pending_banner = self.tabs.pending_diff_banners.remove(&path);
                            if let Some(v @ viewer::Viewer::Pdf { .. }) =
                                self.tabs.viewers.get_mut(&path)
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
                                self.tabs.viewers.insert(
                                    path.into(),
                                    viewer::Viewer::Pdf {
                                        view: Box::new(view),
                                        banner: pending_banner,
                                    },
                                );
                            }
                        }
                        Ok(crate::backend::Viewed::Image(img, size, size_bytes)) => {
                            let actual = matches!(
                                self.tabs.viewers.get(&path),
                                Some(viewer::Viewer::Image { actual: true, .. })
                            );
                            let uses = self.image_uses(&path);
                            self.tabs.viewers.insert(
                                path.clone().into(),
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
                            self.tabs.pending_diff_banners.remove(&path);
                            self.tabs
                                .viewers
                                .insert(path.into(), viewer::Viewer::Error(e));
                        }
                    }
                }
            }
            Msg::FileRead(path, Err(e)) => {
                self.tabs.list.retain(|t| t != path.as_str());
                if self.tabs.active.as_deref() == Some(path.as_str()) {
                    self.tabs.active = self.tabs.list.last().cloned();
                }
                if let Some((tabs, active)) = &mut self.tabs.restoring {
                    tabs.retain(|t| t != path.as_str());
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
                self.saves.in_flight.remove(&path);
                let current = self
                    .tabs
                    .editors
                    .get(&path)
                    .map(|e| e.doc.text())
                    .unwrap_or_else(|| written.clone());
                match self.saves.buffers.finish_write(
                    &path,
                    &written,
                    &current,
                    result,
                    Instant::now(),
                    Self::autosave_ms(settings),
                ) {
                    WriteResult::Saved => {
                        if self
                            .saves
                            .save_error
                            .as_ref()
                            .is_some_and(|(p, _)| p == &path)
                        {
                            self.saves.save_error = None;
                            self.open_error = None;
                        }
                        self.after_save(backend, settings, &path);
                        self.move_comments(backend, &path, &written);
                        self.snapshot_after_save(backend);
                        self.refresh_git_status(backend);
                        if path.ends_with(".tex") || path.ends_with(".bib") {
                            // Reading the whole project after every pause in typing would be
                            // most of the work: once, a moment after the last save.
                            self.timers.analysis_due =
                                Some(Instant::now() + Duration::from_secs(2));
                        }
                        if path.ends_with(".tex") {
                            self.refresh_open_image_viewers_uses(backend);
                        }
                        self.record_disk_tex_snapshot(&path, &written);
                        if path == self.info.main {
                            self.analysis.detected =
                                crate::writing::spell::detect_language(&written);
                            // `% !TeX program` is re-read by `write_text` itself, on the worker
                            // that wrote the file; its `EngineChanged` event applies it here.
                        }
                        if self.saves.closing_after_save.contains(&path) {
                            if self.saves.buffers.is_dirty(&path) {
                                // Typed while it saved: once more, then it closes.
                                self.write(backend, &path, settings);
                            } else {
                                self.saves.closing_after_save.remove(&path);
                                self.drop_tab(backend, &path);
                            }
                        }
                    }
                    WriteResult::Conflict => {
                        self.conflict_deferred.remove(&path);
                        self.check_deleted_conflict(
                            backend,
                            crate::paths::FileKey::from(path.as_str()),
                        );
                        self.saves.save_error = None;
                        self.open_error = None;
                        self.saves.no_build.remove(&path);
                        self.saves.closing_after_save.remove(&path);
                    }
                    WriteResult::Error(e) => {
                        self.saves.no_build.remove(&path);
                        self.adding_package = None;
                        self.saves.closing_after_save.remove(&path);
                        self.notice(format!("{path} was not saved: {e}"), Tone::Error);
                        self.saves.save_error = Some((path.clone(), e.clone()));
                        self.open_error = Some(e);
                    }
                }
            }
            Msg::DiskText(path, result) => self.on_disk_text(backend, path, result),
            Msg::Analysis(seq, Ok(analysis)) if seq == self.timers.analysis_seq => {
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
                                    .panels
                                    .pending_goto
                                    .as_ref()
                                    .is_some_and(|p| p.3 == references)
                                {
                                    self.panels.pending_goto.take()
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
                                        self.panels.references_selected = 0;
                                        self.panels.references_focused = true;
                                        self.panels.references_scroll = true;
                                        if let Some((path, line, col, _)) = pending {
                                            self.panels.references_symbol =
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
                self.analysis.lookups.packages = p;
                self.analysis.lookups.generation += 1;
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
                    if path.to_str().is_some_and(|p| {
                        tree::is_viewer_file(p) || tree::kind(p) == tree::Kind::Image
                    }) {
                        crate::writing::images::invalidate_path(&self.info.root.join(path));
                        crate::writing::images::invalidate_path(path);
                    }
                }
                self.removed_outside(backend, &removed);
                for path in changed {
                    if path.to_str().is_some_and(|p| {
                        tree::is_viewer_file(p) || tree::kind(p) == tree::Kind::Image
                    }) {
                        crate::writing::images::invalidate_path(&self.info.root.join(&path));
                        crate::writing::images::invalidate_path(&path);
                    }
                    let Some(rel) = lemmata_project::RelPath::parse(&path) else {
                        continue;
                    };
                    let key = crate::paths::FileKey::from_rel(rel);
                    if self.tabs.editors.contains_key(&key) {
                        let k = key.clone();
                        self.spawn(backend, move |shell| {
                            Msg::DiskText(k.clone(), shell.read_text_path(k.rel().as_path()))
                        });
                    } else if self.tabs.viewers.contains_key(&key) {
                        // A figure regenerated by a script, or a PDF exported again. The viewer
                        // read is still text-keyed, so a non-UTF-8 name shows an error, not a
                        // wrong picture.
                        self.read_viewer(backend, key.as_str());
                    }
                }
                // A build or a `git checkout` writes many files at once: analyze once, a moment
                // after the last event, like after a save.
                self.timers.analysis_due = Some(Instant::now() + Duration::from_secs(2));
            }
            other => return self.on_build_msg(backend, settings, other),
        }
        None
    }

    /// Files or folders deleted by another program: their tabs close quietly, without saving.
    /// A file with unsaved edits stays open as a conflict: keeping them writes it back.
    fn removed_outside(&mut self, backend: &Backend, removed: &[impl AsRef<Path>]) {
        if !self.close_gone(backend, removed, true) {
            return;
        }
        let text = if removed.len() == 1 {
            format!(
                "{} was removed outside Lemmata.",
                lemmata_env::fs::display_escaped(removed[0].as_ref())
            )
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
    pub(crate) fn close_gone(
        &mut self,
        backend: &Backend,
        removed: &[impl AsRef<Path>],
        keep_dirty: bool,
    ) -> bool {
        let in_removed = |p: &Path| {
            removed
                .iter()
                .any(|r| p == r.as_ref() || p.starts_with(r.as_ref()))
        };
        let kept: Vec<crate::paths::FileKey> = self
            .tabs
            .editors
            .keys()
            .filter(|p| {
                keep_dirty && in_removed(p.rel().as_path()) && self.saves.buffers.is_dirty(p)
            })
            .cloned()
            .collect();
        for p in &kept {
            self.saves.buffers.conflict(p);
            self.deleted_conflicts.insert(p.clone());
            self.conflict_deferred.remove(p.as_str());
        }
        let gone = |p: &Path| in_removed(p) && !kept.iter().any(|k| k.rel().as_path() == p);
        let mut restoring_removed = false;
        if let Some((tabs, active)) = &mut self.tabs.restoring {
            let before = tabs.len();
            tabs.retain(|t| !gone(t.rel().as_path()));
            if active.as_ref().is_some_and(|a| gone(a.rel().as_path())) {
                *active = tabs.last().cloned();
            }
            restoring_removed = tabs.len() != before;
        }
        let closing: Vec<crate::paths::FileKey> = self
            .tabs
            .editors
            .keys()
            .chain(self.tabs.viewers.keys())
            .chain(self.tabs.list.iter())
            .chain(self.tabs.pinned.iter())
            .filter(|p| gone(p.rel().as_path()))
            .cloned()
            .collect();
        if closing.is_empty() {
            if restoring_removed {
                self.finish_restore();
            }
            return !kept.is_empty() || restoring_removed;
        }
        for p in &closing {
            self.saves.buffers.forget(p);
            self.tabs.editors.remove(p);
            self.tabs.viewers.remove(p);
            self.tabs.pending_diff_banners.remove(p);
        }
        self.tabs.pinned.retain(|t| !gone(t.rel().as_path()));
        let was_active = self.tabs.active.clone();
        let at = self
            .tabs
            .list
            .iter()
            .position(|t| Some(t) == was_active.as_ref())
            .unwrap_or(0);
        let before = self.tabs.list[..at]
            .iter()
            .filter(|t| gone(t.rel().as_path()))
            .count();
        self.tabs.list.retain(|t| !gone(t.rel().as_path()));
        if was_active.as_ref().is_some_and(|a| gone(a.rel().as_path())) {
            self.tabs.active = None;
            let at = at - before;
            if let Some(next) = self
                .tabs
                .list
                .get(at.min(self.tabs.list.len().saturating_sub(1)))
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
}
