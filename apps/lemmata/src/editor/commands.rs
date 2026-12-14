//! Editing commands that need no layout: CodeMirror's defaultKeymap, closeBrackets, toggleComment
//! and the environment-aware Enter of editor/environments.ts. Moves that depend on how lines are
//! drawn (up/down, page, wrapped line ends) live in the view.

use super::buffer::{Change, ChangeSet, Doc, EditKind, Range, Selection};
use unicode_segmentation::UnicodeSegmentation;

/// One indentation level: spaces or a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indent {
    Spaces(usize),
    Tab,
}

impl Indent {
    pub fn unit(self) -> String {
        match self {
            Indent::Spaces(n) => " ".repeat(n),
            Indent::Tab => "\t".into(),
        }
    }
    /// How many columns one level is (a tab is drawn 4 wide).
    pub fn width(self) -> usize {
        match self {
            Indent::Spaces(n) => n,
            Indent::Tab => 4,
        }
    }
    pub fn tab_size(self) -> usize {
        self.width()
    }
    /// From the settings value: 2, 4, 8 or "tab".
    pub fn from_setting(v: &serde_json::Value) -> Self {
        match v {
            serde_json::Value::String(s) if s == "tab" => Indent::Tab,
            v => Indent::Spaces(v.as_u64().filter(|n| [2, 4, 8].contains(n)).unwrap_or(4) as usize),
        }
    }
}

/// Columns of leading whitespace, tabs to the next stop.
pub fn indent_columns(text: &str, tab: usize) -> usize {
    let mut col = 0;
    for c in text.chars() {
        match c {
            ' ' => col += 1,
            '\t' => col += tab - col % tab,
            _ => break,
        }
    }
    col
}

/// Whitespace that reaches `cols` columns in this indentation style.
fn indent_string(cols: usize, indent: Indent) -> String {
    match indent {
        Indent::Tab => "\t".repeat(cols / 4) + &" ".repeat(cols % 4),
        Indent::Spaces(_) => " ".repeat(cols),
    }
}

/// How many chars of an all-whitespace prefix survive Backspace: the first prefix whose
/// column count reaches the indent stop below the current column (`E-32`, one pass).
fn backspace_keep(before: &str, indent: Indent) -> usize {
    let cols = indent_columns(before, indent.tab_size());
    let target = (cols - 1) / indent.width() * indent.width();
    let mut col = 0;
    for (k, c) in before.chars().enumerate() {
        if col >= target {
            return k;
        }
        col += if c == ' ' {
            1
        } else {
            indent.tab_size() - col % indent.tab_size()
        };
    }
    before.chars().count()
}

fn leading_ws(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
}

// ── Characters and groups ──────────────────────────────────────────────────

#[derive(PartialEq, Clone, Copy)]
enum Cat {
    Word,
    Space,
    Other,
}

fn cat(c: char) -> Cat {
    if c.is_alphanumeric() || c == '_' {
        Cat::Word
    } else if c.is_whitespace() {
        Cat::Space
    } else {
        Cat::Other
    }
}

/// The next grapheme boundary after (or before) `pos`, staying within its line; at a line's end or
/// start it crosses the line break.
fn by_char(d: &Doc, pos: usize, forward: bool) -> usize {
    let line = d.line_of(pos);
    let start = d.line_start(line);
    let text = d.line(line);
    let col = pos - start;
    // Walk the graphemes counting chars, without collecting them into a Vec.
    if forward {
        let mut acc = 0;
        for (_, g) in text.grapheme_indices(true) {
            if acc > col {
                return start + acc;
            }
            acc += g.chars().count();
        }
        if acc > col {
            return start + acc;
        }
        if line + 1 < d.line_count() {
            d.line_start(line + 1)
        } else {
            pos
        }
    } else {
        let mut acc = 0;
        let mut best = None;
        for (_, g) in text.grapheme_indices(true) {
            if acc >= col {
                break;
            }
            best = Some(acc);
            acc += g.chars().count();
        }
        if acc < col {
            best = Some(acc);
        }
        match best {
            Some(o) => start + o,
            None if line > 0 => d.line_end(line - 1),
            None => pos,
        }
    }
}

/// CodeMirror's byGroup: across one run of word or punctuation characters, with spaces before it.
fn by_group(d: &Doc, pos: usize, forward: bool) -> usize {
    let line = d.line_of(pos);
    let start = d.line_start(line);
    let text = d.line(line);
    // A cursor can sit between a CRLF's two characters, past the line's text.
    let mut col = (pos - start).min(text.chars().count());
    if forward {
        let mut chars = text.chars();
        let Some(first) = chars.nth(col) else {
            return by_char(d, pos, true);
        };
        let mut c = cat(first);
        // The original loop examines `text[col]` first, which always advances.
        col += 1;
        for n in chars {
            let n = cat(n);
            if c == Cat::Space {
                c = n;
            }
            if n != c {
                break;
            }
            col += 1;
        }
    } else {
        if col == 0 {
            return by_char(d, pos, false);
        }
        let end_byte = text.char_indices().nth(col).map_or(text.len(), |(b, _)| b);
        let mut it = text[..end_byte].char_indices().rev();
        let mut c = cat(it.next().unwrap().1);
        // The first examined char always matches itself, so the original loop decrements once.
        col -= 1;
        for (_, ch) in it {
            let n = cat(ch);
            if c == Cat::Space {
                c = n;
            }
            if n != c {
                break;
            }
            col -= 1;
        }
    }
    start + col
}

/// Moves every range: `extend` keeps the anchor (Shift).
pub fn move_ranges(d: &mut Doc, extend: bool, mut to: impl FnMut(&Doc, Range) -> usize) {
    let ranges = d.selection.ranges.clone();
    let moved = ranges
        .into_iter()
        .map(|r| {
            let head = to(d, r);
            if extend {
                Range::new(r.anchor, head)
            } else {
                Range::cursor(head)
            }
        })
        .collect();
    d.selection = Selection::normalized(moved, d.selection.main);
    d.break_group();
}

pub fn char_left(d: &mut Doc, extend: bool) {
    // Without Shift a selection collapses to its start, as browsers do.
    move_ranges(d, extend, |d, r| {
        if !extend && !r.is_empty() {
            r.from()
        } else {
            by_char(d, r.head, false)
        }
    });
}

pub fn char_right(d: &mut Doc, extend: bool) {
    move_ranges(d, extend, |d, r| {
        if !extend && !r.is_empty() {
            r.to()
        } else {
            by_char(d, r.head, true)
        }
    });
}

pub fn group_left(d: &mut Doc, extend: bool) {
    move_ranges(d, extend, |d, r| by_group(d, r.head, false));
}

pub fn group_right(d: &mut Doc, extend: bool) {
    move_ranges(d, extend, |d, r| by_group(d, r.head, true));
}

/// Home: to the first non-blank character, or the line start when already there.
#[cfg(test)]
pub fn line_boundary_backward(d: &mut Doc, extend: bool) {
    move_ranges(d, extend, |d, r| {
        let line = d.line_of(r.head);
        let start = d.line_start(line);
        let text = d.line(line);
        let first = start + leading_ws(&text).chars().count();
        if r.head == first { start } else { first }
    });
}

pub fn doc_start(d: &mut Doc, extend: bool) {
    move_ranges(d, extend, |_, _| 0);
}

pub fn doc_end(d: &mut Doc, extend: bool) {
    move_ranges(d, extend, |d, _| d.len());
}

pub fn select_all(d: &mut Doc) {
    d.selection = Selection::single(Range::new(0, d.len()));
}

/// Escape: one cursor, the main one (a selection stays).
pub fn simplify_selection(d: &mut Doc) -> bool {
    if d.selection.ranges.len() > 1 {
        d.selection = Selection::single(d.selection.main());
        return true;
    }
    false
}

/// Alt-l: the whole lines of each range, including the line break.
pub fn select_line(d: &mut Doc) {
    let ranges = d
        .selection
        .ranges
        .iter()
        .map(|r| {
            let first = d.line_start(d.line_of(r.from()));
            let last = d.line_of(r.to());
            let end = if last + 1 < d.line_count() {
                d.line_start(last + 1)
            } else {
                d.len()
            };
            Range::new(first, end)
        })
        .collect();
    d.selection = Selection::normalized(ranges, d.selection.main);
}

/// Mod-d: adds the next occurrence of the main selection (or selects the word at the cursor).
pub fn select_next_occurrence(d: &mut Doc) -> bool {
    let main = d.selection.main();
    if main.is_empty() {
        let (from, to) = word_at(d, main.head);
        if from == to {
            return false;
        }
        let mut ranges = d.selection.ranges.clone();
        ranges[d.selection.main] = Range::new(from, to);
        d.selection = Selection::normalized(ranges, d.selection.main);
        return true;
    }
    let needle: Vec<char> = d.slice(main.from(), main.to()).chars().collect();
    let last = d.selection.ranges.iter().map(|r| r.to()).max().unwrap_or(0);
    let m = needle.len();
    if m == 0 {
        return false;
    }
    let end = d.len().saturating_sub(m);
    // After the last selection, then from the top: the first occurrence not selected yet.
    // One pass over the rope with a rolling window, instead of copying the whole document.
    let mut window: std::collections::VecDeque<char> = std::collections::VecDeque::with_capacity(m);
    let mut primary = None;
    let mut wrap = None;
    for (i, ch) in d.rope.chars().enumerate() {
        if window.len() == m {
            window.pop_front();
        }
        window.push_back(ch);
        if window.len() < m {
            continue;
        }
        let at = i + 1 - m;
        if at > end {
            break;
        }
        if window.iter().copied().eq(needle.iter().copied())
            && !d.selection.ranges.iter().any(|r| r.from() == at)
        {
            if at >= last {
                primary = Some(at);
            } else if at < last.min(end + 1) {
                // Keep the first match from the top, not the last one before `last`.
                wrap = wrap.or(Some(at));
            }
            if primary.is_some() {
                break;
            }
        }
    }
    let hit = primary.or(wrap);
    match hit {
        Some(i) => {
            let mut ranges = d.selection.ranges.clone();
            ranges.push(Range::new(i, i + needle.len()));
            let n = ranges.len() - 1;
            d.selection = Selection::normalized(ranges, n);
            true
        }
        None => false,
    }
}

/// The word (letters, digits, `_`) touching `pos`.
pub fn word_at(d: &Doc, pos: usize) -> (usize, usize) {
    let line = d.line_of(pos);
    let start = d.line_start(line);
    let text = d.line(line);
    let col = (pos - start).min(text.chars().count());
    let is_word = |c: char| cat(c) == Cat::Word;
    let byte = text.char_indices().nth(col).map_or(text.len(), |(b, _)| b);
    let a = col
        - text[..byte]
            .chars()
            .rev()
            .take_while(|&c| is_word(c))
            .count();
    let b = col + text[byte..].chars().take_while(|&c| is_word(c)).count();
    (start + a, start + b)
}

// ── Inserting and deleting ─────────────────────────────────────────────────

/// Typed text replaces each range.
pub fn insert_text(d: &mut Doc, text: &str) {
    let n = text.chars().count();
    let (c, s) = d.change_by_range(|_, r| {
        (
            vec![Change {
                from: r.from(),
                to: r.to(),
                insert: text.into(),
            }],
            Range::cursor(r.from() + n),
        )
    });
    d.apply(c, s, EditKind::Input);
}

