use super::*;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

pub(crate) fn dirs(root: &std::path::Path) -> Dirs {
    Dirs {
        config: root.join("config"),
        data: root.join("data"),
        cache: root.join("cache"),
    }
}

pub(crate) fn app<'a>(root: &std::path::Path) -> Harness<'a, App> {
    let d = dirs(root);
    Harness::builder()
        .with_size(crate::testing::WINDOW)
        .build_eframe(move |cc| {
            cc.egui_ctx.add_font_provider(std::sync::Arc::new(
                egui_system_font_provider::SystemFontProvider::new(),
            ));
            App::with_dirs(cc, d)
        })
}

/// How long [`settle`] may take before it fails: opening a project builds its PDF, and on a
/// loaded CI runner a build can take minutes.
const SETTLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Consecutive frames with no pending work and no immediate repaint request that count as
/// settled. A repaint request makes egui repaint twice, so the run after one is already long.
const QUIET_FRAMES: usize = 2;

/// Steps until the app is quiescent: no background job or message pending, no build, analysis,
/// PDF load or text layer in flight, and [`QUIET_FRAMES`] frames in a row that neither reported
/// pending work nor asked for an immediate repaint.
///
/// A background thread that sends a message requests a repaint, so its result is drained and
/// its effects drawn before the run of quiet frames can complete: a snapshot is never taken
/// while a result is still on its way in.
pub(crate) fn settle(h: &mut Harness<App>) {
    let start = std::time::Instant::now();
    let mut quiet = 0;
    loop {
        h.step();
        let repainting = h
            .output()
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .is_some_and(|v| v.repaint_delay == std::time::Duration::ZERO);
        if h.state().is_settled() && !repainting {
            quiet += 1;
            if quiet >= QUIET_FRAMES {
                return;
            }
        } else {
            quiet = 0;
        }
        assert!(
            start.elapsed() < SETTLE_TIMEOUT,
            "the screen did not settle within {SETTLE_TIMEOUT:?}: still pending {:?}; repaint causes {:?}",
            h.state().pending_work(),
            h.ctx.repaint_causes()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Everything the app still has in flight, named for [`settle`]'s timeout message.
impl App {
    pub(crate) fn pending_work(&self) -> Vec<&'static str> {
        let mut pending = Vec::new();
        if self.migrating.is_some() {
            pending.push("the legacy settings migration");
        }
        if self.checking {
            pending.push("the TeX check");
        }
        let project = self
            .project
            .as_ref()
            .map_or_else(|| self.backend.project(), |ws| ws.project);
        if self.backend.pending_project_jobs(project) > 0 {
            pending.push("a background job");
        }
        if let Some(ws) = &self.project {
            pending.extend(ws.pending_work());
        }
        pending
    }

    /// Nothing is in flight: see [`Self::pending_work`].
    pub(crate) fn is_settled(&self) -> bool {
        self.pending_work().is_empty()
    }
}

/// Steps until `found` holds; the backend answers from other threads.
/// Compares the screen with its reference once it has settled: no build running or due,
/// and the PDF (if the build made one) drawn.
pub(crate) fn snap(h: &mut Harness<App>, name: &str) {
    settle(h);
    wait_for(h, "a settled screen", |h| {
        let frame = h.ctx.cumulative_frame_nr();
        h.state().project.as_ref().is_none_or(|ws| {
            !ws.build.building
                && ws.build.deadline.is_none()
                && !ws.build.pdf_loading
                && ws
                    .build
                    .outcome
                    .as_ref()
                    .and_then(|o| o.pdf.as_ref())
                    .is_none_or(|_| ws.pane.view.settled(frame))
        })
    });
    // The pointer would leave hover states on whatever it last clicked (not mid-drag: the
    // drag is the picture then).
    if !h.ctx.input(|i| i.pointer.any_down()) {
        h.event(egui::Event::PointerGone);
    }
    settle(h);
    h.try_snapshot_options(name, &loose()).unwrap();
}

/// [`snap`] as `<name>-light`, then the same screen in the dark theme as `<name>-dark`.
pub(crate) fn snap_themes(h: &mut Harness<App>, name: &str) {
    snap(h, &format!("{name}-light"));
    let before = std::mem::replace(&mut h.state_mut().settings.theme, "dark".into());
    h.run_steps(3);
    snap(h, &format!("{name}-dark"));
    h.state_mut().settings.theme = before;
    h.run_steps(3);
}

/// Whole screens hold a clock, a build's time, a fading SyncTeX box and a PDF that may sit a
/// few pixels lower: up to about 0.5% of the screen may differ. The references are drawn on
/// Linux; macOS and Windows antialias text otherwise and build the PDF with another TeX, so
/// there 5% may (a broken layout moves 20% and more).
pub(crate) fn loose() -> egui_kittest::SnapshotOptions {
    egui_kittest::SnapshotOptions::new().max_failed_pixels(
        egui_kittest::OsThreshold::new(6000)
            .macos(63_000)
            .windows(63_000),
    )
}

/// Tests that build skip without TeX, unless LEMMATA_REQUIRE_TEX is set (CI's job with TeX
/// Live), where skipping would hide a broken install.
pub(crate) fn without_tex<T>() -> Option<T> {
    assert!(
        std::env::var_os("LEMMATA_REQUIRE_TEX").is_none(),
        "LEMMATA_REQUIRE_TEX is set, but TeX wasn't found"
    );
    None
}

pub(crate) fn wait_for(h: &mut Harness<App>, what: &str, found: impl Fn(&Harness<App>) -> bool) {
    let start = std::time::Instant::now();
    while !found(h) {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        h.step();
    }
}

#[cfg(unix)]
#[test]
fn a_slow_tex_probe_does_not_delay_reopening_the_project() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = crate::testing::tempdir().unwrap();
    let project = tmp.path().join("paper");
    let tex = tmp.path().join("tex");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir(&tex).unwrap();
    std::fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    for (name, script) in [
        ("pdflatex", "#!/bin/sh\nsleep 10\n"),
        ("latexmk", "#!/bin/sh\nexit 0\n"),
    ] {
        let path = tex.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let d = dirs(tmp.path());
    let mut recents = Recents::default();
    recents.remember(&project.to_string_lossy(), 1.0);
    recents.save(&d);
    let mut settings = Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        tex_dir: Some(tex.to_string_lossy().into_owned()),
        ..Settings::default()
    };
    settings.set_trust(canonical_str(&project), Some(true));
    settings.save(&d).unwrap();
    let mut h = app(tmp.path());
    assert!(h.state().started, "startup must not wait for TeX detection");
    let start = std::time::Instant::now();
    while h.state().project.is_none() {
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.step();
    }
}

#[test]
fn returning_focus_rechecks_tex_once() {
    let tmp = crate::testing::tempdir().unwrap();
    let mut h = app(tmp.path());
    let app = h.state_mut();
    app.tex = None;
    app.checking = false;
    app.focus_changed(Some(false));
    app.focus_changed(Some(true));
    assert!(app.checking, "focus returned without a TeX recheck");
    app.checking = false;
    app.focus_changed(Some(true));
    assert!(
        !app.checking,
        "an unchanged focus state started another probe"
    );
}

#[test]
fn settings_changes_coalesce_before_writing() {
    let tmp = crate::testing::tempdir().unwrap();
    let d = dirs(tmp.path());
    Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    }
    .save(&d)
    .unwrap();
    let mut h = app(tmp.path());
    let path = d.config.join("settings.json");
    std::fs::remove_file(&path).unwrap();
    let ctx = h.state().backend.ctx().clone();
    for _ in 0..10 {
        h.state_mut().save_settings(&ctx);
    }
    assert!(!path.exists(), "every change wrote the settings file");
    std::thread::sleep(std::time::Duration::from_millis(350));
    h.run_steps(2);
    assert!(path.exists(), "the final change was not flushed");
}

#[test]
fn the_window_zoom_is_kept_for_the_next_start() {
    let tmp = crate::testing::tempdir().unwrap();
    let d = dirs(tmp.path());
    let settings = Settings {
        ui_zoom: 1.25,
        ..Settings::default()
    };
    settings.save(&d).unwrap();
    let mut h = app(tmp.path());
    h.run_steps(2);
    assert_eq!(h.ctx.zoom_factor(), 1.25);
    h.ctx.set_zoom_factor(1.5);
    h.run_steps(2);
    std::thread::sleep(std::time::Duration::from_millis(300));
    h.run_steps(2);
    assert_eq!(Settings::load(&d).ui_zoom, 1.5);
}

#[test]
fn first_run_goes_from_welcome_or_onboarding_to_the_library() {
    let tmp = crate::testing::tempdir().unwrap();
    let mut h = app(tmp.path());
    wait_for(&mut h, "the first screen", |h| {
        h.query_by_label("Skip setup").is_some() || h.query_by_label("Check again").is_some()
    });
    if h.query_by_label("Check again").is_some() {
        // No TeX on this machine: onboarding, and "Continue without compiling" gets past it.
        h.get_by_label("Continue without compiling").click();
        // The sidebar's button and the empty library's both say it.
        wait_for(&mut h, "the library", |h| {
            h.query_all_by_label("New project").next().is_some()
        });
        return;
    }
    h.get_by_label("Skip setup").click();
    wait_for(&mut h, "the empty library", |h| {
        h.query_by_label_contains("No projects yet").is_some()
    });
    wait_for(&mut h, "first-run settings to flush", |_h| {
        Settings::load(&dirs(tmp.path())).first_run_done
    });
}

/// A returning user with one project in `tmp`, back in the library; new projects default to `tmp`.
pub(crate) fn in_library(tmp: &std::path::Path) -> Option<Harness<'static, App>> {
    let project = tmp.join("paper");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let d = dirs(tmp);
    let mut recents = Recents::default();
    recents.remember(&project.to_string_lossy(), 1.0);
    recents.save(&d);
    let mut settings = Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    };
    settings.set_trust(canonical_str(&project), Some(true));
    settings.save(&d).unwrap();
    let mut h = app(tmp);
    wait_for(&mut h, "the project or onboarding", |h| {
        h.query_by_label("Back to all projects").is_some()
            || h.query_by_label("Check again").is_some()
    });
    wait_for(&mut h, "TeX detection", |h| !h.state().checking);
    if !h.state().project.as_ref().is_some_and(|ws| ws.tex_ready) {
        return without_tex();
    }
    h.query_by_label("Back to all projects")?;
    h.get_by_label("Back to all projects").click();
    wait_for(&mut h, "the library", |h| {
        h.query_by_label("Your projects").is_some()
    });
    Some(h)
}

#[test]
fn a_new_project_from_the_gallery_is_created_and_opened() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some(mut h) = in_library(tmp.path()) else {
        return;
    };
    h.get_all_by_label("New project").next().unwrap().click();
    // The collection's templates can reorder the categories; wait until they're in,
    // and let the newly opened modal settle its centred Area size before clicking by position.
    wait_for(&mut h, "the categories", |h| {
        h.query_by_label("Papers").is_some()
            && h.query_by_label_contains("Getting more templates")
                .is_none()
    });
    h.run_steps(2);
    h.get_by_label("Papers").click();
    wait_for(&mut h, "the Article template", |h| {
        h.query_by_label("Article").is_some()
    });
    h.get_by_label("Article").click();
    // The dialog re-centres a frame after its content changes; let it settle before clicking by position.
    h.run_steps(3);
    h.get_by_label("Folder name").click();
    h.run_steps(1);
    h.get_by_label("Folder name").type_text("thesis-draft");
    h.run_steps(2);
    h.get_by_label("Create project").click();
    wait_for(&mut h, "the new project", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|w| w.info.name == "thesis-draft")
            && h.query_by_label("Back to all projects").is_some()
    });
    assert!(
        tmp.path().join("thesis-draft/main.tex").is_file(),
        "the template was copied next to the last project"
    );
    assert!(
        Recents::load(&dirs(tmp.path())).0[0]
            .path
            .ends_with("thesis-draft")
    );
}

#[test]
fn a_repository_is_cloned_and_opened() {
    let tmp = crate::testing::tempdir().unwrap();
    let repo = tmp.path().join("remote/origin");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(
        repo.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !(git(&["init", "-q"])
        && git(&["add", "."])
        && git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "x",
        ]))
    {
        return; // No git here.
    }
    let Some(mut h) = in_library(tmp.path()) else {
        return;
    };
    h.get_by_label("Clone a repository…").click();
    wait_for(&mut h, "the clone dialog", |h| {
        h.query_by_label("Repository URL").is_some()
    });
    h.get_by_label("Repository URL")
        .type_text(&repo.to_string_lossy());
    h.run_steps(2);
    h.get_by_label("Clone").click();
    // Someone else's repository: asked first, never trusted on its own.
    wait_for(&mut h, "the trust question", |h| {
        h.query_by_label("Open restricted").is_some()
    });
    h.get_by_label("Open restricted").click();
    wait_for(&mut h, "the cloned project", |h| {
        h.query_by_label("Back to all projects").is_some()
    });
    assert!(tmp.path().join("origin/main.tex").is_file());
    // The folder name followed the URL; the clone sits next to the last project.
    assert!(
        Recents::load(&dirs(tmp.path())).0[0]
            .path
            .ends_with("origin")
    );
}

#[test]
fn an_overleaf_zip_is_imported_and_opened() {
    let tmp = crate::testing::tempdir().unwrap();
    // An Overleaf "Download → Source" zip: the project's files at the top level.
    let zip_path = tmp.path().join("Seminar paper.zip");
    {
        let mut z = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        z.start_file("main.tex", zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(
            &mut z,
            b"\\documentclass{article}\n\\begin{document}\nz\n\\end{document}\n",
        )
        .unwrap();
        z.finish().unwrap();
    }
    let Some(mut h) = in_library(tmp.path()) else {
        return;
    };
    // What the file picker hands back after "Import from Overleaf…".
    let ctx = h.ctx.clone();
    h.state_mut()
        .on_msg(&ctx, Msg::Picked(Pick::OverleafZip, Some(zip_path)));
    wait_for(&mut h, "the zip's contents", |h| {
        h.query_by_label("Folder name").is_some()
    });
    h.run_steps(3);
    h.get_by_label("Import").click();
    wait_for(&mut h, "the trust question", |h| {
        h.query_by_label("Trust").is_some()
    });
    h.get_by_label("Trust").click();
    wait_for(&mut h, "the imported project", |h| {
        h.query_by_label("Back to all projects").is_some()
    });
    let opened = &Recents::load(&dirs(tmp.path())).0[0].path;
    assert!(
        std::path::Path::new(opened).join("main.tex").is_file(),
        "{opened}"
    );
}

#[test]
fn a_project_saved_as_template_is_offered_for_new_projects() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some(mut h) = in_library(tmp.path()) else {
        return;
    };
    h.get_by_label("Actions for paper").click();
    wait_for(&mut h, "the project menu", |h| {
        h.query_by_label("Save as template…").is_some()
    });
    h.get_by_label("Save as template…").click();
    wait_for(&mut h, "the dialog", |h| {
        h.query_by_label("Save template").is_some()
    });
    h.run_steps(3);
    h.get_by_label("Save template").click();
    wait_for(&mut h, "the saved note", |h| {
        h.query_by_label_contains("Template “paper” saved")
            .is_some()
    });
    h.get_all_by_label("New project").next().unwrap().click();
    wait_for(&mut h, "My templates", |h| {
        h.query_by_label("My templates").is_some()
    });
}

pub(crate) fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let t = to.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

/// The article fixture as the last project, opened by the app; None without TeX.
/// A folder as the trust lists key it.
pub(crate) fn canonical_str(p: &std::path::Path) -> String {
    lemmata_project::canonical(p)
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or_else(|_| p.to_string_lossy().into_owned())
}

/// Trusts `path` before the test opens it: the trust question has its own test.
pub(crate) fn trust(h: &mut Harness<'static, App>, path: &std::path::Path) {
    h.state_mut()
        .settings
        .set_trust(canonical_str(path), Some(true));
}

pub(crate) fn in_article(
    tmp: &std::path::Path,
) -> Option<(Harness<'static, App>, std::path::PathBuf)> {
    in_article_with(tmp, Settings::default())
}

pub(crate) fn in_article_with(
    tmp: &std::path::Path,
    settings: Settings,
) -> Option<(Harness<'static, App>, std::path::PathBuf)> {
    in_article_edited(tmp, settings, |_| {})
}

/// The article fixture, changed by `edit` before the app opens it.
pub(crate) fn in_article_edited(
    tmp: &std::path::Path,
    settings: Settings,
    edit: impl FnOnce(&std::path::Path),
) -> Option<(Harness<'static, App>, std::path::PathBuf)> {
    let project = tmp.join("rl-thesis");
    copy_dir(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article"),
        &project,
    );
    edit(&project);
    let project = lemmata_project::canonical(&project).unwrap();
    let d = dirs(tmp);
    let mut recents = Recents::default();
    recents.remember(&project.to_string_lossy(), 1.0);
    recents.save(&d);
    let mut settings = Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..settings
    };
    // The fixture is ours: the trust question has its own test.
    settings.set_trust(project.as_path(), Some(true));
    settings.save(&d).unwrap();
    let mut h = app(tmp);
    let opened = |h: &Harness<App>| h.query_all_by_label("main.tex").next().is_some();
    wait_for(&mut h, "the project or onboarding", |h| {
        opened(h) || h.query_by_label("Check again").is_some()
    });
    if !opened(&h) {
        return without_tex();
    }
    wait_for(&mut h, "TeX detection", |h| !h.state().checking);
    if !h.state().project.as_ref().is_some_and(|ws| ws.tex_ready) {
        return without_tex();
    }
    wait_for(&mut h, "the main file", |h| {
        h.query_by_label("Text of main.tex").is_some()
    });
    wait_for(&mut h, "the outline", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.analysis.total_words > 0)
    });
    h.run_steps(3);
    Some((h, project))
}

#[test]
fn the_editor_screen_shows_the_project() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    // Opening builds; the snapshot shows the PDF it made.
    wait_for(&mut h, "the build", |h| {
        h.query_by_label_contains("Compiled in").is_some()
    });
    wait_for(&mut h, "the PDF", |h| {
        h.state().project.as_ref().unwrap().pane.view.rendered()
    });
    h.run_steps(3);
    snap(&mut h, "editor-split-light");
    assert!(h.query_by_label("Recompile").is_some());
    assert!(
        h.query_by_label("method.tex").is_some(),
        "the tree lists the chapters"
    );
}

#[test]
fn opening_builds_and_the_pdf_shows_with_its_logs_and_synctex() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the build", |h| {
        h.query_by_label_contains("Compiled in").is_some()
            || h.query_by_label_contains("error").is_some()
    });
    wait_for(&mut h, "the PDF", |h| h.query_by_label("Page").is_some());
    let _ = project;
    let ws = h.state().project.as_ref().unwrap();
    assert_eq!(ws.pane.view.page_count(), 1);
    assert!(ws.pane.view.outline.is_empty(), "no hyperref, no bookmarks");

    // The Problems sidebar opens alongside the PDF; Raw log replaces the PDF and comes back.
    h.get_by_label("Build issues").click();
    h.run_steps(2);
    assert!(h.query_by_label("Raw log").is_some());
    h.get_by_label("Raw log").click();
    wait_for(&mut h, "the raw log", |h| {
        h.query_by_label("Back to PDF").is_some() && h.query_by_label_contains("This is").is_some()
    });
    h.get_by_label("Back to PDF").click();
    h.run_steps(2);
    assert!(!h.state().project.as_ref().unwrap().build.raw_log_open);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Problems")
        .click();
    h.run_steps(2);
    assert!(!h.state().settings.sidebar_open);

    // Ctrl+J on \maketitle shows that line in the PDF; a click on that box goes back.
    {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.goto(&app.backend, "main.tex", 10);
    }
    h.run_steps(2);
    {
        let app = h.state_mut();
        app.project.as_mut().unwrap().sync_forward(&app.backend);
    }
    wait_for(&mut h, "the SyncTeX box", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .pane
            .view
            .highlighted()
            .is_some()
    });

    // Searching the PDF finds the title.
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .pane
        .view
        .search("expected return", true);
    wait_for(&mut h, "the search", |h| {
        h.state().project.as_ref().unwrap().pane.view.match_count() > 0
    });
    // The SyncTeX box fades after 1.8 s; the search can be quicker than that.
    wait_for(&mut h, "the SyncTeX box to fade", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .pane
            .view
            .highlighted()
            .is_none()
    });
    h.run_steps(2);
    snap_themes(&mut h, "editor-split-built");
}

#[test]
fn a_broken_document_lists_its_problems_with_the_source_around_them() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the first build", |h| {
        h.query_by_label_contains("Compiled in").is_some()
    });
    // The library thumbnail is written after the first build.
    wait_for(&mut h, "the thumbnail", |h| {
        h.state()
            .backend
            .shell
            .load_thumbnail(project.to_string_lossy().into())
            .is_ok()
    });
    let main = project.join("main.tex");
    let text = std::fs::read_to_string(&main).unwrap();
    std::fs::write(
        &main,
        text.replace("\\maketitle", "\\maketitle\n\\notacommand"),
    )
    .unwrap();
    wait_for(&mut h, "the outside change", |h| {
        h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
            .doc
            .text()
            .contains("notacommand")
    });
    // The outside change is built on its own, a moment later; then Recompile builds again.
    wait_for(&mut h, "the build of the outside change", |h| {
        let b = &h.state().project.as_ref().unwrap().build;
        !b.building && b.deadline.is_none() && b.errors() > 0
    });
    let before = h.state().project.as_ref().unwrap().build.seq;
    h.get_by_label("Recompile").click();
    wait_for(&mut h, "the failed build", |h| {
        let b = &h.state().project.as_ref().unwrap().build;
        b.seq > before && !b.building && b.errors() > 0
    });
    h.run_steps(2);
    {
        let ed = &h.state().project.as_ref().unwrap().tabs.editors["main.tex"];
        assert!(
            ed.problems.iter().any(|p| ed.doc.line_of(p.from) == 10),
            "the editor marks line 11"
        );
    }
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    // F8 steps from problem to problem (there is a warning on line 5 too).
    let location = |h: &Harness<App>| {
        let ws = h.state().project.as_ref().unwrap();
        let path = ws.tabs.active.clone().unwrap();
        let line = ws.tabs.editors[&path].cursor_line();
        (path, line)
    };
    let mut seen = Vec::new();
    for _ in 0..6 {
        h.key_press(egui::Key::F8);
        h.run_steps(3);
        seen.push(location(&h));
    }
    assert!(
        seen.contains(&("main.tex".into(), 11)),
        "F8 reaches the error on line 11: {seen:?}"
    );
    snap(&mut h, "editor-problem-light");
    h.get_by_label("Build issues").click();
    h.run_steps(3);
    assert!(
        h.query_by_label("main.tex:11").is_some(),
        "the card links to the line"
    );
    snap_themes(&mut h, "logs");
    h.get_by_label("main.tex:11").click();
    h.run_steps(2);
    assert_eq!(h.state().project.as_ref().unwrap().cursor.1, 11);
}

