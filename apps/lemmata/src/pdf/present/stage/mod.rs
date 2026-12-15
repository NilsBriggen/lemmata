//! Audience stage, Slide Overview Grid, and Lemmata-themed Presenter Console UI.

mod audience;
#[allow(unused_imports)]
use audience::*;
mod presenter;
#[allow(unused_imports)]
use presenter::*;
mod cards;
#[allow(unused_imports)]
use cards::*;
mod popovers;
#[allow(unused_imports)]
use popovers::*;
mod bits;
use super::data::{
    DeckItem, NOTES_FONT_MAX, NOTES_FONT_MIN, PaceState, PenColor, Region, ScreenMode, StageTool,
    StrokeSize, format_elapsed, next_preview_height, step_notes_font,
};
#[allow(unused_imports)]
use bits::*;

use super::{PresentAction, Presentation, apply_local_palette_style};

use crate::icons::{self, Icon};

use crate::theme::{self, Palette};

use crate::widgets::{self, Button, ChipTone, Kind, Size};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};

/// Renders the full-screen audience presentation surface.
pub(super) fn audience_ui(
    p: &mut Presentation,
    ctx: &egui::Context,
    pal: &Palette,
    keep: &mut bool,
) {
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("presentation"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, r) = ui.allocate_exact_size(screen.size(), Sense::click());
            let aud_page = p.audience_page();
            r.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Image,
                    true,
                    format!("Slide {} of {}", aud_page, p.total()),
                )
            });

            let bg = match p.screen {
                ScreenMode::Whiteout => Color32::WHITE,
                ScreenMode::Normal | ScreenMode::Blackout => Color32::BLACK,
            };
            ui.painter().rect_filled(rect, 0, bg);

            let hud_rect = audience_hud_rect(rect);
            let ptr_pos = ui.input(|i| i.pointer.hover_pos().or_else(|| i.pointer.interact_pos()));
            let pointer_in_window = ptr_pos.is_some_and(|pos| rect.contains(pos));
            let pointer_in_hud = ptr_pos.is_some_and(|pos| hud_rect.contains(pos));
            let since_move = ui.input(|i| i.pointer.time_since_last_movement());
            let recently_moved = pointer_in_window && since_move <= 2.2;
            let primary_down = ui.input(|i| i.pointer.primary_down());
            let press_in_hud = ui.input(|i| {
                i.pointer
                    .press_origin()
                    .is_some_and(|origin| hud_rect.contains(origin))
            });
            // Suppress the bottom HUD while any stage pointer or drawing tool is actively held or
            // dragging on the audience stage so it never interrupts pointing near the bottom edge
            // (`BUG-176`).
            let tool_active_on_audience = p.active_stroke.is_some()
                || (p.pointer_uv.is_some() && p.pointer_source == Some("audience-stage"))
                || (p.tool != StageTool::None && primary_down && !press_in_hud);
            let show_hud = !p.overview
                && !p.shortcuts_open
                && if p.tool == StageTool::None {
                    pointer_in_hud || recently_moved
                } else {
                    !tool_active_on_audience && pointer_in_hud
                };

            let mut consumed_by_tool = false;
            if p.overview && p.total() > 0 {
                overview_grid(p, ui, pal, rect);
            } else if p.screen != ScreenMode::Normal {
                // Audience sees pure black or pure white screen.
            } else if let Some(e) = &p.error {
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    e,
                    FontId::proportional(14.0),
                    theme::fixed::stage::CAPTION,
                );
            } else if p.total() > 0
                && let Some((slide_rect, _)) = p.draw_deck_item(ui, rect, aud_page)
            {
                let allow_draw = p.frozen_page.is_none();
                if !(show_hud && pointer_in_hud) {
                    consumed_by_tool =
                        p.interact_stage(ui, slide_rect, aud_page, "audience-stage", allow_draw);
                }
                p.paint_overlays(ui, slide_rect, aud_page, p.frozen_page.is_none());
            }

            // Jump-to-slide digit buffer pill.
            if !p.jump_digits.is_empty() {
                let text = format!("Go to slide: {}", p.jump_digits);
                let g = ui
                    .painter()
                    .layout_no_wrap(text, FontId::proportional(14.0), pal.ink);
                let pill = Rect::from_center_size(
                    pos2(rect.center().x, rect.bottom() - 64.0),
                    g.size() + vec2(26.0, 14.0),
                );
                ui.painter()
                    .add(pal.shadow.as_shape(pill, CornerRadius::same(theme::R_LG)));
                ui.painter().rect(
                    pill,
                    CornerRadius::same(theme::R_LG),
                    pal.surface,
                    Stroke::new(1.0, pal.accent),
                    StrokeKind::Inside,
                );
                ui.painter()
                    .galley(pill.center() - g.size() / 2.0, g, pal.ink);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(250));
            }

            // Auto-hiding interactive floating HUD when pointer moves on the audience window.
            // Visibility is checked geometrically against `rect` / `hud_rect` (never `r.hovered()`),
            // so hovering HUD buttons does not drop `r.hovered()` and oscillate the HUD on/off.
            if show_hud && hud_rect.width() >= 24.0 && hud_rect.height() >= 24.0 {
                audience_hud(p, ui, pal, hud_rect, keep);
                if recently_moved && !pointer_in_hud {
                    let wait = (2.25 - since_move).clamp(0.05, 2.3);
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_secs_f32(wait));
                }
            }

            if p.shortcuts_open && !p.presenter {
                shortcuts_overlay(p, ui, pal, rect);
            }

            // Click on left third goes back, right two thirds forward (disabled during tools/HUD/overview).
            if !p.overview
                && !p.shortcuts_open
                && !consumed_by_tool
                && p.tool == StageTool::None
                && !(show_hud && pointer_in_hud)
                && r.clicked()
                && let Some(pos) = r.interact_pointer_pos()
            {
                let step = if (pos.x - rect.left()) > rect.width() / 3.0 {
                    1.0
                } else {
                    -1.0
                };
                p.go(p.page as f64 + step);
            }

            if !show_hud && !p.overview && !p.shortcuts_open && p.tool == StageTool::None {
                ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            }
        });
}

