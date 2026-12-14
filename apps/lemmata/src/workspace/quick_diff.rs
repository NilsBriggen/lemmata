//! Quick latexdiff: "Compare the PDF with…" in the command palette. One list of everything a
//! diff PDF can be made against, the last commit, the recent commits, the snapshots and any
//! revision typed by hand, so no trip through the History panel is needed.

use super::Workspace;
use super::palette::{Cmd, Item};
use crate::backend::Backend;
use crate::icons;
use crate::store::Settings;
use lemmata_git::Commit;
use lemmata_history::{DiffMode, Snapshot};

/// A revision typed into the picker, when it could be one: a hash, tag, branch or expression such
/// as `HEAD~3` or `v1.0^`. It is only a first filter; Git has the last word, and says so when the
/// revision does not exist. Nothing starting with `-` gets through (it would read as an option).
pub fn rev_candidate(typed: &str) -> Option<String> {
    let q = typed.trim();
    let bad = |c: char| c.is_whitespace() || c.is_control() || "\\:?*[\"'`$;&|<>".contains(c);
    (!q.is_empty() && q.len() <= 120 && !q.starts_with('-') && !q.chars().any(bad))
        .then(|| q.to_owned())
}

/// The label a diff shows in its banner, the same as the History panel writes.
pub fn commit_label(c: &Commit) -> String {
    format!("{} ({})", c.hash, c.subject)
}

pub fn snapshot_label(s: &Snapshot) -> String {
    format!("{} · {}", s.label, crate::when::medium_secs(s.time))
}

/// The row for a revision typed by hand.
pub fn typed_item(rev: &str) -> Item {
    Item {
        label: format!("Revision {rev}"),
        detail: "Any commit, tag or branch".into(),
        search_extra: String::new(),
        mru_rank: None,
        icon: Some(icons::GIT_BRANCH),
        cmd: Cmd::DiffGit(rev.to_owned(), rev.to_owned()),
    }
}

/// Everything to pick from, best first: the last commit, then the commits, then the snapshots
/// (newest first, as the History panel lists them).
pub fn items(snapshots: &[Snapshot], commits: &[Commit]) -> Vec<Item> {
    let mut out = vec![Item {
        label: "Last commit (HEAD)".into(),
        detail: "What changed since the last commit".into(),
        search_extra: "head".into(),
        mru_rank: None,
        icon: Some(icons::GIT_BRANCH),
        cmd: Cmd::DiffGit("HEAD".into(), "HEAD (last commit)".into()),
    }];
    out.extend(commits.iter().map(|c| Item {
        label: if c.subject.trim().is_empty() {
            "(no message)".into()
        } else {
            c.subject.clone()
        },
        detail: format!(
            "{} · {} · {}",
            c.hash.chars().take(7).collect::<String>(),
            c.author,
            c.date
        ),
        search_extra: c.hash.clone(),
        mru_rank: None,
        icon: Some(icons::GIT_BRANCH),
        cmd: Cmd::DiffGit(c.hash.clone(), commit_label(c)),
    }));
    out.extend(snapshots.iter().map(|s| Item {
        label: if s.label.trim().is_empty() {
            "Snapshot".into()
        } else {
            s.label.clone()
        },
        detail: format!("Snapshot · {}", crate::when::medium_secs(s.time)),
        search_extra: String::new(),
        mru_rank: None,
        icon: Some(icons::HISTORY),
        cmd: Cmd::DiffSnapshot(s.id.clone(), snapshot_label(s)),
    }));
    out
}

impl Workspace {
    /// What the picker offers right now, from what History and Git have already loaded.
    pub(super) fn diff_base_items(&self) -> Vec<Item> {
        items(
            &self.panels.history.snapshots,
            &self.panels.history.git_commits,
        )
    }

    /// A sum of what is loaded, to see when the picker's list has gone stale.
    pub(super) fn diff_base_signature(&self) -> (usize, usize) {
        (
            self.panels.history.snapshots.len(),
            self.panels.history.git_commits.len(),
        )
    }

    /// Opens the picker, and asks for the commits and snapshots when they are not loaded yet.
    pub(super) fn open_diff_picker(&mut self, backend: &Backend, settings: &Settings) {
        if self.panels.history.git_commits.is_empty() && !self.panels.history.git_loading {
            self.load_history_git(backend);
        }
        if self.panels.history.status.is_none() {
            self.load_history(backend);
        }
        self.open_palette(super::palette::Kind::DiffBase, settings);
    }

    /// Starts the diff PDF against a Git revision or a snapshot, unless one is running or the
    /// project is not trusted (it runs `latexdiff` and `git`).
    pub(super) fn quick_diff(&mut self, backend: &Backend, settings: &Settings, base: Cmd) {
        if !self.trusted {
            self.push_notice(
                super::Notice::new(
                    "Trust this project in Project settings to compare it with an older version.",
                    super::Tone::Error,
                )
                .action(super::NoticeAction::ProjectSettings),
            );
            return;
        }
        if self.panels.history.busy.is_some() {
            self.notice("A comparison is already being made.", super::Tone::Info);
            return;
        }
        match base {
            Cmd::DiffGit(rev, label) => {
                self.run_latexdiff_git(backend, settings, rev, label, DiffMode::Default);
            }
            Cmd::DiffSnapshot(id, label) => {
                // The snapshot run starts once the open files are written; show it is coming.
                self.panels.history.busy = Some("pdf");
                self.run_latexdiff_snapshot(backend, settings, id, label, DiffMode::Default);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
