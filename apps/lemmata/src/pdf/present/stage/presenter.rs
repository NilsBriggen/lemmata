use super::*;

/// Top workspace-style header on `pal.app`: Live status + Sections left | Timer center | Utilities & clock right.
pub(super) fn presenter_header(
    p: &mut Presentation,
    ui: &mut Ui,
    pal: &Palette,
    head: Rect,
) -> (Option<Rect>, Option<Rect>, Option<Rect>) {
    let mut target_anchor = None;
    let mut export_anchor = None;
    let mut sections_anchor = None;
    if head.width() < 48.0 || head.height() < 20.0 {
        return (None, None, None);
    }
    let compact = head.width() < 860.0;
    let total = p.total();
    let pad_x = 14.0_f32.min(head.width() * 0.15);
    let inner = head.shrink2(vec2(pad_x, 0.0));

    // Right zone: Wall clock (+ ETA), Fullscreen, Shortcuts (?), Save PDF.
    let now = chrono::Local::now();
    let clock = now.format("%H:%M").to_string();
    let show_eta = head.width() >= 1060.0;
    let eta = show_eta
        .then(|| {
            p.store.target_minutes.filter(|&m| m > 0).map(|mins| {
                let rem = (mins as f64 * 60.0 - p.timer.elapsed()).max(0.0) as i64;
                let end = now + chrono::Duration::seconds(rem);
                format!("Ends {}", end.format("%H:%M"))
            })
        })
        .flatten();
    let ann_count = p.store.annotated_slide_count();
    let show_save_text = head.width() >= 900.0;
    let right_w = (if show_save_text {
        if eta.is_some() { 320.0_f32 } else { 256.0_f32 }
    } else if head.width() >= 540.0 {
        172.0_f32
    } else {
        104.0_f32
    })
    .min(inner.width());
    let right_rect = Rect::from_min_max(pos2(inner.right() - right_w, inner.top()), inner.max);
    {
        let mut r_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        r_ui.set_clip_rect(right_rect);
        r_ui.spacing_mut().item_spacing.x = theme::control::GAP_NARROW;
        r_ui.label(
            RichText::new(&clock)
                .font(FontId::new(14.0, theme::font::mono_500()))
                .color(pal.ink),
        );
        if let Some(eta_text) = eta {
            r_ui.label(
                RichText::new(eta_text)
                    .font(FontId::monospace(11.5))
                    .color(pal.muted),
            );
        }
        if head.width() >= 540.0 {
            widgets::bar_divider(&mut r_ui, pal, theme::control::DIVIDER_H);
            let fs_tip = if p.swapped_viewports {
                "Toggle audience window fullscreen"
            } else {
                "Toggle presenter fullscreen"
            };
            if Button::icon(icons::MONITOR, "Toggle presenter fullscreen")
                .size(Size::Sm)
                .on(p.presenter_fullscreen)
                .show_icon(&mut r_ui, pal)
                .on_hover_text(fs_tip)
                .clicked()
            {
                p.toggle_presenter_fullscreen();
            }
            if Button::icon(icons::INFO, "Presenter shortcuts (?)")
                .size(Size::Sm)
                .on(p.shortcuts_open)
                .show_icon(&mut r_ui, pal)
                .on_hover_text("Presenter shortcuts (?)")
                .clicked()
            {
                p.shortcuts_open = !p.shortcuts_open;
                if p.shortcuts_open {
                    p.target_menu_open = false;
                    p.export_menu_open = false;
                    p.view_menu_open = false;
                    p.sections_menu_open = false;
                }
            }
            let save_lbl = if ann_count > 0 {
                format!("Save PDF ({ann_count})")
            } else {
                "Save PDF".into()
            };
            let save_active = p.export_menu_open || ann_count > 0;
            let sr = if show_save_text {
                Button::new(&save_lbl)
                    .with_icon(icons::DOWNLOAD)
                    .kind(if save_active {
                        Kind::Default
                    } else {
                        Kind::Ghost
                    })
                    .on(save_active)
                    .size(Size::Sm)
                    .icon_size(14.0)
                    .enabled(total > 0)
                    .show(&mut r_ui, pal)
            } else {
                Button::icon(icons::DOWNLOAD, "Save PDF")
                    .size(Size::Sm)
                    .on(save_active)
                    .enabled(total > 0)
                    .show_icon(&mut r_ui, pal)
            }
            .on_hover_text("Save slides with annotations and speaker notes as a PDF");
            export_anchor = Some(sr.rect);
            if sr.clicked() {
                p.export_menu_open = !p.export_menu_open;
                p.target_menu_open = false;
                p.view_menu_open = false;
                p.sections_menu_open = false;
            }
        }
    }

    // Center & Left geometry: mathematically disjoint at every viewport width.
    let center_w = if compact { 220.0 } else { 240.0 };
    let left_min_w = if compact { 82.0 } else { 126.0 };
    let gap = 8.0;
    let center_min_x = inner.left() + left_min_w + gap;
    let center_max_x = right_rect.left() - gap;
    let center_rect = if center_max_x - center_min_x >= center_w {
        let ideal_left = head.center().x - center_w * 0.5;
        let left = ideal_left.clamp(center_min_x, center_max_x - center_w);
        Some(Rect::from_min_size(
            pos2(left, inner.top()),
            vec2(center_w, inner.height()),
        ))
    } else {
        None
    };

    // Left zone: Live / Screen status chip + optional section title.
    let left_right = center_rect
        .map(|c| c.left() - gap)
        .unwrap_or(right_rect.left() - gap)
        .max(inner.left());
    let left_rect = Rect::from_min_max(inner.min, pos2(left_right, inner.bottom()));
    if left_rect.width() >= 48.0 {
        let mut l_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(left_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        l_ui.set_clip_rect(left_rect);
        l_ui.spacing_mut().item_spacing.x = 8.0;

        match p.screen {
            ScreenMode::Blackout => {
                if widgets::chip_button(
                    &mut l_ui,
                    pal,
                    Some(icons::MOON),
                    if compact {
                        "Blackout"
                    } else {
                        "Blackout · Resume"
                    },
                    "Resume from blackout",
                    ChipTone::Error,
                )
                .on_hover_text("Audience screen is black · click or press B to resume")
                .clicked()
                {
                    p.set_screen(ScreenMode::Normal);
                }
            }
            ScreenMode::Whiteout => {
                if widgets::chip_button(
                    &mut l_ui,
                    pal,
                    Some(icons::SUN),
                    if compact {
                        "Whiteout"
                    } else {
                        "Whiteout · Resume"
                    },
                    "Resume from whiteout",
                    ChipTone::Warn,
                )
                .on_hover_text("Audience screen is white · click or press W to resume")
                .clicked()
                {
                    p.set_screen(ScreenMode::Normal);
                }
            }
            ScreenMode::Normal => {
                if let Some(fp) = p.frozen_deck_page() {
                    if widgets::chip_button(
                        &mut l_ui,
                        pal,
                        Some(icons::PIN),
                        &format!("Frozen · {fp}"),
                        "Unfreeze audience slide",
                        ChipTone::Warn,
                    )
                    .on_hover_text(
                        "Audience is locked on this slide · click or press F to unfreeze",
                    )
                    .clicked()
                    {
                        p.frozen_page = None;
                    }
                } else {
                    live_status_chip(
                        &mut l_ui,
                        pal,
                        if left_rect.width() >= 132.0 {
                            "Live on stage"
                        } else {
                            "Live"
                        },
                    );
                }
            }
        }

        if left_rect.width() >= 210.0
            && p.frozen_page.is_none()
            && p.screen == ScreenMode::Normal
            && !p.sections.is_empty()
        {
            let sec_lbl = p
                .section_for_deck(p.page)
                .map(|s| {
                    let chars: Vec<char> = s.chars().collect();
                    if chars.len() > 22 {
                        let cut: String = chars[..21].iter().collect();
                        format!("{cut}…")
                    } else {
                        s.to_owned()
                    }
                })
                .unwrap_or_else(|| "Sections".into());
            let sr = Button::new(&sec_lbl)
                .trailing_icon(icons::CHEVRON_DOWN)
                .kind(if p.sections_menu_open {
                    Kind::Default
                } else {
                    Kind::Ghost
                })
                .on(p.sections_menu_open)
                .size(Size::Sm)
                .icon_size(12.5)
                .show(&mut l_ui, pal)
                .on_hover_text("Jump to section or appendix (Shift+← / Shift+→)");
            sections_anchor = Some(sr.rect);
            if sr.clicked() {
                p.sections_menu_open = !p.sections_menu_open;
                p.target_menu_open = false;
                p.export_menu_open = false;
                p.view_menu_open = false;
            }
        }
    }

    // Center zone: Timer (click to toggle Elapsed/Remaining), Start/Pause, Reset, Target.
    if let Some(center_rect) = center_rect {
        let mut m = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(center_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        m.set_clip_rect(center_rect);
        m.spacing_mut().item_spacing.x = theme::control::GAP_NARROW;
        let pace = p.timer.pace(p.store.target_minutes);
        let timer_color = match pace {
            PaceState::Idle => pal.ink,
            PaceState::OnPace => pal.ink,
            PaceState::Warning => pal.warn,
            PaceState::Overtime => pal.error,
        };
        let readout = p.timer_readout();
        let mut switch_mode = false;
        m.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let t_resp = ui
                .add(
                    egui::Label::new(
                        RichText::new(&readout.text)
                            .font(FontId::new(
                                if compact { 16.5 } else { 19.0 },
                                theme::font::mono_500(),
                            ))
                            .color(timer_color),
                    )
                    .sense(Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("Click to switch between elapsed time and countdown");
            switch_mode |= t_resp.clicked();
            // What the digits count, in words: the mode is visible, not a hidden click target.
            let caption_color = match readout.caption {
                "OVERTIME" => pal.error,
                _ => pal.muted,
            };
            let switch_label = if p.store.countdown {
                "Switch to elapsed time"
            } else {
                "Switch to countdown"
            };
            let c_resp = ui
                .add(
                    egui::Label::new(
                        RichText::new(readout.caption)
                            .font(FontId::new(9.5, theme::font::sans_600()))
                            .color(caption_color),
                    )
                    .sense(Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(if p.store.target_minutes.is_some_and(|m| m > 0) {
                    switch_label
                } else {
                    "Choose a talk length to count down"
                });
            c_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    format!("{switch_label} (now {})", readout.caption.to_lowercase()),
                )
            });
            switch_mode |= c_resp.clicked();
        });
        if switch_mode {
            p.toggle_timer_mode();
        }
        m.add_space(2.0);
        let start_lbl = if p.timer.running {
            "Pause"
        } else if p.timer.started.is_some() {
            "Resume"
        } else {
            "Start"
        };
        if Button::new(start_lbl)
            .kind(if p.timer.running {
                Kind::Default
            } else {
                Kind::Primary
            })
            .size(Size::Sm)
            .show(&mut m, pal)
            .on_hover_text("Start or pause timer (T)")
            .clicked()
        {
            p.toggle_timer();
        }
        if Button::icon(icons::ROTATE_CCW, "Reset timer (R)")
            .size(Size::Sm)
            .show_icon(&mut m, pal)
            .on_hover_text("Reset timer (R)")
            .clicked()
        {
            p.reset_timer();
        }
        let target_lbl = match p.store.target_minutes {
            Some(mins) if mins > 0 => format!("{mins} min talk"),
            _ => "Talk length".into(),
        };
        let target_on = p.target_menu_open || p.store.target_minutes.is_some();
        let tr = Button::new(&target_lbl)
            .kind(if target_on {
                Kind::Default
            } else {
                Kind::Ghost
            })
            .on(target_on)
            .size(Size::Sm)
            .show(&mut m, pal)
            .on_hover_text("Set target talk duration for countdown & pacing");
        target_anchor = Some(tr.rect);
        if tr.clicked() {
            p.target_menu_open = !p.target_menu_open;
            p.export_menu_open = false;
            p.view_menu_open = false;
            p.sections_menu_open = false;
        }
    }

    (target_anchor, export_anchor, sections_anchor)
}

/// Customizable three-pane horizontal stage: [Speaker Notes] | Current Slide | [Next Slide].
/// Hiding Speaker Notes or Next Slide immediately expands Current Slide across the reclaimed space.
pub(super) fn presenter_stage(p: &mut Presentation, ui: &mut Ui, pal: &Palette, main: Rect) {
    if main.width() < 24.0 || main.height() < 24.0 {
        return;
    }
    if let Some(e) = &p.error {
        ui.painter().text(
            main.left_top() + vec2(20.0, 20.0),
            Align2::LEFT_TOP,
            e,
            FontId::proportional(14.0),
            pal.error,
        );
        return;
    }

    let total = p.total();
    let cur_notes = match p.deck_item(p.page) {
        Some(DeckItem::Pdf(idx)) => p.page_regions(idx).1,
        _ => None,
    };

    // Hide side panels gracefully on extreme tiny viewports so the center slide always stays usable.
    let show_notes = p.notes_visible() && main.width() >= 480.0;
    let show_next = p.store.show_next && main.width() >= 420.0;
    let split_gap = 10.0_f32.min(main.width() * 0.08);
    let gaps = (if show_notes { 1 } else { 0 }) + (if show_next { 1 } else { 0 });
    let avail_w = (main.width() - split_gap * gaps as f32).max(1.0);
    let min_center = (avail_w * 0.36).min(300.0);

    let notes_w = if show_notes {
        let max_n = (avail_w - min_center - if show_next { 160.0 } else { 0.0 }).max(140.0);
        (avail_w * p.store.notes_width).clamp(170.0_f32.min(max_n), max_n)
    } else {
        0.0
    };
    let next_w = if show_next {
        let max_nx = (avail_w - notes_w - min_center).max(120.0);
        (avail_w * p.store.next_width).clamp(150.0_f32.min(max_nx), max_nx)
    } else {
        0.0
    };
    let cur_w = (avail_w - notes_w - next_w).max(1.0);

    let mut x = main.left();
    let (left_is_notes, left_w, right_w) = if p.store.notes_on_right {
        (false, next_w, notes_w)
    } else {
        (true, notes_w, next_w)
    };
    let show_left = left_w > 0.0;
    let show_right = right_w > 0.0;

    let left_rect = if show_left {
        let r = Rect::from_min_size(pos2(x, main.top()), vec2(left_w, main.height()));
        x = r.right();
        Some(r)
    } else {
        None
    };
    let left_split = if show_left {
        let r = Rect::from_min_size(pos2(x, main.top()), vec2(split_gap, main.height()));
        x = r.right();
        Some(r)
    } else {
        None
    };
    let cur_rect = Rect::from_min_size(pos2(x, main.top()), vec2(cur_w, main.height()));
    x = cur_rect.right();
    let right_split = if show_right {
        let r = Rect::from_min_size(pos2(x, main.top()), vec2(split_gap, main.height()));
        x = r.right();
        Some(r)
    } else {
        None
    };
    let right_rect = if show_right {
        Some(Rect::from_min_max(pos2(x, main.top()), main.max))
    } else {
        None
    };

    // Draggable left splitter.
    if let Some(l_split) = left_split {
        let resp = ui
            .interact(
                l_split,
                ui.scope_id().with("pres-left-split"),
                Sense::drag(),
            )
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        if resp.dragged() && avail_w > 320.0 {
            let next_frac = (left_w + resp.drag_delta().x) / avail_w;
            if left_is_notes {
                p.store.notes_width = next_frac.clamp(0.16, 0.40);
            } else {
                p.store.next_width = next_frac.clamp(0.14, 0.36);
            }
            p.mark_store_dirty();
        }
        if resp.hovered() || resp.dragged() {
            let grip =
                Rect::from_center_size(l_split.center(), vec2(3.0, 44.0_f32.min(l_split.height())));
            ui.painter()
                .rect_filled(grip, CornerRadius::same(2), pal.accent);
        }
    }

    // Draggable right splitter.
    if let Some(r_split) = right_split {
        let resp = ui
            .interact(
                r_split,
                ui.scope_id().with("pres-right-split"),
                Sense::drag(),
            )
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        if resp.dragged() && avail_w > 320.0 {
            let next_frac = (right_w - resp.drag_delta().x) / avail_w;
            if left_is_notes {
                p.store.next_width = next_frac.clamp(0.14, 0.36);
            } else {
                p.store.notes_width = next_frac.clamp(0.16, 0.40);
            }
            p.mark_store_dirty();
        }
        if resp.hovered() || resp.dragged() {
            let grip =
                Rect::from_center_size(r_split.center(), vec2(3.0, 44.0_f32.min(r_split.height())));
            ui.painter()
                .rect_filled(grip, CornerRadius::same(2), pal.accent);
        }
    }

    let (notes_rect, next_rect) = if left_is_notes {
        (left_rect, right_rect)
    } else {
        (right_rect, left_rect)
    };

    // Speaker Notes Card (when visible).
    if let Some(nr) = notes_rect {
        presenter_notes_card(p, ui, pal, nr, cur_notes, total);
    }

    // Center pane: Hero Current Slide Card.
    presenter_current_card(p, ui, pal, cur_rect, total);

    // Next Slide Preview Card (when visible).
    if let Some(nx) = next_rect {
        presenter_next_card(p, ui, pal, nx, total);
    }
}

/// Recessed segmented-style toggle track (`pal.surface_3`) for Laser, Spotlight, Zoom, Pen, and
/// Highlighter. Clicking an already active tool toggles it back off (`StageTool::None`).
pub(super) fn stage_tools_track(p: &mut Presentation, ui: &mut Ui, pal: &Palette, icon_only: bool) {
    let tools = [
        (
            StageTool::Laser,
            icons::LOCATE,
            "Laser",
            "Click & hold on slide for synced red laser pointer (L)",
        ),
        (
            StageTool::Spotlight,
            icons::SUN,
            "Spotlight",
            "Click & hold on slide to spotlight a region (S)",
        ),
        (
            StageTool::Zoom,
            icons::ZOOM_IN,
            "Zoom",
            "Click & hold on slide to magnify plots or equations (Z)",
        ),
        (
            StageTool::Pen,
            icons::PENCIL,
            "Pen",
            "Draw ink annotations · hold Shift for straight lines (D)",
        ),
        (
            StageTool::Highlighter,
            icons::SQUARE_PEN,
            "Highlight",
            "Translucent highlighter · hold Shift for straight underlines (U)",
        ),
    ];
    let font = FontId::new(12.0, theme::font::sans_500());
    let galleys: Vec<_> = tools
        .iter()
        .map(|(_, _, lbl, _)| {
            let txt = if icon_only {
                String::new()
            } else {
                (*lbl).to_owned()
            };
            ui.painter()
                .layout_no_wrap(txt, font.clone(), Color32::PLACEHOLDER)
        })
        .collect();
    let widths: Vec<f32> = galleys
        .iter()
        .map(|g| {
            if icon_only {
                26.0
            } else {
                16.0 + 13.5 + 4.5 + g.size().x
            }
        })
        .collect();
    let total_w = widths.iter().sum::<f32>() + 2.0 * (tools.len() as f32 - 1.0) + 6.0;
    let (track, _) = ui.allocate_exact_size(vec2(total_w, 30.0), Sense::hover());
    let painter = ui.painter().clone();
    painter.rect_filled(track, CornerRadius::same(theme::R_MD), pal.surface_3);

    let mut x = track.left() + 3.0;
    let mut toggled = None;
    for (((tool, icon, lbl, tip), galley), w) in tools.iter().zip(galleys).zip(&widths) {
        let rect = Rect::from_min_size(pos2(x, track.top() + 3.0), vec2(*w, 24.0));
        let resp = ui
            .interact(
                rect,
                ui.scope_id().with(("stage-tool", *lbl)),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(*tip);
        let on = p.tool == *tool;
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, *lbl));
        let hovered = resp.hovered();
        if on {
            painter.add(pal.shadow_card.as_shape(rect, CornerRadius::same(theme::R)));
            painter.rect(
                rect,
                CornerRadius::same(theme::R),
                pal.surface,
                Stroke::new(1.0, pal.card_hairline),
                StrokeKind::Inside,
            );
        } else if hovered {
            painter.rect_filled(rect, CornerRadius::same(theme::R), pal.surface_2);
        }
        let icon_col = if on {
            match tool {
                StageTool::Laser => theme::fixed::stage::LASER,
                StageTool::Spotlight => pal.warn,
                StageTool::Zoom => pal.accent,
                StageTool::Pen | StageTool::Highlighter => p.pen_color.color32(),
                StageTool::None => pal.accent,
            }
        } else if hovered {
            pal.ink
        } else {
            pal.muted
        };
        let text_col = if on || hovered { pal.ink } else { pal.muted };
        if icon_only {
            icons::paint(
                &painter,
                Rect::from_center_size(rect.center(), vec2(13.5, 13.5)),
                icon,
                icon_col,
            );
        } else {
            let cx = rect.left() + 8.0;
            icons::paint(
                &painter,
                Rect::from_min_size(pos2(cx, rect.center().y - 6.75), vec2(13.5, 13.5)),
                icon,
                icon_col,
            );
            painter.galley(
                pos2(cx + 13.5 + 4.5, rect.center().y - galley.size().y * 0.5),
                galley,
                text_col,
            );
        }
        widgets::focus_ring(ui, &resp, rect, pal, theme::R);
        if resp.clicked() {
            toggled = Some(*tool);
        }
        x += w + 2.0;
    }
    if let Some(tool) = toggled {
        p.toggle_tool(tool);
    }
}

