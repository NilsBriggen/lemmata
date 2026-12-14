//! Completion (editor/completions.ts, data.ts, mathCommands.ts, snippets.ts): environments,
//! commands, maths symbols with previews, labels, citation keys, file paths, packages, the
//! user's snippets and texlab's extra commands, ranked like CodeMirror's autocompletion.

use super::buffer::Doc;
use crate::store::Snippet;
use crate::writing::{math, symbols};
use regex::Regex;
use std::sync::{Arc, LazyLock};

/// The icon before an item (CodeMirror's completion types).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Function,
    Class,
    Constant,
    Text,
    File,
    Namespace,
    Keyword,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Apply {
    /// A template with `${}` fields.
    Snippet(Arc<str>),
    /// An LSP-syntax snippet (`$1`, `${1:arg}`, `${1|a,b|}`, `$0`, `ED-4`).
    LspSnippet(Arc<str>),
    Text(Arc<str>),
    /// `\begin{`, then the list of environment names opens.
    Begin,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub label: Arc<str>,
    /// Shown instead of the label (texlab's commands come without their backslash).
    pub display: Option<Arc<str>>,
    pub detail: Option<Arc<str>>,
    /// A note in the side panel.
    pub info: Option<Arc<str>>,
    /// Maths to render beside the label and in the side panel.
    pub preview: Option<Arc<str>>,
    pub kind: Kind,
    pub boost: i32,
    pub apply: Apply,
    /// The document should load this package for what was inserted.
    pub pkg: Option<Arc<str>>,
    /// The span this item replaces.
    pub from: usize,
    pub to: usize,
}

impl Item {
    fn new(label: impl Into<Arc<str>>, kind: Kind, apply: Apply) -> Self {
        Self {
            label: label.into(),
            display: None,
            detail: None,
            info: None,
            preview: None,
            kind,
            boost: 0,
            apply,
            pkg: None,
            from: 0,
            to: 0,
        }
    }
    fn detail(mut self, d: impl Into<Arc<str>>) -> Self {
        self.detail = Some(d.into());
        self
    }
    fn boost(mut self, b: i32) -> Self {
        self.boost = b;
        self
    }
}

/// Prefix-reusable cache of texlab completion items (`ED-4`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerCache {
    pub path: String,
    pub from: usize,
    pub prefix: String,
    pub is_incomplete: bool,
    pub items: Vec<crate::lsp::CompletionItem>,
}

impl ServerCache {
    /// True when this cached server response can be reused at `from` with `cur_typed`
    /// without dispatching a new `textDocument/completion` RPC.
    pub fn matches(&self, path: &str, from: usize, cur_typed: &str) -> bool {
        if self.path != path || self.from != from {
            return false;
        }
        if self.is_incomplete {
            cur_typed == self.prefix
        } else {
            cur_typed.starts_with(&self.prefix)
        }
    }
}

/// What completion can look up about the project.
#[derive(Default)]
pub struct Lookups {
    pub labels: Vec<lemmata_project::extras::Label>,
    pub cites: Vec<lemmata_bib::Entry>,
    pub packages: Vec<String>,
    /// Packages loaded across the project's preamble (`\input`, `.sty`, `.cls`, `ED-3`).
    pub loaded_packages: std::collections::HashSet<String>,
    /// Project-relative file paths.
    pub files: Vec<String>,
    /// Directories declared in `\graphicspath{{dir1/}{dir2/}}` for image hover / F12 resolution (`ED-13`).
    pub graphicspaths: Vec<String>,
    pub snippets: Vec<Snippet>,
    /// Bumped when any of these change, so an open list is computed again.
    pub generation: u64,
    /// The project folder, for hover cards that show a file.
    pub root: std::path::PathBuf,
    /// Whether the project is trusted (links outside `root` are read only when trusted).
    pub trusted: bool,
    /// Prefix-reusable texlab command completions (`ED-4`).
    pub server: Option<ServerCache>,
    /// texlab's hover note: file, doc version, line, column (0-based chars) and text.
    pub hover: Option<(String, u64, usize, usize, String)>,
    /// texlab's quick-fix code actions for a hovered problem line: file, doc version, 0-based line, actions.
    pub code_actions: Option<(String, u64, usize, Vec<crate::lsp::CodeAction>)>,
    /// Memo of the active buffer's preamble packages (`ED-3`, E-05): keyed by a hash of the
    /// preamble text and the span being edited, so it survives keystrokes in the body.
    pub pkg_cache: std::cell::RefCell<PkgCache>,
}

/// See [`Lookups::pkg_cache`].
#[derive(Default)]
pub struct PkgCache {
    hash: u64,
    sets: std::collections::HashMap<Option<(usize, usize)>, std::collections::HashSet<String>>,
}

impl Lookups {
    /// Refreshes `.bib` entry 1-based line numbers (and added/removed keys) in `self.cites` from a
    /// dirty in-memory `.bib` buffer via `lemmata_project::symbols::scan_text` (`WF-1`).
    /// Returns `true` when `self.cites` changed (and increments `self.generation`).
    pub fn sync_dirty_bib(&mut self, file: &str, text: &str) -> bool {
        let scanned: Vec<(String, u32)> = lemmata_project::symbols::scan_text(file, text, true)
            .into_iter()
            .filter(|o| {
                o.kind == lemmata_project::symbols::Kind::Cite
                    && o.role == lemmata_project::symbols::Role::Def
            })
            .map(|o| (o.name, o.line))
            .collect();

        let existing: Vec<lemmata_bib::Entry> = self
            .cites
            .iter()
            .filter(|e| e.file == file)
            .cloned()
            .collect();
        let mut used = vec![false; existing.len()];
        let mut next_for_file = Vec::with_capacity(scanned.len());
        for (key, line) in scanned {
            let found = existing
                .iter()
                .enumerate()
                .find(|(idx, e)| !used[*idx] && e.key == key)
                .or_else(|| {
                    existing
                        .iter()
                        .enumerate()
                        .find(|(idx, e)| !used[*idx] && e.key.eq_ignore_ascii_case(&key))
                })
                .map(|(idx, _)| idx);
            if let Some(idx) = found {
                used[idx] = true;
                let mut e = existing[idx].clone();
                e.key = key;
                e.line = line;
                next_for_file.push(e);
            } else {
                next_for_file.push(lemmata_bib::Entry {
                    key,
                    kind: String::new(),
                    title: String::new(),
                    authors: String::new(),
                    names: String::new(),
                    year: String::new(),
                    file: file.to_owned(),
                    line,
                });
            }
        }
        if existing == next_for_file {
            return false;
        }
        self.cites.retain(|e| e.file != file);
        self.cites.extend(next_for_file);
        self.generation += 1;
        true
    }
}

// ── Vocabulary (data.ts) ───────────────────────────────────────────────────

pub struct Env {
    pub name: &'static str,
    pub body: String,
    pub detail: &'static str,
    pub pkg: Option<&'static str>,
    pub args: &'static str,
}

const TABLE_ROWS: &str = "\\toprule\n${Header 1} & ${Header 2} & ${Header 3} \\\\\n\\midrule\n${Cell 1.1} & ${Cell 1.2} & ${Cell 1.3} \\\\\n${Cell 2.1} & ${Cell 2.2} & ${Cell 2.3} \\\\\n\\bottomrule";

