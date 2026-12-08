use super::*;

/// Pitch-inspired `View` popover anchored above the bottom-left footer button.
/// Lets the presenter toggle Speaker notes, Next slide, Filmstrip, side placement, and dark stage.
pub(super) fn view_popover(
    p: &mut Presentation,
    ctx: &egui::Context,
    pal: &Palette,
    app_is_dark: bool,
    bounds: Rect,
    anchor: Rect,
) {
    let margin = 12.0_f32.min(bounds.width().min(bounds.height()) * 0.25);
    let custom_widths =
        (p.store.notes_width - 0.24).abs() > 0.01 || (p.store.next_width - 0.20).abs() > 0.01;
    let show_dark_toggle = !app_is_dark || p.store.force_dark;
    let base_h = 238.0_f32
        + if show_dark_toggle { 30.0 } else { 0.0 }
        + if custom_widths { 34.0 } else { 0.0 };
    let pop_w = 258.0_f32.min((bounds.width() - margin * 2.0).max(1.0));
    let pop_h = base_h.min((bounds.height() - margin * 2.0).max(1.0));
    let min_x = bounds.left() + margin;
    let max_x = (bounds.right() - pop_w - margin).max(min_x);
    let min_y = bounds.top() + margin;
    let max_y = (bounds.bottom() - pop_h - margin).max(min_y);
    let pop = Rect::from_min_size(
        pos2(
            anchor.left().clamp(min_x, max_x),
            (anchor.top() - pop_h - 8.0).clamp(min_y, max_y),
        ),
        vec2(pop_w, pop_h),
    );
    egui::Area::new(egui::Id::unique("presenter-view-popover"))
        .order(egui::Order::Foreground)
        .fixed_pos(bounds.min)
        .show(ctx, |ui| {
            if pal.dark != ui.visuals().dark_mode {
                apply_local_palette_style(ui, pal);
            }
            let (_, scrim) = ui.allocate_exact_size(bounds.size(), Sense::click());
            let _card_blocker =
                ui.interact(pop, ui.scope_id().with("view-pop-card"), Sense::click());
            let rad = CornerRadius::same(theme::R_LG);
            ui.painter().add(pal.shadow.as_shape(pop, rad));
            ui.painter().rect(
                pop,
                rad,
                pal.surface,
                Stroke::new(1.0, pal.border),
                StrokeKind::Inside,
            );
            if pop.width() > 36.0 && pop.height() > 36.0 {
                let inner = pop.shrink(12.0);
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(inner));
                c.set_clip_rect(inner);
                c.spacing_mut().item_spacing.y = 8.0;
                widgets::label(&mut c, pal, "LAYOUT & APPEARANCE");

                let mut notes_on = p.notes_visible();
                if view_switch_row(
                    &mut c,
                    pal,
                    icons::SCROLL_TEXT,
                    "Speaker notes",
                    Some("N"),
                    &mut notes_on,
                ) {
                    p.store.show_notes = Some(notes_on);
                    if !notes_on {
                        p.commit_editing_notes();
                    }
                    p.mark_store_dirty();
                }

                let mut next_on = p.store.show_next;
                if view_switch_row(
                    &mut c,
                    pal,
                    icons::PRESENTATION,
                    "Next slide",
                    None,
                    &mut next_on,
                ) {
                    p.store.show_next = next_on;
                    p.mark_store_dirty();
                }

                let mut film_on = p.store.filmstrip;
                if view_switch_row(
                    &mut c,
                    pal,
                    icons::COLUMNS_2,
                    "Filmstrip",
                    Some("M"),
                    &mut film_on,
                ) {
                    p.store.filmstrip = film_on;
                    p.mark_store_dirty();
                    p.invalidate_renders();
                }

                let mut on_right = p.store.notes_on_right;
                if view_switch_row(
                    &mut c,
                    pal,
                    icons::PANEL_LEFT,
                    "Notes on right",
                    None,
                    &mut on_right,
                ) {
                    p.store.notes_on_right = on_right;
                    p.mark_store_dirty();
                }

                let mut swapped = p.swapped_viewports;
                if view_switch_row(
                    &mut c,
                    pal,
                    icons::MONITOR,
                    "Swap screens",
                    Some("X"),
                    &mut swapped,
                ) {
                    p.toggle_swap_viewports();
                }

                if show_dark_toggle {
                    let mut dark_on = p.store.force_dark;
                    if view_switch_row(&mut c, pal, icons::MOON, "Dark stage", None, &mut dark_on) {
                        p.store.force_dark = dark_on;
                        p.mark_store_dirty();
                    }
                }

                if custom_widths {
                    c.add_space(2.0);
                    if Button::new("Reset panel widths")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .min_width(c.available_width())
                        .show(&mut c, pal)
                        .clicked()
                    {
                        p.store.notes_width = 0.24;
                        p.store.next_width = 0.20;
                        p.mark_store_dirty();
                    }
                }

                c.add_space(2.0);
                if Button::new("Add blank whiteboard (K)")
                    .with_icon(icons::FILE_PLUS)
                    .kind(Kind::Default)
                    .size(Size::Sm)
                    .icon_size(13.5)
                    .min_width(c.available_width())
                    .show(&mut c, pal)
                    .clicked()
                {
                    p.insert_whiteboard_after_current();
                }
            }
            if scrim.clicked() {
                p.view_menu_open = false;
            }
        });
}

