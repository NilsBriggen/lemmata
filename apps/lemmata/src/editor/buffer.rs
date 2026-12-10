//! An open file's text, selections and undo history: what CodeMirror's EditorState held.
//!
//! Positions are char offsets into the rope. A selection is one or more ranges (anchor, head); every
//! edit is a set of non-overlapping changes in the coordinates of the text before it, so it can be
//! inverted for undo and positions can be mapped across it.

use ropey::Rope;
use std::cell::Cell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub anchor: usize,
    pub head: usize,
}

impl Range {
    pub fn cursor(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }
    pub fn from(&self) -> usize {
        self.anchor.min(self.head)
    }
    pub fn to(&self) -> usize {
        self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// One or more ranges, sorted and not overlapping; `main` is the one that scrolls into view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub ranges: Vec<Range>,
    pub main: usize,
}

impl Selection {
    pub fn single(r: Range) -> Self {
        Self {
            ranges: vec![r],
            main: 0,
        }
    }
    pub fn cursor(at: usize) -> Self {
        Self::single(Range::cursor(at))
    }
    pub fn main(&self) -> Range {
        self.ranges[self.main]
    }

    /// Sorts the ranges and merges the ones that touch or overlap, as CodeMirror's EditorSelection.create.
    pub fn normalized(ranges: Vec<Range>, main: usize) -> Self {
        if ranges.is_empty() {
            return Self::cursor(0);
        }
        let main_range = ranges[main.min(ranges.len() - 1)];
        let mut sorted = ranges;
        sorted.sort_by_key(|r| (r.from(), r.to()));
        let mut out: Vec<Range> = Vec::with_capacity(sorted.len());
        for r in sorted {
            if let Some(last) = out.last_mut()
                && (r.from() < last.to()
                    || (r.from() == last.to() && (r.is_empty() || last.is_empty())))
            {
                // Merged ranges keep the direction of the later one.
                let (from, to) = (last.from(), last.to().max(r.to()));
                *last = if r.head < r.anchor {
                    Range::new(to, from)
                } else {
                    Range::new(from, to)
                };
                continue;
            }
            out.push(r);
        }
        let main = out
            .iter()
            .position(|r| r.from() <= main_range.from() && main_range.to() <= r.to())
            .unwrap_or(0);
        Self { ranges: out, main }
    }
}

/// Replace `from..to` (in the text before the edit) with `insert`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub from: usize,
    pub to: usize,
    pub insert: String,
}

impl Change {
    pub fn insert(at: usize, text: impl Into<String>) -> Self {
        Self {
            from: at,
            to: at,
            insert: text.into(),
        }
    }
    pub fn delete(from: usize, to: usize) -> Self {
        Self {
            from,
            to,
            insert: String::new(),
        }
    }
    fn delta(&self) -> isize {
        self.insert.chars().count() as isize - (self.to - self.from) as isize
    }
}

/// Changes sorted by position, not overlapping, all in the coordinates of the text before them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet(pub Vec<Change>);

impl ChangeSet {
    pub fn new(mut changes: Vec<Change>) -> Self {
        changes.retain(|c| c.from != c.to || !c.insert.is_empty());
        changes.sort_by_key(|c| (c.from, c.to));
        // Two cursors in one word deleting to its start (Ctrl+Backspace) make changes that
        // overlap; applied as they are, the second removes text that is already gone. One
        // change covers both.
        let mut merged: Vec<Change> = Vec::with_capacity(changes.len());
        for c in changes {
            match merged.last_mut() {
                Some(prev)
                    if c.from < prev.to
                        || (c.from == prev.to && prev.from == prev.to && c.from == c.to) =>
                {
                    prev.to = prev.to.max(c.to);
                    prev.insert.push_str(&c.insert);
                }
                _ => merged.push(c),
            }
        }
        Self(merged)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Bytes of inserted text held by the changes: what a journal entry can pin in memory.
    pub fn text_bytes(&self) -> usize {
        self.0.iter().map(|c| c.insert.len()).sum()
    }

    /// Where `pos` ends up. Inside a replaced range it goes to the range's start (`assoc < 0`) or
    /// past the inserted text (`assoc > 0`); at an insertion point, likewise.
    pub fn map(&self, pos: usize, assoc: i8) -> usize {
        let mut shift: isize = 0;
        for c in &self.0 {
            let start = (c.from as isize + shift) as usize;
            let inserted = c.insert.chars().count();
            if c.from == c.to {
                if pos < c.from || (pos == c.from && assoc < 0) {
                    break;
                }
                if pos == c.from {
                    return start + inserted;
                }
            } else {
                if pos <= c.from {
                    break;
                }
                if pos < c.to {
                    return if assoc < 0 { start } else { start + inserted };
                }
            }
            shift += c.delta();
        }
        (pos as isize + shift) as usize
    }

    /// Applies the changes, returning the set that undoes them.
    fn apply(&self, rope: &mut Rope) -> ChangeSet {
        let mut inverse = Vec::with_capacity(self.0.len());
        let mut shift: isize = 0;
        for c in &self.0 {
            let removed: String = rope.slice(c.from..c.to).to_string();
            let from = (c.from as isize + shift) as usize;
            inverse.push(Change {
                from,
                to: from + c.insert.chars().count(),
                insert: removed,
            });
            shift += c.delta();
        }
        // Back to front, so earlier positions stay valid.
        for c in self.0.iter().rev() {
            rope.remove(c.from..c.to);
            rope.insert(c.from, &c.insert);
        }
        ChangeSet(inverse)
    }
}

/// What kind of edit a change was, for grouping undo steps like CodeMirror's history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    /// Typing: consecutive ones merge into one undo step.
    Input,
    /// Deleting with Backspace/Delete: also merge.
    Delete,
    /// Everything else is its own step.
    Other,
}

