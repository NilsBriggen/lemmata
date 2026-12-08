//! LaTeX highlighting: a port of CodeMirror's legacy `stex` stream mode (@codemirror/legacy-modes
//! mode/stex.js), extended with math environments, nested `\text{... $y$ ...}`, inline verbatim
//! commands, and multi-edit-safe incremental caching via [`LineStateCache`] (`ED-10`, `ED-11`).

use super::buffer::Doc;
use super::state_cache::LineStateCache;

/// The token kinds stex returns, mapped to the six colours Editor.svelte's HighlightStyle gave them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// `tag`: commands. Accent.
    Tag,
    /// `keyword`: maths delimiters. Accent.
    Keyword,
    /// Muted, italic.
    Comment,
    /// `atom`, `string`, `variableName.special`: arguments of \begin, \ref…, maths letters.
    Atom,
    /// Muted.
    Bracket,
    /// `--ok`.
    Number,
    /// `error` (an unmatched closing bracket): `--error`.
    Error,
    /// `builtin`, unstyled in the app.
    Builtin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Plug {
    /// None for DEFAULT.
    name: Option<&'static str>,
    bracket_no: usize,
}

impl Plug {
    fn styles(&self) -> &'static [Option<Token>] {
        match self.name {
            Some("importmodule") => &[Some(Token::Atom), Some(Token::Builtin)],
            Some("documentclass") => &[None, Some(Token::Atom)],
            Some(_) => &[Some(Token::Atom)],
            None => &[],
        }
    }
    fn style_identifier(&self) -> Option<Token> {
        self.bracket_no
            .checked_sub(1)
            .and_then(|i| self.styles().get(i).copied().flatten())
    }
}

/// Commands whose key/name argument gets `Token::Atom` highlighting (`ED-11`).
/// Also checks `lemmata_project::prose::MULTI_CITE_CMDS` (`WR-7`) so biblatex multi-cite
/// commands stay permanently in sync.
const PLUGINS: &[&str] = &[
    "importmodule",
    "documentclass",
    "usepackage",
    "RequirePackage",
    "begin",
    "end",
    "label",
    "ref",
    "eqref",
    "cref",
    "Cref",
    "cpageref",
    "Cpageref",
    "crefrange",
    "Crefrange",
    "autoref",
    "pageref",
    "nameref",
    "Nameref",
    "vref",
    "Vref",
    "cite",
    "Cite",
    "citep",
    "Citep",
    "citet",
    "Citet",
    "citealt",
    "citealp",
    "parencite",
    "Parencite",
    "textcite",
    "Textcite",
    "autocite",
    "Autocite",
    "footcite",
    "Footcite",
    "footcitetext",
    "smartcite",
    "Smartcite",
    "supercite",
    "citeauthor",
    "Citeauthor",
    "citeyear",
    "citeyearpar",
    "citetitle",
    "citeurl",
    "citedate",
    "nocite",
    "citenum",
    "fullcite",
    "footfullcite",
    "volcite",
    "Volcite",
    "pvolcite",
    "fvolcite",
    "tvolcite",
    "bibitem",
    "Bibitem",
    "RBibitem",
    "input",
    "include",
    "includegraphics",
    "subfile",
    "includepdf",
    "includesvg",
    "lstinputlisting",
    "inputminted",
    "bibliography",
    "addbibresource",
];

fn find_plugin(s: &Stream) -> Option<&'static str> {
    PLUGINS
        .iter()
        .chain(lemmata_project::prose::MULTI_CITE_CMDS.iter())
        .find(|p| s.current_after_backslash_eq(p))
        .copied()
}

/// Outer math environments that enter [`Mode::MathEnv`] from [`Mode::Normal`] (`ED-11`).
const MATH_ENVS: &[&str] = &[
    "equation",
    "equation*",
    "align",
    "align*",
    "alignat",
    "alignat*",
    "gather",
    "gather*",
    "multline",
    "multline*",
    "flalign",
    "flalign*",
    "eqnarray",
    "eqnarray*",
    "displaymath",
    "math",
    "dmath",
    "dmath*",
    "empheq",
];

/// Commands whose braced argument switches from math back to prose text (`ED-11`).
const MATH_TEXT_CMDS: &[&str] = &[
    "text",
    "textrm",
    "textbf",
    "textit",
    "textsf",
    "texttt",
    "textsc",
    "textnormal",
    "mbox",
    "hbox",
    "intertext",
    "shortintertext",
    "tag",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Normal,
    BeginParams,
    /// In delimiter maths (`$`, `$$`, `\(`, `\[`) until this closes it.
    Math(&'static str),
    /// Inside an outer math environment (`equation`, `align*`, …) until its `\end{name}`.
    /// Entered only from `Mode::Normal` so nested `aligned`/`cases`/`matrix` never clobber it.
    MathEnv(&'static str),
    /// Inside a verbatim-like environment (verbatim, lstlisting, minted…) until its `\end`.
    Verbatim(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    mode: Mode,
    cmd: Vec<Plug>,
    /// Brace depth inside a text-in-math command (`\text{...}`, `\mbox{...}`, …).
    math_text_depth: u8,
    /// True after `\text` (etc.) in math while awaiting its opening `{`.
    pending_math_text: bool,
    /// True inside `$...$` nested within `\text{...}` (e.g. `\text{if $y > 0$}` inside `MathEnv`).
    math_text_inline: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            mode: Mode::Normal,
            cmd: Vec::new(),
            math_text_depth: 0,
            pending_math_text: false,
            math_text_inline: false,
        }
    }
}

/// Zero-allocation ASCII view or Unicode char buffer for one line.
enum TextSlice<'a> {
    Ascii(&'a [u8]),
    Unicode(Vec<char>),
}

impl<'a> TextSlice<'a> {
    fn new(text: &'a str) -> Self {
        if text.is_ascii() {
            Self::Ascii(text.as_bytes())
        } else {
            Self::Unicode(text.chars().collect())
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Ascii(b) => b.len(),
            Self::Unicode(c) => c.len(),
        }
    }

    #[inline]
    fn get(&self, i: usize) -> Option<char> {
        match self {
            Self::Ascii(b) => b.get(i).map(|&x| x as char),
            Self::Unicode(c) => c.get(i).copied(),
        }
    }

    #[inline]
    fn starts_with(&self, pos: usize, lit: &str) -> bool {
        match self {
            Self::Ascii(b) => {
                lit.is_ascii()
                    && b.len() >= pos + lit.len()
                    && &b[pos..pos + lit.len()] == lit.as_bytes()
            }
            Self::Unicode(c) => {
                let n = lit.chars().count();
                c.len() >= pos + n && lit.chars().zip(&c[pos..]).all(|(a, b)| a == *b)
            }
        }
    }

    #[inline]
    fn slice_eq(&self, from: usize, to: usize, target: &str) -> bool {
        match self {
            Self::Ascii(b) => {
                target.is_ascii()
                    && to >= from
                    && to <= b.len()
                    && &b[from..to] == target.as_bytes()
            }
            Self::Unicode(c) => {
                if to < from || to > c.len() {
                    return false;
                }
                let slice = &c[from..to];
                if target.is_ascii() {
                    slice.len() == target.len()
                        && slice
                            .iter()
                            .zip(target.as_bytes())
                            .all(|(&ch, &tb)| ch == tb as char)
                } else {
                    let mut chars = target.chars();
                    slice.iter().all(|&ch| chars.next() == Some(ch)) && chars.next().is_none()
                }
            }
        }
    }

    fn all_whitespace(&self) -> bool {
        match self {
            Self::Ascii(b) => b.iter().all(u8::is_ascii_whitespace),
            Self::Unicode(c) => c.iter().all(|ch| ch.is_whitespace()),
        }
    }
}

struct Stream<'a> {
    s: &'a TextSlice<'a>,
    pos: usize,
    start: usize,
}

