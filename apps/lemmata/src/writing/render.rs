//! Maths rendering for the live preview, the completion glyphs, hover cards and the symbol palette
//! (writing/katexRender.ts). RaTeX lays the formula out with KaTeX's fonts and metrics; the result
//! is rasterized with vello_cpu (already in the app for PDFs), glyph outlines read with skrifa, and
//! kept as a texture. Results are cached with macro-dependency-scoped invalidation (`WR-4`).

use eframe::egui::{self, Color32, ColorImage, TextureHandle, Vec2, vec2};
use hayro::kurbo::{Affine, BezPath, Point, Rect, Stroke};
use hayro::vello_cpu::{self, Pixmap, RenderContext, color::AlphaColor, color::Srgb};
use ratex_types::display_item::{DisplayItem, DisplayList};
use ratex_types::path_command::PathCommand;
use skrifa::{
    MetadataProvider, instance::LocationRef, instance::Size, outline::DrawSettings,
    outline::OutlinePen,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// What `render` answers while the worker is still drawing the formula: not an error.
pub const PENDING: &str = "Rendering…";

/// Rendered formulas kept at most: large display maths at high DPI is hundreds of KB each.
const MAX_BYTES: usize = 16 << 20;
const MAX_DONE: usize = 800;
/// Separate bounded error ring so transient parse errors never evict rendered textures (`WR-4`).
const MAX_ERRORS: usize = 64;
/// Maximum queued batch jobs (symbol palette, completion glyphs, hover cards) (`WR-4`).
const BATCH_CAP: usize = 256;
/// Reset reused `vello_cpu::Resources` after this many renders to cap internal scratch buffers (`WR-4`).
const RESOURCES_RESET_EVERY: usize = 500;

/// A rendered formula: its texture and size in points.
#[derive(Clone)]
pub struct Math {
    pub texture: TextureHandle,
    pub size: Vec2,
}

/// Queue lane for math rendering (`WR-4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Priority {
    /// Live cursor preview: latest-wins single slot that preempts `Batch`.
    Live,
    /// Symbol palette, completion glyphs, and hover cards: FIFO queue capped at `BATCH_CAP`.
    Batch,
}

/// Scales `size` down uniformly (never up) so it fits within `max` while preserving aspect ratio (`WR-3`).
#[allow(dead_code)]
pub fn fit_size(size: Vec2, max: Vec2) -> Vec2 {
    if size.x <= 0.0 || size.y <= 0.0 || max.x <= 0.0 || max.y <= 0.0 {
        return size.max(Vec2::ZERO);
    }
    let k = (max.x / size.x).min(max.y / size.y).min(1.0);
    size * k
}

/// Fits a math preview texture into the editor viewport (`<= 0.7 * width`, `<= 0.38 * height`)
/// while preserving aspect ratio (`WR-3`).
#[allow(dead_code)]
pub fn fit_preview(size: Vec2, viewport: Vec2) -> Vec2 {
    fit_size(size, vec2(viewport.x * 0.7, viewport.y * 0.38))
}

/// Cache key of a rendered formula. The string fields are `Arc<str>` so cloning a key for a
/// job or a cache entry only bumps a refcount, and lookups go through [`KeyRef`] (`E-08`).
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    tex: Arc<str>,
    fallback: Option<Arc<str>>,
    display: bool,
    size: u32,
    color: [u8; 4],
    ppp: u32,
}

/// Borrowed view of [`Key`] for `HashMap` lookups, so a cache hit allocates nothing. Its
/// derived `Hash`/`Eq` must stay field-for-field identical to `Key`'s.
#[derive(PartialEq, Eq, Hash)]
struct KeyRef<'a> {
    tex: &'a str,
    fallback: Option<&'a str>,
    display: bool,
    size: u32,
    color: [u8; 4],
    ppp: u32,
}

impl PartialEq<KeyRef<'_>> for Key {
    fn eq(&self, o: &KeyRef<'_>) -> bool {
        &*self.tex == o.tex
            && self.fallback.as_deref() == o.fallback
            && self.display == o.display
            && self.size == o.size
            && self.color == o.color
            && self.ppp == o.ppp
    }
}

/// Either an owned [`Key`] or a borrowed [`KeyRef`], for the generic map operations.
trait KeyLike {
    fn hash_key(&self) -> u64;
    fn matches(&self, k: &Key) -> bool;
}

fn hash_of<K: std::hash::Hash + ?Sized>(k: &K) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(k, &mut h);
    h.finish()
}

impl KeyLike for Key {
    fn hash_key(&self) -> u64 {
        hash_of(self)
    }
    fn matches(&self, k: &Key) -> bool {
        self == k
    }
}

impl KeyLike for KeyRef<'_> {
    fn hash_key(&self) -> u64 {
        hash_of(self)
    }
    fn matches(&self, k: &Key) -> bool {
        k == self
    }
}

/// A map keyed by [`Key`] that also supports allocation-free lookups with a [`KeyRef`] (`E-08`).
struct KeyMap<V> {
    buckets: HashMap<u64, Vec<(Key, V)>>,
}

impl<V> Default for KeyMap<V> {
    fn default() -> Self {
        Self {
            buckets: HashMap::new(),
        }
    }
}

impl<V> KeyMap<V> {
    fn get<Q: KeyLike + ?Sized>(&self, q: &Q) -> Option<&V> {
        self.buckets
            .get(&q.hash_key())?
            .iter()
            .find(|(k, _)| q.matches(k))
            .map(|(_, v)| v)
    }

    fn get_mut<Q: KeyLike + ?Sized>(&mut self, q: &Q) -> Option<&mut V> {
        self.buckets
            .get_mut(&q.hash_key())?
            .iter_mut()
            .find(|(k, _)| q.matches(k))
            .map(|(_, v)| v)
    }

    fn contains_key<Q: KeyLike + ?Sized>(&self, q: &Q) -> bool {
        self.get(q).is_some()
    }

    fn insert(&mut self, key: Key, v: V) -> Option<V> {
        let bucket = self.buckets.entry(hash_of(&key)).or_default();
        if let Some(slot) = bucket.iter_mut().find(|(k, _)| *k == key) {
            return Some(std::mem::replace(&mut slot.1, v));
        }
        bucket.push((key, v));
        None
    }

    fn remove<Q: KeyLike + ?Sized>(&mut self, q: &Q) -> Option<V> {
        let h = q.hash_key();
        let bucket = self.buckets.get_mut(&h)?;
        let pos = bucket.iter().position(|(k, _)| q.matches(k))?;
        let (_, v) = bucket.swap_remove(pos);
        if bucket.is_empty() {
            self.buckets.remove(&h);
        }
        Some(v)
    }

    fn len(&self) -> usize {
        self.buckets.values().map(Vec::len).sum()
    }

    fn is_empty(&self) -> bool {
        self.buckets.values().all(Vec::is_empty)
    }

    fn iter(&self) -> impl Iterator<Item = (&Key, &V)> {
        self.buckets
            .values()
            .flat_map(|b| b.iter().map(|(k, v)| (k, v)))
    }

    #[cfg(test)]
    fn keys(&self) -> impl Iterator<Item = &Key> {
        self.iter().map(|(k, _)| k)
    }