struct Step {
    /// Applied in reverse order to undo; each undoes the matching entry in `redos` (`BUG-121`).
    inverses: Vec<ChangeSet>,
    redos: Vec<ChangeSet>,
    before: Selection,
    after: Selection,
}

/// CodeMirror's `newGroupDelay`.
const GROUP_DELAY: Duration = Duration::from_millis(500);

/// Maximum undo steps kept per document (`BUG-121`).
pub const MAX_UNDO: usize = 1000;

/// Maximum bytes of inverse/redo text kept on the undo stack (`E-17`): a few whole-document
/// replacements can otherwise pin hundreds of megabytes.
const MAX_UNDO_BYTES: usize = 64 * 1024 * 1024;

fn changes_bytes(cs: &ChangeSet) -> usize {
    cs.text_bytes()
}

fn step_bytes(step: &Step) -> usize {
    step.inverses
        .iter()
        .chain(&step.redos)
        .map(changes_bytes)
        .sum()
}

pub struct Doc {
    pub rope: Rope,
    pub selection: Selection,
    undo: VecDeque<Step>,
    /// Bytes of text in `undo`'s steps, to bound the history by memory as well as by count (`E-17`).
    undo_bytes: usize,
    redo: Vec<Step>,
    last: Option<(Instant, EditKind)>,
    /// Bumped on every change, so views know to re-highlight and re-measure.
    pub version: u64,
    /// The lines edited since the view last looked (see `take_edit`).
    edit: Option<(usize, usize)>,
    /// Every change since the view last looked, in order (undo and redo too), so positions it
    /// keeps (folds, snippet fields, problems) can follow the text.
    pub journal: Vec<ChangeSet>,
    /// The file's line break (`"\r\n"` when its first line ends so), for new lines.
    pub eol: &'static str,
    /// The changes since texlab last heard, as it wants them; `None` once too many piled up
    /// (texlab was off), so it gets the whole text instead.
    lsp_edits: Option<Vec<LspEdit>>,
    /// The `\begin`/`\end` tokens of a version (envs::tokens), asked for several times a key.
    pub(super) env_tokens: std::cell::RefCell<Option<super::envs::EnvCache>>,
    /// The lines edited since the env-token cache last patched itself, kept (unlike `edit`) so
    /// `envs::tokens` can update incrementally (`E-02`): base version, first line, unchanged tail.
    pub(super) env_edit: Cell<Option<(u64, usize, usize)>>,
}

/// One change in LSP terms: the replaced range, as lines and UTF-16 columns of the text before
/// it, and the new text. In order: each applies to the text the previous ones left.
#[derive(Clone, Debug, PartialEq)]
pub struct LspEdit {
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub text: String,
}

/// More waiting than this and a full resend is cheaper.
const MAX_LSP_EDITS: usize = 2000;

/// Notes `c` as LSP edits, measured on `rope` before it is applied. Back to front, as
/// `ChangeSet::apply` goes, so each edit's positions are those of the text at its turn.
fn lsp_record(rope: &Rope, edits: &mut Option<Vec<LspEdit>>, c: &ChangeSet) {
    let Some(list) = edits else { return };
    if list.len() + c.0.len() > MAX_LSP_EDITS {
        *edits = None;
        return;
    }
    let at = |ch: usize| {
        let line = rope.char_to_line(ch);
        let col = ch - rope.line_to_char(line);
        let utf16 = rope
            .line(line)
            .slice(..col)
            .chars()
            .map(char::len_utf16)
            .sum();
        (line, utf16)
    };
    for ch in c.0.iter().rev() {
        list.push(LspEdit {
            start: at(ch.from),
            end: at(ch.to),
            text: ch.insert.clone(),
        });
    }
}

fn visible_len(s: ropey::RopeSlice) -> usize {
    let mut len = s.len_chars();
    while len > 0 && matches!(s.char(len - 1), '\n' | '\r') {
        len -= 1;
    }
    len
}

