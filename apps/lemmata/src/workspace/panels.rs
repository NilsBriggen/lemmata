//! Left-sidebar tool panels: review comments, TODOs, Git, plus the `SidePanel` switcher that
//! keeps every workspace tool beside the editor without replacing the PDF.
//! History lives in history.rs; Search in search.rs; Problems in pdf/problems.rs.

use super::{Tone, Workspace, chrome, tree};
use crate::backend::Backend;
use crate::icons;
use crate::panels::conflicts;
use crate::panels::review;
use crate::paths::FileKey;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, ChipTone, Kind, Size};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Margin, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidePanel {
    Files,
    Outline,
    Search,
    Problems,
    Git,
    History,
    Comments,
    Todos,
    Ai,
}

impl SidePanel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Outline => "outline",
            Self::Search => "search",
            Self::Problems => "problems",
            Self::Git => "git",
            Self::History => "history",
            Self::Comments => "comments",
            Self::Todos => "todos",
            Self::Ai => "ai",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "outline" => Self::Outline,
            "search" => Self::Search,
            "problems" => Self::Problems,
            "git" => Self::Git,
            "history" => Self::History,
            "comments" => Self::Comments,
            "todos" => Self::Todos,
            "ai" => Self::Ai,
            _ => Self::Files,
        }
    }

    /// Files and Outline use the compact 232 px width; tool panels use 312 px.
    pub fn is_wide(self) -> bool {
        !matches!(self, Self::Files | Self::Outline)
    }
}

/// Quiet sidebar header on `--app` with an uppercase 11 px `faint` title and right actions, sized by
/// `theme::space` (32 px, or 28 px in a short window). The title truncates before it can run under
/// the actions. Returns the remaining rect underneath.
pub(crate) fn side_head(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    right: impl FnOnce(&mut Ui),
) -> Rect {
    let rect = ui.max_rect();
    let height = theme::space::panel_header_h(ui.ctx().content_rect().height());
    let head = Rect::from_min_size(rect.min, vec2(rect.width(), height));
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &title.to_uppercase(),
        0.0,
        egui::TextFormat {
            font_id: FontId::new(11.0, theme::font::sans_600()),
            color: p.faint,
            extra_letter_spacing: 0.77,
            ..Default::default()
        },
    );
    let bounds = Rect::from_min_max(
        pos2(head.left() + theme::space::PANEL_INSET, head.top()),
        pos2(
            head.right() - theme::space::PANEL_ACTIONS_INSET,
            head.bottom(),
        ),
    );
    let mut acts = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bounds)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    acts.spacing_mut().item_spacing.x = theme::space::PANEL_ACTIONS_GAP;
    right(&mut acts);
    // Where the actions begin (the full width when there are none).
    let cut = acts.min_rect().left();
    let cut = if cut.is_finite() {
        cut - theme::space::XS
    } else {
        bounds.right()
    };
    let mut left = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                bounds.min,
                pos2(cut.clamp(bounds.left(), bounds.right()), bounds.bottom()),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left.add(egui::Label::new(job).truncate());
    Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max)
}

enum CommentOp {
    Save(review::Thread),
    Delete(String),
}

impl CommentOp {
    fn id(&self) -> &str {
        match self {
            Self::Save(t) => &t.id,
            Self::Delete(id) => id,
        }
    }
}

/// The comments of the project and what the review panel is doing.
#[derive(Default)]
pub struct Comments {
    pub threads: Vec<review::Thread>,
    pub active: Option<String>,
    /// A new comment being written: file, line, quote.
    pub draft: Option<(crate::paths::FileKey, usize, String)>,
    pub ui: review::Review,
    /// Bumped when threads or the active one change, so editors mark them again.
    pub generation: u64,
    /// Unreadable comment file or legacy entry warning; existing damaged files are left untouched.
    pub broken: Option<String>,
    /// Optional author name (seeded off-thread from `git config user.name`, `OV-10`).
    pub author: Option<String>,
    /// Set by `add_comment_with_quote` so `Workspace::show` opens the Comments sidebar (`WF-7`).
    pub(super) want_sidebar: bool,
    /// Serialized per-thread disk write/delete queue so earlier writes never overtake newer ones.
    saving: bool,
    pending_ops: VecDeque<CommentOp>,
}

#[derive(Default)]
pub struct Todos {
    pub list: Option<Result<Vec<lemmata_shell::tools::Todo>, String>>,
    pub busy: bool,
}

/// Cached on-disk conflict marker summary for a conflicted file that is not open in an editor (`OV-4`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConflictFileInfo {
    pub blocks: usize,
    pub unbalanced: bool,
    /// 1-based line number of the first conflict block, if any.
    pub first_line: Option<usize>,
}

/// Guided recovery state returned by `Shell::overleaf_sync` (`OV-5`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverleafPrompt {
    WrongBranch {
        branch: Option<String>,
    },
    DirtyTree {
        staged: usize,
        unstaged: usize,
        untracked: usize,
        commit_message: String,
    },
    Conflicts {
        conflicted: Vec<String>,
        operation: Option<String>,
        stash_pending: bool,
    },
}

#[derive(Default)]
pub struct Git {
    pub overview: Option<lemmata_git::Overview>,
    pub branches: Vec<String>,
    pub remote_branches: Vec<String>,
    pub commits: Vec<lemmata_git::Commit>,
    pub stashes: Vec<String>,
    pub message: String,
    /// The text of a commit under way: back in the box if the commit didn't happen.
    sent: Option<String>,
    pub busy: Option<&'static str>,
    pub error: Option<String>,
    pub info: Option<String>,
    pub new_branch: Option<String>,
    pub add_remote: Option<(String, String)>,
    pub confirm_delete_branch: Option<String>,
    pub stash_msg: Option<String>,
    /// Inline diff viewer for a changed file: `(path, staged, diff_text)`.
    pub diff_view: Option<(String, bool, String)>,
    /// Expanded wrapped diff modal (`OV-4`): `(path, staged, diff_text)`.
    pub expanded_diff: Option<(String, bool, String)>,
    /// `origin` remote URL, checked for Overleaf (`OV-5`).
    pub origin_url: Option<String>,
    /// Overleaf token availability and storage backend (`OV-5`).
    pub overleaf_token_status: Option<lemmata_shell::overleaf::TokenStatus>,
    /// Inline password-masked Overleaf token input when editing/adding a token (`OV-5`).
    pub overleaf_token_input: Option<String>,
    /// Guided Overleaf sync prompt (`WrongBranch`, `DirtyTree`, `Conflicts`, `OV-5`).
    pub overleaf_prompt: Option<OverleafPrompt>,
    /// Cached conflict block counts for conflicted files not currently open in an editor (`OV-4`).
    pub conflict_info: HashMap<String, ConflictFileInfo>,
    /// Files with changes git hasn't committed, for the tree and the toolbar's count.
    pub status: Vec<(String, String)>,
    pub status_pending: bool,
    pub status_dirty: bool,
}

impl Git {
    pub fn clear_repo(&mut self) {
        self.overview = None;
        self.branches.clear();
        self.remote_branches.clear();
        self.commits.clear();
        self.stashes.clear();
        self.diff_view = None;
        self.expanded_diff = None;
        self.add_remote = None;
        self.confirm_delete_branch = None;
        self.stash_msg = None;
        self.origin_url = None;
        self.overleaf_token_status = None;
        self.overleaf_token_input = None;
        self.overleaf_prompt = None;
        self.conflict_info.clear();
        self.status.clear();
        self.status_pending = false;
        self.status_dirty = false;
    }
}

/// Reads `git config user.name` without inspecting an untrusted repository's `.git/config`.
fn resolve_git_user_name(root: &std::path::Path, trusted: bool) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    lemmata_env::host(&mut cmd);
    cmd.arg("--no-pager");
    if trusted {
        cmd.arg("-C")
            .arg(root)
            .args(["config", "--get", "user.name"]);
    } else {
        cmd.args(["config", "--global", "--get", "user.name"]);
    }
    cmd.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// Single-line password-masked input styled like `widgets::text_input` for Overleaf tokens (`OV-5`).
fn password_input(
    ui: &mut Ui,
    p: &Palette,
    text: &mut String,
    hint: &str,
    enabled: bool,
) -> egui::Response {
    let mut r = ui.add_enabled(
        enabled,
        egui::TextEdit::singleline(text)
            .password(true)
            .hint_text(egui::RichText::new(hint).color(p.faint))
            .font(FontId::monospace(12.0))
            .text_color(p.ink)
            .margin(egui::Margin::symmetric(8, 5))
            .desired_width(ui.available_width()),
    );
    ui.ctx().accesskit_node_builder(r.id, |n| n.set_label(hint));
    if r.has_focus() {
        ui.painter().rect_stroke(
            r.rect.expand(1.5),
            CornerRadius::same(theme::R + 2),
            Stroke::new(2.0, Palette::mix(p.accent, 22.0)),
            StrokeKind::Outside,
        );
    }
    r = r.on_hover_text(hint);
    r
}

impl Workspace {
    /// Opens a panel in the left sidebar without replacing the PDF pane.
    pub fn open_side(
        &mut self,
        panel: SidePanel,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        self.panels.side_panel = panel;
        self.focus_mode = false;
        settings.sidebar_open = true;
        settings.side_panel = panel.as_str().into();
        match panel {
            SidePanel::Todos => self.load_todos(backend),
            SidePanel::Git => self.load_git(backend),
            SidePanel::History => self.load_history(backend),
            SidePanel::Search => {
                if self.panels.search.is_none() {
                    self.panels.search = Some(Default::default());
                }
                if let Some(s) = &mut self.panels.search {
                    s.focus();
                }
            }
            SidePanel::Files
            | SidePanel::Outline
            | SidePanel::Problems
            | SidePanel::Comments
            | SidePanel::Ai => {}
        }
        true
    }

    pub fn toggle_side(
        &mut self,
        panel: SidePanel,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        if settings.sidebar_open && !self.focus_mode && self.panels.side_panel == panel {
            settings.sidebar_open = false;
            self.panels.comments.draft = None;
            self.panels.comments.want_sidebar = false;
            true
        } else {
            self.open_side(panel, backend, settings)
        }
    }

    /// Draws the active left-sidebar panel into `ui`. Returns true if settings changed.
    pub fn show_side_panel(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        match self.panels.side_panel {
            SidePanel::Files => chrome::files_panel(ui, p, self, settings, backend),
            SidePanel::Outline => {
                chrome::outline_panel(ui, p, self, backend);
                false
            }
            SidePanel::Search => {
                self.search_panel(ui, p, backend, settings);
                false
            }
            SidePanel::Problems => self.problems_sidebar(ui, p, backend, settings),
            SidePanel::Git => {
                self.git_panel(ui, p, backend, settings);
                false
            }
            SidePanel::History => self.history_panel(ui, p, backend, settings),
            SidePanel::Comments => {
                self.review_panel(ui, p, backend, settings);
                false
            }
            SidePanel::Todos => {
                self.todos_panel(ui, p, backend);
                false
            }
            SidePanel::Ai => self.ai_panel(ui, p, backend, settings),
        }
    }

    // ── Comments ──────────────────────────────────────────────────────────

    pub fn load_comments(&mut self, backend: &Backend) {
        let gen_then = self.panels.comments.generation;
        let root = self.info.root.clone();
        let trusted = self.trusted;
        Self::job(
            backend,
            move |_shell| {
                let (threads, mut broken, needs_migration) =
                    review::load_project_threads(&root, trusted);
                if needs_migration
                    && broken.is_none()
                    && let Err(e) = review::migrate_legacy(&root, trusted, &threads, false)
                {
                    broken = Some(format!("could not be migrated: {e}"));
                }
                let author = resolve_git_user_name(&root, trusted);
                (threads, broken, author)
            },
            move |ws, _, (threads, broken, author)| {
                if ws.panels.comments.author.is_none() {
                    ws.panels.comments.author = author;
                }
                // A save or another load came first: this read is older than what is held.
                if ws.panels.comments.generation != gen_then {
                    return;
                }
                ws.panels.comments.threads = threads;
                ws.panels.comments.broken = broken.clone();
                ws.panels.comments.generation += 1;
                if let Some(why) = broken {
                    ws.notice(
                        format!(
                            "Some review comments could not be read ({why}). Existing files were left untouched."
                        ),
                        Tone::Error,
                    );
                }
            },
        );
    }

    /// Adds comments that come from outside the panel (a review sync): the ones whose id is
    /// already here are skipped. Returns how many were added.
    pub(super) fn import_threads(
        &mut self,
        backend: &Backend,
        threads: Vec<review::Thread>,
    ) -> usize {
        let mut added = 0;
        for t in threads {
            if self.panels.comments.threads.iter().any(|x| x.id == t.id)
                || !review::valid_thread_id(&t.id)
            {
                continue;
            }
            self.panels.comments.threads.push(t.clone());
            self.enqueue_comment_op(backend, CommentOp::Save(t));
            added += 1;
        }
        if added > 0 {
            self.panels.comments.generation += 1;
        }
        added
    }

