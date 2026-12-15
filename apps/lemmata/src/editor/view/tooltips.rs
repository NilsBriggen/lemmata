//! Tooltips and hover cards of `show`: the problems of a line, the hover cards on references,
//! citations and files, and texlab's hover text. Split out of `show`.

use super::frame::Frame;
use super::hover::*;
use super::layout::*;
use super::paint::*;
use super::pointer::Pointer;
use super::*;

/// Which tooltip is up this frame, passed from one hover pass to the next.
pub(super) struct Tooltips {
    /// A tooltip is shown; the passes after it stay quiet.
    pub shown: bool,
    /// The line whose problems are hovered.
    pub problem_line: Option<usize>,
    /// The word span texlab is asked about: document version, line, from and to column.
    pub lsp_span: Option<(u64, usize, usize, usize)>,
}

/// The problems of a line, on hovering its marker.
pub(super) fn lint_marker_tooltip(
    ui: &mut Ui,
    cx: &Frame,
    ed: &mut Editor,
    look: &Lookups,
    out: &mut Output,
    lint_marks: &[(Rect, usize)],
    tips: &mut Tooltips,
) {
    let p = cx.p;
    if !tips.shown
        && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
        && let Some(&(r, n)) = lint_marks.iter().find(|(r, _)| r.contains(pos))
    {
        tips.problem_line = Some(n);
        let has_cached = look
            .code_actions
            .as_ref()
            .is_some_and(|ca| ca.0 == ed.path && ca.1 == ed.doc.version && ca.2 == n);
        if has_cached {
            ed.awaiting_code_actions = None;
        }
        let actions = if has_cached {
            look.code_actions
                .as_ref()
                .map_or(&[][..], |ca| ca.3.as_slice())
        } else {
            &[]
        };
        if ed.tex && !has_cached && ed.awaiting_code_actions != Some((ed.doc.version, n)) {
            out.server_code_actions = Some((n, 0, ed.doc.line_len(n)));
            ed.awaiting_code_actions = Some((ed.doc.version, n));
        }
        if let Some(act) = problem_tooltip(
            ui,
            p,
            r.right_bottom(),
            ed.problems.iter().filter(|pr| ed.doc.line_of(pr.from) == n),
            actions,
        ) {
            out.apply_code_action = Some(act);
        }
        tips.shown = true;
    }
}

/// Hovering a problem's text shows its message too (after CodeMirror's 300 ms).
pub(super) fn problem_text(
    ui: &mut Ui,
    ptr: &Pointer,
    ed: &mut Editor,
    look: &Lookups,
    geo: &mut Geo,
    out: &mut Output,
    tips: &mut Tooltips,
) {
    let response = ptr.response;
    let p = ptr.f.p;
    // Hovering a problem's text shows its message too (after CodeMirror's 300 ms).
    if !tips.shown
        && response.hovered()
        && !ed.problems.is_empty()
        && ui.input(|i| i.pointer.time_since_last_movement()) > 0.3
        && let Some(pos) = response.hover_pos()
    {
        let (at, line_n, _) = ptr.hit(geo, ui, &ed.doc, pos);
        let here: Vec<&Problem> = ed
            .problems
            .iter()
            .filter(|pr| at >= pr.from && at <= pr.to && pr.to > pr.from)
            .collect();
        if !here.is_empty() {
            tips.problem_line = Some(line_n);
            let has_cached = look
                .code_actions
                .as_ref()
                .is_some_and(|ca| ca.0 == ed.path && ca.1 == ed.doc.version && ca.2 == line_n);
            if has_cached {
                ed.awaiting_code_actions = None;
            }
            let actions = if has_cached {
                look.code_actions
                    .as_ref()
                    .map_or(&[][..], |ca| ca.3.as_slice())
            } else {
                &[]
            };
            if ed.tex && !has_cached && ed.awaiting_code_actions != Some((ed.doc.version, line_n)) {
                let line_start = ed.doc.line_start(line_n);
                let pr0 = here[0];
                let c0 = pr0.from.saturating_sub(line_start);
                let c1 = pr0
                    .to
                    .saturating_sub(line_start)
                    .min(ed.doc.line_len(line_n));
                out.server_code_actions = Some((line_n, c0, c1));
                ed.awaiting_code_actions = Some((ed.doc.version, line_n));
            }
            if let Some(act) =
                problem_tooltip(ui, p, pos + vec2(0.0, 12.0), here.into_iter(), actions)
            {
                out.apply_code_action = Some(act);
            }
            tips.shown = true;
        }
    } else if !tips.shown && response.hovered() && !ed.problems.is_empty() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(320));
    }
    // Clear `awaiting_code_actions` once the pointer leaves the problem line so hovering back
    // retries cleanly if texlab was still starting or an earlier request expired (`BUG-115`).
    if tips.problem_line.is_none() {
        ed.awaiting_code_actions = None;
    }
}

