//! The write lifecycle: open buffers, writes in flight, tabs waiting on a save, deferred
//! reloads and post-write actions.

use super::*;

/// Save bookkeeping for the open project.
#[derive(Default)]
pub struct Saves {
    pub buffers: Buffers,
    /// Writes under way, so a file is never written twice at once.
    pub(super) in_flight: HashSet<String>,
    /// Tabs that close once their save succeeds.
    pub(super) closing_after_save: HashSet<String>,
    /// Saves that don't start a build (Recompile, exports and settings changes build themselves).
    pub(super) no_build: HashSet<String>,
    /// Saves the autosave timer started; their build waits a little longer.
    pub(super) auto_writes: HashSet<String>,
    /// Files whose disk version the user chose over theirs, until it's read.
    pub(super) reloading: HashSet<String>,
    /// Run once every write in flight has finished (changes on disk that must not lose edits).
    pub after_writes: Vec<AfterWrites>,
    pub save_error: Option<(String, String)>,
}
