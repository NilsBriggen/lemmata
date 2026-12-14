//! The editor widget: what CodeMirror's EditorView drew for Editor.svelte. Lines wrap with a
//! hanging indent and show indent guides (editor/indentGuides.ts), the gutter has line numbers and
//! the lint and fold columns, and the colours are Editor.svelte's theme.
//!
//! `show` and the per-frame helpers live in `show`, line layout and geometry in `layout`, the
//! event/key handling in `input`, painting helpers in `paint`, hover/tooltips in `hover` and the
//! caches that follow document edits in `support`. The scroll area's closure in `show` calls one
//! module per pass over a shared `Frame`: `viewport_grammar`, `lines` (layout and paint of each
//! line), `tooltips` (problem and hover cards), `overlays` (maths preview, cursors) and `pointer`.

use super::buffer::{Doc, Range, Selection};
use super::commands::{self as cmd, Indent};
use super::complete::{self, Apply, Lookups};
use super::envs;
use super::fold::{self, Folds};
use super::highlight::{Highlighter, Token};
use super::popup::{self, Completion};
use super::search::{self, Search};
use crate::shortcuts;
use crate::theme::{self, Palette};
use eframe::egui::{
    self, Color32, Event, FontId, Galley, Key, Modifiers, Pos2, Rect, Sense, Stroke, TextFormat,
    Ui, Vec2, epaint::text::cursor::CCursor, pos2, text::LayoutJob, vec2,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

mod completion;
mod conflict_bars;
mod frame;
mod grammar_tip;
mod hover;
mod input;
mod keyboard;
mod layout;
mod lines;
mod overlays;
mod paint;
mod pointer;
mod show;
mod spell_menu;
mod support;
mod tooltips;
mod viewport_grammar;

#[cfg(test)]
mod tests;

use self::layout::*;
use self::support::*;

pub use self::input::after_command;
pub use self::show::show;

// Allocation counters for the tests that watch idle cost.
#[cfg(test)]
thread_local! {
    static ACCESSKIT_TEXT_CONVERSIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ACCESSKIT_LENGTH_CONSTRUCTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SPELL_LINE_LEXES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How the editor looks and behaves, from the settings.
#[derive(Clone, PartialEq)]
pub struct Style {
    pub font: FontId,
    /// Pixels per line: font size × the line-height setting.
    pub line_height: f32,
    pub indent: Indent,
    pub wrap: bool,
    pub auto_close: bool,
    /// Opt-in: Enter on a `\item` / `\bibitem` line inside a list inserts the next `\item` (`ED-7`).
    pub auto_item: bool,
    /// Sections, environments and comment blocks can fold.
    pub folding: bool,
    /// Renaming `\begin{x}` renames its `\end{x}`; Enter closes an open environment.
    pub env_sync: bool,
    /// The completion list opens while typing.
    pub autocomplete: bool,
    /// The maths under the cursor is previewed above it.
    pub math_preview: bool,
    /// Focus mode: the text in a centred column at most 88 characters wide.
    pub focus: bool,
    pub line_numbers: bool,
}

/// A problem from the last build, shown in the text and the lint gutter.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub from: usize,
    pub to: usize,
    pub severity: Severity,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

/// A review comment highlight on this document (`BUG-036`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentMark {
    pub id: String,
    pub from: usize,
    pub to: usize,
    pub active: bool,
}

/// 1-based line, optional 0-based char column range, severity, and message.
pub type ProblemItem = (usize, Option<(usize, usize)>, Severity, String);

/// What happened in the editor this frame, for the app.
#[derive(Default, Debug)]
pub struct Output {
    /// The text changed.
    pub changed: bool,
    /// The main cursor is on another line now (1-based).
    pub cursor_line: Option<usize>,
    /// The main cursor's column changed (1-based char column).
    pub cursor_col: Option<usize>,
    /// The selection changed; its text ("" when empty).
    pub selection: Option<String>,
    /// Mod-j: show this line (1-based) and column in the PDF.
    pub sync: Option<(usize, usize)>,
    /// Mod-Shift-e: ask which environment to wrap the selection in.
    pub wrap_environment: bool,
    /// A completion inserted something that needs this package.
    pub needs_package: Option<String>,
    /// Files dropped from the computer, and where in the text.
    pub dropped_files: Option<(Vec<String>, usize)>,
    /// A dropped file was skipped because its name isn't UTF-8.
    pub drop_error: Option<String>,
    /// A screenshot was pasted, to save in the project and insert as a figure.
    pub pasted_image: Option<std::sync::Arc<egui::ColorImage>>,
    /// Pasted cells became a table: where, the table, and the text as it was pasted.
    pub pasted_table: Option<(usize, String, String)>,
    /// Ask texlab for commands at this cursor, the name starting at `from`.
    pub server_complete: Option<(usize, usize)>,
    /// Ask texlab what is at this line and column (0-based chars).
    pub server_hover: Option<(usize, usize)>,
    /// F12 / Shift-F12 at the cursor: (line, column), and whether it's references.
    pub server_goto: Option<(usize, usize, bool)>,
    /// Ask texlab for quick fixes on this hovered problem (0-based line, start_col, end_col).
    pub server_code_actions: Option<(usize, usize, usize)>,
    /// User clicked a texlab quick fix button.
    pub apply_code_action: Option<crate::lsp::CodeAction>,
    /// "Add to personal dictionary" (`personal.dic`) on a misspelled word (`WR-8`).
    pub add_word: Option<String>,
    /// "Add to project dictionary" (`lemmata.toml`) on a misspelled word (`WR-8`).
    pub add_project_word: Option<String>,
    /// Paragraph texts to send to LanguageTool.
    pub grammar_check: Vec<String>,
    /// "Ignore this rule" on a grammar finding.
    pub ignore_rule: Option<String>,
    /// Commented text was clicked: the thread's id.
    pub comment_click: Option<String>,
    /// A search button on a hover card for a name the project doesn't define.
    pub hover_search: Option<super::hover::Search>,
    /// A clickable header link in a hover card (`WF-1`).
    pub hover_action: Option<super::hover::HoverAction>,
    /// F8 / Shift-F8: next or previous problem.
    pub next_problem: Option<i8>,
    /// True when `Escape` dismissed an editor popup (completion, find, hover, snippet, spell/grammar)
    /// this frame so outer panels (like References) wait for the next `Escape`.
    pub consumed_escape: bool,
}

struct Drag {
    /// The press position in the document.
    origin: usize,
    /// Rectangular (Alt) selection: the press's line and x on screen.
    rect: Option<(usize, f32)>,
    unit: DragUnit,
    /// The ranges there were before a Ctrl-click added one.
    keep: Vec<Range>,
}

#[derive(Clone, Copy, PartialEq)]
enum DragUnit {
    Char,
    Word,
    Line,
}

type SpellLineCacheEntry = (
    u64,
    u64,
    lemmata_project::prose::State,
    Vec<(usize, usize, String)>,
);
type GrammarWindowKey = (u64, usize, usize);

/// Source of [`Editor::id`]: editors are created on the UI thread, but a relaxed counter keeps
/// the identity unique even from tests running in parallel.
static NEXT_EDITOR_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// One open file: its text, history and how it is shown.
pub struct Editor {
    /// The file, relative to the project; matches texlab's answers to this editor.
    pub path: String,
    /// Unique per editor instance (never reused): `Doc::version` restarts at 0 for every new
    /// editor, so caches keyed by path and version must also key on this.
    pub id: u64,
    pub doc: Doc,
    /// TeX files get highlighting, environment indentation and the formatting keys.
    pub tex: bool,
    hl: Highlighter,
    hl_version: u64,
    /// Document line count when `hl` and `prose` were last patched (`ED-10`, `WR-9`).
    last_line_count: usize,
    /// Accumulated `(from, tail)` edit span waiting for `update_heights`.
    pending_height_edit: Option<(usize, usize)>,
    heights: Vec<f32>,
    heights_key: (u64, u32, u32, bool, u32),
    /// Cached cumulative line tops (`PAD_TOP` + sum of preceding heights), shared via `Arc` (`BUG-107`).
    tops: Arc<Vec<f32>>,
    tops_end: f32,
    tops_dirty: bool,
    /// Cross-frame cache of laid-out visible lines (`Arc<Galley>`), validated per line by its
    /// text and tokens so an edit keeps every unchanged line (`E-01`) and evicted outside the
    /// viewport (`E-16`); cleared only on a style/atlas change.
    line_layouts: HashMap<usize, LineLayoutEntry>,
    line_layouts_key: (u32, u32, bool, u32, bool),
    /// The font atlas's options and fill ratio when `line_layouts` were made: either changing
    /// (fill only grows until a wipe) means epaint started a new atlas.
    atlas: Option<(egui::epaint::text::TextOptions, f32)>,
    /// Memoized `cmd::matching_bracket` for `(doc.version, main.head)`.
    bracket_cache: (u64, usize, Option<(usize, usize)>),
    /// Memoized `writing::math::preview_math_at` for `(doc.version, main.from(), main.to())` (`WR-3`).
    math_cache: (u64, usize, usize, Option<crate::writing::math::Span>),
    /// Heights by line text, so an edit lays out only the lines it changed.
    height_cache: HashMap<u64, f32>,
    /// Insertion order of `height_cache`, for evicting it in a bounded FIFO (`E-17`).
    height_order: std::collections::VecDeque<u64>,
    /// Measured heights for lines corrected during rendering of long (`>1500`-line) files,
    /// keyed by line index -> (char length, height), so re-measures keep them without O(n) layout.
    measured_heights: HashMap<usize, (usize, f32)>,
    cache_key: (u32, u32, bool, u32),
    /// The x a run of Up/Down presses aims for.
    goal_x: Option<f32>,
    /// Scroll so the main cursor shows (after typing, a jump, a search).
    pub reveal: bool,
    /// Whole lines this editor last copied without a selection: pasting exactly them goes in
    /// above the cursor's line, not into it (as in CodeMirror).
    linewise_clip: Option<String>,
    /// Take the keyboard focus on the next frame (after a dialog that inserted text closes).
    pub refocus: bool,
    /// A shortcut's command picked in the palette, run as its keys would once the editor has
    /// the keyboard.
    pub queued: Option<&'static str>,
    /// Scroll so this line (0-based) is in the middle (go to line, a jump from the PDF).
    pub center_line: Option<usize>,
    last_activity: f64,
    drag: Option<Drag>,
    preedit: Option<String>,
    pub search: Option<Search>,
    reported_version: u64,
    accesskit_snapshot: Option<(u64, String, Vec<u8>)>,
    last_cursor_line: usize,
    last_cursor_col: usize,
    last_selection: Selection,
    /// Where the view is scrolled.
    pub scroll_y: f32,
    /// Sideways, when lines don't wrap.
    scroll_x: f32,
    /// The widest line in columns, kept per line so an edit only re-measures its lines (`E-10`).
    widest_cols: usize,
    /// Columns per line, and how many lines have each width (a multiset whose max is `widest_cols`).
    line_cols: Vec<usize>,
    col_counts: BTreeMap<usize, usize>,
    widest_tab: u32,
    /// The document version `line_cols` was last patched for.
    widths_version: u64,
    pub folds: Folds,
    /// Bumped when folds change, so heights are measured again.
    folds_gen: u64,
    heights_folds: u64,
    /// Hidden-line mask shared via `Arc` (`BUG-107`).
    hidden: Arc<Vec<bool>>,
    /// Which lines can fold, per document version.
    foldable: (u64, HashMap<usize, bool>),
    /// A snippet whose fields Tab steps through.
    pub snippet: Option<super::snippet::Active>,
    pub completion: Option<Completion>,
    /// Typing (false) or Ctrl-Space (true) asked for completion this frame.
    complete_wanted: Option<bool>,
    /// `\begin`/`\end` spans without a partner, and when they were last computed.
    unmatched: (u64, Vec<(usize, usize)>),
    pub problems: Vec<Problem>,
    /// Which build's problems these are.
    pub problems_gen: u64,
    /// The last maths preview that rendered, keyed strictly by `(span.from, span.display)` (`WR-3`).
    last_math: Option<(usize, bool, usize, crate::writing::render::Math)>,
    /// The maths block (its `from`) whose preview is on screen, for Escape to hide it.
    math_shown: Option<usize>,
    /// The block Escape hid the preview of, until the caret leaves it.
    math_hidden: Option<usize>,
    /// Incremental multi-edit-safe prose scanner start states (`WR-9`).
    prose: super::state_cache::LineStateCache<lemmata_project::prose::State>,
    /// Bounded 512-line cache of misspelled spans `(col_from, col_to, normalized_word)` keyed by
    /// `(doc_version, line_hash, start_state)` (`WR-9`, `BUG-041`).
    spell_line_cache: HashMap<usize, SpellLineCacheEntry>,
    /// `(spell_generation, shell_words_version)` for clearing `spell_line_cache` on dictionary changes.
    spell_cache_key: (u64, u64),
    /// The suggestions / quick-fix menu of a misspelled word (or right-click context menu).
    spell_menu: Option<SpellMenu>,
    /// The grammar tooltip / keyboard quick-fix popover on screen.
    grammar_tip: Option<GrammarTip>,
    /// Viewport-scoped paragraphs for grammar checking, keyed by `(doc_version, win_first, win_last)` (`WR-9`, `BUG-114`).
    grammar_paras: (GrammarWindowKey, Vec<crate::writing::grammar::Paragraph>),
    grammar_due: f64,
    /// Last LanguageTool `(url, lang)` target observed by this editor, so language/URL changes
    /// immediately re-queue viewport paragraphs without requiring an edit or scroll.
    grammar_target: Option<(String, String)>,
    /// The first visible line when paragraphs were last sent, so scrolling far sends new ones.
    grammar_window: usize,
    /// Grammar findings in the source, keyed by `((doc_version, win_first, win_last), findings_gen)`.
    grammar_marks: ((GrammarWindowKey, u64), Vec<GrammarMark>),
    /// A completion asked of texlab: `(from, head, prefix, explicit, doc_version)`. Its answer
    /// opens the list even when nothing local matched and seeds the prefix-reusable `ServerCache` (`ED-4`).
    awaiting_server: Option<(usize, usize, String, bool, u64)>,
    /// Word-span LSP hover cache (`ED-13`, `BUG-115`).
    lsp_hover_cache: Option<super::hover::LspHoverEntry>,
    /// In-flight/asked LSP hover span `(doc_version, line, col_from, col_to)` (`BUG-115`).
    awaiting_hover: Option<(u64, usize, usize, usize)>,
    /// In-flight/asked LSP code-actions line `(doc_version, line)` (`BUG-115`).
    awaiting_code_actions: Option<(u64, usize)>,
    /// Review comments on this file (`BUG-036`).
    pub comments: Vec<CommentMark>,
    /// What the comment ranges were computed for (comments generation, document version).
    pub comments_key: (u64, u64),
    /// The hover card on screen: its line, what it shows, and where the card was drawn.
    pub(crate) hover: Option<(usize, super::hover::Target, Rect)>,
    /// Active Git operation (`"merge"` / `"rebase"` / `None`) for conflict button labels (`OV-4`).
    pub conflict_operation: Option<String>,
    /// Cached Git conflict scan result keyed by `doc.version` (`OV-4`).
    conflicts: (u64, crate::panels::conflicts::ScanResult),
    /// 0-based line indices touched by unreviewed AI edits (empty when no AI edits are pending).
    pub ai_diff_lines: std::collections::HashSet<usize>,
    /// True when the last conflict scan saw any marker line (`<<<<<<<`/`|||||||`/`=======`/`>>>>>>>`),
    /// allowing `sync_line_caches` to skip whole-file rescans in O(1) on marker-free edits.
    conflicts_has_marker: bool,
    /// Conflict start lines baked into `tops` so `tops_dirty` triggers when conflict lines change.
    tops_conflict_lines: Vec<usize>,
    /// Drained `Doc::journal` entries preserved for `Workspace::nav_history` offset mapping (`WF-2`).
    pub nav_journal: Vec<super::buffer::ChangeSet>,
}

impl Editor {
    /// The text now in the editor came from the disk, not from the user: it isn't reported as
    /// an edit (which would mark the file unsaved and write it back).
    pub fn mark_reported(&mut self) {
        self.reported_version = self.doc.version;
    }

    pub fn new(text: &str, tex: bool) -> Self {
        let doc = Doc::new(text);
        let line_count = doc.line_count();
        Self {
            path: String::new(),
            id: NEXT_EDITOR_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            doc,
            tex,
            hl: Highlighter::default(),
            hl_version: u64::MAX,
            last_line_count: line_count,
            pending_height_edit: None,
            heights: Vec::new(),
            heights_key: (u64::MAX, 0, 0, false, 0),
            tops: Arc::new(Vec::new()),
            tops_end: PAD_TOP,
            tops_dirty: true,
            line_layouts: HashMap::new(),
            line_layouts_key: (0, 0, false, 0, false),
            atlas: None,
            bracket_cache: (u64::MAX, usize::MAX, None),
            math_cache: (u64::MAX, usize::MAX, usize::MAX, None),
            height_cache: HashMap::new(),
            height_order: std::collections::VecDeque::new(),
            measured_heights: HashMap::new(),
            cache_key: (0, 0, false, 0),
            goal_x: None,
            reveal: false,
            linewise_clip: None,
            refocus: false,
            queued: None,
            center_line: None,
            last_activity: 0.0,
            drag: None,
            preedit: None,
            search: None,
            reported_version: 0,
            accesskit_snapshot: None,
            last_cursor_line: 1,
            last_cursor_col: 1,
            last_selection: Selection::cursor(0),
            scroll_y: 0.0,
            scroll_x: 0.0,
            widest_cols: 0,
            line_cols: Vec::new(),
            col_counts: BTreeMap::new(),
            widest_tab: 0,
            widths_version: u64::MAX,
            folds: Folds::default(),
            folds_gen: 0,
            heights_folds: u64::MAX,
            hidden: Arc::new(Vec::new()),
            foldable: (u64::MAX, HashMap::new()),
            snippet: None,
            completion: None,
            complete_wanted: None,
            unmatched: (u64::MAX, Vec::new()),
            problems: Vec::new(),
            problems_gen: u64::MAX,
            last_math: None,
            math_shown: None,
            math_hidden: None,
            hover: None,
            comments: Vec::new(),
            comments_key: (u64::MAX, u64::MAX),
            awaiting_server: None,
            lsp_hover_cache: None,
            awaiting_hover: None,
            awaiting_code_actions: None,
            prose: super::state_cache::LineStateCache::new(),
            spell_line_cache: HashMap::new(),
            spell_cache_key: (u64::MAX, u64::MAX),
            spell_menu: None,
            grammar_tip: None,
            grammar_paras: ((u64::MAX, 0, 0), Vec::new()),
            grammar_due: 0.0,
            grammar_target: None,
            grammar_window: 0,
            grammar_marks: (((u64::MAX, 0, 0), u64::MAX), Vec::new()),
            conflict_operation: None,
            conflicts: (u64::MAX, Default::default()),
            ai_diff_lines: std::collections::HashSet::new(),
            conflicts_has_marker: false,
            tops_conflict_lines: Vec::new(),
            nav_journal: Vec::new(),
        }
    }

    fn ensure_conflicts(&mut self) {
        sync_line_caches(self);
        if self.conflicts.0 == self.doc.version {
            return;
        }
        // Fast chunk-level pre-check avoiding per-line B-tree rope slicing on large files.
        let any_marker = rope_has_conflict_marker(&self.doc.rope);
        let scan = if any_marker {
            crate::panels::conflicts::scan(&self.doc.text())
        } else {
            crate::panels::conflicts::ScanResult::default()
        };
        self.conflicts_has_marker = any_marker;
        self.conflicts = (self.doc.version, scan);
    }

    /// Number of well-formed Git conflict blocks in this buffer (rescanned lazily on `doc.version`, `OV-4`).
    pub fn conflict_count(&mut self) -> usize {
        self.ensure_conflicts();
        self.conflicts.1.blocks.len()
    }

    /// Whether this buffer contains unbalanced or malformed Git conflict markers (`OV-4`).
    pub fn has_unbalanced_conflicts(&mut self) -> bool {
        self.ensure_conflicts();
        self.conflicts.1.unbalanced
    }

    /// 1-based line number of the first conflict block, if any (`OV-4`).
    pub fn first_conflict_line(&mut self) -> Option<usize> {
        self.ensure_conflicts();
        self.conflicts.1.blocks.first().map(|b| b.start_line + 1)
    }

    /// The main cursor's line, 1-based.
    pub fn cursor_line(&self) -> usize {
        self.doc.line_of(self.doc.selection.main().head) + 1
    }

    /// The main cursor's column on its line, 1-based chars.
    pub fn cursor_col(&self) -> usize {
        let head = self.doc.selection.main().head;
        let n = self.doc.line_of(head);
        head.saturating_sub(self.doc.line_start(n)) + 1
    }

    /// Puts the cursor at `col` (0-based chars) on `line` (1-based) and scrolls it to the middle.
    pub fn goto_line_col(&mut self, line: usize, col: usize) {
        let n = line.clamp(1, self.doc.line_count()) - 1;
        let len = self.doc.line_len(n);
        self.doc.selection = Selection::cursor(self.doc.line_start(n) + col.min(len));
        self.center_line = Some(n);
    }

    /// Puts the cursor at the start of `line` (1-based) and scrolls it to the middle.
    pub fn goto_line(&mut self, line: usize) {
        self.goto_line_col(line, 0);
    }

    /// Inserts a template at the selection (a toolbar button, a dialog), as a snippet.
    pub fn insert_template(&mut self, template: &str, indent: Indent) {
        self.end_snippet();
        flush_journal(self);
        let (fields, exit) = cmd::insert_template(&mut self.doc, template, indent);
        flush_journal(self);
        self.snippet = super::snippet::Active::start(fields, exit);
        after_command(self);
    }

    /// A figure or table from a dialog, on its own lines, as it is: the cursor goes after it.
    pub fn insert_literal_block(&mut self, text: &str, indent: Indent) {
        cmd::insert_block(&mut self.doc, text, indent, false);
        after_command(self);
        self.refocus = true;
    }

    /// Replaces `from..to` (chars) with `text`, the cursor after it.
    pub fn replace_range(&mut self, from: usize, to: usize, text: &str) {
        let end = from + text.chars().count();
        self.doc.apply(
            super::buffer::ChangeSet::new(vec![super::buffer::Change {
                from,
                to,
                insert: text.into(),
            }]),
            super::buffer::Selection::cursor(end),
            super::buffer::EditKind::Other,
        );
        after_command(self);
    }

    /// Reindent lines: the selection, or the whole file.
    pub fn reindent_lines(&mut self, indent: Indent) {
        cmd::reindent_lines(&mut self.doc, indent);
        after_command(self);
        self.refocus = true;
    }

    /// The citation picker's keys, at the cursor.
    pub fn insert_citation(&mut self, keys: &[String]) {
        cmd::insert_citation(&mut self.doc, keys);
        after_command(self);
        self.refocus = true;
    }

    /// Exact prefix sent to texlab for a pending completion at `(from, head)` (`ED-4`).
    /// Requires the document version to still match so stale/out-of-order replies never poison `ServerCache`.
    pub(crate) fn server_prefix_for(&self, from: usize, head: usize) -> Option<String> {
        self.awaiting_server
            .as_ref()
            .filter(|(f, h, _, _, ver)| *f == from && *h == head && *ver == self.doc.version)
            .map(|(_, _, p, _, _)| p.clone())
    }

    /// Replaces `from..to` with a snippet (a completion).
    pub fn apply_snippet(&mut self, from: usize, to: usize, template: &str, indent: Indent) {
        self.end_snippet();
        flush_journal(self);
        let (fields, exit) = super::snippet::insert(&mut self.doc, from, to, template, indent);
        flush_journal(self);
        self.snippet = super::snippet::Active::start(fields, exit);
        self.reveal = true;
    }

    /// Replaces `from..to` with an LSP-syntax snippet from texlab (`ED-4`).
    pub fn apply_lsp_snippet(&mut self, from: usize, to: usize, template: &str, indent: Indent) {
        self.end_snippet();
        flush_journal(self);
        let (fields, exit) = super::snippet::insert_lsp(&mut self.doc, from, to, template, indent);
        flush_journal(self);
        self.snippet = super::snippet::Active::start(fields, exit);
        self.reveal = true;
    }

    /// Ends the snippet; extra cursors from linked fields go with it.
    fn end_snippet(&mut self) {
        if self.snippet.take().is_some() && self.doc.selection.ranges.len() > 1 {
            let m = self.doc.selection.main();
            self.doc.selection = Selection::single(m);
        }
    }

    /// Shows build and live LSP problems (1-based line, optional 0-based char column span).
    pub fn set_problems(&mut self, generation: u64, list: &[ProblemItem]) {
        self.problems_gen = generation;
        self.awaiting_code_actions = None;
        let lines = self.doc.line_count();
        self.problems = list
            .iter()
            .map(|(line, cols, severity, message)| {
                let n = line.clamp(&1, &lines) - 1;
                let line_start = self.doc.line_start(n);
                let line_len = self.doc.line_len(n);
                let (from, to) = match cols {
                    Some((a, b)) if *b > *a => (
                        line_start + (*a).min(line_len),
                        line_start + (*b).min(line_len),
                    ),
                    _ => (line_start, line_start + line_len),
                };
                Problem {
                    from,
                    to,
                    severity: *severity,
                    message: message.clone(),
                }
            })
            .collect();
    }

    /// Selects the next (or previous) of `ranges` after the cursor, wrapping around. False
    /// when there are none.
    fn jump_among(&mut self, mut ranges: Vec<(usize, usize)>, forward: bool) -> bool {
        if ranges.is_empty() {
            return false;
        }
        ranges.sort();
        let head = self.doc.selection.main().head;
        let pick = if forward {
            ranges.iter().find(|r| r.0 > head).or(ranges.first())
        } else {
            ranges.iter().rev().find(|r| r.1 < head).or(ranges.last())
        };
        if let Some(&(from, to)) = pick {
            self.doc.selection = Selection::single(Range::new(from, to));
            self.reveal = true;
        }
        true
    }

    /// F7 / Shift-F7: the next (or previous) TODO, FIXME, XXX comment or \todo note.
    fn next_todo(&mut self, forward: bool) -> bool {
        let lines: Vec<(usize, usize)> = lemmata_shell::tools::scan_text("", &self.doc.text())
            .into_iter()
            .map(|t| {
                let n = t.line - 1;
                (self.doc.line_start(n), self.doc.line_end(n))
            })
            .collect();
        self.jump_among(lines, forward)
    }

    /// F9 / Shift-F9: the next (or previous) open review comment (`BUG-036`).
    fn next_comment(&mut self, forward: bool) -> bool {
        let open = self.comments.iter().map(|c| (c.from, c.to)).collect();
        self.jump_among(open, forward)
    }

    /// Folds the block starting on line `n` (0-based), or unfolds it when it is folded.
    pub fn toggle_fold(&mut self, n: usize) {
        if !self.folds.unfold_line(&self.doc, n) {
            self.folds.fold(&self.doc, n);
            // A cursor inside goes to the fold's first line.
            if let Some((from, to)) = self.folds.starting(&self.doc, n) {
                let main = self.doc.selection.main();
                if main.head > from && main.head <= to {
                    self.doc.selection = Selection::cursor(from);
                }
            }
        }
        self.folds_gen += 1;
    }

    /// Folds these lines (1-based), as the session remembered them.
    pub fn set_folds(&mut self, lines: &[usize]) {
        for &l in lines {
            if l >= 1 && l <= self.doc.line_count() {
                self.folds.fold(&self.doc, l - 1);
            }
        }
        self.folds_gen += 1;
    }

    fn can_fold(&mut self, n: usize) -> bool {
        if self.foldable.0 != self.doc.version {
            self.foldable = (self.doc.version, HashMap::new());
        }
        if let Some(&cached) = self.foldable.1.get(&n) {
            return cached;
        }
        let doc = &self.doc;
        let hl = &mut self.hl;
        let tex = self.tex;
        let mut all_exact = true;
        let ans = fold::can_fold_fast(doc, n, |k| {
            if !tex {
                return false;
            }
            let (v, exact) = hl.is_verbatim_line_budgeted(doc, k);
            all_exact &= exact;
            v
        });
        if all_exact {
            self.foldable.1.insert(n, ans);
        }
        ans
    }

    /// The text of the main selection.
    pub fn selected_text(&self) -> String {
        let r = self.doc.selection.main();
        self.doc.slice(r.from(), r.to())
    }
}

/// The right-click / quick-fix menu: Cut, Copy, Paste (on right-click), and for a misspelled
/// word its suggestions, session ignore, and personal/project dictionary actions (`WR-8`, `WR-10`).
struct SpellMenu {
    /// Document version when this menu opened; closes automatically if `ed.doc.version` changes.
    doc_version: u64,
    /// Normalized word for dictionary lookup/ignore; empty when right-clicking non-misspelled text.
    word: String,
    /// Raw buffer text in `from..to` (may contain TeX accents like `\"Uber`), verified before replacing.
    raw: String,
    from: usize,
    to: usize,
    at: Pos2,
    /// Opened via `Alt+Enter` / macOS `Cmd+.`: omits Cut/Copy/Paste and accepts `↑`/`↓`/`Enter`/`1`–`6`/`I`.
    quick_fix: bool,
    selected: usize,
    /// Filled in by the pooled worker (`shell.spell_suggest_pooled`) or 32-entry LRU cache.
    suggestions: std::sync::Arc<std::sync::Mutex<Option<Vec<String>>>>,
}

/// A grammar finding where it is in the source.
#[derive(Clone)]
struct GrammarMark {
    from: usize,
    to: usize,
    /// The source is exactly the flagged text, so replacements apply.
    editable: bool,
    flagged: String,
    message: String,
    replacements: Vec<String>,
    rule: String,
}

/// Active grammar tooltip or keyboard quick-fix popover (`WR-10`).
#[derive(Clone)]
struct GrammarTip {
    /// Document version when this popover opened; closes automatically if `ed.doc.version` changes.
    doc_version: u64,
    mark: GrammarMark,
    at: Pos2,
    /// Opened via `Alt+Enter` / macOS `Cmd+.`: stays open regardless of pointer position and
    /// accepts `↑`/`↓`/`Enter`/`1`–`6`/`I`/`Esc`.
    keyboard: bool,
    selected: usize,
}

/// Applies queued document edits in `ed.doc.journal` to folds, active snippet fields,
/// unmatched delimiters, and problem spans, while preserving the drained `ChangeSet`s in
/// `ed.nav_journal` for `Workspace::nav_history` offset tracking (`WF-2`).
pub(crate) fn flush_journal(ed: &mut Editor) {
    const MAX_NAV_JOURNAL: usize = 512;
    /// Bytes of inserted text kept for navigation history (`E-17`); a paste-heavy session
    /// otherwise pins every pasted string forever.
    const MAX_NAV_BYTES: usize = 8 * 1024 * 1024;
    let journal = std::mem::take(&mut ed.doc.journal);
    if journal.is_empty() {
        return;
    }
    let excess = ed
        .nav_journal
        .len()
        .saturating_add(journal.len())
        .saturating_sub(MAX_NAV_JOURNAL);
    if excess > 0 {
        let drop_n = excess.min(ed.nav_journal.len());
        ed.nav_journal.drain(..drop_n);
    }
    ed.nav_journal.extend(journal.iter().cloned());
    let mut bytes: usize = ed.nav_journal.iter().map(|c| c.text_bytes()).sum();
    while bytes > MAX_NAV_BYTES && ed.nav_journal.len() > 1 {
        bytes -= ed.nav_journal.remove(0).text_bytes();
    }
    // Only folds that moved change which lines are hidden; without any, the heights are
    // patched after the edit instead of measured again.
    if !ed.folds.0.is_empty() && ed.folds.map(&journal, &ed.doc) {
        ed.folds_gen += 1;
    }
    if let Some(s) = &mut ed.snippet {
        s.map(&journal);
    }
    for u in &mut ed.unmatched.1 {
        *u = (
            super::buffer::Doc::map_through(&journal, u.0, -1),
            super::buffer::Doc::map_through(&journal, u.1, 1),
        );
    }
    for pr in &mut ed.problems {
        pr.from = super::buffer::Doc::map_through(&journal, pr.from, -1);
        pr.to = super::buffer::Doc::map_through(&journal, pr.to, 1).max(pr.from);
    }
    // Keep grammar marks aligned with edits during the 1.5s debounce and drop marks invalidated
    // by edits inside the flagged span.
    let doc_len = ed.doc.len();
    ed.grammar_marks.1.retain_mut(|g| {
        g.from = super::buffer::Doc::map_through(&journal, g.from, 1);
        g.to = super::buffer::Doc::map_through(&journal, g.to, -1);
        if g.from >= g.to || g.to > doc_len {
            return false;
        }
        !g.editable || ed.doc.slice(g.from, g.to) == g.flagged
    });
}
