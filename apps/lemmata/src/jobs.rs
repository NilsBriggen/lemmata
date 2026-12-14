//! Bounded worker pools for work the UI thread must not do: reading files, decoding images,
//! asking the desktop to reveal a folder, waiting on a network call.
//!
//! The UI thread only ever *submits* a job, and submitting never blocks: a pool has a fixed
//! number of threads and a fixed-size queue, and when the queue is full the job is refused
//! ([`Rejected::Full`]) and handed back to the caller's own fallback (show a placeholder, try
//! again next frame). A raw `std::thread::spawn` per request has neither limit: a slow disk or
//! a stuck network mount turns every frame's request into one more thread.
//!
//! Three lanes keep the kinds of work from starving each other:
//!
//! - [`Lane::Io`]: short file reads and metadata checks.
//! - [`Lane::Decode`]: image decoding and scaling, which is CPU-bound.
//! - [`Lane::Slow`]: calls that can wait seconds on something outside the process (a dbus
//!   reply, an HTTP request, registering the URL scheme). A stuck one occupies one of this
//!   lane's threads, never one a file read needs.
//!
//! A job that panics is caught: the worker survives and the job is counted in
//! [`Pool::panicked`].

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};

type Job = Box<dyn FnOnce() + Send + 'static>;

/// Why a job was not accepted. The job has been dropped without running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    /// The queue is full: try again later (usually the next frame).
    Full,
    /// No worker is left to run it (none could start, or the pool was shut down).
    Closed,
}

#[derive(Default)]
struct Counters {
    queued: AtomicUsize,
    panicked: AtomicU64,
}

/// A fixed set of threads fed by a fixed-size queue.
pub struct Pool {
    tx: SyncSender<Job>,
    counters: Arc<Counters>,
}

impl Pool {
    /// Starts `workers` threads named `{name}-{index}`, sharing a queue of `queue` waiting
    /// jobs. A thread that cannot start is left out; with none at all, every submit reports
    /// [`Rejected::Closed`], so callers degrade instead of panicking.
    pub fn new(name: &str, workers: usize, queue: usize) -> Self {
        let (tx, rx) = sync_channel::<Job>(queue);
        let rx: Arc<Mutex<Receiver<Job>>> = Arc::new(Mutex::new(rx));
        let counters = Arc::new(Counters::default());
        for idx in 0..workers {
            let (rx, counters) = (rx.clone(), counters.clone());
            let _ = std::thread::Builder::new()
                .name(format!("{name}-{idx}"))
                .spawn(move || work(&rx, &counters));
        }
        Self { tx, counters }
    }

    /// Queues `job` without waiting. Never blocks, so it is safe on the UI thread.
    pub fn try_submit(&self, job: impl FnOnce() + Send + 'static) -> Result<(), Rejected> {
        self.counters.queued.fetch_add(1, Ordering::SeqCst);
        match self.tx.try_send(Box::new(job)) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.counters.queued.fetch_sub(1, Ordering::SeqCst);
                Err(match e {
                    TrySendError::Full(_) => Rejected::Full,
                    TrySendError::Disconnected(_) => Rejected::Closed,
                })
            }
        }
    }

    /// Jobs accepted and not yet finished (waiting or running).
    #[cfg(test)]
    pub fn pending(&self) -> usize {
        self.counters.queued.load(Ordering::SeqCst)
    }

    /// Jobs that panicked so far.
    #[cfg(test)]
    pub fn panicked(&self) -> u64 {
        self.counters.panicked.load(Ordering::SeqCst)
    }
}

fn work(rx: &Mutex<Receiver<Job>>, counters: &Counters) {
    loop {
        // The lock is held only while waiting for the next job, never while running one.
        let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
        let Ok(job) = job else { return };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
            counters.panicked.fetch_add(1, Ordering::SeqCst);
        }
        counters.queued.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The kinds of work the app's shared pools are split by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Io,
    Decode,
    Slow,
}

/// Threads in the [`Lane::Decode`] pool. Named `decode-N`.
pub const DECODE_WORKERS: usize = 2;

