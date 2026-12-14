//! Project-wide search and replace (SearchPanel.svelte), in the sidebar's place. With the replace
//! box open, every hit shows how its line will read, and single lines can be left out.

use super::{Tone, Workspace, tree};
use crate::backend::Backend;
use crate::icons;
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, Size};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind,
    Ui, pos2, vec2,
};
use lemmata_shell::files::{FileMatches, LineMatch, ReplaceTarget, SearchOptions};
use regex::{Regex, RegexBuilder};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

/// File extensions searched by project search (matches `lemmata_shell::files::TEXT_EXTS`).
const SEARCH_TEXT_EXTS: &[&str] = &[
    "tex", "bib", "sty", "cls", "bst", "txt", "md", "markdown", "toml", "tikz", "bbx", "cbx",
    "csv", "tsv", "json", "yaml", "yml", "xml", "ini", "cfg", "conf", "py", "r", "m", "jl", "sh",
    "lua",
];

/// Comma-separated `include` / `!exclude` glob filter compiled onto the existing `regex` crate
/// (no `globset` dependency per `EGM-M2` / `WF-4`).
#[derive(Clone, Default)]
pub(crate) struct GlobFilter {
    include: Vec<Regex>,
    exclude: Vec<Regex>,
}

impl GlobFilter {
    /// Parses a comma-separated list of globs (`!` prefix negates). Bare patterns without `/`
    /// match in any directory (`**/` auto-prefix).
    pub(crate) fn parse(input: &str) -> Result<Self, String> {
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        for raw in split_glob_tokens(input) {
            let token = raw.trim();
            if token.is_empty() {
                continue;
            }
            if let Some(neg) = token.strip_prefix('!') {
                let pat = neg.trim();
                if !pat.is_empty() {
                    exclude.push(glob_to_regex(pat)?);
                }
            } else {
                include.push(glob_to_regex(token)?);
            }
        }
        Ok(Self { include, exclude })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    pub(crate) fn matches(&self, path: &str) -> bool {
        if self.is_empty() {
            return true;
        }
        let norm = path.replace('\\', "/");
        let norm = norm.trim_start_matches("./");
        let included = self.include.is_empty() || self.include.iter().any(|re| re.is_match(norm));
        let excluded = self.exclude.iter().any(|re| re.is_match(norm));
        included && !excluded
    }
}

/// Splits comma-separated glob patterns while preserving commas inside `{a,b}` brace groups.
fn split_glob_tokens(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    for (i, ch) in input.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(&input[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&input[start..]);
    out
}

/// Translates a single glob pattern into an anchored `Regex`.
/// Supports `*`, `**`, `?`, `[abc]`/`[!abc]`, and `{a,b}` groups; bare patterns without `/`
/// automatically match at root or any subdirectory (`(?:.*/)?`).
pub(crate) fn glob_to_regex(raw: &str) -> Result<Regex, String> {
    let norm = raw.replace('\\', "/");
    let trimmed = norm.trim().trim_start_matches("./");
    let full = if trimmed.contains('/') {
        trimmed.to_owned()
    } else {
        format!("**/{trimmed}")
    };
    let chars: Vec<char> = full.chars().collect();
    let mut out = String::with_capacity(full.len() * 2 + 4);
    out.push('^');
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    i += 2;
                    if i < chars.len() && chars[i] == '/' {
                        // `**/` matches zero or more directory segments.
                        out.push_str("(?:.*/)?");
                        i += 1;
                    } else {
                        out.push_str(".*");
                    }
                } else {
                    out.push_str("[^/]*");
                    i += 1;
                }
            }
            '/' if i + 3 == chars.len() && chars[i + 1] == '*' && chars[i + 2] == '*' => {
                out.push_str("(?:/.*)?");
                i += 3;
            }
            '?' => {
                out.push_str("[^/]");
                i += 1;
            }
            '[' => {
                if let Some(close) = (i + 1..chars.len()).find(|&j| chars[j] == ']') {
                    let inner = &chars[i + 1..close];
                    if inner.is_empty() {
                        out.push_str("\\[\\]");
                    } else {
                        out.push('[');
                        let mut k = 0;
                        if inner[0] == '!' || inner[0] == '^' {
                            out.push('^');
                            k = 1;
                        }
                        while k < inner.len() {
                            if inner[k] == '\\' {
                                out.push_str("\\\\");
                            } else {
                                out.push(inner[k]);
                            }
                            k += 1;
                        }
                        out.push(']');
                    }
                    i = close + 1;
                } else {
                    out.push_str("\\[");
                    i += 1;
                }
            }
            '{' => {
                if let Some(close) = (i + 1..chars.len()).find(|&j| chars[j] == '}') {
                    let group: String = chars[i + 1..close].iter().collect();
                    out.push_str("(?:");
                    for (idx, part) in group.split(',').enumerate() {
                        if idx > 0 {
                            out.push('|');
                        }
                        for pc in part.chars() {
                            match pc {
                                '*' => out.push_str("[^/]*"),
                                '?' => out.push_str("[^/]"),
                                _ => out.push_str(&regex::escape(&pc.to_string())),
                            }
                        }
                    }
                    out.push(')');
                    i = close + 1;
                } else {
                    out.push_str("\\{");
                    i += 1;
                }
            }
            c => {
                out.push_str(&regex::escape(&c.to_string()));
                i += 1;
            }
        }
    }
    out.push('$');
    Regex::new(&out).map_err(|e| format!("Invalid file filter \"{raw}\": {e}"))
}

fn build_search_regex(o: &SearchOptions) -> Result<Regex, String> {
    let mut pattern = if o.regex {
        o.query.clone()
    } else {
        regex::escape(&o.query)
    };
    if o.whole_word {
        pattern = format!(r"\b(?:{pattern})\b");
    }
    RegexBuilder::new(&pattern)
        .case_insensitive(!o.case_sensitive)
        .build()
        .map_err(|e| format!("Invalid pattern: {e}"))
}

/// Replaces matches in one line (matches `lemmata_shell::files::replace_line`).
fn replace_line(line: &str, re: &Regex, replacement: &str, regex_mode: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut last = 0;
    for c in re.captures_iter(line) {
        let m = c.get(0).unwrap();
        if m.is_empty() {
            continue;
        }
        out.push_str(&line[last..m.start()]);
        if regex_mode {
            c.expand(replacement, &mut out);
        } else {
            out.push_str(replacement);
        }
        last = m.end();
    }
    out.push_str(&line[last..]);
    out
}