fn indented(text: &str) -> String {
    text.split('\n')
        .map(|l| format!("\t{l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn environments() -> &'static [Env] {
    static ALL: LazyLock<Vec<Env>> = LazyLock::new(|| {
        let e = |name, body: &str, detail, pkg| Env {
            name,
            body: body.into(),
            detail,
            pkg,
            args: "",
        };
        let mut v = vec![
            e("itemize", "\\item ${}", "bulleted list", None),
            e("enumerate", "\\item ${}", "numbered list", None),
            e("description", "\\item[${}] ", "term list", None),
            e(
                "figure",
                "\\centering\n\\includegraphics[width=0.8\\linewidth]{${}}\n\\caption{${}}\n\\label{fig:${}}",
                "float with caption",
                Some("graphicx"),
            ),
            Env {
                name: "table",
                args: "[${htbp}]",
                body: format!(
                    "\\centering\n\\begin{{tabular}}{{${{lll}}}}\n{}\n\\end{{tabular}}\n\\caption{{${{Caption}}}}\n\\label{{tab:${{label}}}}",
                    indented(TABLE_ROWS)
                ),
                detail: "float with a sample table",
                pkg: Some("booktabs"),
            },
            Env {
                name: "tabular",
                args: "{${lll}}",
                body: TABLE_ROWS.into(),
                detail: "a sample table",
                pkg: Some("booktabs"),
            },
            e("equation", "${}", "numbered equation", Some("amsmath")),
            e("equation*", "${}", "unnumbered equation", Some("amsmath")),
            e(
                "align",
                "${} &= ${} \\\\",
                "aligned equations",
                Some("amsmath"),
            ),
            e(
                "align*",
                "${} &= ${} \\\\",
                "aligned, unnumbered",
                Some("amsmath"),
            ),
            e("gather", "${}", "centered equations", Some("amsmath")),
            e("multline", "${}", "long equation", Some("amsmath")),
            e(
                "split",
                "${} &= ${} \\\\",
                "split one equation",
                Some("amsmath"),
            ),
            e(
                "cases",
                "${} & \\text{if } ${} \\\\",
                "piecewise",
                Some("amsmath"),
            ),
            e("matrix", "${} & ${} \\\\", "matrix", Some("amsmath")),
            e(
                "pmatrix",
                "${} & ${} \\\\",
                "matrix with ( )",
                Some("amsmath"),
            ),
            e(
                "bmatrix",
                "${} & ${} \\\\",
                "matrix with [ ]",
                Some("amsmath"),
            ),
            e("theorem", "${}", "theorem", Some("amsthm")),
            e("lemma", "${}", "lemma", Some("amsthm")),
            e("proof", "${}", "proof", Some("amsthm")),
            e("definition", "${}", "definition", Some("amsthm")),
            e("abstract", "${}", "abstract", None),
            e("center", "${}", "centered block", None),
            e("quote", "${}", "indented quote", None),
            e("verbatim", "${}", "literal text", None),
            Env {
                name: "minipage",
                args: "{${0.5\\linewidth}}",
                body: "${}".into(),
                detail: "box of fixed width",
                pkg: None,
            },
            e("frame", "\\frametitle{${}}\n${}", "beamer slide", None),
            e(
                "columns",
                "\\column{0.5\\textwidth}\n${}",
                "beamer columns",
                None,
            ),
            e("tikzpicture", "${}", "TikZ drawing", Some("tikz")),
            e("lstlisting", "${}", "code listing", Some("listings")),
            Env {
                name: "minted",
                args: "{${python}}",
                body: "${}".into(),
                detail: "highlighted code",
                pkg: Some("minted"),
            },
            e(
                "thebibliography",
                "\\bibitem{${}} ${}",
                "manual bibliography",
                None,
            ),
            e("appendix", "${}", "appendix", None),
        ];
        v.shrink_to_fit();
        v
    });
    &ALL
}

/// The snippet after `\begin{`: the name, any arguments, the body one level in, and the `\end`.
pub fn env_snippet(e: &Env) -> String {
    format!(
        "{}}}{}\n{}\n\\end{{{}}}",
        e.name,
        e.args,
        indented(&e.body),
        e.name
    )
}

/// `(label, template, detail, required_package)` (`ED-3`).
const COMMANDS: &[(&str, &str, &str, Option<&str>)] = &[
    ("\\begin", "\\begin{", "environment", None),
    ("\\section", "\\section{${}}", "", None),
    ("\\subsection", "\\subsection{${}}", "", None),
    ("\\subsubsection", "\\subsubsection{${}}", "", None),
    ("\\paragraph", "\\paragraph{${}}", "", None),
    ("\\chapter", "\\chapter{${}}", "", None),
    ("\\part", "\\part{${}}", "", None),
    ("\\title", "\\title{${}}", "", None),
    ("\\author", "\\author{${}}", "", None),
    ("\\date", "\\date{${}}", "", None),
    ("\\maketitle", "\\maketitle", "", None),
    ("\\tableofcontents", "\\tableofcontents", "", None),
    ("\\listoffigures", "\\listoffigures", "", None),
    ("\\listoftables", "\\listoftables", "", None),
    ("\\appendix", "\\appendix", "", None),
    ("\\textbf", "\\textbf{${}}", "bold", None),
    ("\\textit", "\\textit{${}}", "italic", None),
    ("\\texttt", "\\texttt{${}}", "monospace", None),
    ("\\textsc", "\\textsc{${}}", "small caps", None),
    ("\\textrm", "\\textrm{${}}", "roman", None),
    ("\\textsf", "\\textsf{${}}", "sans serif", None),
    ("\\emph", "\\emph{${}}", "emphasis", None),
    ("\\underline", "\\underline{${}}", "", None),
    (
        "\\textcolor",
        "\\textcolor{${}}{${}}",
        "xcolor",
        Some("xcolor"),
    ),
    ("\\footnote", "\\footnote{${}}", "", None),
    ("\\label", "\\label{${}}", "", None),
    ("\\ref", "\\ref{${}}", "", None),
    ("\\eqref", "\\eqref{${}}", "amsmath", Some("amsmath")),
    ("\\pageref", "\\pageref{${}}", "", None),
    ("\\autoref", "\\autoref{${}}", "hyperref", Some("hyperref")),
    ("\\cref", "\\cref{${}}", "cleveref", Some("cleveref")),
    ("\\Cref", "\\Cref{${}}", "cleveref", Some("cleveref")),
    ("\\cite", "\\cite{${}}", "", None),
    ("\\citep", "\\citep{${}}", "natbib", Some("natbib")),
    ("\\citet", "\\citet{${}}", "natbib", Some("natbib")),
    (
        "\\parencite",
        "\\parencite{${}}",
        "biblatex",
        Some("biblatex"),
    ),
    (
        "\\textcite",
        "\\textcite{${}}",
        "biblatex",
        Some("biblatex"),
    ),
    ("\\bibliography", "\\bibliography{${}}", "", None),
    ("\\bibliographystyle", "\\bibliographystyle{${}}", "", None),
    (
        "\\addbibresource",
        "\\addbibresource{${}}",
        "biblatex",
        Some("biblatex"),
    ),
    (
        "\\printbibliography",
        "\\printbibliography",
        "biblatex",
        Some("biblatex"),
    ),
    ("\\usepackage", "\\usepackage{${}}", "", None),
    ("\\documentclass", "\\documentclass{${}}", "", None),
    ("\\input", "\\input{${}}", "", None),
    ("\\include", "\\include{${}}", "", None),
    (
        "\\includegraphics",
        "\\includegraphics[width=\\linewidth]{${}}",
        "graphicx",
        Some("graphicx"),
    ),
    ("\\caption", "\\caption{${}}", "", None),
    ("\\centering", "\\centering", "", None),
    ("\\item", "\\item ${}", "", None),
    ("\\frac", "\\frac{${}}{${}}", "fraction", None),
    (
        "\\dfrac",
        "\\dfrac{${}}{${}}",
        "display fraction",
        Some("amsmath"),
    ),
    ("\\sqrt", "\\sqrt{${}}", "", None),
    ("\\sum", "\\sum_{${}}^{${}}", "", None),
    ("\\prod", "\\prod_{${}}^{${}}", "", None),
    ("\\int", "\\int_{${}}^{${}}", "", None),
    ("\\lim", "\\lim_{${} \\to ${}}", "", None),
    ("\\partial", "\\partial", "", None),
    ("\\infty", "\\infty", "", None),
    ("\\mathbb", "\\mathbb{${}}", "amssymb", Some("amssymb")),
    ("\\mathcal", "\\mathcal{${}}", "", None),
    ("\\mathbf", "\\mathbf{${}}", "", None),
    ("\\mathrm", "\\mathrm{${}}", "", None),
    ("\\text", "\\text{${}}", "amsmath", Some("amsmath")),
    ("\\left", "\\left${}", "", None),
    ("\\right", "\\right${}", "", None),
    ("\\vec", "\\vec{${}}", "", None),
    ("\\hat", "\\hat{${}}", "", None),
    ("\\bar", "\\bar{${}}", "", None),
    ("\\tilde", "\\tilde{${}}", "", None),
    ("\\overline", "\\overline{${}}", "", None),
    ("\\underbrace", "\\underbrace{${}}_{${}}", "", None),
    ("\\boxed", "\\boxed{${}}", "amsmath", Some("amsmath")),
    (
        "\\operatorname",
        "\\operatorname{${}}",
        "amsmath",
        Some("amsmath"),
    ),
    ("\\newcommand", "\\newcommand{\\${}}[${}]{${}}", "", None),
    ("\\renewcommand", "\\renewcommand{\\${}}{${}}", "", None),
    ("\\newtheorem", "\\newtheorem{${}}{${}}", "amsthm", None),
    (
        "\\DeclareMathOperator",
        "\\DeclareMathOperator{\\${}}{${}}",
        "amsmath",
        Some("amsmath"),
    ),
    ("\\hspace", "\\hspace{${}}", "", None),
    ("\\vspace", "\\vspace{${}}", "", None),
    ("\\newpage", "\\newpage", "", None),
    ("\\clearpage", "\\clearpage", "", None),
    ("\\noindent", "\\noindent", "", None),
    ("\\url", "\\url{${}}", "hyperref", Some("hyperref")),
    ("\\href", "\\href{${}}{${}}", "hyperref", Some("hyperref")),
    ("\\hline", "\\hline", "", None),
    ("\\toprule", "\\toprule", "booktabs", Some("booktabs")),
    ("\\midrule", "\\midrule", "booktabs", Some("booktabs")),
    ("\\bottomrule", "\\bottomrule", "booktabs", Some("booktabs")),
    ("\\multicolumn", "\\multicolumn{${}}{${}}{${}}", "", None),
    ("\\SI", "\\SI{${}}{${}}", "siunitx", Some("siunitx")),
    ("\\num", "\\num{${}}", "siunitx", Some("siunitx")),
    ("\\qty", "\\qty{${}}{${}}", "siunitx", Some("siunitx")),
    ("\\todo", "\\todo{${}}", "todonotes", Some("todonotes")),
    ("\\frametitle", "\\frametitle{${}}", "beamer", None),
    ("\\pause", "\\pause", "beamer", None),
];

// ── Maths (mathCommands.ts) ────────────────────────────────────────────────

/// `(label, template, preview, detail or group, required_package)`
const STRUCTURES: &[(&str, &str, &str, &str, Option<&str>)] = &[
    (
        "\\sum",
        "\\sum_{${}}^{${}} ${}",
        "\\sum_{i=1}^{n}",
        "big operators",
        None,
    ),
    (
        "\\prod",
        "\\prod_{${}}^{${}} ${}",
        "\\prod_{i=1}^{n}",
        "big operators",
        None,
    ),
    (
        "\\int",
        "\\int_{${}}^{${}} ${} \\,\\mathrm{d}${}",
        "\\int_{a}^{b} f \\,\\mathrm{d}x",
        "big operators",
        None,
    ),
    (
        "\\lim",
        "\\lim_{${} \\to ${}} ${}",
        "\\lim_{x \\to 0}",
        "big operators",
        None,
    ),
    (
        "\\binom",
        "\\binom{${}}{${}}",
        "\\binom{n}{k}",
        "structures",
        Some("amsmath"),
    ),
    (
        "\\left(",
        "\\left( ${} \\right)",
        "\\left( x \\right)",
        "structures",
        None,
    ),
    (
        "\\left[",
        "\\left[ ${} \\right]",
        "\\left[ x \\right]",
        "structures",
        None,
    ),
    (
        "\\left\\{",
        "\\left\\{ ${} \\right\\}",
        "\\left\\{ x \\right\\}",
        "structures",
        None,
    ),
    (
        "\\left|",
        "\\left| ${} \\right|",
        "\\left| x \\right|",
        "structures",
        None,
    ),
    (
        "\\sqrt[",
        "\\sqrt[${}]{${}}",
        "\\sqrt[n]{x}",
        "n-th root",
        None,
    ),
    (
        "\\xrightarrow",
        "\\xrightarrow{${}}",
        "\\xrightarrow{f}",
        "arrows",
        Some("amsmath"),
    ),
    (
        "\\text",
        "\\text{${}}",
        "\\text{if } x",
        "structures",
        Some("amsmath"),
    ),
];

/// Short forms people type from habit: `(label, required_package)`.
const ALIASES: &[(&str, Option<&str>)] = &[
    ("\\to", None),
    ("\\gets", None),
    ("\\le", None),
    ("\\ge", None),
    ("\\ne", None),
    ("\\iff", None),
    ("\\implies", Some("amsmath")),
    ("\\impliedby", Some("amsmath")),
    ("\\land", None),
    ("\\lor", None),
    ("\\lnot", None),
    ("\\cdot", None),
    ("\\dots", None),
    ("\\ldots", None),
    ("\\cdots", None),
    ("\\ell", None),
];

/// `\name` or `\name[opt]{arg}…` with plain arguments (no scripts, spaces or nesting).
static SIMPLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\\[A-Za-z]+(\[[^\]]*\])?(\{[^{}]*\})*$").unwrap());
static COMMAND_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\\[A-Za-z]+").unwrap());

static OPT_ARG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]").unwrap());
static BRACE_ARG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^{}]*\}").unwrap());

/// A palette entry as a snippet: each plain argument becomes a field.
pub fn template_of(tex: &str) -> String {
    if !SIMPLE.is_match(tex) {
        return tex.into();
    }
    let opt = OPT_ARG.replace(tex, "[$${}]");
    BRACE_ARG.replace_all(&opt, "{$${}}").into_owned()
}

struct MathItem {
    label: String,
    template: String,
    preview: String,
    detail: String,
    pkg: Option<&'static str>,
}

fn math_items() -> &'static [MathItem] {
    static ALL: LazyLock<Vec<MathItem>> = LazyLock::new(|| {
        let mut out: Vec<MathItem> = STRUCTURES
            .iter()
            .map(|&(l, a, p, d, pkg)| MathItem {
                label: l.to_string(),
                template: a.to_string(),
                preview: p.to_string(),
                detail: d.to_string(),
                pkg,
            })
            .collect();
        let mut seen: std::collections::HashSet<String> =
            out.iter().map(|i| i.label.clone()).collect();
        for s in symbols::symbols() {
            if !SIMPLE.is_match(&s.tex) {
                continue;
            }
            let label = COMMAND_NAME.find(&s.tex).unwrap().as_str().to_owned();
            if !seen.insert(label.clone()) {
                continue;
            }
            let detail = s.pkg.map_or_else(|| s.group.to_lowercase(), str::to_owned);
            out.push(MathItem {
                label,
                template: template_of(&s.tex),
                preview: s.tex.clone(),
                detail,
                pkg: s.pkg,
            });
        }
        for &(a, pkg) in ALIASES {
            if seen.insert(a.to_string()) {
                out.push(MathItem {
                    label: a.to_string(),
                    template: a.to_string(),
                    preview: a.to_string(),
                    detail: pkg.unwrap_or("misc").into(),
                    pkg,
                });
            }
        }
        out
    });
    &ALL
}

static MATH_LABEL_SET: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| math_items().iter().map(|i| i.label.as_str()).collect());

static LOCAL_CMD_SET: LazyLock<std::collections::HashSet<String>> = LazyLock::new(|| {
    COMMANDS
        .iter()
        .map(|&(l, _, _, _)| l.trim_start_matches('\\').to_owned())
        .chain(
            math_items()
                .iter()
                .map(|i| i.label.trim_start_matches('\\').to_owned()),
        )
        .chain(
            environments()
                .iter()
                .map(|e| format!("begin{{{}}}", e.name)),
        )
        .collect()
});

