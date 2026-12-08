//! The editor widget: what CodeMirror's EditorView drew for Editor.svelte. Lines wrap with a
//! hanging indent and show indent guides (editor/indentGuides.ts), the gutter has line numbers and
//! the lint and fold columns, and the colours are Editor.svelte's theme.

use super::buffer::{Doc, Range, Selection};
use super::commands::{self as cmd, Indent};
use super::complete::{self, Apply, Lookups};
use super::envs;
use super::fold::{self, Folds};
use super::highlight::{Highlighter, Token};
use super::popup::{self, Completion};
use super::search::{self, Search};
use crate::shortcuts;
use crate::theme::Palette;
use eframe::egui::{
    self, Color32, Event, FontId, Galley, Key, Modifiers, Pos2, Rect, Sense, Stroke, TextFormat,
    Ui, Vec2, epaint::text::cursor::CCursor, pos2, text::LayoutJob, vec2,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Marks bucketed by the lines they touch, so painting a line doesn't scan every mark (`E-24`).
/// Values are indices into the source list; spans too long to bucket are returned separately
/// and checked on every line.
fn bucket_spans(
    doc: &Doc,
    spans: impl Iterator<Item = (usize, usize)>,
) -> (HashMap<usize, Vec<usize>>, Vec<usize>) {
    let mut by_line: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut long = Vec::new();
    for (i, (from, to)) in spans.enumerate() {
        let a = doc.line_of(from.min(doc.len()));
        let b = doc.line_of(to.min(doc.len()));
        if b.saturating_sub(a) <= 64 {
            for n in a..=b {
                by_line.entry(n).or_default().push(i);
            }
        } else {
            long.push(i);
        }
    }
    (by_line, long)
}

/// The indices bucketed for line `n`, then the long spans.
fn marks_on<'a>(
    by_line: &'a HashMap<usize, Vec<usize>>,
    long: &'a [usize],
    n: usize,
) -> impl Iterator<Item = usize> + 'a {
    by_line
        .get(&n)
        .map_or(&[][..], |v| v)
        .iter()
        .chain(long)
        .copied()
}

