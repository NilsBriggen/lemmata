//! Building and the PDF (the runBuild part of App.svelte): builds after saves or on request,
//! stopping, clearing the cache, the logs, SyncTeX both ways, exports and the library thumbnail.

use super::{Notice, NoticeAction, Tone, Workspace};
use crate::backend::{Backend, Msg, Save};
use crate::paths::FileKey;
use crate::pdf::pane::{self, Action as PaneAction};
use crate::store::Settings;
use lemmata_log::{Diagnostic, Kind, Severity};
use lemmata_tex::{Outcome, PdfFreshness, Status};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// The PDF's lines come from the last build: a file with unsaved changes may be off by some lines.
const UNBUILT_EDITS: &str =
    "This file has changes that aren't built yet, so the position may be a few lines off.";

/// Whether a SyncTeX hit is a file of the project the user can edit: not one the build wrote
/// (the contents list, the bibliography) and not one outside it.
fn is_editable_source(path: &str, inside_project: bool, outdir: &str) -> bool {
    inside_project && !std::path::Path::new(path).starts_with(outdir.trim_start_matches("./"))
}

/// Automatic builds wait this long after the last autosave, so a build isn't started and
/// cancelled again while typing (`BD-3`). Short: the autosave already waited for a pause, an edit
/// cancels a running build at once, and this wait is about a third of a warm build of a thesis.
const AUTO_COMPILE_DELAY: Duration = Duration::from_millis(300);

fn engine_label(engine: lemmata_project::Engine) -> &'static str {
    match engine {
        lemmata_project::Engine::Pdflatex => "pdfLaTeX",
        lemmata_project::Engine::Xelatex => "XeLaTeX",
        lemmata_project::Engine::Lualatex => "LuaLaTeX",
        lemmata_project::Engine::Tectonic => "Tectonic",
    }
}

fn parse_engine(name: &str) -> Option<lemmata_project::Engine> {
    match name.trim().to_ascii_lowercase().as_str() {
        "pdflatex" => Some(lemmata_project::Engine::Pdflatex),
        "xelatex" => Some(lemmata_project::Engine::Xelatex),
        "lualatex" => Some(lemmata_project::Engine::Lualatex),
        "tectonic" => Some(lemmata_project::Engine::Tectonic),
        _ => None,
    }
}

fn is_math_or_tabular_env(name: &str) -> bool {
    matches!(
        name.trim_end_matches('*'),
        "align"
            | "alignat"
            | "flalign"
            | "equation"
            | "gather"
            | "multline"
            | "eqnarray"
            | "dmath"
            | "dgroup"
            | "dseries"
            | "darray"
            | "split"
            | "cases"
            | "dcases"
            | "rcases"
            | "aligned"
            | "gathered"
            | "matrix"
            | "pmatrix"
            | "bmatrix"
            | "Bmatrix"
            | "vmatrix"
            | "Vmatrix"
            | "smallmatrix"
            | "array"
            | "tabular"
            | "tabularx"
            | "tabulary"
            | "longtable"
            | "supertabular"
            | "tblr"
            | "longtblr"
            | "NiceTabular"
            | "NiceArray"
    )
}

#[derive(Debug, PartialEq, Eq)]
enum SyncTok<'a> {
    Begin(&'a str),
    End(&'a str),
    Pause,
}

/// Extracts `\begin{...}`, `\end{...}`, and `\pause` tokens from a comment-/verbatim-masked line,
/// returning `(byte_offset, token)` while skipping escaped backslashes like `\\pause` or `\\begin`.
fn scan_sync_tokens(masked: &str) -> Vec<(usize, SyncTok<'_>)> {
    let mut out = Vec::new();
    let bytes = masked.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += masked[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let cmd_start = i;
        i += 1;
        if i >= bytes.len() {
            break;
        }
        if !bytes[i].is_ascii_alphabetic() {
            // Single non-letter control symbol (`\\`, `\%`, `\{`, etc.): skip it intact.
            i += masked[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let name_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let cmd = &masked[name_start..i];
        match cmd {
            "pause" => out.push((cmd_start, SyncTok::Pause)),
            "begin" | "end" => {
                let mut j = i;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len()
                    && bytes[j] == b'{'
                    && let Some(close) = masked[j + 1..].find('}')
                {
                    let env = masked[j + 1..j + 1 + close].trim();
                    if !env.is_empty() {
                        out.push((
                            cmd_start,
                            if cmd == "begin" {
                                SyncTok::Begin(env)
                            } else {
                                SyncTok::End(env)
                            },
                        ));
                    }
                    i = j + 1 + close + 1;
                }
            }
            _ => {}
        }
    }
    out
}

/// Finds the closing `\end{...}` line (1-based) when `cursor_line_1based` sits inside a math or
/// tabular environment whose body SyncTeX attaches to `\end{...}` (`BD-10`).
fn math_or_tabular_fallback_line(lines: &[String], cursor_line_1based: usize) -> Option<u32> {
    if cursor_line_1based == 0 || cursor_line_1based > lines.len() {
        return None;
    }
    let mut scanner = lemmata_project::CodeScanner::default();
    let mut stack: Vec<String> = Vec::new();
    for line in &lines[..cursor_line_1based] {
        let masked = scanner.mask_line(line);
        for (_, tok) in scan_sync_tokens(&masked) {
            match tok {
                SyncTok::Begin(env) => stack.push(env.to_owned()),
                SyncTok::End(env) => {
                    if let Some(pos) = stack.iter().rposition(|e| e == env) {
                        stack.truncate(pos);
                    }
                }
                SyncTok::Pause => {}
            }
        }
    }
    // Pick the outermost enclosing math/tabular environment (e.g. `align` wrapping `bmatrix`).
    let target_depth = stack.iter().position(|e| is_math_or_tabular_env(e))?;
    let target_name = stack[target_depth].clone();
    for (idx, line) in lines.iter().enumerate().skip(cursor_line_1based) {
        let masked = scanner.mask_line(line);
        for (_, tok) in scan_sync_tokens(&masked) {
            match tok {
                SyncTok::Begin(env) => stack.push(env.to_owned()),
                SyncTok::End(env) => {
                    if let Some(pos) = stack.iter().rposition(|e| e == env) {
                        if pos == target_depth && env == target_name {
                            return Some((idx + 1) as u32);
                        }
                        stack.truncate(pos);
                        if stack.len() <= target_depth {
                            return None;
                        }
                    }
                }
                SyncTok::Pause => {}
            }
        }
    }
    None
}

/// Counts uncommented `\pause` commands preceding the cursor inside the active Beamer `frame`
/// environment (`BD-10`). Returns `None` if the cursor is not inside a `frame`.
fn beamer_pause_count(
    lines: &[String],
    cursor_line_1based: usize,
    cursor_col_0based: Option<usize>,
) -> Option<usize> {
    if cursor_line_1based == 0 || cursor_line_1based > lines.len() {
        return None;
    }
    let mut scanner = lemmata_project::CodeScanner::default();
    let mut frame_depth = 0usize;
    let mut pauses = 0usize;
    for (idx, line) in lines[..cursor_line_1based].iter().enumerate() {
        let is_cursor_line = idx + 1 == cursor_line_1based;
        let masked = scanner.mask_line(line);
        let limit_byte = if is_cursor_line {
            match cursor_col_0based {
                Some(col) => masked
                    .char_indices()
                    .nth(col)
                    .map_or(masked.len(), |(b, _)| b),
                None => 0,
            }
        } else {
            masked.len()
        };
        for (pos, tok) in scan_sync_tokens(&masked) {
            match tok {
                SyncTok::Begin(env) if env.trim_end_matches('*') == "frame" => {
                    if frame_depth == 0 {
                        pauses = 0;
                    }
                    frame_depth += 1;
                }
                SyncTok::End(env) if env.trim_end_matches('*') == "frame" => {
                    if !is_cursor_line || pos < limit_byte {
                        frame_depth = frame_depth.saturating_sub(1);
                        if frame_depth == 0 {
                            pauses = 0;
                        }
                    }
                }
                SyncTok::Pause if frame_depth > 0 && (!is_cursor_line || pos < limit_byte) => {
                    pauses += 1;
                }
                _ => {}
            }
        }
    }
    (frame_depth > 0).then_some(pauses)
}

/// A single SyncTeX highlight box `(h, v, width, height)` in PDF points.
type SyncBox = (f32, f32, f32, f32);

/// Picks the target PDF page (breaking Beamer overlay ties via `pause_count` when consecutive pages
/// share near-identical `(h, v)` coordinates) and collects all boxes on that page (`BD-10`).
fn pick_forward_sync_boxes(
    boxes: &[lemmata_synctex::PdfBox],
    pause_count: Option<usize>,
) -> Option<(usize, Vec<SyncBox>)> {
    if boxes.is_empty() {
        return None;
    }
    let mut pages: Vec<u32> = Vec::new();
    for b in boxes {
        if !pages.contains(&b.page) {
            pages.push(b.page);
        }
    }
    let target_page = if pages.len() > 1 {
        let is_beamer_overlay = pages.windows(2).all(|w| w[1] == w[0] + 1) && {
            let first = boxes.iter().find(|b| b.page == pages[0]).unwrap();
            pages[1..].iter().all(|&pg| {
                boxes.iter().any(|b| {
                    b.page == pg && (b.h - first.h).abs() <= 2.0 && (b.v - first.v).abs() <= 2.0
                })
            })
        };
        if is_beamer_overlay && let Some(pauses) = pause_count {
            pages[pauses.min(pages.len() - 1)]
        } else {
            pages[0]
        }
    } else {
        pages[0]
    };
    let page_boxes: Vec<(f32, f32, f32, f32)> = boxes
        .iter()
        .filter(|b| b.page == target_page)
        .map(|b| (b.h as f32, b.v as f32, b.width as f32, b.height as f32))
        .collect();
    (!page_boxes.is_empty()).then_some((target_page as usize, page_boxes))
}

/// An export waiting for the build with this number.
type Pending<T> = Option<(u64, T)>;

/// Options for a pending arXiv export waiting on a build (`OV-6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArxivRequest {
    flatten: bool,
    include_readme: bool,
}

pub struct BuildState {
    pub building: bool,
    /// Bumped by every build and Stop; a result for an older one is dropped.
    pub seq: u64,
    /// Build sequence already cancelled in-flight because a newer build was scheduled (`BD-3`).
    cancelled_seq: Option<u64>,
    pub outcome: Option<Outcome>,
    /// Freshness of the displayed PDF (`BD-9`).
    pub pdf_freshness: PdfFreshness,
    pub finished_at: Option<std::time::SystemTime>,
    pub diagnostics: Vec<Diagnostic>,
    /// Bumped whenever `diagnostics` is replaced, so editors show the new ones.
    pub diag_gen: u64,
    problem: Option<(String, usize, String)>,
    pub(crate) problem_focus: Option<String>,
    /// Show the raw TeX log inside the PDF card instead of the rendered PDF.
    pub raw_log_open: bool,
    /// One-shot signal to open the Problems sidebar panel after a failed build.
    pub want_problems: bool,
    /// What the engine says it is doing (Tectonic fetching packages).
    pub note: Option<String>,
    /// A build waits until then; `force` with it.
    pub deadline: Option<(Instant, bool)>,
    /// Every request behind `deadline` came from an autosave, so the build may cover only the
    /// chapter being edited (focus build).
    focus_ok: bool,
    /// The chapter the running build covers alone, if it is a focus build.
    focus_running: Option<String>,
    /// The chapter the shown PDF covers alone: it came from a focus build.
    pub partial: Option<String>,
    /// The finished build's PDF is being read; until it lands an early one may be on screen.
    pub(crate) pdf_loading: bool,
    /// Beamer `\pause` count captured during `sync_forward` for `Msg::Synced` tie-breaking.
    pending_sync_pause: Option<usize>,
    told_no_tex: bool,
    last_thumbnail: Option<Instant>,
    /// Build once the project's settings come back from lemmata.toml.
    pub after_config: bool,
    /// An arXiv export waits for this build (flatten and `00README.json` flags, `OV-6`).
    arxiv: Option<(u64, ArxivRequest)>,
    pub(crate) export_check: Option<Save>,
    pub(crate) export: Option<(u64, Save)>,
    /// Closed files' text for the excerpts under errors, read off-thread once per build
    /// (`diag_gen`), not synchronously on the UI thread (`BUG-163`).
    sources: std::cell::RefCell<(u64, HashMap<String, Option<String>>)>,
    /// Files already queued for background excerpt reads for the current `diag_gen` (`BUG-163`).
    sources_pending: std::cell::RefCell<(u64, HashSet<String>)>,
    /// Newly requested excerpt files waiting to be dispatched to `Workspace::job` (`BUG-163`).
    sources_missing: std::cell::RefCell<Vec<String>>,
    /// Cached merged build + texlab diagnostics for the Problems sidebar and PDF pane, keyed by
    /// `diag_gen` (`BUG-160`).
    panel_diagnostics: Option<(u64, Vec<Diagnostic>)>,
    #[cfg(test)]
    panel_diagnostics_builds: usize,
}

impl Default for BuildState {
    fn default() -> Self {
        Self {
            building: false,
            seq: 0,
            cancelled_seq: None,
            outcome: None,
            pdf_freshness: PdfFreshness::None,
            finished_at: None,
            diagnostics: Vec::new(),
            diag_gen: 0,
            problem: None,
            problem_focus: None,
            raw_log_open: false,
            want_problems: false,
            note: None,
            deadline: None,
            focus_ok: false,
            focus_running: None,
            partial: None,
            pdf_loading: false,
            pending_sync_pause: None,
            told_no_tex: false,
            last_thumbnail: None,
            after_config: false,
            arxiv: None,
            export_check: None,
            export: None,
            sources: std::cell::RefCell::new((0, HashMap::new())),
            sources_pending: std::cell::RefCell::new((0, HashSet::new())),
            sources_missing: std::cell::RefCell::new(Vec::new()),
            panel_diagnostics: None,
            #[cfg(test)]
            panel_diagnostics_builds: 0,
        }
    }
}

impl BuildState {
    /// The exports waiting for build `seq`. When a newer build is running or queued in its place,
    /// they wait for that one; after an explicit Stop they are dropped.
    fn take_waiting(&mut self, seq: u64) -> (Pending<ArxivRequest>, Pending<Save>) {
        let arxiv = self.arxiv.filter(|(s, _)| *s == seq);
        let export = self.export.filter(|(s, _)| *s == seq);
        let newer = if seq != self.seq {
            if self.building {
                Some(self.seq)
            } else if self.deadline.is_some() {
                Some(self.seq + 1)
            } else {
                None
            }
        } else if self.deadline.is_some() {
            Some(self.seq + 1)
        } else {
            None
        };
        if let Some((_, f)) = arxiv {
            self.arxiv = newer.map(|s| (s, f));
        }
        if let Some((_, w)) = export {
            self.export = newer.map(|s| (s, w));
        }
        if seq == self.seq && newer.is_none() {
            (arxiv, export)
        } else {
            (None, None)
        }
    }

    /// What the Problems panel lists (the build's diagnostics plus the live check's that don't
    /// repeat them), so every count in the window is the same; the build's own until that list
    /// is made for the current diagnostics.
    fn counted(&self) -> &[Diagnostic] {
        match &self.panel_diagnostics {
            Some((g, v)) if *g == self.diag_gen => v,
            _ => &self.diagnostics,
        }
    }
    pub fn errors(&self) -> usize {
        self.counted()
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }
    pub fn warnings(&self) -> usize {
        self.counted()
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }
    /// The last build ended without writing a PDF.
    pub fn failed(&self) -> bool {
        self.outcome
            .as_ref()
            .is_some_and(|o| o.status != Status::Success && o.pdf.is_none())
    }

    pub(super) fn remap(&mut self, from: &str, to: &str) {
        if let Some((f, _, _)) = &mut self.problem {
            *f = super::files::remap(f, from, to);
        }
        if let Some(f) = &mut self.problem_focus {
            *f = super::files::remap(f, from, to);
        }
    }
}

/// Slices 1-based inclusive line range `from..=to` from `text`, stripping trailing `\r`.
fn slice_excerpt(text: &str, from: usize, to: usize) -> Vec<String> {
    if from == 0 || to < from {
        return Vec::new();
    }
    let start = from.saturating_sub(1);
    let count = to.saturating_sub(from).saturating_add(1);
    text.split('\n')
        .skip(start)
        .take(count)
        .map(|l| l.trim_end_matches('\r').to_owned())
        .collect()
}

impl BuildState {
    /// Work a build still has in flight, named for a test's settle timeout message.
    #[cfg(test)]
    pub(crate) fn pending_work(&self) -> Vec<&'static str> {
        let mut pending = Vec::new();
        if self.building {
            pending.push("a build running");
        }
        if self.deadline.is_some() {
            pending.push("a scheduled build");
        }
        if self.pdf_loading {
            pending.push("the built PDF loading");
        }
        if self.after_config {
            pending.push("a build waiting for the project settings");
        }
        if self.export_check.is_some() {
            pending.push("an export freshness check");
        }
        if self.export.is_some() {
            pending.push("an export");
        }
        if self.arxiv.is_some() {
            pending.push("an arXiv export");
        }
        if !self.sources_missing.borrow().is_empty() {
            pending.push("source excerpts waiting to be read");
        }
        pending
    }

    /// Lines `from..=to` (1-based, inclusive) of `file` from the per-`diag_gen` cache (`BUG-163`).
    /// Never performs synchronous disk I/O on the UI thread; on cache miss, queues `file` to be
    /// read by [`Self::flush_missing_sources`] via `Workspace::job` and returns empty until ready.
    pub(crate) fn cached_source_excerpt(&self, file: &str, from: usize, to: usize) -> Vec<String> {
        if from == 0 || to < from {
            return Vec::new();
        }
        let mut cache = self.sources.borrow_mut();
        if cache.0 != self.diag_gen {
            *cache = (self.diag_gen, Default::default());
        }
        if let Some(text) = cache.1.get(file) {
            return text
                .as_deref()
                .map_or(Vec::new(), |t| slice_excerpt(t, from, to));
        }
        let mut pending = self.sources_pending.borrow_mut();
        if pending.0 != self.diag_gen {
            *pending = (self.diag_gen, HashSet::new());
            self.sources_missing.borrow_mut().clear();
        }
        if pending.1.insert(file.to_owned()) {
            self.sources_missing.borrow_mut().push(file.to_owned());
        }
        Vec::new()
    }

    /// Dispatches any newly requested excerpt files to a background `Workspace::job` (`BUG-163`).
    pub(crate) fn flush_missing_sources(&self, backend: &Backend, root: &std::path::Path) {
        let files: Vec<String> = {
            let mut missing = self.sources_missing.borrow_mut();
            if missing.is_empty() {
                return;
            }
            std::mem::take(&mut *missing)
        };
        let diag_gen = self.diag_gen;
        let root = root.to_owned();
        Workspace::job(
            backend,
            move |_| {
                files
                    .into_iter()
                    .map(|f| {
                        let text = lemmata_env::fs::read_text(root.join(&f)).ok();
                        (f, text)
                    })
                    .collect::<Vec<_>>()
            },
            move |ws, _, loaded| {
                if ws.build.diag_gen != diag_gen {
                    return;
                }
                let mut cache = ws.build.sources.borrow_mut();
                if cache.0 != diag_gen {
                    *cache = (diag_gen, HashMap::new());
                }
                for (f, text) in loaded {
                    cache.1.insert(f, text);
                }
            },
        );
    }

    /// Pre-loads source files for the top build error cards off-thread so excerpts are ready
    /// without blocking the UI thread when Problems is displayed (`BUG-163`).
    fn prefetch_diagnostic_sources(&self, backend: &Backend, root: &std::path::Path) {
        {
            let mut pending = self.sources_pending.borrow_mut();
            if pending.0 != self.diag_gen {
                *pending = (self.diag_gen, HashSet::new());
                self.sources_missing.borrow_mut().clear();
            }
            let mut missing = self.sources_missing.borrow_mut();
            for d in self
                .diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .take(12)
            {
                if let Some(f) = d.file.as_deref().map(|f| f.strip_prefix("./").unwrap_or(f))
                    && pending.1.insert(f.to_owned())
                {
                    missing.push(f.to_owned());
                }
            }
        }
        self.flush_missing_sources(backend, root);
    }

    fn panel_diagnostics_slice(&self) -> &[Diagnostic] {
        self.panel_diagnostics
            .as_ref()
            .filter(|(g, _)| *g == self.diag_gen)
            .map_or(&[], |(_, v)| v.as_slice())
    }

    /// Builds the `pane::Build` view shared by `problems_sidebar` and `pdf_pane`, always keying
    /// `id` by `diag_gen` so raw-log fetches (`PaneAction::ReadLog`) never desync (`BUG-076`).
    fn pane_build<'a>(
        &'a self,
        diagnostics: &'a [Diagnostic],
        problems_open: bool,
        source: &'a dyn Fn(&str, usize, usize) -> Vec<String>,
    ) -> pane::Build<'a> {
        pane::Build {
            diagnostics,
            building: self.building,
            note: self.note.as_deref(),
            failed: self.failed(),
            status: self.outcome.as_ref().map(|o| o.status),
            pdf_freshness: self.pdf_freshness,
            id: self.diag_gen,
            problems_open,
            raw_log_open: self.raw_log_open,
            source,
        }
    }
}

