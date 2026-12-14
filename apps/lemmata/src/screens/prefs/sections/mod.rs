use super::{AppSection, Out, Prefs};
use crate::store::Settings;
use crate::theme::Palette;
use eframe::egui::Ui;

mod ai;
mod appearance;
mod editing;
mod files;
mod language;
mod privacy;
mod tex;
mod updates;

#[cfg(test)]
pub(in crate::screens::prefs) use self::ai::{key_storage, saved_key_note};
pub(in crate::screens::prefs) use self::privacy::commit_relay_url;

pub(super) fn show_app_section(
    ui: &mut Ui,
    p: &Palette,
    st: &mut Prefs,
    s: &mut Settings,
    tex: Option<&lemmata_shell::TexStatus>,
    system_dark: bool,
    out: &mut Option<Out>,
) {
    let mut changed = false;
    match st.app_section {
        AppSection::Appearance => changed |= appearance::show(ui, p, s, system_dark),
        AppSection::Editing => changed |= editing::show(ui, p, st, s),
        AppSection::Language => changed |= language::show(ui, p, st, s, out),
        AppSection::Files => changed |= files::show(ui, p, s),
        AppSection::Tex => changed |= tex::show(ui, p, s, tex, out),
        AppSection::Ai => changed |= ai::show(ui, p, st, s),
        AppSection::Privacy => changed |= privacy::show(ui, p, st, s, out),
        AppSection::Updates => changed |= updates::show(ui, p, st, s, out),
    }
    if changed && out.is_none() {
        *out = Some(Out::Changed);
    }
}