/// Quick-jump popover listing every PDF outline section/appendix with its slide number.
pub(super) fn sections_popover(
    p: &mut Presentation,
    ctx: &egui::Context,
    pal: &Palette,
    bounds: Rect,
    anchor: Rect,
) {
    let items: Vec<(usize, String)> = p
        .deck_sections()
        .into_iter()
        .map(|(s, t)| (s, t.to_owned()))
        .collect();
    if items.is_empty() {
        p.sections_menu_open = false;
        return;
    }
    let margin = 12.0_f32.min(bounds.width().min(bounds.height()) * 0.25);
    let pop_w = 280.0_f32.min((bounds.width() - margin * 2.0).max(1.0));
    let desired_h = (52.0 + items.len() as f32 * 34.0).min(340.0);
    let pop_h = desired_h.min((bounds.height() - margin * 2.0).max(1.0));
    let min_x = bounds.left() + margin;
    let max_x = (bounds.right() - pop_w - margin).max(min_x);
    let min_y = bounds.top() + margin;
    let max_y = (bounds.bottom() - pop_h - margin).max(min_y);
    let pop = Rect::from_min_size(
        pos2(
            anchor.left().clamp(min_x, max_x),
            (anchor.bottom() + 8.0).clamp(min_y, max_y),
        ),
        vec2(pop_w, pop_h),
    );
    egui::Area::new(egui::Id::unique("presenter-sections-popover"))
        .order(egui::Order::Foreground)
        .fixed_pos(bounds.min)
        .show(ctx, |ui| {
            if pal.dark != ui.visuals().dark_mode {
                apply_local_palette_style(ui, pal);
            }
            let (_, scrim) = ui.allocate_exact_size(bounds.size(), Sense::click());
            let _card_blocker =
                ui.interact(pop, ui.scope_id().with("sections-pop-card"), Sense::click());
            let rad = CornerRadius::same(theme::R_LG);
            ui.painter().add(pal.shadow.as_shape(pop, rad));
            ui.painter().rect(
                pop,
                rad,
                pal.surface,
                Stroke::new(1.0, pal.border),
                StrokeKind::Inside,
            );
            if pop.width() > 36.0 && pop.height() > 36.0 {
                let inner = pop.shrink(12.0);
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(inner));
                c.set_clip_rect(inner);
                c.spacing_mut().item_spacing.y = 6.0;
                widgets::label(&mut c, pal, "JUMP TO SECTION");
                let active_sec = p.section_for_deck(p.page).map(ToOwned::to_owned);
                let mut jump = None;
                egui::ScrollArea::vertical()
                    .id_salt("presenter-sections-scroll")
                    .auto_shrink([false, false])
                    .show(&mut c, |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        for (slide, title) in &items {
                            let is_cur = active_sec.as_deref() == Some(title.as_str());
                            let trail = format!("{slide}");
                            if widgets::side_row(
                                ui,
                                pal,
                                Some(icons::LIST_TREE),
                                None,
                                title,
                                is_cur,
                                Some(&trail),
                            )
                            .clicked()
                            {
                                jump = Some(*slide);
                            }
                        }
                    });
                if let Some(s) = jump {
                    p.go(s as f64);
                    p.sections_menu_open = false;
                }
            }
            if scrim.clicked() {
                p.sections_menu_open = false;
            }
        });
}

