//! Building and the PDF (the runBuild part of App.svelte): builds after saves or on request,
//! stopping, clearing the cache, the logs, SyncTeX both ways, exports and the library thumbnail.

use super::{Notice, NoticeAction, Tone, Workspace};
use crate::backend::{Backend, Msg, Save};
use crate::pdf::pane::{self, Action as PaneAction};
use crate::store::Settings;
use lemmata_log::{Diagnostic, Kind, Severity};
use lemmata_tex::{Outcome, Status};
use std::time::{Duration, Instant};

/// The PDF's lines come from the last build: a file with unsaved changes may be off by some lines.
const UNBUILT_EDITS: &str =
    "This file has changes that aren't built yet, so the position may be a few lines off.";

/// Whether a SyncTeX hit is a file of the project the user can edit: not one the build wrote
/// (the contents list, the bibliography) and not one outside it.
fn is_editable_source(path: &str, inside_project: bool, outdir: &str) -> bool {
    inside_project && !std::path::Path::new(path).starts_with(outdir.trim_start_matches("./"))
}

/// Automatic builds wait this long after the last autosave, so a build isn't started and
/// cancelled again while typing.
const AUTO_COMPILE_DELAY: Duration = Duration::from_millis(1500);

/// An export waiting for the build with this number.
type Pending<T> = Option<(u64, T)>;

#[derive(Default)]
pub struct BuildState {
    pub building: bool,
    /// Bumped by every build and Stop; a result for an older one is dropped.
    pub seq: u64,
    pub outcome: Option<Outcome>,
    pub finished_at: Option<std::time::SystemTime>,
    pub diagnostics: Vec<Diagnostic>,
    /// Bumped whenever `diagnostics` is replaced, so editors show the new ones.
    pub diag_gen: u64,
    problem: Option<(String, usize, String)>,
    pub(crate) problem_focus: Option<String>,
    /// Show the raw TeX log inside the PDF card instead of the rendered PDF.
    pub raw_log_open: bool,
    /// One-shot signal to open the Problems sidebar panel after a failed build.
    pub want_problems: bool,
    /// What the engine says it is doing (Tectonic fetching packages).
    pub note: Option<String>,
    /// A build waits until then; `force` with it.
    pub deadline: Option<(Instant, bool)>,
    told_no_tex: bool,
    last_thumbnail: Option<Instant>,
    /// Build once the project's settings come back from lemmata.toml.
    pub after_config: bool,
    /// An arXiv export waits for this build (and whether it flattens).
    arxiv: Option<(u64, bool)>,
    pub(crate) export_check: Option<Save>,
    pub(crate) export: Option<(u64, Save)>,
    /// Closed files' text for the excerpts under errors, read once per build (`diag_gen`), not
    /// on every frame.
    sources: std::cell::RefCell<(u64, std::collections::HashMap<String, Option<String>>)>,
}

impl BuildState {
    /// The exports waiting for build `seq`. When a newer build is running in its place, they wait
    /// for that one; after a Stop they are dropped.
    fn take_waiting(&mut self, seq: u64) -> (Pending<bool>, Pending<Save>) {
        let arxiv = self.arxiv.filter(|(s, _)| *s == seq);
        let export = self.export.filter(|(s, _)| *s == seq);
        let newer = self.building.then_some(self.seq);
        if let Some((_, f)) = arxiv {
            self.arxiv = newer.map(|s| (s, f));
        }
        if let Some((_, w)) = export {
            self.export = newer.map(|s| (s, w));
        }
        if seq == self.seq {
            (arxiv, export)
        } else {
            (None, None)
        }
    }

    pub fn errors(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }
    pub fn warnings(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }
    /// The last build ended without writing a PDF.
    pub fn failed(&self) -> bool {
        self.outcome
            .as_ref()
            .is_some_and(|o| o.status != Status::Success && o.pdf.is_none())
    }

    pub(super) fn remap(&mut self, from: &str, to: &str) {
        if let Some((f, _, _)) = &mut self.problem {
            *f = super::files::remap(f, from, to);
        }
        if let Some(f) = &mut self.problem_focus {
            *f = super::files::remap(f, from, to);
        }
    }

    /// Lines `from..=to` (1-based, inclusive) of `file` as read for the current diagnostic
    /// generation. Cached per `diag_gen` so closed files aren't re-read on every frame.
    pub(crate) fn source_excerpt(
        &self,
        root: &std::path::Path,
        file: &str,
        from: usize,
        to: usize,
    ) -> Vec<String> {
        if from == 0 || to < from {
            return Vec::new();
        }
        // The file as the build read it, not the editor: lines typed since shift the excerpt.
        let mut cache = self.sources.borrow_mut();
        if cache.0 != self.diag_gen {
            *cache = (self.diag_gen, Default::default());
        }
        let text = cache
            .1
            .entry(file.to_owned())
            .or_insert_with(|| lemmata_env::fs::read_text(root.join(file)).ok());
        let start = from.saturating_sub(1);
        let count = to.saturating_sub(from).saturating_add(1);
        text.as_deref().map_or(Vec::new(), |t| {
            t.split('\n')
                .skip(start)
                .take(count)
                .map(|l| l.trim_end_matches('\r').to_owned())
                .collect()
        })
    }
}

