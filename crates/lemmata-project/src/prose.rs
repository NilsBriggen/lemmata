//! Finds the prose words in LaTeX source: text the reader sees, without
//! commands, their technical arguments, comments or maths. Used for word
//! counts; the editor's spell checker follows the same rules.
//!
//! Verbatim environments, inline verbatim commands (`\verb`, `\lstinline`,
//! `\mintinline`, `\path`), URLs (`\url`, `\nolinkurl`, `\href`), and `%`
//! comments are shared with [`crate::CodeScanner`].

use std::borrow::Cow;

/// Environments whose content is maths or graphics (not prose, though `%` is still a comment).
/// Verbatim environments are owned by [`crate::CodeScanner`].
const NON_PROSE_ENVS: &[&str] = &[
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
    "tikzpicture",
];

/// `biblatex` multi-cite commands that accept optional global `(pre)(post)` notes followed by
/// arbitrarily many `[pre][post]{key}` citation groups.
/// Keep `apps/lemmata/src/editor/highlight.rs` `PLUGINS` in sync with this list.
pub const MULTI_CITE_CMDS: &[&str] = &[
    "cites",
    "Cites",
    "parencites",
    "Parencites",
    "footcites",
    "Footcites",
    "footcitetexts",
    "Footcitetexts",
    "textcites",
    "Textcites",
    "smartcites",
    "Smartcites",
    "supercites",
    "autocites",
    "Autocites",
    "fullcites",
    "footfullcites",
    "volcites",
    "Volcites",
    "pvolcites",
    "Pvolcites",
    "fvolcites",
    "Fvolcites",
    "tvolcites",
    "Tvolcites",
    "svolcites",
    "Svolcites",
    "avolcites",
    "Avolcites",
    "notecites",
    "Notecites",
    "pnotecites",
    "Pnotecites",
    "fnotecites",
    "Fnotecites",
];

/// Declarative argument-skipping specification: `(command_name, max_optional_args, braced_to_skip)`.
///
/// Only the leading technical arguments are skipped; any subsequent braced argument (such as the
/// text argument of `\textcolor{red}{text}`, `\colorbox{yellow}{note}`, `\multicolumn{2}{c}{Head}`,
/// `\hyperref[sec:a]{Section}`, or `\newacronym{cpu}{CPU}{central processing unit}`) remains
/// visible as prose.
pub const CMD_ARG_SPEC: &[(&str, u8, u8)] = &[
    // Color, box, table, link, and glossary commands whose final braced argument is prose:
    ("textcolor", 1, 1),
    ("colorbox", 1, 1),
    ("fcolorbox", 1, 2),
    ("multicolumn", 0, 2),
    ("multirow", 2, 2),
    ("hyperref", 1, 0),
    ("glslink", 1, 1),
    ("glsdisp", 1, 1),
    ("newacronym", 1, 2),
    // siunitx:
    ("SI", 1, 2),
    ("qty", 1, 2),
    ("num", 1, 1),
    ("unit", 1, 1),
    ("si", 1, 1),
    ("ang", 1, 1),
    ("SIrange", 1, 3),
    ("qtyrange", 1, 3),
    ("SIlist", 1, 2),
    ("qtylist", 1, 2),
    ("numrange", 1, 2),
    ("numlist", 1, 1),
    ("numproduct", 1, 1),
    ("qtyproduct", 1, 2),
    ("complexnum", 1, 1),
    ("complexqty", 1, 2),
    ("sisetup", 0, 1),
    // glossaries & acronym:
    ("gls", 1, 1),
    ("Gls", 1, 1),
    ("GLS", 1, 1),
    ("glspl", 1, 1),
    ("Glspl", 1, 1),
    ("GLSpl", 1, 1),
    ("glstext", 1, 1),
    ("Glstext", 1, 1),
    ("GLStext", 1, 1),
    ("glsfirst", 1, 1),
    ("Glsfirst", 1, 1),
    ("glsplural", 1, 1),
    ("Glsplural", 1, 1),
    ("glsname", 1, 1),
    ("Glsname", 1, 1),
    ("glssymbol", 1, 1),
    ("glsdesc", 1, 1),
    ("Glsdesc", 1, 1),
    ("glsadd", 1, 1),
    ("glsaddall", 1, 0),
    ("glsreset", 0, 1),
    ("glsunset", 0, 1),
    ("glsentrytext", 0, 1),
    ("Glsentrytext", 0, 1),
    ("glsentryname", 0, 1),
    ("glsentryshort", 0, 1),
    ("glsentrylong", 0, 1),
    ("glsentryfull", 0, 1),
    ("acrshort", 1, 1),
    ("Acrshort", 1, 1),
    ("ACRshort", 1, 1),
    ("acrshortpl", 1, 1),
    ("Acrshortpl", 1, 1),
    ("acrlong", 1, 1),
    ("Acrlong", 1, 1),
    ("ACRlong", 1, 1),
    ("acrlongpl", 1, 1),
    ("Acrlongpl", 1, 1),
    ("acrfull", 1, 1),
    ("Acrfull", 1, 1),
    ("ACRfull", 1, 1),
    ("acrfullpl", 1, 1),
    ("Acrfullpl", 1, 1),
    ("cgls", 1, 1),
    ("cGls", 1, 1),
    ("cglspl", 1, 1),
    ("cGlspl", 1, 1),
    ("ac", 1, 1),
    ("Ac", 1, 1),
    ("acp", 1, 1),
    ("Acp", 1, 1),
    ("acs", 1, 1),
    ("acsp", 1, 1),
    ("acl", 1, 1),
    ("Acl", 1, 1),
    ("aclp", 1, 1),
    ("Aclp", 1, 1),
    ("acf", 1, 1),
    ("Acf", 1, 1),
    ("acfp", 1, 1),
    ("Acfp", 1, 1),
    ("acused", 0, 1),
    ("acresetall", 0, 0),
    ("acsu", 0, 1),
    ("aclu", 0, 1),
    ("iac", 0, 1),
    ("Iac", 0, 1),
    // Labels & cross-references:
    ("label", 0, 1),
    ("ref", 0, 1),
    ("eqref", 0, 1),
    ("cref", 0, 1),
    ("Cref", 0, 1),
    ("cpageref", 0, 1),
    ("Cpageref", 0, 1),
    ("crefrange", 0, 2),
    ("Crefrange", 0, 2),
    ("autoref", 0, 1),
    ("pageref", 0, 1),
    ("nameref", 0, 1),
    ("vref", 0, 1),
    ("Vref", 0, 1),
    // Single citations:
    ("cite", 2, 1),
    ("Cite", 2, 1),
    ("citep", 2, 1),
    ("citet", 2, 1),
    ("Citep", 2, 1),
    ("Citet", 2, 1),
    ("citealt", 2, 1),
    ("citealp", 2, 1),
    ("citeauthor", 2, 1),
    ("Citeauthor", 2, 1),
    ("citeyear", 2, 1),
    ("citeyearpar", 2, 1),
    ("citetitle", 2, 1),
    ("citeurl", 2, 1),
    ("citedate", 2, 1),
    ("parencite", 2, 1),
    ("Parencite", 2, 1),
    ("textcite", 2, 1),
    ("Textcite", 2, 1),
    ("autocite", 2, 1),
    ("Autocite", 2, 1),
    ("footcite", 2, 1),
    ("Footcite", 2, 1),
    ("footcitetext", 2, 1),
    ("smartcite", 2, 1),
    ("Smartcite", 2, 1),
    ("supercite", 2, 1),
    ("fullcite", 2, 1),
    ("footfullcite", 2, 1),
    ("nocite", 0, 1),
    ("citenum", 0, 1),
    ("volcite", 2, 2),
    ("Volcite", 2, 2),
    ("pvolcite", 2, 2),
    ("fvolcite", 2, 2),
    ("tvolcite", 2, 2),
    // Files, packages, graphics, bibliographies:
    ("input", 0, 1),
    ("include", 0, 1),
    ("includeonly", 0, 1),
    ("subfile", 0, 1),
    ("import", 0, 2),
    ("subimport", 0, 2),
    ("usepackage", 1, 1),
    ("RequirePackage", 1, 1),
    ("documentclass", 1, 1),
    ("LoadClass", 1, 1),
    ("includegraphics", 1, 1),
    ("includepdf", 1, 1),
    ("includesvg", 1, 1),
    ("lstinputlisting", 1, 1),
    ("inputminted", 1, 2),
    ("bibliography", 0, 1),
    ("addbibresource", 1, 1),
    ("bibliographystyle", 0, 1),
    ("printbibliography", 1, 0),
    ("bibitem", 1, 1),
    // Macro/environment definitions & lengths/counters:
    ("newcommand", 2, 2),
    ("renewcommand", 2, 2),
    ("providecommand", 2, 2),
    ("DeclareMathOperator", 0, 2),
    ("DeclarePairedDelimiter", 0, 3),
    ("newenvironment", 2, 3),
    ("renewenvironment", 2, 3),
    ("setlength", 0, 2),
    ("addtolength", 0, 2),
    ("hspace", 0, 1),
    ("vspace", 0, 1),
    ("setcounter", 0, 2),
    ("addtocounter", 0, 2),
    ("stepcounter", 0, 1),
    ("refstepcounter", 0, 1),
    // Styling, themes, fonts, identifiers:
    ("graphicspath", 0, 1),
    ("color", 1, 1),
    ("definecolor", 0, 3),
    ("pagecolor", 1, 1),
    ("hypersetup", 0, 1),
    ("lstset", 0, 1),
    ("pagestyle", 0, 1),
    ("thispagestyle", 0, 1),
    ("usetheme", 1, 1),
    ("usecolortheme", 1, 1),
    ("usefonttheme", 1, 1),
    ("setmainfont", 1, 1),
    ("setsansfont", 1, 1),
    ("setmonofont", 1, 1),
    ("geometry", 0, 1),
    ("newpage", 0, 0),
    ("clearpage", 0, 0),
    ("texttt", 0, 1),
    ("doi", 0, 1),
    ("email", 0, 1),
    ("mailto", 0, 1),
    ("url", 0, 1),
];

