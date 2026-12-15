use super::*;

impl Presentation {
    pub(super) fn deck_cache_key(&self) -> DeckCacheKey {
        let wb_len = self.store.whiteboards.len();
        let wb_hash = if wb_len == 0 {
            0
        } else {
            let mut h = DefaultHasher::new();
            for wb in &self.store.whiteboards {
                wb.id.hash(&mut h);
                wb.after_pdf_page.hash(&mut h);
            }
            h.finish()
        };
        DeckCacheKey {
            pdf_pages: self.sizes.len(),
            wb_len,
            wb_hash,
        }
    }

    pub(super) fn ensure_deck_cache(&self) {
        let key = self.deck_cache_key();
        {
            let cache = self.deck_cache.borrow();
            if cache.valid && cache.key == key {
                return;
            }
        }
        let items: Arc<[DeckItem]> = self.store.build_deck(self.sizes.len()).into();
        let mut cache = self.deck_cache.borrow_mut();
        cache.items = items;
        cache.key = key;
        cache.valid = true;
        #[cfg(test)]
        {
            cache.rebuilds += 1;
        }
    }

    pub(crate) fn invalidate_deck_cache(&self) {
        self.deck_cache.borrow_mut().valid = false;
    }

    /// Ordered logical deck interleaving PDF pages and inserted blank whiteboard slides.
    /// Cached in `deck_cache` so per-slide loops never re-allocate (`BUG-174`).
    pub(crate) fn deck_items(&self) -> Arc<[DeckItem]> {
        self.ensure_deck_cache();
        Arc::clone(&self.deck_cache.borrow().items)
    }

    /// 1-based lookup into the logical deck.
    pub(crate) fn deck_item(&self, slide_num: usize) -> Option<DeckItem> {
        let idx = slide_num.checked_sub(1)?;
        self.ensure_deck_cache();
        self.deck_cache.borrow().items.get(idx).copied()
    }

    /// Maps any logical `DeckItem` to its current 1-based position in the deck (`BUG-087`).
    pub(crate) fn deck_index_for_item(&self, item: DeckItem) -> Option<usize> {
        self.ensure_deck_cache();
        self.deck_cache
            .borrow()
            .items
            .iter()
            .position(|&it| it == item)
            .map(|i| i + 1)
    }

    /// Current 1-based deck index of `frozen_page`, if frozen and still in the deck (`BUG-087`).
    pub(crate) fn frozen_deck_page(&self) -> Option<usize> {
        self.frozen_page
            .and_then(|item| self.deck_index_for_item(item))
    }

    pub(crate) fn current_pdf_page(&self) -> Option<usize> {
        match self.deck_item(self.page)? {
            DeckItem::Pdf(idx) => Some(idx + 1),
            DeckItem::Whiteboard(_) => None,
        }
    }

    pub(crate) fn current_whiteboard_id(&self) -> Option<usize> {
        match self.deck_item(self.page)? {
            DeckItem::Whiteboard(id) => Some(id),
            DeckItem::Pdf(_) => None,
        }
    }

    /// Maps a 1-based PDF page number to its 1-based position in the logical deck.
    pub(crate) fn deck_index_for_pdf_page(&self, pdf_page_1based: usize) -> Option<usize> {
        let target = pdf_page_1based.checked_sub(1)?;
        self.deck_index_for_item(DeckItem::Pdf(target))
    }

    /// Inserts a fresh blank whiteboard slide immediately after the current slide, switches to it,
    /// and arms the Pen tool so the presenter can start writing at once.
    pub(crate) fn insert_whiteboard_after_current(&mut self) {
        self.finish_active_stroke();
        self.commit_editing_notes();
        self.record_current_slide_time();
        let current = self.deck_item(self.page);
        let after_pdf_page = match current {
            Some(DeckItem::Pdf(idx)) => idx + 1,
            Some(DeckItem::Whiteboard(id)) => self
                .store
                .whiteboard(id)
                .map_or(self.sizes.len(), |w| w.after_pdf_page),
            None => 0,
        };
        let id = self.store.next_whiteboard_id();
        // build_deck orders boards sharing an anchor by Vec order.
        let boards = &self.store.whiteboards;
        let at = match current {
            Some(DeckItem::Whiteboard(cur)) => {
                boards.iter().position(|w| w.id == cur).map(|i| i + 1)
            }
            _ => boards
                .iter()
                .position(|w| w.after_pdf_page == after_pdf_page),
        }
        .unwrap_or(boards.len());
        self.store.whiteboards.insert(
            at,
            WhiteboardSlide {
                id,
                after_pdf_page,
                grid: false,
                strokes: Vec::new(),
            },
        );
        self.invalidate_deck_cache();
        let new_slide = self
            .deck_index_for_item(DeckItem::Whiteboard(id))
            .unwrap_or(self.page);
        self.mark_store_dirty();
        self.dirty_for_export = true;
        self.overview = false;
        self.view_menu_open = false;
        self.go(new_slide as f64);
        if !matches!(self.tool, StageTool::Pen | StageTool::Highlighter) {
            self.tool = StageTool::Pen;
        }
        self.set_status("Added blank whiteboard slide");
    }

