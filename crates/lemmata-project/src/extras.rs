//! Project-wide scans the editor asks for: labels (for `\ref` completion)
//! and the detailed word count.

use super::{
    CodeScanner, Entry, Project, braced, include_target, is_real_command, skip_optional,
    tree_with_trust,
};
use crate::prose;
use regex::Regex;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Label {
    pub label: String,
    pub file: String,
    /// 1-based.
    pub line: u32,
    /// The text around the label, for the completion's info box.
    pub context: String,
    /// What the label is attached to: the innermost environment (`equation`,
    /// `figure`, `theorem`…), a sectioning command (`section`…), or empty.
    pub env: String,
    /// The equation body, the caption, the heading or the start of the
    /// environment, at most [`SNIPPET_MAX`] characters.
    pub snippet: String,
    /// The first `\includegraphics` path inside the environment, or empty.
    pub graphic: String,
}

const SNIPPET_MAX: usize = 400;

fn tex_files(entries: &[Entry], out: &mut Vec<String>) {
    for e in entries {
        if e.is_dir {
            tex_files(&e.children, out);
        } else if e.path.ends_with(".tex") {
            out.push(e.path.clone());
        }
    }
}

/// Environments a label is not "about": the label belongs to what they contain.
const TRANSPARENT: &[&str] = &[
    "document",
    "center",
    "flushleft",
    "flushright",
    "minipage",
    "adjustbox",
    "itemize",
    "enumerate",
    "description",
];

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\\(?:(begin|end)\s*\{([^}]*)\}|label\s*\{([^}]*)\}|((?:sub)*section|chapter|part|paragraph)\*?)",
    )
    .unwrap()
});
static LABEL_CMD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\label\s*\{[^}]*\}|\\(?:nonumber|notag)\b").unwrap());

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The braced argument of `cmd` (after an optional `[..]`) in `body`.
fn command_arg(body: &str, cmd: &str) -> Option<String> {
    let at = body.find(cmd)?;
    braced(skip_optional(&body[at + cmd.len()..]))
}

/// What a label inside `env` points at: (snippet, graphic path).
fn describe(env: &str, body: &str) -> (String, String) {
    let base = env.trim_end_matches('*');
    let text = if matches!(
        base,
        "figure"
            | "subfigure"
            | "wrapfigure"
            | "sidewaysfigure"
            | "table"
            | "subtable"
            | "sidewaystable"
    ) {
        command_arg(body, "\\caption")
            .map(|c| squash(&c))
            .unwrap_or_default()
    } else {
        LABEL_CMD.replace_all(body, "").trim().to_string()
    };
    let graphic = command_arg(body, "\\includegraphics").unwrap_or_default();
    (
        text.chars().take(SNIPPET_MAX).collect(),
        graphic.trim().to_string(),
    )
}

struct Open {
    name: String,
    body_from: usize,
    /// Indices into the output of labels waiting for this environment's body.
    labels: Vec<usize>,
}

/// Every `\label{…}` in the project's .tex files.
pub fn labels(project: &Project) -> Vec<Label> {
    labels_with(
        project,
        &tree_with_trust(&project.root, &project.config.outdir, project.trusted),
        &std::collections::HashMap::new(),
    )
}

