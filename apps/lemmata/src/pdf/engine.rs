//! hayro on a worker thread: opens a PDF, renders pages to images, and reads what pdf.js gave the
//! web app besides pixels: page sizes, the outline, links and the text under each glyph.
//!
//! hayro's caches are `Rc`, so one thread owns the document and everything parsed from it; the UI
//! sends jobs and polls for results. Coordinates are PDF points from the page's top-left corner,
//! the same space SyncTeX uses.

use eframe::egui::{self, ColorImage, Rect, Vec2, pos2, vec2};
use hayro::hayro_interpret::font::Glyph as HGlyph;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, font::GlyphRun, interpret_page,
};
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{
    Array, Dict, Name, Object, Rect as PdfRect, String as PdfString,
};
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::{Affine, BezPath, Point, Shape};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
thread_local! {
    /// Per test thread, so tests running side by side don't count each other's calls.
    pub(crate) static PDF_PAGE_TEXT_CALLS: std::sync::atomic::AtomicUsize =
        const { std::sync::atomic::AtomicUsize::new(0) };
}
use std::sync::mpsc::{Receiver, Sender, channel};

/// Where a link or bookmark goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A page, and how far down it, in points from its top.
    Page {
        index: usize,
        top: Option<f32>,
    },
    Url(String),
}

#[derive(Clone, Debug)]
pub struct Link {
    pub rect: Rect,
    pub target: Target,
}

#[derive(Clone, Debug)]
pub struct OutlineNode {
    pub title: String,
    pub target: Option<Target>,
    pub children: Vec<OutlineNode>,
}

/// One glyph of the text layer: its text and its em box.
#[derive(Clone, Debug)]
pub struct Glyph {
    pub text: String,
    pub rect: Rect,
}

#[derive(Clone)]
pub enum Job {
    Load {
        doc: u64,
        bytes: Arc<Vec<u8>>,
    },
    /// `scale` is pixels per point; `epoch` (when set) drops the job once the view has moved on.
    /// `thumb` marks a page thumbnail.
    Render {
        doc: u64,
        page: usize,
        scale: f32,
        dark: bool,
        epoch: Option<(Arc<AtomicU64>, u64)>,
        thumb: bool,
    },
    /// The text layer and links of a page; `epoch` (when set) drops the job once the view has
    /// moved on during fast scrolling.
    Decorate {
        doc: u64,
        page: usize,
        epoch: Option<(Arc<AtomicU64>, u64)>,
    },
    /// Page 1 as a PNG this wide, for the project library.
    Png {
        doc: u64,
        width: f32,
    },
    /// Evicts a closed viewer's parsed `Pdf`, `RenderCache`, and cached bytes from worker threads.
    Unload(u64),
}

pub enum Done {
    Loaded {
        doc: u64,
        result: Result<(Vec<Vec2>, Vec<OutlineNode>), String>,
    },
    Rendered {
        doc: u64,
        page: usize,
        scale: f32,
        dark: bool,
        thumb: bool,
        image: ColorImage,
    },
    Decorated {
        doc: u64,
        page: usize,
        glyphs: Vec<Glyph>,
        links: Vec<Link>,
    },
    Png {
        doc: u64,
        png: Vec<u8>,
    },
}

/// One bounded pool for every viewer; each worker owns at most one parsed document.
fn workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 3))
}

/// Document id: its viewer, where answers go, the viewer's egui context, and whether it has
/// loaded. A viewer's loaded document stays served until the next one loads, so a PDF that fails
/// to parse changes nothing.
type Routes = Arc<std::sync::Mutex<HashMap<u64, (u64, Sender<Done>, egui::Context, bool)>>>;

struct Pool {
    tx: Vec<Sender<Job>>,
    routes: Routes,
    next_owner: AtomicU64,
    next_doc: AtomicU64,
}

fn pool() -> &'static Pool {
    static POOL: std::sync::OnceLock<&'static Pool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let routes = Routes::default();
        let tx = (0..workers())
            .map(|n| {
                let (tx, jobs) = channel();
                let routes = routes.clone();
                std::thread::Builder::new()
                    .name(format!("pdf-{n}"))
                    .spawn(move || run(jobs, routes))
                    .expect("the PDF thread starts");
                tx
            })
            .collect();
        Box::leak(Box::new(Pool {
            tx,
            routes,
            next_owner: AtomicU64::new(1),
            next_doc: AtomicU64::new(1),
        }))
    })
}

pub struct Engine {
    pool: &'static Pool,
    owner: u64,
    ctx: egui::Context,
    done: Sender<Done>,
    pub rx: Receiver<Done>,
    /// Render jobs with an older epoch are skipped.
    pub epoch: Arc<AtomicU64>,
    /// Non-search decorate jobs with an older epoch are skipped during fast scrolling.
    pub deco_epoch: Arc<AtomicU64>,
    /// Thumbnail render jobs with an older epoch are skipped once the thumbnail panel closes.
    pub thumb_epoch: Arc<AtomicU64>,
}

