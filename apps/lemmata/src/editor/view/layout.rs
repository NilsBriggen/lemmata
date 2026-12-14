//! Line layout, galley cache and geometry: measuring lines, mapping columns to pixels and back,
//! and keeping line heights and tops in step with edits.

use super::support::*;
use super::*;

/// `.cm-line` padding: 10 px left, 16 px right.
pub(super) const PAD: f32 = 10.0;
pub(super) const PAD_RIGHT: f32 = 16.0;
/// `.cm-content` padding: 12 px above the first line; 40 % of the height below the last.
pub(super) const PAD_TOP: f32 = 12.0;
/// The lint gutter is 1.4em wide.
pub(super) const LINT_EM: f32 = 1.4;
/// Height of the compact inline Git conflict action bar anchored above each `<<<<<<<` line (`OV-4`).
pub(super) const CONFLICT_BAR_H: f32 = 24.0;
pub(super) const MAC: bool = lemmata_env::platform::IS_MACOS;
/// Entries kept in `Editor::height_cache` (`E-17`): roughly a megabyte of hashes and heights.
pub(super) const HEIGHT_CACHE_MAX: usize = 16_384;

/// A laid-out line: the text after its leading whitespace in a galley that starts `hang` in.
#[derive(Clone)]
pub(super) struct LineLayout {
    pub(super) galley: Arc<Galley>,
    pub(super) ws: Vec<char>,
    pub(super) ws_width: f32,
    pub(super) hang: f32,
    pub(super) height: f32,
}

/// One cached laid-out line: what it was made from (line text and highlight tokens), the
/// document version it was made at, and the layout itself (`E-01`).
pub(super) struct LineLayoutEntry {
    pub(super) text: u64,
    pub(super) tokens: u64,
    pub(super) version: u64,
    pub(super) layout: LineLayout,
}

/// A hash of a line's highlight tokens, so a cached layout survives an edit that left both the
/// line and its highlighting unchanged.
pub(super) fn hash_tokens(tokens: &[(usize, usize, Token)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for &(a, b, t) in tokens {
        (a, b, t as u8).hash(&mut h);
    }
    h.finish()
}

pub(super) fn hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Editor.svelte's HighlightStyle: colour, and italic for comments.
pub(super) fn token_color(t: Token, p: &Palette) -> Option<(Color32, bool)> {
    Some(match t {
        Token::Tag | Token::Keyword => (p.accent, false),
        Token::Comment => (p.code_comment, true),
        Token::Atom => (p.atom, false),
        Token::Bracket => (p.muted, false),
        Token::Number => (p.ok, false),
        Token::Error => (p.error, false),
        Token::Builtin => return None,
    })
}

/// What laying out lines needs.
pub(super) struct Lay<'a> {
    pub(super) p: &'a Palette,
    pub(super) style: &'a Style,
    /// One monospace column.
    pub(super) cw: f32,
    /// Width for text, inside the line padding.
    pub(super) text_w: f32,
}

impl Lay<'_> {
    pub(super) fn layout(
        &self,
        ui: &Ui,
        text: &str,
        tokens: &[(usize, usize, Token)],
    ) -> LineLayout {
        // Map char index -> UTF-8 byte offset once so LayoutJob::append slices `&str` directly
        // without allocating a temporary `String` per token span.
        let mut char_bytes: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
        let char_count = char_bytes.len();
        char_bytes.push(text.len());
        let ws_len = text
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let ws: Vec<char> = text[..ws_len].chars().collect();
        let ws_width =
            cmd::indent_columns(&text[..ws_len], self.style.indent.tab_size()) as f32 * self.cw;
        // Wrapped rows continue under the indentation; a very deep line keeps half the width.
        let hang = if self.style.wrap {
            ws_width.min((self.text_w / 2.0).max(0.0))
        } else {
            ws_width
        };
        let mut job = LayoutJob::default();
        job.wrap.max_width = if self.style.wrap {
            (self.text_w - hang).max(self.cw * 4.0)
        } else {
            f32::INFINITY
        };
        let base = TextFormat {
            font_id: self.style.font.clone(),
            color: self.p.ink,
            line_height: Some(self.style.line_height),
            ..Default::default()
        };
        let lead = ws_width - hang;
        let mut col = ws_len;
        let mut first = true;
        let mut push = |job: &mut LayoutJob, from: usize, to: usize, fmt: TextFormat| {
            let to = to.min(char_count);
            if from >= to {
                return;
            }
            let s = &text[char_bytes[from]..char_bytes[to]];
            job.append(s, if first { lead } else { 0.0 }, fmt);
            first = false;
        };
        for &(a, b, t) in tokens {
            let (a, b) = (a.max(col), b.max(ws_len));
            if a > col {
                push(&mut job, col, a, base.clone());
            }
            let mut fmt = base.clone();
            if let Some((c, italic)) = token_color(t, self.p) {
                fmt.color = c;
                fmt.italics = italic;
            }
            push(&mut job, a, b, fmt);
            col = col.max(b);
        }
        if col < char_count {
            push(&mut job, col, char_count, base.clone());
        }
        if first {
            job.append("", lead, base);
        }
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let height = galley.size().y.max(self.style.line_height);
        LineLayout {
            galley,
            ws,
            ws_width,
            hang,
            height,
        }
    }
}