#[test]
fn f8_navigates_build_problems_across_files() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    std::fs::create_dir_all(project.join("chapters")).unwrap();
    std::fs::write(project.join("chapters/method.tex"), "one\ntwo\nthree\n").unwrap();
    let diagnostic = |file: &str, line: u32, message: &str| lemmata_log::Diagnostic {
        severity: lemmata_log::Severity::Error,
        kind: lemmata_log::Kind::Other,
        file: Some(file.into()),
        line: Some(line),
        message: message.into(),
        hint: None,
        fix: None,
        secondary: false,
    };
    let ws = h.state_mut().project.as_mut().unwrap();
    ws.build.diagnostics = vec![
        diagnostic("main.tex", 8, "later in main"),
        diagnostic("chapters/method.tex", 2, "in the closed file"),
        diagnostic("main.tex", 3, "first in main"),
        diagnostic("main.tex", 3, "first in main"),
    ];
    ws.build.diag_gen += 1;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .tabs
        .editors
        .get_mut("main.tex")
        .unwrap()
        .goto_line(1);
    h.run_steps(1);
    let location = |h: &Harness<App>| {
        let ws = h.state().project.as_ref().unwrap();
        let path = ws.tabs.active.clone().unwrap();
        Some((path.clone(), ws.tabs.editors.get(&path)?.cursor_line()))
    };
    for (file, line, status) in [
        ("main.tex", 3, "2 of 3 places with problems"),
        ("main.tex", 8, "3 of 3 places with problems"),
        ("chapters/method.tex", 2, "1 of 3 places with problems"),
        ("main.tex", 3, "2 of 3 places with problems"),
    ] {
        h.key_press(egui::Key::F8);
        wait_for(
            &mut h,
            &format!("the destination and status {status}"),
            |h| {
                location(h) == Some((file.into(), line))
                    && h.query_all_by_value(&format!("{file} line {line} · {status}"))
                        .next()
                        .is_some()
            },
        );
        assert!(
            h.get_by_label(&format!("Text of {}", file.rsplit('/').next().unwrap()))
                .is_focused()
        );
    }
    for (file, line) in [("chapters/method.tex", 2), ("main.tex", 8), ("main.tex", 3)] {
        h.input_mut().events.push(egui::Event::Key {
            key: egui::Key::F8,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::SHIFT,
        });
        wait_for(&mut h, "the previous problem", |h| {
            location(h) == Some((file.into(), line))
        });
    }
    let before = location(&h);
    {
        // As a build does: new diagnostics come with a new generation.
        let build = &mut h.state_mut().project.as_mut().unwrap().build;
        build.diagnostics.clear();
        build.diag_gen += 1;
    }
    h.key_press(egui::Key::F8);
    h.run_steps(3);
    assert_eq!(location(&h), before);
}

#[test]
fn an_svg_figure_opens_in_the_viewer_tab() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    std::fs::write(
            project.join("figure.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><path fill="red" d="M0 0h20v10H0z"/></svg>"#,
        )
        .unwrap();
    let app = h.state_mut();
    let backend = &app.backend;
    app.project
        .as_mut()
        .unwrap()
        .open_file(backend, "figure.svg");
    wait_for(&mut h, "the decoded SVG viewer", |h| {
        matches!(
            h.state().project.as_ref().unwrap().tabs.viewers.get("figure.svg"),
            Some(crate::workspace::viewer::Viewer::Image { size, .. }) if *size == [20, 10]
        )
    });
}

#[test]
fn images_and_pdfs_of_the_project_open_in_a_viewer_tab() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    // A 40×30 PNG, half transparent.
    let img = image::RgbaImage::from_fn(40, 30, |x, _| {
        image::Rgba([200, 60, 60, if x < 20 { 255 } else { 0 }])
    });
    img.save(project.join("plot.png")).unwrap();
    {
        let app = h.state_mut();
        app.project
            .as_mut()
            .unwrap()
            .open_file(&app.backend, "plot.png");
    }
    wait_for(&mut h, "the image", |h| {
        matches!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .tabs
                .viewers
                .get("plot.png"),
            Some(super::workspace::viewer::Viewer::Image { .. })
        )
    });
    h.run_steps(2);
    snap(&mut h, "viewer-image-light");
    // The build's own PDF, opened as a file of the project.
    wait_for(&mut h, "the build", |h| {
        h.query_by_label_contains("Compiled in").is_some()
    });
    let pdf = h.state().backend.shell.read_pdf().unwrap();
    std::fs::write(project.join("copy.pdf"), pdf).unwrap();
    {
        let app = h.state_mut();
        app.project
            .as_mut()
            .unwrap()
            .open_file(&app.backend, "copy.pdf");
    }
    wait_for(
        &mut h,
        "the PDF viewer",
        |h| matches!(h.state().project.as_ref().unwrap().tabs.viewers.get("copy.pdf"), Some(super::workspace::viewer::Viewer::Pdf { view: v, .. }) if v.page_count() == 1),
    );
}

#[test]
fn dark_pages_in_a_narrow_pane_move_the_buttons_into_more() {
    let tmp = crate::testing::tempdir().unwrap();
    let settings = Settings {
        theme: "dark".into(),
        pdf_dark: true,
        pdf_width: 500.0,
        ..Settings::default()
    };
    let Some((mut h, _)) = in_article_with(tmp.path(), settings) else {
        return;
    };
    wait_for(&mut h, "the PDF", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|w| w.pane.view.rendered())
    });
    assert!(h.query_by_label("Zoom in").is_none() && h.query_by_label("More").is_some());
    h.get_by_label("More").click();
    h.run_steps(3);
    assert!(h.query_by_label("Page thumbnails").is_some());
    h.get_by_label("Page thumbnails").click();
    h.run_steps(3);
    wait_for(&mut h, "the thumbnail", |h| {
        h.state().project.as_ref().unwrap().pane.view.page_count() == 1
    });
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        h.step();
    }
    snap(&mut h, "pdf-narrow-dark");
}

#[test]
fn the_edit_bar_stays_out_of_a_wide_pdf_pane() {
    let tmp = crate::testing::tempdir().unwrap();
    let settings = Settings {
        pdf_width: 1400.0,
        ..Settings::default()
    };
    let Some((mut h, _)) = in_article_with(tmp.path(), settings) else {
        return;
    };
    let pdf_left = h.get_by_label("Resize the PDF panel").rect().center().x;
    let right = |h: &Harness<App>, label: &str| h.get_by_label(label).rect().right();
    assert!(right(&h, "Bold") <= pdf_left);
    snap(&mut h, "edit-bar-narrow-light");
    // The buttons past the edge scroll in sideways.
    h.event(egui::Event::PointerMoved(
        h.get_by_label("Bold").rect().center(),
    ));
    for _ in 0..10 {
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(-100.0, 0.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(2);
    }
    h.run_steps(10);
    assert!(right(&h, "Go to PDF") <= pdf_left);
}

#[test]
fn panel_buttons_collapse_before_they_overlap_the_layout_switch() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    for width in [1280.0, 1400.0] {
        h.set_size(egui::vec2(width, 900.0));
        h.run_steps(3);
        let split_left = h.get_by_label("Split").rect().left();
        for label in ["Comments", "History", "Git"] {
            let r = h.get_by_label(label).rect();
            assert!(
                r.width() < 52.0 && r.right() <= 52.0 && r.right() < split_left,
                "{label} escaped the left icon rail or overlapped Split at {width} px: {r:?}"
            );
        }
    }
}

#[test]
fn the_symbol_palette_inserts_what_is_clicked() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Symbols").click();
    h.run_steps(4);
    snap(&mut h, "symbols-light");
    h.get_by_label("\\alpha").click();
    h.run_steps(3);
    assert!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .overlays
            .symbols
            .is_none(),
        "a click closes it"
    );
    let text = h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
        .doc
        .text();
    assert!(text.contains("\\alpha"), "{text}");
}

#[test]
fn a_click_on_a_suggestion_accepts_it() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let end = ed.doc.line_end(9);
        ed.doc.selection = crate::editor::buffer::Selection::cursor(end);
    }
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("\\beg");
    h.run_steps(3);
    // Press and release in separate frames, as a real mouse does.
    let at = h.get_by_label("\\begin").rect().center();
    h.hover_at(at);
    h.run_steps(1);
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        });
        h.run_steps(1);
    }
    h.run_steps(2);
    let ed = &h.state().project.as_ref().unwrap().tabs.editors["main.tex"];
    assert!(
        ed.doc.line(10).starts_with("\\begin{"),
        "{}",
        ed.doc.line(10)
    );
}

#[test]
fn texlab_adds_commands_and_goes_to_definitions() {
    if lemmata_shell::lsp::find_texlab(std::path::Path::new("/nonexistent")).is_none() {
        return; // no texlab on this machine, and tests don't download it
    }
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "texlab", |h| {
        h.state().project.as_ref().unwrap().lsp.state == crate::lsp::State::Ready
    });
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    // A command only texlab knows.
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let end = ed.doc.line_end(9);
        ed.doc.selection = crate::editor::buffer::Selection::cursor(end);
    }
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("\\sectionma");
    wait_for(&mut h, "texlab's completions", |h| {
        h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
            .completion
            .as_ref()
            .is_some_and(|c| {
                c.items
                    .iter()
                    .any(|i| i.0.display.as_deref() == Some("\\sectionmark"))
            })
    });
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    // F12 on \input{chapters/method} opens that file.
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let n = (0..ed.doc.line_count())
            .find(|&n| ed.doc.line(n).contains("\\input"))
            .unwrap();
        let at = ed.doc.line_start(n) + 10;
        ed.doc.selection = crate::editor::buffer::Selection::cursor(at);
    }
    h.run_steps(2);
    h.key_press(egui::Key::F12);
    wait_for(&mut h, "the definition", |h| {
        h.state().project.as_ref().unwrap().tabs.active.as_deref() == Some("chapters/method.tex")
    });
}

#[test]
fn misspelled_words_are_marked_and_can_be_added_to_the_dictionary() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the dictionary", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .spelling
            .checks
            .spell
            .lang
            .is_some()
    });
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let at = ed.doc.line_end(9);
        ed.doc.selection = crate::editor::buffer::Selection::cursor(at);
    }
    h.key_press(egui::Key::Enter);
    h.get_by_label("Text of main.tex")
        .type_text("Teh quick brwon fox.");
    h.run_steps(3);
    assert!(
        h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .spelling
            .checks
            .spell
            .bad("brwon")
    );
    assert!(
        !h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .spelling
            .checks
            .spell
            .bad("quick")
    );
    snap(&mut h, "spell-light");
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .spelling
        .checks
        .spell
        .add("brwon");
    assert!(
        !h.state_mut()
            .project
            .as_mut()
            .unwrap()
            .spelling
            .checks
            .spell
            .bad("brwon")
    );
    // Adding through the workspace keeps the word in lemmata.toml.
    {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.update_config(&app.backend, |c| c.words.push("brwon".into()));
    }
    wait_for(&mut h, "lemmata.toml", |_| {
        std::fs::read_to_string(project.join("lemmata.toml")).is_ok_and(|t| t.contains("brwon"))
    });
}

#[test]
fn the_review_todo_git_and_history_panels_work() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    // A comment on the selected title.
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let n = (0..ed.doc.line_count())
            .find(|&n| ed.doc.line(n).starts_with("\\title"))
            .unwrap();
        let a = ed.doc.line_start(n) + 7;
        ed.doc.selection =
            crate::editor::buffer::Selection::single(crate::editor::buffer::Range::new(a, a + 7));
    }
    h.run_steps(1);
    h.get_by_label("Comment").click();
    h.run_steps(3);
    h.get_by_label("Write a comment")
        .type_text("Is this the final title?");
    h.run_steps(2);
    // The left sidebar panel's button comes before the editor toolbar's.
    h.query_all_by_label("Comment").next().unwrap().click();
    wait_for(&mut h, "comment thread file", |_| {
        std::fs::read_dir(project.join(".lemmata/comments")).is_ok_and(|rd| {
            rd.flatten().any(|e| {
                let p = e.path();
                p.extension().and_then(|x| x.to_str()) == Some("json")
                    && std::fs::read_to_string(p).is_ok_and(|t| t.contains("final title"))
            })
        })
    });
    h.run_steps(3);
    assert!(
        !h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
            .comments
            .is_empty(),
        "the text is marked"
    );
    snap(&mut h, "comments-light");

    // TODOs.
    std::fs::write(
        project.join("notes.tex"),
        "% TODO check the proof\n\\todo{cite more}\n",
    )
    .unwrap();
    h.get_by_label("Comments").click();
    h.run_steps(2);
    {
        let app = h.state_mut();
        app.project.as_mut().unwrap().open_side(
            crate::workspace::panels::SidePanel::Todos,
            &app.backend,
            &mut app.settings,
        );
    }
    wait_for(&mut h, "the TODOs", |h| {
        h.query_by_label("check the proof").is_some()
    });
    snap(&mut h, "todos-light");

    // Git: not a repository yet, then one.
    h.get_by_label("To-dos").click();
    h.run_steps(2);
    h.get_by_label("Git").click();
    wait_for(&mut h, "the git overview", |h| {
        h.query_by_label("Turn this project into a git repository")
            .is_some()
    });
    h.get_by_label("Turn this project into a git repository")
        .click();
    wait_for(&mut h, "the repository", |h| {
        h.query_by_label("No changes. Everything is committed.")
            .is_some()
    });
    snap_themes(&mut h, "git");

    // History: the session's first save took a snapshot.
    h.get_by_label("Git").click();
    h.run_steps(2);
    h.get_by_label("History").click();
    wait_for(&mut h, "a snapshot", |h| {
        !h.state()
            .project
            .as_ref()
            .unwrap()
            .panels
            .history
            .snapshots
            .is_empty()
    });
    // A named snapshot, an edit after it, and a review of what changed since.
    {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.take_snapshot(&app.backend, "Sent to supervisor".into());
    }
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    wait_for(&mut h, "the named snapshot", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .panels
            .history
            .snapshots
            .iter()
            .any(|s| s.label == "Sent to supervisor")
    });
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let n = (0..ed.doc.line_count())
            .find(|&n| ed.doc.line(n).starts_with("\\maketitle"))
            .unwrap();
        ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_end(n));
    }
    h.get_by_label("Text of main.tex")
        .type_text(" Thanks to my supervisor for the notes.");
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    wait_for(&mut h, "the save", |_| {
        std::fs::read_to_string(project.join("main.tex"))
            .is_ok_and(|t| t.contains("supervisor for the notes"))
    });
    {
        let app = h.state_mut();
        let history = &mut app.project.as_mut().unwrap().panels.history;
        history.since = history
            .snapshots
            .iter()
            .find(|s| s.label == "Sent to supervisor")
            .unwrap()
            .id
            .clone();
    }
    h.run_steps(2);
    snap_themes(&mut h, "history");
    h.get_by_label("Review changes").click();
    wait_for(&mut h, "the review", |h| {
        h.query_all_by_label("Accept all").next().is_some()
    });
    snap(&mut h, "history-review-light");
}

#[test]
fn a_manual_entry_is_the_first_citation_and_sets_up_the_bibliography() {
    let tmp = crate::testing::tempdir().unwrap();
    // The article without its bibliography: no biblatex, no refs.bib.
    let Some((mut h, project)) = in_article_edited(tmp.path(), Settings::default(), |p| {
        let main = std::fs::read_to_string(p.join("main.tex")).unwrap();
        let main: String = main
            .lines()
            .filter(|l| {
                !l.contains("biblatex")
                    && !l.contains("bibresource")
                    && !l.contains("printbibliography")
            })
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(p.join("main.tex"), main).unwrap();
        std::fs::remove_file(p.join("refs.bib")).unwrap();
    }) else {
        return;
    };
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    {
        let ed = h
            .state_mut()
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let n = (0..ed.doc.line_count())
            .find(|&n| ed.doc.line(n).starts_with("\\maketitle"))
            .unwrap();
        ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_end(n));
    }
    h.get_by_label("Cite").click();
    let banner =
        "This project has no bibliography yet. Adding a reference also sets it up in main.tex:";
    wait_for(&mut h, "the setup banner", |h| {
        h.query_by_label(banner).is_some()
    });
    h.get_by_label("Manual entry…").click();
    // A new dialog measures itself on its first frame, unseen.
    h.run_steps(4);
    h.get_by_label("Link to the source").click();
    h.get_by_label("Link to the source")
        .type_text("https://github.com/anthropics/formal-math/tree/main/lattices");
    h.run_steps(3);
    let key = {
        let f = h
            .state()
            .project
            .as_ref()
            .unwrap()
            .overlays
            .cite
            .as_ref()
            .unwrap()
            .manual
            .as_ref()
            .unwrap();
        assert_eq!(f.m.authors, "anthropics", "the owner, from the link");
        assert_eq!(f.m.title, "formal-math: lattices");
        assert_eq!(f.m.note, "Branch main");
        assert!(
            f.key.starts_with("anthropics") && f.key.ends_with("formal"),
            "{}",
            f.key
        );
        f.key.clone()
    };
    // The dialog grows to the taller form over a few frames: click once it stands still.
    h.run_steps(3);
    snap(&mut h, "cite-manual-light");
    h.get_by_label("Add and cite").scroll_to_me();
    h.run_steps(3);
    h.get_by_label("Add and cite").click();
    wait_for(&mut h, "the reference to go in", |h| {
        h.state().project.as_ref().unwrap().overlays.cite.is_none()
    });
    let bib = std::fs::read_to_string(project.join("refs.bib")).unwrap();
    assert!(bib.starts_with(&format!("@software{{{key},")), "{bib}");
    let text = h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
        .doc
        .text();
    assert!(
        text.contains(&format!("\\maketitle\\cite{{{key}}}")),
        "{text}"
    );
    assert!(
        text.contains("\\usepackage[backend=biber]{biblatex}\n\\addbibresource{refs.bib}"),
        "{text}"
    );
    assert!(
        text.contains("\\printbibliography\n\\end{document}"),
        "{text}"
    );
}

#[test]
fn citations_the_bibliography_and_project_search_work() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let n = (0..ed.doc.line_count())
            .find(|&n| ed.doc.line(n).starts_with("\\maketitle"))
            .unwrap();
        ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_end(n));
    }
    // The edit bar's Cite opens the picker; Enter inserts the one match.
    h.get_by_label("Cite").click();
    wait_for(&mut h, "the entries", |h| {
        h.query_by_label("schulman2017ppo").is_some()
    });
    h.get_by_label("Search the bibliography").type_text("ppo");
    h.run_steps(2);
    snap(&mut h, "cite-light");
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    assert!(
        h.state().project.as_ref().unwrap().overlays.cite.is_none(),
        "the picker closed"
    );
    let text = h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
        .doc
        .text();
    assert!(
        text.contains("\\maketitle\\cite{schulman2017ppo}"),
        "{text}"
    );

    // Two entries share a key: the manager renames the second.
    let bib = project.join("refs.bib");
    let mut b = std::fs::read_to_string(&bib).unwrap();
    b.push_str("\n@misc{schulman2017ppo,\n  title = {A copy},\n}\n");
    std::fs::write(&bib, &b).unwrap();
    {
        let app = h.state_mut();
        let s = app.settings.clone();
        app.project
            .as_mut()
            .unwrap()
            .open_bib_manager(&app.backend, &s);
    }
    wait_for(&mut h, "the duplicate", |h| {
        h.query_all_by_label("Rename key…").count() == 2
    });
    // The dialog grew: let it settle in the middle.
    h.run_steps(3);
    snap_themes(&mut h, "bib-manager");
    h.query_all_by_label("Rename key…").last().unwrap().click();
    h.run_steps(4);
    h.get_by_label("Rename").click();
    wait_for(&mut h, "the new key", |_| {
        std::fs::read_to_string(&bib)
            .unwrap()
            .contains("schulman2017ppoa")
    });
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    // Search the project, then replace on the checked lines.
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .open_search(Some("Equation~".into()));
    wait_for(&mut h, "a hit", |h| {
        h.query_by_label_contains("chapters/method.tex:6").is_some()
    });
    h.get_by_label("Show replace").click();
    h.run_steps(2);
    h.get_by_label("Replace with").click();
    h.run_steps(1);
    h.get_by_label("Replace with").type_text("Eq.~");
    wait_for(&mut h, "the preview", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .panels
            .search
            .as_ref()
            .is_some_and(|s| s.previewed("as in Eq.~"))
    });
    snap(&mut h, "search-light");
    h.get_by_label("Replace all").click();
    h.run_steps(2);
    // Project-wide replace asks for confirmation before touching disk.
    assert!(
        std::fs::read_to_string(project.join("chapters/method.tex"))
            .unwrap()
            .contains("as in Equation~\\ref{eq:objective}"),
        "files must not change before confirmation"
    );
    h.get_by_label("Replace").click();
    wait_for(&mut h, "the replacement", |_| {
        std::fs::read_to_string(project.join("chapters/method.tex"))
            .unwrap()
            .contains("as in Eq.~\\ref{eq:objective}")
    });
}

#[test]
fn figures_tables_and_pasted_cells_become_blocks() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    std::fs::create_dir_all(project.join("figures")).unwrap();
    image::RgbaImage::new(4, 4)
        .save(project.join("figures/plot.png"))
        .unwrap();
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    let to_line = |h: &mut Harness<App>, start: &str| {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("main.tex")
            .unwrap();
        let n = (0..ed.doc.line_count())
            .find(|&n| ed.doc.line(n).starts_with(start))
            .unwrap();
        ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_end(n));
    };
    let text = |h: &Harness<App>| {
        h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
            .doc
            .text()
            .replace("\r\n", "\n")
    };

    // A table of 2 columns by 2 rows; its cells are tab stops.
    to_line(&mut h, "\\maketitle");
    h.get_by_label("Table").click();
    h.run_steps(3);
    h.get_by_label("2 columns by 2 rows").click();
    h.run_steps(2);
    snap(&mut h, "table-light");
    h.get_by_label("Insert").click();
    h.run_steps(2);
    let t = text(&h);
    assert!(
        t.contains("\\maketitle\n\\begin{table}[htbp]\n    \\centering\n    \\begin{tabular}{ll}"),
        "{t}"
    );
    assert!(
        t.contains(
            "        Header 1 & Header 2 \\\\\n        \\midrule\n        Cell 1.1 & Cell 1.2 \\\\"
        ),
        "{t}"
    );
    assert_eq!(
        h.state().project.as_ref().unwrap().tabs.editors["main.tex"].selected_text(),
        "Header 1"
    );

    // A figure from the project's images, with a caption.
    to_line(&mut h, "\\input");
    wait_for(&mut h, "the image in the tree", |h| {
        h.query_by_label("plot.png").is_some()
    });
    h.get_by_label("Figure").click();
    h.run_steps(3);
    h.get_by_label("Caption").click();
    h.run_steps(1);
    h.get_by_label("Caption").type_text("A plot");
    h.run_steps(2);
    snap(&mut h, "figure-light");
    h.get_by_label("Insert").click();
    h.run_steps(2);
    let t = text(&h);
    assert!(t.contains("\\includegraphics[width=0.8\\linewidth]{figures/plot.png}\n    \\caption{A plot}\n    \\label{fig:a-plot}\n\\end{figure}"), "{t}");

    // Cells from a spreadsheet: a table, and the toast turns it back into the text.
    to_line(&mut h, "\\printbibliography");
    h.event(egui::Event::Paste("a\tb\n1\t2".into()));
    h.run_steps(2);
    assert!(text(&h).contains("\\begin{tabular}{rr}"));
    h.get_by_label("Paste as text instead").click();
    h.run_steps(2);
    let t = text(&h);
    assert!(
        t.contains("\\printbibliographya\tb\n1\t2") && !t.contains("{rr}"),
        "{t}"
    );

    // A pasted screenshot is saved in the project and becomes a figure.
    h.event(egui::Event::PasteImage(std::sync::Arc::new(
        egui::ColorImage::filled([3, 3], egui::Color32::RED),
    )));
    wait_for(&mut h, "the pasted figure", |h| {
        text(h).contains("\\caption{}\n")
    });
}

