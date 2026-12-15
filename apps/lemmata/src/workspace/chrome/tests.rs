use super::edit_bar::heading;
use super::menus::menus;
use super::outline::{
    OutlineFloat, OutlineMeta, attach_floats_in_document_order, extract_braced_arg,
    filter_outline_with_floats, outline_panel, scan_tex_floats,
};
use super::status::status_bar;
use super::tabs::{tab_display_names, tabs_to_the_right};
use super::toolbar::ENGINES;
use crate::paths::FileKey;
use crate::workspace::{Menu, Workspace};

#[test]
fn tabs_to_the_right_handles_empty_missing_and_boundary_tabs() {
    let s = |xs: &[&str]| {
        xs.iter()
            .map(|x| crate::paths::FileKey::from(*x))
            .collect::<Vec<_>>()
    };
    assert!(tabs_to_the_right(&[], "main.tex").is_empty());
    assert!(tabs_to_the_right(&s(&["a.tex", "b.tex"]), "gone.tex").is_empty());
    assert!(tabs_to_the_right(&s(&["a.tex", "b.tex"]), "b.tex").is_empty());
    assert_eq!(
        tabs_to_the_right(&s(&["a.tex", "b.tex", "c.tex"]), "a.tex"),
        &s(&["b.tex", "c.tex"])[..]
    );
    assert_eq!(
        tabs_to_the_right(&s(&["a.tex", "b.tex", "c.tex"]), "b.tex"),
        &s(&["c.tex"])[..]
    );
}

#[test]
fn compile_menu_tectonic_selection_does_not_mutate_config_bib() {
    // BUG-081 / EGM-M3: switching compiler to Tectonic via Menu::Compile updates only
    // `config.engine` and leaves `config.bib` (Auto or Biber) unmutated.
    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    std::fs::write(proj.join("lemmata.toml"), "bib = \"biber\"\n").unwrap();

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
    let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
    let settings = crate::store::Settings::default();
    assert_eq!(ws.info.config.bib, lemmata_project::Bib::Biber);

    let (e, _) = ENGINES
        .iter()
        .find(|(_, l)| *l == "Tectonic")
        .copied()
        .unwrap();
    ws.set_config(&backend, &settings, |c| c.engine = e);
    assert_eq!(ws.info.config.engine, lemmata_project::Engine::Tectonic);
    assert_eq!(
        ws.info.config.bib,
        lemmata_project::Bib::Biber,
        "BUG-081: selecting Tectonic must not mutate Config.bib"
    );
}

#[test]
fn outline_meta_computes_subtree_totals_and_keys_in_linear_time() {
    // BUG-162: O(N) stack pass matches O(N^2) subtree sum semantics for nested, skipped,
    // and duplicate headings and scales cleanly to large theses.
    let h = |file: &str, level: u8, title: &str, words: u32| lemmata_project::Heading {
        file: file.into(),
        line: 1,
        level,
        title: title.into(),
        words,
    };
    let headings = vec![
        h("main.tex", 1, "Intro", 10),
        h("main.tex", 3, "Deep Note", 20), // skipped level 2
        h("main.tex", 2, "Background", 30),
        h("main.tex", 3, "Details", 40),
        h("main.tex", 1, "Intro", 50), // duplicate title/level/file
        h("ch2.tex", 2, "Methods", 60),
        h("ch2.tex", 0, "Part II", 5),
        h("ch2.tex", 1, "Results", 70),
    ];
    let brute: Vec<u32> = (0..headings.len())
        .map(|i| {
            headings[i..]
                .iter()
                .enumerate()
                .take_while(|(k, x)| *k == 0 || x.level > headings[i].level)
                .map(|(_, x)| x.words)
                .sum()
        })
        .collect();
    let meta = OutlineMeta::from_headings(&headings);
    assert_eq!(meta.totals, brute);
    assert_eq!(meta.totals, vec![100, 20, 70, 40, 110, 60, 75, 70]);
    assert_eq!(meta.min_level, 0);
    assert_eq!(meta.keys[0], "main.tex:1:Intro:1");
    assert_eq!(meta.keys[4], "main.tex:1:Intro:2");

    // Large-thesis smoke test (5,000 headings).
    let big: Vec<lemmata_project::Heading> = (0..5_000)
        .map(|i| h("thesis.tex", (i % 4) as u8, &format!("S{i}"), 1))
        .collect();
    let big_meta = OutlineMeta::from_headings(&big);
    assert_eq!(big_meta.totals.len(), 5_000);
    assert_eq!(big_meta.totals[0], 4); // level 0 covers levels 1, 2, 3 before next level 0
    assert_eq!(big_meta.totals[1], 3); // level 1 covers levels 2, 3
    assert_eq!(big_meta.totals[2], 2); // level 2 covers level 3
    assert_eq!(big_meta.totals[3], 1); // level 3 is a leaf
    assert!(OutlineMeta::from_headings(&[]).totals.is_empty());
}