impl Engine {
    pub fn new(ctx: egui::Context) -> Self {
        let pool = pool();
        let (done, rx) = channel();
        Self {
            pool,
            owner: pool.next_owner.fetch_add(1, Ordering::Relaxed),
            ctx,
            done,
            rx,
            epoch: Arc::new(AtomicU64::new(0)),
            deco_epoch: Arc::new(AtomicU64::new(0)),
            thumb_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn next_doc(&self) -> u64 {
        self.pool.next_doc.fetch_add(1, Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn done_sender(&self) -> Sender<Done> {
        self.done.clone()
    }

    pub fn send(&self, job: Job) {
        let page = match &job {
            Job::Load { doc, .. } => {
                let mut routes = self.pool.routes.lock().unwrap_or_else(|e| e.into_inner());
                routes.retain(|_, (owner, _, _, loaded)| *owner != self.owner || *loaded);
                routes.insert(
                    *doc,
                    (self.owner, self.done.clone(), self.ctx.clone(), false),
                );
                drop(routes);
                for tx in &self.pool.tx {
                    let _ = tx.send(job.clone());
                }
                return;
            }
            Job::Unload(_) => {
                for tx in &self.pool.tx {
                    let _ = tx.send(job.clone());
                }
                return;
            }
            Job::Render { page, .. } | Job::Decorate { page, .. } => *page,
            Job::Png { .. } => 0,
        };
        let _ = self.pool.tx[page % self.pool.tx.len()].send(job);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.pool
            .routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, (owner, _, _, _)| *owner != self.owner);
        for tx in &self.pool.tx {
            let _ = tx.send(Job::Unload(self.owner));
        }
    }
}

/// One worker. Whichever worker finishes parsing a document first reports the load (the route's
/// `loaded` flag is a shared test-and-set), so a busy worker 0 can't delay a new PDF's display.
fn run(jobs: Receiver<Job>, routes: Routes) {
    let send = |d: Done| {
        let doc = match &d {
            Done::Loaded { doc, .. }
            | Done::Rendered { doc, .. }
            | Done::Decorated { doc, .. }
            | Done::Png { doc, .. } => *doc,
        };
        let mut routes = routes.lock().unwrap_or_else(|e| e.into_inner());
        let dest = routes
            .get(&doc)
            .map(|(_, tx, ctx, _)| (tx.clone(), ctx.clone()));
        if let Done::Loaded { result, .. } = &d {
            if result.is_err() {
                routes.remove(&doc);
            } else if let Some(r) = routes.get_mut(&doc) {
                r.3 = true;
                let owner = r.0;
                // The viewer has moved on to this document: its older ones are done with.
                routes.retain(|id, (o, _, _, loaded)| !(*o == owner && *loaded && *id < doc));
            }
        }
        drop(routes);
        if let Some((tx, ctx)) = dest {
            let _ = tx.send(d);
            ctx.request_repaint();
        }
    };
    let is_stale_epoch = |epoch: &Option<(Arc<AtomicU64>, u64)>| {
        epoch
            .as_ref()
            .is_some_and(|(cur, expected)| *expected != cur.load(Ordering::Relaxed))
    };
    let active_docs = || -> std::collections::HashSet<u64> {
        routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .copied()
            .collect()
    };
    let mut queue: VecDeque<Job> = VecDeque::new();
    let mut documents = HashMap::new();
    loop {
        // Wait for a document.
        let (doc, bytes) = loop {
            let job = match queue.pop_front() {
                Some(j) => j,
                None => match jobs.recv() {
                    Ok(j) => j,
                    Err(_) => return,
                },
            };
            let active = |doc: &u64| {
                routes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(doc)
            };
            match job {
                Job::Load { doc, bytes } => {
                    if active(&doc) {
                        documents.insert(doc, bytes.clone());
                        break (doc, bytes);
                    }
                }
                Job::Unload(owner) => {
                    let _ = owner;
                    let live = active_docs();
                    documents.retain(|doc, _| live.contains(doc));
                }
                // Between documents (a load came, for a viewer that has moved on since): a job
                // for a document this worker has must not be lost, or its page stays blank.
                Job::Render { doc, ref epoch, .. } | Job::Decorate { doc, ref epoch, .. } => {
                    if !is_stale_epoch(epoch)
                        && active(&doc)
                        && let Some(bytes) = documents.get(&doc).cloned()
                    {
                        queue.push_front(job);
                        queue.push_front(Job::Load { doc, bytes });
                    }
                }
                Job::Png { doc, .. } => {
                    if active(&doc)
                        && let Some(bytes) = documents.get(&doc).cloned()
                    {
                        queue.push_front(job);
                        queue.push_front(Job::Load { doc, bytes });
                    }
                }
            }
        };
        let active = active_docs();
        documents.retain(|doc, _| active.contains(doc));
        // Whichever worker got here first reports the load; later ones just serve jobs.
        let announce = {
            let mut routes = routes.lock().unwrap_or_else(|e| e.into_inner());
            match routes.get_mut(&doc) {
                Some(r) if !r.3 => {
                    r.3 = true;
                    true
                }
                _ => false,
            }
        };
        let pdf = match guard(|| Pdf::new(bytes.clone())) {
            Some(Ok(p)) => p,
            Some(Err(e)) => {
                if announce {
                    send(Done::Loaded {
                        doc,
                        result: Err(format!("This PDF could not be read ({e:?}).")),
                    });
                }
                continue;
            }
            None => {
                if announce {
                    send(Done::Loaded {
                        doc,
                        result: Err("This PDF could not be read.".into()),
                    });
                }
                continue;
            }
        };
        // The page tree is parsed lazily, here: guard it like every other hayro call, or a panic
        // ends this worker and the document spins forever.
        let Some((pages, index, sizes)) = guard(|| {
            let pages = pdf.pages();
            let index: HashMap<(u32, i32), usize> = pages
                .iter()
                .enumerate()
                .filter_map(|(i, p)| {
                    p.raw()
                        .obj_id()
                        .map(|id| ((id.obj_number, id.gen_number), i))
                })
                .collect();
            let sizes: Vec<Vec2> = pages
                .iter()
                .map(|p| {
                    let (w, h) = p.render_dimensions();
                    let w = if w.is_finite() && w > 0.0 { w } else { 1.0 };
                    let h = if h.is_finite() && h > 0.0 { h } else { 1.0 };
                    vec2(w, h)
                })
                .collect();
            (pages, index, sizes)
        }) else {
            if announce {
                send(Done::Loaded {
                    doc,
                    result: Err("This PDF could not be read.".into()),
                });
            }
            continue;
        };
        let dests = Dests {
            pdf: &pdf,
            index: &index,
        };
        if announce {
            let outline = guard(|| dests.outline()).unwrap_or_default();
            send(Done::Loaded {
                doc,
                result: Ok((sizes.clone(), outline)),
            });
        }

        let cache = RenderCache::new();
        let settings = InterpreterSettings::default();
        // Serve jobs for this document until another one loads.
        loop {
            if queue.is_empty() {
                match jobs.recv() {
                    Ok(j) => queue.push_back(j),
                    Err(_) => return,
                }
            }
            while let Ok(j) = jobs.try_recv() {
                queue.push_back(j);
            }
            // Loads and renders first: text layers can wait (a search asks for one per page).
            let at = queue
                .iter()
                .position(|j| !matches!(j, Job::Decorate { .. }))
                .unwrap_or(0);
            let Some(job) = queue.remove(at) else {
                continue;
            };
            let other_doc = match &job {
                Job::Render { doc: d, epoch, .. } | Job::Decorate { doc: d, epoch, .. } => {
                    if is_stale_epoch(epoch) {
                        continue;
                    }
                    (*d != doc).then_some(*d)
                }
                Job::Png { doc: d, .. } => (*d != doc).then_some(*d),
                Job::Load { .. } | Job::Unload(_) => None,
            };
            if let Some(d) = other_doc {
                let Some(bytes) = documents.get(&d).cloned() else {
                    continue;
                };
                queue.push_front(job);
                queue.push_front(Job::Load { doc: d, bytes });
                break;
            }
            match job {
                Job::Load { doc, bytes } => {
                    queue.push_front(Job::Load { doc, bytes });
                    break;
                }
                Job::Unload(_) => {
                    let live = active_docs();
                    documents.retain(|d, _| live.contains(d));
                    queue.retain(|j| match j {
                        Job::Load { doc: d, .. }
                        | Job::Render { doc: d, .. }
                        | Job::Decorate { doc: d, .. }
                        | Job::Png { doc: d, .. } => live.contains(d),
                        Job::Unload(_) => true,
                    });
                    if !live.contains(&doc) {
                        break;
                    }
                }
                Job::Render {
                    doc: _,
                    page,
                    scale,
                    dark,
                    epoch: e,
                    thumb,
                } => {
                    if is_stale_epoch(&e) {
                        continue;
                    }
                    let Some(pg) = pages.get(page) else { continue };
                    // A page hayro can't draw stays blank rather than taking the app down.
                    let image = guard(|| draw(pg, &cache, &settings, scale, dark))
                        .unwrap_or_else(|| blank(sizes[page], scale));
                    send(Done::Rendered {
                        doc,
                        page,
                        scale,
                        dark,
                        thumb,
                        image,
                    });
                }
                Job::Decorate {
                    doc: d,
                    page,
                    epoch: e,
                } => {
                    if d != doc || is_stale_epoch(&e) {
                        continue;
                    }
                    let Some(pg) = pages.get(page) else { continue };
                    let (g, l) = guard(|| (glyphs(pg), dests.links(pg))).unwrap_or_default();
                    send(Done::Decorated {
                        doc,
                        page,
                        glyphs: g,
                        links: l,
                    });
                }
                Job::Png { doc: d, width } => {
                    if d != doc {
                        continue;
                    }
                    let (Some(pg), Some(size)) = (pages.first(), sizes.first()) else {
                        continue;
                    };
                    let Some(img) =
                        guard(|| draw(pg, &cache, &settings, width / size.x.max(1.0), false))
                    else {
                        continue;
                    };
                    let mut png = Vec::new();
                    let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                    if image::write_buffer_with_format(
                        &mut std::io::Cursor::new(&mut png),
                        &rgba,
                        img.size[0] as u32,
                        img.size[1] as u32,
                        image::ExtendedColorType::Rgba8,
                        image::ImageFormat::Png,
                    )
                    .is_ok()
                    {
                        send(Done::Png { doc, png });
                    }
                }
            }
        }
    }
}

/// Runs `f`, turning a panic inside hayro into None: a broken PDF must not end the app (and
/// lose unsaved edits).
fn guard<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

fn blank(page: Vec2, scale: f32) -> ColorImage {
    let (w, h) = (page.x, page.y);
    let size = match fit(w, h, scale) {
        Some(s) => [(w * s) as usize, (h * s) as usize],
        None => [1, 1],
    };
    ColorImage::filled(size, egui::Color32::WHITE)
}

/// Most pixels a page image may have; bigger zooms are drawn smaller and stretched, like the
/// canvas cap in PdfView.svelte.
const MAX_PIXELS: f32 = 16e6;
/// Longest side a texture may have (wgpu's default limit): egui refuses bigger ones.
const MAX_SIDE: f32 = 8192.0;

/// The scale to draw a `w` × `h` page at, near `scale` but within both caps. No floor: a page
/// declared absurdly large is drawn tiny, never allocated at full size. None when the page's
/// size is no size at all (zero, not finite) or comes out under a pixel.
fn fit(w: f32, h: f32, scale: f32) -> Option<f32> {
    if !(w.is_finite() && h.is_finite() && scale.is_finite() && w > 0.0 && h > 0.0 && scale > 0.0) {
        return None;
    }
    let k = (MAX_PIXELS / (w * h * scale * scale))
        .sqrt()
        .min(MAX_SIDE / (w * scale))
        .min(MAX_SIDE / (h * scale))
        .min(1.0);
    let mut s = scale * k;
    if !s.is_finite() {
        return None;
    }
    // Step down by ULPs if f32 rounding nudged `w * s` or `h * s` past `MAX_SIDE` (`BUG-212`).
    while s > 0.0 && ((w * s).ceil() > MAX_SIDE || (h * s).ceil() > MAX_SIDE) {
        s = s.next_down();
    }
    (s > 0.0 && w * s >= 1.0 && h * s >= 1.0).then_some(s)
}

fn draw<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    settings: &InterpreterSettings,
    scale: f32,
    dark: bool,
) -> ColorImage {
    let (w, h) = page.render_dimensions();
    let Some(s) = fit(w, h, scale) else {
        return blank(vec2(w, h), scale);
    };
    let pix = PixmapSettings {
        x_scale: s,
        y_scale: s,
        bg_color: WHITE,
    };
    let mut pixmap = render(page, cache, settings, &RenderSettings::default(), &pix);
    let size = [pixmap.width() as usize, pixmap.height() as usize];
    if dark {
        darken(pixmap.data_as_u8_slice_mut());
    }
    ColorImage::from_rgba_premultiplied(size, pixmap.data_as_u8_slice())
}

/// `filter: invert(0.92) hue-rotate(180deg)`, the dark-pages look of the web app, per pixel.
fn darken(rgba: &mut [u8]) {
    // A page is long runs of one colour (paper, ink): each run is worked out once.
    let mut last: Option<([u8; 4], [u8; 4])> = None;
    for px in rgba.as_chunks_mut::<4>().0 {
        let out = match last {
            Some((from, to)) if from == *px => to,
            _ => {
                let to = dark_pixel(*px);
                last = Some((*px, to));
                to
            }
        };
        *px = out;
    }
}

fn dark_pixel(px: [u8; 4]) -> [u8; 4] {
    // hue-rotate(180deg) as the CSS filter spec defines it.
    const M: [[f32; 3]; 3] = [
        [-0.574, 1.43, 0.144],
        [0.426, 0.43, 0.144],
        [0.426, 1.43, -0.856],
    ];
    let a = px[3] as f32 / 255.0;
    if a == 0.0 {
        return px;
    }
    // Un-premultiply, invert(0.92), rotate, premultiply again.
    let c: [f32; 3] = std::array::from_fn(|i| {
        let v = px[i] as f32 / 255.0 / a;
        0.92 - 0.84 * v
    });
    let mut out = px;
    for (i, row) in M.iter().enumerate() {
        let v = (row[0] * c[0] + row[1] * c[1] + row[2] * c[2]).clamp(0.0, 1.0);
        out[i] = (v * a * 255.0).round() as u8;
    }
    out
}

/// Maps PDF user space of a page to points from its top-left corner.
fn to_view(page: &Page<'_>) -> Affine {
    page.initial_transform(true).to_kurbo()
}

fn rect_of(a: Affine, r: hayro::kurbo::Rect) -> Rect {
    let b = a.transform_rect_bbox(r);
    Rect::from_min_max(
        pos2(b.x0 as f32, b.y0 as f32),
        pos2(b.x1 as f32, b.y1 as f32),
    )
}

const DIACRITICS: [char; 8] = ['˘', 'ˇ', 'ˆ', '˙', '˝', '˛', '˚', '˜'];
const PDF_DOC_SPECIAL: [char; 33] = [
    '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’', '‚', '™',
    'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š', 'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž', '\u{fffd}', '€',
];

/// Text strings: UTF-16BE with a BOM, else PDFDocEncoding.
fn decode_text(b: &[u8]) -> String {
    if b.starts_with(&[0xfe, 0xff]) {
        let units: Vec<u16> = b[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        b.iter()
            .map(|&c| match c {
                0x7f | 0x9f | 0xad => '\u{fffd}',
                0x18..=0x1f => DIACRITICS[usize::from(c - 0x18)],
                0x80..=0xa0 => PDF_DOC_SPECIAL[usize::from(c - 0x80)],
                _ => c as char,
            })
            .collect()
    }
}

/// Resolves destinations, links and bookmarks against the page list.
struct Dests<'a> {
    pdf: &'a Pdf,
    index: &'a HashMap<(u32, i32), usize>,
}

impl Dests<'_> {
    fn catalog(&self) -> Option<Dict<'_>> {
        self.pdf.xref().get(self.pdf.xref().root_id())
    }

