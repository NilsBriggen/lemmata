//! Hover cards for `\ref`, `\cite`, `\includegraphics` and `\input` (`ED-13`, `BUG-040`, `BUG-115`):
//! what the label, key or file points at, without leaving the line, plus unified file resolution
//! and word-span LSP hover cache helpers.

use super::complete::Lookups;
use crate::theme::Palette;
use crate::writing::render;
use eframe::egui::{self, Color32, FontId, Ui};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

/// Cache staleness window for background file previews (`BUG-040`, `ED-13`, shared with `WR-6`).
pub use crate::writing::images::STAT_TTL;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ref,
    Cite,
    Graphic,
    Input,
}

/// What is under the pointer: chars `from..to` of the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub kind: Kind,
    pub name: String,
    /// Additional keys when hovering the command name of a multi-key `\cite{a,b,c}` (`ED-13`).
    pub extra_keys: Vec<String>,
    pub from: usize,
    pub to: usize,
}

/// Word-span LSP hover cache entry (`ED-13`, `BUG-115`):
/// keyed by `(path, version, line, col_from, col_to)` with `text` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspHoverEntry {
    pub path: String,
    pub version: u64,
    pub line: usize,
    pub col_from: usize,
    pub col_to: usize,
    pub text: String,
}

impl LspHoverEntry {
    pub fn new(
        path: String,
        version: u64,
        line: usize,
        col_from: usize,
        col_to: usize,
        text: String,
    ) -> Self {
        Self {
            path,
            version,
            line,
            col_from,
            col_to,
            text,
        }
    }

    /// Tuple view `(path, version, line, col_from, col_to, text)`.
    #[cfg(test)]
    pub fn as_tuple(&self) -> (&str, u64, usize, usize, usize, &str) {
        (
            &self.path,
            self.version,
            self.line,
            self.col_from,
            self.col_to,
            &self.text,
        )
    }

    /// True when this cached hover covers `(path, version, line, col)`.
    pub fn matches(&self, path: &str, version: u64, line: usize, col: usize) -> bool {
        self.path == path
            && self.version == version
            && self.line == line
            && col >= self.col_from
            && col < self.col_to
    }
}

/// Word/command span `(col_from, col_to)` (0-based char columns, half-open) around `col` on `line`
/// for word-span LSP hover caching (`ED-13`, `BUG-115`). Includes a leading `\` so hovering any
/// character of `\command` resolves to the exact same span.
pub fn lsp_hover_span(line: &str, col: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    let ch = *chars.get(col)?;
    if ch == '\\' {
        let mut end = col + 1;
        while end < chars.len() && chars[end].is_alphanumeric() {
            end += 1;
        }
        return Some((col, end));
    }
    if !ch.is_alphanumeric() {
        return None;
    }
    let mut start = col;
    while start > 0 && chars[start - 1].is_alphanumeric() {
        start -= 1;
    }
    if start > 0 && chars[start - 1] == '\\' {
        start -= 1;
    }
    let mut end = col + 1;
    while end < chars.len() && chars[end].is_alphanumeric() {
        end += 1;
    }
    Some((start, end))
}

static COMMAND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\([A-Za-z]+)\*?").unwrap());
static REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z]*ref|eqref|cref|Cref|autoref|pageref|vref|Vref|nameref|Nameref)$")
        .unwrap()
});
static CITE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z]*cite[A-Za-z]*$").unwrap());

/// Index just after the group opened at `i` (`{…}` nested, or `[…]` with braces inside), if closed.
fn skip_group(s: &[char], i: usize, open: char, close: char) -> Option<usize> {
    let mut depth: i32 = 0;
    let mut p = i;
    while p < s.len() {
        let c = s[p];
        if c == '\\' {
            p += 2;
            continue;
        }
        if open == '{' {
            if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    return Some(p + 1);
                }
            }
        } else if c == '{' {
            depth += 1;
        } else if c == '}' {
            depth -= 1;
        } else if c == close && depth <= 0 && p > i {
            return Some(p + 1);
        }
        p += 1;
    }
    None
}

fn comment_start(s: &[char]) -> usize {
    let mut i = 0;
    while i < s.len() {
        if s[i] == '\\' {
            i += 2;
            continue;
        }
        if s[i] == '%' {
            return i;
        }
        i += 1;
    }
    s.len()
}

/// Skips zero or more optional `[...]` arguments (and leading whitespace) starting at `i`.
fn skip_optional_args(text: &[char], mut i: usize) -> usize {
    loop {
        let ws = text[i..].iter().take_while(|c| c.is_whitespace()).count();
        if text.get(i + ws) != Some(&'[') {
            return i + ws;
        }
        let Some(next) = skip_group(text, i + ws, '[', ']') else {
            return i + ws;
        };
        i = next;
    }
}

/// Appends comma-separated items from `text[brace_open + 1 .. brace_close - 1]` with char spans.
fn collect_comma_items(
    text: &[char],
    brace_open: usize,
    brace_close: usize,
    out: &mut Vec<(String, usize, usize)>,
) {
    let ic = &text[brace_open + 1..brace_close - 1];
    let (mut depth, mut from) = (0i32, 0usize);
    for p in 0..=ic.len() {
        let c = ic.get(p).copied();
        if c == Some('{') {
            depth += 1;
        } else if c == Some('}') {
            depth -= 1;
        }
        if p == ic.len() || (c == Some(',') && depth == 0) {
            let raw: String = ic[from..p].iter().collect();
            let name = raw.trim().to_owned();
            if !name.is_empty() {
                let lead = raw.chars().count() - raw.trim_start().chars().count();
                let a = brace_open + 1 + from + lead;
                let len = name.chars().count();
                out.push((name, a, a + len));
            }
            from = p + 1;
        }
    }
}

