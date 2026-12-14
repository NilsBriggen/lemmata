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
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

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
    Unload,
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

/// One bounded pool for every viewer: any worker serves any document, so a slow page never
/// pins a whole PDF to one thread.
fn workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 3))
}

/// Document id: its viewer, where answers go, the viewer's egui context, and whether it has
/// loaded. A viewer's loaded document stays served until the next one loads, so a PDF that fails
/// to parse changes nothing.
type Routes = Arc<Mutex<HashMap<u64, (u64, Sender<Done>, egui::Context, bool)>>>;

/// A document in the pool: parsed once, then used by every worker.
enum DocState {
    /// A load is queued; no worker has parsed it yet.
    Queued,
    /// One worker is parsing it; the others wait for it.
    Parsing,
    Ready {
        pdf: Arc<Pdf>,
        sizes: Arc<Vec<Vec2>>,
        index: Arc<HashMap<(u32, i32), usize>>,
    },
    Failed,
}

/// What serving a document needs, cloned out of [`DocTable`].
struct ReadyDoc {
    pdf: Arc<Pdf>,
    sizes: Arc<Vec<Vec2>>,
    index: Arc<HashMap<(u32, i32), usize>>,
}

/// The parsed documents and the signal for workers waiting on one.
#[derive(Default)]
struct DocTable {
    docs: Mutex<HashMap<u64, DocState>>,
    changed: Condvar,
}

impl DocTable {
    fn lock(&self) -> MutexGuard<'_, HashMap<u64, DocState>> {
        self.docs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Notes that `doc` has a load queued (an already parsed entry is kept).
    fn queued(&self, doc: u64) {
        self.lock().entry(doc).or_insert(DocState::Queued);
    }

    /// Claims the parse of `doc` for this worker: false when it is done or was retired.
    fn take_parse(&self, doc: u64) -> bool {
        let mut docs = self.lock();
        match docs.get_mut(&doc) {
            Some(state @ DocState::Queued) => {
                *state = DocState::Parsing;
                true
            }
            _ => false,
        }
    }

    fn publish(&self, doc: u64, ready: ReadyDoc) {
        let mut docs = self.lock();
        if let Some(slot) = docs.get_mut(&doc) {
            *slot = DocState::Ready {
                pdf: ready.pdf,
                sizes: ready.sizes,
                index: ready.index,
            };
        }
        drop(docs);
        self.changed.notify_all();
    }

    fn fail(&self, doc: u64) {
        let mut docs = self.lock();
        if docs.contains_key(&doc) {
            docs.insert(doc, DocState::Failed);
        }
        drop(docs);
        self.changed.notify_all();
    }

    /// Drops every document no route refers to any more, waking the workers waiting on them.
    fn retain(&self, live: &HashSet<u64>) {
        let mut docs = self.lock();
        docs.retain(|doc, _| live.contains(doc));
        drop(docs);
        self.changed.notify_all();
    }

