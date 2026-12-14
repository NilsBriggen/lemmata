//! Editor widget tests, moved from the inline `mod tests`.

use super::input::*;
use super::support::*;
use super::*;

use crate::testing;
use crate::theme;
use egui_kittest::kittest::{NodeT, Queryable};

#[test]
fn todos_and_comments_are_stepped_through_and_wrap_around() {
    let mut ed = Editor::new("a\n% TODO one\nb\n\\todo{two}\nc\n", true);
    let line = |ed: &Editor| ed.doc.line_of(ed.doc.selection.main().head);
    assert!(ed.next_todo(true));
    assert_eq!(line(&ed), 1);
    ed.next_todo(true);
    assert_eq!(line(&ed), 3);
    ed.next_todo(true);
    assert_eq!(line(&ed), 1, "wraps to the first");
    ed.next_todo(false);
    assert_eq!(line(&ed), 3, "and back to the last");
    ed.comments = vec![
        CommentMark {
            id: "x".into(),
            from: 0,
            to: 1,
            active: false,
        },
        CommentMark {
            id: "y".into(),
            from: 13,
            to: 14,
            active: true,
        },
    ];
    // BUG-036: both active and inactive open comments are visited by next_comment.
    ed.doc.selection = Selection::cursor(2);
    assert!(ed.next_comment(true));
    assert_eq!(ed.doc.selection.main(), Range::new(13, 14));
    assert!(ed.next_comment(true));
    assert_eq!(ed.doc.selection.main(), Range::new(0, 1));
    assert!(!Editor::new("none", true).next_todo(true));
}

#[test]
fn heights_after_an_edit_match_measuring_every_line() {
    // Short lines and lines long enough to wrap, so the heights differ.
    let text: String = (0..200)
        .map(|i| {
            if i % 7 == 0 {
                format!("{i} {}\n", "a long line that wraps ".repeat(8))
            } else {
                format!("{i}\n")
            }
        })
        .collect();
    let mut h = harness(Editor::new(&text, true), [420.0, 300.0]);
    h.run();
    let edit = |h: &mut egui_kittest::Harness<'static, Editor>, at: usize, s: &str| {
        let ed = h.state_mut();
        ed.doc.selection = Selection::cursor(ed.doc.line_start(at));
        crate::editor::commands::insert_text(&mut ed.doc, s);
    };
    edit(&mut h, 50, &format!("new\n{}\n", "wraps too ".repeat(30)));
    edit(&mut h, 120, "x");
    h.run();
    edit(&mut h, 10, "");
    let ed = h.state_mut();
    let s = ed.doc.line_start(9);
    ed.doc.selection = Selection::single(Range::new(s, s + 4));
    crate::editor::commands::insert_text(&mut ed.doc, "joined");
    h.run();
    h.state_mut().doc.undo();
    h.run();
    let patched = h.state().heights.clone();
    h.state_mut().heights_key.0 = u64::MAX;
    h.run();
    assert_eq!(patched, h.state().heights, "same as measuring every line");
    assert_eq!(patched.len(), h.state().doc.line_count());
}

pub fn style() -> Style {
    Style {
        font: FontId::monospace(13.0),
        line_height: 13.0 * 1.65,
        indent: Indent::Spaces(4),
        wrap: true,
        auto_close: true,
        auto_item: false,
        folding: true,
        env_sync: true,
        autocomplete: true,
        math_preview: true,
        focus: false,
        line_numbers: true,
    }
}

/// Cut with a selection and an empty cursor took out a character the clipboard never got.
fn wrapped_harness(text: &str, caret: usize) -> egui_kittest::Harness<'static, Editor> {
    editor_harness(text, caret, true)
}

#[test]
fn lines_are_laid_out_again_after_the_font_atlas_is_wiped() {
    let mut h = editor_harness("\\section{Intro}\nSome text.\n", 0, false);
    let before: Vec<Arc<Galley>> = h
        .state()
        .line_layouts
        .values()
        .map(|l| Arc::clone(&l.layout.galley))
        .collect();
    assert!(!before.is_empty(), "the visible lines are cached");
    // New text options make epaint wipe its glyph atlas (switching theme does this).
    h.ctx.all_styles_mut(|s| {
        s.visuals.text_options.font_hinting = !s.visuals.text_options.font_hinting;
    });
    h.run();
    let after = &h.state().line_layouts;
    assert!(
        !after.is_empty()
            && after
                .values()
                .all(|l| before.iter().all(|b| !Arc::ptr_eq(b, &l.layout.galley))),
        "galleys from before the wipe point at glyphs that are gone"
    );
}

#[test]
fn an_edit_elsewhere_keeps_a_lines_layout() {
    // E-01: the layout cache is per line, not per document version.
    let mut h = editor_harness("\\section{Intro}\nSome text.\nMore text.\n", 0, false);
    h.run();
    let before = h
        .state()
        .line_layouts
        .get(&2)
        .map(|e| Arc::clone(&e.layout.galley))
        .expect("line 2 is laid out and cached");
    h.state_mut().doc.apply(
        super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change::insert(0, "x")]),
        Selection::cursor(1),
        super::super::buffer::EditKind::Input,
    );
    h.run();
    let after = h
        .state()
        .line_layouts
        .get(&2)
        .map(|e| Arc::clone(&e.layout.galley))
        .expect("line 2 is still cached");
    assert!(
        Arc::ptr_eq(&before, &after),
        "an edit on line 0 must not re-shape line 2"
    );
}

#[test]
fn the_widest_line_follows_edits_both_ways() {
    // E-10: the per-line column cache is patched, and its max still shrinks on deletion.
    let mut h = editor_harness("short\na much longer line\n", 0, false);
    h.run();
    assert_eq!(h.state().widest_cols, "a much longer line".len());
    let edit = |h: &mut egui_kittest::Harness<'static, Editor>, from, to, text: &str| {
        h.state_mut().doc.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
                from,
                to,
                insert: text.into(),
            }]),
            Selection::cursor(from + text.chars().count()),
            super::super::buffer::EditKind::Input,
        );
        h.run();
    };
    edit(&mut h, 0, 5, "even longer than that line!");
    assert_eq!(h.state().widest_cols, "even longer than that line!".len());
    edit(&mut h, 0, "even longer than that line!".len(), "x");
    assert_eq!(
        h.state().widest_cols,
        "a much longer line".len(),
        "shrinks when the widest line is deleted"
    );
}

fn editor_harness(text: &str, caret: usize, wrap: bool) -> egui_kittest::Harness<'static, Editor> {
    let mut ed = Editor::new(text, true);
    ed.doc.selection = Selection::cursor(caret);
    let p = theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([300.0, 200.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &Style { wrap, ..style() },
                    egui::Id::unique("ed"),
                    "Editor",
                    &Lookups::default(),
                    &mut crate::writing::Checks::default(),
                );
            },
            ed,
        );
    h.run();
    h.get_by_label("Editor").focus();
    h.run();
    h
}

#[test]
fn right_click_keeps_the_selection_and_offers_cut_copy_paste() {
    let text = "word word word\n".repeat(30);
    let mut h = wrapped_harness(&text, 0);
    h.state_mut().doc.selection = Selection::single(Range::new(0, text.chars().count()));
    h.run();
    h.get_by_label("Editor").click_secondary();
    h.run();
    assert_eq!(
        h.state().doc.selection.main(),
        Range::new(0, text.chars().count())
    );
    assert!(h.state().spell_menu.is_some());
    assert!(h.query_by_label("Cut").is_some() && h.query_by_label("Paste").is_some());
}

#[test]
fn without_wrapping_long_lines_scroll_sideways_to_the_caret() {
    let line = "x".repeat(400);
    let mut h = editor_harness(&format!("{line}\nshort"), 0, false);
    h.key_press(egui::Key::End);
    h.run();
    h.run();
    assert!(h.state().scroll_x > 1000.0, "{}", h.state().scroll_x);
    h.key_press(egui::Key::Home);
    h.run();
    h.run();
    assert_eq!(h.state().scroll_x, 0.0);
}

#[test]
fn down_walks_the_rows_of_a_wrapped_paragraph() {
    let para = "word ".repeat(120);
    let mut h = wrapped_harness(&format!("{para}\nend"), 0);
    h.key_press(egui::Key::ArrowDown);
    h.run();
    let first = h.state().doc.selection.main().head;
    h.key_press(egui::Key::ArrowDown);
    h.run();
    let second = h.state().doc.selection.main().head;
    assert!(
        first > 0 && second > first && second < para.len(),
        "{first} {second}"
    );
}

#[test]
fn typing_in_a_wrapped_paragraph_keeps_the_view_still() {
    let para = "word ".repeat(400);
    let text = format!("{para}\n{}", "line\n".repeat(40));
    // The caret halfway through the paragraph, scrolled into view.
    let mut h = wrapped_harness(&text, 1000);
    h.state_mut().reveal = true;
    h.run();
    let before = h.state().scroll_y;
    assert!(before > 0.0);
    h.get_by_label("Editor").type_text("x");
    h.run();
    assert_eq!(h.state().scroll_y, before);
}

#[test]
fn cut_takes_out_only_what_it_copies() {
    let mut ed = Editor::new("abcdef\nghij\n", true);
    ed.doc.selection = Selection::normalized(vec![Range::new(0, 2), Range::cursor(8)], 0);
    let mut h = harness(ed, [620.0, 300.0]);
    h.run();
    h.get_by_label("Editor").click();
    h.run();
    {
        let ed = h.state_mut();
        ed.doc.selection = Selection::normalized(vec![Range::new(0, 2), Range::cursor(8)], 0);
    }
    h.event(egui::Event::Cut);
    h.run();
    assert_eq!(h.state().doc.text(), "cdef\nghij\n");
}

#[test]
fn a_whole_line_copied_without_a_selection_pastes_above_the_cursor_line() {
    let mut h = harness(Editor::new("foobar\nnext\n", true), [620.0, 300.0]);
    h.run();
    h.get_by_label("Editor").click();
    h.run();
    h.state_mut().doc.selection = Selection::cursor(3);
    h.event(egui::Event::Copy);
    h.run();
    h.event(egui::Event::Paste("foobar\n".into()));
    h.run();
    assert_eq!(h.state().doc.text(), "foobar\nfoobar\nnext\n");
    assert_eq!(
        h.state().doc.selection.main().head,
        10,
        "caret stays on its text"
    );
    // Other text still goes in at the cursor.
    h.event(egui::Event::Paste("x\n".into()));
    h.run();
    assert_eq!(h.state().doc.text(), "foobar\nfoox\nbar\nnext\n");
}

#[test]
fn draws_and_takes_typing() {
    let text = include_str!("../../../../../tests/fixtures/article/main.tex");
    let mut ed = Editor::new(text, true);
    ed.doc.selection = Selection::cursor(0);
    let p = theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([620.0, 420.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .wgpu()
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed"),
                    "Editor",
                    &Lookups::default(),
                    &mut crate::writing::Checks::default(),
                );
            },
            ed,
        );
    h.run();
    let _ = testing::WINDOW;
    h.get_by_label("Editor").click();
    h.run();
    h.get_by_label("Editor").type_text("% hello");
    h.run();
    assert!(h.state().doc.text().contains("% hello"));
    h.snapshot("editor-alone");
}

#[test]
fn folded_blocks_hide_their_lines_and_arrows_step_over_them() {
    let text = "\\section{One}\nfirst\nsecond\n\\section{Two}\n\\begin{itemize}\n  \\item a\n  \\item b\n\\end{itemize}\n% a\n% b";
    let mut ed = Editor::new(text, true);
    ed.toggle_fold(0);
    assert_eq!(ed.folds.lines(&ed.doc), [1]);
    let p = theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 300.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .wgpu()
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed"),
                    "Editor",
                    &Lookups::default(),
                    &mut crate::writing::Checks::default(),
                );
            },
            ed,
        );
    h.run();
    h.get_by_label("Editor").click();
    h.run();
    // From the end of line 1, Right goes past the folded lines to the next section.
    h.state_mut().doc.selection = Selection::cursor(13);
    h.key_press(egui::Key::ArrowRight);
    h.run();
    let head = h.state().doc.selection.main().head;
    assert_eq!(
        h.state().doc.line_of(head),
        3,
        "the cursor skips the hidden lines"
    );
    h.key_press(egui::Key::ArrowUp);
    h.run();
    assert_eq!(
        h.state().doc.line_of(h.state().doc.selection.main().head),
        0,
        "Up steps over them too"
    );
    assert_eq!(h.state().folds.lines(&h.state().doc), [1], "still folded");
    h.snapshot("editor-folded");
}

