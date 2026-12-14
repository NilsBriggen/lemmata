//! The per-frame `show` entry point: painting, interactions, keyboard and completion.

use super::conflict_bars::*;
use super::frame::Frame;
use super::grammar_tip::*;
use super::keyboard::*;
use super::layout::*;
use super::lines::*;
use super::overlays::*;
use super::pointer::*;
use super::tooltips::*;
use super::viewport_grammar::*;
use super::*;

/// `label` names the editor for screen readers ("Text of main.tex").
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    p: &Palette,
    ed: &mut Editor,
    style: &Style,
    id: egui::Id,
    label: &str,
    look: &Lookups,
    checks: &mut crate::writing::Checks,
) -> Output {
    let mut out = Output::default();
    checks.spell.poll();
    flush_journal(ed);
    if ed
        .spell_menu
        .as_ref()
        .is_some_and(|m| m.doc_version != ed.doc.version)
    {
        ed.spell_menu = None;
    }
    if ed
        .grammar_tip
        .as_ref()
        .is_some_and(|t| t.doc_version != ed.doc.version)
    {
        ed.grammar_tip = None;
    }
    ed.hl.begin_frame();
    ed.prose.begin_frame();
    let esc_pressed = ui.input(|i| i.key_pressed(Key::Escape));
    let had_spell = ed.spell_menu.is_some();
    let had_grammar = ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard);
    let had_search = ed.search.is_some();
    let had_completion = ed.completion.is_some();
    let had_hover = ed.hover.is_some();
    let had_snippet = ed.snippet.is_some();
    // Dismiss an open SpellMenu or keyboard GrammarTip on Escape BEFORE `search::panel` runs so
    // pressing Escape to close a quick-fix or right-click menu never also closes Find (`WR-10`).
    if ui.memory(|m| m.has_focus(id))
        && (ed.spell_menu.is_some() || ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard))
    {
        let mut consumed_esc = false;
        ui.ctx().input_mut(|i| {
            i.events.retain(|e| match e {
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                } if !consumed_esc => {
                    consumed_esc = true;
                    false
                }
                _ => true,
            });
        });
        if consumed_esc {
            if ed.spell_menu.is_some() {
                ed.spell_menu = None;
            } else {
                ed.grammar_tip = None;
            }
        }
    }
    let mut area = ui.available_rect_before_wrap();
    ui.painter().rect_filled(area, 0, p.code_bg);
    ui.allocate_rect(area, Sense::hover());

    // In-file search sits under the text, like CodeMirror's default panel.
    if ed.search.is_some() {
        let h = search::panel(ui, p, ed, area, id);
        area.max.y -= h;
    }

    let cw = ui.fonts_mut(|f| f.glyph_width(&style.font, '0'));
    let digits = ed.doc.line_count().to_string().len();
    let numbers_w = if style.line_numbers {
        (24.0 + digits as f32 * cw).max(40.0)
    } else {
        8.0
    };
    let em = style.font.size;
    let gutter_w = (numbers_w + LINT_EM * em + 0.6 * em + 6.0 + 1.0).round();
    let full_text_w = area.width() - gutter_w - PAD - PAD_RIGHT;
    let (text_w, focus_offset) = if style.focus {
        let w = full_text_w.min(88.0 * cw);
        (w, ((full_text_w - w) / 2.0).max(0.0))
    } else {
        (full_text_w, 0.0)
    };
    let lay = Lay {
        p,
        style,
        cw,
        text_w,
    };
    let tab = style.indent.tab_size();

    // Unfold any fold enclosing the main cursor BEFORE measuring heights and computing scroll
    // offsets, so jumping into a folded section reveals and scrolls accurately on this frame.
    let head_before = ed.doc.selection.main().head;
    if ed
        .folds
        .0
        .iter()
        .any(|f| head_before > f.0 && head_before <= f.1)
    {
        ed.folds.reveal(head_before);
        ed.folds_gen += 1;
    }

    ed.ensure_conflicts();
    let conflict_starts: Vec<usize> = ed.conflicts.1.blocks.iter().map(|b| b.start_line).collect();
    if ed.tops_conflict_lines != conflict_starts {
        ed.tops_conflict_lines = conflict_starts;
        ed.tops_dirty = true;
    }

    update_heights(ui, ed, &lay);
    if ed.tops_dirty || ed.tops.len() != ed.heights.len() {
        let tops_vec = Arc::make_mut(&mut ed.tops);
        tops_vec.clear();
        tops_vec.reserve(ed.heights.len());
        let mut y = PAD_TOP;
        let mut ci = 0usize;
        for (idx, h) in ed.heights.iter().enumerate() {
            while ci < ed.tops_conflict_lines.len() && ed.tops_conflict_lines[ci] < idx {
                ci += 1;
            }
            if *h > 0.0 && ed.tops_conflict_lines.get(ci) == Some(&idx) {
                y += CONFLICT_BAR_H;
            }
            tops_vec.push(y);
            y += h;
        }
        ed.tops_end = y;
        ed.tops_dirty = false;
    }
    let tops = Arc::clone(&ed.tops);
    let total = ed.tops_end + area.height() * 0.4;

    let lkey = (
        lay.text_w.to_bits(),
        lay.style.font.size.to_bits(),
        lay.style.wrap,
        tab as u32,
        p.dark,
    );
    // epaint starts a new glyph atlas when the text options change (switching theme does, a
    // frame after the palette) or when it fills up; galleys kept from before then point at other
    // glyphs and the text comes out garbled.
    let atlas = ui
        .ctx()
        .fonts(|f| (*f.options(), f.font_atlas_fill_ratio()));
    let atlas_wiped = ed
        .atlas
        .is_some_and(|(options, fill)| options != atlas.0 || atlas.1 < fill);
    ed.atlas = Some(atlas);
    if ed.line_layouts_key != lkey || atlas_wiped {
        ed.line_layouts.clear();
        ed.line_layouts_key = lkey;
    }
    let hidden = Arc::clone(&ed.hidden);
    let mut geo = Geo {
        lay: &lay,
        layouts: HashMap::new(),
        tab,
        hidden: &hidden,
    };
    let main = ed.doc.selection.main();
    let text_x = gutter_w + PAD + focus_offset;
    // Without wrapping, long lines scroll sideways (the gutter goes with them).
    let content_w = if style.wrap {
        area.width()
    } else {
        (text_x + ed.widest_cols as f32 * cw + PAD_RIGHT + 2.0 * cw).max(area.width())
    };
    let mut scroll = if style.wrap {
        egui::ScrollArea::vertical()
    } else {
        egui::ScrollArea::both()
    }
    .id_salt(id.with("scroll"))
    .auto_shrink(false);
    if let Some(n) = ed.center_line.take() {
        let n = n.min(tops.len() - 1);
        scroll = scroll.vertical_scroll_offset((tops[n] - area.height() / 2.0).max(0.0));
    } else if ed.reveal {
        // The caret's row, not its whole line: a long wrapped paragraph would jump to its top.
        let line = ed.doc.line_of(main.head);
        let col = main.head - ed.doc.line_start(line);
        let caret = col_pos(geo.line(ui, &ed.doc, line), col, lay.cw, tab).0;
        let dy = caret.y;
        let top = tops[line] + dy;
        if !style.wrap {
            let x = text_x + caret.x;
            let w = area.width();
            if x > ed.scroll_x + w - 20.0 {
                scroll = scroll.horizontal_scroll_offset(x - w + 20.0);
            } else if x < ed.scroll_x + text_x {
                scroll = scroll.horizontal_scroll_offset((x - text_x - 20.0).max(0.0));
            }
        }
        let bottom = (top + style.line_height).min(tops[line] + ed.heights[line]);
        // CodeMirror keeps 5 px between the cursor and the edge.
        if top < ed.scroll_y + 5.0 {
            scroll = scroll.vertical_scroll_offset((top - 5.0).max(0.0));
        } else if bottom > ed.scroll_y + area.height() - 5.0 {
            scroll = scroll.vertical_scroll_offset(bottom - area.height() + 5.0);
        }
    }
    ed.reveal = false;

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    let now = ui.input(|i| i.time);
    let mods = ui.input(|i| i.modifiers);

    // Unpaired \begin/\end: looked for again half a second after typing stops.
    if ed.tex && style.env_sync && ed.unmatched.0 != ed.doc.version {
        let idle = ui.input(|i| i.time) - ed.last_activity;
        if idle > 0.5 {
            ed.unmatched = (ed.doc.version, envs::unmatched(&ed.doc));
        } else {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(0.5 - idle + 0.01));
        }
    }
    let now_t = ui.input(|i| i.time);
    let layout_doc_version = ed.doc.version;
    let scrolled = scroll.show_viewport(&mut child, |ui, viewport| {
        ui.set_min_size(vec2(content_w, total));
        let origin = ui.min_rect().min;
        ed.scroll_y = viewport.min.y;
        ed.scroll_x = viewport.min.x;
        let screen = |x: f32, y: f32| origin + vec2(x, y);
        let visible = Rect::from_min_size(screen(0.0, viewport.min.y), viewport.size());
        let painter = ui.painter_at(visible);

        let first = tops
            .partition_point(|&t| t <= viewport.min.y)
            .saturating_sub(1);
        let last = tops
            .partition_point(|&t| t < viewport.max.y)
            .min(tops.len());

        refresh_window(ui, ed, checks, now_t, first, last);

        let focused = ui.memory(|m| m.has_focus(id));
        let win_focused = ui.input(|i| i.viewport().focused != Some(false));
        let cx = Frame {
            p,
            style,
            id,
            painter: &painter,
            visible,
            anchors: Anchors {
                tops: tops.as_slice(),
                scroll_origin: origin,
                text_x,
                cw,
                tab,
            },
            gutter_w,
            numbers_w,
            content_w,
            area_w: area.width(),
            focused,
            win_focused,
            mods,
            now,
        };
        // Gutter: seamless --gutter surface (no vertical border line).
        painter.rect_filled(cx.gutter(), 0, p.gutter);

        queue_checks(ed, checks, &mut out, first, last);
        let marks = paint_lines(ui, ed, checks, &mut geo, &cx, first, last);

        let mut tips = Tooltips {
            shown: ed.spell_menu.is_some(),
            problem_line: None,
            lsp_span: None,
        };
        lint_marker_tooltip(ui, &cx, ed, look, &mut out, &marks.lint_marks, &mut tips);
        math_preview_at_cursor(ui, &cx, ed, &geo, main);
        cursors(ui, &cx, ed, &geo, main);

        // Visible inline conflict action bars anchored above each `<<<<<<<` line (`OV-4`).
        let mut conflict_bars: Vec<(usize, Rect)> = Vec::new();
        if !ed.conflicts.1.blocks.is_empty() {
            let bar_x0 = screen(gutter_w, 0.0).x;
            let bar_x1 = screen(content_w, 0.0).x.max(visible.right());
            for (bi, b) in ed.conflicts.1.blocks.iter().enumerate() {
                if b.start_line < tops.len() && ed.heights[b.start_line] > 0.0 {
                    let bar_top = screen(0.0, tops[b.start_line] - CONFLICT_BAR_H).y;
                    let bar_rect = Rect::from_min_max(
                        pos2(bar_x0, bar_top),
                        pos2(bar_x1, bar_top + CONFLICT_BAR_H),
                    );
                    if bar_rect.intersects(visible) {
                        conflict_bars.push((bi, bar_rect));
                    }
                }
            }
        }
        let conflict_hit = ui
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|pos| conflict_bars.iter().any(|(_, r)| r.contains(pos)));

        let fold_hit = fold_markers(ui, ed, &marks.fold_clicks);
        let response = ui.interact(visible, id, Sense::click_and_drag());
        if std::mem::take(&mut ed.refocus) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::MultilineTextInput, true, label));
        accesskit_text(ui, ed, &response);
        if response.hovered() && !conflict_hit {
            ui.ctx().set_cursor_icon(if mods.alt {
                egui::CursorIcon::Crosshair
            } else {
                egui::CursorIcon::Text
            });
        }
        let ptr = Pointer {
            f: &cx,
            response: &response,
        };
        problem_text(ui, &ptr, ed, look, &mut geo, &mut out, &mut tips);
        hover_card(ui, &ptr, ed, look, &mut geo, &mut out, &mut tips);
        dropped_files(ui, &ptr, ed, &mut geo, &mut out);
        comment_click(ui, &ptr, ed, &mut geo, &mut out);
        right_click(ui, &ptr, ed, &mut geo, checks, &marks.spell_words);
        grammar_hover(ui, &ptr, ed, &mut geo, &tips);
        press_and_drag(ui, &ptr, ed, &mut geo, fold_hit, conflict_hit);
        // Paint and interact inline Git conflict action bars on top of the editor surface (`OV-4`).
        let resolve_choice = conflict_bar_ui(
            ui,
            p,
            ed,
            &painter,
            visible,
            &conflict_bars,
            origin,
            text_x,
            gutter_w,
            content_w,
            area.width(),
        );
        (
            visible,
            origin,
            marks.spell_words,
            response.hovered(),
            tips.shown,
            resolve_choice,
        )
    });
    let (visible, scroll_origin, spell_words, editor_hovered, tooltip_shown, resolve_choice) =
        scrolled.inner;
    if let Some((block_idx, choice)) = resolve_choice {
        let text = ed.doc.text();
        if let Some((from, to, replacement)) =
            crate::panels::conflicts::resolve_edit(&text, &ed.conflicts.1, block_idx, choice)
        {
            let cursor = from + replacement.chars().count();
            ed.doc.apply(
                crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change {
                    from,
                    to,
                    insert: replacement,
                }]),
                Selection::cursor(cursor),
                crate::editor::buffer::EditKind::Other,
            );
            ed.doc.break_group();
            ed.last_activity = now;
            ed.reveal = true;
            ui.ctx().request_repaint();
        }
    }

    let anchors = Anchors {
        tops: tops.as_slice(),
        scroll_origin,
        text_x,
        cw,
        tab,
    };

    // The keyboard.
    if ui.memory(|m| m.has_focus(id)) {
        keyboard(
            ui,
            ed,
            style,
            id,
            visible,
            &spell_words,
            checks,
            &mut geo,
            &anchors,
            &mut out,
            now,
        );
    }

    ed.update_completion(
        ui,
        p,
        style,
        look,
        id,
        &mut out,
        tops.as_slice(),
        &mut geo,
        cw,
        tab,
        scroll_origin,
        text_x,
        layout_doc_version,
    );

    draw_grammar_tip(
        ui,
        p,
        ed,
        &mut out,
        &mut geo,
        &anchors,
        tooltip_shown,
        editor_hovered,
    );

    ed.draw_spell_menu(ui, p, checks, &mut out);

    // Map edits typed during this frame before checking whether the cursor left the snippet.
    flush_journal(ed);
    // Leaving the snippet's fields or deleting its closing delimiter ends it (`ED-5`).
    if ed
        .snippet
        .as_ref()
        .is_some_and(|s| !s.is_valid() || !s.contains(&ed.doc.selection))
    {
        ed.end_snippet();
    }
    // A cursor put inside a fold (a search hit, go to line, typing) opens it.
    let head = ed.doc.selection.main().head;
    if ed.folds.0.iter().any(|f| head > f.0 && head <= f.1) {
        ed.folds.reveal(head);
        ed.folds_gen += 1;
        ed.reveal = true;
        ui.ctx().request_repaint();
    }
    if ed.hl.needs_repaint() || ed.prose.needs_repaint() {
        ui.ctx().request_repaint();
    }

    checks.spell.flush(ui.ctx());

    // What changed this frame.
    if ed.doc.version != ed.reported_version {
        ed.reported_version = ed.doc.version;
        out.changed = true;
    }
    let line = ed.cursor_line();
    let col = ed.cursor_col();
    if line != ed.last_cursor_line {
        ed.last_cursor_line = line;
        out.cursor_line = Some(line);
    }
    if col != ed.last_cursor_col {
        ed.last_cursor_col = col;
        out.cursor_col = Some(col);
    }
    if ed.doc.selection != ed.last_selection {
        ed.last_selection = ed.doc.selection.clone();
        out.selection = Some(ed.selected_text());
    }
    if esc_pressed
        && ((had_spell && ed.spell_menu.is_none())
            || (had_grammar && !ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard))
            || (had_search && ed.search.is_none())
            || (had_completion && ed.completion.is_none())
            || (had_hover && ed.hover.is_none())
            || (had_snippet && ed.snippet.is_none()))
    {
        out.consumed_escape = true;
    }
    out
}
