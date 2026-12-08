//! Turns a TeX `.log` file into a list of diagnostics with file, line,
//! a plain-language message and, where we know one, a hint for fixing it.
//!
//! Assumes the log was produced with `-file-line-error`, which is how
//! Lemmata always invokes latexmk. Logs without it still parse, but errors
//! fall back to the file stack for their location.

pub mod launcher;
pub mod packages;
mod rules;

use regex::Regex;
use rules::{Engine, Source};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Kind {
    MissingFile { name: String },
    UndefinedCitation { key: String },
    UndefinedReference { key: String },
    UndefinedControlSequence,
    BadBox,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "kebab-case")]
pub enum FixAction {
    SwitchEngine(String),
    EnableShellEscape,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub kind: Kind,
    /// Path as written in the log, relative to the project root when TeX printed it that way.
    pub file: Option<String>,
    pub line: Option<u32>,
    pub message: String,
    pub hint: Option<String>,
    /// How to fix it on this system, filled in by the build for missing files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<Fix>,
    /// True when this diagnostic is a follow-on cascade of an earlier primary error.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secondary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Fix {
    pub explanation: String,
    /// A shell command the user can run, if there is one.
    pub command: Option<String>,
    /// A LaTeX package the document should load (`\usepackage{…}`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// A 1-click project-level action that resolves the issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<FixAction>,
}

/// TeX hard-wraps log lines at this many bytes (`max_print_line`); some engines count characters.
const WRAP: usize = 79;

