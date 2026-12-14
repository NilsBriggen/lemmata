//! Hover cards and tooltips: maths previews, problem messages.

use super::*;

/// Blocks with more rows than this preview only the caret's row.
pub(super) const PREVIEW_ROWS: usize = 4;

/// The row a tall block previews instead of the whole block.
pub(super) fn preview_row(span: &crate::writing::math::Span) -> Option<&crate::writing::math::Row> {
    span.row.as_ref().filter(|r| r.count > PREVIEW_ROWS)
}

/// `.cm-math-preview`: the formula above or below its anchor (`WR-2`, `WR-3`); on an error,
/// shows the last good render ONLY for the same `(span.from, span.display)` faded with the
/// prelude-adjusted error message underneath.
#[allow(clippy::too_many_arguments)]
pub(super) fn math_preview(
    ui: &Ui,
    p: &Palette,
    ed: &mut Editor,
    span: &crate::writing::math::Span,
    anchor_x: f32,
    top_y: f32,
    bot_y: f32,
    visible: Rect,
    font_size: f32,
) {
    use crate::writing::render;
    let size = font_size * 1.1 * 1.21;
    let row = preview_row(span);
    let (primary_tex, fallback_tex) = match row {
        Some(r) => (r.tex.as_str(), None),
        None => span.render_input(),
    };
    let row_key = row.map_or(0, |r| r.index);
    let result = render::render_live(
        ui.ctx(),
        primary_tex,
        fallback_tex,
        span.display,
        size,
        p.ink,
    );
    if let Ok(m) = &result {
        ed.last_math = Some((span.from, span.display, row_key, m.clone()));
    }
    let fit = |sz: Vec2| render::fit_preview(sz, visible.size());
    let prev = ed
        .last_math
        .as_ref()
        .filter(|(from, disp, r, _)| *from == span.from && *disp == span.display && *r == row_key)
        .map(|(_, _, _, m)| m);
    // Above the block/line, or below it when there is no room (strictSide: false).
    let preview_h = match &result {
        Ok(m) => fit(m.size).y,
        Err(_) => prev.map_or(60.0, |m| fit(m.size).y + 20.0),
    };
    let h = preview_h + 22.0 + if row.is_some() { 18.0 } else { 0.0 };
    let above = top_y - 4.0 - h >= visible.top();
    let (pivot, pos) = if above {
        (
            egui::Align2::LEFT_BOTTOM,
            pos2(anchor_x - 14.0, top_y - 4.0),
        )
    } else {
        (egui::Align2::LEFT_TOP, pos2(anchor_x - 14.0, bot_y + 4.0))
    };
    egui::Area::new(egui::Id::unique("math-preview"))
        .order(egui::Order::Tooltip)
        .pivot(pivot)
        .fixed_pos(pos)
        .constrain_to(ui.ctx().content_rect().shrink(4.0))
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(crate::theme::R_LG)
                .shadow(p.shadow)
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_max_width(ui.ctx().content_rect().width() * 0.7);
                    if let Some(r) = row {
                        ui.label(
                            egui::RichText::new(format!("Row {} of {}", r.index, r.count))
                                .size(11.0)
                                .color(p.muted),
                        );
                    }
                    match &result {
                        Ok(m) => {
                            ui.image((m.texture.id(), fit(m.size)));
                        }
                        Err(e) => {
                            if let Some(old) = prev {
                                ui.add(
                                    egui::Image::new((old.texture.id(), fit(old.size)))
                                        .tint(Color32::from_white_alpha(115)),
                                );
                            }
                            ui.add_space(4.0);
                            // Still drawing is not a mistake in the formula.
                            ui.label(egui::RichText::new(e).font(FontId::monospace(12.0)).color(
                                if e == render::PENDING {
                                    p.muted
                                } else {
                                    p.error
                                },
                            ));
                        }
                    }
                });
        });
}

/// `.cm-tooltip-lint`: each problem with a coloured bar on its left, plus optional LSP quick fixes.
pub(super) fn problem_tooltip<'a>(
    ui: &Ui,
    p: &Palette,
    at: Pos2,
    list: impl Iterator<Item = &'a Problem>,
    actions: &[crate::lsp::CodeAction],
) -> Option<crate::lsp::CodeAction> {
    let list: Vec<&Problem> = list.collect();
    let mut picked: Option<crate::lsp::CodeAction> = None;
    egui::Area::new(egui::Id::unique("lint-tooltip"))
        .order(egui::Order::Tooltip)
        .fixed_pos(at)
        .constrain_to(ui.ctx().content_rect().shrink(4.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(8)
                .shadow(p.shadow)
                .show(ui, |ui| {
                    ui.set_max_width(480.0);
                    for pr in list {
                        let resp = egui::Frame::NONE
                            .inner_margin(egui::Margin {
                                left: 13,
                                right: 6,
                                top: 3,
                                bottom: 3,
                            })
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(&pr.message).color(p.ink))
                            })
                            .response;
                        let bar = Rect::from_min_size(resp.rect.min, vec2(5.0, resp.rect.height()));
                        let c = match pr.severity {
                            Severity::Error => Color32::from_rgb(0xdd, 0x11, 0x11),
                            Severity::Warning => Color32::from_rgb(0xff, 0xa5, 0x00),
                            Severity::Info => Color32::from_gray(0x99),
                        };
                        ui.painter().rect_filled(bar, 0, c);
                    }
                    if !actions.is_empty() {
                        egui::Frame::NONE
                            .inner_margin(egui::Margin {
                                left: 10,
                                right: 8,
                                top: 4,
                                bottom: 6,
                            })
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for a in actions {
                                        if crate::widgets::Button::new(&a.title)
                                            .size(crate::widgets::Size::Sm)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            picked = Some(a.clone());
                                        }
                                    }
                                });
                            });
                    }
                });
        });
    picked
}