/// Three-zone Pitch-inspired transport footer on `pal.surface`:
/// Left: View popover + Overview + audience screen toggles | Center: < 1 / N > | Right: End presentation.
pub(super) fn presenter_footer(
    p: &mut Presentation,
    ui: &mut Ui,
    pal: &Palette,
    foot: Rect,
    keep: &mut bool,
) -> Option<Rect> {
    let mut view_anchor = None;
    ui.painter().rect_filled(foot, 0, pal.surface);
    ui.painter().hline(
        foot.x_range(),
        foot.top() + 0.5,
        Stroke::new(1.0, pal.border),
    );
    if foot.width() < 48.0 || foot.height() < 20.0 {
        return None;
    }

    let total = p.total();
    let pad_x = 14.0_f32.min(foot.width() * 0.15);
    let inner = foot.shrink2(vec2(pad_x, 0.0));
    let show_end_full = foot.width() >= 480.0;
    let right_w = (if show_end_full { 142.0 } else { 64.0_f32 }).min(inner.width());
    let right_rect = Rect::from_min_max(pos2(inner.right() - right_w, inner.top()), inner.max);

    // Right zone: End presentation.
    {
        let mut r_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        r_ui.set_clip_rect(right_rect);
        if end_presentation_btn(&mut r_ui, pal, !show_end_full).clicked() {
            *keep = false;
        }
    }

    // Center transport zone: <  1 / N  >  [+ blank slide] (mathematically disjoint from left and right).
    let show_blank_btn = foot.width() >= 760.0;
    let center_w = if show_blank_btn { 184.0 } else { 148.0 };
    let left_min_w = 72.0;
    let gap = 8.0;
    let center_min_x = inner.left() + left_min_w + gap;
    let center_max_x = right_rect.left() - gap;
    let center_rect = if center_max_x - center_min_x >= center_w {
        let ideal_left = foot.center().x - center_w * 0.5;
        let left = ideal_left.clamp(center_min_x, center_max_x - center_w);
        Some(Rect::from_min_size(
            pos2(left, inner.top()),
            vec2(center_w, inner.height()),
        ))
    } else {
        None
    };

    if let Some(cr) = center_rect {
        let mut c = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(cr)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        c.set_clip_rect(cr);
        c.spacing_mut().item_spacing.x = theme::control::GAP_NARROW;
        let content_w = if show_blank_btn { 172.0 } else { 134.0 };
        let pad_left = ((cr.width() - content_w) * 0.5).max(0.0);
        if pad_left > 0.0 {
            c.add_space(pad_left);
        }
        if Button::icon(icons::CHEVRON_LEFT, "Back")
            .kind(Kind::Default)
            .size(Size::Sm)
            .enabled(p.page > 1)
            .show_icon(&mut c, pal)
            .on_hover_text("Previous slide (←)")
            .clicked()
        {
            p.go(p.page as f64 - 1.0);
        }
        if p.editing_slide_jump {
            let resp = c.add(
                egui::TextEdit::singleline(&mut p.slide_jump_text)
                    .desired_width(52.0)
                    .font(FontId::new(13.0, theme::font::mono_500()))
                    .hint_text("1.."),
            );
            resp.request_focus();
            let commit = c.input(|i| i.key_pressed(egui::Key::Enter)) || resp.lost_focus();
            if commit {
                if let Ok(n) = p.slide_jump_text.trim().parse::<usize>() {
                    p.go(n as f64);
                }
                p.editing_slide_jump = false;
            }
        } else {
            let slide_lbl = format!(
                "{} / {}",
                p.page,
                if total > 0 {
                    total.to_string()
                } else {
                    "…".into()
                }
            );
            if slide_counter_pill(&mut c, pal, &slide_lbl, total == 0)
                .on_hover_text("Click or type slide number + Enter to jump")
                .clicked()
            {
                p.editing_slide_jump = true;
                p.slide_jump_text = p.page.to_string();
            }
        }
        if Button::icon(icons::CHEVRON_RIGHT, "Next")
            .kind(Kind::Default)
            .size(Size::Sm)
            .enabled(p.page < total)
            .show_icon(&mut c, pal)
            .on_hover_text("Next slide (→)")
            .clicked()
        {
            p.go(p.page as f64 + 1.0);
        }
        if show_blank_btn {
            c.add_space(4.0);
            if Button::icon(icons::FILE_PLUS, "Add blank whiteboard slide (K)")
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .show_icon(&mut c, pal)
                .on_hover_text("Insert a blank drawable whiteboard slide after this slide (K)")
                .clicked()
            {
                p.insert_whiteboard_after_current();
            }
        }
    }

    // Left zone: View popover + Overview + Blackout / Whiteout / Freeze.
    let left_right = center_rect
        .map(|c| c.left() - gap)
        .unwrap_or(right_rect.left() - gap)
        .max(inner.left());
    let left_rect = Rect::from_min_max(inner.min, pos2(left_right, inner.bottom()));
    if left_rect.width() >= 36.0 {
        let mut l = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(left_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        l.set_clip_rect(left_rect);
        l.spacing_mut().item_spacing.x = 4.0;

        let show_view_text = left_rect.width() >= 110.0;
        let vr = if show_view_text {
            Button::new("View")
                .with_icon(icons::LAYOUT_TEMPLATE)
                .kind(if p.view_menu_open {
                    Kind::Default
                } else {
                    Kind::Ghost
                })
                .on(p.view_menu_open)
                .size(Size::Sm)
                .icon_size(14.0)
                .show(&mut l, pal)
        } else {
            Button::icon(icons::LAYOUT_TEMPLATE, "View")
                .size(Size::Sm)
                .on(p.view_menu_open)
                .show_icon(&mut l, pal)
        }
        .on_hover_text("Customize visible panels (Speaker notes, Next slide, Filmstrip)");
        view_anchor = Some(vr.rect);
        if vr.clicked() {
            p.view_menu_open = !p.view_menu_open;
            p.target_menu_open = false;
            p.export_menu_open = false;
            p.sections_menu_open = false;
        }

        if left_rect.width() >= 148.0 {
            let show_ov_text = left_rect.width() >= 250.0;
            let ov_resp = if show_ov_text {
                Button::new("Overview")
                    .with_icon(icons::LAYOUT_GRID)
                    .kind(if p.overview {
                        Kind::Default
                    } else {
                        Kind::Ghost
                    })
                    .on(p.overview)
                    .size(Size::Sm)
                    .icon_size(14.0)
                    .enabled(total > 0)
                    .show(&mut l, pal)
            } else {
                Button::icon(icons::LAYOUT_GRID, "Overview")
                    .size(Size::Sm)
                    .on(p.overview)
                    .enabled(total > 0)
                    .show_icon(&mut l, pal)
            }
            .on_hover_text("Toggle slide overview grid (G)");
            if ov_resp.clicked() {
                p.overview = !p.overview;
                if p.overview {
                    p.commit_editing_notes();
                    p.editing_slide_jump = false;
                }
                p.invalidate_renders();
            }
        }

        if left_rect.width() >= 210.0 {
            widgets::bar_divider(&mut l, pal, theme::control::DIVIDER_H);
            let show_screen_labels = left_rect.width() >= 430.0;

            let blackout_on = p.screen == ScreenMode::Blackout;
            let black_btn = if show_screen_labels {
                let mut b = Button::new(if blackout_on { "Resume" } else { "Blackout" })
                    .with_icon(icons::MOON)
                    .kind(Kind::Ghost)
                    .on(blackout_on)
                    .size(Size::Sm)
                    .icon_size(14.0);
                if blackout_on {
                    b = b.fill(pal.error_soft).ink(pal.error);
                }
                b.show(&mut l, pal)
            } else {
                let mut b = Button::icon(icons::MOON, "Blackout")
                    .size(Size::Sm)
                    .on(blackout_on);
                if blackout_on {
                    b = b.fill(pal.error_soft).ink(pal.error);
                }
                b.show_icon(&mut l, pal)
            }
            .on_hover_text("Toggle black audience screen (B or .)");
            if black_btn.clicked() {
                p.toggle_blackout();
            }

            let whiteout_on = p.screen == ScreenMode::Whiteout;
            let white_btn = if show_screen_labels {
                let mut b = Button::new("Whiteout")
                    .with_icon(icons::SUN)
                    .kind(Kind::Ghost)
                    .on(whiteout_on)
                    .size(Size::Sm)
                    .icon_size(14.0);
                if whiteout_on {
                    b = b.fill(pal.warn_soft).ink(pal.warn);
                }
                b.show(&mut l, pal)
            } else {
                let mut b = Button::icon(icons::SUN, "Whiteout")
                    .size(Size::Sm)
                    .on(whiteout_on);
                if whiteout_on {
                    b = b.fill(pal.warn_soft).ink(pal.warn);
                }
                b.show_icon(&mut l, pal)
            }
            .on_hover_text("Toggle white audience screen (W)");
            if white_btn.clicked() {
                p.toggle_whiteout();
            }

            let freeze_on = p.frozen_page.is_some();
            let freeze_btn = if show_screen_labels {
                let mut b = Button::new(if freeze_on { "Unfreeze" } else { "Freeze" })
                    .with_icon(icons::PIN)
                    .kind(Kind::Ghost)
                    .on(freeze_on)
                    .size(Size::Sm)
                    .icon_size(14.0)
                    .enabled(total > 0);
                if freeze_on {
                    b = b.fill(pal.warn_soft).ink(pal.warn);
                }
                b.show(&mut l, pal)
            } else {
                let mut b = Button::icon(icons::PIN, "Freeze")
                    .size(Size::Sm)
                    .on(freeze_on)
                    .enabled(total > 0);
                if freeze_on {
                    b = b.fill(pal.warn_soft).ink(pal.warn);
                }
                b.show_icon(&mut l, pal)
            }
            .on_hover_text("Hold audience on current slide while browsing freely (F)");
            if freeze_btn.clicked() {
                p.toggle_freeze();
            }
        }
    }

    view_anchor
}