impl Doc {
    pub fn new(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            selection: Selection::cursor(0),
            undo: VecDeque::new(),
            undo_bytes: 0,
            redo: Vec::new(),
            last: None,
            version: 0,
            edit: None,
            journal: Vec::new(),
            eol: match text.find('\n') {
                Some(i) if text[..i].ends_with('\r') => "\r\n",
                _ => "\n",
            },
            lsp_edits: Some(Vec::new()),
            env_tokens: Default::default(),
            env_edit: Cell::new(None),
        }
    }

    /// The changes since the last call, for texlab; `None` when it needs the whole text.
    pub fn take_lsp_edits(&mut self) -> Option<Vec<LspEdit>> {
        self.lsp_edits.replace(Vec::new())
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    pub fn len(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Line `n` (0-based) without its line break.
    pub fn line(&self, n: usize) -> String {
        let s = self.rope.line(n);
        let mut t = s.to_string();
        while t.ends_with('\n') || t.ends_with('\r') {
            t.pop();
        }
        t
    }

    /// Line `n` as a borrowed rope slice: read-only paths that don't need an owned `String`
    /// (the editor's paint loop, `E-09`).
    pub fn line_slice(&self, n: usize) -> ropey::RopeSlice<'_> {
        self.rope.line(n)
    }

    /// Characters on line `n`, without its line break, and without copying it.
    pub fn line_len(&self, n: usize) -> usize {
        visible_len(self.rope.line(n))
    }

    /// `line_len` of every line in order: one walk through the text, not a lookup per line.
    pub fn line_lens(&self) -> impl Iterator<Item = usize> + '_ {
        self.rope.lines().map(visible_len).take(self.line_count())
    }

    pub fn line_start(&self, n: usize) -> usize {
        self.rope.line_to_char(n)
    }

    /// The end of line `n`, before its line break.
    pub fn line_end(&self, n: usize) -> usize {
        self.line_start(n) + self.line_len(n)
    }

    pub fn line_of(&self, pos: usize) -> usize {
        self.rope.char_to_line(pos.min(self.len()))
    }

    /// The text from `from` to `to`; empty when `to` is before `from` (a caret between a CRLF's
    /// two characters makes the line's end come before it), where the rope would panic.
    pub fn slice(&self, from: usize, to: usize) -> String {
        let (from, to) = (from.min(self.len()), to.min(self.len()));
        if from >= to {
            return String::new();
        }
        self.rope.slice(from..to).to_string()
    }

    /// Applies `changes` and moves the selection to `selection` (given in the coordinates after the change).
    pub fn apply(&mut self, changes: ChangeSet, selection: Selection, kind: EditKind) {
        let before = self.selection.clone();
        if changes.is_empty() {
            // Not an edit: no version bump (caches stay valid) and the undo group closes, so a
            // later same-kind edit doesn't merge into the step before this cursor move (`E-18`).
            // The redo stack is kept: a selection move is not a change, as in CodeMirror.
            self.selection = selection;
            self.last = None;
            return;
        }
        self.note_edit(&changes);
        lsp_record(&self.rope, &mut self.lsp_edits, &changes);
        let inverse = changes.apply(&mut self.rope);
        self.journal.push(changes.clone());
        self.selection = clamp(selection, self.rope.len_chars());
        self.version += 1;
        self.redo.clear();
        let now = Instant::now();
        let merge = kind != EditKind::Other
            && self
                .last
                .is_some_and(|(t, k)| k == kind && now.duration_since(t) < GROUP_DELAY)
            && !self.undo.is_empty();
        if merge {
            let added = changes_bytes(&inverse) + changes_bytes(&changes);
            let step = self.undo.back_mut().unwrap();
            step.inverses.push(inverse);
            step.redos.push(changes);
            step.after = self.selection.clone();
            self.undo_bytes += added;
        } else {
            self.push_undo(Step {
                inverses: vec![inverse],
                redos: vec![changes],
                before,
                after: self.selection.clone(),
            });
        }
        self.last = Some((now, kind));
    }

    fn push_undo(&mut self, step: Step) {
        self.undo_bytes += step_bytes(&step);
        self.undo.push_back(step);
        while self.undo.len() > 1
            && (self.undo.len() > MAX_UNDO || self.undo_bytes > MAX_UNDO_BYTES)
        {
            if let Some(front) = self.undo.pop_front() {
                self.undo_bytes = self.undo_bytes.saturating_sub(step_bytes(&front));
            }
        }
    }

    /// Number of steps currently retained on the undo stack.
    #[allow(dead_code)]
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Maps a position through the changes in `journal` (as `ChangeSet::map`).
    pub fn map_through(journal: &[ChangeSet], pos: usize, assoc: i8) -> usize {
        journal.iter().fold(pos, |p, c| c.map(p, assoc))
    }

    /// Applies `changes` as part of the last undo step (an edit that follows another, like the
    /// renamed `\end` of a renamed `\begin`), keeping the selection mapped.
    pub fn apply_merged(&mut self, changes: ChangeSet) {
        if changes.is_empty() {
            return;
        }
        let before = self.selection.clone();
        let ranges = self
            .selection
            .ranges
            .iter()
            .map(|r| {
                // Keep the range's direction: a forward range's head follows the inserted text,
                // a backward range's head stays before it (`E-19`). A collapsed range is one
                // cursor, not a range over the inserted text.
                if r.head == r.anchor {
                    let p = changes.map(r.anchor, -1);
                    Range::new(p, p)
                } else if r.head > r.anchor {
                    Range::new(changes.map(r.anchor, -1), changes.map(r.head, 1))
                } else {
                    Range::new(changes.map(r.anchor, 1), changes.map(r.head, -1))
                }
            })
            .collect();
        let sel = Selection::normalized(ranges, self.selection.main);
        self.note_edit(&changes);
        lsp_record(&self.rope, &mut self.lsp_edits, &changes);
        let inverse = changes.apply(&mut self.rope);
        self.journal.push(changes.clone());
        self.selection = clamp(sel, self.rope.len_chars());
        self.version += 1;
        self.redo.clear();
        match self.undo.back_mut() {
            Some(step) => {
                self.undo_bytes += changes_bytes(&inverse) + changes_bytes(&changes);
                step.inverses.push(inverse);
                step.redos.push(changes);
                step.after = self.selection.clone();
            }
            None => self.push_undo(Step {
                inverses: vec![inverse],
                redos: vec![changes],
                before,
                after: self.selection.clone(),
            }),
        }
    }

    /// Notes the lines `c` touches, before it is applied: the first one, and how many at the end
    /// it leaves alone. Several edits before the view looks add up to the span covering them all.
    fn note_edit(&mut self, c: &ChangeSet) {
        let (Some(first), Some(last)) = (c.0.first(), c.0.last()) else {
            return;
        };
        let from = self.line_of(first.from);
        let tail = self.line_count() - 1 - self.line_of(last.to);
        self.edit = Some(match self.edit {
            Some((f, t)) => (f.min(from), t.min(tail)),
            None => (from, tail),
        });
        // Same span for the env-token cache, which cannot consume `edit` (`E-02`) and needs the
        // version the span's coordinates belong to.
        self.env_edit.set(Some(match self.env_edit.get() {
            Some((base, f, t)) => (base, f.min(from), t.min(tail)),
            None => (self.version, from, tail),
        }));
    }

    /// The lines changed since the last call: the first, and how many at the end are as they
    /// were. Undo and redo count too, so highlighting and line heights redo only that span.
    pub fn take_edit(&mut self) -> Option<(usize, usize)> {
        self.edit.take()
    }

    /// Ends the current undo group, so the next edit starts a new one.
    pub fn break_group(&mut self) {
        self.last = None;
    }

    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop_back() else {
            return false;
        };
        self.undo_bytes = self.undo_bytes.saturating_sub(step_bytes(&step));
        for inv in step.inverses.iter().rev() {
            self.note_edit(inv);
            lsp_record(&self.rope, &mut self.lsp_edits, inv);
            inv.apply(&mut self.rope);
            self.journal.push(inv.clone());
        }
        self.selection = clamp(step.before.clone(), self.len());
        self.version += 1;
        self.last = None;
        self.redo.push(step);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.pop() else {
            return false;
        };
        for c in &step.redos {
            self.note_edit(c);
            lsp_record(&self.rope, &mut self.lsp_edits, c);
            c.apply(&mut self.rope);
            self.journal.push(c.clone());
        }
        self.selection = clamp(step.after.clone(), self.len());
        self.version += 1;
        self.last = None;
        self.push_undo(step);
        true
    }

    /// Replaces the whole text, keeping the history (an outside reload of an open file is one undo step).
    /// Diffs by line and trims common prefixes/suffixes within each hunk so cursors and folds
    /// between distant edits stay in place.
    pub fn replace_all(&mut self, text: &str) {
        let old_str = self.text();
        if old_str == text {
            return;
        }
        let hunks = crate::panels::hunks::compute(&old_str, text);
        if hunks.is_empty() {
            return;
        }
        let mut changes = Vec::with_capacity(hunks.len());
        let mut cur_byte = 0usize;
        let mut cur_char = 0usize;
        for h in hunks {
            cur_char += old_str[cur_byte..h.old_from].chars().count();
            let old_chars: Vec<char> = h.old_text.chars().collect();
            let new_chars: Vec<char> = h.new_text.chars().collect();
            let pre = old_chars
                .iter()
                .zip(&new_chars)
                .take_while(|(a, b)| a == b)
                .count();
            let room = old_chars.len().min(new_chars.len()) - pre;
            let suf = old_chars
                .iter()
                .rev()
                .zip(new_chars.iter().rev())
                .take(room)
                .take_while(|(a, b)| a == b)
                .count();
            let from = cur_char + pre;
            let to = cur_char + old_chars.len() - suf;
            let insert: String = new_chars[pre..new_chars.len() - suf].iter().collect();
            if from != to || !insert.is_empty() {
                changes.push(Change { from, to, insert });
            }
            cur_char += old_chars.len();
            cur_byte = h.old_to;
        }
        let cs = ChangeSet::new(changes);
        if cs.is_empty() {
            return;
        }
        let ranges = self
            .selection
            .ranges
            .iter()
            .map(|r| Range::new(cs.map(r.anchor, -1), cs.map(r.head, -1)))
            .collect();
        let sel = Selection::normalized(ranges, self.selection.main);
        self.apply(cs, sel, EditKind::Other);
    }

    /// CodeMirror's changeByRange: `f` sees each range and returns its changes (in the coordinates
    /// before the edit) and its new range (in the coordinates after its own changes only).
    pub fn change_by_range(
        &self,
        mut f: impl FnMut(&Doc, Range) -> (Vec<Change>, Range),
    ) -> (ChangeSet, Selection) {
        let mut tagged: Vec<(usize, usize, Change)> = Vec::new();
        let mut per_range = Vec::with_capacity(self.selection.ranges.len());
        for (ri, &r) in self.selection.ranges.iter().enumerate() {
            let (changes, nr) = f(self, r);
            let own = ChangeSet::new(changes);
            for (ci, c) in own.0.iter().enumerate() {
                tagged.push((ri, ci, c.clone()));
            }
            per_range.push((own, nr));
        }
        tagged.sort_by_key(|(_, _, c)| (c.from, c.to));
        let mut merged: Vec<Change> = Vec::with_capacity(tagged.len());
        // `(range_idx, own_change_idx, merged_idx, char_prefix_in_merged, inserted_chars)`
        let mut merged_slices: Vec<(usize, usize, usize, usize, usize)> =
            Vec::with_capacity(tagged.len());
        for (ri, ci, c) in tagged {
            let ins_len = c.insert.chars().count();
            match merged.last_mut() {
                Some(prev)
                    if c.from < prev.to
                        || (c.from == prev.to && prev.from == prev.to && c.from == c.to) =>
                {
                    let prefix = prev.insert.chars().count();
                    prev.to = prev.to.max(c.to);
                    prev.insert.push_str(&c.insert);
                    merged_slices.push((ri, ci, merged.len() - 1, prefix, ins_len));
                }
                _ => {
                    let mi = merged.len();
                    merged.push(c);
                    merged_slices.push((ri, ci, mi, 0, ins_len));
                }
            }
        }
        let cs = ChangeSet(merged);
        let mut cs_starts = Vec::with_capacity(cs.0.len());
        let mut shift: isize = 0;
        for m in &cs.0 {
            cs_starts.push((m.from as isize + shift) as usize);
            shift += m.delta();
        }
        let mut own_starts: Vec<Vec<usize>> = per_range
            .iter()
            .map(|(own, _)| vec![0; own.0.len()])
            .collect();
        for &(ri, ci, mi, prefix, _) in &merged_slices {
            own_starts[ri][ci] = cs_starts[mi] + prefix;
        }
        let ranges = per_range
            .into_iter()
            .enumerate()
            .map(|(ri, (own, nr))| {
                Range::new(
                    map_own_pos(&own, &own_starts[ri], &cs, &merged_slices, ri, nr.anchor),
                    map_own_pos(&own, &own_starts[ri], &cs, &merged_slices, ri, nr.head),
                )
            })
            .collect();
        (cs, Selection::normalized(ranges, self.selection.main))
    }
}