/// Pasted text: one line per cursor when the line count matches the cursors, as CodeMirror does.
/// Puts whole lines (copied without a selection) above the cursor's line; the cursor stays on
/// its own text.
pub fn paste_lines_above(d: &mut Doc, text: &str) {
    let insert = text.replace("\r\n", "\n").replace('\n', d.eol);
    let n = insert.chars().count();
    let (c, s) = d.change_by_range(|d, r| {
        let at = d.line_start(d.line_of(r.head));
        let insert = insert.clone();
        (
            vec![Change {
                from: at,
                to: at,
                insert,
            }],
            Range::cursor(r.head + n),
        )
    });
    d.apply(c, s, EditKind::Other);
}

pub fn paste(d: &mut Doc, text: &str) {
    let text = text.replace("\r\n", "\n");
    let eol = d.eol;
    let lines: Vec<&str> = text.split('\n').collect();
    let per_range = d.selection.ranges.len() > 1 && lines.len() == d.selection.ranges.len();
    let mut i = 0;
    let (c, s) = d.change_by_range(|_, r| {
        let piece = if per_range {
            lines[i].to_owned()
        } else {
            text.replace('\n', eol)
        };
        i += 1;
        let n = piece.chars().count();
        (
            vec![Change {
                from: r.from(),
                to: r.to(),
                insert: piece,
            }],
            Range::cursor(r.from() + n),
        )
    });
    d.apply(c, s, EditKind::Other);
}

/// Brackets that close themselves when typed (closeBrackets with the TeX language data).
pub const AUTO_CLOSE: [(char, char); 4] = [('(', ')'), ('[', ']'), ('{', '}'), ('$', '$')];

/// True when an odd number of `\` immediately precede char offset `pos` (`ED-8`, `BUG-109`).
pub(crate) fn is_escaped(d: &Doc, pos: usize) -> bool {
    let mut n = 0usize;
    let mut p = pos.min(d.len());
    while p > 0 && d.rope.char(p - 1) == '\\' {
        n += 1;
        p -= 1;
    }
    n % 2 == 1
}

/// True when an odd number of `\` immediately precede `idx` inside `chars`.
fn is_escaped_in_chars(chars: &[char], idx: usize) -> bool {
    let mut n = 0usize;
    let mut i = idx.min(chars.len());
    while i > 0 && chars[i - 1] == '\\' {
        n += 1;
        i -= 1;
    }
    n % 2 == 1
}

/// True when an unescaped `%` precedes cursor offset `pos` on its line.
pub(crate) fn in_comment_before(d: &Doc, pos: usize) -> bool {
    let line = d.line_of(pos);
    let start = d.line_start(line);
    comment_start(&d.slice(start, pos)).is_some()
}

/// True when cursor `pos` sits between an unescaped empty single-dollar pair `$|$` outside math
/// (not `$$|$$`, `\$|$`, `$$x$|$`, or `$a$|$b$`).
fn is_empty_single_dollar(d: &Doc, pos: usize) -> bool {
    pos >= 1
        && pos < d.len()
        && d.rope.char(pos - 1) == '$'
        && !is_escaped(d, pos - 1)
        && d.rope.char(pos) == '$'
        && !(pos >= 2 && d.rope.char(pos - 2) == '$' && !is_escaped(d, pos - 2))
        && !(pos + 1 < d.len() && d.rope.char(pos + 1) == '$')
        && !crate::writing::math::in_math(d, pos - 1)
}

/// Typing one character with closeBrackets: an opening bracket adds its partner, a closing one
/// steps over the one already there; respects `%` comments per range, escaped delimiters
/// (`\$`, `\(`, `\[`, `\{`), and `$|$` → `$$|$$` promotion (`ED-8`). True when handled.
pub fn close_brackets_input(d: &mut Doc, ch: char) -> bool {
    let closing = AUTO_CLOSE.iter().any(|&(_, c)| c == ch);
    let opening = AUTO_CLOSE.iter().find(|&&(o, _)| o == ch).map(|&(_, c)| c);
    if !closing && opening.is_none() {
        return false;
    }
    let can_step_over = |d: &Doc, r: Range| -> bool {
        closing
            && r.is_empty()
            && !in_comment_before(d, r.head)
            && !is_escaped(d, r.head)
            && !(ch == '$' && is_empty_single_dollar(d, r.head))
            && r.head < d.len()
            && d.rope.char(r.head) == ch
    };
    // Pure step-over: every cursor sits right before this closing character (outside comments/escapes).
    if d.selection.ranges.iter().all(|&r| can_step_over(d, r)) {
        move_ranges(d, false, |_, r| r.head + 1);
        return true;
    }
    let Some(close) = opening else {
        // Closing-only char (`)`, `]`, `}`): only intercept if at least one cursor steps over.
        if !d.selection.ranges.iter().any(|&r| can_step_over(d, r)) {
            return false;
        }
        let (c, s) = d.change_by_range(|d, r| {
            if can_step_over(d, r) {
                (Vec::new(), Range::cursor(r.head + 1))
            } else {
                (
                    vec![Change {
                        from: r.from(),
                        to: r.to(),
                        insert: ch.to_string(),
                    }],
                    Range::cursor(r.from() + 1),
                )
            }
        });
        d.apply(c, s, EditKind::Input);
        return true;
    };
    let (c, s) = d.change_by_range(|d, r| {
        if in_comment_before(d, r.from()) {
            return (
                vec![Change {
                    from: r.from(),
                    to: r.to(),
                    insert: ch.to_string(),
                }],
                Range::cursor(r.from() + 1),
            );
        }
        let escaped = is_escaped(d, r.from());
        if r.is_empty() {
            let pos = r.head;
            let next = (pos < d.len()).then(|| d.rope.char(pos));
            // Only before whitespace, a closing bracket or the line end, as CodeMirror's `before` set.
            let before_ok = next.is_none_or(|n| n.is_whitespace() || ")]}:;>$".contains(n));
            if ch == '$' {
                if escaped {
                    return (vec![Change::insert(pos, "$")], Range::cursor(pos + 1));
                }
                if is_empty_single_dollar(d, pos) {
                    // Promote `$|$` → `$$|$$` (`ED-8`).
                    return (vec![Change::insert(pos, "$$")], Range::cursor(pos + 1));
                }
                if next == Some('$') {
                    return (Vec::new(), Range::cursor(pos + 1));
                }
                if !before_ok {
                    return (vec![Change::insert(pos, "$")], Range::cursor(pos + 1));
                }
                return (vec![Change::insert(pos, "$$")], Range::cursor(pos + 1));
            }
            if !before_ok {
                return (
                    vec![Change::insert(pos, ch.to_string())],
                    Range::cursor(pos + 1),
                );
            }
            let pair = if escaped {
                format!("{ch}\\{close}")
            } else {
                format!("{ch}{close}")
            };
            (vec![Change::insert(pos, pair)], Range::cursor(pos + 1))
        } else {
            if escaped && ch == '$' {
                return (
                    vec![Change {
                        from: r.from(),
                        to: r.to(),
                        insert: "$".into(),
                    }],
                    Range::cursor(r.from() + 1),
                );
            }
            // Around a selection: wrap it.
            let close_str = if escaped {
                format!("\\{close}")
            } else {
                close.to_string()
            };
            (
                vec![
                    Change::insert(r.from(), ch.to_string()),
                    Change::insert(r.to(), close_str),
                ],
                Range::new(r.anchor + 1, r.head + 1),
            )
        }
    });
    d.apply(c, s, EditKind::Input);
    true
}

/// Backspace between an empty pair (`()`, `\(\)`, `\[\]`, `\{\}`, `$$$$`) deletes the whole pair (`ED-8`).
fn delete_pair(d: &Doc, r: Range) -> Option<Change> {
    if !r.is_empty() || r.head == 0 {
        return None;
    }
    if r.head >= 2 && r.head + 2 <= d.len() {
        let four = d.slice(r.head - 2, r.head + 2);
        if matches!(four.as_str(), "\\(\\)" | "\\[\\]" | "\\{\\}" | "$$$$")
            && !is_escaped(d, r.head - 2)
        {
            return Some(Change::delete(r.head - 2, r.head + 2));
        }
    }
    if r.head < d.len() {
        let around = d.slice(r.head - 1, r.head + 1);
        if AUTO_CLOSE.iter().any(|&(o, c)| around == format!("{o}{c}"))
            && !is_escaped(d, r.head - 1)
        {
            return Some(Change::delete(r.head - 1, r.head + 1));
        }
    }
    None
}

/// Backspace: the selection, or one character; in leading whitespace back to the previous indent
/// column (CodeMirror's deleteCharBackward); an empty auto-closed pair when `pairs`.
pub fn delete_char_backward(d: &mut Doc, indent: Indent, pairs: bool) {
    let (c, s) = d.change_by_range(|d, r| {
        if !r.is_empty() {
            return (
                vec![Change::delete(r.from(), r.to())],
                Range::cursor(r.from()),
            );
        }
        if pairs && let Some(c) = delete_pair(d, r) {
            let at = c.from;
            return (vec![c], Range::cursor(at));
        }
        let line = d.line_of(r.head);
        let start = d.line_start(line);
        let before = d.slice(start, r.head);
        if !before.is_empty() && before.chars().all(|c| c == ' ' || c == '\t') {
            // Back to the previous indent column, in one pass over the prefix (E-32).
            let keep = backspace_keep(&before, indent);
            return (
                vec![Change::delete(start + keep, r.head)],
                Range::cursor(start + keep),
            );
        }
        let to = by_char(d, r.head, false);
        (vec![Change::delete(to, r.head)], Range::cursor(to))
    });
    d.apply(c, s, EditKind::Delete);
}

pub fn delete_char_forward(d: &mut Doc) {
    let (c, s) = d.change_by_range(|d, r| {
        if !r.is_empty() {
            return (
                vec![Change::delete(r.from(), r.to())],
                Range::cursor(r.from()),
            );
        }
        let to = by_char(d, r.head, true);
        (vec![Change::delete(r.head, to)], Range::cursor(r.head))
    });
    d.apply(c, s, EditKind::Delete);
}

pub fn delete_group_backward(d: &mut Doc) {
    let (c, s) = d.change_by_range(|d, r| {
        if !r.is_empty() {
            return (
                vec![Change::delete(r.from(), r.to())],
                Range::cursor(r.from()),
            );
        }
        let to = by_group(d, r.head, false);
        (vec![Change::delete(to, r.head)], Range::cursor(to))
    });
    d.apply(c, s, EditKind::Delete);
}

pub fn delete_group_forward(d: &mut Doc) {
    let (c, s) = d.change_by_range(|d, r| {
        if !r.is_empty() {
            return (
                vec![Change::delete(r.from(), r.to())],
                Range::cursor(r.from()),
            );
        }
        let to = by_group(d, r.head, true);
        (vec![Change::delete(r.head, to)], Range::cursor(r.head))
    });
    d.apply(c, s, EditKind::Delete);
}

