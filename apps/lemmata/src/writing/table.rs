//! Figures and tables to insert (writing/table.ts): tab-separated text from a spreadsheet as a
//! booktabs tabular, whitespace-only column alignment (`WR-5`), and the blocks the Figure and
//! Table dialogs make (`WR-6`).

use crate::editor::buffer::Doc;
use crate::editor::envs;

/// Tabular-family environments where pasted TSV becomes rows (`tsv_to_rows`) and
/// `align_table_columns` operates (`WR-5`).
#[allow(dead_code)]
pub const TABULAR_ENVS: &[&str] = &[
    "tabular",
    "tabular*",
    "tabularx",
    "tabulary",
    "longtable",
    "supertabular",
    "xtabular",
    "tblr",
    "longtblr",
    "talltblr",
    "array",
];

/// Whether `name` is a `tabular`-family LaTeX environment.
#[allow(dead_code)]
pub fn is_tabular_env(name: &str) -> bool {
    TABULAR_ENVS.contains(&name)
}

/// LaTeX's special characters, escaped.
#[allow(dead_code)]
pub fn escape_latex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        push_escaped_char(&mut out, c);
    }
    out
}

fn push_escaped_char(out: &mut String, c: char) {
    match c {
        '\\' => out.push_str("\\textbackslash{}"),
        '~' => out.push_str("\\textasciitilde{}"),
        '^' => out.push_str("\\textasciicircum{}"),
        '&' | '%' | '$' | '#' | '_' | '{' | '}' => {
            out.push('\\');
            out.push(c);
        }
        c => out.push(c),
    }
}

