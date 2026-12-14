//! The pointer in `show`: fold markers, screen-reader text, drops, clicks, the right-click menu,
//! grammar hovers, press and drag. Split out of `show`.

use super::frame::Frame;
use super::input::*;
use super::layout::*;
use super::tooltips::Tooltips;
use super::*;

/// The editor's interaction area for this frame, with the geometry to read positions from it.
pub(super) struct Pointer<'a> {
    pub f: &'a Frame<'a>,
    pub response: &'a egui::Response,
}

impl Pointer<'_> {
    /// The text position, line and x offset under a screen position.
    pub(super) fn hit(&self, geo: &mut Geo, ui: &Ui, d: &Doc, pos: Pos2) -> (usize, usize, f32) {
        self.f.anchors.hit_outside(geo, ui, d, pos)
    }
}

/// Fold markers and placeholders: a press toggles the fold. True if one was hit.
pub(super) fn fold_markers(ui: &mut Ui, ed: &mut Editor, fold_clicks: &[(Rect, usize)]) -> bool {
    let mut fold_hit = false;
    if ui.input(|i| i.pointer.primary_pressed())
        && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
        && let Some(&(_, n)) = fold_clicks.iter().find(|(r, _)| r.contains(pos))
    {
        ed.toggle_fold(n);
        fold_hit = true;
        ui.ctx().request_repaint();
    }
    if fold_clicks
        .iter()
        .any(|(r, _)| ui.rect_contains_pointer(*r))
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    fold_hit
}

/// The whole text for screen readers.
pub(super) fn accesskit_text(ui: &mut Ui, ed: &mut Editor, response: &egui::Response) {
    // The whole text for screen readers: only built while AccessKit is on, as it copies it.
    if ui
        .ctx()
        .accesskit_node_builder(response.id, |_| ())
        .is_some()
    {
        if ed
            .accesskit_snapshot
            .as_ref()
            .is_none_or(|(version, _, _)| *version != ed.doc.version)
        {
            #[cfg(test)]
            {
                ACCESSKIT_TEXT_CONVERSIONS.with(|n| n.set(n.get() + 1));
                ACCESSKIT_LENGTH_CONSTRUCTIONS.with(|n| n.set(n.get() + 1));
            }
            let text = ed.doc.text();
            let lengths = text.chars().map(|c| c.len_utf8() as u8).collect();
            ed.accesskit_snapshot = Some((ed.doc.version, text, lengths));
        }
        let (_, text, lengths) = ed.accesskit_snapshot.as_ref().unwrap();
        let selection = ed.doc.selection.main();
        let run = ui
            .new_child(
                egui::UiBuilder::new()
                    .id_salt("accesskit-text")
                    .accessibility_parent(response.id),
            )
            .unique_id();
        let at = |character_index| egui::accesskit::TextPosition {
            node: run.accesskit_id(),
            character_index,
        };
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_value(text.clone());
            node.set_text_selection(egui::accesskit::TextSelection {
                anchor: at(selection.anchor),
                focus: at(selection.head),
            });
        });
        ui.ctx().accesskit_node_builder(run, |node| {
            node.set_role(egui::accesskit::Role::TextRun);
            node.set_character_lengths(lengths.clone());
            node.set_value(text.clone());
        });
    }
}

/// Files dropped from the computer onto a .tex file: figures where they were dropped.
pub(super) fn dropped_files(
    ui: &mut Ui,
    ptr: &Pointer,
    ed: &mut Editor,
    geo: &mut Geo,
    out: &mut Output,
) {
    let visible = ptr.f.visible;
    // Files dropped from the computer onto a .tex file: figures where they were dropped.
    if ed.tex
        && let Some(pos) = ui
            .input(|i| i.pointer.latest_pos())
            .filter(|pt| visible.contains(*pt))
    {
        let (files, bad): (Vec<String>, Option<std::path::PathBuf>) = ui.input(|i| {
            let mut files = Vec::new();
            let mut bad = None;
            for f in &i.raw.dropped_files {
                let path = f.path();
                // Exact only: a lossy name could copy another file (F10).
                match path.to_str() {
                    Some(text) => files.push(text.to_string()),
                    None => bad = Some(path.to_path_buf()),
                }
            }
            (files, bad)
        });
        if let Some(bad) = bad {
            out.drop_error = Some(lemmata_env::fs::non_utf8_error(&bad));
        }
        if !files.is_empty() {
            let (at, _, _) = ptr.hit(geo, ui, &ed.doc, pos);
            out.dropped_files = Some((files, at));
        }
    }
}

