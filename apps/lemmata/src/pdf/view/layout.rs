use super::*;

impl PdfView {
    pub(super) fn two_up(&self) -> bool {
        self.layout != Layout::Single && self.pages.len() > 1
    }

    pub(super) fn scale_for(&self, size: Vec2) -> f32 {
        let cols = if self.two_up() { 2.0 } else { 1.0 };
        let avail_w = ((self.client.x - 48.0 - GAP * (cols - 1.0)) / cols).max(160.0);
        let avail_h = (self.client.y - 40.0).max(160.0);
        let sx = if size.x.is_finite() && size.x > 0.0 {
            size.x
        } else {
            1.0
        };
        let sy = if size.y.is_finite() && size.y > 0.0 {
            size.y
        } else {
            1.0
        };
        match self.fit {
            Fit::Width => avail_w / sx,
            Fit::Page => (avail_w / sx).min(avail_h / sy),
            Fit::Zoom(z) => z * PT,
        }
    }

    /// Where every page goes for the pane's size.
    pub(super) fn relayout(&mut self) {
        let key = (self.shown, self.fit, self.layout, self.client);
        if self.layout_key == Some(key) {
            return;
        }
        self.layout_key = Some(key);
        #[cfg(test)]
        {
            self.relayout_calls += 1;
        }
        let n = self.pages.len();
        self.scales = self.pages.iter().map(|&s| self.scale_for(s)).collect();
        let sizes: Vec<Vec2> = self
            .pages
            .iter()
            .zip(&self.scales)
            .map(|(s, k)| *s * *k)
            .collect();
        self.rects = vec![Rect::NOTHING; n];
        if n == 0 {
            self.content = Vec2::ZERO;
            return;
        }
        let cur_idx = self.current_page.saturating_sub(1).min(n - 1);
        self.percent = (self.scales[cur_idx] / PT * 100.0).round() as u32;
        if !self.two_up() {
            let w = sizes.iter().map(|s| s.x).fold(0.0, f32::max);
            let width = (w + 2.0 * PAD_X).max(self.client.x);
            let mut y = PAD_TOP;
            for (i, s) in sizes.iter().enumerate() {
                self.rects[i] = Rect::from_min_size(pos2((width - s.x) / 2.0, y), *s);
                y += s.y + GAP;
            }
            self.content = vec2(width, y - GAP + PAD_BOTTOM);
            return;
        }
        // Two columns: the left one's pages sit at its right edge, the right one's at its left.
        let cell = |i: usize| match self.layout {
            Layout::SpreadFirst => (i / 2, i % 2),
            _ => (i.div_ceil(2), (i + 1) % 2),
        };
        let rows = cell(n - 1).0 + 1;
        let mut cols = [0.0f32; 2];
        let mut heights = vec![0.0f32; rows];
        for (i, s) in sizes.iter().enumerate() {
            let (r, c) = cell(i);
            cols[c] = cols[c].max(s.x);
            heights[r] = heights[r].max(s.y);
        }
        let grid = cols[0] + GAP + cols[1];
        let width = (grid + 2.0 * PAD_X).max(self.client.x);
        let left = (width - grid) / 2.0;
        let mut tops = Vec::with_capacity(rows);
        let mut y = PAD_TOP;
        for h in &heights {
            tops.push(y);
            y += h + GAP;
        }
        for (i, s) in sizes.iter().enumerate() {
            let (r, c) = cell(i);
            let x = if c == 0 {
                left + cols[0] - s.x
            } else {
                left + cols[0] + GAP
            };
            self.rects[i] = Rect::from_min_size(pos2(x, tops[r]), *s);
        }
        self.content = vec2(width, y - GAP + PAD_BOTTOM);
    }

    pub(super) fn vertical_page_range(&self, area: Rect) -> std::ops::Range<usize> {
        let columns = if self.two_up() { 2 } else { 1 };
        let next = self.rects.partition_point(|r| r.top() < area.min.y);
        let first = next.saturating_sub(columns);
        let last = self.rects.partition_point(|r| r.top() < area.max.y);
        first..last
    }

    pub(super) fn page_after(&self, y: f32) -> Option<usize> {
        let columns = if self.two_up() { 2 } else { 1 };
        let next = self.rects.partition_point(|r| r.top() <= y);
        let first = next.saturating_sub(columns);
        (first..next)
            .find(|&i| self.rects[i].bottom() > y)
            .or((next < self.rects.len()).then_some(next))
    }

    /// Finds the document page and PDF-point coordinates under `viewport` at scroll `offset`.
    pub(super) fn anchor_at(
        &self,
        viewport: egui::Pos2,
        offset: Vec2,
    ) -> Option<(usize, egui::Pos2, egui::Pos2)> {
        if self.rects.is_empty() {
            return None;
        }
        let content = viewport + offset;
        // Rects are sorted by top, so only the rows around the point can contain it.
        let columns = if self.two_up() { 2 } else { 1 };
        let next = self.rects.partition_point(|r| r.top() <= content.y);
        let lo = next.saturating_sub(columns);
        let hi = (next + columns).min(self.rects.len());
        let page = (lo..hi)
            .find(|&i| self.rects[i].contains(content))
            .unwrap_or_else(|| {
                (lo..hi)
                    .min_by(|&a, &b| {
                        self.rects[a]
                            .distance_sq_to_pos(content)
                            .total_cmp(&self.rects[b].distance_sq_to_pos(content))
                    })
                    .unwrap_or(0)
            });
        let local = ((content - self.rects[page].min) / self.scales[page]).to_pos2();
        Some((page, local, viewport))
    }
}

/// Lowercases `text` character-by-character while duplicating the originating glyph index for
/// case-expanding Unicode letters (e.g. `İ` → `i\u{307}`, `ẞ` → `ß`), so `chars.len() == map.len()`.
/// The page index PageDown/PageUp lands on in Fit::Page: first page of the next/previous row,
/// so a two-page spread doesn't stop on its right half.
pub(super) fn row_step_target(rects: &[Rect], cur: usize, down: bool) -> usize {
    let top = rects[cur].top();
    if down {
        (cur + 1..rects.len())
            .find(|&j| rects[j].top() > top + 1.0)
            .unwrap_or(rects.len() - 1)
    } else {
        let Some(k) = (0..cur).rev().find(|&j| rects[j].top() < top - 1.0) else {
            return 0;
        };
        rects
            .iter()
            .position(|r| r.top() > rects[k].top() - 1.0)
            .unwrap_or(0)
    }
}
