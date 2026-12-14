//! The unified command palette (`Ctrl+P` / `Ctrl+Shift+P`) and selection-scoped environment picker:
//! bare query = Files (text + viewer), `>` = Commands, `@` = Headings, `#` = Labels & Citations,
//! `:` = Go to line, `~` = Switch project (`OV-11`). The main menu runs the same commands, so a
//! command has one name wherever it appears.

use super::{Action, Workspace, panels::SidePanel};
use crate::backend::{Backend, Msg, Save};
use crate::icons::{self, Icon};
use crate::shortcuts::{display, keys_of};
use crate::store::Settings;
use crate::theme::{self, Palette as Colors};
use crate::widgets;
use crate::workspace::tree;
use eframe::egui::{
    self, CornerRadius, FontId, Key, Margin, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind,
    pos2, vec2,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Commands,
    Files,
    Environments,
    Headings,
    Symbols,
    GoToLine,
    Projects,
    /// Quick latexdiff: the commits, snapshots and revisions a diff PDF can be made against.
    DiffBase,
}

/// What picking an item does.
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    Command(&'static str),
    Open(String),
    Goto(String, usize),
    GotoCol(String, usize, usize),
    Wrap(&'static str),
    SwitchProject(String),
    /// A diff PDF against a Git revision (revision, label for the banner).
    DiffGit(String, String),
    /// A diff PDF against a snapshot (id, label for the banner).
    DiffSnapshot(String, String),
    /// A setting of Preferences (an index of `screens::prefs_search::INDEX`): opens its section.
    Pref(usize),
}

#[derive(Clone)]
pub struct Item {
    pub label: String,
    /// Shown on the right: a shortcut, folder, or location.
    pub detail: String,
    /// Extra text matched by fuzzy search (e.g., citation authors/title, label snippet).
    pub search_extra: String,
    /// 0-based MRU rank (0 = most recent) for calibrated boost `+1.5 / (1.0 + rank as f32)`.
    pub mru_rank: Option<usize>,
    /// Optional per-item icon override (viewer files, label kinds, citations, projects).
    pub icon: Option<Icon>,
    pub cmd: Cmd,
}

pub struct Palette {
    pub kind: Kind,
    /// True only for selection-scoped `Kind::Environments` (`Mod-Shift-e`): prefix characters do
    /// not switch modes while locked.
    locked_env: bool,
    /// A revision typed in the `DiffBase` picker, offered above the listed ones.
    typed_item: Option<Item>,
    /// How many snapshots and commits `items` was built from, to refresh it when more arrive.
    diff_signature: (usize, usize),
    items: Vec<Item>,
    /// Lazily populated cache of switchable modes (`Files`, `Commands`, `Headings`, `Symbols`, `Projects`).
    cached_modes: HashMap<Kind, Vec<Item>>,
    /// Active editor info `(path, current_line_1based, total_lines)` for `:` (`Kind::GoToLine`).
    active_file: Option<(String, usize, usize)>,
    query: String,
    /// The items matching a query, best first (their indices): scored once per `(kind, query)`, not per frame.
    found: std::cell::RefCell<Option<(Kind, String, Vec<usize>)>>,
    selected: usize,
    scroll: bool,
    focus: bool,
    place_caret_end: bool,
}

/// Prefix character that activates each switchable palette mode (`WF-3` + `OV-11`).
pub fn prefix_for(kind: Kind) -> &'static str {
    match kind {
        Kind::Commands => ">",
        Kind::Headings => "@",
        Kind::Symbols => "#",
        Kind::GoToLine => ":",
        Kind::Projects => "~",
        Kind::Files | Kind::Environments | Kind::DiffBase => "",
    }
}

/// Detects the active palette mode and returns `(mode, stripped_filter_query)` from the raw input.
pub fn mode_from_query(query: &str) -> (Kind, &str) {
    if let Some(rest) = query.strip_prefix('>') {
        (Kind::Commands, rest)
    } else if let Some(rest) = query.strip_prefix('@') {
        (Kind::Headings, rest)
    } else if let Some(rest) = query.strip_prefix('#') {
        (Kind::Symbols, rest)
    } else if let Some(rest) = query.strip_prefix(':') {
        (Kind::GoToLine, rest)
    } else if let Some(rest) = query.strip_prefix('~') {
        (Kind::Projects, rest)
    } else {
        (Kind::Files, query)
    }
}

/// Calibrated MRU boost (`WF-3`): `+1.5 / (1.0 + rank as f32)` on non-empty queries, cleanly
/// breaking ties without overriding consecutive (`+5.0`) or word-start (`+3.0`) fuzzy hits.
pub fn mru_boost(rank: Option<usize>) -> f32 {
    rank.map_or(0.0, |r| 1.5 / (1.0 + r as f32))
}

/// fuzzy.ts: every query character must appear in order; consecutive and word-start hits score
/// higher, and shorter texts win ties.
pub fn score(query: &str, text: &str) -> Option<f32> {
    let q: String = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if q.is_empty() {
        return Some(0.0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut score, mut ti, mut last) = (0.0f32, 0usize, -2isize);
    for ch in q.chars() {
        let found = (ti..t.len()).find(|&i| t[i] == ch)?;
        let word_start = found == 0 || " \t/_.-".contains(t[found - 1]);
        score +=
            if found as isize == last + 1 { 5.0 } else { 1.0 } + if word_start { 3.0 } else { 0.0 };
        last = found as isize;
        ti = found + 1;
    }
    Some(score - t.len() as f32 * 0.01)
}

/// The command, its label and its shortcut (if it has one), in the palette's order.
const COMMANDS: &[(&str, &str, &str)] = &[
    ("recompile", "Recompile", "recompile"),
    ("open-file", "Open file…", "quick-open"),
    ("switch-project", "Switch project…", ""),
    ("search", "Search in project", "search"),
    ("cite", "Insert citation", "cite"),
    ("figure", "Insert figure…", ""),
    ("table", "Insert table…", ""),
    ("snippets", "Edit snippets…", ""),
    ("symbols", "Insert symbol…", "symbols"),
    ("wrap-env", "Wrap selection in an environment…", "wrap-env"),
    ("words", "Word count", ""),
    ("preflight", "Pre-flight check…", ""),
    ("shortcuts", "Keyboard shortcuts", "shortcuts"),
    ("snapshot", "Save a snapshot", "snapshot"),
    ("history", "History", ""),
    (
        "diff-against",
        "Compare the PDF with a commit or snapshot (latexdiff)…",
        "",
    ),
    (
        "diff-last-commit",
        "Compare the PDF with the last commit (latexdiff)",
        "",
    ),
    ("comment", "Add a comment", "add-comment"),
    ("comments", "Comments", ""),
    ("share-review", "Share for review", ""),
    ("bib-manager", "Bibliography manager…", ""),
    ("git", "Git", ""),
    ("todos", "TODOs", ""),
    ("ai-open", "Open AI assistant", ""),
    ("ai-ask", "Ask or edit selection with AI", ""),
    ("format", "Format document", ""),
    ("reindent", "Reindent lines", "reindent"),
    ("align-table", "Align Table Columns", ""),
    ("sync", "Show this line in the PDF", "sync"),
    ("focus", "Focus mode", "focus"),
    ("toggle-wrap", "Turn line wrapping on or off", ""),
    ("toggle-dark-pdf", "Turn dark PDF pages on or off", ""),
    ("new-file", "New file…", ""),
    ("goto-heading", "Go to a section…", "goto-heading"),
    ("goto-symbol", "Go to label or citation…", "goto-symbol"),
    ("rename-symbol", "Rename label or citation key…", "rename"),
    ("reopen-tab", "Reopen the last closed tab", "reopen-tab"),
    ("reveal", "Show the open file in the file tree", ""),
    ("unused", "Find unused files…", ""),
    ("undo-files", "Undo the last file operation", ""),
    ("deleted", "Recently deleted files…", ""),
    ("zotero-cite", "Cite from Zotero…", ""),
    ("zotero-sync", "Sync zotero.bib from Zotero", ""),
    ("export-pdf", "Export PDF…", ""),
    (
        "compare-pdf",
        "Compare PDF with the previous build or a snapshot…",
        "",
    ),
    (
        "export-annotated-pdf",
        "Export annotated slides with notes…",
        "",
    ),
    ("present", "Present full screen", ""),
    ("present-console", "Present with Presenter Console", ""),
    ("open-external", "Open the PDF in an external viewer", ""),
    ("save-template", "Save as template…", ""),
    ("export-zip", "Export project (.zip)…", ""),
    ("preflight", "Pre-Flight Check…", ""),
    ("export-arxiv", "Export for arXiv…", ""),
    (
        "export-arxiv-flat",
        "Export for arXiv as one .tex file…",
        "",
    ),
    ("save", "Save all files", "save"),
    ("close-tab", "Close tab", "close-tab"),
    ("undo", "Undo", "undo"),
    ("redo", "Redo", "redo"),
    ("find", "Find in file", "find"),
    ("goto-line", "Go to line…", "goto-line"),
    (
        "select-all-matches",
        "Select all matches",
        "select-all-matches",
    ),
    ("next-problem", "Next problem", "next-problem"),
    ("prev-problem", "Previous problem", "prev-problem"),
    ("next-todo", "Next TODO", "next-todo"),
    ("prev-todo", "Previous TODO", "prev-todo"),
    ("next-comment", "Next review comment", "next-comment"),
    ("prev-comment", "Previous review comment", "prev-comment"),
    ("definition", "Go to definition", "definition"),
    ("references", "Find references", "references"),
    ("bold", "Bold", "bold"),
    ("italic", "Italic", "italic"),
    (
        "heading-down",
        "Make heading one level deeper",
        "heading-down",
    ),
    ("heading-up", "Make heading one level higher", "heading-up"),
    ("fold-all", "Fold everything", "fold-all"),
    ("unfold-all", "Unfold everything", "unfold-all"),
    ("project-settings", "Project settings", ""),
    ("preferences", "Preferences", ""),
    ("guide", "User guide", ""),
    ("report", "Report a problem…", ""),
    ("close", "All projects", ""),
];

/// The palette's commands the editor runs (`Editor::queued`).
const EDITOR: &[&str] = &[
    "undo",
    "redo",
    "find",
    "goto-line",
    "select-all-matches",
    "next-problem",
    "prev-problem",
    "next-todo",
    "prev-todo",
    "next-comment",
    "prev-comment",
    "definition",
    "references",
    "bold",
    "italic",
    "heading-down",
    "heading-up",
    "fold-all",
    "unfold-all",
];

/// A command's name, the same in the palette and the menus.
pub fn label(id: &str, focus_mode: bool) -> &'static str {
    if id == "focus" && focus_mode {
        return "Leave focus mode";
    }
    COMMANDS.iter().find(|c| c.0 == id).map_or("", |c| c.1)
}

