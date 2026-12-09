//! Unified `Export for arXiv…` preflight modal and its job (`OV-6`).

use super::*;

impl Workspace {
    // ── OV-6: Unified `Export for arXiv…` preflight modal ────────────────────

    /// Opens the unified `Export for arXiv…` preflight modal and runs `shell.preflight_arxiv()`
    /// off the UI thread (`OV-6`).
    pub fn open_arxiv_export(&mut self, backend: &Backend, flatten: bool) {
        self.timers.arxiv_preflight_seq += 1;
        let seq = self.timers.arxiv_preflight_seq;
        let include_readme = lemmata_project::export::should_include_readme_from_tree(
            self.info.config.engine,
            &self.info.tree,
        );
        self.overlays.arxiv_preflight = Some(ArxivPreflight {
            report: None,
            flatten,
            include_readme,
            include_readme_touched: false,
            files_open: false,
            seq,
        });
        self.spawn_arxiv_preflight_job(backend, seq);
    }

    pub(super) fn refresh_arxiv_preflight(&mut self, backend: &Backend) {
        self.timers.arxiv_preflight_seq += 1;
        let seq = self.timers.arxiv_preflight_seq;
        if let Some(p) = &mut self.overlays.arxiv_preflight {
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
                if let Some(p) = &mut ws.overlays.arxiv_preflight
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
        let Some(mut state) = self.overlays.arxiv_preflight.take() else {
            return;
        };
        let draft_active = self.info.config.draft;
        let include_only = self.info.config.include_only.clone();
        let chapters = self.main_included_chapters();
        let live_includeonly = self.main_has_live_includeonly();
        let live_open_comments = self
            .panels
            .comments
            .threads
            .iter()
            .filter(|t| !t.resolved)
            .count();
        let build_errors = self.build.errors();
        let build_failed = self.build.failed();
        let building = self.build.building;
        let build_succeeded = self
            .build
            .outcome
            .as_ref()
            .is_some_and(|o| o.status == lemmata_tex::Status::Success);
        let has_pdf = self.pane.has_pdf();
        let has_unsaved = !self.saves.buffers.unsaved().is_empty();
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
            self.overlays.arxiv_preflight = Some(state);
        } else if include_all {
            self.clear_include_only(backend, settings);
            self.overlays.arxiv_preflight = Some(state);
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
            self.overlays.arxiv_preflight = Some(state);
        }
    }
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
