//! Is the cursor in maths, and which maths (editor/mathContext.ts and writing/math.ts)? Used to
//! rank completions and for the live preview. LaTeX maths can't span a blank line, so the scan
//! starts at the paragraph's first line and stays cheap. Positions are chars.

use crate::editor::buffer::Doc;
use regex::Regex;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::LazyLock;

/// Environments whose content is maths.
pub const MATH_ENVS: &[&str] = &[
    "equation",
    "equation*",
    "align",
    "align*",
    "aligned",
    "alignat",
    "alignat*",
    "alignedat",
    "gather",
    "gather*",
    "gathered",
    "multline",
    "multline*",
    "multlined",
    "flalign",
    "flalign*",
    "eqnarray",
    "eqnarray*",
    "displaymath",
    "math",
    "split",
    "cases",
    "cases*",
    "dcases",
    "dcases*",
    "rcases",
    "rcases*",
    "drcases",
    "drcases*",
    "array",
    "matrix",
    "matrix*",
    "pmatrix",
    "pmatrix*",
    "bmatrix",
    "bmatrix*",
    "vmatrix",
    "vmatrix*",
    "Vmatrix",
    "Vmatrix*",
    "Bmatrix",
    "Bmatrix*",
    "smallmatrix",
    "smallmatrix*",
];

/// Commands whose braced argument is ordinary text even inside maths.
const TEXT_COMMANDS: &[&str] = &[
    "text",
    "textrm",
    "textbf",
    "textit",
    "textsf",
    "texttt",
    "textnormal",
    "textup",
    "textsl",
    "textsc",
    "mbox",
    "hbox",
    "intertext",
    "shortintertext",
    "label",
    "ref",
    "eqref",
    "cref",
    "Cref",
    "cite",
    "tag",
];

/// `\begin{Name}` or `\end{Name}` at the start of `s`: `(is_begin, name, length in chars)`.
/// A hand-written stand-in for the former `BEGIN`/`END` regexes, so no `String` is built per `\`.
fn env_prefix(s: &[char]) -> Option<(bool, String, usize)> {
    let begin = s.starts_with(&['\\', 'b', 'e', 'g', 'i', 'n']);
    if !begin && !s.starts_with(&['\\', 'e', 'n', 'd']) {
        return None;
    }
    let mut j = if begin { 6 } else { 4 };
    if s.get(j) != Some(&'{') {
        return None;
    }
    j += 1;
    let name_start = j;
    while j < s.len() && s[j].is_ascii_alphabetic() {
        j += 1;
    }
    if j == name_start {
        return None;
    }
    if s.get(j) == Some(&'*') {
        j += 1;
    }
    if s.get(j) != Some(&'}') {
        return None;
    }
    Some((begin, s[name_start..j].iter().collect(), j + 1))
}

