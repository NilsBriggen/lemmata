//! Full-screen PDF presentation state: the presentation itself, deferred speaker notes, and the
//! annotated-PDF export that follows it.

use super::*;

/// Presentation mode and its follow-up export.
#[derive(Default)]
pub struct Presenting {
    /// Presenting the PDF full screen.
    pub presentation: Option<crate::pdf::present::Presentation>,
    /// Deferred off-thread load of Beamer `\note{...}` / `% NOTE:` speaker notes (`BUG-163`).
    pub(super) pending_present_notes: bool,
    /// Prompt shown after ending a presentation when annotations/notes were created.
    pub post_present_export: Option<PostPresentExport>,
    /// Snapshot of PDF bytes & presenter store held while the native save dialog is open.
    pub(crate) pending_annotated_export:
        Option<(std::sync::Arc<Vec<u8>>, crate::pdf::present::PresenterStore)>,
}
