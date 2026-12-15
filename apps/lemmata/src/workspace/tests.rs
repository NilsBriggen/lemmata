#[test]
fn counts_prose_words_like_the_svelte_app() {
    assert_eq!(super::count_words(""), 0);
    assert_eq!(
        super::count_words("\\section{Two words} and $x$ % not this"),
        4
    );
    assert_eq!(super::count_words("Grüße, \\emph{Welt}!"), 2);
}

#[test]
fn gather_tex_sources_blocks_traversal_unc_and_untrusted_symlinks() {
    // BUG-014: untrusted gather_tex_sources must reject absolute paths, `..`, Windows UNC,
    // and external symlinks while still expanding valid relative children and open editors.
    let d = crate::testing::tempdir().unwrap();
    let root = d.path().join("proj");
    std::fs::create_dir_all(root.join("chapters")).unwrap();
    let secret = d.path().join("secret.tex");
    std::fs::write(&secret, "% NOTE: TOP SECRET\n").unwrap();
    std::fs::write(root.join("chapters/ok.tex"), "% NOTE: OK NOTE\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, root.join("chapters/leak.tex")).unwrap();

    let abs_secret = secret.to_string_lossy().replace('\\', "/");
    let main = format!(
        "\\documentclass{{beamer}}\n\\begin{{document}}\n\\input{{./chapters/ok}}\n\\input{{chapters/leak}}\n\\input{{../secret}}\n\\input{{{abs_secret}}}\n\\input{{\\\\attacker.example\\share\\s}}\n\\end{{document}}\n"
    );
    std::fs::write(root.join("main.tex"), &main).unwrap();

    let gathered = super::gather_tex_sources_with(&root, false, "main.tex", |_| None).unwrap();
    assert!(gathered.contains("OK NOTE"), "{gathered}");
    assert!(!gathered.contains("TOP SECRET"), "{gathered}");

    // Open editor buffers are preferred for safe relative paths.
    let with_ed = super::gather_tex_sources_with(&root, false, "main.tex", |rel| {
        (rel == "chapters/ok.tex").then(|| "% NOTE: UNSAVED EDIT\n".into())
    })
    .unwrap();
    assert!(with_ed.contains("UNSAVED EDIT"), "{with_ed}");
    assert!(!with_ed.contains("TOP SECRET"), "{with_ed}");
}

#[test]
fn close_gone_removes_deleted_loading_tabs_and_retains_unrelated_loading_tabs() {
    // BUG-083: a still-loading tab (in `tabs`/`pinned`, not yet in `editors`/`viewers`) must
    // be removed when deleted externally, retained when unaffected, and not resurrected by a
    // late `Msg::FileRead`.
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    std::fs::write(proj.join("keep.tex"), "keep").unwrap();
    std::fs::write(proj.join("loading.tex"), "gone soon").unwrap();

    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx, &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
    let settings = crate::store::Settings::default();

    // Simulate two still-loading tabs (not in `editors` or `viewers` yet).
    ws.tabs.restoring = None;
    ws.tabs.editors.clear();
    ws.tabs.list = vec!["keep.tex".into(), "loading.tex".into()];
    ws.tabs.pinned = vec!["keep.tex".into(), "loading.tex".into()];
    ws.tabs.active = Some("loading.tex".into());

    // Deleting `loading.tex` must evict it from `tabs`, `pinned`, and `active`, while
    // retaining `keep.tex` (which is also still loading).
    let changed = ws.close_gone(&backend, &["loading.tex"], true);
    assert!(changed);
    assert_eq!(ws.tabs.list, vec!["keep.tex".to_owned()]);
    assert_eq!(ws.tabs.pinned, vec!["keep.tex".to_owned()]);
    assert_eq!(ws.tabs.active.as_deref(), Some("keep.tex"));

    // A late `FileRead` (Ok or Err) for the already-evicted tab must neither insert a zombie
    // editor nor flash a stale `open_error`.
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::FileRead("loading.tex".into(), Ok("stale".into())),
    );
    assert!(!ws.tabs.editors.contains_key("loading.tex"));
    ws.open_error = None;
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::FileRead("loading.tex".into(), Err("No such file".into())),
    );
    assert!(ws.open_error.is_none());

    // While the retained still-loading tab loads normally when its `FileRead` arrives.
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::FileRead("keep.tex".into(), Ok("keep".into())),
    );
    assert!(ws.tabs.editors.contains_key("keep.tex"));
}

#[test]
fn needs_package_short_circuits_on_loaded_packages_and_dirty_main() {
    // ED-3: `needs_package` must not spawn/offer when `lookups.loaded_packages` or an open
    // dirty `main.tex` already loads the package (including `beamer` -> `graphicx`).
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();

    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx, &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);

    // 1. Short-circuit via `lookups.loaded_packages` (direct and `beamer` -> `graphicx`).
    ws.analysis
        .lookups
        .loaded_packages
        .insert("booktabs".into());
    ws.analysis.lookups.loaded_packages.insert("beamer".into());
    ws.needs_package(&backend, "booktabs".into());
    ws.needs_package(&backend, "graphicx".into());
    assert!(!ws.offered.contains("booktabs"));
    assert!(!ws.offered.contains("graphicx"));

    // 2. Short-circuit via dirty open `main.tex` (direct and `beamer` -> `graphicx`).
    ws.analysis.lookups.loaded_packages.clear();
    let mut ed = super::Editor::new(
        "\\documentclass{beamer}\n\\usepackage{siunitx}\n\\begin{document}\nHi\n\\end{document}\n",
        true,
    );
    ed.path = "main.tex".into();
    ws.tabs.editors.insert("main.tex".into(), ed);
    ws.saves
        .buffers
        .edit("main.tex", std::time::Instant::now(), 1000);
    ws.needs_package(&backend, "siunitx".into());
    ws.needs_package(&backend, "graphicx".into());
    assert!(!ws.offered.contains("siunitx"));
    assert!(!ws.offered.contains("graphicx"));

    // 3. A package loaded nowhere still queues a check and marks `offered`.
    ws.needs_package(&backend, "minted".into());
    assert!(ws.offered.contains("minted"));
}

