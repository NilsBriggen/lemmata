//! Labels and citation keys across the project: where they are defined, where
//! they are used, and renaming one everywhere. This works without texlab, so
//! "go to label" and "rename" are there even when the language server isn't.

use super::{CodeScanner, Entry, Project, tree_with_trust};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// `\label{x}` and the `\ref`-family that points at it.
    Label,
    /// A `@article{key,` entry and the `\cite`-family that points at it.
    Cite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Def,
    Use,
}

/// One mention of a label or citation key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Occurrence {
    pub kind: Kind,
    pub role: Role,
    pub name: String,
    pub file: String,
    /// 1-based.
    pub line: u32,
    /// Where the name starts in the line, in characters.
    pub col: u32,
    /// The whole line, trimmed, for previews.
    pub text: String,
    #[serde(skip)]
    pub byte_start: usize,
    #[serde(skip)]
    pub byte_end: usize,
}

static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\label\s*\{([^{}]*)\}").unwrap());
static REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\\([a-zA-Z]*ref(?:range)?)\*?(?:\[[^\]]*\])?\s*\{([^{}]*)\}").unwrap()
});
/// `\hyperref[label]{text}`: the label is in the brackets.
static HYPERREF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\hyperref\s*\[([^\]]*)\]").unwrap());
static CITE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\\([a-zA-Z]*[Cc]ite[a-zA-Z]*)\*?(?:\s*\([^()]*\)){0,2}(?:\s*\[[^\]]*\]){0,2}\s*\{([^{}]*)\}",
    ).unwrap()
});
static BIB_ENTRY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*@([A-Za-z]+)\s*[{(]\s*([^,\s{}()]+)\s*,").unwrap());

/// True when the `\` at `backslash_pos` starts a real LaTeX command (an odd number of consecutive
/// backslashes ending at `backslash_pos`), so `\\label{x}` after a line break is ignored (`BUG-143`).
fn is_real_command(line: &str, backslash_pos: usize) -> bool {
    let preceding = line.as_bytes()[..backslash_pos]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count();
    preceding % 2 == 0
}

/// Non-citation macros whose name contains `cite` (`BUG-143`).
fn is_non_cite_macro(name: &str) -> bool {
    matches!(
        name,
        "citecolor"
            | "citebordercolor"
            | "citesetup"
            | "citestyle"
            | "setcitestyle"
            | "citetext"
            | "citepunct"
            | "citemid"
            | "citeleft"
            | "citeright"
            | "citeform"
    ) || name.starts_with("Declare")
}

fn files_with(entries: &[Entry], ext: &str, out: &mut Vec<String>) {
    for e in entries {
        if e.is_dir {
            files_with(&e.children, ext, out);
        } else if e.path.ends_with(ext) {
            out.push(e.path.clone());
        }
    }
}

/// Names inside one braced argument starting at byte `at`, split at commas (`\cref{a,b}`).
/// A group with a paragraph break is a runaway argument, not a list of names.
fn names_in(at: usize, group: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let segments: Vec<&str> = group.split('\n').collect();
    if segments.len() > 2
        && segments[1..segments.len() - 1]
            .iter()
            .any(|l| l.trim().is_empty())
    {
        return out;
    }
    let mut at = at;
    for part in group.split(',') {
        let lead = part.len() - part.trim_start().len();
        let name = part.trim();
        if !name.is_empty() && !name.contains(['\\', '\n']) {
            let start = at + lead;
            out.push((name.to_string(), start, start + name.len()));
        }
        at += part.len() + 1;
    }
    out
}

/// Further `[opt]{names}` groups right after byte `at`, as in `\parencites[a]{x}[b]{y}` and
/// `\crefrange{a}{b}`; at most `max` of them.
fn more_groups(code: &str, mut at: usize, max: usize) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    while out.len() < max {
        let mut rest = code[at..].trim_start();
        for _ in 0..2 {
            match rest
                .strip_prefix('[')
                .and_then(|r| Some(&r[r.find(']')? + 1..]))
            {
                Some(r) => rest = r.trim_start(),
                None => break,
            }
        }
        let Some(body) = rest.strip_prefix('{') else {
            break;
        };
        let Some(end) = body
            .find(['{', '}'])
            .filter(|&e| body[e..].starts_with('}'))
        else {
            break;
        };
        let start = code.len() - body.len();
        out.push((start, &body[..end]));
        at = start + end + 1;
    }
    out
}

/// Every label, reference, citation key and citation in one file's text.
pub fn scan_text(file: &str, text: &str, is_bib: bool) -> Vec<Occurrence> {
    let lines: Vec<&str> = text.lines().collect();
    let make = |kind, role, name: String, i: usize, start: usize, end: usize| {
        let raw = lines[i];
        Occurrence {
            kind,
            role,
            name,
            file: file.to_string(),
            line: i as u32 + 1,
            col: raw[..start].chars().count() as u32,
            text: raw.trim().chars().take(120).collect(),
            byte_start: start,
            byte_end: end,
        }
    };
    let mut out = Vec::new();
    if is_bib {
        for (i, raw) in lines.iter().enumerate() {
            if let Some(caps) = BIB_ENTRY.captures(raw)
                && let (Some(kind), Some(g)) = (caps.get(1), caps.get(2))
                && !matches!(
                    kind.as_str().to_ascii_lowercase().as_str(),
                    "comment" | "preamble" | "string"
                )
            {
                out.push(make(
                    Kind::Cite,
                    Role::Def,
                    g.as_str().to_string(),
                    i,
                    g.start(),
                    g.end(),
                ));
            }
        }
        return out;
    }
    // Scan the whole file at once so arguments that span lines are found. Each line is masked
    // (comments and verbatim blanked) and padded to its length, so offsets map straight back.
    let mut scanner = CodeScanner::default();
    let mut code = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(lines.len());
    for raw in &lines {
        starts.push(code.len());
        let masked = scanner.mask_line(raw);
        code.push_str(&masked);
        code.extend(std::iter::repeat_n(' ', raw.len() - masked.len()));
        code.push('\n');
    }
    let mut push = |kind, role, at: usize, group: &str| {
        for (n, s, e) in names_in(at, group) {
            let i = starts.partition_point(|&l| l <= s) - 1;
            out.push(make(kind, role, n, i, s - starts[i], e - starts[i]));
        }
    };
    for c in LABEL.captures_iter(&code) {
        if let Some(g) = c.get(1)
            && is_real_command(&code, c.get(0).unwrap().start())
        {
            push(Kind::Label, Role::Def, g.start(), g.as_str());
        }
    }
    for c in REF.captures_iter(&code) {
        let (Some(cmd), Some(g)) = (c.get(1), c.get(2)) else {
            continue;
        };
        // \href{url}{text} and \hyperref take links and text, not labels.
        if !is_real_command(&code, c.get(0).unwrap().start())
            || matches!(cmd.as_str(), "href" | "hyperref")
        {
            continue;
        }
        push(Kind::Label, Role::Use, g.start(), g.as_str());
        if cmd.as_str().ends_with("range") {
            for (at, group) in more_groups(&code, g.end() + 1, 1) {
                push(Kind::Label, Role::Use, at, group);
            }
        }
    }
    for c in HYPERREF.captures_iter(&code) {
        if let Some(g) = c.get(1)
            && is_real_command(&code, c.get(0).unwrap().start())
        {
            push(Kind::Label, Role::Use, g.start(), g.as_str());
        }
    }
    for c in CITE.captures_iter(&code) {
        let (Some(cmd), Some(g)) = (c.get(1), c.get(2)) else {
            continue;
        };
        if !is_real_command(&code, c.get(0).unwrap().start()) || is_non_cite_macro(cmd.as_str()) {
            continue;
        }
        push(Kind::Cite, Role::Use, g.start(), g.as_str());
        if crate::prose::MULTI_CITE_CMDS.contains(&cmd.as_str()) {
            for (at, group) in more_groups(&code, g.end() + 1, usize::MAX) {
                push(Kind::Cite, Role::Use, at, group);
            }
        }
    }
    out.sort_by_key(|o| o.line); // stable: within a line, labels, refs, then cites
    out
}

/// All occurrences in the project's .tex and .bib files.
pub fn scan(project: &Project) -> Vec<Occurrence> {
    let entries = tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    let (mut tex, mut bib) = (Vec::new(), Vec::new());
    files_with(&entries, ".tex", &mut tex);
    files_with(&entries, ".bib", &mut bib);
    let mut out = Vec::new();
    for (files, is_bib) in [(tex, false), (bib, true)] {
        for f in files {
            if let Ok(text) = lemmata_env::fs::read_project_text(
                &project.root,
                project.trusted,
                std::path::Path::new(&f),
                lemmata_env::fs::TEXT_LIMIT,
            ) {
                out.extend(scan_text(&f, &text, is_bib));
            }
        }
    }
    out
}

/// Replaces every mention of `old` of this kind with `new` in `text`.
/// Returns the new text and how many names changed.
pub fn rename_in_text(
    file: &str,
    text: &str,
    is_bib: bool,
    kind: Kind,
    old: &str,
    new: &str,
) -> (String, usize) {
    let hits: Vec<_> = scan_text(file, text, is_bib)
        .into_iter()
        .filter(|o| o.kind == kind && o.name == old)
        .collect();
    if hits.is_empty() {
        return (text.to_string(), 0);
    }
    // Byte offsets are per line: rebuild line by line.
    let mut out = String::with_capacity(text.len());
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        let mut line = raw.to_string();
        let mut here: Vec<_> = hits.iter().filter(|o| o.line == i as u32 + 1).collect();
        here.sort_by_key(|o| std::cmp::Reverse(o.byte_start));
        for o in here {
            line.replace_range(o.byte_start..o.byte_end, new);
        }
        out.push_str(&line);
    }
    (out, hits.len())
}