pub const GUIDE: &str = "https://github.com/NilsBriggen/lemmata/blob/main/docs/guide.md";

/// One palette command per setting of Preferences, named like "Preferences: Dark PDF pages", with
/// its section on the right and its search words behind it.
fn pref_items() -> impl Iterator<Item = Item> {
    crate::screens::prefs_search::INDEX
        .iter()
        .enumerate()
        .map(|(i, e)| Item {
            label: format!("Preferences: {}", e.title),
            detail: e.section.title().to_owned(),
            search_extra: e.keywords.to_owned(),
            mru_rank: None,
            icon: Some(icons::SETTINGS),
            cmd: Cmd::Pref(i),
        })
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn env_display(env: &str) -> String {
    let base = env.trim_end_matches('*');
    if base.is_empty() {
        return "Label".into();
    }
    match base {
        "equation" | "align" | "gather" | "multline" | "flalign" | "alignat" => "Equation".into(),
        "figure" | "subfigure" | "wrapfigure" | "sidewaysfigure" => "Figure".into(),
        "table" | "subtable" | "sidewaystable" | "longtable" => "Table".into(),
        _ => {
            let mut chars = base.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => "Label".into(),
            }
        }
    }
}

fn label_icon(env: &str) -> Icon {
    match env.trim_end_matches('*') {
        "figure" | "subfigure" | "wrapfigure" | "sidewaysfigure" => icons::IMAGE,
        "table" | "subtable" | "sidewaystable" | "longtable" => icons::TABLE,
        "equation" | "align" | "gather" | "multline" | "flalign" | "alignat" => icons::SIGMA,
        "part" | "chapter" | "section" | "subsection" | "subsubsection" | "paragraph" => {
            icons::HEADING
        }
        _ => icons::LINK,
    }
}

fn format_label_detail(l: &lemmata_project::extras::Label) -> String {
    let kind = env_display(&l.env);
    let loc = format!("{}:{}", tree::base_name(&l.file), l.line.max(1));
    let snip: String = l.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    if snip.is_empty() {
        format!("{kind} · {loc}")
    } else {
        format!("{kind} · {} · {loc}", truncate_chars(&snip, 36))
    }
}

fn format_cite_detail(c: &lemmata_bib::Entry) -> String {
    let mut parts = Vec::new();
    match (c.authors.trim(), c.year.trim()) {
        ("", "") => {}
        (a, "") => parts.push(a.to_owned()),
        ("", y) => parts.push(format!("({y})")),
        (a, y) => parts.push(format!("{a} ({y})")),
    }
    let title: String = c.title.split_whitespace().collect::<Vec<_>>().join(" ");
    if !title.is_empty() {
        parts.push(truncate_chars(&title, 44));
    }
    if parts.is_empty() {
        if !c.file.is_empty() {
            format!("{}:{}", tree::base_name(&c.file), c.line.max(1))
        } else {
            "Citation".into()
        }
    } else {
        parts.join(" · ")
    }
}

/// Pure string path normalization for comparing project paths without touching the filesystem.
fn norm_project_path(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
}

/// Display name of a project folder path computed strictly in-memory (zero `fs` calls).
fn project_display_name(path: &str) -> String {
    let trimmed = norm_project_path(path);
    trimmed
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(trimmed)
        .to_owned()
}

impl Palette {
    /// Types into the search box (tests).
    #[cfg(test)]
    pub(super) fn set_query(&mut self, q: &str) {
        self.query = q.into();
    }

    fn new(kind: Kind, items: Vec<Item>) -> Self {
        let locked_env = matches!(kind, Kind::Environments | Kind::DiffBase);
        let query = prefix_for(kind).to_owned();
        let mut cached_modes = HashMap::new();
        if !locked_env && kind != Kind::GoToLine {
            cached_modes.insert(kind, items.clone());
        }
        Palette {
            kind,
            locked_env,
            typed_item: None,
            diff_signature: (0, 0),
            items,
            cached_modes,
            active_file: None,
            query,
            found: Default::default(),
            selected: 0,
            scroll: false,
            focus: true,
            place_caret_end: true,
        }
    }

    /// Filter text with the mode prefix stripped (when not locked to `Kind::Environments`).
    fn effective_query(&self) -> &str {
        if self.locked_env {
            &self.query
        } else {
            mode_from_query(&self.query).1
        }
    }

    /// Synchronizes `self.kind` and `self.items` with the leading prefix of `self.query`.
    fn sync_mode(&mut self, build: &mut impl FnMut(Kind) -> Vec<Item>) {
        if self.locked_env {
            if self.kind == Kind::DiffBase {
                let typed = super::quick_diff::rev_candidate(&self.query)
                    .map(|r| super::quick_diff::typed_item(&r));
                if typed.as_ref().map(|i| &i.cmd) != self.typed_item.as_ref().map(|i| &i.cmd) {
                    self.typed_item = typed;
                    self.selected = 0;
                    *self.found.borrow_mut() = None;
                }
            }
            return;
        }
        let (target, _) = mode_from_query(&self.query);
        if target != self.kind {
            self.kind = target;
            self.selected = 0;
            self.scroll = true;
            *self.found.borrow_mut() = None;
            if target == Kind::GoToLine {
                self.rebuild_goto_items();
            } else {
                let items = self
                    .cached_modes
                    .entry(target)
                    .or_insert_with(|| build(target))
                    .clone();
                self.items = items;
            }
        } else if target == Kind::GoToLine {
            self.rebuild_goto_items();
            *self.found.borrow_mut() = None;
        }
    }

    fn rebuild_goto_items(&mut self) {
        self.items.clear();
        let Some((path, cur_line, total_lines)) = &self.active_file else {
            return;
        };
        let arg = self.effective_query().trim();
        if arg.is_empty() {
            return;
        }
        if let Some((line, col_1based)) =
            crate::editor::search::parse_goto(arg, *cur_line, *total_lines)
        {
            let label = match col_1based {
                Some(c) => format!("Go to line {line}, column {c}"),
                None => format!("Go to line {line}"),
            };
            let col_0based = col_1based.map_or(0, |c| c.saturating_sub(1));
            self.items.push(Item {
                label,
                detail: format!(
                    "{} · line {cur_line} of {total_lines}",
                    tree::base_name(path)
                ),
                search_extra: String::new(),
                mru_rank: None,
                icon: Some(icons::ARROW_RIGHT),
                cmd: Cmd::GotoCol(path.clone(), line, col_0based),
            });
        }
    }