#[test]
fn wr1_live_preamble_macro_sync_debounces_400ms_and_updates_render_macros() {
    // WR-1: editing macros above `\begin{document}` in `main.tex` (or an `\input`'d preamble
    // file) debounces 400 ms and updates `writing::render::set_macro_defs` without saving.
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    let initial =
        "\\documentclass{article}\n\\input{macros}\n\\begin{document}\n$x$\n\\end{document}\n";
    let macros_initial = "\\newcommand{\\R}{\\mathbb{R}}\n";
    std::fs::write(proj.join("main.tex"), initial).unwrap();
    std::fs::write(proj.join("macros.tex"), macros_initial).unwrap();

    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);

    // Simulate `main.tex` loaded from disk, then edited in-memory with custom macros.
    ws.record_disk_tex_snapshot("main.tex", initial);
    ws.record_disk_tex_snapshot("macros.tex", macros_initial);
    let edited_main = "\\documentclass{article}\n\\input{macros}\n\\providecommand{\\E}{\\mathbb{E}}\n\\DeclarePairedDelimiter{\\set}{\\{}{\\}}\n\\begin{document}\n$x$\n\\end{document}\n";
    let mut ed = super::Editor::new(edited_main, true);
    ed.path = "main.tex".into();
    ws.tabs.editors.insert("main.tex".into(), ed);

    let gen0 = crate::writing::render::macro_gen();
    let t0 = std::time::Instant::now();
    ws.schedule_macro_sync("main.tex", t0);

    // Before 400 ms: debounce has NOT fired yet.
    assert!(!ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(399)));
    assert_eq!(crate::writing::render::macro_gen(), gen0);

    // At 400 ms: sync fires and updates `render::set_macro_defs` with both `macros.tex` and
    // live `main.tex` definitions.
    assert!(ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(400)));
    let gen1 = crate::writing::render::macro_gen();
    assert!(
        gen1 > gen0,
        "expected macro_gen to advance after 400 ms debounce"
    );
    let synced_defs = crate::writing::math::collect_macro_defs(&ws.analysis.last_synced_macro_text);
    assert!(synced_defs.contains_key("\\R"), "kept included macros.tex");
    assert!(
        synced_defs.contains_key("\\E"),
        "added live \\providecommand"
    );
    assert!(
        synced_defs.contains_key("\\set"),
        "added live \\DeclarePairedDelimiter"
    );

    // Editing ONLY body text after `\begin{document}` must not bump `macro_gen`.
    let body_only = "\\documentclass{article}\n\\input{macros}\n\\providecommand{\\E}{\\mathbb{E}}\n\\DeclarePairedDelimiter{\\set}{\\{}{\\}}\n\\begin{document}\n$x + y + z$\n\\end{document}\n";
    ws.tabs
        .editors
        .get_mut("main.tex")
        .unwrap()
        .doc
        .replace_all(body_only);
    ws.schedule_macro_sync("main.tex", t0);
    assert!(ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(400)));
    assert_eq!(
        crate::writing::render::macro_gen(),
        gen1,
        "body-only edits must not invalidate macro_gen"
    );

    // Editing the included `macros.tex` buffer live (without saving) updates macros too!
    let mut mac_ed = super::Editor::new("\\newcommand{\\Z}{\\mathbb{Z}}\n", true);
    mac_ed.path = "macros.tex".into();
    ws.tabs.editors.insert("macros.tex".into(), mac_ed);
    ws.schedule_macro_sync("macros.tex", t0);
    assert!(ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(400)));
    let gen2 = crate::writing::render::macro_gen();
    assert!(gen2 > gen1);
    let synced_defs = crate::writing::math::collect_macro_defs(&ws.analysis.last_synced_macro_text);
    assert!(
        synced_defs.contains_key("\\Z"),
        "new live macro from macros.tex"
    );
    assert!(
        !synced_defs.contains_key("\\R"),
        "removed macro from macros.tex must be dropped"
    );
    assert!(synced_defs.contains_key("\\E"), "kept main.tex live macro");
}

#[test]
fn wr6_image_cache_invalidates_on_files_changed_and_workspace_drop() {
    // WR-6: image `FilesChanged` calls `images::invalidate_path`, and dropping/switching a
    // `Workspace` calls `images::invalidate_all`.
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let plot = proj.join("plot.png");
    image::RgbaImage::new(4, 2).save(&plot).unwrap();

    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
    let settings = crate::store::Settings::default();

    let wait_size = |want: [usize; 2]| {
        let start = std::time::Instant::now();
        loop {
            if let crate::writing::images::State::Ready(tex) =
                crate::writing::images::state_with_gen(&ctx, &proj, true, &plot, 1)
                && tex.size() == want
            {
                return;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    wait_size([4, 2]);

    // Overwrite plot.png and deliver `FilesChanged` — must reload under the same generation 1
    // without waiting for the 2 s `STAT_TTL`.
    image::RgbaImage::new(10, 2).save(&plot).unwrap();
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::Event(lemmata_shell::Event::FilesChanged {
            changed: vec!["plot.png".into()],
            removed: Vec::new(),
            git: false,
            comments: false,
        }),
    );
    wait_size([10, 2]);

    // Dropping the workspace invalidates all cached thumbnails (`invalidate_all`).
    drop(ws);
    image::RgbaImage::new(14, 2).save(&plot).unwrap();
    wait_size([14, 2]);
}

#[test]
fn ed13_parse_graphicspaths_handles_multiple_dirs_comments_and_subdirs() {
    assert_eq!(
        super::parse_graphicspaths(
            "\\documentclass{article}\n\\graphicspath{{figs/}{plots/}}\n",
            "main.tex"
        ),
        vec!["figs/".to_owned(), "plots/".to_owned()]
    );

    let multiline = "\
% \\graphicspath{{commented/}}
\\\\graphicspath{{line_break_not_cmd/}}
\\graphicspathfoo{{wrong_cmd/}}
\\graphicspath{
  {./figs/} % primary figures
  {sub/plots}
  {figs/}
  {/abs/ignored/}
  {../escape/}
}
";
    assert_eq!(
        super::parse_graphicspaths(multiline, "main.tex"),
        vec!["figs/".to_owned(), "sub/plots/".to_owned()]
    );

    // Relative to a nested main file directory.
    assert_eq!(
        super::parse_graphicspaths("\\graphicspath{{figs/}{../shared/}}", "paper/main.tex"),
        vec!["paper/figs/".to_owned(), "shared/".to_owned()]
    );
}

#[test]
fn ed13_workspace_populates_graphicspaths_on_open_and_live_sync_for_hover() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(proj.join("figs")).unwrap();
    std::fs::create_dir_all(proj.join("plots")).unwrap();
    std::fs::create_dir_all(proj.join("extra")).unwrap();
    std::fs::create_dir_all(proj.join("chapters")).unwrap();
    let initial = "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{figs/}{plots/}}\n\\begin{document}\n\\includegraphics{fig1}\n\\end{document}\n";
    std::fs::write(proj.join("main.tex"), initial).unwrap();
    std::fs::write(proj.join("chapters/ch1.tex"), "\\includegraphics{chart}\n").unwrap();
    std::fs::write(proj.join("figs/fig1.png"), b"").unwrap();
    std::fs::write(proj.join("plots/chart.pdf"), b"").unwrap();
    std::fs::write(proj.join("extra/diag.png"), b"").unwrap();

    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);

    assert_eq!(
        ws.analysis.lookups.graphicspaths,
        vec!["figs/".to_owned(), "plots/".to_owned()]
    );
    let exts = &["", ".png", ".pdf"];
    assert_eq!(
        crate::editor::hover::resolve_file(
            "fig1",
            Some("chapters/ch1.tex"),
            &ws.analysis.lookups.graphicspaths,
            &ws.analysis.lookups.files,
            exts,
        )
        .as_deref(),
        Some("figs/fig1.png")
    );
    assert_eq!(
        crate::editor::hover::resolve_file(
            "chart",
            Some("chapters/ch1.tex"),
            &ws.analysis.lookups.graphicspaths,
            &ws.analysis.lookups.files,
            exts,
        )
        .as_deref(),
        Some("plots/chart.pdf")
    );

    // Live preamble edit without saving updates `lookups.graphicspaths` and `lookups.generation`.
    ws.record_disk_tex_snapshot("main.tex", initial);
    let edited = "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{extra/}}\n\\begin{document}\n\\includegraphics{diag}\n\\end{document}\n";
    let mut ed = super::Editor::new(edited, true);
    ed.path = "main.tex".into();
    ws.tabs.editors.insert("main.tex".into(), ed);

    let gen_before = ws.analysis.lookups.generation;
    let t0 = std::time::Instant::now();
    ws.schedule_macro_sync("main.tex", t0);
    assert!(ws.poll_macro_sync(&ctx, t0 + std::time::Duration::from_millis(400)));
    assert_eq!(ws.analysis.lookups.graphicspaths, vec!["extra/".to_owned()]);
    assert!(ws.analysis.lookups.generation > gen_before);
    assert_eq!(
        crate::editor::hover::resolve_file(
            "diag",
            Some("chapters/ch1.tex"),
            &ws.analysis.lookups.graphicspaths,
            &ws.analysis.lookups.files,
            exts,
        )
        .as_deref(),
        Some("extra/diag.png")
    );
}

