//! Share for review: the Share dialog, the active share's popover and the jobs behind them.
//!
//! The cryptography and the relay calls are in `lemmata-relay`; this is the interface around it.
//! A share's record (key, owner token, revision, expiry) lives in `Settings::shares`, keyed by
//! project; jobs finish on the interface thread as [`Effect`]s that `share_ui` applies to the
//! settings, because a job has no settings to hand.

use super::*;
use crate::panels::review;
use lemmata_relay::{Client, Comment, Expiry, ShareRecord, workflow};

/// What a job is doing for the popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Updating,
    Syncing,
    Revoking,
}

impl Busy {
    fn label(self) -> &'static str {
        match self {
            Self::Updating => "Encrypting and uploading…",
            Self::Syncing => "Fetching comments…",
            Self::Revoking => "Revoking…",
        }
    }
}

/// A finished job's change to the settings (or the clipboard).
#[derive(Debug)]
pub enum Effect {
    /// Remember this record as the project's share (created or updated).
    Set(Box<ShareRecord>),
    /// The share is gone (revoked, or the relay says it expired).
    Clear,
    /// Comments were imported: remember which, and where the next sync starts.
    Imported {
        share_id: String,
        ids: Vec<String>,
        cursor: Option<String>,
    },
    CopyLink(String),
}

/// The "Create share" dialog.
#[derive(Default)]
pub struct CreateDialog {
    pub expiry: Expiry,
    pub password: String,
    pub busy: bool,
    pub error: Option<String>,
    /// Set once the link exists: the dialog then says so instead of asking.
    pub done: Option<Done>,
}

pub struct Done {
    pub link: String,
    /// The PDF was older than the latest edits when it was shared.
    pub stale: bool,
}

#[derive(Default)]
pub struct ShareUi {
    pub create: Option<CreateDialog>,
    /// The popover of the active share, anchored under this rectangle (the Share button).
    pub popover: Option<Rect>,
    pub busy: Option<Busy>,
    /// The last result for the popover: text, and whether it is an error.
    pub message: Option<(String, bool)>,
    pub confirm_revoke: bool,
    pub effects: Vec<Effect>,
    copied_at: Option<f64>,
}

/// A sync's result: the share, what was pulled, and where SyncTeX put each new comment.
type SyncResult = Result<(ShareRecord, workflow::Pulled, Vec<Option<(String, usize)>>), String>;

const NO_PDF: &str = "There is no PDF yet. Compile the document first.";

impl Workspace {
    /// The Share button was pressed: the popover when this project has a share, else the dialog.
    pub fn open_share(&mut self, settings: &Settings, anchor: Rect) {
        if !settings.share_enabled {
            return;
        }
        if settings.share_of(&self.root).is_some() {
            self.share.popover = if self.share.popover.is_some() {
                None
            } else {
                Some(anchor)
            };
            self.share.confirm_revoke = false;
            self.share.message = None;
        } else {
            self.share.create = Some(CreateDialog::default());
        }
    }

    /// Draws the share dialog and popover, and applies finished jobs. True when the settings
    /// changed and must be saved.
    pub fn share_ui(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        let changed = self.apply_share_effects(ctx, settings);
        if !settings.share_enabled {
            self.share.create = None;
            self.share.popover = None;
        }
        self.create_dialog(ctx, p, backend, settings);
        self.share_popover(ctx, p, backend, settings);
        changed
    }

    fn apply_share_effects(&mut self, ctx: &egui::Context, settings: &mut Settings) -> bool {
        let mut changed = false;
        for effect in std::mem::take(&mut self.share.effects) {
            match effect {
                Effect::Set(record) => {
                    settings.set_share(&self.root, *record);
                    changed = true;
                }
                Effect::Clear => {
                    changed |= settings.clear_share(&self.root).is_some();
                    self.share.popover = None;
                    self.share.confirm_revoke = false;
                }
                Effect::Imported {
                    share_id,
                    ids,
                    cursor,
                } => {
                    let key = crate::store::trust_key(&self.root);
                    if let Some(r) = settings.shares.get_mut(&key)
                        && r.share_id == share_id
                    {
                        for id in ids {
                            if !r.imported.contains(&id) {
                                r.imported.push(id);
                            }
                        }
                        r.comment_cursor = cursor;
                        changed = true;
                    }
                }
                Effect::CopyLink(link) => {
                    ctx.copy_text(link);
                    self.share.copied_at = Some(ctx.input(|i| i.time));
                }
            }
        }
        changed
    }

    // ── Create ────────────────────────────────────────────────────────────────────────────────