/// Where column `col` of a line is drawn, relative to its top-left at the line padding, and its row.
pub(super) fn col_pos(l: &LineLayout, col: usize, cw: f32, tab: usize) -> (Pos2, usize) {
    if col < l.ws.len() || (col == l.ws.len() && l.galley.is_empty()) {
        let w = cmd::indent_columns(&l.ws[..col.min(l.ws.len())].iter().collect::<String>(), tab)
            as f32
            * cw;
        return (pos2(w, 0.0), 0);
    }
    // At a soft-wrap boundary the caret belongs at the start of the next row.
    let mut c = CCursor::new(col - l.ws.len());
    c.prefer_next_row = true;
    let r = l.galley.pos_from_cursor(c);
    let row = l
        .galley
        .rows
        .iter()
        .position(|row| r.center().y < row.pos.y + row.row.size.y)
        .unwrap_or(l.galley.rows.len().saturating_sub(1));
    (pos2(l.hang + r.min.x, r.min.y), row)
}

/// One line's width in columns: tabs to their stops, wide (CJK, emoji) characters as two.
pub(super) fn line_columns(l: ropey::RopeSlice<'_>, tab: usize) -> usize {
    l.chars()
        .filter(|c| *c != '\n' && *c != '\r')
        .fold(0, |col, c| match c {
            '\t' => (col / tab + 1) * tab,
            c if c >= '\u{1100}' => col + 2,
            _ => col + 1,
        })
}

/// Keeps `line_cols` (and so the widest line) in step with the document: a full walk only on a
/// first layout, a font/tab change or an unknown edit; otherwise just the edited lines (`E-10`).
pub(super) fn update_widths(ed: &mut Editor, tab: usize, edit: Option<(usize, usize)>) {
    let n = ed.doc.line_count();
    let full = ed.line_cols.len() != n
        || ed.widest_tab != tab as u32
        || (ed.widths_version != ed.doc.version && edit.is_none());
    if full {
        ed.line_cols.clear();
        ed.col_counts.clear();
        for l in ed.doc.rope.lines() {
            let w = line_columns(l, tab);
            ed.line_cols.push(w);
            *ed.col_counts.entry(w).or_insert(0) += 1;
        }
        ed.widest_tab = tab as u32;
    } else if let Some((from, tail)) = edit
        && from + tail <= n
    {
        for i in from..n - tail {
            let w = line_columns(ed.doc.rope.line(i), tab);
            let old = std::mem::replace(&mut ed.line_cols[i], w);
            if old != w {
                let mut gone = false;
                if let Some(c) = ed.col_counts.get_mut(&old) {
                    *c -= 1;
                    gone = *c == 0;
                }
                if gone {
                    ed.col_counts.remove(&old);
                }
                *ed.col_counts.entry(w).or_insert(0) += 1;
            }
        }
    }
    ed.widths_version = ed.doc.version;
    ed.widest_cols = ed.col_counts.last_key_value().map_or(0, |(k, _)| *k);
}

