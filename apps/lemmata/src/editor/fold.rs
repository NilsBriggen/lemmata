//! Folding of sections, preamble, environments, display maths and comment blocks (`ED-12`).
//! A fold hides the lines after its first one; it is kept as the character range from the end of
//! that first line to the end of the last hidden line, so it follows edits like CodeMirror's.

use super::buffer::Doc;
use super::envs::Token;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

static HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\\(part|chapter|section|subsection|subsubsection|paragraph)\*?\s*[\[{]")
        .unwrap()
});
static BEGIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\\begin\{([^{}]+)\}").unwrap());
static DOCUMENTCLASS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\\documentclass\b").unwrap());
static END_DOCUMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\\end\{document\}").unwrap());

fn level(cmd: &str) -> usize {
    [
        "part",
        "chapter",
        "section",
        "subsection",
        "subsubsection",
        "paragraph",
    ]
    .iter()
    .position(|c| *c == cmd)
    .unwrap_or(5)
}

fn is_comment(t: &str) -> bool {
    t.trim_start().starts_with('%')
}

/// Borrows line `k` without trailing `\r`/`\n` directly from the rope chunk when contiguous.
fn with_line<R>(d: &Doc, k: usize, f: impl FnOnce(&str) -> R) -> R {
    let slice = d.rope.line(k);
    match slice.as_str() {
        Some(s) => f(s.trim_end_matches(['\n', '\r'])),
        None => {
            let owned = slice.to_string();
            f(owned.trim_end_matches(['\n', '\r']))
        }
    }
}

/// Sorted, disjoint inclusive line ranges `(first_body, last_body)` strictly inside verbatim-like
/// environments (`verbatim`, `lstlisting`, `minted`, `comment`, …), built from cached `envs::tokens`.
#[cfg(test)]
pub fn verbatim_spans(d: &Doc) -> Vec<(usize, usize)> {
    let toks = super::envs::tokens(d);
    verbatim_spans_from(&toks, d.line_count())
}

fn verbatim_spans_from(toks: &[Token], line_count: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for t in toks {
        if !t.begin || !super::commands::VERBATIM.contains(&t.name.as_str()) {
            continue;
        }
        match t.partner {
            Some(p) => {
                let end = toks[p].line;
                if end > t.line + 1 {
                    out.push((t.line + 1, end - 1));
                }
            }
            None => {
                if t.line + 1 < line_count {
                    out.push((t.line + 1, line_count - 1));
                }
            }
        }
    }
    out
}

fn in_verbatim(spans: &[(usize, usize)], line: usize) -> bool {
    let idx = spans.partition_point(|&(_, end)| end < line);
    spans.get(idx).is_some_and(|&(start, _)| line >= start)
}

/// Invokes `f(true)` for each unescaped `\[` and `f(false)` for each unescaped `\]` before any
/// unescaped `%` comment on `line` (zero-allocation byte scan).
fn scan_display_math_markers(line: &str, mut f: impl FnMut(bool)) {
    let b = line.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'%' => break,
            b'\\' => {
                let Some(&next) = b.get(i + 1) else {
                    break;
                };
                match next {
                    b'[' => {
                        f(true);
                        i += 2;
                    }
                    b']' => {
                        f(false);
                        i += 2;
                    }
                    _ if next < 0x80 => i += 2,
                    _ => {
                        let ch_len = line[i + 1..].chars().next().map_or(1, char::len_utf8);
                        i += 1 + ch_len;
                    }
                }
            }
            _ => i += 1,
        }
    }
}

/// True when `line` begins with `\[` (after optional whitespace) and leaves display math open at EOL.
fn opens_display_math(line: &str) -> bool {
    let trimmed = line.trim_start();
    if !trimmed.starts_with("\\[") {
        return false;
    }
    let mut open = false;
    scan_display_math_markers(trimmed, |is_open| open = is_open);
    open
}

fn first_display_math_marker(line: &str) -> Option<bool> {
    if !line.contains("\\[") && !line.contains("\\]") {
        return None;
    }
    let mut first = None;
    scan_display_math_markers(line, |is_open| {
        if first.is_none() {
            first = Some(is_open);
        }
    });
    first
}