    fn placeholder(&self) -> &'static str {
        match self.kind {
            Kind::Files => "Open a file by name",
            Kind::Environments => "Wrap the selection in…",
            Kind::Headings => "Go to a section",
            Kind::Symbols => "Go to a label or citation key",
            Kind::GoToLine => "Go to line (e.g. 42, 42:10, +5, 50%)",
            Kind::Projects => "Switch to a recent project",
            Kind::DiffBase => "Compare with a commit, snapshot or revision (HEAD~2, v1.0…)",
            Kind::Commands => "Type a command",
        }
    }

    fn empty_message(&self) -> String {
        match self.kind {
            Kind::GoToLine => match &self.active_file {
                None => "No active text file.".into(),
                Some((_, cur, total)) if self.effective_query().trim().is_empty() => {
                    format!("Type a line (1–{total}), line:col, +n/-n, or n% (now on line {cur}).")
                }
                Some(_) => "Enter a valid line (e.g. 42, 42:10, +5, 50%).".into(),
            },
            Kind::Projects if self.items.is_empty() => "No other recent projects.".into(),
            Kind::Symbols if self.items.is_empty() => {
                "No labels or citations found in this project.".into()
            }
            _ => "Nothing matches.".into(),
        }
    }

    fn results(&self) -> Vec<&Item> {
        if self.kind == Kind::GoToLine {
            return self.items.iter().collect();
        }
        let fq = self.effective_query();
        let mut found = self.found.borrow_mut();
        if found
            .as_ref()
            .is_none_or(|(k, q, _)| *k != self.kind || q != fq)
        {
            let best: Vec<usize> = if fq.trim().is_empty() {
                let mut indices: Vec<usize> = (0..self.items.len()).collect();
                // Stable sort: MRU items come first in rank order, followed by natural order.
                indices.sort_by_key(|&n| {
                    (
                        self.items[n].mru_rank.is_none(),
                        self.items[n].mru_rank.unwrap_or(usize::MAX),
                    )
                });
                indices.into_iter().take(100).collect()
            } else {
                let mut scored: Vec<(f32, usize)> = self
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(n, i)| {
                        let haystack = if i.search_extra.is_empty() {
                            format!("{} {}", i.label, i.detail)
                        } else {
                            format!("{} {} {}", i.label, i.detail, i.search_extra)
                        };
                        score(fq, &haystack).map(|s| (s + mru_boost(i.mru_rank), n))
                    })
                    .collect();
                // Stable: equal scores keep the list's order.
                scored.sort_by(|a, b| b.0.total_cmp(&a.0));
                scored.into_iter().take(100).map(|(_, n)| n).collect()
            };
            *found = Some((self.kind, fq.to_owned(), best));
        }
        self.typed_item
            .iter()
            .chain(found.iter().flat_map(|f| &f.2).map(|&n| &self.items[n]))
            .collect()
    }

    fn group_title(&self) -> &'static str {
        match self.kind {
            Kind::Commands => "Commands",
            Kind::Files => "Files",
            Kind::Environments => "Environments",
            Kind::Headings => "Sections",
            Kind::Symbols => "Labels & citations",
            Kind::GoToLine => "Go to line",
            Kind::Projects => "Recent projects",
            Kind::DiffBase => "Compare with",
        }
    }

    fn dialog_title(&self) -> &'static str {
        match self.kind {
            Kind::Commands => "Command palette",
            Kind::Files => "Quick open",
            Kind::Environments => "Wrap in environment",
            Kind::Headings => "Go to section",
            Kind::Symbols => "Go to label or citation",
            Kind::GoToLine => "Go to line",
            Kind::Projects => "Switch project",
            Kind::DiffBase => "Compare the PDF with…",
        }
    }

    fn item_icon(&self, item: &Item) -> Icon {
        if let Some(ico) = item.icon {
            return ico;
        }
        match (&self.kind, &item.cmd) {
            (Kind::Files, Cmd::Open(path)) => {
                if tree::is_viewer_file(path) {
                    icons::FILE_IMAGE
                } else {
                    icons::FILE_TEXT
                }
            }
            (Kind::Files, _) => icons::FILE_TEXT,
            (Kind::Environments, _) => icons::CODE,
            (Kind::Headings, _) => icons::LIST_TREE,
            (Kind::Symbols, _) => icons::BOOK_OPEN,
            (Kind::GoToLine, _) => icons::ARROW_RIGHT,
            (Kind::Projects, _) => icons::FOLDER,
            (Kind::DiffBase, _) => icons::HISTORY,
            (Kind::Commands, Cmd::Command(id)) => match *id {
                "recompile" => icons::REFRESH_CW,
                "open-file" | "new-file" | "reveal" => icons::FILE_TEXT,
                "switch-project" => icons::FOLDER_OPEN,
                "search" | "find" => icons::SEARCH,
                "project-settings" | "preferences" => icons::SETTINGS,
                "git" => icons::GIT_BRANCH,
                "history" | "snapshot" | "diff-against" | "diff-last-commit" => icons::HISTORY,
                "comments" | "comment" => icons::MESSAGE_SQUARE,
                "todos" => icons::CIRCLE_CHECK,
                "ai-open" | "ai-ask" => icons::SPARKLES,
                "cite" | "bib-manager" | "zotero-cite" | "zotero-sync" => icons::BOOK_OPEN,
                "symbols" => icons::SIGMA,
                "present" | "present-console" => icons::PRESENTATION,
                "share-review" => icons::UPLOAD,
                _ => icons::SPARKLES,
            },
            _ => icons::SPARKLES,
        }
    }

    /// None while open; Some(None) when closed, Some(Some(cmd)) when an item was picked.
    fn show(
        &mut self,
        ctx: &egui::Context,
        p: &Colors,
        mut build_mode: impl FnMut(Kind) -> Vec<Item>,
    ) -> Option<Option<Cmd>> {
        self.sync_mode(&mut build_mode);
        let screen = ctx.content_rect();
        let n = self.results().len();
        let mut picked: Option<Option<Cmd>> = None;
        ctx.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                self.selected = (self.selected + 1).min(n.saturating_sub(1));
                self.scroll = true;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                self.selected = self.selected.saturating_sub(1);
                self.scroll = true;
            }
            // Home and End stay with the text field's caret.
            if i.consume_key(Modifiers::NONE, Key::PageDown) {
                self.selected = (self.selected + 8).min(n.saturating_sub(1));
                self.scroll = true;
            }
            if i.consume_key(Modifiers::NONE, Key::PageUp) {
                self.selected = self.selected.saturating_sub(8);
                self.scroll = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                picked = Some(None);
            }
            // Options aren't tab stops: Tab / Shift+Tab stay in the input.
            i.consume_key(Modifiers::NONE, Key::Tab);
            i.consume_key(Modifiers::SHIFT, Key::Tab);
        });
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
            if let Some(cmd) = self.results().get(self.selected).map(|i| i.cmd.clone()) {
                picked = Some(Some(cmd));
            } else if self.kind != Kind::GoToLine {
                picked = Some(None);
            }
        }
        let backdrop = egui::Area::new(egui::Id::unique("palette-backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, r) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(rect, 0, p.scrim_at(82));
                r
            });
        let width = 500.0f32.min(screen.width() - 32.0).max(280.0);
        let area = egui::Area::new(egui::Id::unique("palette"))
            .kind(egui::UiKind::Modal)
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_TOP)
            .fixed_pos(pos2(
                screen.center().x,
                screen.top() + screen.height() * 0.12,
            ));
        let layer = area.layer();
        ctx.memory_mut(|m| m.set_modal_layer(layer));
        let panel_resp = area
            .show(ctx, |ui| {
                ui.set_width(width);
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(theme::R_LG)
                    .shadow(p.shadow_lg)
                    .show(ui, |ui| {
                        ui.set_width(width - 2.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        // 46 px search header with leading search icon and trailing Esc badge.
                        let (head_rect, _) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
                        let mut head = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(head_rect.shrink2(vec2(14.0, 0.0)))
                                .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        );
                        head.spacing_mut().item_spacing.x = 10.0;
                        icons::show(&mut head, icons::SEARCH, 15.0, p.faint);
                        let before = self.query.clone();
                        let placeholder = self.placeholder();
                        let input_w = (head.available_width() - 42.0).max(100.0);
                        let r = egui::TextEdit::singleline(&mut self.query)
                            .hint_text(RichText::new(placeholder).size(14.0).color(p.faint))
                            .font(FontId::proportional(14.0))
                            .text_color(p.ink)
                            .frame(egui::Frame::NONE)
                            .desired_width(input_w)
                            .show(&mut head)
                            .response
                            .response;
                        head.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            widgets::kbd(ui, p, "Esc");
                        });
                        if self.query != before {
                            self.selected = 0;
                            self.scroll = true;
                            self.sync_mode(&mut build_mode);
                        }
                        let active_placeholder = self.placeholder();
                        ui.ctx()
                            .accesskit_node_builder(r.id, |n| n.set_label(active_placeholder));
                        let need_focus = std::mem::take(&mut self.focus) || !r.has_focus();
                        if need_focus {
                            r.request_focus();
                        }
                        if std::mem::take(&mut self.place_caret_end) {
                            let end = self.query.chars().count();
                            if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), r.id) {
                                st.cursor.set_char_range(Some(egui::text::CCursorRange::one(
                                    egui::text::CCursor::new(end),
                                )));
                                st.store(ui.ctx(), r.id);
                            }
                        }
                        ui.painter().hline(
                            head_rect.x_range(),
                            head_rect.bottom() - 0.5,
                            Stroke::new(1.0, p.border),
                        );
                        let group_title = self.group_title();
                        let is_commands = self.kind == Kind::Commands;
                        let query_chars: Vec<char> = self
                            .effective_query()
                            .to_lowercase()
                            .chars()
                            .filter(|c| !c.is_whitespace())
                            .collect();
                        let max_h = (screen.height() - 210.0).clamp(140.0, screen.height() * 0.50);
                        let results: Vec<Item> = self.results().into_iter().cloned().collect();
                        let empty_msg = self.empty_message();
                        let w = ui.available_width();
                        ui.allocate_ui(vec2(w, max_h + 12.0), |ui| {
                            egui::Frame::new()
                                .inner_margin(Margin::same(6))
                                .show(ui, |ui| {
                                    egui::ScrollArea::vertical()
                                        .max_height(max_h)
                                        .scroll_bar_visibility(
                                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                                        )
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            if !results.is_empty() {
                                                egui::Frame::new()
                                                    .inner_margin(Margin {
                                                        left: 8,
                                                        right: 8,
                                                        top: 6,
                                                        bottom: 4,
                                                    })
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(
                                                                group_title.to_uppercase(),
                                                            )
                                                            .font(FontId::new(
                                                                11.0,
                                                                theme::font::sans_600(),
                                                            ))
                                                            .color(p.faint),
                                                        );
                                                    });
                                            } else {
                                                egui::Frame::new()
                                                    .inner_margin(Margin::same(12))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(&empty_msg)
                                                                .color(p.muted),
                                                        );
                                                    });
                                            }
                                            for (i, item) in results.iter().enumerate() {
                                                let (rect, row) = ui.allocate_exact_size(
                                                    vec2(ui.available_width(), 34.0),
                                                    Sense::click(),
                                                );
                                                row.widget_info(|| {
                                                    egui::WidgetInfo::selected(
                                                        egui::Role::ListBoxOption,
                                                        true,
                                                        i == self.selected,
                                                        &item.label,
                                                    )
                                                });
                                                if row.hovered()
                                                    && ui.input(|i| {
                                                        i.pointer.delta() != egui::Vec2::ZERO
                                                    })
                                                {
                                                    self.selected = i;
                                                }
                                                let selected = i == self.selected;
                                                if selected {
                                                    ui.ctx().accesskit_node_builder(r.id, |n| {
                                                        n.set_active_descendant(
                                                            egui::accesskit::NodeId::from(
                                                                row.id.value(),
                                                            ),
                                                        )
                                                    });
                                                    ui.painter().rect_filled(
                                                        rect,
                                                        CornerRadius::same(7),
                                                        p.accent_soft,
                                                    );
                                                    if std::mem::take(&mut self.scroll) {
                                                        ui.scroll_to_rect(rect, None);
                                                    }
                                                }
                                                let inner = rect.shrink2(vec2(8.0, 0.0));
                                                let ico_rect = Rect::from_min_size(
                                                    pos2(inner.left(), inner.center().y - 7.5),
                                                    vec2(15.0, 15.0),
                                                );
                                                icons::paint(
                                                    ui.painter(),
                                                    ico_rect,
                                                    self.item_icon(item),
                                                    if selected { p.accent_text } else { p.faint },
                                                );
                                                let label_x = ico_rect.right() + 10.0;
                                                let detail = ui.painter().layout_no_wrap(
                                                    item.detail.clone(),
                                                    FontId::monospace(11.0),
                                                    p.faint,
                                                );
                                                let has_kbd =
                                                    is_commands && !item.detail.is_empty();
                                                let pill_pad = if has_kbd { 12.0 } else { 0.0 };
                                                let dw = (detail.size().x + pill_pad)
                                                    .min(inner.width() * 0.50);
                                                let label_clip = Rect::from_min_max(
                                                    pos2(label_x, inner.top()),
                                                    pos2(
                                                        (inner.right() - dw - 10.0)
                                                            .max(label_x + 20.0),
                                                        inner.bottom(),
                                                    ),
                                                );
                                                let base_ink =
                                                    if selected { p.ink } else { p.ink_2 };
                                                let mut job = egui::text::LayoutJob::default();
                                                let mut qi = 0usize;
                                                let highlight_matches = self.kind != Kind::GoToLine;
                                                for ch in item.label.chars() {
                                                    let hit = highlight_matches
                                                        && qi < query_chars.len()
                                                        && ch.to_lowercase().next().is_some_and(
                                                            |lc| lc == query_chars[qi],
                                                        );
                                                    if hit {
                                                        qi += 1;
                                                    }
                                                    job.append(
                                                        &ch.to_string(),
                                                        0.0,
                                                        egui::TextFormat {
                                                            font_id: if hit {
                                                                FontId::new(
                                                                    13.0,
                                                                    theme::font::sans_600(),
                                                                )
                                                            } else {
                                                                FontId::proportional(13.0)
                                                            },
                                                            color: if hit {
                                                                p.ink
                                                            } else {
                                                                base_ink
                                                            },
                                                            ..Default::default()
                                                        },
                                                    );
                                                }
                                                let lg = ui.fonts_mut(|f| f.layout_job(job));
                                                ui.painter().with_clip_rect(label_clip).galley(
                                                    pos2(
                                                        label_x,
                                                        inner.center().y - lg.size().y / 2.0,
                                                    ),
                                                    lg,
                                                    base_ink,
                                                );
                                                if !item.detail.is_empty() {
                                                    if has_kbd {
                                                        let pr = Rect::from_min_size(
                                                            pos2(
                                                                inner.right() - dw,
                                                                inner.center().y - 10.0,
                                                            ),
                                                            vec2(dw, 20.0),
                                                        );
                                                        ui.painter().rect(
                                                            pr,
                                                            CornerRadius::same(theme::R_SM),
                                                            p.surface_2,
                                                            Stroke::new(1.0, p.border),
                                                            StrokeKind::Inside,
                                                        );
                                                        ui.painter().with_clip_rect(pr).galley(
                                                            pr.center() - detail.size() / 2.0,
                                                            detail,
                                                            p.faint,
                                                        );
                                                    } else {
                                                        let clip = Rect::from_min_max(
                                                            pos2(inner.right() - dw, inner.top()),
                                                            inner.max,
                                                        );
                                                        ui.painter().with_clip_rect(clip).galley(
                                                            pos2(
                                                                inner.right()
                                                                    - detail.size().x.min(dw),
                                                                inner.center().y
                                                                    - detail.size().y / 2.0,
                                                            ),
                                                            detail,
                                                            p.faint,
                                                        );
                                                    }
                                                }
                                                if row.clicked() {
                                                    picked = Some(Some(item.cmd.clone()));
                                                }
                                            }
                                        });
                                });
                        });
                        // Key-hint footer strip.
                        let (foot_rect, _) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                        ui.painter().hline(
                            foot_rect.x_range(),
                            foot_rect.top() + 0.5,
                            Stroke::new(1.0, p.border),
                        );
                        let mut foot = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(foot_rect.shrink2(vec2(14.0, 0.0)))
                                .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        );
                        foot.spacing_mut().item_spacing.x = 6.0;
                        let hint = |ui: &mut egui::Ui, key: &str, what: &str| {
                            widgets::kbd(ui, p, key);
                            ui.label(RichText::new(what).size(12.0).color(p.muted));
                            ui.add_space(6.0);
                        };
                        hint(&mut foot, "↑↓", "move");
                        let action_word = match self.kind {
                            Kind::Commands => "run",
                            Kind::GoToLine => "jump",
                            Kind::Projects => "switch",
                            Kind::DiffBase => "compare",
                            _ => "open",
                        };
                        hint(&mut foot, "Enter", action_word);
                        if !self.locked_env {
                            foot.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    // Typed first, these switch what the palette lists. Right to
                                    // left: each word goes in before the key that starts it.
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for (key, what) in [
                                        ("~", "projects"),
                                        (":", "line"),
                                        ("#", "symbols"),
                                        ("@", "sections"),
                                        (">", "commands"),
                                    ] {
                                        // Drop hints that would run into the left ones.
                                        if ui.available_width() < 80.0 {
                                            break;
                                        }
                                        ui.add_space(6.0);
                                        ui.label(RichText::new(what).size(12.0).color(p.muted));
                                        widgets::kbd(ui, p, key);
                                    }
                                },
                            );
                        }
                    });
            })
            .response;
        let dialog_title = self.dialog_title();
        panel_resp
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Dialog, true, dialog_title));
        let panel = panel_resp.rect;
        if backdrop.inner.clicked()
            && !panel.contains(backdrop.inner.interact_pointer_pos().unwrap_or_default())
        {
            picked = Some(None);
        }
        picked
    }
}