/// Finds the byte index of the closing unescaped single `$` (not `$$`) starting at `from`.
fn find_closing_dollar(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 1;
            if let Some(ch) = s[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                i += 2;
                continue;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Finds the byte index of the closing unescaped `$$` starting at `from`.
fn find_closing_double_dollar(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 1;
            if let Some(ch) = s[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'$') {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Finds the byte index of the closing unescaped `\)` starting at `from`.
fn find_closing_paren_math(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if bytes.get(i + 1) == Some(&b')') {
                return Some(i);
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

/// Escapes a spreadsheet table cell for LaTeX while preserving balanced inline math
/// (`$...$`, `$$...$$`, and `\(...\)`) verbatim (`WR-5`). Unbalanced `$` (e.g. `$100`) is escaped.
pub fn escape_cell_preserving_math(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                if let Some(end) = find_closing_double_dollar(s, i + 2)
                    && end > i + 2
                {
                    out.push_str(&s[i..end + 2]);
                    i = end + 2;
                    continue;
                }
                out.push_str("\\$\\$");
                i += 2;
                continue;
            }
            if let Some(end) = find_closing_dollar(s, i + 1)
                && end > i + 1
            {
                out.push_str(&s[i..=end]);
                i = end + 1;
                continue;
            }
            out.push_str("\\$");
            i += 1;
            continue;
        }
        if bytes[i] == b'\\'
            && bytes.get(i + 1) == Some(&b'(')
            && let Some(end) = find_closing_paren_math(s, i + 2)
        {
            out.push_str(&s[i..end + 2]);
            i = end + 2;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        push_escaped_char(&mut out, ch);
        i += ch.len_utf8();
    }
    out
}

/// Skips ASCII whitespace starting at byte index `i`.
fn skip_ws(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Finds the byte end (exclusive of `}`) of a balanced `{...}` group starting at `i`.
/// Returns `Some(after_closing_brace)`.
fn braced_end(s: &str, i: usize) -> Option<usize> {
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
                    return Some(i + k + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Finds the byte end (exclusive of `]`) of a balanced `[...]` group starting at `i`.
fn bracketed_end(s: &str, i: usize) -> Option<usize> {
    if !s.get(i..)?.starts_with('[') {
        return None;
    }
    let mut b_depth = 0usize;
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
            '[' if brace_depth == 0 => b_depth += 1,
            ']' if brace_depth == 0 => {
                b_depth -= 1;
                if b_depth == 0 {
                    return Some(i + k + 1);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptionVerbatimCmd {
    /// `\url{...}`, `\nolinkurl{...}`, `\path{...}`, `\doi{...}`, `\label{...}`, `\ref*{...}`, etc.
    SingleArg,
    /// `\href[opt]{url}{text}`: 1st braced arg verbatim, 2nd braced arg escaped normally.
    Href,
    /// `\cite[pre][post]{key}`, `\citep*...`, `\parencite...`: optional `[...]` escaped, `{key}` verbatim.
    Cite,
    /// `\cites`, `\parencites`, `\textcites`, `\autocites`, `\footcites`: repeated `[...]{key}`.
    MultiCite,
}

fn caption_verbatim_cmd(cmd: &str) -> Option<CaptionVerbatimCmd> {
    match cmd {
        "\\url" | "\\nolinkurl" | "\\path" | "\\doi" | "\\label" | "\\ref" | "\\eqref"
        | "\\cref" | "\\Cref" | "\\autoref" | "\\pageref" | "\\nameref" | "\\vref" | "\\Vref"
        | "\\fref" | "\\Fref" | "\\Ref" => Some(CaptionVerbatimCmd::SingleArg),
        "\\href" => Some(CaptionVerbatimCmd::Href),
        "\\cites" | "\\Cites" | "\\parencites" | "\\Parencites" | "\\textcites" | "\\Textcites"
        | "\\autocites" | "\\Autocites" | "\\footcites" | "\\Footcites" => {
            Some(CaptionVerbatimCmd::MultiCite)
        }
        "\\cite" | "\\Cite" | "\\citep" | "\\Citep" | "\\citet" | "\\Citet" | "\\citealp"
        | "\\Citealp" | "\\citealt" | "\\Citealt" | "\\citeauthor" | "\\Citeauthor"
        | "\\citeyear" | "\\citeyearpar" | "\\parencite" | "\\Parencite" | "\\textcite"
        | "\\Textcite" | "\\autocite" | "\\Autocite" | "\\footcite" | "\\Footcite"
        | "\\fullcite" | "\\nocite" | "\\supercite" | "\\smartcite" => {
            Some(CaptionVerbatimCmd::Cite)
        }
        _ => None,
    }
}

/// Finds the byte end (exclusive of `)`) of a balanced `(...)` group starting at `i`.
fn paren_end(s: &str, i: usize) -> Option<usize> {
    if !s.get(i..)?.starts_with('(') {
        return None;
    }
    let mut p_depth = 0usize;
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
            '(' if brace_depth == 0 => p_depth += 1,
            ')' if brace_depth == 0 => {
                p_depth -= 1;
                if p_depth == 0 {
                    return Some(i + k + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// A caption as LaTeX: it may hold commands and maths, but a `%`, `&`, `#` or `_` outside maths
/// (which would comment out the closing brace or fail the build) is escaped. Leaves arguments of
/// `\url`, `\href` (1st arg), `\ref*`, `\cite*`, and `\label` untouched (`WR-6`).
pub fn escape_caption(s: &str) -> String {
    #[derive(PartialEq)]
    enum Math {
        None,
        Dollar,
        DoubleDollar,
        Paren,
    }
    let mut out = String::with_capacity(s.len());
    let mut math = Math::None;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            // Check for a control word `\[A-Za-z]+`.
            let mut end = i + 1;
            while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
                end += 1;
            }
            if end > i + 1 {
                let cmd = &s[i..end];
                if math == Math::None
                    && let Some(kind) = caption_verbatim_cmd(cmd)
                {
                    out.push_str(cmd);
                    i = end;
                    if bytes.get(i) == Some(&b'*') {
                        out.push('*');
                        i += 1;
                    }
                    match kind {
                        CaptionVerbatimCmd::SingleArg => {
                            let ws_end = skip_ws(s, i);
                            if let Some(arg_end) = braced_end(s, ws_end) {
                                out.push_str(&s[i..arg_end]);
                                i = arg_end;
                            }
                        }
                        CaptionVerbatimCmd::Href => {
                            // Copy optional `[options]` and 1st braced `{url}` verbatim; leave
                            // the 2nd braced `{text}` for normal escaping.
                            let mut p = i;
                            let ws1 = skip_ws(s, p);
                            if let Some(opt_end) = bracketed_end(s, ws1) {
                                out.push_str(&s[p..opt_end]);
                                p = opt_end;
                            }
                            let ws2 = skip_ws(s, p);
                            if let Some(url_end) = braced_end(s, ws2) {
                                out.push_str(&s[p..url_end]);
                                p = url_end;
                            }
                            i = p;
                        }
                        CaptionVerbatimCmd::Cite | CaptionVerbatimCmd::MultiCite => {
                            if kind == CaptionVerbatimCmd::MultiCite {
                                // Optional global `(prenote)(postnote)` before `[pre][post]{key}`.
                                let mut p = i;
                                let mut global_parts: Vec<(usize, usize)> = Vec::new();
                                for _ in 0..2 {
                                    let ws = skip_ws(s, p);
                                    if let Some(pe) = paren_end(s, ws) {
                                        global_parts.push((ws, pe));
                                        p = pe;
                                    } else {
                                        break;
                                    }
                                }
                                if !global_parts.is_empty() {
                                    let mut cur = i;
                                    for (gs, ge) in global_parts {
                                        out.push_str(&s[cur..gs]);
                                        out.push('(');
                                        out.push_str(&escape_caption(&s[gs + 1..ge - 1]));
                                        out.push(')');
                                        cur = ge;
                                    }
                                    i = cur;
                                }
                            }
                            let max_groups = if kind == CaptionVerbatimCmd::MultiCite {
                                16
                            } else {
                                1
                            };
                            for _ in 0..max_groups {
                                let mut p = i;
                                // Up to 2 optional `[prenote][postnote]` args: escape their content.
                                let mut opt_parts: Vec<(usize, usize)> = Vec::new();
                                for _ in 0..2 {
                                    let ws = skip_ws(s, p);
                                    if let Some(opt_end) = bracketed_end(s, ws) {
                                        opt_parts.push((ws, opt_end));
                                        p = opt_end;
                                    } else {
                                        break;
                                    }
                                }
                                let ws_brace = skip_ws(s, p);
                                if let Some(key_end) = braced_end(s, ws_brace) {
                                    let mut cur = i;
                                    for (os, oe) in opt_parts {
                                        out.push_str(&s[cur..os]);
                                        out.push('[');
                                        out.push_str(&escape_caption(&s[os + 1..oe - 1]));
                                        out.push(']');
                                        cur = oe;
                                    }
                                    out.push_str(&s[cur..key_end]);
                                    i = key_end;
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                    continue;
                }
                out.push_str(cmd);
                i = end;
                continue;
            }
            // Non-letter escape sequence (`\\`, `\(`, `\)`, `\$`, `\%`, etc.).
            out.push('\\');
            i += 1;
            if let Some(next) = s[i..].chars().next() {
                if next == '(' && math == Math::None {
                    math = Math::Paren;
                } else if next == ')' && math == Math::Paren {
                    math = Math::None;
                }
                out.push(next);
                i += next.len_utf8();
            }
            continue;
        }
        let c = s[i..].chars().next().unwrap();
        if c == '$' {
            if bytes.get(i + 1) == Some(&b'$') {
                match math {
                    Math::None => math = Math::DoubleDollar,
                    Math::DoubleDollar => math = Math::None,
                    Math::Dollar | Math::Paren => {}
                }
                out.push_str("$$");
                i += 2;
                continue;
            }
            match math {
                Math::None => math = Math::Dollar,
                Math::Dollar => math = Math::None,
                Math::DoubleDollar | Math::Paren => {}
            }
        }
        if "%&#_".contains(c) && !(math != Math::None && c == '_') {
            out.push('\\');
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// A number in a table cell: digits with separators, a sign, maybe a percent sign.
fn numeric(v: &str) -> bool {
    let v = v.strip_prefix(['-', '+']).unwrap_or(v);
    let v = v.strip_suffix('%').unwrap_or(v);
    v.ends_with(|c: char| c.is_ascii_digit())
        && v.chars()
            .all(|c| c.is_ascii_digit() || c.is_whitespace() || "'.,".contains(c))
}

/// Splits spreadsheet text into rows of raw cells. A `"..."` cell (how spreadsheets quote a tab,
/// newline or quote) keeps those characters, `""` is a literal quote, and a newline inside
/// quotes becomes a space so the cell stays one LaTeX line.
fn split_cells(text: &str) -> Vec<Vec<String>> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut rows = vec![vec![String::new()]];
    let mut quoted = false;
    let mut chars = normalized.trim_end_matches('\n').chars().peekable();
    while let Some(c) = chars.next() {
        let row = rows.last_mut().unwrap();
        let cell = row.last_mut().unwrap();
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            // Only a quote opening the cell starts quoting; `5" pipe` stays literal.
            '"' if cell.is_empty() => quoted = true,
            '\n' if quoted => cell.push(' '),
            '\n' => rows.push(vec![String::new()]),
            '\t' if !quoted => row.push(String::new()),
            _ => cell.push(c),
        }
    }
    rows
}

/// Parses tab-separated spreadsheet text into trimmed rows and column count.
fn parse_tsv(text: &str, min_rows: usize) -> Option<(Vec<Vec<String>>, usize)> {
    let rows = split_cells(text);
    // Tab-indented LaTeX (`\t\\item First`) or command lines (`\item a\tb`) are code, not a table,
    // while rows starting with `\(` inline math are valid spreadsheet cells.
    if rows.len() < min_rows
        || rows.iter().any(|r| {
            r.len() < 2 || r[0].is_empty() || (r[0].starts_with('\\') && !r[0].starts_with("\\("))
        })
    {
        return None;
    }
    let cells: Vec<Vec<String>> = rows
        .into_iter()
        .map(|r| r.into_iter().map(|c| c.trim().to_owned()).collect())
        .collect();
    let cols = cells.iter().map(Vec::len).max().unwrap_or(0);
    Some((cells, cols))
}

/// None unless `text` looks like a table: 2+ rows, 2+ columns, all rows tab-separated.
/// Preserves balanced inline math in cells (`WR-5`) and requires at least one non-empty cell
/// before right-aligning a numeric column (`BUG-189`).
pub fn tsv_to_tabular(text: &str) -> Option<String> {
    let (cells, cols) = parse_tsv(text, 2)?;
    // Right-align columns that have at least one non-empty value and are all numeric below the header.
    let align: String = (0..cols)
        .map(|c| {
            let has_non_empty = cells[1..]
                .iter()
                .any(|r| r.get(c).is_some_and(|v| !v.is_empty()));
            let num = has_non_empty
                && cells[1..]
                    .iter()
                    .all(|r| r.get(c).is_none_or(|v| v.is_empty() || numeric(v)));
            if num { 'r' } else { 'l' }
        })
        .collect();
    let line = |r: &[String]| {
        let row: Vec<String> = (0..cols)
            .map(|c| escape_cell_preserving_math(r.get(c).map_or("", String::as_str)))
            .collect();
        format!("    {} \\\\", row.join(" & "))
    };
    let mut out = vec![
        "\\begin{table}[htbp]".to_owned(),
        "  \\centering".into(),
        format!("  \\begin{{tabular}}{{{align}}}"),
        "    \\toprule".into(),
        line(&cells[0]),
        "    \\midrule".into(),
    ];
    out.extend(cells[1..].iter().map(|r| line(r)));
    out.extend(
        [
            "    \\bottomrule",
            "  \\end{tabular}",
            "  \\caption{}",
            "  \\label{tab:}",
            "\\end{table}",
        ]
        .map(String::from),
    );
    Some(out.join("\n"))
}

/// Formats tab-separated rows for pasting directly inside an existing `tabular`-family
/// environment (`WR-5`), preserving balanced inline math in cells.
#[allow(dead_code)]
pub fn tsv_to_rows(text: &str) -> Option<String> {
    let (cells, cols) = parse_tsv(text, 1)?;
    let lines: Vec<String> = cells
        .iter()
        .map(|r| {
            let row: Vec<String> = (0..cols)
                .map(|c| escape_cell_preserving_math(r.get(c).map_or("", String::as_str)))
                .collect();
            format!("{} \\\\", row.join(" & "))
        })
        .collect();
    Some(lines.join("\n"))
}

/// Converts pasted TSV into either bare rows (when cursor `pos` is inside a `tabular`-family
/// environment according to `envs::open_env_at`) or a full `booktabs` table (`WR-5`).
/// Returns `(latex, needs_booktabs)`.
#[allow(dead_code)]
pub fn tsv_for_context(d: &Doc, pos: usize, text: &str) -> Option<(String, bool)> {
    let in_tabular = envs::open_env_at(d, pos).is_some_and(|t| is_tabular_env(&t.name));
    if in_tabular {
        tsv_to_rows(text).map(|rows| (rows, false))
    } else {
        tsv_to_tabular(text).map(|tab| (tab, true))
    }
}

/// If `s[i..]` starts with inline verbatim `\verb*?<delim>...<delim>` (or `\Verb`), returns the
/// byte index immediately after its closing delimiter (or end of line if unclosed).
#[allow(dead_code)]
fn skip_inline_verb(s: &str, i: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(i) != Some(&b'\\') {
        return None;
    }
    let mut end = i + 1;
    while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
        end += 1;
    }
    let cmd = &s[i..end];
    if cmd != "\\verb" && cmd != "\\Verb" {
        return None;
    }
    let mut p = end;
    if bytes.get(p) == Some(&b'*') {
        p += 1;
    }
    let delim = s.get(p..)?.chars().next()?;
    if delim.is_ascii_whitespace() {
        return None;
    }
    let after_open = p + delim.len_utf8();
    match s[after_open..].find(delim) {
        Some(rel) => Some(after_open + rel + delim.len_utf8()),
        None => Some(s.len()),
    }
}

/// Splits a line at its first unescaped `%` outside `\verb|...|` into `(code, comment)`.
#[allow(dead_code)]
fn split_line_comment(line: &str) -> (&str, &str) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some(after) = skip_inline_verb(line, i) {
                i = after;
                continue;
            }
            i += 1;
            if let Some(ch) = line[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        if bytes[i] == b'%' {
            return (&line[..i], &line[i..]);
        }
        i += 1;
    }
    (line, "")
}

/// Scans `\begin{name}` / `\end{name}` tokens on a single non-comment code slice, calling `f` for
/// each `(is_begin, name)` while skipping `\verb|...|`.
#[allow(dead_code)]
fn scan_line_envs(code: &str, mut f: impl FnMut(bool, &str)) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some(after) = skip_inline_verb(code, i) {
                i = after;
                continue;
            }
            let mut end = i + 1;
            while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
                end += 1;
            }
            if end > i + 1 {
                let cmd = &code[i..end];
                if cmd == "\\begin" || cmd == "\\end" {
                    let ws = skip_ws(code, end);
                    if let Some(b_end) = braced_end(code, ws) {
                        let name = &code[ws + 1..b_end - 1];
                        f(cmd == "\\begin", name);
                        i = b_end;
                        continue;
                    }
                }
                i = end;
                continue;
            }
            i += 1;
            if let Some(ch) = code[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        i += 1;
    }
}

/// Checks whether `code` contains `\multicolumn` or `\multirow` as a control word outside `\verb`.
#[allow(dead_code)]
fn has_span_command(code: &str) -> bool {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some(after) = skip_inline_verb(code, i) {
                i = after;
                continue;
            }
            let mut end = i + 1;
            while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
                end += 1;
            }
            if end > i + 1 {
                let cmd = &code[i..end];
                if cmd == "\\multicolumn" || cmd == "\\multirow" {
                    return true;
                }
                i = end;
                continue;
            }
            i += 1;
            if let Some(ch) = code[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        i += 1;
    }
    false
}

/// Whether `tail` after a row-ending `\\` consists exclusively of whitespace and table rule
/// commands (e.g. `\hline`, `\midrule`, `\cline{1-2}`, `\cmidrule(lr){2-3}`, `\addlinespace`).
#[allow(dead_code)]
fn is_trailing_rule_tail(tail: &str) -> bool {
    let bytes = tail.as_bytes();
    let mut i = skip_ws(tail, 0);
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            return false;
        }
        let mut end = i + 1;
        while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        if end == i + 1 {
            return false;
        }
        let cmd = &tail[i..end];
        let mut p = end;
        match cmd {
            "\\hline" | "\\toprule" | "\\midrule" | "\\bottomrule" | "\\addlinespace" => {
                let ws = skip_ws(tail, p);
                if let Some(opt_end) = bracketed_end(tail, ws) {
                    p = opt_end;
                }
            }
            "\\cline" | "\\noalign" => {
                let ws = skip_ws(tail, p);
                let Some(b_end) = braced_end(tail, ws) else {
                    return false;
                };
                p = b_end;
            }
            "\\cmidrule" => {
                let ws = skip_ws(tail, p);
                if let Some(opt_end) = bracketed_end(tail, ws) {
                    p = opt_end;
                }
                let ws = skip_ws(tail, p);
                if let Some(pe) = paren_end(tail, ws) {
                    p = pe;
                }
                let ws = skip_ws(tail, p);
                let Some(b_end) = braced_end(tail, ws) else {
                    return false;
                };
                p = b_end;
            }
            _ => return false,
        }
        i = skip_ws(tail, p);
    }
    true
}

/// Splits a row's last cell into `(cell_content, trailing_linebreak)` if it ends with a top-level
/// `\\` (optionally `*`, `[dim]`, and trailing rule commands like `\hline`) or `\tabularnewline`.
#[allow(dead_code)]
fn split_trailing_linebreak(cell: &str) -> (&str, &str) {
    let trimmed = cell.trim_end_matches([' ', '\t']);
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    let mut brace_depth = 0usize;
    let mut env_depth = 0usize;
    let mut last_break: Option<(usize, usize)> = None;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some(after) = skip_inline_verb(trimmed, i) {
                i = after;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'\\') && brace_depth == 0 && env_depth == 0 {
                let mut end = i + 2;
                if bytes.get(end) == Some(&b'*') {
                    end += 1;
                }
                let ws = skip_ws(trimmed, end);
                if let Some(opt_end) = bracketed_end(trimmed, ws) {
                    end = opt_end;
                }
                if is_trailing_rule_tail(&trimmed[end..]) {
                    last_break = Some((i, trimmed.len()));
                    break;
                }
                i += 2;
                continue;
            }
            let mut end = i + 1;
            while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
                end += 1;
            }
            if end > i + 1 {
                let cmd = &trimmed[i..end];
                if cmd == "\\tabularnewline" && brace_depth == 0 && env_depth == 0 {
                    let ws = skip_ws(trimmed, end);
                    let br_end = bracketed_end(trimmed, ws).unwrap_or(end);
                    if is_trailing_rule_tail(&trimmed[br_end..]) {
                        last_break = Some((i, trimmed.len()));
                        break;
                    }
                } else if cmd == "\\begin" {
                    if let Some(b_end) = braced_end(trimmed, skip_ws(trimmed, end)) {
                        env_depth += 1;
                        i = b_end;
                        continue;
                    }
                } else if cmd == "\\end"
                    && let Some(b_end) = braced_end(trimmed, skip_ws(trimmed, end))
                {
                    env_depth = env_depth.saturating_sub(1);
                    i = b_end;
                    continue;
                }
                i = end;
                continue;
            }
            i += 1;
            if let Some(ch) = trimmed[i..].chars().next() {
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
    if let Some((start, end)) = last_break {
        (
            trimmed[..start].trim_matches([' ', '\t']),
            trimmed[start..end].trim_matches([' ', '\t']),
        )
    } else {
        (trimmed.trim_matches([' ', '\t']), "")
    }
}

/// Aligns `&` and `\\` columns inside the `tabular`-family environment surrounding `cursor_line`
/// (0-based) by adjusting **only** horizontal whitespace (`WR-5`).
///
/// Skips comments, rule lines (lines without top-level `&`), `\multicolumn`/`\multirow` rows,
/// `&` inside `{...}` braces, and nested environments (such as `bmatrix`).
///
/// Returns `Some((from_char, to_char, replacement))` in char offsets of `text`, or `None` if
/// `cursor_line` is not inside a closed `tabular`-family environment or the table is already aligned.
#[allow(dead_code)]
pub fn align_table_columns(text: &str, cursor_line: usize) -> Option<(usize, usize, String)> {
    struct LineInfo<'a> {
        char_start: usize,
        char_end: usize,
        body: &'a str,
        eol: &'a str,
    }
    let mut lines: Vec<LineInfo<'_>> = Vec::new();
    let mut char_pos = 0usize;
    for chunk in text.split_inclusive('\n') {
        let (body, eol) = if let Some(stripped) = chunk.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = chunk.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (chunk, "")
        };
        let body_chars = body.chars().count();
        let eol_chars = eol.chars().count();
        lines.push(LineInfo {
            char_start: char_pos,
            char_end: char_pos + body_chars,
            body,
            eol,
        });
        char_pos += body_chars + eol_chars;
    }
    if text.ends_with('\n') {
        lines.push(LineInfo {
            char_start: char_pos,
            char_end: char_pos,
            body: "",
            eol: "",
        });
    }
    if cursor_line >= lines.len() {
        return None;
    }

    // Locate the innermost closed `tabular`-family environment containing `cursor_line`.
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut literal: Option<String> = None;
    let mut target: Option<(usize, usize)> = None;
    for (line_idx, info) in lines.iter().enumerate() {
        let code = if literal.is_some() {
            info.body
        } else {
            split_line_comment(info.body).0
        };
        scan_line_envs(code, |is_begin, name| {
            if let Some(lit) = &literal {
                if !is_begin && name == lit {
                    literal = None;
                }
                return;
            }
            if is_begin && crate::editor::commands::VERBATIM.contains(&name) {
                literal = Some(name.to_owned());
                return;
            }
            if is_begin {
                stack.push((name.to_owned(), line_idx));
            } else if let Some(pos) = stack.iter().rposition(|(n, _)| n == name) {
                let (env_name, begin_line) = stack[pos].clone();
                stack.truncate(pos);
                if is_tabular_env(&env_name) && begin_line <= cursor_line && cursor_line <= line_idx
                {
                    let better = target.is_none_or(|(b, e)| begin_line >= b && line_idx <= e);
                    if better {
                        target = Some((begin_line, line_idx));
                    }
                }
            }
        });
    }
    let (begin_line, end_line) = target?;
    if end_line <= begin_line + 1 {
        return None;
    }

    struct Row<'a> {
        line_idx: usize,
        indent: &'a str,
        cells: Vec<&'a str>,
        linebreak: &'a str,
        comment: &'a str,
    }

    let mut rows: Vec<Row<'_>> = Vec::new();
    let mut nested_depth = 0usize;
    for (line_idx, info) in lines.iter().enumerate().take(end_line).skip(begin_line + 1) {
        let (code, comment) = split_line_comment(info.body);
        let start_depth = nested_depth;
        let mut cur_depth = nested_depth;
        let mut amps: Vec<usize> = Vec::new();
        let mut brace_depth = 0usize;
        let bytes = code.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                if let Some(after) = skip_inline_verb(code, i) {
                    i = after;
                    continue;
                }
                let mut end = i + 1;
                while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
                    end += 1;
                }
                if end > i + 1 {
                    let cmd = &code[i..end];
                    if cmd == "\\begin" {
                        if let Some(b_end) = braced_end(code, skip_ws(code, end)) {
                            cur_depth += 1;
                            i = b_end;
                            continue;
                        }
                    } else if cmd == "\\end"
                        && let Some(b_end) = braced_end(code, skip_ws(code, end))
                    {
                        cur_depth = cur_depth.saturating_sub(1);
                        i = b_end;
                        continue;
                    }
                    i = end;
                    continue;
                }
                i += 1;
                if let Some(ch) = code[i..].chars().next() {
                    i += ch.len_utf8();
                }
                continue;
            }
            match bytes[i] {
                b'{' => brace_depth += 1,
                b'}' => brace_depth = brace_depth.saturating_sub(1),
                b'&' if start_depth == 0 && cur_depth == 0 && brace_depth == 0 => {
                    amps.push(i);
                }
                _ => {}
            }
            i += 1;
        }
        nested_depth = cur_depth;

        // Skip lines inside multi-line nested envs, unbalanced braces, span commands, or lines
        // without any top-level `&` (blank lines, comment lines, `\toprule`/`\hline`, etc.).
        if start_depth != 0
            || nested_depth != 0
            || brace_depth != 0
            || amps.is_empty()
            || has_span_command(code)
        {
            continue;
        }

        let indent_len = code
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let indent = &code[..indent_len];

        let mut cells: Vec<&str> = Vec::with_capacity(amps.len() + 1);
        let mut prev = indent_len;
        for &amp in &amps {
            cells.push(code[prev..amp].trim_matches([' ', '\t']));
            prev = amp + 1;
        }
        let (last_cell, linebreak) = split_trailing_linebreak(&code[prev..]);
        cells.push(last_cell);

        rows.push(Row {
            line_idx,
            indent,
            cells,
            linebreak,
            comment,
        });
    }

    if rows.is_empty() {
        return None;
    }

    let max_cols = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    let mut widths = vec![0usize; max_cols];
    for row in &rows {
        for (c, cell) in row.cells.iter().enumerate() {
            widths[c] = widths[c].max(cell.chars().count());
        }
    }

    let mut replacements: Vec<(usize, String)> = Vec::new();
    for row in &rows {
        let mut line = String::with_capacity(lines[row.line_idx].body.len() + 16);
        line.push_str(row.indent);
        let last_idx = row.cells.len() - 1;
        for (c, cell) in row.cells.iter().enumerate() {
            line.push_str(cell);
            let pad = widths[c].saturating_sub(cell.chars().count());
            if c < last_idx {
                for _ in 0..pad {
                    line.push(' ');
                }
                line.push_str(" & ");
            } else if !row.linebreak.is_empty() {
                for _ in 0..pad {
                    line.push(' ');
                }
                line.push(' ');
                line.push_str(row.linebreak);
                if !row.comment.is_empty() {
                    line.push(' ');
                    line.push_str(row.comment);
                }
            } else if !row.comment.is_empty() {
                for _ in 0..pad {
                    line.push(' ');
                }
                line.push(' ');
                line.push_str(row.comment);
            }
        }
        if line != lines[row.line_idx].body {
            replacements.push((row.line_idx, line));
        }
    }

    if replacements.is_empty() {
        return None;
    }

    let first_changed = replacements.first().unwrap().0;
    let last_changed = replacements.last().unwrap().0;
    let rep_map: std::collections::HashMap<usize, &str> = replacements
        .iter()
        .map(|(idx, s)| (*idx, s.as_str()))
        .collect();

    let mut out = String::new();
    for (idx, info) in lines
        .iter()
        .enumerate()
        .take(last_changed + 1)
        .skip(first_changed)
    {
        out.push_str(rep_map.get(&idx).copied().unwrap_or(info.body));
        if idx < last_changed {
            out.push_str(info.eol);
        }
    }
    Some((
        lines[first_changed].char_start,
        lines[last_changed].char_end,
        out,
    ))
}

/// The file name without folders or extension.
fn stem(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rfind('.').map_or(name, |i| &name[..i])
}

/// Normalizes a figure path for `\includegraphics{...}` (`WR-6`, `BUG-189`):
/// converts Windows backslashes `\` to `/`, strips leading `./`, and escapes `%`, `#`, `{`, `}`.
pub fn sanitize_figure_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut s = normalized.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '#' | '{' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A figure for a pasted or dropped image, as a template with the cursor in the caption.
pub fn figure_snippet(path: &str) -> String {
    let safe_path = sanitize_figure_path(path);
    let label = slug(stem(path));
    format!(
        "\\begin{{figure}}[htbp]\n  \\centering\n  \\includegraphics[width=0.8\\linewidth]{{{safe_path}}}\n  \\caption{{${{}}}}\n  \\label{{fig:{label}}}\n\\end{{figure}}\n",
    )
}

/// Accented letters and the plain letter a label spells them with (`ä` is `a`).
const FOLD: &[(&str, char)] = &[
    ("àáâãäåā", 'a'),
    ("çćč", 'c'),
    ("èéêëē", 'e'),
    ("ìíîïī", 'i'),
    ("ñń", 'n'),
    ("òóôõöøō", 'o'),
    ("šś", 's'),
    ("ùúûüū", 'u'),
    ("ýÿ", 'y'),
    ("žź", 'z'),
];

/// The slug used for a default label: letters, digits and dashes.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c == 'ß' {
            out.push_str("ss");
        } else if let Some((_, plain)) = FOLD.iter().find(|(from, _)| from.contains(c)) {
            out.push(*plain);
        } else if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

/// Formats a percentage (`10..=100`) as a LaTeX `\linewidth` expression.
pub fn linewidth_expr(width: u32) -> String {
    if width >= 100 {
        "\\linewidth".to_owned()
    } else {
        let f = format!("{:.2}", width as f64 / 100.0);
        format!("{}\\linewidth", f.strip_suffix('0').unwrap_or(&f))
    }
}

pub struct FigureOptions<'a> {
    pub path: &'a str,
    pub caption: &'a str,
    pub label: &'a str,
    /// Percent of the text width.
    pub width: u32,
    pub placement: &'a str,
}

/// The Figure dialog's block, as it is (no fields).
pub fn figure_block(o: &FigureOptions) -> String {
    let w = linewidth_expr(o.width);
    let safe_path = sanitize_figure_path(o.path);
    let mut lines = vec![
        format!(
            "\\begin{{figure}}{}",
            if o.placement.is_empty() {
                String::new()
            } else {
                format!("[{}]", o.placement)
            }
        ),
        "  \\centering".into(),
        format!("  \\includegraphics[width={w}]{{{safe_path}}}"),
    ];
    let caption = o.caption.trim();
    if !caption.is_empty() {
        lines.push(format!("  \\caption{{{}}}", escape_caption(caption)));
    }
    let label = match o.label.trim() {
        "" if !caption.is_empty() => slug(caption).chars().take(30).collect(),
        "" => slug(stem(o.path)),
        l => l.to_owned(),
    };
    if !label.is_empty() {
        lines.push(format!(
            "  \\label{{fig:{}}}",
            label.strip_prefix("fig:").unwrap_or(&label)
        ));
    }
    lines.push("\\end{figure}".into());
    lines.join("\n")
}

pub struct TableOptions<'a> {
    pub rows: usize,
    pub cols: usize,
    /// Per-column alignments (`'l'`, `'c'`, `'r'`); missing or unknown entries default to `'l'`.
    pub col_align: &'a [char],
    pub header: bool,
    pub booktabs: bool,
    pub caption: &'a str,
    pub label: &'a str,
}