impl Workspace {
    /// The last build's problems in `path`, for its editor: 1-based line, optional 0-based char
    /// column range, severity, and message with hint. texlab's live diagnostics join them unless
    /// an equal-or-higher-severity build diagnostic already covers the same line or message.
    pub fn problems_of(&self, path: &str) -> Vec<crate::editor::view::ProblemItem> {
        use crate::editor::view::Severity as S;
        let mut list: Vec<crate::editor::view::ProblemItem> = self
            .build
            .diagnostics
            .iter()
            .filter(|d| d.file.as_deref().map(|f| f.strip_prefix("./").unwrap_or(f)) == Some(path))
            .filter_map(|d| {
                let line = d.line? as usize;
                let sev = match d.severity {
                    Severity::Error => S::Error,
                    Severity::Warning => S::Warning,
                    Severity::Info => S::Info,
                };
                let msg = match &d.hint {
                    Some(h) => format!("{}\n{h}", d.message),
                    None => d.message.clone(),
                };
                Some((line, None, sev, msg))
            })
            .collect();
        let build_len = list.len();
        let ed_ref = self.editors.get(path);
        for d in self.lsp.diagnostics.get(path).into_iter().flatten() {
            let sev = match d.severity {
                crate::lsp::Severity::Error => S::Error,
                crate::lsp::Severity::Warning => S::Warning,
                crate::lsp::Severity::Info => S::Info,
            };
            // Never let a build Warning/Info hide a live texlab Error on the same line;
            // skip only if the build already reported an equal-or-more-severe diagnostic on that line
            // or the exact same message.
            let build_worst = list[..build_len]
                .iter()
                .filter(|b| b.0 == d.line)
                .map(|b| b.2 as u8)
                .min();
            let masked_by_build = build_worst.is_some_and(|w| w <= sev as u8)
                || list[..build_len]
                    .iter()
                    .any(|b| b.0 == d.line && b.3.starts_with(&d.message));
            if !masked_by_build {
                let cols = match (d.start_col, d.end_col) {
                    (Some(a), Some(b)) if b > a => {
                        if let Some(ed) = ed_ref
                            && d.line >= 1
                            && d.line <= ed.doc.line_count()
                        {
                            let line_text = ed.doc.line(d.line - 1);
                            Some((
                                crate::lsp::utf16_to_char(&line_text, a),
                                crate::lsp::utf16_to_char(&line_text, b),
                            ))
                        } else {
                            Some((a, b))
                        }
                    }
                    _ => None,
                };
                list.push((d.line, cols, sev, d.message.clone()));
            }
        }
        list
    }

    /// Build diagnostics combined with non-masked live texlab diagnostics for the Problems panel.
    fn all_panel_diagnostics(&self) -> Vec<Diagnostic> {
        let mut out = self.build.diagnostics.clone();
        let mut lsp_paths: Vec<&String> = self.lsp.diagnostics.keys().collect();
        lsp_paths.sort();
        for path in lsp_paths {
            let Some(list) = self.lsp.diagnostics.get(path) else {
                continue;
            };
            for d in list {
                let sev = match d.severity {
                    crate::lsp::Severity::Error => Severity::Error,
                    crate::lsp::Severity::Warning => Severity::Warning,
                    crate::lsp::Severity::Info => Severity::Info,
                };
                let sev_rank = |s: Severity| match s {
                    Severity::Error => 0u8,
                    Severity::Warning => 1,
                    Severity::Info => 2,
                };
                let masked = self.build.diagnostics.iter().any(|b| {
                    b.file.as_deref().map(|f| f.strip_prefix("./").unwrap_or(f))
                        == Some(path.as_str())
                        && b.line == Some(d.line as u32)
                        && (sev_rank(b.severity) <= sev_rank(sev) || b.message == d.message)
                });
                if !masked {
                    let msg = if let (Some(a), Some(b), Some(ed)) =
                        (d.start_col, d.end_col, self.editors.get(path))
                        && b > a
                        && d.line >= 1
                        && d.line <= ed.doc.line_count()
                    {
                        let line_text = ed.doc.line(d.line - 1);
                        let ca = crate::lsp::utf16_to_char(&line_text, a);
                        let cb = crate::lsp::utf16_to_char(&line_text, b);
                        let tok: String = line_text
                            .chars()
                            .skip(ca)
                            .take(cb.saturating_sub(ca))
                            .collect();
                        let tok = tok.trim();
                        if !tok.is_empty() && tok.len() <= 40 && !d.message.contains(tok) {
                            format!("{} ({tok})", d.message)
                        } else {
                            d.message.clone()
                        }
                    } else {
                        d.message.clone()
                    };
                    let dup = out.iter().any(|existing| {
                        existing
                            .file
                            .as_deref()
                            .map(|f| f.strip_prefix("./").unwrap_or(f))
                            == Some(path.as_str())
                            && existing.line == Some(d.line as u32)
                            && existing.severity == sev
                            && existing.message == msg
                    });
                    if !dup {
                        out.push(Diagnostic {
                            severity: sev,
                            kind: Kind::Other,
                            file: Some(path.clone()),
                            line: Some(d.line as u32),
                            message: msg,
                            hint: Some("Live check (texlab)".into()),
                            fix: None,
                        });
                    }
                }
            }
        }
        out
    }

