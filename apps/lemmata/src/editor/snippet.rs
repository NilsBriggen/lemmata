//! CodeMirror's snippets (`${}`, `${name}`, `$0`/`${0}`) and LSP snippets (`$1`, `${1:default}`,
//! `${1|a,b,c|}`, nested placeholders, `$0` exit stop). Fields with the same name (or same numeric
//! LSP ID) are one field with several copies (`\begin{${name}}…\end{${name}}`), edited with a
//! cursor in each; leaving the snippet drops those extra cursors (`editor/snippetCursors.ts`).

use super::buffer::{Change, ChangeSet, Doc, EditKind, Range, Selection};
use super::commands::Indent;
use std::collections::{BTreeMap, HashMap};

/// Parsed snippet output: expanded text, ordered tabstop fields (each with 1+ char ranges),
/// and optional final exit cursor position (`$0` or trailing end-of-snippet).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub text: String,
    pub fields: Vec<Vec<(usize, usize)>>,
    pub exit: Option<usize>,
}

fn default_exit(
    explicit_exit: Option<usize>,
    fields: &[Vec<(usize, usize)>],
    len: usize,
) -> Option<usize> {
    if explicit_exit.is_some() {
        return explicit_exit;
    }
    let last_end = fields.iter().flatten().map(|&(_, b)| b).max()?;
    (last_end < len).then_some(len)
}

/// Parses a Lemmata / CodeMirror snippet template (`${}`, `${name}`, `$0`, `${0}`), tracking
/// balanced braces inside `${...}` (skipping `\`-escaped characters, `ED-5`).
pub fn parse(template: &str) -> Parsed {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut len = 0;
    let mut names: Vec<Option<String>> = Vec::new();
    let mut fields: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut explicit_exit: Option<usize> = None;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && chars.get(i + 1) == Some(&'{') {
            let bs = chars[..i].iter().rev().take_while(|&&c| c == '\\').count();
            if bs % 2 == 0 {
                // Find matching `}` with balanced brace depth, skipping `\` escapes.
                let mut depth = 1usize;
                let mut j = i + 2;
                let mut close = None;
                while j < chars.len() {
                    if chars[j] == '\\' && j + 1 < chars.len() {
                        j += 2;
                        continue;
                    }
                    if chars[j] == '{' {
                        depth += 1;
                    } else if chars[j] == '}' {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(j);
                            break;
                        }
                    }
                    j += 1;
                }
                if let Some(close_idx) = close {
                    let inner: String = chars[i + 2..close_idx].iter().collect();
                    if inner == "0" {
                        explicit_exit = Some(len);
                        i = close_idx + 1;
                        continue;
                    }
                    let n = inner.chars().count();
                    let range = (len, len + n);
                    // `${}` is always a field of its own; a name links its copies.
                    let at = (!inner.is_empty())
                        .then(|| names.iter().position(|x| x.as_deref() == Some(&inner)))
                        .flatten();
                    match at {
                        Some(k) => fields[k].push(range),
                        None => {
                            names.push((!inner.is_empty()).then(|| inner.clone()));
                            fields.push(vec![range]);
                        }
                    }
                    out.push_str(&inner);
                    len += n;
                    i = close_idx + 1;
                    continue;
                }
            }
        }
        // Unescaped `$0` (not followed by another digit) marks the exit stop.
        if chars[i] == '$'
            && chars.get(i + 1) == Some(&'0')
            && !chars.get(i + 2).is_some_and(|c| c.is_ascii_digit())
        {
            let bs = chars[..i].iter().rev().take_while(|&&c| c == '\\').count();
            if bs % 2 == 0 {
                explicit_exit = Some(len);
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        len += 1;
        i += 1;
    }
    let exit = default_exit(explicit_exit, &fields, len);
    Parsed {
        text: out,
        fields,
        exit,
    }
}