/// The column nearest to a point relative to the line's top-left.
pub(super) fn col_at(l: &LineLayout, at: Vec2, cw: f32, tab: usize) -> usize {
    let first_row_h = l.galley.rows.first().map_or(l.height, |r| r.row.size.y);
    if !l.ws.is_empty() && at.y < first_row_h && at.x < l.ws_width {
        let mut best = 0;
        for i in 0..=l.ws.len() {
            let w = cmd::indent_columns(&l.ws[..i].iter().collect::<String>(), tab) as f32 * cw;
            if w <= at.x + cw / 2.0 {
                best = i;
            }
        }
        return best;
    }
    let c = l.galley.cursor_from_pos(vec2(at.x - l.hang, at.y));
    let mut i = c.index.0;
    // Past a wrapped row's end: before the space it wrapped at, so the caret stays on that row.
    if !c.prefer_next_row && i > 0 && i < l.galley.end().index.0 {
        i -= 1;
    }
    l.ws.len() + i
}

/// Indentation columns of line `i` without heap allocation, or `None` if line `i` is blank (`BUG-118`).
pub(super) fn line_indent_columns(d: &Doc, i: usize, tab: usize) -> Option<usize> {
    let mut cols = 0usize;
    let line = d.rope.line(i);
    for c in line.chars() {
        match c {
            ' ' => cols += 1,
            '\t' => cols += tab - cols % tab,
            '\n' | '\r' => return None,
            c if c.is_whitespace() => {
                if line.chars().all(char::is_whitespace) {
                    return None;
                }
                return Some(cols);
            }
            _ => return Some(cols),
        }
    }
    None
}

/// Indentation level of line `n`; a blank line takes the smaller level of the nearest text above
/// and below. Scans `d.rope` directly with zero `String` allocations (`BUG-118`).
pub(super) fn indent_level(d: &Doc, n: usize, indent: Indent) -> usize {
    let tab = indent.tab_size();
    let unit = indent.width();
    if let Some(c) = line_indent_columns(d, n, tab) {
        return c / unit;
    }
    let near = |up: bool| {
        let mut i = n;
        for _ in 0..100 {
            if up {
                if i == 0 {
                    return 0;
                }
                i -= 1;
            } else {
                i += 1;
                if i >= d.line_count() {
                    return 0;
                }
            }
            if let Some(c) = line_indent_columns(d, i, tab) {
                return c / unit;
            }
        }
        0
    };
    near(true).min(near(false))
}

/// Calls `paint(x0, x1, y_top)` for each visual row covered by line columns `from_col..to_col` (`BUG-118`).
/// When `extend_last_row` is true, the final row runs all the way to `line_right`.
#[allow(clippy::too_many_arguments)]
pub(super) fn for_each_row_segment(
    l: &LineLayout,
    from_col: usize,
    to_col: usize,
    base: Pos2,
    lh: f32,
    cw: f32,
    tab: usize,
    line_right: f32,
    extend_last_row: bool,
    mut paint: impl FnMut(f32, f32, f32),
) {
    let (pa, ra) = col_pos(l, from_col, cw, tab);
    let (pb, rb) = col_pos(l, to_col, cw, tab);
    for row in ra..=rb {
        let y = base.y + row as f32 * lh;
        let x0 = if row == ra {
            base.x + pa.x
        } else {
            base.x + l.hang
        };
        let x1 = if row == rb && !extend_last_row {
            base.x + pb.x
        } else {
            line_right
        };
        paint(x0, x1, y);
    }
}

/// The geometry the keyboard and mouse need: laid-out lines on screen, others on demand.
pub(super) struct Geo<'a> {
    pub(super) lay: &'a Lay<'a>,
    pub(super) layouts: HashMap<usize, LineLayout>,
    pub(super) tab: usize,
    /// Lines a fold hides; Up and Down step over them.
    pub(super) hidden: &'a [bool],
}

