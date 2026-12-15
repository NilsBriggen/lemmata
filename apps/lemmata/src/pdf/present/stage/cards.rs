use super::*;

pub(super) fn presenter_current_card(
    p: &mut Presentation,
    ui: &mut Ui,
    pal: &Palette,
    card: Rect,
    total: usize,
) {
    if card.width() < 24.0 || card.height() < 24.0 {
        return;
    }
    widgets::paint_card(ui, pal, card);
    // Semantic alert outline around the stage card when the audience screen is blanked or frozen.
    let alert_stroke = match p.screen {
        ScreenMode::Blackout => Some(pal.error),
        ScreenMode::Whiteout => Some(pal.warn),
        ScreenMode::Normal if p.frozen_page.is_some() => Some(pal.warn),
        ScreenMode::Normal => None,
    };
    if let Some(col) = alert_stroke {
        ui.painter().rect_stroke(
            card,
            CornerRadius::same(theme::R_LG),
            Stroke::new(1.5, col.gamma_multiply(0.85)),
            StrokeKind::Inside,
        );
    }

    let wb_id = p.current_whiteboard_id();
    let head_h = 40.0_f32.min(card.height());
    let head = Rect::from_min_size(card.min, vec2(card.width(), head_h));
    if head_h >= 24.0 {
        ui.painter().hline(
            head.x_range(),
            head.bottom() - 0.5,
            Stroke::new(1.0, pal.border),
        );
        let pad_x = 12.0_f32.min(head.width() * 0.2);
        let mut sbar = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(head.shrink2(vec2(pad_x, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        sbar.set_clip_rect(head);
        sbar.spacing_mut().item_spacing.x = 6.0;
        let cur_item = p.deck_item(p.page);
        if head.width() >= 280.0 {
            let label = if wb_id.is_some() {
                "WHITEBOARD"
            } else if p.frozen_page.is_some_and(|fp| Some(fp) != cur_item) {
                "PREVIEW"
            } else {
                "CURRENT SLIDE"
            };
            widgets::label(&mut sbar, pal, label);
        }
        if let Some(id) = wb_id
            && head.width() >= 360.0
        {
            let grid_on = p.store.whiteboard(id).is_some_and(|w| w.grid);
            if Button::new("Grid")
                .with_icon(icons::TABLE)
                .kind(if grid_on { Kind::Default } else { Kind::Ghost })
                .on(grid_on)
                .size(Size::Sm)
                .icon_size(13.0)
                .show(&mut sbar, pal)
                .on_hover_text("Toggle drawing grid on this whiteboard")
                .clicked()
            {
                p.toggle_whiteboard_grid(id);
            }
            if Button::icon(icons::TRASH, "Remove whiteboard slide")
                .size(Size::Sm)
                .ink(pal.error)
                .show_icon(&mut sbar, pal)
                .on_hover_text("Remove this blank whiteboard slide")
                .clicked()
            {
                p.remove_whiteboard(id);
                return;
            }
        }
        if p.timer.running && head.width() >= 440.0 {
            let slide_secs = p.slide_elapsed(p.page);
            sbar.label(
                RichText::new(format!("· {}", format_elapsed(slide_secs)))
                    .font(FontId::new(11.5, theme::font::mono_500()))
                    .color(pal.muted),
            )
            .on_hover_text("Cumulative time spent on this slide");
        }
        if let Some(fp) = p.frozen_page
            && Some(fp) != cur_item
            && head.width() >= 540.0
            && widgets::chip_button(
                &mut sbar,
                pal,
                Some(icons::PIN),
                "Push slide",
                "Show this slide to the audience while staying frozen",
                ChipTone::Warn,
            )
            .on_hover_text("Update the frozen audience screen to show this slide")
            .clicked()
        {
            p.frozen_page = cur_item;
        }

        // Right-aligned live stage tools: segmented track + ink swatches + stroke sizes + Undo/Clear.
        sbar.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let is_ink_tool = matches!(p.tool, StageTool::Pen | StageTool::Highlighter);
            let icon_only_tools = head.width() < 620.0 || (is_ink_tool && head.width() < 780.0);
            stage_tools_track(p, ui, pal, icon_only_tools);

            if is_ink_tool && head.width() >= 380.0 {
                for color in PenColor::ALL.into_iter().rev() {
                    let active = p.pen_color == color;
                    let (cr, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::Button,
                            ui.is_enabled(),
                            active,
                            color.label(),
                        )
                    });
                    let resp = resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(color.label());
                    let r = CornerRadius::same(theme::R_SM);
                    if active {
                        ui.painter().rect(
                            cr,
                            r,
                            pal.surface_3,
                            Stroke::new(1.0, pal.border_strong),
                            StrokeKind::Inside,
                        );
                    } else if resp.hovered() {
                        ui.painter().rect_filled(cr, r, pal.surface_2);
                    }
                    ui.painter()
                        .circle_filled(cr.center(), 6.0, color.color32());
                    if active {
                        ui.painter()
                            .circle_stroke(cr.center(), 8.5, Stroke::new(1.5, pal.accent));
                    }
                    widgets::focus_ring(ui, &resp, cr, pal, theme::R_SM);
                    if resp.clicked() {
                        p.pen_color = color;
                    }
                }
            }
            if is_ink_tool && head.width() >= 470.0 {
                widgets::bar_divider(ui, pal, theme::control::DIVIDER_H);
                let cur_size = p.active_stroke_size();
                for size in StrokeSize::ALL.into_iter().rev() {
                    let active = cur_size == size;
                    let (sr, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::Button,
                            ui.is_enabled(),
                            active,
                            size.label(),
                        )
                    });
                    let tip = match size {
                        StrokeSize::Small => "Fine stroke ([)",
                        StrokeSize::Medium => "Medium stroke",
                        StrokeSize::Large => "Bold stroke (])",
                    };
                    let resp = resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(tip);
                    let r = CornerRadius::same(theme::R_SM);
                    if active {
                        ui.painter().rect(
                            sr,
                            r,
                            pal.surface_3,
                            Stroke::new(1.0, pal.border_strong),
                            StrokeKind::Inside,
                        );
                    } else if resp.hovered() {
                        ui.painter().rect_filled(sr, r, pal.surface_2);
                    }
                    let dot_color = if active { pal.ink } else { pal.muted };
                    ui.painter()
                        .circle_filled(sr.center(), size.dot_radius(), dot_color);
                    if resp.clicked() {
                        p.set_active_stroke_size(size);
                    }
                }
            }
            let has_strokes = p.has_strokes_on_slide(p.page);
            let can_undo = p.can_undo_slide(p.page);
            let undo_min_w = if is_ink_tool { 555.0 } else { 300.0 };
            if (has_strokes || can_undo) && head.width() >= undo_min_w {
                if has_strokes
                    && Button::icon(icons::TRASH, "Clear annotations on this slide (Shift+C)")
                        .size(Size::Sm)
                        .show_icon(ui, pal)
                        .on_hover_text("Clear annotations on this slide (Shift+C)")
                        .clicked()
                {
                    p.clear_slide_strokes();
                }
                if can_undo
                    && Button::icon(icons::UNDO_2, "Undo last stroke (Ctrl+Z)")
                        .size(Size::Sm)
                        .show_icon(ui, pal)
                        .on_hover_text("Undo last stroke or restore cleared annotations (Ctrl+Z)")
                        .clicked()
                {
                    p.undo_stroke();
                }
            }
        });
    }

    // Slide well in Lemmata's `pdf_ground` (matches the main PDF pane!).
    let body = Rect::from_min_max(
        pos2(card.left() + 1.0, head.bottom()),
        pos2(card.right() - 1.0, card.bottom() - 1.0),
    );
    if body.width() < 12.0 || body.height() < 12.0 {
        return;
    }
    let well_rad = CornerRadius {
        nw: 0,
        ne: 0,
        sw: theme::R_LG.saturating_sub(1),
        se: theme::R_LG.saturating_sub(1),
    };
    ui.painter().rect_filled(body, well_rad, pal.pdf_ground);

    let pad = 16.0_f32.min(body.width().min(body.height()) * 0.15);
    let slide_box = body.shrink(pad);
    if total > 0
        && slide_box.width() > 4.0
        && slide_box.height() > 4.0
        && let Some((sr, _)) = p.draw_deck_item(ui, slide_box, p.page)
    {
        p.interact_stage(ui, sr, p.page, "presenter-stage", true);
        p.paint_overlays(ui, sr, p.page, true);
    }

    // Quiet hint pill when a pointer or ink tool is armed and idle.
    let hint = match p.tool {
        StageTool::Laser if p.pointer_uv.is_none() => Some("Click & hold on slide to aim laser"),
        StageTool::Spotlight if p.pointer_uv.is_none() => {
            Some("Click & hold on slide to spotlight")
        }
        StageTool::Zoom if p.pointer_uv.is_none() => Some("Click & hold on slide to magnify"),
        StageTool::Pen | StageTool::Highlighter
            if p.active_stroke.is_none() && !p.has_strokes_on_slide(p.page) =>
        {
            Some("Drag to draw · Hold Shift for straight lines")
        }
        _ => None,
    };
    if let Some(hint) = hint
        && body.width() >= 280.0
        && body.height() >= 120.0
    {
        let g = ui
            .painter()
            .layout_no_wrap(hint.to_owned(), FontId::proportional(11.5), pal.ink);
        let pill = Rect::from_center_size(
            pos2(body.center().x, body.bottom() - 18.0),
            g.size() + vec2(20.0, 10.0),
        );
        ui.painter()
            .add(pal.shadow_card.as_shape(pill, CornerRadius::same(99)));
        ui.painter().rect(
            pill,
            CornerRadius::same(99),
            pal.surface,
            Stroke::new(1.0, pal.border_strong),
            StrokeKind::Inside,
        );
        ui.painter()
            .galley(pill.center() - g.size() * 0.5, g, pal.ink);
    }
}