    fn create_dialog(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) {
        let Some(mut d) = self.share.create.take() else {
            return;
        };
        let (mut create, mut close) = (false, false);
        let mut copy = None;
        // What the footer needs, so the body can borrow the dialog mutably.
        let (busy, done_link) = (d.busy, d.done.as_ref().map(|x| x.link.clone()));
        let is_done = done_link.is_some();
        let policy = lemmata_relay::privacy_url(&settings.relay_base());
        let r = widgets::modal_with(
            ctx,
            p,
            if is_done {
                "Link created"
            } else {
                "Share for review"
            },
            Some(if is_done {
                "The link is on your clipboard."
            } else {
                "Reviewers open an encrypted link in their browser, read the PDF and leave comments. No account needed."
            }),
            480.0,
            |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                if let Some(done) = &d.done {
                    egui::Frame::new()
                        .fill(p.surface_2)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(theme::R_MD)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&done.link)
                                        .font(FontId::monospace(11.5))
                                        .color(p.ink),
                                )
                                .wrap_mode(egui::TextWrapMode::Wrap)
                                .selectable(true),
                            );
                        });
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(NOTE_LINK_KEY).size(12.5).color(p.muted),
                        )
                        .wrap(),
                    );
                    if done.stale {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "The PDF is older than your latest edits. Compile, then use \"Update shared copy\" to refresh it under the same link.",
                                )
                                .size(12.5)
                                .color(p.warn),
                            )
                            .wrap(),
                        );
                    }
                    return;
                }
                widgets::field(ui, p, "Link expires after", |ui| {
                    let mut value = d.expiry.days().to_string();
                    let options: Vec<(String, &str)> = Expiry::ALL
                        .iter()
                        .map(|e| (e.days().to_string(), e.label()))
                        .collect();
                    let options: Vec<(&str, &str)> =
                        options.iter().map(|(v, l)| (v.as_str(), *l)).collect();
                    if widgets::select(ui, p, "Link expires after", &mut value, &options)
                        && let Some(e) = value.parse().ok().and_then(Expiry::from_days)
                    {
                        d.expiry = e;
                    }
                });
                widgets::field(ui, p, "Password (optional)", |ui| {
                    widgets::masked_input(
                        ui,
                        p,
                        &mut d.password,
                        "Reviewers type it to open the PDF",
                    );
                });
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "Your PDF is encrypted on this computer with AES-256-GCM before it is uploaded. The key lives only in the link, so the relay cannot read the PDF or the comments, and neither can anyone help you if the link is lost.",
                        )
                        .size(12.5)
                        .color(p.muted),
                    )
                    .wrap(),
                );
                if crate::screens::relay::link(ui, p, "Privacy policy").clicked() {
                    copy = Some(policy.clone());
                }
                if let Some(e) = &d.error {
                    ui.add(
                        egui::Label::new(egui::RichText::new(e).size(12.5).color(p.error)).wrap(),
                    );
                }
                if d.busy {
                    ui.label(
                        egui::RichText::new("Encrypting and uploading…")
                            .size(12.5)
                            .color(p.muted),
                    );
                }
            },
            Some(&mut |ui: &mut Ui| {
                if let Some(link) = &done_link {
                    if Button::new("Done")
                        .kind(Kind::Primary)
                        .show(ui, p)
                        .clicked()
                    {
                        close = true;
                    }
                    if Button::new("Copy link again")
                        .with_icon(icons::COPY)
                        .show(ui, p)
                        .clicked()
                    {
                        ui.ctx().copy_text(link.clone());
                    }
                    return;
                }
                if Button::new(if busy {
                    "Working…"
                } else {
                    "Encrypt & create link"
                })
                .kind(Kind::Primary)
                .with_icon(icons::LINK)
                .enabled(!busy)
                .show(ui, p)
                .clicked()
                {
                    create = true;
                }
                if Button::new("Cancel").enabled(!busy).show(ui, p).clicked() {
                    close = true;
                }
            }),
        );
        if let Some(url) = copy {
            self.spawn(backend, move |shell| Msg::Done(shell.open_url(url)));
        }
        if close || (r.closed && !d.busy) {
            return;
        }
        let want_create = create;
        let (expiry, password) = (d.expiry, d.password.clone());
        self.share.create = Some(d);
        if want_create {
            self.start_create(backend, settings, expiry, password);
        }
    }

    fn start_create(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        expiry: Expiry,
        password: String,
    ) {
        let Some(d) = &mut self.share.create else {
            return;
        };
        if d.busy {
            return;
        }
        if !self.pane.has_pdf() {
            d.error = Some(NO_PDF.into());
            return;
        }
        d.busy = true;
        d.error = None;
        let relay = settings.relay_base();
        self.after_saving(backend, settings, move |_ws, b| {
            Self::job_async(
                b,
                move |shell| async move {
                    let current = shell.pdf_is_current().unwrap_or(true);
                    let pdf = shell.read_pdf()?;
                    let password = (!password.is_empty()).then_some(password);
                    let new = tokio::task::spawn_blocking(move || {
                        workflow::encrypt_new(&pdf, password.as_deref(), expiry)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                    let client = Client::new(&relay).map_err(|e| e.to_string())?;
                    let record = workflow::upload_new(&client, &relay, new, expiry)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok::<_, String>((record, current))
                },
                |ws, _, result| ws.finish_create(result),
            );
        });
    }

    fn finish_create(&mut self, result: Result<(ShareRecord, bool), String>) {
        let Some(d) = &mut self.share.create else {
            // The dialog was closed while the upload ran: the share exists all the same, and the
            // popover is the way to reach it.
            if let Ok((record, _)) = result {
                self.share.effects.push(Effect::Set(Box::new(record)));
            }
            return;
        };
        d.busy = false;
        match result {
            Ok((record, stale)) => match record.link() {
                Ok(link) => {
                    d.done = Some(Done {
                        link: link.clone(),
                        stale,
                    });
                    self.share.effects.push(Effect::CopyLink(link));
                    self.share.effects.push(Effect::Set(Box::new(record)));
                }
                Err(e) => d.error = Some(e.to_string()),
            },
            Err(e) => d.error = Some(e),
        }
    }

    // ── The active share ─────────────────────────────────────────────────────────────────────

    fn share_popover(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) {
        let Some(anchor) = self.share.popover else {
            return;
        };
        let Some(record) = settings.share_of(&self.root).cloned() else {
            self.share.popover = None;
            return;
        };
        let now = lemmata_relay::now_secs();
        let busy = self.share.busy;
        let copied = self
            .share
            .copied_at
            .is_some_and(|t| ctx.input(|i| i.time) - t < 2.0);
        if copied {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        let message = self.share.message.clone();
        let confirm = self.share.confirm_revoke;
        let expired = record.is_expired(now);
        #[derive(Clone, Copy)]
        enum Act {
            Copy,
            Update,
            Sync,
            AskRevoke,
            Revoke,
            Keep,
        }
        let mut act = None;
        let area = egui::Area::new(egui::Id::unique("share-popover"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(anchor.right_bottom() + vec2(0.0, 6.0))
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(theme::R_LG)
                    .shadow(p.shadow_lg)
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(300.0);
                        ui.spacing_mut().item_spacing.y = 8.0;
                        ui.label(
                            egui::RichText::new("Shared for review")
                                .font(FontId::new(14.0, theme::font::sans_600()))
                                .color(p.ink),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(record.status(now))
                                    .size(12.5)
                                    .color(if expired { p.error } else { p.muted }),
                            )
                            .wrap(),
                        );
                        if record.has_password() {
                            ui.label(
                                egui::RichText::new("Reviewers need the password you set.")
                                    .size(12.0)
                                    .color(p.faint),
                            );
                        }
                        ui.add_space(2.0);
                        let free = busy.is_none();
                        let full = ui.available_width();
                        if confirm {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        "Revoke this link? The shared copy and every comment on the relay are deleted at once, and reviewers lose access.",
                                    )
                                    .size(12.5)
                                    .color(p.ink),
                                )
                                .wrap(),
                            );
                            ui.horizontal(|ui| {
                                if Button::new("Revoke link")
                                    .kind(Kind::Danger)
                                    .enabled(free)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    act = Some(Act::Revoke);
                                }
                                if Button::new("Keep it").show(ui, p).clicked() {
                                    act = Some(Act::Keep);
                                }
                            });
                        } else {
                            if Button::new(if copied { "Copied" } else { "Copy link" })
                                .min_width(full)
                                .with_icon(if copied { icons::CHECK } else { icons::COPY })
                                .show(ui, p)
                                .clicked()
                            {
                                act = Some(Act::Copy);
                            }
                            if Button::new("Update shared copy")
                                .min_width(full)
                                .kind(Kind::Primary)
                                .with_icon(icons::UPLOAD)
                                .enabled(free)
                                .show(ui, p)
                                .on_hover_text(
                                    "Re-encrypts the latest PDF and uploads it under the same link. The expiry starts over.",
                                )
                                .clicked()
                            {
                                act = Some(Act::Update);
                            }
                            if Button::new("Sync comments")
                                .min_width(full)
                                .with_icon(icons::MESSAGE_SQUARE)
                                .enabled(free)
                                .show(ui, p)
                                .on_hover_text(
                                    "Brings reviewers' comments into the Comments panel.",
                                )
                                .clicked()
                            {
                                act = Some(Act::Sync);
                            }
                            if Button::new("Revoke link")
                                .min_width(full)
                                .kind(Kind::Danger)
                                .with_icon(icons::TRASH)
                                .enabled(free)
                                .show(ui, p)
                                .clicked()
                            {
                                act = Some(Act::AskRevoke);
                            }
                        }
                        if let Some(b) = busy {
                            ui.label(egui::RichText::new(b.label()).size(12.5).color(p.muted));
                        } else if let Some((text, is_error)) = &message {
                            ui.add(
                                egui::Label::new(egui::RichText::new(text).size(12.5).color(
                                    if *is_error { p.error } else { p.ok },
                                ))
                                .wrap(),
                            );
                        }
                    });
            });
        // A click outside closes it (the Share button toggles it on its own).
        let rect = area.response.rect;
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|pos| !rect.contains(pos) && !anchor.contains(pos))
        });
        if clicked_outside
            || (!self.modal_open()
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)))
        {
            self.share.popover = None;
            self.share.confirm_revoke = false;
            return;
        }
        match act {
            None => {}
            Some(Act::Copy) => {
                if let Ok(link) = record.link() {
                    self.share.effects.push(Effect::CopyLink(link));
                }
            }
            Some(Act::Update) => self.start_update(backend, settings, record),
            Some(Act::Sync) => self.start_sync(backend, record),
            Some(Act::AskRevoke) => self.share.confirm_revoke = true,
            Some(Act::Keep) => self.share.confirm_revoke = false,
            Some(Act::Revoke) => self.start_revoke(backend, record),
        }
    }

    fn start_update(&mut self, backend: &Backend, settings: &Settings, record: ShareRecord) {
        if self.share.busy.is_some() {
            return;
        }
        if !self.pane.has_pdf() {
            self.share.message = Some((NO_PDF.into(), true));
            return;
        }
        self.share.busy = Some(Busy::Updating);
        self.share.message = None;
        self.after_saving(backend, settings, move |_ws, b| {
            Self::job_async(
                b,
                move |shell| async move {
                    let current = shell.pdf_is_current().unwrap_or(true);
                    let pdf = shell.read_pdf()?;
                    let rec = record.clone();
                    let upload =
                        tokio::task::spawn_blocking(move || workflow::encrypt_update(&rec, &pdf))
                            .await
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())?;
                    let client = Client::new(&record.relay_url).map_err(|e| e.to_string())?;
                    match workflow::upload_update(&client, &record, upload).await {
                        Ok(next) => Ok((next, current)),
                        Err(lemmata_relay::Error::Gone) => Err(GONE.to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                },
                |ws, _, result| ws.finish_update(result),
            );
        });
    }

    fn finish_update(&mut self, result: Result<(ShareRecord, bool), String>) {
        self.share.busy = None;
        self.share.message = Some(match result {
            Ok((record, current)) => {
                let text = if current {
                    format!(
                        "Updated: revision {}. The same link now shows this draft.",
                        record.revision
                    )
                } else {
                    format!(
                        "Updated to revision {}, but the PDF is older than your latest edits. Compile and update again.",
                        record.revision
                    )
                };
                self.share.effects.push(Effect::Set(Box::new(record)));
                (text, !current)
            }
            Err(e) => self.gone_or(e),
        });
    }

    fn start_sync(&mut self, backend: &Backend, record: ShareRecord) {
        if self.share.busy.is_some() {
            return;
        }
        self.share.busy = Some(Busy::Syncing);
        self.share.message = None;
        Self::job_async(
            backend,
            move |shell| async move {
                let client = Client::new(&record.relay_url).map_err(|e| e.to_string())?;
                let pulled = match workflow::pull_comments(&client, &record).await {
                    Ok(p) => p,
                    Err(lemmata_relay::Error::Gone) => return Err(GONE.to_owned()),
                    Err(e) => return Err(e.to_string()),
                };
                // Where each comment sits in the source: SyncTeX needs the PDF it was made from,
                // so a comment on an older revision may land a line or two off. The reviewer's
                // position is a fraction of the page, so the page sizes of the PDF turn it into
                // the points SyncTeX takes; without them the comment keeps its "[p. N]" fallback.
                let sizes = shell
                    .read_pdf()
                    .ok()
                    .and_then(crate::pdf::engine::page_sizes);
                let spots = spots_on_pages(&pulled.fresh, sizes.as_deref());
                let located = tokio::task::spawn_blocking(move || {
                    spots
                        .into_iter()
                        .map(|spot| {
                            let (page, x, y) = spot?;
                            shell
                                .synctex_backward(page, x, y)
                                .ok()
                                .flatten()
                                .filter(|hit| hit.inside_project)
                                .map(|hit| (hit.path, hit.line as usize))
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|e| e.to_string())?;
                Ok((record, pulled, located))
            },
            |ws, b, result| ws.finish_sync(b, result),
        );
    }

    fn finish_sync(&mut self, backend: &Backend, result: SyncResult) {
        self.share.busy = None;
        let (record, pulled, located) = match result {
            Ok(r) => r,
            Err(e) => {
                self.share.message = Some(self.gone_or(e));
                return;
            }
        };
        let fallback = self.info.main.clone();
        let now = crate::when::now_ms();
        let threads: Vec<review::Thread> = pulled
            .fresh
            .iter()
            .zip(located.iter().chain(std::iter::repeat(&None)))
            .filter_map(|(c, spot)| thread_for(c, spot.as_ref(), &fallback, record.revision, now))
            .collect();
        let added = self.import_threads(backend, threads);
        self.share.effects.push(Effect::Imported {
            share_id: record.share_id.clone(),
            ids: pulled.fresh.iter().map(|c| c.comment_id.clone()).collect(),
            cursor: pulled.cursor.clone(),
        });
        let mut text = match added {
            0 => "No new comments.".to_owned(),
            1 => "Imported 1 new comment into the Comments panel.".to_owned(),
            n => format!("Imported {n} new comments into the Comments panel."),
        };
        if pulled.rejected > 0 {
            text.push_str(&format!(
                " {} could not be decrypted and were left out.",
                pulled.rejected
            ));
        }
        self.share.message = Some((text, false));
    }

    fn start_revoke(&mut self, backend: &Backend, record: ShareRecord) {
        if self.share.busy.is_some() {
            return;
        }
        self.share.busy = Some(Busy::Revoking);
        self.share.confirm_revoke = false;
        self.share.message = None;
        Self::job_async(
            backend,
            move |_shell| async move {
                let client = Client::new(&record.relay_url).map_err(|e| e.to_string())?;
                client
                    .delete_share(&record.share_id, &record.owner_token)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(())
            },
            |ws, _, result| {
                ws.share.busy = None;
                match result {
                    Ok(()) => {
                        ws.share.effects.push(Effect::Clear);
                        ws.notice(
                            "The link is revoked: the shared copy and its comments are deleted from the relay.",
                            Tone::Ok,
                        );
                    }
                    // Kept, so it can be tried again: the share still exists.
                    Err(e) => ws.share.message = Some((e, true)),
                }
            },
        );
    }

    /// An error from a job, as the popover shows it. A share the relay no longer has is
    /// forgotten here too: there is nothing left to update or sync.
    fn gone_or(&mut self, error: String) -> (String, bool) {
        if error == GONE {
            self.share.effects.push(Effect::Clear);
            return (
                "This share has expired or was revoked. Create a new link to share again."
                    .to_owned(),
                true,
            );
        }
        (error, true)
    }
}

/// What `lemmata-relay` reports when the relay no longer has the share.
const GONE: &str = "This share no longer exists on the relay (it expired or was revoked).";

const NOTE_LINK_KEY: &str = "Anyone with this link can view and comment. The decryption key is inside the link: we cannot recover it, so keep it somewhere safe.";

/// Where SyncTeX should look for each comment: `(page, x, y)` in points from the page's top-left,
/// or `None` when the page size is unknown (then the thread names the page instead).
pub fn spots_on_pages(
    comments: &[Comment],
    sizes: Option<&[(f64, f64)]>,
) -> Vec<Option<(u32, f64, f64)>> {
    comments
        .iter()
        .map(|c| {
            let size = sizes.and_then(|s| s.get(c.page.checked_sub(1)? as usize).copied());
            let (x, y) = c.point_on(size)?;
            Some((c.page, x, y))
        })
        .collect()
}

/// The Comments-panel thread for a reviewer's comment. `spot` is where SyncTeX put it in the
/// source; without one the thread goes to the main file with the page named in its text.
pub fn thread_for(
    c: &Comment,
    spot: Option<&(String, usize)>,
    fallback_file: &str,
    current_revision: u32,
    now_ms: f64,
) -> Option<review::Thread> {
    let (file, line, located) = match spot.and_then(|(f, l)| Some((FileKey::parse(f)?, *l))) {
        Some((file, line)) => (file, line.max(1), true),
        None => (FileKey::parse(fallback_file)?, 1, false),
    };
    let mut tags = String::new();
    if !located {
        tags.push_str(&format!("[p. {}] ", c.page));
    }
    if c.revision > 0 && c.revision < current_revision {
        tags.push_str(&format!("[rev {}] ", c.revision));
    }
    Some(review::Thread {
        id: thread_id(&c.comment_id),
        file,
        line,
        quote: if located {
            c.quote.clone().unwrap_or_default()
        } else {
            String::new()
        },
        body: format!("{tags}{}", c.body),
        created: if c.created_ms > 0.0 {
            c.created_ms
        } else {
            now_ms
        },
        resolved: false,
        author: Some(if c.author.is_empty() {
            "Reviewer".to_owned()
        } else {
            c.author.clone()
        }),
        replies: Vec::new(),
    })
}

/// A thread id that is a valid file name (`^[A-Za-z0-9_-]{1,64}$`) and the same for the same
/// comment on every machine, so syncing from two computers cannot import it twice.
pub fn thread_id(comment_id: &str) -> String {
    let clean: String = comment_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(60)
        .collect();
    format!("rv-{clean}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Dirs;
    use egui_kittest::kittest::Queryable;
    use lemmata_relay::Key;

    fn comment(id: &str, rev: u32, page: u32) -> Comment {
        Comment {
            comment_id: id.into(),
            revision: rev,
            author: "Dr. Meier".into(),
            page,
            x: 0.5,
            y: 0.25,
            quote: Some("the proof is trivial".into()),
            body: "Please justify this step.".into(),
            created_ms: 1_760_000_000_000.0,
        }
    }

    #[test]
    fn spots_turn_page_fractions_into_points_of_that_page() {
        let comments = [comment("a", 1, 1), comment("b", 1, 2), comment("c", 1, 9)];
        // Page 1 is A4, page 2 is Letter; the comment on page 9 has no such page.
        let sizes = [(595.0, 842.0), (612.0, 792.0)];
        let spots = spots_on_pages(&comments, Some(&sizes));
        assert_eq!(
            spots[0],
            Some((1, 297.5, 210.5)),
            "0.5 is half the A4 width"
        );
        assert_eq!(spots[1], Some((2, 306.0, 198.0)), "half the Letter width");
        assert_eq!(spots[2], None, "no page 9: the comment keeps its page note");
        // No readable PDF: nothing to look up, so every comment falls back.
        assert_eq!(spots_on_pages(&comments, None), vec![None; 3]);
    }

    fn record() -> ShareRecord {
        ShareRecord {
            share_id: "Sh4re".into(),
            key: Key::from_bytes([5; 32]).to_base64url(),
            owner_token: "tok".into(),
            revision: 2,
            // Far in the future, so "Expires in N days" never reads "Expired" in this test.
            expires_at: lemmata_relay::now_secs() + 12 * 86_400 + 600,
            ttl_days: 14,
            relay_url: lemmata_relay::DEFAULT_RELAY_URL.into(),
            password_salt: None,
            effective_key: None,
            comment_cursor: None,
            imported: vec![],
        }
    }

    #[test]
    fn a_comment_found_by_synctex_lands_on_its_line_with_its_quote() {
        let spot = ("chapters/proof.tex".to_owned(), 42);
        let t = thread_for(&comment("c-1", 2, 3), Some(&spot), "main.tex", 2, 5.0).unwrap();
        assert_eq!((t.file.as_str(), t.line), ("chapters/proof.tex", 42));
        assert_eq!(t.quote, "the proof is trivial");
        assert_eq!(t.body, "Please justify this step.");
        assert_eq!(t.author.as_deref(), Some("Dr. Meier"));
        assert_eq!(t.created, 1_760_000_000_000.0);
        assert!(!t.resolved && t.replies.is_empty());
        assert!(review::valid_thread_id(&t.id), "{}", t.id);
    }

    #[test]
    fn a_comment_synctex_cannot_place_goes_to_the_main_file_naming_its_page() {
        let t = thread_for(&comment("c-2", 2, 7), None, "main.tex", 2, 5.0).unwrap();
        assert_eq!((t.file.as_str(), t.line), ("main.tex", 1));
        assert_eq!(t.body, "[p. 7] Please justify this step.");
        assert_eq!(
            t.quote, "",
            "a quote from the PDF is no anchor in the source"
        );
        // A hit that is no usable path is treated as no hit.
        let bad = ("../outside.tex".to_owned(), 3);
        assert_eq!(
            thread_for(&comment("c-2", 2, 7), Some(&bad), "main.tex", 2, 5.0)
                .unwrap()
                .line,
            1
        );
    }

    #[test]
    fn comments_on_an_older_revision_are_tagged_and_nameless_ones_are_reviewers() {
        let mut c = comment("c-3", 1, 1);
        c.author.clear();
        c.created_ms = 0.0;
        let spot = ("main.tex".to_owned(), 9);
        let t = thread_for(&c, Some(&spot), "main.tex", 3, 77.0).unwrap();
        assert_eq!(t.body, "[rev 1] Please justify this step.");
        assert_eq!(t.author.as_deref(), Some("Reviewer"));
        assert_eq!(t.created, 77.0, "no time from the browser: now");
        // Same revision: no tag.
        assert!(
            !thread_for(&comment("c", 3, 1), Some(&spot), "main.tex", 3, 0.0)
                .unwrap()
                .body
                .contains("[rev")
        );
    }

    #[test]
    fn thread_ids_are_safe_file_names_and_the_same_on_every_machine() {
        assert_eq!(thread_id("abc-123_X"), "rv-abc-123_X");
        assert_eq!(thread_id("../../etc/passwd"), "rv-------etc-passwd");
        let long = thread_id(&"x".repeat(200));
        assert!(review::valid_thread_id(&long) && long.len() <= 64);
        assert_eq!(thread_id("same"), thread_id("same"));
    }

    struct Fixture {
        ws: Workspace,
        backend: Backend,
        settings: Settings,
        _tmp: tempfile::TempDir,
    }

    fn fixture() -> Fixture {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHello.\n\\end{document}\n",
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
        let ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = Settings {
            share_enabled: true,
            ..Settings::default()
        };
        Fixture {
            ws,
            backend,
            settings,
            _tmp: tmp,
        }
    }

    fn anchor() -> Rect {
        Rect::from_min_size(pos2(700.0, 40.0), vec2(24.0, 24.0))
    }

    fn harness(f: Fixture) -> egui_kittest::Harness<'static, Fixture> {
        crate::testing::cpu_harness_state(
            [900.0, 700.0],
            theme::LIGHT,
            |ui, f: &mut Fixture| {
                f.ws.share_ui(ui.ctx(), &theme::LIGHT, &f.backend, &mut f.settings);
            },
            f,
        )
    }

    #[test]
    fn the_share_button_does_nothing_while_share_for_review_is_off() {
        let mut f = fixture();
        f.settings.share_enabled = false;
        f.ws.open_share(&f.settings, anchor());
        assert!(f.ws.share.create.is_none() && f.ws.share.popover.is_none());
    }

    #[test]
    fn a_project_without_a_share_opens_the_create_dialog_with_14_days() {
        let mut f = fixture();
        f.ws.open_share(&f.settings, anchor());
        assert!(f.ws.modal_open());
        assert_eq!(f.ws.share.create.as_ref().unwrap().expiry.days(), 14);
        let mut h = harness(f);
        h.run_steps(3);
        assert!(h.query_all_by_label("Share for review").next().is_some());
        assert!(h.query_by_label("Encrypt & create link").is_some());
        assert!(h.query_by_label("Link expires after").is_some());
        // The password is optional and starts empty.
        assert!(
            h.state()
                .ws
                .share
                .create
                .as_ref()
                .unwrap()
                .password
                .is_empty()
        );
    }

    #[test]
    fn creating_without_a_pdf_says_so_and_sends_nothing() {
        let mut f = fixture();
        f.ws.open_share(&f.settings, anchor());
        let mut h = harness(f);
        h.run_steps(3);
        h.get_by_label("Encrypt & create link").click();
        h.run_steps(3);
        let d = h.state().ws.share.create.as_ref().unwrap();
        assert!(!d.busy, "no job was started");
        assert_eq!(
            d.error.as_deref(),
            Some("There is no PDF yet. Compile the document first.")
        );
        assert!(h.query_by_label_contains("no PDF yet").is_some());
    }

    #[test]
    fn a_finished_create_copies_the_link_and_remembers_the_share() {
        let mut f = fixture();
        f.ws.open_share(&f.settings, anchor());
        let rec = record();
        let link = rec.link().unwrap();
        f.ws.share.create.as_mut().unwrap().busy = true;
        f.ws.finish_create(Ok((rec.clone(), false)));
        let d = f.ws.share.create.as_ref().unwrap();
        assert!(!d.busy);
        assert_eq!(d.done.as_ref().unwrap().link, link);
        let mut h = harness(f);
        h.run_steps(3);
        assert!(h.query_all_by_label("Link created").next().is_some());
        assert!(
            h.query_by_label_contains("decryption key is inside the link")
                .is_some()
        );
        let f = h.state();
        assert_eq!(
            f.settings.share_of(&f.ws.root),
            Some(&rec),
            "stored with its key and token"
        );
        assert!(f.ws.share.effects.is_empty(), "effects were applied");
        assert!(h.query_by_label("Done").is_some());
    }

    #[test]
    fn a_failed_create_keeps_the_dialog_open_with_the_reason() {
        let mut f = fixture();
        f.ws.open_share(&f.settings, anchor());
        f.ws.finish_create(Err("The relay said 429: slow down".into()));
        let d = f.ws.share.create.as_ref().unwrap();
        assert_eq!(d.error.as_deref(), Some("The relay said 429: slow down"));
        assert!(d.done.is_none());
        assert!(f.ws.share.effects.is_empty());
    }

    #[test]
    fn the_active_share_popover_shows_status_and_the_four_actions() {
        let mut f = fixture();
        f.settings.set_share(f.ws.root.clone(), record());
        f.ws.open_share(&f.settings, anchor());
        assert!(f.ws.share.popover.is_some() && f.ws.share.create.is_none());
        let mut h = harness(f);
        h.run_steps(3);
        assert!(h.query_by_label("Shared for review").is_some());
        assert!(
            h.query_by_label("Revision 2 · Expires in 13 days")
                .is_some()
        );
        for action in [
            "Copy link",
            "Update shared copy",
            "Sync comments",
            "Revoke link",
        ] {
            assert!(h.query_by_label(action).is_some(), "{action} missing");
        }
    }

    #[test]
    fn revoking_asks_first_and_can_be_called_off() {
        let mut f = fixture();
        f.settings.set_share(f.ws.root.clone(), record());
        f.ws.open_share(&f.settings, anchor());
        let mut h = harness(f);
        h.run_steps(3);
        h.get_by_label("Revoke link").click();
        h.run_steps(3);
        assert!(h.state().ws.share.confirm_revoke);
        assert!(
            h.state().ws.share.busy.is_none(),
            "nothing is deleted by the first click"
        );
        assert!(h.query_by_label_contains("deleted at once").is_some());
        h.get_by_label("Keep it").click();
        h.run_steps(3);
        assert!(!h.state().ws.share.confirm_revoke);
        let f = h.state();
        assert!(
            f.settings.share_of(&f.ws.root).is_some(),
            "the share is still there"
        );
    }

    #[test]
    fn the_share_button_toggles_the_popover() {
        let mut f = fixture();
        f.settings.set_share(f.ws.root.clone(), record());
        f.ws.open_share(&f.settings, anchor());
        assert!(f.ws.share.popover.is_some());
        f.ws.open_share(&f.settings, anchor());
        assert!(f.ws.share.popover.is_none());
    }

    #[test]
    fn a_share_the_relay_forgot_is_forgotten_here_too() {
        let mut f = fixture();
        f.settings.set_share(f.ws.root.clone(), record());
        f.ws.open_share(&f.settings, anchor());
        f.ws.finish_update(Err(GONE.to_owned()));
        let (text, is_error) = f.ws.share.message.clone().unwrap();
        assert!(
            is_error && text.contains("expired or was revoked"),
            "{text}"
        );
        let mut h = harness(f);
        h.run_steps(3);
        let f = h.state();
        assert!(f.settings.share_of(&f.ws.root).is_none());
        assert!(f.ws.share.popover.is_none());
    }

    #[test]
    fn an_update_keeps_the_link_and_shows_the_new_revision() {
        let mut f = fixture();
        let old = record();
        f.settings.set_share(f.ws.root.clone(), old.clone());
        let next = ShareRecord {
            revision: 3,
            expires_at: old.expires_at + 86_400,
            ..old.clone()
        };
        f.ws.finish_update(Ok((next.clone(), true)));
        assert_eq!(next.link().unwrap(), old.link().unwrap());
        let (text, is_error) = f.ws.share.message.clone().unwrap();
        assert!(!is_error && text.contains("revision 3"), "{text}");
        let mut h = harness(f);
        h.run_steps(2);
        let f = h.state();
        assert_eq!(f.settings.share_of(&f.ws.root).unwrap().revision, 3);
    }

    #[test]
    fn syncing_imports_into_the_comments_panel_once() {
        let mut f = fixture();
        let rec = record();
        let pulled = workflow::Pulled {
            fresh: vec![comment("c-1", 2, 1), comment("c-2", 1, 4)],
            rejected: 1,
            cursor: Some("cur-2".into()),
        };
        let located = vec![Some(("main.tex".to_owned(), 3)), None];
        f.ws.finish_sync(&f.backend, Ok((rec.clone(), pulled, located.clone())));
        let threads = &f.ws.panels.comments.threads;
        assert_eq!(threads.len(), 2);
        assert_eq!((threads[0].file.as_str(), threads[0].line), ("main.tex", 3));
        assert_eq!(threads[1].body, "[p. 4] [rev 1] Please justify this step.");
        let (text, is_error) = f.ws.share.message.clone().unwrap();
        assert!(!is_error);
        assert!(text.starts_with("Imported 2 new comments"), "{text}");
        assert!(text.contains("1 could not be decrypted"), "{text}");

        // The same comments again (a second computer, or a reset cursor) add nothing.
        let again = workflow::Pulled {
            fresh: vec![comment("c-1", 2, 1)],
            rejected: 0,
            cursor: Some("cur-2".into()),
        };
        f.ws.finish_sync(
            &f.backend,
            Ok((rec, again, vec![Some(("main.tex".into(), 3))])),
        );
        assert_eq!(f.ws.panels.comments.threads.len(), 2);
        assert_eq!(f.ws.share.message.as_ref().unwrap().0, "No new comments.");

        // The record learns which comments came, and where to resume.
        f.settings.set_share(f.ws.root.clone(), record());
        let mut h = harness(f);
        h.run_steps(2);
        let f = h.state();
        let r = f.settings.share_of(&f.ws.root).unwrap();
        assert_eq!(r.imported, ["c-1", "c-2"].map(String::from));
        assert_eq!(r.comment_cursor.as_deref(), Some("cur-2"));
        assert_eq!(r.status(lemmata_relay::now_secs()).split(" · ").count(), 3);
    }

    #[test]
    fn turning_share_for_review_off_closes_what_was_open() {
        let mut f = fixture();
        f.ws.open_share(&f.settings, anchor());
        f.settings.share_enabled = false;
        let mut h = harness(f);
        h.run_steps(2);
        assert!(h.state().ws.share.create.is_none());
        assert!(h.query_by_label("Encrypt & create link").is_none());
    }
}
