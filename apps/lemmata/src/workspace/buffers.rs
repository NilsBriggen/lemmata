//! What is known about the open files' saved state (session.svelte.ts `Buffers`): unsaved edits,
//! autosave deadlines, conflicts with other programs and failed saves. The editors hold the text;
//! this keeps the rules that keep edits safe, so they can be tested without a UI.

use crate::paths::FileKey;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// FNV-1a over the UTF-8 bytes: the hash `write_text` compares with the disk.
pub fn content_hash(text: &str) -> u32 {
    lemmata_shell::files::content_hash(text.as_bytes())
}

#[derive(Debug, PartialEq)]
pub enum WriteResult {
    Saved,
    Conflict,
    Error(String),
}

/// What to do about a file that changed on disk.
#[derive(Debug, PartialEq)]
pub enum OutsideChange {
    Ignore,
    Conflict,
    Reload,
}

#[derive(Default)]
pub struct Buffers {
    /// What the disk holds, as far as the app knows: last read or written.
    pub last_saved: HashMap<FileKey, String>,
    pub dirty: HashSet<FileKey>,
    /// Changed by another program while they had unsaved edits here: the user decides.
    pub conflicts: Vec<FileKey>,
    pub failed: Vec<FileKey>,
    deadlines: HashMap<FileKey, Instant>,
    /// Current autosave delay (ms; 0 = manual save only), kept in sync with app `Settings` so
    /// async `Workspace::job` callbacks that mutate a buffer without `&Settings` still schedule
    /// autosaves accurately (BUG-024 / BUG-075).
    pub autosave_ms: u64,
}

impl Buffers {
    /// Paths with edits not on disk yet, sorted.
    pub fn unsaved(&self) -> Vec<FileKey> {
        let mut v: Vec<FileKey> = self.dirty.iter().cloned().collect();
        v.sort();
        v
    }

    pub fn is_dirty(&self, path: &str) -> bool {
        self.dirty.contains(path)
    }

    /// Text read from disk.
    pub fn loaded(&mut self, path: &str, text: &str) {
        self.last_saved.insert(path.into(), text.into());
    }

    /// An edit: unsaved until the autosave delay passes (never while in conflict). 0 ms saves only on request.
    pub fn edit(&mut self, path: &str, now: Instant, autosave_ms: u64) {
        self.dirty.insert(path.into());
        self.schedule(path, now, autosave_ms);
    }

    pub fn schedule(&mut self, path: &str, now: Instant, autosave_ms: u64) {
        self.deadlines.remove(path);
        if autosave_ms > 0 && !self.conflicts.iter().any(|c| c == path) {
            self.deadlines
                .insert(path.into(), now + Duration::from_millis(autosave_ms));
        }
    }

    /// Files whose autosave delay has passed; their deadlines are cleared.
    pub fn due(&mut self, now: Instant) -> Vec<FileKey> {
        let mut due: Vec<FileKey> = self
            .deadlines
            .iter()
            .filter(|(_, t)| **t <= now)
            .map(|(p, _)| p.clone())
            .collect();
        due.sort();
        for p in &due {
            self.deadlines.remove(p);
        }
        due
    }

