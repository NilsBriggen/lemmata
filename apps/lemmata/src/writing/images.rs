//! Project image thumbnails for hover cards (`ED-13`) and `FigureDialog` (`WR-6`), decoded on a
//! shared 2-thread worker pool and held in a 32 MiB LRU cache invalidated by `generation`,
//! `STAT_TTL` (2 s), and `invalidate_path` (image `FilesChanged` events).

use eframe::egui::{self, ColorImage, TextureHandle};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime};

/// How long a cached `fs::metadata` check stays valid before re-checking disk (`ED-13`, `WR-6`).
pub const STAT_TTL: Duration = Duration::from_secs(2);

/// Maximum decoded pixel bytes kept in the thumbnail LRU cache (32 MiB, `WR-6`).
const MAX_BYTES: usize = 32 << 20;
/// Maximum failed/empty metadata entries retained so negative cache cannot grow unbounded.
const MAX_ENTRIES: usize = 256;
/// Fixed thumbnail worker pool size (`WR-6`).
const WORKER_THREADS: usize = 2;
/// Bounded worker queue capacity (`WR-6`).
const QUEUE_CAP: usize = 32;
/// A card shows at most 240 points: past this a photo's pixels only cost memory (12 MP is 48 MB).
const MAX_SIDE: usize = 1024;

/// The file's modified time and byte length when it was checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

enum SlotKind {
    Loading(Arc<Mutex<Option<Option<ColorImage>>>>),
    Ready {
        tex: Option<TextureHandle>,
        bytes: usize,
    },
}

struct Entry {
    kind: SlotKind,
    stamp: Option<Stamp>,
    checked_at: Instant,
    generation: u64,
    tick: u64,
    /// Whether this entry was checked under `trusted == true`. Used so toggling `trusted`
    /// from `false -> true` immediately re-evaluates previously blocked negative entries.
    trusted: bool,
    /// Project root under which `may_read(root, false, path)` was checked; if `trusted` is later
    /// revoked (`true -> false`) or `root` changes, entries without a matching `validated_root`
    /// must re-check `may_read` immediately before serving from cache.
    validated_root: Option<PathBuf>,
}

#[derive(Default)]
struct ImageCache {
    entries: HashMap<PathBuf, Entry>,
    bytes: usize,
    tick: u64,
    #[cfg(test)]
    stat_calls: usize,
}

impl ImageCache {
    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn remove_entry(&mut self, path: &Path) {
        if let Some(old) = self.entries.remove(path)
            && let SlotKind::Ready { bytes, .. } = old.kind
        {
            self.bytes = self.bytes.saturating_sub(bytes);
        }
    }

    /// Evicts least-recently-used `Ready` entries until `self.bytes + incoming <= MAX_BYTES`
    /// and total entry count stays within `MAX_ENTRIES`.
    fn evict_for(&mut self, protect: &Path, incoming_bytes: usize) {
        while self.bytes + incoming_bytes > MAX_BYTES {
            let victim = self
                .entries
                .iter()
                .filter(|(k, e)| {
                    k.as_path() != protect
                        && matches!(e.kind, SlotKind::Ready { bytes, .. } if bytes > 0)
                })
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| k.clone());
            let Some(key) = victim else { break };
            self.remove_entry(&key);
        }
        while self.entries.len() >= MAX_ENTRIES {
            let victim = self
                .entries
                .iter()
                .filter(|(k, e)| k.as_path() != protect && matches!(e.kind, SlotKind::Ready { .. }))
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| k.clone());
            let Some(key) = victim else { break };
            self.remove_entry(&key);
        }
    }
}

thread_local! {
    static CACHE: std::cell::RefCell<ImageCache> = Default::default();
}

struct Job {
    root: PathBuf,
    trusted: bool,
    path: PathBuf,
    cell: Arc<Mutex<Option<Option<ColorImage>>>>,
    ctx: egui::Context,
}

