//! Modal dialogs and pickers drawn over the editor: symbol palette, citation picker, BibTeX
//! manager, figure/table insert dialogs, rename, project settings, arXiv preflight, the word-count
//! sheet and the shortcuts sheet.

use super::*;

/// Every modal overlay, so `modal_open()` and `show()` can consult them as one.
#[derive(Default)]
pub struct Overlays {
    /// The symbol palette, while open.
    pub symbols: Option<symbols::SymbolPalette>,
    pub cite: Option<bib::CitePicker>,
    pub bib_manager: Option<bib::BibManager>,
    pub figure: Option<insert::FigureDialog>,
    pub table: Option<insert::TableDialog>,
    pub rename: Option<rename::RenameSymbol>,
    pub project_settings: Option<project_settings::ProjectSettings>,
    /// Unified `Export for arXiv…` submission preflight modal (`OV-6`).
    pub arxiv_preflight: Option<ArxivPreflight>,
    /// The Pre-Flight Check: submission checks with click-to-jump and the arXiv CTA (`v4.9.0`).
    pub preflight: Option<preflight::Preflight>,
    pub palette: Option<palette::Palette>,
    pub words: Option<sheets::Words>,
    /// The shortcuts sheet, with its search.
    pub shortcut_sheet: Option<String>,
}