/// Parses an LSP snippet string (`$1`, `${1}`, `${1:placeholder}`, `${1|a,b,c|}`, nested
/// placeholders, `$0`/`${0}` exit stop, and `\$`/`\}`/`\\` escapes) tracking tabstops by numeric
/// LSP ID so distinct stops with identical default text (`${1:arg}`, `${2:arg}`) remain unlinked
/// (`ED-4`).
pub fn parse_lsp(template: &str) -> Parsed {
    struct Parser<'a> {
        chars: &'a [char],
        i: usize,
        out: String,
        len: usize,
        stops: BTreeMap<u32, Vec<(usize, usize)>>,
        defaults: HashMap<u32, String>,
        explicit_exit: Option<usize>,
    }

    impl Parser<'_> {
        fn push(&mut self, c: char) {
            self.out.push(c);
            self.len += 1;
        }

        fn push_str(&mut self, s: &str) {
            self.out.push_str(s);
            self.len += s.chars().count();
        }

        fn parse_seq(&mut self, stop_on_brace: bool) {
            while self.i < self.chars.len() {
                let c = self.chars[self.i];
                if stop_on_brace && c == '}' {
                    self.i += 1;
                    return;
                }
                if c == '\\' {
                    if let Some(&next) = self.chars.get(self.i + 1)
                        && matches!(next, '$' | '}' | '\\')
                    {
                        self.push(next);
                        self.i += 2;
                        continue;
                    }
                    self.push('\\');
                    self.i += 1;
                    continue;
                }
                if c == '$' && self.try_dollar() {
                    continue;
                }
                self.push(c);
                self.i += 1;
            }
        }

        fn try_dollar(&mut self) -> bool {
            if self.chars.get(self.i + 1) == Some(&'{') {
                let d_start = self.i + 2;
                let mut j = d_start;
                while j < self.chars.len() && self.chars[j].is_ascii_digit() {
                    j += 1;
                }
                if j == d_start {
                    return false;
                }
                let Ok(id) = self.chars[d_start..j]
                    .iter()
                    .collect::<String>()
                    .parse::<u32>()
                else {
                    return false;
                };
                match self.chars.get(j) {
                    Some(&'}') => {
                        self.i = j + 1;
                        self.record_bare_stop(id);
                        return true;
                    }
                    Some(&':') => {
                        self.i = j + 1;
                        let start = self.len;
                        let byte_start = self.out.len();
                        self.parse_seq(true);
                        let end = self.len;
                        if id == 0 {
                            self.explicit_exit = Some(end);
                        } else {
                            let val = self.out[byte_start..].to_owned();
                            if !val.is_empty() {
                                self.defaults.entry(id).or_insert(val);
                            }
                            self.stops.entry(id).or_default().push((start, end));
                        }
                        return true;
                    }
                    Some(&'|') => {
                        // Choice `${n|a,b,c|}`: use the first option as default text.
                        let mut k = j + 1;
                        let mut first = String::new();
                        let mut in_first = true;
                        let mut closed = None;
                        while k < self.chars.len() {
                            let ch = self.chars[k];
                            if ch == '\\'
                                && let Some(&next) = self.chars.get(k + 1)
                                && matches!(next, ',' | '|' | '\\' | '}' | '$')
                            {
                                if in_first {
                                    first.push(next);
                                }
                                k += 2;
                                continue;
                            }
                            if ch == '|' && self.chars.get(k + 1) == Some(&'}') {
                                closed = Some(k + 2);
                                break;
                            }
                            if ch == ',' {
                                in_first = false;
                            } else if in_first {
                                first.push(ch);
                            }
                            k += 1;
                        }
                        if let Some(after) = closed {
                            self.i = after;
                            let start = self.len;
                            self.push_str(&first);
                            let end = self.len;
                            if id == 0 {
                                self.explicit_exit = Some(end);
                            } else {
                                if !first.is_empty() {
                                    self.defaults.entry(id).or_insert(first);
                                }
                                self.stops.entry(id).or_default().push((start, end));
                            }
                            return true;
                        }
                        return false;
                    }
                    _ => return false,
                }
            }
            if self
                .chars
                .get(self.i + 1)
                .is_some_and(|c| c.is_ascii_digit())
            {
                let d_start = self.i + 1;
                let mut j = d_start;
                while j < self.chars.len() && self.chars[j].is_ascii_digit() {
                    j += 1;
                }
                let Ok(id) = self.chars[d_start..j]
                    .iter()
                    .collect::<String>()
                    .parse::<u32>()
                else {
                    return false;
                };
                self.i = j;
                self.record_bare_stop(id);
                return true;
            }
            false
        }

        fn record_bare_stop(&mut self, id: u32) {
            if id == 0 {
                self.explicit_exit = Some(self.len);
            } else {
                let start = self.len;
                if let Some(def) = self.defaults.get(&id).cloned() {
                    self.push_str(&def);
                }
                self.stops.entry(id).or_default().push((start, self.len));
            }
        }
    }

    let chars: Vec<char> = template.chars().collect();
    let mut p = Parser {
        chars: &chars,
        i: 0,
        out: String::new(),
        len: 0,
        stops: BTreeMap::new(),
        defaults: HashMap::new(),
        explicit_exit: None,
    };
    p.parse_seq(false);
    let fields: Vec<Vec<(usize, usize)>> = p.stops.into_values().collect();
    let exit = default_exit(p.explicit_exit, &fields, p.len);
    Parsed {
        text: p.out,
        fields,
        exit,
    }
}