static FILE_LINE_ERROR: LazyLock<Regex> = LazyLock::new(|| {
    // Any extension, in any case: errors also come from .pgf, .tikz, .bbx or .TEX files.
    Regex::new(r"^(.+?\.[A-Za-z][A-Za-z0-9]{0,7}):(\d+): (.*)$").unwrap()
});
// "! message", or pdfTeX's own "!pdfTeX error: ..." with no space.
static BANG_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^!(?: (.*)|(pdfTeX error.*))$").unwrap());
static MISSING_CHAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Missing character: There is no (.+?) in font (.+?)!").unwrap());
static CONTEXT_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^l\.(\d+)").unwrap());
static CONTEXT_TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^l\.\d+ (.*)$").unwrap());
static LATEX_WARNING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
            r"^(?:(?:LaTeX(?: Font)?|Class \S+|Package \S+) Warning|pdfTeX warning(?: \(\w+\))?): (.*)$",
        )
        .unwrap()
});
static PACKAGE_CONT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\(\S+\)\s+(.*)$").unwrap());
static INPUT_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"on input line (\d+)\.?").unwrap());
static BAD_BOX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^((?:Over|Under)full \\[hv]box \([^)]*\)).*?(?:at lines? (\d+)(?:--\d+)?|has occurred while \\output is active)").unwrap()
});
static CITATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Citation [`']([^']+)' (?:on page \d+ )?undefined").unwrap());
static MULTIPLY_DEFINED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Label [`']([^']+)' multiply defined").unwrap());
static REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Reference [`']([^']+)' (?:on page \d+ )?undefined").unwrap());

/// Messages that only restate an earlier error.
const NOISE: &[&str] = &[
    "Emergency stop.",
    "==> Fatal error occurred, no output PDF file produced!",
    "Interruption.",
];

pub fn parse(log: &str) -> Vec<Diagnostic> {
    parse_with_inputs(log, None, None)
}

/// Parses a TeX `.log` file using optional `.fls` `INPUT` paths (to validate
/// pushed file stack entries) and optional build `outdir` (to prefer real
/// source files over generated `.aux`/`.bbl`/`.out` artifacts in `outdir`).
pub fn parse_with_inputs(
    log: &str,
    known_inputs: Option<&HashSet<String>>,
    outdir: Option<&str>,
) -> Vec<Diagnostic> {
    let lines = unwrap_lines(log);
    let mut out: Vec<Diagnostic> = Vec::new();
    let normalized_inputs: Option<HashSet<String>> =
        known_inputs.map(|set| set.iter().map(|p| normalize_path(p)).collect());
    let mut files = FileStack::new(normalized_inputs.as_ref());
    let engine = Engine::detect(&lines);
    let mut i = 0;
    // From an error or an over/underfull box to the blank line after it: what is printed there
    // is the document's text ("(2020" in a box excerpt), not file markers.
    let mut quoting = false;

    while i < lines.len() {
        let line = lines[i].as_str();
        // An error's context ("l.12 the text" and its second half below) is the document's
        // text: its parentheses don't open or close files.
        let context = CONTEXT_LINE.is_match(line)
            || i > 0 && CONTEXT_LINE.is_match(&lines[i - 1]) && line.starts_with(' ');
        let trimmed = line.trim_start();
        if trimmed.is_empty()
            || line.starts_with(')')
            || (!context
                && (trimmed.starts_with("(./")
                    || trimmed.starts_with("(.\\")
                    || trimmed.starts_with("(/")))
            || (line.starts_with('[') && line.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit()))
        {
            quoting = false;
        }

        if let Some(c) = FILE_LINE_ERROR.captures(line) {
            quoting = true;
            let msg = c[3].trim().to_string();
            if !NOISE.contains(&msg.as_str()) {
                out.push(error(
                    Some(c[1].to_string()),
                    c[2].parse().ok(),
                    &msg,
                    &lines[i + 1..],
                    &engine,
                ));
            }
            i += 1;
            continue;
        }

        if let Some(c) = BANG_ERROR.captures(line) {
            quoting = true;
            let msg = c
                .get(1)
                .or(c.get(2))
                .map_or("", |m| m.as_str())
                .trim()
                .to_string();
            if !NOISE.contains(&msg.as_str()) {
                // Without -file-line-error the line comes from the "l.<n>" context, which
                // TeX may print after a follow-up "file:line:" message.
                let line_no = lines[i + 1..]
                    .iter()
                    .take(20)
                    .take_while(|l| !l.starts_with("! "))
                    .find_map(|l| CONTEXT_LINE.captures(l).and_then(|c| c[1].parse().ok()));
                out.push(error(
                    files.top_source(outdir),
                    line_no,
                    &msg,
                    &lines[i + 1..],
                    &engine,
                ));
            }
            i += 1;
            continue;
        }

        if let Some(c) = LATEX_WARNING.captures(line) {
            // Warnings continue on following lines until a blank line; package
            // warnings prefix continuations with "(pkgname)".
            let mut text = c[1].trim().to_string();
            let mut j = i + 1;
            while j < lines.len() && !lines[j].trim().is_empty() {
                let next = lines[j].as_str();
                // File, page and error markers end a warning before a "(pkg) text" line is
                // taken for its continuation: a closed "(file)" line is not a package name.
                if starts_new_message(next)
                    || next.starts_with(')')
                    || (next.starts_with('[')
                        && next.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit()))
                    || next.trim_start().starts_with("(./")
                    || next.trim_start().starts_with("(.\\")
                    || next.trim_start().starts_with("(/")
                {
                    break;
                } else if let Some(pc) = PACKAGE_CONT.captures(next) {
                    text.push(' ');
                    text.push_str(pc[1].trim());
                } else if next.starts_with(' ') || !next.contains(':') && !next.starts_with('(') {
                    text.push(' ');
                    text.push_str(next.trim());
                } else {
                    break;
                }
                j += 1;
            }
            out.push(warning(files.top_source(outdir), text));
            i = j;
            continue;
        }

        if let Some(c) = MISSING_CHAR.captures(line) {
            out.push(warning(
                files.top_source(outdir),
                format!("There is no {} in font {}.", &c[1], &c[2]),
            ));
        }

        if let Some(c) = BAD_BOX.captures(line) {
            quoting = true;
            out.push(Diagnostic {
                severity: Severity::Info,
                kind: Kind::BadBox,
                file: files.top_source(outdir),
                line: c.get(2).and_then(|m| m.as_str().parse().ok()),
                message: c[1].to_string(),
                hint: None,
                fix: None,
                secondary: false,
            });
        }

        if !context && !quoting {
            files.scan(line);
        }
        i += 1;
    }

    // "! Emergency stop." is left out as noise, so a file with no \end{document} has no error yet.
    if !out.iter().any(|d| d.severity == Severity::Error)
        && let Some(l) = lines.iter().find(|l| l.starts_with("*** (job aborted"))
    {
        let msg = format!("TeX stopped: {}", l.trim_start_matches("*** "));
        let mut d = error(None, None, &msg, &[], &engine);
        d.hint
            .get_or_insert("The main file is probably missing \\end{document}.".into());
        out.push(d);
    }

    for d in &mut out {
        soften_shell_escape(d);
    }
    let mut out = dedupe(out);
    mark_cascades(&mut out);
    out
}

/// MiKTeX (and TeX Live's epstopdf) mention shell escape on documents that
/// merely load graphics. It only matters when an .eps image needs converting
/// or a package such as minted asks for it, so it isn't a problem to fix.
fn soften_shell_escape(d: &mut Diagnostic) {
    if d.message.contains("Shell escape feature is not enabled") {
        d.severity = Severity::Info;
        d.hint = Some(
            "Shell escape is off, which is the safe default. You only need it for packages that run programs (minted, svg) or to convert .eps images; turn it on in Project settings if a build asks for it."
                .into(),
        );
    }
}

/// What follows an error line in the log, up to the next error: the
/// continuation of the message, and TeX's view of the source line.
struct ErrorContext {
    /// Further lines of the message, joined.
    message_rest: String,
    /// The source line up to where TeX stopped, and what it hadn't read yet.
    before: String,
    after: String,
}

impl ErrorContext {
    fn of(after: &[String]) -> ErrorContext {
        let body: Vec<&str> = after
            .iter()
            .take(20)
            .take_while(|l| !l.starts_with("! ") && !FILE_LINE_ERROR.is_match(l))
            .map(String::as_str)
            .collect();
        // Package errors continue on indented or "(package)" lines until a blank one.
        let message_rest = body
            .iter()
            .take_while(|l| {
                !l.trim().is_empty() && (l.starts_with(' ') || PACKAGE_CONT.is_match(l))
            })
            .map(|l| {
                PACKAGE_CONT
                    .captures(l)
                    .map_or(l.trim(), |c| c.get(1).unwrap().as_str().trim())
            })
            .collect::<Vec<_>>()
            .join(" ");
        let at = body.iter().position(|l| CONTEXT_LINE.is_match(l));
        let before = at
            .and_then(|p| CONTEXT_TEXT.captures(body[p]))
            .map_or(String::new(), |c| c[1].to_string());
        let after = at
            .and_then(|p| body.get(p + 1))
            .filter(|l| l.starts_with(' '))
            .map_or(String::new(), |l| l.trim().to_string());
        ErrorContext {
            message_rest,
            before,
            after,
        }
    }
}

fn error(
    file: Option<String>,
    line: Option<u32>,
    message: &str,
    after: &[String],
    engine: &Engine,
) -> Diagnostic {
    // "LaTeX Error:" adds nothing next to the error badge in the UI.
    let message = message.strip_prefix("LaTeX Error: ").unwrap_or(message);
    let ctx = ErrorContext::of(after);
    let text = format!("{message} {}", ctx.message_rest)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let haystack = format!("{text}\n{}\n{}", ctx.before, ctx.after);
    let (kind, message, hint, fix) = match rules::explain(&haystack, engine, Source::Tex) {
        Some(e) => (e.kind, e.message, Some(e.hint), e.fix),
        None => (Kind::Other, text, None, None),
    };
    Diagnostic {
        severity: Severity::Error,
        kind,
        file,
        line,
        message,
        hint,
        fix,
        secondary: false,
    }
}

fn warning(file: Option<String>, text: String) -> Diagnostic {
    let line = INPUT_LINE.captures(&text).and_then(|c| c[1].parse().ok());
    let message = INPUT_LINE
        .replace(&text, "")
        .trim()
        .trim_end_matches('.')
        .to_string()
        + ".";
    let (kind, hint) = if let Some(c) = CITATION.captures(&text) {
        (
            Kind::UndefinedCitation { key: c[1].to_string() },
            Some("No entry with this key in your .bib files, or the bibliography hasn't been built yet.".into()),
        )
    } else if let Some(c) = REFERENCE.captures(&text) {
        (
            Kind::UndefinedReference {
                key: c[1].to_string(),
            },
            Some(
                "No \\label with this name. A label added just now resolves on the next build."
                    .into(),
            ),
        )
    } else if let Some(c) = MULTIPLY_DEFINED.captures(&text) {
        (
            Kind::Other,
            Some(format!(
                "Two \\label commands are both called \"{}\". Every label must be unique, or references may point to the wrong place.",
                &c[1]
            )),
        )
    } else if text.contains("may have changed") && text.contains("Rerun") {
        (
            Kind::Other,
            Some(
                "The numbering shifted during this build. Recompile once more to settle it.".into(),
            ),
        )
    } else {
        (Kind::Other, None)
    };
    Diagnostic {
        severity: Severity::Warning,
        kind,
        file,
        line,
        message,
        hint,
        fix: None,
        secondary: false,
    }
}

/// A line that begins an error, warning, box report or context: not the rest of a wrapped line.
fn starts_new_message(line: &str) -> bool {
    line.is_empty()
        || line.starts_with("! ")
        || line.starts_with("LaTeX ")
        || line.starts_with("Package ")
        || line.starts_with("Class ")
        || line.starts_with("Overfull ")
        || line.starts_with("Underfull ")
        || line.starts_with("No file ")
        // pdfTeX messages that are diagnostics of their own, not the rest of a wrapped line.
        || line.starts_with("Missing character:")
        || line.starts_with("pdfTeX warning")
        || CONTEXT_LINE.is_match(line)
        || FILE_LINE_ERROR.is_match(line)
}

/// Re-joins lines TeX wrapped at [`WRAP`] bytes/characters.
///
/// Multi-byte UTF-8 lines may wrap 1–3 bytes early (`76..=78` bytes) when a
/// UTF-8 codepoint would otherwise straddle byte 79. That heuristic is gated
/// on `raw.len() != raw.chars().count()` so plain ASCII lines only join at
/// exact [`WRAP`] bytes.
fn unwrap_lines(log: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut continuing = false;
    for raw in log.lines() {
        if continuing && !starts_new_message(raw) {
            out.last_mut().unwrap().push_str(raw);
        } else {
            out.push(raw.to_string());
        }
        let bytes = raw.len();
        let chars = raw.chars().count();
        continuing = !raw.is_empty()
            && (bytes == WRAP
                || chars == WRAP
                || (bytes != chars && (WRAP - 3..WRAP).contains(&bytes)));
    }
    out
}

fn normalize_path(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    if let Some(rest) = s.strip_prefix("//") {
        let mut collapsed = rest.to_string();
        while collapsed.contains("//") {
            collapsed = collapsed.replace("//", "/");
        }
        format!("//{collapsed}")
    } else {
        while s.contains("//") {
            s = s.replace("//", "/");
        }
        s
    }
}

fn is_tex_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".tex")
}

fn is_generated_artifact(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".aux", ".bbl", ".out", ".toc", ".lof", ".lot", ".nav", ".snm", ".vrb", ".idx", ".ind",
        ".glo", ".gls", ".acn", ".acr", ".bcf",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn is_in_outdir(path: &str, outdir: Option<&str>) -> bool {
    let Some(od) = outdir.map(normalize_path) else {
        return false;
    };
    let od = od.trim_end_matches('/');
    if od.is_empty() || od == "." {
        return false;
    }
    let norm = normalize_path(path);
    norm == od || norm.strip_prefix(od).is_some_and(|r| r.starts_with('/'))
}

fn has_source_ext(n: &str) -> bool {
    Path::new(n).extension().is_some_and(|e| {
        let low = e.to_string_lossy().to_ascii_lowercase();
        [
            "tex", "sty", "cls", "bbl", "ltx", "def", "cfg", "clo", "fd", "aux", "toc", "ldf",
        ]
        .contains(&low.as_str())
    })
}

fn looks_like_path_prefix(s: &str) -> bool {
    s.starts_with("./")
        || s.starts_with(".\\")
        || s.starts_with('/')
        || s.contains('/')
        || s.contains('\\')
        || (s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':')
}

/// Finds the end byte offset of the earliest known source extension in `haystack`
/// (case-insensitively) that is followed by whitespace or the end of `haystack`.
/// Requiring a trailing delimiter prevents dotted folder names like
/// `./my.tex.dir/chapter.tex` from truncating at `./my.tex`.
fn find_ext_end(haystack: &str) -> Option<usize> {
    const EXTS: &[&str] = &[
        ".tex", ".sty", ".cls", ".bbl", ".ltx", ".def", ".cfg", ".clo", ".fd", ".aux", ".toc",
        ".ldf",
    ];
    let lower = haystack.to_ascii_lowercase();
    let mut best: Option<usize> = None;
    for ext in EXTS {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(ext) {
            let end = search_from + rel + ext.len();
            let at_boundary =
                end == haystack.len() || haystack[end..].starts_with(|c: char| c.is_whitespace());
            if at_boundary {
                best = Some(best.map_or(end, |prev| prev.min(end)));
                break;
            }
            search_from = search_from + rel + 1;
        }
    }
    best
}

/// Finds the shortest prefix of `haystack` ending at whitespace or EOL whose
/// normalized path is listed in `known`.
fn find_known_input_end(haystack: &str, known: &HashSet<String>) -> Option<usize> {
    let mut idx = 0;
    for (i, ch) in haystack.char_indices() {
        if ch.is_whitespace() {
            if i > idx && known.contains(&normalize_path(&haystack[..i])) {
                return Some(i);
            }
            idx = i + ch.len_utf8();
        }
    }
    if !haystack.is_empty() && known.contains(&normalize_path(haystack)) {
        return Some(haystack.len());
    }
    None
}

/// Tracks which file TeX is reading from the `(./file.tex ... )` markers.
#[derive(Default)]
struct FileStack<'a> {
    stack: Vec<Option<String>>,
    known_inputs: Option<&'a HashSet<String>>,
}

impl<'a> FileStack<'a> {
    fn new(known_inputs: Option<&'a HashSet<String>>) -> Self {
        Self {
            stack: Vec::new(),
            known_inputs,
        }
    }

    #[cfg(test)]
    fn top(&self) -> Option<String> {
        self.stack.iter().rev().find_map(|f| f.clone())
    }

    /// Topmost open source file, preferring real source files over `.aux`/`.bbl`/`.out`
    /// artifacts and skipping files inside `outdir`.
    fn top_source(&self, outdir: Option<&str>) -> Option<String> {
        self.stack
            .iter()
            .rev()
            .filter_map(|f| f.as_deref())
            .find(|p| !is_in_outdir(p, outdir) && !is_generated_artifact(p))
            .map(str::to_string)
            .or_else(|| {
                self.stack
                    .iter()
                    .rev()
                    .filter_map(|f| f.as_deref())
                    .find(|p| !is_in_outdir(p, outdir))
                    .map(str::to_string)
            })
    }

    fn scan(&mut self, line: &str) {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'<' => {
                    // Skip `<...>` font/image spans (e.g. `<plot (v2).pdf>`, `<./fig (1).png>`)
                    // so parentheses inside figure/font names do not corrupt the stack.
                    if let Some(close) = line[i + 1..].find('>') {
                        i += 1 + close + 1;
                    } else {
                        i += 1;
                    }
                }
                b'(' => {
                    let rest = &line[i + 1..];
                    // Strip optional quotes TeX wraps around paths with spaces (`("./my file.tex"`).
                    let (quoted, rest_unq, mut end) = if let Some(after_q) = rest.strip_prefix('"')
                        && let Some(close_q) = after_q.find('"')
                    {
                        (true, after_q, close_q)
                    } else {
                        let e = rest
                            .find(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<'))
                            .unwrap_or(rest.len());
                        (false, rest, e)
                    };
                    if !quoted {
                        let upto = rest_unq.find(['(', ')', '<']).unwrap_or(rest_unq.len());
                        if let Some(known) = self.known_inputs {
                            if !known.contains(&normalize_path(&rest_unq[..end]))
                                && let Some(n) = find_known_input_end(&rest_unq[..upto], known)
                            {
                                end = n;
                            }
                        } else if looks_like_path_prefix(&rest_unq[..end])
                            && !has_source_ext(&rest_unq[..end])
                            && let Some(n) = find_ext_end(&rest_unq[..upto])
                        {
                            end = n;
                        }
                    }
                    let name = &rest_unq[..end];
                    let entry = if let Some(known) = self.known_inputs {
                        (!name.is_empty() && known.contains(&normalize_path(name)))
                            .then(|| name.to_string())
                    } else {
                        let is_path = name.contains('.')
                            && (looks_like_path_prefix(name) || is_tex_path(name));
                        is_path.then(|| name.to_string())
                    };
                    self.stack.push(entry);
                    i += 1 + usize::from(quoted) + end + usize::from(quoted);
                }
                b')' => {
                    // Never pop the root `.tex` file off the bottom of the stack on stray `)`.
                    let is_only_root_tex = matches!(self.stack.last(), Some(Some(p)) if is_tex_path(p))
                        && self.stack.iter().filter(|e| e.is_some()).count() == 1;
                    if !is_only_root_tex {
                        self.stack.pop();
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
    }
}

static BIBER_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(ERROR|WARN) - (.*)$").unwrap());
static BIBER_SYNTAX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"BibTeX subsystem:\s+(?:.*[/\\])?([^/\\]+?(?i:\.bib))_\w+\.utf8, line (\d+), (.*)$")
        .unwrap()
});
static BIBER_ENTRY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"didn't find a database entry for '([^']+)'").unwrap());
static BIBTEX_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^Warning--I didn't find a database entry for "([^"]+)""#).unwrap()
});
static BIBTEX_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-{2,3}line (\d+) of file (\S+)").unwrap());

fn bib_diag(
    severity: Severity,
    kind: Kind,
    file: Option<String>,
    line: Option<u32>,
    message: String,
    hint: &str,
) -> Diagnostic {
    Diagnostic {
        severity,
        kind,
        file,
        line,
        message,
        hint: Some(hint.into()),
        fix: None,
        secondary: false,
    }
}

fn blg_rule_diag(e: rules::Explained) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        kind: e.kind,
        file: None,
        line: None,
        message: e.message,
        hint: Some(e.hint),
        fix: e.fix,
        secondary: false,
    }
}

/// Problems the bibliography tool reported in its `.blg` log (biber or
/// BibTeX): a missing .bib file, a syntax error in an entry, a cited key
/// that isn't in the database.
pub fn parse_blg(blg: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let lines: Vec<&str> = blg.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if let Some(c) = BIBER_LINE.captures(line) {
            let (level, msg) = (&c[1], c[2].trim());
            let severity = if level == "ERROR" {
                Severity::Error
            } else {
                Severity::Warning
            };
            if let Some(m) = BIBER_SYNTAX.captures(msg) {
                out.push(bib_diag(
                    Severity::Error,
                    Kind::Other,
                    Some(m[1].to_string()),
                    m[2].parse().ok(),
                    format!("Bibliography entry could not be read: {}", m[3].trim()),
                    "Check that braces and quotes are balanced and that fields are separated by commas.",
                ));
            } else if let Some(m) = BIBER_ENTRY.captures(msg) {
                out.push(bib_diag(
                    severity,
                    Kind::UndefinedCitation {
                        key: m[1].to_string(),
                    },
                    None,
                    None,
                    format!("Citation '{}' is not in your bibliography.", &m[1]),
                    "No entry with this key in your .bib files. Check the key's spelling.",
                ));
            } else if let Some(e) = rules::explain(msg, &Engine::UNKNOWN, Source::Blg) {
                out.push(blg_rule_diag(e));
            } else if severity == Severity::Error {
                out.push(bib_diag(
                    severity,
                    Kind::Other,
                    None,
                    None,
                    msg.to_string(),
                    "Reported by biber.",
                ));
            }
        } else if let Some(c) = BIBTEX_ENTRY.captures(line) {
            out.push(bib_diag(
                Severity::Warning,
                Kind::UndefinedCitation {
                    key: c[1].to_string(),
                },
                None,
                None,
                format!("Citation '{}' is not in your bibliography.", &c[1]),
                "No entry with this key in your .bib files. Check the key's spelling.",
            ));
        } else if let Some(e) = rules::explain(line, &Engine::UNKNOWN, Source::Blg) {
            out.push(blg_rule_diag(e));
        } else if let Some(c) = BIBTEX_LINE
            .captures(line)
            // "---line 4 of file main.aux" only locates a problem in the .aux file, already reported.
            .filter(|c| !c[2].ends_with(".aux"))
        {
            // The complaint is on the previous line: "I was expecting a `,' or a `}'".
            let what = lines
                .get(i.wrapping_sub(1))
                .map(|l| l.trim())
                .unwrap_or("syntax error");
            // BibTeX marks its warnings ("Warning--empty journal in x") with two dashes, errors with three.
            let (severity, message, hint) = match what.strip_prefix("Warning--") {
                Some(w) => (Severity::Warning, format!("{w}."), "Reported by BibTeX."),
                None => (
                    Severity::Error,
                    format!("Bibliography entry could not be read: {what}."),
                    "Check that braces and quotes are balanced and that fields are separated by commas.",
                ),
            };
            out.push(bib_diag(
                severity,
                Kind::Other,
                Some(c[2].to_string()),
                c[1].parse().ok(),
                message,
                hint,
            ));
        }
    }
    dedupe(out)
}