impl Workspace {
    /// Active text editor's `(path, current_line_1based, total_lines)` for `:` Go to line mode.
    fn active_file_goto_info(&self) -> Option<(String, usize, usize)> {
        let path = self.tabs.active.as_ref()?;
        let ed = self.tabs.editors.get(path)?;
        let cur_line = ed.doc.line_of(ed.doc.selection.main().head) + 1;
        let total = ed.doc.line_count().max(1);
        Some((path.to_string(), cur_line, total))
    }

    /// Builds items for a palette mode strictly from in-memory state (zero UI-thread disk I/O).
    fn build_palette_items(&self, kind: Kind, settings: &Settings) -> Vec<Item> {
        match kind {
            Kind::Commands => {
                let show_pdf = settings.layout != "editor" && !self.focus_mode;
                let has_pdf = self.pane.view.shown_bytes().is_some();
                // The editor's commands do nothing without an open file: not offered then.
                let has_file = self
                    .tabs
                    .active
                    .as_ref()
                    .is_some_and(|a| self.tabs.editors.contains_key(a));
                let is_tex = self.tabs.active.as_deref().is_some_and(|a| {
                    self.tabs.editors.contains_key(a) && a.to_ascii_lowercase().ends_with(".tex")
                });
                let ai_on = self.ai_enabled(settings);
                let mut items: Vec<Item> = COMMANDS
                    .iter()
                    .filter(|c| !matches!(c.0, "ai-open" | "ai-ask") || ai_on)
                    .filter(|c| {
                        has_file
                            || !(EDITOR.contains(&c.0)
                                || matches!(
                                    c.0,
                                    "reindent" | "close-tab" | "format" | "align-table"
                                ))
                    })
                    .filter(|c| !matches!(c.0, "format" | "align-table") || is_tex)
                    // PDF commands need a built PDF (and presenting needs the PDF pane visible).
                    .filter(|c| {
                        !matches!(c.0, "present" | "present-console") || (show_pdf && has_pdf)
                    })
                    .filter(|c| {
                        !matches!(
                            c.0,
                            "sync" | "export-pdf" | "export-annotated-pdf" | "open-external"
                        ) || has_pdf
                    })
                    .map(|(id, _, key)| Item {
                        label: label(id, self.focus_mode).to_owned(),
                        detail: if key.is_empty() {
                            String::new()
                        } else {
                            let spec = keys_of(key);
                            if spec.is_empty() {
                                String::new()
                            } else {
                                display(spec)
                            }
                        },
                        search_extra: String::new(),
                        mru_rank: self.nav.recent_commands.iter().position(|r| r == id),
                        icon: None,
                        cmd: Cmd::Command(id),
                    })
                    .collect();
                // Every setting of Preferences is a command too: "Preferences: Dark PDF pages".
                items.extend(pref_items());
                items
            }
            Kind::Files => {
                fn files(entries: &[lemmata_project::Entry], out: &mut Vec<String>) {
                    for e in entries {
                        if e.is_dir {
                            files(&e.children, out);
                        } else {
                            out.push(e.path.clone());
                        }
                    }
                }
                let mut all = Vec::new();
                files(&self.info.tree, &mut all);
                all.into_iter()
                    // BUG-209: include viewer files (images & PDFs) alongside text files in Quick Open.
                    .filter(|p| tree::is_text_file(p) || tree::is_viewer_file(p))
                    .map(|p| {
                        let mru_rank = self.nav.recent_files.iter().position(|r| r == &p);
                        let icon = Some(if tree::is_viewer_file(&p) {
                            icons::FILE_IMAGE
                        } else {
                            icons::FILE_TEXT
                        });
                        Item {
                            label: tree::base_name(&p).to_owned(),
                            detail: p.rfind('/').map_or(String::new(), |i| p[..i].to_owned()),
                            search_extra: p.clone(),
                            mru_rank,
                            icon,
                            cmd: Cmd::Open(p),
                        }
                    })
                    .collect()
            }
            Kind::Environments => crate::editor::complete::environments()
                .iter()
                .map(|e| Item {
                    label: e.name.to_owned(),
                    detail: e.detail.to_owned(),
                    search_extra: String::new(),
                    mru_rank: None,
                    icon: Some(icons::CODE),
                    cmd: Cmd::Wrap(e.name),
                })
                .collect(),
            Kind::Headings => self
                .analysis
                .headings
                .iter()
                .map(|h| Item {
                    label: format!(
                        "{}{}",
                        "\u{2003}".repeat(h.level.saturating_sub(1) as usize),
                        if h.title.is_empty() {
                            "(untitled)"
                        } else {
                            &h.title
                        }
                    ),
                    detail: format!("{}:{}", tree::base_name(&h.file), h.line.max(1)),
                    search_extra: h.file.clone(),
                    mru_rank: None,
                    icon: Some(icons::LIST_TREE),
                    cmd: Cmd::Goto(h.file.clone(), (h.line as usize).max(1)),
                })
                .collect(),
            Kind::Symbols => {
                // Synchronous from in-memory `self.analysis.lookups.labels` and `self.analysis.lookups.cites` (`WF-3`).
                let mut out = Vec::with_capacity(
                    self.analysis.lookups.labels.len() + self.analysis.lookups.cites.len(),
                );
                for l in &self.analysis.lookups.labels {
                    out.push(Item {
                        label: l.label.clone(),
                        detail: format_label_detail(l),
                        search_extra: format!("{} {} {} {}", l.env, l.snippet, l.context, l.file),
                        mru_rank: None,
                        icon: Some(label_icon(&l.env)),
                        cmd: Cmd::Goto(l.file.clone(), (l.line as usize).max(1)),
                    });
                }
                for c in &self.analysis.lookups.cites {
                    out.push(Item {
                        label: c.key.clone(),
                        detail: format_cite_detail(c),
                        search_extra: format!("{} {} {} {}", c.names, c.year, c.title, c.file),
                        mru_rank: None,
                        icon: Some(icons::BOOK_OPEN),
                        cmd: Cmd::Goto(c.file.clone(), (c.line as usize).max(1)),
                    });
                }
                out
            }
            Kind::Projects => {
                // OV-11: purely in-memory from `self.nav.projects` — ZERO `fs::exists()` / `stat()`.
                let root = self.root.to_string_lossy();
                let cur = norm_project_path(&root);
                let mut seen = HashSet::new();
                self.nav
                    .projects
                    .iter()
                    .filter(|r| !r.path.is_empty())
                    .filter(|r| {
                        let norm = norm_project_path(&r.path);
                        norm != cur && seen.insert(norm.to_owned())
                    })
                    .map(|r| Item {
                        label: project_display_name(&r.path),
                        detail: r.path.clone(),
                        search_extra: String::new(),
                        mru_rank: None,
                        icon: Some(icons::FOLDER),
                        cmd: Cmd::SwitchProject(r.path.clone()),
                    })
                    .collect()
            }
            Kind::DiffBase => self.diff_base_items(),
            Kind::GoToLine => Vec::new(),
        }
    }