    /// An explicit destination `[page /XYZ left top zoom]` (or `/FitH top`, …), a named one, or a
    /// dictionary holding one under `/D`.
    fn target(&self, obj: Object<'_>, depth: usize) -> Option<Target> {
        if depth > 8 {
            return None;
        }
        match obj {
            Object::Array(a) => self.explicit(&a),
            Object::Name(n) => self.named(n.as_str().as_bytes(), depth),
            Object::String(s) => self.named(s.as_bytes(), depth),
            Object::Dict(d) => self.target(d.get::<Object>(b"D")?, depth + 1),
            _ => None,
        }
    }

    fn explicit(&self, a: &Array<'_>) -> Option<Target> {
        let items: Vec<Object> = a.iter::<Object>().collect();
        let index = match items.first()? {
            Object::Dict(d) => {
                let id = d.obj_id()?;
                *self.index.get(&(id.obj_number, id.gen_number))?
            }
            Object::Number(n) => n.as_i64().max(0) as usize,
            _ => return None,
        };
        let num = |i: usize| match items.get(i) {
            Some(Object::Number(n)) => Some(n.as_f64()),
            _ => None,
        };
        let kind = match items.get(1) {
            Some(Object::Name(n)) => n.as_str().to_owned(),
            _ => String::new(),
        };
        let y = match kind.as_str() {
            "XYZ" => num(3),
            "FitH" | "FitBH" => num(2),
            _ => None,
        };
        let pages = self.pdf.pages();
        let top = y.and_then(|y| {
            let p = to_view(pages.get(index)?) * Point::new(0.0, y);
            Some(p.y as f32)
        });
        Some(Target::Page { index, top })
    }

