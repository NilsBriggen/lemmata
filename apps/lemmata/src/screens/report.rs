//! "Report a problem" (report.ts): a GitHub issue prefilled with what helps diagnose it, shown to
//! the user first. File paths are removed, since they often contain names.

use crate::theme::Palette;
use crate::widgets::{self, Button, Kind};
use eframe::egui::{self, FontId, Margin, RichText, Stroke, Ui, vec2};
use lemmata_log::{Diagnostic, Severity};
use lemmata_tex::detect::Distribution;
use regex::Regex;
use std::sync::LazyLock;

pub const ISSUES: &str = "https://github.com/NilsBriggen/lemmata/issues/new";

fn current_home_dir() -> Option<String> {
    std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok())
        .map(|h| h.trim_end_matches(['/', '\\']).to_owned())
        .filter(|h| h.len() > 1)
}

/// Replaces absolute paths (Unix, Windows, ~) with <path>. Folder names may hold spaces: both
/// Windows and Unix paths keep going through space-containing directory segments, and any path
/// starting with the user's known home directory or opened by a quote/bracket is scrubbed first.
pub fn scrub_paths(text: &str) -> String {
    let home = current_home_dir();
    scrub_paths_with_home(text, home.as_deref())
}

fn scrub_paths_with_home(text: &str, home: Option<&str>) -> String {
    // C:\Users\Jane Doe\a.tex, D:/x/a.tex, \\server\share\a.tex
    static WIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(^|[\s'"`(=])(?:[A-Za-z]:[\\/]|\\\\)(?:[^\\/\n'"`)]*[\\/])*[^\s'"`)\\/]*"#)
            .unwrap()
    });
    // `/home/jane/My Thesis/x.sty' : up to the closing quote or bracket
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(['"`(])(?:~|/)[^'"`)\n]*"#).unwrap());
    // /data/thesis/main.tex, /home/jane doe/My Thesis/main.tex, ~/texlive:
    // allows space-containing directory segments followed by `/`, without matching "and/or",
    // "3 / 4", "https://...", or crossing into a subsequent relative (` ./`) or absolute (` /`) path.
    static UNIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(^|[\s=])(?:~|/(?:[^\s'"`/():,;=]+(?: [^\s'"`/():,;=.][^\s'"`/():,;=]*)*))/(?:[^\s'"`/():,;=]+(?: [^\s'"`/():,;=.][^\s'"`/():,;=]*)*\/)*[^\s'"`]+"#,
        )
        .unwrap()
    });
    let mut text = WIN.replace_all(text, "${1}<path>").into_owned();
    text = QUOTED.replace_all(&text, "${1}<path>").into_owned();
    if let Some(home) = home
        .map(|h| h.trim_end_matches(['/', '\\']))
        .filter(|h| h.len() > 1)
    {
        let pat = format!(
            r#"(?P<pre>^|[\s'"`(=]){}(?:[/\\](?:[^\s'"`/\\():,;=]+(?: [^\s'"`/\\():,;=.][^\s'"`/\\():,;=]*)*[/\\])*[^\s'"`()\\/]*|(?P<post>[\s'"`():,;]|$))"#,
            regex::escape(home)
        );
        if let Ok(re) = Regex::new(&pat) {
            text = re.replace_all(&text, "${pre}<path>${post}").into_owned();
        }
    }
    UNIX.replace_all(&text, "${1}<path>").into_owned()
}

pub fn system_summary(version: &str, tex: Option<&lemmata_shell::TexStatus>) -> String {
    let dist = match tex.map(|t| &t.detection.distribution) {
        Some(Distribution::TexLive { year }) => {
            format!("TeX Live {}", year.map_or("?".into(), |y| y.to_string()))
        }
        Some(Distribution::Miktex { version }) => {
            format!("MiKTeX {}", version.as_deref().unwrap_or("?"))
        }
        _ => "unknown TeX".into(),
    };
    let missing: Vec<&str> = tex
        .map(|t| {
            t.detection
                .tools
                .iter()
                .filter(|x| x.path.is_none())
                .map(|x| x.name.as_str())
                .collect()
        })
        .unwrap_or_default();
    let os = tex.map_or(std::env::consts::OS.to_owned(), |t| t.os.name.clone());
    let missing = if missing.is_empty() {
        String::new()
    } else {
        format!(" (missing: {})", missing.join(", "))
    };
    format!("Lemmata {version}\nSystem: {os}\nTeX: {dist}{missing}")
}

/// The first five errors, with project-relative places.
pub fn error_summary(diagnostics: &[Diagnostic]) -> String {
    let lines: Vec<String> = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .take(5)
        .map(|d| {
            let place = match (&d.file, d.line) {
                (Some(f), l) => format!(
                    "{}{}: ",
                    f.strip_prefix("./").unwrap_or(f),
                    l.map(|l| format!(":{l}")).unwrap_or_default()
                ),
                (None, _) => String::new(),
            };
            format!("{place}{}", d.message)
        })
        .collect();
    scrub_paths(&lines.join("\n"))
}

pub fn issue_url(system: &str, log: &str) -> String {
    url::Url::parse_with_params(
        ISSUES,
        &[("template", "bug.yml"), ("system", system), ("log", log)],
    )
    .map(|u| u.to_string())
    .unwrap_or_else(|_| ISSUES.into())
}

pub enum Out {
    Close,
    Open(String),
    /// Something in the opt-in crash report section: send it, open the privacy page, …
    Relay(super::relay::CrashOut),
}

/// The dialog: the details in a box, then "Copy details" and "Open GitHub". With `relay` (crash
/// reports are switched on and a report was written) it also offers "Send crash report" and the
/// exact payload to inspect first.
pub fn show(
    ctx: &egui::Context,
    p: &Palette,
    system: &str,
    log: &str,
    relay: Option<&mut super::relay::CrashPrompt>,
) -> Option<Out> {
    let (mut open, mut cancel) = (false, false);
    let relay_out = std::cell::Cell::new(None);
    let relay_send = relay.as_ref().map(|r| (r.can_send(), r.state.clone()));
    let copied_id = egui::Id::unique("report-copied");
    let copied_at = ctx.data(|d| d.get_temp::<f64>(copied_id));
    let now = ctx.input(|i| i.time);
    let recently_copied = copied_at.is_some_and(|t| now - t < 2.0);
    if let Some(t) = copied_at
        && now - t < 2.0
    {
        let wait = (2.05 - (now - t)).clamp(0.05, 2.05);
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
    }
    let full_text = if log.is_empty() {
        system.to_owned()
    } else {
        format!("{system}\n\n{log}")
    };
    let copy_text = full_text.clone();

    let r = widgets::modal_with(
        ctx,
        p,
        "Report a problem",
        Some(
            "Opens a new GitHub issue with these details. You can edit everything before submitting; file paths are removed where Lemmata can tell, so read the text before you send it.",
        ),
        560.0,
        |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            // Compact system summary chips from the first lines of `system`.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for line in system.lines().filter(|l| !l.trim().is_empty()) {
                    egui::Frame::new()
                        .fill(p.surface_2)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(egui::CornerRadius::same(99))
                        .inner_margin(Margin::symmetric(9, 3))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(line.trim())
                                    .font(FontId::monospace(11.5))
                                    .color(p.ink_2),
                            );
                        });
                }
            });
            egui::Frame::new()
                .fill(p.surface_2)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(crate::theme::R_MD)
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let w = ui.available_width();
                    ui.allocate_ui(vec2(w, 240.0), |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(240.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&full_text)
                                            .font(FontId::monospace(12.0))
                                            .color(p.ink),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                            });
                    });
                });
            if let Some(prompt) = relay {
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.label(
                        RichText::new(format!(
                            "Newest crash report, saved in {} · ",
                            prompt.folder
                        ))
                        .size(12.5)
                        .color(p.muted),
                    );
                    if super::relay::link(ui, p, "Privacy policy").clicked() {
                        relay_out.set(Some(super::relay::CrashOut::OpenPrivacy));
                    }
                });
                super::relay::payload_section(ui, p, prompt);
                super::relay::send_status(ui, p, &prompt.state);
            }
        },
        Some(&mut |ui: &mut Ui| {
            if Button::new("Open GitHub")
                .kind(Kind::Primary)
                .with_icon(crate::icons::EXTERNAL_LINK)
                .show(ui, p)
                .clicked()
            {
                open = true;
            }
            if let Some((can_send, state)) = &relay_send
                && Button::new(if *state == super::relay::SendState::Sent {
                    "Crash report sent"
                } else {
                    "Send crash report"
                })
                .with_icon(crate::icons::UPLOAD)
                .enabled(*can_send)
                .show(ui, p)
                .clicked()
            {
                relay_out.set(Some(super::relay::CrashOut::Send));
            }
            if Button::new(if recently_copied {
                "Copied"
            } else {
                "Copy details"
            })
            .with_icon(if recently_copied {
                crate::icons::CHECK
            } else {
                crate::icons::COPY
            })
            .show(ui, p)
            .clicked()
            {
                ui.ctx().copy_text(copy_text.clone());
                ui.ctx().data_mut(|d| d.insert_temp(copied_id, now));
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs(2));
            }
            if Button::new("Cancel").show(ui, p).clicked() {
                cancel = true;
            }
        }),
    );
    if open {
        Some(Out::Open(issue_url(system, log)))
    } else if let Some(o) = relay_out.take() {
        Some(Out::Relay(o))
    } else if r.closed || cancel {
        Some(Out::Close)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // report.test.ts
    #[test]
    fn reports_leave_paths_out() {
        assert_eq!(
            scrub_paths("File /home/nils/thesis/main.tex not found"),
            "File <path> not found"
        );
        assert_eq!(scrub_paths("at C:\\Users\\Nils\\paper\\a.tex"), "at <path>");
        // Spaces in folder names, forward-slash drives, and roots nobody listed.
        assert_eq!(
            scrub_paths("File `/home/jane/My Thesis/x.sty' not found"),
            "File `<path>' not found"
        );
        assert_eq!(
            scrub_paths("in C:\\Users\\Jane Doe\\thesis\\a.tex"),
            "in <path>"
        );
        assert_eq!(scrub_paths("(D:/Documents/thesis/main.aux"), "(<path>");
        assert_eq!(
            scrub_paths("opened /data/thesis/main.tex ok"),
            "opened <path> ok"
        );
        assert_eq!(scrub_paths("in /root/x.tex"), "in <path>");
        assert_eq!(
            scrub_paths("a and/or b, 3 / 4, https://x.org/a"),
            "a and/or b, 3 / 4, https://x.org/a"
        );
        assert_eq!(
            scrub_paths("see ~/texlive/2026 and ./chapters/a.tex"),
            "see <path> and ./chapters/a.tex"
        );
        // Unquoted Unix paths with spaces in username or directory names (BUG-106).
        assert_eq!(
            scrub_paths_with_home("File /home/jane doe/My Thesis/main.tex not found", None),
            "File <path> not found"
        );
        assert_eq!(
            scrub_paths_with_home(
                "File /Users/Jane Doe/Documents/My Paper/main.tex not found",
                None
            ),
            "File <path> not found"
        );
        assert_eq!(
            scrub_paths_with_home(
                "opened /home/jane doe/a.tex and /home/jane doe/My Thesis/b.tex",
                Some("/home/jane doe")
            ),
            "opened <path> and <path>"
        );
        assert_eq!(
            scrub_paths_with_home("HOME=/home/jane doe", Some("/home/jane doe")),
            "HOME=<path>"
        );
        assert_eq!(
            scrub_paths_with_home(
                "see /home/jane doe/texlive/2026 and ./chapters/a.tex",
                Some("/home/jane doe")
            ),
            "see <path> and ./chapters/a.tex"
        );
        let d = |severity, file: Option<&str>, line, message: &str| Diagnostic {
            severity,
            kind: lemmata_log::Kind::Other,
            file: file.map(String::from),
            line,
            message: message.into(),
            hint: None,
            fix: None,
            secondary: false,
        };
        let s = error_summary(&[
            d(
                Severity::Error,
                Some("./main.tex"),
                Some(4),
                "Undefined control sequence.",
            ),
            d(Severity::Warning, None, None, "ignored"),
        ]);
        assert_eq!(s, "main.tex:4: Undefined control sequence.");
        let u = url::Url::parse(&issue_url("Lemmata 0.1.0", "x")).unwrap();
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["template"], "bug.yml");
        assert_eq!(q["system"], "Lemmata 0.1.0");
    }

    #[test]
    fn copied_label_schedules_repaint_and_reverts_after_timeout() {
        use egui_kittest::kittest::Queryable;
        let mut h = crate::testing::cpu_harness_state(
            [900.0, 600.0],
            crate::theme::LIGHT,
            |ui, (): &mut ()| {
                show(
                    ui.ctx(),
                    &crate::theme::LIGHT,
                    "Lemmata 4.1.1\nLinux",
                    "",
                    None,
                );
            },
            (),
        );
        h.run_steps(2);
        h.get_by_label("Copy details").click();
        h.run_steps(2);
        assert!(h.query_by_label("Copied").is_some());
        crate::testing::assert_timer_schedules_repaint(&h, "report Copied label reset");
        crate::testing::advance_time_and_step(&mut h, 2.2);
        assert!(
            h.query_by_label("Copy details").is_some(),
            "Copied label should revert after 2s"
        );
    }
}
