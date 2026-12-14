use super::*;

impl PdfView {
    /// Computes a 2D smooth scroll target for `rects` on `page` (top rect positioned a third down;
    /// horizontal scroll centered only when the span lies outside the visible horizontal margin,
    /// guaranteeing zero horizontal drift under `Fit::Width`).
    pub(super) fn sync_scroll_target(&self, page: usize, rects: &[Rect]) -> Option<Vec2> {
        let (pr, &s) = (self.rects.get(page)?, self.scales.get(page)?);
        let first = rects.first()?;
        let target_y = pr.top() + first.top() * s - 3.0 - self.client.y / 3.0;
        let max_x = (self.content.x - self.client.x).max(0.0);
        let target_x = if max_x <= 0.5 {
            0.0
        } else {
            let span_min_x = rects.iter().map(|r| r.left()).fold(f32::INFINITY, f32::min);
            let span_max_x = rects
                .iter()
                .map(|r| r.right())
                .fold(f32::NEG_INFINITY, f32::max);
            let hl_left = pr.left() + span_min_x * s;
            let hl_right = pr.left() + span_max_x * s;
            let margin = (self.client.x * 0.1).min(40.0);
            let vis_left = self.scroll_x + margin;
            let vis_right = self.scroll_x + self.client.x - margin;
            if hl_left < vis_left || hl_right > vis_right {
                ((hl_left + hl_right) * 0.5 - self.client.x * 0.5).clamp(0.0, max_x)
            } else {
                self.scroll_x
            }
        };
        Some(vec2(target_x, target_y))
    }

    /// The SyncTeX boxes for a line on `page` (1-based): merges same-baseline fragments
    /// (`|v1 - v2| < 2.0` pt), highlights every matched line box, and scrolls to the top box.
    pub fn show_boxes(&mut self, ctx: &egui::Context, page: usize, boxes: &[(f32, f32, f32, f32)]) {
        if boxes.is_empty() {
            return;
        }
        let page_idx = page.saturating_sub(1);
        let mut merged: Vec<(f32, Rect)> = Vec::new();
        for &(h, v, width, height) in boxes {
            let hh = height.max(10.0);
            let r = Rect::from_min_size(pos2(h, v - hh), vec2(width.max(40.0), hh));
            if let Some((_, existing)) = merged.iter_mut().find(|(bv, _)| (*bv - v).abs() < 2.0) {
                *existing = existing.union(r);
            } else {
                merged.push((v, r));
            }
        }
        merged.sort_by(|a, b| {
            a.1.min
                .y
                .total_cmp(&b.1.min.y)
                .then_with(|| a.1.min.x.total_cmp(&b.1.min.x))
        });
        let rects: Vec<Rect> = merged.into_iter().map(|(_, r)| r).collect();
        let now = ctx.input(|i| i.time);
        let rendered_at = (self.shown > 0
            && self.tex.get(&page_idx).is_some_and(|t| t.doc == self.shown))
        .then_some(now);
        let target = self.sync_scroll_target(page_idx, &rects);
        self.highlight = Some((
            page_idx,
            rects,
            HighlightTimer {
                requested_at: now,
                rendered_at,
            },
        ));
        if let Some(target) = target {
            let from = self.current_nav_origin();
            self.push_nav_history(from, target);
            self.jump = Some(Jump::Smooth(target));
            self.pending_box = false;
        } else {
            self.pending_box =
                self.pages.is_empty() || (self.rects.is_empty() && page_idx < self.pages.len());
        }
    }

    /// The SyncTeX box for a line: shows it, scrolled a third down, fading out.
    #[cfg(test)]
    pub fn show_box(
        &mut self,
        ctx: &egui::Context,
        page: usize,
        h: f32,
        v: f32,
        width: f32,
        height: f32,
    ) {
        self.show_boxes(ctx, page, &[(h, v, width, height)]);
    }

