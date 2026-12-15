use super::super::rows::setting_row;
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{self};
use eframe::egui::Ui;

pub(super) fn show(ui: &mut Ui, p: &Palette, s: &mut Settings) -> bool {
    let mut changed = false;
    let desc = if s.trash_mode != "system" {
        "Deleted files stay in the project folder for 7 days (Recently deleted), then are removed for good."
    } else {
        "Deleted files go straight to your system trash."
    };
    setting_row(ui, p, "Deleted files", Some(desc), true, |ui| {
        let sel = usize::from(s.trash_mode == "system");
        if let Some(i) = widgets::segmented(
            ui,
            p,
            &[(None, "Keep for Undo"), (None, "System trash")],
            sel,
            false,
        ) {
            s.trash_mode = if i == 0 { "project" } else { "system" }.into();
            changed = true;
        }
    });
    changed
}