/// Whether line `n` can fold, without scanning to the end of a heading (asked for every visible
/// line on each keystroke, so headings stop at the first line of content and environments use
/// O(log E) binary search on cached `envs::tokens`).
pub fn can_fold(d: &Doc, n: usize) -> bool {
    let lines = d.line_count();
    if n >= lines {
        return false;
    }
    let toks = super::envs::tokens(d);
    let vspans = verbatim_spans_from(&toks, lines);
    if in_verbatim(&vspans, n) {
        return false;
    }
    let heading_lv = with_line(d, n, |text| {
        text.trim_start()
            .starts_with('\\')
            .then(|| HEADING.captures(text).map(|h| level(&h[1])))
            .flatten()
    });
    let Some(lv) = heading_lv else {
        return fold_lines_with(d, n, &toks, &vspans).is_some();
    };
    for k in n + 1..lines {
        if in_verbatim(&vspans, k) {
            if with_line(d, k, |t| !t.trim().is_empty()) {
                return true;
            }
            continue;
        }
        let res = with_line(d, k, |t| {
            let trimmed = t.trim_start();
            if trimmed.starts_with('\\')
                && (HEADING.captures(t).is_some_and(|x| level(&x[1]) <= lv)
                    || END_DOCUMENT.is_match(t))
            {
                return Some(false);
            }
            if !trimmed.is_empty() {
                return Some(true);
            }
            None
        });
        if let Some(ans) = res {
            return ans;
        }
    }
    false
}

/// Counts net `\begin{name}` (+1) and `\end{name}` (-1) tokens on a single non-verbatim line,
/// returning `true` if `depth` ever drops to 0 on this line.
fn step_env_depth_on_line(line: &str, name: &str, depth: &mut usize) -> bool {
    if !line.contains("\\begin") && !line.contains("\\end") {
        return false;
    }
    let comment_byte = super::commands::comment_start(line)
        .map(|c| line.char_indices().nth(c).map_or(line.len(), |(b, _)| b));
    let active = match comment_byte {
        Some(b) => &line[..b],
        None => line,
    };
    let begin_pat = format!("\\begin{{{name}}}");
    let end_pat = format!("\\end{{{name}}}");
    let bytes = active.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let mut bs = 0;
        let start = i;
        while i < bytes.len() && bytes[i] == b'\\' {
            bs += 1;
            i += 1;
        }
        if bs % 2 == 0 {
            continue;
        }
        let tok_start = i - 1;
        let rest = &active[tok_start..];
        if rest.starts_with(&begin_pat) {
            *depth += 1;
            i = tok_start + begin_pat.len();
        } else if rest.starts_with(&end_pat) {
            *depth = depth.saturating_sub(1);
            i = tok_start + end_pat.len();
            if *depth == 0 {
                return true;
            }
        } else {
            // Skip escaped next byte if we didn't advance past the slash run.
            if i == start + bs && i < bytes.len() {
                i += 1;
            }
        }
    }
    false
}