#[cfg(test)]
thread_local! {
    static ACCESSKIT_TEXT_CONVERSIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ACCESSKIT_LENGTH_CONSTRUCTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SPELL_LINE_LEXES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `.cm-line` padding: 10 px left, 16 px right.
const PAD: f32 = 10.0;
const PAD_RIGHT: f32 = 16.0;
/// `.cm-content` padding: 12 px above the first line; 40 % of the height below the last.
const PAD_TOP: f32 = 12.0;
/// The lint gutter is 1.4em wide.
const LINT_EM: f32 = 1.4;
/// Height of the compact inline Git conflict action bar anchored above each `<<<<<<<` line (`OV-4`).
const CONFLICT_BAR_H: f32 = 24.0;
const MAC: bool = cfg!(target_os = "macos");
/// Entries kept in `Editor::height_cache` (`E-17`): roughly a megabyte of hashes and heights.
const HEIGHT_CACHE_MAX: usize = 16_384;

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

/// One open file: its text, history and how it is shown.
pub struct Editor {
    /// The file, relative to the project; matches texlab's answers to this editor.
    pub path: String,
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

/// Zero-allocation prose state step borrowing line `k` directly from `d.rope` (`WR-9`).
fn advance_prose_line(d: &Doc, k: usize, st: &mut lemmata_project::prose::State) {
    let slice = d.rope.line(k);
    match slice.as_str() {
        Some(s) => lemmata_project::prose::advance_state(s.trim_end_matches(['\n', '\r']), st),
        None => {
            let owned = slice.to_string();
            lemmata_project::prose::advance_state(owned.trim_end_matches(['\n', '\r']), st);
        }
    }
}

/// Returns `(misspelled_spans, has_pending)` on `line`, where each span is
/// `(col_from, col_to, normalized_word)` (`WR-7`, `WR-9`, `BUG-041`).
/// `has_pending` is `true` if any checkable word on the line is still awaiting an async verdict.
fn misspelled_on_line(
    line: &str,
    state: &mut lemmata_project::prose::State,
    spell: &mut crate::writing::spell::Spell,
) -> (Vec<(usize, usize, String)>, bool) {
    #[cfg(test)]
    SPELL_LINE_LEXES.with(|n| n.set(n.get() + 1));

    let spans = lemmata_project::prose::own_language_words_normalized(line, state);
    if spans.is_empty() {
        return (Vec::new(), false);
    }
    let mut out = Vec::new();
    let mut has_pending = false;
    let ascii = line.is_ascii();
    let (mut byte, mut ch) = (0usize, 0usize);
    let mut chars = line.char_indices();
    let mut to_char = |b: usize| -> usize {
        if ascii {
            return b;
        }
        while byte < b {
            match chars.next() {
                Some((_, c)) => {
                    byte += c.len_utf8();
                    ch += 1;
                }
                None => break,
            }
        }
        ch
    };
    for (a, b, word) in spans {
        let (is_bad, is_pending) = spell.check_word(word.as_ref());
        if is_pending {
            has_pending = true;
        }
        if is_bad {
            let from = to_char(a);
            let to = to_char(b);
            out.push((from, to, word.into_owned()));
        }
    }
    (out, has_pending)
}

fn line_starts_with_conflict_marker(doc: &Doc, line_idx: usize) -> bool {
    let line = doc.rope.line(line_idx);
    if line.len_bytes() < 7 {
        return false;
    }
    let mut buf = [0u8; 7];
    let mut filled = 0;
    for chunk in line.chunks() {
        let take = (7 - filled).min(chunk.len());
        buf[filled..filled + take].copy_from_slice(&chunk.as_bytes()[..take]);
        filled += take;
        if filled == 7 {
            break;
        }
    }
    matches!(&buf, b"<<<<<<<" | b"|||||||" | b"=======" | b">>>>>>>")
}

fn rope_has_conflict_marker(rope: &ropey::Rope) -> bool {
    let mut col = 0usize;
    let mut buf = [0u8; 7];
    for chunk in rope.chunks() {
        let bytes = chunk.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if col >= 7 {
                match bytes[i..].iter().position(|&b| b == b'\n') {
                    Some(rel) => {
                        i += rel + 1;
                        col = 0;
                    }
                    None => break,
                }
            } else {
                let b = bytes[i];
                i += 1;
                if b == b'\n' {
                    col = 0;
                } else {
                    buf[col] = b;
                    col += 1;
                    if col == 7 && matches!(&buf, b"<<<<<<<" | b"|||||||" | b"=======" | b">>>>>>>")
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Patches incremental highlighter (`ED-10`) and prose (`WR-9`) `LineStateCache`s from pending
/// `Doc` edits while preserving the accumulated `(from, tail)` span for `update_heights`.
fn sync_line_caches(ed: &mut Editor) {
    if ed.hl_version == ed.doc.version {
        return;
    }
    let prev_version = ed.hl_version;
    let edit = ed.doc.take_edit();
    let old_lines = ed.last_line_count;
    let new_lines = ed.doc.line_count();
    if let Some((from, tail)) = edit {
        ed.pending_height_edit = Some(match ed.pending_height_edit {
            Some((f, t)) => (f.min(from), t.min(tail)),
            None => (from, tail),
        });
    } else if ed.hl_version != u64::MAX {
        ed.pending_height_edit = None;
    }
    if ed.hl_version != u64::MAX {
        match edit {
            Some((from, tail)) if from.saturating_add(tail) <= old_lines.min(new_lines) => {
                ed.hl.patch(from, old_lines, new_lines, tail, &ed.doc);
                ed.prose.patch(from, old_lines, new_lines, tail, |k, st| {
                    advance_prose_line(&ed.doc, k, st);
                });
                // When the file had no conflict markers at `prev_version`, only the edited lines
                // could introduce one; skip the whole-file scan on normal typing.
                if !ed.conflicts_has_marker && ed.conflicts.0 == prev_version {
                    let end = new_lines.saturating_sub(tail);
                    if !(from..end).any(|k| line_starts_with_conflict_marker(&ed.doc, k)) {
                        ed.conflicts.0 = ed.doc.version;
                    }
                }
            }
            Some((from, _)) => {
                ed.hl.invalidate_from(from);
                ed.prose.invalidate_from(from);
            }
            None => {
                ed.hl.clear();
                ed.prose.clear();
            }
        }
    }
    ed.hl_version = ed.doc.version;
    ed.last_line_count = new_lines;
}

/// Applies a grammar quick-fix replacement for `g`, mapping every cursor/selection endpoint
/// through the `ChangeSet` delta so selections never drift when lengths differ (`BUG-038`).
fn apply_grammar_replacement(ed: &mut Editor, g: &GrammarMark, replacement: &str) -> bool {
    if !g.editable
        || g.from > g.to
        || g.to > ed.doc.len()
        || ed.doc.slice(g.from, g.to) != g.flagged
    {
        return false;
    }
    let cs = super::buffer::ChangeSet::new(vec![super::buffer::Change {
        from: g.from,
        to: g.to,
        insert: replacement.to_owned(),
    }]);
    let ranges = ed
        .doc
        .selection
        .ranges
        .iter()
        .map(|r| Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
        .collect();
    let sel = Selection::normalized(ranges, ed.doc.selection.main);
    ed.doc.apply(cs, sel, super::buffer::EditKind::Other);
    true
}

/// Applies a spell suggestion replacement for `from..to` when the raw slice still matches `raw`.
fn apply_spell_replacement(
    ed: &mut Editor,
    from: usize,
    to: usize,
    raw: &str,
    replacement: &str,
) -> bool {
    if from > to || to > ed.doc.len() || ed.doc.slice(from, to) != raw {
        return false;
    }
    ed.doc.apply(
        super::buffer::ChangeSet::new(vec![super::buffer::Change {
            from,
            to,
            insert: replacement.to_owned(),
        }]),
        Selection::cursor(from + replacement.chars().count()),
        super::buffer::EditKind::Other,
    );
    true
}

/// A laid-out line: the text after its leading whitespace in a galley that starts `hang` in.
#[derive(Clone)]
struct LineLayout {
    galley: Arc<Galley>,
    ws: Vec<char>,
    ws_width: f32,
    hang: f32,
    height: f32,
}

/// One cached laid-out line: what it was made from (line text and highlight tokens), the
/// document version it was made at, and the layout itself (`E-01`).
struct LineLayoutEntry {
    text: u64,
    tokens: u64,
    version: u64,
    layout: LineLayout,
}

/// A hash of a line's highlight tokens, so a cached layout survives an edit that left both the
/// line and its highlighting unchanged.
fn hash_tokens(tokens: &[(usize, usize, Token)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for &(a, b, t) in tokens {
        (a, b, t as u8).hash(&mut h);
    }
    h.finish()
}

fn hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Editor.svelte's HighlightStyle: colour, and italic for comments.
fn token_color(t: Token, p: &Palette) -> Option<(Color32, bool)> {
    Some(match t {
        Token::Tag | Token::Keyword => (p.accent, false),
        Token::Comment => (p.code_comment, true),
        Token::Atom => (p.atom, false),
        Token::Bracket => (p.muted, false),
        Token::Number => (p.ok, false),
        Token::Error => (p.error, false),
        Token::Builtin => return None,
    })
}

/// What laying out lines needs.
struct Lay<'a> {
    p: &'a Palette,
    style: &'a Style,
    /// One monospace column.
    cw: f32,
    /// Width for text, inside the line padding.
    text_w: f32,
}

impl Lay<'_> {
    fn layout(&self, ui: &Ui, text: &str, tokens: &[(usize, usize, Token)]) -> LineLayout {
        // Map char index -> UTF-8 byte offset once so LayoutJob::append slices `&str` directly
        // without allocating a temporary `String` per token span.
        let mut char_bytes: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
        let char_count = char_bytes.len();
        char_bytes.push(text.len());
        let ws_len = text
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let ws: Vec<char> = text[..ws_len].chars().collect();
        let ws_width =
            cmd::indent_columns(&text[..ws_len], self.style.indent.tab_size()) as f32 * self.cw;
        // Wrapped rows continue under the indentation; a very deep line keeps half the width.
        let hang = if self.style.wrap {
            ws_width.min((self.text_w / 2.0).max(0.0))
        } else {
            ws_width
        };
        let mut job = LayoutJob::default();
        job.wrap.max_width = if self.style.wrap {
            (self.text_w - hang).max(self.cw * 4.0)
        } else {
            f32::INFINITY
        };
        let base = TextFormat {
            font_id: self.style.font.clone(),
            color: self.p.ink,
            line_height: Some(self.style.line_height),
            ..Default::default()
        };
        let lead = ws_width - hang;
        let mut col = ws_len;
        let mut first = true;
        let mut push = |job: &mut LayoutJob, from: usize, to: usize, fmt: TextFormat| {
            let to = to.min(char_count);
            if from >= to {
                return;
            }
            let s = &text[char_bytes[from]..char_bytes[to]];
            job.append(s, if first { lead } else { 0.0 }, fmt);
            first = false;
        };
        for &(a, b, t) in tokens {
            let (a, b) = (a.max(col), b.max(ws_len));
            if a > col {
                push(&mut job, col, a, base.clone());
            }
            let mut fmt = base.clone();
            if let Some((c, italic)) = token_color(t, self.p) {
                fmt.color = c;
                fmt.italics = italic;
            }
            push(&mut job, a, b, fmt);
            col = col.max(b);
        }
        if col < char_count {
            push(&mut job, col, char_count, base.clone());
        }
        if first {
            job.append("", lead, base);
        }
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let height = galley.size().y.max(self.style.line_height);
        LineLayout {
            galley,
            ws,
            ws_width,
            hang,
            height,
        }
    }
}

/// Where column `col` of a line is drawn, relative to its top-left at the line padding, and its row.
fn col_pos(l: &LineLayout, col: usize, cw: f32, tab: usize) -> (Pos2, usize) {
    if col < l.ws.len() || (col == l.ws.len() && l.galley.is_empty()) {
        let w = cmd::indent_columns(&l.ws[..col.min(l.ws.len())].iter().collect::<String>(), tab)
            as f32
            * cw;
        return (pos2(w, 0.0), 0);
    }
    // At a soft-wrap boundary the caret belongs at the start of the next row.
    let mut c = CCursor::new(col - l.ws.len());
    c.prefer_next_row = true;
    let r = l.galley.pos_from_cursor(c);
    let row = l
        .galley
        .rows
        .iter()
        .position(|row| r.center().y < row.pos.y + row.row.size.y)
        .unwrap_or(l.galley.rows.len().saturating_sub(1));
    (pos2(l.hang + r.min.x, r.min.y), row)
}

/// One line's width in columns: tabs to their stops, wide (CJK, emoji) characters as two.
fn line_columns(l: ropey::RopeSlice<'_>, tab: usize) -> usize {
    l.chars()
        .filter(|c| *c != '\n' && *c != '\r')
        .fold(0, |col, c| match c {
            '\t' => (col / tab + 1) * tab,
            c if c >= '\u{1100}' => col + 2,
            _ => col + 1,
        })
}

/// Keeps `line_cols` (and so the widest line) in step with the document: a full walk only on a
/// first layout, a font/tab change or an unknown edit; otherwise just the edited lines (`E-10`).
fn update_widths(ed: &mut Editor, tab: usize, edit: Option<(usize, usize)>) {
    let n = ed.doc.line_count();
    let full = ed.line_cols.len() != n
        || ed.widest_tab != tab as u32
        || (ed.widths_version != ed.doc.version && edit.is_none());
    if full {
        ed.line_cols.clear();
        ed.col_counts.clear();
        for l in ed.doc.rope.lines() {
            let w = line_columns(l, tab);
            ed.line_cols.push(w);
            *ed.col_counts.entry(w).or_insert(0) += 1;
        }
        ed.widest_tab = tab as u32;
    } else if let Some((from, tail)) = edit
        && from + tail <= n
    {
        for i in from..n - tail {
            let w = line_columns(ed.doc.rope.line(i), tab);
            let old = std::mem::replace(&mut ed.line_cols[i], w);
            if old != w {
                let mut gone = false;
                if let Some(c) = ed.col_counts.get_mut(&old) {
                    *c -= 1;
                    gone = *c == 0;
                }
                if gone {
                    ed.col_counts.remove(&old);
                }
                *ed.col_counts.entry(w).or_insert(0) += 1;
            }
        }
    }
    ed.widths_version = ed.doc.version;
    ed.widest_cols = ed.col_counts.last_key_value().map_or(0, |(k, _)| *k);
}

/// The column nearest to a point relative to the line's top-left.
fn col_at(l: &LineLayout, at: Vec2, cw: f32, tab: usize) -> usize {
    let first_row_h = l.galley.rows.first().map_or(l.height, |r| r.row.size.y);
    if !l.ws.is_empty() && at.y < first_row_h && at.x < l.ws_width {
        let mut best = 0;
        for i in 0..=l.ws.len() {
            let w = cmd::indent_columns(&l.ws[..i].iter().collect::<String>(), tab) as f32 * cw;
            if w <= at.x + cw / 2.0 {
                best = i;
            }
        }
        return best;
    }
    let c = l.galley.cursor_from_pos(vec2(at.x - l.hang, at.y));
    let mut i = c.index.0;
    // Past a wrapped row's end: before the space it wrapped at, so the caret stays on that row.
    if !c.prefer_next_row && i > 0 && i < l.galley.end().index.0 {
        i -= 1;
    }
    l.ws.len() + i
}

/// Indentation columns of line `i` without heap allocation, or `None` if line `i` is blank (`BUG-118`).
fn line_indent_columns(d: &Doc, i: usize, tab: usize) -> Option<usize> {
    let mut cols = 0usize;
    let line = d.rope.line(i);
    for c in line.chars() {
        match c {
            ' ' => cols += 1,
            '\t' => cols += tab - cols % tab,
            '\n' | '\r' => return None,
            c if c.is_whitespace() => {
                if line.chars().all(char::is_whitespace) {
                    return None;
                }
                return Some(cols);
            }
            _ => return Some(cols),
        }
    }
    None
}

/// Indentation level of line `n`; a blank line takes the smaller level of the nearest text above
/// and below. Scans `d.rope` directly with zero `String` allocations (`BUG-118`).
fn indent_level(d: &Doc, n: usize, indent: Indent) -> usize {
    let tab = indent.tab_size();
    let unit = indent.width();
    if let Some(c) = line_indent_columns(d, n, tab) {
        return c / unit;
    }
    let near = |up: bool| {
        let mut i = n;
        for _ in 0..100 {
            if up {
                if i == 0 {
                    return 0;
                }
                i -= 1;
            } else {
                i += 1;
                if i >= d.line_count() {
                    return 0;
                }
            }
            if let Some(c) = line_indent_columns(d, i, tab) {
                return c / unit;
            }
        }
        0
    };
    near(true).min(near(false))
}

/// Calls `paint(x0, x1, y_top)` for each visual row covered by line columns `from_col..to_col` (`BUG-118`).
/// When `extend_last_row` is true, the final row runs all the way to `line_right`.
#[allow(clippy::too_many_arguments)]
fn for_each_row_segment(
    l: &LineLayout,
    from_col: usize,
    to_col: usize,
    base: Pos2,
    lh: f32,
    cw: f32,
    tab: usize,
    line_right: f32,
    extend_last_row: bool,
    mut paint: impl FnMut(f32, f32, f32),
) {
    let (pa, ra) = col_pos(l, from_col, cw, tab);
    let (pb, rb) = col_pos(l, to_col, cw, tab);
    for row in ra..=rb {
        let y = base.y + row as f32 * lh;
        let x0 = if row == ra {
            base.x + pa.x
        } else {
            base.x + l.hang
        };
        let x1 = if row == rb && !extend_last_row {
            base.x + pb.x
        } else {
            line_right
        };
        paint(x0, x1, y);
    }
}

/// The geometry the keyboard and mouse need: laid-out lines on screen, others on demand.
struct Geo<'a> {
    lay: &'a Lay<'a>,
    layouts: HashMap<usize, LineLayout>,
    tab: usize,
    /// Lines a fold hides; Up and Down step over them.
    hidden: &'a [bool],
}

impl Geo<'_> {
    fn line(&mut self, ui: &Ui, d: &Doc, n: usize) -> &LineLayout {
        let lay = self.lay;
        self.layouts
            .entry(n)
            .or_insert_with(|| lay.layout(ui, &d.line(n), &[]))
    }

    /// (row, x) of a position.
    fn place(&mut self, ui: &Ui, d: &Doc, pos: usize) -> (usize, usize, f32) {
        let n = d.line_of(pos);
        let col = pos - d.line_start(n);
        let (cw, tab) = (self.lay.cw, self.tab);
        let (pt, row) = col_pos(self.line(ui, d, n), col, cw, tab);
        (n, row, pt.x)
    }

    /// The position at x on a visual row of line n.
    fn at(&mut self, ui: &Ui, d: &Doc, n: usize, row: usize, x: f32) -> usize {
        let (cw, tab, lh) = (self.lay.cw, self.tab, self.lay.style.line_height);
        let col = col_at(
            self.line(ui, d, n),
            vec2(x, row as f32 * lh + lh / 2.0),
            cw,
            tab,
        );
        d.line_start(n) + col.min(d.line_len(n))
    }

    fn rows(&mut self, ui: &Ui, d: &Doc, n: usize) -> usize {
        self.line(ui, d, n).galley.rows.len().max(1)
    }

    /// One visual row up or down from `pos`, aiming for `goal_x`.
    fn vertical(
        &mut self,
        ui: &Ui,
        d: &Doc,
        pos: usize,
        down: bool,
        goal_x: Option<f32>,
    ) -> (usize, f32) {
        let (n, row, x) = self.place(ui, d, pos);
        let x = goal_x.unwrap_or(x);
        let shown = |k: usize| !self.hidden.get(k).copied().unwrap_or(false);
        let next = (n + 1..d.line_count()).find(|&k| shown(k));
        let prev = (0..n).rev().find(|&k| shown(k));
        let target = if down {
            if row + 1 < self.rows(ui, d, n) {
                Some((n, row + 1))
            } else {
                next.map(|k| (k, 0))
            }
        } else if row > 0 {
            Some((n, row - 1))
        } else if let Some(k) = prev {
            let r = self.rows(ui, d, k);
            Some((k, r - 1))
        } else {
            None
        };
        match target {
            Some((n, row)) => (self.at(ui, d, n, row, x), x),
            // Past the first or last line: to the document's start or end.
            None => (if down { d.len() } else { 0 }, x),
        }
    }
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

/// `label` names the editor for screen readers ("Text of main.tex").
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    p: &Palette,
    ed: &mut Editor,
    style: &Style,
    id: egui::Id,
    label: &str,
    look: &Lookups,
    checks: &mut crate::writing::Checks,
) -> Output {
    let mut out = Output::default();
    checks.spell.poll();
    flush_journal(ed);
    if ed
        .spell_menu
        .as_ref()
        .is_some_and(|m| m.doc_version != ed.doc.version)
    {
        ed.spell_menu = None;
    }
    if ed
        .grammar_tip
        .as_ref()
        .is_some_and(|t| t.doc_version != ed.doc.version)
    {
        ed.grammar_tip = None;
    }
    ed.hl.begin_frame();
    ed.prose.begin_frame();
    let esc_pressed = ui.input(|i| i.key_pressed(Key::Escape));
    let had_spell = ed.spell_menu.is_some();
    let had_grammar = ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard);
    let had_search = ed.search.is_some();
    let had_completion = ed.completion.is_some();
    let had_hover = ed.hover.is_some();
    let had_snippet = ed.snippet.is_some();
    // Dismiss an open SpellMenu or keyboard GrammarTip on Escape BEFORE `search::panel` runs so
    // pressing Escape to close a quick-fix or right-click menu never also closes Find (`WR-10`).
    if ui.memory(|m| m.has_focus(id))
        && (ed.spell_menu.is_some() || ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard))
    {
        let mut consumed_esc = false;
        ui.ctx().input_mut(|i| {
            i.events.retain(|e| match e {
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                } if !consumed_esc => {
                    consumed_esc = true;
                    false
                }
                _ => true,
            });
        });
        if consumed_esc {
            if ed.spell_menu.is_some() {
                ed.spell_menu = None;
            } else {
                ed.grammar_tip = None;
            }
        }
    }
    let mut area = ui.available_rect_before_wrap();
    ui.painter().rect_filled(area, 0, p.code_bg);
    ui.allocate_rect(area, Sense::hover());

    // In-file search sits under the text, like CodeMirror's default panel.
    if ed.search.is_some() {
        let h = search::panel(ui, p, ed, area, id);
        area.max.y -= h;
    }

    let cw = ui.fonts_mut(|f| f.glyph_width(&style.font, '0'));
    let digits = ed.doc.line_count().to_string().len();
    let numbers_w = if style.line_numbers {
        (24.0 + digits as f32 * cw).max(40.0)
    } else {
        8.0
    };
    let em = style.font.size;
    let gutter_w = (numbers_w + LINT_EM * em + 0.6 * em + 6.0 + 1.0).round();
    let full_text_w = area.width() - gutter_w - PAD - PAD_RIGHT;
    let (text_w, focus_offset) = if style.focus {
        let w = full_text_w.min(88.0 * cw);
        (w, ((full_text_w - w) / 2.0).max(0.0))
    } else {
        (full_text_w, 0.0)
    };
    let lay = Lay {
        p,
        style,
        cw,
        text_w,
    };
    let tab = style.indent.tab_size();

    // Unfold any fold enclosing the main cursor BEFORE measuring heights and computing scroll
    // offsets, so jumping into a folded section reveals and scrolls accurately on this frame.
    let head_before = ed.doc.selection.main().head;
    if ed
        .folds
        .0
        .iter()
        .any(|f| head_before > f.0 && head_before <= f.1)
    {
        ed.folds.reveal(head_before);
        ed.folds_gen += 1;
    }

    ed.ensure_conflicts();
    let conflict_starts: Vec<usize> = ed.conflicts.1.blocks.iter().map(|b| b.start_line).collect();
    if ed.tops_conflict_lines != conflict_starts {
        ed.tops_conflict_lines = conflict_starts;
        ed.tops_dirty = true;
    }

    update_heights(ui, ed, &lay);
    if ed.tops_dirty || ed.tops.len() != ed.heights.len() {
        let tops_vec = Arc::make_mut(&mut ed.tops);
        tops_vec.clear();
        tops_vec.reserve(ed.heights.len());
        let mut y = PAD_TOP;
        let mut ci = 0usize;
        for (idx, h) in ed.heights.iter().enumerate() {
            while ci < ed.tops_conflict_lines.len() && ed.tops_conflict_lines[ci] < idx {
                ci += 1;
            }
            if *h > 0.0 && ed.tops_conflict_lines.get(ci) == Some(&idx) {
                y += CONFLICT_BAR_H;
            }
            tops_vec.push(y);
            y += h;
        }
        ed.tops_end = y;
        ed.tops_dirty = false;
    }
    let tops = Arc::clone(&ed.tops);
    let total = ed.tops_end + area.height() * 0.4;

    let lkey = (
        lay.text_w.to_bits(),
        lay.style.font.size.to_bits(),
        lay.style.wrap,
        tab as u32,
        p.dark,
    );
    // epaint starts a new glyph atlas when the text options change (switching theme does, a
    // frame after the palette) or when it fills up; galleys kept from before then point at other
    // glyphs and the text comes out garbled.
    let atlas = ui
        .ctx()
        .fonts(|f| (*f.options(), f.font_atlas_fill_ratio()));
    let atlas_wiped = ed
        .atlas
        .is_some_and(|(options, fill)| options != atlas.0 || atlas.1 < fill);
    ed.atlas = Some(atlas);
    if ed.line_layouts_key != lkey || atlas_wiped {
        ed.line_layouts.clear();
        ed.line_layouts_key = lkey;
    }
    let hidden = Arc::clone(&ed.hidden);
    let mut geo = Geo {
        lay: &lay,
        layouts: HashMap::new(),
        tab,
        hidden: &hidden,
    };
    let main = ed.doc.selection.main();
    let text_x = gutter_w + PAD + focus_offset;
    // Without wrapping, long lines scroll sideways (the gutter goes with them).
    let content_w = if style.wrap {
        area.width()
    } else {
        (text_x + ed.widest_cols as f32 * cw + PAD_RIGHT + 2.0 * cw).max(area.width())
    };
    let mut scroll = if style.wrap {
        egui::ScrollArea::vertical()
    } else {
        egui::ScrollArea::both()
    }
    .id_salt(id.with("scroll"))
    .auto_shrink(false);
    if let Some(n) = ed.center_line.take() {
        let n = n.min(tops.len() - 1);
        scroll = scroll.vertical_scroll_offset((tops[n] - area.height() / 2.0).max(0.0));
    } else if ed.reveal {
        // The caret's row, not its whole line: a long wrapped paragraph would jump to its top.
        let line = ed.doc.line_of(main.head);
        let col = main.head - ed.doc.line_start(line);
        let caret = col_pos(geo.line(ui, &ed.doc, line), col, lay.cw, tab).0;
        let dy = caret.y;
        let top = tops[line] + dy;
        if !style.wrap {
            let x = text_x + caret.x;
            let w = area.width();
            if x > ed.scroll_x + w - 20.0 {
                scroll = scroll.horizontal_scroll_offset(x - w + 20.0);
            } else if x < ed.scroll_x + text_x {
                scroll = scroll.horizontal_scroll_offset((x - text_x - 20.0).max(0.0));
            }
        }
        let bottom = (top + style.line_height).min(tops[line] + ed.heights[line]);
        // CodeMirror keeps 5 px between the cursor and the edge.
        if top < ed.scroll_y + 5.0 {
            scroll = scroll.vertical_scroll_offset((top - 5.0).max(0.0));
        } else if bottom > ed.scroll_y + area.height() - 5.0 {
            scroll = scroll.vertical_scroll_offset(bottom - area.height() + 5.0);
        }
    }
    ed.reveal = false;

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    let now = ui.input(|i| i.time);
    let mods = ui.input(|i| i.modifiers);

    // Unpaired \begin/\end: looked for again half a second after typing stops.
    if ed.tex && style.env_sync && ed.unmatched.0 != ed.doc.version {
        let idle = ui.input(|i| i.time) - ed.last_activity;
        if idle > 0.5 {
            ed.unmatched = (ed.doc.version, envs::unmatched(&ed.doc));
        } else {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(0.5 - idle + 0.01));
        }
    }
    let now_t = ui.input(|i| i.time);
    let layout_doc_version = ed.doc.version;
    let scrolled = scroll.show_viewport(&mut child, |ui, viewport| {
        ui.set_min_size(vec2(content_w, total));
        let origin = ui.min_rect().min;
        ed.scroll_y = viewport.min.y;
        ed.scroll_x = viewport.min.x;
        let screen = |x: f32, y: f32| origin + vec2(x, y);
        let visible = Rect::from_min_size(screen(0.0, viewport.min.y), viewport.size());
        let painter = ui.painter_at(visible);

        let first = tops
            .partition_point(|&t| t <= viewport.min.y)
            .saturating_sub(1);
        let last = tops
            .partition_point(|&t| t < viewport.max.y)
            .min(tops.len());

        // Viewport-scoped grammar (`WR-9`, `BUG-114`): extract ONLY `[first-60 .. last+60]`
        // (aligned to enclosing paragraph boundaries, bounded by ±64 lines) from `ed.doc.rope`
        // starting at the cached prose state — zero full-doc `String`/`Vec<char>`.
        let last_line = ed.doc.line_count().saturating_sub(1);
        let win_first = first.saturating_sub(60);
        let win_last = (last + 60).min(last_line);
        if ed.tex && checks.grammar.target.is_some() {
            let target_changed = ed.grammar_target != checks.grammar.target;
            if target_changed {
                ed.grammar_target = checks.grammar.target.clone();
            }
            let version_changed = ed.grammar_paras.0.0 != ed.doc.version;
            let scrolled_out = !version_changed
                && (first < ed.grammar_paras.0.1
                    || last.saturating_sub(1) > ed.grammar_paras.0.2
                    || first.abs_diff(ed.grammar_window) > 20);
            let mut should_extract = scrolled_out;
            if version_changed {
                if ed.grammar_paras.0.0 != u64::MAX && now_t - ed.last_activity < 1.5 {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_secs_f64(
                            1.5 - (now_t - ed.last_activity) + 0.01,
                        ));
                } else {
                    should_extract = true;
                }
            } else if target_changed {
                // Re-queue already-extracted viewport paragraphs for the new server/language.
                ed.grammar_due = now_t.max(f64::MIN_POSITIVE);
            }
            if should_extract {
                let (para_first, para_last) =
                    crate::writing::grammar::expand_paragraph_bounds(&ed.doc, win_first, win_last);
                let (start_state, prose_incomplete) = ed
                    .prose
                    .state_at(para_first, |k, st| advance_prose_line(&ed.doc, k, st));
                if !prose_incomplete {
                    let paras = crate::writing::grammar::paragraphs_in_range(
                        &ed.doc,
                        para_first,
                        para_last,
                        start_state,
                    );
                    ed.grammar_paras = ((ed.doc.version, para_first, para_last), paras);
                    ed.grammar_due = now_t.max(f64::MIN_POSITIVE);
                }
            }
            let key = (ed.grammar_paras.0, checks.grammar.generation);
            if ed.grammar_paras.0.0 == ed.doc.version && ed.grammar_marks.0 != key {
                let mut marks = Vec::new();
                for para in &ed.grammar_paras.1 {
                    let text: String = para.text.iter().collect();
                    for m in checks.grammar.found(&text).unwrap_or_default() {
                        let off = crate::writing::grammar::utf16_to_char(&para.text, m.offset);
                        let end =
                            crate::writing::grammar::utf16_to_char(&para.text, m.offset + m.length);
                        if let Some((from, to, editable, flagged)) =
                            crate::writing::grammar::to_source_in_doc(para, off, end - off, &ed.doc)
                        {
                            marks.push(GrammarMark {
                                from,
                                to,
                                editable,
                                flagged,
                                message: m.message.clone(),
                                replacements: m.replacements.clone(),
                                rule: m.rule_id.clone(),
                            });
                        }
                    }
                }
                ed.grammar_marks = (key, marks);
            }
        } else if !ed.grammar_marks.1.is_empty()
            || !ed.grammar_paras.1.is_empty()
            || ed.grammar_target.is_some()
        {
            ed.grammar_marks = (((u64::MAX, 0, 0), u64::MAX), Vec::new());
            ed.grammar_paras = ((u64::MAX, 0, 0), Vec::new());
            ed.grammar_target = None;
        }

        // Gutter: seamless --gutter surface (no vertical border line).
        let gutter = Rect::from_min_size(visible.min, vec2(gutter_w, visible.height()));
        painter.rect_filled(gutter, 0, p.gutter);

        let focused = ui.memory(|m| m.has_focus(id));
        let win_focused = ui.input(|i| i.viewport().focused != Some(false));
        let head_lines: Vec<usize> = ed
            .doc
            .selection
            .ranges
            .iter()
            .map(|r| ed.doc.line_of(r.head))
            .collect();
        let bracket = if main.is_empty() {
            if ed.bracket_cache.0 != ed.doc.version || ed.bracket_cache.1 != main.head {
                ed.bracket_cache = (
                    ed.doc.version,
                    main.head,
                    cmd::matching_bracket(&ed.doc, main.head),
                );
            }
            ed.bracket_cache.2
        } else {
            None
        };
        // highlightSelectionMatches: other copies of a short single-line selection.
        let sel = if !main.is_empty() && main.to() - main.from() <= 200 {
            ed.doc.slice(main.from(), main.to())
        } else {
            String::new()
        };
        let needle: Vec<char> = if !sel.contains('\n') && !sel.trim().is_empty() {
            sel.chars().collect()
        } else {
            Vec::new()
        };
        let lh = style.line_height;
        let underline_dy = lh / 2.0 + style.font.size * 0.62;
        let right_edge = if style.wrap {
            screen(text_x + text_w + 6.0, 0.0).x
        } else {
            screen(content_w, 0.0).x
        };
        let fold_on = style.folding;
        let mut fold_clicks: Vec<(Rect, usize)> = Vec::new();
        let mut lint_marks: Vec<(Rect, usize)> = Vec::new();
        let mut spell_words: Vec<(usize, usize, String)> = Vec::new();
        // Paragraphs near the screen (40 lines around it) go to LanguageTool once, also those
        // scrolled to without an edit.
        if ed.grammar_due > 0.0
            && checks.grammar.target.is_some()
            && ed.grammar_paras.0.0 == ed.doc.version
        {
            ed.grammar_due = 0.0;
            ed.grammar_window = first;
            let lo = ed.doc.line_start(first.saturating_sub(40));
            let hi = ed
                .doc
                .line_end((last + 40).min(ed.doc.line_count()).saturating_sub(1));
            for para in ed
                .grammar_paras
                .1
                .iter()
                .filter(|pp| pp.from <= hi && pp.to >= lo)
            {
                let t: String = para.text.iter().collect();
                if !checks.grammar.asked.contains(&t) {
                    out.grammar_check.push(t);
                }
            }
        }

        // The worst problem of each line, found once (not once per line drawn).
        let mut worst_of: HashMap<usize, Severity> = HashMap::new();
        for pr in &ed.problems {
            let w = worst_of
                .entry(ed.doc.line_of(pr.from))
                .or_insert(pr.severity);
            if (pr.severity as u8) < (*w as u8) {
                *w = pr.severity;
            }
        }
        let spell_on = ed.tex && checks.spell.lang.is_some();
        let spell_dict_key = (checks.spell.generation, checks.spell.shell_words_version());
        if !spell_on || ed.spell_cache_key != spell_dict_key {
            ed.spell_line_cache.clear();
            ed.spell_cache_key = spell_dict_key;
        }
        // Marks bucketed by line once per frame, instead of every line scanning every mark (`E-24`).
        let (comments_by_line, long_comments) =
            bucket_spans(&ed.doc, ed.comments.iter().map(|c| (c.from, c.to)));
        let (problems_by_line, long_problems) =
            bucket_spans(&ed.doc, ed.problems.iter().map(|pr| (pr.from, pr.to)));
        let (unmatched_by_line, long_unmatched) =
            bucket_spans(&ed.doc, ed.unmatched.1.iter().copied());
        let (grammar_by_line, long_grammar) = bucket_spans(
            &ed.doc,
            ed.grammar_marks.1.iter().map(|g| (g.from, g.to)),
        );
        // Keep only the layouts near the viewport: scrolling evicts the rest instead of
        // throwing the whole map away past a fixed count (`E-16`).
        let keep_lo = first.saturating_sub(64);
        let keep_hi = last + 64;
        ed.line_layouts
            .retain(|k, _| (keep_lo..=keep_hi).contains(k));
        #[allow(clippy::needless_range_loop)] // n is also the line number.
        for n in first..last {
            if ed.heights[n] == 0.0 {
                continue;
            }
            // Borrow the line from the rope instead of copying it every frame (`E-09`); only a
            // line straddling a chunk boundary (rare) needs the owned string.
            let slice = ed.doc.line_slice(n);
            let owned;
            let text: &str = match slice.as_str() {
                Some(s) => s.trim_end_matches(['\n', '\r']),
                None => {
                    owned = ed.doc.line(n);
                    &owned
                }
            };
            let text_hash = hash(text);
            // A cached layout is good while the line and its highlighting are: an edit
            // elsewhere keeps every other line's entry (`E-01`).
            let cached = ed
                .line_layouts
                .get(&n)
                .filter(|e| e.text == text_hash && e.version == ed.doc.version)
                .map(|e| e.layout.clone());
            let l = if let Some(cached) = cached {
                cached
            } else {
                let hl_provisional;
                let tokens = if ed.tex {
                    let toks = ed.hl.tokens_doc(&ed.doc, n);
                    hl_provisional = ed.hl.needs_repaint();
                    toks
                } else if ed.path.ends_with(".bib") {
                    hl_provisional = false;
                    super::highlight::bib_line(text)
                } else {
                    hl_provisional = false;
                    Vec::new()
                };
                let tokens_hash = hash_tokens(&tokens);
                // Same text and same tokens (an edit before it that changed neither): keep the
                // shaped galley instead of laying it out again.
                let built = ed
                    .line_layouts
                    .get(&n)
                    .filter(|e| e.text == text_hash && e.tokens == tokens_hash)
                    .map(|e| e.layout.clone())
                    .unwrap_or_else(|| lay.layout(ui, text, &tokens));
                if !hl_provisional {
                    ed.line_layouts.insert(
                        n,
                        LineLayoutEntry {
                            text: text_hash,
                            tokens: tokens_hash,
                            version: ed.doc.version,
                            layout: built.clone(),
                        },
                    );
                }
                built
            };
            if (l.height - ed.heights[n]).abs() > 0.5 {
                // A guessed height was off; remember it for future re-measures and update next frame.
                ed.height_cache.insert(hash(text), l.height);
                ed.measured_heights
                    .insert(n, (text.chars().count(), l.height));
                ed.heights[n] = l.height;
                ed.tops_dirty = true;
                ui.ctx().request_repaint();
            }
            let top = tops[n];
            let line_rect = Rect::from_min_size(
                screen(gutter_w, top),
                vec2(
                    (content_w - gutter_w).max(area.width() - gutter_w),
                    l.height,
                ),
            );
            let start = ed.doc.line_start(n);
            let len = text.chars().count();
            let base = screen(text_x, top);
            let at = |col: usize| base + col_pos(&l, col, cw, tab).0.to_vec2();

            // Active line tint spans seamlessly across gutter and text.
            if head_lines.contains(&n) {
                let full_row =
                    Rect::from_min_max(pos2(gutter.left(), line_rect.top()), line_rect.max);
                painter.rect_filled(full_row, 0, p.line_hl);
            }
            // Subtle green tint + gutter accent bar for unreviewed AI edit lines.
            if !ed.ai_diff_lines.is_empty() && ed.ai_diff_lines.contains(&n) {
                let full_row =
                    Rect::from_min_max(pos2(gutter.left(), line_rect.top()), line_rect.max);
                painter.rect_filled(full_row, 0, Palette::mix(p.ok, 14.0));
                let mark = Rect::from_min_max(
                    pos2(gutter.left(), line_rect.top()),
                    pos2(gutter.left() + 3.0, line_rect.bottom()),
                );
                painter.rect_filled(mark, 0, p.ok);
            }
            // Subtle conflict-block line shading (`OV-4`).
            if !ed.conflicts.1.blocks.is_empty()
                && let Some(cb) = ed
                    .conflicts
                    .1
                    .blocks
                    .iter()
                    .find(|b| n >= b.start_line && n <= b.end_line)
            {
                let ours_end = cb.base_line.unwrap_or(cb.sep_line);
                let tint = if n == cb.start_line {
                    Palette::mix(p.accent, 18.0)
                } else if n < ours_end {
                    Palette::mix(p.accent, 8.0)
                } else if n <= cb.sep_line {
                    p.surface_3
                } else if n < cb.end_line {
                    Palette::mix(p.warn, 10.0)
                } else {
                    Palette::mix(p.warn, 18.0)
                };
                painter.rect_filled(line_rect, 0, tint);
            }
            // Indent guides under each level but the first.
            let unit = style.indent.width() as f32 * cw;
            for k in 1..indent_level(&ed.doc, n, style.indent) {
                painter.vline(
                    screen(text_x + k as f32 * unit, 0.0).x,
                    line_rect.y_range(),
                    Stroke::new(1.0, p.indent_guide()),
                );
            }
            let span = |a: usize, b: usize, fill: Color32| {
                for_each_row_segment(
                    &l,
                    a,
                    b,
                    base,
                    lh,
                    cw,
                    tab,
                    right_edge,
                    false,
                    |x0, x1, y| {
                        painter.rect_filled(
                            Rect::from_min_max(pos2(x0, y), pos2(x1.max(x0 + 1.0), y + lh)),
                            0,
                            fill,
                        );
                    },
                );
            };
            if !needle.is_empty() {
                // CodeMirror's .cm-selectionMatch colours.
                let fill = if p.dark {
                    Color32::from_rgba_unmultiplied(0xaa, 0xfe, 0x66, 0x1a)
                } else {
                    Color32::from_rgba_unmultiplied(0x99, 0xff, 0x77, 0x80)
                };
                let chars: Vec<char> = text.chars().collect();
                let mut i = 0;
                while i + needle.len() <= chars.len() {
                    if chars[i..i + needle.len()] == needle[..] {
                        if start + i != main.from() {
                            span(i, i + needle.len(), fill);
                        }
                        i += needle.len();
                    } else {
                        i += 1;
                    }
                }
            }
            if let Some(s) = &ed.search {
                for (a, b) in s.matches_between(start, start + len) {
                    let fill = if s.current() == Some((a, b)) {
                        Palette::mix(p.accent, 40.0)
                    } else {
                        Palette::mix(p.warn, 30.0)
                    };
                    // BUG-039: clamp multi-line matches to this line's visible char span.
                    let ca = a.max(start) - start;
                    let cb = b.min(start + len) - start;
                    if cb > ca {
                        span(ca, cb, fill);
                    } else if a < start && b > start + len {
                        // Spanned empty line: paint a visible half-column marker like a newline selection.
                        let (pa, ra) = col_pos(&l, 0, cw, tab);
                        let y = base.y + ra as f32 * lh;
                        let x0 = base.x + pa.x;
                        painter.rect_filled(
                            Rect::from_min_max(pos2(x0, y), pos2(x0 + (cw * 0.5).max(3.0), y + lh)),
                            0,
                            fill,
                        );
                    }
                }
            }
            if let Some((a, b)) = bracket {
                for q in [a, b] {
                    if q >= start && q < start + len {
                        span(q - start, q - start + 1, Palette::mix(p.accent, 18.0));
                    }
                }
            }
            // .cm-comment: commented text on a yellow ground with a darker line under it.
            for ci in marks_on(&comments_by_line, &long_comments, n) {
                let c = &ed.comments[ci];
                if c.to <= start || c.from >= start + len {
                    continue;
                }
                let fill =
                    Color32::from_rgba_unmultiplied(240, 190, 40, if c.active { 107 } else { 56 });
                for_each_row_segment(
                    &l,
                    c.from.max(start) - start,
                    c.to.min(start + len) - start,
                    base,
                    lh,
                    cw,
                    tab,
                    right_edge,
                    false,
                    |x0, x1, y| {
                        let r = Rect::from_min_max(pos2(x0, y), pos2(x1, y + lh));
                        painter.rect_filled(r, 0, fill);
                        painter.hline(
                            r.x_range(),
                            r.bottom() - 1.0,
                            Stroke::new(2.0, Color32::from_rgba_unmultiplied(220, 160, 20, 179)),
                        );
                    },
                );
            }
            // Selections: 24 % accent; one running past the line's end fills to the right.
            for r in &ed.doc.selection.ranges {
                if r.is_empty() || r.to() < start || r.from() > start + len {
                    continue;
                }
                let a = r.from().max(start) - start;
                let b = r.to().min(start + len) - start;
                let past_end = r.to() > start + len;
                let fill = Palette::mix(p.accent, 24.0);
                for_each_row_segment(
                    &l,
                    a,
                    b,
                    base,
                    lh,
                    cw,
                    tab,
                    right_edge,
                    past_end,
                    |x0, x1, y| {
                        if x1 > x0 {
                            painter.rect_filled(
                                Rect::from_min_max(pos2(x0, y), pos2(x1, y + lh)),
                                0,
                                fill,
                            );
                        }
                    },
                );
            }
            painter.galley(screen(text_x + l.hang, top), l.galley.clone(), p.ink);
            // .cm-lintRange: a wavy underline under each problem on this line.
            for pi in marks_on(&problems_by_line, &long_problems, n) {
                let pr = &ed.problems[pi];
                if pr.to < start || pr.from > start + len {
                    continue;
                }
                let a = pr.from.max(start) - start;
                let b = (pr.to.min(start + len) - start).max(a);
                let color = severity_color(pr.severity, p);
                for_each_row_segment(
                    &l,
                    a,
                    b,
                    base,
                    lh,
                    cw,
                    tab,
                    right_edge - 6.0,
                    false,
                    |x0, x1, y| {
                        wavy(&painter, x0, x1.max(x0 + 6.0), y + underline_dy, color);
                    },
                );
            }
            // .cm-unmatched-env: a dotted --warn underline.
            if style.env_sync {
                for mi in marks_on(&unmatched_by_line, &long_unmatched, n) {
                    let (a, b) = ed.unmatched.1[mi];
                    if b <= start || a >= start + len {
                        continue;
                    }
                    for_each_row_segment(
                        &l,
                        a.max(start) - start,
                        b.min(start + len) - start,
                        base,
                        lh,
                        cw,
                        tab,
                        right_edge - 6.0,
                        false,
                        |x0, x1, y| {
                            let uy = y + underline_dy + 1.0;
                            let mut x = x0;
                            while x < x1 {
                                painter.hline(x..=(x + 1.0).min(x1), uy, Stroke::new(1.0, p.warn));
                                x += 2.5;
                            }
                        },
                    );
                }
            }
            // .cm-misspelled: a wavy --error line under each misspelled prose word (`WR-9`, `BUG-041`).
            if spell_on {
                let spans: Vec<(usize, usize, String)> = if let Some((ver, _, _, cached)) =
                    ed.spell_line_cache.get(&n)
                    && *ver == ed.doc.version
                {
                    cached.clone()
                } else {
                    let (mut st, incomplete) = ed
                        .prose
                        .state_at(n, |k, s| advance_prose_line(&ed.doc, k, s));
                    let line_hash = hash(text);
                    let hit = ed
                        .spell_line_cache
                        .get_mut(&n)
                        .and_then(|(ver, h, cst, cached)| {
                            if *h == line_hash && *cst == st {
                                if !incomplete {
                                    *ver = ed.doc.version;
                                }
                                Some(cached.clone())
                            } else {
                                None
                            }
                        });
                    if let Some(spans) = hit {
                        spans
                    } else {
                        let st_in = st;
                        let (computed, has_pending) =
                            misspelled_on_line(text, &mut st, &mut checks.spell);
                        if !incomplete && !has_pending {
                            if ed.spell_line_cache.len() >= 512
                                && !ed.spell_line_cache.contains_key(&n)
                            {
                                let lo = first.saturating_sub(64);
                                let hi = last + 64;
                                ed.spell_line_cache.retain(|&k, _| k >= lo && k <= hi);
                                if ed.spell_line_cache.len() >= 512 {
                                    ed.spell_line_cache.clear();
                                }
                            }
                            ed.spell_line_cache
                                .insert(n, (ed.doc.version, line_hash, st_in, computed.clone()));
                        }
                        computed
                    }
                };
                for (col_from, col_to, word) in spans {
                    for_each_row_segment(
                        &l,
                        col_from,
                        col_to,
                        base,
                        lh,
                        cw,
                        tab,
                        right_edge - 6.0,
                        false,
                        |x0, x1, y| {
                            if x1 > x0 {
                                wavy(&painter, x0, x1, y + underline_dy, p.error);
                            }
                        },
                    );
                    spell_words.push((start + col_from, start + col_to, word));
                }
            }
            // .cm-grammar: a dotted 2 px accent line under grammar findings.
            for gi in marks_on(&grammar_by_line, &long_grammar, n) {
                let g = &ed.grammar_marks.1[gi];
                if g.to <= start || g.from >= start + len {
                    continue;
                }
                for_each_row_segment(
                    &l,
                    g.from.max(start) - start,
                    g.to.min(start + len) - start,
                    base,
                    lh,
                    cw,
                    tab,
                    right_edge - 6.0,
                    false,
                    |x0, x1, y| {
                        let uy = y + underline_dy + 1.0;
                        let mut x = x0;
                        while x < x1 {
                            painter.rect_filled(
                                Rect::from_min_size(pos2(x, uy - 1.0), vec2(2.0, 2.0)),
                                0,
                                p.accent,
                            );
                            x += 4.0;
                        }
                    },
                );
            }
            // .cm-lint-marker in the gutter, the worst problem of the line.
            if let Some(&worst) = worst_of.get(&n) {
                let r = Rect::from_center_size(
                    pos2(
                        gutter.left() + numbers_w + LINT_EM * em / 2.0,
                        line_rect.top() + lh / 2.0,
                    ),
                    vec2(0.8 * em, 0.8 * em),
                );
                lint_marker(&painter, r, worst);
                lint_marks.push((r.expand(2.0), n));
            }
            // .cm-snippetFieldPosition: a dotted line where an empty field or exit stop waits.
            if let Some(sn) = &ed.snippet {
                let draw_marker = |pos: usize| {
                    if pos >= start && pos <= start + len {
                        let pt = at(pos - start);
                        let mut y = pt.y + 2.0;
                        while y < pt.y + lh - 2.0 {
                            painter.vline(
                                pt.x,
                                y..=(y + 1.4).min(pt.y + lh - 2.0),
                                Stroke::new(1.4, Color32::from_gray(0x88)),
                            );
                            y += 2.8;
                        }
                    }
                };
                let mut drew_exit = false;
                for &(a, b) in sn.fields.iter().flatten() {
                    if a == b {
                        draw_marker(a);
                        if sn.exit == Some(a) {
                            drew_exit = true;
                        }
                    }
                }
                if let Some(e) = sn.exit
                    && !drew_exit
                {
                    draw_marker(e);
                }
            }
            // .cm-foldPlaceholder: "…" in an accent pill after a folded line; a click unfolds.
            if ed.folds.starting(&ed.doc, n).is_some() {
                let end = at(len);
                let g =
                    ui.fonts_mut(|f| f.layout_no_wrap("…".into(), style.font.clone(), p.accent));
                let pill = Rect::from_min_size(
                    pos2(end.x + 2.0, end.y + (lh - em * 1.25) / 2.0),
                    vec2(g.size().x + 12.0, em * 1.25),
                );
                painter.rect_filled(pill, 4, p.accent_soft);
                painter.galley(pill.center() - g.size() / 2.0, g, p.accent);
                fold_clicks.push((pill, n));
            }
            // The fold gutter: ▾ on lines that can fold, ▸ on folded ones.
            if ed.tex && fold_on {
                let folded = ed.folds.starting(&ed.doc, n).is_some();
                if folded || ed.can_fold(n) {
                    let r = Rect::from_min_size(
                        pos2(gutter.left() + numbers_w + LINT_EM * em, line_rect.top()),
                        vec2(0.6 * em + 6.0, lh),
                    );
                    let hover = ui.rect_contains_pointer(r);
                    // ▸ / ▾ at 12 px, drawn as triangles (the UI fonts don't have them).
                    let c = r.center();
                    let (w, hh) = (3.0, 4.5);
                    let pts = if folded {
                        vec![
                            pos2(c.x - w + 1.0, c.y - hh + 1.0),
                            pos2(c.x + w, c.y),
                            pos2(c.x - w + 1.0, c.y + hh - 1.0),
                        ]
                    } else {
                        vec![
                            pos2(c.x - hh + 1.0, c.y - w + 1.0),
                            pos2(c.x + hh - 1.0, c.y - w + 1.0),
                            pos2(c.x, c.y + w),
                        ]
                    };
                    painter.add(egui::Shape::convex_polygon(
                        pts,
                        if hover { p.ink } else { p.faint },
                        Stroke::NONE,
                    ));
                    fold_clicks.push((r, n));
                }
            }
            // The line number, right-aligned; --ink-2 on the cursor's line.
            let color = if head_lines.contains(&n) && focused {
                p.ink_2
            } else {
                p.faint
            };
            if style.line_numbers {
                painter.text(
                    pos2(gutter.left() + numbers_w - 10.0, line_rect.top() + lh / 2.0),
                    egui::Align2::RIGHT_CENTER,
                    (n + 1).to_string(),
                    style.font.clone(),
                    color,
                );
            }
            geo.layouts.insert(n, l);
        }

        let mut tooltip_shown = ed.spell_menu.is_some();
        let mut hovered_problem_line: Option<usize> = None;
        // The problems of a line, on hovering its marker.
        if !tooltip_shown
            && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
            && let Some(&(r, n)) = lint_marks.iter().find(|(r, _)| r.contains(pos))
        {
            hovered_problem_line = Some(n);
            let has_cached = look
                .code_actions
                .as_ref()
                .is_some_and(|ca| ca.0 == ed.path && ca.1 == ed.doc.version && ca.2 == n);
            if has_cached {
                ed.awaiting_code_actions = None;
            }
            let actions = if has_cached {
                look.code_actions
                    .as_ref()
                    .map_or(&[][..], |ca| ca.3.as_slice())
            } else {
                &[]
            };
            if ed.tex && !has_cached && ed.awaiting_code_actions != Some((ed.doc.version, n)) {
                out.server_code_actions = Some((n, 0, ed.doc.line_len(n)));
                ed.awaiting_code_actions = Some((ed.doc.version, n));
            }
            if let Some(act) = problem_tooltip(
                ui,
                p,
                r.right_bottom(),
                ed.problems.iter().filter(|pr| ed.doc.line_of(pr.from) == n),
                actions,
            ) {
                out.apply_code_action = Some(act);
            }
            tooltip_shown = true;
        }

        // The maths under the cursor (or intra-math selection / adjacent delimiter), previewed
        // above or below (`WR-2`, `WR-3`).
        if ed.tex && focused && ed.doc.selection.ranges.len() == 1 && style.math_preview {
            let (sel_from, sel_to) = (main.from(), main.to());
            if ed.math_cache.0 != ed.doc.version
                || ed.math_cache.1 != sel_from
                || ed.math_cache.2 != sel_to
            {
                ed.math_cache = (
                    ed.doc.version,
                    sel_from,
                    sel_to,
                    crate::writing::math::preview_math_at(&ed.doc, sel_from, sel_to),
                );
            }
            let block = ed.math_cache.3.as_ref().map(|s| s.from);
            if ed.math_hidden.is_some() && ed.math_hidden != block {
                ed.math_hidden = None;
            }
            if let Some(span) = ed.math_cache.3.clone().filter(|s| ed.math_hidden != Some(s.from)) {
                let row = preview_row(&span).cloned();
                let (primary_tex, fallback_tex) = match &row {
                    Some(r) => (r.tex.as_str(), None),
                    None => span.render_input(),
                };
                if !primary_tex.trim().is_empty()
                    || fallback_tex.is_some_and(|f| !f.trim().is_empty())
                {
                    let anchor = if span.display {
                        // Stationary display-block anchor at `line_of(span.from)` (above) or
                        // `line_of(span.to)` (below), clamped to `visible` (`WR-3`).
                        let start_line = ed.doc.line_of(span.from.min(ed.doc.len()));
                        let end_line = ed.doc.line_of(span.to.min(ed.doc.len()));
                        let anchor_x = geo
                            .layouts
                            .get(&start_line)
                            .map(|l| {
                                let col = span.from.saturating_sub(ed.doc.line_start(start_line));
                                screen(text_x, tops[start_line]).x + col_pos(l, col, cw, tab).0.x
                            })
                            .unwrap_or_else(|| screen(text_x, 0.0).x);
                        // A one-row preview sits at the caret's line, so it covers neither
                        // that line nor half the block.
                        let (start_line, end_line) = if row.is_some() {
                            let n = ed.doc.line_of(sel_from.min(ed.doc.len()));
                            (n, n)
                        } else {
                            (start_line, end_line)
                        };
                        let top_y = screen(0.0, tops[start_line])
                            .y
                            .clamp(visible.top(), visible.bottom());
                        let bot_y = (screen(0.0, tops[end_line]).y + ed.heights[end_line].max(lh))
                            .clamp(visible.top(), visible.bottom());
                        Some((anchor_x, top_y, bot_y))
                    } else {
                        let n = ed.doc.line_of(span.from.min(ed.doc.len()));
                        geo.layouts.get(&n).map(|l| {
                            let pt =
                                col_pos(l, span.from.saturating_sub(ed.doc.line_start(n)), cw, tab)
                                    .0;
                            let at = screen(text_x, tops[n]) + pt.to_vec2();
                            (at.x, at.y, at.y + lh)
                        })
                    };
                    if let Some((anchor_x, top_y, bot_y)) = anchor {
                        ed.math_shown = Some(span.from);
                        math_preview(
                            ui,
                            p,
                            ed,
                            &span,
                            anchor_x,
                            top_y,
                            bot_y,
                            visible,
                            style.font.size,
                        );
                    }
                }
            }
        }

        // Cursors: 2 px accent, blinking at CodeMirror's 1.2 s, while focused (only blink when the
        // OS window is active so an unfocused/minimized window stays at 0% idle CPU).
        if focused {
            let since = now - ed.last_activity;
            if !win_focused || since < 0.6 || ((since / 0.6) as u64).is_multiple_of(2) {
                for r in &ed.doc.selection.ranges {
                    let n = ed.doc.line_of(r.head);
                    if let Some(l) = geo.layouts.get(&n) {
                        let pt = col_pos(l, r.head - ed.doc.line_start(n), cw, tab).0;
                        let at = screen(text_x, tops[n]) + pt.to_vec2();
                        painter.rect_filled(
                            Rect::from_min_size(pos2(at.x - 1.0, at.y), vec2(2.0, lh)),
                            0,
                            p.accent,
                        );
                    }
                }
            }
            if win_focused {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f64(
                        (0.6 - since % 0.6).max(0.05),
                    ));
            }
            // Where an input method shows its candidates, and what it is composing.
            let n = ed.doc.line_of(main.head);
            if let Some(l) = geo.layouts.get(&n) {
                let pt = col_pos(l, main.head - ed.doc.line_start(n), cw, tab).0;
                let cursor =
                    Rect::from_min_size(screen(text_x, tops[n]) + pt.to_vec2(), vec2(2.0, lh));
                if let Some(pre) = &ed.preedit {
                    let g =
                        ui.fonts_mut(|f| f.layout_no_wrap(pre.clone(), style.font.clone(), p.ink));
                    let w = g.size().x;
                    painter.rect_filled(Rect::from_min_size(cursor.min, vec2(w, lh)), 0, p.code_bg);
                    painter.galley(cursor.min, g, p.ink);
                    painter.hline(
                        cursor.min.x..=cursor.min.x + w,
                        cursor.min.y + lh - 2.0,
                        Stroke::new(1.0, p.ink),
                    );
                }
                ui.ctx().output_mut(|o| {
                    o.ime = Some(egui::output::IMEOutput {
                        purpose: egui::IMEPurpose::Normal,
                        rect: visible,
                        cursor_rect: cursor,
                        should_interrupt_composition: false,
                    })
                });
            }
        }

        // Visible inline conflict action bars anchored above each `<<<<<<<` line (`OV-4`).
        let mut conflict_bars: Vec<(usize, Rect)> = Vec::new();
        if !ed.conflicts.1.blocks.is_empty() {
            let bar_x0 = screen(gutter_w, 0.0).x;
            let bar_x1 = screen(content_w, 0.0).x.max(visible.right());
            for (bi, b) in ed.conflicts.1.blocks.iter().enumerate() {
                if b.start_line < tops.len() && ed.heights[b.start_line] > 0.0 {
                    let bar_top = screen(0.0, tops[b.start_line] - CONFLICT_BAR_H).y;
                    let bar_rect =
                        Rect::from_min_max(pos2(bar_x0, bar_top), pos2(bar_x1, bar_top + CONFLICT_BAR_H));
                    if bar_rect.intersects(visible) {
                        conflict_bars.push((bi, bar_rect));
                    }
                }
            }
        }
        let conflict_hit = ui
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|pos| conflict_bars.iter().any(|(_, r)| r.contains(pos)));

        // The pointer: fold markers and placeholders first.
        let mut fold_hit = false;
        if ui.input(|i| i.pointer.primary_pressed())
            && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
            && let Some(&(_, n)) = fold_clicks.iter().find(|(r, _)| r.contains(pos))
        {
            ed.toggle_fold(n);
            fold_hit = true;
            ui.ctx().request_repaint();
        }
        if fold_clicks
            .iter()
            .any(|(r, _)| ui.rect_contains_pointer(*r))
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let response = ui.interact(visible, id, Sense::click_and_drag());
        if std::mem::take(&mut ed.refocus) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::MultilineTextInput, true, label));
        // The whole text for screen readers: only built while AccessKit is on, as it copies it.
        if ui
            .ctx()
            .accesskit_node_builder(response.id, |_| ())
            .is_some()
        {
            if ed
                .accesskit_snapshot
                .as_ref()
                .is_none_or(|(version, _, _)| *version != ed.doc.version)
            {
                #[cfg(test)]
                {
                    ACCESSKIT_TEXT_CONVERSIONS.with(|n| n.set(n.get() + 1));
                    ACCESSKIT_LENGTH_CONSTRUCTIONS.with(|n| n.set(n.get() + 1));
                }
                let text = ed.doc.text();
                let lengths = text.chars().map(|c| c.len_utf8() as u8).collect();
                ed.accesskit_snapshot = Some((ed.doc.version, text, lengths));
            }
            let (_, text, lengths) = ed.accesskit_snapshot.as_ref().unwrap();
            let selection = ed.doc.selection.main();
            let run = ui
                .new_child(
                    egui::UiBuilder::new()
                        .id_salt("accesskit-text")
                        .accessibility_parent(response.id),
                )
                .unique_id();
            let at = |character_index| egui::accesskit::TextPosition {
                node: run.accesskit_id(),
                character_index,
            };
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_value(text.clone());
                node.set_text_selection(egui::accesskit::TextSelection {
                    anchor: at(selection.anchor),
                    focus: at(selection.head),
                });
            });
            ui.ctx().accesskit_node_builder(run, |node| {
                node.set_role(egui::accesskit::Role::TextRun);
                node.set_character_lengths(lengths.clone());
                node.set_value(text.clone());
            });
        }
        if response.hovered() && !conflict_hit {
            ui.ctx().set_cursor_icon(if mods.alt {
                egui::CursorIcon::Crosshair
            } else {
                egui::CursorIcon::Text
            });
        }
        let hit = |geo: &mut Geo, ui: &Ui, d: &Doc, pos: Pos2| -> (usize, usize, f32) {
            let y = pos.y - origin.y;
            let n = tops
                .partition_point(|&t| t <= y)
                .saturating_sub(1)
                .min(d.line_count() - 1);
            let local = vec2(pos.x - screen(text_x, 0.0).x, (y - tops[n]).max(0.0));
            let (cw, tab) = (geo.lay.cw, geo.tab);
            let col = col_at(geo.line(ui, d, n), local, cw, tab);
            (
                d.line_start(n) + col.min(d.line_len(n)),
                n,
                local.x,
            )
        };
        // Hovering a problem's text shows its message too (after CodeMirror's 300 ms).
        if !tooltip_shown
            && response.hovered()
            && !ed.problems.is_empty()
            && ui.input(|i| i.pointer.time_since_last_movement()) > 0.3
            && let Some(pos) = response.hover_pos()
        {
            let (at, line_n, _) = hit(&mut geo, ui, &ed.doc, pos);
            let here: Vec<&Problem> = ed
                .problems
                .iter()
                .filter(|pr| at >= pr.from && at <= pr.to && pr.to > pr.from)
                .collect();
            if !here.is_empty() {
                hovered_problem_line = Some(line_n);
                let has_cached = look
                    .code_actions
                    .as_ref()
                    .is_some_and(|ca| ca.0 == ed.path && ca.1 == ed.doc.version && ca.2 == line_n);
                if has_cached {
                    ed.awaiting_code_actions = None;
                }
                let actions = if has_cached {
                    look.code_actions
                        .as_ref()
                        .map_or(&[][..], |ca| ca.3.as_slice())
                } else {
                    &[]
                };
                if ed.tex
                    && !has_cached
                    && ed.awaiting_code_actions != Some((ed.doc.version, line_n))
                {
                    let line_start = ed.doc.line_start(line_n);
                    let pr0 = here[0];
                    let c0 = pr0.from.saturating_sub(line_start);
                    let c1 = pr0
                        .to
                        .saturating_sub(line_start)
                        .min(ed.doc.line_len(line_n));
                    out.server_code_actions = Some((line_n, c0, c1));
                    ed.awaiting_code_actions = Some((ed.doc.version, line_n));
                }
                if let Some(act) =
                    problem_tooltip(ui, p, pos + vec2(0.0, 12.0), here.into_iter(), actions)
                {
                    out.apply_code_action = Some(act);
                }
                tooltip_shown = true;
            }
        } else if !tooltip_shown && response.hovered() && !ed.problems.is_empty() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(320));
        }
        // Clear `awaiting_code_actions` once the pointer leaves the problem line so hovering back
        // retries cleanly if texlab was still starting or an earlier request expired (`BUG-115`).
        if hovered_problem_line.is_none() {
            ed.awaiting_code_actions = None;
        }
        // Hover cards (editor/hover.ts): after resting 300 ms on a \ref, \cite, image or input.
        let mut hovered_lsp_span: Option<(u64, usize, usize, usize)> = None;
        if ed.tex && !tooltip_shown {
            let rested = ui.input(|i| i.pointer.time_since_last_movement()) > 0.3;
            let pointer = ui.input(|i| i.pointer.hover_pos());
            let on_card = pointer
                .zip(ed.hover.as_ref())
                .is_some_and(|(pt, h)| h.2.expand(4.0).contains(pt));
            let found = response.hover_pos().and_then(|pos| {
                let (at, n, _) = hit(&mut geo, ui, &ed.doc, pos);
                super::hover::target_at(&ed.doc.line(n), at - ed.doc.line_start(n)).map(|t| (n, t))
            });
            match found {
                Some((n, t))
                    if rested || ed.hover.as_ref().is_some_and(|h| h.0 == n && h.1 == t) =>
                {
                    let rect = ed
                        .hover
                        .as_ref()
                        .filter(|h| h.0 == n && h.1 == t)
                        .map_or(Rect::NOTHING, |h| h.2);
                    ed.hover = Some((n, t, rect));
                }
                Some(_) => ui
                    .ctx()
                    .request_repaint_after(std::time::Duration::from_millis(320)),
                None if on_card => {}
                None => {
                    ed.hover = None;
                    // Anything else texlab may know about (a package, a command): ask once per
                    // word span and reuse across the entire command/word (`ED-13`, `BUG-115`).
                    if let Some(pos) = response.hover_pos() {
                        let (at, n, _) = hit(&mut geo, ui, &ed.doc, pos);
                        let col = at - ed.doc.line_start(n);
                        let line_text = ed.doc.line(n);
                        if let Some((col_from, col_to)) =
                            super::hover::lsp_hover_span(&line_text, col)
                        {
                            let span_key = (ed.doc.version, n, col_from, col_to);
                            hovered_lsp_span = Some(span_key);
                            if rested {
                                if let Some((path, ver, l, c, text)) = &look.hover
                                    && *path == ed.path
                                    && *ver == ed.doc.version
                                    && *l == n
                                    && *c >= col_from
                                    && *c < col_to
                                {
                                    if ed.lsp_hover_cache.as_ref().is_none_or(|e| {
                                        !e.matches(&ed.path, ed.doc.version, n, col)
                                            || e.text != *text
                                    }) {
                                        ed.lsp_hover_cache =
                                            Some(super::hover::LspHoverEntry::new(
                                                path.clone(),
                                                *ver,
                                                *l,
                                                col_from,
                                                col_to,
                                                text.clone(),
                                            ));
                                    }
                                    if ed.awaiting_hover == Some(span_key) {
                                        ed.awaiting_hover = None;
                                    }
                                }
                                if let Some(entry) = ed
                                    .lsp_hover_cache
                                    .as_ref()
                                    .filter(|e| e.matches(&ed.path, ed.doc.version, n, col))
                                {
                                    if !entry.text.is_empty() {
                                        problem_tooltip_text(
                                            ui,
                                            p,
                                            pos + vec2(0.0, 14.0),
                                            &entry.text,
                                        );
                                        tooltip_shown = true;
                                    }
                                } else if ed.awaiting_hover != Some(span_key) {
                                    out.server_hover = Some((n, col));
                                    ed.awaiting_hover = Some(span_key);
                                }
                            }
                        }
                    }
                }
            }
            if response.is_pointer_button_down_on() {
                ed.hover = None;
            }
            if let Some((n, t, _)) = ed.hover.clone()
                && let Some(l) = geo.layouts.get(&n)
            {
                let pt = col_pos(l, t.from.min(ed.doc.line_len(n)), cw, tab).0;
                let at = screen(text_x, tops[n]) + pt.to_vec2() + vec2(0.0, lh);
                let current_file = (!ed.path.is_empty()).then_some(ed.path.as_str());
                let ready = super::hover::preview_ready_in(
                    ui.ctx(),
                    &t,
                    look,
                    &look.root,
                    current_file,
                    &look.graphicspaths,
                );
                let r = egui::Area::new(egui::Id::unique(("hover-card", n, t.from, t.to, ready)))
                    .order(egui::Order::Tooltip)
                    .fixed_pos(at)
                    .constrain_to(ui.ctx().content_rect().shrink(4.0))
                    .show(ui.ctx(), |ui| {
                        egui::Frame::new()
                            .fill(p.surface)
                            .stroke(Stroke::new(1.0, p.border))
                            .corner_radius(crate::theme::R_LG)
                            .shadow(p.shadow)
                            .inner_margin(egui::Margin::symmetric(14, 12))
                            .show(ui, |ui| {
                                let screen_r = ui.ctx().content_rect();
                                ui.set_max_width(330.0f32.min(screen_r.width() * 0.7) - 28.0);
                                egui::ScrollArea::vertical()
                                    .max_height(screen_r.height() * 0.5)
                                    .show(ui, |ui| {
                                        let card_out = super::hover::card_in(
                                            ui,
                                            p,
                                            &t,
                                            look,
                                            &look.root,
                                            current_file,
                                            &look.graphicspaths,
                                        );
                                        if let Some(s) = card_out.search {
                                            out.hover_search = Some(s);
                                        }
                                        if let Some(a) = card_out.action {
                                            out.hover_action = Some(a);
                                        }
                                    });
                            });
                    })
                    .response
                    .rect;
                if let Some(h) = &mut ed.hover {
                    h.2 = r;
                }
                if out.hover_search.is_some() || out.hover_action.is_some() {
                    ed.hover = None;
                }
                tooltip_shown = true;
            }
        } else if tooltip_shown {
            ed.hover = None;
        }
        // Clear `awaiting_hover` once the pointer leaves the hovered word span so returning to it
        // retries cleanly if texlab was still starting or an earlier request timed out (`BUG-115`).
        if ed.awaiting_hover.is_some() && ed.awaiting_hover != hovered_lsp_span {
            ed.awaiting_hover = None;
        }
        // Files dropped from the computer onto a .tex file: figures where they were dropped.
        if ed.tex
            && let Some(pos) = ui
                .input(|i| i.pointer.latest_pos())
                .filter(|pt| visible.contains(*pt))
        {
            let files: Vec<String> = ui.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_string_lossy().into_owned())
                    .collect()
            });
            if !files.is_empty() {
                let (at, _, _) = hit(&mut geo, ui, &ed.doc, pos);
                out.dropped_files = Some((files, at));
            }
        }
        // A click on commented text shows its thread.
        if response.clicked()
            && !ed.comments.is_empty()
            && let Some(pos) = response.interact_pointer_pos()
        {
            let (at, _, _) = hit(&mut geo, ui, &ed.doc, pos);
            out.comment_click = ed
                .comments
                .iter()
                .find(|c| at >= c.from && at < c.to)
                .map(|c| c.id.clone());
        }
        // Right-click: Cut, Copy, Paste; on a misspelled word also pooled suggestions, session
        // ignore, and personal/project dictionary actions (`WR-8`, `WR-10`).
        if response.secondary_clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            ui.memory_mut(|m| m.request_focus(id));
            let (at, _, _) = hit(&mut geo, ui, &ed.doc, pos);
            if !ed
                .doc
                .selection
                .ranges
                .iter()
                .any(|r| !r.is_empty() && at >= r.from() && at <= r.to())
            {
                ed.doc.selection = Selection::cursor(at);
            }
            let doc_version = ed.doc.version;
            let plain = || SpellMenu {
                doc_version,
                word: String::new(),
                raw: String::new(),
                from: at,
                to: at,
                at: pos,
                quick_fix: false,
                selected: 0,
                suggestions: std::sync::Arc::new(std::sync::Mutex::new(Some(Vec::new()))),
            };
            ed.grammar_tip = None;
            ed.spell_menu = Some(
                spell_words
                    .iter()
                    .find(|w| at >= w.0 && at <= w.1)
                    .map(|(from, to, word)| {
                        let raw = ed.doc.slice(*from, *to);
                        let cell = checks.spell.suggest_async(word, ui.ctx());
                        SpellMenu {
                            doc_version,
                            word: word.clone(),
                            raw,
                            from: *from,
                            to: *to,
                            at: pos,
                            quick_fix: false,
                            selected: 0,
                            suggestions: cell,
                        }
                    })
                    .unwrap_or_else(plain),
            );
        }
        // Hovering a grammar finding: its message, the fixes, and "Ignore this rule".
        if !tooltip_shown
            && ed.grammar_tip.as_ref().is_none_or(|t| !t.keyboard)
            && let Some(pos) = response.hover_pos()
            && ui.input(|i| i.pointer.time_since_last_movement()) > 0.3
        {
            let (at, n, _) = hit(&mut geo, ui, &ed.doc, pos);
            if let Some(g) = ed
                .grammar_marks
                .1
                .iter()
                .find(|g| at >= g.from && at < g.to)
                .cloned()
                && let Some(l) = geo.layouts.get(&n)
            {
                let pt = col_pos(
                    l,
                    g.from.max(ed.doc.line_start(n)) - ed.doc.line_start(n),
                    cw,
                    tab,
                )
                .0;
                ed.grammar_tip = Some(GrammarTip {
                    doc_version: ed.doc.version,
                    mark: g,
                    at: screen(text_x, tops[n]) + pt.to_vec2(),
                    keyboard: false,
                    selected: 0,
                });
            }
        } else if tooltip_shown && ed.grammar_tip.as_ref().is_some_and(|t| !t.keyboard) {
            ed.grammar_tip = None;
        }
        if response.is_pointer_button_down_on()
            && !fold_hit
            && !conflict_hit
            && ed.drag.is_none()
            // Only the primary button selects: a right-click keeps the selection for its menu.
            && ui.input(|i| i.pointer.primary_pressed())
            && let Some(pos) = response.interact_pointer_pos()
        {
            ui.memory_mut(|m| m.request_focus(id));
            ed.last_activity = now;
            ed.goal_x = None;
            ed.doc.break_group();
            let (at, line, x) = hit(&mut geo, ui, &ed.doc, pos);
            let unit = if response.triple_clicked() {
                DragUnit::Line
            } else if response.double_clicked() {
                DragUnit::Word
            } else {
                DragUnit::Char
            };
            if mods.shift && !mods.command {
                let m = ed.doc.selection.main();
                ed.drag = Some(Drag {
                    origin: m.anchor,
                    rect: None,
                    unit: DragUnit::Char,
                    keep: Vec::new(),
                });
            } else {
                // Ctrl-click (⌘ on a Mac) adds a cursor; Alt-drag selects a rectangle.
                let keep = if mods.command {
                    ed.doc.selection.ranges.clone()
                } else {
                    Vec::new()
                };
                ed.drag = Some(Drag {
                    origin: at,
                    rect: mods.alt.then_some((line, x)),
                    unit,
                    keep,
                });
            }
            drag_to(ed, &mut geo, ui, at, line, x);
        } else if let Some(pos) = response.interact_pointer_pos().filter(|_| {
            ed.drag.is_some()
                && response.is_pointer_button_down_on()
                && ui.input(|i| i.pointer.primary_down())
        }) {
            let (at, line, x) = hit(&mut geo, ui, &ed.doc, pos);
            drag_to(ed, &mut geo, ui, at, line, x);
            ed.last_activity = now;
            // Dragging past an edge scrolls.
            if pos.y < visible.top() {
                ui.scroll_with_delta(vec2(0.0, lh));
                ui.ctx().request_repaint();
            } else if pos.y > visible.bottom() {
                ui.scroll_with_delta(vec2(0.0, -lh));
                // Keeps scrolling while the pointer rests past the edge.
                ui.ctx().request_repaint();
            }
        }
        // A double or triple click arrives after the press: widen the selection then.
        if let Some(d) = &mut ed.drag {
            let unit = if response.triple_clicked() {
                Some(DragUnit::Line)
            } else if response.double_clicked() {
                Some(DragUnit::Word)
            } else {
                None
            };
            if let (Some(u), Some(pos)) = (unit, response.interact_pointer_pos()) {
                d.unit = u;
                let (at, line, x) = hit(&mut geo, ui, &ed.doc, pos);
                drag_to(ed, &mut geo, ui, at, line, x);
            }
        }
        if !ui.input(|i| i.pointer.any_down()) {
            ed.drag = None;
        }
        // Paint and interact inline Git conflict action bars on top of the editor surface (`OV-4`).
        let mut resolve_choice: Option<(usize, crate::panels::conflicts::ConflictChoice)> = None;
        if !conflict_bars.is_empty() {
            let (ours_lbl, theirs_lbl) =
                crate::panels::conflicts::button_labels(ed.conflict_operation.as_deref());
            let unbalanced = ed.conflicts.1.unbalanced;
            let disabled_tip =
                "Conflict markers in this file are unbalanced. Fix them manually before using one-click resolution.";
            for &(bi, bar_rect) in &conflict_bars {
                let clipped = bar_rect.intersect(visible);
                if clipped.height() <= 0.0 || clipped.width() <= 0.0 {
                    continue;
                }
                painter.rect_filled(bar_rect, 0, p.surface_2);
                painter.hline(
                    bar_rect.x_range(),
                    bar_rect.top() + 0.5,
                    Stroke::new(1.0, p.border),
                );
                let content_rect = Rect::from_min_max(
                    pos2(screen(text_x, 0.0).x, bar_rect.top()),
                    bar_rect.max,
                );
                let mut bar_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(("conflict-bar", bi))
                        .max_rect(content_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                bar_ui.set_clip_rect(clipped);
                bar_ui.spacing_mut().item_spacing.x = 6.0;
                let mut btn = |label: &str, choice: crate::panels::conflicts::ConflictChoice| {
                    let fg = if unbalanced { p.faint } else { p.accent_text };
                    let galley = bar_ui.painter().layout_no_wrap(
                        label.to_owned(),
                        FontId::new(11.5, crate::theme::font::sans_500()),
                        fg,
                    );
                    let size = vec2(galley.size().x + 12.0, 18.0);
                    let sense = if unbalanced {
                        Sense::hover()
                    } else {
                        Sense::click()
                    };
                    let (r, resp) = bar_ui.allocate_exact_size(size, sense);
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, !unbalanced, label)
                    });
                    let fill = if unbalanced {
                        p.surface_3
                    } else if resp.hovered() {
                        p.accent_soft
                    } else {
                        p.surface
                    };
                    let stroke = if unbalanced {
                        p.border
                    } else if resp.hovered() {
                        p.accent
                    } else {
                        p.border_strong
                    };
                    bar_ui.painter().rect(
                        r,
                        egui::CornerRadius::same(4),
                        fill,
                        Stroke::new(1.0, stroke),
                        egui::StrokeKind::Inside,
                    );
                    bar_ui
                        .painter()
                        .galley(r.center() - galley.size() / 2.0, galley, fg);
                    let resp = if unbalanced {
                        resp.on_hover_text(disabled_tip)
                    } else {
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                    };
                    if !unbalanced && resp.clicked() {
                        resolve_choice = Some((bi, choice));
                    }
                };
                btn(ours_lbl, crate::panels::conflicts::ConflictChoice::Ours);
                btn(theirs_lbl, crate::panels::conflicts::ConflictChoice::Theirs);
                btn("Keep both", crate::panels::conflicts::ConflictChoice::Both);
                if unbalanced {
                    bar_ui
                        .label(
                            egui::RichText::new("Unbalanced conflict markers — resolve manually")
                                .size(11.0)
                                .color(p.error),
                        )
                        .on_hover_text(disabled_tip);
                }
            }
        } else if ed.conflicts.1.unbalanced {
            let warn_rect = Rect::from_min_size(
                pos2(screen(gutter_w, 0.0).x, visible.top()),
                vec2((content_w - gutter_w).max(area.width() - gutter_w), 22.0),
            );
            painter.rect_filled(warn_rect, 0, p.error_soft);
            painter.text(
                pos2(screen(text_x, 0.0).x, warn_rect.center().y),
                egui::Align2::LEFT_CENTER,
                "Unbalanced Git conflict markers detected — edit markers manually.",
                FontId::new(11.5, crate::theme::font::sans_500()),
                p.error,
            );
        }
        (
            visible,
            origin,
            spell_words,
            response.hovered(),
            tooltip_shown,
            resolve_choice,
        )
    });
    let (visible, scroll_origin, spell_words, editor_hovered, tooltip_shown, resolve_choice) =
        scrolled.inner;
    if let Some((block_idx, choice)) = resolve_choice {
        let text = ed.doc.text();
        if let Some((from, to, replacement)) =
            crate::panels::conflicts::resolve_edit(&text, &ed.conflicts.1, block_idx, choice)
        {
            let cursor = from + replacement.chars().count();
            ed.doc.apply(
                super::buffer::ChangeSet::new(vec![super::buffer::Change {
                    from,
                    to,
                    insert: replacement,
                }]),
                Selection::cursor(cursor),
                super::buffer::EditKind::Other,
            );
            ed.doc.break_group();
            ed.last_activity = now;
            ed.reveal = true;
            ui.ctx().request_repaint();
        }
    }

    let hit_outside = |geo: &mut Geo, ui: &Ui, d: &Doc, pos: Pos2| -> (usize, usize, f32) {
        let y = pos.y - scroll_origin.y;
        let n = tops
            .partition_point(|&t| t <= y)
            .saturating_sub(1)
            .min(d.line_count() - 1);
        let local = vec2(pos.x - (scroll_origin.x + text_x), (y - tops[n]).max(0.0));
        let (cw, tab) = (geo.lay.cw, geo.tab);
        let col = col_at(geo.line(ui, d, n), local, cw, tab);
        (d.line_start(n) + col.min(d.line_len(n)), n, local.x)
    };
    let pos_anchor = |geo: &mut Geo, ui: &Ui, d: &Doc, pos: usize| -> Pos2 {
        let clamped = pos.min(d.len());
        let n = d.line_of(clamped);
        let col = clamped.saturating_sub(d.line_start(n));
        let pt = col_pos(geo.line(ui, d, n), col, cw, tab).0;
        let line_top = tops.get(n).copied().unwrap_or(0.0);
        scroll_origin + vec2(text_x, line_top) + pt.to_vec2()
    };

    // The keyboard.
    if ui.memory(|m| m.has_focus(id)) {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            )
        });
        // Moved out instead of cloned: a paste payload can be megabytes (`E-15`). Handed back
        // below, once the editor has read them, so outer panels still see this frame's events.
        let events = ui.input_mut(|i| std::mem::take(&mut i.events));
        let page = (visible.height() / style.line_height).floor().max(1.0) as usize;
        let mut quick_fix_consumed = false;
        let mut open_quick_fix = |ed: &mut Editor, geo: &mut Geo| {
            let head = ed.doc.selection.main().head;
            if let Some(&(from, to, ref word)) =
                spell_words.iter().find(|w| head >= w.0 && head <= w.1)
            {
                let raw = ed.doc.slice(from, to);
                let cell = checks.spell.suggest_async(word, ui.ctx());
                let at = pos_anchor(geo, ui, &ed.doc, from) + vec2(0.0, style.line_height);
                ed.grammar_tip = None;
                ed.completion = None;
                ed.hover = None;
                ed.spell_menu = Some(SpellMenu {
                    doc_version: ed.doc.version,
                    word: word.clone(),
                    raw,
                    from,
                    to,
                    at,
                    quick_fix: true,
                    selected: 0,
                    suggestions: cell,
                });
            } else if let Some(g) = ed
                .grammar_marks
                .1
                .iter()
                .find(|g| head >= g.from && head <= g.to)
                .cloned()
            {
                let at = pos_anchor(geo, ui, &ed.doc, g.from);
                ed.spell_menu = None;
                ed.completion = None;
                ed.hover = None;
                ed.grammar_tip = Some(GrammarTip {
                    doc_version: ed.doc.version,
                    mark: g,
                    at,
                    keyboard: true,
                    selected: 0,
                });
            }
        };

        if ed.queued == Some("quick-fix") {
            ed.queued = None;
            open_quick_fix(ed, &mut geo);
            quick_fix_consumed = true;
        } else if let Some(q) = ed.queued.take() {
            let indent = style.indent;
            key_press(
                ui,
                ed,
                style,
                Key::F35,
                Modifiers::NONE,
                &mut geo,
                page,
                &mut out,
                indent,
                Some(q),
            );
        }

        // Pre-pass for keyboard quick-fix trigger (`Alt+Enter` / macOS `Cmd+.`) and popover
        // navigation (`↑`/`↓`/`Enter`/`Esc`/`1`–`6`/`I`), suppressing paired `Event::Text` so
        // digits or `i` never leak into `ed.doc` (`WR-10`). Also consumes `Escape` (or closes on
        // typing) for mouse right-click `SpellMenu` so Escape doesn't also dismiss Find/selections.
        for e in &events {
            let Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = e
            else {
                continue;
            };
            if shortcuts::pressed("quick-fix", *modifiers, *key) {
                open_quick_fix(ed, &mut geo);
                quick_fix_consumed = true;
                break;
            }
            let plain = !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd;
            let num_idx = (!modifiers.shift)
                .then_some(match key {
                    Key::Num1 => Some(0usize),
                    Key::Num2 => Some(1),
                    Key::Num3 => Some(2),
                    Key::Num4 => Some(3),
                    Key::Num5 => Some(4),
                    Key::Num6 => Some(5),
                    _ => None,
                })
                .flatten();
            if let Some(m) = &ed.spell_menu
                && !m.quick_fix
            {
                ed.spell_menu = None;
                if *key == Key::Escape {
                    quick_fix_consumed = true;
                    break;
                }
            } else if ed.spell_menu.as_ref().is_some_and(|m| m.quick_fix) {
                let (word, raw, from, to, suggestions, selected) = {
                    let m = ed.spell_menu.as_ref().unwrap();
                    let sugs = match m.suggestions.lock() {
                        Ok(g) => g.clone(),
                        Err(e) => e.into_inner().clone().or_else(|| Some(Vec::new())),
                    };
                    (
                        m.word.clone(),
                        m.raw.clone(),
                        m.from,
                        m.to,
                        sugs,
                        m.selected,
                    )
                };
                let sug_count = suggestions.as_ref().map_or(0, |l| l.len().min(6));
                let total = sug_count + 3;
                if *key == Key::Escape {
                    ed.spell_menu = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain && *key == Key::I && !word.is_empty() {
                    checks.spell.ignore_session(&word);
                    ed.spell_menu = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain
                    && let Some(idx) = num_idx
                    && let Some(list) = &suggestions
                    && let Some(sgn) = list.get(idx)
                {
                    if apply_spell_replacement(ed, from, to, &raw, sgn) {
                        ed.last_activity = now;
                        ed.reveal = true;
                    }
                    ed.spell_menu = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && *key == Key::ArrowDown {
                    if let Some(m) = &mut ed.spell_menu {
                        m.selected = (selected + 1) % total;
                    }
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && *key == Key::ArrowUp {
                    if let Some(m) = &mut ed.spell_menu {
                        m.selected = if selected == 0 {
                            total - 1
                        } else {
                            (selected.min(total - 1)) - 1
                        };
                    }
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && *key == Key::Enter {
                    let sel = selected.min(total - 1);
                    if let Some(list) = &suggestions
                        && let Some(sgn) = list.get(sel)
                    {
                        if apply_spell_replacement(ed, from, to, &raw, sgn) {
                            ed.last_activity = now;
                            ed.reveal = true;
                        }
                    } else if sel == sug_count {
                        checks.spell.ignore_session(&word);
                    } else if sel == sug_count + 1 {
                        checks.spell.mark_known(&word);
                        out.add_word = Some(word);
                    } else {
                        checks.spell.mark_known(&word);
                        out.add_project_word = Some(word);
                    }
                    ed.spell_menu = None;
                    quick_fix_consumed = true;
                    break;
                } else {
                    ed.spell_menu = None;
                }
            } else if ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard) {
                let (mark, selected) = {
                    let t = ed.grammar_tip.as_ref().unwrap();
                    (t.mark.clone(), t.selected)
                };
                let rep_count = if mark.editable {
                    mark.replacements.len().min(6)
                } else {
                    0
                };
                let total = rep_count + 1;
                if *key == Key::Escape {
                    ed.grammar_tip = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain && *key == Key::I {
                    out.ignore_rule = Some(mark.rule);
                    ed.grammar_tip = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain
                    && mark.editable
                    && let Some(idx) = num_idx
                    && let Some(rep) = mark.replacements.get(idx)
                {
                    if apply_grammar_replacement(ed, &mark, rep) {
                        ed.last_activity = now;
                        ed.reveal = true;
                    }
                    ed.grammar_tip = None;
                    quick_fix_consumed = true;
                    break;
                } else if plain
                    && !modifiers.shift
                    && matches!(key, Key::ArrowDown | Key::ArrowRight)
                {
                    if let Some(t) = &mut ed.grammar_tip {
                        t.selected = (selected + 1) % total;
                    }
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && matches!(key, Key::ArrowUp | Key::ArrowLeft)
                {
                    if let Some(t) = &mut ed.grammar_tip {
                        t.selected = if selected == 0 {
                            total - 1
                        } else {
                            (selected.min(total - 1)) - 1
                        };
                    }
                    quick_fix_consumed = true;
                    break;
                } else if plain && !modifiers.shift && *key == Key::Enter {
                    let sel = selected.min(total - 1);
                    if mark.editable
                        && let Some(rep) = mark.replacements.get(sel)
                    {
                        if apply_grammar_replacement(ed, &mark, rep) {
                            ed.last_activity = now;
                            ed.reveal = true;
                        }
                    } else {
                        out.ignore_rule = Some(mark.rule);
                    }
                    ed.grammar_tip = None;
                    quick_fix_consumed = true;
                    break;
                } else {
                    ed.grammar_tip = None;
                }
            }
        }

        if !quick_fix_consumed {
            for e in &events {
                // An edit inside a \begin or \end name renames its partner in the same undo step.
                let sync = ed.tex
                    && style.env_sync
                    && matches!(
                        e,
                        Event::Text(_)
                            | Event::Paste(_)
                            | Event::Key {
                                key: Key::Backspace | Key::Delete,
                                pressed: true,
                                ..
                            }
                    )
                    && cmd_is_plain(e)
                    && envs::near_token(&ed.doc, ed.doc.line_of(ed.doc.selection.main().head));
                let before = sync.then(|| (envs::tokens(&ed.doc), ed.doc.journal.len()));
                if handle_event(ui, ed, style, e, &mut geo, page, &mut out) {
                    ed.last_activity = now;
                }
                if let Some((toks, len)) = before
                    && ed.doc.journal.len() == len + 1
                    && let Some(p) = envs::paired_edit(&toks, &ed.doc.journal[len].clone(), &ed.doc)
                {
                    ed.doc.apply_merged(p);
                }
            }
        }
        // Hand the events back for the rest of the frame: outer panels (References, global
        // shortcuts, dialogs) still read them, exactly as they did when this list was cloned.
        // Moving it back keeps the no-copy win for the editor's own pass (`E-15`).
        ui.input_mut(|i| i.events = events);
    }

    // The completion list: computed again when the text, the cursor or the lookups change.
    let main = ed.doc.selection.main();
    let key = (ed.doc.version, main.head, look.generation);
    let wanted = ed.complete_wanted.take();
    // egui counts a click on the list as one outside the editor and takes its focus away.
    if ed.completion.as_ref().is_some_and(|c| {
        ui.input(|i| i.pointer.interact_pos())
            .is_some_and(|at| c.rect.contains(at))
    }) && !ui.memory(|m| m.has_focus(id))
    {
        ui.memory_mut(|m| m.request_focus(id));
    }
    let focused = ui.memory(|m| m.has_focus(id));
    // A composition the editor lost focus in is over; left set, it would swallow typing.
    if !focused {
        ed.preedit = None;
    }
    let cmd_span = |d: &Doc, head: usize| -> (usize, usize, String) {
        let n = d.line_of(head);
        let before = d.slice(d.line_start(n), head);
        let after = d.slice(head, d.line_end(n));
        let name: String = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let tail = after
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .count();
        (head - name.chars().count(), head + tail, name)
    };
    if !focused || !main.is_empty() || ed.doc.selection.ranges.len() > 1 {
        ed.completion = None;
        ed.awaiting_server = None;
    } else if let Some(explicit) = wanted
        .or_else(|| {
            ed.completion
                .as_ref()
                .filter(|c| c.key != key)
                .map(|c| c.explicit)
        })
        .or_else(|| {
            // texlab answered for this command after the list closed (or never opened).
            ed.awaiting_server
                .as_ref()
                .and_then(|(req_from, _, _, e, _)| {
                    let (cur_from, _, cur_typed) = cmd_span(&ed.doc, main.head);
                    (*req_from == cur_from
                        && look
                            .server
                            .as_ref()
                            .is_some_and(|s| s.matches(&ed.path, cur_from, &cur_typed)))
                    .then_some(*e)
                })
        })
    {
        // Patch highlighter before querying verbatim state so edits typed earlier in this frame
        // never read stale states (`ED-1`, `ED-10`).
        sync_line_caches(ed);
        // Budgeted: completion must not synchronously scan to line 20k on the first key after a
        // jump. An unknown state counts as not verbatim and repaints later (`E-14`).
        let in_verbatim = if ed.tex {
            let (verbatim, exact) = ed
                .hl
                .is_verbatim_line_budgeted(&ed.doc, ed.doc.line_of(main.head));
            if !exact {
                ui.ctx().request_repaint();
            }
            verbatim
        } else {
            false
        };
        let mut found: Vec<complete::Found> = [
            complete::latex_with_verbatim(&ed.doc, main.head, look, explicit, in_verbatim),
            complete::snippets_with_verbatim(&ed.doc, main.head, look, in_verbatim),
        ]
        .into_iter()
        .flatten()
        .collect();
        // texlab's extra commands arrive on their own and join the list (lspCommandCompletions, ED-4).
        if complete::wants_server_with_verbatim(&ed.doc, main.head, explicit, in_verbatim) {
            let (cur_from, cur_to, cur_typed) = cmd_span(&ed.doc, main.head);
            match &look.server {
                Some(cache) if cache.matches(&ed.path, cur_from, &cur_typed) => {
                    ed.awaiting_server = None;
                    found.push(complete::Found {
                        items: complete::server_items(&cache.items, cur_from, cur_to),
                        filter: true,
                    });
                }
                _ => {
                    let already_pending =
                        ed.awaiting_server
                            .as_ref()
                            .is_some_and(|(f, h, p, _, ver)| {
                                *f == cur_from
                                    && *h == main.head
                                    && *p == cur_typed
                                    && *ver == ed.doc.version
                            });
                    if !already_pending {
                        out.server_complete = Some((main.head, cur_from));
                        ed.awaiting_server =
                            Some((cur_from, main.head, cur_typed, explicit, ed.doc.version));
                    }
                }
            }
        } else {
            ed.awaiting_server = None;
        }
        let prev_selected = if wanted.is_none() {
            ed.completion
                .as_ref()
                .and_then(|c| c.items.get(c.selected).map(|(it, _)| it.label.clone()))
        } else {
            None
        };
        let items = complete::rank(&ed.doc, found);
        let selected = prev_selected
            .as_deref()
            .and_then(|label| items.iter().position(|(it, _)| it.label == label))
            .unwrap_or(0);
        let top = if selected >= 6 {
            selected.saturating_sub(5)
        } else {
            0
        };
        ed.completion = (!items.is_empty()).then_some(Completion {
            items,
            selected,
            explicit,
            key,
            top,
            scrolled: 0.0,
            rect: Rect::NOTHING,
        });
    }
    // Always compute `popup_anchor` after `ed.completion` is finalized (`BUG-190`) so switching
    // completion contexts (e.g. accepting `\begin` into `\begin{|}`) never lags by one frame.
    let popup_anchor = ed.completion.as_ref().and_then(|c| {
        let (it, _) = c.items.first()?;
        let n = ed.doc.line_of(it.from.min(ed.doc.len()));
        let &line_top = tops.get(n)?;
        if ed.doc.version != layout_doc_version {
            geo.layouts.remove(&n);
        }
        let col = it.from.saturating_sub(ed.doc.line_start(n));
        let pt = col_pos(geo.line(ui, &ed.doc, n), col, cw, tab).0;
        Some(scroll_origin + vec2(text_x, line_top) + pt.to_vec2())
    });
    if let (Some(anchor), Some(c)) = (popup_anchor, &mut ed.completion) {
        // A small rendered glyph beside each maths item (.cm-math-glyph, KaTeX's 1.21 em).
        let mut glyph =
            |ui: &Ui, tex: &str, at: Pos2, size: f32| match crate::writing::render::render(
                ui.ctx(),
                tex,
                false,
                size * 1.21,
                p.ink,
            ) {
                Ok(m) => {
                    let r = Rect::from_min_size(pos2(at.x, at.y - m.size.y / 2.0), m.size);
                    ui.painter().image(
                        m.texture.id(),
                        r,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    m.size.x
                }
                Err(_) => 0.0,
            };
        let mut info = |ui: &mut Ui, it: &complete::Item| {
            if let Some(t) = &it.info {
                ui.label(egui::RichText::new(t).color(p.ink));
            } else if let Some(t) = &it.preview {
                // .cm-math-info: the symbol large, the code it inserts under it.
                ui.spacing_mut().item_spacing.y = 6.0;
                if let Ok(m) = crate::writing::render::render(ui.ctx(), t, true, 13.0 * 1.21, p.ink)
                {
                    ui.image((m.texture.id(), m.size));
                }
                let code = match &it.apply {
                    Apply::Snippet(a) => a.replace("${}", "▢"),
                    Apply::LspSnippet(a) => super::snippet::parse_lsp(a).text,
                    _ => t.clone(),
                };
                ui.label(
                    egui::RichText::new(code)
                        .font(FontId::monospace(11.0))
                        .color(p.muted),
                );
            }
        };
        if let popup::Picked::Item(i) = popup::show(
            ui.ctx(),
            p,
            &style.font,
            anchor,
            style.line_height,
            c,
            &mut glyph,
            &mut info,
        ) {
            accept(ed, i, style.indent, style.env_sync, &mut out);
            ui.memory_mut(|m| m.request_focus(id));
        }
    }

    // Grammar tooltip / keyboard quick-fix popover (`BUG-038`, `WR-10`).
    if let Some(tip) = ed.grammar_tip.clone()
        && (!tooltip_shown || tip.keyboard)
    {
        let g = &tip.mark;
        let rep_count = if g.editable {
            g.replacements.len().min(6)
        } else {
            0
        };
        let sel = tip.selected.min(rep_count);
        let mut keep = tip.keyboard;
        let mut closed_by_action = false;
        let r = egui::Area::new(egui::Id::unique("grammar-tip"))
            .order(if tip.keyboard {
                egui::Order::Foreground
            } else {
                egui::Order::Tooltip
            })
            .pivot(egui::Align2::LEFT_BOTTOM)
            .fixed_pos(tip.at - vec2(0.0, 2.0))
            .constrain_to(ui.ctx().content_rect().shrink(4.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(8)
                    .shadow(p.shadow)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(340.0);
                        ui.spacing_mut().item_spacing = vec2(4.0, 6.0);
                        ui.label(egui::RichText::new(&g.message).size(13.0).color(p.ink));
                        if !g.editable && !g.replacements.is_empty() {
                            let preview = g
                                .replacements
                                .iter()
                                .take(3)
                                .map(|s| if s.is_empty() { "(delete)" } else { s.as_str() })
                                .collect::<Vec<_>>()
                                .join(", ");
                            ui.label(
                                egui::RichText::new(format!(
                                    "Suggested: {preview} (contains LaTeX markup — edit manually)"
                                ))
                                .size(11.5)
                                .color(p.muted),
                            );
                        }
                        ui.horizontal_wrapped(|ui| {
                            let button =
                                |ui: &mut Ui, label: &str, badge: Option<&str>, active: bool| {
                                    let shown = match badge {
                                        Some(b) => format!("{b}  {label}"),
                                        None => label.to_owned(),
                                    };
                                    let galley = ui.painter().layout_no_wrap(
                                        shown,
                                        FontId::proportional(12.0),
                                        p.ink,
                                    );
                                    let (r, resp) = ui.allocate_exact_size(
                                        galley.size() + vec2(16.0, 6.0),
                                        Sense::click(),
                                    );
                                    let fill = if active {
                                        p.accent_soft
                                    } else if resp.hovered() {
                                        p.surface_3
                                    } else {
                                        p.surface_2
                                    };
                                    let stroke_c = if active { p.accent } else { p.border };
                                    ui.painter().rect(
                                        r,
                                        crate::theme::R_SM,
                                        fill,
                                        Stroke::new(1.0, stroke_c),
                                        egui::StrokeKind::Inside,
                                    );
                                    ui.painter().galley(r.min + vec2(8.0, 3.0), galley, p.ink);
                                    resp.widget_info(|| {
                                        egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                                    });
                                    resp.clicked()
                                };
                            if g.editable {
                                for (idx, rep_) in g.replacements.iter().take(6).enumerate() {
                                    let badge = tip.keyboard.then(|| (idx + 1).to_string());
                                    if button(
                                        ui,
                                        if rep_.is_empty() { "(delete)" } else { rep_ },
                                        badge.as_deref(),
                                        tip.keyboard && sel == idx,
                                    ) {
                                        apply_grammar_replacement(ed, g, rep_);
                                        closed_by_action = true;
                                        ed.grammar_tip = None;
                                        return;
                                    }
                                }
                            }
                            if button(
                                ui,
                                "Ignore this rule",
                                tip.keyboard.then_some("I"),
                                tip.keyboard && sel == rep_count,
                            ) {
                                out.ignore_rule = Some(g.rule.clone());
                                closed_by_action = true;
                                ed.grammar_tip = None;
                            }
                        });
                    });
            })
            .response
            .rect;
        if !closed_by_action {
            if tip.keyboard {
                if ui.input(|i| i.pointer.any_pressed())
                    && ui
                        .input(|i| i.pointer.interact_pos())
                        .is_some_and(|pt| !r.contains(pt))
                {
                    keep = false;
                }
            } else if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                let (at, _, _) = hit_outside(&mut geo, ui, &ed.doc, pos);
                keep = r.expand(6.0).contains(pos) || (at >= g.from && at < g.to && editor_hovered);
            }
            if !keep {
                ed.grammar_tip = None;
            }
        }
    }

    if let Some(menu) = &ed.spell_menu {
        let suggestions = match menu.suggestions.lock() {
            Ok(g) => g.clone(),
            Err(e) => e.into_inner().clone().or_else(|| Some(Vec::new())),
        };
        let (word, raw, from, to, quick_fix, selected) = (
            menu.word.clone(),
            menu.raw.clone(),
            menu.from,
            menu.to,
            menu.quick_fix,
            menu.selected,
        );
        let sug_count = suggestions.as_ref().map_or(0, |l| l.len().min(6));
        let sel = selected.min(sug_count + 2);
        let mut close = ui.input(|i| i.key_pressed(Key::Escape));
        let r = egui::Area::new(egui::Id::unique("spell-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(menu.at)
            .constrain_to(ui.ctx().content_rect().shrink(4.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(crate::theme::R_LG)
                    .shadow(p.shadow)
                    .inner_margin(egui::Margin::same(5))
                    .show(ui, |ui| {
                        ui.set_min_width(220.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let muted = |ui: &mut Ui, t: &str| {
                            egui::Frame::NONE
                                .inner_margin(egui::Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.label(egui::RichText::new(t).size(12.0).color(p.muted));
                                });
                        };
                        let item = |ui: &mut Ui,
                                    t: &str,
                                    color: Color32,
                                    badge: Option<&str>,
                                    active: bool| {
                            let text_w = ui
                                .painter()
                                .layout_no_wrap(t.into(), FontId::proportional(13.0), color)
                                .size()
                                .x;
                            let extra = if badge.is_some() { 34.0 } else { 20.0 };
                            let w = ui.available_width().max(220.0).max(text_w + extra);
                            let (r, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
                            if active {
                                ui.painter()
                                    .rect_filled(r, crate::theme::R_SM, p.accent_soft);
                            } else if resp.hovered() {
                                ui.painter().rect_filled(r, crate::theme::R_SM, p.surface_3);
                            }
                            ui.painter().text(
                                pos2(r.left() + 10.0, r.center().y),
                                egui::Align2::LEFT_CENTER,
                                t,
                                FontId::proportional(13.0),
                                color,
                            );
                            if let Some(b) = badge {
                                ui.painter().text(
                                    pos2(r.right() - 10.0, r.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    b,
                                    FontId::monospace(11.0),
                                    p.muted,
                                );
                            }
                            resp.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::MenuItem, true, t)
                            });
                            resp.clicked()
                        };
                        if !quick_fix {
                            // Cut and Copy are always enabled (matching Ctrl+X/Ctrl+C cutting/copying the current line).
                            for (label, enabled, cmd) in [
                                ("Cut", true, egui::ViewportCommand::RequestCut),
                                ("Copy", true, egui::ViewportCommand::RequestCopy),
                                ("Paste", true, egui::ViewportCommand::RequestPaste),
                            ] {
                                let color = if enabled { p.ink } else { p.faint };
                                if item(ui, label, color, None, false) && enabled {
                                    ui.ctx().send_viewport_cmd(cmd);
                                    close = true;
                                }
                            }
                        }
                        if word.is_empty() {
                            return;
                        }
                        if !quick_fix {
                            ui.add_space(4.0);
                            let line_y = ui.cursor().top();
                            ui.painter().hline(
                                ui.min_rect().x_range(),
                                line_y,
                                Stroke::new(1.0, p.border),
                            );
                            ui.add_space(4.0);
                        }
                        match &suggestions {
                            None => muted(ui, "Finding suggestions…"),
                            Some(list) if list.is_empty() => muted(ui, "No suggestions"),
                            Some(list) => {
                                for (idx, sgn) in list.iter().take(6).enumerate() {
                                    let badge = quick_fix.then(|| (idx + 1).to_string());
                                    if item(
                                        ui,
                                        sgn,
                                        p.ink,
                                        badge.as_deref(),
                                        quick_fix && sel == idx,
                                    ) {
                                        apply_spell_replacement(ed, from, to, &raw, sgn);
                                        close = true;
                                    }
                                }
                            }
                        }
                        ui.add_space(4.0);
                        let line_y = ui.cursor().top();
                        ui.painter().hline(
                            ui.min_rect().x_range(),
                            line_y,
                            Stroke::new(1.0, p.border),
                        );
                        ui.add_space(4.0);
                        if item(
                            ui,
                            &format!("Ignore “{word}” for this session"),
                            p.muted,
                            quick_fix.then_some("I"),
                            quick_fix && sel == sug_count,
                        ) {
                            checks.spell.ignore_session(&word);
                            close = true;
                        }
                        if item(
                            ui,
                            &format!("Add “{word}” to personal dictionary"),
                            p.muted,
                            None,
                            quick_fix && sel == sug_count + 1,
                        ) {
                            checks.spell.mark_known(&word);
                            out.add_word = Some(word.clone());
                            close = true;
                        }
                        if item(
                            ui,
                            &format!("Add “{word}” to project dictionary"),
                            p.muted,
                            None,
                            quick_fix && sel == sug_count + 2,
                        ) {
                            checks.spell.mark_known(&word);
                            out.add_project_word = Some(word.clone());
                            close = true;
                        }
                    });
            })
            .response
            .rect;
        if ui.input(|i| i.pointer.any_pressed())
            && ui
                .input(|i| i.pointer.interact_pos())
                .is_some_and(|pt| !r.contains(pt))
        {
            close = true;
        }
        if close {
            ed.spell_menu = None;
        }
    }

    // Map edits typed during this frame before checking whether the cursor left the snippet.
    flush_journal(ed);
    // Leaving the snippet's fields or deleting its closing delimiter ends it (`ED-5`).
    if ed
        .snippet
        .as_ref()
        .is_some_and(|s| !s.is_valid() || !s.contains(&ed.doc.selection))
    {
        ed.end_snippet();
    }
    // A cursor put inside a fold (a search hit, go to line, typing) opens it.
    let head = ed.doc.selection.main().head;
    if ed.folds.0.iter().any(|f| head > f.0 && head <= f.1) {
        ed.folds.reveal(head);
        ed.folds_gen += 1;
        ed.reveal = true;
        ui.ctx().request_repaint();
    }
    if ed.hl.needs_repaint() || ed.prose.needs_repaint() {
        ui.ctx().request_repaint();
    }

    checks.spell.flush(ui.ctx());

    // What changed this frame.
    if ed.doc.version != ed.reported_version {
        ed.reported_version = ed.doc.version;
        out.changed = true;
    }
    let line = ed.cursor_line();
    let col = ed.cursor_col();
    if line != ed.last_cursor_line {
        ed.last_cursor_line = line;
        out.cursor_line = Some(line);
    }
    if col != ed.last_cursor_col {
        ed.last_cursor_col = col;
        out.cursor_col = Some(col);
    }
    if ed.doc.selection != ed.last_selection {
        ed.last_selection = ed.doc.selection.clone();
        out.selection = Some(ed.selected_text());
    }
    if esc_pressed
        && ((had_spell && ed.spell_menu.is_none())
            || (had_grammar && !ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard))
            || (had_search && ed.search.is_none())
            || (had_completion && ed.completion.is_none())
            || (had_hover && ed.hover.is_none())
            || (had_snippet && ed.snippet.is_none()))
    {
        out.consumed_escape = true;
    }
    out
}

/// Moves the dragged end of the selection.
fn drag_to(ed: &mut Editor, geo: &mut Geo, ui: &Ui, at: usize, line: usize, x: f32) {
    let Some(d) = &ed.drag else { return };
    let mut ranges = d.keep.clone();
    match (d.rect, d.unit) {
        (Some((l0, x0)), _) => {
            // One range per line between the press and here, from x0 to x.
            let (a, b) = (l0.min(line), l0.max(line));
            // Folded lines can't be seen, so they aren't selected.
            for n in (a..=b).filter(|&n| !geo.hidden.get(n).copied().unwrap_or(false)) {
                let from = geo.at(ui, &ed.doc, n, 0, x0.min(x));
                let to = geo.at(ui, &ed.doc, n, 0, x0.max(x));
                ranges.push(if x < x0 {
                    Range::new(to, from)
                } else {
                    Range::new(from, to)
                });
            }
        }
        (None, DragUnit::Char) => ranges.push(Range::new(d.origin, at)),
        (None, DragUnit::Word) => {
            let (a0, b0) = cmd::word_at(&ed.doc, d.origin);
            let (a1, b1) = cmd::word_at(&ed.doc, at);
            ranges.push(if at < d.origin {
                Range::new(b0, a1)
            } else {
                Range::new(a0, b1.max(b0))
            });
        }
        (None, DragUnit::Line) => {
            let span = |p: usize| {
                let n = ed.doc.line_of(p);
                let end = if n + 1 < ed.doc.line_count() {
                    ed.doc.line_start(n + 1)
                } else {
                    ed.doc.len()
                };
                (ed.doc.line_start(n), end)
            };
            let (a0, b0) = span(d.origin);
            let (a1, b1) = span(at);
            ranges.push(if at < d.origin {
                Range::new(b0, a1)
            } else {
                Range::new(a0, b1)
            });
        }
    }
    let main = ranges.len() - 1;
    ed.doc.selection = Selection::normalized(ranges, main);
}

/// CodeMirror's Mod: Ctrl, or ⌘ on a Mac.
fn cmd_key(m: &Modifiers) -> bool {
    if MAC { m.mac_cmd } else { m.ctrl }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteScope {
    Char,
    Word,
    Line,
}

/// Resolves the deletion unit for `Backspace`/`Delete` (`BUG-191`):
/// - macOS: `Cmd` deletes to line start/end, `Option` (`Alt`) deletes one word/group.
/// - Non-macOS: `Ctrl` deletes one word/group.
fn delete_scope(mac: bool, m: Modifiers) -> DeleteScope {
    if mac {
        if m.mac_cmd {
            DeleteScope::Line
        } else if m.alt {
            DeleteScope::Word
        } else {
            DeleteScope::Char
        }
    } else if m.ctrl {
        DeleteScope::Word
    } else {
        DeleteScope::Char
    }
}

fn apply_delete(
    doc: &mut Doc,
    forward: bool,
    mac: bool,
    m: Modifiers,
    indent: Indent,
    auto_close_pairs: bool,
) {
    match (forward, delete_scope(mac, m)) {
        (false, DeleteScope::Line) => cmd::delete_to_line_start(doc),
        (true, DeleteScope::Line) => cmd::delete_to_line_end(doc),
        (false, DeleteScope::Word) => cmd::delete_group_backward(doc),
        (true, DeleteScope::Word) => cmd::delete_group_forward(doc),
        (false, DeleteScope::Char) => cmd::delete_char_backward(doc, indent, auto_close_pairs),
        (true, DeleteScope::Char) => cmd::delete_char_forward(doc),
    }
}

/// The pipeline a typed character runs: auto-close, insert, indent, completion trigger. Shared
/// by `Event::Text` and IME commits so composed text behaves like typed text (`E-20`).
fn insert_typed_text(ed: &mut Editor, style: &Style, t: &str) {
    let mut chars = t.chars();
    if let (Some(ch), None) = (chars.next(), chars.next())
        && style.auto_close
        && ed.tex
        && cmd::close_brackets_input(&mut ed.doc, ch)
    {
    } else {
        cmd::insert_text(&mut ed.doc, t);
    }
    ed.goal_x = None;
    ed.reveal = true;
    if ed.tex {
        cmd::indent_on_input(&mut ed.doc, style.indent);
    }
    if ed.tex && style.autocomplete {
        ed.complete_wanted = Some(ed.complete_wanted.unwrap_or(false));
    }
}

/// One input event; true when it did something.
fn handle_event(
    ui: &Ui,
    ed: &mut Editor,
    style: &Style,
    e: &Event,
    geo: &mut Geo,
    page: usize,
    out: &mut Output,
) -> bool {
    let indent = style.indent;
    match e {
        Event::Text(t) => {
            if ed.preedit.is_some() {
                return false;
            }
            insert_typed_text(ed, style, t);
            true
        }
        Event::PasteImage(img) if ed.tex => {
            out.pasted_image = Some(img.clone());
            false
        }
        Event::Paste(t)
            if ed.doc.selection.ranges.len() == 1
                && ed.doc.selection.main().is_empty()
                && ed.linewise_clip.as_deref() == Some(t.replace("\r\n", "\n").as_str()) =>
        {
            cmd::paste_lines_above(&mut ed.doc, t);
            ed.reveal = true;
            true
        }
        Event::Paste(t) => {
            // Cells copied from a spreadsheet become a booktabs table outside tabular envs, or
            // bare rows inside an existing tabular-family env (`WR-5`); a toast can revert to plain text.
            let from = ed.doc.selection.main().from();
            match (ed.tex && ed.doc.selection.ranges.len() == 1)
                .then(|| crate::writing::table::tsv_for_context(&ed.doc, from, t))
                .flatten()
            {
                Some((raw_table, needs_booktabs)) => {
                    let table: String = if needs_booktabs {
                        let unit = indent.unit();
                        raw_table
                            .split('\n')
                            .map(|l| {
                                let n = l.chars().take_while(|c| *c == ' ').count() / 2;
                                format!("{}{}", unit.repeat(n), &l[n * 2..])
                            })
                            .collect::<Vec<_>>()
                            .join(ed.doc.eol)
                    } else {
                        let line_n = ed.doc.line_of(from);
                        let line_start = ed.doc.line_start(line_n);
                        let before = ed.doc.slice(line_start, from);
                        let lead: String = before
                            .chars()
                            .take_while(|c| *c == ' ' || *c == '\t')
                            .collect();
                        raw_table
                            .split('\n')
                            .enumerate()
                            .map(|(idx, l)| {
                                if idx == 0 {
                                    l.to_owned()
                                } else {
                                    format!("{lead}{l}")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(ed.doc.eol)
                    };
                    // Use `cmd::paste` (`EditKind::Other`) so Ctrl+Z undoes just the table paste.
                    cmd::paste(&mut ed.doc, &table);
                    if needs_booktabs {
                        out.needs_package = Some("booktabs".into());
                    }
                    out.pasted_table = Some((from, table, t.clone()));
                }
                None => cmd::paste(&mut ed.doc, t),
            }
            ed.reveal = true;
            true
        }
        Event::Copy | Event::Cut => {
            let cut = matches!(e, Event::Cut);
            // An empty selection copies (or cuts) its whole line, as CodeMirror does.
            let lines = ed.doc.selection.ranges.iter().all(|r| r.is_empty());
            let text = if lines {
                ed.doc
                    .selection
                    .ranges
                    .iter()
                    .map(|r| ed.doc.line(ed.doc.line_of(r.head)) + "\n")
                    .collect::<String>()
            } else {
                ed.doc
                    .selection
                    .ranges
                    .iter()
                    .filter(|r| !r.is_empty())
                    .map(|r| ed.doc.slice(r.from(), r.to()))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            ed.linewise_clip = lines.then(|| text.clone());
            ui.ctx().copy_text(text);
            if cut {
                if lines {
                    cmd::delete_line(&mut ed.doc);
                } else {
                    // Only what was copied: an empty cursor among the selections cuts nothing.
                    let (c, sel) = ed.doc.change_by_range(|_, r| {
                        (
                            vec![super::buffer::Change::delete(r.from(), r.to())],
                            super::buffer::Range::cursor(r.from()),
                        )
                    });
                    ed.doc.apply(c, sel, super::buffer::EditKind::Delete);
                }
                ed.reveal = true;
            }
            true
        }
        Event::Ime(ime) => {
            match ime {
                egui::ImeEvent::Preedit { text, .. } => {
                    ed.preedit = (!text.is_empty()).then(|| text.clone())
                }
                egui::ImeEvent::Commit(text) => {
                    ed.preedit = None;
                    if !text.is_empty() {
                        insert_typed_text(ed, style, text);
                    }
                }
                egui::ImeEvent::DeleteSurrounding {
                    before_chars,
                    after_chars,
                } => {
                    let (b, a) = (*before_chars, *after_chars);
                    let (c, s) = ed.doc.change_by_range(|d, r| {
                        let from = r.head.saturating_sub(b);
                        let to = (r.head + a).min(d.len());
                        (
                            vec![super::buffer::Change::delete(from, to)],
                            Range::cursor(from),
                        )
                    });
                    ed.doc.apply(c, s, super::buffer::EditKind::Delete);
                }
                #[allow(deprecated)]
                egui::ImeEvent::Enabled | egui::ImeEvent::Disabled => ed.preedit = None,
            }
            true
        }
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => key_press(
            ui, ed, style, *key, *modifiers, geo, page, out, indent, None,
        ),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn key_press(
    ui: &Ui,
    ed: &mut Editor,
    style: &Style,
    key: Key,
    m: Modifiers,
    geo: &mut Geo,
    page: usize,
    out: &mut Output,
    indent: Indent,
    queued: Option<&str>,
) -> bool {
    let shift = m.shift;
    let modk = cmd_key(&m);
    let on = |id: &str| queued.map_or_else(|| shortcuts::pressed(id, m, key), |q| q == id);
    // The list is worked out after the frame's events; one computed before an edit earlier in
    // this frame holds positions of the old text, so it goes (and the key does its own work).
    if ed
        .completion
        .as_ref()
        .is_some_and(|c| c.key.0 != ed.doc.version)
    {
        ed.completion = None;
    }
    // completionKeymap: the open list takes plain arrows/Page keys, Enter, Tab and Escape.
    // Shift+Arrow / Shift+Enter remain free for text selection / plain newline (`BUG-122`), and
    // plain Tab accepts an open completion ahead of active snippet stops (`ED-2`).
    if let Some(c) = &mut ed.completion
        && !modk
        && !m.alt
        && !shift
    {
        match key {
            Key::ArrowDown => {
                return {
                    c.step(1);
                    true
                };
            }
            Key::ArrowUp => {
                return {
                    c.step(-1);
                    true
                };
            }
            Key::PageDown => {
                return {
                    c.step(6);
                    true
                };
            }
            Key::PageUp => {
                return {
                    c.step(-6);
                    true
                };
            }
            Key::Enter | Key::Tab => {
                let i = c.selected;
                accept(ed, i, style.indent, style.env_sync, out);
                return true;
            }
            Key::Escape => {
                ed.completion = None;
                ed.awaiting_server = None;
                return true;
            }
            _ => {}
        }
    }
    if ed.tex && m.ctrl && !m.alt && !shift && key == Key::Space {
        ed.complete_wanted = Some(true);
        return true;
    }
    // Smart Enter for TeX (`ED-7`, bypassed by Shift+Enter):
    // 1. close unclosed `\begin{X}`, 2. close standalone `\[`, 3. opt-in `\item` continuation
    //    (ahead of `{|}` so empty `\bibitem{|}` clears instead of expanding), 4. expand `{|}` / `\[|\]`.
    if ed.tex && key == Key::Enter && !modk && !m.alt && !shift {
        let handled = (style.env_sync && envs::close_environment(&mut ed.doc, style.indent))
            || (style.env_sync && cmd::close_display_math(&mut ed.doc, style.indent))
            || (style.auto_item && cmd::continue_list_item(&mut ed.doc, style.indent))
            || cmd::expand_pair_enter(&mut ed.doc, style.indent);
        if handled {
            return reveal(ed);
        }
    }
    let d = &mut ed.doc;
    let keep_goal = matches!(
        key,
        Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown
    ) && !m.alt;
    if !keep_goal {
        ed.goal_x = None;
    }
    // The formatting keys of TeX files come first (editor/shortcuts.ts formattingKeymap).
    if ed.tex {
        if on("bold") {
            cmd::toggle_wrap(d, "textbf");
            return reveal(ed);
        }
        if on("italic") {
            cmd::toggle_wrap(d, "textit");
            return reveal(ed);
        }
        if on("heading-down") && cmd::shift_heading(d, 1) {
            return reveal(ed);
        }
        if on("heading-up") && cmd::shift_heading(d, -1) {
            return reveal(ed);
        }
        if on("wrap-env") {
            out.wrap_environment = true;
            return true;
        }
        if on("next-problem") {
            out.next_problem = Some(1);
            return true;
        }
        if on("prev-problem") {
            out.next_problem = Some(-1);
            return true;
        }
    }
    if on("reindent") {
        cmd::reindent_lines(&mut ed.doc, indent);
        return reveal(ed);
    }
    for (id, forward) in [("next-todo", true), ("prev-todo", false)] {
        if on(id) {
            ed.next_todo(forward);
            return true;
        }
    }
    for (id, forward) in [("next-comment", true), ("prev-comment", false)] {
        if on(id) {
            ed.next_comment(forward);
            return true;
        }
    }
    if on("comment") {
        cmd::toggle_comment(d);
        return reveal(ed);
    }
    if on("sync") {
        let h = d.selection.main().head;
        let n = d.line_of(h);
        out.sync = Some((n + 1, h - d.line_start(n)));
        return true;
    }
    // The search keys (searchKeymap).
    if on("find") {
        ed.search = Some(Search::open(ed.search.take(), &ed.selected_text(), false));
        return true;
    }
    if on("goto-line") {
        ed.search = Some(Search::goto_line(ed.search.take()));
        return true;
    }
    if on("find-next") {
        search::find_next(ed, true);
        return true;
    }
    if on("find-prev") {
        search::find_next(ed, false);
        return true;
    }
    if on("select-all-matches") {
        search::select_all_matches(ed);
        return true;
    }
    if on("select-next") {
        cmd::select_next_occurrence(d);
        return reveal(ed);
    }
    // Go to definition / find references (texlab when ready, offline fallback in Workspace).
    let is_bib = ed.path.to_ascii_lowercase().ends_with(".bib");
    if (ed.tex || is_bib) && (on("definition") || on("references")) {
        let h = ed.doc.selection.main().head;
        let n = ed.doc.line_of(h);
        out.server_goto = Some((n, h - ed.doc.line_start(n), on("references")));
        return true;
    }
    // foldKeymap: fold or unfold at the cursor, and everything.
    if ed.tex && style.folding {
        if on("fold") {
            fold_at_cursor(ed);
            return reveal(ed);
        }
        if on("unfold") {
            let n = ed.doc.line_of(ed.doc.selection.main().head);
            if ed.folds.unfold_line(&ed.doc, n) {
                ed.folds_gen += 1;
            }
            return true;
        }
        if on("fold-all") {
            ed.folds.fold_all(&ed.doc);
            // Nested folds inside an outer one stay folded; the cursor's own block opens.
            let h = ed.doc.selection.main().head;
            ed.folds.reveal(h);
            ed.folds_gen += 1;
            return true;
        }
        if on("unfold-all") {
            ed.folds.0.clear();
            ed.folds_gen += 1;
            return true;
        }
    }
    let d = &mut ed.doc;
    // History.
    if on("undo") {
        d.undo();
        return reveal(ed);
    }
    if on("redo") {
        d.redo();
        return reveal(ed);
    }
    match key {
        Key::ArrowLeft | Key::ArrowRight => {
            let right = key == Key::ArrowRight;
            if MAC && m.mac_cmd {
                vertical_boundary(ed, geo, ui, right, shift);
            } else if (modk && !MAC) || (MAC && m.alt) || (!MAC && m.alt) {
                if right {
                    cmd::group_right(&mut ed.doc, shift)
                } else {
                    cmd::group_left(&mut ed.doc, shift)
                }
            } else if right {
                cmd::char_right(&mut ed.doc, shift);
            } else {
                cmd::char_left(&mut ed.doc, shift);
            }
            skip_folds(ed, right);
            reveal(ed)
        }
        Key::ArrowUp | Key::ArrowDown => {
            let down = key == Key::ArrowDown;
            if m.alt && modk {
                add_cursor_vertical(ed, geo, ui, down);
            } else if m.alt && shift {
                cmd::copy_lines(&mut ed.doc, down);
            } else if m.alt {
                cmd::move_lines(&mut ed.doc, down);
            } else if MAC && m.mac_cmd {
                if down {
                    cmd::doc_end(&mut ed.doc, shift)
                } else {
                    cmd::doc_start(&mut ed.doc, shift)
                }
            } else {
                move_vertical(ed, geo, ui, down, shift, 1);
            }
            reveal(ed)
        }
        Key::PageUp | Key::PageDown => {
            move_vertical(ed, geo, ui, key == Key::PageDown, shift, page);
            reveal(ed)
        }
        Key::Home if modk => {
            cmd::doc_start(&mut ed.doc, shift);
            reveal(ed)
        }
        Key::End if modk => {
            cmd::doc_end(&mut ed.doc, shift);
            reveal(ed)
        }
        Key::Home | Key::End => {
            vertical_boundary(ed, geo, ui, key == Key::End, shift);
            reveal(ed)
        }
        Key::Enter if !modk && !m.alt => {
            cmd::insert_newline_and_indent(&mut ed.doc, indent);
            reveal(ed)
        }
        Key::Backspace => {
            apply_delete(
                &mut ed.doc,
                false,
                MAC,
                m,
                indent,
                style.auto_close && ed.tex,
            );
            reveal(ed)
        }
        Key::Delete => {
            apply_delete(&mut ed.doc, true, MAC, m, indent, false);
            reveal(ed)
        }
        Key::A if modk && !shift && !m.alt => {
            cmd::select_all(&mut ed.doc);
            true
        }
        Key::Escape if ed.hover.is_some() => {
            ed.hover = None;
            true
        }
        Key::Escape if ed.snippet.is_some() => {
            ed.end_snippet();
            true
        }
        Key::Escape if ed.math_shown.is_some() => {
            ed.math_hidden = ed.math_shown.take();
            true
        }
        Key::Escape => {
            if ed.search.is_some() {
                ed.search = None;
            } else {
                cmd::simplify_selection(&mut ed.doc);
            }
            true
        }
        _ if on("select-line") => {
            cmd::select_line(&mut ed.doc);
            true
        }
        _ if on("delete-line") => {
            cmd::delete_line(&mut ed.doc);
            reveal(ed)
        }
        Key::Backslash if modk && shift => {
            cmd::cursor_matching_bracket(&mut ed.doc, false);
            reveal(ed)
        }
        Key::OpenBracket | Key::CloseBracket if modk && !shift => {
            // Outside TeX files (where they change heading levels): indentation.
            if key == Key::CloseBracket {
                cmd::indent_more(&mut ed.doc, indent)
            } else {
                cmd::indent_less(&mut ed.doc, indent)
            }
            reveal(ed)
        }
        Key::Tab if !modk && !m.alt && ed.snippet.is_some() => {
            // nextSnippetField / prevSnippetField: keep the snippet active on the last field so
            // Shift-Tab can step back; pressing Tab past the last field jumps to the exit stop (`ED-5`).
            let s = ed.snippet.as_mut().unwrap();
            if !shift && s.current + 1 >= s.fields.len() {
                let mut now = s.clone();
                now.map(&ed.doc.journal);
                let end = now.exit.unwrap_or_else(|| {
                    now.fields[s.current]
                        .first()
                        .map(|&(_, b)| b)
                        .unwrap_or_else(|| ed.doc.selection.main().to())
                });
                ed.snippet = None;
                ed.doc.selection = Selection::cursor(end.min(ed.doc.len()));
                ed.doc.break_group();
                return reveal(ed);
            }
            let next = if shift {
                s.current.checked_sub(1)
            } else {
                Some(s.current + 1)
            };
            if let Some(k) = next.filter(|k| *k < s.fields.len()) {
                s.current = k;
                // Edits earlier in this frame aren't in the fields yet (they are mapped once per
                // frame): a copy brought up to date picks the field.
                let mut now = s.clone();
                now.map(&ed.doc.journal);
                ed.doc.selection = now.select(k);
                ed.doc.break_group();
            }
            reveal(ed)
        }
        Key::Tab if !modk && !m.alt => {
            // indentWithTab: Tab indents the lines, Shift-Tab outdents them.
            if shift {
                cmd::indent_less(&mut ed.doc, indent)
            } else {
                cmd::indent_more(&mut ed.doc, indent)
            }
            reveal(ed)
        }
        _ => false,
    }
}

/// Ctrl-Shift-[: folds the innermost block that contains the cursor's line.
fn fold_at_cursor(ed: &mut Editor) {
    let n = ed.doc.line_of(ed.doc.selection.main().head);
    for k in (0..=n).rev() {
        if ed.folds.starting(&ed.doc, k).is_some() {
            continue;
        }
        if let Some((_, last)) = fold::fold_lines(&ed.doc, k)
            && (k == n || last >= n)
        {
            ed.toggle_fold(k);
            return;
        }
    }
}

/// Arrow keys step over a folded block instead of into it, like CodeMirror's atomic folds.
fn skip_folds(ed: &mut Editor, forward: bool) {
    let folds = ed.folds.0.clone();
    if folds.is_empty() {
        return;
    }
    let ranges: Vec<Range> = ed
        .doc
        .selection
        .ranges
        .iter()
        .map(
            |r| match folds.iter().find(|f| r.head > f.0 && r.head <= f.1) {
                Some(f) => {
                    // Forward lands at the start of the line after the fold.
                    let head = if forward {
                        (f.1 + 1).min(ed.doc.len())
                    } else {
                        f.0
                    };
                    if r.is_empty() {
                        Range::cursor(head)
                    } else {
                        Range::new(r.anchor, head)
                    }
                }
                None => *r,
            },
        )
        .collect();
    ed.doc.selection = Selection::normalized(ranges, ed.doc.selection.main);
}

/// Blocks with more rows than this preview only the caret's row.
const PREVIEW_ROWS: usize = 4;

/// The row a tall block previews instead of the whole block.
fn preview_row(span: &crate::writing::math::Span) -> Option<&crate::writing::math::Row> {
    span.row.as_ref().filter(|r| r.count > PREVIEW_ROWS)
}

/// `.cm-math-preview`: the formula above or below its anchor (`WR-2`, `WR-3`); on an error,
/// shows the last good render ONLY for the same `(span.from, span.display)` faded with the
/// prelude-adjusted error message underneath.
#[allow(clippy::too_many_arguments)]
fn math_preview(
    ui: &Ui,
    p: &Palette,
    ed: &mut Editor,
    span: &crate::writing::math::Span,
    anchor_x: f32,
    top_y: f32,
    bot_y: f32,
    visible: Rect,
    font_size: f32,
) {
    use crate::writing::render;
    let size = font_size * 1.1 * 1.21;
    let row = preview_row(span);
    let (primary_tex, fallback_tex) = match row {
        Some(r) => (r.tex.as_str(), None),
        None => span.render_input(),
    };
    let row_key = row.map_or(0, |r| r.index);
    let result = render::render_live(
        ui.ctx(),
        primary_tex,
        fallback_tex,
        span.display,
        size,
        p.ink,
    );
    if let Ok(m) = &result {
        ed.last_math = Some((span.from, span.display, row_key, m.clone()));
    }
    let fit = |sz: Vec2| render::fit_preview(sz, visible.size());
    let prev = ed
        .last_math
        .as_ref()
        .filter(|(from, disp, r, _)| *from == span.from && *disp == span.display && *r == row_key)
        .map(|(_, _, _, m)| m);
    // Above the block/line, or below it when there is no room (strictSide: false).
    let preview_h = match &result {
        Ok(m) => fit(m.size).y,
        Err(_) => prev.map_or(60.0, |m| fit(m.size).y + 20.0),
    };
    let h = preview_h + 22.0 + if row.is_some() { 18.0 } else { 0.0 };
    let above = top_y - 4.0 - h >= visible.top();
    let (pivot, pos) = if above {
        (
            egui::Align2::LEFT_BOTTOM,
            pos2(anchor_x - 14.0, top_y - 4.0),
        )
    } else {
        (egui::Align2::LEFT_TOP, pos2(anchor_x - 14.0, bot_y + 4.0))
    };
    egui::Area::new(egui::Id::unique("math-preview"))
        .order(egui::Order::Tooltip)
        .pivot(pivot)
        .fixed_pos(pos)
        .constrain_to(ui.ctx().content_rect().shrink(4.0))
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(crate::theme::R_LG)
                .shadow(p.shadow)
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_max_width(ui.ctx().content_rect().width() * 0.7);
                    if let Some(r) = row {
                        ui.label(
                            egui::RichText::new(format!("Row {} of {}", r.index, r.count))
                                .size(11.0)
                                .color(p.muted),
                        );
                    }
                    match &result {
                        Ok(m) => {
                            ui.image((m.texture.id(), fit(m.size)));
                        }
                        Err(e) => {
                            if let Some(old) = prev {
                                ui.add(
                                    egui::Image::new((old.texture.id(), fit(old.size)))
                                        .tint(Color32::from_white_alpha(115)),
                                );
                            }
                            ui.add_space(4.0);
                            // Still drawing is not a mistake in the formula.
                            ui.label(egui::RichText::new(e).font(FontId::monospace(12.0)).color(
                                if e == render::PENDING {
                                    p.muted
                                } else {
                                    p.error
                                },
                            ));
                        }
                    }
                });
        });
}

fn severity_color(s: Severity, p: &Palette) -> Color32 {
    match s {
        Severity::Error => p.error,
        Severity::Warning => p.warn,
        Severity::Info => Color32::from_gray(0x99),
    }
}

/// A wavy line from x0 to x1 around y, like `text-decoration-style: wavy`.
fn wavy(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    // The point list is owned by `Shape::line`, so it can't be reused; allocating it once at
    // its exact size avoids the growth reallocations (`E-25`).
    let steps = (((x1 - x0) / 2.0).floor() as usize).saturating_add(1);
    let mut pts = Vec::with_capacity(steps);
    let mut x = x0;
    let mut up = true;
    while x <= x1 {
        pts.push(pos2(x, if up { y - 1.2 } else { y + 1.2 }));
        x += 2.0;
        up = !up;
    }
    painter.add(egui::Shape::line(pts, Stroke::new(1.0, color)));
}

/// CodeMirror's lint markers: a red circle, a yellow triangle, a blue square.
fn lint_marker(painter: &egui::Painter, r: Rect, s: Severity) {
    let k = r.width() / 40.0;
    let at = |x: f32, y: f32| r.min + vec2(x * k, y * k);
    let stroke = |c: u32| {
        Stroke::new(
            6.0 * k,
            Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8),
        )
    };
    let fill = |c: u32| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    match s {
        Severity::Error => {
            painter.circle(r.center(), 15.0 * k, fill(0xff8877), stroke(0xff4433));
        }
        Severity::Warning => {
            painter.add(egui::Shape::convex_polygon(
                vec![at(20.0, 6.0), at(37.0, 35.0), at(3.0, 35.0)],
                fill(0xffee88),
                stroke(0xffdd77),
            ));
        }
        Severity::Info => {
            painter.add(egui::Shape::convex_polygon(
                vec![at(5.0, 5.0), at(35.0, 5.0), at(35.0, 35.0), at(5.0, 35.0)],
                fill(0xaaaaff),
                stroke(0x7777ee),
            ));
        }
    }
}

/// texlab's hover note (`.cm-lsp-hover-tooltip`) as plain text.
fn problem_tooltip_text(ui: &Ui, p: &Palette, at: Pos2, text: &str) {
    egui::Area::new(egui::Id::unique("lsp-hover"))
        .order(egui::Order::Tooltip)
        .fixed_pos(at)
        .constrain_to(ui.ctx().content_rect().shrink(4.0))
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(8)
                .shadow(p.shadow)
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.label(
                        egui::RichText::new(text.replace("```latex", "").replace("```", ""))
                            .color(p.ink),
                    );
                });
        });
}

/// `.cm-tooltip-lint`: each problem with a coloured bar on its left, plus optional LSP quick fixes.
fn problem_tooltip<'a>(
    ui: &Ui,
    p: &Palette,
    at: Pos2,
    list: impl Iterator<Item = &'a Problem>,
    actions: &[crate::lsp::CodeAction],
) -> Option<crate::lsp::CodeAction> {
    let list: Vec<&Problem> = list.collect();
    let mut picked: Option<crate::lsp::CodeAction> = None;
    egui::Area::new(egui::Id::unique("lint-tooltip"))
        .order(egui::Order::Tooltip)
        .fixed_pos(at)
        .constrain_to(ui.ctx().content_rect().shrink(4.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(8)
                .shadow(p.shadow)
                .show(ui, |ui| {
                    ui.set_max_width(480.0);
                    for pr in list {
                        let resp = egui::Frame::NONE
                            .inner_margin(egui::Margin {
                                left: 13,
                                right: 6,
                                top: 3,
                                bottom: 3,
                            })
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(&pr.message).color(p.ink))
                            })
                            .response;
                        let bar = Rect::from_min_size(resp.rect.min, vec2(5.0, resp.rect.height()));
                        let c = match pr.severity {
                            Severity::Error => Color32::from_rgb(0xdd, 0x11, 0x11),
                            Severity::Warning => Color32::from_rgb(0xff, 0xa5, 0x00),
                            Severity::Info => Color32::from_gray(0x99),
                        };
                        ui.painter().rect_filled(bar, 0, c);
                    }
                    if !actions.is_empty() {
                        egui::Frame::NONE
                            .inner_margin(egui::Margin {
                                left: 10,
                                right: 8,
                                top: 4,
                                bottom: 6,
                            })
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for a in actions {
                                        if crate::widgets::Button::new(&a.title)
                                            .size(crate::widgets::Size::Sm)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            picked = Some(a.clone());
                                        }
                                    }
                                });
                            });
                    }
                });
        });
    picked
}