pub(super) fn view_switch_row(
    ui: &mut Ui,
    pal: &Palette,
    icon: Icon,
    label: &str,
    shortcut: Option<&str>,
    value: &mut bool,
) -> bool {
    let before = *value;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        icons::show(ui, icon, 14.5, pal.muted);
        ui.label(
            RichText::new(label)
                .font(FontId::new(13.0, theme::font::sans_500()))
                .color(pal.ink),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            widgets::switch(ui, pal, value, label);
            if let Some(k) = shortcut {
                ui.label(
                    RichText::new(k)
                        .font(FontId::new(11.0, theme::font::mono_500()))
                        .color(pal.faint),
                );
            }
        });
    });
    *value != before
}

pub(super) fn target_duration_popover(
    p: &mut Presentation,
    ctx: &egui::Context,
    pal: &Palette,
    bounds: Rect,
    anchor: Rect,
) {
    let margin = 12.0_f32.min(bounds.width().min(bounds.height()) * 0.25);
    let pop_w = 256.0_f32.min((bounds.width() - margin * 2.0).max(1.0));
    let pop_h = 156.0_f32.min((bounds.height() - margin * 2.0).max(1.0));
    let min_x = bounds.left() + margin;
    let max_x = (bounds.right() - pop_w - margin).max(min_x);
    let min_y = bounds.top() + margin;
    let max_y = (bounds.bottom() - pop_h - margin).max(min_y);
    let pop = Rect::from_min_size(
        pos2(
            (anchor.center().x - pop_w * 0.5).clamp(min_x, max_x),
            (anchor.bottom() + 8.0).clamp(min_y, max_y),
        ),
        vec2(pop_w, pop_h),
    );
    egui::Area::new(egui::Id::unique("presenter-target-popover"))
        .order(egui::Order::Foreground)
        .fixed_pos(bounds.min)
        .show(ctx, |ui| {
            if pal.dark != ui.visuals().dark_mode {
                apply_local_palette_style(ui, pal);
            }
            let (_, scrim) = ui.allocate_exact_size(bounds.size(), Sense::click());
            let _card_blocker =
                ui.interact(pop, ui.scope_id().with("target-pop-card"), Sense::click());
            let rad = CornerRadius::same(theme::R_LG);
            ui.painter().add(pal.shadow.as_shape(pop, rad));
            ui.painter().rect(
                pop,
                rad,
                pal.surface,
                Stroke::new(1.0, pal.border),
                StrokeKind::Inside,
            );
            if pop.width() > 28.0 && pop.height() > 28.0 {
                let inner = pop.shrink(12.0);
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(inner));
                c.set_clip_rect(inner);
                c.spacing_mut().item_spacing.y = 8.0;
                widgets::label(&mut c, pal, "TARGET TALK DURATION");
                c.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                    for (lbl, val) in [
                        ("Off", None),
                        ("5m", Some(5)),
                        ("10m", Some(10)),
                        ("15m", Some(15)),
                        ("20m", Some(20)),
                        ("30m", Some(30)),
                        ("45m", Some(45)),
                        ("60m", Some(60)),
                    ] {
                        let active = p.store.target_minutes == val;
                        if Button::new(lbl)
                            .kind(Kind::Default)
                            .on(active)
                            .size(Size::Sm)
                            .show(ui, pal)
                            .clicked()
                        {
                            p.store.target_minutes = val;
                            if val.is_some() {
                                p.store.countdown = true;
                            }
                            p.mark_store_dirty();
                            p.target_menu_open = false;
                        }
                    }
                });
                c.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let cur = p.store.target_minutes.unwrap_or(15);
                    if Button::new("−1m")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .show(ui, pal)
                        .clicked()
                    {
                        p.store.target_minutes = Some(cur.saturating_sub(1).max(1));
                        p.store.countdown = true;
                        p.mark_store_dirty();
                    }
                    if Button::new("+1m")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .show(ui, pal)
                        .clicked()
                    {
                        p.store.target_minutes = Some((cur + 1).min(240));
                        p.store.countdown = true;
                        p.mark_store_dirty();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mode_lbl = if p.store.countdown {
                            "Remaining"
                        } else {
                            "Elapsed"
                        };
                        if Button::new(mode_lbl)
                            .kind(Kind::Ghost)
                            .size(Size::Sm)
                            .show(ui, pal)
                            .clicked()
                        {
                            p.store.countdown = !p.store.countdown;
                            p.mark_store_dirty();
                        }
                    });
                });
            }
            if scrim.clicked() {
                p.target_menu_open = false;
            }
        });
}

