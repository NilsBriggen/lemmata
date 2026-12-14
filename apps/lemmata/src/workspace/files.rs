//! Everything the file tree does to files (FileActions.svelte, treeSelection.svelte.ts and the
//! tree keys of Sidebar.svelte): the selection, the right-click menu, the dialogs behind it (new,
//! rename, move, delete, unused files, recently deleted), clipboard operations and Undo.

use super::{Menu, Notice, NoticeAction, Tone, Workspace};
use crate::backend::Backend;
use crate::icons;
use crate::paths::{FileKey, FolderKey};
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{self, Button, Kind, MenuItem, MenuResult, Size};
use eframe::egui::{self, FontId, Key, Margin, Modifiers, Rect, RichText, Stroke, Ui, vec2};
use lemmata_project::{Entry, RelPath};
use lemmata_shell::files::{Reference, TrashBatch};
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// treeModel.ts helpers.
pub fn parent_of(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

pub fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// [`top_level_keys`]: drops paths inside another listed path (acting on a folder covers its
/// contents) and repeats, by exact key.
pub fn top_level_keys(paths: &[FileKey]) -> Vec<FileKey> {
    let mut out: Vec<FileKey> = Vec::new();
    for p in paths {
        if !out.contains(p) && !paths.iter().any(|o| o != p && p.starts_with(o)) {
            out.push(p.clone());
        }
    }
    out
}

/// Can all of `paths` move into `folder` (`None` is the project root)? Not into themselves,
/// their own children, or where they already are.
pub fn can_move(paths: &[FileKey], folder: FolderKey) -> bool {
    let movable: Vec<FileKey> = top_level_keys(paths)
        .into_iter()
        .filter(|p| p.parent() != folder)
        .collect();
    !movable.is_empty()
        && movable.iter().all(|p| match &folder {
            Some(f) => f != p && !f.starts_with(p),
            None => true,
        })
}

/// Files being dragged in the tree: their exact paths, what the ghost says, and the folder
/// under the pointer that would take them (`None` is the project root).
pub struct TreeDrag {
    pub paths: Vec<FileKey>,
    pub name: String,
    pub target: Option<FolderKey>,
}

/// "main copy.tex", "main copy 2.tex", … the first name not taken. The name's bytes are kept:
/// only the stem and extension are moved around it.
pub fn copy_name(name: &OsStr, is_dir: bool, taken: &[OsString]) -> OsString {
    let path = Path::new(name);
    let (stem, tail) = match (is_dir, path.extension()) {
        (false, Some(ext)) if path.file_stem().is_some() => {
            (path.file_stem().unwrap_or(name).to_owned(), {
                let mut t = OsString::from(".");
                t.push(ext);
                t
            })
        }
        _ => (name.to_owned(), OsString::new()),
    };
    (1..1000)
        .map(|i| {
            let mut c = stem.clone();
            c.push(if i > 1 {
                format!(" copy {i}")
            } else {
                " copy".to_owned()
            });
            c.push(&tail);
            c
        })
        .find(|c| !taken.contains(c))
        .unwrap_or_else(|| {
            let mut c = stem;
            c.push(format!(" copy {}", crate::when::now_ms()));
            c.push(&tail);
            c
        })
}

/// Names directly inside `folder` (`None` is the project root), exactly.
fn names_in(entries: &[Entry], folder: FolderKey) -> Vec<OsString> {
    let Some(f) = folder else {
        return entries.iter().map(|e| e.name_exact().to_owned()).collect();
    };
    crate::workspace::tree::find_exact(entries, &f)
        .map(|e| {
            e.children
                .iter()
                .map(|c| c.name_exact().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Paths from `a` to `b` inclusive, in row order.
fn range(rows: &[FileKey], a: &FileKey, b: &FileKey) -> Vec<FileKey> {
    match (
        rows.iter().position(|r| r == a),
        rows.iter().position(|r| r == b),
    ) {
        (Some(i), Some(j)) => rows[i.min(j)..=i.max(j)].to_vec(),
        _ => vec![b.clone()],
    }
}

/// Collects every directory path in `entries` (recursively) into `out`, by exact key.
pub fn all_dir_paths(entries: &[Entry], out: &mut std::collections::HashSet<FileKey>) {
    for e in entries.iter().filter(|e| e.is_dir) {
        if let Some(rel) = e.path_exact() {
            out.insert(FileKey::from_rel(rel));
        }
        all_dir_paths(&e.children, out);
    }
}

/// Remaps a path after `from` was renamed or moved to `to`.
pub fn remap(p: &str, from: &str, to: &str) -> String {
    if p == from {
        to.to_owned()
    } else if let Some(rest) = p.strip_prefix(&format!("{from}/")) {
        format!("{to}/{rest}")
    } else {
        p.to_owned()
    }
}

/// [`remap`] for a field holding a `FileKey` text key (or a UTF-8 path): the key is decoded
/// first, so a non-UTF-8 path is remapped by its exact components.
fn remap_key_text(p: &str, from: &FileKey, to: &FileKey) -> String {
    match RelPath::parse(p) {
        Some(rel) => FileKey::from_rel(rel).remap(from, to).as_str().to_owned(),
        None => p.to_owned(),
    }
}

/// Remaps and deduplicates files whose references were rewritten during a rename (`BUG-080`).
fn remapped_reload_paths(reload: &[String], from: &FileKey, to: &FileKey) -> Vec<String> {
    let mut seen = std::collections::HashSet::with_capacity(reload.len());
    let mut out = Vec::with_capacity(reload.len());
    for f in reload {
        let path = remap_key_text(f, from, to);
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

#[derive(Default)]
pub struct TreeSel {
    pub selected: Vec<FileKey>,
    /// Where Shift extends a range from.
    pub anchor: Option<FileKey>,
    /// Copied (false) or cut (true) entries waiting for Paste.
    pub clipboard: Option<(bool, Vec<FileKey>)>,
    /// The tree has the keyboard: a click on it, until something else takes the focus.
    pub focused: bool,
    /// Letters typed to jump to a row, and when the last one came.
    typed: String,
    typed_at: Option<std::time::Instant>,
    /// Where the cursor row was drawn last, for a menu opened from the keyboard.
    pub(super) cursor_rect: Option<Rect>,
}

impl TreeSel {
    pub fn is_selected(&self, path: &FileKey) -> bool {
        self.selected.iter().any(|s| s == path)
    }
}

/// How to put a file operation back.
enum Undo {
    /// Rename these back (to, from), updating references or not.
    Rename(Vec<(FileKey, FileKey)>, bool),
    /// Move what was made to the trash.
    Trash(Vec<FileKey>),
    /// Restore a trash batch.
    Restore(String),
}

pub enum FileDialog {
    New {
        dir: bool,
        folder: FolderKey,
        name: String,
        busy: bool,
    },
    Rename {
        path: FileKey,
        name: String,
        refs: Vec<Reference>,
        update: bool,
        busy: bool,
    },
    Trash {
        paths: Vec<FileKey>,
        refs: Vec<Reference>,
    },
    Move {
        paths: Vec<FileKey>,
        folder: FolderKey,
        refs: Vec<Reference>,
        update: bool,
    },
    Unused {
        files: Option<Vec<FileKey>>,
        picked: Vec<FileKey>,
    },
    Deleted(Option<Vec<TrashBatch>>),
}

impl FileDialog {
    pub(super) fn set_busy(&mut self, v: bool) {
        match self {
            FileDialog::New { busy, .. } | FileDialog::Rename { busy, .. } => *busy = v,
            _ => {}
        }
    }

    fn is_busy(&self) -> bool {
        match self {
            FileDialog::New { busy, .. } | FileDialog::Rename { busy, .. } => *busy,
            _ => false,
        }
    }

    fn can_submit(&self) -> bool {
        !self.is_busy()
            && match self {
                FileDialog::Unused { files, picked } => {
                    files.as_ref().is_some_and(|f| !f.is_empty()) && !picked.is_empty()
                }
                FileDialog::New { name, .. } => !name.trim().is_empty(),
                FileDialog::Rename { path, name, .. } => {
                    let trimmed = name.trim();
                    !trimmed.is_empty() && trimmed != base_name(path)
                }
                _ => true,
            }
    }
}

#[derive(Default)]
pub struct FileActions {
    pub dialog: Option<FileDialog>,
    pub error: Option<String>,
    focus: bool,
    log: Vec<(String, Undo)>,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn describe(paths: &[String]) -> String {
    if paths.len() == 1 {
        base_name(&paths[0]).to_owned()
    } else {
        plural(paths.len(), "item", "items")
    }
}

/// [`describe`] for exact keys: the name as shown (escaped when it isn't UTF-8).
fn describe_keys(paths: &[FileKey]) -> String {
    if paths.len() == 1 {
        paths[0].name().to_string_lossy().into_owned()
    } else {
        plural(paths.len(), "item", "items")
    }
}

/// The project-relative key of an absolute path under `root`.
fn key_of_abs(root: &Path, path: &Path) -> Option<FileKey> {
    RelPath::parse(path.strip_prefix(root).unwrap_or(path)).map(FileKey::from_rel)
}

impl Workspace {
    /// The rows of the tree as drawn, top to bottom, by exact key.
    pub(super) fn tree_paths(&self, settings: &Settings) -> Vec<FileKey> {
        let sorted = crate::workspace::tree::sort_entries(
            &self.info.tree,
            &settings.tree_sort,
            settings.tree_folders_first,
        );
        crate::workspace::tree::flatten(&sorted, &self.collapsed)
            .into_iter()
            .filter_map(|(e, _)| FileKey::from_entry(e))
            .collect()
    }

    /// Click semantics: plain selects one, Ctrl toggles, Shift extends from the anchor.
    pub(super) fn tree_click(&mut self, path: &FileKey, rows: &[FileKey], mods: Modifiers) {
        self.tree_cursor = Some(path.clone());
        self.sel.focused = true;
        let s = &mut self.sel;
        if mods.shift
            && let Some(a) = &s.anchor
        {
            s.selected = range(rows, a, path);
        } else if mods.command {
            if s.is_selected(path) {
                s.selected.retain(|p| p != path);
            } else {
                s.selected.push(path.clone());
            }
            s.anchor = Some(path.clone());
        } else {
            s.selected = vec![path.clone()];
            s.anchor = Some(path.clone());
        }
    }

    fn tree_select(&mut self, path: &FileKey) {
        self.sel.selected = vec![path.clone()];
        self.sel.anchor = Some(path.clone());
        self.tree_cursor = Some(path.clone());
    }

    /// What an action applies to: the selection, or the cursor row, or the given row.
    pub(super) fn targets(&self, fallback: Option<&FileKey>) -> Vec<FileKey> {
        if let Some(f) = fallback
            && !self.sel.is_selected(f)
        {
            return vec![f.clone()];
        }
        let picked = if !self.sel.selected.is_empty() {
            self.sel.selected.clone()
        } else if let Some(c) = self.tree_cursor.clone().or_else(|| fallback.cloned()) {
            vec![c]
        } else {
            Vec::new()
        };
        top_level_keys(&picked)
    }

    /// The folder an action on `path` belongs in: the folder itself, or a file's parent
    /// (`None` is the project root).
    fn folder_of(&self, path: Option<&FileKey>) -> FolderKey {
        match path {
            None => None,
            Some(p)
                if crate::workspace::tree::find_exact(&self.info.tree, p)
                    .is_some_and(|e| e.is_dir) =>
            {
                Some(p.clone())
            }
            Some(p) => p.parent(),
        }
    }

    fn refresh_tree(&mut self, backend: &Backend) {
        self.refresh_analysis(backend);
    }

    /// A file or folder was renamed or moved: its tabs, editors and marks follow (onRenamed).
    fn renamed(&mut self, backend: &Backend, from: &FileKey, to: &FileKey) {
        let moved = |p: &str| remap_key_text(p, from, to);
        let moved_key = |k: &FileKey| k.remap(from, to);
        let (from_d, to_d) = (
            from.rel().display().into_owned(),
            to.rel().display().into_owned(),
        );
        // A comment being written is for the file under its new name.
        if let Some(d) = &mut self.panels.comments.draft {
            d.0 = moved_key(&d.0);
        }
        // Review comments name their file: they move with it.
        if self
            .panels
            .comments
            .threads
            .iter()
            .any(|t| moved_key(&t.file) != t.file)
        {
            let threads = self
                .panels
                .comments
                .threads
                .iter()
                .cloned()
                .map(|mut t| {
                    t.file = moved_key(&t.file);
                    t
                })
                .collect();
            self.save_comments(backend, threads);
        }
        for k in self.tabs.editors.keys().cloned().collect::<Vec<_>>() {
            let n = moved_key(&k);
            if n != k
                && let Some(mut ed) = self.tabs.editors.remove(&k)
            {
                ed.path = n.as_str().to_owned();
                self.tabs.editors.insert(n, ed);
            }
        }
        self.saves.buffers.rename(from, to);
        for k in self.tabs.viewers.keys().cloned().collect::<Vec<_>>() {
            let n = moved_key(&k);
            if n != k
                && let Some(v) = self.tabs.viewers.remove(&k)
            {
                self.tabs.viewers.insert(n, v);
            }
        }
        for list in [
            &mut self.tabs.list,
            &mut self.tabs.pinned,
            &mut self.tabs.closed,
        ] {
            for p in list.iter_mut() {
                *p = moved_key(p);
            }
        }
        for p in self.sel.selected.iter_mut() {
            *p = moved_key(p);
        }
        if let Some(p) = &mut self.tabs.active {
            *p = moved_key(p);
        }
        for p in [&mut self.tree_cursor, &mut self.sel.anchor]
            .into_iter()
            .flatten()
        {
            *p = moved_key(p);
        }
        if let Some((tabs, active)) = &mut self.tabs.restoring {
            for p in tabs.iter_mut() {
                *p = moved_key(p);
            }
            if let Some(a) = active {
                *a = moved_key(a);
            }
        }
        self.collapsed = self.collapsed.drain().map(|k| moved_key(&k)).collect();
        self.tree_rows = None;
        self.cursor.0 = moved(&self.cursor.0);
        self.saves.reloading = self
            .saves
            .reloading
            .drain()
            .map(|k| moved_key(&k))
            .collect();
        self.saves.no_build = self.saves.no_build.drain().map(|k| moved_key(&k)).collect();
        self.saves.auto_writes = self
            .saves
            .auto_writes
            .drain()
            .map(|k| moved_key(&k))
            .collect();
        self.panels.history.remap(&from_d, &to_d);
        self.build.remap(&from_d, &to_d);
        self.tabs.pending_line = self
            .tabs
            .pending_line
            .drain()
            .map(|(k, v)| (moved_key(&k), v))
            .collect();
        self.tabs.pending_col = self
            .tabs
            .pending_col
            .drain()
            .map(|(k, v)| (moved_key(&k), v))
            .collect();
        self.tabs.pending_folds = self
            .tabs
            .pending_folds
            .drain()
            .map(|(k, v)| (moved_key(&k), v))
            .collect();
        self.saves.closing_after_save = self
            .saves
            .closing_after_save
            .drain()
            .map(|k| moved_key(&k))
            .collect();
        self.deleted_conflicts = self
            .deleted_conflicts
            .drain()
            .map(|k| moved_key(&k))
            .collect();
        self.conflict_deferred = self
            .conflict_deferred
            .drain()
            .map(|k| moved_key(&k))
            .collect();
        if let Some((p, _)) = &mut self.saves.save_error {
            *p = moved(p);
        }
        if let Some(refs) = &mut self.panels.references {
            for r in refs.iter_mut() {
                r.0 = moved(&r.0);
            }
        }
    }

    /// Gone from disk: tabs close without saving, which would bring the file back.
    fn trashed(&mut self, backend: &Backend, paths: &[FileKey]) {
        self.close_gone(backend, paths, false);
        let gone = |p: &FileKey| paths.iter().any(|t| p.starts_with(t));
        self.sel.selected.retain(|p| !gone(p));
        self.tabs.closed.retain(|p| !gone(p));
        if self.tree_cursor.as_ref().is_some_and(gone) {
            self.tree_cursor = None;
        }
        if self.sel.anchor.as_ref().is_some_and(gone) {
            self.sel.anchor = None;
        }
        self.tabs.pending_line.retain(|p, _| !gone(p));
        self.tabs.pending_col.retain(|p, _| !gone(p));
        self.tabs.pending_folds.retain(|p, _| !gone(p));
        self.deleted_conflicts.retain(|p| !gone(p));
        self.conflict_deferred.retain(|p| !gone(p));
    }

    fn file_failure(&mut self, e: String) {
        self.notice(e, Tone::Error);
    }

    fn push_undo(&mut self, label: String, undo: Undo) {
        self.files.log.push((label, undo));
        if self.files.log.len() > 20 {
            self.files.log.remove(0);
        }
    }

    fn undo_notice(&mut self, text: String) {
        self.push_notice(Notice::new(text, Tone::Ok).action(NoticeAction::UndoFiles));
    }

    pub fn new_item(&mut self, dir: bool, folder: FolderKey) {
        self.files.error = None;
        self.files.focus = true;
        self.files.dialog = Some(FileDialog::New {
            dir,
            folder,
            name: String::new(),
            busy: false,
        });
    }

    fn start_rename(&mut self, backend: &Backend, path: FileKey) {
        self.files.error = None;
        let p = path.clone();
        let search = p.clone();
        Workspace::job(
            backend,
            move |s| {
                // The shell's path API is project-relative (an absolute path is refused).
                s.find_references_path(search.rel().as_path())
                    .unwrap_or_default()
            },
            move |ws, _, refs| {
                let update = !refs.is_empty();
                ws.files.focus = true;
                ws.files.dialog = Some(FileDialog::Rename {
                    name: p.name().to_string_lossy().into_owned(),
                    path: p,
                    refs,
                    update,
                    busy: false,
                });
            },
        );
    }

    /// References to `paths` from files that stay where they are.
    fn refs_of(shell: &lemmata_shell::Shell, paths: &[FileKey]) -> Vec<Reference> {
        paths
            .iter()
            .flat_map(|p| {
                shell
                    .find_references_path(p.rel().as_path())
                    .unwrap_or_default()
            })
            .filter(|r| {
                !RelPath::parse(&r.file).is_some_and(|rel| {
                    let key = FileKey::from_rel(rel);
                    paths.iter().any(|p| key.starts_with(p))
                })
            })
            .collect()
    }

    /// Moves entries into a folder; asks first when other files point at them.
    pub fn move_paths(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        paths: Vec<FileKey>,
        folder: FolderKey,
    ) {
        self.files.error = None;
        let list: Vec<FileKey> = top_level_keys(&paths)
            .into_iter()
            .filter(|p| p.parent() != folder)
            .collect();
        if list.is_empty() {
            return;
        }
        if let Some(bad) = list.iter().find(|p| match &folder {
            Some(f) => f == *p || f.starts_with(p),
            None => false,
        }) {
            self.file_failure(format!("{bad} can't be moved into itself."));
            return;
        }
        self.save_all_quietly(backend, settings);
        let settings = settings.clone();
        Workspace::job(
            backend,
            move |s| {
                let refs = Workspace::refs_of(s, &list);
                (list, refs)
            },
            move |ws, b, (list, refs)| {
                if refs.is_empty() {
                    ws.run_move(b, &settings, list, folder, false);
                } else {
                    ws.files.dialog = Some(FileDialog::Move {
                        paths: list,
                        folder,
                        refs,
                        update: true,
                    });
                }
            },
        );
    }

    fn run_move(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        paths: Vec<FileKey>,
        folder: FolderKey,
        update: bool,
    ) {
        let asked = top_level_keys(&paths).len();
        let root = self.root.clone();
        self.after_saving(backend, settings, move |_, b| {
            let rel: Vec<std::path::PathBuf> =
                paths.iter().map(|p| p.rel().to_path_buf()).collect();
            let folder_rel = folder
                .as_ref()
                .map(|f| f.rel().to_path_buf())
                .unwrap_or_default();
            let root = root.clone();
            Workspace::job(
                b,
                move |s| s.move_paths_os(&rel, &folder_rel, update),
                move |ws, b, r| match r {
                    Ok(moved) if moved.is_empty() => {}
                    Ok(moved) => {
                        let moved: Vec<(FileKey, FileKey)> = moved
                            .iter()
                            .filter_map(|(f, t)| {
                                Some((key_of_abs(&root, f)?, key_of_abs(&root, t)?))
                            })
                            .collect();
                        for (f, t) in &moved {
                            ws.renamed(b, f, t);
                        }
                        let from: Vec<FileKey> = moved.iter().map(|(f, _)| f.clone()).collect();
                        let back = moved
                            .iter()
                            .rev()
                            .map(|(f, t)| (t.clone(), f.clone()))
                            .collect();
                        ws.push_undo(
                            format!("Move {}", describe_keys(&from)),
                            Undo::Rename(back, update),
                        );
                        let to = match &folder {
                            None => " to the project folder".to_owned(),
                            Some(f) => format!(" into {}", f.name().to_string_lossy()),
                        };
                        ws.undo_notice(format!("Moved {}{to}.", describe_keys(&from)));
                        if moved.len() < asked {
                            ws.file_failure(format!(
                                "{} of {asked} could not be moved.",
                                asked - moved.len()
                            ));
                        }
                        ws.refresh_tree(b);
                    }
                    Err(e) => ws.file_failure(e),
                },
            );
        });
    }

    /// Deletes entries. The project's own trash can be undone; the system trash cannot.
    pub fn trash(&mut self, backend: &Backend, settings: &Settings, paths: Vec<FileKey>) {
        self.files.error = None;
        let list = top_level_keys(&paths);
        if list.is_empty() {
            return;
        }
        // What was typed goes into the trash with the file, so Undo brings it back.
        self.save_all_quietly(backend, settings);
        let system = settings.trash_mode == "system";
        Workspace::job(
            backend,
            move |s| {
                let refs = Workspace::refs_of(s, &list);
                (list, refs)
            },
            move |ws, b, (list, refs)| {
                if !refs.is_empty() || system {
                    ws.files.dialog = Some(FileDialog::Trash { paths: list, refs });
                } else {
                    ws.run_trash(b, list, false);
                }
            },
        );
    }

    /// Closing an editor whose file is in conflict or whose last save failed drops its edits.
    fn warn_unsaved_lost(&mut self, paths: &[FileKey]) {
        let lost: Vec<FileKey> = self
            .saves
            .buffers
            .conflicts
            .iter()
            .chain(&self.saves.buffers.failed)
            .filter(|f| paths.iter().any(|p| f.starts_with(p)))
            .cloned()
            .collect();
        if !lost.is_empty() {
            self.notice(
                format!(
                    "Unsaved edits to {} were not saved and are not in the trash.",
                    lost.join(", ")
                ),
                Tone::Info,
            );
        }
    }

    fn run_trash(&mut self, _backend: &Backend, paths: Vec<FileKey>, system: bool) {
        // Wait for any in-flight save to land before closing the buffers and trashing the files
        // so edits typed right before deleting are captured in the trash and no late save races.
        self.saves.after_writes.push(Box::new(move |ws, backend| {
            ws.warn_unsaved_lost(&paths);
            ws.trashed(backend, &paths);
            Workspace::job(
                backend,
                move |s| {
                    // The shell's path API is project-relative (an absolute path is refused).
                    let rel: Vec<std::path::PathBuf> =
                        paths.iter().map(|p| p.rel().to_path_buf()).collect();
                    if system {
                        rel.iter()
                            .try_for_each(|p| s.trash_path_os(p))
                            .map(|_| None)
                            .map_err(|e| (e, paths.clone()))
                    } else {
                        s.trash_paths_os(&rel)
                            .map(Some)
                            .map_err(|e| (e, paths.clone()))
                    }
                    .map(|b| (b, paths))
                },
                move |ws, b, r| {
                    match r {
                        Ok((None, paths)) => ws.notice(
                            format!("Moved {} to the system trash.", describe_keys(&paths)),
                            Tone::Ok,
                        ),
                        Ok((Some(batch), paths)) => {
                            ws.push_undo(
                                format!("Delete {}", describe_keys(&paths)),
                                Undo::Restore(batch.id),
                            );
                            ws.undo_notice(format!("Deleted {}.", describe_keys(&paths)));
                        }
                        Err((e, _)) => ws.file_failure(e),
                    }
                    ws.refresh_tree(b);
                },
            );
        }));
    }

    /// Copies next to the originals, named "… copy".
    pub fn duplicate(&mut self, backend: &Backend, settings: &Settings, paths: Vec<FileKey>) {
        let list = top_level_keys(&paths);
        let mut made: Vec<(FileKey, FileKey)> = Vec::new();
        for p in &list {
            let Some(e) = crate::workspace::tree::find_exact(&self.info.tree, p) else {
                continue;
            };
            let dir = p.parent();
            let mut taken = names_in(&self.info.tree, dir.clone());
            taken.extend(
                made.iter()
                    .filter(|(_, m)| m.parent() == dir)
                    .map(|(_, m)| m.name().to_owned()),
            );
            if let Some(to) = FileKey::in_folder(dir, &copy_name(e.name_exact(), e.is_dir, &taken))
            {
                made.push((p.clone(), to));
            }
        }
        self.copy_into(backend, settings, made, None);
    }

    /// Copies `(from, to)` pairs; the notice says `pasted` when it was a paste.
    fn copy_into(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        pairs: Vec<(FileKey, FileKey)>,
        pasted: Option<Vec<FileKey>>,
    ) {
        if pairs.is_empty() {
            return;
        }
        self.after_saving(backend, settings, move |_, b| {
            Workspace::job(
                b,
                move |s| {
                    let mut made = Vec::new();
                    let mut err = None;
                    for (from, to) in pairs {
                        match s.copy_path_os(from.rel().as_path(), to.rel().as_path()) {
                            Ok(()) => made.push(to),
                            Err(e) => {
                                err = Some(e);
                                break;
                            }
                        }
                    }
                    (made, err)
                },
                move |ws, b, (made, err)| {
                    if let Some(e) = err {
                        ws.file_failure(e);
                    }
                    if made.is_empty() {
                        return;
                    }
                    ws.refresh_tree(b);
                    match pasted {
                        Some(src) => {
                            ws.push_undo(
                                format!("Paste {}", describe_keys(&src)),
                                Undo::Trash(made.clone()),
                            );
                            ws.undo_notice(format!("Pasted {}.", describe_keys(&made)));
                        }
                        None => {
                            ws.push_undo(
                                format!("Duplicate {}", describe_keys(&made)),
                                Undo::Trash(made.clone()),
                            );
                            ws.tree_select(&made[0]);
                        }
                    }
                },
            );
        });
    }

    /// Ctrl+C and Ctrl+X in the tree. The paths also go on the system clipboard (as shown text:
    /// the clipboard is UTF-8, so a non-UTF-8 name is written escaped, never as a look-alike),
    /// so Ctrl+V, which only arrives with something on it, works.
    fn clip(&mut self, ctx: &egui::Context, cut: bool, paths: Vec<FileKey>) {
        if paths.is_empty() {
            return;
        }
        let list = top_level_keys(&paths);
        let text: Vec<String> = list.iter().map(|k| k.rel().display_escaped()).collect();
        ctx.copy_text(text.join("\n"));
        let verb = if cut { "Cut" } else { "Copied" };
        self.notice(
            format!("{verb} {}. Paste it into a folder.", describe_keys(&list)),
            Tone::Info,
        );
        self.sel.clipboard = Some((cut, list));
    }

    fn paste(&mut self, backend: &Backend, settings: &Settings, folder: FolderKey) {
        let Some((cut, paths)) = self.sel.clipboard.clone() else {
            return;
        };
        if cut {
            self.sel.clipboard = None;
            self.move_paths(backend, settings, paths, folder);
            return;
        }
        let mut taken = names_in(&self.info.tree, folder.clone());
        let mut pairs = Vec::new();
        for p in &paths {
            let Some(e) = crate::workspace::tree::find_exact(&self.info.tree, p) else {
                continue;
            };
            if folder.as_ref().is_some_and(|f| f == p || f.starts_with(p)) {
                self.file_failure(format!("{} can't be copied into itself.", e.name));
                return;
            }
            let name = if taken.contains(&e.name_exact().to_owned()) {
                copy_name(e.name_exact(), e.is_dir, &taken)
            } else {
                e.name_exact().to_owned()
            };
            taken.push(name.clone());
            if let Some(to) = FileKey::in_folder(folder.clone(), &name) {
                pairs.push((p.clone(), to));
            }
        }
        if pairs.is_empty() {
            self.sel.clipboard = None;
            self.notice("The copied items are no longer in the project.", Tone::Info);
            return;
        }
        self.copy_into(backend, settings, pairs, Some(paths));
    }

    /// Undoes the last file operation made in the tree.
    pub fn undo_files(&mut self, backend: &Backend, settings: &Settings) {
        let Some((label, step)) = self.files.log.pop() else {
            self.notice("Nothing to undo in the file tree.", Tone::Info);
            return;
        };
        // As for any delete or move: edits saved first, and the files changed only once no save
        // is under way, or a late save would bring a file back (or leave a copy at an old name).
        self.save_all_quietly(backend, settings);
        self.saves.after_writes.push(Box::new(move |ws, backend| {
            if let Undo::Trash(paths) = &step {
                ws.warn_unsaved_lost(paths);
                ws.trashed(backend, paths);
            }
            ws.undo_step(backend, label, step)
        }));
    }

    fn undo_step(&mut self, backend: &Backend, label: String, step: Undo) {
        Workspace::job(
            backend,
            // What was done, what is left to do, and what stopped it.
            move |s| match step {
                Undo::Rename(pairs, update) => {
                    let (mut done, mut rest, mut error) = (Vec::new(), Vec::new(), None);
                    for (from, to) in pairs {
                        if error.is_some() {
                            rest.push((from, to));
                        } else if let Err(e) =
                            s.rename_path_os(from.rel().as_path(), to.rel().as_path(), update)
                        {
                            error = Some(e);
                            rest.push((from, to));
                        } else {
                            done.push((from, to));
                        }
                    }
                    (done, (rest, update), error)
                }
                Undo::Trash(paths) => {
                    let rel: Vec<std::path::PathBuf> =
                        paths.iter().map(|p| p.rel().to_path_buf()).collect();
                    (vec![], (vec![], false), s.trash_paths_os(&rel).err())
                }
                Undo::Restore(id) => (vec![], (vec![], false), s.restore_trash_paths(id).err()),
            },
            move |ws, b, (done, (rest, update), error)| {
                // The ones renamed back have new names even when a later one failed.
                for (from, to) in done {
                    ws.renamed(b, &from, &to);
                }
                // What is left can be tried again.
                if !rest.is_empty() {
                    ws.push_undo(label.clone(), Undo::Rename(rest, update));
                }
                match error {
                    None => ws.notice(format!("Undid: {}.", label.to_lowercase()), Tone::Ok),
                    Some(e) => ws.file_failure(e),
                }
                ws.refresh_tree(b);
            },
        );
    }

    fn set_main(&mut self, backend: &Backend, settings: &Settings, path: FileKey) {
        let Some(text) = path.rel().to_str().map(str::to_owned) else {
            self.notice(
                "The main file must have a UTF-8 name (lemmata.toml is text).",
                Tone::Error,
            );
            return;
        };
        self.set_config(backend, settings, move |c| c.main = Some(text));
        self.open_file_key(backend, &path);
    }

    /// Files dropped from the computer onto the tree: copied into `folder`.
    pub fn add_dropped(&mut self, backend: &Backend, paths: Vec<String>, folder: FolderKey) {
        let folder = Self::folder_rel(folder);
        Workspace::job(
            backend,
            move |s| {
                let picked: Vec<std::path::PathBuf> =
                    paths.iter().map(std::path::PathBuf::from).collect();
                s.add_files_paths(&picked, &folder)
            },
            |ws, b, r| match r {
                Ok(added) => {
                    ws.refresh_tree(b);
                    ws.notice(
                        format!("Added {}.", plural(added.len(), "file", "files")),
                        Tone::Ok,
                    );
                }
                // Those copied before the one that failed are in the project: the tree shows them.
                Err(e) => {
                    ws.refresh_tree(b);
                    ws.file_failure(e);
                }
            },
        );
    }

    /// "Add files…": files from the computer, copied into `folder`.
    pub fn upload(&mut self, backend: &Backend, folder: FolderKey) {
        let folder = Self::folder_rel(folder);
        Workspace::job_async(
            backend,
            move |shell| async move {
                let picked: Vec<std::path::PathBuf> = rfd::AsyncFileDialog::new()
                    .set_title("Add files to the project")
                    .pick_files()
                    .await
                    .unwrap_or_default()
                    .iter()
                    .map(|h| h.path().to_path_buf())
                    .collect();
                (!picked.is_empty()).then(|| shell.add_files_paths(&picked, &folder))
            },
            |ws, b, r| match r {
                Some(Ok(added)) => {
                    ws.refresh_tree(b);
                    ws.notice(
                        format!("Added {}.", plural(added.len(), "file", "files")),
                        Tone::Ok,
                    );
                }
                Some(Err(e)) => {
                    ws.refresh_tree(b);
                    ws.file_failure(e);
                }
                None => {}
            },
        );
    }

    /// The project-relative path of a tree folder (`None` is the project root, the empty path):
    /// the shell's path API refuses absolute ones.
    fn folder_rel(folder: FolderKey) -> std::path::PathBuf {
        folder
            .as_ref()
            .map(|f| f.rel().to_path_buf())
            .unwrap_or_default()
    }

    pub(super) fn show_unused(&mut self, backend: &Backend) {
        self.files.dialog = Some(FileDialog::Unused {
            files: None,
            picked: Vec::new(),
        });
        Workspace::job(
            backend,
            |s| s.unused_files_exact(),
            |ws, _, r| match r {
                Ok(files) => {
                    if let Some(FileDialog::Unused { files: f, .. }) = &mut ws.files.dialog {
                        *f = Some(files.into_iter().map(FileKey::from_rel).collect());
                    }
                }
                Err(e) => {
                    ws.files.dialog = None;
                    ws.file_failure(e);
                }
            },
        );
    }

    pub(super) fn show_deleted(&mut self, backend: &Backend) {
        self.files.dialog = Some(FileDialog::Deleted(None));
        Workspace::job(
            backend,
            |s| s.trash_batches(),
            |ws, _, r| match r {
                Ok(list) => {
                    if let Some(FileDialog::Deleted(l)) = &mut ws.files.dialog {
                        *l = Some(list);
                    }
                }
                Err(e) => {
                    ws.files.dialog = None;
                    ws.file_failure(e);
                }
            },
        );
    }

    fn restore_deleted(&mut self, backend: &Backend, batch: TrashBatch) {
        Workspace::job(
            backend,
            move |s| s.restore_trash(batch.id.clone()).map(|_| batch),
            |ws, b, r| match r {
                Ok(batch) => {
                    if let Some(FileDialog::Deleted(Some(l))) = &mut ws.files.dialog {
                        l.retain(|x| x.id != batch.id);
                    }
                    ws.refresh_tree(b);
                    ws.notice(format!("Restored {}.", describe(&batch.paths)), Tone::Ok);
                }
                Err(e) => ws.file_failure(e),
            },
        );
    }

    /// The tree's keys, while it has the keyboard (Sidebar.svelte onKey).
    pub(super) fn tree_keys(
        &mut self,
        ctx: &egui::Context,
        backend: &Backend,
        settings: &mut Settings,
    ) {
        if ctx.memory(|m| m.focused().is_some()) || self.modal_open() || self.files.dialog.is_some()
        {
            self.sel.focused = false;
        }
        if !self.sel.focused {
            return;
        }
        let rows = self.tree_paths(settings);
        let cur = self.tree_cursor.clone();
        let cur_entry = cur.as_ref().and_then(|c| {
            crate::workspace::tree::find_exact(&self.info.tree, c).map(|e| (e.is_dir, c.clone()))
        });
        let folder_of_cursor = self.folder_of(cur.as_ref());
        use crate::shortcuts::consume;
        if consume(ctx, "tree-rename") {
            if let Some(c) = cur.clone() {
                self.start_rename(backend, c);
            }
        } else if consume(ctx, "tree-delete") {
            let t = self.targets(None);
            self.trash(backend, settings, t);
        } else if consume(ctx, "tree-duplicate") {
            let t = self.targets(None);
            self.duplicate(backend, settings, t);
        } else if consume(ctx, "tree-undo") {
            self.undo_files(backend, settings);
        } else if consume(ctx, "tree-select-all") {
            self.sel.selected = rows.clone();
            self.sel.anchor = rows.first().cloned();
        } else if consume(ctx, "tree-new-file") {
            self.new_item(false, folder_of_cursor.clone());
        } else if consume(ctx, "tree-new-folder") {
            self.new_item(true, folder_of_cursor.clone());
        }
        // Copy, cut and paste arrive as their own events.
        let (copy, cut, paste) = ctx.input_mut(|i| {
            let (mut c, mut x, mut v) = (false, false, false);
            i.events.retain(|e| match e {
                egui::Event::Copy => !std::mem::replace(&mut c, true),
                egui::Event::Cut => !std::mem::replace(&mut x, true),
                egui::Event::Paste(_) => !std::mem::replace(&mut v, true),
                _ => true,
            });
            (c, x, v)
        });
        if copy || cut {
            let t = self.targets(None);
            self.clip(ctx, cut, t);
        }
        if paste {
            self.paste(backend, settings, folder_of_cursor.clone());
        }
        let plain = |i: &mut egui::InputState, k: Key| {
            i.consume_key(Modifiers::NONE, k) || i.consume_key(Modifiers::SHIFT, k)
        };
        let extend = ctx.input(|i| i.modifiers.shift);
        let mut go: Option<usize> = None;
        let at = cur.as_ref().and_then(|c| rows.iter().position(|r| r == c));
        let n = rows.len();
        ctx.input_mut(|i| {
            if n == 0 {
                return;
            }
            if plain(i, Key::ArrowDown) {
                go = Some(at.map_or(0, |a| (a + 1).min(n - 1)));
            } else if plain(i, Key::ArrowUp) {
                go = Some(at.map_or(n - 1, |a| a.saturating_sub(1)));
            } else if plain(i, Key::Home) {
                go = Some(0);
            } else if plain(i, Key::End) {
                go = Some(n - 1);
            }
        });
        if let Some(g) = go {
            let path = rows[g].clone();
            if extend && let Some(a) = self.sel.anchor.clone() {
                self.sel.selected = range(&rows, &a, &path);
                self.tree_cursor = Some(path);
            } else {
                self.tree_select(&path);
            }
            return;
        }
        let (right, left, enter, escape, menu) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowRight),
                i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                i.consume_key(Modifiers::NONE, Key::Enter)
                    || i.consume_key(Modifiers::NONE, Key::Space),
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::SHIFT, Key::F10),
            )
        });
        if let Some((is_dir, key)) = &cur_entry {
            if right
                && *is_dir
                && !self.collapsed.remove(key)
                && let Some(a) = at
            {
                let next = rows[(a + 1).min(n - 1)].clone();
                self.tree_select(&next);
            }
            if left {
                if *is_dir && !self.collapsed.contains(key) {
                    self.collapsed.insert(key.clone());
                } else if let Some(p) = key.parent() {
                    self.tree_select(&p);
                }
            }
            if enter {
                if *is_dir {
                    if !self.collapsed.remove(key) {
                        self.collapsed.insert(key.clone());
                    }
                } else if crate::workspace::tree::is_text_file_path(key.rel().as_path())
                    || crate::workspace::tree::is_viewer_file_path(key.rel().as_path())
                {
                    self.open_file_key(backend, key);
                }
            }
            if menu {
                // At the cursor row, not the middle of the window.
                let at = self
                    .sel
                    .cursor_rect
                    .map_or(ctx.content_rect().center(), |r| {
                        r.left_bottom() + vec2(24.0, 0.0)
                    });
                self.menu = Some(Menu::Tree(
                    Some(key.clone()),
                    Rect::from_min_size(at, vec2(0.0, 0.0)),
                ));
            }
        }
        if escape {
            self.sel.selected = cur.iter().cloned().collect();
        }
        // Type a few letters to jump to the next row starting with them.
        let typed: String = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    // Not a space: that opens a folder and must not start a search for " m".
                    egui::Event::Text(t)
                        if !i.modifiers.command && !i.modifiers.alt && !t.trim().is_empty() =>
                    {
                        Some(t.to_lowercase())
                    }
                    _ => None,
                })
                .collect()
        });
        if !typed.is_empty() {
            if self
                .sel
                .typed_at
                .is_none_or(|t| t.elapsed().as_millis() > 700)
            {
                self.sel.typed.clear();
            }
            self.sel.typed_at = Some(std::time::Instant::now());
            self.sel.typed.push_str(&typed);
            // The same letter again goes on to the next row with it, rather than looking for "cc".
            let mut letters = self.sel.typed.chars();
            let repeated = letters.next().is_some_and(|f| letters.all(|c| c == f));
            let needle: String = if repeated {
                self.sel.typed.chars().take(1).collect()
            } else {
                self.sel.typed.clone()
            };
            let start = at.map_or(0, |a| a + usize::from(needle.chars().count() == 1));
            let hit = rows[start.min(n)..]
                .iter()
                .chain(&rows[..start.min(n)])
                .find(|r| {
                    r.name()
                        .to_string_lossy()
                        .to_lowercase()
                        .starts_with(&needle)
                })
                .cloned();
            if let Some(h) = hit {
                self.tree_select(&h);
            }
        }
    }

    /// The right-click menu of a row (`entry`) or of the tree's empty space.
    pub(super) fn tree_menu(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &mut Settings,
        entry: Option<FileKey>,
        at: Rect,
    ) {
        let picked = entry
            .as_ref()
            .map(|e| self.targets(Some(e)))
            .unwrap_or_default();
        let many = picked.len() > 1;
        let target = entry
            .as_ref()
            .and_then(|e| crate::workspace::tree::find_exact(&self.info.tree, e))
            .cloned();
        let system = settings.trash_mode == "system";
        let undo_label = self
            .files
            .log
            .last()
            .map(|(l, _)| format!("Undo {}", l.to_lowercase()));
        let heading = format!("{} items selected", picked.len());
        let paste_label = if target.is_some() {
            "Paste"
        } else {
            "Paste here"
        };
        // (item, what it does)
        let mut items: Vec<(MenuItem, u8)> = Vec::new();
        if many {
            items.push((MenuItem::Heading(&heading), 0));
        } else {
            items.push((MenuItem::new(icons::FILE_PLUS, "New file"), 1));
            items.push((MenuItem::new(icons::FOLDER_PLUS, "New folder"), 2));
            items.push((MenuItem::new(icons::UPLOAD, "Add files…"), 3));
            items.push((MenuItem::Separator, 0));
        }
        if target.is_some() {
            items.push((MenuItem::new(icons::SCISSORS, "Cut"), 4));
            items.push((MenuItem::new(icons::COPY, "Copy"), 5));
        }
        if self.sel.clipboard.is_some() && !many {
            items.push((MenuItem::new(icons::CLIPBOARD_PASTE, paste_label), 6));
        }
        if target.is_some() && !many {
            items.push((MenuItem::new(icons::SQUARE_PEN, "Rename…"), 7));
        }
        if target.is_some() {
            items.push((MenuItem::new(icons::FILES, "Duplicate"), 8));
        }
        if let Some(t) = target.as_ref().filter(|_| !many) {
            let exe = t.path_exact();
            if !t.is_dir
                && exe.as_ref().and_then(|p| p.to_str()) != Some(self.info.main.as_str())
                && t.name.to_lowercase().ends_with(".tex")
            {
                items.push((MenuItem::new(icons::FLAG, "Set as main file"), 9));
            }
            if !t.is_dir
                && exe
                    .as_ref()
                    .and_then(|p| p.to_str())
                    .is_some_and(|p| self.can_add_build_target(p))
            {
                items.push((MenuItem::new(icons::PLUS, "Add as build target"), 18));
            }
            items.push((MenuItem::new(icons::COPY, "Copy path"), 10));
            items.push((
                MenuItem::new(icons::FOLDER_SEARCH, "Show in file manager"),
                11,
            ));
        }
        if target.is_some() {
            items.push((
                MenuItem::new(
                    icons::TRASH,
                    if system { "Move to trash…" } else { "Delete" },
                )
                .danger(),
                12,
            ));
        } else {
            items.push((
                MenuItem::new(icons::CHEVRONS_DOWN_UP, "Collapse all folders"),
                13,
            ));
            items.push((
                MenuItem::new(icons::CHEVRONS_UP_DOWN, "Expand all folders"),
                14,
            ));
            items.push((MenuItem::new(icons::SCAN_SEARCH, "Find unused files…"), 15));
            if let Some(l) = &undo_label {
                items.push((MenuItem::new(icons::UNDO_2, l), 16));
            }
            items.push((MenuItem::new(icons::HISTORY, "Recently deleted…"), 17));
        }
        let list: Vec<MenuItem> = items.iter().map(|(m, _)| m.clone()).collect();
        let what = match widgets::drop_menu(ctx, p, egui::Id::unique("tree-menu"), at, false, &list)
        {
            MenuResult::Open => return,
            MenuResult::Closed => {
                self.menu = None;
                return;
            }
            MenuResult::Clicked(i) => items[i].1,
        };
        self.menu = None;
        let folder = self.folder_of(entry.as_ref());
        match what {
            1 | 2 => self.new_item(what == 2, folder),
            3 => self.upload(backend, folder),
            4 | 5 => self.clip(ctx, what == 4, picked),
            6 => self.paste(backend, settings, folder),
            7 => {
                if let Some(k) = target.as_ref().and_then(FileKey::from_entry) {
                    self.start_rename(backend, k);
                }
            }
            8 => self.duplicate(backend, settings, picked),
            9 => {
                if let Some(k) = target.as_ref().and_then(FileKey::from_entry) {
                    self.set_main(backend, settings, k);
                }
            }
            10 => {
                if let Some(t) = target {
                    // The clipboard is UTF-8: a non-UTF-8 name is copied escaped, as shown.
                    let text = match t.path_exact() {
                        Some(rel) if rel.to_str().is_some() => t.path.clone(),
                        Some(rel) => rel.display_escaped(),
                        None => t.path.clone(),
                    };
                    ctx.copy_text(text);
                }
            }
            11 => {
                if let Some(rel) = target.as_ref().and_then(|t| t.path_exact()) {
                    let abs = rel.join(&self.root);
                    // The dbus call can wait up to its reply timeout: never on the UI thread.
                    crate::jobs::spawn_detached(crate::jobs::Lane::Slow, move || {
                        let _ = crate::app::reveal_in_file_manager(&abs);
                    });
                }
            }
            12 => self.trash(backend, settings, picked),
            13 => all_dir_paths(&self.info.tree, &mut self.collapsed),
            14 => self.collapsed.clear(),
            15 => self.show_unused(backend),
            16 => self.undo_files(backend, settings),
            17 => self.show_deleted(backend),
            18 => {
                if let Some(t) = target
                    && let Some(text) = t.path_exact().and_then(|p| p.to_str().map(str::to_owned))
                {
                    self.add_build_target(backend, &text);
                }
            }
            _ => {}
        }
    }

    pub(super) fn file_dialogs(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) {
        let Some(mut dialog) = self.files.dialog.take() else {
            return;
        };
        let system = settings.trash_mode == "system";
        let title = match &dialog {
            FileDialog::New { dir: true, .. } => "New folder".to_owned(),
            FileDialog::New { .. } => "New file".to_owned(),
            FileDialog::Move { paths, .. } => format!("Move {}", describe_keys(paths)),
            FileDialog::Rename { path, .. } => {
                format!("Rename {}", path.name().to_string_lossy())
            }
            FileDialog::Unused { .. } => "Files nothing refers to".to_owned(),
            FileDialog::Trash { paths, .. } if system => {
                format!("Move {} to the trash?", describe_keys(paths))
            }
            FileDialog::Trash { paths, .. } => format!("Delete {}?", describe_keys(paths)),
            FileDialog::Deleted(_) => "Recently deleted".to_owned(),
        };
        let subtitle = matches!(dialog, FileDialog::Deleted(_))
            .then_some("Files deleted in this project stay here for a week.");
        let submit_label = match &dialog {
            FileDialog::New { .. } => "Create",
            FileDialog::Rename { .. } => "Rename",
            FileDialog::Move { .. } => "Move",
            FileDialog::Unused { .. } => "Delete selected",
            _ => "Delete",
        };
        let danger = matches!(dialog, FileDialog::Trash { .. } | FileDialog::Unused { .. });
        let can_submit = dialog.can_submit();
        let shows_submit = match &dialog {
            FileDialog::Unused { files, .. } => files.as_ref().is_some_and(|f| !f.is_empty()),
            FileDialog::Deleted(_) => false,
            _ => true,
        };
        let close_label = match &dialog {
            FileDialog::Unused { files: Some(f), .. } if f.is_empty() => "Close",
            FileDialog::Deleted(_) => "Close",
            _ => "Cancel",
        };
        let (mut submit, mut enter, mut cancel) = (false, false, false);
        let mut restore = None;
        let error = self.files.error.clone();
        let focus = std::mem::take(&mut self.files.focus);
        let width = if matches!(dialog, FileDialog::Deleted(_)) {
            480.0
        } else {
            460.0
        };
        let r = widgets::modal_with(
            ctx,
            p,
            &title,
            subtitle,
            width,
            |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
                let muted = |ui: &mut Ui, t: &str| {
                    ui.add(egui::Label::new(RichText::new(t).color(p.muted)).wrap());
                };
                match &mut dialog {
                    FileDialog::New {
                        dir, folder, name, ..
                    } => {
                        let r = widgets::field(ui, p, "Name", |ui| {
                            widgets::text_input(
                                ui,
                                p,
                                name,
                                if *dir { "chapters" } else { "introduction" },
                                true,
                            )
                        });
                        if focus {
                            r.request_focus();
                        }
                        enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let place = match folder.as_ref() {
                            None => "the project folder".to_owned(),
                            Some(f) => f.rel().display().into_owned(),
                        };
                        muted(
                            ui,
                            &format!(
                                "In {place}.{}",
                                if *dir {
                                    ""
                                } else {
                                    " Without an extension, .tex is added."
                                }
                            ),
                        );
                    }
                    FileDialog::Rename {
                        name, refs, update, ..
                    } => {
                        let r = widgets::field(ui, p, "New name", |ui| {
                            widgets::text_input(ui, p, name, "", true)
                        });
                        if focus {
                            r.request_focus();
                            // The name without its extension is selected.
                            let end = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
                            let end = name[..end].chars().count();
                            if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), r.id) {
                                st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                                    egui::text::CCursor::new(0),
                                    egui::text::CCursor::new(end),
                                )));
                                st.store(ui.ctx(), r.id);
                            }
                        }
                        enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if !refs.is_empty() {
                            widgets::checkbox(
                                ui,
                                p,
                                update,
                                &format!(
                                    "Also update {} to it",
                                    plural(refs.len(), "reference", "references")
                                ),
                            );
                            ref_list(ui, p, refs);
                        }
                    }
                    FileDialog::Move {
                        paths,
                        folder,
                        refs,
                        update,
                    } => {
                        let place = match folder.as_ref() {
                            None => "the project folder".to_owned(),
                            Some(f) => f.rel().display().into_owned(),
                        };
                        widgets::Rich::new()
                            .add("Move ", FontId::proportional(13.0), p.muted)
                            .add(
                                &describe_keys(paths),
                                FontId::new(13.0, crate::theme::font::sans_600()),
                                p.muted,
                            )
                            .add(
                                &format!(" to {place}."),
                                FontId::proportional(13.0),
                                p.muted,
                            )
                            .show(ui);
                        let them = if paths.len() == 1 { "it" } else { "them" };
                        widgets::checkbox(
                            ui,
                            p,
                            update,
                            &format!(
                                "Also update {} to {them}",
                                plural(refs.len(), "reference", "references")
                            ),
                        );
                        ref_list(ui, p, refs);
                    }
                    FileDialog::Unused { files, picked } => match files {
                        None => muted(ui, "Looking…"),
                        Some(f) if f.is_empty() => muted(
                            ui,
                            "Every image, .tex file and bibliography is referenced somewhere.",
                        ),
                        Some(f) => {
                            muted(
                                ui,
                                "No \\input, \\include, \\includegraphics or bibliography command names these. Check the ones to delete; they can be restored with Undo.",
                            );
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if Button::new("Select all")
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .enabled(picked.len() < f.len())
                                    .show(ui, p)
                                    .clicked()
                                {
                                    *picked = f.clone();
                                }
                                if Button::new("Select none")
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .enabled(!picked.is_empty())
                                    .show(ui, p)
                                    .clicked()
                                {
                                    picked.clear();
                                }
                            });
                            boxed(ui, p, |ui| {
                                for file in f.iter() {
                                    let mut on = picked.contains(file);
                                    if widgets::checkbox(ui, p, &mut on, file.as_str()).clicked() {
                                        if on {
                                            picked.push(file.clone());
                                        } else {
                                            picked.retain(|x| x != file);
                                        }
                                    }
                                }
                            });
                        }
                    },
                    FileDialog::Trash { paths, refs } => {
                        let it = if paths.len() == 1 { "it" } else { "them" };
                        if system {
                            muted(
                                ui,
                                &format!("You can restore {it} from your system's trash."),
                            );
                        } else {
                            muted(
                                ui,
                                &format!("You can bring {it} back with Undo for 7 days."),
                            );
                        }
                        if !refs.is_empty() {
                            let these = if paths.len() == 1 { "it" } else { "these" };
                            ui.label(
                                RichText::new(format!(
                                    "{} to {these}:",
                                    plural(refs.len(), "line still refers", "lines still refer")
                                ))
                                .color(p.warn),
                            );
                            ref_list(ui, p, refs);
                        }
                    }
                    FileDialog::Deleted(list) => match list {
                        None => muted(ui, "Looking…"),
                        Some(l) if l.is_empty() => muted(
                            ui,
                            &format!(
                                "Nothing was deleted in the last week{}.",
                                if system {
                                    " (deleted files go to the system trash)"
                                } else {
                                    ""
                                }
                            ),
                        ),
                        Some(l) => {
                            egui::ScrollArea::vertical()
                                .max_height(320.0)
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                    for b in l.iter() {
                                        egui::Frame::new()
                                            .stroke(Stroke::new(1.0, p.border))
                                            .corner_radius(crate::theme::R)
                                            .inner_margin(Margin::symmetric(8, 6))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.horizontal(|ui| {
                                                    ui.allocate_ui_with_layout(
                                                        vec2(ui.available_width() - 80.0, 0.0),
                                                        egui::Layout::top_down(egui::Align::Min),
                                                        |ui| {
                                                            ui.spacing_mut().item_spacing.y = 2.0;
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(
                                                                        b.paths.join(", "),
                                                                    )
                                                                    .font(FontId::monospace(12.0))
                                                                    .color(p.ink),
                                                                )
                                                                .wrap(),
                                                            );
                                                            let when =
                                                                b.id.parse::<f64>()
                                                                    .map(crate::when::medium_ms)
                                                                    .unwrap_or_default();
                                                            ui.label(
                                                                RichText::new(when)
                                                                    .size(11.0)
                                                                    .color(p.muted),
                                                            );
                                                        },
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            if Button::new("Restore")
                                                                .size(Size::Sm)
                                                                .show(ui, p)
                                                                .clicked()
                                                            {
                                                                restore = Some(b.clone());
                                                            }
                                                        },
                                                    );
                                                });
                                            });
                                    }
                                });
                        }
                    },
                }
                if let Some(e) = &error {
                    ui.label(RichText::new(e).color(p.error));
                }
            },
            Some(&mut |ui: &mut Ui| {
                if shows_submit
                    && Button::new(submit_label)
                        .kind(if danger { Kind::Danger } else { Kind::Primary })
                        .enabled(can_submit)
                        .show(ui, p)
                        .clicked()
                {
                    submit = true;
                }
                if Button::new(close_label).show(ui, p).clicked() {
                    cancel = true;
                }
            }),
        );
        if let Some(b) = restore {
            self.restore_deleted(backend, b);
        }
        if r.closed || cancel {
            if dialog.is_busy() {
                self.files.dialog = Some(dialog);
                return;
            }
            self.files.error = None;
            return;
        }
        if !((submit || enter) && can_submit) {
            self.files.dialog = Some(dialog);
            return;
        }
        self.files.error = None;
        match dialog {
            FileDialog::New {
                dir, folder, name, ..
            } => {
                let name = name.trim();
                let file_name = if dir || name.contains('.') {
                    name.to_owned()
                } else {
                    format!("{name}.tex")
                };
                let Some(path) = FileKey::in_folder(folder.clone(), OsStr::new(&file_name)) else {
                    self.files.error = Some("A name can't contain a folder separator.".to_owned());
                    self.files.dialog = Some(FileDialog::New {
                        dir,
                        folder,
                        name: name.to_owned(),
                        busy: false,
                    });
                    return;
                };
                let keep = FileDialog::New {
                    dir,
                    folder,
                    name: name.to_owned(),
                    busy: true,
                };
                self.files.dialog = Some(keep);
                Workspace::job(
                    backend,
                    move |s| s.create_path_os(path.rel().as_path(), dir).map(|_| path),
                    move |ws, b, r| match r {
                        Ok(path) => {
                            ws.files.dialog = None;
                            ws.push_undo(
                                format!("Create {}", path.name().to_string_lossy()),
                                Undo::Trash(vec![path.clone()]),
                            );
                            ws.refresh_tree(b);
                            if !dir
                                && crate::workspace::tree::is_text_file_path(path.rel().as_path())
                            {
                                ws.open_file_key(b, &path);
                            }
                        }
                        Err(e) => {
                            if let Some(d) = &mut ws.files.dialog {
                                d.set_busy(false);
                            }
                            ws.files.error = Some(e);
                        }
                    },
                );
            }
            FileDialog::Rename {
                path,
                name,
                refs,
                update,
                ..
            } => {
                let Some(to) = FileKey::in_folder(path.parent(), OsStr::new(name.trim())) else {
                    self.files.error = Some("A name can't contain a folder separator.".to_owned());
                    self.files.dialog = Some(FileDialog::Rename {
                        path,
                        name,
                        refs,
                        update,
                        busy: false,
                    });
                    return;
                };
                let reload: Vec<String> = refs.iter().map(|r| r.file.clone()).collect();
                self.files.dialog = Some(FileDialog::Rename {
                    path: path.clone(),
                    name,
                    refs,
                    update,
                    busy: true,
                });
                self.after_saving(backend, settings, move |_, b| {
                    Workspace::job(
                        b,
                        move |s| {
                            s.rename_path_os(path.rel().as_path(), to.rel().as_path(), update)
                                .map(|n| (path, to, n))
                        },
                        move |ws, b, r| match r {
                            Ok((from, to, n)) => {
                                ws.files.dialog = None;
                                ws.renamed(b, &from, &to);
                                let files = reload.iter().collect::<std::collections::HashSet<_>>().len();
                                let missed = if update { files.saturating_sub(n) } else { 0 };
                                if missed > 0 {
                                    ws.file_failure(format!("Renamed, but {missed} file{} naming it could not be updated.", if missed == 1 { "" } else { "s" }));
                                }
                                if update {
                                    for f in remapped_reload_paths(&reload, &from, &to) {
                                        ws.reload(b, &f);
                                    }
                                }
                                ws.push_undo(
                                    format!("Rename {}", from.name().to_string_lossy()),
                                    Undo::Rename(vec![(to, from)], update),
                                );
                                ws.refresh_tree(b);
                            }
                            Err(e) => {
                                if let Some(d) = &mut ws.files.dialog {
                                    d.set_busy(false);
                                }
                                ws.files.error = Some(e);
                            }
                        },
                    );
                });
            }
            FileDialog::Move {
                paths,
                folder,
                update,
                ..
            } => {
                self.save_all_quietly(backend, settings);
                self.run_move(backend, settings, paths, folder, update);
            }
            FileDialog::Trash { paths, .. } => {
                self.save_all_quietly(backend, settings);
                self.run_trash(backend, paths, system)
            }
            FileDialog::Unused { picked, .. } => {
                self.save_all_quietly(backend, settings);
                self.run_trash(backend, picked, system)
            }
            FileDialog::Deleted(_) => {}
        }
    }
}