/// Environments that take arguments after `\begin{env}`, and how many braced ones follow the
/// optional `[..]`: `\begin{figure}[htbp]`, `\begin{tabular}{lcr}`, `\begin{tabularx}{\linewidth}{lX}`.
/// Not every environment: `\begin{theorem}[Pythagoras]` has prose in its brackets.
const ENV_ARGS: &[(&str, usize)] = &[
    ("figure", 0),
    ("figure*", 0),
    ("table", 0),
    ("table*", 0),
    ("sidewaysfigure", 0),
    ("sidewaystable", 0),
    ("algorithm", 0),
    ("itemize", 0),
    ("enumerate", 0),
    ("description", 0),
    ("tabular", 1),
    ("array", 1),
    ("longtable", 1),
    ("minipage", 1),
    ("subfigure", 1),
    ("multicols", 1),
    ("adjustbox", 1),
    ("tabular*", 2),
    ("tabularx", 2),
    ("tabulary", 2),
    ("wrapfigure", 2),
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct State {
    /// Multi-line verbatim environment state shared with `CodeScanner`.
    code: crate::CodeScanner,
    /// Inside `$ … $` or `\( … \)` that spans lines, with what closes it.
    inline: Option<&'static str>,
    /// Inside a math or tikz environment, with its static name.
    env: Option<&'static str>,
    /// Inside `$$ … $$` or `\[ … \]` that spans lines.
    display: Option<&'static str>,
    /// Inside an `otherlanguage` or `otherlanguage*` environment.
    foreign: Option<&'static str>,
    /// Brace nesting depth inside `\foreignlanguage{lang}{...}` spanning lines.
    foreign_braces: u32,
}

/// Zero-allocation line-state advancement for incremental caches (`LineStateCache<prose::State>`).
/// Updates `state` identically to [`words`] / [`own_language_words`] without allocating a word list.
pub fn advance_state(line: &str, state: &mut State) {
    scan_impl::<false>(line, state, |_, _, _, _| {});
}

/// Byte ranges of prose words in one line, updating `state` for
/// environments that span lines.
pub fn words(line: &str, state: &mut State) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    scan_impl::<true>(line, state, |a, b, _, _| out.push((a, b)));
    out
}

/// The words of `words` in the document's own language: those in `\foreignlanguage{…}{…}` or an
/// `otherlanguage` environment (and raw TeX-accented words) are left out, so callers that slice
/// `&line[a..b]` without accent normalization don't mark raw TeX commands.
/// Prefer [`own_language_words_normalized`] when spell-checking so `\"Uber` is checked as `"Über"`.
pub fn own_language_words(line: &str, state: &mut State) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    scan_impl::<true>(line, state, |a, b, foreign, tex_accent| {
        if !foreign && !tex_accent {
            out.push((a, b));
        }
    });
    out
}

/// Own-language prose words with original byte spans in `line` and Unicode-normalized text
/// (`\"Uber` → `"Über"`, `\'Ecole` → `"École"`, `Schr\"odinger` → `"Schrödinger"`, `Stra\ss{}e` → `"Straße"`).
/// Plain words without TeX accents borrow directly from `line` with zero heap allocation.
pub fn own_language_words_normalized<'a>(
    line: &'a str,
    state: &mut State,
) -> Vec<(usize, usize, Cow<'a, str>)> {
    let mut out = Vec::new();
    scan_impl::<true>(line, state, |a, b, foreign, tex_accent| {
        if !foreign {
            let raw = &line[a..b];
            let text = if tex_accent {
                normalize_tex_word(raw)
            } else {
                Cow::Borrowed(raw)
            };
            out.push((a, b, text));
        }
    });
    out
}