pub(super) fn export_pdf_popover(
    p: &mut Presentation,
    ctx: &egui::Context,
    pal: &Palette,
    bounds: Rect,
    anchor: Rect,
) {
    let margin = 12.0_f32.min(bounds.width().min(bounds.height()) * 0.25);
    let pop_w = 276.0_f32.min((bounds.width() - margin * 2.0).max(1.0));
    let pop_h = 114.0_f32.min((bounds.height() - margin * 2.0).max(1.0));
    let min_x = bounds.left() + margin;
    let max_x = (bounds.right() - pop_w - margin).max(min_x);
    let min_y = bounds.top() + margin;
    let max_y = (bounds.bottom() - pop_h - margin).max(min_y);
    let pop = Rect::from_min_size(
        pos2(
            (anchor.right() - pop_w).clamp(min_x, max_x),
            (anchor.bottom() + 8.0).clamp(min_y, max_y),
        ),
        vec2(pop_w, pop_h),
    );
    egui::Area::new(egui::Id::unique("presenter-export-popover"))
        .order(egui::Order::Foreground)
        .fixed_pos(bounds.min)
        .show(ctx, |ui| {
            if pal.dark != ui.visuals().dark_mode {
                apply_local_palette_style(ui, pal);
            }
            let (_, scrim) = ui.allocate_exact_size(bounds.size(), Sense::click());
            let _card_blocker =
                ui.interact(pop, ui.scope_id().with("export-pop-card"), Sense::click());
            let rad = CornerRadius::same(theme::R_LG);
            ui.painter().add(pal.shadow.as_shape(pop, rad));
            ui.painter().rect(
                pop,
                rad,
                pal.surface,
                Stroke::new(1.0, pal.border),
                StrokeKind::Inside,
            );
            if pop.width() > 28.0 && pop.height() > 28.0 {
                let inner = pop.shrink(12.0);
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(inner));
                c.set_clip_rect(inner);
                c.spacing_mut().item_spacing.y = 6.0;
                widgets::label(&mut c, pal, "EXPORT ANNOTATED PDF");
                if widgets::side_row(
                    &mut c,
                    pal,
                    Some(icons::FILE_TEXT),
                    Some(pal.accent),
                    "Slides + speaker notes (handout)…",
                    false,
                    None,
                )
                .clicked()
                {
                    p.finish_active_stroke();
                    p.flush_store();
                    p.export_menu_open = false;
                    p.push_action(PresentAction::ExportPdf {
                        include_notes: true,
                    });
                }
                if widgets::side_row(
                    &mut c,
                    pal,
                    Some(icons::PRESENTATION),
                    None,
                    "Annotated slides only…",
                    false,
                    None,
                )
                .clicked()
                {
                    p.finish_active_stroke();
                    p.flush_store();
                    p.export_menu_open = false;
                    p.push_action(PresentAction::ExportPdf {
                        include_notes: false,
                    });
                }
            }
            if scrim.clicked() {
                p.export_menu_open = false;
            }
        });
}