/// Leading command prefix (`\cmd` or `cmd`, optional `*`) of a snippet immediately followed by `{` or `[`.
fn snippet_cmd_prefix(t: &str) -> Option<&str> {
    let lead_bs = usize::from(t.starts_with('\\'));
    let rest = &t[lead_bs..];
    let n = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
    if n == 0 {
        return None;
    }
    let star = usize::from(rest.as_bytes().get(n) == Some(&b'*'));
    let prefix_len = lead_bs + n + star;
    t[prefix_len..]
        .starts_with(['{', '['])
        .then_some(&t[..prefix_len])
}

/// Inserts completion `i` and closes the list (`\begin` opens the list of environments next).
fn accept(ed: &mut Editor, i: usize, indent: Indent, env_sync: bool, out: &mut Output) {
    let Some(c) = ed.completion.take() else {
        return;
    };
    ed.awaiting_server = None;
    let Some((it, _)) = c.items.into_iter().nth(i) else {
        return;
    };
    let head = ed.doc.selection.main().head;
    let to = it.to.max(head).min(ed.doc.len());
    // ED-2: brace-aware insertion — when `{` or `[` already immediately follows `to`, strip the
    // snippet's duplicate opening delimiters and insert just the bare command name.
    let next_ch = (to < ed.doc.len())
        .then(|| ed.doc.slice(to, to + 1).chars().next())
        .flatten();
    let has_following_delim = matches!(next_ch, Some('{' | '['));
    let stripped_cmd: Option<&str> = if has_following_delim
        && matches!(it.kind, complete::Kind::Function | complete::Kind::Keyword)
    {
        match &it.apply {
            Apply::Snippet(t) | Apply::LspSnippet(t) => snippet_cmd_prefix(t),
            Apply::Begin if next_ch == Some('{') => Some("\\begin"),
            Apply::Begin | Apply::Text(_) => None,
        }
    } else {
        None
    };
    if let Some(insert) = stripped_cmd {
        let insert = insert.to_owned();
        let at = it.from + insert.chars().count();
        ed.doc.apply(
            super::buffer::ChangeSet::new(vec![super::buffer::Change {
                from: it.from,
                to,
                insert,
            }]),
            Selection::cursor(at),
            super::buffer::EditKind::Other,
        );
    } else {
        match &it.apply {
            Apply::Snippet(t) => ed.apply_snippet(it.from, to, t, indent),
            Apply::LspSnippet(t) => ed.apply_lsp_snippet(it.from, to, t, indent),
            Apply::Text(t) => {
                // ED-2: preserve an active outer snippet when accepting plain text (e.g. a label
                // or citation key inside a snippet field).
                // ED-9: snapshot environment tokens before the edit so paired `\end{...}` syncs
                // in the same undo step when renaming an environment via autocomplete.
                let sync_toks = (ed.tex
                    && env_sync
                    && envs::near_token(&ed.doc, ed.doc.line_of(it.from.min(ed.doc.len()))))
                .then(|| envs::tokens(&ed.doc));
                let env_preserved_close = it.kind == complete::Kind::Class
                    && !t.starts_with('\\')
                    && !t.ends_with('}')
                    && next_ch == Some('}');
                let change = super::buffer::ChangeSet::new(vec![super::buffer::Change {
                    from: it.from,
                    to,
                    insert: t.clone(),
                }]);
                // UTF-8 safe char offset (`ED-9`): advance past preserved `}` on ENV completions.
                let at = it.from + t.chars().count() + usize::from(env_preserved_close);
                ed.doc.apply(
                    change.clone(),
                    Selection::cursor(at),
                    super::buffer::EditKind::Other,
                );
                if let Some(toks) = sync_toks
                    && let Some(p) = envs::paired_edit(&toks, &change, &ed.doc)
                {
                    ed.doc.apply_merged(p);
                }
            }
            Apply::Begin => {
                let t = "\\begin{";
                ed.doc.apply(
                    super::buffer::ChangeSet::new(vec![super::buffer::Change {
                        from: it.from,
                        to,
                        insert: t.into(),
                    }]),
                    Selection::cursor(it.from + t.chars().count()),
                    super::buffer::EditKind::Other,
                );
                ed.complete_wanted = Some(true);
            }
        }
    }
    ed.doc.break_group();
    ed.reveal = true;
    if it.pkg.is_some() {
        out.needs_package = it.pkg;
    }
}