    fn retain(&mut self, mut f: impl FnMut(&Key, &mut V) -> bool) {
        for bucket in self.buckets.values_mut() {
            bucket.retain_mut(|(k, v)| f(k, v));
        }
        self.buckets.retain(|_, b| !b.is_empty());
    }
}

impl Key {
    fn new(
        tex: &str,
        fallback: Option<&str>,
        display: bool,
        size: f32,
        color: Color32,
        ppp: f32,
    ) -> Self {
        Self {
            tex: tex.into(),
            fallback: fallback.map(Into::into),
            display,
            size: size.to_bits(),
            color: color.to_array(),
            ppp: ppp.to_bits(),
        }
    }

    fn borrowed<'a>(
        tex: &'a str,
        fallback: Option<&'a str>,
        display: bool,
        size: f32,
        color: Color32,
        ppp: f32,
    ) -> KeyRef<'a> {
        KeyRef {
            tex,
            fallback,
            display,
            size: size.to_bits(),
            color: color.to_array(),
            ppp: ppp.to_bits(),
        }
    }
}

struct Job {
    owner: std::thread::ThreadId,
    macro_gen: u64,
    key: Key,
    tex: String,
    fallback_tex: Option<String>,
    display: bool,
    size: f32,
    color: Color32,
    ppp: f32,
    macros: Arc<BTreeMap<String, super::math::Macro>>,
    bad_macros: Arc<HashSet<String>>,
    deps: Vec<String>,
    ctx: egui::Context,
}

enum JobOutcome {
    Done(Result<(ColorImage, Vec2), String>),
    /// Superseded in the `live` lane before execution; owner removes `key` from `pending`.
    Cancelled,
}

struct DoneJob {
    owner: std::thread::ThreadId,
    macro_gen: u64,
    key: Key,
    deps: Vec<String>,
    bad_macros: Vec<String>,
    outcome: JobOutcome,
}

/// Two-lane priority queue where a latest-wins `live` slot preempts a bounded FIFO `batch` queue (`WR-4`).
struct WorkQueue<T> {
    mu: Mutex<QueueInner<T>>,
    cv: Condvar,
    batch_cap: usize,
}

struct QueueInner<T> {
    live: Option<T>,
    batch: VecDeque<T>,
}

enum PushResult<T> {
    /// Enqueued, optionally evicting a superseded `live` job.
    Enqueued(Option<T>),
    /// Rejected because the `batch` lane reached capacity; returns the caller's job.
    Full(T),
}

impl<T> WorkQueue<T> {
    fn new(batch_cap: usize) -> Self {
        Self {
            mu: Mutex::new(QueueInner {
                live: None,
                batch: VecDeque::new(),
            }),
            cv: Condvar::new(),
            batch_cap,
        }
    }

    fn push(&self, job: T, priority: Priority) -> PushResult<T> {
        let mut q = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        let res = match priority {
            Priority::Live => PushResult::Enqueued(q.live.replace(job)),
            Priority::Batch => {
                if q.batch.len() >= self.batch_cap {
                    return PushResult::Full(job);
                }
                q.batch.push_back(job);
                PushResult::Enqueued(None)
            }
        };
        self.cv.notify_one();
        res
    }

    fn pop(&self) -> T {
        let mut q = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(job) = q.live.take() {
                return job;
            }
            if let Some(job) = q.batch.pop_front() {
                return job;
            }
            q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    fn try_pop(&self) -> Option<T> {
        let mut q = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        q.live.take().or_else(|| q.batch.pop_front())
    }
}

fn completed() -> &'static Mutex<Vec<DoneJob>> {
    static DONE: OnceLock<Mutex<Vec<DoneJob>>> = OnceLock::new();
    DONE.get_or_init(|| Mutex::new(Vec::new()))
}

/// The maths render queue, or `None` when its worker thread could not be started: rendering
/// then degrades to `PENDING` instead of panicking the UI thread (`E-27`).
fn math_worker() -> Option<&'static WorkQueue<Job>> {
    static WORKER: OnceLock<WorkQueue<Job>> = OnceLock::new();
    static STARTED: OnceLock<bool> = OnceLock::new();
    let queue = WORKER.get_or_init(|| WorkQueue::new(BATCH_CAP));
    let started = *STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("math-render".into())
            .spawn(move || {
                let mut rasterizer = RasterizerState::default();
                loop {
                    let job = queue.pop();
                    // A formula that makes the layout panic must fail, not end this thread (then
                    // every formula would stay "Rendering…" until the app restarts).
                    let (result, bad_macros) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            execute_job(&job, &mut rasterizer)
                        }))
                        .unwrap_or_else(|_| {
                            (Err("This formula can't be drawn.".to_owned()), Vec::new())
                        });
                    completed()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(DoneJob {
                            owner: job.owner,
                            macro_gen: job.macro_gen,
                            key: job.key,
                            deps: job.deps,
                            bad_macros,
                            outcome: JobOutcome::Done(result),
                        });
                    job.ctx.request_repaint();
                }
            })
            .map_or_else(
                |e| {
                    eprintln!("the maths renderer could not start: {e}");
                    false
                },
                |_| true,
            )
    });
    started.then_some(queue)
}

fn execute_job(
    job: &Job,
    rasterizer: &mut RasterizerState,
) -> (Result<(ColorImage, Vec2), String>, Vec<String>) {
    let (mut layout_res, mut newly_bad) =
        layout_with_isolation(&job.tex, job.display, &job.macros, &job.bad_macros);
    // Single-job `raw_tex` -> `fallback_tex` (`WR-2`): try fallback in the same worker job so
    // an incomplete trailing command neither double-enqueues nor pollutes the error ring.
    if layout_res.is_err()
        && let Some(fallback) = &job.fallback_tex
    {
        let fb_bad: HashSet<String> = job
            .bad_macros
            .iter()
            .chain(newly_bad.iter())
            .cloned()
            .collect();
        let (fb_res, fb_newly_bad) =
            layout_with_isolation(fallback, job.display, &job.macros, &fb_bad);
        for name in fb_newly_bad {
            if !newly_bad.contains(&name) {
                newly_bad.push(name);
            }
        }
        if let Ok(list) = fb_res {
            layout_res = Ok(list);
        }
    }
    let result = layout_res.and_then(|list| {
        let em = job.size * job.ppp;
        raster_with(rasterizer, &list, em, job.color)
            .map(|image| {
                (
                    image,
                    vec2(
                        (list.width as f32 * em + 2.0 * PAD) / job.ppp,
                        ((list.height + list.depth) as f32 * em + 2.0 * PAD) / job.ppp,
                    ),
                )
            })
            .ok_or_else(|| "This formula can't be drawn.".to_owned())
    });
    (result, newly_bad)
}

struct CachedMath {
    tick: u64,
    math: Math,
    bytes: usize,
    deps: Vec<String>,
}

struct CachedError {
    key: Key,
    message: String,
    deps: Vec<String>,
}

