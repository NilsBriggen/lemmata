use super::*;

impl Presentation {
    /// Bumps the render epoch and forgets pending requests: renders for slides the user has left
    /// are moot and must not queue ahead of the current slide. Cancelled jobs never report back,
    /// so `asked` has to be cleared as well.
    pub(super) fn invalidate_renders(&mut self) {
        self.epoch = self.engine.epoch.fetch_add(1, Ordering::Relaxed) + 1;
        self.asked.clear();
    }

    pub(super) fn texture_bytes(handle: &TextureHandle) -> usize {
        handle.size().iter().product::<usize>().saturating_mul(4)
    }

    pub(crate) fn tex_bytes(&self) -> usize {
        self.tex_used_bytes
    }

    pub(crate) fn receive(&mut self, ctx: &egui::Context) {
        let mut uploads = 0u8;
        while let Ok(d) = self.engine.rx.try_recv() {
            match d {
                Done::Loaded {
                    doc,
                    result: Ok((sizes, outline)),
                } => {
                    if doc != self.doc {
                        continue;
                    }
                    let old_item = self.deck_item(self.page);
                    self.has_any_notes = sizes.iter().any(|s| has_notes_page(s.x, s.y));
                    self.sizes = sizes;
                    self.invalidate_deck_cache();
                    self.sections = index_outline(&outline);
                    if let Some(prev_pages) = self.reload_prev_pdf_pages.take() {
                        self.initial_loaded = true;
                        self.preserve_position_after_reload(old_item);
                        let new_pages = self.sizes.len();
                        if prev_pages > 0 && new_pages != prev_pages {
                            let msg = format!(
                                "Slide count changed ({prev_pages} → {new_pages} pages) — check annotations & speaker notes."
                            );
                            // The toast is only painted by the presenter console; the
                            // workspace notice is visible in every presentation mode.
                            self.set_status(msg.clone());
                            self.pending_notice = Some(msg);
                        }
                    } else if self.initial_loaded {
                        self.preserve_position_after_reload(old_item);
                    } else {
                        self.initial_loaded = true;
                        let start_pdf = clamp_page(self.start as f64, self.sizes.len());
                        self.page = self
                            .deck_index_for_pdf_page(start_pdf)
                            .unwrap_or_else(|| clamp_page(self.start as f64, self.total()));
                    }
                }
                Done::Loaded {
                    doc,
                    result: Err(e),
                } => {
                    if doc != self.doc {
                        continue;
                    }
                    self.error = Some(e);
                }
                Done::Rendered {
                    doc,
                    page,
                    scale,
                    image,
                    ..
                } => {
                    if doc != self.doc {
                        continue;
                    }
                    let key = (page, scale_key(scale));
                    self.asked.remove(&key);
                    let t = ctx.load_texture(
                        format!("present-{page}-{}", key.1),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.frame = self.frame.saturating_add(1);
                    let bytes = Self::texture_bytes(&t);
                    if let Some((old, _)) = self.tex.insert(key, (t, self.frame)) {
                        // A re-render of the same (page, scale): the old handle is replaced.
                        let old_bytes = Self::texture_bytes(&old);
                        self.tex_shared.release(old_bytes);
                        self.tex_used_bytes = self.tex_used_bytes.saturating_sub(old_bytes);
                    }
                    self.tex_shared.add(bytes);
                    self.tex_used_bytes = self.tex_used_bytes.saturating_add(bytes);

                    // Keep up to MAX_RENDERED_SIZES_PER_PAGE sizes per page (audience, presenter,
                    // next card, Beamer notes card, filmstrip/overview, zoom lens) to avoid
                    // eviction thrash (`BUG-178`).
                    let mut sizes: Vec<_> = self
                        .tex
                        .iter()
                        .filter(|(k, _)| k.0 == page)
                        .map(|(k, (_, used))| (*used, *k))
                        .collect();
                    sizes.sort_unstable_by_key(|s| std::cmp::Reverse(*s));
                    for (_, k) in sizes.into_iter().skip(MAX_RENDERED_SIZES_PER_PAGE) {
                        if let Some((removed, _)) = self.tex.remove(&k) {
                            let bytes = Self::texture_bytes(&removed);
                            self.tex_shared.release(bytes);
                            self.tex_used_bytes = self.tex_used_bytes.saturating_sub(bytes);
                        }
                        self.asked.remove(&k);
                    }

                    // Resolve logical deck slides to 0-based PDF page indices so inserted
                    // whiteboards never shift eviction windows away from the active PDF slide.
                    let deck = self.deck_items();
                    let deck_len = deck.len();
                    let deck_pdf = |slide_num: usize| -> Option<usize> {
                        slide_num
                            .checked_sub(1)
                            .and_then(|idx| deck.get(idx))
                            .and_then(|&item| match item {
                                DeckItem::Pdf(p) => Some(p),
                                DeckItem::Whiteboard(_) => None,
                            })
                    };
                    let frozen_deck = self.frozen_deck_page();

                    if !self.overview && !self.store.filmstrip {
                        // Keep PDF pages corresponding to the deck window around current (page ± 2)
                        // and frozen (fp ± 1) slides; drop the rest.
                        let mut keep_pages = HashSet::new();
                        let cur_start = self.page.saturating_sub(2).max(1);
                        let cur_end = self.page.saturating_add(2).min(deck_len);
                        for s in cur_start..=cur_end {
                            if let Some(p) = deck_pdf(s) {
                                keep_pages.insert(p);
                            }
                        }
                        if let Some(fp) = frozen_deck {
                            let frz_start = fp.saturating_sub(1).max(1);
                            let frz_end = fp.saturating_add(1).min(deck_len);
                            for s in frz_start..=frz_end {
                                if let Some(p) = deck_pdf(s) {
                                    keep_pages.insert(p);
                                }
                            }
                        }
                        if let Some(p) = deck_pdf(self.audience_page()) {
                            keep_pages.insert(p);
                        }
                        let before_bytes = self.tex_used_bytes;
                        self.tex.retain(|k, _| keep_pages.contains(&k.0));
                        self.asked.retain(|k| keep_pages.contains(&k.0));
                        self.tex_used_bytes =
                            self.tex.values().map(|(t, _)| Self::texture_bytes(t)).sum();
                        self.tex_shared
                            .release(before_bytes.saturating_sub(self.tex_used_bytes));
                    }

                    // Enforce a global GPU texture byte budget even when Overview or Filmstrip
                    // is active, evicting least-recently-used textures while exempting the current
                    // slide, frozen slide, and next slide so active slides are never evicted.
                    let exempt_pages = [
                        deck_pdf(self.page),
                        frozen_deck.and_then(deck_pdf),
                        deck_pdf(self.page.saturating_add(1)),
                        deck_pdf(self.audience_page()),
                    ];
                    let is_exempt = |p: usize| exempt_pages.contains(&Some(p));
                    let mut total_bytes = self.tex_bytes();
                    while total_bytes > self.tex_budget || self.tex_shared.over() {
                        let victim = self
                            .tex
                            .iter()
                            .filter(|(k, _)| !is_exempt(k.0))
                            .min_by_key(|(k, (_, used))| (*used, *k))
                            .map(|(k, _)| *k);
                        let Some(victim) = victim else {
                            break;
                        };
                        if let Some((removed, _)) = self.tex.remove(&victim) {
                            let bytes = Self::texture_bytes(&removed);
                            total_bytes = total_bytes.saturating_sub(bytes);
                            self.tex_shared.release(bytes);
                            self.tex_used_bytes = self.tex_used_bytes.saturating_sub(bytes);
                        }
                        self.asked.remove(&victim);
                    }
                    // Cap GPU texture uploads per frame like PdfView so a burst of worker
                    // completions does not stall the presentation.
                    uploads += 1;
                    if uploads >= 2 {
                        ctx.request_repaint();
                        break;
                    }
                }
                _ => {}
            }
        }
    }
}

/// One render step: scale is quantised so a resize doesn't render every frame.
pub(super) fn scale_key(scale: f32) -> u32 {
    (scale * 16.0).round().max(1.0) as u32
}
