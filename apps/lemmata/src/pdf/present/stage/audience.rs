use super::*;

pub(super) fn audience_hud_rect(rect: Rect) -> Rect {
    let hud_h = 42.0_f32.min(rect.height().max(0.0));
    let hud_w = (rect.width() - 40.0).clamp(0.0, 476.0);
    Rect::from_center_size(
        pos2(
            rect.center().x,
            (rect.bottom() - 32.0).max(rect.top() + hud_h * 0.5),
        ),
        vec2(hud_w, hud_h),
    )
}

/// Floating bottom-center HUD pill on the audience screen on pointer hover, styled with Lemmata's
/// active `Palette`.
pub(super) fn audience_hud(
    p: &mut Presentation,
    ui: &mut Ui,
    pal: &Palette,
    hud: Rect,
    keep: &mut bool,
) {
    // Capture clicks on the pill surface before placing child buttons so gaps inside the HUD
    // never fall through to the slide-advance click handler underneath.
    let _pill_blocker = ui.interact(hud, ui.scope_id().with("audience-hud-bg"), Sense::click());
    let rad = CornerRadius::same(12);
    ui.painter().add(pal.shadow.as_shape(hud, rad));
    ui.painter().rect(
        hud,
        rad,
        pal.surface,
        Stroke::new(1.0, pal.border_strong),
        StrokeKind::Inside,
    );

    let mut c = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(hud.shrink2(vec2(10.0, 4.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    c.spacing_mut().item_spacing.x = 6.0;
    let total = p.total();

    if Button::icon(icons::CHEVRON_LEFT, "Previous slide")
        .size(Size::Sm)
        .enabled(p.page > 1)
        .show_icon(&mut c, pal)
        .on_hover_text("Previous slide")
        .clicked()
    {
        p.go(p.page as f64 - 1.0);
    }
    c.label(
        RichText::new(format!("{} / {}", p.audience_page(), total.max(1)))
            .font(FontId::new(12.5, theme::font::mono_500()))
            .color(pal.ink),
    );
    if Button::icon(icons::CHEVRON_RIGHT, "Next slide")
        .size(Size::Sm)
        .enabled(p.page < total)
        .show_icon(&mut c, pal)
        .on_hover_text("Next slide")
        .clicked()
    {
        p.go(p.page as f64 + 1.0);
    }
    widgets::bar_divider(&mut c, pal, theme::control::DIVIDER_H);
    if Button::new("Presenter")
        .with_icon(icons::PRESENTATION)
        .kind(if p.presenter {
            Kind::Default
        } else {
            Kind::Ghost
        })
        .on(p.presenter)
        .size(Size::Sm)
        .icon_size(14.0)
        .show(&mut c, pal)
        .on_hover_text("Open presenter view (P)")
        .clicked()
    {
        if p.presenter {
            p.close_presenter_console();
        } else {
            p.presenter = true;
        }
    }
    if Button::icon(icons::LAYOUT_GRID, "Slide overview (G)")
        .size(Size::Sm)
        .on(p.overview)
        .enabled(total > 0)
        .show_icon(&mut c, pal)
        .on_hover_text("Slide overview (G)")
        .clicked()
    {
        p.overview = !p.overview;
        p.invalidate_renders();
    }
    if Button::icon(icons::LOCATE, "Laser pointer (L)")
        .size(Size::Sm)
        .on(p.tool == StageTool::Laser)
        .show_icon(&mut c, pal)
        .on_hover_text("Click & hold on slide for laser pointer (L)")
        .clicked()
    {
        p.toggle_tool(StageTool::Laser);
    }
    if Button::icon(icons::PENCIL, "Annotate slide (D)")
        .size(Size::Sm)
        .on(p.tool == StageTool::Pen)
        .show_icon(&mut c, pal)
        .on_hover_text("Annotate slide (D)")
        .clicked()
    {
        p.toggle_tool(StageTool::Pen);
    }
    c.with_layout(egui::Layout::right_to_left(egui::Align::Center), |c| {
        if Button::icon(icons::X, "End presentation (Esc)")
            .size(Size::Sm)
            .ink(pal.error)
            .show_icon(c, pal)
            .on_hover_text("End presentation (Esc)")
            .clicked()
        {
            *keep = false;
        }
    });
}

/// Scrollable slide overview grid (`G`) with section titles and annotated-slide dots.
pub(super) fn overview_grid(p: &mut Presentation, ui: &mut Ui, pal: &Palette, rect: Rect) {
    ui.painter().rect_filled(rect, 0, pal.app);
    let total = p.total();
    let header_h = 50.0_f32.min(rect.height());
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), header_h));
    ui.painter().rect_filled(header, 0, pal.surface);
    ui.painter().hline(
        header.x_range(),
        header.bottom() - 0.5,
        Stroke::new(1.0, pal.border),
    );
    if header.width() >= 48.0 && header.height() >= 20.0 {
        let mut h = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(header.shrink2(vec2(18.0_f32.min(header.width() * 0.2), 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        h.spacing_mut().item_spacing.x = 10.0;
        icons::show(&mut h, icons::LAYOUT_GRID, 15.0, pal.accent);
        h.label(
            RichText::new(format!("Slide overview · {total} slides"))
                .font(FontId::new(14.0, theme::font::sans_600()))
                .color(pal.ink),
        );
        if header.width() >= 520.0 {
            h.label(
                RichText::new("Click or use arrows + Enter to jump · Esc to close")
                    .size(12.5)
                    .color(pal.muted),
            );
        }
        h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |h| {
            if Button::new("Close")
                .with_icon(icons::X)
                .kind(Kind::Default)
                .size(Size::Sm)
                .icon_size(14.0)
                .show(h, pal)
                .clicked()
            {
                p.overview = false;
            }
        });
    }

    // Optional clickable section quick-jump strip when the PDF has outline bookmarks.
    let deck_secs: Vec<(usize, String)> = p
        .deck_sections()
        .into_iter()
        .map(|(s, t)| (s, t.to_owned()))
        .collect();
    let sec_bar_h = if !deck_secs.is_empty() && rect.height() > header_h + 120.0 {
        38.0
    } else {
        0.0
    };
    if sec_bar_h > 0.0 {
        let sec_bar = Rect::from_min_size(
            pos2(rect.left(), header.bottom()),
            vec2(rect.width(), sec_bar_h),
        );
        ui.painter().rect_filled(sec_bar, 0, pal.surface_2);
        ui.painter().hline(
            sec_bar.x_range(),
            sec_bar.bottom() - 0.5,
            Stroke::new(1.0, pal.border),
        );
        let mut s_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(sec_bar.shrink2(vec2(18.0_f32.min(sec_bar.width() * 0.2), 4.0))),
        );
        let mut jump_to = None;
        egui::ScrollArea::horizontal()
            .id_salt("overview-sections-strip")
            .auto_shrink([false, false])
            .show(&mut s_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    widgets::label(ui, pal, "SECTIONS");
                    for &(slide, ref title) in &deck_secs {
                        let active = p.section_for_deck(p.page) == Some(title.as_str());
                        if Button::new(&format!("{slide} · {title}"))
                            .kind(if active { Kind::Default } else { Kind::Ghost })
                            .on(active)
                            .size(Size::Sm)
                            .show(ui, pal)
                            .clicked()
                        {
                            jump_to = Some(slide);
                        }
                    }
                });
            });
        if let Some(s) = jump_to {
            p.go(s as f64);
            p.overview = false;
            return;
        }
    }

    let body_outer = Rect::from_min_max(pos2(rect.left(), header.bottom() + sec_bar_h), rect.max);
    let pad = 18.0_f32.min(body_outer.width().min(body_outer.height()) * 0.25);
    let body = body_outer.shrink(pad);
    if body.width() < 24.0 || body.height() < 24.0 {
        return;
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
    let mut picked = None;
    let deck = p.deck_items();
    egui::ScrollArea::vertical()
        .id_salt("present-overview")
        .auto_shrink([false, false])
        .show(&mut child, |ui| {
            let w = ui.available_width().max(1.0);
            let gap = 16.0;
            let cols = (((w + gap) / 236.0).floor() as usize).clamp(1, 6);
            let cell_w = ((w - gap * (cols as f32 - 1.0)) / cols as f32).max(110.0);
            let thumb_h = cell_w * 0.60;
            let cell_h = thumb_h + 32.0;
            let rows = total.div_ceil(cols);
            let (grid_rect, _) =
                ui.allocate_exact_size(vec2(w, rows as f32 * (cell_h + gap)), Sense::hover());
            for (i, item) in deck.iter().copied().enumerate() {
                let (r, c) = (i / cols, i % cols);
                let cell = Rect::from_min_size(
                    grid_rect.min + vec2(c as f32 * (cell_w + gap), r as f32 * (cell_h + gap)),
                    vec2(cell_w, cell_h),
                );
                if !ui.is_rect_visible(cell) {
                    continue;
                }
                let slide_num = i + 1;
                let resp = ui
                    .interact(cell, ui.scope_id().with(("ov", i)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Button,
                        true,
                        format!("Slide {slide_num}"),
                    )
                });
                let thumb = Rect::from_min_size(cell.min, vec2(cell_w, thumb_h));
                let is_cur = slide_num == p.page;
                let is_frozen = p.frozen_page == Some(item);
                let rad = CornerRadius::same(theme::R_MD);
                ui.painter().add(pal.shadow_card.as_shape(thumb, rad));
                ui.painter().rect_filled(thumb, rad, pal.pdf_ground);
                if let Some((sr, _)) = p.draw_deck_item(ui, thumb.shrink(6.0), slide_num) {
                    p.paint_overlays(ui, sr, slide_num, false);
                }
                let stroke = if is_cur {
                    Stroke::new(2.0, pal.accent)
                } else if is_frozen {
                    Stroke::new(2.0, pal.warn)
                } else if resp.hovered() {
                    Stroke::new(1.5, pal.border_strong)
                } else {
                    Stroke::new(1.0, pal.card_hairline)
                };
                ui.painter()
                    .rect_stroke(thumb, rad, stroke, StrokeKind::Inside);

                if is_frozen {
                    let badge_g = ui.painter().layout_no_wrap(
                        "FROZEN".to_owned(),
                        FontId::new(9.5, theme::font::sans_600()),
                        pal.warn,
                    );
                    let badge_r = Rect::from_min_size(
                        pos2(thumb.left() + 6.0, thumb.top() + 6.0),
                        badge_g.size() + vec2(10.0, 5.0),
                    );
                    ui.painter()
                        .rect_filled(badge_r, CornerRadius::same(4), pal.warn_soft);
                    ui.painter()
                        .galley(badge_r.center() - badge_g.size() * 0.5, badge_g, pal.warn);
                }

                // Rehearsal duration pill in bottom-right of thumbnail when >= 1s recorded.
                let elapsed = p.slide_elapsed(slide_num);
                if elapsed >= 1.0 {
                    let tg = ui.painter().layout_no_wrap(
                        format_elapsed(elapsed),
                        FontId::new(10.0, theme::font::mono_500()),
                        pal.ink,
                    );
                    let tr = Rect::from_min_size(
                        pos2(
                            thumb.right() - tg.size().x - 14.0,
                            thumb.bottom() - tg.size().y - 10.0,
                        ),
                        tg.size() + vec2(8.0, 4.0),
                    );
                    ui.painter().rect(
                        tr,
                        CornerRadius::same(4),
                        pal.surface,
                        Stroke::new(1.0, pal.border),
                        StrokeKind::Inside,
                    );
                    ui.painter()
                        .galley(tr.center() - tg.size() * 0.5, tg, pal.ink);
                }

                let has_ink = p.has_strokes_on_slide(slide_num);
                let has_note = p.effective_note(slide_num).is_some();
                let dot_space = match (has_ink, has_note) {
                    (true, true) => 30.0,
                    (true, false) | (false, true) => 18.0,
                    (false, false) => 4.0,
                };
                let caption = match item {
                    DeckItem::Whiteboard(_) => format!("{slide_num} · Whiteboard"),
                    DeckItem::Pdf(idx) => match p.sections.get(&(idx + 1)) {
                        Some(sec) => format!("{slide_num} · {sec}"),
                        None => format!("Slide {slide_num}"),
                    },
                };
                let mut job = egui::text::LayoutJob::simple_singleline(
                    caption,
                    if is_cur {
                        FontId::new(12.0, theme::font::sans_600())
                    } else {
                        FontId::proportional(12.0)
                    },
                    if is_cur { pal.ink } else { pal.muted },
                );
                job.wrap.max_width = (cell_w - dot_space).max(10.0);
                job.wrap.max_rows = 1;
                job.wrap.overflow_character = Some('…');
                let g = ui.fonts_mut(|f| f.layout_job(job));
                ui.painter()
                    .galley(pos2(cell.left() + 2.0, thumb.bottom() + 6.0), g, pal.ink);
                let mut dot_x = cell.right() - 6.0;
                if has_ink {
                    ui.painter()
                        .circle_filled(pos2(dot_x, thumb.bottom() + 13.0), 3.5, pal.error);
                    dot_x -= 11.0;
                }
                if has_note {
                    ui.painter()
                        .circle_filled(pos2(dot_x, thumb.bottom() + 13.0), 3.5, pal.accent);
                }
                if resp.clicked() {
                    picked = Some(slide_num);
                }
            }
        });
    if let Some(slide) = picked {
        p.go(slide as f64);
        p.overview = false;
    }
}

pub(super) fn paint_pacing_bar(p: &Presentation, ui: &Ui, pal: &Palette, rect: Rect) {
    ui.painter().rect_filled(rect, 0, pal.border);
    let total = p.total();
    if total > 0 {
        let frac = (p.page as f32 / total as f32).clamp(0.0, 1.0);
        let fill_color = match p.timer.pace(p.store.target_minutes) {
            PaceState::Overtime => pal.error,
            PaceState::Warning => pal.warn,
            PaceState::OnPace | PaceState::Idle => pal.accent,
        };
        let fill = Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
        ui.painter().rect_filled(fill, 0, fill_color);
    }
    if let Some(mins) = p.store.target_minutes.filter(|&m| m > 0) {
        let time_frac = (p.timer.elapsed() / (mins as f64 * 60.0)).clamp(0.0, 1.0) as f32;
        let x = rect.left() + rect.width() * time_frac;
        let marker = Rect::from_center_size(pos2(x, rect.center().y), vec2(4.0, 7.0));
        let col = match p.timer.pace(Some(mins)) {
            PaceState::Overtime => pal.error,
            PaceState::Warning => pal.warn,
            _ => pal.ok,
        };
        ui.painter().rect_filled(marker, CornerRadius::same(2), col);
    }
}