/// Translates `p` from post-`own` coordinates into post-`cs` coordinates (where `cs` is the
/// merged `ChangeSet` containing `own` and all sibling ranges' changes, `BUG-037`).
fn map_own_pos(
    own: &ChangeSet,
    own_starts: &[usize],
    cs: &ChangeSet,
    merged_slices: &[(usize, usize, usize, usize, usize)],
    ri: usize,
    p: usize,
) -> usize {
    let map_orig = |orig: usize| -> usize {
        let mut shift: isize = 0;
        for (mi, m) in cs.0.iter().enumerate() {
            let m_start = (m.from as isize + shift) as usize;
            if m.from == m.to {
                if orig < m.from {
                    break;
                }
                if orig == m.from {
                    let before_ri: usize = merged_slices
                        .iter()
                        .filter(|&&(e_ri, _, e_mi, _, _)| e_mi == mi && e_ri < ri)
                        .map(|&(_, _, _, _, len)| len)
                        .sum();
                    return m_start + before_ri;
                }
            } else {
                if orig <= m.from {
                    break;
                }
                if orig < m.to {
                    return m_start;
                }
            }
            shift += m.delta();
        }
        (orig as isize + shift) as usize
    };
    let mut shift: isize = 0;
    for (c, &cs_start) in own.0.iter().zip(own_starts) {
        let start = (c.from as isize + shift) as usize;
        let inserted = c.insert.chars().count();
        let end = start + inserted;
        if p < start {
            let orig = (p as isize - shift).max(0) as usize;
            return map_orig(orig);
        }
        if p <= end {
            let off = p - start;
            return cs_start + off;
        }
        shift += c.delta();
    }
    let orig = (p as isize - shift).max(0) as usize;
    map_orig(orig)
}

