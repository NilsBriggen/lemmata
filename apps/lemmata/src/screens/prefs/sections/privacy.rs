use super::super::rows::{setting_row, setting_switch};
use super::super::{Out, Prefs};
use crate::icons::{self};
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{self, Button, Kind, Size};
use eframe::egui::{self, RichText, Ui};

/// Takes a typed relay address: `Ok(true)` when it changed the setting, `Ok(false)` when it was
/// the same address, `Err` with a sentence for the user when it is no usable address (the saved
/// one stays).
pub(in crate::screens::prefs) fn commit_relay_url(
    s: &mut Settings,
    typed: &str,
) -> Result<bool, String> {
    let url = lemmata_relay::normalize_relay_url(typed).map_err(|e| e.to_string())?;
    if url == s.relay_url {
        return Ok(false);
    }
    s.relay_url = url;
    Ok(true)
}

pub(super) fn show(
    ui: &mut Ui,
    p: &Palette,
    st: &mut Prefs,
    s: &mut Settings,
    out: &mut Option<Out>,
) -> bool {
    let mut changed = false;
    ui.add(
                egui::Label::new(
                    RichText::new(
                        "Optional tools that use a lemmata-relay server. Both are off until you switch them on, and Lemmata works fully offline without them.",
                    )
                    .size(12.5)
                    .color(p.muted),
                )
                .wrap(),
            );
    ui.add_space(6.0);
    changed |= setting_switch(
        ui,
        p,
        "Share for review",
        Some(
            "Share an encrypted PDF link that reviewers open in a browser and comment on. The key stays in the link, so the relay cannot read your PDF or the comments.",
        ),
        &mut s.share_enabled,
        "Share for review",
        false,
    );
    changed |= setting_switch(
        ui,
        p,
        "Crash reports",
        Some(
            "After a crash, ask whether to send a report with file paths removed. Nothing is sent without your click, and you can inspect it first.",
        ),
        &mut s.crash_reporting_enabled,
        "Crash reports",
        false,
    );
    setting_row(
        ui,
        p,
        "Relay address",
        Some("The server both features use. Run your own and enter its address here."),
        false,
        |ui| {
            let shown = st.relay_url_edit.get_or_insert_with(|| s.relay_url.clone());
            let r = widgets::text_input(ui, p, shown, "https://", false);
            if r.lost_focus() {
                let typed = st.relay_url_edit.take().unwrap_or_default();
                match commit_relay_url(s, &typed) {
                    Ok(did_change) => {
                        st.relay_url_error = None;
                        changed |= did_change;
                    }
                    Err(e) => {
                        // Keep what was typed so it can be fixed.
                        st.relay_url_error = Some(e);
                        st.relay_url_edit = Some(typed);
                    }
                }
            }
        },
    );
    if let Some(e) = &st.relay_url_error {
        ui.add(egui::Label::new(RichText::new(e).size(12.5).color(p.error)).wrap());
    }
    let policy = lemmata_relay::privacy_url(&s.relay_base());
    setting_row(ui, p, "Privacy policy", Some(&policy), false, |ui| {
        if Button::new("Open")
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .with_icon(icons::EXTERNAL_LINK)
            .show(ui, p)
            .clicked()
        {
            *out = Some(Out::OpenUrl(policy.clone()));
        }
    });
    setting_row(
        ui,
        p,
        "Default relay",
        Some(lemmata_relay::DEFAULT_RELAY_URL),
        true,
        |ui| {
            if Button::new("Use default")
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .enabled(s.relay_url != lemmata_relay::DEFAULT_RELAY_URL)
                .show(ui, p)
                .clicked()
            {
                s.relay_url = lemmata_relay::DEFAULT_RELAY_URL.to_owned();
                st.relay_url_edit = None;
                st.relay_url_error = None;
                changed = true;
            }
        },
    );
    changed
}
