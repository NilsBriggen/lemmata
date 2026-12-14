//! History (HistoryPanel.svelte and App.svelte's snapshots): snapshots of the project, a diff of
//! any changed file, one-file and whole-project restores, and reviewing the changes since a
//! snapshot as hunks to accept or reject. Snapshots live in git inside `.lemmata`.

use super::{Tone, Workspace};
use crate::backend::{Backend, Msg};
use crate::icons;
use crate::panels::hunks;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, Size};
use eframe::egui::{self, Color32, CornerRadius, FontId, Margin, Rect, Stroke, Ui, pos2, vec2};
use lemmata_history::{Change, Snapshot};
use lemmata_shell::history::HistoryStatus;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

/// While the user edits, a snapshot every ten minutes.
const AUTO_SNAPSHOT: Duration = Duration::from_secs(10 * 60);
const REVIEWED: &str = "Reviewed";
/// Snapshots listed at first, and added by each "Show older snapshots".
const PAGE: usize = 200;

pub struct ReviewFile {
    pub path: String,
    pub old: String,
    pub hunks: Vec<hunks::Hunk>,
}

type DiffRows = Vec<(Option<usize>, String, u8)>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffCacheKey {
    id: String,
    path: String,
    other: Option<String>,
    then_len: usize,
    then_hash: u64,
    now_len: usize,
    now_hash: u64,
}

fn text_fingerprint(text: &str) -> (usize, u64) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    (text.len(), h.finish())
}