/// Deletes from the cursor to the start of its line (macOS `Cmd+Backspace`, `BUG-191`),
/// or deletes the selection when non-empty.
pub fn delete_to_line_start(d: &mut Doc) {
    let (c, s) = d.change_by_range(|d, r| {
        if !r.is_empty() {
            return (
                vec![Change::delete(r.from(), r.to())],
                Range::cursor(r.from()),
            );
        }
        let start = d.line_start(d.line_of(r.head));
        if r.head > start {
            (vec![Change::delete(start, r.head)], Range::cursor(start))
        } else {
            (Vec::new(), r)
        }
    });
    d.apply(c, s, EditKind::Delete);
}

/// Deletes from the cursor to the end of its line (macOS `Cmd+Delete`, `BUG-191`),
/// or deletes the selection when non-empty.
pub fn delete_to_line_end(d: &mut Doc) {
    let (c, s) = d.change_by_range(|d, r| {
        if !r.is_empty() {
            return (
                vec![Change::delete(r.from(), r.to())],
                Range::cursor(r.from()),
            );
        }
        let end = d.line_end(d.line_of(r.head));
        if r.head < end {
            (vec![Change::delete(r.head, end)], Range::cursor(r.head))
        } else {
            (Vec::new(), r)
        }
    });
    d.apply(c, s, EditKind::Delete);
}

/// The last line a range covers: one ending at a line's start doesn't include that line.
fn last_line(d: &Doc, r: &Range) -> usize {
    let (first, last) = (d.line_of(r.from()), d.line_of(r.to()));
    if !r.is_empty() && last > first && r.to() == d.line_start(last) {
        last - 1
    } else {
        last
    }
}

/// The 0-based line spans the ranges cover, merged when they touch.
fn line_blocks(d: &Doc) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for r in &d.selection.ranges {
        let first = d.line_of(r.from());
        let last = last_line(d, r);
        match out.last_mut() {
            Some(b) if first <= b.1 + 1 => b.1 = b.1.max(last),
            _ => out.push((first, last)),
        }
    }
    out
}

/// Shift-Mod-k: removes the selected lines.
pub fn delete_line(d: &mut Doc) {
    let blocks = line_blocks(d);
    let mut changes = Vec::new();
    for &(a, b) in &blocks {
        let from = d.line_start(a);
        let to = if b + 1 < d.line_count() {
            d.line_start(b + 1)
        } else {
            d.len()
        };
        // The last line takes the break before it instead.
        let from = if b + 1 >= d.line_count() && a > 0 {
            d.line_end(a - 1)
        } else {
            from
        };
        changes.push(Change::delete(from, to));
    }
    let cs = ChangeSet::new(changes);
    let ranges = d
        .selection
        .ranges
        .iter()
        .map(|r| Range::cursor(cs.map(r.head, -1)))
        .collect();
    let s = Selection::normalized(ranges, d.selection.main);
    d.apply(cs, s, EditKind::Other);
}

/// Alt-Up / Alt-Down: moves the selected lines past their neighbour.
pub fn move_lines(d: &mut Doc, down: bool) -> bool {
    let blocks = line_blocks(d);
    let n = d.line_count();
    if blocks
        .iter()
        .any(|&(a, b)| if down { b + 1 >= n } else { a == 0 })
    {
        return false;
    }
    let mut changes = Vec::new();
    let mut shifts = Vec::new();
    let eol = d.eol;
    let nl = eol.len() as isize;
    for &(a, b) in &blocks {
        let block = (a..=b).map(|l| d.line(l)).collect::<Vec<_>>().join(eol);
        let (from, to, text, delta) = if down {
            let other = d.line(b + 1);
            (
                d.line_start(a),
                d.line_end(b + 1),
                format!("{other}{eol}{block}"),
                other.chars().count() as isize + nl,
            )
        } else {
            let other = d.line(a - 1);
            (
                d.line_start(a - 1),
                d.line_end(b),
                format!("{block}{eol}{other}"),
                -(other.chars().count() as isize + nl),
            )
        };
        changes.push(Change {
            from,
            to,
            insert: text,
        });
        shifts.push((d.line_start(a), d.line_end(b), delta));
    }
    let ranges = d
        .selection
        .ranges
        .iter()
        .map(|r| {
            let delta = shifts
                .iter()
                .find(|(f, t, _)| r.from() >= *f && r.from() <= *t)
                .map_or(0, |s| s.2);
            Range::new(
                (r.anchor as isize + delta) as usize,
                (r.head as isize + delta) as usize,
            )
        })
        .collect();
    let s = Selection::normalized(ranges, d.selection.main);
    d.apply(ChangeSet::new(changes), s, EditKind::Other);
    true
}

/// Shift-Alt-Up / Shift-Alt-Down: duplicates the selected lines; the selection moves with the copy below.
pub fn copy_lines(d: &mut Doc, down: bool) {
    let blocks = line_blocks(d);
    let mut changes = Vec::new();
    let mut total = 0isize;
    let mut shift_for = Vec::new();
    let eol = d.eol;
    for &(a, b) in &blocks {
        let block = (a..=b).map(|l| d.line(l)).collect::<Vec<_>>().join(eol);
        let len = (block.chars().count() + eol.len()) as isize;
        changes.push(Change::insert(d.line_end(b), format!("{eol}{block}")));
        if down {
            shift_for.push((d.line_start(a), d.line_end(b), total + len));
        } else {
            shift_for.push((d.line_start(a), d.line_end(b), total));
        }
        total += len;
    }
    let ranges = d
        .selection
        .ranges
        .iter()
        .map(|r| {
            let delta = shift_for
                .iter()
                .find(|(f, t, _)| r.from() >= *f && r.from() <= *t)
                .map_or(0, |s| s.2);
            Range::new(
                (r.anchor as isize + delta) as usize,
                (r.head as isize + delta) as usize,
            )
        })
        .collect();
    let s = Selection::normalized(ranges, d.selection.main);
    d.apply(ChangeSet::new(changes), s, EditKind::Other);
}

/// Mod-] / Tab: one level more on every selected line.
pub fn indent_more(d: &mut Doc, indent: Indent) {
    let unit = indent.unit();
    let mut changes = Vec::new();
    for (a, b) in line_blocks(d) {
        for l in a..=b {
            if !d.line(l).trim().is_empty() || a == b {
                changes.push(Change::insert(d.line_start(l), unit.clone()));
            }
        }
    }
    finish_line_edit(d, changes);
}

/// Mod-[ / Shift-Tab: one level less.
pub fn indent_less(d: &mut Doc, indent: Indent) {
    let mut changes = Vec::new();
    for (a, b) in line_blocks(d) {
        for l in a..=b {
            let text = d.line(l);
            let ws = leading_ws(&text);
            let cols = indent_columns(ws, indent.tab_size());
            if cols == 0 {
                continue;
            }
            let target = (cols - 1) / indent.width() * indent.width();
            let new = indent_string(target, indent);
            changes.push(Change {
                from: d.line_start(l),
                to: d.line_start(l) + ws.chars().count(),
                insert: new,
            });
        }
    }
    finish_line_edit(d, changes);
}