/// Fast per-keystroke `can_fold` backed by the editor's incremental verbatim state (`ED-10`/`ED-12`),
/// avoiding whole-file `envs::tokens(d)` scans on normal edits in 20k-line files.
pub fn can_fold_fast(d: &Doc, n: usize, mut is_verbatim: impl FnMut(usize) -> bool) -> bool {
    let lines = d.line_count();
    if n >= lines {
        return false;
    }
    let first_byte = with_line(d, n, |t| t.trim_start().as_bytes().first().copied());
    if !matches!(first_byte, Some(b'\\' | b'%')) {
        return false;
    }
    if is_verbatim(n) {
        return false;
    }
    let text = d.line(n);
    let trimmed = text.trim_start();

    // 1. Section headings: stop at the first non-blank line or same/higher heading.
    if trimmed.starts_with('\\')
        && let Some(h) = HEADING.captures(&text)
    {
        let lv = level(&h[1]);
        for k in n + 1..lines {
            if is_verbatim(k) {
                if with_line(d, k, |t| !t.trim().is_empty()) {
                    return true;
                }
                continue;
            }
            let res = with_line(d, k, |t| {
                let tr = t.trim_start();
                if tr.starts_with('\\')
                    && (HEADING.captures(t).is_some_and(|x| level(&x[1]) <= lv)
                        || END_DOCUMENT.is_match(t))
                {
                    return Some(false);
                }
                if !tr.is_empty() {
                    return Some(true);
                }
                None
            });
            if let Some(ans) = res {
                return ans;
            }
        }
        return false;
    }

    // 2. Preamble (`\documentclass` .. `\begin{document}`).
    if trimmed.starts_with("\\documentclass") && DOCUMENTCLASS.is_match(&text) {
        let mut has_body = false;
        for k in n + 1..lines {
            if is_verbatim(k) {
                if with_line(d, k, |t| !t.trim().is_empty()) {
                    has_body = true;
                }
                continue;
            }
            let found_doc = with_line(d, k, |t| {
                let comment_b = super::commands::comment_start(t)
                    .map(|c| t.char_indices().nth(c).map_or(t.len(), |(b, _)| b));
                let active = match comment_b {
                    Some(b) => &t[..b],
                    None => t,
                };
                if active.contains("\\begin{document}") {
                    return Some(true);
                }
                if !t.trim().is_empty() {
                    has_body = true;
                }
                None
            });
            if found_doc == Some(true) {
                return has_body;
            }
        }
        return false;
    }

    // 3. Environments: resolve locally within 256 lines; fall back to `envs::tokens` only for
    // very long open environments visible on screen.
    if trimmed.starts_with("\\begin{")
        && let Some(b) = BEGIN.captures(&text)
        && &b[1] != "document"
    {
        let name = &b[1];
        let is_verb_env = super::commands::VERBATIM.contains(&name);
        if is_verb_env {
            let end_pat = format!("\\end{{{name}}}");
            let after_open = &text[b.get(0).unwrap().end()..];
            if after_open.contains(&end_pat) {
                return false;
            }
            let limit = lines.min(n + 256);
            for k in n + 1..limit {
                if with_line(d, k, |t| t.contains(&end_pat)) {
                    return k > n + 1;
                }
            }
            return if limit == lines {
                false
            } else {
                can_fold(d, n)
            };
        }
        let mut depth = 0usize;
        if step_env_depth_on_line(&text, name, &mut depth) || depth == 0 {
            return false;
        }
        let limit = lines.min(n + 256);
        for k in n + 1..limit {
            if is_verbatim(k) {
                continue;
            }
            let closed = with_line(d, k, |t| step_env_depth_on_line(t, name, &mut depth));
            if closed {
                return k > n + 1;
            }
        }
        return if limit == lines {
            false
        } else {
            can_fold(d, n)
        };
    }

    // 4. Display maths `\[ ... \]`.
    if opens_display_math(&text) {
        for k in n + 1..lines {
            if is_verbatim(k) {
                continue;
            }
            enum Step {
                Continue,
                Close,
                Abort,
            }
            let step = with_line(d, k, |t| {
                if t.trim_start().starts_with("\\end{document}") && END_DOCUMENT.is_match(t) {
                    return Step::Abort;
                }
                match first_display_math_marker(t) {
                    Some(false) => Step::Close,
                    Some(true) => Step::Abort,
                    None => Step::Continue,
                }
            });
            match step {
                Step::Close => return k > n + 1,
                Step::Abort => return false,
                Step::Continue => {}
            }
        }
        return false;
    }

    // 5. Comment runs.
    if is_comment(&text)
        && (n == 0 || is_verbatim(n - 1) || !with_line(d, n - 1, is_comment))
        && n + 1 < lines
        && !is_verbatim(n + 1)
        && with_line(d, n + 1, is_comment)
    {
        return true;
    }
    false
}

/// The lines (0-based, inclusive) a fold starting on line `n` hides, if it can fold.
pub fn fold_lines(d: &Doc, n: usize) -> Option<(usize, usize)> {
    let lines = d.line_count();
    if n >= lines {
        return None;
    }
    let toks = super::envs::tokens(d);
    let vspans = verbatim_spans_from(&toks, lines);
    fold_lines_with(d, n, &toks, &vspans)
}