    /// The first SyncTeX box on screen: page index and rect in points.
    #[cfg(test)]
    pub fn highlighted(&self) -> Option<(usize, Rect)> {
        self.highlight
            .as_ref()
            .and_then(|(p, rs, _)| rs.first().map(|&r| (*p, r)))
    }

    /// All SyncTeX boxes on screen: page index and rects in points.
    #[cfg(test)]
    pub fn highlighted_rects(&self) -> Option<(usize, &[Rect])> {
        self.highlight
            .as_ref()
            .map(|(p, rs, _)| (*p, rs.as_slice()))
    }

    pub fn show(&mut self, ui: &mut Ui, p: &Palette) -> Option<Event> {
        let ctx = ui.ctx().clone();
        #[cfg(test)]
        {
            self.drawn_at = ctx.cumulative_frame_nr();
        }
        self.receive(&ctx);
        // The thumbnail panel asks for its pages during the same frame, after this; if nothing
        // asked since the last frame the panel is closed, so free its textures and cancel its
        // in-flight renders.
        if !std::mem::take(&mut self.thumb_requested)
            && (!self.thumbs.is_empty() || self.asked.iter().any(|(_, thumb)| *thumb))
        {
            let released = Self::texture_bytes(&self.thumbs);
            self.tex_budget.release(released);
            self.thumbs.clear();
            self.asked.retain(|(_, thumb)| !*thumb);
            self.bump_thumb_epoch();
        }
        let mut area = ui.max_rect();
        ui.painter()
            .rect_filled(area, self.corner_radius, p.pdf_ground);
        if let Some(error) = self.error.clone() {
            let banner = Rect::from_min_size(area.min, vec2(area.width(), 32.0));
            ui.painter().rect_filled(banner, 0, p.error_soft);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(banner.shrink(6.0)));
            child.label(egui::RichText::new(error).color(p.error));
            area.min.y += 32.0;
        }
        if self.pages.is_empty() {
            return None;
        }
        let client = area.size();
        if client != self.client {
            // Whatever the step: a slow drag of the splitter is many small ones.
            if matches!(self.fit, Fit::Width | Fit::Page) && self.client.x > 0.0 {
                self.pending_ratio.get_or_insert((
                    self.scroll_x / self.content.x.max(1.0),
                    self.scroll_y / self.content.y.max(1.0),
                ));
                // A resize under a fitting layout is a continuous zoom: defer re-renders until
                // the drag settles instead of bumping the epoch on every frame.
                self.last_zoom_at = Some(ui.input(|i| i.time));
            }
            self.client = client;
        }
        self.relayout();
        let mut keyboard_event = None;
        let canvas_has_focus = self
            .canvas_id
            .is_some_and(|cid| ctx.memory(|m| m.has_focus(cid)));
        if self.allow_shortcuts
            && canvas_has_focus
            && self.context_menu.is_none()
            && !self.pages.is_empty()
        {
            self.handle_keyboard_nav(&ctx, &mut keyboard_event);
            self.relayout();
        }
        if let Some(n) = self.pending_page.take()
            && let Some(r) = self.rects.get(n.saturating_sub(1))
        {
            self.smooth_scroll = None;
            self.jump = Some(Jump::Offset(vec2(0.0, (r.top() - 12.0).max(0.0))));
        }
        if let Some((rx, ry)) = self.pending_ratio.take() {
            self.smooth_scroll = None;
            self.jump = Some(Jump::Offset(vec2(rx * self.content.x, ry * self.content.y)));
        }
        if let Some(anchor) = self.pending_anchor.take() {
            match anchor {
                Anchor::Point {
                    page,
                    local,
                    viewport,
                } => {
                    if let (Some(rect), Some(scale)) = (self.rects.get(page), self.scales.get(page))
                    {
                        self.smooth_scroll = None;
                        self.jump =
                            Some(Jump::Offset(rect.min + local.to_vec2() * *scale - viewport));
                    }
                }
                Anchor::Reload {
                    page,
                    frac_x,
                    frac_y,
                    viewport,
                } => {
                    if !self.rects.is_empty() {
                        let page = page.min(self.rects.len() - 1);
                        let rect = self.rects[page];
                        let scale = self.scales[page];
                        let size = self.pages[page];
                        let local = vec2(frac_x * size.x, frac_y * size.y);
                        self.smooth_scroll = None;
                        self.jump = Some(Jump::Offset(rect.min + local * scale - viewport));
                    }
                }
            }
        }
        if std::mem::take(&mut self.pending_box)
            && let Some((page, rects, _)) = &self.highlight
            && let Some(target) = self.sync_scroll_target(*page, rects)
        {
            self.jump = Some(Jump::Smooth(target));
        }