#[test]
fn f2_renames_a_label_everywhere() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.get_by_label("method.tex").click();
    wait_for(&mut h, "method.tex", |h| {
        h.query_by_label("Text of method.tex").is_some()
    });
    h.get_by_label("Text of method.tex").click();
    h.run_steps(2);
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("chapters/method.tex")
            .unwrap();
        let at = ed.doc.text().find("ref{eq:objective}").unwrap() + 6;
        ed.doc.selection = crate::editor::buffer::Selection::cursor(at);
    }
    h.run_steps(1);
    h.key_press(egui::Key::F2);
    wait_for(&mut h, "the uses", |h| {
        h.query_by_label("2 places in 1 file:").is_some()
    });
    snap(&mut h, "rename-light");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.get_by_label("New name").type_text("eq:loss");
    h.run_steps(2);
    h.get_by_label("Rename").click();
    wait_for(&mut h, "the rename", |_| {
        let t = std::fs::read_to_string(project.join("chapters/method.tex")).unwrap();
        t.contains("\\label{eq:loss}") && t.contains("\\ref{eq:loss}")
    });
}

#[test]
fn the_tree_creates_renames_deletes_and_undoes() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    let menu_on = |h: &mut Harness<App>, row: Option<&str>| {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.menu = Some(crate::workspace::Menu::Tree(
            row.map(FileKey::from),
            egui::Rect::from_min_size(egui::pos2(120.0, 300.0), egui::Vec2::ZERO),
        ));
    };
    // New file, in the project folder; .tex is added.
    menu_on(&mut h, None);
    h.run_steps(2);
    // The menu's item, not the header's button.
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "New file")
        .click();
    wait_for(&mut h, "the dialog", |h| h.query_by_label("Name").is_some());
    h.get_by_label("Name").type_text("intro");
    h.run_steps(1);
    h.get_by_label("Create").click();
    wait_for(&mut h, "the new file", |h| {
        h.query_by_label("Text of intro.tex").is_some()
    });
    assert!(project.join("intro.tex").exists());

    // Rename: the name without its extension is selected, so typing replaces it.
    menu_on(&mut h, Some("intro.tex"));
    h.run_steps(2);
    h.get_by_label("Rename…").click();
    wait_for(&mut h, "the rename dialog", |h| {
        h.query_by_label("New name").is_some()
    });
    h.run_steps(1);
    h.get_by_label("New name").type_text("introduction");
    h.run_steps(1);
    snap(&mut h, "file-rename-light");
    h.get_by_label("Rename").click();
    wait_for(&mut h, "the renamed file", |_| {
        project.join("introduction.tex").exists()
    });
    wait_for(&mut h, "the tab", |h| {
        h.query_by_label("Text of introduction.tex").is_some()
            && h.state().project.as_ref().is_some_and(|ws| {
                crate::workspace::tree::find(&ws.info.tree, "introduction.tex").is_some()
            })
    });

    // Duplicate, then delete the copy and undo that.
    menu_on(&mut h, Some("introduction.tex"));
    h.run_steps(2);
    h.get_by_label("Duplicate").click();
    // In the tree, not only on disk: the menu acts on the tree's row.
    wait_for(&mut h, "the copy", |h| {
        project.join("introduction copy.tex").exists()
            && h.query_by_label("introduction copy.tex").is_some()
    });
    menu_on(&mut h, Some("introduction copy.tex"));
    h.run_steps(2);
    h.get_by_label("Delete").click();
    wait_for(&mut h, "the deletion", |_| {
        !project.join("introduction copy.tex").exists()
    });
    wait_for(&mut h, "the undo button", |h| {
        h.query_by_label("Undo").is_some()
    });
    h.run_steps(2);
    h.get_by_label("Undo").click();
    wait_for(&mut h, "the restored file", |_| {
        project.join("introduction copy.tex").exists()
    });

    // The keyboard: select a row, F2 opens Rename.
    wait_for(&mut h, "the restored row", |h| {
        h.query_by_label("introduction copy.tex").is_some()
    });
    h.run_steps(2);
    h.get_by_label("refs.bib").click();
    h.run_steps(2);
    h.key_press(egui::Key::F2);
    wait_for(&mut h, "F2's rename dialog", |h| {
        h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Rename refs.bib")
            .is_some()
    });
}

// APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
#[cfg(target_os = "linux")]
#[test]
fn a_non_utf8_tree_row_opens_renames_and_deletes_by_exact_key() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = crate::testing::tempdir().unwrap();
    let bad = std::ffi::OsStr::from_bytes(b"bad\xff.tex");
    let Some((mut h, project)) = in_article_edited(tmp.path(), Settings::default(), |p| {
        std::fs::write(p.join(bad), "% a file whose name isn't UTF-8\n").unwrap();
    }) else {
        return;
    };
    // Its row is labelled with the escaped exact name, not the U+FFFD look-alike.
    let shown = "bad\\xff.tex";
    wait_for(&mut h, "the non-UTF-8 row", |h| {
        h.query_by_label(shown).is_some()
    });
    // Opening from the row (click selects it, Enter opens) reads the exact file into a tab
    // keyed by the exact key.
    h.get_by_label(shown).click();
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    wait_for(&mut h, "the editor", |h| {
        h.query_by_label(&format!("Text of {shown}")).is_some()
    });
    let key = FileKey::from_rel(lemmata_project::RelPath::parse(bad).unwrap());
    assert!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .tabs
            .editors
            .contains_key(&key)
    );
    // It can be SAVED too: the text key round-trips through the NUL sentinel back to the exact
    // path (a key rebuilt from the raw text would name a file with a NUL and always fail).
    h.get_by_label(&format!("Text of {shown}")).click();
    h.run_steps(2);
    h.get_by_label(&format!("Text of {shown}"))
        .type_text(" edited");
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    wait_for(&mut h, "the save", |_| {
        std::fs::read_to_string(project.join(bad)).is_ok_and(|t| t.contains("edited"))
    });
    let menu_on = |h: &mut Harness<App>, row: FileKey| {
        let ws = h.state_mut().project.as_mut().unwrap();
        ws.menu = Some(crate::workspace::Menu::Tree(
            Some(row),
            egui::Rect::from_min_size(egui::pos2(120.0, 300.0), egui::Vec2::ZERO),
        ));
    };
    // Rename it through the tree menu: the dialog acts on the exact key.
    menu_on(&mut h, key.clone());
    h.run_steps(2);
    h.get_by_label("Rename…").click();
    wait_for(&mut h, "the rename dialog", |h| {
        h.query_by_label("New name").is_some()
    });
    h.run_steps(1);
    h.get_by_label("New name").type_text("renamed");
    h.run_steps(1);
    h.get_by_label("Rename").click();
    wait_for(&mut h, "the renamed file", |_| {
        project.join("renamed.tex").exists()
    });
    assert!(!project.join(bad).exists());
    // And delete it: the trash path also gets the exact key.
    menu_on(&mut h, FileKey::from("renamed.tex"));
    h.run_steps(2);
    h.get_by_label("Delete").click();
    wait_for(&mut h, "the deletion", |_| {
        !project.join("renamed.tex").exists()
    });
}

#[test]
fn project_settings_toolbar_opens_at_wide_and_narrow_widths() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    for width in [1600.0, 1200.0] {
        h.set_size(egui::vec2(width, 900.0));
        h.run_steps(2);
        h.get_by_label("Project menu").click();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Project settings")
            .click();
        h.run_steps(2);
        assert!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .overlays
                .project_settings
                .is_some()
        );
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        assert!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .overlays
                .project_settings
                .is_none()
        );
    }
}

#[test]
fn status_bar_accessibility_activates_compiler_with_keyboard() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    for key in [egui::Key::Enter, egui::Key::Space] {
        h.get_by_role_and_label(
            egui::accesskit::Role::Button,
            "Compiler: change it in Project settings",
        )
        .focus();
        h.run_steps(1);
        h.key_press(key);
        h.run_steps(2);
        assert!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .overlays
                .project_settings
                .is_some(),
            "activation with {key:?}"
        );
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        assert!(
            h.state()
                .project
                .as_ref()
                .unwrap()
                .overlays
                .project_settings
                .is_none()
        );
        assert!(
            h.get_by_role_and_label(
                egui::accesskit::Role::Button,
                "Compiler: change it in Project settings",
            )
            .is_focused()
        );
    }
}

#[test]
fn status_bar_accessibility_activates_remaining_actions() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the initial build", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
    });
    let app = h.state_mut();
    app.settings.sidebar_open = false;
    let ws = app.project.as_mut().unwrap();
    ws.build.building = false;
    ws.panels.side_panel = crate::workspace::panels::SidePanel::Files;
    ws.build.outcome = Some(lemmata_tex::Outcome {
        status: lemmata_tex::Status::Failed,
        duration_ms: 0,
        pdf: None,
        pdf_freshness: lemmata_tex::PdfFreshness::None,
        last_good_pdf: None,
        last_good_synctex: None,
        diagnostics: vec![],
        latexmk_failed: false,
        profile: Default::default(),
    });
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Show problems")
        .focus();
    h.run_steps(1);
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    assert!(
        h.state().settings.sidebar_open
            && h.state().project.as_ref().unwrap().panels.side_panel
                == crate::workspace::panels::SidePanel::Problems
    );

    h.get_by_role_and_label(
            egui::accesskit::Role::Button,
            "Words in the document body, without commands, maths or comments. Click for the count per file.",
        )
        .focus();
    h.run_steps(1);
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    assert!(h.state().project.as_ref().unwrap().overlays.words.is_some());
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    h.get_by_role_and_label(
        egui::accesskit::Role::Button,
        "Spell-check language: change it in Project settings",
    )
    .focus();
    h.run_steps(1);
    h.key_press(egui::Key::Space);
    h.run_steps(2);
    assert!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .overlays
            .project_settings
            .is_some()
    );
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    h.state_mut().project.as_mut().unwrap().info.config.draft = true;
    h.run_steps(2);
    h.get_by_role_and_label(
        egui::accesskit::Role::Button,
        "Figures are drawn as boxes. Click to build normally again.",
    )
    .focus();
    h.run_steps(1);
    h.key_press(egui::Key::Space);
    wait_for(&mut h, "draft mode off", |h| {
        !h.state().project.as_ref().unwrap().info.config.draft
    });
}

#[test]
fn preferences_snippets_and_project_settings_save() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the initial build", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
    });
    // Preferences from the menu: switches save at once.
    h.get_by_label("Project menu").click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Preferences")
        .click();
    wait_for(&mut h, "the preferences", |h| {
        h.query_by_label("Editing").is_some()
    });
    h.get_by_label("Editing").click();
    wait_for(&mut h, "editing settings", |h| {
        h.query_by_role_and_label(egui::accesskit::Role::CheckBox, "Wrap long lines")
            .is_some()
    });
    h.run_steps(3);
    let folding = h.state().settings.folding;
    // Further down the page than the window shows, under the footer's edge.
    h.get_by_label("Code folding for sections and environments")
        .click_accesskit();
    h.run_steps(2);
    assert_eq!(h.state().settings.folding, !folding);
    assert_eq!(
        h.get_all_by_label("With Ctrl+S").count(),
        1,
        "Save has its own control"
    );
    h.get_by_label("Only on Ctrl+S").click();
    h.run_steps(2);
    assert!(!h.state().settings.auto_compile);
    snap_themes(&mut h, "preferences");

    // A snippet: incomplete ones are left out on Save.
    h.get_by_label("Add…").click();
    wait_for(&mut h, "the snippets", |h| {
        h.query_by_label("New snippet").is_some()
    });
    h.run_steps(3);
    h.get_by_label("New snippet").click();
    h.run_steps(3);
    h.get_by_label("Trigger").click();
    h.get_by_label("Trigger").type_text("thm");
    h.get_by_label("Text to insert").click();
    h.get_by_label("Text to insert")
        .type_text("\\begin{theorem}${}\\end{theorem}");
    h.run_steps(2);
    h.get_by_label("New snippet").click();
    h.run_steps(3);
    snap(&mut h, "snippets-light");
    h.get_by_label("Save").click();
    wait_for(&mut h, "the preferences again", |h| {
        h.query_by_label("Edit 1…").is_some()
    });
    h.run_steps(3);
    assert_eq!(h.state().settings.snippets[0].trigger, "thm");
    h.get_by_label("Done").click();
    h.run_steps(2);
    assert!(h.state().prefs.is_none());

    // Project settings from the status bar: shell escape is allowed for this computer too.
    h.get_by_label("Compiler: change it in Project settings")
        .click();
    wait_for(&mut h, "the project settings", |h| {
        h.query_by_label("Trust & safety").is_some()
    });
    h.get_by_label("Trust & safety").click();
    wait_for(&mut h, "trust settings", |h| {
        h.query_by_label("Allow the document to run programs (shell escape)")
            .is_some()
    });
    h.run_steps(3);
    // Captured before switching it on: shell escape is off by default.
    snap(&mut h, "project-settings-light");
    h.get_by_label("Allow the document to run programs (shell escape)")
        .click();
    h.run_steps(3);
    h.get_by_label("Save").click();
    wait_for(&mut h, "lemmata.toml", |_| {
        std::fs::read_to_string(project.join("lemmata.toml"))
            .is_ok_and(|t| t.contains("shell_escape = true"))
    });
    let root = h.state().project.as_ref().unwrap().root.clone();
    assert_eq!(h.state().settings.trust_of(&root), Some(true));
}

#[test]
fn the_palette_quick_open_sheets_and_presenting() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _project)) = in_article(tmp.path()) else {
        return;
    };
    let palette_kind = |h: &Harness<App>| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .overlays
            .palette
            .as_ref()
            .map(|p| p.kind)
    };
    // Quick open: type, Enter opens the file.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::P);
    h.run_steps(3);
    assert_eq!(
        palette_kind(&h),
        Some(crate::workspace::palette::Kind::Files)
    );
    h.get_by_label("Open a file by name").type_text("meth");
    h.run_steps(2);
    snap(&mut h, "quick-open-light");
    h.key_press(egui::Key::Enter);
    wait_for(&mut h, "method.tex", |h| {
        h.query_by_label("Text of method.tex").is_some()
    });
    // The palette snapshot below shows the problem count, which settles (2 errors) once the live
    // check of the newly opened file has answered: wait for it so a slow machine is not caught half-way.
    wait_for(&mut h, "the live check of method.tex", |h| {
        h.state().project.as_ref().unwrap().build.errors() >= 2
    });

    // The command palette runs a command by name: the shortcuts sheet.
    h.key_press_modifiers(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::P,
    );
    h.run_steps(3);
    h.get_by_label("Type a command").type_text("keyboard");
    h.run_steps(2);
    snap_themes(&mut h, "palette");
    h.key_press(egui::Key::Enter);
    wait_for(&mut h, "the sheet", |h| {
        h.query_by_label("Search shortcuts").is_some()
    });
    h.run_steps(3);
    h.get_by_label("Search shortcuts").focus();
    h.get_by_label("Search shortcuts").type_text("presenter");
    h.run_steps(2);
    assert!(
        h.query_by_label("Go to a section").is_none(),
        "the search filters: {:?}",
        h.state().project.as_ref().unwrap().overlays.shortcut_sheet
    );
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    // Word count from the menu.
    h.get_by_label("Project menu").click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Word count")
        .click();
    wait_for(&mut h, "the counts", |h| {
        h.query_by_label("Display maths").is_some()
    });
    h.run_steps(3);
    snap(&mut h, "word-count-light");
    h.get_by_label("Done").click();
    h.run_steps(2);

    // Wrap the first line in an environment from the editor's key.
    h.get_by_label("Text of method.tex").click();
    h.run_steps(1);
    {
        let app = h.state_mut();
        let ed = app
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut("chapters/method.tex")
            .unwrap();
        ed.doc.selection = crate::editor::buffer::Selection::cursor(ed.doc.line_start(1));
    }
    h.key_press_modifiers(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::E,
    );
    h.run_steps(3);
    assert_eq!(
        palette_kind(&h),
        Some(crate::workspace::palette::Kind::Environments)
    );
    h.get_by_label("Wrap the selection in…").type_text("center");
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    let line = h.state().project.as_ref().unwrap().tabs.editors["chapters/method.tex"]
        .doc
        .line(1);
    assert_eq!(line, "\\begin{center}");

    // Present the built PDF; Esc ends it.
    wait_for(&mut h, "the PDF", |h| h.query_by_label("Page").is_some());
    let ctx = h.ctx.clone();
    h.state_mut().project.as_mut().unwrap().present(&ctx);
    wait_for(&mut h, "the slide", |h| {
        h.query_by_label("Slide 1 of 1").is_some()
    });
    wait_for(&mut h, "the slide's image", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .presenting
            .presentation
            .as_ref()
            .is_some_and(|p| p.rendered())
    });
    h.run_steps(2);
    snap(&mut h, "present-light");
    // P: the presenter view, with the timer and the notes hint.
    h.key_press(egui::Key::P);
    wait_for(&mut h, "the presenter view", |h| {
        h.query_by_label("End presentation").is_some()
    });
    h.run_steps(3);
    // The presenter view as its own window shows it.
    let bytes = h
        .state()
        .project
        .as_ref()
        .unwrap()
        .pane
        .view
        .shown_bytes()
        .unwrap();
    // A real talk when pdflatex can build one; the article's pages otherwise.
    let bytes = beamer_deck(tmp.path())
        .map(std::sync::Arc::new)
        .unwrap_or(bytes);
    let mut show: Option<crate::pdf::present::Presentation> = None;
    let mut ph = egui_kittest::Harness::builder()
        .with_size([1180.0, 740.0])
        .with_context_setup(|ctx| {
            ctx.add_font_provider(std::sync::Arc::new(
                egui_system_font_provider::SystemFontProvider::new(),
            ));
            crate::theme::install_fonts(ctx);
            crate::theme::apply(ctx, &crate::theme::LIGHT);
        })
        .wgpu()
        .build_ui(move |ui| {
            let s = show.get_or_insert_with(|| {
                crate::pdf::present::Presentation::new(ui.ctx(), bytes.clone(), 1)
            });
            s.receive(ui.ctx());
            s.presenter_ui(ui, &crate::theme::LIGHT);
        });
    for _ in 0..40 {
        ph.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    ph.try_snapshot_options("presenter-light", &loose())
        .unwrap();
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .presenting
            .presentation
            .is_none()
    );
}

/// A three-frame Beamer talk built with pdflatex, for the presenter view's picture.
fn beamer_deck(dir: &std::path::Path) -> Option<Vec<u8>> {
    let dir = dir.join("deck");
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::write(
            dir.join("deck.tex"),
            "\\documentclass[aspectratio=169]{beamer}\n\\setbeamertemplate{navigation symbols}{}\n\\title{Learning to Plan}\\author{Alex Doe}\\date{Thesis defence}\n\\begin{document}\n\\frame{\\titlepage}\n\\begin{frame}{Motivation}\n\\begin{itemize}\n\\item Long horizons make planning hard\n\\item Learned models drift over time\n\\item We combine both with a value prior\n\\end{itemize}\n\\end{frame}\n\\begin{frame}{Results}\nOur method solves 87\\% of tasks, up from 61\\%.\n\\end{frame}\n\\end{document}\n",
        )
        .ok()?;
    let ok = std::process::Command::new("pdflatex")
        .args(["-interaction=nonstopmode", "-halt-on-error", "deck.tex"])
        .current_dir(&dir)
        .output()
        .is_ok_and(|o| o.status.success());
    ok.then(|| std::fs::read(dir.join("deck.pdf")).ok())
        .flatten()
}

#[test]
fn whats_new_shows_once_after_an_update() {
    let tmp = crate::testing::tempdir().unwrap();
    let d = dirs(tmp.path());
    Settings {
        first_run_done: true,
        last_seen_version: "1.4.0".into(),
        ..Settings::default()
    }
    .save(&d)
    .unwrap();
    let mut h = app(tmp.path());
    wait_for(&mut h, "the news", |h| h.query_by_label("Got it").is_some());
    h.run_steps(3);
    assert!(
        h.query_by_label("LEMMATA 1.5").is_some(),
        "both releases, labelled"
    );
    // The window's picture is screens::whats_new's test: this list grows with the version.
    h.get_by_label("Got it").click();
    h.run_steps(2);
    assert!(h.query_by_label("Got it").is_none());
    assert_eq!(
        Settings::load(&d).last_seen_version,
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn the_logo_is_a_button_and_labels_are_not_text_fields() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    let cursor = |h: &mut Harness<App>, label: &str| {
        h.get_by_label(label).hover();
        h.run_steps(2);
        h.output().platform_output.cursor_icon
    };
    assert_eq!(
        cursor(&mut h, "Back to all projects"),
        egui::CursorIcon::PointingHand
    );
    // Plain labels of the interface: no I-beam.
    assert_eq!(cursor(&mut h, "FILES"), egui::CursorIcon::Default);
    assert_eq!(cursor(&mut h, "Saved"), egui::CursorIcon::Default);
}

#[test]
fn an_update_is_offered_and_a_failed_download_says_so() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some(mut h) = in_library(tmp.path()) else {
        return;
    };
    let toast = || update::Toast {
        update: lemmata_shell::update::Update {
            version: "4.6.0".into(),
            // Nothing listens there: the download fails at once.
            url: "http://127.0.0.1:9/Lemmata.AppImage".into(),
            signature: String::new(),
        },
        progress: None,
        error: None,
    };
    // A realistic path in the capture instead of the temp folder.
    h.state_mut().recents.0[0].path = "/home/you/Documents/papers/paper".into();
    h.state_mut().update = Some(toast());
    wait_for(&mut h, "the toast", |h| {
        h.query_by_label("Lemmata 4.6.0 is available.").is_some()
    });
    h.run_steps(2);
    snap(&mut h, "update-light");
    h.get_by_label("Later").click();
    h.run_steps(2);
    assert!(h.state().update.is_none());
    h.state_mut().update = Some(toast());
    h.run_steps(3);
    h.get_by_label("Install and restart").click();
    wait_for(&mut h, "the failure", |h| {
        h.query_by_label_contains("The update failed").is_some()
    });
    assert!(AFTER_EXIT.lock().unwrap().is_none(), "nothing to start");
}

/// Regression: "Install and restart" closes the window and `main` starts the new version. The
/// session marker must be gone by then, or the new start reports a crash that never happened.
#[test]
fn a_self_update_restart_ends_the_session_and_the_next_start_reports_no_crash() {
    let tmp = crate::testing::tempdir().unwrap();
    let d = returning_user(tmp.path(), |s| {
        s.relay_onboarding_seen = true;
        s.crash_reporting_enabled = true;
    });
    let logs = crate::crash::log_dir(&d.data);
    // The running session, as `crash::install` leaves it.
    crate::crash::start_session(&logs, env!("CARGO_PKG_VERSION"));
    assert!(logs.join("session.running").exists());
    let mut h = app(tmp.path());
    h.run_steps(5);
    // The window closing after the update was put in place.
    eframe::App::on_exit(h.state_mut());
    assert!(
        !logs.join("session.running").exists(),
        "the marker must be cleared before the process restarts"
    );
    drop(h);

    // The restarted Lemmata: no note about an unclean end, nothing offered to send.
    assert!(crate::crash::note_abnormal_end(&logs, env!("CARGO_PKG_VERSION")).is_none());
    assert!(crate::crash::newest_report(&logs).is_none());
    let mut h = app(tmp.path());
    h.run_steps(5);
    assert!(h.state().crash.is_none());
    assert!(h.query_by_label("Send crash report").is_none());
}

