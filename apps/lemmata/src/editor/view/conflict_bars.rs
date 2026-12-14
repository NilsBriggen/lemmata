//! The inline Git conflict action bars (`OV-4`): one bar above each `<<<<<<<` line with the
//! Ours / Theirs / Keep both buttons, or a single warning when the markers are unbalanced.
//! Split out of `show`.

use super::*;
use crate::panels::conflicts::ConflictChoice;

/// Paints the bars in `bars` (block index and screen rectangle) and returns the choice the user
/// clicked, with its block.
#[allow(clippy::too_many_arguments)]
pub(super) fn conflict_bar_ui(
    ui: &mut Ui,
    p: &Palette,
    ed: &Editor,
    painter: &egui::Painter,
    visible: Rect,
    bars: &[(usize, Rect)],
    origin: Pos2,
    text_x: f32,
    gutter_w: f32,
    content_w: f32,
    area_width: f32,
) -> Option<(usize, ConflictChoice)> {
    let screen = |x: f32, y: f32| origin + vec2(x, y);
    let mut resolve_choice: Option<(usize, ConflictChoice)> = None;
    if !bars.is_empty() {
        let (ours_lbl, theirs_lbl) =
            crate::panels::conflicts::button_labels(ed.conflict_operation.as_deref());
        let unbalanced = ed.conflicts.1.unbalanced;
        let disabled_tip = "Conflict markers in this file are unbalanced. Fix them manually before using one-click resolution.";
        for &(bi, bar_rect) in bars {
            let clipped = bar_rect.intersect(visible);
            if clipped.height() <= 0.0 || clipped.width() <= 0.0 {
                continue;
            }
            painter.rect_filled(bar_rect, 0, p.surface_2);
            painter.hline(
                bar_rect.x_range(),
                bar_rect.top() + 0.5,
                Stroke::new(1.0, p.border),
            );
            let content_rect =
                Rect::from_min_max(pos2(screen(text_x, 0.0).x, bar_rect.top()), bar_rect.max);
            let mut bar_ui = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("conflict-bar", bi))
                    .max_rect(content_rect)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            bar_ui.set_clip_rect(clipped);
            bar_ui.spacing_mut().item_spacing.x = 6.0;
            let mut btn = |label: &str, choice: ConflictChoice| {
                let fg = if unbalanced { p.faint } else { p.accent_text };
                let galley = bar_ui.painter().layout_no_wrap(
                    label.to_owned(),
                    FontId::new(11.5, crate::theme::font::sans_500()),
                    fg,
                );
                let size = vec2(galley.size().x + 12.0, 18.0);
                let sense = if unbalanced {
                    Sense::hover()
                } else {
                    Sense::click()
                };
                let (r, resp) = bar_ui.allocate_exact_size(size, sense);
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, !unbalanced, label)
                });
                let fill = if unbalanced {
                    p.surface_3
                } else if resp.hovered() {
                    p.accent_soft
                } else {
                    p.surface
                };
                let stroke = if unbalanced {
                    p.border
                } else if resp.hovered() {
                    p.accent
                } else {
                    p.border_strong
                };
                bar_ui.painter().rect(
                    r,
                    egui::CornerRadius::same(4),
                    fill,
                    Stroke::new(1.0, stroke),
                    egui::StrokeKind::Inside,
                );
                bar_ui
                    .painter()
                    .galley(r.center() - galley.size() / 2.0, galley, fg);
                let resp = if unbalanced {
                    resp.on_hover_text(disabled_tip)
                } else {
                    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                };
                if !unbalanced && resp.clicked() {
                    resolve_choice = Some((bi, choice));
                }
            };
            btn(ours_lbl, ConflictChoice::Ours);
            btn(theirs_lbl, ConflictChoice::Theirs);
            btn("Keep both", ConflictChoice::Both);
            if unbalanced {
                bar_ui
                    .label(
                        egui::RichText::new("Unbalanced conflict markers — resolve manually")
                            .size(11.0)
                            .color(p.error),
                    )
                    .on_hover_text(disabled_tip);
            }
        }
    } else if ed.conflicts.1.unbalanced {
        let warn_rect = Rect::from_min_size(
            pos2(screen(gutter_w, 0.0).x, visible.top()),
            vec2((content_w - gutter_w).max(area_width - gutter_w), 22.0),
        );
        painter.rect_filled(warn_rect, 0, p.error_soft);
        painter.text(
            pos2(screen(text_x, 0.0).x, warn_rect.center().y),
            egui::Align2::LEFT_CENTER,
            "Unbalanced Git conflict markers detected — edit markers manually.",
            FontId::new(11.5, crate::theme::font::sans_500()),
            p.error,
        );
    }
    resolve_choice
}