/// A text edit without Ctrl/Alt (those are commands, not typing).
fn cmd_is_plain(e: &Event) -> bool {
    match e {
        Event::Key { modifiers, .. } => !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd,
        _ => true,
    }
}

fn reveal(ed: &mut Editor) -> bool {
    ed.reveal = true;
    true
}

/// Up/Down by visual rows, keeping the goal x across presses.
fn move_vertical(ed: &mut Editor, geo: &mut Geo, ui: &Ui, down: bool, extend: bool, times: usize) {
    let mut goal = ed.goal_x;
    let ranges: Vec<Range> = ed
        .doc
        .selection
        .ranges
        .iter()
        .map(|r| {
            // Without Shift, a selection first collapses to its edge in the direction of travel.
            let mut head = if !extend && !r.is_empty() {
                if down { r.to() } else { r.from() }
            } else {
                r.head
            };
            let mut g = goal;
            for _ in 0..times {
                let (h, x) = geo.vertical(ui, &ed.doc, head, down, g);
                head = h;
                g = Some(x);
            }
            goal = g;
            if extend {
                Range::new(r.anchor, head)
            } else {
                Range::cursor(head)
            }
        })
        .collect();
    ed.goal_x = goal;
    ed.doc.selection = Selection::normalized(ranges, ed.doc.selection.main);
    ed.doc.break_group();
}

