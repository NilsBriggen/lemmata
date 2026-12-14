use super::SidePanel;
use crate::backend::Backend;
use crate::panels::review;
use crate::theme::{self};
use crate::workspace::{Tone, Workspace};
use eframe::egui::{self};

use crate::store::{Dirs, Settings};
use std::time::{Duration, Instant};

#[test]
fn after_git_change_drops_deleted_tabs_reloads_viewers_and_preserves_inflight_config() {
    // BUG-077: after_git_change must route project_info through on_info (preserving in-flight
    // config writes) and call reload() for both open editors and open viewers (dropping
    // deleted tabs cleanly without DiskText errors).
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nOld\n\\end{document}\n",
    )
    .unwrap();
    std::fs::write(proj.join("gone.tex"), "Will be deleted by git\n").unwrap();
    // Minimal valid 1x1 PNG -> will be replaced with 2x1 PNG to verify viewer reload.
    image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
        .save(proj.join("fig.png"))
        .unwrap();

    let dirs = Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = egui::Context::default();
    let backend = Backend::new(ctx, &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
    let settings = Settings::default();

    ws.open_file(&backend, "main.tex");
    ws.open_file(&backend, "gone.tex");
    ws.open_file(&backend, "fig.png");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ws.tabs.editors.contains_key("main.tex")
        || !ws.tabs.editors.contains_key("gone.tex")
        || !matches!(
            ws.tabs.viewers.get("fig.png"),
            Some(crate::workspace::viewer::Viewer::Image { size: [1, 1], .. })
        )
    {
        assert!(Instant::now() < deadline, "timed out opening initial tabs");
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // Simulate git checkout/pull changes on disk while a config write is in flight.
    ws.config_writing = true;
    ws.info.config.draft = true;
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nFromGit\n\\end{document}\n",
    )
    .unwrap();
    std::fs::remove_file(proj.join("gone.tex")).unwrap();
    image::RgbaImage::from_pixel(2, 1, image::Rgba([0, 255, 0, 255]))
        .save(proj.join("fig.png"))
        .unwrap();
    ws.notices.clear();

    ws.after_git_change(&backend);
    let deadline = Instant::now() + Duration::from_secs(5);
    while ws.tabs.editors.contains_key("gone.tex")
        || !ws.tabs.editors["main.tex"].doc.text().contains("FromGit")
        || !matches!(
            ws.tabs.viewers.get("fig.png"),
            Some(crate::workspace::viewer::Viewer::Image { size: [2, 1], .. })
        )
    {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for after_git_change"
        );
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Drain any trailing messages to confirm no error toast arrived for gone.tex.
    std::thread::sleep(Duration::from_millis(30));
    while let Ok(msg) = backend.rx.try_recv() {
        ws.on_msg(&backend, &settings, msg);
    }

    assert!(
        !ws.tabs
            .list
            .contains(&crate::paths::FileKey::from("gone.tex")),
        "deleted tab must be closed cleanly"
    );
    assert!(
        ws.info.config.draft,
        "in-flight config write must not be clobbered by after_git_change"
    );
    assert!(
        !ws.notices.iter().any(|n| n.tone == Tone::Error),
        "unexpected error notice after git delete: {:?}",
        ws.notices.iter().map(|n| &n.text).collect::<Vec<_>>()
    );
}

