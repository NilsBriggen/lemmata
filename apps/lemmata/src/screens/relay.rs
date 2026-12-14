//! The screens of the optional lemmata-relay tools: the one-time privacy card, and the opt-in
//! crash report (an inspectable payload and a "Send crash report" button).
//!
//! Nothing here sends anything by itself. The app opens these only for a feature the user turned
//! on, and a report leaves the machine only on a click, as exactly the text shown.

use crate::icons;
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind};
use eframe::egui::{self, FontId, Margin, RichText, Stroke, Ui};
use lemmata_relay::{CrashPayload, DEFAULT_RELAY_URL, privacy_url};

/// The privacy policy the onboarding names: the hosted relay's.
pub fn hosted_privacy_url() -> String {
    privacy_url(DEFAULT_RELAY_URL)
}

/// A text link in the style Preferences uses: accent colour, underlined, hand cursor.
pub fn link(ui: &mut Ui, p: &Palette, text: &str) -> egui::Response {
    ui.add(
        egui::Label::new(
            RichText::new(text)
                .size(12.5)
                .underline()
                .color(p.accent_text),
        )
        .sense(egui::Sense::click()),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ── The one-time privacy card ────────────────────────────────────────────────────────────────

/// The two switches of the card. Both start off: a person who clicks nothing keeps the app
/// exactly as offline as it was.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Onboarding {
    pub share: bool,
    pub crash: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingOut {
    /// "Save": keep the switches as set.
    Save,
    /// "Keep everything offline", Esc or ×: both features stay off.
    KeepOffline,
    /// The privacy policy link.
    OpenPrivacy,
}

/// Records the answer. The card is answered once whatever the button: it is not shown again.
pub fn apply_onboarding(settings: &mut Settings, card: &Onboarding, out: OnboardingOut) {
    match out {
        OnboardingOut::Save => {
            settings.share_enabled = card.share;
            settings.crash_reporting_enabled = card.crash;
        }
        OnboardingOut::KeepOffline => {
            settings.share_enabled = false;
            settings.crash_reporting_enabled = false;
        }
        OnboardingOut::OpenPrivacy => return,
    }
    settings.relay_onboarding_seen = true;
}

const POINTS: [(&str, &str); 4] = [
    (
        "Off by default.",
        "Nothing leaves your computer unless you switch it on.",
    ),
    (
        "Zero-knowledge encryption.",
        "AES-256-GCM, with the key inside your link and never on the server.",
    ),
    (
        "No accounts, no tracking.",
        "Shared links expire on their own, up to 30 days.",
    ),
    (
        "Self-hostable.",
        "Point Lemmata at your own relay in Preferences.",
    ),
];

pub fn show_onboarding(
    ctx: &egui::Context,
    p: &Palette,
    card: &mut Onboarding,
) -> Option<OnboardingOut> {
    let out = std::cell::Cell::new(None);
    let r = widgets::modal_with(
        ctx,
        p,
        "Optional cloud tools — built so we can't see your work.",
        Some(
            "Lemmata works fully offline. These two extras are yours to switch on, now or later in Preferences.",
        ),
        520.0,
        |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            for (lead, rest) in POINTS {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    icons::show(ui, icons::CHECK, 14.0, p.ok);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{lead} {rest}"))
                                .size(13.0)
                                .color(p.ink_2),
                        )
                        .wrap(),
                    );
                });
            }
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(p.surface_2)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(theme::R_MD)
                .inner_margin(Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 10.0;
                    widgets::checkbox(ui, p, &mut card.share, "Enable \"Share for review\" links");
                    widgets::checkbox(ui, p, &mut card.crash, "Ask before sending crash reports");
                });
            if link(ui, p, "Read the privacy policy").clicked() {
                out.set(Some(OnboardingOut::OpenPrivacy));
            }
        },
        Some(&mut |ui: &mut Ui| {
            if Button::new("Save")
                .kind(Kind::Primary)
                .show(ui, p)
                .clicked()
            {
                out.set(Some(OnboardingOut::Save));
            }
            if Button::new("Keep everything offline").show(ui, p).clicked() {
                out.set(Some(OnboardingOut::KeepOffline));
            }
        }),
    );
    out.take()
        .or(r.closed.then_some(OnboardingOut::KeepOffline))
}

// ── The opt-in crash report ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendState {
    Idle,
    Sending,
    Sent,
    Failed(String),
}

/// A crash report the user may send, and what the dialog needs to show it.
pub struct CrashPrompt {
    /// The report file's name, to remember that it was answered.
    pub file: String,
    /// The exact text that is sent.
    pub json: String,
    /// What crashed, in a line.
    pub summary: String,
    /// The folder with the local report, shown beside the button.
    pub folder: String,
    /// "Inspect exact payload" is open.
    pub inspect: bool,
    pub state: SendState,
    /// Shown inside "Report a problem" instead of as a dialog of its own.
    pub in_report: bool,
}

impl CrashPrompt {
    pub fn new(file: String, payload: &CrashPayload, folder: String, in_report: bool) -> Self {
        Self {
            file,
            json: payload.to_json(),
            summary: payload.summary(),
            folder,
            inspect: false,
            state: SendState::Idle,
            in_report,
        }
    }

