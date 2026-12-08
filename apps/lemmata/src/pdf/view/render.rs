use super::*;

impl PdfView {
    /// Invalidates in-flight thumbnail renders (they are keyed on the thumbnail epoch).
    pub(super) fn bump_thumb_epoch(&mut self) {
        if let Some(engine) = &self.engine {
            engine.thumb_epoch.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn texture_bytes_of(t: &Tex) -> usize {
        t.handle.size().iter().product::<usize>() * 4
    }

    pub(super) fn texture_bytes(textures: &HashMap<usize, Tex>) -> usize {
        textures.values().map(Self::texture_bytes_of).sum()
    }

    pub(super) fn bound_texture_map(&mut self, full: bool, budget: usize) {
        let viewport = Rect::from_min_size(pos2(self.scroll_x, self.scroll_y), self.client);
        let visible: HashSet<usize> = self
            .rects
            .iter()
            .enumerate()
            .filter(|(_, rect)| viewport.intersects(**rect))
            .map(|(page, _)| page)
            .collect();
        let current = self.current_page.saturating_sub(1);
        let textures = if full {
            &mut self.tex
        } else {
            &mut self.thumbs
        };
        while Self::texture_bytes(textures) > budget {
            let page = textures
                .keys()
                .filter(|page| !visible.contains(page))
                .max_by_key(|page| page.abs_diff(current))
                .copied();
            let Some(page) = page else { break };
            if let Some(t) = textures.remove(&page) {
                self.tex_budget.release(Self::texture_bytes_of(&t));
            }
            self.asked.remove(&(page, !full));
        }
    }

    /// The process-wide budget (`PDF-09`): while every surface together holds too much, give up
    /// this view's textures -- thumbnails first, then the pages farthest from the viewport.
    pub(super) fn bound_shared_budget(&mut self) {
        if !self.tex_budget.over() {
            return;
        }
        let viewport = Rect::from_min_size(pos2(self.scroll_x, self.scroll_y), self.client);
        let visible: HashSet<usize> = self
            .rects
            .iter()
            .enumerate()
            .filter(|(_, rect)| viewport.intersects(**rect))
            .map(|(page, _)| page)
            .collect();
        let current = self.current_page.saturating_sub(1);
        for full in [false, true] {
            loop {
                if !self.tex_budget.over() {
                    return;
                }
                let textures = if full {
                    &mut self.tex
                } else {
                    &mut self.thumbs
                };
                let page = textures
                    .keys()
                    .filter(|page| !visible.contains(page))
                    .max_by_key(|page| page.abs_diff(current))
                    .copied();
                let Some(page) = page else { break };
                if let Some(t) = textures.remove(&page) {
                    self.tex_budget.release(Self::texture_bytes_of(&t));
                }
                self.asked.remove(&(page, !full));
            }
        }
    }

    pub(super) fn bound_textures(&mut self) {
        const PAGE_BUDGET: usize = 256 * 1024 * 1024;
        const THUMB_BUDGET: usize = 64 * 1024 * 1024;
        self.bound_texture_map(true, PAGE_BUDGET);
        self.bound_texture_map(false, THUMB_BUDGET);
        self.bound_shared_budget();
    }

    /// Drops the text layer of pages outside `keep`, except pages of the current selection.
    /// Their search hits carry their own rects and `search_text` stays indexed, so a page
    /// scrolled back into view is re-decorated and re-matched without losing anything visible.
    pub(super) fn prune_text_layers(&mut self, keep: Rect) {
        let selected = self.selected_span().map(|(a, b)| a.0..=b.0);
        self.deco.retain(|i, _| {
            selected.as_ref().is_some_and(|s| s.contains(i))
                || self.rects.get(*i).is_some_and(|r| keep.intersects(*r))
        });
    }

    /// Takes what the engine finished.
    pub(super) fn receive(&mut self, ctx: &egui::Context) {
        let mut page_uploads = 0u8;
        let mut decorations = 0u8;
        loop {
            let Some(engine) = &self.engine else { return };
            let Ok(d) = engine.rx.try_recv() else {
                break;
            };
            match d {
                Done::Loaded { doc, result } => {
                    // Not ours, or one already shown: a repeat must not clear what's on screen.
                    if doc != self.sent || doc == self.shown {
                        continue;
                    }
                    match result {
                        Ok((pages, outline)) => {
                            let old_len = self.pages.len();
                            // Capture visual anchor BEFORE replacing `self.pages` so rebuilds
                            // keep the reader's exact vertical position (`BD-13`).
                            if old_len > 0
                                && !pages.is_empty()
                                && self.pending_anchor.is_none()
                                && self.pending_ratio.is_none()
                                && self.pending_page.is_none()
                                && !self.pending_box
                                && self.client.x > 0.0
                                && self.client.y > 0.0
                            {
                                let viewport = (self.client * 0.5).to_pos2();
                                let base_offset = match self.jump {
                                    Some(Jump::Offset(o)) => o,
                                    _ => vec2(self.scroll_x, self.scroll_y),
                                };
                                if let Some((page, local, viewport)) =
                                    self.anchor_at(viewport, base_offset)
                                    && let Some(size) = self.pages.get(page)
                                {
                                    let frac_x = if size.x > 0.0 {
                                        (local.x / size.x).clamp(0.0, 1.0)
                                    } else {
                                        0.5
                                    };
                                    let frac_y = if size.y > 0.0 {
                                        (local.y / size.y).clamp(0.0, 1.0)
                                    } else {
                                        0.0
                                    };
                                    self.pending_anchor = Some(Anchor::Reload {
                                        page,
                                        frac_x,
                                        frac_y,
                                        viewport,
                                    });
                                }
                            }
                            self.shown = doc;
                            self.error = None;
                            self.pages = pages;
                            self.outline = outline;
                            if self.pages.len() != old_len {
                                // Page count changed: avoid flashing wrong-page cached textures.
                                let released = Self::texture_bytes(&self.tex)
                                    + Self::texture_bytes(&self.thumbs);
                                self.tex_budget.release(released);
                                self.tex.clear();
                                self.thumbs.clear();
                            } else {
                                let before = Self::texture_bytes(&self.tex)
                                    + Self::texture_bytes(&self.thumbs);
                                self.tex.retain(|&n, _| n < self.pages.len());
                                self.thumbs.retain(|&n, _| n < self.pages.len());
                                let after = Self::texture_bytes(&self.tex)
                                    + Self::texture_bytes(&self.thumbs);
                                self.tex_budget.release(before - after);
                            }
                            // BUG-092: drop any highlight targeting a removed page immediately.
                            if self
                                .highlight
                                .as_ref()
                                .is_some_and(|(p, _, _)| *p >= self.pages.len())
                            {
                                self.highlight = None;
                            }
                            self.asked.clear();
                            self.deco.clear();
                            self.search_text.clear();
                            self.decorating.clear();
                            self.clear_selection();
                            self.pending_search_jump = false;
                            self.bump_thumb_epoch();
                            if self.png_wanted {
                                self.engine
                                    .as_ref()
                                    .expect("a PDF is loaded")
                                    .send(Job::Png { doc, width: 360.0 });
                            }
                            if !self.query.is_empty() {
                                self.search(&self.query.clone(), false);
                            }
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                Done::Rendered {
                    doc,
                    page,
                    scale,
                    dark,
                    thumb,
                    image,
                } => {
                    let was_asked = self.asked.remove(&(page, thumb));
                    if doc != self.shown {
                        continue;
                    }
                    // The page was resized or zoomed since this render was asked for: uploading
                    // it would only be replaced next frame, so drop it. (Unsolicited textures,
                    // e.g. from tests, are kept.)
                    if was_asked
                        && !thumb
                        && self.scales.get(page).is_some_and(|want| {
                            let want = want * ctx.pixels_per_point();
                            (want - scale).abs() > want * 0.005
                        })
                    {
                        continue;
                    }
                    let handle = ctx.load_texture(
                        format!("pdf-{page}-{thumb}"),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    let t = Tex {
                        handle,
                        scale,
                        dark,
                        doc,
                    };
                    let bytes = Self::texture_bytes_of(&t);
                    let old = if thumb {
                        self.thumbs.insert(page, t)
                    } else {
                        self.tex.insert(page, t)
                    };
                    if let Some(old) = old {
                        self.tex_budget.release(Self::texture_bytes_of(&old));
                    }
                    self.tex_budget.add(bytes);
                    if !thumb {
                        // Latch highlight render time as soon as the target page texture arrives.
                        if let Some((hl_page, _, timer)) = &mut self.highlight
                            && *hl_page == page
                            && timer.rendered_at.is_none()
                        {
                            timer.rendered_at = Some(ctx.input(|i| i.time));
                        }
                        page_uploads += 1;
                    }
                    self.bound_textures();
                    // Cap full-page GPU texture uploads per frame so simultaneous worker
                    // completions don't hitch scrolling or zooming.
                    if page_uploads >= 2 {
                        ctx.request_repaint();
                        break;
                    }
                }
                Done::Decorated {
                    doc,
                    page,
                    glyphs,
                    links,
                } => {
                    if doc != self.shown {
                        continue;
                    }
                    self.decorating.remove(&page);
                    self.deco.insert(page, (glyphs, links));
                    if !self.query.is_empty() {
                        let (text, map) = page_text(&self.deco[&page].0);
                        self.search_text
                            .insert(page, folded_search_text(&text, map));
                        self.find_page(page);
                        if self.pending_search_jump && !self.hits.is_empty() {
                            self.pending_search_jump = false;
                            let first = self
                                .hits
                                .iter()
                                .position(|h| h.page + 1 >= self.current_page)
                                .unwrap_or(0);
                            self.step_to(first);
                        }
                        if self.decorating.is_empty() {
                            self.searching = false;
                            self.pending_search_jump = false;
                        }
                    }
                    // Cap text-layer work per frame like page uploads: a burst of decorations
                    // each runs page_text + find_page and would stall the frame.
                    decorations += 1;
                    if decorations >= 4 {
                        ctx.request_repaint();
                        break;
                    }
                }
                Done::Png { doc, png } => {
                    if doc == self.shown {
                        self.png_wanted = false;
                        self.png = Some(png);
                    }
                }
            }
        }
    }

    /// Page 1 as a PNG, for the library; arrives in `png`.
    pub fn request_png(&mut self) {
        if self.shown > 0 {
            self.engine
                .as_ref()
                .expect("a PDF is loaded")
                .send(Job::Png {
                    doc: self.shown,
                    width: 360.0,
                });
        } else {
            self.png_wanted = true;
        }
    }

    /// Every page in view is drawn from the current document.
    #[cfg(test)]
    pub fn rendered(&self) -> bool {
        let view = Rect::from_min_size(pos2(0.0, self.scroll_y), self.client);
        self.shown > 0
            && self
                .rects
                .iter()
                .enumerate()
                .filter(|(_, r)| r.intersects(view))
                .all(|(i, _)| self.tex.get(&i).is_some_and(|t| t.doc == self.shown))
    }

    /// Nothing more to draw: not on screen (last drawn before frame `frame - 1`), failed to
    /// open, or `rendered`.
    #[cfg(test)]
    pub fn settled(&self, frame: u64) -> bool {
        self.drawn_at + 1 < frame || self.error.is_some() || self.rendered()
    }

    #[cfg(test)]
    pub(crate) fn seed_loaded_for_test(&mut self, pages: usize) {
        self.engine = Some(Engine::new(self.ctx.clone()));
        self.pages = vec![vec2(600.0, 800.0); pages];
        self.shown = 1;
        self.sent = 1;
    }

    #[cfg(test)]
    pub(crate) fn deliver_test_decoration(&mut self, page: usize, text: &str) {
        let glyph = Glyph {
            text: text.into(),
            rect: Rect::from_min_size(pos2(20.0, 20.0), vec2(40.0, 12.0)),
        };
        self.engine
            .as_ref()
            .unwrap()
            .done_sender()
            .send(Done::Decorated {
                doc: self.shown,
                page,
                glyphs: vec![glyph],
                links: Vec::new(),
            })
            .unwrap();
    }

    // ---- Drawing --------------------------------------------------------

    /// Asks for the renders a page needs at this scale, reusing a matching texture when present.
    pub(super) fn want(&mut self, page: usize, scale: f32, thumb: bool, epoch: u64) {
        let have = if thumb {
            self.thumbs.get(&page)
        } else {
            self.tex.get(&page)
        };
        let fresh = have.is_some_and(|t| {
            t.doc == self.shown && t.dark == self.dark && (t.scale - scale).abs() <= scale * 0.005
        });
        if fresh || !self.asked.insert((page, thumb)) {
            return;
        }
        let (shown, dark) = (self.shown, self.dark);
        let engine = self.engine();
        // Thumbnails do not depend on zoom, so they ride their own epoch: it only moves when the
        // thumbnail panel closes, cancelling renders nobody can see any more.
        let epoch = if thumb {
            Some((
                engine.thumb_epoch.clone(),
                engine.thumb_epoch.load(Ordering::Relaxed),
            ))
        } else {
            Some((engine.epoch.clone(), epoch))
        };
        engine.send(Job::Render {
            doc: shown,
            page,
            scale,
            dark,
            epoch,
            thumb,
        });
    }

    pub(crate) fn thumbnail_geometry(&mut self, width: f32) -> (Arc<Vec<Rect>>, f32) {
        let key = (self.shown, width.to_bits());
        if self.thumb_key != Some(key) {
            let mut rects = Vec::with_capacity(self.pages.len());
            let mut y = 0.0;
            for size in &self.pages {
                let h = width * size.y / size.x;
                rects.push(Rect::from_min_size(pos2(0.0, y), vec2(width, h + 18.0)));
                y += h + 28.0;
            }
            self.thumb_rects = Arc::new(rects);
            self.thumb_content = y;
            self.thumb_key = Some(key);
        }
        (self.thumb_rects.clone(), self.thumb_content)
    }

    /// A thumbnail of a page, drawing it if needed; None until the first one arrives.
    pub fn thumbnail(
        &mut self,
        ctx: &egui::Context,
        page: usize,
    ) -> Option<(egui::TextureId, Vec2)> {
        self.thumb_requested = true;
        let size = *self.pages.get(page)?;
        let scale = THUMB_W * ctx.pixels_per_point() / size.x;
        self.want(page, scale, true, 0);
        self.thumbs.get(&page).map(|t| (t.handle.id(), size))
    }
}

impl Drop for PdfView {
    fn drop(&mut self) {
        // Give the process-wide budget back when a tab closes (`PDF-09`).
        let bytes = Self::texture_bytes(&self.tex) + Self::texture_bytes(&self.thumbs);
        self.tex_budget.release(bytes);
    }
}
