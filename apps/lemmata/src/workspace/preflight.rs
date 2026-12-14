//! `Pre-flight check…`: the journal and conference checks of `lemmata preflight`, shown as a
//! sheet. The checks run off the UI thread (they read the whole project); a click on a located
//! finding jumps to its `file:line`.

use super::*;
use lemmata_preflight::{PreflightReport, ProfileName, Status};

/// The pre-flight sheet: which profile, and the report once it is in.
pub struct PreflightSheet {
    /// `None`: the profile `lemmata.toml` names, else `generic`.
    pub profile: Option<ProfileName>,
    /// `None` while the checks run.
    pub report: Option<Result<PreflightReport, String>>,
    /// Which request the report must answer: an older one's result is dropped.
    seq: u64,
}

impl Workspace {
    /// Opens the pre-flight sheet and runs the checks for the project's own profile.
    pub fn open_preflight(&mut self, backend: &Backend) {
        self.overlays.preflight = Some(PreflightSheet {
            profile: None,
            report: None,
            seq: 0,
        });
        self.run_preflight(backend);
    }

    /// Runs the checks again for the sheet's profile.
    fn run_preflight(&mut self, backend: &Backend) {
        self.timers.preflight_seq += 1;
        let seq = self.timers.preflight_seq;
        let Some(sheet) = &mut self.overlays.preflight else {
            return;
        };
        sheet.seq = seq;
        sheet.report = None;
        let profile = sheet.profile.map(|p| p.as_str().to_owned());
        Self::job(
            backend,
            move |shell| shell.preflight(profile),
            move |ws, _, res| {
                if let Some(sheet) = &mut ws.overlays.preflight
                    && sheet.seq == seq
                {
                    sheet.report = Some(res);
                }
            },
        );
    }

    pub(super) fn preflight_dialog(&mut self, ctx: &egui::Context, p: &Palette, backend: &Backend) {
        let Some(sheet) = &mut self.overlays.preflight else {
            return;
        };
        let mut done = false;
        let mut rerun = false;
        let mut again = false;
        let mut jump: Option<(String, u32)> = None;
        let r = widgets::modal_with(
            ctx,
            p,
            "Pre-flight check",
            Some(
                "Checks the project against a journal, conference or thesis profile before you submit it. It reads the last build.",
            ),
            600.0,
            |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                // The profile: the project's own, or one of the built-in ones.
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let choices = std::iter::once(None).chain(ProfileName::ALL.map(Some));
                    for choice in choices {
                        let label = choice.map_or("Project default", |c| c.as_str());
                        let kind = if sheet.profile == choice {
                            Kind::Primary
                        } else {
                            Kind::Ghost
                        };
                        if Button::new(label)
                            .kind(kind)
                            .size(widgets::Size::Sm)
                            .show(ui, p)
                            .clicked()
                            && sheet.profile != choice
                        {
                            sheet.profile = choice;
                            rerun = true;
                        }
                    }
                });
                match &sheet.report {
                    None => {
                        ui.label(
                            egui::RichText::new("Running the checks…")
                                .size(12.5)
                                .color(p.muted),
                        );
                    }
                    Some(Err(err)) => {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("Could not run the checks: {err}"))
                                    .size(12.5)
                                    .color(p.error),
                            )
                            .wrap(),
                        );
                    }
                    Some(Ok(report)) => {
                        report_view(ui, p, report, &mut jump);
                    }
                }
            },
            Some(&mut |ui: &mut Ui| {
                if Button::new("Done")
                    .kind(Kind::Primary)
                    .show(ui, p)
                    .clicked()
                {
                    done = true;
                }
                if Button::new("Check again")
                    .with_icon(icons::REFRESH_CW)
                    .show(ui, p)
                    .clicked()
                {
                    again = true;
                }
            }),
        );
        rerun |= again;
        if let Some((file, line)) = jump {
            self.overlays.preflight = None;
            self.goto(backend, &file, line as usize);
        } else if r.closed || done {
            self.overlays.preflight = None;
        } else if rerun {
            self.run_preflight(backend);
        }
    }
}

fn status_look(p: &Palette, status: Status) -> (crate::icons::Icon, egui::Color32) {
    match status {
        Status::Pass => (icons::CIRCLE_CHECK, p.ok),
        Status::Warn => (icons::TRIANGLE_ALERT, p.warn),
        Status::Fail => (icons::CIRCLE_X, p.error),
    }
}

