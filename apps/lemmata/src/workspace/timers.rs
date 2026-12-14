//! Debounce deadlines and generation counters that order asynchronous project work.

use std::time::Instant;

/// Deadlines and generation numbers shared by analysis, macro sync, LSP and arXiv preflight.
///
/// Kept together because every field is a "when may this run / which answer is current" marker
/// rather than project data: they are reset or bumped by scheduling code, never rendered.
#[derive(Default)]
pub struct Timers {
    /// The project is read and analysed again at this time: saves come in bursts while typing.
    pub(super) analysis_due: Option<Instant>,
    /// Debounced 400 ms live preamble macro sync deadline for unsaved `.tex`/`.sty` edits (`WR-1`).
    pub(super) macro_sync_due: Option<(String, Instant)>,
    /// Generation of the last scheduled project analysis, so stale results are dropped.
    pub(super) analysis_seq: u64,
    /// Generation of the last arXiv preflight request, so stale results are dropped.
    pub(super) arxiv_preflight_seq: u64,
    /// Generation of the last Pre-Flight Check gather, so stale answers are dropped.
    pub(super) preflight_seq: u64,
    /// Generation counter for off-thread LSP reference resolution (`BUG-163`).
    pub(super) references_seq: u64,
}