/// A file dropped from the computer, as egui-winit hands it over.
#[derive(Debug)]
struct Dropped(std::path::PathBuf);
impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

#[test]
fn files_drag_in_the_tree_and_drop_from_the_computer() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    let press = |h: &mut Harness<App>, pos: egui::Pos2, pressed: bool| {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
    };
    // Drag refs.bib onto the chapters folder.
    let from = h
        .get_by_role_and_label(egui::accesskit::Role::TreeItem, "refs.bib")
        .rect()
        .center();
    let to = h
        .get_by_role_and_label(egui::accesskit::Role::TreeItem, "chapters")
        .rect()
        .center();
    h.event(egui::Event::PointerMoved(from));
    press(&mut h, from, true);
    h.run_steps(1);
    for k in 1..=8 {
        h.event(egui::Event::PointerMoved(
            from + (to - from) * (k as f32 / 8.0),
        ));
        h.run_steps(1);
    }
    snap(&mut h, "tree-drag-light");
    assert_eq!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .tree_drag
            .as_ref()
            .and_then(|d| d.target.clone()),
        Some(Some(FileKey::from("chapters")))
    );
    press(&mut h, to, false);
    h.run_steps(2);
    // main.tex loads refs.bib, so the move asks whether to update that line.
    wait_for(&mut h, "the move dialog", |h| {
        h.query_by_label("Move").is_some()
    });
    h.run_steps(3);
    h.get_by_label("Move").click();
    wait_for(&mut h, "the moved file", |_| {
        project.join("chapters/refs.bib").exists()
    });
    wait_for(&mut h, "the updated reference", |_| {
        std::fs::read_to_string(project.join("main.tex"))
            .unwrap()
            .contains("chapters/refs.bib")
    });

    // An image dropped below the rows goes into the project folder.
    let img = tmp.path().join("photo.png");
    image::RgbaImage::new(2, 2).save(&img).unwrap();
    let below = h
        .get_by_role_and_label(egui::accesskit::Role::TreeItem, "main.tex")
        .rect()
        .center()
        + egui::vec2(0.0, 120.0);
    h.event(egui::Event::PointerMoved(below));
    h.input_mut()
        .dropped_files
        .push(std::sync::Arc::new(Dropped(img.clone())));
    h.run_steps(2);
    wait_for(&mut h, "the added file", |_| {
        project.join("photo.png").exists()
    });

    // Dropped on the text of main.tex: a figure there.
    let tree_right = h
        .get_by_role_and_label(egui::accesskit::Role::TreeItem, "main.tex")
        .rect()
        .right();
    h.get_by_role_and_label(egui::accesskit::Role::TreeItem, "main.tex")
        .click();
    wait_for(&mut h, "main.tex", |h| {
        h.query_by_label("Text of main.tex").is_some()
    });
    h.run_steps(2);
    wait_for(&mut h, "main.tex to settle", |h| {
        h.query_by_label("Text of main.tex")
            .is_some_and(|node| node.rect().left() >= tree_right)
    });
    let text = h.get_by_label("Text of main.tex").rect();
    h.hover_at(text.left_top() + egui::vec2(120.0, 20.0));
    h.step();
    h.input_mut()
        .dropped_files
        .push(std::sync::Arc::new(Dropped(img)));
    h.run_steps(2);
    wait_for(&mut h, "the figure", |h| {
        h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
            .doc
            .text()
            .contains("\\includegraphics[width=0.8\\linewidth]{")
    });
}

#[test]
fn a_second_launch_opens_its_file() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    // The magic comment names the project's main file.
    let path = project.join("chapters/method.tex");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("% !TEX root = ../main.tex\n{text}")).unwrap();
    let file = path.to_string_lossy().into_owned();
    h.state()
        .backend
        .shell
        .on_second_launch(&["lemmata".into(), file], "/");
    wait_for(&mut h, "method.tex", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|w| w.tabs.active.as_deref() == Some("chapters/method.tex"))
    });
}

#[test]
fn os_open_saves_dirty_project_before_activation() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    let other = tmp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("main.tex"), "\\documentclass{article}\n").unwrap();
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% from A");
    h.run_steps(2);
    trust(&mut h, &other);
    let target = lemmata_shell::open_with::OpenTarget {
        project_root: other,
        file: None,
    };
    h.state_mut().handle_request(Request::Open(target));
    wait_for(&mut h, "the other project", |h| {
        h.state().project.as_ref().map(|ws| ws.info.name.as_str()) == Some("other")
    });
    let text = std::fs::read_to_string(project.join("main.tex")).unwrap();
    assert!(text.contains("% from A"), "{text}");
    assert_eq!(
        h.state().project.as_ref().map(|ws| ws.info.name.as_str()),
        Some("other"),
        "open_error={:?}, leaving={}, saving={}, open_generation={}",
        h.state().open_error,
        h.state().leaving.is_some(),
        h.state().quit == Quit::Saving,
        h.state().open_generation,
    );
}

#[test]
fn os_open_invalid_or_cancelled_preserves_project() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    let generation = h.state().open_generation;
    let target = lemmata_shell::open_with::OpenTarget {
        project_root: tmp.path().join("missing"),
        file: None,
    };
    h.state_mut().handle_request(Request::Open(target));
    // A project is open: the error is a notice there, not a message for the library.
    wait_for(&mut h, "the invalid project error", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| !ws.notices.is_empty())
    });
    assert_eq!(h.state().open_generation, generation);
    assert_eq!(h.state().project.as_ref().unwrap().root, project);

    h.state_mut().settings.autosave_ms = 0.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% still mine");
    h.run_steps(2);
    let other = tmp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("main.tex"), "\\documentclass{article}\n").unwrap();
    let target = lemmata_shell::open_with::OpenTarget {
        project_root: other,
        file: None,
    };
    h.state_mut().handle_request(Request::Open(target));
    wait_for(&mut h, "the close question", |h| {
        h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Close the project?")
            .is_some()
    });
    h.get_by_label("Cancel").click();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    wait_for(&mut h, "the save after cancellation", |_| {
        std::fs::read_to_string(project.join("main.tex"))
            .is_ok_and(|text| text.contains("% still mine"))
    });
}

#[test]
fn stale_open_preflights_cannot_open_or_clear_the_newer_project() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    let make = |name: &str| {
        let root = tmp.path().join(name);
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        lemmata_shell::open_with::OpenTarget {
            project_root: root,
            file: None,
        }
    };
    let (b, c) = (make("b"), make("c"));
    trust(&mut h, &b.project_root);
    trust(&mut h, &c.project_root);
    h.state_mut().open_request = 2;
    let ctx = h.ctx.clone();
    h.state_mut()
        .on_msg(&ctx, Msg::OpenPreflight(1, b.clone(), Ok(())));
    h.run_steps(3);
    assert_eq!(h.state().project.as_ref().unwrap().info.name, "rl-thesis");
    h.state_mut().on_msg(&ctx, Msg::OpenPreflight(2, c, Ok(())));
    wait_for(&mut h, "the newest preflight", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.info.name == "c")
    });
    h.state_mut()
        .on_msg(&ctx, Msg::OpenPreflight(1, b, Err("older failure".into())));
    h.run_steps(2);
    assert!(h.state().open_error.is_none());
    assert_eq!(h.state().project.as_ref().unwrap().info.name, "c");
}

#[test]
fn stale_export_dialog_responses_are_discarded() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the initial PDF", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.outcome.is_some() && !ws.build.building && ws.pane.has_pdf()
    });
    let dest = tmp.path().join("stale.pdf");
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    let ws = app.project.as_mut().unwrap();
    let current = ws.project;
    ws.on_build_msg(
        backend,
        &settings,
        Msg::SaveTo(current - 1, crate::backend::Save::Pdf, Some(dest.clone())),
    );
    assert!(!dest.exists());
    ws.on_build_msg(
        backend,
        &settings,
        Msg::SaveTo(current, crate::backend::Save::Pdf, Some(dest.clone())),
    );
    wait_for(&mut h, "the current export", |_| dest.is_file());
}

#[test]
fn reopening_the_same_project_preserves_save_ordering() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex")
        .type_text("% before reopen");
    h.run_steps(2);
    let target = lemmata_shell::open_with::OpenTarget {
        project_root: project.clone(),
        file: Some("main.tex".into()),
    };
    let generation = h.state().open_generation;
    h.state_mut().handle_request(Request::Open(target));
    wait_for(&mut h, "the reopened project", |h| {
        h.state().open_generation > generation
            && h.state().project.as_ref().is_some_and(|ws| {
                ws.root == project && ws.tabs.active.as_deref() == Some("main.tex")
            })
    });
    let text = std::fs::read_to_string(project.join("main.tex")).unwrap();
    assert!(text.contains("% before reopen"), "{text}");
    assert!(
        h.state().project.as_ref().is_some_and(|ws| {
            ws.root == project && ws.tabs.active.as_deref() == Some("main.tex")
        })
    );
}

/// Opening a project nobody has answered for asks first, and nothing of it runs meanwhile:
/// no build, no texlab, no git. Restricted, its latexmkrc never runs; the answer is kept.
#[test]
fn an_unknown_project_asks_before_anything_of_it_runs() {
    let tmp = crate::testing::tempdir().unwrap();
    let project = tmp.path().join("paper");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let pwned = tmp.path().join("pwned");
    std::fs::write(
        project.join(".latexmkrc"),
        format!("system('touch {}');", pwned.display()),
    )
    .unwrap();
    let root = lemmata_project::canonical(&project)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let d = dirs(tmp.path());
    let mut recents = Recents::default();
    recents.remember(&root, 1.0);
    recents.save(&d);
    Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    }
    .save(&d)
    .unwrap();
    let mut h = app(tmp.path());
    wait_for(&mut h, "the question", |h| {
        h.query_by_label("Open restricted").is_some()
    });
    // Asked, and waiting: nothing is open, so nothing was built or started.
    h.run_steps(5);
    assert!(h.state().project.is_none());
    h.get_by_label("Open restricted").click();
    wait_for(&mut h, "the project", |h| h.state().project.is_some());
    assert!(!h.state().project.as_ref().unwrap().trusted);
    assert_eq!(h.state().settings.trust_of(&root), Some(false));
    assert_eq!(Settings::load(&d).trust_of(&root), Some(false), "kept");
    // Whatever ran (a build when TeX is here, texlab when it is installed), the latexmkrc didn't.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(6);
    while std::time::Instant::now() < until {
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!pwned.exists(), "a restricted project's latexmkrc ran");
    // Trusted from its settings, it may.
    let app = h.state_mut();
    let backend = &app.backend;
    app.project
        .as_mut()
        .unwrap()
        .set_trusted(backend, &mut app.settings, true);
    assert_eq!(h.state().settings.trust_of(&root), Some(true));
}

/// End to end in the app: a project brings a latexmkrc, a snapshot store whose hooks and
/// config run programs, and a link where an old writer put its temporary file. Restricted,
/// typing, saving, building and a snapshot run none of it and change nothing outside the
/// project. Trusted, the latexmkrc runs, and git still runs nothing of the store's.
#[test]
fn an_image_tab_closes_when_its_file_is_deleted() {
    let tmp = crate::testing::tempdir().unwrap();
    let project = tmp.path().join("paper");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("main.tex"), "\\documentclass{article}\n").unwrap();
    image::RgbaImage::new(2, 2)
        .save(project.join("plot.png"))
        .unwrap();
    let root = canonical_str(&project);
    let d = dirs(tmp.path());
    let mut recents = Recents::default();
    recents.remember(&root, 1.0);
    recents.save(&d);
    Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        trusted_projects: vec![root],
        ..Settings::default()
    }
    .save(&d)
    .unwrap();
    let mut h = app(tmp.path());
    wait_for(&mut h, "the project", |h| h.state().project.is_some());
    let app = h.state_mut();
    let ws = app.project.as_mut().unwrap();
    ws.open_file(&app.backend, "plot.png");
    wait_for(&mut h, "the image", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .tabs
            .viewers
            .contains_key("plot.png")
    });
    std::fs::remove_file(project.join("plot.png")).unwrap();
    wait_for(&mut h, "the tab to close", |h| {
        let ws = h.state().project.as_ref().unwrap();
        !ws.tabs.viewers.contains_key("plot.png") && !ws.tabs.list.iter().any(|t| t == "plot.png")
    });
}

#[test]
fn the_code_button_inserts_a_listing_in_the_chosen_language() {
    let tmp = crate::testing::tempdir().unwrap();
    let project = tmp.path().join("paper");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\n\n\\end{document}\n",
    )
    .unwrap();
    let root = canonical_str(&project);
    let d = dirs(tmp.path());
    let mut recents = Recents::default();
    recents.remember(&root, 1.0);
    recents.save(&d);
    Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        trusted_projects: vec![root],
        ..Settings::default()
    }
    .save(&d)
    .unwrap();
    let mut h = app(tmp.path());
    wait_for(&mut h, "the main file", |h| {
        h.query_by_label("Text of main.tex").is_some()
    });
    h.get_by_label("Code block").click();
    h.run_steps(2);
    h.get_by_label("Python").click();
    wait_for(&mut h, "the listing", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .tabs
            .editors
            .get("main.tex")
            .is_some_and(|e| {
                e.doc
                    .text()
                    .contains("\\begin{lstlisting}[language=Python]\n\n\\end{lstlisting}")
            })
    });
}

#[test]
fn the_compile_menu_sets_what_its_items_say() {
    let tmp = crate::testing::tempdir().unwrap();
    let project = tmp.path().join("paper");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("main.tex"), "\\documentclass{article}\n").unwrap();
    let root = canonical_str(&project);
    let d = dirs(tmp.path());
    let mut recents = Recents::default();
    recents.remember(&root, 1.0);
    recents.save(&d);
    Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        trusted_projects: vec![root],
        ..Settings::default()
    }
    .save(&d)
    .unwrap();
    let mut h = app(tmp.path());
    wait_for(&mut h, "the project", |h| h.state().project.is_some());
    let pick = |h: &mut Harness<'_, App>, item: &str| {
        h.state_mut().project.as_mut().unwrap().menu = Some(crate::workspace::Menu::Compile(
            egui::Rect::from_min_size(egui::pos2(400.0, 40.0), egui::vec2(20.0, 20.0)),
        ));
        h.run_steps(2);
        h.get_by_label(item).click();
        h.run_steps(2);
    };
    let config = |h: &Harness<'_, App>| h.state().project.as_ref().unwrap().info.config.clone();
    pick(&mut h, "Fast (draft)");
    assert!(config(&h).draft);
    pick(&mut h, "Normal");
    assert!(!config(&h).draft);
    pick(&mut h, "Stop at the first error");
    assert!(config(&h).stop_on_error);
    pick(&mut h, "Keep going");
    assert!(!config(&h).stop_on_error);
    pick(&mut h, "LuaLaTeX");
    assert_eq!(config(&h).engine, lemmata_project::Engine::Lualatex);
    // The writes land in order: the file ends with the last choices, and so does the screen.
    wait_for(&mut h, "lemmata.toml", |_| {
        std::fs::read_to_string(project.join("lemmata.toml"))
            .is_ok_and(|t| t.contains("lualatex") && !t.contains("stop_on_error"))
    });
    for _ in 0..20 {
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(config(&h).engine, lemmata_project::Engine::Lualatex);
    assert!(!config(&h).draft && !config(&h).stop_on_error);
}

#[cfg(unix)]
#[test]
fn a_hostile_project_runs_nothing_until_trusted() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = crate::testing::tempdir().unwrap();
    let project = tmp.path().join("paper");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let rc = tmp.path().join("rc-ran");
    std::fs::write(
        project.join(".latexmkrc"),
        format!("system('touch {}');", rc.display()),
    )
    .unwrap();
    let git_ran = tmp.path().join("git-ran");
    let store = project.join(".lemmata/history");
    let made = std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&store)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        return;
    }
    for hook in ["pre-commit", "post-commit", "reference-transaction"] {
        let p = store.join("hooks").join(hook);
        std::fs::write(&p, format!("#!/bin/sh\ntouch {}\n", git_ran.display())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut config = std::fs::read_to_string(store.join("config")).unwrap();
    config.push_str(&format!("\tfsmonitor = touch {}\n", git_ran.display()));
    std::fs::write(store.join("config"), config).unwrap();
    let outside = tmp.path().join("outside.txt");
    std::fs::write(&outside, "untouched").unwrap();
    std::os::unix::fs::symlink(&outside, project.join(".main.tex.0.lemmata-tmp")).unwrap();
    // An endless file and a pipe among the sources: nothing may read them to the end or wait.
    std::fs::create_dir_all(project.join("ch")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", project.join("ch/zero.tex")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(project.join("ch/pipe.tex"))
            .status()
            .unwrap()
            .success()
    );

    let root = canonical_str(&project);
    let d = dirs(tmp.path());
    let mut recents = Recents::default();
    recents.remember(&root, 1.0);
    recents.save(&d);
    Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    }
    .save(&d)
    .unwrap();
    let mut h = app(tmp.path());
    wait_for(&mut h, "the question", |h| {
        h.query_by_label("Open restricted").is_some()
    });
    h.get_by_label("Open restricted").click();
    wait_for(&mut h, "the project", |h| h.state().project.is_some());
    wait_for(&mut h, "TeX detection", |h| !h.state().checking);
    if !h.state().project.as_ref().is_some_and(|ws| ws.tex_ready) {
        without_tex::<()>();
        return;
    }
    wait_for(&mut h, "the main file", |h| {
        h.query_by_label("Text of main.tex").is_some()
    });
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% edited");
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    wait_for(&mut h, "the save", |_| {
        std::fs::read_to_string(project.join("main.tex")).is_ok_and(|t| t.contains("% edited"))
    });
    let pdf = project.join(".lemmata/build/main.pdf");
    wait_for(&mut h, "the restricted build", |_| pdf.exists());
    // Restricted, the store the project brought is left alone, with a reason.
    assert!(
        h.state()
            .backend
            .shell
            .history_snapshot("restricted".into())
            .is_err()
    );
    let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while std::time::Instant::now() < until {
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!rc.exists(), "a restricted project's latexmkrc ran");
    assert!(!git_ran.exists(), "git ran the store's hook or fsmonitor");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");
    // A shared bibliography the project links to: not written through while restricted.
    let library = tmp.path().join("library.bib");
    std::fs::write(&library, "old").unwrap();
    std::os::unix::fs::symlink(&library, project.join("refs.bib")).unwrap();
    let info_root = h.state().project.as_ref().unwrap().info.root.clone();
    let save = |h: &Harness<'_, App>| {
        h.state()
            .backend
            .shell
            .write_text(&info_root, "refs.bib".into(), "new".into(), None)
    };
    assert!(save(&h).is_err());
    assert_eq!(std::fs::read_to_string(&library).unwrap(), "old");

    let app = h.state_mut();
    let backend = &app.backend;
    app.project
        .as_mut()
        .unwrap()
        .set_trusted(backend, &mut app.settings, true);
    wait_for(&mut h, "the trusted build's latexmkrc", |_| rc.exists());
    // Trusted, it is used, with its hooks and fsmonitor turned off.
    let snap = h.state().backend.shell.history_snapshot("trusted".into());
    assert!(snap.is_ok(), "{snap:?}");
    h.run_steps(5);
    assert!(
        !git_ran.exists(),
        "git ran the store's hook or fsmonitor once trusted"
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");
    // Trusted, the shared bibliography is written through, and the link stays.
    save(&h).unwrap();
    assert_eq!(std::fs::read_to_string(&library).unwrap(), "new");
    assert!(project.join("refs.bib").is_symlink());
}

#[test]
fn a_reload_keeps_unsaved_text_and_asks() {
    let tmp = crate::testing::tempdir().unwrap();
    let settings = Settings {
        autosave_ms: 0.0,
        ..Settings::default()
    };
    let Some((mut h, project)) = in_article_with(tmp.path(), settings) else {
        return;
    };
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% mine");
    h.run_steps(2);
    // Another job (a replace, a rename) changed the file on disk and reads it again.
    std::fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n% theirs\n",
    )
    .unwrap();
    {
        let app = h.state_mut();
        let (ws, backend) = (app.project.as_mut().unwrap(), &app.backend);
        ws.reload(backend, "main.tex");
    }
    wait_for(&mut h, "the conflict", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .saves
            .buffers
            .conflicts
            .iter()
            .any(|c| c == "main.tex")
    });
    assert!(
        h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
            .doc
            .text()
            .contains("% mine")
    );
}

#[test]
fn manual_compile_mode_builds_only_with_ctrl_s() {
    let tmp = crate::testing::tempdir().unwrap();
    let settings = Settings {
        auto_compile: false,
        ..Settings::default()
    };
    let Some((mut h, _)) = in_article_with(tmp.path(), settings) else {
        return;
    };
    wait_for(&mut h, "the initial build", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
    });
    let before = h.state().project.as_ref().unwrap().build.seq;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex")
        .type_text("% manual compile");
    h.run_steps(2);
    assert!(h.query_by_label("Unsaved").is_some());
    wait_for(&mut h, "the autosave", |h| {
        h.query_by_label("Saved").is_some()
    });
    h.run_steps(5);
    let ws = h.state().project.as_ref().unwrap();
    assert_eq!(ws.build.seq, before, "autosave started a build");
    assert!(ws.build.deadline.is_none(), "autosave queued a build");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    wait_for(&mut h, "the manual build", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.seq == before + 1 && !ws.build.building && ws.build.deadline.is_none()
    });
}

#[test]
fn manual_compile_export_offers_a_freshness_choice() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the initial build", |h| {
        h.query_by_label_contains("Compiled in").is_some()
            && h.state().project.as_ref().is_some_and(|ws| {
                // A later build queued while the project opened would otherwise cover the edit.
                !ws.build.building && ws.build.deadline.is_none()
            })
    });
    h.state_mut().settings.auto_compile = false;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex")
        .type_text("% fresh export");
    wait_for(&mut h, "the quiet autosave", |_| {
        std::fs::read_to_string(project.join("main.tex"))
            .is_ok_and(|text| text.contains("% fresh export"))
    });
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    app.project
        .as_mut()
        .unwrap()
        .export(backend, &settings, crate::backend::Save::Pdf);
    h.run_steps(3);
    // The check runs off the UI thread: wait for its answer instead of a fixed number of frames.
    wait_for(&mut h, "the freshness check", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .build
            .export_check
            .is_none()
    });
    let ws = h.state().project.as_ref().unwrap();
    assert!(
        ws.notices.iter().any(|n| n.text.contains("out of date")),
        "stale export should require an explicit choice"
    );
    let action = ws
        .notices
        .iter()
        .find_map(|n| match n.also {
            Some(crate::workspace::NoticeAction::ExportOlder(_)) => n.also.clone(),
            _ => None,
        })
        .expect("the explicit older-PDF choice");
    let before = ws.build.seq;
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    app.project
        .as_mut()
        .unwrap()
        .notice_action(backend, &settings, action);
    assert_eq!(h.state().project.as_ref().unwrap().build.seq, before);
    let dest = tmp.path().join("older.pdf");
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    app.project.as_mut().unwrap().on_build_msg(
        backend,
        &settings,
        Msg::SaveTo(1, crate::backend::Save::Pdf, Some(dest.clone())),
    );
    wait_for(&mut h, "the older PDF export", |_| dest.is_file());
    assert_eq!(
        std::fs::read(dest).unwrap(),
        std::fs::read(project.join(".lemmata/build/main.pdf")).unwrap()
    );
}