#[test]
fn comment_ranges_builds_comment_marks_for_unresolved_threads() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nAlpha beta gamma\n\\end{document}\n",
    )
    .unwrap();
    let dirs = Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = egui::Context::default();
    let backend = Backend::new(ctx, &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
    ws.tabs.editors.insert(
        "main.tex".into(),
        crate::editor::view::Editor::new("Alpha beta gamma\n", true),
    );
    ws.panels.comments.active = Some("t1".into());
    ws.panels.comments.threads = vec![
        review::Thread {
            id: "t1".into(),
            file: "main.tex".into(),
            line: 1,
            quote: "Alpha".into(),
            body: "open active".into(),
            created: 1.0,
            resolved: false,
            author: None,
            replies: vec![],
        },
        review::Thread {
            id: "t2".into(),
            file: "main.tex".into(),
            line: 1,
            quote: "beta".into(),
            body: "open inactive".into(),
            created: 2.0,
            resolved: false,
            author: None,
            replies: vec![],
        },
        review::Thread {
            id: "t3".into(),
            file: "main.tex".into(),
            line: 1,
            quote: "gamma".into(),
            body: "resolved".into(),
            created: 3.0,
            resolved: true,
            author: None,
            replies: vec![],
        },
    ];
    let marks = ws.comment_ranges("main.tex");
    assert_eq!(marks.len(), 2);
    assert_eq!(
        (
            marks[0].id.as_str(),
            marks[0].from,
            marks[0].to,
            marks[0].active
        ),
        ("t1", 0, 5, true)
    );
    assert_eq!(
        (
            marks[1].id.as_str(),
            marks[1].from,
            marks[1].to,
            marks[1].active
        ),
        ("t2", 6, 10, false)
    );
}

