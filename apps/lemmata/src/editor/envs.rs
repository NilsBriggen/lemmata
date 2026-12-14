//! Keeps `\begin{X}` and `\end{X}` in step, like Overleaf (editor/environments.ts): rename one and
//! the other follows, Enter after an unclosed `\begin{X}` adds the `\end{X}`, and a `\begin` or
//! `\end` without a partner gets a dotted underline.

use super::buffer::{Change, ChangeSet, Doc, EditKind, Range, Selection};
use super::commands::{Indent, comment_start};
use regex::Regex;
use std::sync::{Arc, LazyLock};

static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\(begin|end)\{([^{}\n]*)\}").unwrap());
static NEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\(?:begin|end)\s*\{").unwrap());
/// A line that is only `\begin{X}`, maybe with arguments: `[h]`, `{python}`, `{p{3cm}l}`.
static OPENING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(\s*)\\begin\{([^{}]+)\}(?:\s*\[[^\]\n]*\]|\s*\{(?:[^{}\n]|\{[^{}\n]*\})*\})*\s*$",
    )
    .unwrap()
});

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub begin: bool,
    pub name: String,
    /// The name between the braces, in chars.
    pub from: usize,
    pub to: usize,
    /// 0-based line number of this token.
    pub line: usize,
    /// Index of the partner token, if paired.
    pub partner: Option<usize>,
}

impl Token {
    /// Char offset of the leading `\` in `\begin{...}` or `\end{...}`.
    pub fn start(&self) -> usize {
        self.from - if self.begin { 7 } else { 5 }
    }
}

/// All `\begin`/`\end` tokens, paired by nesting. Commented parts are skipped.
pub fn tokens(d: &Doc) -> Arc<Vec<Token>> {
    tokens_inner(d).0
}

/// How `tokens_inner` got its answer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    Cached,
    Patched,
    Scanned,
}

/// The tokens of one version, with enough of its shape to patch them after an edit (`E-02`).
pub(super) struct EnvCache {
    version: u64,
    tokens: Arc<Vec<Token>>,
    /// Lines and chars of the scanned text, to shift the tail after an edit.
    lines: usize,
    chars: usize,
}

fn tokens_inner(d: &Doc) -> (Arc<Vec<Token>>, Answer) {
    let mut cache = d.env_tokens.borrow_mut();
    if let Some(c) = &*cache
        && c.version == d.version
    {
        return (c.tokens.clone(), Answer::Cached);
    }
    // The span covers every change since `base`, so it can patch a cache scanned at `base`.
    let span = d.env_edit.take();
    let patched = match (&*cache, span) {
        (Some(c), Some((base, from, tail))) if base == c.version => patch(d, c, from, tail),
        _ => None,
    };
    let (t, how) = match patched {
        Some(t) => (Arc::new(t), Answer::Patched),
        None => (Arc::new(scan(d)), Answer::Scanned),
    };
    *cache = Some(EnvCache {
        version: d.version,
        tokens: t.clone(),
        lines: d.line_count(),
        chars: d.len(),
    });
    (t, how)
}

fn scan(d: &Doc) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    let mut literal: Option<String> = None;
    let mut next = 0;
    scan_lines(d, 0, d.line_count(), &mut next, &mut literal, &mut out);
    pair(&mut out);
    out
}

/// Patches `c` from the lines `[from, old_end]` the span `(from, tail)` covers (`E-02`): rescans
/// from `from` until the literal state matches the old one again, then shifts the tail.
fn patch(d: &Doc, c: &EnvCache, from: usize, tail: usize) -> Option<Vec<Token>> {
    if from >= d.line_count() {
        return None;
    }
    let old_end = c.lines.checked_sub(1)?.saturating_sub(tail);
    if from > old_end {
        return None;
    }
    let delta_lines = d.line_count() as isize - c.lines as isize;
    let new_end = (old_end as isize + delta_lines).max(from as isize) as usize;
    let delta_chars = d.len() as isize - c.chars as isize;
    let old = &c.tokens;
    let prefix = old.partition_point(|t| t.line < from);
    let mut out: Vec<Token> = old[..prefix].to_vec();
    // The literal environment open at `from`, in the old text and in the rescan.
    let mut literal: Option<String> = None;
    for t in &old[..prefix] {
        literal_step(&mut literal, t);
    }
    let mut old_idx = prefix;
    let mut old_literal = literal.clone();
    let mut next = d.line_start(from);
    let mut nl = from;
    let mut converged = false;
    while nl < d.line_count() {
        if nl > new_end {
            let ol = (nl as isize - delta_lines) as usize;
            while old_idx < old.len() && old[old_idx].line < ol {
                literal_step(&mut old_literal, &old[old_idx]);
                old_idx += 1;
            }
            // Same literal state and untouched lines: the rest rescans exactly as before.
            if old_literal == literal {
                converged = true;
                break;
            }
        }
        scan_lines(d, nl, nl + 1, &mut next, &mut literal, &mut out);
        nl += 1;
    }
    if converged {
        for t in &old[old_idx..] {
            let mut t = t.clone();
            t.line = (t.line as isize + delta_lines) as usize;
            t.from = (t.from as isize + delta_chars) as usize;
            t.to = (t.to as isize + delta_chars) as usize;
            out.push(t);
        }
    }
    pair(&mut out);
    Some(out)
}