    pub fn next_build_problem(&mut self, backend: &Backend, direction: i8) {
        let mut problems: Vec<(String, usize, String)> = self
            .build
            .diagnostics
            .iter()
            .filter_map(|d| {
                Some((
                    d.file
                        .as_deref()?
                        .strip_prefix("./")
                        .unwrap_or(d.file.as_deref()?)
                        .into(),
                    d.line? as usize,
                    d.message.clone(),
                ))
            })
            .collect();
        problems.sort();
        problems.dedup();
        if problems.is_empty() {
            return;
        }
        let file = self.active.clone().unwrap_or_default();
        let line = self.editors.get(&file).map_or(1, |ed| ed.cursor_line());
        let position = self
            .build
            .problem
            .as_ref()
            .filter(|(f, l, _)| *f == file && *l == line)
            .cloned()
            .unwrap_or((file, line, String::new()));
        let picked = if direction > 0 {
            problems
                .iter()
                .find(|p| **p > position)
                .or(problems.first())
        } else {
            problems
                .iter()
                .rev()
                .find(|p| **p < position)
                .or(problems.last())
        };
        let Some((file, line, message)) = picked.cloned() else {
            return;
        };
        let n = problems
            .iter()
            .position(|p| p == &(file.clone(), line, message.clone()))
            .unwrap()
            + 1;
        self.build.problem = Some((file.clone(), line, message));
        self.build.problem_focus = Some(file.clone());
        self.goto(backend, &file, line);
        self.notices.retain(|n| !n.text.starts_with("Problem "));
        self.notice(
            format!("Problem {n} of {}: {file}:{line}", problems.len()),
            Tone::Info,
        );
    }

    /// Builds once the saves under way are done: now, or after the autosave delay.
    pub fn build_soon(&mut self, auto: bool, force: bool) {
        let at = Instant::now()
            + if auto {
                AUTO_COMPILE_DELAY
            } else {
                Duration::ZERO
            };
        let force = force || self.build.deadline.is_some_and(|(_, f)| f);
        self.build.deadline = Some((at, force));
    }

    /// Recompile: everything saved, then built even if nothing changed.
    pub fn recompile(&mut self, backend: &Backend, settings: &Settings) {
        self.after_saving(backend, settings, |ws, _| ws.build_soon(false, true));
    }

    /// Saves without the build a save would start.
    pub fn save_all_quietly(&mut self, backend: &Backend, settings: &Settings) {
        for p in self.buffers.unsaved() {
            self.no_build.insert(p.clone());
            self.write(backend, &p, settings);
        }
    }

    /// Runs `then` only when every edit is safely on disk.
    pub fn after_saving(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        then: impl FnOnce(&mut Workspace, &Backend) + 'static,
    ) {
        self.save_all_quietly(backend, settings);
        self.after_writes.push(Box::new(move |ws, b| {
            let left = ws.buffers.unsaved();
            if left.is_empty() {
                then(ws, b);
                return;
            }
            ws.build.export_check = None;
            ws.history.busy = None;
            ws.git.busy = None;
            if let Some(d) = &mut ws.project_settings {
                d.busy = false;
            }
            if let Some(d) = &mut ws.rename {
                d.busy = false;
            }
            if let Some(c) = &mut ws.cite {
                c.adding = false;
                c.adding_doi.clear();
            }
            if let Some(m) = &mut ws.bib_manager {
                m.loading = false;
                m.busy = false;
            }
            if let Some(f) = &mut ws.files.dialog {
                f.set_busy(false);
            }
            ws.notice(
                format!(
                    "{} could not be saved, so nothing else was changed.",
                    left.join(", ")
                ),
                Tone::Error,
            );
        }));
    }

    pub fn run_build(&mut self, backend: &Backend, force: bool) {
        self.build.deadline = None;
        if !self.tex_ready {
            // Still being looked for: the build starts when TeX is found.
            if self.tex_known && !self.build.told_no_tex {
                self.build.told_no_tex = true;
                self.push_notice(Notice::new(
                    "TeX isn't installed yet, so nothing is compiled. Your edits are saved as usual.",
                    Tone::Info,
                ));
            }
            return;
        }
        self.build.seq += 1;
        self.build.building = true;
        self.build.note = None;
        let seq = self.build.seq;
        // Whether the project may run programs is the shell's to know (`Shell::open_project`).
        self.spawn_async(backend, move |shell| async move {
            Msg::Built(seq, shell.build(force).await)
        });
    }

    pub fn stop_build(&mut self, backend: &Backend) {
        self.build.seq += 1;
        self.build.building = false;
        self.build.deadline = None;
        self.spawn(backend, |shell| {
            shell.stop_build();
            Msg::Done(Ok(()))
        });
    }

    pub fn clean(&mut self, backend: &Backend) {
        self.spawn(backend, |shell| Msg::Cleaned(shell.clean_build()));
    }

    /// Builds that were waiting for their time, and the thumbnail when it's drawn.
    pub fn poll_build(&mut self, ctx: &eframe::egui::Context, backend: &Backend) {
        if let Some((at, force)) = self.build.deadline {
            let now = Instant::now();
            if now >= at && !self.writing() {
                self.run_build(backend, force);
            } else {
                ctx.request_repaint_after(
                    at.saturating_duration_since(now)
                        .max(Duration::from_millis(30)),
                );
            }
        }
        if let Some(png) = self.pane.view.png.take() {
            let root = self.root.clone();
            self.spawn(backend, move |shell| {
                Msg::Done(shell.save_thumbnail(&root, &png))
            });
        }
    }

