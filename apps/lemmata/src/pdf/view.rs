//! PdfView.svelte: the pages of a PDF in a scrolling column or in spreads, fitted to the pane or
//! at a fixed zoom. Pages render on the engine's thread at the screen's pixel density; a new PDF
//! replaces the old one page by page in place, so the reader keeps their position across builds.
//! Also the text layer (selection, search), links, and the SyncTeX highlight.

#[cfg(test)]
use super::engine::PDF_PAGE_TEXT_CALLS;
use super::engine::{Done, Engine, Glyph, Job, Link, OutlineNode, Target, page_text};
use crate::theme::Palette;
use eframe::egui::{
    self, Color32, CornerRadius, Rect, Sense, Shadow, Stroke, StrokeKind, TextureHandle, Ui, Vec2,
    pos2, vec2,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

#[cfg(test)]
static PDF_PAGE_VISITS: AtomicUsize = AtomicUsize::new(0);

/// "width" and "page" fit the pane; a number is a fixed zoom (1 = 100 %).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Width,
    Page,
    Zoom(f32),
}

impl Fit {
    pub fn to_json(self) -> serde_json::Value {
        match self {
            Fit::Width => "width".into(),
            Fit::Page => "page".into(),
            Fit::Zoom(z) => serde_json::json!(z),
        }
    }
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        match v {
            serde_json::Value::String(s) if s == "width" => Some(Fit::Width),
            serde_json::Value::String(s) if s == "page" => Some(Fit::Page),
            v => v
                .as_f64()
                .map(|z| z as f32)
                .filter(|z| z.is_finite() && *z > 0.0)
                .map(|z| Fit::Zoom(z.clamp(0.25, 4.0))),
        }
    }
}

/// One page per row, or spreads: "spread" leaves page 1 alone (2–3, 4–5 …, like a book),
/// "spread-first" pairs 1–2, 3–4 …
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    Single,
    Spread,
    SpreadFirst,
}

impl Layout {
    pub fn from_setting(s: &str) -> Self {
        match s {
            "spread" => Layout::Spread,
            "spread-first" => Layout::SpreadFirst,
            _ => Layout::Single,
        }
    }
}

/// PDF points are 1/72 in; CSS pixels (egui points) 1/96 in.
const PT: f32 = 96.0 / 72.0;
const GAP: f32 = 14.0;
/// `.pages` padding: 18 top, 24 sides, 40 bottom.
const PAD_TOP: f32 = 18.0;
const PAD_X: f32 = 24.0;
const PAD_BOTTOM: f32 = 40.0;
/// Thumbnail width (PdfThumbnails.svelte).
pub const THUMB_W: f32 = 168.0;
/// How long a SyncTeX highlight stays visible after its page texture is ready.
const HIGHLIGHT_VISIBLE_SECS: f64 = 1.8;
/// Hard lifetime cap for a SyncTeX highlight if the page texture never arrives.
const HIGHLIGHT_MAX_SECS: f64 = 4.0;

#[derive(Clone, Copy, Debug)]
struct HighlightTimer {
    /// When the SyncTeX highlight was requested (`ctx.input(|i| i.time)`).
    requested_at: f64,
    /// Latched when the target page's texture for `self.shown` actually arrives, so slow
    /// rasterization does not consume the visible fade window.
    rendered_at: Option<f64>,
}

enum Anchor {
    /// Exact PDF-point anchor used for zoom (`set_fit`), keeping `(page, local)` at `viewport`.
    Point {
        page: usize,
        local: egui::Pos2,
        viewport: egui::Pos2,
    },
    /// Page + fractional offset captured before reload (`Done::Loaded`), clamped if page count
    /// or dimensions change.
    Reload {
        page: usize,
        frac_x: f32,
        frac_y: f32,
        viewport: egui::Pos2,
    },
}

struct Tex {
    handle: TextureHandle,
    scale: f32,
    dark: bool,
    doc: u64,
}

struct Hit {
    page: usize,
    rects: Vec<Rect>,
}

