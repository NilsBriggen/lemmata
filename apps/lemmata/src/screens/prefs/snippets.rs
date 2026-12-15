use super::{Out, Prefs};
use crate::icons::{self};
use crate::store::{Settings, Snippet};
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind};
use eframe::egui::{self, FontId, Margin, RichText, Stroke, Ui, vec2};

/// SnippetsDialog.svelte: a trigger, what it inserts and a note, per snippet.
pub(super) fn snippets(
    ctx: &egui::Context,
    p: &Palette,
    st: &mut Prefs,
    s: &mut Settings,
) -> Option<Out> {
    let list = st.snippets.as_mut()?;
    while st.snippet_ids.len() < list.len() {
        let id = st.next_snippet_id;
        st.next_snippet_id = st.next_snippet_id.wrapping_add(1).max(1);
        st.snippet_ids.push(id);
    }
    st.snippet_ids.truncate(list.len());
    let snippet_ids = &mut st.snippet_ids;
    let next_snippet_id = &mut st.next_snippet_id;
    let invalid = |list: &[Snippet], i: usize| {
        let sn = &list[i];
        let trimmed = sn.trigger.trim();
        !crate::editor::complete::valid_trigger(trimmed)
            || sn.body.trim().is_empty()
            || list.iter().position(|o| o.trigger.trim() == trimmed) != Some(i)
    };
    // A snippet nobody filled in is dropped without a word; the others must be put right to save.
    let blank = |sn: &Snippet| sn.trigger.trim().is_empty() && sn.body.trim().is_empty();
    let problems = (0..list.len())
        .filter(|&i| invalid(list, i) && !blank(&list[i]))
        .count();
    let (mut save, mut cancel) = (false, false);
    let r = widgets::modal_editing(
        ctx,
        p,
        "Snippets",
        Some("Type a trigger in the editor and pick it from the completion list."),
        640.0,
        |ui| {
            let code = |t: &str| {
                RichText::new(t)
                    .font(FontId::monospace(12.0))
                    .background_color(p.surface_2)
                    .color(p.ink)
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let t = |s: &str| RichText::new(s).color(p.muted);
                ui.label(t("Use "));
                ui.label(code("${}"));
                ui.label(t(
                    " for tab stops (Tab jumps to the next one), for example ",
                ));
                ui.label(code("\\begin{theorem}${}\\end{theorem}"));
                ui.label(t(". Triggers are two or more letters, digits or dashes."));
            });
            if list.is_empty() {
                ui.label(RichText::new("No snippets yet.").color(p.muted));
            }
            let vh = ui.ctx().content_rect().height();
            let max_h = snippets_list_max_height(vh);
            let w = ui.available_width();
            let mut remove = None;
            let bad: Vec<bool> = (0..list.len())
                .map(|i| !blank(&list[i]) && invalid(list, i))
                .collect();
            ui.allocate_ui(vec2(w, max_h), |ui| {
                egui::ScrollArea::vertical()
                    .max_height(max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;
                        for (i, sn) in list.iter_mut().enumerate() {
                            let row_id = snippet_ids[i];
                            // Use an explicit `UiBuilder::scope_id` so egui's auto-ID salt is
                            // derived solely from `row_id` and not the loop index (`BUG-156`).
                            let row_uid = ui.scope_id().with(("snippet-row", row_id));
                            ui.scope_builder(egui::UiBuilder::new().scope_id(row_uid), |ui| {
                                egui::Frame::new()
                                    .stroke(Stroke::new(
                                        1.0,
                                        if bad[i] { p.warn } else { p.border },
                                    ))
                                    .corner_radius(theme::R_MD)
                                    .inner_margin(Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.spacing_mut().item_spacing.y = 6.0;
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            ui.allocate_ui(vec2(130.0, 32.0), |ui| {
                                                let r = widgets::text_input(
                                                    ui,
                                                    p,
                                                    &mut sn.trigger,
                                                    "trigger",
                                                    true,
                                                );
                                                ui.ctx().accesskit_node_builder(r.id, |n| {
                                                    n.set_label("Trigger")
                                                });
                                            });
                                            ui.allocate_ui(
                                                vec2((ui.available_width() - 38.0).max(0.0), 32.0),
                                                |ui| {
                                                    let r = widgets::text_input(
                                                        ui,
                                                        p,
                                                        &mut sn.description,
                                                        "Description (optional)",
                                                        false,
                                                    );
                                                    ui.ctx().accesskit_node_builder(r.id, |n| {
                                                        n.set_label("Description")
                                                    });
                                                },
                                            );
                                            if Button::icon(icons::TRASH, "Delete snippet")
                                                .show_icon(ui, p)
                                                .clicked()
                                            {
                                                remove = Some(i);
                                            }
                                        });
                                        let r = widgets::text_area(
                                            ui,
                                            p,
                                            &mut sn.body,
                                            "\\begin{figure}[t]\n  ${}\n\\end{figure}",
                                            3,
                                            true,
                                        );
                                        ui.ctx().accesskit_node_builder(r.id, |n| {
                                            n.set_label("Text to insert")
                                        });
                                    });
                            });
                        }
                    });
            });
            if let Some(i) = remove {
                list.remove(i);
                snippet_ids.remove(i);
            }
            if Button::new("New snippet")
                .with_icon(icons::PLUS)
                .show(ui, p)
                .clicked()
            {
                list.push(Snippet {
                    trigger: String::new(),
                    body: String::new(),
                    description: String::new(),
                });
                let id = *next_snippet_id;
                *next_snippet_id = next_snippet_id.wrapping_add(1).max(1);
                snippet_ids.push(id);
            }
        },
        Some(&mut |ui: &mut Ui| {
            if Button::new("Save")
                .kind(Kind::Primary)
                .enabled(problems == 0)
                .show(ui, p)
                .clicked()
            {
                save = true;
            }
            if Button::new("Cancel").show(ui, p).clicked() {
                cancel = true;
            }
            if problems > 0 {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let t = format!(
                        "{problems} snippet{} incomplete or repeated: fix {} to save.",
                        if problems == 1 { " is" } else { "s are" },
                        if problems == 1 { "it" } else { "them" }
                    );
                    ui.label(RichText::new(t).size(12.5).color(p.warn));
                });
            }
        }),
    );
    if save {
        widgets::modal_focus_restore_by_salt(ctx, "Snippets");
        let list = st.snippets.take().unwrap_or_default();
        st.snippet_ids.clear();
        s.snippets = (0..list.len())
            .filter(|&i| !invalid(&list, i))
            .map(|i| Snippet {
                trigger: list[i].trigger.trim().to_owned(),
                ..list[i].clone()
            })
            .collect();
        return Some(Out::Changed);
    }
    if r.closed || cancel {
        if cancel && !r.closed {
            widgets::modal_focus_restore_by_salt(ctx, "Snippets");
        }
        st.snippets = None;
        st.snippet_ids.clear();
    }
    None
}

pub(super) fn snippets_list_max_height(vh: f32) -> f32 {
    if !vh.is_finite() {
        return 80.0;
    }
    (vh - 250.0).clamp(80.0, (vh * 0.5).max(80.0))
}
