//! Full-screen PDF presentation state: the presentation itself, deferred speaker notes, and the
//! annotated-PDF export that follows it.

use super::*;

/// Presentation mode and its follow-up export.
#[derive(Default)]
pub struct Presenting {
    /// Presenting the PDF full screen.
    pub presentation: Option<crate::pdf::present::Presentation>,
    /// Deferred off-thread load of Beamer `\note{...}` / `% NOTE:` speaker notes (`BUG-163`).
    pub(super) pending_present_notes: bool,
    /// Prompt shown after ending a presentation when annotations/notes were created.
    pub post_present_export: Option<PostPresentExport>,
    /// Snapshot of PDF bytes & presenter store held while the native save dialog is open.
    pub(crate) pending_annotated_export:
        Option<(std::sync::Arc<Vec<u8>>, crate::pdf::present::PresenterStore)>,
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
                self.presenting.presentation = Some(pres);
                self.presenting.pending_present_notes = true;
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
        if self.presenting.pending_present_notes {
            self.load_present_notes(backend);
        }
    }

    /// Starts presentation mode directly with the Presenter Console window open (`WF-8`).
    pub(super) fn present_with_console(&mut self, ctx: &egui::Context, backend: &Backend) {
        self.present_mode(ctx, true);
        if self.presenting.pending_present_notes {
            self.load_present_notes(backend);
        }
    }

    /// Reads `\note{...}` / `% NOTE:` speaker notes across `\input`/`\include` children off the
    /// UI thread (`BUG-163`) and merges them into the active presentation.
    pub(super) fn load_present_notes(&mut self, backend: &Backend) {
        self.presenting.pending_present_notes = false;
        if self.presenting.presentation.is_none() {
            return;
        }
        let root = self.info.root.clone();
        let trusted = self.trusted;
        let main_rel = self.info.main.clone();
        let outdir = self.info.config.outdir.clone();
        let open_editors: HashMap<String, String> = self
            .tabs
            .editors
            .iter()
            .filter(|(k, _)| tree::is_tex(k))
            .map(|(k, e)| (k.as_str().to_owned(), e.doc.text()))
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
                if let Some(pres) = &mut ws.presenting.presentation {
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
                ws.presenting.pending_annotated_export = Some((bytes, store));
                b.save(ws.project, what, name);
            },
        );
    }

    pub(super) fn post_present_export_dialog(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
    ) {
        let Some(mut state) = self.presenting.post_present_export.take() else {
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
            self.presenting.pending_annotated_export = Some((state.bytes, state.store));
            let what = crate::backend::Save::AnnotatedPdf { include_notes };
            let name = if include_notes {
                format!("{}-annotated-notes.pdf", self.info.name)
            } else {
                format!("{}-annotated.pdf", self.info.name)
            };
            backend.save(self.project, what, name);
        } else if !r.closed && !dismiss {
            self.presenting.post_present_export = Some(state);
        }
    }
}