#[test]
fn manual_compile_build_and_export_writes_the_fresh_pdf_once() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.state_mut().settings.auto_compile = false;
    wait_for(&mut h, "the initial build queue", |h| {
        let ws = h.state().project.as_ref().unwrap();
        !ws.build.building && ws.build.deadline.is_none() && ws.pane.has_pdf()
    });
    let pdf = project.join(".lemmata/build/main.pdf");
    let old = std::fs::read(&pdf).unwrap();
    let ws = h.state_mut().project.as_mut().unwrap();
    let ed = ws.tabs.editors.get_mut("main.tex").unwrap();
    let at = ed.doc.text().find("\\begin{document}").unwrap() + "\\begin{document}".len();
    ed.replace_range(at, at, "\nFreshExportMarker\n");
    wait_for(&mut h, "the quiet autosave", |_| {
        std::fs::read_to_string(project.join("main.tex"))
            .is_ok_and(|text| text.contains("FreshExportMarker"))
    });
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    app.project
        .as_mut()
        .unwrap()
        .export(backend, &settings, crate::backend::Save::Pdf);
    h.run_steps(3);
    // The export check finishes on a later frame: wait for its notice instead of
    // assuming a fixed number of steps is enough.
    wait_for(&mut h, "the build-and-export choice", |h| {
        h.state().project.as_ref().unwrap().notices.iter().any(|n| {
            matches!(
                n.action,
                Some(crate::workspace::NoticeAction::BuildExport(_))
            )
        })
    });
    let action = h
        .state()
        .project
        .as_ref()
        .unwrap()
        .notices
        .iter()
        .find_map(|n| match n.action {
            Some(crate::workspace::NoticeAction::BuildExport(_)) => n.action.clone(),
            _ => None,
        })
        .expect("the build-and-export choice");
    let before = h.state().project.as_ref().unwrap().build.seq;
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    let ws = app.project.as_mut().unwrap();
    ws.notice_action(backend, &settings, action.clone());
    ws.notice_action(backend, &settings, action);
    wait_for(&mut h, "the export build", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.seq == before + 1 && !ws.build.building
    });
    let ws = h.state().project.as_ref().unwrap();
    assert!(ws.build.export.is_none());
    assert!(
        ws.build
            .outcome
            .as_ref()
            .is_some_and(|o| { o.status == lemmata_tex::Status::Success && o.pdf.is_some() }),
        "export build did not write a PDF: {:?}",
        ws.build.diagnostics,
    );

    let dest = tmp.path().join("exported.pdf");
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    app.project.as_mut().unwrap().on_build_msg(
        backend,
        &settings,
        Msg::SaveTo(1, crate::backend::Save::Pdf, Some(dest.clone())),
    );
    wait_for(&mut h, "the exported PDF", |_| dest.is_file());
    let fresh = std::fs::read(&pdf).unwrap();
    let source = std::fs::read_to_string(project.join("main.tex")).unwrap();
    assert!(source.contains("FreshExportMarker"), "{source}");
    let text = crate::pdf::engine::text_of_pdf(fresh.clone());
    assert!(text.contains("FreshExportMarker"), "{text}");
    assert_ne!(fresh, old);
    assert_eq!(std::fs::read(dest).unwrap(), fresh);
}

#[test]
fn manual_compile_zip_export_contains_fresh_source_and_pdf() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.state_mut().settings.auto_compile = false;
    wait_for(&mut h, "the initial build queue", |h| {
        let ws = h.state().project.as_ref().unwrap();
        !ws.build.building && ws.build.deadline.is_none() && ws.pane.has_pdf()
    });
    let ws = h.state_mut().project.as_mut().unwrap();
    let ed = ws.tabs.editors.get_mut("main.tex").unwrap();
    let at = ed.doc.text().find("\\begin{document}").unwrap() + "\\begin{document}".len();
    ed.replace_range(at, at, "\nFreshExportMarker\n");
    wait_for(&mut h, "the quiet autosave", |_| {
        std::fs::read_to_string(project.join("main.tex"))
            .is_ok_and(|text| text.contains("FreshExportMarker"))
    });
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    app.project
        .as_mut()
        .unwrap()
        .export(backend, &settings, crate::backend::Save::Zip);
    h.run_steps(3);
    // The export check finishes on a later frame: wait for its notice instead of
    // assuming a fixed number of steps is enough.
    wait_for(&mut h, "the build-and-export choice", |h| {
        h.state().project.as_ref().unwrap().notices.iter().any(|n| {
            matches!(
                n.action,
                Some(crate::workspace::NoticeAction::BuildExport(_))
            )
        })
    });
    let action = h
        .state()
        .project
        .as_ref()
        .unwrap()
        .notices
        .iter()
        .find_map(|n| match n.action {
            Some(crate::workspace::NoticeAction::BuildExport(_)) => n.action.clone(),
            _ => None,
        })
        .expect("the build-and-export choice");
    let before = h.state().project.as_ref().unwrap().build.seq;
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    app.project
        .as_mut()
        .unwrap()
        .notice_action(backend, &settings, action);
    wait_for(&mut h, "the ZIP export build", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.seq == before + 1 && !ws.build.building && ws.build.export.is_none()
    });
    let dest = tmp.path().join("exported.zip");
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    app.project.as_mut().unwrap().on_build_msg(
        backend,
        &settings,
        Msg::SaveTo(1, crate::backend::Save::Zip, Some(dest.clone())),
    );
    wait_for(&mut h, "the exported ZIP", |_| dest.is_file());
    let mut zip = zip::ZipArchive::new(std::fs::File::open(dest).unwrap()).unwrap();
    let mut source = String::new();
    std::io::Read::read_to_string(&mut zip.by_name("main.tex").unwrap(), &mut source).unwrap();
    assert!(source.contains("FreshExportMarker"));
    let mut exported_pdf = Vec::new();
    std::io::Read::read_to_end(&mut zip.by_name("main.pdf").unwrap(), &mut exported_pdf).unwrap();
    assert_eq!(
        exported_pdf,
        std::fs::read(project.join(".lemmata/build/main.pdf")).unwrap()
    );
}

#[test]
fn current_export_neither_rebuilds_nor_duplicates_the_request() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the initial build", |h| {
        h.query_by_label_contains("Compiled in").is_some()
    });
    let stamp = project.join(".lemmata/build/.lemmata-ok");
    std::fs::File::options()
        .write(true)
        .open(stamp)
        .unwrap()
        .set_modified(std::time::SystemTime::now())
        .unwrap();
    h.state_mut().settings.auto_compile = false;
    wait_for(&mut h, "a quiet current project", |h| {
        let ws = h.state().project.as_ref().unwrap();
        !ws.build.building
            && ws.build.deadline.is_none()
            && h.state().backend.shell.pdf_is_current() == Ok(true)
    });
    let before = h.state().project.as_ref().unwrap().build.seq;
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    let ws = app.project.as_mut().unwrap();
    ws.export(backend, &settings, crate::backend::Save::Pdf);
    ws.export(backend, &settings, crate::backend::Save::Pdf);
    h.run_steps(3);
    let ws = h.state().project.as_ref().unwrap();
    assert_eq!(ws.build.seq, before);
    assert!(ws.build.export.is_none());
    assert!(ws.build.export_check.is_none());
    assert!(!ws.notices.iter().any(|n| n.text.contains("out of date")));
}

#[test]
fn failed_export_builds_restore_the_explicit_choice() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the initial build", |h| {
        h.query_by_label_contains("Compiled in").is_some()
    });
    for result in [
        Ok(lemmata_tex::Outcome {
            status: lemmata_tex::Status::Failed,
            duration_ms: 0,
            pdf: None,
            pdf_freshness: lemmata_tex::PdfFreshness::None,
            last_good_pdf: None,
            last_good_synctex: None,
            diagnostics: vec![],
            latexmk_failed: false,
            profile: Default::default(),
        }),
        Ok(lemmata_tex::Outcome {
            status: lemmata_tex::Status::Cancelled,
            duration_ms: 0,
            pdf: None,
            pdf_freshness: lemmata_tex::PdfFreshness::None,
            last_good_pdf: None,
            last_good_synctex: None,
            diagnostics: vec![],
            latexmk_failed: false,
            profile: Default::default(),
        }),
        Err("build backend failed".to_owned()),
    ] {
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.build.seq += 1;
        let seq = ws.build.seq;
        ws.build.export = Some((seq, crate::backend::Save::Pdf));
        ws.on_build_msg(backend, &settings, Msg::Built(seq, result));
        assert!(ws.build.export.is_none());
        assert!(ws.notices.iter().any(|n| matches!(
            n.action,
            Some(crate::workspace::NoticeAction::BuildExport(_))
        )));
    }
}

#[test]
fn export_without_tex_does_not_stay_pending() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the initial build", |h| {
        h.query_by_label_contains("Compiled in").is_some()
    });
    let app = h.state_mut();
    app.settings.auto_compile = false;
    let settings = app.settings.clone();
    let backend = &app.backend;
    let ws = app.project.as_mut().unwrap();
    ws.build.deadline = None;
    ws.tex_ready = false;
    // While the TeX check still runs (the last project opens at start), nothing is said.
    ws.tex_known = false;
    ws.run_build(backend, false);
    assert!(
        !ws.notices
            .iter()
            .any(|n| n.text.contains("TeX isn't installed"))
    );
    ws.tex_known = true;
    ws.notice_action(
        backend,
        &settings,
        crate::workspace::NoticeAction::BuildExport(crate::backend::Save::Pdf),
    );
    h.run_steps(5);
    let ws = h.state().project.as_ref().unwrap();
    assert!(ws.build.export.is_none());
    assert!(ws.build.deadline.is_none());
    assert!(
        ws.notices
            .iter()
            .any(|n| n.text.contains("TeX isn't installed"))
    );
}

#[test]
fn retry_save_recovers_without_compiling() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.state_mut().settings.auto_compile = false;
    h.state_mut().settings.autosave_ms = 0.0;
    wait_for(&mut h, "the initial build", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
    });
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% retry save");
    h.run_steps(2);
    let before = h.state().project.as_ref().unwrap().build.seq;
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    let ws = app.project.as_mut().unwrap();
    let written = ws.tabs.editors["main.tex"].doc.text();
    ws.on_msg(
        backend,
        &settings,
        Msg::FileWritten {
            project: ws.project,
            path: "main.tex".into(),
            written,
            result: Err("disk full".into()),
        },
    );
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Retry save")
        .click();
    wait_for(&mut h, "the recovered save", |h| {
        std::fs::read_to_string(project.join("main.tex"))
            .is_ok_and(|text| text.contains("% retry save"))
            && h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.saves.buffers.failed.is_empty())
    });
    let ws = h.state().project.as_ref().unwrap();
    assert_eq!(ws.build.seq, before);
    assert!(ws.saves.buffers.failed.is_empty());
    assert!(ws.open_error.is_none());
}

#[cfg(unix)]
#[test]
fn retry_save_preserves_edits_after_repeated_failure_and_conflict() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.state_mut().settings.auto_compile = false;
    h.state_mut().settings.autosave_ms = 0.0;
    wait_for(&mut h, "the initial build", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.build.outcome.is_some() && !ws.build.building && ws.build.deadline.is_none()
    });
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex")
        .type_text("% conflict retry");
    h.run_steps(2);
    let app = h.state_mut();
    app.project.as_mut().unwrap().open_error = Some("unrelated package error".into());
    h.run_steps(2);
    assert!(h.query_by_label("Retry save").is_none());
    let before = h.state().project.as_ref().unwrap().build.seq;
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    let ws = app.project.as_mut().unwrap();
    ws.open_error = None;
    let written = ws.tabs.editors["main.tex"].doc.text();
    ws.on_msg(
        backend,
        &settings,
        Msg::FileWritten {
            project: ws.project,
            path: "main.tex".into(),
            written,
            result: Err("injected failure".into()),
        },
    );
    h.run_steps(2);

    std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o555)).unwrap();
    /// Makes the folder writable again when the test ends, also when an assert fails: a
    /// read-only folder can't be cleaned up.
    struct Writable(std::path::PathBuf);
    impl Drop for Writable {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _writable = Writable(project.clone());
    // Root ignores the permission bits, so nothing here would fail to save.
    if std::fs::File::create(project.join(".probe")).is_ok() {
        eprintln!("skipping the rest: the folder is writable although read-only (root)");
        return;
    }
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Retry save")
        .click();
    wait_for(&mut h, "the repeated failure", |h| {
        !h.state().project.as_ref().unwrap().writing()
    });
    let ws = h.state().project.as_ref().unwrap();
    assert!(ws.saves.buffers.failed.contains(&"main.tex".into()));
    assert!(ws.saves.buffers.dirty.contains("main.tex"));
    assert!(
        ws.tabs.editors["main.tex"]
            .doc
            .text()
            .contains("% conflict retry")
    );
    assert!(ws.saves.save_error.is_some());

    std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(project.join("main.tex"), "external version\n").unwrap();
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Retry save")
        .click();
    wait_for(&mut h, "the conflict", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.saves.buffers.conflicts.contains(&"main.tex".into()) && ws.saves.save_error.is_none()
    });
    let ws = h.state().project.as_ref().unwrap();
    assert_eq!(
        std::fs::read_to_string(project.join("main.tex")).unwrap(),
        "external version\n"
    );
    assert!(
        ws.tabs.editors["main.tex"]
            .doc
            .text()
            .contains("% conflict retry")
    );
    assert!(ws.saves.save_error.is_none());
    assert_eq!(ws.build.seq, before);
}

#[test]
fn typing_saves_after_the_delay_and_the_file_changes_on_disk() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% typed here");
    h.run_steps(2);
    assert!(h.query_by_label("Unsaved").is_some());
    wait_for(&mut h, "the autosave", |h| {
        h.query_by_label("Saved").is_some()
    });
    let text = std::fs::read_to_string(project.join("main.tex")).unwrap();
    assert!(text.contains("% typed here"), "{text}");
}

/// A file another program changed is taken into its clean editor, and stays clean: it was
/// once marked unsaved, written back, and after a Git branch switch skipped on the next.
#[test]
fn an_outside_change_to_a_clean_file_is_taken_and_stays_saved() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.run_steps(3);
    let main = project.join("main.tex");
    let text = std::fs::read_to_string(&main).unwrap();
    std::fs::write(&main, format!("{text}% from another program\n")).unwrap();
    wait_for(&mut h, "the reload", |h| {
        h.state().project.as_ref().unwrap().tabs.editors["main.tex"]
            .doc
            .text()
            .contains("% from another program")
    });
    h.run_steps(5);
    let ws = h.state().project.as_ref().unwrap();
    assert!(
        !ws.saves.buffers.is_dirty("main.tex"),
        "a reload is not an edit"
    );
    assert!(h.query_by_label("Unsaved").is_none());
}

#[test]
fn an_outside_change_with_unsaved_edits_asks_which_version_to_keep() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    // Autosave off, so the edit stays unsaved.
    h.state_mut().settings.autosave_ms = 0.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% mine");
    h.run_steps(2);
    std::fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n% theirs\n",
    )
    .unwrap();
    wait_for(&mut h, "the conflict dialog", |h| {
        h.query_by_role_and_label(egui::accesskit::Role::Dialog, "main.tex changed on disk")
            .is_some()
    });
    h.get_by_label("Load the version on disk").click();
    wait_for(&mut h, "the disk's text", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|w| w.tabs.editors["main.tex"].doc.text().contains("% theirs"))
    });
}

#[test]
fn a_file_deleted_outside_keeps_its_unsaved_edits() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.state_mut().settings.autosave_ms = 0.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% mine");
    h.run_steps(2);
    std::fs::remove_file(project.join("main.tex")).unwrap();
    wait_for(&mut h, "the conflict dialog", |h| {
        h.query_by_role_and_label(
            egui::accesskit::Role::Dialog,
            "main.tex was deleted on disk",
        )
        .is_some()
    });
    assert!(h.query_by_label("Load the version on disk").is_none());
    h.get_by_label("Save my version").click();
    wait_for(&mut h, "the file written back", |_| {
        std::fs::read_to_string(project.join("main.tex")).is_ok_and(|t| t.contains("% mine"))
    });
}

#[test]
fn going_to_the_library_asks_about_unsaved_edits() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.state_mut().settings.autosave_ms = 0.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% mine");
    h.run_steps(2);
    h.get_by_label("Back to all projects").click();
    wait_for(&mut h, "the question", |h| {
        h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Close the project?")
            .is_some()
    });
    assert!(h.state().project.is_some());
    h.get_by_label("Save and close").click();
    wait_for(&mut h, "the library", |h| {
        h.state().project.is_none() && h.query_by_label("Your projects").is_some()
    });
    let text = std::fs::read_to_string(project.join("main.tex")).unwrap();
    assert!(text.contains("% mine"), "{text}");
}

#[test]
fn a_shortcut_gets_new_keys_in_the_sheet() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    /// The keys are global to the test run: back to the default, also when an assert fails.
    struct DefaultKeys;
    impl Drop for DefaultKeys {
        fn drop(&mut self) {
            crate::shortcuts::choose(&Default::default());
        }
    }
    let _keys = DefaultKeys;
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .overlays
        .shortcut_sheet = Some("reopen".into());
    h.run_steps(2);
    h.get_by_label("Keys for Reopen the last closed tab")
        .click();
    h.run_steps(2);
    assert!(h.query_by_label("Press keys…").is_some());
    let mods = egui::Modifiers::COMMAND | egui::Modifiers::ALT;
    h.input_mut().events.push(egui::Event::Key {
        key: egui::Key::R,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: mods,
    });
    h.run_steps(2);
    let chosen = h.state().settings.keybindings.get("reopen-tab").cloned();
    // Back to the default before asserting: the keys are global to the test run.
    crate::shortcuts::choose(&Default::default());
    assert_eq!(chosen.as_deref(), Some("Mod-Alt-r"));
    assert!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .overlays
            .shortcut_sheet
            .is_some(),
        "the sheet stays open"
    );
}

/// Many open files: the tabs narrow and the active one stays where it can be reached.
#[test]
fn the_active_tab_is_within_the_strip_with_many_files_open() {
    use egui_kittest::kittest::Queryable;
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    let names: Vec<String> = (0..30)
        .map(|i| format!("long-chapter-name-{i:02}.tex"))
        .collect();
    for n in &names {
        std::fs::write(project.join(n), "x\n").unwrap();
    }
    for n in &names {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.open_file(&app.backend, n);
        wait_for(&mut h, "the file to open", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .tabs
                .editors
                .contains_key(n)
        });
    }
    h.run_steps(3);
    let screen = h.ctx.content_rect();
    let last = names.last().unwrap();
    let tab = h.get_by_role_and_label(egui::Role::Tab, last);
    let r = tab.rect();
    assert!(
        r.left() >= 0.0 && r.right() <= screen.right(),
        "{r:?} outside {screen:?}"
    );
}

/// Closing a tab goes to the one beside it, not to the last one.
#[test]
fn closing_a_tab_shows_its_neighbour() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    let names = ["b.tex", "c.tex", "d.tex"];
    for n in names {
        std::fs::write(project.join(n), "x\n").unwrap();
    }
    for n in names {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.open_file(&app.backend, n);
        wait_for(&mut h, "the file to open", |h| {
            h.state()
                .project
                .as_ref()
                .unwrap()
                .tabs
                .editors
                .contains_key(n)
        });
    }
    let app = h.state_mut();
    let settings = app.settings.clone();
    let ws = app.project.as_mut().unwrap();
    ws.open_file(&app.backend, "c.tex");
    ws.close_tab(&app.backend, "c.tex", &settings);
    assert_eq!(ws.tabs.active.as_deref(), Some("d.tex"));
    ws.close_tab(&app.backend, "d.tex", &settings);
    assert_eq!(ws.tabs.active.as_deref(), Some("b.tex"));
}

/// A file in conflict can't be saved, so deleting it loses the typed text: it is said.
#[cfg(unix)]
#[test]
fn a_disk_version_that_cannot_be_read_keeps_the_conflict() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    let rel = "loose.tex";
    let file = project.join(rel);
    std::fs::write(&file, "text\n").unwrap();
    {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.open_file(&app.backend, rel);
    }
    wait_for(&mut h, "loose.tex open", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .tabs
            .editors
            .contains_key(rel)
    });
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        ws.tabs
            .editors
            .get_mut(rel)
            .unwrap()
            .replace_range(0, 0, "typed ");
        ws.saves.buffers.dirty.insert(rel.into());
        ws.saves.buffers.conflict(rel);
    }
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&file).is_ok() {
        return; // root reads anything
    }
    wait_for(&mut h, "the conflict bar", |h| {
        h.query_by_label("Load the version on disk").is_some()
    });
    // The permission change can reach the watcher first, with the same notice: only one
    // that comes after the click counts.
    h.state_mut().project.as_mut().unwrap().notices.clear();
    h.get_by_label("Load the version on disk").click();
    wait_for(&mut h, "the read to fail", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .notices
            .iter()
            .any(|n| n.text.contains("could not be read"))
    });
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let ws = h.state().project.as_ref().unwrap();
    assert!(ws.saves.buffers.conflicts.iter().any(|c| c == rel));
    assert!(ws.saves.buffers.dirty.contains(rel));
    assert!(ws.tabs.editors[rel].doc.text().starts_with("typed "));
}

#[test]
fn deleting_a_file_in_conflict_says_its_edits_are_gone() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    let rel = "loose.tex";
    std::fs::write(project.join(rel), "text\n").unwrap();
    {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.open_file(&app.backend, rel);
    }
    wait_for(&mut h, "loose.tex open", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .tabs
            .editors
            .contains_key(rel)
    });
    let app = h.state_mut();
    let settings = app.settings.clone();
    let ws = app.project.as_mut().unwrap();
    ws.tabs
        .editors
        .get_mut(rel)
        .unwrap()
        .replace_range(0, 0, "typed ");
    ws.saves.buffers.conflict(rel);
    ws.trash(&app.backend, &settings, vec![rel.into()]);
    wait_for(&mut h, "the notice", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .notices
            .iter()
            .any(|n| n.text.contains("are not in the trash"))
    });
    let ws = h.state().project.as_ref().unwrap();
    assert!(!ws.tabs.editors.contains_key(rel));
}

/// Hits are kept by line; lines added in the editor since the search would move them, and
/// an unticked hit could be replaced. The results are brought up to date instead.
#[test]
fn replace_all_after_an_edit_searches_again_first() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .open_search(Some("Equation~".into()));
    wait_for(&mut h, "search results", |h| {
        h.query_by_label_contains("chapters/method.tex:").is_some()
    });
    let rel = "chapters/method.tex";
    {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.open_file(&app.backend, rel);
    }
    wait_for(&mut h, "method.tex open", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .tabs
            .editors
            .contains_key(rel)
    });
    let before = std::fs::read_to_string(project.join(rel)).unwrap();
    {
        let ed = h
            .state_mut()
            .project
            .as_mut()
            .unwrap()
            .tabs
            .editors
            .get_mut(rel)
            .unwrap();
        ed.replace_range(0, 0, "% a line on top\n");
    }
    h.run_steps(2);
    let app = h.state_mut();
    let settings = app.settings.clone();
    let ws = app.project.as_mut().unwrap();
    ws.replace_all(&app.backend, &settings);
    wait_for(&mut h, "the results brought up to date", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .panels
            .search
            .as_ref()
            .unwrap()
            .message()
            .unwrap_or("")
            .contains("changed since the search")
    });
    // The edit was saved first (the hits are lines of the saved text); nothing was replaced.
    assert_eq!(
        std::fs::read_to_string(project.join(rel)).unwrap(),
        format!("% a line on top\n{before}"),
        "only the typed line was saved"
    );
}

