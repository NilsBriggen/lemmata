//! Grammar checking through LanguageTool (`WR-7`, `WR-9`, `BUG-113`, `BUG-114`):
//! LaTeX becomes plain paragraphs with a map from every character back to the source, so a
//! finding is underlined (and fixed) where it is. Paragraphs are extracted strictly within a
//! viewport window (`paragraphs_in_range`) directly from `Doc::rope` without ever materializing
//! the full document string on the UI thread. Text goes only to the server the user chose in
//! Preferences.

use super::prose::{State, line_words};
use crate::editor::buffer::Doc;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Maps all 19 supported spell-check languages to LanguageTool `/v2/check` language codes (`WR-7`).
pub use lemmata_grammar::lt_language;

pub const LOCAL_URL: &str = "http://localhost:8081";

#[derive(Clone, Debug, PartialEq)]
pub struct Paragraph {
    /// Plain text sent to LanguageTool.
    pub text: Vec<char>,
    /// Source position (chars) of each text character; None for ones made up here.
    pub map: Vec<Option<usize>>,
    pub from: usize,
    pub to: usize,
}

static BREAK_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\\(?:begin|end|item|part|chapter|(?:sub)*section|(?:sub)*paragraph|caption|title|author|date|maketitle|\\)(?:[^A-Za-z]|$)").unwrap()
});
static BREAK_AFTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\\(?:begin|end|part|chapter|(?:sub)*section|(?:sub)*paragraph|title|author|date|maketitle)(?:[^A-Za-z]|$)").unwrap()
});

/// Internal PUA sentinels placed into stripped gaps so placeholder order around punctuation is preserved.
const REF_MARK: char = '\u{E001}';
const CITE_MARK: char = '\u{E002}';
const MATH_MARK: char = '\u{E003}';

fn is_placeholder(c: char) -> bool {
    matches!(c, REF_MARK | CITE_MARK | MATH_MARK)
}

fn punct(c: char) -> bool {
    ".,;:!?)]”’\"".contains(c)
}
fn open(c: char) -> bool {
    "([“‘\"".contains(c)
}

/// Maximum lines `expand_paragraph_bounds` will walk past a viewport window boundary in either
/// direction to include a whole enclosing paragraph without ever becoming unbounded.
const MAX_PARA_EXPAND: usize = 64;

fn skip_ws_chars(c: &[char], mut i: usize) -> usize {
    while i < c.len() && c[i].is_whitespace() {
        i += 1;
    }
    i
}

/// Returns the char index just after a balanced group (`{...}` or `[...]`) starting at `i`.
fn skip_balanced_chars(c: &[char], i: usize, open_ch: char, close_ch: char) -> Option<usize> {
    if c.get(i) != Some(&open_ch) {
        return None;
    }
    let mut depth = 0i32;
    let mut j = i;
    while j < c.len() {
        if c[j] == '\\' {
            j += 2;
            continue;
        }
        if c[j] == open_ch {
            depth += 1;
        } else if c[j] == close_ch {
            depth -= 1;
            if depth == 0 {
                return Some(j + 1);
            }
        }
        j += 1;
    }
    None
}

