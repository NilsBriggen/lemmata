//! Presenting a Beamer PDF: full-screen audience stage (`show`) and themed presenter console
//! (`presenter_ui`) in a second egui viewport, sharing live slide state, laser/spotlight pointer,
//! freehand ink annotations, customizable panels, editable speaker notes, and annotated PDF export.

pub mod data;
pub mod export;
mod stage;

pub use data::{
    DeckItem, PenColor, PresenterStore, Region, RehearsalSummary, ScreenMode, StageTool,
    StrokePath, StrokeSize, Timer, WhiteboardSlide, clamp_page, extract_tex_notes, fit_scale,
    from_norm, has_notes_page, notes_by_page, region_size, regions_swapped, to_norm,
};
pub use export::export_annotated_pdf;

use super::engine::{Done, Engine, Job, OutlineNode, Target};
use crate::theme::{self, Palette};
use eframe::egui::{
    self, Color32, Pos2, Rect, TextureHandle, Ui, ViewportBuilder, ViewportCommand, ViewportId,
    pos2, vec2,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Action emitted by `Presentation` for the parent `Workspace` to execute (e.g. exporting an
/// annotated PDF via the native save dialog during or after a presentation).
#[derive(Clone, Debug)]
pub enum PresentAction {
    ExportPdf { include_notes: bool },
}

/// One render step: scale is quantised so a resize doesn't render every frame.
fn scale_key(scale: f32) -> u32 {
    (scale * 16.0).round().max(1.0) as u32
}

/// Maximum rendered texture sizes kept per page: covers audience stage, presenter stage,
/// next-slide card, Beamer second-screen notes card, filmstrip/overview thumbnails, and zoom lens
/// simultaneously (`BUG-178`).
pub(crate) const MAX_RENDERED_SIZES_PER_PAGE: usize = 6;

/// Debounce delay before persisting dirty presenter state to disk (`BUG-090`).
pub(crate) const STORE_FLUSH_DEBOUNCE: Duration = Duration::from_millis(400);

/// Retry cadence after a failed presenter save, so a transient I/O error is not dropped and a
/// persistent one does not hammer the disk every frame.
pub(crate) const STORE_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// Global GPU texture byte budget for rendered presentation pages and thumbnails (256 MiB),
/// matching `PdfView::bound_textures` so Overview and Filmstrip cannot grow VRAM unboundedly.
pub(crate) const MAX_TEX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DeckCacheKey {
    pdf_pages: usize,
    wb_len: usize,
    wb_hash: u64,
}

#[derive(Default)]
struct DeckCache {
    key: DeckCacheKey,
    valid: bool,
    items: Arc<[DeckItem]>,
    #[cfg(test)]
    rebuilds: usize,
}

/// Per-slide undo entry supporting both single-stroke undo and restoring cleared annotations
/// (`BUG-091`).
#[derive(Clone, Debug)]
pub(crate) enum StrokeUndoOp {
    Added,
    Cleared(Vec<StrokePath>),
}

/// Applies `Palette` styling locally to a single `Ui` without mutating the shared global
/// `egui::Context` theme (`BUG-088`).
pub(crate) fn apply_local_palette_style(ui: &mut Ui, p: &Palette) {
    let mut style = (**ui.style()).clone();
    let mut visuals = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = p.app;
    visuals.window_fill = p.surface;
    visuals.extreme_bg_color = p.surface;
    visuals.faint_bg_color = p.surface_2;
    visuals.code_bg_color = p.surface_3;
    visuals.override_text_color = Some(p.ink);
    visuals.hyperlink_color = p.accent;
    visuals.selection.bg_fill = p.selection();
    visuals.selection.stroke = egui::Stroke::new(1.0, p.ink);
    visuals.error_fg_color = p.error;
    visuals.warn_fg_color = p.warn;
    visuals.window_stroke = egui::Stroke::new(1.0, p.border);
    visuals.window_corner_radius = egui::CornerRadius::same(theme::R_LG);
    visuals.menu_corner_radius = egui::CornerRadius::same(theme::R_LG);
    visuals.window_shadow = p.shadow_lg;
    visuals.popup_shadow = p.shadow;

    let w = &mut visuals.widgets;
    for (state, fill, stroke) in [
        (&mut w.inactive, p.surface, p.border_strong),
        (&mut w.hovered, p.surface_2, p.faint),
        (&mut w.active, p.surface_3, p.faint),
        (&mut w.open, p.surface_3, p.border_strong),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = egui::Stroke::new(1.0, stroke);
        state.fg_stroke = egui::Stroke::new(1.0, p.ink);
        state.corner_radius = egui::CornerRadius::same(theme::R);
        state.expansion = 0.0;
    }
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.bg_stroke = egui::Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = egui::Stroke::new(1.0, p.ink);
    w.noninteractive.corner_radius = egui::CornerRadius::same(theme::R);

    style.visuals = visuals;
    ui.set_style(style);
}

pub struct Presentation {
    engine: Engine,
    doc: u64,
    pub(crate) bytes: Arc<Vec<u8>>,
    pub(crate) project_root: Option<PathBuf>,
    pub(crate) sizes: Vec<egui::Vec2>,
    /// Cached logical deck invalidated only when PDF page count or whiteboards change (`BUG-174`).
    deck_cache: RefCell<DeckCache>,
    /// 1-based slide number -> active section title from PDF outline bookmarks.
    pub(crate) sections: BTreeMap<usize, String>,
    pub(crate) error: Option<String>,
    /// 1-based current slide shown in presenter (and audience unless frozen).
    pub page: usize,
    start: usize,
    /// When `Some(item)`, the audience screen stays locked on that logical `DeckItem` while the
    /// presenter browses freely — immune to whiteboard insert/delete index shifts (`BUG-087`).
    pub frozen_page: Option<DeckItem>,
    /// True when at least one page in the deck has Beamer second-screen speaker notes.
    pub(crate) has_any_notes: bool,
    /// Rendered pages by (page, scale in 1/16 px per point), with when each was last drawn.
    tex: HashMap<(usize, u32), (TextureHandle, u64)>,
    /// Global GPU texture byte budget enforced in `receive()`.
    tex_budget: usize,
    /// Bytes currently held by `tex`, kept as a running total so the budget check is O(1).
    tex_used_bytes: usize,
    /// Cached anti-aliased alpha masks for translucent highlighter strokes (uniform opacity,
    /// zero double-blending at caps, sharp turns, or self-intersections).
    hl_cache: HighlighterCache,
    frame: u64,
    /// Bumped whenever the wanted slide set changes; render jobs from older epochs are dropped.
    epoch: u64,
    asked: HashSet<(usize, u32)>,
    pub presenter: bool,
    /// When true (with `presenter == true`), renders the Presenter Console in the main viewport
    /// and the Audience stage in the secondary viewport without toggling OS fullscreen (`WF-8`).
    pub swapped_viewports: bool,
    pub(crate) presenter_fullscreen: bool,
    pub(crate) presenter_fullscreen_dirty: bool,
    /// Two-step compositor placement phase for the secondary viewport (`0` unmapped, `1` mapped at
    /// saved `inner_size`, `2` settled).
    pub(crate) secondary_placement_step: u8,
    /// Step-2 size restore after exiting fullscreen on the unswapped secondary viewport.
    pub(crate) secondary_restore_size_pending: bool,
    /// Audience screen blanking mode (`B` blackout, `W` whiteout).
    pub screen: ScreenMode,
    /// Backwards-compatible mirror of `screen == ScreenMode::Blackout`.
    pub blackout: bool,
    /// Slide overview grid (`G`).
    pub overview: bool,
    /// Presenter shortcuts cheat-sheet overlay (`?` / `H`).
    pub(crate) shortcuts_open: bool,
    /// Target duration picker popover open.
    pub(crate) target_menu_open: bool,
    /// Save-annotated-PDF popover open.
    pub(crate) export_menu_open: bool,
    /// View layout customization popover open (Speaker notes, Next slide, Filmstrip, Swap).
    pub(crate) view_menu_open: bool,
    /// Section / appendix quick-jump popover open.
    pub(crate) sections_menu_open: bool,
    /// Inline slide-number jump editor open in presenter header.
    pub(crate) editing_slide_jump: bool,
    pub(crate) slide_jump_text: String,
    /// Inline speaker-notes editor open in presenter Notes card.
    pub(crate) editing_notes: bool,
    /// Separate draft buffer while editing speaker notes so cancelling unchanged never shadows
    /// future `.tex` `\note{}` updates (`BUG-177`).
    pub(crate) notes_draft: String,
    pub(crate) notes_draft_slide: Option<usize>,
    pub(crate) notes_draft_initial: String,
    pub(crate) notes_draft_dirty: bool,
    /// Active stage tool (`L` laser, `S` spotlight, `Z` zoom, `D` pen, `U` highlighter).
    pub tool: StageTool,
    pub pen_color: PenColor,
    /// Active stroke currently being drawn (not yet committed to `store.annotations`).
    pub(crate) active_stroke: Option<StrokePath>,
    /// Starting normalized UV of the active stroke (for `Shift`-straight line snapping).
    pub(crate) stroke_anchor_uv: Option<[f32; 2]>,
    /// Per-slide undo stack (supports single-stroke undo and restoring `Shift+C` clears, `BUG-091`).
    pub(crate) stroke_undo: HashMap<DeckItem, Vec<StrokeUndoOp>>,
    /// Live laser / spotlight / zoom position in normalized slide coordinates + recent trail.
    pub(crate) pointer_uv: Option<[f32; 2]>,
    pub(crate) pointer_at: Option<Instant>,
    pub(crate) pointer_source: Option<&'static str>,
    pub(crate) laser_trail: VecDeque<([f32; 2], Instant)>,
    /// Buffered digits for jump-to-slide (`1`-`9`, `Enter`).
    pub(crate) jump_digits: String,
    pub(crate) jump_at: Option<Instant>,
    pub(crate) timer: Timer,
    /// When the presenter entered the current slide (for per-slide duration readout).
    pub(crate) slide_entered_at: Instant,
    /// Cumulative rehearsal seconds spent on each logical `DeckItem` while the timer was running
    /// (`BUG-087`).
    pub(crate) slide_timings: BTreeMap<DeckItem, f64>,
    /// Set when `go()` navigates to a new slide so the horizontal filmstrip centers it once.
    pub(crate) filmstrip_scroll_pending: bool,
    /// Persistent presenter settings, per-slide notes, and per-slide annotations.
    pub store: PresenterStore,
    /// Read-only `.tex` `\note{...}` / `% NOTE:` fallback notes (never persisted unless edited).
    pub(crate) tex_notes: BTreeMap<usize, String>,
    pub(crate) store_dirty: bool,
    /// Timestamp when `store_dirty` was set, used to debounce disk writes (`BUG-090`).
    pub(crate) store_dirty_since: Option<Instant>,
    /// Visible presenter banner error when loading or saving `.lemmata/presenter.json` fails
    /// (`BUG-090`).
    pub(crate) store_error: Option<String>,
    pub(crate) store_save_failed: bool,
    /// True if annotations or notes were modified during this presentation since last PDF export.
    pub dirty_for_export: bool,
    /// Transient in-presenter status banner (e.g. "Saved annotated PDF" or slide-count drift).
    pub(crate) status_toast: Option<(String, Instant)>,
    /// Pending actions for Workspace to handle on this frame.
    pending_actions: Vec<PresentAction>,
    /// Previous PDF page count saved when `reload_pdf` awaits async `Done::Loaded`.
    reload_prev_pdf_pages: Option<usize>,
    /// True once initial PDF dimensions have been loaded so subsequent reloads preserve `page`.
    initial_loaded: bool,
    entered: bool,
}

impl Presentation {
    #[cfg(test)]
    pub fn new(ctx: &egui::Context, bytes: Arc<Vec<u8>>, start: usize) -> Self {
        Self::new_with_console(ctx, bytes, start, false)
    }

    pub fn new_with_console(
        ctx: &egui::Context,
        bytes: Arc<Vec<u8>>,
        start: usize,
        open_presenter: bool,
    ) -> Self {
        let mut p = Self::with_project(ctx, bytes, start, None, None);
        p.presenter = open_presenter;
        p
    }

    pub fn with_project(
        ctx: &egui::Context,
        bytes: Arc<Vec<u8>>,
        start: usize,
        project_root: Option<PathBuf>,
        tex_source_notes: Option<BTreeMap<usize, String>>,
    ) -> Self {
        let engine = Engine::new(ctx.clone());
        let doc = engine.next_doc();
        engine.send(Job::Load {
            doc,
            bytes: bytes.clone(),
        });
        let store = project_root
            .as_deref()
            .map(PresenterStore::load)
            .unwrap_or_default();
        let store_error = store.load_failed.then(|| {
            "Could not parse .lemmata/presenter.json — changes won't overwrite the existing file."
                .to_owned()
        });
        let presenter_fullscreen = store.presenter_fullscreen;
        let tex_notes = tex_source_notes.unwrap_or_default();
        Presentation {
            engine,
            doc,
            bytes,
            project_root,
            sizes: Vec::new(),
            deck_cache: RefCell::new(DeckCache::default()),
            sections: BTreeMap::new(),
            error: None,
            page: start.max(1),
            start: start.max(1),
            frozen_page: None,
            has_any_notes: false,
            tex: HashMap::new(),
            tex_budget: MAX_TEX_BYTES,
            tex_used_bytes: 0,
            hl_cache: HighlighterCache::default(),
            frame: 0,
            epoch: 0,
            asked: HashSet::new(),
            presenter: false,
            swapped_viewports: false,
            presenter_fullscreen,
            presenter_fullscreen_dirty: false,
            secondary_placement_step: 0,
            secondary_restore_size_pending: false,
            screen: ScreenMode::Normal,
            blackout: false,
            overview: false,
            shortcuts_open: false,
            target_menu_open: false,
            export_menu_open: false,
            view_menu_open: false,
            sections_menu_open: false,
            editing_slide_jump: false,
            slide_jump_text: String::new(),
            editing_notes: false,
            notes_draft: String::new(),
            notes_draft_slide: None,
            notes_draft_initial: String::new(),
            notes_draft_dirty: false,
            tool: StageTool::None,
            pen_color: PenColor::Crimson,
            active_stroke: None,
            stroke_anchor_uv: None,
            stroke_undo: HashMap::new(),
            pointer_uv: None,
            pointer_at: None,
            pointer_source: None,
            laser_trail: VecDeque::new(),
            jump_digits: String::new(),
            jump_at: None,
            timer: Timer::default(),
            slide_entered_at: Instant::now(),
            slide_timings: BTreeMap::new(),
            filmstrip_scroll_pending: false,
            store,
            tex_notes,
            store_dirty: false,
            store_dirty_since: None,
            store_error,
            store_save_failed: false,
            dirty_for_export: false,
            status_toast: None,
            pending_actions: Vec::new(),
            reload_prev_pdf_pages: None,
            initial_loaded: false,
            entered: false,
        }
    }

    /// Replaces extracted `.tex` speaker notes (even when `notes` is empty so deleted `\note{...}`
    /// entries clear) and refreshes an unedited open notes draft when the slide has no custom note
    /// override (`WF-8`).
    pub fn set_tex_notes(&mut self, notes: BTreeMap<usize, String>) {
        self.tex_notes = notes;
        if self.editing_notes
            && !self.notes_draft_dirty
            && let Some(pdf_num) = self.notes_draft_slide
            && !self.store.notes.contains_key(&pdf_num)
        {
            let updated = self.tex_notes.get(&pdf_num).cloned().unwrap_or_default();
            self.notes_draft = updated.clone();
            self.notes_draft_initial = updated;
        }
    }

    /// Reloads PDF bytes and unedited `.tex` speaker notes during an active presentation (`WF-8`),
    /// preserving current `page` (clamped if total shrank), `timer`, `annotations`, and
    /// `whiteboards`. The new page count arrives asynchronously from the engine worker in
    /// `receive()`, which shows a presenter toast when the total PDF page count changes; this
    /// always returns `None` now (kept for the caller's signature).
    pub fn reload_pdf(
        &mut self,
        ctx: &egui::Context,
        bytes: Arc<Vec<u8>>,
        tex_notes: HashMap<usize, String>,
    ) -> Option<String> {
        let old_pdf_pages = self.sizes.len();

        self.bytes = bytes.clone();
        self.set_tex_notes(tex_notes.into_iter().collect());

        self.error = None;
        self.tex.clear();
        self.tex_used_bytes = 0;
        self.asked.clear();
        self.doc = self.engine.next_doc();
        self.engine.send(Job::Load {
            doc: self.doc,
            bytes: bytes.clone(),
        });
        // The worker parses the PDF and reports sizes + outline via `Done::Loaded`; reusing that
        // avoids a second synchronous parse on the UI thread.
        self.reload_prev_pdf_pages = Some(old_pdf_pages);
        ctx.request_repaint();
        None
    }

    fn preserve_position_after_reload(&mut self, old_item: Option<DeckItem>) {
        let new_pdf_pages = self.sizes.len();
        if let Some(DeckItem::Pdf(idx)) = self.frozen_page {
            if new_pdf_pages == 0 {
                self.frozen_page = None;
            } else if idx >= new_pdf_pages {
                self.frozen_page = Some(DeckItem::Pdf(new_pdf_pages - 1));
            }
        }
        let new_total = self.total();
        if let Some(item) = old_item
            && let Some(pos) = self.deck_index_for_item(item)
        {
            self.page = pos;
        } else {
            self.page = self.page.clamp(1, new_total.max(1));
        }
    }

    /// Builds a rehearsal timing summary for this presentation session (`WF-8`).
    pub fn rehearsal_summary(&self) -> RehearsalSummary {
        let mut slide_secs = BTreeMap::new();
        for idx in 0..self.sizes.len() {
            let secs = self.slide_elapsed_item(DeckItem::Pdf(idx)).floor() as u64;
            slide_secs.insert(idx + 1, secs);
        }
        for &item in self.slide_timings.keys() {
            if let DeckItem::Pdf(idx) = item {
                let secs = self.slide_elapsed_item(item).floor() as u64;
                slide_secs.entry(idx + 1).or_insert(secs);
            }
        }
        let sum_slides: u64 = slide_secs.values().copied().sum();
        let timer_secs = self.timer.elapsed().floor() as u64;
        RehearsalSummary {
            total_secs: timer_secs.max(sum_slides),
            target_minutes: self.store.target_minutes,
            slide_secs,
        }
    }

    pub(crate) fn record_rehearsal_summary(&mut self) {
        self.record_current_slide_time();
        let summary = self.rehearsal_summary();
        let has_timing = summary.total_secs > 0 || summary.slide_secs.values().any(|&s| s > 0);
        if has_timing && self.store.last_rehearsal.as_ref() != Some(&summary) {
            self.store.last_rehearsal = Some(summary);
            self.mark_store_dirty();
        }
    }

    /// Swaps which viewport renders the Audience stage vs. the Presenter Console without toggling
    /// OS fullscreen on either viewport (`WF-8`).
    pub fn toggle_swap_viewports(&mut self) {
        if !self.presenter {
            self.set_status("Open Presenter Console (P) to swap screens");
            return;
        }
        self.swapped_viewports = !self.swapped_viewports;
        self.set_status(if self.swapped_viewports {
            "Swapped audience & presenter screens (X)"
        } else {
            "Restored audience & presenter screens (X)"
        });
    }

    pub(crate) fn toggle_presenter_fullscreen(&mut self) {
        self.presenter_fullscreen = !self.presenter_fullscreen;
        self.presenter_fullscreen_dirty = true;
        if !self.swapped_viewports {
            self.store.presenter_fullscreen = self.presenter_fullscreen;
            self.mark_store_dirty();
        }
    }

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

    /// Clones `store` merged with `.tex` fallback notes for annotated PDF export.
    pub fn export_store(&self) -> PresenterStore {
        let mut out = self.store.clone();
        for (&slide, text) in &self.tex_notes {
            out.notes.entry(slide).or_insert_with(|| text.clone());
        }
        out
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

    fn deck_cache_key(&self) -> DeckCacheKey {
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

    fn ensure_deck_cache(&self) {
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

    fn commit_stroke_on_slide(&mut self, slide_num: usize, stroke: StrokePath) {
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

    /// Flushes elapsed seconds on `self.page` into `slide_timings` (keyed by `DeckItem`, `BUG-087`)
    /// while the timer is running.
    pub(crate) fn record_current_slide_time(&mut self) {
        if self.timer.running {
            let dt = self.slide_entered_at.elapsed().as_secs_f64();
            if dt > 0.0
                && let Some(item) = self.deck_item(self.page)
            {
                *self.slide_timings.entry(item).or_insert(0.0) += dt;
            }
        }
        self.slide_entered_at = Instant::now();
    }

    pub(crate) fn toggle_timer(&mut self) {
        self.record_current_slide_time();
        self.timer.toggle();
        self.slide_entered_at = Instant::now();
    }

    pub(crate) fn reset_timer(&mut self) {
        self.timer.reset();
        self.slide_timings.clear();
        self.slide_entered_at = Instant::now();
    }

    /// Total seconds spent on a logical `DeckItem` during this session (`BUG-087`).
    pub(crate) fn slide_elapsed_item(&self, item: DeckItem) -> f64 {
        let saved = self.slide_timings.get(&item).copied().unwrap_or(0.0);
        if self.deck_item(self.page) == Some(item) && self.timer.running {
            saved + self.slide_entered_at.elapsed().as_secs_f64()
        } else {
            saved
        }
    }

    /// Total seconds spent on 1-based deck `slide_num` during this session.
    pub(crate) fn slide_elapsed(&self, slide_num: usize) -> f64 {
        self.deck_item(slide_num)
            .map_or(0.0, |item| self.slide_elapsed_item(item))
    }

    /// Top `limit` slides by cumulative rehearsal time (only includes slides with >= 1s).
    pub(crate) fn slowest_slides(&self, limit: usize) -> Vec<(usize, f64)> {
        let total = self.total();
        let mut list: Vec<(usize, f64)> = (1..=total)
            .filter_map(|s| {
                let t = self.slide_elapsed(s);
                (t >= 1.0).then_some((s, t))
            })
            .collect();
        list.sort_by(|a, b| b.1.total_cmp(&a.1));
        list.truncate(limit);
        list
    }

    /// Resolves the presenter console palette: respects `store.force_dark` auditorium override,
    /// otherwise follows Lemmata's active app theme.
    pub(crate) fn effective_palette<'a>(&self, app_pal: &'a Palette) -> &'a Palette {
        if self.store.force_dark {
            &theme::DARK
        } else {
            app_pal
        }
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

    /// Closes the presenter console viewport and resets all presenter-only transient states.
    pub(crate) fn close_presenter_console(&mut self) {
        self.commit_editing_notes();
        self.presenter = false;
        self.swapped_viewports = false;
        self.secondary_placement_step = 0;
        self.secondary_restore_size_pending = false;
        self.shortcuts_open = false;
        self.editing_slide_jump = false;
        self.target_menu_open = false;
        self.export_menu_open = false;
        self.view_menu_open = false;
        self.sections_menu_open = false;
        if self.pointer_source == Some("presenter-stage") {
            self.pointer_uv = None;
            self.pointer_at = None;
            self.pointer_source = None;
        }
        self.finish_active_stroke();
    }

    /// Drains any pending workspace actions (such as exporting an annotated PDF).
    pub fn take_actions(&mut self) -> Vec<PresentAction> {
        std::mem::take(&mut self.pending_actions)
    }

    pub fn push_action(&mut self, action: PresentAction) {
        self.pending_actions.push(action);
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), Instant::now()));
    }

    pub fn mark_exported(&mut self) {
        self.dirty_for_export = false;
    }

    pub fn bytes(&self) -> Arc<Vec<u8>> {
        self.bytes.clone()
    }

    /// Slide and optional speaker-notes region for 0-based `page`.
    pub fn page_regions(&self, page: usize) -> (Region, Option<Region>) {
        self.sizes.get(page).map_or((Region::Full, None), |s| {
            regions_swapped(s.x, s.y, self.store.swap_notes_half)
        })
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

    /// The current slide has an image (for tests).
    #[cfg(test)]
    pub fn rendered(&self) -> bool {
        self.current_pdf_page()
            .is_some_and(|p| self.tex.keys().any(|k| k.0 + 1 == p))
    }

    /// Total logical slides matching `PresenterStore::build_deck(self.sizes.len())` (`BUG-170`).
    pub fn total(&self) -> usize {
        self.ensure_deck_cache();
        self.deck_cache.borrow().items.len()
    }

    pub(crate) fn set_screen(&mut self, mode: ScreenMode) {
        self.screen = mode;
        self.blackout = mode == ScreenMode::Blackout;
    }

    pub(crate) fn toggle_blackout(&mut self) {
        let next = if self.screen == ScreenMode::Blackout {
            ScreenMode::Normal
        } else {
            ScreenMode::Blackout
        };
        self.set_screen(next);
    }

    pub(crate) fn toggle_whiteout(&mut self) {
        let next = if self.screen == ScreenMode::Whiteout {
            ScreenMode::Normal
        } else {
            ScreenMode::Whiteout
        };
        self.set_screen(next);
    }

    pub(crate) fn toggle_freeze(&mut self) {
        if self.frozen_page.is_some() {
            self.frozen_page = None;
        } else {
            self.frozen_page = self.deck_item(self.page);
        }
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
            self.hl_cache.promote_active(&stroke, self.frame);
            self.commit_stroke_on_slide(self.page, stroke);
        } else {
            self.hl_cache.active.clear();
        }
    }

    /// Marks presenter store dirty and (re)arms the debounce timer (`BUG-090`): the timer restarts
    /// on every change so a continuous ink stroke or drag writes once after it settles, not every
    /// 400 ms.
    pub(crate) fn mark_store_dirty(&mut self) {
        self.store_dirty = true;
        self.store_dirty_since = Some(Instant::now());
    }

    /// Debounced per-frame save (`BUG-090`): waits `STORE_FLUSH_DEBOUNCE` (400 ms) of quiet before
    /// writing atomically to disk, requesting a repaint so saves still complete after drags/typing
    /// stop. After a failed save it retries on a slower cadence instead of dropping the change.
    pub(crate) fn flush_store_debounced(&mut self, ctx: Option<&egui::Context>) {
        if !self.store_dirty {
            return;
        }
        let wait = if self.store_save_failed {
            STORE_RETRY_BACKOFF
        } else {
            STORE_FLUSH_DEBOUNCE
        };
        let since = *self.store_dirty_since.get_or_insert_with(Instant::now);
        let elapsed = since.elapsed();
        if elapsed < wait {
            if let Some(ctx) = ctx {
                ctx.request_repaint_after(wait.saturating_sub(elapsed));
            }
            return;
        }
        self.flush_store_now();
    }

    /// Immediately writes dirty presenter state atomically via `PresenterStore::save`, surfacing
    /// any I/O or `load_failed` error in `self.store_error` (`BUG-090`).
    pub(crate) fn flush_store_now(&mut self) {
        if !self.store_dirty && !self.store_save_failed {
            return;
        }
        let summary = self.rehearsal_summary();
        if summary.total_secs > 0 || summary.slide_secs.values().any(|&s| s > 0) {
            self.store.last_rehearsal = Some(summary);
        }
        let Some(root) = self.project_root.clone() else {
            self.store_dirty = false;
            self.store_dirty_since = None;
            self.store_save_failed = false;
            return;
        };
        match self.store.save(&root) {
            Ok(()) => {
                self.store_dirty = false;
                self.store_dirty_since = None;
                self.store_save_failed = false;
                self.store_error = None;
            }
            Err(e) => {
                // Keep the store dirty so the debounced flush retries (with backoff) instead of
                // silently losing the change until the next edit or exit. A load_failed store
                // cannot be saved without user action, so don't spin on it.
                if self.store.load_failed {
                    self.store_dirty = false;
                    self.store_dirty_since = None;
                    self.store_save_failed = false;
                } else {
                    self.store_dirty = true;
                    self.store_dirty_since = Some(Instant::now());
                    self.store_save_failed = true;
                }
                self.store_error = Some(format!("Could not save presenter settings: {e}"));
            }
        }
    }

    /// Immediately records rehearsal analytics and flushes presenter state to disk (exit/export).
    pub(crate) fn flush_store(&mut self) {
        self.commit_editing_notes();
        self.record_rehearsal_summary();
        self.flush_store_now();
    }

    /// Bumps the render epoch and forgets pending requests: renders for slides the user has left
    /// are moot and must not queue ahead of the current slide. Cancelled jobs never report back,
    /// so `asked` has to be cleared as well.
    fn invalidate_renders(&mut self) {
        self.epoch = self.engine.epoch.fetch_add(1, Ordering::Relaxed) + 1;
        self.asked.clear();
    }

    /// Navigates to 1-based deck slide `to`, starting the timer on the first slide change.
    pub(crate) fn go(&mut self, to: f64) {
        self.finish_active_stroke();
        self.commit_editing_notes();
        let target = clamp_page(to, self.total());
        if target != self.page {
            self.record_current_slide_time();
            self.page = target;
            self.slide_entered_at = Instant::now();
            self.filmstrip_scroll_pending = true;
            self.editing_slide_jump = false;
            self.invalidate_renders();
            if self.timer.started.is_none() {
                self.timer.toggle();
            }
        }
    }

    fn texture_bytes(handle: &TextureHandle) -> usize {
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
                            self.set_status(format!(
                                "Slide count changed ({prev_pages} → {new_pages} pages) — check annotations & speaker notes."
                            ));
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
                    self.tex_used_bytes =
                        self.tex_used_bytes.saturating_add(Self::texture_bytes(&t));
                    self.tex.insert(key, (t, self.frame));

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
                            self.tex_used_bytes = self
                                .tex_used_bytes
                                .saturating_sub(Self::texture_bytes(&removed));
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
                        self.tex.retain(|k, _| keep_pages.contains(&k.0));
                        self.asked.retain(|k| keep_pages.contains(&k.0));
                        self.tex_used_bytes =
                            self.tex.values().map(|(t, _)| Self::texture_bytes(t)).sum();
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
                    while total_bytes > self.tex_budget {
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
    fn draw_whiteboard(&self, ui: &Ui, rect: Rect, grid: bool) -> Option<Rect> {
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
    fn paint_zoom_lens(&mut self, ui: &Ui, slide_rect: Rect, item: Option<DeckItem>, uv: [f32; 2]) {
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

    /// One frame of the presentation (audience window + optional presenter viewport).
    /// Returns `false` when the presentation has ended.
    pub fn show(&mut self, ctx: &egui::Context, pal: &Palette) -> bool {
        self.receive(ctx);
        let mut main_toggled_fullscreen = false;
        if !self.entered {
            self.entered = true;
            main_toggled_fullscreen = true;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
        }
        let swapped = self.presenter && self.swapped_viewports;
        let mut keep = if swapped {
            let eff_pal = self.effective_palette(pal);
            let mut k = self.keys(ctx, true);
            let screen = ctx.content_rect();
            egui::Area::new(egui::Id::unique("presentation-swapped-console"))
                .order(egui::Order::Foreground)
                .fixed_pos(screen.min)
                .show(ctx, |ui| {
                    let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::hover());
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    apply_local_palette_style(&mut child, eff_pal);
                    if !self.presenter_ui(&mut child, pal) {
                        k = false;
                    }
                });
            k
        } else {
            let mut k = self.keys(ctx, false);
            stage::audience_ui(self, ctx, pal, &mut k);
            k
        };

        if self.presenter && keep {
            keep = self.secondary_window(ctx, pal, swapped, main_toggled_fullscreen);
        } else if !self.presenter {
            self.secondary_placement_step = 0;
            self.secondary_restore_size_pending = false;
        }
        self.flush_store_debounced(Some(ctx));

        if self.presenter {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if !keep {
            self.finish_active_stroke();
            self.flush_store();
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        keep
    }

    /// The secondary presentation viewport (Presenter Console normally, or Audience stage when
    /// `swapped_viewports` is active). Uses two-step compositor placement and local `ui.set_style`
    /// (`WF-8`, `BUG-088`). Returns `false` when the presentation should end.
    fn secondary_window(
        &mut self,
        ctx: &egui::Context,
        pal: &Palette,
        swapped: bool,
        main_toggled_fullscreen: bool,
    ) -> bool {
        let mut keep = true;
        let initial_size = self.store.presenter_inner_size.unwrap_or([1240.0, 780.0]);
        let title = if swapped {
            "Lemmata audience view"
        } else {
            "Lemmata presenter view"
        };
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("presenter"),
            ViewportBuilder::default()
                .with_title(title)
                .with_inner_size(initial_size),
            |ctx, _| {
                if ctx.input(|i| i.viewport().close_requested()) {
                    self.close_presenter_console();
                    return;
                }
                // Two-step compositor placement (`WF-8`): let the OS map the window at its saved
                // `inner_size` first, then apply fullscreen on a subsequent frame — and never
                // toggle OS fullscreen on both viewports in the same frame.
                if self.secondary_placement_step == 0 {
                    self.secondary_placement_step = 1;
                    if self.presenter_fullscreen {
                        ctx.request_repaint();
                    }
                } else if self.secondary_placement_step == 1 {
                    if !main_toggled_fullscreen {
                        self.secondary_placement_step = 2;
                        self.presenter_fullscreen_dirty = false;
                        if self.presenter_fullscreen {
                            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
                        }
                    } else {
                        ctx.request_repaint();
                    }
                } else if self.presenter_fullscreen_dirty && !main_toggled_fullscreen {
                    self.presenter_fullscreen_dirty = false;
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.presenter_fullscreen));
                    if !self.presenter_fullscreen && self.store.presenter_inner_size.is_some() {
                        self.secondary_restore_size_pending = true;
                        ctx.request_repaint();
                    }
                } else if self.secondary_restore_size_pending {
                    self.secondary_restore_size_pending = false;
                    if let Some([w, h]) = self.store.presenter_inner_size {
                        ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(w, h)));
                    }
                }

                // Persist unswapped presenter viewport `inner_size` once placement has settled.
                if !swapped
                    && !self.presenter_fullscreen
                    && !self.presenter_fullscreen_dirty
                    && !self.secondary_restore_size_pending
                    && self.secondary_placement_step >= 2
                    && let Some(rect) = ctx.input(|i| i.viewport().inner_rect)
                    && rect.width().is_finite()
                    && rect.height().is_finite()
                    && rect.width() >= 320.0
                    && rect.height() >= 240.0
                {
                    let cur = [rect.width(), rect.height()];
                    let changed = self.store.presenter_inner_size.is_none_or(|prev| {
                        (prev[0] - cur[0]).abs() > 2.0 || (prev[1] - cur[1]).abs() > 2.0
                    });
                    if changed {
                        self.store.presenter_inner_size = Some(cur);
                        self.mark_store_dirty();
                    }
                }

                if swapped {
                    let mut k = self.keys(ctx, false);
                    stage::audience_ui(self, ctx, pal, &mut k);
                    if !k {
                        keep = false;
                    }
                } else {
                    let eff_pal = self.effective_palette(pal);
                    if !self.keys(ctx, true) {
                        keep = false;
                    }
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(eff_pal.app))
                        .show(ctx, |ui| {
                            apply_local_palette_style(ui, eff_pal);
                            if !self.presenter_ui(ui, pal) {
                                keep = false;
                            }
                        });
                }
            },
        );
        keep
    }

    /// Renders the presenter console inside `ui`. Returns `false` when the user ends the show.
    pub(crate) fn presenter_ui(&mut self, ui: &mut Ui, pal: &Palette) -> bool {
        let eff_pal = self.effective_palette(pal);
        if eff_pal.dark != ui.visuals().dark_mode {
            apply_local_palette_style(ui, eff_pal);
        }
        stage::presenter_ui(self, ui, pal)
    }

    /// Shared keyboard handler for both audience and presenter windows.
    /// Returns `false` on `Esc` when no overlay or blanking state is active.
    pub(crate) fn keys(&mut self, ctx: &egui::Context, presenter: bool) -> bool {
        // Clear hidden notes-editing mode if overview, hidden notes panel, or Beamer second-screen
        // notes replaced it.
        if self.editing_notes
            && (self.overview || !self.notes_visible() || self.current_slide_has_beamer_notes())
        {
            self.commit_editing_notes();
        }
        // When typing inside inline speaker notes or slide-jump text box, Escape or Cmd/Ctrl+Enter
        // exits editing cleanly.
        if presenter && (self.editing_notes || self.editing_slide_jump) {
            let exit = ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                    || (self.editing_notes
                        && i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
            });
            if exit {
                self.commit_editing_notes();
                self.editing_slide_jump = false;
            }
            return true;
        }
        // While shortcuts overlay or a popover menu is open, block all underlying stage shortcuts
        // so keys cannot mutate slides/tools/blanking behind the overlay.
        if self.shortcuts_open
            || self.target_menu_open
            || self.export_menu_open
            || self.view_menu_open
            || self.sections_menu_open
        {
            let (esc, toggle_help) = ctx.input_mut(|i| {
                use egui::{Key, Modifiers};
                let esc = i.consume_key(Modifiers::NONE, Key::Escape);
                let help = self.shortcuts_open
                    && (i.consume_key(Modifiers::NONE, Key::Questionmark)
                        || i.consume_key(Modifiers::SHIFT, Key::Slash)
                        || i.consume_key(Modifiers::NONE, Key::H));
                (esc, help)
            });
            if esc || toggle_help {
                if self.shortcuts_open {
                    self.shortcuts_open = false;
                } else {
                    self.target_menu_open = false;
                    self.export_menu_open = false;
                    self.view_menu_open = false;
                    self.sections_menu_open = false;
                }
            }
            return true;
        }
        if self
            .jump_at
            .is_some_and(|t| t.elapsed().as_secs_f32() > 2.0)
        {
            self.jump_digits.clear();
            self.jump_at = None;
        }
        let mut next = false;
        let mut back = false;
        let mut next_section = false;
        let mut prev_section = false;
        let mut keep = true;
        let mut enter = false;
        let mut digit: Option<char> = None;
        let mut backspace = false;
        let mut toggle_blackout = false;
        let mut toggle_whiteout = false;
        let mut toggle_freeze = false;
        let mut toggle_overview = false;
        let mut toggle_filmstrip = false;
        let mut toggle_notes = false;
        let mut toggle_shortcuts = false;
        let mut toggle_laser = false;
        let mut toggle_spotlight = false;
        let mut toggle_zoom = false;
        let mut toggle_pen = false;
        let mut toggle_highlighter = false;
        let mut insert_whiteboard = false;
        let mut toggle_swap_viewports = false;
        let mut stroke_size_delta: isize = 0;
        let mut clear_strokes = false;
        let mut undo_stroke = false;
        let total = self.total();

        ctx.input_mut(|i| {
            use egui::{Key, Modifiers};
            for (k, ch) in [
                (Key::Num0, '0'),
                (Key::Num1, '1'),
                (Key::Num2, '2'),
                (Key::Num3, '3'),
                (Key::Num4, '4'),
                (Key::Num5, '5'),
                (Key::Num6, '6'),
                (Key::Num7, '7'),
                (Key::Num8, '8'),
                (Key::Num9, '9'),
            ] {
                if i.consume_key(Modifiers::NONE, k) {
                    digit = Some(ch);
                }
            }
            if i.consume_key(Modifiers::COMMAND, Key::Z) {
                undo_stroke = true;
            }
            if i.consume_key(Modifiers::SHIFT, Key::ArrowRight) {
                next_section = true;
            }
            if i.consume_key(Modifiers::SHIFT, Key::ArrowLeft) {
                prev_section = true;
            }
            if i.consume_key(Modifiers::NONE, Key::B) || i.consume_key(Modifiers::NONE, Key::Period)
            {
                toggle_blackout = true;
            }
            if i.consume_key(Modifiers::NONE, Key::W) {
                toggle_whiteout = true;
            }
            if i.consume_key(Modifiers::NONE, Key::F) {
                toggle_freeze = true;
            }
            if i.consume_key(Modifiers::NONE, Key::G) {
                toggle_overview = true;
            }
            if presenter && i.consume_key(Modifiers::NONE, Key::M) {
                toggle_filmstrip = true;
            }
            if presenter && i.consume_key(Modifiers::NONE, Key::N) {
                toggle_notes = true;
            }
            if i.consume_key(Modifiers::NONE, Key::K) {
                insert_whiteboard = true;
            }
            if i.consume_key(Modifiers::NONE, Key::X) {
                toggle_swap_viewports = true;
            }
            if i.consume_key(Modifiers::NONE, Key::L) {
                toggle_laser = true;
            }
            if i.consume_key(Modifiers::NONE, Key::S) {
                toggle_spotlight = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Z) {
                toggle_zoom = true;
            }
            if i.consume_key(Modifiers::NONE, Key::D) {
                toggle_pen = true;
            }
            if i.consume_key(Modifiers::NONE, Key::U) {
                toggle_highlighter = true;
            }
            if matches!(self.tool, StageTool::Pen | StageTool::Highlighter) {
                if i.consume_key(Modifiers::NONE, Key::OpenBracket) {
                    stroke_size_delta = -1;
                }
                if i.consume_key(Modifiers::NONE, Key::CloseBracket) {
                    stroke_size_delta = 1;
                }
            }
            // Require Shift+C so a stray unmodified C tap never wipes slide ink (`BUG-091`).
            if i.consume_key(Modifiers::SHIFT, Key::C) {
                clear_strokes = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Questionmark)
                || i.consume_key(Modifiers::SHIFT, Key::Slash)
                || i.consume_key(Modifiers::NONE, Key::H)
            {
                toggle_shortcuts = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Enter) {
                enter = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Backspace) {
                backspace = true;
            }
            for k in [Key::ArrowRight, Key::ArrowDown, Key::PageDown, Key::Space] {
                next |= i.consume_key(Modifiers::NONE, k);
            }
            for k in [Key::ArrowLeft, Key::ArrowUp, Key::PageUp] {
                back |= i.consume_key(Modifiers::NONE, k);
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                if !self.jump_digits.is_empty() {
                    self.jump_digits.clear();
                    self.jump_at = None;
                } else if self.shortcuts_open {
                    self.shortcuts_open = false;
                } else if self.target_menu_open
                    || self.export_menu_open
                    || self.view_menu_open
                    || self.sections_menu_open
                {
                    self.target_menu_open = false;
                    self.export_menu_open = false;
                    self.view_menu_open = false;
                    self.sections_menu_open = false;
                } else if self.overview {
                    self.overview = false;
                } else if self.screen != ScreenMode::Normal {
                    self.set_screen(ScreenMode::Normal);
                } else if self.tool != StageTool::None {
                    self.toggle_tool(self.tool);
                } else {
                    keep = false;
                }
            }
        });

        if undo_stroke {
            self.undo_stroke();
        }
        if let Some(ch) = digit {
            if self.jump_digits.len() < 4 {
                self.jump_digits.push(ch);
            }
            self.jump_at = Some(Instant::now());
        } else if enter {
            if !self.jump_digits.is_empty() {
                if let Ok(n) = self.jump_digits.parse::<usize>() {
                    self.go(n as f64);
                    self.overview = false;
                }
                self.jump_digits.clear();
                self.jump_at = None;
            } else if self.overview {
                self.overview = false;
            } else if !self.shortcuts_open {
                next = true;
            }
        } else if backspace {
            if !self.jump_digits.is_empty() {
                self.jump_digits.pop();
                self.jump_at = (!self.jump_digits.is_empty()).then(Instant::now);
            } else {
                back = true;
            }
        }
        if toggle_blackout {
            self.toggle_blackout();
        }
        if toggle_whiteout {
            self.toggle_whiteout();
        }
        if toggle_freeze {
            self.toggle_freeze();
        }
        if toggle_overview {
            self.overview = !self.overview;
            if self.overview {
                self.commit_editing_notes();
                self.editing_slide_jump = false;
            }
            self.invalidate_renders();
        }
        if toggle_filmstrip {
            self.store.filmstrip = !self.store.filmstrip;
            self.mark_store_dirty();
            self.invalidate_renders();
        }
        if toggle_notes {
            self.toggle_notes_panel();
        }
        if insert_whiteboard {
            self.insert_whiteboard_after_current();
        }
        if toggle_swap_viewports {
            self.toggle_swap_viewports();
        }
        if toggle_shortcuts {
            self.shortcuts_open = !self.shortcuts_open;
            if self.shortcuts_open {
                self.target_menu_open = false;
                self.export_menu_open = false;
                self.view_menu_open = false;
                self.sections_menu_open = false;
            }
        }
        if toggle_laser {
            self.toggle_tool(StageTool::Laser);
        }
        if toggle_spotlight {
            self.toggle_tool(StageTool::Spotlight);
        }
        if toggle_zoom {
            self.toggle_tool(StageTool::Zoom);
        }
        if toggle_pen {
            self.toggle_tool(StageTool::Pen);
        }
        if toggle_highlighter {
            self.toggle_tool(StageTool::Highlighter);
        }
        if stroke_size_delta != 0 {
            self.step_active_stroke_size(stroke_size_delta);
        }
        if clear_strokes {
            self.clear_slide_strokes();
        }
        if next_section {
            self.jump_section(1);
        } else if prev_section {
            self.jump_section(-1);
        } else if next {
            self.go(self.page as f64 + 1.0);
        } else if back {
            self.go(self.page as f64 - 1.0);
        }
        let (home, end, p, t, r) = ctx.input_mut(|i| {
            use egui::{Key, Modifiers};
            (
                i.consume_key(Modifiers::NONE, Key::Home),
                i.consume_key(Modifiers::NONE, Key::End),
                !presenter && i.consume_key(Modifiers::NONE, Key::P),
                presenter && i.consume_key(Modifiers::NONE, Key::T),
                presenter && i.consume_key(Modifiers::NONE, Key::R),
            )
        });
        if home {
            self.go(1.0);
        }
        if end {
            self.go(total as f64);
        }
        if p {
            self.presenter = true;
        }
        if t {
            self.toggle_timer();
        }
        if r {
            self.reset_timer();
        }
        keep
    }
}