    /// Show this line in the PDF (Ctrl+J, "Go to PDF").
    pub fn sync_forward(&mut self, backend: &Backend) {
        let Some(path) = self.active.clone() else {
            return;
        };
        let Some(line) = self.editors.get(&path).map(|e| e.cursor_line()) else {
            return;
        };
        if self.buffers.is_dirty(&path) {
            self.notice(UNBUILT_EDITS, Tone::Info);
        }
        self.spawn(backend, move |shell| {
            Msg::Synced(shell.synctex_forward(path, line as u32, 0))
        });
    }

    fn export_name(&self, what: Save) -> String {
        let name = &self.info.name;
        match what {
            Save::Pdf => format!("{name}.pdf"),
            Save::AnnotatedPdf {
                include_notes: true,
            } => format!("{name}-annotated-notes.pdf"),
            Save::AnnotatedPdf {
                include_notes: false,
            } => format!("{name}-annotated.pdf"),
            Save::Zip => format!("{name}.zip"),
            Save::Arxiv { .. } => format!("{name}-arxiv.zip"),
        }
    }

    fn offer_stale_export(&mut self, what: Save) {
        let n = Notice::new(
            "The PDF is out of date: your latest edits aren't built yet.",
            Tone::Info,
        )
        .action(NoticeAction::BuildExport(what));
        self.push_notice(if self.pane.has_pdf() {
            n.also(NoticeAction::ExportOlder(what))
        } else {
            n
        });
    }

    pub fn export(&mut self, backend: &Backend, settings: &Settings, what: Save) {
        if let Save::Arxiv { flatten } = what {
            if !self.tex_ready {
                self.notice(
                    "TeX isn't installed, so the document can't be built for arXiv export.",
                    Tone::Info,
                );
                return;
            }
            if self.build.arxiv.is_some() {
                return;
            }
            // arXiv compiles the upload itself; a document that fails here fails there too.
            self.after_saving(backend, settings, move |ws, _| {
                ws.build_soon(false, false);
                ws.build.arxiv = Some((ws.build.seq + 1, flatten));
            });
            return;
        }
        if self.build.export_check == Some(what)
            || self
                .build
                .export
                .is_some_and(|(_, pending)| pending == what)
        {
            return;
        }
        self.build.export_check = Some(what);
        self.after_saving(backend, settings, move |_ws, b| {
            Self::job(
                b,
                |shell| shell.pdf_is_current(),
                move |ws, b, current| {
                    ws.build.export_check = None;
                    match current {
                        Ok(true) => b.save(ws.project, what, ws.export_name(what)),
                        Ok(false) => ws.offer_stale_export(what),
                        Err(e) => ws.notice(e, Tone::Error),
                    }
                },
            );
        });
    }

    /// The Problems panel in the left sidebar.
    pub fn problems_sidebar(
        &mut self,
        ui: &mut eframe::egui::Ui,
        p: &crate::theme::Palette,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        let combined_diags = self.all_panel_diagnostics();
        let root = &self.info.root;
        let build = &self.build;
        let source = |f: &str, from: usize, to: usize| build.source_excerpt(root, f, from, to);
        let b = pane::Build {
            diagnostics: &combined_diags,
            building: build.building,
            note: build.note.as_deref(),
            failed: build.failed(),
            status: build.outcome.as_ref().map(|o| o.status),
            id: build.seq,
            problems_open: true,
            raw_log_open: build.raw_log_open,
            source: &source,
        };
        let actions = self.pane.problems.show_sidebar(ui, p, &b);
        self.handle_pane_actions(ui.ctx(), actions, backend, settings)
    }

    /// The PDF pane, and what its buttons ask for.
    pub fn pdf_pane(
        &mut self,
        ui: &mut eframe::egui::Ui,
        p: &crate::theme::Palette,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        self.pane.view.dark = settings.pdf_dark && p.dark;
        self.pane.view.layout = crate::pdf::view::Layout::from_setting(&settings.pdf_layout);
        let combined_diags = self.all_panel_diagnostics();
        let problems_open = settings.sidebar_open
            && !self.focus_mode
            && self.side_panel == super::panels::SidePanel::Problems;
        let root = &self.info.root;
        let build = &self.build;
        let source = |f: &str, from: usize, to: usize| build.source_excerpt(root, f, from, to);
        let b = pane::Build {
            diagnostics: &combined_diags,
            building: build.building,
            note: build.note.as_deref(),
            failed: build.failed(),
            status: build.outcome.as_ref().map(|o| o.status),
            id: build.diag_gen,
            problems_open,
            raw_log_open: build.raw_log_open,
            source: &source,
        };
        self.pane.allow_shortcuts =
            !self.modal_open() && !self.app_modal_open && self.menu.is_none();
        let actions = self.pane.show(ui, p, &b);
        self.handle_pane_actions(ui.ctx(), actions, backend, settings)
    }