    /// Named destinations: the catalog's `/Dests` dictionary, or the `/Names /Dests` name tree.
    fn named(&self, name: &[u8], depth: usize) -> Option<Target> {
        let cat = self.catalog()?;
        if let Some(d) = cat.get::<Dict>(b"Dests")
            && let Some(o) = d.get::<Object>(name)
        {
            return self.target(o, depth + 1);
        }
        let tree = cat.get::<Dict>(b"Names")?.get::<Dict>(b"Dests")?;
        self.target(lookup(tree, name, 0)?, depth + 1)
    }

    fn outline(&self) -> Vec<OutlineNode> {
        let Some(first) = self
            .catalog()
            .and_then(|c| c.get::<Dict>(b"Outlines"))
            .and_then(|o| o.get::<Dict>(b"First"))
        else {
            return Vec::new();
        };
        let mut budget = 10_000;
        self.siblings(first, 0, &mut budget)
    }

    fn siblings(&self, first: Dict<'_>, depth: usize, budget: &mut usize) -> Vec<OutlineNode> {
        let mut out = Vec::new();
        let mut cur = Some(first);
        while let Some(it) = cur {
            if *budget == 0 || depth > 32 {
                break;
            }
            *budget -= 1;
            let title = it
                .get::<PdfString>(b"Title")
                .map(|s| decode_text(s.as_bytes()))
                .unwrap_or_default();
            let target = self.action_target(&it);
            let children = it
                .get::<Dict>(b"First")
                .map(|c| self.siblings(c, depth + 1, budget))
                .unwrap_or_default();
            out.push(OutlineNode {
                title,
                target,
                children,
            });
            cur = it.get::<Dict>(b"Next");
        }
        out
    }

