use super::*;

impl PdfView {
    // ---- Search ---------------------------------------------------------

    /// Finds `query` on pages whose text is ready, then merges the rest as they arrive.
    pub fn search(&mut self, query: &str, jump: bool) {
        self.query = query.to_owned();
        self.hits.clear();
        self.match_index = 0;
        self.pending_search_jump = false;
        if query.trim().is_empty() || self.shown == 0 {
            self.searching = false;
            // Derived text must not outlive the query, otherwise the next search skips these
            // pages in the sync-index loop and never finds their matches.
            self.search_text.clear();
            self.decorating.clear();
            return;
        }
        // BUG-089: index already-decorated pages synchronously so they search immediately without
        // dispatching redundant `Job::Decorate` work to hayro.
        for n in 0..self.pages.len() {
            if !self.search_text.contains_key(&n)
                && let Some((glyphs, _)) = self.deco.get(&n)
            {
                let (text, map) = page_text(glyphs);
                self.search_text.insert(n, folded_search_text(&text, map));
            }
        }
        let mut missing: Vec<usize> = (0..self.pages.len())
            .filter(|n| !self.search_text.contains_key(n) && self.decorating.insert(*n))
            .collect();
        // Nearest first: the pages in view get their hits and links before page 1 does.
        let here = self.current_page.saturating_sub(1);
        missing.sort_by_key(|&n| n.abs_diff(here));
        for n in missing {
            self.engine
                .as_ref()
                .expect("a PDF is loaded")
                .send(Job::Decorate {
                    doc: self.shown,
                    page: n,
                    epoch: None,
                });
        }
        self.searching = !self.decorating.is_empty();
        self.find(query, jump);
        if jump && self.hits.is_empty() && self.searching {
            self.pending_search_jump = true;
        }
    }

    pub(super) fn find(&mut self, query: &str, jump: bool) {
        // A new query invalidates every hit; re-running the same one (or merging an arriving
        // page) must keep the hits already found for pages whose glyphs were pruned.
        if self.hits_query != query {
            self.hits.clear();
            self.hits_query = query.to_owned();
        }
        self.match_index = 0;
        // Only pages whose text is indexed can match; others are merged as decoration arrives.
        let indexed: Vec<usize> = self.search_text.keys().copied().collect();
        for n in indexed {
            self.find_page(n);
        }
        if jump && !self.hits.is_empty() {
            let first = self
                .hits
                .iter()
                .position(|h| h.page + 1 >= self.current_page)
                .unwrap_or(0);
            self.step_to(first);
        }
    }

    pub(super) fn find_page(&mut self, n: usize) {
        // The current match stays the same one when hits are merged in before it.
        let current = self
            .match_index
            .checked_sub(1)
            .and_then(|i| self.hits.get(i))
            .map(|h| (h.page, h.rects[0]));
        self.find_page_hits(n);
        if let Some((page, rect)) = current
            && let Some(i) = self
                .hits
                .iter()
                .position(|h| h.page == page && h.rects[0] == rect)
        {
            self.match_index = i + 1;
        }
    }

    pub(super) fn find_page_hits(&mut self, n: usize) {
        // The glyphs of this page were pruned while it was off screen: keep the hits already
        // found for it (they carry their own rects) until the page is decorated again.
        if !self.deco.contains_key(&n) {
            return;
        }
        // Hits are kept sorted by page, so replace this page's slice without re-sorting
        // the whole list for every arriving decoration.
        let start = self.hits.partition_point(|h| h.page < n);
        let end = self.hits.partition_point(|h| h.page <= n);
        self.hits.drain(start..end);
        let mut found: Vec<Hit> = Vec::new();
        let q = self.query.trim().to_lowercase();
        let (Some((hay, map)), Some((glyphs, _))) = (self.search_text.get(&n), self.deco.get(&n))
        else {
            return;
        };
        let needle: Vec<char> = q.chars().collect();
        if needle.is_empty() || hay.len() != map.len() {
            return;
        }
        let mut at = 0;
        while at + needle.len() <= hay.len() {
            if hay[at..at + needle.len()] == needle[..] {
                let mut rects: Vec<Rect> = Vec::new();
                for &gi in map[at..at + needle.len()]
                    .iter()
                    .filter(|&&g| g != u32::MAX)
                {
                    let r = glyphs[gi as usize].rect;
                    match rects.last_mut() {
                        Some(l) if (l.center().y - r.center().y).abs() < r.height() * 0.5 => {
                            *l = l.union(r)
                        }
                        _ => rects.push(r),
                    }
                }
                if !rects.is_empty() {
                    found.push(Hit { page: n, rects });
                }
                at += needle.len();
            } else {
                at += 1;
            }
        }
        self.hits.splice(start..start, found);
    }

    pub fn match_count(&self) -> usize {
        self.hits.len()
    }

    pub(super) fn step_to(&mut self, index: usize) {
        if self.hits.is_empty() {
            return;
        }
        let i = index % self.hits.len();
        self.match_index = i + 1;
        let h = &self.hits[i];
        if let Some(target) = self.sync_scroll_target(h.page, &h.rects) {
            self.jump = Some(Jump::Smooth(target));
        }
    }

    pub fn search_step(&mut self, dir: isize) {
        self.pending_search_jump = false;
        let n = self.hits.len() as isize;
        if n > 0 {
            self.step_to((self.match_index as isize - 1 + dir).rem_euclid(n) as usize);
        }
    }

    pub fn clear_search(&mut self) {
        self.query.clear();
        self.hits.clear();
        self.search_text.clear();
        self.match_index = 0;
        self.searching = false;
        self.pending_search_jump = false;
    }
}

/// Lowercases `text` character-by-character while duplicating the originating glyph index for
/// case-expanding Unicode letters (e.g. `İ` → `i\u{307}`, `ẞ` → `ß`), so `chars.len() == map.len()`.
/// Glyph indices are `u32` (`u32::MAX` for an inferred space) to keep the per-page map compact.
pub(super) fn folded_search_text(text: &str, map: Vec<Option<usize>>) -> (Vec<char>, Vec<u32>) {
    let mut chars = Vec::with_capacity(text.len());
    let mut out_map = Vec::with_capacity(map.len());
    for (ch, glyph) in text.chars().zip(map) {
        for lc in ch.to_lowercase() {
            chars.push(lc);
            out_map.push(glyph.map_or(u32::MAX, |g| g as u32));
        }
    }
    (chars, out_map)
}