fn harness(ed: Editor, size: [f32; 2]) -> egui_kittest::Harness<'static, Editor> {
    harness_with(ed, size, Lookups::default())
}

fn harness_with(
    ed: Editor,
    size: [f32; 2],
    look: Lookups,
) -> egui_kittest::Harness<'static, Editor> {
    let p = theme::LIGHT;
    egui_kittest::Harness::builder()
        .with_max_steps(16)
        .with_size(size)
        .with_context_setup(move |ctx| {
            ctx.add_font_provider(std::sync::Arc::new(
                egui_system_font_provider::SystemFontProvider::new(),
            ));
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .wgpu()
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed"),
                    "Editor",
                    &look,
                    &mut crate::writing::Checks::default(),
                );
            },
            ed,
        )
}

/// Here about 10 ms and 80 ms; measuring every line again on each keystroke took 180 ms.
const TYPING_MS: f64 = 50.0;
/// A command's suggestions and an environment's name scan the whole file once a key: here
/// about 45 ms (from 120 and 230 before the scan borrowed the rope's lines).
const SCANNING_MS: f64 = 200.0;
const RESIZING_MS: f64 = 300.0;

/// A thesis-sized file: typing in its middle and resizing the window stay quick. The limits
/// are for an unoptimised test build on a slow CI machine; a release build is ~10 times faster.
/// Timed, so it runs alone (ci.yml), not beside the other tests:
/// `cargo test -p lemmata-app -- --ignored --test-threads=1 stay_fast`
#[test]
#[ignore]
fn typing_and_resizing_in_a_20000_line_file_stay_fast() {
    let text: String = (0..20_000)
        .map(|i| match i % 10 {
            0 => format!("\\section{{Part {i}}}\\label{{s{i}}}\n"),
            3 => format!(
                "{}\n",
                "A paragraph long enough to wrap around the editor. ".repeat(4)
            ),
            6 => format!("$x_{i} = \\frac{{a}}{{b}}$ % note\n"),
            8 => "\\begin{itemize}\\item a\\end{itemize}\n".to_owned(),
            _ => format!("Line {i} of text.\n"),
        })
        .collect();
    let mut ed = Editor::new(&text, true);
    ed.center_line = Some(10_000);
    let mut h = harness(ed, [900.0, 700.0]);
    h.run();
    h.get_by_label("Editor").click();
    h.run();
    let at = h.state().doc.line_start(10_000);
    h.state_mut().doc.selection = Selection::cursor(at);
    h.run();
    let frame = |h: &mut egui_kittest::Harness<'static, Editor>| {
        let t = std::time::Instant::now();
        h.step();
        t.elapsed()
    };
    let mut typing: Vec<_> = (0..30)
        .map(|_| {
            h.get_by_label("Editor").type_text("x");
            frame(&mut h)
        })
        .collect();
    typing.sort();
    // A command being typed (the suggestions list), then an environment's name (its \end follows).
    let mut commands: Vec<_> = (0..10)
        .map(|_| {
            h.get_by_label("Editor").type_text("\\s");
            frame(&mut h)
        })
        .collect();
    commands.sort();
    let env = h.state().doc.line_start(10_008) + "\\begin{item".len();
    h.state_mut().doc.selection = Selection::cursor(env);
    h.run();
    let mut renaming: Vec<_> = (0..10)
        .map(|_| {
            h.get_by_label("Editor").type_text("z");
            frame(&mut h)
        })
        .collect();
    renaming.sort();
    let mut resizing: Vec<_> = (0..10)
        .map(|i| {
            h.set_size(egui::vec2(900.0 - 20.0 * i as f32, 700.0));
            frame(&mut h)
        })
        .collect();
    resizing.sort();
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    eprintln!(
        "20k lines: typing median {:.1} ms, max {:.1} ms; resizing median {:.1} ms, max {:.1} ms",
        ms(typing[15]),
        ms(typing[29]),
        ms(resizing[5]),
        ms(resizing[9])
    );
    eprintln!(
        "20k lines: a command median {:.1} ms; an environment's name median {:.1} ms",
        ms(commands[5]),
        ms(renaming[5])
    );
    assert!(
        h.state()
            .doc
            .line(10_008)
            .ends_with("\\end{itemzzzzzzzzzzize}"),
        "the \\end followed"
    );
    assert!(h.state().doc.line(10_000).starts_with("xxx"));
    assert!(ms(typing[15]) < TYPING_MS, "typing: {typing:?}");
    assert!(ms(commands[5]) < SCANNING_MS, "commands: {commands:?}");
    assert!(ms(renaming[5]) < SCANNING_MS, "renaming: {renaming:?}");
    assert!(ms(resizing[5]) < RESIZING_MS, "resizing: {resizing:?}");

    // Warm highlighter states past line 15,000 so the converging jump tests true O(1)
    // convergence rather than cold-cache catch-up (`ED-10`).
    h.state_mut().center_line = Some(15_000);
    for _ in 0..40 {
        h.step();
        if !h.state().hl.needs_repaint() {
            break;
        }
    }
    assert!(
        !h.state().hl.needs_repaint(),
        "highlighter must converge after initial jump to 15k"
    );
    h.state_mut().center_line = Some(50);
    h.step();

    // Converging 15k-line jump (`ED-10`): edit plain prose at line 50, jump to line 15,000.
    let line50 = h.state().doc.line_start(50);
    h.state_mut().doc.apply(
        super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
            from: line50,
            to: line50,
            insert: "edited ".into(),
        }]),
        Selection::cursor(line50 + 7),
        super::super::buffer::EditKind::Input,
    );
    h.state_mut().center_line = Some(15_000);
    let conv_jump = frame(&mut h);
    assert!(
        !h.state().hl.needs_repaint(),
        "converging edit at line 50 must keep line 15,000 converged without catch-up"
    );

    // Non-converging 15k-line jump (`ED-10`): open `\begin{verbatim}` at line 50, jump to 15,000.
    let line50_b = h.state().doc.line_start(50);
    h.state_mut().doc.apply(
        super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
            from: line50_b,
            to: line50_b,
            insert: "\\begin{verbatim}\n".into(),
        }]),
        Selection::cursor(line50_b),
        super::super::buffer::EditKind::Input,
    );
    h.state_mut().center_line = Some(15_000);
    let nonconv_jump = frame(&mut h);
    assert!(
        h.state().hl.needs_repaint(),
        "non-converging 15k-line verbatim edit must defer catch-up instead of stalling"
    );

    // 20k-line O(N) `fold_all` (`ED-12`).
    let fold_t = std::time::Instant::now();
    {
        let ed = h.state_mut();
        ed.folds.fold_all(&ed.doc);
    }
    let fold_elapsed = fold_t.elapsed();

    // 20k-line viewport grammar extraction (`WR-9`, `BUG-114`).
    let gram_t = std::time::Instant::now();
    let paras = crate::writing::grammar::paragraphs_in_range(
        &h.state().doc,
        14_940,
        15_090,
        lemmata_project::prose::State::default(),
    );
    let gram_elapsed = gram_t.elapsed();

    eprintln!(
        "20k lines extra: conv_jump {:.1} ms, nonconv_jump {:.1} ms, fold_all {:.1} ms, viewport_grammar {:.2} ms ({} paras)",
        ms(conv_jump),
        ms(nonconv_jump),
        ms(fold_elapsed),
        ms(gram_elapsed),
        paras.len()
    );
    let jump_limit = if cfg!(debug_assertions) {
        SCANNING_MS
    } else {
        16.0
    };
    // The non-converging jump does its bounded catch-up, which is ~129 ms in a debug build
    // here and was 237 ms on a loaded CI runner: 3x the local p95 leaves room for the runner
    // without hiding an O(N) stall (a whole 20k-line rescan is seconds).
    let nonconv_limit = if cfg!(debug_assertions) { 400.0 } else { 16.0 };
    let fold_limit = if cfg!(debug_assertions) {
        SCANNING_MS
    } else {
        16.0
    };
    let gram_limit = if cfg!(debug_assertions) { 15.0 } else { 2.0 };
    assert!(
        ms(conv_jump) < jump_limit,
        "converging jump too slow: {:.1} ms",
        ms(conv_jump)
    );
    assert!(
        ms(nonconv_jump) < nonconv_limit,
        "non-converging jump too slow: {:.1} ms",
        ms(nonconv_jump)
    );
    assert!(
        ms(fold_elapsed) < fold_limit,
        "20k fold_all too slow: {:.1} ms",
        ms(fold_elapsed)
    );
    assert!(
        ms(gram_elapsed) < gram_limit,
        "viewport grammar too slow: {:.2} ms",
        ms(gram_elapsed)
    );
}

/// A shortcut's command from the palette does what its keys do.
#[test]
fn a_queued_command_runs_as_its_keys_would() {
    let mut h = harness(Editor::new("one two", true), [560.0, 420.0]);
    h.run();
    h.get_by_label("Editor").click();
    h.run();
    h.state_mut().doc.selection = Selection::single(Range::new(4, 7));
    h.state_mut().queued = Some("bold");
    h.run();
    assert_eq!(h.state().doc.text(), "one \\textbf{two}");
    assert!(h.state().queued.is_none());
    h.state_mut().queued = Some("goto-line");
    h.run();
    assert!(h.state().search.as_ref().is_some_and(|s| s.goto.is_some()));
}

#[test]
fn the_suggestions_scroll_with_the_wheel_and_their_bar() {
    let mut h = harness(
        Editor::new("\\begin{document}\n\n\\end{document}", true),
        [560.0, 420.0],
    );
    h.run();
    h.get_by_label("Editor").click();
    h.run();
    h.state_mut().doc.selection = Selection::cursor(17);
    h.get_by_label("Editor").type_text("\\s");
    h.run();
    let n = h.state().completion.as_ref().map_or(0, |c| c.items.len());
    assert!(n > 6, "enough suggestions to scroll: {n}");
    let list = h.get_by_label("Suggestions").rect();
    let top =
        |h: &egui_kittest::Harness<'static, Editor>| h.state().completion.as_ref().unwrap().top;
    // A touchpad: a few points at a time, which must add up to whole rows.
    h.hover_at(list.center());
    for _ in 0..12 {
        h.input_mut().events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -6.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Trackpad,
        });
        h.run();
    }
    let after_wheel = top(&h);
    assert!(after_wheel > 0, "the wheel scrolled the list");
    // Dragging the bar to the bottom shows the last rows.
    let bar = egui::pos2(list.right() - 3.5, list.top() + 4.0);
    h.drag_at(bar);
    h.run();
    h.hover_at(egui::pos2(bar.x, list.bottom() + 40.0));
    h.run();
    h.drop_at(egui::pos2(bar.x, list.bottom() + 40.0));
    h.run();
    assert_eq!(top(&h), n - 6, "dragged to the end");
}

#[test]
fn typing_a_minted_block_key_by_key_and_enter_adds_its_end() {
    for keys in ["\\begin{minted}{python}", "\\begin{minted}{python"] {
        let mut h = harness(Editor::new("", true), [560.0, 320.0]);
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        // One key at a time, as typed: braces close themselves and popups open.
        for c in keys.chars() {
            h.get_by_label("Editor").type_text(&c.to_string());
            h.run();
        }
        // The language list may be open: Enter picks python, a second Enter is the new line.
        if h.state().completion.is_some() {
            h.key_press(egui::Key::Enter);
            h.run();
        }
        h.key_press(egui::Key::Enter);
        h.run();
        let text = h.state().doc.text();
        assert!(
            text.starts_with("\\begin{minted}{python}\n") && text.ends_with("\n\\end{minted}"),
            "{keys}: {text:?}"
        );
    }
}

