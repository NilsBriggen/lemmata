use super::*;

impl PdfView {
    /// Gated keyboard reading controls when the PDF canvas has focus (`WF-6`).
    pub(super) fn handle_keyboard_nav(&mut self, ctx: &egui::Context, event: &mut Option<Event>) {
        let step_page = (self.client.y * 0.9).max(120.0);
        const LINE_STEP: f32 = 80.0;
        enum KeyNav {
            PageDown,
            PageUp,
            ScrollDown,
            ScrollUp,
            Home,
            End,
            ZoomIn,
            ZoomOut,
            ZoomReset,
            FocusPage,
        }
        let act = ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Equals)
                || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Plus)
                || i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::Equals,
                )
            {
                Some(KeyNav::ZoomIn)
            } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Minus) {
                Some(KeyNav::ZoomOut)
            } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num0) {
                Some(KeyNav::ZoomReset)
            } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::L) {
                Some(KeyNav::FocusPage)
            } else if i.consume_key(egui::Modifiers::SHIFT, egui::Key::Space)
                || i.consume_key(egui::Modifiers::NONE, egui::Key::PageUp)
            {
                Some(KeyNav::PageUp)
            } else if !i.modifiers.shift
                && (i.consume_key(egui::Modifiers::NONE, egui::Key::PageDown)
                    || i.consume_key(egui::Modifiers::NONE, egui::Key::Space))
            {
                Some(KeyNav::PageDown)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                Some(KeyNav::ScrollDown)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                Some(KeyNav::ScrollUp)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::Home) {
                Some(KeyNav::Home)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::End) {
                Some(KeyNav::End)
            } else {
                None
            }
        });
        let Some(act) = act else { return };
        let max_y = (self.content.y - self.client.y).max(0.0);
        let cur = self.current_nav_origin();
        match act {
            KeyNav::PageDown => {
                if self.fit == Fit::Page {
                    let cur_i = self.current_page.saturating_sub(1);
                    if cur_i < self.rects.len()
                        && let r = &self.rects[row_step_target(&self.rects, cur_i, true)]
                    {
                        self.jump = Some(Jump::Smooth(vec2(cur.x, (r.top() - 12.0).max(0.0))));
                    }
                } else {
                    self.jump = Some(Jump::Smooth(vec2(cur.x, (cur.y + step_page).min(max_y))));
                }
            }
            KeyNav::PageUp => {
                if self.fit == Fit::Page {
                    let cur_i = self.current_page.saturating_sub(1);
                    if cur_i < self.rects.len()
                        && let r = &self.rects[row_step_target(&self.rects, cur_i, false)]
                    {
                        self.jump = Some(Jump::Smooth(vec2(cur.x, (r.top() - 12.0).max(0.0))));
                    }
                } else {
                    self.jump = Some(Jump::Smooth(vec2(cur.x, (cur.y - step_page).max(0.0))));
                }
            }
            KeyNav::ScrollDown => {
                self.jump = Some(Jump::Smooth(vec2(cur.x, (cur.y + LINE_STEP).min(max_y))));
            }
            KeyNav::ScrollUp => {
                self.jump = Some(Jump::Smooth(vec2(cur.x, (cur.y - LINE_STEP).max(0.0))));
            }
            KeyNav::Home => self.goto_page(1),
            KeyNav::End => self.goto_page(self.pages.len()),
            KeyNav::ZoomIn => self.zoom_by(1.15),
            KeyNav::ZoomOut => self.zoom_by(1.0 / 1.15),
            KeyNav::ZoomReset => self.set_fit(Fit::Width),
            KeyNav::FocusPage => *event = Some(Event::FocusPageInput),
        }
        ctx.request_repaint();
    }

    /// Right-click context menu over the PDF with SyncTeX jump/review-comment items (`WF-7`).
    pub(super) fn show_context_menu(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        menu: PdfContextMenu,
        event: &mut Option<Event>,
    ) {
        #[derive(Clone, Copy)]
        enum Act {
            JumpToSource,
            AddComment,
            Copy,
            SelectAll,
        }
        enum Row<'a> {
            Item {
                icon: Option<crate::icons::Icon>,
                label: &'a str,
                enabled: bool,
                disabled_tooltip: Option<&'a str>,
                act: Act,
            },
            Separator,
        }
        let has_sel = self.selection.is_some();
        let mut rows: Vec<Row<'static>> = Vec::with_capacity(5);
        if menu.page_point.is_some() {
            let tip = (!self.has_synctex).then_some(SYNCTEX_UNAVAILABLE_TOOLTIP);
            rows.push(Row::Item {
                icon: Some(crate::icons::LOCATE),
                label: "Jump to source",
                enabled: self.has_synctex,
                disabled_tooltip: tip,
                act: Act::JumpToSource,
            });
            rows.push(Row::Item {
                icon: Some(crate::icons::MESSAGE_SQUARE_PLUS),
                label: "Add review comment…",
                enabled: self.has_synctex,
                disabled_tooltip: tip,
                act: Act::AddComment,
            });
            rows.push(Row::Separator);
        }
        rows.push(Row::Item {
            icon: Some(crate::icons::COPY),
            label: "Copy",
            enabled: has_sel,
            disabled_tooltip: None,
            act: Act::Copy,
        });
        rows.push(Row::Item {
            icon: None,
            label: "Select all",
            enabled: !self.pages.is_empty(),
            disabled_tooltip: None,
            act: Act::SelectAll,
        });

        let id = self.id.with("pdf-context-menu");
        let screen = ctx.content_rect();
        let size_id = id.with("size");
        let content_h: f32 = rows
            .iter()
            .map(|r| match r {
                Row::Separator => 11.0,
                Row::Item { .. } => 32.0,
            })
            .sum();
        let size: Vec2 = ctx
            .data(|d| d.get_temp(size_id))
            .unwrap_or(vec2(220.0, content_h + 12.0));
        let pos = pos2(
            menu.pos.x.clamp(
                screen.left() + 8.0,
                (screen.right() - size.x - 8.0).max(screen.left() + 8.0),
            ),
            (menu.pos.y + 4.0).clamp(
                screen.top() + 8.0,
                (screen.bottom() - size.y - 8.0).max(screen.top() + 8.0),
            ),
        );
        let seen_id = id.with("seen");
        let frame = ctx.cumulative_frame_nr();
        let seen: Option<u64> = ctx.data(|d| d.get_temp(seen_id));
        let first = seen.is_none_or(|f| frame > f + 1);
        ctx.data_mut(|d| d.insert_temp(seen_id, frame));

        let font = egui::FontId::proportional(13.0);
        let mut clicked: Option<Act> = None;
        let area = egui::Area::new(id)
            .order(egui::Order::Foreground)
            .constrain_to(screen.shrink(4.0))
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(crate::theme::R_LG)
                    .shadow(p.shadow)
                    .inner_margin(5)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.ctx().accesskit_node_builder(ui.scope_id(), |n| {
                            n.set_role(egui::Role::Menu)
                        });
                        let lead = 25.0;
                        let row_w = rows
                            .iter()
                            .map(|r| match r {
                                Row::Item { label, .. } => {
                                    let lw = ui.fonts_mut(|f| {
                                        f.layout_no_wrap((*label).into(), font.clone(), p.ink)
                                            .size()
                                            .x
                                    });
                                    20.0 + lead + lw
                                }
                                Row::Separator => 0.0,
                            })
                            .fold(190.0f32, f32::max)
                            .min((screen.width() - 32.0).max(160.0));
                        for row in &rows {
                            match row {
                                Row::Separator => {
                                    ui.add_space(5.0);
                                    let y = ui.cursor().top();
                                    ui.painter().hline(
                                        (ui.max_rect().left() + 2.0)
                                            ..=(ui.max_rect().left() + row_w - 2.0),
                                        y,
                                        Stroke::new(1.0, p.border),
                                    );
                                    ui.add_space(6.0);
                                }
                                Row::Item {
                                    icon,
                                    label,
                                    enabled,
                                    disabled_tooltip,
                                    act,
                                } => {
                                    let sense = if *enabled {
                                        Sense::click()
                                    } else {
                                        Sense::hover()
                                    };
                                    let (rect, r) =
                                        ui.allocate_exact_size(vec2(row_w, 32.0), sense);
                                    r.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::Role::MenuItem,
                                            *enabled,
                                            *label,
                                        )
                                    });
                                    if *enabled && (r.hovered() || r.has_focus()) {
                                        ui.painter().rect_filled(
                                            rect,
                                            CornerRadius::same(crate::theme::R_SM),
                                            p.surface_3,
                                        );
                                    }
                                    let alpha = if *enabled { 1.0 } else { 0.5 };
                                    let ink = p.ink.gamma_multiply(alpha);
                                    let icon_ink = p.muted.gamma_multiply(alpha);
                                    let x = rect.left() + 10.0;
                                    if let Some(ic) = icon {
                                        crate::icons::paint(
                                            ui.painter(),
                                            Rect::from_min_size(
                                                pos2(x, rect.center().y - 7.5),
                                                Vec2::splat(15.0),
                                            ),
                                            ic,
                                            icon_ink,
                                        );
                                    }
                                    ui.painter().text(
                                        pos2(x + lead, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        *label,
                                        font.clone(),
                                        ink,
                                    );
                                    let r = if !enabled && let Some(tip) = disabled_tooltip {
                                        r.on_hover_text(*tip)
                                    } else if *enabled {
                                        r.on_hover_cursor(egui::CursorIcon::PointingHand)
                                    } else {
                                        r
                                    };
                                    if *enabled && r.clicked() {
                                        clicked = Some(*act);
                                    }
                                }
                            }
                        }
                    });
            });
        ctx.data_mut(|d| d.insert_temp(size_id, area.response.rect.size()));
        if let Some(act) = clicked {
            self.context_menu = None;
            match act {
                Act::JumpToSource => {
                    if let Some((page, x, y)) = menu.page_point {
                        *event = Some(Event::SourceClick(page, x, y));
                    }
                }
                Act::AddComment => {
                    if let Some((page, x, y)) = menu.page_point {
                        let quote = self.selected_text().trim().to_owned();
                        *event = Some(Event::CommentAt { page, x, y, quote });
                    }
                }
                Act::Copy => {
                    if has_sel {
                        self.copy_waiting = true;
                    }
                }
                Act::SelectAll => self.select_all(),
            }
            return;
        }
        let esc = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let outside = !first
            && ctx.input(|i| {
                (i.pointer.primary_clicked() || i.pointer.secondary_clicked())
                    && i.pointer
                        .interact_pos()
                        .is_none_or(|pt| !area.response.rect.contains(pt))
            });
        if esc || outside {
            self.context_menu = None;
        }
    }
}