    fn handle_pane_actions(
        &mut self,
        ctx: &eframe::egui::Context,
        actions: Vec<PaneAction>,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        let mut settings_changed = false;
        for a in actions {
            match a {
                PaneAction::Problems => {
                    if self.toggle_side(super::panels::SidePanel::Problems, backend, settings) {
                        settings_changed = true;
                    }
                }
                PaneAction::OpenProblems => {
                    self.open_side(super::panels::SidePanel::Problems, backend, settings);
                    settings_changed = true;
                }
                PaneAction::RawLog(open) => {
                    self.build.raw_log_open = open;
                    if open {
                        self.history.clear_viewer();
                        if settings.layout == "editor" {
                            settings.layout = "split".into();
                            settings_changed = true;
                        }
                    } else if !self.pane.has_pdf() {
                        let seq = self.build.seq;
                        self.spawn(backend, move |shell| Msg::Pdf {
                            seq,
                            result: shell.read_pdf(),
                        });
                    }
                }
                PaneAction::SourceClick(page, x, y) => {
                    self.spawn(backend, move |shell| {
                        Msg::SourceHit(shell.synctex_backward(page as u32, x as f64, y as f64))
                    });
                }
                PaneAction::OpenUrl(url) => {
                    self.spawn(backend, move |shell| Msg::Done(shell.open_url(url)));
                }
                PaneAction::Goto(file, line) => self.goto(backend, &file, line),
                PaneAction::AddPackage(pkg) => self.add_package(backend, settings, pkg),
                PaneAction::Export => self.export(backend, settings, Save::Pdf),
                PaneAction::OpenExternally => {
                    self.spawn(backend, |shell| Msg::Done(shell.open_pdf_externally()));
                }
                PaneAction::Present => self.present(ctx),
                PaneAction::Layout(l) => {
                    settings.pdf_layout = l.into();
                    settings_changed = true;
                }
                PaneAction::ReadLog => {
                    let id = self.build.diag_gen;
                    self.spawn(backend, move |shell| Msg::Log(id, shell.read_log()));
                }
                PaneAction::InstallTool(tool) => {
                    self.spawn(backend, move |shell| {
                        Msg::Done(
                            shell.open_install_terminal(lemmata_shell::InstallRequest::Tool(tool)),
                        )
                    });
                }
                PaneAction::OpenTerminal(file) => {
                    self.spawn(backend, move |shell| {
                        Msg::Done(
                            shell.open_install_terminal(lemmata_shell::InstallRequest::Package {
                                file,
                            }),
                        )
                    });
                }
            }
        }
        settings_changed
    }

    fn add_package(&mut self, backend: &Backend, settings: &Settings, pkg: String) {
        // The main file is saved first, so the package goes into what the user sees.
        let main = self.info.main.clone();
        if self.buffers.is_dirty(&main) {
            self.no_build.insert(main.clone());
            self.write(backend, &main, settings);
            self.adding_package = Some(pkg);
        } else {
            self.spawn(backend, move |shell| {
                Msg::PackageAdded(shell.add_package(pkg))
            });
        }
    }

    /// A file was saved: the build it asks for, and a package waiting for the main file.
    pub fn after_save(&mut self, backend: &Backend, settings: &Settings, path: &str) {
        let quiet = self.no_build.remove(path);
        let auto = self.auto_writes.remove(path);
        if settings.auto_compile && !quiet {
            self.build_soon(auto, false);
        }
        if *path == self.info.main
            && let Some(pkg) = self.adding_package.take()
        {
            self.spawn(backend, move |shell| {
                Msg::PackageAdded(shell.add_package(pkg))
            });
        }
    }