#[test]
fn typing_a_command_offers_completions_and_enter_inserts_a_snippet() {
    let mut h = harness(
        Editor::new("\\begin{document}\n\n\\end{document}", true),
        [560.0, 320.0],
    );
    h.run();
    h.get_by_label("Editor").click();
    h.run();
    h.state_mut().doc.selection = Selection::cursor(17);
    h.get_by_label("Editor").type_text("\\subsec");
    h.run();
    let first = h
        .state()
        .completion
        .as_ref()
        .map(|c| c.items[0].0.label.clone());
    assert_eq!(first.as_deref(), Some("\\subsection"));
    let blink = h.state().last_activity;
    h.state_mut().last_activity = f64::NEG_INFINITY;
    h.step();
    h.run();
    h.snapshot("completion");
    h.state_mut().last_activity = blink;
    h.key_press(egui::Key::Enter);
    h.run();
    let ed = h.state();
    assert_eq!(ed.doc.line(1), "\\subsection{}");
    assert_eq!(
        ed.doc.selection.main().head,
        17 + 12,
        "the cursor is in the braces"
    );
    assert!(ed.completion.is_none());
    // \begin{ite + Enter: the whole environment, its \end and the cursor on the item.
    h.state_mut().doc.selection = Selection::cursor(h.state().doc.line_end(1));
    h.key_press(egui::Key::Escape);
    h.run();
    h.key_press(egui::Key::End);
    h.key_press(egui::Key::Enter);
    h.run();
    h.get_by_label("Editor").type_text("\\begin{ite");
    h.run();
    assert_eq!(
        h.state()
            .completion
            .as_ref()
            .map(|c| c.items[0].0.label.clone())
            .as_deref(),
        Some("itemize")
    );
    h.key_press(egui::Key::Enter);
    h.run();
    let text = h.state().doc.text();
    assert!(
        text.contains("\\begin{itemize}\n    \\item \n\\end{itemize}"),
        "{text}"
    );
    // Renaming the \begin renames the \end.
    h.get_by_label("Editor").type_text("x");
    h.run();
    assert!(h.state().doc.text().contains("\\item x"));
}

#[test]
fn maths_is_previewed_and_completed_with_glyphs() {
    crate::writing::render::set_macros(Default::default());
    let text = "Energy $E = \\frac{m}{2} v^2 + \\sqrt{x}$ here.\n\nNext $x = \\";
    let mut h = harness(Editor::new(text, true), [560.0, 320.0]);
    h.run();
    h.get_by_label("Editor").click();
    h.run();
    h.state_mut().doc.selection = Selection::cursor(14);
    h.run();
    h.run();
    let start = std::time::Instant::now();
    while h
        .state()
        .last_math
        .as_ref()
        .is_none_or(|(_, _, _, m)| m.size.x < 80.0)
    {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.step();
    }
    let blink = h.state().last_activity;
    h.state_mut().last_activity = f64::INFINITY;
    h.step();
    h.snapshot("math-preview");
    h.state_mut().last_activity = blink;
    // \al in maths: \alpha first, with its glyph.
    let end = h.state().doc.len();
    h.state_mut().doc.selection = Selection::cursor(end);
    h.get_by_label("Editor").type_text("al");
    h.run();
    let top: Vec<String> = h
        .state()
        .completion
        .as_ref()
        .unwrap()
        .items
        .iter()
        .take(3)
        .map(|i| i.0.label.to_string())
        .collect();
    assert!(top.contains(&"\\alpha".to_owned()), "{top:?}");
    let formulas: Vec<String> = h
        .state()
        .completion
        .as_ref()
        .unwrap()
        .items
        .iter()
        .take(6)
        .map(|item| item.0.preview.as_ref().unwrap().to_string())
        .collect();
    let start = std::time::Instant::now();
    loop {
        let pending = formulas.iter().any(|tex| {
            crate::writing::render::render(&h.ctx, tex, false, 15.0 * 0.95 * 1.21, theme::LIGHT.ink)
                .is_err()
        });
        if !pending {
            break;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.step();
    }
    h.state_mut().last_activity = f64::NEG_INFINITY;
    h.step();
    h.run();
    h.snapshot_options(
        "completion-maths",
        &egui_kittest::SnapshotOptions::new().max_failed_pixels(
            egui_kittest::OsThreshold::new(100)
                .macos(2000)
                .windows(2000),
        ),
    );
}

#[test]
fn resting_on_an_input_shows_its_first_lines() {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article");
    let look = Lookups {
        files: vec!["chapters/method.tex".into(), "main.tex".into()],
        root: fixture,
        ..Default::default()
    };
    let mut h = harness_with(
        Editor::new("Intro.\n\\input{chapters/method}\n", true),
        [560.0, 320.0],
        look,
    );
    h.run();
    // Over "method" on line 2.
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(pos2(200.0, 12.0 + 21.45 * 1.5)));
    h.run();
    // The card comes after resting 300 ms; a loaded runner can take longer than one wait.
    let start = std::time::Instant::now();
    while h.state().hover.is_none() && start.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(50));
        h.run();
    }
    assert!(h.state().hover.is_some(), "the card shows");
    // Wait for the background `\input` preview reader to finish before snapshotting.
    let load_start = std::time::Instant::now();
    loop {
        h.run();
        if h.query_by_label("Loading preview…").is_none()
            || load_start.elapsed() >= std::time::Duration::from_secs(5)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    h.run();
    h.snapshot("hover-input");
}

#[test]
fn editor_publishes_its_value_and_main_selection() {
    let mut h = harness(Editor::new("é\nbeta", true), [560.0, 320.0]);
    h.state_mut().doc.selection = Selection::single(Range::new(4, 1));
    h.run();
    let node = h.get_by_label("Editor").accesskit_node();
    assert_eq!(node.value(), Some("é\nbeta".to_owned()));
    let selection = node.text_selection().expect("the selection is published");
    assert_eq!(selection.start().to_raw().character_index, 1);
    assert_eq!(selection.end().to_raw().character_index, 4);
}

#[test]
fn editor_accessibility_reuses_unchanged_snapshots() {
    let mut h = harness(Editor::new("é\nbeta", true), [560.0, 320.0]);
    h.run();
    ACCESSKIT_TEXT_CONVERSIONS.with(|n| n.set(0));
    ACCESSKIT_LENGTH_CONSTRUCTIONS.with(|n| n.set(0));
    for _ in 0..100 {
        h.step();
    }
    assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 0);
    assert_eq!(ACCESSKIT_LENGTH_CONSTRUCTIONS.with(std::cell::Cell::get), 0);

    h.state_mut().doc.selection = Selection::single(Range::new(4, 1));
    h.run();
    let node = h.get_by_label("Editor").accesskit_node();
    let selection = node.text_selection().unwrap();
    assert_eq!(selection.start().to_raw().character_index, 1);
    assert_eq!(selection.end().to_raw().character_index, 4);
    assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 0);

    h.get_by_label("Editor").click();
    h.get_by_label("Editor").type_text("x");
    h.run();
    assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 1);
    assert_eq!(ACCESSKIT_LENGTH_CONSTRUCTIONS.with(std::cell::Cell::get), 1);
    assert!(h.state_mut().doc.undo());
    h.run();
    assert_eq!(
        h.get_by_label("Editor").accesskit_node().value(),
        Some("é\nbeta".into())
    );
    assert!(h.state_mut().doc.redo());
    h.run();
    assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 3);
    h.state_mut().doc.replace_all("replacement λ");
    h.run();
    assert_eq!(
        h.get_by_label("Editor").accesskit_node().value(),
        Some("replacement λ".into())
    );
    assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 4);

    h.state_mut().toggle_fold(0);
    h.set_size(egui::vec2(700.0, 320.0));
    h.run();
    assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 4);
    assert_eq!(ACCESSKIT_LENGTH_CONSTRUCTIONS.with(std::cell::Cell::get), 4);
}

#[test]
fn paragraphs_scrolled_to_are_sent_for_grammar_without_an_edit() {
    let p = theme::LIGHT;
    let text: String = (0..300)
        .map(|i| format!("Paragraph {i} has words.\n\n"))
        .collect();
    let mut checks = crate::writing::Checks::default();
    checks.grammar.configure("local", "", "en");
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let log = sent.clone();
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 300.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                let out = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed"),
                    "Editor",
                    &Lookups::default(),
                    &mut checks,
                );
                log.borrow_mut().extend(out.grammar_check);
            },
            Editor::new(&text, true),
        );
    h.run();
    h.run();
    assert!(sent.borrow().iter().any(|t| t.contains("Paragraph 0 ")));
    assert!(!sent.borrow().iter().any(|t| t.contains("Paragraph 250 ")));
    h.state_mut().center_line = Some(500);
    h.run();
    h.run();
    h.run();
    assert!(sent.borrow().iter().any(|t| t.contains("Paragraph 250 ")));
}

#[test]
fn grammar_findings_are_underlined_where_they_are_in_the_source() {
    let p = theme::LIGHT;
    let text = "Intro.\n\nWe has \\emph{robust} methods.";
    let mut checks = crate::writing::Checks::default();
    checks.grammar.configure("local", "", "en");
    checks.grammar.store(
        "We has robust methods.".into(),
        vec![lemmata_grammar::Match {
            offset: 3,
            length: 3,
            message: "Use “have” with “we”.".into(),
            short_message: String::new(),
            replacements: vec!["have".into()],
            rule_id: "HE_VERB_AGR".into(),
            category: "GRAMMAR".into(),
        }],
    );
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 200.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .wgpu()
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed"),
                    "Editor",
                    &Lookups::default(),
                    &mut checks,
                );
            },
            Editor::new(text, true),
        );
    h.run();
    h.run();
    let marks: Vec<(usize, usize, bool)> = h
        .state()
        .grammar_marks
        .1
        .iter()
        .map(|g| (g.from, g.to, g.editable))
        .collect();
    assert_eq!(marks, [(11, 14, true)], "\"has\" on line 3");
    h.snapshot("grammar");
}

#[test]
fn multi_field_snippet_survives_frames_typing_and_tab() {
    let p = theme::LIGHT;
    let mut checks = crate::writing::Checks::default();
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 200.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-snip"),
                    "Editor",
                    &Lookups::default(),
                    &mut checks,
                );
            },
            Editor::new("", true),
        );
    h.run();
    h.state_mut()
        .insert_template(r"\frac{${a}}{${b}}", Indent::Spaces(2));
    h.run_steps(2);
    assert!(
        h.state().snippet.is_some(),
        "snippet must remain active across frames after insertion"
    );
    // Typing into the first field must keep the snippet alive, then Tab jumps to the second.
    h.ctx
        .memory_mut(|m| m.request_focus(egui::Id::unique("ed-snip")));
    h.run();
    h.input_mut().events.push(egui::Event::Text("x".into()));
    h.run_steps(2);
    assert!(
        h.state().snippet.is_some(),
        "snippet must remain active after typing into a field"
    );
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    h.input_mut().events.push(egui::Event::Text("y".into()));
    h.run_steps(2);
    assert_eq!(h.state().doc.text(), r"\frac{x}{y}");
}

#[test]
fn poisoned_spell_menu_mutex_recovers_without_panicking() {
    use egui_kittest::kittest::Queryable;

    // Case 1: poisoned after populating suggestions.
    let p = theme::LIGHT;
    let mut checks = crate::writing::Checks::default();
    let cell = std::sync::Arc::new(std::sync::Mutex::new(None));
    let c = cell.clone();
    let _ = std::thread::spawn(move || {
        let mut guard = c.lock().unwrap();
        *guard = Some(vec!["fixed".into()]);
        panic!("simulated spell_suggest panic while holding lock");
    })
    .join();
    assert!(cell.is_poisoned());
    let mut ed = Editor::new("mispelled", true);
    ed.spell_menu = Some(SpellMenu {
        doc_version: ed.doc.version,
        word: "mispelled".into(),
        raw: "mispelled".into(),
        from: 0,
        to: 9,
        at: pos2(20.0, 20.0),
        quick_fix: false,
        selected: 0,
        suggestions: cell,
    });
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 200.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-poison-spell"),
                    "Editor",
                    &Lookups::default(),
                    &mut checks,
                );
            },
            ed,
        );
    h.run_steps(2);
    assert!(h.query_by_label("fixed").is_some());

    // Case 2: poisoned while still `None` must fall back to "No suggestions" (not "Finding…").
    let cell_empty = std::sync::Arc::new(std::sync::Mutex::new(None));
    let c2 = cell_empty.clone();
    let _ = std::thread::spawn(move || {
        let _guard = c2.lock().unwrap();
        panic!("simulated spell_suggest panic before writing");
    })
    .join();
    assert!(cell_empty.is_poisoned());
    let ver = h.state().doc.version;
    h.state_mut().spell_menu = Some(SpellMenu {
        doc_version: ver,
        word: "mispelled".into(),
        raw: "mispelled".into(),
        from: 0,
        to: 9,
        at: pos2(20.0, 20.0),
        quick_fix: false,
        selected: 0,
        suggestions: cell_empty,
    });
    h.run_steps(2);
    assert!(h.query_by_label("No suggestions").is_some());
    assert!(h.query_by_label("Finding suggestions…").is_none());
}

fn editor_harness_with_lookups(
    text: &str,
    caret: usize,
    lookups: Lookups,
) -> egui_kittest::Harness<'static, Editor> {
    let mut ed = Editor::new(text, true);
    ed.doc.selection = Selection::cursor(caret);
    let p = theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 260.0])
        .with_context_setup(move |ctx| {
            ctx.add_font_provider(std::sync::Arc::new(
                egui_system_font_provider::SystemFontProvider::new(),
            ));
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-p2b"),
                    "Editor",
                    &lookups,
                    &mut crate::writing::Checks::default(),
                );
            },
            ed,
        );
    h.run();
    h.get_by_label("Editor").focus();
    h.run();
    h
}