#[test]
fn ov3_open_diff_viewer_reload_preserves_and_updates_diff_banner() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(proj.join(".lemmata/build/latexdiff")).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join(".lemmata/build/latexdiff/diff.tex"),
        "\\documentclass{article}\n\\begin{document}\nDiff\n\\end{document}\n",
    )
    .unwrap();
    let pdf1 = b"%PDF-1.4\n%v1\n%%EOF\n".to_vec();
    let pdf2 = b"%PDF-1.4\n%v2\n%%EOF\n".to_vec();
    let pdf3 = b"%PDF-1.4\n%v3\n%%EOF\n".to_vec();
    std::fs::write(proj.join(".lemmata/build/latexdiff/diff.pdf"), &pdf1).unwrap();

    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx, &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
    let settings = crate::store::Settings::default();

    let diff_rel = ".lemmata/build/latexdiff/diff.pdf";
    let banner1 = super::viewer::DiffBanner {
        label: "Changes since v1.0".into(),
        diff_tex: ".lemmata/build/latexdiff/diff.tex".into(),
    };
    ws.open_diff_viewer(&backend, diff_rel, banner1.clone());
    assert_eq!(ws.tabs.active.as_deref(), Some(diff_rel));
    assert!(ws.tabs.list.iter().any(|t| t == diff_rel));
    assert!(matches!(
        ws.tabs.viewers.get(diff_rel),
        Some(super::viewer::Viewer::Loading)
    ));

    // Initial PDF bytes arrive: constructs Viewer::Pdf with banner1 attached.
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::Viewed(
            diff_rel.into(),
            Ok(crate::backend::Viewed::Pdf(pdf1.clone())),
        ),
    );
    let first_view_ptr = match ws.tabs.viewers.get(diff_rel) {
        Some(super::viewer::Viewer::Pdf { view, banner }) => {
            assert_eq!(banner.as_ref(), Some(&banner1));
            assert!(ws.tabs.pending_diff_banners.is_empty());
            std::ptr::from_ref(view.as_ref())
        }
        _ => panic!("expected Viewer::Pdf with banner1"),
    };

    // Subsequent rebuild/external reload (`Msg::Viewed`) without a new banner reloads bytes
    // in place (`reload_pdf_bytes` on the same `PdfView`) while preserving `banner1`!
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::Viewed(
            diff_rel.into(),
            Ok(crate::backend::Viewed::Pdf(pdf2.clone())),
        ),
    );
    match ws.tabs.viewers.get(diff_rel) {
        Some(super::viewer::Viewer::Pdf { view, banner }) => {
            assert_eq!(
                banner.as_ref(),
                Some(&banner1),
                "OV-3: reload_pdf_bytes must preserve DiffBanner"
            );
            assert_eq!(
                std::ptr::from_ref(view.as_ref()),
                first_view_ptr,
                "OV-3: reload must update Viewer::Pdf in place rather than recreating it"
            );
        }
        _ => panic!("expected Viewer::Pdf after reload"),
    }

    // Re-running `open_diff_viewer` against a new revision updates the banner in place
    // without flashing `Loading`, and the arriving PDF bytes reload in place.
    let banner2 = super::viewer::DiffBanner {
        label: "Changes since v2.0".into(),
        diff_tex: ".lemmata/build/latexdiff/diff.tex".into(),
    };
    ws.open_diff_viewer(&backend, diff_rel, banner2.clone());
    match ws.tabs.viewers.get(diff_rel) {
        Some(super::viewer::Viewer::Pdf { view, banner }) => {
            assert_eq!(banner.as_ref(), Some(&banner2));
            assert_eq!(std::ptr::from_ref(view.as_ref()), first_view_ptr);
        }
        _ => panic!("expected existing Viewer::Pdf to stay open with updated banner2"),
    }
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::Viewed(
            diff_rel.into(),
            Ok(crate::backend::Viewed::Pdf(pdf3.clone())),
        ),
    );
    match ws.tabs.viewers.get(diff_rel) {
        Some(super::viewer::Viewer::Pdf { view, banner }) => {
            assert_eq!(banner.as_ref(), Some(&banner2));
            assert_eq!(std::ptr::from_ref(view.as_ref()), first_view_ptr);
            assert!(ws.tabs.pending_diff_banners.is_empty());
        }
        _ => panic!("expected Viewer::Pdf with banner2"),
    }

    // `OpenDiffTex` viewer action opens and activates `diff.tex`.
    ws.handle_viewer_action(
        &backend,
        &settings,
        super::viewer::Action::OpenDiffTex(banner2.diff_tex.clone()),
    );
    assert_eq!(
        ws.tabs.active.as_deref(),
        Some(".lemmata/build/latexdiff/diff.tex")
    );
}