/// Home/End: to the start or end of each cursor's visual row, then of its line (Home: indentation first).
fn vertical_boundary(ed: &mut Editor, geo: &mut Geo, ui: &Ui, forward: bool, extend: bool) {
    cmd::move_ranges(&mut ed.doc, extend, |d, r| {
        let (n, row, _) = geo.place(ui, d, r.head);
        let rows = geo.rows(ui, d, n);
        if rows > 1 {
            let target = if forward {
                geo.at(ui, d, n, row, 1e6)
            } else {
                geo.at(ui, d, n, row, -1e6)
            };
            if target != r.head && !(forward && row + 1 == rows) && !(!forward && row == 0) {
                return target;
            }
        }
        if forward {
            d.line_end(n)
        } else {
            let start = d.line_start(n);
            let text = d.line(n);
            let ws = text.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            let first = start + ws;
            if r.head == first { start } else { first }
        }
    });
}

/// Mod-Alt-Up/Down: another cursor a row above or below the main one.
fn add_cursor_vertical(ed: &mut Editor, geo: &mut Geo, ui: &Ui, down: bool) {
    let main = ed.doc.selection.main();
    let (h, _) = geo.vertical(ui, &ed.doc, main.head, down, None);
    if h == main.head {
        return;
    }
    let mut ranges = ed.doc.selection.ranges.clone();
    ranges.push(Range::cursor(h));
    let n = ranges.len() - 1;
    ed.doc.selection = Selection::normalized(ranges, n);
}

/// Highlighting, prose state, and line heights after whatever changed since the last frame: an
/// edit patches the lines it touched, anything else (a resize, folds, a new font) measures every
/// line again (`ED-10`, `WR-9`, `BUG-107`).
fn update_heights(ui: &Ui, ed: &mut Editor, lay: &Lay) {
    let (style, cw, text_w) = (lay.style, lay.cw, lay.text_w);
    sync_line_caches(ed);
    let edit = ed.pending_height_edit.take();
    update_widths(ed, lay.style.indent.tab_size(), edit);

    // Line heights, from the cache by text; a line is laid out only when it is new.
    let key = (
        text_w.to_bits(),
        style.font.size.to_bits(),
        style.wrap,
        style.line_height.to_bits(),
    );
    if ed.cache_key != key {
        ed.height_cache.clear();
        ed.height_order.clear();
        ed.measured_heights.clear();
        ed.cache_key = key;
    }
    if let Some((from, tail)) = edit {
        let n = ed.doc.line_count();
        let old = ed.heights.len();
        if from + tail <= n.min(old) {
            if n == old {
                for idx in from..n - tail {
                    ed.measured_heights.remove(&idx);
                }
            } else {
                let delta = n as isize - old as isize;
                let mut next = HashMap::with_capacity(ed.measured_heights.len());
                for (idx, val) in ed.measured_heights.drain() {
                    if idx < from {
                        next.insert(idx, val);
                    } else if idx >= old - tail {
                        next.insert((idx as isize + delta) as usize, val);
                    }
                }
                ed.measured_heights = next;
            }
        } else {
            ed.measured_heights.clear();
        }
    }
    let hkey = (ed.doc.version, key.0, key.1, key.2, key.3);
    // A long file's wrapped lines are guessed from their length rather than laid out: a resize
    // would otherwise lay out every one of them. Lines on screen are corrected as they are drawn
    // and remembered in `measured_heights` so subsequent re-measures keep them.
    let guess = ed.doc.line_count() > 1500;
    let measure = |cache: &mut HashMap<u64, f32>,
                   order: &mut std::collections::VecDeque<u64>,
                   measured: &HashMap<usize, (usize, f32)>,
                   doc: &super::buffer::Doc,
                   i: usize,
                   len: usize| {
        let w = len as f32 * cw;
        // Short lines can't wrap: no copy of the text and no layout needed.
        if !style.wrap || w <= text_w * 0.9 {
            style.line_height
        } else if guess {
            if let Some(&(m_len, h)) = measured.get(&i)
                && m_len == len
            {
                h
            } else {
                (w / text_w).ceil().max(1.0) * style.line_height
            }
        } else {
            let text = doc.line(i);
            let k = hash(&text);
            // Bounded FIFO: heights are cheap to re-measure, so a file with endless distinct
            // lines must not grow this forever (`E-17`).
            if !cache.contains_key(&k) {
                while cache.len() >= HEIGHT_CACHE_MAX {
                    match order.pop_front() {
                        Some(old) => {
                            cache.remove(&old);
                        }
                        None => {
                            cache.clear();
                        }
                    }
                }
                order.push_back(k);
            }
            *cache
                .entry(k)
                .or_insert_with(|| lay.layout(ui, &text, &[]).height)
        }
    };
    // After an edit only the lines between the change and the untouched end are measured again;
    // folds only force the whole pass when their ranges moved (`E-11`).
    if let Some((from, tail)) = edit
        && ed.heights_key.0 != u64::MAX
        && (
            ed.heights_key.1,
            ed.heights_key.2,
            ed.heights_key.3,
            ed.heights_key.4,
        ) == key
        && ed.heights_folds == ed.folds_gen
    {
        let (n, old) = (ed.doc.line_count(), ed.heights.len());
        if from + tail <= n.min(old) {
            if n == old {
                // Common case (typing/deleting within existing lines): update in place with zero Vec reallocations.
                if ed.hidden.len() != n {
                    Arc::make_mut(&mut ed.hidden).resize(n, false);
                }
                let mut any_changed = false;
                for i in from..n - tail {
                    // Folded lines keep their zero height (`E-11`).
                    let h = if ed.hidden[i] {
                        0.0
                    } else {
                        measure(
                            &mut ed.height_cache,
                            &mut ed.height_order,
                            &ed.measured_heights,
                            &ed.doc,
                            i,
                            ed.doc.line_len(i),
                        )
                    };
                    if (ed.heights[i] - h).abs() > f32::EPSILON {
                        ed.heights[i] = h;
                        any_changed = true;
                    }
                }
                if any_changed {
                    ed.tops_dirty = true;
                }
                ed.heights_key = hkey;
            } else if ed.folds.0.is_empty() {
                let kept = ed.heights.split_off(old - tail);
                ed.heights.truncate(from);
                for i in from..n - tail {
                    let h = measure(
                        &mut ed.height_cache,
                        &mut ed.height_order,
                        &ed.measured_heights,
                        &ed.doc,
                        i,
                        ed.doc.line_len(i),
                    );
                    ed.heights.push(h);
                }
                ed.heights.extend(kept);
                let hidden = Arc::make_mut(&mut ed.hidden);
                hidden.clear();
                hidden.resize(n, false);
                ed.tops_dirty = true;
                ed.heights_key = hkey;
            }
        }
    }
    if ed.heights_key != hkey
        || ed.heights.len() != ed.doc.line_count()
        || ed.heights_folds != ed.folds_gen
    {
        ed.hidden = Arc::new(ed.folds.hidden(&ed.doc));
        ed.heights_folds = ed.folds_gen;
        ed.heights.clear();
        for (i, len) in ed.doc.line_lens().enumerate() {
            let h = if ed.hidden[i] {
                0.0
            } else {
                measure(
                    &mut ed.height_cache,
                    &mut ed.height_order,
                    &ed.measured_heights,
                    &ed.doc,
                    i,
                    len,
                )
            };
            ed.heights.push(h);
        }
        ed.heights_key = hkey;
        ed.tops_dirty = true;
    }
}