        // Ctrl+wheel and pinch zoom applied on the SAME frame before ScrollArea lays out or
        // paints, so layout scale and scroll offset never disagree by a frame.
        let now_time = ui.input(|i| i.time);
        let scroll_min = area.min;
        #[cfg(test)]
        {
            self.last_scroll_min = scroll_min;
        }
        let mut zoomed = false;
        if ui.is_enabled() && ui.ctx().dragged_id().is_none() && ui.rect_contains_pointer(area) {
            let z = ui.input(|i| i.zoom_delta());
            if z.is_finite() && z > 0.0 && (z - 1.0).abs() > 1e-6 {
                let cur_idx = self
                    .current_page
                    .saturating_sub(1)
                    .min(self.scales.len() - 1);
                // Unrounded, so Fit::Width/Page don't jump and slow pinches accumulate cleanly.
                let now = match self.fit {
                    Fit::Zoom(f) => f,
                    _ => self.scales[cur_idx] / PT,
                };
                let next = (now * z).clamp(0.25, 4.0);
                if (next - now).abs() > 1e-6 || !matches!(self.fit, Fit::Zoom(_)) {
                    let at = ui.input(|i| i.pointer.hover_pos()).unwrap_or(area.center());
                    let viewport = (at - scroll_min).to_pos2();
                    let base_offset = match self.jump {
                        Some(Jump::Offset(o)) => o,
                        _ => vec2(self.scroll_x, self.scroll_y),
                    };
                    if let Some((page, local, viewport)) = self.anchor_at(viewport, base_offset) {
                        self.fit = Fit::Zoom(next);
                        self.relayout();
                        let target =
                            self.rects[page].min + local.to_vec2() * self.scales[page] - viewport;
                        self.jump = Some(Jump::Offset(target));
                        self.smooth_scroll = None;
                        self.last_zoom_at = Some(now_time);
                        zoomed = true;
                    }
                }
            }
        }

        // While actively zooming continuously (Ctrl+wheel smoothing or pinch), GPU-scale existing
        // page textures at full frame rate and wait briefly before firing full hayro re-renders.
        let zoom_settling = self
            .last_zoom_at
            .is_some_and(|t| now_time >= t && now_time - t < 0.08);
        if !zoom_settling {
            self.last_zoom_at = None;
        }

        // A new zoom or pane size makes earlier render jobs moot.
        let ppp = ctx.pixels_per_point();
        let first = self.scales[0] * ppp;
        if !zoom_settling && (first - self.epoch_scale).abs() > 1e-4 {
            self.epoch_scale = first;
            self.engine().epoch.fetch_add(1, Ordering::Relaxed);
            self.asked.retain(|(_, thumb)| *thumb);
        }
        let mut epoch = self.engine().epoch.load(Ordering::Relaxed);
        let mut deco_epoch = self.engine().deco_epoch.load(Ordering::Relaxed);

