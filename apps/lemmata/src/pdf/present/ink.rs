use super::*;

impl Presentation {
    pub(crate) fn has_strokes_on_slide(&self, slide_num: usize) -> bool {
        match self.deck_item(slide_num) {
            Some(DeckItem::Pdf(idx)) => self
                .store
                .annotations
                .get(&(idx + 1))
                .is_some_and(|v| !v.is_empty()),
            Some(DeckItem::Whiteboard(id)) => self
                .store
                .whiteboard(id)
                .is_some_and(|w| !w.strokes.is_empty()),
            None => false,
        }
    }

    pub(crate) fn can_undo_slide(&self, slide_num: usize) -> bool {
        self.has_strokes_on_slide(slide_num)
            || self
                .deck_item(slide_num)
                .is_some_and(|it| self.stroke_undo.get(&it).is_some_and(|ops| !ops.is_empty()))
    }

    pub(super) fn commit_stroke_on_slide(&mut self, slide_num: usize, stroke: StrokePath) {
        if stroke.points.is_empty() {
            return;
        }
        let mut stroke = stroke;
        stroke.points = simplify_stroke_points(&stroke.points);
        let Some(item) = self.deck_item(slide_num) else {
            return;
        };
        match item {
            DeckItem::Pdf(idx) => {
                self.store
                    .annotations
                    .entry(idx + 1)
                    .or_default()
                    .push(stroke);
            }
            DeckItem::Whiteboard(id) => {
                if let Some(wb) = self.store.whiteboard_mut(id) {
                    wb.strokes.push(stroke);
                } else {
                    return;
                }
            }
        }
        self.stroke_undo
            .entry(item)
            .or_default()
            .push(StrokeUndoOp::Added);
        self.mark_store_dirty();
        self.dirty_for_export = true;
    }

    pub(crate) fn toggle_tool(&mut self, tool: StageTool) {
        self.finish_active_stroke();
        self.tool = if self.tool == tool {
            StageTool::None
        } else {
            tool
        };
        if !matches!(
            self.tool,
            StageTool::Laser | StageTool::Spotlight | StageTool::Zoom
        ) {
            self.pointer_uv = None;
            self.pointer_at = None;
            self.pointer_source = None;
            self.laser_trail.clear();
        }
    }

    pub(crate) fn active_stroke_size(&self) -> StrokeSize {
        if self.tool == StageTool::Highlighter {
            self.store.highlighter_size
        } else {
            self.store.pen_size
        }
    }

    pub(crate) fn set_active_stroke_size(&mut self, size: StrokeSize) {
        if self.tool == StageTool::Highlighter {
            if self.store.highlighter_size != size {
                self.store.highlighter_size = size;
                self.mark_store_dirty();
            }
        } else if self.store.pen_size != size {
            self.store.pen_size = size;
            self.mark_store_dirty();
        }
    }

    pub(crate) fn step_active_stroke_size(&mut self, delta: isize) {
        let next = self.active_stroke_size().step(delta);
        self.set_active_stroke_size(next);
    }

    /// Undoes the last stroke OR restores annotations cleared via `Shift+C` on this slide
    /// (`BUG-091`).
    pub(crate) fn undo_stroke(&mut self) {
        let Some(item) = self.deck_item(self.page) else {
            return;
        };
        let op = self.stroke_undo.get_mut(&item).and_then(Vec::pop);
        if self.stroke_undo.get(&item).is_some_and(Vec::is_empty) {
            self.stroke_undo.remove(&item);
        }
        match op {
            Some(StrokeUndoOp::Cleared(restored)) => {
                match item {
                    DeckItem::Pdf(idx) => {
                        self.store
                            .annotations
                            .entry(idx + 1)
                            .or_default()
                            .extend(restored);
                    }
                    DeckItem::Whiteboard(id) => {
                        if let Some(wb) = self.store.whiteboard_mut(id) {
                            wb.strokes.extend(restored);
                        }
                    }
                }
                self.mark_store_dirty();
                self.dirty_for_export = true;
                self.set_status("Restored cleared annotations");
            }
            Some(StrokeUndoOp::Added) | None => match item {
                DeckItem::Pdf(idx) => {
                    let slide = idx + 1;
                    if let Some(list) = self.store.annotations.get_mut(&slide)
                        && list.pop().is_some()
                    {
                        if list.is_empty() {
                            self.store.annotations.remove(&slide);
                        }
                        self.mark_store_dirty();
                        self.dirty_for_export = true;
                    }
                }
                DeckItem::Whiteboard(id) => {
                    if let Some(wb) = self.store.whiteboard_mut(id)
                        && wb.strokes.pop().is_some()
                    {
                        self.mark_store_dirty();
                        self.dirty_for_export = true;
                    }
                }
            },
        }
    }

