//! The opt-in crash report: exactly the JSON that `POST /api/v1/crashes` receives.
//!
//! The app builds a [`CrashPayload`] from the report file it already wrote, with file paths
//! removed, shows [`CrashPayload::to_json`] to the user, and sends those same bytes: what is
//! inspected is what is transmitted.

use serde::{Deserialize, Serialize};

/// The relay accepts at most 256 KB per report.
pub const MAX_PAYLOAD_BYTES: usize = 256 * 1024;
/// Backtraces are cut here (well under the limit, with room for the log tail).
const MAX_BACKTRACE_BYTES: usize = 160 * 1024;
const MAX_LOG_TAIL_BYTES: usize = 24 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashPayload {
    pub version: String,
    pub os: String,
    pub arch: String,
    /// The Rust target triple of this build, which picks the debug symbols to symbolicate with.
    pub target: String,
    pub panic_location: String,
    pub message: String,
    pub backtrace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_log_tail: Option<String>,
}

impl CrashPayload {
    /// Reads a report file written by `crash.rs` (`Lemmata crash report\nversion: …`).
    /// `scrub` removes file paths from every free-text field. `None` for text that is no report.
    pub fn from_report_text(
        text: &str,
        target: &str,
        app_log_tail: Option<&str>,
        scrub: impl Fn(&str) -> String,
    ) -> Option<Self> {
        let text = text
            .strip_prefix("Lemmata crash report")?
            .trim_start_matches(['\r', '\n']);
        let (head, backtrace) = match text.split_once("\nbacktrace:\n") {
            Some((h, b)) => (h, b),
            None => (text, ""),
        };
        let field = |name: &str| {
            head.lines()
                .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(": ")))
                .map(|v| v.trim().to_owned())
        };
        let version = field("version")?;
        let (os, arch) = field("system")
            .and_then(|s| s.split_once(' ').map(|(o, a)| (o.to_owned(), a.to_owned())))
            .unwrap_or_else(|| ("unknown".into(), "unknown".into()));
        // The message runs to the end of the head: a panic message may span lines.
        let message = head
            .split_once("message: ")
            .map(|(_, m)| m.trim_end().to_owned())
            .unwrap_or_default();
        let log = app_log_tail
            .map(|l| cut_tail(&scrub(l), MAX_LOG_TAIL_BYTES))
            .filter(|l| !l.trim().is_empty());
        let mut payload = Self {
            version,
            os,
            arch,
            target: target.to_owned(),
            panic_location: scrub(&field("at").unwrap_or_default()),
            message: scrub(&message),
            backtrace: cut_head(&scrub(backtrace.trim_end()), MAX_BACKTRACE_BYTES),
            app_log_tail: log,
        };
        // Whatever the parts add up to, the relay's limit holds.
        while payload.to_json().len() > MAX_PAYLOAD_BYTES && !payload.backtrace.is_empty() {
            let keep = payload.backtrace.len() / 2;
            payload.backtrace = cut_head(&payload.backtrace, keep);
        }
        Some(payload)
    }

    /// The text that is shown and sent.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// One line for the dialog: what crashed and where.
    pub fn summary(&self) -> String {
        let place = if self.panic_location.is_empty() || self.panic_location == "-" {
            String::new()
        } else {
            format!(" at {}", self.panic_location)
        };
        let first = self.message.lines().next().unwrap_or("").trim();
        format!("{first}{place}")
    }
}

/// The first `max` bytes, cut on a char boundary, marked when something was left out.
fn cut_head(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n… (cut: the rest was left out to stay under the size limit)",
        &text[..end]
    )
}