/// Length of the `TEXT_COMMANDS` match at the start of `s` (the `\` and the name), if any.
fn text_command_len(s: &[char]) -> Option<usize> {
    let rest = s.get(1..)?;
    let mut best: Option<usize> = None;
    for name in TEXT_COMMANDS {
        if rest.len() >= name.len() && rest[..name.len()].iter().copied().eq(name.chars()) {
            let after = rest.get(name.len()).copied();
            // `\b` is Unicode-aware: a letter (any script) or `_` after the name means this is
            // a longer command name.
            if after.is_none_or(|c| !(c.is_alphanumeric() || c == '_')) {
                best = Some(best.map_or(name.len(), |b: usize| b.max(name.len())));
            }
        }
    }
    best.map(|b| b + 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Inline,
    Display,
    Env,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub kind: Kind,
    /// How it was opened: `$`, `$$`, `\(`, `\[` or `begin`.
    pub open: &'static str,
    pub env: Option<String>,
    /// Start of the opening delimiter.
    pub from: usize,
    /// Where the maths itself starts, after the delimiter.
    pub content_from: usize,
}

const MAX_LINES: usize = 120;

/// BFS depth cap for selective transitive macro preludes (`WR-1`).
pub const MAX_MACRO_DEPTH: usize = 8;
/// Maximum macros included in a single formula's prelude (`WR-1`).
pub const MAX_PRELUDE_MACROS: usize = 64;
/// Maximum pre-expansion passes for default-arg and paired-delimiter macros (`WR-1`).
pub const MAX_EXPAND_ROUNDS: usize = 8;
/// Maximum output byte length during macro pre-expansion (`WR-1`).
pub const MAX_EXPAND_BYTES: usize = 16 * 1024;

/// The index of the first unescaped `%` in `line`, if any.
fn comment_at(line: &[char]) -> Option<usize> {
    let mut i = 0;
    while i < line.len() {
        if line[i] == '\\' {
            i += 2;
            continue;
        }
        if line[i] == '%' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Appends `chars` to `dst` with everything from an unescaped `%` on blanked to spaces, so
/// offsets stay aligned with the source line (the old `without_comment` without its clones).
fn extend_without_comment(dst: &mut Vec<char>, chars: impl Iterator<Item = char>) {
    let mut escaped = false;
    let mut in_comment = false;
    for c in chars {
        if in_comment {
            dst.push(' ');
        } else if escaped {
            dst.push(c);
            escaped = false;
        } else if c == '\\' {
            dst.push(c);
            escaped = true;
        } else if c == '%' {
            dst.push(' ');
            in_comment = true;
        } else {
            dst.push(c);
        }
    }
}

pub fn context_at(d: &Doc, pos: usize) -> Option<Context> {
    let pos = pos.min(d.len());
    let n = d.line_of(pos);
    let col = pos - d.line_start(n);
    // A cursor inside a comment is not in maths, whatever the line above says.
    let typed: Vec<char> = d
        .rope
        .line(n)
        .chars()
        .take(col.min(d.line_len(n)))
        .collect();
    if comment_at(&typed).is_some() {
        return None;
    }
    let mut first = n;
    let blank = |k: usize| d.rope.line(k).chars().all(char::is_whitespace);
    while first > 0 && n - first < MAX_LINES && !blank(first - 1) {
        first -= 1;
    }
    let base = d.line_start(first);
    let mut src: Vec<char> = Vec::new();
    for k in first..=n {
        let line_start = d.line_start(k);
        let visible = d.line_len(k);
        let limit = if k == n { col.min(visible) } else { visible };
        extend_without_comment(&mut src, d.rope.line(k).chars().take(limit));
        if k < n {
            // Preserve the exact line-break length from `d.rope` (`\r\n` is 2 chars, `\n` is 1)
            // so `base + i` matches `d`'s char offsets on CRLF files (`BUG-035`).
            let eol_start = line_start + visible;
            let eol_end = d.line_start(k + 1);
            if eol_end > eol_start {
                src.extend(d.rope.slice(eol_start..eol_end).chars());
            } else {
                src.push('\n');
            }
        }
    }

    let mut cur: Option<Context> = None;
    // Nesting depth for identical math environments (e.g. `\begin{pmatrix}` inside `pmatrix`).
    let mut env_depth = 0usize;
    // Brace depth inside a \text{…} / \intertext{…} within maths; > 0 means "in text".
    let mut text_depth = 0usize;
    let mut pending_text = false;
    // Nested inline math (`$...$` or `\(...\)`) inside `\text{...}` (`WR-2`).
    let mut inner_ctx: Option<Context> = None;
    let open = |o: &'static str, i: usize, len: usize, env: Option<String>| Context {
        kind: match o {
            "$" | "\\(" => Kind::Inline,
            "begin" => Kind::Env,
            _ => Kind::Display,
        },
        open: o,
        env,
        from: base + i,
        content_from: base + i + len,
    };
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        if c == '\\' {
            let window = &src[i..(i + 40).min(src.len())];
            let next = src.get(i + 1).copied();
            if text_depth > 0 {
                // Inside `\text{...}`: handle nested `\(...\)` without disturbing outer math.
                if next == Some('(') && inner_ctx.is_none() {
                    inner_ctx = Some(open("\\(", i, 2, None));
                } else if next == Some(')') && inner_ctx.as_ref().is_some_and(|ic| ic.open == "\\(")
                {
                    inner_ctx = None;
                }
                i += 2;
                continue;
            }
            let o = cur.as_ref().map(|c| c.open);
            if next == Some('(') && cur.is_none() {
                cur = Some(open("\\(", i, 2, None));
            } else if next == Some(')') && o == Some("\\(") {
                cur = None;
            } else if next == Some('[') && cur.is_none() {
                cur = Some(open("\\[", i, 2, None));
            } else if next == Some(']') && o == Some("\\[") {
                cur = None;
            } else {
                if let Some((true, name, len)) = env_prefix(window)
                    && MATH_ENVS.contains(&name.as_str())
                {
                    if cur.is_none() {
                        cur = Some(open("begin", i, len, Some(name)));
                        env_depth = 0;
                        i += len;
                        continue;
                    } else if cur.as_ref().is_some_and(|c| {
                        c.open == "begin" && c.env.as_deref() == Some(name.as_str())
                    }) {
                        env_depth += 1;
                        i += len;
                        continue;
                    }
                }
                if let Some((false, name, len)) = env_prefix(window)
                    && cur.as_ref().is_some_and(|c| {
                        c.open == "begin" && c.env.as_deref() == Some(name.as_str())
                    })
                {
                    if env_depth > 0 {
                        env_depth -= 1;
                    } else {
                        cur = None;
                    }
                    i += len;
                    continue;
                }
                if cur.is_some()
                    && let Some(len) = text_command_len(window)
                {
                    pending_text = true;
                    i += len;
                    continue;
                }
            }
            pending_text = false;
            i += 2; // also skips \$, \%, \\ and friends
            continue;
        }
        if cur.is_some() && c == '{' {
            if text_depth > 0 {
                text_depth += 1;
            } else if pending_text {
                text_depth = 1;
                pending_text = false;
            }
        } else if cur.is_some() && c == '}' && text_depth > 0 {
            text_depth -= 1;
            if text_depth == 0 {
                inner_ctx = None;
            }
        } else if !c.is_ascii_whitespace() && c != '[' && c != '*' && pending_text {
            pending_text = false; // an optional argument or `*` may sit between, anything else cancels
        }
        if c == '$' {
            if text_depth > 0 {
                // Inside `\text{...}`: `$` toggles nested inline math without closing outer math.
                if src.get(i + 1) == Some(&'$') {
                    i += 2;
                    continue;
                }
                match inner_ctx.as_ref().map(|ic| ic.open) {
                    Some("$") => inner_ctx = None,
                    None => inner_ctx = Some(open("$", i, 1, None)),
                    _ => {}
                }
                i += 1;
                continue;
            }
            if src.get(i + 1) == Some(&'$') {
                match cur.as_ref().map(|c| c.open) {
                    Some("$$") => cur = None,
                    None => cur = Some(open("$$", i, 2, None)),
                    _ => {}
                }
                i += 2;
                continue;
            }
            match cur.as_ref().map(|c| c.open) {
                Some("$") => cur = None,
                None => cur = Some(open("$", i, 1, None)),
                _ => {}
            }
        }
        i += 1;
    }
    if text_depth == 0 { cur } else { inner_ctx }
}

pub fn in_math(d: &Doc, pos: usize) -> bool {
    context_at(d, pos).is_some()
}

/// Counts consecutive `\` characters immediately preceding `pos` on its line.
fn preceding_backslashes(d: &Doc, pos: usize) -> usize {
    let at = d.line_of(pos);
    let start = d.line_start(at);
    let mut p = pos;
    let mut count = 0;
    while p > start && d.rope.char(p - 1) == '\\' {
        count += 1;
        p -= 1;
    }
    count
}

/// Where the maths that `ctx` opened ends: the start and end of its closing delimiter.
pub fn closing_of(d: &Doc, ctx: &Context, pos: usize) -> Option<(usize, usize)> {
    let pos = pos.min(d.len());
    let closer: Vec<char> = match ctx.open {
        "$" => "$".into(),
        "$$" => "$$".into(),
        "\\(" => "\\)".into(),
        "\\[" => "\\]".into(),
        _ => format!("\\end{{{}}}", ctx.env.clone().unwrap_or_default()),
    }
    .chars()
    .collect();
    let opener: Option<Vec<char>> = (ctx.open == "begin").then(|| {
        format!("\\begin{{{}}}", ctx.env.clone().unwrap_or_default())
            .chars()
            .collect()
    });
    let at = d.line_of(pos);
    let mut last = at;
    while last + 1 < d.line_count() && last - at < MAX_LINES && !d.line(last + 1).trim().is_empty()
    {
        last += 1;
    }
    let tail: Vec<char> = d.slice(pos, d.line_end(last)).chars().collect();
    let bs = preceding_backslashes(d, pos);
    // If the caret splits the closing delimiter itself (e.g. `\(x \|)` or `$$x $|$`), return that
    // closer directly instead of skipping past it into unrelated following math.
    if closer.first() == Some(&'\\') && bs % 2 == 1 && pos > ctx.content_from {
        let rest = &closer[1..];
        if tail.starts_with(rest) {
            return Some((pos - 1, pos - 1 + closer.len()));
        }
    } else if closer == ['$', '$']
        && bs.is_multiple_of(2)
        && pos > ctx.content_from
        && d.rope.char(pos - 1) == '$'
        && preceding_backslashes(d, pos - 1).is_multiple_of(2)
        && tail.first() == Some(&'$')
    {
        return Some((pos - 1, pos + 1));
    }
    // If an odd number of backslashes precede `pos`, `tail[0]` is escaped (e.g. `\$` or `\\)`).
    let mut i = if bs % 2 == 1 { 1 } else { 0 };
    let track_text = ctx.open != "begin";
    let mut env_depth = 0usize;
    let mut text_depth = 0usize;
    let mut pending_text = false;
    while i < tail.len() {
        let c = tail[i];
        if c == '\\' {
            if let Some(op) = &opener
                && tail[i..].starts_with(op)
            {
                env_depth += 1;
                i += op.len();
                continue;
            }
            if (text_depth == 0 || !track_text) && tail[i..].starts_with(&closer) {
                if env_depth > 0 {
                    env_depth -= 1;
                    i += closer.len();
                    continue;
                }
                return Some((pos + i, pos + i + closer.len()));
            }
            if track_text && text_depth == 0 {
                let window = &tail[i..(i + 40).min(tail.len())];
                if let Some(len) = text_command_len(window) {
                    pending_text = true;
                    i += len;
                    continue;
                }
            }
            pending_text = false;
            i += 2; // \$, \%, \\ and other escapes
            continue;
        }
        if c == '%' {
            match tail[i..].iter().position(|ch| *ch == '\n' || *ch == '\r') {
                Some(nl) => i += nl + 1,
                None => break,
            }
            continue;
        }
        if track_text {
            if c == '{' {
                if text_depth > 0 {
                    text_depth += 1;
                } else if pending_text {
                    text_depth = 1;
                    pending_text = false;
                }
            } else if c == '}' && text_depth > 0 {
                text_depth -= 1;
            } else if !c.is_ascii_whitespace() && c != '[' && c != '*' && pending_text {
                pending_text = false;
            }
        }
        if c == '$' && text_depth == 0 {
            if closer == ['$'] && tail.get(i + 1) == Some(&'$') {
                // Skip `$$` pair so the second `$` isn't mistaken for a single closing `$`.
                i += 2;
                continue;
            }
            if tail[i..].starts_with(&closer) {
                return Some((pos + i, pos + i + closer.len()));
            }
        }
        i += 1;
    }
    None
}

/// Environments rendered as plain maths, without the environment around them.
const MATH_ONLY: &[&str] = &["equation", "equation*", "displaymath", "math"];

fn katex_env(env: &str) -> Option<&'static str> {
    Some(match env {
        "align" | "align*" | "flalign" | "flalign*" | "alignat" | "alignat*" | "eqnarray"
        | "eqnarray*" => "aligned",
        "gather" | "gather*" | "multline" | "multline*" | "multlined" => "gathered",
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub from: usize,
    pub to: usize,
    pub tex: String,
    /// Untrimmed TeX keeping a trailing command at the cursor (such as a user macro `\R` or a
    /// command still being typed like `\al`). `render_live` tries `raw_tex` first and falls back
    /// to `tex` inside a single worker job (`WR-2`).
    pub raw_tex: Option<String>,
    pub display: bool,
    /// The caret's row of a multi-row environment (`align`, `gather`, …), for previewing a tall
    /// block one row at a time.
    pub row: Option<Row>,
}

/// One row of a multi-row maths environment, ready to render on its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Empty when the caret is in an `\intertext{…}` line, which has no maths to show.
    pub tex: String,
    /// 1-based.
    pub index: usize,
    pub count: usize,
}

/// Environments whose rows split at `\\`. `alignat` is left out: its column count argument
/// can't be repeated per row.
const ROW_ENVS: &[&str] = &[
    "align",
    "align*",
    "flalign",
    "flalign*",
    "gather",
    "gather*",
    "eqnarray",
    "eqnarray*",
    "multline",
    "multline*",
];

/// The top-level rows of an environment body as byte ranges: split at `\\` (with its `*` and
/// `[length]`) and around `\intertext{…}` / `\shortintertext{…}`, but never inside braces, a
/// nested environment or a `%` comment.
fn rows(body: &str) -> Vec<std::ops::Range<usize>> {
    let b = body.as_bytes();
    let (mut out, mut start, mut depth, mut env, mut i) = (Vec::new(), 0, 0i32, 0i32, 0);
    while i < b.len() {
        match b[i] {
            b'%' => {
                i = body[i..].find('\n').map_or(b.len(), |n| i + n);
                continue;
            }
            b'{' => depth += 1,
            // A stray `}` (or `\end` without `\begin`) must not push the counters negative: then
            // no `\\` would ever split a row and a whole align block would preview as one row.
            b'}' => depth = (depth - 1).max(0),
            b'\\' if b.get(i + 1) == Some(&b'\\') => {
                if depth == 0 && env == 0 {
                    out.push(start..i);
                    let mut j = skip_ws(body, i + 2);
                    if b.get(j) == Some(&b'*') {
                        j = skip_ws(body, j + 1);
                    }
                    if let Some((_, after)) = bracketed(body, j) {
                        j = after;
                    }
                    start = j;
                    i = j;
                    continue;
                }
                i += 2;
                continue;
            }
            b'\\' => {
                if let Some((cmd, end)) = read_control_word(body, i) {
                    match cmd {
                        "\\begin" => env += 1,
                        "\\end" => env = (env - 1).max(0),
                        "\\intertext" | "\\shortintertext" if depth == 0 && env == 0 => {
                            if let Some((_, after)) = braced(body, skip_ws(body, end)) {
                                // Right after a `\\` there is no row before the text.
                                if !body[start..i].trim().is_empty() {
                                    out.push(start..i);
                                }
                                out.push(i..after);
                                start = after;
                                i = after;
                                continue;
                            }
                        }
                        _ => {}
                    }
                    i = end;
                    continue;
                }
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(start..b.len());
    // A trailing `\\` leaves an empty last row; empty rows elsewhere still count, as LaTeX's do.
    if out.len() > 1 && body[out[out.len() - 1].clone()].trim().is_empty() {
        out.pop();
    }
    out
}

/// The caret's row (`caret` is a byte offset into `body`) when `ctx` is a multi-row environment
/// with more than one row.
fn row_at(body: &str, caret: usize, ctx: &Context) -> Option<Row> {
    ctx.env
        .as_deref()
        .filter(|e| ctx.open == "begin" && ROW_ENVS.contains(e))?;
    let all = rows(body);
    if all.len() < 2 {
        return None;
    }
    let index = all
        .iter()
        .position(|r| caret <= r.end)
        .unwrap_or(all.len() - 1);
    let raw = &body[all[index].clone()];
    let text_only = matches!(
        read_control_word(raw.trim_start(), 0),
        Some(("\\intertext" | "\\shortintertext", _))
    );
    Some(Row {
        tex: if text_only || raw.trim().is_empty() {
            String::new()
        } else {
            finalize_math(raw, ctx)
        },
        index: index + 1,
        count: all.len(),
    })
}

impl Span {
    /// Returns `(primary_tex, fallback_tex)` for single-job live rendering (`WR-2`).
    #[allow(dead_code)]
    pub fn render_input(&self) -> (&str, Option<&str>) {
        match &self.raw_tex {
            Some(raw) => (raw.as_str(), Some(self.tex.as_str())),
            None => (self.tex.as_str(), None),
        }
    }
}

/// Drops `%` comments (and normalizes CRLF `\r`), which the renderer would choke on.
pub(super) fn strip_comments(tex: &str) -> String {
    tex.split('\n')
        .map(|raw| {
            let l = raw.trim_end_matches('\r');
            let c: Vec<char> = l.chars().collect();
            let mut i = 0;
            while i < c.len() {
                if c[i] == '\\' {
                    i += 2;
                    continue;
                }
                if c[i] == '%' {
                    return c[..i].iter().collect();
                }
                i += 1;
            }
            l.to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Skips ASCII whitespace starting at byte index `i`.
fn skip_ws(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Reads a balanced `{...}` group starting at byte index `i`, skipping `\` escapes.
/// Returns `(inner_content, next_byte_index)`.
fn braced(s: &str, i: usize) -> Option<(String, usize)> {
    if !s.get(i..)?.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (k, c) in s[i..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((s[i + 1..i + k].to_owned(), i + k + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// Reads a balanced `[...]` optional argument starting at byte index `i`, respecting `{...}` brace
/// nesting and `\` escapes. Returns `(inner_content, next_byte_index)`.
fn bracketed(s: &str, i: usize) -> Option<(String, usize)> {
    if !s.get(i..)?.starts_with('[') {
        return None;
    }
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut escaped = false;
    for (k, c) in s[i..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '{' => brace_depth += 1,
            '}' => brace_depth = brace_depth.saturating_sub(1),
            '[' if brace_depth == 0 => bracket_depth += 1,
            ']' if brace_depth == 0 => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    return Some((s[i + 1..i + k].to_owned(), i + k + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// Reads a control word (`\[A-Za-z]+`) starting at byte index `i`.
fn read_control_word(s: &str, i: usize) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(i) != Some(&b'\\') {
        return None;
    }
    let mut end = i + 1;
    while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
        end += 1;
    }
    if end == i + 1 {
        return None;
    }
    Some((&s[i..end], end))
}

/// Strips non-visual math layout/numbering directives with balanced-brace scanning (`WR-2`):
/// `\label{...}`, `\nonumber`, `\notag`, `\tag*{...}`, `\tag{...}`, `\intertext{...}`,
/// `\shortintertext{...}`, `\allowdisplaybreaks[...]`, and `\qedhere`.
pub fn strip_math_directives(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    let bytes = tex.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some((cmd, cmd_end)) = read_control_word(tex, i) {
                match cmd {
                    "\\nonumber" | "\\notag" | "\\qedhere" => {
                        i = cmd_end;
                        continue;
                    }
                    "\\allowdisplaybreaks" => {
                        let after_ws = skip_ws(tex, cmd_end);
                        if let Some((_, after_opt)) = bracketed(tex, after_ws) {
                            i = after_opt;
                        } else {
                            i = cmd_end;
                        }
                        continue;
                    }
                    "\\label" | "\\intertext" | "\\shortintertext" => {
                        let after_ws = skip_ws(tex, cmd_end);
                        if let Some((_, after_arg)) = braced(tex, after_ws) {
                            // `\intertext` ends a row: without the break its neighbours merge.
                            if cmd != "\\label" {
                                let so_far = out.trim_end();
                                if !so_far.is_empty() && !so_far.ends_with("\\\\") {
                                    out.push_str("\\\\");
                                }
                            }
                            i = after_arg;
                            continue;
                        }
                    }
                    "\\tag" => {
                        let mut p = cmd_end;
                        if bytes.get(p) == Some(&b'*') {
                            p += 1;
                        }
                        let after_ws = skip_ws(tex, p);
                        if let Some((_, after_arg)) = braced(tex, after_ws) {
                            i = after_arg;
                            continue;
                        }
                    }
                    _ => {}
                }
                out.push_str(cmd);
                i = cmd_end;
                continue;
            }
            // Escape sequence (`\\`, `\{`, `\%`, etc.): copy `\` and the next char together so
            // `\\label` is never mistaken for `\label`.
            out.push('\\');
            i += 1;
            if let Some(ch) = tex[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        let ch = tex[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Wraps the second column of each row in a `mathtools` starred `cases*` / `dcases*` / `rcases*` /
/// `drcases*` body in `\text{...}` so plain text and inline `$...$` render in RaTeX.
fn wrap_starred_cases_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len() + 16);
    let mut rows: Vec<&str> = Vec::new();
    let mut seps: Vec<&str> = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    let mut row_start = 0;
    let mut brace_depth = 0usize;
    let mut env_depth = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if bytes.get(i + 1) == Some(&b'\\') && brace_depth == 0 && env_depth == 0 {
                // Row break `\\`, optionally followed by `*` and `[dim]`.
                let sep_start = i;
                let mut sep_end = i + 2;
                if bytes.get(sep_end) == Some(&b'*') {
                    sep_end += 1;
                }
                let after_ws = skip_ws(body, sep_end);
                if let Some((_, after_opt)) = bracketed(body, after_ws) {
                    sep_end = after_opt;
                }
                rows.push(&body[row_start..sep_start]);
                seps.push(&body[sep_start..sep_end]);
                row_start = sep_end;
                i = sep_end;
                continue;
            }
            if let Some((cmd, cmd_end)) = read_control_word(body, i) {
                if cmd == "\\begin" {
                    if let Some((_, after)) = braced(body, skip_ws(body, cmd_end)) {
                        env_depth += 1;
                        i = after;
                        continue;
                    }
                } else if cmd == "\\end"
                    && let Some((_, after)) = braced(body, skip_ws(body, cmd_end))
                {
                    env_depth = env_depth.saturating_sub(1);
                    i = after;
                    continue;
                }
                i = cmd_end;
                continue;
            }
            i += 1;
            if let Some(ch) = body[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        match bytes[i] {
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    rows.push(&body[row_start..]);

    for (idx, row) in rows.iter().enumerate() {
        // Find the first top-level unescaped `&` in this row.
        let rb = row.as_bytes();
        let mut j = 0;
        let mut bd = 0usize;
        let mut ed = 0usize;
        let mut amp = None;
        while j < rb.len() {
            if rb[j] == b'\\' {
                if let Some((cmd, cmd_end)) = read_control_word(row, j) {
                    if cmd == "\\begin" {
                        if let Some((_, after)) = braced(row, skip_ws(row, cmd_end)) {
                            ed += 1;
                            j = after;
                            continue;
                        }
                    } else if cmd == "\\end"
                        && let Some((_, after)) = braced(row, skip_ws(row, cmd_end))
                    {
                        ed = ed.saturating_sub(1);
                        j = after;
                        continue;
                    }
                    j = cmd_end;
                    continue;
                }
                j += 1;
                if let Some(ch) = row[j..].chars().next() {
                    j += ch.len_utf8();
                }
                continue;
            }
            match rb[j] {
                b'{' => bd += 1,
                b'}' => bd = bd.saturating_sub(1),
                b'&' if bd == 0 && ed == 0 => {
                    amp = Some(j);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        if let Some(pos) = amp {
            out.push_str(&row[..=pos]);
            let col2 = &row[pos + 1..];
            let trimmed = col2.trim();
            if trimmed.is_empty() || is_single_text_group(trimmed) {
                out.push_str(col2);
            } else {
                out.push(' ');
                out.push_str("\\text{");
                out.push_str(trimmed);
                out.push('}');
            }
        } else {
            out.push_str(row);
        }
        if let Some(sep) = seps.get(idx) {
            out.push_str(sep);
        }
    }
    out
}

/// Whether `s` is already wrapped in a single `\text{...}` spanning its entire length.
fn is_single_text_group(s: &str) -> bool {
    if let Some(rest) = s.strip_prefix("\\text") {
        let ws = skip_ws(rest, 0);
        if let Some((_, end)) = braced(rest, ws) {
            return end == rest.len();
        }
    }
    false
}

/// Finds the byte span `(body_end, end_after)` of the matching `\end{env_name}` starting at `start`.
fn find_matching_end(s: &str, start: usize, env_name: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    let mut depth = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some((cmd, cmd_end)) = read_control_word(s, i) {
                if (cmd == "\\begin" || cmd == "\\end")
                    && let Some((name, after)) = braced(s, skip_ws(s, cmd_end))
                    && name == env_name
                {
                    if cmd == "\\begin" {
                        depth += 1;
                    } else {
                        depth -= 1;
                        if depth == 0 {
                            return Some((i, after));
                        }
                    }
                    i = after;
                    continue;
                }
                i = cmd_end;
                continue;
            }
            i += 1;
            if let Some(ch) = s[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        i += 1;
    }
    None
}

/// Translates `mathtools` environments that RaTeX does not natively accept (`dcases*`, `cases*`,
/// `rcases*`, `drcases*`, `smallmatrix*`, `multlined`), both top-level and nested (`WR-2`).
/// Note: `dcases`, `rcases`, `drcases`, `pmatrix*`, `bmatrix*`, `Bmatrix*`, `vmatrix*`, `Vmatrix*`
/// are natively supported by RaTeX and pass through unchanged.
pub fn normalize_mathtools_envs(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    let bytes = tex.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some((cmd, cmd_end)) = read_control_word(tex, i) {
                if cmd == "\\begin"
                    && let Some((env, after_name)) = braced(tex, skip_ws(tex, cmd_end))
                {
                    match env.as_str() {
                        "smallmatrix*" => {
                            let mut body_start = after_name;
                            let after_ws = skip_ws(tex, body_start);
                            if let Some((_, after_opt)) = bracketed(tex, after_ws) {
                                body_start = after_opt;
                            }
                            if let Some((body_end, end_after)) =
                                find_matching_end(tex, body_start, "smallmatrix*")
                            {
                                let inner = normalize_mathtools_envs(&tex[body_start..body_end]);
                                out.push_str("\\begin{smallmatrix}");
                                out.push_str(&inner);
                                out.push_str("\\end{smallmatrix}");
                                i = end_after;
                                continue;
                            }
                        }
                        "multlined" => {
                            // `multlined` accepts up to two optional args: `[pos][width]`.
                            let mut body_start = after_name;
                            for _ in 0..2 {
                                let after_ws = skip_ws(tex, body_start);
                                if let Some((_, after_opt)) = bracketed(tex, after_ws) {
                                    body_start = after_opt;
                                } else {
                                    break;
                                }
                            }
                            if let Some((body_end, end_after)) =
                                find_matching_end(tex, body_start, "multlined")
                            {
                                let inner = normalize_mathtools_envs(&tex[body_start..body_end]);
                                out.push_str("\\begin{gathered}");
                                out.push_str(&inner);
                                out.push_str("\\end{gathered}");
                                i = end_after;
                                continue;
                            }
                        }
                        "cases*" | "dcases*" | "rcases*" | "drcases*" => {
                            let target = env.trim_end_matches('*');
                            if let Some((body_end, end_after)) =
                                find_matching_end(tex, after_name, &env)
                            {
                                let inner = normalize_mathtools_envs(&tex[after_name..body_end]);
                                let wrapped = wrap_starred_cases_body(&inner);
                                out.push_str("\\begin{");
                                out.push_str(target);
                                out.push('}');
                                out.push_str(&wrapped);
                                out.push_str("\\end{");
                                out.push_str(target);
                                out.push('}');
                                i = end_after;
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
                out.push_str(cmd);
                i = cmd_end;
                continue;
            }
            out.push('\\');
            i += 1;
            if let Some(ch) = tex[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        let ch = tex[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

static ALIGNAT_ARG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\{\d+\}").unwrap());

/// Finds the byte index of an unescaped trailing `\cmd` (or bare trailing `\`) at the end of
/// `before`. Returns `None` if `before` ends with an even number of backslashes (like `\\`).
fn trailing_command_start(before: &str) -> Option<usize> {
    let bytes = before.as_bytes();
    let mut i = bytes.len();
    while i > 0 && bytes[i - 1].is_ascii_alphabetic() {
        i -= 1;
    }
    if i == 0 || bytes[i - 1] != b'\\' {
        return None;
    }
    // Count consecutive backslashes ending at `i`.
    let mut bs_start = i - 1;
    while bs_start > 0 && bytes[bs_start - 1] == b'\\' {
        bs_start -= 1;
    }
    let bs_count = i - bs_start;
    if bs_count % 2 == 1 { Some(i - 1) } else { None }
}

/// Whether `before` ends in a whole command the palette knows (`\alpha`), as opposed to one
/// still being typed (`\al`).
fn ends_in_known_command(before: &str) -> bool {
    static KNOWN: LazyLock<HashSet<String>> = LazyLock::new(|| {
        super::symbols::symbols()
            .iter()
            .filter_map(|s| s.tex.strip_prefix('\\'))
            .map(|t| t.chars().take_while(char::is_ascii_alphabetic).collect())
            .collect()
    });
    trailing_command_start(before).is_some_and(|idx| KNOWN.contains(&before[idx + 1..]))
}

/// Applies comment stripping, directive stripping, environment wrapping, and `mathtools` mapping.
fn finalize_math(raw: &str, ctx: &Context) -> String {
    let mut tex = strip_math_directives(&strip_comments(raw));
    if ctx.open == "begin"
        && let Some(env) = &ctx.env
    {
        // `\begin{alignat}{2}`: the column count isn't maths.
        if env.starts_with("alignat") {
            tex = ALIGNAT_ARG.replace(&tex, "").into_owned();
        }
        if env == "multlined" {
            // Strip optional `[pos][width]` before wrapping in `gathered`.
            let mut start = 0;
            for _ in 0..2 {
                let after_ws = skip_ws(&tex, start);
                if let Some((_, after_opt)) = bracketed(&tex, after_ws) {
                    start = after_opt;
                } else {
                    break;
                }
            }
            tex = tex[start..].to_owned();
        }
        if let Some(w) = katex_env(env) {
            tex = format!("\\begin{{{w}}}{tex}\\end{{{w}}}");
        } else if !MATH_ONLY.contains(&env.as_str()) {
            tex = format!("\\begin{{{env}}}{tex}\\end{{{env}}}");
        }
    }
    normalize_mathtools_envs(&tex)
}

/// The maths around `pos`, closed or still being typed: inline, `$$`, `\[`, or a maths environment.
pub fn math_at(d: &Doc, pos: usize) -> Option<Span> {
    let pos = pos.min(d.len());
    let ctx = context_at(d, pos)?;
    let closing = closing_of(d, &ctx, pos);
    // Unclosed while typing: what's there up to the end of the line.
    let line_end = d.line_end(d.line_of(pos));
    let content_to = closing.map_or(line_end, |c| c.0);
    let stop = content_to.max(ctx.content_from);
    let before = d.slice(ctx.content_from, pos.min(stop));
    let after = d.slice(pos.min(stop), stop);
    let body = before.clone() + &after;
    let row = row_at(&body, before.len(), &ctx);
    let raw_final = finalize_math(&body, &ctx);
    // A command still being typed (`\al|`) shouldn't flash an error, yet a user macro (`\R|`)
    // shouldn't be stripped either (`WR-2`): keep the trimmed version in `tex` and the untrimmed
    // version in `raw_tex` so `render_live` tries `raw_tex` first and falls back to `tex` inside
    // a single worker job.
    let (tex, raw_tex) = if !after.starts_with(|c: char| c.is_ascii_alphabetic())
        && (closing.is_none() || !ends_in_known_command(&before))
        && let Some(cmd_start) = trailing_command_start(&before)
    {
        let trimmed = finalize_math(&format!("{}{after}", &before[..cmd_start]), &ctx);
        let raw_opt = (raw_final != trimmed).then_some(raw_final);
        (trimmed, raw_opt)
    } else {
        (raw_final, None)
    };
    Some(Span {
        from: ctx.from,
        to: closing.map_or(content_to, |c| c.1),
        tex,
        raw_tex,
        display: ctx.kind != Kind::Inline,
        row,
    })
}

/// Probes immediately after an opening math delimiter starting at `pos` (`$`, `$$`, `\(`, `\[`).
fn probe_open_delimiter(d: &Doc, pos: usize) -> Option<Span> {
    let len = d.len();
    if pos >= len {
        return None;
    }
    let ch = d.rope.char(pos);
    let next = (pos + 1 < len).then(|| d.rope.char(pos + 1));
    let delta = match (ch, next) {
        ('$', Some('$')) => Some(2),
        ('$', _) => Some(1),
        ('\\', Some('(' | '[')) => Some(2),
        _ => None,
    }?;
    if pos + delta <= len
        && let Some(span) = math_at(d, pos + delta)
        && span.from == pos
    {
        return Some(span);
    }
    None
}

/// Probes immediately before a closing math delimiter ending at `pos` (`$`, `$$`, `\)`, `\]`).
fn probe_close_delimiter(d: &Doc, pos: usize) -> Option<Span> {
    if pos == 0 {
        return None;
    }
    let prev = d.rope.char(pos - 1);
    let prev2 = (pos >= 2).then(|| d.rope.char(pos - 2));
    let delta = match (prev2, prev) {
        (Some('$'), '$') => Some(2),
        (_, '$') => Some(1),
        (Some('\\'), ')' | ']') => Some(2),
        _ => None,
    }?;
    if pos >= delta
        && let Some(span) = math_at(d, pos - delta)
        && span.to == pos
    {
        return Some(span);
    }
    None
}

/// Math span for live preview given a selection `[from, to]` (`WR-3`):
/// - Keeps preview active when a non-empty selection stays inside a single formula (including
///   when selecting the whole formula with its delimiters).
/// - For an empty caret sitting immediately adjacent to a math delimiter (`|$x$`, `$x$|`,
///   `|$$x$$`, `$$x$$|`, `|\(x\)`, `\(x\)|`, `|\[x\]`, `\[x\]|`), probes inside strictly for
///   preview without changing `in_math` / `context_at` completion behavior.
#[allow(dead_code)]
pub fn preview_math_at(d: &Doc, from: usize, to: usize) -> Option<Span> {
    let len = d.len();
    let (from, to) = if from <= to {
        (from.min(len), to.min(len))
    } else {
        (to.min(len), from.min(len))
    };
    if from < to {
        let s1 = math_at(d, from).or_else(|| probe_open_delimiter(d, from))?;
        if to <= s1.to {
            let probe = if to == s1.to { to - 1 } else { to };
            if let Some(s2) = math_at(d, probe)
                && s1.from == s2.from
                && s1.display == s2.display
            {
                return Some(s1);
            }
        }
        return None;
    }
    let pos = from;
    math_at(d, pos)
        .or_else(|| probe_open_delimiter(d, pos))
        .or_else(|| probe_close_delimiter(d, pos))
}

/// Extracts the preamble of a `.tex` document (everything before an uncommented `\begin{document}`).
#[allow(dead_code)]
pub fn preamble_of(src: &str) -> Option<&str> {
    let mut offset = 0usize;
    for line in src.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let bytes = body.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                if let Some((cmd, cmd_end)) = read_control_word(body, i) {
                    if cmd == "\\begin"
                        && let Some((env, _)) = braced(body, skip_ws(body, cmd_end))
                        && env == "document"
                    {
                        return Some(&src[..offset + i]);
                    }
                    i = cmd_end;
                    continue;
                }
                i += 1;
                if let Some(ch) = body[i..].chars().next() {
                    i += ch.len_utf8();
                }
                continue;
            }
            if bytes[i] == b'%' {
                break;
            }
            i += 1;
        }
        offset += line.len();
    }
    None
}

static MACRO_HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\\(?:(new|renew|provide)command\b\*?|DeclareMathOperator\b(\*?)|DeclarePairedDelimiter\b(\*?))",
    )
    .unwrap()
});

/// A preamble macro definition with its declared arity, optional default first argument,
/// expansion body, and optional `\DeclarePairedDelimiter` delimiter pair (`WR-1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Macro {
    pub arity: usize,
    pub default_arg: Option<String>,
    pub body: String,
    /// Present for `\DeclarePairedDelimiter{cmd}{left}{right}` so `\cmd*{x}` expands with
    /// `\left`/`\right` and `\cmd[\big]{x}` expands with `\bigl`/`\bigr`.
    pub paired: Option<(String, String)>,
}

/// Infers macro arity from parameter references `#1`..`#9` in `body`, ignoring escaped `\#` and
/// doubled `##` (`WR-1`).
pub fn infer_arity(body: &str) -> usize {
    let mut max_param = 0usize;
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                // Skip the escaped character (`\#`, `\\`, etc.).
                let _ = chars.next();
            }
            '#' => match chars.peek().copied() {
                Some('#') => {
                    chars.next();
                }
                Some(d @ '1'..='9') => {
                    chars.next();
                    max_param = max_param.max((d as u8 - b'0') as usize);
                }
                _ => {}
            },
            _ => {}
        }
    }
    max_param
}

/// Reads a macro command name (either `{\foo}` or bare `\foo`) starting at byte index `i`.
fn read_macro_name(s: &str, i: usize) -> Option<(String, usize)> {
    let i = skip_ws(s, i);
    if let Some((inner, next)) = braced(s, i) {
        let t = inner.trim();
        let (cmd, end) = read_control_word(t, 0)?;
        if end == t.len() {
            return Some((cmd.to_owned(), next));
        }
        return None;
    }
    let (cmd, end) = read_control_word(s, i)?;
    Some((cmd.to_owned(), end))
}

/// `\newcommand`, `\renewcommand`, `\providecommand`, `\DeclareMathOperator`, and
/// `\DeclarePairedDelimiter` from the preamble, with arity and optional default arguments (`WR-1`).
pub fn collect_macro_defs(preamble: &str) -> BTreeMap<String, Macro> {
    // A commented-out definition isn't one.
    let preamble = &strip_comments(preamble);
    let mut out: BTreeMap<String, Macro> = BTreeMap::new();
    let mut at = 0;
    while let Some(m) = MACRO_HEAD.captures_at(preamble, at) {
        let whole = m.get(0).unwrap();
        let head_start = whole.start();
        let end = whole.end();
        // Guard against `\\newcommand` (escaped backslash before literal text).
        let bs_before = preamble.as_bytes()[..head_start]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count();
        if bs_before % 2 == 1 {
            at = end;
            continue;
        }
        if let Some(kind) = m.get(1) {
            // `\newcommand`, `\renewcommand`, `\providecommand`
            let Some((name, mut pos)) = read_macro_name(preamble, end) else {
                at = end;
                continue;
            };
            pos = skip_ws(preamble, pos);
            let mut declared_arity: Option<usize> = None;
            let mut default_arg: Option<String> = None;
            if let Some((opt1, next1)) = bracketed(preamble, pos)
                && let Ok(n) = opt1.trim().parse::<usize>()
                && n <= 9
            {
                declared_arity = Some(n);
                pos = skip_ws(preamble, next1);
                if n >= 1
                    && let Some((opt2, next2)) = bracketed(preamble, pos)
                {
                    default_arg = Some(opt2);
                    pos = skip_ws(preamble, next2);
                }
            }
            let Some((body, next)) = braced(preamble, pos) else {
                at = end;
                continue;
            };
            let inferred = infer_arity(&body);
            let arity = declared_arity.unwrap_or(inferred).max(inferred).min(9);
            let mac = Macro {
                arity,
                default_arg,
                body,
                paired: None,
            };
            if kind.as_str() == "provide" {
                out.entry(name).or_insert(mac);
            } else {
                out.insert(name, mac);
            }
            at = next;
        } else if let Some(star_match) = m.get(2) {
            // `\DeclareMathOperator` / `\DeclareMathOperator*`
            let Some((name, pos)) = read_macro_name(preamble, end) else {
                at = end;
                continue;
            };
            let Some((body, next)) = braced(preamble, skip_ws(preamble, pos)) else {
                at = end;
                continue;
            };
            let star = !star_match.as_str().is_empty();
            out.insert(
                name,
                Macro {
                    arity: 0,
                    default_arg: None,
                    body: format!("\\operatorname{}{{{body}}}", if star { "*" } else { "" }),
                    paired: None,
                },
            );
            at = next;
        } else if m.get(3).is_some() {
            // `\DeclarePairedDelimiter` / `\DeclarePairedDelimiter*`
            let Some((name, pos)) = read_macro_name(preamble, end) else {
                at = end;
                continue;
            };
            let Some((left, pos)) = braced(preamble, skip_ws(preamble, pos)) else {
                at = end;
                continue;
            };
            let Some((right, next)) = braced(preamble, skip_ws(preamble, pos)) else {
                at = end;
                continue;
            };
            let left = left.trim().to_owned();
            let right = right.trim().to_owned();
            out.insert(
                name,
                Macro {
                    arity: 1,
                    default_arg: None,
                    body: format!("{left} #1 {right}"),
                    paired: Some((left, right)),
                },
            );
            at = next;
        } else {
            at = end;
        }
    }
    out
}

/// Scans all control words (`\[A-Za-z]+`) in `s`, respecting `\\` escape pairs.
fn scan_commands(s: &str, out: &mut Vec<String>) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some((cmd, end)) = read_control_word(s, i) {
                out.push(cmd.to_owned());
                i = end;
                continue;
            }
            i += 1;
            if let Some(ch) = s[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        i += 1;
    }
}

/// Reads a single TeX macro argument at byte index `pos`: a balanced `{...}` group, a single
/// control sequence (`\alpha`, `\{`, ...), a macro parameter token (`#1`..`#9` or `##`), or a
/// single non-whitespace, non-`}` token. Returns `None` at EOF, unclosed `{`, or `}`.
fn read_tex_arg(s: &str, pos: usize) -> Option<(String, usize)> {
    let i = skip_ws(s, pos);
    let rest = s.get(i..)?;
    let first = rest.chars().next()?;
    if first == '}' {
        return None;
    }
    if first == '{' {
        return braced(s, i);
    }
    if first == '\\' {
        if let Some((cmd, end)) = read_control_word(s, i) {
            return Some((cmd.to_owned(), end));
        }
        let next = rest[1..].chars().next()?;
        let end = i + 1 + next.len_utf8();
        return Some((s[i..end].to_owned(), end));
    }
    if first == '#'
        && let Some(next @ ('1'..='9' | '#')) = rest[1..].chars().next()
    {
        let end = i + 1 + next.len_utf8();
        return Some((s[i..end].to_owned(), end));
    }
    let end = i + first.len_utf8();
    Some((first.to_string(), end))
}

/// Whether `s` ends with an unescaped control word (`\[A-Za-z]+`), so concatenating an ASCII
/// letter right after it requires an intervening space.
fn ends_with_control_word(s: &str) -> bool {
    trailing_command_start(s).is_some_and(|idx| idx + 1 < s.len())
}

/// Simultaneously substitutes `#1`..`#9` in `body` with `args`, leaving `\#` and `##` intact.
fn substitute_params(body: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(body.len());
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            out.push('\\');
            i += 1;
            if let Some(ch) = body[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        if bytes[i] == b'#' {
            match bytes.get(i + 1).copied() {
                Some(b'#') => {
                    out.push_str("##");
                    i += 2;
                    continue;
                }
                Some(d @ b'1'..=b'9') => {
                    let idx = (d - b'1') as usize;
                    if let Some(arg) = args.get(idx) {
                        if ends_with_control_word(&out)
                            && arg.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                        {
                            out.push(' ');
                        }
                        out.push_str(arg);
                        if ends_with_control_word(arg)
                            && bytes.get(i + 2).is_some_and(u8::is_ascii_alphabetic)
                        {
                            out.push(' ');
                        }
                    } else {
                        // Fewer arguments than the arity declares: leave `#k` in place rather
                        // than silently dropping it and mangling the formula.
                        out.push_str(&body[i..i + 2]);
                    }
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        let ch = body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Maps a `\DeclarePairedDelimiter` optional sizing command (`[\big]`, `[\Big]`, `[\bigg]`,
/// `[\Bigg]`, etc.) into `(left_size_cmd, right_size_cmd)`.
fn paired_size_commands(size: &str) -> (&str, &str) {
    match size.trim() {
        "" => ("", ""),
        "\\big" | "\\bigl" => ("\\bigl", "\\bigr"),
        "\\Big" | "\\Bigl" => ("\\Bigl", "\\Bigr"),
        "\\bigg" | "\\biggl" => ("\\biggl", "\\biggr"),
        "\\Bigg" | "\\Biggl" => ("\\Biggl", "\\Biggr"),
        other => (other, other),
    }
}

/// Formats a `\DeclarePairedDelimiter` delimiter side given an optional sizing prefix (`""`,
/// `"\\left"`, `"\\bigl"`, ...), handling null `.` and empty `""` delimiters cleanly.
fn format_paired_side(size_cmd: &str, delim: &str) -> String {
    if size_cmd.is_empty() {
        if delim == "." {
            String::new()
        } else {
            delim.to_owned()
        }
    } else {
        let d = if delim.is_empty() { "." } else { delim };
        format!("{size_cmd}{d}")
    }
}

/// Bounded pre-expansion of macros with optional default arguments (`default_arg.is_some()`) and
/// `\DeclarePairedDelimiter` macros (`paired.is_some()`), capped at `MAX_EXPAND_ROUNDS` (8) and
/// `MAX_EXPAND_BYTES` (16 KB) (`WR-1`).
#[allow(dead_code)]
pub fn pre_expand_macros(
    input: &str,
    macros: &BTreeMap<String, Macro>,
    bad_macros: &HashSet<String>,
) -> String {
    let mut expanded_names = Vec::new();
    pre_expand_macros_tracked(input, macros, bad_macros, &mut expanded_names)
}

fn pre_expand_macros_tracked(
    input: &str,
    macros: &BTreeMap<String, Macro>,
    bad_macros: &HashSet<String>,
    expanded_names: &mut Vec<String>,
) -> String {
    if macros
        .iter()
        .all(|(k, m)| bad_macros.contains(k) || (m.default_arg.is_none() && m.paired.is_none()))
    {
        return input.to_owned();
    }
    let mut cur = input.to_owned();
    for _ in 0..MAX_EXPAND_ROUNDS {
        let mut next = String::with_capacity(cur.len());
        let mut changed = false;
        let mut exceeded = false;
        let bytes = cur.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                if let Some((cmd, cmd_end)) = read_control_word(&cur, i) {
                    if !bad_macros.contains(cmd)
                        && let Some(mac) = macros.get(cmd)
                        && (mac.paired.is_some() || mac.default_arg.is_some())
                    {
                        if let Some((left, right)) = &mac.paired {
                            let p = skip_ws(&cur, cmd_end);
                            let expanded = if cur.as_bytes().get(p) == Some(&b'*') {
                                read_tex_arg(&cur, p + 1).map(|(arg, after)| {
                                    let l = format_paired_side("\\left", left);
                                    let r = format_paired_side("\\right", right);
                                    (format!("{l} {arg} {r}"), after)
                                })
                            } else if let Some((size, after_opt)) = bracketed(&cur, p) {
                                read_tex_arg(&cur, after_opt).map(|(arg, after)| {
                                    let (ls, rs) = paired_size_commands(&size);
                                    let l = format_paired_side(ls, left);
                                    let r = format_paired_side(rs, right);
                                    (format!("{l} {arg} {r}"), after)
                                })
                            } else {
                                read_tex_arg(&cur, p).map(|(arg, after)| {
                                    let l = format_paired_side("", left);
                                    let r = format_paired_side("", right);
                                    (format!("{l} {arg} {r}"), after)
                                })
                            };
                            if let Some((rep, after)) = expanded {
                                let needs_space = ends_with_control_word(&rep)
                                    && cur
                                        .as_bytes()
                                        .get(after)
                                        .is_some_and(u8::is_ascii_alphabetic);
                                if next.len() + rep.len() + usize::from(needs_space)
                                    > MAX_EXPAND_BYTES
                                {
                                    exceeded = true;
                                    break;
                                }
                                if !expanded_names.iter().any(|n| n == cmd) {
                                    expanded_names.push(cmd.to_owned());
                                }
                                next.push_str(&rep);
                                if needs_space {
                                    next.push(' ');
                                }
                                changed = true;
                                i = after;
                                continue;
                            }
                        } else if let Some(default) = &mac.default_arg
                            && mac.arity >= 1
                        {
                            let p = skip_ws(&cur, cmd_end);
                            let (first_arg, mut pos) = match bracketed(&cur, p) {
                                Some((opt, after_opt)) => (opt, after_opt),
                                None => (default.clone(), cmd_end),
                            };
                            let mut args = Vec::with_capacity(mac.arity);
                            args.push(first_arg);
                            let mut ok = true;
                            for _ in 1..mac.arity {
                                if let Some((arg, after)) = read_tex_arg(&cur, pos) {
                                    args.push(arg);
                                    pos = after;
                                } else {
                                    ok = false;
                                    break;
                                }
                            }
                            if ok {
                                let rep = substitute_params(&mac.body, &args);
                                let needs_space = ends_with_control_word(&rep)
                                    && cur.as_bytes().get(pos).is_some_and(u8::is_ascii_alphabetic);
                                if next.len() + rep.len() + usize::from(needs_space)
                                    > MAX_EXPAND_BYTES
                                {
                                    exceeded = true;
                                    break;
                                }
                                if !expanded_names.iter().any(|n| n == cmd) {
                                    expanded_names.push(cmd.to_owned());
                                }
                                next.push_str(&rep);
                                if needs_space {
                                    next.push(' ');
                                }
                                changed = true;
                                i = pos;
                                continue;
                            }
                        }
                    }
                    if next.len() + cmd.len() > MAX_EXPAND_BYTES {
                        exceeded = true;
                        break;
                    }
                    next.push_str(cmd);
                    i = cmd_end;
                    continue;
                }
                // Non-word escape (`\\`, `\{`, ...).
                next.push('\\');
                i += 1;
                if let Some(ch) = cur[i..].chars().next() {
                    next.push(ch);
                    i += ch.len_utf8();
                }
                if next.len() > MAX_EXPAND_BYTES {
                    exceeded = true;
                    break;
                }
                continue;
            }
            let ch = cur[i..].chars().next().unwrap();
            next.push(ch);
            i += ch.len_utf8();
            if next.len() > MAX_EXPAND_BYTES {
                exceeded = true;
                break;
            }
        }
        if exceeded || !changed {
            break;
        }
        cur = next;
    }
    cur
}

/// Computes the transitive set of macro/command names that `tex` (and optional `fallback_tex`)
/// depends on for scoped cache invalidation (`WR-1`, `WR-4`). Includes direct commands in `tex`
/// even if not yet defined, so newly added macros invalidate cached errors or formulas.
pub fn collect_deps(
    tex: &str,
    fallback_tex: Option<&str>,
    macros: &BTreeMap<String, Macro>,
) -> Vec<String> {
    let mut direct = Vec::new();
    scan_commands(tex, &mut direct);
    if let Some(fb) = fallback_tex {
        scan_commands(fb, &mut direct);
    }
    let mut deps: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut visited_macros: HashSet<String> = HashSet::new();
    for cmd in direct {
        if deps.insert(cmd.clone())
            && macros.contains_key(&cmd)
            && visited_macros.insert(cmd.clone())
        {
            queue.push_back((cmd, 0));
        }
    }
    while let Some((name, depth)) = queue.pop_front() {
        if depth >= MAX_MACRO_DEPTH || visited_macros.len() >= MAX_PRELUDE_MACROS {
            continue;
        }
        let Some(mac) = macros.get(&name) else {
            continue;
        };
        let mut refs = Vec::new();
        scan_commands(&mac.body, &mut refs);
        if let Some(def) = &mac.default_arg {
            scan_commands(def, &mut refs);
        }
        for r in refs {
            deps.insert(r.clone());
            if visited_macros.len() < MAX_PRELUDE_MACROS
                && macros.contains_key(&r)
                && visited_macros.insert(r.clone())
            {
                queue.push_back((r, depth + 1));
            }
        }
    }
    let mut out: Vec<String> = deps.into_iter().collect();
    out.sort();
    out
}

/// Prepared formula and selective `\def` prelude ready for RaTeX (`WR-1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedMath {
    pub tex: String,
    /// `(macro_name, arity, def_statement)` pairs in deterministic order.
    pub prelude_defs: Vec<(String, usize, String)>,
    /// Names of `default_arg` / `paired` macros pre-expanded into `tex` or `prelude_defs`.
    pub pre_expanded: Vec<String>,
    pub prelude: String,
}

/// Pre-expands default-arg and paired-delimiter macros in `tex`, then builds a selective BFS
/// transitive `\def` prelude (depth cap 8, max 64 macros), excluding `bad_macros` (`WR-1`).
pub fn prepare_formula(
    tex: &str,
    macros: &BTreeMap<String, Macro>,
    bad_macros: &HashSet<String>,
) -> PreparedMath {
    let mut pre_expanded = Vec::new();
    let expanded = pre_expand_macros_tracked(tex, macros, bad_macros, &mut pre_expanded);
    let mut seed = Vec::new();
    scan_commands(&expanded, &mut seed);

    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut selected: Vec<(String, usize, String)> = Vec::new();

    for cmd in seed {
        if seen.len() >= MAX_PRELUDE_MACROS {
            break;
        }
        if !bad_macros.contains(&cmd) && macros.contains_key(&cmd) && seen.insert(cmd.clone()) {
            queue.push_back((cmd, 0));
        }
    }

    while let Some((name, depth)) = queue.pop_front() {
        let Some(mac) = macros.get(&name) else {
            continue;
        };
        let body = pre_expand_macros_tracked(&mac.body, macros, bad_macros, &mut pre_expanded);
        if depth < MAX_MACRO_DEPTH {
            let mut refs = Vec::new();
            scan_commands(&body, &mut refs);
            for r in refs {
                if seen.len() >= MAX_PRELUDE_MACROS {
                    break;
                }
                if !bad_macros.contains(&r) && macros.contains_key(&r) && seen.insert(r.clone()) {
                    queue.push_back((r, depth + 1));
                }
            }
        }
        // Only plain macros go into `\def`s (default-arg and paired macros were pre-expanded).
        if mac.default_arg.is_none() && mac.paired.is_none() {
            let n = mac.arity.min(9);
            let params: String = (1..=n).map(|k| format!("#{k}")).collect();
            let def_str = format!("\\def{name}{params}{{{body}}}");
            selected.push((name, n, def_str));
        }
    }

    selected.sort_by(|a, b| a.0.cmp(&b.0));
    pre_expanded.sort();
    let prelude: String = selected.iter().map(|(_, _, d)| d.as_str()).collect();
    PreparedMath {
        tex: expanded,
        prelude_defs: selected,
        pre_expanded,
        prelude,
    }
}

/// `\newcommand`, `\renewcommand`, `\providecommand`, `\DeclareMathOperator`, and
/// `\DeclarePairedDelimiter` from the preamble, as macro bodies.
#[cfg(test)]
pub fn collect_macros(preamble: &str) -> BTreeMap<String, String> {
    collect_macro_defs(preamble)
        .into_iter()
        .map(|(k, v)| (k, v.body))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cursor sits at `|`.
    fn at(src: &str) -> (Doc, usize) {
        let pos = src.chars().position(|c| c == '|').unwrap();
        (Doc::new(&src.replacen('|', "", 1)), pos)
    }
    fn ctx(src: &str) -> Option<Context> {
        let (d, pos) = at(src);
        context_at(&d, pos)
    }

    // mathContext.test.ts
    #[test]
    fn knows_inline_display_and_environments() {
        assert_eq!(ctx("Let $x |+ y$ be").map(|c| c.kind), Some(Kind::Inline));
        assert_eq!(ctx("Let $|").map(|c| c.kind), Some(Kind::Inline));
        assert_eq!(ctx("Let $x$| be"), None);
        assert_eq!(ctx("Let |$x$ be"), None);
        assert_eq!(
            ctx("a $$ x |$$").map(|c| (c.kind, c.open)),
            Some((Kind::Display, "$$"))
        );
        assert_eq!(ctx("a \\( x| \\) b").map(|c| c.open), Some("\\("));
        assert_eq!(ctx("\\[\n x^2 |\n\\]").map(|c| c.open), Some("\\["));
        assert_eq!(ctx("\\[ x \\] a|"), None);
        assert_eq!(
            ctx("\\begin{align}\n a &= b\\\\\n c |= d").and_then(|c| c.env),
            Some("align".into())
        );
        assert_eq!(ctx("\\begin{align}\n a\n\\end{align}\n|"), None);
        assert_eq!(ctx("\\begin{itemize}\n \\item |x"), None);
    }

    #[test]
    fn ignores_escapes_comments_text_and_blank_lines() {
        assert_eq!(ctx("costs \\$5 and |more"), None);
        assert_eq!(ctx("% $ not maths\n text |"), None);
        assert_eq!(ctx("x % $ \n y |"), None);
        assert_eq!(ctx("$x \\text{if |it} y$"), None);
        assert!(ctx("$x \\text{if it} y |$").is_some());
        assert_eq!(ctx("$ unclosed\n\nnew paragraph |"), None);
        let (d, p) = at("$a |+ b$ rest");
        assert_eq!(closing_of(&d, &context_at(&d, p).unwrap(), p), Some((6, 7)));
        let (d, p) = at("\\begin{align}\n a |= b");
        assert_eq!(closing_of(&d, &context_at(&d, p).unwrap(), p), None);
    }

    // math.test.ts
    #[test]
    fn finds_the_maths_under_the_cursor() {
        let d = Doc::new("Energy $E = mc^2$ here, \\(a+b\\) too.");
        assert_eq!(
            math_at(&d, 10).map(|m| (m.tex, m.display)),
            Some(("E = mc^2".into(), false))
        );
        assert_eq!(math_at(&d, 27).map(|m| m.tex), Some("a+b".into()));
        assert_eq!(math_at(&d, 2), None);
        let d = Doc::new(
            "Text\n\\begin{align}\\label{eq:x}\n  a &= b \\\\\n  c &= d\n\\end{align}\nafter",
        );
        let m = math_at(&d, d.line_start(2) + 3).unwrap();
        assert!(m.display && m.tex.contains("\\begin{aligned}") && !m.tex.contains("\\label"));
        assert_eq!(math_at(&d, d.line_start(5) + 2), None);
        let d = Doc::new("\\[\n x^2\n\\]");
        assert_eq!(
            math_at(&d, d.line_start(1) + 1).map(|m| m.tex),
            Some("\n x^2\n".into())
        );
    }

    #[test]
    fn previews_what_is_typed_so_far() {
        assert_eq!(
            math_at(&Doc::new("Let $x^{2} + "), 13).map(|m| m.tex),
            Some("x^{2} + ".into())
        );
        assert_eq!(
            math_at(&Doc::new("Let $x = \\al"), 12).map(|m| m.tex),
            Some("x = ".into())
        );
        assert_eq!(
            math_at(&Doc::new("$x = \\alpha$"), 9).map(|m| m.tex),
            Some("x = \\alpha".into())
        );
        // The cursor before the closing $ leaves a whole command alone.
        assert_eq!(
            math_at(&Doc::new("$x = \\alpha$"), 11).map(|m| m.tex),
            Some("x = \\alpha".into())
        );
        assert_eq!(
            math_at(&Doc::new("$x = \\al$"), 8).map(|m| m.tex),
            Some("x = ".into())
        );
        let d = Doc::new("\\begin{alignat}{2}\n x &= 1 \\\\ y &= 2");
        let m = math_at(&d, d.line_start(1) + 2).unwrap();
        assert!(
            m.tex.contains("\\begin{aligned}") && !m.tex.contains("{2}"),
            "{}",
            m.tex
        );
        assert_eq!(math_at(&Doc::new("$a % $ oops\n$"), 8), None);
        assert_eq!(
            math_at(&Doc::new("$a % $ oops\n$"), 3).map(|m| m.tex),
            Some("a \n".into())
        );
        let d = Doc::new("\\begin{eqnarray}\n a &=& b % note\n\\end{eqnarray}");
        let m = math_at(&d, d.line_start(1) + 2).unwrap();
        assert!(m.tex.contains("aligned") && !m.tex.contains("note"));
    }

    #[test]
    fn a_commented_out_macro_is_not_one() {
        let m =
            collect_macros("% \\newcommand{\\ket}[1]{|#1\\rangle}\n\\newcommand{\\R}{\\mathbb{R}}");
        assert!(m.contains_key("\\R") && !m.contains_key("\\ket"));
    }

    #[test]
    fn collects_preamble_macros() {
        let m = collect_macros(
            "\\newcommand{\\R}{\\mathbb{R}}\n\\newcommand\\norm[1]{\\left\\lVert #1 \\right\\rVert}\n\\DeclareMathOperator*{\\argmax}{arg\\,max}",
        );
        assert_eq!(m["\\R"], "\\mathbb{R}");
        assert_eq!(m["\\norm"], "\\left\\lVert #1 \\right\\rVert");
        assert_eq!(m["\\argmax"], "\\operatorname*{arg\\,max}");
    }

    #[test]
    fn collects_macros_with_escaped_braces_and_declared_arity() {
        let m = collect_macros(
            "\\newcommand{\\set}[1]{\\{ #1 \\}}\n\\newcommand{\\pair}[2]{\\langle #1, #2 \\rangle}",
        );
        assert_eq!(m["\\set"], "\\{ #1 \\}");
        assert_eq!(m["\\pair"], "\\langle #1, #2 \\rangle");
        let arity = collect_macro_defs(
            "\\newcommand{\\set}[1]{\\{ #1 \\}}\n\\newcommand{\\pair}[2]{\\langle #1, #2 \\rangle}",
        );
        assert_eq!(arity["\\set"].arity, 1);
        assert_eq!(arity["\\pair"].arity, 2);
    }

    #[test]
    fn wr1_declare_paired_delimiter_with_escaped_braces_star_and_sizes() {
        let defs = collect_macro_defs(
            r"\DeclarePairedDelimiter{\set}{\{}{\}}
\DeclarePairedDelimiter*\abs{\lvert}{\rvert}
\newcommand{\myset}[1]{\set*{#1}}",
        );
        assert_eq!(defs["\\set"].arity, 1);
        assert_eq!(
            defs["\\set"].paired,
            Some(("\\{".to_owned(), "\\}".to_owned()))
        );
        assert_eq!(
            defs["\\abs"].paired,
            Some(("\\lvert".to_owned(), "\\rvert".to_owned()))
        );
        let bad = HashSet::new();
        assert_eq!(pre_expand_macros(r"\set{x}", &defs, &bad), r"\{ x \}");
        assert_eq!(
            pre_expand_macros(r"\set*{x \in \R}", &defs, &bad),
            r"\left\{ x \in \R \right\}"
        );
        assert_eq!(
            pre_expand_macros(r"\set[\big]{x}", &defs, &bad),
            r"\bigl\{ x \bigr\}"
        );
        assert_eq!(
            pre_expand_macros(r"\abs[\Bigg]{f(x)}", &defs, &bad),
            r"\Biggl\lvert f(x) \Biggr\rvert"
        );
        assert_eq!(
            pre_expand_macros(r"\set*x", &defs, &bad),
            r"\left\{ x \right\}"
        );
        // Plain macro calling `\set*{#1}` has its `\def` body pre-expanded cleanly.
        let prep = prepare_formula(r"\myset{a}", &defs, &bad);
        assert!(
            prep.prelude.contains(r"\def\myset#1{\left\{ #1 \right\}}"),
            "{}",
            prep.prelude
        );
    }

    #[test]
    fn wr1_providecommand_default_args_unbraced_single_tokens_and_escaped_hash_arity() {
        let defs = collect_macro_defs(
            r"\newcommand{\R}{\mathbb{R}}
\providecommand{\R}{\mathbf{R}}
\providecommand{\Z}{\mathbb{Z}}
\newcommand{\vect}[2][x]{#1_{#2}}
\newcommand{\hashone}{\#1}
\newcommand{\card}[1]{\##1}
\newcommand{\dblhash}{##1}",
        );
        // `\providecommand` must not overwrite existing `\R`, but defines new `\Z`.
        assert_eq!(defs["\\R"].body, r"\mathbb{R}");
        assert_eq!(defs["\\Z"].body, r"\mathbb{Z}");
        // Escaped `\#` and doubled `##` must not inflate inferred arity.
        assert_eq!(defs["\\hashone"].arity, 0);
        assert_eq!(defs["\\card"].arity, 1);
        assert_eq!(defs["\\dblhash"].arity, 0);
        // Optional default argument captured accurately.
        assert_eq!(defs["\\vect"].arity, 2);
        assert_eq!(defs["\\vect"].default_arg.as_deref(), Some("x"));

        let bad = HashSet::new();
        // Unbraced single-token arg: `\vect[y]i` and `\vect\alpha`.
        assert_eq!(pre_expand_macros(r"\vect[y]i", &defs, &bad), r"y_{i}");
        assert_eq!(
            pre_expand_macros(r"\vect\alpha", &defs, &bad),
            r"x_{\alpha}"
        );
        assert_eq!(pre_expand_macros(r"\vect[y]{i+1}", &defs, &bad), r"y_{i+1}");
        // Safe bail at EOF or before `}` without panicking.
        assert_eq!(pre_expand_macros(r"\vect", &defs, &bad), r"\vect");
        assert_eq!(pre_expand_macros(r"{\vect}", &defs, &bad), r"{\vect}");
        assert_eq!(pre_expand_macros(r"\vect[y]", &defs, &bad), r"\vect[y]");
    }

    #[test]
    fn wr1_selective_bfs_prelude_respects_depth_and_count_caps_and_bounds_expansion() {
        let mut src = String::from("\\newcommand{\\unused}{\\totallybroken}\n");
        // Chain of 12 macros: \m0 -> \m1 -> ... -> \m11 (depth cap is 8).
        for k in 0..12 {
            let letter = (b'a' + k) as char;
            let next = (b'a' + k + 1) as char;
            src.push_str(&format!("\\newcommand{{\\m{letter}}}{{\\m{next}}}\n"));
        }
        let defs = collect_macro_defs(&src);
        let prep = prepare_formula(r"\ma", &defs, &HashSet::new());
        assert!(!prep.prelude.contains("\\unused"));
        // Depth 0 (\ma) through depth 8 (\mi) = 9 macros; \mj (depth 9) must be excluded.
        assert!(prep.prelude.contains("\\def\\ma"));
        assert!(prep.prelude.contains("\\def\\mi"));
        assert!(!prep.prelude.contains("\\def\\mj"));

        // Max 64 macros cap.
        let mut many = String::new();
        let mut formula = String::new();
        for k in 0..80 {
            let name = format!(
                "\\cmd{}{}",
                (b'a' + (k / 26) as u8) as char,
                (b'a' + (k % 26) as u8) as char
            );
            many.push_str(&format!("\\newcommand{{{name}}}{{{k}}}\n"));
            formula.push_str(&name);
            formula.push(' ');
        }
        let defs = collect_macro_defs(&many);
        let prep = prepare_formula(&formula, &defs, &HashSet::new());
        assert!(prep.prelude_defs.len() <= MAX_PRELUDE_MACROS);

        // Exponential default-arg macro hits 8-round / 16 KB cap without hanging.
        let bomb = collect_macro_defs(r"\newcommand{\blow}[1][x]{\blow[#1#1#1#1]}");
        let expanded = pre_expand_macros(r"\blow", &bomb, &HashSet::new());
        assert!(expanded.len() <= MAX_EXPAND_BYTES);
    }

    #[test]
    fn bug035_crlf_context_at_and_math_at_keep_exact_char_offsets() {
        let text =
            "Intro line\r\nSecond line\r\n\\begin{equation}\r\nE = mc^2\r\n\\end{equation}\r\n";
        let d = Doc::new(text);
        let eq_pos = text.find("mc^2").unwrap();
        let c = context_at(&d, eq_pos).expect("cursor inside CRLF equation");
        assert_eq!(c.kind, Kind::Env);
        assert_eq!(c.env.as_deref(), Some("equation"));
        assert_eq!(
            d.slice(c.from, c.content_from),
            "\\begin{equation}",
            "CRLF must not shift context offsets"
        );
        let span = math_at(&d, eq_pos).expect("math_at in CRLF equation");
        assert_eq!(span.tex.trim(), "E = mc^2");
        assert_eq!(
            d.slice(span.from, span.to),
            "\\begin{equation}\r\nE = mc^2\r\n\\end{equation}"
        );

        // Inline math after multiple CRLF lines in the same paragraph.
        let inline = "First line\r\nSecond line\r\nThird $a + b$ end\r\n";
        let d2 = Doc::new(inline);
        let pos = inline.find("a + b").unwrap() + 2;
        let span2 = math_at(&d2, pos).expect("inline CRLF math");
        assert_eq!(span2.tex, "a + b");
        assert_eq!(d2.slice(span2.from, span2.to), "$a + b$");
    }

    #[test]
    fn wr2_nested_math_inside_text_and_intertext_and_escape_safe_closing() {
        // Nested `$b > 0$` inside `\text{...}` must not close outer `$...$`.
        let src = r"$a + \text{if $b > 0$ then} + c$";
        let d = Doc::new(src);
        let at_a = src.find("a +").unwrap() + 1;
        let at_if = src.find("if ").unwrap() + 2;
        let at_b = src.find("b > 0").unwrap() + 2;
        let at_then = src.find("then").unwrap() + 2;
        let at_c = src.find("+ c").unwrap() + 2;

        let m_a = math_at(&d, at_a).expect("at a");
        assert_eq!(m_a.tex, r"a + \text{if $b > 0$ then} + c");
        assert_eq!(context_at(&d, at_if), None);
        let m_b = math_at(&d, at_b).expect("inside nested $b > 0$");
        assert_eq!(m_b.tex, "b > 0");
        assert_eq!(context_at(&d, at_then), None);
        let m_c = math_at(&d, at_c).expect("at c after \\text");
        assert_eq!(m_c.tex, r"a + \text{if $b > 0$ then} + c");
        assert_eq!(m_a.from, m_c.from);
        assert_eq!(m_a.to, m_c.to);

        // Escape-safe `closing_of`: cursor between `\` and `$` in `$x \$ + y$` must skip `\$`.
        let (d, p) = at(r"$x \|$ + y$");
        let c = context_at(&d, p).unwrap();
        assert_eq!(closing_of(&d, &c, p), Some((9, 10)));

        // Even backslashes `\\$` before closing `$` must still close.
        let (d, p) = at(r"$x \\|$ rest");
        let c = context_at(&d, p).unwrap();
        assert_eq!(closing_of(&d, &c, p), Some((5, 6)));

        // Cursor between the two `\`s of `\\)` must not match `\)` at `\\)`.
        let (d, p) = at(r"\(x \|\) + y\)");
        let c = context_at(&d, p).unwrap();
        assert_eq!(closing_of(&d, &c, p), Some((11, 13)));
        // Cursor splitting the actual closing `\)` returns that closer `(4, 6)` instead of
        // jumping past it into unrelated following math.
        let (d, p) = at(r"\(x \|) + y\)");
        let c = context_at(&d, p).unwrap();
        assert_eq!(closing_of(&d, &c, p), Some((4, 6)));
        assert_eq!(math_at(&d, p).map(|s| s.tex), Some("x ".into()));
        // Cursor splitting the actual closing `$$` returns that closer `(4, 6)` instead of
        // matching the opening `$$` of the next display formula.
        let (d, p) = at("$$x $|$ and $$y$$");
        let c = context_at(&d, p).unwrap();
        assert_eq!(closing_of(&d, &c, p), Some((4, 6)));
        assert_eq!(math_at(&d, p).map(|s| s.tex), Some("x ".into()));
        // Escaped `\$` immediately before `$` in `$$` must NOT trigger split-`$$` closing.
        let (d, p) = at(r"$$x \$|$ + y$$");
        let c = context_at(&d, p).unwrap();
        assert_eq!(closing_of(&d, &c, p), Some((11, 13)));

        // Nested identical math environments (e.g. block `pmatrix`) must pair outer with outer.
        let nested_mat =
            r"\begin{pmatrix} \begin{pmatrix} 1 & 0 \\ 0 & 1 \end{pmatrix} & |0 \end{pmatrix}";
        let (d, p) = at(nested_mat);
        let m = math_at(&d, p).expect("outer pmatrix after inner pmatrix");
        assert_eq!(m.from, 0);
        assert_eq!(m.to, d.len());
    }

    #[test]
    fn intertext_keeps_the_row_break_it_stands_for() {
        // The rows around an \intertext without their own \\ used to merge ("= 8e = 3").
        let s = strip_math_directives("n &= 8\n\\intertext{Choose $e$:}\ne &= 3");
        assert_eq!(s.matches(r"\\").count(), 1, "{s}");
        assert!(s.find(r"\\").unwrap() < s.find("e &=").unwrap(), "{s}");
        // A row that already ends in \\ gets no second, empty one.
        let s = strip_math_directives("a \\\\ \\intertext{x} b");
        assert_eq!(s.matches(r"\\").count(), 1, "{s}");
        // Nothing to break before at the very start.
        assert!(!strip_math_directives("\\intertext{x} b").contains(r"\\"));
    }

    #[test]
    fn a_tall_align_previews_the_caret_row() {
        let src = "\\begin{align*}\n  p &= 3 \\\\\n  n &= 15 \\\\\n  \\intertext{Then}\n  C_i &= M_i^e| \\bmod n \\\\[2pt]\n  C_1 &= 1\n\\end{align*}";
        let (d, p) = at(src);
        let row = math_at(&d, p).and_then(|s| s.row).expect("a row");
        assert_eq!((row.index, row.count), (4, 5));
        assert!(row.tex.contains("C_i"), "{}", row.tex);
        assert!(
            !row.tex.contains("C_1") && !row.tex.contains("n &= 15"),
            "{}",
            row.tex
        );
        // The spacing after \\ belongs to no row.
        let (d, p) = at(&src
            .replace("M_i^e|", "M_i^e")
            .replace("C_1 &= 1", "C_1 &= |1"));
        let row = math_at(&d, p).and_then(|s| s.row).unwrap();
        assert_eq!(row.index, 5);
        assert!(!row.tex.contains("[2pt]"), "{}", row.tex);
        // In the \intertext line there is no maths to show: it counts as text.
        let (d, p) = at(&src.replace("M_i^e|", "M_i^e").replace("{Then}", "{Th|en}"));
        assert!(
            math_at(&d, p)
                .and_then(|s| s.row)
                .is_none_or(|r| r.tex.is_empty())
        );
    }

    #[test]
    fn rows_ignore_breaks_inside_nested_environments_and_single_row_maths() {
        let (d, p) =
            at("\\begin{align}a &= \\begin{cases} 1 \\\\ 2 \\end{cases} \\\\ b &= |3\\end{align}");
        let row = math_at(&d, p).and_then(|s| s.row).unwrap();
        assert_eq!((row.index, row.count), (2, 2));
        let (d, p) = at("\\begin{equation} a \\\\ b| \\end{equation}");
        assert_eq!(math_at(&d, p).and_then(|s| s.row), None);
        let (d, p) = at("\\begin{align} a &= |b \\\\ \\end{align}");
        assert_eq!(
            math_at(&d, p).and_then(|s| s.row),
            None,
            "a trailing \\\\ is no second row"
        );
    }

    #[test]
    fn wr2_strip_math_directives_and_mathtools_environments() {
        let raw = r"a &= b \label{eq:foo_{1}} \tag*{$\star$} \nonumber \\
\intertext{where $x_{1} > 0$ holds}
c &= d \notag \shortintertext{and} \allowdisplaybreaks[1] \qedhere \\label{keep}";
        let stripped = strip_math_directives(raw);
        assert!(!stripped.contains("\\label{eq:"));
        assert!(!stripped.contains("\\tag*"));
        assert!(!stripped.contains("\\nonumber"));
        assert!(!stripped.contains("\\notag"));
        assert!(!stripped.contains("\\intertext"));
        assert!(!stripped.contains("\\shortintertext"));
        assert!(!stripped.contains("\\allowdisplaybreaks"));
        assert!(!stripped.contains("\\qedhere"));
        assert!(stripped.contains(r"\\label{keep}"), "{stripped}");

        // Top-level and nested mathtools environments.
        for env in [
            "dcases",
            "rcases",
            "pmatrix*",
            "bmatrix*",
            "Bmatrix*",
            "vmatrix*",
            "Vmatrix*",
            "smallmatrix*",
            "multlined",
            "dcases*",
        ] {
            assert!(MATH_ENVS.contains(&env), "missing {env} in MATH_ENVS");
        }
        let d = Doc::new("\\begin{dcases*}\nx^2 & if $x > 0$ \\\\\n0 & otherwise\n\\end{dcases*}");
        let m = math_at(&d, d.line_start(1) + 1).unwrap();
        assert!(m.tex.starts_with("\\begin{dcases}"), "{}", m.tex);
        assert!(m.tex.contains(r"\text{if $x > 0$}"), "{}", m.tex);
        assert!(m.tex.contains(r"\text{otherwise}"), "{}", m.tex);

        let d = Doc::new("\\begin{smallmatrix*}[r]\n-1 & 2\n\\end{smallmatrix*}");
        let m = math_at(&d, d.line_start(1) + 1).unwrap();
        assert_eq!(m.tex, "\\begin{smallmatrix}\n-1 & 2\n\\end{smallmatrix}");

        let d =
            Doc::new("\\begin{multlined}[t][0.8\\linewidth]\na + b \\\\\n+ c\n\\end{multlined}");
        let m = math_at(&d, d.line_start(1) + 1).unwrap();
        assert!(m.tex.starts_with("\\begin{gathered}"), "{}", m.tex);
        assert!(!m.tex.contains("0.8\\linewidth"), "{}", m.tex);
    }

    #[test]
    fn wr2_and_wr3_raw_tex_fallback_and_preview_proximity_and_selection() {
        // Custom macro `\R` right before closing `$` keeps `raw_tex` intact for single-job render.
        let d = Doc::new(r"$x \in \R$");
        let m = math_at(&d, 9).unwrap();
        assert_eq!(m.render_input(), (r"x \in \R", Some(r"x \in ")));

        // Line break `\\` at cursor is never stripped.
        let d = Doc::new(r"$a \\$");
        let m = math_at(&d, 5).unwrap();
        assert_eq!(m.tex, r"a \\");
        assert_eq!(m.raw_tex, None);

        // Adjacent delimiter reveal strictly for `preview_math_at`.
        let d = Doc::new("See $x^2$ and \\(y\\) and \\$5.");
        assert_eq!(math_at(&d, 4), None);
        assert_eq!(preview_math_at(&d, 4, 4).map(|s| s.tex), Some("x^2".into()));
        assert_eq!(preview_math_at(&d, 9, 9).map(|s| s.tex), Some("x^2".into()));
        assert_eq!(preview_math_at(&d, 14, 14).map(|s| s.tex), Some("y".into()));
        assert_eq!(preview_math_at(&d, 19, 19).map(|s| s.tex), Some("y".into()));
        // Escaped `\$` must not reveal.
        assert_eq!(preview_math_at(&d, 25, 25), None);
        // Intra-math selection stays active (including reversed & delimiter-inclusive);
        // cross-formula selection hides preview.
        assert_eq!(preview_math_at(&d, 5, 8).map(|s| s.tex), Some("x^2".into()));
        assert_eq!(preview_math_at(&d, 8, 5).map(|s| s.tex), Some("x^2".into()));
        assert_eq!(preview_math_at(&d, 4, 9).map(|s| s.tex), Some("x^2".into()));
        assert_eq!(preview_math_at(&d, 6, 16), None);
        let d_disp = Doc::new("$$x^2$$");
        assert_eq!(
            preview_math_at(&d_disp, 0, 7).map(|s| s.tex),
            Some("x^2".into())
        );

        // `preamble_of` skips commented `\begin{document}`.
        let doc = "% \\begin{document}\n\\newcommand{\\R}{\\mathbb{R}}\n\\begin{document}\nHi";
        let pre = preamble_of(doc).unwrap();
        assert!(pre.contains("\\newcommand{\\R}"));
        assert!(!pre.contains("Hi"));
    }

    #[test]
    fn review_regressions_paired_spacing_unbraced_params_and_starred_cases_textbf() {
        let defs = collect_macro_defs(
            r"\DeclarePairedDelimiter{\abs}{\lvert}{\rvert}
\DeclarePairedDelimiter{\eval}{.}{\rvert}
\DeclarePairedDelimiter{\emptyleft}{}{\rvert}
\newcommand{\vect}[2][x]{\mathbf#1_{#2}}
\newcommand{\wrap}[1]{\vect[y]#1}",
        );
        let bad = HashSet::new();
        // Trailing control word in paired delimiter followed by letter must insert space.
        assert_eq!(
            pre_expand_macros(r"\abs{x}y", &defs, &bad),
            r"\lvert x \rvert y"
        );
        assert_eq!(
            pre_expand_macros(r"\abs*{x}dx", &defs, &bad),
            r"\left\lvert x \right\rvert dx"
        );
        assert_eq!(
            pre_expand_macros(r"\abs[\big]{x}dt", &defs, &bad),
            r"\bigl\lvert x \bigr\rvert dt"
        );
        // Empty/null delimiters under `[]` and `*`.
        assert_eq!(pre_expand_macros(r"\eval[]{x}", &defs, &bad), r" x \rvert");
        assert_eq!(
            pre_expand_macros(r"\emptyleft*{x}", &defs, &bad),
            r"\left. x \right\rvert"
        );
        // Control word before `#1` substituted with ASCII letter must insert space.
        assert_eq!(
            pre_expand_macros(r"\vect[y]{i}", &defs, &bad),
            r"\mathbf y_{i}"
        );
        // Plain macro calling default-arg macro with unbraced `#1` must keep `#1` intact.
        let prep = prepare_formula(r"\wrap{k}", &defs, &bad);
        assert!(
            prep.prelude.contains(r"\def\wrap#1{\mathbf y_{#1}}"),
            "{}",
            prep.prelude
        );
        // `dcases*` column 2 starting with `\textbf{if} $x > 0$` must still wrap in `\text{...}`.
        let d = Doc::new(
            "\\begin{dcases*}\nx^2 & \\textbf{if} $x > 0$ \\\\\n0 & \\text{if } $x \\le 0$ \\\\\n1 & \\text{already wrapped}\n\\end{dcases*}",
        );
        let m = math_at(&d, d.line_start(1) + 1).unwrap();
        assert!(m.tex.contains(r"\text{\textbf{if} $x > 0$}"), "{}", m.tex);
        assert!(m.tex.contains(r"\text{\text{if } $x \le 0$}"), "{}", m.tex);
        assert!(
            !m.tex.contains(r"\text{\text{already wrapped}}"),
            "already-wrapped single \\text{{...}} should not double-wrap: {}",
            m.tex
        );
    }

    #[test]
    fn stray_closers_do_not_swallow_row_breaks() {
        // A stray `}` must not make the brace depth negative and hide every `\\` row split.
        assert_eq!(rows("a \\\\ b } c \\\\ d").len(), 3);
        assert_eq!(rows("a } b \\\\ c { d \\\\ e").len(), 2);
        // A stray `\end` without `\begin` likewise.
        assert_eq!(rows("a \\end{x} b \\\\ c").len(), 2);
        // Balanced nesting still keeps `\\` inside braces in one row.
        assert_eq!(rows("a {b \\\\ c} d \\\\ e").len(), 2);
    }

    #[test]
    fn missing_macro_arguments_leave_the_parameter_token() {
        // Arity 2 declared but only one argument given: `#2` stays rather than vanishing.
        assert_eq!(substitute_params(r"#1+#2", &["x".to_owned()]), "x+#2");
        assert_eq!(
            substitute_params(r"#1+#2", &["x".to_owned(), "y".to_owned()]),
            "x+y"
        );
    }

    #[test]
    fn text_command_len_needs_a_word_boundary_in_any_script() {
        let chars = |s: &str| s.chars().collect::<Vec<_>>();
        assert_eq!(text_command_len(&chars(r"\text{x}")), Some(5));
        assert_eq!(text_command_len(&chars(r"\text")), Some(5));
        // A letter of any script or `_` continues the command name (regex `\b`).
        assert_eq!(text_command_len(&chars(r"\texté")), None);
        assert_eq!(text_command_len(&chars(r"\texte")), None);
        assert_eq!(text_command_len(&chars(r"\text_")), None);
        // The longest matching command still wins.
        assert_eq!(text_command_len(&chars(r"\textrm{x}")), Some(7));
    }
}
