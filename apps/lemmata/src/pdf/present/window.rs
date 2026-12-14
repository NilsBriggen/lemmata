use super::*;

impl Presentation {
    /// One frame of the presentation (audience window + optional presenter viewport).
    /// Returns `false` when the presentation has ended.
    pub fn show(&mut self, ctx: &egui::Context, pal: &Palette) -> bool {
        self.receive(ctx);
        let mut main_toggled_fullscreen = false;
        if !self.entered {
            self.entered = true;
            main_toggled_fullscreen = true;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
        }
        let swapped = self.presenter && self.swapped_viewports;
        let mut keep = if swapped {
            let eff_pal = self.effective_palette(pal);
            let mut k = self.keys(ctx, true);
            let screen = ctx.content_rect();
            egui::Area::new(egui::Id::unique("presentation-swapped-console"))
                .order(egui::Order::Foreground)
                .fixed_pos(screen.min)
                .show(ctx, |ui| {
                    let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::hover());
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    apply_local_palette_style(&mut child, eff_pal);
                    if !self.presenter_ui(&mut child, pal) {
                        k = false;
                    }
                });
            k
        } else {
            let mut k = self.keys(ctx, false);
            stage::audience_ui(self, ctx, pal, &mut k);
            k
        };

        if self.presenter && keep {
            keep = self.secondary_window(ctx, pal, swapped, main_toggled_fullscreen);
        } else if !self.presenter {
            self.secondary_placement_step = 0;
            self.secondary_restore_size_pending = false;
        }
        self.flush_store_debounced(Some(ctx));

        if self.presenter {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if !keep {
            self.finish_active_stroke();
            self.flush_store();
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        keep
    }

    /// The secondary presentation viewport (Presenter Console normally, or Audience stage when
    /// `swapped_viewports` is active). Uses two-step compositor placement and local `ui.set_style`
    /// (`WF-8`, `BUG-088`). Returns `false` when the presentation should end.
    pub(super) fn secondary_window(
        &mut self,
        ctx: &egui::Context,
        pal: &Palette,
        swapped: bool,
        main_toggled_fullscreen: bool,
    ) -> bool {
        let mut keep = true;
        let initial_size = self.store.presenter_inner_size.unwrap_or([1240.0, 780.0]);
        let title = if swapped {
            "Lemmata audience view"
        } else {
            "Lemmata presenter view"
        };
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("presenter"),
            ViewportBuilder::default()
                .with_title(title)
                .with_inner_size(initial_size),
            |ctx, _| {
                if ctx.input(|i| i.viewport().close_requested()) {
                    self.close_presenter_console();
                    return;
                }
                // Two-step compositor placement (`WF-8`): let the OS map the window at its saved
                // `inner_size` first, then apply fullscreen on a subsequent frame — and never
                // toggle OS fullscreen on both viewports in the same frame.
                if self.secondary_placement_step == 0 {
                    self.secondary_placement_step = 1;
                    if self.presenter_fullscreen {
                        ctx.request_repaint();
                    }
                } else if self.secondary_placement_step == 1 {
                    if !main_toggled_fullscreen {
                        self.secondary_placement_step = 2;
                        self.presenter_fullscreen_dirty = false;
                        if self.presenter_fullscreen {
                            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
                        }
                    } else {
                        ctx.request_repaint();
                    }
                } else if self.presenter_fullscreen_dirty && !main_toggled_fullscreen {
                    self.presenter_fullscreen_dirty = false;
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.presenter_fullscreen));
                    if !self.presenter_fullscreen && self.store.presenter_inner_size.is_some() {
                        self.secondary_restore_size_pending = true;
                        ctx.request_repaint();
                    }
                } else if self.secondary_restore_size_pending {
                    self.secondary_restore_size_pending = false;
                    if let Some([w, h]) = self.store.presenter_inner_size {
                        ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(w, h)));
                    }
                }

                // Persist unswapped presenter viewport `inner_size` once placement has settled.
                if !swapped
                    && !self.presenter_fullscreen
                    && !self.presenter_fullscreen_dirty
                    && !self.secondary_restore_size_pending
                    && self.secondary_placement_step >= 2
                    && let Some(rect) = ctx.input(|i| i.viewport().inner_rect)
                    && rect.width().is_finite()
                    && rect.height().is_finite()
                    && rect.width() >= 320.0
                    && rect.height() >= 240.0
                {
                    let cur = [rect.width(), rect.height()];
                    let changed = self.store.presenter_inner_size.is_none_or(|prev| {
                        (prev[0] - cur[0]).abs() > 2.0 || (prev[1] - cur[1]).abs() > 2.0
                    });
                    if changed {
                        self.store.presenter_inner_size = Some(cur);
                        self.mark_store_dirty();
                    }
                }

                if swapped {
                    let mut k = self.keys(ctx, false);
                    stage::audience_ui(self, ctx, pal, &mut k);
                    if !k {
                        keep = false;
                    }
                } else {
                    let eff_pal = self.effective_palette(pal);
                    if !self.keys(ctx, true) {
                        keep = false;
                    }
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(eff_pal.app))
                        .show(ctx, |ui| {
                            apply_local_palette_style(ui, eff_pal);
                            if !self.presenter_ui(ui, pal) {
                                keep = false;
                            }
                        });
                }
            },
        );
        keep
    }
}