#[test]
fn ov7_image_viewer_size_uses_jump_and_insert_in_editor() {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(proj.join("figures")).unwrap();
    std::fs::create_dir_all(proj.join("chapters")).unwrap();
    let main_tex = "\
\\documentclass{article}
\\usepackage{graphicx}
\\graphicspath{{figures/}}
\\begin{document}
% \\includegraphics{figures/plot.png}
\\includegraphics[width=0.5\\linewidth]{figures/plot}
\\end{document}
";
    let sec_tex = "See figure:\\\\\n\\includegraphics{plot.png}\n";
    std::fs::write(proj.join("main.tex"), main_tex).unwrap();
    std::fs::write(proj.join("chapters/sec.tex"), sec_tex).unwrap();

    let mut raw_png = Vec::new();
    image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut raw_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    std::fs::write(proj.join("figures/plot.png"), &raw_png).unwrap();

    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx, &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
    let settings = crate::store::Settings::default();

    // Open `main.tex` as an editor so it is the last active `.tex` buffer.
    let mut ed = super::Editor::new(main_tex, true);
    ed.path = "main.tex".into();
    ed.goto_line(6);
    ws.saves.buffers.loaded("main.tex", main_tex);
    ws.tabs.editors.insert("main.tex".into(), ed);
    ws.tabs.list = vec!["main.tex".into()];
    ws.tabs.active = Some("main.tex".into());
    ws.tabs.last_tex_editor = Some("main.tex".into());

    // Open `figures/plot.png` and let `read_viewer` + `refresh_image_uses_async` finish.
    ws.open_file(&backend, "figures/plot.png");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        if let Some(super::viewer::Viewer::Image {
            size,
            size_bytes,
            uses,
            ..
        }) = ws.tabs.viewers.get("figures/plot.png")
            && uses.len() >= 2
        {
            assert_eq!(*size, [4, 3]);
            assert_eq!(*size_bytes, raw_png.len());
            assert!(uses.contains(&super::viewer::ImageUse {
                file: "main.tex".into(),
                line: 6,
            }));
            assert!(uses.contains(&super::viewer::ImageUse {
                file: "chapters/sec.tex".into(),
                line: 2,
            }));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out loading image viewer size/uses"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // `JumpToUse` queues line and opens the target `.tex` file.
    ws.handle_viewer_action(
        &backend,
        &settings,
        super::viewer::Action::JumpToUse {
            file: "chapters/sec.tex".into(),
            line: 2,
        },
    );
    assert_eq!(ws.tabs.active.as_deref(), Some("chapters/sec.tex"));
    assert_eq!(
        ws.tabs.pending_line.get("chapters/sec.tex").copied(),
        Some(2)
    );

    // Switch back to the image viewer and test `InsertInEditor`.
    ws.tabs.last_tex_editor = Some("main.tex".into());
    ws.tabs.active = Some("figures/plot.png".into());
    assert!(!ws.saves.buffers.is_dirty("main.tex"));
    let snippet = super::viewer::includegraphics_snippet("figures/plot.png");
    ws.handle_viewer_action(
        &backend,
        &settings,
        super::viewer::Action::InsertInEditor {
            path: "figures/plot.png".into(),
            snippet: snippet.clone(),
        },
    );
    assert_eq!(ws.tabs.active.as_deref(), Some("main.tex"));
    assert!(ws.saves.buffers.is_dirty("main.tex"));
    assert!(
        ws.tabs.editors["main.tex"].doc.text().contains(&snippet),
        "expected snippet inserted into main.tex"
    );

    // When no `.tex` editor tab is open, `InsertInEditor` notifies cleanly.
    ws.tabs.editors.clear();
    ws.tabs.last_tex_editor = None;
    ws.notices.clear();
    ws.handle_viewer_action(
        &backend,
        &settings,
        super::viewer::Action::InsertInEditor {
            path: "figures/plot.png".into(),
            snippet,
        },
    );
    assert!(
        ws.notices
            .iter()
            .any(|n| n.text.contains("Open a .tex file")),
        "expected info notice when no .tex tab is open"
    );
}

#[test]
fn ov6_arxiv_preflight_modal_renders_checks_options_and_triggers_export() {
    use egui_kittest::kittest::Queryable;

    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(proj.join(".lemmata/build")).unwrap();
    std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\setmainfont{Helvetica}\n% TODO: check appendix\n\\begin{document}\n\\include{ch1}\n\\include{ch2}\nSee \\ref{missing}.\n\\end{document}\n",
        )
        .unwrap();
    std::fs::write(proj.join("ch1.tex"), "Ch 1\n").unwrap();
    std::fs::write(proj.join("ch2.tex"), "Ch 2\n").unwrap();
    std::fs::write(
        proj.join("lemmata.toml"),
        "engine = \"xelatex\"\ndraft = true\ninclude_only = [\"ch1\"]\n",
    )
    .unwrap();
    std::fs::write(
        proj.join(".lemmata/build/main.fls"),
        format!(
            "PWD {}\nINPUT ./main.tex\nINPUT ./ch1.tex\n",
            proj.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    std::fs::write(proj.join(".lemmata/build/main.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();

    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
    let mut settings = crate::store::Settings::default();

    // Command palette routes both `export-arxiv` and `export-arxiv-flat` to the unified modal.
    ws.run_command(&ctx, "export-arxiv-flat", &backend, &mut settings);
    assert!(ws.modal_open());
    assert!(ws.overlays.arxiv_preflight.as_ref().unwrap().flatten);
    assert!(
        ws.overlays.arxiv_preflight.as_ref().unwrap().include_readme,
        "OV-6: include_readme defaults to true"
    );

    ws.run_command(&ctx, "export-arxiv", &backend, &mut settings);
    assert!(!ws.overlays.arxiv_preflight.as_ref().unwrap().flatten);
    assert!(ws.overlays.arxiv_preflight.as_ref().unwrap().include_readme);

    // Wait for the off-thread `shell.preflight_arxiv()` job to deliver its report.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while ws
        .overlays
        .arxiv_preflight
        .as_ref()
        .is_some_and(|p| p.report.is_none())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for preflight_arxiv"
        );
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let rep = ws
        .overlays
        .arxiv_preflight
        .as_ref()
        .unwrap()
        .report
        .as_ref()
        .unwrap()
        .as_ref()
        .unwrap();
    assert!(rep.checks.iter().any(|c| c.label == "Draft mode enabled"));
    assert!(rep.checks.iter().any(|c| c.label.contains("include_only")));
    assert!(
        rep.checks
            .iter()
            .any(|c| c.label == "Unresolved references")
    );
    assert!(rep.checks.iter().any(|c| c.label == "Remaining TODOs"));
    assert!(
        rep.checks
            .iter()
            .any(|c| c.label == "System fonts in XeLaTeX/LuaLaTeX")
    );

    // Render modal interactively: expand file preview, clear draft & include_only, toggle
    // flatten, and click `Export…`.
    let mut h = crate::testing::cpu_harness_state(
        [900.0, 700.0],
        crate::theme::LIGHT,
        |ui,
         (ws, backend, settings): &mut (
            super::Workspace,
            crate::backend::Backend,
            crate::store::Settings,
        )| {
            ws.arxiv_preflight_dialog(ui.ctx(), &crate::theme::LIGHT, backend, settings);
        },
        (ws, backend, settings),
    );
    h.run_steps(3);
    crate::testing::assert_ui_geometry(&h, "arxiv preflight modal open");

    // Expand collapsible included-files preview.
    h.get_by_label_contains("Included files").click();
    h.run_steps(2);
    assert!(
        h.state()
            .0
            .overlays
            .arxiv_preflight
            .as_ref()
            .unwrap()
            .files_open
    );
    crate::testing::assert_ui_geometry(&h, "arxiv preflight modal files expanded");

    // Click "Include all chapters" & "Turn off draft".
    h.get_by_label("Include all chapters").click();
    h.run_steps(2);
    assert!(h.state().0.info.config.include_only.is_empty());

    h.get_by_label("Turn off draft").click();
    h.run_steps(2);
    assert!(!h.state().0.info.config.draft);

    // Toggle flatten checkbox on, keep 00README.json checked, then click "Export…".
    h.get_by_label("Flatten sources into one .tex").click();
    h.run_steps(2);
    assert!(
        h.state()
            .0
            .overlays
            .arxiv_preflight
            .as_ref()
            .unwrap()
            .flatten
    );

    h.get_by_label("Export…").click();
    h.run_steps(2);
    assert!(
        h.state().0.overlays.arxiv_preflight.is_none(),
        "Export… closes modal"
    );
    assert!(
        !h.state().0.saves.after_writes.is_empty(),
        "Export… queues Save::Arxiv build/export flow"
    );
}

#[test]
fn ov8_live_includeonly_detector_ignores_comments_and_verbatim() {
    assert!(!super::has_live_includeonly(
        "\\documentclass{book}\n% \\includeonly{ch1}\n\\\\includeonly{ch1}\n\\includeonlyfoo{ch1}\n\\begin{verbatim}\n\\includeonly{ch1}\n\\end{verbatim}\n\\verb|\\includeonly{ch1}|\n\\begin{document}\n\\include{ch1}\n\\end{document}\n"
    ));
    assert!(super::has_live_includeonly(
        "\\documentclass{book}\n\\includeonly{ch1,ch2}\n\\begin{document}\n\\include{ch1}\n\\end{document}\n"
    ));
    assert!(super::has_live_includeonly(
        "\\documentclass{book}\n\\includeonly {ch1}\n\\begin{document}\n\\end{document}\n"
    ));
}

fn mk_nav_workspace(
    files: &[(&str, &str)],
) -> (
    crate::testing::TempDir,
    eframe::egui::Context,
    crate::backend::Backend,
    super::Workspace,
) {
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    for (rel, content) in files {
        let full = proj.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content).unwrap();
    }
    let dirs = crate::store::Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
    ws.tabs.restoring = None;
    (tmp, ctx, backend, ws)
}

#[test]
fn bug165_push_notice_replaces_matching_text_preserving_latest_action_and_timestamp() {
    let (_tmp, _ctx, _backend, mut ws) = mk_nav_workspace(&[(
        "main.tex",
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )]);
    ws.notices.clear();

    let old_time = std::time::Instant::now() - std::time::Duration::from_secs(7);
    let mut first = super::Notice::new("Pasted as a table.", super::Tone::Info).action(
        super::NoticeAction::PasteAsText("main.tex".into(), 10, "table1".into(), "raw1".into()),
    );
    first.at = old_time;
    ws.push_notice(first);

    let second = super::Notice::new("Pasted as a table.", super::Tone::Info)
        .action(super::NoticeAction::PasteAsText(
            "main.tex".into(),
            42,
            "table2".into(),
            "raw2".into(),
        ))
        .also(super::NoticeAction::DraftOff);
    ws.push_notice(second);

    assert_eq!(ws.notices.len(), 1, "duplicate text must be deduplicated");
    let kept = &ws.notices[0];
    assert_eq!(
        kept.action,
        Some(super::NoticeAction::PasteAsText(
            "main.tex".into(),
            42,
            "table2".into(),
            "raw2".into(),
        )),
        "BUG-165: newer NoticeAction payload must replace the older one"
    );
    assert_eq!(kept.also, Some(super::NoticeAction::DraftOff));
    assert!(
        kept.at > old_time,
        "BUG-165: replacement notice must refresh timestamp"
    );
}

#[test]
fn wf1_offline_definition_tie_breaks_labels_jumps_citations_and_resolves_files() {
    let main_tex = "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{figs/}}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\input{chapters/inc}\nSee \\ref{dup:active}, \\ref{dup:graph}, \\ref{dup:ambig}, \\cite{knuth84}, \\includegraphics{plot}.\n\\label{dup:active}\n\\end{document}\n";
    let inc_tex =
        "\\section{Included}\n\\label{dup:active}\n\\label{dup:graph}\n\\label{dup:ambig}\n";
    let other_tex = "\\section{Unincluded}\n\\label{dup:graph}\n\\label{dup:ambig}\n";
    let other2_tex = "\\section{Also Unincluded}\n\\label{dup:ambig}\n";
    let refs_bib = "% header\n\n@book{knuth84,\n  author = {Knuth, Donald},\n  title = {The TeXbook},\n  year = {1984}\n}\n";
    let (_tmp, _ctx, backend, mut ws) = mk_nav_workspace(&[
        ("main.tex", main_tex),
        ("chapters/inc.tex", inc_tex),
        ("unused/other.tex", other_tex),
        ("unused/other2.tex", other2_tex),
        ("refs.bib", refs_bib),
        ("figs/plot.png", "png"),
    ]);

    // Open `main.tex` in memory.
    let mut ed = super::Editor::new(main_tex, true);
    ed.path = "main.tex".into();
    ws.tabs.editors.insert("main.tex".into(), ed);
    ws.tabs.list = vec!["main.tex".into()];
    ws.tabs.active = Some("main.tex".into());

    // Line 5 (0-based): `\input{chapters/inc}` -> opens `chapters/inc.tex`.
    assert!(ws.offline_definition(&backend, "main.tex", 5, 10));
    assert_eq!(ws.tabs.active.as_deref(), Some("chapters/inc.tex"));

    // Back to `main.tex`, line 6 (0-based):
    ws.tabs.active = Some("main.tex".into());
    let line6 = ws.tabs.editors["main.tex"].doc.line(6);

    // 1. Duplicate label `dup:active` exists in `main.tex` AND `chapters/inc.tex` -> active file wins!
    let col_active = line6.find("dup:active").unwrap() + 2;
    assert!(ws.offline_definition(&backend, "main.tex", 6, col_active));
    assert_eq!(ws.tabs.active.as_deref(), Some("main.tex"));
    assert_eq!(ws.tabs.editors["main.tex"].cursor_line(), 8);

    // 2. Duplicate label `dup:graph` exists in `chapters/inc.tex` (in include graph) AND `unused/other.tex` -> include graph wins!
    let col_graph = line6.find("dup:graph").unwrap() + 2;
    assert!(ws.offline_definition(&backend, "main.tex", 6, col_graph));
    assert_eq!(ws.tabs.active.as_deref(), Some("chapters/inc.tex"));
    assert_eq!(
        ws.tabs.pending_line.get("chapters/inc.tex").copied(),
        Some(3)
    );

    // 3. Ambiguous label `dup:ambig` when two unincluded files compete (remove inc's copy) -> opens `self.panels.references` picker!
    ws.tabs.active = Some("main.tex".into());
    ws.analysis
        .lookups
        .labels
        .retain(|l| !(l.label == "dup:ambig" && l.file == "chapters/inc.tex"));
    let col_ambig = line6.find("dup:ambig").unwrap() + 2;
    ws.panels.references = None;
    assert!(ws.offline_definition(&backend, "main.tex", 6, col_ambig));
    let picker = ws
        .panels
        .references
        .as_ref()
        .expect("expected disambiguation picker");
    assert_eq!(picker.len(), 2);

    // 4. Citation `knuth84` jumps directly to `refs.bib` line 3!
    ws.tabs.active = Some("main.tex".into());
    let col_cite = line6.find("knuth84").unwrap() + 2;
    assert!(ws.offline_definition(&backend, "main.tex", 6, col_cite));
    assert_eq!(ws.tabs.active.as_deref(), Some("refs.bib"));
    assert_eq!(ws.tabs.pending_line.get("refs.bib").copied(), Some(3));

    // 5. Dirty `.bib` edit shifts `knuth84` to line 6 -> offline F12 jumps to fresh line 6!
    let shifted_bib = "\n\n\n\n\n@book{knuth84,\n  title = {The TeXbook}\n}\n";
    let mut bib_ed = super::Editor::new(shifted_bib, false);
    bib_ed.path = "refs.bib".into();
    ws.tabs.editors.insert("refs.bib".into(), bib_ed);
    ws.sync_dirty_bib_lookups("refs.bib");
    ws.tabs.active = Some("main.tex".into());
    assert!(ws.offline_definition(&backend, "main.tex", 6, col_cite));
    assert_eq!(ws.tabs.active.as_deref(), Some("refs.bib"));
    assert_eq!(ws.tabs.editors["refs.bib"].cursor_line(), 6);

    // 6. `\includegraphics{plot}` resolves via `\graphicspath{{figs/}}` to `figs/plot.png`.
    ws.tabs.active = Some("main.tex".into());
    let col_img = line6.find("plot").unwrap() + 1;
    assert!(ws.offline_definition(&backend, "main.tex", 6, col_img));
    assert_eq!(ws.tabs.active.as_deref(), Some("figs/plot.png"));
}

#[test]
fn wf1_offline_references_finds_uses_across_disk_and_dirty_buffers() {
    let main_tex = "\\documentclass{article}\n\\begin{document}\n\\label{sec:a}\nSee \\ref{sec:a}.\n\\end{document}\n";
    let ch1_tex = "Also \\cref{sec:a} here.\n";
    let (_tmp, _ctx, backend, mut ws) =
        mk_nav_workspace(&[("main.tex", main_tex), ("ch1.tex", ch1_tex)]);
    let settings = crate::store::Settings::default();

    // Dirty buffer adds a second `\ref{sec:a}` in `main.tex` before saving.
    let dirty_main = "\\documentclass{article}\n\\begin{document}\n\\label{sec:a}\nSee \\ref{sec:a} and \\eqref{sec:a}.\n\\end{document}\n";
    let mut ed = super::Editor::new(dirty_main, true);
    ed.path = "main.tex".into();
    ws.tabs.editors.insert("main.tex".into(), ed);
    ws.saves
        .buffers
        .edit("main.tex", std::time::Instant::now(), 1000);
    ws.tabs.active = Some("main.tex".into());

    // Line 3 (0-based): `See \ref{sec:a} and \eqref{sec:a}.`
    assert!(ws.offline_references(&backend, "main.tex", 3, 10));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while ws.panels.references.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for offline references"
        );
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let refs = ws.panels.references.as_ref().unwrap();
    // 3 in dirty `main.tex` (`\label`, `\ref`, `\eqref`) + 1 in `ch1.tex` (`\cref`).
    assert_eq!(refs.len(), 4, "{refs:?}");
    assert!(refs.iter().any(|r| r.0 == "ch1.tex" && r.1 == 1));
    assert_eq!(
        ws.panels.references_symbol,
        Some((lemmata_project::symbols::Kind::Label, "sec:a".into()))
    );
}

#[test]
fn wf1_references_panel_supports_keyboard_navigation_and_rename_button() {
    use egui_kittest::kittest::Queryable;

    let main_tex = "\\documentclass{article}\n\\label{sec:a}\nline 3\n\\ref{sec:a}\n";
    let ch1_tex = "ch1 line 1\n\\ref{sec:a}\n";
    let (_tmp, _ctx, backend, mut ws) =
        mk_nav_workspace(&[("main.tex", main_tex), ("ch1.tex", ch1_tex)]);
    let settings = crate::store::Settings::default();

    for (p, t) in [("main.tex", main_tex), ("ch1.tex", ch1_tex)] {
        let mut ed = super::Editor::new(t, true);
        ed.path = p.into();
        ws.tabs.editors.insert(p.into(), ed);
    }
    ws.tabs.list = vec!["main.tex".into(), "ch1.tex".into()];
    ws.tabs.active = Some("main.tex".into());
    ws.panels.references = Some(vec![
        ("main.tex".into(), 2, 7, "\\label{sec:a}".into()),
        ("ch1.tex".into(), 2, 5, "\\ref{sec:a}".into()),
    ]);
    ws.panels.references_selected = 0;
    ws.panels.references_focused = true;
    ws.panels.references_symbol = Some((lemmata_project::symbols::Kind::Label, "sec:a".into()));

    let mut h = crate::testing::cpu_harness_state(
        [900.0, 600.0],
        crate::theme::LIGHT,
        |ui,
         (ws, backend, settings): &mut (
            super::Workspace,
            crate::backend::Backend,
            crate::store::Settings,
        )| {
            ws.code_column(ui, &crate::theme::LIGHT, settings, backend);
        },
        (ws, backend, settings),
    );
    h.run_steps(2);

    // ArrowDown selects row 1 (`ch1.tex:2`) and Enter jumps there!
    h.key_press(eframe::egui::Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().0.panels.references_selected, 1);

    h.key_press(eframe::egui::Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().0.tabs.active.as_deref(), Some("ch1.tex"));
    assert_eq!(h.state().0.tabs.editors["ch1.tex"].cursor_line(), 2);

    // Clicking `Rename (F2)` opens the RenameSymbol modal!
    h.get_by_label("Rename (F2)").click();
    h.run_steps(2);
    assert!(h.state().0.overlays.rename.is_some());
}

#[test]
fn wf1_references_rename_prefills_panel_symbol_and_escape_defers_to_editor_popup() {
    use egui_kittest::kittest::Queryable;

    let main_tex = "\\documentclass{article}\nPlain text without symbols\n\\cite{knuth84}\n";
    let (_tmp, _ctx, backend, mut ws) = mk_nav_workspace(&[("main.tex", main_tex)]);
    let settings = crate::store::Settings::default();

    let mut ed = super::Editor::new(main_tex, true);
    ed.path = "main.tex".into();
    // Put cursor at line 1 col 0 (nowhere near `\cite{knuth84}`).
    ed.goto_line_col(1, 0);
    ws.tabs.editors.insert("main.tex".into(), ed);
    ws.tabs.list = vec!["main.tex".into()];
    ws.tabs.active = Some("main.tex".into());
    ws.panels.references = Some(vec![("main.tex".into(), 3, 0, "\\cite{knuth84}".into())]);
    ws.panels.references_selected = 0;
    ws.panels.references_focused = false;
    ws.panels.references_symbol = Some((lemmata_project::symbols::Kind::Cite, "knuth84".into()));

    let mut h = crate::testing::cpu_harness_state(
        [900.0, 600.0],
        crate::theme::LIGHT,
        |ui,
         (ws, backend, settings): &mut (
            super::Workspace,
            crate::backend::Backend,
            crate::store::Settings,
        )| {
            ws.code_column(ui, &crate::theme::LIGHT, settings, backend);
        },
        (ws, backend, settings),
    );
    h.run_steps(2);

    // Clicking `Rename (F2)` while cursor is at line 1 col 0 must still prefill the References
    // panel symbol (`Cite`, `"knuth84"`), not an empty Label.
    h.get_by_label("Rename (F2)").click();
    h.run_steps(2);
    {
        let rename = h
            .state()
            .0
            .overlays
            .rename
            .as_ref()
            .expect("Rename dialog should open");
        assert_eq!(rename.kind, lemmata_project::symbols::Kind::Cite);
        assert_eq!(rename.old, "knuth84");
        assert_eq!(rename.new, "knuth84");
    }
    // Close Rename modal and open the editor Find popup (which focuses the search box) while
    // the References panel stays open.
    {
        let ws = &mut h.state_mut().0;
        ws.overlays.rename = None;
        ws.tabs.editors.get_mut("main.tex").unwrap().search =
            Some(crate::editor::search::Search::open(None, "", false));
    }
    h.run_steps(2);

    // First Escape closes the editor's Find popup while keeping the References panel open.
    h.key_press(eframe::egui::Key::Escape);
    h.run_steps(2);
    assert!(
        h.state().0.tabs.editors["main.tex"].search.is_none(),
        "first Escape should close the editor Find popup"
    );
    assert!(
        h.state().0.panels.references.is_some(),
        "first Escape must not close References when an editor popup consumed it"
    );

    // Second Escape closes the References panel.
    h.key_press(eframe::egui::Key::Escape);
    h.run_steps(2);
    assert!(
        h.state().0.panels.references.is_none(),
        "second Escape should close the References panel"
    );
}

#[test]
fn wf2_nav_history_cap_back_forward_and_doc_journal_tracking() {
    let mut lines = String::from("\\documentclass{article}\n");
    for i in 2..=40 {
        lines.push_str(&format!("Line {i} content\n"));
    }
    let (_tmp, _ctx, backend, mut ws) =
        mk_nav_workspace(&[("main.tex", &lines), ("b.tex", "B1\nB2\nB3\n")]);

    let mut ed_a = super::Editor::new(&lines, true);
    ed_a.path = "main.tex".into();
    let mut ed_b = super::Editor::new("B1\nB2\nB3\n", true);
    ed_b.path = "b.tex".into();
    ws.tabs.editors.insert("main.tex".into(), ed_a);
    ws.tabs.editors.insert("b.tex".into(), ed_b);
    ws.tabs.list = vec!["main.tex".into(), "b.tex".into()];
    ws.tabs.active = Some("main.tex".into());

    // Start at main.tex line 10, col 5 -> goto_col to b.tex line 2 -> records main.tex:10:5.
    ws.tabs
        .editors
        .get_mut("main.tex")
        .unwrap()
        .goto_line_col(10, 5);
    ws.goto_col(&backend, "b.tex", 2, 1);
    assert_eq!(ws.tabs.active.as_deref(), Some("b.tex"));
    assert_eq!(ws.nav.history.back_len(), 1);

    // Insert 3 new lines at the TOP of `main.tex` via `Doc::apply` (pushes to `Doc::journal`)
    // AND flush through `editor::view::flush_journal` to verify `nav_journal` preserves edits!
    {
        let ed = ws.tabs.editors.get_mut("main.tex").unwrap();
        let cs =
            crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change::insert(
                0,
                "New1\nNew2\nNew3\n",
            )]);
        let sel = ed.doc.selection.clone();
        ed.doc
            .apply(cs, sel, crate::editor::buffer::EditKind::Input);
        crate::editor::view::flush_journal(ed);
    }

    // Navigating back maps the stored offset/line/col cleanly from line 10 -> line 13, col 5!
    assert!(ws.nav_back(&backend));
    assert_eq!(ws.tabs.active.as_deref(), Some("main.tex"));
    assert_eq!(ws.tabs.editors["main.tex"].cursor_line(), 13);
    assert_eq!(ws.tabs.editors["main.tex"].cursor_col(), 6); // 1-based col == 0-based 5 + 1
    assert_eq!(ws.nav.history.forward_len(), 1);

    // Navigating forward returns to `b.tex` line 2, col 1.
    assert!(ws.nav_forward(&backend));
    assert_eq!(ws.tabs.active.as_deref(), Some("b.tex"));
    assert_eq!(ws.tabs.editors["b.tex"].cursor_line(), 2);

    // Cap enforcement: recording 120 distinct locations caps `back` at 100.
    let mut hist = super::NavHistory::default();
    for i in 1..=120 {
        hist.record(super::NavLoc {
            file: "main.tex".into(),
            line: i,
            col: 0,
            offset: i * 10,
        });
    }
    assert_eq!(hist.back_len(), 100);
    // Oldest retained entry should be line 21 (1..=20 evicted).
    let mut popped = Vec::new();
    while let Some(loc) = hist.go_back(None) {
        popped.push(loc.line);
    }
    assert_eq!(popped.first().copied(), Some(120));
    assert_eq!(popped.last().copied(), Some(21));

    // Recent files cap (20) & recent commands cap (15) & recent projects mirror.
    for i in 0..25 {
        ws.nav.record_recent_file(&format!("f{i}.tex"));
    }
    assert_eq!(ws.nav.recent_files.len(), 20);
    assert_eq!(
        ws.nav.recent_files.front().map(|f| f.as_str()),
        Some("f24.tex")
    );

    for i in 0..20 {
        ws.nav.record_recent_command(&format!("cmd-{i}"));
    }
    assert_eq!(ws.nav.recent_commands.len(), 15);
    assert_eq!(
        ws.nav.recent_commands.front().map(String::as_str),
        Some("cmd-19")
    );

    let rec = vec![crate::store::Recent {
        path: "/tmp/proj-a".into(),
        last_opened: 1234.0,
    }];
    ws.nav.set_recent_projects(&rec);
    assert_eq!(ws.nav.projects, rec);
}

