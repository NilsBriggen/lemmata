//! The grammar popover: the finding's message and its fixes under the marked text, opened by
//! hovering it or by the keyboard quick-fix (`BUG-038`, `WR-10`). Split out of `show`.

use super::keyboard::Anchors;
use super::layout::*;
use super::support::*;
use super::*;

/// Draws the popover of `ed.grammar_tip`, if there is one and nothing else is showing a tooltip
/// (a keyboard-opened one always shows), and closes it when it was used or the pointer left.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_grammar_tip(
    ui: &mut Ui,
    p: &Palette,
    ed: &mut Editor,
    out: &mut Output,
    geo: &mut Geo,
    anchors: &Anchors,
    tooltip_shown: bool,
    editor_hovered: bool,
) {
    if let Some(tip) = ed.grammar_tip.clone()
        && (!tooltip_shown || tip.keyboard)
    {
        let g = &tip.mark;
        let rep_count = if g.editable {
            g.replacements.len().min(6)
        } else {
            0
        };
        let sel = tip.selected.min(rep_count);
        let mut keep = tip.keyboard;
        let mut closed_by_action = false;
        let r = egui::Area::new(egui::Id::unique("grammar-tip"))
            .order(if tip.keyboard {
                egui::Order::Foreground
            } else {
                egui::Order::Tooltip
            })
            .pivot(egui::Align2::LEFT_BOTTOM)
            .fixed_pos(tip.at - vec2(0.0, 2.0))
            .constrain_to(ui.ctx().content_rect().shrink(4.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(8)
                    .shadow(p.shadow)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(340.0);
                        ui.spacing_mut().item_spacing = vec2(4.0, 6.0);
                        ui.label(egui::RichText::new(&g.message).size(13.0).color(p.ink));
                        if !g.editable && !g.replacements.is_empty() {
                            let preview = g
                                .replacements
                                .iter()
                                .take(3)
                                .map(|s| if s.is_empty() { "(delete)" } else { s.as_str() })
                                .collect::<Vec<_>>()
                                .join(", ");
                            ui.label(
                                egui::RichText::new(format!(
                                    "Suggested: {preview} (contains LaTeX markup — edit manually)"
                                ))
                                .size(11.5)
                                .color(p.muted),
                            );
                        }
                        ui.horizontal_wrapped(|ui| {
                            let button =
                                |ui: &mut Ui, label: &str, badge: Option<&str>, active: bool| {
                                    let shown = match badge {
                                        Some(b) => format!("{b}  {label}"),
                                        None => label.to_owned(),
                                    };
                                    let galley = ui.painter().layout_no_wrap(
                                        shown,
                                        FontId::proportional(12.0),
                                        p.ink,
                                    );
                                    let (r, resp) = ui.allocate_exact_size(
                                        galley.size() + vec2(16.0, 6.0),
                                        Sense::click(),
                                    );
                                    let fill = if active {
                                        p.accent_soft
                                    } else if resp.hovered() {
                                        p.surface_3
                                    } else {
                                        p.surface_2
                                    };
                                    let stroke_c = if active { p.accent } else { p.border };
                                    ui.painter().rect(
                                        r,
                                        crate::theme::R_SM,
                                        fill,
                                        Stroke::new(1.0, stroke_c),
                                        egui::StrokeKind::Inside,
                                    );
                                    ui.painter().galley(r.min + vec2(8.0, 3.0), galley, p.ink);
                                    resp.widget_info(|| {
                                        egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                                    });
                                    resp.clicked()
                                };
                            if g.editable {
                                for (idx, rep_) in g.replacements.iter().take(6).enumerate() {
                                    let badge = tip.keyboard.then(|| (idx + 1).to_string());
                                    if button(
                                        ui,
                                        if rep_.is_empty() { "(delete)" } else { rep_ },
                                        badge.as_deref(),
                                        tip.keyboard && sel == idx,
                                    ) {
                                        apply_grammar_replacement(ed, g, rep_);
                                        closed_by_action = true;
                                        ed.grammar_tip = None;
                                        return;
                                    }
                                }
                            }
                            if button(
                                ui,
                                "Ignore this rule",
                                tip.keyboard.then_some("I"),
                                tip.keyboard && sel == rep_count,
                            ) {
                                out.ignore_rule = Some(g.rule.clone());
                                closed_by_action = true;
                                ed.grammar_tip = None;
                            }
                        });
                    });
            })
            .response
            .rect;
        if !closed_by_action {
            if tip.keyboard {
                if ui.input(|i| i.pointer.any_pressed())
                    && ui
                        .input(|i| i.pointer.interact_pos())
                        .is_some_and(|pt| !r.contains(pt))
                {
                    keep = false;
                }
            } else if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                let (at, _, _) = anchors.hit_outside(geo, ui, &ed.doc, pos);
                keep = r.expand(6.0).contains(pos) || (at >= g.from && at < g.to && editor_hovered);
            }
            if !keep {
                ed.grammar_tip = None;
            }
        }
    }
}