#[test]
fn ov10_bug168_per_thread_comments_migration_and_multi_action_in_place() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(proj.join(".lemmata")).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nAlpha beta\n\\end{document}\n",
    )
    .unwrap();
    // Legacy `.lemmata/comments.json` with one valid thread -> migrates cleanly to `.migrated`.
    let legacy_json = serde_json::json!({
        "version": 1,
        "threads": [{
            "id": "t1",
            "file": "main.tex",
            "line": 3,
            "quote": "Alpha",
            "body": "Check wording",
            "created": 100.0,
            "resolved": false,
            "replies": []
        }]
    });
    std::fs::write(
        proj.join(review::LEGACY_FILE),
        serde_json::to_string_pretty(&legacy_json).unwrap(),
    )
    .unwrap();

    let dirs = Dirs {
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
    let settings = Settings::default();

    let deadline = Instant::now() + Duration::from_secs(5);
    while ws.panels.comments.threads.is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out loading legacy comments"
        );
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(proj.join(review::COMMENTS_DIR).join("t1.json").exists());
    assert!(!proj.join(review::LEGACY_FILE).exists());
    assert!(proj.join(review::MIGRATED_FILE).exists());

    // BUG-168: two mutations on the same thread in one frame (Reply + Resolve) must both stick.
    ws.panels.comments.author = Some("Ada".into());
    ws.apply_review_actions(
        &ctx,
        &backend,
        vec![
            review::Action::Reply("t1".into(), "Fixed".into()),
            review::Action::Resolve("t1".into(), true),
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while ws.panels.comments.saving || !ws.panels.comments.pending_ops.is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out saving per-thread update"
        );
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(ws.panels.comments.threads.len(), 1);
    assert!(ws.panels.comments.threads[0].resolved);
    assert_eq!(ws.panels.comments.threads[0].replies.len(), 1);
    assert_eq!(ws.panels.comments.threads[0].replies[0].body, "Fixed");
    assert_eq!(
        ws.panels.comments.threads[0].replies[0].author.as_deref(),
        Some("Ada")
    );
    let disk_raw =
        std::fs::read_to_string(proj.join(review::COMMENTS_DIR).join("t1.json")).unwrap();
    let disk_thread: review::Thread = serde_json::from_str(&disk_raw).unwrap();
    assert!(disk_thread.resolved);
    assert_eq!(disk_thread.replies.len(), 1);

    // Deleting removes `.lemmata/comments/t1.json`.
    ws.apply_review_actions(&ctx, &backend, vec![review::Action::Delete("t1".into())]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while ws.panels.comments.saving || !ws.panels.comments.pending_ops.is_empty() {
        assert!(Instant::now() < deadline, "timed out deleting thread file");
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ws.panels.comments.threads.is_empty());
    assert!(!proj.join(review::COMMENTS_DIR).join("t1.json").exists());

    // Damaged legacy file (`skipped == true`) must NOT be renamed to `.migrated`.
    let proj2 = tmp.path().join("damaged");
    std::fs::create_dir_all(proj2.join(".lemmata")).unwrap();
    std::fs::write(
        proj2.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let damaged_legacy = serde_json::json!({
        "version": 1,
        "threads": [
            {"id": "ok1", "file": "main.tex", "line": 1, "quote": "", "body": "ok", "created": 1.0, "resolved": false, "replies": []},
            {"missing_id": true}
        ]
    });
    std::fs::write(
        proj2.join(review::LEGACY_FILE),
        serde_json::to_string_pretty(&damaged_legacy).unwrap(),
    )
    .unwrap();
    let project2 = backend.next_project();
    let analysis2 = backend
        .shell
        .open_project(project2, proj2.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws2 = Workspace::open(analysis2, &dirs, &backend, true, project2, true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while ws2.panels.comments.generation == 0 {
        assert!(
            Instant::now() < deadline,
            "timed out loading damaged legacy comments"
        );
        while let Ok(msg) = backend.rx.try_recv() {
            ws2.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ws2.panels.comments.broken.is_some());
    assert!(
        proj2.join(review::LEGACY_FILE).exists(),
        "damaged legacy comments.json must never be renamed/removed"
    );
    assert!(!proj2.join(review::MIGRATED_FILE).exists());
}

#[test]
fn ov4_ov5_git_panel_conflicts_expanded_diff_and_overleaf_prompts() {
    use egui_kittest::kittest::Queryable;
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let dirs = Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = egui::Context::default();
    let backend = Backend::new(ctx, &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);

    let status = lemmata_git::Status {
        branch: Some("master".into()),
        upstream: Some("origin/master".into()),
        ahead: 0,
        behind: 0,
        has_commits: true,
        operation: Some("rebase".into()),
        staged: vec![],
        unstaged: vec![],
        untracked: vec![],
        conflicted: vec![
            lemmata_git::FileChange {
                path: "main.tex".into(),
                status: "U".into(),
                from: None,
            },
            lemmata_git::FileChange {
                path: "clean.tex".into(),
                status: "U".into(),
                from: None,
            },
        ],
    };
    ws.panels.git.overview = Some(lemmata_git::Overview::Repo(Box::new(status)));
    ws.panels.git.branches = vec!["master".into()];
    ws.panels.git.origin_url = Some("https://git.overleaf.com/5f9a1b2c3d4e5f6a7b8c9d0e".into());
    ws.panels.git.overleaf_token_status = Some(lemmata_shell::overleaf::TokenStatus {
        has_token: true,
        storage: Some(lemmata_shell::overleaf::TokenStorage::Keyring),
    });
    ws.panels.git.diff_view = Some((
        "main.tex".into(),
        false,
        "@@ -1,2 +1,2 @@\n-old\n+new\n".into(),
    ));
    ws.panels.git.commits = vec![lemmata_git::Commit {
        hash: "abc1234".into(),
        subject: "First draft".into(),
        author: "Ada".into(),
        date: "today".into(),
    }];
    ws.tabs.editors.insert(
        "main.tex".into(),
        crate::editor::view::Editor::new("<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x\n", true),
    );
    ws.tabs.editors.insert(
        "clean.tex".into(),
        crate::editor::view::Editor::new("resolved text\n", true),
    );
    assert_eq!(ws.git_operation().as_deref(), Some("rebase"));

    let p = theme::LIGHT;
    let mut h = crate::testing::cpu_harness_state(
        [360.0, 900.0],
        p,
        move |ui, (ws, backend, settings): &mut (Workspace, Backend, Settings)| {
            ws.git_panel(ui, &p, backend, settings);
            ws.show_git_overlays(ui.ctx(), &p, backend);
        },
        (ws, backend, Settings::default()),
    );
    h.run_steps(3);

    // Overleaf card, conflict counts, Stage button for 0-conflict file, Expand diff, and commit diff.
    assert!(h.query_by_label("Sync with Overleaf").is_some());
    assert!(h.query_by_label("Stage").is_some());
    assert!(h.query_by_label("Expand").is_some());
    assert!(h.query_by_label("Diff PDF from here").is_some());

    // Clicking Expand opens the wrapped diff modal rendered by show_git_overlays.
    h.get_by_label("Expand").click();
    h.run_steps(3);
    assert!(h.state().0.panels.git.expanded_diff.is_some());
    h.get_all_by_label("Close")
        .next()
        .expect("Close button on expanded diff modal")
        .click();
    h.run_steps(2);
    assert!(h.state().0.panels.git.expanded_diff.is_none());

    // Guided Overleaf sync outcomes render their recovery actions cleanly.
    {
        let (ws, backend, _) = h.state_mut();
        ws.apply_overleaf_sync_outcome(
            backend,
            lemmata_shell::overleaf::SyncOutcome::WrongBranch {
                branch: Some("feature".into()),
            },
        );
    }
    h.run_steps(2);
    assert!(h.query_by_label("Switch to master").is_some());

    {
        let (ws, backend, _) = h.state_mut();
        ws.apply_overleaf_sync_outcome(
            backend,
            lemmata_shell::overleaf::SyncOutcome::DirtyTree {
                staged: 1,
                unstaged: 2,
                untracked: 0,
            },
        );
    }
    h.run_steps(2);
    assert!(h.query_by_label("Commit & sync").is_some());
    assert!(h.query_by_label("Stash, sync & restore").is_some());

    {
        let (ws, backend, _) = h.state_mut();
        ws.apply_overleaf_sync_outcome(
            backend,
            lemmata_shell::overleaf::SyncOutcome::Conflicts {
                conflicted: vec!["main.tex".into()],
                operation: Some("rebase".into()),
                stash_pending: true,
            },
        );
    }
    h.run_steps(2);
    assert!(h.query_by_label("Abort sync").is_some());

    // Stash-pop conflicts have `operation: None`, so `Abort sync` must be hidden.
    {
        let (ws, backend, _) = h.state_mut();
        ws.apply_overleaf_sync_outcome(
            backend,
            lemmata_shell::overleaf::SyncOutcome::Conflicts {
                conflicted: vec!["main.tex".into()],
                operation: None,
                stash_pending: true,
            },
        );
    }
    h.run_steps(2);
    assert!(h.query_by_label("Abort sync").is_none());
}

#[test]
fn wf7_add_comment_with_quote_opens_comments_jumps_and_prefills_quote() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nLine 3\nLine 4\nLine 5\nTheorem statement.\n\\end{document}\n",
    )
    .unwrap();
    let dirs = Dirs {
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
    ws.focus_mode = true;
    ws.panels.side_panel = SidePanel::Files;

    // With selected PDF quote: opens Comments, jumps to line 6, prefills trimmed quote.
    ws.add_comment_with_quote(
        &backend,
        "main.tex".into(),
        6,
        "  Theorem statement.  ".into(),
    );
    assert_eq!(ws.panels.side_panel, SidePanel::Comments);
    assert!(!ws.focus_mode);
    assert!(ws.panels.comments.want_sidebar);
    assert_eq!(ws.tabs.active.as_deref(), Some("main.tex"));
    assert_eq!(
        ws.panels.comments.draft,
        Some(("main.tex".into(), 6, "Theorem statement.".into()))
    );

    // Submitting the draft creates a Thread carrying the PDF quote.
    ws.apply_review_actions(
        &ctx,
        &backend,
        vec![review::Action::Add("Tighten proof hypothesis".into())],
    );
    assert_eq!(ws.panels.comments.threads.len(), 1);
    assert_eq!(ws.panels.comments.threads[0].file, "main.tex");
    assert_eq!(ws.panels.comments.threads[0].line, 6);
    assert_eq!(ws.panels.comments.threads[0].quote, "Theorem statement.");
    assert_eq!(
        ws.panels.comments.threads[0].body,
        "Tighten proof hypothesis"
    );

    // Empty quote creates a whole-line draft (empty quote string).
    ws.add_comment_with_quote(&backend, "main.tex".into(), 4, "   ".into());
    assert_eq!(
        ws.panels.comments.draft,
        Some(("main.tex".into(), 4, String::new()))
    );
}

/// Drains the comment saves and the backend's messages until the queue is empty.
fn settle_comments(ws: &mut Workspace, backend: &Backend, settings: &Settings) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while ws.panels.comments.saving || !ws.panels.comments.pending_ops.is_empty() {
        assert!(Instant::now() < deadline, "timed out saving comments");
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(backend, settings, msg);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_co_authors_synced_comment_can_be_answered_and_resolved_in_one_step() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    let dir = proj.join(review::COMMENTS_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nAlpha beta\n\\end{document}\n",
    )
    .unwrap();
    // Two threads a co-author left (they arrive with `git pull`): one unanswered, one already
    // answered by Ada.
    let thread = |id: &str, replies: serde_json::Value| {
        serde_json::json!({
            "id": id, "file": "main.tex", "line": 3, "quote": "Alpha",
            "body": format!("Remark {id}"), "created": 100.0, "resolved": false,
            "author": "Grace", "replies": replies,
        })
    };
    let answered = serde_json::json!([{"body": "Will do", "created": 200.0, "author": "Ada"}]);
    for (id, replies) in [("g1", serde_json::json!([])), ("g2", answered)] {
        std::fs::write(
            dir.join(format!("{id}.json")),
            serde_json::to_string_pretty(&thread(id, replies)).unwrap(),
        )
        .unwrap();
    }

    let dirs = Dirs {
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
    let settings = Settings::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while ws.panels.comments.threads.len() < 2 {
        assert!(Instant::now() < deadline, "timed out loading comments");
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    ws.panels.comments.author = Some("Ada".into());
    let waiting = |ws: &Workspace| -> Vec<String> {
        let me = ws.panels.comments.author.as_deref();
        let mut ids: Vec<String> = ws
            .panels
            .comments
            .threads
            .iter()
            .filter(|t| review::awaiting_reply(t, me))
            .map(|t| t.id.clone())
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(waiting(&ws), ["g1"], "only the unanswered remark waits");

    ws.apply_review_actions(
        &ctx,
        &backend,
        vec![review::Action::ReplyResolve(
            "g1".into(),
            "Done, thanks".into(),
        )],
    );
    settle_comments(&mut ws, &backend, &settings);

    let g1 = ws
        .panels
        .comments
        .threads
        .iter()
        .find(|t| t.id == "g1")
        .unwrap();
    assert!(g1.resolved);
    assert_eq!(g1.replies.len(), 1);
    assert_eq!(g1.replies[0].body, "Done, thanks");
    assert_eq!(g1.replies[0].author.as_deref(), Some("Ada"));
    assert!(waiting(&ws).is_empty());
    // The answer and the resolution reached the thread's own file: that is what syncs back.
    let on_disk: review::Thread =
        serde_json::from_str(&std::fs::read_to_string(dir.join("g1.json")).unwrap()).unwrap();
    assert!(on_disk.resolved);
    assert_eq!(on_disk.replies[0].body, "Done, thanks");
    // The other co-author thread is untouched, in memory and on disk.
    let g2 = ws
        .panels
        .comments
        .threads
        .iter()
        .find(|t| t.id == "g2")
        .unwrap();
    assert!(!g2.resolved && g2.replies.len() == 1);
    let g2_disk: review::Thread =
        serde_json::from_str(&std::fs::read_to_string(dir.join("g2.json")).unwrap()).unwrap();
    assert!(!g2_disk.resolved && g2_disk.replies.len() == 1);

    // An empty answer changes nothing (and does not resolve).
    ws.apply_review_actions(
        &ctx,
        &backend,
        vec![review::Action::ReplyResolve("g2".into(), "   ".into())],
    );
    settle_comments(&mut ws, &backend, &settings);
    let g2 = ws
        .panels
        .comments
        .threads
        .iter()
        .find(|t| t.id == "g2")
        .unwrap();
    assert!(!g2.resolved && g2.replies.len() == 1);
}
