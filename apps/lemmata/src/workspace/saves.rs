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
    pub(super) closing_after_save: HashSet<FileKey>,
    /// Saves that don't start a build (Recompile, exports and settings changes build themselves).
    pub(super) no_build: HashSet<FileKey>,
    /// Saves the autosave timer started; their build waits a little longer.
    pub(super) auto_writes: HashSet<FileKey>,
    /// Files whose disk version the user chose over theirs, until it's read.
    pub(super) reloading: HashSet<FileKey>,
    /// Run once every write in flight has finished (changes on disk that must not lose edits).
    pub after_writes: Vec<AfterWrites>,
    pub save_error: Option<(String, String)>,
}

impl Saves {
    /// Work the write lifecycle still has in flight, named for a test's settle timeout message.
    #[cfg(test)]
    pub(crate) fn pending_work(&self) -> Vec<&'static str> {
        let mut pending = Vec::new();
        if !self.in_flight.is_empty() {
            pending.push("a file write");
        }
        if !self.closing_after_save.is_empty() {
            pending.push("a tab closing after its save");
        }
        if !self.reloading.is_empty() {
            pending.push("a reload from disk");
        }
        if !self.after_writes.is_empty() {
            pending.push("an action waiting on the writes");
        }
        pending
    }
}

impl Workspace {
    /// Checks off-thread whether a conflicted file was deleted on disk (`BUG-163`).
    pub(crate) fn check_deleted_conflict(&self, backend: &Backend, path: crate::paths::FileKey) {
        let full = self.info.root.join(path.rel().as_path());
        Self::job(
            backend,
            move |_| full.exists(),
            move |ws, _, exists| {
                if !exists && ws.saves.buffers.conflicts.iter().any(|c| c == &path) {
                    ws.deleted_conflicts.insert(path);
                }
            },
        );
    }

    /// Applies an off-thread disk text reload result (from `Msg::DiskText` or `Workspace::reload`).
    pub(super) fn on_disk_text(
        &mut self,
        backend: &Backend,
        path: crate::paths::FileKey,
        result: Result<String, String>,
    ) {
        match result {
            Ok(disk) => {
                self.saves.reloading.remove(&path);
                let current = self.tabs.editors.get(&path).map(|e| e.doc.text());
                if self
                    .saves
                    .buffers
                    .outside_change(&path, &disk, current.as_deref())
                    == OutsideChange::Reload
                    && let Some(ed) = self.tabs.editors.get_mut(&path)
                {
                    // One undo step, so an outside change can be undone like any edit.
                    ed.doc.replace_all(&disk);
                    ed.doc.break_group();
                    ed.mark_reported();
                    self.saves.buffers.loaded(&path, &disk);
                    self.saves.buffers.dirty.remove(&path);
                    self.record_disk_tex_snapshot(&path, &disk);
                    if path == self.info.main {
                        self.analysis.detected = crate::writing::spell::detect_language(&disk);
                        // Reads main.tex: on a worker, whose `EngineChanged` event applies it.
                        backend.spawn(|shell| {
                            shell.sync_magic_engine();
                            Msg::Done(Ok(()))
                        });
                    }
                    if tree::is_tex(&path) {
                        self.sync_live_macros(&path);
                    }
                    self.sync_dirty_bib_lookups(&path);
                    self.sync_nav_history_edits();
                }
            }
            Err(e) => {
                // "Load the version on disk" that can't be read: the editor still has the user's
                // text, so it is theirs again to keep or (if deleted) discard.
                if self.saves.reloading.remove(&path) {
                    self.saves.buffers.dirty.insert(path.clone());
                    self.saves.buffers.conflict(&path);
                    self.conflict_deferred.remove(&path);
                    self.check_deleted_conflict(backend, path.clone());
                }
                self.notice(
                    format!("{path} changed outside Lemmata but could not be read: {e}"),
                    Tone::Error,
                );
            }
        }
    }

    pub(crate) fn autosave_ms(settings: &Settings) -> u64 {
        settings.autosave_ms.max(0.0) as u64
    }

    /// Starts writing `path` if it has unsaved edits and isn't in conflict.
    pub fn write(&mut self, backend: &Backend, path: &str, settings: &Settings) {
        if self.saves.in_flight.contains(path) {
            // Saved again once the write under way ends.
            self.saves
                .buffers
                .schedule(path, Instant::now(), Self::autosave_ms(settings).max(50));
            return;
        }
        let Some(ed) = self.tabs.editors.get(path) else {
            return;
        };
        let Some(expected) = self.saves.buffers.begin_write(path) else {
            return;
        };
        let text = ed.doc.text();
        self.saves.in_flight.insert(path.into());
        let p = path.to_owned();
        let key = FileKey::from(path);
        let (root, project) = (self.info.root.clone(), self.project);
        backend.spawn_project_write(project, p.clone(), move |shell| {
            let result = shell.write_text_path(&root, key.rel().as_path(), text.clone(), expected);
            Msg::FileWritten {
                project,
                path: p,
                written: text,
                result,
            }
        });
    }

    pub fn retry_save(&mut self, backend: &Backend, settings: &Settings) {
        let Some((path, _)) = &self.saves.save_error else {
            return;
        };
        if self.saves.in_flight.contains(path) {
            return;
        }
        let path = path.clone();
        if self.saves.buffers.conflicts.iter().any(|c| c == &path) {
            self.conflict_deferred.remove(&path);
            self.saves.save_error = None;
            self.open_error = None;
            self.saves.no_build.remove(&path);
            self.saves.closing_after_save.remove(&path);
            return;
        }
        self.saves.no_build.insert(path.clone().into());
        self.write(backend, &path, settings);
    }

    /// Ctrl+S: every unsaved file now.
    pub fn save_all(&mut self, backend: &Backend, settings: &Settings) {
        self.conflict_deferred.clear();
        let unsaved = self.saves.buffers.unsaved();
        // Everything was saved already, but the PDF covers one chapter: build them all now.
        if unsaved.is_empty() && self.build.partial.is_some() {
            self.build_soon(false, false);
        }
        for p in unsaved {
            self.write(backend, &p, settings);
        }
    }

    /// A write is under way.
    pub fn writing(&self) -> bool {
        !self.saves.in_flight.is_empty()
    }

    /// The session to remember for this project.
    pub fn session(&self) -> session::Session {
        let line = self
            .tabs
            .active
            .as_ref()
            .and_then(|a| self.tabs.editors.get(a))
            .map_or(1, |e| e.cursor_line());
        session::Session {
            tabs: self.tabs.list.clone(),
            active: self.tabs.active.clone(),
            line,
            collapsed: Some(self.collapsed.iter().cloned().collect()),
            pinned: Some(self.tabs.pinned.clone()),
            folds: Some(
                self.tabs
                    .editors
                    .iter()
                    .map(|(p, e)| (p.clone(), e.folds.lines(&e.doc)))
                    .chain(self.tabs.pending_folds.clone())
                    .filter(|(_, l)| !l.is_empty())
                    .collect(),
            ),
            pdf: if self.pane.has_pdf() {
                self.pane.view.position()
            } else {
                self.session_pdf.clone()
            },
        }
    }

    /// Autosave deadlines that passed.
    pub(crate) fn run_autosaves(&mut self, ui: &Ui, backend: &Backend, settings: &Settings) {
        let now = Instant::now();
        for p in self.saves.buffers.due(now) {
            self.saves.auto_writes.insert(p.clone());
            self.write(backend, &p, settings);
        }
        if let Some(t) = self.saves.buffers.next_deadline() {
            ui.ctx()
                .request_repaint_after(t.saturating_duration_since(now));
        }
    }
}