/// Walks the project tree on the worker thread, applying `GlobFilter` and `dirty_overrides`
/// (unsaved open buffers) so unsaved edits are searched live without stale disk hits (`WF-4`).
fn search_project_with_overrides(
    root: &Path,
    outdir: &str,
    trusted: bool,
    options: &SearchOptions,
    replacement: Option<&str>,
    filter: &GlobFilter,
    dirty_overrides: &HashMap<String, String>,
) -> Result<Vec<FileMatches>, String> {
    if options.query.is_empty() {
        return Ok(Vec::new());
    }
    let re = build_search_regex(options)?;

    fn walk(entries: &[lemmata_project::Entry], out: &mut Vec<String>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, out);
            } else if Path::new(&e.name)
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| SEARCH_TEXT_EXTS.contains(&x.to_ascii_lowercase().as_str()))
            {
                out.push(e.path.clone());
            }
        }
    }

    let mut paths = Vec::new();
    walk(
        &lemmata_project::tree_with_trust(root, outdir, trusted),
        &mut paths,
    );
    // Include any open dirty text file not already listed by extension (e.g. Makefile).
    let mut extra: Vec<String> = dirty_overrides
        .keys()
        .filter(|p| !paths.contains(p))
        .cloned()
        .collect();
    extra.sort();
    paths.extend(extra);

    let mut out = Vec::new();
    let mut total = 0;
    for rel in paths {
        if !filter.matches(&rel) {
            continue;
        }
        let text = if let Some(buf) = dirty_overrides.get(&rel) {
            std::borrow::Cow::Borrowed(buf.as_str())
        } else {
            let abs = root.join(&rel);
            if !lemmata_env::fs::may_read(root, trusted, &abs) {
                continue;
            }
            let Ok(disk) = lemmata_env::fs::read_text(&abs) else {
                continue;
            };
            std::borrow::Cow::Owned(disk)
        };
        let mut matches = lemmata_shell::files::search_in(&text, &re);
        if let Some(r) = replacement {
            for m in &mut matches {
                m.replaced = Some(replace_line(&m.text, &re, r, options.regex));
            }
        }
        if matches.is_empty() {
            continue;
        }
        total += matches.len();
        out.push(FileMatches { path: rel, matches });
        if total >= lemmata_shell::files::MAX_MATCHES {
            break;
        }
    }
    Ok(out)
}

#[derive(Default)]
pub struct ProjectSearch {
    query: String,
    replacement: String,
    show_replace: bool,
    regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    /// Collapsible comma-separated include / `!exclude` glob bar (`WF-4`).
    show_files: bool,
    file_filter: String,
    results: Vec<FileMatches>,
    /// Lines left out of a replacement.
    excluded: HashSet<(String, u32)>,
    /// The open editors' versions when the results were computed: lines are counted in that text.
    versions: HashMap<String, u64>,
    /// Open dirty paths whose live buffer text was searched via `dirty_overrides`.
    searched_dirty: HashSet<String>,
    error: Option<String>,
    message: Option<String>,
    /// The search runs 200 ms after the last keystroke.
    due: Option<Instant>,
    seq: u64,
    /// The newest search that has come back.
    got: u64,
    /// Guards against concurrent `replace_all` invocations (`BUG-078`).
    busy: bool,
    /// True while `replace_all` is waiting on `after_saving` (self-heals if save aborts).
    waiting_save: bool,
    /// The query and options the results are for: lines left out stay left out while they hold.
    searched: String,
    focus: bool,
    /// Flat index into `(file, line_match)` results for keyboard nav & `F4`/`Shift+F4`.
    selected: Option<usize>,
    /// Keyboard focus currently lives in the results list (entered via `ArrowDown` from input).
    results_focus: bool,
    scroll_to_selected: bool,
    /// Pending confirmation for destructive project-wide replace: `(occurrences, files)`.
    pub(super) confirm_replace: Option<(usize, usize)>,
}

impl ProjectSearch {
    #[cfg(test)]
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    #[cfg(test)]
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// Every hit shows its replaced line.
    #[cfg(test)]
    pub fn previewed(&self, text: &str) -> bool {
        !self.results.is_empty()
            && self
                .results
                .iter()
                .flat_map(|f| &f.matches)
                .all(|m| m.replaced.as_ref().is_some_and(|r| r.contains(text)))
    }

    /// Just opened: the sidebar must show.
    pub fn wants_sidebar(&self) -> bool {
        self.focus
    }

    pub fn focus(&mut self) {
        self.focus = true;
    }

    /// Prefills the search box from a single-line active editor selection (`WF-4`).
    pub fn prefill_query(&mut self, q: String) {
        if !q.is_empty() && !q.contains('\n') && !q.contains('\r') {
            self.query = q;
            self.due = Some(Instant::now());
            self.selected = None;
        }
        self.focus = true;
        self.results_focus = false;
    }

    /// Steps through project search hits (`delta`: `+1` for `F4`, `-1` for `Shift+F4`),
    /// returning `(file_path, line_1based, col_start_0based, col_end_0based)`.
    pub fn step_result(&mut self, delta: isize) -> Option<(String, usize, usize, usize)> {
        let count = self.hit_count();
        if count == 0 {
            return None;
        }
        let next = match self.selected {
            None => {
                if delta >= 0 {
                    0
                } else {
                    count - 1
                }
            }
            Some(cur) => ((cur as isize + delta).rem_euclid(count as isize)) as usize,
        };
        self.selected = Some(next);
        self.scroll_to_selected = true;
        self.hit_at(next).map(|(path, m)| {
            let (col_start, col_end) = m.ranges.first().copied().unwrap_or((0, 0));
            (path.to_owned(), m.line as usize, col_start, col_end)
        })
    }

    fn hit_count(&self) -> usize {
        self.results.iter().map(|f| f.matches.len()).sum()
    }

    fn hit_at(&self, index: usize) -> Option<(&str, &LineMatch)> {
        let mut idx = index;
        for f in &self.results {
            if idx < f.matches.len() {
                return Some((&f.path, &f.matches[idx]));
            }
            idx -= f.matches.len();
        }
        None
    }

    fn options(&self) -> SearchOptions {
        SearchOptions {
            query: self.query.clone(),
            regex: self.regex,
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
        }
    }

    /// What the hits depend on, apart from the replacement text.
    fn key(&self) -> String {
        format!(
            "{}\u{0}{}{}{}\u{0}{}",
            self.query, self.regex, self.case_sensitive, self.whole_word, self.file_filter
        )
    }