/// Marks an edit made from outside (a toolbar button) as its own undo step and shows its cursor.
pub fn after_command(ed: &mut Editor) {
    ed.doc.break_group();
    ed.reveal = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;
    use crate::theme;
    use egui_kittest::kittest::{NodeT, Queryable};

    #[test]
    fn todos_and_comments_are_stepped_through_and_wrap_around() {
        let mut ed = Editor::new("a\n% TODO one\nb\n\\todo{two}\nc\n", true);
        let line = |ed: &Editor| ed.doc.line_of(ed.doc.selection.main().head);
        assert!(ed.next_todo(true));
        assert_eq!(line(&ed), 1);
        ed.next_todo(true);
        assert_eq!(line(&ed), 3);
        ed.next_todo(true);
        assert_eq!(line(&ed), 1, "wraps to the first");
        ed.next_todo(false);
        assert_eq!(line(&ed), 3, "and back to the last");
        ed.comments = vec![
            CommentMark {
                id: "x".into(),
                from: 0,
                to: 1,
                active: false,
            },
            CommentMark {
                id: "y".into(),
                from: 13,
                to: 14,
                active: true,
            },
        ];
        // BUG-036: both active and inactive open comments are visited by next_comment.
        ed.doc.selection = Selection::cursor(2);
        assert!(ed.next_comment(true));
        assert_eq!(ed.doc.selection.main(), Range::new(13, 14));
        assert!(ed.next_comment(true));
        assert_eq!(ed.doc.selection.main(), Range::new(0, 1));
        assert!(!Editor::new("none", true).next_todo(true));
    }

    #[test]
    fn heights_after_an_edit_match_measuring_every_line() {
        // Short lines and lines long enough to wrap, so the heights differ.
        let text: String = (0..200)
            .map(|i| {
                if i % 7 == 0 {
                    format!("{i} {}\n", "a long line that wraps ".repeat(8))
                } else {
                    format!("{i}\n")
                }
            })
            .collect();
        let mut h = harness(Editor::new(&text, true), [420.0, 300.0]);
        h.run();
        let edit = |h: &mut egui_kittest::Harness<'static, Editor>, at: usize, s: &str| {
            let ed = h.state_mut();
            ed.doc.selection = Selection::cursor(ed.doc.line_start(at));
            crate::editor::commands::insert_text(&mut ed.doc, s);
        };
        edit(&mut h, 50, &format!("new\n{}\n", "wraps too ".repeat(30)));
        edit(&mut h, 120, "x");
        h.run();
        edit(&mut h, 10, "");
        let ed = h.state_mut();
        let s = ed.doc.line_start(9);
        ed.doc.selection = Selection::single(Range::new(s, s + 4));
        crate::editor::commands::insert_text(&mut ed.doc, "joined");
        h.run();
        h.state_mut().doc.undo();
        h.run();
        let patched = h.state().heights.clone();
        h.state_mut().heights_key.0 = u64::MAX;
        h.run();
        assert_eq!(patched, h.state().heights, "same as measuring every line");
        assert_eq!(patched.len(), h.state().doc.line_count());
    }

    pub fn style() -> Style {
        Style {
            font: FontId::monospace(13.0),
            line_height: 13.0 * 1.65,
            indent: Indent::Spaces(4),
            wrap: true,
            auto_close: true,
            auto_item: false,
            folding: true,
            env_sync: true,
            autocomplete: true,
            math_preview: true,
            focus: false,
            line_numbers: true,
        }
    }

    /// Cut with a selection and an empty cursor took out a character the clipboard never got.
    fn wrapped_harness(text: &str, caret: usize) -> egui_kittest::Harness<'static, Editor> {
        editor_harness(text, caret, true)
    }

    #[test]
    fn lines_are_laid_out_again_after_the_font_atlas_is_wiped() {
        let mut h = editor_harness("\\section{Intro}\nSome text.\n", 0, false);
        let before: Vec<Arc<Galley>> = h
            .state()
            .line_layouts
            .values()
            .map(|l| Arc::clone(&l.layout.galley))
            .collect();
        assert!(!before.is_empty(), "the visible lines are cached");
        // New text options make epaint wipe its glyph atlas (switching theme does this).
        h.ctx.all_styles_mut(|s| {
            s.visuals.text_options.font_hinting = !s.visuals.text_options.font_hinting;
        });
        h.run();
        let after = &h.state().line_layouts;
        assert!(
            !after.is_empty()
                && after
                    .values()
                    .all(|l| before.iter().all(|b| !Arc::ptr_eq(b, &l.layout.galley))),
            "galleys from before the wipe point at glyphs that are gone"
        );
    }

    #[test]
    fn an_edit_elsewhere_keeps_a_lines_layout() {
        // E-01: the layout cache is per line, not per document version.
        let mut h = editor_harness("\\section{Intro}\nSome text.\nMore text.\n", 0, false);
        h.run();
        let before = h
            .state()
            .line_layouts
            .get(&2)
            .map(|e| Arc::clone(&e.layout.galley))
            .expect("line 2 is laid out and cached");
        h.state_mut().doc.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change::insert(
                0, "x",
            )]),
            Selection::cursor(1),
            super::super::buffer::EditKind::Input,
        );
        h.run();
        let after = h
            .state()
            .line_layouts
            .get(&2)
            .map(|e| Arc::clone(&e.layout.galley))
            .expect("line 2 is still cached");
        assert!(
            Arc::ptr_eq(&before, &after),
            "an edit on line 0 must not re-shape line 2"
        );
    }

    #[test]
    fn the_widest_line_follows_edits_both_ways() {
        // E-10: the per-line column cache is patched, and its max still shrinks on deletion.
        let mut h = editor_harness("short\na much longer line\n", 0, false);
        h.run();
        assert_eq!(h.state().widest_cols, "a much longer line".len());
        let edit = |h: &mut egui_kittest::Harness<'static, Editor>, from, to, text: &str| {
            h.state_mut().doc.apply(
                super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
                    from,
                    to,
                    insert: text.into(),
                }]),
                Selection::cursor(from + text.chars().count()),
                super::super::buffer::EditKind::Input,
            );
            h.run();
        };
        edit(&mut h, 0, 5, "even longer than that line!");
        assert_eq!(h.state().widest_cols, "even longer than that line!".len());
        edit(&mut h, 0, "even longer than that line!".len(), "x");
        assert_eq!(
            h.state().widest_cols,
            "a much longer line".len(),
            "shrinks when the widest line is deleted"
        );
    }

    fn editor_harness(
        text: &str,
        caret: usize,
        wrap: bool,
    ) -> egui_kittest::Harness<'static, Editor> {
        let mut ed = Editor::new(text, true);
        ed.doc.selection = Selection::cursor(caret);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([300.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &Style { wrap, ..style() },
                        egui::Id::unique("ed"),
                        "Editor",
                        &Lookups::default(),
                        &mut crate::writing::Checks::default(),
                    );
                },
                ed,
            );
        h.run();
        h.get_by_label("Editor").focus();
        h.run();
        h
    }

    #[test]
    fn right_click_keeps_the_selection_and_offers_cut_copy_paste() {
        let text = "word word word\n".repeat(30);
        let mut h = wrapped_harness(&text, 0);
        h.state_mut().doc.selection = Selection::single(Range::new(0, text.chars().count()));
        h.run();
        h.get_by_label("Editor").click_secondary();
        h.run();
        assert_eq!(
            h.state().doc.selection.main(),
            Range::new(0, text.chars().count())
        );
        assert!(h.state().spell_menu.is_some());
        assert!(h.query_by_label("Cut").is_some() && h.query_by_label("Paste").is_some());
    }

    #[test]
    fn without_wrapping_long_lines_scroll_sideways_to_the_caret() {
        let line = "x".repeat(400);
        let mut h = editor_harness(&format!("{line}\nshort"), 0, false);
        h.key_press(egui::Key::End);
        h.run();
        h.run();
        assert!(h.state().scroll_x > 1000.0, "{}", h.state().scroll_x);
        h.key_press(egui::Key::Home);
        h.run();
        h.run();
        assert_eq!(h.state().scroll_x, 0.0);
    }

    #[test]
    fn down_walks_the_rows_of_a_wrapped_paragraph() {
        let para = "word ".repeat(120);
        let mut h = wrapped_harness(&format!("{para}\nend"), 0);
        h.key_press(egui::Key::ArrowDown);
        h.run();
        let first = h.state().doc.selection.main().head;
        h.key_press(egui::Key::ArrowDown);
        h.run();
        let second = h.state().doc.selection.main().head;
        assert!(
            first > 0 && second > first && second < para.len(),
            "{first} {second}"
        );
    }

    #[test]
    fn typing_in_a_wrapped_paragraph_keeps_the_view_still() {
        let para = "word ".repeat(400);
        let text = format!("{para}\n{}", "line\n".repeat(40));
        // The caret halfway through the paragraph, scrolled into view.
        let mut h = wrapped_harness(&text, 1000);
        h.state_mut().reveal = true;
        h.run();
        let before = h.state().scroll_y;
        assert!(before > 0.0);
        h.get_by_label("Editor").type_text("x");
        h.run();
        assert_eq!(h.state().scroll_y, before);
    }

    #[test]
    fn cut_takes_out_only_what_it_copies() {
        let mut ed = Editor::new("abcdef\nghij\n", true);
        ed.doc.selection = Selection::normalized(vec![Range::new(0, 2), Range::cursor(8)], 0);
        let mut h = harness(ed, [620.0, 300.0]);
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        {
            let ed = h.state_mut();
            ed.doc.selection = Selection::normalized(vec![Range::new(0, 2), Range::cursor(8)], 0);
        }
        h.event(egui::Event::Cut);
        h.run();
        assert_eq!(h.state().doc.text(), "cdef\nghij\n");
    }

    #[test]
    fn a_whole_line_copied_without_a_selection_pastes_above_the_cursor_line() {
        let mut h = harness(Editor::new("foobar\nnext\n", true), [620.0, 300.0]);
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        h.state_mut().doc.selection = Selection::cursor(3);
        h.event(egui::Event::Copy);
        h.run();
        h.event(egui::Event::Paste("foobar\n".into()));
        h.run();
        assert_eq!(h.state().doc.text(), "foobar\nfoobar\nnext\n");
        assert_eq!(
            h.state().doc.selection.main().head,
            10,
            "caret stays on its text"
        );
        // Other text still goes in at the cursor.
        h.event(egui::Event::Paste("x\n".into()));
        h.run();
        assert_eq!(h.state().doc.text(), "foobar\nfoox\nbar\nnext\n");
    }

    #[test]
    fn draws_and_takes_typing() {
        let text = include_str!("../../../../tests/fixtures/article/main.tex");
        let mut ed = Editor::new(text, true);
        ed.doc.selection = Selection::cursor(0);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([620.0, 420.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .wgpu()
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed"),
                        "Editor",
                        &Lookups::default(),
                        &mut crate::writing::Checks::default(),
                    );
                },
                ed,
            );
        h.run();
        let _ = testing::WINDOW;
        h.get_by_label("Editor").click();
        h.run();
        h.get_by_label("Editor").type_text("% hello");
        h.run();
        assert!(h.state().doc.text().contains("% hello"));
        h.snapshot("editor-alone");
    }

    #[test]
    fn folded_blocks_hide_their_lines_and_arrows_step_over_them() {
        let text = "\\section{One}\nfirst\nsecond\n\\section{Two}\n\\begin{itemize}\n  \\item a\n  \\item b\n\\end{itemize}\n% a\n% b";
        let mut ed = Editor::new(text, true);
        ed.toggle_fold(0);
        assert_eq!(ed.folds.lines(&ed.doc), [1]);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 300.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .wgpu()
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed"),
                        "Editor",
                        &Lookups::default(),
                        &mut crate::writing::Checks::default(),
                    );
                },
                ed,
            );
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        // From the end of line 1, Right goes past the folded lines to the next section.
        h.state_mut().doc.selection = Selection::cursor(13);
        h.key_press(egui::Key::ArrowRight);
        h.run();
        let head = h.state().doc.selection.main().head;
        assert_eq!(
            h.state().doc.line_of(head),
            3,
            "the cursor skips the hidden lines"
        );
        h.key_press(egui::Key::ArrowUp);
        h.run();
        assert_eq!(
            h.state().doc.line_of(h.state().doc.selection.main().head),
            0,
            "Up steps over them too"
        );
        assert_eq!(h.state().folds.lines(&h.state().doc), [1], "still folded");
        h.snapshot("editor-folded");
    }

    fn harness(ed: Editor, size: [f32; 2]) -> egui_kittest::Harness<'static, Editor> {
        harness_with(ed, size, Lookups::default())
    }

    fn harness_with(
        ed: Editor,
        size: [f32; 2],
        look: Lookups,
    ) -> egui_kittest::Harness<'static, Editor> {
        let p = theme::LIGHT;
        egui_kittest::Harness::builder()
            .with_max_steps(16)
            .with_size(size)
            .with_context_setup(move |ctx| {
                ctx.add_font_provider(std::sync::Arc::new(
                    egui_system_font_provider::SystemFontProvider::new(),
                ));
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .wgpu()
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed"),
                        "Editor",
                        &look,
                        &mut crate::writing::Checks::default(),
                    );
                },
                ed,
            )
    }

    /// Here about 10 ms and 80 ms; measuring every line again on each keystroke took 180 ms.
    const TYPING_MS: f64 = 50.0;
    /// A command's suggestions and an environment's name scan the whole file once a key: here
    /// about 45 ms (from 120 and 230 before the scan borrowed the rope's lines).
    const SCANNING_MS: f64 = 200.0;
    const RESIZING_MS: f64 = 300.0;

    /// A thesis-sized file: typing in its middle and resizing the window stay quick. The limits
    /// are for an unoptimised test build on a slow CI machine; a release build is ~10 times faster.
    /// Timed, so it runs alone (ci.yml), not beside the other tests:
    /// `cargo test -p lemmata-app -- --ignored --test-threads=1 stay_fast`
    #[test]
    #[ignore]
    fn typing_and_resizing_in_a_20000_line_file_stay_fast() {
        let text: String = (0..20_000)
            .map(|i| match i % 10 {
                0 => format!("\\section{{Part {i}}}\\label{{s{i}}}\n"),
                3 => format!(
                    "{}\n",
                    "A paragraph long enough to wrap around the editor. ".repeat(4)
                ),
                6 => format!("$x_{i} = \\frac{{a}}{{b}}$ % note\n"),
                8 => "\\begin{itemize}\\item a\\end{itemize}\n".to_owned(),
                _ => format!("Line {i} of text.\n"),
            })
            .collect();
        let mut ed = Editor::new(&text, true);
        ed.center_line = Some(10_000);
        let mut h = harness(ed, [900.0, 700.0]);
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        let at = h.state().doc.line_start(10_000);
        h.state_mut().doc.selection = Selection::cursor(at);
        h.run();
        let frame = |h: &mut egui_kittest::Harness<'static, Editor>| {
            let t = std::time::Instant::now();
            h.step();
            t.elapsed()
        };
        let mut typing: Vec<_> = (0..30)
            .map(|_| {
                h.get_by_label("Editor").type_text("x");
                frame(&mut h)
            })
            .collect();
        typing.sort();
        // A command being typed (the suggestions list), then an environment's name (its \end follows).
        let mut commands: Vec<_> = (0..10)
            .map(|_| {
                h.get_by_label("Editor").type_text("\\s");
                frame(&mut h)
            })
            .collect();
        commands.sort();
        let env = h.state().doc.line_start(10_008) + "\\begin{item".len();
        h.state_mut().doc.selection = Selection::cursor(env);
        h.run();
        let mut renaming: Vec<_> = (0..10)
            .map(|_| {
                h.get_by_label("Editor").type_text("z");
                frame(&mut h)
            })
            .collect();
        renaming.sort();
        let mut resizing: Vec<_> = (0..10)
            .map(|i| {
                h.set_size(egui::vec2(900.0 - 20.0 * i as f32, 700.0));
                frame(&mut h)
            })
            .collect();
        resizing.sort();
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        eprintln!(
            "20k lines: typing median {:.1} ms, max {:.1} ms; resizing median {:.1} ms, max {:.1} ms",
            ms(typing[15]),
            ms(typing[29]),
            ms(resizing[5]),
            ms(resizing[9])
        );
        eprintln!(
            "20k lines: a command median {:.1} ms; an environment's name median {:.1} ms",
            ms(commands[5]),
            ms(renaming[5])
        );
        assert!(
            h.state()
                .doc
                .line(10_008)
                .ends_with("\\end{itemzzzzzzzzzzize}"),
            "the \\end followed"
        );
        assert!(h.state().doc.line(10_000).starts_with("xxx"));
        assert!(ms(typing[15]) < TYPING_MS, "typing: {typing:?}");
        assert!(ms(commands[5]) < SCANNING_MS, "commands: {commands:?}");
        assert!(ms(renaming[5]) < SCANNING_MS, "renaming: {renaming:?}");
        assert!(ms(resizing[5]) < RESIZING_MS, "resizing: {resizing:?}");

        // Warm highlighter states past line 15,000 so the converging jump tests true O(1)
        // convergence rather than cold-cache catch-up (`ED-10`).
        h.state_mut().center_line = Some(15_000);
        for _ in 0..40 {
            h.step();
            if !h.state().hl.needs_repaint() {
                break;
            }
        }
        assert!(
            !h.state().hl.needs_repaint(),
            "highlighter must converge after initial jump to 15k"
        );
        h.state_mut().center_line = Some(50);
        h.step();

        // Converging 15k-line jump (`ED-10`): edit plain prose at line 50, jump to line 15,000.
        let line50 = h.state().doc.line_start(50);
        h.state_mut().doc.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
                from: line50,
                to: line50,
                insert: "edited ".into(),
            }]),
            Selection::cursor(line50 + 7),
            super::super::buffer::EditKind::Input,
        );
        h.state_mut().center_line = Some(15_000);
        let conv_jump = frame(&mut h);
        assert!(
            !h.state().hl.needs_repaint(),
            "converging edit at line 50 must keep line 15,000 converged without catch-up"
        );

        // Non-converging 15k-line jump (`ED-10`): open `\begin{verbatim}` at line 50, jump to 15,000.
        let line50_b = h.state().doc.line_start(50);
        h.state_mut().doc.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
                from: line50_b,
                to: line50_b,
                insert: "\\begin{verbatim}\n".into(),
            }]),
            Selection::cursor(line50_b),
            super::super::buffer::EditKind::Input,
        );
        h.state_mut().center_line = Some(15_000);
        let nonconv_jump = frame(&mut h);
        assert!(
            h.state().hl.needs_repaint(),
            "non-converging 15k-line verbatim edit must defer catch-up instead of stalling"
        );

        // 20k-line O(N) `fold_all` (`ED-12`).
        let fold_t = std::time::Instant::now();
        {
            let ed = h.state_mut();
            ed.folds.fold_all(&ed.doc);
        }
        let fold_elapsed = fold_t.elapsed();

        // 20k-line viewport grammar extraction (`WR-9`, `BUG-114`).
        let gram_t = std::time::Instant::now();
        let paras = crate::writing::grammar::paragraphs_in_range(
            &h.state().doc,
            14_940,
            15_090,
            lemmata_project::prose::State::default(),
        );
        let gram_elapsed = gram_t.elapsed();

        eprintln!(
            "20k lines extra: conv_jump {:.1} ms, nonconv_jump {:.1} ms, fold_all {:.1} ms, viewport_grammar {:.2} ms ({} paras)",
            ms(conv_jump),
            ms(nonconv_jump),
            ms(fold_elapsed),
            ms(gram_elapsed),
            paras.len()
        );
        let jump_limit = if cfg!(debug_assertions) {
            SCANNING_MS
        } else {
            16.0
        };
        let fold_limit = if cfg!(debug_assertions) {
            SCANNING_MS
        } else {
            16.0
        };
        let gram_limit = if cfg!(debug_assertions) { 15.0 } else { 2.0 };
        assert!(
            ms(conv_jump) < jump_limit,
            "converging jump too slow: {:.1} ms",
            ms(conv_jump)
        );
        assert!(
            ms(nonconv_jump) < jump_limit,
            "non-converging jump too slow: {:.1} ms",
            ms(nonconv_jump)
        );
        assert!(
            ms(fold_elapsed) < fold_limit,
            "20k fold_all too slow: {:.1} ms",
            ms(fold_elapsed)
        );
        assert!(
            ms(gram_elapsed) < gram_limit,
            "viewport grammar too slow: {:.2} ms",
            ms(gram_elapsed)
        );
    }

    /// A shortcut's command from the palette does what its keys do.
    #[test]
    fn a_queued_command_runs_as_its_keys_would() {
        let mut h = harness(Editor::new("one two", true), [560.0, 420.0]);
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        h.state_mut().doc.selection = Selection::single(Range::new(4, 7));
        h.state_mut().queued = Some("bold");
        h.run();
        assert_eq!(h.state().doc.text(), "one \\textbf{two}");
        assert!(h.state().queued.is_none());
        h.state_mut().queued = Some("goto-line");
        h.run();
        assert!(h.state().search.as_ref().is_some_and(|s| s.goto.is_some()));
    }

    #[test]
    fn the_suggestions_scroll_with_the_wheel_and_their_bar() {
        let mut h = harness(
            Editor::new("\\begin{document}\n\n\\end{document}", true),
            [560.0, 420.0],
        );
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        h.state_mut().doc.selection = Selection::cursor(17);
        h.get_by_label("Editor").type_text("\\s");
        h.run();
        let n = h.state().completion.as_ref().map_or(0, |c| c.items.len());
        assert!(n > 6, "enough suggestions to scroll: {n}");
        let list = h.get_by_label("Suggestions").rect();
        let top =
            |h: &egui_kittest::Harness<'static, Editor>| h.state().completion.as_ref().unwrap().top;
        // A touchpad: a few points at a time, which must add up to whole rows.
        h.hover_at(list.center());
        for _ in 0..12 {
            h.input_mut().events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -6.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
                source: egui::MouseWheelSource::Trackpad,
            });
            h.run();
        }
        let after_wheel = top(&h);
        assert!(after_wheel > 0, "the wheel scrolled the list");
        // Dragging the bar to the bottom shows the last rows.
        let bar = egui::pos2(list.right() - 3.5, list.top() + 4.0);
        h.drag_at(bar);
        h.run();
        h.hover_at(egui::pos2(bar.x, list.bottom() + 40.0));
        h.run();
        h.drop_at(egui::pos2(bar.x, list.bottom() + 40.0));
        h.run();
        assert_eq!(top(&h), n - 6, "dragged to the end");
    }

    #[test]
    fn typing_a_minted_block_key_by_key_and_enter_adds_its_end() {
        for keys in ["\\begin{minted}{python}", "\\begin{minted}{python"] {
            let mut h = harness(Editor::new("", true), [560.0, 320.0]);
            h.run();
            h.get_by_label("Editor").click();
            h.run();
            // One key at a time, as typed: braces close themselves and popups open.
            for c in keys.chars() {
                h.get_by_label("Editor").type_text(&c.to_string());
                h.run();
            }
            // The language list may be open: Enter picks python, a second Enter is the new line.
            if h.state().completion.is_some() {
                h.key_press(egui::Key::Enter);
                h.run();
            }
            h.key_press(egui::Key::Enter);
            h.run();
            let text = h.state().doc.text();
            assert!(
                text.starts_with("\\begin{minted}{python}\n") && text.ends_with("\n\\end{minted}"),
                "{keys}: {text:?}"
            );
        }
    }

    #[test]
    fn typing_a_command_offers_completions_and_enter_inserts_a_snippet() {
        let mut h = harness(
            Editor::new("\\begin{document}\n\n\\end{document}", true),
            [560.0, 320.0],
        );
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        h.state_mut().doc.selection = Selection::cursor(17);
        h.get_by_label("Editor").type_text("\\subsec");
        h.run();
        let first = h
            .state()
            .completion
            .as_ref()
            .map(|c| c.items[0].0.label.clone());
        assert_eq!(first.as_deref(), Some("\\subsection"));
        let blink = h.state().last_activity;
        h.state_mut().last_activity = f64::NEG_INFINITY;
        h.step();
        h.run();
        h.snapshot("completion");
        h.state_mut().last_activity = blink;
        h.key_press(egui::Key::Enter);
        h.run();
        let ed = h.state();
        assert_eq!(ed.doc.line(1), "\\subsection{}");
        assert_eq!(
            ed.doc.selection.main().head,
            17 + 12,
            "the cursor is in the braces"
        );
        assert!(ed.completion.is_none());
        // \begin{ite + Enter: the whole environment, its \end and the cursor on the item.
        h.state_mut().doc.selection = Selection::cursor(h.state().doc.line_end(1));
        h.key_press(egui::Key::Escape);
        h.run();
        h.key_press(egui::Key::End);
        h.key_press(egui::Key::Enter);
        h.run();
        h.get_by_label("Editor").type_text("\\begin{ite");
        h.run();
        assert_eq!(
            h.state()
                .completion
                .as_ref()
                .map(|c| c.items[0].0.label.clone())
                .as_deref(),
            Some("itemize")
        );
        h.key_press(egui::Key::Enter);
        h.run();
        let text = h.state().doc.text();
        assert!(
            text.contains("\\begin{itemize}\n    \\item \n\\end{itemize}"),
            "{text}"
        );
        // Renaming the \begin renames the \end.
        h.get_by_label("Editor").type_text("x");
        h.run();
        assert!(h.state().doc.text().contains("\\item x"));
    }

    #[test]
    fn maths_is_previewed_and_completed_with_glyphs() {
        crate::writing::render::set_macros(Default::default());
        let text = "Energy $E = \\frac{m}{2} v^2 + \\sqrt{x}$ here.\n\nNext $x = \\";
        let mut h = harness(Editor::new(text, true), [560.0, 320.0]);
        h.run();
        h.get_by_label("Editor").click();
        h.run();
        h.state_mut().doc.selection = Selection::cursor(14);
        h.run();
        h.run();
        let start = std::time::Instant::now();
        while h
            .state()
            .last_math
            .as_ref()
            .is_none_or(|(_, _, _, m)| m.size.x < 80.0)
        {
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
            h.step();
        }
        let blink = h.state().last_activity;
        h.state_mut().last_activity = f64::INFINITY;
        h.step();
        h.snapshot("math-preview");
        h.state_mut().last_activity = blink;
        // \al in maths: \alpha first, with its glyph.
        let end = h.state().doc.len();
        h.state_mut().doc.selection = Selection::cursor(end);
        h.get_by_label("Editor").type_text("al");
        h.run();
        let top: Vec<String> = h
            .state()
            .completion
            .as_ref()
            .unwrap()
            .items
            .iter()
            .take(3)
            .map(|i| i.0.label.clone())
            .collect();
        assert!(top.contains(&"\\alpha".to_owned()), "{top:?}");
        let formulas: Vec<String> = h
            .state()
            .completion
            .as_ref()
            .unwrap()
            .items
            .iter()
            .take(6)
            .map(|item| item.0.preview.clone().unwrap())
            .collect();
        let start = std::time::Instant::now();
        loop {
            let pending = formulas.iter().any(|tex| {
                crate::writing::render::render(
                    &h.ctx,
                    tex,
                    false,
                    15.0 * 0.95 * 1.21,
                    theme::LIGHT.ink,
                )
                .is_err()
            });
            if !pending {
                break;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(10));
            std::thread::sleep(std::time::Duration::from_millis(10));
            h.step();
        }
        h.state_mut().last_activity = f64::NEG_INFINITY;
        h.step();
        h.run();
        h.snapshot_options(
            "completion-maths",
            &egui_kittest::SnapshotOptions::new().max_failed_pixels(
                egui_kittest::OsThreshold::new(100)
                    .macos(2000)
                    .windows(2000),
            ),
        );
    }

    #[test]
    fn resting_on_an_input_shows_its_first_lines() {
        let fixture =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article");
        let look = Lookups {
            files: vec!["chapters/method.tex".into(), "main.tex".into()],
            root: fixture,
            ..Default::default()
        };
        let mut h = harness_with(
            Editor::new("Intro.\n\\input{chapters/method}\n", true),
            [560.0, 320.0],
            look,
        );
        h.run();
        // Over "method" on line 2.
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(pos2(200.0, 12.0 + 21.45 * 1.5)));
        h.run();
        // The card comes after resting 300 ms; a loaded runner can take longer than one wait.
        let start = std::time::Instant::now();
        while h.state().hover.is_none() && start.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(50));
            h.run();
        }
        assert!(h.state().hover.is_some(), "the card shows");
        // Wait for the background `\input` preview reader to finish before snapshotting.
        let load_start = std::time::Instant::now();
        loop {
            h.run();
            if h.query_by_label("Loading preview…").is_none()
                || load_start.elapsed() >= std::time::Duration::from_secs(5)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        h.run();
        h.snapshot("hover-input");
    }

    #[test]
    fn editor_publishes_its_value_and_main_selection() {
        let mut h = harness(Editor::new("é\nbeta", true), [560.0, 320.0]);
        h.state_mut().doc.selection = Selection::single(Range::new(4, 1));
        h.run();
        let node = h.get_by_label("Editor").accesskit_node();
        assert_eq!(node.value(), Some("é\nbeta".to_owned()));
        let selection = node.text_selection().expect("the selection is published");
        assert_eq!(selection.start().to_raw().character_index, 1);
        assert_eq!(selection.end().to_raw().character_index, 4);
    }

    #[test]
    fn editor_accessibility_reuses_unchanged_snapshots() {
        let mut h = harness(Editor::new("é\nbeta", true), [560.0, 320.0]);
        h.run();
        ACCESSKIT_TEXT_CONVERSIONS.with(|n| n.set(0));
        ACCESSKIT_LENGTH_CONSTRUCTIONS.with(|n| n.set(0));
        for _ in 0..100 {
            h.step();
        }
        assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 0);
        assert_eq!(ACCESSKIT_LENGTH_CONSTRUCTIONS.with(std::cell::Cell::get), 0);

        h.state_mut().doc.selection = Selection::single(Range::new(4, 1));
        h.run();
        let node = h.get_by_label("Editor").accesskit_node();
        let selection = node.text_selection().unwrap();
        assert_eq!(selection.start().to_raw().character_index, 1);
        assert_eq!(selection.end().to_raw().character_index, 4);
        assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 0);

        h.get_by_label("Editor").click();
        h.get_by_label("Editor").type_text("x");
        h.run();
        assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 1);
        assert_eq!(ACCESSKIT_LENGTH_CONSTRUCTIONS.with(std::cell::Cell::get), 1);
        assert!(h.state_mut().doc.undo());
        h.run();
        assert_eq!(
            h.get_by_label("Editor").accesskit_node().value(),
            Some("é\nbeta".into())
        );
        assert!(h.state_mut().doc.redo());
        h.run();
        assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 3);
        h.state_mut().doc.replace_all("replacement λ");
        h.run();
        assert_eq!(
            h.get_by_label("Editor").accesskit_node().value(),
            Some("replacement λ".into())
        );
        assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 4);

        h.state_mut().toggle_fold(0);
        h.set_size(egui::vec2(700.0, 320.0));
        h.run();
        assert_eq!(ACCESSKIT_TEXT_CONVERSIONS.with(std::cell::Cell::get), 4);
        assert_eq!(ACCESSKIT_LENGTH_CONSTRUCTIONS.with(std::cell::Cell::get), 4);
    }

    #[test]
    fn paragraphs_scrolled_to_are_sent_for_grammar_without_an_edit() {
        let p = theme::LIGHT;
        let text: String = (0..300)
            .map(|i| format!("Paragraph {i} has words.\n\n"))
            .collect();
        let mut checks = crate::writing::Checks::default();
        checks.grammar.configure("local", "", "en");
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let log = sent.clone();
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 300.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let out = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed"),
                        "Editor",
                        &Lookups::default(),
                        &mut checks,
                    );
                    log.borrow_mut().extend(out.grammar_check);
                },
                Editor::new(&text, true),
            );
        h.run();
        h.run();
        assert!(sent.borrow().iter().any(|t| t.contains("Paragraph 0 ")));
        assert!(!sent.borrow().iter().any(|t| t.contains("Paragraph 250 ")));
        h.state_mut().center_line = Some(500);
        h.run();
        h.run();
        h.run();
        assert!(sent.borrow().iter().any(|t| t.contains("Paragraph 250 ")));
    }

    #[test]
    fn grammar_findings_are_underlined_where_they_are_in_the_source() {
        let p = theme::LIGHT;
        let text = "Intro.\n\nWe has \\emph{robust} methods.";
        let mut checks = crate::writing::Checks::default();
        checks.grammar.configure("local", "", "en");
        checks.grammar.store(
            "We has robust methods.".into(),
            vec![lemmata_grammar::Match {
                offset: 3,
                length: 3,
                message: "Use “have” with “we”.".into(),
                short_message: String::new(),
                replacements: vec!["have".into()],
                rule_id: "HE_VERB_AGR".into(),
                category: "GRAMMAR".into(),
            }],
        );
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .wgpu()
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed"),
                        "Editor",
                        &Lookups::default(),
                        &mut checks,
                    );
                },
                Editor::new(text, true),
            );
        h.run();
        h.run();
        let marks: Vec<(usize, usize, bool)> = h
            .state()
            .grammar_marks
            .1
            .iter()
            .map(|g| (g.from, g.to, g.editable))
            .collect();
        assert_eq!(marks, [(11, 14, true)], "\"has\" on line 3");
        h.snapshot("grammar");
    }

    #[test]
    fn multi_field_snippet_survives_frames_typing_and_tab() {
        let p = theme::LIGHT;
        let mut checks = crate::writing::Checks::default();
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-snip"),
                        "Editor",
                        &Lookups::default(),
                        &mut checks,
                    );
                },
                Editor::new("", true),
            );
        h.run();
        h.state_mut()
            .insert_template(r"\frac{${a}}{${b}}", Indent::Spaces(2));
        h.run_steps(2);
        assert!(
            h.state().snippet.is_some(),
            "snippet must remain active across frames after insertion"
        );
        // Typing into the first field must keep the snippet alive, then Tab jumps to the second.
        h.ctx
            .memory_mut(|m| m.request_focus(egui::Id::unique("ed-snip")));
        h.run();
        h.input_mut().events.push(egui::Event::Text("x".into()));
        h.run_steps(2);
        assert!(
            h.state().snippet.is_some(),
            "snippet must remain active after typing into a field"
        );
        h.key_press(egui::Key::Tab);
        h.run_steps(2);
        h.input_mut().events.push(egui::Event::Text("y".into()));
        h.run_steps(2);
        assert_eq!(h.state().doc.text(), r"\frac{x}{y}");
    }

    #[test]
    fn poisoned_spell_menu_mutex_recovers_without_panicking() {
        use egui_kittest::kittest::Queryable;

        // Case 1: poisoned after populating suggestions.
        let p = theme::LIGHT;
        let mut checks = crate::writing::Checks::default();
        let cell = std::sync::Arc::new(std::sync::Mutex::new(None));
        let c = cell.clone();
        let _ = std::thread::spawn(move || {
            let mut guard = c.lock().unwrap();
            *guard = Some(vec!["fixed".into()]);
            panic!("simulated spell_suggest panic while holding lock");
        })
        .join();
        assert!(cell.is_poisoned());
        let mut ed = Editor::new("mispelled", true);
        ed.spell_menu = Some(SpellMenu {
            doc_version: ed.doc.version,
            word: "mispelled".into(),
            raw: "mispelled".into(),
            from: 0,
            to: 9,
            at: pos2(20.0, 20.0),
            quick_fix: false,
            selected: 0,
            suggestions: cell,
        });
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-poison-spell"),
                        "Editor",
                        &Lookups::default(),
                        &mut checks,
                    );
                },
                ed,
            );
        h.run_steps(2);
        assert!(h.query_by_label("fixed").is_some());

        // Case 2: poisoned while still `None` must fall back to "No suggestions" (not "Finding…").
        let cell_empty = std::sync::Arc::new(std::sync::Mutex::new(None));
        let c2 = cell_empty.clone();
        let _ = std::thread::spawn(move || {
            let _guard = c2.lock().unwrap();
            panic!("simulated spell_suggest panic before writing");
        })
        .join();
        assert!(cell_empty.is_poisoned());
        let ver = h.state().doc.version;
        h.state_mut().spell_menu = Some(SpellMenu {
            doc_version: ver,
            word: "mispelled".into(),
            raw: "mispelled".into(),
            from: 0,
            to: 9,
            at: pos2(20.0, 20.0),
            quick_fix: false,
            selected: 0,
            suggestions: cell_empty,
        });
        h.run_steps(2);
        assert!(h.query_by_label("No suggestions").is_some());
        assert!(h.query_by_label("Finding suggestions…").is_none());
    }

    fn editor_harness_with_lookups(
        text: &str,
        caret: usize,
        lookups: Lookups,
    ) -> egui_kittest::Harness<'static, Editor> {
        let mut ed = Editor::new(text, true);
        ed.doc.selection = Selection::cursor(caret);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 260.0])
            .with_context_setup(move |ctx| {
                ctx.add_font_provider(std::sync::Arc::new(
                    egui_system_font_provider::SystemFontProvider::new(),
                ));
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-p2b"),
                        "Editor",
                        &lookups,
                        &mut crate::writing::Checks::default(),
                    );
                },
                ed,
            );
        h.run();
        h.get_by_label("Editor").focus();
        h.run();
        h
    }

    #[test]
    fn ed2_tab_accepts_completion_preserves_outer_snippet_and_strips_braces() {
        let mut look = Lookups::default();
        look.labels.push(lemmata_project::extras::Label {
            label: "eq:main".into(),
            file: "main.tex".into(),
            line: 1,
            context: "x=1".into(),
            env: "equation".into(),
            snippet: String::new(),
            graphic: String::new(),
        });
        let mut h = editor_harness_with_lookups("", 0, look);
        // Insert a 2-field outer snippet whose first field is inside \ref{...}.
        h.state_mut()
            .insert_template(r"See \ref{${}} and ${after}", Indent::Spaces(2));
        h.run_steps(2);
        assert!(h.state().snippet.is_some());
        // Type "eq" inside field 0 -> opens completion popup for "eq:main".
        h.input_mut().events.push(egui::Event::Text("eq".into()));
        h.run_steps(2);
        assert!(
            h.state().completion.is_some(),
            "completion should open inside snippet field"
        );
        // Pressing Tab accepts completion (precedence over snippet Tab) AND preserves outer snippet.
        h.key_press(egui::Key::Tab);
        h.run_steps(2);
        assert_eq!(h.state().doc.text(), r"See \ref{eq:main} and after");
        assert!(
            h.state().snippet.is_some(),
            "Accepting Apply::Text must preserve the outer snippet"
        );
        // Next Tab advances to the second field ("after").
        h.key_press(egui::Key::Tab);
        h.run_steps(2);
        assert_eq!(h.state().selected_text(), "after");

        // Brace-aware insertion: accepting \section before existing `{Title}` does not add `{}`.
        let mut h2 = editor_harness_with_lookups(r"\se{Title}", 3, Lookups::default());
        h2.input_mut().events.push(egui::Event::Text("c".into()));
        h2.run_steps(2);
        let idx = h2
            .state()
            .completion
            .as_ref()
            .expect("completion open")
            .items
            .iter()
            .position(|(it, _)| it.label == "\\section")
            .expect("\\section present");
        h2.state_mut().completion.as_mut().unwrap().selected = idx;
        h2.key_press(egui::Key::Tab);
        h2.run_steps(2);
        assert_eq!(h2.state().doc.text(), r"\section{Title}");
    }

    #[test]
    fn ed5_single_field_snippet_tab_exit_and_closing_delim_delete() {
        let mut h = editor_harness_with_lookups("", 0, Lookups::default());
        h.state_mut()
            .insert_template(r"\textbf{${}}", Indent::Spaces(2));
        h.run_steps(2);
        assert!(
            h.state().snippet.is_some(),
            "single-field snippet with exit > field.end must activate"
        );
        h.input_mut().events.push(egui::Event::Text("bold".into()));
        h.run_steps(2);
        assert!(h.state().snippet.is_some());
        h.key_press(egui::Key::Tab);
        h.run_steps(2);
        assert!(h.state().snippet.is_none());
        assert_eq!(
            h.state().doc.selection.main().head,
            r"\textbf{bold}".chars().count(),
            "Tab exits past the closing brace"
        );

        // Deleting the closing `}` collapses exit <= field.end and immediately ends the snippet.
        let mut h2 = editor_harness_with_lookups("", 0, Lookups::default());
        h2.state_mut()
            .insert_template(r"\textbf{${}}", Indent::Spaces(2));
        h2.run_steps(2);
        assert!(h2.state().snippet.is_some());
        h2.key_press(egui::Key::Delete);
        h2.run_steps(2);
        assert_eq!(h2.state().doc.text(), r"\textbf{");
        assert!(
            h2.state().snippet.is_none(),
            "deleting closing delimiter must clear single-field snippet"
        );
    }

    #[test]
    fn ed9_paired_env_completion_syncs_in_one_undo_and_handles_utf8() {
        let doc = "\\begin{al}\nx\n\\end{al}";
        let mut h = editor_harness_with_lookups(doc, 9, Lookups::default());
        h.state_mut().complete_wanted = Some(true);
        h.run_steps(2);
        let idx = h
            .state()
            .completion
            .as_ref()
            .expect("env completion open")
            .items
            .iter()
            .position(|(it, _)| it.label == "align")
            .expect("align present");
        h.state_mut().completion.as_mut().unwrap().selected = idx;
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        assert_eq!(h.state().doc.text(), "\\begin{align}\nx\n\\end{align}");
        assert_eq!(
            h.state().doc.selection.main().head,
            "\\begin{align}".chars().count()
        );
        // One undo reverts BOTH \begin{align} and \end{align}.
        h.state_mut().doc.undo();
        assert_eq!(h.state().doc.text(), doc);

        // Non-ASCII environment name: cursor advances by char count, not UTF-8 byte length.
        let udoc = "\\begin{übung}\n\\end{übung}\n\\begin{üb}\n\\end{üb}";
        let caret = "\\begin{übung}\n\\end{übung}\n\\begin{üb".chars().count();
        let mut h2 = editor_harness_with_lookups(udoc, caret, Lookups::default());
        h2.state_mut().complete_wanted = Some(true);
        h2.run_steps(2);
        let idx = h2
            .state()
            .completion
            .as_ref()
            .expect("unicode env completion open")
            .items
            .iter()
            .position(|(it, _)| it.label == "übung")
            .expect("übung present");
        h2.state_mut().completion.as_mut().unwrap().selected = idx;
        h2.key_press(egui::Key::Enter);
        h2.run_steps(2);
        assert_eq!(
            h2.state().doc.text(),
            "\\begin{übung}\n\\end{übung}\n\\begin{übung}\n\\end{übung}"
        );
        assert_eq!(
            h2.state().doc.selection.main().head,
            "\\begin{übung}\n\\end{übung}\n\\begin{übung}"
                .chars()
                .count()
        );
    }

    #[test]
    fn bug122_shift_arrows_and_shift_enter_are_not_swallowed_by_completion() {
        let mut h = editor_harness_with_lookups("\\se\nsecond", 3, Lookups::default());
        h.state_mut().complete_wanted = Some(true);
        h.run_steps(2);
        assert!(h.state().completion.is_some());
        // Shift+ArrowDown extends selection rather than stepping the popup.
        h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowDown);
        h.run_steps(2);
        assert!(
            !h.state().doc.selection.main().is_empty(),
            "Shift+ArrowDown must extend selection instead of moving popup selection"
        );

        // Shift+Enter inserts a newline instead of accepting completion.
        let mut h2 = editor_harness_with_lookups("\\sec", 4, Lookups::default());
        h2.state_mut().complete_wanted = Some(true);
        h2.run_steps(2);
        assert!(h2.state().completion.is_some());
        h2.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Enter);
        h2.run_steps(2);
        assert_eq!(h2.state().doc.text(), "\\sec\n");
    }

    #[test]
    fn bug039_multiline_regex_search_renders_without_panicking() {
        let mut h = editor_harness_with_lookups("alpha\n\nbeta\ngamma", 0, Lookups::default());
        let mut s = Search::open(None, r"alpha\n\nbeta", false);
        s.regexp = true;
        h.state_mut().search = Some(s);
        h.run_steps(2);
        let matches = h
            .state()
            .search
            .as_ref()
            .unwrap()
            .matches_between(7, 11)
            .collect::<Vec<_>>();
        assert_eq!(matches, vec![(0, 11)]);
    }

    #[test]
    fn ed7_smart_enter_expands_pairs_and_closes_display_math_unless_shift() {
        // {|} expansion on Enter.
        let mut h = editor_harness_with_lookups("\\foo{}", 5, Lookups::default());
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        assert_eq!(h.state().doc.text(), "\\foo{\n    \n}");

        // Standalone \[ auto-close on Enter.
        let mut h2 = editor_harness_with_lookups("\\[", 2, Lookups::default());
        h2.key_press(egui::Key::Enter);
        h2.run_steps(2);
        assert_eq!(h2.state().doc.text(), "\\[\n    \n\\]");

        // Shift+Enter bypasses smart Enter expansion.
        let mut h3 = editor_harness_with_lookups("\\foo{}", 5, Lookups::default());
        h3.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Enter);
        h3.run_steps(2);
        assert_eq!(h3.state().doc.text(), "\\foo{\n}");
    }

    #[test]
    fn ed7_auto_item_continues_when_enabled_and_respects_shift_bypass() {
        let src = "\\begin{itemize}\n    \\item first\n\\end{itemize}";
        let caret = "\\begin{itemize}\n    \\item first".chars().count();
        let make = |auto_item: bool| {
            let mut ed = Editor::new(src, true);
            ed.doc.selection = Selection::cursor(caret);
            let p = theme::LIGHT;
            let mut h = egui_kittest::Harness::builder()
                .with_size([520.0, 260.0])
                .with_context_setup(move |ctx| {
                    ctx.add_font_provider(std::sync::Arc::new(
                        egui_system_font_provider::SystemFontProvider::new(),
                    ));
                    theme::install_fonts(ctx);
                    theme::apply(ctx, &p);
                })
                .build_ui_state(
                    move |ui, ed: &mut Editor| {
                        let rect = ui.ctx().content_rect();
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                        show(
                            &mut child,
                            &p,
                            ed,
                            &Style {
                                auto_item,
                                ..style()
                            },
                            egui::Id::unique(("ed-auto-item", auto_item)),
                            "Editor",
                            &Lookups::default(),
                            &mut crate::writing::Checks::default(),
                        );
                    },
                    ed,
                );
            h.run();
            h.get_by_label("Editor").focus();
            h.run();
            h
        };
        // Default (`auto_item: false`): plain indented newline.
        let mut off = make(false);
        off.key_press(egui::Key::Enter);
        off.run_steps(2);
        assert_eq!(
            off.state().doc.text(),
            "\\begin{itemize}\n    \\item first\n    \n\\end{itemize}"
        );

        // Opt-in (`auto_item: true`): Enter inserts `\item `, second Enter clears it.
        let mut on = make(true);
        on.key_press(egui::Key::Enter);
        on.run_steps(2);
        assert_eq!(
            on.state().doc.text(),
            "\\begin{itemize}\n    \\item first\n    \\item \n\\end{itemize}"
        );
        on.key_press(egui::Key::Enter);
        on.run_steps(2);
        assert_eq!(
            on.state().doc.text(),
            "\\begin{itemize}\n    \\item first\n\n\\end{itemize}"
        );

        // Shift+Enter bypasses `auto_item: true`.
        let mut bypassed = make(true);
        bypassed.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Enter);
        bypassed.run_steps(2);
        assert_eq!(
            bypassed.state().doc.text(),
            "\\begin{itemize}\n    \\item first\n    \n\\end{itemize}"
        );

        // `thebibliography` double-Enter clears empty `\bibitem{|}` instead of expanding `{|}` (`ED-7`).
        let bib_src =
            "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n\\end{thebibliography}";
        let bib_caret = "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook"
            .chars()
            .count();
        let mut bib_ed = Editor::new(bib_src, true);
        bib_ed.doc.selection = Selection::cursor(bib_caret);
        let p = theme::LIGHT;
        let mut bib_h = egui_kittest::Harness::builder()
            .with_size([520.0, 260.0])
            .with_context_setup(move |ctx| {
                ctx.add_font_provider(std::sync::Arc::new(
                    egui_system_font_provider::SystemFontProvider::new(),
                ));
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, ed: &mut Editor| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &Style {
                            auto_item: true,
                            ..style()
                        },
                        egui::Id::unique("ed-auto-item-bib"),
                        "Editor",
                        &Lookups::default(),
                        &mut crate::writing::Checks::default(),
                    );
                },
                bib_ed,
            );
        bib_h.run();
        bib_h.get_by_label("Editor").focus();
        bib_h.run();
        bib_h.key_press(egui::Key::Enter);
        bib_h.run_steps(2);
        assert_eq!(
            bib_h.state().doc.text(),
            "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n  \\bibitem{}\n\\end{thebibliography}"
        );
        bib_h.key_press(egui::Key::Enter);
        bib_h.run_steps(2);
        assert_eq!(
            bib_h.state().doc.text(),
            "\\begin{thebibliography}{9}\n  \\bibitem{knuth} TeXbook\n\n\\end{thebibliography}"
        );
    }

    #[test]
    fn ed2_ed4_lsp_snippet_brace_strip_and_stale_awaiting_server_guards() {
        // LSP snippet whose `label` includes `{arg}` still strips duplicate braces before `{foo}`.
        let look = Lookups {
            server: Some(complete::ServerCache {
                path: String::new(),
                from: 1,
                prefix: "myc".into(),
                is_incomplete: false,
                items: vec![crate::lsp::CompletionItem {
                    label: "mycmd{arg}".into(),
                    detail: Some("macro".into()),
                    documentation: None,
                    insert_text: Some("mycmd{${1:arg}}".into()),
                    filter_text: Some("mycmd".into()),
                    kind: Some(15),
                    is_snippet: true,
                }],
            }),
            ..Lookups::default()
        };
        let mut h = editor_harness_with_lookups("\\myc{foo}", 4, look);
        h.state_mut().complete_wanted = Some(true);
        h.run_steps(2);
        let idx = h
            .state()
            .completion
            .as_ref()
            .expect("completion open")
            .items
            .iter()
            .position(|(it, _)| it.label == "mycmd")
            .expect("mycmd present");
        h.state_mut().completion.as_mut().unwrap().selected = idx;
        h.key_press(egui::Key::Tab);
        h.run_steps(2);
        assert_eq!(h.state().doc.text(), "\\mycmd{foo}");
        // Accepting completion clears `awaiting_server` so late LSP replies never reopen the popup.
        assert!(h.state().awaiting_server.is_none());

        // `server_prefix_for` rejects stale replies once the document version advances.
        let mut ed = Editor::new("\\se", true);
        let v0 = ed.doc.version;
        ed.awaiting_server = Some((1, 3, "se".into(), false, v0));
        assert_eq!(ed.server_prefix_for(1, 3).as_deref(), Some("se"));
        ed.doc.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
                from: 2,
                to: 3,
                insert: "a".into(),
            }]),
            Selection::cursor(3),
            super::super::buffer::EditKind::Input,
        );
        assert_eq!(ed.server_prefix_for(1, 3), None);
    }

    #[test]
    fn wr9_per_line_spell_cache_zero_lexes_on_idle_and_invalidates_on_edit_and_words_version() {
        let tmp = crate::testing::tempdir().unwrap();
        let shell = std::sync::Arc::new(lemmata_shell::Shell::new(
            lemmata_shell::Dirs {
                resources: tmp.path().join("resources"),
                data: tmp.path().join("data"),
                cache: tmp.path().join("cache"),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        ));
        let mut checks = crate::writing::Checks::default();
        checks.spell.shell = Some(shell.clone());
        checks.spell.lang = Some("en".into());
        checks
            .spell
            .seed_for_test("wrld", false, vec!["world".into()]);
        checks.spell.seed_for_test("Hello", true, vec![]);
        checks.spell.seed_for_test("line", true, vec![]);

        let src: String = (0..10).map(|i| format!("Hello wrld line {i}.\n")).collect();
        let ed = Editor::new(&src, true);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 420.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, checks): &mut (Editor, crate::writing::Checks)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-wr9-spell-cache"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                },
                (ed, checks),
            );
        // Warm cache.
        h.run_steps(2);
        h.get_by_label("Editor").focus();
        h.run_steps(2);

        // Idle & cursor-blink frames must invoke 0 prose lexes (`WR-9`, `BUG-041`).
        SPELL_LINE_LEXES.with(|n| n.set(0));
        for _ in 0..5 {
            h.input_mut().time = Some(h.input().time.unwrap_or(0.0) + 0.7);
            h.step();
        }
        assert_eq!(
            SPELL_LINE_LEXES.with(|n| n.get()),
            0,
            "idle/blink frames must not re-lex cached visible lines"
        );

        // Editing a single line re-lexes ONLY that line.
        let pos = h.state().0.doc.line_start(3);
        h.state_mut().0.doc.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
                from: pos,
                to: pos,
                insert: "a ".into(),
            }]),
            Selection::cursor(pos + 2),
            super::super::buffer::EditKind::Input,
        );
        SPELL_LINE_LEXES.with(|n| n.set(0));
        h.step();
        assert_eq!(
            SPELL_LINE_LEXES.with(|n| n.get()),
            1,
            "editing one line should re-lex only that line"
        );

        // Bumping `shell.spell_words_version()` (e.g. from Preferences) invalidates the cache.
        SPELL_LINE_LEXES.with(|n| n.set(0));
        shell.spell_add_user_word("wrld".into()).unwrap();
        h.step();
        assert!(
            SPELL_LINE_LEXES.with(|n| n.get()) >= 10,
            "shell.spell_words_version bump must invalidate cached spell spans"
        );
    }

    #[test]
    fn wr9_bug114_viewport_grammar_scopes_to_visible_window_and_tracks_scroll() {
        let src: String = (0..1_200)
            .map(|i| {
                if i % 10 == 0 {
                    format!("Paragraph {i} has sample prose text.\n\n")
                } else {
                    format!("Line {i}.\n")
                }
            })
            .collect();
        let mut checks = crate::writing::Checks::default();
        checks
            .grammar
            .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
        let ed = Editor::new(&src, true);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 260.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, checks, last_out): &mut (Editor, crate::writing::Checks, Output)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    *last_out = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-wr9-viewport-grammar"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                },
                (ed, checks, Output::default()),
            );
        h.run_steps(2);
        let (ver, w_first, w_last) = h.state().0.grammar_paras.0;
        assert_eq!(ver, h.state().0.doc.version);
        assert_eq!(w_first, 0);
        assert!(
            w_last < 150,
            "viewport grammar window must stay bounded near viewport, got 0..={w_last}"
        );
        assert!(
            !h.state().0.grammar_paras.1.is_empty() && h.state().0.grammar_paras.1.len() < 40,
            "must extract only viewport-window paragraphs, got {}",
            h.state().0.grammar_paras.1.len()
        );

        // Jump far down the document: grammar window must re-scope around line 900.
        h.state_mut().0.center_line = Some(900);
        h.run_steps(3);
        let (_, w_first2, w_last2) = h.state().0.grammar_paras.0;
        assert!(
            w_first2 > 700 && w_last2 > 900,
            "scrolling to line 900 must shift grammar window, got {w_first2}..={w_last2}"
        );
        assert!(
            h.state().0.grammar_paras.1.iter().any(|p| p
                .text
                .iter()
                .collect::<String>()
                .contains("Paragraph")),
            "shifted window should contain paragraphs near line 900"
        );
    }

    #[test]
    fn wr10_alt_enter_spell_quick_fix_replaces_ignores_and_splits_personal_vs_project_dict() {
        let make = |text: &str, caret: usize, bad_word: &str, sugs: Vec<String>| {
            let mut checks = crate::writing::Checks::default();
            checks.spell.lang = Some("en".into());
            checks.spell.seed_for_test("See", true, vec![]);
            checks.spell.seed_for_test("cat", true, vec![]);
            checks.spell.seed_for_test(bad_word, false, sugs);
            let mut ed = Editor::new(text, true);
            ed.doc.selection = Selection::cursor(caret);
            let p = theme::LIGHT;
            let mut h = egui_kittest::Harness::builder()
                .with_size([520.0, 280.0])
                .with_context_setup(move |ctx| {
                    theme::install_fonts(ctx);
                    theme::apply(ctx, &p);
                })
                .build_ui_state(
                    move |ui, (ed, checks, out): &mut (Editor, crate::writing::Checks, Output)| {
                        let rect = ui.ctx().content_rect();
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                        let o = show(
                            &mut child,
                            &p,
                            ed,
                            &style(),
                            egui::Id::unique(("ed-wr10-spell", ed.doc.len())),
                            "Editor",
                            &Lookups::default(),
                            checks,
                        );
                        if o.add_word.is_some() {
                            out.add_word = o.add_word;
                        }
                        if o.add_project_word.is_some() {
                            out.add_project_word = o.add_project_word;
                        }
                    },
                    (ed, checks, Output::default()),
                );
            h.run_steps(2);
            h.get_by_label("Editor").focus();
            h.run_steps(2);
            h
        };

        // 1. Alt+Enter opens keyboard quick-fix (omitting Cut/Copy/Paste); Num1 + paired Text("1")
        // replaces the word cleanly without typing "1" into the document.
        let mut h = make("See teh cat.", 5, "teh", vec!["the".into(), "ten".into()]);
        h.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
        h.run_steps(2);
        assert!(h.state().0.spell_menu.as_ref().is_some_and(|m| m.quick_fix));
        assert!(h.query_by_label("Cut").is_none());
        assert!(h.query_by_label("the").is_some());
        assert!(h.query_by_label("Ignore “teh” for this session").is_some());
        assert!(
            h.query_by_label("Add “teh” to personal dictionary")
                .is_some()
        );
        assert!(
            h.query_by_label("Add “teh” to project dictionary")
                .is_some()
        );

        h.input_mut().events.push(egui::Event::Key {
            key: egui::Key::Num1,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.input_mut().events.push(egui::Event::Text("1".into()));
        h.run_steps(2);
        assert_eq!(h.state().0.doc.text(), "See the cat.");
        assert!(h.state().0.spell_menu.is_none());

        // 2. Pressing `I` + paired Text("i") ignores the word for this session without typing "i"
        // or mutating personal/project dictionaries.
        let mut h_ign = make("See fubar cat.", 5, "fubar", vec![]);
        h_ign.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
        h_ign.run_steps(2);
        h_ign.input_mut().events.push(egui::Event::Key {
            key: egui::Key::I,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        h_ign.input_mut().events.push(egui::Event::Text("i".into()));
        h_ign.run_steps(2);
        assert_eq!(h_ign.state().0.doc.text(), "See fubar cat.");
        assert!(h_ign.state().1.spell.is_session_ignored("fubar"));
        assert!(h_ign.state().2.add_word.is_none());
        assert!(h_ign.state().2.add_project_word.is_none());

        // 3. Personal dictionary sets `out.add_word` only; project dictionary sets `out.add_project_word` only.
        let mut h_pers = make("See eigenval cat.", 6, "eigenval", vec![]);
        h_pers.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
        h_pers.run_steps(2);
        h_pers
            .get_by_label("Add “eigenval” to personal dictionary")
            .click();
        h_pers.run_steps(2);
        assert_eq!(h_pers.state().2.add_word.as_deref(), Some("eigenval"));
        assert_eq!(h_pers.state().2.add_project_word, None);

        let mut h_proj = make("See qubitz cat.", 6, "qubitz", vec![]);
        h_proj.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
        h_proj.run_steps(2);
        h_proj
            .get_by_label("Add “qubitz” to project dictionary")
            .click();
        h_proj.run_steps(2);
        assert_eq!(h_proj.state().2.add_word, None);
        assert_eq!(h_proj.state().2.add_project_word.as_deref(), Some("qubitz"));
    }

    #[test]
    fn wr10_bug038_grammar_alt_enter_selection_safe_replacement_and_readonly_hint() {
        // Direct selection-safe replacement check (`BUG-038`): shrinking and growing replacements
        // shift a downstream selection cleanly so it still selects `"tail"`.
        let mut ed = Editor::new("This are a test with tail.", true);
        let tail_from = "This are a test with ".len();
        let tail_to = tail_from + "tail".len();
        ed.doc.selection = Selection::single(Range::new(tail_from, tail_to));
        let mark_shrink = GrammarMark {
            from: 5,
            to: 8,
            editable: true,
            flagged: "are".into(),
            message: "Subject-verb agreement".into(),
            replacements: vec!["is".into()],
            rule: "EN_AGREE".into(),
        };
        assert!(apply_grammar_replacement(&mut ed, &mark_shrink, "is"));
        assert_eq!(ed.doc.text(), "This is a test with tail.");
        assert_eq!(ed.selected_text(), "tail");

        let mark_grow = GrammarMark {
            from: 5,
            to: 7,
            editable: true,
            flagged: "is".into(),
            message: "Grow test".into(),
            replacements: vec!["becomes".into()],
            rule: "EN_GROW".into(),
        };
        assert!(apply_grammar_replacement(&mut ed, &mark_grow, "becomes"));
        assert_eq!(ed.doc.text(), "This becomes a test with tail.");
        assert_eq!(ed.selected_text(), "tail");

        // UI Alt+Enter on an editable grammar finding: Num1 + paired Text("1") applies fix cleanly.
        let mut checks = crate::writing::Checks::default();
        checks
            .grammar
            .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
        checks.grammar.store(
            "This are a test.".into(),
            vec![lemmata_grammar::Match {
                offset: 5,
                length: 3,
                message: "Use 'is'".into(),
                short_message: String::new(),
                replacements: vec!["is".into()],
                rule_id: "EN_AGREE".into(),
                category: String::new(),
            }],
        );
        let mut ed_ui = Editor::new("This are a test.", true);
        ed_ui.doc.selection = Selection::cursor(6);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 260.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, checks, out): &mut (Editor, crate::writing::Checks, Output)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-wr10-grammar-edit"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                    if o.ignore_rule.is_some() {
                        out.ignore_rule = o.ignore_rule;
                    }
                },
                (ed_ui, checks, Output::default()),
            );
        h.run_steps(2);
        h.get_by_label("Editor").focus();
        h.run_steps(2);
        assert_eq!(h.state().0.grammar_marks.1.len(), 1);
        h.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
        h.run_steps(2);
        assert!(h.state().0.grammar_tip.as_ref().is_some_and(|t| t.keyboard));
        h.input_mut().events.push(egui::Event::Key {
            key: egui::Key::Num1,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.input_mut().events.push(egui::Event::Text("1".into()));
        h.run_steps(2);
        assert_eq!(h.state().0.doc.text(), "This is a test.");
        assert!(h.state().0.grammar_tip.is_none());

        // Non-editable grammar finding (`WR-10`): shows muted read-only hint, ignores `I` works.
        let mut checks_ro = crate::writing::Checks::default();
        checks_ro
            .grammar
            .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
        let src_ro = "This \\emph{are} bad.";
        let paras_ro = crate::writing::grammar::paragraphs(src_ro);
        let plain_ro: String = paras_ro[0].text.iter().collect();
        let off_ro = plain_ro
            .find("this")
            .or_else(|| plain_ro.find("This"))
            .unwrap();
        let len_ro = plain_ro.find("are").unwrap() + 3 - off_ro;
        checks_ro.grammar.store(
            plain_ro,
            vec![lemmata_grammar::Match {
                offset: off_ro,
                length: len_ro,
                message: "Spans LaTeX command".into(),
                short_message: String::new(),
                replacements: vec!["This is".into()],
                rule_id: "SPAN_RULE".into(),
                category: String::new(),
            }],
        );
        let mut ed_ro = Editor::new(src_ro, true);
        ed_ro.doc.selection = Selection::cursor(2);
        let mut h_ro = egui_kittest::Harness::builder()
            .with_size([520.0, 260.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, checks, out): &mut (Editor, crate::writing::Checks, Output)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-wr10-grammar-ro"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                    if o.ignore_rule.is_some() {
                        out.ignore_rule = o.ignore_rule;
                    }
                },
                (ed_ro, checks_ro, Output::default()),
            );
        h_ro.run_steps(2);
        h_ro.get_by_label("Editor").focus();
        h_ro.run_steps(2);
        assert_eq!(h_ro.state().0.grammar_marks.1.len(), 1);
        assert!(!h_ro.state().0.grammar_marks.1[0].editable);
        h_ro.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
        h_ro.run_steps(2);
        assert!(
            h_ro.query_by_label("Suggested: This is (contains LaTeX markup — edit manually)")
                .is_some(),
            "non-editable grammar finding must render a muted read-only hint"
        );
        h_ro.input_mut().events.push(egui::Event::Key {
            key: egui::Key::I,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        h_ro.input_mut().events.push(egui::Event::Text("i".into()));
        h_ro.run_steps(2);
        assert_eq!(h_ro.state().0.doc.text(), src_ro);
        assert_eq!(h_ro.state().2.ignore_rule.as_deref(), Some("SPAN_RULE"));
    }

    #[test]
    fn a_tall_align_previews_one_row_and_escape_hides_it_for_that_block() {
        let src = "\\begin{align*}\n  a &= 1 \\\\\n  b &= 2 \\\\\n  c &= 3 \\\\\n  d &= x^2 \\\\\n  e &= 5 \\\\\n  f &= 6\n\\end{align*}\nAfter $y$ text\n";
        let in_d = src.find("x^2").unwrap();
        let mut h = editor_harness_with_lookups(src, in_d, Lookups::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while h.state().last_math.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out rendering the row"
            );
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Only row 4 of 6 is rendered: one row is far shorter than six.
        let (_, _, row, m) = h.state().last_math.clone().unwrap();
        assert_eq!(row, 4);
        assert!(m.size.y < 60.0, "one row, not the block: {:?}", m.size);
        assert_eq!(h.state().math_shown, Some(0));

        // Escape hides it, and it stays hidden while the caret moves inside the block.
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        assert_eq!(h.state().math_hidden, Some(0));
        assert_eq!(h.state().math_shown, None);
        h.state_mut().doc.selection = Selection::cursor(src.find("e &=").unwrap());
        h.run_steps(2);
        assert_eq!(h.state().math_shown, None, "still hidden in the same block");

        // Leaving the block brings the preview back for the next formula.
        h.state_mut().doc.selection = Selection::cursor(src.find("$y").unwrap() + 1);
        h.run_steps(2);
        assert_eq!(h.state().math_hidden, None);
        assert!(h.state().math_shown.is_some());
    }

    #[test]
    fn wr3_last_math_keying_stationary_display_anchor_and_selection_reveal() {
        // 1. Strict `(span.from, span.display)` keying: two inline formulas on the same line
        // carry distinct `from` offsets so `last_math` from the first cannot match the second.
        let mut h = editor_harness_with_lookups("$x^2$ and $\\invalidcmd{", 2, Lookups::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while h.state().last_math.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out rendering first inline math"
            );
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            h.state().last_math.as_ref().map(|(f, d, _, _)| (*f, *d)),
            Some((0, false))
        );
        // Move into second formula on the same line (starts at char 10).
        h.state_mut().doc.selection = Selection::cursor(13);
        h.run_steps(3);
        let second_span = h.state().math_cache.3.clone().expect("second math span");
        assert_eq!(second_span.from, 10);
        assert!(!second_span.display);
        assert_ne!(
            h.state().last_math.as_ref().map(|(f, d, _, _)| (*f, *d)),
            Some((second_span.from, second_span.display)),
            "stale last_math from formula 1 must not match formula 2 on the same line"
        );

        // 2. Stationary display-block anchoring: moving cursor up/down inside a multi-line
        // equation keeps the `math-preview` area vertical position fixed.
        let disp = "Line 0\nLine 1\nLine 2\nLine 3\n\\begin{equation}\n  a = b\n  + c\n  + d\n\\end{equation}\nAfter\n";
        let line5 = disp.find("  a = b").unwrap() + 2;
        let line6 = disp.find("  + c").unwrap() + 2;
        let line7 = disp.find("  + d").unwrap() + 2;
        let mut hd = editor_harness_with_lookups(disp, line5, Lookups::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while hd.state().last_math.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out rendering display math"
            );
            hd.step();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        hd.run_steps(2);
        let y_line5 = hd
            .ctx
            .memory(|m| m.area_rect(egui::Id::unique("math-preview")))
            .expect("math-preview rect at line 5")
            .min
            .y;
        hd.state_mut().doc.selection = Selection::cursor(line6);
        hd.run_steps(2);
        let y_line6 = hd
            .ctx
            .memory(|m| m.area_rect(egui::Id::unique("math-preview")))
            .expect("math-preview rect at line 6")
            .min
            .y;
        hd.state_mut().doc.selection = Selection::cursor(line7);
        hd.run_steps(2);
        let y_line7 = hd
            .ctx
            .memory(|m| m.area_rect(egui::Id::unique("math-preview")))
            .expect("math-preview rect at line 7")
            .min
            .y;
        assert!(
            (y_line5 - y_line6).abs() < 0.5 && (y_line6 - y_line7).abs() < 0.5,
            "display math preview jumped vertically across lines: {y_line5}, {y_line6}, {y_line7}"
        );

        // 3. Intra-math selection & delimiter-adjacent reveal (`WR-3`).
        let mut hs = editor_harness_with_lookups("Text $a + b$ end.", 5, Lookups::default());
        // Caret immediately before `$` (`|$a + b$`): reveals preview.
        hs.run_steps(2);
        assert_eq!(hs.state().math_cache.3.as_ref().map(|s| s.from), Some(5));
        // Caret immediately after `$` (`$a + b$|`): reveals preview.
        hs.state_mut().doc.selection = Selection::cursor(12);
        hs.run_steps(2);
        assert_eq!(hs.state().math_cache.3.as_ref().map(|s| s.from), Some(5));
        // Non-empty selection inside the formula keeps preview active.
        hs.state_mut().doc.selection = Selection::single(Range::new(6, 11));
        hs.run_steps(2);
        assert_eq!(hs.state().math_cache.3.as_ref().map(|s| s.from), Some(5));
        // Selection crossing outside hides preview.
        hs.state_mut().doc.selection = Selection::single(Range::new(0, 8));
        hs.run_steps(2);
        assert!(hs.state().math_cache.3.is_none());
    }

    #[test]
    fn wr5_tsv_paste_inside_tabular_inserts_rows_without_booktabs() {
        let p = theme::LIGHT;
        let run_paste = |src: &str, caret: usize, tsv: &str| -> (String, Output) {
            let mut ed = Editor::new(src, true);
            ed.doc.selection = Selection::cursor(caret);
            let mut h = egui_kittest::Harness::builder()
                .with_size([520.0, 260.0])
                .with_context_setup(move |ctx| {
                    theme::install_fonts(ctx);
                    theme::apply(ctx, &p);
                })
                .build_ui_state(
                    move |ui, (ed, out): &mut (Editor, Output)| {
                        let rect = ui.ctx().content_rect();
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                        let o = show(
                            &mut child,
                            &p,
                            ed,
                            &style(),
                            egui::Id::unique(("ed-wr5-paste", src.len())),
                            "Editor",
                            &Lookups::default(),
                            &mut crate::writing::Checks::default(),
                        );
                        if o.pasted_table.is_some() {
                            *out = o;
                        }
                    },
                    (ed, Output::default()),
                );
            h.run_steps(2);
            h.get_by_label("Editor").focus();
            h.run_steps(2);
            h.input_mut().events.push(egui::Event::Paste(tsv.into()));
            h.run_steps(2);
            let st = h.state();
            (
                st.0.doc.text(),
                Output {
                    needs_package: st.1.needs_package.clone(),
                    pasted_table: st.1.pasted_table.clone(),
                    ..Output::default()
                },
            )
        };

        // Inside `tabular`: bare rows indented to line's leading whitespace, NO `booktabs`.
        let inside = "\\begin{tabular}{ll}\n  \n\\end{tabular}";
        let caret = "\\begin{tabular}{ll}\n  ".len();
        let (txt, out) = run_paste(inside, caret, "A\tB\n$x_1$\t2");
        assert_eq!(
            txt,
            "\\begin{tabular}{ll}\n  A & B \\\\\n  $x_1$ & 2 \\\\\n\\end{tabular}"
        );
        assert!(out.needs_package.is_none());
        assert!(out.pasted_table.is_some());

        // Outside `tabular`: full booktabs table + requests `booktabs`.
        let (txt2, out2) = run_paste("", 0, "A\tB\n1\t2");
        assert!(txt2.contains("\\begin{table}") && txt2.contains("\\toprule"));
        assert_eq!(out2.needs_package.as_deref(), Some("booktabs"));
        assert!(out2.pasted_table.is_some());
    }

    #[test]
    fn ed1_bug115_verbatim_completion_word_span_hover_and_code_action_dedup() {
        // 1. ED-1: completion suppressed inside verbatim via `ed.hl.is_verbatim_line`,
        // except `\end{` which still completes the open environment.
        let vsrc = "\\begin{verbatim}\n\\sec\n\\end{ver\n\\end{verbatim}";
        let caret_cmd = "\\begin{verbatim}\n\\sec".len();
        let mut hv = editor_harness_with_lookups(vsrc, caret_cmd, Lookups::default());
        hv.state_mut().complete_wanted = Some(true);
        hv.run_steps(2);
        assert!(
            hv.state().completion.is_none(),
            "commands inside verbatim must suppress completion"
        );
        let caret_end = "\\begin{verbatim}\n\\sec\n\\end{ver".len();
        hv.state_mut().doc.selection = Selection::cursor(caret_end);
        hv.state_mut().complete_wanted = Some(true);
        hv.run_steps(2);
        assert!(
            hv.state()
                .completion
                .as_ref()
                .is_some_and(|c| c.items.iter().any(|(it, _)| it.label == "verbatim")),
            "\\end{{ inside verbatim must still offer closing environment completion"
        );

        // 2. BUG-115: LSP hover fires once per word span (`awaiting_hover`) and reuses cached
        // `LspHoverEntry` across every column of `\section`.
        let p = theme::LIGHT;
        let mut ed = Editor::new("\\section{Intro}\n", true);
        ed.path = "main.tex".into();
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, look, hover_reqs, ca_reqs): &mut (Editor, Lookups, usize, usize)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-bug115"),
                        "Editor",
                        look,
                        &mut crate::writing::Checks::default(),
                    );
                    if o.server_hover.is_some() {
                        *hover_reqs += 1;
                    }
                    if o.server_code_actions.is_some() {
                        *ca_reqs += 1;
                    }
                },
                (ed, Lookups::default(), 0usize, 0usize),
            );
        h.run_steps(2);
        // Hover over col ~2 of `\section` and let 0.4s pass without movement.
        let pt_col2 = pos2(95.0, 20.0);
        h.hover_at(pt_col2);
        h.input_mut().time = Some(1.0);
        h.step();
        h.input_mut().time = Some(1.5);
        h.step();
        h.input_mut().time = Some(2.0);
        h.step();
        assert_eq!(
            h.state().2,
            1,
            "LSP hover must fire at most once while in flight (BUG-115)"
        );

        // Supply LSP reply for col 2 and move pointer to col ~5 inside `\section`: zero new reqs.
        let ver = h.state().0.doc.version;
        let (_, line, col_from, col_to) = h.state().0.awaiting_hover.expect("awaiting_hover set");
        assert_eq!((line, col_from, col_to), (0, 0, 8));
        h.state_mut().1.hover = Some(("main.tex".into(), ver, 0, 2, "Starts a section".into()));
        h.hover_at(pos2(115.0, 20.0));
        h.input_mut().time = Some(2.5);
        h.step();
        h.input_mut().time = Some(3.0);
        h.step();
        h.input_mut().time = Some(3.5);
        h.step();
        assert_eq!(
            h.state().2,
            1,
            "moving within the same \\section word span must reuse cached LspHoverEntry"
        );
        assert!(
            h.state().0.lsp_hover_cache.is_some(),
            "lsp_hover_cache should be populated"
        );
        assert!(h.query_by_label("Starts a section").is_some());

        // 3. BUG-115: code actions request fires at most once per `(doc_version, line)` while in flight.
        h.state_mut().0.set_problems(
            1,
            &[(
                1,
                Some((0, 8)),
                Severity::Error,
                "Undefined control sequence".into(),
            )],
        );
        h.hover_at(pos2(95.0, 20.0));
        h.input_mut().time = Some(3.5);
        h.step();
        h.input_mut().time = Some(4.0);
        h.step();
        h.input_mut().time = Some(4.5);
        h.step();
        assert_eq!(
            h.state().3,
            1,
            "code actions must fire at most once per (version, line) while in flight (BUG-115)"
        );
    }

    #[test]
    fn ed10_ed12_nonconverging_jump_progressive_catchup_does_not_poison_line_layouts() {
        let mut text = String::new();
        for i in 0..2_000 {
            text.push_str(&format!("\\section{{S{i}}} line {i}\n"));
        }
        let mut ed = Editor::new(&text, true);
        ed.center_line = Some(1_500);
        let mut h = harness(ed, [720.0, 360.0]);
        h.run_steps(5);
        // After initial convergence, insert `\begin{verbatim}` at line 10 (non-converging!)
        // and jump to line 1,500.
        let at10 = h.state().doc.line_start(10);
        h.state_mut().doc.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
                from: at10,
                to: at10,
                insert: "\\begin{verbatim}\n".into(),
            }]),
            Selection::cursor(at10),
            super::super::buffer::EditKind::Input,
        );
        h.state_mut().center_line = Some(1_500);
        h.step();
        assert!(
            h.state().hl.needs_repaint(),
            "first frame after non-converging edit 1,490 lines above must stay bounded and request repaint"
        );
        assert!(
            h.state()
                .line_layouts
                .values()
                .all(|e| e.version != h.state().doc.version),
            "provisional layouts during bounded catch-up must NOT poison ed.line_layouts"
        );

        // Drive progressive catch-up frames until converged.
        for _ in 0..20 {
            if !h.state().hl.needs_repaint() {
                break;
            }
            h.step();
        }
        assert!(
            !h.state().hl.needs_repaint(),
            "bounded catch-up must converge within a few frames"
        );
        assert!(
            h.state()
                .line_layouts
                .values()
                .any(|e| e.version == h.state().doc.version),
            "exact layouts must populate ed.line_layouts once converged"
        );
        let is_verb = {
            let ed = h.state_mut();
            ed.hl.is_verbatim_line(&ed.doc, 1_500)
        };
        assert!(
            is_verb,
            "line 1,500 must be recognized as verbatim after progressive catch-up"
        );
    }

    #[test]
    fn wr9_bug124_spell_line_cache_does_not_freeze_unverified_words() {
        let tmp = crate::testing::tempdir().unwrap();
        let shell = std::sync::Arc::new(lemmata_shell::Shell::new(
            lemmata_shell::Dirs {
                resources: tmp.path().join("resources"),
                data: tmp.path().join("data"),
                cache: tmp.path().join("cache"),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        ));
        let mut checks = crate::writing::Checks::default();
        checks.spell.shell = Some(shell);
        checks.spell.lang = Some("en".into());
        // Simulate a slow in-flight worker so the word is deterministically pending on Frame 1.
        checks.spell.mark_pending_for_test("unverifiedword");
        let ed = Editor::new("unverifiedword\n", true);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, checks): &mut (Editor, crate::writing::Checks)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-bug124-spell-cache"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                },
                (ed, checks),
            );
        // Frame 1: `unverifiedword` is pending -> line 0 MUST NOT be falsely cached as clean.
        h.step();
        assert!(
            !h.state().0.spell_line_cache.contains_key(&0),
            "line with pending words must not enter spell_line_cache before verdicts arrive"
        );
        // Simulate worker panic draining `in_flight` WITHOUT bumping `generation` (`BUG-124`):
        // because line 0 was not falsely cached, the next frame re-queues `unverifiedword`.
        h.state_mut()
            .1
            .spell
            .simulate_panic_drain_for_test("unverifiedword");
        assert!(!h.state().1.spell.is_in_flight_for_test("unverifiedword"));
        h.step();
        assert!(
            !h.state().0.spell_line_cache.contains_key(&0),
            "re-queued word stays uncached until verdict settles"
        );
        // Once verdict arrives, line 0 caches cleanly.
        h.state_mut()
            .1
            .spell
            .seed_for_test("unverifiedword", false, vec!["verified".into()]);
        h.step();
        assert!(
            h.state().0.spell_line_cache.contains_key(&0),
            "line with settled verdicts must populate spell_line_cache"
        );
    }

    #[test]
    fn wr9_grammar_marks_track_edits_during_debounce_and_requeue_on_target_change() {
        let mut checks = crate::writing::Checks::default();
        checks
            .grammar
            .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
        checks.grammar.store(
            "This are a test.".into(),
            vec![lemmata_grammar::Match {
                offset: 5,
                length: 3,
                message: "Use 'is'".into(),
                short_message: String::new(),
                replacements: vec!["is".into()],
                rule_id: "EN_AGREE".into(),
                category: String::new(),
            }],
        );
        let ed = Editor::new("This are a test.", true);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui,
                      (ed, checks, last_sent): &mut (
                    Editor,
                    crate::writing::Checks,
                    Vec<String>,
                )| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-wr9-gram-track"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                    if !o.grammar_check.is_empty() {
                        *last_sent = o.grammar_check;
                    }
                },
                (ed, checks, Vec::new()),
            );
        h.input_mut().time = Some(10.0);
        h.step();
        assert_eq!(h.state().0.grammar_marks.1.len(), 1);
        assert_eq!(
            (
                h.state().0.grammar_marks.1[0].from,
                h.state().0.grammar_marks.1[0].to
            ),
            (5, 8)
        );

        // Switching LanguageTool language clears `asked` and MUST immediately re-queue viewport
        // paragraphs without requiring a document edit or scroll.
        h.state_mut().2.clear();
        h.state_mut()
            .1
            .grammar
            .configure("custom", "http://127.0.0.1:8010/v2/check", "de");
        h.input_mut().time = Some(10.1);
        h.step();
        assert_eq!(
            h.state().2,
            vec!["This are a test.".to_owned()],
            "changing grammar target must immediately re-queue viewport paragraphs"
        );

        // Re-populate finding and insert a prefix at offset 0 during the 1.5s debounce:
        // the mark MUST shift immediately to 12..15 instead of staying stale at 5..8.
        h.state_mut().1.grammar.store(
            "This are a test.".into(),
            vec![lemmata_grammar::Match {
                offset: 5,
                length: 3,
                message: "Use 'is'".into(),
                short_message: String::new(),
                replacements: vec!["is".into()],
                rule_id: "EN_AGREE".into(),
                category: String::new(),
            }],
        );
        h.input_mut().time = Some(10.2);
        h.step();
        assert_eq!(
            (
                h.state().0.grammar_marks.1[0].from,
                h.state().0.grammar_marks.1[0].to
            ),
            (5, 8)
        );
        h.state_mut().0.last_activity = 10.2;
        h.state_mut().0.doc.apply(
            super::super::buffer::ChangeSet::new(vec![super::super::buffer::Change {
                from: 0,
                to: 0,
                insert: "Prefix ".into(),
            }]),
            Selection::cursor(7),
            super::super::buffer::EditKind::Input,
        );
        h.input_mut().time = Some(10.3);
        h.step();
        assert_eq!(h.state().0.grammar_marks.1.len(), 1);
        assert_eq!(
            (
                h.state().0.grammar_marks.1[0].from,
                h.state().0.grammar_marks.1[0].to
            ),
            (12, 15),
            "grammar mark must shift immediately through Doc::journal during 1.5s debounce"
        );
    }

    #[test]
    fn wr10_quick_fix_enter_while_loading_shift_num_crlf_accent_and_right_click_escape() {
        let p = theme::LIGHT;
        // 1. Alt+Enter while `suggestions` is still `None` (in flight): ArrowDown -> Enter must
        // still trigger "Add to personal dictionary".
        let mut checks = crate::writing::Checks::default();
        checks.spell.lang = Some("en".into());
        checks.spell.seed_for_test("fubar", false, vec![]);
        let mut ed = Editor::new("fubar", true);
        ed.doc.selection = Selection::cursor(2);
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 240.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, checks, out): &mut (Editor, crate::writing::Checks, Output)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-wr10-loading"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                    if o.add_word.is_some() {
                        out.add_word = o.add_word;
                    }
                },
                (ed, checks, Output::default()),
            );
        h.run_steps(2);
        h.get_by_label("Editor").focus();
        h.run_steps(2);
        let ver = h.state().0.doc.version;
        h.state_mut().0.spell_menu = Some(SpellMenu {
            doc_version: ver,
            word: "fubar".into(),
            raw: "fubar".into(),
            from: 0,
            to: 5,
            at: pos2(20.0, 40.0),
            quick_fix: true,
            selected: 0,
            // Explicitly pending (`None`).
            suggestions: std::sync::Arc::new(std::sync::Mutex::new(None)),
        });
        h.key_press(egui::Key::ArrowDown);
        h.step();
        h.key_press(egui::Key::Enter);
        h.step();
        assert_eq!(
            h.state().2.add_word.as_deref(),
            Some("fubar"),
            "Enter on 'Add to personal dictionary' must work while suggestions are still loading"
        );
        assert!(h.state().0.spell_menu.is_none());

        // 2. Shift+1 (`!`) while quick-fix is open must NOT fire suggestion #1.
        h.state_mut().0.doc.selection = Selection::cursor(5);
        let ver2 = h.state().0.doc.version;
        h.state_mut().0.spell_menu = Some(SpellMenu {
            doc_version: ver2,
            word: "fubar".into(),
            raw: "fubar".into(),
            from: 0,
            to: 5,
            at: pos2(20.0, 40.0),
            quick_fix: true,
            selected: 0,
            suggestions: std::sync::Arc::new(std::sync::Mutex::new(Some(vec!["foobar".into()]))),
        });
        h.input_mut().events.push(egui::Event::Key {
            key: egui::Key::Num1,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::SHIFT,
        });
        h.input_mut().events.push(egui::Event::Text("!".into()));
        h.step();
        assert_eq!(h.state().0.doc.text(), "fubar!");
        assert!(h.state().0.spell_menu.is_none());

        // 3. Right-click SpellMenu (`quick_fix == false`) consumes Escape without closing Find.
        h.state_mut().0.search = Some(Search::open(None, "fubar", false));
        let ver3 = h.state().0.doc.version;
        h.state_mut().0.spell_menu = Some(SpellMenu {
            doc_version: ver3,
            word: String::new(),
            raw: String::new(),
            from: 0,
            to: 0,
            at: pos2(20.0, 40.0),
            quick_fix: false,
            selected: 0,
            suggestions: std::sync::Arc::new(std::sync::Mutex::new(Some(Vec::new()))),
        });
        h.key_press(egui::Key::Escape);
        h.step();
        assert!(h.state().0.spell_menu.is_none());
        assert!(
            h.state().0.search.is_some(),
            "Escape on right-click menu must not also close Find"
        );

        // 4. CRLF + multibyte UTF-8 + TeX-accented misspelled word `\"Ubber` -> `"Über"`.
        let mut checks_ac = crate::writing::Checks::default();
        checks_ac.spell.lang = Some("de".into());
        checks_ac.spell.seed_for_test("Größe", true, vec![]);
        checks_ac
            .spell
            .seed_for_test("Übber", false, vec!["Über".into()]);
        let crlf_src = "Größe\r\n\\\"Ubber ok.";
        let caret_ac = "Größe\r\n\\\"Ub".chars().count();
        let mut ed_ac = Editor::new(crlf_src, true);
        ed_ac.doc.selection = Selection::cursor(caret_ac);
        let mut h_ac = egui_kittest::Harness::builder()
            .with_size([520.0, 240.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, checks): &mut (Editor, crate::writing::Checks)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-wr10-crlf-accent"),
                        "Editor",
                        &Lookups::default(),
                        checks,
                    );
                },
                (ed_ac, checks_ac),
            );
        h_ac.run_steps(2);
        h_ac.get_by_label("Editor").focus();
        h_ac.run_steps(2);
        h_ac.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Enter);
        h_ac.run_steps(2);
        assert_eq!(
            h_ac.state().0.spell_menu.as_ref().map(|m| m.word.as_str()),
            Some("Übber")
        );
        h_ac.input_mut().events.push(egui::Event::Key {
            key: egui::Key::Num1,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        h_ac.input_mut().events.push(egui::Event::Text("1".into()));
        h_ac.run_steps(2);
        assert_eq!(h_ac.state().0.doc.text(), "Größe\r\nÜber ok.");
    }

    #[test]
    fn bug115_awaiting_hover_and_code_actions_reset_after_leaving_target() {
        let p = theme::LIGHT;
        let mut ed = Editor::new("\\section{Intro}\n\n", true);
        ed.path = "main.tex".into();
        let mut h = egui_kittest::Harness::builder()
            .with_size([520.0, 200.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, (ed, hover_reqs, ca_reqs): &mut (Editor, usize, usize)| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let o = show(
                        &mut child,
                        &p,
                        ed,
                        &style(),
                        egui::Id::unique("ed-bug115-reset"),
                        "Editor",
                        &Lookups::default(),
                        &mut crate::writing::Checks::default(),
                    );
                    if o.server_hover.is_some() {
                        *hover_reqs += 1;
                    }
                    if o.server_code_actions.is_some() {
                        *ca_reqs += 1;
                    }
                },
                (ed, 0usize, 0usize),
            );
        h.run_steps(2);
        // Hover `\section`: fires once while resting, resets when pointer moves to blank line 2,
        // and retries cleanly upon hovering `\section` again.
        h.hover_at(pos2(95.0, 20.0));
        h.input_mut().time = Some(1.0);
        h.step();
        h.input_mut().time = Some(1.5);
        h.step();
        assert_eq!(h.state().1, 1);

        h.hover_at(pos2(95.0, 65.0));
        h.input_mut().time = Some(2.0);
        h.step();
        assert!(h.state().0.awaiting_hover.is_none());

        h.hover_at(pos2(95.0, 20.0));
        h.input_mut().time = Some(2.5);
        h.step();
        h.input_mut().time = Some(3.0);
        h.step();
        assert_eq!(
            h.state().1,
            2,
            "returning to a word after leaving must retry LSP hover"
        );

        // Same for `awaiting_code_actions`.
        h.state_mut()
            .0
            .set_problems(1, &[(1, Some((0, 8)), Severity::Error, "Undefined".into())]);
        h.hover_at(pos2(95.0, 20.0));
        h.input_mut().time = Some(3.5);
        h.step();
        h.input_mut().time = Some(4.0);
        h.step();
        assert_eq!(h.state().2, 1);

        h.hover_at(pos2(95.0, 65.0));
        h.input_mut().time = Some(4.5);
        h.step();
        assert!(h.state().0.awaiting_code_actions.is_none());

        h.hover_at(pos2(95.0, 20.0));
        h.input_mut().time = Some(5.0);
        h.step();
        h.input_mut().time = Some(5.5);
        h.step();
        assert_eq!(
            h.state().2,
            2,
            "returning to a problem line after leaving must retry code actions"
        );
    }

    #[test]
    fn wr5_multicursor_paste_and_separate_undo_for_tsv_table() {
        // 1. Single-cursor TSV paste after typing is its own undo step (`EditKind::Other`).
        let mut h = editor_harness_with_lookups("", 0, Lookups::default());
        h.input_mut().events.push(egui::Event::Text("x".into()));
        h.step();
        h.input_mut()
            .events
            .push(egui::Event::Paste("A\tB\n1\t2".into()));
        h.step();
        assert!(h.state().doc.text().contains("\\begin{table}"));
        h.state_mut().doc.undo();
        assert_eq!(
            h.state().doc.text(),
            "x",
            "undoing a TSV table paste must not also undo prior typing"
        );

        // 2. Multi-cursor paste of 2 tab-containing lines pastes one line per cursor instead of
        // inserting two `\begin{table}` blocks.
        let mut h2 = editor_harness_with_lookups("L1: \nL2: ", 4, Lookups::default());
        h2.state_mut().doc.selection =
            Selection::normalized(vec![Range::cursor(4), Range::cursor(9)], 0);
        h2.input_mut()
            .events
            .push(egui::Event::Paste("a\tb\nc\td".into()));
        h2.step();
        assert_eq!(h2.state().doc.text(), "L1: a\tb\nL2: c\td");
    }

    #[test]
    fn ov4_inline_conflict_bar_labels_resolve_single_undo_and_unbalanced_guard() {
        use egui_kittest::kittest::Queryable;
        let p = theme::LIGHT;
        let src = "intro\n<<<<<<< HEAD\nours line\n=======\ntheirs line\n>>>>>>> branch\noutro\n";

        // 1. Merge operation: labels reflect merge; clicking "Keep mine (HEAD)" resolves cleanly
        // and a single undo restores the full conflict block.
        let mut ed = Editor::new(src, true);
        ed.conflict_operation = Some("merge".into());
        assert_eq!(ed.conflict_count(), 1);
        assert!(!ed.has_unbalanced_conflicts());
        assert_eq!(ed.first_conflict_line(), Some(2));

        let mut h = crate::testing::cpu_harness_state(
            [620.0, 260.0],
            p,
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                let _ = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-ov4-merge"),
                    "Editor",
                    &Lookups::default(),
                    &mut crate::writing::Checks::default(),
                );
            },
            ed,
        );
        h.run_steps(3);
        assert!(h.query_by_label("Keep mine (HEAD)").is_some());
        assert!(h.query_by_label("Keep theirs").is_some());
        assert!(h.query_by_label("Keep both").is_some());

        h.get_by_label("Keep mine (HEAD)").click();
        h.run_steps(2);
        assert_eq!(h.state().doc.text(), "intro\nours line\noutro\n");
        assert_eq!(h.state_mut().conflict_count(), 0);
        assert!(h.state_mut().doc.undo());
        assert_eq!(h.state().doc.text(), src);
        assert_eq!(h.state_mut().conflict_count(), 1);

        // 2. Rebase operation: labels flip to upstream/my commit; clicking "Keep my commit" keeps theirs.
        h.state_mut().conflict_operation = Some("rebase".into());
        h.run_steps(2);
        assert!(h.query_by_label("Keep upstream (HEAD)").is_some());
        h.get_by_label("Keep my commit").click();
        h.run_steps(2);
        assert_eq!(h.state().doc.text(), "intro\ntheirs line\noutro\n");
        assert!(h.state_mut().doc.undo());
        assert_eq!(h.state().doc.text(), src);

        // 3. Unbalanced markers disable resolution and leave the document intact.
        let broken = "intro\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch\n>>>>>>> stray\n";
        let mut ed_bad = Editor::new(broken, true);
        ed_bad.conflict_operation = Some("merge".into());
        assert!(ed_bad.has_unbalanced_conflicts());
        let mut h_bad = crate::testing::cpu_harness_state(
            [620.0, 260.0],
            p,
            move |ui, ed: &mut Editor| {
                let rect = ui.ctx().content_rect();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                let _ = show(
                    &mut child,
                    &p,
                    ed,
                    &style(),
                    egui::Id::unique("ed-ov4-unbalanced"),
                    "Editor",
                    &Lookups::default(),
                    &mut crate::writing::Checks::default(),
                );
            },
            ed_bad,
        );
        h_bad.run_steps(3);
        let btn = h_bad.get_by_label("Keep mine (HEAD)");
        assert!(
            btn.accesskit_node().is_disabled(),
            "unbalanced conflict markers must disable one-click resolution buttons"
        );
        assert_eq!(h_bad.state().doc.text(), broken);
    }

    #[test]
    fn bug191_macos_and_non_macos_delete_modifiers() {
        let mac_cmd = Modifiers {
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        let alt = Modifiers {
            alt: true,
            ..Modifiers::NONE
        };
        let ctrl = Modifiers {
            ctrl: true,
            command: true,
            ..Modifiers::NONE
        };

        // macOS: Cmd -> Line, Option/Alt -> Word, plain -> Char.
        assert_eq!(delete_scope(true, mac_cmd), DeleteScope::Line);
        assert_eq!(delete_scope(true, alt), DeleteScope::Word);
        assert_eq!(delete_scope(true, Modifiers::NONE), DeleteScope::Char);
        assert_eq!(delete_scope(true, ctrl), DeleteScope::Char);

        // Non-macOS: Ctrl -> Word, Alt/plain -> Char.
        assert_eq!(delete_scope(false, ctrl), DeleteScope::Word);
        assert_eq!(delete_scope(false, alt), DeleteScope::Char);
        assert_eq!(delete_scope(false, Modifiers::NONE), DeleteScope::Char);

        let indent = Indent::Spaces(2);

        // macOS Cmd+Backspace deletes to line start without eating the previous newline.
        let mut doc = Doc::new("first\nhello world again\nlast");
        let pos = "first\nhello world".chars().count();
        doc.selection = Selection::cursor(pos);
        apply_delete(&mut doc, false, true, mac_cmd, indent, false);
        assert_eq!(doc.text(), "first\n again\nlast");
        // Pressing Cmd+Backspace again at column 0 is a no-op (does not join previous line).
        let ver = doc.version;
        apply_delete(&mut doc, false, true, mac_cmd, indent, false);
        assert_eq!(doc.text(), "first\n again\nlast");
        assert_eq!(doc.version, ver);

        // macOS Cmd+Delete deletes to line end without eating the trailing newline.
        let mut doc = Doc::new("first\nhello world again\nlast");
        doc.selection = Selection::cursor("first\nhello".chars().count());
        apply_delete(&mut doc, true, true, mac_cmd, indent, false);
        assert_eq!(doc.text(), "first\nhello\nlast");
        let ver = doc.version;
        apply_delete(&mut doc, true, true, mac_cmd, indent, false);
        assert_eq!(doc.text(), "first\nhello\nlast");
        assert_eq!(doc.version, ver);

        // macOS Option+Backspace / Option+Delete still delete by word.
        let mut doc = Doc::new("hello world again");
        doc.selection = Selection::cursor("hello world".chars().count());
        apply_delete(&mut doc, false, true, alt, indent, false);
        assert_eq!(doc.text(), "hello  again");
        apply_delete(&mut doc, true, true, alt, indent, false);
        assert_eq!(doc.text(), "hello ");

        // Non-macOS Ctrl+Backspace / Ctrl+Delete delete by word.
        let mut doc = Doc::new("hello world again");
        doc.selection = Selection::cursor("hello world".chars().count());
        apply_delete(&mut doc, false, false, ctrl, indent, false);
        assert_eq!(doc.text(), "hello  again");
        apply_delete(&mut doc, true, false, ctrl, indent, false);
        assert_eq!(doc.text(), "hello ");
    }

    #[test]
    fn bug190_completion_popup_anchor_updates_immediately_on_context_switch() {
        let mut h = editor_harness_with_lookups(r"\beg", 4, Lookups::default());
        h.state_mut().complete_wanted = Some(true);
        h.run_steps(2);
        let before_rect = {
            let c = h
                .state()
                .completion
                .as_ref()
                .expect("expected initial \\begin completion");
            assert_eq!(c.items[0].0.label, r"\begin");
            c.rect
        };
        assert!(before_rect.width() > 0.0);

        // Press Enter to accept `\begin`, which inserts `\begin{` and opens environment completions
        // starting at column 7 (after `\begin{`) on the very same frame.
        h.key_press(Key::Enter);
        h.step();
        assert_eq!(h.state().doc.text(), r"\begin{");
        let after_rect = h
            .state()
            .completion
            .as_ref()
            .expect("expected immediate environment completion after \\begin{")
            .rect;
        assert!(
            after_rect.left() > before_rect.left() + 20.0,
            "BUG-190: popup anchor must jump immediately from \\beg ({}) to \\begin{{ ({}) without 1-frame lag",
            before_rect.left(),
            after_rect.left()
        );
    }
}