    fn enqueue_comment_op(&mut self, backend: &Backend, op: CommentOp) {
        let id = op.id().to_owned();
        self.panels
            .comments
            .pending_ops
            .retain(|prev| prev.id() != id);
        self.panels.comments.pending_ops.push_back(op);
        self.drain_comment_ops(backend);
    }

    fn drain_comment_ops(&mut self, backend: &Backend) {
        if self.panels.comments.saving {
            return;
        }
        let Some(op) = self.panels.comments.pending_ops.pop_front() else {
            return;
        };
        self.panels.comments.saving = true;
        let root = self.info.root.clone();
        let trusted = self.trusted;
        Self::job(
            backend,
            move |_shell| match op {
                CommentOp::Save(thread) => review::save_thread(&root, trusted, &thread),
                CommentOp::Delete(id) => review::delete_thread_file(&root, trusted, &id),
            },
            |ws, b, r| {
                ws.panels.comments.saving = false;
                if let Err(e) = r {
                    ws.notice(format!("Comments could not be saved: {e}"), Tone::Error);
                }
                ws.drain_comment_ops(b);
            },
        );
    }

    /// Replaces `comments.threads` and persists only added, modified, or removed per-thread
    /// files under `.lemmata/comments/<id>.json` (`OV-10`).
    pub(super) fn save_comments(&mut self, backend: &Backend, threads: Vec<review::Thread>) {
        let old: HashMap<String, review::Thread> = self
            .panels
            .comments
            .threads
            .iter()
            .cloned()
            .map(|t| (t.id.clone(), t))
            .collect();
        let new_ids: HashSet<String> = threads.iter().map(|t| t.id.clone()).collect();
        let mut ops = Vec::new();
        for id in old.keys() {
            if !new_ids.contains(id) {
                ops.push(CommentOp::Delete(id.clone()));
            }
        }
        for t in &threads {
            if old.get(&t.id) != Some(t) {
                ops.push(CommentOp::Save(t.clone()));
            }
        }
        self.panels.comments.threads = threads;
        self.panels.comments.generation += 1;
        for op in ops {
            self.enqueue_comment_op(backend, op);
        }
    }

    /// Starts a comment on the selection (or the cursor's line).
    pub fn add_comment(
        &mut self,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        let target = self
            .tabs
            .active
            .clone()
            .filter(|a| !tree::is_viewer_file(a))
            .and_then(|a| {
                let ed = self.tabs.editors.get(&a)?;
                let r = ed.doc.selection.main();
                let n = ed.doc.line_of(r.from());
                let quote = if r.is_empty() {
                    ed.doc.line(n)
                } else {
                    ed.doc.slice(r.from(), r.to().min(r.from() + 2000))
                };
                (!quote.trim().is_empty()).then_some((a, n + 1, quote))
            });
        match target {
            Some(t) => {
                self.panels.comments.draft = Some(t);
                self.panels.comments.ui.clear_draft();
                self.open_side(SidePanel::Comments, backend, settings)
            }
            None => {
                self.notice(
                    "Select the text you want to comment on, then choose Add comment.",
                    Tone::Info,
                );
                false
            }
        }
    }

    /// Opens the Comments panel, jumps to `(file, line)`, and prefills a comment draft with an
    /// optional quote from the PDF (`WF-7`).
    pub(super) fn add_comment_with_quote(
        &mut self,
        backend: &Backend,
        file: String,
        line: usize,
        quote: String,
    ) {
        let line = line.max(1);
        let trimmed = quote.trim();
        let draft_quote: String = if trimmed.is_empty() {
            String::new()
        } else {
            trimmed.chars().take(2000).collect()
        };
        // `goto` reports a path that is no tab key; so must this, not panic after it.
        let Some(key) = FileKey::parse(&file) else {
            self.goto(backend, &file, line);
            return;
        };
        self.goto(backend, &file, line);
        self.panels.comments.draft = Some((key, line, draft_quote));
        self.panels.comments.ui.clear_draft();
        self.panels.comments.want_sidebar = true;
        self.panels.side_panel = SidePanel::Comments;
        self.panels.side_panel_loaded = true;
        self.focus_mode = false;
    }

    /// Goes to a thread's text.
    pub fn show_thread(&mut self, backend: &Backend, t: &review::Thread) {
        self.panels.comments.active = Some(t.id.clone());
        self.panels.comments.generation += 1;
        let line = self
            .tabs
            .editors
            .get(&t.file)
            .and_then(|e| review::locate_rope(&e.doc.rope, t.line, &t.quote))
            .map_or(t.line, |l| l.2);
        self.goto(backend, &t.file, line);
    }

    /// The open file's comment ranges (unresolved ones), for its editor.
    pub fn comment_ranges(&self, path: &str) -> Vec<crate::editor::view::CommentMark> {
        let Some(ed) = self.tabs.editors.get(path) else {
            return Vec::new();
        };
        let mine: Vec<&review::Thread> = self
            .panels
            .comments
            .threads
            .iter()
            .filter(|t| t.file == path && !t.resolved)
            .collect();
        if mine.is_empty() {
            return Vec::new();
        }
        let rope = &ed.doc.rope;
        mine.into_iter()
            .filter_map(|t| {
                let (a, b, _) = review::locate_rope(rope, t.line, &t.quote)?;
                (b > a).then(|| crate::editor::view::CommentMark {
                    id: t.id.clone(),
                    from: a,
                    to: b,
                    active: self.panels.comments.active.as_deref() == Some(t.id.as_str()),
                })
            })
            .collect()
    }

    /// After a save: keep the anchors' lines current, so they're found again after big edits.
    pub fn move_comments(&mut self, backend: &Backend, path: &str, text: &str) {
        let mut changed = Vec::new();
        for t in &mut self.panels.comments.threads {
            if t.file == path
                && let Some((_, _, line)) = review::locate(text, t.line, &t.quote)
                && line != t.line
            {
                t.line = line;
                changed.push(t.clone());
            }
        }
        if !changed.is_empty() {
            self.panels.comments.generation += 1;
            for t in changed {
                self.enqueue_comment_op(backend, CommentOp::Save(t));
            }
        }
    }

    fn apply_review_actions(
        &mut self,
        ctx: &egui::Context,
        backend: &Backend,
        actions: Vec<review::Action>,
    ) {
        let now = crate::when::now_ms();
        for a in actions {
            match a {
                review::Action::Add(body) => {
                    if let Some((file, line, quote)) = self.panels.comments.draft.take() {
                        let t = review::Thread {
                            id: review::new_id(now),
                            file,
                            line,
                            quote,
                            body,
                            created: now,
                            resolved: false,
                            author: self.panels.comments.author.clone(),
                            replies: Vec::new(),
                        };
                        self.panels.comments.active = Some(t.id.clone());
                        self.panels.comments.threads.push(t.clone());
                        self.panels.comments.generation += 1;
                        self.enqueue_comment_op(backend, CommentOp::Save(t));
                    }
                }
                review::Action::CancelDraft => self.panels.comments.draft = None,
                review::Action::Select(t) => self.show_thread(backend, &t),
                review::Action::Reply(id, body) => {
                    let author = self.panels.comments.author.clone();
                    if review::append_reply(
                        &mut self.panels.comments.threads,
                        &id,
                        body,
                        now,
                        author,
                    ) {
                        self.panels.comments.generation += 1;
                        if let Some(updated) = self
                            .panels
                            .comments
                            .threads
                            .iter()
                            .find(|t| t.id == id)
                            .cloned()
                        {
                            self.enqueue_comment_op(backend, CommentOp::Save(updated));
                        }
                    }
                }
                review::Action::Resolve(id, resolved) => {
                    if review::set_resolved(&mut self.panels.comments.threads, &id, resolved) {
                        self.panels.comments.generation += 1;
                        if let Some(updated) = self
                            .panels
                            .comments
                            .threads
                            .iter()
                            .find(|t| t.id == id)
                            .cloned()
                        {
                            self.enqueue_comment_op(backend, CommentOp::Save(updated));
                        }
                    }
                }
                review::Action::Delete(id) => {
                    if review::remove_thread(&mut self.panels.comments.threads, &id) {
                        if self.panels.comments.active.as_deref() == Some(id.as_str()) {
                            self.panels.comments.active = None;
                        }
                        self.panels.comments.generation += 1;
                        self.enqueue_comment_op(backend, CommentOp::Delete(id));
                    }
                }
                review::Action::CopyOpenMarkdown => {
                    let md = review::format_open_markdown(&self.panels.comments.threads);
                    if !md.is_empty() {
                        ctx.copy_text(md);
                        self.notice("Copied open comments as Markdown.", Tone::Info);
                    }
                }
                review::Action::ShareInGit => {
                    if !self.trusted {
                        self.push_notice(
                            super::Notice::new(
                                "Trust this project in Project settings to share comments in Git.",
                                Tone::Error,
                            )
                            .action(super::NoticeAction::ProjectSettings),
                        );
                    } else {
                        Self::job_async(
                            backend,
                            |shell| async move { shell.git_share_comments().await },
                            |ws, b, r| match r {
                                Ok(true) => {
                                    ws.notice(
                                        "Comments are now shared in Git (.lemmata/comments/ unignored in .gitignore).",
                                        Tone::Ok,
                                    );
                                    ws.refresh_git_status(b);
                                }
                                Ok(false) => {
                                    ws.notice(
                                        "Comments in .lemmata/comments/ are already shared in Git.",
                                        Tone::Info,
                                    );
                                }
                                Err(e) => {
                                    ws.notice(
                                        format!("Could not share comments in Git: {e}"),
                                        Tone::Error,
                                    );
                                }
                            },
                        );
                    }
                }
            }
        }
    }

    fn review_panel(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        _settings: &mut crate::store::Settings,
    ) {
        self.panels.comments.want_sidebar = false;
        let draft = self.panels.comments.draft.clone();
        let active = self.panels.comments.active.clone();
        let actions = self.panels.comments.ui.show(
            ui,
            p,
            &self.panels.comments.threads,
            active.as_deref(),
            draft.as_ref().map(|(f, l, q)| (f.as_str(), *l, q.as_str())),
        );
        self.apply_review_actions(ui.ctx(), backend, actions);
    }

    // ── TODOs ─────────────────────────────────────────────────────────────

    pub fn load_todos(&mut self, backend: &Backend) {
        self.panels.todos.busy = true;
        Self::job(
            backend,
            |shell| shell.todos(),
            |ws, _, r| {
                ws.panels.todos.busy = false;
                ws.panels.todos.list = Some(r);
            },
        );
    }

