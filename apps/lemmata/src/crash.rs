//! Crash reports that survive the window.
//!
//! Release builds on Windows have no console (`windows_subsystem = "windows"`), so a panic or a
//! failed start-up leaves nothing behind but a window that vanishes. This module keeps three
//! kinds of evidence in `<data dir>/logs` (`%APPDATA%\dev.briggen.lemmata\logs` on Windows):
//!
//! - `crash-<date>-<time>-<pid>-<n>.log`: one file per panic (also those a `catch_unwind` handles
//!   later) with version, thread, place, message and a backtrace;
//! - the same kind of file for an error that stops the window from opening at all;
//! - a note on the next start when the previous session never shut down cleanly, which is all a
//!   native crash (stack overflow, a GPU driver) can leave, since no panic hook runs for those.
//!
//! The newest [`KEEP`] files are kept, and one session writes at most [`PER_SESSION`] panic
//! reports, so a panic in a per-frame path cannot fill the disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Report files kept; older ones are deleted when a new one is written.
const KEEP: usize = 10;
/// Panic reports one session writes.
const PER_SESSION: usize = 5;
/// Exists while a session runs; a clean shutdown removes it.
const MARKER: &str = "session.running";
/// Holds the name of the newest report the user has answered at the opt-in dialog.
const ANSWERED: &str = "relay-answered";
const PREFIX: &str = "crash-";
const SUFFIX: &str = ".log";

static DIR: OnceLock<PathBuf> = OnceLock::new();
static WRITTEN: AtomicUsize = AtomicUsize::new(0);

/// The folder the reports go to, below the app's data folder.
pub fn log_dir(data: &Path) -> PathBuf {
    data.join("logs")
}

/// Installs the panic hook and notes the start of this session. Call once, early, in the process
/// that owns the window (not in a second launch that only forwards its arguments).
pub fn install(dir: PathBuf) {
    if DIR.set(dir.clone()).is_err() {
        return;
    }
    note_abnormal_end(&dir, env!("CARGO_PKG_VERSION"));
    start_session(&dir, env!("CARGO_PKG_VERSION"));
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let place = info
            .location()
            .map_or_else(|| "<unknown>".to_owned(), |l| l.to_string());
        let message = payload_text(info.payload());
        // Backtraces are captured even without RUST_BACKTRACE: a user cannot set it.
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let report = render(
            env!("CARGO_PKG_VERSION"),
            name,
            &place,
            &crate::screens::report::scrub_paths(&message),
            &backtrace,
        );
        if WRITTEN.fetch_add(1, Ordering::Relaxed) < PER_SESSION {
            let _ = write_report(&dir, &report);
        }
        previous(info);
    }));
}

/// A panic ended the event loop (a handled one never gets this far). On Windows, the user's only
/// sign of it is a message box naming the folder; elsewhere the terminal has the message.
pub fn fatal_panic() {
    #[cfg(windows)]
    if let Some(dir) = DIR.get() {
        tell_user_about_crash(dir);
    }
}

#[cfg(windows)]
fn tell_user_about_crash(dir: &Path) {
    let _ = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("Lemmata has crashed")
        .set_description(format!(
            "Lemmata stopped unexpectedly. A crash report was saved in:\n{}\n\n\
             Please attach the newest file when you report the problem.",
            dir.display()
        ))
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// Records that the window could not start (no GPU backend, say) and, on Windows, tells the user,
/// who would otherwise see nothing happen.
pub fn startup_failed(error: &dyn std::fmt::Display) {
    let Some(dir) = DIR.get() else { return };
    let report = render(
        env!("CARGO_PKG_VERSION"),
        "main",
        "eframe::run_native",
        &format!("the window could not be created: {error}"),
        "",
    );
    let _ = write_report(dir, &report);
    #[cfg(windows)]
    tell_user_about_crash(dir);
}

/// Removes the marker: this session ended on purpose.
pub fn clean_exit() {
    if let Some(dir) = DIR.get() {
        end_session(dir);
    }
}

/// Removes the marker in `dir` (the log folder). The window's `on_exit` calls it, so a quit that
/// ends in a self-update restart is clean before the window's teardown (where a graphics driver
/// or the OS can still kill the process) and before `main` starts the new version. Calling it
/// twice is harmless.
pub fn end_session(dir: &Path) {
    let _ = fs::remove_file(dir.join(MARKER));
}

fn payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-text panic payload>".to_owned()
    }
}