/// A project with an undefined reference (in `chapter.tex`), a TODO, a used and an unused figure.
fn preflight_workspace(
    tmp: &std::path::Path,
) -> (
    super::Workspace,
    crate::backend::Backend,
    eframe::egui::Context,
) {
    let proj = tmp.join("paper");
    std::fs::create_dir_all(proj.join("figs")).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\input{chapter}\n\\includegraphics{figs/used.png}\n\\end{document}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("chapter.tex"),
        "Hello.\nSee \\ref{missing}.\n% TODO: tighten this\n",
    )
    .unwrap();
    std::fs::write(proj.join("figs/used.png"), b"png").unwrap();
    std::fs::write(proj.join("figs/unused.png"), b"png").unwrap();
    let dirs = crate::store::Dirs {
        config: tmp.join("config"),
        data: tmp.join("data"),
        cache: tmp.join("cache"),
    };
    let ctx = eframe::egui::Context::default();
    let backend = crate::backend::Backend::new(ctx.clone(), &dirs);
    let project = backend.next_project();
    let analysis = backend
        .shell
        .open_project(project, proj.to_string_lossy().into_owned(), true)
        .unwrap();
    let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
    ws.build.outcome = Some(lemmata_tex::Outcome {
        status: lemmata_tex::Status::Success,
        duration_ms: 0,
        pdf: None,
        pdf_freshness: lemmata_tex::PdfFreshness::None,
        last_good_pdf: None,
        last_good_synctex: None,
        diagnostics: vec![],
        latexmk_failed: false,
        profile: Default::default(),
    });
    ws.build.diagnostics = vec![lemmata_log::Diagnostic {
        severity: lemmata_log::Severity::Warning,
        kind: lemmata_log::Kind::UndefinedReference {
            key: "missing".into(),
        },
        file: Some("chapter.tex".into()),
        line: Some(2),
        message: "Reference `missing' on page 1 undefined".into(),
        hint: None,
        fix: None,
        secondary: false,
    }];
    ws.build.diag_gen += 1;
    (ws, backend, ctx)
}