fn expand_indentation(d: &Doc, from: usize, template: &str, indent: Indent) -> String {
    let line = d.line(d.line_of(from));
    let lead: String = line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let eol = d.eol;
    template
        .replace("\r\n", "\n")
        .split('\n')
        .enumerate()
        .map(|(i, l)| {
            let tabs = l.chars().take_while(|c| *c == '\t').count();
            let body: String = l.chars().skip(tabs).collect();
            let ind = if i == 0 { String::new() } else { lead.clone() };
            format!("{ind}{}{body}", indent.unit().repeat(tabs))
        })
        .collect::<Vec<_>>()
        .join(eol)
}

fn insert_parsed(
    d: &mut Doc,
    from: usize,
    to: usize,
    parsed: Parsed,
) -> (Vec<Vec<(usize, usize)>>, Option<usize>) {
    let fields: Vec<Vec<(usize, usize)>> = parsed
        .fields
        .into_iter()
        .map(|f| f.into_iter().map(|(a, b)| (from + a, from + b)).collect())
        .collect();
    let exit = parsed.exit.map(|e| from + e);
    let end = from + parsed.text.chars().count();
    let sel = match fields.first() {
        Some(f) => Selection::normalized(f.iter().map(|&(a, b)| Range::new(a, b)).collect(), 0),
        None => Selection::cursor(exit.unwrap_or(end)),
    };
    d.apply(
        ChangeSet::new(vec![Change {
            from,
            to,
            insert: parsed.text,
        }]),
        sel,
        EditKind::Other,
    );
    (fields, exit)
}

/// CodeMirror's `snippet(template)` applied over `from..to`: later lines get the line's
/// indentation, and leading tabs become the indentation unit. Returns `(fields, exit)`.
pub fn insert(
    d: &mut Doc,
    from: usize,
    to: usize,
    template: &str,
    indent: Indent,
) -> (Vec<Vec<(usize, usize)>>, Option<usize>) {
    let text = expand_indentation(d, from, template, indent);
    insert_parsed(d, from, to, parse(&text))
}

/// Inserts an LSP-syntax snippet over `from..to`, returning `(fields, exit)` (`ED-4`).
pub fn insert_lsp(
    d: &mut Doc,
    from: usize,
    to: usize,
    template: &str,
    indent: Indent,
) -> (Vec<Vec<(usize, usize)>>, Option<usize>) {
    let text = expand_indentation(d, from, template, indent);
    insert_parsed(d, from, to, parse_lsp(&text))
}

/// A snippet being filled in.
#[derive(Clone, Debug)]
pub struct Active {
    pub fields: Vec<Vec<(usize, usize)>>,
    pub current: usize,
    /// Where final Tab exits the snippet (`$0` or past the closing delimiter, `ED-5`).
    pub exit: Option<usize>,
}

impl Active {
    /// Starts stepping through `fields` with optional `exit` stop. Activates for multiple fields,
    /// linked copies, or a single field that has an `exit` stop past its end (`ED-5`).
    pub fn start(fields: Vec<Vec<(usize, usize)>>, exit: Option<usize>) -> Option<Self> {
        let active = Self {
            fields,
            current: 0,
            exit,
        };
        active.is_valid().then_some(active)
    }

    /// True while this snippet still has something meaningful to step to. For a single non-linked
    /// field, deleting the closing delimiter collapses `exit <= field.end` and ends the snippet.
    pub fn is_valid(&self) -> bool {
        if self.fields.is_empty() {
            return false;
        }
        if self.fields.len() == 1 && self.fields[0].len() == 1 {
            let (start, end) = self.fields[0][0];
            return self.exit.is_some_and(|e| e < start || e > end);
        }
        true
    }

    /// Fields grow with what is typed at their edges; `exit` follows document changes.
    pub fn map(&mut self, journal: &[ChangeSet]) {
        for f in &mut self.fields {
            for r in f.iter_mut() {
                *r = (
                    Doc::map_through(journal, r.0, -1),
                    Doc::map_through(journal, r.1, 1),
                );
            }
        }
        if let Some(e) = &mut self.exit {
            *e = Doc::map_through(journal, *e, -1);
        }
    }