/// The text of one report.
fn render(version: &str, thread: &str, place: &str, message: &str, backtrace: &str) -> String {
    let mut out = format!(
        "Lemmata crash report\n\
         version: {version}\n\
         system: {} {}\n\
         time: {}\n\
         thread: {thread}\n\
         at: {place}\n\
         message: {message}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S %:z"),
    );
    if !backtrace.is_empty() {
        out.push_str("\nbacktrace:\n");
        out.push_str(backtrace);
        if !backtrace.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// Writes `text` as the newest report and drops the oldest beyond [`KEEP`]. Returns the file.
fn write_report(dir: &Path, text: &str) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    // The counter comes before the process id so reports of one second sort in writing order,
    // which pruning relies on; `create_new` keeps two processes from sharing a name.
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let pid = std::process::id();
    loop {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{PREFIX}{stamp}-{:04}-{pid}{SUFFIX}", n % 10_000));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                std::io::Write::write_all(&mut file, text.as_bytes())?;
                prune(dir, KEEP);
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// Keeps the `keep` newest report files (their names sort by time).
fn prune(dir: &Path, keep: usize) {
    let Ok(read) = fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(PREFIX) && n.ends_with(SUFFIX))
        })
        .collect();
    files.sort();
    let excess = files.len().saturating_sub(keep);
    for old in files.into_iter().take(excess) {
        let _ = fs::remove_file(old);
    }
}

/// The newest report file (name and text), sent or not.
pub fn newest_report(dir: &Path) -> Option<(String, String)> {
    let name = report_names(dir).pop()?;
    let text = fs::read_to_string(dir.join(&name)).ok()?;
    Some((name, text))
}

/// The newest report the user has not yet answered (sent, or declined): what the opt-in dialog
/// offers at the next start.
pub fn unreported(dir: &Path) -> Option<(String, String)> {
    let answered = fs::read_to_string(dir.join(ANSWERED)).unwrap_or_default();
    let (name, text) = newest_report(dir)?;
    (name.as_str() > answered.trim()).then_some((name, text))
}

/// Remembers that the report `name` (and every older one) was answered. The marker has a name
/// pruning does not match, so it outlives the reports.
pub fn mark_answered(dir: &Path, name: &str) {
    let _ = fs::create_dir_all(dir);
    let _ = fs::write(dir.join(ANSWERED), name);
}

fn report_names(dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(PREFIX) && n.ends_with(SUFFIX))
        .collect();
    names.sort();
    names
}

/// What a report file becomes when sent to the relay: the file's text with every file path
/// removed. `log_tail` is the project's build errors, which the user may inspect too.
pub fn relay_payload(report: &str, log_tail: Option<&str>) -> Option<lemmata_relay::CrashPayload> {
    lemmata_relay::CrashPayload::from_report_text(
        report,
        env!("LEMMATA_TARGET"),
        log_tail,
        crate::screens::report::scrub_paths,
    )
}

pub(crate) fn start_session(dir: &Path, version: &str) {
    let _ = fs::create_dir_all(dir);
    let _ = fs::write(
        dir.join(MARKER),
        format!("{version} pid {}\n", std::process::id()),
    );
}