fn math_completions(boost: i32) -> Vec<Item> {
    math_items()
        .iter()
        .map(|m| {
            let mut it = Item::new(
                m.label.clone(),
                Kind::Keyword,
                Apply::Snippet(m.template.clone().into()),
            )
            .detail(m.detail.clone())
            .boost(boost);
            it.preview = Some(m.preview.clone().into());
            it.pkg = m.pkg.map(Arc::from);
            it
        })
        .collect()
}

fn is_math_label(l: &str) -> bool {
    MATH_LABEL_SET.contains(l)
}

fn text_commands(math: bool) -> Vec<Item> {
    COMMANDS
        .iter()
        .filter(|(l, _, _, _)| !is_math_label(l))
        .map(|&(label, apply, detail, pkg)| {
            // \begin leads every list that starts with \b: environments are the commonest thing typed there.
            let boost = if label == "\\begin" {
                20
            } else if math {
                -10
            } else {
                5
            };
            let a = if label == "\\begin" {
                Apply::Begin
            } else {
                Apply::Snippet(apply.into())
            };
            let mut it = Item::new(label, Kind::Function, a).boost(boost);
            if !detail.is_empty() {
                it.detail = Some(detail.into());
            }
            it.pkg = pkg.map(Arc::from);
            it
        })
        .collect()
}

/// The base vocabularies, built once: cloning them per keystroke only bumps `Arc`s (`E-07`).
static MATH_BASE: LazyLock<Vec<Item>> = LazyLock::new(|| math_completions(0));
static TEXT_BASE: LazyLock<Vec<Item>> = LazyLock::new(|| text_commands(false));
static TEXT_BASE_MATH: LazyLock<Vec<Item>> = LazyLock::new(|| text_commands(true));

// ── Sources (completions.ts) ───────────────────────────────────────────────

/// `\ref{`, `\cref*{a,`, `\crefrange{a}{`: the command, an earlier group, what's typed so far.
static REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\\([a-zA-Z]*ref(?:range)?)\*?\s*(\{[^{}\n]*\}\s*)?\{([^{}\n]*)$").unwrap()
});
/// Commands REF matches that don't take a label.
static NOT_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\href\s*\{[^{}\n]*$").unwrap());
/// `\cite[pre][post]{`, `\parencites(pre)(post)[a]{x}[b]{y,` : the command and what's typed.
static CITE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\\([a-zA-Z]*cite[a-zA-Z]*)\*?(?:\s*\([^()\n]*\)){0,2}(?:\s*(?:\[[^\]\n]*\]\s*){0,2}\{[^{}\n]*\})*(?:\s*\[[^\]\n]*\]){0,2}\s*\{([^{}\n]*)$",
    )
    .unwrap()
});
/// Macros whose name has `cite` in it but that take no citation keys.
fn not_a_cite(cmd: &str) -> bool {
    matches!(
        cmd,
        "setcitestyle" | "citestyle" | "defcitealias" | "citetext" | "citecolor" | "citesetup"
    ) || cmd.starts_with("Declare")
}
static FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\\(input|include|subfile|includegraphics|bibliography|addbibresource|includepdf)\*?(?:\[[^\]\n]*\])?\{([^{}\n]*)$").unwrap()
});
static PKG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\\(?:usepackage|RequirePackage)(?:\[[^\]\n]*\])?\{([^{}\n]*)$").unwrap()
});
/// `\begin{minted}{py`, `\mintinline[opts]{py`: a minted language.
static MINTED_LANG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\\(?:begin\{minted\}|mintinline|inputminted)(?:\[[^\]\n]*\])?\{([A-Za-z0-9+#-]*)$")
        .unwrap()
});
/// `language=Py` in the options of a listings command.
static LST_LANG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\\(?:begin\{lstlisting\}|lstinline|lstset|lstinputlisting)\s*[\[{][^\]}\n]*\blanguage\s*=\s*([A-Za-z+]*)$")
        .unwrap()
});

/// Languages for code blocks: the name shown, minted's lexer, and the listings name when
/// listings knows the language.
pub const CODE_LANGUAGES: &[(&str, &str, Option<&str>)] = &[
    ("Python", "python", Some("Python")),
    ("C", "c", Some("C")),
    ("C++", "cpp", Some("C++")),
    ("Java", "java", Some("Java")),
    ("JavaScript", "javascript", None),
    ("TypeScript", "typescript", None),
    ("Rust", "rust", None),
    ("Go", "go", None),
    ("R", "r", Some("R")),
    ("MATLAB", "matlab", Some("Matlab")),
    ("Bash", "bash", Some("bash")),
    ("SQL", "sql", Some("SQL")),
    ("HTML", "html", Some("HTML")),
    ("LaTeX", "latex", Some("TeX")),
    ("Haskell", "haskell", Some("Haskell")),
    ("Ruby", "ruby", Some("Ruby")),
    ("Fortran", "fortran", Some("Fortran")),
    ("JSON", "json", None),
    ("YAML", "yaml", None),
    ("Plain text", "text", None),
];

/// A code block in `language` (a shown name from CODE_LANGUAGES) and the package it needs:
/// minted when the document loads it, else listings, which needs no shell escape.
pub fn code_block(language: &str, minted: bool) -> (String, &'static str) {
    let (_, lexer, lst) = CODE_LANGUAGES
        .iter()
        .find(|(n, _, _)| *n == language)
        .copied()
        .unwrap_or(("", "text", None));
    if minted {
        (
            format!("\\begin{{minted}}{{{lexer}}}\n${{}}\n\\end{{minted}}"),
            "minted",
        )
    } else {
        let opts = lst.map(|l| format!("[language={l}]")).unwrap_or_default();
        (
            format!("\\begin{{lstlisting}}{opts}\n${{}}\n\\end{{lstlisting}}"),
            "listings",
        )
    }
}

static ENV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\(begin|end)\{([\p{L}*]*)$").unwrap());
static CMD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\[A-Za-z]*$").unwrap());
static IMAGES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(png|jpe?g|pdf|svg|eps|gif|webp)$").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z][A-Za-z0-9-]*$").unwrap());

/// The environments most documents use come first.
const COMMON: &[&str] = &[
    "itemize",
    "enumerate",
    "figure",
    "table",
    "equation",
    "align",
    "align*",
    "tabular",
    "theorem",
    "proof",
    "abstract",
];

/// What a source found: its items, and whether what is typed filters them.
pub struct Found {
    pub items: Vec<Item>,
    pub filter: bool,
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// The item of a braced list being typed: after the last `,` or `{`, without leading blanks.
fn list_item(inner: &str, pos: usize) -> (usize, String) {
    let word = inner.rsplit(',').next().unwrap_or("");
    let typed = word.trim_start();
    (pos - chars(typed), typed.to_owned())
}

/// Comma-separated sibling entries already present in the same `{...}` list (before the last `,`
/// preceding the cursor, plus after the first `,` following the cursor up to `}`).
fn comma_list_siblings(
    inner_before: &str,
    after_cursor: &str,
) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    if let Some((prev, _)) = inner_before.rsplit_once(',') {
        for part in prev.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(part.to_owned());
        }
    }
    let tail_in_brace = after_cursor.split('}').next().unwrap_or("");
    if let Some((_, rest)) = tail_in_brace.split_once(',') {
        for part in rest.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(part.to_owned());
        }
    }
    out
}

/// Fast scan of the active dirty buffer's preamble (up to `\begin{document}` or 300 lines) for
/// `\usepackage`, `\RequirePackage`, `\RequirePackageWithOptions`, and `\documentclass` (`ED-3`).
/// Any package entry whose char span overlaps `skip_span` (the item currently being typed) is
/// excluded so typing inside `\usepackage{amsmath|}` does not hide the active item itself.
pub fn buffer_loaded_packages(
    d: &Doc,
    skip_span: Option<(usize, usize)>,
) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let max_lines = d.line_count().min(300);
    // Collect preamble lines stripped of `%` comments, preserving exact char offsets.
    let mut buf = String::new();
    let mut char_offsets: Vec<usize> = Vec::new();
    for l in 0..max_lines {
        let start = d.line_start(l);
        let raw = d.line(l);
        let code = match super::commands::comment_start(&raw) {
            Some(c) => raw
                .char_indices()
                .nth(c)
                .map_or(raw.as_str(), |(b, _)| &raw[..b]),
            None => raw.as_str(),
        };
        if let Some(pos) = code.find("\\begin{document}") {
            let bs = code.as_bytes()[..pos]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            if bs % 2 == 0 {
                let prefix = &code[..pos];
                for (ci, ch) in prefix.chars().enumerate() {
                    buf.push(ch);
                    char_offsets.push(start + ci);
                }
                break;
            }
        }
        for (ci, ch) in code.chars().enumerate() {
            buf.push(ch);
            char_offsets.push(start + ci);
        }
        buf.push('\n');
        char_offsets.push(start + code.chars().count());
    }
    let chars_vec: Vec<char> = buf.chars().collect();
    let mut i = 0;
    while i < chars_vec.len() {
        if chars_vec[i] != '\\' {
            i += 1;
            continue;
        }
        let bs_before = chars_vec[..i]
            .iter()
            .rev()
            .take_while(|&&c| c == '\\')
            .count();
        if bs_before % 2 == 1 {
            i += 1;
            continue;
        }
        let name_start = i + 1;
        let mut j = name_start;
        while j < chars_vec.len() && chars_vec[j].is_ascii_alphabetic() {
            j += 1;
        }
        let name: String = chars_vec[name_start..j].iter().collect();
        i = j;
        if !matches!(
            name.as_str(),
            "usepackage"
                | "RequirePackage"
                | "RequirePackageWithOptions"
                | "documentclass"
                | "LoadClass"
                | "LoadClassWithOptions"
        ) {
            continue;
        }
        // Skip optional whitespace and `[...]` options (balanced).
        while j < chars_vec.len() && chars_vec[j].is_whitespace() {
            j += 1;
        }
        if chars_vec.get(j) == Some(&'[') {
            let mut depth = 1usize;
            j += 1;
            while j < chars_vec.len() && depth > 0 {
                if chars_vec[j] == '[' {
                    depth += 1;
                } else if chars_vec[j] == ']' {
                    depth -= 1;
                }
                j += 1;
            }
            while j < chars_vec.len() && chars_vec[j].is_whitespace() {
                j += 1;
            }
        }
        if chars_vec.get(j) != Some(&'{') {
            continue;
        }
        let arg_start = j + 1;
        let mut k = arg_start;
        while k < chars_vec.len() && chars_vec[k] != '}' && chars_vec[k] != '{' {
            k += 1;
        }
        if k >= chars_vec.len() || chars_vec[k] != '}' {
            continue;
        }
        // Split comma-separated packages with char spans so `skip_span` can exclude the item at cursor.
        let mut item_start = arg_start;
        for p in arg_start..=k {
            if p == k || chars_vec[p] == ',' {
                let mut a = item_start;
                let mut b = p;
                while a < b && chars_vec[a].is_whitespace() {
                    a += 1;
                }
                while b > a && chars_vec[b - 1].is_whitespace() {
                    b -= 1;
                }
                if a < b {
                    let doc_a = char_offsets[a];
                    let doc_b = char_offsets[b - 1] + 1;
                    let overlaps_skip = skip_span.is_some_and(|(sa, sb)| {
                        doc_a < sb && doc_b > sa || (sa == sb && sa >= doc_a && sa <= doc_b)
                    });
                    if !overlaps_skip {
                        let pkg: String = chars_vec[a..b].iter().collect();
                        out.insert(pkg);
                    }
                }
                item_start = p + 1;
            }
        }
        i = k + 1;
    }
    out
}

/// Union of project-wide `look.loaded_packages` and the active dirty buffer's preamble (`ED-3`).
/// When `skip_span` covers a package name currently being edited/re-typed in `\usepackage{...}`,
/// that exact name is excluded from `look.loaded_packages` as well so it stays selectable.
/// The buffer scan is memoized by preamble hash in `look.pkg_cache` (E-05).
fn effective_loaded_packages(
    d: &Doc,
    look: &Lookups,
    skip_span: Option<(usize, usize)>,
) -> std::collections::HashSet<String> {
    let mut loaded = cached_buffer_loaded_packages(d, look, skip_span);
    let editing_buf = skip_span
        .filter(|&(a, b)| a < b)
        .map(|(a, b)| d.slice(a, b));
    let editing = editing_buf
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    loaded.extend(
        look.loaded_packages
            .iter()
            .filter(|p| editing != Some(p.as_str()))
            .cloned(),
    );
    loaded
}

