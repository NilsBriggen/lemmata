//! Left-sidebar state: which tool panel is active, its loaded data, and the References panel's
//! selection and focus.

use super::*;

/// The sidebar's tool state.
pub struct Panels {
    /// The active tool or navigation panel in the left sidebar.
    pub side_panel: panels::SidePanel,
    pub(super) side_panel_loaded: bool,
    pub comments: panels::Comments,
    pub todos: panels::Todos,
    pub git: panels::Git,
    pub history: history::History,
    /// Project search, in the sidebar's place.
    pub search: Option<search::ProjectSearch>,
    /// Find references' list: file, line (1-based), column, and the line's text.
    pub references: Option<Vec<(String, usize, usize, String)>>,
    /// Active row index in the References panel (`WF-1`).
    pub references_selected: usize,
    /// Scroll the selected row of the References panel into view on the next frame.
    pub(super) references_scroll: bool,
    /// True while arrow/Enter keys drive the References panel (`WF-1`).
    pub(super) references_focused: bool,
    /// Symbol `(kind, name)` shown in the References panel header (`WF-1`).
    pub(super) references_symbol: Option<(lemmata_project::symbols::Kind, String)>,
    /// Pending LSP definition/references query `(file, 0-based line, 0-based col, is_refs)` so an
    /// empty LSP answer falls back to offline resolution (`WF-1`).
    pub(super) pending_goto: Option<(String, usize, usize, bool)>,
}

impl Default for Panels {
    fn default() -> Self {
        Self {
            side_panel: panels::SidePanel::Files,
            side_panel_loaded: false,
            comments: Default::default(),
            todos: Default::default(),
            git: Default::default(),
            history: Default::default(),
            search: None,
            references: None,
            references_selected: 0,
            references_scroll: false,
            references_focused: false,
            references_symbol: None,
            pending_goto: None,
        }
    }
}