/// The summary line and the findings, failures first.
fn report_view(
    ui: &mut Ui,
    p: &Palette,
    report: &PreflightReport,
    jump: &mut Option<(String, u32)>,
) {
    let s = report.summary;
    let pages = report
        .pages
        .map_or_else(|| "pages unknown".to_owned(), |n| format!("{n} pages"));
    ui.label(
        egui::RichText::new(format!(
            "{} profile · {} failed · {} warning{} · {} passed · {pages} · {} words",
            report.profile,
            s.fail,
            s.warn,
            if s.warn == 1 { "" } else { "s" },
            s.pass,
            sheets::group_digits(report.words),
        ))
        .font(FontId::new(12.5, theme::font::sans_500()))
        .color(if s.fail > 0 {
            p.error
        } else if s.warn > 0 {
            p.warn
        } else {
            p.ok
        }),
    );
    let mut items: Vec<&lemmata_preflight::Item> = report.items.iter().collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.status));
    egui::ScrollArea::vertical()
        .id_salt("preflight-items")
        .max_height(360.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_width(ui.available_width().max(80.0));
            ui.spacing_mut().item_spacing.y = 6.0;
            for item in items {
                let (icon, color) = status_look(p, item.status);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    icons::show(ui, icon, 14.5, color);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width().max(80.0));
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(item.check.title())
                                    .font(FontId::new(12.5, theme::font::sans_500()))
                                    .color(p.ink),
                            );
                            if let (Some(file), Some(loc)) = (&item.file, item.location())
                                && Button::new(&loc)
                                    .kind(Kind::Ghost)
                                    .size(widgets::Size::Sm)
                                    .show(ui, p)
                                    .on_hover_text("Open the file at this line")
                                    .clicked()
                            {
                                *jump = Some((file.clone(), item.line.unwrap_or(1)));
                            }
                        });
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&item.message).size(12.0).color(p.ink_2),
                            )
                            .wrap(),
                        );
                        if item.status != Status::Pass
                            && let Some(hint) = &item.hint
                        {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(hint).size(11.5).color(p.muted),
                                )
                                .wrap(),
                            );
                        }
                    });
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    /// Delivers the backend's messages until the sheet has its report.
    fn wait_for_report(ws: &mut Workspace, backend: &Backend, settings: &Settings) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ws
            .overlays
            .preflight
            .as_ref()
            .is_some_and(|s| s.report.is_none())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for the pre-flight report"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(backend, settings, msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn the_preflight_sheet_runs_off_thread_switches_profile_and_jumps_to_a_finding() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n% TODO: write the abstract\n\\begin{document}\nSee \\ref{missing}.\n\\end{document}\n",
        )
        .unwrap();
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let mut settings = Settings::default();

        ws.run_command(&ctx, "preflight", &backend, &mut settings);
        assert!(ws.modal_open());
        assert!(
            ws.overlays.preflight.as_ref().unwrap().report.is_none(),
            "the checks run off the UI thread"
        );
        wait_for_report(&mut ws, &backend, &settings);
        let report = ws
            .overlays
            .preflight
            .as_ref()
            .unwrap()
            .report
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(report.profile, ProfileName::Generic);
        assert_eq!(
            report.status_of(lemmata_preflight::CheckId::Todos),
            Some(Status::Warn)
        );
        assert_eq!(
            report.status_of(lemmata_preflight::CheckId::UnresolvedRefs),
            Some(Status::Fail)
        );

        let mut h = crate::testing::cpu_harness_state(
            [900.0, 700.0],
            crate::theme::LIGHT,
            |ui, (ws, backend): &mut (Workspace, Backend)| {
                ws.preflight_dialog(ui.ctx(), &crate::theme::LIGHT, backend);
            },
            (ws, backend),
        );
        h.run_steps(3);
        crate::testing::assert_ui_geometry(&h, "preflight sheet open");
        h.get_by_label_contains("Unresolved references");

        // Another profile runs the checks again, and a strict one fails the TODO.
        h.get_by_label("thesis").click();
        h.run_steps(2);
        assert_eq!(
            h.state().0.overlays.preflight.as_ref().unwrap().profile,
            Some(ProfileName::Thesis)
        );
        assert!(
            h.state()
                .0
                .overlays
                .preflight
                .as_ref()
                .unwrap()
                .report
                .is_none(),
            "a new profile starts a new run"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while h
            .state()
            .0
            .overlays
            .preflight
            .as_ref()
            .is_some_and(|s| s.report.is_none())
        {
            assert!(std::time::Instant::now() < deadline, "timed out");
            {
                let (ws, backend) = h.state_mut();
                while let Ok(msg) = backend.rx.try_recv() {
                    ws.on_msg(backend, &Settings::default(), msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        h.run_steps(2);
        let report = h
            .state()
            .0
            .overlays
            .preflight
            .as_ref()
            .unwrap()
            .report
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        assert_eq!(report.profile, ProfileName::Thesis);
        assert_eq!(
            report.status_of(lemmata_preflight::CheckId::Todos),
            Some(Status::Fail)
        );

        // A located finding is a button: it closes the sheet and goes to the line.
        h.get_by_label("main.tex:2").click();
        h.run_steps(2);
        assert!(h.state().0.overlays.preflight.is_none());
        assert!(
            h.state().0.tabs.pending_line.contains_key("main.tex")
                || h.state().0.tabs.editors.contains_key("main.tex")
        );
    }
}