fn pool(lane: Lane) -> &'static Pool {
    static IO: OnceLock<Pool> = OnceLock::new();
    static DECODE: OnceLock<Pool> = OnceLock::new();
    static SLOW: OnceLock<Pool> = OnceLock::new();
    match lane {
        Lane::Io => IO.get_or_init(|| Pool::new("io", 3, 128)),
        Lane::Decode => DECODE.get_or_init(|| Pool::new("decode", DECODE_WORKERS, 64)),
        Lane::Slow => SLOW.get_or_init(|| Pool::new("slow", 2, 16)),
    }
}

/// Runs `job` on one of `lane`'s threads. Never blocks the caller.
pub fn submit(lane: Lane, job: impl FnOnce() + Send + 'static) -> Result<(), Rejected> {
    pool(lane).try_submit(job)
}

/// Like [`submit`], for fire-and-forget work that has no fallback when refused (revealing a
/// folder, registering the URL scheme): a refusal means the app is already swamped, and
/// dropping the request is better than adding a thread to it.
pub fn spawn_detached(lane: Lane, job: impl FnOnce() + Send + 'static) {
    let _ = submit(lane, job);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_job_runs_on_a_worker_not_the_caller() {
        let pool = Pool::new("t-run", 1, 4);
        let (tx, rx) = channel();
        pool.try_submit(move || {
            let _ = tx.send(std::thread::current());
        })
        .unwrap();
        let worker = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(worker.id(), std::thread::current().id());
        assert_eq!(worker.name(), Some("t-run-0"));
    }

    #[test]
    fn a_full_queue_refuses_instead_of_blocking() {
        let pool = Pool::new("t-full", 1, 2);
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel::<()>();
        pool.try_submit(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        })
        .unwrap();
        // The worker is now busy, so exactly the queue's two slots are left.
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        pool.try_submit(|| {}).unwrap();
        pool.try_submit(|| {}).unwrap();
        let t = Instant::now();
        assert_eq!(pool.try_submit(|| {}), Err(Rejected::Full));
        assert!(t.elapsed() < Duration::from_secs(1), "submit must not wait");
        assert_eq!(pool.pending(), 3);
        drop(release_tx);
        wait_until("queue drains", || pool.pending() == 0);
        // Room again.
        pool.try_submit(|| {}).unwrap();
    }

    #[test]
    fn never_more_jobs_run_at_once_than_there_are_workers() {
        const WORKERS: usize = 3;
        let pool = Pool::new("t-bound", WORKERS, 64);
        let (running, peak, done) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        for _ in 0..30 {
            let (running, peak, done) = (running.clone(), peak.clone(), done.clone());
            pool.try_submit(move || {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(3));
                running.fetch_sub(1, Ordering::SeqCst);
                done.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        }
        wait_until("all jobs finish", || done.load(Ordering::SeqCst) == 30);
        let peak = peak.load(Ordering::SeqCst);
        assert!((1..=WORKERS).contains(&peak), "peak concurrency {peak}");
    }

    #[test]
    fn a_panicking_job_does_not_take_the_worker_down() {
        let pool = Pool::new("t-panic", 1, 4);
        pool.try_submit(|| panic!("a job went wrong")).unwrap();
        let (tx, rx) = channel();
        pool.try_submit(move || tx.send(()).unwrap()).unwrap();
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the single worker survived the panic");
        wait_until("panic counted", || pool.pending() == 0);
        assert_eq!(pool.panicked(), 1);
    }

    #[test]
    fn a_pool_without_workers_reports_closed() {
        let pool = Pool::new("t-none", 0, 4);
        assert_eq!(pool.try_submit(|| {}), Err(Rejected::Closed));
        assert_eq!(pool.pending(), 0);
    }

    #[test]
    fn dropping_the_pool_lets_its_workers_exit() {
        let pool = Pool::new("t-drop", 2, 4);
        let counters = pool.counters.clone();
        // Pool, plus one clone per worker thread.
        wait_until("workers start", || Arc::strong_count(&counters) == 4);
        drop(pool);
        // The queue closes with the pool; each worker returns and drops its clone.
        wait_until("workers exit", || Arc::strong_count(&counters) == 1);
    }

    #[test]
    fn the_shared_lanes_run_jobs() {
        for lane in [Lane::Io, Lane::Decode, Lane::Slow] {
            let (tx, rx) = channel();
            submit(lane, move || tx.send(lane).unwrap()).unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), lane);
        }
    }
}