/// A hash of the text `buffer_loaded_packages` may read (up to 300 lines, stopping where it stops
/// at `\begin{document}`). A superset is fine: a changed line only causes a needless rescan, a
/// missed one would return a stale set.
fn preamble_hash(d: &Doc) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let max_lines = d.line_count().min(300);
    max_lines.hash(&mut h);
    for l in 0..max_lines {
        let slice = d.rope.line(l);
        for chunk in slice.chunks() {
            chunk.hash(&mut h);
        }
        // Mirror the scan's stop condition, so edits in the body don't invalidate the memo.
        let Some(line) = slice.as_str() else {
            continue;
        };
        let code = match super::commands::comment_start(line) {
            Some(c) => line.char_indices().nth(c).map_or(line, |(b, _)| &line[..b]),
            None => line,
        };
        if let Some(pos) = code.find("\\begin{document}") {
            let bs = code.as_bytes()[..pos]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            if bs % 2 == 0 {
                break;
            }
        }
    }
    h.finish()
}

fn cached_buffer_loaded_packages(
    d: &Doc,
    look: &Lookups,
    skip_span: Option<(usize, usize)>,
) -> std::collections::HashSet<String> {
    let hash = preamble_hash(d);
    let mut cache = look.pkg_cache.borrow_mut();
    if cache.hash != hash || cache.sets.is_empty() {
        cache.hash = hash;
        cache.sets.clear();
    }
    if let Some(set) = cache.sets.get(&skip_span) {
        return set.clone();
    }
    let set = buffer_loaded_packages(d, skip_span);
    cache.sets.insert(skip_span, set.clone());
    set
}

/// True when char column `col` on `line` lies inside an unclosed inline verbatim body
/// (`\verb`, `\Verb`, `\lstinline`, `\mintinline`, `\path`, `ED-1`).
#[cfg(test)]
pub fn is_inline_verbatim(line: &str, col: usize) -> bool {
    let byte_end = line.char_indices().nth(col).map_or(line.len(), |(b, _)| b);
    super::highlight::in_inline_verbatim(&line[..byte_end])
}

/// Fallback verbatim-line check when a caller does not pass `ed.hl.is_verbatim_line(d, n)`.
#[cfg(test)]
fn is_verbatim_fallback(d: &Doc, line: usize) -> bool {
    super::envs::open_env_at(d, d.line_start(line))
        .is_some_and(|t| super::commands::VERBATIM.contains(&t.name.as_str()))
}

/// True when completion and LSP requests should be suppressed at `pos` (`ED-1`): inside `%`
/// comments, inline verbatim bodies, or verbatim environments — while still allowing `\end{`
/// inside verbatim blocks so users can close them.
#[cfg(test)]
pub fn is_suppressed(d: &Doc, pos: usize, in_verbatim: bool) -> bool {
    let n = d.line_of(pos);
    let before = d.slice(d.line_start(n), pos);
    if in_verbatim {
        return !before.trim_start().starts_with("\\end{");
    }
    let (in_comment, in_inline) = super::highlight::scan_before_cursor(&before);
    in_comment || in_inline
}

/// The local completions at `pos` (latexCompletions). `explicit` is Ctrl-Space.
/// Computes `in_verbatim` from cached `envs::tokens`; prefer [`latex_with_verbatim`] when a
/// [`super::highlight::Highlighter`] is already available.
#[cfg(test)]
pub fn latex(d: &Doc, pos: usize, look: &Lookups, explicit: bool) -> Option<Found> {
    let in_verbatim = is_verbatim_fallback(d, d.line_of(pos));
    latex_with_verbatim(d, pos, look, explicit, in_verbatim)
}

/// Local completions at `pos` given `in_verbatim` from `ed.hl.is_verbatim_line(&ed.doc, n)` (`ED-1`).
pub fn latex_with_verbatim(
    d: &Doc,
    pos: usize,
    look: &Lookups,
    explicit: bool,
    in_verbatim: bool,
) -> Option<Found> {
    let n = d.line_of(pos);
    let start = d.line_start(n);
    let before = d.slice(start, pos);
    if in_verbatim {
        if !before.trim_start().starts_with("\\end{") {
            return None;
        }
    } else {
        let (in_comment, in_inline) = super::highlight::scan_before_cursor(&before);
        if in_comment || in_inline {
            return None;
        }
    }
    let after = d.slice(pos, d.line_end(n));
    let at = |items: Vec<Item>, from: usize, to: usize| -> Vec<Item> {
        items
            .into_iter()
            .map(|mut i| {
                i.from = from;
                i.to = to;
                i
            })
            .collect()
    };

    if let Some(m) = ENV.captures(&before) {
        let kind = m[1].to_owned();
        let typed = &m[2];
        let from = pos - chars(typed);
        // The rest of the name after the cursor goes too: `\begin{al|ign}` becomes one name.
        let tail: String = after
            .chars()
            .take_while(|c| c.is_alphabetic() || *c == '*')
            .collect();
        let has_close = after[tail.len()..].starts_with('}');
        // `\end{`: the innermost environment still open comes first (name-aware, `ED-6`).
        let open = (kind == "end")
            .then(|| super::envs::open_env_at(d, from.saturating_sub(5)).map(|t| t.name))
            .flatten();
        // Renaming an environment that already has its matching `\end`: only the name changes (`BUG-033`).
        let paired = kind == "begin"
            && super::envs::tokens(d)
                .iter()
                .any(|t| t.begin && t.partner.is_some() && pos >= t.from && pos <= t.to);
        let plain = kind == "end" || paired;
        // ED-9: preserve an existing `}` when `plain` is true so `envs::paired_edit` sees `c.to <= t.to`.
        let preserve_close = plain && has_close;
        let to = pos + chars(&tail) + usize::from(has_close && !preserve_close);
        let plain_text = |name: &str| {
            if preserve_close {
                name.to_owned()
            } else {
                format!("{name}}}")
            }
        };
        let loaded = effective_loaded_packages(d, look, None);
        let pkg_boost = |pkg: Option<&str>| -> i32 {
            if pkg.is_none_or(|p| loaded.contains(p)) {
                8
            } else {
                0
            }
        };
        let mut items: Vec<Item> = environments()
            .iter()
            .map(|e| {
                let apply = if plain {
                    Apply::Text(plain_text(e.name).into())
                } else {
                    Apply::Snippet(env_snippet(e).into())
                };
                let base_boost = if open.as_deref() == Some(e.name) {
                    30
                } else if COMMON.contains(&e.name) {
                    12 + pkg_boost(e.pkg)
                } else {
                    10 + pkg_boost(e.pkg)
                };
                let mut it = Item::new(e.name, Kind::Class, apply)
                    .detail(e.detail)
                    .boost(base_boost);
                if !plain {
                    it.pkg = e.pkg.map(Arc::from);
                }
                it
            })
            .collect();
        // Also names already used in this document (from the cached environment token list).
        let mut used: std::collections::HashSet<String> =
            environments().iter().map(|e| e.name.to_owned()).collect();
        for tok in super::envs::tokens(d).iter() {
            if tok.begin && used.insert(tok.name.clone()) {
                let apply = if plain {
                    Apply::Text(plain_text(&tok.name).into())
                } else {
                    Apply::Snippet(format!("{0}}}\n\t${{}}\n\\end{{{0}}}", tok.name).into())
                };
                let boost = if open.as_deref() == Some(tok.name.as_str()) {
                    30
                } else {
                    8
                };
                items.push(
                    Item::new(tok.name.as_str(), Kind::Class, apply)
                        .detail("used here")
                        .boost(boost),
                );
            }
        }
        // Environments of other packages (minted, algorithm, tcolorbox…), below the common ones.
        for (name, pkg) in lemmata_log::packages::environments() {
            if !used.insert((*name).to_owned()) {
                continue;
            }
            let apply = if plain {
                Apply::Text(plain_text(name).into())
            } else {
                Apply::Snippet(format!("{name}}}\n\t${{}}\n\\end{{{name}}}").into())
            };
            let mut it = Item::new(*name, Kind::Class, apply)
                .detail(*pkg)
                .boost(8 + pkg_boost(Some(*pkg)));
            if !plain {
                it.pkg = Some(Arc::from(*pkg));
            }
            items.push(it);
        }
        return Some(Found {
            items: at(items, from, to),
            filter: true,
        });
    }

    // Inside verbatim blocks only `\end{` environment completion is allowed (`ED-1`).
    if in_verbatim {
        return None;
    }

    if let Some(m) = REF
        .captures(&before)
        .filter(|m| m.get(2).is_none() || m[1].ends_with("range"))
        .filter(|_| !NOT_REF.is_match(&before))
    {
        let cmd = &m[1];
        let inner = &m[3];
        let (from, typed) = list_item(inner, pos);
        let tail = after
            .chars()
            .take_while(|c| !matches!(c, ',' | '}' | '{') && !c.is_whitespace())
            .count();
        let to = pos + tail;
        let present = comma_list_siblings(inner, &after);
        let is_eqref = cmd == "eqref";
        let items = look
            .labels
            .iter()
            .filter(|l| !present.contains(&l.label))
            .map(|l| {
                let mut it = Item::new(
                    l.label.as_str(),
                    Kind::Constant,
                    Apply::Text(l.label.as_str().into()),
                )
                .detail(format!("{}:{}", l.file, l.line));
                if is_eqref && math::MATH_ENVS.contains(&l.env.as_str()) {
                    it.boost += 40;
                }
                it.info = (!l.context.is_empty()).then(|| l.context.as_str().into());
                it
            })
            .collect();
        return Some(Found {
            items: at(items, from, to),
            filter: !typed.is_empty() || explicit,
        });
    }

    if let Some(m) = CITE.captures(&before).filter(|m| !not_a_cite(&m[1])) {
        let inner = &m[2];
        let (from, _) = list_item(inner, pos);
        let tail = after
            .chars()
            .take_while(|c| !matches!(c, ',' | '}' | '{') && !c.is_whitespace())
            .count();
        let to = pos + tail;
        let present = comma_list_siblings(inner, &after);
        let items = look
            .cites
            .iter()
            .filter(|e| !present.contains(&e.key))
            .map(|e| {
                let first = e.authors.split(" and ").next().unwrap_or("");
                let detail = [first, e.year.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut it = Item::new(
                    e.key.as_str(),
                    Kind::Text,
                    Apply::Text(e.key.as_str().into()),
                )
                .detail(detail);
                it.info = (!e.title.is_empty()).then(|| e.title.as_str().into());
                it
            })
            .collect();
        return Some(Found {
            items: at(items, from, to),
            filter: true,
        });
    }

    if let Some(m) = FILE.captures(&before) {
        let cmd = m[1].to_owned();
        let inner = &m[2];
        let is_bib = matches!(cmd.as_str(), "bibliography" | "addbibresource");
        // Both bib commands take comma lists: complete the item being typed.
        let from = if is_bib {
            list_item(inner, pos).0
        } else {
            pos - chars(inner)
        };
        // ED-2: stop only at `}` (and `,` for bib commands) when closed so spaces in filenames
        // replace cleanly; on an unclosed brace, stop before whitespace so trailing prose survives.
        let closed = after.contains('}');
        let tail = after
            .chars()
            .take_while(|c| {
                if closed {
                    *c != '}' && (!is_bib || *c != ',')
                } else {
                    !matches!(c, ',' | '}' | '{') && !c.is_whitespace()
                }
            })
            .count();
        let to = pos + tail;
        let present = if is_bib {
            comma_list_siblings(inner, &after)
        } else {
            std::collections::HashSet::new()
        };
        let items = look
            .files
            .iter()
            .filter(|f| match cmd.as_str() {
                "includegraphics" => IMAGES.is_match(f),
                "bibliography" | "addbibresource" => f.ends_with(".bib"),
                "includepdf" => f.ends_with(".pdf"),
                _ => f.ends_with(".tex"),
            })
            .filter_map(|f| {
                let label = match cmd.as_str() {
                    "input" | "include" | "subfile" => f.strip_suffix(".tex").unwrap_or(f),
                    "bibliography" => f.strip_suffix(".bib").unwrap_or(f),
                    _ => f,
                };
                if is_bib
                    && (present.contains(label)
                        || present.contains(f.as_str())
                        || present.contains(f.strip_suffix(".bib").unwrap_or(f)))
                {
                    return None;
                }
                Some(Item::new(label, Kind::File, Apply::Text(label.into())))
            })
            .collect();
        return Some(Found {
            items: at(items, from, to),
            filter: true,
        });
    }

    let langs = if let Some(m) = MINTED_LANG.captures(&before) {
        Some((m.get(1).unwrap().as_str().to_owned(), true))
    } else {
        LST_LANG
            .captures(&before)
            .map(|m| (m.get(1).unwrap().as_str().to_owned(), false))
    };
    if let Some((typed, minted)) = langs {
        let tail = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-'))
            .count();
        let items = CODE_LANGUAGES
            .iter()
            .filter_map(|(shown, lexer, lst)| {
                let name = if minted { Some(*lexer) } else { *lst }?;
                Some(Item::new(name, Kind::Constant, Apply::Text(name.into())).detail(*shown))
            })
            .collect();
        return Some(Found {
            items: at(items, pos - chars(&typed), pos + tail),
            filter: true,
        });
    }

    if let Some(m) = PKG.captures(&before) {
        let inner = &m[1];
        let (from, _) = list_item(inner, pos);
        let tail = after
            .chars()
            .take_while(|c| !matches!(c, ',' | '}' | '{') && !c.is_whitespace())
            .count();
        let to = pos + tail;
        let present = comma_list_siblings(inner, &after);
        let loaded = effective_loaded_packages(d, look, Some((from, to)));
        let items = look
            .packages
            .iter()
            .filter(|n| !present.contains(n.as_str()) && !loaded.contains(n.as_str()))
            .map(|n| Item::new(n.as_str(), Kind::Namespace, Apply::Text(n.as_str().into())))
            .collect();
        return Some(Found {
            items: at(items, from, to),
            filter: true,
        });
    }

    // Commands.
    if let Some(c) = CMD.find(&before)
        && (chars(c.as_str()) > 1 || explicit)
    {
        let from = pos - chars(c.as_str());
        let tail = after
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .count();
        let to = pos + tail;
        let in_math = math::in_math(d, pos);
        let loaded = effective_loaded_packages(d, look, None);
        let mut items = if in_math {
            let mut v = MATH_BASE.clone();
            for it in &mut v {
                it.boost = 20;
            }
            v.extend(TEXT_BASE_MATH.iter().cloned());
            v
        } else {
            let mut v = MATH_BASE.clone();
            for it in &mut v {
                it.boost = -40;
            }
            v.extend(TEXT_BASE.iter().cloned());
            v
        };
        // ED-3: boost commands whose package is built-in (`None`) or already loaded by `+8`.
        for it in &mut items {
            if it.pkg.as_deref().is_none_or(|p| loaded.contains(p)) {
                it.boost += 8;
            }
        }
        // `\end{name}` for the innermost unclosed environment open before the cursor (`ED-1`, `ED-6`, `BUG-033`).
        // Only walk open environments when explicitly invoked or typing `\e...`, skipping `"document"`
        // unless it is the sole open environment.
        if explicit || c.as_str().starts_with("\\e") || c.as_str().starts_with("\\E") {
            let open = super::envs::open_envs_at(d, pos);
            let target = open
                .iter()
                .rev()
                .find(|t| t.partner.is_none() && t.name != "document")
                .or_else(|| (open.len() == 1 && open[0].partner.is_none()).then(|| &open[0]));
            if let Some(t) = target {
                items.push(
                    Item::new(
                        format!("\\end{{{}}}", t.name),
                        Kind::Class,
                        Apply::Text(format!("\\end{{{}}}", t.name).into()),
                    )
                    .detail("close the open environment")
                    .boost(30),
                );
            }
        }
        return Some(Found {
            items: at(items, from, to),
            filter: true,
        });
    }
    None
}

/// The user's snippets for a typed trigger (snippetCompletions).
#[cfg(test)]
pub fn snippets(d: &Doc, pos: usize, look: &Lookups) -> Option<Found> {
    let in_verbatim = is_verbatim_fallback(d, d.line_of(pos));
    snippets_with_verbatim(d, pos, look, in_verbatim)
}

/// User snippets at `pos` given `in_verbatim` from `ed.hl.is_verbatim_line(&ed.doc, n)` (`ED-1`).
pub fn snippets_with_verbatim(
    d: &Doc,
    pos: usize,
    look: &Lookups,
    in_verbatim: bool,
) -> Option<Found> {
    if in_verbatim {
        return None;
    }
    let n = d.line_of(pos);
    let before = d.slice(d.line_start(n), pos);
    let (in_comment, in_inline) = super::highlight::scan_before_cursor(&before);
    if in_comment || in_inline {
        return None;
    }
    let word = WORD.find(&before)?;
    let from = pos - chars(word.as_str());
    // Only a word on its own: not a command name, nor inside a path, a key list or a label.
    let prefix = &before[..word.start()];
    if !(prefix.is_empty() || prefix.ends_with(char::is_whitespace))
        || [&*ENV, &*REF, &*CITE, &*FILE, &*PKG]
            .iter()
            .any(|r| r.is_match(&before))
    {
        return None;
    }
    let hits = match_snippets(&look.snippets, word.as_str());
    if hits.is_empty() {
        return None;
    }
    let items = hits
        .into_iter()
        .map(|s| {
            let mut it = Item::new(
                s.trigger.as_str(),
                Kind::Text,
                Apply::Snippet(s.body.as_str().into()),
            )
            .detail(if s.description.is_empty() {
                Arc::from("snippet")
            } else {
                Arc::from(s.description.as_str())
            })
            .boost(99);
            static PLACEHOLDER: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"\$\{[^}]*\}").unwrap());
            it.info = Some(PLACEHOLDER.replace_all(&s.body, "…").into_owned().into());
            it.from = from;
            it.to = pos;
            it
        })
        .collect();
    Some(Found {
        items,
        filter: true,
    })
}