    /// Clears all strokes on the current slide and records them in `stroke_undo` so `Ctrl+Z` /
    /// `Cmd+Z` restores them cleanly (`BUG-091`).
    pub(crate) fn clear_slide_strokes(&mut self) {
        let Some(item) = self.deck_item(self.page) else {
            return;
        };
        let removed = match item {
            DeckItem::Pdf(idx) => self
                .store
                .annotations
                .remove(&(idx + 1))
                .unwrap_or_default(),
            DeckItem::Whiteboard(id) => self
                .store
                .whiteboard_mut(id)
                .map(|wb| std::mem::take(&mut wb.strokes))
                .unwrap_or_default(),
        };
        if !removed.is_empty() {
            self.stroke_undo
                .entry(item)
                .or_default()
                .push(StrokeUndoOp::Cleared(removed));
            self.mark_store_dirty();
            self.dirty_for_export = true;
            self.set_status("Cleared slide annotations · Ctrl+Z to undo");
        }
    }

    pub(crate) fn finish_active_stroke(&mut self) {
        self.stroke_anchor_uv = None;
        if let Some(stroke) = self.active_stroke.take()
            && !stroke.points.is_empty()
        {
            // Simplify first: `promote_active` hashes the geometry it is given, and the
            // committed annotation is hashed from its simplified points. With the raw points
            // a long stroke's promoted mask could never be reused.
            let mut stroke = stroke;
            stroke.points = simplify_stroke_points(&stroke.points);
            self.hl_cache.promote_active(&stroke, self.frame);
            self.commit_stroke_on_slide(self.page, stroke);
        } else {
            self.hl_cache.active.clear();
        }
    }
}

/// Snaps `end` cleanly to an exact horizontal or vertical line from `anchor` when within ~4 deg.
pub(super) fn snap_straight_line(anchor: [f32; 2], end: [f32; 2], slide_rect: Rect) -> [f32; 2] {
    let dx = (end[0] - anchor[0]) * slide_rect.width();
    let dy = (end[1] - anchor[1]) * slide_rect.height();
    if dy.abs() < dx.abs() * 0.07 {
        [end[0], anchor[1]]
    } else if dx.abs() < dy.abs() * 0.07 {
        [anchor[0], end[1]]
    } else {
        end
    }
}

/// Drops pointer samples closer than ~1.5 px to the previous kept point and caps the total, so a
/// long stroke is not persisted and exported as thousands of redundant segments.
pub(super) fn simplify_stroke_points(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    const MIN_STEP: f32 = 0.0015;
    const MAX_POINTS: usize = 1024;
    let mut out: Vec<[f32; 2]> = Vec::with_capacity(points.len().min(MAX_POINTS));
    for (i, &pt) in points.iter().enumerate() {
        let is_last = i + 1 == points.len();
        if let Some(l) = out.last().copied()
            && !is_last
        {
            let (dx, dy) = (pt[0] - l[0], pt[1] - l[1]);
            if dx * dx + dy * dy < MIN_STEP * MIN_STEP {
                continue;
            }
        }
        out.push(pt);
    }
    if out.len() > MAX_POINTS {
        let step = out.len() as f32 / MAX_POINTS as f32;
        let last = *out.last().expect("non-empty");
        let mut capped: Vec<[f32; 2]> = (0..MAX_POINTS)
            .map(|i| out[((i as f32) * step) as usize])
            .collect();
        capped[MAX_POINTS - 1] = last;
        out = capped;
    }
    out
}

pub(super) fn hash_highlighter_geometry(s: &StrokePath) -> u64 {
    let mut h = DefaultHasher::new();
    s.width.to_bits().hash(&mut h);
    s.points.len().hash(&mut h);
    for &[u, v] in &s.points {
        u.to_bits().hash(&mut h);
        v.to_bits().hash(&mut h);
    }
    h.finish()
}