fn clamp(mut s: Selection, len: usize) -> Selection {
    for r in &mut s.ranges {
        r.anchor = r.anchor.min(len);
        r.head = r.head.min(len);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str, ranges: &[(usize, usize)]) -> Doc {
        let mut d = Doc::new(text);
        d.selection =
            Selection::normalized(ranges.iter().map(|&(a, h)| Range::new(a, h)).collect(), 0);
        d
    }

    fn type_text(d: &mut Doc, text: &str) {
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

    /// What an LSP server does with an edit: lines end at \n, \r\n or \r; columns are UTF-16.
    fn apply_lsp(text: &str, e: &LspEdit) -> String {
        let offset = |(line, col): (usize, usize)| {
            let (mut l, mut i) = (0, 0);
            let b = text.as_bytes();
            while l < line {
                match b[i] {
                    b'\r' if b.get(i + 1) == Some(&b'\n') => i += 2,
                    b'\r' | b'\n' => i += 1,
                    _ => {
                        i += 1;
                        continue;
                    }
                }
                l += 1;
            }
            let mut units = 0;
            for (k, c) in text[i..].char_indices() {
                if units >= col {
                    return i + k;
                }
                units += c.len_utf16();
            }
            text.len()
        };
        let (a, b) = (offset(e.start), offset(e.end));
        format!("{}{}{}", &text[..a], e.text, &text[b..])
    }

    #[test]
    fn the_edits_for_texlab_rebuild_the_text() {
        let start = "a😀b\r\ncd\nef\rgh";
        let mut d = doc(start, &[(1, 1), (5, 6), (9, 9)]);
        let mut theirs = start.to_string();
        let mut check = |d: &mut Doc| {
            for e in d.take_lsp_edits().unwrap() {
                theirs = apply_lsp(&theirs, &e);
            }
            assert_eq!(theirs, d.text());
        };
        type_text(&mut d, "X\nY");
        check(&mut d);
        d.break_group();
        type_text(&mut d, "😀");
        check(&mut d);
        d.undo();
        check(&mut d);
        d.redo();
        d.undo();
        d.undo();
        check(&mut d);
        d.replace_all("new\ntext");
        check(&mut d);
    }

    #[test]
    fn a_reload_changes_only_what_differs_and_keeps_the_cursors() {
        let mut d = doc("one\ntwo\nthree", &[(1, 1), (10, 10)]);
        d.replace_all("one\n2\nthree");
        assert_eq!(d.text(), "one\n2\nthree");
        let heads: Vec<usize> = d.selection.ranges.iter().map(|r| r.head).collect();
        assert_eq!(heads, [1, 8]);
        assert_eq!(d.journal.last().unwrap().0[0].from, 4);
        let v = d.version;
        d.replace_all("one\n2\nthree");
        assert_eq!(d.version, v);
    }

    #[test]
    fn too_many_edits_for_texlab_ask_for_the_whole_text() {
        let mut d = doc("", &[(0, 0)]);
        for _ in 0..MAX_LSP_EDITS + 1 {
            type_text(&mut d, "x");
        }
        assert_eq!(d.take_lsp_edits(), None);
        assert_eq!(d.take_lsp_edits(), Some(Vec::new()));
    }

    #[test]
    fn lines_break_where_tex_breaks_them() {
        let d = Doc::new("a\u{2028}b\u{c}c\u{85}d\r\ne\nf");
        assert_eq!(d.line_count(), 3);
        assert_eq!(d.line(0), "a\u{2028}b\u{c}c\u{85}d");
    }

    #[test]
    fn typing_at_several_cursors_moves_each() {
        let mut d = doc("ab\ncd", &[(1, 1), (4, 4)]);
        type_text(&mut d, "XY");
        assert_eq!(d.text(), "aXYb\ncXYd");
        assert_eq!(d.selection.ranges, vec![Range::cursor(3), Range::cursor(8)]);
    }

    #[test]
    fn typing_replaces_selections() {
        let mut d = doc("hello world", &[(0, 5)]);
        type_text(&mut d, "bye");
        assert_eq!(d.text(), "bye world");
        assert_eq!(d.selection.main(), Range::cursor(3));
    }

    #[test]
    fn undo_and_redo_say_where_the_text_changed() {
        let mut d = Doc::new(&"line\n".repeat(50));
        let at = d.line_start(30);
        d.selection = Selection::cursor(at);
        crate::editor::commands::insert_text(&mut d, "x");
        d.break_group();
        assert_eq!(d.take_edit(), Some((30, 20)));
        assert!(d.undo());
        assert_eq!(d.take_edit(), Some((30, 20)), "not from the top");
        assert!(d.redo());
        assert_eq!(d.take_edit(), Some((30, 20)));
        // Two edits before the view looks: the span covers both.
        let (a, b) = (d.line_start(2), d.line_start(40));
        d.selection = Selection::cursor(b);
        crate::editor::commands::insert_text(&mut d, "y\nz");
        d.selection = Selection::cursor(a);
        crate::editor::commands::insert_text(&mut d, "w");
        assert_eq!(d.take_edit(), Some((2, 10)));
        assert_eq!(d.take_edit(), None);
    }

    #[test]
    fn undo_groups_quick_typing_and_redo_restores() {
        let mut d = doc("", &[(0, 0)]);
        type_text(&mut d, "a");
        type_text(&mut d, "b");
        d.break_group();
        type_text(&mut d, "c");
        assert_eq!(d.text(), "abc");
        assert!(d.undo());
        assert_eq!(d.text(), "ab");
        assert!(d.undo());
        assert_eq!(d.text(), "");
        assert_eq!(d.selection.main(), Range::cursor(0));
        assert!(!d.undo());
        assert!(d.redo());
        assert_eq!(d.text(), "ab");
        assert!(d.redo());
        assert_eq!(
            (d.text().as_str(), d.selection.main()),
            ("abc", Range::cursor(3))
        );
    }

    #[test]
    fn a_new_edit_drops_the_redo_steps() {
        let mut d = doc("", &[(0, 0)]);
        type_text(&mut d, "a");
        d.undo();
        type_text(&mut d, "b");
        assert!(!d.redo());
        assert_eq!(d.text(), "b");
    }

    #[test]
    fn changes_map_positions() {
        let cs = ChangeSet::new(vec![Change::insert(2, "xx"), Change::delete(5, 7)]);
        assert_eq!(cs.map(0, 1), 0);
        assert_eq!(cs.map(2, -1), 2);
        assert_eq!(cs.map(2, 1), 4);
        assert_eq!(cs.map(4, 1), 6);
        assert_eq!(cs.map(6, -1), 7);
        assert_eq!(cs.map(9, 1), 9);
    }

    #[test]
    fn overlapping_ranges_merge() {
        let s = Selection::normalized(
            vec![
                Range::new(5, 2),
                Range::new(4, 8),
                Range::cursor(10),
                Range::cursor(10),
            ],
            2,
        );
        assert_eq!(s.ranges, vec![Range::new(2, 8), Range::cursor(10)]);
        assert_eq!(s.main, 1);
    }

    #[test]
    fn unicode_counts_chars_not_bytes() {
        let mut d = doc("Grüße\n", &[(5, 5)]);
        type_text(&mut d, "!");
        assert_eq!(d.text(), "Grüße!\n");
        assert_eq!(d.line(0), "Grüße!");
        assert_eq!(d.line_end(0), 6);
    }

    #[test]
    fn empty_selection_normalizes_and_apply_merged_notes_edit_and_replace_all_keeps_cursor() {
        // P0-5: empty ranges never panic.
        let s = Selection::normalized(vec![], 5);
        assert_eq!(s.ranges, vec![Range::cursor(0)]);
        assert_eq!(s.main, 0);

        // P1-7: apply_merged marks dirty_from for earlier lines.
        let mut d = Doc::new("alpha\nbeta\ngamma\n");
        let _ = d.take_edit();
        let cs = ChangeSet::new(vec![Change::insert(0, "X")]);
        d.apply_merged(cs);
        assert_eq!(d.take_edit().map(|(from, _)| from), Some(0));

        // replace_all uses line diffs so a cursor in an unchanged middle line stays put.
        let mut d = Doc::new("line 1\nkeep me\nline 3\n");
        let keep_pos = d.line_start(1) + 4;
        d.selection = Selection::cursor(keep_pos);
        d.replace_all("LINE 1\nkeep me\nLINE 3\n");
        assert_eq!(d.line_of(d.selection.main().head), 1);
    }

    #[test]
    fn same_offset_pure_insertions_merge_and_map_correctly() {
        // BUG-042: adjacent pure insertions at the same offset merge so map(5, 1) accounts for both.
        let cs = ChangeSet::new(vec![Change::insert(5, "a"), Change::insert(5, "b")]);
        assert_eq!(cs.0.len(), 1);
        assert_eq!(cs.0[0], Change::insert(5, "ab"));
        assert_eq!(cs.map(5, -1), 5);
        assert_eq!(cs.map(5, 1), 7);
        assert_eq!(cs.map(6, 1), 8);
    }

    #[test]
    fn change_by_range_maps_third_cursor_after_overlapping_deletions() {
        // BUG-037: 3 cursors in `"hello world"` at 2, 4, 11 pressing Ctrl+Backspace:
        // ranges 0..2 and 0..4 merge into 0..4 (delta -4, not -6), so cursor 3 lands at 2.
        let mut d = doc("hello world", &[(2, 2), (4, 4), (11, 11)]);
        crate::editor::commands::delete_group_backward(&mut d);
        assert_eq!(d.text(), "o ");
        assert_eq!(d.selection.ranges, vec![Range::cursor(0), Range::cursor(2)]);

        // Overlapping forward deletions at 1, 3 and a third at 6.
        let mut d = doc("hello world", &[(1, 1), (3, 3), (6, 6)]);
        crate::editor::commands::delete_group_forward(&mut d);
        assert_eq!(d.text(), "h ");
        assert_eq!(d.selection.ranges, vec![Range::cursor(1), Range::cursor(2)]);

        // BUG-037: touching ranges `"ab%cd"` (`r1 = 0..3` wraps with `(` `)`, emitting pure
        // insertion at `3..3`; `r2 = 3..5` is in `%` comment and replaces `3..5` with `(`).
        let mut d = doc("ab%cd", &[(0, 3), (3, 5)]);
        assert!(crate::editor::commands::close_brackets_input(&mut d, '('));
        assert_eq!(d.text(), "(ab%)(");
        assert_eq!(d.selection.ranges, vec![Range::new(1, 4), Range::cursor(6)]);

        // Same touching layout with both `off == 0` (anchor) and `off > 0` (head) inside `r2`'s replacement.
        let d = doc("ab%cd", &[(0, 3), (3, 5)]);
        let (cs, sel) = d.change_by_range(|_, r| {
            if r.from() == 0 {
                (
                    vec![Change::insert(0, "("), Change::insert(3, ")")],
                    Range::new(1, 4),
                )
            } else {
                (
                    vec![Change {
                        from: 3,
                        to: 5,
                        insert: "(".into(),
                    }],
                    Range::new(3, 4),
                )
            }
        });
        assert_eq!(cs.0.len(), 3);
        assert_eq!(sel.ranges, vec![Range::new(1, 4), Range::new(5, 6)]);

        // Same-offset merged pure insertions from two ranges with interior cursor offsets:
        // `r1` inserts `"AA"` at 3 (cursor at `off = 1`), `r2` inserts `"BB"` at 3 (cursor at `off = 1`).
        let mut d = doc("abcdef", &[(0, 3), (3, 6)]);
        let (cs, sel) = d.change_by_range(|_, r| {
            if r.from() == 0 {
                (vec![Change::insert(3, "AA")], Range::cursor(4))
            } else {
                (vec![Change::insert(3, "BB")], Range::cursor(4))
            }
        });
        d.apply(cs, sel, EditKind::Other);
        assert_eq!(d.text(), "abcAABBdef");
        assert_eq!(d.selection.ranges, vec![Range::cursor(4), Range::cursor(6)]);
    }

    #[test]
    fn apply_merged_preserves_pre_edit_selection_clamps_and_clears_redo() {
        // BUG-043: empty undo stack captures pre-edit `before`, clamps `sel`, and clears `redo`.
        let mut d = doc("hello world", &[(5, 5)]);
        d.apply_merged(ChangeSet::new(vec![Change::delete(0, 11)]));
        assert_eq!(d.text(), "");
        assert_eq!(d.selection.main(), Range::cursor(0));
        assert!(d.undo());
        assert_eq!(d.text(), "hello world");
        assert_eq!(d.selection.main(), Range::cursor(5));

        // After an undo (so `redo` is populated), `apply_merged` must clear `redo`.
        let mut d = doc("abc", &[(0, 0)]);
        type_text(&mut d, "X");
        d.break_group();
        type_text(&mut d, "Y");
        assert!(d.undo());
        assert_eq!(d.text(), "Xabc");
        d.apply_merged(ChangeSet::new(vec![Change::insert(4, "Z")]));
        assert_eq!(d.text(), "XabcZ");
        assert!(!d.redo(), "apply_merged must clear redo stack");
    }

    #[test]
    fn apply_merged_maps_a_ranges_head_past_inserted_text() {
        // E-19: the head sits exactly at an insertion point, so it follows the text while the
        // anchor stays before it.
        let mut d = doc("abc", &[(0, 1)]);
        d.apply_merged(ChangeSet::new(vec![Change::insert(1, "XY")]));
        assert_eq!(d.selection.main(), Range::new(0, 3));

        // A backward range keeps its direction: the anchor follows, the head stays.
        let mut d = doc("abc", &[(1, 0)]);
        d.apply_merged(ChangeSet::new(vec![Change::insert(1, "XY")]));
        assert_eq!(d.selection.main(), Range::new(3, 0));

        // A collapsed range stays one cursor at an insertion point; it must not grow into a
        // selection over the inserted text.
        let mut d = doc("abc", &[(1, 1)]);
        d.apply_merged(ChangeSet::new(vec![Change::insert(1, "XY")]));
        assert_eq!(d.selection.main(), Range::cursor(1));
    }

    #[test]
    fn a_selection_only_apply_closes_the_undo_group_and_keeps_redo() {
        // E-18: an empty change set is not an edit, but it must not leave the group open.
        let mut d = doc("abc", &[(0, 0)]);
        type_text(&mut d, "X");
        d.apply(
            ChangeSet::new(Vec::new()),
            Selection::cursor(2),
            EditKind::Input,
        );
        // A same-kind edit right after the cursor move starts a new step, not a merge.
        type_text(&mut d, "Y");
        assert_eq!(d.undo_len(), 2);
        assert!(d.undo());
        assert_eq!(d.text(), "Xabc");
        // Redo survives the selection-only apply (a cursor move is not a change).
        assert!(d.redo());
    }

    #[test]
    fn bug121_undo_history_is_bounded_and_reverses_merged_inverses_cleanly() {
        // Bounded VecDeque caps history at MAX_UNDO by dropping oldest entries from the front.
        let mut d = doc("", &[(0, 0)]);
        for i in 0..MAX_UNDO + 25 {
            type_text(&mut d, "a");
            d.break_group();
            assert!(d.undo_len() <= MAX_UNDO, "step {i}");
        }
        assert_eq!(d.undo_len(), MAX_UNDO);
        let mut undone = 0usize;
        while d.undo() {
            undone += 1;
        }
        assert_eq!(undone, MAX_UNDO);
        assert_eq!(d.text().len(), 25);

        // Merged rapid edits push inverses to back and undo in reverse order cleanly.
        let mut d = doc("hello", &[(5, 5)]);
        type_text(&mut d, " ");
        type_text(&mut d, "world");
        d.apply_merged(ChangeSet::new(vec![Change::insert(0, ">> ")]));
        assert_eq!(d.text(), ">> hello world");
        assert_eq!(d.undo_len(), 1);
        assert!(d.undo());
        assert_eq!(d.text(), "hello");
        assert!(d.redo());
        assert_eq!(d.text(), ">> hello world");
    }
}