/// The literal environment after token `t`, as the scan enters and leaves verbatim blocks.
fn literal_step(literal: &mut Option<String>, t: &Token) {
    match literal {
        Some(name) if !t.begin && *name == t.name => *literal = None,
        None if t.begin && super::commands::VERBATIM.contains(&t.name.as_str()) => {
            *literal = Some(t.name.clone());
        }
        _ => {}
    }
}

/// Pairs `\begin`/`\end` by nesting, the innermost same-named begin with each end.
fn pair(out: &mut [Token]) {
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..out.len() {
        out[i].partner = None;
        if out[i].begin {
            stack.push(i);
        } else if let Some(pos) = stack.iter().rposition(|&b| out[b].name == out[i].name) {
            let b = stack[pos];
            out[i].partner = Some(b);
            out[b].partner = Some(i);
            stack.truncate(pos);
        }
    }
}

/// Scans lines `from..to`, appending their tokens; `next` is the char offset of line `from`,
/// `literal` the verbatim environment open there.
fn scan_lines(
    d: &Doc,
    from: usize,
    to: usize,
    next: &mut usize,
    literal: &mut Option<String>,
    out: &mut Vec<Token>,
) {
    // Typed at every key near a token, in thesis-sized files: lines are borrowed from the rope,
    // and only those that can hold a token are looked at.
    for line_no in from..to {
        let slice = d.rope.line(line_no);
        let start = *next;
        *next += slice.len_chars();
        let owned;
        let line = match slice.as_str() {
            Some(l) => l,
            None => {
                owned = slice.to_string();
                &owned
            }
        };
        if !line.contains("\\begin") && !line.contains("\\end") {
            continue;
        }
        let line = line.trim_end_matches(['\n', '\r']);
        let comment_from = |slice: &str, base: usize| -> Option<usize> {
            comment_start(slice)
                .map(|c| base + slice.char_indices().nth(c).map_or(slice.len(), |(b, _)| b))
        };
        let mut comment = if literal.is_some() {
            None
        } else {
            comment_from(line, 0)
        };
        for m in TOKEN.captures_iter(line) {
            let whole = m.get(0).unwrap();
            if comment.is_some_and(|c| whole.start() >= c) {
                break;
            }
            // Odd number of backslashes before `\begin`/`\end` means `\\` line break + literal text (`BUG-109`).
            let bs_before = line.as_bytes()[..whole.start()]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            if literal.is_none() && bs_before % 2 == 1 {
                continue;
            }
            let name = m.get(2).unwrap();
            if let Some(v) = &*literal {
                if &m[1] != "end" || name.as_str() != v {
                    continue;
                }
                *literal = None;
                comment = comment_from(&line[whole.end()..], whole.end());
            } else if &m[1] == "begin" && super::commands::VERBATIM.contains(&name.as_str()) {
                *literal = Some(name.as_str().to_owned());
                comment = None;
            }
            let from = start + line[..name.start()].chars().count();
            out.push(Token {
                begin: &m[1] == "begin",
                name: name.as_str().into(),
                from,
                to: from + name.as_str().chars().count(),
                line: line_no,
                partner: None,
            });
        }
    }
}

/// The name-aware stack of environments open strictly before char offset `pos` (outermost first).
/// Tokens that span across `pos` (cursor inside `\begin{...}` or `\end{...}`) have not completed yet.
pub fn open_envs_at(d: &Doc, pos: usize) -> Vec<Token> {
    let toks = tokens(d);
    let mut stack: Vec<usize> = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        if t.to + 1 > pos {
            break;
        }
        if t.begin {
            stack.push(i);
        } else if let Some(k) = stack.iter().rposition(|&b| toks[b].name == t.name) {
            stack.truncate(k);
        }
    }
    stack.into_iter().map(|i| toks[i].clone()).collect()
}

