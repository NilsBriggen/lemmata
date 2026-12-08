use super::*;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

/// One snapshot handed to the background writer.
struct StoreWrite {
    root: PathBuf,
    store: PresenterStore,
}

/// Serializes and writes `presenter.json` on a background thread: the store can hold every
/// annotation of the deck, and rewriting it synchronously stalled the UI thread while ink was
/// being drawn (`PDF-10`). Results come back through `poll` so the presenter can clear the dirty
/// flag, surface an error, or retry.
pub(super) struct StoreWriter {
    tx: Option<Sender<StoreWrite>>,
    rx: Receiver<Result<(), String>>,
    join: Option<JoinHandle<()>>,
    /// A snapshot is being written; a new one waits so writes never reorder on disk.
    in_flight: bool,
}

impl StoreWriter {
    pub(super) fn new() -> Self {
        let (tx, jobs) = channel::<StoreWrite>();
        let (done, rx) = channel::<Result<(), String>>();
        let join = std::thread::Builder::new()
            .name("presenter-store".into())
            .spawn(move || {
                while let Ok(job) = jobs.recv() {
                    if done.send(job.store.save(&job.root)).is_err() {
                        break;
                    }
                }
            })
            .expect("the presenter store writer starts");
        Self {
            tx: Some(tx),
            rx,
            join: Some(join),
            in_flight: false,
        }
    }

    pub(super) fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// Hands a snapshot to the writer; false when one is still in flight.
    pub(super) fn submit(&mut self, root: PathBuf, store: PresenterStore) -> bool {
        if self.in_flight {
            return false;
        }
        let Some(tx) = &self.tx else { return false };
        if tx.send(StoreWrite { root, store }).is_err() {
            return false;
        }
        self.in_flight = true;
        true
    }

    /// The result of a finished write, if any.
    pub(super) fn poll(&mut self) -> Option<Result<(), String>> {
        let result = self.rx.try_recv().ok();
        if result.is_some() {
            self.in_flight = false;
        }
        result
    }

    /// Waits for the in-flight write and stops the thread (on exit).
    pub(super) fn finish(&mut self) {
        self.tx = None;
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        self.in_flight = false;
        while self.rx.try_recv().is_ok() {}
    }
}

impl Presentation {
    /// Applies a background write result: clear the error on success, or keep the store dirty so
    /// the debounced flush retries with backoff.
    fn apply_store_result(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                if !self.store_dirty {
                    self.store_error = None;
                    self.store_save_failed = false;
                }
            }
            Err(e) => {
                self.store_error = Some(format!("Could not save presenter settings: {e}"));
                // A load_failed store cannot be saved without user action: don't spin on it.
                if self.store.load_failed {
                    self.store_dirty = false;
                    self.store_dirty_since = None;
                    self.store_save_failed = false;
                } else {
                    self.store_dirty = true;
                    self.store_dirty_since = Some(Instant::now());
                    self.store_save_failed = true;
                }
            }
        }
    }

    fn reap_store_writes(&mut self) {
        while let Some(result) = self.store_writer.poll() {
            self.apply_store_result(result);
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
        self.reap_store_writes();
        if !self.store_dirty {
            return;
        }
        // The previous snapshot is still being written: wait for it so the newer state is
        // written after it, not lost or reordered.
        if self.store_writer.in_flight() {
            if let Some(ctx) = ctx {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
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

    /// Snapshots dirty presenter state and hands it to the background writer, surfacing any I/O
    /// or `load_failed` error in `self.store_error` once it completes (`BUG-090`).
    pub(crate) fn flush_store_now(&mut self) {
        self.reap_store_writes();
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
        if self.store_writer.submit(root, self.store.clone()) {
            self.store_dirty = false;
            self.store_dirty_since = None;
            self.store_save_failed = false;
        }
    }

    /// Immediately records rehearsal analytics and flushes presenter state to disk (exit/export).
    pub(crate) fn flush_store(&mut self) {
        self.commit_editing_notes();
        self.record_rehearsal_summary();
        self.flush_store_now();
    }
}

impl Drop for Presentation {
    fn drop(&mut self) {
        self.finish_active_stroke();
        self.commit_editing_notes();
        self.record_rehearsal_summary();
        // Wait for any background write, then persist the final state synchronously: the app may
        // be exiting right after this.
        self.store_writer.finish();
        // Textures are freed with the maps; give their bytes back to the process-wide budget.
        let bytes: usize = self.tex.values().map(|(t, _)| Self::texture_bytes(t)).sum();
        self.tex_shared.release(bytes);
        if (self.store_dirty || self.store_save_failed)
            && let Some(root) = &self.project_root
        {
            let _ = self.store.save(root);
        }
    }
}
