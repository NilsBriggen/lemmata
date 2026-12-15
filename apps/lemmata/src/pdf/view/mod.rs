//! PdfView.svelte: the pages of a PDF in a scrolling column or in spreads, fitted to the pane or
//! at a fixed zoom. Pages render on the engine's thread at the screen's pixel density; a new PDF
//! replaces the old one page by page in place, so the reader keeps their position across builds.
//! Also the text layer (selection, search), links, and the SyncTeX highlight.

mod layout;
pub mod sync;
#[allow(unused_imports)]
use layout::*;
mod render;
#[allow(unused_imports)]
use render::*;
mod search;
#[allow(unused_imports)]
use search::*;
mod select;
#[allow(unused_imports)]
use select::*;
mod input;
#[allow(unused_imports)]
use input::*;
mod paint;
#[allow(unused_imports)]
use paint::*;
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

impl Layout {
    pub fn from_setting(s: &str) -> Self {
        match s {
            "spread" => Layout::Spread,
            "spread-first" => Layout::SpreadFirst,
            _ => Layout::Single,
        }
    }
}

impl PdfView {
    /// Background work the PDF view still has in flight, named for a test's settle timeout.
    #[cfg(test)]
    pub(crate) fn pending_work(&self) -> Vec<&'static str> {
        let mut pending = Vec::new();
        if self.sent != self.shown {
            pending.push("the PDF document loading");
        }
        if !self.asked.is_empty() {
            pending.push("PDF page renders");
        }
        if !self.decorating.is_empty() {
            pending.push("PDF text layers");
        }
        if self.copy_waiting {
            pending.push("a copy waiting for text layers");
        }
        if self.searching || self.pending_search_jump {
            pending.push("a PDF search");
        }
        pending
    }

    pub fn new(ctx: &egui::Context, id: egui::Id) -> Self {
        Self::with_budget(ctx, id, TexBudget::shared())
    }

    /// A view counting its textures into `tex_budget` (the process-wide one outside tests).
    pub fn with_budget(ctx: &egui::Context, id: egui::Id, tex_budget: TexBudget) -> Self {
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
            tex_budget,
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
            hits_query: String::new(),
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

    /// The logical 2D scroll origin, accounting for an in-flight jump or smooth scroll.
    pub(super) fn current_nav_origin(&self) -> Vec2 {
        match self.jump {
            Some(Jump::Offset(o) | Jump::Smooth(o)) => o,
            None => match self.smooth_scroll {
                Some((_, _, _, to)) => to,
                None => vec2(self.scroll_x, self.scroll_y),
            },
        }
    }

    pub(super) fn push_nav_history(&mut self, from: Vec2, to: Vec2) {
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

    pub(super) fn engine(&mut self) -> &mut Engine {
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
        let released = Self::texture_bytes(&self.tex) + Self::texture_bytes(&self.thumbs);
        self.tex_budget.release(released);
        self.tex.clear();
        self.thumbs.clear();
        self.asked.clear();
        self.deco.clear();
        self.search_text.clear();
        self.decorating.clear();
        self.selection = None;
        self.copy_waiting = false;
        self.bump_thumb_epoch();
    }

    /// The PDF on show, for presenting: None until it has loaded.
    pub fn shown_bytes(&self) -> Option<Arc<Vec<u8>>> {
        (self.shown == self.sent && !self.pages.is_empty())
            .then(|| self.bytes.clone())
            .flatten()
    }

    /// The newest PDF sent to the view, shown or still loading: what a build is compared with.
    pub fn latest_bytes(&self) -> Option<Arc<Vec<u8>>> {
        self.bytes.clone()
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
}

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

use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(test)]
pub(super) static PDF_PAGE_VISITS: AtomicUsize = AtomicUsize::new(0);

/// "width" and "page" fit the pane; a number is a fixed zoom (1 = 100 %).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Width,
    Page,
    Zoom(f32),
}

/// One page per row, or spreads: "spread" leaves page 1 alone (2–3, 4–5 …, like a book),
/// "spread-first" pairs 1–2, 3–4 …
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    Single,
    Spread,
    SpreadFirst,
}

/// PDF points are 1/72 in; CSS pixels (egui points) 1/96 in.
pub(super) const PT: f32 = 96.0 / 72.0;