struct Cache {
    macros: Arc<BTreeMap<String, super::math::Macro>>,
    /// Macros proven to fail RaTeX parsing under the current `macro_gen` (`WR-1`).
    bad_macros: Arc<HashSet<String>>,
    /// Successfully rendered formulas, LRU by `tick` (`MAX_DONE` / `MAX_BYTES`).
    done: KeyMap<CachedMath>,
    /// Separate 64-entry error ring so transient parse errors never evict textures (`WR-4`).
    errors: VecDeque<CachedError>,
    tick: u64,
    /// In-flight jobs keyed by `Key`, storing `(macro_gen, deps)` for scoped invalidation.
    pending: KeyMap<(u64, Vec<String>)>,
    macro_gen: u64,
    /// Pixels held by `done`'s textures, in bytes.
    bytes: usize,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            macros: Arc::new(BTreeMap::new()),
            bad_macros: Arc::new(HashSet::new()),
            done: KeyMap::default(),
            errors: VecDeque::new(),
            tick: 0,
            pending: KeyMap::default(),
            macro_gen: 0,
            bytes: 0,
        }
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Current macro definition generation counter (incremented whenever `set_macro_defs` observes
/// any change).
#[allow(dead_code)]
pub fn macro_gen() -> u64 {
    CACHE.with_borrow(|c| c.macro_gen)
}

/// Macro names quarantined by fault isolation under the current `macro_gen` (`WR-1`).
#[allow(dead_code)]
pub fn bad_macros() -> Vec<String> {
    CACHE.with_borrow(|c| {
        let mut v: Vec<String> = c.bad_macros.iter().cloned().collect();
        v.sort();
        v
    })
}

/// The preamble's `\newcommand`s, `\providecommand`s, `\DeclarePairedDelimiter`s, and operators
/// (from `math::collect_macro_defs`). Uses macro-dependency-scoped invalidation (`WR-4`) and
/// clears `bad_macros` whenever `macro_gen` advances (`WR-1`).
pub fn set_macro_defs(macros: BTreeMap<String, super::math::Macro>) {
    CACHE.with_borrow_mut(|c| {
        if *c.macros == macros {
            return;
        }
        let mut changed: HashSet<String> = HashSet::new();
        for (k, v) in c.macros.iter() {
            if macros.get(k) != Some(v) {
                changed.insert(k.clone());
            }
        }
        for (k, v) in &macros {
            if c.macros.get(k) != Some(v) {
                changed.insert(k.clone());
            }
        }
        // Any previously quarantined bad macro is cleared when `macro_gen` advances, so formulas
        // referencing those macros must also be re-evaluated.
        for bad in c.bad_macros.iter() {
            changed.insert(bad.clone());
        }
        c.bad_macros = Arc::new(HashSet::new());
        c.macros = Arc::new(macros);
        c.macro_gen += 1;

        c.done.retain(|_, entry| {
            let keep = !entry.deps.iter().any(|d| changed.contains(d));
            if !keep {
                c.bytes = c.bytes.saturating_sub(entry.bytes);
            }
            keep
        });
        c.errors
            .retain(|entry| !entry.deps.iter().any(|d| changed.contains(d)));
        c.pending
            .retain(|_, (_, deps)| !deps.iter().any(|d| changed.contains(d)));
    });
}

/// Convenience wrapper when only macro bodies are supplied (infers arity from `#1..#9`).
#[cfg(test)]
pub fn set_macros(macros: BTreeMap<String, String>) {
    let defs = macros
        .into_iter()
        .map(|(name, body)| {
            let arity = super::math::infer_arity(&body);
            (
                name,
                super::math::Macro {
                    arity,
                    default_arg: None,
                    body,
                    paired: None,
                },
            )
        })
        .collect();
    set_macro_defs(defs);
}

/// Formats a RaTeX `ParseError` with its source position adjusted by `prelude.len()` bytes so
/// error columns point into the user's math expression instead of the injected prelude (`WR-3`).
fn format_parse_error(err: &ratex_parser::ParseError, prelude_bytes: usize, tex: &str) -> String {
    let msg = err.message.trim_start_matches("KaTeX parse error: ");
    if let Some(loc) = &err.loc {
        if loc.start >= prelude_bytes {
            let rel_byte = loc.start - prelude_bytes;
            let char_pos = tex
                .char_indices()
                .take_while(|(b, _)| *b < rel_byte)
                .count();
            return format!("ParseError at position {char_pos}: {msg}");
        }
        return format!("ParseError: {msg}");
    }
    format!("ParseError: {msg}")
}

fn layout_raw(tex: &str, display: bool, prelude: &str) -> Result<DisplayList, String> {
    use ratex_layout::{LayoutOptions, layout, to_display_list, validate_layout};
    use ratex_types::math_style::MathStyle;
    let src = format!("{prelude}{tex}");
    let ast = ratex_parser::parse(&src).map_err(|e| format_parse_error(&e, prelude.len(), tex))?;
    let style = if display {
        MathStyle::Display
    } else {
        MathStyle::Text
    };
    let lbox = layout(&ast, &LayoutOptions::default().with_style(style));
    validate_layout(&lbox).map_err(|e| e.to_string())?;
    Ok(to_display_list(&lbox))
}

/// Lays out `tex` using selective BFS macros + default-arg/paired-delimiter pre-expansion,
/// isolating failing `\def`s and broken pre-expanded macros into `newly_bad` on parse failure (`WR-1`).
fn layout_with_isolation(
    tex: &str,
    display: bool,
    macros: &BTreeMap<String, super::math::Macro>,
    bad_macros: &HashSet<String>,
) -> (Result<DisplayList, String>, Vec<String>) {
    let prep = super::math::prepare_formula(tex, macros, bad_macros);
    let first_err = match layout_raw(&prep.tex, display, &prep.prelude) {
        Ok(list) => return (Ok(list), Vec::new()),
        Err(e) => e,
    };
    if prep.prelude_defs.is_empty() && prep.pre_expanded.is_empty() {
        return (Err(first_err), Vec::new());
    }

    // Phase A: probe each referenced `\def` individually for syntax errors.
    let mut newly_bad: Vec<String> = Vec::new();
    let mut surviving: Vec<(&str, usize, &str)> = Vec::new();
    for (name, arity, def_str) in &prep.prelude_defs {
        let probe = format!("{def_str}x");
        if ratex_parser::parse(&probe).is_err() {
            newly_bad.push(name.clone());
        } else {
            surviving.push((name.as_str(), *arity, def_str.as_str()));
        }
    }
    if !newly_bad.is_empty() {
        let mut next_bad = bad_macros.clone();
        next_bad.extend(newly_bad.iter().cloned());
        let retry_prep = super::math::prepare_formula(tex, macros, &next_bad);
        if let Ok(list) = layout_raw(&retry_prep.tex, display, &retry_prep.prelude) {
            return (Ok(list), newly_bad);
        }
    }

    // Phase B: probe surviving referenced macros by invoking them under the surviving prelude.
    // Unconditionally quarantine infinite/recursive macros (`Too many expansions` or
    // `Recursion limit`); otherwise only quarantine probe failures if dropping them actually
    // allows `tex` to succeed (preventing false blacklisting of valid macros when the user's
    // formula itself has a syntax error).
    if !surviving.is_empty() {
        let surviving_prelude: String = surviving.iter().map(|(_, _, d)| *d).collect();
        let mut probe_bad: Vec<String> = Vec::new();
        for &(name, arity, _) in &surviving {
            let dummy_args = "{x}".repeat(arity);
            let probe = format!("{surviving_prelude}{name}{dummy_args}");
            if let Err(err) = ratex_parser::parse(&probe) {
                if err.message.contains("Too many expansions")
                    || err.message.contains("Recursion limit")
                {
                    if !newly_bad.iter().any(|n| n == name) {
                        newly_bad.push(name.to_owned());
                    }
                } else {
                    probe_bad.push(name.to_owned());
                }
            }
        }
        if !probe_bad.is_empty() || !newly_bad.is_empty() {
            let mut trial_bad = bad_macros.clone();
            trial_bad.extend(newly_bad.iter().cloned());
            trial_bad.extend(probe_bad.iter().cloned());
            let retry_prep = super::math::prepare_formula(tex, macros, &trial_bad);
            if let Ok(list) = layout_raw(&retry_prep.tex, display, &retry_prep.prelude) {
                for name in probe_bad {
                    if !newly_bad.contains(&name) {
                        newly_bad.push(name);
                    }
                }
                return (Ok(list), newly_bad);
            }
        }
    }

    // Phase C: isolate broken `default_arg` / `paired` overrides (e.g. `\renewcommand{\sqrt}[2][2]{...}`)
    // that were pre-expanded before RaTeX parsing: if dropping a pre-expanded macro lets `tex`
    // parse cleanly, quarantine it into `newly_bad`.
    if !prep.pre_expanded.is_empty() {
        let mut base_bad = bad_macros.clone();
        base_bad.extend(newly_bad.iter().cloned());
        for name in &prep.pre_expanded {
            if base_bad.contains(name) {
                continue;
            }
            let mut trial_bad = base_bad.clone();
            trial_bad.insert(name.clone());
            let retry_prep = super::math::prepare_formula(tex, macros, &trial_bad);
            if let Ok(list) = layout_raw(&retry_prep.tex, display, &retry_prep.prelude) {
                if !newly_bad.contains(name) {
                    newly_bad.push(name.clone());
                }
                return (Ok(list), newly_bad);
            }
        }
        if prep.pre_expanded.len() > 1 {
            let mut all_trial = base_bad;
            all_trial.extend(prep.pre_expanded.iter().cloned());
            let retry_prep = super::math::prepare_formula(tex, macros, &all_trial);
            if let Ok(list) = layout_raw(&retry_prep.tex, display, &retry_prep.prelude) {
                for name in &prep.pre_expanded {
                    if !newly_bad.contains(name) {
                        newly_bad.push(name.clone());
                    }
                }
                return (Ok(list), newly_bad);
            }
        }
    }

    (Err(first_err), newly_bad)
}

/// Lays out `tex`; the error message when it can't be parsed.
#[cfg(test)]
pub fn layout(tex: &str, display: bool) -> Result<DisplayList, String> {
    let (macros, bad, gen_before) =
        CACHE.with_borrow(|c| (c.macros.clone(), c.bad_macros.clone(), c.macro_gen));
    let (res, newly_bad) = layout_with_isolation(tex, display, &macros, &bad);
    if !newly_bad.is_empty() {
        CACHE.with_borrow_mut(|c| {
            if c.macro_gen == gen_before {
                let mut updated = (*c.bad_macros).clone();
                updated.extend(newly_bad);
                c.bad_macros = Arc::new(updated);
            }
        });
    }
    res
}

fn push_error_ring(
    errors: &mut VecDeque<CachedError>,
    key: Key,
    message: String,
    deps: Vec<String>,
) {
    if let Some(pos) = errors.iter().position(|e| e.key == key) {
        errors.remove(pos);
    }
    while errors.len() >= MAX_ERRORS {
        errors.pop_front();
    }
    errors.push_back(CachedError { key, message, deps });
}

fn receive(ctx: &egui::Context) {
    let owner = std::thread::current().id();
    let (jobs, others): (Vec<_>, Vec<_>) =
        std::mem::take(&mut *completed().lock().unwrap_or_else(|e| e.into_inner()))
            .into_iter()
            .partition(|job| job.owner == owner);
    completed()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(others);
    for job in jobs {
        CACHE.with_borrow_mut(|c| {
            // Merge fault-isolated macro names only if `macro_gen` has not moved on.
            if !job.bad_macros.is_empty() && job.macro_gen == c.macro_gen {
                let mut updated = (*c.bad_macros).clone();
                updated.extend(job.bad_macros);
                c.bad_macros = Arc::new(updated);
            }
            // Only accept results whose `pending` registration still matches `job.macro_gen`.
            let matches_pending = c
                .pending
                .get(&job.key)
                .is_some_and(|(g, _)| *g == job.macro_gen);
            if !matches_pending {
                return;
            }
            c.pending.remove(&job.key);
            let JobOutcome::Done(result) = job.outcome else {
                return;
            };
            match result {
                Ok((image, size)) => {
                    let math = Math {
                        texture: ctx.load_texture(
                            format!("math-{}", job.key.tex.len()),
                            image,
                            egui::TextureOptions::LINEAR,
                        ),
                        size,
                    };
                    let bytes = math.texture.size().iter().product::<usize>() * 4;
                    if let Some(old) = c.done.remove(&job.key) {
                        c.bytes = c.bytes.saturating_sub(old.bytes);
                    }
                    if let Some(pos) = c.errors.iter().position(|e| e.key == job.key) {
                        c.errors.remove(pos);
                    }
                    while (c.done.len() >= MAX_DONE || c.bytes + bytes > MAX_BYTES)
                        && !c.done.is_empty()
                    {
                        let oldest = c
                            .done
                            .iter()
                            .min_by_key(|(_, entry)| entry.tick)
                            .map(|(k, _)| k.clone());
                        let Some(old_key) = oldest else { break };
                        if let Some(old) = c.done.remove(&old_key) {
                            c.bytes = c.bytes.saturating_sub(old.bytes);
                        }
                    }
                    c.tick += 1;
                    let tick = c.tick;
                    c.bytes += bytes;
                    c.done.insert(
                        job.key,
                        CachedMath {
                            tick,
                            math,
                            bytes,
                            deps: job.deps,
                        },
                    );
                }
                Err(message) => {
                    push_error_ring(&mut c.errors, job.key, message, job.deps);
                }
            }
        });
    }
}

/// `tex` rendered `size` points per em in `color`, cached (batch priority, backward-compatible).
pub fn render(
    ctx: &egui::Context,
    tex: &str,
    display: bool,
    size: f32,
    color: Color32,
) -> Result<Math, String> {
    render_with(ctx, tex, None, display, size, color, Priority::Batch)
}

/// Live cursor-preview render (`WR-2`, `WR-4`): preempts batch jobs via the latest-wins `live`
/// lane and tries `tex` then `fallback_tex` inside a single worker job.
#[allow(dead_code)]
pub fn render_live(
    ctx: &egui::Context,
    tex: &str,
    fallback_tex: Option<&str>,
    display: bool,
    size: f32,
    color: Color32,
) -> Result<Math, String> {
    render_with(ctx, tex, fallback_tex, display, size, color, Priority::Live)
}

/// Renders `tex` with optional single-job `fallback_tex` on the requested `priority` lane.
pub fn render_with(
    ctx: &egui::Context,
    tex: &str,
    fallback_tex: Option<&str>,
    display: bool,
    size: f32,
    color: Color32,
    priority: Priority,
) -> Result<Math, String> {
    receive(ctx);
    let ppp = ctx.pixels_per_point();
    // Look up with a borrowed key so a cache hit allocates nothing (`E-08`).
    let keyref = Key::borrowed(tex, fallback_tex, display, size, color, ppp);
    let hit = CACHE.with_borrow_mut(|c| {
        if let Some(entry) = c.done.get_mut(&keyref) {
            c.tick += 1;
            entry.tick = c.tick;
            return Some(Ok(entry.math.clone()));
        }
        if let Some(err) = c.errors.iter().find(|e| e.key == keyref) {
            return Some(Err(err.message.clone()));
        }
        None
    });
    if let Some(hit) = hit {
        return hit;
    }
    let key = Key::new(tex, fallback_tex, display, size, color, ppp);
    let owner = std::thread::current().id();
    // No worker thread (spawn failed): report PENDING without queueing a job that would never
    // run and never leave `pending` (`E-27`).
    let Some(queue) = math_worker() else {
        return Err(PENDING.into());
    };
    let job = CACHE.with_borrow_mut(|c| {
        if c.pending.contains_key(&key) {
            return None;
        }
        let deps = super::math::collect_deps(tex, fallback_tex, &c.macros);
        c.pending.insert(key.clone(), (c.macro_gen, deps.clone()));
        Some(Job {
            owner,
            macro_gen: c.macro_gen,
            key: key.clone(),
            tex: tex.to_owned(),
            fallback_tex: fallback_tex.map(str::to_owned),
            display,
            size,
            color,
            ppp,
            macros: c.macros.clone(),
            bad_macros: c.bad_macros.clone(),
            deps,
            ctx: ctx.clone(),
        })
    });
    let Some(job) = job else {
        return Err(PENDING.into());
    };
    match queue.push(job, priority) {
        PushResult::Enqueued(Some(evicted)) => {
            if evicted.owner == owner {
                CACHE.with_borrow_mut(|c| {
                    if c.pending
                        .get(&evicted.key)
                        .is_some_and(|(g, _)| *g == evicted.macro_gen)
                    {
                        c.pending.remove(&evicted.key);
                    }
                });
            } else {
                completed()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(DoneJob {
                        owner: evicted.owner,
                        macro_gen: evicted.macro_gen,
                        key: evicted.key,
                        deps: evicted.deps,
                        bad_macros: Vec::new(),
                        outcome: JobOutcome::Cancelled,
                    });
            }
        }
        PushResult::Enqueued(None) => {}
        PushResult::Full(rejected) => {
            CACHE.with_borrow_mut(|c| {
                if c.pending
                    .get(&rejected.key)
                    .is_some_and(|(g, _)| *g == rejected.macro_gen)
                {
                    c.pending.remove(&rejected.key);
                }
            });
        }
    }
    Err(PENDING.into())
}

/// Pixels around the formula, so antialiased edges aren't cut.
const PAD: f32 = 1.0;

fn font_bytes(name: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
    ratex_katex_fonts::ttf_bytes(&format!("KaTeX_{name}.ttf"))
}

type FontBytesMap = HashMap<String, Option<&'static [u8]>>;

/// Returns `'static` bytes for a bundled KaTeX TTF font, loaded at most once per font name.
fn static_font_bytes(name: &str) -> Option<&'static [u8]> {
    static BYTES: OnceLock<Mutex<FontBytesMap>> = OnceLock::new();
    let map = BYTES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&cached) = guard.get(name) {
        return cached;
    }
    let bytes = font_bytes(name).map(|cow| match cow {
        std::borrow::Cow::Borrowed(slice) => slice,
        std::borrow::Cow::Owned(vec) => Box::leak(vec.into_boxed_slice()) as &'static [u8],
    });
    guard.insert(name.to_owned(), bytes);
    bytes
}

