//! The per-line pass of `show`: lays out each visible line and paints its highlights, marks,
//! text, gutter marker and line number. Split out of `show`.

use super::frame::Frame;
use super::layout::*;
use super::paint::*;
use super::support::*;
use super::*;

/// What the line pass found for the pointer and the keyboard.
pub(super) struct LineMarks {
    /// Fold arrows and placeholders: their rectangles and the line they toggle.
    pub fold_clicks: Vec<(Rect, usize)>,
    /// Lint markers in the gutter: their rectangles and the line they belong to.
    pub lint_marks: Vec<(Rect, usize)>,
    /// Misspelled words on screen: start, end and the word.
    pub spell_words: Vec<(usize, usize, String)>,
}

/// Lays out and paints the lines `first..last` of the viewport, and keeps the layouts of the
/// ones on screen in `geo` for the passes after it.
pub(super) fn paint_lines(
    ui: &mut Ui,
    ed: &mut Editor,
    checks: &mut crate::writing::Checks,
    geo: &mut Geo,
    cx: &Frame,
    first: usize,
    last: usize,
) -> LineMarks {
    let area_w = cx.area_w;
    let main = ed.doc.selection.main();
    let gutter = cx.gutter();
    let lay = geo.lay;
    let text_w = lay.text_w;
    let p = cx.p;
    let style = cx.style;
    let painter = cx.painter;
    let text_x = cx.anchors.text_x;
    let cw = cx.anchors.cw;
    let tab = cx.anchors.tab;
    let tops = cx.anchors.tops;
    let em = cx.style.font.size;
    let gutter_w = cx.gutter_w;
    let numbers_w = cx.numbers_w;
    let content_w = cx.content_w;
    let focused = cx.focused;
    let screen = |x: f32, y: f32| cx.screen(x, y);
    let head_lines: Vec<usize> = ed
        .doc
        .selection
        .ranges
        .iter()
        .map(|r| ed.doc.line_of(r.head))
        .collect();
    let bracket = if main.is_empty() {
        if ed.bracket_cache.0 != ed.doc.version || ed.bracket_cache.1 != main.head {
            ed.bracket_cache = (
                ed.doc.version,
                main.head,
                cmd::matching_bracket(&ed.doc, main.head),
            );
        }
        ed.bracket_cache.2
    } else {
        None
    };
    // highlightSelectionMatches: other copies of a short single-line selection.
    let sel = if !main.is_empty() && main.to() - main.from() <= 200 {
        ed.doc.slice(main.from(), main.to())
    } else {
        String::new()
    };
    let needle: Vec<char> = if !sel.contains('\n') && !sel.trim().is_empty() {
        sel.chars().collect()
    } else {
        Vec::new()
    };
    let lh = style.line_height;
    let underline_dy = lh / 2.0 + style.font.size * 0.62;
    let right_edge = if style.wrap {
        screen(text_x + text_w + 6.0, 0.0).x
    } else {
        screen(content_w, 0.0).x
    };
    let fold_on = style.folding;
    let mut fold_clicks: Vec<(Rect, usize)> = Vec::new();
    let mut lint_marks: Vec<(Rect, usize)> = Vec::new();
    let mut spell_words: Vec<(usize, usize, String)> = Vec::new();
    // The worst problem of each line, found once (not once per line drawn).
    let mut worst_of: HashMap<usize, Severity> = HashMap::new();
    for pr in &ed.problems {
        let w = worst_of
            .entry(ed.doc.line_of(pr.from))
            .or_insert(pr.severity);
        if (pr.severity as u8) < (*w as u8) {
            *w = pr.severity;
        }
    }
    let spell_on = ed.tex && checks.spell.lang.is_some();
    let spell_dict_key = (checks.spell.generation, checks.spell.shell_words_version());
    if !spell_on || ed.spell_cache_key != spell_dict_key {
        ed.spell_line_cache.clear();
        ed.spell_cache_key = spell_dict_key;
    }
    // Marks bucketed by line once per frame, instead of every line scanning every mark (`E-24`).
    let (comments_by_line, long_comments) =
        bucket_spans(&ed.doc, ed.comments.iter().map(|c| (c.from, c.to)));
    let (problems_by_line, long_problems) =
        bucket_spans(&ed.doc, ed.problems.iter().map(|pr| (pr.from, pr.to)));
    let (unmatched_by_line, long_unmatched) = bucket_spans(&ed.doc, ed.unmatched.1.iter().copied());
    let (grammar_by_line, long_grammar) =
        bucket_spans(&ed.doc, ed.grammar_marks.1.iter().map(|g| (g.from, g.to)));
    // Keep only the layouts near the viewport: scrolling evicts the rest instead of
    // throwing the whole map away past a fixed count (`E-16`).
    let keep_lo = first.saturating_sub(64);
    let keep_hi = last + 64;
    ed.line_layouts
        .retain(|k, _| (keep_lo..=keep_hi).contains(k));
    #[allow(clippy::needless_range_loop)] // n is also the line number.
    for n in first..last {
        if ed.heights[n] == 0.0 {
            continue;
        }
        // Borrow the line from the rope instead of copying it every frame (`E-09`); only a
        // line straddling a chunk boundary (rare) needs the owned string.
        let slice = ed.doc.line_slice(n);
        let owned;
        let text: &str = match slice.as_str() {
            Some(s) => s.trim_end_matches(['\n', '\r']),
            None => {
                owned = ed.doc.line(n);
                &owned
            }
        };
        let text_hash = hash(text);
        // A cached layout is good while the line and its highlighting are: an edit
        // elsewhere keeps every other line's entry (`E-01`).
        let cached = ed
            .line_layouts
            .get(&n)
            .filter(|e| e.text == text_hash && e.version == ed.doc.version)
            .map(|e| e.layout.clone());
        let l = if let Some(cached) = cached {
            cached
        } else {
            let hl_provisional;
            let tokens = if ed.tex {
                let toks = ed.hl.tokens_doc(&ed.doc, n);
                hl_provisional = ed.hl.needs_repaint();
                toks
            } else if ed.path.ends_with(".bib") {
                hl_provisional = false;
                crate::editor::highlight::bib_line(text)
            } else {
                hl_provisional = false;
                Vec::new()
            };
            let tokens_hash = hash_tokens(&tokens);
            // Same text and same tokens (an edit before it that changed neither): keep the
            // shaped galley instead of laying it out again.
            let built = ed
                .line_layouts
                .get(&n)
                .filter(|e| e.text == text_hash && e.tokens == tokens_hash)
                .map(|e| e.layout.clone())
                .unwrap_or_else(|| lay.layout(ui, text, &tokens));
            if !hl_provisional {
                ed.line_layouts.insert(
                    n,
                    LineLayoutEntry {
                        text: text_hash,
                        tokens: tokens_hash,
                        version: ed.doc.version,
                        layout: built.clone(),
                    },
                );
            }
            built
        };
        if (l.height - ed.heights[n]).abs() > 0.5 {
            // A guessed height was off; remember it for future re-measures and update next frame.
            ed.height_cache.insert(hash(text), l.height);
            ed.measured_heights
                .insert(n, (text.chars().count(), l.height));
            ed.heights[n] = l.height;
            ed.tops_dirty = true;
            ui.ctx().request_repaint();
        }
        let top = tops[n];
        let line_rect = Rect::from_min_size(
            screen(gutter_w, top),
            vec2((content_w - gutter_w).max(area_w - gutter_w), l.height),
        );
        let start = ed.doc.line_start(n);
        let len = text.chars().count();
        let base = screen(text_x, top);
        let at = |col: usize| base + col_pos(&l, col, cw, tab).0.to_vec2();

        // Active line tint spans seamlessly across gutter and text.
        if head_lines.contains(&n) {
            let full_row = Rect::from_min_max(pos2(gutter.left(), line_rect.top()), line_rect.max);
            painter.rect_filled(full_row, 0, p.line_hl);
        }
        // Subtle green tint + gutter accent bar for unreviewed AI edit lines.
        if !ed.ai_diff_lines.is_empty() && ed.ai_diff_lines.contains(&n) {
            let full_row = Rect::from_min_max(pos2(gutter.left(), line_rect.top()), line_rect.max);
            painter.rect_filled(full_row, 0, Palette::mix(p.ok, 14.0));
            let mark = Rect::from_min_max(
                pos2(gutter.left(), line_rect.top()),
                pos2(gutter.left() + 3.0, line_rect.bottom()),
            );
            painter.rect_filled(mark, 0, p.ok);
        }
        // Subtle conflict-block line shading (`OV-4`).
        if !ed.conflicts.1.blocks.is_empty()
            && let Some(cb) = ed
                .conflicts
                .1
                .blocks
                .iter()
                .find(|b| n >= b.start_line && n <= b.end_line)
        {
            let ours_end = cb.base_line.unwrap_or(cb.sep_line);
            let tint = if n == cb.start_line {
                Palette::mix(p.accent, 18.0)
            } else if n < ours_end {
                Palette::mix(p.accent, 8.0)
            } else if n <= cb.sep_line {
                p.surface_3
            } else if n < cb.end_line {
                Palette::mix(p.warn, 10.0)
            } else {
                Palette::mix(p.warn, 18.0)
            };
            painter.rect_filled(line_rect, 0, tint);
        }
        // Indent guides under each level but the first.
        let unit = style.indent.width() as f32 * cw;
        for k in 1..indent_level(&ed.doc, n, style.indent) {
            painter.vline(
                screen(text_x + k as f32 * unit, 0.0).x,
                line_rect.y_range(),
                Stroke::new(1.0, p.indent_guide()),
            );
        }
        let span = |a: usize, b: usize, fill: Color32| {
            for_each_row_segment(
                &l,
                a,
                b,
                base,
                lh,
                cw,
                tab,
                right_edge,
                false,
                |x0, x1, y| {
                    painter.rect_filled(
                        Rect::from_min_max(pos2(x0, y), pos2(x1.max(x0 + 1.0), y + lh)),
                        0,
                        fill,
                    );
                },
            );
        };
        if !needle.is_empty() {
            // CodeMirror's .cm-selectionMatch colours.
            let fill = p.hl_selection_match;
            let chars: Vec<char> = text.chars().collect();
            let mut i = 0;
            while i + needle.len() <= chars.len() {
                if chars[i..i + needle.len()] == needle[..] {
                    if start + i != main.from() {
                        span(i, i + needle.len(), fill);
                    }
                    i += needle.len();
                } else {
                    i += 1;
                }
            }
        }
        if let Some(s) = &ed.search {
            for (a, b) in s.matches_between(start, start + len) {
                let fill = if s.current() == Some((a, b)) {
                    Palette::mix(p.accent, 40.0)
                } else {
                    Palette::mix(p.warn, 30.0)
                };
                // BUG-039: clamp multi-line matches to this line's visible char span.
                let ca = a.max(start) - start;
                let cb = b.min(start + len) - start;
                if cb > ca {
                    span(ca, cb, fill);
                } else if a < start && b > start + len {
                    // Spanned empty line: paint a visible half-column marker like a newline selection.
                    let (pa, ra) = col_pos(&l, 0, cw, tab);
                    let y = base.y + ra as f32 * lh;
                    let x0 = base.x + pa.x;
                    painter.rect_filled(
                        Rect::from_min_max(pos2(x0, y), pos2(x0 + (cw * 0.5).max(3.0), y + lh)),
                        0,
                        fill,
                    );
                }
            }
        }
        if let Some((a, b)) = bracket {
            for q in [a, b] {
                if q >= start && q < start + len {
                    span(q - start, q - start + 1, Palette::mix(p.accent, 18.0));
                }
            }
        }
        // .cm-comment: commented text on a yellow ground with a darker line under it.
        for ci in marks_on(&comments_by_line, &long_comments, n) {
            let c = &ed.comments[ci];
            if c.to <= start || c.from >= start + len {
                continue;
            }
            let fill = if c.active {
                p.hl_comment_active
            } else {
                p.hl_comment
            };
            for_each_row_segment(
                &l,
                c.from.max(start) - start,
                c.to.min(start + len) - start,
                base,
                lh,
                cw,
                tab,
                right_edge,
                false,
                |x0, x1, y| {
                    let r = Rect::from_min_max(pos2(x0, y), pos2(x1, y + lh));
                    painter.rect_filled(r, 0, fill);
                    painter.hline(
                        r.x_range(),
                        r.bottom() - 1.0,
                        Stroke::new(2.0, p.hl_comment_edge),
                    );
                },
            );
        }
        // Selections: 24 % accent; one running past the line's end fills to the right.
        for r in &ed.doc.selection.ranges {
            if r.is_empty() || r.to() < start || r.from() > start + len {
                continue;
            }
            let a = r.from().max(start) - start;
            let b = r.to().min(start + len) - start;
            let past_end = r.to() > start + len;
            let fill = Palette::mix(p.accent, 24.0);
            for_each_row_segment(
                &l,
                a,
                b,
                base,
                lh,
                cw,
                tab,
                right_edge,
                past_end,
                |x0, x1, y| {
                    if x1 > x0 {
                        painter.rect_filled(
                            Rect::from_min_max(pos2(x0, y), pos2(x1, y + lh)),
                            0,
                            fill,
                        );
                    }
                },
            );
        }
        painter.galley(screen(text_x + l.hang, top), l.galley.clone(), p.ink);
        // .cm-lintRange: a wavy underline under each problem on this line.
        for pi in marks_on(&problems_by_line, &long_problems, n) {
            let pr = &ed.problems[pi];
            if pr.to < start || pr.from > start + len {
                continue;
            }
            let a = pr.from.max(start) - start;
            let b = (pr.to.min(start + len) - start).max(a);
            let color = severity_color(pr.severity, p);
            for_each_row_segment(
                &l,
                a,
                b,
                base,
                lh,
                cw,
                tab,
                right_edge - 6.0,
                false,
                |x0, x1, y| {
                    wavy(painter, x0, x1.max(x0 + 6.0), y + underline_dy, color);
                },
            );
        }
        // .cm-unmatched-env: a dotted --warn underline.
        if style.env_sync {
            for mi in marks_on(&unmatched_by_line, &long_unmatched, n) {
                let (a, b) = ed.unmatched.1[mi];
                if b <= start || a >= start + len {
                    continue;
                }
                for_each_row_segment(
                    &l,
                    a.max(start) - start,
                    b.min(start + len) - start,
                    base,
                    lh,
                    cw,
                    tab,
                    right_edge - 6.0,
                    false,
                    |x0, x1, y| {
                        let uy = y + underline_dy + 1.0;
                        let mut x = x0;
                        while x < x1 {
                            painter.hline(x..=(x + 1.0).min(x1), uy, Stroke::new(1.0, p.warn));
                            x += 2.5;
                        }
                    },
                );
            }
        }
        // .cm-misspelled: a wavy --error line under each misspelled prose word (`WR-9`, `BUG-041`).
        if spell_on {
            let spans: Vec<(usize, usize, String)> = if let Some((ver, _, _, cached)) =
                ed.spell_line_cache.get(&n)
                && *ver == ed.doc.version
            {
                cached.clone()
            } else {
                let (mut st, incomplete) = ed
                    .prose
                    .state_at(n, |k, s| advance_prose_line(&ed.doc, k, s));
                let line_hash = hash(text);
                let hit = ed
                    .spell_line_cache
                    .get_mut(&n)
                    .and_then(|(ver, h, cst, cached)| {
                        if *h == line_hash && *cst == st {
                            if !incomplete {
                                *ver = ed.doc.version;
                            }
                            Some(cached.clone())
                        } else {
                            None
                        }
                    });
                if let Some(spans) = hit {
                    spans
                } else {
                    let st_in = st;
                    let (computed, has_pending) =
                        misspelled_on_line(text, &mut st, &mut checks.spell);
                    if !incomplete && !has_pending {
                        if ed.spell_line_cache.len() >= 512 && !ed.spell_line_cache.contains_key(&n)
                        {
                            let lo = first.saturating_sub(64);
                            let hi = last + 64;
                            ed.spell_line_cache.retain(|&k, _| k >= lo && k <= hi);
                            if ed.spell_line_cache.len() >= 512 {
                                ed.spell_line_cache.clear();
                            }
                        }
                        ed.spell_line_cache
                            .insert(n, (ed.doc.version, line_hash, st_in, computed.clone()));
                    }
                    computed
                }
            };
            for (col_from, col_to, word) in spans {
                for_each_row_segment(
                    &l,
                    col_from,
                    col_to,
                    base,
                    lh,
                    cw,
                    tab,
                    right_edge - 6.0,
                    false,
                    |x0, x1, y| {
                        if x1 > x0 {
                            wavy(painter, x0, x1, y + underline_dy, p.error);
                        }
                    },
                );
                spell_words.push((start + col_from, start + col_to, word));
            }
        }
        // .cm-grammar: a dotted 2 px accent line under grammar findings.
        for gi in marks_on(&grammar_by_line, &long_grammar, n) {
            let g = &ed.grammar_marks.1[gi];
            if g.to <= start || g.from >= start + len {
                continue;
            }
            for_each_row_segment(
                &l,
                g.from.max(start) - start,
                g.to.min(start + len) - start,
                base,
                lh,
                cw,
                tab,
                right_edge - 6.0,
                false,
                |x0, x1, y| {
                    let uy = y + underline_dy + 1.0;
                    let mut x = x0;
                    while x < x1 {
                        painter.rect_filled(
                            Rect::from_min_size(pos2(x, uy - 1.0), vec2(2.0, 2.0)),
                            0,
                            p.accent,
                        );
                        x += 4.0;
                    }
                },
            );
        }
        // .cm-lint-marker in the gutter, the worst problem of the line.
        if let Some(&worst) = worst_of.get(&n) {
            let r = Rect::from_center_size(
                pos2(
                    gutter.left() + numbers_w + LINT_EM * em / 2.0,
                    line_rect.top() + lh / 2.0,
                ),
                vec2(0.8 * em, 0.8 * em),
            );
            lint_marker(painter, r, worst);
            lint_marks.push((r.expand(2.0), n));
        }
        // .cm-snippetFieldPosition: a dotted line where an empty field or exit stop waits.
        if let Some(sn) = &ed.snippet {
            let draw_marker = |pos: usize| {
                if pos >= start && pos <= start + len {
                    let pt = at(pos - start);
                    let mut y = pt.y + 2.0;
                    while y < pt.y + lh - 2.0 {
                        painter.vline(
                            pt.x,
                            y..=(y + 1.4).min(pt.y + lh - 2.0),
                            Stroke::new(1.4, p.faint),
                        );
                        y += 2.8;
                    }
                }
            };
            let mut drew_exit = false;
            for &(a, b) in sn.fields.iter().flatten() {
                if a == b {
                    draw_marker(a);
                    if sn.exit == Some(a) {
                        drew_exit = true;
                    }
                }
            }
            if let Some(e) = sn.exit
                && !drew_exit
            {
                draw_marker(e);
            }
        }
        // .cm-foldPlaceholder: "…" in an accent pill after a folded line; a click unfolds.
        if ed.folds.starting(&ed.doc, n).is_some() {
            let end = at(len);
            let g = ui.fonts_mut(|f| f.layout_no_wrap("…".into(), style.font.clone(), p.accent));
            let pill = Rect::from_min_size(
                pos2(end.x + 2.0, end.y + (lh - em * 1.25) / 2.0),
                vec2(g.size().x + 12.0, em * 1.25),
            );
            painter.rect_filled(pill, 4, p.accent_soft);
            painter.galley(pill.center() - g.size() / 2.0, g, p.accent);
            fold_clicks.push((pill, n));
        }
        // The fold gutter: ▾ on lines that can fold, ▸ on folded ones.
        if ed.tex && fold_on {
            let folded = ed.folds.starting(&ed.doc, n).is_some();
            if folded || ed.can_fold(n) {
                let r = Rect::from_min_size(
                    pos2(gutter.left() + numbers_w + LINT_EM * em, line_rect.top()),
                    vec2(0.6 * em + 6.0, lh),
                );
                let hover = ui.rect_contains_pointer(r);
                // ▸ / ▾ at 12 px, drawn as triangles (the UI fonts don't have them).
                let c = r.center();
                let (w, hh) = (3.0, 4.5);
                let pts = if folded {
                    vec![
                        pos2(c.x - w + 1.0, c.y - hh + 1.0),
                        pos2(c.x + w, c.y),
                        pos2(c.x - w + 1.0, c.y + hh - 1.0),
                    ]
                } else {
                    vec![
                        pos2(c.x - hh + 1.0, c.y - w + 1.0),
                        pos2(c.x + hh - 1.0, c.y - w + 1.0),
                        pos2(c.x, c.y + w),
                    ]
                };
                painter.add(egui::Shape::convex_polygon(
                    pts,
                    if hover { p.ink } else { p.faint },
                    Stroke::NONE,
                ));
                fold_clicks.push((r, n));
            }
        }
        // The line number, right-aligned; --ink-2 on the cursor's line.
        let color = if head_lines.contains(&n) && focused {
            p.ink_2
        } else {
            p.faint
        };
        if style.line_numbers {
            painter.text(
                pos2(gutter.left() + numbers_w - 10.0, line_rect.top() + lh / 2.0),
                egui::Align2::RIGHT_CENTER,
                (n + 1).to_string(),
                style.font.clone(),
                color,
            );
        }
        geo.layouts.insert(n, l);
    }
    LineMarks {
        fold_clicks,
        lint_marks,
        spell_words,
    }
}