    /// A build's, the PDF's or an export's message; others are handed back.
    pub fn on_build_msg(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        msg: Msg,
    ) -> Option<Msg> {
        match msg {
            Msg::Built(seq, result) => {
                if seq == self.build.seq {
                    self.build.building = false;
                }
                let (arxiv, export) = self.build.take_waiting(seq);
                if seq != self.build.seq {
                    return None;
                }
                match result {
                    Ok(o) if o.status == Status::Cancelled => {
                        if let Some((_, what)) = export {
                            self.offer_stale_export(what);
                        }
                    }
                    Ok(o) => {
                        self.build.diagnostics = o.diagnostics.clone();
                        self.build.diag_gen += 1;
                        self.build.finished_at = Some(std::time::SystemTime::now());
                        // A failed build with no PDF opens Problems in the left sidebar.
                        if matches!(o.status, Status::Failed | Status::Timeout) && o.pdf.is_none() && self.build.errors() > 0 {
                            self.build.want_problems = true;
                        }
                        let wrote = o.pdf.is_some();
                        let ok = o.status == Status::Success;
                        self.build.outcome = Some(o);
                        if wrote {
                            self.spawn(backend, move |shell| Msg::Pdf {
                                seq,
                                result: shell.read_pdf(),
                            });
                            // The library thumbnail, at most every two minutes.
                            if self.build.last_thumbnail.is_none_or(|t| t.elapsed() >= Duration::from_secs(120)) {
                                self.build.last_thumbnail = Some(Instant::now());
                                self.pane.view.request_png();
                            }
                        } else if !self.pane.has_pdf() {
                            // No new PDF (up to date, or it failed), but an older one may exist.
                            self.spawn(backend, move |shell| Msg::Pdf {
                                seq,
                                result: shell.read_pdf(),
                            });
                        }
                        if let Some((_, flatten)) = arxiv {
                            if ok {
                                backend.save(self.project, Save::Arxiv { flatten }, format!("{}-arxiv.zip", self.info.name));
                            } else {
                                self.push_notice(Notice::new(
                                    "The document doesn't build without errors, so arXiv would likely reject it. Fix the errors in Logs first.",
                                    Tone::Info,
                                ).action(NoticeAction::ArxivAnyway(flatten)));
                            }
                        }
                        if let Some((_, what)) = export {
                            if ok {
                                backend.save(self.project, what, self.export_name(what));
                            } else if wrote {
                                // Built from the latest edits, with errors left: nothing is out of date.
                                let n = self.build.errors();
                                self.push_notice(
                                    Notice::new(
                                        format!("The PDF has {n} error{}, but it includes your latest edits.", if n == 1 { "" } else { "s" }),
                                        Tone::Info,
                                    )
                                    .action(NoticeAction::ExportAnyway(what)),
                                );
                            } else {
                                self.offer_stale_export(what);
                            }
                        }
                    }
                    Err(e) => {
                        self.build.outcome = None;
                        self.build.diagnostics = vec![Diagnostic {
                            severity: Severity::Error,
                            kind: Kind::Other,
                            file: None,
                            line: None,
                            message: e,
                            hint: None,
                            fix: None,
                        }];
                        self.build.diag_gen += 1;
                        self.build.want_problems = true;
                        if let Some((_, what)) = export {
                            self.offer_stale_export(what);
                        }
                    }
                }
            }
            Msg::Pdf {
                seq,
                result: Ok(bytes),
            } if seq == self.build.seq => self.pane.view.load(bytes),
            // No PDF has been built yet, or an older read answered late.
            Msg::Pdf { .. } => {}
            Msg::Synced(Ok(boxes)) => {
                if let Some(b) = boxes.first() {
                    self.build.raw_log_open = false;
                    self.history.clear_viewer();
                    let ctx = backend.ctx().clone();
                    self.pane.view.show_box(&ctx, b.page as usize, b.h as f32, b.v as f32, b.width as f32, b.height as f32);
                } else {
                    self.notice(
                        "No PDF position matches this line. Position data is written when a build finishes; compile the document and try again.",
                        Tone::Info,
                    );
                }
            }
            Msg::Synced(Err(e)) => self.notice(
                format!("Couldn't jump to the PDF: {e}. Position data is written when a build finishes."),
                Tone::Info,
            ),
            Msg::SourceHit(Ok(Some(hit))) => {
                if !is_editable_source(&hit.path, hit.inside_project, &self.info.config.outdir) {
                    self.notice("That text comes from a generated or system file, not from your project.", Tone::Info);
                } else {
                    if self.buffers.is_dirty(&hit.path) {
                        self.notice(UNBUILT_EDITS, Tone::Info);
                    }
                    self.goto(backend, &hit.path, hit.line as usize);
                }
            }
            Msg::SourceHit(Ok(None)) => self.notice(
                "No source location matches this PDF position. Position data is written when a build finishes; compile and try again.",
                Tone::Info,
            ),
            Msg::SourceHit(Err(e)) => self.notice(format!("Couldn't jump to the source: {e}"), Tone::Info),
            Msg::Log(id, log) => self.pane.problems.set_log(id, log),
            Msg::Cleaned(Ok(n)) => {
                self.notice(if n > 0 { "Cleared the cached files." } else { "Nothing to clear." }, Tone::Ok);
                self.after_saving(backend, settings, |ws, _| ws.build_soon(false, false));
            }
            Msg::Cleaned(Err(e)) => self.notice(e, Tone::Error),
            Msg::SaveTo(project, _, None) if project == self.project => {
                self.pending_annotated_export = None;
            }
            Msg::SaveTo(project, Save::AnnotatedPdf { include_notes }, Some(dest))
                if project == self.project =>
            {
                let name = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let payload = self.pending_annotated_export.take().or_else(|| {
                    let bytes = self.pane.view.shown_bytes()?;
                    let store = crate::pdf::present::PresenterStore::load(
                        std::path::Path::new(&self.info.root),
                    );
                    Some((bytes, store))
                });
                let Some((bytes, store)) = payload else {
                    self.notice("There is no PDF to export.", Tone::Error);
                    return None;
                };
                if let Some(pres) = &mut self.presentation {
                    pres.set_status("Exporting annotated PDF…");
                }
                let what = Save::AnnotatedPdf { include_notes };
                self.spawn(backend, move |_shell| {
                    let res = crate::pdf::present::export_annotated_pdf(
                        &bytes,
                        &store.annotations,
                        &store.notes,
                        &store.whiteboards,
                        include_notes,
                        store.swap_notes_half,
                    )
                    .and_then(|pdf| {
                        std::fs::write(&dest, pdf).map_err(|e| format!("Could not save PDF: {e}"))
                    })
                    .map(|_| 1);
                    Msg::Exported(what, name.clone(), res)
                });
            }
            Msg::SaveTo(project, what, Some(dest)) if project == self.project => {
                let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dest = dest.to_string_lossy().into_owned();
                self.spawn(backend, move |shell| {
                    let r = match what {
                        Save::Pdf => shell.export_pdf(dest).map(|_| 1),
                        Save::AnnotatedPdf { .. } => unreachable!(),
                        Save::Zip => shell.export_zip(dest, true),
                        Save::Arxiv { flatten } => shell.export_arxiv(dest, true, Some(flatten)),
                    };
                    Msg::Exported(what, name.clone(), r)
                });
            }
            Msg::Exported(what, name, Ok(n)) => match what {
                Save::Pdf if self.info.config.draft => self.push_notice(
                    Notice::new(format!("Saved {name}, but it was built in Fast (draft) mode, so figures are empty boxes."), Tone::Info)
                        .action(NoticeAction::DraftOff),
                ),
                Save::Pdf => self.notice(format!("Saved {name}."), Tone::Info),
                Save::AnnotatedPdf { include_notes } => {
                    if let Some(pres) = &mut self.presentation {
                        pres.mark_exported();
                        pres.set_status(format!("Saved {name}"));
                    }
                    let kind = if include_notes {
                        "annotated slides with speaker notes"
                    } else {
                        "annotated slides"
                    };
                    self.notice(format!("Saved {kind} to {name}."), Tone::Ok);
                }
                Save::Zip => self.notice(format!("Saved {n} files, with the latest PDF, to {name}."), Tone::Ok),
                Save::Arxiv { flatten: true } => self.notice(format!("Exported {n} files with the sources merged into one .tex file and comments removed."), Tone::Info),
                Save::Arxiv { flatten: false } => self.notice(format!("Exported {n} files with comments removed, including the compiled bibliography."), Tone::Info),
            },
            Msg::Exported(Save::AnnotatedPdf { .. }, _, Err(e)) => {
                if let Some(pres) = &mut self.presentation {
                    pres.set_status(format!("Export failed: {e}"));
                }
                self.notice(e, Tone::Error);
            }
            Msg::Exported(_, _, Err(e)) => self.notice(e, Tone::Error),
            Msg::PackageAdded(Ok(())) => {
                // Read the main file again, with its new \usepackage; text typed meanwhile asks first.
                let main = self.info.main.clone();
                self.reload(backend, &main);
                self.run_build(backend, false);
            }
            Msg::PackageAdded(Err(e)) => self.open_error = Some(e),
            Msg::Event(lemmata_shell::Event::BuildProgress(note)) => self.build.note = Some(note),
            Msg::Event(lemmata_shell::Event::BuildStarted) => {}
            Msg::Done(Err(e)) => self.notice(e, Tone::Error),
            other => return Some(other),
        }
        None
    }