    /// `/Dest`, or an action `/A` that goes to a destination or opens a URL.
    fn action_target(&self, d: &Dict<'_>) -> Option<Target> {
        if let Some(o) = d.get::<Object>(b"Dest") {
            return self.target(o, 0);
        }
        let a = d.get::<Dict>(b"A")?;
        match a.get::<Name>(b"S")?.as_str() {
            "GoTo" => self.target(a.get::<Object>(b"D")?, 0),
            "URI" => Some(Target::Url(decode_text(
                a.get::<PdfString>(b"URI")?.as_bytes(),
            ))),
            _ => None,
        }
    }

    fn links(&self, page: &Page<'_>) -> Vec<Link> {
        let Some(annots) = page.raw().get::<Array>(b"Annots") else {
            return Vec::new();
        };
        let t = to_view(page);
        annots
            .iter::<Dict>()
            .filter(|a| {
                a.get::<Name>(b"Subtype")
                    .is_some_and(|s| s.as_str() == "Link")
            })
            .filter_map(|a| {
                let r = a.get::<PdfRect>(b"Rect")?;
                let target = self.action_target(&a)?;
                Some(Link {
                    rect: rect_of(t, hayro::kurbo::Rect::new(r.x0, r.y0, r.x1, r.y1)),
                    target,
                })
            })
            .collect()
    }
}

/// Finds `key` in a name tree (`/Names [key value …]` leaves under `/Kids`).
fn lookup<'a>(node: Dict<'a>, key: &[u8], depth: usize) -> Option<Object<'a>> {
    if depth > 32 {
        return None;
    }
    if let Some(names) = node.get::<Array>(b"Names") {
        let items: Vec<Object> = names.iter::<Object>().collect();
        for pair in items.chunks(2) {
            if let [Object::String(k), v] = pair
                && k.as_bytes() == key
            {
                return Some(v.clone());
            }
        }
    }
    let kids = node.get::<Array>(b"Kids")?;
    for kid in kids.iter::<Dict>() {
        // Each kid says which keys it covers; skip the others.
        if let Some(limits) = kid.get::<Array>(b"Limits") {
            let l: Vec<PdfString> = limits.iter::<PdfString>().collect();
            if let [lo, hi] = l.as_slice()
                && (key < lo.as_bytes() || key > hi.as_bytes())
            {
                continue;
            }
        }
        if let Some(v) = lookup(kid, key, depth + 1) {
            return Some(v);
        }
    }
    None
}

/// Collects each glyph's text and em box; draws nothing.
struct TextDevice {
    glyphs: Vec<Glyph>,
}