/// Whether a build diagnostic already covers a live texlab one: the same line and an equal or
/// higher severity, or the same message (the build one may carry a hint after it). Shared by the
/// editor's problems and the Problems panel so they never disagree (`B-12`).
fn covers(
    build_line: usize,
    build_rank: u8,
    build_msg: &str,
    lsp_line: usize,
    lsp_rank: u8,
    lsp_msg: &str,
) -> bool {
    build_line == lsp_line && (build_rank <= lsp_rank || build_msg.starts_with(lsp_msg))
}

impl Workspace {
    /// The last build's problems in `path`, for its editor: 1-based line, optional 0-based char
    /// column range, severity, and message with hint. texlab's live diagnostics join them unless
    /// an equal-or-higher-severity build diagnostic already covers the same line or message.
    pub fn problems_of(&self, path: &str) -> Vec<crate::editor::view::ProblemItem> {
        use crate::editor::view::Severity as S;
        let mut list: Vec<crate::editor::view::ProblemItem> = self
            .build
            .diagnostics
            .iter()
            .filter(|d| d.file.as_deref().map(|f| f.strip_prefix("./").unwrap_or(f)) == Some(path))
            .filter_map(|d| {
                let line = d.line? as usize;
                let sev = match d.severity {
                    Severity::Error => S::Error,
                    Severity::Warning => S::Warning,
                    Severity::Info => S::Info,
                };
                let msg = match &d.hint {
                    Some(h) => format!("{}\n{h}", d.message),
                    None => d.message.clone(),
                };
                Some((line, None, sev, msg))
            })
            .collect();
        let build_len = list.len();
        let ed_ref = self.tabs.editors.get(path);
        let mut seen: HashSet<(usize, u8, String)> = HashSet::new();
        for d in self.lsp.diagnostics.get(path).into_iter().flatten() {
            let sev = match d.severity {
                crate::lsp::Severity::Error => S::Error,
                crate::lsp::Severity::Warning => S::Warning,
                crate::lsp::Severity::Info => S::Info,
            };
            // Never let a build Warning/Info hide a live texlab Error on the same line;
            // skip only if the build already reported an equal-or-more-severe diagnostic on that line
            // or the same message. The Problems panel uses the same rule (`covers`).
            let masked_by_build = list[..build_len]
                .iter()
                .any(|b| covers(b.0, b.2 as u8, &b.3, d.line, sev as u8, &d.message));
            if !masked_by_build && seen.insert((d.line, sev as u8, d.message.clone())) {
                let cols = match (d.start_col, d.end_col) {
                    (Some(a), Some(b)) if b > a => {
                        if let Some(ed) = ed_ref
                            && d.line >= 1
                            && d.line <= ed.doc.line_count()
                        {
                            let line_text = ed.doc.line(d.line - 1);
                            Some((
                                crate::lsp::utf16_to_char(&line_text, a),
                                crate::lsp::utf16_to_char(&line_text, b),
                            ))
                        } else {
                            Some((a, b))
                        }
                    }
                    _ => None,
                };
                list.push((d.line, cols, sev, d.message.clone()));
            }
        }
        list
    }

