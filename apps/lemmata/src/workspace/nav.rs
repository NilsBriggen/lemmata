//! Navigation and recency state: back/forward history and the palette's most-recently-used lists
//! (`OV-11`, `WF-2`, `WF-3`).

use super::NavHistory;
use crate::paths::FileKey;

/// Everything the palette and the editor's back/forward history remember between frames.
#[derive(Default)]
pub struct Nav {
    /// Bounded editor back/forward navigation history (`WF-2`).
    pub history: NavHistory,
    /// Recently opened projects mirrored from `App::recents` for `~` project switching (`OV-11`).
    pub(crate) projects: Vec<crate::store::Recent>,
    /// Pending project path chosen in the palette to emit `Action::SwitchProject` (`OV-11`).
    pub(crate) pending_switch_project: Option<String>,
    /// Most-recently-used project files for palette MRU boost (cap 20, `WF-3`).
    pub(crate) recent_files: std::collections::VecDeque<FileKey>,
    /// Most-recently-used command palette IDs for palette MRU boost (cap 15, `WF-3`).
    pub(crate) recent_commands: std::collections::VecDeque<String>,
}

impl Nav {
    /// Updates the in-memory recent projects mirror used by `~` palette switching (`OV-11`).
    pub fn set_recent_projects(&mut self, recents: &[crate::store::Recent]) {
        if self.projects.as_slice() != recents {
            self.projects = recents.to_vec();
        }
    }

    /// Records `path` as most recently used in the workspace (cap 20, `WF-3`).
    pub(super) fn record_recent_file(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        let path = FileKey::from(path);
        self.recent_files.retain(|p| *p != path);
        self.recent_files.push_front(path);
        while self.recent_files.len() > 20 {
            self.recent_files.pop_back();
        }
    }

    /// Records command `id` as most recently run in the palette (cap 15, `WF-3`).
    pub(super) fn record_recent_command(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        self.recent_commands.retain(|c| c != id);
        self.recent_commands.push_front(id.to_owned());
        while self.recent_commands.len() > 15 {
            self.recent_commands.pop_back();
        }
    }
}