fn dedupe(mut diags: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut seen = HashSet::new();
    diags.retain(|d| seen.insert(d.clone()));
    diags
}

fn is_fatal_stop(message: &str) -> bool {
    message.contains("Emergency stop")
        || message.contains("Fatal error occurred")
        || message.contains("no output PDF file produced")
        || message.contains("Interruption.")
        || message.contains("job aborted")
}

fn is_minted_error(d: &Diagnostic) -> bool {
    d.message.starts_with("minted ")
        || d.message.contains("Package minted Error")
        || d.message.contains("_minted")
        || matches!(&d.kind, Kind::MissingFile { name } if name.contains("_minted"))
}

fn is_missing_aux(d: &Diagnostic) -> bool {
    matches!(&d.kind, Kind::MissingFile { name } if name.to_ascii_lowercase().ends_with(".aux"))
        || (d.message.to_ascii_lowercase().contains(".aux")
            && (d.message.contains("could not be read")
                || d.message.contains("can't find file")
                || d.message.contains("not found")))
}

fn is_missing_begin_document(d: &Diagnostic) -> bool {
    d.message.contains("starts before \\begin{document}")
        || d.message.contains("Missing \\begin{document}")
}

fn is_fatal_root(d: &Diagnostic) -> bool {
    if is_missing_begin_document(d) {
        return true;
    }
    if d.fix
        .as_ref()
        .is_some_and(|f| matches!(f.action, Some(FixAction::SwitchEngine(_))))
    {
        return true;
    }
    if let Kind::MissingFile { name } = &d.kind {
        let low = name.to_ascii_lowercase();
        return [
            ".sty",
            ".cls",
            ".code.tex",
            ".def",
            ".ldf",
            ".fd",
            ".cfg",
            ".tfm",
        ]
        .iter()
        .any(|ext| low.ends_with(ext));
    }
    false
}