    /// Removes an inserted whiteboard slide cleanly while preserving frozen slide & timing
    /// identities (`BUG-087`).
    pub(crate) fn remove_whiteboard(&mut self, id: usize) {
        self.finish_active_stroke();
        self.commit_editing_notes();
        self.record_current_slide_time();
        let cur_item = self.deck_item(self.page);
        let before_len = self.store.whiteboards.len();
        self.store.whiteboards.retain(|w| w.id != id);
        if self.store.whiteboards.len() != before_len {
            self.invalidate_deck_cache();
            let removed_item = DeckItem::Whiteboard(id);
            if self.frozen_page == Some(removed_item) {
                self.frozen_page = None;
            }
            self.slide_timings.remove(&removed_item);
            self.stroke_undo.remove(&removed_item);
            let new_total = self.total();
            if let Some(item) = cur_item
                && item != removed_item
                && let Some(pos) = self.deck_index_for_item(item)
            {
                self.page = pos;
            } else {
                self.page = self.page.min(new_total.max(1));
            }
            self.slide_entered_at = Instant::now();
            self.mark_store_dirty();
            self.dirty_for_export = true;
            self.set_status("Removed whiteboard slide");
        }
    }

    pub(crate) fn toggle_whiteboard_grid(&mut self, id: usize) {
        if let Some(wb) = self.store.whiteboard_mut(id) {
            wb.grid = !wb.grid;
            self.mark_store_dirty();
            self.dirty_for_export = true;
        }
    }

    /// Returns `(1-based deck slide, section title)` for every PDF outline bookmark.
    pub(crate) fn deck_sections(&self) -> Vec<(usize, &str)> {
        self.sections
            .iter()
            .filter_map(|(&pdf_page, title)| {
                self.deck_index_for_pdf_page(pdf_page)
                    .map(|deck_slide| (deck_slide, title.as_str()))
            })
            .collect()
    }

    /// Active section title for any 1-based deck slide (including whiteboards inside a section).
    pub(crate) fn section_for_deck(&self, slide_num: usize) -> Option<&str> {
        let pdf_num = match self.deck_item(slide_num)? {
            DeckItem::Pdf(idx) => idx + 1,
            DeckItem::Whiteboard(id) => self.store.whiteboard(id)?.after_pdf_page,
        };
        if pdf_num == 0 {
            return None;
        }
        self.section_for(pdf_num)
    }

    /// Jumps to the next (`dir > 0`) or previous (`dir < 0`) PDF outline section.
    pub(crate) fn jump_section(&mut self, dir: isize) {
        let secs = self.deck_sections();
        if secs.is_empty() {
            return;
        }
        let target = if dir > 0 {
            secs.iter().find(|&&(s, _)| s > self.page).map(|&(s, _)| s)
        } else {
            secs.iter().rfind(|&&(s, _)| s < self.page).map(|&(s, _)| s)
        };
        if let Some(slide) = target {
            self.go(slide as f64);
        }
    }

    /// Slide and optional speaker-notes region for 0-based `page`.
    pub fn page_regions(&self, page: usize) -> (Region, Option<Region>) {
        self.sizes.get(page).map_or((Region::Full, None), |s| {
            regions_swapped(s.x, s.y, self.store.swap_notes_half)
        })
    }

    /// Width over height of the slide shown for 1-based deck `slide_num`: its own page's slide
    /// half for a PDF page, the first page's for a whiteboard, 4:3 before anything has loaded.
    pub(crate) fn slide_aspect(&self, slide_num: usize) -> f32 {
        let size = match self.deck_item(slide_num) {
            Some(DeckItem::Pdf(idx)) => self.sizes.get(idx),
            _ => self.sizes.first(),
        };
        size.map(|s| {
            let (r, _) = regions_swapped(s.x, s.y, self.store.swap_notes_half);
            let (w, h, _) = region_size(s.x, s.y, r);
            if w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite() {
                w / h
            } else {
                4.0 / 3.0
            }
        })
        .unwrap_or(4.0 / 3.0)
    }

    /// Active section title for a 1-based slide number from the PDF outline.
    pub fn section_for(&self, slide: usize) -> Option<&str> {
        self.sections
            .range(..=slide)
            .next_back()
            .map(|(_, title)| title.as_str())
    }

    /// The slide currently displayed on the audience screen (respects Freeze).
    pub fn audience_page(&self) -> usize {
        self.frozen_deck_page()
            .unwrap_or(self.page)
            .clamp(1, self.total().max(1))
    }

    /// Total logical slides matching `PresenterStore::build_deck(self.sizes.len())` (`BUG-170`).
    pub fn total(&self) -> usize {
        self.ensure_deck_cache();
        self.deck_cache.borrow().items.len()
    }
}
