use super::super::rows::{setting_row, setting_select, setting_switch};
use crate::icons::{self};
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{self};
use eframe::egui::Ui;

pub(super) fn show(ui: &mut Ui, p: &Palette, s: &mut Settings, system_dark: bool) -> bool {
    let mut changed = false;
    setting_row(ui, p, "Theme", None, false, |ui| {
        let opts = [
            (Some(icons::MONITOR), "System"),
            (Some(icons::SUN), "Light"),
            (Some(icons::MOON), "Dark"),
        ];
        let sel = ["system", "light", "dark"]
            .iter()
            .position(|t| *t == s.theme)
            .unwrap_or(0);
        if let Some(i) = widgets::segmented(ui, p, &opts, sel, false) {
            s.theme = ["system", "light", "dark"][i].into();
            changed = true;
        }
    });
    let mut fonts: Vec<(String, String)> = vec![
        ("plex".into(), "IBM Plex Mono".into()),
        ("system".into(), "System monospace".into()),
    ];
    if !["plex", "system"].contains(&s.font_family.as_str()) {
        fonts.push((s.font_family.clone(), s.font_family.clone()));
    }
    for f in [
        "JetBrains Mono",
        "Fira Code",
        "Cascadia Code",
        "Source Code Pro",
        "Menlo",
        "Consolas",
    ] {
        if f != s.font_family {
            fonts.push((f.into(), format!("{f} (if installed)")));
        }
    }
    let opts: Vec<(&str, &str)> = fonts
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    changed |= setting_select(
        ui,
        p,
        "Editor font",
        Some("Any monospace font installed on this computer."),
        "Font",
        &mut s.font_family,
        &opts,
        false,
    );
    let mut size = format!("{}", s.font_size);
    let sizes: Vec<(String, String)> = [11, 12, 13, 14, 15, 16, 18, 20]
        .iter()
        .map(|n| (n.to_string(), format!("{n} px")))
        .collect();
    let opts: Vec<(&str, &str)> = sizes
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    if setting_select(
        ui,
        p,
        "Editor text size",
        None,
        "Editor text size",
        &mut size,
        &opts,
        false,
    ) {
        s.font_size = size.parse().unwrap_or(13.0);
        changed = true;
    }
    let mut lh = format!("{}", s.line_height);
    if setting_select(
        ui,
        p,
        "Line height",
        None,
        "Line height",
        &mut lh,
        &[
            ("1.4", "1.4"),
            ("1.5", "1.5"),
            ("1.65", "1.65"),
            ("1.8", "1.8"),
            ("2", "2"),
        ],
        false,
    ) {
        s.line_height = lh.parse().unwrap_or(1.65);
        changed = true;
    }
    let dark = s.dark(system_dark);
    let dark_desc = if dark {
        "Inverts the PDF pages while the dark theme is on."
    } else {
        "Only available when a dark theme is active."
    };
    let dark_a11y = if dark {
        "Dark PDF pages"
    } else {
        "Dark PDF pages (only in a dark theme)"
    };
    ui.add_enabled_ui(dark, |ui| {
        let mut on = s.pdf_dark;
        if setting_switch(
            ui,
            p,
            "Dark PDF pages",
            Some(dark_desc),
            &mut on,
            dark_a11y,
            false,
        ) {
            s.pdf_dark = on;
            changed = true;
        }
    });
    changed |= setting_switch(
        ui,
        p,
        "Reduce motion",
        Some("No fades or smooth scrolling."),
        &mut s.reduce_motion,
        "Reduce motion: no fades or smooth scrolling",
        true,
    );
    changed
}