    pub fn can_send(&self) -> bool {
        matches!(self.state, SendState::Idle | SendState::Failed(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashOut {
    Send,
    /// "Don't send": the report is answered and stays on this computer.
    Decline,
    /// Closing after a send.
    Close,
    OpenPrivacy,
    OpenFolder,
}

/// "Inspect exact payload": a toggle, then the text that will be sent, nothing more.
pub fn payload_section(ui: &mut Ui, p: &Palette, prompt: &mut CrashPrompt) {
    ui.spacing_mut().item_spacing.y = 8.0;
    let label = if prompt.inspect {
        "Hide the payload"
    } else {
        "Inspect exact payload"
    };
    if Button::new(label)
        .kind(Kind::Ghost)
        .with_icon(if prompt.inspect {
            icons::CHEVRON_DOWN
        } else {
            icons::CHEVRON_RIGHT
        })
        .show(ui, p)
        .clicked()
    {
        prompt.inspect = !prompt.inspect;
    }
    if prompt.inspect {
        egui::Frame::new()
            .fill(p.surface_2)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(theme::R_MD)
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::both()
                    .id_salt("relay-crash-payload")
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&prompt.json)
                                    .font(FontId::monospace(11.5))
                                    .color(p.ink),
                            )
                            .extend()
                            .selectable(true),
                        );
                    });
            });
    }
}

/// The state line under the buttons: what happened to the last send.
pub fn send_status(ui: &mut Ui, p: &Palette, state: &SendState) {
    match state {
        SendState::Idle => {}
        SendState::Sending => {
            ui.label(RichText::new("Sending…").size(12.5).color(p.muted));
        }
        SendState::Sent => {
            ui.label(
                RichText::new("Sent. Thank you: that helps fix it.")
                    .size(12.5)
                    .color(p.ok),
            );
        }
        SendState::Failed(e) => {
            ui.add(egui::Label::new(RichText::new(e).size(12.5).color(p.error)).wrap());
        }
    }
}