/// The reference, citation key(s), image or input file at char `offset` of one line.
/// In a list (`\cite{a,b,c}`) or multi-cite (`\parencites{a}{b}`):
/// - resting on a specific key returns that exact key;
/// - resting on the `\cite` command itself returns all keys (`name` + `extra_keys`, `ED-13`).
pub fn target_at(line: &str, offset: usize) -> Option<Target> {
    let all: Vec<char> = line.chars().collect();
    let end = comment_start(&all);
    if offset > end {
        return None;
    }
    let text = &all[..end];
    let s: String = text.iter().collect();
    for m in COMMAND.captures_iter(&s) {
        let whole = m.get(0).unwrap();
        // Odd preceding backslashes means `\\` line break + literal text (e.g. `\\ref{a}`, `BUG-109`).
        let bs_before = s.as_bytes()[..whole.start()]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count();
        if bs_before % 2 == 1 {
            continue;
        }
        let cmd = &m[1];
        let kind = if REF.is_match(cmd) && !matches!(cmd, "hyperref" | "href" | "refstepcounter") {
            Kind::Ref
        } else if CITE.is_match(cmd) {
            Kind::Cite
        } else if cmd == "includegraphics" {
            Kind::Graphic
        } else if matches!(
            cmd,
            "input" | "include" | "subfile" | "includepdf" | "lstinputlisting" | "inputminted"
        ) {
            Kind::Input
        } else {
            continue;
        };
        let start = s[..whole.start()].chars().count();
        if offset < start {
            break;
        }
        let is_multi_cite =
            kind == Kind::Cite && lemmata_project::prose::MULTI_CITE_CMDS.contains(&cmd);
        let mut i = start + m[0].chars().count();
        // biblatex multi-cite commands may start with optional global `(pre)(post)` notes.
        if is_multi_cite {
            loop {
                let ws = text[i..].iter().take_while(|c| c.is_whitespace()).count();
                if text.get(i + ws) != Some(&'(') {
                    break;
                }
                let Some(next) = skip_group(text, i + ws, '(', ')') else {
                    break;
                };
                i = next;
            }
        }
        i = skip_optional_args(text, i);
        // `\inputminted[opts]{language}{file}`: skip the mandatory `{language}` argument first.
        if cmd == "inputminted" {
            if text.get(i) != Some(&'{') {
                continue;
            }
            let Some(after_lang) = skip_group(text, i, '{', '}') else {
                continue;
            };
            i = after_lang
                + text[after_lang..]
                    .iter()
                    .take_while(|c| c.is_whitespace())
                    .count();
        }
        if text.get(i) != Some(&'{') {
            continue;
        }
        let first_brace = i;
        let Some(mut close) = skip_group(text, first_brace, '{', '}') else {
            continue;
        };

        if matches!(kind, Kind::Graphic | Kind::Input) {
            if offset > close {
                continue;
            }
            let inner: String = text[first_brace + 1..close - 1].iter().collect();
            let name = inner.trim().to_owned();
            return (!name.is_empty()).then_some(Target {
                kind,
                name,
                extra_keys: Vec::new(),
                from: start,
                to: close,
            });
        }

        let mut items: Vec<(String, usize, usize)> = Vec::new();
        collect_comma_items(text, first_brace, close, &mut items);

        // biblatex multi-cite commands (`\cites{a}{b}`, `\parencites[p.1]{a}[p.2]{b}`, …).
        if is_multi_cite {
            let mut next_i = skip_optional_args(text, close);
            while text.get(next_i) == Some(&'{') {
                let Some(next_close) = skip_group(text, next_i, '{', '}') else {
                    break;
                };
                collect_comma_items(text, next_i, next_close, &mut items);
                close = next_close;
                next_i = skip_optional_args(text, close);
            }
        }

        if offset > close {
            continue;
        }
        if let Some((name, a, b)) = items.iter().find(|(_, a, b)| offset >= *a && offset <= *b) {
            return Some(Target {
                kind,
                name: name.clone(),
                extra_keys: Vec::new(),
                from: *a,
                to: *b,
            });
        }
        if offset < first_brace + 1 {
            if items.len() == 1 {
                let (name, a, b) = &items[0];
                return Some(Target {
                    kind,
                    name: name.clone(),
                    extra_keys: Vec::new(),
                    from: *a,
                    to: *b,
                });
            }
            if kind == Kind::Cite && items.len() > 1 {
                let mut iter = items.into_iter().map(|(n, _, _)| n);
                let first = iter.next()?;
                return Some(Target {
                    kind,
                    name: first,
                    extra_keys: iter.collect(),
                    from: start,
                    to: close,
                });
            }
        }
        return None;
    }
    None
}

/// Joins `dir` and `rel` with `/` separators, collapsing `.` and `..` segments.
/// Returns `None` if `..` would escape above project root.
fn join_norm(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for src in [dir, rel] {
        for seg in src.split(['/', '\\']) {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                s => parts.push(s),
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Unified project file resolver shared by hover cards (`ED-13`) and offline-first `F12`
/// navigation (`WF-1`). Resolves in order:
/// 1. `current_file`'s parent directory (when non-empty),
/// 2. `\graphicspath` directories (passed non-empty for graphics),
/// 3. project root,
/// 4. suffix match (`/{path}{ext}`).
pub fn resolve_file(
    path: &str,
    current_file: Option<&str>,
    graphicspaths: &[String],
    files: &[String],
    exts: &[&str],
) -> Option<String> {
    let norm_input = path.replace('\\', "/");
    let mut p = norm_input.as_str();
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    if p.is_empty() {
        return None;
    }
    let find_exact = |cand: &str| files.iter().find(|f| f.as_str() == cand).cloned();

    // 1. `current_file` parent directory (when `current_file` lives in a subfolder).
    if let Some(cf) = current_file {
        let cf_norm = cf.replace('\\', "/");
        if let Some((parent, _)) = cf_norm.rsplit_once('/')
            && !parent.is_empty()
        {
            for e in exts {
                let with_ext = format!("{p}{e}");
                if let Some(cand) = join_norm(parent, &with_ext)
                    && let Some(hit) = find_exact(&cand)
                {
                    return Some(hit);
                }
            }
        }
    }

    // 2. `\graphicspath` directories.
    for gdir in graphicspaths {
        for e in exts {
            let with_ext = format!("{p}{e}");
            if let Some(cand) = join_norm(gdir, &with_ext)
                && let Some(hit) = find_exact(&cand)
            {
                return Some(hit);
            }
        }
    }

    // 3. Project root.
    for e in exts {
        let with_ext = format!("{p}{e}");
        if let Some(cand) = join_norm("", &with_ext)
            && let Some(hit) = find_exact(&cand)
        {
            return Some(hit);
        }
    }

    // 4. Suffix match.
    for e in exts {
        let with_ext = format!("{p}{e}");
        if let Some(norm) = join_norm("", &with_ext) {
            let suffix = format!("/{norm}");
            if let Some(hit) = files.iter().find(|f| f.ends_with(&suffix)) {
                return Some(hit.clone());
            }
        }
    }
    None
}

pub(crate) const GRAPHIC_EXTS: &[&str] =
    &["", ".png", ".jpg", ".jpeg", ".svg", ".pdf", ".gif", ".webp"];
pub(crate) const INPUT_EXTS: &[&str] = &["", ".tex", ".pdf"];
static IMAGE_EXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(png|jpe?g|gif|webp|svg)$").unwrap());
static MATH_ENV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(equation|displaymath|math|align|alignat|flalign|gather|multline|eqnarray)\*?$")
        .unwrap()
});
static FIGURE_ENV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(figure|subfigure|wrapfigure|sidewaysfigure)\*?$").unwrap());
static TABLE_ENV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(table|subtable|sidewaystable)\*?$").unwrap());
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^((sub)*section|chapter|part|paragraph)$").unwrap());
static LABELS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\(?:label\{[^}]*\}|nonumber|notag)").unwrap());
static ALIGNAT_COLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\{\d+\}").unwrap());