/// Marks follow-on cascade errors (such as `Emergency stop`, `Fatal error occurred`,
/// follow-up `minted` errors, post-error `.aux` failures, same-line follow-ups,
/// repeated identical errors, and tight error bursts) with `secondary = true`.
///
/// Warnings and informational diagnostics are never marked secondary.
/// This function is idempotent and is called automatically at the end of
/// [`parse_with_inputs`].
pub fn mark_cascades(diags: &mut [Diagnostic]) {
    let mut seen_primary_error = false;
    let mut seen_minted_error = false;
    let mut seen_fatal_root = false;
    let mut seen_file_lines: HashSet<(Option<String>, u32)> = HashSet::new();
    let mut msg_history: HashMap<(Option<String>, String), (usize, Option<u32>)> = HashMap::new();
    let mut file_burst: HashMap<Option<String>, (u32, usize)> = HashMap::new();

    for d in diags.iter_mut() {
        if d.severity != Severity::Error {
            continue;
        }

        let mut secondary = d.secondary;

        if !secondary && seen_primary_error && is_fatal_stop(&d.message) {
            secondary = true;
        }
        if !secondary && seen_minted_error && is_minted_error(d) {
            secondary = true;
        }
        if !secondary && seen_primary_error && is_missing_aux(d) {
            secondary = true;
        }
        if !secondary
            && let Some(line) = d.line
            && seen_file_lines.contains(&(d.file.clone(), line))
        {
            secondary = true;
        }

        let msg_key = (d.file.clone(), d.message.clone());
        let (prev_count, prev_line) = msg_history.get(&msg_key).copied().unwrap_or((0, None));
        if !secondary && prev_count >= 1 {
            let near_prev = match (prev_line, d.line) {
                (Some(a), Some(b)) => b.abs_diff(a) <= 5,
                _ => false,
            };
            if seen_fatal_root || prev_count >= 2 || near_prev {
                secondary = true;
            }
        }

        if let Some(line) = d.line {
            let entry = file_burst.entry(d.file.clone()).or_insert((line, 0));
            if entry.1 > 0 && line >= entry.0 && line - entry.0 <= 3 {
                entry.0 = line;
                entry.1 += 1;
                if !secondary && entry.1 >= 3 {
                    secondary = true;
                }
            } else {
                *entry = (line, 1);
            }
            seen_file_lines.insert((d.file.clone(), line));
        }

        msg_history.insert(msg_key, (prev_count + 1, d.line.or(prev_line)));

        d.secondary = secondary;
        if !secondary {
            seen_primary_error = true;
            if is_minted_error(d) {
                seen_minted_error = true;
            }
            if is_fatal_root(d) {
                seen_fatal_root = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_shell_escape_remark_is_information_not_a_problem() {
        let log = "Package epstopdf-base Warning: Shell escape feature is not enabled.\n\nmain.tex:3: Shell escape feature is not enabled.\n";
        let d = parse(log);
        assert!(!d.is_empty());
        assert!(d.iter().all(|x| x.severity == Severity::Info), "{d:?}");
        assert!(d[0].hint.as_deref().unwrap().contains("Project settings"));
    }

    use super::*;

    const UNDEFINED: &str =
        include_str!("../../../tests/fixtures/logs/undefined-control-sequence.log");
    const MISSING: &str = include_str!("../../../tests/fixtures/logs/missing-package.log");
    const WARNINGS: &str = include_str!("../../../tests/fixtures/logs/warnings.log");

    #[test]
    fn pdftex_errors_font_and_missing_character_warnings_are_reported() {
        let d = parse(
            "!pdfTeX error: pdflatex (file fig.pdf): PDF inclusion: bad\n\nLaTeX Font Warning: Font shape `OT1/cmr/bx/sc' undefined.\n\npdfTeX warning (ext4): destination with the same identifier has been already used, duplicate ignored\n\nMissing character: There is no \u{2713} (U+2713) in font cmr10!\n",
        );
        let has = |sev, text: &str| {
            d.iter()
                .any(|x| x.severity == sev && x.message.contains(text))
        };
        assert!(has(Severity::Error, "PDF inclusion"), "{d:?}");
        assert!(has(Severity::Warning, "Font shape"), "{d:?}");
        assert!(has(Severity::Warning, "duplicate ignored"), "{d:?}");
        assert!(has(Severity::Warning, "U+2713) in font cmr10"), "{d:?}");
    }

    #[test]
    fn parentheses_in_a_box_excerpt_do_not_unbalance_the_file_stack() {
        let log = "(./main.tex (./chapters/a.tex\nOverfull \\hbox (3.0pt too wide) in paragraph at lines 5--6\n[]\\OT1/cmr/m/n/10 see Smith (2020\n\n)\n! Undefined control sequence.\nl.9 \\foo\n\n";
        let e = parse(log)
            .into_iter()
            .find(|d| d.severity == Severity::Error)
            .unwrap();
        assert_eq!(e.file.as_deref(), Some("./main.tex"));
    }

    #[test]
    fn an_error_at_the_wrap_width_and_a_warning_before_an_error_keep_their_own_lines() {
        let long = format!(
            "./chapters/{}.tex:14: Undefined control sequence.",
            "a".repeat(32)
        );
        assert_eq!(long.len(), WRAP);
        let d = parse(&format!("{long}\nl.14 \\mathbb\n"));
        assert_eq!(d[0].line, Some(14));
        let d = parse(
            "LaTeX Warning: Label `a' multiply defined.\n! Undefined control sequence.\nl.4 \\foo\n",
        );
        assert!(
            d.iter()
                .any(|x| x.severity == Severity::Error && x.line == Some(4)),
            "{d:?}"
        );
    }

    #[test]
    fn bibtex_warnings_with_two_dashes_are_located() {
        let d = parse_blg("Warning--empty journal in smith2020\n--line 12 of file refs.bib\n");
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!((d[0].severity, d[0].line), (Severity::Warning, Some(12)));
        assert_eq!(d[0].file.as_deref(), Some("refs.bib"));
    }

    #[test]
    fn a_job_abort_without_any_error_is_explained() {
        let d =
            parse("! Emergency stop.\n<*> main.tex\n\n*** (job aborted, no legal \\end found)\n");
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].severity, Severity::Error);
        assert!(d[0].message.contains("no legal"));
    }

    #[test]
    fn file_names_with_spaces_are_whole() {
        let mut f = FileStack::default();
        f.scan("(./chapters/my chapter.tex");
        assert_eq!(f.top().as_deref(), Some("./chapters/my chapter.tex"));
        f.scan(")(./main.tex (/usr/share/texmf/tex/latex/base/size10.clo)");
        assert_eq!(f.top().as_deref(), Some("./main.tex"));
    }

    #[test]
    fn undefined_control_sequence_has_location() {
        let d = parse(UNDEFINED);
        let e = d.iter().find(|d| d.severity == Severity::Error).unwrap();
        assert_eq!(e.kind, Kind::UndefinedControlSequence);
        assert_eq!(e.file.as_deref(), Some("./chapters/method.tex"));
        assert_eq!(e.line, Some(12));
        assert!(e.hint.is_some());
    }

    #[test]
    fn missing_package_is_recognised() {
        let d = parse(MISSING);
        let e = d.iter().find(|d| d.severity == Severity::Error).unwrap();
        assert_eq!(
            e.kind,
            Kind::MissingFile {
                name: "pgfplots.sty".into()
            }
        );
        assert_eq!(e.line, Some(3));
        // "Emergency stop" must not appear as a second error.
        assert_eq!(
            d.iter().filter(|d| d.severity == Severity::Error).count(),
            1
        );
    }

    #[test]
    fn real_texlive_2026_missing_package() {
        // TeX Live prints missing files as "! LaTeX Error" even with -file-line-error,
        // and the line comes from the "l.<n>" context after the help text.
        let d = parse(include_str!(
            "../../../tests/fixtures/logs/missing-package-texlive2026.log"
        ));
        let errors: Vec<_> = d.iter().filter(|d| d.severity == Severity::Error).collect();
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert_eq!(
            errors[0].kind,
            Kind::MissingFile {
                name: "lemmata-does-not-exist.sty".into()
            }
        );
        assert_eq!(errors[0].file.as_deref(), Some("./main.tex"));
        assert_eq!(errors[0].line, Some(4));
    }

    #[test]
    fn warnings_carry_keys_lines_and_files() {
        let d = parse(WARNINGS);
        let cite = d
            .iter()
            .find(|d| matches!(d.kind, Kind::UndefinedCitation { .. }))
            .unwrap();
        assert_eq!(
            cite.kind,
            Kind::UndefinedCitation {
                key: "schulman2017".into()
            }
        );
        assert_eq!(cite.line, Some(16));
        assert_eq!(cite.file.as_deref(), Some("./chapters/method.tex"));

        let r = d
            .iter()
            .find(|d| matches!(d.kind, Kind::UndefinedReference { .. }))
            .unwrap();
        assert_eq!(
            r.kind,
            Kind::UndefinedReference {
                key: "fig:grid".into()
            }
        );

        let pkg = d
            .iter()
            .find(|d| d.message.contains("hyperref") || d.message.contains("Token not allowed"))
            .unwrap();
        assert!(
            pkg.message.contains("removing"),
            "continuation lines joined: {}",
            pkg.message
        );

        let bad = d.iter().find(|d| d.kind == Kind::BadBox).unwrap();
        assert_eq!(bad.line, Some(20));
        assert_eq!(bad.severity, Severity::Info);
    }

    #[test]
    fn lines_wrapped_at_79_bytes_are_joined() {
        // pdfTeX counts the bytes of "ü", so this line is 79 bytes but 78 characters.
        let long = format!("ü{}\nrest", "x".repeat(WRAP - 2));
        assert_eq!(unwrap_lines(&long).len(), 1);
    }

    #[test]
    fn errors_in_any_kind_of_file_are_found() {
        for file in ["./fig/plot.pgf", "./fig/a.tikz", "./my.bbx", "./Main.TEX"] {
            let log = format!("{file}:7: Undefined control sequence.\nl.7 \\foo\n");
            let d = parse(&log);
            assert_eq!(d[0].file.as_deref(), Some(file), "{d:?}");
            assert_eq!(d[0].line, Some(7));
        }
    }

    #[test]
    fn parentheses_in_an_error_s_context_are_not_files() {
        let log = "(./main.tex\n! Undefined control sequence.\nl.3 see (a) and (b\n                  ) and c)\n! Missing $ inserted.\nl.5 x\n";
        let d = parse(log);
        assert_eq!(d.len(), 2, "{d:?}");
        assert!(
            d.iter().all(|d| d.file.as_deref() == Some("./main.tex")),
            "{d:?}"
        );
    }

    #[test]
    fn wrapped_lines_are_joined() {
        let long = format!("{}\nrest", "x".repeat(WRAP));
        assert_eq!(
            unwrap_lines(&long),
            vec![format!("{}rest", "x".repeat(WRAP))]
        );
    }

    #[test]
    fn a_full_wrap_line_before_a_pdftex_message_is_not_joined() {
        // Exactly WRAP bytes looks wrapped, but "Missing character:" starts its own message.
        let log = format!(
            "{}\nMissing character: There is no x in font y!\n",
            "x".repeat(WRAP)
        );
        assert_eq!(unwrap_lines(&log).len(), 2);
    }

    #[test]
    fn a_closed_file_marker_ends_a_warning_instead_of_continuing_it() {
        let log = "Package hyperref Warning: something odd\n(./chapter.tex) not warning text\n\n";
        let d = parse(log);
        let w = d.iter().find(|d| d.severity == Severity::Warning).unwrap();
        assert!(!w.message.contains("not warning text"), "{:?}", w.message);
    }

    #[test]
    fn undefined_command_suggests_its_package() {
        let log = "./main.tex:12: Undefined control sequence.\nl.12 Let $x \\in \\mathbb\n                {R}$ be a number.\n";
        let d = parse(log);
        assert_eq!(d.len(), 1);
        let fix = d[0].fix.as_ref().unwrap();
        assert_eq!(fix.package.as_deref(), Some("amssymb"));
        assert!(fix.explanation.contains("\\mathbb"));
    }

    #[test]
    fn unknown_command_has_no_package() {
        let log = "./main.tex:3: Undefined control sequence.\nl.3 \\frobnicate\n";
        assert!(parse(log)[0].fix.is_none());
    }

    #[test]
    fn undefined_environment_suggests_its_package() {
        let log = "./main.tex:5: LaTeX Error: Environment align undefined.\n\nSee the LaTeX manual.\nl.5 \\begin{align}\n";
        let d = parse(log);
        assert_eq!(
            d[0].fix.as_ref().unwrap().package.as_deref(),
            Some("amsmath")
        );
    }

    #[test]
    fn multiply_defined_label_is_explained() {
        let d = parse("LaTeX Warning: Label `eq:a' multiply defined.\n\n");
        assert!(d[0].hint.as_deref().unwrap().contains("eq:a"));
    }

    #[test]
    fn biber_log_problems() {
        let blg = "[12] Utils.pm:1> INFO - Looking for bibtex format file 'refs.bib'\n\
[20] bibtex.pm:2> ERROR - BibTeX subsystem: /tmp/par-x/cache/refs.bib_Ab12.utf8, line 14, syntax error: at line 14, expected a field name\n\
[21] Biber.pm:3> WARN - I didn't find a database entry for 'smith2020' (section 0)\n\
[22] Biber.pm:4> ERROR - Cannot find 'missing.bib'!\n";
        let d = parse_blg(blg);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].file.as_deref(), Some("refs.bib"));
        assert_eq!(d[0].line, Some(14));
        assert_eq!(
            d[1].kind,
            Kind::UndefinedCitation {
                key: "smith2020".into()
            }
        );
        assert_eq!(
            d[2].kind,
            Kind::MissingFile {
                name: "missing.bib".into()
            }
        );
    }

    #[test]
    fn bibtex_log_problems() {
        let blg = "I was expecting a `,' or a `}'\n---line 7 of file refs.bib\nWarning--I didn't find a database entry for \"jones1999\"\nI couldn't open database file nope.bib\n";
        let d = parse_blg(blg);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].line, Some(7));
        assert_eq!(d[0].file.as_deref(), Some("refs.bib"));
        assert_eq!(
            d[1].kind,
            Kind::UndefinedCitation {
                key: "jones1999".into()
            }
        );
        assert_eq!(
            d[2].kind,
            Kind::MissingFile {
                name: "nope.bib".into()
            }
        );
    }

    // Error explanations, one test per rule, on logs from real TeX Live runs.

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!("../../../tests/fixtures/logs/", $name))
        };
    }

    /// The first error in `log` whose message contains `needle`.
    fn error_like(log: &str, needle: &str) -> Diagnostic {
        let d = parse(log);
        d.iter()
            .find(|d| d.severity == Severity::Error && d.message.contains(needle))
            .unwrap_or_else(|| panic!("no error containing {needle:?} in {d:#?}"))
            .clone()
    }

    fn hint(d: &Diagnostic) -> &str {
        d.hint.as_deref().expect("hint")
    }

    fn at_main(d: &Diagnostic, line: u32) {
        assert_eq!(d.file.as_deref(), Some("./main.tex"), "{d:?}");
        assert_eq!(d.line, Some(line), "{d:?}");
    }

    #[test]
    fn unicode_character_in_pdflatex_suggests_the_command_and_package() {
        let d = error_like(fixture!("unicode-character.log"), "character ✓");
        at_main(&d, 3);
        assert!(hint(&d).contains("\\checkmark"), "{d:?}");
        assert!(!hint(&d).contains("inputenc"));
        assert_eq!(d.fix.unwrap().package.as_deref(), Some("amssymb"));
    }

    #[test]
    fn unknown_unicode_character_suggests_another_engine() {
        let log = fixture!("unicode-character.log").replace("✓ (U+2713)", "★ (U+2605)");
        let d = error_like(&log, "character ★");
        assert!(hint(&d).contains("XeLaTeX or LuaLaTeX"), "{d:?}");
        assert!(d.fix.is_none());
    }

    #[test]
    fn unicode_character_with_an_old_latex_suggests_inputenc() {
        let log = fixture!("unicode-character.log")
            .replace("LaTeX2e <2025-11-01>", "LaTeX2e <2017-04-15>");
        let d = error_like(&log, "character ✓");
        assert!(hint(&d).contains("\\usepackage[utf8]{inputenc}"), "{d:?}");
    }

    #[test]
    fn unicode_character_in_xelatex_points_at_the_font() {
        let log = fixture!("unicode-character.log").replace("This is pdfTeX", "This is XeTeX");
        let d = error_like(&log, "character ✓");
        assert!(hint(&d).contains("\\setmainfont"), "{d:?}");
        assert!(!hint(&d).contains("inputenc"));
    }

    #[test]
    fn missing_number() {
        let d = error_like(fixture!("missing-number.log"), "number or length");
        at_main(&d, 3);
        assert!(hint(&d).contains("empty or misspelled"));
        let unit = error_like(fixture!("missing-number.log"), "missing its unit");
        assert!(hint(&unit).contains("2cm"));
    }

    #[test]
    fn misplaced_alignment_tab() {
        let d = error_like(fixture!("misplaced-tab.log"), "& was used outside a table");
        at_main(&d, 3);
        assert!(hint(&d).contains("\\&"));
    }

    #[test]
    fn extra_alignment_tab() {
        let d = error_like(fixture!("extra-tab.log"), "more cells");
        at_main(&d, 4);
        assert!(hint(&d).contains("column specification"));
    }

    #[test]
    fn option_clash_names_the_package() {
        let d = error_like(fixture!("option-clash.log"), "inputenc");
        at_main(&d, 5);
        assert!(d.message.contains("loaded twice"));
        assert!(hint(&d).contains("\\PassOptionsToPackage{...}{inputenc}"));
    }

    #[test]
    fn fontspec_font_not_found() {
        let d = error_like(
            fixture!("fontspec-font-missing.log"),
            "Nonexistent Font XYZ",
        );
        at_main(&d, 4);
        assert!(d.message.contains("is not installed"), "{}", d.message);
        assert!(hint(&d).contains("installed on this computer"));
    }

    #[test]
    fn xetex_font_not_loadable() {
        let d = parse(fixture!("fontspec-font-missing.log"));
        let e = d
            .iter()
            .find(|d| d.message.contains("could not be found"))
            .unwrap();
        assert!(e.message.contains("Nonexistent Font XYZ"));
        assert!(hint(e).contains("XeLaTeX and LuaLaTeX"));
    }

    #[test]
    fn tfm_font_not_found() {
        let d = error_like(fixture!("font-not-loadable.log"), "nonexistentfont");
        at_main(&d, 4);
        assert!(d.message.contains("could not be found"));
        assert!(hint(&d).contains("fontspec"));
    }

    #[test]
    fn fontspec_in_pdflatex_asks_for_another_engine() {
        let d = error_like(fixture!("fontspec-needs-xetex.log"), "fontspec needs");
        assert_eq!(d.line, Some(101));
        assert!(hint(&d).contains("XeLaTeX or LuaLaTeX"));
    }

    #[test]
    fn minted_shell_escape_off_in_version_2() {
        let d = error_like(
            fixture!("minted-shell-escape.log"),
            "minted needs shell escape",
        );
        at_main(&d, 3);
        assert!(hint(&d).contains("shell escape in Project settings"));
    }

    #[test]
    fn minted_shell_escape_off_in_version_3() {
        let d = error_like(
            fixture!("minted-executable-disabled.log"),
            "can't run its highlighter",
        );
        at_main(&d, 6);
        assert!(hint(&d).contains("shell escape in Project settings"));
    }

    #[test]
    fn minted_helper_not_on_path() {
        let d = error_like(fixture!("minted-executable-missing.log"), "latexminted");
        at_main(&d, 6);
        assert!(hint(&d).contains("PATH"));
    }

    #[test]
    fn pygmentize_missing() {
        let d = error_like(fixture!("minted-pygmentize.log"), "pygmentize");
        at_main(&d, 3);
        let fix = d.fix.unwrap();
        assert_eq!(fix.command.as_deref(), Some("pip install Pygments"));
    }

    #[test]
    fn minted_follow_up_errors_point_back_to_the_first() {
        let d = error_like(fixture!("minted-pygmentize.log"), "no highlighted code");
        assert!(hint(&d).contains("first minted error"));
    }

    #[test]
    fn underscore_outside_math() {
        let d = error_like(
            fixture!("missing-dollar-underscore.log"),
            "_ was used outside",
        );
        at_main(&d, 3);
        assert!(hint(&d).contains("\\_"));
    }

    #[test]
    fn math_command_outside_math() {
        let d = error_like(fixture!("missing-dollar.log"), "\\alpha");
        at_main(&d, 3);
        assert!(hint(&d).contains("$\\alpha$"), "{}", hint(&d));
    }

    #[test]
    fn paragraph_ended_before_argument_was_complete() {
        let d = error_like(fixture!("paragraph-ended.log"), "blank line");
        at_main(&d, 5);
        assert!(hint(&d).contains("missing its }"));
    }

    #[test]
    fn too_many_closing_braces() {
        let d = error_like(fixture!("too-many-braces.log"), "without a matching {");
        at_main(&d, 3);
        assert!(hint(&d).contains("closing brace"));
    }

    #[test]
    fn extra_brace_or_forgotten_dollar() {
        let d = error_like(fixture!("extra-brace.log"), "} closes something");
        at_main(&d, 3);
        assert!(hint(&d).contains("every $"));
    }

    #[test]
    fn begin_ended_by_another_end() {
        let d = error_like(fixture!("environment-mismatch.log"), "\\begin{itemize}");
        at_main(&d, 5);
        assert!(d.message.contains("\\end{enumerate}"));
        assert!(hint(&d).contains("\\end{itemize}"));
    }

    #[test]
    fn undefined_environment_from_a_real_log_suggests_amsmath() {
        let d = error_like(
            fixture!("environment-undefined.log"),
            "no environment called align",
        );
        at_main(&d, 3);
        assert_eq!(d.fix.unwrap().package.as_deref(), Some("amsmath"));
    }

    #[test]
    fn undefined_command_is_named() {
        let d = parse(UNDEFINED);
        let e = d.iter().find(|d| d.severity == Severity::Error).unwrap();
        assert!(e.message.contains("\\maximise"), "{}", e.message);
        assert!(hint(e).contains("\\maximise"));
        assert!(e.fix.is_none());
    }

    #[test]
    fn dimension_too_large() {
        let d = error_like(fixture!("dimension-too-large.log"), "bigger than TeX");
        at_main(&d, 3);
        assert!(hint(&d).contains("\\hspace"));
    }

    #[test]
    fn capacity_exceeded_blames_recursion() {
        let d = error_like(fixture!("capacity-exceeded.log"), "ran out of room");
        at_main(&d, 4);
        assert!(d.message.contains("input stack size"));
        assert!(hint(&d).contains("calls itself"));
    }

    #[test]
    fn floats_lost() {
        let d = error_like(fixture!("floats-lost.log"), "was lost");
        at_main(&d, 4);
        assert!(hint(&d).contains("footnote"));
    }

    #[test]
    fn too_many_unprocessed_floats() {
        let d = error_like(fixture!("too-many-floats.log"), "waiting for a place");
        assert!(hint(&d).contains("\\clearpage"));
    }

    #[test]
    fn preamble_only_command_is_named() {
        let d = error_like(fixture!("preamble-only.log"), "only works before");
        at_main(&d, 3);
        assert!(d.message.contains("\\usepackage"));
        assert!(hint(&d).contains("preamble"));
    }

    #[test]
    fn missing_begin_document() {
        let d = error_like(fixture!("missing-begin-document.log"), "starts before");
        at_main(&d, 2);
        assert!(hint(&d).contains("\\begin{document}"));
        let aux = error_like(fixture!("missing-begin-document.log"), "main.aux");
        assert!(hint(&aux).contains("first error"));
    }

    #[test]
    fn float_in_a_box() {
        let d = error_like(fixture!("not-outer-par-mode.log"), "can't float");
        at_main(&d, 3);
        assert!(hint(&d).contains("\\fbox"));
    }

    #[test]
    fn illegal_parameter_number() {
        let d = error_like(fixture!("illegal-parameter.log"), "\\foo");
        at_main(&d, 3);
        assert!(hint(&d).contains("##1"));
    }

    #[test]
    fn biber_cannot_find_the_bib_file() {
        let d = parse_blg(fixture!("biber-missing-bib.blg"));
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(
            d[0].kind,
            Kind::MissingFile {
                name: "nope.bib".into()
            }
        );
        assert!(d[0].message.contains("'nope.bib' was not found"));
        assert!(hint(&d[0]).contains("addbibresource"));
    }

    #[test]
    fn bibtex_cannot_open_the_database() {
        // "---line 4 of file main.aux" only repeats the same problem.
        let d = parse_blg(fixture!("bibtex-missing-bib.blg"));
        assert_eq!(d.len(), 2, "{d:?}");
        assert!(matches!(d[1].kind, Kind::UndefinedCitation { .. }));
        assert_eq!(
            d[0].kind,
            Kind::MissingFile {
                name: "nope.bib".into()
            }
        );
        assert!(hint(&d[0]).contains("\\bibliography"));
    }

    #[test]
    fn package_errors_join_their_continuation_lines() {
        let log = "./main.tex:4: Package foo Error: \n(foo)                Something broke\n(foo)                badly.\n\nl.4 x\n";
        let d = parse(log);
        assert_eq!(d[0].message, "Package foo Error: Something broke badly.");
        assert_eq!(d[0].line, Some(4));
    }

    #[test]
    fn unwrap_lines_gates_early_utf8_wrap_on_multibyte_presence() {
        // Multi-byte UTF-8 lines at 76, 77, and 78 bytes are treated as wrapped.
        for target_bytes in [76usize, 77, 78] {
            let line1 = format!("ü{}", "a".repeat(target_bytes - 2));
            assert_eq!(line1.len(), target_bytes);
            assert_ne!(line1.len(), line1.chars().count());
            let joined = unwrap_lines(&format!("{line1}\nrest"));
            assert_eq!(joined, vec![format!("{line1}rest")], "bytes={target_bytes}");
        }

        // Plain ASCII lines at 76, 77, and 78 bytes must NOT be joined.
        for target_bytes in [76usize, 77, 78] {
            let line1 = "a".repeat(target_bytes);
            assert_eq!(line1.len(), target_bytes);
            assert_eq!(line1.len(), line1.chars().count());
            let kept = unwrap_lines(&format!("{line1}\nrest"));
            assert_eq!(
                kept,
                vec![line1, "rest".to_string()],
                "bytes={target_bytes}"
            );
        }

        // Plain ASCII line at exact WRAP (79) bytes still joins.
        let exact = "a".repeat(WRAP);
        assert_eq!(
            unwrap_lines(&format!("{exact}\nrest")),
            vec![format!("{exact}rest")]
        );

        // Multi-byte UTF-8 line at 77 bytes still does NOT swallow a new message line.
        let utf8_77 = format!("ü{}", "a".repeat(75));
        assert_eq!(
            unwrap_lines(&format!("{utf8_77}\n! Undefined control sequence.")),
            vec![utf8_77, "! Undefined control sequence.".to_string()]
        );
    }

    #[test]
    fn file_stack_skips_angle_bracket_image_and_font_spans() {
        let mut f = FileStack::default();
        f.scan(
            "(./main.tex (./chapters/intro.tex [1 <./figs/plot (v2).pdf, id=1> <./fig (1).png>]",
        );
        assert_eq!(f.top().as_deref(), Some("./chapters/intro.tex"));
        // Even an unbalanced paren inside `<...>` must not corrupt the stack.
        f.scan("<plot (unclosed.pdf> <<./nested (v3).pdf>>");
        assert_eq!(f.top().as_deref(), Some("./chapters/intro.tex"));
        f.scan(")");
        assert_eq!(f.top().as_deref(), Some("./main.tex"));
    }

    #[test]
    fn file_stack_never_pops_root_tex_file() {
        let mut f = FileStack::default();
        f.scan("This is pdfTeX (TeX Live 2026) (preloaded format=pdflatex)");
        assert_eq!(f.top(), None);
        f.scan("(./main.tex");
        assert_eq!(f.top().as_deref(), Some("./main.tex"));
        // Stray closing parens cannot pop the root `.tex` file.
        f.scan(")))");
        assert_eq!(f.top().as_deref(), Some("./main.tex"));
        // Inner files still pop back to the root `.tex` file.
        f.scan("(./chapters/ch1.tex");
        assert_eq!(f.top().as_deref(), Some("./chapters/ch1.tex"));
        f.scan("))");
        assert_eq!(f.top().as_deref(), Some("./main.tex"));
    }

    #[test]
    fn file_stack_validates_against_fls_known_inputs_and_prefers_source() {
        let inputs: HashSet<String> = [
            "main.tex".to_string(),
            "chapters\\ch1.tex".to_string(),
            ".lemmata/build/main.aux".to_string(),
            ".lemmata/build/main.bbl".to_string(),
            "build-notes/ch2.tex".to_string(),
        ]
        .into_iter()
        .collect();

        // Fake `(./not-a-real-file.tex` is ignored when `known_inputs` is provided,
        // and warnings while reading `.lemmata/build/main.bbl` attribute to `./chapters/ch1.tex`.
        let log = "(./main.tex (./chapters/ch1.tex (./not-in-fls.tex) (./.lemmata/build/main.bbl\n\
LaTeX Warning: Citation `smith2020' on page 1 undefined on input line 9.\n\
) ) (./build-notes/ch2.tex\n\
LaTeX Warning: Reference `sec:x' on page 2 undefined on input line 4.\n\
)\n";
        let diags = parse_with_inputs(log, Some(&inputs), Some(".lemmata/build"));
        let cite = diags
            .iter()
            .find(|d| matches!(d.kind, Kind::UndefinedCitation { .. }))
            .unwrap();
        assert_eq!(
            cite.file.as_deref(),
            Some("./chapters/ch1.tex"),
            "{diags:?}"
        );

        let r = diags
            .iter()
            .find(|d| matches!(d.kind, Kind::UndefinedReference { .. }))
            .unwrap();
        assert_eq!(
            r.file.as_deref(),
            Some("./build-notes/ch2.tex"),
            "{diags:?}"
        );

        // Outdir prefix boundary: `outdir = "build"` must NOT skip `build-notes/ch2.tex`.
        let mut fs = FileStack::default();
        fs.scan("(./main.tex (./build-notes/ch2.tex");
        assert_eq!(
            fs.top_source(Some("build")).as_deref(),
            Some("./build-notes/ch2.tex")
        );
        fs.scan("(./build/main.out");
        assert_eq!(
            fs.top_source(Some("build")).as_deref(),
            Some("./build-notes/ch2.tex")
        );
    }

    #[test]
    fn quoting_clears_on_file_and_page_transitions_after_bad_box() {
        // Without a blank line after an Overfull \hbox excerpt, `)(./chapters/ch2.tex`
        // must clear `quoting` so ch1 closes and ch2 opens.
        let log = "(./main.tex (./chapters/ch1.tex\n\
Overfull \\hbox (3.0pt too wide) in paragraph at lines 5--6\n\
[]\\OT1/cmr/m/n/10 see Smith (2020\n\
)(./chapters/ch2.tex\n\
! Undefined control sequence.\n\
l.12 \\boom\n";
        let e = parse(log)
            .into_iter()
            .find(|d| d.severity == Severity::Error)
            .unwrap();
        assert_eq!(e.file.as_deref(), Some("./chapters/ch2.tex"));

        // Page shipout `[1]` after a box excerpt also clears `quoting`.
        let log2 = "(./main.tex (./chapters/ch1.tex\n\
Overfull \\hbox (2.0pt too wide) in paragraph at lines 1--2\n\
[]\\OT1/cmr/m/n/10 text (unclosed\n\
[1] ) (./chapters/ch3.tex\n\
! Undefined control sequence.\n\
l.4 \\oops\n";
        let e2 = parse(log2)
            .into_iter()
            .find(|d| d.severity == Severity::Error)
            .unwrap();
        assert_eq!(e2.file.as_deref(), Some("./chapters/ch3.tex"));
    }

    #[test]
    fn dotted_folder_names_and_biber_spaces_are_not_truncated() {
        // BUG-147: dotted folder names containing `.tex` must not truncate at `./my.tex`.
        let mut f = FileStack::default();
        f.scan("(./my.tex.dir/chapter.tex");
        assert_eq!(f.top().as_deref(), Some("./my.tex.dir/chapter.tex"));
        f.scan(" (./my.tex.dir/my chapter.tex");
        assert_eq!(f.top().as_deref(), Some("./my.tex.dir/my chapter.tex"));
        f.scan(")(./my.tex.dir/my chapter.TEX");
        assert_eq!(f.top().as_deref(), Some("./my.tex.dir/my chapter.TEX"));
        f.scan(")");
        assert_eq!(f.top().as_deref(), Some("./my.tex.dir/chapter.tex"));

        // BUG-147: Biber syntax errors with spaces & dotted folders preserve full `.bib` filename.
        let blg = "\
[20] bibtex.pm:2> ERROR - BibTeX subsystem: /tmp/par-x/my.bib.dir/my refs.bib_Ab12.utf8, line 14, syntax error: expected a field name\n\
[21] bibtex.pm:3> ERROR - BibTeX subsystem: C:\\Users\\My Name\\Temp\\other refs.bib_Cd34.utf8, line 22, syntax error: missing comma\n";
        let d = parse_blg(blg);
        assert_eq!(d.len(), 2, "{d:?}");
        assert_eq!(d[0].file.as_deref(), Some("my refs.bib"));
        assert_eq!(d[0].line, Some(14));
        assert_eq!(d[1].file.as_deref(), Some("other refs.bib"));
        assert_eq!(d[1].line, Some(22));
    }

    #[test]
    fn missing_file_kinds_cover_tex_support_extensions_and_tfm() {
        for file in [
            "foo.sty",
            "bar.cls",
            "tikzlibraryfoo.code.tex",
            "pdftex.def",
            "french.ldf",
            "t1lmr.fd",
            "color.cfg",
            "plainnat.bst",
            "ec-qtmr.tfm",
        ] {
            let log = format!("./main.tex:5: I can't find file `{file}'.\nl.5 \\input{{{file}}}\n");
            let d = parse(&log);
            assert_eq!(
                d[0].kind,
                Kind::MissingFile {
                    name: file.to_string()
                },
                "file={file} diag={d:?}"
            );
        }

        // `main.aux` must NOT become `Kind::MissingFile`.
        let aux_log = "./main.tex:3: I can't find file `main.aux'.\nl.3 \\end{document}\n";
        assert_eq!(parse(aux_log)[0].kind, Kind::Other);

        // TFM font metric errors emit `Kind::MissingFile { name: "<font>.tfm" }`.
        let tfm = error_like(fixture!("font-not-loadable.log"), "nonexistentfont");
        assert_eq!(
            tfm.kind,
            Kind::MissingFile {
                name: "nonexistentfont.tfm".into()
            }
        );

        let sized_tfm = parse(
            "./main.tex:4: Font T1/ptm/m/n/10=ec-qtmr at 10.0pt not loadable: Metric (TFM) file not found.\nl.4 x\n",
        );
        assert_eq!(
            sized_tfm[0].kind,
            Kind::MissingFile {
                name: "ec-qtmr.tfm".into()
            }
        );

        // BibTeX missing `.bst` style file emits `Kind::MissingFile`.
        let bst = parse_blg("I couldn't open style file plainnat.bst\n");
        assert_eq!(
            bst[0].kind,
            Kind::MissingFile {
                name: "plainnat.bst".into()
            }
        );
    }

    #[test]
    fn fix_actions_populated_for_engine_switch_and_shell_escape() {
        let fontspec = error_like(fixture!("fontspec-needs-xetex.log"), "fontspec needs");
        assert_eq!(
            fontspec.fix.as_ref().and_then(|f| f.action.as_ref()),
            Some(&FixAction::SwitchEngine("xelatex".into()))
        );

        let minted2 = error_like(
            fixture!("minted-shell-escape.log"),
            "minted needs shell escape",
        );
        assert_eq!(
            minted2.fix.as_ref().and_then(|f| f.action.as_ref()),
            Some(&FixAction::EnableShellEscape)
        );

        let minted3 = error_like(
            fixture!("minted-executable-disabled.log"),
            "can't run its highlighter",
        );
        assert_eq!(
            minted3.fix.as_ref().and_then(|f| f.action.as_ref()),
            Some(&FixAction::EnableShellEscape)
        );

        let luacode =
            parse("./main.tex:2: Package luacode Error: This package requires LuaTeX.\nl.2 x\n");
        assert_eq!(
            luacode[0].fix.as_ref().and_then(|f| f.action.as_ref()),
            Some(&FixAction::SwitchEngine("lualatex".into()))
        );
    }

    #[test]
    fn mark_cascades_collapses_followup_and_burst_errors() {
        // Real fixture: `missing-begin-document.log` marks `.aux` error secondary.
        let mbd = parse(fixture!("missing-begin-document.log"));
        let mbd_errors: Vec<_> = mbd
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert_eq!(mbd_errors.len(), 2, "{mbd_errors:#?}");
        assert!(!mbd_errors[0].secondary);
        assert!(mbd_errors[1].secondary);

        // Real fixture: `minted-shell-escape.log` keeps only the shell-escape root error primary.
        let mse = parse(fixture!("minted-shell-escape.log"));
        let primary: Vec<_> = mse
            .iter()
            .filter(|d| d.severity == Severity::Error && !d.secondary)
            .collect();
        let secondary: Vec<_> = mse
            .iter()
            .filter(|d| d.severity == Severity::Error && d.secondary)
            .collect();
        assert_eq!(primary.len(), 1, "{primary:#?}");
        assert!(primary[0].message.contains("shell escape"));
        assert!(!secondary.is_empty(), "{mse:#?}");

        // Direct `mark_cascades` call: Emergency stop, Fatal error, repeated errors after missing
        // `.sty`, burst errors, and warnings staying non-secondary.
        let make = |sev: Severity, kind: Kind, line: Option<u32>, msg: &str| Diagnostic {
            severity: sev,
            kind,
            file: Some("./main.tex".into()),
            line,
            message: msg.into(),
            hint: None,
            fix: None,
            secondary: false,
        };
        let mut diags = vec![
            make(
                Severity::Error,
                Kind::MissingFile {
                    name: "foo.sty".into(),
                },
                Some(2),
                "The package file foo.sty was not found.",
            ),
            make(
                Severity::Error,
                Kind::UndefinedControlSequence,
                Some(10),
                "LaTeX doesn't know the command \\foo.",
            ),
            make(
                Severity::Error,
                Kind::UndefinedControlSequence,
                Some(40),
                "LaTeX doesn't know the command \\foo.",
            ),
            make(Severity::Error, Kind::Other, Some(50), "Emergency stop."),
            make(
                Severity::Error,
                Kind::Other,
                Some(51),
                "==> Fatal error occurred, no output PDF file produced!",
            ),
            make(
                Severity::Warning,
                Kind::Other,
                Some(52),
                "LaTeX Warning: something.",
            ),
        ];
        mark_cascades(&mut diags);
        assert!(!diags[0].secondary);
        assert!(!diags[1].secondary);
        assert!(
            diags[2].secondary,
            "repeated identical error after missing sty"
        );
        assert!(diags[3].secondary, "Emergency stop");
        assert!(diags[4].secondary, "Fatal error occurred");
        assert!(!diags[5].secondary, "warnings are never marked secondary");

        // Idempotency check.
        let snapshot = diags.clone();
        mark_cascades(&mut diags);
        assert_eq!(diags, snapshot);

        // Tight burst of distinct errors on consecutive lines collapses 3rd+, while a distant
        // error starts a new primary cluster.
        let mut burst = vec![
            make(Severity::Error, Kind::Other, Some(10), "Error A"),
            make(Severity::Error, Kind::Other, Some(11), "Error B"),
            make(Severity::Error, Kind::Other, Some(12), "Error C"),
            make(Severity::Error, Kind::Other, Some(13), "Error D"),
            make(Severity::Error, Kind::Other, Some(60), "Error E"),
        ];
        mark_cascades(&mut burst);
        assert!(!burst[0].secondary);
        assert!(!burst[1].secondary);
        assert!(burst[2].secondary);
        assert!(burst[3].secondary);
        assert!(!burst[4].secondary);
    }
}