/// Lemmata-themed three-pane Presenter Console UI. Returns `false` when the presentation ends.
pub(super) fn presenter_ui(p: &mut Presentation, ui: &mut Ui, app_pal: &Palette) -> bool {
    let pal = p.effective_palette(app_pal);
    if pal.dark != ui.visuals().dark_mode {
        apply_local_palette_style(ui, pal);
    }
    let mut keep = true;
    let full = ui.max_rect();
    // Paint Lemmata's quiet stone ground across the whole presenter window.
    ui.painter().rect_filled(full, 0, pal.app);

    let head_h = 48.0_f32.min(full.height());
    let foot_h = 52.0_f32.min((full.height() - head_h).max(0.0));
    let show_pace = p.total() > 1 || p.store.target_minutes.is_some();
    let pace_h = if show_pace && full.height() > head_h + foot_h + 10.0 {
        3.0
    } else {
        0.0
    };
    let head = Rect::from_min_size(full.min, vec2(full.width(), head_h));
    let pace_bar =
        Rect::from_min_size(pos2(full.left(), head.bottom()), vec2(full.width(), pace_h));
    let foot = Rect::from_min_max(pos2(full.left(), full.bottom() - foot_h), full.max);

    let avail_mid = (foot.top() - pace_bar.bottom()).max(0.0);
    let err_banner_h = if p.store_error.is_some() && avail_mid > 90.0 && full.width() >= 220.0 {
        32.0
    } else {
        0.0
    };
    let err_banner_rect = Rect::from_min_size(
        pos2(full.left(), pace_bar.bottom()),
        vec2(full.width(), err_banner_h),
    );
    let avail_after_err = (avail_mid - err_banner_h).max(0.0);
    let filmstrip_h = if p.store.filmstrip && p.total() > 0 && avail_after_err > 160.0 {
        92.0
    } else {
        0.0
    };
    let filmstrip_rect = Rect::from_min_max(
        pos2(full.left(), foot.top() - filmstrip_h),
        pos2(full.right(), foot.top()),
    );

    // Subtle pacing progress bar (only when multi-slide or target duration is set).
    if pace_h > 0.0 {
        paint_pacing_bar(p, ui, pal, pace_bar);
    }

    // Header directly on `pal.app` stone ground (matching Lemmata's workspace header).
    let (target_anchor, export_anchor, sections_anchor) = presenter_header(p, ui, pal, head);

    // Visible error banner when loading or saving `.lemmata/presenter.json` fails (`BUG-090`).
    if err_banner_h > 0.0
        && let Some(err_msg) = p.store_error.clone()
    {
        ui.painter().rect_filled(err_banner_rect, 0, pal.error_soft);
        ui.painter().hline(
            err_banner_rect.x_range(),
            err_banner_rect.bottom() - 0.5,
            Stroke::new(1.0, pal.error.gamma_multiply(0.35)),
        );
        let pad_x = 14.0_f32.min(err_banner_rect.width() * 0.1);
        let mut eb = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(err_banner_rect.shrink2(vec2(pad_x, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        eb.set_clip_rect(err_banner_rect);
        eb.spacing_mut().item_spacing.x = 8.0;
        icons::show(&mut eb, icons::TRIANGLE_ALERT, 14.0, pal.error);
        eb.label(RichText::new(err_msg).size(12.0).color(pal.error));
        eb.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if Button::icon(icons::X, "Dismiss save error")
                .size(Size::Sm)
                .ink(pal.error)
                .show_icon(ui, pal)
                .on_hover_text("Dismiss warning")
                .clicked()
            {
                p.store_error = None;
            }
            if !p.store.load_failed
                && Button::new("Retry save")
                    .kind(Kind::Ghost)
                    .size(Size::Sm)
                    .ink(pal.error)
                    .show(ui, pal)
                    .clicked()
            {
                p.mark_store_dirty();
                p.flush_store_now();
            }
        });
    }

    // Main stage area: Overview grid OR customizable three-pane stage (Notes | Current | Next).
    let stage_rect = Rect::from_min_max(
        pos2(full.left(), err_banner_rect.bottom()),
        pos2(full.right(), filmstrip_rect.top()),
    );
    if p.overview && p.total() > 0 {
        overview_grid(p, ui, pal, stage_rect);
    } else {
        let pad_x = 12.0_f32.min(stage_rect.width() * 0.15);
        let pad_top =
            (if pace_h > 0.0 { 8.0_f32 } else { 0.0_f32 }).min(stage_rect.height() * 0.15);
        let pad_bot = 12.0_f32.min(stage_rect.height() * 0.15);
        let inner = Rect::from_min_max(
            pos2(stage_rect.left() + pad_x, stage_rect.top() + pad_top),
            pos2(
                (stage_rect.right() - pad_x).max(stage_rect.left() + pad_x),
                (stage_rect.bottom() - pad_bot).max(stage_rect.top() + pad_top),
            ),
        );
        presenter_stage(p, ui, pal, inner);
    }

    // Optional collapsible slide filmstrip.
    if filmstrip_h > 0.0 {
        presenter_filmstrip(p, ui, pal, filmstrip_rect);
    }

    // Three-zone surface transport footer.
    let view_anchor = presenter_footer(p, ui, pal, foot, &mut keep);

    // Mutually exclusive popovers & overlays with click-absorbing foreground scrims.
    if p.shortcuts_open {
        p.target_menu_open = false;
        p.export_menu_open = false;
        p.view_menu_open = false;
        p.sections_menu_open = false;
        egui::Area::new(egui::Id::unique("presenter-shortcuts"))
            .order(egui::Order::Foreground)
            .fixed_pos(full.min)
            .show(ui.ctx(), |ui| {
                if pal.dark != ui.visuals().dark_mode {
                    apply_local_palette_style(ui, pal);
                }
                let (rect, _) = ui.allocate_exact_size(full.size(), Sense::hover());
                shortcuts_overlay(p, ui, pal, rect);
            });
    } else if p.target_menu_open
        && let Some(anchor) = target_anchor
    {
        target_duration_popover(p, ui.ctx(), pal, full, anchor);
    } else if p.export_menu_open
        && let Some(anchor) = export_anchor
    {
        export_pdf_popover(p, ui.ctx(), pal, full, anchor);
    } else if p.sections_menu_open
        && let Some(anchor) = sections_anchor
    {
        sections_popover(p, ui.ctx(), pal, full, anchor);
    } else if p.view_menu_open
        && let Some(anchor) = view_anchor
    {
        view_popover(p, ui.ctx(), pal, app_pal.dark, full, anchor);
    }

    // Transient status toast (bottom-right above footer).
    if let Some((msg, at)) = p.status_toast.clone() {
        if at.elapsed().as_secs_f32() < 4.0 {
            let g = ui
                .painter()
                .layout_no_wrap(msg, FontId::proportional(12.5), pal.ink);
            let pill = Rect::from_min_size(
                pos2(
                    (full.right() - g.size().x - 40.0).max(full.left() + 12.0),
                    (foot.top() - filmstrip_h - 44.0).max(full.top() + 12.0),
                ),
                g.size() + vec2(24.0, 14.0),
            );
            ui.painter()
                .add(pal.shadow.as_shape(pill, CornerRadius::same(theme::R_MD)));
            ui.painter().rect(
                pill,
                CornerRadius::same(theme::R_MD),
                pal.surface,
                Stroke::new(1.0, pal.accent),
                StrokeKind::Inside,
            );
            ui.painter()
                .galley(pill.center() - g.size() / 2.0, g, pal.ink);
        } else {
            p.status_toast = None;
        }
    }

    keep
}
