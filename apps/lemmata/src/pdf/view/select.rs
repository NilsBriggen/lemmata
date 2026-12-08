use super::*;

impl PdfView {
    pub(super) fn clear_selection(&mut self) {
        self.selection = None;
        self.copy_waiting = false;
    }

    /// The glyph under a point, or the nearest one on the page.
    pub(super) fn glyph_near(&self, page: usize, pt: egui::Pos2) -> Option<usize> {
        let (glyphs, _) = self.deco.get(&page)?;
        glyphs
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                a.rect
                    .distance_sq_to_pos(pt)
                    .total_cmp(&b.rect.distance_sq_to_pos(pt))
            })
            .map(|(i, _)| i)
    }

    /// The selection's two ends in document order.
    pub(super) fn selected_span(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = self.selection?;
        Some((a.min(b), a.max(b)))
    }

    /// Ctrl+A: every page's text.
    pub(super) fn select_all(&mut self) {
        self.selection = Some(((0, 0), (self.pages.len() - 1, usize::MAX)));
    }

    /// Asks the engine for the text layers of selected pages that aren't loaded (pages scrolled
    /// past quickly, or all of them after Ctrl+A); true while some are still missing.
    pub(super) fn ask_selected_layers(&mut self) -> bool {
        let Some((lo, hi)) = self.selected_span() else {
            return false;
        };
        let mut missing = false;
        for page in lo.0..=hi.0.min(self.pages.len().saturating_sub(1)) {
            if self.deco.contains_key(&page) {
                continue;
            }
            missing = true;
            if let Some(engine) = &self.engine
                && self.decorating.insert(page)
            {
                engine.send(Job::Decorate {
                    doc: self.shown,
                    page,
                    epoch: None,
                });
            }
        }
        // Without an engine nothing more can come: copy what there is.
        missing && self.engine.is_some()
    }

    /// The selected text, pages joined by a line break; a page without text adds nothing.
    pub fn selected_text(&self) -> String {
        let Some((lo, hi)) = self.selected_span() else {
            return String::new();
        };
        (lo.0..=hi.0)
            .filter_map(|page| {
                let (glyphs, _) = self.deco.get(&page)?;
                let from = if page == lo.0 { lo.1 } else { 0 };
                let to = (if page == hi.0 { hi.1 } else { usize::MAX })
                    .min(glyphs.len().checked_sub(1)?);
                glyphs.get(from..=to).map(|g| page_text(g).0)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
