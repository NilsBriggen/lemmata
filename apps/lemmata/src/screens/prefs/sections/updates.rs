use super::super::rows::{setting_row, setting_switch};
use super::super::{Out, Prefs};
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{Button, Kind, Size};
use eframe::egui::{RichText, Ui};

pub(super) fn show(
    ui: &mut Ui,
    p: &Palette,
    st: &mut Prefs,
    s: &mut Settings,
    out: &mut Option<Out>,
) -> bool {
    let mut changed = false;
    changed |= setting_switch(
        ui,
        p,
        "Check for updates automatically",
        Some("Looks for new Lemmata releases on startup."),
        &mut s.check_for_updates,
        "Check for updates automatically",
        false,
    );
    changed |= setting_switch(
        ui,
        p,
        "Beta updates",
        Some(
            "Also offers test versions from the beta branch before they are released. They may have bugs; turning this off later doesn't go back to an older version.",
        ),
        &mut s.beta_updates,
        "Beta updates",
        false,
    );
    let ver = format!("Lemmata {}", env!("CARGO_PKG_VERSION"));
    setting_row(ui, p, "Current version", Some(&ver), true, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let label = if st.checking_updates {
            "Checking…"
        } else {
            "Check now"
        };
        if Button::new(label)
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .enabled(!st.checking_updates)
            .show(ui, p)
            .clicked()
        {
            *out = Some(Out::CheckUpdates);
        }
    });
    if let Some(m) = &st.update_message {
        ui.add_space(6.0);
        ui.label(RichText::new(m).size(12.5).color(p.muted));
    }
    changed
}