    /// Opens one of the lists, built synchronously from what the project has in memory.
    pub fn open_palette(&mut self, kind: Kind, settings: &Settings) {
        let items = self.build_palette_items(kind, settings);
        let mut pal = Palette::new(kind, items);
        pal.active_file = self.active_file_goto_info();
        if kind == Kind::GoToLine {
            pal.rebuild_goto_items();
        }
        self.overlays.palette = Some(pal);
    }

    pub(super) fn palette_ui(
        &mut self,
        ctx: &egui::Context,
        p: &Colors,
        backend: &Backend,
        settings: &mut Settings,
    ) -> Option<Action> {
        let mut pal = self.overlays.palette.take()?;
        pal.active_file = self.active_file_goto_info();
        // The commits and snapshots may arrive after the picker opened.
        if pal.kind == Kind::DiffBase && pal.diff_signature != self.diff_base_signature() {
            pal.diff_signature = self.diff_base_signature();
            pal.items = self.diff_base_items();
            *pal.found.borrow_mut() = None;
        }
        let picked = pal.show(ctx, p, |kind| self.build_palette_items(kind, settings));
        let Some(picked) = picked else {
            self.overlays.palette = Some(pal);
            return None;
        };
        let refocus = |ws: &mut Workspace| {
            if let Some(ed) = ws.active_editor() {
                ed.refocus = true;
            }
        };
        match picked {
            None => {
                refocus(self);
                None
            }
            Some(Cmd::Open(path)) => {
                self.nav.record_recent_file(&path);
                self.open_file(backend, &path);
                None
            }
            Some(Cmd::Goto(file, line)) => {
                if !file.is_empty() {
                    self.goto(backend, &file, line);
                }
                None
            }
            Some(Cmd::GotoCol(file, line, col)) => {
                if !file.is_empty() {
                    self.goto_col(backend, &file, line, col);
                }
                None
            }
            Some(Cmd::SwitchProject(path)) => {
                self.nav.pending_switch_project = Some(path);
                None
            }
            Some(Cmd::Wrap(name)) => {
                let indent = self.indent;
                if let Some(ed) = self.active_editor() {
                    crate::editor::commands::wrap_in_environment(&mut ed.doc, name, indent);
                    crate::editor::view::after_command(ed);
                    ed.refocus = true;
                }
                None
            }
            Some(base @ (Cmd::DiffGit(..) | Cmd::DiffSnapshot(..))) => {
                self.quick_diff(backend, settings, base);
                None
            }
            Some(Cmd::Pref(i)) => Some(Action::PreferencesAt(i)),
            Some(Cmd::Command(id)) => {
                self.nav.record_recent_command(id);
                self.run_command(ctx, id, backend, settings)
            }
        }
    }

