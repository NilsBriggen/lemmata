use super::super::Out;
use super::super::rows::setting_row;
use crate::icons::{self};
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{Button, Kind, Size};
use eframe::egui::Ui;

pub(super) fn show(
    ui: &mut Ui,
    p: &Palette,
    s: &mut Settings,
    tex: Option<&lemmata_shell::TexStatus>,
    out: &mut Option<Out>,
) -> bool {
    let changed = false;
    let det = tex.map(|t| &t.detection);
    let dist = match det.map(|d| &d.distribution) {
        Some(lemmata_tex::detect::Distribution::TexLive { year }) => format!(
            "TeX Live {}",
            year.map(|y| y.to_string()).unwrap_or_default()
        ),
        Some(lemmata_tex::detect::Distribution::Miktex { version }) => {
            format!("MiKTeX {}", version.clone().unwrap_or_default())
        }
        _ => "No TeX distribution found".into(),
    };
    let dir = det
        .and_then(|d| d.bin_dir.as_ref())
        .map(|b| format!(" in {}", b.display()))
        .unwrap_or_default();
    let desc = format!("{}{dir}", dist.trim_end());
    setting_row(ui, p, "TeX installation", Some(&desc), true, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if s.tex_dir.is_some()
            && Button::new("Find automatically")
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .show(ui, p)
                .clicked()
        {
            *out = Some(Out::AutoTex);
        }
        if Button::new("Choose TeX folder…")
            .with_icon(icons::FOLDER_OPEN)
            .size(Size::Sm)
            .show(ui, p)
            .clicked()
        {
            *out = Some(Out::ChooseTex);
        }
    });
    changed
}