fn fold_lines_with(
    d: &Doc,
    n: usize,
    toks: &[Token],
    vspans: &[(usize, usize)],
) -> Option<(usize, usize)> {
    let lines = d.line_count();
    if n >= lines || in_verbatim(vspans, n) {
        return None;
    }
    let text = d.line(n);
    let trimmed = text.trim_start();

    // 1. Section headings (skipping verbatim blocks).
    if trimmed.starts_with('\\')
        && let Some(h) = HEADING.captures(&text)
    {
        let lv = level(&h[1]);
        let mut end = lines - 1;
        for k in n + 1..lines {
            if in_verbatim(vspans, k) {
                continue;
            }
            let stop = with_line(d, k, |t| {
                let tr = t.trim_start();
                tr.starts_with('\\')
                    && (HEADING.captures(t).is_some_and(|x| level(&x[1]) <= lv)
                        || END_DOCUMENT.is_match(t))
            });
            if stop {
                end = k - 1;
                break;
            }
        }
        // Trailing blank lines stay out, so the fold ends at real content.
        while end > n && with_line(d, end, |t| t.trim().is_empty()) {
            end -= 1;
        }
        return (end > n).then_some((n + 1, end));
    }

    // 2. Preamble (`\documentclass` .. `\begin{document}`).
    if trimmed.starts_with("\\documentclass") && DOCUMENTCLASS.is_match(&text) {
        let doc_line = toks
            .iter()
            .find(|t| t.begin && t.name == "document" && t.line > n)?
            .line;
        let mut end = doc_line - 1;
        while end > n && with_line(d, end, |t| t.trim().is_empty()) {
            end -= 1;
        }
        return (end > n).then_some((n + 1, end));
    }

    // 3. Environments via O(log E) binary search on cached `envs::tokens`.
    if trimmed.starts_with("\\begin{")
        && let Some(b) = BEGIN.captures(&text)
        && &b[1] != "document"
    {
        let name = &b[1];
        let idx = toks.partition_point(|t| t.line < n);
        for t in &toks[idx..] {
            if t.line != n {
                break;
            }
            if t.begin && t.name == name {
                let end_line = toks[t.partner?].line;
                // The \end line stays visible.
                return (end_line > n + 1).then_some((n + 1, end_line - 1));
            }
        }
        return None;
    }

    // 4. Display maths `\[ ... \]` (no arbitrary line cap, skipping verbatim blocks).
    if opens_display_math(&text) {
        for k in n + 1..lines {
            if in_verbatim(vspans, k) {
                continue;
            }
            enum Step {
                Continue,
                Close,
                Abort,
            }
            let step = with_line(d, k, |t| {
                if t.trim_start().starts_with("\\end{document}") && END_DOCUMENT.is_match(t) {
                    return Step::Abort;
                }
                match first_display_math_marker(t) {
                    Some(false) => Step::Close,
                    Some(true) => Step::Abort,
                    None => Step::Continue,
                }
            });
            match step {
                Step::Close => return (k > n + 1).then_some((n + 1, k - 1)),
                Step::Abort => return None,
                Step::Continue => {}
            }
        }
        return None;
    }

    // 5. Comment runs (skipping verbatim blocks, e.g. MATLAB/Erlang `%` comments in `minted`).
    if is_comment(&text)
        && (n == 0 || in_verbatim(vspans, n - 1) || !with_line(d, n - 1, is_comment))
    {
        let mut last = n;
        while last + 1 < lines
            && !in_verbatim(vspans, last + 1)
            && with_line(d, last + 1, is_comment)
        {
            last += 1;
        }
        return (last > n).then_some((n + 1, last));
    }
    None
}