    /// Todos panel: the project's TODO, FIXME and XXX comments and `\todo` notes, by file.
    fn todos_panel(&mut self, ui: &mut Ui, p: &Palette, backend: &Backend) {
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, p.app);
        let count = self
            .panels
            .todos
            .list
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map_or(0, Vec::len);
        let busy = self.panels.todos.busy;
        let mut refresh = false;
        let rest = side_head(ui, p, "To-dos", |ui| {
            if Button::icon(icons::REFRESH_CW, "Refresh TODOs")
                .size(Size::Sm)
                .icon_size(14.0)
                .enabled(!busy)
                .show_icon(ui, p)
                .on_hover_text("Refresh")
                .clicked()
            {
                refresh = true;
            }
            if count > 0 {
                widgets::chip(ui, p, None, &count.to_string(), ChipTone::Neutral);
            }
        });
        if refresh {
            self.load_todos(backend);
        }
        let mut go = None;
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rest));
        egui::ScrollArea::vertical()
            .id_salt("todos")
            .auto_shrink([false, false])
            .show(&mut c, |ui| {
                egui::Frame::NONE
                    .inner_margin(Margin {
                        left: 10,
                        right: 10,
                        top: 6,
                        bottom: 16,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        match &self.panels.todos.list {
                            Some(Err(e)) => {
                                ui.label(egui::RichText::new(e).size(12.5).color(p.error));
                            }
                            Some(Ok(list)) if list.is_empty() && !busy => {
                                ui.label(
                                    egui::RichText::new("No TODOs in the project.")
                                        .size(12.5)
                                        .color(p.muted),
                                );
                            }
                            Some(Ok(list)) => {
                                let mut groups: Vec<(&str, Vec<&lemmata_shell::tools::Todo>)> =
                                    Vec::new();
                                for t in list {
                                    match groups.last_mut() {
                                        Some((f, v)) if *f == t.file => v.push(t),
                                        _ => groups.push((&t.file, vec![t])),
                                    }
                                }
                                for (gi, (file, todos)) in groups.iter().enumerate() {
                                    if gi > 0 {
                                        ui.add_space(10.0);
                                    }
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(*file)
                                                .font(FontId::new(11.5, theme::font::sans_600()))
                                                .color(p.ink_2),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(todos.len().to_string())
                                                        .font(FontId::monospace(10.5))
                                                        .color(p.faint),
                                                );
                                            },
                                        );
                                    });
                                    ui.add_space(4.0);
                                    for t in todos {
                                        let w = ui.available_width();
                                        let text = if t.text.is_empty() {
                                            "(no text)"
                                        } else {
                                            t.text.as_str()
                                        };
                                        let kg = ui.painter().layout_no_wrap(
                                            t.kind.clone(),
                                            FontId::new(10.0, theme::font::mono_500()),
                                            p.accent_text,
                                        );
                                        let kw = kg.size().x + 10.0;
                                        let line_lbl = format!(":{}", t.line);
                                        let lw = ui
                                            .painter()
                                            .layout_no_wrap(
                                                line_lbl.clone(),
                                                FontId::monospace(11.0),
                                                p.faint,
                                            )
                                            .size()
                                            .x;
                                        let galley = ui.painter().layout(
                                            text.to_owned(),
                                            FontId::proportional(12.5),
                                            p.ink,
                                            (w - kw - lw - 28.0).max(60.0),
                                        );
                                        let h = galley.size().y.max(18.0) + 12.0;
                                        let (r, resp) =
                                            ui.allocate_exact_size(vec2(w, h), Sense::click());
                                        resp.widget_info(|| {
                                            egui::WidgetInfo::labeled(
                                                egui::Role::Button,
                                                true,
                                                text,
                                            )
                                        });
                                        if resp.hovered() {
                                            ui.painter().rect_filled(
                                                r,
                                                CornerRadius::same(6),
                                                p.rail_active,
                                            );
                                        }
                                        let kr = Rect::from_min_size(
                                            pos2(r.left() + 6.0, r.top() + 6.0),
                                            vec2(kw, kg.size().y + 3.0),
                                        );
                                        ui.painter().rect_filled(
                                            kr,
                                            CornerRadius::same(4),
                                            p.accent_soft,
                                        );
                                        ui.painter().galley(
                                            kr.min + vec2(5.0, 1.5),
                                            kg,
                                            p.accent_text,
                                        );
                                        ui.painter().galley(
                                            pos2(kr.right() + 7.0, r.top() + 6.0),
                                            galley,
                                            p.ink,
                                        );
                                        ui.painter().text(
                                            pos2(r.right() - 6.0, r.top() + 6.0),
                                            egui::Align2::RIGHT_TOP,
                                            line_lbl,
                                            FontId::monospace(11.0),
                                            p.faint,
                                        );
                                        widgets::focus_ring(ui, &resp, r, p, 6);
                                        if resp
                                            .on_hover_text(format!("Go to line {}", t.line))
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            go = Some((t.file.clone(), t.line));
                                        }
                                        ui.add_space(2.0);
                                    }
                                }
                            }
                            None => {}
                        }
                    });
            });
        if let Some((f, l)) = go {
            self.goto(backend, &f, l);
        }
    }

    // ── Git ───────────────────────────────────────────────────────────────

    /// The tree's markers and the toolbar's count, a moment after files change.
    pub fn refresh_git_status(&mut self, backend: &Backend) {
        // A restricted project runs no git: its repository could bring hooks and filters.
        if !self.trusted {
            return;
        }
        if self.panels.git.status_pending {
            self.panels.git.status_dirty = true;
            return;
        }
        self.panels.git.status_pending = true;
        Self::job(
            backend,
            |shell| shell.git_status().unwrap_or_default(),
            |ws, b, list| {
                ws.panels.git.status_pending = false;
                ws.panels.git.status = list
                    .into_iter()
                    .map(|f| (f.path, f.status.to_string()))
                    .collect();
                if std::mem::take(&mut ws.panels.git.status_dirty) {
                    ws.refresh_git_status(b);
                }
            },
        );
        if self.panels.side_panel == SidePanel::Git && self.panels.git.busy.is_none() {
            self.load_git(backend);
        }
    }

    /// Returns Git's active merge/rebase/cherry-pick operation for inline conflict labels (`OV-4`).
    pub(super) fn git_operation(&self) -> Option<String> {
        match &self.panels.git.overview {
            Some(lemmata_git::Overview::Repo(repo)) => repo.operation.clone(),
            _ => None,
        }
    }

    /// Renders Git panel modal overlays such as the expanded wrapped diff viewer (`OV-4`).
    pub(super) fn show_git_overlays(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        _backend: &Backend,
    ) {
        let Some((dpath, dstaged, dtext)) = self.panels.git.expanded_diff.clone() else {
            return;
        };
        let mut close = false;
        let subtitle = if dstaged {
            "Staged changes"
        } else {
            "Unstaged changes"
        };
        let width = (ctx.content_rect().width() - 64.0).clamp(520.0, 920.0);
        let max_h = (ctx.content_rect().height() - 180.0).clamp(240.0, 620.0);
        let mut footer = |ui: &mut Ui| {
            if Button::new("Close")
                .kind(Kind::Primary)
                .size(Size::Sm)
                .show(ui, p)
                .clicked()
            {
                close = true;
            }
        };
        let r = widgets::modal_with(
            ctx,
            p,
            &format!("Diff — {dpath}"),
            Some(subtitle),
            width,
            |ui| {
                egui::Frame::new()
                    .fill(p.code_bg)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(theme::R_SM)
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .id_salt("git-expanded-diff")
                            .max_height(max_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if dtext.trim().is_empty() {
                                    ui.label(
                                        egui::RichText::new("No text differences.")
                                            .size(12.5)
                                            .color(p.muted),
                                    );
                                } else {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    for line in dtext.lines().take(2000) {
                                        let (col, bg) = if line.starts_with('+')
                                            && !line.starts_with("+++")
                                        {
                                            (p.ok, Some(p.ok_soft))
                                        } else if line.starts_with('-') && !line.starts_with("---")
                                        {
                                            (p.error, Some(p.error_soft))
                                        } else if line.starts_with("@@") {
                                            (p.accent, Some(p.accent_soft))
                                        } else {
                                            (p.ink, None)
                                        };
                                        let frame = if let Some(fill) = bg {
                                            egui::Frame::new()
                                                .fill(fill)
                                                .corner_radius(CornerRadius::same(2))
                                                .inner_margin(Margin::symmetric(4, 1))
                                        } else {
                                            egui::Frame::NONE.inner_margin(Margin::symmetric(4, 1))
                                        };
                                        frame.show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(line)
                                                        .font(FontId::monospace(12.0))
                                                        .color(col),
                                                )
                                                .wrap(),
                                            );
                                        });
                                    }
                                }
                            });
                    });
            },
            Some(&mut footer),
        );
        if r.closed || close {
            self.panels.git.expanded_diff = None;
        }
    }

    pub fn load_git(&mut self, backend: &Backend) {
        // A restricted project never runs git in the workspace repository.
        if !self.trusted {
            self.panels.git.clear_repo();
            return;
        }
        Self::job_async(
            backend,
            |shell| async move {
                let o = shell.git_overview().await;
                let more = match &o {
                    Ok(lemmata_git::Overview::Repo(repo)) => {
                        let branches = shell.git_branches().await.unwrap_or_default();
                        let remote_branches = shell.git_remote_branches().await.unwrap_or_default();
                        let commits = shell.git_log().await.unwrap_or_default();
                        let stashes = shell.git_stash_list().await.unwrap_or_default();
                        let origin_url = shell.git_remote_url("origin".into()).await.ok().flatten();
                        let token_status = if origin_url
                            .as_deref()
                            .is_some_and(lemmata_shell::overleaf::is_overleaf_remote)
                        {
                            let sh = shell.clone();
                            tokio::task::spawn_blocking(move || sh.overleaf_has_token())
                                .await
                                .ok()
                        } else {
                            None
                        };
                        let conflict_paths: Vec<String> =
                            repo.conflicted.iter().map(|c| c.path.clone()).collect();
                        let conflict_info = if conflict_paths.is_empty() {
                            HashMap::new()
                        } else {
                            let sh = shell.clone();
                            tokio::task::spawn_blocking(move || {
                                let mut map = HashMap::with_capacity(conflict_paths.len());
                                for path in conflict_paths {
                                    if let Ok(text) = sh.read_text(path.clone()) {
                                        let scan = conflicts::scan(&text);
                                        map.insert(
                                            path,
                                            ConflictFileInfo {
                                                blocks: scan.blocks.len(),
                                                unbalanced: scan.unbalanced,
                                                first_line: scan
                                                    .blocks
                                                    .first()
                                                    .map(|b| b.start_line + 1),
                                            },
                                        );
                                    }
                                }
                                map
                            })
                            .await
                            .unwrap_or_default()
                        };
                        Some((
                            branches,
                            remote_branches,
                            commits,
                            stashes,
                            origin_url,
                            token_status,
                            conflict_info,
                        ))
                    }
                    _ => None,
                };
                (o, more)
            },
            |ws, _, (o, more)| {
                if !ws.trusted {
                    ws.panels.git.clear_repo();
                    return;
                }
                match o {
                    Ok(o) => {
                        if let lemmata_git::Overview::Repo(repo) = &o {
                            if matches!(
                                ws.panels.git.overleaf_prompt,
                                Some(OverleafPrompt::Conflicts { .. })
                            ) && repo.conflicted.is_empty()
                                && repo.operation.is_none()
                            {
                                ws.panels.git.overleaf_prompt = None;
                            }
                            if matches!(
                                ws.panels.git.overleaf_prompt,
                                Some(OverleafPrompt::WrongBranch { .. })
                            ) && repo.branch.as_deref() == Some("master")
                            {
                                ws.panels.git.overleaf_prompt = None;
                            }
                        }
                        ws.panels.git.overview = Some(o);
                    }
                    Err(e) => ws.panels.git.error = Some(e),
                }
                if let Some((b, rb, c, st, origin_url, token_status, conflict_info)) = more {
                    ws.panels.git.branches = b;
                    ws.panels.git.remote_branches = rb;
                    ws.panels.git.commits = c;
                    ws.panels.git.stashes = st;
                    ws.panels.git.origin_url = origin_url;
                    ws.panels.git.overleaf_token_status = token_status;
                    ws.panels.git.conflict_info = conflict_info;
                }
            },
        );
    }

    fn apply_overleaf_sync_outcome(
        &mut self,
        backend: &Backend,
        outcome: lemmata_shell::overleaf::SyncOutcome,
    ) {
        use lemmata_shell::overleaf::SyncOutcome;
        match outcome {
            SyncOutcome::Synced {
                message,
                restored_stash,
            } => {
                self.panels.git.overleaf_prompt = None;
                let note = if restored_stash {
                    format!("{message} Local changes restored.")
                } else {
                    message
                };
                self.panels.git.info = Some(note.clone());
                self.notice(note, Tone::Ok);
                self.after_git_change(backend);
                self.load_git(backend);
                self.refresh_git_status(backend);
            }
            SyncOutcome::UpToDate => {
                self.panels.git.overleaf_prompt = None;
                let note = "Already up to date with Overleaf.".to_owned();
                self.panels.git.info = Some(note.clone());
                self.notice(note, Tone::Info);
                self.load_git(backend);
                self.refresh_git_status(backend);
            }
            SyncOutcome::WrongBranch { branch } => {
                self.panels.git.overleaf_prompt = Some(OverleafPrompt::WrongBranch { branch });
                self.load_git(backend);
            }
            SyncOutcome::DirtyTree {
                staged,
                unstaged,
                untracked,
            } => {
                self.panels.git.overleaf_prompt = Some(OverleafPrompt::DirtyTree {
                    staged,
                    unstaged,
                    untracked,
                    commit_message: String::new(),
                });
                self.load_git(backend);
            }
            SyncOutcome::Conflicts {
                conflicted,
                operation,
                stash_pending,
            } => {
                let notice = if operation.is_some() {
                    "Overleaf sync paused with conflicts. Resolve them below or abort sync."
                } else {
                    "Overleaf sync paused with conflicts while restoring stashed changes. Resolve them below."
                };
                self.panels.git.overleaf_prompt = Some(OverleafPrompt::Conflicts {
                    conflicted,
                    operation,
                    stash_pending,
                });
                self.notice(notice, Tone::Error);
                self.after_git_change(backend);
                self.load_git(backend);
                self.refresh_git_status(backend);
            }
        }
    }

    fn run_overleaf_sync(
        &mut self,
        backend: &Backend,
        settings: &crate::store::Settings,
        strategy: lemmata_shell::overleaf::SyncStrategy,
    ) {
        if !self.trusted || self.panels.git.busy.is_some() {
            return;
        }
        self.panels.git.error = None;
        self.panels.git.info = None;
        self.panels.git.busy = Some("Syncing with Overleaf…");
        self.after_saving(backend, settings, move |ws, b| {
            if !ws.trusted {
                ws.panels.git.busy = None;
                return;
            }
            Self::job_async(
                b,
                move |shell| async move { shell.overleaf_sync(strategy).await },
                |ws, b, r| {
                    ws.panels.git.busy = None;
                    match r {
                        Ok(outcome) => ws.apply_overleaf_sync_outcome(b, outcome),
                        Err(e) => {
                            ws.panels.git.error = Some(e);
                            ws.load_git(b);
                        }
                    }
                },
            );
        });
    }

    /// Runs one git action: shows what it's doing, reports the outcome, reloads.
    fn git_act<F, Fut>(
        &mut self,
        backend: &Backend,
        settings: &crate::store::Settings,
        label: &'static str,
        changed: bool,
        f: F,
    ) where
        F: FnOnce(std::sync::Arc<lemmata_shell::Shell>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Option<String>, String>> + Send + 'static,
    {
        if !self.trusted || self.panels.git.busy.is_some() {
            return;
        }
        self.panels.git.error = None;
        self.panels.git.info = None;
        self.panels.git.busy = Some(label);
        self.after_saving(backend, settings, move |ws, b| {
            if !ws.trusted {
                ws.panels.git.busy = None;
                return;
            }
            Self::job_async(b, f, move |ws, b, r| {
                ws.panels.git.busy = None;
                match r {
                    Ok(Some(out)) => ws.panels.git.info = Some(out),
                    Ok(None) => {}
                    Err(e) => ws.panels.git.error = Some(e),
                }
                if changed {
                    ws.after_git_change(b);
                }
                ws.load_git(b);
                ws.refresh_git_status(b);
            });
        });
    }

    /// After a commit, pull or branch switch, files may differ on disk.
    fn after_git_change(&mut self, backend: &Backend) {
        Self::job(
            backend,
            |shell| shell.project_info_cmd(),
            |ws, b, r| {
                ws.on_info(b, r);
                let open: Vec<String> = ws
                    .tabs
                    .editors
                    .keys()
                    .chain(ws.tabs.viewers.keys())
                    .map(|p| p.as_str().to_owned())
                    .collect();
                for path in open {
                    ws.reload(b, &path);
                }
                ws.load_comments(b);
                ws.build_soon(false, false);
            },
        );
    }

    /// Git sidebar panel: status, commit, pull and push, stashes, branches and recent commits.
    fn git_panel(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &crate::store::Settings,
    ) {
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, p.app);
        let busy = self.panels.git.busy;
        if busy.is_none()
            && let Some(sent) = self.panels.git.sent.take()
            && self.panels.git.info.as_deref() != Some("Committed.")
            && self.panels.git.message.is_empty()
        {
            self.panels.git.message = sent;
        }
        let mut refresh = false;
        let trusted = self.trusted;
        let rest = side_head(ui, p, "Git", |ui| {
            if trusted
                && Button::icon(icons::REFRESH_CW, "Refresh")
                    .size(Size::Sm)
                    .icon_size(14.0)
                    .enabled(busy.is_none())
                    .show_icon(ui, p)
                    .on_hover_text("Refresh")
                    .clicked()
            {
                refresh = true;
            }
            if let Some(b) = busy {
                ui.label(egui::RichText::new(b).size(11.5).color(p.muted));
            }
        });
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rest));
        if !self.trusted {
            egui::Frame::NONE
                .inner_margin(Margin::symmetric(10, 8))
                .show(&mut c, |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.card_hairline))
                        .corner_radius(theme::R_MD)
                        .shadow(p.shadow_card)
                        .inner_margin(Margin::symmetric(12, 12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 10.0;
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        "Git is turned off in restricted projects because a repository can run hooks and filters. Trust this project in Project settings to use Git.",
                                    )
                                    .size(12.5)
                                    .color(p.muted),
                                )
                                .wrap(),
                            );
                            if Button::new("Project settings")
                                .kind(Kind::Primary)
                                .size(Size::Sm)
                                .show(ui, p)
                                .clicked()
                            {
                                self.open_project_trust_settings();
                            }
                        });
                });
            return;
        }
        if refresh {
            self.git_act(backend, settings, "Refreshing…", false, |_| async {
                Ok(None)
            });
        }
        let note = |ui: &mut Ui, t: &str, color: Color32| {
            egui::Frame::NONE
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(t).size(12.0).color(color)).wrap());
                });
        };
        if let Some(e) = self.panels.git.error.clone() {
            note(&mut c, &e, p.error);
        }
        if let Some(i) = self.panels.git.info.clone() {
            note(&mut c, &i, p.muted);
        }
        let intro = |ui: &mut Ui, t: &str| {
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
                            ui.add(
                                egui::Label::new(egui::RichText::new(t).size(12.5).color(p.muted))
                                    .wrap(),
                            );
                        });
                });
        };
        match self.panels.git.overview.clone() {
            None => intro(&mut c, "Loading…"),
            Some(lemmata_git::Overview::NoGit { message }) => intro(&mut c, &message),
            Some(lemmata_git::Overview::NotARepo) => {
                intro(
                    &mut c,
                    "This project isn't in a git repository. A repository keeps every commit you make, lets you go back to any of them, and lets you sync with GitHub, GitLab or Overleaf.",
                );
                c.horizontal(|ui| {
                    ui.add_space(10.0);
                    if Button::new("Turn this project into a git repository")
                        .kind(Kind::Primary)
                        .size(Size::Sm)
                        .enabled(busy.is_none())
                        .show(ui, p)
                        .clicked()
                    {
                        self.git_act(
                            backend,
                            settings,
                            "Setting up git…",
                            true,
                            |shell| async move {
                                shell
                                    .git_init()
                                    .await
                                    .map(|_| Some("This project is now a git repository.".into()))
                            },
                        );
                    }
                });
            }
            Some(lemmata_git::Overview::Repo(repo)) => {
                self.git_repo(&mut c, p, backend, settings, &repo)
            }
        }
    }

    fn git_repo(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &crate::store::Settings,
        repo: &lemmata_git::Status,
    ) {
        let busy = self.panels.git.busy.is_some();
        let is_overleaf = self
            .panels
            .git
            .origin_url
            .as_deref()
            .is_some_and(lemmata_shell::overleaf::is_overleaf_remote);
        // Compute live conflict counts for open editors (lazy on doc.version) and fall back to
        // cached on-disk scans populated by `load_git` (`OV-4`).
        let mut conflicted_meta: HashMap<String, ConflictFileInfo> = HashMap::new();
        for c in &repo.conflicted {
            if let Some(ed) = self.tabs.editors.get_mut(&c.path) {
                conflicted_meta.insert(
                    c.path.clone(),
                    ConflictFileInfo {
                        blocks: ed.conflict_count(),
                        unbalanced: ed.has_unbalanced_conflicts(),
                        first_line: ed.first_conflict_line(),
                    },
                );
            } else if let Some(info) = self.panels.git.conflict_info.get(&c.path) {
                conflicted_meta.insert(c.path.clone(), info.clone());
            }
        }
        let section = |ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)| {
            egui::Frame::NONE
                .inner_margin(Margin {
                    left: 10,
                    right: 10,
                    top: 0,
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
                            add(ui);
                        });
                });
        };
        let dirty =
            !repo.staged.is_empty() || !repo.unstaged.is_empty() || !repo.conflicted.is_empty();
        let mut overleaf_sync_req: Option<lemmata_shell::overleaf::SyncStrategy> = None;
        let mut overleaf_abort_req = false;
        let mut overleaf_switch_master = false;
        let mut overleaf_save_token: Option<String> = None;
        let mut overleaf_clear_token = false;
        let mut open_conflict: Option<(String, usize)> = None;
        let mut stage_conflict: Option<String> = None;
        let mut expand_diff: Option<(String, bool, String)> = None;
        let mut diff_commit: Option<(String, String)> = None;
        egui::ScrollArea::vertical()
            .id_salt("git")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                // In-progress merge / rebase / cherry-pick banner with Abort button (deferred to
                // the Overleaf sync banner when Overleaf holds a pending stash).
                let overleaf_conflict_active = is_overleaf
                    && matches!(
                        self.panels.git.overleaf_prompt,
                        Some(OverleafPrompt::Conflicts { .. })
                    );
                if let Some(op) = repo.operation.as_deref()
                    && !overleaf_conflict_active
                {
                    let (mut abort, mut resume) = (false, false);
                    let resolved = repo.conflicted.is_empty();
                    section(ui, &mut |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                            ui.label(
                                egui::RichText::new(format!("A git {op} is in progress."))
                                    .size(12.0)
                                    .color(p.warn),
                            );
                            if Button::new(&format!("Continue {op}"))
                                .kind(Kind::Primary)
                                .size(Size::Sm)
                                .enabled(!busy && resolved)
                                .show(ui, p)
                                .on_disabled_hover_text("Resolve and stage the conflicted files first.")
                                .clicked()
                            {
                                resume = true;
                            }
                            if Button::new(&format!("Abort {op}"))
                                .kind(Kind::Danger)
                                .size(Size::Sm)
                                .enabled(!busy)
                                .show(ui, p)
                                .clicked()
                            {
                                abort = true;
                            }
                        });
                    });
                    if abort {
                        self.git_act(backend, settings, "Aborting…", true, |s| async move {
                            s.git_abort().await.map(Some)
                        });
                    }
                    if resume {
                        self.git_act(backend, settings, "Continuing…", true, |s| async move {
                            s.git_continue().await.map(Some)
                        });
                    }
                }
                // Overleaf Git bridge controls: token status, inline token editor & guided sync (`OV-5`).
                if is_overleaf {
                    let token_status = self.panels.git.overleaf_token_status.clone();
                    let has_token = token_status.as_ref().is_some_and(|s| s.has_token);
                    let mut token_input = self.panels.git.overleaf_token_input.clone();
                    let mut prompt = self.panels.git.overleaf_prompt.clone();
                    section(ui, &mut |ui| {
                        ui.spacing_mut().item_spacing.y = 7.0;
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("OVERLEAF")
                                    .font(FontId::new(11.0, theme::font::sans_600()))
                                    .color(p.muted),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let (label, tone) = match &token_status {
                                        Some(st) if st.has_token => match st.storage {
                                            Some(lemmata_shell::overleaf::TokenStorage::Keyring) => {
                                                ("Keyring", ChipTone::Ok)
                                            }
                                            Some(
                                                lemmata_shell::overleaf::TokenStorage::SessionMemory,
                                            ) => ("Session only", ChipTone::Warn),
                                            None => ("Saved", ChipTone::Ok),
                                        },
                                        Some(_) => ("Not set", ChipTone::Error),
                                        None => ("Checking…", ChipTone::Neutral),
                                    };
                                    widgets::chip(ui, p, None, label, tone);
                                },
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            let sync_btn = Button::new("Sync with Overleaf")
                                .with_icon(icons::REFRESH_CW)
                                .icon_size(13.0)
                                .kind(Kind::Primary)
                                .size(Size::Sm)
                                .enabled(!busy && has_token)
                                .show(ui, p);
                            let sync_btn = if !has_token {
                                sync_btn.on_disabled_hover_text(
                                    "Add your Overleaf Git authentication token first.",
                                )
                            } else {
                                sync_btn
                            };
                            if sync_btn.clicked() {
                                overleaf_sync_req =
                                    Some(lemmata_shell::overleaf::SyncStrategy::Auto);
                            }
                            if token_input.is_none() {
                                let tok_label = if has_token {
                                    "Update token"
                                } else {
                                    "Set token"
                                };
                                if Button::new(tok_label)
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .enabled(!busy)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    token_input = Some(String::new());
                                }
                                if has_token
                                    && Button::new("Clear")
                                        .kind(Kind::Ghost)
                                        .size(Size::Sm)
                                        .enabled(!busy)
                                        .show(ui, p)
                                        .clicked()
                                {
                                    overleaf_clear_token = true;
                                }
                            }
                        });
                        if let Some(mut tok) = token_input.take() {
                            let mut save_tok = false;
                            let mut cancel_tok = false;
                            let r = password_input(
                                ui,
                                p,
                                &mut tok,
                                "Overleaf Git authentication token",
                                !busy,
                            );
                            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                save_tok = true;
                            }
                            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                cancel_tok = true;
                            }
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if Button::new("Save token")
                                    .kind(Kind::Primary)
                                    .size(Size::Sm)
                                    .enabled(!busy && !tok.trim().is_empty())
                                    .show(ui, p)
                                    .clicked()
                                {
                                    save_tok = true;
                                }
                                if Button::new("Cancel")
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    cancel_tok = true;
                                }
                            });
                            if save_tok && !tok.trim().is_empty() {
                                overleaf_save_token = Some(tok);
                            } else if !cancel_tok {
                                token_input = Some(tok);
                            }
                        }
                        if let Some(active_prompt) = prompt.take() {
                            let mut keep_prompt = Some(active_prompt);
                            match keep_prompt.as_mut() {
                                Some(OverleafPrompt::WrongBranch { branch }) => {
                                    let current =
                                        branch.as_deref().unwrap_or("detached HEAD");
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(format!(
                                                "Overleaf only syncs the master branch (currently on {current})."
                                            ))
                                            .size(12.0)
                                            .color(p.warn),
                                        )
                                        .wrap(),
                                    );
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                        if Button::new("Switch to master")
                                            .kind(Kind::Primary)
                                            .size(Size::Sm)
                                            .enabled(!busy)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            overleaf_switch_master = true;
                                        }
                                        if Button::new("Dismiss")
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            keep_prompt = None;
                                        }
                                    });
                                }
                                Some(OverleafPrompt::DirtyTree {
                                    staged,
                                    unstaged,
                                    untracked,
                                    commit_message,
                                }) => {
                                    let mut parts = Vec::new();
                                    if *staged > 0 {
                                        parts.push(format!("{staged} staged"));
                                    }
                                    if *unstaged > 0 {
                                        parts.push(format!("{unstaged} modified"));
                                    }
                                    if *untracked > 0 {
                                        parts.push(format!("{untracked} untracked"));
                                    }
                                    let detail = if parts.is_empty() {
                                        "Uncommitted changes".to_owned()
                                    } else {
                                        parts.join(", ")
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(format!(
                                                "{detail}. Commit or stash before syncing with Overleaf."
                                            ))
                                            .size(12.0)
                                            .color(p.warn),
                                        )
                                        .wrap(),
                                    );
                                    let mut submit_commit = false;
                                    let r = widgets::text_input(
                                        ui,
                                        p,
                                        commit_message,
                                        "Commit message for sync",
                                        false,
                                    );
                                    ui.ctx().accesskit_node_builder(r.id, |n| {
                                        n.set_label("Commit message for Overleaf sync")
                                    });
                                    if r.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                        && !commit_message.trim().is_empty()
                                    {
                                        submit_commit = true;
                                    }
                                    let mut cancel_dirty = false;
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                        if Button::new("Commit & sync")
                                            .kind(Kind::Primary)
                                            .size(Size::Sm)
                                            .enabled(!busy && !commit_message.trim().is_empty())
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            submit_commit = true;
                                        }
                                        if Button::new("Stash, sync & restore")
                                            .size(Size::Sm)
                                            .enabled(!busy)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            overleaf_sync_req = Some(
                                                lemmata_shell::overleaf::SyncStrategy::StashAndSync,
                                            );
                                        }
                                        if Button::new("Cancel")
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            cancel_dirty = true;
                                        }
                                    });
                                    if submit_commit {
                                        let msg = commit_message.trim().to_owned();
                                        overleaf_sync_req = Some(
                                            lemmata_shell::overleaf::SyncStrategy::CommitAndSync(
                                                msg,
                                            ),
                                        );
                                    } else if cancel_dirty {
                                        keep_prompt = None;
                                    }
                                }
                                Some(OverleafPrompt::Conflicts {
                                    conflicted,
                                    operation,
                                    stash_pending,
                                }) => {
                                    let msg = if let Some(op_name) = operation.as_deref() {
                                        let mut msg = format!(
                                            "Overleaf {op_name} paused with conflicts. Resolve the conflict markers and stage each file, or abort sync."
                                        );
                                        if *stash_pending {
                                            msg.push_str(
                                                " Aborting will restore your stashed local changes.",
                                            );
                                        }
                                        msg
                                    } else {
                                        "Restoring your stashed local changes paused with conflicts. Resolve the conflict markers and stage each file."
                                            .to_owned()
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(msg).size(12.0).color(p.error),
                                        )
                                        .wrap(),
                                    );
                                    if !conflicted.is_empty() && repo.conflicted.is_empty() {
                                        for path in conflicted.iter() {
                                            let line = conflicted_meta
                                                .get(path)
                                                .and_then(|m| m.first_line)
                                                .unwrap_or(1);
                                            if widgets::chip_button(
                                                ui,
                                                p,
                                                None,
                                                path,
                                                &format!("Open conflicted file {path}"),
                                                ChipTone::Error,
                                            )
                                            .clicked()
                                            {
                                                open_conflict = Some((path.clone(), line));
                                            }
                                        }
                                    }
                                    if operation.is_some() {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                            if Button::new("Abort sync")
                                                .kind(Kind::Danger)
                                                .size(Size::Sm)
                                                .enabled(!busy)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                overleaf_abort_req = true;
                                            }
                                        });
                                    }
                                }
                                None => {}
                            }
                            prompt = keep_prompt;
                        }
                    });
                    self.panels.git.overleaf_token_input = token_input;
                    self.panels.git.overleaf_prompt = prompt;
                }
                // Branch selector, new branch button, upstream status & add remote.
                let mut switch = None;
                let mut toggle_new = false;
                let mut toggle_remote = false;
                section(ui, &mut |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        icons::show(ui, icons::GIT_BRANCH, 14.0, p.muted);
                        let mut cur = repo.branch.clone().unwrap_or_default();
                        let mut opts: Vec<(String, String)> = self
                            .panels.git
                            .branches
                            .iter()
                            .map(|b| (b.clone(), b.clone()))
                            .collect();
                        if repo.branch.is_none() {
                            opts.insert(0, (String::new(), "(detached HEAD)".into()));
                        }
                        let o: Vec<(&str, &str)> =
                            opts.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                        let w = (ui.available_width() - 110.0).max(80.0);
                        ui.allocate_ui(vec2(w, 28.0), |ui| {
                            if widgets::select(ui, p, "Branch", &mut cur, &o) && !cur.is_empty() {
                                switch = Some(cur.clone());
                            }
                        });
                        if Button::new("New branch")
                            .with_icon(icons::PLUS)
                            .kind(Kind::Ghost)
                            .size(Size::Sm)
                            .enabled(!busy)
                            .show(ui, p)
                            .on_hover_text("New branch from here")
                            .clicked()
                        {
                            toggle_new = true;
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                        let ab = [(repo.ahead, "↑"), (repo.behind, "↓")]
                            .iter()
                            .filter(|(n, _)| *n > 0)
                            .map(|(n, a)| format!("{a}{n}"))
                            .collect::<Vec<_>>()
                            .join(" ");
                        let sync = if repo.upstream.is_some() {
                            if ab.is_empty() {
                                "up to date".into()
                            } else {
                                ab
                            }
                        } else if self.panels.git.origin_url.is_some() || !self.panels.git.remote_branches.is_empty() {
                            "not on the server yet: Push publishes it".to_owned()
                        } else {
                            "not connected to a server".to_owned()
                        };
                        let tip = repo
                            .upstream
                            .as_ref()
                            .map_or("Not pushed yet".to_owned(), |u| format!("Tracking {u}"));
                        ui.label(egui::RichText::new(sync).size(11.5).color(p.muted))
                            .on_hover_text(tip);
                        if repo.upstream.is_none()
                            && Button::new("Connect a server…")
                                .kind(Kind::Default)
                                .size(Size::Sm)
                                .enabled(!busy)
                                .show(ui, p)
                                .on_hover_text(
                                    "Connects this repository to GitHub, GitLab or another server",
                                )
                                .clicked()
                        {
                            toggle_remote = true;
                        }
                    });
                });
                if let Some(name) = switch {
                    self.git_act(
                        backend,
                        settings,
                        "Switching…",
                        true,
                        move |shell| async move { shell.git_switch(name).await.map(|_| None) },
                    );
                }
                if toggle_new {
                    self.panels.git.new_branch = if self.panels.git.new_branch.is_some() {
                        None
                    } else {
                        Some(String::new())
                    };
                }
                if toggle_remote {
                    self.panels.git.add_remote = if self.panels.git.add_remote.is_some() {
                        None
                    } else {
                        Some(("origin".into(), String::new()))
                    };
                }
                if let Some((mut rname, mut rurl)) = self.panels.git.add_remote.clone() {
                    let mut submit_remote = false;
                    let mut cancel_remote = false;
                    section(ui, &mut |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.horizontal(|ui| {
                            let nw = 90.0;
                            ui.allocate_ui(vec2(nw, 32.0), |ui| {
                                widgets::text_input(ui, p, &mut rname, "origin", true);
                            });
                            let uw = (ui.available_width() - 80.0).max(80.0);
                            ui.allocate_ui(vec2(uw, 32.0), |ui| {
                                let r = widgets::text_input(
                                    ui,
                                    p,
                                    &mut rurl,
                                    "https://github.com/user/repo.git",
                                    true,
                                );
                                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    submit_remote = true;
                                }
                                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                    cancel_remote = true;
                                }
                            });
                            if Button::new("Add")
                                .kind(Kind::Primary)
                                .size(Size::Sm)
                                .enabled(
                                    !busy && !rname.trim().is_empty() && !rurl.trim().is_empty(),
                                )
                                .show(ui, p)
                                .clicked()
                            {
                                submit_remote = true;
                            }
                        });
                    });
                    self.panels.git.add_remote = (!cancel_remote).then_some((rname.clone(), rurl.clone()));
                    if submit_remote && !rname.trim().is_empty() && !rurl.trim().is_empty() {
                        self.panels.git.add_remote = None;
                        self.git_act(
                            backend,
                            settings,
                            "Adding remote…",
                            false,
                            move |s| async move {
                                s.git_add_remote(rname, rurl)
                                    .await
                                    .map(|_| Some("Remote added.".into()))
                            },
                        );
                    }
                }
                if dirty && self.panels.git.branches.len() > 1 {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(14, 4))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    "Commit or stash your changes before switching branches.",
                                )
                                .size(12.0)
                                .color(p.muted),
                            );
                        });
                }
                if let Some(mut name) = self.panels.git.new_branch.clone() {
                    let mut create = false;
                    let mut cancel = false;
                    section(ui, &mut |ui| {
                        ui.horizontal(|ui| {
                            let w = (ui.available_width() - 80.0).max(80.0);
                            ui.allocate_ui(vec2(w, 32.0), |ui| {
                                let r =
                                    widgets::text_input(ui, p, &mut name, "New branch name", false);
                                ui.ctx().accesskit_node_builder(r.id, |n| {
                                    n.set_label("New branch name")
                                });
                                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    create = true;
                                }
                                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                    cancel = true;
                                }
                            });
                            if Button::new("Create")
                                .kind(Kind::Primary)
                                .size(Size::Sm)
                                .enabled(!busy && !name.trim().is_empty())
                                .show(ui, p)
                                .clicked()
                            {
                                create = true;
                            }
                        });
                    });
                    self.panels.git.new_branch = (!cancel).then_some(name.clone());
                    if create && !name.trim().is_empty() {
                        self.panels.git.new_branch = None;
                        self.git_act(
                            backend,
                            settings,
                            "Creating branch…",
                            true,
                            move |shell| async move {
                                shell.git_create_branch(name).await.map(|_| None)
                            },
                        );
                    }
                }
                // Fetch, pull (including merge/rebase on divergence), push.
                let mut act: Option<u8> = None;
                section(ui, &mut |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        if Button::new("Fetch")
                            .size(Size::Sm)
                            .enabled(!busy)
                            .show(ui, p)
                            .clicked()
                        {
                            act = Some(0);
                        }
                        let pull = if repo.behind > 0 {
                            format!("Pull {}", repo.behind)
                        } else {
                            "Pull".into()
                        };
                        // Without a server, Pull and Push can't do anything: "Connect a server…" stands in.
                        let has_remote = repo.upstream.is_some()
                            || self.panels.git.origin_url.is_some()
                            || !self.panels.git.remote_branches.is_empty();
                        // Pulling needs a branch on a server to pull from.
                        if has_remote
                            && Button::new(&pull)
                            .with_icon(icons::ARROW_DOWN)
                            .icon_size(13.0)
                            .size(Size::Sm)
                            .enabled(!busy && repo.upstream.is_some())
                            .show(ui, p)
                            .on_disabled_hover_text(
                                "Nothing to pull from yet: add a remote, then push this branch once.",
                            )
                            .clicked()
                        {
                            act = Some(1);
                        }
                        if repo.ahead > 0 && repo.behind > 0 {
                            if Button::new("Pull (merge)")
                                .size(Size::Sm)
                                .enabled(!busy)
                                .show(ui, p)
                                .clicked()
                            {
                                act = Some(3);
                            }
                            if Button::new("Pull (rebase)")
                                .size(Size::Sm)
                                .enabled(!busy)
                                .show(ui, p)
                                .clicked()
                            {
                                act = Some(4);
                            }
                        }
                        // Without an upstream, Push still publishes the branch if a server is set.
                        let push = if repo.ahead > 0 {
                            format!("Push {}", repo.ahead)
                        } else {
                            "Push".into()
                        };
                        if has_remote
                            && Button::new(&push)
                            .with_icon(icons::ARROW_UP)
                            .icon_size(13.0)
                            .size(Size::Sm)
                            .enabled(!busy && has_remote)
                            .show(ui, p)
                            .on_disabled_hover_text(
                                "Nowhere to push yet: connect a server first.",
                            )
                            .on_hover_text(if repo.upstream.is_some() {
                                "Sends your commits to the server"
                            } else {
                                "Publishes this branch to the server"
                            })
                            .clicked()
                        {
                            act = Some(2);
                        }
                    });
                });
                match act {
                    Some(0) => {
                        self.git_act(backend, settings, "Fetching…", false, |s| async move {
                            s.git_fetch().await.map(Some)
                        })
                    }
                    Some(1) => self.git_act(backend, settings, "Pulling…", true, |s| async move {
                        s.git_pull().await.map(Some)
                    }),
                    Some(2) => self.git_act(backend, settings, "Pushing…", false, |s| async move {
                        s.git_push().await.map(Some)
                    }),
                    Some(3) => self.git_act(backend, settings, "Merging…", true, |s| async move {
                        s.git_pull_mode(lemmata_git::PullMode::Merge)
                            .await
                            .map(Some)
                    }),
                    Some(4) => self.git_act(backend, settings, "Rebasing…", true, |s| async move {
                        s.git_pull_mode(lemmata_git::PullMode::Rebase)
                            .await
                            .map(Some)
                    }),
                    _ => {}
                }
                // The changes, to tick into the commit (clicking a filename opens an inline diff).
                let mut toggle: Option<(lemmata_git::FileChange, bool)> = None;
                let mut open_diff: Option<(String, bool)> = None;
                let mut stage_all = false;
                section(ui, &mut |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if repo.staged.is_empty()
                        && repo.unstaged.is_empty()
                        && repo.untracked.is_empty()
                        && repo.conflicted.is_empty()
                    {
                        ui.label(
                            egui::RichText::new("No changes. Everything is committed.")
                                .size(12.5)
                                .color(p.muted),
                        );
                    }
                    let head =
                        |ui: &mut Ui, title: &str, n: usize, all: bool, stage_all: &mut bool| {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let mut job = egui::text::LayoutJob::default();
                                job.append(
                                    &title.to_uppercase(),
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::new(11.0, theme::font::sans_600()),
                                        color: p.muted,
                                        extra_letter_spacing: 0.44,
                                        ..Default::default()
                                    },
                                );
                                job.append(
                                    &format!(" {n}"),
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(11.0),
                                        color: p.muted,
                                        ..Default::default()
                                    },
                                );
                                ui.label(job);
                                if all {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if Button::new("Stage all")
                                                .kind(Kind::Ghost)
                                                .size(Size::Sm)
                                                .enabled(!busy)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                *stage_all = true;
                                            }
                                        },
                                    );
                                }
                            });
                        };
                    let color = |s: &str| match s {
                        "M" => p.warn,
                        "A" | "?" => p.ok,
                        "D" | "U" => p.error,
                        "R" => p.accent,
                        _ => p.ink,
                    };
                    if !repo.conflicted.is_empty() {
                        head(
                            ui,
                            "Conflicts",
                            repo.conflicted.len(),
                            false,
                            &mut stage_all,
                        );
                        ui.label(
                            egui::RichText::new(
                                "Resolve the conflict markers in these files, then stage them.",
                            )
                            .size(12.0)
                            .color(p.muted),
                        );
                        for c in &repo.conflicted {
                            let meta = conflicted_meta.get(&c.path);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(
                                    egui::RichText::new("U")
                                        .font(FontId::new(12.0, theme::font::mono_500()))
                                        .color(p.error),
                                );
                                let lbl = ui
                                    .add(
                                        egui::Label::new(
                                            egui::RichText::new(&c.path)
                                                .font(FontId::monospace(12.0))
                                                .color(p.ink),
                                        )
                                        .truncate()
                                        .sense(Sense::click()),
                                    )
                                    .on_hover_text("Open file and jump to first conflict")
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                if lbl.clicked() {
                                    let line = meta.and_then(|m| m.first_line).unwrap_or(1);
                                    open_conflict = Some((c.path.clone(), line));
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match meta {
                                        Some(info) if info.unbalanced => {
                                            widgets::chip(
                                                ui,
                                                p,
                                                None,
                                                "Unbalanced",
                                                ChipTone::Error,
                                            )
                                            .on_hover_text(
                                                "Unbalanced conflict markers — resolve manually in the editor",
                                            );
                                        }
                                        Some(info) if info.blocks == 0 => {
                                            if Button::new("Stage")
                                                .kind(Kind::Primary)
                                                .size(Size::Sm)
                                                .enabled(!busy)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                stage_conflict = Some(c.path.clone());
                                            }
                                        }
                                        Some(info) => {
                                            let badge = format!(
                                                "{} conflict{}",
                                                info.blocks,
                                                if info.blocks == 1 { "" } else { "s" }
                                            );
                                            widgets::chip(ui, p, None, &badge, ChipTone::Warn);
                                        }
                                        None => {
                                            ui.label(
                                                egui::RichText::new("…")
                                                    .size(11.0)
                                                    .color(p.faint),
                                            );
                                        }
                                    },
                                );
                            });
                        }
                    }
                    for (title, list, staged, tracked) in [
                        ("Staged", &repo.staged, true, true),
                        ("Changes", &repo.unstaged, false, true),
                        ("Untracked", &repo.untracked, false, false),
                    ] {
                        if list.is_empty() {
                            continue;
                        }
                        head(ui, title, list.len(), !staged, &mut stage_all);
                        for c in list {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                let mut on = staged;
                                let r =
                                    ui.add_enabled(!busy, egui::Checkbox::without_text(&mut on));
                                ui.ctx()
                                    .accesskit_node_builder(r.id, |n| n.set_label(c.path.clone()));
                                ui.label(
                                    egui::RichText::new(&c.status)
                                        .font(FontId::new(12.0, theme::font::mono_500()))
                                        .color(color(&c.status)),
                                );
                                let tip = match &c.from {
                                    Some(f) => format!("{f} → {}", c.path),
                                    None if tracked => format!("{} (click to view diff)", c.path),
                                    None => c.path.clone(),
                                };
                                let lbl = ui
                                    .add(
                                        egui::Label::new(
                                            egui::RichText::new(&c.path)
                                                .font(FontId::monospace(12.0))
                                                .color(p.ink),
                                        )
                                        .truncate()
                                        .sense(
                                            if tracked {
                                                Sense::click()
                                            } else {
                                                Sense::hover()
                                            },
                                        ),
                                    )
                                    .on_hover_text(tip);
                                if tracked
                                    && lbl
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                {
                                    open_diff = Some((c.path.clone(), staged));
                                }
                                if r.changed() {
                                    toggle = Some((c.clone(), staged));
                                }
                            });
                        }
                    }
                });
                if let Some((path, staged)) = open_diff {
                    let p_clone = path.clone();
                    Self::job_async(
                        backend,
                        move |s| async move { s.git_diff(Some(p_clone), staged).await },
                        move |ws, _, r| match r {
                            Ok(diff) => ws.panels.git.diff_view = Some((path, staged, diff)),
                            Err(e) => ws.panels.git.error = Some(e),
                        },
                    );
                }
                if let Some((dpath, dstaged, dtext)) = self.panels.git.diff_view.clone() {
                    let mut close_diff = false;
                    section(ui, &mut |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!(
                                        "{} ({})",
                                        dpath,
                                        if dstaged { "staged" } else { "unstaged" }
                                    ))
                                    .font(FontId::new(12.0, theme::font::mono_500()))
                                    .color(p.ink),
                                )
                                .truncate(),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if Button::icon(icons::X, "Close diff")
                                        .kind(Kind::Ghost)
                                        .size(Size::Sm)
                                        .icon_size(13.0)
                                        .show_icon(ui, p)
                                        .clicked()
                                    {
                                        close_diff = true;
                                    }
                                    if Button::new("Expand")
                                        .with_icon(icons::EXTERNAL_LINK)
                                        .icon_size(12.0)
                                        .kind(Kind::Ghost)
                                        .size(Size::Sm)
                                        .show(ui, p)
                                        .on_hover_text("Open larger wrapped diff view")
                                        .clicked()
                                    {
                                        expand_diff = Some((dpath.clone(), dstaged, dtext.clone()));
                                    }
                                },
                            );
                        });
                        egui::Frame::new()
                            .fill(p.code_bg)
                            .stroke(Stroke::new(1.0, p.border))
                            .corner_radius(crate::theme::R_SM)
                            .inner_margin(Margin::same(6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                egui::ScrollArea::both()
                                    .id_salt("git-diff-view")
                                    .max_height(220.0)
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                        if dtext.trim().is_empty() {
                                            ui.label(
                                                egui::RichText::new("No text differences.")
                                                    .size(11.5)
                                                    .color(p.muted),
                                            );
                                        } else {
                                            for line in dtext.lines().take(500) {
                                                let col = if line.starts_with('+')
                                                    && !line.starts_with("+++")
                                                {
                                                    p.ok
                                                } else if line.starts_with('-')
                                                    && !line.starts_with("---")
                                                {
                                                    p.error
                                                } else if line.starts_with("@@") {
                                                    p.accent
                                                } else {
                                                    p.ink
                                                };
                                                ui.label(
                                                    egui::RichText::new(line)
                                                        .font(FontId::monospace(11.5))
                                                        .color(col),
                                                );
                                            }
                                        }
                                    });
                            });
                    });
                    if close_diff {
                        self.panels.git.diff_view = None;
                    }
                }
                if stage_all {
                    self.git_act(backend, settings, "Staging…", false, |s| async move {
                        s.git_stage_all().await.map(|_| None)
                    });
                }
                if let Some((c, staged)) = toggle {
                    self.git_act(backend, settings, "Updating…", false, move |s| async move {
                        if staged {
                            let mut paths = vec![c.path];
                            paths.extend(c.from);
                            s.git_unstage(paths).await.map(|_| None)
                        } else {
                            s.git_stage(vec![c.path]).await.map(|_| None)
                        }
                    });
                }
                // The commit box.
                let mut commit = false;
                let blocker = if repo.staged.is_empty() {
                    Some("Tick the files to include in the commit.")
                } else if self.panels.git.message.trim().is_empty() {
                    Some("Write a commit message.")
                } else {
                    None
                };
                // Nothing to commit: the box would only be an empty field and a disabled button.
                let nothing = !repo.dirty() && repo.untracked.is_empty() && repo.operation.is_none();
                if !nothing {
                section(ui, &mut |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let r = widgets::text_area(
                        ui,
                        p,
                        &mut self.panels.git.message,
                        "Commit message (Ctrl+Enter to commit)",
                        3,
                        !busy,
                    );
                    ui.ctx()
                        .accesskit_node_builder(r.id, |n| n.set_label("Commit message"));
                    if r.has_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command)
                        && blocker.is_none()
                    {
                        commit = true;
                    }
                    let label = if repo.staged.is_empty() {
                        "Commit".to_owned()
                    } else {
                        format!(
                            "Commit {} file{}",
                            repo.staged.len(),
                            if repo.staged.len() == 1 { "" } else { "s" }
                        )
                    };
                    let b = Button::new(&label)
                        .kind(Kind::Primary)
                        .enabled(blocker.is_none() && !busy)
                        .min_width(ui.available_width())
                        .show(ui, p);
                    let b = if let Some(t) = blocker {
                        b.on_disabled_hover_text(t)
                    } else {
                        b
                    };
                    if b.clicked() {
                        commit = true;
                    }
                });
                }
                if commit {
                    let message = std::mem::take(&mut self.panels.git.message);
                    self.panels.git.sent = Some(message.clone());
                    self.git_act(
                        backend,
                        settings,
                        "Committing…",
                        true,
                        move |s| async move {
                            s.git_commit(message)
                                .await
                                .map(|_| Some("Committed.".into()))
                        },
                    );
                }
                // Stashes & branch management.
                let mut stash_push: Option<Option<String>> = None;
                let mut stash_pop = false;
                let mut checkout_remote: Option<String> = None;
                let mut delete_branch: Option<String> = None;
                if dirty || !self.panels.git.stashes.is_empty() {
                    section(ui, &mut |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        egui::CollapsingHeader::new(
                            egui::RichText::new(format!("STASHES {}", self.panels.git.stashes.len()))
                                .font(FontId::new(11.0, theme::font::sans_600()))
                                .color(p.muted),
                        )
                        .id_salt("git-stashes")
                        .default_open(!self.panels.git.stashes.is_empty())
                        .show(ui, |ui| {
                            if dirty {
                                if let Some(mut msg) = self.panels.git.stash_msg.clone() {
                                    let mut go = false;
                                    let mut cancel = false;
                                    ui.horizontal(|ui| {
                                        let w = (ui.available_width() - 80.0).max(80.0);
                                        ui.allocate_ui(vec2(w, 28.0), |ui| {
                                            let r = widgets::text_input(
                                                ui,
                                                p,
                                                &mut msg,
                                                "Optional message",
                                                false,
                                            );
                                            if r.lost_focus()
                                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                            {
                                                go = true;
                                            }
                                            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                                cancel = true;
                                            }
                                        });
                                        if Button::new("Stash")
                                            .kind(Kind::Primary)
                                            .size(Size::Sm)
                                            .enabled(!busy)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            go = true;
                                        }
                                    });
                                    if cancel {
                                        self.panels.git.stash_msg = None;
                                    } else if go {
                                        self.panels.git.stash_msg = None;
                                        let m = msg.trim();
                                        stash_push = Some((!m.is_empty()).then(|| m.to_owned()));
                                    } else {
                                        self.panels.git.stash_msg = Some(msg);
                                    }
                                } else if Button::new("Stash changes")
                                    .size(Size::Sm)
                                    .enabled(!busy)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    self.panels.git.stash_msg = Some(String::new());
                                }
                            }
                            for (i, entry) in self.panels.git.stashes.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(entry)
                                                .font(FontId::monospace(11.5))
                                                .color(p.ink),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(entry);
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if i == 0
                                                && Button::new("Pop")
                                                    .kind(Kind::Ghost)
                                                    .size(Size::Sm)
                                                    .enabled(!busy)
                                                    .show(ui, p)
                                                    .clicked()
                                            {
                                                stash_pop = true;
                                            }
                                        },
                                    );
                                });
                            }
                        });
                    });
                }
                let other_local: Vec<String> = self
                    .panels.git
                    .branches
                    .iter()
                    .filter(|b| repo.branch.as_deref() != Some(b.as_str()))
                    .cloned()
                    .collect();
                if !other_local.is_empty() || !self.panels.git.remote_branches.is_empty() {
                    section(ui, &mut |ui| {
                        egui::CollapsingHeader::new(
                            egui::RichText::new("BRANCHES")
                                .font(FontId::new(11.0, theme::font::sans_600()))
                                .color(p.muted),
                        )
                        .id_salt("git-branches")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            for b in &other_local {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(b)
                                                .font(FontId::monospace(12.0))
                                                .color(p.ink),
                                        )
                                        .truncate(),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if self.panels.git.confirm_delete_branch.as_deref()
                                                == Some(b.as_str())
                                            {
                                                if Button::new("Cancel")
                                                    .kind(Kind::Ghost)
                                                    .size(Size::Sm)
                                                    .show(ui, p)
                                                    .clicked()
                                                {
                                                    self.panels.git.confirm_delete_branch = None;
                                                }
                                                if Button::new("Delete")
                                                    .kind(Kind::Danger)
                                                    .size(Size::Sm)
                                                    .enabled(!busy)
                                                    .show(ui, p)
                                                    .clicked()
                                                {
                                                    self.panels.git.confirm_delete_branch = None;
                                                    delete_branch = Some(b.clone());
                                                }
                                            } else if Button::icon(
                                                icons::TRASH,
                                                &format!("Delete branch {b}"),
                                            )
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .icon_size(13.0)
                                            .enabled(!busy)
                                            .show_icon(ui, p)
                                            .on_hover_text("Delete merged branch")
                                            .clicked()
                                            {
                                                self.panels.git.confirm_delete_branch = Some(b.clone());
                                            }
                                        },
                                    );
                                });
                            }
                            if !self.panels.git.remote_branches.is_empty() {
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new("REMOTE")
                                        .font(FontId::new(10.5, theme::font::sans_600()))
                                        .color(p.muted),
                                );
                                for rb in &self.panels.git.remote_branches {
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(rb)
                                                    .font(FontId::monospace(12.0))
                                                    .color(p.muted),
                                            )
                                            .truncate(),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if Button::new("Checkout")
                                                    .kind(Kind::Ghost)
                                                    .size(Size::Sm)
                                                    .enabled(!busy)
                                                    .show(ui, p)
                                                    .clicked()
                                                {
                                                    checkout_remote = Some(rb.clone());
                                                }
                                            },
                                        );
                                    });
                                }
                            }
                        });
                    });
                }
                if let Some(msg) = stash_push {
                    let message = msg.unwrap_or_default();
                    self.git_act(backend, settings, "Stashing…", true, move |s| async move {
                        s.git_stash_push(message).await.map(Some)
                    });
                }
                if stash_pop {
                    self.git_act(backend, settings, "Applying stash…", true, |s| async move {
                        s.git_stash_pop().await.map(Some)
                    });
                }
                if let Some(rb) = checkout_remote {
                    self.git_act(
                        backend,
                        settings,
                        "Checking out…",
                        true,
                        move |s| async move { s.git_checkout_remote(rb).await.map(|_| None) },
                    );
                }
                if let Some(b) = delete_branch {
                    self.git_act(
                        backend,
                        settings,
                        "Deleting branch…",
                        false,
                        move |s| async move {
                            s.git_delete_branch(b)
                                .await
                                .map(|_| Some("Branch deleted.".into()))
                        },
                    );
                }
                // The latest commits.
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::CollapsingHeader::new(
                            egui::RichText::new(format!("HISTORY {}", self.panels.git.commits.len()))
                                .font(FontId::new(11.0, theme::font::sans_600()))
                                .color(p.muted),
                        )
                        .id_salt("git-log")
                        .default_open(true)
                        .show(ui, |ui| {
                            if self.panels.git.commits.is_empty() {
                                ui.label(
                                    egui::RichText::new("No commits yet.")
                                        .size(12.0)
                                        .color(p.muted),
                                );
                            }
                            for c in &self.panels.git.commits {
                                ui.add_space(5.0);
                                ui.add(
                                    egui::Label::new(egui::RichText::new(&c.subject).color(p.ink))
                                        .truncate(),
                                )
                                .on_hover_text(&c.subject);
                                let mut job = egui::text::LayoutJob::default();
                                job.append(
                                    &c.hash,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::monospace(11.0),
                                        color: p.muted,
                                        ..Default::default()
                                    },
                                );
                                job.append(
                                    &format!(" · {} · {}", c.author, c.date),
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(11.0),
                                        color: p.muted,
                                        ..Default::default()
                                    },
                                );
                                ui.label(job);
                                ui.add_space(2.0);
                                if Button::new("Diff PDF from here")
                                    .with_icon(icons::FILE_TEXT)
                                    .icon_size(12.0)
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .enabled(self.panels.history.busy.is_none())
                                    .show(ui, p)
                                    .clicked()
                                {
                                    diff_commit = Some((
                                        c.hash.clone(),
                                        format!("{} — {}", c.hash, c.subject),
                                    ));
                                }
                                ui.add_space(5.0);
                                let y = ui.cursor().top();
                                ui.painter().hline(
                                    ui.max_rect().x_range(),
                                    y,
                                    Stroke::new(1.0, p.border),
                                );
                            }
                        });
                    });
            });
        if let Some(tok) = overleaf_save_token {
            Self::job(
                backend,
                move |shell| shell.overleaf_set_token(tok),
                |ws, _, r| match r {
                    Ok(storage) => {
                        ws.panels.git.overleaf_token_status =
                            Some(lemmata_shell::overleaf::TokenStatus {
                                has_token: true,
                                storage: Some(storage),
                            });
                        let msg = match storage {
                            lemmata_shell::overleaf::TokenStorage::Keyring => {
                                "Overleaf token saved to keychain."
                            }
                            lemmata_shell::overleaf::TokenStorage::SessionMemory => {
                                "Overleaf token saved for this session only (no OS keychain available)."
                            }
                        };
                        ws.notice(msg, Tone::Ok);
                    }
                    Err(e) => ws.panels.git.error = Some(e),
                },
            );
        }
        if overleaf_clear_token {
            Self::job(
                backend,
                |shell| shell.overleaf_clear_token(),
                |ws, _, r| match r {
                    Ok(()) => {
                        ws.panels.git.overleaf_token_status =
                            Some(lemmata_shell::overleaf::TokenStatus {
                                has_token: false,
                                storage: None,
                            });
                        ws.notice("Overleaf token cleared.", Tone::Info);
                    }
                    Err(e) => ws.panels.git.error = Some(e),
                },
            );
        }
        if overleaf_switch_master {
            self.panels.git.overleaf_prompt = None;
            self.git_act(
                backend,
                settings,
                "Switching to master…",
                true,
                |shell| async move {
                    shell
                        .git_switch("master".into())
                        .await
                        .map(|_| Some("Switched to master.".into()))
                },
            );
        }
        if overleaf_abort_req {
            self.panels.git.overleaf_prompt = None;
            self.git_act(backend, settings, "Aborting sync…", true, |s| async move {
                s.overleaf_abort_sync().await.map(Some)
            });
        }
        if let Some(strategy) = overleaf_sync_req {
            self.run_overleaf_sync(backend, settings, strategy);
        }
        if let Some((path, line)) = open_conflict {
            self.goto(backend, &path, line);
        }
        if let Some(path) = stage_conflict {
            self.git_act(backend, settings, "Staging…", false, move |s| async move {
                s.git_stage(vec![path]).await.map(|_| None)
            });
        }
        if let Some(diff) = expand_diff {
            self.panels.git.expanded_diff = Some(diff);
        }
        if let Some((rev, label)) = diff_commit {
            self.run_latexdiff_git(
                backend,
                settings,
                rev,
                label,
                lemmata_history::DiffMode::Default,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Dirs, Settings};
    use std::time::{Duration, Instant};

    #[test]
    fn after_git_change_drops_deleted_tabs_reloads_viewers_and_preserves_inflight_config() {
        // BUG-077: after_git_change must route project_info through on_info (preserving in-flight
        // config writes) and call reload() for both open editors and open viewers (dropping
        // deleted tabs cleanly without DiskText errors).
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nOld\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("gone.tex"), "Will be deleted by git\n").unwrap();
        // Minimal valid 1x1 PNG -> will be replaced with 2x1 PNG to verify viewer reload.
        image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
            .save(proj.join("fig.png"))
            .unwrap();

        let dirs = Dirs {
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

        ws.open_file(&backend, "main.tex");
        ws.open_file(&backend, "gone.tex");
        ws.open_file(&backend, "fig.png");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ws.tabs.editors.contains_key("main.tex")
            || !ws.tabs.editors.contains_key("gone.tex")
            || !matches!(
                ws.tabs.viewers.get("fig.png"),
                Some(super::super::viewer::Viewer::Image { size: [1, 1], .. })
            )
        {
            assert!(Instant::now() < deadline, "timed out opening initial tabs");
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // Simulate git checkout/pull changes on disk while a config write is in flight.
        ws.config_writing = true;
        ws.info.config.draft = true;
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nFromGit\n\\end{document}\n",
        )
        .unwrap();
        std::fs::remove_file(proj.join("gone.tex")).unwrap();
        image::RgbaImage::from_pixel(2, 1, image::Rgba([0, 255, 0, 255]))
            .save(proj.join("fig.png"))
            .unwrap();
        ws.notices.clear();

        ws.after_git_change(&backend);
        let deadline = Instant::now() + Duration::from_secs(5);
        while ws.tabs.editors.contains_key("gone.tex")
            || !ws.tabs.editors["main.tex"].doc.text().contains("FromGit")
            || !matches!(
                ws.tabs.viewers.get("fig.png"),
                Some(super::super::viewer::Viewer::Image { size: [2, 1], .. })
            )
        {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for after_git_change"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Drain any trailing messages to confirm no error toast arrived for gone.tex.
        std::thread::sleep(Duration::from_millis(30));
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }

        assert!(
            !ws.tabs
                .list
                .contains(&crate::paths::FileKey::from("gone.tex")),
            "deleted tab must be closed cleanly"
        );
        assert!(
            ws.info.config.draft,
            "in-flight config write must not be clobbered by after_git_change"
        );
        assert!(
            !ws.notices.iter().any(|n| n.tone == Tone::Error),
            "unexpected error notice after git delete: {:?}",
            ws.notices.iter().map(|n| &n.text).collect::<Vec<_>>()
        );
    }

    #[test]
    fn comment_ranges_builds_comment_marks_for_unresolved_threads() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nAlpha beta gamma\n\\end{document}\n",
        )
        .unwrap();
        let dirs = Dirs {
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
        ws.tabs.editors.insert(
            "main.tex".into(),
            crate::editor::view::Editor::new("Alpha beta gamma\n", true),
        );
        ws.panels.comments.active = Some("t1".into());
        ws.panels.comments.threads = vec![
            review::Thread {
                id: "t1".into(),
                file: "main.tex".into(),
                line: 1,
                quote: "Alpha".into(),
                body: "open active".into(),
                created: 1.0,
                resolved: false,
                author: None,
                replies: vec![],
            },
            review::Thread {
                id: "t2".into(),
                file: "main.tex".into(),
                line: 1,
                quote: "beta".into(),
                body: "open inactive".into(),
                created: 2.0,
                resolved: false,
                author: None,
                replies: vec![],
            },
            review::Thread {
                id: "t3".into(),
                file: "main.tex".into(),
                line: 1,
                quote: "gamma".into(),
                body: "resolved".into(),
                created: 3.0,
                resolved: true,
                author: None,
                replies: vec![],
            },
        ];
        let marks = ws.comment_ranges("main.tex");
        assert_eq!(marks.len(), 2);
        assert_eq!(
            (
                marks[0].id.as_str(),
                marks[0].from,
                marks[0].to,
                marks[0].active
            ),
            ("t1", 0, 5, true)
        );
        assert_eq!(
            (
                marks[1].id.as_str(),
                marks[1].from,
                marks[1].to,
                marks[1].active
            ),
            ("t2", 6, 10, false)
        );
    }

    #[test]
    fn ov10_bug168_per_thread_comments_migration_and_multi_action_in_place() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(proj.join(".lemmata")).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nAlpha beta\n\\end{document}\n",
        )
        .unwrap();
        // Legacy `.lemmata/comments.json` with one valid thread -> migrates cleanly to `.migrated`.
        let legacy_json = serde_json::json!({
            "version": 1,
            "threads": [{
                "id": "t1",
                "file": "main.tex",
                "line": 3,
                "quote": "Alpha",
                "body": "Check wording",
                "created": 100.0,
                "resolved": false,
                "replies": []
            }]
        });
        std::fs::write(
            proj.join(review::LEGACY_FILE),
            serde_json::to_string_pretty(&legacy_json).unwrap(),
        )
        .unwrap();

        let dirs = Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = Settings::default();

        let deadline = Instant::now() + Duration::from_secs(5);
        while ws.panels.comments.threads.is_empty() {
            assert!(
                Instant::now() < deadline,
                "timed out loading legacy comments"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(proj.join(review::COMMENTS_DIR).join("t1.json").exists());
        assert!(!proj.join(review::LEGACY_FILE).exists());
        assert!(proj.join(review::MIGRATED_FILE).exists());

        // BUG-168: two mutations on the same thread in one frame (Reply + Resolve) must both stick.
        ws.panels.comments.author = Some("Ada".into());
        ws.apply_review_actions(
            &ctx,
            &backend,
            vec![
                review::Action::Reply("t1".into(), "Fixed".into()),
                review::Action::Resolve("t1".into(), true),
            ],
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while ws.panels.comments.saving || !ws.panels.comments.pending_ops.is_empty() {
            assert!(
                Instant::now() < deadline,
                "timed out saving per-thread update"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ws.panels.comments.threads.len(), 1);
        assert!(ws.panels.comments.threads[0].resolved);
        assert_eq!(ws.panels.comments.threads[0].replies.len(), 1);
        assert_eq!(ws.panels.comments.threads[0].replies[0].body, "Fixed");
        assert_eq!(
            ws.panels.comments.threads[0].replies[0].author.as_deref(),
            Some("Ada")
        );
        let disk_raw =
            std::fs::read_to_string(proj.join(review::COMMENTS_DIR).join("t1.json")).unwrap();
        let disk_thread: review::Thread = serde_json::from_str(&disk_raw).unwrap();
        assert!(disk_thread.resolved);
        assert_eq!(disk_thread.replies.len(), 1);

        // Deleting removes `.lemmata/comments/t1.json`.
        ws.apply_review_actions(&ctx, &backend, vec![review::Action::Delete("t1".into())]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while ws.panels.comments.saving || !ws.panels.comments.pending_ops.is_empty() {
            assert!(Instant::now() < deadline, "timed out deleting thread file");
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ws.panels.comments.threads.is_empty());
        assert!(!proj.join(review::COMMENTS_DIR).join("t1.json").exists());

        // Damaged legacy file (`skipped == true`) must NOT be renamed to `.migrated`.
        let proj2 = tmp.path().join("damaged");
        std::fs::create_dir_all(proj2.join(".lemmata")).unwrap();
        std::fs::write(
            proj2.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let damaged_legacy = serde_json::json!({
            "version": 1,
            "threads": [
                {"id": "ok1", "file": "main.tex", "line": 1, "quote": "", "body": "ok", "created": 1.0, "resolved": false, "replies": []},
                {"missing_id": true}
            ]
        });
        std::fs::write(
            proj2.join(review::LEGACY_FILE),
            serde_json::to_string_pretty(&damaged_legacy).unwrap(),
        )
        .unwrap();
        let project2 = backend.next_project();
        let analysis2 = backend
            .shell
            .open_project(project2, proj2.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws2 = Workspace::open(analysis2, &dirs, &backend, true, project2, true);
        let deadline = Instant::now() + Duration::from_secs(5);
        while ws2.panels.comments.generation == 0 {
            assert!(
                Instant::now() < deadline,
                "timed out loading damaged legacy comments"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws2.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ws2.panels.comments.broken.is_some());
        assert!(
            proj2.join(review::LEGACY_FILE).exists(),
            "damaged legacy comments.json must never be renamed/removed"
        );
        assert!(!proj2.join(review::MIGRATED_FILE).exists());
    }

    #[test]
    fn ov4_ov5_git_panel_conflicts_expanded_diff_and_overleaf_prompts() {
        use egui_kittest::kittest::Queryable;
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let dirs = Dirs {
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

        let status = lemmata_git::Status {
            branch: Some("master".into()),
            upstream: Some("origin/master".into()),
            ahead: 0,
            behind: 0,
            has_commits: true,
            operation: Some("rebase".into()),
            staged: vec![],
            unstaged: vec![],
            untracked: vec![],
            conflicted: vec![
                lemmata_git::FileChange {
                    path: "main.tex".into(),
                    status: "U".into(),
                    from: None,
                },
                lemmata_git::FileChange {
                    path: "clean.tex".into(),
                    status: "U".into(),
                    from: None,
                },
            ],
        };
        ws.panels.git.overview = Some(lemmata_git::Overview::Repo(Box::new(status)));
        ws.panels.git.branches = vec!["master".into()];
        ws.panels.git.origin_url = Some("https://git.overleaf.com/5f9a1b2c3d4e5f6a7b8c9d0e".into());
        ws.panels.git.overleaf_token_status = Some(lemmata_shell::overleaf::TokenStatus {
            has_token: true,
            storage: Some(lemmata_shell::overleaf::TokenStorage::Keyring),
        });
        ws.panels.git.diff_view = Some((
            "main.tex".into(),
            false,
            "@@ -1,2 +1,2 @@\n-old\n+new\n".into(),
        ));
        ws.panels.git.commits = vec![lemmata_git::Commit {
            hash: "abc1234".into(),
            subject: "First draft".into(),
            author: "Ada".into(),
            date: "today".into(),
        }];
        ws.tabs.editors.insert(
            "main.tex".into(),
            crate::editor::view::Editor::new("<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x\n", true),
        );
        ws.tabs.editors.insert(
            "clean.tex".into(),
            crate::editor::view::Editor::new("resolved text\n", true),
        );
        assert_eq!(ws.git_operation().as_deref(), Some("rebase"));

        let p = theme::LIGHT;
        let mut h = crate::testing::cpu_harness_state(
            [360.0, 900.0],
            p,
            move |ui, (ws, backend, settings): &mut (Workspace, Backend, Settings)| {
                ws.git_panel(ui, &p, backend, settings);
                ws.show_git_overlays(ui.ctx(), &p, backend);
            },
            (ws, backend, Settings::default()),
        );
        h.run_steps(3);

        // Overleaf card, conflict counts, Stage button for 0-conflict file, Expand diff, and commit diff.
        assert!(h.query_by_label("Sync with Overleaf").is_some());
        assert!(h.query_by_label("Stage").is_some());
        assert!(h.query_by_label("Expand").is_some());
        assert!(h.query_by_label("Diff PDF from here").is_some());

        // Clicking Expand opens the wrapped diff modal rendered by show_git_overlays.
        h.get_by_label("Expand").click();
        h.run_steps(3);
        assert!(h.state().0.panels.git.expanded_diff.is_some());
        h.get_all_by_label("Close")
            .next()
            .expect("Close button on expanded diff modal")
            .click();
        h.run_steps(2);
        assert!(h.state().0.panels.git.expanded_diff.is_none());

        // Guided Overleaf sync outcomes render their recovery actions cleanly.
        {
            let (ws, backend, _) = h.state_mut();
            ws.apply_overleaf_sync_outcome(
                backend,
                lemmata_shell::overleaf::SyncOutcome::WrongBranch {
                    branch: Some("feature".into()),
                },
            );
        }
        h.run_steps(2);
        assert!(h.query_by_label("Switch to master").is_some());

        {
            let (ws, backend, _) = h.state_mut();
            ws.apply_overleaf_sync_outcome(
                backend,
                lemmata_shell::overleaf::SyncOutcome::DirtyTree {
                    staged: 1,
                    unstaged: 2,
                    untracked: 0,
                },
            );
        }
        h.run_steps(2);
        assert!(h.query_by_label("Commit & sync").is_some());
        assert!(h.query_by_label("Stash, sync & restore").is_some());

        {
            let (ws, backend, _) = h.state_mut();
            ws.apply_overleaf_sync_outcome(
                backend,
                lemmata_shell::overleaf::SyncOutcome::Conflicts {
                    conflicted: vec!["main.tex".into()],
                    operation: Some("rebase".into()),
                    stash_pending: true,
                },
            );
        }
        h.run_steps(2);
        assert!(h.query_by_label("Abort sync").is_some());

        // Stash-pop conflicts have `operation: None`, so `Abort sync` must be hidden.
        {
            let (ws, backend, _) = h.state_mut();
            ws.apply_overleaf_sync_outcome(
                backend,
                lemmata_shell::overleaf::SyncOutcome::Conflicts {
                    conflicted: vec!["main.tex".into()],
                    operation: None,
                    stash_pending: true,
                },
            );
        }
        h.run_steps(2);
        assert!(h.query_by_label("Abort sync").is_none());
    }

    #[test]
    fn wf7_add_comment_with_quote_opens_comments_jumps_and_prefills_quote() {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nLine 3\nLine 4\nLine 5\nTheorem statement.\n\\end{document}\n",
        )
        .unwrap();
        let dirs = Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx.clone(), &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        ws.focus_mode = true;
        ws.panels.side_panel = SidePanel::Files;

        // With selected PDF quote: opens Comments, jumps to line 6, prefills trimmed quote.
        ws.add_comment_with_quote(
            &backend,
            "main.tex".into(),
            6,
            "  Theorem statement.  ".into(),
        );
        assert_eq!(ws.panels.side_panel, SidePanel::Comments);
        assert!(!ws.focus_mode);
        assert!(ws.panels.comments.want_sidebar);
        assert_eq!(ws.tabs.active.as_deref(), Some("main.tex"));
        assert_eq!(
            ws.panels.comments.draft,
            Some(("main.tex".into(), 6, "Theorem statement.".into()))
        );

        // Submitting the draft creates a Thread carrying the PDF quote.
        ws.apply_review_actions(
            &ctx,
            &backend,
            vec![review::Action::Add("Tighten proof hypothesis".into())],
        );
        assert_eq!(ws.panels.comments.threads.len(), 1);
        assert_eq!(ws.panels.comments.threads[0].file, "main.tex");
        assert_eq!(ws.panels.comments.threads[0].line, 6);
        assert_eq!(ws.panels.comments.threads[0].quote, "Theorem statement.");
        assert_eq!(
            ws.panels.comments.threads[0].body,
            "Tighten proof hypothesis"
        );

        // Empty quote creates a whole-line draft (empty quote string).
        ws.add_comment_with_quote(&backend, "main.tex".into(), 4, "   ".into());
        assert_eq!(
            ws.panels.comments.draft,
            Some(("main.tex".into(), 4, String::new()))
        );
    }
}