/// `.refs`: the lines that point at a file.
fn ref_list(ui: &mut Ui, p: &Palette, refs: &[Reference]) {
    boxed(ui, p, |ui| {
        let font = FontId::monospace(11.5);
        for r in refs {
            let job = widgets::Rich::new()
                .add(&format!("{}:{}", r.file, r.line), font.clone(), p.muted)
                .add(&format!(" {}", r.text), font.clone(), p.ink);
            ui.add(egui::Label::new(job.0).truncate());
        }
    });
}

/// A list box on --surface-2, at most 190 px tall.
fn boxed(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(p.surface_2)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(crate::theme::R)
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let w = ui.available_width();
            ui.allocate_ui(vec2(w, 174.0), |ui| {
                egui::ScrollArea::vertical()
                    .max_height(174.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        add(ui);
                    });
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_undo_of_a_move_keeps_the_rest_for_later() {
        use crate::app::tests::{app, canonical_str, dirs, wait_for};
        let tmp = crate::testing::tempdir().unwrap();
        let project = tmp.path().join("paper");
        std::fs::create_dir_all(project.join("parts")).unwrap();
        std::fs::write(project.join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(project.join("parts/a.tex"), "a").unwrap();
        std::fs::write(project.join("parts/b.tex"), "b").unwrap();
        // Something else took b.tex's old place, so moving it back fails.
        std::fs::write(project.join("b.tex"), "other").unwrap();
        let root = canonical_str(&project);
        let d = dirs(tmp.path());
        let mut recents = crate::store::Recents::default();
        recents.remember(&root, 1.0);
        recents.save(&d);
        crate::store::Settings {
            first_run_done: true,
            last_seen_version: env!("CARGO_PKG_VERSION").into(),
            trusted_projects: vec![root],
            ..crate::store::Settings::default()
        }
        .save(&d)
        .unwrap();
        let mut h = app(tmp.path());
        wait_for(&mut h, "the project", |h| h.state().project.is_some());
        let app = h.state_mut();
        let ws = app.project.as_mut().unwrap();
        ws.push_undo(
            "Move 2 files".into(),
            Undo::Rename(
                vec![
                    ("parts/a.tex".into(), "a.tex".into()),
                    ("parts/b.tex".into(), "b.tex".into()),
                ],
                false,
            ),
        );
        ws.undo_files(&app.backend, &app.settings);
        wait_for(&mut h, "the undo", |_| project.join("a.tex").exists());
        wait_for(&mut h, "what is left in the log", |h| {
            h.state().project.as_ref().unwrap().files.log.len() == 1
        });
        let ws = h.state().project.as_ref().unwrap();
        assert!(matches!(
            &ws.files.log[0].1,
            Undo::Rename(rest, false)
                if rest == &[(FileKey::from("parts/b.tex"), FileKey::from("b.tex"))]
        ));
        assert!(project.join("parts/b.tex").exists());
    }

    // treeModel.test.ts
    #[test]
    fn names_paths_and_ranges() {
        let taken = vec![OsString::from("main copy.tex")];
        assert_eq!(
            copy_name(OsStr::new("main.tex"), false, &[]),
            "main copy.tex"
        );
        assert_eq!(
            copy_name(OsStr::new("main.tex"), false, &taken),
            "main copy 2.tex"
        );
        assert_eq!(copy_name(OsStr::new("figs.v2"), true, &[]), "figs.v2 copy");
        assert_eq!(
            copy_name(OsStr::new(".latexmkrc"), false, &[]),
            ".latexmkrc copy"
        );
        let k = |v: &[&str]| v.iter().map(|x| FileKey::from(*x)).collect::<Vec<_>>();
        let key = |x: &str| FileKey::from(x);
        assert_eq!(top_level_keys(&k(&["a", "a/b", "c", "a"])), k(&["a", "c"]));
        let rows = k(&["a", "b", "c", "d"]);
        assert_eq!(range(&rows, &key("c"), &key("a")), k(&["a", "b", "c"]));
        assert_eq!(range(&rows, &key("x"), &key("b")), k(&["b"]));
        assert_eq!(remap("ch/a.tex", "ch", "chapters"), "chapters/a.tex");
        assert_eq!(remap("chx/a.tex", "ch", "chapters"), "chx/a.tex");
        assert_eq!(parent_of("a/b/c.tex"), "a/b");
        // treeModel.test.ts canMove
        assert!(can_move(&k(&["a/x.tex"]), None));
        assert!(!can_move(&k(&["a/x.tex"]), Some(key("a"))), "already there");
        assert!(!can_move(&k(&["a"]), Some(key("a/b"))), "into itself");
        assert!(can_move(&k(&["a", "b/c.tex"]), Some(key("b/d"))));
    }

    #[test]
    fn all_dir_paths_collects_nested_directories_only() {
        let entry = |path: &str, is_dir: bool, children: Vec<Entry>| Entry {
            name: base_name(path).to_owned(),
            path: path.to_owned(),
            is_dir,
            size: 0,
            modified: 0,
            children,
            path_os: None,
            name_os: None,
        };
        let tree = vec![
            entry("main.tex", false, vec![]),
            entry(
                "chapters",
                true,
                vec![
                    entry("chapters/intro.tex", false, vec![]),
                    entry(
                        "chapters/figs",
                        true,
                        vec![entry("chapters/figs/plot.png", false, vec![])],
                    ),
                ],
            ),
            entry("appendix", true, vec![]),
        ];
        let mut out = std::collections::HashSet::new();
        all_dir_paths(&tree, &mut out);
        let expected: std::collections::HashSet<FileKey> =
            ["chapters", "chapters/figs", "appendix"]
                .into_iter()
                .map(FileKey::from)
                .collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn renamed_remaps_all_path_keyed_fields_including_directory_prefixes_and_reloads() {
        // BUG-080: Workspace::renamed must remap collapsed, cursor.0, reloading, no_build,
        // auto_writes, and restoring (including directory prefix renames), and rename-reload
        // paths must remap self-referenced files inside renamed folders.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(proj.join("ch/sub")).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\input{ch/a}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("ch/a.tex"), "\\input{ch/b}\n").unwrap();
        std::fs::write(proj.join("ch/b.tex"), "hello\n").unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);

        let mut ed = crate::editor::view::Editor::new("\\input{ch/b}\n", true);
        ed.path = "ch/a.tex".into();
        ws.tabs.editors.insert("ch/a.tex".into(), ed);
        ws.saves.buffers.loaded("ch/a.tex", "\\input{ch/b}\n");
        ws.collapsed.insert("ch".into());
        ws.collapsed.insert("ch/sub".into());
        ws.collapsed.insert("other".into());
        ws.cursor = ("ch/a.tex".into(), 3);
        ws.saves.reloading.insert("ch/a.tex".into());
        ws.saves.no_build.insert("ch/a.tex".into());
        ws.saves.auto_writes.insert("ch/a.tex".into());
        ws.tabs.restoring = Some((
            vec!["ch/a.tex".into(), "main.tex".into()],
            Some("ch/a.tex".into()),
        ));

        ws.renamed(&backend, &FileKey::from("ch"), &FileKey::from("chapters"));

        assert!(ws.tabs.editors.contains_key("chapters/a.tex"));
        assert_eq!(ws.tabs.editors["chapters/a.tex"].path, "chapters/a.tex");
        assert!(ws.saves.buffers.last_saved.contains_key("chapters/a.tex"));
        assert!(ws.collapsed.contains("chapters"));
        assert!(ws.collapsed.contains("chapters/sub"));
        assert!(ws.collapsed.contains("other"));
        assert!(!ws.collapsed.contains("ch"));
        assert!(!ws.collapsed.contains("ch/sub"));
        assert_eq!(ws.cursor, ("chapters/a.tex".into(), 3));
        assert!(
            ws.saves.reloading.contains("chapters/a.tex")
                && !ws.saves.reloading.contains("ch/a.tex")
        );
        assert!(
            ws.saves.no_build.contains("chapters/a.tex") && !ws.saves.no_build.contains("ch/a.tex")
        );
        assert!(
            ws.saves.auto_writes.contains("chapters/a.tex")
                && !ws.saves.auto_writes.contains("ch/a.tex")
        );
        assert_eq!(
            ws.tabs.restoring,
            Some((
                vec!["chapters/a.tex".into(), "main.tex".into()],
                Some("chapters/a.tex".into())
            ))
        );

        // Reload paths for references inside a renamed folder remap cleanly and deduplicate.
        let reload = vec![
            "main.tex".to_owned(),
            "ch/a.tex".to_owned(),
            "ch/a.tex".to_owned(),
            "chx/stay.tex".to_owned(),
        ];
        assert_eq!(
            remapped_reload_paths(&reload, &FileKey::from("ch"), &FileKey::from("chapters"),),
            vec![
                "main.tex".to_owned(),
                "chapters/a.tex".to_owned(),
                "chx/stay.tex".to_owned(),
            ]
        );
    }

    #[test]
    fn ov8_add_as_build_target_tree_context_menu_appends_and_deduplicates() {
        use egui_kittest::kittest::Queryable;

        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nPaper\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("slides.tex"),
            "\\documentclass{beamer}\n\\begin{document}\nSlides\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("notes.txt"), "plain notes\n").unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = Settings::default();

        assert!(!ws.can_add_build_target("main.tex"));
        assert!(!ws.can_add_build_target("notes.txt"));
        assert!(ws.can_add_build_target("slides.tex"));

        let at = egui::Rect::from_min_size(egui::pos2(40.0, 40.0), egui::Vec2::ZERO);
        ws.menu = Some(Menu::Tree(Some("slides.tex".into()), at));
        let mut h = crate::testing::cpu_harness_state(
            [600.0, 500.0],
            crate::theme::LIGHT,
            |ui, (ws, backend, settings): &mut (Workspace, Backend, Settings)| {
                if let Some(Menu::Tree(entry, at)) = ws.menu.clone() {
                    ws.tree_menu(ui.ctx(), &crate::theme::LIGHT, backend, settings, entry, at);
                }
            },
            (ws, backend, settings),
        );
        h.run_steps(3);
        h.get_by_label("Add as build target").click();
        h.run_steps(2);

        let (ws, backend, settings) = h.state_mut();
        assert_eq!(ws.info.config.targets.len(), 1);
        assert_eq!(ws.info.config.targets[0].name, "slides");
        assert_eq!(ws.info.config.targets[0].main, "slides.tex");
        assert!(
            ws.notices
                .iter()
                .any(|n| n.tone == Tone::Ok && n.text.contains("slides.tex")),
            "expected confirmation notice"
        );
        assert!(
            !ws.can_add_build_target("slides.tex"),
            "already-registered target must not be offered again"
        );

        // Drain the serialized `write_config` job and confirm persistence to `lemmata.toml`.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ws.config_writing {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out writing lemmata.toml"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(backend, settings, msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let toml = std::fs::read_to_string(proj.join("lemmata.toml")).unwrap();
        assert!(
            toml.contains("slides.tex"),
            "expected target in lemmata.toml: {toml}"
        );
    }

    #[test]
    fn bug207_file_rename_dialog_disables_noop_blank_and_busy_submit() {
        let mk = |path: &str, name: &str, busy: bool| FileDialog::Rename {
            path: path.into(),
            name: name.into(),
            refs: Vec::new(),
            update: true,
            busy,
        };
        assert!(!mk("chapters/intro.tex", "intro.tex", false).can_submit());
        assert!(!mk("chapters/intro.tex", "  intro.tex  ", false).can_submit());
        assert!(!mk("chapters/intro.tex", "", false).can_submit());
        assert!(!mk("chapters/intro.tex", "   ", false).can_submit());
        assert!(!mk("chapters/intro.tex", "overview.tex", true).can_submit());
        assert!(mk("chapters/intro.tex", "overview.tex", false).can_submit());
        assert!(mk("chapters/intro.tex", " overview.tex ", false).can_submit());
    }
}
