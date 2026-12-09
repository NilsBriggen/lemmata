//! The open-file set: editor and viewer tabs, their order, pinning, closing, and the session
//! restore that rebuilds them.

use super::*;

/// Every open tab with the editor or viewer showing it.
#[derive(Default)]
pub struct Tabs {
    /// Open tabs in display order.
    pub(crate) list: Vec<String>,
    pub(crate) active: Option<String>,
    pub(crate) pinned: Vec<String>,
    /// Recently closed tabs, newest first.
    pub(crate) closed: Vec<String>,
    pub(crate) editors: HashMap<String, Editor>,
    /// Images and PDFs open in tabs.
    pub(crate) viewers: HashMap<String, viewer::Viewer>,
    /// Pending `latexdiff` banners to attach when `Msg::Viewed` loads/reloads a diff PDF (`OV-3`).
    pub(super) pending_diff_banners: HashMap<String, viewer::DiffBanner>,
    /// Most recently focused `.tex` editor tab, targeted by `"Insert in editor"` from `Viewer::Image` (`OV-7`).
    pub(super) last_tex_editor: Option<String>,
    /// Files to open when the session is restored, in order, and which is active.
    pub(super) restoring: Option<(Vec<String>, Option<String>)>,
    /// Lines and optional 0-based char columns the session or LSP wants the cursor on, applied when the file opens.
    pub(super) pending_line: HashMap<String, usize>,
    pub(super) pending_col: HashMap<String, usize>,
    /// Folds the session remembers for files not open yet (first lines, 1-based).
    pub(super) pending_folds: HashMap<String, Vec<usize>>,
}