impl Stream<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.s.len()
    }
    #[inline]
    fn eol(&self) -> bool {
        self.pos >= self.s.len()
    }
    #[inline]
    fn get(&self, idx: usize) -> Option<char> {
        self.s.get(idx)
    }
    #[inline]
    fn peek(&self) -> Option<char> {
        self.s.get(self.pos)
    }
    #[inline]
    fn next(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }
    #[inline]
    fn eat_while(&mut self, f: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&f) {
            self.pos += 1;
        }
    }
    #[inline]
    fn eat_space(&mut self) -> bool {
        let start = self.pos;
        self.eat_while(|c| c.is_whitespace());
        self.pos > start
    }
    #[inline]
    fn starts_with(&self, lit: &str) -> bool {
        self.s.starts_with(self.pos, lit)
    }
    #[inline]
    fn match_lit(&mut self, lit: &str) -> bool {
        if self.starts_with(lit) {
            self.pos += if lit.is_ascii() {
                lit.len()
            } else {
                lit.chars().count()
            };
            true
        } else {
            false
        }
    }
    /// `\` followed by one or more chars matching `f`.
    #[inline]
    fn match_cmd(&mut self, f: impl Fn(char) -> bool) -> bool {
        if self.peek() == Some('\\') && self.get(self.pos + 1).is_some_and(&f) {
            self.pos += 1;
            self.eat_while(&f);
            true
        } else {
            false
        }
    }
    /// `\` followed by one char of `set`.
    #[inline]
    fn match_escape(&mut self, set: &str) -> bool {
        if self.peek() == Some('\\') && self.get(self.pos + 1).is_some_and(|c| set.contains(c)) {
            self.pos += 2;
            true
        } else {
            false
        }
    }
    #[inline]
    fn current_after_backslash_eq(&self, target: &str) -> bool {
        self.s.slice_eq(self.start + 1, self.pos, target)
    }
    #[inline]
    fn slice_eq(&self, from: usize, to: usize, target: &str) -> bool {
        self.s.slice_eq(from, to, target)
    }
}

/// `[a-zA-Z@\xc0-῿⁠-]`
#[inline]
fn cmd_char(c: char) -> bool {
    c.is_ascii_alphabetic()
        || c == '@'
        || ('\u{c0}'..='\u{1fff}').contains(&c)
        || ('\u{2060}'..='\u{ffff}').contains(&c)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineVerbResult {
    /// Verbatim body closed before EOL.
    Closed,
    /// Reached EOL while still inside `[options]` or `{lang}`, before the body delimiter.
    InHeader,
    /// Reached EOL inside the unclosed verbatim body delimiter.
    InBody,
}

/// Inline verbatim commands supported by both highlighting (`ED-11`) and completion suppression (`ED-1`).
const INLINE_VERB_CMDS: &[&str] = &["verb", "Verb", "lstinline", "mintinline", "path"];

/// The inline verbatim command just matched by `match_cmd`, if any. TikZ's `\path[draw] (0,0) …`
/// shares its name with url's `\path{…}` / `\path|…|`; only a brace or symbol delimiter means url.
fn inline_verb_cmd(s: &Stream) -> Option<&'static str> {
    let cmd = INLINE_VERB_CMDS
        .iter()
        .copied()
        .find(|c| s.current_after_backslash_eq(c))?;
    let tikz = |d: char| d == '[' || d == '(' || d.is_alphanumeric() || d.is_whitespace();
    if cmd == "path" && s.peek().is_none_or(tikz) {
        return None;
    }
    Some(cmd)
}

/// Consumes the arguments and delimited body of an inline verbatim command right after `\cmd`.
fn skip_inline_verbatim(s: &mut Stream, cmd: &str) -> InlineVerbResult {
    let is_verb = cmd == "verb";
    let is_cap_verb = cmd == "Verb";
    let is_lstinline = cmd == "lstinline";
    let is_mintinline = cmd == "mintinline";
    let is_path = cmd == "path";

    if (is_verb || is_cap_verb) && s.peek() == Some('*') {
        s.pos += 1;
    }
    if (is_cap_verb || is_lstinline || is_mintinline) && s.peek() == Some('[') {
        let mut depth = 0i32;
        while let Some(c) = s.next() {
            if c == '[' {
                depth += 1;
            } else if c == ']' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
        }
        if depth != 0 {
            return InlineVerbResult::InHeader;
        }
    }
    if is_mintinline {
        if s.peek() != Some('{') {
            return InlineVerbResult::InHeader;
        }
        let mut depth = 0i32;
        while let Some(c) = s.next() {
            if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
        }
        if depth != 0 {
            return InlineVerbResult::InHeader;
        }
    }
    let Some(d) = s.next() else {
        return InlineVerbResult::InHeader;
    };
    if d == '{' && (is_lstinline || is_mintinline || is_path) {
        let mut depth = 1i32;
        while let Some(c) = s.next() {
            if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    return InlineVerbResult::Closed;
                }
            }
        }
        InlineVerbResult::InBody
    } else {
        while let Some(c) = s.next() {
            if c == d {
                return InlineVerbResult::Closed;
            }
        }
        InlineVerbResult::InBody
    }
}

