//! The per-frame `show` entry point: painting, interactions, keyboard and completion.

use super::hover::*;
use super::input::*;
use super::layout::*;
use super::paint::*;
use super::support::*;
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

        // Viewport-scoped grammar (`WR-9`, `BUG-114`): extract ONLY `[first-60 .. last+60]`
        // (aligned to enclosing paragraph boundaries, bounded by ±64 lines) from `ed.doc.rope`
        // starting at the cached prose state — zero full-doc `String`/`Vec<char>`.
        let last_line = ed.doc.line_count().saturating_sub(1);
        let win_first = first.saturating_sub(60);
        let win_last = (last + 60).min(last_line);
        if ed.tex && checks.grammar.target.is_some() {
            let target_changed = ed.grammar_target != checks.grammar.target;
            if target_changed {
                ed.grammar_target = checks.grammar.target.clone();
            }
            let version_changed = ed.grammar_paras.0.0 != ed.doc.version;
            let scrolled_out = !version_changed
                && (first < ed.grammar_paras.0.1
                    || last.saturating_sub(1) > ed.grammar_paras.0.2
                    || first.abs_diff(ed.grammar_window) > 20);
            let mut should_extract = scrolled_out;
            if version_changed {
                if ed.grammar_paras.0.0 != u64::MAX && now_t - ed.last_activity < 1.5 {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_secs_f64(
                            1.5 - (now_t - ed.last_activity) + 0.01,
                        ));
                } else {
                    should_extract = true;
                }
            } else if target_changed {
                // Re-queue already-extracted viewport paragraphs for the new server/language.
                ed.grammar_due = now_t.max(f64::MIN_POSITIVE);
            }
            if should_extract {
                let (para_first, para_last) =
                    crate::writing::grammar::expand_paragraph_bounds(&ed.doc, win_first, win_last);
                let (start_state, prose_incomplete) = ed
                    .prose
                    .state_at(para_first, |k, st| advance_prose_line(&ed.doc, k, st));
                if !prose_incomplete {
                    let paras = crate::writing::grammar::paragraphs_in_range(
                        &ed.doc,
                        para_first,
                        para_last,
                        start_state,
                    );
                    ed.grammar_paras = ((ed.doc.version, para_first, para_last), paras);
                    ed.grammar_due = now_t.max(f64::MIN_POSITIVE);
                }
            }
            let key = (ed.grammar_paras.0, checks.grammar.generation);
            if ed.grammar_paras.0.0 == ed.doc.version && ed.grammar_marks.0 != key {
                let mut marks = Vec::new();
                for para in &ed.grammar_paras.1 {
                    let text: String = para.text.iter().collect();
                    for m in checks.grammar.found(&text).unwrap_or_default() {
                        let off = crate::writing::grammar::utf16_to_char(&para.text, m.offset);
                        let end =
                            crate::writing::grammar::utf16_to_char(&para.text, m.offset + m.length);
                        if let Some((from, to, editable, flagged)) =
                            crate::writing::grammar::to_source_in_doc(para, off, end - off, &ed.doc)
                        {
                            marks.push(GrammarMark {
                                from,
                                to,
                                editable,
                                flagged,
                                message: m.message.clone(),
                                replacements: m.replacements.clone(),
                                rule: m.rule_id.clone(),
                            });
                        }
                    }
                }
                ed.grammar_marks = (key, marks);
            }
        } else if !ed.grammar_marks.1.is_empty()
            || !ed.grammar_paras.1.is_empty()
            || ed.grammar_target.is_some()
        {
            ed.grammar_marks = (((u64::MAX, 0, 0), u64::MAX), Vec::new());
            ed.grammar_paras = ((u64::MAX, 0, 0), Vec::new());
            ed.grammar_target = None;
        }

        // Gutter: seamless --gutter surface (no vertical border line).
        let gutter = Rect::from_min_size(visible.min, vec2(gutter_w, visible.height()));
        painter.rect_filled(gutter, 0, p.gutter);

        let focused = ui.memory(|m| m.has_focus(id));
        let win_focused = ui.input(|i| i.viewport().focused != Some(false));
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
        // Paragraphs near the screen (40 lines around it) go to LanguageTool once, also those
        // scrolled to without an edit.
        if ed.grammar_due > 0.0
            && checks.grammar.target.is_some()
            && ed.grammar_paras.0.0 == ed.doc.version
        {
            ed.grammar_due = 0.0;
            ed.grammar_window = first;
            let lo = ed.doc.line_start(first.saturating_sub(40));
            let hi = ed
                .doc
                .line_end((last + 40).min(ed.doc.line_count()).saturating_sub(1));
            for para in ed
                .grammar_paras
                .1
                .iter()
                .filter(|pp| pp.from <= hi && pp.to >= lo)
            {
                let t: String = para.text.iter().collect();
                if !checks.grammar.asked.contains(&t) {
                    out.grammar_check.push(t);
                }
            }
        }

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
        let (unmatched_by_line, long_unmatched) =
            bucket_spans(&ed.doc, ed.unmatched.1.iter().copied());
        let (grammar_by_line, long_grammar) = bucket_spans(
            &ed.doc,
            ed.grammar_marks.1.iter().map(|g| (g.from, g.to)),
        );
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
                vec2(
                    (content_w - gutter_w).max(area.width() - gutter_w),
                    l.height,
                ),
            );
            let start = ed.doc.line_start(n);
            let len = text.chars().count();
            let base = screen(text_x, top);
            let at = |col: usize| base + col_pos(&l, col, cw, tab).0.to_vec2();

            // Active line tint spans seamlessly across gutter and text.
            if head_lines.contains(&n) {
                let full_row =
                    Rect::from_min_max(pos2(gutter.left(), line_rect.top()), line_rect.max);
                painter.rect_filled(full_row, 0, p.line_hl);
            }
            // Subtle green tint + gutter accent bar for unreviewed AI edit lines.
            if !ed.ai_diff_lines.is_empty() && ed.ai_diff_lines.contains(&n) {
                let full_row =
                    Rect::from_min_max(pos2(gutter.left(), line_rect.top()), line_rect.max);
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
                let fill = if p.dark {
                    Color32::from_rgba_unmultiplied(0xaa, 0xfe, 0x66, 0x1a)
                } else {
                    Color32::from_rgba_unmultiplied(0x99, 0xff, 0x77, 0x80)
                };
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
                let fill =
                    Color32::from_rgba_unmultiplied(240, 190, 40, if c.active { 107 } else { 56 });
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
                            Stroke::new(2.0, Color32::from_rgba_unmultiplied(220, 160, 20, 179)),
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
                        wavy(&painter, x0, x1.max(x0 + 6.0), y + underline_dy, color);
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
                            if ed.spell_line_cache.len() >= 512
                                && !ed.spell_line_cache.contains_key(&n)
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
                                wavy(&painter, x0, x1, y + underline_dy, p.error);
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
                lint_marker(&painter, r, worst);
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
                                Stroke::new(1.4, Color32::from_gray(0x88)),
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
                let g =
                    ui.fonts_mut(|f| f.layout_no_wrap("…".into(), style.font.clone(), p.accent));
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

        let mut tooltip_shown = ed.spell_menu.is_some();
        let mut hovered_problem_line: Option<usize> = None;
        // The problems of a line, on hovering its marker.
        if !tooltip_shown
            && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
            && let Some(&(r, n)) = lint_marks.iter().find(|(r, _)| r.contains(pos))
        {
            hovered_problem_line = Some(n);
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
            tooltip_shown = true;
        }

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
            if let Some(span) = ed.math_cache.3.clone().filter(|s| ed.math_hidden != Some(s.from)) {
                let row = preview_row(&span).cloned();
                let (primary_tex, fallback_tex) = match &row {
                    Some(r) => (r.tex.as_str(), None),
                    None => span.render_input(),
                };
                if !primary_tex.trim().is_empty()
                    || fallback_tex.is_some_and(|f| !f.trim().is_empty())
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
                                col_pos(l, span.from.saturating_sub(ed.doc.line_start(n)), cw, tab)
                                    .0;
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
                let cursor =
                    Rect::from_min_size(screen(text_x, tops[n]) + pt.to_vec2(), vec2(2.0, lh));
                if let Some(pre) = &ed.preedit {
                    let g =
                        ui.fonts_mut(|f| f.layout_no_wrap(pre.clone(), style.font.clone(), p.ink));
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

        // Visible inline conflict action bars anchored above each `<<<<<<<` line (`OV-4`).
        let mut conflict_bars: Vec<(usize, Rect)> = Vec::new();
        if !ed.conflicts.1.blocks.is_empty() {
            let bar_x0 = screen(gutter_w, 0.0).x;
            let bar_x1 = screen(content_w, 0.0).x.max(visible.right());
            for (bi, b) in ed.conflicts.1.blocks.iter().enumerate() {
                if b.start_line < tops.len() && ed.heights[b.start_line] > 0.0 {
                    let bar_top = screen(0.0, tops[b.start_line] - CONFLICT_BAR_H).y;
                    let bar_rect =
                        Rect::from_min_max(pos2(bar_x0, bar_top), pos2(bar_x1, bar_top + CONFLICT_BAR_H));
                    if bar_rect.intersects(visible) {
                        conflict_bars.push((bi, bar_rect));
                    }
                }
            }
        }
        let conflict_hit = ui
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|pos| conflict_bars.iter().any(|(_, r)| r.contains(pos)));

        // The pointer: fold markers and placeholders first.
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
        let response = ui.interact(visible, id, Sense::click_and_drag());
        if std::mem::take(&mut ed.refocus) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::MultilineTextInput, true, label));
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
        if response.hovered() && !conflict_hit {
            ui.ctx().set_cursor_icon(if mods.alt {
                egui::CursorIcon::Crosshair
            } else {
                egui::CursorIcon::Text
            });
        }
        let hit = |geo: &mut Geo, ui: &Ui, d: &Doc, pos: Pos2| -> (usize, usize, f32) {
            let y = pos.y - origin.y;
            let n = tops
                .partition_point(|&t| t <= y)
                .saturating_sub(1)
                .min(d.line_count() - 1);
            let local = vec2(pos.x - screen(text_x, 0.0).x, (y - tops[n]).max(0.0));
            let (cw, tab) = (geo.lay.cw, geo.tab);
            let col = col_at(geo.line(ui, d, n), local, cw, tab);
            (
                d.line_start(n) + col.min(d.line_len(n)),
                n,
                local.x,
            )
        };
        // Hovering a problem's text shows its message too (after CodeMirror's 300 ms).
        if !tooltip_shown
            && response.hovered()
            && !ed.problems.is_empty()
            && ui.input(|i| i.pointer.time_since_last_movement()) > 0.3
            && let Some(pos) = response.hover_pos()
        {
            let (at, line_n, _) = hit(&mut geo, ui, &ed.doc, pos);
            let here: Vec<&Problem> = ed
                .problems
                .iter()
                .filter(|pr| at >= pr.from && at <= pr.to && pr.to > pr.from)
                .collect();
            if !here.is_empty() {
                hovered_problem_line = Some(line_n);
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
                if ed.tex
                    && !has_cached
                    && ed.awaiting_code_actions != Some((ed.doc.version, line_n))
                {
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
                tooltip_shown = true;
            }
        } else if !tooltip_shown && response.hovered() && !ed.problems.is_empty() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(320));
        }
        // Clear `awaiting_code_actions` once the pointer leaves the problem line so hovering back
        // retries cleanly if texlab was still starting or an earlier request expired (`BUG-115`).
        if hovered_problem_line.is_none() {
            ed.awaiting_code_actions = None;
        }
        // Hover cards (editor/hover.ts): after resting 300 ms on a \ref, \cite, image or input.
        let mut hovered_lsp_span: Option<(u64, usize, usize, usize)> = None;
        if ed.tex && !tooltip_shown {
            let rested = ui.input(|i| i.pointer.time_since_last_movement()) > 0.3;
            let pointer = ui.input(|i| i.pointer.hover_pos());
            let on_card = pointer
                .zip(ed.hover.as_ref())
                .is_some_and(|(pt, h)| h.2.expand(4.0).contains(pt));
            let found = response.hover_pos().and_then(|pos| {
                let (at, n, _) = hit(&mut geo, ui, &ed.doc, pos);
                crate::editor::hover::target_at(&ed.doc.line(n), at - ed.doc.line_start(n)).map(|t| (n, t))
            });
            match found {
                Some((n, t))
                    if rested || ed.hover.as_ref().is_some_and(|h| h.0 == n && h.1 == t) =>
                {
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
                        let (at, n, _) = hit(&mut geo, ui, &ed.doc, pos);
                        let col = at - ed.doc.line_start(n);
                        let line_text = ed.doc.line(n);
                        if let Some((col_from, col_to)) =
                            crate::editor::hover::lsp_hover_span(&line_text, col)
                        {
                            let span_key = (ed.doc.version, n, col_from, col_to);
                            hovered_lsp_span = Some(span_key);
                            if rested {
                                if let Some((path, ver, l, c, text)) = &look.hover
                                    && *path == ed.path
                                    && *ver == ed.doc.version
                                    && *l == n
                                    && *c >= col_from
                                    && *c < col_to
                                {
                                    if ed.lsp_hover_cache.as_ref().is_none_or(|e| {
                                        !e.matches(&ed.path, ed.doc.version, n, col)
                                            || e.text != *text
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
                                        problem_tooltip_text(
                                            ui,
                                            p,
                                            pos + vec2(0.0, 14.0),
                                            &entry.text,
                                        );
                                        tooltip_shown = true;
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
                tooltip_shown = true;
            }
        } else if tooltip_shown {
            ed.hover = None;
        }
        // Clear `awaiting_hover` once the pointer leaves the hovered word span so returning to it
        // retries cleanly if texlab was still starting or an earlier request timed out (`BUG-115`).
        if ed.awaiting_hover.is_some() && ed.awaiting_hover != hovered_lsp_span {
            ed.awaiting_hover = None;
        }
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
                let (at, _, _) = hit(&mut geo, ui, &ed.doc, pos);
                out.dropped_files = Some((files, at));
            }
        }
        // A click on commented text shows its thread.
        if response.clicked()
            && !ed.comments.is_empty()
            && let Some(pos) = response.interact_pointer_pos()
        {
            let (at, _, _) = hit(&mut geo, ui, &ed.doc, pos);
            out.comment_click = ed
                .comments
                .iter()
                .find(|c| at >= c.from && at < c.to)
                .map(|c| c.id.clone());
        }
        // Right-click: Cut, Copy, Paste; on a misspelled word also pooled suggestions, session
        // ignore, and personal/project dictionary actions (`WR-8`, `WR-10`).
        if response.secondary_clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            ui.memory_mut(|m| m.request_focus(id));
            let (at, _, _) = hit(&mut geo, ui, &ed.doc, pos);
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
        // Hovering a grammar finding: its message, the fixes, and "Ignore this rule".
        if !tooltip_shown
            && ed.grammar_tip.as_ref().is_none_or(|t| !t.keyboard)
            && let Some(pos) = response.hover_pos()
            && ui.input(|i| i.pointer.time_since_last_movement()) > 0.3
        {
            let (at, n, _) = hit(&mut geo, ui, &ed.doc, pos);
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
        } else if tooltip_shown && ed.grammar_tip.as_ref().is_some_and(|t| !t.keyboard) {
            ed.grammar_tip = None;
        }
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
            let (at, line, x) = hit(&mut geo, ui, &ed.doc, pos);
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
            drag_to(ed, &mut geo, ui, at, line, x);
        } else if let Some(pos) = response.interact_pointer_pos().filter(|_| {
            ed.drag.is_some()
                && response.is_pointer_button_down_on()
                && ui.input(|i| i.pointer.primary_down())
        }) {
            let (at, line, x) = hit(&mut geo, ui, &ed.doc, pos);
            drag_to(ed, &mut geo, ui, at, line, x);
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
                let (at, line, x) = hit(&mut geo, ui, &ed.doc, pos);
                drag_to(ed, &mut geo, ui, at, line, x);
            }
        }
        if !ui.input(|i| i.pointer.any_down()) {
            ed.drag = None;
        }
        // Paint and interact inline Git conflict action bars on top of the editor surface (`OV-4`).
        let mut resolve_choice: Option<(usize, crate::panels::conflicts::ConflictChoice)> = None;
        if !conflict_bars.is_empty() {
            let (ours_lbl, theirs_lbl) =
                crate::panels::conflicts::button_labels(ed.conflict_operation.as_deref());
            let unbalanced = ed.conflicts.1.unbalanced;
            let disabled_tip =
                "Conflict markers in this file are unbalanced. Fix them manually before using one-click resolution.";
            for &(bi, bar_rect) in &conflict_bars {
                let clipped = bar_rect.intersect(visible);
                if clipped.height() <= 0.0 || clipped.width() <= 0.0 {
                    continue;
                }
                painter.rect_filled(bar_rect, 0, p.surface_2);
                painter.hline(
                    bar_rect.x_range(),
                    bar_rect.top() + 0.5,
                    Stroke::new(1.0, p.border),
                );
                let content_rect = Rect::from_min_max(
                    pos2(screen(text_x, 0.0).x, bar_rect.top()),
                    bar_rect.max,
                );
                let mut bar_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(("conflict-bar", bi))
                        .max_rect(content_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                bar_ui.set_clip_rect(clipped);
                bar_ui.spacing_mut().item_spacing.x = 6.0;
                let mut btn = |label: &str, choice: crate::panels::conflicts::ConflictChoice| {
                    let fg = if unbalanced { p.faint } else { p.accent_text };
                    let galley = bar_ui.painter().layout_no_wrap(
                        label.to_owned(),
                        FontId::new(11.5, crate::theme::font::sans_500()),
                        fg,
                    );
                    let size = vec2(galley.size().x + 12.0, 18.0);
                    let sense = if unbalanced {
                        Sense::hover()
                    } else {
                        Sense::click()
                    };
                    let (r, resp) = bar_ui.allocate_exact_size(size, sense);
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, !unbalanced, label)
                    });
                    let fill = if unbalanced {
                        p.surface_3
                    } else if resp.hovered() {
                        p.accent_soft
                    } else {
                        p.surface
                    };
                    let stroke = if unbalanced {
                        p.border
                    } else if resp.hovered() {
                        p.accent
                    } else {
                        p.border_strong
                    };
                    bar_ui.painter().rect(
                        r,
                        egui::CornerRadius::same(4),
                        fill,
                        Stroke::new(1.0, stroke),
                        egui::StrokeKind::Inside,
                    );
                    bar_ui
                        .painter()
                        .galley(r.center() - galley.size() / 2.0, galley, fg);
                    let resp = if unbalanced {
                        resp.on_hover_text(disabled_tip)
                    } else {
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                    };
                    if !unbalanced && resp.clicked() {
                        resolve_choice = Some((bi, choice));
                    }
                };
                btn(ours_lbl, crate::panels::conflicts::ConflictChoice::Ours);
                btn(theirs_lbl, crate::panels::conflicts::ConflictChoice::Theirs);
                btn("Keep both", crate::panels::conflicts::ConflictChoice::Both);
                if unbalanced {
                    bar_ui
                        .label(
                            egui::RichText::new("Unbalanced conflict markers — resolve manually")
                                .size(11.0)
                                .color(p.error),
                        )
                        .on_hover_text(disabled_tip);
                }
            }
        } else if ed.conflicts.1.unbalanced {
            let warn_rect = Rect::from_min_size(
                pos2(screen(gutter_w, 0.0).x, visible.top()),
                vec2((content_w - gutter_w).max(area.width() - gutter_w), 22.0),
            );
            painter.rect_filled(warn_rect, 0, p.error_soft);
            painter.text(
                pos2(screen(text_x, 0.0).x, warn_rect.center().y),
                egui::Align2::LEFT_CENTER,
                "Unbalanced Git conflict markers detected — edit markers manually.",
                FontId::new(11.5, crate::theme::font::sans_500()),
                p.error,
            );
        }
        (
            visible,
            origin,
            spell_words,
            response.hovered(),
            tooltip_shown,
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

    let hit_outside = |geo: &mut Geo, ui: &Ui, d: &Doc, pos: Pos2| -> (usize, usize, f32) {
        let y = pos.y - scroll_origin.y;
        let n = tops
            .partition_point(|&t| t <= y)
            .saturating_sub(1)
            .min(d.line_count() - 1);
        let local = vec2(pos.x - (scroll_origin.x + text_x), (y - tops[n]).max(0.0));
        let (cw, tab) = (geo.lay.cw, geo.tab);
        let col = col_at(geo.line(ui, d, n), local, cw, tab);
        (d.line_start(n) + col.min(d.line_len(n)), n, local.x)
    };
    let pos_anchor = |geo: &mut Geo, ui: &Ui, d: &Doc, pos: usize| -> Pos2 {
        let clamped = pos.min(d.len());
        let n = d.line_of(clamped);
        let col = clamped.saturating_sub(d.line_start(n));
        let pt = col_pos(geo.line(ui, d, n), col, cw, tab).0;
        let line_top = tops.get(n).copied().unwrap_or(0.0);
        scroll_origin + vec2(text_x, line_top) + pt.to_vec2()
    };

    // The keyboard.
    if ui.memory(|m| m.has_focus(id)) {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            )
        });
        // Moved out instead of cloned: a paste payload can be megabytes (`E-15`). Handed back
        // below, once the editor has read them, so outer panels still see this frame's events.
        let events = ui.input_mut(|i| std::mem::take(&mut i.events));
        let page = (visible.height() / style.line_height).floor().max(1.0) as usize;
        let mut quick_fix_consumed = false;
        let mut open_quick_fix = |ed: &mut Editor, geo: &mut Geo| {
            let head = ed.doc.selection.main().head;
            if let Some(&(from, to, ref word)) =
                spell_words.iter().find(|w| head >= w.0 && head <= w.1)
            {
                let raw = ed.doc.slice(from, to);
                let cell = checks.spell.suggest_async(word, ui.ctx());
                let at = pos_anchor(geo, ui, &ed.doc, from) + vec2(0.0, style.line_height);
                ed.grammar_tip = None;
                ed.completion = None;
                ed.hover = None;
                ed.spell_menu = Some(SpellMenu {
                    doc_version: ed.doc.version,
                    word: word.clone(),
                    raw,
                    from,
                    to,
                    at,
                    quick_fix: true,
                    selected: 0,
                    suggestions: cell,
                });
            } else if let Some(g) = ed
                .grammar_marks
                .1
                .iter()
                .find(|g| head >= g.from && head <= g.to)
                .cloned()
            {
                let at = pos_anchor(geo, ui, &ed.doc, g.from);
                ed.spell_menu = None;
                ed.completion = None;
                ed.hover = None;
                ed.grammar_tip = Some(GrammarTip {
                    doc_version: ed.doc.version,
                    mark: g,
                    at,
                    keyboard: true,
                    selected: 0,
                });
            }
        };

        if ed.queued == Some("quick-fix") {
            ed.queued = None;
            open_quick_fix(ed, &mut geo);
            quick_fix_consumed = true;
        } else if let Some(q) = ed.queued.take() {
            let indent = style.indent;
            key_press(
                ui,
                ed,
                style,
                Key::F35,
                Modifiers::NONE,
                &mut geo,
                page,
                &mut out,
                indent,
                Some(q),
            );
        }

        // Pre-pass for keyboard quick-fix trigger (`Alt+Enter` / macOS `Cmd+.`) and popover
        // navigation (`↑`/`↓`/`Enter`/`Esc`/`1`–`6`/`I`), suppressing paired `Event::Text` so
        // digits or `i` never leak into `ed.doc` (`WR-10`). Also consumes `Escape` (or closes on
        // typing) for mouse right-click `SpellMenu` so Escape doesn't also dismiss Find/selections.
        for e in &events {
            let Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = e
            else {
                continue;
            };
            if shortcuts::pressed("quick-fix", *modifiers, *key) {
                open_quick_fix(ed, &mut geo);
                quick_fix_consumed = true;
                break;
            }
            let plain = !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd;
            let num_idx = (!modifiers.shift)
                .then_some(match key {
                    Key::Num1 => Some(0usize),
                    Key::Num2 => Some(1),
                    Key::Num3 => Some(2),
                    Key::Num4 => Some(3),
                    Key::Num5 => Some(4),
                    Key::Num6 => Some(5),
                    _ => None,
                })
                .flatten();
            if let Some(m) = &ed.spell_menu
                && !m.quick_fix
            {
                ed.spell_menu = None;
                if *key == Key::Escape {
                    quick_fix_consumed = true;
                    break;
                }
            } else if ed.spell_menu.as_ref().is_some_and(|m| m.quick_fix) {
                let (word, raw, from, to, suggestions, selected) = {
                    let m = ed.spell_menu.as_ref().unwrap();
                    let sugs = match m.suggestions.lock() {
                        Ok(g) => g.clone(),
                        Err(e) => e.into_inner().clone().or_else(|| Some(Vec::new())),
                    };
                    (
                        m.word.clone(),
                        m.raw.clone(),
                        m.from,
                        m.to,
                        sugs,
                        m.selected,
                    )
                };
                let sug_count = suggestions.as_ref().map_or(0, |l| l.len().min(6));
                let total = sug_count + 3;
                if *key == Key::Escape {
                    ed.spell_menu = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain && *key == Key::I && !word.is_empty() {
                    checks.spell.ignore_session(&word);
                    ed.spell_menu = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain
                    && let Some(idx) = num_idx
                    && let Some(list) = &suggestions
                    && let Some(sgn) = list.get(idx)
                {
                    if apply_spell_replacement(ed, from, to, &raw, sgn) {
                        ed.last_activity = now;
                        ed.reveal = true;
                    }
                    ed.spell_menu = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && *key == Key::ArrowDown {
                    if let Some(m) = &mut ed.spell_menu {
                        m.selected = (selected + 1) % total;
                    }
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && *key == Key::ArrowUp {
                    if let Some(m) = &mut ed.spell_menu {
                        m.selected = if selected == 0 {
                            total - 1
                        } else {
                            (selected.min(total - 1)) - 1
                        };
                    }
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && *key == Key::Enter {
                    let sel = selected.min(total - 1);
                    if let Some(list) = &suggestions
                        && let Some(sgn) = list.get(sel)
                    {
                        if apply_spell_replacement(ed, from, to, &raw, sgn) {
                            ed.last_activity = now;
                            ed.reveal = true;
                        }
                    } else if sel == sug_count {
                        checks.spell.ignore_session(&word);
                    } else if sel == sug_count + 1 {
                        checks.spell.mark_known(&word);
                        out.add_word = Some(word);
                    } else {
                        checks.spell.mark_known(&word);
                        out.add_project_word = Some(word);
                    }
                    ed.spell_menu = None;
                    quick_fix_consumed = true;
                    break;
                } else {
                    ed.spell_menu = None;
                }
            } else if ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard) {
                let (mark, selected) = {
                    let t = ed.grammar_tip.as_ref().unwrap();
                    (t.mark.clone(), t.selected)
                };
                let rep_count = if mark.editable {
                    mark.replacements.len().min(6)
                } else {
                    0
                };
                let total = rep_count + 1;
                if *key == Key::Escape {
                    ed.grammar_tip = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain && *key == Key::I {
                    out.ignore_rule = Some(mark.rule);
                    ed.grammar_tip = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain
                    && mark.editable
                    && let Some(idx) = num_idx
                    && let Some(rep) = mark.replacements.get(idx)
                {
                    if apply_grammar_replacement(ed, &mark, rep) {
                        ed.last_activity = now;
                        ed.reveal = true;
                    }
                    ed.grammar_tip = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain
                    && !modifiers.shift
                    && matches!(key, Key::ArrowDown | Key::ArrowRight)
                {
                    if let Some(t) = &mut ed.grammar_tip {
                        t.selected = (selected + 1) % total;
                    }
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && matches!(key, Key::ArrowUp | Key::ArrowLeft)
                {
                    if let Some(t) = &mut ed.grammar_tip {
                        t.selected = if selected == 0 {
                            total - 1
                        } else {
                            (selected.min(total - 1)) - 1
                        };
                    }
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && *key == Key::Enter {
                    let sel = selected.min(total - 1);
                    if mark.editable
                        && let Some(rep) = mark.replacements.get(sel)
                    {
                        if apply_grammar_replacement(ed, &mark, rep) {
                            ed.last_activity = now;
                            ed.reveal = true;
                        }
                    } else {
                        out.ignore_rule = Some(mark.rule);
                    }
                    ed.grammar_tip = None;
                    quick_fix_consumed = true;
                    break;
                } else {
                    ed.grammar_tip = None;
                }
            }
        }

        if !quick_fix_consumed {
            for e in &events {
                // An edit inside a \begin or \end name renames its partner in the same undo step.
                let sync = ed.tex
                    && style.env_sync
                    && matches!(
                        e,
                        Event::Text(_)
                            | Event::Paste(_)
                            | Event::Key {
                                key: Key::Backspace | Key::Delete,
                                pressed: true,
                                ..
                            }
                    )
                    && cmd_is_plain(e)
                    && envs::near_token(&ed.doc, ed.doc.line_of(ed.doc.selection.main().head));
                let before = sync.then(|| (envs::tokens(&ed.doc), ed.doc.journal.len()));
                if handle_event(ui, ed, style, e, &mut geo, page, &mut out) {
                    ed.last_activity = now;
                }
                if let Some((toks, len)) = before
                    && ed.doc.journal.len() == len + 1
                    && let Some(p) = envs::paired_edit(&toks, &ed.doc.journal[len].clone(), &ed.doc)
                {
                    ed.doc.apply_merged(p);
                }
            }
        }
        // Hand the events back for the rest of the frame: outer panels (References, global
        // shortcuts, dialogs) still read them, exactly as they did when this list was cloned.
        // Moving it back keeps the no-copy win for the editor's own pass (`E-15`).
        ui.input_mut(|i| i.events = events);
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

    // Grammar tooltip / keyboard quick-fix popover (`BUG-038`, `WR-10`).
    if let Some(tip) = ed.grammar_tip.clone()
        && (!tooltip_shown || tip.keyboard)
    {
        let g = &tip.mark;
        let rep_count = if g.editable {
            g.replacements.len().min(6)
        } else {
            0
        };
        let sel = tip.selected.min(rep_count);
        let mut keep = tip.keyboard;
        let mut closed_by_action = false;
        let r = egui::Area::new(egui::Id::unique("grammar-tip"))
            .order(if tip.keyboard {
                egui::Order::Foreground
            } else {
                egui::Order::Tooltip
            })
            .pivot(egui::Align2::LEFT_BOTTOM)
            .fixed_pos(tip.at - vec2(0.0, 2.0))
            .constrain_to(ui.ctx().content_rect().shrink(4.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(8)
                    .shadow(p.shadow)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(340.0);
                        ui.spacing_mut().item_spacing = vec2(4.0, 6.0);
                        ui.label(egui::RichText::new(&g.message).size(13.0).color(p.ink));
                        if !g.editable && !g.replacements.is_empty() {
                            let preview = g
                                .replacements
                                .iter()
                                .take(3)
                                .map(|s| if s.is_empty() { "(delete)" } else { s.as_str() })
                                .collect::<Vec<_>>()
                                .join(", ");
                            ui.label(
                                egui::RichText::new(format!(
                                    "Suggested: {preview} (contains LaTeX markup — edit manually)"
                                ))
                                .size(11.5)
                                .color(p.muted),
                            );
                        }
                        ui.horizontal_wrapped(|ui| {
                            let button =
                                |ui: &mut Ui, label: &str, badge: Option<&str>, active: bool| {
                                    let shown = match badge {
                                        Some(b) => format!("{b}  {label}"),
                                        None => label.to_owned(),
                                    };
                                    let galley = ui.painter().layout_no_wrap(
                                        shown,
                                        FontId::proportional(12.0),
                                        p.ink,
                                    );
                                    let (r, resp) = ui.allocate_exact_size(
                                        galley.size() + vec2(16.0, 6.0),
                                        Sense::click(),
                                    );
                                    let fill = if active {
                                        p.accent_soft
                                    } else if resp.hovered() {
                                        p.surface_3
                                    } else {
                                        p.surface_2
                                    };
                                    let stroke_c = if active { p.accent } else { p.border };
                                    ui.painter().rect(
                                        r,
                                        crate::theme::R_SM,
                                        fill,
                                        Stroke::new(1.0, stroke_c),
                                        egui::StrokeKind::Inside,
                                    );
                                    ui.painter().galley(r.min + vec2(8.0, 3.0), galley, p.ink);
                                    resp.widget_info(|| {
                                        egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                                    });
                                    resp.clicked()
                                };
                            if g.editable {
                                for (idx, rep_) in g.replacements.iter().take(6).enumerate() {
                                    let badge = tip.keyboard.then(|| (idx + 1).to_string());
                                    if button(
                                        ui,
                                        if rep_.is_empty() { "(delete)" } else { rep_ },
                                        badge.as_deref(),
                                        tip.keyboard && sel == idx,
                                    ) {
                                        apply_grammar_replacement(ed, g, rep_);
                                        closed_by_action = true;
                                        ed.grammar_tip = None;
                                        return;
                                    }
                                }
                            }
                            if button(
                                ui,
                                "Ignore this rule",
                                tip.keyboard.then_some("I"),
                                tip.keyboard && sel == rep_count,
                            ) {
                                out.ignore_rule = Some(g.rule.clone());
                                closed_by_action = true;
                                ed.grammar_tip = None;
                            }
                        });
                    });
            })
            .response
            .rect;
        if !closed_by_action {
            if tip.keyboard {
                if ui.input(|i| i.pointer.any_pressed())
                    && ui
                        .input(|i| i.pointer.interact_pos())
                        .is_some_and(|pt| !r.contains(pt))
                {
                    keep = false;
                }
            } else if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                let (at, _, _) = hit_outside(&mut geo, ui, &ed.doc, pos);
                keep = r.expand(6.0).contains(pos) || (at >= g.from && at < g.to && editor_hovered);
            }
            if !keep {
                ed.grammar_tip = None;
            }
        }
    }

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

impl Editor {
    /// The completion list: recomputed when the text, the cursor or the lookups change, and the
    /// popup drawn and accepted. Extracted from `show` (`E-23`).
    #[allow(clippy::too_many_arguments)]
    fn update_completion(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        style: &Style,
        look: &Lookups,
        id: egui::Id,
        out: &mut Output,
        tops: &[f32],
        geo: &mut Geo<'_>,
        cw: f32,
        tab: usize,
        scroll_origin: Pos2,
        text_x: f32,
        layout_doc_version: u64,
    ) {
        // The completion list: computed again when the text, the cursor or the lookups change.
        let main = self.doc.selection.main();
        let key = (self.doc.version, main.head, look.generation);
        let wanted = self.complete_wanted.take();
        // egui counts a click on the list as one outside the editor and takes its focus away.
        if self.completion.as_ref().is_some_and(|c| {
            ui.input(|i| i.pointer.interact_pos())
                .is_some_and(|at| c.rect.contains(at))
        }) && !ui.memory(|m| m.has_focus(id))
        {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let focused = ui.memory(|m| m.has_focus(id));
        // A composition the editor lost focus in is over; left set, it would swallow typing.
        if !focused {
            self.preedit = None;
        }
        let cmd_span = |d: &Doc, head: usize| -> (usize, usize, String) {
            let n = d.line_of(head);
            let before = d.slice(d.line_start(n), head);
            let after = d.slice(head, d.line_end(n));
            let name: String = before
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let tail = after
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .count();
            (head - name.chars().count(), head + tail, name)
        };
        if !focused || !main.is_empty() || self.doc.selection.ranges.len() > 1 {
            self.completion = None;
            self.awaiting_server = None;
        } else if let Some(explicit) = wanted
            .or_else(|| {
                self.completion
                    .as_ref()
                    .filter(|c| c.key != key)
                    .map(|c| c.explicit)
            })
            .or_else(|| {
                // texlab answered for this command after the list closed (or never opened).
                self.awaiting_server
                    .as_ref()
                    .and_then(|(req_from, _, _, e, _)| {
                        let (cur_from, _, cur_typed) = cmd_span(&self.doc, main.head);
                        (*req_from == cur_from
                            && look
                                .server
                                .as_ref()
                                .is_some_and(|s| s.matches(&self.path, cur_from, &cur_typed)))
                        .then_some(*e)
                    })
            })
        {
            // Patch highlighter before querying verbatim state so edits typed earlier in this frame
            // never read stale states (`ED-1`, `ED-10`).
            sync_line_caches(self);
            // Budgeted: completion must not synchronously scan to line 20k on the first key after a
            // jump. An unknown state counts as not verbatim and repaints later (`E-14`).
            let in_verbatim = if self.tex {
                let (verbatim, exact) = self
                    .hl
                    .is_verbatim_line_budgeted(&self.doc, self.doc.line_of(main.head));
                if !exact {
                    ui.ctx().request_repaint();
                }
                verbatim
            } else {
                false
            };
            let mut found: Vec<complete::Found> = [
                complete::latex_with_verbatim(&self.doc, main.head, look, explicit, in_verbatim),
                complete::snippets_with_verbatim(&self.doc, main.head, look, in_verbatim),
            ]
            .into_iter()
            .flatten()
            .collect();
            // texlab's extra commands arrive on their own and join the list (lspCommandCompletions, ED-4).
            if complete::wants_server_with_verbatim(&self.doc, main.head, explicit, in_verbatim) {
                let (cur_from, cur_to, cur_typed) = cmd_span(&self.doc, main.head);
                match &look.server {
                    Some(cache) if cache.matches(&self.path, cur_from, &cur_typed) => {
                        self.awaiting_server = None;
                        found.push(complete::Found {
                            items: complete::server_items(&cache.items, cur_from, cur_to),
                            filter: true,
                        });
                    }
                    _ => {
                        let already_pending =
                            self.awaiting_server
                                .as_ref()
                                .is_some_and(|(f, h, p, _, ver)| {
                                    *f == cur_from
                                        && *h == main.head
                                        && *p == cur_typed
                                        && *ver == self.doc.version
                                });
                        if !already_pending {
                            out.server_complete = Some((main.head, cur_from));
                            self.awaiting_server =
                                Some((cur_from, main.head, cur_typed, explicit, self.doc.version));
                        }
                    }
                }
            } else {
                self.awaiting_server = None;
            }
            let prev_selected = if wanted.is_none() {
                self.completion
                    .as_ref()
                    .and_then(|c| c.items.get(c.selected).map(|(it, _)| it.label.clone()))
            } else {
                None
            };
            let items = complete::rank(&self.doc, found);
            let selected = prev_selected
                .as_deref()
                .and_then(|label| items.iter().position(|(it, _)| &*it.label == label))
                .unwrap_or(0);
            let top = if selected >= 6 {
                selected.saturating_sub(5)
            } else {
                0
            };
            self.completion = (!items.is_empty()).then_some(Completion {
                items,
                selected,
                explicit,
                key,
                top,
                scrolled: 0.0,
                rect: Rect::NOTHING,
            });
        }
        // Always compute `popup_anchor` after `self.completion` is finalized (`BUG-190`) so switching
        // completion contexts (e.g. accepting `\begin` into `\begin{|}`) never lags by one frame.
        let popup_anchor = self.completion.as_ref().and_then(|c| {
            let (it, _) = c.items.first()?;
            let n = self.doc.line_of(it.from.min(self.doc.len()));
            let &line_top = tops.get(n)?;
            if self.doc.version != layout_doc_version {
                geo.layouts.remove(&n);
            }
            let col = it.from.saturating_sub(self.doc.line_start(n));
            let pt = col_pos(geo.line(ui, &self.doc, n), col, cw, tab).0;
            Some(scroll_origin + vec2(text_x, line_top) + pt.to_vec2())
        });
        if let (Some(anchor), Some(c)) = (popup_anchor, &mut self.completion) {
            // A small rendered glyph beside each maths item (.cm-math-glyph, KaTeX's 1.21 em).
            let mut glyph =
                |ui: &Ui, tex: &str, at: Pos2, size: f32| match crate::writing::render::render(
                    ui.ctx(),
                    tex,
                    false,
                    size * 1.21,
                    p.ink,
                ) {
                    Ok(m) => {
                        let r = Rect::from_min_size(pos2(at.x, at.y - m.size.y / 2.0), m.size);
                        ui.painter().image(
                            m.texture.id(),
                            r,
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        m.size.x
                    }
                    Err(_) => 0.0,
                };
            let mut info = |ui: &mut Ui, it: &complete::Item| {
                if let Some(t) = &it.info {
                    ui.label(egui::RichText::new(t.as_ref()).color(p.ink));
                } else if let Some(t) = &it.preview {
                    // .cm-math-info: the symbol large, the code it inserts under it.
                    ui.spacing_mut().item_spacing.y = 6.0;
                    if let Ok(m) =
                        crate::writing::render::render(ui.ctx(), t, true, 13.0 * 1.21, p.ink)
                    {
                        ui.image((m.texture.id(), m.size));
                    }
                    let code = match &it.apply {
                        Apply::Snippet(a) => a.replace("${}", "▢"),
                        Apply::LspSnippet(a) => crate::editor::snippet::parse_lsp(a).text,
                        _ => t.to_string(),
                    };
                    ui.label(
                        egui::RichText::new(code)
                            .font(FontId::monospace(11.0))
                            .color(p.muted),
                    );
                }
            };
            if let popup::Picked::Item(i) = popup::show(
                ui.ctx(),
                p,
                &style.font,
                anchor,
                style.line_height,
                c,
                &mut glyph,
                &mut info,
            ) {
                accept(self, i, style.indent, style.env_sync, &mut *out);
                ui.memory_mut(|m| m.request_focus(id));
            }
        }
    }
}

impl Editor {
    /// The spell quick-fix menu (suggestions, ignore, dictionaries). Extracted from `show`
    /// (`E-23`).
    fn draw_spell_menu(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        checks: &mut crate::writing::Checks,
        out: &mut Output,
    ) {
        if let Some(menu) = &self.spell_menu {
            let suggestions = match menu.suggestions.lock() {
                Ok(g) => g.clone(),
                Err(e) => e.into_inner().clone().or_else(|| Some(Vec::new())),
            };
            let (word, raw, from, to, quick_fix, selected) = (
                menu.word.clone(),
                menu.raw.clone(),
                menu.from,
                menu.to,
                menu.quick_fix,
                menu.selected,
            );
            let sug_count = suggestions.as_ref().map_or(0, |l| l.len().min(6));
            let sel = selected.min(sug_count + 2);
            let mut close = ui.input(|i| i.key_pressed(Key::Escape));
            let r = egui::Area::new(egui::Id::unique("spell-menu"))
                .order(egui::Order::Foreground)
                .fixed_pos(menu.at)
                .constrain_to(ui.ctx().content_rect().shrink(4.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(crate::theme::R_LG)
                        .shadow(p.shadow)
                        .inner_margin(egui::Margin::same(5))
                        .show(ui, |ui| {
                            ui.set_min_width(220.0);
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let muted = |ui: &mut Ui, t: &str| {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin::symmetric(10, 6))
                                    .show(ui, |ui| {
                                        ui.label(egui::RichText::new(t).size(12.0).color(p.muted));
                                    });
                            };
                            let item = |ui: &mut Ui,
                                        t: &str,
                                        color: Color32,
                                        badge: Option<&str>,
                                        active: bool| {
                                let text_w = ui
                                    .painter()
                                    .layout_no_wrap(t.into(), FontId::proportional(13.0), color)
                                    .size()
                                    .x;
                                let extra = if badge.is_some() { 34.0 } else { 20.0 };
                                let w = ui.available_width().max(220.0).max(text_w + extra);
                                let (r, resp) =
                                    ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
                                if active {
                                    ui.painter()
                                        .rect_filled(r, crate::theme::R_SM, p.accent_soft);
                                } else if resp.hovered() {
                                    ui.painter().rect_filled(r, crate::theme::R_SM, p.surface_3);
                                }
                                ui.painter().text(
                                    pos2(r.left() + 10.0, r.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    t,
                                    FontId::proportional(13.0),
                                    color,
                                );
                                if let Some(b) = badge {
                                    ui.painter().text(
                                        pos2(r.right() - 10.0, r.center().y),
                                        egui::Align2::RIGHT_CENTER,
                                        b,
                                        FontId::monospace(11.0),
                                        p.muted,
                                    );
                                }
                                resp.widget_info(|| {
                                    egui::WidgetInfo::labeled(egui::Role::MenuItem, true, t)
                                });
                                resp.clicked()
                            };
                            if !quick_fix {
                                // Cut and Copy are always enabled (matching Ctrl+X/Ctrl+C cutting/copying the current line).
                                for (label, enabled, cmd) in [
                                    ("Cut", true, egui::ViewportCommand::RequestCut),
                                    ("Copy", true, egui::ViewportCommand::RequestCopy),
                                    ("Paste", true, egui::ViewportCommand::RequestPaste),
                                ] {
                                    let color = if enabled { p.ink } else { p.faint };
                                    if item(ui, label, color, None, false) && enabled {
                                        ui.ctx().send_viewport_cmd(cmd);
                                        close = true;
                                    }
                                }
                            }
                            if word.is_empty() {
                                return;
                            }
                            if !quick_fix {
                                ui.add_space(4.0);
                                let line_y = ui.cursor().top();
                                ui.painter().hline(
                                    ui.min_rect().x_range(),
                                    line_y,
                                    Stroke::new(1.0, p.border),
                                );
                                ui.add_space(4.0);
                            }
                            match &suggestions {
                                None => muted(ui, "Finding suggestions…"),
                                Some(list) if list.is_empty() => muted(ui, "No suggestions"),
                                Some(list) => {
                                    for (idx, sgn) in list.iter().take(6).enumerate() {
                                        let badge = quick_fix.then(|| (idx + 1).to_string());
                                        if item(
                                            ui,
                                            sgn,
                                            p.ink,
                                            badge.as_deref(),
                                            quick_fix && sel == idx,
                                        ) {
                                            apply_spell_replacement(self, from, to, &raw, sgn);
                                            close = true;
                                        }
                                    }
                                }
                            }
                            ui.add_space(4.0);
                            let line_y = ui.cursor().top();
                            ui.painter().hline(
                                ui.min_rect().x_range(),
                                line_y,
                                Stroke::new(1.0, p.border),
                            );
                            ui.add_space(4.0);
                            if item(
                                ui,
                                &format!("Ignore “{word}” for this session"),
                                p.muted,
                                quick_fix.then_some("I"),
                                quick_fix && sel == sug_count,
                            ) {
                                checks.spell.ignore_session(&word);
                                close = true;
                            }
                            if item(
                                ui,
                                &format!("Add “{word}” to personal dictionary"),
                                p.muted,
                                None,
                                quick_fix && sel == sug_count + 1,
                            ) {
                                checks.spell.mark_known(&word);
                                out.add_word = Some(word.clone());
                                close = true;
                            }
                            if item(
                                ui,
                                &format!("Add “{word}” to project dictionary"),
                                p.muted,
                                None,
                                quick_fix && sel == sug_count + 2,
                            ) {
                                checks.spell.mark_known(&word);
                                out.add_project_word = Some(word.clone());
                                close = true;
                            }
                        });
                })
                .response
                .rect;
            if ui.input(|i| i.pointer.any_pressed())
                && ui
                    .input(|i| i.pointer.interact_pos())
                    .is_some_and(|pt| !r.contains(pt))
            {
                close = true;
            }
            if close {
                self.spell_menu = None;
            }
        }
    }
}