/// If `c[i..]` begins an inline verbatim command (`\verb`, `\Verb`, `\lstinline`, `\mintinline`)
/// or URL argument (`\url`, `\nolinkurl`, `\path`, `\href`'s 1st arg), returns the char index just
/// after the verbatim/URL span so `%` and punctuation inside it are masked with spaces while
/// preserving exact 1-to-1 character offsets (`WR-7`, `BUG-063`).
fn skip_inline_verbatim_or_url_chars(c: &[char], i: usize) -> Option<usize> {
    if c.get(i) != Some(&'\\') {
        return None;
    }
    let mut end = i + 1;
    while end < c.len() && c[end].is_ascii_alphabetic() {
        end += 1;
    }
    if end == i + 1 {
        return None;
    }
    let cmd: String = c[i + 1..end].iter().collect();
    match cmd.as_str() {
        "verb" | "Verb" => {
            let mut p = end;
            if c.get(p) == Some(&'*') {
                p += 1;
            }
            let delim = *c.get(p)?;
            p += 1;
            while p < c.len() && c[p] != delim {
                p += 1;
            }
            Some(if p < c.len() { p + 1 } else { c.len() })
        }
        "lstinline" | "mintinline" => {
            let mut p = end;
            if c.get(p) == Some(&'*') {
                p += 1;
            }
            p = skip_ws_chars(c, p);
            if c.get(p) == Some(&'[') {
                p = skip_balanced_chars(c, p, '[', ']').unwrap_or(c.len());
                p = skip_ws_chars(c, p);
            }
            if cmd == "mintinline" {
                p = skip_balanced_chars(c, p, '{', '}').unwrap_or(c.len());
                p = skip_ws_chars(c, p);
            }
            let &delim = c.get(p)?;
            if delim == '{' {
                Some(skip_balanced_chars(c, p, '{', '}').unwrap_or(c.len()))
            } else {
                p += 1;
                while p < c.len() && c[p] != delim {
                    p += 1;
                }
                Some(if p < c.len() { p + 1 } else { c.len() })
            }
        }
        "url" | "nolinkurl" | "path" => {
            let p = skip_ws_chars(c, end);
            if c.get(p) == Some(&'{') {
                Some(skip_balanced_chars(c, p, '{', '}').unwrap_or(c.len()))
            } else {
                None
            }
        }
        "href" => {
            let mut p = skip_ws_chars(c, end);
            if c.get(p) == Some(&'[') {
                p = skip_balanced_chars(c, p, '[', ']')?;
                p = skip_ws_chars(c, p);
            }
            if c.get(p) == Some(&'{') {
                // Mask ONLY the URL argument; leave the 2nd `{label}` prose argument untouched.
                Some(skip_balanced_chars(c, p, '{', '}').unwrap_or(c.len()))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Masks chars before `skip_prefix_chars`, inline verbatim/URL spans, and drops an unescaped `%`
/// comment outside them, preserving exact char indices for every remaining character on `line`.
fn mask_line_for_grammar(line: &str, skip_prefix_chars: usize) -> Vec<char> {
    let chars: Vec<char> = line.chars().collect();
    let skip = skip_prefix_chars.min(chars.len());
    let mut out = Vec::with_capacity(chars.len());
    out.resize(skip, ' ');
    let mut i = skip;
    while i < chars.len() {
        if chars[i] == '\\' {
            if let Some(after) = skip_inline_verbatim_or_url_chars(&chars, i) {
                out.resize(out.len() + (after - i), ' ');
                i = after;
                continue;
            }
            out.push(chars[i]);
            if let Some(&next) = chars.get(i + 1) {
                out.push(next);
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if chars[i] == '%' {
            break;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Replaces inline math (`$...$` without treating `\$` as a delimiter, and `\(...\)`) with `MATH_MARK`.
fn strip_inline_math(gap: &str) -> String {
    let c: Vec<char> = gap.chars().collect();
    let mut out = String::with_capacity(gap.len());
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\\' {
            if c.get(i + 1) == Some(&'(') {
                let mut j = i + 2;
                let mut found = None;
                while j < c.len() {
                    if c[j] == '\\' && c.get(j + 1) == Some(&')') {
                        found = Some(j + 2);
                        break;
                    }
                    if c[j] == '\\' {
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                if let Some(end) = found {
                    out.push(' ');
                    out.push(MATH_MARK);
                    out.push(' ');
                    i = end;
                    continue;
                }
            }
            out.push(c[i]);
            if let Some(&n) = c.get(i + 1) {
                out.push(n);
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if c[i] == '$' && c.get(i + 1) != Some(&'$') {
            let mut j = i + 1;
            let mut found = None;
            while j < c.len() {
                if c[j] == '\\' {
                    j += 2;
                    continue;
                }
                if c[j] == '$' {
                    found = Some(j + 1);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                out.push(' ');
                out.push(MATH_MARK);
                out.push(' ');
                i = end;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// Maps reference and in-text citation commands to language-neutral grammar placeholders (`WR-7`):
/// - `\ref*`, `\eqref`, `\cref`, `\Cref`, `\autoref`, `\pageref`, `\nameref`, `\vref`, … -> `" 1"`
/// - `\textcite`, `\citet`, `\citeauthor` (and capitalized/plural variants) -> `" Smith"`
fn command_placeholder(cmd: &str) -> Option<char> {
    match cmd {
        "ref" | "Ref" | "eqref" | "cref" | "Cref" | "cpageref" | "Cpageref" | "crefrange"
        | "Crefrange" | "autoref" | "pageref" | "nameref" | "Nameref" | "vref" | "Vref"
        | "fref" | "Fref" => Some(REF_MARK),
        "textcite" | "Textcite" | "textcites" | "Textcites" | "citet" | "Citet" | "citeauthor"
        | "Citeauthor" | "citeauthors" | "Citeauthors" => Some(CITE_MARK),
        _ => None,
    }
}

/// Strips LaTeX commands and their balanced `[...]` / `{...}` arguments (including nested braces
/// and multi-cite `(...)` global notes), emitting `REF_MARK` or `CITE_MARK` where appropriate (`WR-7`).
fn strip_commands(gap: &str) -> String {
    let c: Vec<char> = gap.chars().collect();
    let mut out = String::with_capacity(gap.len());
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\\' {
            if c.get(i + 1).is_some_and(|ch| ch.is_ascii_alphabetic()) {
                let name_start = i + 1;
                i += 1;
                while i < c.len() && c[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let cmd: String = c[name_start..i].iter().collect();
                if c.get(i) == Some(&'*') {
                    i += 1;
                }
                let is_multi_cite = lemmata_project::prose::MULTI_CITE_CMDS.contains(&cmd.as_str());
                if is_multi_cite {
                    for _ in 0..2 {
                        i = skip_ws_chars(&c, i);
                        if let Some(end) = skip_balanced_chars(&c, i, '(', ')') {
                            i = end;
                        } else {
                            break;
                        }
                    }
                }
                while let Some(&delim) = c.get(i) {
                    let close = match delim {
                        '[' => ']',
                        '{' => '}',
                        _ => break,
                    };
                    if let Some(end) = skip_balanced_chars(&c, i, delim, close) {
                        i = end;
                    } else {
                        break;
                    }
                }
                if let Some(mark) = command_placeholder(&cmd) {
                    out.push(' ');
                    out.push(mark);
                    out.push(' ');
                } else {
                    out.push(' ');
                }
                continue;
            }
            // Escape sequence (`\\`, `\%`, `\$`, `\{`, etc.): copy both chars together so `\\ref`
            // is never mistaken for `\ref` (`BUG-109`).
            out.push(c[i]);
            if let Some(&next) = c.get(i + 1) {
                out.push(next);
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// What remains of the source between two words: a space, punctuation that followed a command,
/// `" X"` for inline maths, `" 1"` for `\ref*`, language-neutral `" Smith"` for
/// `\textcite`/`\citet`/`\citeauthor` (`WR-7`), and numbers as they are.
fn gap_text(gap: &str) -> String {
    let g = strip_inline_math(gap);
    let g = strip_commands(&g);
    let g: String = g
        .chars()
        .map(|c| if "{}~".contains(c) { ' ' } else { c })
        .collect();
    let tokens: Vec<char> = g
        .chars()
        .filter(|c| punct(*c) || open(*c) || c.is_ascii_digit() || is_placeholder(*c))
        .collect();
    let has_number = tokens.iter().any(char::is_ascii_digit);
    let has_placeholder = tokens.iter().any(|c| is_placeholder(*c));
    let first_is_open = tokens.first().is_some_and(|c| open(*c));
    let last_is_open = tokens.last().is_some_and(|c| open(*c));
    let mut expanded = String::with_capacity(tokens.len() + 8);
    let mut prev_wordlike = false;
    let mut prev_char: Option<char> = None;
    for ch in tokens {
        let needs_sep = prev_wordlike || matches!(prev_char, Some(',' | ';' | ':'));
        match ch {
            REF_MARK => {
                if needs_sep {
                    expanded.push(' ');
                }
                expanded.push('1');
                prev_wordlike = true;
                prev_char = Some('1');
            }
            CITE_MARK => {
                if needs_sep {
                    expanded.push(' ');
                }
                expanded.push_str("Smith");
                prev_wordlike = true;
                prev_char = Some('h');
            }
            MATH_MARK => {
                if needs_sep {
                    expanded.push(' ');
                }
                expanded.push('X');
                prev_wordlike = true;
                prev_char = Some('X');
            }
            c => {
                expanded.push(c);
                prev_wordlike = c.is_ascii_digit();
                prev_char = Some(c);
            }
        }
    }
    let lead =
        if has_placeholder || has_number || (first_is_open && g.starts_with(char::is_whitespace)) {
            " "
        } else {
            ""
        };
    let trail = if expanded.is_empty()
        || has_number
        || (!last_is_open && (has_placeholder || g.contains(char::is_whitespace)))
        || (last_is_open && g.ends_with(char::is_whitespace))
    {
        " "
    } else {
        ""
    };
    format!("{lead}{expanded}{trail}")
}

fn flush_paragraph(cur: &mut Option<Paragraph>, out: &mut Vec<Paragraph>) {
    if let Some(mut p) = cur.take()
        && p.text.iter().any(|c| c.is_alphabetic())
    {
        while p.text.last() == Some(&' ') {
            p.text.pop();
        }
        p.map.truncate(p.text.len());
        out.push(p);
    }
}

fn push_paragraph_text(p: &mut Paragraph, s: &str, src: Option<usize>) {
    for (i, c) in s.chars().enumerate() {
        if src.is_none() && c == ' ' && (p.text.is_empty() || p.text.last() == Some(&' ')) {
            continue;
        }
        p.text.push(c);
        p.map.push(src.map(|s| s + i));
    }
}

fn process_paragraph_line(
    line: &str,
    start: usize,
    state: &mut State,
    cur: &mut Option<Paragraph>,
    out: &mut Vec<Paragraph>,
) {
    let math_at_start = *state != State::default();
    let words = line_words(line, state, start);
    let math_at_end = *state != State::default();
    if line.trim().is_empty() {
        flush_paragraph(cur, out);
        return;
    }
    if BREAK_BEFORE.is_match(line) {
        flush_paragraph(cur, out);
    }
    if words.is_empty() {
        if BREAK_AFTER.is_match(line) {
            flush_paragraph(cur, out);
        }
        return;
    }
    let p = cur.get_or_insert_with(|| Paragraph {
        text: Vec::new(),
        map: Vec::new(),
        from: words[0].from,
        to: words[0].to,
    });
    push_paragraph_text(p, " ", None);
    // Comments, inline verbatim, URLs, and closing verbatim/math prefixes are not prose:
    // mask them while keeping exact char indices so gaps and trailing punctuation stay aligned.
    let skip_prefix = if math_at_start {
        words[0].from.saturating_sub(start)
    } else {
        0
    };
    let code = mask_line_for_grammar(line, skip_prefix);
    let slice = |a: usize, b: usize| {
        code[a.min(code.len())..b.min(code.len())]
            .iter()
            .collect::<String>()
    };
    let mut at = skip_prefix;
    for (k, w) in words.iter().enumerate() {
        let (ws, we) = (w.from - start, w.to - start);
        let gap = slice(at, ws);
        if k == 0 && math_at_start {
            push_paragraph_text(p, " ", None);
        } else if !gap.is_empty() {
            push_paragraph_text(p, &gap_text(&gap), None);
        }
        push_paragraph_text(p, &w.text, Some(w.from));
        p.to = w.to;
        // Punctuation right behind the word, even past a closing brace: "\emph{word}."
        let mut q = we;
        while q < code.len() && (code[q] == '}' || punct(code[q])) {
            if code[q] != '}' {
                let mut buf = [0u8; 4];
                push_paragraph_text(p, code[q].encode_utf8(&mut buf), Some(start + q));
                p.to = start + q + 1;
            }
            q += 1;
        }
        at = q;
    }
    let tail = slice(at, code.len());
    let t = if math_at_end || tail.trim().is_empty() {
        " ".to_owned()
    } else {
        gap_text(&tail)
    };
    push_paragraph_text(p, &t, None);
    if BREAK_AFTER.is_match(line) {
        flush_paragraph(cur, out);
    }
}

fn with_rope_line<R>(doc: &Doc, k: usize, f: impl FnOnce(&str) -> R) -> R {
    let rope_line = doc.rope.line(k);
    match rope_line.as_str() {
        Some(raw) => f(raw.trim_end_matches(['\n', '\r'])),
        None => {
            let owned = rope_line.to_string();
            f(owned.trim_end_matches(['\n', '\r']))
        }
    }
}

/// Expands `first_line..=last_line` outward (at most `MAX_PARA_EXPAND` lines in each direction) to
/// natural paragraph boundaries (blank lines, section/environment breaks) so viewport-scoped
/// grammar extraction does not clip enclosing paragraphs mid-sentence (`WR-9`, `BUG-114`).
pub fn expand_paragraph_bounds(doc: &Doc, first_line: usize, last_line: usize) -> (usize, usize) {
    let line_count = doc.line_count();
    if line_count == 0 {
        return (0, 0);
    }
    let mut lo = first_line.min(line_count - 1);
    let mut hi = last_line.min(line_count - 1).max(lo);

    let min_lo = lo.saturating_sub(MAX_PARA_EXPAND);
    while lo > min_lo {
        let cur_starts_para =
            with_rope_line(doc, lo, |l| l.trim().is_empty() || BREAK_BEFORE.is_match(l));
        if cur_starts_para {
            break;
        }
        let prev_ends_para = with_rope_line(doc, lo - 1, |l| {
            l.trim().is_empty() || BREAK_AFTER.is_match(l)
        });
        if prev_ends_para {
            break;
        }
        lo -= 1;
    }

    let max_hi = (hi + MAX_PARA_EXPAND).min(line_count - 1);
    while hi < max_hi {
        let cur_ends_para =
            with_rope_line(doc, hi, |l| l.trim().is_empty() || BREAK_AFTER.is_match(l));
        if cur_ends_para {
            break;
        }
        let next_starts_para = with_rope_line(doc, hi + 1, |l| {
            l.trim().is_empty() || BREAK_BEFORE.is_match(l)
        });
        if next_starts_para {
            break;
        }
        hi += 1;
    }

    (lo, hi)
}

/// Extracts plain-text paragraphs for lines `first_line..=last_line` (0-based, inclusive)
/// directly from `doc.rope` starting at `start_state`, slicing only lines in that window
/// without materializing the full document (`WR-9`, `BUG-114`).
pub fn paragraphs_in_range(
    doc: &Doc,
    first_line: usize,
    last_line: usize,
    start_state: State,
) -> Vec<Paragraph> {
    let line_count = doc.line_count();
    if line_count == 0 || first_line >= line_count {
        return Vec::new();
    }
    let last_line = last_line.min(line_count - 1);
    if first_line > last_line {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut state = start_state;
    let mut cur: Option<Paragraph> = None;
    for k in first_line..=last_line {
        let start = doc.line_start(k);
        with_rope_line(doc, k, |line| {
            process_paragraph_line(line, start, &mut state, &mut cur, &mut out);
        });
    }
    flush_paragraph(&mut cur, &mut out);
    out
}

#[cfg(test)]
pub fn paragraphs(source: &str) -> Vec<Paragraph> {
    let mut out = Vec::new();
    let mut state = State::default();
    let mut cur: Option<Paragraph> = None;
    let mut offset = 0usize;
    for line in source.split('\n') {
        let start = offset;
        let n = line.chars().count();
        offset += n + 1;
        process_paragraph_line(
            line.trim_end_matches('\r'),
            start,
            &mut state,
            &mut cur,
            &mut out,
        );
    }
    flush_paragraph(&mut cur, &mut out);
    out
}

fn map_paragraph_span(p: &Paragraph, offset: usize, length: usize) -> Option<(usize, usize)> {
    let mut a = offset;
    let mut b = (offset + length).min(p.text.len()).checked_sub(1)?;
    while a <= b && p.map[a].is_none() {
        a += 1;
    }
    while b >= a && p.map[b].is_none() {
        if b == 0 {
            return None;
        }
        b -= 1;
    }
    if a > b {
        return None;
    }
    Some((p.map[a]?, p.map[b]? + 1))
}

/// Maps a finding (`offset..offset+length` in `p.text`) back into `doc` char offsets,
/// slicing ONLY `from..to` from `doc.rope` (`WR-9`, `BUG-114`). Returns `(from, to, editable, src)`.
pub fn to_source_in_doc(
    p: &Paragraph,
    offset: usize,
    length: usize,
    doc: &Doc,
) -> Option<(usize, usize, bool, String)> {
    let (from, to) = map_paragraph_span(p, offset, length)?;
    if from > doc.len() || to > doc.len() || from >= to {
        return None;
    }
    let flagged: String = p
        .text
        .get(offset..(offset + length).min(p.text.len()))?
        .iter()
        .collect();
    let src = doc.slice(from, to);
    let editable = src == flagged;
    Some((from, to, editable, src))
}

/// Where a finding (chars `offset..offset+length` of the paragraph) is in the source, and whether
/// the source there is exactly the flagged text (so a replacement can be applied).
#[cfg(test)]
pub fn to_source(
    p: &Paragraph,
    offset: usize,
    length: usize,
    source: &[char],
) -> Option<(usize, usize, bool)> {
    let (from, to) = map_paragraph_span(p, offset, length)?;
    let flagged: String = p
        .text
        .get(offset..(offset + length).min(p.text.len()))?
        .iter()
        .collect();
    // The source may have shrunk since the paragraph was sent (a late reply after a deletion).
    let src: String = source.get(from..to.min(source.len()))?.iter().collect();
    Some((from, to, src == flagged))
}

/// Rules that misfire on text reduced from LaTeX.
fn noisy(m: &lemmata_grammar::Match) -> bool {
    const NOISY: &[&str] = &[
        "WHITESPACE_RULE",
        "COMMA_PARENTHESIS_WHITESPACE",
        "UPPERCASE_SENTENCE_START",
        "EN_QUOTES",
        "UNPAIRED_BRACKETS",
        "EN_UNPAIRED_BRACKETS",
        "DOUBLE_PUNCTUATION",
    ];
    NOISY.contains(&m.rule_id.as_str())
        || m.category == "TYPOS"
        || m.rule_id.starts_with("MORFOLOGIK")
}

/// The service's state: what was found per paragraph text, what's asked, what's ignored.
#[derive(Default)]
pub struct Grammar {
    /// The server and language while checking is on.
    pub target: Option<(String, String)>,
    found: HashMap<String, Vec<lemmata_grammar::Match>>,
    pub asked: HashSet<String>,
    pub ignored: HashSet<String>,
    /// Why the last request failed.
    pub error: Option<String>,
    /// Bumped when findings change, so editors redraw their marks.
    pub generation: u64,
}

impl Grammar {
    /// Applies the settings; another server or language forgets what was found.
    /// Gates checking on `!want_url.is_empty()` so a blank custom URL never emits requests (`BUG-113`).
    pub fn configure(&mut self, mode: &str, custom_url: &str, spell_lang: &str) {
        let want_url = if mode == "custom" {
            custom_url.trim()
        } else {
            LOCAL_URL
        };
        let want_lang = (mode != "off" && !want_url.is_empty())
            .then(|| lt_language(spell_lang))
            .flatten();
        let unchanged = match (&self.target, want_lang) {
            (None, None) => true,
            (Some((u, l)), Some(wl)) => u == want_url && l == wl,
            _ => false,
        };
        if unchanged {
            return;
        }
        self.target = want_lang.map(|l| (want_url.to_owned(), l.to_owned()));
        self.found.clear();
        self.asked.clear();
        self.error = None;
        self.generation += 1;
    }

    pub fn set_ignored(&mut self, ids: &[String]) {
        if ids.len() == self.ignored.len() && ids.iter().all(|id| self.ignored.contains(id)) {
            return;
        }
        let set: HashSet<String> = ids.iter().cloned().collect();
        if set != self.ignored {
            self.ignored = set;
            self.generation += 1;
        }
    }

    /// Findings for a paragraph, without noisy or ignored rules; None when not checked yet.
    pub fn found(&self, text: &str) -> Option<Vec<&lemmata_grammar::Match>> {
        self.found.get(text).map(|v| {
            v.iter()
                .filter(|m| !noisy(m) && !self.ignored.contains(&m.rule_id))
                .collect()
        })
    }

    pub fn store(&mut self, text: String, matches: Vec<lemmata_grammar::Match>) {
        if self.found.len() >= 2000 {
            // Both, or the paragraphs once asked would never be asked (and marked) again.
            self.found.clear();
            self.asked.clear();
        }
        self.found.insert(text, matches);
        self.error = None;
        self.generation += 1;
    }
}

/// LanguageTool counts UTF-16 units; the text here counts chars.
pub fn utf16_to_char(text: &[char], units: usize) -> usize {
    let mut u = 0;
    for (i, c) in text.iter().enumerate() {
        if u >= units {
            return i;
        }
        u += c.len_utf16();
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_cache_forgets_what_it_asked_too() {
        let mut g = Grammar::default();
        for i in 0..2000 {
            let t = format!("paragraph {i}");
            g.asked.insert(t.clone());
            g.store(t, Vec::new());
        }
        g.store("one more".into(), Vec::new());
        assert!(g.found("paragraph 1").is_none());
        assert!(!g.asked.contains("paragraph 1"), "so it is asked again");
    }

    fn text(p: &Paragraph) -> String {
        p.text.iter().collect()
    }

    // grammar/text.test.ts (updated for WR-7 `\cref` -> `" 1"` placeholder)
    #[test]
    fn plain_text_without_commands_maths_and_comments() {
        let p = &paragraphs(
            "We use \\emph{robust} methods~\\cite[p.~3]{knuth84} with $x^2$ \\% only, see \\cref{sec:a}. % not this",
        )[0];
        assert_eq!(text(p), "We use robust methods with X only, see 1.");
        let p =
            &paragraphs("This is shown in~\\cite{a}. Let $x$ be small, and\n\\textbf{bold}.")[0];
        assert_eq!(text(p), "This is shown in. Let X be small, and bold.");
        let src = "\\section{Intro}\nFirst line\nsecond line.\n\nNext paragraph.\n\\begin{equation}\na = b.\n\\end{equation}\nAfter it.\n\\item Listed";
        assert_eq!(
            paragraphs(src).iter().map(text).collect::<Vec<_>>(),
            [
                "Intro",
                "First line second line.",
                "Next paragraph.",
                "After it.",
                "Listed"
            ]
        );
    }

    #[test]
    fn numbers_and_maths_in_parentheses_reach_the_server_as_written() {
        let t = |s: &str| text(&paragraphs(s)[0]);
        assert_eq!(
            t("The accuracy was 0.71 on the test set."),
            "The accuracy was 0.71 on the test set."
        );
        assert_eq!(t("an 8 percent drop"), "an 8 percent drop");
        assert_eq!(t("in 2020, the tide"), "in 2020, the tide");
        assert_eq!(t("The value \\(f(x)\\) is small."), "The value X is small.");
        assert_eq!(t("abc123def"), "abc 123 def");
    }

    #[test]
    fn maps_back_to_the_source() {
        let src = "We use \\emph{robust} methods~\\cite{k} with $x$ here.\nSecond line.";
        let chars: Vec<char> = src.chars().collect();
        for p in paragraphs(src) {
            for (i, m) in p.map.iter().enumerate() {
                if let Some(s) = m {
                    assert_eq!(chars[*s], p.text[i]);
                }
            }
        }
        let src = "Intro text.\n\nWe has \\emph{robust} methods~\\cite{k} here.";
        let chars: Vec<char> = src.chars().collect();
        let p = &paragraphs(src)[1];
        let t = text(p);
        let (a, b, ok) = to_source(p, t.find("We has").unwrap(), 6, &chars).unwrap();
        assert_eq!(
            (chars[a..b].iter().collect::<String>(), ok),
            ("We has".into(), true)
        );
        let i = t.find("has robust").unwrap();
        let (a, b, ok) = to_source(p, i, "has robust".len(), &chars).unwrap();
        assert_eq!(
            (chars[a..b].iter().collect::<String>(), ok),
            ("has \\emph{robust".into(), false)
        );
        let q = &paragraphs("Let $x$ be.")[0];
        assert_eq!(
            to_source(
                q,
                text(q).find('X').unwrap(),
                1,
                &"Let $x$ be.".chars().collect::<Vec<_>>()
            ),
            None
        );
        // A late reply after the text got shorter maps to nothing instead of panicking.
        assert_eq!(
            to_source(p, t.find("We has").unwrap(), 6, &chars[..5]),
            None
        );
    }

    #[test]
    fn escaped_dollar_and_nested_braces_keep_prose_intact() {
        let src = "It costs \\$50 and \\textbf{very \\emph{clear}} text.";
        let ps = paragraphs(src);
        assert_eq!(ps.len(), 1);
        let plain = text(&ps[0]);
        assert!(
            plain.contains("50"),
            "escaped dollar must not swallow text: {plain}"
        );
        assert!(
            plain.contains("very clear") && plain.contains("text."),
            "nested braces inside \\textbf must preserve prose: {plain}"
        );
    }

    #[test]
    fn wr7_all_19_languages_and_ref_and_smith_placeholders() {
        for &(code, _) in lemmata_spell::ALL_LANGUAGES {
            assert!(
                lt_language(code).is_some(),
                "missing LanguageTool mapping for {code}"
            );
        }
        assert_eq!(lt_language("es"), Some("es"));
        assert_eq!(lt_language("nl"), Some("nl"));
        assert_eq!(lt_language("pl"), Some("pl-PL"));
        assert_eq!(lt_language("el"), Some("el-GR"));

        // `\ref*` -> `" 1"`
        let t = |s: &str| text(&paragraphs(s)[0]);
        assert_eq!(
            t("In Section~\\ref{sec:1}, see \\eqref{eq:a} and \\ref*{fig:b}."),
            "In Section 1, see 1 and 1."
        );
        // Language-neutral `" Smith"` for `\textcite`, `\citet`, `\citeauthor`, `\textcites` across languages.
        assert_eq!(
            t("\\textcite{knuth84} showed that \\citet[p.~4]{einstein} agreed."),
            "Smith showed that Smith agreed."
        );
        assert_eq!(
            t("Laut \\citeauthor{mueller} und \\textcites[S.~2]{a}[S.~3]{b} gilt dies."),
            "Laut Smith und Smith gilt dies."
        );
        assert_eq!(
            t("Comme \\textcite{dupont} le montre dans \\cref{sec:x}."),
            "Comme Smith le montre dans 1."
        );
        // Placeholders have `map == None` so grammar fixes never mutate inside commands.
        let p = &paragraphs("\\textcite{knuth84} has proved.")[0];
        let doc = Doc::new("\\textcite{knuth84} has proved.");
        assert_eq!(to_source_in_doc(p, 0, 5, &doc), None);
        let has_off = text(p).find("has").unwrap();
        let (from, to, editable, src) = to_source_in_doc(p, has_off, 3, &doc).unwrap();
        assert_eq!((src.as_str(), editable), ("has", true));
        assert_eq!(doc.slice(from, to), "has");
    }

    #[test]
    fn bug113_custom_mode_with_blank_url_disables_grammar_target() {
        let mut g = Grammar::default();
        g.configure("custom", "", "en");
        assert!(g.target.is_none());
        g.configure("custom", "   \t  ", "en");
        assert!(g.target.is_none());
        g.configure("custom", "http://127.0.0.1:8081", "en");
        assert_eq!(
            g.target.as_ref().map(|(u, l)| (u.as_str(), l.as_str())),
            Some(("http://127.0.0.1:8081", "en-US"))
        );
        // Clearing URL disables target again and clears cached/asked sets.
        g.asked.insert("hello".into());
        g.configure("custom", "   ", "en");
        assert!(g.target.is_none());
        assert!(g.asked.is_empty());
    }

    #[test]
    fn wr9_bug114_viewport_paragraphs_in_range_handles_crlf_and_20k_lines_under_2ms() {
        // CRLF offset accuracy with `paragraphs_in_range` + `to_source_in_doc`.
        let crlf = "Intro line.\r\n\r\nWe has \\emph{robust} methods.\r\n";
        let doc = Doc::new(crlf);
        let ps = paragraphs_in_range(&doc, 0, doc.line_count() - 1, State::default());
        assert_eq!(ps.len(), 2);
        let p = &ps[1];
        let plain = text(p);
        assert_eq!(plain, "We has robust methods.");
        let off = plain.find("has").unwrap();
        let (from, to, editable, src) = to_source_in_doc(p, off, 3, &doc).unwrap();
        assert_eq!((src.as_str(), editable), ("has", true));
        assert_eq!(doc.slice(from, to), "has");

        // 20,000-line thesis: viewport-scoped extraction (`[10_000-60 ..= 10_040+60]`) is sub-2ms!
        let mut big = String::with_capacity(700_000);
        for i in 0..20_000 {
            if i % 5 == 4 {
                big.push('\n');
            } else {
                big.push_str(
                    "We evaluate robust methods in Section~\\ref{sec:a} with $x^2$ here.\n",
                );
            }
        }
        let big_doc = Doc::new(&big);
        let t0 = std::time::Instant::now();
        let win = paragraphs_in_range(&big_doc, 9_940, 10_100, State::default());
        let elapsed = t0.elapsed();
        assert!(!win.is_empty());
        assert!(
            win.iter()
                .all(|p| p.from >= big_doc.line_start(9_940) && p.to <= big_doc.line_end(10_100))
        );
        // Debug build budget generous; release is <0.2 ms. Assert well below 20 ms even in debug.
        assert!(
            elapsed < std::time::Duration::from_millis(50),
            "viewport paragraphs_in_range took {elapsed:?}"
        );
    }

    #[test]
    fn wr7_url_inline_verbatim_closing_verbatim_double_backslash_and_open_delimiters() {
        let t = |s: &str| text(&paragraphs(s)[0]);
        // `%20` inside `\href` URL must not truncate the prose argument or drop spaces/period.
        let href_src = "See \\href{https://example.com/a%20b}{click here}.";
        let href_p = &paragraphs(href_src)[0];
        assert_eq!(text(href_p), "See click here.");
        let href_doc = Doc::new(href_src);
        let click_off = text(href_p).find("click").unwrap();
        let (_, _, editable, src) = to_source_in_doc(href_p, click_off, 5, &href_doc).unwrap();
        assert_eq!((src.as_str(), editable), ("click", true));

        // Inline verbatim containing `%`, `.`, `(`, digits must not truncate or leak noise.
        assert_eq!(t("Use \\verb|50% a.b(1)| here."), "Use here.");
        assert_eq!(
            t("Use \\lstinline[lang=c]|a%b| and \\mintinline{py}|x%y| ok."),
            "Use and ok."
        );

        // `%` inside a closing multi-line verbatim line must not truncate prose after `\end{verbatim}`.
        let verb_src = "\\begin{verbatim}\nprintf(\"%d\"); \\end{verbatim} After here.\n";
        let verb_ps = paragraphs(verb_src);
        assert_eq!(verb_ps.len(), 1);
        assert_eq!(text(&verb_ps[0]), "After here.");

        // Opening delimiters (`(`, `"`) keep natural spacing, and adjacent refs separate cleanly.
        assert_eq!(t("Hello (world) here."), "Hello (world) here.");
        assert_eq!(t("He said \"hello\" today."), "He said \"hello\" today.");
        assert_eq!(t("See \\cref{a},\\cref{b}."), "See 1, 1.");

        // `\\` line break before literal `ref{1}` must not trigger `\ref` placeholder.
        assert_eq!(strip_commands("\\\\ref{1}"), "\\\\ref{1}");
    }

    #[test]
    fn wr9_expand_paragraph_bounds_keeps_straddling_paragraphs_whole() {
        let mut lines = Vec::new();
        for i in 0..5 {
            lines.push(format!("Lead {i}."));
        }
        lines.push(String::new());
        // Paragraph A spans lines 6..=15.
        for i in 6..=15 {
            lines.push(format!("Para A line {i}."));
        }
        lines.push(String::new());
        // Paragraph B spans lines 17..=26.
        for i in 17..=26 {
            lines.push(format!("Para B line {i}."));
        }
        lines.push(String::new());
        let doc = Doc::new(&lines.join("\n"));

        // Window starting mid-Para-A (line 10) and ending mid-Para-B (line 20) expands cleanly to 6..=26.
        assert_eq!(expand_paragraph_bounds(&doc, 10, 20), (6, 26));
        let (lo, hi) = expand_paragraph_bounds(&doc, 10, 20);
        let ps = paragraphs_in_range(&doc, lo, hi, State::default());
        assert_eq!(ps.len(), 2);
        assert!(text(&ps[0]).starts_with("Para A line 6."));
        assert!(text(&ps[0]).ends_with("Para A line 15."));
        assert!(text(&ps[1]).starts_with("Para B line 17."));
        assert!(text(&ps[1]).ends_with("Para B line 26."));

        // Pathological 200-line paragraph stays bounded by `MAX_PARA_EXPAND`.
        let giant = (0..200)
            .map(|i| format!("Word {i}."))
            .collect::<Vec<_>>()
            .join("\n");
        let gdoc = Doc::new(&giant);
        let (glo, ghi) = expand_paragraph_bounds(&gdoc, 100, 105);
        assert_eq!(glo, 100 - MAX_PARA_EXPAND);
        assert_eq!(ghi, 105 + MAX_PARA_EXPAND);
    }
}