impl<'a> Device<'a> for TextDevice {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for g in run.glyphs() {
            let text = match (g.as_unicode(), &**g) {
                (Some(hayro::hayro_interpret::hayro_cmap::BfString::Char(c)), _) => c.to_string(),
                (Some(hayro::hayro_interpret::hayro_cmap::BfString::String(s)), _) => s,
                (None, HGlyph::Type3(t)) => match tex_bitmap_text(t.char_code()) {
                    Some(s) => s.to_owned(),
                    None => continue,
                },
                (None, _) => continue,
            };
            let ts: Affine = props.transform * g.transform();
            // The em box from the advance, as a text layer selects it; ink boxes leave gaps.
            let bbox = match &**g {
                HGlyph::Outline(o) => {
                    // Only build the outline when the font gives no advance width.
                    let adv = o
                        .advance_width()
                        .map_or_else(|| o.outline().bounding_box().x1, f64::from);
                    hayro::kurbo::Rect::new(0.0, -200.0, adv, 800.0)
                }
                HGlyph::Type3(t) => hayro::kurbo::Rect::new(
                    0.0,
                    -200.0,
                    f64::from(t.advance_width().unwrap_or(0.0)),
                    800.0,
                ),
            };
            self.glyphs.push(Glyph {
                text,
                rect: rect_of(ts, bbox),
            });
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// The text of a glyph in a bitmap (Type 3) font that has no `ToUnicode` map, from its code:
/// TeX's bitmap fonts (MiKTeX without cm-super, say) name their glyphs `a65` and so on, so the
/// code is all there is. Printable codes are ASCII; TeX's ligatures sit at 11-15 (OT1) and 27-31 (T1).
/// shortcut: other Type 3 fonts without a map get the same reading; tell them apart if one turns up.
fn tex_bitmap_text(code: u32) -> Option<&'static str> {
    const LIGATURES: [&str; 5] = ["ff", "fi", "fl", "ffi", "ffl"];
    match code {
        11..=15 => Some(LIGATURES[code as usize - 11]),
        27..=31 => Some(LIGATURES[code as usize - 27]),
        0x21..=0x7e => {
            const ASCII: &str = concat!(
                "!\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ",
                "[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~"
            );
            let i = code as usize - 0x21;
            Some(&ASCII[i..i + 1])
        }
        _ => None,
    }
}

fn glyphs(page: &Page<'_>) -> Vec<Glyph> {
    let cache = InterpreterCache::new();
    let (w, h) = page.render_dimensions();
    let mut ctx = Context::new(
        to_view(page),
        hayro::kurbo::Rect::new(0.0, 0.0, w as f64, h as f64),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut dev = TextDevice { glyphs: Vec::new() };
    interpret_page(page, &mut ctx, &mut dev);
    dev.glyphs
}

/// Page text with spaces and line breaks inferred from the gaps between glyphs, and for every
/// char of it the glyph it came from (None for an inferred space). Rejoins hyphenated line breaks
/// (e.g. `algo-\nrithm`) so copying and searching find the full word.
pub fn page_text(glyphs: &[Glyph]) -> (String, Vec<Option<usize>>) {
    #[cfg(test)]
    PDF_PAGE_TEXT_CALLS.with(|c| c.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let mut s = String::new();
    let mut map = Vec::new();
    let mut prev: Option<Rect> = None;
    for (i, g) in glyphs.iter().enumerate() {
        let r = g.rect;
        if let Some(p) = prev {
            let line_h = p.height().max(r.height()).max(1.0);
            let line_break = (r.center().y - p.center().y).abs() > line_h * 0.6;
            if line_break {
                let next_lower = g.text.chars().next().is_some_and(char::is_lowercase);
                let ends_hyphen = s.ends_with(['-', '\u{00ad}', '\u{2010}'])
                    && s.chars().rev().nth(1).is_some_and(char::is_alphabetic);
                if next_lower && ends_hyphen {
                    s.pop();
                    map.pop();
                } else {
                    // pdf.js joins items on a line break with a space too (hasEOL).
                    s.push(' ');
                    map.push(None);
                }
            } else if r.left() - p.right() > line_h * 0.12 {
                s.push(' ');
                map.push(None);
            }
        }
        for c in g.text.chars() {
            s.push(c);
            map.push(Some(i));
        }
        prev = Some(r);
    }
    (s, map)
}

#[cfg(test)]
pub(crate) fn text_of_pdf(bytes: Vec<u8>) -> String {
    let pdf = Pdf::new(bytes).unwrap();
    page_text(&glyphs(&pdf.pages()[0])).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_images_stay_within_both_caps() {
        for (w, h, scale) in [
            (595.0, 842.0, 2.0),
            (1e-6, 1e9, 1.0),
            (1e9, 1e9, 8.0),
            (14400.0, 40.0, 4.0),
        ] {
            if let Some(s) = fit(w, h, scale) {
                assert!(
                    w * s <= MAX_SIDE + 1.0 && h * s <= MAX_SIDE + 1.0,
                    "{w}x{h}"
                );
                assert!(w * h * s * s <= MAX_PIXELS * 1.01, "{w}x{h}");
            }
        }
        assert!(fit(0.0, 842.0, 1.0).is_none());
        assert!(fit(f32::NAN, 842.0, 1.0).is_none());
        assert!(fit(f32::INFINITY, 842.0, 1.0).is_none());
        let s = fit(595.0, 842.0, 2.0).unwrap();
        assert_eq!(s, 2.0, "an ordinary page keeps its zoom");
    }

    fn g(t: &str, x: f32, y: f32) -> Glyph {
        Glyph {
            text: t.into(),
            rect: Rect::from_min_size(pos2(x, y), vec2(5.0, 10.0)),
        }
    }

    /// Timing for a PDF of one's own: `LEMMATA_PDF=x.pdf cargo test -p lemmata-app -- --ignored --nocapture pdf_timing`
    #[test]
    #[ignore]
    fn pdf_timing() {
        let Some(path) = std::env::var_os("LEMMATA_PDF") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let t = std::time::Instant::now();
        let pdf = Pdf::new(bytes).unwrap();
        let pages = pdf.pages();
        eprintln!("load {:?}", t.elapsed());
        let (cache, settings) = (RenderCache::new(), InterpreterSettings::default());
        for scale in [2.0f32, 4.0] {
            let t = std::time::Instant::now();
            for pg in pages.iter() {
                draw(pg, &cache, &settings, scale, false);
            }
            eprintln!(
                "scale {scale}: {:?} per page",
                t.elapsed() / pages.len() as u32
            );
        }
        let t = std::time::Instant::now();
        for pg in pages.iter() {
            glyphs(pg);
        }
        eprintln!("text layer {:?} per page", t.elapsed() / pages.len() as u32);
        let (text, _) = page_text(&glyphs(&pages[0]));
        eprintln!(
            "page 1 text: {:?}",
            text.chars().take(300).collect::<String>()
        );
        // Up to four pages after a rebuild, through the workers.
        let e = Engine::new(egui::Context::default());
        let bytes = Arc::new(std::fs::read(std::env::var_os("LEMMATA_PDF").unwrap()).unwrap());
        e.send(Job::Load { doc: 1, bytes });
        let t = std::time::Instant::now();
        let n = pages.len().min(4);
        for page in 0..n {
            e.send(Job::Render {
                doc: 1,
                page,
                scale: 2.0,
                dark: false,
                epoch: None,
                thumb: false,
            });
        }
        let mut drawn = 0;
        while drawn < n {
            if let Done::Rendered { .. } = e.rx.recv().unwrap() {
                drawn += 1;
            }
        }
        eprintln!("{n} pages with {} workers: {:?}", workers(), t.elapsed());
    }

    #[test]
    fn every_viewer_loads_and_renders_its_document() {
        let one = Engine::new(egui::Context::default());
        let two = Engine::new(egui::Context::default());
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let mut expected = Vec::new();
        for _ in 0..1 {
            let a = one.next_doc();
            let b = two.next_doc();
            one.send(Job::Load {
                doc: a,
                bytes: bytes.clone(),
            });
            two.send(Job::Load {
                doc: b,
                bytes: bytes.clone(),
            });
            expected.push((a, b));
        }
        let expected: std::collections::HashSet<u64> =
            expected.into_iter().flat_map(|(a, b)| [a, b]).collect();
        let mut loaded = std::collections::HashSet::new();
        let mut rendered = std::collections::HashSet::new();
        let start = std::time::Instant::now();
        while rendered.len() < expected.len() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(30),
                "loaded {loaded:?}, rendered {rendered:?}, expected {expected:?}"
            );
            for engine in [&one, &two] {
                while let Ok(answer) = engine.rx.try_recv() {
                    match answer {
                        Done::Loaded { doc, result: Ok(_) }
                            if expected.contains(&doc) && loaded.insert(doc) =>
                        {
                            engine.send(Job::Render {
                                doc,
                                page: 0,
                                scale: 1.0,
                                dark: false,
                                epoch: None,
                                thumb: false,
                            });
                        }
                        Done::Rendered { doc, .. } => {
                            rendered.insert(doc);
                        }
                        _ => {}
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// A load for a viewer that moved on at once sends a worker back to waiting for a document;
    /// a render asked for meanwhile, for the document it had, still gets drawn.
    #[test]
    fn a_render_between_documents_is_not_lost() {
        let one = Engine::new(egui::Context::default());
        let two = Engine::new(egui::Context::default());
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let a = one.next_doc();
        one.send(Job::Load {
            doc: a,
            bytes: bytes.clone(),
        });
        let wait = |e: &Engine, what: &str, f: &dyn Fn(&Done) -> bool| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                assert!(std::time::Instant::now() < until, "no {what}");
                if let Ok(d) = e.rx.recv_timeout(std::time::Duration::from_millis(50))
                    && f(&d)
                {
                    return;
                }
            }
        };
        wait(
            &one,
            "load",
            &|d| matches!(d, Done::Loaded { doc, .. } if *doc == a),
        );
        // Another viewer loads twice, the first at once superseded; then one asks for its page.
        for _ in 0..2 {
            let b = two.next_doc();
            two.send(Job::Load {
                doc: b,
                bytes: bytes.clone(),
            });
        }
        one.send(Job::Render {
            doc: a,
            page: 0,
            scale: 0.5,
            dark: false,
            epoch: None,
            thumb: false,
        });
        wait(
            &one,
            "render",
            &|d| matches!(d, Done::Rendered { doc, .. } if *doc == a),
        );
    }

    fn wait_for(e: &Engine, what: &str, f: &dyn Fn(&Done) -> bool) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            assert!(std::time::Instant::now() < until, "no {what}");
            if let Ok(d) = e.rx.recv_timeout(std::time::Duration::from_millis(50))
                && f(&d)
            {
                return;
            }
        }
    }

    fn render(doc: u64) -> Job {
        Job::Render {
            doc,
            page: 0,
            scale: 0.5,
            dark: false,
            epoch: None,
            thumb: false,
        }
    }

    /// A build that wrote a broken PDF: the page on screen keeps rendering, links and all.
    #[test]
    fn a_pdf_that_fails_to_load_leaves_the_old_one_working() {
        let e = Engine::new(egui::Context::default());
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let (a, b) = (e.next_doc(), e.next_doc());
        e.send(Job::Load { doc: a, bytes });
        wait_for(
            &e,
            "load",
            &|d| matches!(d, Done::Loaded { doc, result: Ok(_) } if *doc == a),
        );
        e.send(Job::Load {
            doc: b,
            bytes: Arc::new(vec![0]),
        });
        wait_for(
            &e,
            "the failure",
            &|d| matches!(d, Done::Loaded { doc, result: Err(_) } if *doc == b),
        );
        e.send(render(a));
        wait_for(
            &e,
            "a render of the old document",
            &|d| matches!(d, Done::Rendered { doc, .. } if *doc == a),
        );
    }

    #[test]
    fn a_render_does_not_wait_for_queued_text_layers() {
        let e = Engine::new(egui::Context::default());
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let a = e.next_doc();
        e.send(Job::Load { doc: a, bytes });
        wait_for(
            &e,
            "load",
            &|d| matches!(d, Done::Loaded { doc, result: Ok(_) } if *doc == a),
        );
        for _ in 0..200 {
            e.send(Job::Decorate {
                doc: a,
                page: 0,
                epoch: None,
            });
        }
        e.send(render(a));
        let decorated = std::cell::Cell::new(0);
        wait_for(&e, "the render", &|d| {
            decorated.set(decorated.get() + matches!(d, Done::Decorated { .. }) as usize);
            matches!(d, Done::Rendered { doc, .. } if *doc == a)
        });
        assert!(
            decorated.get() < 200,
            "{} text layers came first",
            decorated.get()
        );
    }

    #[test]
    fn superseded_pdf_routes_are_retired_per_viewer() {
        let one = Engine::new(egui::Context::default());
        let two = Engine::new(egui::Context::default());
        for _ in 0..50 {
            let doc = one.next_doc();
            one.send(Job::Load {
                doc,
                bytes: Arc::new(vec![0]),
            });
        }
        let other = two.next_doc();
        two.send(Job::Load {
            doc: other,
            bytes: Arc::new(vec![0]),
        });
        // The pool retires a viewer's superseded routes as its workers finish the loads;
        // they run in the background, so wait for the invariant instead of racing them.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let (one_routes, two_routes) = {
                let routes = one.pool.routes.lock().unwrap();
                (
                    routes
                        .values()
                        .filter(|(owner, ..)| *owner == one.owner)
                        .count(),
                    routes
                        .values()
                        .filter(|(owner, ..)| *owner == two.owner)
                        .count(),
                )
            };
            if one_routes <= 1 && two_routes <= 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "superseded routes were not retired: {one_routes} for one, {two_routes} for two"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn decodes_pdf_doc_encoding_and_utf16() {
        let diacritics: Vec<u8> = (0x18..=0x1f).collect();
        assert_eq!(decode_text(&diacritics), "˘ˇˆ˙˝˛˚˜");
        let special: Vec<u8> = (0x80..=0xa0).collect();
        assert_eq!(
            decode_text(&special),
            "•†‡…—–ƒ⁄‹›−‰„“”‘’‚™ﬁﬂŁŒŠŸŽıłœšž\u{fffd}€"
        );
        assert_eq!(decode_text(&[0x7f, 0x9f, 0xad]), "\u{fffd}\u{fffd}\u{fffd}");
        assert_eq!(decode_text(&[0xfe, 0xff, 0x00, 0x41]), "A");
    }

    #[test]
    fn tex_bitmap_fonts_read_as_text() {
        assert_eq!(tex_bitmap_text(65), Some("A"));
        assert_eq!(tex_bitmap_text(0x7e), Some("~"));
        assert_eq!(tex_bitmap_text(0x5c), Some("\\"));
        assert_eq!(tex_bitmap_text(12), Some("fi"), "OT1");
        assert_eq!(tex_bitmap_text(28), Some("fi"), "T1");
        assert_eq!(tex_bitmap_text(32), None);
        // A PDF MiKTeX made with bitmap fonts (fontenc T1, no cm-super).
        let pdf =
            Pdf::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec()).unwrap();
        let (text, _) = page_text(&glyphs(&pdf.pages()[0]));
        assert!(text.contains("A Small Article"), "{text}");
        assert!(text.contains("fixture"), "the fi ligature: {text}");
    }

    #[test]
    fn infers_spaces_and_line_breaks() {
        let glyphs = [
            g("a", 0.0, 0.0),
            g("b", 5.0, 0.0),
            g("c", 20.0, 0.0),
            g("d", 0.0, 30.0),
        ];
        let (s, map) = page_text(&glyphs);
        assert_eq!(s, "ab c d");
        assert_eq!(map, [Some(0), Some(1), None, Some(2), None, Some(3)]);
    }

    #[test]
    fn dark_pages_are_the_same_pixel_by_pixel_and_quick() {
        // A page: paper, runs of ink, antialiased edges, transparent bits.
        let mut page = Vec::new();
        for i in 0..1700 * 2200u32 {
            let v = match i % 997 {
                0..900 => [255, 255, 255, 255],
                900..990 => [20, 20, 20, 255],
                n => [n as u8, (n * 7) as u8, 255 - n as u8, (n % 3 * 120) as u8],
            };
            page.extend(v);
        }
        let want: Vec<u8> = page
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&p| dark_pixel(p))
            .collect();
        let start = std::time::Instant::now();
        darken(&mut page);
        let took = start.elapsed();
        assert_eq!(page, want, "identical to working out every pixel");
        eprintln!("darkened a 1700×2200 page in {took:?}");
    }