/// Hover cards (editor/hover.ts): after resting 300 ms on a \ref, \cite, image or input.
pub(super) fn hover_card(
    ui: &mut Ui,
    ptr: &Pointer,
    ed: &mut Editor,
    look: &Lookups,
    geo: &mut Geo,
    out: &mut Output,
    tips: &mut Tooltips,
) {
    let response = ptr.response;
    let p = ptr.f.p;
    let text_x = ptr.f.anchors.text_x;
    let cw = ptr.f.anchors.cw;
    let tab = ptr.f.anchors.tab;
    let tops = ptr.f.anchors.tops;
    let lh = ptr.f.style.line_height;
    let screen = |x: f32, y: f32| ptr.f.screen(x, y);
    if ed.tex && !tips.shown {
        let rested = ui.input(|i| i.pointer.time_since_last_movement()) > 0.3;
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let on_card = pointer
            .zip(ed.hover.as_ref())
            .is_some_and(|(pt, h)| h.2.expand(4.0).contains(pt));
        let found = response.hover_pos().and_then(|pos| {
            let (at, n, _) = ptr.hit(geo, ui, &ed.doc, pos);
            crate::editor::hover::target_at(&ed.doc.line(n), at - ed.doc.line_start(n))
                .map(|t| (n, t))
        });
        match found {
            Some((n, t)) if rested || ed.hover.as_ref().is_some_and(|h| h.0 == n && h.1 == t) => {
                let rect = ed
                    .hover
                    .as_ref()
                    .filter(|h| h.0 == n && h.1 == t)
                    .map_or(Rect::NOTHING, |h| h.2);
                ed.hover = Some((n, t, rect));
            }
            Some(_) => ui
                .ctx()
                .request_repaint_after(std::time::Duration::from_millis(320)),
            None if on_card => {}
            None => {
                ed.hover = None;
                // Anything else texlab may know about (a package, a command): ask once per
                // word span and reuse across the entire command/word (`ED-13`, `BUG-115`).
                if let Some(pos) = response.hover_pos() {
                    let (at, n, _) = ptr.hit(geo, ui, &ed.doc, pos);
                    let col = at - ed.doc.line_start(n);
                    let line_text = ed.doc.line(n);
                    if let Some((col_from, col_to)) =
                        crate::editor::hover::lsp_hover_span(&line_text, col)
                    {
                        let span_key = (ed.doc.version, n, col_from, col_to);
                        tips.lsp_span = Some(span_key);
                        if rested {
                            if let Some((path, ver, l, c, text)) = &look.hover
                                && *path == ed.path
                                && *ver == ed.doc.version
                                && *l == n
                                && *c >= col_from
                                && *c < col_to
                            {
                                if ed.lsp_hover_cache.as_ref().is_none_or(|e| {
                                    !e.matches(&ed.path, ed.doc.version, n, col) || e.text != *text
                                }) {
                                    ed.lsp_hover_cache =
                                        Some(crate::editor::hover::LspHoverEntry::new(
                                            path.clone(),
                                            *ver,
                                            *l,
                                            col_from,
                                            col_to,
                                            text.clone(),
                                        ));
                                }
                                if ed.awaiting_hover == Some(span_key) {
                                    ed.awaiting_hover = None;
                                }
                            }
                            if let Some(entry) = ed
                                .lsp_hover_cache
                                .as_ref()
                                .filter(|e| e.matches(&ed.path, ed.doc.version, n, col))
                            {
                                if !entry.text.is_empty() {
                                    problem_tooltip_text(ui, p, pos + vec2(0.0, 14.0), &entry.text);
                                    tips.shown = true;
                                }
                            } else if ed.awaiting_hover != Some(span_key) {
                                out.server_hover = Some((n, col));
                                ed.awaiting_hover = Some(span_key);
                            }
                        }
                    }
                }
            }
        }
        if response.is_pointer_button_down_on() {
            ed.hover = None;
        }
        if let Some((n, t, _)) = ed.hover.clone()
            && let Some(l) = geo.layouts.get(&n)
        {
            let pt = col_pos(l, t.from.min(ed.doc.line_len(n)), cw, tab).0;
            let at = screen(text_x, tops[n]) + pt.to_vec2() + vec2(0.0, lh);
            let current_file = (!ed.path.is_empty()).then_some(ed.path.as_str());
            let ready = crate::editor::hover::preview_ready_in(
                ui.ctx(),
                &t,
                look,
                &look.root,
                current_file,
                &look.graphicspaths,
            );
            let r = egui::Area::new(egui::Id::unique(("hover-card", n, t.from, t.to, ready)))
                .order(egui::Order::Tooltip)
                .fixed_pos(at)
                .constrain_to(ui.ctx().content_rect().shrink(4.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(crate::theme::R_LG)
                        .shadow(p.shadow)
                        .inner_margin(egui::Margin::symmetric(14, 12))
                        .show(ui, |ui| {
                            let screen_r = ui.ctx().content_rect();
                            ui.set_max_width(330.0f32.min(screen_r.width() * 0.7) - 28.0);
                            egui::ScrollArea::vertical()
                                .max_height(screen_r.height() * 0.5)
                                .show(ui, |ui| {
                                    let card_out = crate::editor::hover::card_in(
                                        ui,
                                        p,
                                        &t,
                                        look,
                                        &look.root,
                                        current_file,
                                        &look.graphicspaths,
                                    );
                                    if let Some(s) = card_out.search {
                                        out.hover_search = Some(s);
                                    }
                                    if let Some(a) = card_out.action {
                                        out.hover_action = Some(a);
                                    }
                                });
                        });
                })
                .response
                .rect;
            if let Some(h) = &mut ed.hover {
                h.2 = r;
            }
            if out.hover_search.is_some() || out.hover_action.is_some() {
                ed.hover = None;
            }
            tips.shown = true;
        }
    } else if tips.shown {
        ed.hover = None;
    }
    // Clear `awaiting_hover` once the pointer leaves the hovered word span so returning to it
    // retries cleanly if texlab was still starting or an earlier request timed out (`BUG-115`).
    if ed.awaiting_hover.is_some() && ed.awaiting_hover != tips.lsp_span {
        ed.awaiting_hover = None;
    }
}
