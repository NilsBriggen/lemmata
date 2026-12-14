//! Caches that follow document edits: highlighter/prose line states, conflict markers, spell and
//! grammar replacements.

use super::*;

/// Zero-allocation prose state step borrowing line `k` directly from `d.rope` (`WR-9`).
pub(super) fn advance_prose_line(d: &Doc, k: usize, st: &mut lemmata_project::prose::State) {
    let slice = d.rope.line(k);
    match slice.as_str() {
        Some(s) => lemmata_project::prose::advance_state(s.trim_end_matches(['\n', '\r']), st),
        None => {
            let owned = slice.to_string();
            lemmata_project::prose::advance_state(owned.trim_end_matches(['\n', '\r']), st);
        }
    }
}

/// Returns `(misspelled_spans, has_pending)` on `line`, where each span is
/// `(col_from, col_to, normalized_word)` (`WR-7`, `WR-9`, `BUG-041`).
/// `has_pending` is `true` if any checkable word on the line is still awaiting an async verdict.
pub(super) fn misspelled_on_line(
    line: &str,
    state: &mut lemmata_project::prose::State,
    spell: &mut crate::writing::spell::Spell,
) -> (Vec<(usize, usize, String)>, bool) {
    #[cfg(test)]
    SPELL_LINE_LEXES.with(|n| n.set(n.get() + 1));

    let spans = lemmata_project::prose::own_language_words_normalized(line, state);
    if spans.is_empty() {
        return (Vec::new(), false);
    }
    let mut out = Vec::new();
    let mut has_pending = false;
    let ascii = line.is_ascii();
    let (mut byte, mut ch) = (0usize, 0usize);
    let mut chars = line.char_indices();
    let mut to_char = |b: usize| -> usize {
        if ascii {
            return b;
        }
        while byte < b {
            match chars.next() {
                Some((_, c)) => {
                    byte += c.len_utf8();
                    ch += 1;
                }
                None => break,
            }
        }
        ch
    };
    for (a, b, word) in spans {
        let (is_bad, is_pending) = spell.check_word(word.as_ref());
        if is_pending {
            has_pending = true;
        }
        if is_bad {
            let from = to_char(a);
            let to = to_char(b);
            out.push((from, to, word.into_owned()));
        }
    }
    (out, has_pending)
}

pub(super) fn line_starts_with_conflict_marker(doc: &Doc, line_idx: usize) -> bool {
    let line = doc.rope.line(line_idx);
    if line.len_bytes() < 7 {
        return false;
    }
    let mut buf = [0u8; 7];
    let mut filled = 0;
    for chunk in line.chunks() {
        let take = (7 - filled).min(chunk.len());
        buf[filled..filled + take].copy_from_slice(&chunk.as_bytes()[..take]);
        filled += take;
        if filled == 7 {
            break;
        }
    }
    matches!(&buf, b"<<<<<<<" | b"|||||||" | b"=======" | b">>>>>>>")
}

pub(super) fn rope_has_conflict_marker(rope: &ropey::Rope) -> bool {
    let mut col = 0usize;
    let mut buf = [0u8; 7];
    for chunk in rope.chunks() {
        let bytes = chunk.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if col >= 7 {
                match bytes[i..].iter().position(|&b| b == b'\n') {
                    Some(rel) => {
                        i += rel + 1;
                        col = 0;
                    }
                    None => break,
                }
            } else {
                let b = bytes[i];
                i += 1;
                if b == b'\n' {
                    col = 0;
                } else {
                    buf[col] = b;
                    col += 1;
                    if col == 7 && matches!(&buf, b"<<<<<<<" | b"|||||||" | b"=======" | b">>>>>>>")
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Patches incremental highlighter (`ED-10`) and prose (`WR-9`) `LineStateCache`s from pending
/// `Doc` edits while preserving the accumulated `(from, tail)` span for `update_heights`.
pub(super) fn sync_line_caches(ed: &mut Editor) {
    if ed.hl_version == ed.doc.version {
        return;
    }
    let prev_version = ed.hl_version;
    let edit = ed.doc.take_edit();
    let old_lines = ed.last_line_count;
    let new_lines = ed.doc.line_count();
    if let Some((from, tail)) = edit {
        ed.pending_height_edit = Some(match ed.pending_height_edit {
            Some((f, t)) => (f.min(from), t.min(tail)),
            None => (from, tail),
        });
    } else if ed.hl_version != u64::MAX {
        ed.pending_height_edit = None;
    }
    if ed.hl_version != u64::MAX {
        match edit {
            Some((from, tail)) if from.saturating_add(tail) <= old_lines.min(new_lines) => {
                ed.hl.patch(from, old_lines, new_lines, tail, &ed.doc);
                ed.prose.patch(from, old_lines, new_lines, tail, |k, st| {
                    advance_prose_line(&ed.doc, k, st);
                });
                // When the file had no conflict markers at `prev_version`, only the edited lines
                // could introduce one; skip the whole-file scan on normal typing.
                if !ed.conflicts_has_marker && ed.conflicts.0 == prev_version {
                    let end = new_lines.saturating_sub(tail);
                    if !(from..end).any(|k| line_starts_with_conflict_marker(&ed.doc, k)) {
                        ed.conflicts.0 = ed.doc.version;
                    }
                }
            }
            Some((from, _)) => {
                ed.hl.invalidate_from(from);
                ed.prose.invalidate_from(from);
            }
            None => {
                ed.hl.clear();
                ed.prose.clear();
            }
        }
    }
    ed.hl_version = ed.doc.version;
    ed.last_line_count = new_lines;
}

/// Applies a grammar quick-fix replacement for `g`, mapping every cursor/selection endpoint
/// through the `ChangeSet` delta so selections never drift when lengths differ (`BUG-038`).
pub(super) fn apply_grammar_replacement(
    ed: &mut Editor,
    g: &GrammarMark,
    replacement: &str,
) -> bool {
    if !g.editable
        || g.from > g.to
        || g.to > ed.doc.len()
        || ed.doc.slice(g.from, g.to) != g.flagged
    {
        return false;
    }
    let cs = crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change {
        from: g.from,
        to: g.to,
        insert: replacement.to_owned(),
    }]);
    let ranges = ed
        .doc
        .selection
        .ranges
        .iter()
        .map(|r| Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
        .collect();
    let sel = Selection::normalized(ranges, ed.doc.selection.main);
    ed.doc
        .apply(cs, sel, crate::editor::buffer::EditKind::Other);
    true
}

/// Applies a spell suggestion replacement for `from..to` when the raw slice still matches `raw`.
pub(super) fn apply_spell_replacement(
    ed: &mut Editor,
    from: usize,
    to: usize,
    raw: &str,
    replacement: &str,
) -> bool {
    if from > to || to > ed.doc.len() || ed.doc.slice(from, to) != raw {
        return false;
    }
    ed.doc.apply(
        crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change {
            from,
            to,
            insert: replacement.to_owned(),
        }]),
        Selection::cursor(from + replacement.chars().count()),
        crate::editor::buffer::EditKind::Other,
    );
    true
}