#[test]
fn ed2_tab_accepts_completion_preserves_outer_snippet_and_strips_braces() {
    let mut look = Lookups::default();
    look.labels.push(lemmata_project::extras::Label {
        label: "eq:main".into(),
        file: "main.tex".into(),
        line: 1,
        context: "x=1".into(),
        env: "equation".into(),
        snippet: String::new(),
        graphic: String::new(),
    });
    let mut h = editor_harness_with_lookups("", 0, look);
    // Insert a 2-field outer snippet whose first field is inside \ref{...}.
    h.state_mut()
        .insert_template(r"See \ref{${}} and ${after}", Indent::Spaces(2));
    h.run_steps(2);
    assert!(h.state().snippet.is_some());
    // Type "eq" inside field 0 -> opens completion popup for "eq:main".
    h.input_mut().events.push(egui::Event::Text("eq".into()));
    h.run_steps(2);
    assert!(
        h.state().completion.is_some(),
        "completion should open inside snippet field"
    );
    // Pressing Tab accepts completion (precedence over snippet Tab) AND preserves outer snippet.
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    assert_eq!(h.state().doc.text(), r"See \ref{eq:main} and after");
    assert!(
        h.state().snippet.is_some(),
        "Accepting Apply::Text must preserve the outer snippet"
    );
    // Next Tab advances to the second field ("after").
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    assert_eq!(h.state().selected_text(), "after");

    // Brace-aware insertion: accepting \section before existing `{Title}` does not add `{}`.
    let mut h2 = editor_harness_with_lookups(r"\se{Title}", 3, Lookups::default());
    h2.input_mut().events.push(egui::Event::Text("c".into()));
    h2.run_steps(2);
    let idx = h2
        .state()
        .completion
        .as_ref()
        .expect("completion open")
        .items
        .iter()
        .position(|(it, _)| &*it.label == "\\section")
        .expect("\\section present");
    h2.state_mut().completion.as_mut().unwrap().selected = idx;
    h2.key_press(egui::Key::Tab);
    h2.run_steps(2);
    assert_eq!(h2.state().doc.text(), r"\section{Title}");
}

#[test]
fn ed5_single_field_snippet_tab_exit_and_closing_delim_delete() {
    let mut h = editor_harness_with_lookups("", 0, Lookups::default());
    h.state_mut()
        .insert_template(r"\textbf{${}}", Indent::Spaces(2));
    h.run_steps(2);
    assert!(
        h.state().snippet.is_some(),
        "single-field snippet with exit > field.end must activate"
    );
    h.input_mut().events.push(egui::Event::Text("bold".into()));
    h.run_steps(2);
    assert!(h.state().snippet.is_some());
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    assert!(h.state().snippet.is_none());
    assert_eq!(
        h.state().doc.selection.main().head,
        r"\textbf{bold}".chars().count(),
        "Tab exits past the closing brace"
    );

    // Deleting the closing `}` collapses exit <= field.end and immediately ends the snippet.
    let mut h2 = editor_harness_with_lookups("", 0, Lookups::default());
    h2.state_mut()
        .insert_template(r"\textbf{${}}", Indent::Spaces(2));
    h2.run_steps(2);
    assert!(h2.state().snippet.is_some());
    h2.key_press(egui::Key::Delete);
    h2.run_steps(2);
    assert_eq!(h2.state().doc.text(), r"\textbf{");
    assert!(
        h2.state().snippet.is_none(),
        "deleting closing delimiter must clear single-field snippet"
    );
}

#[test]
fn ed9_paired_env_completion_syncs_in_one_undo_and_handles_utf8() {
    let doc = "\\begin{al}\nx\n\\end{al}";
    let mut h = editor_harness_with_lookups(doc, 9, Lookups::default());
    h.state_mut().complete_wanted = Some(true);
    h.run_steps(2);
    let idx = h
        .state()
        .completion
        .as_ref()
        .expect("env completion open")
        .items
        .iter()
        .position(|(it, _)| &*it.label == "align")
        .expect("align present");
    h.state_mut().completion.as_mut().unwrap().selected = idx;
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().doc.text(), "\\begin{align}\nx\n\\end{align}");
    assert_eq!(
        h.state().doc.selection.main().head,
        "\\begin{align}".chars().count()
    );
    // One undo reverts BOTH \begin{align} and \end{align}.
    h.state_mut().doc.undo();
    assert_eq!(h.state().doc.text(), doc);

    // Non-ASCII environment name: cursor advances by char count, not UTF-8 byte length.
    let udoc = "\\begin{übung}\n\\end{übung}\n\\begin{üb}\n\\end{üb}";
    let caret = "\\begin{übung}\n\\end{übung}\n\\begin{üb".chars().count();
    let mut h2 = editor_harness_with_lookups(udoc, caret, Lookups::default());
    h2.state_mut().complete_wanted = Some(true);
    h2.run_steps(2);
    let idx = h2
        .state()
        .completion
        .as_ref()
        .expect("unicode env completion open")
        .items
        .iter()
        .position(|(it, _)| &*it.label == "übung")
        .expect("übung present");
    h2.state_mut().completion.as_mut().unwrap().selected = idx;
    h2.key_press(egui::Key::Enter);
    h2.run_steps(2);
    assert_eq!(
        h2.state().doc.text(),
        "\\begin{übung}\n\\end{übung}\n\\begin{übung}\n\\end{übung}"
    );
    assert_eq!(
        h2.state().doc.selection.main().head,
        "\\begin{übung}\n\\end{übung}\n\\begin{übung}"
            .chars()
            .count()
    );
}

#[test]
fn bug122_shift_arrows_and_shift_enter_are_not_swallowed_by_completion() {
    let mut h = editor_harness_with_lookups("\\se\nsecond", 3, Lookups::default());
    h.state_mut().complete_wanted = Some(true);
    h.run_steps(2);
    assert!(h.state().completion.is_some());
    // Shift+ArrowDown extends selection rather than stepping the popup.
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowDown);
    h.run_steps(2);
    assert!(
        !h.state().doc.selection.main().is_empty(),
        "Shift+ArrowDown must extend selection instead of moving popup selection"
    );

    // Shift+Enter inserts a newline instead of accepting completion.
    let mut h2 = editor_harness_with_lookups("\\sec", 4, Lookups::default());
    h2.state_mut().complete_wanted = Some(true);
    h2.run_steps(2);
    assert!(h2.state().completion.is_some());
    h2.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Enter);
    h2.run_steps(2);
    assert_eq!(h2.state().doc.text(), "\\sec\n");
}

#[test]
fn bug039_multiline_regex_search_renders_without_panicking() {
    let mut h = editor_harness_with_lookups("alpha\n\nbeta\ngamma", 0, Lookups::default());
    let mut s = Search::open(None, r"alpha\n\nbeta", false);
    s.regexp = true;
    h.state_mut().search = Some(s);
    h.run_steps(2);
    let matches = h
        .state()
        .search
        .as_ref()
        .unwrap()
        .matches_between(7, 11)
        .collect::<Vec<_>>();
    assert_eq!(matches, vec![(0, 11)]);
}

#[test]
fn ed7_smart_enter_expands_pairs_and_closes_display_math_unless_shift() {
    // {|} expansion on Enter.
    let mut h = editor_harness_with_lookups("\\foo{}", 5, Lookups::default());
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().doc.text(), "\\foo{\n    \n}");

    // Standalone \[ auto-close on Enter.
    let mut h2 = editor_harness_with_lookups("\\[", 2, Lookups::default());
    h2.key_press(egui::Key::Enter);
    h2.run_steps(2);
    assert_eq!(h2.state().doc.text(), "\\[\n    \n\\]");

    // Shift+Enter bypasses smart Enter expansion.
    let mut h3 = editor_harness_with_lookups("\\foo{}", 5, Lookups::default());
    h3.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Enter);
    h3.run_steps(2);
    assert_eq!(h3.state().doc.text(), "\\foo{\n}");
}

#[test]
fn ed7_auto_item_continues_when_enabled_and_respects_shift_bypass() {
    let src = "\\begin{itemize}\n    \\item first\n\\end{itemize}";
    let caret = "\\begin{itemize}\n    \\item first".chars().count();
    let make = |auto_item: bool| {
        let mut ed = Editor::new(src, true);
        ed.doc.selection = Selection::cursor(caret);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 260.0])
            .with_context_setup(move |ctx| {
                ctx.add_font_provider(std::sync::Arc::new(
                    egui_system_font_provider::SystemFontProvider::new(),
                ));
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &Style {
                            auto_item,
                            ..style()
                        },
                        egui::Id::unique(("ed-auto-item", auto_item)),
                        "Editor",
                        &Lookups::default(),
                        &mut crate::writing::Checks::default(),
                    );
                },
                ed,
            );
        h.run();
        h.get_by_label("Editor").focus();
        h.run();
        h
    };
    // Default (`auto_item: false`): plain indented newline.
    let mut off = make(false);
    off.key_press(egui::Key::Enter);
    off.run_steps(2);
    assert_eq!(
        off.state().doc.text(),
        "\\begin{itemize}\n    \\item first\n    \n\\end{itemize}"
    );

    // Opt-in (`auto_item: true`): Enter inserts `\item `, second Enter clears it.
    let mut on = make(true);
    on.key_press(egui::Key::Enter);
    on.run_steps(2);
    assert_eq!(
        on.state().doc.text(),
        "\\begin{itemize}\n    \\item first\n    \\item \n\\end{itemize}"
    );
    on.key_press(egui::Key::Enter);
    on.run_steps(2);
    assert_eq!(
        on.state().doc.text(),
        "\\begin{itemize}\n    \\item first\n\n\\end{itemize}"
    );

    // Shift+Enter bypasses `auto_item: true`.
    let mut bypassed = make(true);
    bypassed.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Enter);
    bypassed.run_steps(2);
    assert_eq!(
        bypassed.state().doc.text(),
        "\\begin{itemize}\n    \\item first\n    \n\\end{itemize}"
    );

    // `thebibliography` double-Enter clears empty `\bibitem{|}` instead of expanding `{|}` (`ED-7`).
    let bib_src = "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n\\end{thebibliography}";
    let bib_caret = "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook"
        .chars()
        .count();
    let mut bib_ed = Editor::new(bib_src, true);
    bib_ed.doc.selection = Selection::cursor(bib_caret);
    let p = theme::LIGHT;
    let mut bib_h = egui_kittest::Harness::builder()
        .with_size([520.0, 260.0])
        .with_context_setup(move |ctx| {
            ctx.add_font_provider(std::sync::Arc::new(
                egui_system_font_provider::SystemFontProvider::new(),
            ));
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &Style {
                        auto_item: true,
                        ..style()
                    },
                    egui::Id::unique("ed-auto-item-bib"),
                    "Editor",
                    &Lookups::default(),
                    &mut crate::writing::Checks::default(),
                );
            },
            bib_ed,
        );
    bib_h.run();
    bib_h.get_by_label("Editor").focus();
    bib_h.run();
    bib_h.key_press(egui::Key::Enter);
    bib_h.run_steps(2);
    assert_eq!(
        bib_h.state().doc.text(),
        "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n  \\bibitem{}\n\\end{thebibliography}"
    );
    bib_h.key_press(egui::Key::Enter);
    bib_h.run_steps(2);
    assert_eq!(
        bib_h.state().doc.text(),
        "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n\n\\end{thebibliography}"
    );
}

#[test]
fn ed2_ed4_lsp_snippet_brace_strip_and_stale_awaiting_server_guards() {
    // LSP snippet whose `label` includes `{arg}` still strips duplicate braces before `{foo}`.
    let look = Lookups {
        server: Some(complete::ServerCache {
            path: String::new(),
            from: 1,
            prefix: "myc".into(),
            is_incomplete: false,
            items: vec![crate::lsp::CompletionItem {
                label: "mycmd{arg}".into(),
                detail: Some("macro".into()),
                documentation: None,
                insert_text: Some("mycmd{${1:arg}}".into()),
                filter_text: Some("mycmd".into()),
                kind: Some(15),
                is_snippet: true,
            }],
        }),
        ..Lookups::default()
    };
    let mut h = editor_harness_with_lookups("\\myc{foo}", 4, look);
    h.state_mut().complete_wanted = Some(true);
    h.run_steps(2);
    let idx = h
        .state()
        .completion
        .as_ref()
        .expect("completion open")
        .items
        .iter()
        .position(|(it, _)| &*it.label == "mycmd")
        .expect("mycmd present");
    h.state_mut().completion.as_mut().unwrap().selected = idx;
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    assert_eq!(h.state().doc.text(), "\\mycmd{foo}");
    // Accepting completion clears `awaiting_server` so late LSP replies never reopen the popup.
    assert!(h.state().awaiting_server.is_none());

    // `server_prefix_for` rejects stale replies once the document version advances.
    let mut ed = Editor::new("\\se", true);
    let v0 = ed.doc.version;
    ed.awaiting_server = Some((1, 3, "se".into(), false, v0));
    assert_eq!(ed.server_prefix_for(1, 3).as_deref(), Some("se"));
    ed.doc.apply(
        super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
            from: 2,
            to: 3,
            insert: "a".into(),
        }]),
        Selection::cursor(3),
        super::super::buffer::EditKind::Input,
    );
    assert_eq!(ed.server_prefix_for(1, 3), None);
}

