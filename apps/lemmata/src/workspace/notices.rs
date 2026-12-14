//! Notices: the status-bar toasts and the queue of pending messages with their actions.

use super::*;

impl Workspace {
    pub fn push_notice(&mut self, notice: Notice) {
        let should_log = self
            .notice_log
            .first()
            .is_none_or(|prev| prev.text != notice.text);
        if should_log {
            self.notice_log.insert(
                0,
                NoticeEntry {
                    text: notice.text.clone(),
                    tone: notice.tone,
                    time_ms: crate::when::now_ms(),
                },
            );
            self.notice_log.truncate(50);
            if !matches!(self.menu, Some(Menu::Notices(_))) {
                self.unread_notices = (self.unread_notices + 1).min(99);
            }
        }
        // BUG-165: replace an existing notice with identical text instead of dropping the newer
        // one so updated `NoticeAction` payloads, `also`, `tone`, and fresh `at` timestamps survive.
        if let Some(pos) = self.notices.iter().position(|n| n.text == notice.text) {
            self.notices.remove(pos);
        }
        self.notices.push(notice);
        if self.notices.len() > 8 {
            self.notices.remove(0);
        }
    }

    pub fn notice(&mut self, text: impl Into<String>, tone: Tone) {
        self.push_notice(Notice::new(text, tone));
    }

    /// Switches to a configured build target (`main` file and optional compiler override).
    pub fn select_target(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        target: lemmata_project::Target,
    ) {
        let main = target.main.clone();
        let engine = target.engine;
        self.set_config(backend, settings, move |c| {
            c.main = Some(main);
            if let Some(e) = engine {
                c.engine = e;
            }
        });
        if tree::is_text_file(&target.main) {
            self.open_file(backend, &target.main);
        }
    }

    /// `.toast`: the newest notice at the bottom centre. Errors and offers to act stay until
    /// dismissed; the rest go after 8 seconds.
    pub(super) fn toasts(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) {
        self.notices.retain(|n| {
            n.action.is_some() || n.tone == Tone::Error || n.at.elapsed() < Duration::from_secs(8)
        });
        let Some(n) = self.notices.last() else { return };
        if n.action.is_none() && n.tone != Tone::Error {
            let left = Duration::from_secs(8)
                .saturating_sub(n.at.elapsed())
                .max(Duration::from_millis(50));
            ctx.request_repaint_after(left);
        }
        let (text, tone, acts) = (n.text.clone(), n.tone, [n.action.clone(), n.also.clone()]);
        let screen = ctx.content_rect();
        let mut dismissed = false;
        let mut run = None;
        egui::Area::new(egui::Id::unique("toast"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(pos2(screen.center().x, screen.bottom() - 48.0))
            .show(ctx, |ui| {
                ui.set_max_width((screen.width() - 32.0).min(480.0));
                let border = if tone == Tone::Error {
                    p.error.gamma_multiply(0.45)
                } else {
                    p.border
                };
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(theme::R_LG)
                    .shadow(p.shadow_lg)
                    .inner_margin(egui::Margin {
                        left: 14,
                        right: 10,
                        top: 10,
                        bottom: 10,
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (icon, color) = match tone {
                                Tone::Ok => (crate::icons::CIRCLE_CHECK, p.ok),
                                Tone::Error => (crate::icons::CIRCLE_X, p.error),
                                Tone::Info => (crate::icons::INFO, p.accent),
                            };
                            crate::icons::show(ui, icon, 16.0, color);
                            let mut job = egui::text::LayoutJob::default();
                            if let Some((lead, rest)) = text.split_once(": ") {
                                job.append(
                                    &format!("{lead}: "),
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::new(13.0, theme::font::sans_600()),
                                        color: p.ink,
                                        ..Default::default()
                                    },
                                );
                                job.append(
                                    rest,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(13.0),
                                        color: p.ink,
                                        ..Default::default()
                                    },
                                );
                            } else {
                                job.append(
                                    &text,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: FontId::proportional(13.0),
                                        color: p.ink,
                                        ..Default::default()
                                    },
                                );
                            }
                            ui.add(egui::Label::new(job).wrap());
                            for a in acts.iter().flatten() {
                                if Button::new(a.label())
                                    .kind(Kind::Ghost)
                                    .size(widgets::Size::Sm)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    run = Some(a.clone());
                                }
                            }
                            if Button::icon(crate::icons::X, "Dismiss")
                                .size(widgets::Size::Sm)
                                .icon_size(14.0)
                                .show_icon(ui, p)
                                .on_hover_text("Dismiss")
                                .clicked()
                            {
                                dismissed = true;
                            }
                        });
                    });
            });
        if dismissed || run.is_some() {
            self.notices.pop();
        }
        if let Some(a) = run {
            self.notice_action(backend, settings, a);
        }
    }
}