    /// The search hit the file's limit: more lines match than are listed.
    fn truncated(&self) -> bool {
        self.results.iter().map(|f| f.matches.len()).sum::<usize>()
            >= lemmata_shell::files::MAX_MATCHES
    }

    /// New results. A new replacement text finds the same lines: the ones left out stay out.
    fn take_results(&mut self, key: String, res: Vec<FileMatches>) {
        if self.searched != key {
            self.searched = key;
            self.excluded.clear();
            self.selected = None;
        }
        self.excluded.retain(|(p, l)| {
            res.iter()
                .any(|f| f.path == *p && f.matches.iter().any(|m| m.line == *l))
        });
        self.results = res;
        let count = self.hit_count();
        if count == 0 {
            self.selected = None;
            self.results_focus = false;
        } else if let Some(sel) = self.selected
            && sel >= count
        {
            self.selected = Some(count - 1);
        }
    }

    fn soon(&mut self) {
        self.due = Some(Instant::now() + Duration::from_millis(200));
    }

    fn total(&self) -> usize {
        self.results
            .iter()
            .flat_map(|f| &f.matches)
            .map(|m| m.ranges.len())
            .sum()
    }

    /// The lines to replace on, by file, and how many occurrences that is.
    fn chosen(&self) -> (Vec<ReplaceTarget>, usize) {
        let mut n = 0;
        let mut targets = Vec::new();
        for f in &self.results {
            let lines: Vec<u32> = f
                .matches
                .iter()
                .filter(|m| !self.excluded.contains(&(f.path.clone(), m.line)))
                .inspect(|m| n += m.ranges.len())
                .map(|m| m.line)
                .collect();
            if !lines.is_empty() {
                targets.push(ReplaceTarget {
                    path: f.path.clone(),
                    lines,
                });
            }
        }
        (targets, n)
    }
}

/// The line split around the match ranges (characters), with long leading context cut so the
/// hit stays visible.
fn parts(text: &str, ranges: &[(usize, usize)]) -> Vec<(String, bool)> {
    let chars: Vec<char> = text.chars().collect();
    let cut = |a: usize, b: usize| {
        chars[a.min(chars.len())..b.min(chars.len())]
            .iter()
            .collect::<String>()
    };
    let mut out = Vec::new();
    let mut at = 0;
    for &(a, b) in ranges {
        if a > at {
            out.push((cut(at, a), false));
        }
        out.push((cut(a, b), true));
        at = b;
    }
    out.push((cut(at, chars.len()), false));
    if let Some((t, false)) = out.first_mut()
        && t.chars().count() > 40
    {
        let tail: String = t
            .chars()
            .rev()
            .take(30)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        *t = format!("…{tail}");
    }
    out
}

/// A checkbox on the quiet sidebar ground.
fn check(
    ui: &mut Ui,
    p: &Palette,
    at: egui::Pos2,
    on: bool,
    label: &str,
    salt: impl std::hash::Hash + std::fmt::Debug,
) -> egui::Response {
    let bx = Rect::from_min_size(at, vec2(13.0, 13.0));
    let r = ui
        .interact(bx.expand(3.0), ui.scope_id().with(salt), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, label));
    let pt = ui.painter();
    if on {
        pt.rect_filled(bx, CornerRadius::same(3), p.accent);
        icons::paint(pt, bx.shrink(2.0), icons::CHECK, p.accent_ink);
    } else {
        pt.rect(
            bx,
            CornerRadius::same(3),
            p.surface,
            Stroke::new(1.0, p.border_strong),
            StrokeKind::Inside,
        );
    }
    r
}

impl Workspace {
    /// Ctrl+Shift+F, or "Search the project" on a hover card with the name to look for.
    pub fn open_search(&mut self, query: Option<String>) {
        let mut s = self.panels.search.take().unwrap_or_default();
        if let Some(q) = query {
            s.prefill_query(q);
        } else {
            s.focus = true;
            s.results_focus = false;
        }
        self.panels.search = Some(s);
        self.panels.side_panel = super::panels::SidePanel::Search;
        self.focus_mode = false;
    }

    /// Snapshot of currently dirty open text buffers for `WF-4` live search overlay.
    fn dirty_text_overrides(&self) -> HashMap<String, String> {
        self.tabs
            .editors
            .iter()
            .filter(|(p, _)| self.saves.buffers.is_dirty(p) && tree::is_text_file(p))
            .map(|(p, e)| (p.as_str().to_owned(), e.doc.text()))
            .collect()
    }

    /// Clears a stuck `waiting_save`/`busy` flag if `after_saving` aborted on a save failure/conflict.
    fn heal_search_busy(&mut self) {
        let saves_idle = self.saves.after_writes.is_empty() && self.saves.in_flight.is_empty();
        if let Some(s) = &mut self.panels.search
            && s.waiting_save
            && saves_idle
        {
            s.waiting_save = false;
            s.busy = false;
        }
    }

    /// `note`: shown with the new results (the old message goes when they come).
    fn run_search(&mut self, backend: &Backend, note: Option<String>) {
        let versions = self.editor_versions();
        let dirty_overrides = self.dirty_text_overrides();
        let dirty_paths: HashSet<String> = dirty_overrides.keys().cloned().collect();
        let root = std::path::PathBuf::from(&self.info.root);
        let outdir = self.info.config.outdir.clone();
        let trusted = self.trusted;
        let Some(s) = &mut self.panels.search else {
            return;
        };
        s.due = None;
        s.seq += 1;
        let (seq, options, key) = (s.seq, s.options(), s.key());
        let filter = match GlobFilter::parse(&s.file_filter) {
            Ok(f) => f,
            Err(e) => {
                s.got = seq;
                s.versions = versions;
                s.searched_dirty = dirty_paths;
                s.error = Some(e);
                s.results.clear();
                return;
            }
        };
        let replacement = s.show_replace.then(|| s.replacement.clone());
        Workspace::job(
            backend,
            move |_| {
                search_project_with_overrides(
                    &root,
                    &outdir,
                    trusted,
                    &options,
                    replacement.as_deref(),
                    &filter,
                    &dirty_overrides,
                )
            },
            move |ws, _, r| {
                let Some(s) = &mut ws.panels.search else {
                    return;
                };
                if s.seq != seq {
                    return;
                }
                s.got = seq;
                s.versions = versions;
                s.searched_dirty = dirty_paths;
                s.error = None;
                s.message = note;
                match r {
                    Ok(res) => s.take_results(key, res),
                    Err(e) => {
                        s.error = Some(e);
                        s.results.clear();
                    }
                }
            },
        );
    }

