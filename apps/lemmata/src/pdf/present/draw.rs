use super::*;

impl Presentation {
    /// Draws page `page` (0-based), only `region` of it, fitted and centred in `rect`.
    /// Returns the actual rendered slide rectangle on screen.
    pub(crate) fn draw(
        &mut self,
        ui: &Ui,
        rect: Rect,
        page: usize,
        region: Region,
    ) -> Option<Rect> {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return None;
        }
        let size = *self.sizes.get(page)?;
        if !size.x.is_finite() || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0 {
            return None;
        }
        let (w, h, x) = region_size(size.x, size.y, region);
        let k = fit_scale(w, h, rect.width(), rect.height());
        if k <= 0.0 || !k.is_finite() {
            return None;
        }
        let shown = vec2(w * k, h * k);
        let at = Rect::from_center_size(rect.center(), shown);
        let scale = k * ui.ctx().pixels_per_point();
        let key = (page, scale_key(scale));
        self.frame += 1;
        if let Some((_, used)) = self.tex.get_mut(&key) {
            *used = self.frame;
        }
        if !self.tex.contains_key(&key) && self.asked.insert(key) {
            self.engine.send(Job::Render {
                doc: self.doc,
                page,
                scale: key.1 as f32 / 16.0,
                dark: false,
                epoch: Some((self.engine.epoch.clone(), self.epoch)),
                thumb: false,
            });
        }
        let tex = self.tex.get(&key).map(|(t, _)| t).or_else(|| {
            self.tex
                .iter()
                .filter(|(k, _)| k.0 == page)
                .max_by_key(|(k, _)| k.1)
                .map(|(_, (t, _))| t)
        });
        ui.painter().add(
            egui::Shadow {
                offset: [0, 3],
                blur: 10,
                spread: 0,
                color: Color32::from_black_alpha(44),
            }
            .as_shape(at, 2),
        );
        ui.painter().rect_filled(at, 2, Color32::WHITE);
        ui.painter().rect_stroke(
            at,
            2,
            egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(16, 24, 32, 22)),
            egui::StrokeKind::Inside,
        );
        if let Some(t) = tex {
            let u0 = x / size.x;
            let u1 = (x + w) / size.x;
            ui.painter().image(
                t.id(),
                at,
                Rect::from_min_max(pos2(u0, 0.0), pos2(u1, 1.0)),
                Color32::WHITE,
            );
        }
        Some(at)
    }

    /// Draws either a PDF slide or an inserted blank whiteboard slide for 1-based deck `slide_num`.
    /// Returns `(slide_rect, slide_region)` on screen.
    pub(crate) fn draw_deck_item(
        &mut self,
        ui: &Ui,
        rect: Rect,
        slide_num: usize,
    ) -> Option<(Rect, Region)> {
        match self.deck_item(slide_num)? {
            DeckItem::Pdf(page_idx) => {
                let (slide, _) = self.page_regions(page_idx);
                self.draw(ui, rect, page_idx, slide).map(|sr| (sr, slide))
            }
            DeckItem::Whiteboard(id) => {
                let grid = self.store.whiteboard(id).is_some_and(|w| w.grid);
                self.draw_whiteboard(ui, rect, grid)
                    .map(|sr| (sr, Region::Full))
            }
        }
    }

    /// Paints a blank drawable whiteboard slide matching the deck's aspect ratio, with optional
    /// subtle coordinate grid lines for neat derivations and diagrams.
    pub(super) fn draw_whiteboard(&self, ui: &Ui, rect: Rect, grid: bool) -> Option<Rect> {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return None;
        }
        let (w, h) = self
            .sizes
            .first()
            .map(|s| {
                let (r, _) = regions_swapped(s.x, s.y, self.store.swap_notes_half);
                let (rw, rh, _) = region_size(s.x, s.y, r);
                (rw, rh)
            })
            .filter(|&(w, h)| w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
            .unwrap_or((455.0, 256.0));
        let k = fit_scale(w, h, rect.width(), rect.height());
        if k <= 0.0 || !k.is_finite() {
            return None;
        }
        let at = Rect::from_center_size(rect.center(), vec2(w * k, h * k));
        ui.painter().add(
            egui::Shadow {
                offset: [0, 3],
                blur: 10,
                spread: 0,
                color: Color32::from_black_alpha(44),
            }
            .as_shape(at, 2),
        );
        ui.painter().rect_filled(at, 2, Color32::WHITE);
        if grid && at.width() >= 48.0 && at.height() >= 36.0 {
            let p = ui.painter().with_clip_rect(at);
            let step = (at.height() / 14.0).clamp(12.0, 34.0);
            let stroke = egui::Stroke::new(0.8, Color32::from_rgba_unmultiplied(42, 113, 164, 34));
            let mut x = at.left() + step;
            while x < at.right() - 1.0 {
                p.vline(x, at.y_range(), stroke);
                x += step;
            }
            let mut y = at.top() + step;
            while y < at.bottom() - 1.0 {
                p.hline(at.x_range(), y, stroke);
                y += step;
            }
        }
        ui.painter().rect_stroke(
            at,
            2,
            egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(16, 24, 32, 22)),
            egui::StrokeKind::Inside,
        );
        Some(at)
    }

    /// Updates laser/spotlight/zoom/pen/highlighter interaction on a displayed slide rectangle.
    /// Returns `true` if the pointer was consumed by a drawing/stage tool.
    pub(crate) fn interact_stage(
        &mut self,
        ui: &mut Ui,
        slide_rect: Rect,
        slide_num: usize,
        id_salt: &'static str,
        allow_draw: bool,
    ) -> bool {
        if self.tool == StageTool::None {
            return false;
        }
        let sense = match self.tool {
            StageTool::Laser | StageTool::Spotlight | StageTool::Zoom => {
                egui::Sense::click_and_drag()
            }
            StageTool::Pen | StageTool::Highlighter if allow_draw => egui::Sense::click_and_drag(),
            _ => egui::Sense::hover(),
        };
        let resp = ui.interact(slide_rect, ui.scope_id().with(id_salt), sense);
        match self.tool {
            StageTool::Laser | StageTool::Spotlight | StageTool::Zoom => {
                let active_pos = if resp.is_pointer_button_down_on() || resp.dragged() {
                    resp.interact_pointer_pos()
                        .or_else(|| ui.input(|i| i.pointer.latest_pos()))
                        .and_then(|p| to_norm(p, slide_rect))
                } else {
                    None
                };
                if let Some(pos) = active_pos {
                    let now = Instant::now();
                    self.pointer_uv = Some(pos);
                    self.pointer_at = Some(now);
                    self.pointer_source = Some(id_salt);
                    if self.tool == StageTool::Laser {
                        self.laser_trail.push_back((pos, now));
                        while self.laser_trail.len() > 14 {
                            self.laser_trail.pop_front();
                        }
                    }
                    ui.ctx().set_cursor_icon(egui::CursorIcon::None);
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(16));
                } else {
                    if self.pointer_source == Some(id_salt) {
                        self.pointer_uv = None;
                        self.pointer_at = None;
                        self.pointer_source = None;
                    }
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(if self.tool == StageTool::Zoom {
                            egui::CursorIcon::ZoomIn
                        } else {
                            egui::CursorIcon::Crosshair
                        });
                    }
                }
                true
            }
            StageTool::Pen | StageTool::Highlighter if allow_draw => {
                let is_hl = self.tool == StageTool::Highlighter;
                let width = if is_hl {
                    self.store.highlighter_size.highlighter_width()
                } else {
                    self.store.pen_size.pen_width()
                };
                let shift_held = ui.input(|i| i.modifiers.shift);
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                if resp.drag_started() {
                    let origin = ui
                        .input(|i| i.pointer.press_origin())
                        .and_then(|p| to_norm(p, slide_rect));
                    let cur = resp
                        .interact_pointer_pos()
                        .and_then(|p| to_norm(p, slide_rect));
                    if let Some(anchor) = origin.or(cur) {
                        self.stroke_anchor_uv = Some(anchor);
                        let mut pts = vec![anchor];
                        if let Some(uv) = cur
                            && uv != anchor
                        {
                            pts.push(if shift_held {
                                snap_straight_line(anchor, uv, slide_rect)
                            } else {
                                uv
                            });
                        }
                        self.active_stroke = Some(StrokePath {
                            color: self.pen_color,
                            width,
                            highlighter: is_hl,
                            points: pts,
                        });
                    }
                } else if resp.dragged() {
                    if let Some(uv) = resp
                        .interact_pointer_pos()
                        .and_then(|p| to_norm(p, slide_rect))
                    {
                        let anchor = *self.stroke_anchor_uv.get_or_insert(uv);
                        let stroke = self.active_stroke.get_or_insert_with(|| StrokePath {
                            color: self.pen_color,
                            width,
                            highlighter: is_hl,
                            points: Vec::new(),
                        });
                        if shift_held {
                            let snapped = snap_straight_line(anchor, uv, slide_rect);
                            stroke.points.clear();
                            stroke.points.push(anchor);
                            stroke.points.push(snapped);
                        } else {
                            let push = stroke.points.last().is_none_or(|last| {
                                let dx = last[0] - uv[0];
                                let dy = last[1] - uv[1];
                                dx * dx + dy * dy > 0.000012
                            });
                            if push {
                                stroke.points.push(uv);
                            }
                        }
                    }
                } else if resp.drag_stopped() {
                    self.stroke_anchor_uv = None;
                    if let Some(stroke) = self.active_stroke.take()
                        && !stroke.points.is_empty()
                    {
                        // Same order as `finish_active_stroke`: hash what will be committed.
                        let mut stroke = stroke;
                        stroke.points = simplify_stroke_points(&stroke.points);
                        self.hl_cache.promote_active(&stroke, self.frame);
                        self.commit_stroke_on_slide(slide_num, stroke);
                    } else {
                        self.hl_cache.active.clear();
                    }
                } else if resp.clicked()
                    && let Some(uv) = resp
                        .interact_pointer_pos()
                        .and_then(|p| to_norm(p, slide_rect))
                {
                    self.commit_stroke_on_slide(
                        slide_num,
                        StrokePath {
                            color: self.pen_color,
                            width,
                            highlighter: is_hl,
                            points: vec![uv],
                        },
                    );
                }
                true
            }
            _ => false,
        }
    }

    /// Paints persisted strokes, active drawing stroke, and live laser/spotlight/zoom overlay onto
    /// `slide_rect` for 1-based deck `slide_num`.
    pub(crate) fn paint_overlays(
        &mut self,
        ui: &Ui,
        slide_rect: Rect,
        slide_num: usize,
        show_live_pointer: bool,
    ) {
        let painter = ui.painter().with_clip_rect(slide_rect);
        let ctx = ui.ctx();
        let item = self.deck_item(slide_num);
        // 1. Committed strokes for this slide (PDF page or Whiteboard).
        match item {
            Some(DeckItem::Pdf(idx)) => {
                if let Some(strokes) = self.store.annotations.get(&(idx + 1)) {
                    for s in strokes {
                        paint_stroke(
                            ctx,
                            &painter,
                            slide_rect,
                            s,
                            &mut self.hl_cache,
                            self.frame,
                            false,
                        );
                    }
                }
            }
            Some(DeckItem::Whiteboard(id)) => {
                if let Some(wb) = self.store.whiteboard(id) {
                    for s in &wb.strokes {
                        paint_stroke(
                            ctx,
                            &painter,
                            slide_rect,
                            s,
                            &mut self.hl_cache,
                            self.frame,
                            false,
                        );
                    }
                }
            }
            None => {}
        }
        // 2. Active stroke being drawn on this slide.
        if slide_num == self.page
            && let Some(active) = &self.active_stroke
        {
            paint_stroke(
                ctx,
                &painter,
                slide_rect,
                active,
                &mut self.hl_cache,
                self.frame,
                true,
            );
        }
        if !show_live_pointer {
            return;
        }
        // Prune expired laser trail points.
        let now = Instant::now();
        while self
            .laser_trail
            .front()
            .is_some_and(|(_, t)| now.duration_since(*t).as_secs_f32() > 0.20)
        {
            self.laser_trail.pop_front();
        }
        let fresh_pointer = self
            .pointer_at
            .is_some_and(|t| now.duration_since(t).as_secs_f32() < 0.5);
        if !fresh_pointer {
            self.pointer_uv = None;
            self.pointer_source = None;
        }
        if !self.laser_trail.is_empty() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(16));
        } else if self.pointer_uv.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        // 3. Laser trail (fades smoothly right after button release) & active Laser / Spotlight / Zoom.
        if self.tool == StageTool::Laser && self.laser_trail.len() >= 2 {
            let pts: Vec<(Pos2, f32)> = self
                .laser_trail
                .iter()
                .map(|(p, t)| {
                    let age = now.duration_since(*t).as_secs_f32();
                    let a = (1.0 - age / 0.20).clamp(0.0, 1.0);
                    (from_norm(*p, slide_rect), a)
                })
                .collect();
            for win in pts.windows(2) {
                let a = (win[1].1 * 180.0) as u8;
                painter.line_segment(
                    [win[0].0, win[1].0],
                    egui::Stroke::new(
                        3.5 * win[1].1 + 1.5,
                        Color32::from_rgba_unmultiplied(255, 56, 56, a),
                    ),
                );
            }
        }
        if let Some(uv) = self.pointer_uv {
            let center = from_norm(uv, slide_rect);
            match self.tool {
                StageTool::Laser => {
                    let r = (slide_rect.height() * 0.014).clamp(6.0, 14.0);
                    painter.circle_filled(
                        center,
                        r * 1.9,
                        Color32::from_rgba_unmultiplied(255, 45, 45, 55),
                    );
                    painter.circle_filled(
                        center,
                        r,
                        Color32::from_rgba_unmultiplied(255, 48, 48, 220),
                    );
                    painter.circle_filled(
                        center,
                        r * 0.42,
                        Color32::from_rgba_unmultiplied(255, 235, 235, 255),
                    );
                }
                StageTool::Spotlight => {
                    let radius = (slide_rect.height() * 0.085).clamp(24.0, 76.0);
                    let outer_r = slide_rect.width().hypot(slide_rect.height()) + 4.0;
                    let scrim = Color32::from_rgba_unmultiplied(5, 8, 12, 165);
                    let segs: u32 = 48;
                    let mut mesh = egui::Mesh::default();
                    mesh.vertices.reserve((segs * 2) as usize);
                    mesh.indices.reserve((segs * 6) as usize);
                    for i in 0..segs {
                        let ang = (i as f32 / segs as f32) * std::f32::consts::TAU;
                        let (sin, cos) = ang.sin_cos();
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: pos2(center.x + radius * cos, center.y + radius * sin),
                            uv: egui::epaint::WHITE_UV,
                            color: scrim,
                        });
                    }
                    for i in 0..segs {
                        let ang = (i as f32 / segs as f32) * std::f32::consts::TAU;
                        let (sin, cos) = ang.sin_cos();
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: pos2(center.x + outer_r * cos, center.y + outer_r * sin),
                            uv: egui::epaint::WHITE_UV,
                            color: scrim,
                        });
                    }
                    for i in 0..segs {
                        let j = (i + 1) % segs;
                        mesh.indices
                            .extend_from_slice(&[i, j, segs + j, i, segs + j, segs + i]);
                    }
                    painter.add(egui::Shape::mesh(mesh));
                    painter.circle_stroke(
                        center,
                        radius,
                        egui::Stroke::new(
                            1.75,
                            Color32::from_rgba_unmultiplied(255, 255, 255, 195),
                        ),
                    );
                }
                StageTool::Zoom => {
                    self.paint_zoom_lens(ui, slide_rect, item, uv);
                }
                _ => {}
            }
        }
    }

    /// Paints a synced 2.4x magnifier lens centered on `uv` (clamped neatly inside `slide_rect`),
    /// requesting a high-resolution PDF texture so magnified plots and equations stay sharp.
    pub(super) fn paint_zoom_lens(
        &mut self,
        ui: &Ui,
        slide_rect: Rect,
        item: Option<DeckItem>,
        uv: [f32; 2],
    ) {
        let zoom = 2.4_f32;
        let lens_w = (slide_rect.width() * 0.36).clamp(110.0, 340.0);
        let lens_h = (slide_rect.height() * 0.36).clamp(84.0, 240.0);
        if slide_rect.width() < lens_w * 0.8 || slide_rect.height() < lens_h * 0.8 {
            return;
        }
        let target = from_norm(uv, slide_rect);
        let half = vec2(lens_w * 0.5, lens_h * 0.5);
        let cx = target.x.clamp(
            slide_rect.left() + half.x + 4.0,
            (slide_rect.right() - half.x - 4.0).max(slide_rect.left() + half.x + 4.0),
        );
        let cy = target.y.clamp(
            slide_rect.top() + half.y + 4.0,
            (slide_rect.bottom() - half.y - 4.0).max(slide_rect.top() + half.y + 4.0),
        );
        let lens = Rect::from_center_size(pos2(cx, cy), vec2(lens_w, lens_h));
        let rad = egui::CornerRadius::same(12);

        // Request a sharper 2.4x render of the PDF page so fine print stays razor sharp.
        let mut tex_and_region: Option<(egui::TextureId, f32, f32)> = None;
        if let Some(DeckItem::Pdf(page_idx)) = item
            && let Some(&size) = self.sizes.get(page_idx)
            && size.x > 0.0
            && size.y > 0.0
        {
            let (region, _) = self.page_regions(page_idx);
            let (rw, rh, rx) = region_size(size.x, size.y, region);
            let k = fit_scale(rw, rh, slide_rect.width(), slide_rect.height());
            let hi_scale = (k * zoom * ui.ctx().pixels_per_point()).clamp(0.5, 6.0);
            let key = (page_idx, scale_key(hi_scale));
            self.frame = self.frame.saturating_add(1);
            if !self.tex.contains_key(&key) && self.asked.insert(key) {
                self.engine.send(Job::Render {
                    doc: self.doc,
                    page: page_idx,
                    scale: key.1 as f32 / 16.0,
                    dark: false,
                    epoch: Some((self.engine.epoch.clone(), self.epoch)),
                    thumb: false,
                });
            }
            if let Some((t, used)) = self.tex.get_mut(&key) {
                *used = self.frame;
                tex_and_region = Some((t.id(), rx / size.x, rw / size.x));
            } else if let Some((_, (t, used))) = self
                .tex
                .iter_mut()
                .filter(|(k, _)| k.0 == page_idx)
                .max_by_key(|(k, _)| k.1)
            {
                *used = self.frame;
                tex_and_region = Some((t.id(), rx / size.x, rw / size.x));
            }
        }

        let painter = ui.painter().with_clip_rect(slide_rect);
        painter.add(
            egui::Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: Color32::from_black_alpha(120),
            }
            .as_shape(lens, rad),
        );
        painter.rect_filled(lens, rad, Color32::WHITE);

        // Compute virtual zoomed slide rectangle aligned so `uv` maps to `lens.center()`.
        let z_size = slide_rect.size() * zoom;
        let z_min = lens.center() - vec2(uv[0] * z_size.x, uv[1] * z_size.y);
        let z_slide = Rect::from_min_size(z_min, z_size);
        let lens_clip = ui.painter().with_clip_rect(lens.shrink(1.5));

        if let Some((tex_id, u_start, u_span)) = tex_and_region {
            lens_clip.image(
                tex_id,
                z_slide,
                Rect::from_min_max(pos2(u_start, 0.0), pos2(u_start + u_span, 1.0)),
                Color32::WHITE,
            );
        }
        // Magnify committed annotations inside the lens too.
        let ctx = ui.ctx();
        match item {
            Some(DeckItem::Pdf(idx)) => {
                if let Some(strokes) = self.store.annotations.get(&(idx + 1)) {
                    for s in strokes {
                        paint_stroke(
                            ctx,
                            &lens_clip,
                            z_slide,
                            s,
                            &mut self.hl_cache,
                            self.frame,
                            false,
                        );
                    }
                }
            }
            Some(DeckItem::Whiteboard(id)) => {
                if let Some(wb) = self.store.whiteboard(id) {
                    for s in &wb.strokes {
                        paint_stroke(
                            ctx,
                            &lens_clip,
                            z_slide,
                            s,
                            &mut self.hl_cache,
                            self.frame,
                            false,
                        );
                    }
                }
            }
            None => {}
        }

        painter.rect_stroke(
            lens,
            rad,
            egui::Stroke::new(2.0, Color32::from_rgb(0x2a, 0x71, 0xa4)),
            egui::StrokeKind::Inside,
        );
    }
}