#[test]
fn wr9_per_line_spell_cache_zero_lexes_on_idle_and_invalidates_on_edit_and_words_version() {
    let tmp = crate::testing::tempdir().unwrap();
    let shell = std::sync::Arc::new(lemmata_shell::Shell::new(
        lemmata_shell::Dirs {
            resources: tmp.path().join("resources"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
            home: None,
        },
        std::sync::Arc::new(|_| {}),
    ));
    let mut checks = crate::writing::Checks::default();
    checks.spell.shell = Some(shell.clone());
    checks.spell.lang = Some("en".into());
    checks
        .spell
        .seed_for_test("wrld", false, vec!["world".into()]);
    checks.spell.seed_for_test("Hello", true, vec![]);
    checks.spell.seed_for_test("line", true, vec![]);

    let src: String = (0..10).map(|i| format!("Hello wrld line {i}.\n")).collect();
    let ed = Editor::new(&src, true);
    let p = theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 420.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, checks): &mut (Editor, crate::writing::Checks)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-wr9-spell-cache"),
                    "Editor",
                    &Lookups::default(),
                    checks,
                );
            },
            (ed, checks),
        );
    // Warm cache.
    h.run_steps(2);
    h.get_by_label("Editor").focus();
    h.run_steps(2);

    // Idle & cursor-blink frames must invoke 0 prose lexes (`WR-9`, `BUG-041`).
    SPELL_LINE_LEXES.with(|n| n.set(0));
    for _ in 0..5 {
        h.input_mut().time = Some(h.input().time.unwrap_or(0.0) + 0.7);
        h.step();
    }
    assert_eq!(
        SPELL_LINE_LEXES.with(|n| n.get()),
        0,
        "idle/blink frames must not re-lex cached visible lines"
    );

    // Editing a single line re-lexes ONLY that line.
    let pos = h.state().0.doc.line_start(3);
    h.state_mut().0.doc.apply(
        super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
            from: pos,
            to: pos,
            insert: "a ".into(),
        }]),
        Selection::cursor(pos + 2),
        super::super::buffer::EditKind::Input,
    );
    SPELL_LINE_LEXES.with(|n| n.set(0));
    h.step();
    assert_eq!(
        SPELL_LINE_LEXES.with(|n| n.get()),
        1,
        "editing one line should re-lex only that line"
    );

    // Bumping `shell.spell_words_version()` (e.g. from Preferences) invalidates the cache.
    SPELL_LINE_LEXES.with(|n| n.set(0));
    shell.spell_add_user_word("wrld".into()).unwrap();
    h.step();
    assert!(
        SPELL_LINE_LEXES.with(|n| n.get()) >= 10,
        "shell.spell_words_version bump must invalidate cached spell spans"
    );
}

#[test]
fn wr9_bug114_viewport_grammar_scopes_to_visible_window_and_tracks_scroll() {
    let src: String = (0..1_200)
        .map(|i| {
            if i % 10 == 0 {
                format!("Paragraph {i} has sample prose text.\n\n")
            } else {
                format!("Line {i}.\n")
            }
        })
        .collect();
    let mut checks = crate::writing::Checks::default();
    checks
        .grammar
        .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
    let ed = Editor::new(&src, true);
    let p = theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 260.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, checks, last_out): &mut (Editor, crate::writing::Checks, Output)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                *last_out = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-wr9-viewport-grammar"),
                    "Editor",
                    &Lookups::default(),
                    checks,
                );
            },
            (ed, checks, Output::default()),
        );
    h.run_steps(2);
    let (ver, w_first, w_last) = h.state().0.grammar_paras.0;
    assert_eq!(ver, h.state().0.doc.version);
    assert_eq!(w_first, 0);
    assert!(
        w_last < 150,
        "viewport grammar window must stay bounded near viewport, got 0..={w_last}"
    );
    assert!(
        !h.state().0.grammar_paras.1.is_empty() && h.state().0.grammar_paras.1.len() < 40,
        "must extract only viewport-window paragraphs, got {}",
        h.state().0.grammar_paras.1.len()
    );

    // Jump far down the document: grammar window must re-scope around line 900.
    h.state_mut().0.center_line = Some(900);
    h.run_steps(3);
    let (_, w_first2, w_last2) = h.state().0.grammar_paras.0;
    assert!(
        w_first2 > 700 && w_last2 > 900,
        "scrolling to line 900 must shift grammar window, got {w_first2}..={w_last2}"
    );
    assert!(
        h.state().0.grammar_paras.1.iter().any(|p| p
            .text
            .iter()
            .collect::<String>()
            .contains("Paragraph")),
        "shifted window should contain paragraphs near line 900"
    );
}

#[test]
fn wr10_alt_enter_spell_quick_fix_replaces_ignores_and_splits_personal_vs_project_dict() {
    let make = |text: &str, caret: usize, bad_word: &str, sugs: Vec<String>| {
        let mut checks = crate::writing::Checks::default();
        checks.spell.lang = Some("en".into());
        checks.spell.seed_for_test("See", true, vec![]);
        checks.spell.seed_for_test("cat", true, vec![]);
        checks.spell.seed_for_test(bad_word, false, sugs);
        let mut ed = Editor::new(text, true);
        ed.doc.selection = Selection::cursor(caret);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 280.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, checks, out): &mut (Editor, crate::writing::Checks, Output)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique(("ed-wr10-spell", ed.doc.len())),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                    if o.add_word.is_some() {
                        out.add_word = o.add_word;
                    }
                    if o.add_project_word.is_some() {
                        out.add_project_word = o.add_project_word;
                    }
                },
                (ed, checks, Output::default()),
            );
        h.run_steps(2);
        h.get_by_label("Editor").focus();
        h.run_steps(2);
        h
    };

    // 1. Alt+Enter opens keyboard quick-fix (omitting Cut/Copy/Paste); Num1 + paired Text("1")
    // replaces the word cleanly without typing "1" into the document.
    let mut h = make("See teh cat.", 5, "teh", vec!["the".into(), "ten".into()]);
    h.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
    h.run_steps(2);
    assert!(h.state().0.spell_menu.as_ref().is_some_and(|m| m.quick_fix));
    assert!(h.query_by_label("Cut").is_none());
    assert!(h.query_by_label("the").is_some());
    assert!(h.query_by_label("Ignore “teh” for this session").is_some());
    assert!(
        h.query_by_label("Add “teh” to personal dictionary")
            .is_some()
    );
    assert!(
        h.query_by_label("Add “teh” to project dictionary")
            .is_some()
    );

    h.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Num1,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.input_mut().events.push(egui::Event::Text("1".into()));
    h.run_steps(2);
    assert_eq!(h.state().0.doc.text(), "See the cat.");
    assert!(h.state().0.spell_menu.is_none());

    // 2. Pressing `I` + paired Text("i") ignores the word for this session without typing "i"
    // or mutating personal/project dictionaries.
    let mut h_ign = make("See fubar cat.", 5, "fubar", vec![]);
    h_ign.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
    h_ign.run_steps(2);
    h_ign.input_mut().events.push(egui::Event::Key {
        key: egui::Key::I,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    h_ign.input_mut().events.push(egui::Event::Text("i".into()));
    h_ign.run_steps(2);
    assert_eq!(h_ign.state().0.doc.text(), "See fubar cat.");
    assert!(h_ign.state().1.spell.is_session_ignored("fubar"));
    assert!(h_ign.state().2.add_word.is_none());
    assert!(h_ign.state().2.add_project_word.is_none());

    // 3. Personal dictionary sets `out.add_word` only; project dictionary sets `out.add_project_word` only.
    let mut h_pers = make("See eigenval cat.", 6, "eigenval", vec![]);
    h_pers.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
    h_pers.run_steps(2);
    h_pers
        .get_by_label("Add “eigenval” to personal dictionary")
        .click();
    h_pers.run_steps(2);
    assert_eq!(h_pers.state().2.add_word.as_deref(), Some("eigenval"));
    assert_eq!(h_pers.state().2.add_project_word, None);

    let mut h_proj = make("See qubitz cat.", 6, "qubitz", vec![]);
    h_proj.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
    h_proj.run_steps(2);
    h_proj
        .get_by_label("Add “qubitz” to project dictionary")
        .click();
    h_proj.run_steps(2);
    assert_eq!(h_proj.state().2.add_word, None);
    assert_eq!(h_proj.state().2.add_project_word.as_deref(), Some("qubitz"));
}

#[test]
fn wr10_bug038_grammar_alt_enter_selection_safe_replacement_and_readonly_hint() {
    // Direct selection-safe replacement check (`BUG-038`): shrinking and growing replacements
    // shift a downstream selection cleanly so it still selects `"tail"`.
    let mut ed = Editor::new("This are a test with tail.", true);
    let tail_from = "This are a test with ".len();
    let tail_to = tail_from + "tail".len();
    ed.doc.selection = Selection::single(Range::new(tail_from, tail_to));
    let mark_shrink = GrammarMark {
        from: 5,
        to: 8,
        editable: true,
        flagged: "are".into(),
        message: "Subject-verb agreement".into(),
        replacements: vec!["is".into()],
        rule: "EN_AGREE".into(),
    };
    assert!(apply_grammar_replacement(&mut ed, &mark_shrink, "is"));
    assert_eq!(ed.doc.text(), "This is a test with tail.");
    assert_eq!(ed.selected_text(), "tail");

    let mark_grow = GrammarMark {
        from: 5,
        to: 7,
        editable: true,
        flagged: "is".into(),
        message: "Grow test".into(),
        replacements: vec!["becomes".into()],
        rule: "EN_GROW".into(),
    };
    assert!(apply_grammar_replacement(&mut ed, &mark_grow, "becomes"));
    assert_eq!(ed.doc.text(), "This becomes a test with tail.");
    assert_eq!(ed.selected_text(), "tail");

    // UI Alt+Enter on an editable grammar finding: Num1 + paired Text("1") applies fix cleanly.
    let mut checks = crate::writing::Checks::default();
    checks
        .grammar
        .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
    checks.grammar.store(
        "This are a test.".into(),
        vec![lemmata_grammar::Match {
            offset: 5,
            length: 3,
            message: "Use 'is'".into(),
            short_message: String::new(),
            replacements: vec!["is".into()],
            rule_id: "EN_AGREE".into(),
            category: String::new(),
        }],
    );
    let mut ed_ui = Editor::new("This are a test.", true);
    ed_ui.doc.selection = Selection::cursor(6);
    let p = theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 260.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, checks, out): &mut (Editor, crate::writing::Checks, Output)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                let o = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-wr10-grammar-edit"),
                    "Editor",
                    &Lookups::default(),
                    checks,
                );
                if o.ignore_rule.is_some() {
                    out.ignore_rule = o.ignore_rule;
                }
            },
            (ed_ui, checks, Output::default()),
        );
    h.run_steps(2);
    h.get_by_label("Editor").focus();
    h.run_steps(2);
    assert_eq!(h.state().0.grammar_marks.1.len(), 1);
    h.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
    h.run_steps(2);
    assert!(h.state().0.grammar_tip.as_ref().is_some_and(|t| t.keyboard));
    h.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Num1,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.input_mut().events.push(egui::Event::Text("1".into()));
    h.run_steps(2);
    assert_eq!(h.state().0.doc.text(), "This is a test.");
    assert!(h.state().0.grammar_tip.is_none());

    // Non-editable grammar finding (`WR-10`): shows muted read-only hint, ignores `I` works.
    let mut checks_ro = crate::writing::Checks::default();
    checks_ro
        .grammar
        .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
    let src_ro = "This \\emph{are} bad.";
    let paras_ro = crate::writing::grammar::paragraphs(src_ro);
    let plain_ro: String = paras_ro[0].text.iter().collect();
    let off_ro = plain_ro
        .find("this")
        .or_else(|| plain_ro.find("This"))
        .unwrap();
    let len_ro = plain_ro.find("are").unwrap() + 3 - off_ro;
    checks_ro.grammar.store(
        plain_ro,
        vec![lemmata_grammar::Match {
            offset: off_ro,
            length: len_ro,
            message: "Spans LaTeX command".into(),
            short_message: String::new(),
            replacements: vec!["This is".into()],
            rule_id: "SPAN_RULE".into(),
            category: String::new(),
        }],
    );
    let mut ed_ro = Editor::new(src_ro, true);
    ed_ro.doc.selection = Selection::cursor(2);
    let mut h_ro = egui_kittest::Harness::builder()
        .with_size([520.0, 260.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, checks, out): &mut (Editor, crate::writing::Checks, Output)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                let o = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-wr10-grammar-ro"),
                    "Editor",
                    &Lookups::default(),
                    checks,
                );
                if o.ignore_rule.is_some() {
                    out.ignore_rule = o.ignore_rule;
                }
            },
            (ed_ro, checks_ro, Output::default()),
        );
    h_ro.run_steps(2);
    h_ro.get_by_label("Editor").focus();
    h_ro.run_steps(2);
    assert_eq!(h_ro.state().0.grammar_marks.1.len(), 1);
    assert!(!h_ro.state().0.grammar_marks.1[0].editable);
    h_ro.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
    h_ro.run_steps(2);
    assert!(
        h_ro.query_by_label("Suggested: This is (contains LaTeX markup — edit manually)")
            .is_some(),
        "non-editable grammar finding must render a muted read-only hint"
    );
    h_ro.input_mut().events.push(egui::Event::Key {
        key: egui::Key::I,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    h_ro.input_mut().events.push(egui::Event::Text("i".into()));
    h_ro.run_steps(2);
    assert_eq!(h_ro.state().0.doc.text(), src_ro);
    assert_eq!(h_ro.state().2.ignore_rule.as_deref(), Some("SPAN_RULE"));
}

#[test]
fn a_tall_align_previews_one_row_and_escape_hides_it_for_that_block() {
    let src = "\\begin{align*}\n  a &= 1 \\\\\n  b &= 2 \\\\\n  c &= 3 \\\\\n  d &= x^2 \\\\\n  e &= 5 \\\\\n  f &= 6\n\\end{align*}\nAfter $y$ text\n";
    let in_d = src.find("x^2").unwrap();
    let mut h = editor_harness_with_lookups(src, in_d, Lookups::default());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.state().last_math.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out rendering the row"
        );
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Only row 4 of 6 is rendered: one row is far shorter than six.
    let (_, _, row, m) = h.state().last_math.clone().unwrap();
    assert_eq!(row, 4);
    assert!(m.size.y < 60.0, "one row, not the block: {:?}", m.size);
    assert_eq!(h.state().math_shown, Some(0));

    // Escape hides it, and it stays hidden while the caret moves inside the block.
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert_eq!(h.state().math_hidden, Some(0));
    assert_eq!(h.state().math_shown, None);
    h.state_mut().doc.selection = Selection::cursor(src.find("e &=").unwrap());
    h.run_steps(2);
    assert_eq!(h.state().math_shown, None, "still hidden in the same block");

    // Leaving the block brings the preview back for the next formula.
    h.state_mut().doc.selection = Selection::cursor(src.find("$y").unwrap() + 1);
    h.run_steps(2);
    assert_eq!(h.state().math_hidden, None);
    assert!(h.state().math_shown.is_some());
}