fn worker_pool() -> &'static mpsc::SyncSender<Job> {
    static POOL: OnceLock<mpsc::SyncSender<Job>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE_CAP);
        let rx = Arc::new(Mutex::new(rx));
        for idx in 0..WORKER_THREADS {
            let rx = rx.clone();
            // A worker that cannot start is left out: with none at all the channel is
            // disconnected and `try_send` reports it, so thumbnails degrade instead of
            // panicking on user data (`E-27`).
            let _ = std::thread::Builder::new()
                .name(format!("image-thumb-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                            guard.recv()
                        };
                        let Ok(job) = job else { break };
                        let img = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            if !lemmata_env::fs::may_read(&job.root, job.trusted, &job.path) {
                                return None;
                            }
                            lemmata_env::fs::read(&job.path)
                                .ok()
                                .and_then(|b| {
                                    crate::workspace::viewer::decode(
                                        &job.path.to_string_lossy(),
                                        &b,
                                    )
                                    .ok()
                                })
                                .map(shrink)
                        }))
                        .ok()
                        .flatten();
                        *job.cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(img);
                        job.ctx.request_repaint();
                    }
                })
                .expect("image thumbnail worker starts");
        }
        tx
    })
}

/// The image scaled down to `MAX_SIDE`, keeping its proportions.
fn shrink(img: ColorImage) -> ColorImage {
    let [w, h] = img.size;
    if w.max(h) <= MAX_SIDE {
        return img;
    }
    let k = MAX_SIDE as f32 / w.max(h) as f32;
    let (nw, nh) = (
        ((w as f32 * k) as u32).max(1),
        ((h as f32 * k) as u32).max(1),
    );
    let raw: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
    let Some(src) = image::RgbaImage::from_raw(w as u32, h as u32, raw) else {
        return img;
    };
    let small = image::imageops::thumbnail(&src, nw, nh);
    ColorImage::from_rgba_premultiplied([nw as usize, nh as usize], small.as_raw())
}

/// Decode state for a thumbnail image.
#[derive(Clone)]
pub enum State {
    Loading,
    Ready(TextureHandle),
    Failed,
}

/// Drops a specific image path from the thumbnail cache (e.g. on a `FilesChanged` event).
/// Accepts either an exact cached path or a project-relative suffix.
#[allow(dead_code)]
pub fn invalidate_path(path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    CACHE.with_borrow_mut(|cache| {
        if cache.entries.contains_key(path) {
            cache.remove_entry(path);
            return;
        }
        if path.is_relative() {
            let matching: Vec<PathBuf> = cache
                .entries
                .keys()
                .filter(|k| k.ends_with(path))
                .cloned()
                .collect();
            for key in matching {
                cache.remove_entry(&key);
            }
        }
    });
}

/// Clears the entire thumbnail cache (e.g. when switching projects).
#[allow(dead_code)]
pub fn invalidate_all() {
    CACHE.with_borrow_mut(|cache| {
        cache.entries.clear();
        cache.bytes = 0;
    });
}

/// The image's texture once it is decoded; None while loading or if it can't be read.
#[cfg(test)]
pub fn get(ctx: &egui::Context, root: &Path, trusted: bool, path: &Path) -> Option<TextureHandle> {
    match state(ctx, root, trusted, path) {
        State::Ready(t) => Some(t),
        State::Loading | State::Failed => None,
    }
}

/// Backward-compatible wrapper around `state_with_gen` using generation `0`.
#[cfg(test)]
pub fn state(ctx: &egui::Context, root: &Path, trusted: bool, path: &Path) -> State {
    state_with_gen(ctx, root, trusted, path, 0)
}

/// Polls a `Loading` entry (if present), transitioning it into `Ready` with LRU eviction once
/// the worker thread delivers its result.
fn poll_entry(cache: &mut ImageCache, ctx: &egui::Context, path: &Path) -> State {
    let finished = {
        let Some(entry) = cache.entries.get(path) else {
            return State::Failed;
        };
        match &entry.kind {
            SlotKind::Loading(cell) => match cell.lock() {
                Ok(mut g) => g.take(),
                Err(e) => e.into_inner().take().or(Some(None)),
            },
            SlotKind::Ready { .. } => {
                let tick = cache.next_tick();
                let entry = cache.entries.get_mut(path).unwrap();
                entry.tick = tick;
                return match &entry.kind {
                    SlotKind::Ready { tex: Some(t), .. } => State::Ready(t.clone()),
                    SlotKind::Ready { tex: None, .. } => State::Failed,
                    SlotKind::Loading(..) => State::Loading,
                };
            }
        }
    };
    let Some(img) = finished else {
        return State::Loading;
    };
    let tex =
        img.map(|i| ctx.load_texture(path.to_string_lossy(), i, egui::TextureOptions::LINEAR));
    let bytes = tex
        .as_ref()
        .map_or(0, |t| t.size().iter().product::<usize>() * 4);
    cache.evict_for(path, bytes);
    let tick = cache.next_tick();
    cache.bytes += bytes;
    if let Some(entry) = cache.entries.get_mut(path) {
        entry.tick = tick;
        entry.kind = SlotKind::Ready {
            tex: tex.clone(),
            bytes,
        };
    }
    tex.map_or(State::Failed, State::Ready)
}

