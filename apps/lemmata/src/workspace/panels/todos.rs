use super::side_head;
use crate::backend::Backend;
use crate::icons;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, ChipTone, Size};
use crate::workspace::Workspace;
use eframe::egui::{self, CornerRadius, FontId, Margin, Rect, Sense, Ui, pos2, vec2};

#[derive(Default)]
pub struct Todos {
    pub list: Option<Result<Vec<lemmata_shell::tools::Todo>, String>>,
    pub busy: bool,
}

impl Workspace {
    // ── TODOs ─────────────────────────────────────────────────────────────
    pub fn load_todos(&mut self, backend: &Backend) {
        self.panels.todos.busy = true;
        Self::job(
            backend,
            |shell| shell.todos(),
            |ws, _, r| {
                ws.panels.todos.busy = false;
                ws.panels.todos.list = Some(r);
            },
        );
    }

    /// Todos panel: the project's TODO, FIXME and XXX comments and `\todo` notes, by file.
    pub(super) fn todos_panel(&mut self, ui: &mut Ui, p: &Palette, backend: &Backend) {
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, p.app);
        let count = self
            .panels
            .todos
            .list
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map_or(0, Vec::len);
        let busy = self.panels.todos.busy;
        let mut refresh = false;
        let rest = side_head(ui, p, "To-dos", |ui| {
            if Button::icon(icons::REFRESH_CW, "Refresh TODOs")
                .size(Size::Sm)
                .icon_size(14.0)
                .enabled(!busy)
                .show_icon(ui, p)
                .on_hover_text("Refresh")
                .clicked()
            {
                refresh = true;
            }
            if count > 0 {
                widgets::chip(ui, p, None, &count.to_string(), ChipTone::Neutral);
            }
        });
        if refresh {
            self.load_todos(backend);
        }
        let mut go = None;
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rest));
        egui::ScrollArea::vertical()
            .id_salt("todos")
            .auto_shrink([false, false])
            .show(&mut c, |ui| {
                egui::Frame::NONE
                    .inner_margin(Margin {
                        left: 10,
                        right: 10,
                        top: 6,
                        bottom: 16,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        match &self.panels.todos.list {
                            Some(Err(e)) => {
                                ui.label(egui::RichText::new(e).size(12.5).color(p.error));
                            }
                            Some(Ok(list)) if list.is_empty() && !busy => {
                                ui.label(
                                    egui::RichText::new("No TODOs in the project.")
                                        .size(12.5)
                                        .color(p.muted),
                                );
                            }
                            Some(Ok(list)) => {
                                let mut groups: Vec<(&str, Vec<&lemmata_shell::tools::Todo>)> =
                                    Vec::new();
                                for t in list {
                                    match groups.last_mut() {
                                        Some((f, v)) if *f == t.file => v.push(t),
                                        _ => groups.push((&t.file, vec![t])),
                                    }
                                }
                                for (gi, (file, todos)) in groups.iter().enumerate() {
                                    if gi > 0 {
                                        ui.add_space(10.0);
                                    }
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(*file)
                                                .font(FontId::new(11.5, theme::font::sans_600()))
                                                .color(p.ink_2),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(todos.len().to_string())
                                                        .font(FontId::monospace(10.5))
                                                        .color(p.faint),
                                                );
                                            },
                                        );
                                    });
                                    ui.add_space(4.0);
                                    for t in todos {
                                        let w = ui.available_width();
                                        let text = if t.text.is_empty() {
                                            "(no text)"
                                        } else {
                                            t.text.as_str()
                                        };
                                        let kg = ui.painter().layout_no_wrap(
                                            t.kind.clone(),
                                            FontId::new(10.0, theme::font::mono_500()),
                                            p.accent_text,
                                        );
                                        let kw = kg.size().x + 10.0;
                                        let line_lbl = format!(":{}", t.line);
                                        let lw = ui
                                            .painter()
                                            .layout_no_wrap(
                                                line_lbl.clone(),
                                                FontId::monospace(11.0),
                                                p.faint,
                                            )
                                            .size()
                                            .x;
                                        let galley = ui.painter().layout(
                                            text.to_owned(),
                                            FontId::proportional(12.5),
                                            p.ink,
                                            (w - kw - lw - 28.0).max(60.0),
                                        );
                                        let h = galley.size().y.max(18.0) + 12.0;
                                        let (r, resp) =
                                            ui.allocate_exact_size(vec2(w, h), Sense::click());
                                        resp.widget_info(|| {
                                            egui::WidgetInfo::labeled(
                                                egui::Role::Button,
                                                true,
                                                text,
                                            )
                                        });
                                        if resp.hovered() {
                                            ui.painter().rect_filled(
                                                r,
                                                CornerRadius::same(6),
                                                p.rail_active,
                                            );
                                        }
                                        let kr = Rect::from_min_size(
                                            pos2(r.left() + 6.0, r.top() + 6.0),
                                            vec2(kw, kg.size().y + 3.0),
                                        );
                                        ui.painter().rect_filled(
                                            kr,
                                            CornerRadius::same(4),
                                            p.accent_soft,
                                        );
                                        ui.painter().galley(
                                            kr.min + vec2(5.0, 1.5),
                                            kg,
                                            p.accent_text,
                                        );
                                        ui.painter().galley(
                                            pos2(kr.right() + 7.0, r.top() + 6.0),
                                            galley,
                                            p.ink,
                                        );
                                        ui.painter().text(
                                            pos2(r.right() - 6.0, r.top() + 6.0),
                                            egui::Align2::RIGHT_TOP,
                                            line_lbl,
                                            FontId::monospace(11.0),
                                            p.faint,
                                        );
                                        widgets::focus_ring(ui, &resp, r, p, 6);
                                        if resp
                                            .on_hover_text(format!("Go to line {}", t.line))
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            go = Some((t.file.clone(), t.line));
                                        }
                                        ui.add_space(2.0);
                                    }
                                }
                            }
                            None => {}
                        }
                    });
            });
        if let Some((f, l)) = go {
            self.goto(backend, &f, l);
        }
    }
}