impl Geo<'_> {
    pub(super) fn line(&mut self, ui: &Ui, d: &Doc, n: usize) -> &LineLayout {
        let lay = self.lay;
        self.layouts
            .entry(n)
            .or_insert_with(|| lay.layout(ui, &d.line(n), &[]))
    }

    /// (row, x) of a position.
    pub(super) fn place(&mut self, ui: &Ui, d: &Doc, pos: usize) -> (usize, usize, f32) {
        let n = d.line_of(pos);
        let col = pos - d.line_start(n);
        let (cw, tab) = (self.lay.cw, self.tab);
        let (pt, row) = col_pos(self.line(ui, d, n), col, cw, tab);
        (n, row, pt.x)
    }

    /// The position at x on a visual row of line n.
    pub(super) fn at(&mut self, ui: &Ui, d: &Doc, n: usize, row: usize, x: f32) -> usize {
        let (cw, tab, lh) = (self.lay.cw, self.tab, self.lay.style.line_height);
        let col = col_at(
            self.line(ui, d, n),
            vec2(x, row as f32 * lh + lh / 2.0),
            cw,
            tab,
        );
        d.line_start(n) + col.min(d.line_len(n))
    }

    pub(super) fn rows(&mut self, ui: &Ui, d: &Doc, n: usize) -> usize {
        self.line(ui, d, n).galley.rows.len().max(1)
    }

    /// One visual row up or down from `pos`, aiming for `goal_x`.
    pub(super) fn vertical(
        &mut self,
        ui: &Ui,
        d: &Doc,
        pos: usize,
        down: bool,
        goal_x: Option<f32>,
    ) -> (usize, f32) {
        let (n, row, x) = self.place(ui, d, pos);
        let x = goal_x.unwrap_or(x);
        let shown = |k: usize| !self.hidden.get(k).copied().unwrap_or(false);
        let next = (n + 1..d.line_count()).find(|&k| shown(k));
        let prev = (0..n).rev().find(|&k| shown(k));
        let target = if down {
            if row + 1 < self.rows(ui, d, n) {
                Some((n, row + 1))
            } else {
                next.map(|k| (k, 0))
            }
        } else if row > 0 {
            Some((n, row - 1))
        } else if let Some(k) = prev {
            let r = self.rows(ui, d, k);
            Some((k, r - 1))
        } else {
            None
        };
        match target {
            Some((n, row)) => (self.at(ui, d, n, row, x), x),
            // Past the first or last line: to the document's start or end.
            None => (if down { d.len() } else { 0 }, x),
        }
    }
}

