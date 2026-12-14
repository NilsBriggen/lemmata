use super::SidePanel;
use super::git::resolve_git_user_name;
use crate::backend::Backend;
use crate::panels::review;
use crate::paths::FileKey;
use crate::theme::Palette;
use crate::workspace::{Tone, Workspace, tree};
use eframe::egui::{self, Ui};
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) enum CommentOp {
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
    pub(in crate::workspace) want_sidebar: bool,
    /// Serialized per-thread disk write/delete queue so earlier writes never overtake newer ones.
    pub(super) saving: bool,
    pub(super) pending_ops: VecDeque<CommentOp>,
}

impl Workspace {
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
    pub(in crate::workspace) fn import_threads(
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

    pub(super) fn enqueue_comment_op(&mut self, backend: &Backend, op: CommentOp) {
        let id = op.id().to_owned();
        self.panels
            .comments
            .pending_ops
            .retain(|prev| prev.id() != id);
        self.panels.comments.pending_ops.push_back(op);
        self.drain_comment_ops(backend);
    }

    pub(super) fn drain_comment_ops(&mut self, backend: &Backend) {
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
    pub(in crate::workspace) fn save_comments(
        &mut self,
        backend: &Backend,
        threads: Vec<review::Thread>,
    ) {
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
    pub(in crate::workspace) fn add_comment_with_quote(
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

    pub(super) fn apply_review_actions(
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
                review::Action::ReplyResolve(id, body) => {
                    let author = self.panels.comments.author.clone();
                    if review::reply_and_resolve(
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
                            crate::workspace::Notice::new(
                                "Trust this project in Project settings to share comments in Git.",
                                Tone::Error,
                            )
                            .action(crate::workspace::NoticeAction::ProjectSettings),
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

    pub(super) fn review_panel(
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
            self.panels.comments.author.as_deref(),
        );
        self.apply_review_actions(ui.ctx(), backend, actions);
    }
}