pub(super) fn shortcuts_overlay(p: &mut Presentation, ui: &mut Ui, pal: &Palette, full: Rect) {
    let scrim = ui.interact(
        full,
        ui.scope_id().with("presenter-shortcuts-scrim"),
        Sense::click(),
    );
    let scrim_alpha = if pal.dark { 175 } else { 96 };
    ui.painter()
        .rect_filled(full, 0, Color32::from_black_alpha(scrim_alpha));
    let w = (full.width() - 48.0).clamp(0.0, 560.0);
    let h = (full.height() - 48.0).clamp(0.0, 540.0);
    let card = Rect::from_center_size(full.center(), vec2(w, h));
    let _card_blocker = ui.interact(
        card,
        ui.scope_id().with("presenter-shortcuts-card"),
        Sense::click(),
    );
    let rad = CornerRadius::same(theme::R_XL);
    ui.painter().add(pal.shadow_lg.as_shape(card, rad));
    ui.painter().rect(
        card,
        rad,
        pal.surface,
        Stroke::new(1.0, pal.border),
        StrokeKind::Inside,
    );
    if scrim.clicked() {
        p.shortcuts_open = false;
    }
    if w < 64.0 || h < 64.0 {
        return;
    }
    let inner = card.shrink(22.0);
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(inner));
    c.set_clip_rect(inner);
    c.spacing_mut().item_spacing.y = 12.0;
    c.horizontal(|ui| {
        ui.label(
            RichText::new("Presenter shortcuts")
                .font(FontId::new(17.0, theme::font::sans_600()))
                .color(pal.ink),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if Button::icon(icons::X, "Close shortcuts (Esc)")
                .size(Size::Sm)
                .show_icon(ui, pal)
                .on_hover_text("Close shortcuts (Esc)")
                .clicked()
            {
                p.shortcuts_open = false;
            }
        });
    });

    let groups: [(&str, &[(&str, &str)]); 3] = [
        (
            "NAVIGATION",
            &[
                ("→ / Space / Click", "Next slide"),
                ("← / Backspace", "Previous slide"),
                ("Shift + ← / →", "Previous / next section"),
                ("0–9 then Enter", "Jump to slide number"),
                ("Home / End", "First / last slide"),
                ("G", "Slide overview grid (Enter selects)"),
            ],
        ),
        (
            "STAGE & TOOLS",
            &[
                ("L / S / Z", "Laser / Spotlight / Zoom lens (click & hold)"),
                ("D / U", "Draw pen / Translucent highlighter (Shift = line)"),
                ("[ / ]", "Smaller / larger pen or highlighter stroke"),
                (
                    "Ctrl+Z / Shift+C",
                    "Undo stroke or clear / Clear annotations",
                ),
                ("K", "Insert blank drawable whiteboard slide"),
                ("B or . / W / F", "Blackout / Whiteout / Freeze audience"),
            ],
        ),
        (
            "VIEW & TIMING",
            &[
                ("P", "Open presenter console"),
                ("X", "Swap audience & presenter screens"),
                ("N / M", "Toggle speaker notes / Bottom filmstrip"),
                ("T / R", "Start-pause / Reset timer & slide timings"),
                ("? or Esc", "This sheet / Exit presentation"),
            ],
        ),
    ];
    egui::ScrollArea::vertical()
        .id_salt("presenter-shortcuts-scroll")
        .auto_shrink([false, false])
        .show(&mut c, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            for (heading, items) in groups {
                widgets::label(ui, pal, heading);
                egui::Grid::new(("presenter-shortcuts-grid", heading))
                    .num_columns(2)
                    .spacing(vec2(18.0, 7.0))
                    .show(ui, |ui| {
                        for (keys, desc) in items {
                            widgets::kbd(ui, pal, keys);
                            ui.label(RichText::new(*desc).size(13.0).color(pal.ink));
                            ui.end_row();
                        }
                    });
            }
        });
}
