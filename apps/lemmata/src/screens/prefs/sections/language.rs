use super::super::rows::{setting_row, setting_select};
use super::super::{Out, Prefs};
use crate::icons::{self};
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, Size};
use eframe::egui::{self, Margin, RichText, Sense, Stroke, Ui, vec2};

pub(super) fn show(
    ui: &mut Ui,
    p: &Palette,
    st: &mut Prefs,
    s: &mut Settings,
    out: &mut Option<Out>,
) -> bool {
    let mut changed = false;
    let mut spell: Vec<(String, String)> =
        vec![("auto".into(), "Match the document's language".into())];
    for (code, label) in lemmata_spell::ALL_LANGUAGES {
        let note = st
            .dicts
            .iter()
            .find(|d| d.code == *code && !d.installed)
            .map(|d| {
                format!(
                    " (downloads {} MB)",
                    (d.size_kb as f32 / 1024.0).round().max(1.0)
                )
            })
            .unwrap_or_default();
        spell.push(((*code).into(), format!("{label}{note}")));
    }
    spell.push(("off".into(), "Off".into()));
    let opts: Vec<(&str, &str)> = spell
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let mut lang = s.spell_default.clone();
    let picked = ui
        .add_enabled_ui(st.downloading.is_none(), |ui| {
            setting_select(
                ui,
                p,
                "Spell check",
                Some("Used when a project does not set its own language."),
                "Spell check",
                &mut lang,
                &opts,
                false,
            )
        })
        .inner;
    if picked {
        st.spell_error = None;
        if matches!(lang.as_str(), "auto" | "off")
            || !st.dicts.iter().any(|d| d.code == lang && !d.installed)
        {
            s.spell_default = lang;
            changed = true;
        } else {
            st.downloading = Some(lang.clone());
            *out = Some(Out::Download(lang));
        }
    }
    if let Some(d) = &st.downloading {
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "Downloading the {} dictionary…",
                lemmata_spell::label(d)
            ))
            .size(12.5)
            .color(p.muted),
        );
    } else if let Some(e) = &st.spell_error {
        ui.add_space(6.0);
        ui.label(RichText::new(e).size(12.5).color(p.error));
    }
    if let Some(words) = st.personal_words.as_ref()
        && !words.is_empty()
    {
        let mut remove = None;
        let busy = st.personal_words_busy;
        egui::Frame::new()
            .inner_margin(Margin::symmetric(0, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let n = words.len();
                let arrow = if st.personal_words_open { "▾" } else { "▸" };
                let summary = format!(
                    "{arrow} {n} word{} in your personal dictionary",
                    if n == 1 { "" } else { "s" }
                );
                let toggle = ui.add(
                    egui::Label::new(RichText::new(summary).size(12.5).color(p.muted))
                        .sense(Sense::click()),
                );
                if toggle
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    st.personal_words_open = !st.personal_words_open;
                }
                if st.personal_words_open {
                    ui.add_space(6.0);
                    let w = ui.available_width();
                    ui.allocate_ui(vec2(w, 140.0), |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("personal-dic-words")
                            .max_height(140.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                                    for word in words.iter() {
                                        egui::Frame::new()
                                            .stroke(Stroke::new(1.0, p.border))
                                            .corner_radius(theme::R_SM)
                                            .inner_margin(Margin {
                                                left: 8,
                                                right: 0,
                                                top: 0,
                                                bottom: 0,
                                            })
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 2.0;
                                                    ui.label(
                                                        RichText::new(word).size(12.5).color(p.ink),
                                                    );
                                                    if Button::icon(
                                                        icons::X,
                                                        &format!("Remove {word}"),
                                                    )
                                                    .kind(Kind::Ghost)
                                                    .size(Size::Sm)
                                                    .icon_size(13.0)
                                                    .enabled(!busy)
                                                    .show_icon(ui, p)
                                                    .on_hover_text(
                                                        "Remove from personal dictionary",
                                                    )
                                                    .clicked()
                                                    {
                                                        remove = Some(word.clone());
                                                    }
                                                });
                                            });
                                    }
                                });
                            });
                    });
                }
            });
        let y = ui.cursor().top();
        ui.painter()
            .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, p.border));
        if let Some(word) = remove {
            st.personal_words_busy = true;
            st.personal_words_error = None;
            *out = Some(Out::RemovePersonalWord(word));
        }
    }
    if let Some(e) = &st.personal_words_error {
        ui.add_space(6.0);
        ui.label(RichText::new(e).size(12.5).color(p.error));
    }
    if !changed
        && out.is_none()
        && st.personal_words.is_none()
        && !st.personal_words_busy
        && st.personal_words_error.is_none()
    {
        st.personal_words_busy = true;
        *out = Some(Out::LoadPersonalWords);
    }
    let grammar_off = s.grammar == "off";
    if setting_select(
        ui,
        p,
        "Grammar check",
        Some("Check prose with LanguageTool (optional)."),
        "Grammar check",
        &mut s.grammar,
        &[
            ("off", "Off"),
            ("local", "LanguageTool on this computer"),
            ("custom", "LanguageTool at an address…"),
        ],
        grammar_off,
    ) {
        st.grammar_status = None;
        changed = true;
    }
    if s.grammar == "custom" {
        setting_row(ui, p, "Server address", None, false, |ui| {
            let r = widgets::text_input(ui, p, &mut s.grammar_url, "", true);
            if r.changed() {
                st.grammar_url_dirty = true;
            }
            if r.lost_focus() {
                s.grammar_url = s.grammar_url.trim().to_owned();
                st.grammar_url_dirty = false;
                changed = true;
            }
        });
    }
    if s.grammar != "off" {
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let to = if s.grammar == "local" {
                "the LanguageTool server on this computer (http://localhost:8081)"
            } else {
                "this server"
            };
            ui.label(
                RichText::new(format!("Your text goes to {to} and nowhere else. "))
                    .size(12.5)
                    .color(p.muted),
            );
            let link = ui.add(
                egui::Label::new(
                    RichText::new("Test the connection")
                        .size(12.5)
                        .underline()
                        .color(p.accent_text),
                )
                .sense(egui::Sense::click()),
            );
            if link
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                st.grammar_status = Some("checking…".into());
                *out = Some(Out::TestGrammar);
            }
            if let Some(g) = &st.grammar_status {
                ui.label(RichText::new(format!(" — {g}")).size(12.5).color(p.muted));
            }
        });
    }
    changed
}