/// A marker left over from the last session means it did not shut down cleanly: a crash that
/// no panic hook sees, the process being killed, or a power cut. Writes a note saying so.
pub(crate) fn note_abnormal_end(dir: &Path, version: &str) -> Option<PathBuf> {
    let left = fs::read_to_string(dir.join(MARKER)).ok()?;
    let report = render(
        version,
        "-",
        "-",
        &format!(
            "the previous session ({}) ended without a clean shutdown: a crash outside Rust's \
             panic handling (stack overflow, graphics driver), the process being killed, or a \
             power cut",
            left.trim()
        ),
        "",
    );
    write_report(dir, &report).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reports(dir: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "log"))
            .collect();
        v.sort();
        v
    }

    /// One start-up, as `install` does it: the note about the previous session, then the marker.
    fn start(dir: &Path) -> Option<PathBuf> {
        let note = note_abnormal_end(dir, "4.9.0");
        start_session(dir, "4.9.0");
        note
    }

    #[test]
    fn a_session_that_ended_cleanly_leaves_no_note_at_the_next_start() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("logs");
        assert!(
            start(&dir).is_none(),
            "a first start has no previous session"
        );
        // The self-update restart: the window closes, `end_session` runs, the new version starts.
        end_session(&dir);
        assert!(!dir.join(MARKER).exists());
        assert!(start(&dir).is_none());
        assert!(reports(&dir).is_empty(), "no false crash report");
        assert!(unreported(&dir).is_none(), "nothing for the opt-in dialog");
    }

    #[test]
    fn a_session_that_never_ended_is_reported_at_the_next_start() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("logs");
        start(&dir);
        // No `end_session`: the process was killed.
        let note = start(&dir).expect("an unclean end is noted");
        assert!(
            fs::read_to_string(note)
                .unwrap()
                .contains("without a clean shutdown")
        );
        assert!(unreported(&dir).is_some());
    }

    #[test]
    fn ending_a_session_twice_or_without_a_marker_is_harmless() {
        let tmp = tempfile::tempdir().unwrap();
        end_session(&tmp.path().join("missing"));
        start_session(tmp.path(), "4.9.0");
        end_session(tmp.path());
        end_session(tmp.path());
        assert!(note_abnormal_end(tmp.path(), "4.9.0").is_none());
    }

    #[test]
    fn a_report_names_version_thread_place_and_message() {
        let text = render("4.5.0", "main", "src/x.rs:3:9", "boom", "0: frame\n");
        for needle in [
            "version: 4.5.0",
            "thread: main",
            "at: src/x.rs:3:9",
            "message: boom",
            "backtrace:\n0: frame\n",
        ] {
            assert!(text.contains(needle), "{needle} missing from {text}");
        }
        assert!(!render("1", "t", "p", "m", "").contains("backtrace"));
    }

    #[test]
    fn payloads_of_both_panic_kinds_are_read() {
        assert_eq!(payload_text(&"literal"), "literal");
        assert_eq!(payload_text(&String::from("formatted")), "formatted");
        assert_eq!(payload_text(&42_u8), "<non-text panic payload>");
    }

    #[test]
    fn the_log_folder_is_created_and_only_the_newest_reports_stay() {
        let tmp = tempfile::tempdir().unwrap();
        // Not yet existing: a first crash on a fresh install must still be written.
        let dir = tmp.path().join("deep").join("logs");
        for i in 0..KEEP + 4 {
            write_report(&dir, &format!("report {i}")).unwrap();
        }
        let left = reports(&dir);
        assert_eq!(left.len(), KEEP);
        // The newest survived, the oldest did not.
        let texts: Vec<String> = left
            .iter()
            .map(|p| fs::read_to_string(p).unwrap())
            .collect();
        assert!(texts.contains(&format!("report {}", KEEP + 3)));
        assert!(!texts.contains(&"report 0".to_owned()));
    }

    #[test]
    fn reports_written_in_the_same_second_do_not_overwrite_each_other() {
        let tmp = tempfile::tempdir().unwrap();
        let a = write_report(tmp.path(), "a").unwrap();
        let b = write_report(tmp.path(), "b").unwrap();
        assert_ne!(a, b);
        assert_eq!(fs::read_to_string(a).unwrap(), "a");
        assert_eq!(fs::read_to_string(b).unwrap(), "b");
    }

    #[test]
    fn pruning_leaves_other_files_alone() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("notes.txt"), "mine").unwrap();
        for i in 0..3 {
            fs::write(
                tmp.path().join(format!("crash-2026010{i}-000000-1-0.log")),
                "x",
            )
            .unwrap();
        }
        prune(tmp.path(), 1);
        assert_eq!(reports(tmp.path()).len(), 1);
        assert!(tmp.path().join("notes.txt").exists());
    }

    #[test]
    fn a_session_that_did_not_end_cleanly_is_noted_on_the_next_start() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // The first start has nothing to note; its marker stays until a clean exit removes it.
        assert!(note_abnormal_end(dir, "4.5.0").is_none());
        start_session(dir, "4.5.0");
        let note = note_abnormal_end(dir, "4.5.0").expect("the marker was left behind");
        let text = fs::read_to_string(note).unwrap();
        assert!(text.contains("without a clean shutdown"), "{text}");
        assert!(text.contains("4.5.0 pid"), "{text}");
        // A clean exit removes the marker, so the next start notes nothing.
        fs::remove_file(dir.join(MARKER)).unwrap();
        assert!(note_abnormal_end(dir, "4.5.0").is_none());
    }

    #[test]
    fn the_opt_in_dialog_offers_each_new_report_once() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert!(unreported(dir).is_none(), "no folder, no reports");
        write_report(dir, "first").unwrap();
        let (first, text) = unreported(dir).expect("a new report is offered");
        assert_eq!(text, "first");
        mark_answered(dir, &first);
        assert!(unreported(dir).is_none(), "answered once, not asked again");
        // The newest is what is offered, and answering it clears the older ones too.
        write_report(dir, "second").unwrap();
        write_report(dir, "third").unwrap();
        let (third, text) = unreported(dir).unwrap();
        assert_eq!(text, "third");
        mark_answered(dir, &third);
        assert!(unreported(dir).is_none());
        // The marker is no report: pruning leaves it, and it is never offered.
        for i in 0..KEEP + 3 {
            write_report(dir, &format!("r{i}")).unwrap();
        }
        assert!(dir.join(ANSWERED).exists());
        assert_eq!(unreported(dir).unwrap().1, format!("r{}", KEEP + 2));
    }

    #[test]
    fn a_written_report_becomes_a_scrubbed_relay_payload() {
        let text = render(
            "4.6.0",
            "main",
            "src/x.rs:3:9",
            "could not read /home/jane/Thesis/main.tex",
            "0: frame\n   at /home/jane/.cargo/x.rs:1\n",
        );
        let payload = relay_payload(&text, None).expect("our own report format parses");
        assert_eq!(payload.version, "4.6.0");
        assert_eq!(payload.target, env!("LEMMATA_TARGET"));
        assert!(!payload.target.is_empty(), "build.rs names the target");
        assert_eq!(payload.panic_location, "src/x.rs:3:9");
        let json = payload.to_json();
        assert!(!json.contains("jane"), "paths are removed: {json}");
    }

    /// Panics the hook is meant to see, including one a `catch_unwind` handles afterwards. The
    /// hook is process-wide, so this test puts the previous one back and only checks for its own
    /// message (other tests may panic meanwhile and add reports of their own).
    #[test]
    fn a_panic_leaves_a_report_with_a_backtrace() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("logs");
        let outer = std::panic::take_hook();
        let hook_dir = dir.clone();
        std::panic::set_hook(Box::new(move |info| {
            let report = render(
                "test",
                std::thread::current().name().unwrap_or("?"),
                &info.location().map(|l| l.to_string()).unwrap_or_default(),
                &payload_text(info.payload()),
                &std::backtrace::Backtrace::force_capture().to_string(),
            );
            let _ = write_report(&hook_dir, &report);
        }));
        let caught = std::panic::catch_unwind(|| panic!("windows-crash-marker-7f3a"));
        std::panic::set_hook(outer);
        assert!(caught.is_err());
        let found = reports(&dir).iter().any(|p| {
            let t = fs::read_to_string(p).unwrap();
            t.contains("message: windows-crash-marker-7f3a")
                && t.contains("crash.rs:")
                && t.contains("backtrace:")
        });
        assert!(found, "no report with the panic in {:?}", reports(&dir));
    }
}