/// Triggers are letters, digits and dashes, starting with a letter.
pub fn valid_trigger(t: &str) -> bool {
    static R: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9-]{1,23}$").unwrap());
    R.is_match(t)
}

/// Snippets whose trigger starts with what was typed (two letters at least), shortest first.
pub fn match_snippets<'a>(all: &'a [Snippet], typed: &str) -> Vec<&'a Snippet> {
    if typed.chars().count() < 2 {
        return Vec::new();
    }
    let t = typed.to_lowercase();
    let mut v: Vec<&Snippet> = all
        .iter()
        .filter(|s| {
            valid_trigger(&s.trigger)
                && !s.body.is_empty()
                && s.trigger.to_lowercase().starts_with(&t)
        })
        .collect();
    v.sort_by(|a, b| {
        a.trigger
            .len()
            .cmp(&b.trigger.len())
            .then_with(|| a.trigger.cmp(&b.trigger))
    });
    v
}

/// Whether the language server should be asked for commands here: a command being typed, and none
/// of the contexts the local source answers itself (lspCommandCompletions).
#[cfg(test)]
pub fn wants_server(d: &Doc, pos: usize, explicit: bool) -> bool {
    let in_verbatim = is_verbatim_fallback(d, d.line_of(pos));
    wants_server_with_verbatim(d, pos, explicit, in_verbatim)
}

/// Whether the language server should be asked for commands at `pos`, given `in_verbatim` from
/// `ed.hl.is_verbatim_line(&ed.doc, n)` (`ED-1`).
pub fn wants_server_with_verbatim(d: &Doc, pos: usize, explicit: bool, in_verbatim: bool) -> bool {
    if in_verbatim {
        return false;
    }
    let n = d.line_of(pos);
    let before = d.slice(d.line_start(n), pos);
    let (in_comment, in_inline) = super::highlight::scan_before_cursor(&before);
    if in_comment || in_inline {
        return false;
    }
    let Some(c) = CMD.find(&before) else {
        return false;
    };
    if chars(c.as_str()) < 2 && !explicit {
        return false;
    }
    ![
        &*ENV,
        &*REF,
        &*CITE,
        &*FILE,
        &*PKG,
        &*MINTED_LANG,
        &*LST_LANG,
    ]
    .iter()
    .any(|r| r.is_match(&before))
}

/// texlab's command items, minus those the local list has (its labels come without the backslash).
pub fn server_items(names: &[crate::lsp::CompletionItem], from: usize, to: usize) -> Vec<Item> {
    names
        .iter()
        .filter(|i| !LOCAL_CMD_SET.contains(i.label.trim_start_matches('\\')))
        .map(|i| {
            let bare = i.label.trim_start_matches('\\').to_owned();
            let insert = i
                .insert_text
                .as_deref()
                .map(|t| t.trim_start_matches('\\').to_owned())
                .unwrap_or_else(|| bare.clone());
            let kind = match i.kind {
                Some(2..=4) => Kind::Function,
                Some(5..=8) => Kind::Class,
                Some(9) => Kind::Namespace,
                Some(14) => Kind::Keyword,
                Some(17 | 19) => Kind::File,
                Some(21) => Kind::Constant,
                Some(1) => Kind::Text,
                _ => Kind::Function,
            };
            let filter_key = i
                .filter_text
                .as_deref()
                .map(|t| t.trim_start_matches('\\').to_owned())
                .unwrap_or_else(|| bare.clone());
            let apply = if i.is_snippet {
                Apply::LspSnippet(insert.into())
            } else {
                Apply::Text(insert.into())
            };
            let mut it = Item::new(filter_key, kind, apply);
            it.display = Some(format!("\\{bare}").into());
            it.detail = i.detail.clone().map(Arc::from);
            it.info = i.documentation.clone().map(Arc::from);
            it.from = from;
            it.to = to;
            it
        })
        .collect()
}

// ── Matching (CodeMirror's FuzzyMatcher) ───────────────────────────────────

const GAP: i32 = -1100;
const NOT_START: i32 = -700;
const CASE_FOLD: i32 = -200;
const BY_WORD: i32 = -100;
const NOT_FULL: i32 = -100;

/// Precomputed pattern buffers hoisted outside the per-item scoring loop (`BUG-120`).
struct FuzzyPattern {
    raw: Vec<char>,
    lower: Vec<char>,
}

impl FuzzyPattern {
    fn new(pattern: &str) -> Self {
        let raw: Vec<char> = pattern.chars().collect();
        let lower: Vec<char> = raw
            .iter()
            .map(|c| c.to_lowercase().next().unwrap_or(*c))
            .collect();
        Self { raw, lower }
    }