    /// Runs a toast's button.
    pub fn notice_action(&mut self, backend: &Backend, settings: &Settings, a: NoticeAction) {
        match a {
            NoticeAction::ArxivAnyway(flatten) => backend.save(
                self.project,
                Save::Arxiv { flatten },
                format!("{}-arxiv.zip", self.info.name),
            ),
            NoticeAction::BuildExport(what) => {
                if !self.tex_ready {
                    self.build.export = None;
                    self.build.deadline = None;
                    self.notice(
                        "TeX isn't installed, so the document can't be built before export.",
                        Tone::Info,
                    );
                    if self.pane.has_pdf() {
                        self.push_notice(
                            Notice::new(
                                "Export the older PDF without compiling your latest edits?",
                                Tone::Info,
                            )
                            .action(NoticeAction::ExportOlder(what)),
                        );
                    }
                } else if self.build.export.is_none() {
                    self.build.export = Some((self.build.seq + 1, what));
                    self.build_soon(false, false);
                }
            }
            NoticeAction::ExportOlder(what) | NoticeAction::ExportAnyway(what) => {
                backend.save(self.project, what, self.export_name(what))
            }
            NoticeAction::DraftOff => self.set_config(backend, settings, |c| c.draft = false),
            NoticeAction::LinkZotero => self.link_zotero(backend, settings),
            NoticeAction::UndoFiles => self.undo_files(backend, settings),
            NoticeAction::ProjectSettings => self.open_project_trust_settings(),
            NoticeAction::PasteAsText(path, from, table, text) => {
                if let Some(ed) = self.editors.get_mut(&path) {
                    let to = from.saturating_add(table.chars().count());
                    if to <= ed.doc.len() && ed.doc.slice(from, to) == table {
                        ed.replace_range(from, to, &text);
                        ed.refocus = true;
                        ed.mark_reported();
                        self.buffers
                            .edit(&path, Instant::now(), Self::autosave_ms(settings));
                    }
                }
            }
            NoticeAction::AddPackage(pkg) => self.add_package(backend, settings, pkg),
            NoticeAction::Download(code) => {
                self.notice(
                    format!(
                        "Downloading the {} dictionary…",
                        crate::writing::spell::label(&code)
                    ),
                    Tone::Info,
                );
                self.spawn_async(backend, move |shell| async move {
                    let r = shell.spell_download(code.clone()).await;
                    Msg::SpellDownloaded(code, r)
                });
            }
        }
    }

    /// Changes lemmata.toml without building (words, ignored rules).
    pub fn update_config(
        &mut self,
        backend: &Backend,
        change: impl FnOnce(&mut lemmata_project::Config),
    ) {
        let mut next = self.info.config.clone();
        change(&mut next);
        if next != self.info.config {
            self.info.config = next.clone();
            self.write_config(backend, next);
        }
    }

    /// Writes lemmata.toml one write at a time, the newest choice last: two quick changes can't
    /// land on disk in the wrong order, and an older write's answer can't undo the newer one.
    fn write_config(&mut self, backend: &Backend, next: lemmata_project::Config) {
        self.config_waiting = false;
        if self.config_writing {
            self.config_queued = Some(next);
            return;
        }
        self.config_writing = true;
        Workspace::job(
            backend,
            move |shell| shell.set_config(next),
            |ws, b, r| {
                ws.config_writing = false;
                match ws.config_queued.take() {
                    Some(newer) => ws.write_config(b, newer),
                    None => ws.on_info(b, r),
                }
            },
        );
    }