pub(super) fn presenter_next_card(
    p: &mut Presentation,
    ui: &mut Ui,
    pal: &Palette,
    card: Rect,
    total: usize,
) {
    if card.width() < 24.0 || card.height() < 24.0 {
        return;
    }
    widgets::paint_card(ui, pal, card);
    let head_h = 40.0_f32.min(card.height());
    let head = Rect::from_min_size(card.min, vec2(card.width(), head_h));
    if head_h >= 24.0 {
        ui.painter().hline(
            head.x_range(),
            head.bottom() - 0.5,
            Stroke::new(1.0, pal.border),
        );
        let title = if p.page < total {
            match p.deck_item(p.page + 1) {
                Some(DeckItem::Whiteboard(_)) => "NEXT · WHITEBOARD",
                _ => "NEXT",
            }
        } else {
            "NEXT"
        };
        let mut h = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(head.shrink2(vec2(12.0_f32.min(head.width() * 0.2), 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        h.set_clip_rect(head);
        widgets::label(&mut h, pal, title);
        if p.page < total && head.width() >= 150.0 {
            let (n, of) = (p.page + 1, total);
            h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{n} / {of}"))
                        .font(FontId::new(11.5, theme::font::mono_500()))
                        .color(pal.muted),
                )
                .widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Label,
                        true,
                        format!("Next slide {n} of {of}"),
                    )
                });
            });
        }
    }

    let body = Rect::from_min_max(pos2(card.left(), head.bottom()), card.max);
    let pad = 10.0_f32.min(body.width().min(body.height()) * 0.25);
    let inner = body.shrink(pad);
    if inner.width() < 16.0 || inner.height() < 16.0 {
        return;
    }
    if p.page < total {
        // The well hugs the next slide's own shape (16:9, 4:3 …) instead of a fixed box.
        let well_h = next_preview_height(inner.width(), inner.height(), p.slide_aspect(p.page + 1));
        let next_well = Rect::from_min_size(inner.min, vec2(inner.width(), well_h));
        let rad = CornerRadius::same(theme::R_MD);
        ui.painter().rect(
            next_well,
            rad,
            pal.pdf_ground,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );
        let slide_pad = 8.0_f32.min(next_well.width().min(next_well.height()) * 0.2);
        if let Some((nr, _)) = p.draw_deck_item(ui, next_well.shrink(slide_pad), p.page + 1) {
            p.paint_overlays(ui, nr, p.page + 1, false);
        }
        let nresp = ui
            .interact(
                next_well,
                ui.scope_id().with("next-slide-click"),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Click to advance to next slide");
        if nresp.hovered() {
            ui.painter().rect_stroke(
                next_well,
                rad,
                Stroke::new(1.5, pal.accent),
                StrokeKind::Inside,
            );
        }
        if nresp.clicked() {
            p.go(p.page as f64 + 1.0);
        }
        let mut next_y = next_well.bottom() + 8.0;
        // A new section is worth a glance before the click: a chip, then the section's name.
        let next_sec = p.section_for_deck(p.page + 1).map(str::to_owned);
        let new_section = next_sec.is_some() && next_sec.as_deref() != p.section_for_deck(p.page);
        if let Some(sec) = next_sec.as_deref()
            && inner.bottom() - next_y >= 22.0
        {
            let row = Rect::from_min_size(pos2(inner.left(), next_y), vec2(inner.width(), 22.0));
            let mut r = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(row)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            r.set_clip_rect(row);
            r.spacing_mut().item_spacing.x = 6.0;
            if new_section {
                widgets::chip(&mut r, pal, None, "NEW SECTION", ChipTone::Accent).widget_info(
                    || egui::WidgetInfo::labeled(egui::Role::Label, true, "New section"),
                );
            }
            // Painted, not a widget: the section's name is the header menu's accessible button.
            let x = if new_section {
                r.min_rect().right() + 6.0
            } else {
                inner.left() + 2.0
            };
            let mut job = egui::text::LayoutJob::simple_singleline(
                sec.to_owned(),
                FontId::new(12.0, theme::font::sans_500()),
                pal.ink_2,
            );
            job.wrap.max_width = (inner.right() - x).max(1.0);
            job.wrap.max_rows = 1;
            job.wrap.overflow_character = Some('…');
            let g = ui.fonts_mut(|f| f.layout_job(job));
            ui.painter()
                .galley(pos2(x, row.center().y - g.size().y * 0.5), g, pal.ink_2);
            next_y += 26.0;
        }
        // Preview up to 3 lines of the next slide's speaker notes for smooth transitions.
        if let Some(next_note) = p.effective_note(p.page + 1)
            && inner.bottom() - next_y >= 54.0
        {
            next_y += 6.0;
            ui.painter()
                .hline(inner.x_range(), next_y, Stroke::new(1.0, pal.border));
            next_y += 10.0;
            let preview_rect = Rect::from_min_max(pos2(inner.left(), next_y), inner.max);
            let mut pv = ui.new_child(egui::UiBuilder::new().max_rect(preview_rect));
            pv.set_clip_rect(preview_rect);
            pv.spacing_mut().item_spacing.y = 4.0;
            widgets::label(&mut pv, pal, "UP NEXT NOTES");
            let teaser: String = next_note
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .take(3)
                .collect::<Vec<_>>()
                .join("\n");
            pv.add(egui::Label::new(RichText::new(teaser).size(12.0).color(pal.muted)).wrap());
        }
    } else if total > 0 {
        let box_h = (inner.width() * 0.72).clamp(64.0_f32.min(inner.height()), inner.height());
        let empty = Rect::from_min_size(inner.min, vec2(inner.width(), box_h));
        ui.painter().rect(
            empty,
            CornerRadius::same(theme::R_MD),
            pal.surface_2,
            Stroke::new(1.0, pal.border_strong),
            StrokeKind::Inside,
        );
        ui.painter().text(
            empty.center(),
            Align2::CENTER_CENTER,
            "End of slides",
            FontId::proportional(12.5),
            pal.muted,
        );

        // Quiet talk wrap-up stats when the timer ran or annotations/notes were created.
        let ann_count = p.store.annotated_slide_count();
        let has_summary =
            p.timer.started.is_some() || ann_count > 0 || p.store.has_any_custom_notes();
        let summary_top = empty.bottom() + 14.0;
        if has_summary && inner.bottom() - summary_top >= 76.0 {
            let sum_rect = Rect::from_min_max(pos2(inner.left(), summary_top), inner.max);
            let mut su = ui.new_child(egui::UiBuilder::new().max_rect(sum_rect));
            su.set_clip_rect(sum_rect);
            su.spacing_mut().item_spacing.y = 6.0;
            widgets::label(&mut su, pal, "TALK SUMMARY");
            if p.timer.started.is_some() {
                su.label(
                    RichText::new(format!("Elapsed · {}", format_elapsed(p.timer.elapsed())))
                        .font(FontId::new(12.0, theme::font::mono_500()))
                        .color(pal.ink_2),
                );
                let slowest = p.slowest_slides(3);
                if !slowest.is_empty() {
                    su.add_space(4.0);
                    widgets::label(&mut su, pal, "LONGEST SLIDES");
                    for (slide, secs) in slowest {
                        su.label(
                            RichText::new(format!("Slide {slide} · {}", format_elapsed(secs)))
                                .font(FontId::new(11.5, theme::font::mono_500()))
                                .color(pal.muted),
                        );
                    }
                }
            }
            if ann_count > 0 {
                su.label(
                    RichText::new(format!(
                        "{ann_count} annotated {}",
                        if ann_count == 1 { "slide" } else { "slides" }
                    ))
                    .size(12.0)
                    .color(pal.muted),
                );
            }
            if (ann_count > 0 || p.store.has_any_custom_notes() || !p.store.whiteboards.is_empty())
                && Button::new("Export PDF…")
                    .with_icon(icons::DOWNLOAD)
                    .kind(Kind::Default)
                    .size(Size::Sm)
                    .icon_size(13.0)
                    .show(&mut su, pal)
                    .clicked()
            {
                p.export_menu_open = true;
                p.target_menu_open = false;
                p.view_menu_open = false;
                p.sections_menu_open = false;
            }
        }
    }
}