/// Normalizes TeX accent sequences inside a prose word (`\"Uber` → `"Über"`, `\'Ecole` → `"École"`,
/// `Schr\"odinger` → `"Schrödinger"`, `Erd\H{o}s` → `"Erdős"`, `Stra\ss{}e` → `"Straße"`) to
/// Unicode. Returns `Cow::Borrowed(raw)` with zero allocation if `raw` contains no TeX accents.
pub fn normalize_tex_word(raw: &str) -> Cow<'_, str> {
    if !raw.contains('\\') {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let rest = &raw[i..];
        if let Some((len, text)) = accent_or_braced_at(rest) {
            push_accent(&mut out, text);
            i += len;
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    Cow::Owned(out)
}

/// Core single-pass scanner shared by [`advance_state`], [`words`], [`own_language_words`], and
/// [`own_language_words_normalized`]. Performs zero heap allocations when `EMIT_WORDS == false`.
fn scan_impl<const EMIT_WORDS: bool>(
    line: &str,
    state: &mut State,
    mut emit: impl FnMut(usize, usize, bool, bool),
) {
    // Handle multi-line verbatim environments first via the shared `CodeScanner` (`BUG-063`, `BUG-146`),
    // so `%` inside verbatim lines never hides `\end{verbatim}`.
    let Some(mut i) = state.code.advance_open_verbatim(line) else {
        return;
    };

    // Only a truly blank line (not a `% comment`-only line!) ends a TeX paragraph and resets
    // unclosed inline math / `\foreignlanguage{...}` (`BUG-063`).
    if i == 0 && line.trim().is_empty() {
        state.inline = None;
        state.foreign_braces = 0;
        return;
    }

    let b = line.as_bytes();
    while i < b.len() {
        if let Some(env) = state.env {
            let active = crate::strip_comment(&line[i..]);
            match crate::find_end_env(active, env) {
                Some((_, end_rel)) => {
                    i += end_rel;
                    state.env = None;
                    continue;
                }
                None => return,
            }
        }
        if let Some(close) = state.inline {
            let active = crate::strip_comment(&line[i..]);
            match find_unescaped(active, close) {
                Some(p) => {
                    i += p + close.len();
                    state.inline = None;
                    continue;
                }
                None => return,
            }
        }
        if let Some(close) = state.display {
            let active = crate::strip_comment(&line[i..]);
            match find_unescaped(active, close) {
                Some(p) => {
                    i += p + close.len();
                    state.display = None;
                    continue;
                }
                None => return,
            }
        }

        match b[i] {
            b'%' => break,
            b'{' => {
                if braced_accent_at(&line[i..]).is_some() {
                    i = scan_word::<EMIT_WORDS>(line, i, state, &mut emit);
                } else {
                    if state.foreign_braces > 0 {
                        state.foreign_braces += 1;
                    }
                    i += 1;
                }
            }
            b'}' => {
                if state.foreign_braces > 0 {
                    state.foreign_braces -= 1;
                }
                i += 1;
            }
            b'$' => {
                if line[i..].starts_with("$$") {
                    state.display = Some("$$");
                    i += 2;
                } else {
                    // Inline maths may go on to the next line, up to the next blank one.
                    let active = crate::strip_comment(&line[i + 1..]);
                    i = match find_unescaped(active, "$") {
                        Some(p) => i + 1 + p + 1,
                        None => {
                            state.inline = Some("$");
                            b.len()
                        }
                    };
                }
            }
            b'\\' => {
                // Shared verbatim environment & inline verbatim / URL scanning (`BUG-146`).
                if let Some(next) = state.code.open_verbatim_env(line, i) {
                    i = next;
                    continue;
                }
                if let Some(next) = crate::CodeScanner::skip_inline_verbatim_or_url(line, i) {
                    i = next;
                    continue;
                }
                // Word-initial TeX accents (`\"Uber`, `\'Ecole`, `\c{C}a`, `\ss{}`, ...).
                if accent_at(&line[i..]).is_some() {
                    i = scan_word::<EMIT_WORDS>(line, i, state, &mut emit);
                    continue;
                }

                let rest = &line[i + 1..];
                if rest.starts_with('[') {
                    state.display = Some("\\]");
                    i += 2;
                    continue;
                }
                if rest.starts_with('(') {
                    let active = crate::strip_comment(&line[i + 2..]);
                    i = match find_unescaped(active, "\\)") {
                        Some(p) => i + 2 + p + 2,
                        None => {
                            state.inline = Some("\\)");
                            b.len()
                        }
                    };
                    continue;
                }

                let name_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
                let name = &rest[..name_len];
                if name.is_empty() {
                    // Escaped character like `\%`, `\$`, `\{`, `\}`, `\&`, `\\`.
                    i += 1 + rest.chars().next().map_or(0, char::len_utf8);
                    // A line break's spacing, `\\[6pt]` or `\\*[6pt]`, is not a word.
                    if rest.starts_with('\\') {
                        let at = i + usize::from(line[i..].starts_with('*'));
                        if line[at..].starts_with('[') {
                            i = bracketed_at(line, at).map_or(b.len(), |len| at + len);
                        }
                    }
                    continue;
                }
                i += 1 + name.len();

                if name == "begin" {
                    let at = skip_ws(line, i);
                    if let Some((env, len)) = braced_at(line, at) {
                        i = at + len;
                        if let Some(&non_prose) = NON_PROSE_ENVS.iter().find(|&&e| e == env) {
                            state.env = Some(non_prose);
                        } else if env == "otherlanguage" {
                            state.foreign = Some("otherlanguage");
                            let lang_at = skip_ws(line, i);
                            if let Some((_, len)) = braced_at(line, lang_at) {
                                i = lang_at + len;
                            }
                        } else if env == "otherlanguage*" {
                            state.foreign = Some("otherlanguage*");
                            let lang_at = skip_ws(line, i);
                            if let Some((_, len)) = braced_at(line, lang_at) {
                                i = lang_at + len;
                            }
                        } else if let Some(&(_, n)) = ENV_ARGS.iter().find(|(e, _)| *e == env) {
                            let opt_at = skip_ws(line, i);
                            if line[opt_at..].starts_with('[') {
                                i = bracketed_at(line, opt_at).map_or(b.len(), |len| opt_at + len);
                            }
                            for _ in 0..n {
                                let arg_at = skip_ws(line, i);
                                match braced_at(line, arg_at) {
                                    Some((_, len)) => i = arg_at + len,
                                    None => break,
                                }
                            }
                        }
                    }
                    continue;
                }

                if name == "end" {
                    let at = skip_ws(line, i);
                    if let Some((env, len)) = braced_at(line, at) {
                        i = at + len;
                        if state.foreign == Some(env) {
                            state.foreign = None;
                        }
                    }
                    continue;
                }

                if name == "foreignlanguage" {
                    // \foreignlanguage*[options]{language}{text}: skip options and language, then
                    // track balanced braces across lines via `state.foreign_braces`.
                    if line[i..].starts_with('*') {
                        i += 1;
                    }
                    let mut at = skip_ws(line, i);
                    if line[at..].starts_with('[') {
                        at = bracketed_at(line, at).map_or(b.len(), |len| at + len);
                    }
                    let lang_at = skip_ws(line, at);
                    if let Some((_, len)) = braced_at(line, lang_at) {
                        i = lang_at + len;
                        let text_at = skip_ws(line, i);
                        if line.as_bytes().get(text_at) == Some(&b'{') {
                            state.foreign_braces += 1;
                            i = text_at + 1;
                        }
                    }
                    continue;
                }

                if MULTI_CITE_CMDS.contains(&name) {
                    if line[i..].starts_with('*') {
                        i += 1;
                    }
                    // Optional global `(prenote)(postnote)` arguments.
                    for _ in 0..2 {
                        let at = skip_ws(line, i);
                        if let Some(len) = paren_at(line, at) {
                            i = at + len;
                        } else {
                            break;
                        }
                    }
                    // Repeating `[pre][post]{key}` items; only consume `[...]` when a `{key}` follows.
                    loop {
                        let mut cursor = skip_ws(line, i);
                        let mut opts = 0u8;
                        while opts < 2 && line[cursor..].starts_with('[') {
                            let Some(len) = bracketed_at(line, cursor) else {
                                cursor = b.len();
                                break;
                            };
                            cursor = skip_ws(line, cursor + len);
                            opts += 1;
                        }
                        if let Some((_, len)) = braced_at(line, cursor) {
                            i = cursor + len;
                        } else {
                            break;
                        }
                    }
                    continue;
                }

                if let Some(&(_, max_opts, max_braces)) =
                    CMD_ARG_SPEC.iter().find(|&&(cmd, _, _)| cmd == name)
                {
                    if line[i..].starts_with('*') {
                        i += 1;
                    }
                    let (mut opts, mut braces) = (0u8, 0u8);
                    if max_braces == 0 {
                        while opts < max_opts {
                            let at = skip_ws(line, i);
                            if line[at..].starts_with('[') {
                                i = bracketed_at(line, at).map_or(b.len(), |len| at + len);
                                opts += 1;
                            } else {
                                break;
                            }
                        }
                    } else {
                        while braces < max_braces {
                            let at = skip_ws(line, i);
                            if opts < max_opts && line[at..].starts_with('[') {
                                i = bracketed_at(line, at).map_or(b.len(), |len| at + len);
                                opts += 1;
                                continue;
                            }
                            if let Some((_, len)) = braced_at(line, at) {
                                i = at + len;
                                braces += 1;
                            } else {
                                break;
                            }
                        }
                    }
                }
            }
            c if c.is_ascii_alphabetic() || c >= 0x80 => {
                if EMIT_WORDS {
                    i = scan_word::<true>(line, i, state, &mut emit);
                } else {
                    // Fast state-only skip over plain prose bytes that cannot change `State`.
                    i += 1;
                    while i < b.len() && !matches!(b[i], b'\\' | b'$' | b'%' | b'{' | b'}') {
                        i += 1;
                    }
                }
            }
            _ => i += 1,
        }
    }
}

fn scan_word<const EMIT_WORDS: bool>(
    line: &str,
    start: usize,
    state: &State,
    emit: &mut impl FnMut(usize, usize, bool, bool),
) -> usize {
    let mut end = start;
    let mut tex_accent = false;
    let mut off = 0;
    while let Some(ch) = line[start + off..].chars().next() {
        if ch.is_alphabetic() || (ch == '\'' || ch == '\u{2019}' || ch == '-') && off > 0 {
            off += ch.len_utf8();
        } else if (ch == '\\' || ch == '{')
            && let Some((n, _)) = accent_or_braced_at(&line[start + off..])
        {
            off += n;
            tex_accent = true;
        } else {
            break;
        }
        end = start + off;
    }
    if end == start {
        return start + line[start..].chars().next().map_or(1, char::len_utf8);
    }
    if EMIT_WORDS {
        let word = line[start..end].trim_end_matches(['\'', '\u{2019}', '-']);
        if !word.is_empty() {
            let foreign = state.foreign.is_some() || state.foreign_braces > 0;
            emit(start, start + word.len(), foreign, tex_accent);
        }
    }
    end
}

#[derive(Clone, Copy)]
enum AccentVal {
    Str(&'static str),
    Combined(char, char),
}

fn push_accent(out: &mut String, val: AccentVal) {
    match val {
        AccentVal::Str(s) => out.push_str(s),
        AccentVal::Combined(base, comb) => {
            out.push(base);
            out.push(comb);
        }
    }
}

/// Matches a braced TeX accent `{\"U}`, `{\'e}`, `{\c{c}}`, `{\ss}` at the start of `s`.
fn braced_accent_at(s: &str) -> Option<(usize, AccentVal)> {
    let inner = s.strip_prefix('{')?;
    let (len, val) = accent_at(inner)?;
    if inner.as_bytes().get(len) == Some(&b'}') {
        Some((len + 2, val))
    } else {
        None
    }
}

fn accent_or_braced_at(s: &str) -> Option<(usize, AccentVal)> {
    if s.starts_with('\\') {
        accent_at(s)
    } else if s.starts_with('{') {
        braced_accent_at(s)
    } else {
        None
    }
}

/// Matches a TeX accent or special letter command at the start of `s` (`\"U`, `\"{u}`, `\'e`,
/// `\'{e}`, `\c{c}`, `\H{o}`, `\'\i`, `\"{\i}`, `\ss`, `\ss{}`, `\ae`, ...), returning
/// `(byte_len, normalized_value)`.
fn accent_at(s: &str) -> Option<(usize, AccentVal)> {
    let rest = s.strip_prefix('\\')?;
    let c = rest.chars().next()?;
    let after = &rest[c.len_utf8()..];

    // Special letter commands (`\ss`, `\ae`, `\oe`, `\aa`, `\o`, `\l` and uppercase variants).
    if c.is_ascii_alphabetic() {
        let cmd_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        let cmd = &rest[..cmd_len];
        let tail = &rest[cmd_len..];
        if let Some(lit) = special_letter(cmd) {
            let extra = if tail.starts_with("{}") { 2 } else { 0 };
            return Some((1 + cmd_len + extra, AccentVal::Str(lit)));
        }
    }

    // Symbol accents: `\"o`, `\"{o}`, `\"\i`, `\"{\i}`, etc.
    if "\"'^`~=.".contains(c) {
        if let Some(after_brace) = after.strip_prefix('{') {
            if let Some(rest_i) = after_brace.strip_prefix("\\i}") {
                let _ = rest_i;
                return Some((1 + c.len_utf8() + 4, compose_accent(c, 'i')));
            }
            let b = after_brace.as_bytes();
            if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b'}' {
                return Some((1 + c.len_utf8() + 3, compose_accent(c, b[0] as char)));
            }
            return None;
        }
        if let Some(after_i) = after.strip_prefix("\\i")
            && !after_i
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
        {
            return Some((1 + c.len_utf8() + 2, compose_accent(c, 'i')));
        }
        if let Some(&b) = after.as_bytes().first()
            && b.is_ascii_alphabetic()
        {
            return Some((1 + c.len_utf8() + 1, compose_accent(c, b as char)));
        }
        return None;
    }

    // Letter accents: `\c{c}`, `\H{o}`, `\v{s}`, `\u{g}`, `\k{a}`, `\r{a}`, `\d{t}`, `\b{o}`.
    if "cHvukrdb".contains(c)
        && let Some(after_brace) = after.strip_prefix('{')
    {
        if after_brace.starts_with("\\i}") {
            return Some((1 + c.len_utf8() + 4, compose_accent(c, 'i')));
        }
        let b = after_brace.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b'}' {
            return Some((1 + c.len_utf8() + 3, compose_accent(c, b[0] as char)));
        }
    }
    None
}

fn special_letter(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "ss" => "ß",
        "SS" => "ẞ",
        "ae" => "æ",
        "AE" => "Æ",
        "oe" => "œ",
        "OE" => "Œ",
        "aa" => "å",
        "AA" => "Å",
        "o" => "ø",
        "O" => "Ø",
        "l" => "ł",
        "L" => "Ł",
        _ => return None,
    })
}