#[test]
fn wr3_last_math_keying_stationary_display_anchor_and_selection_reveal() {
    // 1. Strict `(span.from, span.display)` keying: two inline formulas on the same line
    // carry distinct `from` offsets so `last_math` from the first cannot match the second.
    let mut h = editor_harness_with_lookups("$x^2$ and $\\invalidcmd{", 2, Lookups::default());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.state().last_math.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out rendering first inline math"
        );
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        h.state().last_math.as_ref().map(|(f, d, _, _)| (*f, *d)),
        Some((0, false))
    );
    // Move into second formula on the same line (starts at char 10).
    h.state_mut().doc.selection = Selection::cursor(13);
    h.run_steps(3);
    let second_span = h.state().math_cache.3.clone().expect("second math span");
    assert_eq!(second_span.from, 10);
    assert!(!second_span.display);
    assert_ne!(
        h.state().last_math.as_ref().map(|(f, d, _, _)| (*f, *d)),
        Some((second_span.from, second_span.display)),
        "stale last_math from formula 1 must not match formula 2 on the same line"
    );

    // 2. Stationary display-block anchoring: moving cursor up/down inside a multi-line
    // equation keeps the `math-preview` area vertical position fixed.
    let disp = "Line 0\nLine 1\nLine 2\nLine 3\n\\begin{equation}\n  a = b\n  + c\n  + d\n\\end{equation}\nAfter\n";
    let line5 = disp.find("  a = b").unwrap() + 2;
    let line6 = disp.find("  + c").unwrap() + 2;
    let line7 = disp.find("  + d").unwrap() + 2;
    let mut hd = editor_harness_with_lookups(disp, line5, Lookups::default());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while hd.state().last_math.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out rendering display math"
        );
        hd.step();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    hd.run_steps(2);
    let y_line5 = hd
        .ctx
        .memory(|m| m.area_rect(egui::Id::unique("math-preview")))
        .expect("math-preview rect at line 5")
        .min
        .y;
    hd.state_mut().doc.selection = Selection::cursor(line6);
    hd.run_steps(2);
    let y_line6 = hd
        .ctx
        .memory(|m| m.area_rect(egui::Id::unique("math-preview")))
        .expect("math-preview rect at line 6")
        .min
        .y;
    hd.state_mut().doc.selection = Selection::cursor(line7);
    hd.run_steps(2);
    let y_line7 = hd
        .ctx
        .memory(|m| m.area_rect(egui::Id::unique("math-preview")))
        .expect("math-preview rect at line 7")
        .min
        .y;
    assert!(
        (y_line5 - y_line6).abs() < 0.5 && (y_line6 - y_line7).abs() < 0.5,
        "display math preview jumped vertically across lines: {y_line5}, {y_line6}, {y_line7}"
    );

    // 3. Intra-math selection & delimiter-adjacent reveal (`WR-3`).
    let mut hs = editor_harness_with_lookups("Text $a + b$ end.", 5, Lookups::default());
    // Caret immediately before `$` (`|$a + b$`): reveals preview.
    hs.run_steps(2);
    assert_eq!(hs.state().math_cache.3.as_ref().map(|s| s.from), Some(5));
    // Caret immediately after `$` (`$a + b$|`): reveals preview.
    hs.state_mut().doc.selection = Selection::cursor(12);
    hs.run_steps(2);
    assert_eq!(hs.state().math_cache.3.as_ref().map(|s| s.from), Some(5));
    // Non-empty selection inside the formula keeps preview active.
    hs.state_mut().doc.selection = Selection::single(Range::new(6, 11));
    hs.run_steps(2);
    assert_eq!(hs.state().math_cache.3.as_ref().map(|s| s.from), Some(5));
    // Selection crossing outside hides preview.
    hs.state_mut().doc.selection = Selection::single(Range::new(0, 8));
    hs.run_steps(2);
    assert!(hs.state().math_cache.3.is_none());
}

#[test]
fn wr5_tsv_paste_inside_tabular_inserts_rows_without_booktabs() {
    let p = theme::LIGHT;
    let run_paste = |src: &str, caret: usize, tsv: &str| -> (String, Output) {
        let mut ed = Editor::new(src, true);
        ed.doc.selection = Selection::cursor(caret);
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 260.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, out): &mut (Editor, Output)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique(("ed-wr5-paste", src.len())),
                        "Editor",
                        &Lookups::default(),
                        &mut crate::writing::Checks::default(),
                    );
                    if o.pasted_table.is_some() {
                        *out = o;
                    }
                },
                (ed, Output::default()),
            );
        h.run_steps(2);
        h.get_by_label("Editor").focus();
        h.run_steps(2);
        h.input_mut().events.push(egui::Event::Paste(tsv.into()));
        h.run_steps(2);
        let st = h.state();
        (
            st.0.doc.text(),
            Output {
                needs_package: st.1.needs_package.clone(),
                pasted_table: st.1.pasted_table.clone(),
                ..Output::default()
            },
        )
    };

    // Inside `tabular`: bare rows indented to line's leading whitespace, NO `booktabs`.
    let inside = "\\begin{tabular}{ll}\n  \n\\end{tabular}";
    let caret = "\\begin{tabular}{ll}\n  ".len();
    let (txt, out) = run_paste(inside, caret, "A\tB\n$x_1$\t2");
    assert_eq!(
        txt,
        "\\begin{tabular}{ll}\n  A & B \\\\\n  $x_1$ & 2 \\\\\n\\end{tabular}"
    );
    assert!(out.needs_package.is_none());
    assert!(out.pasted_table.is_some());

    // Outside `tabular`: full booktabs table + requests `booktabs`.
    let (txt2, out2) = run_paste("", 0, "A\tB\n1\t2");
    assert!(txt2.contains("\\begin{table}") && txt2.contains("\\toprule"));
    assert_eq!(out2.needs_package.as_deref(), Some("booktabs"));
    assert!(out2.pasted_table.is_some());
}

#[test]
fn ed1_bug115_verbatim_completion_word_span_hover_and_code_action_dedup() {
    // 1. ED-1: completion suppressed inside verbatim via `ed.hl.is_verbatim_line`,
    // except `\end{` which still completes the open environment.
    let vsrc = "\\begin{verbatim}\n\\sec\n\\end{ver\n\\end{verbatim}";
    let caret_cmd = "\\begin{verbatim}\n\\sec".len();
    let mut hv = editor_harness_with_lookups(vsrc, caret_cmd, Lookups::default());
    hv.state_mut().complete_wanted = Some(true);
    hv.run_steps(2);
    assert!(
        hv.state().completion.is_none(),
        "commands inside verbatim must suppress completion"
    );
    let caret_end = "\\begin{verbatim}\n\\sec\n\\end{ver".len();
    hv.state_mut().doc.selection = Selection::cursor(caret_end);
    hv.state_mut().complete_wanted = Some(true);
    hv.run_steps(2);
    assert!(
        hv.state()
            .completion
            .as_ref()
            .is_some_and(|c| c.items.iter().any(|(it, _)| &*it.label == "verbatim")),
        "\\end{{ inside verbatim must still offer closing environment completion"
    );

    // 2. BUG-115: LSP hover fires once per word span (`awaiting_hover`) and reuses cached
    // `LspHoverEntry` across every column of `\section`.
    let p = theme::LIGHT;
    let mut ed = Editor::new("\\section{Intro}\n", true);
    ed.path = "main.tex".into();
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 200.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, look, hover_reqs, ca_reqs): &mut (Editor, Lookups, usize, usize)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                let o = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-bug115"),
                    "Editor",
                    look,
                    &mut crate::writing::Checks::default(),
                );
                if o.server_hover.is_some() {
                    *hover_reqs += 1;
                }
                if o.server_code_actions.is_some() {
                    *ca_reqs += 1;
                }
            },
            (ed, Lookups::default(), 0usize, 0usize),
        );
    h.run_steps(2);
    // Hover over col ~2 of `\section` and let 0.4s pass without movement.
    let pt_col2 = pos2(95.0, 20.0);
    h.hover_at(pt_col2);
    h.input_mut().time = Some(1.0);
    h.step();
    h.input_mut().time = Some(1.5);
    h.step();
    h.input_mut().time = Some(2.0);
    h.step();
    assert_eq!(
        h.state().2,
        1,
        "LSP hover must fire at most once while in flight (BUG-115)"
    );

    // Supply LSP reply for col 2 and move pointer to col ~5 inside `\section`: zero new reqs.
    let ver = h.state().0.doc.version;
    let (_, line, col_from, col_to) = h.state().0.awaiting_hover.expect("awaiting_hover set");
    assert_eq!((line, col_from, col_to), (0, 0, 8));
    h.state_mut().1.hover = Some(("main.tex".into(), ver, 0, 2, "Starts a section".into()));
    h.hover_at(pos2(115.0, 20.0));
    h.input_mut().time = Some(2.5);
    h.step();
    h.input_mut().time = Some(3.0);
    h.step();
    h.input_mut().time = Some(3.5);
    h.step();
    assert_eq!(
        h.state().2,
        1,
        "moving within the same \\section word span must reuse cached LspHoverEntry"
    );
    assert!(
        h.state().0.lsp_hover_cache.is_some(),
        "lsp_hover_cache should be populated"
    );
    assert!(h.query_by_label("Starts a section").is_some());

    // 3. BUG-115: code actions request fires at most once per `(doc_version, line)` while in flight.
    h.state_mut().0.set_problems(
        1,
        &[(
            1,
            Some((0, 8)),
            Severity::Error,
            "Undefined control sequence".into(),
        )],
    );
    h.hover_at(pos2(95.0, 20.0));
    h.input_mut().time = Some(3.5);
    h.step();
    h.input_mut().time = Some(4.0);
    h.step();
    h.input_mut().time = Some(4.5);
    h.step();
    assert_eq!(
        h.state().3,
        1,
        "code actions must fire at most once per (version, line) while in flight (BUG-115)"
    );
}