/// What to render for an equation environment's body.
pub fn math_source(env: &str, body: &str) -> String {
    let base = env.trim_end_matches('*');
    let mut tex = LABELS.replace_all(body, "").trim().to_owned();
    if base == "alignat" {
        tex = ALIGNAT_COLS.replace(&tex, "").into_owned();
    }
    match base {
        "align" | "alignat" | "flalign" | "eqnarray" => {
            format!("\\begin{{aligned}}{tex}\\end{{aligned}}")
        }
        "gather" | "multline" => format!("\\begin{{gathered}}{tex}\\end{{gathered}}"),
        _ => tex,
    }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// A button on a card for a name the project doesn't define.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Search {
    /// "Search the project" for a missing label.
    Project(String),
    /// "Search online" for a missing citation key.
    Online(String),
}

/// Navigation action clicked in a hover card header (`WF-1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoverAction {
    /// Jump to `(file, 1-based line)` (e.g. a label definition or `.bib` entry).
    Goto(String, usize),
    /// Open a project file (e.g. an `\input` or `\includegraphics` target).
    Open(String),
}

/// Actions returned by [`card_in`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardOutput {
    pub search: Option<Search>,
    pub action: Option<HoverAction>,
}

/// The note for a missing name, with its search button.
fn missing(ui: &mut Ui, p: &Palette, text: String, button: &str, search: Search) -> Option<Search> {
    ui.label(egui::RichText::new(text).size(12.5).color(p.muted));
    ui.add_space(4.0);
    crate::widgets::Button::new(button)
        .kind(crate::widgets::Kind::Ghost)
        .size(crate::widgets::Size::Sm)
        .show(ui, p)
        .clicked()
        .then_some(search)
}

/// Context-aware async preview readiness resolving relative to `current_file` and `graphicspaths`
/// (`ED-13`), so the hover card's `Area` can re-measure once the full preview replaces the
/// `"Loading preview…"` placeholder.
pub fn preview_ready_in(
    ctx: &egui::Context,
    t: &Target,
    look: &Lookups,
    root: &Path,
    current_file: Option<&str>,
    graphicspaths: &[String],
) -> bool {
    match t.kind {
        Kind::Input => {
            let Some(f) = resolve_file(&t.name, current_file, &[], &look.files, INPUT_EXTS) else {
                return true;
            };
            if f.to_ascii_lowercase().ends_with(".pdf") {
                return true;
            }
            !matches!(
                input_preview(ctx, root, look.trusted, look.generation, Path::new(&f)),
                Preview::Loading
            )
        }
        Kind::Graphic => {
            let Some(f) = resolve_file(
                &t.name,
                current_file,
                graphicspaths,
                &look.files,
                GRAPHIC_EXTS,
            ) else {
                return true;
            };
            if !IMAGE_EXT.is_match(&f) {
                return true;
            }
            !matches!(
                crate::writing::images::state_with_gen(
                    ctx,
                    root,
                    look.trusted,
                    &root.join(&f),
                    look.generation,
                ),
                crate::writing::images::State::Loading
            )
        }
        Kind::Ref => {
            let Some(l) = look.labels.iter().find(|l| l.label == t.name) else {
                return true;
            };
            if FIGURE_ENV.is_match(&l.env)
                && !l.graphic.is_empty()
                && let Some(f) = resolve_file(
                    &l.graphic,
                    Some(l.file.as_str()),
                    graphicspaths,
                    &look.files,
                    GRAPHIC_EXTS,
                )
                && IMAGE_EXT.is_match(&f)
            {
                return !matches!(
                    crate::writing::images::state_with_gen(
                        ctx,
                        root,
                        look.trusted,
                        &root.join(&f),
                        look.generation,
                    ),
                    crate::writing::images::State::Loading
                );
            }
            true
        }
        Kind::Cite => true,
    }
}