fn compose_accent(accent: char, letter: char) -> AccentVal {
    let pre: Option<&'static str> = match (accent, letter) {
        // Diaeresis / umlaut `\"`
        ('"', 'a') => Some("ä"),
        ('"', 'e') => Some("ë"),
        ('"', 'i') => Some("ï"),
        ('"', 'o') => Some("ö"),
        ('"', 'u') => Some("ü"),
        ('"', 'y') => Some("ÿ"),
        ('"', 'A') => Some("Ä"),
        ('"', 'E') => Some("Ë"),
        ('"', 'I') => Some("Ï"),
        ('"', 'O') => Some("Ö"),
        ('"', 'U') => Some("Ü"),
        ('"', 'Y') => Some("Ÿ"),
        // Acute `\'`
        ('\'', 'a') => Some("á"),
        ('\'', 'c') => Some("ć"),
        ('\'', 'e') => Some("é"),
        ('\'', 'i') => Some("í"),
        ('\'', 'l') => Some("ĺ"),
        ('\'', 'n') => Some("ń"),
        ('\'', 'o') => Some("ó"),
        ('\'', 'r') => Some("ŕ"),
        ('\'', 's') => Some("ś"),
        ('\'', 'u') => Some("ú"),
        ('\'', 'y') => Some("ý"),
        ('\'', 'z') => Some("ź"),
        ('\'', 'A') => Some("Á"),
        ('\'', 'C') => Some("Ć"),
        ('\'', 'E') => Some("É"),
        ('\'', 'I') => Some("Í"),
        ('\'', 'L') => Some("Ĺ"),
        ('\'', 'N') => Some("Ń"),
        ('\'', 'O') => Some("Ó"),
        ('\'', 'R') => Some("Ŕ"),
        ('\'', 'S') => Some("Ś"),
        ('\'', 'U') => Some("Ú"),
        ('\'', 'Y') => Some("Ý"),
        ('\'', 'Z') => Some("Ź"),
        // Grave `` \` ``
        ('`', 'a') => Some("à"),
        ('`', 'e') => Some("è"),
        ('`', 'i') => Some("ì"),
        ('`', 'o') => Some("ò"),
        ('`', 'u') => Some("ù"),
        ('`', 'A') => Some("À"),
        ('`', 'E') => Some("È"),
        ('`', 'I') => Some("Ì"),
        ('`', 'O') => Some("Ò"),
        ('`', 'U') => Some("Ù"),
        // Circumflex `\^`
        ('^', 'a') => Some("â"),
        ('^', 'c') => Some("ĉ"),
        ('^', 'e') => Some("ê"),
        ('^', 'g') => Some("ĝ"),
        ('^', 'h') => Some("ĥ"),
        ('^', 'i') => Some("î"),
        ('^', 'j') => Some("ĵ"),
        ('^', 'o') => Some("ô"),
        ('^', 's') => Some("ŝ"),
        ('^', 'u') => Some("û"),
        ('^', 'w') => Some("ŵ"),
        ('^', 'y') => Some("ŷ"),
        ('^', 'A') => Some("Â"),
        ('^', 'C') => Some("Ĉ"),
        ('^', 'E') => Some("Ê"),
        ('^', 'G') => Some("Ĝ"),
        ('^', 'H') => Some("Ĥ"),
        ('^', 'I') => Some("Î"),
        ('^', 'J') => Some("Ĵ"),
        ('^', 'O') => Some("Ô"),
        ('^', 'S') => Some("Ŝ"),
        ('^', 'U') => Some("Û"),
        ('^', 'W') => Some("Ŵ"),
        ('^', 'Y') => Some("Ŷ"),
        // Tilde `\~`
        ('~', 'a') => Some("ã"),
        ('~', 'i') => Some("ĩ"),
        ('~', 'n') => Some("ñ"),
        ('~', 'o') => Some("õ"),
        ('~', 'u') => Some("ũ"),
        ('~', 'A') => Some("Ã"),
        ('~', 'I') => Some("Ĩ"),
        ('~', 'N') => Some("Ñ"),
        ('~', 'O') => Some("Õ"),
        ('~', 'U') => Some("Ũ"),
        // Macron `\=`
        ('=', 'a') => Some("ā"),
        ('=', 'e') => Some("ē"),
        ('=', 'i') => Some("ī"),
        ('=', 'o') => Some("ō"),
        ('=', 'u') => Some("ū"),
        ('=', 'A') => Some("Ā"),
        ('=', 'E') => Some("Ē"),
        ('=', 'I') => Some("Ī"),
        ('=', 'O') => Some("Ō"),
        ('=', 'U') => Some("Ū"),
        // Dot above `\.`
        ('.', 'c') => Some("ċ"),
        ('.', 'e') => Some("ė"),
        ('.', 'g') => Some("ġ"),
        ('.', 'z') => Some("ż"),
        ('.', 'C') => Some("Ċ"),
        ('.', 'E') => Some("Ė"),
        ('.', 'G') => Some("Ġ"),
        ('.', 'I') => Some("İ"),
        ('.', 'Z') => Some("Ż"),
        // Cedilla `\c{}`
        ('c', 'c') => Some("ç"),
        ('c', 'g') => Some("ģ"),
        ('c', 'k') => Some("ķ"),
        ('c', 'l') => Some("ļ"),
        ('c', 'n') => Some("ņ"),
        ('c', 'r') => Some("ŗ"),
        ('c', 's') => Some("ş"),
        ('c', 't') => Some("ţ"),
        ('c', 'C') => Some("Ç"),
        ('c', 'G') => Some("Ģ"),
        ('c', 'K') => Some("Ķ"),
        ('c', 'L') => Some("Ļ"),
        ('c', 'N') => Some("Ņ"),
        ('c', 'R') => Some("Ŗ"),
        ('c', 'S') => Some("Ş"),
        ('c', 'T') => Some("Ţ"),
        // Caron `\v{}`
        ('v', 'c') => Some("č"),
        ('v', 'd') => Some("ď"),
        ('v', 'e') => Some("ě"),
        ('v', 'l') => Some("ľ"),
        ('v', 'n') => Some("ň"),
        ('v', 'r') => Some("ř"),
        ('v', 's') => Some("š"),
        ('v', 't') => Some("ť"),
        ('v', 'z') => Some("ž"),
        ('v', 'C') => Some("Č"),
        ('v', 'D') => Some("Ď"),
        ('v', 'E') => Some("Ě"),
        ('v', 'L') => Some("Ľ"),
        ('v', 'N') => Some("Ň"),
        ('v', 'R') => Some("Ř"),
        ('v', 'S') => Some("Š"),
        ('v', 'T') => Some("Ť"),
        ('v', 'Z') => Some("Ž"),
        // Double acute `\H{}`
        ('H', 'o') => Some("ő"),
        ('H', 'u') => Some("ű"),
        ('H', 'O') => Some("Ő"),
        ('H', 'U') => Some("Ű"),
        // Breve `\u{}`
        ('u', 'a') => Some("ă"),
        ('u', 'e') => Some("ĕ"),
        ('u', 'g') => Some("ğ"),
        ('u', 'i') => Some("ĭ"),
        ('u', 'o') => Some("ŏ"),
        ('u', 'u') => Some("ŭ"),
        ('u', 'A') => Some("Ă"),
        ('u', 'E') => Some("Ĕ"),
        ('u', 'G') => Some("Ğ"),
        ('u', 'I') => Some("Ĭ"),
        ('u', 'O') => Some("Ŏ"),
        ('u', 'U') => Some("Ŭ"),
        // Ogonek `\k{}`
        ('k', 'a') => Some("ą"),
        ('k', 'e') => Some("ę"),
        ('k', 'i') => Some("į"),
        ('k', 'u') => Some("ų"),
        ('k', 'A') => Some("Ą"),
        ('k', 'E') => Some("Ę"),
        ('k', 'I') => Some("Į"),
        ('k', 'U') => Some("Ų"),
        // Ring above `\r{}`
        ('r', 'a') => Some("å"),
        ('r', 'u') => Some("ů"),
        ('r', 'A') => Some("Å"),
        ('r', 'U') => Some("Ů"),
        // Dot below `\d{}`
        ('d', 'a') => Some("ạ"),
        ('d', 'd') => Some("ḍ"),
        ('d', 'e') => Some("ẹ"),
        ('d', 'h') => Some("ḥ"),
        ('d', 'i') => Some("ị"),
        ('d', 'l') => Some("ḷ"),
        ('d', 'm') => Some("ṃ"),
        ('d', 'n') => Some("ṇ"),
        ('d', 'o') => Some("ọ"),
        ('d', 'r') => Some("ṛ"),
        ('d', 's') => Some("ṣ"),
        ('d', 't') => Some("ṭ"),
        ('d', 'u') => Some("ụ"),
        ('d', 'z') => Some("ẓ"),
        ('d', 'A') => Some("Ạ"),
        ('d', 'D') => Some("Ḍ"),
        ('d', 'E') => Some("Ẹ"),
        ('d', 'H') => Some("Ḥ"),
        ('d', 'I') => Some("Ị"),
        ('d', 'L') => Some("Ḷ"),
        ('d', 'M') => Some("Ṃ"),
        ('d', 'N') => Some("Ṇ"),
        ('d', 'O') => Some("Ọ"),
        ('d', 'R') => Some("Ṛ"),
        ('d', 'S') => Some("Ṣ"),
        ('d', 'T') => Some("Ṭ"),
        ('d', 'U') => Some("Ụ"),
        ('d', 'Z') => Some("Ẓ"),
        _ => None,
    };
    if let Some(s) = pre {
        return AccentVal::Str(s);
    }
    let comb = match accent {
        '"' => '\u{0308}',
        '\'' => '\u{0301}',
        '`' => '\u{0300}',
        '^' => '\u{0302}',
        '~' => '\u{0303}',
        '=' => '\u{0304}',
        '.' => '\u{0307}',
        'c' => '\u{0327}',
        'v' => '\u{030c}',
        'H' => '\u{030b}',
        'u' => '\u{0306}',
        'k' => '\u{0328}',
        'r' => '\u{030a}',
        'd' => '\u{0323}',
        'b' => '\u{0331}',
        _ => '\u{0301}',
    };
    AccentVal::Combined(letter, comb)
}