    /// `l`/`ll` are caller-owned scratch buffers (cleared here): reusing them keeps this
    /// allocation-free across the hundreds of candidates ranked per keystroke (E-06).
    fn match_label(
        &self,
        label: &str,
        l: &mut Vec<char>,
        ll: &mut Vec<char>,
    ) -> Option<(i32, Vec<usize>)> {
        let p = &self.raw;
        let pl = &self.lower;
        if p.is_empty() {
            return Some((NOT_FULL, Vec::new()));
        }
        l.clear();
        l.extend(label.chars());
        if l.len() < p.len() {
            return None;
        }
        let full = |score: i32| {
            if l.len() == p.len() {
                score
            } else {
                score + NOT_FULL
            }
        };
        if l.starts_with(p) {
            return Some((full(0), (0..p.len()).collect()));
        }
        ll.clear();
        ll.extend(l.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)));
        if ll.starts_with(pl) {
            return Some((full(CASE_FOLD), (0..p.len()).collect()));
        }
        // Each pattern char at the start of a word ("tc" in "textcolor" doesn't, "tC" in "textColor" does).
        let word_start = |i: usize| {
            i == 0
                || (l[i].is_uppercase() && !l[i - 1].is_uppercase())
                || (!l[i - 1].is_alphanumeric() && l[i].is_alphanumeric())
        };
        let mut by_word = Vec::new();
        let mut k = 0;
        for (i, c) in ll.iter().enumerate() {
            if k < pl.len() && *c == pl[k] && word_start(i) {
                by_word.push(i);
                k += 1;
            }
        }
        if k == pl.len() {
            let fold = if by_word.iter().zip(p).all(|(i, c)| l[*i] == *c) {
                0
            } else {
                CASE_FOLD
            };
            return Some((BY_WORD + fold + NOT_FULL, by_word));
        }
        // A substring somewhere.
        if let Some(at) = (0..=ll.len() - pl.len()).find(|&i| ll[i..i + pl.len()] == pl[..]) {
            let fold = if l[at..at + p.len()] == p[..] {
                0
            } else {
                CASE_FOLD
            };
            return Some((NOT_START + fold + NOT_FULL, (at..at + p.len()).collect()));
        }
        // The chars in order, with gaps.
        let mut hits = Vec::new();
        let mut k = 0;
        for (i, c) in ll.iter().enumerate() {
            if k < pl.len() && *c == pl[k] {
                hits.push(i);
                k += 1;
            }
        }
        (k == pl.len()).then_some((GAP + CASE_FOLD + NOT_FULL, hits))
    }
}

/// How well `pattern` matches `label`, and which chars matched; None when it doesn't.
#[cfg(test)]
pub fn fuzzy(pattern: &str, label: &str) -> Option<(i32, Vec<usize>)> {
    let (mut l, mut ll) = (Vec::new(), Vec::new());
    FuzzyPattern::new(pattern).match_label(label, &mut l, &mut ll)
}

/// Zero-alloc ASCII case-insensitive substring check, falling back to Unicode lowercasing.
fn contains_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let nb = needle_lower.as_bytes();
        haystack
            .as_bytes()
            .windows(nb.len())
            .any(|w| w.eq_ignore_ascii_case(nb))
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