/// The last `max` bytes: the end of a log is what matters.
fn cut_tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("… (cut)\n{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "Lemmata crash report\nversion: 4.6.0\nsystem: linux x86_64\ntime: 2026-12-14 12:00:00 +01:00\nthread: main\nat: apps/lemmata/src/editor/buffer.rs:88:9\nmessage: index out of bounds\nin /home/jane/My Thesis/main.tex\n\nbacktrace:\n   0: lemmata::editor::buffer::slice\n             at /home/runner/work/lemmata/src/buffer.rs:88\n";

    fn scrub(s: &str) -> String {
        s.replace("/home/jane/My Thesis/main.tex", "<path>")
            .replace("/home/runner/work/lemmata/src/buffer.rs", "<path>")
    }

    #[test]
    fn a_report_file_becomes_the_payload_the_spec_names() {
        let p = CrashPayload::from_report_text(
            REPORT,
            "x86_64-unknown-linux-gnu",
            Some("main.tex:12: Undefined control sequence"),
            scrub,
        )
        .unwrap();
        assert_eq!(p.version, "4.6.0");
        assert_eq!((p.os.as_str(), p.arch.as_str()), ("linux", "x86_64"));
        assert_eq!(p.target, "x86_64-unknown-linux-gnu");
        assert_eq!(p.panic_location, "apps/lemmata/src/editor/buffer.rs:88:9");
        assert_eq!(p.message, "index out of bounds\nin <path>");
        assert!(p.backtrace.contains("lemmata::editor::buffer::slice"));
        assert!(!p.backtrace.contains("/home/runner"), "{}", p.backtrace);
        assert_eq!(
            p.app_log_tail.as_deref(),
            Some("main.tex:12: Undefined control sequence")
        );
        let json: serde_json::Value = serde_json::from_str(&p.to_json()).unwrap();
        for key in [
            "version",
            "os",
            "arch",
            "target",
            "panic_location",
            "message",
            "backtrace",
            "app_log_tail",
        ] {
            assert!(json.get(key).is_some(), "{key} missing from {json}");
        }
        assert!(
            !p.to_json().contains("jane"),
            "no user name leaves the machine"
        );
    }

    #[test]
    fn the_log_tail_is_optional_and_an_empty_one_is_left_out() {
        let none = CrashPayload::from_report_text(REPORT, "t", None, scrub).unwrap();
        assert!(none.app_log_tail.is_none());
        assert!(!none.to_json().contains("app_log_tail"));
        let blank = CrashPayload::from_report_text(REPORT, "t", Some("  \n"), scrub).unwrap();
        assert!(blank.app_log_tail.is_none());
    }

    #[test]
    fn a_session_that_ended_without_a_clean_shutdown_is_a_report_too() {
        let note = "Lemmata crash report\nversion: 4.6.0\nsystem: windows x86_64\ntime: x\nthread: -\nat: -\nmessage: the previous session (4.6.0 pid 7) ended without a clean shutdown\n";
        let p = CrashPayload::from_report_text(note, "t", None, |s| s.to_owned()).unwrap();
        assert!(p.message.starts_with("the previous session"));
        assert!(p.backtrace.is_empty());
        assert_eq!(
            p.summary(),
            "the previous session (4.6.0 pid 7) ended without a clean shutdown"
        );
    }

    #[test]
    fn text_that_is_no_report_is_refused() {
        assert!(CrashPayload::from_report_text("hello", "t", None, |s| s.to_owned()).is_none());
        assert!(
            CrashPayload::from_report_text("Lemmata crash report\nno fields", "t", None, |s| s
                .to_owned())
            .is_none()
        );
    }

    #[test]
    fn a_huge_backtrace_is_cut_to_the_relays_256_kb() {
        let frames = "   1: some::frame\n".repeat(40_000);
        let text = format!(
            "{}backtrace:\n{frames}",
            REPORT.split("backtrace:").next().unwrap()
        );
        let p =
            CrashPayload::from_report_text(&text, "t", Some(&"log line\n".repeat(10_000)), |s| {
                s.to_owned()
            })
            .unwrap();
        let json = p.to_json();
        assert!(json.len() <= MAX_PAYLOAD_BYTES, "{} bytes", json.len());
        assert!(p.backtrace.contains("cut"));
        assert!(p.app_log_tail.unwrap().len() <= MAX_LOG_TAIL_BYTES + 16);
    }

    #[test]
    fn cutting_never_splits_a_character() {
        let text = "é".repeat(100);
        assert!(cut_head(&text, 5).starts_with("éé"));
        assert!(cut_tail(&text, 5).ends_with("éé"));
    }
}