#[test]
fn tab_display_names_disambiguates_duplicates_in_linear_time() {
    // BUG-162: O(T) HashMap basename count matches exact disambiguation semantics.
    let tabs: Vec<FileKey> = [
        "main.tex",
        "chapters/intro.tex",
        "appendix/intro.tex",
        "notes.tex",
        "sub/main.tex",
    ]
    .into_iter()
    .map(FileKey::from)
    .collect();
    assert_eq!(
        tab_display_names(&tabs),
        vec![
            "main.tex",
            "chapters/intro.tex",
            "appendix/intro.tex",
            "notes.tex",
            "sub/main.tex",
        ]
    );

    let many: Vec<FileKey> = (0..1_000)
        .map(|i| FileKey::from(format!("dir{}/section_{}.tex", i, i % 500)))
        .collect();
    let names = tab_display_names(&many);
    assert_eq!(names.len(), 1_000);
    assert_eq!(names[0], "dir0/section_0.tex");
    assert_eq!(names[500], "dir500/section_0.tex");
}

#[test]
fn ov8_chapters_submenu_status_pill_and_live_includeonly_warning() {
    use egui_kittest::kittest::Queryable;

    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("thesis");
    std::fs::create_dir_all(&proj).unwrap();
    let main_tex = "\
\\documentclass{book}
\\includeonly{ch1}
\\begin{document}
\\include{ch1}
\\include{ch2}
\\include{ch3}
\\end{document}
";
    std::fs::write(proj.join("main.tex"), main_tex).unwrap();
    for ch in ["ch1.tex", "ch2.tex", "ch3.tex"] {
        std::fs::write(proj.join(ch), "Chapter body.\n").unwrap();
    }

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
    let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
    let settings = crate::store::Settings::default();

    // Populate main.tex editor live so chapters & live `\includeonly` are immediate.
    let mut ed = crate::editor::view::Editor::new(main_tex, true);
    ed.path = "main.tex".into();
    ws.tabs.editors.insert("main.tex".into(), ed);
    ws.tabs.active = Some("main.tex".into());
    assert_eq!(
        ws.main_included_chapters(),
        vec!["ch1".to_owned(), "ch2".to_owned(), "ch3".to_owned()]
    );
    assert!(ws.main_has_live_includeonly());

    // 1. Open `Menu::Compile` -> click `"Chapters (All)"` -> transitions to `Menu::Chapters`.
    let anchor = eframe::egui::Rect::from_min_size(
        eframe::egui::pos2(720.0, 12.0),
        eframe::egui::vec2(30.0, 30.0),
    );
    ws.menu = Some(Menu::Compile(anchor));
    let mut h = crate::testing::cpu_harness_state(
        [900.0, 560.0],
        crate::theme::LIGHT,
        |ui,
         (ws, backend, settings): &mut (
            Workspace,
            crate::backend::Backend,
            crate::store::Settings,
        )| {
            let mut action = None;
            let rect = ui.max_rect();
            let bar = eframe::egui::Rect::from_min_max(
                eframe::egui::pos2(rect.left(), rect.bottom() - 30.0),
                rect.max,
            );
            status_bar(
                &mut ui.new_child(eframe::egui::UiBuilder::new().max_rect(bar)),
                &crate::theme::LIGHT,
                ws,
                settings,
                backend,
            );
            menus(
                ui.ctx(),
                &crate::theme::LIGHT,
                ws,
                settings,
                backend,
                &mut action,
            );
        },
        (ws, backend, settings),
    );
    h.run_steps(3);
    h.get_by_label("Chapters (All)").click();
    h.run_steps(3);
    assert!(matches!(h.state().0.menu, Some(Menu::Chapters(_))));
    crate::testing::assert_ui_geometry(&h, "OV-8 chapters submenu with live includeonly");

    // 2. Toggle `ch1` inside the Chapters popover -> `include_only == ["ch1"]`, triggers build.
    h.get_by_label("ch1").click();
    h.run_steps(3);
    assert_eq!(h.state().0.info.config.include_only, vec!["ch1".to_owned()]);
    assert!(h.state().0.build.after_config);

    // 3. Close popover and verify amber `1/3 chapters` status-bar pill appears and re-opens
    // `Menu::Chapters` on click!
    h.state_mut().0.menu = None;
    h.run_steps(2);
    h.get_by_label("1/3 chapters").click();
    h.run_steps(3);
    assert!(matches!(h.state().0.menu, Some(Menu::Chapters(_))));

    // 4. Selecting all remaining chapters normalizes back to empty (`All chapters`).
    h.get_by_label("ch2").click();
    h.run_steps(2);
    assert_eq!(
        h.state().0.info.config.include_only,
        vec!["ch1".to_owned(), "ch2".to_owned()]
    );
    h.get_by_label("ch3").click();
    h.run_steps(2);
    assert!(
        h.state().0.info.config.include_only.is_empty(),
        "selecting all chapters must normalize to empty (All chapters)"
    );

    // 5. Re-select `ch2` then click `"All chapters"` to clear.
    h.get_by_label("ch2").click();
    h.run_steps(2);
    assert_eq!(h.state().0.info.config.include_only, vec!["ch2".to_owned()]);
    h.get_by_label("All chapters").click();
    h.run_steps(2);
    assert!(h.state().0.info.config.include_only.is_empty());
}