    /// Each open editor's text version.
    fn editor_versions(&self) -> HashMap<String, u64> {
        self.tabs
            .editors
            .iter()
            .map(|(p, e)| (p.as_str().to_owned(), e.doc.version))
            .collect()
    }

    pub(crate) fn replace_all(&mut self, backend: &Backend, settings: &Settings) {
        self.heal_search_busy();
        let versions = self.editor_versions();
        let Some(s) = &mut self.panels.search else {
            return;
        };
        // BUG-078: prevent concurrent `replace_all` invocations while one is in flight.
        if s.busy {
            return;
        }
        let (targets, _) = s.chosen();
        // The results must be those of the fields as they are now.
        if targets.is_empty() || s.due.is_some() || s.got != s.seq {
            return;
        }
        // Lines added or removed since the search would move the hits (and the ones left out)
        // onto other lines: the results are brought up to date first.
        // A file opened since then and not edited is at version 0, as loaded.
        let moved = targets.iter().any(|t| {
            versions
                .get(&t.path)
                .is_some_and(|v| s.versions.get(&t.path).copied().unwrap_or(0) != *v)
        });
        // Unsaved edits not covered by the search's dirty-buffer overlay: save and search first.
        let unsaved_unsearched = targets
            .iter()
            .any(|t| self.saves.buffers.is_dirty(&t.path) && !s.searched_dirty.contains(&t.path));
        if moved || unsaved_unsearched {
            let note = Some(
                "The files changed since the search, so the results were updated. Check them and Replace again."
                    .to_owned(),
            );
            let any_unsaved = targets.iter().any(|t| self.saves.buffers.is_dirty(&t.path));
            if any_unsaved {
                self.after_saving(backend, settings, move |ws, b| ws.run_search(b, note));
            } else {
                self.run_search(backend, note);
            }
            return;
        }
        let (options, replacement, replace_key, file_filter) = (
            s.options(),
            s.replacement.clone(),
            s.key(),
            s.file_filter.clone(),
        );
        let expected_versions: HashMap<String, u64> = targets
            .iter()
            .map(|t| (t.path.clone(), versions.get(&t.path).copied().unwrap_or(0)))
            .collect();
        s.busy = true;
        s.waiting_save = true;
        self.after_saving(backend, settings, move |ws, b| {
            let current_versions = ws.editor_versions();
            let diverged = expected_versions
                .iter()
                .any(|(p, &v)| current_versions.get(p).copied().unwrap_or(0) != v);
            if diverged {
                if let Some(s) = &mut ws.panels.search {
                    s.busy = false;
                    s.waiting_save = false;
                }
                let note = Some(
                    "An open file changed before Replace could run, so the results were updated. Check them and Replace again."
                        .to_owned(),
                );
                ws.run_search(b, note);
                return;
            }
            if let Some(s) = &mut ws.panels.search {
                s.waiting_save = false;
            }
            let root = std::path::PathBuf::from(&ws.info.root);
            let outdir = ws.info.config.outdir.clone();
            let trusted = ws.trusted;
            let filter = GlobFilter::parse(&file_filter).unwrap_or_default();
            let paths: Vec<String> = targets.iter().map(|t| t.path.clone()).collect();
            let files = targets.len();
            Workspace::job(
                b,
                move |shell| {
                    // An empty snapshot still means History holds the state.
                    let saved = shell.history_snapshot("Before replace".into()).is_ok();
                    let n = shell.replace_in_files(options.clone(), replacement.clone(), targets);
                    let again = search_project_with_overrides(
                        &root,
                        &outdir,
                        trusted,
                        &options,
                        Some(&replacement),
                        &filter,
                        &HashMap::new(),
                    );
                    (saved, n, again)
                },
                move |ws, b, (saved, n, again)| {
                    let mut mid_flight_changed = Vec::new();
                    if n.is_ok() {
                        for p in &paths {
                            let expected = expected_versions.get(p).copied().unwrap_or(0);
                            let now = ws.tabs.editors.get(p).map(|e| e.doc.version).unwrap_or(0);
                            if ws.tabs.editors.contains_key(p) && now != expected {
                                mid_flight_changed.push(p.clone());
                            } else {
                                ws.reload(b, p);
                            }
                        }
                        ws.build_soon(false, false);
                    }
                    if !mid_flight_changed.is_empty() {
                        ws.notice(
                            format!(
                                "{} changed while Replace was running; kept your editor text for those files.",
                                mid_flight_changed.join(", ")
                            ),
                            Tone::Info,
                        );
                    }
                    let latest_versions = ws.editor_versions();
                    let mut rerun_needed = false;
                    if let Some(s) = &mut ws.panels.search {
                        s.busy = false;
                        s.waiting_save = false;
                        s.excluded.clear();
                        // BUG-078: bump seq/got/versions so in-flight pre-replace searches cannot
                        // overwrite post-replace results and subsequent replaces see fresh versions.
                        s.seq += 1;
                        s.got = s.seq;
                        s.versions = latest_versions;
                        s.searched_dirty.clear();
                        s.selected = None;
                        match n {
                            Ok(n) => {
                                let undo = if saved {
                                    "A snapshot was saved first, so History can bring the old text back."
                                } else {
                                    "History is off (git isn't installed), so this can't be undone."
                                };
                                s.message = Some(format!(
                                    "Replaced {n} occurrence{} in {files} file{}. {undo}",
                                    if n == 1 { "" } else { "s" },
                                    if files == 1 { "" } else { "s" },
                                ));
                                if s.key() == replace_key {
                                    if let Ok(r) = again {
                                        s.results = r;
                                    }
                                } else {
                                    rerun_needed = true;
                                }
                            }
                            Err(e) => s.error = Some(e),
                        }
                    }
                    if rerun_needed {
                        ws.run_search(b, None);
                    }
                },
            );
        });
    }