/// Is `name` usable as a label or key? No spaces, braces, commas or backslashes.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| c.is_whitespace() || "{}(),\\%#~".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(occ: &[Occurrence]) -> Vec<(Kind, Role, &str)> {
        occ.iter()
            .map(|o| (o.kind, o.role, o.name.as_str()))
            .collect()
    }

    #[test]
    fn a_label_in_hyperref_is_renamed_with_the_others() {
        let tex = "\\label{sec:a}\n\\hyperref[sec:a]{see \\ref{sec:a}}\n";
        let (new, n) = rename_in_text("a.tex", tex, false, Kind::Label, "sec:a", "sec:b");
        assert_eq!(n, 3);
        assert_eq!(new, "\\label{sec:b}\n\\hyperref[sec:b]{see \\ref{sec:b}}\n");
    }

    #[test]
    fn finds_labels_refs_and_cites_but_not_comments() {
        let text = "\\href{http://x}{y}\\section{A}\\label{sec:a}\nSee \\ref{sec:a} and \\cref{sec:a,eq:b}, \\autoref{fig:c}.\nAs \\citep[p.~3]{knuth84, lamport94} said. % \\ref{ignored}\n\\nocite{lonely}\n";
        let got = scan_text("a.tex", text, false);
        assert_eq!(
            names(&got),
            [
                (Kind::Label, Role::Def, "sec:a"),
                (Kind::Label, Role::Use, "sec:a"),
                (Kind::Label, Role::Use, "sec:a"),
                (Kind::Label, Role::Use, "eq:b"),
                (Kind::Label, Role::Use, "fig:c"),
                (Kind::Cite, Role::Use, "knuth84"),
                (Kind::Cite, Role::Use, "lamport94"),
                (Kind::Cite, Role::Use, "lonely"),
            ]
        );
    }

    #[test]
    fn finds_cites_and_refs_across_lines_and_in_every_group() {
        let text = "\\cite{knuth84,\n  lamport94} and \\parencites(see)[p.~1]{a}[p.~2]{b} \\cites{c}{d}\nFrom \\crefrange{eq:1}{eq:3}.\n\\cite{open\n\nnot, keys}\n";
        let got = scan_text("a.tex", text, false);
        assert_eq!(
            names(&got),
            [
                (Kind::Cite, Role::Use, "knuth84"),
                (Kind::Cite, Role::Use, "lamport94"),
                (Kind::Cite, Role::Use, "a"),
                (Kind::Cite, Role::Use, "b"),
                (Kind::Cite, Role::Use, "c"),
                (Kind::Cite, Role::Use, "d"),
                (Kind::Label, Role::Use, "eq:1"),
                (Kind::Label, Role::Use, "eq:3"),
            ]
        );
        let lamport = &got[1];
        assert_eq!((lamport.line, lamport.col, lamport.byte_start), (2, 2, 2));
        let (new, n) = rename_in_text("a.tex", text, false, Kind::Cite, "lamport94", "l94");
        assert_eq!(n, 1);
        assert!(new.starts_with("\\cite{knuth84,\n  l94}"), "{new}");
    }

    #[test]
    fn bib_entries_are_definitions_with_columns() {
        let text =
            "@article{knuth84,\n  title={x}\n}\n  @book { lamport94 , a=b }\n@comment{ignored}\n";
        let got = scan_text("r.bib", text, true);
        assert_eq!(
            names(&got),
            [
                (Kind::Cite, Role::Def, "knuth84"),
                (Kind::Cite, Role::Def, "lamport94")
            ]
        );
        assert_eq!((got[0].line, got[0].col), (1, 9));
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        let got = scan_text("a.tex", "ä\\label{x}", false);
        assert_eq!(got[0].col, 8);
    }

    #[test]
    fn rename_changes_every_mention_of_that_kind_only() {
        let tex = "\\label{a}\\ref{a}\\cref{b,a}\\cite{a}\n% \\ref{a}\n";
        let (new, n) = rename_in_text("m.tex", tex, false, Kind::Label, "a", "intro");
        assert_eq!(
            new,
            "\\label{intro}\\ref{intro}\\cref{b,intro}\\cite{a}\n% \\ref{a}\n"
        );
        assert_eq!(n, 3);
        let (new, n) = rename_in_text("m.tex", tex, false, Kind::Cite, "a", "knuth");
        assert_eq!(
            (new.as_str(), n),
            (
                "\\label{a}\\ref{a}\\cref{b,a}\\cite{knuth}\n% \\ref{a}\n",
                1
            )
        );
    }

    #[test]
    fn rename_in_bib_and_with_unicode_and_crlf() {
        let bib = "@article{ü1,\r\n a=b}\r\n";
        let (new, n) = rename_in_text("r.bib", bib, true, Kind::Cite, "ü1", "knuth84");
        assert_eq!((new.as_str(), n), ("@article{knuth84,\r\n a=b}\r\n", 1));
    }

    #[test]
    fn names_must_be_plain() {
        assert!(valid_name("sec:intro-2"));
        assert!(!valid_name("two words"));
        assert!(!valid_name("a,b"));
        assert!(!valid_name(""));
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_scan_skips_external_symlinks() {
        // BUG-012: symbols::scan must not follow symlinks outside an untrusted project.
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.tex"), "\\label{sec:secret}\n").unwrap();
        std::fs::write(
            outside.path().join("secret.bib"),
            "@article{secretKey, title={S}}\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\label{sec:local}\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.tex"), d.path().join("leak.tex"))
            .unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.bib"), d.path().join("leak.bib"))
            .unwrap();

        let mut p = Project::open(d.path()).unwrap();
        let occ = scan(&p);
        assert_eq!(names(&occ), [(Kind::Label, Role::Def, "sec:local")]);

        p.trusted = true;
        let occ_trusted = scan(&p);
        assert!(occ_trusted.iter().any(|o| o.name == "sec:secret"));
        assert!(occ_trusted.iter().any(|o| o.name == "secretKey"));
    }

    #[test]
    fn scan_text_excludes_escaped_commands_bib_directives_and_cite_config_macros() {
        // BUG-143: `\\label` / `\\ref` / `\\cite` (even backslashes) are line breaks + text,
        // while `\\\label` (odd backslashes) is a real command.
        let tex = concat!(
            "line1 \\\\label{fake_l} \\\\ref{fake_r} \\\\cite{fake_c} \\\\hyperref[fake_h]{t}\n",
            "line2 \\\\\\label{real_l} \\\\\\ref{real_r} \\\\\\cite{real_c}\n",
            "\\citecolor{blue} \\citesetup{x} \\citestyle{authoryear} \\setcitestyle{round}\n",
            "\\DeclareCiteCommand{custom}{a}{b}{c}{d} \\Textcite{knuth84}\n",
            "\\href{https://example.com/a%20b}{text}\\label{sec:after_url}\n",
        );
        let got = scan_text("a.tex", tex, false);
        assert_eq!(
            names(&got),
            [
                (Kind::Label, Role::Def, "real_l"),
                (Kind::Label, Role::Use, "real_r"),
                (Kind::Cite, Role::Use, "real_c"),
                (Kind::Cite, Role::Use, "knuth84"),
                (Kind::Label, Role::Def, "sec:after_url"),
            ]
        );

        // `@comment`, `@preamble`, `@string` (case-insensitive) must not be indexed as cite keys.
        let bib = concat!(
            "@comment{note, extra}\n",
            "@COMMENT{note2, extra}\n",
            "@Preamble{foo, bar}\n",
            "@STRING{jfm, extra}\n",
            "@article{realkey, title={Real}}\n",
        );
        let got_bib = scan_text("r.bib", bib, true);
        assert_eq!(names(&got_bib), [(Kind::Cite, Role::Def, "realkey")]);
    }
}