    /// Every cursor and selection is inside some field.
    pub fn contains(&self, s: &Selection) -> bool {
        s.ranges.iter().all(|r| {
            self.fields
                .iter()
                .flatten()
                .any(|&(a, b)| r.from() >= a && r.to() <= b)
        })
    }

    /// Selects field `k` in all its copies.
    pub fn select(&self, k: usize) -> Selection {
        Selection::normalized(
            self.fields[k]
                .iter()
                .map(|&(a, b)| Range::new(a, b))
                .collect(),
            0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_linked_field_and_single_field_with_exit_are_active() {
        assert!(Active::start(vec![vec![(1, 1), (5, 5)]], None).is_some());
        assert!(Active::start(vec![vec![(1, 1)]], None).is_none());
        assert!(Active::start(vec![vec![(1, 1)]], Some(1)).is_none());
        // ED-5: single field with exit past field end activates so Tab jumps past `}`.
        let mut active = Active::start(vec![vec![(8, 8)]], Some(9)).unwrap();
        assert!(active.is_valid());
        // Deleting the closing delimiter collapses `exit <= field.1` and invalidates the snippet.
        active.map(&[ChangeSet::new(vec![Change::delete(8, 9)])]);
        assert_eq!(active.exit, Some(8));
        assert!(!active.is_valid());
    }

    #[test]
    fn named_fields_link_and_empty_ones_stand_alone() {
        let p = parse("\\begin{${name}}\n${}\n\\end{${name}} ${}");
        assert_eq!(p.text, "\\begin{name}\n\n\\end{name} ");
        assert_eq!(
            p.fields,
            vec![vec![(7, 11), (19, 23)], vec![(13, 13)], vec![(25, 25)]]
        );
        assert_eq!(p.exit, None);
    }

    #[test]
    fn balanced_braces_and_explicit_exit_stop_in_parse() {
        // ED-5: nested braces inside `${...}` and explicit `$0`/`${0}`.
        let p = parse("\\int ${\\mathrm{d}x} + ${y}$0!");
        assert_eq!(p.text, "\\int \\mathrm{d}x + y!");
        assert_eq!(p.fields, vec![vec![(5, 16)], vec![(19, 20)]]);
        assert_eq!(p.exit, Some(20));

        let p2 = parse("\\textbf{${word}}${0} after");
        assert_eq!(p2.text, "\\textbf{word} after");
        assert_eq!(p2.fields, vec![vec![(8, 12)]]);
        assert_eq!(p2.exit, Some(13));

        // Escaped `\$0` is literal text, not an exit stop.
        let p3 = parse("cost \\$0 ${a}");
        assert_eq!(p3.text, "cost \\$0 a");
        assert_eq!(p3.fields, vec![vec![(9, 10)]]);
        assert_eq!(p3.exit, None);

        // Escaped `\${foo}` and `\${0}` stay literal, while `\\${foo}` (even backslashes) parses.
        let p4 = parse("\\${foo} \\${0}");
        assert_eq!(p4.text, "\\${foo} \\${0}");
        assert!(p4.fields.is_empty());
        assert_eq!(p4.exit, None);

        let p5 = parse("\\\\${foo}\\\\${0}");
        assert_eq!(p5.text, "\\\\foo\\\\");
        assert_eq!(p5.fields, vec![vec![(2, 5)]]);
        assert_eq!(p5.exit, Some(7));
    }

    #[test]
    fn inserts_with_the_line_indentation_and_selects_the_first_field() {
        let mut d = Doc::new("  x");
        let (fields, exit) = insert(
            &mut d,
            3,
            3,
            "\\begin{a}\n\t\\item ${}\n\\end{a}",
            Indent::Spaces(2),
        );
        assert_eq!(d.text(), "  x\\begin{a}\n    \\item \n  \\end{a}");
        assert_eq!(fields.len(), 1);
        assert_eq!(d.selection.main().head, fields[0][0].0);
        // ED-5: exit is past `\end{a}`, so single-field snippet activates to allow Tab-out.
        assert_eq!(exit, Some(d.len()));
        assert!(Active::start(fields, exit).is_some());
    }

    #[test]
    fn parse_lsp_keeps_distinct_numeric_ids_unlinked_and_handles_choices_nesting_and_escapes() {
        // ED-4: identical default texts with distinct numeric IDs stay separate unlinked stops.
        let p = parse_lsp("\\frac{${1:arg}}{${2:arg}}");
        assert_eq!(p.text, "\\frac{arg}{arg}");
        assert_eq!(p.fields, vec![vec![(6, 9)], vec![(11, 14)]]);
        assert_eq!(p.exit, Some(15));

        // Same numeric ID mirrors across occurrences (including bare `$1`).
        let p = parse_lsp("\\\\begin{${1:env}}\n\t$0\n\\\\end{$1}");
        assert_eq!(p.text, "\\begin{env}\n\t\n\\end{env}");
        assert_eq!(p.fields, vec![vec![(7, 10), (19, 22)]]);
        assert_eq!(p.exit, Some(13));

        // Choice placeholder picks the first option and unescapes `\,` / `\|`.
        let p = parse_lsp("\\begin{figure}[${1|htbp,h,t,b|}]\n$0\n\\end{figure}");
        assert_eq!(p.text, "\\begin{figure}[htbp]\n\n\\end{figure}");
        assert_eq!(p.fields, vec![vec![(15, 19)]]);
        assert_eq!(p.exit, Some(21));

        let p = parse_lsp("${1|a\\,b,c\\|d|}");
        assert_eq!(p.text, "a,b");
        assert_eq!(p.fields, vec![vec![(0, 3)]]);

        // Nested placeholders keep numeric stop ordering (1 before 2 before 3).
        let p = parse_lsp("\\frac{${1:a + ${2:b}}}{${3:c}}");
        assert_eq!(p.text, "\\frac{a + b}{c}");
        assert_eq!(
            p.fields,
            vec![vec![(6, 11)], vec![(10, 11)], vec![(13, 14)]]
        );
        assert_eq!(p.exit, Some(15));

        // Escapes: `\$`, `\}`, `\\`.
        let p = parse_lsp("\\$1 ${1:x\\}y} \\\\\\$0");
        assert_eq!(p.text, "$1 x}y \\$0");
        assert_eq!(p.fields, vec![vec![(3, 6)]]);
        assert_eq!(p.exit, Some(10));

        // Out-of-order numeric IDs sort numerically (1, 2, 10).
        let p = parse_lsp("${10:ten} ${2:two} ${1:one}");
        assert_eq!(p.text, "ten two one");
        assert_eq!(p.fields, vec![vec![(8, 11)], vec![(4, 7)], vec![(0, 3)]]);
        assert_eq!(p.exit, None);

        // Literal `{` and escaped `\}` inside nested placeholders must not stall closing `}`.
        let p = parse_lsp("${1:outer ${2:inner \\{x\\}}}");
        assert_eq!(p.text, "outer inner \\{x}");
        assert_eq!(p.fields, vec![vec![(0, 16)], vec![(6, 16)]]);
        assert_eq!(p.exit, None);

        // Spec-compliant LSP-escaped LaTeX braces `\\{x\\\}` inside a placeholder.
        let p = parse_lsp("\\frac{${1:\\\\{x\\\\\\}}}{${2:y}}");
        assert_eq!(p.text, "\\frac{\\{x\\}}{y}");
        assert_eq!(p.fields, vec![vec![(6, 11)], vec![(13, 14)]]);
        assert_eq!(p.exit, Some(15));

        // Unmatched literal `{` as placeholder default text closes cleanly at `}`.
        let p = parse_lsp("${1:{}${2:b}");
        assert_eq!(p.text, "{b");
        assert_eq!(p.fields, vec![vec![(0, 1)], vec![(1, 2)]]);

        // Malformed unclosed choice falls back to literal text without panicking.
        let p = parse_lsp("pre ${1|a,b");
        assert_eq!(p.text, "pre ${1|a,b");
        assert!(p.fields.is_empty());

        // `$0` inside a nested placeholder and leading `$0` before a single field.
        let p = parse_lsp("${1:a$0b}");
        assert_eq!(p.text, "ab");
        assert_eq!(p.fields, vec![vec![(0, 2)]]);
        assert_eq!(p.exit, Some(1));

        let p = parse_lsp("\\label{$0}\\section{${1:title}}");
        assert_eq!(p.text, "\\label{}\\section{title}");
        assert_eq!(p.fields, vec![vec![(17, 22)]]);
        assert_eq!(p.exit, Some(7));
        assert!(Active::start(p.fields, p.exit).is_some());
    }
}