    /// The parsed document, waiting while one is being parsed; None when it failed or was retired.
    fn wait(&self, doc: u64) -> Option<ReadyDoc> {
        let mut docs = self.lock();
        loop {
            match docs.get(&doc)? {
                DocState::Ready { pdf, sizes, index } => {
                    return Some(ReadyDoc {
                        pdf: pdf.clone(),
                        sizes: sizes.clone(),
                        index: index.clone(),
                    });
                }
                DocState::Failed => return None,
                DocState::Queued | DocState::Parsing => {
                    docs = self.changed.wait(docs).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

/// The pool's work queue: one FIFO every worker pulls from.
#[derive(Default)]
struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, VecDeque<Job>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, job: Job) {
        self.lock().push_back(job);
        self.ready.notify_one();
    }

    /// The next job, waiting until there is one. A queued load goes first: a worker waiting
    /// on a document must never be starved by other documents' work (`PDF-18`).
    fn pop(&self) -> Job {
        let mut jobs = self.lock();
        loop {
            let at = jobs
                .iter()
                .position(|j| matches!(j, Job::Load { .. }))
                .unwrap_or(0);
            if !jobs.is_empty() {
                return jobs.remove(at).expect("a job was there");
            }
            jobs = self.ready.wait(jobs).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The next queued job for `doc`, renders before text layers; None when there is none.
    /// Any worker may take any document's work: that is what spreads renders over the pool.
    fn take_for(&self, doc: u64) -> Option<Job> {
        let mut jobs = self.lock();
        let mine = |j: &Job| match j {
            Job::Render { doc: d, .. } | Job::Decorate { doc: d, .. } | Job::Png { doc: d, .. } => {
                *d == doc
            }
            Job::Load { .. } | Job::Unload => false,
        };
        let at = jobs
            .iter()
            .position(|j| mine(j) && !matches!(j, Job::Decorate { .. }))
            .or_else(|| jobs.iter().position(mine))?;
        jobs.remove(at)
    }

    /// Drops queued work for documents no route refers to any more.
    fn retain(&self, live: &HashSet<u64>) {
        self.lock().retain(|j| match j {
            Job::Render { doc, .. } | Job::Decorate { doc, .. } | Job::Png { doc, .. } => {
                live.contains(doc)
            }
            Job::Load { .. } | Job::Unload => true,
        });
    }
}

/// One job of a document being served.
enum Work {
    Render {
        page: usize,
        scale: f32,
        dark: bool,
        epoch: Option<(Arc<AtomicU64>, u64)>,
        thumb: bool,
    },
    Decorate {
        page: usize,
        epoch: Option<(Arc<AtomicU64>, u64)>,
    },
    Png {
        width: f32,
    },
}

impl Work {
    /// The work in `job` if it is for `doc` (the queue hands out nothing else).
    fn of(job: Job, doc: u64) -> Option<Self> {
        match job {
            Job::Render {
                doc: d,
                page,
                scale,
                dark,
                epoch,
                thumb,
            } if d == doc => Some(Self::Render {
                page,
                scale,
                dark,
                epoch,
                thumb,
            }),
            Job::Decorate {
                doc: d,
                page,
                epoch,
            } if d == doc => Some(Self::Decorate { page, epoch }),
            Job::Png { doc: d, width } if d == doc => Some(Self::Png { width }),
            _ => None,
        }
    }
}

struct Pool {
    /// The work every worker pulls from.
    queue: Arc<Queue>,
    routes: Routes,
    /// The parsed documents, shared by every worker.
    docs: Arc<DocTable>,
    next_owner: AtomicU64,
    next_doc: AtomicU64,
}

fn pool() -> &'static Pool {
    static POOL: std::sync::OnceLock<&'static Pool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let (routes, docs, queue) = (
            Routes::default(),
            Arc::new(DocTable::default()),
            Arc::new(Queue::default()),
        );
        for n in 0..workers() {
            let (queue, routes, docs) = (queue.clone(), routes.clone(), docs.clone());
            std::thread::Builder::new()
                .name(format!("pdf-{n}"))
                .spawn(move || run(queue, routes, docs))
                .expect("the PDF thread starts");
        }
        Box::leak(Box::new(Pool {
            queue,
            routes,
            docs,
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
        if let Job::Load { doc, .. } = &job {
            let live: HashSet<u64> = {
                let mut routes = self.pool.routes.lock().unwrap_or_else(|e| e.into_inner());
                routes.retain(|_, (owner, _, _, loaded)| *owner != self.owner || *loaded);
                routes.insert(
                    *doc,
                    (self.owner, self.done.clone(), self.ctx.clone(), false),
                );
                routes.keys().copied().collect()
            };
            self.pool.docs.retain(&live);
            self.pool.docs.queued(*doc);
        }
        // One queue for every worker: no `page % workers` routing (`PDF-18`).
        self.pool.queue.push(job);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let live: HashSet<u64> = {
            let mut routes = self.pool.routes.lock().unwrap_or_else(|e| e.into_inner());
            routes.retain(|_, (owner, _, _, _)| *owner != self.owner);
            routes.keys().copied().collect()
        };
        self.pool.docs.retain(&live);
        self.pool.queue.retain(&live);
        // Wakes the workers, which also drop whatever they still hold.
        self.pool.queue.push(Job::Unload);
    }
}

fn is_stale_epoch(epoch: &Option<(Arc<AtomicU64>, u64)>) -> bool {
    epoch
        .as_ref()
        .is_some_and(|(cur, expected)| *expected != cur.load(Ordering::Relaxed))
}

/// Sends an answer to its viewer (if it is still on screen) and asks for a repaint.
fn deliver(routes: &Routes, docs: &DocTable, d: Done) {
    let doc = match &d {
        Done::Loaded { doc, .. }
        | Done::Rendered { doc, .. }
        | Done::Decorated { doc, .. }
        | Done::Png { doc, .. } => *doc,
    };
    let (dest, live) = {
        let mut routes = routes.lock().unwrap_or_else(|e| e.into_inner());
        let dest = routes
            .get(&doc)
            .map(|(_, tx, ctx, _)| (tx.clone(), ctx.clone()));
        let mut retired = false;
        if let Done::Loaded { result, .. } = &d {
            if result.is_err() {
                retired = routes.remove(&doc).is_some();
            } else if let Some(r) = routes.get_mut(&doc) {
                r.3 = true;
                let owner = r.0;
                let before = routes.len();
                // The viewer has moved on to this document: its older ones are done with.
                routes.retain(|id, (o, _, _, loaded)| !(*o == owner && *loaded && *id < doc));
                retired |= routes.len() != before;
            }
        }
        (
            dest,
            retired.then(|| routes.keys().copied().collect::<HashSet<u64>>()),
        )
    };
    if let Some(live) = live {
        docs.retain(&live);
    }
    if let Some((tx, ctx)) = dest {
        let _ = tx.send(d);
        ctx.request_repaint();
    }
}

/// One worker: parse what it is first asked for, then serve any document's queued jobs.
fn run(queue: Arc<Queue>, routes: Routes, docs: Arc<DocTable>) {
    loop {
        match queue.pop() {
            Job::Load { doc, bytes } => load(&routes, &docs, doc, bytes),
            Job::Unload => {
                let live: HashSet<u64> = routes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .keys()
                    .copied()
                    .collect();
                docs.retain(&live);
                queue.retain(&live);
            }
            Job::Render {
                doc,
                page,
                scale,
                dark,
                epoch,
                thumb,
            } => {
                if !is_stale_epoch(&epoch)
                    && let Some(ready) = docs.wait(doc)
                {
                    serve(
                        &queue,
                        &routes,
                        &docs,
                        doc,
                        ready,
                        Work::Render {
                            page,
                            scale,
                            dark,
                            epoch,
                            thumb,
                        },
                    );
                }
            }
            Job::Decorate { doc, page, epoch } => {
                if !is_stale_epoch(&epoch)
                    && let Some(ready) = docs.wait(doc)
                {
                    serve(
                        &queue,
                        &routes,
                        &docs,
                        doc,
                        ready,
                        Work::Decorate { page, epoch },
                    );
                }
            }
            Job::Png { doc, width } => {
                if let Some(ready) = docs.wait(doc) {
                    serve(&queue, &routes, &docs, doc, ready, Work::Png { width });
                }
            }
        }
    }
}

/// The only parse of a document: the worker that popped its load owns it, publishes the result
/// to every worker and reports it to the viewer. `Pdf` is `Send + Sync`, so the parsed document
/// is shared instead of being parsed again by each worker (`PDF-18`).
fn load(routes: &Routes, docs: &DocTable, doc: u64, bytes: Arc<Vec<u8>>) {
    if !docs.take_parse(doc) {
        return;
    }
    #[cfg(test)]
    probe::parsed(doc);
    let pdf = match guard(|| Pdf::new(bytes.clone())) {
        Some(Ok(pdf)) => pdf,
        Some(Err(e)) => {
            docs.fail(doc);
            deliver(
                routes,
                docs,
                Done::Loaded {
                    doc,
                    result: Err(format!("This PDF could not be read ({e:?}).")),
                },
            );
            return;
        }
        None => {
            docs.fail(doc);
            deliver(
                routes,
                docs,
                Done::Loaded {
                    doc,
                    result: Err("This PDF could not be read.".into()),
                },
            );
            return;
        }
    };
    // The page tree is parsed lazily, here: guard it like every other hayro call, or a panic
    // ends this worker and the document spins forever.
    let Some((index, sizes)) = guard(|| {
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
        (index, sizes)
    }) else {
        docs.fail(doc);
        deliver(
            routes,
            docs,
            Done::Loaded {
                doc,
                result: Err("This PDF could not be read.".into()),
            },
        );
        return;
    };
    let outline = guard(|| {
        Dests {
            pdf: &pdf,
            index: &index,
        }
        .outline()
    })
    .unwrap_or_default();
    let (sizes, index) = (Arc::new(sizes), Arc::new(index));
    let page_sizes = sizes.to_vec();
    docs.publish(
        doc,
        ReadyDoc {
            pdf: Arc::new(pdf),
            sizes: sizes.clone(),
            index,
        },
    );
    deliver(
        routes,
        docs,
        Done::Loaded {
            doc,
            result: Ok((page_sizes, outline)),
        },
    );
}

/// Serves `first` and then every queued job for the same document, so one worker keeps its
/// render cache warm while that work lasts. Any worker may do this: nothing is pinned.
fn serve(queue: &Queue, routes: &Routes, docs: &DocTable, doc: u64, ready: ReadyDoc, first: Work) {
    let ReadyDoc { pdf, sizes, index } = ready;
    let pages = pdf.pages();
    let dests = Dests {
        pdf: &pdf,
        index: &index,
    };
    let cache = RenderCache::new();
    let settings = InterpreterSettings::default();
    let mut next = Some(first);
    while let Some(work) = next {
        match work {
            Work::Render {
                page,
                scale,
                dark,
                epoch,
                thumb,
            } => {
                if !is_stale_epoch(&epoch)
                    && let Some(pg) = pages.get(page)
                {
                    #[cfg(test)]
                    probe::rendering(doc);
                    // A page hayro can't draw stays blank rather than taking the app down.
                    let image =
                        guard(|| draw(pg, &cache, &settings, scale, dark)).unwrap_or_else(|| {
                            blank(sizes.get(page).copied().unwrap_or(vec2(1.0, 1.0)), scale)
                        });
                    deliver(
                        routes,
                        docs,
                        Done::Rendered {
                            doc,
                            page,
                            scale,
                            dark,
                            thumb,
                            image,
                        },
                    );
                }
            }
            Work::Decorate { page, epoch } => {
                if !is_stale_epoch(&epoch)
                    && let Some(pg) = pages.get(page)
                {
                    let (glyphs, links) =
                        guard(|| (glyphs(pg), dests.links(pg))).unwrap_or_default();
                    deliver(
                        routes,
                        docs,
                        Done::Decorated {
                            doc,
                            page,
                            glyphs,
                            links,
                        },
                    );
                }
            }
            Work::Png { width } => {
                let (Some(pg), Some(size)) = (pages.first(), sizes.first()) else {
                    break;
                };
                let Some(img) =
                    guard(|| draw(pg, &cache, &settings, width / size.x.max(1.0), false))
                else {
                    break;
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
                    deliver(routes, docs, Done::Png { doc, png });
                }
            }
        }
        next = queue.take_for(doc).and_then(|job| Work::of(job, doc));
    }
}

/// What the tests can see of the pool's work, keyed by the (unique) document id.
#[cfg(test)]
mod probe {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{LazyLock, Mutex};

    /// How many times each document was parsed (`PDF-18`: once, not once per worker).
    static PARSES: LazyLock<Mutex<HashMap<u64, usize>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub(super) fn parsed(doc: u64) {
        *PARSES.lock().unwrap().entry(doc).or_default() += 1;
    }

    pub(super) fn parses(doc: u64) -> usize {
        PARSES.lock().unwrap().get(&doc).copied().unwrap_or(0)
    }

    /// The worker threads that rendered each document (the work is not pinned to one).
    static RENDERERS: LazyLock<Mutex<HashMap<u64, HashSet<std::thread::ThreadId>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    /// A pause per render, so a test can see several workers take the work.
    pub(super) static RENDER_PAUSE_MS: AtomicU64 = AtomicU64::new(0);

    pub(super) fn rendering(doc: u64) {
        RENDERERS
            .lock()
            .unwrap()
            .entry(doc)
            .or_default()
            .insert(std::thread::current().id());
        let ms = RENDER_PAUSE_MS.load(Ordering::Relaxed);
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }

    pub(super) fn renderers(doc: u64) -> usize {
        RENDERERS.lock().unwrap().get(&doc).map_or(0, HashSet::len)
    }
}

/// Runs `f`, turning a panic inside hayro into None: a broken PDF must not end the app (and
/// lose unsaved edits).
fn guard<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

/// The width and height in points of every page of a PDF (what SyncTeX measures in), or None
/// when it cannot be read. Used to turn a reviewer's fractional comment position into a point.
pub fn page_sizes(bytes: Vec<u8>) -> Option<Vec<(f64, f64)>> {
    guard(|| {
        let pdf = Pdf::new(Arc::new(bytes)).ok()?;
        Some(
            pdf.pages()
                .iter()
                .map(|p| {
                    let (w, h) = p.render_dimensions();
                    (f64::from(w), f64::from(h))
                })
                .collect(),
        )
    })
    .flatten()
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

    /// A PDF with the given page sizes and a correct xref table.
    fn pdf_with_pages(sizes: &[(u32, u32)]) -> Vec<u8> {
        let n = sizes.len();
        let mut objs: Vec<String> = vec!["<< /Type /Catalog /Pages 2 0 R >>".into()];
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect();
        objs.push(format!(
            "<< /Type /Pages /Count {n} /Kids [{}] >>",
            kids.join(" ")
        ));
        for (w, h) in sizes {
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] >>"
            ));
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
        );
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn page_sizes_are_read_in_points_page_by_page() {
        let sizes = page_sizes(pdf_with_pages(&[(595, 842), (612, 792)])).unwrap();
        assert_eq!(sizes, [(595.0, 842.0), (612.0, 792.0)]);
        assert_eq!(page_sizes(b"not a pdf".to_vec()), None);
    }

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
        let mut mine = Vec::new();
        for _ in 0..50 {
            let doc = one.next_doc();
            mine.push(doc);
            one.send(Job::Load {
                doc,
                bytes: Arc::new(vec![0]),
            });
        }
        let other = two.next_doc();
        mine.push(other);
        two.send(Job::Load {
            doc: other,
            bytes: Arc::new(vec![0]),
        });
        // The pool retires a viewer's superseded routes (and their documents) as its workers
        // finish the loads; they run in the background, so wait for the invariant.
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
            let kept_docs = {
                let kept = one.pool.docs.lock();
                mine.iter().filter(|id| kept.contains_key(id)).count()
            };
            if one_routes <= 1 && two_routes <= 1 && kept_docs <= 2 {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "superseded routes were not retired: {one_routes} for one, {two_routes} for two, {kept_docs} documents kept"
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

    #[test]
    fn the_parsed_document_is_shareable_across_workers() {
        // What `PDF-18` rests on: one parsed `Pdf` in the pool, used by every worker.
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Pdf>();
    }

    /// One parse per document, however many workers render its pages (`PDF-18`).
    #[test]
    fn a_document_is_parsed_once_for_all_its_renders() {
        let e = Engine::new(egui::Context::default());
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let doc = e.next_doc();
        e.send(Job::Load { doc, bytes });
        wait_for(
            &e,
            "load",
            &|d| matches!(d, Done::Loaded { doc: id, result: Ok(_) } if *id == doc),
        );
        let pages = 4;
        for _ in 0..pages {
            e.send(Job::Render {
                doc,
                page: 0,
                scale: 0.5,
                dark: false,
                epoch: None,
                thumb: false,
            });
        }
        for _ in 0..pages {
            wait_for(
                &e,
                "a render",
                &|d| matches!(d, Done::Rendered { doc: id, .. } if *id == doc),
            );
        }
        // A broadcast load would have every worker parse it; give a straggler time to show up.
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(
            probe::parses(doc),
            1,
            "the document was parsed once, not once per worker"
        );
    }

    /// A render that overtakes its load waits for the parse instead of being lost.
    #[test]
    fn a_render_sent_right_after_a_load_is_not_lost() {
        let e = Engine::new(egui::Context::default());
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let doc = e.next_doc();
        e.send(Job::Load { doc, bytes });
        e.send(render(doc));
        wait_for(
            &e,
            "the render",
            &|d| matches!(d, Done::Rendered { doc: id, .. } if *id == doc),
        );
    }

    /// Renders of one document are not pinned to a single worker (`PDF-18`).
    #[test]
    fn one_documents_renders_spread_over_the_workers() {
        if workers() < 2 {
            return;
        }
        let e = Engine::new(egui::Context::default());
        let bytes = Arc::new(include_bytes!("../../tests/pdf/type3-bitmap-fonts.pdf").to_vec());
        let doc = e.next_doc();
        e.send(Job::Load { doc, bytes });
        wait_for(
            &e,
            "load",
            &|d| matches!(d, Done::Loaded { doc: id, result: Ok(_) } if *id == doc),
        );
        // A pause per render, so the other workers get a chance at the queue.
        probe::RENDER_PAUSE_MS.store(5, Ordering::Relaxed);
        let jobs = 40;
        for _ in 0..jobs {
            e.send(Job::Render {
                doc,
                page: 0,
                scale: 0.5,
                dark: false,
                epoch: None,
                thumb: false,
            });
        }
        for _ in 0..jobs {
            wait_for(
                &e,
                "a render",
                &|d| matches!(d, Done::Rendered { doc: id, .. } if *id == doc),
            );
        }
        probe::RENDER_PAUSE_MS.store(0, Ordering::Relaxed);
        let n = probe::renderers(doc);
        assert!(n >= 2, "one worker rendered everything ({n})");
    }
}