pub(super) const GAP: f32 = 14.0;

/// `.pages` padding: 18 top, 24 sides, 40 bottom.
pub(super) const PAD_TOP: f32 = 18.0;

pub(super) const PAD_X: f32 = 24.0;

pub(super) const PAD_BOTTOM: f32 = 40.0;

/// Thumbnail width (PdfThumbnails.svelte).
pub const THUMB_W: f32 = 168.0;

/// How long a SyncTeX highlight stays visible after its page texture is ready.
pub(super) const HIGHLIGHT_VISIBLE_SECS: f64 = 1.8;

/// Hard lifetime cap for a SyncTeX highlight if the page texture never arrives.
pub(super) const HIGHLIGHT_MAX_SECS: f64 = 4.0;

/// Process-wide cap for every PDF texture (viewer tabs, thumbnails, the presenter). Per-view
/// budgets keep one surface bounded; this keeps their sum bounded.
pub const SHARED_TEX_BYTES: usize = 256 * 1024 * 1024;

/// Process-wide GPU texture accounting shared by every PDF surface, so VRAM scales with one
/// budget instead of with the number of open PDF tabs (`PDF-09`). Cheap to clone: all clones
/// count into the same total.
#[derive(Clone)]
pub struct TexBudget {
    used: Arc<AtomicUsize>,
    cap: usize,
}

impl TexBudget {
    pub fn new(cap: usize) -> Self {
        Self {
            used: Arc::new(AtomicUsize::new(0)),
            cap,
        }
    }

    /// The budget every PDF surface uses outside tests.
    pub fn shared() -> Self {
        static SHARED: std::sync::OnceLock<TexBudget> = std::sync::OnceLock::new();
        SHARED
            .get_or_init(|| TexBudget::new(SHARED_TEX_BYTES))
            .clone()
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    /// True when the surfaces together hold more than the cap and should evict.
    pub fn over(&self) -> bool {
        self.used() > self.cap()
    }

    /// True when both budgets count into the same total.
    #[cfg(test)]
    pub fn same_accountant(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.used, &other.used)
    }

    pub fn add(&self, bytes: usize) {
        self.used.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Releases `bytes`; saturates at zero so a texture dropped without ever being counted
    /// (tests insert textures directly) cannot wrap the counter.
    pub fn release(&self, bytes: usize) {
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let next = used.saturating_sub(bytes);
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(actual) => used = actual,
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct HighlightTimer {
    /// When the SyncTeX highlight was requested (`ctx.input(|i| i.time)`).
    requested_at: f64,
    /// Latched when the target page's texture for `self.shown` actually arrives, so slow
    /// rasterization does not consume the visible fade window.
    rendered_at: Option<f64>,
}

pub(super) enum Anchor {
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

pub(super) struct Tex {
    handle: TextureHandle,
    scale: f32,
    dark: bool,
    doc: u64,
}

pub(super) struct Hit {
    page: usize,
    rects: Vec<Rect>,
}

/// Links the app opens outside: web pages and email addresses.
pub fn is_link_to_open(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:")
}

/// Maximum entries kept in 2D PDF navigation history (`WF-6`).
pub(super) const NAV_HISTORY_CAP: usize = 50;

/// Minimum 2D scroll distance (px) required before recording a navigation history entry (`WF-6`).
pub(super) const NAV_DEDUPE_PX: f32 = 4.0;

/// Tooltip shown on disabled SyncTeX context menu items when `.synctex.gz` is absent (`WF-7`).
pub const SYNCTEX_UNAVAILABLE_TOOLTIP: &str = "Build with SyncTeX to jump or comment from PDF";

#[derive(Clone, Copy, Debug)]
pub(super) struct PdfContextMenu {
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
    /// Process-wide accounting for the textures above (`PDF-09`).
    tex_budget: TexBudget,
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
    /// The query `hits` were last computed for: a new query clears them, but hits for pages whose
    /// glyphs were pruned stay valid while the query is unchanged.
    hits_query: String,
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

pub(super) enum Jump {
    Offset(Vec2),
    /// Smoothly scroll to this 2D content offset.
    Smooth(Vec2),
}

#[cfg(test)]
mod tests;