#[test]
fn replace_stops_when_its_pre_save_conflicts() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .open_search(Some("Equation~".into()));
    wait_for(&mut h, "search results", |h| {
        h.query_by_label_contains("chapters/method.tex:").is_some()
    });
    let rel = "chapters/method.tex";
    let app = h.state_mut();
    let ws = app.project.as_mut().unwrap();
    ws.open_file(&app.backend, rel);
    wait_for(&mut h, "method's saved buffer", |h| {
        h.query_by_label("Text of method.tex").is_some()
    });
    let disk = project.join(rel);
    let external = format!(
        "{}\n% changed outside\n",
        std::fs::read_to_string(&disk).unwrap()
    );
    std::fs::write(&disk, &external).unwrap();
    let app = h.state_mut();
    let ws = app.project.as_mut().unwrap();
    ws.saves.buffers.edit(rel, std::time::Instant::now(), 0);
    let settings = app.settings.clone();
    ws.replace_all(&app.backend, &settings);
    assert!(
        !ws.saves.after_writes.is_empty(),
        "the replace must be queued"
    );
    wait_for(&mut h, "the save conflict", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .saves
            .buffers
            .conflicts
            .iter()
            .any(|p| p == rel)
    });
    h.run_steps(5);
    assert!(
        !h.query_by_label_contains("Replaced ").is_some(),
        "the replacement ran despite the save conflict"
    );
    assert!(
        h.query_by_label_contains("could not be saved").is_some(),
        "the blocked action was not explained"
    );
    assert!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .saves
            .after_writes
            .is_empty()
    );
    assert_eq!(std::fs::read_to_string(disk).unwrap(), external);
}

#[test]
fn forgetting_a_project_also_forgets_its_folder() {
    let tmp = crate::testing::tempdir().unwrap();
    let mut h = app(tmp.path());
    let ctx = h.state().backend.ctx().clone();
    let path = "/tmp/paper".to_owned();
    h.state_mut().recents.remember(&path, 1.0);
    h.state_mut()
        .groups
        .members
        .insert(path.clone(), "group".into());
    h.state_mut()
        .on_library(&ctx, library::Action::Forget(path.clone()));
    assert!(!h.state().groups.members.contains_key(&path));
}

#[test]
fn notices_are_deduplicated_and_bounded() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    let app = h.state_mut();
    let ws = app.project.as_mut().unwrap();
    ws.notices.clear();
    ws.notice("same", workspace::Tone::Info);
    ws.notice("same", workspace::Tone::Info);
    assert_eq!(ws.notices.len(), 1);
    for i in 0..20 {
        ws.notice(format!("notice {i}"), workspace::Tone::Info);
    }
    assert!(ws.notices.len() <= 8);
}

#[test]
fn git_status_refreshes_are_coalesced() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    let app = h.state_mut();
    let ws = app.project.as_mut().unwrap();
    ws.panels.git.status_pending = true;
    ws.refresh_git_status(&app.backend);
    assert!(ws.panels.git.status_pending);
    assert!(ws.panels.git.status_dirty);
}

#[test]
fn pdf_read_sequence_keeps_the_newest_document() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, project)) = in_article(tmp.path()) else {
        return;
    };
    wait_for(&mut h, "the initial PDF", |h| {
        h.state().project.as_ref().unwrap().pane.view.rendered()
    });
    let old = std::fs::read(project.join(".lemmata/build/main.pdf")).unwrap();
    let new = include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec();
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    let ws = app.project.as_mut().unwrap();
    ws.build.seq = 2;
    ws.on_build_msg(
        backend,
        &settings,
        Msg::Pdf {
            seq: 2,
            result: Ok(new.clone()),
        },
    );
    ws.on_build_msg(
        backend,
        &settings,
        Msg::Pdf {
            seq: 1,
            result: Ok(old),
        },
    );
    wait_for(&mut h, "the newer PDF", |h| {
        h.state()
            .project
            .as_ref()
            .unwrap()
            .pane
            .view
            .shown_bytes()
            .is_some_and(|bytes| bytes.as_slice() == new)
    });
    h.run_steps(50);
    assert!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .pane
            .view
            .shown_bytes()
            .is_some_and(|bytes| bytes.as_slice() == new)
    );
}

#[test]
fn synctex_empty_results_explain_the_failed_jump() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    let app = h.state_mut();
    let settings = app.settings.clone();
    let backend = &app.backend;
    let ws = app.project.as_mut().unwrap();
    ws.on_build_msg(
        backend,
        &settings,
        Msg::Synced(Err("position data is missing".into())),
    );
    ws.on_build_msg(backend, &settings, Msg::Synced(Ok(Vec::new())));
    ws.on_build_msg(backend, &settings, Msg::SourceHit(Ok(None)));
    assert!(ws.notices.iter().any(|n| n.text.contains("position data")));
    assert!(
        ws.notices
            .iter()
            .any(|n| n.text.contains("No PDF position matches this line"))
    );
    assert!(ws.notices.iter().any(|n| {
        n.text
            .contains("No source location matches this PDF position")
    }));
}

#[test]
fn stale_project_messages_cannot_replace_current_state() {
    let tmp = crate::testing::tempdir().unwrap();
    let Some((mut h, _)) = in_article(tmp.path()) else {
        return;
    };
    let stale = h.state().project.as_ref().unwrap().project - 1;
    let seq = h.state().project.as_ref().unwrap().build.seq;
    let app = h.state_mut();
    let ws = app.project.as_mut().unwrap();
    ws.on_msg(
        &app.backend,
        &app.settings,
        Msg::Project(
            stale,
            Box::new(Msg::FileRead("old.tex".into(), Ok("from A".into()))),
        ),
    );
    assert!(!ws.tabs.editors.contains_key("old.tex"));
    ws.on_msg(
        &app.backend,
        &app.settings,
        Msg::Project(
            stale,
            Box::new(Msg::Built(
                seq,
                Ok(lemmata_tex::Outcome {
                    status: lemmata_tex::Status::Success,
                    duration_ms: 0,
                    pdf: None,
                    pdf_freshness: lemmata_tex::PdfFreshness::Fresh,
                    last_good_pdf: None,
                    last_good_synctex: None,
                    diagnostics: vec![lemmata_log::Diagnostic {
                        severity: lemmata_log::Severity::Error,
                        kind: lemmata_log::Kind::Other,
                        file: None,
                        line: None,
                        message: "from A".into(),
                        hint: None,
                        fix: None,
                        secondary: false,
                    }],
                    latexmk_failed: false,
                    profile: Default::default(),
                }),
            )),
        ),
    );
    assert!(ws.build.diagnostics.iter().all(|d| d.message != "from A"));
}

#[test]
fn a_returning_user_lands_in_the_last_project() {
    let tmp = crate::testing::tempdir().unwrap();
    let project = tmp.path().join("paper");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let d = dirs(tmp.path());
    let mut recents = Recents::default();
    recents.remember(&project.to_string_lossy(), 1.0);
    recents.save(&d);
    // This version was used before: no "What's new" in front of the project.
    let mut settings = Settings {
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    };
    settings.set_trust(canonical_str(&project), Some(true));
    settings.save(&d).unwrap();
    let mut h = app(tmp.path());
    wait_for(&mut h, "the project or onboarding", |h| {
        h.query_by_label("Back to all projects").is_some()
            || h.query_by_label("Check again").is_some()
    });
    wait_for(&mut h, "TeX detection", |h| !h.state().checking);
    if h.state().project.as_ref().is_some_and(|ws| ws.tex_ready) {
        // Back to the library, which lists it.
        h.get_by_label("Back to all projects").click();
        wait_for(&mut h, "the library", |h| {
            h.query_by_label("Your projects").is_some()
        });
        assert!(h.query_by_label("paper").is_some());
        assert!(Recents::load(&d).0[0].last_opened > 1.0);
    } else {
        without_tex::<()>();
    }
}

/// Minimal trusted (or restricted) workspace harness that works without needing TeX installed.
fn minimal_project(
    tmp: &std::path::Path,
    trusted: bool,
    extra_toml: &str,
) -> (Harness<'static, App>, std::path::PathBuf) {
    let project = tmp.join("paper");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\nHello world. Hello again.\n\\end{document}\n",
        )
        .unwrap();
    if !extra_toml.is_empty() {
        std::fs::write(project.join("lemmata.toml"), extra_toml).unwrap();
    }
    let root = canonical_str(&project);
    let d = dirs(tmp);
    let mut recents = Recents::default();
    recents.remember(&root, 1.0);
    recents.save(&d);
    let mut settings = Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    };
    settings.set_trust(&root, Some(trusted));
    settings.save(&d).unwrap();
    let mut h = app(tmp);
    wait_for(&mut h, "the project", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.tabs.editors.contains_key("main.tex"))
    });
    (h, project)
}

#[test]
fn library_900x560_header_does_not_overlap_and_folders_show_when_recents_empty() {
    use egui_kittest::kittest::Queryable;
    let tmp = crate::testing::tempdir().unwrap();
    let d = dirs(tmp.path());
    Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    }
    .save(&d)
    .unwrap();
    let mut groups = Groups::default();
    groups.create("Research", None);
    groups.save(&d);
    let mut h = app(tmp.path());
    h.set_size(egui::vec2(900.0, 560.0));
    h.state_mut().without_tex = true;
    wait_for(&mut h, "the library", |h| {
        h.query_by_label("Your projects").is_some()
    });
    h.run_steps(2);
    // Folder is visible even with zero recent projects.
    assert!(
        h.query_by_role_and_label(egui::accesskit::Role::Button, "Research")
            .is_some()
    );
    let title_r = h.get_by_label("Your projects").rect();
    let search_r = h.get_by_label("Search projects").rect();
    let new_folder_r = h.get_by_label("New folder").rect();
    assert!(
        !title_r.intersects(search_r),
        "title {title_r:?} overlapped search {search_r:?} at 900x560"
    );
    assert!(
        !title_r.intersects(new_folder_r),
        "title {title_r:?} overlapped New folder {new_folder_r:?} at 900x560"
    );
    // Persisted sort preference survives reload.
    h.state_mut().settings.library_sort = "name".into();
    h.state_mut().settings.save(&d).unwrap();
    assert_eq!(Settings::load(&d).library_sort, "name");
}

#[test]
fn tall_modals_and_drop_menu_stay_inside_900x560_viewport() {
    use egui_kittest::kittest::Queryable;
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, _project) = minimal_project(tmp.path(), true, "");
    h.set_size(egui::vec2(900.0, 560.0));
    h.run_steps(3);
    let screen = h.ctx.content_rect();

    // Project settings modal: header Close button and Save footer remain inside 900x560.
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .open_project_settings();
    h.run_steps(4);
    let close_r = h.get_by_label("Close").rect();
    let save_r = h.get_by_label("Save").rect();
    assert!(
        close_r.top() >= screen.top() && save_r.bottom() <= screen.bottom(),
        "Project settings escaped 900x560: close={close_r:?} save={save_r:?} screen={screen:?}"
    );
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .overlays
        .project_settings = None;
    h.state_mut().prefs = None;
    h.run_steps(2);

    // Preferences modal stays inside 900x560.
    h.state_mut().open_prefs();
    h.run_steps(4);
    let close_r = h.get_by_label("Close").rect();
    let done_r = h.get_by_label("Done").rect();
    assert!(
        close_r.top() >= screen.top() && done_r.bottom() <= screen.bottom(),
        "Preferences escaped 900x560: close={close_r:?} done={done_r:?} screen={screen:?}"
    );
    h.state_mut().prefs = None;
    h.run_steps(2);

    // Keyboard shortcuts sheet stays inside 900x560.
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .overlays
        .shortcut_sheet = Some(String::new());
    h.run_steps(4);
    let close_r = h.get_by_label("Close").rect();
    let done_r = h.get_by_label("Done").rect();
    assert!(
        close_r.top() >= screen.top() && done_r.bottom() <= screen.bottom(),
        "Shortcuts escaped 900x560: close={close_r:?} done={done_r:?} screen={screen:?}"
    );
    h.state_mut()
        .project
        .as_mut()
        .unwrap()
        .overlays
        .shortcut_sheet = None;
    h.run_steps(2);

    // Main menu at 900x560 is clamped to viewport height (scrollable).
    h.get_by_label("Project menu").click();
    h.run_steps(3);
    let first_item = h
        .get_by_role_and_label(egui::accesskit::Role::MenuItem, "All projects")
        .rect();
    assert!(
        first_item.top() >= screen.top() && first_item.bottom() <= screen.bottom(),
        "Main menu escaped 900x560: {first_item:?} vs {screen:?}"
    );
    // Bottom-most item in a 29-item menu stays clipped inside the scrollable menu area
    // rather than drawing below y = 560.
    if let Some(last_item) =
        h.query_by_role_and_label(egui::accesskit::Role::MenuItem, "Command palette")
    {
        let r = last_item.rect();
        assert!(
            r.top() >= screen.top(),
            "Menu item above viewport: {r:?} vs {screen:?}"
        );
    }
}

#[test]
fn edit_bar_and_editor_search_stay_visible_at_900x560_and_1400x900() {
    use egui_kittest::kittest::Queryable;
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, _project) = minimal_project(tmp.path(), true, "");
    for (w, ht) in [(1400.0, 900.0), (900.0, 560.0)] {
        h.set_size(egui::vec2(w, ht));
        h.run_steps(3);
        let editor_r = h.get_by_label("Text of main.tex").rect();
        let bold_r = h.get_by_label("Bold").rect();
        let sync_r = h.get_by_label("Go to PDF").rect();
        assert!(
            bold_r.left() >= editor_r.left() - 1.0 && sync_r.right() <= editor_r.right() + 1.0,
            "edit_bar clipped at {w}x{ht}: editor={editor_r:?} bold={bold_r:?} sync={sync_r:?}"
        );
    }
    // Inline Find & Replace bar: Replace row must not be sliced off, and match count renders.
    h.set_size(egui::vec2(1400.0, 900.0));
    h.run_steps(2);
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        // Dismiss any async startup toast (which renders at bottom-center) so it doesn't intercept clicks on the Find bar.
        ws.notices.clear();
        let ed = ws.tabs.editors.get_mut("main.tex").unwrap();
        ed.search = Some(crate::editor::search::Search::open(
            ed.search.take(),
            "Hello",
            false,
        ));
    }
    h.run_steps(3);
    let find_r = h.get_by_label("Find").rect();
    let replace_r = h.get_by_label("Replace").rect();
    assert!(
        replace_r.top() >= find_r.bottom(),
        "Replace row overlaps Find row: find={find_r:?} replace={replace_r:?}"
    );
    assert!(
        replace_r.height() >= 20.0 && replace_r.bottom() <= h.ctx.content_rect().bottom(),
        "Replace input height was sliced: {replace_r:?}"
    );
    assert!(
        h.query_by_label_contains("2 matches").is_some(),
        "inline Find bar should show live match count"
    );
    h.state_mut().project.as_mut().unwrap().notices.clear();
    h.run_steps(1);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "next")
        .click();
    h.run_steps(4);
    assert!(
        h.query_by_label_contains("1 of 2").is_some()
            || h.query_by_label_contains("2 of 2").is_some(),
        "stepping Find should show current match index"
    );
}

#[test]
fn restricted_project_blocks_git_panel_and_actions() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, project) = minimal_project(tmp.path(), false, "");
    // Even if a .git directory exists in a restricted project, git must never execute.
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    h.run_steps(2);
    {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        assert!(!ws.trusted);
        ws.open_side(
            crate::workspace::panels::SidePanel::Git,
            &app.backend,
            &mut app.settings,
        );
        ws.refresh_git_status(&app.backend);
    }
    h.run_steps(4);
    assert!(
        h.query_by_label_contains("Git is turned off in restricted projects")
            .is_some(),
        "restricted Git panel must explain why Git is disabled"
    );
    assert!(
        h.query_by_label("Refresh").is_none(),
        "restricted Git panel must not expose Refresh"
    );
    let ws = h.state().project.as_ref().unwrap();
    assert!(
        ws.panels.git.overview.is_none()
            && ws.panels.git.status.is_empty()
            && ws.panels.git.busy.is_none(),
        "restricted project must never invoke git"
    );
}

#[test]
fn build_targets_toolbar_picker_switches_main_and_engine() {
    let tmp = crate::testing::tempdir().unwrap();
    let toml = r#"
main = "main.tex"
engine = "pdflatex"

[[targets]]
name = "Paper"
main = "main.tex"
engine = "pdflatex"

[[targets]]
name = "Slides"
main = "slides.tex"
engine = "xelatex"
"#;
    let (mut h, project) = minimal_project(tmp.path(), true, toml);
    std::fs::write(
            project.join("slides.tex"),
            "\\documentclass{beamer}\n\\begin{document}\n\\begin{frame}Hi\\end{frame}\n\\end{document}\n",
        )
        .unwrap();
    h.run_steps(3);
    h.get_by_label("Paper ▾").click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItemRadio, "Slides")
        .click();
    wait_for(&mut h, "target switch to slides.tex", |h| {
        let ws = h.state().project.as_ref().unwrap();
        ws.info.main == "slides.tex" && ws.info.config.engine == lemmata_project::Engine::Xelatex
    });
}

#[test]
fn notification_center_logs_notices_and_clears_unread_badge() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, _project) = minimal_project(tmp.path(), true, "");
    h.run_steps(2);
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        ws.notice_log.clear();
        ws.unread_notices = 0;
        ws.notice("First test notice", crate::workspace::Tone::Info);
        ws.notice("Second test notice", crate::workspace::Tone::Ok);
    }
    h.run_steps(2);
    assert_eq!(h.state().project.as_ref().unwrap().unread_notices, 2);
    h.get_by_label("Notifications").click();
    h.run_steps(2);
    assert_eq!(h.state().project.as_ref().unwrap().unread_notices, 0);
    assert!(h.query_by_label("First test notice").is_some());
    assert!(
        h.query_all_by_label("Second test notice").count() >= 1,
        "Second test notice should be listed in the notification center"
    );
    h.get_by_label("Clear").click();
    h.run_steps(2);
    assert!(h.state().project.as_ref().unwrap().notice_log.is_empty());
}

#[test]
fn toolbar_menu_switches_in_one_click_and_tree_click_takes_focus() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, _project) = minimal_project(tmp.path(), true, "");
    h.run_steps(2);
    // Open Menu::Main, then switch to Menu::Compile in a single click.
    h.get_by_label("Project menu").click();
    h.run_steps(2);
    assert!(matches!(
        h.state().project.as_ref().unwrap().menu,
        Some(crate::workspace::Menu::Main(_))
    ));
    h.get_by_label("Compile options").click();
    h.run_steps(2);
    assert!(
        matches!(
            h.state().project.as_ref().unwrap().menu,
            Some(crate::workspace::Menu::Compile(_))
        ),
        "Switching toolbar dropdowns must work in one click"
    );
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    // Focus editor, then click a tree row: F2 must open file-tree Rename, not stay trapped in editor.
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::TreeItem, "main.tex")
        .click();
    h.run_steps(2);
    h.key_press(egui::Key::F2);
    wait_for(&mut h, "tree rename dialog", |h| {
        h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Rename main.tex")
            .is_some()
    });
}

#[test]
fn bug019_open_project_as_leaves_dirty_project_before_swapping_generation() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, project_a) = minimal_project(tmp.path(), true, "");
    let project_b = tmp.path().join("other");
    std::fs::create_dir_all(&project_b).unwrap();
    std::fs::write(
        project_b.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nProject B\n\\end{document}\n",
    )
    .unwrap();

    // Autosave on: open_project_as while Project A has unsaved edits must leave/save A
    // before shell.open_project advances the generation to B.
    h.state_mut().settings.autosave_ms = 60_000.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex")
        .type_text("% edit in A before switch");
    h.run_steps(2);
    assert!(
        h.state()
            .project
            .as_ref()
            .unwrap()
            .saves
            .buffers
            .is_dirty("main.tex")
    );

    let b_str = project_b.to_string_lossy().into_owned();
    h.state_mut().open_project_as(b_str, Some(true));
    wait_for(&mut h, "project B to open after saving A", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.info.name == "other" && ws.tabs.editors.contains_key("main.tex"))
    });
    assert!(
        std::fs::read_to_string(project_a.join("main.tex"))
            .unwrap()
            .contains("% edit in A before switch")
    );
    assert!(h.state().leaving.is_none());
    assert!(h.state().quit == Quit::No);

    // Autosave off + Cancel: shell generation must stay on B so subsequent Ctrl+S works.
    h.state_mut().settings.autosave_ms = 0.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex").type_text("% stay in B");
    h.run_steps(2);
    let gen_b = h.state().project.as_ref().unwrap().project;
    let a_str = project_a.to_string_lossy().into_owned();
    h.state_mut().open_project_as(a_str, Some(true));
    wait_for(
        &mut h,
        "close prompt when switching with autosave off",
        |h| {
            matches!(h.state().quit, Quit::Asking(..))
                && h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Close the project?")
                    .is_some()
        },
    );
    assert_eq!(h.state().backend.shell.current_project(), gen_b);
    h.get_by_label("Cancel").click();
    h.run_steps(2);
    assert!(h.state().leaving.is_none());
    assert!(h.state().quit == Quit::No);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    wait_for(&mut h, "saving B after cancelling switch", |_| {
        std::fs::read_to_string(project_b.join("main.tex")).is_ok_and(|t| t.contains("% stay in B"))
    });
}

#[test]
fn bug019_quit_saving_recovers_to_asking_when_file_write_panics() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, _project) = minimal_project(tmp.path(), true, "");
    h.state_mut().settings.autosave_ms = 60_000.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex")
        .type_text("% write will panic");
    h.run_steps(2);

    // Path 1: worker panics during FileWritten while in Quit::Saving.
    {
        let app = h.state_mut();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .write_panicking(backend, "main.tex");
        app.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})));
        assert!(app.quit == Quit::Saving);
        assert!(app.leaving.is_some());
    }
    wait_for(&mut h, "Quit::Saving to recover to Quit::Asking", |h| {
        matches!(h.state().quit, Quit::Asking(_, Some(_)))
            && h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Close the project?")
                .is_some()
    });
    {
        let ws = h.state().project.as_ref().unwrap();
        assert!(!ws.writing(), "in_flight must drain after panic");
        assert!(ws.saves.buffers.failed.contains(&"main.tex".into()));
        assert!(ws.saves.buffers.is_dirty("main.tex"));
    }
    h.get_by_label("Cancel").click();
    h.run_steps(2);
    assert!(h.state().quit == Quit::No);
    assert!(h.state().leaving.is_none());

    // Path 2: safety net reconciles an orphaned in_flight entry with no active worker.
    {
        let app = h.state_mut();
        app.project.as_mut().unwrap().saves.buffers.failed.clear();
        app.project
            .as_mut()
            .unwrap()
            .mark_orphaned_in_flight("main.tex");
        app.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})));
        assert!(app.quit == Quit::Saving);
    }
    wait_for(
        &mut h,
        "orphaned in_flight to recover to Quit::Asking",
        |h| {
            matches!(h.state().quit, Quit::Asking(_, Some(_)))
                && h.query_by_role_and_label(egui::accesskit::Role::Dialog, "Close the project?")
                    .is_some()
        },
    );
    h.get_by_label("Close without saving").click();
    h.run_steps(2);
    assert!(h.state().project.is_none());
    assert!(h.state().quit == Quit::No);
    assert!(h.state().leaving.is_none());
}