/// Rasterizes a single highlighter stroke into an opaque white anti-aliased alpha mask cropped to
/// its tight pixel-aligned slide bounding box. Drawing the opaque mask first and tinting it once
/// on the GPU guarantees uniform translucency with smooth round caps/joins, phase-locked pixel
/// coordinates while dragging, and zero double-blending at endpoints, sharp turns, or loops.
pub(super) fn rasterize_highlighter_mask(
    s: &StrokePath,
    slide_size: egui::Vec2,
    ppp: f32,
) -> Option<(Rect, egui::ColorImage)> {
    if s.points.is_empty() || slide_size.x <= 1.0 || slide_size.y <= 1.0 {
        return None;
    }
    let w_pt = (s.width * slide_size.y).clamp(6.0, 72.0);
    let r_pt = w_pt * 0.5;
    let pad = r_pt + 2.0;

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &[u, v] in &s.points {
        let x = u * slide_size.x;
        let y = v * slide_size.y;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    min_x = (min_x - pad).clamp(0.0, slide_size.x);
    min_y = (min_y - pad).clamp(0.0, slide_size.y);
    max_x = (max_x + pad).clamp(0.0, slide_size.x);
    max_y = (max_y + pad).clamp(0.0, slide_size.y);
    if max_x - min_x <= 0.5 || max_y - min_y <= 0.5 {
        return None;
    }

    let max_side = 2048.0_f32;
    let mut scale = ppp.clamp(1.0, 3.0);
    let raw_w = max_x - min_x;
    let raw_h = max_y - min_y;
    if raw_w * scale > max_side {
        scale = max_side / raw_w;
    }
    if raw_h * scale > max_side {
        scale = scale.min(max_side / raw_h);
    }
    // Snap crop bounds to integer slide pixels so expanding the stroke during a drag never shifts
    // subpixel raster phase or snaps on mouse release.
    let px_min_x = (min_x * scale).floor();
    let px_min_y = (min_y * scale).floor();
    let px_max_x = (max_x * scale).ceil().max(px_min_x + 1.0);
    let px_max_y = (max_y * scale).ceil().max(px_min_y + 1.0);
    let px_w = (px_max_x - px_min_x) as u32;
    let px_h = (px_max_y - px_min_y) as u32;
    let origin_x = px_min_x / scale;
    let origin_y = px_min_y / scale;
    let cov_w = px_w as f32 / scale;
    let cov_h = px_h as f32 / scale;
    let uv_rect = Rect::from_min_size(
        pos2(origin_x / slide_size.x, origin_y / slide_size.y),
        vec2(cov_w / slide_size.x, cov_h / slide_size.y),
    );

    let mut pixmap = resvg::tiny_skia::Pixmap::new(px_w, px_h)?;
    let mut paint = resvg::tiny_skia::Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color(resvg::tiny_skia::Color::WHITE);
    let xform = resvg::tiny_skia::Transform::identity();
    let r_px = r_pt * scale;

    // Filter out sub-quarter-pixel duplicates so tiny pointer jitter never creates zero tangents.
    let mut pts_px: Vec<(f32, f32)> = Vec::with_capacity(s.points.len());
    for &[u, v] in &s.points {
        let px = u * slide_size.x * scale - px_min_x;
        let py = v * slide_size.y * scale - px_min_y;
        if pts_px.last().is_none_or(|&(lx, ly)| {
            let dx = px - lx;
            let dy = py - ly;
            dx * dx + dy * dy >= 0.0625
        }) {
            pts_px.push((px, py));
        }
    }
    if pts_px.is_empty() {
        return None;
    }

    if pts_px.len() == 1 {
        if let Some(circle) =
            resvg::tiny_skia::PathBuilder::from_circle(pts_px[0].0, pts_px[0].1, r_px.max(0.5))
        {
            pixmap.fill_path(
                &circle,
                &paint,
                resvg::tiny_skia::FillRule::Winding,
                xform,
                None,
            );
        }
    } else {
        let mut pb = resvg::tiny_skia::PathBuilder::new();
        pb.move_to(pts_px[0].0, pts_px[0].1);
        for &(px, py) in &pts_px[1..] {
            pb.line_to(px, py);
        }
        if let Some(path) = pb.finish() {
            let stroke = resvg::tiny_skia::Stroke {
                width: (w_pt * scale).max(1.0),
                line_cap: resvg::tiny_skia::LineCap::Round,
                line_join: resvg::tiny_skia::LineJoin::Round,
                ..Default::default()
            };
            pixmap.stroke_path(&path, &paint, &stroke, xform, None);
        }
        // Guard extreme hairpin reversals (>105 deg) against inner-fold winding cancellation by
        // sealing the sharp vertex with an opaque white disc (never double-darkens because the
        // mask is opaque and tinted only once on the GPU).
        for win in pts_px.windows(3) {
            let (ax, ay) = (win[1].0 - win[0].0, win[1].1 - win[0].1);
            let (bx, by) = (win[2].0 - win[1].0, win[2].1 - win[1].1);
            let al = (ax * ax + ay * ay).sqrt();
            let bl = (bx * bx + by * by).sqrt();
            if al > 1e-3
                && bl > 1e-3
                && (ax * bx + ay * by) / (al * bl) < -0.25
                && let Some(circle) =
                    resvg::tiny_skia::PathBuilder::from_circle(win[1].0, win[1].1, r_px.max(0.5))
            {
                pixmap.fill_path(
                    &circle,
                    &paint,
                    resvg::tiny_skia::FillRule::Winding,
                    xform,
                    None,
                );
            }
        }
    }

    let img =
        egui::ColorImage::from_rgba_premultiplied([px_w as usize, px_h as usize], pixmap.data());
    Some((uv_rect, img))
}

pub(super) fn paint_stroke(
    ctx: &egui::Context,
    painter: &egui::Painter,
    slide_rect: Rect,
    s: &StrokePath,
    hl_cache: &mut HighlighterCache,
    frame: u64,
    is_active: bool,
) {
    if s.points.is_empty() {
        return;
    }
    if s.highlighter {
        let slide_size = slide_rect.size();
        if slide_size.x <= 1.0 || slide_size.y <= 1.0 {
            return;
        }
        let ppp = ctx.pixels_per_point().clamp(1.0, 3.0);
        let geom_hash = hash_highlighter_geometry(s);
        let slide_px_w = (slide_size.x * ppp).round().max(1.0) as u32;
        let slide_px_h = (slide_size.y * ppp).round().max(1.0) as u32;
        let size_key = (slide_px_w, slide_px_h);

        let (tex_id, uv_rect) = if is_active {
            let needs_update = hl_cache
                .active
                .get(&size_key)
                .is_none_or(|slot| slot.geom_hash != geom_hash);
            if needs_update {
                let Some((uv_rect, img)) = rasterize_highlighter_mask(s, slide_size, ppp) else {
                    return;
                };
                if let Some(slot) = hl_cache.active.get_mut(&size_key) {
                    let bytes = img.size[0] * img.size[1] * 4;
                    slot.tex.set(img, egui::TextureOptions::LINEAR);
                    slot.geom_hash = geom_hash;
                    slot.uv_rect = uv_rect;
                    slot.last_used = frame;
                    slot.bytes = bytes;
                } else {
                    if hl_cache.active.len() >= MAX_ACTIVE_HIGHLIGHTER_SLOTS
                        && let Some(&oldest) = hl_cache
                            .active
                            .iter()
                            .min_by_key(|(_, v)| v.last_used)
                            .map(|(k, _)| k)
                    {
                        hl_cache.active.remove(&oldest);
                    }
                    let bytes = img.size[0] * img.size[1] * 4;
                    let tex = ctx.load_texture(
                        format!("present-hl-active-{slide_px_w}x{slide_px_h}"),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    hl_cache.active.insert(
                        size_key,
                        ActiveHighlightMask {
                            geom_hash,
                            uv_rect,
                            tex,
                            last_used: frame,
                            bytes,
                        },
                    );
                }
            }
            let Some(slot) = hl_cache.active.get_mut(&size_key) else {
                return;
            };
            slot.last_used = frame;
            (slot.tex.id(), slot.uv_rect)
        } else {
            let key = (geom_hash, slide_px_w, slide_px_h);
            if !hl_cache.committed.contains_key(&key) {
                let Some((uv_rect, img)) = rasterize_highlighter_mask(s, slide_size, ppp) else {
                    return;
                };
                let bytes = img.size[0] * img.size[1] * 4;
                let tex = ctx.load_texture(
                    format!("present-hl-{geom_hash:x}-{slide_px_w}x{slide_px_h}"),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                hl_cache.insert_committed(
                    key,
                    CachedHighlightMask {
                        tex,
                        uv_rect,
                        last_used: frame,
                        bytes,
                    },
                );
                hl_cache.trim();
            }
            // `trim` keeps at least the newest mask, so this is the one just inserted.
            let Some(entry) = hl_cache.committed.get_mut(&key) else {
                return;
            };
            entry.last_used = frame;
            (entry.tex.id(), entry.uv_rect)
        };

        let dest = Rect::from_min_max(
            pos2(
                slide_rect.left() + uv_rect.left() * slide_rect.width(),
                slide_rect.top() + uv_rect.top() * slide_rect.height(),
            ),
            pos2(
                slide_rect.left() + uv_rect.right() * slide_rect.width(),
                slide_rect.top() + uv_rect.bottom() * slide_rect.height(),
            ),
        );
        let base = s.color.color32();
        let tint = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), HIGHLIGHTER_ALPHA);
        painter.image(
            tex_id,
            dest,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            tint,
        );
        return;
    }

    let width = (s.width * slide_rect.height()).clamp(1.5, 28.0);
    let color = s.color.color32();
    if s.points.len() == 1 {
        painter.circle_filled(from_norm(s.points[0], slide_rect), width * 0.5, color);
        return;
    }
    let pts: Vec<Pos2> = s.points.iter().map(|&p| from_norm(p, slide_rect)).collect();
    painter.add(egui::Shape::line(
        pts.clone(),
        egui::Stroke::new(width, color),
    ));
    // Round caps at endpoints.
    painter.circle_filled(pts[0], width * 0.5, color);
    if let Some(&last) = pts.last() {
        painter.circle_filled(last, width * 0.5, color);
    }
}