struct CachedFont {
    font: skrifa::FontRef<'static>,
    upem: f64,
}

/// Persistent worker-side rasterizer state (`WR-4`, `BUG-119`):
/// - caches parsed `skrifa::FontRef<'static>` + `units_per_em` per KaTeX font name,
/// - reuses `vello_cpu::Resources` across renders and resets it every 500 renders.
#[derive(Default)]
struct RasterizerState {
    fonts: HashMap<String, Option<CachedFont>>,
    resources: vello_cpu::Resources,
    renders: usize,
    #[cfg(test)]
    resets: usize,
}

impl RasterizerState {
    fn font(&mut self, name: &str) -> Option<&CachedFont> {
        if !self.fonts.contains_key(name) {
            let entry = static_font_bytes(name).and_then(|bytes| {
                let font = skrifa::FontRef::new(bytes).ok()?;
                let upem = font
                    .metrics(Size::unscaled(), LocationRef::default())
                    .units_per_em
                    .max(1) as f64;
                Some(CachedFont { font, upem })
            });
            self.fonts.insert(name.to_owned(), entry);
        }
        self.fonts.get(name).and_then(Option::as_ref)
    }

    fn note_render(&mut self) {
        self.renders += 1;
        if self.renders >= RESOURCES_RESET_EVERY {
            self.resources = vello_cpu::Resources::default();
            self.renders = 0;
            #[cfg(test)]
            {
                self.resets += 1;
            }
        }
    }
}