/// Scans `before` (the text on a single line strictly before the cursor) and reports
/// `(in_comment, in_inline_verbatim)` cleanly, handling escaped `\\` / `\%` and arbitrary
/// delimiters for `\verb`, `\Verb`, `\lstinline`, `\mintinline`, and `\path` (`ED-1`).
pub(crate) fn scan_before_cursor(before: &str) -> (bool, bool) {
    let slice = TextSlice::new(before);
    let mut s = Stream {
        s: &slice,
        pos: 0,
        start: 0,
    };
    while !s.eol() {
        s.start = s.pos;
        match s.peek() {
            Some('\\') => {
                if s.match_cmd(|c| c.is_ascii_alphabetic()) {
                    if let Some(cmd) = inline_verb_cmd(&s)
                        && skip_inline_verbatim(&mut s, cmd) == InlineVerbResult::InBody
                    {
                        return (false, true);
                    }
                } else {
                    // `\\`, `\%`, `\{`, etc.: skip backslash + escaped character.
                    s.pos = (s.pos + 2).min(s.len());
                }
            }
            Some('%') => return (true, false),
            _ => s.pos += 1,
        }
    }
    (false, false)
}

/// True when `before` (prefix of one line up to the cursor) ends inside an unclosed inline
/// verbatim body (`\verb`, `\Verb`, `\lstinline`, `\mintinline`, `\path`, `ED-1`).
#[cfg(test)]
pub fn in_inline_verbatim(before: &str) -> bool {
    scan_before_cursor(before).1
}

/// If the `}` just consumed at `s.pos - 1` closes a `\begin{math_env}` from `MATH_ENVS`,
/// returns that static environment name.
fn closed_math_env(s: &Stream) -> Option<&'static str> {
    let close = s.pos.checked_sub(1)?;
    let mut open = close;
    while open > 0 {
        open -= 1;
        let ch = s.get(open)?;
        if ch == '{' {
            let from = open + 1;
            return MATH_ENVS
                .iter()
                .copied()
                .find(|env| s.slice_eq(from, close, env));
        }
        if ch == '}' || ch == '\\' || ch.is_whitespace() {
            return None;
        }
    }
    None
}

fn normal(s: &mut Stream, st: &mut State) -> Option<Token> {
    if s.match_cmd(cmd_char) {
        if let Some(verb_cmd) = inline_verb_cmd(s) {
            skip_inline_verbatim(s, verb_cmd);
            return Some(Token::Atom);
        }
        let plug = Plug {
            name: find_plugin(s),
            bracket_no: 0,
        };
        st.cmd.push(plug);
        st.mode = Mode::BeginParams;
        return Some(Token::Tag);
    }
    if s.match_escape("$&%#{}_") || s.match_escape(",;!/\\") {
        return Some(Token::Tag);
    }
    for (open, close) in [("\\[", "\\]"), ("\\(", "\\)"), ("$$", "$$"), ("$", "$")] {
        if s.match_lit(open) {
            st.mode = Mode::Math(close);
            st.math_text_depth = 0;
            st.pending_math_text = false;
            st.math_text_inline = false;
            return Some(Token::Keyword);
        }
    }
    let ch = s.next()?;
    match ch {
        '%' => {
            s.pos = s.len();
            Some(Token::Comment)
        }
        '}' | ']' => {
            if st.cmd.is_empty() {
                return Some(Token::Error);
            }
            if ch == '}' {
                if st
                    .cmd
                    .last()
                    .is_some_and(|p| p.name == Some("begin") && p.bracket_no == 1)
                    && let Some(env_name) = closed_math_env(s)
                {
                    st.cmd.pop();
                    st.mode = Mode::MathEnv(env_name);
                    st.math_text_depth = 0;
                    st.pending_math_text = false;
                    st.math_text_inline = false;
                    return Some(Token::Bracket);
                }
                if st
                    .cmd
                    .last()
                    .is_some_and(|p| p.name == Some("end") && p.bracket_no == 1)
                {
                    st.cmd.pop();
                    st.mode = Mode::Normal;
                    return Some(Token::Bracket);
                }
            }
            st.mode = Mode::BeginParams;
            Some(Token::Bracket)
        }
        '{' | '[' => {
            st.cmd.push(Plug {
                name: None,
                bracket_no: 0,
            });
            Some(Token::Bracket)
        }
        c if c.is_ascii_digit() => {
            // ED-11: do not consume `%` after digits so `100% comment` highlights `% comment` as a comment.
            s.eat_while(|c| c.is_alphanumeric() || c == '_' || c == '.');
            Some(Token::Atom)
        }
        _ => {
            s.eat_while(|c| c.is_alphanumeric() || c == '_' || c == '-');
            // The innermost command that isn't DEFAULT styles its argument.
            st.cmd
                .iter()
                .rev()
                .find(|p| p.name.is_some())
                .and_then(Plug::style_identifier)
        }
    }
}