/// The card's contents drawn into the tooltip (`.cm-hover-card`), resolving relative to
/// `current_file` and `graphicspaths` (`ED-13`, `WF-1`).
pub fn card_in(
    ui: &mut Ui,
    p: &Palette,
    t: &Target,
    look: &Lookups,
    root: &Path,
    current_file: Option<&str>,
    graphicspaths: &[String],
) -> CardOutput {
    let mut out = CardOutput::default();
    ui.spacing_mut().item_spacing.y = 6.0;
    let head = |ui: &mut Ui, icon: crate::icons::Icon, s: String| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            crate::icons::show(ui, icon, 13.0, p.faint);
            ui.label(egui::RichText::new(s).size(12.0).color(p.faint));
        });
    };
    let head_link = |ui: &mut Ui, icon: crate::icons::Icon, s: String, tip: &str| -> bool {
        let id = ui.next_auto_id();
        let hovered = ui.data(|d| d.get_temp::<bool>(id).unwrap_or(false));
        let color = if hovered { p.accent_text } else { p.faint };
        let (icon_resp, label_resp) = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let icon_r = crate::icons::show(ui, icon, 13.0, color);
                let icon_click = ui.interact(icon_r.rect, id.with("icon"), egui::Sense::click());
                let mut rt = egui::RichText::new(&s).size(12.0).color(color);
                if hovered {
                    rt = rt.underline();
                }
                let lbl = ui
                    .add(egui::Label::new(rt).sense(egui::Sense::click()))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(tip);
                (
                    icon_click
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(tip),
                    lbl,
                )
            })
            .inner;
        ui.data_mut(|d| d.insert_temp(id, icon_resp.hovered() || label_resp.hovered()));
        icon_resp.clicked() || label_resp.clicked()
    };
    let note = |ui: &mut Ui, s: String| {
        ui.label(egui::RichText::new(s).size(12.5).color(p.muted));
    };
    let file_line = |ui: &mut Ui, s: &str| {
        ui.label(
            egui::RichText::new(s)
                .font(FontId::monospace(12.0))
                .color(p.faint),
        );
    };
    match t.kind {
        Kind::Ref => {
            let found = look
                .labels
                .iter()
                .find(|l| l.label == t.name && Some(l.file.as_str()) == current_file)
                .or_else(|| look.labels.iter().find(|l| l.label == t.name));
            let Some(l) = found else {
                let text = format!("No \\label{{{}}} in the project.", t.name);
                out.search = missing(
                    ui,
                    p,
                    text,
                    "Search the project",
                    Search::Project(t.name.clone()),
                );
                return out;
            };
            let env = l.env.as_str();
            let (icon, kind) = if MATH_ENV.is_match(env) {
                (crate::icons::SIGMA, "Equation".into())
            } else if FIGURE_ENV.is_match(env) {
                (crate::icons::IMAGE, "Figure".into())
            } else if TABLE_ENV.is_match(env) {
                (crate::icons::TABLE, "Table".into())
            } else if HEADING.is_match(env) || !env.is_empty() {
                (crate::icons::LIST_TREE, cap(env.trim_end_matches('*')))
            } else {
                (crate::icons::LIST_TREE, "Label".into())
            };
            if head_link(
                ui,
                icon,
                format!("{kind} · {}:{}", l.file, l.line),
                "Jump to definition",
            ) {
                out.action = Some(HoverAction::Goto(l.file.clone(), (l.line as usize).max(1)));
            }
            if MATH_ENV.is_match(env) && !l.snippet.is_empty() {
                egui::Frame::new()
                    .fill(p.surface_2)
                    .stroke(egui::Stroke::new(1.0, p.border))
                    .corner_radius(crate::theme::R_MD)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            match render::render(
                                ui.ctx(),
                                &math_source(env, &l.snippet),
                                true,
                                13.0 * 1.1 * 1.21,
                                p.ink,
                            ) {
                                Ok(m) => {
                                    ui.image((m.texture.id(), m.size));
                                }
                                Err(_) => {
                                    ui.label(
                                        egui::RichText::new(&l.snippet)
                                            .font(FontId::monospace(11.5))
                                            .color(p.ink),
                                    );
                                }
                            }
                        });
                    });
            } else if HEADING.is_match(env) {
                let s = if l.snippet.is_empty() {
                    &l.context
                } else {
                    &l.snippet
                };
                ui.label(
                    egui::RichText::new(s)
                        .font(FontId::new(13.0, crate::theme::font::sans_600()))
                        .color(p.ink),
                );
            } else {
                if FIGURE_ENV.is_match(env) && !l.graphic.is_empty() {
                    match resolve_file(
                        &l.graphic,
                        Some(l.file.as_str()),
                        graphicspaths,
                        &look.files,
                        GRAPHIC_EXTS,
                    ) {
                        Some(f) if IMAGE_EXT.is_match(&f) => {
                            image(ui, p, root, look.trusted, look.generation, &root.join(&f))
                        }
                        f => file_line(ui, &f.unwrap_or_else(|| l.graphic.clone())),
                    }
                }
                let s = if l.snippet.is_empty() {
                    &l.context
                } else {
                    &l.snippet
                };
                if !s.is_empty() {
                    ui.label(egui::RichText::new(s).color(p.ink));
                }
            }
        }
        Kind::Cite => {
            if t.extra_keys.is_empty() {
                let found = look.cites.iter().find(|e| e.key == t.name).or_else(|| {
                    look.cites
                        .iter()
                        .find(|e| e.key.eq_ignore_ascii_case(&t.name))
                });
                let Some(e) = found else {
                    out.search = missing(
                        ui,
                        p,
                        "Not in any .bib file.".into(),
                        "Search online",
                        Search::Online(t.name.clone()),
                    );
                    return out;
                };
                if let Some(act) = render_cite_entry(ui, p, e, &head_link, &file_line) {
                    out.action = Some(act);
                }
            } else {
                // Multi-key `\cite{a,b,c}` hover: show up to 3 keys + `"+N more"` (`ED-13`).
                let total = 1 + t.extra_keys.len();
                let keys = std::iter::once(t.name.as_str())
                    .chain(t.extra_keys.iter().map(String::as_str))
                    .take(3);
                for (idx, key) in keys.enumerate() {
                    if idx > 0 {
                        ui.separator();
                    }
                    let found =
                        look.cites.iter().find(|e| e.key == key).or_else(|| {
                            look.cites.iter().find(|e| e.key.eq_ignore_ascii_case(key))
                        });
                    if let Some(e) = found {
                        if let Some(act) = render_cite_entry(ui, p, e, &head_link, &file_line) {
                            out.action = Some(act);
                        }
                    } else {
                        head(ui, crate::icons::BOOK_OPEN, key.to_owned());
                        note(ui, "Not in any .bib file.".into());
                    }
                }
                if total > 3 {
                    note(ui, format!("+{} more", total - 3));
                }
            }
        }
        Kind::Graphic | Kind::Input => {
            let graphic = t.kind == Kind::Graphic;
            let exts: &[&str] = if graphic { GRAPHIC_EXTS } else { INPUT_EXTS };
            let gpaths: &[String] = if graphic { graphicspaths } else { &[] };
            let Some(f) = resolve_file(&t.name, current_file, gpaths, &look.files, exts) else {
                note(ui, format!("No file {} in the project.", t.name));
                return out;
            };
            if head_link(
                ui,
                if graphic {
                    crate::icons::IMAGE
                } else {
                    crate::icons::FILE_TEXT
                },
                f.clone(),
                "Open file",
            ) {
                out.action = Some(HoverAction::Open(f.clone()));
            }
            if graphic {
                if IMAGE_EXT.is_match(&f) {
                    image(ui, p, root, look.trusted, look.generation, &root.join(&f));
                }
            } else if !f.to_ascii_lowercase().ends_with(".pdf") {
                match input_preview(ui.ctx(), root, look.trusted, look.generation, Path::new(&f)) {
                    Preview::Ready(first) if !first.is_empty() => {
                        ui.label(
                            egui::RichText::new(first)
                                .font(FontId::monospace(11.5))
                                .color(p.ink),
                        );
                    }
                    Preview::Loading => note(ui, "Loading preview…".into()),
                    Preview::Ready(_) | Preview::Failed => {}
                }
            }
        }
    }
    out
}

