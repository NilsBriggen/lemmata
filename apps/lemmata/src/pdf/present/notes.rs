use super::*;

impl Presentation {
    /// Returns the active speaker note for 1-based deck `slide`: user-edited note in `store.notes`
    /// takes precedence over read-only `.tex` `\note{}` fallback. Whiteboard slides carry no notes.
    pub(crate) fn effective_note(&self, slide: usize) -> Option<&str> {
        let pdf_num = match self.deck_item(slide)? {
            DeckItem::Pdf(idx) => idx + 1,
            DeckItem::Whiteboard(_) => return None,
        };
        if let Some(custom) = self.store.notes.get(&pdf_num) {
            let trimmed = custom.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        } else {
            self.tex_notes
                .get(&pdf_num)
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        }
    }

    pub(crate) fn current_slide_has_beamer_notes(&self) -> bool {
        matches!(self.deck_item(self.page), Some(DeckItem::Pdf(idx)) if self.page_regions(idx).1.is_some())
    }

    /// Returns `"Edited"` when the slide has a custom saved note, `"From .tex"` when showing an
    /// extracted `.tex` `\note{}` / `% NOTE:` fallback, or `None` when empty.
    pub(crate) fn note_origin(&self, slide: usize) -> Option<&'static str> {
        let DeckItem::Pdf(idx) = self.deck_item(slide)? else {
            return None;
        };
        let pdf_num = idx + 1;
        if self
            .store
            .notes
            .get(&pdf_num)
            .is_some_and(|s| !s.trim().is_empty())
        {
            Some("Edited")
        } else if self
            .tex_notes
            .get(&pdf_num)
            .is_some_and(|s| !s.trim().is_empty())
        {
            Some("From .tex")
        } else {
            None
        }
    }

    /// True if `slide` has both a user override in `store.notes` and a `.tex` fallback note to
    /// revert back to.
    pub(crate) fn can_reset_note_to_tex(&self, slide: usize) -> bool {
        let Some(DeckItem::Pdf(idx)) = self.deck_item(slide) else {
            return false;
        };
        let pdf_num = idx + 1;
        self.store.notes.contains_key(&pdf_num)
            && self
                .tex_notes
                .get(&pdf_num)
                .is_some_and(|s| !s.trim().is_empty())
    }

    /// True if the Speaker notes panel should be shown right now: respects explicit user toggle
    /// in `store.show_notes`, otherwise auto-shows only when the deck has notes or Beamer notes.
    pub(crate) fn notes_visible(&self) -> bool {
        self.store.show_notes.unwrap_or_else(|| {
            self.has_any_notes
                || self.store.has_any_custom_notes()
                || self.tex_notes.values().any(|s| !s.trim().is_empty())
        })
    }

    pub(crate) fn toggle_notes_panel(&mut self) {
        let next = !self.notes_visible();
        self.store.show_notes = Some(next);
        if !next {
            self.commit_editing_notes();
        }
        self.mark_store_dirty();
    }

    /// Enters inline speaker-notes edit mode using a separate draft buffer so entering and
    /// cancelling unchanged never writes to `store.notes` or shadows `.tex` `\note{}` (`BUG-177`).
    pub(crate) fn begin_editing_notes(&mut self, pdf_num: usize) {
        let initial = self
            .store
            .notes
            .get(&pdf_num)
            .or_else(|| self.tex_notes.get(&pdf_num))
            .cloned()
            .unwrap_or_default();
        self.editing_notes = true;
        self.notes_draft = initial.clone();
        self.notes_draft_initial = initial;
        self.notes_draft_slide = Some(pdf_num);
        self.notes_draft_dirty = false;
    }

    /// Commits the speaker-notes draft buffer to `store.notes` ONLY if modified, then leaves
    /// edit mode (`BUG-177`).
    pub(crate) fn commit_editing_notes(&mut self) {
        if self.editing_notes {
            if self.notes_draft_dirty
                && self.notes_draft != self.notes_draft_initial
                && let Some(pdf_num) = self.notes_draft_slide
            {
                let has_tex = self
                    .tex_notes
                    .get(&pdf_num)
                    .is_some_and(|s| !s.trim().is_empty());
                if self.notes_draft.trim().is_empty() && !has_tex {
                    self.store.notes.remove(&pdf_num);
                } else {
                    self.store.notes.insert(pdf_num, self.notes_draft.clone());
                }
                self.mark_store_dirty();
                self.dirty_for_export = true;
            }
            self.editing_notes = false;
            self.notes_draft.clear();
            self.notes_draft_initial.clear();
            self.notes_draft_slide = None;
            self.notes_draft_dirty = false;
        }
    }

    /// Reverts the slide's speaker note back to its `.tex` `\note{}` fallback and exits edit mode.
    pub(crate) fn reset_editing_note_to_tex(&mut self, pdf_num: usize) {
        if self.store.notes.remove(&pdf_num).is_some() {
            self.mark_store_dirty();
        }
        self.editing_notes = false;
        self.notes_draft.clear();
        self.notes_draft_initial.clear();
        self.notes_draft_slide = None;
        self.notes_draft_dirty = false;
    }
}