#[test]
fn bug024_async_background_tab_edits_mark_buffer_dirty_immediately() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, project) = minimal_project(tmp.path(), true, "");
    std::fs::write(project.join("other.tex"), "Other tab\n").unwrap();
    h.state_mut().settings.autosave_ms = 0.0;
    {
        let app = h.state_mut();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .open_file(backend, "other.tex");
    }
    wait_for(&mut h, "other.tex to open and become active", |h| {
        h.state().project.as_ref().is_some_and(|ws| {
            ws.tabs.active.as_deref() == Some("other.tex")
                && ws.tabs.editors.contains_key("other.tex")
        })
    });

    // 1. paste_image landing on background tab `main.tex`.
    {
        let app = h.state_mut();
        let backend = &app.backend;
        let img = egui::ColorImage::filled([2, 2], egui::Color32::RED);
        app.project
            .as_mut()
            .unwrap()
            .paste_image(backend, "main.tex", &img);
    }
    wait_for(&mut h, "paste_image to update background main.tex", |h| {
        h.state().project.as_ref().is_some_and(|ws| {
            ws.tabs.editors["main.tex"]
                .doc
                .text()
                .contains("\\includegraphics")
        })
    });
    {
        let ws = h.state().project.as_ref().unwrap();
        assert_eq!(ws.tabs.active.as_deref(), Some("other.tex"));
        assert!(
            ws.saves.buffers.is_dirty("main.tex"),
            "background tab must be marked dirty immediately after paste_image"
        );
    }
    {
        let app = h.state_mut();
        let settings = app.settings.clone();
        app.project
            .as_mut()
            .unwrap()
            .save_all(&app.backend, &settings);
    }
    wait_for(&mut h, "pasted image edit saved to disk", |h| {
        !h.state().project.as_ref().unwrap().writing()
            && !h
                .state()
                .project
                .as_ref()
                .unwrap()
                .saves
                .buffers
                .is_dirty("main.tex")
    });
    assert!(
        std::fs::read_to_string(project.join("main.tex"))
            .unwrap()
            .contains("\\includegraphics")
    );

    // 2. drop_figures landing on background tab `main.tex`.
    let ext_png = tmp.path().join("dropped.png");
    image::RgbaImage::new(2, 2).save(&ext_png).unwrap();
    {
        let app = h.state_mut();
        let backend = &app.backend;
        app.project.as_mut().unwrap().drop_figures(
            backend,
            "main.tex",
            vec![ext_png.to_string_lossy().into_owned()],
            0,
        );
    }
    wait_for(&mut h, "drop_figures to update background main.tex", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.tabs.editors["main.tex"].doc.text().contains("dropped"))
    });
    {
        let ws = h.state().project.as_ref().unwrap();
        assert_eq!(ws.tabs.active.as_deref(), Some("other.tex"));
        assert!(
            ws.saves.buffers.is_dirty("main.tex"),
            "background tab must be marked dirty immediately after drop_figures"
        );
    }
    {
        let app = h.state_mut();
        let settings = app.settings.clone();
        app.project
            .as_mut()
            .unwrap()
            .save_all(&app.backend, &settings);
    }
    wait_for(&mut h, "dropped figure edit saved to disk", |h| {
        !h.state().project.as_ref().unwrap().writing()
            && !h
                .state()
                .project
                .as_ref()
                .unwrap()
                .saves
                .buffers
                .is_dirty("main.tex")
    });
    assert!(
        std::fs::read_to_string(project.join("main.tex"))
            .unwrap()
            .contains("dropped")
    );

    // 3. NoticeAction::PasteAsText landing on background tab `main.tex`.
    {
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        let current = ws.tabs.editors["main.tex"].doc.text();
        let prefix = current.lines().next().unwrap().to_owned();
        ws.notice_action(
            backend,
            &settings,
            workspace::NoticeAction::PasteAsText(
                "main.tex".into(),
                0,
                prefix,
                "% pasted-as-text".into(),
            ),
        );
        assert_eq!(ws.tabs.active.as_deref(), Some("other.tex"));
        assert!(
            ws.tabs.editors["main.tex"]
                .doc
                .text()
                .starts_with("% pasted-as-text")
        );
        assert!(
            ws.saves.buffers.is_dirty("main.tex"),
            "background tab must be marked dirty immediately after PasteAsText"
        );
    }

    // Save PasteAsText edit first, then test 4. format_document (apply_formatted) on background tab.
    {
        let app = h.state_mut();
        let settings = app.settings.clone();
        app.project
            .as_mut()
            .unwrap()
            .save_all(&app.backend, &settings);
    }
    wait_for(&mut h, "PasteAsText edit saved", |h| {
        !h.state().project.as_ref().unwrap().writing()
            && !h
                .state()
                .project
                .as_ref()
                .unwrap()
                .saves
                .buffers
                .is_dirty("main.tex")
    });
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        let before = ws.tabs.editors["main.tex"].doc.text();
        // Stale format result is ignored and leaves tab clean.
        assert!(!ws.apply_formatted("main.tex", "stale", "ignored"));
        assert!(!ws.saves.buffers.is_dirty("main.tex"));
        // Identical format result leaves tab clean.
        assert!(ws.apply_formatted("main.tex", &before, &before));
        assert!(!ws.saves.buffers.is_dirty("main.tex"));
        // Changed format result on background tab marks it dirty immediately.
        let formatted = format!("{before}% formatted\n");
        assert!(ws.apply_formatted("main.tex", &before, &formatted));
        assert_eq!(ws.tabs.active.as_deref(), Some("other.tex"));
        assert!(
            ws.saves.buffers.is_dirty("main.tex"),
            "background tab must be marked dirty immediately after format_document"
        );
    }

    // Switching back to main.tex after saving must not spuriously re-dirty it.
    {
        let app = h.state_mut();
        let settings = app.settings.clone();
        app.project
            .as_mut()
            .unwrap()
            .save_all(&app.backend, &settings);
    }
    wait_for(&mut h, "formatted edit saved", |h| {
        !h.state().project.as_ref().unwrap().writing()
            && !h
                .state()
                .project
                .as_ref()
                .unwrap()
                .saves
                .buffers
                .is_dirty("main.tex")
    });
    assert!(
        std::fs::read_to_string(project.join("main.tex"))
            .unwrap()
            .contains("% formatted")
    );
    {
        let app = h.state_mut();
        let backend = &app.backend;
        app.project.as_mut().unwrap().open_file(backend, "main.tex");
    }
    h.run_steps(3);
    assert!(
        !h.state()
            .project
            .as_ref()
            .unwrap()
            .saves
            .buffers
            .is_dirty("main.tex")
    );

    // 5. With autosave enabled, a background-tab edit schedules a deadline and autosaves
    // automatically without ever switching back to that tab.
    h.state_mut().settings.autosave_ms = 50.0;
    {
        let app = h.state_mut();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .open_file(backend, "other.tex");
    }
    h.run_steps(2);
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        assert_eq!(ws.tabs.active.as_deref(), Some("other.tex"));
        let before = ws.tabs.editors["main.tex"].doc.text();
        let formatted = format!("{before}% autosaved-background\n");
        assert!(ws.apply_formatted("main.tex", &before, &formatted));
        assert!(ws.saves.buffers.is_dirty("main.tex"));
        assert!(
            ws.saves.buffers.next_deadline().is_some(),
            "background edit must schedule an autosave deadline when autosave_ms > 0"
        );
    }
    wait_for(&mut h, "background edit autosaved to disk", |h| {
        !h.state()
            .project
            .as_ref()
            .unwrap()
            .saves
            .buffers
            .is_dirty("main.tex")
            && std::fs::read_to_string(project.join("main.tex"))
                .is_ok_and(|t| t.contains("% autosaved-background"))
    });
    assert_eq!(
        h.state().project.as_ref().unwrap().tabs.active.as_deref(),
        Some("other.tex")
    );
}

#[test]
fn bug075_insert_citation_marks_clean_file_dirty_before_unsaved_check() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, project) = minimal_project(tmp.path(), true, "");
    h.state_mut().settings.autosave_ms = 0.0;
    h.run_steps(2);
    let saw_citation_on_disk = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let callback_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        assert!(ws.saves.buffers.unsaved().is_empty());
        ws.insert_citation(&["knuth1984".into()]);
        // Immediately (before any UI frame runs), unsaved() must include main.tex so
        // cite_from_zotero writes it to disk before running sync_zotero.
        assert_eq!(ws.saves.buffers.unsaved(), vec!["main.tex"]);
        assert!(
            ws.tabs.editors["main.tex"]
                .doc
                .text()
                .contains("\\cite{knuth1984}")
        );
        for p in ws.saves.buffers.unsaved() {
            ws.write(backend, &p, &settings);
        }
        let main_path = project.join("main.tex");
        let saw = saw_citation_on_disk.clone();
        let ran = callback_ran.clone();
        ws.saves.after_writes.push(Box::new(move |_, _| {
            let on_disk =
                std::fs::read_to_string(&main_path).is_ok_and(|t| t.contains("\\cite{knuth1984}"));
            saw.store(on_disk, std::sync::atomic::Ordering::SeqCst);
            ran.store(true, std::sync::atomic::Ordering::SeqCst);
        }));
    }
    wait_for(
        &mut h,
        "after_writes callback runs after citation save",
        |_| callback_ran.load(std::sync::atomic::Ordering::SeqCst),
    );
    assert!(
        saw_citation_on_disk.load(std::sync::atomic::Ordering::SeqCst),
        "after_writes (sync_zotero) must observe the newly cited key already written on disk"
    );
    h.run_steps(3);
    assert!(
        !h.state()
            .project
            .as_ref()
            .unwrap()
            .saves
            .buffers
            .is_dirty("main.tex"),
        "saved citation must stay clean after subsequent frames"
    );
}

#[test]
fn bug019_concurrent_writes_panic_with_slow_unrelated_job_still_recovers() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, project) = minimal_project(tmp.path(), true, "");
    std::fs::write(project.join("other.tex"), "Initial other\n").unwrap();
    h.state_mut().settings.autosave_ms = 60_000.0;
    {
        let app = h.state_mut();
        let backend = &app.backend;
        app.project
            .as_mut()
            .unwrap()
            .open_file(backend, "other.tex");
    }
    wait_for(&mut h, "other.tex open", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.tabs.editors.contains_key("other.tex"))
    });

    // Dirty both `main.tex` and `other.tex`.
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        let now = std::time::Instant::now();
        ws.tabs
            .editors
            .get_mut("main.tex")
            .unwrap()
            .doc
            .replace_all("% main panics\n");
        ws.tabs.editors.get_mut("main.tex").unwrap().mark_reported();
        ws.saves.buffers.edit("main.tex", now, 60_000);
        ws.tabs
            .editors
            .get_mut("other.tex")
            .unwrap()
            .doc
            .replace_all("% other saves\n");
        ws.tabs
            .editors
            .get_mut("other.tex")
            .unwrap()
            .mark_reported();
        ws.saves.buffers.edit("other.tex", now, 60_000);
    }

    // Start a slow unrelated `spawn_project` job so `pending_project_jobs` stays > 0.
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let generation = h.state().project.as_ref().unwrap().project;
    h.state().backend.spawn_project(generation, move |_| {
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
        Msg::Done(Ok(()))
    });

    // Start panicking write for `main.tex` and normal write for `other.tex`, then leave.
    {
        let app = h.state_mut();
        let settings = app.settings.clone();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.write_panicking(backend, "main.tex");
        ws.write(backend, "other.tex", &settings);
        app.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})));
        assert!(app.quit == Quit::Saving);
    }

    // Without releasing the slow unrelated job, `JobGuard` must immediately fail `main.tex`
    // while `other.tex` saves cleanly and `Quit::Saving` transitions to `Quit::Asking`.
    wait_for(
        &mut h,
        "Quit::Asking listing only main.tex while unrelated job still runs",
        |h| matches!(h.state().quit, Quit::Asking(_, Some(_))),
    );
    assert!(
        h.state().backend.pending_project_jobs(generation) >= 1,
        "recovery must not wait for unrelated spawn_project jobs"
    );
    match &h.state().quit {
        Quit::Asking(files, Some(why)) => {
            assert_eq!(files, &vec!["main.tex".to_owned()]);
            assert_eq!(why, "main.tex");
        }
        _ => panic!("expected Quit::Asking for main.tex only"),
    }
    assert!(
        std::fs::read_to_string(project.join("other.tex"))
            .unwrap()
            .contains("% other saves"),
        "concurrent valid write must still succeed"
    );

    let _ = release_tx.send(());
    wait_for(&mut h, "slow job drained", |h| {
        h.state().backend.pending_project_jobs(generation) == 0
    });
}

#[test]
fn bug019_untrusted_switch_direct_opened_and_undispatchable_dirty() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, project_a) = minimal_project(tmp.path(), true, "");
    let project_b = tmp.path().join("untrusted_b");
    std::fs::create_dir_all(&project_b).unwrap();
    std::fs::write(
        project_b.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nUntrusted B\n\\end{document}\n",
    )
    .unwrap();

    // 1. Untrusted switch while A is dirty: Trust dialog appears without closing A or
    // swapping shell generation; Escape/Cancel keeps A open and clears `open_file_after`.
    h.state_mut().settings.autosave_ms = 60_000.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex")
        .type_text("% edit in A before untrusted switch");
    h.run_steps(2);
    let gen_a = h.state().project.as_ref().unwrap().project;
    let b_str = project_b.to_string_lossy().into_owned();
    h.state_mut().open_file_after = Some("sec.tex".into());
    h.state_mut().open_project_as(b_str.clone(), None);
    wait_for(&mut h, "trust dialog over dirty A", |h| {
        matches!(h.state().dialog, Some(Dialog::Trust(_)))
            && h.query_by_label("Open restricted").is_some()
    });
    assert_eq!(h.state().backend.shell.current_project(), gen_a);
    assert_eq!(
        h.state().project.as_ref().unwrap().info.name,
        "paper",
        "Project A must stay open while Trust dialog is shown"
    );
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert!(h.state().dialog.is_none());
    assert!(
        h.state().open_file_after.is_none(),
        "cancelling Trust dialog must clear pending open_file_after"
    );
    assert_eq!(h.state().project.as_ref().unwrap().info.name, "paper");

    // Now accept "Open restricted": A must save to disk before B opens in restricted mode.
    h.state_mut().open_project_as(b_str, None);
    wait_for(&mut h, "trust dialog reopened", |h| {
        h.query_by_label("Open restricted").is_some()
    });
    h.get_by_label("Open restricted").click();
    wait_for(&mut h, "untrusted B opened after A saved", |h| {
        h.state().project.as_ref().is_some_and(|ws| {
            ws.info.name == "untrusted_b" && ws.tabs.editors.contains_key("main.tex")
        })
    });
    assert!(!h.state().project.as_ref().unwrap().trusted);
    assert!(
        std::fs::read_to_string(project_a.join("main.tex"))
            .unwrap()
            .contains("% edit in A before untrusted switch")
    );

    // 2. Direct Msg::Opened arrival while B is open with unsaved edits and Quit::Saving:
    // must tear down B cleanly without deadlocking.
    let a_str = project_a.to_string_lossy().into_owned();
    let next_gen = h.state().backend.next_project();
    h.state_mut().open_generation = next_gen;
    h.state_mut().open_trusted = true;
    let analysis = h
        .state()
        .backend
        .shell
        .open_project(next_gen, a_str.clone(), true)
        .unwrap();
    {
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.saves
            .buffers
            .edit("main.tex", std::time::Instant::now(), 0);
        app.quit = Quit::Saving;
        app.leaving = Some((LEAVE_PROJECT, Leaving::Then(Box::new(|_| {}))));
        let ctx = app.backend.ctx().clone();
        app.on_msg(
            &ctx,
            Msg::Project(next_gen, Box::new(Msg::Opened(a_str.clone(), Ok(analysis)))),
        );
    }
    assert_eq!(h.state().project.as_ref().unwrap().info.name, "paper");
    assert!(h.state().quit == Quit::No);
    assert!(h.state().leaving.is_none());

    // 3. Undispatchable dirty buffer (no open editor) must not wedge `Quit::Saving`, and
    // calling `open_project_as` while already leaving must not stack `Dialog::Trust`.
    {
        let app = h.state_mut();
        app.settings.autosave_ms = 60_000.0;
        app.project
            .as_mut()
            .unwrap()
            .saves
            .buffers
            .dirty
            .insert("ghost.tex".into());
        app.leave(LEAVE_PROJECT, Leaving::Then(Box::new(|_| {})));
        assert!(app.quit == Quit::Saving);
    }
    wait_for(
        &mut h,
        "undispatchable dirty buffer recovers to Asking",
        |h| matches!(h.state().quit, Quit::Asking(ref f, Some(_)) if f == &vec!["ghost.tex".to_owned()]),
    );
    let untrusted_c = tmp.path().join("untrusted_c");
    std::fs::create_dir_all(&untrusted_c).unwrap();
    h.state_mut()
        .open_project_as(untrusted_c.to_string_lossy().into_owned(), None);
    assert!(
        h.state().dialog.is_none(),
        "open_project_as while leaving must not stack Dialog::Trust"
    );

    // 4. Direct Msg::Opened during Quit::Closing must be ignored (no new workspace opened).
    {
        let app = h.state_mut();
        app.teardown_project();
        app.quit = Quit::Closing;
        app.leaving = None;
        let gen_close = app.backend.next_project();
        app.open_generation = gen_close;
        let analysis = app
            .backend
            .shell
            .open_project(gen_close, a_str.clone(), true)
            .unwrap();
        let ctx = app.backend.ctx().clone();
        app.on_msg(
            &ctx,
            Msg::Project(gen_close, Box::new(Msg::Opened(a_str, Ok(analysis)))),
        );
    }
    assert!(h.state().project.is_none());
}

#[test]
fn bug021_tab_menu_close_to_right_survives_external_tab_deletion_live() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, project) = minimal_project(tmp.path(), true, "");
    std::fs::write(project.join("b.tex"), "B\n").unwrap();
    std::fs::write(project.join("c.tex"), "C\n").unwrap();
    {
        let app = h.state_mut();
        let backend = &app.backend;
        let ws = app.project.as_mut().unwrap();
        ws.open_file(backend, "b.tex");
        ws.open_file(backend, "c.tex");
    }
    wait_for(&mut h, "all three tabs open", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.tabs.list.len() == 3)
    });

    // Case 1: Menu::Tab opened on `main.tex`, then every tab disappears before menu renders.
    let anchor = egui::Rect::from_min_size(egui::pos2(100.0, 60.0), egui::vec2(80.0, 24.0));
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        ws.tabs.list.clear();
        ws.menu = Some(workspace::Menu::Tab("main.tex".into(), anchor));
    }
    h.run_steps(2);
    assert!(h.query_by_label("Close to the right").is_some());

    // Case 2: `main.tex` is gone while `b.tex` and `c.tex` remain open; "Close to the right"
    // must remain disabled and must not target `c.tex` via an `unwrap_or(0)` fallback.
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        ws.tabs.list = vec!["b.tex".into(), "c.tex".into()];
        ws.menu = Some(workspace::Menu::Tab("main.tex".into(), anchor));
    }
    h.run_steps(2);
    h.get_by_label("Close to the right").click();
    h.run_steps(2);
    assert_eq!(
        h.state().project.as_ref().unwrap().tabs.list,
        vec!["b.tex".to_owned(), "c.tex".to_owned()],
        "missing tab must never close unrelated tabs to the right of index 0"
    );
}

#[test]
fn bug024_symbol_palette_insert_marks_buffer_dirty_immediately() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, _project) = minimal_project(tmp.path(), true, "");
    h.state_mut().settings.autosave_ms = 0.0;
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Symbols").click();
    h.run_steps(4);
    h.get_by_label("\\alpha").click();
    h.step();
    let ws = h.state().project.as_ref().unwrap();
    assert!(ws.tabs.editors["main.tex"].doc.text().contains("\\alpha"));
    assert!(
        ws.saves.buffers.is_dirty("main.tex"),
        "symbol palette insert must mark active buffer dirty in the same frame"
    );
}

#[test]
fn bug068_cancelling_trust_dialog_does_not_leak_open_file_after_to_next_project() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj_untrusted = tmp.path().join("untrusted_a");
    let proj_trusted = tmp.path().join("trusted_b");
    for dir in [&proj_untrusted, &proj_trusted] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nMain\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(dir.join("sec.tex"), "\\section{Secret}\n").unwrap();
    }
    let d = dirs(tmp.path());
    let mut settings = Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    };
    settings.set_trust(canonical_str(&proj_trusted), Some(true));
    settings.save(&d).unwrap();
    let mut h = app(tmp.path());
    h.run_steps(2);

    // Opening an untrusted project with a pending `open_file_after` shows Dialog::Trust.
    h.state_mut().open_file_after = Some("sec.tex".into());
    h.state_mut()
        .open_project_as(proj_untrusted.to_string_lossy().into_owned(), None);
    wait_for(&mut h, "trust dialog visible", |h| {
        matches!(h.state().dialog, Some(Dialog::Trust(_)))
            && h.query_by_label("Open restricted").is_some()
    });
    // Cancelling the Trust dialog must clear `open_file_after`.
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert!(h.state().dialog.is_none());
    assert!(h.state().open_file_after.is_none());

    // Opening another trusted project must open its `main.tex`, NOT the leaked `sec.tex`.
    h.state_mut()
        .open_project(proj_trusted.to_string_lossy().into_owned());
    wait_for(&mut h, "trusted project opened", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.tabs.editors.contains_key("main.tex"))
    });
    assert_eq!(
        h.state().project.as_ref().unwrap().tabs.active.as_deref(),
        Some("main.tex")
    );
}

#[test]
fn bug069_tex_status_panic_exits_first_run_spinner_and_shows_error() {
    let tmp = crate::testing::tempdir().unwrap();
    let mut h = app(tmp.path());
    // Wait for the real startup `tex_status` probe to finish so it cannot race our test.
    wait_for(&mut h, "initial tex probe drained", |h| {
        h.state().tex.is_some()
    });
    // Simulate fresh-install waiting state before `Msg::Tex` arrives, then a background panic.
    {
        let a = h.state_mut();
        a.welcome = Some(0);
        a.project = None;
        a.tex = None;
        a.onboarding = None;
        a.checking = true;
        let ctx = a.backend.ctx().clone();
        a.on_msg(&ctx, Msg::Done(Err(crate::backend::PANIC_MESSAGE.into())));
    }
    h.run_steps(2);
    assert!(
        !h.state().checking,
        "checking must clear so the startup spinner exits"
    );
    assert_eq!(
        h.state().open_error.as_deref(),
        Some(crate::backend::PANIC_MESSAGE)
    );
    assert!(
        h.query_by_label_contains("internal error").is_some(),
        "library error banner must be visible instead of hanging on the spinner"
    );
}