    /// Build diagnostics combined with non-masked live texlab diagnostics for the Problems panel,
    /// cached on `BuildState` keyed by `diag_gen` so per-frame redraws do zero cloning/merging
    /// (`BUG-160`).
    pub(crate) fn ensure_panel_diagnostics(&mut self) {
        if self
            .build
            .panel_diagnostics
            .as_ref()
            .is_some_and(|(g, _)| *g == self.build.diag_gen)
        {
            return;
        }
        let sev_rank = |s: Severity| match s {
            Severity::Error => 0u8,
            Severity::Warning => 1,
            Severity::Info => 2,
        };
        let mut out = self.build.diagnostics.clone();
        // Index build diagnostics by `(normalized_file, line)` once in O(N) instead of O(N*M).
        let mut build_by_loc: HashMap<(&str, u32), (u8, Vec<&str>)> = HashMap::new();
        let mut seen: HashSet<(String, u32, u8, String)> = HashSet::with_capacity(out.len());
        for b in &self.build.diagnostics {
            if let (Some(f), Some(line)) = (
                b.file.as_deref().map(|f| f.strip_prefix("./").unwrap_or(f)),
                b.line,
            ) {
                let rank = sev_rank(b.severity);
                let entry = build_by_loc
                    .entry((f, line))
                    .or_insert_with(|| (rank, Vec::new()));
                entry.0 = entry.0.min(rank);
                entry.1.push(b.message.as_str());
                seen.insert((f.to_owned(), line, rank, b.message.clone()));
            }
        }
        let mut lsp_paths: Vec<&FileKey> = self.lsp.diagnostics.keys().collect();
        lsp_paths.sort();
        for path in lsp_paths {
            let Some(list) = self.lsp.diagnostics.get(path) else {
                continue;
            };
            for d in list {
                let sev = match d.severity {
                    crate::lsp::Severity::Error => Severity::Error,
                    crate::lsp::Severity::Warning => Severity::Warning,
                    crate::lsp::Severity::Info => Severity::Info,
                };
                let rank = sev_rank(sev);
                let line = d.line as u32;
                let masked =
                    build_by_loc
                        .get(&(path.as_str(), line))
                        .is_some_and(|(worst, msgs)| {
                            msgs.iter().any(|&m| {
                                covers(line as usize, *worst, m, line as usize, rank, &d.message)
                            })
                        });
                if !masked {
                    let msg = if let (Some(a), Some(b), Some(ed)) =
                        (d.start_col, d.end_col, self.tabs.editors.get(path))
                        && b > a
                        && d.line >= 1
                        && d.line <= ed.doc.line_count()
                    {
                        let line_text = ed.doc.line(d.line - 1);
                        let ca = crate::lsp::utf16_to_char(&line_text, a);
                        let cb = crate::lsp::utf16_to_char(&line_text, b);
                        let tok: String = line_text
                            .chars()
                            .skip(ca)
                            .take(cb.saturating_sub(ca))
                            .collect();
                        let tok = tok.trim();
                        if !tok.is_empty() && tok.len() <= 40 && !d.message.contains(tok) {
                            format!("{} ({tok})", d.message)
                        } else {
                            d.message.clone()
                        }
                    } else {
                        d.message.clone()
                    };
                    if seen.insert((path.as_str().to_owned(), line, rank, msg.clone())) {
                        out.push(Diagnostic {
                            severity: sev,
                            kind: Kind::Other,
                            file: Some(path.as_str().to_owned()),
                            line: Some(line),
                            message: msg,
                            hint: Some("Live check (texlab)".into()),
                            fix: None,
                            secondary: false,
                        });
                    }
                }
            }
        }
        self.build.panel_diagnostics = Some((self.build.diag_gen, out));
        #[cfg(test)]
        {
            self.build.panel_diagnostics_builds += 1;
        }
    }

    #[cfg(test)]
    fn all_panel_diagnostics(&mut self) -> &[Diagnostic] {
        self.ensure_panel_diagnostics();
        self.build.panel_diagnostics_slice()
    }

    pub fn next_build_problem(&mut self, backend: &Backend, direction: i8) {
        self.ensure_panel_diagnostics();
        let mut problems: Vec<(String, usize, String)> = self
            .build
            .counted()
            .iter()
            .filter_map(|d| {
                Some((
                    d.file
                        .as_deref()?
                        .strip_prefix("./")
                        .unwrap_or(d.file.as_deref()?)
                        .into(),
                    d.line? as usize,
                    d.message.clone(),
                ))
            })
            .collect();
        problems.sort();
        problems.dedup();
        if problems.is_empty() {
            return;
        }
        let active = self.tabs.active.clone();
        let line = active
            .as_ref()
            .and_then(|f| self.tabs.editors.get(f))
            .map_or(1, |ed| ed.cursor_line());
        let position = self
            .build
            .problem
            .as_ref()
            .filter(|(f, l, _)| {
                active.as_ref().is_some_and(|k| k.as_str() == f.as_str()) && *l == line
            })
            .cloned()
            .unwrap_or((
                active.as_ref().map(|f| f.to_string()).unwrap_or_default(),
                line,
                String::new(),
            ));
        let picked = if direction > 0 {
            problems
                .iter()
                .find(|p| **p > position)
                .or(problems.first())
        } else {
            problems
                .iter()
                .rev()
                .find(|p| **p < position)
                .or(problems.last())
        };
        let Some((file, line, message)) = picked.cloned() else {
            return;
        };
        let n = problems
            .iter()
            .position(|p| p == &(file.clone(), line, message.clone()))
            .unwrap()
            + 1;
        self.build.problem = Some((file.clone(), line, message));
        self.build.problem_focus = Some(file.clone());
        self.goto(backend, &file, line);
        self.notices.retain(|n| !n.text.ends_with(" with problems"));
        self.notice(
            format!(
                "{file} line {line} · {n} of {} places with problems",
                problems.len()
            ),
            Tone::Info,
        );
    }

    /// Builds once the saves under way are done: now, or after the autosave delay.
    pub fn build_soon(&mut self, auto: bool, force: bool) {
        let at = Instant::now()
            + if auto {
                AUTO_COMPILE_DELAY
            } else {
                Duration::ZERO
            };
        let pending = self.build.deadline.is_some();
        let force = force || self.build.deadline.is_some_and(|(_, f)| f);
        self.build.focus_ok = auto && !force && (!pending || self.build.focus_ok);
        self.build.deadline = Some((at, force));
    }

    /// The `\include` chapter being edited, when a build of it alone stands for the document:
    /// the main file includes several chapters, and nothing else filters chapters already.
    fn focus_chapter(&self) -> Option<String> {
        if !self.info.config.include_only.is_empty()
            || self.info.config.engine == lemmata_project::Engine::Tectonic
            || self.main_has_live_includeonly()
        {
            return None;
        }
        let active = self.tabs.active.as_deref()?;
        let name = active.strip_suffix(".tex")?.trim_start_matches("./");
        let chapters = self.main_included_chapters();
        (chapters.len() > 1)
            .then(|| {
                chapters
                    .into_iter()
                    .find(|c| c.trim_start_matches("./").trim_end_matches(".tex") == name)
            })
            .flatten()
    }

    /// Recompile: everything saved, then built even if nothing changed.
    pub fn recompile(&mut self, backend: &Backend, settings: &Settings) {
        self.after_saving(backend, settings, |ws, _| ws.build_soon(false, true));
    }

    /// Saves without the build a save would start.
    pub fn save_all_quietly(&mut self, backend: &Backend, settings: &Settings) {
        for p in self.saves.buffers.unsaved() {
            self.saves.no_build.insert(p.clone());
            self.write(backend, &p, settings);
        }
    }

    /// Runs `then` only when every edit is safely on disk.
    pub fn after_saving(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        then: impl FnOnce(&mut Workspace, &Backend) + 'static,
    ) {
        self.save_all_quietly(backend, settings);
        self.saves.after_writes.push(Box::new(move |ws, b| {
            let left = ws.saves.buffers.unsaved();
            if left.is_empty() {
                then(ws, b);
                return;
            }
            ws.build.export_check = None;
            ws.panels.history.busy = None;
            ws.panels.git.busy = None;
            if let Some(d) = &mut ws.overlays.project_settings {
                d.busy = false;
            }
            if let Some(d) = &mut ws.overlays.rename {
                d.busy = false;
            }
            if let Some(c) = &mut ws.overlays.cite {
                c.adding = false;
                c.adding_doi.clear();
            }
            if let Some(m) = &mut ws.overlays.bib_manager {
                m.loading = false;
                m.busy = false;
            }
            if let Some(f) = &mut ws.files.dialog {
                f.set_busy(false);
            }
            ws.notice(
                format!(
                    "{} could not be saved, so nothing else was changed.",
                    left.join(", ")
                ),
                Tone::Error,
            );
        }));
    }

    /// Updates the workspace engine and emits a `Tone::Info` notice when `% !TeX program` switches
    /// the active compiler on save/reload (`BD-5`).
    pub(crate) fn apply_magic_engine(&mut self, engine: lemmata_project::Engine) {
        if self.info.config.engine != engine
            && !self.config_writing
            && self.config_queued.is_empty()
            && !self.config_waiting
        {
            self.info.config.engine = engine;
            self.notice(
                format!(
                    "Switched compiler to {} from % !TeX program.",
                    engine_label(engine)
                ),
                Tone::Info,
            );
        }
    }

    /// Cancels an in-flight build immediately when a replacement build is armed (`BD-3`), without
    /// dropping any pending debounce deadline or clearing `building` before `Msg::Built` arrives.
    fn cancel_running_for_edit(&mut self, backend: &Backend) {
        if self.build.building && self.build.cancelled_seq != Some(self.build.seq) {
            self.build.cancelled_seq = Some(self.build.seq);
            backend.shell.stop_build();
        }
    }

    pub fn run_build(&mut self, backend: &Backend, force: bool) {
        self.build.deadline = None;
        self.build.cancelled_seq = None;
        if !self.tex_ready {
            // Still being looked for: the build starts when TeX is found.
            if self.tex_known && !self.build.told_no_tex {
                self.build.told_no_tex = true;
                self.push_notice(Notice::new(
                    "TeX isn't installed yet, so nothing is compiled. Your edits are saved as usual.",
                    Tone::Info,
                ));
            }
            return;
        }
        self.build.seq += 1;
        self.build.building = true;
        self.build.note = None;
        // A read for the build this one replaces answers under an old number and is dropped.
        self.build.pdf_loading = false;
        let seq = self.build.seq;
        let focus = std::mem::take(&mut self.build.focus_ok)
            .then(|| self.focus_chapter())
            .flatten()
            .filter(|_| !force);
        self.build.focus_running = focus.clone();
        // Whether the project may run programs is the shell's to know (`Shell::open_project`).
        self.spawn_async(backend, move |shell| async move {
            Msg::Built(seq, shell.build_focus(force, focus).await)
        });
    }

    pub fn stop_build(&mut self, backend: &Backend) {
        self.build.seq += 1;
        self.build.building = false;
        self.build.pdf_loading = false;
        self.build.cancelled_seq = None;
        self.build.deadline = None;
        // Now, not queued: a stop that ran after the next build started would cancel that one.
        backend.shell.stop_build();
    }

    pub fn clean(&mut self, backend: &Backend) {
        self.spawn(backend, |shell| Msg::Cleaned(shell.clean_build()));
    }

    /// Builds that were waiting for their time, and the thumbnail when it's drawn.
    pub fn poll_build(&mut self, ctx: &eframe::egui::Context, backend: &Backend) {
        // Immediate cancel when a replacement build is actually queued (`self.build.deadline`)
        // while a build is still in flight (`BD-3`). Never cancels pre-save when autosave is off,
        // a buffer is conflicted, or an edit hasn't armed a replacement build.
        if self.build.building
            && self.build.cancelled_seq != Some(self.build.seq)
            && self.build.deadline.is_some()
        {
            self.cancel_running_for_edit(backend);
        }
        if let Some((at, force)) = self.build.deadline {
            let now = Instant::now();
            if now >= at && !self.writing() {
                self.run_build(backend, force);
            } else {
                ctx.request_repaint_after(
                    at.saturating_duration_since(now)
                        .max(Duration::from_millis(30)),
                );
            }
        }
        if let Some(png) = self.pane.view.png.take() {
            let root = self.root.clone();
            self.spawn(backend, move |shell| {
                Msg::Done(shell.save_thumbnail_path(&root, &png))
            });
        }
    }

    /// Checks off-thread whether a usable SyncTeX file exists for the active build target and
    /// updates `self.pane.set_has_synctex(...)` without per-frame UI-thread `stat()` (`WF-7`).
    pub(super) fn refresh_synctex_flag(&self, backend: &Backend) {
        let root = self.info.root.clone();
        let trusted = self.trusted;
        let outdir = self.info.config.outdir.clone();
        let main = self.info.main.clone();
        let stem = std::path::Path::new(&main)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("main")
            .to_owned();
        Self::job(
            backend,
            move |_| {
                let out_dir = root.join(outdir.trim_start_matches("./"));
                let exists = |ext: &str| {
                    let path = out_dir.join(format!("{stem}.{ext}"));
                    lemmata_env::fs::may_read(&root, trusted, &path)
                        && std::fs::metadata(&path).is_ok_and(|m| m.is_file())
                };
                exists("synctex.gz")
                    || exists("synctex")
                    || exists("last-good.synctex.gz")
                    || exists("last-good.synctex")
            },
            |ws, _, has| ws.pane.set_has_synctex(has),
        );
    }