#[test]
fn bug164_heading_maps_cursor_and_selection_through_command_length_change() {
    use crate::editor::buffer::{Range, Selection};
    use crate::editor::commands::Indent;
    use crate::editor::view::Editor;

    // 1. Cursor inside `{Intro}` stays on the same character when `\section` -> `\subsubsection`.
    let mut ed = Editor::new("\\section{Intro}\n", true);
    let title_start = "\\section{".len();
    ed.doc.selection = Selection::cursor(title_start + 2); // between "In" and "tro"
    heading(&mut ed, "subsubsection", Indent::Spaces(2));
    assert_eq!(ed.doc.text(), "\\subsubsection{Intro}\n");
    let head = ed.doc.selection.main().head;
    assert_eq!(
        ed.doc.slice(head, head + 3),
        "tro",
        "cursor must remain right before 'tro'"
    );

    // 2. Non-empty selection over "Intro" stays strictly over "Intro" when shrinking `\subsubsection` -> `\part`.
    let sel_from = "\\subsubsection{".len();
    let sel_to = sel_from + "Intro".len();
    ed.doc.selection = Selection::single(Range::new(sel_from, sel_to));
    heading(&mut ed, "part", Indent::Spaces(2));
    assert_eq!(ed.doc.text(), "\\part{Intro}\n");
    let main = ed.doc.selection.main();
    assert_eq!(
        ed.doc.slice(main.from(), main.to()),
        "Intro",
        "selection must remain strictly on 'Intro' after shrinking command"
    );

    // 3. Preserves leading indentation and starred headings (`\section*{Title}`).
    let mut ed2 = Editor::new("  \\section*{Title}\n", true);
    let s = "  \\section*{".len();
    ed2.doc.selection = Selection::single(Range::new(s, s + "Title".len()));
    heading(&mut ed2, "subsection", Indent::Spaces(2));
    assert_eq!(ed2.doc.text(), "  \\subsection*{Title}\n");
    let main2 = ed2.doc.selection.main();
    assert_eq!(ed2.doc.slice(main2.from(), main2.to()), "Title");
}