/// Collects a glyph outline into a path, scaled and flipped into place.
struct Pen<'a> {
    path: &'a mut BezPath,
    at: Affine,
}

impl OutlinePen for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(self.at * Point::new(x as f64, y as f64));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.at * Point::new(x as f64, y as f64));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.path.quad_to(
            self.at * Point::new(cx as f64, cy as f64),
            self.at * Point::new(x as f64, y as f64),
        );
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.path.curve_to(
            self.at * Point::new(a as f64, b as f64),
            self.at * Point::new(c as f64, d as f64),
            self.at * Point::new(x as f64, y as f64),
        );
    }
    fn close(&mut self) {
        self.path.close_path();
    }
}

fn raster_with(
    state: &mut RasterizerState,
    list: &DisplayList,
    em: f32,
    color: Color32,
) -> Option<ColorImage> {
    if !em.is_finite() || em <= 0.0 {
        return None;
    }
    let w_f = list.width as f32 * em + 2.0 * PAD;
    let h_f = (list.height + list.depth) as f32 * em + 2.0 * PAD;
    if !w_f.is_finite() || !h_f.is_finite() {
        return None;
    }
    let w = w_f.ceil().clamp(1.0, 4096.0) as u16;
    let h = h_f.ceil().clamp(1.0, 4096.0) as u16;
    if w as usize * h as usize > 4_000_000 {
        return None;
    }
    let em = em as f64;
    let pad = PAD as f64;
    let mut cx = RenderContext::new(w, h);
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    cx.set_paint(AlphaColor::<Srgb>::from_rgba8(r, g, b, a));
    for item in &list.items {
        match item {
            DisplayItem::GlyphPath {
                x,
                y,
                scale,
                font,
                char_code,
                ..
            } => {
                let Some(cached) = state.font(font) else {
                    continue;
                };
                let Some(ch) = char::from_u32(*char_code) else {
                    continue;
                };
                let Some(gid) = cached.font.charmap().map(ch) else {
                    continue;
                };
                let Some(glyph) = cached.font.outline_glyphs().get(gid) else {
                    continue;
                };
                let k = em * scale / cached.upem;
                let at = Affine::new([k, 0.0, 0.0, -k, x * em + pad, y * em + pad]);
                let mut path = BezPath::new();
                if glyph
                    .draw(
                        DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                        &mut Pen {
                            path: &mut path,
                            at,
                        },
                    )
                    .is_ok()
                {
                    cx.fill_path(&path);
                }
            }
            DisplayItem::Line {
                x,
                y,
                width,
                thickness,
                ..
            } => {
                let t = (thickness * em).max(1.0);
                let (x0, y0) = (x * em + pad, y * em + pad - t / 2.0);
                cx.fill_rect(&Rect::new(x0, y0, x0 + width * em, y0 + t));
            }
            DisplayItem::Rect {
                x,
                y,
                width,
                height,
                ..
            } => {
                let (x0, y0) = (x * em + pad, y * em + pad);
                cx.fill_rect(&Rect::new(x0, y0, x0 + width * em, y0 + height * em));
            }
            DisplayItem::Path {
                x,
                y,
                commands,
                fill,
                ..
            } => {
                let (ox, oy) = (x * em + pad, y * em + pad);
                let p = |px: f64, py: f64| (ox + px * em, oy + py * em);
                // Each subpath on its own, as ratex-render does: stretchy arrows mix windings.
                let mut path = BezPath::new();
                let flush = |path: &mut BezPath, cx: &mut RenderContext| {
                    if path.elements().is_empty() {
                        return;
                    }
                    if *fill {
                        cx.fill_path(path);
                    } else {
                        cx.set_stroke(Stroke::new(1.5));
                        cx.stroke_path(path);
                    }
                    *path = BezPath::new();
                };
                for c in commands {
                    match *c {
                        PathCommand::MoveTo { x, y } => {
                            if *fill {
                                flush(&mut path, &mut cx);
                            }
                            path.move_to(p(x, y));
                        }
                        PathCommand::LineTo { x, y } => path.line_to(p(x, y)),
                        PathCommand::QuadTo { x1, y1, x, y } => path.quad_to(p(x1, y1), p(x, y)),
                        PathCommand::CubicTo {
                            x1,
                            y1,
                            x2,
                            y2,
                            x,
                            y,
                        } => path.curve_to(p(x1, y1), p(x2, y2), p(x, y)),
                        PathCommand::Close => path.close_path(),
                    }
                }
                flush(&mut path, &mut cx);
            }
        }
    }
    cx.flush();
    let mut pixmap = Pixmap::new(w, h);
    cx.render_with(
        &mut pixmap,
        &mut state.resources,
        vello_cpu::RasterizerSettings::default(),
    );
    state.note_render();
    Some(ColorImage::from_rgba_premultiplied(
        [w as usize, h as usize],
        pixmap.data_as_u8_slice(),
    ))
}

