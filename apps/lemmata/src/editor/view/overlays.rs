//! What `show` draws on top of the text: the maths preview and the cursors with the input
//! method's pre-edit. Split out of `show`.

use super::frame::Frame;
use super::hover::*;
use super::layout::*;
use super::*;

/// The maths under the cursor (or intra-math selection / adjacent delimiter), previewed
/// above or below (`WR-2`, `WR-3`).
pub(super) fn math_preview_at_cursor(
    ui: &mut Ui,
    cx: &Frame,
    ed: &mut Editor,
    geo: &Geo,
    main: Range,
) {
    let p = cx.p;
    let style = cx.style;
    let visible = cx.visible;
    let text_x = cx.anchors.text_x;
    let cw = cx.anchors.cw;
    let tab = cx.anchors.tab;
    let tops = cx.anchors.tops;
    let lh = cx.style.line_height;
    let focused = cx.focused;
    let screen = |x: f32, y: f32| cx.screen(x, y);
    // The maths under the cursor (or intra-math selection / adjacent delimiter), previewed
    // above or below (`WR-2`, `WR-3`).
    if ed.tex && focused && ed.doc.selection.ranges.len() == 1 && style.math_preview {
        let (sel_from, sel_to) = (main.from(), main.to());
        if ed.math_cache.0 != ed.doc.version
            || ed.math_cache.1 != sel_from
            || ed.math_cache.2 != sel_to
        {
            ed.math_cache = (
                ed.doc.version,
                sel_from,
                sel_to,
                crate::writing::math::preview_math_at(&ed.doc, sel_from, sel_to),
            );
        }
        let block = ed.math_cache.3.as_ref().map(|s| s.from);
        if ed.math_hidden.is_some() && ed.math_hidden != block {
            ed.math_hidden = None;
        }
        if let Some(span) = ed
            .math_cache
            .3
            .clone()
            .filter(|s| ed.math_hidden != Some(s.from))
        {
            let row = preview_row(&span).cloned();
            let (primary_tex, fallback_tex) = match &row {
                Some(r) => (r.tex.as_str(), None),
                None => span.render_input(),
            };
            if !primary_tex.trim().is_empty() || fallback_tex.is_some_and(|f| !f.trim().is_empty())
            {
                let anchor = if span.display {
                    // Stationary display-block anchor at `line_of(span.from)` (above) or
                    // `line_of(span.to)` (below), clamped to `visible` (`WR-3`).
                    let start_line = ed.doc.line_of(span.from.min(ed.doc.len()));
                    let end_line = ed.doc.line_of(span.to.min(ed.doc.len()));
                    let anchor_x = geo
                        .layouts
                        .get(&start_line)
                        .map(|l| {
                            let col = span.from.saturating_sub(ed.doc.line_start(start_line));
                            screen(text_x, tops[start_line]).x + col_pos(l, col, cw, tab).0.x
                        })
                        .unwrap_or_else(|| screen(text_x, 0.0).x);
                    // A one-row preview sits at the caret's line, so it covers neither
                    // that line nor half the block.
                    let (start_line, end_line) = if row.is_some() {
                        let n = ed.doc.line_of(sel_from.min(ed.doc.len()));
                        (n, n)
                    } else {
                        (start_line, end_line)
                    };
                    let top_y = screen(0.0, tops[start_line])
                        .y
                        .clamp(visible.top(), visible.bottom());
                    let bot_y = (screen(0.0, tops[end_line]).y + ed.heights[end_line].max(lh))
                        .clamp(visible.top(), visible.bottom());
                    Some((anchor_x, top_y, bot_y))
                } else {
                    let n = ed.doc.line_of(span.from.min(ed.doc.len()));
                    geo.layouts.get(&n).map(|l| {
                        let pt =
                            col_pos(l, span.from.saturating_sub(ed.doc.line_start(n)), cw, tab).0;
                        let at = screen(text_x, tops[n]) + pt.to_vec2();
                        (at.x, at.y, at.y + lh)
                    })
                };
                if let Some((anchor_x, top_y, bot_y)) = anchor {
                    ed.math_shown = Some(span.from);
                    math_preview(
                        ui,
                        p,
                        ed,
                        &span,
                        anchor_x,
                        top_y,
                        bot_y,
                        visible,
                        style.font.size,
                    );
                }
            }
        }
    }
}

/// Cursors: 2 px accent, blinking at CodeMirror's 1.2 s, while focused.
pub(super) fn cursors(ui: &mut Ui, cx: &Frame, ed: &mut Editor, geo: &Geo, main: Range) {
    let p = cx.p;
    let style = cx.style;
    let painter = cx.painter;
    let visible = cx.visible;
    let text_x = cx.anchors.text_x;
    let cw = cx.anchors.cw;
    let tab = cx.anchors.tab;
    let tops = cx.anchors.tops;
    let lh = cx.style.line_height;
    let focused = cx.focused;
    let win_focused = cx.win_focused;
    let now = cx.now;
    let screen = |x: f32, y: f32| cx.screen(x, y);
    // Cursors: 2 px accent, blinking at CodeMirror's 1.2 s, while focused (only blink when the
    // OS window is active so an unfocused/minimized window stays at 0% idle CPU).
    if focused {
        let since = now - ed.last_activity;
        if !win_focused || since < 0.6 || ((since / 0.6) as u64).is_multiple_of(2) {
            for r in &ed.doc.selection.ranges {
                let n = ed.doc.line_of(r.head);
                if let Some(l) = geo.layouts.get(&n) {
                    let pt = col_pos(l, r.head - ed.doc.line_start(n), cw, tab).0;
                    let at = screen(text_x, tops[n]) + pt.to_vec2();
                    painter.rect_filled(
                        Rect::from_min_size(pos2(at.x - 1.0, at.y), vec2(2.0, lh)),
                        0,
                        p.accent,
                    );
                }
            }
        }
        if win_focused {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(
                    (0.6 - since % 0.6).max(0.05),
                ));
        }
        // Where an input method shows its candidates, and what it is composing.
        let n = ed.doc.line_of(main.head);
        if let Some(l) = geo.layouts.get(&n) {
            let pt = col_pos(l, main.head - ed.doc.line_start(n), cw, tab).0;
            let cursor = Rect::from_min_size(screen(text_x, tops[n]) + pt.to_vec2(), vec2(2.0, lh));
            if let Some(pre) = &ed.preedit {
                let g = ui.fonts_mut(|f| f.layout_no_wrap(pre.clone(), style.font.clone(), p.ink));
                let w = g.size().x;
                painter.rect_filled(Rect::from_min_size(cursor.min, vec2(w, lh)), 0, p.code_bg);
                painter.galley(cursor.min, g, p.ink);
                painter.hline(
                    cursor.min.x..=cursor.min.x + w,
                    cursor.min.y + lh - 2.0,
                    Stroke::new(1.0, p.ink),
                );
            }
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Normal,
                    rect: visible,
                    cursor_rect: cursor,
                    should_interrupt_composition: false,
                })
            });
        }
    }
}