impl Drop for Presentation {
    fn drop(&mut self) {
        self.finish_active_stroke();
        self.flush_store();
    }
}

/// Snaps `end` cleanly to an exact horizontal or vertical line from `anchor` when within ~4 deg.
fn snap_straight_line(anchor: [f32; 2], end: [f32; 2], slide_rect: Rect) -> [f32; 2] {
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
fn simplify_stroke_points(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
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

const HIGHLIGHTER_ALPHA: u8 = 92;
const MAX_HIGHLIGHTER_CACHE: usize = 128;
const MAX_ACTIVE_HIGHLIGHTER_SLOTS: usize = 8;
/// Byte budget for cached highlighter masks. A single 2048×2048 mask is 16 MiB, so the old
/// count-only cap could pin ~2 GiB of VRAM.
const MAX_HIGHLIGHTER_BYTES: usize = 64 << 20;

struct CachedHighlightMask {
    tex: TextureHandle,
    /// Tight normalized UV rect inside `[0, 1] x [0, 1]` on the slide.
    uv_rect: Rect,
    last_used: u64,
    bytes: usize,
}

struct ActiveHighlightMask {
    geom_hash: u64,
    uv_rect: Rect,
    tex: TextureHandle,
    last_used: u64,
    bytes: usize,
}

#[derive(Default)]
struct HighlighterCache {
    committed: HashMap<(u64, u32, u32), CachedHighlightMask>,
    committed_bytes: usize,
    /// Keyed per rendered slide pixel size `(slide_px_w, slide_px_h)` so simultaneous views in
    /// the same frame (Audience fullscreen, Presenter stage, Filmstrip thumbnail) each update
    /// their own native-resolution GPU texture instead of overwriting a shared handle.
    active: HashMap<(u32, u32), ActiveHighlightMask>,
}

impl HighlighterCache {
    /// Inserts a committed mask and keeps the running byte total exact.
    fn insert_committed(&mut self, key: (u64, u32, u32), mask: CachedHighlightMask) {
        let bytes = mask.bytes;
        if let Some(old) = self.committed.insert(key, mask) {
            self.committed_bytes = self.committed_bytes.saturating_sub(old.bytes);
        }
        self.committed_bytes = self.committed_bytes.saturating_add(bytes);
    }

    /// Evicts least-recently-used masks until both the byte and count caps hold.
    fn trim(&mut self) {
        while self.committed_bytes > MAX_HIGHLIGHTER_BYTES
            || self.committed.len() > MAX_HIGHLIGHTER_CACHE
        {
            let Some(&oldest) = self
                .committed
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k)
            else {
                break;
            };
            if let Some(old) = self.committed.remove(&oldest) {
                self.committed_bytes = self.committed_bytes.saturating_sub(old.bytes);
            }
        }
    }

    fn promote_active(&mut self, stroke: &StrokePath, frame: u64) {
        if !stroke.highlighter {
            self.active.clear();
            return;
        }
        let target_hash = hash_highlighter_geometry(stroke);
        let drained: Vec<_> = self.active.drain().collect();
        for ((px_w, px_h), slot) in drained {
            if slot.geom_hash == target_hash {
                self.insert_committed(
                    (target_hash, px_w, px_h),
                    CachedHighlightMask {
                        tex: slot.tex,
                        uv_rect: slot.uv_rect,
                        last_used: frame,
                        bytes: slot.bytes,
                    },
                );
            }
        }
        self.trim();
    }
}

fn hash_highlighter_geometry(s: &StrokePath) -> u64 {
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
fn rasterize_highlighter_mask(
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

fn paint_stroke(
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
            // trim() may have evicted the mask just inserted if it alone exceeds the budget.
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

fn index_outline(nodes: &[OutlineNode]) -> BTreeMap<usize, String> {
    let mut map = BTreeMap::new();
    fn walk(nodes: &[OutlineNode], map: &mut BTreeMap<usize, String>) {
        for n in nodes {
            if let Some(Target::Page { index, .. }) = n.target {
                let slide = index + 1;
                let title = n.title.trim();
                if !title.is_empty() {
                    map.entry(slide).or_insert_with(|| title.to_owned());
                }
            }
            walk(&n.children, map);
        }
    }
    walk(nodes, &mut map);
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn stroke_points_are_simplified_and_capped() {
        let dense: Vec<[f32; 2]> = (0..5000).map(|i| [i as f32 * 1e-5, 0.5]).collect();
        let out = simplify_stroke_points(&dense);
        assert!(out.len() <= 1024, "{} points kept", out.len());
        assert!(out.len() < dense.len());
        assert_eq!(*out.last().unwrap(), *dense.last().unwrap());
        assert_eq!(
            simplify_stroke_points(&[[0.1, 0.1], [0.2, 0.2]]),
            vec![[0.1, 0.1], [0.2, 0.2]]
        );
    }

    #[test]
    fn invalidating_renders_bumps_epoch_and_drops_pending() {
        let ctx = egui::Context::default();
        let mut p = test_presentation(&ctx);
        p.asked.insert((0, scale_key(1.0)));
        let before = p.engine.epoch.load(Ordering::Relaxed);
        p.invalidate_renders();
        assert!(p.engine.epoch.load(Ordering::Relaxed) > before);
        assert!(p.asked.is_empty());
    }

    #[test]
    fn receive_caps_texture_uploads_per_frame() {
        let ctx = egui::Context::default();
        let mut p = test_presentation(&ctx);
        // Overview keeps every page, so only the per-frame cap limits arrivals here.
        p.overview = true;
        let tx = p.engine.done_sender();
        for page in 0..5 {
            tx.send(Done::Rendered {
                doc: p.doc,
                page,
                scale: 1.0,
                dark: false,
                thumb: false,
                image: egui::ColorImage::filled([32, 32], Color32::WHITE),
            })
            .unwrap();
        }
        p.receive(&ctx);
        assert_eq!(p.tex.len(), 2, "a burst is spread over frames");
        receive_all(&mut p, &ctx);
        assert_eq!(p.tex.len(), 5);
    }

    #[test]
    fn highlighter_cache_evicts_by_bytes() {
        let ctx = egui::Context::default();
        let mut cache = HighlighterCache::default();
        let side = 512;
        let bytes = side * side * 4;
        let n = MAX_HIGHLIGHTER_BYTES / bytes + 4;
        for i in 0..n {
            let tex = ctx.load_texture(
                format!("hl-{i}"),
                egui::ColorImage::filled([side, side], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            );
            cache.insert_committed(
                (i as u64, side as u32, side as u32),
                CachedHighlightMask {
                    tex,
                    uv_rect: Rect::NOTHING,
                    last_used: i as u64,
                    bytes,
                },
            );
            cache.trim();
        }
        assert!(cache.committed_bytes <= MAX_HIGHLIGHTER_BYTES);
        assert!(cache.committed.len() < n);
    }

    fn test_presentation(ctx: &egui::Context) -> Presentation {
        let mut p = Presentation::new(ctx, Arc::new(Vec::new()), 1);
        p.sizes = vec![
            vec2(362.83, 272.13),
            vec2(362.83, 272.13),
            vec2(362.83, 272.13),
        ];
        p
    }

    /// Drains queued engine messages through the per-frame upload cap in `receive`.
    fn receive_all(p: &mut Presentation, ctx: &egui::Context) {
        for _ in 0..16 {
            p.receive(ctx);
        }
    }

    fn setup_fonts(ctx: &egui::Context) {
        crate::theme::install_fonts(ctx);
        crate::theme::apply(ctx, &crate::theme::DARK);
    }

    #[test]
    fn audience_hud_stays_stable_and_clickable_on_hover() {
        let mut h = egui_kittest::Harness::builder()
            .with_size([1200.0, 740.0])
            .with_context_setup(setup_fonts)
            .build_ui_state(
                |ui, state: &mut (Option<Presentation>, bool)| {
                    let p = state.0.get_or_insert_with(|| test_presentation(ui.ctx()));
                    stage::audience_ui(p, ui.ctx(), &crate::theme::DARK, &mut state.1);
                },
                (None, true),
            );
        h.step();

        // Move pointer into the bottom HUD bar region.
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(pos2(600.0, 740.0 - 32.0)));
        h.step();

        let presenter_rect = h
            .query_by_label("Presenter")
            .expect("HUD should appear when pointer enters bottom bar")
            .rect();
        // Move pointer directly onto the Presenter button and hold steady PAST the 2.2s idle
        // auto-hide window (via simulated time), verifying zero oscillation and no premature hide.
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(presenter_rect.center()));
        for frame in 0..12 {
            crate::testing::advance_time_and_step(&mut h, 0.3);
            assert!(
                h.query_by_label("Presenter").is_some(),
                "audience bottom HUD flickered or hid while hovered on frame {frame}"
            );
        }
        crate::testing::assert_settles(&mut h, "audience HUD hovered");
        crate::testing::assert_ui_geometry(&h, "audience HUD hovered");

        // Clicking a non-button gap inside the HUD pill must be blocked and NOT advance the slide.
        let hud_gap = pos2(presenter_rect.left() - 4.0, presenter_rect.center().y);
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(hud_gap));
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: hud_gap,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: hud_gap,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        assert_eq!(
            h.state().0.as_ref().unwrap().page,
            1,
            "clicking HUD pill padding should not advance slide"
        );

        // Clicking Presenter activates presenter mode without advancing the slide.
        h.get_by_label("Presenter").click();
        h.step();
        {
            let p = h.state().0.as_ref().unwrap();
            assert!(
                p.presenter,
                "clicking Presenter should enable presenter mode"
            );
            assert_eq!(
                p.page, 1,
                "clicking Presenter should not fall through to advance slide"
            );
        }

        // Clicking Next slide advances from slide 1 to slide 2.
        h.get_by_label("Next slide").click();
        h.step();
        assert_eq!(h.state().0.as_ref().unwrap().page, 2);

        // Clicking Annotate toggles Pen on AND keeps the HUD usable while hovered so Pen can be
        // toggled back off cleanly.
        h.get_by_label("Annotate slide (D)").click();
        h.step();
        assert_eq!(h.state().0.as_ref().unwrap().tool, StageTool::Pen);
        assert!(
            h.query_by_label("Annotate slide (D)").is_some(),
            "HUD should remain interactive while hovered even with Pen active"
        );
        // While Pen is active + slide frozen, clicking the stage must NOT advance slides behind
        // the frozen audience screen (PRES-14).
        h.state_mut().0.as_mut().unwrap().frozen_page = Some(DeckItem::Pdf(1));
        let stage_pt = pos2(900.0, 300.0);
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(stage_pt));
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: stage_pt,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: stage_pt,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        assert_eq!(
            h.state().0.as_ref().unwrap().page,
            2,
            "stage click with frozen+Pen should not advance slide"
        );

        // Move back to HUD and toggle Pen off.
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(presenter_rect.center()));
        h.step();
        h.get_by_label("Annotate slide (D)").click();
        h.step();
        assert_eq!(h.state().0.as_ref().unwrap().tool, StageTool::None);
    }

    #[test]
    fn presenter_footer_popovers_isolation_and_viewport_matrix() {
        // Contract: per-page texture cache holds at least 4 sizes (audience + presenter + Beamer
        // notes + filmstrip) so Presenter View never enters an eviction/re-render loop (PRES-02).
        const { assert!(MAX_RENDERED_SIZES_PER_PAGE >= 4) };

        let mut h = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut (Option<Presentation>, bool)| {
                let p = state.0.get_or_insert_with(|| test_presentation(ui.ctx()));
                state.1 = p.presenter_ui(ui, &crate::theme::LIGHT);
            },
            (None, true),
        );
        h.step();

        // Speaker notes auto-hide when the deck has no notes; View popover toggles them on/off
        // and updates panel visibility cleanly.
        assert!(
            !h.state().0.as_ref().unwrap().notes_visible(),
            "notes panel should auto-hide on decks with no speaker notes"
        );
        h.get_by_label("View").click();
        h.run_steps(2);
        assert!(h.state().0.as_ref().unwrap().view_menu_open);
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Speaker notes")
            .click();
        h.run_steps(2);
        assert!(
            h.state().0.as_ref().unwrap().notes_visible(),
            "View switch should show Speaker notes panel"
        );
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Next slide")
            .click();
        h.run_steps(2);
        assert!(
            !h.state().0.as_ref().unwrap().store.show_next,
            "View switch should hide Next slide panel"
        );
        // Dismiss View popover by clicking outside.
        h.state_mut().0.as_mut().unwrap().view_menu_open = false;
        h.state_mut().0.as_mut().unwrap().store.show_next = true;
        h.run_steps(2);

        // Open Save PDF popover, verify clicking directly over the underlying Overview button
        // dismisses the popover via the foreground scrim WITHOUT toggling Overview (PRES-08).
        let overview_pos = h.get_by_label("Overview").rect().center();
        h.get_by_label("Save PDF").click();
        h.run_steps(2);
        assert!(h.state().0.as_ref().unwrap().export_menu_open);
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(overview_pos));
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: overview_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: overview_pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(2);
        {
            let p = h.state().0.as_ref().unwrap();
            assert!(!p.export_menu_open, "outside click should close popover");
            assert!(
                !p.overview,
                "outside click on popover scrim must not leak release to Overview"
            );
        }

        // Open Save PDF popover again and trigger annotated handout export.
        h.get_by_label("Save PDF").click();
        h.run_steps(2);
        h.get_by_label("Slides + speaker notes (handout)…").click();
        h.run_steps(2);
        let p = h.state_mut().0.as_mut().unwrap();
        assert!(!p.export_menu_open);
        let actions = p.take_actions();
        assert!(matches!(
            actions.as_slice(),
            [PresentAction::ExportPdf {
                include_notes: true
            }]
        ));

        // Keys behind overlays/popovers must not mutate slides/blanking (PRES-05),
        // overview/go clears editing_notes (PRES-07), and close_presenter_console resets flags (PRES-06).
        p.editing_notes = true;
        p.go(2.0);
        assert!(!p.editing_notes, "go() should clear editing_notes");
        p.shortcuts_open = true;
        h.key_press(egui::Key::ArrowRight);
        let ctx = h.ctx.clone();
        let keep = h.state_mut().0.as_mut().unwrap().keys(&ctx, true);
        assert!(keep);
        assert_eq!(
            h.state().0.as_ref().unwrap().page,
            2,
            "ArrowRight behind shortcuts_open must not advance slide"
        );
        h.state_mut().0.as_mut().unwrap().close_presenter_console();
        {
            let p = h.state().0.as_ref().unwrap();
            assert!(
                !p.presenter
                    && !p.shortcuts_open
                    && !p.editing_notes
                    && !p.target_menu_open
                    && !p.view_menu_open
            );
        }

        // Sweep every viewport size from 1400x900 down to 35x35 across overlays, modes, and BOTH
        // light and dark themes (catches PRES-03, PRES-04, PRES-09, PRES-10, PRES-17, PRES-18).
        for (theme_name, pal) in [("light", crate::theme::LIGHT), ("dark", crate::theme::DARK)] {
            for &size in crate::testing::VIEWPORT_MATRIX {
                for mode in 0..8u8 {
                    let mut mh = crate::testing::cpu_harness_state(
                        size,
                        pal,
                        move |ui, state: &mut Option<Presentation>| {
                            let p = state.get_or_insert_with(|| {
                                let mut pr = test_presentation(ui.ctx());
                                pr.store.target_minutes = Some(15);
                                pr.store.show_notes = Some(mode != 5);
                                pr.store.notes_on_right = mode == 6;
                                pr.store.force_dark = mode == 6;
                                pr.store.filmstrip = mode == 1;
                                pr.target_menu_open = mode == 2;
                                pr.export_menu_open = mode == 3;
                                pr.shortcuts_open = mode == 4;
                                pr.view_menu_open = mode == 5;
                                pr.overview = mode == 7;
                                if mode == 1 {
                                    pr.tool = StageTool::Pen;
                                    pr.store.annotations.insert(
                                        1,
                                        vec![StrokePath {
                                            color: PenColor::Crimson,
                                            width: StrokeSize::Medium.pen_width(),
                                            highlighter: false,
                                            points: vec![[0.2, 0.2], [0.4, 0.3]],
                                        }],
                                    );
                                }
                                if mode == 6 {
                                    pr.frozen_page = Some(DeckItem::Pdf(1));
                                    pr.tool = StageTool::Laser;
                                    pr.tex_notes.insert(1, "# Intro\n- Key point".into());
                                    pr.tex_notes.insert(2, "Transition to results".into());
                                }
                                pr
                            });
                            p.presenter_ui(ui, &pal);
                        },
                        None,
                    );
                    mh.run_steps(2);
                    crate::testing::assert_ui_geometry(
                        &mh,
                        &format!("presenter_ui theme={theme_name} size={size:?} mode={mode}"),
                    );
                }
            }
        }
    }

    #[test]
    fn presenter_customization_notes_swap_dark_stage_and_frozen_push() {
        let mut h = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let p = state.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.tex_notes.insert(1, "# Opening\n- Welcome".into());
                    pr.tex_notes
                        .insert(2, "Highlight the convergence proof".into());
                    pr
                });
                p.presenter_ui(ui, &crate::theme::LIGHT);
            },
            None,
        );
        h.run_steps(2);

        // Deck with .tex notes auto-shows Speaker notes and reports "From .tex" origin.
        {
            let p = h.state().as_ref().unwrap();
            assert!(p.notes_visible());
            assert_eq!(p.note_origin(1), Some("From .tex"));
            assert!(!p.can_reset_note_to_tex(1));
        }

        // Open View popover and toggle Notes on right + Dark stage.
        h.get_by_label("View").click();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Notes on right")
            .click();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Dark stage")
            .click();
        h.run_steps(2);
        {
            let p = h.state().as_ref().unwrap();
            assert!(p.store.notes_on_right);
            assert!(p.store.force_dark);
            assert!(p.effective_palette(&crate::theme::LIGHT).dark);
            assert_eq!(PenColor::ALL.len(), 4);
        }
        // Close View popover, freeze audience on slide 1, browse to slide 2, and push slide 2.
        h.state_mut().as_mut().unwrap().view_menu_open = false;
        h.state_mut().as_mut().unwrap().toggle_freeze();
        h.state_mut().as_mut().unwrap().go(2.0);
        h.run_steps(2);
        assert_eq!(
            h.state().as_ref().unwrap().frozen_page,
            Some(DeckItem::Pdf(0))
        );
        assert!(h.state().as_ref().unwrap().filmstrip_scroll_pending);
        h.get_by_label("Show this slide to the audience while staying frozen")
            .click();
        h.run_steps(2);
        assert_eq!(
            h.state().as_ref().unwrap().frozen_page,
            Some(DeckItem::Pdf(1))
        );

        // Overview + Enter closes overview cleanly onto the selected slide.
        let mut h_ov = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut (Option<Presentation>, bool)| {
                let p = state.0.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.overview = true;
                    pr
                });
                state.1 = p.keys(ui.ctx(), true);
                p.presenter_ui(ui, &crate::theme::LIGHT);
            },
            (None, true),
        );
        h_ov.step();
        h_ov.key_press(egui::Key::ArrowRight);
        h_ov.step();
        assert_eq!(h_ov.state().0.as_ref().unwrap().page, 2);
        assert!(h_ov.state().0.as_ref().unwrap().overview);
        h_ov.key_press(egui::Key::Enter);
        h_ov.step();
        assert!(h_ov.state().1);
        assert!(!h_ov.state().0.as_ref().unwrap().overview);
        assert_eq!(h_ov.state().0.as_ref().unwrap().page, 2);
    }

    #[test]
    fn whiteboards_sections_highlighter_shift_lines_and_rehearsal_timings() {
        let mut h = crate::testing::cpu_harness_state(
            [1200.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let p = state.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.sections.insert(1, "Introduction".into());
                    pr.sections.insert(3, "Appendix".into());
                    pr
                });
                p.keys(ui.ctx(), true);
                p.presenter_ui(ui, &crate::theme::LIGHT);
            },
            None,
        );
        h.run_steps(2);

        // Section quick-jump via Shift+ArrowRight / Shift+ArrowLeft and header popover.
        assert_eq!(h.state().as_ref().unwrap().page, 1);
        h.state_mut().as_mut().unwrap().jump_section(1);
        assert_eq!(h.state().as_ref().unwrap().page, 3);
        h.state_mut().as_mut().unwrap().jump_section(-1);
        assert_eq!(h.state().as_ref().unwrap().page, 1);
        h.run_steps(2);
        h.get_by_label("Introduction").click();
        h.run_steps(2);
        assert!(h.state().as_ref().unwrap().sections_menu_open);
        h.get_by_label("Appendix").click();
        h.run_steps(2);
        assert_eq!(h.state().as_ref().unwrap().page, 3);
        assert!(!h.state().as_ref().unwrap().sections_menu_open);

        // Insert a blank whiteboard slide after slide 3: switches to it and arms Pen automatically.
        h.get_by_label("Add blank whiteboard slide (K)").click();
        h.run_steps(2);
        let wb_id = {
            let p = h.state().as_ref().unwrap();
            assert_eq!(p.total(), 4);
            assert_eq!(p.page, 4);
            assert_eq!(p.tool, StageTool::Pen);
            p.current_whiteboard_id().expect("should be on whiteboard")
        };

        // Toggle Grid on whiteboard and switch to translucent Highlighter, drawing a Shift-snapped line.
        h.get_by_label("Grid").click();
        h.run_steps(2);
        assert!(
            h.state()
                .as_ref()
                .unwrap()
                .store
                .whiteboard(wb_id)
                .unwrap()
                .grid
        );

        // Pen and Highlighter keep independent 3-step stroke sizes (Fine / Medium / Bold).
        h.get_by_label("Fine stroke").click();
        h.run_steps(2);
        assert_eq!(
            h.state().as_ref().unwrap().store.pen_size,
            StrokeSize::Small
        );

        h.state_mut()
            .as_mut()
            .unwrap()
            .toggle_tool(StageTool::Highlighter);
        h.run_steps(2);
        assert_eq!(
            h.state().as_ref().unwrap().store.highlighter_size,
            StrokeSize::Medium,
            "Highlighter keeps its own independent size"
        );
        h.get_by_label("Bold stroke").click();
        h.run_steps(2);
        assert_eq!(
            h.state().as_ref().unwrap().store.highlighter_size,
            StrokeSize::Large
        );
        let p0 = pos2(420.0, 320.0);
        let p1 = pos2(660.0, 324.0);
        h.input_mut()
            .events
            .push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
        h.input_mut().events.push(egui::Event::PointerMoved(p0));
        h.step();
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: p0,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::SHIFT,
        });
        h.step();
        h.input_mut().events.push(egui::Event::PointerMoved(p1));
        h.step();
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: p1,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::SHIFT,
        });
        h.input_mut()
            .events
            .push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        h.run_steps(2);
        {
            let p = h.state().as_ref().unwrap();
            let wb = p.store.whiteboard(wb_id).unwrap();
            assert_eq!(wb.strokes.len(), 1);
            assert!(wb.strokes[0].highlighter);
            assert_eq!(
                wb.strokes[0].points.len(),
                2,
                "Shift-drag should produce a crisp 2-point straight line"
            );
            assert!(
                (wb.strokes[0].points[0][1] - wb.strokes[0].points[1][1]).abs() < 1e-5,
                "nearly horizontal Shift-line should snap cleanly to exact horizontal: {:?}",
                wb.strokes[0].points
            );
            assert_eq!(p.store.annotated_slide_count(), 1);

            // Direct geometry check for H/V snap and unconstrained diagonals.
            let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 450.0));
            let h_snap = snap_straight_line([0.2, 0.5], [0.7, 0.51], r);
            assert!((h_snap[1] - 0.5).abs() < 1e-6);
            let v_snap = snap_straight_line([0.5, 0.2], [0.505, 0.8], r);
            assert!((v_snap[0] - 0.5).abs() < 1e-6);
            let diag = snap_straight_line([0.2, 0.2], [0.6, 0.6], r);
            assert_eq!(diag, [0.6, 0.6]);
        }

        // Rehearsal per-slide timings track cumulative time and slowest_slides ranks them.
        {
            let p = h.state_mut().as_mut().unwrap();
            p.slide_timings.insert(DeckItem::Pdf(0), 14.0);
            p.slide_timings.insert(DeckItem::Pdf(2), 42.0);
            let top = p.slowest_slides(2);
            assert_eq!(top[0].0, 3);
            assert_eq!(top[1].0, 1);
            p.reset_timer();
            assert!(p.slide_timings.is_empty());
        }

        // Remove whiteboard cleanly restores deck size and clamps page.
        h.get_by_label("Remove whiteboard slide").click();
        h.run_steps(2);
        {
            let p = h.state().as_ref().unwrap();
            assert_eq!(p.total(), 3);
            assert_eq!(p.page, 3);
            assert!(p.current_whiteboard_id().is_none());
        }
        crate::testing::assert_ui_geometry(&h, "presenter post-whiteboard removal");
    }

    #[test]
    fn laser_and_spotlight_only_light_while_pressed() {
        for tool in [StageTool::Laser, StageTool::Spotlight, StageTool::Zoom] {
            let mut h = crate::testing::cpu_harness_state(
                [1200.0, 740.0],
                crate::theme::DARK,
                move |ui, state: &mut (Option<Presentation>, bool)| {
                    let p = state.0.get_or_insert_with(|| {
                        let mut pr = test_presentation(ui.ctx());
                        pr.tool = tool;
                        pr
                    });
                    stage::audience_ui(p, ui.ctx(), &crate::theme::DARK, &mut state.1);
                },
                (None, true),
            );
            h.run_steps(2);

            // Hovering the slide with Laser/Spotlight enabled must NOT light the pointer.
            let center = pos2(600.0, 370.0);
            h.input_mut().events.push(egui::Event::PointerMoved(center));
            h.run_steps(2);
            assert!(
                h.state().0.as_ref().unwrap().pointer_uv.is_none(),
                "{tool:?} should stay off on hover alone"
            );

            // Pressing & holding on the slide lights the pointer.
            h.input_mut().events.push(egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            });
            h.step();
            assert!(
                h.state().0.as_ref().unwrap().pointer_uv.is_some(),
                "{tool:?} should light while primary button is held"
            );
            crate::testing::assert_ui_geometry(&h, &format!("{tool:?} active"));

            // Releasing immediately turns the pointer back off.
            h.input_mut().events.push(egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
            h.run_steps(2);
            assert!(
                h.state().0.as_ref().unwrap().pointer_uv.is_none(),
                "{tool:?} should turn off on release"
            );
        }
    }

    #[test]
    fn highlighter_mask_has_uniform_alpha_without_cap_or_bend_overlap() {
        let slide_size = vec2(800.0, 600.0);
        // A gnarly highlighter path combining horizontal segments, sharp hairpin reversals, and a
        // self-crossing loop — the exact cases that caused dark half-circles and shards in epaint.
        let stroke = StrokePath {
            color: PenColor::Crimson,
            width: 0.032,
            highlighter: true,
            points: vec![
                [0.20, 0.20],
                [0.65, 0.20],
                [0.25, 0.22], // sharp ~177 deg hairpin reversal
                [0.60, 0.50],
                [0.45, 0.65],
                [0.35, 0.50],
                [0.55, 0.45], // crosses back over itself
            ],
        };
        let (uv_rect, img) =
            rasterize_highlighter_mask(&stroke, slide_size, 1.0).expect("mask should rasterize");
        assert!(img.width() > 20 && img.height() > 20);
        assert!(uv_rect.width() > 0.0 && uv_rect.height() > 0.0);

        let sample = |u: f32, v: f32| -> Color32 {
            let fx = ((u - uv_rect.left()) / uv_rect.width() * img.width() as f32)
                .clamp(0.0, (img.width() - 1) as f32) as usize;
            let fy = ((v - uv_rect.top()) / uv_rect.height() * img.height() as f32)
                .clamp(0.0, (img.height() - 1) as f32) as usize;
            img.pixels[fy * img.width() + fx]
        };

        // Every interior point (start cap, sharp hairpin bend, self-crossing, end cap) must have
        // exact uniform opaque white coverage (255) so single-pass GPU tinting yields uniform alpha.
        for &[u, v] in &[
            [0.20, 0.20], // start endpoint
            [0.42, 0.20], // straight interior
            [0.65, 0.20], // hairpin vertex
            [0.25, 0.22], // second hairpin vertex
            [0.55, 0.45], // end endpoint
        ] {
            assert_eq!(
                sample(u, v),
                Color32::WHITE,
                "interior mask sample at ({u}, {v}) should be solid white"
            );
        }
        // Outside the stroke must stay completely transparent.
        assert_eq!(img.pixels[0], Color32::TRANSPARENT);

        // Single-point click dot also rasterizes cleanly as an opaque disc.
        let dot = StrokePath {
            color: PenColor::Amber,
            width: 0.032,
            highlighter: true,
            points: vec![[0.50, 0.50]],
        };
        let (dot_uv, dot_img) =
            rasterize_highlighter_mask(&dot, slide_size, 1.0).expect("dot should rasterize");
        let cx = ((0.50 - dot_uv.left()) / dot_uv.width() * dot_img.width() as f32) as usize;
        let cy = ((0.50 - dot_uv.top()) / dot_uv.height() * dot_img.height() as f32) as usize;
        assert_eq!(dot_img.pixels[cy * dot_img.width() + cx], Color32::WHITE);
    }

    #[test]
    fn active_highlighter_keeps_distinct_native_res_textures_across_stage_and_filmstrip() {
        let mut h = crate::testing::cpu_harness_state(
            [1280.0, 820.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let p = state.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.store.filmstrip = true;
                    pr.tool = StageTool::Highlighter;
                    pr.active_stroke = Some(StrokePath {
                        color: PenColor::Crimson,
                        width: 0.032,
                        highlighter: true,
                        points: vec![[0.25, 0.20], [0.35, 0.80]],
                    });
                    pr
                });
                // Render both Audience stage and Presenter stage + Filmstrip in the same frame!
                let mut keep = true;
                stage::audience_ui(p, ui.ctx(), &crate::theme::LIGHT, &mut keep);
                p.presenter_ui(ui, &crate::theme::LIGHT);
            },
            None,
        );
        h.run_steps(2);

        {
            let p = h.state().as_ref().unwrap();
            // Audience stage, Presenter current-slide card, and Filmstrip thumbnail must each get
            // their own active texture handle (never overwriting the main stage with a tiny
            // filmstrip thumbnail texture).
            assert!(
                p.hl_cache.active.len() >= 2,
                "expected distinct active textures per slide size, got {}",
                p.hl_cache.active.len()
            );
            let ids: HashSet<egui::TextureId> =
                p.hl_cache.active.values().map(|s| s.tex.id()).collect();
            assert_eq!(ids.len(), p.hl_cache.active.len());
            let max_tex_h = p
                .hl_cache
                .active
                .values()
                .map(|s| s.tex.size()[1])
                .max()
                .unwrap();
            assert!(
                max_tex_h > 200,
                "main stage active highlighter texture must stay crisp full-res, got height {max_tex_h}"
            );
        }

        // Finishing the stroke promotes the exact same GPU textures into `committed` with zero snap.
        let active_ids: HashSet<egui::TextureId> = h
            .state()
            .as_ref()
            .unwrap()
            .hl_cache
            .active
            .values()
            .map(|s| s.tex.id())
            .collect();
        h.state_mut().as_mut().unwrap().finish_active_stroke();
        let committed_ids: HashSet<egui::TextureId> = h
            .state()
            .as_ref()
            .unwrap()
            .hl_cache
            .committed
            .values()
            .map(|s| s.tex.id())
            .collect();
        assert!(active_ids.is_subset(&committed_ids));
    }

    #[test]
    fn receive_enforces_vram_budget_in_overview_and_filmstrip_while_keeping_active_slides() {
        assert_eq!(MAX_TEX_BYTES, 256 * 1024 * 1024);

        let img_64 = || egui::ColorImage::filled([64, 64], Color32::WHITE);
        let one_tex_bytes = 64 * 64 * 4;

        for (overview, filmstrip) in [(true, false), (false, true)] {
            let ctx = egui::Context::default();
            let mut p = Presentation::new(&ctx, Arc::new(Vec::new()), 1);
            assert_eq!(p.tex_budget, MAX_TEX_BYTES);

            p.sizes = vec![vec2(362.83, 272.13); 10];
            p.overview = overview;
            p.store.filmstrip = filmstrip;
            // Insert 3 whiteboards before PDF page 1 so logical deck indices differ from PDF indices.
            // Deck: [Wb1, Wb2, Wb3, Pdf0, Pdf1, Pdf2, Pdf3, Pdf4, Pdf5, Pdf6, Pdf7, Pdf8, Pdf9]
            for id in 1..=3 {
                p.store.whiteboards.push(WhiteboardSlide {
                    id,
                    after_pdf_page: 0,
                    grid: false,
                    strokes: Vec::new(),
                });
            }
            // Current slide = deck 6 (Pdf 2), next slide = deck 7 (Pdf 3), frozen = deck 10 (Pdf 6).
            p.page = 6;
            p.frozen_page = Some(DeckItem::Pdf(6));
            assert_eq!(p.deck_item(p.page), Some(DeckItem::Pdf(2)));
            assert_eq!(p.deck_item(p.page + 1), Some(DeckItem::Pdf(3)));
            assert_eq!(p.deck_item(10), Some(DeckItem::Pdf(6)));

            // Cap total GPU texture cache to 5 textures (80 KiB).
            p.tex_budget = 5 * one_tex_bytes;
            let tx = p.engine.done_sender();
            for page in 0..10 {
                tx.send(Done::Rendered {
                    doc: p.doc,
                    page,
                    scale: 1.0,
                    dark: false,
                    thumb: false,
                    image: img_64(),
                })
                .unwrap();
            }
            receive_all(&mut p, &ctx);

            assert!(
                p.tex_bytes() <= p.tex_budget,
                "mode (overview={overview}, filmstrip={filmstrip}): tex_bytes {} exceeded budget {}",
                p.tex_bytes(),
                p.tex_budget
            );
            assert_eq!(p.tex.len(), 5);
            // Active presentation slides (current=Pdf2, next=Pdf3, frozen=Pdf6) must never be evicted.
            assert!(p.tex.contains_key(&(2, scale_key(1.0))));
            assert!(p.tex.contains_key(&(3, scale_key(1.0))));
            assert!(p.tex.contains_key(&(6, scale_key(1.0))));
            // The 2 remaining budget slots must hold the most recently used non-exempt pages (8 and 9).
            assert!(p.tex.contains_key(&(8, scale_key(1.0))));
            assert!(p.tex.contains_key(&(9, scale_key(1.0))));
            // Older non-exempt pages must have been evicted.
            for evicted in [0, 1, 4, 5, 7] {
                assert!(
                    !p.tex.contains_key(&(evicted, scale_key(1.0))),
                    "expected LRU non-exempt page {evicted} to be evicted"
                );
            }

            // Refresh page 8's `used` timestamp so page 9 becomes the LRU non-exempt texture,
            // then receive page 0: page 9 must be evicted while page 8 and active slides stay.
            p.frame += 1;
            p.tex.get_mut(&(8, scale_key(1.0))).unwrap().1 = p.frame;
            tx.send(Done::Rendered {
                doc: p.doc,
                page: 0,
                scale: 1.0,
                dark: false,
                thumb: false,
                image: img_64(),
            })
            .unwrap();
            p.receive(&ctx);
            assert!(p.tex_bytes() <= p.tex_budget);
            assert!(p.tex.contains_key(&(0, scale_key(1.0))));
            assert!(p.tex.contains_key(&(8, scale_key(1.0))));
            assert!(
                !p.tex.contains_key(&(9, scale_key(1.0))),
                "older page 9 should be evicted before recently used page 8"
            );
            assert!(p.tex.contains_key(&(2, scale_key(1.0))));
            assert!(p.tex.contains_key(&(3, scale_key(1.0))));
            assert!(p.tex.contains_key(&(6, scale_key(1.0))));

            // Even if budget is smaller than the exempt slides alone, receive() must terminate
            // cleanly, evict all non-exempt slides, and preserve current/next/frozen slides.
            p.tex_budget = one_tex_bytes;
            tx.send(Done::Rendered {
                doc: p.doc,
                page: 5,
                scale: 1.0,
                dark: false,
                thumb: false,
                image: img_64(),
            })
            .unwrap();
            p.receive(&ctx);
            assert_eq!(p.tex.len(), 3);
            assert!(p.tex.contains_key(&(2, scale_key(1.0))));
            assert!(p.tex.contains_key(&(3, scale_key(1.0))));
            assert!(p.tex.contains_key(&(6, scale_key(1.0))));
        }
    }

    #[test]
    fn receive_and_loaded_resolve_pdf_indices_with_preceding_whiteboards_without_thrash() {
        let img_32 = || egui::ColorImage::filled([32, 32], Color32::WHITE);

        let mut h = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let p = state.get_or_insert_with(|| {
                    // Start presentation requesting 1-based PDF page 2.
                    let mut pr = Presentation::new(ui.ctx(), Arc::new(Vec::new()), 2);
                    // 3 whiteboards before PDF page 1 + 1 whiteboard after PDF page 1 = 4 preceding
                    // whiteboards before PDF page 2.
                    // Deck: [Wb1, Wb2, Wb3, Pdf0, Wb4, Pdf1, Pdf2, Pdf3, Pdf4, Pdf5, Pdf6, Pdf7]
                    for id in 1..=3 {
                        pr.store.whiteboards.push(WhiteboardSlide {
                            id,
                            after_pdf_page: 0,
                            grid: false,
                            strokes: Vec::new(),
                        });
                    }
                    pr.store.whiteboards.push(WhiteboardSlide {
                        id: 4,
                        after_pdf_page: 1,
                        grid: false,
                        strokes: Vec::new(),
                    });
                    pr
                });
                p.receive(ui.ctx());
                if !p.sizes.is_empty() {
                    let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
                    let _ = p.draw_deck_item(ui, rect, p.page);
                    if p.page < p.total() {
                        let _ = p.draw_deck_item(ui, rect, p.page + 1);
                    }
                    if let Some(fp) = p.frozen_deck_page() {
                        let _ = p.draw_deck_item(ui, rect, fp);
                    }
                }
            },
            None,
        );

        // Initialize Presentation.
        h.step();

        // Deliver Done::Loaded with 8 PDF pages: start=2 must map to logical deck index 6 (Pdf(1)).
        {
            let p = h.state().as_ref().unwrap();
            p.engine
                .done_sender()
                .send(Done::Loaded {
                    doc: p.doc,
                    result: Ok((vec![vec2(362.83, 272.13); 8], Vec::new())),
                })
                .unwrap();
        }
        h.step();
        {
            let p = h.state().as_ref().unwrap();
            assert_eq!(
                p.page, 6,
                "Done::Loaded must map start PDF page 2 through deck_index_for_pdf_page to deck 6"
            );
            assert_eq!(p.deck_item(p.page), Some(DeckItem::Pdf(1)));
            assert!(!p.overview && !p.store.filmstrip);
        }

        // Navigate to deck 8 (Pdf(3), preceded by 4 whiteboards) and freeze on deck 4 (Pdf(0),
        // preceded by 3 whiteboards). Previously `cur = 7` evicted Pdf(3) on arrival in an
        // infinite render/evict loop, and `frz = 3` evicted Pdf(0).
        {
            let p = h.state_mut().as_mut().unwrap();
            p.go(8.0);
            p.frozen_page = Some(DeckItem::Pdf(0));
            assert_eq!(p.deck_item(p.page), Some(DeckItem::Pdf(3)));
            assert_eq!(p.deck_item(p.page + 1), Some(DeckItem::Pdf(4)));
            assert_eq!(p.deck_item(4), Some(DeckItem::Pdf(0)));
            p.asked.clear();
        }

        // Frame 1: draw current (Pdf 3), next (Pdf 4), frozen (Pdf 0) -> populates `asked`.
        h.step();
        let requested_keys: Vec<(usize, u32)> = {
            let p = h.state().as_ref().unwrap();
            let mut keys: Vec<_> = p.asked.iter().copied().collect();
            keys.sort_unstable();
            keys
        };
        assert!(
            requested_keys.iter().any(|&(pg, _)| pg == 3)
                && requested_keys.iter().any(|&(pg, _)| pg == 4)
                && requested_keys.iter().any(|&(pg, _)| pg == 0),
            "expected render requests for current (3), next (4), and frozen (0), got {requested_keys:?}"
        );

        // Deliver rendered textures for all requested slides PLUS a far-away slide (Pdf 7, deck 12).
        {
            let p = h.state().as_ref().unwrap();
            let tx = p.engine.done_sender();
            for &(page, sk) in &requested_keys {
                tx.send(Done::Rendered {
                    doc: p.doc,
                    page,
                    scale: sk as f32 / 16.0,
                    dark: false,
                    thumb: false,
                    image: img_32(),
                })
                .unwrap();
            }
            tx.send(Done::Rendered {
                doc: p.doc,
                page: 7,
                scale: 1.0,
                dark: false,
                thumb: false,
                image: img_32(),
            })
            .unwrap();
        }

        // Frame 2: receive() caches Pdf 3, 4, 0, evicts far-away Pdf 7, and draw() reuses cache.
        // Several frames drain the per-frame upload cap.
        for _ in 0..3 {
            h.step();
        }
        {
            let p = h.state().as_ref().unwrap();
            assert!(p.rendered(), "current slide Pdf(3) must remain cached");
            for &(page, sk) in &requested_keys {
                assert!(
                    p.tex.contains_key(&(page, sk)),
                    "active/frozen/next PDF page {page} must NOT be evicted"
                );
            }
            assert!(
                !p.tex.keys().any(|k| k.0 == 7),
                "far-away PDF page 7 should be evicted outside deck window"
            );
            assert!(
                p.asked.is_empty(),
                "zero render/evict thrash expected after textures arrive, got asked={:?}",
                p.asked
            );
        }

        // Frame 3: drawing again must still issue zero new render requests.
        h.step();
        assert!(h.state().as_ref().unwrap().asked.is_empty());

        // When standing on whiteboard deck 3 (Wb3), next slide deck 4 (Pdf 0) must still be kept.
        {
            let p = h.state_mut().as_mut().unwrap();
            p.frozen_page = None;
            p.go(3.0);
            assert_eq!(p.deck_item(p.page), Some(DeckItem::Whiteboard(3)));
            assert_eq!(p.deck_item(p.page + 1), Some(DeckItem::Pdf(0)));
            p.engine
                .done_sender()
                .send(Done::Rendered {
                    doc: p.doc,
                    page: 0,
                    scale: 1.0,
                    dark: false,
                    thumb: false,
                    image: img_32(),
                })
                .unwrap();
        }
        let ctx = h.ctx.clone();
        h.state_mut().as_mut().unwrap().receive(&ctx);
        assert!(
            h.state()
                .as_ref()
                .unwrap()
                .tex
                .contains_key(&(0, scale_key(1.0))),
            "next PDF slide Pdf(0) must stay cached while viewing preceding whiteboard"
        );

        // Done::Loaded with out-of-range start (> sizes.len()) must clamp to the last PDF page's
        // deck index rather than landing on a whiteboard or wrong index.
        {
            let mut p = Presentation::new(&ctx, Arc::new(Vec::new()), 99);
            for id in 1..=3 {
                p.store.whiteboards.push(WhiteboardSlide {
                    id,
                    after_pdf_page: 0,
                    grid: false,
                    strokes: Vec::new(),
                });
            }
            p.engine
                .done_sender()
                .send(Done::Loaded {
                    doc: p.doc,
                    result: Ok((vec![vec2(362.83, 272.13); 4], Vec::new())),
                })
                .unwrap();
            p.receive(&ctx);
            assert_eq!(p.page, 7);
            assert_eq!(p.deck_item(p.page), Some(DeckItem::Pdf(3)));
        }
    }

    fn minimal_pdf_bytes(num_pages: usize) -> Vec<u8> {
        // Minimal valid PDF 1.4 with `num_pages` 362x272 Beamer-sized pages.
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &[u8]| -> usize {
            offsets.push(out.len());
            let id = offsets.len() - 1;
            out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
            id
        };
        let pages_id = 1usize;
        // Reserve slot 1 by writing pages after we know kids.
        let mut page_ids = Vec::with_capacity(num_pages);
        // Build objects starting at id 2, then rewrite with exact offsets.
        let mut objs: Vec<Vec<u8>> = vec![Vec::new()]; // index 0 -> id 1 (Pages)
        for _ in 0..num_pages {
            let content = b"q 1 1 1 rg 0 0 362 272 re f Q";
            let content_obj = format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                std::str::from_utf8(content).unwrap()
            )
            .into_bytes();
            objs.push(content_obj);
            let content_id = objs.len();
            let page_obj = format!(
                "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 362 272] /Contents {content_id} 0 R >>"
            )
            .into_bytes();
            objs.push(page_obj);
            page_ids.push(objs.len());
        }
        let kids: String = page_ids
            .iter()
            .map(|id| format!("{id} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        objs[0] = format!("<< /Type /Pages /Count {num_pages} /Kids [{kids}] >>").into_bytes();
        objs.push(format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes());
        let catalog_id = objs.len();
        for body in &objs {
            push_obj(body);
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {catalog_id} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn deck_item_freeze_and_timings_invariant_across_whiteboard_insert_delete() {
        let ctx = egui::Context::default();
        let mut p = test_presentation(&ctx);
        // Freeze audience on slide 3 (DeckItem::Pdf(2)) and record timings on Pdf(0) and Pdf(2).
        p.page = 3;
        p.toggle_freeze();
        assert_eq!(p.frozen_page, Some(DeckItem::Pdf(2)));
        assert_eq!(p.audience_page(), 3);
        p.slide_timings.insert(DeckItem::Pdf(0), 12.0);
        p.slide_timings.insert(DeckItem::Pdf(2), 45.0);

        // Browse back to slide 1 and insert a whiteboard after slide 1.
        // Deck becomes [Pdf(0), Wb(1), Pdf(1), Pdf(2)].
        p.page = 1;
        p.insert_whiteboard_after_current();
        let wb_id = p
            .current_whiteboard_id()
            .expect("on newly inserted whiteboard");
        assert_eq!(p.total(), 4);
        assert_eq!(p.frozen_page, Some(DeckItem::Pdf(2)));
        assert_eq!(
            p.audience_page(),
            4,
            "frozen Pdf(2) must follow its shifted deck position 4"
        );
        assert_eq!(p.slide_elapsed(4), 45.0);
        assert_eq!(p.slide_elapsed(1), 12.0);

        // Remove the whiteboard: frozen Pdf(2) returns to deck 3 and timings remain intact.
        p.remove_whiteboard(wb_id);
        assert_eq!(p.total(), 3);
        assert_eq!(p.frozen_page, Some(DeckItem::Pdf(2)));
        assert_eq!(p.audience_page(), 3);
        assert_eq!(p.slide_elapsed(3), 45.0);

        // Freezing on a whiteboard and then deleting that whiteboard clears `frozen_page`.
        p.page = 1;
        p.insert_whiteboard_after_current();
        let wb2 = p.current_whiteboard_id().unwrap();
        p.frozen_page = None;
        p.toggle_freeze();
        assert_eq!(p.frozen_page, Some(DeckItem::Whiteboard(wb2)));
        p.remove_whiteboard(wb2);
        assert_eq!(p.frozen_page, None);
    }

    #[test]
    fn whiteboard_lands_directly_after_the_current_slide() {
        let ctx = egui::Context::default();
        let mut p = test_presentation(&ctx);
        let wb_at = |p: &Presentation, n: usize| match p.deck_item(n) {
            Some(DeckItem::Whiteboard(id)) => Some(id),
            _ => None,
        };
        p.page = 3;
        p.insert_whiteboard_after_current();
        let a = p.current_whiteboard_id().unwrap();
        // Back on slide 3: the newest board goes before the older one with the same anchor.
        p.page = 3;
        p.insert_whiteboard_after_current();
        let b = p.current_whiteboard_id().unwrap();
        assert_eq!((wb_at(&p, 4), wb_at(&p, 5)), (Some(b), Some(a)));
        // On the first of two boards: the new one lands between them.
        p.page = 4;
        p.insert_whiteboard_after_current();
        let c = p.current_whiteboard_id().unwrap();
        assert_eq!(
            (wb_at(&p, 4), wb_at(&p, 5), wb_at(&p, 6)),
            (Some(b), Some(c), Some(a))
        );
    }

    #[test]
    fn dark_stage_applies_local_ui_style_without_mutating_global_context() {
        let mut h = egui_kittest::Harness::builder()
            .with_size([1180.0, 740.0])
            .with_theme(egui::Theme::Light)
            .with_context_setup(|ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, &crate::theme::LIGHT);
            })
            .build_ui_state(
                |ui, state: &mut (Option<Presentation>, bool, Color32)| {
                    let p = state.0.get_or_insert_with(|| {
                        let mut pr = test_presentation(ui.ctx());
                        pr.store.force_dark = true;
                        pr.view_menu_open = true;
                        pr
                    });
                    p.presenter_ui(ui, &crate::theme::LIGHT);
                    state.1 = ui.visuals().dark_mode;
                    state.2 = ui.visuals().panel_fill;
                },
                (None, false, Color32::TRANSPARENT),
            );
        assert_eq!(h.ctx.theme(), egui::Theme::Light);
        h.run_steps(2);
        let (_, dark_inside_presenter, panel_fill) = *h.state();
        assert!(
            dark_inside_presenter,
            "presenter UI should render with dark visuals when force_dark is set"
        );
        assert_eq!(panel_fill, crate::theme::DARK.app);
        assert_eq!(
            h.ctx.theme(),
            egui::Theme::Light,
            "BUG-088: global egui::Context theme must remain Light when presenter uses Dark stage"
        );
        assert!(
            !h.ctx.global_style().visuals.dark_mode,
            "BUG-088: global Light style visuals must remain untouched"
        );
    }

    #[test]
    fn debounced_atomic_flush_drop_and_visible_save_error_banner() {
        let tmp = crate::testing::tempdir().unwrap();
        let ctx = egui::Context::default();
        let path = tmp.path().join(data::PRESENTER_FILE);

        {
            let mut p = Presentation::with_project(
                &ctx,
                Arc::new(Vec::new()),
                1,
                Some(tmp.path().to_path_buf()),
                None,
            );
            p.sizes = vec![vec2(362.0, 272.0); 2];
            p.store.target_minutes = Some(15);
            p.mark_store_dirty();
            // Within the 400 ms debounce window, debounced flush must NOT hit disk yet.
            p.flush_store_debounced(Some(&ctx));
            assert!(
                !path.exists(),
                "BUG-090: flush_store_debounced should wait for debounce"
            );

            // Simulate elapsed debounce interval -> writes atomically to disk.
            p.store_dirty_since =
                Some(Instant::now() - STORE_FLUSH_DEBOUNCE - Duration::from_millis(20));
            p.flush_store_debounced(Some(&ctx));
            assert!(
                path.exists(),
                "BUG-090: debounced flush should write after debounce"
            );
            assert!(!p.store_dirty);
            assert!(p.store_error.is_none());

            // Dirty change + rehearsal timing flushes immediately on Drop (`BUG-090` + `WF-8`).
            p.store.filmstrip = true;
            p.slide_timings.insert(DeckItem::Pdf(0), 75.0);
            p.mark_store_dirty();
        }
        let reloaded = PresenterStore::load(tmp.path());
        assert!(
            reloaded.filmstrip,
            "Drop must flush dirty store immediately"
        );
        assert_eq!(
            reloaded.last_rehearsal.as_ref().map(|r| r.total_secs),
            Some(75)
        );

        // Malformed presenter.json surfaces a visible error banner and refuses to overwrite.
        let bad_dir = crate::testing::tempdir().unwrap();
        let bad_lemmata = bad_dir.path().join(".lemmata");
        std::fs::create_dir_all(&bad_lemmata).unwrap();
        std::fs::write(bad_lemmata.join("presenter.json"), "{ invalid json").unwrap();
        let mut h = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let p = state.get_or_insert_with(|| {
                    let mut pr = Presentation::with_project(
                        ui.ctx(),
                        Arc::new(Vec::new()),
                        1,
                        Some(bad_dir.path().to_path_buf()),
                        None,
                    );
                    pr.sizes = vec![vec2(362.0, 272.0); 2];
                    pr
                });
                p.presenter_ui(ui, &crate::theme::LIGHT);
            },
            None,
        );
        h.run_steps(2);
        assert!(h.state().as_ref().unwrap().store_error.is_some());
        assert!(
            h.query_by_label("Dismiss save error").is_some(),
            "BUG-090: presenter UI should display error banner when store load/save fails"
        );
    }

    #[test]
    fn bare_c_is_ignored_while_shift_c_clears_and_ctrl_z_restores() {
        let mut h = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let p = state.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.commit_stroke_on_slide(
                        1,
                        StrokePath {
                            color: PenColor::Crimson,
                            width: 0.005,
                            highlighter: false,
                            points: vec![[0.1, 0.1], [0.3, 0.3]],
                        },
                    );
                    pr.commit_stroke_on_slide(
                        1,
                        StrokePath {
                            color: PenColor::Sky,
                            width: 0.005,
                            highlighter: false,
                            points: vec![[0.4, 0.4], [0.6, 0.6]],
                        },
                    );
                    pr
                });
                p.keys(ui.ctx(), true);
                p.presenter_ui(ui, &crate::theme::LIGHT);
            },
            None,
        );
        h.step();
        assert_eq!(h.state().as_ref().unwrap().store.annotations[&1].len(), 2);

        // Bare C must NOT clear annotations (`BUG-091`).
        h.key_press(egui::Key::C);
        h.step();
        assert_eq!(
            h.state().as_ref().unwrap().store.annotations[&1].len(),
            2,
            "unmodified C key must never wipe slide annotations"
        );

        // Shift+C clears annotations and records them in the per-slide undo stack.
        h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::C);
        h.step();
        assert!(
            !h.state().as_ref().unwrap().has_strokes_on_slide(1),
            "Shift+C should clear slide annotations"
        );
        assert!(
            h.state().as_ref().unwrap().can_undo_slide(1),
            "Undo should remain available immediately after clearing"
        );

        // Ctrl+Z / Cmd+Z restores the cleared strokes.
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
        h.step();
        assert_eq!(
            h.state().as_ref().unwrap().store.annotations[&1].len(),
            2,
            "Ctrl+Z must restore cleared annotations"
        );

        // A second Ctrl+Z undoes the last single stroke.
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
        h.step();
        assert_eq!(h.state().as_ref().unwrap().store.annotations[&1].len(), 1);
    }

    #[test]
    fn wf8_new_with_console_swap_viewports_and_reload_pdf_drift() {
        let ctx = egui::Context::default();
        let pdf_3 = Arc::new(minimal_pdf_bytes(3));
        let pdf_2 = Arc::new(minimal_pdf_bytes(2));

        let p_plain = Presentation::new(&ctx, pdf_3.clone(), 1);
        assert!(!p_plain.presenter);

        let mut p = Presentation::new_with_console(&ctx, pdf_3.clone(), 1, true);
        assert!(p.presenter);
        p.sizes = vec![vec2(362.0, 272.0); 3];
        p.initial_loaded = true;
        p.page = 3;
        p.timer.toggle();
        p.store.notes.insert(1, "Edited custom note".into());
        p.tex_notes.insert(1, "Old tex note 1".into());
        p.tex_notes.insert(2, "Old tex note 2".into());
        p.commit_stroke_on_slide(
            1,
            StrokePath {
                color: PenColor::Amber,
                width: 0.006,
                highlighter: false,
                points: vec![[0.2, 0.2], [0.5, 0.5]],
            },
        );
        p.store.whiteboards.push(WhiteboardSlide {
            id: 1,
            after_pdf_page: 1,
            grid: true,
            strokes: Vec::new(),
        });
        p.invalidate_deck_cache();
        // Deck is [Pdf(0), Wb(1), Pdf(1), Pdf(2)]; stand on Pdf(2) at deck index 4.
        p.page = 4;

        // Reloading with a 2-page PDF reports drift asynchronously (engine worker → receive),
        // shows a toast, clamps page, preserves timer/annotations/whiteboards/edited notes, and
        // refreshes unedited `.tex` notes.
        let mut new_tex = HashMap::new();
        new_tex.insert(1, "New tex note 1".into());
        new_tex.insert(2, "Updated tex note 2".into());
        let warning = p.reload_pdf(&ctx, pdf_2.clone(), new_tex);
        assert!(warning.is_none());
        p.engine
            .done_sender()
            .send(Done::Loaded {
                doc: p.doc,
                result: Ok((vec![vec2(362.0, 272.0); 2], Vec::new())),
            })
            .unwrap();
        p.receive(&ctx);
        assert!(
            p.status_toast.is_some(),
            "drift toast should appear in presenter console"
        );
        assert_eq!(p.sizes.len(), 2);
        assert_eq!(p.total(), 3, "2 PDF pages + 1 preserved whiteboard");
        assert_eq!(p.page, 3, "page should clamp to new deck total");
        assert!(p.timer.running, "timer must stay running across reload_pdf");
        assert_eq!(
            p.store.annotations[&1].len(),
            1,
            "annotations must survive reload_pdf"
        );
        assert_eq!(
            p.store.whiteboards.len(),
            1,
            "whiteboards must survive reload_pdf"
        );
        assert_eq!(p.effective_note(1), Some("Edited custom note"));
        assert_eq!(p.effective_note(3), Some("Updated tex note 2"));

        // Reloading with identical page count reports no drift.
        p.status_toast = None;
        let no_drift = p.reload_pdf(&ctx, pdf_2, HashMap::new());
        assert!(no_drift.is_none());
        p.engine
            .done_sender()
            .send(Done::Loaded {
                doc: p.doc,
                result: Ok((vec![vec2(362.0, 272.0); 2], Vec::new())),
            })
            .unwrap();
        p.receive(&ctx);
        assert!(p.status_toast.is_none());

        // Swapping viewports via `X` toggles role without setting presenter_fullscreen_dirty, and
        // toggling fullscreen while swapped does NOT overwrite persisted `store.presenter_fullscreen`.
        assert!(!p.swapped_viewports);
        p.presenter_fullscreen_dirty = false;
        p.toggle_presenter_fullscreen();
        assert!(p.store.presenter_fullscreen);
        p.presenter_fullscreen_dirty = false;

        let mut h = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let pr = state.get_or_insert_with(|| {
                    let mut x = test_presentation(ui.ctx());
                    x.presenter = true;
                    x.store.presenter_fullscreen = true;
                    x.presenter_fullscreen = true;
                    x
                });
                pr.keys(ui.ctx(), true);
                pr.presenter_ui(ui, &crate::theme::LIGHT);
            },
            None,
        );
        h.step();
        h.key_press(egui::Key::X);
        h.step();
        {
            let pr = h.state().as_ref().unwrap();
            assert!(
                pr.swapped_viewports,
                "X key should toggle swapped_viewports"
            );
            assert!(
                !pr.presenter_fullscreen_dirty,
                "swapping viewports must not toggle OS fullscreen"
            );
        }
        // Toggling fullscreen while swapped must not overwrite unswapped `store.presenter_fullscreen`.
        h.state_mut()
            .as_mut()
            .unwrap()
            .toggle_presenter_fullscreen();
        assert!(h.state().as_ref().unwrap().store.presenter_fullscreen);

        // Rehearsal summary reflects slide timings and target duration.
        {
            let pr = h.state_mut().as_mut().unwrap();
            pr.store.target_minutes = Some(3);
            pr.slide_timings.insert(DeckItem::Pdf(0), 20.0);
            pr.slide_timings.insert(DeckItem::Pdf(1), 130.0);
            pr.slide_timings.insert(DeckItem::Pdf(2), 30.0);
            let summary = pr.rehearsal_summary();
            assert_eq!(summary.total_secs, 180);
            assert_eq!(summary.target_minutes, Some(3));
            assert_eq!(summary.top_over_budget(3), vec![(2, 130, 60)]);
            pr.flush_store();
            assert_eq!(pr.store.last_rehearsal, Some(summary));
        }
    }

    #[test]
    fn total_matches_build_deck_before_load_and_deck_cache_avoids_loop_rebuilds() {
        let ctx = egui::Context::default();
        let mut p = Presentation::new(&ctx, Arc::new(Vec::new()), 1);
        // Whiteboards with after_pdf_page >= 1 are omitted by build_deck(0); total() must agree (`BUG-170`).
        p.store.whiteboards.push(WhiteboardSlide {
            id: 1,
            after_pdf_page: 2,
            grid: false,
            strokes: Vec::new(),
        });
        assert_eq!(p.store.build_deck(0).len(), 0);
        assert_eq!(p.total(), 0);

        p.store.whiteboards.push(WhiteboardSlide {
            id: 2,
            after_pdf_page: 0,
            grid: false,
            strokes: Vec::new(),
        });
        assert_eq!(p.store.build_deck(0).len(), 1);
        assert_eq!(p.total(), 1);

        // Rendering Overview and Filmstrip across 60 slides must reuse cached Vec<DeckItem> (`BUG-174`).
        let mut h = crate::testing::cpu_harness_state(
            [1200.0, 760.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let pr = state.get_or_insert_with(|| {
                    let mut x = Presentation::new(ui.ctx(), Arc::new(Vec::new()), 1);
                    x.sizes = vec![vec2(362.0, 272.0); 60];
                    x.overview = true;
                    x.store.filmstrip = true;
                    x
                });
                pr.presenter_ui(ui, &crate::theme::LIGHT);
            },
            None,
        );
        h.run_steps(4);
        assert_eq!(
            h.state().as_ref().unwrap().deck_cache.borrow().rebuilds,
            1,
            "BUG-174: deck_items must be built once and cached across overview/filmstrip frames"
        );
    }

    #[test]
    fn audience_hud_suppressed_while_pointer_tools_drag_into_bottom_bar() {
        for tool in [
            StageTool::Laser,
            StageTool::Spotlight,
            StageTool::Zoom,
            StageTool::Pen,
            StageTool::Highlighter,
        ] {
            let mut h = crate::testing::cpu_harness_state(
                [1200.0, 740.0],
                crate::theme::DARK,
                move |ui, state: &mut (Option<Presentation>, bool)| {
                    let p = state.0.get_or_insert_with(|| {
                        let mut pr = test_presentation(ui.ctx());
                        pr.tool = tool;
                        pr
                    });
                    stage::audience_ui(p, ui.ctx(), &crate::theme::DARK, &mut state.1);
                },
                (None, true),
            );
            h.run_steps(2);

            // Start pressing on the slide center, then drag into the bottom HUD region.
            let start = pos2(600.0, 370.0);
            let bottom_hud = pos2(600.0, 740.0 - 32.0);
            h.input_mut().events.push(egui::Event::PointerMoved(start));
            h.input_mut().events.push(egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            });
            h.step();

            h.input_mut()
                .events
                .push(egui::Event::PointerMoved(bottom_hud));
            h.step();
            assert!(
                h.query_by_label("Presenter").is_none(),
                "BUG-176: audience HUD must stay suppressed while {tool:?} drags near bottom"
            );
            {
                let p = h.state().0.as_ref().unwrap();
                let active = p.pointer_uv.is_some() || p.active_stroke.is_some();
                assert!(
                    active,
                    "BUG-176: {tool:?} must remain active when dragging over bottom HUD area"
                );
            }
        }
    }

    #[test]
    fn notes_edit_uses_draft_buffer_so_unchanged_cancel_never_shadows_tex_notes() {
        let mut h = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let p = state.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.tex_notes.insert(1, "Original tex note".into());
                    pr
                });
                p.keys(ui.ctx(), true);
                p.presenter_ui(ui, &crate::theme::LIGHT);
            },
            None,
        );
        h.run_steps(2);

        // Enter edit mode via "Edit" button.
        h.get_by_label("Edit").click();
        h.run_steps(2);
        {
            let p = h.state().as_ref().unwrap();
            assert!(p.editing_notes);
            assert_eq!(p.notes_draft, "Original tex note");
            assert!(
                !p.store.notes.contains_key(&1),
                "BUG-177: entering edit mode must not eagerly write into store.notes"
            );
        }

        // Press Esc without making any edits.
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        {
            let p = h.state_mut().as_mut().unwrap();
            assert!(!p.editing_notes);
            assert!(
                !p.store.notes.contains_key(&1),
                "BUG-177: cancelling unchanged must not shadow future .tex notes"
            );
            assert!(!p.store_dirty);
            // Future .tex update flows through cleanly.
            p.tex_notes.insert(1, "Updated from .tex rebuild".into());
            assert_eq!(p.effective_note(1), Some("Updated from .tex rebuild"));
        }

        // Entering edit mode and actually modifying the draft commits to `store.notes`.
        h.get_by_label("Edit").click();
        h.run_steps(2);
        {
            let p = h.state_mut().as_mut().unwrap();
            p.notes_draft.push_str(" (edited)");
            p.notes_draft_dirty = true;
        }
        h.get_by_label("Done").click();
        h.run_steps(2);
        {
            let p = h.state().as_ref().unwrap();
            assert!(!p.editing_notes);
            assert_eq!(
                p.store.notes.get(&1).map(String::as_str),
                Some("Updated from .tex rebuild (edited)")
            );
            assert!(p.store_dirty);
        }
    }

    #[test]
    fn zoom_lens_updates_last_used_and_keeps_six_rendered_sizes_per_page() {
        assert_eq!(MAX_RENDERED_SIZES_PER_PAGE, 6);
        let img_32 = || egui::ColorImage::filled([32, 32], Color32::WHITE);

        let mut h = crate::testing::cpu_harness_state(
            [1200.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let p = state.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.tool = StageTool::Zoom;
                    pr.pointer_uv = Some([0.5, 0.5]);
                    pr.pointer_at = Some(Instant::now());
                    pr.pointer_source = Some("presenter-stage");
                    pr
                });
                p.receive(ui.ctx());
                let slide_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
                p.paint_overlays(ui, slide_rect, 1, true);
            },
            None,
        );
        h.step();

        // Capture the scale requested by paint_zoom_lens on page 0.
        let zoom_key = {
            let p = h.state().as_ref().unwrap();
            *p.asked
                .iter()
                .find(|k| k.0 == 0)
                .expect("paint_zoom_lens should request a high-res scale")
        };

        // Deliver the zoom texture first (oldest timestamp), then 5 other scales (total 6).
        {
            let p = h.state().as_ref().unwrap();
            let tx = p.engine.done_sender();
            tx.send(Done::Rendered {
                doc: p.doc,
                page: 0,
                scale: zoom_key.1 as f32 / 16.0,
                dark: false,
                thumb: false,
                image: img_32(),
            })
            .unwrap();
            for s in [0.5_f32, 0.75, 1.0, 1.25, 1.5] {
                if scale_key(s) == zoom_key.1 {
                    continue;
                }
                tx.send(Done::Rendered {
                    doc: p.doc,
                    page: 0,
                    scale: s,
                    dark: false,
                    thumb: false,
                    image: img_32(),
                })
                .unwrap();
            }
        }
        // Step runs receive() (keeps all 6 across frames due to the upload cap) and paint_overlays()
        // (paint_zoom_lens touches zoom_key's last_used!).
        for _ in 0..3 {
            h.step();
        }
        let zoom_used_after_paint = {
            let p = h.state().as_ref().unwrap();
            assert_eq!(
                p.tex.len(),
                6,
                "BUG-178: all 6 rendered sizes must stay cached"
            );
            p.tex[&zoom_key].1
        };
        let min_other_used = h
            .state()
            .as_ref()
            .unwrap()
            .tex
            .iter()
            .filter(|&(k, _)| *k != zoom_key)
            .map(|(_, (_, u))| *u)
            .min()
            .unwrap();
        assert!(
            zoom_used_after_paint > min_other_used,
            "BUG-178: paint_zoom_lens must bump last_used on cache hit"
        );

        // Delivering a 7th scale evicts the oldest OTHER scale while preserving the active zoom texture.
        {
            let p = h.state().as_ref().unwrap();
            p.engine
                .done_sender()
                .send(Done::Rendered {
                    doc: p.doc,
                    page: 0,
                    scale: 1.75,
                    dark: false,
                    thumb: false,
                    image: img_32(),
                })
                .unwrap();
        }
        h.step();
        let p = h.state().as_ref().unwrap();
        assert_eq!(p.tex.len(), 6);
        assert!(
            p.tex.contains_key(&zoom_key),
            "BUG-178: active zoom lens texture must not be evicted"
        );
    }

    #[test]
    fn wf8_swap_key_ignored_while_presenter_console_closed() {
        let mut h = crate::testing::cpu_harness_state(
            [1180.0, 740.0],
            crate::theme::LIGHT,
            |ui, state: &mut Option<Presentation>| {
                let pr = state.get_or_insert_with(|| test_presentation(ui.ctx()));
                pr.keys(ui.ctx(), false);
            },
            None,
        );
        h.step();
        assert!(!h.state().as_ref().unwrap().presenter);
        assert!(!h.state().as_ref().unwrap().swapped_viewports);

        // Pressing X on the audience viewport while Presenter Console is closed must not arm
        // `swapped_viewports` for a subsequent P press.
        h.key_press(egui::Key::X);
        h.step();
        {
            let pr = h.state().as_ref().unwrap();
            assert!(
                !pr.swapped_viewports,
                "X must not arm swapped_viewports while presenter console is closed"
            );
            assert_eq!(
                pr.status_toast.as_ref().map(|(s, _)| s.as_str()),
                Some("Open Presenter Console (P) to swap screens")
            );
        }

        // Opening Presenter Console with P later must open unswapped.
        h.key_press(egui::Key::P);
        h.step();
        {
            let pr = h.state().as_ref().unwrap();
            assert!(pr.presenter);
            assert!(!pr.swapped_viewports);
        }
    }

    #[test]
    fn wf8_set_tex_notes_clears_deleted_notes_and_syncs_unedited_draft() {
        let ctx = egui::Context::default();
        let mut p = test_presentation(&ctx);
        p.tex_notes.insert(1, "Initial note".into());
        p.tex_notes.insert(2, "Second note".into());
        p.editing_notes = true;
        p.notes_draft_slide = Some(1);
        p.notes_draft = "Initial note".into();
        p.notes_draft_initial = "Initial note".into();
        p.notes_draft_dirty = false;

        // Updating `.tex` notes refreshes an unedited open draft.
        let mut updated = BTreeMap::new();
        updated.insert(1, "Rebuilt note".into());
        p.set_tex_notes(updated);
        assert_eq!(p.effective_note(1), Some("Rebuilt note"));
        assert_eq!(p.effective_note(2), None);
        assert_eq!(p.notes_draft, "Rebuilt note");
        assert_eq!(p.notes_draft_initial, "Rebuilt note");

        // Passing an empty map clears all deleted `\note{...}` entries and empties unedited draft.
        p.set_tex_notes(BTreeMap::new());
        assert!(p.tex_notes.is_empty());
        assert_eq!(p.effective_note(1), None);
        assert_eq!(p.notes_draft, "");
        assert_eq!(p.notes_draft_initial, "");

        // A dirty draft being typed by the user must NOT be clobbered by async `.tex` refresh.
        p.notes_draft = "In-progress user edit".into();
        p.notes_draft_dirty = true;
        let mut rebuilt = BTreeMap::new();
        rebuilt.insert(1, "Background rebuild note".into());
        p.set_tex_notes(rebuilt);
        assert_eq!(
            p.tex_notes.get(&1).map(String::as_str),
            Some("Background rebuild note")
        );
        assert_eq!(p.notes_draft, "In-progress user edit");
    }
}
