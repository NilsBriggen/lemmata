//! The spell quick-fix menu: suggestions, ignore, and the dictionaries. Called from `show` when a
//! misspelled word was right-clicked or Alt+Enter was pressed (`E-23`).

use super::support::*;
use super::*;

impl Editor {
    /// The spell quick-fix menu (suggestions, ignore, dictionaries). Extracted from `show`
    /// (`E-23`).
    pub(super) fn draw_spell_menu(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        checks: &mut crate::writing::Checks,
        out: &mut Output,
    ) {
        if let Some(menu) = &self.spell_menu {
            let suggestions = match menu.suggestions.lock() {
                Ok(g) => g.clone(),
                Err(e) => e.into_inner().clone().or_else(|| Some(Vec::new())),
            };
            let (word, raw, from, to, quick_fix, selected) = (
                menu.word.clone(),
                menu.raw.clone(),
                menu.from,
                menu.to,
                menu.quick_fix,
                menu.selected,
            );
            let sug_count = suggestions.as_ref().map_or(0, |l| l.len().min(6));
            let sel = selected.min(sug_count + 2);
            let mut close = ui.input(|i| i.key_pressed(Key::Escape));
            let r = egui::Area::new(egui::Id::unique("spell-menu"))
                .order(egui::Order::Foreground)
                .fixed_pos(menu.at)
                .constrain_to(ui.ctx().content_rect().shrink(4.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(crate::theme::R_LG)
                        .shadow(p.shadow)
                        .inner_margin(egui::Margin::same(5))
                        .show(ui, |ui| {
                            ui.set_min_width(220.0);
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let muted = |ui: &mut Ui, t: &str| {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin::symmetric(10, 6))
                                    .show(ui, |ui| {
                                        ui.label(egui::RichText::new(t).size(12.0).color(p.muted));
                                    });
                            };
                            let item = |ui: &mut Ui,
                                        t: &str,
                                        color: Color32,
                                        badge: Option<&str>,
                                        active: bool| {
                                let text_w = ui
                                    .painter()
                                    .layout_no_wrap(t.into(), FontId::proportional(13.0), color)
                                    .size()
                                    .x;
                                let extra = if badge.is_some() { 34.0 } else { 20.0 };
                                let w = ui.available_width().max(220.0).max(text_w + extra);
                                let (r, resp) =
                                    ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
                                if active {
                                    ui.painter()
                                        .rect_filled(r, crate::theme::R_SM, p.accent_soft);
                                } else if resp.hovered() {
                                    ui.painter().rect_filled(r, crate::theme::R_SM, p.surface_3);
                                }
                                ui.painter().text(
                                    pos2(r.left() + 10.0, r.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    t,
                                    FontId::proportional(13.0),
                                    color,
                                );
                                if let Some(b) = badge {
                                    ui.painter().text(
                                        pos2(r.right() - 10.0, r.center().y),
                                        egui::Align2::RIGHT_CENTER,
                                        b,
                                        FontId::monospace(11.0),
                                        p.muted,
                                    );
                                }
                                resp.widget_info(|| {
                                    egui::WidgetInfo::labeled(egui::Role::MenuItem, true, t)
                                });
                                resp.clicked()
                            };
                            if !quick_fix {
                                // Cut and Copy are always enabled (matching Ctrl+X/Ctrl+C cutting/copying the current line).
                                for (label, enabled, cmd) in [
                                    ("Cut", true, egui::ViewportCommand::RequestCut),
                                    ("Copy", true, egui::ViewportCommand::RequestCopy),
                                    ("Paste", true, egui::ViewportCommand::RequestPaste),
                                ] {
                                    let color = if enabled { p.ink } else { p.faint };
                                    if item(ui, label, color, None, false) && enabled {
                                        ui.ctx().send_viewport_cmd(cmd);
                                        close = true;
                                    }
                                }
                            }
                            if word.is_empty() {
                                return;
                            }
                            if !quick_fix {
                                ui.add_space(4.0);
                                let line_y = ui.cursor().top();
                                ui.painter().hline(
                                    ui.min_rect().x_range(),
                                    line_y,
                                    Stroke::new(1.0, p.border),
                                );
                                ui.add_space(4.0);
                            }
                            match &suggestions {
                                None => muted(ui, "Finding suggestions…"),
                                Some(list) if list.is_empty() => muted(ui, "No suggestions"),
                                Some(list) => {
                                    for (idx, sgn) in list.iter().take(6).enumerate() {
                                        let badge = quick_fix.then(|| (idx + 1).to_string());
                                        if item(
                                            ui,
                                            sgn,
                                            p.ink,
                                            badge.as_deref(),
                                            quick_fix && sel == idx,
                                        ) {
                                            apply_spell_replacement(self, from, to, &raw, sgn);
                                            close = true;
                                        }
                                    }
                                }
                            }
                            ui.add_space(4.0);
                            let line_y = ui.cursor().top();
                            ui.painter().hline(
                                ui.min_rect().x_range(),
                                line_y,
                                Stroke::new(1.0, p.border),
                            );
                            ui.add_space(4.0);
                            if item(
                                ui,
                                &format!("Ignore “{word}” for this session"),
                                p.muted,
                                quick_fix.then_some("I"),
                                quick_fix && sel == sug_count,
                            ) {
                                checks.spell.ignore_session(&word);
                                close = true;
                            }
                            if item(
                                ui,
                                &format!("Add “{word}” to personal dictionary"),
                                p.muted,
                                None,
                                quick_fix && sel == sug_count + 1,
                            ) {
                                checks.spell.mark_known(&word);
                                out.add_word = Some(word.clone());
                                close = true;
                            }
                            if item(
                                ui,
                                &format!("Add “{word}” to project dictionary"),
                                p.muted,
                                None,
                                quick_fix && sel == sug_count + 2,
                            ) {
                                checks.spell.mark_known(&word);
                                out.add_project_word = Some(word.clone());
                                close = true;
                            }
                        });
                })
                .response
                .rect;
            if ui.input(|i| i.pointer.any_pressed())
                && ui
                    .input(|i| i.pointer.interact_pos())
                    .is_some_and(|pt| !r.contains(pt))
            {
                close = true;
            }
            if close {
                self.spell_menu = None;
            }
        }
    }
}
