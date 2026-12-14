use super::{ConflictFileInfo, OverleafPrompt, password_input};
use crate::icons;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, ChipTone, Kind, Size};
use crate::workspace::Workspace;
use eframe::egui::{self, FontId, Ui, vec2};
use std::collections::HashMap;

/// The Git panel's card around a group of controls (`git_repo` builds it from the palette).
pub(super) trait Section: Fn(&mut Ui, &mut dyn FnMut(&mut Ui)) {}
impl<F: Fn(&mut Ui, &mut dyn FnMut(&mut Ui))> Section for F {}

/// What the Overleaf controls asked for in one frame; the Git panel acts on it after drawing.
#[derive(Default)]
pub(super) struct OverleafIntents {
    pub(super) sync: Option<lemmata_shell::overleaf::SyncStrategy>,
    pub(super) abort: bool,
    pub(super) switch_master: bool,
    pub(super) save_token: Option<String>,
    pub(super) clear_token: bool,
}

impl Workspace {
    /// Overleaf Git bridge controls: token status, inline token editor & guided sync (`OV-5`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn git_overleaf_section(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        repo: &lemmata_git::Status,
        busy: bool,
        conflicted_meta: &HashMap<String, ConflictFileInfo>,
        section: &dyn Section,
        intents: &mut OverleafIntents,
        open_conflict: &mut Option<(String, usize)>,
    ) {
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
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, tone) = match &token_status {
                        Some(st) if st.has_token => match st.storage {
                            Some(lemmata_shell::overleaf::TokenStorage::Keyring) => {
                                ("Keyring", ChipTone::Ok)
                            }
                            Some(lemmata_shell::overleaf::TokenStorage::SessionMemory) => {
                                ("Session only", ChipTone::Warn)
                            }
                            None => ("Saved", ChipTone::Ok),
                        },
                        Some(_) => ("Not set", ChipTone::Error),
                        None => ("Checking…", ChipTone::Neutral),
                    };
                    widgets::chip(ui, p, None, label, tone);
                });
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
                    sync_btn
                        .on_disabled_hover_text("Add your Overleaf Git authentication token first.")
                } else {
                    sync_btn
                };
                if sync_btn.clicked() {
                    intents.sync = Some(lemmata_shell::overleaf::SyncStrategy::Auto);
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
                        intents.clear_token = true;
                    }
                }
            });
            if let Some(mut tok) = token_input.take() {
                let mut save_tok = false;
                let mut cancel_tok = false;
                let r = password_input(ui, p, &mut tok, "Overleaf Git authentication token", !busy);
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
                    intents.save_token = Some(tok);
                } else if !cancel_tok {
                    token_input = Some(tok);
                }
            }
            if let Some(active_prompt) = prompt.take() {
                let mut keep_prompt = Some(active_prompt);
                match keep_prompt.as_mut() {
                    Some(OverleafPrompt::WrongBranch { branch }) => {
                        let current = branch.as_deref().unwrap_or("detached HEAD");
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
                                intents.switch_master = true;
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
                                intents.sync =
                                    Some(lemmata_shell::overleaf::SyncStrategy::StashAndSync);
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
                            intents.sync =
                                Some(lemmata_shell::overleaf::SyncStrategy::CommitAndSync(msg));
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
                                msg.push_str(" Aborting will restore your stashed local changes.");
                            }
                            msg
                        } else {
                            "Restoring your stashed local changes paused with conflicts. Resolve the conflict markers and stage each file."
                                            .to_owned()
                        };
                        ui.add(
                            egui::Label::new(egui::RichText::new(msg).size(12.0).color(p.error))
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
                                    *open_conflict = Some((path.clone(), line));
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
                                    intents.abort = true;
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
}