    /// The next deadline, so the UI wakes up for it.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadlines.values().min().copied()
    }

    /// What to write for `path`: the hash the disk must still have, or None when there is nothing
    /// to save (not dirty, or in conflict). `None` inside means "write whatever is there".
    pub fn begin_write(&mut self, path: &str) -> Option<Option<u32>> {
        self.deadlines.remove(path);
        if !self.dirty.contains(path) || self.conflicts.iter().any(|c| c == path) {
            return None;
        }
        Some(self.last_saved.get(path).map(|t| content_hash(t)))
    }

    /// The write of `written` finished. `current` is the editor's text now: typing that continued
    /// while the write was in flight stays unsaved.
    pub fn finish_write(
        &mut self,
        path: &str,
        written: &str,
        current: &str,
        result: Result<(), String>,
        now: Instant,
        autosave_ms: u64,
    ) -> WriteResult {
        match result {
            Err(e) if e.starts_with("conflict:") => {
                self.conflict(path);
                WriteResult::Conflict
            }
            Err(e) => {
                if !self.failed.iter().any(|f| f == path) {
                    self.failed.push(path.into());
                }
                WriteResult::Error(e)
            }
            Ok(()) => {
                self.last_saved.insert(path.into(), written.into());
                self.failed.retain(|f| f != path);
                if current == written {
                    self.dirty.remove(path);
                } else {
                    self.schedule(path, now, autosave_ms);
                }
                WriteResult::Saved
            }
        }
    }

    pub fn conflict(&mut self, path: &str) {
        self.deadlines.remove(path);
        if !self.conflicts.iter().any(|c| c == path) {
            self.conflicts.push(path.into());
        }
    }

    /// The user picked a side. Mine: the next write goes over the other program's version.
    /// Disk: ours is dropped (the caller reloads the file).
    pub fn resolve(&mut self, path: &str, keep_mine: bool) {
        self.conflicts.retain(|c| c != path);
        if keep_mine {
            self.last_saved.remove(path);
        } else {
            self.reset(path);
        }
    }

    /// Forgets the saved state, so the file is read from disk the next time it's shown.
    pub fn reset(&mut self, path: &str) {
        self.deadlines.remove(path);
        self.last_saved.remove(path);
        self.dirty.remove(path);
    }

    /// The file was closed or removed: nothing of it is kept, and no pending save runs.
    pub fn forget(&mut self, path: &str) {
        self.reset(path);
        self.conflicts.retain(|c| c != path);
        self.failed.retain(|c| c != path);
    }

    /// Another program changed `path`; `disk` is its text now and `current` the editor's.
    pub fn outside_change(
        &mut self,
        path: &str,
        disk: &str,
        current: Option<&str>,
    ) -> OutsideChange {
        // Our own read or write echoing back, or exactly what the editor has, isn't a change.
        if self.last_saved.get(path).is_some_and(|t| t == disk) {
            return OutsideChange::Ignore;
        }
        if current == Some(disk) {
            self.last_saved.insert(path.into(), disk.into());
            return OutsideChange::Ignore;
        }
        if self.dirty.contains(path) {
            self.conflict(path);
            return OutsideChange::Conflict;
        }
        OutsideChange::Reload
    }

    /// A file or folder moved: unsaved marks, saved baselines and conflicts follow.
    pub fn rename(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        let inside = |p: &str| p == from || p.starts_with(&format!("{from}/"));
        let overwrites = |p: &str| p == to || p.starts_with(&format!("{to}/"));
        let moved = |p: &str| {
            if p == from {
                to.to_owned()
            } else if inside(p) {
                format!("{to}{}", &p[from.len()..])
            } else {
                p.to_owned()
            }
        };
        let mut next_saved = HashMap::with_capacity(self.last_saved.len());
        let mut renamed_saved = Vec::new();
        for (p, t) in self.last_saved.drain() {
            if inside(&p) {
                renamed_saved.push((FileKey::from(moved(&p)), t));
            } else if !overwrites(&p) {
                next_saved.insert(p, t);
            }
        }
        next_saved.extend(renamed_saved);
        self.last_saved = next_saved;
        // A pending autosave moves with its file.
        let mut next_deadlines = HashMap::with_capacity(self.deadlines.len());
        let mut renamed_deadlines = Vec::new();
        for (p, t) in self.deadlines.drain() {
            if inside(&p) {
                renamed_deadlines.push((FileKey::from(moved(&p)), t));
            } else if !overwrites(&p) {
                next_deadlines.insert(p, t);
            }
        }
        next_deadlines.extend(renamed_deadlines);
        self.deadlines = next_deadlines;
        self.dirty = self
            .dirty
            .iter()
            .filter(|p| inside(p) || !overwrites(p))
            .map(|p| FileKey::from(moved(p)))
            .collect();
        let dedup_moved = |list: &[FileKey]| {
            let mut seen = HashSet::with_capacity(list.len());
            let mut out = Vec::with_capacity(list.len());
            for p in list {
                if inside(p) || !overwrites(p) {
                    let m = FileKey::from(moved(p));
                    if seen.insert(m.clone()) {
                        out.push(m);
                    }
                }
            }
            out
        };
        self.conflicts = dedup_moved(&self.conflicts);
        self.failed = dedup_moved(&self.failed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(t: Instant, n: u64) -> Instant {
        t + Duration::from_millis(n)
    }

    #[test]
    fn autosaves_after_the_delay_once_and_not_when_off() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("a.tex", "x");
        b.edit("a.tex", t, 600);
        b.edit("a.tex", ms(t, 300), 600); // typing restarts the delay
        assert!(b.due(ms(t, 899)).is_empty());
        assert_eq!(b.due(ms(t, 900)), vec!["a.tex"]);
        assert!(b.due(ms(t, 5000)).is_empty());
        let mut off = Buffers::default();
        off.edit("a.tex", t, 0);
        assert!(off.due(ms(t, 10_000)).is_empty());
    }

    #[test]
    fn saves_and_keeps_edits_typed_during_the_write_unsaved() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("a.tex", "one");
        b.edit("a.tex", t, 600);
        assert_eq!(b.begin_write("a.tex"), Some(Some(content_hash("one"))));
        // "three" was typed while "two" was being written.
        assert_eq!(
            b.finish_write("a.tex", "two", "three", Ok(()), t, 600),
            WriteResult::Saved
        );
        assert!(b.is_dirty("a.tex"));
        assert_eq!(b.due(ms(t, 600)), vec!["a.tex"]);
        assert_eq!(b.begin_write("a.tex"), Some(Some(content_hash("two"))));
        assert_eq!(
            b.finish_write("a.tex", "three", "three", Ok(()), t, 600),
            WriteResult::Saved
        );
        assert!(!b.is_dirty("a.tex"));
        assert_eq!(b.begin_write("a.tex"), None, "nothing left to save");
    }

    #[test]
    fn never_writes_over_another_programs_change_and_pauses_autosave() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("a.tex", "base");
        b.edit("a.tex", t, 600);
        b.begin_write("a.tex");
        assert_eq!(
            b.finish_write(
                "a.tex",
                "mine",
                "mine",
                Err("conflict: changed".into()),
                t,
                600
            ),
            WriteResult::Conflict
        );
        assert_eq!(b.conflicts, vec!["a.tex"]);
        b.edit("a.tex", t, 600);
        assert!(b.due(ms(t, 5000)).is_empty());
        assert_eq!(b.begin_write("a.tex"), None);
        // Keep mine: the next write doesn't check the disk.
        b.resolve("a.tex", true);
        assert_eq!(b.begin_write("a.tex"), Some(None));
        assert!(b.conflicts.is_empty());
    }

    #[test]
    fn drops_its_copy_when_the_user_takes_the_disk() {
        let mut b = Buffers::default();
        b.loaded("a.tex", "base");
        b.edit("a.tex", Instant::now(), 600);
        b.conflict("a.tex");
        b.resolve("a.tex", false);
        assert!(!b.last_saved.contains_key("a.tex"));
        assert!(!b.is_dirty("a.tex"));
        assert!(b.conflicts.is_empty());
    }

    #[test]
    fn tells_its_own_writes_from_outside_changes() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("a.tex", "one");
        assert_eq!(
            b.outside_change("a.tex", "one", Some("one")),
            OutsideChange::Ignore
        );
        b.edit("a.tex", t, 600);
        assert_eq!(
            b.outside_change("a.tex", "two", Some("two")),
            OutsideChange::Ignore
        );
        assert_eq!(b.last_saved["a.tex"], "two");
        assert_eq!(
            b.outside_change("a.tex", "other", Some("three")),
            OutsideChange::Conflict
        );
        assert_eq!(b.conflicts, vec!["a.tex"]);
        let mut clean = Buffers::default();
        clean.loaded("b.tex", "x");
        assert_eq!(
            clean.outside_change("b.tex", "y", Some("x")),
            OutsideChange::Reload
        );
    }

    #[test]
    fn keeps_a_failed_save_listed_until_it_succeeds() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("a.tex", "x");
        b.edit("a.tex", t, 600);
        assert_eq!(
            b.finish_write("a.tex", "y", "y", Err("disk full".into()), t, 600),
            WriteResult::Error("disk full".into())
        );
        assert!(b.is_dirty("a.tex"));
        assert_eq!(b.failed, vec!["a.tex"]);
        assert_eq!(
            b.finish_write("a.tex", "y", "y", Ok(()), t, 600),
            WriteResult::Saved
        );
        assert!(b.failed.is_empty());
    }

    #[test]
    fn renames_carry_marks_and_closed_files_are_forgotten() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("ch/a.tex", "a");
        b.edit("ch/a.tex", t, 600);
        b.conflict("ch/a.tex");
        b.rename("ch", "chapters");
        assert!(b.is_dirty("chapters/a.tex"));
        assert_eq!(b.conflicts, vec!["chapters/a.tex"]);
        assert!(!b.last_saved.contains_key("ch/a.tex"));
        b.loaded("main.tex", "m");
        b.edit("main.tex", t, 600);
        b.forget("main.tex");
        assert!(
            b.due(ms(t, 5000)).is_empty(),
            "a closed file's pending save never runs"
        );
        assert_eq!(b.unsaved(), vec!["chapters/a.tex"]);
    }

    #[test]
    fn a_renamed_file_still_autosaves() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("ch/a.tex", "a");
        b.edit("ch/a.tex", t, 600);
        b.rename("ch", "chapters");
        assert_eq!(b.due(ms(t, 700)), vec!["chapters/a.tex"]);
    }

    #[test]
    fn the_hash_matches_the_shell_and_the_svelte_app() {
        // contentHash("") in contentHash.ts is the FNV-1a offset basis.
        assert_eq!(content_hash(""), 0x811c9dc5);
        assert_eq!(content_hash("a"), 0xe40c292c);
    }

    #[test]
    fn rename_preserves_last_saved_conflict_baseline_for_files_and_folders() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("a.tex", "original");
        b.loaded("other.tex", "keep");
        b.edit("a.tex", t, 600);
        b.rename("a.tex", "b.tex");
        assert!(!b.last_saved.contains_key("a.tex"));
        assert_eq!(
            b.last_saved.get("b.tex").map(String::as_str),
            Some("original")
        );
        assert_eq!(
            b.begin_write("b.tex"),
            Some(Some(content_hash("original"))),
            "renamed file must retain its expected disk hash to prevent silent overwrite"
        );
        // Folder rename remaps nested files without disturbing sibling prefixes.
        b.loaded("ch/one.tex", "first");
        b.loaded("ch/sub/two.tex", "second");
        b.loaded("ch2/stay.tex", "untouched");
        b.edit("ch/one.tex", t, 600);
        b.edit("ch/sub/two.tex", t, 600);
        b.rename("ch", "chapters");
        assert!(!b.last_saved.contains_key("ch/one.tex"));
        assert!(!b.last_saved.contains_key("ch/sub/two.tex"));
        assert_eq!(
            b.begin_write("chapters/one.tex"),
            Some(Some(content_hash("first")))
        );
        assert_eq!(
            b.begin_write("chapters/sub/two.tex"),
            Some(Some(content_hash("second")))
        );
        assert_eq!(
            b.last_saved.get("ch2/stay.tex").map(String::as_str),
            Some("untouched")
        );
        assert_eq!(
            b.last_saved.get("other.tex").map(String::as_str),
            Some("keep")
        );
    }

    #[test]
    fn rename_handles_noop_and_overwrite_baselines_without_stale_hashes() {
        let t = Instant::now();
        let mut b = Buffers::default();
        b.loaded("same.tex", "unchanged");
        b.rename("same.tex", "same.tex");
        assert_eq!(
            b.last_saved.get("same.tex").map(String::as_str),
            Some("unchanged"),
            "no-op rename must preserve last_saved"
        );

        // Overwriting rename when `from` has a baseline: `from`'s baseline replaces `to`'s.
        b.loaded("src.tex", "from-src");
        b.loaded("dst.tex", "old-dst");
        b.edit("src.tex", t, 600);
        b.rename("src.tex", "dst.tex");
        assert_eq!(
            b.begin_write("dst.tex"),
            Some(Some(content_hash("from-src")))
        );

        // Overwriting rename when `from` has NO baseline: stale `to` baseline must be cleared,
        // and duplicate conflict/failed entries must be deduplicated.
        let mut c = Buffers::default();
        c.loaded("target.tex", "stale-target");
        c.edit("fresh.tex", t, 600);
        c.conflict("fresh.tex");
        c.conflict("target.tex");
        c.failed.push("fresh.tex".into());
        c.failed.push("target.tex".into());
        c.rename("fresh.tex", "target.tex");
        assert!(!c.last_saved.contains_key("target.tex"));
        assert_eq!(c.conflicts, vec!["target.tex"]);
        assert_eq!(c.failed, vec!["target.tex"]);
        c.conflicts.clear();
        assert_eq!(c.begin_write("target.tex"), Some(None));
    }

    #[test]
    fn rename_drops_overwritten_dirty_conflict_and_failed_marks() {
        let t = Instant::now();
        let mut b = Buffers::default();
        // Clean file renamed over a dirty/conflicted/failed target drops the target's stale marks.
        b.loaded("clean.tex", "clean");
        b.loaded("target.tex", "old-target");
        b.edit("target.tex", t, 600);
        b.conflict("target.tex");
        b.failed.push("target.tex".into());
        // Unrelated file stays untouched.
        b.edit("keep.tex", t, 600);
        b.conflict("keep.tex");
        b.failed.push("keep.tex".into());

        b.rename("clean.tex", "target.tex");
        assert!(!b.is_dirty("target.tex"));
        assert_eq!(b.conflicts, vec!["keep.tex"]);
        assert_eq!(b.failed, vec!["keep.tex"]);
        assert!(b.is_dirty("keep.tex"));
        assert_eq!(
            b.last_saved.get("target.tex").map(String::as_str),
            Some("clean")
        );

        // Folder overwrite: stale marks inside overwritten folder are cleared while moved marks stay.
        let mut f = Buffers::default();
        f.loaded("src_dir/a.tex", "a");
        f.edit("src_dir/a.tex", t, 600);
        f.loaded("dst_dir/stale.tex", "stale");
        f.edit("dst_dir/stale.tex", t, 600);
        f.conflict("dst_dir/stale.tex");
        f.failed.push("dst_dir/stale.tex".into());

        f.rename("src_dir", "dst_dir");
        assert!(f.is_dirty("dst_dir/a.tex"));
        assert!(!f.is_dirty("dst_dir/stale.tex"));
        assert!(f.conflicts.is_empty());
        assert!(f.failed.is_empty());
    }
}