/// Lowercases `text` character-by-character while duplicating the originating glyph index for
/// case-expanding Unicode letters (e.g. `İ` → `i\u{307}`, `ẞ` → `ß`), so `chars.len() == map.len()`.
/// The page index PageDown/PageUp lands on in Fit::Page: first page of the next/previous row,
/// so a two-page spread doesn't stop on its right half.
fn row_step_target(rects: &[Rect], cur: usize, down: bool) -> usize {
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

/// Lowercases `text` character-by-character while duplicating the originating glyph index for
/// case-expanding Unicode letters (e.g. `İ` → `i\u{307}`, `ẞ` → `ß`), so `chars.len() == map.len()`.
/// Glyph indices are `u32` (`u32::MAX` for an inferred space) to keep the per-page map compact.
fn folded_search_text(text: &str, map: Vec<Option<usize>>) -> (Vec<char>, Vec<u32>) {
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

/// Links the app opens outside: web pages and email addresses.
pub fn is_link_to_open(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:")
}

/// Maximum entries kept in 2D PDF navigation history (`WF-6`).
const NAV_HISTORY_CAP: usize = 50;
/// Minimum 2D scroll distance (px) required before recording a navigation history entry (`WF-6`).
const NAV_DEDUPE_PX: f32 = 4.0;
/// Tooltip shown on disabled SyncTeX context menu items when `.synctex.gz` is absent (`WF-7`).
pub const SYNCTEX_UNAVAILABLE_TOOLTIP: &str = "Build with SyncTeX to jump or comment from PDF";

#[derive(Clone, Copy, Debug)]
struct PdfContextMenu {
    pos: egui::Pos2,
    /// Page (1-based) and PDF-point coordinates under the right-click, if over a page.
    page_point: Option<(usize, f32, f32)>,
}

/// What happened in the view that the pane acts on.
#[derive(Debug)]
pub enum Event {
    /// A double-click or Ctrl/Cmd-click: page (1-based) and point in PDF points from the top-left.
    SourceClick(usize, f32, f32),
    /// Right-click "Add review comment…" on a PDF page (`WF-7`).
    CommentAt {
        page: usize,
        x: f32,
        y: f32,
        quote: String,
    },
    OpenUrl(String),
    /// `Mod+L` while PDF view is focused: focus the toolbar page number input (`WF-6`).
    FocusPageInput,
}

pub struct PdfView {
    engine: Option<Engine>,
    ctx: egui::Context,
    layout_key: Option<(u64, Fit, Layout, Vec2)>,
    #[cfg(test)]
    relayout_calls: usize,
    /// The frame it was last drawn in.
    #[cfg(test)]
    drawn_at: u64,
    /// Top-left corner of the scroll viewport in screen coordinates.
    #[cfg(test)]
    last_scroll_min: egui::Pos2,
    /// The newest document sent to the engine, and the one whose pages are laid out.
    sent: u64,
    shown: u64,
    /// The newest document's bytes.
    bytes: Option<Arc<Vec<u8>>>,
    pub pages: Vec<Vec2>,
    pub outline: Vec<OutlineNode>,
    pub error: Option<String>,
    pub fit: Fit,
    pub layout: Layout,
    pub dark: bool,
    tex: HashMap<usize, Tex>,
    thumbs: HashMap<usize, Tex>,
    /// Set each frame the thumbnail panel asks for a thumbnail, so the cache can be dropped
    /// when the panel closes instead of lingering until the byte budget evicts it.
    thumb_requested: bool,
    thumb_key: Option<(u64, u32)>,
    thumb_rects: Arc<Vec<Rect>>,
    thumb_content: f32,
    /// Render jobs sent and not answered yet: page → (doc, scale, dark, thumb).
    asked: HashSet<(usize, bool)>,
    epoch_scale: f32,
    deco: HashMap<usize, (Vec<Glyph>, Vec<Link>)>,
    search_text: HashMap<usize, (Vec<char>, Vec<u32>)>,
    decorating: HashSet<usize>,
    /// 1-based, for the page box.
    pub current_page: usize,
    pub percent: u32,
    /// The page boxes in content coordinates and their scales (points → egui points).
    rects: Vec<Rect>,
    scales: Vec<f32>,
    content: Vec2,
    client: Vec2,
    scroll_x: f32,
    scroll_y: f32,
    /// 2D scroll history for PDF link/outline/SyncTeX/page jumps (`WF-6`).
    nav_back: Vec<Vec2>,
    nav_forward: Vec<Vec2>,
    /// Document anchor to keep stationary across a `set_fit` change or PDF reload.
    pending_anchor: Option<Anchor>,
    /// Applied on the next frame: an exact offset, or a smooth 2D scroll.
    jump: Option<Jump>,
    /// Active smooth 2D scroll `(start_time, duration, from, to)`.
    smooth_scroll: Option<(f64, f64, Vec2, Vec2)>,
    /// Time of the most recent continuous zoom (`Ctrl+wheel` or pinch), to defer high-res re-renders briefly.
    last_zoom_at: Option<f64>,
    /// A scroll ratio `(rx, ry)` to restore once a PDF is laid out.
    pending_ratio: Option<(f32, f32)>,
    /// A page to keep in view after a layout change, and a SyncTeX box to scroll to once laid out.
    pending_page: Option<usize>,
    pending_box: bool,
    highlight: Option<(usize, Vec<Rect>, HighlightTimer)>,
    query: String,
    hits: Vec<Hit>,
    /// 1-based, 0 when there is none.
    pub match_index: usize,
    searching: bool,
    /// Jump to the first search match as soon as async decoration delivers hits (`BUG-089`).
    pending_search_jump: bool,
    /// Where a text selection started and ended, each as (page, glyph); it can run over pages.
    selection: Option<((usize, usize), (usize, usize))>,
    /// Right-click context menu state over the PDF.
    context_menu: Option<PdfContextMenu>,
    /// Ctrl+C waits for the text layers of selected pages that weren't loaded yet.
    copy_waiting: bool,
    png_wanted: bool,
    /// Whether `.synctex.gz` is available for inverse SyncTeX jump/comment (`WF-7`).
    has_synctex: bool,
    /// Disabled by `Pane` while a modal, sheet, or toolbar menu is open above the PDF (`WF-6`).
    pub allow_shortcuts: bool,
    /// Corner radius for the PDF well background (rounded bottom corners inside a PDF pane card).
    pub corner_radius: CornerRadius,
    /// The egui widget id of the interactive PDF canvas, used to gate keyboard reading controls.
    canvas_id: Option<egui::Id>,
    /// The pages have keyboard focus (Ctrl+F searches the PDF, Ctrl+C copies the selection).
    pub focused: bool,
    pub png: Option<Vec<u8>>,
    id: egui::Id,
}

enum Jump {
    Offset(Vec2),
    /// Smoothly scroll to this 2D content offset.
    Smooth(Vec2),
}

impl PdfView {
    pub fn new(ctx: &egui::Context, id: egui::Id) -> Self {
        Self {
            engine: None,
            ctx: ctx.clone(),
            layout_key: None,
            #[cfg(test)]
            relayout_calls: 0,
            #[cfg(test)]
            drawn_at: 0,
            #[cfg(test)]
            last_scroll_min: egui::Pos2::ZERO,
            sent: 0,
            bytes: None,
            shown: 0,
            pages: Vec::new(),
            outline: Vec::new(),
            error: None,
            fit: Fit::Width,
            layout: Layout::Single,
            dark: false,
            tex: HashMap::new(),
            thumbs: HashMap::new(),
            thumb_requested: false,
            thumb_key: None,
            thumb_rects: Arc::new(Vec::new()),
            thumb_content: 0.0,
            asked: HashSet::new(),
            epoch_scale: 0.0,
            deco: HashMap::new(),
            search_text: HashMap::new(),
            decorating: HashSet::new(),
            current_page: 1,
            percent: 100,
            rects: Vec::new(),
            scales: Vec::new(),
            content: Vec2::ZERO,
            client: Vec2::ZERO,
            scroll_x: 0.0,
            scroll_y: 0.0,
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
            pending_anchor: None,
            jump: None,
            smooth_scroll: None,
            last_zoom_at: None,
            pending_ratio: None,
            pending_page: None,
            pending_box: false,
            highlight: None,
            query: String::new(),
            hits: Vec::new(),
            match_index: 0,
            searching: false,
            pending_search_jump: false,
            selection: None,
            context_menu: None,
            copy_waiting: false,
            png_wanted: false,
            has_synctex: true,
            allow_shortcuts: true,
            corner_radius: CornerRadius::ZERO,
            canvas_id: None,
            focused: false,
            png: None,
            id,
        }
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn set_has_synctex(&mut self, has: bool) {
        self.has_synctex = has;
    }

    pub fn is_searching(&self) -> bool {
        self.searching
    }

    pub(super) fn shown_doc(&self) -> u64 {
        self.shown
    }

    pub(super) fn ctx_frame(&self) -> u64 {
        self.ctx.cumulative_frame_nr()
    }

    pub(super) fn pointer_in_rect(&self, rect: Rect) -> bool {
        self.ctx
            .input(|i| i.pointer.hover_pos().or(i.pointer.latest_pos()))
            .is_some_and(|pos| rect.contains(pos))
    }

    pub(super) fn has_context_menu(&self) -> bool {
        self.context_menu.is_some()
    }

    fn clear_selection(&mut self) {
        self.selection = None;
        self.copy_waiting = false;
    }

    /// The logical 2D scroll origin, accounting for an in-flight jump or smooth scroll.
    fn current_nav_origin(&self) -> Vec2 {
        match self.jump {
            Some(Jump::Offset(o) | Jump::Smooth(o)) => o,
            None => match self.smooth_scroll {
                Some((_, _, _, to)) => to,
                None => vec2(self.scroll_x, self.scroll_y),
            },
        }
    }

    fn push_nav_history(&mut self, from: Vec2, to: Vec2) {
        if !from.x.is_finite() || !from.y.is_finite() || !to.x.is_finite() || !to.y.is_finite() {
            return;
        }
        let target = if self.content.y > 0.0 {
            let max = (self.content - self.client).max(Vec2::ZERO);
            vec2(to.x.clamp(0.0, max.x), to.y.clamp(0.0, max.y))
        } else {
            to.max(Vec2::ZERO)
        };
        if (target - from).length() < NAV_DEDUPE_PX {
            return;
        }
        self.nav_forward.clear();
        if self
            .nav_back
            .last()
            .is_some_and(|&last| (last - from).length() < NAV_DEDUPE_PX)
        {
            return;
        }
        if self.nav_back.len() >= NAV_HISTORY_CAP {
            self.nav_back.remove(0);
        }
        self.nav_back.push(from);
    }

    pub fn can_nav_back(&self) -> bool {
        !self.nav_back.is_empty()
    }

    pub fn can_nav_forward(&self) -> bool {
        !self.nav_forward.is_empty()
    }

    pub fn nav_back(&mut self) -> bool {
        let Some(target) = self.nav_back.pop() else {
            return false;
        };
        let cur = self.current_nav_origin();
        if self.nav_forward.len() >= NAV_HISTORY_CAP {
            self.nav_forward.remove(0);
        }
        self.nav_forward.push(cur);
        self.jump = Some(Jump::Smooth(target));
        true
    }

    pub fn nav_forward(&mut self) -> bool {
        let Some(target) = self.nav_forward.pop() else {
            return false;
        };
        let cur = self.current_nav_origin();
        if self.nav_back.len() >= NAV_HISTORY_CAP {
            self.nav_back.remove(0);
        }
        self.nav_back.push(cur);
        self.jump = Some(Jump::Smooth(target));
        true
    }

    fn engine(&mut self) -> &mut Engine {
        self.engine
            .get_or_insert_with(|| Engine::new(self.ctx.clone()))
    }

    /// Shows a new PDF; the old one stays up until the new pages are drawn.
    pub fn load(&mut self, bytes: Vec<u8>) {
        self.sent = self.engine().next_doc();
        let bytes = Arc::new(bytes);
        self.bytes = Some(bytes.clone());
        self.engine
            .as_ref()
            .expect("a PDF is loaded")
            .send(Job::Load {
                doc: self.sent,
                bytes,
            });
    }

    /// Drops cached page/thumbnail textures and text layers so a reloaded PDF (such as an
    /// already-open `diff.pdf` tab) never displays stale pages (`OV-3`).
    #[allow(dead_code)]
    pub fn clear_textures(&mut self) {
        self.tex.clear();
        self.thumbs.clear();
        self.asked.clear();
        self.deco.clear();
        self.search_text.clear();
        self.decorating.clear();
        self.selection = None;
        self.copy_waiting = false;
    }

    /// The PDF on show, for presenting: None until it has loaded.
    pub fn shown_bytes(&self) -> Option<Arc<Vec<u8>>> {
        (self.shown == self.sent && !self.pages.is_empty())
            .then(|| self.bytes.clone())
            .flatten()
    }

    fn texture_bytes(textures: &HashMap<usize, Tex>) -> usize {
        textures
            .values()
            .map(|t| t.handle.size().iter().product::<usize>() * 4)
            .sum()
    }

    fn bound_texture_map(&mut self, full: bool, budget: usize) {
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
            textures.remove(&page);
            self.asked.remove(&(page, !full));
        }
    }

    fn bound_textures(&mut self) {
        const PAGE_BUDGET: usize = 256 * 1024 * 1024;
        const THUMB_BUDGET: usize = 64 * 1024 * 1024;
        self.bound_texture_map(true, PAGE_BUDGET);
        self.bound_texture_map(false, THUMB_BUDGET);
    }

    /// Takes what the engine finished.
    fn receive(&mut self, ctx: &egui::Context) {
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
                                self.tex.clear();
                                self.thumbs.clear();
                            } else {
                                self.tex.retain(|&n, _| n < self.pages.len());
                                self.thumbs.retain(|&n, _| n < self.pages.len());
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
                    if thumb {
                        self.thumbs.insert(page, t);
                    } else {
                        self.tex.insert(page, t);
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

    fn two_up(&self) -> bool {
        self.layout != Layout::Single && self.pages.len() > 1
    }

    fn scale_for(&self, size: Vec2) -> f32 {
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
    fn relayout(&mut self) {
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

    fn vertical_page_range(&self, area: Rect) -> std::ops::Range<usize> {
        let columns = if self.two_up() { 2 } else { 1 };
        let next = self.rects.partition_point(|r| r.top() < area.min.y);
        let first = next.saturating_sub(columns);
        let last = self.rects.partition_point(|r| r.top() < area.max.y);
        first..last
    }

    fn page_after(&self, y: f32) -> Option<usize> {
        let columns = if self.two_up() { 2 } else { 1 };
        let next = self.rects.partition_point(|r| r.top() <= y);
        let first = next.saturating_sub(columns);
        (first..next)
            .find(|&i| self.rects[i].bottom() > y)
            .or((next < self.rects.len()).then_some(next))
    }

    /// Finds the document page and PDF-point coordinates under `viewport` at scroll `offset`.
    fn anchor_at(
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

    /// Changes the zoom, keeping the same part of the document in view.
    pub fn set_fit(&mut self, fit: Fit) {
        self.smooth_scroll = None;
        self.last_zoom_at = None;
        if self.client.x > 0.0
            && self.client.y > 0.0
            && let Some((page, local, viewport)) = self.anchor_at(
                (self.client * 0.5).to_pos2(),
                vec2(self.scroll_x, self.scroll_y),
            )
        {
            self.pending_anchor = Some(Anchor::Point {
                page,
                local,
                viewport,
            });
            self.pending_ratio = None;
        } else {
            let ratio = (
                self.scroll_x / self.content.x.max(1.0),
                self.scroll_y / self.content.y.max(1.0),
            );
            self.pending_ratio = Some(ratio);
            self.pending_anchor = None;
        }
        self.fit = match fit {
            Fit::Zoom(z) if z.is_finite() => Fit::Zoom(z.clamp(0.25, 4.0)),
            Fit::Zoom(_) => self.fit,
            f => f,
        };
    }

    pub fn zoom_by(&mut self, factor: f32) {
        let now = match self.fit {
            Fit::Zoom(f) => f,
            _ => self
                .scales
                .get(self.current_page.saturating_sub(1))
                .map(|&s| s / PT)
                .unwrap_or(self.percent as f32 / 100.0),
        };
        self.set_fit(Fit::Zoom((now * factor * 20.0).round() / 20.0));
    }

    /// Changes single page / spreads, keeping the current page in view.
    pub fn set_layout(&mut self, layout: Layout) {
        if layout != self.layout {
            self.layout = layout;
            let n = self.current_page;
            self.pending_page = Some(n);
        }
    }

    pub fn goto_page(&mut self, n: usize) {
        if let Some(r) = self.rects.get(n.clamp(1, self.pages.len().max(1)) - 1) {
            let from = self.current_nav_origin();
            let target = vec2(from.x, (r.top() - 12.0).max(0.0));
            self.push_nav_history(from, target);
            self.jump = Some(Jump::Smooth(target));
        }
    }

    pub fn goto_target(&mut self, t: &Target) -> Option<String> {
        match t {
            Target::Page { index, top } => {
                let (Some(r), Some(s)) = (self.rects.get(*index), self.scales.get(*index)) else {
                    return None;
                };
                let from = self.current_nav_origin();
                let target = vec2(from.x, (r.top() + top.unwrap_or(0.0) * s - 16.0).max(0.0));
                self.push_nav_history(from, target);
                self.jump = Some(Jump::Smooth(target));
                None
            }
            Target::Url(u) => Some(u.clone()),
        }
    }

    /// `{ fit, scroll }` for the session.
    pub fn position(&self) -> serde_json::Value {
        serde_json::json!({ "fit": self.fit.to_json(), "scroll": self.scroll_y / self.content.y.max(1.0) })
    }

    pub fn set_position(&mut self, v: &serde_json::Value) {
        if let Some(f) = v.get("fit").and_then(Fit::from_json) {
            self.fit = match f {
                Fit::Zoom(z) if z.is_finite() => Fit::Zoom(z.clamp(0.25, 4.0)),
                Fit::Zoom(_) => self.fit,
                other => other,
            };
        }
        if let Some(s) = v.get("scroll").and_then(|s| s.as_f64()) {
            let s = s as f32;
            if s.is_finite() {
                self.pending_ratio = Some((0.0, s.clamp(0.0, 1.0)));
            }
        }
    }

    /// Computes a 2D smooth scroll target for `rects` on `page` (top rect positioned a third down;
    /// horizontal scroll centered only when the span lies outside the visible horizontal margin,
    /// guaranteeing zero horizontal drift under `Fit::Width`).
    fn sync_scroll_target(&self, page: usize, rects: &[Rect]) -> Option<Vec2> {
        let (pr, &s) = (self.rects.get(page)?, self.scales.get(page)?);
        let first = rects.first()?;
        let target_y = pr.top() + first.top() * s - 3.0 - self.client.y / 3.0;
        let max_x = (self.content.x - self.client.x).max(0.0);
        let target_x = if max_x <= 0.5 {
            0.0
        } else {
            let span_min_x = rects.iter().map(|r| r.left()).fold(f32::INFINITY, f32::min);
            let span_max_x = rects
                .iter()
                .map(|r| r.right())
                .fold(f32::NEG_INFINITY, f32::max);
            let hl_left = pr.left() + span_min_x * s;
            let hl_right = pr.left() + span_max_x * s;
            let margin = (self.client.x * 0.1).min(40.0);
            let vis_left = self.scroll_x + margin;
            let vis_right = self.scroll_x + self.client.x - margin;
            if hl_left < vis_left || hl_right > vis_right {
                ((hl_left + hl_right) * 0.5 - self.client.x * 0.5).clamp(0.0, max_x)
            } else {
                self.scroll_x
            }
        };
        Some(vec2(target_x, target_y))
    }

    /// The SyncTeX boxes for a line on `page` (1-based): merges same-baseline fragments
    /// (`|v1 - v2| < 2.0` pt), highlights every matched line box, and scrolls to the top box.
    pub fn show_boxes(&mut self, ctx: &egui::Context, page: usize, boxes: &[(f32, f32, f32, f32)]) {
        if boxes.is_empty() {
            return;
        }
        let page_idx = page.saturating_sub(1);
        let mut merged: Vec<(f32, Rect)> = Vec::new();
        for &(h, v, width, height) in boxes {
            let hh = height.max(10.0);
            let r = Rect::from_min_size(pos2(h, v - hh), vec2(width.max(40.0), hh));
            if let Some((_, existing)) = merged.iter_mut().find(|(bv, _)| (*bv - v).abs() < 2.0) {
                *existing = existing.union(r);
            } else {
                merged.push((v, r));
            }
        }
        merged.sort_by(|a, b| {
            a.1.min
                .y
                .total_cmp(&b.1.min.y)
                .then_with(|| a.1.min.x.total_cmp(&b.1.min.x))
        });
        let rects: Vec<Rect> = merged.into_iter().map(|(_, r)| r).collect();
        let now = ctx.input(|i| i.time);
        let rendered_at = (self.shown > 0
            && self.tex.get(&page_idx).is_some_and(|t| t.doc == self.shown))
        .then_some(now);
        let target = self.sync_scroll_target(page_idx, &rects);
        self.highlight = Some((
            page_idx,
            rects,
            HighlightTimer {
                requested_at: now,
                rendered_at,
            },
        ));
        if let Some(target) = target {
            let from = self.current_nav_origin();
            self.push_nav_history(from, target);
            self.jump = Some(Jump::Smooth(target));
            self.pending_box = false;
        } else {
            self.pending_box =
                self.pages.is_empty() || (self.rects.is_empty() && page_idx < self.pages.len());
        }
    }

    /// The SyncTeX box for a line: shows it, scrolled a third down, fading out.
    #[cfg(test)]
    pub fn show_box(
        &mut self,
        ctx: &egui::Context,
        page: usize,
        h: f32,
        v: f32,
        width: f32,
        height: f32,
    ) {
        self.show_boxes(ctx, page, &[(h, v, width, height)]);
    }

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

    fn find(&mut self, _query: &str, jump: bool) {
        self.hits.clear();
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

    fn find_page(&mut self, n: usize) {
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

    fn find_page_hits(&mut self, n: usize) {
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

    /// The first SyncTeX box on screen: page index and rect in points.
    #[cfg(test)]
    pub fn highlighted(&self) -> Option<(usize, Rect)> {
        self.highlight
            .as_ref()
            .and_then(|(p, rs, _)| rs.first().map(|&r| (*p, r)))
    }

    /// All SyncTeX boxes on screen: page index and rects in points.
    #[cfg(test)]
    pub fn highlighted_rects(&self) -> Option<(usize, &[Rect])> {
        self.highlight
            .as_ref()
            .map(|(p, rs, _)| (*p, rs.as_slice()))
    }

    pub fn match_count(&self) -> usize {
        self.hits.len()
    }

    #[cfg(test)]
    pub(super) fn seed_loaded_for_test(&mut self, pages: usize) {
        self.engine = Some(Engine::new(self.ctx.clone()));
        self.pages = vec![vec2(600.0, 800.0); pages];
        self.shown = 1;
        self.sent = 1;
    }

    #[cfg(test)]
    pub(super) fn deliver_test_decoration(&mut self, page: usize, text: &str) {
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

    fn step_to(&mut self, index: usize) {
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

    // ---- Drawing --------------------------------------------------------

    /// Asks for the renders a page needs at this scale, reusing a matching texture when present.
    fn want(&mut self, page: usize, scale: f32, thumb: bool, epoch: u64) {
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
        engine.send(Job::Render {
            doc: shown,
            page,
            scale,
            dark,
            epoch: (!thumb).then(|| (engine.epoch.clone(), epoch)),
            thumb,
        });
    }

    pub(super) fn thumbnail_geometry(&mut self, width: f32) -> (Arc<Vec<Rect>>, f32) {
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

    pub fn show(&mut self, ui: &mut Ui, p: &Palette) -> Option<Event> {
        let ctx = ui.ctx().clone();
        #[cfg(test)]
        {
            self.drawn_at = ctx.cumulative_frame_nr();
        }
        self.receive(&ctx);
        // The thumbnail panel asks for its pages during the same frame, after this; if nothing
        // asked since the last frame the panel is closed, so free its textures.
        if !std::mem::take(&mut self.thumb_requested) {
            self.thumbs.clear();
            self.asked.retain(|(_, thumb)| !*thumb);
        }
        let mut area = ui.max_rect();
        ui.painter()
            .rect_filled(area, self.corner_radius, p.pdf_ground);
        if let Some(error) = self.error.clone() {
            let banner = Rect::from_min_size(area.min, vec2(area.width(), 32.0));
            ui.painter().rect_filled(banner, 0, p.error_soft);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(banner.shrink(6.0)));
            child.label(egui::RichText::new(error).color(p.error));
            area.min.y += 32.0;
        }
        if self.pages.is_empty() {
            return None;
        }
        let client = area.size();
        if client != self.client {
            // Whatever the step: a slow drag of the splitter is many small ones.
            if matches!(self.fit, Fit::Width | Fit::Page) && self.client.x > 0.0 {
                self.pending_ratio.get_or_insert((
                    self.scroll_x / self.content.x.max(1.0),
                    self.scroll_y / self.content.y.max(1.0),
                ));
                // A resize under a fitting layout is a continuous zoom: defer re-renders until
                // the drag settles instead of bumping the epoch on every frame.
                self.last_zoom_at = Some(ui.input(|i| i.time));
            }
            self.client = client;
        }
        self.relayout();
        let mut keyboard_event = None;
        let canvas_has_focus = self
            .canvas_id
            .is_some_and(|cid| ctx.memory(|m| m.has_focus(cid)));
        if self.allow_shortcuts
            && canvas_has_focus
            && self.context_menu.is_none()
            && !self.pages.is_empty()
        {
            self.handle_keyboard_nav(&ctx, &mut keyboard_event);
            self.relayout();
        }
        if let Some(n) = self.pending_page.take()
            && let Some(r) = self.rects.get(n.saturating_sub(1))
        {
            self.smooth_scroll = None;
            self.jump = Some(Jump::Offset(vec2(0.0, (r.top() - 12.0).max(0.0))));
        }
        if let Some((rx, ry)) = self.pending_ratio.take() {
            self.smooth_scroll = None;
            self.jump = Some(Jump::Offset(vec2(rx * self.content.x, ry * self.content.y)));
        }
        if let Some(anchor) = self.pending_anchor.take() {
            match anchor {
                Anchor::Point {
                    page,
                    local,
                    viewport,
                } => {
                    if let (Some(rect), Some(scale)) = (self.rects.get(page), self.scales.get(page))
                    {
                        self.smooth_scroll = None;
                        self.jump =
                            Some(Jump::Offset(rect.min + local.to_vec2() * *scale - viewport));
                    }
                }
                Anchor::Reload {
                    page,
                    frac_x,
                    frac_y,
                    viewport,
                } => {
                    if !self.rects.is_empty() {
                        let page = page.min(self.rects.len() - 1);
                        let rect = self.rects[page];
                        let scale = self.scales[page];
                        let size = self.pages[page];
                        let local = vec2(frac_x * size.x, frac_y * size.y);
                        self.smooth_scroll = None;
                        self.jump = Some(Jump::Offset(rect.min + local * scale - viewport));
                    }
                }
            }
        }
        if std::mem::take(&mut self.pending_box)
            && let Some((page, rects, _)) = &self.highlight
            && let Some(target) = self.sync_scroll_target(*page, rects)
        {
            self.jump = Some(Jump::Smooth(target));
        }

        // Ctrl+wheel and pinch zoom applied on the SAME frame before ScrollArea lays out or
        // paints, so layout scale and scroll offset never disagree by a frame.
        let now_time = ui.input(|i| i.time);
        let scroll_min = area.min;
        #[cfg(test)]
        {
            self.last_scroll_min = scroll_min;
        }
        let mut zoomed = false;
        if ui.is_enabled() && ui.ctx().dragged_id().is_none() && ui.rect_contains_pointer(area) {
            let z = ui.input(|i| i.zoom_delta());
            if z.is_finite() && z > 0.0 && (z - 1.0).abs() > 1e-6 {
                let cur_idx = self
                    .current_page
                    .saturating_sub(1)
                    .min(self.scales.len() - 1);
                // Unrounded, so Fit::Width/Page don't jump and slow pinches accumulate cleanly.
                let now = match self.fit {
                    Fit::Zoom(f) => f,
                    _ => self.scales[cur_idx] / PT,
                };
                let next = (now * z).clamp(0.25, 4.0);
                if (next - now).abs() > 1e-6 || !matches!(self.fit, Fit::Zoom(_)) {
                    let at = ui.input(|i| i.pointer.hover_pos()).unwrap_or(area.center());
                    let viewport = (at - scroll_min).to_pos2();
                    let base_offset = match self.jump {
                        Some(Jump::Offset(o)) => o,
                        _ => vec2(self.scroll_x, self.scroll_y),
                    };
                    if let Some((page, local, viewport)) = self.anchor_at(viewport, base_offset) {
                        self.fit = Fit::Zoom(next);
                        self.relayout();
                        let target =
                            self.rects[page].min + local.to_vec2() * self.scales[page] - viewport;
                        self.jump = Some(Jump::Offset(target));
                        self.smooth_scroll = None;
                        self.last_zoom_at = Some(now_time);
                        zoomed = true;
                    }
                }
            }
        }

        // While actively zooming continuously (Ctrl+wheel smoothing or pinch), GPU-scale existing
        // page textures at full frame rate and wait briefly before firing full hayro re-renders.
        let zoom_settling = self
            .last_zoom_at
            .is_some_and(|t| now_time >= t && now_time - t < 0.08);
        if !zoom_settling {
            self.last_zoom_at = None;
        }

        // A new zoom or pane size makes earlier render jobs moot.
        let ppp = ctx.pixels_per_point();
        let first = self.scales[0] * ppp;
        if !zoom_settling && (first - self.epoch_scale).abs() > 1e-4 {
            self.epoch_scale = first;
            self.engine().epoch.fetch_add(1, Ordering::Relaxed);
            self.asked.retain(|(_, thumb)| *thumb);
        }
        let mut epoch = self.engine().epoch.load(Ordering::Relaxed);
        let mut deco_epoch = self.engine().deco_epoch.load(Ordering::Relaxed);

        let mut exact: Option<Vec2> = None;
        let mut smooth_pos: Option<Vec2> = None;
        match self.jump.take() {
            Some(Jump::Offset(o)) => {
                self.smooth_scroll = None;
                exact = Some(o.max(Vec2::ZERO));
            }
            Some(Jump::Smooth(target)) => {
                let max = (self.content - self.client).max(Vec2::ZERO);
                let to = vec2(target.x.clamp(0.0, max.x), target.y.clamp(0.0, max.y));
                let from = vec2(self.scroll_x, self.scroll_y);
                if crate::theme::reduced_motion() || (to - from).length() < 1.0 {
                    self.smooth_scroll = None;
                    exact = Some(to);
                } else {
                    self.smooth_scroll = Some((now_time, 0.3, from, to));
                }
            }
            None => {}
        }
        if exact.is_none()
            && let Some((t0, dur, from, to)) = self.smooth_scroll
        {
            let user_scrolled = ui.input(|i| i.smooth_scroll_delta() != Vec2::ZERO)
                || ui.ctx().dragged_id().is_some();
            if user_scrolled {
                self.smooth_scroll = None;
            } else {
                let t = if dur > 0.0 {
                    ((now_time - t0) / dur).clamp(0.0, 1.0) as f32
                } else {
                    1.0
                };
                let eased = egui::emath::ease_in_ease_out(t);
                let pos = vec2(
                    egui::lerp(from.x..=to.x, eased),
                    egui::lerp(from.y..=to.y, eased),
                );
                smooth_pos = Some(pos);
                if t >= 1.0 {
                    self.smooth_scroll = None;
                } else {
                    ctx.request_repaint();
                }
            }
        }

        let mut scroll = egui::ScrollArea::both()
            .id_salt(self.id)
            .auto_shrink([false, false])
            .animated(false);
        if let Some(o) = exact {
            scroll = scroll.scroll_offset(o);
        } else if let Some(pos) = smooth_pos {
            scroll = scroll.scroll_offset(pos);
        }
        if zoomed {
            scroll = scroll.scroll_source(egui::scroll_area::ScrollSource {
                mouse_wheel: false,
                ..Default::default()
            });
        }
        let suppress_physics = exact.is_some() || smooth_pos.is_some();
        let saved_kinetic = ui.spacing().scroll.kinetic;
        if suppress_physics {
            // Avoid stale-bounds rubber-band springs and residual kinetic velocity fighting an
            // explicit zoom/jump offset in ScrollArea::begin.
            ui.spacing_mut().scroll.kinetic.rubber_band = false;
            ui.spacing_mut().scroll.kinetic.decay_time = 0.0;
        }
        let mut event = keyboard_event;
        let mut viewport_origin = area.min;
        let mut body_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(area)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let out = scroll.show_viewport(&mut body_ui, |ui, viewport| {
            let origin = ui.max_rect().min;
            viewport_origin = origin;
            let (resp_rect, resp) = ui.allocate_exact_size(self.content, Sense::click_and_drag());
            let _ = resp_rect;
            let near = viewport.expand2(vec2(0.0, viewport.height() * 0.5));
            let keep = viewport.expand2(vec2(0.0, viewport.height() * 2.0));
            // The pages on screen are asked for first, then the ones half a screen away, and
            // their text layers last: the engine works through its queue in order.
            let (mut on_screen, mut around) = (Vec::new(), Vec::new());
            let selected = self.selected_span().map(|(a, b)| a.0..=b.0);
            self.tex
                .retain(|i, _| self.rects.get(*i).is_some_and(|r| keep.intersects(*r)));
            if self.query.is_empty() {
                self.deco.retain(|i, _| {
                    selected.as_ref().is_some_and(|s| s.contains(i))
                        || self.rects.get(*i).is_some_and(|r| keep.intersects(*r))
                });
            }
            let range = self.vertical_page_range(keep);
            // A far jump or a fast drag of the scrollbar: renders still asked for pages that are
            // now far away are moot, and must not queue ahead of the page landed on.
            if self
                .asked
                .iter()
                .any(|&(page, thumb)| !thumb && !range.contains(&page))
            {
                epoch = self.engine().epoch.fetch_add(1, Ordering::Relaxed) + 1;
                self.asked.retain(|(_, thumb)| *thumb);
            }
            // BUG-175: cancel stale off-screen non-search decorate jobs during fast scrolling.
            if self.query.is_empty()
                && !self.copy_waiting
                && self.decorating.iter().any(|&page| !range.contains(&page))
            {
                deco_epoch = self.engine().deco_epoch.fetch_add(1, Ordering::Relaxed) + 1;
                self.decorating.clear();
            }
            for i in range {
                #[cfg(test)]
                PDF_PAGE_VISITS.fetch_add(1, Ordering::Relaxed);
                let r = self.rects[i];
                if viewport.intersects(r) {
                    on_screen.push(i);
                } else if near.intersects(r) {
                    around.push(i);
                }
            }
            for &i in on_screen.iter().chain(&around) {
                if !zoom_settling || !self.tex.contains_key(&i) {
                    self.want(i, self.scales[i] * ppp, false, epoch);
                }
            }
            for &i in on_screen.iter().chain(&around) {
                if !self.deco.contains_key(&i) && self.decorating.insert(i) {
                    let engine = self.engine.as_ref().expect("a PDF is loaded");
                    let job_epoch = self
                        .query
                        .is_empty()
                        .then(|| (engine.deco_epoch.clone(), deco_epoch));
                    engine.send(Job::Decorate {
                        doc: self.shown,
                        page: i,
                        epoch: job_epoch,
                    });
                }
            }
            let painter = ui.painter();
            for i in self.vertical_page_range(near) {
                let r = self.rects[i];
                if !near.intersects(r) {
                    continue;
                }
                let sr = r.translate(origin.to_vec2());
                if !ui.is_rect_visible(sr) {
                    continue;
                }
                // box-shadow: 0 1px 3px rgba(0,0,0,.18), 0 6px 18px -6px rgba(0,0,0,.25)
                painter.add(
                    Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(40),
                    }
                    .as_shape(sr, 0),
                );
                painter.add(
                    Shadow {
                        offset: [0, 1],
                        blur: 3,
                        spread: 0,
                        color: Color32::from_black_alpha(46),
                    }
                    .as_shape(sr, 0),
                );
                painter.rect_filled(sr, 0, Color32::WHITE);
                if let Some(t) = self.tex.get(&i) {
                    painter.image(
                        t.handle.id(),
                        sr,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            }
            self.overlays(ui, p, origin, &resp, &mut event);
            resp
        });
        if suppress_physics {
            ui.spacing_mut().scroll.kinetic = saved_kinetic;
        }
        let offset = out.state.clamped_offset();
        if let Some(pos) = smooth_pos
            && ((offset.x - pos.x).abs() > 1.0 || (offset.y - pos.y).abs() > 1.0)
        {
            self.smooth_scroll = None;
        }
        self.scroll_x = offset.x;
        self.scroll_y = offset.y;
        // The page in the middle of the pane.
        let mid = self.scroll_y + self.client.y / 2.0;
        if let Some(i) = self.page_after(mid) {
            self.current_page = i + 1;
            if let Some(&scale) = self.scales.get(i) {
                self.percent = (scale / PT * 100.0).round() as u32;
            }
        }
        let resp = out.inner;
        self.canvas_id = Some(resp.id);
        self.focused = resp.has_focus();
        if resp.has_focus()
            && self.selection.is_some()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.clear_selection();
            self.context_menu = None;
        }
        if resp.secondary_clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            resp.request_focus();
            let c = pos - viewport_origin.to_vec2();
            let page_point = self.rects.iter().position(|r| r.contains(c)).map(|i| {
                let pt = (c - self.rects[i].min) / self.scales[i];
                (i + 1, pt.x, pt.y)
            });
            self.context_menu = Some(PdfContextMenu { pos, page_point });
        }
        if let Some(menu) = self.context_menu {
            self.show_context_menu(&ctx, p, menu, &mut event);
        }
        if resp.has_focus()
            && !self.pages.is_empty()
            && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A))
        {
            self.select_all();
        }
        if resp.has_focus()
            && self.selection.is_some()
            && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
        {
            self.copy_waiting = true;
        }
        if self.copy_waiting {
            if self.selection.is_none() {
                self.copy_waiting = false;
            } else if !self.ask_selected_layers() {
                self.copy_waiting = false;
                ctx.copy_text(self.selected_text());
            }
        }
        if self.highlight.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        } else if self.last_zoom_at.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(85));
        }
        event
    }

    /// Links, the selection, search hits and the SyncTeX box over the pages, and the clicks on them.
    fn overlays(
        &mut self,
        ui: &Ui,
        p: &Palette,
        origin: egui::Pos2,
        resp: &egui::Response,
        event: &mut Option<Event>,
    ) {
        let painter = ui.painter();
        let accent = p.accent;
        let screen = |page: usize, r: Rect, rects: &[Rect], scales: &[f32]| {
            let s = scales[page];
            Rect::from_min_size(
                rects[page].min + origin.to_vec2() + r.min.to_vec2() * s,
                r.size() * s,
            )
        };
        // Which page and point the pointer is over.
        let at = |pos: egui::Pos2| -> Option<(usize, egui::Pos2)> {
            let c = pos - origin.to_vec2();
            let i = self.rects.iter().position(|r| r.contains(c))?;
            let s = self.scales[i];
            Some((i, ((c - self.rects[i].min) / s).to_pos2()))
        };
        let hover = resp.hover_pos().and_then(at);
        let mut over_link = None;
        if let Some((i, pt)) = hover
            && let Some((glyphs, links)) = self.deco.get(&i)
        {
            if let Some(l) = links.iter().find(|l| l.rect.contains(pt)) {
                over_link = Some(l.target.clone());
                let r = screen(i, l.rect, &self.rects, &self.scales);
                painter.rect(
                    r,
                    2,
                    accent.gamma_multiply(0.14),
                    Stroke::new(1.0, accent.gamma_multiply(0.5)),
                    StrokeKind::Inside,
                );
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if let Target::Url(u) = &l.target {
                    resp.clone().on_hover_text(u);
                }
            } else if glyphs.iter().any(|g| g.rect.contains(pt)) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            }
        }

        // Selecting text: a drag that starts on a glyph, and runs on over the pages after it.
        if resp.drag_started() {
            self.selection = None;
            self.copy_waiting = false;
            if let Some((i, pt)) = resp.interact_pointer_pos().and_then(at)
                && let Some(g) = self.glyph_near(i, pt)
            {
                self.selection = Some(((i, g), (i, g)));
                resp.request_focus();
            }
        }
        if resp.dragged()
            && let Some((start, _)) = self.selection
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let c = pos - origin.to_vec2();
            // The page under the pointer, or the nearest one when it is in a gap.
            let page = self.rects.iter().position(|r| r.contains(c)).or_else(|| {
                (0..self.rects.len()).min_by(|&a, &b| {
                    self.rects[a]
                        .distance_sq_to_pos(c)
                        .total_cmp(&self.rects[b].distance_sq_to_pos(c))
                })
            });
            if let Some(page) = page {
                let pt = ((c - self.rects[page].min) / self.scales[page]).to_pos2();
                if let Some(g) = self.glyph_near(page, pt) {
                    self.selection = Some((start, (page, g)));
                }
            }
        }
        if let Some((lo, hi)) = self.selected_span() {
            for page in lo.0..=hi.0.min(self.rects.len().saturating_sub(1)) {
                let Some((glyphs, _)) = self.deco.get(&page) else {
                    continue;
                };
                if !ui.is_rect_visible(self.rects[page].translate(origin.to_vec2())) {
                    continue;
                }
                let from = if page == lo.0 { lo.1 } else { 0 };
                let to = if page == hi.0 { hi.1 } else { usize::MAX };
                for g in glyphs
                    .get(from..=to.min(glyphs.len().saturating_sub(1)))
                    .unwrap_or_default()
                {
                    painter.rect_filled(
                        screen(page, g.rect, &self.rects, &self.scales),
                        0,
                        accent.gamma_multiply(0.35),
                    );
                }
            }
        }

        // Search hits: yellow, the current one orange.
        let visible = ui.clip_rect();
        for (n, h) in self.hits.iter().enumerate() {
            let Some(page_rect) = self.rects.get(h.page) else {
                continue;
            };
            if !visible.intersects(page_rect.translate(origin.to_vec2())) {
                continue;
            }
            let current = n + 1 == self.match_index;
            for r in &h.rects {
                // The em box is taller than the letters; .hit draws a little over the line.
                let sr = screen(h.page, *r, &self.rects, &self.scales);
                if !ui.is_rect_visible(sr) {
                    continue;
                }
                if current {
                    painter.rect(
                        sr,
                        2,
                        Color32::from_rgba_unmultiplied(0xf0, 0x8a, 0x24, 140),
                        Stroke::new(1.5, Color32::from_rgb(0xf0, 0x8a, 0x24)),
                        StrokeKind::Outside,
                    );
                } else {
                    painter.rect_filled(
                        sr,
                        2,
                        Color32::from_rgba_unmultiplied(0xf2, 0xc2, 0x30, 107),
                    );
                }
            }
        }

        // The SyncTeX boxes: 1.8 s once the target page texture is ready (fading over the last
        // 40 %), with a 4.0 s hard cap from request time (`BD-10`, `BD-13`). Expire out-of-range
        // pages BEFORE bounds-gating so an invalid page never spins at 33 FPS forever (`BUG-092`).
        if let Some((page, rects, mut timer)) = self.highlight.take() {
            let now = ui.input(|i| i.time);
            let total_elapsed = (now - timer.requested_at).max(0.0);
            if page >= self.pages.len()
                || page >= self.rects.len()
                || rects.is_empty()
                || total_elapsed > HIGHLIGHT_MAX_SECS
            {
                // Expired or out-of-range: leave cleared.
            } else {
                if timer.rendered_at.is_none()
                    && self.shown > 0
                    && self.tex.get(&page).is_some_and(|t| t.doc == self.shown)
                {
                    timer.rendered_at = Some(now);
                }
                let expired = timer
                    .rendered_at
                    .is_some_and(|r| (now - r).max(0.0) > HIGHLIGHT_VISIBLE_SECS);
                if !expired {
                    let o = match timer.rendered_at {
                        Some(r) => {
                            let t = (now - r).max(0.0) as f32;
                            if t < 1.08 {
                                1.0
                            } else {
                                (1.0 - (t - 1.08) / 0.72).clamp(0.0, 1.0)
                            }
                        }
                        None => 1.0,
                    };
                    for &r in &rects {
                        let sr = screen(page, r, &self.rects, &self.scales).expand2(vec2(4.0, 3.0));
                        painter.rect(
                            sr,
                            CornerRadius::same(3),
                            accent.gamma_multiply(0.22 * o),
                            Stroke::new(1.5, accent.gamma_multiply(o)),
                            StrokeKind::Outside,
                        );
                    }
                    self.highlight = Some((page, rects, timer));
                }
            }
        }

        // Clicks: a link goes there (even with Ctrl/Cmd held); a double-click or Ctrl/Cmd-click
        // away from a link asks for the source.
        let sync = resp.double_clicked()
            || (resp.clicked() && ui.input(|i| i.modifiers.command) && over_link.is_none());
        if sync {
            self.selection = None;
            self.copy_waiting = false;
            if let Some((i, pt)) = resp.interact_pointer_pos().and_then(at) {
                *event = Some(Event::SourceClick(i + 1, pt.x, pt.y));
            }
        } else if resp.clicked() {
            resp.request_focus();
            self.selection = None;
            self.copy_waiting = false;
            if let Some(t) = over_link
                && let Some(url) = self.goto_target(&t)
                && is_link_to_open(&url)
            {
                *event = Some(Event::OpenUrl(url));
            }
        }
    }

    /// Gated keyboard reading controls when the PDF canvas has focus (`WF-6`).
    fn handle_keyboard_nav(&mut self, ctx: &egui::Context, event: &mut Option<Event>) {
        let step_page = (self.client.y * 0.9).max(120.0);
        const LINE_STEP: f32 = 80.0;
        enum KeyNav {
            PageDown,
            PageUp,
            ScrollDown,
            ScrollUp,
            Home,
            End,
            ZoomIn,
            ZoomOut,
            ZoomReset,
            FocusPage,
        }
        let act = ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Equals)
                || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Plus)
                || i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::Equals,
                )
            {
                Some(KeyNav::ZoomIn)
            } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Minus) {
                Some(KeyNav::ZoomOut)
            } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num0) {
                Some(KeyNav::ZoomReset)
            } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::L) {
                Some(KeyNav::FocusPage)
            } else if i.consume_key(egui::Modifiers::SHIFT, egui::Key::Space)
                || i.consume_key(egui::Modifiers::NONE, egui::Key::PageUp)
            {
                Some(KeyNav::PageUp)
            } else if !i.modifiers.shift
                && (i.consume_key(egui::Modifiers::NONE, egui::Key::PageDown)
                    || i.consume_key(egui::Modifiers::NONE, egui::Key::Space))
            {
                Some(KeyNav::PageDown)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                Some(KeyNav::ScrollDown)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                Some(KeyNav::ScrollUp)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::Home) {
                Some(KeyNav::Home)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::End) {
                Some(KeyNav::End)
            } else {
                None
            }
        });
        let Some(act) = act else { return };
        let max_y = (self.content.y - self.client.y).max(0.0);
        let cur = self.current_nav_origin();
        match act {
            KeyNav::PageDown => {
                if self.fit == Fit::Page {
                    let cur_i = self.current_page.saturating_sub(1);
                    if cur_i < self.rects.len()
                        && let r = &self.rects[row_step_target(&self.rects, cur_i, true)]
                    {
                        self.jump = Some(Jump::Smooth(vec2(cur.x, (r.top() - 12.0).max(0.0))));
                    }
                } else {
                    self.jump = Some(Jump::Smooth(vec2(cur.x, (cur.y + step_page).min(max_y))));
                }
            }
            KeyNav::PageUp => {
                if self.fit == Fit::Page {
                    let cur_i = self.current_page.saturating_sub(1);
                    if cur_i < self.rects.len()
                        && let r = &self.rects[row_step_target(&self.rects, cur_i, false)]
                    {
                        self.jump = Some(Jump::Smooth(vec2(cur.x, (r.top() - 12.0).max(0.0))));
                    }
                } else {
                    self.jump = Some(Jump::Smooth(vec2(cur.x, (cur.y - step_page).max(0.0))));
                }
            }
            KeyNav::ScrollDown => {
                self.jump = Some(Jump::Smooth(vec2(cur.x, (cur.y + LINE_STEP).min(max_y))));
            }
            KeyNav::ScrollUp => {
                self.jump = Some(Jump::Smooth(vec2(cur.x, (cur.y - LINE_STEP).max(0.0))));
            }
            KeyNav::Home => self.goto_page(1),
            KeyNav::End => self.goto_page(self.pages.len()),
            KeyNav::ZoomIn => self.zoom_by(1.15),
            KeyNav::ZoomOut => self.zoom_by(1.0 / 1.15),
            KeyNav::ZoomReset => self.set_fit(Fit::Width),
            KeyNav::FocusPage => *event = Some(Event::FocusPageInput),
        }
        ctx.request_repaint();
    }

    /// Right-click context menu over the PDF with SyncTeX jump/review-comment items (`WF-7`).
    fn show_context_menu(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        menu: PdfContextMenu,
        event: &mut Option<Event>,
    ) {
        #[derive(Clone, Copy)]
        enum Act {
            JumpToSource,
            AddComment,
            Copy,
            SelectAll,
        }
        enum Row<'a> {
            Item {
                icon: Option<crate::icons::Icon>,
                label: &'a str,
                enabled: bool,
                disabled_tooltip: Option<&'a str>,
                act: Act,
            },
            Separator,
        }
        let has_sel = self.selection.is_some();
        let mut rows: Vec<Row<'static>> = Vec::with_capacity(5);
        if menu.page_point.is_some() {
            let tip = (!self.has_synctex).then_some(SYNCTEX_UNAVAILABLE_TOOLTIP);
            rows.push(Row::Item {
                icon: Some(crate::icons::LOCATE),
                label: "Jump to source",
                enabled: self.has_synctex,
                disabled_tooltip: tip,
                act: Act::JumpToSource,
            });
            rows.push(Row::Item {
                icon: Some(crate::icons::MESSAGE_SQUARE_PLUS),
                label: "Add review comment…",
                enabled: self.has_synctex,
                disabled_tooltip: tip,
                act: Act::AddComment,
            });
            rows.push(Row::Separator);
        }
        rows.push(Row::Item {
            icon: Some(crate::icons::COPY),
            label: "Copy",
            enabled: has_sel,
            disabled_tooltip: None,
            act: Act::Copy,
        });
        rows.push(Row::Item {
            icon: None,
            label: "Select all",
            enabled: !self.pages.is_empty(),
            disabled_tooltip: None,
            act: Act::SelectAll,
        });

        let id = self.id.with("pdf-context-menu");
        let screen = ctx.content_rect();
        let size_id = id.with("size");
        let content_h: f32 = rows
            .iter()
            .map(|r| match r {
                Row::Separator => 11.0,
                Row::Item { .. } => 32.0,
            })
            .sum();
        let size: Vec2 = ctx
            .data(|d| d.get_temp(size_id))
            .unwrap_or(vec2(220.0, content_h + 12.0));
        let pos = pos2(
            menu.pos.x.clamp(
                screen.left() + 8.0,
                (screen.right() - size.x - 8.0).max(screen.left() + 8.0),
            ),
            (menu.pos.y + 4.0).clamp(
                screen.top() + 8.0,
                (screen.bottom() - size.y - 8.0).max(screen.top() + 8.0),
            ),
        );
        let seen_id = id.with("seen");
        let frame = ctx.cumulative_frame_nr();
        let seen: Option<u64> = ctx.data(|d| d.get_temp(seen_id));
        let first = seen.is_none_or(|f| frame > f + 1);
        ctx.data_mut(|d| d.insert_temp(seen_id, frame));

        let font = egui::FontId::proportional(13.0);
        let mut clicked: Option<Act> = None;
        let area = egui::Area::new(id)
            .order(egui::Order::Foreground)
            .constrain_to(screen.shrink(4.0))
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(crate::theme::R_LG)
                    .shadow(p.shadow)
                    .inner_margin(5)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.ctx().accesskit_node_builder(ui.scope_id(), |n| {
                            n.set_role(egui::Role::Menu)
                        });
                        let lead = 25.0;
                        let row_w = rows
                            .iter()
                            .map(|r| match r {
                                Row::Item { label, .. } => {
                                    let lw = ui.fonts_mut(|f| {
                                        f.layout_no_wrap((*label).into(), font.clone(), p.ink)
                                            .size()
                                            .x
                                    });
                                    20.0 + lead + lw
                                }
                                Row::Separator => 0.0,
                            })
                            .fold(190.0f32, f32::max)
                            .min((screen.width() - 32.0).max(160.0));
                        for row in &rows {
                            match row {
                                Row::Separator => {
                                    ui.add_space(5.0);
                                    let y = ui.cursor().top();
                                    ui.painter().hline(
                                        (ui.max_rect().left() + 2.0)
                                            ..=(ui.max_rect().left() + row_w - 2.0),
                                        y,
                                        Stroke::new(1.0, p.border),
                                    );
                                    ui.add_space(6.0);
                                }
                                Row::Item {
                                    icon,
                                    label,
                                    enabled,
                                    disabled_tooltip,
                                    act,
                                } => {
                                    let sense = if *enabled {
                                        Sense::click()
                                    } else {
                                        Sense::hover()
                                    };
                                    let (rect, r) =
                                        ui.allocate_exact_size(vec2(row_w, 32.0), sense);
                                    r.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::Role::MenuItem,
                                            *enabled,
                                            *label,
                                        )
                                    });
                                    if *enabled && (r.hovered() || r.has_focus()) {
                                        ui.painter().rect_filled(
                                            rect,
                                            CornerRadius::same(crate::theme::R_SM),
                                            p.surface_3,
                                        );
                                    }
                                    let alpha = if *enabled { 1.0 } else { 0.5 };
                                    let ink = p.ink.gamma_multiply(alpha);
                                    let icon_ink = p.muted.gamma_multiply(alpha);
                                    let x = rect.left() + 10.0;
                                    if let Some(ic) = icon {
                                        crate::icons::paint(
                                            ui.painter(),
                                            Rect::from_min_size(
                                                pos2(x, rect.center().y - 7.5),
                                                Vec2::splat(15.0),
                                            ),
                                            ic,
                                            icon_ink,
                                        );
                                    }
                                    ui.painter().text(
                                        pos2(x + lead, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        *label,
                                        font.clone(),
                                        ink,
                                    );
                                    let r = if !enabled && let Some(tip) = disabled_tooltip {
                                        r.on_hover_text(*tip)
                                    } else if *enabled {
                                        r.on_hover_cursor(egui::CursorIcon::PointingHand)
                                    } else {
                                        r
                                    };
                                    if *enabled && r.clicked() {
                                        clicked = Some(*act);
                                    }
                                }
                            }
                        }
                    });
            });
        ctx.data_mut(|d| d.insert_temp(size_id, area.response.rect.size()));
        if let Some(act) = clicked {
            self.context_menu = None;
            match act {
                Act::JumpToSource => {
                    if let Some((page, x, y)) = menu.page_point {
                        *event = Some(Event::SourceClick(page, x, y));
                    }
                }
                Act::AddComment => {
                    if let Some((page, x, y)) = menu.page_point {
                        let quote = self.selected_text().trim().to_owned();
                        *event = Some(Event::CommentAt { page, x, y, quote });
                    }
                }
                Act::Copy => {
                    if has_sel {
                        self.copy_waiting = true;
                    }
                }
                Act::SelectAll => self.select_all(),
            }
            return;
        }
        let esc = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let outside = !first
            && ctx.input(|i| {
                (i.pointer.primary_clicked() || i.pointer.secondary_clicked())
                    && i.pointer
                        .interact_pos()
                        .is_none_or(|pt| !area.response.rect.contains(pt))
            });
        if esc || outside {
            self.context_menu = None;
        }
    }

    /// The glyph under a point, or the nearest one on the page.
    fn glyph_near(&self, page: usize, pt: egui::Pos2) -> Option<usize> {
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
    fn selected_span(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = self.selection?;
        Some((a.min(b), a.max(b)))
    }

    /// Ctrl+A: every page's text.
    fn select_all(&mut self) {
        self.selection = Some(((0, 0), (self.pages.len() - 1, usize::MAX)));
    }

    /// Asks the engine for the text layers of selected pages that aren't loaded (pages scrolled
    /// past quickly, or all of them after Ctrl+A); true while some are still missing.
    fn ask_selected_layers(&mut self) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::{NodeT, Queryable};

    #[test]
    fn empty_query_drops_indexed_search_text() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("search"));
        view.pages = vec![vec2(600.0, 800.0)];
        view.shown = 1;
        view.search_text.insert(0, (vec!['a'], vec![0]));
        view.decorating.insert(0);
        view.search("", false);
        assert!(view.search_text.is_empty());
        assert!(view.decorating.is_empty());
    }

    #[test]
    fn out_of_order_page_hits_stay_sorted() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("hits"));
        view.pages = vec![vec2(600.0, 800.0); 3];
        view.shown = 1;
        view.query = "ab".into();
        for n in [2usize, 0] {
            let y = n as f32 * 100.0;
            let glyphs = vec![
                Glyph {
                    text: "a".into(),
                    rect: Rect::from_min_size(pos2(0.0, y), vec2(10.0, 10.0)),
                },
                Glyph {
                    text: "b".into(),
                    rect: Rect::from_min_size(pos2(10.0, y), vec2(10.0, 10.0)),
                },
            ];
            view.deco.insert(n, (glyphs, Vec::new()));
            view.search_text
                .insert(n, folded_search_text("ab", vec![Some(0), Some(1)]));
            view.find_page_hits(n);
        }
        assert_eq!(
            view.hits.iter().map(|h| h.page).collect::<Vec<_>>(),
            vec![0, 2]
        );
    }

    #[test]
    fn page_step_moves_whole_spread_rows() {
        let r = |x: f32, y: f32| Rect::from_min_size(pos2(x, y), vec2(10.0, 10.0));
        // Rows: [0], [1 2], [3 4]
        let rects = [
            r(5.0, 0.0),
            r(0.0, 20.0),
            r(10.0, 20.0),
            r(0.0, 40.0),
            r(10.0, 40.0),
        ];
        assert_eq!(row_step_target(&rects, 1, true), 3);
        assert_eq!(row_step_target(&rects, 2, true), 3);
        assert_eq!(row_step_target(&rects, 4, true), 4);
        assert_eq!(row_step_target(&rects, 4, false), 1);
        assert_eq!(row_step_target(&rects, 3, false), 1);
        assert_eq!(row_step_target(&rects, 1, false), 0);
        assert_eq!(row_step_target(&rects, 0, false), 0);
    }

    #[cfg(target_os = "linux")]
    fn pdf_threads() -> usize {
        std::fs::read_dir("/proc/self/task")
            .unwrap()
            .filter_map(|entry| {
                let name = std::fs::read_to_string(entry.ok()?.path().join("comm")).ok()?;
                name.starts_with("pdf-").then_some(())
            })
            .count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unloaded_views_start_no_pdf_workers() {
        let views: Vec<_> = (0..8)
            .map(|i| PdfView::new(&egui::Context::default(), egui::Id::unique(i)))
            .collect();
        assert!(views.iter().all(|v| v.engine.is_none()));
        drop(views);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn loaded_viewers_share_the_bounded_pdf_pool() {
        let mut views: Vec<_> = (0..10)
            .map(|i| PdfView::new(&egui::Context::default(), egui::Id::unique(i)))
            .collect();
        for view in &mut views {
            view.load(vec![0]);
        }
        assert!(pdf_threads() <= 3);
        drop(views);
    }

    #[test]
    fn unchanged_geometry_is_laid_out_once() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("layout"));
        view.pages = vec![vec2(600.0, 800.0), vec2(600.0, 800.0)];
        view.client = vec2(900.0, 700.0);
        view.relayout();
        view.relayout();
        assert_eq!(view.relayout_calls, 1);
        view.set_fit(Fit::Zoom(2.0));
        view.relayout();
        assert_eq!(view.relayout_calls, 2);
    }

    fn thousand_page_view(layout: Layout) -> PdfView {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("large-pdf"));
        view.pages = vec![vec2(600.0, 800.0); 1_000];
        view.layout = layout;
        view.fit = Fit::Zoom(0.5);
        view.shown = 1;
        view.sent = 1;
        view
    }

    fn pdf_harness(view: PdfView) -> egui_kittest::Harness<'static, PdfView> {
        let p = crate::theme::LIGHT;
        egui_kittest::Harness::builder()
            .with_size([800.0, 600.0])
            .with_context_setup(move |ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, &p);
            })
            .wgpu()
            .build_ui_state(
                move |ui, view: &mut PdfView| {
                    view.show(ui, &p);
                },
                view,
            )
    }

    #[test]
    fn virtualized_pdf_ranges_match_full_geometry_scans() {
        for layout in [Layout::Single, Layout::Spread, Layout::SpreadFirst] {
            let mut view = thousand_page_view(layout);
            for (i, page) in view.pages.iter_mut().enumerate() {
                page.y += (i % 3) as f32 * 100.0;
            }
            view.client = vec2(900.0, 700.0);
            view.relayout();
            for y in [0.0, 500.0, 20_000.0, 500_000.0, 900_000.0] {
                let area = Rect::from_min_size(pos2(0.0, y), vec2(900.0, 373.0));
                let expected: Vec<_> = view
                    .rects
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.bottom() > area.min.y && r.top() < area.max.y)
                    .map(|(i, _)| i)
                    .collect();
                let actual: Vec<_> = view
                    .vertical_page_range(area)
                    .filter(|&i| area.intersects(view.rects[i]))
                    .collect();
                assert_eq!(actual, expected);
                assert_eq!(
                    view.page_after(y - 7.0),
                    view.rects.iter().position(|r| r.bottom() > y - 7.0)
                );
            }
        }
    }

    #[test]
    fn thumbnail_geometry_preserves_scroll_extent_and_is_cached() {
        let mut view = thousand_page_view(Layout::Single);
        view.pages[2].y = 1_000.0;
        let (rects, content) = view.thumbnail_geometry(176.0);
        let expected: f32 = view
            .pages
            .iter()
            .map(|size| 176.0 * size.y / size.x + 28.0)
            .sum();
        assert_eq!(content, expected);
        assert_eq!(rects.len(), view.pages.len());
        assert_eq!(rects[3].min.y, rects[2].max.y + 10.0);
        let (cached, _) = view.thumbnail_geometry(176.0);
        assert!(Arc::ptr_eq(&rects, &cached));
        let (resized, resized_content) = view.thumbnail_geometry(100.0);
        assert!(!Arc::ptr_eq(&rects, &resized));
        assert!(resized_content < content);
        view.shown += 1;
        let (replacement, _) = view.thumbnail_geometry(100.0);
        assert!(!Arc::ptr_eq(&resized, &replacement));
    }

    #[test]
    fn unchanged_pdf_frames_visit_only_nearby_pages() {
        for layout in [Layout::Single, Layout::Spread, Layout::SpreadFirst] {
            let mut h = pdf_harness(thousand_page_view(layout));
            h.run();
            PDF_PAGE_VISITS.store(0, Ordering::Relaxed);
            h.step();
            assert!(PDF_PAGE_VISITS.load(Ordering::Relaxed) < 100, "{layout:?}");
        }
    }

    #[test]
    #[ignore]
    fn unchanged_frames_in_a_1000_page_pdf_stay_fast() {
        let mut h = pdf_harness(thousand_page_view(Layout::Single));
        h.run();
        let mut frames: Vec<_> = (0..50)
            .map(|_| {
                let start = std::time::Instant::now();
                h.step();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        frames.sort_by(f64::total_cmp);
        eprintln!(
            "1k-page unchanged PDF: median {:.3} ms, p95 {:.3} ms",
            frames[25], frames[47]
        );
    }

    fn decorate(view: &mut PdfView, doc: u64, page: usize, text: &str) {
        let glyph = Glyph {
            text: text.into(),
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(5.0, 10.0)),
        };
        view.engine
            .as_ref()
            .unwrap()
            .done_sender()
            .send(Done::Decorated {
                doc,
                page,
                glyphs: vec![glyph],
                links: Vec::new(),
            })
            .unwrap();
    }

    #[test]
    fn non_search_decorations_do_not_build_or_reinsert_search_text() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("search-lifecycle"));
        view.engine = Some(Engine::new(ctx.clone()));
        view.pages = vec![vec2(600.0, 800.0)];
        view.shown = 1;
        view.sent = 1;
        PDF_PAGE_TEXT_CALLS.with(|c| c.store(0, Ordering::Relaxed));
        decorate(&mut view, 1, 0, "hit");
        view.receive(&ctx);
        assert_eq!(PDF_PAGE_TEXT_CALLS.with(|c| c.load(Ordering::Relaxed)), 0);
        assert!(view.search_text.is_empty());
        view.search("hit", false);
        assert_eq!(view.hits.len(), 1);
        view.clear_search();
        PDF_PAGE_TEXT_CALLS.with(|c| c.store(0, Ordering::Relaxed));
        decorate(&mut view, 1, 0, "hit");
        view.receive(&ctx);
        assert_eq!(PDF_PAGE_TEXT_CALLS.with(|c| c.load(Ordering::Relaxed)), 0);
        assert!(view.search_text.is_empty());
    }

    #[test]
    fn pdf_search_returns_early_hits_and_reuses_page_text() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("search"));
        view.engine = Some(Engine::new(ctx.clone()));
        view.pages = vec![vec2(600.0, 800.0); 200];
        view.shown = 1;
        view.sent = 1;
        view.search("hit", false);
        decorate(&mut view, 1, 0, "hit");
        view.receive(&ctx);
        assert!(!view.hits.is_empty(), "page 1 must not wait for page 200");

        for page in 1..200 {
            decorate(&mut view, 1, page, "other");
            view.receive(&ctx);
        }
        PDF_PAGE_TEXT_CALLS.with(|c| c.store(0, std::sync::atomic::Ordering::Relaxed));
        view.search("hit", false);
        view.search("hit", false);
        assert_eq!(
            PDF_PAGE_TEXT_CALLS.with(|c| c.load(std::sync::atomic::Ordering::Relaxed)),
            0
        );
    }

    #[test]
    fn pdf_search_handles_completion_order_queries_and_replacement() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("search-life"));
        view.engine = Some(Engine::new(ctx.clone()));
        view.pages = vec![vec2(600.0, 800.0); 3];
        view.shown = 1;
        view.sent = 1;
        view.search("hit", false);
        decorate(&mut view, 1, 2, "hit");
        view.receive(&ctx);
        decorate(&mut view, 1, 0, "hit");
        view.receive(&ctx);
        assert_eq!(view.hits.iter().map(|h| h.page).collect::<Vec<_>>(), [0, 2]);
        view.search_step(1);
        assert_eq!(view.match_index, 1);
        view.search_step(1);
        assert_eq!(view.match_index, 2);
        view.search_step(1);
        assert_eq!(view.match_index, 1, "navigation wraps to the first hit");
        view.search_step(1);
        assert_eq!(view.match_index, 2, "and back to the second");

        view.search("other", false);
        assert!(view.hits.is_empty());
        view.search("İ", false);
        decorate(&mut view, 1, 1, "İ");
        view.receive(&ctx);
        assert_eq!(
            view.hits.len(),
            1,
            "case-expanding characters still match without corrupting the glyph map"
        );

        view.clear_search();
        view.clear_textures();
        view.search("hit", false);
        decorate(&mut view, 2, 0, "hit");
        view.receive(&ctx);
        assert!(view.hits.is_empty(), "stale document IDs are ignored");
        view.engine
            .as_ref()
            .unwrap()
            .done_sender()
            .send(Done::Loaded {
                doc: 1,
                result: Ok((view.pages.clone(), Vec::new())),
            })
            .unwrap();
        view.receive(&ctx);
        assert!(view.hits.is_empty());
        decorate(&mut view, 1, 0, "hit");
        view.receive(&ctx);
        assert_eq!(view.hits.len(), 1);
        view.clear_search();
        assert!(view.search_text.is_empty());
    }

    #[test]
    fn pdf_error_state_is_visible_and_preserves_old_pages() {
        let harness = |view: PdfView| {
            let p = crate::theme::LIGHT;
            egui_kittest::Harness::builder()
                .with_size([800.0, 600.0])
                .with_context_setup(move |ctx| {
                    crate::theme::install_fonts(ctx);
                    crate::theme::apply(ctx, &p);
                })
                .wgpu()
                .build_ui_state(
                    move |ui, view: &mut PdfView| {
                        view.show(ui, &p);
                    },
                    view,
                )
        };
        let ctx = egui::Context::default();
        let mut broken = PdfView::new(&ctx, egui::Id::unique("broken"));
        broken.error = Some("This PDF could not be read".into());
        let mut h = harness(broken);
        h.run();
        h.get_by_label("This PDF could not be read");

        let mut older = PdfView::new(&ctx, egui::Id::unique("older"));
        older.pages = vec![vec2(600.0, 800.0)];
        older.error = Some("The new PDF could not be read".into());
        let mut h = harness(older);
        h.run();
        h.get_by_label("The new PDF could not be read");
        assert_eq!(h.state().page_count(), 1);
    }

    #[test]
    fn inactive_page_textures_are_bounded() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("textures"));
        for page in 0..40 {
            let make = |size| Tex {
                handle: ctx.load_texture(
                    format!("test-{page}-{size}"),
                    egui::ColorImage::filled([size, size], Color32::WHITE),
                    egui::TextureOptions::LINEAR,
                ),
                scale: 1.0,
                dark: false,
                doc: 0,
            };
            view.tex.insert(page, make(1));
            view.thumbs.insert(page, make(1));
            view.asked.insert((page, false));
            view.asked.insert((page, true));
        }
        assert_eq!(PdfView::texture_bytes(&view.tex), 160);
        view.rects = (0..40)
            .map(|page| Rect::from_min_size(pos2(0.0, page as f32 * 900.0), vec2(600.0, 800.0)))
            .collect();
        view.client = vec2(900.0, 700.0);
        view.scroll_y = 19.0 * 900.0;
        view.current_page = 20;
        view.bound_texture_map(true, 24);
        view.bound_texture_map(false, 24);
        assert!(view.tex.len() <= 6);
        assert!(view.thumbs.len() <= 6);
        assert!(view.tex.contains_key(&19));
        assert!(view.thumbs.contains_key(&19));
        assert!(!view.tex.contains_key(&0));
        assert!(!view.asked.contains(&(0, false)));
        assert!(!view.asked.contains(&(0, true)));

        view.tex.insert(
            39,
            Tex {
                handle: ctx.load_texture(
                    "large-dpi",
                    egui::ColorImage::filled([2, 2], Color32::WHITE),
                    egui::TextureOptions::LINEAR,
                ),
                scale: 2.0,
                dark: false,
                doc: 0,
            },
        );
        assert_eq!(PdfView::texture_bytes(&view.tex), 40);
        view.bound_texture_map(true, 0);
        assert!(
            view.tex.contains_key(&19),
            "the visible page is never evicted"
        );
    }

    #[test]
    fn thumbnail_memory_stays_bounded_during_repeated_rebuilds() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("thumb-reloads"));
        view.rects = (0..100)
            .map(|page| Rect::from_min_size(pos2(0.0, page as f32 * 900.0), vec2(600.0, 800.0)))
            .collect();
        view.client = vec2(900.0, 700.0);
        view.scroll_y = 50.0 * 900.0;
        view.current_page = 51;
        for revision in 0..50 {
            for page in 0..100 {
                view.thumbs.insert(
                    page,
                    Tex {
                        handle: ctx.load_texture(
                            format!("thumb-{revision}-{page}"),
                            egui::ColorImage::filled([1, 1], Color32::WHITE),
                            egui::TextureOptions::LINEAR,
                        ),
                        scale: 1.0,
                        dark: false,
                        doc: revision,
                    },
                );
            }
            view.bound_texture_map(false, 64);
            assert!(view.thumbs.len() <= 16);
        }
    }

    #[test]
    fn pinch_zoom_keeps_the_pointer_over_the_same_document_point() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("zoom"));
        view.pages = vec![vec2(400.0, 400.0)];
        view.shown = 1;
        view.fit = Fit::Zoom(1.0);
        view.jump = Some(Jump::Offset(vec2(100.0, 100.0)));
        let mut h = egui_kittest::Harness::builder()
            .with_size([300.0, 300.0])
            .build_ui_state(
                |ui, view: &mut PdfView| {
                    view.show(ui, &crate::theme::LIGHT);
                },
                view,
            );
        h.run();
        assert_eq!(h.state().scroll_y, 100.0);
        let pointer = pos2(150.0, 150.0);
        let viewport = (pointer - h.state().last_scroll_min).to_pos2();
        let (_, local, _) = h
            .state()
            .anchor_at(viewport, vec2(h.state().scroll_x, h.state().scroll_y))
            .unwrap();
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(pointer));
        h.input_mut().events.push(egui::Event::Zoom(2.0));
        // Must settle in a single frame with zero lag.
        h.step();
        let expected = h.state().rects[0].min + local.to_vec2() * h.state().scales[0] - viewport;
        assert!(
            (h.state().scroll_x - expected.x).abs() < 0.01
                && (h.state().scroll_y - expected.y).abs() < 0.01,
            "single-frame zoom in: scroll ({}, {}); expected {expected:?}; fit {:?}, scales {:?}",
            h.state().scroll_x,
            h.state().scroll_y,
            h.state().fit,
            h.state().scales
        );
        h.input_mut().events.push(egui::Event::Zoom(0.5));
        h.step();
        let expected = h.state().rects[0].min + local.to_vec2() * h.state().scales[0] - viewport;
        assert!(
            (h.state().scroll_x - expected.x).abs() < 0.01
                && (h.state().scroll_y - expected.y).abs() < 0.01,
            "single-frame zoom out: scroll ({}, {}); expected {expected:?}",
            h.state().scroll_x,
            h.state().scroll_y
        );
    }

    #[test]
    fn windows_ctrl_wheel_zoom_stays_anchored_on_every_single_frame() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("win-zoom"));
        view.pages = vec![vec2(600.0, 800.0); 5];
        view.shown = 1;
        view.fit = Fit::Width;
        let mut h = egui_kittest::Harness::builder()
            .with_size([500.0, 400.0])
            .with_pixels_per_point(1.5)
            .build_ui_state(
                |ui, view: &mut PdfView| {
                    view.show(ui, &crate::theme::LIGHT);
                },
                view,
            );
        h.run();
        // Scroll down to page 3 and pre-populate its texture to verify zoom never evicts it.
        let p2_top = h.state().rects[2].top();
        let p2_scale = h.state().scales[2] * 1.5;
        h.state_mut().jump = Some(Jump::Offset(vec2(0.0, p2_top)));
        let ctx = h.ctx.clone();
        h.state_mut().tex.insert(
            2,
            Tex {
                handle: ctx.load_texture(
                    "page-2-test",
                    egui::ColorImage::filled([4, 4], Color32::WHITE),
                    egui::TextureOptions::LINEAR,
                ),
                scale: p2_scale,
                dark: false,
                doc: 1,
            },
        );
        h.step();

        let pointer = pos2(320.0, 180.0);
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(pointer));
        h.step();

        let viewport = (pointer - h.state().last_scroll_min).to_pos2();
        let (anchor_page, anchor_local, _) = h
            .state()
            .anchor_at(viewport, vec2(h.state().scroll_x, h.state().scroll_y))
            .unwrap();
        assert_eq!(anchor_page, 2);

        // Simulate Windows WM_MOUSEWHEEL + MK_CONTROL (LineDelta smoothed across ~20 frames by egui).
        let mut prev_scale = h.state().scales[anchor_page];
        for frame in 0..30 {
            if frame == 0 || frame == 4 || frame == 8 {
                h.input_mut().events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: vec2(0.0, 1.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
                });
            }
            h.step();
            let st = h.state();
            let scale = st.scales[anchor_page];
            assert!(
                scale + 1e-5 >= prev_scale,
                "frame {frame}: scale oscillated backwards ({prev_scale} -> {scale})"
            );
            prev_scale = scale;
            assert!(
                st.tex.contains_key(&anchor_page),
                "frame {frame}: current page texture was evicted during zoom"
            );
            let screen = st.last_scroll_min.to_vec2()
                + st.rects[anchor_page].min.to_vec2()
                + anchor_local.to_vec2() * scale
                - vec2(st.scroll_x, st.scroll_y);
            // Once zoomed wide enough to scroll horizontally, x must also stay pinned to pointer.
            assert!(
                (screen.y - pointer.y).abs() < 0.05,
                "frame {frame}: vertical spasm! anchor screen={screen:?} pointer={pointer:?} scroll=({}, {})",
                st.scroll_x,
                st.scroll_y
            );
            if st.scroll_x > 0.5 {
                assert!(
                    (screen.x - pointer.x).abs() < 0.05,
                    "frame {frame}: horizontal spasm! anchor screen={screen:?} pointer={pointer:?} scroll=({}, {})",
                    st.scroll_x,
                    st.scroll_y
                );
            }
        }
        assert!(prev_scale > 1.0, "zoom should have increased noticeably");

        // Now zoom back out with Windows LineDelta notches and verify zero oscillation.
        for frame in 0..30 {
            if frame == 0 || frame == 4 || frame == 8 {
                h.input_mut().events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: vec2(0.0, -1.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
                });
            }
            h.step();
            let st = h.state();
            let scale = st.scales[anchor_page];
            assert!(
                scale <= prev_scale + 1e-5,
                "zoom-out frame {frame}: scale oscillated ({prev_scale} -> {scale})"
            );
            prev_scale = scale;
            let screen = st.last_scroll_min.to_vec2()
                + st.rects[anchor_page].min.to_vec2()
                + anchor_local.to_vec2() * scale
                - vec2(st.scroll_x, st.scroll_y);
            assert!(
                (screen.y - pointer.y).abs() < 0.05,
                "zoom-out frame {frame}: vertical spasm! anchor screen={screen:?} pointer={pointer:?}"
            );
        }
    }

    #[test]
    fn zoom_cancels_active_smooth_scroll_without_fighting() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("smooth-cancel"));
        view.pages = vec![vec2(600.0, 800.0); 5];
        view.shown = 1;
        view.fit = Fit::Zoom(1.0);
        let mut h = egui_kittest::Harness::builder()
            .with_size([500.0, 400.0])
            .build_ui_state(
                |ui, view: &mut PdfView| {
                    view.show(ui, &crate::theme::LIGHT);
                },
                view,
            );
        h.run();
        // Start an animated jump to page 5, advance 2 frames, then zoom.
        h.state_mut().goto_page(5);
        h.step();
        h.step();
        let pointer = pos2(250.0, 200.0);
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(pointer));
        h.input_mut().events.push(egui::Event::Zoom(1.5));
        h.step();
        let after_zoom = (h.state().scroll_x, h.state().scroll_y);
        assert!(h.state().smooth_scroll.is_none());
        // Advancing further frames must NOT drift back toward page 5.
        for frame in 0..10 {
            h.step();
            assert!(
                (h.state().scroll_y - after_zoom.1).abs() < 0.01,
                "frame {frame}: smooth scroll fought zoom ({} vs {})",
                h.state().scroll_y,
                after_zoom.1
            );
        }
    }

    /// What clicking a link to `url` in a one-page view emits.
    fn click_link(url: &str) -> Option<Event> {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("links"));
        view.pages = vec![vec2(100.0, 100.0)];
        view.rects = vec![Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0))];
        view.scales = vec![1.0];
        view.deco.insert(
            0,
            (
                Vec::new(),
                vec![Link {
                    rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0)),
                    target: Target::Url(url.into()),
                }],
            ),
        );
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let emitted = seen.clone();
        let mut h = egui_kittest::Harness::builder()
            .with_size([100.0, 100.0])
            .with_context_setup(crate::theme::install_fonts)
            .build_ui_state(
                move |ui, view: &mut PdfView| {
                    if let Some(event) = view.show(ui, &crate::theme::LIGHT) {
                        *emitted.lock().unwrap() = Some(event);
                    }
                },
                view,
            );
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(pos2(50.0, 50.0)));
        h.run();
        for pressed in [true, false] {
            h.input_mut().events.push(egui::Event::PointerButton {
                pos: pos2(50.0, 50.0),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run();
        }
        seen.lock().unwrap().take()
    }

    #[test]
    fn a_pdf_web_or_email_link_emits_an_open_url_event() {
        for url in ["https://example.com", "mailto:me@uni.edu"] {
            assert!(
                matches!(click_link(url), Some(Event::OpenUrl(u)) if u == url),
                "{url}"
            );
        }
    }

    fn glyph(text: &str, x: f32) -> Glyph {
        Glyph {
            text: text.into(),
            rect: Rect::from_min_size(pos2(x, 0.0), vec2(5.0, 10.0)),
        }
    }

    #[test]
    fn a_selection_can_run_over_two_pages() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("two-pages"));
        view.deco.insert(
            0,
            (
                vec![glyph("a", 0.0), glyph("b", 5.0), glyph("c", 10.0)],
                vec![],
            ),
        );
        view.deco
            .insert(1, (vec![glyph("d", 0.0), glyph("e", 5.0)], vec![]));
        view.selection = Some(((0, 1), (1, 0)));
        assert_eq!(view.selected_text(), "bc\nd");
        // Dragged upwards, the same text.
        view.selection = Some(((1, 0), (0, 1)));
        assert_eq!(view.selected_text(), "bc\nd");
    }

    /// Ctrl+A over a real three-page PDF whose later pages were never on screen: Ctrl+C waits
    /// for their text and copies all three.
    #[test]
    fn select_all_copies_pages_never_shown() {
        let d = crate::testing::tempdir().unwrap();
        std::fs::write(
            d.path().join("t.tex"),
            "\\documentclass{article}\\begin{document}Alpha\\newpage Beta\\newpage Gamma\\end{document}",
        )
        .unwrap();
        let built = std::process::Command::new("pdflatex")
            .args(["-interaction=nonstopmode", "t.tex"])
            .current_dir(d.path())
            .output();
        if !built.is_ok_and(|o| o.status.success()) {
            return; // no TeX here
        }
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("select-all"));
        view.load(std::fs::read(d.path().join("t.pdf")).unwrap());
        let mut h = pdf_harness(view);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while h.state().page_count() < 3 {
            assert!(std::time::Instant::now() < until, "the PDF never loaded");
            h.run();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            !h.state().deco.contains_key(&2),
            "page 3 was on screen, so this tests nothing"
        );
        // A click gives the pages focus; then the keys, as a user presses them.
        let at = egui::pos2(400.0, 300.0);
        h.event(egui::Event::PointerMoved(at));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run();
        }
        // Ctrl+A and Ctrl+C in one frame: on a slow machine a late click or drag would clear a
        // selection made a frame earlier.
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.event(egui::Event::Copy);
        h.run();
        assert_eq!(h.state().selection, Some(((0, 0), (2, usize::MAX))));
        let s = h.state();
        assert!(
            s.copy_waiting || !s.selected_text().is_empty(),
            "the copy wasn't taken: focus {}, layers {:?}, asked {:?}",
            s.focused,
            s.deco.keys().collect::<Vec<_>>(),
            s.decorating
        );
        while h.state().copy_waiting {
            assert!(
                std::time::Instant::now() < until,
                "the text layers never came"
            );
            h.run();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let text = h.state().selected_text();
        for word in ["Alpha", "Beta", "Gamma"] {
            assert!(
                text.contains(word),
                "{word} missing from {text:?}: selection {:?}, layers {:?}, asked {:?}, shown {}",
                h.state().selection,
                h.state().deco.keys().collect::<Vec<_>>(),
                h.state().decorating,
                h.state().shown
            );
        }
    }

    #[test]
    fn the_current_search_match_stays_put_as_earlier_pages_arrive() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("match"));
        view.engine = Some(Engine::new(ctx.clone()));
        view.pages = vec![vec2(600.0, 800.0); 3];
        view.shown = 1;
        view.sent = 1;
        view.search("hit", false);
        decorate(&mut view, 1, 2, "hit");
        view.receive(&ctx);
        view.search_step(1);
        assert_eq!((view.match_index, view.hits[0].page), (1, 2));
        decorate(&mut view, 1, 0, "hit");
        view.receive(&ctx);
        assert_eq!(view.hits.len(), 2);
        assert_eq!(view.hits[view.match_index - 1].page, 2);
    }

    #[test]
    fn a_far_jump_drops_the_renders_asked_for_pages_left_behind() {
        let mut view = thousand_page_view(Layout::Single);
        view.pages.truncate(400);
        let mut h = pdf_harness(view);
        h.run();
        let epoch = |h: &egui_kittest::Harness<'_, PdfView>| {
            h.state()
                .engine
                .as_ref()
                .unwrap()
                .epoch
                .load(Ordering::Relaxed)
        };
        let before = epoch(&h);
        let y = h.state().rects[340].top();
        h.state_mut().asked.insert((5, false));
        h.state_mut().jump = Some(Jump::Offset(vec2(0.0, y)));
        for _ in 0..3 {
            h.step();
        }
        assert!(epoch(&h) > before, "the stale renders are cancelled");
        assert!(!h.state().asked.contains(&(5, false)));
        assert!(
            h.state().asked.iter().any(|&(p, thumb)| !thumb && p >= 340),
            "and the pages landed on are asked for again"
        );
    }

    #[test]
    fn a_slow_width_change_keeps_the_place_in_the_document() {
        let mut view = thousand_page_view(Layout::Single);
        view.fit = Fit::Width;
        let mut h = pdf_harness(view);
        h.run();
        h.state_mut().jump = Some(Jump::Offset(vec2(0.0, 300_000.0)));
        h.run();
        let ratio = h.state().scroll_y / h.state().content.y;
        for width in [802.0, 804.0, 806.0] {
            h.set_size(vec2(width, 600.0));
            h.step();
            h.step();
        }
        let now = h.state().scroll_y / h.state().content.y;
        assert!(
            (now - ratio).abs() * h.state().content.y < 50.0,
            "moved from {ratio} to {now}"
        );
    }

    #[test]
    fn multi_box_highlight_merges_same_baseline_and_preserves_wrapped_lines() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("multi-box"));
        view.pages = vec![vec2(600.0, 800.0)];
        view.shown = 1;
        view.client = vec2(800.0, 600.0);
        view.relayout();

        // Three fragments: two on baseline y=200 (within 2pt) and one wrapped to baseline y=220.
        view.show_boxes(
            &ctx,
            1,
            &[
                (160.0, 200.5, 80.0, 12.0),
                (72.0, 200.0, 70.0, 12.0),
                (72.0, 220.0, 110.0, 12.0),
            ],
        );

        let (page, rects) = view.highlighted_rects().expect("highlight present");
        assert_eq!(page, 0);
        assert_eq!(
            rects.len(),
            2,
            "same-baseline fragments merge while distinct lines remain separate: {rects:?}"
        );
        // Top merged line covers x = 72..240, second line covers x = 72..182.
        assert!((rects[0].left() - 72.0).abs() < 1e-3);
        assert!((rects[0].right() - 240.0).abs() < 1e-3);
        assert!(rects[0].top() < rects[1].top());
        assert!((rects[1].left() - 72.0).abs() < 1e-3);
        assert!((rects[1].right() - 182.0).abs() < 1e-3);
    }

    #[test]
    fn out_of_range_highlight_expires_immediately_without_repaint_spin() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("bug-092"));
        view.engine = Some(Engine::new(ctx.clone()));
        view.pages = vec![vec2(600.0, 800.0); 3];
        view.shown = 1;
        view.sent = 1;
        let mut h = egui_kittest::Harness::builder()
            .with_size([800.0, 600.0])
            .build_ui_state(
                |ui, view: &mut PdfView| {
                    view.show(ui, &crate::theme::LIGHT);
                },
                view,
            );
        h.run();

        // Stale SyncTeX pointing at page 9 of a 3-page PDF must be cleared immediately on draw.
        let hctx = h.ctx.clone();
        h.state_mut().show_box(&hctx, 9, 72.0, 200.0, 100.0, 12.0);
        assert!(h.state().highlighted().is_some());
        h.step();
        assert!(
            h.state().highlighted().is_none(),
            "BUG-092: out-of-range highlight must clear instead of spinning forever"
        );
        // Confirm no 30 ms highlight repaint loop remains scheduled.
        assert!(
            !h.ctx.has_requested_repaint(),
            "BUG-092: cleared highlight must not keep requesting repaints"
        );

        // Also verify shrinking the PDF in Done::Loaded clears an active highlight on a removed page.
        h.state_mut().show_box(&hctx, 3, 72.0, 200.0, 100.0, 12.0);
        assert_eq!(h.state().highlighted().map(|(p, _)| p), Some(2));
        h.state_mut().sent = 2;
        h.state()
            .engine
            .as_ref()
            .unwrap()
            .done_sender()
            .send(Done::Loaded {
                doc: 2,
                result: Ok((vec![vec2(600.0, 800.0); 2], Vec::new())),
            })
            .unwrap();
        h.state_mut().receive(&hctx);
        assert!(
            h.state().highlighted().is_none(),
            "BUG-092: highlight on removed page must clear on Done::Loaded"
        );
    }

    #[test]
    fn reload_preserves_visual_anchor_and_clears_textures_when_page_count_changes() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("bd-13-anchor"));
        view.engine = Some(Engine::new(ctx.clone()));
        view.pages = vec![vec2(600.0, 800.0); 5];
        view.shown = 1;
        view.sent = 1;
        view.fit = Fit::Zoom(1.0);
        let mut h = egui_kittest::Harness::builder()
            .with_size([800.0, 600.0])
            .build_ui_state(
                |ui, view: &mut PdfView| {
                    view.show(ui, &crate::theme::LIGHT);
                },
                view,
            );
        h.run();

        // Scroll to the middle of page 3 (index 2) and attach a cached texture.
        let target_y = h.state().rects[2].top() + 250.0;
        h.state_mut().jump = Some(Jump::Offset(vec2(0.0, target_y)));
        h.step();
        let before_y = h.state().scroll_y;
        assert!((before_y - target_y).abs() < 1.0);

        let hctx = h.ctx.clone();
        let insert_dummy_tex = |v: &mut PdfView, page: usize, doc: u64| {
            v.tex.insert(
                page,
                Tex {
                    handle: hctx.load_texture(
                        format!("anchor-tex-{doc}-{page}"),
                        egui::ColorImage::filled([2, 2], Color32::WHITE),
                        egui::TextureOptions::LINEAR,
                    ),
                    scale: 1.0,
                    dark: false,
                    doc,
                },
            );
        };
        insert_dummy_tex(h.state_mut(), 2, 1);

        // Reload with SAME page count (5 pages): retains textures and preserves scroll anchor.
        h.state_mut().sent = 2;
        h.state()
            .engine
            .as_ref()
            .unwrap()
            .done_sender()
            .send(Done::Loaded {
                doc: 2,
                result: Ok((vec![vec2(600.0, 800.0); 5], Vec::new())),
            })
            .unwrap();
        h.step();
        assert!(
            h.state().tex.contains_key(&2),
            "same page count should retain cached textures for flicker-free swap"
        );
        assert!(
            (h.state().scroll_y - before_y).abs() < 0.5,
            "same-count reload drifted vertically: {before_y} -> {}",
            h.state().scroll_y
        );

        // Reload with DIFFERENT page count (8 pages): clears stale textures and STILL preserves
        // exact visual anchor on page 3 without jumping!
        h.state_mut().sent = 3;
        h.state()
            .engine
            .as_ref()
            .unwrap()
            .done_sender()
            .send(Done::Loaded {
                doc: 3,
                result: Ok((vec![vec2(600.0, 800.0); 8], Vec::new())),
            })
            .unwrap();
        h.step();
        assert!(
            h.state().tex.is_empty(),
            "BD-13: page-count change must clear self.tex to avoid wrong-page flashes"
        );
        assert!(
            (h.state().scroll_y - before_y).abs() < 0.5,
            "BD-13: reload with extra pages must keep page 3 anchored: {before_y} -> {}",
            h.state().scroll_y
        );
    }

    #[test]
    fn highlight_timer_latches_rendered_at_on_texture_arrival_with_hard_cap() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("bd-13-latch"));
        view.engine = Some(Engine::new(ctx.clone()));
        view.pages = vec![vec2(600.0, 800.0)];
        view.shown = 1;
        view.sent = 1;
        let mut h = egui_kittest::Harness::builder()
            .with_size([800.0, 600.0])
            .build_ui_state(
                |ui, view: &mut PdfView| {
                    view.show(ui, &crate::theme::LIGHT);
                },
                view,
            );
        h.input_mut().time = Some(10.0);
        h.step();

        // Request highlight at t = 10.0 before page 0 texture has arrived.
        let hctx = h.ctx.clone();
        h.state_mut().show_box(&hctx, 1, 72.0, 200.0, 120.0, 14.0);
        assert!(
            h.state()
                .highlight
                .as_ref()
                .unwrap()
                .2
                .rendered_at
                .is_none()
        );

        // At t = 11.9 (1.9s later, still no texture): highlight must NOT have expired yet.
        h.input_mut().time = Some(11.9);
        h.step();
        assert!(
            h.state().highlighted().is_some(),
            "highlight should wait for page texture before starting 1.8s fade"
        );
        assert!(
            h.state()
                .highlight
                .as_ref()
                .unwrap()
                .2
                .rendered_at
                .is_none()
        );

        // Texture arrives at t = 12.0 -> latches rendered_at = Some(12.0).
        h.input_mut().time = Some(12.0);
        let want_scale = h.state().scales[0] * h.ctx.pixels_per_point();
        h.state()
            .engine
            .as_ref()
            .unwrap()
            .done_sender()
            .send(Done::Rendered {
                doc: 1,
                page: 0,
                scale: want_scale,
                dark: false,
                thumb: false,
                image: egui::ColorImage::filled([4, 4], Color32::WHITE),
            })
            .unwrap();
        h.step();
        assert_eq!(
            h.state().highlight.as_ref().unwrap().2.rendered_at,
            Some(12.0)
        );

        // At t = 13.5 (1.5s after texture arrived, 3.5s total): still visible!
        h.input_mut().time = Some(13.5);
        h.step();
        assert!(h.state().highlighted().is_some());

        // At t = 13.9 (1.9s after texture arrived): faded out cleanly.
        h.input_mut().time = Some(13.9);
        h.step();
        assert!(h.state().highlighted().is_none());

        // Now verify the 4.0s hard cap when texture never arrives (e.g. broken render).
        h.state_mut().tex.clear();
        h.input_mut().time = Some(20.0);
        h.step();
        h.state_mut().show_box(&hctx, 1, 72.0, 200.0, 120.0, 14.0);
        h.input_mut().time = Some(23.5);
        h.step();
        assert!(h.state().highlighted().is_some());
        h.input_mut().time = Some(24.1);
        h.step();
        assert!(
            h.state().highlighted().is_none(),
            "highlight must expire at 4.0s hard cap even if texture never arrives"
        );
    }

    #[test]
    fn smooth_scroll_2d_centers_offscreen_horizontal_highlight_without_fit_width_drift() {
        // Fit::Width: zero horizontal drift.
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("bd-13-2d-fit"));
        view.pages = vec![vec2(600.0, 800.0)];
        view.shown = 1;
        view.fit = Fit::Width;
        view.client = vec2(600.0, 400.0);
        view.relayout();
        view.show_box(&ctx, 1, 450.0, 300.0, 80.0, 12.0);
        match view.jump {
            Some(Jump::Smooth(target)) => {
                assert_eq!(target.x, 0.0, "Fit::Width must not scroll horizontally")
            }
            _ => panic!("expected Jump::Smooth"),
        }

        // Zoomed in (horizontally scrollable): off-screen right-column box centers horizontally.
        view.fit = Fit::Zoom(2.0);
        view.layout_key = None;
        view.relayout();
        view.scroll_x = 0.0;
        view.show_box(&ctx, 1, 450.0, 300.0, 80.0, 12.0);
        match view.jump {
            Some(Jump::Smooth(target)) => assert!(
                target.x > 100.0,
                "zoomed off-screen horizontal box should scroll right, got {target:?}"
            ),
            _ => panic!("expected Jump::Smooth"),
        }
    }

    #[test]
    fn wf6_nav_history_tracks_2d_jumps_dedupes_and_caps_at_50() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("wf6-nav"));
        view.pages = vec![vec2(600.0, 800.0); 80];
        view.shown = 1;
        view.fit = Fit::Zoom(2.0);
        view.client = vec2(600.0, 500.0);
        view.relayout();
        view.scroll_x = 120.0;
        view.scroll_y = 40.0;

        assert!(!view.can_nav_back());
        assert!(!view.can_nav_forward());

        // Jump via goto_page -> pushes initial 2D offset (120, 40).
        view.goto_page(5);
        assert!(view.can_nav_back());
        assert!(!view.can_nav_forward());
        assert_eq!(view.nav_back.len(), 1);
        assert_eq!(view.nav_back[0], vec2(120.0, 40.0));

        // Repeat jump to same page (< 4 px delta) -> deduped.
        view.goto_page(5);
        assert_eq!(view.nav_back.len(), 1);

        // Jump via goto_target (outline/link) -> pushes page 5 offset.
        view.goto_target(&Target::Page {
            index: 9,
            top: Some(100.0),
        });
        assert_eq!(view.nav_back.len(), 2);

        // Jump via show_boxes -> pushes page 10 offset and adjusts horizontal target.
        view.show_boxes(&ctx, 15, &[(450.0, 300.0, 80.0, 12.0)]);
        assert_eq!(view.nav_back.len(), 3);

        // Step back all the way and verify 2D origin (120, 40) is restored.
        assert!(view.nav_back());
        assert!(view.can_nav_forward());
        assert!(view.nav_back());
        assert!(view.nav_back());
        assert!(!view.can_nav_back());
        assert!(!view.nav_back());
        match view.jump {
            Some(Jump::Smooth(target)) => assert_eq!(target, vec2(120.0, 40.0)),
            _ => panic!("expected Jump::Smooth back to 2D origin"),
        }

        // Step forward twice, then a fresh jump clears nav_forward.
        assert!(view.nav_forward());
        assert!(view.nav_forward());
        assert!(view.can_nav_forward());
        view.goto_page(30);
        assert!(
            !view.can_nav_forward(),
            "fresh jump must clear forward history"
        );

        // Cap at NAV_HISTORY_CAP (50).
        for page in 1..=70 {
            view.goto_page(page);
        }
        assert_eq!(view.nav_back.len(), NAV_HISTORY_CAP);
    }

    #[test]
    fn wf6_keyboard_reading_controls_are_gated_by_focus_and_shortcuts() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("wf6-keys"));
        view.pages = vec![vec2(600.0, 800.0); 10];
        view.shown = 1;
        view.fit = Fit::Zoom(1.0);
        let emitted: Arc<std::sync::Mutex<Vec<Event>>> = Default::default();
        let out = emitted.clone();
        let mut h = egui_kittest::Harness::builder()
            .with_size([700.0, 500.0])
            .build_ui_state(
                move |ui, view: &mut PdfView| {
                    if let Some(ev) = view.show(ui, &crate::theme::LIGHT) {
                        out.lock().unwrap().push(ev);
                    }
                },
                view,
            );
        h.run();

        // While unfocused, keyboard controls must not move scroll or change zoom.
        assert!(!h.state().focused);
        let y0 = h.state().scroll_y;
        h.key_press(egui::Key::PageDown);
        h.key_press(egui::Key::End);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Equals);
        h.run();
        assert_eq!(h.state().scroll_y, y0);
        assert_eq!(h.state().fit, Fit::Zoom(1.0));

        // Click canvas to focus it.
        let center = pos2(350.0, 250.0);
        h.event(egui::Event::PointerMoved(center));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run();
        }
        assert!(h.state().focused);

        // ArrowDown / ArrowUp smooth scroll.
        h.key_press(egui::Key::ArrowDown);
        h.run();
        let after_down = h.state().scroll_y;
        assert!(after_down > y0 + 20.0, "ArrowDown should scroll down");
        h.key_press(egui::Key::ArrowUp);
        h.run();
        assert!(
            h.state().scroll_y < after_down - 20.0,
            "ArrowUp should scroll up"
        );

        // PageDown & Space scroll down; Shift+Space & PageUp scroll back up.
        h.key_press(egui::Key::PageDown);
        h.run();
        let after_pgdn = h.state().scroll_y;
        assert!(after_pgdn > 200.0, "PageDown should advance ~viewport");
        h.key_press(egui::Key::Space);
        h.run();
        let after_space = h.state().scroll_y;
        assert!(after_space > after_pgdn + 200.0, "Space should page down");
        h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Space);
        h.run();
        assert!(
            h.state().scroll_y < after_space - 200.0,
            "Shift+Space should page up"
        );
        h.key_press(egui::Key::PageUp);
        h.run();
        assert!(h.state().scroll_y < 20.0, "PageUp should return near top");

        // End / Home jump to last / first page.
        h.key_press(egui::Key::End);
        h.run();
        assert_eq!(h.state().current_page, 10, "End should jump to last page");
        h.key_press(egui::Key::Home);
        h.run();
        assert_eq!(h.state().current_page, 1, "Home should jump to first page");

        // Mod+= / Mod+- / Mod+0 zoom controls.
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Equals);
        h.run();
        let Fit::Zoom(zoomed_in) = h.state().fit else {
            panic!("expected Fit::Zoom after Mod+=")
        };
        assert!(zoomed_in > 1.0, "Mod+= should zoom in, got {zoomed_in}");
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Minus);
        h.run();
        let Fit::Zoom(zoomed_out) = h.state().fit else {
            panic!("expected Fit::Zoom after Mod+-")
        };
        assert!(zoomed_out < zoomed_in, "Mod+- should zoom out");
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Num0);
        h.run();
        assert_eq!(
            h.state().fit,
            Fit::Width,
            "Mod+0 should reset to Fit::Width"
        );

        // Mod+L emits Event::FocusPageInput.
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::L);
        h.run();
        assert!(
            emitted
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, Event::FocusPageInput)),
            "Mod+L should emit FocusPageInput"
        );

        // When allow_shortcuts is false (modal/menu open), keys are gated off.
        h.state_mut().allow_shortcuts = false;
        h.key_press(egui::Key::End);
        h.run();
        assert_eq!(
            h.state().current_page,
            1,
            "allow_shortcuts=false must gate keyboard reading controls"
        );
    }

    #[test]
    fn wf7_context_menu_handles_synctex_enabled_and_disabled_tooltip() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("wf7-ctx"));
        view.pages = vec![vec2(400.0, 500.0)];
        view.shown = 1;
        view.fit = Fit::Zoom(1.0);
        view.deco.insert(
            0,
            (
                vec![
                    glyph("H", 20.0),
                    glyph("e", 25.0),
                    glyph("l", 30.0),
                    glyph("l", 35.0),
                    glyph("o", 40.0),
                ],
                vec![],
            ),
        );
        view.selection = Some(((0, 0), (0, 4)));

        let emitted: Arc<std::sync::Mutex<Vec<Event>>> = Default::default();
        let out = emitted.clone();
        let p = crate::theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([700.0, 600.0])
            .with_context_setup(move |ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, view: &mut PdfView| {
                    if let Some(ev) = view.show(ui, &p) {
                        out.lock().unwrap().push(ev);
                    }
                },
                view,
            );
        h.run();

        let page_pt = pos2(350.0, 200.0);
        let right_click = |h: &mut egui_kittest::Harness<'_, PdfView>| {
            h.event(egui::Event::PointerMoved(page_pt));
            for pressed in [true, false] {
                h.event(egui::Event::PointerButton {
                    pos: page_pt,
                    button: egui::PointerButton::Secondary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
                h.run();
            }
        };

        // SyncTeX enabled: "Add review comment…" emits CommentAt with selected PDF text.
        right_click(&mut h);
        h.get_by_label("Add review comment…").click();
        h.run();
        assert!(
            emitted
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, Event::CommentAt { page: 1, quote, .. } if quote == "Hello")),
            "expected CommentAt with selected quote 'Hello'"
        );

        // SyncTeX enabled: "Jump to source" emits SourceClick(1, x, y).
        emitted.lock().unwrap().clear();
        right_click(&mut h);
        h.get_by_label("Jump to source").click();
        h.run();
        assert!(
            emitted
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, Event::SourceClick(1, ..))),
            "expected SourceClick(1, ..)"
        );

        // SyncTeX disabled: both items are disabled, emit no events, and show clear tooltip on hover.
        emitted.lock().unwrap().clear();
        h.state_mut().set_has_synctex(false);
        right_click(&mut h);
        let jump_node = h.get_by_label("Jump to source");
        let comment_node = h.get_by_label("Add review comment…");
        assert!(
            jump_node.accesskit_node().is_disabled(),
            "Jump to source must be disabled when !has_synctex"
        );
        assert!(
            comment_node.accesskit_node().is_disabled(),
            "Add review comment… must be disabled when !has_synctex"
        );
        comment_node.hover();
        h.run();
        assert!(
            h.query_by_label(SYNCTEX_UNAVAILABLE_TOOLTIP).is_some(),
            "disabled SyncTeX menu item must show tooltip"
        );
        h.get_by_label("Add review comment…").click();
        h.run();
        assert!(
            emitted.lock().unwrap().is_empty(),
            "disabled menu items must not emit events"
        );
    }

    #[test]
    fn bug089_search_indexes_existing_deco_and_jumps_on_async_hit() {
        let ctx = egui::Context::default();
        let mut view = PdfView::new(&ctx, egui::Id::unique("bug-089"));
        view.engine = Some(Engine::new(ctx.clone()));
        view.pages = vec![vec2(600.0, 800.0); 3];
        view.shown = 1;
        view.sent = 1;
        view.client = vec2(800.0, 600.0);
        view.relayout();

        // Page 0 already decorated before search starts.
        view.deco.insert(0, (vec![glyph("alpha", 10.0)], vec![]));
        view.search("alpha", true);
        assert!(
            !view.decorating.contains(&0),
            "BUG-089: already-decorated page 0 must not be re-dispatched"
        );
        assert_eq!(view.match_count(), 1);
        assert_eq!(view.match_index, 1, "BUG-089: initial hit must select #1");
        assert!(view.jump.is_some(), "BUG-089: initial search must jump");

        // Search a term only on undecorated page 2 -> pending_search_jump fires when page 2 arrives.
        view.jump = None;
        view.decorating.clear();
        view.search("omega", true);
        assert_eq!(view.match_count(), 0);
        assert_eq!(view.match_index, 0);
        assert!(view.is_searching());
        assert!(view.pending_search_jump);

        decorate(&mut view, 1, 1, "beta");
        view.receive(&ctx);
        assert!(view.is_searching());
        assert!(view.pending_search_jump);

        decorate(&mut view, 1, 2, "omega");
        view.receive(&ctx);
        assert!(!view.is_searching());
        assert!(!view.pending_search_jump);
        assert_eq!(view.match_count(), 1);
        assert_eq!(
            view.match_index, 1,
            "BUG-089: first async hit must set match_index = 1 (not 0 of N)"
        );
        assert!(
            view.jump.is_some(),
            "BUG-089: first async hit must trigger jump"
        );
    }

    #[test]
    fn bug169_clearing_selection_cancels_copy_waiting_without_empty_copy() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("bug-169"));
        view.pages = vec![vec2(600.0, 800.0); 2];
        view.shown = 1;
        view.sent = 1;
        view.selection = Some(((0, 0), (1, usize::MAX)));
        view.copy_waiting = true;
        let mut h = egui_kittest::Harness::builder()
            .with_size([700.0, 500.0])
            .build_ui_state(
                |ui, view: &mut PdfView| {
                    view.show(ui, &crate::theme::LIGHT);
                },
                view,
            );
        h.step();

        // Click on the PDF canvas -> clears selection AND cancels copy_waiting without copying "".
        let at = pos2(350.0, 250.0);
        h.event(egui::Event::PointerMoved(at));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.step();
        }
        assert!(h.state().selection.is_none());
        assert!(
            !h.state().copy_waiting,
            "BUG-169: clearing selection must cancel pending copy_waiting"
        );
    }

    #[test]
    fn bug171_set_position_validates_and_clamps_zoom_and_scroll() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("bug-171"));
        view.set_position(&serde_json::json!({ "fit": 0.0, "scroll": -5.0 }));
        assert_eq!(view.fit, Fit::Width, "zero zoom must be rejected");
        assert_eq!(view.pending_ratio, Some((0.0, 0.0)));

        view.set_position(&serde_json::json!({ "fit": -2.5, "scroll": 42.0 }));
        assert_eq!(view.fit, Fit::Width, "negative zoom must be rejected");
        assert_eq!(view.pending_ratio, Some((0.0, 1.0)));

        view.set_position(&serde_json::json!({ "fit": 0.01, "scroll": 0.35 }));
        assert_eq!(view.fit, Fit::Zoom(0.25));
        assert_eq!(view.pending_ratio, Some((0.0, 0.35)));

        view.set_position(&serde_json::json!({ "fit": 99.0 }));
        assert_eq!(view.fit, Fit::Zoom(4.0));

        // Values that overflow f32 to infinity must be rejected cleanly.
        view.pending_ratio = None;
        view.set_position(&serde_json::json!({ "fit": 1e308, "scroll": 1e308 }));
        assert_eq!(view.fit, Fit::Zoom(4.0));
        assert_eq!(view.pending_ratio, None);
    }
}