#[derive(Clone, Copy)]
enum MathEnd {
    Delim(&'static str),
    Env(&'static str),
}

fn in_math_body(s: &mut Stream, st: &mut State, track_math_text: bool) -> Option<Token> {
    if s.match_cmd(|c| c.is_ascii_alphabetic() || c == '@') {
        if track_math_text
            && MATH_TEXT_CMDS
                .iter()
                .any(|cmd| s.current_after_backslash_eq(cmd))
        {
            st.pending_math_text = true;
        }
        return Some(Token::Tag);
    }
    if s.peek().is_some_and(|c| c.is_alphabetic()) {
        s.eat_while(|c| c.is_alphabetic());
        return Some(Token::Atom);
    }
    // `\\` (a new row) and the spacing commands.
    if s.match_escape("$&%#{}_") || s.match_escape(",;!/:>\\ ") {
        return Some(Token::Tag);
    }
    if s.peek().is_some_and(|c| "^_&".contains(c)) {
        s.pos += 1;
        return Some(Token::Tag);
    }
    if s.peek()
        .is_some_and(|c| "+-<>|=,/@!*:;'\"`~#?.".contains(c))
        && !(s.peek() == Some('.') && s.get(s.pos + 1).is_some_and(|c| c.is_ascii_digit()))
    {
        s.pos += 1;
        return None;
    }
    // (\d+\.\d*|\d*\.\d+|\d+)
    let digits_from = s.pos;
    s.eat_while(|c| c.is_ascii_digit());
    let int = s.pos > digits_from;
    if s.peek() == Some('.') && (int || s.get(s.pos + 1).is_some_and(|c| c.is_ascii_digit())) {
        s.pos += 1;
        s.eat_while(|c| c.is_ascii_digit());
        return Some(Token::Number);
    }
    if int {
        return Some(Token::Number);
    }
    let ch = s.next()?;
    if "{}[]()".contains(ch) {
        return Some(Token::Bracket);
    }
    if ch == '%' {
        s.pos = s.len();
        return Some(Token::Comment);
    }
    Some(Token::Error)
}

fn in_math(s: &mut Stream, st: &mut State, end: MathEnd) -> Option<Token> {
    // Recover out of `Mode::MathEnv(name)` when `\end{name}` appears (even if `\text{` was unclosed).
    if let MathEnd::Env(env_name) = end
        && s.starts_with("\\end{")
        && s.slice_eq(s.pos + 5, s.pos + 5 + env_name.len(), env_name)
        && s.get(s.pos + 5 + env_name.len()) == Some('}')
    {
        s.pos += 4; // consume `\end`, let `BeginParams`/`Normal` style `{env_name}`.
        st.math_text_depth = 0;
        st.pending_math_text = false;
        st.math_text_inline = false;
        st.cmd.push(Plug {
            name: Some("end"),
            bracket_no: 0,
        });
        st.mode = Mode::BeginParams;
        return Some(Token::Tag);
    }

    if st.math_text_depth > 0 {
        if st.math_text_inline {
            if s.eat_space() {
                return None;
            }
            if s.match_lit("$") {
                st.math_text_inline = false;
                return Some(Token::Keyword);
            }
            if s.peek() == Some('{') {
                s.pos += 1;
                st.math_text_depth = st.math_text_depth.saturating_add(1);
                return Some(Token::Bracket);
            }
            if s.peek() == Some('}') {
                s.pos += 1;
                st.math_text_depth -= 1;
                if st.math_text_depth == 0 {
                    st.math_text_inline = false;
                }
                return Some(Token::Bracket);
            }
            return in_math_body(s, st, false);
        }
        // Prose inside `\text{...}` (within `Math` or `MathEnv`).
        if s.eat_space() {
            return None;
        }
        if s.match_lit("$") {
            st.math_text_inline = true;
            return Some(Token::Keyword);
        }
        if s.match_escape("$&%#{}_") || s.match_escape(",;!/\\") {
            return Some(Token::Tag);
        }
        if s.match_cmd(cmd_char) {
            return Some(Token::Tag);
        }
        let ch = s.next()?;
        return match ch {
            '%' => {
                s.pos = s.len();
                Some(Token::Comment)
            }
            '{' => {
                st.math_text_depth = st.math_text_depth.saturating_add(1);
                Some(Token::Bracket)
            }
            '}' => {
                st.math_text_depth -= 1;
                Some(Token::Bracket)
            }
            _ => {
                s.eat_while(|c| !matches!(c, '\\' | '$' | '%' | '{' | '}') && !c.is_whitespace());
                None
            }
        };
    }

    if s.eat_space() {
        return None;
    }
    if st.pending_math_text {
        if s.peek() == Some('*') {
            s.pos += 1;
            return Some(Token::Tag);
        }
        st.pending_math_text = false;
        if s.peek() == Some('{') {
            s.pos += 1;
            st.math_text_depth = 1;
            return Some(Token::Bracket);
        }
    }
    if let MathEnd::Delim(delim) = end
        && s.match_lit(delim)
    {
        st.mode = Mode::Normal;
        return Some(Token::Keyword);
    }
    in_math_body(s, st, true)
}

fn begin_params(s: &mut Stream, st: &mut State) -> Option<Token> {
    match s.peek() {
        Some('{' | '[') => {
            if let Some(p) = st.cmd.last_mut() {
                p.bracket_no += 1;
            }
            s.pos += 1;
            st.mode = Mode::Normal;
            Some(Token::Bracket)
        }
        Some(' ' | '\t' | '\r') => {
            s.pos += 1;
            None
        }
        _ => {
            st.mode = Mode::Normal;
            st.cmd.pop();
            normal(s, st)
        }
    }
}

/// Finds the byte offset of `\end{name}` in `text` without allocating a `String`.
fn find_end_env(text: &str, name: &str) -> Option<usize> {
    let mut from = 0usize;
    while let Some(rel) = text[from..].find("\\end{") {
        let at = from + rel;
        let rest = &text[at + 5..];
        if rest.starts_with(name) && rest.as_bytes().get(name.len()) == Some(&b'}') {
            return Some(at);
        }
        from = at + 5;
    }
    None
}

/// Finds the byte offset of the last `\begin{name}` in `text` without allocating a `String`.
fn rfind_begin_env(text: &str, name: &str) -> Option<usize> {
    let mut best = None;
    let mut from = 0usize;
    while let Some(rel) = text[from..].find("\\begin{") {
        let at = from + rel;
        let rest = &text[at + 7..];
        if rest.starts_with(name) && rest.as_bytes().get(name.len()) == Some(&b'}') {
            best = Some(at);
        }
        from = at + 7;
    }
    best
}

/// Core line scanner shared by [`line`] (with token sink) and [`advance_state`] (zero token alloc).
fn scan_line(text: &str, state: &mut State, mut out: Option<&mut Vec<(usize, usize, Token)>>) {
    if let Mode::Verbatim(name) = state.mode {
        let Some(b) = find_end_env(text, name) else {
            if let Some(out) = out
                && name == "comment"
            {
                let n = if text.is_ascii() {
                    text.len()
                } else {
                    text.chars().count()
                };
                if n > 0 {
                    out.push((0, n, Token::Comment));
                }
            }
            return;
        };
        let at = if text[..b].is_ascii() {
            b
        } else {
            text[..b].chars().count()
        };
        *state = State::default();
        if let Some(out) = out {
            if name == "comment" && at > 0 {
                out.push((0, at, Token::Comment));
            }
            let mut tail = Vec::new();
            scan_line(&text[b..], state, Some(&mut tail));
            out.extend(tail.into_iter().map(|(f, t, k)| (f + at, t + at, k)));
        } else {
            scan_line(&text[b..], state, None);
        }
        return;
    }

    let slice = TextSlice::new(text);
    // Blank line: ends delimiter math and open commands, but preserves `MathEnv` and `Verbatim` (`ED-11`).
    if slice.all_whitespace() {
        match state.mode {
            Mode::Verbatim(_) => {}
            Mode::MathEnv(_) => {
                state.math_text_depth = 0;
                state.pending_math_text = false;
                state.math_text_inline = false;
            }
            Mode::Normal | Mode::BeginParams | Mode::Math(_) => {
                *state = State::default();
            }
        }
        return;
    }

    let mut s = Stream {
        s: &slice,
        pos: 0,
        start: 0,
    };
    while !s.eol() {
        s.start = s.pos;
        let tok = match state.mode {
            Mode::Normal => normal(&mut s, state),
            Mode::BeginParams => begin_params(&mut s, state),
            Mode::Math(end) => in_math(&mut s, state, MathEnd::Delim(end)),
            Mode::MathEnv(env) => in_math(&mut s, state, MathEnd::Env(env)),
            Mode::Verbatim(_) => unreachable!("handled above"),
        };
        if s.pos == s.start {
            // A mode that consumed nothing must not loop.
            s.pos += 1;
        }
        if let (Some(t), Some(out)) = (tok, out.as_deref_mut()) {
            match out.last_mut() {
                Some(last) if last.1 == s.start && last.2 == t => last.1 = s.pos,
                _ => out.push((s.start, s.pos, t)),
            }
        }
    }
    if let Some(name) = opens_verbatim(text) {
        *state = State {
            mode: Mode::Verbatim(name),
            ..State::default()
        };
    }
}

/// Zero-token-allocation state transition for one line with an ASCII fast path (`ED-10`).
pub fn advance_state(text: &str, state: &mut State) {
    // Fast paths for common lines where state cannot change (zero heap allocations).
    if text.is_ascii() {
        let bytes = text.as_bytes();
        match state.mode {
            Mode::Verbatim(name) => {
                if !text.contains("\\end{") || find_end_env(text, name).is_none() {
                    return;
                }
            }
            Mode::Normal if state.cmd.is_empty() => {
                let mut has_special = false;
                for &b in bytes {
                    match b {
                        b'%' => break,
                        b'\\' | b'$' | b'{' | b'}' | b'[' | b']' => {
                            has_special = true;
                            break;
                        }
                        _ => {}
                    }
                }
                if !has_special {
                    return;
                }
            }
            Mode::MathEnv(_) if state.math_text_depth == 0 && !state.pending_math_text => {
                let mut has_backslash = false;
                for &b in bytes {
                    if b == b'%' {
                        break;
                    }
                    if b == b'\\' {
                        has_backslash = true;
                        break;
                    }
                }
                if !has_backslash {
                    return;
                }
            }
            Mode::Math(_) if state.math_text_depth == 0 && !state.pending_math_text => {
                if bytes.iter().all(u8::is_ascii_whitespace) {
                    *state = State::default();
                    return;
                }
                let mut has_trigger = false;
                for &b in bytes {
                    if b == b'%' {
                        break;
                    }
                    if b == b'$' || b == b'\\' {
                        has_trigger = true;
                        break;
                    }
                }
                if !has_trigger {
                    return;
                }
            }
            _ => {}
        }
    }
    scan_line(text, state, None);
}

/// The tokens of one line as `(from, to, token)` in char columns; `state` goes from the line's start
/// state to the next line's.
pub fn line(text: &str, state: &mut State) -> Vec<(usize, usize, Token)> {
    let mut out = Vec::new();
    scan_line(text, state, Some(&mut out));
    out
}

/// Masks comments and inline verbatim spans (`\verb`, `\Verb`, `\lstinline`, `\mintinline`,
/// `\path`) on a single line so literal `\begin{verbatim}` text never triggers verbatim mode.
fn code_without_inline_verbatim(text: &str) -> String {
    let slice = TextSlice::new(text);
    let mut s = Stream {
        s: &slice,
        pos: 0,
        start: 0,
    };
    let mut out = String::with_capacity(text.len());
    while !s.eol() {
        s.start = s.pos;
        match s.peek() {
            Some('\\') => {
                if s.match_cmd(|c| c.is_ascii_alphabetic()) {
                    if let Some(cmd) = inline_verb_cmd(&s) {
                        skip_inline_verbatim(&mut s, cmd);
                        out.push(' ');
                    } else {
                        for i in s.start..s.pos {
                            if let Some(ch) = s.get(i) {
                                out.push(ch);
                            }
                        }
                    }
                } else {
                    if let Some(c0) = s.next() {
                        out.push(c0);
                    }
                    if let Some(c1) = s.next() {
                        out.push(c1);
                    }
                }
            }
            Some('%') => break,
            Some(ch) => {
                out.push(ch);
                s.pos += 1;
            }
            None => break,
        }
    }
    out
}

/// The verbatim-like environment this line opens and leaves open, outside comments and inline
/// verbatim commands.
fn opens_verbatim(text: &str) -> Option<&'static str> {
    if !text.contains("\\begin{") {
        return None;
    }
    let code = code_without_inline_verbatim(text);
    if !code.contains("\\begin{") {
        return None;
    }
    super::commands::VERBATIM.iter().copied().find(|&name| {
        rfind_begin_env(&code, name).is_some_and(|i| find_end_env(&code[i..], name).is_none())
    })
}

/// A line of a .bib file: the `@type`, the entry's key, field names, braces and `%` comments.
/// Line by line, so a value spread over several lines is plain text after its first.
pub fn bib_line(text: &str) -> Vec<(usize, usize, Token)> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = c.iter().take_while(|ch| ch.is_whitespace()).count();
    if c.get(i) == Some(&'%') {
        return vec![(i, c.len(), Token::Comment)];
    }
    let word = |i: usize| {
        i + c[i..]
            .iter()
            .take_while(|ch| ch.is_alphanumeric() || "_-:.".contains(**ch))
            .count()
    };
    if c.get(i) == Some(&'@') {
        let end = word(i + 1);
        out.push((i, end, Token::Tag));
        i = end;
        if matches!(c.get(i), Some('{' | '(')) {
            out.push((i, i + 1, Token::Bracket));
            let key = i
                + 1
                + c[i + 1..]
                    .iter()
                    .take_while(|ch| !ch.is_whitespace() && **ch != ',' && **ch != '}')
                    .count();
            if key > i + 1 {
                out.push((i + 1, key, Token::Atom));
            }
            i = key;
        }
    } else {
        let end = word(i);
        let eq = end
            + c[end..]
                .iter()
                .take_while(|ch| **ch == ' ' || **ch == '\t')
                .count();
        if end > i && c.get(eq) == Some(&'=') {
            out.push((i, end, Token::Keyword));
            i = eq + 1;
        }
    }
    for (k, ch) in c.iter().enumerate().skip(i) {
        if matches!(ch, '{' | '}' | '"') {
            out.push((k, k + 1, Token::Bracket));
        }
    }
    out
}