/// Collects every foldable range `(start_line, last_hidden_line)` (0-based, inclusive) in a single
/// O(N) pass over `d` (`ED-12`), covering preamble, environments, headings, `\[...\]`, and comment
/// runs while skipping verbatim interiors.
pub fn fold_all(d: &Doc) -> Vec<(usize, usize)> {
    let lines = d.line_count();
    if lines == 0 {
        return Vec::new();
    }
    let toks = super::envs::tokens(d);
    let vspans = verbatim_spans_from(&toks, lines);
    let doc_begin_line = toks
        .iter()
        .find(|t| t.begin && t.name == "document")
        .map(|t| t.line);

    let mut out: Vec<(usize, usize)> = Vec::new();

    // O(E) environment folds directly from paired tokens (skipping `\begin{document}`).
    let mut env_lines_seen: HashSet<usize> = HashSet::new();
    for t in toks.iter() {
        if !t.begin || t.name == "document" || !env_lines_seen.insert(t.line) {
            continue;
        }
        let Some(p) = t.partner else {
            continue;
        };
        let end_line = toks[p].line;
        if end_line <= t.line + 1 {
            continue;
        }
        let matches_begin = with_line(d, t.line, |line| {
            line.trim_start().starts_with("\\begin{")
                && BEGIN.captures(line).is_some_and(|b| b[1] == t.name)
        });
        if matches_begin {
            out.push((t.line, end_line - 1));
        }
    }

    // Single O(N) sweep for headings, preamble, `\[...\]`, and comment runs.
    let mut heading_stack: Vec<(usize, usize)> = Vec::new();
    let mut docclass_lines: Vec<usize> = Vec::new();
    let mut open_display_math: Option<usize> = None;
    let mut comment_start: Option<usize> = None;
    let mut last_nonblank: Option<usize> = None;
    let mut v_idx = 0usize;

    for k in 0..lines {
        while v_idx < vspans.len() && vspans[v_idx].1 < k {
            v_idx += 1;
        }
        let in_verb = v_idx < vspans.len() && k >= vspans[v_idx].0;
        if in_verb {
            if let Some(cs) = comment_start.take()
                && k - 1 > cs
            {
                out.push((cs, k - 1));
            }
            if with_line(d, k, |t| !t.trim().is_empty()) {
                last_nonblank = Some(k);
            }
            continue;
        }

        if doc_begin_line == Some(k) {
            if let Some(end) = last_nonblank {
                for dc in docclass_lines.drain(..) {
                    if end > dc {
                        out.push((dc, end));
                    }
                }
            } else {
                docclass_lines.clear();
            }
        }

        enum LineEvent {
            Blank,
            Comment,
            EndDocument,
            Heading(usize),
            DocClass,
            DisplayOpen,
            DisplayMarker(bool),
            Other,
        }

        let event = with_line(d, k, |line| {
            let trimmed = line.trim_start();
            if trimmed.is_empty() {
                return LineEvent::Blank;
            }
            if trimmed.starts_with('%') {
                return LineEvent::Comment;
            }
            if trimmed.starts_with('\\') {
                if trimmed.starts_with("\\end{document}") && END_DOCUMENT.is_match(line) {
                    return LineEvent::EndDocument;
                }
                if let Some(h) = HEADING.captures(line) {
                    return LineEvent::Heading(level(&h[1]));
                }
                if trimmed.starts_with("\\documentclass") && DOCUMENTCLASS.is_match(line) {
                    return LineEvent::DocClass;
                }
            }
            if open_display_math.is_none() && opens_display_math(line) {
                return LineEvent::DisplayOpen;
            }
            if let Some(first) = first_display_math_marker(line) {
                return LineEvent::DisplayMarker(first);
            }
            LineEvent::Other
        });

        // Close any active comment run when a non-comment line arrives.
        if !matches!(event, LineEvent::Comment)
            && let Some(cs) = comment_start.take()
            && k - 1 > cs
        {
            out.push((cs, k - 1));
        }

        match event {
            LineEvent::Blank => {}
            LineEvent::Comment => {
                if comment_start.is_none() {
                    comment_start = Some(k);
                }
                last_nonblank = Some(k);
            }
            LineEvent::EndDocument => {
                if let Some(end) = last_nonblank {
                    while let Some((_, start)) = heading_stack.pop() {
                        if end > start {
                            out.push((start, end));
                        }
                    }
                } else {
                    heading_stack.clear();
                }
                open_display_math = None;
                last_nonblank = Some(k);
            }
            LineEvent::Heading(lv) => {
                if let Some(end) = last_nonblank {
                    while heading_stack
                        .last()
                        .is_some_and(|&(top_lv, _)| top_lv >= lv)
                    {
                        let (_, start) = heading_stack.pop().unwrap();
                        if end > start {
                            out.push((start, end));
                        }
                    }
                } else {
                    while heading_stack
                        .last()
                        .is_some_and(|&(top_lv, _)| top_lv >= lv)
                    {
                        heading_stack.pop();
                    }
                }
                heading_stack.push((lv, k));
                last_nonblank = Some(k);
            }
            LineEvent::DocClass => {
                if doc_begin_line.is_some_and(|db| k < db) {
                    docclass_lines.push(k);
                }
                last_nonblank = Some(k);
            }
            LineEvent::DisplayOpen => {
                open_display_math = Some(k);
                last_nonblank = Some(k);
            }
            LineEvent::DisplayMarker(is_open) => {
                if let Some(start) = open_display_math.take() {
                    if !is_open && k > start + 1 {
                        out.push((start, k - 1));
                    } else if is_open && with_line(d, k, opens_display_math) {
                        open_display_math = Some(k);
                    }
                }
                last_nonblank = Some(k);
            }
            LineEvent::Other => {
                last_nonblank = Some(k);
            }
        }
    }

    if let Some(cs) = comment_start
        && lines - 1 > cs
    {
        out.push((cs, lines - 1));
    }
    if let Some(end) = last_nonblank {
        while let Some((_, start)) = heading_stack.pop() {
            if end > start {
                out.push((start, end));
            }
        }
    }

    out.sort_unstable();
    out.dedup_by_key(|f| f.0);
    out
}

