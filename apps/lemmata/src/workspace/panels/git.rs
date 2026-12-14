use super::{SidePanel, side_head};
use crate::backend::Backend;
use crate::icons;
use crate::panels::conflicts;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, ChipTone, Kind, Size};
use crate::workspace::{Tone, Workspace};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Margin, Sense, Stroke, StrokeKind, Ui, vec2,
};
use std::collections::HashMap;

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
    pub(super) sent: Option<String>,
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
pub(super) fn resolve_git_user_name(root: &std::path::Path, trusted: bool) -> Option<String> {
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
pub(super) fn password_input(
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
    pub(in crate::workspace) fn git_operation(&self) -> Option<String> {
        match &self.panels.git.overview {
            Some(lemmata_git::Overview::Repo(repo)) => repo.operation.clone(),
            _ => None,
        }
    }

    /// Renders Git panel modal overlays such as the expanded wrapped diff viewer (`OV-4`).
    pub(in crate::workspace) fn show_git_overlays(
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

    pub(super) fn apply_overleaf_sync_outcome(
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

    pub(super) fn run_overleaf_sync(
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
    pub(super) fn git_act<F, Fut>(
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
    pub(super) fn after_git_change(&mut self, backend: &Backend) {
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
    pub(super) fn git_panel(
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

    pub(super) fn git_repo(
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