    #[test]
    fn dark_draw_matches_darkening_the_light_draw() {
        let pdf =
            Pdf::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec()).unwrap();
        let (cache, settings) = (RenderCache::new(), InterpreterSettings::default());
        let page = &pdf.pages()[0];
        let light = draw(page, &cache, &settings, 0.5, false);
        let dark = draw(page, &cache, &settings, 0.5, true);
        let mut want: Vec<u8> = light.pixels.iter().flat_map(|c| c.to_array()).collect();
        darken(&mut want);
        let got: Vec<u8> = dark.pixels.iter().flat_map(|c| c.to_array()).collect();
        assert_eq!(dark.size, light.size);
        assert!(got == want, "dark render is darken() of the light render");
    }

    #[test]
    fn dark_pages_turn_white_to_near_black() {
        let mut px = [255, 255, 255, 255, 0, 0, 0, 255];
        darken(&mut px);
        assert!(px[0] < 30 && px[1] < 30 && px[2] < 30, "{px:?}");
        assert!(px[4] > 220, "{px:?}");
    }

    #[test]
    fn bug172_engine_drop_unloads_pdf_and_releases_bytes_from_workers() {
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let weak = Arc::downgrade(&bytes);
        {
            let e = Engine::new(egui::Context::default());
            let doc = e.next_doc();
            e.send(Job::Load {
                doc,
                bytes: bytes.clone(),
            });
            wait_for(
                &e,
                "load",
                &|d| matches!(d, Done::Loaded { doc: id, result: Ok(_) } if *id == doc),
            );
            e.send(render(doc));
            wait_for(
                &e,
                "render",
                &|d| matches!(d, Done::Rendered { doc: id, .. } if *id == doc),
            );
            drop(bytes);
            assert!(
                weak.strong_count() > 0,
                "worker should hold loaded PDF bytes while Engine is alive"
            );
        }
        // Engine dropped -> Job::Unload must evict Pdf, RenderCache, and cached bytes on all workers.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while weak.strong_count() > 0 {
            assert!(
                std::time::Instant::now() < until,
                "BUG-172: workers retained {} strong refs to closed viewer's PDF bytes",
                weak.strong_count()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn bug175_stale_decorate_epoch_jobs_are_skipped_by_workers() {
        let e = Engine::new(egui::Context::default());
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let a = e.next_doc();
        e.send(Job::Load { doc: a, bytes });
        wait_for(
            &e,
            "load",
            &|d| matches!(d, Done::Loaded { doc, result: Ok(_) } if *doc == a),
        );
        // Bump deco_epoch to 1 before queuing 50 stale epoch-0 decorate jobs.
        e.deco_epoch.store(1, Ordering::Relaxed);
        for _ in 0..50 {
            e.send(Job::Decorate {
                doc: a,
                page: 0,
                epoch: Some((e.deco_epoch.clone(), 0)),
            });
        }
        // Queue one current epoch-1 decorate job as a sentinel on the same worker channel.
        e.send(Job::Decorate {
            doc: a,
            page: 0,
            epoch: Some((e.deco_epoch.clone(), 1)),
        });
        let decorated = std::cell::Cell::new(0usize);
        wait_for(&e, "current decorate", &|d| {
            if matches!(d, Done::Decorated { doc, .. } if *doc == a) {
                decorated.set(decorated.get() + 1);
                true
            } else {
                false
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        while let Ok(d) = e.rx.try_recv() {
            if matches!(d, Done::Decorated { doc, .. } if doc == a) {
                decorated.set(decorated.get() + 1);
            }
        }
        assert_eq!(
            decorated.get(),
            1,
            "BUG-175: all 50 stale-epoch decorate jobs must be skipped"
        );
    }

    #[test]
    fn bug212_fit_never_exceeds_max_side_after_ceil_rounding() {
        // Sweep aspect ratios and scales where `scale * (MAX_SIDE / (side * scale))` rounds up by
        // 1 ULP in f32 so `(side * naive_s).ceil() == 8193.0`, and confirm `fit` keeps both ceiled
        // sides strictly within `MAX_SIDE` (8192).
        let mut saw_naive_overflow = 0usize;
        for side_int in 1..=2_000 {
            let side = side_int as f32 + 0.37;
            for scale in [15.0_f32, 37.3, 100.0, 250.7] {
                for (w, h) in [(side, 10.0_f32), (10.0_f32, side)] {
                    let naive_k = (MAX_PIXELS / (w * h * scale * scale))
                        .sqrt()
                        .min(MAX_SIDE / (w * scale))
                        .min(MAX_SIDE / (h * scale))
                        .min(1.0);
                    let naive_s = scale * naive_k;
                    if (w * naive_s).ceil() > MAX_SIDE || (h * naive_s).ceil() > MAX_SIDE {
                        saw_naive_overflow += 1;
                    }
                    if let Some(s) = fit(w, h, scale) {
                        assert!(
                            (w * s).ceil() <= MAX_SIDE && (h * s).ceil() <= MAX_SIDE,
                            "BUG-212: fit({w}, {h}, {scale}) = {s} ceils to ({}, {}) > {MAX_SIDE}",
                            (w * s).ceil(),
                            (h * s).ceil()
                        );
                    }
                }
            }
        }
        assert!(
            saw_naive_overflow > 0,
            "test sweep must exercise inputs whose naive f32 scale ceils to 8193"
        );
        assert_eq!(fit(0.0, 100.0, 1.0), None);
        assert_eq!(fit(100.0, -5.0, 1.0), None);
        assert_eq!(fit(f32::NAN, 100.0, 1.0), None);
    }
}
