use super::super::Prefs;
use super::super::rows::{setting_row, setting_select, setting_switch};
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{self, Button, Kind, Size};
use eframe::egui::Ui;

pub(super) const INDENTS: [(&str, &str); 4] = [
    ("2", "2 spaces"),
    ("4", "4 spaces"),
    ("8", "8 spaces"),
    ("tab", "Tab"),
];

pub(super) fn show(ui: &mut Ui, p: &Palette, st: &mut Prefs, s: &mut Settings) -> bool {
    let mut changed = false;
    ui.push_id("save-mode", |ui| {
        setting_row(
            ui,
            p,
            "Save",
            Some("As I type saves automatically after a short pause."),
            false,
            |ui| {
                let sel = usize::from(s.autosave_ms == 0.0);
                if let Some(i) = widgets::segmented(
                    ui,
                    p,
                    &[(None, "As I type"), (None, "With Ctrl+S")],
                    sel,
                    false,
                ) {
                    s.autosave_ms = if i == 0 {
                        Settings::default().autosave_ms
                    } else {
                        0.0
                    };
                    changed = true;
                }
            },
        );
    });
    if s.autosave_ms > 0.0 {
        let mut delay = format!("{}", s.autosave_ms);
        if setting_select(
            ui,
            p,
            "Save delay",
            Some("Save after typing stops for this long."),
            "Save after typing stops for",
            &mut delay,
            &[
                ("300", "0.3 seconds"),
                ("600", "0.6 seconds"),
                ("1000", "1 second"),
                ("2000", "2 seconds"),
                ("5000", "5 seconds"),
            ],
            false,
        ) {
            s.autosave_ms = delay.parse().unwrap_or(Settings::default().autosave_ms);
            changed = true;
        }
    }
    ui.push_id("compile-mode", |ui| {
                setting_row(
                    ui,
                    p,
                    "Compile",
                    Some("Every save builds, autosaves included. Only on Ctrl+S builds when you press Ctrl+S or Recompile."),
                    false,
                    |ui| {
                    let sel = usize::from(!s.auto_compile);
                    if let Some(i) = widgets::segmented(
                        ui,
                        p,
                        &[(None, "Every save"), (None, "Only on Ctrl+S")],
                        sel,
                        false,
                    ) {
                        s.auto_compile = i == 0;
                        changed = true;
                    }
                });
            });
    changed |= setting_switch(
        ui,
        p,
        "Suggestions while typing",
        Some("Commands, environments, labels and citations."),
        &mut s.autocomplete,
        "Suggest commands, environments, labels and citations while typing",
        false,
    );
    setting_row(
        ui,
        p,
        "Snippets",
        Some("Short triggers that expand into LaTeX templates when you press Tab."),
        false,
        |ui| {
            let label = if s.snippets.is_empty() {
                "Add…".to_owned()
            } else {
                format!("Edit {}…", s.snippets.len())
            };
            let b = Button::new(&label)
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .enabled(s.autocomplete)
                .show(ui, p);
            let b = if s.autocomplete {
                b
            } else {
                b.on_disabled_hover_text("Snippets are offered by the suggestions, which are off")
            };
            if b.clicked() {
                st.snippets = Some(s.snippets.clone());
            }
        },
    );
    changed |= setting_switch(
        ui,
        p,
        "Rename matching \\end{…}",
        Some("Editing \\begin{…} renames its \\end{…}, and the other way round."),
        &mut s.env_sync,
        "Rename \\end{…} when \\begin{…} changes, and the other way round",
        false,
    );
    changed |= setting_switch(
        ui,
        p,
        "Close brackets and $ automatically",
        Some("Typing (, [, { or $ adds the closing one."),
        &mut s.auto_close,
        "Close brackets and dollar signs automatically",
        false,
    );
    changed |= setting_switch(
        ui,
        p,
        "Code folding",
        Some("Fold sections and environments from the gutter."),
        &mut s.folding,
        "Code folding for sections and environments",
        false,
    );
    changed |= setting_switch(
        ui,
        p,
        "Maths preview",
        Some("Shows maths rendered while the cursor is in it. Esc hides it for that formula."),
        &mut s.math_preview,
        "Maths preview",
        false,
    );
    let mut indent = match &s.indent {
        serde_json::Value::String(t) if t == "tab" => "tab".to_owned(),
        v => v
            .as_u64()
            .or_else(|| v.as_f64().map(|f| f.round() as u64))
            .unwrap_or(2)
            .to_string(),
    };
    if setting_select(
        ui,
        p,
        "Indentation",
        None,
        "Indentation",
        &mut indent,
        &INDENTS,
        false,
    ) {
        s.indent = if indent == "tab" {
            serde_json::Value::from("tab")
        } else {
            serde_json::Value::from(indent.parse::<u64>().unwrap_or(2))
        };
        changed = true;
    }
    changed |= setting_switch(
        ui,
        p,
        "Wrap long lines",
        None,
        &mut s.word_wrap,
        "Wrap long lines",
        false,
    );
    changed |= setting_switch(
        ui,
        p,
        "Line numbers",
        None,
        &mut s.line_numbers,
        "Line numbers",
        false,
    );
    changed |= setting_switch(
        ui,
        p,
        "Continue \\item on Enter",
        Some("Insert a new \\item when pressing Enter inside a list."),
        &mut s.auto_item,
        "Insert a new item when pressing Enter inside a list",
        true,
    );
    changed
}