fn wait_preflight(ws: &mut super::Workspace, backend: &crate::backend::Backend) {
    let settings = crate::store::Settings::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ws
        .overlays
        .preflight
        .as_ref()
        .is_some_and(|p| p.gathered.is_none())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out gathering the pre-flight data"
        );
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(backend, &settings, msg);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn preflight_harness(
    ws: super::Workspace,
    backend: crate::backend::Backend,
) -> egui_kittest::Harness<
    'static,
    (
        super::Workspace,
        crate::backend::Backend,
        crate::store::Settings,
    ),
> {
    crate::testing::cpu_harness_state(
        [900.0, 760.0],
        crate::theme::LIGHT,
        |ui,
         (ws, backend, settings): &mut (
            super::Workspace,
            crate::backend::Backend,
            crate::store::Settings,
        )| {
            ws.preflight_dialog(ui.ctx(), &crate::theme::LIGHT, backend, settings);
        },
        (ws, backend, crate::store::Settings::default()),
    )
}

#[test]
fn preflight_modal_lists_badges_and_jumps_to_the_tex_line() {
    use super::preflight::{CheckId, Status};
    use egui_kittest::kittest::Queryable;

    let tmp = crate::testing::tempdir().unwrap();
    let (mut ws, backend, ctx) = preflight_workspace(tmp.path());
    let mut settings = crate::store::Settings::default();

    // Palette and Export menu route to the modal.
    ws.run_command(&ctx, "preflight", &backend, &mut settings);
    assert!(ws.modal_open() && ws.overlays.preflight.is_some());
    wait_preflight(&mut ws, &backend);

    let mut h = preflight_harness(ws, backend);
    h.run_steps(3);
    crate::testing::assert_ui_geometry(&h, "preflight modal open");
    {
        let st = h.state().0.overlays.preflight.as_ref().unwrap();
        let status = |id| st.check(id).unwrap().status;
        assert_eq!(status(CheckId::References), Status::Fail);
        assert_eq!(status(CheckId::Todos), Status::Warn);
        assert_eq!(status(CheckId::UnusedFigures), Status::Warn);
        assert_eq!(status(CheckId::Citations), Status::Pass);
        let unused = st.check(CheckId::UnusedFigures).unwrap();
        assert_eq!(unused.hits.len(), 1);
        assert_eq!(unused.hits[0].file.as_deref(), Some("figs/unused.png"));
    }
    // Badges are exposed to assistive tech with their check's name.
    assert!(
        h.query_all_by_label("Unresolved references status: FAIL")
            .next()
            .is_some()
    );
    assert!(
        h.query_all_by_label("Open TODOs status: WARN")
            .next()
            .is_some()
    );
    assert!(
        h.query_all_by_label("Citations").next().is_none(),
        "no stray label"
    );
    assert!(
        h.query_all_by_label("Unresolved citations status: PASS")
            .next()
            .is_some()
    );
    assert!(h.query_all_by_label("Export arXiv bundle").next().is_some());

    // Click-to-jump: the reference lands on chapter.tex and closes the modal.
    h.get_by_label_contains("chapter.tex:2").click();
    h.run_steps(2);
    assert!(h.state().0.overlays.preflight.is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (ws, backend, _) = h.state_mut();
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(backend, &crate::store::Settings::default(), msg);
        }
        if ws.tabs.active.as_deref() == Some("chapter.tex") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "chapter.tex never became the active tab"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn preflight_cta_exports_the_arxiv_bundle_and_is_off_in_draft_mode() {
    use egui_kittest::kittest::{NodeT, Queryable};

    let tmp = crate::testing::tempdir().unwrap();
    let (mut ws, backend, _) = preflight_workspace(tmp.path());
    ws.open_preflight(&backend);
    wait_preflight(&mut ws, &backend);
    let mut h = preflight_harness(ws, backend);
    h.run_steps(3);
    h.get_by_label("Export arXiv bundle").click();
    h.run_steps(2);
    assert!(
        h.state().0.overlays.preflight.is_none(),
        "the CTA closes the modal"
    );
    assert!(
        !h.state().0.saves.after_writes.is_empty(),
        "the CTA queues Save::Arxiv like the arXiv modal does"
    );

    // With draft on the build-settings check fails and the CTA can't be pressed.
    let (mut ws, backend, _) = preflight_workspace(tmp.path());
    ws.info.config.draft = true;
    ws.open_preflight(&backend);
    wait_preflight(&mut ws, &backend);
    let mut h = preflight_harness(ws, backend);
    h.run_steps(3);
    assert!(
        h.query_all_by_label("Build settings status: FAIL")
            .next()
            .is_some()
    );
    let cta = h.get_by_label("Export arXiv bundle");
    assert!(cta.accesskit_node().is_disabled());
    assert!(h.state().0.overlays.preflight.is_some());

    // "arXiv options…" hands over to the full packaging modal.
    h.get_by_label("arXiv options…").click();
    h.run_steps(2);
    assert!(h.state().0.overlays.preflight.is_none());
    assert!(h.state().0.overlays.arxiv_preflight.is_some());
}

#[test]
fn preflight_limits_are_remembered_per_project() {
    let tmp = crate::testing::tempdir().unwrap();
    let (mut ws, backend, _) = preflight_workspace(tmp.path());
    let l = super::preflight::Limits {
        pages: 8,
        words: 4000,
    };
    std::fs::create_dir_all(ws.root.join(".lemmata")).unwrap();
    std::fs::write(
        ws.root.join(super::preflight::LIMITS_FILE),
        super::preflight::limits_json(l),
    )
    .unwrap();
    ws.open_preflight(&backend);
    wait_preflight(&mut ws, &backend);
    let mut st = ws.overlays.preflight.take().unwrap();
    ws.refresh_preflight(&mut st);
    assert_eq!(st.limits, l);
    // 8 pages is a limit, but no PDF is loaded here: pages are unknown, not zero.
    assert_eq!(
        st.check(super::preflight::CheckId::Pages).unwrap().status,
        super::preflight::Status::Warn
    );
}

fn pump(
    ws: &mut super::Workspace,
    backend: &crate::backend::Backend,
    settings: &crate::store::Settings,
) {
    while let Ok(msg) = backend.rx.try_recv() {
        ws.on_msg(backend, settings, msg);
    }
}

/// A PDF with `n` blank letter pages.
fn blank_pdf(n: usize) -> Vec<u8> {
    let mut objs: Vec<String> = vec!["<< /Type /Catalog /Pages 2 0 R >>".into()];
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect();
    objs.push(format!(
        "<< /Type /Pages /Count {n} /Kids [{}] >>",
        kids.join(" ")
    ));
    for _ in 0..n {
        objs.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".into());
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[test]
fn pdf_compare_opens_on_the_previous_build_keeps_snapshots_and_closes() {
    let tmp = crate::testing::tempdir().unwrap();
    let (ws, backend, ctx) = preflight_workspace(tmp.path());
    let mut settings = crate::store::Settings {
        layout: "editor".into(),
        ..Default::default()
    };
    // Show the first build in the PDF pane.
    let mut ws = ws;
    ws.build.seq = 1;
    ws.pane.view.load(blank_pdf(2));
    let mut h = crate::testing::cpu_harness_state(
        [700.0, 600.0],
        crate::theme::LIGHT,
        |ui, ws: &mut super::Workspace| {
            ws.pane.view.show(ui, &crate::theme::LIGHT);
        },
        ws,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while h.state().pane.view.shown_bytes().is_none() {
        assert!(std::time::Instant::now() < deadline, "the PDF never loaded");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (ws, _) = (h.state_mut(), ());

    // No earlier PDF yet: the command opens the view anyway, and brings the PDF pane back.
    assert!(ws.compare.previous.is_none());
    let action = ws.run_command(&ctx, "compare-pdf", &backend, &mut settings);
    assert_eq!(action, Some(super::Action::Settings));
    assert_eq!(settings.layout, "split", "the PDF pane is shown for it");
    assert!(ws.compare.open.is_some());
    assert!(ws.compare.open.as_ref().unwrap().baselines.is_empty());
    ws.close_pdf_compare();
    assert!(ws.compare.open.is_none());

    // A rebuild replaces the PDF: the old one is kept as the previous build.
    ws.compare
        .note_build(1, None, ws.pane.view.latest_bytes().unwrap(), "10:00");
    let second = blank_pdf(3);
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::Pdf {
            seq: 1,
            result: Ok(second.clone()),
        },
    );
    // Same build number: an early/final pair, not a new build.
    assert!(ws.compare.previous.is_none());
    ws.build.seq = 2;
    ws.on_msg(
        &backend,
        &settings,
        crate::backend::Msg::Pdf {
            seq: 2,
            result: Ok(blank_pdf(4)),
        },
    );
    let prev = ws
        .compare
        .previous
        .as_ref()
        .expect("the replaced PDF is kept");
    assert_eq!(prev.title, "Previous build");
    assert_eq!(prev.bytes.as_deref(), Some(&second));

    // The new PDF finishes loading in the pane (a frame or two).
    let want = blank_pdf(4);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while h.state().pane.view.shown_bytes().as_deref() != Some(&want) {
        assert!(
            std::time::Instant::now() < deadline,
            "the rebuild never loaded"
        );
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let ws = h.state_mut();

    // Open again: the previous build is the first choice.
    ws.run_command(&ctx, "compare-pdf", &backend, &mut settings);
    {
        let c = ws.compare.open.as_ref().unwrap();
        assert_eq!(c.baselines.len(), 1);
        assert_eq!(c.baselines[0].id, "previous");
    }

    // Keeping a snapshot writes it under .lemmata and adds it to the choices.
    ws.pin_pdf_snapshot(&backend);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ws.compare.snapshots.is_empty() {
        assert!(std::time::Instant::now() < deadline, "no snapshot arrived");
        pump(ws, &backend, &settings);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let kept: Vec<_> = std::fs::read_dir(ws.root.join(super::pdf_compare::SNAPSHOT_DIR))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].file_name().to_string_lossy().ends_with(".pdf"));
    assert!(
        ws.notices.iter().any(|n| n.text.contains("snapshot")),
        "the author is told"
    );
    let ids: Vec<String> = ws
        .compare
        .open
        .as_ref()
        .unwrap()
        .baselines
        .iter()
        .map(|b| b.id.clone())
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert_eq!(ids[0], "previous");
}