/// Folded ranges of one file, as characters `(end of the first line, end of the last hidden line)`.
#[derive(Default, Clone)]
pub struct Folds(pub Vec<(usize, usize)>);

impl Folds {
    /// Moves the folds with the text (`d` as it is after the changes). A fold whose range
    /// collapsed, or whose ends are no longer at line ends (its last line was joined to the next
    /// heading), opens. Returns whether any fold moved or opened, so line heights can take the
    /// incremental path when an edit left the folds alone (`E-11`).
    pub fn map(&mut self, journal: &[super::buffer::ChangeSet], d: &Doc) -> bool {
        let mut changed = false;
        for f in &mut self.0 {
            let mapped = (
                Doc::map_through(journal, f.0, 1),
                Doc::map_through(journal, f.1, -1),
            );
            if *f != mapped {
                changed = true;
                *f = mapped;
            }
        }
        let at_end = |p: usize| p <= d.len() && d.line_end(d.line_of(p)) == p;
        let before = self.0.len();
        self.0.retain(|f| f.1 > f.0 && at_end(f.0) && at_end(f.1));
        changed || self.0.len() != before
    }

    /// Folds the block starting on line `n`; false when it can't fold or already is.
    pub fn fold(&mut self, d: &Doc, n: usize) -> bool {
        let Some((_, last)) = fold_lines(d, n) else {
            return false;
        };
        let range = (d.line_end(n), d.line_end(last));
        if self.0.iter().any(|f| f.0 == range.0) {
            return false;
        }
        self.0.push(range);
        self.0.sort();
        true
    }

    /// Folds every foldable block in `d` in a single O(N) pass (`ED-12`), preserving any
    /// already-folded ranges at the same start offset.
    pub fn fold_all(&mut self, d: &Doc) {
        let mut existing: HashSet<usize> = self.0.iter().map(|f| f.0).collect();
        for (start, last) in fold_all(d) {
            let from = d.line_end(start);
            if existing.insert(from) {
                self.0.push((from, d.line_end(last)));
            }
        }
        self.0.sort();
    }

    /// Unfolds what starts on line `n`; false when nothing does.
    pub fn unfold_line(&mut self, d: &Doc, n: usize) -> bool {
        let at = d.line_end(n);
        let before = self.0.len();
        self.0.retain(|f| f.0 != at);
        self.0.len() != before
    }

