//! Presenting a Beamer PDF: full-screen audience stage (`show`) and themed presenter console
//! (`presenter_ui`) in a second egui viewport, sharing live slide state, laser/spotlight pointer,
//! freehand ink annotations, customizable panels, editable speaker notes, and annotated PDF export.

mod deck;
#[allow(unused_imports)]
use deck::*;
mod store;
#[allow(unused_imports)]
use store::*;
mod render;
#[allow(unused_imports)]
use render::*;
mod ink;
#[allow(unused_imports)]
use ink::*;
mod notes;
#[allow(unused_imports)]
use notes::*;
mod timer;
#[allow(unused_imports)]
use timer::*;
mod draw;
#[allow(unused_imports)]
use draw::*;
mod console;
#[allow(unused_imports)]
use console::*;
mod window;
#[allow(unused_imports)]
use window::*;
impl Presentation {
    /// Background work the presenter still has in flight, named for a test's settle timeout.
    #[cfg(test)]
    pub(crate) fn pending_work(&self) -> Vec<&'static str> {
        let mut pending = Vec::new();
        if self.store_dirty || self.store_save_failed {
            pending.push("the presenter settings write");
        }
        if self.store_writer.in_flight() {
            pending.push("the presenter settings writer");
        }
        if self.reload_prev_pdf_pages.is_some() {
            pending.push("the presenter PDF reload");
        }
        if !self.pending_actions.is_empty() {
            pending.push("presenter actions");
        }
        pending
    }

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
            tex_shared: TexBudget::shared(),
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
            store_writer: StoreWriter::new(),
            dirty_for_export: false,
            status_toast: None,
            pending_notice: None,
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
        self.tex_shared.release(self.tex_used_bytes);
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

    pub(super) fn preserve_position_after_reload(&mut self, old_item: Option<DeckItem>) {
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

    /// Clones `store` merged with `.tex` fallback notes for annotated PDF export.
    pub fn export_store(&self) -> PresenterStore {
        let mut out = self.store.clone();
        for (&slide, text) in &self.tex_notes {
            out.notes.entry(slide).or_insert_with(|| text.clone());
        }
        out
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

    /// The message meant for the workspace notice, taken once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.pending_notice.take()
    }

    pub fn mark_exported(&mut self) {
        self.dirty_for_export = false;
    }

    pub fn bytes(&self) -> Arc<Vec<u8>> {
        self.bytes.clone()
    }

    /// The current slide has an image (for tests).
    #[cfg(test)]
    pub fn rendered(&self) -> bool {
        self.current_pdf_page()
            .is_some_and(|p| self.tex.keys().any(|k| k.0 + 1 == p))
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
}

impl HighlighterCache {
    /// Inserts a committed mask and keeps the running byte total exact.
    pub(super) fn insert_committed(&mut self, key: (u64, u32, u32), mask: CachedHighlightMask) {
        let bytes = mask.bytes;
        if let Some(old) = self.committed.insert(key, mask) {
            self.committed_bytes = self.committed_bytes.saturating_sub(old.bytes);
        }
        self.committed_bytes = self.committed_bytes.saturating_add(bytes);
    }

    /// Evicts least-recently-used masks until both the byte and count caps hold.
    ///
    /// The newest entry is always kept, even when it alone exceeds the byte cap: it was just
    /// rasterized for the stroke being painted, and evicting it would make that stroke invisible
    /// while it is re-rasterized on every frame.
    pub(super) fn trim(&mut self) {
        while (self.committed_bytes > MAX_HIGHLIGHTER_BYTES
            || self.committed.len() > MAX_HIGHLIGHTER_CACHE)
            && self.committed.len() > 1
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

    pub(super) fn promote_active(&mut self, stroke: &StrokePath, frame: u64) {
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
use super::view::TexBudget;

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
pub(super) struct DeckCacheKey {
    pdf_pages: usize,
    wb_len: usize,
    wb_hash: u64,
}

#[derive(Default)]
pub(super) struct DeckCache {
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
    /// Process-wide texture accounting shared with every PDF viewer tab (`PDF-09`).
    tex_shared: TexBudget,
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
    /// Background writer for `presenter.json` (`PDF-10`).
    store_writer: StoreWriter,
    /// True if annotations or notes were modified during this presentation since last PDF export.
    pub dirty_for_export: bool,
    /// Transient in-presenter status banner (e.g. "Saved annotated PDF" or slide-count drift).
    pub(crate) status_toast: Option<(String, Instant)>,
    /// A message for the workspace notice, drained by `Workspace::presentation_ui` each frame:
    /// the presenter toast is only painted by the presenter console, so a warning that matters
    /// without it (a slide-count change after a rebuild) has to reach the main window too.
    pending_notice: Option<String>,
    /// Pending actions for Workspace to handle on this frame.
    pending_actions: Vec<PresentAction>,
    /// Previous PDF page count saved when `reload_pdf` awaits async `Done::Loaded`.
    reload_prev_pdf_pages: Option<usize>,
    /// True once initial PDF dimensions have been loaded so subsequent reloads preserve `page`.
    initial_loaded: bool,
    entered: bool,
}

pub(super) const HIGHLIGHTER_ALPHA: u8 = 92;

pub(super) const MAX_HIGHLIGHTER_CACHE: usize = 128;

pub(super) const MAX_ACTIVE_HIGHLIGHTER_SLOTS: usize = 8;

/// Byte budget for cached highlighter masks. A single 2048×2048 mask is 16 MiB, so the old
/// count-only cap could pin ~2 GiB of VRAM.
pub(super) const MAX_HIGHLIGHTER_BYTES: usize = 64 << 20;

pub(super) struct CachedHighlightMask {
    tex: TextureHandle,
    /// Tight normalized UV rect inside `[0, 1] x [0, 1]` on the slide.
    uv_rect: Rect,
    last_used: u64,
    bytes: usize,
}

pub(super) struct ActiveHighlightMask {
    geom_hash: u64,
    uv_rect: Rect,
    tex: TextureHandle,
    last_used: u64,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct HighlighterCache {
    committed: HashMap<(u64, u32, u32), CachedHighlightMask>,
    committed_bytes: usize,
    /// Keyed per rendered slide pixel size `(slide_px_w, slide_px_h)` so simultaneous views in
    /// the same frame (Audience fullscreen, Presenter stage, Filmstrip thumbnail) each update
    /// their own native-resolution GPU texture instead of overwriting a shared handle.
    active: HashMap<(u32, u32), ActiveHighlightMask>,
}

pub(super) fn index_outline(nodes: &[OutlineNode]) -> BTreeMap<usize, String> {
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
mod tests;