fn finish_line_edit(d: &mut Doc, changes: Vec<Change>) {
    let cs = ChangeSet::new(changes);
    let ranges = d
        .selection
        .ranges
        .iter()
        .map(|r| Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
        .collect();
    let s = Selection::normalized(ranges, d.selection.main);
    d.apply(cs, s, EditKind::Other);
}

/// Mod-/: comments the selected lines with `%`, or uncomments them when all are commented.
pub fn toggle_comment(d: &mut Doc) {
    let mut lines = Vec::new();
    for (a, b) in line_blocks(d) {
        lines.extend(a..=b);
    }
    let texts: Vec<String> = lines.iter().map(|&l| d.line(l)).collect();
    let nonblank: Vec<usize> = (0..lines.len())
        .filter(|&i| !texts[i].trim().is_empty())
        .collect();
    let all_commented = !nonblank.is_empty()
        && nonblank
            .iter()
            .all(|&i| texts[i][leading_ws(&texts[i]).len()..].starts_with('%'));
    let mut changes = Vec::new();
    if all_commented {
        for &i in &nonblank {
            let ws = leading_ws(&texts[i]).chars().count();
            let at = d.line_start(lines[i]) + ws;
            let rest = &texts[i][leading_ws(&texts[i]).len()..];
            let n = if rest.starts_with("% ") { 2 } else { 1 };
            changes.push(Change::delete(at, at + n));
        }
    } else {
        // Common prefix of leading whitespace across non-blank lines so mixed tabs and spaces
        // never get split (`BUG-123`).
        let col = if let Some(&first) = nonblank.first() {
            let mut prefix: Vec<char> = leading_ws(&texts[first]).chars().collect();
            for &i in &nonblank[1..] {
                let ws = leading_ws(&texts[i]);
                let common = prefix
                    .iter()
                    .zip(ws.chars())
                    .take_while(|(a, b)| **a == *b)
                    .count();
                prefix.truncate(common);
                if prefix.is_empty() {
                    break;
                }
            }
            prefix.len()
        } else {
            0
        };
        let targets: Vec<usize> = if nonblank.is_empty() {
            (0..lines.len()).collect()
        } else {
            nonblank
        };
        for i in targets {
            changes.push(Change::insert(d.line_start(lines[i]) + col, "% "));
        }
    }
    finish_line_edit(d, changes);
}

/// Index of the first unescaped `%`, in chars.
pub fn comment_start(text: &str) -> Option<usize> {
    let mut chars = text.chars();
    let mut i = 0;
    while let Some(c) = chars.next() {
        if c == '\\' {
            chars.next();
            i += 2;
            continue;
        }
        if c == '%' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Their lines are content, not code: indenting them would change it. One list with the
/// project scanner, so the editor and the project agree on what is verbatim.
pub(crate) const VERBATIM: &[&str] = lemmata_project::CODE_VERBATIM_ENVS;

/// List environments where `style.auto_item` continues `\item` / `\bibitem` on Enter (`ED-7`).
const LIST_ENVS: &[&str] = &[
    "itemize",
    "enumerate",
    "description",
    "compactitem",
    "compactenum",
    "compactdesc",
    "thebibliography",
    "list",
    "trivlist",
];

/// If `rest` begins with `\end{name}`, returns `Some(name)`.
fn closing_env_name(rest: &str) -> Option<&str> {
    let after = rest.trim_start().strip_prefix("\\end{")?;
    let end = after.find('}')?;
    let name = &after[..end];
    (!name.contains(['{', '\n'])).then_some(name)
}

/// The indentation (in columns) the environment rules give a new line at `pos`, or None to keep the
/// line's own (editor/environments.ts `environmentIndent`), backed by cached `envs::tokens(d)` (`ED-6`).
pub fn environment_indent(
    d: &Doc,
    pos: usize,
    rest_of_line: &str,
    indent: Indent,
) -> Option<usize> {
    let open = super::envs::open_envs_at(d, pos);
    let closing = rest_of_line.trim_start().starts_with("\\end");
    let tok = if closing
        && let Some(cname) = closing_env_name(rest_of_line)
        && let Some(found) = open.iter().rev().find(|t| t.name == cname)
    {
        found
    } else {
        open.last()?
    };
    if VERBATIM.contains(&tok.name.as_str()) {
        return None;
    }
    if tok.name == "document" && !closing {
        return None;
    }
    let base = indent_columns(&d.line(tok.line), indent.tab_size());
    Some(if closing { base } else { base + indent.width() })
}

/// Reindent lines (CodeMirror's indentRange with the environment rules): the selected lines, or
/// the whole file. Lines no rule speaks for keep their indentation; blank lines lose theirs.
pub fn reindent_lines(d: &mut Doc, indent: Indent) -> bool {
    let r = d.selection.main();
    let (first, last) = if r.is_empty() {
        (0, d.line_count() - 1)
    } else {
        (d.line_of(r.from()), last_line(d, &r))
    };
    let tokens = super::envs::tokens(d);
    let mut next = 0;
    let mut open: Vec<(String, usize)> = Vec::new();
    // Lines given a new indentation in this pass: later lines line up with the new one.
    let mut new_cols: std::collections::HashMap<usize, usize> = Default::default();
    let mut changes = Vec::new();
    for n in 0..=last {
        let start = d.line_start(n);
        while next < tokens.len() && tokens[next].start() < start {
            let tok = &tokens[next];
            if tok.begin {
                open.push((tok.name.clone(), tok.line));
            } else if let Some(k) = open.iter().rposition(|(nm, _)| *nm == tok.name) {
                open.truncate(k);
            }
            next += 1;
        }
        if n < first {
            continue;
        }
        let text = d.line(n);
        let closing = text.trim_start().starts_with("\\end");
        let Some((name, line)) = (if closing
            && let Some(cname) = closing_env_name(&text)
            && let Some(found) = open.iter().rev().find(|(nm, _)| nm == cname)
        {
            Some(found)
        } else {
            open.last()
        }) else {
            continue;
        };
        if VERBATIM.contains(&name.as_str()) || (name == "document" && !closing) {
            continue;
        }
        let base = new_cols
            .get(line)
            .copied()
            .unwrap_or_else(|| indent_columns(&d.line(*line), indent.tab_size()));
        let cols = if text.trim().is_empty() {
            0
        } else if closing {
            base
        } else {
            base + indent.width()
        };
        let lead = leading_ws(&text);
        let norm = indent_string(cols, indent);
        if lead != norm {
            new_cols.insert(n, cols);
            changes.push(Change {
                from: start,
                to: start + lead.chars().count(),
                insert: norm,
            });
        }
    }
    if changes.is_empty() {
        return false;
    }
    let cs = ChangeSet::new(changes);
    let ranges = d
        .selection
        .ranges
        .iter()
        .map(|r| Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
        .collect();
    let sel = Selection::normalized(ranges, d.selection.main);
    d.apply(cs, sel, EditKind::Other);
    true
}

/// Wraps the selected lines in `\\begin{name}` … `\\end{name}` (Editor.svelte wrapInEnvironment):
/// the lines move in one level, and the cursor lands after `\\begin{name}`.
pub fn wrap_in_environment(d: &mut Doc, name: &str, indent: Indent) {
    let r = d.selection.main();
    let (first, last) = (d.line_of(r.from()), last_line(d, &r));
    let from = d.line_start(first);
    let to = d.line_end(last);
    let lead = leading_ws(&d.line(first)).to_owned();
    let unit = indent.unit();
    let eol = d.eol;
    let body: Vec<String> = d
        .slice(from, to)
        .replace("\r\n", "\n")
        .split('\n')
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("{unit}{l}")
            }
        })
        .collect();
    let insert = format!(
        "{lead}\\begin{{{name}}}{eol}{}{eol}{lead}\\end{{{name}}}",
        body.join(eol)
    );
    let at = from + lead.chars().count() + format!("\\begin{{{name}}}").chars().count();
    d.apply(
        ChangeSet::new(vec![Change { from, to, insert }]),
        Selection::cursor(at),
        EditKind::Input,
    );
}

/// Finds unescaped `\[` (`true`) or `\]` (`false`) markers on `line` (outside `%` comments).
fn display_math_markers(line: &str) -> Vec<bool> {
    let chars: Vec<char> = line.chars().collect();
    let code_end = comment_start(line).unwrap_or(chars.len());
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < code_end {
        if chars[i] == '\\' && !is_escaped_in_chars(&chars, i) {
            match chars[i + 1] {
                '[' => {
                    out.push(true);
                    i += 2;
                    continue;
                }
                ']' => {
                    out.push(false);
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        i += 1;
    }
    out
}

/// True when `pos` lies inside a verbatim environment.
fn in_verbatim_env(d: &Doc, pos: usize) -> bool {
    super::envs::open_env_at(d, pos).is_some_and(|t| VERBATIM.contains(&t.name.as_str()))
}

/// indentOnInput: once what's typed at the start of a line reads `\end{…}` or `\]`, the line
/// lines up with its `\begin` or `\[` (part of the same undo step as the typing, `ED-7`).
pub fn indent_on_input(d: &mut Doc, indent: Indent) -> bool {
    static END: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\s*\\end(?:\{[^}]*\}?)?$").unwrap());
    static CLOSE_DISPLAY: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\s*\\\]$").unwrap());
    let head = d.selection.main().head;
    let n = d.line_of(head);
    let start = d.line_start(n);
    let before = d.slice(start, head);
    let line = d.line(n);
    let cols = if END.is_match(&before) {
        let Some(c) = environment_indent(d, start, &line, indent) else {
            return false;
        };
        c
    } else if CLOSE_DISPLAY.is_match(&before)
        && d.slice(head, d.line_end(n)).trim().is_empty()
        && !in_verbatim_env(d, start)
    {
        // Match opening `\[` within 80 lines above (`ED-7`).
        let first = n.saturating_sub(80);
        let mut depth = 1i32;
        let mut found = None;
        for k in (first..n).rev() {
            if in_verbatim_env(d, d.line_start(k)) {
                continue;
            }
            let text = d.line(k);
            for is_open in display_math_markers(&text).into_iter().rev() {
                if is_open {
                    depth -= 1;
                    if depth == 0 {
                        found = Some(indent_columns(&text, indent.tab_size()));
                        break;
                    }
                } else {
                    depth += 1;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let Some(c) = found else {
            return false;
        };
        c
    } else {
        return false;
    };
    let lead = leading_ws(&line);
    if indent_columns(lead, indent.tab_size()) == cols {
        return false;
    }
    d.apply_merged(ChangeSet::new(vec![Change {
        from: start,
        to: start + lead.chars().count(),
        insert: indent_string(cols, indent),
    }]));
    true
}

/// Enter right after a standalone unclosed `\[` inserts an indented body line and closing `\]` (`ED-7`).
pub fn close_display_math(d: &mut Doc, indent: Indent) -> bool {
    let sel = d.selection.main();
    if !sel.is_empty() || d.selection.ranges.len() > 1 || in_verbatim_env(d, sel.head) {
        return false;
    }
    let n = d.line_of(sel.head);
    let start = d.line_start(n);
    let end = d.line_end(n);
    let before = d.slice(start, sel.head);
    let after = d.slice(sel.head, end);
    if before.trim_start() != "\\[" || !after.trim().is_empty() {
        return false;
    }
    // Look ahead up to 40 lines (stopping at the next blank line) for an existing `\]`.
    let limit = d.line_count().min(n + 41);
    for k in n + 1..limit {
        if in_verbatim_env(d, d.line_start(k)) {
            continue;
        }
        let l = d.line(k);
        if l.trim().is_empty() {
            break;
        }
        if let Some(is_open) = display_math_markers(&l).into_iter().next() {
            if !is_open {
                return false;
            }
            // Another `\[` opened before ours closed: ours is unclosed.
            break;
        }
    }
    let line = d.line(n);
    let lead = leading_ws(&line);
    let eol = d.eol;
    let body = format!("{eol}{lead}{}", indent.unit());
    let insert = format!("{body}{eol}{lead}\\]");
    let at = end + body.chars().count();
    d.apply(
        ChangeSet::new(vec![Change::insert(end, insert)]),
        Selection::cursor(at),
        EditKind::Other,
    );
    true
}

/// Enter between `{|}` (not `\{|}`) or `\[|\]` expands into a 3-line indented block (`ED-7`).
pub fn expand_pair_enter(d: &mut Doc, indent: Indent) -> bool {
    let sel = d.selection.main();
    if !sel.is_empty()
        || d.selection.ranges.len() > 1
        || in_comment_before(d, sel.head)
        || in_verbatim_env(d, sel.head)
    {
        return false;
    }
    let pos = sel.head;
    let is_display_pair = pos >= 2
        && pos + 2 <= d.len()
        && d.slice(pos - 2, pos) == "\\["
        && !is_escaped(d, pos - 2)
        && d.slice(pos, pos + 2) == "\\]";
    let is_brace_pair = pos >= 1
        && pos < d.len()
        && d.rope.char(pos - 1) == '{'
        && !is_escaped(d, pos - 1)
        && d.rope.char(pos) == '}';
    if !is_display_pair && !is_brace_pair {
        return false;
    }
    let n = d.line_of(pos);
    let line = d.line(n);
    let lead = leading_ws(&line);
    let eol = d.eol;
    let mid = format!("{eol}{lead}{}", indent.unit());
    let insert = format!("{mid}{eol}{lead}");
    let at = pos + mid.chars().count();
    d.apply(
        ChangeSet::new(vec![Change::insert(pos, insert)]),
        Selection::cursor(at),
        EditKind::Other,
    );
    true
}

/// Parsed `\item` / `\bibitem` line for `style.auto_item` (`ED-7`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemLine<'a> {
    pub lead: &'a str,
    pub cmd: &'static str,
    pub has_content: bool,
}

/// Skips a balanced group (`[...]` or `{...}`) at the start of `chars`, respecting `\` escapes
/// and nested `{...}`/`[...]`. Returns index after closing delimiter, or `None` if unclosed.
fn skip_balanced_arg(chars: &[char], start: usize, open: char, close: char) -> Option<usize> {
    if chars.get(start) != Some(&open) {
        return None;
    }
    let mut i = start + 1;
    let mut depth = 1usize;
    let mut brace_depth = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if open == '[' {
            if c == '{' {
                brace_depth += 1;
            } else if c == '}' {
                brace_depth = brace_depth.saturating_sub(1);
            } else if brace_depth == 0 {
                if c == '[' {
                    depth += 1;
                } else if c == ']' {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
            }
        } else if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// Parses a line starting with `\item` or `\bibitem` using a balanced-bracket scanner
/// (handling nested options like `\item[\cite[p.~4]{knuth}] text`, `ED-7`).
pub(crate) fn parse_item_line(line: &str) -> Option<ItemLine<'_>> {
    let lead = leading_ws(line);
    let rest = &line[lead.len()..];
    let (cmd, after_cmd) = if let Some(r) = rest.strip_prefix("\\bibitem") {
        if r.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        ("\\bibitem", r)
    } else {
        let r = rest.strip_prefix("\\item")?;
        if r.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        ("\\item", r)
    };
    let chars: Vec<char> = after_cmd.chars().collect();
    let mut i = 0;
    while i < chars.len() && matches!(chars[i], ' ' | '\t') {
        i += 1;
    }
    let mut opt_non_empty = false;
    // Optional Beamer overlay `<...>` on `\item`.
    if cmd == "\\item" && chars.get(i) == Some(&'<') {
        let next = skip_balanced_arg(&chars, i, '<', '>')?;
        i = next;
        while i < chars.len() && matches!(chars[i], ' ' | '\t') {
            i += 1;
        }
    }
    // Optional `[...]` argument with balanced brackets/braces.
    if chars.get(i) == Some(&'[') {
        let next = skip_balanced_arg(&chars, i, '[', ']')?;
        let inner: String = chars[i + 1..next - 1].iter().collect();
        if !inner.trim().is_empty() {
            opt_non_empty = true;
        }
        i = next;
        while i < chars.len() && matches!(chars[i], ' ' | '\t') {
            i += 1;
        }
    }
    // Optional `{key}` argument on `\bibitem`.
    if cmd == "\\bibitem" && chars.get(i) == Some(&'{') {
        let next = skip_balanced_arg(&chars, i, '{', '}')?;
        let inner: String = chars[i + 1..next - 1].iter().collect();
        if !inner.trim().is_empty() {
            opt_non_empty = true;
        }
        i = next;
        while i < chars.len() && matches!(chars[i], ' ' | '\t') {
            i += 1;
        }
    }
    let tail: String = chars[i..].iter().collect();
    let has_content = opt_non_empty || !tail.trim().is_empty();
    Some(ItemLine {
        lead,
        cmd,
        has_content,
    })
}

/// Opt-in Enter continuation inside list environments (`style.auto_item`, `ED-7`): fires only at
/// EOL on lines starting with `\item`/`\bibitem`; empty `\item` + Enter clears the line cleanly.
pub fn continue_list_item(d: &mut Doc, _indent: Indent) -> bool {
    let sel = d.selection.main();
    if !sel.is_empty() || d.selection.ranges.len() > 1 {
        return false;
    }
    let n = d.line_of(sel.head);
    let start = d.line_start(n);
    let end = d.line_end(n);
    let Some(env) = super::envs::open_env_at(d, sel.head) else {
        return false;
    };
    if !LIST_ENVS.contains(&env.name.as_str()) {
        return false;
    }
    let line = d.line(n);
    let Some(item) = parse_item_line(&line) else {
        return false;
    };
    let after = d.slice(sel.head, end);
    let after_trimmed = after.trim();
    if !item.has_content {
        // Clear an empty `\item`, `\item[|] ` (description), or `\bibitem{|}` (thebibliography).
        let at_eol_or_empty_slot = after_trimmed.is_empty()
            || (item.cmd == "\\item" && after_trimmed == "]")
            || (item.cmd == "\\bibitem" && after_trimmed == "}");
        if !at_eol_or_empty_slot {
            return false;
        }
        d.apply(
            ChangeSet::new(vec![Change::delete(start, end)]),
            Selection::cursor(start),
            EditKind::Other,
        );
        return true;
    }
    // EOL-only guard: never split an existing item line mid-sentence.
    if !after_trimmed.is_empty() {
        return false;
    }
    let eol = d.eol;
    let lead = item.lead;
    let (insert, caret_offset) = if item.cmd == "\\bibitem" {
        let s = format!("{eol}{lead}\\bibitem{{}}");
        let off = s.chars().count() - 1;
        (s, off)
    } else if matches!(env.name.as_str(), "description" | "compactdesc") {
        let s = format!("{eol}{lead}\\item[] ");
        let off = s.chars().count() - 2;
        (s, off)
    } else {
        let s = format!("{eol}{lead}\\item ");
        let off = s.chars().count();
        (s, off)
    };
    d.apply(
        ChangeSet::new(vec![Change::insert(sel.head, insert)]),
        Selection::cursor(sel.head + caret_offset),
        EditKind::Other,
    );
    true
}

/// Enter: a line break, the new line indented by the environment rules or like the current line.
pub fn insert_newline_and_indent(d: &mut Doc, indent: Indent) {
    let (c, s) = d.change_by_range(|d, r| {
        let line = d.line_of(r.from());
        let text = d.line(line);
        let start = d.line_start(line);
        let after: String = d.slice(r.to(), d.line_end(d.line_of(r.to())));
        let before = d.slice(start, r.from());
        let cols = if before.trim_start() == "\\["
            && after.trim().is_empty()
            && !in_verbatim_env(d, r.from())
        {
            indent_columns(leading_ws(&text), indent.tab_size()) + indent.width()
        } else {
            environment_indent(d, r.from(), &after, indent).unwrap_or_else(|| {
                // An empty line keeps only what is before the cursor.
                indent_columns(
                    if text.trim().is_empty() {
                        &before
                    } else {
                        leading_ws(&text)
                    },
                    indent.tab_size(),
                )
            })
        };
        let ws = indent_string(cols, indent);
        // Trailing blanks before the cursor go (CodeMirror trims the line it leaves).
        let trimmed = before.trim_end_matches([' ', '\t']).chars().count();
        let from = if before.trim().is_empty() {
            r.from()
        } else {
            start + trimmed
        };
        // Blanks after the cursor go too; the new line gets its own indentation.
        let skip = after
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .count();
        let insert = format!("{}{ws}", d.eol);
        let n = insert.chars().count();
        (
            vec![Change {
                from,
                to: r.to() + skip,
                insert,
            }],
            Range::cursor(from + n),
        )
    });
    d.apply(c, s, EditKind::Other);
}

// ── Formatting (editor/shortcuts.ts) ──────────────────────────────────────

/// Wraps each range in `\cmd{…}`, or unwraps it when it already is (Ctrl+B on bold text removes it).
/// Whether every `{` in `s` closes inside it, and no `}` closes something outside (`\{` is text).
fn balanced(s: &str) -> bool {
    let mut depth = 0i32;
    let mut escaped = false;
    for c in s.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

pub fn toggle_wrap(d: &mut Doc, command: &str) {
    let open = format!("\\{command}{{");
    let n = open.chars().count();
    let (c, s) = d.change_by_range(|d, r| {
        let before = d.slice(r.from().saturating_sub(n), r.from());
        let after = d.slice(r.to(), r.to() + 1);
        if before == open && after == "}" && balanced(&d.slice(r.from(), r.to())) {
            return (
                vec![
                    Change::delete(r.from() - n, r.from()),
                    Change::delete(r.to(), r.to() + 1),
                ],
                Range::new(r.anchor - n, r.head - n),
            );
        }
        let text = d.slice(r.from(), r.to());
        let inner: String = text
            .chars()
            .skip(n)
            .take(text.chars().count().saturating_sub(n + 1))
            .collect();
        // `\emph{x} and \emph{y}` starts and ends like one command but isn't one.
        if text.starts_with(&open)
            && text.ends_with('}')
            && text.chars().count() > n
            && balanced(&inner)
        {
            let len = inner.chars().count();
            return (
                vec![Change {
                    from: r.from(),
                    to: r.to(),
                    insert: inner,
                }],
                Range::new(r.from(), r.from() + len),
            );
        }
        let range = if r.is_empty() {
            Range::cursor(r.from() + n)
        } else {
            Range::new(r.from() + n, r.to() + n)
        };
        (
            vec![
                Change::insert(r.from(), open.clone()),
                Change::insert(r.to(), "}"),
            ],
            range,
        )
    });
    d.apply(c, s, EditKind::Other);
}

const HEADINGS: [&str; 6] = [
    "part",
    "chapter",
    "section",
    "subsection",
    "subsubsection",
    "paragraph",
];

/// Moves the heading on the cursor's line one level deeper (1) or higher (-1). False when the line
/// has no heading, so the key does something else.
pub fn shift_heading(d: &mut Doc, delta: isize) -> bool {
    let n = d.line_of(d.selection.main().head);
    let text = d.line(n);
    let ws = leading_ws(&text).chars().count();
    let rest: String = text.chars().skip(ws).collect();
    let Some(after_slash) = rest.strip_prefix('\\') else {
        return false;
    };
    let Some((i, name)) = HEADINGS.iter().enumerate().find(|(_, h)| {
        after_slash.starts_with(**h)
            && after_slash[h.len()..]
                .trim_start_matches('*')
                .starts_with(['[', '{'])
    }) else {
        return false;
    };
    let j = i as isize + delta;
    if j < 0 || j >= HEADINGS.len() as isize {
        return true;
    }
    let from = d.line_start(n) + ws + 1;
    let sel = d.selection.clone();
    let change = Change {
        from,
        to: from + name.len(),
        insert: HEADINGS[j as usize].into(),
    };
    let cs = ChangeSet::new(vec![change]);
    let ranges = sel
        .ranges
        .iter()
        .map(|r| Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
        .collect();
    let s = Selection::normalized(ranges, sel.main);
    d.apply(cs, s, EditKind::Other);
    true
}

// ── Templates ──────────────────────────────────────────────────────────────

/// Inserts a snippet template at the main selection (Editor.svelte insertTemplate): a multi-line
/// block after text starts on a new line; `\t` and two-space levels become the indentation unit;
/// later lines take the current line's indentation; `${}` and `${text}` mark fields and the first
/// one is selected.
/// Returns `(fields, exit)` for the snippet to step through (`ED-5`).
pub fn insert_template(
    d: &mut Doc,
    template: &str,
    indent: Indent,
) -> (Vec<Vec<(usize, usize)>>, Option<usize>) {
    insert_block(d, template, indent, true)
}

/// `insert_template`, or with `fields` off the text as it is (a dialog's block, whose caption may
/// hold a `${`), the cursor after it.
pub fn insert_block(
    d: &mut Doc,
    template: &str,
    indent: Indent,
    fields: bool,
) -> (Vec<Vec<(usize, usize)>>, Option<usize>) {
    let r = d.selection.main();
    let line = d.line_of(r.from());
    let line_text = d.line(line);
    let col = r.from() - d.line_start(line);
    let before: String = line_text.chars().take(col).collect();
    let eol = d.eol;
    let normalized = template.replace("\r\n", "\n");
    let mut prefix = String::new();
    let mut cur_indent = leading_ws(&line_text).to_owned();
    if normalized.contains('\n') && r.is_empty() {
        if before.trim().is_empty() {
            cur_indent = before.clone();
        } else {
            prefix = format!("{eol}{cur_indent}");
        }
    }
    let unit = indent.unit();
    // Two spaces per level in generated blocks, and tabs, become the chosen unit.
    let lines: Vec<String> = normalized
        .split('\n')
        .enumerate()
        .map(|(i, l)| {
            let lead = l.chars().take_while(|c| *c == '\t').count();
            let rest = &l[lead..];
            let spaces = rest.chars().take_while(|c| *c == ' ').count() / 2 * 2;
            let body = &rest[spaces..];
            let levels = lead + spaces / 2;
            let ind = if i == 0 {
                String::new()
            } else {
                cur_indent.clone()
            };
            format!("{ind}{}{body}", unit.repeat(levels))
        })
        .collect();
    let text = lines.join(eol);
    let (out, fields, exit) = if fields {
        let p = super::snippet::parse(&text);
        (p.text, p.fields, p.exit)
    } else {
        (text, Vec::new(), None)
    };
    let at = r.from() + prefix.chars().count();
    let insert = format!("{prefix}{out}");
    let n = insert.chars().count();
    let fields: Vec<Vec<(usize, usize)>> = fields
        .into_iter()
        .map(|f| f.into_iter().map(|(a, b)| (at + a, at + b)).collect())
        .collect();
    let exit = exit.map(|e| at + e);
    let sel = match fields.first() {
        Some(f) => Selection::normalized(f.iter().map(|&(a, b)| Range::new(a, b)).collect(), 0),
        None => Selection::cursor(exit.unwrap_or(r.from() + n)),
    };
    d.apply(
        ChangeSet::new(vec![Change {
            from: r.from(),
            to: r.to(),
            insert,
        }]),
        sel,
        EditKind::Other,
    );
    (fields, exit)
}

// ── Brackets ───────────────────────────────────────────────────────────────

const BRACKETS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];

/// True when the character AT `pos` lies inside a `%` comment (at or after an unescaped `%`).
fn char_in_comment(d: &Doc, pos: usize) -> bool {
    let n = d.line_of(pos);
    let col = pos - d.line_start(n);
    comment_start(&d.line(n)).is_some_and(|c| col >= c)
}

/// The bracket at or before `pos` and its partner, for highlighting and Shift-Mod-\.
/// Counts arbitrary preceding backslash runs and skips `%` comments (`BUG-109`).
pub fn matching_bracket(d: &Doc, pos: usize) -> Option<(usize, usize)> {
    for p in [pos, pos.wrapping_sub(1)] {
        if p >= d.len() {
            continue;
        }
        let c = d.rope.char(p);
        if is_escaped(d, p) || char_in_comment(d, p) {
            continue;
        }
        for &(o, cl) in &BRACKETS {
            if c == o {
                return scan(d, p, o, cl, true).map(|m| (p, m));
            }
            if c == cl {
                return scan(d, p, o, cl, false).map(|m| (p, m));
            }
        }
    }
    None
}

fn scan(d: &Doc, from: usize, open: char, close: char, forward: bool) -> Option<usize> {
    // Like CodeMirror, look at most 10000 characters away, skipping `%` comment tails and
    // arbitrarily escaped delimiters (`\{`, `\\\{`, `BUG-109`).
    let mut depth = 0i32;
    let start_line = d.line_of(from);
    if forward {
        let limit = d.len().min(from + 10_000);
        for n in start_line..d.line_count() {
            let line_start = d.line_start(n);
            if line_start >= limit {
                break;
            }
            let text = d.line(n);
            let chars: Vec<char> = text.chars().collect();
            let code_end = comment_start(&text).unwrap_or(chars.len());
            let col_start = if n == start_line {
                from - line_start
            } else {
                0
            };
            for col in col_start..code_end {
                let p = line_start + col;
                if p >= limit {
                    return None;
                }
                let c = chars[col];
                if (c == open || c == close) && is_escaped_in_chars(&chars, col) {
                    continue;
                }
                if c == open {
                    depth += 1;
                } else if c == close {
                    depth -= 1;
                }
                if depth == 0 {
                    return Some(p);
                }
            }
        }
    } else {
        let min_pos = from.saturating_sub(10_000);
        for n in (0..=start_line).rev() {
            let line_start = d.line_start(n);
            let text = d.line(n);
            let chars: Vec<char> = text.chars().collect();
            let code_end = comment_start(&text).unwrap_or(chars.len());
            let col_end = if n == start_line {
                (from - line_start + 1).min(code_end)
            } else {
                code_end
            };
            for col in (0..col_end).rev() {
                let p = line_start + col;
                if p < min_pos {
                    return None;
                }
                let c = chars[col];
                if (c == open || c == close) && is_escaped_in_chars(&chars, col) {
                    continue;
                }
                if c == close {
                    depth += 1;
                } else if c == open {
                    depth -= 1;
                }
                if depth == 0 {
                    return Some(p);
                }
            }
            if line_start <= min_pos {
                break;
            }
        }
    }
    None
}

pub fn cursor_matching_bracket(d: &mut Doc, extend: bool) -> bool {
    let mut matched = false;
    move_ranges(d, extend, |d, r| match matching_bracket(d, r.head) {
        Some((_, m)) => {
            matched = true;
            m
        }
        None => r.head,
    });
    matched
}

/// insertCitation: the keys go into a `\cite{…}` still open before the cursor, after a comma;
/// otherwise a new `\cite{keys}`.
pub fn insert_citation(d: &mut Doc, keys: &[String]) {
    static OPEN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\\\w*cite\w*\*?(?:\[[^\]]*\])*\{([^}]*)$").unwrap()
    });
    if keys.is_empty() {
        return;
    }
    let pos = d.selection.main().head;
    let n = d.line_of(pos);
    let before = d.slice(d.line_start(n), pos);
    let insert = match OPEN.captures(&before) {
        Some(c) => {
            let inside = &c[1];
            let comma = if inside.is_empty() || inside.trim_end().ends_with(',') {
                ""
            } else {
                ","
            };
            format!("{comma}{}", keys.join(","))
        }
        None => format!("\\cite{{{}}}", keys.join(",")),
    };
    let end = pos + insert.chars().count();
    d.apply(
        ChangeSet::new(vec![Change::insert(pos, insert)]),
        Selection::cursor(end),
        EditKind::Other,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str, at: usize) -> Doc {
        let mut d = Doc::new(text);
        d.selection = Selection::cursor(at);
        d
    }

    /// The pre-`E-32` algorithm, as the reference the one-pass version must agree with.
    fn slow_backspace_keep(before: &str, indent: Indent) -> usize {
        let cols = indent_columns(before, indent.tab_size());
        let target = (cols - 1) / indent.width() * indent.width();
        let chars: Vec<char> = before.chars().collect();
        let mut keep = chars.len();
        while keep > 0
            && indent_columns(
                &chars[..keep - 1].iter().collect::<String>(),
                indent.tab_size(),
            ) >= target
        {
            keep -= 1;
            if indent_columns(&chars[..keep].iter().collect::<String>(), indent.tab_size())
                <= target
            {
                break;
            }
        }
        keep
    }

    #[test]
    fn backspace_keep_matches_the_quadratic_walk() {
        for indent in [
            Indent::Spaces(2),
            Indent::Spaces(4),
            Indent::Spaces(8),
            Indent::Tab,
        ] {
            for len in 1..=6 {
                for bits in 0..(1u32 << len) {
                    let before: String = (0..len)
                        .map(|i| if bits & (1 << i) == 0 { ' ' } else { '\t' })
                        .collect();
                    assert_eq!(
                        backspace_keep(&before, indent),
                        slow_backspace_keep(&before, indent),
                        "{before:?} with indent width {}",
                        indent.width()
                    );
                }
            }
        }
    }

    /// Between a CRLF's \r and \n the cursor is past the line's text, which once panicked.
    #[test]
    fn word_moves_from_inside_a_crlf_dont_panic() {
        let d = doc("ab cd\r\nef\r\n", 6);
        let _ = by_group(&d, 6, false);
        let _ = by_group(&d, 6, true);
        let _ = word_at(&d, 6);
        // Enter there too: the rest of the line came out backwards.
        let mut d = doc("ab cd\r\nef\r\n", 6);
        insert_newline_and_indent(&mut d, Indent::Spaces(2));
        assert!(d.text().starts_with("ab cd"), "{:?}", d.text());
    }

    /// Two cursors deleting over the same text once removed it twice and ended the app.
    #[test]
    fn cursors_whose_deletions_overlap_delete_once() {
        let cursors = |text: &str, at: &[usize]| {
            let mut d = Doc::new(text);
            d.selection = Selection::normalized(at.iter().map(|&a| Range::cursor(a)).collect(), 0);
            d
        };
        let mut d = cursors("hello world", &[2, 4]);
        delete_group_backward(&mut d);
        assert_eq!(d.text(), "o world");
        let mut d = cursors("hello world", &[1, 3]);
        delete_group_forward(&mut d);
        assert_eq!(d.text(), "h world");
        // Backspace at `(|)|`: the pair's delete and the plain one overlap.
        let mut d = cursors("()", &[1, 2]);
        delete_char_backward(&mut d, Indent::Spaces(2), true);
        assert!(d.text().len() <= 1, "{}", d.text());
        assert!(d.selection.ranges.iter().all(|r| r.head <= d.len()));
        d.undo();
        assert_eq!(d.text(), "()");
    }

    #[test]
    fn citations_join_an_open_cite() {
        let keys = ["a".to_owned(), "b".to_owned()];
        for (text, want) in [
            ("See ", "See \\cite{a,b}"),
            ("See \\cite{x", "See \\cite{x,a,b"),
            ("See \\citep[p.~3]{", "See \\citep[p.~3]{a,b"),
            ("\\parencite{x, ", "\\parencite{x, a,b"),
            ("\\cite{x} and ", "\\cite{x} and \\cite{a,b}"),
        ] {
            let mut d = doc(text, text.chars().count());
            insert_citation(&mut d, &keys);
            assert_eq!(d.text(), want);
            assert_eq!(d.selection.main().head, d.len());
        }
    }

    #[test]
    fn wraps_lines_in_an_environment() {
        let mut d = doc("  a\n  b\n\nc", 3);
        d.selection = Selection::single(Range::new(3, 6));
        wrap_in_environment(&mut d, "center", Indent::Spaces(2));
        assert_eq!(
            d.text(),
            "  \\begin{center}\n    a\n    b\n  \\end{center}\n\nc"
        );
        assert_eq!(d.selection.main().head, 2 + "\\begin{center}".len());
        // A selection ending at the start of a line leaves that line out.
        let mut d = doc("a\nb\nc", 0);
        d.selection = Selection::single(Range::new(0, 4));
        wrap_in_environment(&mut d, "center", Indent::Spaces(2));
        assert_eq!(d.text(), "\\begin{center}\n  a\n  b\n\\end{center}\nc");
    }

    #[test]
    fn reindent_follows_the_environments() {
        let mut d = doc(
            "\\begin{itemize}\n\\item a\n      \\begin{enumerate}\n\\item b\n\n   \n\\end{enumerate}\n  \\end{itemize}\n\\begin{document}\n  text\n\\end{document}",
            0,
        );
        assert!(reindent_lines(&mut d, Indent::Spaces(2)));
        assert_eq!(
            d.text(),
            "\\begin{itemize}\n  \\item a\n  \\begin{enumerate}\n    \\item b\n\n\n  \\end{enumerate}\n\\end{itemize}\n\\begin{document}\n  text\n\\end{document}"
        );
        assert!(
            !reindent_lines(&mut d, Indent::Spaces(2)),
            "already in shape"
        );
    }

    #[test]
    fn typing_end_lines_it_up_with_its_begin() {
        let mut d = Doc::new("    \\begin{itemize}\n        \\item a\n        \\end{itemize}");
        let end = d.len();
        d.selection = Selection::cursor(end);
        assert!(indent_on_input(&mut d, Indent::Spaces(4)));
        assert_eq!(d.line(2), "    \\end{itemize}");
        assert_eq!(d.selection.main().head, d.len());
        assert!(
            !indent_on_input(&mut d, Indent::Spaces(4)),
            "already lined up"
        );
    }

    #[test]
    fn typing_endhead_or_endgroup_is_not_an_end() {
        for word in ["\\endhead", "\\endfirsthead", "\\endgroup", "\\endinput"] {
            let text = format!("\\begin{{longtable}}{{ll}}\n  a & b \\\\\n  {word}");
            let mut d = Doc::new(&text);
            d.selection = Selection::cursor(d.len());
            assert!(!indent_on_input(&mut d, Indent::Spaces(2)), "{word}");
            assert_eq!(d.text(), text, "{word}");
        }
    }

    #[test]
    fn groups_move_over_words_and_punctuation() {
        let mut d = doc("\\section{Intro text}", 0);
        group_right(&mut d, false);
        assert_eq!(d.selection.main().head, 1);
        group_right(&mut d, false);
        assert_eq!(d.selection.main().head, 8);
        group_right(&mut d, false);
        group_right(&mut d, false);
        assert_eq!(d.selection.main().head, 14);
        group_left(&mut d, false);
        assert_eq!(d.selection.main().head, 9);
    }

    #[test]
    fn home_toggles_between_indentation_and_line_start() {
        let mut d = doc("    \\item x", 8);
        line_boundary_backward(&mut d, false);
        assert_eq!(d.selection.main().head, 4);
        line_boundary_backward(&mut d, false);
        assert_eq!(d.selection.main().head, 0);
        line_boundary_backward(&mut d, false);
        assert_eq!(d.selection.main().head, 4);
    }

    #[test]
    fn backspace_in_indentation_goes_back_a_level() {
        let mut d = doc("      x", 6);
        delete_char_backward(&mut d, Indent::Spaces(4), true);
        assert_eq!(d.text(), "    x");
        delete_char_backward(&mut d, Indent::Spaces(4), true);
        assert_eq!(d.text(), "x");
    }

    #[test]
    fn brackets_close_and_step_over_and_delete_in_pairs() {
        let mut d = doc("", 0);
        assert!(close_brackets_input(&mut d, '{'));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("{}", 1));
        insert_text(&mut d, "a");
        assert!(close_brackets_input(&mut d, '}'));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("{a}", 3));
        let mut d = doc("()", 1);
        delete_char_backward(&mut d, Indent::Spaces(4), true);
        assert_eq!(d.text(), "");
        // Before a word, only the opening bracket.
        let mut d = doc("word", 0);
        close_brackets_input(&mut d, '(');
        assert_eq!(d.text(), "(word");
    }

    #[test]
    fn enter_keeps_indentation_and_indents_inside_environments() {
        let mut d = doc("\\begin{itemize}\n  \\item a", 25);
        insert_newline_and_indent(&mut d, Indent::Spaces(2));
        assert_eq!(d.text(), "\\begin{itemize}\n  \\item a\n  ");
        // Directly in document the line keeps its own.
        let mut d = doc("\\begin{document}\nText", 21);
        insert_newline_and_indent(&mut d, Indent::Spaces(4));
        assert_eq!(d.text(), "\\begin{document}\nText\n");
        // \end lines up with its \begin.
        let mut d = doc("  \\begin{figure}\n      \\end{figure}", 23);
        insert_newline_and_indent(&mut d, Indent::Spaces(4));
        assert_eq!(d.text(), "  \\begin{figure}\n      \n  \\end{figure}");
    }

    #[test]
    fn lines_move_copy_and_delete() {
        let mut d = doc("a\nb\nc", 2);
        assert!(move_lines(&mut d, true));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("a\nc\nb", 4));
        assert!(!move_lines(&mut d, true));
        copy_lines(&mut d, true);
        assert_eq!(
            (d.text().as_str(), d.selection.main().head),
            ("a\nc\nb\nb", 6)
        );
        delete_line(&mut d);
        assert_eq!(d.text(), "a\nc\nb");
    }

    #[test]
    fn indent_and_comment_toggle() {
        let mut d = doc("a\nb", 0);
        d.selection = Selection::single(Range::new(0, 3));
        indent_more(&mut d, Indent::Spaces(2));
        assert_eq!(d.text(), "  a\n  b");
        indent_less(&mut d, Indent::Spaces(2));
        assert_eq!(d.text(), "a\nb");
        toggle_comment(&mut d);
        assert_eq!(d.text(), "% a\n% b");
        toggle_comment(&mut d);
        assert_eq!(d.text(), "a\nb");
    }

    #[test]
    fn next_occurrence_adds_ranges() {
        let mut d = doc("foo bar foo foo", 1);
        assert!(select_next_occurrence(&mut d));
        assert_eq!(d.selection.main(), Range::new(0, 3));
        assert!(select_next_occurrence(&mut d));
        assert!(select_next_occurrence(&mut d));
        assert_eq!(d.selection.ranges.len(), 3);
        assert!(!select_next_occurrence(&mut d));
        insert_text(&mut d, "x");
        assert_eq!(d.text(), "x bar x x");
    }

    #[test]
    fn crlf_files_keep_their_line_breaks() {
        let mut d = doc("a\r\nb\r\nc", 0);
        assert!(move_lines(&mut d, true));
        assert_eq!(d.text(), "b\r\na\r\nc");
        let mut d = doc("a\r\nb", 0);
        copy_lines(&mut d, true);
        assert_eq!(d.text(), "a\r\na\r\nb");
        let mut d = doc("a\r\nb", 1);
        insert_newline_and_indent(&mut d, Indent::Spaces(2));
        assert_eq!(d.text(), "a\r\n\r\nb");
        let mut d = doc("a\r\n", 3);
        paste(&mut d, "x\ny");
        assert_eq!(d.text(), "a\r\nx\r\ny");
    }

    #[test]
    fn next_occurrence_wraps_past_selected_ones() {
        // From the last foo: the first, then the middle one.
        let mut d = doc("foo bar foo foo", 13);
        assert!(select_next_occurrence(&mut d));
        assert_eq!(d.selection.main(), Range::new(12, 15));
        // The wrap picks the first occurrence from the top, not the last before the primary.
        assert!(select_next_occurrence(&mut d));
        assert_eq!(d.selection.main(), Range::new(0, 3));
        assert!(select_next_occurrence(&mut d));
        assert_eq!(d.selection.main(), Range::new(8, 11));
        assert_eq!(d.selection.ranges.len(), 3);
        assert!(!select_next_occurrence(&mut d));
    }

    #[test]
    fn bold_toggles_and_headings_shift() {
        let mut d = doc("word", 0);
        d.selection = Selection::single(Range::new(0, 4));
        toggle_wrap(&mut d, "textbf");
        assert_eq!(d.text(), "\\textbf{word}");
        assert_eq!(
            d.slice(d.selection.main().from(), d.selection.main().to()),
            "word"
        );
        toggle_wrap(&mut d, "textbf");
        assert_eq!(d.text(), "word");
        // Two commands selected together are not one to take apart.
        let mut d = doc("\\emph{x} and \\emph{y}", 0);
        d.selection = Selection::single(Range::new(0, 20));
        toggle_wrap(&mut d, "emph");
        assert_eq!(d.text(), "\\emph{\\emph{x} and \\emph{y}}");
        let mut d = doc("  \\section{Intro}", 5);
        assert!(shift_heading(&mut d, 1));
        assert_eq!(d.text(), "  \\subsection{Intro}");
        assert!(shift_heading(&mut d, -1));
        assert!(shift_heading(&mut d, -1));
        assert_eq!(d.text(), "  \\chapter{Intro}");
        let mut d = doc("plain", 0);
        assert!(!shift_heading(&mut d, 1));
    }

    #[test]
    fn templates_indent_and_select_their_first_field() {
        let mut d = doc("Some text", 9);
        insert_template(
            &mut d,
            "\\begin{itemize}\n\t\\item ${}\n\\end{itemize}",
            Indent::Spaces(2),
        );
        assert_eq!(
            d.text(),
            "Some text\n\\begin{itemize}\n  \\item \n\\end{itemize}"
        );
        assert_eq!(d.selection.main(), Range::cursor(34));
        let mut d = doc("    ", 4);
        insert_template(&mut d, "\\href{${https://}}{${}}", Indent::Spaces(4));
        assert_eq!(d.text(), "    \\href{https://}{}");
        assert_eq!(
            d.slice(d.selection.main().from(), d.selection.main().to()),
            "https://"
        );
    }

    #[test]
    fn brackets_match_across_nesting() {
        let d = doc("\\frac{a}{\\sqrt{b}}", 8);
        assert_eq!(matching_bracket(&d, 8), Some((8, 17)));
        assert_eq!(matching_bracket(&d, 18), Some((17, 8)));
        // Escaped braces are text: {\{x\}} pairs its outer braces.
        let d = doc("{\\{x\\}}", 0);
        assert_eq!(matching_bracket(&d, 0), Some((0, 6)));
        assert_eq!(matching_bracket(&d, 2), None);
        // BUG-109: odd vs even backslash runs (`\\\{` is escaped; `\\{` is unescaped) and `%` comments.
        let d = doc("{\\\\\\{x}", 0);
        assert_eq!(matching_bracket(&d, 0), Some((0, 6)));
        assert_eq!(matching_bracket(&d, 4), None);
        let d = doc("(\n% )\n)", 0);
        assert_eq!(matching_bracket(&d, 0), Some((0, 6)));
        let d = doc("(\n% (\n)", 6);
        assert_eq!(matching_bracket(&d, 6), Some((6, 0)));
        assert_eq!(matching_bracket(&d, 4), None);
    }

    #[test]
    fn toggle_comment_preserves_mixed_tabs_and_spaces() {
        // BUG-123: mixed `\t` and spaces must not split indentation.
        let mut d = doc("\tfoo\n  bar", 0);
        d.selection = Selection::single(Range::new(0, d.len()));
        toggle_comment(&mut d);
        assert_eq!(d.text(), "% \tfoo\n%   bar");
        toggle_comment(&mut d);
        assert_eq!(d.text(), "\tfoo\n  bar");

        // Shared leading spaces still indent the `% ` marker cleanly.
        let mut d = doc("  foo\n    bar", 0);
        d.selection = Selection::single(Range::new(0, d.len()));
        toggle_comment(&mut d);
        assert_eq!(d.text(), "  % foo\n  %   bar");
        toggle_comment(&mut d);
        assert_eq!(d.text(), "  foo\n    bar");
    }

    #[test]
    fn reindent_and_env_indent_skip_verbatim_and_escaped_begin() {
        // BUG-108 / ED-6: `\begin{foo}` inside verbatim or after `\\` must not affect indentation.
        let mut d = doc(
            "\\begin{verbatim}\n\\begin{foo}\n\\end{verbatim}\nplain\n",
            0,
        );
        assert!(!reindent_lines(&mut d, Indent::Spaces(2)));
        assert_eq!(
            environment_indent(&d, d.line_start(3), "plain", Indent::Spaces(2)),
            None
        );

        // Every environment the project scanner treats as verbatim is left alone too.
        for env in ["alltt", "filecontents*", "Verbatim*", "comment*"] {
            let mut d = doc(
                &format!("\\begin{{{env}}}\n\\begin{{foo}}\nx\n\\end{{{env}}}\n"),
                0,
            );
            assert!(!reindent_lines(&mut d, Indent::Spaces(2)), "{env}");
        }

        let d2 = doc("a \\\\begin{foo}\nbar", 15);
        assert_eq!(environment_indent(&d2, 15, "bar", Indent::Spaces(2)), None);
    }

    #[test]
    fn latex_auto_close_handles_escapes_dollar_promotion_comments_and_delete_pair() {
        // ED-8: escaped `\$` inserts literal `$`, while `\\$` (even backslashes) opens math.
        let mut d = doc("\\", 1);
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!(d.text(), "\\$");
        let mut d = doc("\\\\", 2);
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!(d.text(), "\\\\$$");
        assert_eq!(d.selection.main().head, 3);

        // Escaped `\(`, `\[`, `\{` insert `\(\)`, `\[\]`, `\{\}`.
        for (ch, want) in [('(', "\\(\\)"), ('[', "\\[\\]"), ('{', "\\{\\}")] {
            let mut d = doc("\\", 1);
            assert!(close_brackets_input(&mut d, ch));
            assert_eq!(d.text(), want);
            assert_eq!(d.selection.main().head, 2);
            // Backspace deletes all 4 chars in one step.
            delete_char_backward(&mut d, Indent::Spaces(2), true);
            assert_eq!(d.text(), "");
            assert_eq!(d.selection.main().head, 0);
        }

        // `$` promotion: `$|$` -> `$$|$$`, Backspace deletes all 4 `$`, and `$$|$$` + `$` steps over.
        let mut d = doc("", 0);
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("$$", 1));
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("$$$$", 2));
        let mut d_step = doc("$$$$", 2);
        assert!(close_brackets_input(&mut d_step, '$'));
        assert_eq!(
            (d_step.text().as_str(), d_step.selection.main().head),
            ("$$$$", 3)
        );
        delete_char_backward(&mut d, Indent::Spaces(2), true);
        assert_eq!((d.text().as_str(), d.selection.main().head), ("", 0));

        // EOF bounds safety in `delete_pair` (`r.head + 2 > d.len()`).
        let mut d = doc("\\(", 2);
        delete_char_backward(&mut d, Indent::Spaces(2), true);
        assert_eq!(d.text(), "\\");
        let mut d = doc("a\\(x", 3);
        delete_char_backward(&mut d, Indent::Spaces(2), true);
        assert_eq!(d.text(), "a\\x");

        // Per-range comment guard in multi-cursor mode: code cursor auto-closes, comment cursor doesn't.
        let mut d = Doc::new("code \n% cmt ");
        d.selection = Selection::normalized(vec![Range::cursor(5), Range::cursor(12)], 0);
        assert!(close_brackets_input(&mut d, '('));
        assert_eq!(d.text(), "code ()\n% cmt (");
        assert_eq!(
            d.selection.ranges,
            vec![Range::cursor(6), Range::cursor(15)]
        );
        // Step-over is also skipped inside comments.
        let mut d = doc("% (foo)", 6);
        assert!(!close_brackets_input(&mut d, ')'));

        // ED-8 regression: end-to-end typing `$$x$$` steps over both closing `$` cleanly.
        let mut d = doc("", 0);
        assert!(close_brackets_input(&mut d, '$'));
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("$$$$", 2));
        insert_text(&mut d, "x");
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("$$x$$", 4));
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("$$x$$", 5));

        // Multi-line `$$\nx\n$$`: stepping over both closing `$` must not promote.
        let mut d = doc("", 0);
        assert!(close_brackets_input(&mut d, '$'));
        assert!(close_brackets_input(&mut d, '$'));
        insert_text(&mut d, "\nx\n");
        assert_eq!(
            (d.text().as_str(), d.selection.main().head),
            ("$$\nx\n$$", 5)
        );
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!(
            (d.text().as_str(), d.selection.main().head),
            ("$$\nx\n$$", 6)
        );
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!(
            (d.text().as_str(), d.selection.main().head),
            ("$$\nx\n$$", 7)
        );

        // Adjacent inline math `$a$|$b$`: typing `$` steps over instead of promoting to `$$$$`.
        let mut d = doc("$a$$b$", 3);
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!((d.text().as_str(), d.selection.main().head), ("$a$$b$", 4));

        // Fresh empty `$|$` outside math (`Hello $|$`, `$a$ $|$`) still promotes to `$$|$$`.
        let mut d = doc("Hello $$", 7);
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!(
            (d.text().as_str(), d.selection.main().head),
            ("Hello $$$$", 8)
        );
        let mut d = doc("$a$ $$", 5);
        assert!(close_brackets_input(&mut d, '$'));
        assert_eq!(
            (d.text().as_str(), d.selection.main().head),
            ("$a$ $$$$", 6)
        );
    }

    #[test]
    fn smart_enter_expands_pairs_closes_and_dedents_display_math_and_continues_items() {
        // ED-7: `{|}` expands, `\{|}` does NOT, `\[|\]` expands.
        let mut d = doc("  \\cmd{}", 7);
        assert!(expand_pair_enter(&mut d, Indent::Spaces(2)));
        assert_eq!(d.text(), "  \\cmd{\n    \n  }");
        assert_eq!(d.selection.main().head, 12);

        let mut d = doc("  \\{\\}", 4);
        assert!(!expand_pair_enter(&mut d, Indent::Spaces(2)));

        let mut d = doc("  \\[\\]", 4);
        assert!(expand_pair_enter(&mut d, Indent::Spaces(2)));
        assert_eq!(d.text(), "  \\[\n    \n  \\]");
        assert_eq!(d.selection.main().head, 9);

        // Standalone `\[` + Enter auto-closes unless already closed before next blank line.
        let mut d = doc("  \\[", 4);
        assert!(close_display_math(&mut d, Indent::Spaces(2)));
        assert_eq!(d.text(), "  \\[\n    \n  \\]");
        let mut d = doc("  \\[\n    x\n  \\]", 4);
        assert!(!close_display_math(&mut d, Indent::Spaces(2)));
        let mut d = doc("  \\[\n\n  \\]", 4);
        assert!(close_display_math(&mut d, Indent::Spaces(2)));
        // Another `\[` opening on a following line stops the scan so our unclosed `\[` closes.
        let mut d = doc("  \\[\n  \\[\n    x\n  \\]", 4);
        assert!(close_display_math(&mut d, Indent::Spaces(2)));
        assert_eq!(d.text(), "  \\[\n    \n  \\]\n  \\[\n    x\n  \\]");

        // Typing `\]` auto-dedents to match opening `\[`.
        let mut d = doc("  \\[\n    x = 1\n    \\]", 21);
        assert!(indent_on_input(&mut d, Indent::Spaces(2)));
        assert_eq!(d.line(2), "  \\]");

        // Balanced-bracket `parse_item_line` and `continue_list_item`.
        assert_eq!(
            parse_item_line("  \\item[\\cite[p.~4]{knuth}] text"),
            Some(ItemLine {
                lead: "  ",
                cmd: "\\item",
                has_content: true,
            })
        );
        assert_eq!(
            parse_item_line("  \\item[{]}] "),
            Some(ItemLine {
                lead: "  ",
                cmd: "\\item",
                has_content: true,
            })
        );
        assert_eq!(
            parse_item_line("  \\item "),
            Some(ItemLine {
                lead: "  ",
                cmd: "\\item",
                has_content: false,
            })
        );
        assert_eq!(parse_item_line("  \\itemize"), None);

        // Continue `\item` at EOL inside `itemize`, reject mid-line, and clear empty `\item`.
        let src = "\\begin{itemize}\n  \\item[\\cite[p.~4]{knuth}] text\n\\end{itemize}";
        let eol_pos = "\\begin{itemize}\n  \\item[\\cite[p.~4]{knuth}] text".len();
        let mut d = doc(src, eol_pos - 2); // mid-line -> EOL guard rejects
        assert!(!continue_list_item(&mut d, Indent::Spaces(2)));

        let mut d = doc(src, eol_pos);
        assert!(continue_list_item(&mut d, Indent::Spaces(2)));
        assert_eq!(
            d.text(),
            "\\begin{itemize}\n  \\item[\\cite[p.~4]{knuth}] text\n  \\item \n\\end{itemize}"
        );
        // Second Enter on the now-empty `\item ` clears it cleanly.
        assert!(continue_list_item(&mut d, Indent::Spaces(2)));
        assert_eq!(
            d.text(),
            "\\begin{itemize}\n  \\item[\\cite[p.~4]{knuth}] text\n\n\\end{itemize}"
        );

        // `description` double-Enter: inserts `\item[|] ` then clears it cleanly on second Enter.
        let desc = "\\begin{description}\n  \\item[Term] def\n\\end{description}";
        let desc_eol = "\\begin{description}\n  \\item[Term] def".len();
        let mut d = doc(desc, desc_eol);
        assert!(continue_list_item(&mut d, Indent::Spaces(2)));
        assert_eq!(
            d.text(),
            "\\begin{description}\n  \\item[Term] def\n  \\item[] \n\\end{description}"
        );
        assert!(continue_list_item(&mut d, Indent::Spaces(2)));
        assert_eq!(
            d.text(),
            "\\begin{description}\n  \\item[Term] def\n\n\\end{description}"
        );

        // `thebibliography` double-Enter: inserts `\bibitem{|}` then clears it cleanly on second Enter.
        let bib = "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n\\end{thebibliography}";
        let bib_eol = "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook".len();
        let mut d = doc(bib, bib_eol);
        assert!(continue_list_item(&mut d, Indent::Spaces(2)));
        assert_eq!(
            d.text(),
            "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n  \\bibitem{}\n\\end{thebibliography}"
        );
        assert!(continue_list_item(&mut d, Indent::Spaces(2)));
        assert_eq!(
            d.text(),
            "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n\n\\end{thebibliography}"
        );

        // Cursor inside `{|}` of a non-empty `\item` line must NOT be hijacked by `continue_list_item`.
        let non_empty = "\\begin{itemize}\n  \\item \\textbf{}\n\\end{itemize}";
        let inside_brace = "\\begin{itemize}\n  \\item \\textbf{".len();
        let mut d = doc(non_empty, inside_brace);
        assert!(!continue_list_item(&mut d, Indent::Spaces(2)));
        assert!(expand_pair_enter(&mut d, Indent::Spaces(2)));

        // Typing spaces BEFORE `\]` must not snap it back via `indent_on_input`.
        let mut d = doc("  \\[\n    x = 1\n    \\]", 15); // cursor at col 0 of line 2
        assert!(!indent_on_input(&mut d, Indent::Spaces(2)));

        // ED-7: standalone `\[` Enter indents outside verbatim, but NOT inside verbatim.
        let mut d = doc("  \\[", 4);
        insert_newline_and_indent(&mut d, Indent::Spaces(2));
        assert_eq!(d.text(), "  \\[\n    ");
        let verb = "\\begin{verbatim}\n  \\[\n\\end{verbatim}";
        let pos = "\\begin{verbatim}\n  \\[".len();
        let mut d = doc(verb, pos);
        insert_newline_and_indent(&mut d, Indent::Spaces(2));
        assert_eq!(d.text(), "\\begin{verbatim}\n  \\[\n  \n\\end{verbatim}");

        // `delete_pair` boundary offsets: 0, 1, len-1, len never panic.
        for (src, at) in [
            ("", 0),
            ("(", 1),
            ("()", 0),
            ("()", 2),
            ("\\(", 1),
            ("\\(", 2),
        ] {
            let mut d = doc(src, at);
            delete_char_backward(&mut d, Indent::Spaces(2), true);
        }
    }
}