/// Finds the first occurrence of `needle` in `s` that is not escaped by an odd number of
/// immediately preceding backslashes (`\$` is skipped while `\\$` matches; `\\)` is skipped while
/// `\\\)` matches).
fn find_unescaped(s: &str, needle: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut off = 0;
    while let Some(rel) = s[off..].find(needle) {
        let pos = off + rel;
        let backslashes = bytes[..pos]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count();
        if backslashes % 2 == 0 {
            return Some(pos);
        }
        off = pos + 1;
    }
    None
}

fn skip_ws(s: &str, i: usize) -> usize {
    i + s[i..].len() - s[i..].trim_start().len()
}

/// `{...}` at byte `i`: `(contents, total_len_including_braces)`. Respects `\{`, `\}`, `\\`, and
/// stops at an unescaped `%` comment.
fn braced_at(s: &str, i: usize) -> Option<(&str, usize)> {
    let rest = s.get(i..)?.strip_prefix('{')?;
    let mut depth = 1usize;
    let mut chars = rest.char_indices();
    while let Some((p, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '%' => return None,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&rest[..p], p + 2));
                }
            }
            _ => {}
        }
    }
    None
}

/// `[...]` at byte `i`: total byte length including brackets. Balances nested `[...]` and `{...}`,
/// respects `\[`, `\]`, `\\`, and stops at an unescaped `%` comment.
fn bracketed_at(s: &str, i: usize) -> Option<usize> {
    let rest = s.get(i..)?.strip_prefix('[')?;
    let mut bracket_depth = 1usize;
    let mut brace_depth = 0usize;
    let mut chars = rest.char_indices();
    while let Some((p, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '%' => return None,
            '{' => brace_depth += 1,
            '}' => brace_depth = brace_depth.saturating_sub(1),
            '[' if brace_depth == 0 => bracket_depth += 1,
            ']' if brace_depth == 0 => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    return Some(p + 2);
                }
            }
            _ => {}
        }
    }
    None
}