#[test]
fn bug072_cancelling_open_folder_from_welcome_keeps_welcome_open() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let mut h = app(tmp.path());
    {
        let a = h.state_mut();
        a.welcome = Some(3);
        a.settings.first_run_done = false;
        a.tex = Some(lemmata_shell::TexStatus {
            detection: crate::testing::detection(),
            os: lemmata_tex::os::OsInfo {
                family: lemmata_tex::os::Family::Arch,
                name: "Linux".into(),
            },
            instructions: Default::default(),
        });
        a.checking = false;
    }
    h.run_steps(2);
    // Cancelling the native folder picker sends `Picked(ProjectFolder, None)` -> Welcome stays.
    let ctx = h.state().backend.ctx().clone();
    h.state_mut()
        .on_msg(&ctx, Msg::Picked(Pick::ProjectFolder, None));
    h.run_steps(2);
    assert_eq!(h.state().welcome, Some(3));
    assert!(!h.state().settings.first_run_done);

    // Picking an actual folder dismisses Welcome and marks first-run done.
    h.state_mut()
        .on_msg(&ctx, Msg::Picked(Pick::ProjectFolder, Some(proj)));
    h.run_steps(2);
    assert!(h.state().welcome.is_none());
    assert!(h.state().settings.first_run_done);
}

#[test]
fn bug158_on_exit_releases_app_dirs_cache_and_create_main_runs_off_ui_thread() {
    let tmp = crate::testing::tempdir().unwrap();
    let empty_proj = tmp.path().join("no_main_yet");
    std::fs::create_dir_all(&empty_proj).unwrap();
    let d = dirs(tmp.path());
    let mut settings = Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        relay_onboarding_seen: true,
        ..Settings::default()
    };
    settings.set_trust(canonical_str(&empty_proj), Some(true));
    settings.save(&d).unwrap();
    let mut h = app(tmp.path());
    h.run_steps(2);

    // Trigger CreateMain: it must dispatch asynchronously via `backend.spawn`, then open.
    let ctx = h.state().backend.ctx().clone();
    h.state_mut().on_library(
        &ctx,
        library::Action::CreateMain(empty_proj.to_string_lossy().into_owned()),
    );
    wait_for(&mut h, "main.tex created and project opened", |h| {
        empty_proj.join("main.tex").exists()
            && h.state()
                .project
                .as_ref()
                .is_some_and(|ws| ws.info.name == "no_main_yet")
    });

    // `on_exit` must flush settings and release `self.dirs.cache` (not `Dirs::system().cache`).
    let ctx = h.state().backend.ctx().clone();
    h.state_mut().save_settings(&ctx);
    assert!(h.state().settings_dirty.is_some());
    eframe::App::on_exit(h.state_mut());
    assert!(h.state().settings_dirty.is_none());
}

#[test]
fn ov11_switch_project_saves_dirty_project_before_opening_recent() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, project_a) = minimal_project(tmp.path(), true, "");
    let project_b = tmp.path().join("paper_b");
    std::fs::create_dir_all(&project_b).unwrap();
    std::fs::write(
        project_b.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nProject B\n\\end{document}\n",
    )
    .unwrap();
    let b_str = project_b.to_string_lossy().into_owned();
    {
        let a = h.state_mut();
        a.settings.set_trust(canonical_str(&project_b), Some(true));
        a.settings.autosave_ms = 60_000.0;
        a.recents.remember(&b_str, now_ms() - 10_000.0);
    }
    h.run_steps(2);
    // Dirty project A, then trigger project switching to B.
    h.get_by_label("Text of main.tex").click();
    h.run_steps(2);
    h.get_by_label("Text of main.tex")
        .type_text("% saved before switch");
    h.run_steps(2);
    h.state_mut().open_project(b_str);
    wait_for(&mut h, "switched to paper_b", |h| {
        h.state()
            .project
            .as_ref()
            .is_some_and(|ws| ws.info.name == "paper_b" && ws.tabs.editors.contains_key("main.tex"))
    });
    assert!(
        std::fs::read_to_string(project_a.join("main.tex"))
            .unwrap()
            .contains("% saved before switch"),
        "switching projects must flush unsaved edits in the outgoing project"
    );
}

#[test]
fn ai_panel_header_and_composer_never_overlap() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut h, _project) = minimal_project(tmp.path(), true, "");
    {
        let a = h.state_mut();
        a.settings.ai.enabled = true;
        let mut claude =
            lemmata_ai::AiProfile::preset("claude-1", lemmata_ai::ProviderKind::ClaudeCode);
        claude.name = "Claude Code".into();
        a.settings.ai.profiles = vec![claude];
        a.settings.ai.active_profile = Some("claude-1".into());
        a.settings.sidebar_open = true;
        if let Some(ws) = a.project.as_mut() {
            ws.panels.side_panel = crate::workspace::panels::SidePanel::Ai;
        }
    }
    h.run_steps(3);

    let new_btn = h.get_by_label("New thread").rect();
    let hist_btn = h.get_by_label("Thread history").rect();
    let close_btn = h.get_by_label("Close AI panel").rect();
    assert!(
        new_btn.width() <= 30.0 && hist_btn.width() <= 30.0 && close_btn.width() <= 30.0,
        "header actions must be compact icon buttons: new={new_btn:?} hist={hist_btn:?} close={close_btn:?}"
    );
    assert!(
        new_btn.right() <= hist_btn.left() && hist_btn.right() <= close_btn.left(),
        "header actions must not overlap: new={new_btn:?} hist={hist_btn:?} close={close_btn:?}"
    );

    let attach_btn = h.get_by_label("Attach PDF page or build errors").rect();
    assert!(
        attach_btn.width() <= 30.0,
        "attach button must be a compact icon button, got {attach_btn:?}"
    );
    let send_btn = h.get_by_label("Send").rect();
    assert!(
        send_btn.bottom() > 700.0,
        "composer must stay anchored near the bottom of the sidebar, got {send_btn:?}"
    );

    if let Ok(dir) = std::env::var("LEMMATA_AI_PREVIEW_DIR") {
        let _ = std::fs::create_dir_all(&dir);
        let img = h.render().unwrap();
        img.save(std::path::Path::new(&dir).join("ai-panel.png"))
            .unwrap();
    }
}

/// A project with the AI panel open and one thread of `messages`, `streaming` as given.
fn ai_panel_with_thread(
    tmp: &std::path::Path,
    messages: Vec<lemmata_ai::Message>,
    streaming: bool,
) -> Harness<'static, App> {
    let (mut h, _project) = minimal_project(tmp, true, "");
    {
        let a = h.state_mut();
        a.settings.ai.enabled = true;
        let mut claude =
            lemmata_ai::AiProfile::preset("claude-1", lemmata_ai::ProviderKind::ClaudeCode);
        claude.name = "Claude Code".into();
        a.settings.ai.profiles = vec![claude];
        a.settings.ai.active_profile = Some("claude-1".into());
        a.settings.sidebar_open = true;
        if let Some(ws) = a.project.as_mut() {
            ws.panels.side_panel = crate::workspace::panels::SidePanel::Ai;
            ws.ai.current_thread_mut().messages = messages;
            ws.ai.streaming = streaming;
        }
    }
    h.run_steps(4);
    h
}

#[test]
fn ai_panel_content_never_runs_past_the_panel() {
    let long_token = "A".repeat(240);
    let url = format!("https://example.org/{}", "segment/".repeat(40));
    let md = format!(
        "# Heading with a very long title that has to wrap inside the panel and not beyond it\n\n\
         A paragraph with **bold**, *italic*, `inline code`, a [link](https://example.org) and a \
         token {long_token} that cannot break at a space, plus {url} as a bare url.\n\n\
         - a bullet item whose text is long enough that it wraps over several lines in a narrow sidebar {long_token}\n\
         1. a numbered item {url}\n\n\
         > a quote {long_token}\n\n\
         ```tex\n\\newcommand{{\\verylongmacroname}}[1]{{\\textbf{{{long_token}}}}}\n```\n"
    );
    let mut user = lemmata_ai::Message::user(format!("question {long_token}"), Vec::new());
    user.text.push_str(" end");
    let mut asst = lemmata_ai::Message::assistant();
    asst.text = md;
    asst.tool_calls.push(lemmata_ai::ToolCallEntry {
        id: "t1".into(),
        name: "read_file".into(),
        summary: format!("Read {}", "directory/".repeat(40)),
        args_preview: String::new(),
        output_preview: String::new(),
        status: lemmata_ai::ToolCallStatus::Done,
    });
    asst.checkpoint = Some(lemmata_ai::Checkpoint {
        id: "cp".into(),
        label: "12 file(s) changed in this one turn".into(),
        files: Default::default(),
    });
    let tmp = crate::testing::tempdir().unwrap();
    let mut h = ai_panel_with_thread(tmp.path(), vec![user, asst], false);

    // The dock button is the rightmost control of every panel header.
    let panel_right = h.get_by_label("Panel position").rect().right();
    let mut over = Vec::new();
    fn walk(node: &egui_kittest::Node<'_>, limit: f32, over: &mut Vec<String>) {
        use egui_kittest::kittest::NodeT as _;
        if let Some(b) = node.accesskit_node().raw_bounds()
            && b.x1 as f32 > limit + 0.5
            && b.x0 as f32 > limit - 400.0
            && (b.x0 as f32) < limit
        {
            over.push(format!(
                "{:?} {:?} reaches x={:.1}",
                node.accesskit_node().role(),
                node.accesskit_node().label(),
                b.x1
            ));
        }
        for c in node.children() {
            walk(&c, limit, over);
        }
    }
    walk(&h.root(), panel_right, &mut over);
    assert!(
        over.is_empty(),
        "content past the panel edge x={panel_right}: {over:#?}"
    );

    if let Ok(dir) = std::env::var("LEMMATA_AI_PREVIEW_DIR") {
        let _ = std::fs::create_dir_all(&dir);
        h.render()
            .unwrap()
            .save(std::path::Path::new(&dir).join("ai-panel-markdown.png"))
            .unwrap();
    }
}

#[test]
fn ai_panel_shows_a_throbber_row_only_while_streaming() {
    let tmp = crate::testing::tempdir().unwrap();
    let msgs = vec![
        lemmata_ai::Message::user("hello", Vec::new()),
        lemmata_ai::Message::assistant(),
    ];
    let mut h = ai_panel_with_thread(tmp.path(), msgs, true);
    assert!(
        h.query_all_by_label("Thinking…").next().is_some(),
        "an empty in-flight reply shows Thinking…"
    );
    crate::testing::assert_timer_schedules_repaint(&h, "the throbber animates");
    if let Ok(dir) = std::env::var("LEMMATA_AI_PREVIEW_DIR") {
        let _ = std::fs::create_dir_all(&dir);
        h.render()
            .unwrap()
            .save(std::path::Path::new(&dir).join("ai-panel-thinking.png"))
            .unwrap();
    }

    // First token arrives, then the turn ends: the row follows the state and then goes.
    {
        let ws = h.state_mut().project.as_mut().unwrap();
        ws.ai.current_thread_mut().messages[1].text = "Partial answer".into();
    }
    h.run_steps(3);
    assert!(h.query_all_by_label("Writing…").next().is_some());
    assert!(h.query_all_by_label("Thinking…").next().is_none());

    h.state_mut().project.as_mut().unwrap().ai.streaming = false;
    h.run_steps(3);
    assert!(h.query_all_by_label("Writing…").next().is_none());
    assert!(h.query_all_by_label("Thinking…").next().is_none());
}

#[test]
fn ai_panel_markdown_renders_in_both_themes() {
    let md = "## Fixing the build\n\nThe error comes from a **missing package**: `\\usepackage{amsmath}` is not loaded, \
              so *align* fails. See [the amsmath docs](https://ctan.org/pkg/amsmath).\n\n\
              1. Add the package to the preamble\n2. Rebuild with ~~pdflatex~~ `latexmk`\n\n\
              - Check the log\n  - nested detail\n- Done\n\n> Tip: keep the preamble short.\n\n---\n\n\
              ```latex\n\\usepackage{amsmath}\n```\n";
    let mut asst = lemmata_ai::Message::assistant();
    asst.text = md.into();
    let tmp = crate::testing::tempdir().unwrap();
    let mut h = ai_panel_with_thread(
        tmp.path(),
        vec![
            lemmata_ai::Message::user("Why does align fail?", Vec::new()),
            asst,
        ],
        false,
    );
    for theme in ["light", "dark"] {
        h.state_mut().settings.theme = theme.into();
        h.run_steps(4);
        assert!(
            h.query_all_by_label("Insert").next().is_some(),
            "{theme}: code block actions"
        );
        if let Ok(dir) = std::env::var("LEMMATA_AI_PREVIEW_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            h.render()
                .unwrap()
                .save(std::path::Path::new(&dir).join(format!("ai-panel-md-{theme}.png")))
                .unwrap();
        }
    }
}

// ── lemmata-relay: the privacy card, the crash report and the Relay / Privacy section ────────

/// With `LEMMATA_RELAY_PREVIEW_DIR` set, saves a picture of the current screen there (for a look
/// at the new dialogs; the same hook the AI panel tests have).
fn relay_preview(h: &mut Harness<App>, name: &str) {
    if let Ok(dir) = std::env::var("LEMMATA_RELAY_PREVIEW_DIR") {
        let _ = std::fs::create_dir_all(&dir);
        h.render()
            .unwrap()
            .save(std::path::Path::new(&dir).join(format!("{name}.png")))
            .unwrap();
    }
}

/// A returning user without a project (the library shows), with these settings.
fn returning_user(root: &std::path::Path, relay: impl FnOnce(&mut Settings)) -> Dirs {
    let d = dirs(root);
    let mut settings = Settings {
        first_run_done: true,
        last_seen_version: env!("CARGO_PKG_VERSION").into(),
        ..Settings::default()
    };
    relay(&mut settings);
    settings.save(&d).unwrap();
    d
}

/// Waits for the privacy card (`label` is one of its buttons). Without TeX on the machine (the
/// macOS test runner) the TeX setup comes first: "Continue without compiling" gets past it, and
/// the card follows.
fn to_the_privacy_card(h: &mut Harness<App>, label: &str) {
    wait_for(h, "the privacy card or the TeX setup", |h| {
        h.query_by_label(label).is_some()
            || h.query_by_label("Continue without compiling").is_some()
    });
    if h.query_by_label(label).is_none() {
        h.get_by_label("Continue without compiling").click();
        wait_for(h, "the privacy card", |h| h.query_by_label(label).is_some());
    }
}

/// The macOS runner has no TeX, and there the card never came: the TeX setup's state stayed set
/// after "Continue without compiling", and the card waited for it to go. On Windows it came too
/// early instead, before the TeX check answered, and vanished under the TeX setup. Forced here,
/// so every OS runs this path, TeX installed or not.
#[test]
fn without_tex_the_privacy_card_follows_continue_without_compiling() {
    let tmp = crate::testing::tempdir().unwrap();
    returning_user(tmp.path(), |_| {});
    let mut h = app(tmp.path());
    // The real check first, so its answer cannot land after the one below.
    wait_for(&mut h, "the TeX check", |h| h.state().tex.is_some());
    // A check in flight: the card waits for its answer.
    h.state_mut().checking = true;
    h.run_steps(3);
    assert!(h.query_by_label("Keep everything offline").is_none());
    {
        let a = h.state_mut();
        let ctx = a.backend.ctx().clone();
        a.on_msg(&ctx, Msg::Tex(crate::screens::onboarding::tests::no_tex()));
    }
    wait_for(&mut h, "the TeX setup", |h| {
        h.query_by_label("Continue without compiling").is_some()
    });
    // Not on top of the TeX setup.
    h.run_steps(3);
    assert!(h.query_by_label("Keep everything offline").is_none());
    h.get_by_label("Continue without compiling").click();
    wait_for(&mut h, "the privacy card", |h| {
        h.query_by_label("Keep everything offline").is_some()
    });
}

#[test]
fn the_privacy_card_comes_once_and_keeping_everything_offline_ends_it() {
    let tmp = crate::testing::tempdir().unwrap();
    let d = returning_user(tmp.path(), |_| {});
    let mut h = app(tmp.path());
    to_the_privacy_card(&mut h, "Keep everything offline");
    assert!(
        h.query_all_by_label("Optional cloud tools — built so we can't see your work.")
            .next()
            .is_some()
    );
    // Both switches are off, and showing the card changed nothing yet.
    let s = &h.state().settings;
    assert!(!s.share_enabled && !s.crash_reporting_enabled && !s.relay_onboarding_seen);
    assert_eq!(h.state().relay_card, relay::Onboarding::default());
    relay_preview(&mut h, "privacy-card");

    h.get_by_label("Keep everything offline").click();
    h.run_steps(3);
    assert!(h.query_by_label("Keep everything offline").is_none());
    let saved = Settings::load(&d);
    assert!(saved.relay_onboarding_seen);
    assert!(!saved.share_enabled && !saved.crash_reporting_enabled);

    // The next start does not ask again.
    drop(h);
    let mut h = app(tmp.path());
    h.run_steps(5);
    assert!(h.query_by_label("Keep everything offline").is_none());
}

#[test]
fn saving_the_privacy_card_applies_each_switch_on_its_own() {
    let tmp = crate::testing::tempdir().unwrap();
    let d = returning_user(tmp.path(), |_| {});
    let mut h = app(tmp.path());
    to_the_privacy_card(&mut h, "Save");
    h.get_by_label("Ask before sending crash reports").click();
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(3);
    let saved = Settings::load(&d);
    assert!(saved.relay_onboarding_seen);
    assert!(saved.crash_reporting_enabled, "the ticked switch is on");
    assert!(!saved.share_enabled, "the other stays off");
}

#[test]
fn an_upgrade_that_already_answered_the_card_is_not_asked_again() {
    let tmp = crate::testing::tempdir().unwrap();
    returning_user(tmp.path(), |s| s.relay_onboarding_seen = true);
    let mut h = app(tmp.path());
    h.run_steps(5);
    assert!(h.query_by_label("Keep everything offline").is_none());
}

fn write_crash_report(d: &Dirs) -> std::path::PathBuf {
    let dir = crate::crash::log_dir(&d.data);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("crash-20261214-120000-0001-42.log");
    std::fs::write(
        &path,
        "Lemmata crash report\nversion: 4.6.0\nsystem: linux x86_64\ntime: t\nthread: main\nat: src/x.rs:1:1\nmessage: boom in /home/jane/thesis/main.tex\n\nbacktrace:\n   0: frame\n",
    )
    .unwrap();
    path
}

#[test]
fn a_crash_report_is_offered_only_when_crash_reports_are_on_and_never_sent_by_itself() {
    // Off (the default): the report stays on disk and nothing is shown.
    let tmp = crate::testing::tempdir().unwrap();
    let d = returning_user(tmp.path(), |s| s.relay_onboarding_seen = true);
    write_crash_report(&d);
    let mut h = app(tmp.path());
    h.run_steps(5);
    assert!(h.state().crash.is_none());
    assert!(h.query_by_label("Send crash report").is_none());
    drop(h);

    // On: the dialog offers it, with the payload hidden until asked and the paths scrubbed.
    let tmp = crate::testing::tempdir().unwrap();
    let d = returning_user(tmp.path(), |s| {
        s.relay_onboarding_seen = true;
        s.crash_reporting_enabled = true;
        // Nothing listens here: if the app sent by itself the state below would not stay Idle.
        s.relay_url = "http://127.0.0.1:9".into();
    });
    write_crash_report(&d);
    let mut h = app(tmp.path());
    wait_for(&mut h, "the crash dialog", |h| {
        h.query_by_label("Send crash report").is_some()
    });
    h.run_steps(3);
    assert_eq!(
        h.state().crash.as_ref().unwrap().state,
        relay::SendState::Idle
    );
    let json = h.state().crash.as_ref().unwrap().json.clone();
    assert!(json.contains("\"version\": \"4.6.0\"") && json.contains("\"target\""));
    assert!(
        !json.contains("jane"),
        "paths are removed before anything is shown: {json}"
    );
    assert!(h.query_by_label_contains("\"panic_location\"").is_none());
    h.get_by_label("Inspect exact payload").click();
    h.run_steps(3);
    assert!(
        h.query_by_label(&json).is_some(),
        "the inspected text is the sent text"
    );
    relay_preview(&mut h, "crash-dialog");

    // "Don't send" answers it for good.
    h.get_by_label("Don't send").click();
    h.run_steps(3);
    assert!(h.state().crash.is_none());
    assert!(crate::crash::unreported(&crate::crash::log_dir(&d.data)).is_none());
    drop(h);
    let mut h = app(tmp.path());
    h.run_steps(5);
    assert!(
        h.state().crash.is_none(),
        "not asked again about the same crash"
    );
}

#[test]
fn sending_a_crash_report_posts_the_inspected_text_and_remembers_it() {
    use std::io::{Read, Write};
    // A relay stand-in on a thread: one request, one answer.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            let n = s.read(&mut chunk).unwrap();
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let len = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if body.len() >= len {
                    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\nConnection: close\r\n\r\n{\"crash_id\":\"cr_77\"}").unwrap();
                    return text;
                }
            }
        }
    });
    let tmp = crate::testing::tempdir().unwrap();
    let d = returning_user(tmp.path(), |s| {
        s.relay_onboarding_seen = true;
        s.crash_reporting_enabled = true;
        s.relay_url = format!("http://{addr}");
    });
    write_crash_report(&d);
    let mut h = app(tmp.path());
    wait_for(&mut h, "the crash dialog", |h| {
        h.query_by_label("Send crash report").is_some()
    });
    let json = h.state().crash.as_ref().unwrap().json.clone();
    h.get_by_label("Send crash report").click();
    wait_for(&mut h, "the report to be sent", |h| {
        h.state()
            .crash
            .as_ref()
            .is_some_and(|c| c.state == relay::SendState::Sent)
    });
    let request = server.join().unwrap();
    assert!(
        request.starts_with("POST /api/v1/crashes HTTP/1.1"),
        "{request}"
    );
    assert!(
        request.ends_with(&json),
        "the body is exactly the inspected text"
    );
    assert!(crate::crash::unreported(&crate::crash::log_dir(&d.data)).is_none());
    h.run_steps(2);
    assert!(
        h.query_all_by_label("Send crash report").next().is_none(),
        "the send button is gone once it was sent"
    );
    assert!(h.query_all_by_label("Close").next().is_some());
}

#[test]
fn the_relay_privacy_section_has_independent_switches_and_a_checked_address() {
    let tmp = crate::testing::tempdir().unwrap();
    let d = returning_user(tmp.path(), |s| s.relay_onboarding_seen = true);
    let mut h = app(tmp.path());
    h.run_steps(3);
    h.state_mut().open_prefs();
    h.run_steps(3);
    h.get_by_label("Relay / Privacy").click();
    h.run_steps(3);
    relay_preview(&mut h, "prefs-relay");
    for label in [
        "Share for review",
        "Crash reports",
        "Relay address",
        "Privacy policy",
    ] {
        assert!(
            h.query_all_by_label(label).next().is_some(),
            "{label} is in the section"
        );
    }
    assert!(
        h.query_by_label_contains("https://relay.lemmata.briggen.dev/privacy")
            .is_some()
    );
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Share for review")
        .click();
    h.run_steps(2);
    assert!(h.state().settings.share_enabled);
    assert!(
        !h.state().settings.crash_reporting_enabled,
        "the other switch did not move"
    );
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Crash reports")
        .click();
    h.run_steps(2);
    assert!(h.state().settings.share_enabled && h.state().settings.crash_reporting_enabled);
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Share for review")
        .click();
    h.run_steps(2);
    assert!(!h.state().settings.share_enabled && h.state().settings.crash_reporting_enabled);
    std::thread::sleep(std::time::Duration::from_millis(300));
    h.run_steps(2);
    let saved = Settings::load(&d);
    assert!(!saved.share_enabled && saved.crash_reporting_enabled);
}