pub(super) fn presenter_notes_card(
    p: &mut Presentation,
    ui: &mut Ui,
    pal: &Palette,
    card: Rect,
    cur_notes: Option<Region>,
    total: usize,
) {
    if card.width() < 24.0 || card.height() < 24.0 {
        return;
    }
    let cur_pdf_page = p.current_pdf_page();
    if cur_notes.is_some() || cur_pdf_page.is_none() {
        p.commit_editing_notes();
    }
    widgets::paint_card(ui, pal, card);
    let head_h = 40.0_f32.min(card.height());
    let head = Rect::from_min_size(card.min, vec2(card.width(), head_h));
    ui.painter().hline(
        head.x_range(),
        head.bottom() - 0.5,
        Stroke::new(1.0, pal.border),
    );

    if head.width() > 36.0 && head.height() >= 22.0 {
        let pad_x = 12.0_f32.min(head.width() * 0.2);
        let mut h = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(head.shrink2(vec2(pad_x, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        h.set_clip_rect(head);
        h.spacing_mut().item_spacing.x = 6.0;
        widgets::label(&mut h, pal, "SPEAKER NOTES");
        if cur_notes.is_none()
            && head.width() >= 340.0
            && let Some(origin) = p.note_origin(p.page)
        {
            widgets::chip(&mut h, pal, None, origin, ChipTone::Neutral);
        }
        h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |h| {
            h.spacing_mut().item_spacing.x = 4.0;
            if cur_notes.is_some() {
                if Button::new("Swap L/R")
                    .with_icon(icons::ARROW_UP_DOWN)
                    .kind(if p.store.swap_notes_half {
                        Kind::Default
                    } else {
                        Kind::Ghost
                    })
                    .on(p.store.swap_notes_half)
                    .size(Size::Sm)
                    .icon_size(13.0)
                    .show(h, pal)
                    .on_hover_text("Swap slide and Beamer notes halves (for second screen=left)")
                    .clicked()
                {
                    p.store.swap_notes_half = !p.store.swap_notes_half;
                    p.mark_store_dirty();
                }
            } else if let Some(pdf_num) = cur_pdf_page {
                if Button::new(if p.editing_notes { "Done" } else { "Edit" })
                    .with_icon(if p.editing_notes {
                        icons::CHECK
                    } else {
                        icons::PENCIL
                    })
                    .kind(if p.editing_notes {
                        Kind::Primary
                    } else {
                        Kind::Default
                    })
                    .size(Size::Sm)
                    .icon_size(13.0)
                    .show(h, pal)
                    .on_hover_text(
                        "Edit speaker notes for this slide (Ctrl+Enter or Esc when done)",
                    )
                    .clicked()
                {
                    if p.editing_notes {
                        p.commit_editing_notes();
                    } else {
                        p.begin_editing_notes(pdf_num);
                    }
                }
                let can_reset = p.can_reset_note_to_tex(p.page)
                    || (p.notes_draft_dirty
                        && p.tex_notes
                            .get(&pdf_num)
                            .is_some_and(|s| !s.trim().is_empty()));
                if p.editing_notes && can_reset {
                    if Button::new("Reset")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .show(h, pal)
                        .on_hover_text("Revert to the note extracted from your .tex file")
                        .clicked()
                    {
                        p.reset_editing_note_to_tex(pdf_num);
                    }
                } else if head.width() >= 220.0 {
                    // Steps of 2 pt; a button at its end of the range switches off instead of doing nothing.
                    let font = p.store.notes_font_size;
                    if Button::new("A+")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .enabled(font < NOTES_FONT_MAX)
                        .show(h, pal)
                        .on_hover_text(format!("Larger notes text ({font:.0} pt)"))
                        .clicked()
                    {
                        p.store.notes_font_size = step_notes_font(font, true);
                        p.mark_store_dirty();
                    }
                    if Button::new("A−")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .enabled(font > NOTES_FONT_MIN)
                        .show(h, pal)
                        .on_hover_text(format!("Smaller notes text ({font:.0} pt)"))
                        .clicked()
                    {
                        p.store.notes_font_size = step_notes_font(font, false);
                        p.mark_store_dirty();
                    }
                }
            }
        });
    }

    let body = Rect::from_min_max(pos2(card.left(), head.bottom()), card.max);
    if body.width() < 24.0 || body.height() < 20.0 {
        return;
    }
    if let Some(region) = cur_notes
        && let Some(pdf_num) = cur_pdf_page
        && total > 0
    {
        let well = body.shrink(8.0_f32.min(body.width().min(body.height()) * 0.25));
        ui.painter()
            .rect_filled(well, CornerRadius::same(theme::R_MD), pal.pdf_ground);
        let inner = well.shrink(6.0_f32.min(well.width().min(well.height()) * 0.25));
        p.draw(ui, inner, pdf_num - 1, region);
        return;
    }

    let pad = 14.0_f32.min(body.width().min(body.height()) * 0.25);
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body.shrink(pad)));
    let Some(pdf_num) = cur_pdf_page else {
        c.add(
            egui::Label::new(
                RichText::new(
                    "Blank whiteboard slide. Draw with Pen (D) or Highlighter (U), hold Shift for straight lines, and toggle Grid in the stage header.",
                )
                .size(13.0)
                .color(pal.muted),
            )
            .wrap(),
        );
        return;
    };
    let font_size = p.store.notes_font_size;
    if p.editing_notes {
        if p.notes_draft_slide != Some(pdf_num) {
            p.begin_editing_notes(pdf_num);
        }
        let avail = c.available_size();
        egui::ScrollArea::vertical()
            .id_salt(("notes-edit", pdf_num))
            .show(&mut c, |ui| {
                let r = ui.add_sized(
                    vec2(avail.x.max(1.0), (avail.y - 4.0).max(40.0)),
                    egui::TextEdit::multiline(&mut p.notes_draft)
                        .font(FontId::proportional(font_size.min(18.0)))
                        .text_color(pal.ink)
                        .hint_text(
                            "Type talking points (# headings, - bullets)… Ctrl+Enter or Esc when done",
                        ),
                );
                if r.changed() {
                    p.notes_draft_dirty = true;
                }
            });
    } else {
        let note = p.effective_note(p.page).map(ToOwned::to_owned);
        let read_click = ui.interact(
            body.shrink(pad),
            ui.scope_id().with(("notes-dblclick", pdf_num)),
            Sense::click(),
        );
        if read_click.double_clicked() {
            p.begin_editing_notes(pdf_num);
        }
        egui::ScrollArea::vertical()
            .id_salt(("notes-read", p.page))
            .auto_shrink([false, false])
            .show(&mut c, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                if let Some(text) = note {
                    for line in text.lines() {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            ui.add_space(4.0);
                        } else if let Some(heading) = trimmed
                            .strip_prefix("## ")
                            .or_else(|| trimmed.strip_prefix("# "))
                        {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(heading)
                                        .font(FontId::new(
                                            (font_size + 1.5).min(30.0),
                                            theme::font::sans_600(),
                                        ))
                                        .color(pal.ink),
                                )
                                .wrap(),
                            );
                        } else if let Some(item) = trimmed
                            .strip_prefix("- ")
                            .or_else(|| trimmed.strip_prefix("* "))
                        {
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(
                                    RichText::new("•")
                                        .size(font_size)
                                        .color(pal.accent),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(item).size(font_size).color(pal.ink),
                                    )
                                    .wrap(),
                                );
                            });
                        } else {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(trimmed).size(font_size).color(pal.ink),
                                )
                                .wrap(),
                            );
                        }
                    }
                } else {
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "No speaker notes for this slide yet. Click Edit (or double-click here) to add talking points, or compile Beamer notes with second screen enabled.",
                            )
                            .size(13.0)
                            .color(pal.muted),
                        )
                        .wrap(),
                    );
                }
            });
    }
}