/// A click on commented text shows its thread.
pub(super) fn comment_click(
    ui: &mut Ui,
    ptr: &Pointer,
    ed: &mut Editor,
    geo: &mut Geo,
    out: &mut Output,
) {
    let response = ptr.response;

    // A click on commented text shows its thread.
    if response.clicked()
        && !ed.comments.is_empty()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let (at, _, _) = ptr.hit(geo, ui, &ed.doc, pos);
        out.comment_click = ed
            .comments
            .iter()
            .find(|c| at >= c.from && at < c.to)
            .map(|c| c.id.clone());
    }
}

/// Right-click: Cut, Copy, Paste; on a misspelled word also pooled suggestions, session
/// ignore, and personal/project dictionary actions (`WR-8`, `WR-10`).
pub(super) fn right_click(
    ui: &mut Ui,
    ptr: &Pointer,
    ed: &mut Editor,
    geo: &mut Geo,
    checks: &mut crate::writing::Checks,
    spell_words: &[(usize, usize, String)],
) {
    let response = ptr.response;
    let id = ptr.f.id;
    // Right-click: Cut, Copy, Paste; on a misspelled word also pooled suggestions, session
    // ignore, and personal/project dictionary actions (`WR-8`, `WR-10`).
    if response.secondary_clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        ui.memory_mut(|m| m.request_focus(id));
        let (at, _, _) = ptr.hit(geo, ui, &ed.doc, pos);
        if !ed
            .doc
            .selection
            .ranges
            .iter()
            .any(|r| !r.is_empty() && at >= r.from() && at <= r.to())
        {
            ed.doc.selection = Selection::cursor(at);
        }
        let doc_version = ed.doc.version;
        let plain = || SpellMenu {
            doc_version,
            word: String::new(),
            raw: String::new(),
            from: at,
            to: at,
            at: pos,
            quick_fix: false,
            selected: 0,
            suggestions: std::sync::Arc::new(std::sync::Mutex::new(Some(Vec::new()))),
        };
        ed.grammar_tip = None;
        ed.spell_menu = Some(
            spell_words
                .iter()
                .find(|w| at >= w.0 && at <= w.1)
                .map(|(from, to, word)| {
                    let raw = ed.doc.slice(*from, *to);
                    let cell = checks.spell.suggest_async(word, ui.ctx());
                    SpellMenu {
                        doc_version,
                        word: word.clone(),
                        raw,
                        from: *from,
                        to: *to,
                        at: pos,
                        quick_fix: false,
                        selected: 0,
                        suggestions: cell,
                    }
                })
                .unwrap_or_else(plain),
        );
    }
}

/// Hovering a grammar finding: its message, the fixes, and "Ignore this rule".
pub(super) fn grammar_hover(
    ui: &mut Ui,
    ptr: &Pointer,
    ed: &mut Editor,
    geo: &mut Geo,
    tips: &Tooltips,
) {
    let response = ptr.response;
    let text_x = ptr.f.anchors.text_x;
    let cw = ptr.f.anchors.cw;
    let tab = ptr.f.anchors.tab;
    let tops = ptr.f.anchors.tops;
    let screen = |x: f32, y: f32| ptr.f.screen(x, y);
    // Hovering a grammar finding: its message, the fixes, and "Ignore this rule".
    if !tips.shown
        && ed.grammar_tip.as_ref().is_none_or(|t| !t.keyboard)
        && let Some(pos) = response.hover_pos()
        && ui.input(|i| i.pointer.time_since_last_movement()) > 0.3
    {
        let (at, n, _) = ptr.hit(geo, ui, &ed.doc, pos);
        if let Some(g) = ed
            .grammar_marks
            .1
            .iter()
            .find(|g| at >= g.from && at < g.to)
            .cloned()
            && let Some(l) = geo.layouts.get(&n)
        {
            let pt = col_pos(
                l,
                g.from.max(ed.doc.line_start(n)) - ed.doc.line_start(n),
                cw,
                tab,
            )
            .0;
            ed.grammar_tip = Some(GrammarTip {
                doc_version: ed.doc.version,
                mark: g,
                at: screen(text_x, tops[n]) + pt.to_vec2(),
                keyboard: false,
                selected: 0,
            });
        }
    } else if tips.shown && ed.grammar_tip.as_ref().is_some_and(|t| !t.keyboard) {
        ed.grammar_tip = None;
    }
}