#[test]
fn ed10_ed12_nonconverging_jump_progressive_catchup_does_not_poison_line_layouts() {
    let mut text = String::new();
    for i in 0..2_000 {
        text.push_str(&format!("\\section{{S{i}}} line {i}\n"));
    }
    let mut ed = Editor::new(&text, true);
    ed.center_line = Some(1_500);
    let mut h = harness(ed, [720.0, 360.0]);
    h.run_steps(5);
    // After initial convergence, insert `\begin{verbatim}` at line 10 (non-converging!)
    // and jump to line 1,500.
    let at10 = h.state().doc.line_start(10);
    h.state_mut().doc.apply(
        super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
            from: at10,
            to: at10,
            insert: "\\begin{verbatim}\n".into(),
        }]),
        Selection::cursor(at10),
        super::super::buffer::EditKind::Input,
    );
    h.state_mut().center_line = Some(1_500);
    h.step();
    assert!(
        h.state().hl.needs_repaint(),
        "first frame after non-converging edit 1,490 lines above must stay bounded and request repaint"
    );
    assert!(
        h.state()
            .line_layouts
            .values()
            .all(|e| e.version != h.state().doc.version),
        "provisional layouts during bounded catch-up must NOT poison ed.line_layouts"
    );

    // Drive progressive catch-up frames until converged.
    for _ in 0..20 {
        if !h.state().hl.needs_repaint() {
            break;
        }
        h.step();
    }
    assert!(
        !h.state().hl.needs_repaint(),
        "bounded catch-up must converge within a few frames"
    );
    assert!(
        h.state()
            .line_layouts
            .values()
            .any(|e| e.version == h.state().doc.version),
        "exact layouts must populate ed.line_layouts once converged"
    );
    let is_verb = {
        let ed = h.state_mut();
        ed.hl.is_verbatim_line(&ed.doc, 1_500)
    };
    assert!(
        is_verb,
        "line 1,500 must be recognized as verbatim after progressive catch-up"
    );
}

#[test]
fn wr9_bug124_spell_line_cache_does_not_freeze_unverified_words() {
    let tmp = crate::testing::tempdir().unwrap();
    let shell = std::sync::Arc::new(lemmata_shell::Shell::new(
        lemmata_shell::Dirs {
            resources: tmp.path().join("resources"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
            home: None,
        },
        std::sync::Arc::new(|_| {}),
    ));
    let mut checks = crate::writing::Checks::default();
    checks.spell.shell = Some(shell);
    checks.spell.lang = Some("en".into());
    // Simulate a slow in-flight worker so the word is deterministically pending on Frame 1.
    checks.spell.mark_pending_for_test("unverifiedword");
    let ed = Editor::new("unverifiedword\n", true);
    let p = theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 200.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, checks): &mut (Editor, crate::writing::Checks)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-bug124-spell-cache"),
                    "Editor",
                    &Lookups::default(),
                    checks,
                );
            },
            (ed, checks),
        );
    // Frame 1: `unverifiedword` is pending -> line 0 MUST NOT be falsely cached as clean.
    h.step();
    assert!(
        !h.state().0.spell_line_cache.contains_key(&0),
        "line with pending words must not enter spell_line_cache before verdicts arrive"
    );
    // Simulate worker panic draining `in_flight` WITHOUT bumping `generation` (`BUG-124`):
    // because line 0 was not falsely cached, the next frame re-queues `unverifiedword`.
    h.state_mut()
        .1
        .spell
        .simulate_panic_drain_for_test("unverifiedword");
    assert!(!h.state().1.spell.is_in_flight_for_test("unverifiedword"));
    h.step();
    assert!(
        !h.state().0.spell_line_cache.contains_key(&0),
        "re-queued word stays uncached until verdict settles"
    );
    // Once verdict arrives, line 0 caches cleanly.
    h.state_mut()
        .1
        .spell
        .seed_for_test("unverifiedword", false, vec!["verified".into()]);
    h.step();
    assert!(
        h.state().0.spell_line_cache.contains_key(&0),
        "line with settled verdicts must populate spell_line_cache"
    );
}

#[test]
fn wr9_grammar_marks_track_edits_during_debounce_and_requeue_on_target_change() {
    let mut checks = crate::writing::Checks::default();
    checks
        .grammar
        .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
    checks.grammar.store(
        "This are a test.".into(),
        vec![lemmata_grammar::Match {
            offset: 5,
            length: 3,
            message: "Use 'is'".into(),
            short_message: String::new(),
            replacements: vec!["is".into()],
            rule_id: "EN_AGREE".into(),
            category: String::new(),
        }],
    );
    let ed = Editor::new("This are a test.", true);
    let p = theme::LIGHT;
    let mut h =
        egui_kittest::Harness::builder()
            .with_size([520.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui,
                      (ed, checks, last_sent): &mut (
                    Editor,
                    crate::writing::Checks,
                    Vec<String>,
                )| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-wr9-gram-track"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                    if !o.grammar_check.is_empty() {
                        *last_sent = o.grammar_check;
                    }
                },
                (ed, checks, Vec::new()),
            );
    h.input_mut().time = Some(10.0);
    h.step();
    assert_eq!(h.state().0.grammar_marks.1.len(), 1);
    assert_eq!(
        (
            h.state().0.grammar_marks.1[0].from,
            h.state().0.grammar_marks.1[0].to
        ),
        (5, 8)
    );

    // Switching LanguageTool language clears `asked` and MUST immediately re-queue viewport
    // paragraphs without requiring a document edit or scroll.
    h.state_mut().2.clear();
    h.state_mut()
        .1
        .grammar
        .configure("custom", "http://127.0.0.1:8010/v2/check", "de");
    h.input_mut().time = Some(10.1);
    h.step();
    assert_eq!(
        h.state().2,
        vec!["This are a test.".to_owned()],
        "changing grammar target must immediately re-queue viewport paragraphs"
    );

    // Re-populate finding and insert a prefix at offset 0 during the 1.5s debounce:
    // the mark MUST shift immediately to 12..15 instead of staying stale at 5..8.
    h.state_mut().1.grammar.store(
        "This are a test.".into(),
        vec![lemmata_grammar::Match {
            offset: 5,
            length: 3,
            message: "Use 'is'".into(),
            short_message: String::new(),
            replacements: vec!["is".into()],
            rule_id: "EN_AGREE".into(),
            category: String::new(),
        }],
    );
    h.input_mut().time = Some(10.2);
    h.step();
    assert_eq!(
        (
            h.state().0.grammar_marks.1[0].from,
            h.state().0.grammar_marks.1[0].to
        ),
        (5, 8)
    );
    h.state_mut().0.last_activity = 10.2;
    h.state_mut().0.doc.apply(
        super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
            from: 0,
            to: 0,
            insert: "Prefix ".into(),
        }]),
        Selection::cursor(7),
        super::super::buffer::EditKind::Input,
    );
    h.input_mut().time = Some(10.3);
    h.step();
    assert_eq!(h.state().0.grammar_marks.1.len(), 1);
    assert_eq!(
        (
            h.state().0.grammar_marks.1[0].from,
            h.state().0.grammar_marks.1[0].to
        ),
        (12, 15),
        "grammar mark must shift immediately through Doc::journal during 1.5s debounce"
    );
}

#[test]
fn wr10_quick_fix_enter_while_loading_shift_num_crlf_accent_and_right_click_escape() {
    let p = theme::LIGHT;
    // 1. Alt+Enter while `suggestions` is still `None` (in flight): ArrowDown -> Enter must
    // still trigger "Add to personal dictionary".
    let mut checks = crate::writing::Checks::default();
    checks.spell.lang = Some("en".into());
    checks.spell.seed_for_test("fubar", false, vec![]);
    let mut ed = Editor::new("fubar", true);
    ed.doc.selection = Selection::cursor(2);
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 240.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, checks, out): &mut (Editor, crate::writing::Checks, Output)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                let o = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-wr10-loading"),
                    "Editor",
                    &Lookups::default(),
                    checks,
                );
                if o.add_word.is_some() {
                    out.add_word = o.add_word;
                }
            },
            (ed, checks, Output::default()),
        );
    h.run_steps(2);
    h.get_by_label("Editor").focus();
    h.run_steps(2);
    let ver = h.state().0.doc.version;
    h.state_mut().0.spell_menu = Some(SpellMenu {
        doc_version: ver,
        word: "fubar".into(),
        raw: "fubar".into(),
        from: 0,
        to: 5,
        at: pos2(20.0, 40.0),
        quick_fix: true,
        selected: 0,
        // Explicitly pending (`None`).
        suggestions: std::sync::Arc::new(std::sync::Mutex::new(None)),
    });
    h.key_press(egui::Key::ArrowDown);
    h.step();
    h.key_press(egui::Key::Enter);
    h.step();
    assert_eq!(
        h.state().2.add_word.as_deref(),
        Some("fubar"),
        "Enter on 'Add to personal dictionary' must work while suggestions are still loading"
    );
    assert!(h.state().0.spell_menu.is_none());

    // 2. Shift+1 (`!`) while quick-fix is open must NOT fire suggestion #1.
    h.state_mut().0.doc.selection = Selection::cursor(5);
    let ver2 = h.state().0.doc.version;
    h.state_mut().0.spell_menu = Some(SpellMenu {
        doc_version: ver2,
        word: "fubar".into(),
        raw: "fubar".into(),
        from: 0,
        to: 5,
        at: pos2(20.0, 40.0),
        quick_fix: true,
        selected: 0,
        suggestions: std::sync::Arc::new(std::sync::Mutex::new(Some(vec!["foobar".into()]))),
    });
    h.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Num1,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::SHIFT,
    });
    h.input_mut().events.push(egui::Event::Text("!".into()));
    h.step();
    assert_eq!(h.state().0.doc.text(), "fubar!");
    assert!(h.state().0.spell_menu.is_none());

    // 3. Right-click SpellMenu (`quick_fix == false`) consumes Escape without closing Find.
    h.state_mut().0.search = Some(Search::open(None, "fubar", false));
    let ver3 = h.state().0.doc.version;
    h.state_mut().0.spell_menu = Some(SpellMenu {
        doc_version: ver3,
        word: String::new(),
        raw: String::new(),
        from: 0,
        to: 0,
        at: pos2(20.0, 40.0),
        quick_fix: false,
        selected: 0,
        suggestions: std::sync::Arc::new(std::sync::Mutex::new(Some(Vec::new()))),
    });
    h.key_press(egui::Key::Escape);
    h.step();
    assert!(h.state().0.spell_menu.is_none());
    assert!(
        h.state().0.search.is_some(),
        "Escape on right-click menu must not also close Find"
    );

    // 4. CRLF + multibyte UTF-8 + TeX-accented misspelled word `\"Ubber` -> `"Über"`.
    let mut checks_ac = crate::writing::Checks::default();
    checks_ac.spell.lang = Some("de".into());
    checks_ac.spell.seed_for_test("Größe", true, vec![]);
    checks_ac
        .spell
        .seed_for_test("Übber", false, vec!["Über".into()]);
    let crlf_src = "Größe\r\n\\\"Ubber ok.";
    let caret_ac = "Größe\r\n\\\"Ub".chars().count();
    let mut ed_ac = Editor::new(crlf_src, true);
    ed_ac.doc.selection = Selection::cursor(caret_ac);
    let mut h_ac = egui_kittest::Harness::builder()
        .with_size([520.0, 240.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, checks): &mut (Editor, crate::writing::Checks)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-wr10-crlf-accent"),
                    "Editor",
                    &Lookups::default(),
                    checks,
                );
            },
            (ed_ac, checks_ac),
        );
    h_ac.run_steps(2);
    h_ac.get_by_label("Editor").focus();
    h_ac.run_steps(2);
    h_ac.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
    h_ac.run_steps(2);
    assert_eq!(
        h_ac.state().0.spell_menu.as_ref().map(|m| m.word.as_str()),
        Some("Übber")
    );
    h_ac.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Num1,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    h_ac.input_mut().events.push(egui::Event::Text("1".into()));
    h_ac.run_steps(2);
    assert_eq!(h_ac.state().0.doc.text(), "Größe\r\nÜber ok.");
}