#[cfg(test)]
fn raster(list: &DisplayList, em: f32, color: Color32) -> Option<ColorImage> {
    let mut state = RasterizerState::default();
    raster_with(&mut state, list, em, color)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_render(
        ctx: &egui::Context,
        tex: &str,
        fallback: Option<&str>,
        display: bool,
        priority: Priority,
    ) -> Result<Math, String> {
        let start = std::time::Instant::now();
        loop {
            let res = match priority {
                Priority::Live => render_live(ctx, tex, fallback, display, 24.0, Color32::BLACK),
                Priority::Batch => {
                    render_with(ctx, tex, fallback, display, 24.0, Color32::BLACK, priority)
                }
            };
            match &res {
                Err(e) if e == PENDING => {
                    assert!(start.elapsed() < std::time::Duration::from_secs(5));
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                _ => return res,
            }
        }
    }

    #[test]
    fn lays_out_the_palette_and_macros() {
        let bad: Vec<String> = crate::writing::symbols::symbols()
            .iter()
            .filter(|s| layout(&s.tex, false).is_err())
            .map(|s| s.tex.clone())
            .collect();
        // RaTeX drew all but `\!` in the M1 spike.
        assert!(bad.len() <= 2, "{bad:?}");
        set_macros(BTreeMap::from([
            ("\\R".to_owned(), "\\mathbb{R}".to_owned()),
            (
                "\\norm".to_owned(),
                "\\left\\lVert #1 \\right\\rVert".to_owned(),
            ),
        ]));
        assert!(layout("f: \\R \\to \\R, \\norm{x}", false).is_ok());
        assert!(layout("\\frac{a}{", false).is_err());
        let list = layout("\\sqrt{x^2+1}", true).unwrap();
        let img = raster(&list, 40.0, Color32::BLACK).unwrap();
        assert!(
            img.pixels.iter().any(|p| p.a() > 200),
            "something was drawn"
        );
    }

    #[test]
    fn uncached_math_is_rendered_by_a_worker() {
        set_macros(BTreeMap::new());
        let ctx = egui::Context::default();
        let tex = "\\sum_{n=1}^{42} n^2";
        assert!(render(&ctx, tex, true, 24.0, Color32::BLACK).is_err());
        let start = std::time::Instant::now();
        loop {
            if render(&ctx, tex, true, 24.0, Color32::BLACK).is_ok() {
                break;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        #[cfg(target_os = "linux")]
        assert!(std::fs::read_dir("/proc/self/task").unwrap().any(|entry| {
            std::fs::read_to_string(entry.unwrap().path().join("comm"))
                .is_ok_and(|name| name.starts_with("math-render"))
        }));
        CACHE.with_borrow(|c| assert!(c.bytes <= MAX_BYTES));
    }

    #[test]
    fn a_formula_in_use_is_the_last_to_be_evicted() {
        set_macros(BTreeMap::from([("\\lru".to_owned(), "x".to_owned())]));
        let ctx = egui::Context::default();
        let done = |tex: &str| {
            let start = std::time::Instant::now();
            while render(&ctx, tex, true, 24.0, Color32::BLACK).is_err() {
                assert!(start.elapsed() < std::time::Duration::from_secs(5));
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        done("a+1");
        done("b+2");
        done("a+1");
        CACHE.with_borrow(|c| {
            let most_recent = c
                .done
                .iter()
                .max_by_key(|(_, entry)| entry.tick)
                .map(|(k, _)| &*k.tex);
            assert_eq!(most_recent, Some("a+1"));
        });
    }

    #[test]
    fn excessive_math_images_are_rejected_before_allocation() {
        let mut list = layout("x", true).unwrap();
        list.width = 1_000_000_000.0;
        list.height = 1_000_000_000.0;
        assert!(raster(&list, 4096.0, Color32::BLACK).is_none());
    }

    #[test]
    fn wr1_paired_delimiter_default_arg_and_mathtools_render_through_ratex() {
        let defs = crate::writing::math::collect_macro_defs(
            r"\DeclarePairedDelimiter{\set}{\{}{\}}
\newcommand{\vect}[2][x]{#1_{#2}}
\newcommand{\R}{\mathbb{R}}
\providecommand{\Z}{\mathbb{Z}}",
        );
        set_macro_defs(defs);
        assert!(layout(r"\set{x \in \R}", false).is_ok());
        assert!(layout(r"\set*{x \in \R}", true).is_ok());
        assert!(layout(r"\set[\big]{x \in \Z}", true).is_ok());
        assert!(layout(r"\vect[y]i + \vect\alpha", false).is_ok());

        // All required mathtools environments parse and lay out cleanly after `math_at`.
        let samples = [
            r"\begin{dcases} \frac{1}{2} & x > 0 \\ 0 & x \le 0 \end{dcases}",
            r"\begin{dcases*} \frac{1}{2} & if $x > 0$ \\ 0 & otherwise \end{dcases*}",
            r"\begin{rcases} a & b \\ c & d \end{rcases}",
            r"\begin{pmatrix*}[r] -1 & 2 \\ 3 & -4 \end{pmatrix*}",
            r"\begin{bmatrix*}[l] 1 & 2 \\ 3 & 4 \end{bmatrix*}",
            r"\begin{Bmatrix*}[c] 1 & 2 \\ 3 & 4 \end{Bmatrix*}",
            r"\begin{vmatrix*}[r] 1 & 2 \\ 3 & 4 \end{vmatrix*}",
            r"\begin{Vmatrix*}[r] 1 & 2 \\ 3 & 4 \end{Vmatrix*}",
            r"\begin{smallmatrix*}[r] -1 & 2 \\ 3 & -4 \end{smallmatrix*}",
            r"\begin{multlined}[t] a + b \\ + c + d \end{multlined}",
        ];
        for sample in samples {
            let d = crate::editor::buffer::Doc::new(sample);
            let pos = sample.find('}').unwrap() + 2;
            let span = crate::writing::math::math_at(&d, pos)
                .unwrap_or_else(|| panic!("math_at failed for: {sample}"));
            assert!(
                layout(&span.tex, span.display).is_ok(),
                "RaTeX layout failed for `{sample}` -> `{}`: {:?}",
                span.tex,
                layout(&span.tex, span.display).err()
            );
        }
    }

    #[test]
    fn wr1_fault_isolation_records_bad_macros_and_clears_on_macro_gen_advance() {
        // Override built-in `\vec` with an unsupported command + include a valid macro `\R`.
        let defs = crate::writing::math::collect_macro_defs(
            r"\newcommand{\R}{\mathbb{R}}
\renewcommand{\vec}[1]{\unsupportedprimitive{#1}}",
        );
        set_macro_defs(defs);
        let gen1 = macro_gen();
        assert!(bad_macros().is_empty());

        // Formula referencing both `\R` and broken `\vec`: fault isolation drops `\vec`,
        // falls back to built-in `\vec`, succeeds, and records `\vec` in `bad_macros`.
        assert!(layout(r"\vec{x} \in \R", false).is_ok());
        assert_eq!(bad_macros(), vec!["\\vec".to_owned()]);

        // Also works end-to-end through the worker thread.
        let ctx = egui::Context::default();
        let defs_worker = crate::writing::math::collect_macro_defs(
            r"\newcommand{\R}{\mathbb{R}}
\renewcommand{\hat}[1]{\unsupportedprimitive{#1}}",
        );
        set_macro_defs(defs_worker);
        assert!(
            bad_macros().is_empty(),
            "advancing macro_gen clears bad_macros"
        );
        assert!(macro_gen() > gen1);
        assert!(wait_render(&ctx, r"\hat{x} \in \R", None, false, Priority::Live).is_ok());
        assert_eq!(bad_macros(), vec!["\\hat".to_owned()]);

        // Updating macros advances `macro_gen` and clears `bad_macros`.
        set_macro_defs(crate::writing::math::collect_macro_defs(
            r"\newcommand{\R}{\mathbb{R}}",
        ));
        assert!(bad_macros().is_empty());
    }

    #[test]
    fn wr2_single_job_fallback_renders_without_polluting_error_ring() {
        set_macro_defs(crate::writing::math::collect_macro_defs(
            r"\newcommand{\R}{\mathbb{R}}",
        ));
        let ctx = egui::Context::default();
        CACHE.with_borrow_mut(|c| c.errors.clear());

        // 1. Custom macro `\R` with fallback `"x \\in "` succeeds via raw_tex!
        let m_raw = wait_render(&ctx, r"x \in \R", Some(r"x \in "), false, Priority::Live)
            .expect("custom macro should render via raw_tex");
        assert!(m_raw.size.x > 10.0);

        // 2. Incomplete command `\al` with fallback `"x = "` succeeds via fallback in one job,
        // without adding an entry to `errors`!
        let m_fb = wait_render(&ctx, r"x = \al", Some("x = "), false, Priority::Live)
            .expect("incomplete command should render via single-job fallback");
        assert!(m_fb.size.x > 5.0);
        CACHE.with_borrow(|c| {
            assert!(
                !c.errors.iter().any(|e| &*e.key.tex == r"x = \al"),
                "successful fallback must not pollute errors ring"
            );
        });
    }

    #[test]
    fn wr3_prelude_adjusted_error_offsets_and_aspect_preserving_fit() {
        set_macro_defs(crate::writing::math::collect_macro_defs(
            r"\newcommand{\R}{\mathbb{R}}",
        ));
        let err = layout(r"\R + \unknowncmd", false).unwrap_err();
        // `\R + ` is 5 chars; without prelude adjustment this would be ~25+ because of `\def\R{\mathbb{R}}`.
        assert!(
            err.contains("position 5:") || err.contains("position 4:"),
            "error position should point into user tex, not prelude: {err}"
        );
        // Multi-byte UTF-8 in the prelude must still subtract exact byte length cleanly.
        set_macro_defs(crate::writing::math::collect_macro_defs(
            "\\newcommand{\\eu}{\\text{€€€}}",
        ));
        let err_utf8 = layout(r"\eu + \unknowncmd", false).unwrap_err();
        assert!(
            err_utf8.contains("position 6:") || err_utf8.contains("position 5:"),
            "UTF-8 prelude must adjust error position cleanly: {err_utf8}"
        );

        assert_eq!(
            fit_size(vec2(800.0, 100.0), vec2(400.0, 200.0)),
            vec2(400.0, 50.0)
        );
        assert_eq!(
            fit_size(vec2(200.0, 50.0), vec2(400.0, 200.0)),
            vec2(200.0, 50.0)
        );
        assert_eq!(
            fit_size(vec2(300.0, 400.0), vec2(400.0, 200.0)),
            vec2(150.0, 200.0)
        );
        assert_eq!(
            fit_preview(vec2(1000.0, 100.0), vec2(1000.0, 500.0)),
            vec2(700.0, 70.0)
        );
    }

    #[test]
    fn wr4_rasterizer_reuses_fonts_and_resets_resources_every_500_renders() {
        let mut state = RasterizerState::default();
        let list = layout("x + y", false).unwrap();
        let img1 = raster_with(&mut state, &list, 20.0, Color32::BLACK).unwrap();
        assert!(img1.pixels.iter().any(|p| p.a() > 200));
        let cached_fonts_after_first = state.fonts.len();
        assert!(cached_fonts_after_first >= 1);
        assert_eq!(state.renders, 1);
        assert_eq!(state.resets, 0);

        let tiny = layout("x", false).unwrap();
        for _ in 1..RESOURCES_RESET_EVERY {
            assert!(raster_with(&mut state, &tiny, 12.0, Color32::BLACK).is_some());
        }
        assert_eq!(state.resets, 1);
        assert_eq!(state.renders, 0);
        // Cached fonts survive the `vello_cpu::Resources` reset.
        assert_eq!(state.fonts.len(), cached_fonts_after_first);
    }

    #[test]
    fn wr4_two_lane_queue_priority_errors_ring_and_scoped_invalidation() {
        // 1. Two-lane queue: `Live` preempts `Batch`, latest-wins overwrites stale `Live`,
        // and `Batch` enforces capacity cap.
        let q: WorkQueue<u32> = WorkQueue::new(2);
        assert!(matches!(
            q.push(1, Priority::Batch),
            PushResult::Enqueued(None)
        ));
        assert!(matches!(
            q.push(2, Priority::Batch),
            PushResult::Enqueued(None)
        ));
        assert!(matches!(q.push(3, Priority::Batch), PushResult::Full(3)));
        assert!(matches!(
            q.push(10, Priority::Live),
            PushResult::Enqueued(None)
        ));
        assert!(matches!(
            q.push(20, Priority::Live),
            PushResult::Enqueued(Some(10))
        ));
        assert_eq!(q.try_pop(), Some(20));
        assert_eq!(q.try_pop(), Some(1));
        assert_eq!(q.try_pop(), Some(2));
        assert_eq!(q.try_pop(), None);

        // 2. Separate 64-entry `errors` ring never evicts cached textures in `done`,
        // and scoped invalidation preserves unaffected formulas.
        let ctx = egui::Context::default();
        set_macro_defs(crate::writing::math::collect_macro_defs(
            r"\newcommand{\R}{\mathbb{R}}
\newcommand{\Q}{\mathbb{Q}}",
        ));
        assert!(wait_render(&ctx, r"\R + 1", None, false, Priority::Batch).is_ok());
        assert!(wait_render(&ctx, r"\Q + 1", None, false, Priority::Batch).is_ok());

        // Fill the error ring past 64 entries.
        CACHE.with_borrow_mut(|c| {
            for i in 0..80 {
                let k = Key::new(
                    &format!("\\baderr{i}"),
                    None,
                    false,
                    24.0,
                    Color32::BLACK,
                    1.0,
                );
                push_error_ring(&mut c.errors, k, "err".into(), vec![format!("\\baderr{i}")]);
            }
            assert_eq!(c.errors.len(), MAX_ERRORS);
            assert!(c.done.keys().any(|k| &*k.tex == r"\R + 1"));
            assert!(c.done.keys().any(|k| &*k.tex == r"\Q + 1"));
        });

        // Modifying `\Q` evicts `\Q + 1` while keeping `\R + 1` cached!
        set_macro_defs(crate::writing::math::collect_macro_defs(
            r"\newcommand{\R}{\mathbb{R}}
\newcommand{\Q}{\mathbf{Q}}",
        ));
        CACHE.with_borrow(|c| {
            assert!(
                c.done.keys().any(|k| &*k.tex == r"\R + 1"),
                "unrelated macro change must not evict \\R + 1"
            );
            assert!(
                !c.done.keys().any(|k| &*k.tex == r"\Q + 1"),
                "changed macro \\Q must evict \\Q + 1"
            );
        });
    }

    #[test]
    fn review_regressions_isolation_infinite_loop_preexpanded_mathtools_and_nan_guard() {
        // 1. Infinite recursive `\def` triggers RaTeX `Too many expansions` and must be quarantined!
        let loop_defs = crate::writing::math::collect_macro_defs(
            r"\newcommand{\infmac}{\infmac}
\newcommand{\R}{\mathbb{R}}",
        );
        set_macro_defs(loop_defs);
        assert!(layout(r"\infmac", false).is_err());
        assert_eq!(
            bad_macros(),
            vec!["\\infmac".to_owned()],
            "infinite recursive macro must be quarantined into bad_macros"
        );

        // 2. Broken `default_arg` built-in override (`\sqrt`) is isolated in Phase C and falls
        // back cleanly to built-in `\sqrt[3]{x}`!
        let override_defs = crate::writing::math::collect_macro_defs(
            r"\renewcommand{\sqrt}[2][2]{\unsupportedroot{#1}{#2}}",
        );
        set_macro_defs(override_defs);
        assert!(layout(r"\sqrt[3]{x}", false).is_ok());
        assert_eq!(bad_macros(), vec!["\\sqrt".to_owned()]);

        // 3. Remaining mathtools envs + `\textbf` in `dcases*` + `\abs{x}y` + `\wrap{k}` all lay out!
        let macro_defs = crate::writing::math::collect_macro_defs(
            r"\DeclarePairedDelimiter{\abs}{\lvert}{\rvert}
\DeclarePairedDelimiter{\eval}{.}{\rvert}
\DeclarePairedDelimiter{\emptyleft}{}{\rvert}
\newcommand{\vect}[2][x]{\mathbf#1_{#2}}
\newcommand{\wrap}[1]{\vect[y]#1}",
        );
        set_macro_defs(macro_defs);
        for formula in [
            r"\abs{x}y + \abs*{x}dx + \abs[\big]{x}dt",
            r"\eval[]{x} + \emptyleft*{x}",
            r"\wrap{k}",
        ] {
            assert!(
                layout(formula, false).is_ok(),
                "layout failed for `{formula}`: {:?}",
                layout(formula, false).err()
            );
        }
        for sample in [
            r"\begin{matrix*}[r] -1 & 2 \\ 3 & -4 \end{matrix*}",
            r"\begin{cases*} x & if $x > 0$ \\ 0 & otherwise \end{cases*}",
            r"\begin{dcases*} x^2 & \textbf{if} $x > 0$ \\ 0 & \text{if } $x \le 0$ \end{dcases*}",
            r"\begin{rcases*} a & if $a > 0$ \\ b & else \end{rcases*}",
            r"\begin{drcases} \frac{1}{2} & a \\ 0 & b \end{drcases}",
            r"\begin{drcases*} \frac{1}{2} & if $a > 0$ \\ 0 & else \end{drcases*}",
            r"\begin{aligned} a &= b \\ c &= d \end{aligned}",
            r"\begin{gathered} a + b \\ c + d \end{gathered}",
            r"\begin{alignedat}{2} a &= b & c &= d \end{alignedat}",
        ] {
            let d = crate::editor::buffer::Doc::new(sample);
            let pos = sample.find('}').unwrap() + 2;
            let span = crate::writing::math::math_at(&d, pos)
                .unwrap_or_else(|| panic!("math_at failed for: {sample}"));
            assert!(
                layout(&span.tex, span.display).is_ok(),
                "RaTeX layout failed for `{sample}` -> `{}`: {:?}",
                span.tex,
                layout(&span.tex, span.display).err()
            );
        }

        // 4. Non-finite / zero `em` or `NaN` dimensions return `None` without panicking.
        let mut list = layout("x", false).unwrap();
        assert!(raster(&list, 0.0, Color32::BLACK).is_none());
        assert!(raster(&list, f32::NAN, Color32::BLACK).is_none());
        list.width = f64::NAN;
        assert!(raster(&list, 20.0, Color32::BLACK).is_none());

        // 5. Rapid `render_live` burst evicts superseded live jobs without sticking in `pending`.
        let ctx = egui::Context::default();
        for i in 0..25 {
            let _ = render_live(
                &ctx,
                &format!("x^{{{i}}} + y^{{{i}}}"),
                None,
                false,
                24.0,
                Color32::BLACK,
            );
        }
        // Re-requesting an earlier evicted formula must still complete (never stuck in `pending`).
        assert!(wait_render(&ctx, "x^{0} + y^{0}", None, false, Priority::Live).is_ok());
        assert!(wait_render(&ctx, "x^{24} + y^{24}", None, false, Priority::Live).is_ok());
    }
}