#[test]
fn wf5_outline_filter_preserves_ancestors_and_orders_floats_by_input_document_order() {
    let h = |file: &str, line: u32, level: u8, title: &str| lemmata_project::Heading {
        file: file.into(),
        line,
        level,
        title: title.into(),
        words: 10,
    };
    // Headings already follow `\input` document order: `ch2.tex` appears BEFORE `ch1.tex`!
    let headings = vec![
        h("ch2.tex", 1, 1, "Chapter Two"),
        h("ch2.tex", 5, 2, "Architecture"),
        h("ch1.tex", 1, 1, "Chapter One"),
        h("ch1.tex", 8, 2, "Evaluation"),
        h("ch1.tex", 12, 3, "Ablation Study"),
    ];
    let floats = vec![
        // Alphabetically ch1 comes before ch2, and unused.tex is outside document order.
        OutlineFloat {
            is_table: true,
            file: "ch1.tex".into(),
            line: 15,
            caption: "Ablation numbers".into(),
            label: Some("tab:ablation".into()),
        },
        OutlineFloat {
            is_table: false,
            file: "ch2.tex".into(),
            line: 9,
            caption: "System diagram".into(),
            label: Some("fig:arch".into()),
        },
        OutlineFloat {
            is_table: false,
            file: "unused_draft.tex".into(),
            line: 3,
            caption: "Unused".into(),
            label: Some("fig:unused".into()),
        },
    ];
    let (before, after, top) = attach_floats_in_document_order(&headings, &floats, "main.tex");
    assert!(top.is_empty());
    // Document order: fig:arch attaches to heading[1] (ch2 Architecture), tab:ablation to heading[4] (ch1 Ablation Study).
    assert_eq!(after[1].len(), 1);
    assert_eq!(after[1][0].label.as_deref(), Some("fig:arch"));
    assert_eq!(after[4].len(), 1);
    assert_eq!(after[4][0].label.as_deref(), Some("tab:ablation"));
    assert!(
        after
            .iter()
            .chain(&before)
            .all(|b| b.iter().all(|f| f.file != "unused_draft.tex")),
        "floats in files outside ws.analysis.headings must be omitted"
    );

    // Filtering by "ablation" preserves ancestor chain: Chapter One -> Evaluation -> Ablation Study, hiding Chapter Two.
    let (visible, direct) =
        filter_outline_with_floats(&headings, &before, &after, "ablation", true);
    assert_eq!(visible, vec![false, false, true, true, true]);
    assert_eq!(direct, vec![false, false, false, false, true]);

    // Filtering by a figure caption ("system diagram") preserves ancestor headings Chapter Two -> Architecture.
    let (vis_f, dir_f) =
        filter_outline_with_floats(&headings, &before, &after, "system diagram", true);
    assert_eq!(vis_f, vec![true, true, false, false, false]);
    assert_eq!(dir_f, vec![false, false, false, false, false]);

    // Live in-memory `.tex` float scanner ignores comments and extracts captions/labels.
    let tex = "\
% \\begin{figure}\\caption{Commented out}\\end{figure}
\\begin{figure}[t]
  \\centering
  \\caption[Short]{Live figure caption}
  \\label{fig:live}
\\end{figure}
\\begin{table*}
  \\caption{Results table}
  \\label{tab:res}
\\end{table*}
";
    let scanned = scan_tex_floats("main.tex", tex);
    assert_eq!(scanned.len(), 2);
    assert!(!scanned[0].is_table);
    assert_eq!(scanned[0].caption, "Live figure caption");
    assert_eq!(scanned[0].label.as_deref(), Some("fig:live"));
    assert!(scanned[1].is_table);
    assert_eq!(scanned[1].caption, "Results table");
    assert_eq!(scanned[1].label.as_deref(), Some("tab:res"));
}