    /// Forward SyncTeX from an arbitrary `(file, 1-based line)` — used by the Outline context menu
    /// (`WF-5`) and `sync_forward`.
    pub(super) fn show_in_pdf_at(&mut self, backend: &Backend, file: &str, line: usize) {
        self.sync_forward_at(backend, file, line, None);
    }

    fn sync_forward_at(&mut self, backend: &Backend, file: &str, line: usize, col: Option<usize>) {
        let line = line.max(1);
        if self.saves.buffers.is_dirty(file) {
            self.notice(UNBUILT_EDITS, Tone::Info);
        }
        let lines: Option<Vec<String>> = self
            .tabs
            .editors
            .get(file)
            .map(|e| (0..e.doc.line_count()).map(|i| e.doc.line(i)).collect());
        let fallback_line = lines
            .as_deref()
            .and_then(|ls| math_or_tabular_fallback_line(ls, line));
        let preferred_page = self
            .pane
            .has_pdf()
            .then_some(self.pane.view.current_page as u32)
            .filter(|&p| p > 0);
        self.build.pending_sync_pause = lines
            .as_deref()
            .and_then(|ls| beamer_pause_count(ls, line, col));
        let hint = lemmata_synctex::ForwardHint {
            fallback_line,
            preferred_page,
        };
        let path = file.to_owned();
        self.spawn(backend, move |shell| {
            Msg::Synced(shell.synctex_forward_hint(path, line as u32, 0, hint))
        });
    }

    /// Show this line in the PDF (Ctrl+J, "Go to PDF").
    pub fn sync_forward(&mut self, backend: &Backend) {
        let Some(path) = self.tabs.active.clone() else {
            return;
        };
        let Some((line, col)) = self
            .tabs
            .editors
            .get(&path)
            .map(|e| (e.cursor_line(), e.cursor_col().saturating_sub(1)))
        else {
            return;
        };
        self.sync_forward_at(backend, &path, line, Some(col));
    }

    fn export_name(&self, what: Save) -> String {
        let name = &self.info.name;
        match what {
            Save::Pdf => format!("{name}.pdf"),
            Save::AnnotatedPdf {
                include_notes: true,
            } => format!("{name}-annotated-notes.pdf"),
            Save::AnnotatedPdf {
                include_notes: false,
            } => format!("{name}-annotated.pdf"),
            Save::Zip => format!("{name}.zip"),
            Save::Arxiv { .. } => format!("{name}-arxiv.zip"),
        }
    }

    fn offer_stale_export(&mut self, what: Save) {
        let n = Notice::new(
            "The PDF is out of date: your latest edits aren't built yet.",
            Tone::Info,
        )
        .action(NoticeAction::BuildExport(what));
        self.push_notice(if self.pane.has_pdf() {
            n.also(NoticeAction::ExportOlder(what))
        } else {
            n
        });
    }

    pub fn export(&mut self, backend: &Backend, settings: &Settings, what: Save) {
        if let Save::Arxiv {
            flatten,
            include_readme,
        } = what
        {
            if !self.tex_ready {
                self.notice(
                    "TeX isn't installed, so the document can't be built for arXiv export.",
                    Tone::Info,
                );
                return;
            }
            if self.build.arxiv.is_some() {
                return;
            }
            // arXiv compiles the upload itself; a document that fails here fails there too.
            self.after_saving(backend, settings, move |ws, _| {
                ws.build_soon(false, false);
                ws.build.arxiv = Some((
                    ws.build.seq + 1,
                    ArxivRequest {
                        flatten,
                        include_readme,
                    },
                ));
            });
            return;
        }
        if self.build.export_check == Some(what)
            || self
                .build
                .export
                .is_some_and(|(_, pending)| pending == what)
        {
            return;
        }
        self.build.export_check = Some(what);
        self.after_saving(backend, settings, move |_ws, b| {
            Self::job(
                b,
                |shell| shell.pdf_is_current(),
                move |ws, b, current| {
                    ws.build.export_check = None;
                    match current {
                        Ok(true) => b.save(ws.project, what, ws.export_name(what)),
                        Ok(false) => ws.offer_stale_export(what),
                        Err(e) => ws.notice(e, Tone::Error),
                    }
                },
            );
        });
    }

    /// The Problems panel in the left sidebar.
    pub fn problems_sidebar(
        &mut self,
        ui: &mut eframe::egui::Ui,
        p: &crate::theme::Palette,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        self.ensure_panel_diagnostics();
        let build = &self.build;
        let combined_diags = build.panel_diagnostics_slice();
        let source = |f: &str, from: usize, to: usize| build.cached_source_excerpt(f, from, to);
        let b = build.pane_build(combined_diags, true, &source);
        let actions = self.pane.problems.show_sidebar(ui, p, &b);
        self.build.flush_missing_sources(backend, &self.info.root);
        self.handle_pane_actions(ui.ctx(), actions, backend, settings)
    }

    /// The PDF pane, and what its buttons ask for.
    pub fn pdf_pane(
        &mut self,
        ui: &mut eframe::egui::Ui,
        p: &crate::theme::Palette,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        self.pane.view.dark = settings.pdf_dark && p.dark;
        self.pane.view.layout = crate::pdf::view::Layout::from_setting(&settings.pdf_layout);
        if self.pdf_compare_pane(ui, p, backend, settings) {
            return false;
        }
        self.ensure_panel_diagnostics();
        let problems_open = settings.sidebar_open
            && !self.focus_mode
            && self.panels.side_panel == super::panels::SidePanel::Problems;
        let build = &self.build;
        let combined_diags = build.panel_diagnostics_slice();
        let source = |f: &str, from: usize, to: usize| build.cached_source_excerpt(f, from, to);
        let b = build.pane_build(combined_diags, problems_open, &source);
        self.pane.allow_shortcuts =
            !self.modal_open() && !self.app_modal_open && self.menu.is_none();
        self.pane.share_visible = settings.share_enabled;
        self.pane.share_active = settings.share_of(&self.root).is_some();
        let actions = self.pane.show(ui, p, &b);
        self.build.flush_missing_sources(backend, &self.info.root);
        self.handle_pane_actions(ui.ctx(), actions, backend, settings)
    }

    fn handle_pane_actions(
        &mut self,
        ctx: &eframe::egui::Context,
        actions: Vec<PaneAction>,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        let mut settings_changed = false;
        for a in actions {
            match a {
                PaneAction::Problems => {
                    if self.toggle_side(super::panels::SidePanel::Problems, backend, settings) {
                        settings_changed = true;
                    }
                }
                PaneAction::OpenProblems => {
                    self.open_side(super::panels::SidePanel::Problems, backend, settings);
                    settings_changed = true;
                }
                PaneAction::RawLog(open) => {
                    self.build.raw_log_open = open;
                    if open {
                        self.panels.history.clear_viewer();
                        if settings.layout == "editor" {
                            settings.layout = "split".into();
                            settings_changed = true;
                        }
                    } else if !self.pane.has_pdf() {
                        let seq = self.build.seq;
                        self.spawn(backend, move |shell| Msg::Pdf {
                            seq,
                            result: shell.read_pdf(),
                        });
                    }
                }
                PaneAction::SourceClick(page, x, y) => {
                    self.spawn(backend, move |shell| {
                        Msg::SourceHit(shell.synctex_backward(page as u32, x as f64, y as f64))
                    });
                }
                PaneAction::CommentAt { page, x, y, quote } => {
                    Self::job(
                        backend,
                        move |shell| shell.synctex_backward(page as u32, x as f64, y as f64),
                        move |ws, b, res| {
                            match res {
                            Ok(Some(hit)) => {
                                if !is_editable_source(
                                    &hit.path,
                                    hit.inside_project,
                                    &ws.info.config.outdir,
                                ) {
                                    ws.notice(
                                        "That text comes from a generated or system file, not from your project.",
                                        Tone::Info,
                                    );
                                } else {
                                    if ws.saves.buffers.is_dirty(&hit.path) {
                                        ws.notice(UNBUILT_EDITS, Tone::Info);
                                    }
                                    ws.add_comment_with_quote(
                                        b,
                                        hit.path,
                                        hit.line as usize,
                                        quote,
                                    );
                                }
                            }
                            Ok(None) => ws.notice(
                                "No source location matches this PDF position. Compile with SyncTeX and try again.",
                                Tone::Info,
                            ),
                            Err(e) => {
                                ws.notice(format!("Couldn't locate source for comment: {e}"), Tone::Info);
                            }
                        }
                        },
                    );
                }
                PaneAction::OpenUrl(url) => {
                    self.spawn(backend, move |shell| Msg::Done(shell.open_url(url)));
                }
                PaneAction::Goto(file, line) => self.goto(backend, &file, line),
                PaneAction::AddPackage(pkg) => self.add_package(backend, settings, pkg),
                PaneAction::SwitchEngine(engine) => {
                    if let Some(eng) = parse_engine(&engine) {
                        self.set_config(backend, settings, |c| c.engine = eng);
                    }
                }
                PaneAction::EnableShellEscape => {
                    // Never auto-trust an untrusted project (`BD-8`): route through trust settings.
                    if !self.trusted {
                        self.open_project_trust_settings();
                    } else {
                        self.set_config(backend, settings, |c| c.shell_escape = true);
                    }
                }
                PaneAction::FixWithAi(diag) => {
                    self.ai_fix_diagnostic(&diag, backend, settings);
                    settings_changed = true;
                }
                PaneAction::Export => self.export(backend, settings, Save::Pdf),
                PaneAction::Share(anchor) => self.open_share(settings, anchor),
                PaneAction::OpenExternally => {
                    self.spawn(backend, |shell| Msg::Done(shell.open_pdf_externally()));
                }
                PaneAction::Compare => {
                    if self.open_pdf_compare(backend) && settings.layout == "editor" {
                        settings.layout = "split".into();
                        settings_changed = true;
                    }
                }
                PaneAction::Present => self.present_with(ctx, backend),
                PaneAction::PresentConsole => self.present_with_console(ctx, backend),
                PaneAction::Layout(l) => {
                    settings.pdf_layout = l.into();
                    settings_changed = true;
                }
                PaneAction::ReadLog => {
                    let id = self.build.diag_gen;
                    self.spawn(backend, move |shell| Msg::Log(id, shell.read_log()));
                }
                PaneAction::InstallTool(tool) => {
                    self.spawn(backend, move |shell| {
                        Msg::Done(
                            shell.open_install_terminal(lemmata_shell::InstallRequest::Tool(tool)),
                        )
                    });
                }
                PaneAction::OpenTerminal(file) => {
                    self.spawn(backend, move |shell| {
                        Msg::Done(
                            shell.open_install_terminal(lemmata_shell::InstallRequest::Package {
                                file,
                            }),
                        )
                    });
                }
            }
        }
        settings_changed
    }

    fn add_package(&mut self, backend: &Backend, settings: &Settings, pkg: String) {
        // The main file is saved first, so the package goes into what the user sees.
        let main = self.info.main.clone();
        if self.saves.buffers.is_dirty(&main) {
            self.saves.no_build.insert(main.clone().into());
            self.write(backend, &main, settings);
            self.adding_package = Some(pkg);
        } else {
            self.spawn(backend, move |shell| {
                Msg::PackageAdded(shell.add_package(pkg))
            });
        }
    }

    /// A file was saved: the build it asks for, and a package waiting for the main file.
    pub fn after_save(&mut self, backend: &Backend, settings: &Settings, path: &str) {
        let quiet = self.saves.no_build.remove(path);
        let auto = self.saves.auto_writes.remove(path);
        if settings.auto_compile && !quiet {
            self.build_soon(auto, false);
            if self.build.building {
                self.cancel_running_for_edit(backend);
            }
        }
        if *path == self.info.main
            && let Some(pkg) = self.adding_package.take()
        {
            self.spawn(backend, move |shell| {
                Msg::PackageAdded(shell.add_package(pkg))
            });
        }
    }