    pub(super) fn search_panel(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        _settings: &Settings,
    ) {
        self.heal_search_busy();
        if self
            .panels
            .search
            .as_ref()
            .and_then(|s| s.due)
            .is_some_and(|d| Instant::now() >= d)
        {
            self.run_search(backend, None);
        }
        if self.panels.search.is_none() {
            self.panels.search = Some(ProjectSearch::default());
        }
        let modal_open = self.modal_open() || self.app_modal_open;
        let Some(s) = &mut self.panels.search else {
            return;
        };
        if let Some(d) = s.due {
            ui.ctx()
                .request_repaint_after(d.saturating_duration_since(Instant::now()));
        }
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, p.app);
        // 32 px quiet sidebar header.
        let rest = super::panels::side_head(ui, p, "Search", |_| {});
        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(
            pos2(rest.left() + 10.0, rest.top() + 4.0),
            pos2(rest.right() - 10.0, rest.bottom()),
        )));
        let ui = &mut body;
        ui.spacing_mut().item_spacing.y = 6.0;
        let mut replace = false;
        let mut open: Option<(String, u32, usize)> = None;
        let mut query_has_focus = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let (r, t) = ui.allocate_exact_size(vec2(16.0, 30.0), Sense::click());
            t.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, s.show_replace, "Show replace")
            });
            icons::paint(
                ui.painter(),
                Rect::from_center_size(r.center(), vec2(12.0, 12.0)),
                if s.show_replace {
                    icons::CHEVRON_DOWN
                } else {
                    icons::CHEVRON_RIGHT
                },
                p.muted,
            );
            if t.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                s.show_replace = !s.show_replace;
                s.soon();
            }
            let before = s.query.clone();
            let iw = ui.available_width();
            let r = ui
                .allocate_ui(vec2(iw, 30.0), |ui| {
                    widgets::text_input(ui, p, &mut s.query, "Search the project", false)
                })
                .inner;
            ui.ctx()
                .accesskit_node_builder(r.id, |n| n.set_label("Search the project"));
            if std::mem::take(&mut s.focus) {
                r.request_focus();
                s.results_focus = false;
            }
            if r.has_focus() {
                query_has_focus = true;
                s.results_focus = false;
                if !modal_open
                    && s.hit_count() > 0
                    && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown))
                {
                    r.surrender_focus();
                    s.results_focus = true;
                    s.selected = Some(0);
                    s.scroll_to_selected = true;
                }
            }
            if s.query != before {
                s.soon();
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            for (label, tip, which) in [
                ("Aa", "Match case", 0),
                ("ab", "Whole words", 1),
                (".*", "Regular expression", 2),
            ] {
                let on = [s.case_sensitive, s.whole_word, s.regex][which];
                let g = ui
                    .painter()
                    .layout_no_wrap(label.into(), FontId::monospace(11.0), p.muted);
                let (r, t) = ui.allocate_exact_size(vec2(g.size().x + 14.0, 22.0), Sense::click());
                t.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, tip));
                let pt = ui.painter();
                pt.rect(
                    r,
                    CornerRadius::same(theme::R_SM),
                    if on {
                        p.accent_soft
                    } else if t.hovered() {
                        p.surface_3
                    } else {
                        p.surface
                    },
                    Stroke::new(1.0, if on { p.accent } else { p.border }),
                    StrokeKind::Inside,
                );
                pt.text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    label,
                    FontId::monospace(11.0),
                    if on { p.accent_text } else { p.muted },
                );
                if t.on_hover_text(tip)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    match which {
                        0 => s.case_sensitive = !s.case_sensitive,
                        1 => s.whole_word = !s.whole_word,
                        _ => s.regex = !s.regex,
                    }
                    s.soon();
                }
            }
            // Collapsible file glob filter toggle (`WF-4`).
            let filter_on = s.show_files || !s.file_filter.trim().is_empty();
            let (fr, ft) = ui.allocate_exact_size(vec2(26.0, 22.0), Sense::click());
            ft.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, filter_on, "Filter files")
            });
            ui.painter().rect(
                fr,
                CornerRadius::same(theme::R_SM),
                if filter_on {
                    p.accent_soft
                } else if ft.hovered() {
                    p.surface_3
                } else {
                    p.surface
                },
                Stroke::new(1.0, if filter_on { p.accent } else { p.border }),
                StrokeKind::Inside,
            );
            icons::paint(
                ui.painter(),
                Rect::from_center_size(fr.center(), vec2(12.0, 12.0)),
                icons::FOLDER_SEARCH,
                if filter_on { p.accent_text } else { p.muted },
            );
            if ft
                .on_hover_text("Filter files by glob (e.g. *.tex, !*.bib)")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                s.show_files = !s.show_files;
            }
        });
        let mut filter_has_focus = false;
        if s.show_files {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                let before = s.file_filter.clone();
                let iw = ui.available_width();
                let fr = ui
                    .allocate_ui(vec2(iw, 30.0), |ui| {
                        widgets::text_input(
                            ui,
                            p,
                            &mut s.file_filter,
                            "Files (e.g. *.tex, !*.bib)",
                            true,
                        )
                    })
                    .inner;
                ui.ctx()
                    .accesskit_node_builder(fr.id, |n| n.set_label("Files to include or exclude"));
                if fr.has_focus() {
                    filter_has_focus = true;
                    s.results_focus = false;
                }
                if s.file_filter != before {
                    s.soon();
                }
            });
        }
        let total = s.total();
        let (_, chosen) = s.chosen();
        let mut replace_has_focus = false;
        if s.show_replace {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                let label = if s.busy {
                    "Replacing…".to_owned()
                } else if chosen == total && !s.truncated() {
                    "Replace all".to_owned()
                } else if chosen == total {
                    "Replace listed".to_owned()
                } else {
                    format!("Replace {chosen}")
                };
                let bw = ui
                    .painter()
                    .layout_no_wrap(
                        label.clone(),
                        FontId::new(12.0, theme::font::sans_500()),
                        p.ink,
                    )
                    .size()
                    .x
                    + 18.0;
                ui.allocate_ui(
                    vec2((ui.available_width() - bw - 4.0).max(60.0), 30.0),
                    |ui| {
                        let before = s.replacement.clone();
                        let hint = if s.regex {
                            "Replace ($1 for groups)"
                        } else {
                            "Replace with"
                        };
                        let r = widgets::text_input(ui, p, &mut s.replacement, hint, false);
                        ui.ctx().accesskit_node_builder(r.id, |n| n.set_label(hint));
                        if r.has_focus() {
                            replace_has_focus = true;
                            s.results_focus = false;
                        }
                        if s.replacement != before {
                            s.soon();
                        }
                    },
                );
                let can_replace = chosen > 0 && !s.busy && s.due.is_none() && s.got == s.seq;
                if Button::new(&label)
                    .kind(Kind::Primary)
                    .size(Size::Sm)
                    .enabled(can_replace)
                    .show(ui, p)
                    .on_hover_text(
                        "Replace the checked lines. History keeps a snapshot of the text before.",
                    )
                    .clicked()
                {
                    replace = true;
                }
            });
        }
        // Keyboard navigation inside the results list (`WF-4`).
        let hit_count = s.hit_count();
        if s.results_focus
            && !modal_open
            && !query_has_focus
            && !filter_has_focus
            && !replace_has_focus
            && hit_count > 0
        {
            let mut enter_hit = false;
            ui.input_mut(|i| {
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    let cur = s.selected.unwrap_or(0);
                    s.selected = Some((cur + 1).min(hit_count - 1));
                    s.scroll_to_selected = true;
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    match s.selected {
                        Some(0) | None => {
                            s.focus = true;
                            s.results_focus = false;
                        }
                        Some(cur) => {
                            s.selected = Some(cur - 1);
                            s.scroll_to_selected = true;
                        }
                    }
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    s.focus = true;
                    s.results_focus = false;
                }
                if i.consume_key(Modifiers::NONE, Key::Enter) {
                    enter_hit = true;
                }
            });
            if enter_hit
                && let Some(idx) = s.selected
                && let Some((path, m)) = s.hit_at(idx)
            {
                let col = m.ranges.first().map_or(0, |r| r.0);
                open = Some((path.to_owned(), m.line, col));
            }
        }
        ui.add_space(2.0);
        let note = |ui: &mut Ui, t: &str, c: Color32, size: f32| {
            ui.horizontal(|ui| {
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(t).size(size).color(c)).wrap());
            });
        };
        if let Some(e) = &s.error {
            note(ui, e, p.error, 12.0);
        }
        if let Some(m) = &s.message {
            note(ui, m, p.ok, 12.0);
        }
        if !s.query.is_empty() && s.error.is_none() && s.due.is_none() && total == 0 {
            let narrowed =
                s.regex || s.case_sensitive || s.whole_word || !s.file_filter.trim().is_empty();
            note(
                ui,
                if narrowed {
                    "Nothing found. Turning off match case, whole word, regex or file filters may find more."
                } else {
                    "Nothing found in the project's files."
                },
                p.muted,
                11.5,
            );
        } else if !s.query.is_empty() && s.error.is_none() {
            let n = s.results.len();
            note(
                ui,
                &format!(
                    "{total} result{} in {n} file{}{}",
                    if total == 1 { "" } else { "s" },
                    if n == 1 { "" } else { "s" },
                    if s.truncated() {
                        " (the first ones; more match)"
                    } else {
                        ""
                    }
                ),
                p.faint,
                11.5,
            );
        }
        let list = Rect::from_min_max(pos2(rect.left(), ui.cursor().top() + 2.0), rect.max);
        let mut lc = ui.new_child(egui::UiBuilder::new().max_rect(list));
        egui::ScrollArea::vertical()
            .id_salt("project-search")
            .auto_shrink([false, false])
            .show(&mut lc, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                let w = ui.available_width();
                let mut flat_idx = 0usize;
                for f in &s.results {
                    let (r, _) = ui.allocate_exact_size(vec2(w, 24.0), Sense::hover());
                    let mut x = r.left() + 12.0;
                    if s.show_replace {
                        let all = f
                            .matches
                            .iter()
                            .all(|m| !s.excluded.contains(&(f.path.clone(), m.line)));
                        if check(
                            ui,
                            p,
                            pos2(x, r.top() + 7.0),
                            all,
                            &format!("Replace in {}", f.path),
                            ("file", &f.path),
                        )
                        .clicked()
                        {
                            for m in &f.matches {
                                if all {
                                    s.excluded.insert((f.path.clone(), m.line));
                                } else {
                                    s.excluded.remove(&(f.path.clone(), m.line));
                                }
                            }
                        }
                        x += 19.0;
                    }
                    ui.painter().text(
                        pos2(x, r.center().y),
                        egui::Align2::LEFT_CENTER,
                        &f.path,
                        FontId::new(11.5, theme::font::sans_600()),
                        p.ink_2,
                    );
                    ui.painter().text(
                        pos2(r.right() - 12.0, r.center().y),
                        egui::Align2::RIGHT_CENTER,
                        f.matches.len().to_string(),
                        FontId::monospace(10.5),
                        p.faint,
                    );
                    for m in &f.matches {
                        let this_idx = flat_idx;
                        flat_idx += 1;
                        let is_selected = s.selected == Some(this_idx);
                        let two = s.show_replace && m.replaced.is_some();
                        let (r, row) = ui.allocate_exact_size(
                            vec2(w, if two { 40.0 } else { 24.0 }),
                            Sense::click(),
                        );
                        row.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::Button,
                                true,
                                format!("{}:{} {}", f.path, m.line, m.text.trim()),
                            )
                        });
                        if is_selected && std::mem::take(&mut s.scroll_to_selected) {
                            ui.scroll_to_rect(r, None);
                        }
                        if !ui.is_rect_visible(r) && !row.clicked() {
                            continue;
                        }
                        let key = (f.path.clone(), m.line);
                        let off = s.show_replace && s.excluded.contains(&key);
                        let fade = |c: Color32| if off { c.gamma_multiply(0.45) } else { c };
                        let mut x = r.left() + 12.0;
                        if s.show_replace {
                            if check(
                                ui,
                                p,
                                pos2(x, r.top() + 6.0),
                                !off,
                                &format!("Replace on line {}", m.line),
                                ("line", &f.path, m.line),
                            )
                            .clicked()
                            {
                                if off {
                                    s.excluded.remove(&key);
                                } else {
                                    s.excluded.insert(key.clone());
                                }
                            }
                            x += 19.0;
                        } else {
                            x += 2.0;
                        }
                        let hover = row.hovered();
                        if is_selected {
                            ui.painter().rect_filled(
                                Rect::from_min_max(
                                    pos2(r.left() + 6.0, r.top()),
                                    pos2(r.right() - 6.0, r.bottom()),
                                ),
                                CornerRadius::same(6),
                                p.accent_soft,
                            );
                        } else if hover {
                            ui.painter().rect_filled(
                                Rect::from_min_max(
                                    pos2(r.left() + 6.0, r.top()),
                                    pos2(r.right() - 6.0, r.bottom()),
                                ),
                                CornerRadius::same(6),
                                p.rail_active,
                            );
                        }
                        let font = FontId::monospace(11.5);
                        let ink = if hover || is_selected { p.ink } else { p.ink_2 };
                        let num_w = 11.5 * 0.6 * 2.5 * 1.2;
                        ui.painter().text(
                            pos2(x + num_w, r.top() + 4.0),
                            egui::Align2::RIGHT_TOP,
                            m.line.to_string(),
                            font.clone(),
                            fade(p.faint),
                        );
                        let tx = x + num_w + 8.0;
                        let clip = ui.painter().with_clip_rect(Rect::from_min_max(
                            pos2(tx, r.top()),
                            pos2(r.right() - 12.0, r.bottom()),
                        ));
                        let mut job = egui::text::LayoutJob::default();
                        for (t, hit) in parts(&m.text, &m.ranges) {
                            job.append(
                                &t,
                                0.0,
                                egui::TextFormat {
                                    font_id: font.clone(),
                                    color: fade(if hit { p.ink } else { ink }),
                                    background: if hit {
                                        fade(p.warn_soft)
                                    } else {
                                        Color32::TRANSPARENT
                                    },
                                    ..Default::default()
                                },
                            );
                        }
                        clip.galley(
                            pos2(tx, r.top() + 4.0),
                            ui.fonts_mut(|fo| fo.layout_job(job)),
                            ink,
                        );
                        if two && let Some(new) = &m.replaced {
                            let mut rep_job = egui::text::LayoutJob::simple_singleline(
                                format!("→ {new}"),
                                font.clone(),
                                fade(p.ok),
                            );
                            rep_job.wrap.max_width = (r.right() - tx - 8.0).max(20.0);
                            rep_job.wrap.max_rows = 1;
                            rep_job.wrap.overflow_character = Some('…');
                            clip.galley(
                                pos2(tx, r.top() + 21.0),
                                ui.fonts_mut(|fo| fo.layout_job(rep_job)),
                                fade(p.ok),
                            );
                        }
                        if row
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            s.selected = Some(this_idx);
                            let col = m.ranges.first().map_or(0, |rg| rg.0);
                            open = Some((f.path.clone(), m.line, col));
                        }
                    }
                }
                ui.add_space(12.0);
            });
        if replace && let Some(s) = &mut self.panels.search {
            let (targets, count) = s.chosen();
            if !s.busy && !targets.is_empty() && s.due.is_none() && s.got == s.seq {
                s.confirm_replace = Some((count, targets.len()));
            }
        }
        if let Some((path, line, col)) = open {
            self.goto_col(backend, &path, line as usize, col);
        }
    }

    pub(super) fn search_dialog(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) {
        let Some((count, files)) = self.panels.search.as_ref().and_then(|s| s.confirm_replace)
        else {
            return;
        };
        let history_on = self.panels.history.on;
        let title = format!(
            "Replace {count} occurrence{} in {files} file{}?",
            if count == 1 { "" } else { "s" },
            if files == 1 { "" } else { "s" }
        );
        let mut confirm = false;
        let mut cancel = false;
        let r = widgets::modal_with(
            ctx,
            p,
            &title,
            None,
            440.0,
            |ui| {
                if history_on {
                    widgets::paragraph(
                        ui,
                        "A snapshot will be saved first, so you can undo these changes from History.",
                        FontId::proportional(13.0),
                        p.muted,
                        1.45,
                        ui.available_width(),
                    );
                } else {
                    widgets::paragraph(
                        ui,
                        "History is off (git is unavailable or history is disabled), so this replacement cannot be undone.",
                        FontId::proportional(13.0),
                        p.error,
                        1.45,
                        ui.available_width(),
                    );
                }
            },
            Some(&mut |ui: &mut Ui| {
                let btn = Button::new("Replace").kind(if history_on {
                    Kind::Primary
                } else {
                    Kind::Danger
                });
                if btn.show(ui, p).clicked() {
                    confirm = true;
                }
                if Button::new("Cancel").show(ui, p).clicked() {
                    cancel = true;
                }
            }),
        );
        if confirm {
            if let Some(s) = &mut self.panels.search {
                s.confirm_replace = None;
            }
            self.replace_all(backend, settings);
        } else if (r.closed || cancel)
            && let Some(s) = &mut self.panels.search
        {
            s.confirm_replace = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_mark_the_hits_and_cut_long_context() {
        let p = parts("see \\ref{a} and \\ref{b}", &[(4, 11), (16, 23)]);
        let hits: Vec<&str> = p.iter().filter(|x| x.1).map(|x| x.0.as_str()).collect();
        assert_eq!(hits, ["\\ref{a}", "\\ref{b}"]);
        let long = format!("{}x", "a".repeat(50));
        let p = parts(&long, &[(50, 51)]);
        assert_eq!(p[0].0.chars().count(), 31);
        assert!(p[0].0.starts_with('…'));
    }

    #[test]
    fn a_new_replacement_keeps_the_lines_left_out_but_a_new_query_does_not() {
        let hits = || {
            let re = regex::Regex::new("foo").unwrap();
            vec![FileMatches {
                path: "a.tex".into(),
                matches: lemmata_shell::files::search_in("foo\nfoo\n", &re),
            }]
        };
        let mut s = ProjectSearch::default();
        s.take_results("foo".into(), hits());
        s.excluded.insert(("a.tex".into(), 2));
        s.take_results("foo".into(), hits());
        assert!(s.excluded.contains(&("a.tex".into(), 2)));
        s.take_results("bar".into(), hits());
        assert!(s.excluded.is_empty());
    }

    #[test]
    fn glob_filter_handles_include_exclude_bare_patterns_and_braces() {
        let f = GlobFilter::parse("*.tex, !appendix/*, !draft?.tex").unwrap();
        assert!(f.matches("main.tex"));
        assert!(f.matches("chapters/intro.tex"));
        assert!(!f.matches("refs.bib"));
        assert!(!f.matches("appendix/proof.tex"));
        assert!(!f.matches("draft1.tex"));
        assert!(!f.matches("sub/draft2.tex"));
        assert!(f.matches("chapters/draft10.tex"));

        // Exclude-only filter includes all other paths.
        let excl = GlobFilter::parse("!*.bib, !build/**").unwrap();
        assert!(excl.matches("main.tex"));
        assert!(excl.matches("chapters/ch1.tex"));
        assert!(!excl.matches("refs.bib"));
        assert!(!excl.matches("sub/extra.bib"));
        assert!(!excl.matches("build/out.tex"));

        // Brace groups survive comma splitting.
        let braced = GlobFilter::parse("*.{tex,sty}, !vendor/*").unwrap();
        assert!(braced.matches("main.tex"));
        assert!(braced.matches("macros.sty"));
        assert!(!braced.matches("refs.bib"));
        assert!(!braced.matches("vendor/pkg.sty"));

        // Empty filter matches everything.
        assert!(GlobFilter::parse(" ,  ").unwrap().matches("anything.xyz"));
    }

    #[test]
    fn prefill_query_and_step_result_navigate_hits_cyclically() {
        let mut s = ProjectSearch::default();
        s.prefill_query("alpha".into());
        assert_eq!(s.query, "alpha");
        assert!(s.due.is_some());
        assert!(s.wants_sidebar());

        // Multiline selection does NOT overwrite query.
        s.prefill_query("line1\nline2".into());
        assert_eq!(s.query, "alpha");

        let re = regex::Regex::new("alpha").unwrap();
        s.take_results(
            "alpha".into(),
            vec![
                FileMatches {
                    path: "a.tex".into(),
                    matches: lemmata_shell::files::search_in("see alpha here\n", &re),
                },
                FileMatches {
                    path: "b.tex".into(),
                    matches: lemmata_shell::files::search_in("x\nalpha one\nalpha two\n", &re),
                },
            ],
        );

        assert_eq!(s.step_result(1), Some(("a.tex".into(), 1, 4, 9)));
        assert_eq!(s.step_result(1), Some(("b.tex".into(), 2, 0, 5)));
        assert_eq!(s.step_result(1), Some(("b.tex".into(), 3, 0, 5)));
        // Wraps around forward.
        assert_eq!(s.step_result(1), Some(("a.tex".into(), 1, 4, 9)));
        // Wraps around backward.
        assert_eq!(s.step_result(-1), Some(("b.tex".into(), 3, 0, 5)));
    }

    #[test]
    fn dirty_overlay_glob_search_and_bug078_busy_and_version_guards() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(proj.join("chapters")).unwrap();
        let main_tex =
            "\\documentclass{article}\n\\begin{document}\noldterm on disk\n\\end{document}\n";
        std::fs::write(proj.join("main.tex"), main_tex).unwrap();
        std::fs::write(proj.join("chapters/ch1.tex"), "sharedword here\n").unwrap();
        std::fs::write(proj.join("refs.bib"), "@article{k, title={sharedword}}\n").unwrap();

        // Dirty overlay finds unsaved buffer text and excludes disk text of the dirty file;
        // glob filter excludes `.bib` before returning results.
        let mut dirty = HashMap::new();
        dirty.insert("main.tex".into(), "unsaved_magic sharedword\n".into());
        let opts = SearchOptions {
            query: "sharedword".into(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
        };
        let filter = GlobFilter::parse("!*.bib").unwrap();
        let res = search_project_with_overrides(
            &proj,
            ".lemmata/build",
            true,
            &opts,
            Some("newtoken"),
            &filter,
            &dirty,
        )
        .unwrap();
        let paths: Vec<&str> = res.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"main.tex"));
        assert!(paths.contains(&"chapters/ch1.tex"));
        assert!(!paths.contains(&"refs.bib"));
        assert!(
            res.iter().find(|f| f.path == "main.tex").unwrap().matches[0]
                .text
                .contains("unsaved_magic")
        );

        // BUG-078: busy guard blocks concurrent replace_all invocations; doc.version guard
        // prevents replacing stale offsets when an open buffer changed since search.
        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = Settings::default();

        let mut ed = crate::editor::view::Editor::new(main_tex, true);
        ed.path = "main.tex".into();
        ws.saves.buffers.loaded("main.tex", main_tex);
        ws.tabs.editors.insert("main.tex".into(), ed);

        let re = regex::Regex::new("oldterm").unwrap();
        let mut ps = ProjectSearch {
            query: "oldterm".into(),
            replacement: "newterm".into(),
            show_replace: true,
            seq: 5,
            got: 5,
            ..Default::default()
        };
        ps.versions.insert("main.tex".into(), 0);
        ps.take_results(
            ps.key(),
            vec![FileMatches {
                path: "main.tex".into(),
                matches: lemmata_shell::files::search_in(main_tex, &re),
            }],
        );
        // Busy flag blocks replace_all from queuing after_writes.
        ps.busy = true;
        assert!(ps.is_busy());
        ws.panels.search = Some(ps);
        ws.replace_all(&backend, &settings);
        assert!(
            ws.saves.after_writes.is_empty(),
            "BUG-078: busy guard must block concurrent replace_all"
        );

        // Clearing busy and mutating doc.version triggers re-search instead of replacing stale lines.
        ws.panels.search.as_mut().unwrap().busy = false;
        ws.tabs
            .editors
            .get_mut("main.tex")
            .unwrap()
            .replace_range(0, 0, "% shifted\n");
        ws.replace_all(&backend, &settings);
        assert!(
            ws.panels.search.as_ref().unwrap().seq > 5,
            "doc.version mismatch must bump seq for fresh re-search instead of replacing"
        );
        assert!(
            !ws.panels.search.as_ref().unwrap().is_busy(),
            "re-search redirect must not latch busy"
        );
    }

    #[test]
    fn search_panel_filter_bar_and_arrow_down_keyboard_navigation() {
        use egui_kittest::kittest::Queryable;

        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nalpha line 1\nalpha line 2\n\\end{document}\n",
        )
        .unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = Settings::default();

        let re = regex::Regex::new("alpha").unwrap();
        let mut ps = ProjectSearch {
            query: "alpha".into(),
            focus: true,
            seq: 1,
            got: 1,
            ..Default::default()
        };
        ps.take_results(
            ps.key(),
            vec![FileMatches {
                path: "main.tex".into(),
                matches: lemmata_shell::files::search_in("alpha line 1\nalpha line 2\n", &re),
            }],
        );
        ws.panels.search = Some(ps);

        let mut h = crate::testing::cpu_harness_state(
            [280.0, 500.0],
            crate::theme::LIGHT,
            |ui, (ws, backend, settings): &mut (Workspace, Backend, Settings)| {
                ws.search_panel(ui, &crate::theme::LIGHT, backend, settings);
            },
            (ws, backend, settings),
        );
        h.run_steps(2);
        // Collapsible glob filter bar starts hidden, toggles open on clicking "Filter files".
        assert!(h.query_by_label("Files to include or exclude").is_none());
        h.get_by_label("Filter files").click();
        h.run_steps(2);
        assert!(h.query_by_label("Files to include or exclude").is_some());

        // Focus search input and press ArrowDown -> moves selection into results (index 0 -> 1).
        h.get_by_label("Search the project").focus();
        h.run_steps(1);
        h.key_press(Key::ArrowDown);
        h.run_steps(2);
        assert_eq!(
            h.state().0.panels.search.as_ref().unwrap().selected,
            Some(0)
        );
        assert!(h.state().0.panels.search.as_ref().unwrap().results_focus);
        h.key_press(Key::ArrowDown);
        h.run_steps(2);
        assert_eq!(
            h.state().0.panels.search.as_ref().unwrap().selected,
            Some(1)
        );
    }
}
