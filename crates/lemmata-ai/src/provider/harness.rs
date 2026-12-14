//! Shared plumbing for local CLI harnesses: bounded stderr draining, an idle read
//! timeout, and process-tree cleanup.

use crate::{Error, Result};
use lemmata_env::proc::TreeGuard;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdout};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Aborts a turn when the harness sends nothing for this long (a stuck binary).
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(600);
/// Grace between the polite kill and the forced one when a turn is cancelled.
const KILL_GRACE: Duration = Duration::from_secs(2);
/// Only the tail of stderr is kept, for error messages.
const MAX_STDERR_BYTES: usize = 8 * 1024;

/// Reads stderr to EOF in the background so a chatty harness can never block on a full
/// pipe, keeping a bounded tail for diagnostics. The task ends when the child exits.
pub(crate) fn drain_stderr(stderr: ChildStderr) -> JoinHandle<String> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut lines: VecDeque<String> = VecDeque::new();
        let mut total = 0usize;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    total += line.len();
                    lines.push_back(std::mem::take(&mut line));
                    while total > MAX_STDERR_BYTES {
                        match lines.pop_front() {
                            Some(old) => total -= old.len(),
                            None => break,
                        }
                    }
                }
            }
        }
        lines.into_iter().collect()
    })
}

/// Awaits a stderr drain task (bounded, so a wedged child can't hang the turn) and
/// returns the trimmed tail.
pub(crate) async fn stderr_tail(task: Option<JoinHandle<String>>) -> String {
    let Some(task) = task else {
        return String::new();
    };
    match tokio::time::timeout(Duration::from_secs(2), task).await {
        Ok(Ok(tail)) => tail.trim().to_owned(),
        _ => String::new(),
    }
}

/// Attaches a tree guard to a spawned, isolated child: kills the process group (Unix)
/// or the job object (Windows) on drop unless disarmed after a normal exit.
pub(crate) fn attach_tree_guard(child: &Child) -> Option<TreeGuard> {
    #[cfg(unix)]
    {
        child.id().map(TreeGuard::from_pid)
    }
    #[cfg(windows)]
    {
        let h = child.raw_handle()?;
        let job = lemmata_env::proc::JobHandle::new().ok()?;
        // SAFETY: `child` is a live `tokio::process::Child` whose handle stays open until
        // `child` is awaited or dropped.
        unsafe { job.assign_raw(h) }.ok()?;
        Some(TreeGuard::from_job(job))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = child;
        None
    }
}

/// Kills the child and everything it started, then reaps it, without blocking the
/// runtime. Disarms the guard, so the caller can drop it safely afterwards.
pub(crate) async fn stop(child: &mut Child, guard: Option<&mut TreeGuard>) {
    let pid = child.id();
    let Some(g) = guard else {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return;
    };
    g.signal(false);
    #[cfg(windows)]
    {
        // The job object reaches the whole tree; only the Unix branch needs the pid.
        let _ = pid;
        if tokio::time::timeout(Duration::from_millis(250), child.wait())
            .await
            .is_err()
        {
            g.signal(true);
            let _ = tokio::time::timeout(KILL_GRACE, child.wait()).await;
        }
        g.disarm();
    }
    #[cfg(not(windows))]
    {
        if tokio::time::timeout(KILL_GRACE, child.wait())
            .await
            .is_err()
        {
            g.signal(true);
            let _ = tokio::time::timeout(KILL_GRACE, child.wait()).await;
        }
        // The leader may have exited on SIGTERM while a grandchild survived in the group.
        #[cfg(unix)]
        if let Some(p) = pid
            && lemmata_env::proc::process_group_alive(p)
        {
            let _ = lemmata_env::proc::signal_process_group(p, true);
        }
        let _ = pid;
        g.disarm();
    }
}

/// Reads the next stdout line with the harness idle timeout applied.
pub(crate) async fn next_line(lines: &mut Lines<BufReader<ChildStdout>>) -> Result<Option<String>> {
    match tokio::time::timeout(READ_TIMEOUT, lines.next_line()).await {
        Ok(res) => res.map_err(Error::from),
        Err(_) => Err(Error::Harness(format!(
            "The AI harness sent no output for {} seconds and was stopped.",
            READ_TIMEOUT.as_secs()
        ))),
    }
}

/// Whether a `watch` change means "cancel": a dropped sender counts too, because
/// `changed()` then returns `Err` immediately and forever.
pub(crate) fn cancel_requested(
    res: std::result::Result<(), watch::error::RecvError>,
    cancel: &watch::Receiver<bool>,
) -> bool {
    res.is_err() || *cancel.borrow()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropped_cancel_sender_counts_as_cancel() {
        let (tx, mut rx) = watch::channel(false);
        drop(tx);
        let res = rx.changed().await;
        assert!(cancel_requested(res, &rx));
    }
}