    /// Changes lemmata.toml, then saves everything and builds with the new settings.
    pub fn set_config(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        change: impl FnOnce(&mut lemmata_project::Config),
    ) {
        let mut next = self.info.config.clone();
        change(&mut next);
        if next == self.info.config {
            return;
        }
        self.info.config = next;
        self.config_waiting = true;
        self.build.after_config = true;
        // Write the latest `ws.info.config` once saves finish so intervening `update_config`
        // edits (e.g. adding a dictionary word) are never clobbered by a stale snapshot.
        self.after_saving(backend, settings, |ws, b| {
            let latest = ws.info.config.clone();
            ws.write_config(b, latest);
        });
    }

    /// Fails any writes still marked `in_flight` when no backend worker remains for this project
    /// generation, so `Quit::Saving` cannot deadlock (BUG-019).
    pub(crate) fn fail_stuck_writes(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        reason: &str,
    ) {
        let stuck: Vec<String> = self.in_flight.iter().cloned().collect();
        for path in stuck {
            let _ = self.on_msg(
                backend,
                settings,
                Msg::FileWritten {
                    project: self.project,
                    path,
                    written: String::new(),
                    result: Err(reason.to_owned()),
                },
            );
        }
    }

    /// Test helper mirroring `Workspace::write` except the spawned worker panics before returning
    /// `Msg::FileWritten`, exercising `BUG-019`'s panic-to-`FileWritten(Err)` recovery end to end.
    #[cfg(test)]
    pub(crate) fn write_panicking(&mut self, backend: &Backend, path: &str) {
        if self.in_flight.contains(path) {
            return;
        }
        if self.buffers.begin_write(path).is_none() {
            return;
        }
        self.in_flight.insert(path.into());
        backend.spawn_project_write(self.project, path.to_owned(), |_| {
            panic!("simulated write worker panic")
        });
    }

    /// Test helper simulating an orphaned `in_flight` entry whose worker vanished without ever
    /// calling `begin_write`, exercising `App::reconcile_stuck_writes`.
    #[cfg(test)]
    pub(crate) fn mark_orphaned_in_flight(&mut self, path: &str) {
        self.in_flight.insert(path.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_waits_for_the_build_that_replaced_its_build() {
        let mut b = BuildState {
            seq: 5,
            building: true,
            export: Some((4, Save::Pdf)),
            arxiv: Some((4, true)),
            ..Default::default()
        };
        // Build 4 ended after build 5 started: its exports move over, and nothing is reported yet.
        assert_eq!(b.take_waiting(4), (None, None));
        assert_eq!((b.export, b.arxiv), (Some((5, Save::Pdf)), Some((5, true))));
        // Build 5 itself finishing hands them out.
        b.building = false;
        assert_eq!(b.take_waiting(5), (Some((5, true)), Some((5, Save::Pdf))));
        assert!(b.export.is_none() && b.arxiv.is_none());
        // After a Stop nothing is waiting for a later build.
        let mut b = BuildState {
            seq: 6,
            export: Some((5, Save::Pdf)),
            ..Default::default()
        };
        assert_eq!(b.take_waiting(5), (None, None));
        assert!(b.export.is_none());
    }

    #[test]
    fn generated_and_outside_files_are_not_opened_from_the_pdf() {
        assert!(is_editable_source("chapters/a.tex", true, ".lemmata/build"));
        assert!(!is_editable_source(
            ".lemmata/build/main.toc",
            true,
            ".lemmata/build"
        ));
        assert!(!is_editable_source(
            "/usr/share/x.cls",
            false,
            ".lemmata/build"
        ));
        // "build" is the build folder, "builder.tex" is not in it.
        assert!(is_editable_source("builder.tex", true, "build"));
    }

    #[test]
    fn source_excerpt_handles_zero_inverted_and_huge_bounds_without_panicking() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("main.tex"), "one\r\ntwo\nthree\r\nfour").unwrap();
        let mut b = BuildState {
            diag_gen: 1,
            ..Default::default()
        };
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", 0, 0),
            Vec::<String>::new()
        );
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", 0, 3),
            Vec::<String>::new()
        );
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", 4, 2),
            Vec::<String>::new()
        );
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", 1, 1),
            vec!["one".to_owned()]
        );
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", 2, 3),
            vec!["two".to_owned(), "three".to_owned()]
        );
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", 1, usize::MAX),
            vec![
                "one".to_owned(),
                "two".to_owned(),
                "three".to_owned(),
                "four".to_owned()
            ]
        );
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", usize::MAX, usize::MAX),
            Vec::<String>::new()
        );
        assert_eq!(
            b.source_excerpt(tmp.path(), "missing.tex", 1, 3),
            Vec::<String>::new()
        );
        // Updating the file refreshes the excerpt once `diag_gen` advances.
        std::fs::write(tmp.path().join("main.tex"), "updated\nline").unwrap();
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", 1, 1),
            vec!["one".to_owned()],
            "cached within the same diag_gen"
        );
        b.diag_gen = 2;
        assert_eq!(
            b.source_excerpt(tmp.path(), "main.tex", 1, 1),
            vec!["updated".to_owned()]
        );
    }
}