    /// Runs a palette or menu command by its id.
    pub fn run_command(
        &mut self,
        ctx: &egui::Context,
        id: &str,
        backend: &Backend,
        settings: &mut Settings,
    ) -> Option<Action> {
        let mut action = None;
        let mut panel = |ws: &mut Workspace, which: SidePanel, settings: &mut Settings| {
            if ws.open_side(which, backend, settings) {
                action = Some(Action::Settings);
            }
        };
        match id {
            "recompile" => self.recompile(backend, settings),
            "open-file" => self.open_palette(Kind::Files, settings),
            "switch-project" => self.open_palette(Kind::Projects, settings),
            "search" => {
                self.open_search(None);
                settings.sidebar_open = true;
                settings.side_panel = "search".into();
                action = Some(Action::Settings);
            }
            "cite" => self.open_cite(backend, None),
            "figure" => self.open_figure(),
            "table" => self.open_table(),
            "snippets" => return Some(Action::Snippets),
            "symbols" => self.overlays.symbols = Some(Default::default()),
            "wrap-env" => self.open_palette(Kind::Environments, settings),
            "words" => self.open_word_count(backend),
            "preflight" => self.open_preflight(backend),
            "shortcuts" => self.overlays.shortcut_sheet = Some(String::new()),
            "snapshot" => self.panels.history.label = Some(String::new()),
            "history" => panel(self, SidePanel::History, settings),
            "diff-against" => self.open_diff_picker(backend, settings),
            "diff-last-commit" => self.quick_diff(
                backend,
                settings,
                Cmd::DiffGit("HEAD".into(), "HEAD (last commit)".into()),
            ),
            "comment" => {
                if self.add_comment(backend, settings) {
                    return Some(Action::Settings);
                }
            }
            "comments" => panel(self, SidePanel::Comments, settings),
            "share-review" => {
                if settings.share_enabled {
                    // The popover hangs under the top right of the window, where the PDF's
                    // Share button usually is.
                    let screen = ctx.content_rect();
                    let anchor = Rect::from_min_size(
                        pos2(screen.right() - 160.0, screen.top() + 96.0),
                        vec2(32.0, 28.0),
                    );
                    self.open_share(settings, anchor);
                } else if let Some(i) = crate::screens::prefs_search::index_of("Share for review") {
                    // Off until switched on: show where.
                    return Some(Action::PreferencesAt(i));
                }
            }
            "bib-manager" => self.open_bib_manager(backend, settings),
            "git" => panel(self, SidePanel::Git, settings),
            "todos" => panel(self, SidePanel::Todos, settings),
            "ai-open" => {
                if self.ai_enabled(settings) {
                    panel(self, SidePanel::Ai, settings);
                }
            }
            "ai-ask" => {
                if self.ai_enabled(settings) {
                    self.ai_attach_selection_and_open(backend, settings);
                    return Some(Action::Settings);
                }
            }
            "format" => self.format_document(backend),
            "reindent" => {
                let indent = self.indent;
                if let Some(ed) = self.active_editor() {
                    ed.reindent_lines(indent);
                }
            }
            "align-table" => {
                self.align_table_columns(settings);
            }
            "sync" => self.sync_forward(backend),
            "focus" => self.focus_mode = !self.focus_mode,
            "toggle-wrap" => {
                settings.word_wrap = !settings.word_wrap;
                return Some(Action::Settings);
            }
            "toggle-dark-pdf" => {
                settings.pdf_dark = !settings.pdf_dark;
                return Some(Action::Settings);
            }
            "new-file" => self.new_item(false, None),
            "goto-heading" => self.open_palette(Kind::Headings, settings),
            "goto-symbol" => self.open_palette(Kind::Symbols, settings),
            "rename-symbol" => self.open_rename(backend),
            "reopen-tab" => self.reopen_closed(backend),
            "reveal" => {
                if let Some(a) = self.tabs.active.clone() {
                    // Every folder above it opens, and the sidebar shows.
                    let mut at = Some(a.clone());
                    while let Some(dir) = at {
                        self.collapsed.remove(&dir);
                        at = dir.parent();
                    }
                    self.sel.selected = vec![a.clone()];
                    self.tree_cursor = Some(a);
                    self.panels.side_panel = SidePanel::Files;
                    self.focus_mode = false;
                    settings.sidebar_open = true;
                    settings.side_panel = "files".into();
                    action = Some(Action::Settings);
                }
            }
            "unused" => self.show_unused(backend),
            "undo-files" => self.undo_files(backend, settings),
            "deleted" => self.show_deleted(backend),
            "zotero-cite" => self.cite_from_zotero(backend),
            "zotero-sync" => self.sync_zotero(backend, true),
            "export-pdf" => self.export(backend, settings, Save::Pdf),
            "export-annotated-pdf" => self.export_annotated_pdf(backend, true),
            "compare-pdf" => {
                if self.open_pdf_compare(backend) && settings.layout == "editor" {
                    settings.layout = "split".into();
                    action = Some(Action::Settings);
                }
            }
            "present" => self.present_with(ctx, backend),
            "present-console" => self.present_with_console(ctx, backend),
            "open-external" => self.spawn(backend, |s| Msg::Done(s.open_pdf_externally())),
            "save-template" => {
                self.after_saving(backend, settings, |ws, _| {
                    ws.pending_save_template = true;
                });
            }
            "export-zip" => self.export(backend, settings, Save::Zip),
            "preflight" => self.open_preflight(backend),
            "export-arxiv" => self.open_arxiv_export(backend, false),
            "export-arxiv-flat" => self.open_arxiv_export(backend, true),
            "project-settings" => self.open_project_settings(),
            "preferences" => return Some(Action::Preferences),
            "guide" => backend.spawn(|s| Msg::Done(s.open_url(GUIDE.into()))),
            "report" => return Some(Action::Report),
            "close" => return Some(Action::Library),
            "save" => {
                if settings.auto_compile {
                    self.save_all(backend, settings);
                } else {
                    self.recompile(backend, settings);
                }
            }
            "close-tab" => {
                if let Some(a) = self.tabs.active.clone() {
                    self.close_tab(backend, &a, settings);
                }
            }
            // Shortcuts the editor handles: it runs them as their keys would.
            _ => {
                if let Some(&(cmd, _, _)) =
                    COMMANDS.iter().find(|c| c.0 == id && EDITOR.contains(&id))
                    && let Some(ed) = self.active_editor()
                {
                    ed.queued = Some(cmd);
                    ed.refocus = true;
                }
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_item(l: &str) -> Item {
        Item {
            label: l.into(),
            detail: String::new(),
            search_extra: String::new(),
            mru_rank: None,
            icon: None,
            cmd: Cmd::Open(l.into()),
        }
    }

    #[test]
    fn results_follow_the_query_though_they_are_cached() {
        let mut p = Palette::new(
            Kind::Files,
            vec![test_item("alpha.tex"), test_item("beta.tex")],
        );
        assert_eq!(p.results().len(), 2);
        p.query = "alp".into();
        assert_eq!(p.results().len(), 1);
        assert_eq!(p.results()[0].label, "alpha.tex");
        p.query = "bet".into();
        assert_eq!(p.results()[0].label, "beta.tex");
    }

    // fuzzy.test.ts
    #[test]
    fn fuzzy_needs_the_order_and_ranks_word_starts() {
        assert!(score("cmt", "chapters/method.tex").is_some());
        assert!(score("tmc", "chapters/method.tex").is_none());
        let files = [
            "chapters/introduction.tex",
            "main.tex",
            "figures/intro-plot.png",
        ];
        let rank = |q: &str| {
            let mut s: Vec<(f32, &str)> = files
                .iter()
                .filter_map(|f| score(q, f).map(|x| (x, *f)))
                .collect();
            s.sort_by(|a, b| b.0.total_cmp(&a.0));
            s.into_iter().map(|x| x.1).collect::<Vec<_>>()
        };
        assert_eq!(rank("main")[0], "main.tex");
        assert_eq!(rank("intro").len(), 2);
        assert_eq!(score("", "anything"), Some(0.0));
    }

    #[test]
    fn undo_and_redo_are_commands_the_editor_runs() {
        for id in ["undo", "redo"] {
            assert!(COMMANDS.iter().any(|c| c.0 == id) && EDITOR.contains(&id));
        }
        assert!(EDITOR.iter().all(|e| COMMANDS.iter().any(|c| c.0 == *e)));
    }

    #[test]
    fn every_command_has_a_name() {
        for (id, l, _) in COMMANDS {
            assert_eq!(label(id, false), *l);
        }
        assert_eq!(label("focus", true), "Leave focus mode");
        assert_eq!(label("align-table", false), "Align Table Columns");
        assert_eq!(label("switch-project", false), "Switch project…");
        assert_eq!(label("goto-symbol", false), "Go to label or citation…");
        assert_eq!(
            label("present-console", false),
            "Present with Presenter Console"
        );
    }

    #[test]
    fn prefix_mode_detection_and_calibrated_mru_boost() {
        assert_eq!(mode_from_query("main.tex"), (Kind::Files, "main.tex"));
        assert_eq!(mode_from_query(">recomp"), (Kind::Commands, "recomp"));
        assert_eq!(mode_from_query("@intro"), (Kind::Headings, "intro"));
        assert_eq!(mode_from_query("#eq:loss"), (Kind::Symbols, "eq:loss"));
        assert_eq!(mode_from_query(":42:5"), (Kind::GoToLine, "42:5"));
        assert_eq!(mode_from_query("~thesis"), (Kind::Projects, "thesis"));

        // Calibrated MRU boost formula: +1.5 / (1.0 + rank).
        assert!((mru_boost(Some(0)) - 1.5).abs() < 1e-6);
        assert!((mru_boost(Some(1)) - 0.75).abs() < 1e-6);
        assert!((mru_boost(Some(2)) - 0.5).abs() < 1e-6);
        assert_eq!(mru_boost(None), 0.0);

        // On empty query, MRU items appear first in rank order, followed by natural order.
        let mut a = test_item("alpha.tex");
        a.mru_rank = None;
        let mut b = test_item("beta.tex");
        b.mru_rank = Some(1);
        let mut c = test_item("gamma.tex");
        c.mru_rank = Some(0);
        let mut p = Palette::new(Kind::Files, vec![a, b, c]);
        let labels: Vec<&str> = p.results().into_iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["gamma.tex", "beta.tex", "alpha.tex"]);

        // On equal fuzzy matches ("tex"), rank-0 MRU wins the tie.
        p.query = "tex".into();
        let labels: Vec<&str> = p.results().into_iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels[0], "gamma.tex");

        // Stronger consecutive + word-start match (+5/+3) beats MRU boost (+1.5).
        let mut strong = test_item("method.tex");
        strong.mru_rank = None;
        let mut weak_mru = test_item("m_e_t_h_o_d.tex");
        weak_mru.mru_rank = Some(0);
        let mut p2 = Palette::new(Kind::Files, vec![weak_mru, strong]);
        p2.query = "method".into();
        assert_eq!(p2.results()[0].label, "method.tex");
    }

    #[test]
    fn align_table_columns_palette_command_aligns_as_single_undoable_dirty_edit() {
        // WR-5: "Align Table Columns" appears for `.tex` files, aligns `&`/`\\` columns via
        // `writing::table::align_table_columns`, marks the buffer dirty, and undoes in one step.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        let unaligned = "\\documentclass{article}\n\\begin{document}\n\\begin{tabular}{ll}\n  a & 1 \\\\\n  longer & 22 \\\\\n\\end{tabular}\n\\end{document}\n";
        std::fs::write(proj.join("main.tex"), unaligned).unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let mut settings = Settings::default();

        // No active editor yet: command is hidden from the palette.
        ws.open_palette(Kind::Commands, &settings);
        assert!(
            !ws.overlays
                .palette
                .as_ref()
                .unwrap()
                .items
                .iter()
                .any(|i| i.cmd == Cmd::Command("align-table"))
        );

        // Open `main.tex` with cursor inside the `tabular` environment (line 4, 1-based).
        let mut ed = crate::editor::view::Editor::new(unaligned, true);
        ed.path = "main.tex".into();
        ed.goto_line(4);
        ws.saves.buffers.loaded("main.tex", unaligned);
        ws.tabs.editors.insert("main.tex".into(), ed);
        ws.tabs.list = vec!["main.tex".into()];
        ws.tabs.active = Some("main.tex".into());

        // Offered in Command Palette with exact label "Align Table Columns".
        ws.open_palette(Kind::Commands, &settings);
        assert!(
            ws.overlays
                .palette
                .as_ref()
                .unwrap()
                .items
                .iter()
                .any(|i| i.cmd == Cmd::Command("align-table") && i.label == "Align Table Columns")
        );

        assert!(!ws.saves.buffers.is_dirty("main.tex"));
        ws.run_command(&ctx, "align-table", &backend, &mut settings);
        let aligned = ws.tabs.editors["main.tex"].doc.text();
        assert!(
            aligned.contains("  a      & 1  \\\\\n  longer & 22 \\\\"),
            "expected aligned columns, got:\n{aligned}"
        );
        assert!(
            ws.saves.buffers.is_dirty("main.tex"),
            "align-table must mark buffer dirty via buffers.edit"
        );

        // Single undo restores the exact original table.
        assert!(ws.tabs.editors.get_mut("main.tex").unwrap().doc.undo());
        assert_eq!(ws.tabs.editors["main.tex"].doc.text(), unaligned);
    }

    #[test]
    fn unified_six_mode_palette_prefixes_bug209_symbols_goto_projects_and_mru() {
        use egui_kittest::kittest::Queryable;

        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(proj.join("figures")).unwrap();
        let main_tex = "\\documentclass{article}\n\\begin{document}\n\\section{Introduction}\nLine 4 text\n\\end{document}\n";
        std::fs::write(proj.join("main.tex"), main_tex).unwrap();
        std::fs::write(proj.join("notes.tex"), "Notes\n").unwrap();
        std::fs::write(proj.join("figures/diagram.png"), b"\x89PNG").unwrap();
        std::fs::write(proj.join("figures/chart.pdf"), b"%PDF-1.4").unwrap();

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

        // Populate active editor, headings, in-memory lookups (labels + citations), and non-existent
        // recent projects (OV-11 zero-stat guarantee: must appear without touching disk!).
        let mut ed = crate::editor::view::Editor::new(main_tex, true);
        ed.path = "main.tex".into();
        ws.saves.buffers.loaded("main.tex", main_tex);
        ws.tabs.editors.insert("main.tex".into(), ed);
        ws.tabs.list = vec!["main.tex".into()];
        ws.tabs.active = Some("main.tex".into());
        ws.analysis.headings = vec![lemmata_project::Heading {
            level: 2,
            title: "Introduction".into(),
            file: "main.tex".into(),
            line: 3,
            words: 10,
        }];
        ws.analysis.lookups.labels = vec![lemmata_project::extras::Label {
            label: "eq:loss".into(),
            file: "main.tex".into(),
            line: 4,
            context: String::new(),
            env: "equation".into(),
            snippet: "L = x^2".into(),
            graphic: String::new(),
        }];
        ws.analysis.lookups.cites = vec![lemmata_bib::Entry {
            key: "knuth84".into(),
            kind: "book".into(),
            title: "The TeXbook".into(),
            authors: "Knuth".into(),
            names: "Donald E. Knuth".into(),
            year: "1984".into(),
            file: "refs.bib".into(),
            line: 12,
        }];
        // Include current project (must be excluded) and a non-existent remote path (proving zero stat).
        let unmounted = "/nonexistent-nfs-mount-for-ov11/other-thesis".to_owned();
        ws.nav.projects = vec![
            crate::store::Recent {
                path: ws.root.to_string_lossy().into_owned(),
                last_opened: 2.0,
            },
            crate::store::Recent {
                path: unmounted.clone(),
                last_opened: 1.0,
            },
        ];

        // BUG-209: Quick Open (`Kind::Files`) includes viewer files (.png and .pdf) alongside .tex.
        ws.open_palette(Kind::Files, &settings);
        let file_labels: Vec<String> = ws
            .overlays
            .palette
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(|i| i.label.clone())
            .collect();
        assert!(file_labels.contains(&"main.tex".to_owned()));
        assert!(file_labels.contains(&"diagram.png".to_owned()));
        assert!(file_labels.contains(&"chart.pdf".to_owned()));

        // Drive live 6-mode prefix switching via egui_kittest.
        let mut h = crate::testing::cpu_harness_state(
            [900.0, 600.0],
            crate::theme::LIGHT,
            |ui, (ws, backend, settings): &mut (Workspace, Backend, Settings)| {
                ws.palette_ui(ui.ctx(), &crate::theme::LIGHT, backend, settings);
            },
            (ws, backend, settings),
        );
        h.run_steps(2);
        assert_eq!(
            h.state().0.overlays.palette.as_ref().unwrap().kind,
            Kind::Files
        );

        // `>` switches to Commands.
        h.state_mut().0.overlays.palette.as_mut().unwrap().query = ">switch".into();
        h.run_steps(2);
        assert_eq!(
            h.state().0.overlays.palette.as_ref().unwrap().kind,
            Kind::Commands
        );
        assert!(h.query_by_label("Switch project…").is_some());

        // `@` switches to Headings.
        h.state_mut().0.overlays.palette.as_mut().unwrap().query = "@intro".into();
        h.run_steps(2);
        assert_eq!(
            h.state().0.overlays.palette.as_ref().unwrap().kind,
            Kind::Headings
        );
        assert!(h.query_by_label_contains("Introduction").is_some());

        // `#` switches to Symbols (synchronous labels + citations from lookups).
        h.state_mut().0.overlays.palette.as_mut().unwrap().query = "#".into();
        h.run_steps(2);
        assert_eq!(
            h.state().0.overlays.palette.as_ref().unwrap().kind,
            Kind::Symbols
        );
        assert!(h.query_by_label("eq:loss").is_some());
        assert!(h.query_by_label("knuth84").is_some());

        // `:` switches to GoToLine and jumps to line:col on Enter.
        h.state_mut().0.overlays.palette.as_mut().unwrap().query = ":4:6".into();
        h.run_steps(2);
        assert_eq!(
            h.state().0.overlays.palette.as_ref().unwrap().kind,
            Kind::GoToLine
        );
        assert!(h.query_by_label("Go to line 4, column 6").is_some());
        h.key_press(Key::Enter);
        h.run_steps(2);
        assert!(h.state().0.overlays.palette.is_none());
        let ed = &h.state().0.tabs.editors["main.tex"];
        let head = ed.doc.selection.main().head;
        let line = ed.doc.line_of(head);
        assert_eq!(line + 1, 4);
        assert_eq!(head - ed.doc.line_start(line), 5); // 0-based col 5 == 1-based col 6

        // `~` switches to Projects (purely in-memory, excluding current project) and sets pending_switch_project.
        let s = h.state().2.clone();
        h.state_mut().0.open_palette(Kind::Files, &s);
        h.run_steps(2);
        h.state_mut().0.overlays.palette.as_mut().unwrap().query = "~other".into();
        h.run_steps(2);
        assert_eq!(
            h.state().0.overlays.palette.as_ref().unwrap().kind,
            Kind::Projects
        );
        assert!(h.query_by_label("other-thesis").is_some());
        assert!(h.query_by_label("paper").is_none());
        h.key_press(Key::Enter);
        h.run_steps(2);
        assert_eq!(h.state().0.nav.pending_switch_project, Some(unmounted));

        // Selection-scoped `Kind::Environments` does NOT switch modes when typing `>` / `~`.
        let s = h.state().2.clone();
        h.state_mut().0.open_palette(Kind::Environments, &s);
        h.state_mut().0.overlays.palette.as_mut().unwrap().query = ">".into();
        h.run_steps(2);
        assert_eq!(
            h.state().0.overlays.palette.as_ref().unwrap().kind,
            Kind::Environments
        );
    }

    /// A workspace over an empty project, for the palette tests that need no files.
    fn bare_workspace(tmp: &std::path::Path) -> (Workspace, Backend, egui::Context) {
        let proj = tmp.join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let dirs = crate::store::Dirs {
            config: tmp.join("config"),
            data: tmp.join("data"),
            cache: tmp.join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        (ws, backend, ctx)
    }

    #[test]
    fn share_for_review_is_a_palette_command() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut ws, backend, ctx) = bare_workspace(tmp.path());
        let mut settings = Settings::default();

        ws.open_palette(Kind::Commands, &settings);
        let pal = ws.overlays.palette.as_ref().unwrap();
        assert!(
            pal.items
                .iter()
                .any(|i| i.cmd == Cmd::Command("share-review") && i.label == "Share for review"),
            "the command is listed under its name"
        );
        assert_eq!(label("share-review", false), "Share for review");

        // Sharing is off until Preferences turn it on: the command shows where.
        assert!(!settings.share_enabled);
        let action = ws.run_command(&ctx, "share-review", &backend, &mut settings);
        let Some(Action::PreferencesAt(i)) = action else {
            panic!("expected Preferences at the setting, got {action:?}");
        };
        assert_eq!(
            crate::screens::prefs_search::INDEX[i].title,
            "Share for review"
        );
        assert!(ws.share.create.is_none());

        // Switched on: it opens the create dialog like the Share button does.
        settings.share_enabled = true;
        let action = ws.run_command(&ctx, "share-review", &backend, &mut settings);
        assert_eq!(action, None);
        assert!(ws.share.create.is_some());
    }