enum UnopenedOp {
    Reject {
        path: String,
        old: String,
        keys: HashSet<String>,
        auto_compile: bool,
        autosave_ms: f64,
    },
    Write {
        path: String,
        text: String,
        auto_compile: bool,
        autosave_ms: f64,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistorySource {
    #[default]
    Snapshots,
    Git,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffFailure {
    pub message: String,
    pub git_rev: Option<String>,
    pub snapshot_id: Option<String>,
    pub label: String,
}

pub struct History {
    pub status: Option<HistoryStatus>,
    pub snapshots: Vec<Snapshot>,
    /// Active source in the History review card (`Snapshots | Git`, `OV-3`).
    pub source: HistorySource,
    /// Recent Git commits loaded when `HistorySource::Git` is selected (`OV-3`).
    pub git_commits: Vec<lemmata_git::Commit>,
    pub git_loading: bool,
    pub git_error: Option<String>,
    /// Selected Git revision in the History review card (`OV-3`).
    pub git_rev: String,
    /// Last `latexdiff` error, offering 1-click safe-math and non-flattened retries (`OV-3`).
    pub diff_error: Option<DiffFailure>,
    pub error: Option<String>,
    pub on: bool,
    /// True once `ensure_history` has finished initializing or probing the store.
    pub ready: bool,
    open: Option<String>,
    compare: Option<String>,
    compared: Vec<Change>,
    /// A file's diff: snapshot id, path, the other snapshot (None: the current text), the texts.
    diff: Option<(String, String, Option<String>, String, String)>,
    diff_cache: Option<(DiffCacheKey, DiffRows)>,
    /// Open editor `doc.version` last synced into `diff` when comparing against current text.
    diff_editor_version: Option<u64>,
    #[cfg(test)]
    diff_computes: usize,
    confirm_restore: bool,
    /// The snapshot has no copy of the open diff's file, so restoring it removes the file.
    restore_removes: bool,
    editing: Option<(String, String)>,
    editing_focused: bool,
    confirm_all: Option<String>,
    /// "": since the last snapshot marked as reviewed.
    pub(crate) since: String,
    review: Option<(Snapshot, Vec<ReviewFile>)>,
    accepted: HashSet<String>,
    /// Serialized queue of unopened-file hunk rejects / writes so rapid clicks never race (`BUG-079`).
    unopened_ops: VecDeque<UnopenedOp>,
    unopened_in_flight: bool,
    pub busy: Option<&'static str>,
    pdf: Option<(String, String)>,
    /// The "Save a snapshot" dialog's name, while it's open.
    pub label: Option<String>,
    label_focused: bool,
    /// When the last snapshot was taken (None: none yet this session, so the first save takes one).
    pub last: Option<Instant>,
    pub edited: bool,
    /// How many of the newest snapshots are listed.
    pub limit: usize,
}

impl Default for History {
    fn default() -> Self {
        Self {
            status: None,
            snapshots: Vec::new(),
            source: HistorySource::Snapshots,
            git_commits: Vec::new(),
            git_loading: false,
            git_error: None,
            git_rev: String::new(),
            diff_error: None,
            error: None,
            on: true,
            ready: false,
            open: None,
            compare: None,
            compared: Vec::new(),
            diff: None,
            diff_cache: None,
            diff_editor_version: None,
            #[cfg(test)]
            diff_computes: 0,
            confirm_restore: false,
            restore_removes: false,
            editing: None,
            editing_focused: false,
            confirm_all: None,
            since: String::new(),
            review: None,
            accepted: HashSet::new(),
            unopened_ops: VecDeque::new(),
            unopened_in_flight: false,
            busy: None,
            pdf: None,
            label: None,
            label_focused: false,
            last: None,
            edited: false,
            limit: PAGE,
        }
    }
}

fn diff_rows(then: &str, now: &str) -> DiffRows {
    let hs = hunks::compute(then, now);
    let lines: Vec<&str> = now.split_inclusive('\n').collect();
    let mut rows = Vec::new();
    let mut line = 0usize;
    let push_same = |rows: &mut DiffRows, from: usize, to: usize, first: bool, last: bool| {
        let n = to - from;
        let keep_head = if first { 0 } else { 3 };
        let keep_tail = if last { 0 } else { 3 };
        if n >= keep_head + keep_tail + 6 {
            for (k, l) in lines.iter().enumerate().take(from + keep_head).skip(from) {
                rows.push((Some(k + 1), l.trim_end_matches('\n').to_owned(), 0));
            }
            rows.push((
                None,
                format!("{} unchanged lines", n - keep_head - keep_tail),
                3,
            ));
            for (k, l) in lines.iter().enumerate().take(to).skip(to - keep_tail) {
                rows.push((Some(k + 1), l.trim_end_matches('\n').to_owned(), 0));
            }
        } else {
            for (k, l) in lines.iter().enumerate().take(to).skip(from) {
                rows.push((Some(k + 1), l.trim_end_matches('\n').to_owned(), 0));
            }
        }
    };
    for (i, h) in hs.iter().enumerate() {
        let start = now[..h.new_from].matches('\n').count();
        push_same(&mut rows, line, start, i == 0, false);
        for l in h.old_text.split_inclusive('\n') {
            rows.push((None, l.trim_end_matches('\n').to_owned(), 1));
        }
        let n = h.new_text.split_inclusive('\n').count();
        for (k, l) in lines.iter().enumerate().take(start + n).skip(start) {
            rows.push((Some(k + 1), l.trim_end_matches('\n').to_owned(), 2));
        }
        line = start + n;
    }
    push_same(&mut rows, line, lines.len(), hs.is_empty(), true);
    rows
}

impl History {
    pub fn has_viewer(&self) -> bool {
        self.diff.is_some() || self.review.is_some()
    }

    pub fn clear_viewer(&mut self) {
        self.diff = None;
        self.diff_cache = None;
        self.diff_editor_version = None;
        self.review = None;
    }

    pub(super) fn remap(&mut self, from: &str, to: &str) {
        let moved = |p: &str| super::files::remap(p, from, to);
        if let Some((_, p, _, _, _)) = &mut self.diff {
            *p = moved(p);
        }
        if let Some((key, _)) = &mut self.diff_cache {
            key.path = moved(&key.path);
        }
        if let Some((_, files)) = &mut self.review {
            for f in files {
                f.path = moved(&f.path);
            }
        }
        for op in &mut self.unopened_ops {
            match op {
                UnopenedOp::Reject { path, .. } | UnopenedOp::Write { path, .. } => {
                    *path = moved(path);
                }
            }
        }
    }

    fn diff_rows_cached(&mut self) -> &DiffRows {
        let Some((id, path, other, then, now)) = self.diff.as_ref() else {
            static EMPTY: DiffRows = Vec::new();
            return &EMPTY;
        };
        let (then_len, then_hash) = text_fingerprint(then);
        let (now_len, now_hash) = text_fingerprint(now);
        let key = DiffCacheKey {
            id: id.clone(),
            path: path.clone(),
            other: other.clone(),
            then_len,
            then_hash,
            now_len,
            now_hash,
        };
        let changed = self.diff_cache.as_ref().is_none_or(|(k, _)| *k != key);
        if changed {
            let rows = diff_rows(then, now);
            self.diff_cache = Some((key, rows));
            #[cfg(test)]
            {
                self.diff_computes += 1;
            }
        }
        &self.diff_cache.as_ref().unwrap().1
    }
}

impl Workspace {
    /// On opening a project: history is turned on unless git is missing.
    pub fn ensure_history(&mut self, backend: &Backend) {
        Self::job(
            backend,
            |shell| {
                let s = shell.history_status()?;
                if matches!(s, HistoryStatus::NotARepo) {
                    shell.history_enable()?;
                } else if matches!(s, HistoryStatus::On) {
                    // Outside changes made since the last session (a pull, a sync) get a snapshot
                    // of their own, apart from the first edit. A no-op if nothing changed.
                    let _ = shell.history_snapshot("Automatic snapshot".into());
                }
                Ok::<_, String>(!matches!(
                    s,
                    HistoryStatus::NoGit { .. } | HistoryStatus::UntrustedRepo
                ))
            },
            |ws, b, r| match r {
                Ok(on) => {
                    ws.panels.history.ready = true;
                    ws.panels.history.on = on;
                    if on && ws.panels.history.edited && ws.panels.history.last.is_none() {
                        ws.take_snapshot(b, "Automatic snapshot".into());
                    } else {
                        ws.load_history(b);
                    }
                }
                Err(e) => {
                    ws.panels.history.ready = true;
                    ws.panels.history.on = false;
                    ws.notice(format!("History is off for this project: {e}"), Tone::Info);
                }
            },
        );
    }

    pub fn load_history(&mut self, backend: &Backend) {
        let limit = self.panels.history.limit;
        Self::job(
            backend,
            move |shell| {
                let s = shell.history_status()?;
                let list = if matches!(s, HistoryStatus::On) {
                    shell.history_list(limit)?
                } else {
                    Vec::new()
                };
                Ok::<_, String>((s, list))
            },
            |ws, _, r| match r {
                Ok((s, list)) => {
                    ws.panels.history.status = Some(s);
                    ws.panels.history.snapshots = list;
                }
                Err(e) => ws.panels.history.error = Some(e),
            },
        );
    }

    pub fn take_snapshot(&mut self, backend: &Backend, label: String) {
        self.panels.history.last = Some(Instant::now());
        self.panels.history.edited = false;
        let manual = label != "Automatic snapshot";
        let name = label.clone();
        Self::job(
            backend,
            move |shell| shell.history_snapshot(label),
            move |ws, b, r| {
                match r {
                Ok(Some(_)) => ws.load_history(b),
                Ok(None) if manual => ws.notice(
                    format!("Nothing changed since the last snapshot, so “{name}” wasn't saved. Rename the newest one instead."),
                    Tone::Info,
                ),
                Ok(None) => {}
                Err(e) => {
                    // The next timer tick tries again.
                    ws.panels.history.edited = true;
                    ws.notice(format!("Couldn't save a snapshot: {e}"), Tone::Error);
                }
            }
            },
        );
    }

    /// After a save: the first of a session takes a snapshot, later ones every ten minutes.
    pub fn snapshot_after_save(&mut self, backend: &Backend) {
        self.panels.history.edited = true;
        if self.panels.history.ready && self.panels.history.on && self.panels.history.last.is_none()
        {
            self.take_snapshot(backend, "Automatic snapshot".into());
        }
    }

    pub fn snapshot_timer(&mut self, backend: &Backend) {
        if self.panels.history.ready
            && self.panels.history.on
            && self.panels.history.edited
            && self
                .panels
                .history
                .last
                .is_some_and(|t| t.elapsed() > AUTO_SNAPSHOT)
        {
            self.take_snapshot(backend, "Automatic snapshot".into());
        }
    }

    /// Ctrl+Shift+S's dialog: "Save a snapshot".
    pub fn snapshot_dialog(&mut self, ctx: &egui::Context, p: &Palette, backend: &Backend) {
        let Some(mut label) = self.panels.history.label.clone() else {
            self.panels.history.label_focused = false;
            return;
        };
        let mut enter = false;
        let mut save = false;
        let mut cancel = false;
        let need_focus = !self.panels.history.label_focused;
        let r = widgets::modal_with(
            ctx,
            p,
            "Save a snapshot",
            Some("Give it a name you'll recognise later, like “Sent to supervisor”."),
            440.0,
            |ui| {
                let r = widgets::text_input(ui, p, &mut label, "Snapshot", false);
                ui.ctx()
                    .accesskit_node_builder(r.id, |n| n.set_label("Snapshot name"));
                if need_focus {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    enter = true;
                }
            },
            Some(&mut |ui: &mut Ui| {
                if Button::new("Save snapshot")
                    .kind(Kind::Primary)
                    .show(ui, p)
                    .clicked()
                {
                    save = true;
                }
                if Button::new("Cancel").show(ui, p).clicked() {
                    cancel = true;
                }
            }),
        );
        if need_focus {
            self.panels.history.label_focused = true;
        }
        if r.closed || cancel {
            self.panels.history.label = None;
            self.panels.history.label_focused = false;
        } else if save || enter {
            self.panels.history.label = None;
            self.panels.history.label_focused = false;
            let l = label.trim();
            self.take_snapshot(
                backend,
                if l.is_empty() {
                    "Snapshot".into()
                } else {
                    l.to_owned()
                },
            );
        } else {
            self.panels.history.label = Some(label);
        }
    }

    /// Reads a file again from disk after a restore, a replace or a rename changed it. Edits made
    /// since stay unsaved, so the disk text then asks which version to keep instead of replacing them.
    /// If the restored snapshot removed the file from disk, closes clean/viewer tabs cleanly instead
    /// of emitting a spurious read-error toast, while dirty open editors become deleted-file
    /// conflicts so unsaved edits are never silently destroyed (`BUG-077`); open image/PDF viewer
    /// tabs are refreshed too. All disk probing runs off the UI thread (`BUG-163`).
    pub(crate) fn reload(&mut self, backend: &Backend, path: &str) {
        enum ReloadDisk {
            Missing,
            Text(Result<String, String>),
            Viewer,
        }
        let is_editor = self.tabs.editors.contains_key(path);
        let is_viewer = self.tabs.viewers.contains_key(path);
        if !is_editor && !is_viewer {
            return;
        }
        let p = path.to_owned();
        let full = self.info.root.join(path);
        Self::job(
            backend,
            move |shell| {
                if !full.exists() {
                    ReloadDisk::Missing
                } else if is_editor {
                    ReloadDisk::Text(shell.read_text(p))
                } else {
                    ReloadDisk::Viewer
                }
            },
            {
                let path = path.to_owned();
                move |ws, b, res| match res {
                    ReloadDisk::Missing => {
                        if ws.tabs.editors.contains_key(&path) && ws.saves.buffers.is_dirty(&path) {
                            ws.saves.reloading.remove(&path);
                            ws.saves.buffers.conflict(&path);
                            ws.deleted_conflicts.insert(path.clone().into());
                            ws.conflict_deferred.remove(&path);
                        } else if ws.tabs.editors.contains_key(&path)
                            || ws.tabs.viewers.contains_key(&path)
                        {
                            ws.saves.reloading.remove(&path);
                            ws.deleted_conflicts.remove(&path);
                            ws.drop_tab(b, &path);
                        }
                    }
                    ReloadDisk::Text(text) => {
                        ws.on_disk_text(b, crate::paths::FileKey::from(path.as_str()), text)
                    }
                    ReloadDisk::Viewer => {
                        if ws.tabs.viewers.contains_key(&path) {
                            ws.read_viewer(b, &path);
                        }
                    }
                }
            },
        );
    }

    pub(super) fn show_history_viewer(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) {
        let rect = ui.max_rect();
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::R_LG - 1), p.surface);
        if self.panels.history.diff.is_some() {
            self.history_diff(ui, p, backend, settings);
        } else if self.panels.history.review.is_some() {
            self.history_review(ui, p, backend, settings);
        }
    }

    pub(super) fn history_panel(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        let mut settings_changed = false;
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, p.app);
        let can_snap = matches!(self.panels.history.status, Some(HistoryStatus::On));
        let mut snap = false;
        let rest = super::panels::side_head(ui, p, "History", |ui| {
            if can_snap {
                let btn = Button::new("Snapshot")
                    .with_icon(icons::PLUS)
                    .icon_size(13.0)
                    .kind(Kind::Ghost)
                    .size(Size::Sm)
                    .show(ui, p);
                ui.ctx()
                    .accesskit_node_builder(btn.id, |n| n.set_label("Save a snapshot"));
                if btn
                    .on_hover_text("Save a snapshot (Ctrl+Shift+S)")
                    .clicked()
                {
                    snap = true;
                }
            }
        });
        if snap {
            self.panels.history.label = Some(String::new());
        }
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rest));
        let ui = &mut c;
        if let Some(e) = self.panels.history.error.clone() {
            egui::Frame::NONE
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(e).size(12.0).color(p.error)).wrap(),
                    );
                });
        }
        if let Some(fail) = self.panels.history.diff_error.clone() {
            let mut retry: Option<lemmata_history::DiffMode> = None;
            let mut dismiss = false;
            let busy_now = self.panels.history.busy.is_some();
            egui::Frame::NONE
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.error.gamma_multiply(0.45)))
                        .corner_radius(theme::R_MD)
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 6.0;
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("Diff PDF failed")
                                        .font(FontId::new(12.0, theme::font::sans_600()))
                                        .color(p.error),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if Button::icon(icons::X, "Dismiss diff error")
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .icon_size(12.0)
                                            .show_icon(ui, p)
                                            .clicked()
                                        {
                                            dismiss = true;
                                        }
                                    },
                                );
                            });
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&fail.message)
                                        .size(11.5)
                                        .color(p.error),
                                )
                                .wrap(),
                            );
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if Button::new("Retry (safe math)")
                                    .size(Size::Sm)
                                    .enabled(!busy_now)
                                    .show(ui, p)
                                    .on_hover_text(
                                        "Runs latexdiff with --math-markup=0 --disable-citation-markup",
                                    )
                                    .clicked()
                                {
                                    retry = Some(lemmata_history::DiffMode::SafeMath);
                                }
                                if Button::new("Retry (non-flattened)")
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .enabled(!busy_now)
                                    .show(ui, p)
                                    .on_hover_text(
                                        "Runs latexdiff on the main file without --flatten",
                                    )
                                    .clicked()
                                {
                                    retry = Some(lemmata_history::DiffMode::NoFlatten);
                                }
                            });
                        });
                });
            if dismiss {
                self.panels.history.diff_error = None;
            } else if let Some(mode) = retry {
                self.retry_latexdiff(
                    backend,
                    settings,
                    fail.git_rev,
                    fail.snapshot_id,
                    fail.label,
                    mode,
                );
            }
        }
        let intro = |ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)| {
            egui::Frame::NONE
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.card_hairline))
                        .corner_radius(theme::R_MD)
                        .shadow(p.shadow_card)
                        .inner_margin(Margin::symmetric(12, 12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 10.0;
                            add(ui);
                        });
                });
        };
        let muted = |ui: &mut Ui, t: &str| {
            ui.add(egui::Label::new(egui::RichText::new(t).size(12.5).color(p.muted)).wrap());
        };
        match self.panels.history.status.clone() {
            None => {}
            Some(HistoryStatus::NotARepo) => {
                let mut enable = false;
                intro(ui, &mut |ui| {
                    muted(
                        ui,
                        "History keeps snapshots of your project so you can see what changed and bring back earlier versions. Snapshots are taken every 10 minutes while you work, and whenever you press Ctrl+Shift+S.",
                    );
                    muted(
                        ui,
                        "It uses git and keeps the snapshots in the project's .lemmata folder; the project folder itself doesn't change.",
                    );
                    if Button::new("Turn on history")
                        .kind(Kind::Primary)
                        .show(ui, p)
                        .clicked()
                    {
                        enable = true;
                    }
                });
                if enable {
                    Self::job(
                        backend,
                        |s| s.history_enable(),
                        |ws, b, r| match r {
                            Ok(()) => ws.load_history(b),
                            Err(e) => ws.panels.history.error = Some(e),
                        },
                    );
                }
            }
            Some(HistoryStatus::UntrustedRepo) => {
                let mut open_settings = false;
                intro(ui, &mut |ui| {
                    muted(
                        ui,
                        "History is off for this restricted git repository: a repository can bring hooks and filters that run programs. Trust the project in its settings to use its git history.",
                    );
                    if Button::new("Project settings")
                        .kind(Kind::Primary)
                        .show(ui, p)
                        .clicked()
                    {
                        open_settings = true;
                    }
                });
                if open_settings {
                    self.open_project_trust_settings();
                }
            }
            Some(HistoryStatus::NoGit { message }) => intro(ui, &mut |ui| muted(ui, &message)),
            Some(HistoryStatus::On) => {
                settings_changed |= self.history_list(ui, p, backend, settings);
            }
        }
        settings_changed
    }

    fn base_snapshot(&self) -> Option<Snapshot> {
        let h = &self.panels.history;
        if h.since.is_empty() {
            h.snapshots
                .iter()
                .find(|s| s.label.starts_with(REVIEWED))
                .cloned()
        } else {
            h.snapshots.iter().find(|s| s.id == h.since).cloned()
        }
    }

    fn history_list(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        let mut settings_changed = false;
        let busy = self.panels.history.busy;
        let last_reviewed = self
            .panels
            .history
            .snapshots
            .iter()
            .find(|s| s.label.starts_with(REVIEWED))
            .cloned();
        let base = self.base_snapshot();
        // Review card on quiet ground with Snapshots | Git mode toggle (`OV-3`).
        let mut act: Option<&str> = None;
        let mut switched_to_git = false;
        let mut reload_git = false;
        let mut diff_git_now: Option<(String, String)> = None;
        let mut diff_snap_now: Option<(String, String)> = None;
        egui::Frame::NONE
            .inner_margin(Margin {
                left: 10,
                right: 10,
                top: 4,
                bottom: 8,
            })
            .show(ui, |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.card_hairline))
                    .corner_radius(theme::R_MD)
                    .shadow(p.shadow_card)
                    .inner_margin(Margin::symmetric(10, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        let sel_idx = match self.panels.history.source {
                            HistorySource::Snapshots => 0,
                            HistorySource::Git => 1,
                        };
                        if let Some(clicked) = widgets::segmented(
                            ui,
                            p,
                            &[
                                (Some(icons::HISTORY), "Snapshots"),
                                (Some(icons::GIT_BRANCH), "Git"),
                            ],
                            sel_idx,
                            false,
                        ) {
                            let next = if clicked == 1 {
                                HistorySource::Git
                            } else {
                                HistorySource::Snapshots
                            };
                            if self.panels.history.source != next {
                                self.panels.history.source = next;
                                if next == HistorySource::Git {
                                    switched_to_git = true;
                                }
                            }
                        }
                        if self.panels.history.source == HistorySource::Snapshots {
                            ui.label(
                                egui::RichText::new("Review changes since")
                                    .size(11.5)
                                    .color(p.muted),
                            );
                            let first = match &last_reviewed {
                                Some(s) => {
                                    format!(
                                        "my last review · {}",
                                        crate::when::medium_secs(s.time)
                                    )
                                }
                                None => "Choose a snapshot…".into(),
                            };
                            let mut opts: Vec<(String, String)> = vec![(String::new(), first)];
                            opts.extend(self.panels.history.snapshots.iter().map(|s| {
                                (
                                    s.id.clone(),
                                    format!("{} · {}", s.label, crate::when::medium_secs(s.time)),
                                )
                            }));
                            let o: Vec<(&str, &str)> =
                                opts.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                            let sw = ui.available_width();
                            ui.allocate_ui(vec2(sw, 28.0), |ui| {
                                widgets::select(
                                    ui,
                                    p,
                                    "Review changes since",
                                    &mut self.panels.history.since,
                                    &o,
                                )
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if Button::new(if busy == Some("review") {
                                    "Looking…"
                                } else {
                                    "Review changes"
                                })
                                .kind(Kind::Primary)
                                .size(Size::Sm)
                                .enabled(base.is_some() && busy.is_none())
                                .show(ui, p)
                                .clicked()
                                {
                                    act = Some("review");
                                }
                                if Button::new(if busy == Some("pdf") {
                                    "Making PDF…"
                                } else {
                                    "Diff PDF from here"
                                })
                                .with_icon(icons::FILE_TEXT)
                                .icon_size(13.0)
                                .kind(Kind::Ghost)
                                .size(Size::Sm)
                                .enabled(base.is_some() && busy.is_none() && self.trusted)
                                .show(ui, p)
                                .on_hover_text(if !self.trusted {
                                    "Needs latexmk, which restricted projects don't run. Trust the project in its settings to use it."
                                } else if base.is_none() {
                                    "Choose a snapshot first."
                                } else {
                                    "Compiles the old and the new version with latexdiff into one PDF with the changes marked."
                                })
                                .clicked()
                                {
                                    act = Some("pdf");
                                }
                                if Button::new("Mark as reviewed")
                                    .with_icon(icons::CHECK)
                                    .icon_size(13.0)
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .enabled(busy.is_none() && !self.panels.history.snapshots.is_empty())
                                    .show(ui, p)
                                    .on_hover_text(
                                        "Takes a snapshot called Reviewed, where the next review starts.",
                                    )
                                    .clicked()
                                {
                                    act = Some("mark");
                                }
                            });
                        } else if !self.trusted {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        "Git history is off for restricted projects. Trust this project in Project settings to diff against Git commits.",
                                    )
                                    .size(12.0)
                                    .color(p.muted),
                                )
                                .wrap(),
                            );
                        } else if self.panels.history.git_loading {
                            ui.label(
                                egui::RichText::new("Loading Git commits…")
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        } else if let Some(err) = self.panels.history.git_error.clone() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(err).size(12.0).color(p.error),
                                )
                                .wrap(),
                            );
                            if Button::new("Retry")
                                .size(Size::Sm)
                                .kind(Kind::Ghost)
                                .show(ui, p)
                                .clicked()
                            {
                                reload_git = true;
                            }
                        } else if self.panels.history.git_commits.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new("No Git commits in this project yet.")
                                        .size(12.0)
                                        .color(p.muted),
                                );
                                if Button::new("Refresh")
                                    .size(Size::Sm)
                                    .kind(Kind::Ghost)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    reload_git = true;
                                }
                            });
                        } else {
                            ui.label(
                                egui::RichText::new("Diff against Git commit")
                                    .size(11.5)
                                    .color(p.muted),
                            );
                            let opts: Vec<(String, String)> = self
                                .panels.history
                                .git_commits
                                .iter()
                                .map(|c| (c.hash.clone(), format!("{} · {}", c.hash, c.subject)))
                                .collect();
                            let o: Vec<(&str, &str)> =
                                opts.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                            let sw = ui.available_width();
                            ui.allocate_ui(vec2(sw, 28.0), |ui| {
                                widgets::select(
                                    ui,
                                    p,
                                    "Diff against Git commit",
                                    &mut self.panels.history.git_rev,
                                    &o,
                                )
                            });
                            let selected_commit = self
                                .panels.history
                                .git_commits
                                .iter()
                                .find(|c| c.hash == self.panels.history.git_rev)
                                .cloned();
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if Button::new(if busy == Some("pdf") {
                                    "Making PDF…"
                                } else {
                                    "Diff PDF from here"
                                })
                                .with_icon(icons::FILE_TEXT)
                                .icon_size(13.0)
                                .kind(Kind::Primary)
                                .size(Size::Sm)
                                .enabled(selected_commit.is_some() && busy.is_none() && self.trusted)
                                .show(ui, p)
                                .on_hover_text(
                                    "Compiles a latexdiff PDF comparing this Git commit against your current files.",
                                )
                                .clicked()
                                    && let Some(c) = selected_commit
                                {
                                    diff_git_now = Some((
                                        c.hash.clone(),
                                        format!("{} ({})", c.hash, c.subject),
                                    ));
                                }
                                if Button::icon(icons::REFRESH_CW, "Refresh Git commits")
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .icon_size(13.0)
                                    .enabled(busy.is_none())
                                    .show_icon(ui, p)
                                    .on_hover_text("Reload Git commits")
                                    .clicked()
                                {
                                    reload_git = true;
                                }
                            });
                        }
                    });
            });
        if switched_to_git || reload_git {
            self.load_history_git(backend);
        }
        if let Some((rev, label)) = diff_git_now {
            self.run_latexdiff_git(
                backend,
                settings,
                rev,
                label,
                lemmata_history::DiffMode::Default,
            );
        }
        match act {
            Some("review") => {
                if settings.layout == "editor" {
                    settings.layout = "split".into();
                    settings_changed = true;
                }
                self.start_review(backend, settings);
            }
            Some("pdf") => {
                if let Some(b) = base {
                    let label = format!("{} · {}", b.label, crate::when::medium_secs(b.time));
                    self.run_latexdiff_snapshot(
                        backend,
                        settings,
                        b.id,
                        label,
                        lemmata_history::DiffMode::Default,
                    );
                }
            }
            Some("mark") => self.mark_reviewed(backend, settings),
            _ => {}
        }

        if self.panels.history.source == HistorySource::Git {
            let commits = self.panels.history.git_commits.clone();
            let mut commit_diff: Option<(String, String)> = None;
            egui::ScrollArea::vertical()
                .id_salt("history-git")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Frame::NONE
                        .inner_margin(Margin {
                            left: 10,
                            right: 10,
                            top: 2,
                            bottom: 14,
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 6.0;
                            for c in &commits {
                                let selected = self.panels.history.git_rev == c.hash;
                                egui::Frame::new()
                                    .fill(if selected { p.rail_active } else { p.surface })
                                    .stroke(Stroke::new(
                                        1.0,
                                        if selected {
                                            p.accent.gamma_multiply(0.5)
                                        } else {
                                            p.card_hairline
                                        },
                                    ))
                                    .corner_radius(theme::R_MD)
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.spacing_mut().item_spacing.y = 4.0;
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&c.subject)
                                                    .font(FontId::new(
                                                        12.5,
                                                        theme::font::sans_500(),
                                                    ))
                                                    .color(p.ink),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(&c.subject);
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{} · {} · {}",
                                                c.hash, c.author, c.date
                                            ))
                                            .font(FontId::monospace(11.0))
                                            .color(p.muted),
                                        );
                                        if Button::new("Diff PDF from here")
                                            .with_icon(icons::FILE_TEXT)
                                            .icon_size(12.0)
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .enabled(busy.is_none() && self.trusted)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            self.panels.history.git_rev = c.hash.clone();
                                            commit_diff = Some((
                                                c.hash.clone(),
                                                format!("{} ({})", c.hash, c.subject),
                                            ));
                                        }
                                    });
                            }
                        });
                });
            if let Some((rev, label)) = commit_diff {
                self.run_latexdiff_git(
                    backend,
                    settings,
                    rev,
                    label,
                    lemmata_history::DiffMode::Default,
                );
            }
            return settings_changed;
        }

        if self.panels.history.snapshots.is_empty() {
            egui::Frame::NONE
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.card_hairline))
                        .corner_radius(theme::R_MD)
                        .inner_margin(Margin::symmetric(12, 12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        "No snapshots yet. The first one is taken after your next save.",
                                    )
                                    .size(12.5)
                                    .color(p.muted),
                                )
                                .wrap(),
                            );
                        });
                });
            return settings_changed;
        }

        let snapshots = self.panels.history.snapshots.clone();
        let mut show_diff = None;
        egui::ScrollArea::vertical()
            .id_salt("history")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::NONE
                    .inner_margin(Margin {
                        left: 10,
                        right: 10,
                        top: 2,
                        bottom: 14,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let total_snaps = snapshots.len();
                        for (idx, s) in snapshots.iter().enumerate() {
                            let open = self.panels.history.open.as_deref() == Some(s.id.as_str());
                            let w = ui.available_width();
                            let (r, resp) =
                                ui.allocate_exact_size(vec2(w, 48.0), egui::Sense::click());
                            resp.widget_info(|| {
                                egui::WidgetInfo::selected(egui::Role::Button, true, open, &s.label)
                            });
                            let fill = if open {
                                p.rail_active
                            } else if resp.hovered() {
                                p.surface_3
                            } else {
                                Color32::TRANSPARENT
                            };
                            if fill != Color32::TRANSPARENT {
                                ui.painter()
                                    .rect_filled(r, CornerRadius::same(theme::R_MD), fill);
                            }
                            // Timeline vertical stem & dot.
                            let dot_x = r.left() + 13.0;
                            let dot_y = r.top() + 17.0;
                            if idx > 0 {
                                ui.painter().vline(
                                    dot_x,
                                    r.top()..=(dot_y - 5.0),
                                    Stroke::new(1.0, p.border_strong),
                                );
                            }
                            if idx + 1 < total_snaps {
                                ui.painter().vline(
                                    dot_x,
                                    (dot_y + 5.0)..=r.bottom(),
                                    Stroke::new(1.0, p.border_strong),
                                );
                            }
                            ui.painter().circle_filled(
                                pos2(dot_x, dot_y),
                                3.5,
                                if open || idx == 0 {
                                    p.accent
                                } else {
                                    p.border_strong
                                },
                            );

                            let text_x = r.left() + 26.0;
                            let editing =
                                self.panels.history.editing.as_ref().filter(|e| e.0 == s.id).cloned();
                            if let Some((_, mut text)) = editing {
                                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(
                                    Rect::from_min_size(
                                        pos2(text_x, r.top() + 5.0),
                                        vec2((w - 34.0).max(80.0), 24.0),
                                    ),
                                ));
                                let t = c.add(
                                    egui::TextEdit::singleline(&mut text)
                                        .desired_width((w - 34.0).max(80.0))
                                        .font(FontId::proportional(12.5)),
                                );
                                c.ctx().accesskit_node_builder(t.id, |n| {
                                    n.set_label("Snapshot name")
                                });
                                if !self.panels.history.editing_focused {
                                    t.request_focus();
                                    self.panels.history.editing_focused = true;
                                }
                                if t.lost_focus() {
                                    self.panels.history.editing = None;
                                    self.panels.history.editing_focused = false;
                                    let (id, l) = (s.id.clone(), text.trim().to_owned());
                                    if !l.is_empty()
                                        && !c.input(|i| i.key_pressed(egui::Key::Escape))
                                    {
                                        Self::job(
                                            backend,
                                            move |sh| sh.history_relabel(id, l),
                                            |ws, b, r| match r {
                                                Ok(()) => ws.load_history(b),
                                                Err(e) => ws.panels.history.error = Some(e),
                                            },
                                        );
                                    }
                                } else {
                                    self.panels.history.editing = Some((s.id.clone(), text));
                                }
                            } else {
                                let mut job = egui::text::LayoutJob::simple_singleline(
                                    s.label.clone(),
                                    FontId::new(12.5, theme::font::sans_500()),
                                    p.ink,
                                );
                                job.wrap.max_width = (r.right() - text_x - 8.0).max(40.0);
                                job.wrap.max_rows = 1;
                                job.wrap.overflow_character = Some('…');
                                let g = ui.fonts_mut(|f| f.layout_job(job));
                                ui.painter().galley(pos2(text_x, r.top() + 8.0), g, p.ink);
                            }
                            let n = s.changes.len();
                            ui.painter().text(
                                pos2(text_x, r.top() + 26.0),
                                egui::Align2::LEFT_TOP,
                                format!(
                                    "{} · {n} file{}",
                                    crate::when::medium_secs(s.time),
                                    if n == 1 { "" } else { "s" }
                                ),
                                FontId::proportional(11.5),
                                p.faint,
                            );
                            if resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                self.panels.history.open = if open { None } else { Some(s.id.clone()) };
                                self.panels.history.compare = None;
                                self.panels.history.confirm_all = None;
                            }
                            if !open {
                                continue;
                            }
                            // Expanded snapshot card: actions, compare select, changed files.
                            let mut compare_changed = false;
                            egui::Frame::new()
                                .fill(p.surface)
                                .stroke(Stroke::new(1.0, p.card_hairline))
                                .corner_radius(theme::R_MD)
                                .shadow(p.shadow_card)
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                        if Button::new("Rename")
                                            .with_icon(icons::PENCIL)
                                            .icon_size(13.0)
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            self.panels.history.editing =
                                                Some((s.id.clone(), s.label.clone()));
                                            self.panels.history.editing_focused = false;
                                        }
                                        if self.panels.history.confirm_all.as_deref() == Some(s.id.as_str())
                                        {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(
                                                        "Replace all files? Your current work is saved as a snapshot first.",
                                                    )
                                                    .size(12.0)
                                                    .color(p.ink),
                                                )
                                                .wrap(),
                                            );
                                            if Button::new("Cancel")
                                                .size(Size::Sm)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                self.panels.history.confirm_all = None;
                                            }
                                            if Button::new("Restore")
                                                .kind(Kind::Primary)
                                                .size(Size::Sm)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                self.restore_all(backend, settings, s.id.clone());
                                            }
                                        } else if Button::new("Restore project")
                                            .with_icon(icons::ROTATE_CCW)
                                            .icon_size(13.0)
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            self.panels.history.confirm_all = Some(s.id.clone());
                                        }
                                        if Button::new("Diff PDF from here")
                                            .with_icon(icons::FILE_TEXT)
                                            .icon_size(13.0)
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .enabled(busy.is_none() && self.trusted)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            diff_snap_now = Some((
                                                s.id.clone(),
                                                format!(
                                                    "{} · {}",
                                                    s.label,
                                                    crate::when::medium_secs(s.time)
                                                ),
                                            ));
                                        }
                                    });
                                    ui.label(
                                        egui::RichText::new("Compare with")
                                            .size(11.5)
                                            .color(p.muted),
                                    );
                                    let mut opts: Vec<(String, String)> =
                                        vec![(String::new(), "this snapshot's own changes".into())];
                                    opts.extend(
                                        snapshots.iter().filter(|o| o.id != s.id).map(|o| {
                                            (
                                                o.id.clone(),
                                                format!(
                                                    "{} · {}",
                                                    o.label,
                                                    crate::when::medium_secs(o.time)
                                                ),
                                            )
                                        }),
                                    );
                                    let o: Vec<(&str, &str)> = opts
                                        .iter()
                                        .map(|(a, b)| (a.as_str(), b.as_str()))
                                        .collect();
                                    let mut cur = self.panels.history.compare.clone().unwrap_or_default();
                                    let cw = ui.available_width();
                                    ui.allocate_ui(vec2(cw, 28.0), |ui| {
                                        if widgets::select(ui, p, "Compare with", &mut cur, &o) {
                                            compare_changed = true;
                                        }
                                    });
                                    self.panels.history.compare = (!cur.is_empty()).then_some(cur);
                                    let files = if self.panels.history.compare.is_some() {
                                        self.panels.history.compared.clone()
                                    } else {
                                        s.changes.clone()
                                    };
                                    for ch in files {
                                        let (fr, fresp) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), 24.0),
                                            egui::Sense::click(),
                                        );
                                        if fresp.hovered() {
                                            ui.painter().rect_filled(
                                                fr,
                                                CornerRadius::same(5),
                                                p.rail_active,
                                            );
                                        }
                                        let (letter, color) = match ch.status {
                                            "added" => ("A", p.ok),
                                            "deleted" => ("D", p.error),
                                            _ => ("M", p.warn),
                                        };
                                        ui.painter().text(
                                            fr.min + vec2(6.0, 12.0),
                                            egui::Align2::LEFT_CENTER,
                                            letter,
                                            FontId::new(11.5, theme::font::mono_500()),
                                            color,
                                        );
                                        ui.painter().text(
                                            fr.min + vec2(22.0, 12.0),
                                            egui::Align2::LEFT_CENTER,
                                            &ch.path,
                                            FontId::monospace(11.5),
                                            p.ink,
                                        );
                                        fresp.widget_info(|| {
                                            egui::WidgetInfo::labeled(
                                                egui::Role::Button,
                                                true,
                                                &ch.path,
                                            )
                                        });
                                        if fresp
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            show_diff = Some((s.id.clone(), ch.path.clone()));
                                        }
                                    }
                                });
                            if compare_changed {
                                self.panels.history.compared.clear();
                                if let Some(other) = self.panels.history.compare.clone() {
                                    let a = s.id.clone();
                                    Self::job(
                                        backend,
                                        move |sh| {
                                            sh.history_compare(a.clone(), other.clone())
                                                .map(|c| (a, other, c))
                                        },
                                        |ws, _, r| match r {
                                            Ok((a, b, c))
                                                if ws.panels.history.open.as_deref() == Some(&a)
                                                    && ws.panels.history.compare.as_deref() == Some(&b) =>
                                            {
                                                ws.panels.history.compared = c
                                            }
                                            Ok(_) => {}
                                            Err(e) => ws.panels.history.error = Some(e),
                                        },
                                    );
                                }
                            }
                        }
                        if snapshots.len() >= self.panels.history.limit
                            && Button::new("Show older snapshots")
                                .kind(Kind::Ghost)
                                .size(Size::Sm)
                                .show(ui, p)
                                .clicked()
                        {
                            self.panels.history.limit += PAGE;
                            self.load_history(backend);
                        }
                    });
            });
        if let Some((id, label)) = diff_snap_now {
            self.run_latexdiff_snapshot(
                backend,
                settings,
                id,
                label,
                lemmata_history::DiffMode::Default,
            );
        }
        if let Some((id, path)) = show_diff {
            if settings.layout == "editor" {
                settings.layout = "split".into();
                settings_changed = true;
            }
            let other = self.panels.history.compare.clone();
            let open_now = if other.is_none() {
                self.tabs.editors.get(&path).map(|e| e.doc.text())
            } else {
                None
            };
            let root = self.info.root.clone();
            Self::job(
                backend,
                move |sh| {
                    let then = sh.history_file(id.clone(), path.clone()).ok().flatten();
                    let removes = then.is_none();
                    let then = then.unwrap_or_default();
                    let now = match &other {
                        Some(o) => sh
                            .history_file(o.clone(), path.clone())
                            .ok()
                            .flatten()
                            .unwrap_or_default(),
                        None => open_now
                            .or_else(|| lemmata_env::fs::read_text(root.join(&path)).ok())
                            .unwrap_or_default(),
                    };
                    ((id, path, other, then, now), removes)
                },
                |ws, _, (d, removes)| {
                    ws.build.raw_log_open = false;
                    ws.panels.history.review = None;
                    ws.panels.history.diff = Some(d);
                    ws.panels.history.restore_removes = removes;
                    ws.panels.history.diff_cache = None;
                    ws.panels.history.diff_editor_version = None;
                    ws.panels.history.confirm_restore = false;
                },
            );
        }
        settings_changed
    }

    /// The diff of one file: removed lines red, added green, long unchanged stretches folded.
    fn history_diff(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) {
        let Some((id, path, other)) = self
            .panels
            .history
            .diff
            .as_ref()
            .map(|(id, path, other, _, _)| (id.clone(), path.clone(), other.clone()))
        else {
            return;
        };
        let mut back = false;
        let mut restore = false;
        let r = egui::Frame::new()
            .fill(p.surface)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                if Button::new("Back").with_icon(icons::ARROW_LEFT).icon_size(14.0).kind(Kind::Ghost).size(Size::Sm).show(ui, p).clicked() {
                    back = true;
                }
                let path_max = (ui.available_width() - 160.0).max(80.0);
                ui.add_sized(
                    vec2(path_max, 22.0),
                    egui::Label::new(
                        egui::RichText::new(&path)
                            .font(FontId::monospace(12.0))
                            .color(p.muted),
                    )
                    .truncate(),
                )
                .on_hover_text(&path);
                if self.panels.history.confirm_restore {
                    let ask = if self.panels.history.restore_removes {
                        "This file didn't exist then, so restoring removes it. The current version is kept as a snapshot."
                    } else {
                        "Replace the current file? The current version is kept as a snapshot."
                    };
                    ui.label(egui::RichText::new(ask).size(12.0).color(p.ink));
                    if Button::new("Cancel").size(Size::Sm).show(ui, p).clicked() {
                        self.panels.history.confirm_restore = false;
                    }
                    if Button::new("Restore").kind(Kind::Primary).size(Size::Sm).show(ui, p).clicked() {
                        restore = true;
                    }
                } else if Button::new("Restore this version").size(Size::Sm).show(ui, p).clicked() {
                    self.panels.history.confirm_restore = true;
                }
            });
        });
        ui.painter().hline(
            r.response.rect.x_range(),
            r.response.rect.bottom() - 0.5,
            Stroke::new(1.0, p.border),
        );
        egui::Frame::NONE
            .inner_margin(Margin::symmetric(12, 4))
            .show(ui, |ui| {
                let other_name = if other.is_some() {
                    "the other snapshot"
                } else {
                    "the current version"
                };
                ui.label(
                    egui::RichText::new(format!(
                        "Red lines were in the snapshot, green lines are in {other_name}."
                    ))
                    .size(11.0)
                    .color(p.muted),
                );
            });
        if back {
            self.panels.history.diff = None;
            self.panels.history.diff_cache = None;
            self.panels.history.diff_editor_version = None;
            return;
        }
        if restore {
            let (i, pa) = (id.clone(), path.clone());
            self.after_saving(backend, settings, move |_, b| {
                Self::job(
                    b,
                    move |sh| sh.history_restore(i, pa.clone()).map(|_| pa),
                    |ws, b, r| match r {
                        Ok(path) => {
                            ws.reload(b, &path);
                            ws.panels.history.diff = None;
                            ws.panels.history.diff_cache = None;
                            ws.panels.history.diff_editor_version = None;
                            ws.panels.history.confirm_restore = false;
                            ws.load_history(b);
                        }
                        Err(e) => ws.panels.history.error = Some(e),
                    },
                );
            });
        }
        let rest = ui.available_rect_before_wrap();
        ui.painter().rect_filled(
            rest,
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: theme::R_LG - 1,
                se: theme::R_LG - 1,
            },
            p.code_bg,
        );
        if !hunks::is_text_path(&path) {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("This file isn't text, so there is no diff to show.")
                    .size(12.0)
                    .color(p.muted),
            );
            return;
        }
        // Keep the diff live against open-editor edits when comparing to the current version.
        if other.is_none()
            && let Some(ed) = self.tabs.editors.get(&path)
            && self.panels.history.diff_editor_version != Some(ed.doc.version)
        {
            if let Some((_, _, _, _, now)) = &mut self.panels.history.diff {
                *now = ed.doc.text();
            }
            self.panels.history.diff_editor_version = Some(ed.doc.version);
        }
        let rows = self.panels.history.diff_rows_cached();
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rest));
        egui::ScrollArea::vertical()
            .id_salt("history-diff")
            .auto_shrink([false, false])
            .show(&mut c, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let font = FontId::monospace(12.5);
                for (n, text, kind) in rows {
                    let w = ui.available_width();
                    let g = ui.painter().layout(
                        text.clone(),
                        font.clone(),
                        p.ink,
                        (w - 56.0).max(40.0),
                    );
                    let h = g.size().y.max(18.0) + 2.0;
                    let (r, _) = ui.allocate_exact_size(vec2(w, h), egui::Sense::hover());
                    let fill = match kind {
                        1 => Color32::from_rgba_unmultiplied(0xee, 0x44, 0x33, 40),
                        2 => Color32::from_rgba_unmultiplied(0x22, 0xbb, 0x22, 34),
                        3 => p.surface_3,
                        _ => Color32::TRANSPARENT,
                    };
                    ui.painter().rect_filled(r, 0, fill);
                    if let Some(n) = n {
                        ui.painter().text(
                            r.min + vec2(36.0, 1.0),
                            egui::Align2::RIGHT_TOP,
                            n.to_string(),
                            font.clone(),
                            p.faint,
                        );
                    }
                    if *kind == 1 || *kind == 2 {
                        ui.painter().text(
                            r.min + vec2(44.0, 1.0),
                            egui::Align2::CENTER_TOP,
                            if *kind == 1 { "−" } else { "+" },
                            FontId::new(12.5, theme::font::mono_500()),
                            if *kind == 1 { p.error } else { p.ok },
                        );
                    }
                    if *kind == 3 {
                        ui.painter().text(
                            r.center(),
                            egui::Align2::CENTER_CENTER,
                            format!("⋯ {text}"),
                            FontId::proportional(12.0),
                            p.muted,
                        );
                    } else {
                        ui.painter().galley(r.min + vec2(54.0, 1.0), g, p.ink);
                    }
                }
            });
    }

    fn start_review(&mut self, backend: &Backend, settings: &crate::store::Settings) {
        let Some(base) = self.base_snapshot() else {
            return;
        };
        self.panels.history.error = None;
        self.panels.history.busy = Some("review");
        let snapshots = self.panels.history.snapshots.clone();
        let texts: Vec<(String, String)> = self
            .tabs
            .editors
            .iter()
            .map(|(p, e)| (p.as_str().to_owned(), e.doc.text()))
            .collect();
        let root = self.info.root.clone();
        self.after_saving(backend, settings, move |_, b| {
            Self::job(
                b,
                move |sh| {
                    // The work since the last snapshot counts too.
                    let _ = sh.history_snapshot("Before review".into());
                    // The window the user sees, plus the snapshot just taken and a timer one.
                    let list = sh.history_list(snapshots.len() + 2)?;
                    let idx = list.iter().position(|s| s.id == base.id).ok_or(
                        "That snapshot is no longer in the list. Reload History and try again.",
                    )?;
                    let mut paths: Vec<String> = list[..idx]
                        .iter()
                        .flat_map(|s| s.changes.iter().map(|c| c.path.clone()))
                        .filter(|p| hunks::is_text_path(p))
                        // Snapshot metadata is project-supplied: never join it past the root.
                        .filter(|p| lemmata_env::fs::inside_rel(p).is_some())
                        .collect();
                    paths.sort();
                    paths.dedup();
                    let mut files = Vec::new();
                    for path in paths {
                        let old = sh
                            .history_file(base.id.clone(), path.clone())?
                            .unwrap_or_default();
                        let now = texts
                            .iter()
                            .find(|t| t.0 == path)
                            .map(|t| t.1.clone())
                            .or_else(|| lemmata_env::fs::read_text(root.join(&path)).ok())
                            .unwrap_or_default();
                        let h = hunks::compute(&old, &now);
                        if !h.is_empty() {
                            files.push(ReviewFile {
                                path,
                                old,
                                hunks: h,
                            });
                        }
                    }
                    Ok::<_, String>((base, list, files))
                },
                |ws, _, r| {
                    ws.panels.history.busy = None;
                    match r {
                        Ok((base, list, files)) => {
                            ws.build.raw_log_open = false;
                            ws.panels.history.diff = None;
                            ws.panels.history.snapshots = list;
                            ws.panels.history.accepted.clear();
                            ws.panels.history.review = Some((base, files));
                        }
                        Err(e) => ws.panels.history.error = Some(e),
                    }
                },
            );
        });
    }
    fn load_history_git(&mut self, backend: &Backend) {
        if !self.trusted {
            self.panels.history.git_commits.clear();
            self.panels.history.git_loading = false;
            self.panels.history.git_error = None;
            return;
        }
        self.panels.history.git_loading = true;
        self.panels.history.git_error = None;
        Self::job_async(
            backend,
            |s| async move { s.git_log().await },
            |ws, _, r| {
                ws.panels.history.git_loading = false;
                match r {
                    Ok(commits) => {
                        if ws.panels.history.git_rev.is_empty()
                            || !commits.iter().any(|c| c.hash == ws.panels.history.git_rev)
                        {
                            ws.panels.history.git_rev =
                                commits.first().map(|c| c.hash.clone()).unwrap_or_default();
                        }
                        ws.panels.history.git_commits = commits;
                    }
                    Err(e) => {
                        ws.panels.history.git_commits.clear();
                        ws.panels.history.git_error = Some(e);
                    }
                }
            },
        );
    }

    fn run_latexdiff_snapshot(
        &mut self,
        backend: &Backend,
        settings: &crate::store::Settings,
        id: String,
        label: String,
        mode: lemmata_history::DiffMode,
    ) {
        self.after_saving(backend, settings, move |ws, b| {
            ws.run_latexdiff_snapshot_now(b, id, label, mode);
        });
    }

    fn run_latexdiff_snapshot_now(
        &mut self,
        backend: &Backend,
        id: String,
        label: String,
        mode: lemmata_history::DiffMode,
    ) {
        self.panels.history.error = None;
        self.panels.history.diff_error = None;
        self.panels.history.busy = Some("pdf");
        let id_job = id.clone();
        Self::job(
            backend,
            move |sh| sh.latexdiff_snapshot(id_job, mode),
            move |ws, b, r| {
                ws.panels.history.busy = None;
                match r {
                    Ok(res) => {
                        ws.panels.history.diff_error = None;
                        ws.panels.history.pdf = Some((id, res.pdf_rel.clone()));
                        ws.open_diff_viewer(
                            b,
                            &res.pdf_rel,
                            super::viewer::DiffBanner {
                                label,
                                diff_tex: res.tex_rel,
                            },
                        );
                        if !res.lfs_warnings.is_empty() {
                            ws.notice(
                                format!(
                                    "Git LFS pointer files were skipped in the diff ({}): {}",
                                    res.lfs_warnings.len(),
                                    res.lfs_warnings.join(", ")
                                ),
                                Tone::Info,
                            );
                        }
                    }
                    Err(e) => {
                        ws.panels.history.diff_error = Some(DiffFailure {
                            message: e.clone(),
                            git_rev: None,
                            snapshot_id: Some(id.clone()),
                            label: label.clone(),
                        });
                        if ws.panels.side_panel != super::panels::SidePanel::History {
                            ws.push_notice(
                                super::Notice::new(format!("Diff PDF failed: {e}"), Tone::Error)
                                    .action(super::NoticeAction::RetryDiff {
                                        git_rev: None,
                                        snapshot_id: Some(id.clone()),
                                        label: label.clone(),
                                        mode: lemmata_history::DiffMode::SafeMath,
                                    })
                                    .also(super::NoticeAction::RetryDiff {
                                        git_rev: None,
                                        snapshot_id: Some(id),
                                        label,
                                        mode: lemmata_history::DiffMode::NoFlatten,
                                    }),
                            );
                        }
                    }
                }
            },
        );
    }

    /// Runs `latexdiff` against Git revision `rev` and opens the resulting diff PDF tab (`OV-3`).
    pub(super) fn run_latexdiff_git(
        &mut self,
        backend: &Backend,
        settings: &crate::store::Settings,
        rev: String,
        label: String,
        mode: lemmata_history::DiffMode,
    ) {
        let from_git_panel = self.panels.side_panel == super::panels::SidePanel::Git;
        self.panels.history.error = None;
        self.panels.history.diff_error = None;
        self.panels.history.busy = Some("pdf");
        self.after_saving(backend, settings, move |_ws, b| {
            let rev_job = rev.clone();
            Self::job(
                b,
                move |sh| sh.latexdiff_git(rev_job, mode),
                move |ws, b, r| {
                    ws.panels.history.busy = None;
                    match r {
                        Ok(res) => {
                            ws.panels.history.diff_error = None;
                            ws.open_diff_viewer(
                                b,
                                &res.pdf_rel,
                                super::viewer::DiffBanner {
                                    label,
                                    diff_tex: res.tex_rel,
                                },
                            );
                            if !res.lfs_warnings.is_empty() {
                                ws.notice(
                                    format!(
                                        "Git LFS pointer files were skipped in the diff ({}): {}",
                                        res.lfs_warnings.len(),
                                        res.lfs_warnings.join(", ")
                                    ),
                                    Tone::Info,
                                );
                            }
                        }
                        Err(e) => {
                            ws.panels.history.diff_error = Some(DiffFailure {
                                message: e.clone(),
                                git_rev: Some(rev.clone()),
                                snapshot_id: None,
                                label: label.clone(),
                            });
                            if from_git_panel
                                || ws.panels.side_panel != super::panels::SidePanel::History
                            {
                                ws.push_notice(
                                    super::Notice::new(
                                        format!("Diff PDF failed: {e}"),
                                        Tone::Error,
                                    )
                                    .action(super::NoticeAction::RetryDiff {
                                        git_rev: Some(rev.clone()),
                                        snapshot_id: None,
                                        label: label.clone(),
                                        mode: lemmata_history::DiffMode::SafeMath,
                                    })
                                    .also(
                                        super::NoticeAction::RetryDiff {
                                            git_rev: Some(rev),
                                            snapshot_id: None,
                                            label,
                                            mode: lemmata_history::DiffMode::NoFlatten,
                                        },
                                    ),
                                );
                            }
                        }
                    }
                },
            );
        });
    }

    /// Retries a failed `latexdiff` run using a fallback `DiffMode` (`SafeMath` / `NoFlatten`, `OV-3`).
    pub(super) fn retry_latexdiff(
        &mut self,
        backend: &Backend,
        settings: &crate::store::Settings,
        git_rev: Option<String>,
        snapshot_id: Option<String>,
        label: String,
        mode: lemmata_history::DiffMode,
    ) {
        if let Some(rev) = git_rev {
            self.run_latexdiff_git(backend, settings, rev, label, mode);
        } else if let Some(id) = snapshot_id {
            self.run_latexdiff_snapshot(backend, settings, id, label, mode);
        }
    }

    fn mark_reviewed(&mut self, backend: &Backend, settings: &crate::store::Settings) {
        self.panels.history.error = None;
        self.panels.history.busy = Some("mark");
        let latest = self.panels.history.snapshots.first().cloned();
        self.after_saving(backend, settings, move |_, b| {
            Self::job(
                b,
                move |sh| {
                    if sh.history_snapshot(REVIEWED.into())?.is_none()
                        && let Some(l) = latest
                        && !l.label.starts_with(REVIEWED)
                    {
                        // Nothing changed since the newest snapshot: it is the reviewed state.
                        let label = if l.label == "Snapshot" || l.label == "Automatic snapshot" {
                            REVIEWED.to_owned()
                        } else {
                            format!("{REVIEWED}: {}", l.label)
                        };
                        sh.history_relabel(l.id, label)?;
                    }
                    Ok::<_, String>(())
                },
                |ws, b, r| {
                    ws.panels.history.busy = None;
                    ws.panels.history.since.clear();
                    ws.panels.history.review = None;
                    if let Err(e) = r {
                        ws.panels.history.error = Some(e);
                    }
                    ws.load_history(b);
                },
            );
        });
    }

    fn restore_all(&mut self, backend: &Backend, settings: &crate::store::Settings, id: String) {
        self.after_saving(backend, settings, move |_, backend| {
            Self::restore_all_now(backend, id)
        });
    }

    fn restore_all_now(backend: &Backend, id: String) {
        Self::job(
            backend,
            move |sh| sh.history_restore_all(id),
            |ws, b, r| match r {
                Ok(_) => {
                    ws.panels.history.confirm_all = None;
                    let open: Vec<String> = ws
                        .tabs
                        .editors
                        .keys()
                        .chain(ws.tabs.viewers.keys())
                        .map(|p| p.as_str().to_owned())
                        .collect();
                    for p in open {
                        ws.reload(b, &p);
                    }
                    ws.spawn(b, |shell| Msg::Info(shell.project_info_cmd()));
                    ws.load_history(b);
                    ws.build_soon(false, false);
                }
                Err(e) => ws.panels.history.error = Some(e),
            },
        );
    }

    /// The hunks to accept or reject.
    fn history_review(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &crate::store::Settings,
    ) {
        let Some((base, files)) = self.panels.history.review.take() else {
            return;
        };
        let accepted = self.panels.history.accepted.clone();
        let pending = |f: &ReviewFile| -> Vec<hunks::Hunk> {
            f.hunks
                .iter()
                .filter(|h| !accepted.contains(&format!("{}\0{}", f.path, h.key)))
                .cloned()
                .collect()
        };
        let shown: Vec<usize> = (0..files.len())
            .filter(|&i| !pending(&files[i]).is_empty())
            .collect();
        let busy = self.panels.history.busy;
        let mut back = false;
        let mut accept: Vec<(String, Vec<hunks::Hunk>)> = Vec::new();
        let mut reject: Vec<(String, Vec<hunks::Hunk>)> = Vec::new();
        let mut mark = false;
        let r = egui::Frame::NONE
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Row 1: where you are. Row 2: what you can do.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if Button::new("Back")
                        .with_icon(icons::ARROW_LEFT)
                        .icon_size(14.0)
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        back = true;
                    }
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!(
                                "Changes since {} · {}",
                                base.label,
                                crate::when::medium_secs(base.time)
                            ))
                            .font(FontId::new(13.0, theme::font::sans_600()))
                            .color(p.ink),
                        )
                        .truncate(),
                    );
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if Button::new("Accept all")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .enabled(!shown.is_empty())
                        .show(ui, p)
                        .clicked()
                    {
                        accept.extend(
                            shown
                                .iter()
                                .map(|&i| (files[i].path.clone(), files[i].hunks.clone())),
                        );
                    }
                    if Button::new("Reject all")
                        .kind(Kind::Ghost)
                        .ink(p.error)
                        .size(Size::Sm)
                        .enabled(!shown.is_empty() && busy.is_none())
                        .show(ui, p)
                        .clicked()
                    {
                        reject.extend(
                            shown
                                .iter()
                                .map(|&i| (files[i].path.clone(), pending(&files[i]))),
                        );
                    }
                    if Button::new("Mark as reviewed")
                        .with_icon(icons::CHECK)
                        .icon_size(13.0)
                        .size(Size::Sm)
                        .enabled(busy.is_none())
                        .show(ui, p)
                        .clicked()
                    {
                        mark = true;
                    }
                });
            });
        ui.painter().hline(
            r.response.rect.x_range(),
            r.response.rect.bottom() - 0.5,
            Stroke::new(1.0, p.border),
        );
        egui::Frame::NONE.inner_margin(Margin::symmetric(12, 4)).show(ui, |ui| {
            ui.label(egui::RichText::new("Accept keeps the new text. Reject brings back the old text. Ctrl+Z in the file undoes either.").size(12.0).color(p.muted));
        });
        egui::ScrollArea::vertical()
            .id_salt("history-review")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if shown.is_empty() {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(14, 12))
                        .show(ui, |ui| {
                            let t = if files.is_empty() {
                                "Nothing changed since then."
                            } else {
                                "You have been through every change."
                            };
                            ui.label(egui::RichText::new(t).color(p.muted));
                        });
                }
                for &i in &shown {
                    let f = &files[i];
                    let pend = pending(f);
                    egui::Frame::new()
                        .fill(p.surface)
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(&f.path)
                                        .font(FontId::new(12.0, theme::font::mono_500()))
                                        .color(p.ink),
                                );
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} change{}",
                                        pend.len(),
                                        if pend.len() == 1 { "" } else { "s" }
                                    ))
                                    .size(11.0)
                                    .color(p.muted),
                                );
                                // With one file the header's Accept all / Reject all are the same.
                                if shown.len() > 1 {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if Button::new("Reject file")
                                                .kind(Kind::Ghost)
                                                .size(Size::Sm)
                                                .enabled(busy.is_none())
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                reject.push((f.path.clone(), pend.clone()));
                                            }
                                            if Button::new("Accept file")
                                                .kind(Kind::Ghost)
                                                .size(Size::Sm)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                accept.push((f.path.clone(), f.hunks.clone()));
                                            }
                                        },
                                    );
                                }
                            });
                        });
                    for h in &pend {
                        egui::Frame::NONE
                            .inner_margin(Margin {
                                left: 12,
                                right: 12,
                                top: 4,
                                bottom: 8,
                            })
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("line {}", h.line))
                                            .size(11.0)
                                            .color(p.muted),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if Button::new("Reject")
                                                .kind(Kind::Ghost)
                                                .ink(p.error)
                                                .size(Size::Sm)
                                                .enabled(busy.is_none())
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                reject.push((f.path.clone(), vec![h.clone()]));
                                            }
                                            if Button::new("Accept")
                                                .kind(Kind::Default)
                                                .size(Size::Sm)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                accept.push((f.path.clone(), vec![h.clone()]));
                                            }
                                        },
                                    );
                                });
                                let (pre, suf) = changed_span(&h.old_text, &h.new_text);
                                for (text, color, mark) in
                                    [(&h.old_text, p.error, "−"), (&h.new_text, p.ok, "+")]
                                {
                                    if text.is_empty() {
                                        continue;
                                    }
                                    let lines: Vec<&str> =
                                        text.trim_end_matches('\n').split('\n').collect();
                                    let shown_text = if lines.len() > 14 {
                                        format!(
                                            "{}\n… {} more lines",
                                            lines[..14].join("\n"),
                                            lines.len() - 14
                                        )
                                    } else {
                                        lines.join("\n")
                                    };
                                    egui::Frame::new()
                                        .fill(Palette::mix(color, 14.0))
                                        .corner_radius(3)
                                        .inner_margin(Margin::symmetric(8, 3))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            // −/+ so the diff doesn't rely on colour; the changed words get a stronger tint.
                                            let font = FontId::monospace(12.0);
                                            let fmt = |bg| egui::TextFormat {
                                                font_id: font.clone(),
                                                color: p.ink,
                                                background: bg,
                                                ..Default::default()
                                            };
                                            let mut job = egui::text::LayoutJob::default();
                                            job.append(
                                                &format!("{mark} "),
                                                0.0,
                                                egui::TextFormat {
                                                    color,
                                                    ..fmt(egui::Color32::TRANSPARENT)
                                                },
                                            );
                                            let end = text.len().saturating_sub(suf);
                                            if shown_text.len() == text.trim_end_matches('\n').len()
                                                && pre <= end
                                                && end <= shown_text.len()
                                            {
                                                job.append(
                                                    &shown_text[..pre],
                                                    0.0,
                                                    fmt(egui::Color32::TRANSPARENT),
                                                );
                                                job.append(
                                                    &shown_text[pre..end],
                                                    0.0,
                                                    fmt(Palette::mix(color, 30.0)),
                                                );
                                                job.append(
                                                    &shown_text[end..],
                                                    0.0,
                                                    fmt(egui::Color32::TRANSPARENT),
                                                );
                                            } else {
                                                job.append(
                                                    &shown_text,
                                                    0.0,
                                                    fmt(egui::Color32::TRANSPARENT),
                                                );
                                            }
                                            job.wrap.max_width = ui.available_width();
                                            ui.label(job);
                                        });
                                    ui.add_space(2.0);
                                }
                            });
                    }
                    ui.painter().hline(
                        ui.max_rect().x_range(),
                        ui.cursor().top(),
                        Stroke::new(1.0, p.border),
                    );
                }
            });
        for (path, hs) in accept {
            for h in hs {
                self.panels
                    .history
                    .accepted
                    .insert(format!("{path}\0{}", h.key));
            }
        }
        if back {
            return;
        }
        self.panels.history.review = Some((base, files));
        for (path, hs) in reject {
            self.reject_review_hunks(backend, settings, &path, &hs);
        }
        if mark {
            self.mark_reviewed(backend, settings);
        }
    }

    /// Rejects `hs` in `path`: through the open editor (undoable) or serialized off-thread for
    /// unopened files so rapid clicks never read stale disk text or clobber each other (`BUG-079`).
    fn reject_review_hunks(
        &mut self,
        backend: &Backend,
        settings: &crate::store::Settings,
        path: &str,
        hs: &[hunks::Hunk],
    ) {
        let Some(old) = self
            .panels
            .history
            .review
            .as_ref()
            .and_then(|(_, files)| files.iter().find(|f| f.path == path))
            .map(|f| f.old.clone())
        else {
            return;
        };
        let keys: HashSet<String> = hs.iter().map(|h| h.key.clone()).collect();
        if keys.is_empty() {
            return;
        }
        if self.tabs.editors.contains_key(path) {
            self.reject_in_open_editor(backend, settings, path, &old, &keys);
            return;
        }
        self.panels
            .history
            .unopened_ops
            .push_back(UnopenedOp::Reject {
                path: path.to_owned(),
                old,
                keys,
                auto_compile: settings.auto_compile,
                autosave_ms: settings.autosave_ms,
            });
        self.pump_unopened_ops(backend);
    }

    fn reject_in_open_editor(
        &mut self,
        backend: &Backend,
        settings: &crate::store::Settings,
        path: &str,
        old: &str,
        keys: &HashSet<String>,
    ) {
        let Some(now) = self.tabs.editors.get(path).map(|e| e.doc.text()) else {
            return;
        };
        let fresh: Vec<hunks::Hunk> = hunks::compute(old, &now)
            .into_iter()
            .filter(|h| keys.contains(&h.key))
            .collect();
        if fresh.is_empty() {
            return;
        }
        match hunks::try_reject(&now, &fresh) {
            Ok(after) => {
                self.apply_text(backend, settings, path, &after);
                if let Some((_, files)) = &mut self.panels.history.review
                    && let Some(f) = files.iter_mut().find(|f| f.path == path)
                {
                    f.hunks = hunks::compute(&f.old, &after);
                }
            }
            Err(e) => self.notice(
                format!("Could not reject change in {path}: {e}"),
                Tone::Error,
            ),
        }
    }

    fn pump_unopened_ops(&mut self, backend: &Backend) {
        while !self.panels.history.unopened_in_flight {
            let Some(op) = self.panels.history.unopened_ops.pop_front() else {
                if self.panels.history.busy == Some("reject") {
                    self.panels.history.busy = None;
                }
                return;
            };
            match op {
                UnopenedOp::Reject {
                    path,
                    old,
                    keys,
                    auto_compile,
                    autosave_ms,
                } => {
                    if self.tabs.editors.contains_key(&path) {
                        let s = crate::store::Settings {
                            auto_compile,
                            autosave_ms,
                            ..crate::store::Settings::default()
                        };
                        self.reject_in_open_editor(backend, &s, &path, &old, &keys);
                        continue;
                    }
                    self.panels.history.unopened_in_flight = true;
                    self.panels.history.busy = Some("reject");
                    let root = self.info.root.clone();
                    Self::job(
                        backend,
                        move |shell| {
                            let now = shell.read_text(path.clone())?;
                            let fresh: Vec<hunks::Hunk> = hunks::compute(&old, &now)
                                .into_iter()
                                .filter(|h| keys.contains(&h.key))
                                .collect();
                            if fresh.is_empty() {
                                return Ok((path, now, false));
                            }
                            let after = hunks::try_reject(&now, &fresh).map_err(str::to_owned)?;
                            let expected = lemmata_shell::files::content_hash(now.as_bytes());
                            shell.write_text(&root, path.clone(), after.clone(), Some(expected))?;
                            Ok::<_, String>((path, after, true))
                        },
                        move |ws, b, r| {
                            ws.panels.history.unopened_in_flight = false;
                            match r {
                                Ok((path, after, wrote)) => {
                                    if let Some((_, files)) = &mut ws.panels.history.review
                                        && let Some(f) = files.iter_mut().find(|f| f.path == path)
                                    {
                                        f.hunks = hunks::compute(&f.old, &after);
                                    }
                                    if wrote {
                                        ws.refresh_analysis(b);
                                        ws.refresh_git_status(b);
                                        if auto_compile {
                                            ws.build_soon(false, false);
                                        }
                                    }
                                }
                                Err(e) => ws.notice(e, Tone::Error),
                            }
                            ws.pump_unopened_ops(b);
                        },
                    );
                }
                UnopenedOp::Write {
                    path,
                    text,
                    auto_compile,
                    autosave_ms,
                } => {
                    if self.tabs.editors.contains_key(&path) {
                        let s = crate::store::Settings {
                            auto_compile,
                            autosave_ms,
                            ..crate::store::Settings::default()
                        };
                        self.apply_text(backend, &s, &path, &text);
                        continue;
                    }
                    self.panels.history.unopened_in_flight = true;
                    self.panels.history.busy = Some("reject");
                    let root = self.info.root.clone();
                    Self::job(
                        backend,
                        move |shell| shell.write_text(&root, path, text, None),
                        move |ws, b, r| {
                            ws.panels.history.unopened_in_flight = false;
                            match r {
                                Ok(()) => {
                                    ws.refresh_analysis(b);
                                    ws.refresh_git_status(b);
                                    if auto_compile {
                                        ws.build_soon(false, false);
                                    }
                                }
                                Err(e) => ws.notice(e, Tone::Error),
                            }
                            ws.pump_unopened_ops(b);
                        },
                    );
                }
            }
        }
    }

    /// Puts text into a file through its editor (one undo step) and saves it.
    pub fn apply_text(
        &mut self,
        backend: &Backend,
        settings: &crate::store::Settings,
        path: &str,
        text: &str,
    ) {
        match self.tabs.editors.get_mut(path) {
            Some(ed) => {
                ed.doc.replace_all(text);
                ed.doc.break_group();
                ed.mark_reported();
                self.saves.buffers.edit(path, Instant::now(), 0);
                self.write(backend, path, settings);
            }
            None => {
                self.panels
                    .history
                    .unopened_ops
                    .push_back(UnopenedOp::Write {
                        path: path.to_owned(),
                        text: text.to_owned(),
                        auto_compile: settings.auto_compile,
                        autosave_ms: settings.autosave_ms,
                    });
                self.pump_unopened_ops(backend);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_rows_are_cached_until_the_diff_identity_changes() {
        let mut history = History {
            diff: Some((
                "a".into(),
                "main.tex".into(),
                None,
                "old\n".into(),
                "old\nnew\n".into(),
            )),
            ..Default::default()
        };
        assert_eq!(history.diff_rows_cached().len(), 2);
        assert_eq!(history.diff_rows_cached().len(), 2);
        assert_eq!(history.diff_computes, 1);
        history.diff.as_mut().unwrap().0 = "b".into();
        assert_eq!(history.diff_rows_cached().len(), 2);
        assert_eq!(history.diff_computes, 2);

        // BUG-079: mutating `now` or `then` with the same (id, path, other) must invalidate the cache.
        history.diff.as_mut().unwrap().4 = "old\nNEW\n".into();
        let rows = history.diff_rows_cached().clone();
        assert_eq!(history.diff_computes, 3);
        assert!(
            rows.iter()
                .any(|(_, line, kind)| line == "NEW" && *kind == 2)
        );

        history.diff.as_mut().unwrap().3 = "OLD\n".into();
        let rows = history.diff_rows_cached().clone();
        assert_eq!(history.diff_computes, 4);
        assert!(
            rows.iter()
                .any(|(_, line, kind)| line == "OLD" && *kind == 1)
        );
    }

    #[test]
    fn rapid_unopened_hunk_rejects_serialize_without_losing_either_change() {
        // BUG-079: two back-to-back hunk rejections on an unopened file must serialize so the
        // second reads the disk text written by the first instead of clobbering it.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        let old = "one\ntwo\nthree\nfour\nfive\n";
        let now = "ONE\ntwo\nthree\nfour\nFIVE\n";
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("chap.tex"), now).unwrap();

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
        let settings = crate::store::Settings::default();
        assert!(!ws.tabs.editors.contains_key("chap.tex"));

        let hs = hunks::compute(old, now);
        assert_eq!(hs.len(), 2);
        let snap = Snapshot {
            id: "abc1234".into(),
            label: "Before".into(),
            time: 0,
            changes: Vec::new(),
        };
        ws.panels.history.review = Some((
            snap,
            vec![ReviewFile {
                path: "chap.tex".into(),
                old: old.into(),
                hunks: hs.clone(),
            }],
        ));

        // Fire both rejections synchronously before draining any backend message.
        ws.reject_review_hunks(&backend, &settings, "chap.tex", &hs[..1]);
        ws.reject_review_hunks(&backend, &settings, "chap.tex", &hs[1..]);
        assert_eq!(ws.panels.history.busy, Some("reject"));
        assert!(ws.panels.history.unopened_in_flight);
        assert_eq!(ws.panels.history.unopened_ops.len(), 1);

        let deadline = Instant::now() + Duration::from_secs(5);
        while ws.panels.history.unopened_in_flight || !ws.panels.history.unopened_ops.is_empty() {
            assert!(
                Instant::now() < deadline,
                "timed out draining unopened rejects"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(ws.panels.history.busy, None);
        assert_eq!(std::fs::read_to_string(proj.join("chap.tex")).unwrap(), old);
        assert!(
            ws.panels.history.review.as_ref().unwrap().1[0]
                .hunks
                .is_empty(),
            "both hunks should be cleared from the review model"
        );
    }

    #[test]
    fn ensure_history_does_not_create_shadow_store_in_untrusted_git_repo() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("cloned-repo");
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();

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
            .open_project(project, proj.to_string_lossy().into_owned(), false)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, false);
        let settings = crate::store::Settings::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ws.panels.history.ready || ws.panels.history.status.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for ensure_history"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !ws.panels.history.on,
            "history must stay off for an untrusted git repo"
        );
        assert!(
            matches!(
                ws.panels.history.status,
                Some(HistoryStatus::UntrustedRepo) | Some(HistoryStatus::NoGit { .. })
            ),
            "unexpected status: {:?}",
            ws.panels.history.status
        );
        assert!(
            !proj.join(lemmata_history::STORE).exists(),
            "BUG-093: desktop ensure_history must never create .lemmata/history inside an untrusted git repo"
        );
    }

    #[test]
    fn reload_on_deleted_dirty_editor_marks_conflict_instead_of_dropping_tab() {
        // BUG-077: `reload` on a file removed from disk must keep a dirty editor open as a
        // deleted-file conflict rather than silently calling `drop_tab`, while still dropping
        // clean editors.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("dirty.tex"), "disk").unwrap();
        std::fs::write(proj.join("clean.tex"), "disk").unwrap();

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

        let mut dirty_ed = crate::workspace::Editor::new("unsaved edits", true);
        dirty_ed.path = "dirty.tex".into();
        ws.saves.buffers.loaded("dirty.tex", "disk");
        ws.saves.buffers.edit("dirty.tex", Instant::now(), 1000);
        ws.tabs.editors.insert("dirty.tex".into(), dirty_ed);
        ws.tabs.list.push("dirty.tex".into());
        ws.saves.reloading.insert("dirty.tex".into());
        ws.conflict_deferred.insert("dirty.tex".into());

        let mut clean_ed = crate::workspace::Editor::new("disk", true);
        clean_ed.path = "clean.tex".into();
        ws.saves.buffers.loaded("clean.tex", "disk");
        ws.tabs.editors.insert("clean.tex".into(), clean_ed);
        ws.tabs.list.push("clean.tex".into());

        std::fs::remove_file(proj.join("dirty.tex")).unwrap();
        std::fs::remove_file(proj.join("clean.tex")).unwrap();

        ws.reload(&backend, "dirty.tex");
        ws.reload(&backend, "clean.tex");
        let settings = crate::store::Settings::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ws.deleted_conflicts.contains("dirty.tex")
            || ws.tabs.editors.contains_key("clean.tex")
        {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for off-thread reload"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(ws.tabs.editors.contains_key("dirty.tex"));
        assert!(ws.tabs.list.iter().any(|t| t == "dirty.tex"));
        assert_eq!(ws.tabs.editors["dirty.tex"].doc.text(), "unsaved edits");
        assert!(ws.deleted_conflicts.contains("dirty.tex"));
        assert!(ws.saves.buffers.conflicts.iter().any(|p| p == "dirty.tex"));
        assert!(!ws.saves.reloading.contains("dirty.tex"));
        assert!(!ws.conflict_deferred.contains("dirty.tex"));

        assert!(!ws.tabs.editors.contains_key("clean.tex"));
        assert!(!ws.tabs.list.iter().any(|t| t == "clean.tex"));
        assert!(!ws.deleted_conflicts.contains("clean.tex"));
    }

    #[test]
    fn unopened_write_routes_through_editor_when_opened_before_dequeue() {
        // BUG-079: if a file is opened into `ws.tabs.editors` while an `UnopenedOp::Write` is waiting
        // in the queue, dequeueing must route through `apply_text` on the open editor instead of
        // overwriting disk behind the editor's back with `expected = None`.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("chap.tex"), "original").unwrap();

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
        let settings = crate::store::Settings::default();

        // Simulate an earlier unopened op in flight so `apply_text` queues `UnopenedOp::Write`.
        ws.panels.history.unopened_in_flight = true;
        ws.apply_text(&backend, &settings, "chap.tex", "restored");
        assert_eq!(ws.panels.history.unopened_ops.len(), 1);

        // User opens `chap.tex` before the queued write dequeues.
        let mut ed = crate::workspace::Editor::new("original", true);
        ed.path = "chap.tex".into();
        ws.saves.buffers.loaded("chap.tex", "original");
        ws.tabs.editors.insert("chap.tex".into(), ed);

        // Previous op finishes and pumps the queue.
        ws.panels.history.unopened_in_flight = false;
        ws.pump_unopened_ops(&backend);

        assert!(!ws.panels.history.unopened_in_flight);
        assert!(ws.panels.history.unopened_ops.is_empty());
        assert_eq!(ws.tabs.editors["chap.tex"].doc.text(), "restored");
        assert!(ws.tabs.editors.get_mut("chap.tex").unwrap().doc.undo());
        assert_eq!(ws.tabs.editors["chap.tex"].doc.text(), "original");
    }

    #[test]
    fn ov3_history_source_toggle_and_diff_error_retry_controls() {
        use egui_kittest::kittest::Queryable;
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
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
        ws.panels.history.ready = true;
        ws.panels.history.on = true;
        ws.panels.history.status = Some(HistoryStatus::On);
        ws.panels.history.snapshots = vec![Snapshot {
            id: "snap1".into(),
            label: "Initial draft".into(),
            time: 1_700_000_000,
            changes: vec![],
        }];
        ws.panels.history.git_commits = vec![lemmata_git::Commit {
            hash: "deadbee".into(),
            subject: "Add intro".into(),
            author: "Ada".into(),
            date: "1 day ago".into(),
        }];
        ws.panels.history.diff_error = Some(DiffFailure {
            message: "latexdiff failed on complex math".into(),
            git_rev: Some("deadbee".into()),
            snapshot_id: None,
            label: "deadbee — Add intro".into(),
        });

        let p = theme::LIGHT;
        let mut h =
            crate::testing::cpu_harness_state(
                [340.0, 680.0],
                p,
                move |ui,
                      (ws, backend, settings): &mut (
                    Workspace,
                    Backend,
                    crate::store::Settings,
                )| {
                    ws.history_panel(ui, &p, backend, settings);
                },
                (ws, backend, crate::store::Settings::default()),
            );
        h.run_steps(3);

        // Diff error card exposes both 1-click fallback retry buttons.
        assert!(h.query_by_label("Retry (safe math)").is_some());
        assert!(h.query_by_label("Retry (non-flattened)").is_some());
        assert!(h.query_by_label("Diff PDF from here").is_some());

        // Switching the segmented toggle to Git shows Git commits and switches `history.source`.
        h.get_by_label("Git").click();
        h.run_steps(3);
        assert_eq!(h.state().0.panels.history.source, HistorySource::Git);
        assert!(h.query_by_label("Diff PDF from here").is_some());

        // Clicking "Retry (safe math)" kicks off the fallback latexdiff run (clears diff_error & sets busy).
        h.get_by_label("Retry (safe math)").click();
        h.run_steps(2);
        assert!(h.state().0.panels.history.diff_error.is_none());
    }
}

/// Byte lengths of the common prefix and suffix of `old` and `new` (on char boundaries, never
/// overlapping), so only the words in between are marked as changed.
fn changed_span(old: &str, new: &str) -> (usize, usize) {
    let pre: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let max_suf = old.len().min(new.len()) - pre;
    let suf: usize = old
        .chars()
        .rev()
        .zip(new.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .scan(0, |n, l| {
            *n += l;
            (*n <= max_suf).then_some(l)
        })
        .sum();
    (pre, suf)
}

#[cfg(test)]
mod changed_span_tests {
    #[test]
    fn marks_only_the_middle() {
        assert_eq!(
            super::changed_span("\\maketitle", "\\maketitle Thanks."),
            (10, 0)
        );
        assert_eq!(super::changed_span("a cat sat", "a dog sat"), (2, 4));
        assert_eq!(super::changed_span("aa", "aaa"), (2, 0));
        assert_eq!(super::changed_span("été", "étè"), (3, 0));
    }
}