/// `(...)` at byte `i`: total byte length including parentheses. Respects `\(`, `\)`, `\\`, and `%`.
fn paren_at(s: &str, i: usize) -> Option<usize> {
    let rest = s.get(i..)?.strip_prefix('(')?;
    let mut depth = 1usize;
    let mut chars = rest.char_indices();
    while let Some((p, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '%' => return None,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(p + 2);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(line: &str, state: &mut State) -> Vec<String> {
        words(line, state)
            .into_iter()
            .map(|(a, b)| line[a..b].to_string())
            .collect()
    }

    fn norm_own(line: &str, state: &mut State) -> Vec<(usize, usize, String)> {
        own_language_words_normalized(line, state)
            .into_iter()
            .map(|(a, b, t)| (a, b, t.into_owned()))
            .collect()
    }

    #[test]
    fn skips_commands_maths_keys_and_comments() {
        let mut s = State::default();
        assert_eq!(
            texts(
                r"We use \emph{robust} methods~\cite[p.~3]{knuth84} with $x^2$ \% only, see \cref{sec:a}. % not this",
                &mut s
            ),
            ["We", "use", "robust", "methods", "with", "only", "see"]
        );
        assert_eq!(
            texts(r"\section{Über die Größe} don't stop-words", &mut s),
            ["Über", "die", "Größe", "don't", "stop-words"]
        );
        assert_eq!(
            texts(
                r"\includegraphics[width=\linewidth]{figures/plot} Caption",
                &mut s
            ),
            ["Caption"]
        );
    }

    #[test]
    fn other_languages_count_but_are_not_spell_checked() {
        let mut s = State::default();
        let own = |line: &str, s: &mut State| -> Vec<String> {
            own_language_words(line, s)
                .into_iter()
                .map(|(a, b)| line[a..b].to_string())
                .collect()
        };
        let line = r"As \foreignlanguage{ngerman}{man sagt} here";
        assert_eq!(texts(line, &mut s), ["As", "man", "sagt", "here"]);
        assert_eq!(own(line, &mut s), ["As", "here"]);
        assert_eq!(
            own(
                r"\foreignlanguage[variant=swiss]{german}{Grüezi \emph{mitenand}}",
                &mut s
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            own(r"Text \begin{otherlanguage}{french} Bonjour", &mut s),
            ["Text"]
        );
        assert_eq!(
            texts(
                r"\begin{otherlanguage*}{french} Bonjour",
                &mut State::default()
            ),
            ["Bonjour"]
        );
        assert!(own("tout le monde", &mut s).is_empty());
        assert_eq!(own(r"au revoir \end{otherlanguage} back", &mut s), ["back"]);
        assert_eq!(own("home", &mut s), ["home"]);
    }

    #[test]
    fn multiline_foreignlanguage_tracks_brace_depth_across_lines() {
        let mut s = State::default();
        let own = |line: &str, s: &mut State| -> Vec<String> {
            own_language_words(line, s)
                .into_iter()
                .map(|(a, b)| line[a..b].to_string())
                .collect()
        };
        assert_eq!(
            own(r"Before \foreignlanguage{german}{Hallo Welt", &mut s),
            ["Before"]
        );
        assert!(s.foreign_braces > 0);
        assert!(own(r"noch \emph{mehr} Text und \{escaped\}", &mut s).is_empty());
        assert_eq!(own(r"Ende} after", &mut s), ["after"]);
        assert_eq!(s.foreign_braces, 0);
        assert_eq!(own("normal", &mut s), ["normal"]);
    }

    #[test]
    fn maths_and_verbatim_span_lines() {
        let mut s = State::default();
        assert_eq!(texts(r"Before \begin{equation}", &mut s), ["Before"]);
        assert!(texts(r"  E = mc^2 \text{energy}", &mut s).is_empty());
        assert_eq!(texts(r"\end{equation} after", &mut s), ["after"]);
        assert_eq!(texts(r"Then \[", &mut s), ["Then"]);
        assert!(texts(r"a + b", &mut s).is_empty());
        assert_eq!(texts(r"\] done", &mut s), ["done"]);
        assert!(texts(r"\begin{verbatim} code here", &mut s).is_empty());
        assert_eq!(texts(r"more code \end{verbatim} text", &mut s), ["text"]);
    }

    #[test]
    fn maths_wrapped_over_lines_stays_maths() {
        let mut s = State::default();
        assert_eq!(
            texts(r"where $x_{ij}$ sums over $k = 1,", &mut s),
            ["where", "sums", "over"]
        );
        assert!(texts(r"\ldots, n$ and the word xyzzy", &mut s).len() == 4);
        // A blank line ends the maths a missing $ left open.
        assert!(texts(r"a $b", &mut s) == ["a"]);
        texts("", &mut s);
        assert_eq!(texts("fresh text", &mut s), ["fresh", "text"]);
        let mut s = State::default();
        texts(r"see \(f(x) +", &mut s);
        assert_eq!(texts(r"y\) next", &mut s), ["next"]);
    }

    #[test]
    fn bug_063_percent_verbatim_url_comment_math_and_escaped_dollar() {
        // 1. `%` before `\end{verbatim}` must NOT prevent closing verbatim.
        let mut s = State::default();
        assert!(texts(r"\begin{verbatim}", &mut s).is_empty());
        assert_eq!(
            texts(r#"printf("%d"); \end{verbatim} visible % hidden"#, &mut s),
            ["visible"]
        );
        assert_eq!(texts("after", &mut s), ["after"]);

        // 2. `%` inside `\verb|...|` and `\href{url}{text}` must NOT swallow trailing prose.
        let mut s = State::default();
        assert_eq!(texts(r"\verb|50%| hello", &mut s), ["hello"]);
        assert_eq!(
            texts(r"\href{https://a.b/c%20d}{click here} more", &mut s),
            ["click", "here", "more"]
        );
        assert_eq!(
            texts(r"\url{https://a.b/c%20d} trailing", &mut s),
            ["trailing"]
        );

        // 3. A `% comment` line inside multi-line inline math must NOT reset `state.inline`.
        let mut s = State::default();
        assert_eq!(texts("Start $x +", &mut s), ["Start"]);
        assert!(texts("% a comment inside math", &mut s).is_empty());
        assert_eq!(texts("y$ end", &mut s), ["end"]);

        // 4. `\textcolor` and `\colorbox` skip the color arg and preserve their prose arg.
        let mut s = State::default();
        assert_eq!(
            texts(
                r"\textcolor{red}{important} and \textcolor[HTML]{FF0000}{vivid}",
                &mut s
            ),
            ["important", "and", "vivid"]
        );
        assert_eq!(
            texts(
                r"\colorbox{yellow}{note} and \fcolorbox{black}{white}{boxed}",
                &mut s
            ),
            ["note", "and", "boxed"]
        );

        // 5. Escaped `\$` inside math must NOT close `$...$`.
        let mut s = State::default();
        assert_eq!(
            texts(r"Price $\text{cost is \$5} + x$ total", &mut s),
            ["Price", "total"]
        );
        assert_eq!(texts(r"$\$5$ ok", &mut s), ["ok"]);
        // Double backslash `\\$` IS an unescaped `$` closing math.
        assert_eq!(texts(r"$x \\$ after", &mut s), ["after"]);
        // Escaped `\\)` is `\\` + `)`, NOT `\)`.
        assert_eq!(texts(r"\(a \\) b \) done", &mut s), ["done"]);
    }

    #[test]
    fn declarative_cmd_arg_spec_handles_siunitx_glossaries_tables_and_multicite() {
        let mut s = State::default();
        assert_eq!(
            texts(
                r"We measured \SI[per-mode=symbol]{9.81}{\meter\per\second\squared}, \qty{5}{\kilo\gram}, \num{1.23e4}, \unit{\kelvin}, and \ang{45} here.",
                &mut s
            ),
            ["We", "measured", "and", "here"]
        );
        assert_eq!(
            texts(
                r"Using \gls{api_key}, \Gls{cpu_core}, \glspl{gpu_node}, \acrshort{llm_id}, \ac{nn_arch}, and \newacronym{cpu}{CPU}{central processing unit}.",
                &mut s
            ),
            ["Using", "and", "central", "processing", "unit"]
        );
        assert_eq!(
            texts(
                r"\multicolumn{2}{c}{Summary} & \multirow{2}{*}{Rows} \lstset{basicstyle=\ttfamily} \doi{10.1000/xyz} \email{a@b.org} ok",
                &mut s
            ),
            ["Summary", "Rows", "ok"]
        );
        assert_eq!(
            texts(
                r"See \cites[p.~1]{knuth84}{lamport94}[p.~3]{turing50}, \parencites(See)(e.g.)[p.~2]{a}[ch.~1][p.~4]{b}, \textcites{c}{d}, \footcites{e}{f}, \autocites{g}{h} [Note].",
                &mut s
            ),
            ["See", "Note"]
        );
        // Escape-safe `braced_at` handles `\}` inside skipped arguments.
        assert_eq!(texts(r"\label{a\}b} visible", &mut s), ["visible"]);
    }

    #[test]
    fn word_initial_and_interior_tex_accents_normalize_with_exact_spans() {
        let mut s = State::default();
        let line =
            r#"\"Uber die Gr\"o\ss{}e an der \'Ecole de Schr\"odinger, Erd\H{o}s und {\"A}pfel"#;
        let got = norm_own(line, &mut s);
        let words_only: Vec<&str> = got.iter().map(|(_, _, t)| t.as_str()).collect();
        assert_eq!(
            words_only,
            [
                "Über",
                "die",
                "Größe",
                "an",
                "der",
                "École",
                "de",
                "Schrödinger",
                "Erdős",
                "und",
                "Äpfel",
            ]
        );
        // Byte spans map back to the exact original LaTeX slices.
        assert_eq!(&line[got[0].0..got[0].1], r#"\"Uber"#);
        assert_eq!(&line[got[2].0..got[2].1], r#"Gr\"o\ss{}e"#);
        assert_eq!(&line[got[5].0..got[5].1], r#"\'Ecole"#);
        assert_eq!(&line[got[7].0..got[7].1], r#"Schr\"odinger"#);
        assert_eq!(&line[got[10].0..got[10].1], r#"{\"A}pfel"#);

        // `normalize_tex_word` borrows plain words without allocating.
        assert!(matches!(
            normalize_tex_word("plain"),
            Cow::Borrowed("plain")
        ));
        assert_eq!(normalize_tex_word(r#"\"Uber"#), "Über");
        assert_eq!(normalize_tex_word(r#"\'Ecole"#), "École");
        assert_eq!(normalize_tex_word(r#"na\"{\i}ve"#), "naïve");
        assert_eq!(normalize_tex_word(r#"\c{C}a"#), "Ça");
    }

    #[test]
    fn advance_state_matches_full_scan_across_multiline_constructs() {
        let doc = [
            r"Intro $a +",
            r"% comment inside inline math",
            r"b + \$5$ done",
            r"\begin{verbatim}",
            r#"printf("%d"); % still verbatim"#,
            r"\end{verbatim} back",
            r"\begin{equation}",
            r"  % \end{equation}",
            r"  x = 1",
            r"\end{equation}",
            r"Start \foreignlanguage{german}{Hallo",
            r"  \emph{Welt} und \{braces\}",
            r"} english",
            r"\begin{otherlanguage}{french}",
            r"Bonjour",
            r"\end{otherlanguage} end",
            r"unclosed $math",
            r"",
            r"fresh paragraph",
        ];
        let mut s_adv = State::default();
        let mut s_words = State::default();
        let mut s_own = State::default();
        let mut s_norm = State::default();
        for line in doc {
            advance_state(line, &mut s_adv);
            let _ = words(line, &mut s_words);
            let _ = own_language_words(line, &mut s_own);
            let _ = own_language_words_normalized(line, &mut s_norm);
            assert_eq!(s_adv, s_words, "line={line:?}");
            assert_eq!(s_adv, s_own, "line={line:?}");
            assert_eq!(s_adv, s_norm, "line={line:?}");
        }
        assert_eq!(s_adv, State::default());
    }

    #[test]
    fn arguments_after_names_are_not_prose() {
        let mut s = State::default();
        assert_eq!(texts(r"\citep[see][p.~5]{knuth84} yes", &mut s), ["yes"]);
        assert_eq!(
            texts(
                r"\href{https://x.org}{the project} \hyperref[sec:intro]{Section}",
                &mut s
            ),
            ["the", "project", "Section"]
        );
        assert_eq!(texts(r"a \\[6pt] b", &mut s), ["a", "b"]);
    }

    /// Shared with the editor's spell checker.
    #[test]
    fn matches_shared_cases() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/prose/cases.json"
        );
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(!cases.is_empty());
        for c in cases {
            let mut s = State::default();
            let got: Vec<String> = c["tex"]
                .as_str()
                .unwrap()
                .split('\n')
                .flat_map(|line| texts(line, &mut s))
                .collect();
            let want: Vec<&str> = c["words"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| w.as_str().unwrap())
                .collect();
            assert_eq!(got, want, "{}", c["name"]);
        }
    }
}