/// The innermost environment open strictly before char offset `pos` (`ED-6`).
pub fn open_env_at(d: &Doc, pos: usize) -> Option<Token> {
    open_envs_at(d, pos).pop()
}

/// Whether line `n` could hold a token, so an edit there is worth checking.
pub fn near_token(d: &Doc, n: usize) -> bool {
    NEAR.is_match(&d.line(n))
}

/// The partner edit after `change` (one change, applied to the text `before` was scanned from)
/// renamed one half of a pair that matched.
pub fn paired_edit(before: &[Token], change: &ChangeSet, after: &Doc) -> Option<ChangeSet> {
    let [c] = change.0.as_slice() else {
        return None;
    };
    let i = before
        .iter()
        .position(|t| c.from >= t.from && c.to <= t.to)?;
    let tok = &before[i];
    let other = &before[tok.partner?];
    // Only follow when they matched before this edit.
    if other.name != tok.name {
        return None;
    }
    let (from, to) = (change.map(tok.from, -1), change.map(tok.to, 1));
    let name = after.slice(from, to);
    if name.contains(['{', '}', '\n']) {
        return None;
    }
    let (pf, pt) = (change.map(other.from, -1), change.map(other.to, 1));
    if after.slice(pf, pt) == name {
        return None;
    }
    Some(ChangeSet::new(vec![Change {
        from: pf,
        to: pt,
        insert: name,
    }]))
}

/// Enter right after an unclosed `\begin{X}`: adds the `\end{X}` below, the cursor in between.
pub fn close_environment(d: &mut Doc, indent: Indent) -> bool {
    let sel = d.selection.main();
    if !sel.is_empty() || d.selection.ranges.len() > 1 {
        return false;
    }
    let n = d.line_of(sel.head);
    let line = d.line(n);
    let Some(m) = OPENING.captures(&line) else {
        return false;
    };
    // Typing `\begin{` closes the brace, so the caret often still sits before it.
    let end = d.line_end(n);
    if !matches!(d.slice(sel.head, end).trim_end(), "" | "}" | "]") {
        return false;
    }
    let start = d.line_start(n);
    let toks = tokens(d);
    let Some(here) = toks
        .iter()
        .find(|t| t.begin && t.from >= start && t.to <= sel.head)
    else {
        return false;
    };
    if here.partner.is_some() {
        return false;
    }
    let lead = &m[1];
    let eol = d.eol;
    let body = format!("{eol}{lead}{}", indent.unit());
    let insert = format!("{body}{eol}{lead}\\end{{{}}}", &m[2]);
    let at = end + body.chars().count();
    d.apply(
        ChangeSet::new(vec![Change::insert(end, insert)]),
        Selection::single(Range::cursor(at)),
        EditKind::Other,
    );
    true
}