pub(super) fn presenter_filmstrip(p: &mut Presentation, ui: &mut Ui, pal: &Palette, rect: Rect) {
    ui.painter().rect_filled(rect, 0, pal.surface);
    ui.painter().hline(
        rect.x_range(),
        rect.top() + 0.5,
        Stroke::new(1.0, pal.border),
    );
    let total = p.total();
    let pad_x = 12.0_f32.min(rect.width() * 0.15);
    let pad_y = 7.0_f32.min(rect.height() * 0.15);
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(pad_x, pad_y))));
    let mut picked = None;
    egui::ScrollArea::horizontal()
        .id_salt("presenter-filmstrip")
        .auto_shrink([false, false])
        .show(&mut c, |ui| {
            let gap = 10.0;
            let thumb_h = 58.0;
            let thumb_w = 94.0;
            let total_w = total as f32 * (thumb_w + gap);
            let (strip_rect, _) =
                ui.allocate_exact_size(vec2(total_w, thumb_h + 18.0), Sense::hover());
            let deck = p.deck_items();
            let scroll_to_active = std::mem::take(&mut p.filmstrip_scroll_pending);
            for (i, item) in deck.iter().copied().enumerate() {
                let slide_num = i + 1;
                let cell = Rect::from_min_size(
                    pos2(
                        strip_rect.left() + i as f32 * (thumb_w + gap),
                        strip_rect.top(),
                    ),
                    vec2(thumb_w, thumb_h + 18.0),
                );
                let is_cur = slide_num == p.page;
                if scroll_to_active && is_cur {
                    ui.scroll_to_rect(cell, Some(egui::Align::Center));
                }
                if !ui.is_rect_visible(cell) {
                    continue;
                }
                let thumb = Rect::from_min_size(cell.min, vec2(thumb_w, thumb_h));
                let resp = ui
                    .interact(cell, ui.scope_id().with(("fs", i)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let is_frz = p.frozen_page == Some(item);
                let rad = CornerRadius::same(theme::R);
                ui.painter().rect_filled(thumb, rad, pal.pdf_ground);
                if let Some((sr, _)) = p.draw_deck_item(ui, thumb.shrink(3.0), slide_num) {
                    p.paint_overlays(ui, sr, slide_num, false);
                }
                let stroke = if is_cur {
                    Stroke::new(2.0, pal.accent)
                } else if is_frz {
                    Stroke::new(2.0, pal.warn)
                } else if resp.hovered() {
                    Stroke::new(1.5, pal.border_strong)
                } else {
                    Stroke::new(1.0, pal.border)
                };
                ui.painter()
                    .rect_stroke(thumb, rad, stroke, StrokeKind::Inside);
                let has_ink = p.has_strokes_on_slide(slide_num);
                let has_note = p.effective_note(slide_num).is_some();
                let lbl = match item {
                    DeckItem::Whiteboard(_) => format!("{slide_num} · W"),
                    DeckItem::Pdf(_) => format!("{slide_num}"),
                };
                ui.painter().text(
                    pos2(cell.center().x, thumb.bottom() + 3.0),
                    Align2::CENTER_TOP,
                    lbl,
                    FontId::new(11.0, theme::font::mono_500()),
                    if is_cur { pal.accent_text } else { pal.muted },
                );
                let mut dot_x = thumb.right() - 6.0;
                if has_ink {
                    ui.painter()
                        .circle_filled(pos2(dot_x, thumb.top() + 6.0), 3.5, pal.error);
                    dot_x -= 9.0;
                }
                if has_note {
                    ui.painter()
                        .circle_filled(pos2(dot_x, thumb.top() + 6.0), 3.0, pal.accent);
                }
                if resp.clicked() {
                    picked = Some(slide_num);
                }
            }
        });
    if let Some(s) = picked {
        p.go(s as f64);
    }
}
