//! The per-frame editor screen: toolbar, sidebar, code column, PDF pane, dialogs and
//! the layout around them.

use super::*;

impl Workspace {
    /// A dialog is open over the workspace.
    pub fn modal_open(&self) -> bool {
        self.overlays.symbols.is_some()
            || self.overlays.cite.is_some()
            || self.overlays.bib_manager.is_some()
            || self.overlays.figure.is_some()
            || self.overlays.table.is_some()
            || self.overlays.rename.is_some()
            || self.files.dialog.is_some()
            || self.overlays.project_settings.is_some()
            || self.overlays.arxiv_preflight.is_some()
            || self.share.create.is_some()
            || self.overlays.palette.is_some()
            || self.presenting.presentation.is_some()
            || self.presenting.post_present_export.is_some()
            || self.overlays.words.is_some()
            || self.overlays.shortcut_sheet.is_some()
            || self.panels.history.label.is_some()
            || self
                .panels
                .search
                .as_ref()
                .is_some_and(|s| s.confirm_replace.is_some())
            || self
                .saves
                .buffers
                .conflicts
                .iter()
                .any(|c| !self.conflict_deferred.contains(c))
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
            // The template dialog and `save_as_template` are still text-keyed (a UTF-8
            // boundary, F10 audit): show the root lossily here rather than pretend it's exact.
            action = Some(Action::SaveTemplate(
                self.root.to_string_lossy().into_owned(),
            ));
        }
        if let Some(path) = self.nav.pending_switch_project.take() {
            action = Some(Action::SwitchProject(path));
        }
        self.sync_nav_history_edits();
        self.indent = Indent::from_setting(&settings.indent);
        self.apply_language(backend, settings);
        self.maybe_auto_sync_zotero(backend, settings);
        if self
            .overlays
            .project_settings
            .as_ref()
            .is_some_and(|ps| ps.chapters_pending)
        {
            self.load_project_settings_chapters(backend);
        }
        if self.presenting.pending_present_notes {
            self.load_present_notes(backend);
        }
        if self.analysis.lookups.snippets != settings.snippets {
            self.analysis.lookups.snippets = settings.snippets.clone();
            self.analysis.lookups.generation += 1;
        }
        self.run_autosaves(ui, backend, settings);
        self.poll_macro_sync(ui.ctx(), Instant::now());
        if let Some(due) = self.timers.analysis_due {
            let now = Instant::now();
            if now >= due {
                self.timers.analysis_due = None;
                if self.panels.side_panel == panels::SidePanel::Todos {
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
        if self.panels.side_panel == panels::SidePanel::Ai && !self.ai_enabled(settings) {
            self.panels.side_panel = panels::SidePanel::Files;
        }

        // Restore persisted sidebar panel on first frame.
        if !self.panels.side_panel_loaded {
            self.panels.side_panel = panels::SidePanel::from_str(&settings.side_panel);
            self.panels.side_panel_loaded = true;
            if settings.sidebar_open {
                match self.panels.side_panel {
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
        if std::mem::take(&mut self.panels.comments.want_sidebar) {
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
        if !self.writing() && !self.saves.after_writes.is_empty() {
            for then in std::mem::take(&mut self.saves.after_writes) {
                then(self, backend);
            }
        }

        // Search lives in the sidebar: ensure it is open and active when just triggered.
        if self
            .panels
            .search
            .as_ref()
            .is_some_and(|s| s.wants_sidebar())
        {
            self.panels.side_panel = panels::SidePanel::Search;
            self.panels.side_panel_loaded = true;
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
        let wide_side = self.panels.side_panel.is_wide();
        let side_min_w = if wide_side { 240.0 } else { 180.0 };
        let side_max_w = 480.0_f32
            .min((panes.width() - 360.0).max(side_min_w))
            .min((panes.width() * 0.45).max(side_min_w));
        let raw_side_w = if self.panels.side_panel == panels::SidePanel::Ai {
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
            if self.panels.history.has_viewer() {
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
                    if self.panels.side_panel == panels::SidePanel::Ai {
                        settings.ai.sidebar_width = Settings::default().ai.sidebar_width;
                    } else if wide_side {
                        settings.tool_sidebar_width = Settings::default().tool_sidebar_width;
                    } else {
                        settings.sidebar_width = Settings::default().sidebar_width;
                    }
                    action = Some(Action::Settings);
                }
                widgets::SplitterChange::Dragged(w) => {
                    if self.panels.side_panel == panels::SidePanel::Ai {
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
            let before_nav = (self.tabs.active.clone(), self.tabs.pending_line.clone());
            if self.show_side_panel(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(drawer)),
                p,
                backend,
                settings,
            ) {
                action = Some(Action::Settings);
            }
            let navigated =
                self.tabs.active != before_nav.0 || self.tabs.pending_line != before_nav.1;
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
        if self.share_ui(&ctx, p, backend, settings) {
            action = Some(Action::Settings);
        }
        self.sheets(&ctx, p, settings, &mut action);
        let mut pres_notice = None;
        if let Some(show) = &mut self.presenting.presentation {
            let keep = show.show(&ctx, p);
            pres_notice = show.take_notice();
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
                let ended = self.presenting.presentation.take().unwrap();
                let rehearsal = ended.rehearsal_summary();
                let has_export = ended.dirty_for_export
                    && (ended.store.annotated_slide_count() > 0
                        || ended.store.has_any_custom_notes());
                let has_rehearsal =
                    rehearsal.total_secs > 0 && !rehearsal.top_over_budget(3).is_empty();
                if has_export || has_rehearsal {
                    let include_notes = ended.store.has_any_custom_notes() || ended.has_any_notes;
                    self.presenting.post_present_export = Some(presentation::PostPresentExport {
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
                if self
                    .presenting
                    .presentation
                    .as_ref()
                    .is_some_and(|p| !p.presenter)
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                self.presenting.pending_annotated_export = Some((bytes, store));
                let what = crate::backend::Save::AnnotatedPdf { include_notes };
                let name = if include_notes {
                    format!("{}-annotated-notes.pdf", self.info.name)
                } else {
                    format!("{}-annotated.pdf", self.info.name)
                };
                backend.save(self.project, what, name);
            }
        }
        if let Some(msg) = pres_notice {
            self.notice(msg, Tone::Info);
        }
        self.post_present_export_dialog(&ctx, p, backend);
        if let Some(a) = self.palette_ui(&ctx, p, backend, settings) {
            action = Some(a);
        }
        if let Some(path) = self.nav.pending_switch_project.take() {
            action = Some(Action::SwitchProject(path));
        }
        self.snapshot_dialog(&ctx, p, backend);
        if let Some(pal) = &mut self.overlays.symbols {
            match pal.show(&ctx, p) {
                symbols::Picked::None => {}
                symbols::Picked::Close => self.overlays.symbols = None,
                symbols::Picked::Insert(tex, pkg, keep) => {
                    let template = crate::editor::complete::template_of(&tex);
                    let indent = self.indent;
                    if let Some(active) = self.tabs.active.clone()
                        && let Some(ed) = self.tabs.editors.get_mut(&active)
                    {
                        let before = ed.doc.version;
                        ed.insert_template(&template, indent);
                        if ed.doc.version != before {
                            ed.mark_reported();
                            self.saves.buffers.edit(
                                &active,
                                Instant::now(),
                                Self::autosave_ms(settings),
                            );
                        }
                    }
                    if let Some(pkg) = pkg {
                        self.needs_package(backend, pkg.to_owned());
                    }
                    if !keep {
                        self.overlays.symbols = None;
                    }
                }
            }
        }
        chrome::menus(&ctx, p, self, settings, backend, &mut action);
        self.toasts(&ctx, p, backend, settings);
        action
    }

    pub(crate) fn code_column(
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
            .tabs
            .active
            .as_ref()
            .is_some_and(|a| self.tabs.viewers.contains_key(a));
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
        if let Some(active_path) = self.tabs.active.clone() {
            let hunks = self.sync_ai_diff_lines(&active_path);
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
            if let Some((path, _)) = self.saves.save_error.clone() {
                let writing = self.saves.in_flight.contains(&path);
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
                self.saves.save_error = None;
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
        if let Some(refs) = self.panels.references.take() {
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
                self.panels.references_selected =
                    self.panels.references_selected.min(refs.len() - 1);
            } else {
                self.panels.references_selected = 0;
            }

            // Clicking inside the editor body outside the references panel returns arrow keys to
            // the editor while leaving the panel open.
            if ui.input(|i| {
                i.pointer.primary_pressed()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|pt| body.contains(pt) && !panel.contains(pt))
            }) {
                self.panels.references_focused = false;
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
                let title = match &self.panels.references_symbol {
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
                && self.panels.references_focused
                && !refs.is_empty()
            {
                if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
                    self.panels.references_selected =
                        (self.panels.references_selected + 1) % refs.len();
                    self.panels.references_scroll = true;
                } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp))
                {
                    self.panels.references_selected = if self.panels.references_selected == 0 {
                        refs.len() - 1
                    } else {
                        self.panels.references_selected - 1
                    };
                    self.panels.references_scroll = true;
                } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
                    && let Some((path, line, col, _)) = refs.get(self.panels.references_selected)
                {
                    go = Some((path.clone(), *line, *col));
                }
            }

            let list_rect = Rect::from_min_max(pos2(panel.left(), head.bottom()), panel.max);
            let mut c =
                ui.new_child(egui::UiBuilder::new().max_rect(list_rect.shrink2(vec2(6.0, 3.0))));
            let selected = self.panels.references_selected;
            let want_scroll = std::mem::take(&mut self.panels.references_scroll);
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
                            self.panels.references_selected = i;
                            self.panels.references_focused = true;
                            go = Some((path.clone(), *line, *col));
                        }
                    }
                });
            if close_refs {
                self.panels.references_focused = false;
                self.panels.references_symbol = None;
            } else {
                // Back for the next frame (see the `take` above).
                self.panels.references = Some(refs);
            }
            if let Some((path, line, col)) = go {
                self.goto_col(backend, &path, line, col);
            }
            if trigger_rename {
                if let Some((kind, name)) = self
                    .panels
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
            .tabs
            .active
            .clone()
            .and_then(|a| self.tabs.editors.contains_key(&a).then_some(a))
        {
            Some(path) => {
                if path.to_ascii_lowercase().ends_with(".tex") {
                    self.tabs.last_tex_editor = Some(path.clone());
                }
                let style = editor_style(ui.ctx(), settings, self.focus_mode);
                if self.tabs.editors[&path].problems_gen != self.build.diag_gen {
                    let list = self.problems_of(&path);
                    let generation = self.build.diag_gen;
                    self.tabs
                        .editors
                        .get_mut(&path)
                        .unwrap()
                        .set_problems(generation, &list);
                }
                let key = (
                    self.panels.comments.generation,
                    self.tabs.editors[&path].doc.version,
                );
                if self.tabs.editors[&path].comments_key != key {
                    let ranges = self.comment_ranges(&path);
                    let ed = self.tabs.editors.get_mut(&path).unwrap();
                    ed.comments = ranges;
                    ed.comments_key = key;
                }
                let conflict_operation = self.git_operation();
                let prev_loc = self.current_nav_loc().filter(|l| l.file == path.as_str());
                let ed = self.tabs.editors.get_mut(&path).unwrap();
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
                    &format!(
                        "Text of {}",
                        lemmata_env::fs::display_escaped(std::path::Path::new(path.name()))
                    ),
                    &self.analysis.lookups,
                    &mut self.spelling.checks,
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
                    self.saves
                        .buffers
                        .edit(&path, now, Self::autosave_ms(settings));
                }
                if let Some(line) = out.cursor_line {
                    self.cursor = (path.as_str().to_owned(), line);
                } else if self.cursor.0 != path.as_str() {
                    self.cursor = (path.as_str().to_owned(), cur_line_after);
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
                    self.nav.history.record(prev);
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
                if let Some(e) = out.drop_error.clone() {
                    self.push_notice(Notice::new(e, Tone::Error));
                }
                if let Some(img) = pasted_image {
                    self.paste_image(backend, &path, &img);
                }
                if let Some((from, table, text)) = pasted_table {
                    self.push_notice(Notice::new("Pasted as a table.", Tone::Info).action(
                        NoticeAction::PasteAsText(path.as_str().to_owned(), from, table, text),
                    ));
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
                    self.panels.comments.active = Some(id);
                    self.panels.comments.generation += 1;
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
                    self.spelling.checks.grammar.ignored.insert(id.clone());
                    self.spelling.checks.grammar.generation += 1;
                    self.update_config(backend, |c| {
                        c.grammar_ignore.push(id);
                        c.grammar_ignore.sort();
                        c.grammar_ignore.dedup();
                    });
                }
                for t in grammar_check {
                    if self.spelling.checks.grammar.asked.insert(t.clone()) {
                        self.spelling.grammar_queue.push(t);
                    }
                }
                self.pump_grammar(backend);
                if let Some(action) = lsp_asks.4 {
                    for (rel, edits) in action.edits {
                        if let Some(target_ed) = self.tabs.editors.get_mut(&rel) {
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
                                self.saves
                                    .buffers
                                    .edit(&rel, now, Self::autosave_ms(settings));
                                self.schedule_macro_sync(&rel, now);
                            }
                        }
                    }
                    self.analysis.lookups.code_actions = None;
                }
                self.lsp_sync(backend);
                let ed = &self.tabs.editors[&path];
                let doc_ver = ed.doc.version;
                let at = |line: usize, col: usize| crate::lsp::utf16_col(&ed.doc.line(line), col);
                let mut msgs = Vec::new();
                if let Some((head, from)) = lsp_asks.0 {
                    let n = ed.doc.line_of(head);
                    let u = at(n, head - ed.doc.line_start(n));
                    msgs.extend(self.lsp.complete(&path, n, u, head, from));
                }
                if let Some((line, col)) = lsp_asks.1
                    && self.analysis.lookups.hover.as_ref().is_none_or(|h| {
                        h.0 != path.as_str() || h.1 != doc_ver || h.2 != line || h.3 != col
                    })
                {
                    let u = at(line, col);
                    let hover_msgs = self.lsp.hover(&path, doc_ver, line, u, col);
                    if !hover_msgs.is_empty() {
                        self.analysis.lookups.hover =
                            Some((path.as_str().to_owned(), doc_ver, line, col, String::new()));
                        msgs.extend(hover_msgs);
                    }
                }
                if let Some((line, c0, c1)) = lsp_asks.3
                    && self
                        .analysis
                        .lookups
                        .code_actions
                        .as_ref()
                        .is_none_or(|ca| ca.0 != path.as_str() || ca.1 != doc_ver || ca.2 != line)
                {
                    let (u0, u1) = (at(line, c0), at(line, c1));
                    if let Some(msg) = self.lsp.code_actions(&path, doc_ver, line, u0, u1) {
                        self.analysis.lookups.code_actions =
                            Some((path.as_str().to_owned(), doc_ver, line, Vec::new()));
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
                        self.panels.pending_goto =
                            Some((path.as_str().to_owned(), line, col, references));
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
                .tabs
                .active
                .as_ref()
                .is_some_and(|a| self.tabs.viewers.contains_key(a)) =>
            {
                let path = self.tabs.active.clone().unwrap();
                let viewer_action = {
                    let v = self.tabs.viewers.get_mut(&path).unwrap();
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
            None if self.tabs.active.is_none() => {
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
            && self.panels.references.is_some()
            && !self.modal_open()
            && !self.app_modal_open
            && self.menu.is_none()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.panels.references = None;
            self.panels.references_focused = false;
            self.panels.references_symbol = None;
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
            .saves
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
                    self.saves.buffers.resolve(&path, true);
                    self.write(backend, &path, settings);
                }
                Some(2) => {
                    self.deleted_conflicts.remove(&path);
                    self.conflict_deferred.remove(&path);
                    self.saves.buffers.resolve(&path, false);
                    self.drop_tab(backend, &path);
                }
                Some(0) => {
                    self.saves.reloading.insert(path.clone());
                    self.deleted_conflicts.remove(&path);
                    self.conflict_deferred.remove(&path);
                    self.saves.buffers.resolve(&path, false);
                    // Read again; the editor takes the disk's text as one undo step.
                    self.saves.buffers.dirty.remove(&path);
                    let pth = path.clone();
                    self.spawn(backend, move |shell| {
                        Msg::DiskText(pth.clone(), shell.read_text_path(pth.rel().as_path()))
                    });
                }
                _ => {}
            }
        }
    }
}