fn advance_doc_line(d: &Doc, k: usize, st: &mut State) {
    let slice = d.rope.line(k);
    match slice.as_str() {
        Some(s) => advance_state(s.trim_end_matches(['\n', '\r']), st),
        None => {
            let owned = slice.to_string();
            advance_state(owned.trim_end_matches(['\n', '\r']), st);
        }
    }
}

/// Per-line start states of a document, incrementally maintained by [`LineStateCache`] (`ED-10`, `BUG-116`).
#[derive(Default)]
pub struct Highlighter {
    cache: LineStateCache<State>,
}

impl Highlighter {
    /// Forgets cached states strictly after line `n` (fallback when line-count deltas are unknown).
    pub fn invalidate_from(&mut self, n: usize) {
        self.cache.invalidate_from(n);
    }

    /// Drops all cached states.
    pub fn clear(&mut self) {
        self.cache.clear();
    }

    /// Resets the shared per-frame catch-up budget (`MAX_CATCHUP_PER_FRAME` lines total) at the
    /// start of a UI frame.
    pub fn begin_frame(&mut self) {
        self.cache.begin_frame();
    }

    /// True if a `tokens`/`tokens_doc` query in this frame hit the catch-up budget and requires
    /// another frame to finish converging.
    pub fn needs_repaint(&self) -> bool {
        self.cache.needs_repaint()
    }