/// The `\begin{x}` / `\end{x}` spans (backslash to closing brace) that have no partner.
pub fn unmatched(d: &Doc) -> Vec<(usize, usize)> {
    let toks = tokens(d);
    toks.iter()
        // Paired by nesting but named differently: `\begin{itemize}` … `\end{enumerate}`.
        .filter(|t| t.partner.is_none_or(|p| toks[p].name != t.name))
        .map(|t| (t.from - if t.begin { 7 } else { 5 }, t.to + 1))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(text: &str, c: Change) -> String {
        let mut d = Doc::new(text);
        let before = tokens(&d);
        let set = ChangeSet::new(vec![c]);
        d.apply(set.clone(), Selection::cursor(0), EditKind::Input);
        if let Some(p) = paired_edit(&before, &set, &d) {
            d.apply_merged(p);
        }
        d.text()
    }

    // environments.test.ts
    #[test]
    fn pairs_nested_environments_and_skips_comments() {
        let t = tokens(&Doc::new("\\begin{a}\\begin{b}\\end{b}\\end{a}"));
        assert_eq!(
            t.iter().map(|x| x.partner).collect::<Vec<_>>(),
            [Some(3), Some(2), Some(1), Some(0)]
        );
        assert_eq!(
            tokens(&Doc::new("% \\begin{a}\n\\begin{b}\n\\end{b}")).len(),
            2
        );
    }

    #[test]
    fn renaming_one_half_renames_the_other() {
        assert_eq!(
            edit(
                "\\begin{itemize}\n\\item x\n\\end{itemize}",
                Change::insert(14, "s")
            ),
            "\\begin{itemizes}\n\\item x\n\\end{itemizes}"
        );
        let t = "\\begin{a}\nx\n\\end{a}";
        let pos = t.rfind("a}").unwrap();
        assert_eq!(
            edit(
                t,
                Change {
                    from: pos,
                    to: pos + 1,
                    insert: "equation".into()
                }
            ),
            "\\begin{equation}\nx\n\\end{equation}"
        );
        assert_eq!(
            edit("\\begin{a}\n\\end{b}", Change::insert(7, "z")),
            "\\begin{za}\n\\end{b}"
        );
    }

    #[test]
    fn one_undo_reverts_both_halves() {
        let mut d = Doc::new("\\begin{a}\n\\end{a}");
        let before = tokens(&d);
        let set = ChangeSet::new(vec![Change::insert(8, "b")]);
        d.apply(set.clone(), Selection::cursor(9), EditKind::Input);
        d.apply_merged(paired_edit(&before, &set, &d).unwrap());
        assert_eq!(d.text(), "\\begin{ab}\n\\end{ab}");
        d.undo();
        assert_eq!(d.text(), "\\begin{a}\n\\end{a}");
    }

    #[test]
    fn mismatched_names_are_both_flagged() {
        let d = Doc::new("\\begin{itemize}\n\\end{enumerate}");
        assert_eq!(unmatched(&d), [(0, 15), (16, 31)]);
    }

    #[test]
    fn begin_and_end_inside_verbatim_are_text() {
        let d = Doc::new("\\begin{verbatim}\n\\end{itemize}\n\\end{verbatim}");
        assert!(unmatched(&d).is_empty());
        let t = tokens(&d);
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].name, "verbatim");
    }

    #[test]
    fn enter_closes_an_open_environment_once() {
        let mut d = Doc::new("\\begin{itemize}");
        d.selection = Selection::cursor(15);
        assert!(close_environment(&mut d, Indent::Spaces(2)));
        assert_eq!(d.text(), "\\begin{itemize}\n  \n\\end{itemize}");
        assert_eq!(d.selection.main().head, 18);
        let mut d = Doc::new("\\begin{itemize}");
        d.selection = Selection::cursor(15);
        assert!(close_environment(&mut d, Indent::Tab));
        assert_eq!(d.text(), "\\begin{itemize}\n\t\n\\end{itemize}");
        let mut d = Doc::new("\\begin{itemize}\n\\end{itemize}");
        d.selection = Selection::cursor(15);
        assert!(!close_environment(&mut d, Indent::Spaces(2)));
        // Arguments after the name, and the caret still before an auto-closed brace.
        for (text, caret, closed) in [
            (
                "\\begin{minted}{python}",
                22,
                "\\begin{minted}{python}\n  \n\\end{minted}",
            ),
            (
                "\\begin{minted}{python}",
                21,
                "\\begin{minted}{python}\n  \n\\end{minted}",
            ),
            ("\\begin{minted}", 13, "\\begin{minted}\n  \n\\end{minted}"),
            (
                "\\begin{figure}[h]",
                16,
                "\\begin{figure}[h]\n  \n\\end{figure}",
            ),
            (
                "  \\begin{tabular}{p{3cm}l}",
                26,
                "  \\begin{tabular}{p{3cm}l}\n    \n  \\end{tabular}",
            ),
        ] {
            let mut d = Doc::new(text);
            d.selection = Selection::cursor(caret);
            assert!(
                close_environment(&mut d, Indent::Spaces(2)),
                "{text} at {caret}"
            );
            assert_eq!(d.text(), closed);
        }
        // Not in the middle of the name, nor before text that isn't a closing brace.
        let mut d = Doc::new("\\begin{minted} x");
        d.selection = Selection::cursor(14);
        assert!(!close_environment(&mut d, Indent::Spaces(2)));
        assert_eq!(
            unmatched(&Doc::new("\\begin{a}\n\\begin{b}\n\\end{b}")),
            [(0, 9)]
        );
    }

    #[test]
    fn name_aware_stack_pairs_outer_env_when_inner_is_unclosed() {
        // ED-6 / BUG-033: unclosed inner `\begin{itemize}` inside closed `\begin{document}...\end{document}`
        // must pair `document` with `document`, leaving `itemize` unpaired so Enter auto-closes it.
        let src = "\\begin{document}\n\\begin{itemize}\n\\end{document}";
        let d = Doc::new(src);
        let toks = tokens(&d);
        assert_eq!(toks.len(), 3);
        assert_eq!(
            (toks[0].name.as_str(), toks[0].line, toks[0].partner),
            ("document", 0, Some(2))
        );
        assert_eq!(
            (toks[1].name.as_str(), toks[1].line, toks[1].partner),
            ("itemize", 1, None)
        );
        assert_eq!(
            (toks[2].name.as_str(), toks[2].line, toks[2].partner),
            ("document", 2, Some(0))
        );
        assert_eq!(unmatched(&d), [(17, 32)]);

        // `open_env_at` reports `itemize` before `\end{document}` and `None` after it.
        assert_eq!(
            open_env_at(&d, 33).map(|t| (t.name, t.line)),
            Some(("itemize".into(), 1))
        );
        // Inside `\begin{item|ize}` (before `}`), `itemize` is not open yet; inside `\end{doc|ument}`,
        // `document` has not closed yet.
        assert_eq!(
            open_env_at(&d, 26).map(|t| (t.name, t.line)),
            Some(("document".into(), 0))
        );
        assert_eq!(
            open_env_at(&d, 40).map(|t| (t.name, t.line)),
            Some(("itemize".into(), 1))
        );
        assert_eq!(open_env_at(&d, d.len()), None);

        // Enter right after `\begin{itemize}` inside `\begin{document}...\end{document}` inserts `\end{itemize}`.
        let mut d = Doc::new(src);
        d.selection = Selection::cursor(32);
        assert!(close_environment(&mut d, Indent::Spaces(2)));
        assert_eq!(
            d.text(),
            "\\begin{document}\n\\begin{itemize}\n  \n\\end{itemize}\n\\end{document}"
        );
    }

    #[test]
    fn escaped_backslashes_before_begin_are_ignored() {
        // BUG-109: `\\begin{foo}` (odd preceding `\`) is a line break + text; `\\\begin{foo}` (even) is real.
        let d = Doc::new("a \\\\begin{foo}\n\\\\\\begin{bar}\n\\end{bar}");
        let toks = tokens(&d);
        assert_eq!(toks.len(), 2);
        assert_eq!(toks[0].name, "bar");
        assert_eq!(toks[0].line, 1);
        assert_eq!(toks[0].partner, Some(1));
        assert_eq!(toks[1].name, "bar");
        assert_eq!(toks[1].line, 2);
    }

    #[test]
    fn percent_inside_verbatim_does_not_hide_end_verbatim() {
        // `%` is literal text inside verbatim, while `%` after `\end{verbatim}` is a real comment.
        let d = Doc::new(
            "\\begin{verbatim}\nprintf(\"%d\"); \\end{verbatim} % \\begin{fake}\n\\begin{itemize}\n\\end{itemize}",
        );
        let toks = tokens(&d);
        let names: Vec<(bool, &str)> = toks.iter().map(|t| (t.begin, t.name.as_str())).collect();
        assert_eq!(
            names,
            vec![
                (true, "verbatim"),
                (false, "verbatim"),
                (true, "itemize"),
                (false, "itemize"),
            ]
        );
    }

    /// Property: after any sequence of edits (and undos/redos), the incrementally patched token
    /// list equals a full scan, and the patch path really runs (`E-02`).
    #[test]
    fn incremental_tokens_match_a_full_scan_across_random_edits() {
        // A small deterministic PRNG, so a failure is reproducible.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let pieces = [
            "a",
            "b",
            " ",
            "\n",
            "\\begin{a}",
            "\\end{a}",
            "\\begin{verbatim}",
            "\\end{verbatim}",
            "%",
            "\\\\",
            "{",
            "}",
            "\\begin{itemize}",
            "\\end{itemize}",
        ];
        let mut d = Doc::new(
            "\\begin{document}\nhi\n\\begin{itemize}\n\\item x\n\\end{itemize}\n\\end{document}\n",
        );
        let _ = tokens(&d);
        let (mut patched, mut scanned) = (0, 0);
        for step in 0..400 {
            // Sometimes several edits pile up before the cache looks again.
            for _ in 0..1 + rnd() % 3 {
                let len = d.len();
                let from = if len == 0 { 0 } else { rnd() as usize % len };
                let del = if len > from {
                    (rnd() as usize % 9).min(len - from)
                } else {
                    0
                };
                let ins = pieces[rnd() as usize % pieces.len()];
                let change = ChangeSet::new(vec![Change {
                    from,
                    to: from + del,
                    insert: ins.into(),
                }]);
                d.apply(change, Selection::cursor(0), EditKind::Input);
            }
            if step % 7 == 3 {
                d.undo();
            } else if step % 11 == 5 {
                d.redo();
            }
            let (inc, how) = tokens_inner(&d);
            match how {
                Answer::Patched => patched += 1,
                Answer::Scanned => scanned += 1,
                Answer::Cached => {}
            }
            assert_eq!(
                inc.as_ref(),
                &scan(&d),
                "step {step} ({how:?}): {:?}",
                d.text()
            );
        }
        assert!(
            patched > 100,
            "the incremental path must actually run: {patched} patched, {scanned} scanned"
        );
    }
}
