//! Derived project analysis: headings and outline, word count, completion lookups, spell language
//! detection and the caches that keep re-analysis off the UI thread.

use super::*;

/// Wholesale-recomputed project data and its caches.
#[derive(Default)]
pub struct Analysis {
    pub headings: Vec<Heading>,
    /// Precomputed O(N) outline subtree totals and fold keys (`BUG-162`).
    pub outline_meta: chrome::OutlineMeta,
    pub total_words: u32,
    /// Labels, citation keys, packages, files and snippets, for completion and hover cards.
    pub lookups: crate::editor::complete::Lookups,
    /// The main file's language from babel or polyglossia, for "auto".
    pub(super) detected: &'static str,
    /// Cached `\include` chapters from `info.main` so Project Settings and the Chapters menu avoid
    /// UI-thread disk I/O when `main.tex` is closed (`BUG-163`, `OV-8`).
    pub(super) cached_main_chapters: Option<Vec<String>>,
    /// Cached detection of an uncommented `\includeonly{...}` in `info.main` when closed (`OV-8`).
    pub(super) cached_main_has_includeonly: bool,
    /// Per-version cache of `(main_path, doc_version, included_chapters, has_live_includeonly)`
    /// for an open `main.tex` buffer (`OV-8`).
    pub(super) live_main_scan: std::cell::RefCell<Option<LiveMainScan>>,
    /// Cached `\input`/`\include`/`\subfile` include graph of `info.main` for offline duplicate-label
    /// tie-breaking without UI-thread disk I/O (`WF-1`).
    pub(super) target_include_graph: HashSet<String>,
    /// Last project-analysis `macro_text` (included preamble files + main preamble, `WR-1`).
    pub(super) analysis_macro_text: String,
    /// On-disk preamble of `info.main` so live main edits replace it cleanly while preserving
    /// `\input`'d preamble files (`WR-1`).
    pub(super) disk_main_preamble: Option<String>,
    /// Last on-disk contents of non-main `.tex`/`.sty`/`.cls` preamble buffers (`WR-1`).
    pub(super) disk_preamble_files: HashMap<String, String>,
    /// Non-main buffers that have contributed live macro definitions (so deleting their last
    /// definition still re-syncs cleanly, `WR-1`).
    pub(super) live_preamble_paths: HashSet<String>,
    /// Last combined macro source sent to `writing::render::set_macro_defs` (`WR-1`).
    pub(super) last_synced_macro_text: String,
}