/// Press, drag and the double or triple click that widens the selection.
pub(super) fn press_and_drag(
    ui: &mut Ui,
    ptr: &Pointer,
    ed: &mut Editor,
    geo: &mut Geo,
    fold_hit: bool,
    conflict_hit: bool,
) {
    let response = ptr.response;
    let visible = ptr.f.visible;
    let lh = ptr.f.style.line_height;
    let mods = ptr.f.mods;
    let now = ptr.f.now;
    let id = ptr.f.id;
    if response.is_pointer_button_down_on()
            && !fold_hit
            && !conflict_hit
            && ed.drag.is_none()
            // Only the primary button selects: a right-click keeps the selection for its menu.
            && ui.input(|i| i.pointer.primary_pressed())
            && let Some(pos) = response.interact_pointer_pos()
    {
        ui.memory_mut(|m| m.request_focus(id));
        ed.last_activity = now;
        ed.goal_x = None;
        ed.doc.break_group();
        let (at, line, x) = ptr.hit(geo, ui, &ed.doc, pos);
        let unit = if response.triple_clicked() {
            DragUnit::Line
        } else if response.double_clicked() {
            DragUnit::Word
        } else {
            DragUnit::Char
        };
        if mods.shift && !mods.command {
            let m = ed.doc.selection.main();
            ed.drag = Some(Drag {
                origin: m.anchor,
                rect: None,
                unit: DragUnit::Char,
                keep: Vec::new(),
            });
        } else {
            // Ctrl-click (⌘ on a Mac) adds a cursor; Alt-drag selects a rectangle.
            let keep = if mods.command {
                ed.doc.selection.ranges.clone()
            } else {
                Vec::new()
            };
            ed.drag = Some(Drag {
                origin: at,
                rect: mods.alt.then_some((line, x)),
                unit,
                keep,
            });
        }
        drag_to(ed, geo, ui, at, line, x);
    } else if let Some(pos) = response.interact_pointer_pos().filter(|_| {
        ed.drag.is_some()
            && response.is_pointer_button_down_on()
            && ui.input(|i| i.pointer.primary_down())
    }) {
        let (at, line, x) = ptr.hit(geo, ui, &ed.doc, pos);
        drag_to(ed, geo, ui, at, line, x);
        ed.last_activity = now;
        // Dragging past an edge scrolls.
        if pos.y < visible.top() {
            ui.scroll_with_delta(vec2(0.0, lh));
            ui.ctx().request_repaint();
        } else if pos.y > visible.bottom() {
            ui.scroll_with_delta(vec2(0.0, -lh));
            // Keeps scrolling while the pointer rests past the edge.
            ui.ctx().request_repaint();
        }
    }
    // A double or triple click arrives after the press: widen the selection then.
    if let Some(d) = &mut ed.drag {
        let unit = if response.triple_clicked() {
            Some(DragUnit::Line)
        } else if response.double_clicked() {
            Some(DragUnit::Word)
        } else {
            None
        };
        if let (Some(u), Some(pos)) = (unit, response.interact_pointer_pos()) {
            d.unit = u;
            let (at, line, x) = ptr.hit(geo, ui, &ed.doc, pos);
            drag_to(ed, geo, ui, at, line, x);
        }
    }
    if !ui.input(|i| i.pointer.any_down()) {
        ed.drag = None;
    }
}
