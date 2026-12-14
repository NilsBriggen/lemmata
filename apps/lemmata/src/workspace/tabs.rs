//! The open-file set: editor and viewer tabs, their order, pinning, closing, and the session
//! restore that rebuilds them.

use super::*;
use crate::paths::FileKey;

/// Every open tab with the editor or viewer showing it.
#[derive(Default)]
pub struct Tabs {
    /// Open tabs in display order.
    pub(crate) list: Vec<FileKey>,
    pub(crate) active: Option<FileKey>,
    pub(crate) pinned: Vec<FileKey>,
    /// Recently closed tabs, newest first.
    pub(crate) closed: Vec<FileKey>,
    pub(crate) editors: HashMap<FileKey, Editor>,
    /// Images and PDFs open in tabs.
    pub(crate) viewers: HashMap<FileKey, viewer::Viewer>,
    /// Pending `latexdiff` banners to attach when `Msg::Viewed` loads/reloads a diff PDF (`OV-3`).
    pub(super) pending_diff_banners: HashMap<FileKey, viewer::DiffBanner>,
    /// Most recently focused `.tex` editor tab, targeted by `"Insert in editor"` from `Viewer::Image` (`OV-7`).
    pub(super) last_tex_editor: Option<FileKey>,
    /// Files to open when the session is restored, in order, and which is active.
    pub(super) restoring: Option<(Vec<FileKey>, Option<FileKey>)>,
    /// Lines and optional 0-based char columns the session or LSP wants the cursor on, applied when the file opens.
    pub(super) pending_line: HashMap<FileKey, usize>,
    pub(super) pending_col: HashMap<FileKey, usize>,
    /// Folds the session remembers for files not open yet (first lines, 1-based).
    pub(super) pending_folds: HashMap<FileKey, Vec<usize>>,
}

impl Workspace {
    /// Pinned tabs always come first, in the order they were pinned.
    pub(crate) fn pin_first(&mut self) {
        let pinned: Vec<FileKey> = self
            .tabs
            .pinned
            .iter()
            .filter(|p| self.tabs.list.contains(p))
            .cloned()
            .collect();
        let rest: Vec<FileKey> = self
            .tabs
            .list
            .iter()
            .filter(|t| !self.tabs.pinned.contains(t))
            .cloned()
            .collect();
        self.tabs.list = pinned.into_iter().chain(rest).collect();
    }

    pub fn toggle_pin(&mut self, path: &str) {
        if self.tabs.pinned.iter().any(|p| p == path) {
            self.tabs.pinned.retain(|p| p != path);
        } else {
            self.tabs.pinned.push(path.into());
        }
        self.pin_first();
    }

    /// Closes a tab, saving it first; a failed save keeps the tab and its text.
    pub fn close_tab(&mut self, backend: &Backend, path: &str, settings: &Settings) {
        if self.saves.buffers.is_dirty(path) {
            if self.saves.buffers.conflicts.iter().any(|c| c == path) {
                self.conflict_deferred.remove(path);
                self.notice(
                    format!(
                        "{path} changed on disk: choose which version to keep before closing it."
                    ),
                    Tone::Info,
                );
                return;
            }
            // Saved now; the tab closes once the write succeeds.
            self.write(backend, path, settings);
            self.saves.closing_after_save.insert(path.into());
            return;
        }
        self.drop_tab(backend, path);
    }

    pub(crate) fn drop_tab(&mut self, backend: &Backend, path: &str) {
        if self.tabs.list.iter().any(|t| t == path) {
            self.tabs.closed.retain(|c| c != path);
            self.tabs.closed.insert(0, path.into());
            self.tabs.closed.truncate(10);
        }
        self.tabs.pinned.retain(|p| p != path);
        let at = self.tabs.list.iter().position(|t| t == path).unwrap_or(0);
        self.tabs.list.retain(|t| t != path);
        self.saves.buffers.forget(path);
        self.tabs.editors.remove(path);
        self.tabs.viewers.remove(path);
        self.tabs.pending_diff_banners.remove(path);
        if self.tabs.active.as_deref() == Some(path) {
            self.tabs.active = None;
            // The neighbour that took its place, not the last tab.
            if let Some(next) = self
                .tabs
                .list
                .get(at.min(self.tabs.list.len().saturating_sub(1)))
                .cloned()
            {
                self.open_file(backend, &next);
            }
        }
    }

    pub fn reopen_closed(&mut self, backend: &Backend) {
        while !self.tabs.closed.is_empty() {
            let path = self.tabs.closed.remove(0);
            // A file deleted since can't come back.
            if tree::find(&self.info.tree, &path).is_some() {
                self.open_file(backend, &path);
                return;
            }
        }
        self.notice("No closed tab to reopen.", Tone::Info);
    }
}