        let mut exact: Option<Vec2> = None;
        let mut smooth_pos: Option<Vec2> = None;
        match self.jump.take() {
            Some(Jump::Offset(o)) => {
                self.smooth_scroll = None;
                exact = Some(o.max(Vec2::ZERO));
            }
            Some(Jump::Smooth(target)) => {
                let max = (self.content - self.client).max(Vec2::ZERO);
                let to = vec2(target.x.clamp(0.0, max.x), target.y.clamp(0.0, max.y));
                let from = vec2(self.scroll_x, self.scroll_y);
                if crate::theme::reduced_motion() || (to - from).length() < 1.0 {
                    self.smooth_scroll = None;
                    exact = Some(to);
                } else {
                    self.smooth_scroll = Some((now_time, 0.3, from, to));
                }
            }
            None => {}
        }
        if exact.is_none()
            && let Some((t0, dur, from, to)) = self.smooth_scroll
        {
            let user_scrolled = ui.input(|i| i.smooth_scroll_delta() != Vec2::ZERO)
                || ui.ctx().dragged_id().is_some();
            if user_scrolled {
                self.smooth_scroll = None;
            } else {
                let t = if dur > 0.0 {
                    ((now_time - t0) / dur).clamp(0.0, 1.0) as f32
                } else {
                    1.0
                };
                let eased = egui::emath::ease_in_ease_out(t);
                let pos = vec2(
                    egui::lerp(from.x..=to.x, eased),
                    egui::lerp(from.y..=to.y, eased),
                );
                smooth_pos = Some(pos);
                if t >= 1.0 {
                    self.smooth_scroll = None;
                } else {
                    ctx.request_repaint();
                }
            }
        }