#[test]
fn wf5_outline_panel_filter_figs_tables_and_context_menu() {
    use egui_kittest::kittest::Queryable;

    let tmp = crate::testing::tempdir().unwrap();
    let proj = tmp.path().join("paper");
    std::fs::create_dir_all(&proj).unwrap();
    let main_tex = "\
\\documentclass{article}
\\begin{document}
\\section{Intro}
\\label{sec:intro}
\\subsection{Details}
\\begin{figure}
  \\caption{Plot overview}
  \\label{fig:plot}
\\end{figure}
\\section{Conclusion}
\\end{document}
";
    std::fs::write(proj.join("main.tex"), main_tex).unwrap();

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
    let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
    let mut ed = crate::editor::view::Editor::new(main_tex, true);
    ed.path = "main.tex".into();
    ws.tabs.editors.insert("main.tex".into(), ed);
    ws.tabs.active = Some("main.tex".into());
    ws.analysis.headings = vec![
        lemmata_project::Heading {
            level: 2,
            title: "Intro".into(),
            file: "main.tex".into(),
            line: 3,
            words: 12,
        },
        lemmata_project::Heading {
            level: 3,
            title: "Details".into(),
            file: "main.tex".into(),
            line: 5,
            words: 8,
        },
        lemmata_project::Heading {
            level: 2,
            title: "Conclusion".into(),
            file: "main.tex".into(),
            line: 10,
            words: 5,
        },
    ];

    let mut h = crate::testing::cpu_harness_state(
        [260.0, 500.0],
        crate::theme::LIGHT,
        |ui, (ws, backend): &mut (Workspace, crate::backend::Backend)| {
            outline_panel(ui, &crate::theme::LIGHT, ws, backend);
        },
        (ws, backend),
    );
    h.run_steps(2);
    assert!(h.query_by_label("Intro").is_some());
    assert!(h.query_by_label("Conclusion").is_some());
    assert!(h.query_by_label_contains("Plot overview").is_none());

    // Toggle Figs/Tables on -> figure caption appears in outline.
    h.get_by_label("Figs/Tables").click();
    h.run_steps(2);
    assert!(h.query_by_label_contains("Fig: Plot overview").is_some());

    // Toggle Filter outline -> type "Details" -> preserves ancestor "Intro", hides "Conclusion".
    h.get_by_label("Filter outline").click();
    h.run_steps(2);
    h.get_by_label("Filter outline headings")
        .type_text("Details");
    h.run_steps(2);
    assert!(h.query_by_label("Intro").is_some());
    assert!(h.query_by_label("Details").is_some());
    assert!(h.query_by_label("Conclusion").is_none());

    // Right-click "Intro" -> context menu offers Jump to source, Show in PDF, Copy \ref{sec:intro}.
    h.get_by_label("Intro").click_secondary();
    h.run_steps(3);
    assert!(h.query_by_label("Jump to source").is_some());
    assert!(h.query_by_label("Show in PDF").is_some());
    assert!(h.query_by_label("Copy \\ref{sec:intro}").is_some());
}