/// Records a throttled negative cache entry so hovering missing/blocked files never spams
/// `canonicalize()`/`metadata()` syscalls every UI frame within `STAT_TTL`.
fn cache_failed(
    cache: &mut ImageCache,
    root: &Path,
    trusted: bool,
    path: &Path,
    generation: u64,
    now: Instant,
) {
    cache.remove_entry(path);
    cache.evict_for(path, 0);
    let tick = cache.next_tick();
    cache.entries.insert(
        path.to_owned(),
        Entry {
            kind: SlotKind::Ready {
                tex: None,
                bytes: 0,
            },
            stamp: None,
            checked_at: now,
            generation,
            tick,
            trusted,
            validated_root: (!trusted).then(|| root.to_owned()),
        },
    );
}

/// The image's current load state so hover cards and `FigureDialog` can distinguish loading from
/// failure. Enforces `lemmata_env::fs::may_read(root, trusted, path)` before consulting the cache
/// on miss/stale/revocation and again inside the worker thread before `lemmata_env::fs::read`.
/// Throttles `fs::metadata()` to at most once per `STAT_TTL` (2 s) or `generation` change.
pub fn state_with_gen(
    ctx: &egui::Context,
    root: &Path,
    trusted: bool,
    path: &Path,
    generation: u64,
) -> State {
    CACHE.with_borrow_mut(|cache| {
        // Fast path: fresh cached entry matching generation, TTL, and trust/root — zero syscalls.
        let is_fresh = cache.entries.get(path).is_some_and(|e| {
            let trust_ok = if trusted {
                e.trusted
                    || matches!(
                        e.kind,
                        SlotKind::Ready { tex: Some(_), .. } | SlotKind::Loading(_)
                    )
            } else {
                e.validated_root.as_deref() == Some(root)
            };
            e.generation == generation && e.checked_at.elapsed() < STAT_TTL && trust_ok
        });
        if is_fresh {
            return poll_entry(cache, ctx, path);
        }

        #[cfg(test)]
        {
            cache.stat_calls += 1;
        }
        let now = Instant::now();
        // Cache miss, TTL expiry, generation change, or trust change: re-verify `may_read`.
        if !lemmata_env::fs::may_read(root, trusted, path) {
            cache_failed(cache, root, trusted, path, generation, now);
            return State::Failed;
        }

        let meta = std::fs::metadata(path).ok();
        if !meta.as_ref().is_some_and(|m| m.is_file()) {
            cache_failed(cache, root, trusted, path, generation, now);
            return State::Failed;
        }
        let stamp = meta.map(|m| Stamp {
            modified: m.modified().ok(),
            len: m.len(),
        });

        // If we already hold this exact file version (`stamp`), just refresh metadata timestamps
        // without re-decoding the image!
        let same_stamp = cache.entries.get(path).is_some_and(|e| e.stamp == stamp);
        if same_stamp {
            if let Some(entry) = cache.entries.get_mut(path) {
                entry.checked_at = now;
                entry.generation = generation;
                entry.trusted = trusted;
                if !trusted {
                    entry.validated_root = Some(root.to_owned());
                }
            }
            return poll_entry(cache, ctx, path);
        }

        // File is new or changed on disk: drop any old texture and enqueue a worker decode.
        cache.remove_entry(path);
        let cell = Arc::new(Mutex::new(None));
        let job = Job {
            root: root.to_owned(),
            trusted,
            path: path.to_owned(),
            cell: cell.clone(),
            ctx: ctx.clone(),
        };
        if worker_pool().try_send(job).is_err() {
            // Worker queue is temporarily full: ask to retry on a subsequent frame without
            // inserting a permanently stuck `Loading` slot.
            ctx.request_repaint();
            return State::Loading;
        }
        cache.evict_for(path, 0);
        let tick = cache.next_tick();
        cache.entries.insert(
            path.to_owned(),
            Entry {
                kind: SlotKind::Loading(cell),
                stamp,
                checked_at: now,
                generation,
                tick,
                trusted,
                validated_root: (!trusted).then(|| root.to_owned()),
            },
        );
        poll_entry(cache, ctx, path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_written_after_a_failed_read_or_changed_is_read_again() {
        let d = crate::testing::tempdir().unwrap();
        let f = d.path().join("plot.png");
        let ctx = egui::Context::default();
        let wait = |want: Option<[usize; 2]>| {
            let start = Instant::now();
            loop {
                let got = get(&ctx, d.path(), false, &f).map(|t| t.size());
                if got == want {
                    return;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "{got:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        assert!(get(&ctx, d.path(), false, &f).is_none());
        std::thread::sleep(Duration::from_millis(50));
        let png = |w: u32| image::RgbaImage::new(w, 2).save(&f).unwrap();
        png(4);
        wait(Some([4, 2]));
        std::thread::sleep(Duration::from_millis(1100));
        png(6);
        wait(Some([6, 2]));
    }

    #[test]
    fn large_images_are_held_at_card_size() {
        let big = ColorImage::filled([3000, 1000], egui::Color32::RED);
        let small = shrink(big);
        assert_eq!(small.size, [1024, 341]);
        assert_eq!(small.pixels[0], egui::Color32::RED);
        let icon = ColorImage::filled([64, 64], egui::Color32::BLUE);
        assert_eq!(shrink(icon).size, [64, 64]);
    }

    #[test]
    fn poisoned_loading_slot_recovers_without_panicking() {
        let d = crate::testing::tempdir().unwrap();
        let ctx = egui::Context::default();

        // Case 1: worker poisoned the mutex after writing `Some(None)`.
        let f1 = d.path().join("poisoned_written.png");
        std::fs::write(&f1, b"").unwrap();
        let cell1: Arc<Mutex<Option<Option<ColorImage>>>> = Arc::new(Mutex::new(None));
        let c1 = cell1.clone();
        let _ = std::thread::spawn(move || {
            let mut guard = c1.lock().unwrap();
            *guard = Some(None);
            panic!("simulated image decode panic after writing");
        })
        .join();
        assert!(cell1.is_poisoned());
        let meta1 = std::fs::metadata(&f1).unwrap();
        let stamp1 = Some(Stamp {
            modified: meta1.modified().ok(),
            len: meta1.len(),
        });
        CACHE.with_borrow_mut(|cache| {
            cache.entries.insert(
                f1.clone(),
                Entry {
                    kind: SlotKind::Loading(cell1),
                    stamp: stamp1,
                    checked_at: Instant::now(),
                    generation: 0,
                    tick: 0,
                    trusted: false,
                    validated_root: Some(d.path().to_owned()),
                },
            );
        });
        assert!(matches!(state(&ctx, d.path(), false, &f1), State::Failed));

        // Case 2: worker poisoned the mutex *before* writing `Some(...)` (inner stays `None`).
        // Must still resolve to `State::Failed` instead of staying stuck in `State::Loading`.
        let f2 = d.path().join("poisoned_empty.png");
        std::fs::write(&f2, b"").unwrap();
        let cell2: Arc<Mutex<Option<Option<ColorImage>>>> = Arc::new(Mutex::new(None));
        let c2 = cell2.clone();
        let _ = std::thread::spawn(move || {
            let _guard = c2.lock().unwrap();
            panic!("simulated image decode panic before writing");
        })
        .join();
        assert!(cell2.is_poisoned());
        let meta2 = std::fs::metadata(&f2).unwrap();
        let stamp2 = Some(Stamp {
            modified: meta2.modified().ok(),
            len: meta2.len(),
        });
        CACHE.with_borrow_mut(|cache| {
            cache.entries.insert(
                f2.clone(),
                Entry {
                    kind: SlotKind::Loading(cell2),
                    stamp: stamp2,
                    checked_at: Instant::now(),
                    generation: 0,
                    tick: 0,
                    trusted: false,
                    validated_root: Some(d.path().to_owned()),
                },
            );
        });
        assert!(matches!(state(&ctx, d.path(), false, &f2), State::Failed));
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_image_hover_blocks_external_symlinks_fifos_and_cache_after_revocation() {
        let proj = crate::testing::tempdir().unwrap();
        let outside = crate::testing::tempdir().unwrap();
        std::fs::create_dir_all(proj.path().join("figs")).unwrap();
        let secret_png = outside.path().join("secret.png");
        image::RgbaImage::new(4, 2).save(&secret_png).unwrap();
        let leak = proj.path().join("figs/leak.png");
        std::os::unix::fs::symlink(&secret_png, &leak).unwrap();
        let fifo = proj.path().join("figs/pipe.png");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );

        let ctx = egui::Context::default();
        // Untrusted: external symlink and FIFO fail immediately without blocking.
        assert!(matches!(
            state(&ctx, proj.path(), false, &leak),
            State::Failed
        ));
        assert!(matches!(
            state(&ctx, proj.path(), false, &fifo),
            State::Failed
        ));

        // Trusted: external symlink loads and populates `CACHE`.
        let start = Instant::now();
        loop {
            match state(&ctx, proj.path(), true, &leak) {
                State::Ready(tex) => {
                    assert_eq!(tex.size(), [4, 2]);
                    break;
                }
                State::Loading => {
                    assert!(start.elapsed() < Duration::from_secs(5));
                    std::thread::sleep(Duration::from_millis(10));
                }
                State::Failed => panic!("expected trusted external image symlink to load"),
            }
        }

        // Revoking trust must immediately block even though `CACHE` still holds the entry.
        assert!(matches!(
            state(&ctx, proj.path(), false, &leak),
            State::Failed
        ));
    }

    #[test]
    fn wr6_stat_ttl_generation_and_invalidate_path_throttle_metadata_syscalls() {
        invalidate_all();
        let d = crate::testing::tempdir().unwrap();
        let f = d.path().join("chart.png");
        image::RgbaImage::new(8, 4).save(&f).unwrap();
        let ctx = egui::Context::default();

        CACHE.with_borrow_mut(|c| c.stat_calls = 0);
        // Load image under generation 1.
        let start = Instant::now();
        loop {
            if let State::Ready(tex) = state_with_gen(&ctx, d.path(), false, &f, 1) {
                assert_eq!(tex.size(), [8, 4]);
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        let stats_after_load = CACHE.with_borrow(|c| c.stat_calls);
        assert_eq!(stats_after_load, 1, "only one stat needed for initial load");

        // 20 subsequent UI frames within `STAT_TTL` and same generation: ZERO `fs::metadata()` calls!
        for _ in 0..20 {
            assert!(matches!(
                state_with_gen(&ctx, d.path(), false, &f, 1),
                State::Ready(_)
            ));
        }
        assert_eq!(
            CACHE.with_borrow(|c| c.stat_calls),
            stats_after_load,
            "zero per-frame metadata syscalls within STAT_TTL"
        );

        // Overwrite image and bump generation -> immediately re-stats and reloads!
        image::RgbaImage::new(12, 4).save(&f).unwrap();
        let start = Instant::now();
        loop {
            if let State::Ready(tex) = state_with_gen(&ctx, d.path(), false, &f, 2)
                && tex.size() == [12, 4]
            {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(CACHE.with_borrow(|c| c.stat_calls) > stats_after_load);

        // Overwrite image again and call `invalidate_path` -> immediately reloads even under same gen!
        image::RgbaImage::new(16, 4).save(&f).unwrap();
        invalidate_path(&f);
        let start = Instant::now();
        loop {
            if let State::Ready(tex) = state_with_gen(&ctx, d.path(), false, &f, 2)
                && tex.size() == [16, 4]
            {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }

        // Expired `STAT_TTL` with unchanged file re-stats once and serves the existing texture
        // immediately (without transitioning back to `Loading`).
        let stats_before_expiry = CACHE.with_borrow_mut(|c| {
            c.entries.get_mut(&f).unwrap().checked_at =
                Instant::now() - STAT_TTL - Duration::from_millis(5);
            c.stat_calls
        });
        assert!(matches!(
            state_with_gen(&ctx, d.path(), false, &f, 2),
            State::Ready(tex) if tex.size() == [16, 4]
        ));
        assert_eq!(
            CACHE.with_borrow(|c| c.stat_calls),
            stats_before_expiry + 1,
            "expired STAT_TTL re-checks metadata once"
        );

        // Missing files must also be throttled by `STAT_TTL` (no 60 FPS `stat()`/`canonicalize()` storm).
        let missing = d.path().join("does-not-exist.png");
        let stats_before_missing = CACHE.with_borrow(|c| c.stat_calls);
        for _ in 0..20 {
            assert!(matches!(
                state_with_gen(&ctx, d.path(), false, &missing, 2),
                State::Failed
            ));
        }
        assert_eq!(
            CACHE.with_borrow(|c| c.stat_calls),
            stats_before_missing + 1,
            "missing file must check disk at most once per STAT_TTL"
        );

        // Empty `invalidate_path("")` must be a no-op (never wipe unrelated cached entries).
        invalidate_path(Path::new(""));
        assert!(
            CACHE.with_borrow(|c| c.entries.contains_key(&f)),
            "empty invalidate_path must not wipe the cache"
        );
        // Relative suffix `invalidate_path("chart.png")` evicts the cached path cleanly.
        invalidate_path(Path::new("chart.png"));
        assert!(
            CACHE.with_borrow(|c| !c.entries.contains_key(&f)),
            "relative suffix invalidate_path must evict matching cached entry"
        );

        // Reload `f` for cross-project check.
        let start = Instant::now();
        loop {
            if matches!(
                state_with_gen(&ctx, d.path(), false, &f, 2),
                State::Ready(_)
            ) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }

        // Cross-project `may_read` enforcement: another untrusted project root must be blocked
        // immediately even though `f` is cached and fresh for `d.path()`.
        let other = crate::testing::tempdir().unwrap();
        assert!(matches!(
            state_with_gen(&ctx, other.path(), false, &f, 2),
            State::Failed
        ));

        #[cfg(target_os = "linux")]
        {
            let pool_threads = std::fs::read_dir("/proc/self/task")
                .unwrap()
                .filter(|entry| {
                    std::fs::read_to_string(entry.as_ref().unwrap().path().join("comm"))
                        .is_ok_and(|name| name.starts_with("image-thumb-"))
                })
                .count();
            assert_eq!(pool_threads, WORKER_THREADS);
        }
    }

    #[test]
    fn wr6_lru_cache_enforces_32_mib_cap_and_evicts_oldest_entries_first() {
        invalidate_all();
        let ctx = egui::Context::default();
        // Each 1024x1024 RGBA texture is exactly 4 MiB; 32 MiB holds at most 8 of them.
        let big = ColorImage::filled([1024, 1024], egui::Color32::BLUE);
        let paths: Vec<PathBuf> = (0..10)
            .map(|i| PathBuf::from(format!("/virtual/img_{i}.png")))
            .collect();

        CACHE.with_borrow_mut(|cache| {
            for (i, p) in paths.iter().enumerate() {
                let cell = Arc::new(Mutex::new(Some(Some(big.clone()))));
                let tick = cache.next_tick();
                cache.entries.insert(
                    p.clone(),
                    Entry {
                        kind: SlotKind::Loading(cell),
                        stamp: None,
                        checked_at: Instant::now(),
                        generation: 1,
                        tick,
                        trusted: false,
                        validated_root: Some(PathBuf::from("/virtual")),
                    },
                );
                assert!(matches!(poll_entry(cache, &ctx, p), State::Ready(_)));
                // Touch `img_0` after inserting `img_3` so `img_0` becomes MRU and `img_1` is LRU.
                if i == 3 {
                    assert!(matches!(
                        poll_entry(cache, &ctx, &paths[0]),
                        State::Ready(_)
                    ));
                }
                assert!(
                    cache.bytes <= MAX_BYTES,
                    "cache exceeded 32 MiB cap: {} > {}",
                    cache.bytes,
                    MAX_BYTES
                );
            }
            assert_eq!(cache.bytes, MAX_BYTES);
            assert!(
                cache.entries.contains_key(&paths[0]),
                "recently touched img_0 should survive eviction"
            );
            assert!(
                !cache.entries.contains_key(&paths[1]),
                "least recently used img_1 should be evicted"
            );
            assert!(
                !cache.entries.contains_key(&paths[2]),
                "second least recently used img_2 should be evicted"
            );
            assert!(cache.entries.contains_key(&paths[9]));
        });
        invalidate_all();
    }
}