    /// The fold starting at the end of line `n`.
    pub fn starting(&self, d: &Doc, n: usize) -> Option<(usize, usize)> {
        let at = d.line_end(n);
        // `self.0` is sorted by start (every mutation sorts or preserves order).
        let i = self.0.partition_point(|f| f.0 < at);
        self.0.get(i).copied().filter(|f| f.0 == at)
    }

    /// Opens every fold that hides `pos`, so a cursor put there (a search hit, go to line) shows.
    pub fn reveal(&mut self, pos: usize) {
        self.0.retain(|f| !(pos > f.0 && pos <= f.1));
    }

    /// For each line, whether a fold hides it.
    pub fn hidden(&self, d: &Doc) -> Vec<bool> {
        let mut h = vec![false; d.line_count()];
        for &(from, to) in &self.0 {
            let (a, b) = (d.line_of(from) + 1, d.line_of(to));
            for x in h.iter_mut().take(b + 1).skip(a) {
                *x = true;
            }
        }
        h
    }

    /// The first lines of the folds, 1-based, for the session.
    pub fn lines(&self, d: &Doc) -> Vec<usize> {
        self.0.iter().map(|f| d.line_of(f.0) + 1).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hidden(text: &str, line: usize) -> Option<String> {
        let d = Doc::new(text);
        fold_lines(&d, line - 1)
            .map(|(a, b)| (a..=b).map(|n| d.line(n)).collect::<Vec<_>>().join("\n"))
    }

    // folding.test.ts
    #[test]
    fn folds_sections_environments_and_comments() {
        let doc = "\\section{A}\ntext\n\\subsection{B}\nmore\n\n\\section{C}\nend";
        assert_eq!(
            hidden(doc, 1).as_deref(),
            Some("text\n\\subsection{B}\nmore")
        );
        assert_eq!(hidden(doc, 3).as_deref(), Some("more"));
        let nested = "\\begin{a}\n\\begin{a}\nx\n\\end{a}\n\\end{a}";
        assert_eq!(
            hidden(nested, 1).as_deref(),
            Some("\\begin{a}\nx\n\\end{a}")
        );
        assert_eq!(
            hidden("% a\n% b\n% c\ntext", 1).as_deref(),
            Some("% b\n% c")
        );
        assert_eq!(hidden("\\begin{document}\nx\n\\end{document}", 1), None);
        // A commented \end inside doesn't end the fold.
        assert_eq!(
            hidden("\\begin{a}\nx\n% \\end{a}\ny\n\\end{a}", 1).as_deref(),
            Some("x\n% \\end{a}\ny")
        );
    }

    #[test]
    fn joining_a_folds_last_line_to_the_next_heading_opens_it() {
        let mut d = Doc::new("\\section{A}\na\n\\section{B}");
        let mut f = Folds::default();
        assert!(f.fold(&d, 0));
        assert!(can_fold(&d, 0) && !can_fold(&d, 2));
        // Backspace at the start of \section{B}.
        d.selection = super::super::buffer::Selection::cursor(14);
        d.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change::delete(
                13, 14,
            )]),
            super::super::buffer::Selection::cursor(13),
            super::super::buffer::EditKind::Other,
        );
        let journal = std::mem::take(&mut d.journal);
        f.map(&journal, &d);
        assert!(f.0.is_empty());
    }

    #[test]
    fn folds_follow_edits_and_hide_lines() {
        let mut d = Doc::new("x\n\\section{A}\na\nb\n\\section{B}");
        let mut f = Folds::default();
        assert!(f.fold(&d, 1));
        assert_eq!(f.hidden(&d), [false, false, true, true, false]);
        // A line typed above moves the fold down.
        let journal_from = d.journal.len();
        d.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change::insert(
                0, "new\n",
            )]),
            super::super::buffer::Selection::cursor(0),
            super::super::buffer::EditKind::Other,
        );
        f.map(&d.journal[journal_from..], &d);
        assert_eq!(f.lines(&d), [3]);
        assert!(f.unfold_line(&d, 2));
        assert!(f.0.is_empty());
    }

    #[test]
    fn ed12_preamble_display_math_and_verbatim_safe_folds() {
        let src = "\
\\documentclass[11pt]{article}
\\usepackage{amsmath}
\\usepackage{graphicx}

\\begin{document}
\\section{Intro}
\\begin{minted}{matlab}
% MATLAB comment 1
% MATLAB comment 2
\\section{Fake Heading}
\\end{document}
\\end{minted}
\\[
  E = mc^2
\\]
\\[ x = 1 \\]
% real comment 1
% real comment 2
\\section{Next}
body
\\end{document}";
        let d = Doc::new(src);

        // Preamble folds lines 1..=2 (trimming blank line 3 before `\begin{document}` on line 4).
        assert_eq!(fold_lines(&d, 0), Some((1, 2)));
        assert!(can_fold(&d, 0));

        // `\section{Intro}` (line 5) skips fake heading & fake `\end{document}` inside minted,
        // folding all the way to line 17 (right before `\section{Next}` on line 18).
        assert_eq!(fold_lines(&d, 5), Some((6, 17)));

        // `\begin{minted}` (line 6) folds lines 7..=10 (keeping `\end{minted}` on line 11 visible).
        assert_eq!(verbatim_spans(&d), vec![(7, 10)]);
        assert_eq!(fold_lines(&d, 6), Some((7, 10)));

        // Inside `minted`, MATLAB `%` comments and fake `\section` MUST NOT fold.
        assert_eq!(fold_lines(&d, 7), None);
        assert!(!can_fold(&d, 7));
        assert_eq!(fold_lines(&d, 9), None);
        assert!(!can_fold(&d, 9));

        // Multi-line `\[ ... \]` (lines 12..=14) folds line 13; single-line `\[ x = 1 \]` (line 15) does not.
        assert_eq!(fold_lines(&d, 12), Some((13, 13)));
        assert!(can_fold(&d, 12));
        assert_eq!(fold_lines(&d, 15), None);
        assert!(!can_fold(&d, 15));

        // Real `%` comment run (lines 16..=17) folds line 17.
        assert_eq!(fold_lines(&d, 16), Some((17, 17)));

        // Single-pass `fold_all` matches line-by-line `fold_lines` 100%!
        let expected: Vec<(usize, usize)> = (0..d.line_count())
            .filter_map(|k| fold_lines(&d, k).map(|(_, last)| (k, last)))
            .collect();
        assert_eq!(fold_all(&d), expected);

        let mut f = Folds::default();
        f.fold_all(&d);
        assert_eq!(f.0.len(), expected.len());
    }

    #[test]
    fn ed12_display_math_has_no_120_line_cap_and_20k_line_fold_all_is_fast() {
        // 150-line display math block (> 120 lines) folds cleanly.
        let mut long_math = String::from("\\[\n");
        for i in 0..150 {
            long_math.push_str(&format!("  x_{i} = {i} \\\\\n"));
        }
        long_math.push_str("\\]\n");
        let dm = Doc::new(&long_math);
        assert_eq!(fold_lines(&dm, 0), Some((1, 150)));
        assert_eq!(fold_all(&dm), vec![(0, 150)]);

        // 20,000-line document with sections, nested environments, display math, and comments.
        let mut big = String::with_capacity(400_000);
        big.push_str("\\documentclass{article}\n\\usepackage{amsmath}\n\\begin{document}\n");
        for sec in 0..400 {
            big.push_str(&format!("\\section{{Sec {sec}}}\n"));
            big.push_str("% c1\n% c2\n");
            big.push_str("\\begin{itemize}\n");
            for _ in 0..40 {
                big.push_str("  \\item text line\n");
            }
            big.push_str("\\end{itemize}\n");
            big.push_str("\\[\n  a = b\n\\]\n");
        }
        big.push_str("\\end{document}\n");
        let d = Doc::new(&big);
        assert!(d.line_count() >= 19_000, "lines = {}", d.line_count());

        let t0 = std::time::Instant::now();
        let all = fold_all(&d);
        let elapsed = t0.elapsed();
        // Preamble (1) + 400 * (section + comment + itemize + display math) = 1601 folds.
        assert_eq!(all.len(), 1 + 400 * 4);
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "20k-line fold_all took {elapsed:?}"
        );
    }
}