#[test]
fn contract7_exception_prioritized_four_tier_status_bar_widths_and_focus_mode() {
    use egui_kittest::kittest::Queryable;

    let make_ws = |tmp: &crate::testing::TempDir| {
        let proj = tmp.path().join("thesis");
        std::fs::create_dir_all(&proj).unwrap();
        let main_tex = "\
\\documentclass{book}
\\begin{document}
\\include{ch1}
\\include{ch2}
\\section{A Very Long Methodology Section Title That Must Truncate Cleanly}
Body words here.
\\end{document}
";
        std::fs::write(proj.join("main.tex"), main_tex).unwrap();
        std::fs::write(proj.join("ch1.tex"), "Ch1\n").unwrap();
        std::fs::write(proj.join("ch2.tex"), "Ch2\n").unwrap();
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
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, false);
        let mut ed = crate::editor::view::Editor::new(main_tex, true);
        ed.path = "main.tex".into();
        ws.tabs.editors.insert("main.tex".into(), ed);
        ws.tabs.active = Some("main.tex".into());
        ws.cursor = ("main.tex".into(), 6);
        ws.cursor_col = 3;
        ws.analysis.total_words = 1234;
        ws.analysis.headings = vec![lemmata_project::Heading {
            level: 2,
            title: "A Very Long Methodology Section Title That Must Truncate Cleanly".into(),
            file: "main.tex".into(),
            line: 5,
            words: 1234,
        }];
        // Enable ALL 4 Tier 1 active exceptions simultaneously!
        ws.trusted = false;
        ws.info.config.draft = true;
        ws.info.config.include_only = vec!["ch1".into()];
        ws.build.diagnostics = vec![lemmata_log::Diagnostic {
            severity: lemmata_log::Severity::Error,
            file: Some("main.tex".into()),
            line: Some(5),
            message: "Undefined control sequence".into(),
            secondary: false,
            kind: lemmata_log::Kind::Other,
            hint: None,
            fix: None,
        }];
        let settings = crate::store::Settings {
            spell_default: "en_US".into(),
            ..Default::default()
        };
        (ws, backend, settings)
    };

    let render_at = |width: f32, focus_mode: bool, with_exceptions: bool| {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut ws, backend, settings) = make_ws(&tmp);
        ws.focus_mode = focus_mode;
        if !with_exceptions {
            ws.trusted = true;
            ws.info.config.draft = false;
            ws.info.config.include_only.clear();
            ws.build.diagnostics.clear();
        }
        let mut h = crate::testing::cpu_harness_state(
            [width, 32.0],
            crate::theme::LIGHT,
            |ui,
             (ws, backend, settings): &mut (
                Workspace,
                crate::backend::Backend,
                crate::store::Settings,
            )| {
                status_bar(ui, &crate::theme::LIGHT, ws, settings, backend);
            },
            (ws, backend, settings),
        );
        h.run_steps(2);
        (tmp, h)
    };

    // 1. Narrow `320 px` (< 340 px): ALL Tier 1 active exceptions survive; Tier 3 & Tier 4 hidden.
    let (_t1, h320) = render_at(320.0, false, true);
    assert!(h320.query_by_label("Show problems").is_some());
    assert!(
        h320.query_by_label("Restricted project: click to manage trust")
            .is_some()
    );
    assert!(h320.query_by_label("1/2 chapters").is_some());
    assert!(
        h320.query_by_label("Figures are drawn as boxes. Click to build normally again.")
            .is_some()
    );
    assert!(
        h320.query_by_label("Compiler: change it in Project settings")
            .is_none()
    );
    assert!(
        h320.query_by_label_contains("Current section:").is_none(),
        "breadcrumb must be hidden at 320 px outside Focus Mode"
    );

    // 2. Medium `520 px` (< 580 px, normal mode): Tier 2/4 visible, Tier 3 breadcrumb still hidden.
    let (_t2, h520) = render_at(520.0, false, false);
    assert!(
        h520.query_by_label("Compiler: change it in Project settings")
            .is_some()
    );
    assert!(
        h520.query_by_label("Spell-check language: change it in Project settings")
            .is_some()
    );
    assert!(
        h520.query_by_label_contains("Current section:").is_none(),
        "breadcrumb must stay hidden below 580 px outside Focus Mode"
    );

    // 3. Wide `640 px` (>= 580 px): Tier 3 clickable heading breadcrumb appears and is <= 160 px.
    let (_t3, mut h640) = render_at(640.0, false, false);
    let crumb = h640.get_by_label_contains("Current section:");
    let crumb_w = crumb.rect().width();
    assert!(
        crumb_w <= 160.5,
        "heading breadcrumb width must be capped at <= 160 px, got {crumb_w}"
    );
    crumb.click();
    h640.run_steps(2);
    assert_eq!(
        h640.state().0.overlays.palette.as_ref().map(|p| p.kind),
        Some(crate::workspace::palette::Kind::Headings),
        "clicking heading breadcrumb must open Headings palette"
    );

    // 4. Focus Mode (`F11`) at `520 px` (< 580 px): Tier 3 breadcrumb appears!
    let (_t4, h_focus) = render_at(520.0, true, false);
    let fcrumb = h_focus.get_by_label_contains("Current section:");
    assert!(fcrumb.rect().width() <= 160.5);
}

#[test]
fn wf5_extract_braced_arg_handles_prefix_collisions_and_starred_caption() {
    assert_eq!(
        extract_braced_arg("\\captionsetup{font=small}\\caption{Plot}", "\\caption"),
        Some("Plot".into())
    );
    assert_eq!(
        extract_braced_arg("\\caption*{Starred}", "\\caption"),
        Some("Starred".into())
    );
    assert_eq!(
        extract_braced_arg("\\caption*[Short]{Starred opt}", "\\caption"),
        Some("Starred opt".into())
    );
    assert_eq!(
        extract_braced_arg("\\labelformat{figure}{Fig.~#1}\\label{fig:1}", "\\label"),
        Some("fig:1".into())
    );

    let tex = "\
\\begin{figure}
  \\captionsetup{font=small}
  \\caption{Plot}
  \\labelformat{figure}{Fig.~#1}
  \\label{fig:1}
\\end{figure}
\\begin{figure}
  \\caption*{Starred}
\\end{figure}
";
    let scanned = scan_tex_floats("main.tex", tex);
    assert_eq!(scanned.len(), 2);
    assert_eq!(scanned[0].caption, "Plot");
    assert_eq!(scanned[0].label.as_deref(), Some("fig:1"));
    assert_eq!(scanned[1].caption, "Starred");
    assert_eq!(scanned[1].label, None);
}