/// A table to insert. The cells are filled with placeholders ("Header 1", "Cell 2.3", "Caption")
/// so the result is visible right away; with `fields`, each placeholder is a tab stop unless the
/// caption or label contains `${` or `#{`.
///
/// Returns `(block, has_fields)` so callers consistently pick `insert_template` vs
/// `insert_literal_block` (`WR-6`).
pub fn table_block(o: &TableOptions, fields: bool) -> (String, bool) {
    // Text that looks like a snippet field or `$0` exit stop would be misread by `snippet::parse`.
    let use_fields = fields
        && !o.caption.contains("${")
        && !o.label.contains("${")
        && !o.caption.contains("#{")
        && !o.label.contains("#{")
        && !o.caption.contains("$0")
        && !o.label.contains("$0");
    let ph = |t: String| if use_fields { format!("${{{t}}}") } else { t };
    let cell = |r: usize, c: usize| {
        if o.header && r == 0 {
            ph(format!("Header {}", c + 1))
        } else {
            ph(format!(
                "Cell {}.{}",
                if o.header { r } else { r + 1 },
                c + 1
            ))
        }
    };
    let row = |r: usize| {
        format!(
            "    {} \\\\",
            (0..o.cols)
                .map(|c| cell(r, c))
                .collect::<Vec<_>>()
                .join(" & ")
        )
    };
    let (top, mid, bottom) = if o.booktabs {
        ("\\toprule", "\\midrule", "\\bottomrule")
    } else {
        ("\\hline", "\\hline", "\\hline")
    };
    let caption = o.caption.trim();
    let label = match o.label.trim() {
        "" if !caption.is_empty() => slug(caption).chars().take(30).collect(),
        l => l.to_owned(),
    };
    let col_char = |c: usize| match o.col_align.get(c).copied().unwrap_or('l') {
        'c' | 'C' => 'c',
        'r' | 'R' => 'r',
        _ => 'l',
    };
    let spec = if o.booktabs {
        (0..o.cols).map(col_char).collect::<String>()
    } else {
        let mut s = String::with_capacity(o.cols * 2 + 1);
        s.push('|');
        for c in 0..o.cols {
            s.push(col_char(c));
            s.push('|');
        }
        s
    };
    let mut lines = vec![
        "\\begin{table}[htbp]".to_owned(),
        "  \\centering".into(),
        format!("  \\begin{{tabular}}{{{spec}}}"),
        format!("    {top}"),
    ];
    for r in 0..o.rows {
        lines.push(row(r));
        if r == 0 && o.header && o.rows > 1 {
            lines.push(format!("    {mid}"));
        }
    }
    // Caption and label go below the table, as is standard for floats.
    let caption = if caption.is_empty() {
        ph("Caption".into())
    } else {
        escape_caption(caption)
    };
    let label = if label.is_empty() {
        ph("label".into())
    } else {
        label.strip_prefix("tab:").unwrap_or(&label).to_owned()
    };
    lines.extend([
        format!("    {bottom}"),
        "  \\end{tabular}".into(),
        format!("  \\caption{{{caption}}}"),
        format!("  \\label{{tab:{label}}}"),
        "\\end{table}".into(),
    ]);
    (lines.join("\n"), use_fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsv_quoted_cells_are_unquoted() {
        let t = tsv_to_tabular("\"He said \"\"hi\"\"\"\t3\n\"a\nb\tc\"\t4\n").unwrap();
        assert!(t.contains("He said \"hi\" & 3"), "{t}");
        assert!(t.contains("a b\tc & 4"), "{t}");
    }

    // table.test.ts
    #[test]
    fn captions_paths_and_labels_survive_special_characters() {
        let fig = figure_block(&FigureOptions {
            path: "figures/results 50%.png",
            caption: "Accuracy of 95% in $x_1$ and Results_A",
            label: "",
            width: 80,
            placement: "H",
        });
        assert!(fig.contains("{figures/results 50\\%.png}"), "{fig}");
        assert!(
            fig.contains("\\caption{Accuracy of 95\\% in $x_1$ and Results\\_A}"),
            "{fig}"
        );
        assert_eq!(slug("Größe der Stichprobe"), "grosse-der-stichprobe");
        assert_eq!(slug("Über die Façade"), "uber-die-facade");
        // Tab-indented LaTeX is not a table.
        assert!(tsv_to_tabular("\t\\item First\n\t\\item Second").is_none());
        assert!(tsv_to_tabular("\\item a\tb\n\\item c\td").is_none());
    }

    #[test]
    fn pastes_a_spreadsheet_as_a_table() {
        let t =
            tsv_to_tabular("Method\tScore\tNotes\nBaseline\t0.71\told\nOurs\t0.84\t5% better\n")
                .unwrap();
        assert!(t.contains("\\begin{tabular}{lrl}"));
        assert!(t.contains("    Method & Score & Notes \\\\"));
        assert!(t.contains("    Ours & 0.84 & 5\\% better \\\\"));
        assert!(t.find("\\midrule").unwrap() < t.find("Baseline").unwrap());
        assert!(tsv_to_tabular("just one line\twith a tab").is_none());
        assert!(tsv_to_tabular("two\nplain lines").is_none());
        assert_eq!(
            escape_latex("a_b & {c} ~ 100$ #1 \\"),
            "a\\_b \\& \\{c\\} \\textasciitilde{} 100\\$ \\#1 \\textbackslash{}"
        );
        let f = figure_snippet("figures/my-plot.png");
        assert!(f.contains("\\includegraphics[width=0.8\\linewidth]{figures/my-plot.png}"));
        assert!(f.contains("\\label{fig:my-plot}"));
        assert!(f.contains("\\caption{${}}"));
    }

    #[test]
    fn builds_figures_and_tables() {
        let f = figure_block(&FigureOptions {
            path: "figures/a b.png",
            caption: "Learning curves",
            label: "",
            width: 80,
            placement: "htbp",
        });
        assert_eq!(
            f,
            "\\begin{figure}[htbp]\n  \\centering\n  \\includegraphics[width=0.8\\linewidth]{figures/a b.png}\n  \\caption{Learning curves}\n  \\label{fig:learning-curves}\n\\end{figure}"
        );
        let f = figure_block(&FigureOptions {
            path: "x.png",
            caption: "",
            label: "fig:mine",
            width: 100,
            placement: "",
        });
        assert!(
            f.contains("\\begin{figure}\n")
                && f.contains("width=\\linewidth")
                && f.contains("\\label{fig:mine}")
                && !f.contains("\\caption")
        );
        assert!(
            figure_block(&FigureOptions {
                path: "x.png",
                caption: "",
                label: "",
                width: 30,
                placement: ""
            })
            .contains("width=0.3\\linewidth")
        );

        let o = |rows, cols, header, booktabs, caption| TableOptions {
            rows,
            cols,
            col_align: &[],
            header,
            booktabs,
            caption,
            label: "",
        };
        let (t, has_fields) = table_block(&o(3, 2, true, true, "Results"), false);
        assert!(!has_fields);
        assert!(t.contains("\\begin{tabular}{ll}") && t.contains("Header 1 & Header 2 \\\\"));
        assert!(
            t.contains("Cell 1.1 & Cell 1.2 \\\\")
                && t.contains("Cell 2.1 & Cell 2.2 \\\\")
                && t.contains("\\midrule")
        );
        assert!(t.contains(
            "\\end{tabular}\n  \\caption{Results}\n  \\label{tab:results}\n\\end{table}"
        ));
        let (t, _) = table_block(&o(2, 2, false, true, ""), false);
        assert!(t.contains("Cell 1.1 & Cell 1.2 \\\\") && !t.contains("Header"));
        assert!(t.contains("\\caption{Caption}") && t.contains("\\label{tab:label}"));
        let (t, has_fields) = table_block(&o(2, 2, true, true, ""), true);
        assert!(has_fields);
        assert!(
            t.contains("${Header 1} & ${Header 2} \\\\")
                && t.contains("${Cell 1.1} & ${Cell 1.2} \\\\")
                && t.contains("\\caption{${Caption}}")
        );
        let (t, has_fields) = table_block(&o(1, 1, false, true, "Cost ${x}"), true);
        assert!(!has_fields && !t.contains("${Cell"));
        let (t, has_fields) = table_block(&o(1, 1, false, true, "Tag #{x}"), true);
        assert!(!has_fields && !t.contains("${Cell"));
        let (t, _) = table_block(&o(1, 3, false, false, ""), false);
        assert!(
            t.contains("{|l|l|l|}") && t.contains("\\hline") && t.contains("\\caption{Caption}")
        );
        // Custom column alignment pills (`WR-5`).
        let (t, _) = table_block(
            &TableOptions {
                rows: 2,
                cols: 3,
                col_align: &['l', 'c', 'r'],
                header: true,
                booktabs: true,
                caption: "",
                label: "",
            },
            false,
        );
        assert!(t.contains("\\begin{tabular}{lcr}"), "{t}");
        let (t, _) = table_block(
            &TableOptions {
                rows: 1,
                cols: 3,
                col_align: &['r', 'c', 'l'],
                header: false,
                booktabs: false,
                caption: "",
                label: "",
            },
            false,
        );
        assert!(t.contains("\\begin{tabular}{|r|c|l|}"), "{t}");
        assert_eq!(slug("Hello, World!"), "hello-world");
    }

    #[test]
    fn escape_caption_handles_inline_parens_math_and_escaped_backslash_before_dollar() {
        let fig = figure_block(&FigureOptions {
            path: "a.png",
            caption: "Line \\\\$x_1$ and \\(a_b\\) and foo_bar",
            label: "",
            width: 80,
            placement: "h",
        });
        assert!(
            fig.contains("\\\\$x_1$"),
            "double backslash before $ must start math: {fig}"
        );
        assert!(
            fig.contains("\\(a_b\\)"),
            "inline \\(...\\) math must not escape _: {fig}"
        );
        assert!(
            fig.contains("foo\\_bar"),
            "prose underscore must still escape: {fig}"
        );
    }

    #[test]
    fn wr6_escape_caption_preserves_url_href_ref_cite_and_label() {
        let cap = escape_caption(
            r"See \url{https://example.com/a_b?x=1&y=2#top%20}, \href{https://a.org/p_1#s}{50% of foo_bar}, \ref{fig:my_fig}, \eqref{eq:x_1}, \cref*{tab:a_b}, \citep[see 10%]{smith_2024}, \parencites[5%]{a_1}{b_2}, and bar_baz",
        );
        assert!(
            cap.contains(r"\url{https://example.com/a_b?x=1&y=2#top%20}"),
            "{cap}"
        );
        assert!(
            cap.contains(r"\href{https://a.org/p_1#s}{50\% of foo\_bar}"),
            "{cap}"
        );
        assert!(cap.contains(r"\ref{fig:my_fig}"), "{cap}");
        assert!(cap.contains(r"\eqref{eq:x_1}"), "{cap}");
        assert!(cap.contains(r"\cref*{tab:a_b}"), "{cap}");
        assert!(cap.contains(r"\citep[see 10\%]{smith_2024}"), "{cap}");
        assert!(cap.contains(r"\parencites[5\%]{a_1}{b_2}"), "{cap}");
        assert!(cap.contains(r"and bar\_baz"), "{cap}");
    }

    #[test]
    fn bug189_figure_path_normalizes_windows_slashes_and_escapes_special_chars() {
        let s = figure_snippet(r"figures\results 100% #1.png");
        assert!(
            s.contains(r"\includegraphics[width=0.8\linewidth]{figures/results 100\% \#1.png}"),
            "{s}"
        );
        assert!(s.contains(r"\label{fig:results-100-1}"));

        let b = figure_block(&FigureOptions {
            path: r".\figs\plot {v1} 50% #2.pdf",
            caption: "",
            label: "",
            width: 50,
            placement: "htbp",
        });
        assert!(
            b.contains(r"\includegraphics[width=0.5\linewidth]{figs/plot \{v1\} 50\% \#2.pdf}"),
            "{b}"
        );
    }

    #[test]
    fn wr5_tsv_preserves_math_fixes_empty_column_alignment_and_detects_tabular_context() {
        // All-empty column below header must stay `'l'`, NOT vacuous `'r'` (`BUG-189`).
        let t = tsv_to_tabular("Item\tScore\tEmpty\nA\t1.5\t\nB\t2.5\t\n").unwrap();
        assert!(t.contains("\\begin{tabular}{lrl}"), "{t}");

        // Inline math in cells stays intact while unbalanced `$` and `%`/`&` still escape.
        let t = tsv_to_tabular(
            "Symbol\tCost\tFormula\n$x_1^2$\t$100\t5% & \\(\\alpha_i\\)\n$y_2$\t$200\t10% & a_b\n",
        )
        .unwrap();
        assert!(
            t.contains("$x_1^2$ & \\$100 & 5\\% \\& \\(\\alpha_i\\) \\\\"),
            "{t}"
        );
        assert!(t.contains("$y_2$ & \\$200 & 10\\% \\& a\\_b \\\\"), "{t}");

        // Context-aware TSV paste inside `\begin{tabular}` emits rows only via `envs::tokens`.
        let doc = Doc::new("\\begin{tabular}{ll}\n  \\toprule\n  \n\\end{tabular}\n");
        let inside = doc.line_start(2) + 2;
        let (rows, needs_booktabs) = tsv_for_context(&doc, inside, "A\t$x_1$\nB\t50%\n").unwrap();
        assert!(!needs_booktabs);
        assert_eq!(rows, "A & $x_1$ \\\\\nB & 50\\% \\\\");

        // Single row pasted inside `tabular` also works.
        let (row1, needs_booktabs) = tsv_for_context(&doc, inside, "Ours\t0.99\t$y_i$").unwrap();
        assert!(!needs_booktabs);
        assert_eq!(row1, "Ours & 0.99 & $y_i$ \\\\");

        // Outside `tabular`, wraps in full `table` + `booktabs`.
        let (full, needs_booktabs) = tsv_for_context(&doc, 0, "A\t1\nB\t2\n").unwrap();
        assert!(needs_booktabs && full.contains("\\begin{table}"));
    }

    #[test]
    fn wr5_align_table_columns_is_whitespace_only_and_skips_protected_constructs() {
        let src = "\\begin{tabular}{lrl}\n  \\toprule\n  Method & Score & Notes \\\\\n  \\midrule\n  Baseline & 0.71 & old \\\\\n  Ours & 0.84 & 5\\% better \\\\ % best\n  \\multicolumn{3}{c}{Summary} \\\\\n  M & $\\begin{bmatrix} 1 & 2 \\\\ 3 & 4 \\end{bmatrix}$ & {a & b} \\\\\n  \\bottomrule\n\\end{tabular}\n";
        let (from, to, rep) = align_table_columns(src, 4).expect("should align");
        let mut chars: Vec<char> = src.chars().collect();
        let before_str: String = chars[..from].iter().collect();
        let after_str: String = chars[to..].iter().collect();
        let aligned = format!("{before_str}{rep}{after_str}");

        // Check alignment of `&` columns across normal rows.
        assert!(
            aligned.contains(
                "  Method   & Score                                          & Notes      \\\\"
            ),
            "{aligned}"
        );
        assert!(
            aligned.contains(
                "  Baseline & 0.71                                           & old        \\\\"
            ),
            "{aligned}"
        );
        assert!(
            aligned.contains("  Ours     & 0.84                                           & 5\\% better \\\\ % best"),
            "{aligned}"
        );
        // `\multicolumn`, nested `bmatrix`, and braced `{a & b}` remain intact.
        assert!(
            aligned.contains("  \\multicolumn{3}{c}{Summary} \\\\"),
            "{aligned}"
        );
        assert!(
            aligned
                .contains("$\\begin{bmatrix} 1 & 2 \\\\ 3 & 4 \\end{bmatrix}$ & {a & b}    \\\\"),
            "{aligned}"
        );
        // Running a second time is a no-op (`None`).
        assert_eq!(align_table_columns(&aligned, 4), None);

        // Whitespace-only invariant: stripping horizontal spaces leaves identical non-ws text.
        let strip_hws = |s: &str| {
            s.chars()
                .filter(|c| *c != ' ' && *c != '\t')
                .collect::<String>()
        };
        assert_eq!(strip_hws(src), strip_hws(&aligned));

        // Outside tabular returns `None`.
        assert_eq!(align_table_columns("plain text\nno table", 0), None);

        // Multi-line nested `bmatrix` rows inside tabular are skipped untouched.
        let nested = "\\begin{tabular}{ll}\n  A & 1 \\\\\n  \\begin{bmatrix}\n    1 & 2 \\\\\n    3 & 4\n  \\end{bmatrix}\n  Longer & 2 \\\\\n\\end{tabular}\n";
        let (f2, t2, r2) = align_table_columns(nested, 1).unwrap();
        chars = nested.chars().collect();
        let out2 = format!(
            "{}{}{}",
            chars[..f2].iter().collect::<String>(),
            r2,
            chars[t2..].iter().collect::<String>()
        );
        assert!(out2.contains("  A      & 1 \\\\"), "{out2}");
        assert!(
            out2.contains("    1 & 2 \\\\"),
            "nested bmatrix untouched: {out2}"
        );
        assert!(out2.contains("  Longer & 2 \\\\"), "{out2}");

        // CRLF + UTF-8 + escaped `\&` inside cells preserve line endings and align by char count.
        let crlf =
            "\\begin{tabular}{ll}\r\n  Größe & 1 \\\\\r\n  R\\&D & 200 \\\\\r\n\\end{tabular}\r\n";
        let (f3, t3, r3) = align_table_columns(crlf, 1).expect("align CRLF UTF-8 table");
        let c3: Vec<char> = crlf.chars().collect();
        let out3 = format!(
            "{}{}{}",
            c3[..f3].iter().collect::<String>(),
            r3,
            c3[t3..].iter().collect::<String>()
        );
        assert!(
            out3.contains("  Größe & 1   \\\\\r\n  R\\&D  & 200 \\\\\r\n"),
            "{out3:?}"
        );
    }

    #[test]
    fn review_regressions_verb_hline_double_dollar_multicite_and_dollar_zero() {
        // 1. `align_table_columns` must never split `\verb|a & b|`, `\verb|%|`, or `\verb|\\|`,
        //    and must align `\\ \hline` cleanly with `\\`.
        let src = "\\begin{tabular}{ll}\n  \\verb|a & b| & \\verb|%| \\\\ \\hline\n  LongerName & 200 \\\\\n  x & \\verb|\\\\| \\\\\n\\end{tabular}\n";
        let (from, to, rep) = align_table_columns(src, 1).expect("should align");
        let chars: Vec<char> = src.chars().collect();
        let aligned = format!(
            "{}{}{}",
            chars[..from].iter().collect::<String>(),
            rep,
            chars[to..].iter().collect::<String>()
        );
        assert!(
            aligned.contains("  \\verb|a & b| & \\verb|%|  \\\\ \\hline"),
            "{aligned}"
        );
        assert!(
            aligned.contains("  LongerName   & 200       \\\\"),
            "{aligned}"
        );
        assert!(
            aligned.contains("  x            & \\verb|\\\\| \\\\"),
            "{aligned}"
        );
        assert_eq!(align_table_columns(&aligned, 1), None);

        // 2. `escape_caption` preserves `$$x_1$$` math and `biblatex` multi-cite global `(pre)(post)`.
        let cap = escape_caption(
            r"Formula $$x_1 + y_2$$ and \parencites(See 10%)(all)[p. 5%]{key_1}{key_2} and a_b",
        );
        assert!(cap.contains("$$x_1 + y_2$$"), "{cap}");
        assert!(
            cap.contains(r"\parencites(See 10\%)(all)[p. 5\%]{key_1}{key_2}"),
            "{cap}"
        );
        assert!(cap.contains("and a\\_b"), "{cap}");

        // 3. `escape_cell_preserving_math` escapes unclosed `$$` without pairing 2nd `$` with later `$`.
        assert_eq!(
            escape_cell_preserving_math("$$100 and $200"),
            r"\$\$100 and \$200"
        );

        // 4. `parse_tsv` allows rows starting with `\(` inline math while rejecting `\item`.
        let t = tsv_to_tabular("\\(\\alpha\\)\t1\n\\(\\beta\\)\t2\n").unwrap();
        assert!(t.contains("\\(\\alpha\\) & 1 \\\\"), "{t}");
        assert!(t.contains("\\(\\beta\\) & 2 \\\\"), "{t}");

        // 5. `table_block` with `$0` in caption/label falls back to `has_fields == false` so
        //    `snippet::parse` never strips `$0` as an exit tabstop.
        let (blk, has_fields) = table_block(
            &TableOptions {
                rows: 1,
                cols: 1,
                col_align: &['l'],
                header: false,
                booktabs: true,
                caption: "Value is $0$",
                label: "",
            },
            true,
        );
        assert!(!has_fields, "caption with $0 must disable snippet fields");
        assert!(blk.contains("\\caption{Value is $0$}"), "{blk}");
    }
}
