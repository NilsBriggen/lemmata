use super::*;
use crate::theme;
use crate::workspace::palette::Kind;
use eframe::egui;
use egui_kittest::kittest::Queryable;

fn commit(hash: &str, subject: &str) -> Commit {
    Commit {
        hash: hash.into(),
        subject: subject.into(),
        author: "Ada".into(),
        date: "1 day ago".into(),
    }
}

fn snapshot(id: &str, label: &str) -> Snapshot {
    Snapshot {
        id: id.into(),
        label: label.into(),
        time: 1_700_000_000,
        changes: vec![],
    }
}

#[test]
fn a_typed_revision_is_offered_only_when_it_could_be_one() {
    for ok in [
        "HEAD",
        "HEAD~3",
        "v1.0",
        "a1b2c3d",
        "feature/intro",
        "main^",
        "  abc123  ",
    ] {
        assert!(rev_candidate(ok).is_some(), "{ok}");
    }
    assert_eq!(rev_candidate("  abc123  ").as_deref(), Some("abc123"));
    for bad in [
        "",
        "   ",
        "-p",
        "--output=/etc/x",
        "two words",
        "a;b",
        "a|b",
        "$(x)",
        "a\nb",
        "x:y",
        &"a".repeat(121),
    ] {
        assert!(rev_candidate(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn the_list_has_the_last_commit_then_commits_then_snapshots() {
    let items = items(
        &[snapshot("s2", "Before review"), snapshot("s1", "")],
        &[
            commit("deadbeefcafe", "Add intro"),
            commit("0123456789ab", ""),
        ],
    );
    let cmds: Vec<&Cmd> = items.iter().map(|i| &i.cmd).collect();
    assert_eq!(items.len(), 5);
    assert_eq!(
        cmds[0],
        &Cmd::DiffGit("HEAD".into(), "HEAD (last commit)".into())
    );
    assert_eq!(
        cmds[1],
        &Cmd::DiffGit("deadbeefcafe".into(), "deadbeefcafe (Add intro)".into())
    );
    assert!(matches!(cmds[3], Cmd::DiffSnapshot(id, label)
        if id == "s2" && label.starts_with("Before review · ")));
    // Rows read well: a short hash with the author, a placeholder for an empty message.
    assert_eq!(items[1].label, "Add intro");
    assert_eq!(items[1].detail, "deadbee · Ada · 1 day ago");
    assert_eq!(items[2].label, "(no message)");
    assert_eq!(items[4].label, "Snapshot");
    assert!(items[3].detail.starts_with("Snapshot · "));
    // The full hash can be searched even though only seven characters show.
    assert_eq!(items[1].search_extra, "deadbeefcafe");
}

/// A workspace with two commits and a snapshot loaded, and the picker open in a harness.
fn picker(trusted: bool) -> egui_kittest::Harness<'static, (Workspace, Backend, Settings)> {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\\begin{document}x\\end{document}\n",
    )
    .unwrap();
    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let backend = Backend::new(egui::Context::default(), &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, trusted);
    ws.panels.history.ready = true;
    ws.panels.history.snapshots = vec![snapshot("snap1", "Initial draft")];
    ws.panels.history.git_commits = vec![commit("deadbeefcafe", "Add intro")];
    let settings = Settings::default();
    ws.open_palette(Kind::DiffBase, &settings);
    crate::testing::cpu_harness_state(
        [900.0, 600.0],
        theme::LIGHT,
        |ui, (ws, backend, settings): &mut (Workspace, Backend, Settings)| {
            ws.palette_ui(ui.ctx(), &theme::LIGHT, backend, settings);
        },
        (ws, backend, settings),
    )
}

#[test]
fn the_picker_lists_what_a_diff_can_be_made_against() {
    let mut h = picker(true);
    h.run_steps(3);
    assert!(h.query_by_label("Last commit (HEAD)").is_some());
    assert!(h.query_by_label("Add intro").is_some());
    assert!(h.query_by_label("Initial draft").is_some());
    // Typing `>` does not leave the picker for the command list.
    h.state_mut()
        .0
        .overlays
        .palette
        .as_mut()
        .unwrap()
        .set_query(">x");
    h.run_steps(2);
    assert_eq!(
        h.state().0.overlays.palette.as_ref().unwrap().kind,
        Kind::DiffBase
    );
}

#[test]
fn picking_a_commit_starts_the_diff_pdf() {
    let mut h = picker(true);
    h.run_steps(3);
    assert!(h.state().0.panels.history.busy.is_none());
    h.get_by_label("Add intro").click();
    h.run_steps(3);
    assert_eq!(h.state().0.panels.history.busy, Some("pdf"));
    assert!(h.state().0.overlays.palette.is_none(), "the picker closes");
}

#[test]
fn picking_a_snapshot_starts_the_diff_pdf() {
    let mut h = picker(true);
    h.run_steps(3);
    h.get_by_label("Initial draft").click();
    h.run_steps(3);
    assert_eq!(h.state().0.panels.history.busy, Some("pdf"));
}

#[test]
fn any_typed_revision_comes_first_and_runs_on_enter() {
    let mut h = picker(true);
    h.run_steps(2);
    h.state_mut()
        .0
        .overlays
        .palette
        .as_mut()
        .unwrap()
        .set_query("HEAD~4");
    h.run_steps(3);
    assert!(h.query_by_label("Revision HEAD~4").is_some());
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert_eq!(h.state().0.panels.history.busy, Some("pdf"));
}

#[test]
fn something_that_could_be_an_option_is_not_offered_as_a_revision() {
    let mut h = picker(true);
    h.run_steps(2);
    h.state_mut()
        .0
        .overlays
        .palette
        .as_mut()
        .unwrap()
        .set_query("--output=x");
    h.run_steps(3);
    assert!(h.query_by_label_contains("Revision --output").is_none());
}

#[test]
fn an_untrusted_project_is_told_why_and_nothing_runs() {
    let mut h = picker(false);
    h.run_steps(3);
    h.get_by_label("Add intro").click();
    h.run_steps(3);
    assert!(h.state().0.panels.history.busy.is_none());
    assert!(
        h.state()
            .0
            .notices
            .iter()
            .any(|n| n.text.contains("Trust this project")),
        "an untrusted project says what to do"
    );
}

#[test]
fn a_comparison_already_running_is_not_started_twice() {
    let mut h = picker(true);
    h.run_steps(2);
    h.state_mut().0.panels.history.busy = Some("pdf");
    h.get_by_label("Add intro").click();
    h.run_steps(3);
    assert!(
        h.state()
            .0
            .notices
            .iter()
            .any(|n| n.text.contains("already being made"))
    );
}

#[test]
fn both_commands_are_in_the_palette_and_labelled() {
    for id in ["diff-against", "diff-last-commit"] {
        assert!(
            crate::workspace::palette::label(id, false).contains("latexdiff"),
            "{id}"
        );
    }
}