/// The dialog shown at the start after a crash, when the user switched crash reports on.
pub fn show_crash_prompt(
    ctx: &egui::Context,
    p: &Palette,
    prompt: &mut CrashPrompt,
) -> Option<CrashOut> {
    let out = std::cell::Cell::new(None);
    let sent = prompt.state == SendState::Sent;
    let can_send = prompt.can_send();
    let sending = prompt.state == SendState::Sending;
    let folder = prompt.folder.clone();
    let summary = prompt.summary.clone();
    let r = widgets::modal_with(
        ctx,
        p,
        "Lemmata closed unexpectedly",
        Some("A crash report was saved on this computer. Nothing has been sent: you decide."),
        560.0,
        |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            if !summary.is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(&summary)
                            .font(FontId::monospace(12.0))
                            .color(p.ink),
                    )
                    .wrap(),
                );
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(RichText::new("Saved in ").size(12.5).color(p.muted));
                if link(ui, p, &folder).clicked() {
                    out.set(Some(CrashOut::OpenFolder));
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "The report has your Lemmata version, system and what the program was doing when it stopped. File paths are removed. It has no project text and no account, and it is deleted from the relay after 90 days.",
                    )
                    .size(12.5)
                    .color(p.muted),
                )
                .wrap(),
            );
            payload_section(ui, p, prompt);
            send_status(ui, p, &prompt.state);
            if link(ui, p, "Privacy policy").clicked() {
                out.set(Some(CrashOut::OpenPrivacy));
            }
        },
        Some(&mut |ui: &mut Ui| {
            if sent {
                if Button::new("Close")
                    .kind(Kind::Primary)
                    .show(ui, p)
                    .clicked()
                {
                    out.set(Some(CrashOut::Close));
                }
                return;
            }
            if Button::new(if sending {
                "Sending…"
            } else {
                "Send crash report"
            })
            .kind(Kind::Primary)
            .with_icon(icons::UPLOAD)
            .enabled(can_send)
            .show(ui, p)
            .clicked()
            {
                out.set(Some(CrashOut::Send));
            }
            if Button::new("Don't send")
                .enabled(!sending)
                .show(ui, p)
                .clicked()
            {
                out.set(Some(CrashOut::Decline));
            }
        }),
    );
    out.take().or_else(|| {
        r.closed.then_some(if sent {
            CrashOut::Close
        } else {
            CrashOut::Decline
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    fn payload() -> CrashPayload {
        CrashPayload {
            version: "4.6.0".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            target: "x86_64-unknown-linux-gnu".into(),
            panic_location: "src/x.rs:1:1".into(),
            message: "boom".into(),
            backtrace: "0: frame".into(),
            app_log_tail: None,
        }
    }

    #[test]
    fn saving_with_nothing_ticked_keeps_both_features_off_and_never_asks_again() {
        let mut s = Settings::default();
        apply_onboarding(&mut s, &Onboarding::default(), OnboardingOut::Save);
        assert!(!s.share_enabled && !s.crash_reporting_enabled);
        assert!(s.relay_onboarding_seen);
    }

    #[test]
    fn the_two_switches_are_independent() {
        for (share, crash) in [(true, false), (false, true), (true, true)] {
            let mut s = Settings::default();
            apply_onboarding(&mut s, &Onboarding { share, crash }, OnboardingOut::Save);
            assert_eq!((s.share_enabled, s.crash_reporting_enabled), (share, crash));
            assert!(s.relay_onboarding_seen);
        }
    }

    #[test]
    fn keeping_everything_offline_overrides_the_switches() {
        let mut s = Settings::default();
        let ticked = Onboarding {
            share: true,
            crash: true,
        };
        apply_onboarding(&mut s, &ticked, OnboardingOut::KeepOffline);
        assert!(!s.share_enabled && !s.crash_reporting_enabled);
        assert!(s.relay_onboarding_seen);
    }

    #[test]
    fn reading_the_policy_answers_nothing() {
        let mut s = Settings::default();
        apply_onboarding(&mut s, &Onboarding::default(), OnboardingOut::OpenPrivacy);
        assert!(!s.relay_onboarding_seen);
        assert_eq!(
            hosted_privacy_url(),
            "https://relay.lemmata.briggen.dev/privacy"
        );
    }

    fn card_harness() -> egui_kittest::Harness<'static, (Onboarding, Option<OnboardingOut>)> {
        crate::testing::cpu_harness_state(
            [900.0, 700.0],
            theme::LIGHT,
            |ui, (card, out): &mut (Onboarding, Option<OnboardingOut>)| {
                if let Some(o) = show_onboarding(ui.ctx(), &theme::LIGHT, card) {
                    *out = Some(o);
                }
            },
            (Onboarding::default(), None),
        )
    }

    #[test]
    fn the_card_says_what_it_is_and_starts_with_both_toggles_off() {
        let mut h = card_harness();
        h.run_steps(3);
        assert!(
            h.query_all_by_label("Optional cloud tools — built so we can't see your work.")
                .next()
                .is_some()
        );
        for label in [
            "Enable \"Share for review\" links",
            "Ask before sending crash reports",
        ] {
            assert!(h.query_by_label(label).is_some(), "{label} is offered");
        }
        assert_eq!(
            h.state().0,
            Onboarding {
                share: false,
                crash: false
            },
            "both start off"
        );
        assert!(h.query_by_label("Save").is_some());
        assert!(h.query_by_label("Keep everything offline").is_some());
        assert!(h.query_by_label("Read the privacy policy").is_some());
        assert!(h.state().1.is_none(), "nothing decided without a click");
    }

    #[test]
    fn ticking_one_toggle_and_saving_reports_exactly_that() {
        let mut h = card_harness();
        h.run_steps(3);
        h.get_by_label("Enable \"Share for review\" links").click();
        h.run_steps(2);
        h.get_by_label("Save").click();
        h.run_steps(2);
        let (card, out) = h.state();
        assert_eq!(
            *card,
            Onboarding {
                share: true,
                crash: false
            }
        );
        assert_eq!(*out, Some(OnboardingOut::Save));
    }

    #[test]
    fn keep_everything_offline_is_one_click() {
        let mut h = card_harness();
        h.run_steps(3);
        h.get_by_label("Keep everything offline").click();
        h.run_steps(2);
        assert_eq!(h.state().1, Some(OnboardingOut::KeepOffline));
    }

    #[test]
    fn the_crash_dialog_hides_the_payload_until_asked_and_then_shows_exactly_what_is_sent() {
        let prompt = CrashPrompt::new("crash-1.log".into(), &payload(), "/logs".into(), false);
        let json = prompt.json.clone();
        let mut h = crate::testing::cpu_harness_state(
            [900.0, 700.0],
            theme::LIGHT,
            |ui, (prompt, out): &mut (CrashPrompt, Option<CrashOut>)| {
                if let Some(o) = show_crash_prompt(ui.ctx(), &theme::LIGHT, prompt) {
                    *out = Some(o);
                }
            },
            (prompt, None),
        );
        h.run_steps(3);
        assert!(h.query_by_label("Send crash report").is_some());
        assert!(h.query_by_label("Inspect exact payload").is_some());
        assert!(h.query_by_label_contains("\"panic_location\"").is_none());
        h.get_by_label("Inspect exact payload").click();
        h.run_steps(3);
        assert!(h.state().0.inspect);
        assert!(
            h.query_by_label(&json).is_some(),
            "the shown text is the sent text"
        );
        h.get_by_label("Send crash report").click();
        h.run_steps(2);
        assert_eq!(h.state().1, Some(CrashOut::Send));
    }

    #[test]
    fn declining_and_a_second_send_after_failure_work() {
        let mut p = CrashPrompt::new("c.log".into(), &payload(), "/logs".into(), false);
        assert!(p.can_send());
        p.state = SendState::Sending;
        assert!(!p.can_send(), "no double send while one is under way");
        p.state = SendState::Failed("offline".into());
        assert!(p.can_send(), "a failed send may be tried again");
        p.state = SendState::Sent;
        assert!(!p.can_send());
    }
}