    /// Applies an edit spanning `from .. old_lines - tail` -> `from .. new_lines - tail` with
    /// zero-alloc rope borrowing and bounded 64-line synchronous convergence (`ED-10`).
    pub fn patch(&mut self, from: usize, old_lines: usize, new_lines: usize, tail: usize, d: &Doc) {
        self.cache.patch(from, old_lines, new_lines, tail, |k, st| {
            advance_doc_line(d, k, st);
        });
    }

    /// Applies an edit using a line-text callback (for callers/tests without a `Doc`).
    #[cfg(test)]
    pub fn patch_with(
        &mut self,
        from: usize,
        old_lines: usize,
        new_lines: usize,
        tail: usize,
        line_text: impl Fn(usize) -> String,
    ) {
        self.cache.patch(from, old_lines, new_lines, tail, |k, st| {
            advance_state(&line_text(k), st);
        });
    }

    /// The tokens of line `n`, advancing cached states within the frame catch-up budget.
    #[cfg(test)]
    pub fn tokens(
        &mut self,
        n: usize,
        line_text: impl Fn(usize) -> String,
    ) -> Vec<(usize, usize, Token)> {
        let (mut st, _) = self.cache.state_at(n, |k, s| {
            advance_state(&line_text(k), s);
        });
        line(&line_text(n), &mut st)
    }

    /// Zero-alloc rope-borrowing variant of [`Self::tokens`] for Wave 3.2 `view.rs`.
    pub fn tokens_doc(&mut self, d: &Doc, n: usize) -> Vec<(usize, usize, Token)> {
        let (mut st, _) = self.cache.state_at(n, |k, s| {
            advance_doc_line(d, k, s);
        });
        let slice = d.rope.line(n);
        match slice.as_str() {
            Some(s) => line(s.trim_end_matches(['\n', '\r']), &mut st),
            None => {
                let owned = slice.to_string();
                line(owned.trim_end_matches(['\n', '\r']), &mut st)
            }
        }
    }

    /// True when line `line` starts inside a verbatim-like environment (`ED-1`). Advances the
    /// `LineStateCache` dirty frontier through `line` so it never reads stale state. Exact, so it
    /// can scan to the line: production callers use the budgeted variant below (`E-14`).
    #[cfg(test)]
    pub fn is_verbatim_line(&mut self, d: &Doc, line: usize) -> bool {
        let st = self.cache.state_at_exact(line, |k, s| {
            advance_doc_line(d, k, s);
        });
        matches!(st.mode, Mode::Verbatim(_))
    }