pub(crate) fn labels_with(
    project: &Project,
    entries: &[Entry],
    sources: &std::collections::HashMap<PathBuf, String>,
) -> Vec<Label> {
    let mut files = Vec::new();
    tex_files(entries, &mut files);
    let mut out: Vec<Label> = Vec::new();
    for file in files {
        let text = sources
            .get(Path::new(&file))
            .map(std::borrow::Cow::Borrowed)
            .or_else(|| {
                lemmata_env::fs::read_project_text(
                    &project.root,
                    project.trusted,
                    Path::new(&file),
                    lemmata_env::fs::TEXT_LIMIT,
                )
                .ok()
                .map(std::borrow::Cow::Owned)
            });
        let Some(text) = text else { continue };
        // Comments and verbatim spans removed while keeping newlines, so offsets map to the original lines.
        let mut scanner = CodeScanner::default();
        let lines: Vec<String> = text
            .lines()
            .map(|l| scanner.mask_line(l).into_owned())
            .collect();
        let code = lines.join("\n");
        let mut starts = Vec::with_capacity(lines.len());
        let mut at = 0;
        for l in &lines {
            starts.push(at);
            at += l.len() + 1;
        }
        let mut stack: Vec<Open> = Vec::new();
        // The last sectioning command: (name, title, offset just after its title).
        let mut section: Option<(String, String, usize)> = None;
        for m in TOKEN.captures_iter(&code) {
            let whole = m.get(0).unwrap();
            // `\\label{x}` after a line break is not a label (`BUG-143`).
            if !is_real_command(&code, whole.start()) {
                continue;
            }
            if let (Some(kind), Some(name)) = (m.get(1), m.get(2)) {
                if kind.as_str() == "begin" {
                    stack.push(Open {
                        name: name.as_str().to_string(),
                        body_from: whole.end(),
                        labels: Vec::new(),
                    });
                } else if let Some(i) = stack.iter().rposition(|o| o.name == name.as_str()) {
                    // Populate snippets/graphics for every drained inner environment too so
                    // labels in an unclosed inner env aren't dropped on outer `\end{...}` (`BUG-141`).
                    for open in stack.drain(i..) {
                        if open.labels.is_empty() {
                            continue;
                        }
                        let (snippet, graphic) =
                            describe(&open.name, &code[open.body_from..whole.start()]);
                        for l in open.labels {
                            out[l].snippet = snippet.clone();
                            out[l].graphic = graphic.clone();
                        }
                    }
                }
            } else if let Some(cmd) = m.get(4) {
                let rest = skip_optional(&code[whole.end()..]);
                let title = braced(rest).unwrap_or_default();
                let end = code.len() - rest.len() + title.len() + 2;
                section = Some((
                    cmd.as_str().to_string(),
                    squash(&title),
                    end.min(code.len()),
                ));
            } else if let Some(label) = m.get(3) {
                let pos = whole.start();
                let line = starts.partition_point(|&s| s <= pos);
                let context = lines[line - 1]
                    .replacen(whole.as_str(), "", 1)
                    .trim()
                    .chars()
                    .take(90)
                    .collect();
                let mut item = Label {
                    label: label.as_str().to_string(),
                    file: file.clone(),
                    line: line as u32,
                    context,
                    env: String::new(),
                    snippet: String::new(),
                    graphic: String::new(),
                };
                let inner = stack
                    .iter()
                    .rposition(|o| !TRANSPARENT.contains(&o.name.as_str()));
                if let Some(i) = inner {
                    item.env = stack[i].name.clone();
                    stack[i].labels.push(out.len());
                } else if let Some((cmd, title, end)) = &section
                    && *end <= pos
                    && code.get(*end..pos).is_some_and(|t| t.trim().is_empty())
                {
                    item.env = cmd.clone();
                    item.snippet = title.chars().take(SNIPPET_MAX).collect();
                }
                out.push(item);
            }
        }
        // Environments never closed: describe what follows.
        for open in stack {
            let (snippet, graphic) = describe(&open.name, &code[open.body_from..]);
            for l in open.labels {
                out[l].snippet = snippet.clone();
                out[l].graphic = graphic.clone();
            }
        }
    }
    out
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct FileCount {
    pub file: String,
    pub words: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Counts {
    pub total_words: u32,
    pub files: Vec<FileCount>,
    pub headings: u32,
    pub inline_math: u32,
    pub display_math: u32,
    pub floats: u32,
    pub citations: u32,
}

/// Words and document statistics, following `\input` from the main file.
pub fn counts(project: &Project) -> Counts {
    let mut w = Counter {
        trusted: project.trusted,
        top: project
            .main
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        ..Counter::default()
    };
    w.file(&project.root, &project.main, 0, true);
    w.out
}

#[derive(Default)]
struct Counter {
    out: Counts,
    seen: HashSet<PathBuf>,
    prose: prose::State,
    /// Inside a `$$ … $$` block that began on an earlier line.
    in_dollars: bool,
    /// Follows `\input` outside the project (or through external symlinks) only when trusted.
    trusted: bool,
    /// The main file's folder: `\input` and `\import` paths start there.
    top: PathBuf,
}

const FLOATS: &[&str] = &[
    "figure",
    "figure*",
    "table",
    "table*",
    "wrapfigure",
    "sidewaysfigure",
];
const DISPLAY: &[&str] = &[
    "equation",
    "equation*",
    "align",
    "align*",
    "gather",
    "gather*",
    "multline",
    "multline*",
    "eqnarray",
    "eqnarray*",
    "displaymath",
    "flalign",
    "flalign*",
];

impl Counter {
    fn has(&self, root: &Path, rel: &Path) -> bool {
        let full = root.join(rel);
        lemmata_env::fs::may_read(root, self.trusted, &full) && full.is_file()
    }

    fn file(&mut self, root: &Path, rel: &Path, depth: usize, is_main: bool) {
        if depth > 16 || !self.seen.insert(rel.to_path_buf()) {
            return;
        }
        let Ok(text) = lemmata_env::fs::read_project_text(
            root,
            self.trusted,
            rel,
            lemmata_env::fs::TEXT_LIMIT,
        ) else {
            return;
        };
        let name = rel.to_string_lossy().replace('\\', "/");
        let has_begin_document = is_main && {
            let mut probe = CodeScanner::default();
            text.lines()
                .any(|raw| probe.mask_line(raw).as_ref().contains("\\begin{document}"))
        };
        let mut in_body = !has_begin_document;
        let mut words = 0u32;
        let index = self.out.files.len();
        self.out.files.push(FileCount {
            file: name,
            words: 0,
        });
        let mut scanner = CodeScanner::default();
        for raw in text.lines() {
            let masked = scanner.mask_line(raw);
            let code = masked.as_ref();
            let (raw_body, code_body) = if !in_body {
                if let Some(pos) = code.find("\\begin{document}") {
                    in_body = true;
                    let after = pos + "\\begin{document}".len();
                    let raw_after = raw.get(after..).unwrap_or("");
                    (raw_after, &code[after..])
                } else {
                    continue;
                }
            } else {
                (raw, code)
            };
            let n = prose::words(raw_body, &mut self.prose).len() as u32;
            words += n;
            self.out.total_words += n;
            self.stats(code_body);
            for (is_subimport, target) in includes(code_body) {
                let target = target.trim();
                if target.is_empty() || (!self.trusted && target.contains('\\')) {
                    continue;
                }
                let base = if is_subimport {
                    rel.parent().unwrap_or(Path::new("")).to_path_buf()
                } else {
                    self.top.clone()
                };
                let mut child: PathBuf = base
                    .join(target)
                    .components()
                    .filter(|c| !matches!(c, std::path::Component::CurDir))
                    .collect();
                let rel_str = child
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
                if !self.trusted && lemmata_env::fs::inside_rel(&rel_str).is_none() {
                    continue;
                }
                let mut with_tex = child.clone().into_os_string();
                with_tex.push(".tex");
                let with_tex = PathBuf::from(with_tex);
                if child
                    .extension()
                    .is_none_or(|e| !e.eq_ignore_ascii_case("tex"))
                    && self.has(root, &with_tex)
                {
                    child = with_tex;
                } else if child.extension().is_none() {
                    child.set_extension("tex");
                }
                self.out.files[index].words = words;
                self.file(root, &child, depth + 1, false);
                words = self.out.files[index].words;
            }
        }
        self.out.files[index].words = words;
    }

    fn stats(&mut self, code: &str) {
        let c = &mut self.out;
        for h in [
            "\\part",
            "\\chapter",
            "\\section",
            "\\subsection",
            "\\subsubsection",
            "\\paragraph",
        ] {
            let mut rest = code;
            while let Some(p) = rest.find(h) {
                rest = &rest[p + h.len()..];
                if !rest.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
                    c.headings += 1;
                }
            }
        }
        for m in code.match_indices("\\begin{") {
            if let Some(env) = braced(&code[m.0 + 6..]) {
                if FLOATS.contains(&env.as_str()) {
                    c.floats += 1;
                } else if DISPLAY.contains(&env.as_str()) {
                    c.display_math += 1;
                }
            }
        }
        // `\\[6pt]` after a line break is spacing, not a formula.
        c.display_math += code
            .match_indices("\\[")
            .filter(|(i, _)| !code[..*i].ends_with('\\'))
            .count() as u32;
        for _ in code.matches("$$") {
            // One formula per `$$ … $$`, wherever its two ends are.
            self.in_dollars = !self.in_dollars;
            c.display_math += u32::from(self.in_dollars);
        }
        c.inline_math += code.matches("\\(").count() as u32;
        let singles = code.replace("$$", "").replace("\\$", "");
        c.inline_math += singles.matches('$').count() as u32 / 2;
        for m in code.match_indices("cite") {
            // \cite, \citep, \textcite, \parencite …: count each key.
            let rest = &code[m.0 + 4..];
            let rest = rest.trim_start_matches(|ch: char| ch.is_ascii_alphabetic() || ch == '*');
            let mut rest = rest;
            while let Some(r) = rest.strip_prefix('[') {
                match r.find(']') {
                    Some(e) => rest = &r[e + 1..],
                    None => break,
                }
            }
            // Require `cite` to belong to a real LaTeX command (`\cite`, `\textcite`, etc.), not
            // prose words like `excite{foo}` or line-start `cite{foo}`.
            let cmd_start = code[..m.0]
                .trim_end_matches(|ch: char| ch.is_ascii_alphabetic())
                .len();
            let backslashes = code.as_bytes()[..cmd_start]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            if backslashes % 2 == 0 {
                continue;
            }
            if let Some(keys) = braced(rest) {
                c.citations += keys.split(',').filter(|k| !k.trim().is_empty()).count() as u32;
            }
        }
    }
}

/// Every file included on this line, tagged with whether it came from `\subimport`.
fn includes(code: &str) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(pos) = code[at..].find('\\') {
        let bs = at + pos;
        at = bs + 1;
        // `\\input{x}` after a line break is not an include (`BUG-143`).
        if !is_real_command(code, bs) {
            continue;
        }
        let rest = &code[bs + 1..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        let after = rest[name.len()..].trim_start_matches('*');
        if let Some(t) = include_target(&name, after) {
            out.push((name == "subimport", t));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Bytes that aren't a character's start, right after a sectioning command, once panicked.
    #[test]
    fn labels_after_odd_section_commands_dont_panic() {
        let d = tempfile::tempdir().unwrap();
        for body in [
            "\\section€\n\\label{a}\n",
            "\\section{Ü\n\\label{a}\n",
            "\\section中\\label{a}",
        ] {
            std::fs::write(
                d.path().join("main.tex"),
                format!("\\documentclass{{article}}\n{body}"),
            )
            .unwrap();
            let p = Project::open(d.path()).unwrap();
            let _ = labels(&p);
        }
    }

    fn write(dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn finds_labels_with_context() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\section{A}\\label{sec:a}\n% \\label{hidden}\n\\input{b}\n\\end{document}\n",
        );
        write(d.path(), "b.tex", "E = mc^2 \\label{eq:e} \\label{eq:f}\n");
        let p = Project::open(d.path()).unwrap();
        let mut l = labels(&p);
        l.sort_by(|a, b| a.label.cmp(&b.label));
        let names: Vec<_> = l.iter().map(|x| x.label.as_str()).collect();
        assert_eq!(names, ["eq:e", "eq:f", "sec:a"]);
        assert_eq!(l[2].context, "\\section{A}");
        assert_eq!(l[0].file, "b.tex");
        assert_eq!(l[0].line, 1);
        assert_eq!(l[2].env, "section");
        assert_eq!(l[2].snippet, "A");
    }

    /// `\\label{x}` (a line break, then the word "label") is not a label, and the same for
    /// `\\begin`/`\\input` (`BUG-143`).
    #[test]
    fn escaped_line_breaks_are_not_labels_envs_or_includes() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\\\begin{equation}\n\\\\label{fake}\n\\label{real}\n\\end{document}\n",
        );
        let p = Project::open(d.path()).unwrap();
        let l = labels(&p);
        assert_eq!(
            l.iter().map(|x| x.label.as_str()).collect::<Vec<_>>(),
            ["real"]
        );
        assert_eq!(
            l[0].env, "",
            "the escaped \\begin must not open an environment"
        );
        assert_eq!(
            includes("\\\\input{x} \\input{y}"),
            [(false, "y".to_string())]
        );
    }

    #[test]
    fn labels_know_their_environment() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\begin{align}\n a &= b \\label{eq:a} \\\\\n c &= d\n\\end{align}\n\\begin{figure}[h]\n\\centering\n\\includegraphics[width=3cm]{img/p.png}\n\\caption{A\n  plot.}\\label{fig:p}\n\\end{figure}\n\\begin{theorem}Be\\label{thm:t} % c\n\\end{theorem}\n\\item\\label{loose}\n\\end{document}\n",
        );
        let p = Project::open(d.path()).unwrap();
        let l = labels(&p);
        let get = |n: &str| l.iter().find(|x| x.label == n).unwrap();
        assert_eq!(get("eq:a").env, "align");
        assert!(get("eq:a").snippet.contains("c &= d") && !get("eq:a").snippet.contains("label"));
        assert_eq!(get("eq:a").line, 4);
        assert_eq!(get("fig:p").env, "figure");
        assert_eq!(get("fig:p").snippet, "A plot.");
        assert_eq!(get("fig:p").graphic, "img/p.png");
        assert_eq!(get("thm:t").env, "theorem");
        assert_eq!(get("loose").env, "");
    }

    #[test]
    fn counts_statistics_per_file() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\section{A}\nOne two three $x$ and \\(y\\).\n\\begin{equation}a\\end{equation}\n\\begin{figure}\\end{figure}\nSee \\cite{a,b} and \\textcite[p.~3]{c}.\n\\input{sub}\n\\end{document}\n",
        );
        write(d.path(), "sub.tex", "Four five.\n\\[ z \\]\n");
        let p = Project::open(d.path()).unwrap();
        let c = counts(&p);
        assert_eq!(c.files.len(), 2);
        assert_eq!(c.files[1].file, "sub.tex");
        assert_eq!(c.files[1].words, 2);
        assert_eq!(c.headings, 1);
        assert_eq!(c.inline_math, 2);
        assert_eq!(c.display_math, 2);
        assert_eq!(c.floats, 1);
        assert_eq!(c.citations, 3);
        assert_eq!(c.total_words, c.files.iter().map(|f| f.words).sum::<u32>());
    }

    #[test]
    fn display_blocks_over_lines_count_once_and_line_breaks_count_none() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n$$\na+b\n$$\nrow \\\\[6pt] next\n$$ c $$\n\\end{document}\n",
        );
        let c = counts(&Project::open(d.path()).unwrap());
        assert_eq!(c.display_math, 2);
        assert_eq!(c.total_words, 2);
    }

    #[test]
    fn counter_ignores_commented_begin_document_inline_prose_and_non_command_cite() {
        let d = tempfile::tempdir().unwrap();
        // 1. Commented `% \begin{document}` must not blank out a body-less file.
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n% \\begin{document}\nOne two three.\n",
        );
        let c1 = counts(&Project::open(d.path()).unwrap());
        assert_eq!(c1.total_words, 3);

        // 2. Prose and commands on the same line as `\begin{document}` are counted, while
        //    non-command `excite{foo}` / bare `cite{bar}` are NOT counted as citations.
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document} Hello world \\cite{real}.\nexcite{fake} and cite{alsofake}.\n\\end{document}\n",
        );
        let c2 = counts(&Project::open(d.path()).unwrap());
        assert_eq!(c2.citations, 1);
        assert!(c2.total_words >= 4, "got {} words", c2.total_words);
    }

    #[test]
    fn counts_rejects_traversal_and_unc_paths_when_untrusted() {
        // BUG-011: untrusted Counter must block `..`, absolute paths, and Windows UNC paths.
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("proj");
        write(d.path(), "secret.tex", "leaked words here\n");
        write(&root, "ok.tex", "two words\n");
        write(
            &root,
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\nHello.\n\\input{ok}\n\\input{../secret}\n\\input{/etc/passwd}\n\\input{\\\\attacker.example\\share\\a.tex}\n\\end{document}\n",
        );
        let mut p = Project::open(&root).unwrap();
        let c = counts(&p);
        let files: Vec<&str> = c.files.iter().map(|f| f.file.as_str()).collect();
        assert_eq!(files, ["main.tex", "ok.tex"]);
        assert_eq!(c.total_words, 3);

        p.trusted = true;
        let c_trusted = counts(&p);
        assert!(
            c_trusted.files.iter().any(|f| f.file.contains("secret")),
            "{:?}",
            c_trusted.files
        );
        assert_eq!(c_trusted.total_words, 6);
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_labels_and_counts_reject_external_symlinks() {
        // BUG-012: symlinks pointing outside the project must be skipped when untrusted.
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(
            outside.path(),
            "secret.tex",
            "Outside words \\label{sec:secret}\n",
        );
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\nInside \\label{sec:in}\n\\input{leak}\n\\end{document}\n",
        );
        std::os::unix::fs::symlink(outside.path().join("secret.tex"), d.path().join("leak.tex"))
            .unwrap();

        let mut p = Project::open(d.path()).unwrap();
        let l: Vec<_> = labels(&p).into_iter().map(|x| x.label).collect();
        assert_eq!(l, ["sec:in"]);
        let c = counts(&p);
        assert_eq!(c.files.len(), 1);
        assert_eq!(c.total_words, 1);

        p.trusted = true;
        let mut l_trusted: Vec<_> = labels(&p).into_iter().map(|x| x.label).collect();
        l_trusted.sort();
        assert_eq!(l_trusted, ["sec:in", "sec:secret"]);
        let c_trusted = counts(&p);
        assert_eq!(c_trusted.files.len(), 2);
        assert_eq!(c_trusted.total_words, 3);
    }

    #[test]
    fn unclosed_inner_environment_labels_keep_snippets_on_outer_end() {
        // BUG-141: labels inside an unclosed inner environment must still get snippets/graphics
        // when an outer `\end{...}` drains the stack.
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\begin{equation}\nx = 1 \\label{eq:unclosed}\n\\end{document}\n",
        );
        let p = Project::open(d.path()).unwrap();
        let l = labels(&p);
        let eq = l.iter().find(|x| x.label == "eq:unclosed").unwrap();
        assert_eq!(eq.env, "equation");
        assert_eq!(eq.snippet, "x = 1");

        // Also works for an unclosed inner `figure` with `\caption` and `\includegraphics`.
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\begin{figure}\n\\includegraphics{img/plot.pdf}\n\\caption{My plot}\\label{fig:unclosed}\n\\end{document}\n",
        );
        let p = Project::open(d.path()).unwrap();
        let l = labels(&p);
        let fig = l.iter().find(|x| x.label == "fig:unclosed").unwrap();
        assert_eq!(fig.env, "figure");
        assert_eq!(fig.snippet, "My plot");
        assert_eq!(fig.graphic, "img/plot.pdf");
    }

    #[test]
    fn counts_follows_dotted_filenames() {
        // BUG-142: `\input{ch1.intro}` and `\input{fig.v2.tex}` must resolve dotted filenames.
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\nMain word.\n\\input{ch1.intro}\n\\input{fig.v2.tex}\n\\end{document}\n",
        );
        write(d.path(), "ch1.intro.tex", "Alpha beta gamma.\n");
        write(d.path(), "fig.v2.tex", "Delta epsilon.\n");
        let p = Project::open(d.path()).unwrap();
        let c = counts(&p);
        let files: Vec<&str> = c.files.iter().map(|f| f.file.as_str()).collect();
        assert_eq!(files, ["main.tex", "ch1.intro.tex", "fig.v2.tex"]);
        assert_eq!(c.total_words, 7);
    }
}