    /// A build's, the PDF's or an export's message; others are handed back.
    pub fn on_build_msg(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        msg: Msg,
    ) -> Option<Msg> {
        match msg {
            Msg::Built(seq, result) => {
                if seq == self.build.seq {
                    self.build.building = false;
                }
                let was_cancelled = self.build.cancelled_seq == Some(seq);
                if was_cancelled {
                    self.build.cancelled_seq = None;
                }
                let (arxiv, export) = self.build.take_waiting(seq);
                if seq != self.build.seq {
                    return None;
                }
                // Never drop a completed `Status::Success` outcome + PDF (or a failure when no
                // replacement build is queued) just because `was_cancelled` raced with completion.
                let cancelled_outcome = matches!(&result, Ok(o) if o.status == Status::Cancelled)
                    || (was_cancelled
                        && self.build.deadline.is_some()
                        && !matches!(&result, Ok(o) if o.status == Status::Success));
                match result {
                    Ok(_) if cancelled_outcome => {
                        if let Some((_, what)) = export {
                            self.offer_stale_export(what);
                        }
                    }
                    Ok(o) => {
                        self.build.diagnostics = o.diagnostics.clone();
                        self.build.diag_gen += 1;
                        self.build
                            .prefetch_diagnostic_sources(backend, &self.info.root);
                        self.build.finished_at = Some(std::time::SystemTime::now());
                        let prev_freshness = self.build.pdf_freshness;
                        self.build.pdf_freshness = o.pdf_freshness;
                        // A failed build with no PDF opens Problems in the left sidebar.
                        if matches!(o.status, Status::Failed | Status::Timeout)
                            && o.pdf.is_none()
                            && self.build.errors() > 0
                        {
                            self.build.want_problems = true;
                        }
                        let wrote = o.pdf.is_some();
                        let has_display_pdf = o.display_pdf().is_some();
                        let ok = o.status == Status::Success;
                        // Without a new PDF the one shown stays, and so does what it covers.
                        let focus = self.build.focus_running.take();
                        if wrote {
                            self.build.partial = focus;
                        }
                        self.build.outcome = Some(o);
                        self.refresh_synctex_flag(backend);
                        if wrote {
                            self.build.pdf_loading = true;
                            self.spawn(backend, move |shell| Msg::Pdf {
                                seq,
                                result: shell.read_pdf(),
                            });
                            // The library thumbnail, at most every two minutes.
                            if self
                                .build
                                .last_thumbnail
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(120))
                            {
                                self.build.last_thumbnail = Some(Instant::now());
                                self.pane.view.request_png();
                            }
                        } else if !self.pane.has_pdf()
                            || (has_display_pdf
                                && prev_freshness == PdfFreshness::PartialWithErrors)
                        {
                            // No new PDF (up to date, or failed with a surviving `.last-good.pdf`):
                            // load the best available PDF without blanking the viewer if none exists.
                            self.build.pdf_loading = true;
                            self.spawn(backend, move |shell| Msg::Pdf {
                                seq,
                                result: shell.read_pdf(),
                            });
                        }
                        if let Some((_, req)) = arxiv {
                            if ok {
                                backend.save(
                                    self.project,
                                    Save::Arxiv {
                                        flatten: req.flatten,
                                        include_readme: req.include_readme,
                                    },
                                    format!("{}-arxiv.zip", self.info.name),
                                );
                            } else {
                                self.push_notice(
                                    Notice::new(
                                        "The document doesn't build without errors, so arXiv would likely reject it. Fix the errors in Logs first.",
                                        Tone::Info,
                                    )
                                    .action(NoticeAction::ArxivAnyway {
                                        flatten: req.flatten,
                                        include_readme: req.include_readme,
                                    }),
                                );
                            }
                        }
                        if let Some((_, what)) = export {
                            if ok {
                                backend.save(self.project, what, self.export_name(what));
                            } else if wrote {
                                // Built from the latest edits, with errors left: nothing is out of date.
                                let n = self.build.errors();
                                self.push_notice(
                                    Notice::new(
                                        format!("The PDF has {n} error{}, but it includes your latest edits.", if n == 1 { "" } else { "s" }),
                                        Tone::Info,
                                    )
                                    .action(NoticeAction::ExportAnyway(what)),
                                );
                            } else {
                                self.offer_stale_export(what);
                            }
                        }
                    }
                    Err(e) => {
                        self.build.outcome = None;
                        self.build.pdf_freshness = if self.pane.has_pdf() {
                            PdfFreshness::Stale
                        } else {
                            PdfFreshness::None
                        };
                        self.build.diagnostics = vec![Diagnostic {
                            severity: Severity::Error,
                            kind: Kind::Other,
                            file: None,
                            line: None,
                            message: e,
                            hint: None,
                            fix: None,
                            secondary: false,
                        }];
                        self.build.diag_gen += 1;
                        self.build.want_problems = true;
                        if let Some((_, what)) = export {
                            self.offer_stale_export(what);
                        }
                    }
                }
            }
            Msg::Pdf {
                seq,
                result: Ok(bytes),
            } if seq == self.build.seq => {
                self.build.pdf_loading = false;
                if self.presenting.presentation.is_some() {
                    let pdf_arc = std::sync::Arc::new(bytes.clone());
                    let ctx = backend.ctx().clone();
                    let drift = self.presenting.presentation.as_mut().and_then(|pres| {
                        let existing_notes: HashMap<usize, String> = pres
                            .tex_notes
                            .iter()
                            .map(|(&k, v)| (k, v.clone()))
                            .collect();
                        pres.reload_pdf(&ctx, pdf_arc, existing_notes)
                    });
                    if let Some(msg) = drift {
                        self.notice(msg, Tone::Info);
                    }
                    self.load_present_notes(backend);
                }
                let replaced = self.pane.view.latest_bytes();
                self.pane.view.load(bytes);
                self.note_build_pdf(seq, replaced);
                self.refresh_synctex_flag(backend);
            }
            // No PDF has been built yet, or an older read answered late.
            Msg::Pdf { seq, .. } => {
                if seq == self.build.seq {
                    self.build.pdf_loading = false;
                }
            }
            // Until the build has finished: a late read must not cover its final PDF.
            Msg::EarlyPdf {
                seq,
                result: Ok(bytes),
            } if seq == self.build.seq && self.build.building => {
                let replaced = self.pane.view.latest_bytes();
                self.pane.view.load(bytes);
                self.note_build_pdf(seq, replaced);
            }
            Msg::EarlyPdf { .. } => {}
            Msg::Synced(Ok(boxes)) => {
                let pause_count = self.build.pending_sync_pause.take();
                if let Some((page, page_boxes)) = pick_forward_sync_boxes(&boxes, pause_count) {
                    self.build.raw_log_open = false;
                    self.panels.history.clear_viewer();
                    let ctx = backend.ctx().clone();
                    self.pane.view.show_boxes(&ctx, page, &page_boxes);
                } else {
                    self.notice(
                        "No PDF position matches this line. Position data is written when a build finishes; compile the document and try again.",
                        Tone::Info,
                    );
                }
            }
            Msg::Synced(Err(e)) => {
                self.build.pending_sync_pause = None;
                self.notice(
                    format!("Couldn't jump to the PDF: {e}. Position data is written when a build finishes."),
                    Tone::Info,
                );
            }
            Msg::SourceHit(Ok(Some(hit))) => {
                if !is_editable_source(&hit.path, hit.inside_project, &self.info.config.outdir) {
                    self.notice("That text comes from a generated or system file, not from your project.", Tone::Info);
                } else {
                    if self.saves.buffers.is_dirty(&hit.path) {
                        self.notice(UNBUILT_EDITS, Tone::Info);
                    }
                    self.goto(backend, &hit.path, hit.line as usize);
                }
            }
            Msg::SourceHit(Ok(None)) => self.notice(
                "No source location matches this PDF position. Position data is written when a build finishes; compile and try again.",
                Tone::Info,
            ),
            Msg::SourceHit(Err(e)) => self.notice(format!("Couldn't jump to the source: {e}"), Tone::Info),
            Msg::Log(id, log) => self.pane.problems.set_log(id, log),
            Msg::Cleaned(Ok(n)) => {
                self.pane.set_has_synctex(false);
                self.notice(if n > 0 { "Cleared the cached files." } else { "Nothing to clear." }, Tone::Ok);
                self.after_saving(backend, settings, |ws, _| ws.build_soon(false, false));
            }
            Msg::Cleaned(Err(e)) => self.notice(e, Tone::Error),
            Msg::SaveTo(project, _, None) if project == self.project => {
                self.presenting.pending_annotated_export = None;
            }
            Msg::SaveTo(project, Save::AnnotatedPdf { include_notes }, Some(dest))
                if project == self.project =>
            {
                let name = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let (bytes, preloaded_store) = match self.presenting.pending_annotated_export.take() {
                    Some((bytes, store)) => (bytes, Some(store)),
                    None => {
                        let Some(bytes) = self.pane.view.shown_bytes() else {
                            self.notice("There is no PDF to export.", Tone::Error);
                            return None;
                        };
                        (bytes, None)
                    }
                };
                if let Some(pres) = &mut self.presenting.presentation {
                    pres.set_status("Exporting annotated PDF…");
                }
                let what = Save::AnnotatedPdf { include_notes };
                let root = self.info.root.clone();
                self.spawn(backend, move |_shell| {
                    let store = preloaded_store
                        .unwrap_or_else(|| crate::pdf::present::PresenterStore::load(&root));
                    let res = crate::pdf::present::export_annotated_pdf(
                        &bytes,
                        &store.annotations,
                        &store.notes,
                        &store.whiteboards,
                        include_notes,
                        store.swap_notes_half,
                    )
                    .and_then(|pdf| {
                        std::fs::write(&dest, pdf).map_err(|e| format!("Could not save PDF: {e}"))
                    })
                    .map(|_| 1);
                    Msg::Exported(what, name.clone(), res)
                });
            }
            Msg::SaveTo(project, what, Some(dest)) if project == self.project => {
                let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dest = dest.to_string_lossy().into_owned();
                self.spawn(backend, move |shell| {
                    let r = match what {
                        Save::Pdf => shell.export_pdf(dest).map(|_| 1),
                        Save::AnnotatedPdf { .. } => unreachable!(),
                        Save::Zip => shell.export_zip(dest, true),
                        Save::Arxiv {
                            flatten,
                            include_readme,
                        } => shell.export_arxiv_with(
                            std::path::PathBuf::from(dest),
                            lemmata_project::export::ArxivOptions {
                                strip_comments: true,
                                flatten,
                                include_readme,
                            },
                        ),
                    };
                    Msg::Exported(what, name.clone(), r)
                });
            }
            Msg::Exported(what, name, Ok(n)) => match what {
                Save::Pdf if self.info.config.draft => self.push_notice(
                    Notice::new(format!("Saved {name}, but it was built in Fast (draft) mode, so figures are empty boxes."), Tone::Info)
                        .action(NoticeAction::DraftOff),
                ),
                Save::Pdf if !self.info.config.include_only.is_empty() => {
                    let count = self.info.config.include_only.len();
                    let chapters = self.main_included_chapters();
                    let text = if !chapters.is_empty() {
                        format!(
                            "Saved {name}, but only {count} of {} chapters were included (\\includeonly).",
                            chapters.len()
                        )
                    } else {
                        format!(
                            "Saved {name}, but partial chapter filtering (\\includeonly) is active."
                        )
                    };
                    self.push_notice(
                        Notice::new(text, Tone::Info).action(NoticeAction::IncludeAllChapters),
                    );
                }
                Save::Pdf => self.notice(format!("Saved {name}."), Tone::Info),
                Save::AnnotatedPdf { include_notes } => {
                    if let Some(pres) = &mut self.presenting.presentation {
                        pres.mark_exported();
                        pres.set_status(format!("Saved {name}"));
                    }
                    let kind = if include_notes {
                        "annotated slides with speaker notes"
                    } else {
                        "annotated slides"
                    };
                    self.notice(format!("Saved {kind} to {name}."), Tone::Ok);
                }
                Save::Zip => self.notice(format!("Saved {n} files, with the latest PDF, to {name}."), Tone::Ok),
                Save::Arxiv {
                    flatten: true,
                    include_readme: true,
                } => self.notice(format!("Exported {n} files with the sources merged into one .tex file, comments removed, and 00README.json included."), Tone::Info),
                Save::Arxiv {
                    flatten: true,
                    include_readme: false,
                } => self.notice(format!("Exported {n} files with the sources merged into one .tex file and comments removed."), Tone::Info),
                Save::Arxiv {
                    flatten: false,
                    include_readme: true,
                } => self.notice(format!("Exported {n} files with comments removed, including the compiled bibliography and 00README.json."), Tone::Info),
                Save::Arxiv {
                    flatten: false,
                    include_readme: false,
                } => self.notice(format!("Exported {n} files with comments removed, including the compiled bibliography."), Tone::Info),
            },
            Msg::Exported(Save::AnnotatedPdf { .. }, _, Err(e)) => {
                if let Some(pres) = &mut self.presenting.presentation {
                    pres.set_status(format!("Export failed: {e}"));
                }
                self.notice(e, Tone::Error);
            }
            Msg::Exported(_, _, Err(e)) => self.notice(e, Tone::Error),
            Msg::PackageAdded(Ok(())) => {
                // Read the main file again, with its new \usepackage; text typed meanwhile asks first.
                let main = self.info.main.clone();
                self.reload(backend, &main);
                self.run_build(backend, false);
            }
            Msg::PackageAdded(Err(e)) => self.open_error = Some(e),
            Msg::Event(lemmata_shell::Event::BuildProgress(note)) => self.build.note = Some(note),
            // The first pass's PDF while the build settles references: shown at once, replaced
            // by the final one under the same build number.
            Msg::Event(lemmata_shell::Event::EarlyPdf(path)) if self.build.building => {
                let seq = self.build.seq;
                self.build.note = Some("Updating references…".into());
                self.spawn(backend, move |_| Msg::EarlyPdf {
                    seq,
                    result: lemmata_env::fs::read(&path).map_err(|e| e.to_string()),
                });
            }
            Msg::Event(lemmata_shell::Event::BuildStarted) => {}
            Msg::Event(lemmata_shell::Event::EngineChanged(engine)) => {
                self.apply_magic_engine(engine);
            }
            Msg::Done(Err(e)) => self.notice(e, Tone::Error),
            other => return Some(other),
        }
        None
    }

    /// Runs a toast's button.
    pub fn notice_action(&mut self, backend: &Backend, settings: &Settings, a: NoticeAction) {
        match a {
            NoticeAction::ArxivAnyway {
                flatten,
                include_readme,
            } => backend.save(
                self.project,
                Save::Arxiv {
                    flatten,
                    include_readme,
                },
                format!("{}-arxiv.zip", self.info.name),
            ),
            NoticeAction::IncludeAllChapters => self.clear_include_only(backend, settings),
            NoticeAction::RetryDiff {
                git_rev,
                snapshot_id,
                label,
                mode,
            } => self.retry_latexdiff(backend, settings, git_rev, snapshot_id, label, mode),
            NoticeAction::BuildExport(what) => {
                if !self.tex_ready {
                    self.build.export = None;
                    self.build.deadline = None;
                    self.notice(
                        "TeX isn't installed, so the document can't be built before export.",
                        Tone::Info,
                    );
                    if self.pane.has_pdf() {
                        self.push_notice(
                            Notice::new(
                                "Export the older PDF without compiling your latest edits?",
                                Tone::Info,
                            )
                            .action(NoticeAction::ExportOlder(what)),
                        );
                    }
                } else if self.build.export.is_none() {
                    self.build.export = Some((self.build.seq + 1, what));
                    self.build_soon(false, false);
                }
            }
            NoticeAction::ExportOlder(what) | NoticeAction::ExportAnyway(what) => {
                backend.save(self.project, what, self.export_name(what))
            }
            NoticeAction::DraftOff => self.set_config(backend, settings, |c| c.draft = false),
            NoticeAction::LinkZotero => self.link_zotero(backend, settings),
            NoticeAction::UndoFiles => self.undo_files(backend, settings),
            NoticeAction::ProjectSettings => self.open_project_trust_settings(),
            NoticeAction::PasteAsText(path, from, table, text) => {
                if let Some(ed) = self.tabs.editors.get_mut(&path) {
                    let to = from.saturating_add(table.chars().count());
                    if to <= ed.doc.len() && ed.doc.slice(from, to) == table {
                        ed.replace_range(from, to, &text);
                        ed.refocus = true;
                        ed.mark_reported();
                        self.saves
                            .buffers
                            .edit(&path, Instant::now(), Self::autosave_ms(settings));
                    }
                }
            }
            NoticeAction::AddPackage(pkg) => self.add_package(backend, settings, pkg),
            NoticeAction::Download(code) => {
                self.notice(
                    format!(
                        "Downloading the {} dictionary…",
                        crate::writing::spell::label(&code)
                    ),
                    Tone::Info,
                );
                self.spawn_async(backend, move |shell| async move {
                    let r = shell.spell_download(code.clone()).await;
                    Msg::SpellDownloaded(code, r)
                });
            }
        }
    }

    /// Changes lemmata.toml without building (words, ignored rules).
    pub fn update_config(
        &mut self,
        backend: &Backend,
        change: impl FnOnce(&mut lemmata_project::Config),
    ) {
        let mut next = self.info.config.clone();
        change(&mut next);
        if next != self.info.config {
            self.info.config = next.clone();
            self.write_config(backend, next);
        }
    }

    /// Writes lemmata.toml one write at a time, the newest choice last: two quick changes can't
    /// land on disk in the wrong order, and an older write's answer can't undo the newer one.
    fn write_config(&mut self, backend: &Backend, next: lemmata_project::Config) {
        self.write_config_with(backend, next, None);
    }

    /// Serializes a `lemmata.toml` write behind any in-flight `write_config` job (`BUG-082`).
    /// When `on_done` is `Some`, its callback handles the result (and is never dropped by
    /// coalescing); otherwise consecutive plain writes coalesce to the newest config.
    pub(super) fn write_config_with(
        &mut self,
        backend: &Backend,
        next: lemmata_project::Config,
        on_done: Option<super::ConfigDone>,
    ) {
        self.config_waiting = false;
        if self.config_writing {
            if on_done.is_none()
                && let Some(back) = self.config_queued.back_mut()
                && back.on_done.is_none()
            {
                back.config = next;
                return;
            }
            self.config_queued.push_back(super::ConfigWrite {
                config: next,
                on_done,
            });
            return;
        }
        self.config_writing = true;
        Workspace::job(
            backend,
            move |shell| shell.set_config(next),
            move |ws, b, r| {
                ws.config_writing = false;
                if let Some(done) = on_done {
                    done(ws, b, r);
                    if let Some(newer) = ws.config_queued.pop_front() {
                        ws.write_config_with(b, newer.config, newer.on_done);
                    }
                } else {
                    match ws.config_queued.pop_front() {
                        Some(newer) => ws.write_config_with(b, newer.config, newer.on_done),
                        None => ws.on_info(b, r),
                    }
                }
            },
        );
    }

    /// Changes lemmata.toml, then saves everything and builds with the new settings.
    pub fn set_config(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        change: impl FnOnce(&mut lemmata_project::Config),
    ) {
        let mut next = self.info.config.clone();
        change(&mut next);
        if next == self.info.config {
            return;
        }
        self.info.config = next;
        self.config_waiting = true;
        self.build.after_config = true;
        // Write the latest `ws.info.config` once saves finish so intervening `update_config`
        // edits (e.g. adding a dictionary word) are never clobbered by a stale snapshot.
        self.after_saving(backend, settings, |ws, b| {
            let latest = ws.info.config.clone();
            ws.write_config(b, latest);
        });
    }

    /// Fails any writes still marked `in_flight` when no backend worker remains for this project
    /// generation, so `Quit::Saving` cannot deadlock (BUG-019).
    pub(crate) fn fail_stuck_writes(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        reason: &str,
    ) {
        let stuck: Vec<String> = self.saves.in_flight.iter().cloned().collect();
        for path in stuck {
            let _ = self.on_msg(
                backend,
                settings,
                Msg::FileWritten {
                    project: self.project,
                    path,
                    written: String::new(),
                    result: Err(reason.to_owned()),
                },
            );
        }
    }

    /// Test helper mirroring `Workspace::write` except the spawned worker panics before returning
    /// `Msg::FileWritten`, exercising `BUG-019`'s panic-to-`FileWritten(Err)` recovery end to end.
    #[cfg(test)]
    pub(crate) fn write_panicking(&mut self, backend: &Backend, path: &str) {
        if self.saves.in_flight.contains(path) {
            return;
        }
        if self.saves.buffers.begin_write(path).is_none() {
            return;
        }
        self.saves.in_flight.insert(path.into());
        backend.spawn_project_write(self.project, path.to_owned(), |_| {
            panic!("simulated write worker panic")
        });
    }

    /// Test helper simulating an orphaned `in_flight` entry whose worker vanished without ever
    /// calling `begin_write`, exercising `App::reconcile_stuck_writes`.
    #[cfg(test)]
    pub(crate) fn mark_orphaned_in_flight(&mut self, path: &str) {
        self.saves.in_flight.insert(path.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_waits_for_the_build_that_replaced_its_build() {
        let req = ArxivRequest {
            flatten: true,
            include_readme: true,
        };
        let mut b = BuildState {
            seq: 5,
            building: true,
            export: Some((4, Save::Pdf)),
            arxiv: Some((4, req)),
            ..Default::default()
        };
        // Build 4 ended after build 5 started: its exports move over, and nothing is reported yet.
        assert_eq!(b.take_waiting(4), (None, None));
        assert_eq!((b.export, b.arxiv), (Some((5, Save::Pdf)), Some((5, req))));
        // Build 5 itself finishing hands them out.
        b.building = false;
        assert_eq!(b.take_waiting(5), (Some((5, req)), Some((5, Save::Pdf))));
        assert!(b.export.is_none() && b.arxiv.is_none());
        // After a Stop nothing is waiting for a later build.
        let mut b = BuildState {
            seq: 6,
            export: Some((5, Save::Pdf)),
            ..Default::default()
        };
        assert_eq!(b.take_waiting(5), (None, None));
        assert!(b.export.is_none());
    }

    #[test]
    fn generated_and_outside_files_are_not_opened_from_the_pdf() {
        assert!(is_editable_source("chapters/a.tex", true, ".lemmata/build"));
        assert!(!is_editable_source(
            ".lemmata/build/main.toc",
            true,
            ".lemmata/build"
        ));
        assert!(!is_editable_source(
            "/usr/share/x.cls",
            false,
            ".lemmata/build"
        ));
        // "build" is the build folder, "builder.tex" is not in it.
        assert!(is_editable_source("builder.tex", true, "build"));
    }

    #[test]
    fn source_excerpt_handles_zero_inverted_and_huge_bounds_without_panicking() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("chap.tex"), "one\r\ntwo\nthree\r\nfour").unwrap();

        // Direct pure slicing checks.
        let raw = "one\r\ntwo\nthree\r\nfour";
        assert_eq!(slice_excerpt(raw, 0, 0), Vec::<String>::new());
        assert_eq!(slice_excerpt(raw, 0, 3), Vec::<String>::new());
        assert_eq!(slice_excerpt(raw, 4, 2), Vec::<String>::new());
        assert_eq!(slice_excerpt(raw, 1, 1), vec!["one".to_owned()]);
        assert_eq!(
            slice_excerpt(raw, 2, 3),
            vec!["two".to_owned(), "three".to_owned()]
        );
        assert_eq!(
            slice_excerpt(raw, 1, usize::MAX),
            vec![
                "one".to_owned(),
                "two".to_owned(),
                "three".to_owned(),
                "four".to_owned()
            ]
        );
        assert_eq!(
            slice_excerpt(raw, usize::MAX, usize::MAX),
            Vec::<String>::new()
        );

        // Off-thread excerpt caching via `Workspace::job` (`BUG-163`).
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = Settings::default();
        ws.build.diag_gen = 1;

        // Cache miss returns empty without blocking UI thread, then queues background load.
        assert_eq!(
            ws.build.cached_source_excerpt("chap.tex", 1, 1),
            Vec::<String>::new()
        );
        assert_eq!(
            ws.build.cached_source_excerpt("missing.tex", 1, 3),
            Vec::<String>::new()
        );
        ws.build.flush_missing_sources(&backend, &ws.info.root);

        let deadline = Instant::now() + Duration::from_secs(5);
        while ws.build.cached_source_excerpt("chap.tex", 1, 1).is_empty() {
            assert!(
                Instant::now() < deadline,
                "timed out loading source excerpt"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            ws.build.cached_source_excerpt("chap.tex", 2, 3),
            vec!["two".to_owned(), "three".to_owned()]
        );
        assert_eq!(
            ws.build.cached_source_excerpt("missing.tex", 1, 3),
            Vec::<String>::new()
        );

        // Updating the file refreshes the excerpt once `diag_gen` advances.
        std::fs::write(proj.join("chap.tex"), "updated\nline").unwrap();
        assert_eq!(
            ws.build.cached_source_excerpt("chap.tex", 1, 1),
            vec!["one".to_owned()],
            "cached within the same diag_gen"
        );
        ws.build.diag_gen = 2;
        assert_eq!(
            ws.build.cached_source_excerpt("chap.tex", 1, 1),
            Vec::<String>::new()
        );
        ws.build.flush_missing_sources(&backend, &ws.info.root);
        let deadline = Instant::now() + Duration::from_secs(5);
        while ws.build.cached_source_excerpt("chap.tex", 1, 1).is_empty() {
            assert!(
                Instant::now() < deadline,
                "timed out refreshing source excerpt"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            ws.build.cached_source_excerpt("chap.tex", 1, 1),
            vec!["updated".to_owned()]
        );
    }

    #[test]
    fn all_panel_diagnostics_caches_by_diag_gen_and_merges_lsp_without_duplicates() {
        // BUG-160: merged diagnostics are cached on `BuildState` keyed by `diag_gen`, avoiding
        // per-frame cloning and nested scans across `problems_sidebar` and `pdf_pane`.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\badcmd\n\\end{document}\n",
        )
        .unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);

        ws.tabs.editors.insert(
            "main.tex".into(),
            crate::editor::view::Editor::new(
                "\\documentclass{article}\n\\begin{document}\n\\badcmd\n\\end{document}\n",
                true,
            ),
        );
        ws.build.diagnostics = vec![
            Diagnostic {
                severity: Severity::Error,
                kind: Kind::Other,
                file: Some("./main.tex".into()),
                line: Some(2),
                message: "Build error".into(),
                hint: None,
                fix: None,
                secondary: false,
            },
            Diagnostic {
                severity: Severity::Warning,
                kind: Kind::Other,
                file: Some("main.tex".into()),
                line: Some(3),
                message: "Build warning".into(),
                hint: None,
                fix: None,
                secondary: false,
            },
        ];
        ws.lsp.diagnostics.insert(
            "main.tex".into(),
            vec![
                // Masked by build Error on line 2.
                crate::lsp::Diagnostic {
                    line: 2,
                    start_col: None,
                    end_col: None,
                    severity: crate::lsp::Severity::Warning,
                    message: "LSP warning masked".into(),
                },
                // NOT masked: LSP Error outranks build Warning on line 3.
                crate::lsp::Diagnostic {
                    line: 3,
                    start_col: Some(0),
                    end_col: Some(7),
                    severity: crate::lsp::Severity::Error,
                    message: "Undefined control sequence".into(),
                },
                // Duplicate of the previous LSP Error on line 3.
                crate::lsp::Diagnostic {
                    line: 3,
                    start_col: Some(0),
                    end_col: Some(7),
                    severity: crate::lsp::Severity::Error,
                    message: "Undefined control sequence".into(),
                },
            ],
        );
        ws.build.diag_gen = 1;

        let first_len = {
            let merged = ws.all_panel_diagnostics();
            assert_eq!(merged.len(), 3, "2 build + 1 unique unmasked LSP error");
            assert_eq!(merged[2].message, "Undefined control sequence (\\badcmd)");
            merged.len()
        };
        assert_eq!(ws.build.panel_diagnostics_builds, 1);

        // 10 repeated frames at the same `diag_gen`: zero rebuilds!
        for _ in 0..10 {
            assert_eq!(ws.all_panel_diagnostics().len(), first_len);
        }
        assert_eq!(
            ws.build.panel_diagnostics_builds, 1,
            "BUG-160: repeated calls within the same diag_gen must hit cache"
        );

        // Bumping `diag_gen` invalidates and rebuilds once.
        ws.lsp.diagnostics.clear();
        ws.build.diag_gen = 2;
        assert_eq!(ws.all_panel_diagnostics().len(), 2);
        assert_eq!(ws.build.panel_diagnostics_builds, 2);
    }

    #[test]
    fn math_and_tabular_fallback_line_finds_closing_end_ignoring_comments_and_nesting() {
        let lines: Vec<String> = [
            "\\documentclass{article}",
            "\\begin{document}",
            "% \\begin{align} commented out",
            "Plain prose.",
            "\\begin{align}",
            "  a &= \\begin{bmatrix}",
            "    1 & 2 \\\\",
            "    3 & 4",
            "  \\end{bmatrix} \\\\",
            "  % \\end{align} commented out",
            "  b &= c",
            "\\end{align}",
            "\\begin{table}",
            "\\begin{tabular}{ll}",
            "  x & y \\\\",
            "\\end{tabular}",
            "\\end{table}",
            "\\end{document}",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        // Outside math/tabular: no fallback.
        assert_eq!(math_or_tabular_fallback_line(&lines, 4), None);
        // Inside nested bmatrix inside align: resolves to outer `\end{align}` (line 12).
        assert_eq!(math_or_tabular_fallback_line(&lines, 7), Some(12));
        // Inside align after commented `\end{align}`: resolves to real `\end{align}` (line 12).
        assert_eq!(math_or_tabular_fallback_line(&lines, 11), Some(12));
        // On `\end{align}` itself: already at closing line -> None.
        assert_eq!(math_or_tabular_fallback_line(&lines, 12), None);
        // Inside tabular inside table float: resolves to `\end{tabular}` (line 16), not `\end{table}`.
        assert_eq!(math_or_tabular_fallback_line(&lines, 15), Some(16));
    }

    #[test]
    fn beamer_pause_count_ignores_comments_escaped_slashes_and_verbatim() {
        let lines: Vec<String> = [
            "\\begin{frame}{Demo}",
            "First point",
            "% \\pause commented out",
            "Line break \\\\pause not a pause",
            "Inline \\verb|\\pause| ignored",
            "\\pause",
            "Second point",
            "\\pause",
            "Third point \\pause Fourth point",
            "\\end{frame}",
            "Outside frame \\pause",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        assert_eq!(beamer_pause_count(&lines, 2, Some(0)), Some(0));
        assert_eq!(beamer_pause_count(&lines, 5, Some(0)), Some(0));
        assert_eq!(beamer_pause_count(&lines, 7, Some(0)), Some(1));
        // Before same-line `\pause` on line 9: 2 pauses; after it: 3 pauses.
        assert_eq!(beamer_pause_count(&lines, 9, Some(5)), Some(2));
        assert_eq!(beamer_pause_count(&lines, 9, Some(25)), Some(3));
        // Outside frame: None.
        assert_eq!(beamer_pause_count(&lines, 11, Some(0)), None);
    }

    #[test]
    fn pick_forward_sync_boxes_breaks_beamer_ties_and_keeps_multi_boxes() {
        let mk = |page, h, v, w| lemmata_synctex::PdfBox {
            page,
            x: h,
            y: v,
            h,
            v,
            width: w,
            height: 12.0,
        };
        // Beamer overlay across consecutive pages 4, 5, 6 at identical coordinates.
        let overlays = vec![
            mk(4, 72.0, 200.0, 120.0),
            mk(4, 72.0, 216.0, 90.0),
            mk(5, 72.0, 200.0, 120.0),
            mk(5, 72.0, 216.0, 90.0),
            mk(6, 72.0, 200.0, 120.0),
        ];
        // pause_count = 1 picks second overlay (page 5) and keeps BOTH wrapped boxes on page 5!
        let (page, boxes) = pick_forward_sync_boxes(&overlays, Some(1)).unwrap();
        assert_eq!(page, 5);
        assert_eq!(boxes.len(), 2);

        // pause_count beyond overlay count clamps cleanly to last overlay (page 6).
        let (page, boxes) = pick_forward_sync_boxes(&overlays, Some(5)).unwrap();
        assert_eq!(page, 6);
        assert_eq!(boxes.len(), 1);

        // Wrapped paragraph spanning page 2 bottom -> page 3 top (different y coords) is NOT
        // treated as Beamer overlay: always stays on page 2.
        let wrapped = vec![mk(2, 72.0, 710.0, 200.0), mk(3, 72.0, 80.0, 150.0)];
        let (page, _) = pick_forward_sync_boxes(&wrapped, Some(1)).unwrap();
        assert_eq!(page, 2);
    }

    #[test]
    fn counts_follow_the_problems_list_once_it_is_made() {
        let d = |severity, message: &str| Diagnostic {
            severity,
            kind: Kind::Other,
            file: Some("main.tex".into()),
            line: Some(1),
            message: message.into(),
            hint: None,
            fix: None,
            secondary: false,
        };
        let mut b = BuildState {
            diagnostics: vec![d(Severity::Error, "build")],
            diag_gen: 3,
            ..BuildState::default()
        };
        assert_eq!(
            (b.errors(), b.warnings()),
            (1, 0),
            "the build's own until then"
        );
        // The live check adds a warning the build didn't report: the Problems panel lists it.
        b.panel_diagnostics = Some((
            3,
            vec![d(Severity::Error, "build"), d(Severity::Warning, "live")],
        ));
        assert_eq!((b.errors(), b.warnings()), (1, 1));
        // A newer build makes that list stale until it is made again.
        b.diag_gen = 4;
        assert_eq!((b.errors(), b.warnings()), (1, 0));
    }

    #[test]
    fn auto_compile_delay_is_fixed_300ms() {
        assert_eq!(AUTO_COMPILE_DELAY, Duration::from_millis(300));
    }

    fn test_workspace(
        trusted: bool,
    ) -> (
        crate::testing::TempDir,
        eframe::egui::Context,
        Backend,
        Workspace,
    ) {
        test_workspace_with(
            trusted,
            "\\documentclass{article}\n\\begin{document}\nHello\n\\end{document}\n",
        )
    }

    fn test_workspace_with(
        trusted: bool,
        main: &str,
    ) -> (
        crate::testing::TempDir,
        eframe::egui::Context,
        Backend,
        Workspace,
    ) {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("main.tex"), main).unwrap();
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = Backend::new(ctx.clone(), &dirs);
        let analysis = backend
            .shell
            .open_project(1, proj.to_string_lossy().into_owned(), trusted)
            .unwrap();
        let ws = Workspace::open(analysis, &dirs, &backend, true, 1, trusted);
        (tmp, ctx, backend, ws)
    }

    #[test]
    fn only_autosave_builds_of_an_included_chapter_build_it_alone() {
        let main = "\\documentclass{book}\n\\begin{document}\n\\include{chapters/a}\n\\include{chapters/b}\n\\end{document}\n";
        let (_tmp, _ctx, backend, mut ws) = test_workspace_with(true, main);
        // The app reads the main file's chapters off-thread; the test gives them directly.
        ws.analysis.cached_main_chapters = Some(lemmata_project::included_chapters(main));
        ws.tabs.active = Some("chapters/a.tex".into());
        assert_eq!(ws.focus_chapter().as_deref(), Some("chapters/a"));
        ws.tabs.active = Some("main.tex".into());
        assert_eq!(ws.focus_chapter(), None, "the main file is no chapter");

        // Opening queued the first build, which covers everything.
        ws.build_soon(true, false);
        assert!(!ws.build.focus_ok, "joined the opening build");
        ws.build.deadline = None;
        ws.build_soon(true, false);
        assert!(ws.build.focus_ok, "an autosave");
        ws.build_soon(false, false);
        assert!(
            !ws.build.focus_ok,
            "an explicit save joined it: all chapters"
        );
        ws.build.deadline = None;
        ws.build_soon(true, true);
        assert!(!ws.build.focus_ok, "Recompile builds everything");

        // Ctrl+S with nothing left to save still builds all chapters after a focus build.
        ws.build.deadline = None;
        ws.build.partial = Some("chapters/a".into());
        ws.save_all(&backend, &Settings::default());
        assert!(ws.build.deadline.is_some() && !ws.build.focus_ok);

        ws.tabs.active = Some("chapters/a.tex".into());
        ws.info.config.include_only = vec!["chapters/b".into()];
        assert_eq!(ws.focus_chapter(), None, "the project's own filter wins");
    }

    #[test]
    fn enable_shell_escape_respects_trust_and_switch_engine_updates_config() {
        let (_tmp, ctx, backend, mut ws) = test_workspace(false);
        let mut settings = Settings::default();

        // Untrusted project: EnableShellEscape MUST NOT auto-trust or enable shell_escape.
        ws.handle_pane_actions(
            &ctx,
            vec![PaneAction::EnableShellEscape],
            &backend,
            &mut settings,
        );
        assert!(
            !ws.trusted,
            "BD-8: must never auto-trust an untrusted project"
        );
        assert!(
            !ws.info.config.shell_escape,
            "BD-8: must not silently enable shell_escape on untrusted project"
        );
        assert_eq!(
            ws.overlays
                .project_settings
                .as_ref()
                .map(|ps| ps.initial_section),
            Some(super::super::project_settings::ProjectSection::Trust),
            "BD-8: should open Project Settings on the Trust section"
        );

        // Trusted project: EnableShellEscape updates config directly.
        ws.trusted = true;
        ws.overlays.project_settings = None;
        ws.handle_pane_actions(
            &ctx,
            vec![PaneAction::EnableShellEscape],
            &backend,
            &mut settings,
        );
        assert!(ws.info.config.shell_escape);

        // SwitchEngine updates project compiler config directly.
        ws.handle_pane_actions(
            &ctx,
            vec![PaneAction::SwitchEngine("xelatex".into())],
            &backend,
            &mut settings,
        );
        assert_eq!(ws.info.config.engine, lemmata_project::Engine::Xelatex);
    }

    #[test]
    fn mid_build_edit_cancels_immediately_and_failed_build_preserves_pdf_with_freshness() {
        let (_tmp, ctx, backend, mut ws) = test_workspace(true);
        let settings = Settings::default();

        // Simulate an open editor and an in-flight build (as `run_build` leaves `deadline = None`).
        let text = "\\documentclass{article}\n\\begin{document}\nHello\n\\end{document}\n";
        ws.tabs.editors.insert(
            "main.tex".into(),
            crate::editor::view::Editor::new(text, true),
        );
        ws.saves.buffers.loaded("main.tex", text);
        ws.build.deadline = None;
        ws.build.seq = 1;
        ws.build.building = true;

        // 1. Editing during an in-flight build with `autosave_ms == 0.0` (manual save only) MUST
        // NOT cancel the in-flight build because no replacement build is scheduled (`BD-3`).
        ws.tabs.editors.get_mut("main.tex").unwrap().doc.version += 1;
        ws.saves.buffers.edit("main.tex", Instant::now(), 0);
        ws.poll_build(&ctx, &backend);
        assert!(
            ws.build.building && ws.build.cancelled_seq.is_none(),
            "BD-3: unsaved edit with autosave_ms == 0 must not cancel in-flight build"
        );

        // 2. Editing a conflicted file during an in-flight build MUST NOT cancel either.
        ws.saves.buffers.conflict("main.tex");
        ws.tabs.editors.get_mut("main.tex").unwrap().doc.version += 1;
        ws.saves.buffers.edit("main.tex", Instant::now(), 600);
        ws.poll_build(&ctx, &backend);
        assert!(
            ws.build.building && ws.build.cancelled_seq.is_none(),
            "BD-3: conflicted buffer edit must not cancel in-flight build"
        );
        ws.saves.buffers.resolve("main.tex", true);

        // 3. Saving while a build is running (`after_save` with `auto_compile = true`) cancels
        // immediately, keeps `building == true` until `Msg::Built` arrives, and arms the 300ms
        // debounce deadline (`BD-3`).
        ws.build.seq = 2;
        ws.build.building = true;
        ws.build.cancelled_seq = None;
        ws.build.export = Some((2, Save::Pdf));
        let req = ArxivRequest {
            flatten: true,
            include_readme: true,
        };
        ws.build.arxiv = Some((2, req));
        ws.saves.auto_writes.insert("main.tex".into());
        let before_save = Instant::now();
        ws.after_save(&backend, &settings, "main.tex");
        assert!(
            ws.build.building,
            "BD-3: building must stay true until Msg::Built arrives"
        );
        assert_eq!(ws.build.cancelled_seq, Some(2));
        let (deadline, force) = ws.build.deadline.expect("auto-compile deadline queued");
        assert!(!force);
        let delay = deadline.saturating_duration_since(before_save);
        assert!(
            delay >= Duration::from_millis(250) && delay <= Duration::from_millis(450),
            "BD-3: expected ~300ms debounce, got {delay:?}"
        );

        // 4. Pending export & arXiv requests survive edit-cancel when `Msg::Built(2, Cancelled)`
        // arrives while the replacement build's 300ms debounce is still pending!
        ws.on_build_msg(
            &backend,
            &settings,
            Msg::Built(
                2,
                Ok(Outcome {
                    status: Status::Cancelled,
                    duration_ms: 5,
                    pdf: None,
                    pdf_freshness: PdfFreshness::None,
                    last_good_pdf: None,
                    last_good_synctex: None,
                    diagnostics: Vec::new(),
                    latexmk_failed: false,
                    profile: Default::default(),
                }),
            ),
        );
        assert!(!ws.build.building);
        assert_eq!(
            ws.build.export,
            Some((3, Save::Pdf)),
            "BD-3: pending export must retarget to replacement build seq 3"
        );
        assert_eq!(
            ws.build.arxiv,
            Some((3, req)),
            "BD-3: pending arxiv export must retarget to replacement build seq 3"
        );
        ws.build.export = None;
        ws.build.arxiv = None;
        ws.build.deadline = None;

        // 5. A completed `Status::Success` outcome + PDF is NEVER dropped by `was_cancelled` when
        // no newer build is queued/running.
        ws.build.seq = 3;
        ws.build.building = true;
        ws.build.cancelled_seq = Some(3);
        ws.build.deadline = None;
        ws.on_build_msg(
            &backend,
            &settings,
            Msg::Built(
                3,
                Ok(Outcome {
                    status: Status::Success,
                    duration_ms: 30,
                    pdf: Some(ws.info.root.join(".lemmata/build/main.pdf")),
                    pdf_freshness: PdfFreshness::Fresh,
                    last_good_pdf: Some(ws.info.root.join(".lemmata/build/main.last-good.pdf")),
                    last_good_synctex: None,
                    diagnostics: Vec::new(),
                    latexmk_failed: false,
                    profile: Default::default(),
                }),
            ),
        );
        assert_eq!(ws.build.pdf_freshness, PdfFreshness::Fresh);
        assert!(
            ws.build
                .outcome
                .as_ref()
                .is_some_and(|o| o.status == Status::Success),
            "completed Status::Success outcome must not be dropped"
        );

        // 6. Simulate an already-loaded PDF in the viewer, followed by a Stale failed build (`BD-9`).
        ws.pane.view.pages = vec![eframe::egui::vec2(600.0, 800.0)];
        ws.build.seq = 4;
        ws.build.building = true;
        ws.build.cancelled_seq = None;
        ws.on_build_msg(
            &backend,
            &settings,
            Msg::Built(
                4,
                Ok(Outcome {
                    status: Status::Failed,
                    duration_ms: 42,
                    pdf: None,
                    pdf_freshness: PdfFreshness::Stale,
                    last_good_pdf: Some(ws.info.root.join(".lemmata/build/main.last-good.pdf")),
                    last_good_synctex: None,
                    diagnostics: Vec::new(),
                    latexmk_failed: false,
                    profile: Default::default(),
                }),
            ),
        );
        assert_eq!(ws.build.pdf_freshness, PdfFreshness::Stale);
        assert_eq!(
            ws.pane.view.page_count(),
            1,
            "BD-9: Stale failed build must not blank the PDF viewer"
        );

        // 7. PartialWithErrors updates freshness cleanly too.
        ws.build.seq = 5;
        ws.build.building = true;
        ws.on_build_msg(
            &backend,
            &settings,
            Msg::Built(
                5,
                Ok(Outcome {
                    status: Status::Failed,
                    duration_ms: 55,
                    pdf: Some(ws.info.root.join(".lemmata/build/main.pdf")),
                    pdf_freshness: PdfFreshness::PartialWithErrors,
                    last_good_pdf: Some(ws.info.root.join(".lemmata/build/main.last-good.pdf")),
                    last_good_synctex: None,
                    diagnostics: Vec::new(),
                    latexmk_failed: false,
                    profile: Default::default(),
                }),
            ),
        );
        assert_eq!(ws.build.pdf_freshness, PdfFreshness::PartialWithErrors);
    }

    #[test]
    fn magic_engine_directive_syncs_workspace_and_emits_info_notice() {
        let (_tmp, _ctx, backend, mut ws) = test_workspace(true);
        let settings = Settings::default();
        assert_eq!(ws.info.config.engine, lemmata_project::Engine::Pdflatex);

        // Saving `% !TeX program = xelatex` in `main.tex` emits `Event::EngineChanged`, updates
        // `ws.info.config.engine`, and pushes a `Tone::Info` notice (`BD-5`).
        let updated = "% !TeX program = xelatex\n\\documentclass{article}\n\\begin{document}\nHello\n\\end{document}\n";
        backend
            .shell
            .write_text(&ws.info.root, "main.tex".into(), updated.into(), None)
            .unwrap();
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        assert_eq!(ws.info.config.engine, lemmata_project::Engine::Xelatex);
        assert!(
            ws.notices.iter().any(|n| {
                n.tone == Tone::Info
                    && n.text.contains("XeLaTeX")
                    && n.text.contains("% !TeX program")
            }),
            "expected Tone::Info notice for XeLaTeX switch, got: {:?}",
            ws.notices.iter().map(|n| &n.text).collect::<Vec<_>>()
        );

        // When `lemmata.toml` explicitly pins `engine`, changing `% !TeX program` MUST NOT override it.
        ws.notices.clear();
        std::fs::write(ws.info.root.join("lemmata.toml"), "engine = \"xelatex\"\n").unwrap();
        let lualatex = "% !TeX program = lualatex\n\\documentclass{article}\n\\begin{document}\nHello\n\\end{document}\n";
        backend
            .shell
            .write_text(&ws.info.root, "main.tex".into(), lualatex.into(), None)
            .unwrap();
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }
        assert_eq!(
            ws.info.config.engine,
            lemmata_project::Engine::Xelatex,
            "explicit engine in lemmata.toml must win over % !TeX program"
        );
        assert!(
            ws.notices.is_empty(),
            "must not emit engine-switch notice when lemmata.toml pins engine"
        );
    }

    #[test]
    fn problems_sidebar_and_read_log_unify_diag_gen_when_seq_diverges() {
        // BUG-076: cancelling a build bumps `seq` without `diag_gen`, and live texlab
        // diagnostics bump `diag_gen` without `seq`. `pane_build` (used by both
        // `problems_sidebar` and `pdf_pane`) and `PaneAction::ReadLog` must all use `diag_gen`.
        let (_tmp, ctx, backend, mut ws) = test_workspace(true);
        let mut settings = Settings::default();
        std::fs::create_dir_all(ws.info.root.join(".lemmata/build")).unwrap();
        std::fs::write(
            ws.info.root.join(".lemmata/build/main.log"),
            "This is pdfTeX\n! Undefined control sequence.\n",
        )
        .unwrap();

        ws.build.seq = 9;
        ws.build.diag_gen = 4;
        let source = |_: &str, _: usize, _: usize| Vec::new();
        let sidebar_build = ws.build.pane_build(&[], true, &source);
        let pdf_build = ws.build.pane_build(&[], false, &source);
        assert_eq!(sidebar_build.id, 4);
        assert_eq!(pdf_build.id, 4);

        // Drain any startup messages, then trigger `PaneAction::ReadLog`.
        while backend.rx.try_recv().is_ok() {}
        ws.handle_pane_actions(&ctx, vec![PaneAction::ReadLog], &backend, &mut settings);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_log_id = None;
        while got_log_id.is_none() {
            assert!(Instant::now() < deadline, "timed out waiting for Msg::Log");
            while let Ok(msg) = backend.rx.try_recv() {
                if let Msg::Project(_, ref inner) = msg
                    && let Msg::Log(id, _) = inner.as_ref()
                {
                    got_log_id = Some(*id);
                }
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            got_log_id,
            Some(4),
            "ReadLog must tag Msg::Log with build.diag_gen"
        );

        // Rendering the raw log with the unified `pane_build` must NOT re-request `ReadLog`.
        let mut h = crate::testing::cpu_harness_state(
            [640.0, 320.0],
            crate::theme::LIGHT,
            move |ui, ws| {
                let source = |_: &str, _: usize, _: usize| Vec::new();
                let b = ws.build.pane_build(&[], true, &source);
                let acts = ws
                    .pane
                    .problems
                    .show_raw_log(ui, &crate::theme::LIGHT, &b, false);
                assert!(
                    !acts.iter().any(|a| matches!(a, PaneAction::ReadLog)),
                    "matched diag_gen log must not trigger another ReadLog"
                );
            },
            ws,
        );
        h.run_steps(2);
    }
}