#[test]
fn bug115_awaiting_hover_and_code_actions_reset_after_leaving_target() {
    let p = theme::LIGHT;
    let mut ed = Editor::new("\\section{Intro}\n\n", true);
    ed.path = "main.tex".into();
    let mut h = egui_kittest::Harness::builder()
        .with_size([520.0, 200.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, (ed, hover_reqs, ca_reqs): &mut (Editor, usize, usize)| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                let o = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-bug115-reset"),
                    "Editor",
                    &Lookups::default(),
                    &mut crate::writing::Checks::default(),
                );
                if o.server_hover.is_some() {
                    *hover_reqs += 1;
                }
                if o.server_code_actions.is_some() {
                    *ca_reqs += 1;
                }
            },
            (ed, 0usize, 0usize),
        );
    h.run_steps(2);
    // Hover `\section`: fires once while resting, resets when pointer moves to blank line 2,
    // and retries cleanly upon hovering `\section` again.
    h.hover_at(pos2(95.0, 20.0));
    h.input_mut().time = Some(1.0);
    h.step();
    h.input_mut().time = Some(1.5);
    h.step();
    assert_eq!(h.state().1, 1);

    h.hover_at(pos2(95.0, 65.0));
    h.input_mut().time = Some(2.0);
    h.step();
    assert!(h.state().0.awaiting_hover.is_none());

    h.hover_at(pos2(95.0, 20.0));
    h.input_mut().time = Some(2.5);
    h.step();
    h.input_mut().time = Some(3.0);
    h.step();
    assert_eq!(
        h.state().1,
        2,
        "returning to a word after leaving must retry LSP hover"
    );

    // Same for `awaiting_code_actions`.
    h.state_mut()
        .0
        .set_problems(1, &[(1, Some((0, 8)), Severity::Error, "Undefined".into())]);
    h.hover_at(pos2(95.0, 20.0));
    h.input_mut().time = Some(3.5);
    h.step();
    h.input_mut().time = Some(4.0);
    h.step();
    assert_eq!(h.state().2, 1);

    h.hover_at(pos2(95.0, 65.0));
    h.input_mut().time = Some(4.5);
    h.step();
    assert!(h.state().0.awaiting_code_actions.is_none());

    h.hover_at(pos2(95.0, 20.0));
    h.input_mut().time = Some(5.0);
    h.step();
    h.input_mut().time = Some(5.5);
    h.step();
    assert_eq!(
        h.state().2,
        2,
        "returning to a problem line after leaving must retry code actions"
    );
}

#[test]
fn wr5_multicursor_paste_and_separate_undo_for_tsv_table() {
    // 1. Single-cursor TSV paste after typing is its own undo step (`EditKind::Other`).
    let mut h = editor_harness_with_lookups("", 0, Lookups::default());
    h.input_mut().events.push(egui::Event::Text("x".into()));
    h.step();
    h.input_mut()
        .events
        .push(egui::Event::Paste("A\tB\n1\t2".into()));
    h.step();
    assert!(h.state().doc.text().contains("\\begin{table}"));
    h.state_mut().doc.undo();
    assert_eq!(
        h.state().doc.text(),
        "x",
        "undoing a TSV table paste must not also undo prior typing"
    );

    // 2. Multi-cursor paste of 2 tab-containing lines pastes one line per cursor instead of
    // inserting two `\begin{table}` blocks.
    let mut h2 = editor_harness_with_lookups("L1: \nL2: ", 4, Lookups::default());
    h2.state_mut().doc.selection =
        Selection::normalized(vec![Range::cursor(4), Range::cursor(9)], 0);
    h2.input_mut()
        .events
        .push(egui::Event::Paste("a\tb\nc\td".into()));
    h2.step();
    assert_eq!(h2.state().doc.text(), "L1: a\tb\nL2: c\td");
}

#[test]
fn ov4_inline_conflict_bar_labels_resolve_single_undo_and_unbalanced_guard() {
    use egui_kittest::kittest::Queryable;
    let p = theme::LIGHT;
    let src = "intro\n<<<<<<< HEAD\nours line\n=======\ntheirs line\n>>>>>>> branch\noutro\n";

    // 1. Merge operation: labels reflect merge; clicking "Keep mine (HEAD)" resolves cleanly
    // and a single undo restores the full conflict block.
    let mut ed = Editor::new(src, true);
    ed.conflict_operation = Some("merge".into());
    assert_eq!(ed.conflict_count(), 1);
    assert!(!ed.has_unbalanced_conflicts());
    assert_eq!(ed.first_conflict_line(), Some(2));

    let mut h = crate::testing::cpu_harness_state(
        [620.0, 260.0],
        p,
        move |ui, ed: &mut Editor| {
            let rect = ui.ctx().content_rect();
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            let _ = show(
                &mut child,
                &p,
                ed,
                &style(),
                egui::Id::unique("ed-ov4-merge"),
                "Editor",
                &Lookups::default(),
                &mut crate::writing::Checks::default(),
            );
        },
        ed,
    );
    h.run_steps(3);
    assert!(h.query_by_label("Keep mine (HEAD)").is_some());
    assert!(h.query_by_label("Keep theirs").is_some());
    assert!(h.query_by_label("Keep both").is_some());

    h.get_by_label("Keep mine (HEAD)").click();
    h.run_steps(2);
    assert_eq!(h.state().doc.text(), "intro\nours line\noutro\n");
    assert_eq!(h.state_mut().conflict_count(), 0);
    assert!(h.state_mut().doc.undo());
    assert_eq!(h.state().doc.text(), src);
    assert_eq!(h.state_mut().conflict_count(), 1);

    // 2. Rebase operation: labels flip to upstream/my commit; clicking "Keep my commit" keeps theirs.
    h.state_mut().conflict_operation = Some("rebase".into());
    h.run_steps(2);
    assert!(h.query_by_label("Keep upstream (HEAD)").is_some());
    h.get_by_label("Keep my commit").click();
    h.run_steps(2);
    assert_eq!(h.state().doc.text(), "intro\ntheirs line\noutro\n");
    assert!(h.state_mut().doc.undo());
    assert_eq!(h.state().doc.text(), src);

    // 3. Unbalanced markers disable resolution and leave the document intact.
    let broken = "intro\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch\n>>>>>>> stray\n";
    let mut ed_bad = Editor::new(broken, true);
    ed_bad.conflict_operation = Some("merge".into());
    assert!(ed_bad.has_unbalanced_conflicts());
    let mut h_bad = crate::testing::cpu_harness_state(
        [620.0, 260.0],
        p,
        move |ui, ed: &mut Editor| {
            let rect = ui.ctx().content_rect();
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            let _ = show(
                &mut child,
                &p,
                ed,
                &style(),
                egui::Id::unique("ed-ov4-unbalanced"),
                "Editor",
                &Lookups::default(),
                &mut crate::writing::Checks::default(),
            );
        },
        ed_bad,
    );
    h_bad.run_steps(3);
    let btn = h_bad.get_by_label("Keep mine (HEAD)");
    assert!(
        btn.accesskit_node().is_disabled(),
        "unbalanced conflict markers must disable one-click resolution buttons"
    );
    assert_eq!(h_bad.state().doc.text(), broken);
}

#[test]
fn bug191_macos_and_non_macos_delete_modifiers() {
    let mac_cmd = Modifiers {
        mac_cmd: true,
        command: true,
        ..Modifiers::NONE
    };
    let alt = Modifiers {
        alt: true,
        ..Modifiers::NONE
    };
    let ctrl = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };

    // macOS: Cmd -> Line, Option/Alt -> Word, plain -> Char.
    assert_eq!(delete_scope(true, mac_cmd), DeleteScope::Line);
    assert_eq!(delete_scope(true, alt), DeleteScope::Word);
    assert_eq!(delete_scope(true, Modifiers::NONE), DeleteScope::Char);
    assert_eq!(delete_scope(true, ctrl), DeleteScope::Char);

    // Non-macOS: Ctrl -> Word, Alt/plain -> Char.
    assert_eq!(delete_scope(false, ctrl), DeleteScope::Word);
    assert_eq!(delete_scope(false, alt), DeleteScope::Char);
    assert_eq!(delete_scope(false, Modifiers::NONE), DeleteScope::Char);

    let indent = Indent::Spaces(2);

    // macOS Cmd+Backspace deletes to line start without eating the previous newline.
    let mut doc = Doc::new("first\nhello world again\nlast");
    let pos = "first\nhello world".chars().count();
    doc.selection = Selection::cursor(pos);
    apply_delete(&mut doc, false, true, mac_cmd, indent, false);
    assert_eq!(doc.text(), "first\n again\nlast");
    // Pressing Cmd+Backspace again at column 0 is a no-op (does not join previous line).
    let ver = doc.version;
    apply_delete(&mut doc, false, true, mac_cmd, indent, false);
    assert_eq!(doc.text(), "first\n again\nlast");
    assert_eq!(doc.version, ver);

    // macOS Cmd+Delete deletes to line end without eating the trailing newline.
    let mut doc = Doc::new("first\nhello world again\nlast");
    doc.selection = Selection::cursor("first\nhello".chars().count());
    apply_delete(&mut doc, true, true, mac_cmd, indent, false);
    assert_eq!(doc.text(), "first\nhello\nlast");
    let ver = doc.version;
    apply_delete(&mut doc, true, true, mac_cmd, indent, false);
    assert_eq!(doc.text(), "first\nhello\nlast");
    assert_eq!(doc.version, ver);

    // macOS Option+Backspace / Option+Delete still delete by word.
    let mut doc = Doc::new("hello world again");
    doc.selection = Selection::cursor("hello world".chars().count());
    apply_delete(&mut doc, false, true, alt, indent, false);
    assert_eq!(doc.text(), "hello  again");
    apply_delete(&mut doc, true, true, alt, indent, false);
    assert_eq!(doc.text(), "hello ");

    // Non-macOS Ctrl+Backspace / Ctrl+Delete delete by word.
    let mut doc = Doc::new("hello world again");
    doc.selection = Selection::cursor("hello world".chars().count());
    apply_delete(&mut doc, false, false, ctrl, indent, false);
    assert_eq!(doc.text(), "hello  again");
    apply_delete(&mut doc, true, false, ctrl, indent, false);
    assert_eq!(doc.text(), "hello ");
}

#[test]
fn bug190_completion_popup_anchor_updates_immediately_on_context_switch() {
    let mut h = editor_harness_with_lookups(r"\beg", 4, Lookups::default());
    h.state_mut().complete_wanted = Some(true);
    h.run_steps(2);
    let before_rect = {
        let c = h
            .state()
            .completion
            .as_ref()
            .expect("expected initial \\begin completion");
        assert_eq!(&*c.items[0].0.label, r"\begin");
        c.rect
    };
    assert!(before_rect.width() > 0.0);

    // Press Enter to accept `\begin`, which inserts `\begin{` and opens environment completions
    // starting at column 7 (after `\begin{`) on the very same frame.
    h.key_press(Key::Enter);
    h.step();
    assert_eq!(h.state().doc.text(), r"\begin{");
    let after_rect = h
        .state()
        .completion
        .as_ref()
        .expect("expected immediate environment completion after \\begin{")
        .rect;
    assert!(
        after_rect.left() > before_rect.left() + 20.0,
        "BUG-190: popup anchor must jump immediately from \\beg ({}) to \\begin{{ ({}) without 1-frame lag",
        before_rect.left(),
        after_rect.left()
    );
}

/// `BUG-118`: `show` and everything it calls run on the UI thread every frame, so none of the
/// view modules may touch the disk. File work belongs in a `Shell` job.
#[test]
fn the_view_modules_do_no_blocking_file_io() {
    const BLOCKING: &[&str] = &[
        "std::fs",
        "fs::read",
        "fs::write",
        "fs::copy",
        "fs::remove",
        "fs::metadata",
        "File::open",
        "File::create",
        "read_to_string",
        "read_dir(",
        ".exists()",
        ".is_file()",
        ".is_dir()",
        ".metadata()",
    ];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/editor/view");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.ends_with(".rs") || name == "tests.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if let Some(hit) = BLOCKING.iter().find(|b| code.contains(**b)) {
                panic!("{name}:{}: `{hit}` on the UI thread: {line}", n + 1);
            }
        }
        checked += 1;
    }
    assert!(checked >= 10, "the view modules were not found: {checked}");
}
