//! The grammar side of the scroll area's closure: which paragraphs near the viewport are
//! extracted and checked. Split out of `show`.

use super::*;

/// Re-extracts the paragraphs around the viewport when the document, the target or the scroll
/// position asks for it, and turns the server's findings into marks.
pub(super) fn refresh_window(
    ui: &Ui,
    ed: &mut Editor,
    checks: &mut crate::writing::Checks,
    now_t: f64,
    first: usize,
    last: usize,
) {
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
}

/// Queues the paragraphs near the screen (40 lines around it) for LanguageTool, once.
pub(super) fn queue_checks(
    ed: &mut Editor,
    checks: &mut crate::writing::Checks,
    out: &mut Output,
    first: usize,
    last: usize,
) {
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
}