fn render_cite_entry(
    ui: &mut Ui,
    p: &Palette,
    e: &lemmata_bib::Entry,
    head_link: &impl Fn(&mut Ui, crate::icons::Icon, String, &str) -> bool,
    file_line: &impl Fn(&mut Ui, &str),
) -> Option<HoverAction> {
    let header = if e.line > 0 {
        format!("{} · {}:{}", e.key, e.file, e.line)
    } else {
        format!("{} · {}", e.key, e.file)
    };
    let clicked = head_link(
        ui,
        crate::icons::BOOK_OPEN,
        header,
        "Jump to bibliography entry",
    );
    ui.label(
        egui::RichText::new(if e.title.is_empty() { &e.key } else { &e.title })
            .font(FontId::new(13.0, crate::theme::font::sans_600()))
            .color(p.ink),
    );
    let who = [e.authors.as_str(), e.year.as_str()]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" · ");
    if !who.is_empty() {
        ui.label(egui::RichText::new(who).size(12.5).color(p.muted));
    }
    if !e.kind.is_empty() {
        file_line(ui, &e.kind);
    }
    clicked.then(|| HoverAction::Goto(e.file.clone(), (e.line as usize).max(1)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Preview {
    Loading,
    Ready(String),
    Failed,
}

type CacheKey = (PathBuf, PathBuf, bool);

enum PreviewSlot {
    Loading {
        cell: Arc<Mutex<Option<Option<String>>>>,
        generation: u64,
        /// Previous cached preview kept visible while a background TTL refresh runs.
        prev: Option<String>,
    },
    Ready {
        text: Option<String>,
        checked_at: Instant,
        generation: u64,
    },
}

thread_local! {
    static INPUT_CACHE: std::cell::RefCell<std::collections::HashMap<CacheKey, PreviewSlot>> =
        Default::default();
}

/// Worker-thread helper: reads a project text file via [`lemmata_env::fs::read_project_text`]
/// (enforcing containment, regular-file checks pre/post-open, size limit, and UTF-8/cp1252 decode)
/// and returns its first 8 lines.
fn read_input_preview(root: &Path, trusted: bool, rel: &Path) -> Option<String> {
    let rel = rel.strip_prefix(root).unwrap_or(rel);
    let src =
        lemmata_env::fs::read_project_text(root, trusted, rel, lemmata_env::fs::TEXT_LIMIT).ok()?;
    Some(
        src.replace("\r\n", "\n")
            .split('\n')
            .take(8)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Reads the first 8 lines of an `\input` target off the UI thread with **zero UI-thread
/// filesystem syscalls** (`BUG-040`, `ED-13`), caching results keyed by `(root, rel, trusted)`
/// with `generation` + `STAT_TTL` invalidation.
fn input_preview(
    ctx: &egui::Context,
    root: &Path,
    trusted: bool,
    generation: u64,
    rel: &Path,
) -> Preview {
    let rel_clean = rel.strip_prefix(root).unwrap_or(rel);
    let key: CacheKey = (root.to_owned(), rel_clean.to_owned(), trusted);
    INPUT_CACHE.with_borrow_mut(|cache| {
        if cache.len() > 64 {
            cache.retain(|_, s| matches!(s, PreviewSlot::Loading { .. }));
        }
        // `None` when the I/O queue is full: nothing is cached, so the next frame asks again.
        let spawn_job = |prev: Option<String>| {
            let cell = Arc::new(Mutex::new(None));
            let (c, r, p, ctx) = (
                cell.clone(),
                root.to_owned(),
                rel_clean.to_owned(),
                ctx.clone(),
            );
            crate::jobs::submit(crate::jobs::Lane::Io, move || {
                let text = read_input_preview(&r, trusted, &p);
                *c.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
                ctx.request_repaint();
            })
            .ok()?;
            Some(PreviewSlot::Loading {
                cell,
                generation,
                prev,
            })
        };

        let needs_spawn = match cache.get(&key) {
            None => Some(None),
            Some(PreviewSlot::Ready {
                text,
                checked_at,
                generation: g,
            }) if *g != generation || checked_at.elapsed() >= STAT_TTL => {
                // Keep stale preview visible only during silent TTL refresh at the same generation.
                Some((*g == generation).then(|| text.clone()).flatten())
            }
            Some(PreviewSlot::Ready { .. }) | Some(PreviewSlot::Loading { .. }) => None,
        };
        if let Some(prev) = needs_spawn {
            match spawn_job(prev.clone()) {
                Some(slot) => {
                    cache.insert(key.clone(), slot);
                }
                None => {
                    ctx.request_repaint();
                    return match prev {
                        Some(p) => Preview::Ready(p),
                        None => Preview::Loading,
                    };
                }
            }
        }

        let slot = cache.get_mut(&key).unwrap();
        if let PreviewSlot::Loading {
            cell,
            generation: g,
            prev,
        } = slot
        {
            let done = match cell.lock() {
                Ok(mut guard) => guard.take(),
                Err(e) => e.into_inner().take().or(Some(None)),
            };
            match done {
                Some(text) => {
                    let g = *g;
                    *slot = PreviewSlot::Ready {
                        text,
                        checked_at: Instant::now(),
                        generation: g,
                    };
                }
                None => {
                    return match prev {
                        Some(p) => Preview::Ready(p.clone()),
                        None => Preview::Loading,
                    };
                }
            }
        }
        match slot {
            PreviewSlot::Ready { text: Some(t), .. } => Preview::Ready(t.clone()),
            PreviewSlot::Ready { text: None, .. } => Preview::Failed,
            PreviewSlot::Loading { .. } => Preview::Loading,
        }
    })
}

/// `.cm-hover-img`: at most 240 px, on white, read and decoded off the UI thread.
fn image(ui: &mut Ui, p: &Palette, root: &Path, trusted: bool, generation: u64, path: &Path) {
    match crate::writing::images::state_with_gen(ui.ctx(), root, trusted, path, generation) {
        crate::writing::images::State::Ready(tex) => {
            let size = tex.size_vec2() / ui.ctx().pixels_per_point();
            let k = (240.0 / size.x).min(240.0 / size.y).min(1.0);
            ui.add_space(2.0);
            let r = ui
                .add(egui::Image::new((tex.id(), size * k)).bg_fill(Color32::WHITE))
                .rect;
            ui.painter().rect_stroke(
                r,
                4,
                egui::Stroke::new(1.0, p.border),
                egui::StrokeKind::Outside,
            );
        }
        crate::writing::images::State::Loading => {
            ui.label(egui::RichText::new("Loading preview…").color(p.muted));
        }
        crate::writing::images::State::Failed => {
            ui.label(egui::RichText::new("Could not load image.").color(p.muted));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The mouse sits at `|`.
    fn at(src: &str) -> Option<Target> {
        let i = src.chars().position(|c| c == '|').unwrap();
        target_at(&src.replacen('|', "", 1), i)
    }
    fn name(t: Option<Target>) -> Option<String> {
        t.map(|t| t.name)
    }

    // hover.test.ts
    #[test]
    fn finds_references_and_keys() {
        assert_eq!(
            at("see \\eq|ref{eq:a} here").map(|t| (t.kind, t.name)),
            Some((Kind::Ref, "eq:a".into()))
        );
        assert_eq!(
            at("see \\ref{eq|:a} here").map(|t| (t.from, t.to)),
            Some((9, 13))
        );
        assert_eq!(name(at("see \\Cref*{a|}")), Some("a".into()));
        assert_eq!(name(at("\\cite{alpha, be|ta,gamma}")), Some("beta".into()));
        assert_eq!(name(at("\\cite{alpha, beta,ga|mma}")), Some("gamma".into()));
        assert_eq!(name(at("\\cite{|alpha,beta}")), Some("alpha".into()));
        assert_eq!(
            at("\\cref{a,b|}").map(|t| (t.kind, t.name)),
            Some((Kind::Ref, "b".into()))
        );
        // ED-13: hovering `\cite` itself on multi-key `\cite{a,b,c}` collects all keys.
        let multi = at("\\ci|te{a,b,c}").unwrap();
        assert_eq!(multi.kind, Kind::Cite);
        assert_eq!(multi.name, "a");
        assert_eq!(multi.extra_keys, vec!["b", "c"]);
        assert_eq!(name(at("\\ci|te{a}")), Some("a".into()));
        // biblatex multi-cite `\parencites[p.1]{a}[p.2]{b}`: specific key vs command hover.
        assert_eq!(
            name(at("\\parencites[p. 1]{alpha}[p. 2]{be|ta}")),
            Some("beta".into())
        );
        let multi2 = at("\\paren|cites[p. 1]{alpha}[p. 2]{beta}").unwrap();
        assert_eq!(multi2.name, "alpha");
        assert_eq!(multi2.extra_keys, vec!["beta"]);
    }

    #[test]
    fn skips_optional_arguments_and_finds_nested_commands() {
        assert_eq!(
            name(at("\\textcite[see {\\S 3}][p. 4]{k|ey}")),
            Some("key".into())
        );
        assert_eq!(name(at("\\autocite[{[x]}]{k|}")), Some("k".into()));
        assert_eq!(name(at("\\textbf{see \\ref{x|}} and")), Some("x".into()));
        assert_eq!(
            name(at("\\emph{a \\cite{one}, \\cite{tw|o}}")),
            Some("two".into())
        );
    }

    #[test]
    fn reads_images_and_inputs_whole_and_ignores_the_rest() {
        assert!(IMAGE_EXT.is_match("figure.svg"));
        assert_eq!(
            at("\\includegraphics[width=.5\\textwidth]{fi|gs/a.png}").map(|t| (t.kind, t.name)),
            Some((Kind::Graphic, "figs/a.png".into()))
        );
        assert_eq!(
            name(at("\\includegraphics{a_{1}|.png}")),
            Some("a_{1}.png".into())
        );
        assert_eq!(
            at("\\inp|ut{chapters/intro}").map(|t| (t.kind, t.name)),
            Some((Kind::Input, "chapters/intro".into()))
        );
        assert_eq!(name(at("\\include{ch|2}")), Some("ch2".into()));
        // ED-13: includepdf, lstinputlisting, inputminted (2nd braced arg).
        assert_eq!(
            at("\\includepdf[pages=1-2]{app|endix.pdf}").map(|t| (t.kind, t.name)),
            Some((Kind::Input, "appendix.pdf".into()))
        );
        assert_eq!(
            at("\\lstinputlisting[language=Rust]{src/ma|in.rs}").map(|t| (t.kind, t.name)),
            Some((Kind::Input, "src/main.rs".into()))
        );
        assert_eq!(
            at("\\inputminted[linenos]{python}{code/ru|n.py}").map(|t| (t.kind, t.name)),
            Some((Kind::Input, "code/run.py".into()))
        );
        for s in [
            "plain| text",
            "\\label{a|}",
            "\\hyperref[a]{te|xt}",
            "\\refstepcounter{sec|tion}",
            "\\ref{a} aft|er",
            "\\ref{unclosed|",
            "text % \\ref{a|}",
        ] {
            assert_eq!(at(s), None, "{s}");
        }
        assert_eq!(name(at("50\\% \\ref{a|}")), Some("a".into()));
        // BUG-109: `\\ref{a}` is a line break followed by literal `ref{a}`, not `\ref{a}`;
        // `\\\ref{a}` is a line break followed by a real `\ref{a}`.
        assert_eq!(at("\\\\ref{a|}"), None);
        assert_eq!(name(at("\\\\\\ref{a|}")), Some("a".into()));
    }

    #[test]
    fn ed13_unified_resolve_file_precedence_and_math_sources() {
        let files: Vec<String> = [
            "main.tex",
            "plot.png",
            "figs/plot.png",
            "figs/a.png",
            "figs/b.pdf",
            "chapters/plot.png",
            "chapters/intro.tex",
            "shared/macros.tex",
        ]
        .map(String::from)
        .to_vec();
        let gpaths = vec!["figs/".to_owned()];

        // 1. current_file parent directory wins over graphicspath and project root.
        assert_eq!(
            resolve_file(
                "plot",
                Some("chapters/ch1.tex"),
                &gpaths,
                &files,
                GRAPHIC_EXTS
            )
            .as_deref(),
            Some("chapters/plot.png")
        );
        // 2. graphicspath wins over project root when not in current_file dir.
        assert_eq!(
            resolve_file("plot", Some("other/ch2.tex"), &gpaths, &files, GRAPHIC_EXTS).as_deref(),
            Some("figs/plot.png")
        );
        // 3. project root wins over suffix match when not in current_file dir or graphicspath.
        assert_eq!(
            resolve_file("plot", Some("other/ch2.tex"), &[], &files, GRAPHIC_EXTS).as_deref(),
            Some("plot.png")
        );
        // 4. suffix match fallback.
        assert_eq!(
            resolve_file("a", None, &[], &files, &["", ".png"]).as_deref(),
            Some("figs/a.png")
        );
        // Relative `../` from nested current_file resolves cleanly.
        assert_eq!(
            resolve_file(
                "../shared/macros",
                Some("chapters/ch1.tex"),
                &[],
                &files,
                &["", ".tex"]
            )
            .as_deref(),
            Some("shared/macros.tex")
        );
        // Leading `./` and Windows `\` separators normalize cleanly.
        assert_eq!(
            resolve_file(".\\chapters\\intro", None, &[], &files, &["", ".tex"]).as_deref(),
            Some("chapters/intro.tex")
        );
        assert_eq!(resolve_file("nope", None, &[], &files, &["", ".tex"]), None);

        assert_eq!(
            math_source("align*", "a &= b \\label{x} \\\\ c &= d \\nonumber"),
            "\\begin{aligned}a &= b  \\\\ c &= d\\end{aligned}"
        );
        assert_eq!(math_source("equation", "E=mc^2"), "E=mc^2");
        assert_eq!(
            math_source("alignat", "{2}a&=b"),
            "\\begin{aligned}a&=b\\end{aligned}"
        );
    }

    #[test]
    fn bug115_word_span_lsp_hover_cache_entry() {
        let line = "see \\section{Intro} here";
        // Hovering `\`, `s`, or `n` inside `\section` yields the identical span (4, 12).
        assert_eq!(lsp_hover_span(line, 4), Some((4, 12)));
        assert_eq!(lsp_hover_span(line, 5), Some((4, 12)));
        assert_eq!(lsp_hover_span(line, 11), Some((4, 12)));
        assert_eq!(lsp_hover_span(line, 12), None); // `{`
        assert_eq!(lsp_hover_span(line, 13), Some((13, 18))); // `Intro`

        let entry = LspHoverEntry::new("main.tex".into(), 7, 2, 4, 12, "Section command".into());
        assert!(entry.matches("main.tex", 7, 2, 4));
        assert!(entry.matches("main.tex", 7, 2, 11));
        assert!(!entry.matches("main.tex", 7, 2, 12));
        assert!(!entry.matches("main.tex", 8, 2, 5));
        assert_eq!(
            entry.as_tuple(),
            ("main.tex", 7, 2, 4, 12, "Section command")
        );
    }

    fn wait_preview(
        ctx: &egui::Context,
        root: &Path,
        trusted: bool,
        generation: u64,
        rel: &Path,
    ) -> Preview {
        let start = Instant::now();
        loop {
            match input_preview(ctx, root, trusted, generation, rel) {
                Preview::Loading => {
                    assert!(start.elapsed() < Duration::from_secs(5));
                    std::thread::sleep(Duration::from_millis(10));
                }
                settled => return settled,
            }
        }
    }

    #[test]
    fn bug040_input_preview_caches_without_ui_syscalls_and_invalidates_on_generation() {
        let proj = crate::testing::tempdir().unwrap();
        let file = proj.path().join("ch1.tex");
        std::fs::write(&file, "Line 1\nLine 2\n").unwrap();
        let ctx = egui::Context::default();

        // First load populates cache on worker thread.
        assert_eq!(
            wait_preview(&ctx, proj.path(), false, 1, Path::new("ch1.tex")),
            Preview::Ready("Line 1\nLine 2\n".into())
        );

        // Overwrite file on disk: within STAT_TTL at the same generation, UI thread MUST serve
        // cached content directly without touching disk!
        std::fs::write(&file, "UPDATED\n").unwrap();
        assert_eq!(
            input_preview(&ctx, proj.path(), false, 1, Path::new("ch1.tex")),
            Preview::Ready("Line 1\nLine 2\n".into())
        );

        // Bumping `look.generation` invalidates the cache and reloads updated content off-thread.
        assert_eq!(
            wait_preview(&ctx, proj.path(), false, 2, Path::new("ch1.tex")),
            Preview::Ready("UPDATED\n".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_input_preview_blocks_external_symlinks_fifos_and_cache_after_revocation() {
        let proj = crate::testing::tempdir().unwrap();
        let outside = crate::testing::tempdir().unwrap();
        std::fs::create_dir_all(proj.path().join("chapters")).unwrap();
        std::fs::write(outside.path().join("secret.tex"), "SECRET_LINE\n").unwrap();
        std::fs::write(proj.path().join("chapters/local.tex"), "LOCAL_LINE\n").unwrap();
        let leak = proj.path().join("chapters/leak.tex");
        std::os::unix::fs::symlink(outside.path().join("secret.tex"), &leak).unwrap();
        let fifo = proj.path().join("chapters/pipe.tex");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );

        let ctx = egui::Context::default();
        // Local regular file reads cleanly even when untrusted.
        assert_eq!(
            read_input_preview(proj.path(), false, Path::new("chapters/local.tex")).as_deref(),
            Some("LOCAL_LINE\n")
        );
        // External symlink and FIFO are blocked when untrusted.
        assert!(read_input_preview(proj.path(), false, Path::new("chapters/leak.tex")).is_none());
        assert_eq!(
            wait_preview(&ctx, proj.path(), false, 1, Path::new("chapters/leak.tex")),
            Preview::Failed
        );
        assert!(read_input_preview(proj.path(), false, Path::new("chapters/pipe.tex")).is_none());
        assert_eq!(
            wait_preview(&ctx, proj.path(), false, 1, Path::new("chapters/pipe.tex")),
            Preview::Failed
        );

        // Trusted: loads and populates `INPUT_CACHE`.
        let got = match wait_preview(&ctx, proj.path(), true, 1, Path::new("chapters/leak.tex")) {
            Preview::Ready(s) => s,
            other => panic!("expected trusted external symlink preview to load, got {other:?}"),
        };
        assert!(got.contains("SECRET_LINE"), "{got:?}");

        // After trust is revoked, `input_preview` must NOT serve the cached external preview.
        assert_eq!(
            wait_preview(&ctx, proj.path(), false, 1, Path::new("chapters/leak.tex")),
            Preview::Failed
        );
    }

    #[test]
    fn wf1_clickable_hover_headers_emit_goto_and_open_actions() {
        use egui_kittest::kittest::Queryable;

        let proj = crate::testing::tempdir().unwrap();
        std::fs::write(proj.path().join("chapters_intro.tex"), "\\section{Intro}\n").unwrap();
        let look = Lookups {
            labels: vec![lemmata_project::extras::Label {
                label: "sec:intro".into(),
                file: "chapters/intro.tex".into(),
                line: 12,
                context: "\\section{Intro}".into(),
                env: "section".into(),
                snippet: "Intro".into(),
                graphic: String::new(),
            }],
            cites: vec![lemmata_bib::Entry {
                key: "knuth1984".into(),
                kind: "book".into(),
                title: "The TeXbook".into(),
                authors: "Knuth".into(),
                names: "Knuth, Donald".into(),
                year: "1984".into(),
                file: "refs.bib".into(),
                line: 27,
            }],
            files: vec![
                "main.tex".into(),
                "chapters/intro.tex".into(),
                "figs/plot.pdf".into(),
            ],
            root: proj.path().to_path_buf(),
            trusted: true,
            ..Default::default()
        };

        // 1. Clicking a `\ref` hover header emits `HoverAction::Goto(file, line)`.
        let target_ref = target_at("\\ref{sec:intro}", 6).unwrap();
        let root_ref = proj.path().to_path_buf();
        let mut h = crate::testing::cpu_harness_state(
            [420.0, 220.0],
            crate::theme::LIGHT,
            move |ui, (look, got): &mut (Lookups, Option<HoverAction>)| {
                let res = card_in(
                    ui,
                    &crate::theme::LIGHT,
                    &target_ref,
                    look,
                    &root_ref,
                    Some("main.tex"),
                    &[],
                );
                if let Some(a) = res.action {
                    *got = Some(a);
                }
            },
            (look, None::<HoverAction>),
        );
        h.run_steps(2);
        h.get_by_label("Section · chapters/intro.tex:12").click();
        h.run_steps(2);
        assert_eq!(
            h.state().1,
            Some(HoverAction::Goto("chapters/intro.tex".into(), 12))
        );

        // 2. Clicking a `\cite` hover header emits `HoverAction::Goto(bib_file, entry.line)`.
        let (look2, _) = h.into_state();
        let target_cite = target_at("\\cite{knuth1984}", 7).unwrap();
        let root_cite = proj.path().to_path_buf();
        let mut h2 = crate::testing::cpu_harness_state(
            [420.0, 220.0],
            crate::theme::LIGHT,
            move |ui, (look, got): &mut (Lookups, Option<HoverAction>)| {
                let res = card_in(
                    ui,
                    &crate::theme::LIGHT,
                    &target_cite,
                    look,
                    &root_cite,
                    Some("main.tex"),
                    &[],
                );
                if let Some(a) = res.action {
                    *got = Some(a);
                }
            },
            (look2, None::<HoverAction>),
        );
        h2.run_steps(2);
        h2.get_by_label("knuth1984 · refs.bib:27").click();
        h2.run_steps(2);
        assert_eq!(h2.state().1, Some(HoverAction::Goto("refs.bib".into(), 27)));

        // 3. Clicking an `\includegraphics` hover header emits `HoverAction::Open(file)`.
        let (look3, _) = h2.into_state();
        let target_img = target_at("\\includegraphics{figs/plot}", 20).unwrap();
        let root_img = proj.path().to_path_buf();
        let mut h3 = crate::testing::cpu_harness_state(
            [420.0, 220.0],
            crate::theme::LIGHT,
            move |ui, (look, got): &mut (Lookups, Option<HoverAction>)| {
                let res = card_in(
                    ui,
                    &crate::theme::LIGHT,
                    &target_img,
                    look,
                    &root_img,
                    Some("main.tex"),
                    &[],
                );
                if let Some(a) = res.action {
                    *got = Some(a);
                }
            },
            (look3, None::<HoverAction>),
        );
        h3.run_steps(2);
        h3.get_by_label("figs/plot.pdf").click();
        h3.run_steps(2);
        assert_eq!(
            h3.state().1,
            Some(HoverAction::Open("figs/plot.pdf".into()))
        );
    }
}