        let mut scroll = egui::ScrollArea::both()
            .id_salt(self.id)
            .auto_shrink([false, false])
            .animated(false);
        if let Some(o) = exact {
            scroll = scroll.scroll_offset(o);
        } else if let Some(pos) = smooth_pos {
            scroll = scroll.scroll_offset(pos);
        }
        if zoomed {
            scroll = scroll.scroll_source(egui::scroll_area::ScrollSource {
                mouse_wheel: false,
                ..Default::default()
            });
        }
        let suppress_physics = exact.is_some() || smooth_pos.is_some();
        let saved_kinetic = ui.spacing().scroll.kinetic;
        if suppress_physics {
            // Avoid stale-bounds rubber-band springs and residual kinetic velocity fighting an
            // explicit zoom/jump offset in ScrollArea::begin.
            ui.spacing_mut().scroll.kinetic.rubber_band = false;
            ui.spacing_mut().scroll.kinetic.decay_time = 0.0;
        }
        let mut event = keyboard_event;
        let mut viewport_origin = area.min;
        let mut body_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(area)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let out = scroll.show_viewport(&mut body_ui, |ui, viewport| {
            let origin = ui.max_rect().min;
            viewport_origin = origin;
            let (resp_rect, resp) = ui.allocate_exact_size(self.content, Sense::click_and_drag());
            let _ = resp_rect;
            let near = viewport.expand2(vec2(0.0, viewport.height() * 0.5));
            let keep = viewport.expand2(vec2(0.0, viewport.height() * 2.0));
            // The pages on screen are asked for first, then the ones half a screen away, and
            // their text layers last: the engine works through its queue in order.
            let (mut on_screen, mut around) = (Vec::new(), Vec::new());
            let before_tex = Self::texture_bytes(&self.tex);
            self.tex
                .retain(|i, _| self.rects.get(*i).is_some_and(|r| keep.intersects(*r)));
            self.tex_budget
                .release(before_tex - Self::texture_bytes(&self.tex));
            self.prune_text_layers(keep);
            let range = self.vertical_page_range(keep);
            // A far jump or a fast drag of the scrollbar: renders still asked for pages that are
            // now far away are moot, and must not queue ahead of the page landed on.
            if self
                .asked
                .iter()
                .any(|&(page, thumb)| !thumb && !range.contains(&page))
            {
                epoch = self.engine().epoch.fetch_add(1, Ordering::Relaxed) + 1;
                self.asked.retain(|(_, thumb)| *thumb);
            }
            // BUG-175: cancel stale off-screen non-search decorate jobs during fast scrolling.
            if self.query.is_empty()
                && !self.copy_waiting
                && self.decorating.iter().any(|&page| !range.contains(&page))
            {
                deco_epoch = self.engine().deco_epoch.fetch_add(1, Ordering::Relaxed) + 1;
                self.decorating.clear();
            }
            for i in range {
                #[cfg(test)]
                PDF_PAGE_VISITS.fetch_add(1, Ordering::Relaxed);
                let r = self.rects[i];
                if viewport.intersects(r) {
                    on_screen.push(i);
                } else if near.intersects(r) {
                    around.push(i);
                }
            }
            for &i in on_screen.iter().chain(&around) {
                if !zoom_settling || !self.tex.contains_key(&i) {
                    self.want(i, self.scales[i] * ppp, false, epoch);
                }
            }
            for &i in on_screen.iter().chain(&around) {
                if !self.deco.contains_key(&i) && self.decorating.insert(i) {
                    let engine = self.engine.as_ref().expect("a PDF is loaded");
                    let job_epoch = self
                        .query
                        .is_empty()
                        .then(|| (engine.deco_epoch.clone(), deco_epoch));
                    engine.send(Job::Decorate {
                        doc: self.shown,
                        page: i,
                        epoch: job_epoch,
                    });
                }
            }
            let painter = ui.painter();
            for i in self.vertical_page_range(near) {
                let r = self.rects[i];
                if !near.intersects(r) {
                    continue;
                }
                let sr = r.translate(origin.to_vec2());
                if !ui.is_rect_visible(sr) {
                    continue;
                }
                // box-shadow: 0 1px 3px rgba(0,0,0,.18), 0 6px 18px -6px rgba(0,0,0,.25)
                painter.add(
                    Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(40),
                    }
                    .as_shape(sr, 0),
                );
                painter.add(
                    Shadow {
                        offset: [0, 1],
                        blur: 3,
                        spread: 0,
                        color: Color32::from_black_alpha(46),
                    }
                    .as_shape(sr, 0),
                );
                painter.rect_filled(sr, 0, Color32::WHITE);
                if let Some(t) = self.tex.get(&i) {
                    painter.image(
                        t.handle.id(),
                        sr,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            }
            self.overlays(ui, p, origin, &resp, &mut event);
            resp
        });
        if suppress_physics {
            ui.spacing_mut().scroll.kinetic = saved_kinetic;
        }
        let offset = out.state.clamped_offset();
        if let Some(pos) = smooth_pos
            && ((offset.x - pos.x).abs() > 1.0 || (offset.y - pos.y).abs() > 1.0)
        {
            self.smooth_scroll = None;
        }
        self.scroll_x = offset.x;
        self.scroll_y = offset.y;
        // The page in the middle of the pane.
        let mid = self.scroll_y + self.client.y / 2.0;
        if let Some(i) = self.page_after(mid) {
            self.current_page = i + 1;
            if let Some(&scale) = self.scales.get(i) {
                self.percent = (scale / PT * 100.0).round() as u32;
            }
        }
        let resp = out.inner;
        self.canvas_id = Some(resp.id);
        self.focused = resp.has_focus();
        if resp.has_focus()
            && self.selection.is_some()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.clear_selection();
            self.context_menu = None;
        }
        if resp.secondary_clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            resp.request_focus();
            let c = pos - viewport_origin.to_vec2();
            let page_point = self.rects.iter().position(|r| r.contains(c)).map(|i| {
                let pt = (c - self.rects[i].min) / self.scales[i];
                (i + 1, pt.x, pt.y)
            });
            self.context_menu = Some(PdfContextMenu { pos, page_point });
        }
        if let Some(menu) = self.context_menu {
            self.show_context_menu(&ctx, p, menu, &mut event);
        }
        if resp.has_focus()
            && !self.pages.is_empty()
            && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A))
        {
            self.select_all();
        }
        if resp.has_focus()
            && self.selection.is_some()
            && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
        {
            self.copy_waiting = true;
        }
        if self.copy_waiting {
            if self.selection.is_none() {
                self.copy_waiting = false;
            } else if !self.ask_selected_layers() {
                self.copy_waiting = false;
                ctx.copy_text(self.selected_text());
            }
        }
        if self.highlight.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        } else if self.last_zoom_at.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(85));
        }
        event
    }

    /// Links, the selection, search hits and the SyncTeX box over the pages, and the clicks on them.
    pub(super) fn overlays(
        &mut self,
        ui: &Ui,
        p: &Palette,
        origin: egui::Pos2,
        resp: &egui::Response,
        event: &mut Option<Event>,
    ) {
        let painter = ui.painter();
        let accent = p.accent;
        let screen = |page: usize, r: Rect, rects: &[Rect], scales: &[f32]| {
            let s = scales[page];
            Rect::from_min_size(
                rects[page].min + origin.to_vec2() + r.min.to_vec2() * s,
                r.size() * s,
            )
        };
        // Which page and point the pointer is over.
        let at = |pos: egui::Pos2| -> Option<(usize, egui::Pos2)> {
            let c = pos - origin.to_vec2();
            let i = self.rects.iter().position(|r| r.contains(c))?;
            let s = self.scales[i];
            Some((i, ((c - self.rects[i].min) / s).to_pos2()))
        };
        let hover = resp.hover_pos().and_then(at);
        let mut over_link = None;
        if let Some((i, pt)) = hover
            && let Some((glyphs, links)) = self.deco.get(&i)
        {
            if let Some(l) = links.iter().find(|l| l.rect.contains(pt)) {
                over_link = Some(l.target.clone());
                let r = screen(i, l.rect, &self.rects, &self.scales);
                painter.rect(
                    r,
                    2,
                    accent.gamma_multiply(0.14),
                    Stroke::new(1.0, accent.gamma_multiply(0.5)),
                    StrokeKind::Inside,
                );
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if let Target::Url(u) = &l.target {
                    resp.clone().on_hover_text(u);
                }
            } else if glyphs.iter().any(|g| g.rect.contains(pt)) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            }
        }

        // Selecting text: a drag that starts on a glyph, and runs on over the pages after it.
        if resp.drag_started() {
            self.selection = None;
            self.copy_waiting = false;
            if let Some((i, pt)) = resp.interact_pointer_pos().and_then(at)
                && let Some(g) = self.glyph_near(i, pt)
            {
                self.selection = Some(((i, g), (i, g)));
                resp.request_focus();
            }
        }
        if resp.dragged()
            && let Some((start, _)) = self.selection
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let c = pos - origin.to_vec2();
            // The page under the pointer, or the nearest one when it is in a gap.
            let page = self.rects.iter().position(|r| r.contains(c)).or_else(|| {
                (0..self.rects.len()).min_by(|&a, &b| {
                    self.rects[a]
                        .distance_sq_to_pos(c)
                        .total_cmp(&self.rects[b].distance_sq_to_pos(c))
                })
            });
            if let Some(page) = page {
                let pt = ((c - self.rects[page].min) / self.scales[page]).to_pos2();
                if let Some(g) = self.glyph_near(page, pt) {
                    self.selection = Some((start, (page, g)));
                }
            }
        }
        if let Some((lo, hi)) = self.selected_span() {
            for page in lo.0..=hi.0.min(self.rects.len().saturating_sub(1)) {
                let Some((glyphs, _)) = self.deco.get(&page) else {
                    continue;
                };
                if !ui.is_rect_visible(self.rects[page].translate(origin.to_vec2())) {
                    continue;
                }
                let from = if page == lo.0 { lo.1 } else { 0 };
                let to = if page == hi.0 { hi.1 } else { usize::MAX };
                for g in glyphs
                    .get(from..=to.min(glyphs.len().saturating_sub(1)))
                    .unwrap_or_default()
                {
                    painter.rect_filled(
                        screen(page, g.rect, &self.rects, &self.scales),
                        0,
                        accent.gamma_multiply(0.35),
                    );
                }
            }
        }

        // Search hits: yellow, the current one orange.
        let visible = ui.clip_rect();
        for (n, h) in self.hits.iter().enumerate() {
            let Some(page_rect) = self.rects.get(h.page) else {
                continue;
            };
            if !visible.intersects(page_rect.translate(origin.to_vec2())) {
                continue;
            }
            let current = n + 1 == self.match_index;
            for r in &h.rects {
                // The em box is taller than the letters; .hit draws a little over the line.
                let sr = screen(h.page, *r, &self.rects, &self.scales);
                if !ui.is_rect_visible(sr) {
                    continue;
                }
                if current {
                    painter.rect(
                        sr,
                        2,
                        Color32::from_rgba_unmultiplied(0xf0, 0x8a, 0x24, 140),
                        Stroke::new(1.5, Color32::from_rgb(0xf0, 0x8a, 0x24)),
                        StrokeKind::Outside,
                    );
                } else {
                    painter.rect_filled(
                        sr,
                        2,
                        Color32::from_rgba_unmultiplied(0xf2, 0xc2, 0x30, 107),
                    );
                }
            }
        }

        // The SyncTeX boxes: 1.8 s once the target page texture is ready (fading over the last
        // 40 %), with a 4.0 s hard cap from request time (`BD-10`, `BD-13`). Expire out-of-range
        // pages BEFORE bounds-gating so an invalid page never spins at 33 FPS forever (`BUG-092`).
        if let Some((page, rects, mut timer)) = self.highlight.take() {
            let now = ui.input(|i| i.time);
            let total_elapsed = (now - timer.requested_at).max(0.0);
            if page >= self.pages.len()
                || page >= self.rects.len()
                || rects.is_empty()
                || total_elapsed > HIGHLIGHT_MAX_SECS
            {
                // Expired or out-of-range: leave cleared.
            } else {
                if timer.rendered_at.is_none()
                    && self.shown > 0
                    && self.tex.get(&page).is_some_and(|t| t.doc == self.shown)
                {
                    timer.rendered_at = Some(now);
                }
                let expired = timer
                    .rendered_at
                    .is_some_and(|r| (now - r).max(0.0) > HIGHLIGHT_VISIBLE_SECS);
                if !expired {
                    let o = match timer.rendered_at {
                        Some(r) => {
                            let t = (now - r).max(0.0) as f32;
                            if t < 1.08 {
                                1.0
                            } else {
                                (1.0 - (t - 1.08) / 0.72).clamp(0.0, 1.0)
                            }
                        }
                        None => 1.0,
                    };
                    for &r in &rects {
                        let sr = screen(page, r, &self.rects, &self.scales).expand2(vec2(4.0, 3.0));
                        painter.rect(
                            sr,
                            CornerRadius::same(3),
                            accent.gamma_multiply(0.22 * o),
                            Stroke::new(1.5, accent.gamma_multiply(o)),
                            StrokeKind::Outside,
                        );
                    }
                    self.highlight = Some((page, rects, timer));
                }
            }
        }

        // Clicks: a link goes there (even with Ctrl/Cmd held); a double-click or Ctrl/Cmd-click
        // away from a link asks for the source.
        let sync = resp.double_clicked()
            || (resp.clicked() && ui.input(|i| i.modifiers.command) && over_link.is_none());
        if sync {
            self.selection = None;
            self.copy_waiting = false;
            if let Some((i, pt)) = resp.interact_pointer_pos().and_then(at) {
                *event = Some(Event::SourceClick(i + 1, pt.x, pt.y));
            }
        } else if resp.clicked() {
            resp.request_focus();
            self.selection = None;
            self.copy_waiting = false;
            if let Some(t) = over_link
                && let Some(url) = self.goto_target(&t)
                && is_link_to_open(&url)
            {
                *event = Some(Event::OpenUrl(url));
            }
        }
    }
}