/// Filters and ranks what the sources found against what is typed, best first.
pub fn rank(d: &Doc, found: Vec<Found>) -> Vec<(Item, Vec<usize>)> {
    let head = d.selection.main().head;
    let mut out: Vec<(i32, Item, Vec<usize>)> = Vec::new();
    // Hoist typed pattern + lowercased buffer outside the per-item scoring loop (`BUG-120`).
    let mut cached_from: Option<usize> = None;
    let mut pattern = FuzzyPattern::new("");
    let mut typed_lower = String::new();
    let mut typed_chars = 0usize;
    // Scratch buffers for `match_label`, reused across every candidate (E-06).
    let mut l_buf: Vec<char> = Vec::new();
    let mut ll_buf: Vec<char> = Vec::new();
    for f in found {
        if !f.filter {
            for it in f.items {
                out.push((it.boost, it, Vec::new()));
            }
            continue;
        }
        for it in f.items {
            if cached_from != Some(it.from) {
                let typed = d.slice(it.from, head);
                pattern = FuzzyPattern::new(&typed);
                typed_lower = typed.to_lowercase();
                typed_chars = pattern.raw.len();
                cached_from = Some(it.from);
            }
            // texlab's items store the bare command in `it.label` and `\<cmd>` in `it.display`.
            if let Some((score, mut hits)) = pattern.match_label(&it.label, &mut l_buf, &mut ll_buf)
            {
                if it.display.is_some() {
                    hits.iter_mut().for_each(|h| *h += 1);
                }
                out.push((score + it.boost, it, hits));
            } else if it.kind == Kind::Text
                && matches!(it.apply, Apply::Text(_))
                && typed_chars >= 2
                && [&it.detail, &it.info]
                    .into_iter()
                    .flatten()
                    .any(|s| contains_ignore_case(s, &typed_lower))
            {
                // A citation by its author or title (opaque keys), below every match on the key.
                out.push((-5000 + it.boost, it, Vec::new()));
            }
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.label.cmp(&b.1.label)));
    out.into_iter().map(|(_, i, h)| (i, h)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look() -> Lookups {
        Lookups {
            labels: vec![lemmata_project::extras::Label {
                label: "sec:intro".into(),
                file: "main.tex".into(),
                line: 3,
                context: "\\section{Intro}".into(),
                env: "section".into(),
                snippet: "Intro".into(),
                graphic: String::new(),
            }],
            cites: vec![lemmata_bib::Entry {
                key: "knuth1984".into(),
                kind: "book".into(),
                title: "The TeXbook".into(),
                authors: "Knuth, Donald and X".into(),
                names: "Knuth, Donald and X".into(),
                year: "1984".into(),
                file: "refs.bib".into(),
                line: 1,
            }],
            packages: vec!["amsmath".into(), "graphicx".into()],
            loaded_packages: Default::default(),
            files: vec![
                "main.tex".into(),
                "chapters/a.tex".into(),
                "figures/plot.png".into(),
                "refs.bib".into(),
            ],
            graphicspaths: Vec::new(),
            snippets: vec![
                Snippet {
                    trigger: "fig".into(),
                    body: "\\begin{figure}\n${}\n\\end{figure}".into(),
                    description: "A figure".into(),
                },
                Snippet {
                    trigger: "figs".into(),
                    body: "x".into(),
                    description: String::new(),
                },
                Snippet {
                    trigger: "thm".into(),
                    body: "\\begin{theorem}${}\\end{theorem}".into(),
                    description: "Theorem".into(),
                },
                Snippet {
                    trigger: "bad trigger".into(),
                    body: "x".into(),
                    description: String::new(),
                },
            ],
            generation: 0,
            root: Default::default(),
            trusted: false,
            server: None,
            hover: None,
            code_actions: None,
            pkg_cache: Default::default(),
        }
    }

    fn complete(doc: &str, pos: Option<usize>) -> Option<Found> {
        let mut d = Doc::new(doc);
        let pos = pos.unwrap_or(d.len());
        d.selection = super::super::buffer::Selection::cursor(pos);
        latex(&d, pos, &look(), false)
    }
    fn labels(f: &Option<Found>) -> Vec<String> {
        f.as_ref()
            .map(|f| f.items.iter().map(|i| i.label.to_string()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn code_languages_after_minted_and_listings() {
        let l = labels(&complete("\\begin{minted}{py", None));
        assert!(l.contains(&"python".into()) && l.contains(&"rust".into()));
        let l = labels(&complete("\\mintinline[fontsize=\\small]{", None));
        assert!(l.contains(&"cpp".into()));
        let l = labels(&complete("\\begin{lstlisting}[caption=x, language=", None));
        assert!(l.contains(&"Python".into()) && !l.contains(&"Rust".into()));
        assert_eq!(
            code_block("Python", false).0,
            "\\begin{lstlisting}[language=Python]\n${}\n\\end{lstlisting}"
        );
        assert_eq!(
            code_block("Rust", false).0,
            "\\begin{lstlisting}\n${}\n\\end{lstlisting}"
        );
        assert_eq!(
            code_block("Rust", true),
            ("\\begin{minted}{rust}\n${}\n\\end{minted}".into(), "minted")
        );
    }

    #[test]
    fn package_environments_are_offered_with_their_package() {
        let r = complete("\\begin{}", Some(7));
        let items = &r.as_ref().unwrap().items;
        let find = |n: &str| items.iter().find(|i| &*i.label == n).unwrap();
        assert_eq!(find("minted").pkg.as_deref(), Some("minted"));
        assert_eq!(find("tcolorbox").pkg.as_deref(), Some("tcolorbox"));
        assert_eq!(find("algorithm").detail.as_deref(), Some("algorithm"));
        assert_eq!(items.iter().filter(|i| &*i.label == "minted").count(), 1);
    }

    // completions.test.ts
    #[test]
    fn environments_after_begin() {
        let r = complete("\\begin{ite}", Some(10));
        assert!(labels(&r).contains(&"itemize".into()));
        let it = r
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find(|i| &*i.label == "itemize")
            .unwrap();
        assert_eq!(
            (it.from, it.to),
            (7, 11),
            "swallows the }} that closeBrackets added"
        );
        let r = complete("\\begin{ite}\nx\n\\end{ite}", Some(10));
        let itemize = r
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find(|i| &*i.label == "itemize")
            .unwrap();
        // ED-9: paired rename preserves `}` so `envs::paired_edit` keeps `c.to <= t.to`.
        assert_eq!((itemize.from, itemize.to), (7, 10));
        assert_eq!(itemize.apply, Apply::Text("itemize".into()));
        let r = complete("\\end{al", Some(7));
        assert!(matches!(
            r.unwrap()
                .items
                .iter()
                .find(|i| &*i.label == "align")
                .unwrap()
                .apply,
            Apply::Text(_)
        ));
        assert!(
            labels(&complete(
                "\\begin{myenv}\\end{myenv}\n\\begin{my",
                Some(33)
            ))
            .contains(&"myenv".into())
        );
    }

    #[test]
    fn begin_and_closing_the_open_environment() {
        let r = complete("\\be", None);
        let l = labels(&r);
        assert!(l.contains(&"\\begin".into()) && !l.iter().any(|x| x.starts_with("\\begin{")));
        let r = complete("\\begin{document}\n\\begin{itemize}\n\\item a\n\\en", None);
        assert!(labels(&r).contains(&"\\end{itemize}".into()));
        assert!(!labels(&r).contains(&"\\end{document}".into()));
        assert!(
            !labels(&complete("\\begin{a}\\end{a}\n\\en", None))
                .iter()
                .any(|l| l.starts_with("\\end{"))
        );
    }

    #[test]
    fn completion_spans_and_contexts() {
        // \end{ ranks the open environment first.
        let r = complete("\\begin{proof}\nx\n\\end{", None).unwrap();
        let top = r.items.iter().max_by_key(|i| i.boost).unwrap();
        assert_eq!(&*top.label, "proof");
        // The rest of the name after the cursor is replaced too.
        let r = complete("\\begin{alxign}", Some(9)).unwrap();
        let it = r.items.iter().find(|i| &*i.label == "align").unwrap();
        assert_eq!((it.from, it.to), (7, 14));
        // \href takes a URL, not a label.
        assert!(!labels(&complete("\\href{s", None)).contains(&"sec:intro".into()));
        // Comma lists in \bibliography complete their last item.
        let r = complete("\\bibliography{refs1,re", None).unwrap();
        assert_eq!(r.items[0].from, 20);
        // Snippets stay out of paths, key lists and comments.
        let l = look();
        for text in ["\\includegraphics{figures/fi", "\\cite{a,fi", "% fi"] {
            let d = Doc::new(text);
            assert!(snippets(&d, d.len(), &l).is_none(), "{text}");
        }
        let d = Doc::new("x fi");
        assert!(snippets(&d, d.len(), &l).is_some());
    }

    #[test]
    fn tables_start_with_a_header_and_sample_rows() {
        let table = env_snippet(environments().iter().find(|e| e.name == "table").unwrap());
        assert!(table.contains("table}[${htbp}]"));
        assert!(table.contains("\\end{tabular}\n\t\\caption{${Caption}}\n\t\\label{tab:${label}}"));
        assert!(table.contains("\t\t${Header 1} & ${Header 2} & ${Header 3}"));
        assert!(table.ends_with("\\end{table}"));
        let tabular = env_snippet(environments().iter().find(|e| e.name == "tabular").unwrap());
        assert!(
            tabular.contains("tabular}{${lll}}")
                && tabular.contains("\t${Cell 1.1} & ${Cell 1.2} & ${Cell 1.3}")
        );
    }

    #[test]
    fn labels_cites_files_and_packages() {
        assert_eq!(labels(&complete("See \\ref{", None)), ["sec:intro"]);
        let r = complete("\\parencite[p.~3]{kn", None).unwrap();
        assert_eq!(r.items[0].detail.as_deref(), Some("Knuth, Donald 1984"));
        assert_eq!(r.items[0].info.as_deref(), Some("The TeXbook"));
        assert_eq!(labels(&complete("\\input{", None)), ["main", "chapters/a"]);
        assert_eq!(
            labels(&complete("\\includegraphics[width=3cm]{", None)),
            ["figures/plot.png"]
        );
        assert_eq!(labels(&complete("\\addbibresource{", None)), ["refs.bib"]);
        assert_eq!(
            labels(&complete("\\usepackage[utf8]{", None)),
            ["amsmath", "graphicx"]
        );
        assert!(complete("hello wor", None).is_none());
    }

    #[test]
    fn ref_and_cite_completion_only_where_a_label_or_key_goes() {
        let has = |doc: &str, l: &str| labels(&complete(doc, None)).contains(&l.to_string());
        for doc in ["\\preface{", "\\refname{", "\\renewcommand\\refname{Lit"] {
            assert!(!has(doc, "sec:intro"), "{doc}");
        }
        for doc in ["\\ref {", "\\crefrange{sec:a}{", "\\Cref*{"] {
            assert!(has(doc, "sec:intro"), "{doc}");
        }
        for doc in [
            "\\setcitestyle{",
            "\\citestyle{",
            "\\defcitealias{",
            "\\citetext{",
        ] {
            assert!(!has(doc, "knuth1984"), "{doc}");
        }
        for doc in [
            "\\cite [p.~1]{",
            "\\cite {",
            "\\parencites[pre]{a}[post]{",
            "\\cites{a}{",
            "\\parencites(see)()[p.~2]{",
        ] {
            assert!(has(doc, "knuth1984"), "{doc}");
        }
    }

    /// An opaque key is still found by what the entry shows beside it.
    #[test]
    fn a_citation_is_found_by_author_or_title() {
        let ranked = |doc: &str| {
            let mut d = Doc::new(doc);
            d.selection = super::super::buffer::Selection::cursor(d.len());
            let found = latex(&d, d.len(), &look(), false).unwrap();
            rank(&d, vec![found])
                .into_iter()
                .map(|(i, _)| i.label.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(ranked("\\cite{knuth"), ["knuth1984"]);
        assert_eq!(ranked("\\cite{texb"), ["knuth1984"]);
        assert_eq!(ranked("\\cite{donald"), ["knuth1984"]);
        assert!(ranked("\\cite{zzz").is_empty());
    }

    #[test]
    fn maths_first_in_maths_and_text_commands_first_in_prose() {
        let boost = |f: &Option<Found>, l: &str| {
            f.as_ref()
                .unwrap()
                .items
                .iter()
                .find(|i| &*i.label == l)
                .unwrap()
                .boost
        };
        let inside = complete("Let $x = \\al", None);
        let prose = complete("Let us write \\al", None);
        assert!(boost(&inside, "\\alpha") > boost(&inside, "\\section"));
        assert!(boost(&prose, "\\alpha") < 0 && boost(&prose, "\\section") > 0);
        let r = complete("$\\fra", None).unwrap();
        let frac = r.items.iter().find(|i| &*i.label == "\\frac").unwrap();
        assert_eq!(frac.preview.as_deref(), Some("\\frac{a}{b}"));
        assert_eq!(frac.apply, Apply::Snippet("\\frac{${}}{${}}".into()));
        assert!(math_items().len() > 150);
    }

    #[test]
    fn server_commands_skip_local_ones_and_lists() {
        let mk =
            |label: &str, is_snippet: bool, insert_text: Option<&str>| crate::lsp::CompletionItem {
                label: label.into(),
                detail: None,
                documentation: None,
                insert_text: insert_text.map(str::to_owned),
                filter_text: None,
                kind: None,
                is_snippet,
            };
        let items = server_items(
            &[
                mk("section", false, None),
                mk("sectionmark", false, None),
                mk("myfunc", true, Some("myfunc{${1:a}}{${2:b}}$0")),
            ],
            1,
            4,
        );
        assert_eq!(
            items.iter().map(|i| i.label.as_ref()).collect::<Vec<_>>(),
            ["sectionmark", "myfunc"]
        );
        assert_eq!(items[0].display.as_deref(), Some("\\sectionmark"));
        assert_eq!(items[0].apply, Apply::Text("sectionmark".into()));
        assert_eq!(
            items[1].apply,
            Apply::LspSnippet("myfunc{${1:a}}{${2:b}}$0".into())
        );
        for doc in ["\\begin{al", "\\ref{a\\b", "hello"] {
            assert!(!wants_server(&Doc::new(doc), doc.len(), false), "{doc}");
        }
        assert!(wants_server(&Doc::new("\\sec"), 4, false));
    }

    #[test]
    fn ed2_context_specific_tail_replacement() {
        // CMD: replaces trailing ASCII letters after cursor.
        let r = complete("\\secxyz{Title}", Some(4)).unwrap();
        let sec = r.items.iter().find(|i| &*i.label == "\\section").unwrap();
        assert_eq!((sec.from, sec.to), (0, 7));

        // REF: stops at `,` or `}`.
        let r = complete("\\ref{sec:inxxx,other}", Some(11)).unwrap();
        let it = r.items.iter().find(|i| &*i.label == "sec:intro").unwrap();
        assert_eq!((it.from, it.to), (5, 14));

        // CITE: stops at `,` or `}`.
        let r = complete("\\cite{knuXX,other}", Some(9)).unwrap();
        let it = r.items.iter().find(|i| &*i.label == "knuth1984").unwrap();
        assert_eq!((it.from, it.to), (6, 11));

        // FILE (non-bib): stops only at `}` so filenames with spaces replace cleanly.
        let mut l = look();
        l.files.push("figures/my plot.png".into());
        let d = Doc::new("\\includegraphics{figures/my old.png}");
        let r = latex(&d, 27, &l, false).unwrap();
        let it = r
            .items
            .iter()
            .find(|i| &*i.label == "figures/my plot.png")
            .unwrap();
        assert_eq!((it.from, it.to), (17, 35));

        // FILE (unclosed brace): does not eat trailing prose after whitespace.
        let d_open = Doc::new("\\includegraphics{figures/old and then prose");
        let r_open = latex(&d_open, 25, &l, false).unwrap();
        let it_open = r_open
            .items
            .iter()
            .find(|i| &*i.label == "figures/my plot.png")
            .unwrap();
        assert_eq!((it_open.from, it_open.to), (17, 28));

        // FILE (bib): stops at `,` as well as `}`.
        let r = complete("\\bibliography{reXX,other}", Some(16)).unwrap();
        let it = r.items.iter().find(|i| &*i.label == "refs").unwrap();
        assert_eq!((it.from, it.to), (14, 18));

        // PKG: stops at `,` or `}`.
        let r = complete("\\usepackage{amXX,graphicx}", Some(14)).unwrap();
        let it = r.items.iter().find(|i| &*i.label == "amsmath").unwrap();
        assert_eq!((it.from, it.to), (12, 16));

        // MINTED_LANG: stops at `}`.
        let r = complete("\\begin{minted}{pyXX}", Some(17)).unwrap();
        let it = r.items.iter().find(|i| &*i.label == "python").unwrap();
        assert_eq!((it.from, it.to), (15, 19));
    }

    #[test]
    fn ed5_preamble_package_cache_is_keyed_by_content() {
        use crate::editor::buffer::{Change, ChangeSet, EditKind, Selection};
        let l = look();
        let a = Doc::new("\\usepackage{amsmath}\n\\begin{document}\nx");
        let b = Doc::new("\\usepackage{booktabs}\n\\begin{document}\nx");
        // Both documents start at version 0: the cache must not leak between them.
        let sa = effective_loaded_packages(&a, &l, None);
        let sb = effective_loaded_packages(&b, &l, None);
        assert!(sa.contains("amsmath") && !sa.contains("booktabs"), "{sa:?}");
        assert!(sb.contains("booktabs") && !sb.contains("amsmath"), "{sb:?}");
        // A second call for the same text is a hit with the same answer.
        assert_eq!(effective_loaded_packages(&a, &l, None), sa);
        // The `skip_span` variant is cached separately: it hides the item being typed.
        let skipped = effective_loaded_packages(&a, &l, Some((12, 19)));
        assert!(!skipped.contains("amsmath"), "{skipped:?}");
        assert_eq!(effective_loaded_packages(&a, &l, None), sa);
        // Editing the preamble changes the hash and the answer.
        let mut c = Doc::new("\\usepackage{amsmath}\n\\begin{document}\nx");
        c.apply(
            ChangeSet::new(vec![Change {
                from: 12,
                to: 19,
                insert: "booktabs".into(),
            }]),
            Selection::cursor(0),
            EditKind::Input,
        );
        let sc = effective_loaded_packages(&c, &l, None);
        assert!(sc.contains("booktabs") && !sc.contains("amsmath"), "{sc:?}");
    }

    #[test]
    fn ed3_package_metadata_boost_and_dirty_preamble() {
        // Curated pkg metadata on COMMANDS and math_items.
        let prose = complete("\\top", None).unwrap();
        let toprule = prose
            .items
            .iter()
            .find(|i| &*i.label == "\\toprule")
            .unwrap();
        assert_eq!(toprule.pkg.as_deref(), Some("booktabs"));
        let maths = complete("$\\mathb", None).unwrap();
        let mathbb = maths
            .items
            .iter()
            .find(|i| &*i.label == "\\mathbb")
            .unwrap();
        assert_eq!(mathbb.pkg.as_deref(), Some("amssymb"));

        // Project-wide Lookups.loaded_packages gives +8 boost.
        let mut l = look();
        let base_doc = Doc::new("\\top");
        let boost_unloaded = latex(&base_doc, base_doc.len(), &l, false)
            .unwrap()
            .items
            .into_iter()
            .find(|i| &*i.label == "\\toprule")
            .unwrap()
            .boost;
        l.loaded_packages.insert("booktabs".into());
        let boost_loaded = latex(&base_doc, base_doc.len(), &l, false)
            .unwrap()
            .items
            .into_iter()
            .find(|i| &*i.label == "\\toprule")
            .unwrap()
            .boost;
        assert_eq!(boost_loaded - boost_unloaded, 8);

        // Dirty active buffer preamble also activates +8 boost immediately before save.
        let dirty = Doc::new("\\usepackage{booktabs}\n\\begin{document}\n\\top");
        let boost_dirty = latex(&dirty, dirty.len(), &look(), false)
            .unwrap()
            .items
            .into_iter()
            .find(|i| &*i.label == "\\toprule")
            .unwrap()
            .boost;
        assert_eq!(boost_dirty, boost_loaded);
    }

    #[test]
    fn ed3_comma_list_dedup_and_eqref_math_boost() {
        let mut l = look();
        l.cites.push(lemmata_bib::Entry {
            key: "lamport1994".into(),
            kind: "book".into(),
            title: "LaTeX".into(),
            authors: "Lamport, Leslie".into(),
            names: "Lamport, Leslie".into(),
            year: "1994".into(),
            file: "refs.bib".into(),
            line: 5,
        });
        l.labels.push(lemmata_project::extras::Label {
            label: "eq:euler".into(),
            file: "main.tex".into(),
            line: 10,
            context: "e^{i\\pi}+1=0".into(),
            env: "equation".into(),
            snippet: String::new(),
            graphic: String::new(),
        });

        // \cite dedup omits already-present sibling keys.
        let d = Doc::new("\\cite{knuth1984,}");
        let cite_labels = labels(&latex(&d, 16, &l, false));
        assert!(!cite_labels.contains(&"knuth1984".into()));
        assert!(cite_labels.contains(&"lamport1994".into()));

        // \ref dedup omits already-present labels (before or after cursor).
        let d = Doc::new("\\ref{,sec:intro}");
        let ref_labels = labels(&latex(&d, 5, &l, true));
        assert!(!ref_labels.contains(&"sec:intro".into()));
        assert!(ref_labels.contains(&"eq:euler".into()));

        // \usepackage dedup omits already-present siblings and already-loaded packages.
        let d = Doc::new("\\usepackage{amsmath}\n\\usepackage{");
        let pkg_labels = labels(&latex(&d, d.len(), &l, false));
        assert!(!pkg_labels.contains(&"amsmath".into()));
        assert!(pkg_labels.contains(&"graphicx".into()));

        // ED-3: when editing/re-typing an already-saved package name inside `\usepackage{...}`,
        // `look.loaded_packages` must not hide the exact package under the cursor.
        let mut l_loaded = look();
        l_loaded.loaded_packages.insert("amsmath".into());
        l_loaded.loaded_packages.insert("graphicx".into());
        let d_edit = Doc::new("\\usepackage{amsmath}");
        let edit_labels = labels(&latex(&d_edit, 15, &l_loaded, true));
        assert!(edit_labels.contains(&"amsmath".into()));
        assert!(!edit_labels.contains(&"graphicx".into()));
        // Outside that span (empty slot), `look.loaded_packages` still hides `amsmath`.
        let d_other = Doc::new("\\usepackage{amsmath}\n\\usepackage{}");
        let other_labels = labels(&latex(&d_other, d_other.len() - 1, &l_loaded, true));
        assert!(!other_labels.contains(&"amsmath".into()));

        // \eqref boosts math-environment labels by +40 over non-math labels.
        let d = Doc::new("\\eqref{");
        let items = latex(&d, d.len(), &l, true).unwrap().items;
        let eq = items.iter().find(|i| &*i.label == "eq:euler").unwrap();
        let sec = items.iter().find(|i| &*i.label == "sec:intro").unwrap();
        assert_eq!(eq.boost - sec.boost, 40);
    }

    #[test]
    fn ed4_server_cache_prefix_reuse_and_incomplete_handling() {
        let complete_cache = ServerCache {
            path: "main.tex".into(),
            from: 1,
            prefix: "sec".into(),
            is_incomplete: false,
            items: Vec::new(),
        };
        assert!(complete_cache.matches("main.tex", 1, "sec"));
        assert!(complete_cache.matches("main.tex", 1, "sect"));
        assert!(complete_cache.matches("main.tex", 1, "section"));
        assert!(!complete_cache.matches("main.tex", 1, "se"));
        assert!(!complete_cache.matches("main.tex", 2, "sect"));
        assert!(!complete_cache.matches("other.tex", 1, "sect"));

        let incomplete_cache = ServerCache {
            is_incomplete: true,
            ..complete_cache
        };
        assert!(incomplete_cache.matches("main.tex", 1, "sec"));
        assert!(!incomplete_cache.matches("main.tex", 1, "sect"));
    }

    #[test]
    fn ed9_and_bug033_unclosed_inner_env_inside_closed_document() {
        // Unclosed \begin{ite} inside closed \begin{document}...\end{document} is NOT paired ->
        // gets full snippet (swallowing `}`), NOT plain rename.
        let doc = "\\begin{document}\n\\begin{ite}\n\\end{document}";
        let pos = "\\begin{document}\n\\begin{ite".chars().count();
        let r = complete(doc, Some(pos)).unwrap();
        let it = r.items.iter().find(|i| &*i.label == "itemize").unwrap();
        assert!(matches!(it.apply, Apply::Snippet(_)));
        assert_eq!(it.to, pos + 1);

        // And `\en` inside that unclosed inner env suggests `\end{itemize}`, NOT `\end{document}`.
        let doc2 = "\\begin{document}\n\\begin{itemize}\n\\en\n\\end{document}";
        let pos2 = "\\begin{document}\n\\begin{itemize}\n\\en".chars().count();
        let l = labels(&complete(doc2, Some(pos2)));
        assert!(l.contains(&"\\end{itemize}".into()));
        assert!(!l.contains(&"\\end{document}".into()));
    }

    // snippets.test.ts
    #[test]
    fn snippets_by_trigger() {
        let l = look();
        assert!(match_snippets(&l.snippets, "f").is_empty());
        assert_eq!(
            match_snippets(&l.snippets, "fi")
                .iter()
                .map(|s| s.trigger.as_str())
                .collect::<Vec<_>>(),
            ["fig", "figs"]
        );
        assert_eq!(match_snippets(&l.snippets, "TH").len(), 1);
        assert!(match_snippets(&l.snippets, "bad").is_empty());
        assert!(!valid_trigger("a") && valid_trigger("eq-1"));
        let d = Doc::new("Some text fig");
        assert!(snippets(&d, 13, &l).is_some());
        assert!(snippets(&Doc::new("\\fig"), 4, &l).is_none());
        assert!(snippets(&Doc::new("\\ref{fig"), 8, &l).is_none());
    }

    #[test]
    fn ranks_prefixes_before_fuzzy_matches() {
        assert!(fuzzy("sec", "\\section").unwrap().0 < fuzzy("\\sec", "\\section").unwrap().0);
        assert_eq!(fuzzy("\\sec", "\\section").map(|s| s.0), Some(NOT_FULL));
        assert!(fuzzy("\\Sec", "\\section").unwrap().0 < fuzzy("\\sec", "\\section").unwrap().0);
        assert!(fuzzy("\\tc", "\\textcolor").is_some());
        assert!(fuzzy("\\sec", "\\subsection").unwrap().0 < fuzzy("\\sec", "\\section").unwrap().0);
        assert_eq!(fuzzy("xyz", "\\alpha"), None);
    }

    #[test]
    fn ed1_suppresses_in_comments_verbatim_blocks_and_inline_verbatim_but_allows_end() {
        let l = look();

        // Comments suppress latex, snippets, and wants_server — but escaped `\%` does NOT.
        for comment in ["% \\sec", "text % \\ref{", "text \\\\ % \\cite{"] {
            let d = Doc::new(comment);
            assert!(latex(&d, d.len(), &l, true).is_none(), "{comment}");
            assert!(!wants_server(&d, d.len(), true), "{comment}");
        }
        let d_esc = Doc::new("50\\% \\sec");
        assert!(latex(&d_esc, d_esc.len(), &l, false).is_some());
        assert!(wants_server(&d_esc, d_esc.len(), false));

        // Inline verbatim suppresses inside body, allows after closing delimiter or inside options/lang.
        for v in [
            "\\verb|\\sec",
            "\\verb*|\\ref{",
            "\\Verb[fontsize=\\small]|\\cite{",
            "\\lstinline[language=Python]|\\sec",
            "\\lstinline{\\sec",
            "\\mintinline{python}|\\sec",
            "\\mintinline[linenos]{python}{\\sec",
            "\\path{dir/\\sec",
        ] {
            let d = Doc::new(v);
            assert!(is_inline_verbatim(v, v.chars().count()), "{v}");
            assert!(latex(&d, d.len(), &l, true).is_none(), "{v}");
            assert!(!wants_server(&d, d.len(), true), "{v}");
        }
        let d_after = Doc::new("\\verb|%| \\sec");
        assert!(!is_inline_verbatim("\\verb|%| \\sec", 13));
        assert!(latex(&d_after, d_after.len(), &l, false).is_some());
        assert!(wants_server(&d_after, d_after.len(), false));

        // Block verbatim suppresses normal commands/snippets/LSP, STILL allowing `\end{`!
        let mut hl = super::super::highlight::Highlighter::default();
        let d_verb = Doc::new("\\begin{lstlisting}\n\\sec\n\\end{lst\n");
        let pos_sec = d_verb.line_start(1) + 4;
        let pos_end = d_verb.line_start(2) + 8;
        assert!(hl.is_verbatim_line(&d_verb, 1));
        assert!(hl.is_verbatim_line(&d_verb, 2));
        assert!(is_suppressed(&d_verb, pos_sec, true));
        assert!(latex_with_verbatim(&d_verb, pos_sec, &l, true, true).is_none());
        assert!(!wants_server_with_verbatim(&d_verb, pos_sec, true, true));
        assert!(snippets_with_verbatim(&d_verb, pos_sec, &l, true).is_none());

        assert!(!is_suppressed(&d_verb, pos_end, true));
        let end_found = latex_with_verbatim(&d_verb, pos_end, &l, false, true).unwrap();
        let top = end_found.items.iter().max_by_key(|i| i.boost).unwrap();
        assert_eq!(&*top.label, "lstlisting");
        assert!(!wants_server_with_verbatim(&d_verb, pos_end, false, true));

        // Open-env suggestion skips `document` when another env is open, suggests it when sole open env.
        let d_doc_only = Doc::new("\\begin{document}\n\\en");
        assert!(labels(&complete(&d_doc_only.text(), None)).contains(&"\\end{document}".into()));
        // Typing `\sec` does not suggest `\end{...}` unless explicit.
        let d_sec = Doc::new("\\begin{itemize}\n\\sec");
        assert!(
            !labels(&complete(&d_sec.text(), None))
                .iter()
                .any(|x| x.starts_with("\\end{"))
        );
    }

    #[test]
    fn bug120_hoisted_rank_matches_citations_and_server_items_accurately() {
        let mut d = Doc::new("\\cite{TEXB");
        d.selection = super::super::buffer::Selection::cursor(d.len());
        let found = latex(&d, d.len(), &look(), false).unwrap();
        let ranked = rank(&d, vec![found]);
        assert_eq!(ranked.len(), 1);
        assert_eq!(&*ranked[0].0.label, "knuth1984");

        // Server item highlights shift by +1 for leading `\`.
        let mut d2 = Doc::new("\\sec");
        d2.selection = super::super::buffer::Selection::cursor(d2.len());
        let mk = |label: &str| crate::lsp::CompletionItem {
            label: label.into(),
            detail: None,
            documentation: None,
            insert_text: None,
            filter_text: None,
            kind: None,
            is_snippet: false,
        };
        let srv = server_items(&[mk("section"), mk("sectionmark")], 1, 4);
        assert_eq!(srv.len(), 1);
        let ranked2 = rank(
            &d2,
            vec![Found {
                items: srv,
                filter: true,
            }],
        );
        assert_eq!(ranked2[0].0.display.as_deref(), Some("\\sectionmark"));
        assert_eq!(ranked2[0].1, vec![1, 2, 3]);
    }

    #[test]
    fn wf1_sync_dirty_bib_tracks_line_shifts_additions_and_deletions() {
        let mut l = look();
        l.cites.push(lemmata_bib::Entry {
            key: "other2020".into(),
            kind: "article".into(),
            title: "Other File".into(),
            authors: "Other".into(),
            names: "Other".into(),
            year: "2020".into(),
            file: "other.bib".into(),
            line: 2,
        });
        let gen0 = l.generation;

        // Inserting lines above `knuth1984` and adding `lamport1994` updates lines while
        // preserving `knuth1984`'s parsed metadata and leaving `other.bib` untouched.
        let edited = "% comment\n\n\n@book{knuth1984,\n  title = {The TeXbook}\n}\n\n@book{lamport1994,\n  title = {LaTeX}\n}\n";
        assert!(l.sync_dirty_bib("refs.bib", edited));
        assert_eq!(l.generation, gen0 + 1);
        let knuth = l.cites.iter().find(|e| e.key == "knuth1984").unwrap();
        assert_eq!(knuth.line, 4);
        assert_eq!(knuth.title, "The TeXbook");
        assert_eq!(knuth.authors, "Knuth, Donald and X");
        let lamport = l.cites.iter().find(|e| e.key == "lamport1994").unwrap();
        assert_eq!((lamport.file.as_str(), lamport.line), ("refs.bib", 8));
        assert!(l.cites.iter().any(|e| e.file == "other.bib" && e.line == 2));

        // Identical re-sync is a no-op (no generation churn).
        assert!(!l.sync_dirty_bib("refs.bib", edited));
        assert_eq!(l.generation, gen0 + 1);

        // Removing `knuth1984` drops it from `refs.bib` while keeping `lamport1994`.
        assert!(l.sync_dirty_bib("refs.bib", "@book{lamport1994,\n  title = {LaTeX}\n}\n"));
        assert!(!l.cites.iter().any(|e| e.key == "knuth1984"));
        let lamport = l.cites.iter().find(|e| e.key == "lamport1994").unwrap();
        assert_eq!(lamport.line, 1);
    }
}