/// Highlighting, prose state, and line heights after whatever changed since the last frame: an
/// edit patches the lines it touched, anything else (a resize, folds, a new font) measures every
/// line again (`ED-10`, `WR-9`, `BUG-107`).
pub(super) fn update_heights(ui: &Ui, ed: &mut Editor, lay: &Lay) {
    let (style, cw, text_w) = (lay.style, lay.cw, lay.text_w);
    sync_line_caches(ed);
    let edit = ed.pending_height_edit.take();
    update_widths(ed, lay.style.indent.tab_size(), edit);

    // Line heights, from the cache by text; a line is laid out only when it is new.
    let key = (
        text_w.to_bits(),
        style.font.size.to_bits(),
        style.wrap,
        style.line_height.to_bits(),
    );
    if ed.cache_key != key {
        ed.height_cache.clear();
        ed.height_order.clear();
        ed.measured_heights.clear();
        ed.cache_key = key;
    }
    if let Some((from, tail)) = edit {
        let n = ed.doc.line_count();
        let old = ed.heights.len();
        if from + tail <= n.min(old) {
            if n == old {
                for idx in from..n - tail {
                    ed.measured_heights.remove(&idx);
                }
            } else {
                let delta = n as isize - old as isize;
                let mut next = HashMap::with_capacity(ed.measured_heights.len());
                for (idx, val) in ed.measured_heights.drain() {
                    if idx < from {
                        next.insert(idx, val);
                    } else if idx >= old - tail {
                        next.insert((idx as isize + delta) as usize, val);
                    }
                }
                ed.measured_heights = next;
            }
        } else {
            ed.measured_heights.clear();
        }
    }
    let hkey = (ed.doc.version, key.0, key.1, key.2, key.3);
    // A long file's wrapped lines are guessed from their length rather than laid out: a resize
    // would otherwise lay out every one of them. Lines on screen are corrected as they are drawn
    // and remembered in `measured_heights` so subsequent re-measures keep them.
    let guess = ed.doc.line_count() > 1500;
    let measure = |cache: &mut HashMap<u64, f32>,
                   order: &mut std::collections::VecDeque<u64>,
                   measured: &HashMap<usize, (usize, f32)>,
                   doc: &crate::editor::buffer::Doc,
                   i: usize,
                   len: usize| {
        let w = len as f32 * cw;
        // Short lines can't wrap: no copy of the text and no layout needed.
        if !style.wrap || w <= text_w * 0.9 {
            style.line_height
        } else if guess {
            if let Some(&(m_len, h)) = measured.get(&i)
                && m_len == len
            {
                h
            } else {
                (w / text_w).ceil().max(1.0) * style.line_height
            }
        } else {
            let text = doc.line(i);
            let k = hash(&text);
            // Bounded FIFO: heights are cheap to re-measure, so a file with endless distinct
            // lines must not grow this forever (`E-17`).
            if !cache.contains_key(&k) {
                while cache.len() >= HEIGHT_CACHE_MAX {
                    match order.pop_front() {
                        Some(old) => {
                            cache.remove(&old);
                        }
                        None => {
                            cache.clear();
                        }
                    }
                }
                order.push_back(k);
            }
            *cache
                .entry(k)
                .or_insert_with(|| lay.layout(ui, &text, &[]).height)
        }
    };
    // After an edit only the lines between the change and the untouched end are measured again;
    // folds only force the whole pass when their ranges moved (`E-11`).
    if let Some((from, tail)) = edit
        && ed.heights_key.0 != u64::MAX
        && (
            ed.heights_key.1,
            ed.heights_key.2,
            ed.heights_key.3,
            ed.heights_key.4,
        ) == key
        && ed.heights_folds == ed.folds_gen
    {
        let (n, old) = (ed.doc.line_count(), ed.heights.len());
        if from + tail <= n.min(old) {
            if n == old {
                // Common case (typing/deleting within existing lines): update in place with zero Vec reallocations.
                if ed.hidden.len() != n {
                    Arc::make_mut(&mut ed.hidden).resize(n, false);
                }
                let mut any_changed = false;
                for i in from..n - tail {
                    // Folded lines keep their zero height (`E-11`).
                    let h = if ed.hidden[i] {
                        0.0
                    } else {
                        measure(
                            &mut ed.height_cache,
                            &mut ed.height_order,
                            &ed.measured_heights,
                            &ed.doc,
                            i,
                            ed.doc.line_len(i),
                        )
                    };
                    if (ed.heights[i] - h).abs() > f32::EPSILON {
                        ed.heights[i] = h;
                        any_changed = true;
                    }
                }
                if any_changed {
                    ed.tops_dirty = true;
                }
                ed.heights_key = hkey;
            } else if ed.folds.0.is_empty() {
                let kept = ed.heights.split_off(old - tail);
                ed.heights.truncate(from);
                for i in from..n - tail {
                    let h = measure(
                        &mut ed.height_cache,
                        &mut ed.height_order,
                        &ed.measured_heights,
                        &ed.doc,
                        i,
                        ed.doc.line_len(i),
                    );
                    ed.heights.push(h);
                }
                ed.heights.extend(kept);
                let hidden = Arc::make_mut(&mut ed.hidden);
                hidden.clear();
                hidden.resize(n, false);
                ed.tops_dirty = true;
                ed.heights_key = hkey;
            }
        }
    }
    if ed.heights_key != hkey
        || ed.heights.len() != ed.doc.line_count()
        || ed.heights_folds != ed.folds_gen
    {
        ed.hidden = Arc::new(ed.folds.hidden(&ed.doc));
        ed.heights_folds = ed.folds_gen;
        ed.heights.clear();
        for (i, len) in ed.doc.line_lens().enumerate() {
            let h = if ed.hidden[i] {
                0.0
            } else {
                measure(
                    &mut ed.height_cache,
                    &mut ed.height_order,
                    &ed.measured_heights,
                    &ed.doc,
                    i,
                    len,
                )
            };
            ed.heights.push(h);
        }
        ed.heights_key = hkey;
        ed.tops_dirty = true;
    }
}