    /// Frame-budgeted variant of [`Self::is_verbatim_line`] for viewport rendering (gutter fold
    /// indicators): returns `(is_verbatim, exact)` without exceeding the per-frame catch-up cap.
    pub fn is_verbatim_line_budgeted(&mut self, d: &Doc, line: usize) -> (bool, bool) {
        let (st, exact) = self.cache.state_at(line, |k, s| {
            advance_doc_line(d, k, s);
        });
        (matches!(st.mode, Mode::Verbatim(_)), exact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(text: &str) -> Vec<(String, Token)> {
        let mut st = State::default();
        let chars: Vec<char> = text.chars().collect();
        line(text, &mut st)
            .into_iter()
            .map(|(a, b, t)| (chars[a..b].iter().collect(), t))
            .collect()
    }

    #[test]
    fn maths_rows_dots_and_greek_are_not_errors() {
        let mut st = State::default();
        line("$$", &mut st);
        let t = line("α + x \\\\ y. 0.5", &mut st);
        assert!(t.iter().all(|t| t.2 != Token::Error), "{t:?}");
        // An indented blank line ends an unclosed $ like an empty one.
        let mut st = State::default();
        line("text $x", &mut st);
        line("   ", &mut st);
        assert_eq!(st, State::default());
    }

    #[test]
    fn verbatim_and_verb_contents_are_not_latex() {
        let mut st = State::default();
        line("\\begin{lstlisting}[language=bash]", &mut st);
        assert!(line("$ ls -l } ]", &mut st).is_empty());
        line("\\end{lstlisting}", &mut st);
        assert!(!matches!(st.mode, Mode::Verbatim(_)));
        let after = line("text $x$", &mut st);
        assert!(after.iter().any(|t| t.2 == Token::Keyword));
        // \verb with a dollar does not open maths for what follows.
        let t = toks("\\verb|$| and \\textbf{x}");
        assert_eq!(t[0], ("\\verb|$|".into(), Token::Atom));
        assert!(t.iter().all(|t| t.1 != Token::Keyword));
        // A commented \begin{verbatim} opens nothing.
        let mut st = State::default();
        line("% \\begin{verbatim}", &mut st);
        assert_eq!(st, State::default());
    }

    #[test]
    fn commands_their_arguments_and_brackets() {
        // As in stex, only the first argument of \usepackage takes the atom colour (the reference shows
        // `T1` orange and `fontenc` plain). Neighbouring brackets merge into one span.
        assert_eq!(
            toks("\\usepackage[T1]{fontenc}"),
            vec![
                ("\\usepackage".into(), Token::Tag),
                ("[".into(), Token::Bracket),
                ("T1".into(), Token::Atom),
                ("]{".into(), Token::Bracket),
                ("}".into(), Token::Bracket),
            ]
        );
        assert_eq!(
            toks("\\begin{document}")[2],
            ("document".into(), Token::Atom)
        );
        // \section's argument is plain text: only the command is coloured.
        let t = toks("\\section{Intro}");
        assert_eq!(t[0], ("\\section".into(), Token::Tag));
        assert!(!t.iter().any(|(s, _)| s == "Intro"));
    }

    #[test]
    fn bib_entries_fields_and_comments() {
        let t = |s: &str| -> Vec<(String, Token)> {
            let chars: Vec<char> = s.chars().collect();
            bib_line(s)
                .into_iter()
                .map(|(a, b, t)| (chars[a..b].iter().collect(), t))
                .collect()
        };
        assert_eq!(
            t("@article{müller2020,"),
            [
                ("@article".into(), Token::Tag),
                ("{".into(), Token::Bracket),
                ("müller2020".into(), Token::Atom)
            ]
        );
        assert_eq!(
            t("  title = {Über {LaTeX}},"),
            [
                ("title".into(), Token::Keyword),
                ("{".into(), Token::Bracket),
                ("{".into(), Token::Bracket),
                ("}".into(), Token::Bracket),
                ("}".into(), Token::Bracket)
            ]
        );
        assert_eq!(t("% a note"), [("% a note".into(), Token::Comment)]);
        assert!(t("  continued text").is_empty());
    }

    #[test]
    fn maths_and_comments() {
        let t = toks("$x^2 + 10$ % note");
        assert_eq!(t[0], ("$".into(), Token::Keyword));
        assert_eq!(t[1], ("x".into(), Token::Atom));
        assert_eq!(t[2], ("^".into(), Token::Tag));
        assert_eq!(t[3], ("2".into(), Token::Number));
        assert_eq!(t[4], ("10".into(), Token::Number));
        assert_eq!(t[5], ("$".into(), Token::Keyword));
        assert_eq!(t.last().unwrap(), &("% note".into(), Token::Comment));
        assert_eq!(toks("}")[0].1, Token::Error);
    }

    #[test]
    fn maths_spans_lines_until_an_empty_line() {
        let mut st = State::default();
        line("\\[ a", &mut st);
        assert_eq!(line("b \\]", &mut st)[0].2, Token::Atom);
        let mut st = State::default();
        line("$ open", &mut st);
        line("", &mut st);
        assert_eq!(line("plain", &mut st), vec![]);
    }

    #[test]
    fn the_highlighter_keeps_line_states() {
        let lines = ["\\[", "x", "\\]", "y"];
        let mut h = Highlighter::default();
        assert_eq!(h.tokens(1, |n| lines[n].into())[0].2, Token::Atom);
        assert_eq!(h.tokens(3, |n| lines[n].into()), vec![]);
    }

    #[test]
    fn verb_inline_does_not_open_verbatim_block() {
        let mut st = State::default();
        line("Use \\verb|\\begin{verbatim}| here", &mut st);
        assert_eq!(
            st,
            State::default(),
            "inline \\verb must not start verbatim"
        );
        let t = line("\\section{Real}", &mut st);
        assert!(t.iter().any(|(_, _, tok)| *tok == Token::Tag));
    }

    #[test]
    fn ed11_math_env_outer_only_nested_text_with_inline_math_and_blank_line() {
        let mut st = State::default();
        line("\\begin{equation}", &mut st);
        assert_eq!(st.mode, Mode::MathEnv("equation"));

        // Nested \begin{cases} must NOT clobber outer MathEnv("equation").
        let inner_open = line("  f(x) = \\begin{cases}", &mut st);
        assert_eq!(st.mode, Mode::MathEnv("equation"));
        assert!(inner_open.iter().all(|t| t.2 != Token::Error));

        // \text{if $y > 0$} inside MathEnv: "if" is plain text, $y > 0$ is nested math, no errors,
        // and outer MathEnv("equation") stays intact!
        let text_line = "    1 & \\text{if $y > 0$} \\\\";
        let chars: Vec<char> = text_line.chars().collect();
        let pairs: Vec<(String, Token)> = line(text_line, &mut st)
            .into_iter()
            .map(|(a, b, t)| (chars[a..b].iter().collect(), t))
            .collect();
        assert_eq!(st.mode, Mode::MathEnv("equation"));
        assert_eq!(st.math_text_depth, 0);
        assert!(!st.math_text_inline);
        assert!(
            pairs.iter().all(|(_, tok)| *tok != Token::Error),
            "{pairs:?}"
        );
        assert!(pairs.contains(&("\\text".into(), Token::Tag)));
        assert!(
            !pairs.iter().any(|(s, _)| s == "if"),
            "prose inside \\text should be plain: {pairs:?}"
        );
        assert!(pairs.contains(&("$".into(), Token::Keyword)));
        assert!(pairs.contains(&("y".into(), Token::Atom)));
        assert!(pairs.contains(&("0".into(), Token::Number)));

        // Closing nested \end{cases} does NOT exit outer equation.
        line("  \\end{cases}", &mut st);
        assert_eq!(st.mode, Mode::MathEnv("equation"));

        // Blank line preserves MathEnv (unlike delimiter Mode::Math).
        line("   ", &mut st);
        assert_eq!(st.mode, Mode::MathEnv("equation"));

        // Matching \end{equation} returns cleanly to Normal.
        let close = line("\\end{equation}", &mut st);
        assert_eq!(st.mode, Mode::Normal);
        assert!(close.iter().any(|&(_, _, t)| t == Token::Tag));
        assert!(close.iter().any(|&(_, _, t)| t == Token::Atom));
    }

    #[test]
    fn ed11_hundred_percent_comment_bug_and_escaped_percent() {
        // `100% comment`: `100` is Atom, `% comment` is Comment!
        let t = toks("100% comment");
        assert_eq!(
            t,
            vec![
                ("100".into(), Token::Atom),
                ("% comment".into(), Token::Comment),
            ]
        );
        // `100\% text`: `100` is Atom, `\%` is Tag (escaped percent), `text` is plain prose!
        let t2 = toks("100\\% text");
        assert_eq!(
            t2,
            vec![("100".into(), Token::Atom), ("\\%".into(), Token::Tag)]
        );
    }

    #[test]
    fn ed11_inline_verbatim_mintinline_path_and_plugins_sync() {
        // \mintinline and \path must not corrupt math state on `$`.
        let t1 = toks("\\mintinline[fontsize=\\small]{python}|x = $1| and $y$");
        assert_eq!(t1[0].1, Token::Atom);
        assert_eq!(t1.last(), Some(&("$".into(), Token::Keyword)));
        let t2 = toks("\\path{a/$b_c} and plain");
        assert_eq!(t2[0], ("\\path{a/$b_c}".into(), Token::Atom));
        assert!(t2.iter().all(|(_, k)| *k != Token::Keyword));
        let t3 = toks("\\path[draw] (0,0) -- (1,1); $x$");
        assert_eq!(t3[0], ("\\path".into(), Token::Tag));
        assert_eq!(t3.last(), Some(&("$".into(), Token::Keyword)));

        // PLUGINS includes cleveref, all WR-7 biblatex MULTI_CITE_CMDS, and include commands.
        for &mc in lemmata_project::prose::MULTI_CITE_CMDS {
            let cmd = format!("\\{mc}{{key}}");
            let t = toks(&cmd);
            assert!(
                t.iter().any(|(s, k)| s == "key" && *k == Token::Atom),
                "expected Atom arg for WR-7 multi-cite {cmd}: {t:?}"
            );
        }
        for cmd in [
            "\\cref{fig:a}",
            "\\Cref{sec:b}",
            "\\includegraphics{fig.png}",
            "\\input{ch1}",
        ] {
            let t = toks(cmd);
            assert!(
                t.iter().any(|(_, k)| *k == Token::Atom),
                "expected Atom arg for {cmd}: {t:?}"
            );
        }
    }

    #[test]
    fn ed10_advance_state_matches_line_and_is_verbatim_line_is_exact() {
        let src = "\\begin{equation}\n  x = \\text{if $y > 0$}\n\\end{equation}\n\
                   \\begin{verbatim}\n  \\section{not real}\n\\end{verbatim}\nplain";
        let d = Doc::new(src);
        let mut st_full = State::default();
        let mut st_fast = State::default();
        for k in 0..d.line_count() {
            let text = d.line(k);
            let _ = line(&text, &mut st_full);
            advance_state(&text, &mut st_fast);
            assert_eq!(st_fast, st_full, "state diverged at line {k}");
        }

        let mut hl = Highlighter::default();
        assert!(!hl.is_verbatim_line(&d, 3)); // `\begin{verbatim}` itself
        assert!(hl.is_verbatim_line(&d, 4)); // inside verbatim
        assert!(hl.is_verbatim_line(&d, 5)); // `\end{verbatim}` line starts in verbatim
        assert!(!hl.is_verbatim_line(&d, 6)); // after verbatim

        // Exercise incremental Highlighter::patch, patch_with, tokens_doc, begin_frame, needs_repaint, clear.
        hl.begin_frame();
        let eq_toks = hl.tokens_doc(&d, 1);
        assert!(eq_toks.iter().any(|&(_, _, t)| t == Token::Tag));
        assert!(!hl.needs_repaint());

        // Edit via `patch` on a large doc: non-converging `\begin{verbatim}` at line 10 + jump to 1500.
        let mut big_lines = vec!["\\section{A}".to_owned(); 1501];
        let mut big_hl = Highlighter::default();
        let _ = big_hl.is_verbatim_line(&Doc::new(&big_lines.join("\n")), 1500);
        big_lines[10] = "\\begin{verbatim}".to_owned();
        let big_doc = Doc::new(&big_lines.join("\n"));
        big_hl.patch(10, 1501, 1501, 1490, &big_doc);
        big_hl.begin_frame();
        let _ = big_hl.tokens_doc(&big_doc, 1500);
        assert!(big_hl.needs_repaint());
        // Catch up across remaining frames.
        for _ in 0..4 {
            big_hl.begin_frame();
            let toks_1500 = big_hl.tokens_doc(&big_doc, 1500);
            if !big_hl.needs_repaint() {
                assert!(toks_1500.is_empty(), "verbatim line 1500 has no tokens");
                break;
            }
        }
        assert!(!big_hl.needs_repaint());
        assert!(big_hl.is_verbatim_line(&big_doc, 1500));

        big_hl.patch_with(10, 1501, 1501, 1490, |k| {
            if k == 10 {
                "plain".into()
            } else {
                big_lines[k].clone()
            }
        });
        big_hl.clear();
        assert!(!big_hl.needs_repaint());
    }

    #[test]
    fn ed1_in_inline_verbatim_detects_body_and_allows_header() {
        assert!(in_inline_verbatim("\\verb|\\sec"));
        assert!(!in_inline_verbatim("\\verb|x| \\sec"));
        assert!(in_inline_verbatim("\\Verb[fontsize=\\small]|\\sec"));
        assert!(!in_inline_verbatim("\\Verb[fontsize=\\sm"));
        assert!(in_inline_verbatim("\\lstinline[language=Python]|\\sec"));
        assert!(in_inline_verbatim("\\lstinline{\\sec"));
        assert!(!in_inline_verbatim("\\lstinline[language=Py"));
        assert!(in_inline_verbatim("\\mintinline{python}|\\sec"));
        assert!(in_inline_verbatim("\\mintinline[linenos]{python}{\\sec"));
        assert!(!in_inline_verbatim("\\mintinline[linenos]{py"));
        assert!(in_inline_verbatim("\\path{foo/\\bar"));
        assert!(!in_inline_verbatim("\\path{foo/bar} \\sec"));
        // TikZ's `\path` is a drawing command, not url's verbatim `\path`.
        assert!(!in_inline_verbatim("\\path[draw] (0,0) -- (1,1); \\sec"));
        assert!(!in_inline_verbatim("\\path (0,0) node {\\sec"));
        assert!(in_inline_verbatim("\\path|foo/\\bar"));
        // Escaped backslash before `verb` is literal text, not `\verb`.
        assert!(!in_inline_verbatim("\\\\verb|\\sec"));
        assert!(in_inline_verbatim("\\\\\\verb|\\sec"));
    }
}
