//! Project images for hover cards, read and decoded on a thread of their own; until one is ready
//! nothing shows, and the UI is asked to draw again when it is.

use eframe::egui::{self, ColorImage, TextureHandle};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The file's modified time when it was read: a changed one (a script wrote the plot again, or
/// the file appeared) reads it again.
type Stamp = Option<std::time::SystemTime>;

enum Slot {
    Loading(Arc<Mutex<Option<Option<ColorImage>>>>, Stamp),
    Ready(Option<TextureHandle>, Stamp),
}

thread_local! {
    static CACHE: std::cell::RefCell<HashMap<PathBuf, Slot>> = Default::default();
}

/// A card shows at most 240 points: past this a photo's pixels only cost memory (12 MP is 48 MB).
const MAX_SIDE: usize = 1024;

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

/// Decode state for a hover-card image.
#[derive(Clone)]
pub enum State {
    Loading,
    Ready(TextureHandle),
    Failed,
}

/// The image's texture once it is decoded; None while loading or if it can't be read.
#[cfg(test)]
pub fn get(ctx: &egui::Context, root: &Path, trusted: bool, path: &Path) -> Option<TextureHandle> {
    match state(ctx, root, trusted, path) {
        State::Ready(t) => Some(t),
        State::Loading | State::Failed => None,
    }
}

/// The image's current load state so hover cards can distinguish loading from failure.
/// Enforces `lemmata_env::fs::may_read(root, trusted, path)` before consulting the cache and
/// again inside the worker thread before reading (which checks regular-file metadata pre- and
/// post-open via `lemmata_env::fs::read`).
pub fn state(ctx: &egui::Context, root: &Path, trusted: bool, path: &Path) -> State {
    if !lemmata_env::fs::may_read(root, trusted, path) {
        return State::Failed;
    }
    let meta = std::fs::metadata(path).ok();
    if !meta.as_ref().is_some_and(|m| m.is_file()) {
        return State::Failed;
    }
    let stamp: Stamp = meta.and_then(|m| m.modified().ok());
    CACHE.with_borrow_mut(|cache| {
        if cache.len() > 64 {
            cache.retain(|_, s| matches!(s, Slot::Loading(..)));
        }
        if let Some(Slot::Ready(_, then)) = cache.get(path)
            && *then != stamp
        {
            cache.remove(path);
        }
        let slot = cache.entry(path.to_owned()).or_insert_with(|| {
            let cell = Arc::new(Mutex::new(None));
            let (c, r, p, ctx) = (cell.clone(), root.to_owned(), path.to_owned(), ctx.clone());
            std::thread::spawn(move || {
                let img = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if !lemmata_env::fs::may_read(&r, trusted, &p) {
                        return None;
                    }
                    lemmata_env::fs::read(&p)
                        .ok()
                        .and_then(|b| {
                            crate::workspace::viewer::decode(&p.to_string_lossy(), &b).ok()
                        })
                        .map(shrink)
                }))
                .ok()
                .flatten();
                *c.lock().unwrap_or_else(|e| e.into_inner()) = Some(img);
                ctx.request_repaint();
            });
            Slot::Loading(cell, stamp)
        });
        if let Slot::Loading(cell, then) = slot {
            let done = match cell.lock() {
                Ok(mut g) => g.take(),
                Err(e) => e.into_inner().take().or(Some(None)),
            };
            match done {
                Some(img) => {
                    let then = *then;
                    *slot = Slot::Ready(
                        img.map(|i| {
                            ctx.load_texture(
                                path.to_string_lossy(),
                                i,
                                egui::TextureOptions::LINEAR,
                            )
                        }),
                        then,
                    )
                }
                None => return State::Loading,
            }
        }
        match slot {
            Slot::Ready(Some(t), _) => State::Ready(t.clone()),
            Slot::Ready(None, _) => State::Failed,
            Slot::Loading(..) => State::Loading,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_written_after_a_failed_read_or_changed_is_read_again() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("plot.png");
        let ctx = egui::Context::default();
        let wait = |want: Option<[usize; 2]>| {
            let start = std::time::Instant::now();
            loop {
                let got = get(&ctx, d.path(), false, &f).map(|t| t.size());
                if got == want {
                    return;
                }
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(5),
                    "{got:?}"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        assert!(get(&ctx, d.path(), false, &f).is_none());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let png = |w: u32| image::RgbaImage::new(w, 2).save(&f).unwrap();
        png(4);
        wait(Some([4, 2]));
        std::thread::sleep(std::time::Duration::from_millis(1100));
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
        let d = tempfile::tempdir().unwrap();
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
        let stamp1 = std::fs::metadata(&f1).and_then(|m| m.modified()).ok();
        CACHE.with_borrow_mut(|cache| {
            cache.insert(f1.clone(), Slot::Loading(cell1, stamp1));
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
        let stamp2 = std::fs::metadata(&f2).and_then(|m| m.modified()).ok();
        CACHE.with_borrow_mut(|cache| {
            cache.insert(f2.clone(), Slot::Loading(cell2, stamp2));
        });
        assert!(matches!(state(&ctx, d.path(), false, &f2), State::Failed));
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_image_hover_blocks_external_symlinks_fifos_and_cache_after_revocation() {
        let proj = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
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
        let start = std::time::Instant::now();
        loop {
            match state(&ctx, proj.path(), true, &leak) {
                State::Ready(tex) => {
                    assert_eq!(tex.size(), [4, 2]);
                    break;
                }
                State::Loading => {
                    assert!(start.elapsed() < std::time::Duration::from_secs(5));
                    std::thread::sleep(std::time::Duration::from_millis(10));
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
}