    #[test]
    fn every_preference_is_searchable_in_the_command_palette() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut ws, _backend, _ctx) = bare_workspace(tmp.path());
        let settings = Settings::default();

        ws.open_palette(Kind::Commands, &settings);
        let pal = ws.overlays.palette.as_mut().unwrap();
        let prefs: Vec<&Item> = pal
            .items
            .iter()
            .filter(|i| matches!(i.cmd, Cmd::Pref(_)))
            .collect();
        assert_eq!(prefs.len(), crate::screens::prefs_search::INDEX.len());
        assert!(prefs.iter().all(|i| i.label.starts_with("Preferences: ")));
        assert!(prefs.iter().all(|i| !i.detail.is_empty()), "section shown");

        // By title, and by a word that is only in its keywords.
        for (query, title) in [
            ("dark pdf", "Dark PDF pages"),
            ("telemetry", "Crash reports"),
            ("save delay", "Save delay"),
        ] {
            pal.query = format!(">{query}");
            let hit = pal.results().into_iter().find_map(|i| match i.cmd {
                Cmd::Pref(n) => Some(crate::screens::prefs_search::INDEX[n].title),
                _ => None,
            });
            assert_eq!(hit, Some(title), "{query}");
        }
    }

    #[test]
    fn picking_a_preference_opens_preferences_at_its_section() {
        let tmp = crate::testing::tempdir().unwrap();
        let (mut ws, backend, ctx) = bare_workspace(tmp.path());
        let mut settings = Settings::default();
        let i = crate::screens::prefs_search::index_of("Beta updates").unwrap();

        ws.open_palette(Kind::Commands, &settings);
        ws.overlays.palette.as_mut().unwrap().query = ">beta updates".into();
        let mut h =
            crate::testing::cpu_harness_state(
                [900.0, 600.0],
                crate::theme::LIGHT,
                |ui,
                 (ws, backend, settings, out): &mut (
                    Workspace,
                    Backend,
                    Settings,
                    Option<Action>,
                )| {
                    let p = crate::theme::LIGHT;
                    if let Some(a) = ws.palette_ui(ui.ctx(), &p, backend, settings) {
                        *out = Some(a);
                    }
                },
                (ws, backend, std::mem::take(&mut settings), None),
            );
        h.run_steps(2);
        h.key_press(Key::Enter);
        h.run_steps(2);
        let _ = ctx;
        let picked = h.state().3.as_ref();
        // The best match for the query is the preference or the command that names it.
        assert!(
            matches!(picked, Some(Action::PreferencesAt(n)) if *n == i),
            "{picked:?}"
        );
    }
}
