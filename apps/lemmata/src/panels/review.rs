//! Review comments (comments/model.ts and ReviewPanel.svelte): threads anchored to a quoted piece
//! of text in a file, stored per-thread under `.lemmata/comments/<thread-id>.json` (with
//! transparent legacy `.lemmata/comments.json` migration, `OV-10`), and the panel that lists them.

use crate::icons;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, MenuItem, MenuResult, Size};
use eframe::egui::{self, FontId, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

/// Per-thread comment directory for merge-safe Git collaboration (`OV-10`).
#[allow(dead_code)]
pub const COMMENTS_DIR: &str = ".lemmata/comments";
/// Legacy single-file comments path before per-thread migration (`OV-10`).
#[allow(dead_code)]
pub const LEGACY_FILE: &str = ".lemmata/comments.json";
/// Backup path legacy `.lemmata/comments.json` is renamed to after a clean migration (`OV-10`).
#[allow(dead_code)]
pub const MIGRATED_FILE: &str = ".lemmata/comments.json.migrated";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub body: String,
    #[serde(default)]
    pub created: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    /// The commented file, exact (`FileKey` serializes to its text key: the path itself for
    /// UTF-8, the NUL sentinel otherwise, so the project JSON stays a UTF-8 boundary).
    pub file: crate::paths::FileKey,
    /// 1-based line where the quote started when last seen.
    pub line: usize,
    /// The commented text; empty means the whole line.
    pub quote: String,
    pub body: String,
    pub created: f64,
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub replies: Vec<Reply>,
}

/// Validates a comment thread ID against the strict allowlist `^[A-Za-z0-9_-]{1,64}$` so thread
/// IDs can never traverse directories or smuggle path separators when mapped to
/// `.lemmata/comments/<id>.json` (`OV-10`).
#[allow(dead_code)]
pub fn valid_thread_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_author(v: &Value) -> Option<String> {
    v.get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_one_thread(t: &Value) -> Option<(Thread, bool)> {
    let (Some(id), Some(file), Some(body)) = (
        t.get("id").and_then(Value::as_str),
        t.get("file").and_then(Value::as_str),
        t.get("body").and_then(Value::as_str),
    ) else {
        return None;
    };
    // A legacy entry's `file` can be empty, absolute or `..` (an older AI comment tool wrote
    // it): skip it like any other damaged thread instead of panicking on project open.
    let file = crate::paths::FileKey::parse(file)?;
    let mut skipped = false;
    let replies = match t.get("replies") {
        None => Vec::new(),
        Some(Value::Array(raw)) => {
            let parsed: Vec<Reply> = raw
                .iter()
                .filter_map(|r| {
                    let mut reply: Reply = serde_json::from_value(r.clone()).ok()?;
                    reply.author = reply
                        .author
                        .map(|a| a.trim().to_owned())
                        .filter(|a| !a.is_empty());
                    Some(reply)
                })
                .collect();
            if parsed.len() < raw.len() {
                skipped = true;
            }
            parsed
        }
        Some(_) => {
            skipped = true;
            Vec::new()
        }
    };
    Some((
        Thread {
            id: id.to_owned(),
            file,
            body: body.to_owned(),
            line: t
                .get("line")
                .and_then(Value::as_i64)
                .filter(|l| *l > 0)
                .unwrap_or(1) as usize,
            quote: t
                .get("quote")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            created: t.get("created").and_then(Value::as_f64).unwrap_or(0.0),
            resolved: t.get("resolved").and_then(Value::as_bool) == Some(true),
            author: parse_author(t),
            replies,
        },
        skipped,
    ))
}

/// Threads from the file, and whether damaged ones (or damaged replies) were skipped (writing
/// back would lose them). None when the file isn't valid JSON or lacks a `"threads"` array.
pub fn parse(json: &str) -> Option<(Vec<Thread>, bool)> {
    let data = serde_json::from_str::<Value>(json).ok()?;
    let list = match &data {
        Value::Array(a) => a,
        Value::Object(map) => map.get("threads")?.as_array()?,
        _ => return None,
    };
    let mut skipped = false;
    let mut threads = Vec::with_capacity(list.len());
    for t in list {
        let Some((thread, reply_skipped)) = parse_one_thread(t) else {
            skipped = true;
            continue;
        };
        if reply_skipped {
            skipped = true;
        }
        threads.push(thread);
    }
    Some((threads, skipped))
}

#[cfg(test)]
pub fn serialize(threads: &[Thread]) -> String {
    serde_json::to_string_pretty(&serde_json::json!({ "version": 1, "threads": threads }))
        .unwrap_or_default()
        + "\n"
}

/// Loads all per-thread `.json` files in `.lemmata/comments/` (validating `valid_thread_id(stem)`
/// and `may_read`) and merges any unseen threads from legacy `.lemmata/comments.json` (`OV-10`).
///
/// Returns `(threads, broken_warning, needs_migration)`. `needs_migration` is `true` only when a
/// readable legacy `.lemmata/comments.json` exists and parsed with zero skipped/invalid entries.
#[allow(dead_code)]
pub fn load_project_threads(root: &Path, trusted: bool) -> (Vec<Thread>, Option<String>, bool) {
    let mut threads = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut broken: Option<String> = None;
    let mut note_broken = |msg: String| {
        if broken.is_none() {
            broken = Some(msg);
        }
    };

    let dir = root.join(COMMENTS_DIR);
    if dir.symlink_metadata().is_ok() {
        if !lemmata_env::fs::may_read(root, trusted, &dir) {
            note_broken("links outside the project".to_owned());
        } else if std::fs::metadata(&dir).is_ok_and(|m| m.is_dir()) {
            match std::fs::read_dir(&dir) {
                Ok(rd) => {
                    let mut names: Vec<String> = rd
                        .filter_map(|entry| {
                            let entry = entry.ok()?;
                            let name = entry.file_name().to_str()?.to_owned();
                            name.ends_with(".json").then_some(name)
                        })
                        .collect();
                    names.sort();
                    for name in names {
                        let Some(stem) = name.strip_suffix(".json") else {
                            continue;
                        };
                        if !valid_thread_id(stem) {
                            note_broken("has comment files with invalid names".to_owned());
                            continue;
                        }
                        let full = dir.join(&name);
                        if !lemmata_env::fs::may_read(root, trusted, &full) {
                            note_broken("has comment files linking outside the project".to_owned());
                            continue;
                        }
                        let raw = match lemmata_env::fs::read_to_string(&full) {
                            Ok(s) => s,
                            Err(_) => {
                                note_broken("has comment files Lemmata can't read".to_owned());
                                continue;
                            }
                        };
                        let parsed = serde_json::from_str::<Value>(&raw)
                            .ok()
                            .and_then(|v| parse_one_thread(&v));
                        match parsed {
                            Some((t, reply_skipped)) if t.id == stem => {
                                if reply_skipped {
                                    note_broken("has entries Lemmata can't read".to_owned());
                                }
                                if seen_ids.insert(t.id.clone()) {
                                    threads.push(t);
                                }
                            }
                            _ => {
                                note_broken("has comment files Lemmata can't read".to_owned());
                            }
                        }
                    }
                }
                Err(e) => note_broken(e.to_string()),
            }
        }
    }

    let mut needs_migration = false;
    let legacy = root.join(LEGACY_FILE);
    if legacy.symlink_metadata().is_ok() {
        if !lemmata_env::fs::may_read(root, trusted, &legacy) {
            note_broken("links outside the project".to_owned());
        } else {
            match lemmata_env::fs::read_to_string(&legacy) {
                Ok(raw) => match parse(&raw) {
                    Some((legacy_threads, mut skipped)) => {
                        for t in legacy_threads {
                            if !valid_thread_id(&t.id) {
                                skipped = true;
                                continue;
                            }
                            if seen_ids.insert(t.id.clone()) {
                                threads.push(t);
                            }
                        }
                        if skipped {
                            note_broken("has entries Lemmata can't read".to_owned());
                        } else {
                            needs_migration = true;
                        }
                    }
                    None => note_broken("isn't valid JSON".to_owned()),
                },
                Err(e) => note_broken(e.to_string()),
            }
        }
    }

    (threads, broken, needs_migration)
}

/// Persists a single comment thread to `.lemmata/comments/<id>.json` atomically after checking
/// [`valid_thread_id`] and [`lemmata_env::fs::may_write`] (`OV-10`).
#[allow(dead_code)]
pub fn save_thread(root: &Path, trusted: bool, thread: &Thread) -> Result<(), String> {
    if !valid_thread_id(&thread.id) {
        return Err(format!("Invalid comment thread ID: {:?}", thread.id));
    }
    let dir = root.join(COMMENTS_DIR);
    let path = dir.join(format!("{}.json", thread.id));
    lemmata_env::fs::may_write(root, trusted, &dir).map_err(|e| e.to_string())?;
    lemmata_env::fs::may_write(root, trusted, &path).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    lemmata_env::fs::may_write(root, trusted, &path).map_err(|e| e.to_string())?;
    let mut bytes = serde_json::to_vec_pretty(thread).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    lemmata_env::fs::write_atomic(&path, &bytes)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Deletes `.lemmata/comments/<id>.json` after checking [`valid_thread_id`] and
/// [`lemmata_env::fs::may_write`] (`OV-10`). Missing files succeed cleanly.
#[allow(dead_code)]
pub fn delete_thread_file(root: &Path, trusted: bool, id: &str) -> Result<(), String> {
    if !valid_thread_id(id) {
        return Err(format!("Invalid comment thread ID: {id:?}"));
    }
    let path = root.join(COMMENTS_DIR).join(format!("{id}.json"));
    lemmata_env::fs::may_write(root, trusted, &path).map_err(|e| e.to_string())?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Migrates `threads` into `.lemmata/comments/<id>.json` and renames legacy `.lemmata/comments.json`
/// to `.lemmata/comments.json.migrated` **only** when `!skipped` (`OV-10`).
///
/// Returns `Ok(true)` if the legacy file was renamed, or `Ok(false)` if `skipped` was true (or the
/// legacy file was already absent).
#[allow(dead_code)]
pub fn migrate_legacy(
    root: &Path,
    trusted: bool,
    threads: &[Thread],
    skipped: bool,
) -> Result<bool, String> {
    for t in threads {
        save_thread(root, trusted, t)?;
    }
    if skipped {
        return Ok(false);
    }
    let legacy = root.join(LEGACY_FILE);
    if legacy.symlink_metadata().is_err() {
        return Ok(false);
    }
    let migrated = root.join(MIGRATED_FILE);
    lemmata_env::fs::may_write(root, trusted, &legacy).map_err(|e| e.to_string())?;
    lemmata_env::fs::may_write(root, trusted, &migrated).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    if migrated.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(&migrated);
    }
    std::fs::rename(&legacy, &migrated).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Formats all open (unresolved) comment threads as Markdown grouped by `file:line`, including
/// quoted passages, author names, and replies (`OV-10`: "Copy open comments as Markdown").
#[allow(dead_code)]
pub fn format_open_markdown(threads: &[Thread]) -> String {
    let mut open: Vec<&Thread> = threads.iter().filter(|t| !t.resolved).collect();
    if open.is_empty() {
        return String::new();
    }
    open.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then(a.line.cmp(&b.line))
            .then_with(|| a.created.total_cmp(&b.created))
    });
    let mut out = String::new();
    let mut current_file: Option<&str> = None;
    for t in open {
        if current_file != Some(t.file.as_str()) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("## ");
            out.push_str(&t.file);
            out.push_str("\n\n");
            current_file = Some(t.file.as_str());
        }
        out.push_str(&format!("- **Line {}**", t.line));
        if let Some(author) = t.author.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            out.push_str(&format!(" ({author})"));
        }
        out.push('\n');
        let quote = t.quote.trim();
        if !quote.is_empty() {
            for line in quote.lines() {
                out.push_str("  > ");
                out.push_str(line);
                out.push('\n');
            }
        }
        for line in t.body.lines() {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
        for r in &t.replies {
            out.push_str("  - ");
            if let Some(author) = r.author.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                out.push_str(&format!("**{author}:** "));
            }
            let mut lines = r.body.lines();
            if let Some(first) = lines.next() {
                out.push_str(first);
                out.push('\n');
                for cont in lines {
                    out.push_str("    ");
                    out.push_str(cont);
                    out.push('\n');
                }
            } else {
                out.push('\n');
            }
        }
    }
    out
}

/// Appends a reply directly to the matching thread in `threads` (`BUG-168` in-place helper so
/// multiple actions in one frame never overwrite each other).
pub fn append_reply(
    threads: &mut [Thread],
    id: &str,
    body: String,
    created: f64,
    author: Option<String>,
) -> bool {
    if let Some(t) = threads.iter_mut().find(|t| t.id == id) {
        t.replies.push(Reply {
            body,
            created,
            author,
        });
        true
    } else {
        false
    }
}

/// Updates the `resolved` state of the matching thread in place (`BUG-168` helper).
pub fn set_resolved(threads: &mut [Thread], id: &str, resolved: bool) -> bool {
    if let Some(t) = threads.iter_mut().find(|t| t.id == id) {
        t.resolved = resolved;
        true
    } else {
        false
    }
}

/// Removes the matching thread in place (`BUG-168` helper).
pub fn remove_thread(threads: &mut Vec<Thread>, id: &str) -> bool {
    let before = threads.len();
    threads.retain(|t| t.id != id);
    threads.len() != before
}

pub fn new_id(now_ms: f64) -> String {
    let rnd = std::collections::hash_map::RandomState::new();
    let r = std::hash::BuildHasher::hash_one(&rnd, now_ms.to_bits()) % 2_176_782_336; // 36^6
    format!("{}-{:0>6}", radix36(now_ms as u64), radix36(r))
}

fn radix36(mut n: u64) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

/// Where a thread's quote is in `text` now (chars): the copy nearest its last known line; a quote
/// that's gone falls back to its line, if the file still has it.
pub fn locate(text: &str, line: usize, quote: &str) -> Option<(usize, usize, usize)> {
    // Asked again at every key while a file has comments: no copy of the text, and the
    // standard library's search instead of a comparison at every char.
    if !quote.is_empty() {
        let len = quote.chars().count();
        let (mut best, mut seen, mut lines, mut chars) = (None, 0, 1, 0);
        let mut from = 0;
        while let Some(i) = text[from..].find(quote) {
            let at = from + i;
            lines += text.as_bytes()[seen..at]
                .iter()
                .filter(|&&b| b == b'\n')
                .count();
            chars += text[seen..at].chars().count();
            seen = at;
            // The nearest copy to its line, the first on a tie; overlapping copies count.
            if best.is_none_or(|(_, _, l): (usize, usize, usize)| {
                lines.abs_diff(line) < l.abs_diff(line)
            }) {
                best = Some((chars, chars + len, lines));
            }
            from = at + text[at..].chars().next().map_or(1, char::len_utf8);
        }
        if best.is_some() {
            return best;
        }
    }
    let mut start = 0;
    for (n, l) in text.split('\n').enumerate() {
        let len = l.chars().count();
        if n + 1 == line {
            return Some((start, start + len, line));
        }
        start += len + 1;
    }
    None
}

/// [`locate`] over a rope: the same answer without copying the whole text (SH-07), for the
/// per-keystroke comment marks.
pub fn locate_rope(rope: &ropey::Rope, line: usize, quote: &str) -> Option<(usize, usize, usize)> {
    let needle = quote.as_bytes();
    if !needle.is_empty() {
        // KMP over the rope's chunks, so a quote spanning lines is found as one string would.
        let mut fail = vec![0usize; needle.len()];
        for i in 1..needle.len() {
            let mut k = fail[i - 1];
            while k > 0 && needle[i] != needle[k] {
                k = fail[k - 1];
            }
            if needle[i] == needle[k] {
                k += 1;
            }
            fail[i] = k;
        }
        let len = quote.chars().count();
        let mut best: Option<(usize, usize, usize)> = None;
        let (mut matched, mut pos) = (0usize, 0usize);
        for chunk in rope.chunks() {
            for &b in chunk.as_bytes() {
                while matched > 0 && b != needle[matched] {
                    matched = fail[matched - 1];
                }
                if b == needle[matched] {
                    matched += 1;
                }
                pos += 1;
                if matched == needle.len() {
                    let at = pos - needle.len();
                    let l = rope.byte_to_line(at) + 1;
                    let ch = rope.byte_to_char(at);
                    // The nearest copy to its line, the first on a tie; overlapping copies count.
                    if best.is_none_or(|(_, _, bl)| l.abs_diff(line) < bl.abs_diff(line)) {
                        best = Some((ch, ch + len, l));
                    }
                    matched = fail[matched - 1];
                }
            }
        }
        if best.is_some() {
            return best;
        }
    }
    // A quote that's gone falls back to its line, if the file still has it.
    if line < 1 || line > rope.len_lines() {
        return None;
    }
    let l = rope.line(line - 1);
    let mut len = l.len_chars();
    if len > 0 && l.char(len - 1) == '\n' {
        len -= 1;
    }
    let start = rope.line_to_char(line - 1);
    Some((start, start + len, line))
}

/// What the panel asks of the workspace.
pub enum Action {
    Add(String),
    CancelDraft,
    Select(Thread),
    Reply(String, String),
    /// Answer and close the thread in one go: the usual way to settle a co-author's remark.
    ReplyResolve(String, String),
    Resolve(String, bool),
    Delete(String),
    /// Copy all open comments formatted as Markdown (`OV-10`).
    CopyOpenMarkdown,
    /// Unignore `.lemmata/comments/` in `.gitignore` (`OV-10`).
    ShareInGit,
}

/// Which threads the panel lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    Open,
    /// Open threads whose last word is somebody else's.
    NeedsReply,
    Resolved,
}

impl Filter {
    fn index(self) -> usize {
        match self {
            Self::Open => 0,
            Self::NeedsReply => 1,
            Self::Resolved => 2,
        }
    }

    fn from_index(i: usize) -> Self {
        match i {
            1 => Self::NeedsReply,
            2 => Self::Resolved,
            _ => Self::Open,
        }
    }

    /// Whether `t` belongs to this list, for a reader called `me`.
    pub fn keeps(self, t: &Thread, me: Option<&str>) -> bool {
        match self {
            Self::Open => !t.resolved,
            Self::NeedsReply => awaiting_reply(t, me),
            Self::Resolved => t.resolved,
        }
    }
}

fn same_person(a: Option<&str>, b: Option<&str>) -> bool {
    match (a.map(str::trim), b.map(str::trim)) {
        (Some(a), Some(b)) => !a.is_empty() && a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// An open thread whose last message, the comment itself or the newest reply, is by somebody
/// other than `me`: what a co-author is still waiting to hear back on. Without a known `me`
/// (no Git user name), or when the last message has no author, nothing can be said, so nothing
/// is flagged.
pub fn awaiting_reply(t: &Thread, me: Option<&str>) -> bool {
    if t.resolved || me.is_none_or(|m| m.trim().is_empty()) {
        return false;
    }
    let last = t
        .replies
        .iter()
        .max_by(|a, b| a.created.total_cmp(&b.created))
        .map_or(t.author.as_deref(), |r| r.author.as_deref());
    last.is_some_and(|l| !l.trim().is_empty()) && !same_person(last, me)
}

/// Answers thread `id` and resolves it in one step. False when there is no such thread or the
/// answer is empty (then nothing changes).
pub fn reply_and_resolve(
    threads: &mut [Thread],
    id: &str,
    body: String,
    now: f64,
    author: Option<String>,
) -> bool {
    let body = body.trim().to_owned();
    if body.is_empty() || !append_reply(threads, id, body, now, author) {
        return false;
    }
    set_resolved(threads, id, true)
}

#[derive(Default)]
pub struct Review {
    filter: Filter,
    menu_open: bool,
    text: String,
    draft_focused: bool,
    replies: std::collections::HashMap<String, String>,
    confirm_delete: Option<String>,
}

fn excerpt(q: &str) -> String {
    if q.chars().count() > 160 {
        q.chars().take(160).collect::<String>() + "…"
    } else {
        q.to_owned()
    }
}

/// The filter labels as the options of `widgets::segmented`.
fn options(labels: &[String; 3]) -> Vec<(Option<icons::Icon>, &str)> {
    labels.iter().map(|t| (None, t.as_str())).collect()
}

fn format_meta(author: Option<&str>, created: f64) -> String {
    let author = author.map(str::trim).filter(|s| !s.is_empty());
    let when = (created > 0.0).then(|| crate::when::medium_ms(created));
    match (author, when) {
        (Some(a), Some(w)) => format!("{a} · {w}"),
        (Some(a), None) => a.to_owned(),
        (None, Some(w)) => w,
        (None, None) => String::new(),
    }
}

impl Review {
    /// A new draft starts empty, whatever was typed into the last one.
    pub fn clear_draft(&mut self) {
        self.text.clear();
        self.draft_focused = false;
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        threads: &[Thread],
        active: Option<&str>,
        draft: Option<(&str, usize, &str)>,
        me: Option<&str>,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, p.app);
        let open_count = threads.iter().filter(|t| !t.resolved).count();
        let reply_count = threads.iter().filter(|t| awaiting_reply(t, me)).count();

        // The header every side panel shares; the filter has a row of its own beneath it.
        let was_menu_open = self.menu_open;
        let mut more_rect = None;
        let mut more_clicked = false;
        let below_head = crate::workspace::panels::side_head(ui, p, "Comments", |ui| {
            let more = Button::icon(icons::ELLIPSIS, "Comment actions")
                .size(Size::Sm)
                .on(was_menu_open)
                .show_icon(ui, p)
                .on_hover_text("More comment actions");
            more_clicked = more.clicked();
            more_rect = Some(more.rect);
        });
        if more_clicked {
            self.menu_open = !was_menu_open;
        }
        if self.menu_open
            && let Some(anchor) = more_rect
        {
            let items = [
                MenuItem::new(icons::COPY, "Copy open comments as Markdown")
                    .enabled(open_count > 0),
                MenuItem::new(icons::GIT_BRANCH, "Share comments in Git"),
            ];
            match widgets::drop_menu(
                ui.ctx(),
                p,
                egui::Id::unique("review-more-menu"),
                anchor,
                true,
                &items,
            ) {
                MenuResult::Clicked(0) => {
                    self.menu_open = false;
                    out.push(Action::CopyOpenMarkdown);
                }
                MenuResult::Clicked(1) => {
                    self.menu_open = false;
                    out.push(Action::ShareInGit);
                }
                MenuResult::Closed => self.menu_open = false,
                _ => {}
            }
        }

        // Open | Needs reply | Resolved, in the short wording when the panel is narrow.
        let inset = theme::space::PANEL_INSET;
        let filter_rect = Rect::from_min_size(
            pos2(below_head.left() + inset, below_head.top()),
            vec2((below_head.width() - 2.0 * inset).max(0.0), 32.0),
        );
        let mut fui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(filter_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let long = [
            format!("Open {open_count}"),
            format!("Needs reply {reply_count}"),
            "Resolved".to_owned(),
        ];
        let short = [
            format!("Open {open_count}"),
            format!("Reply {reply_count}"),
            "Done".to_owned(),
        ];
        let narrow = |l: &[String; 3]| widgets::segmented_width(&fui, &options(l), false);
        let labels = if narrow(&long) <= filter_rect.width() {
            long
        } else {
            short
        };
        if let Some(i) =
            widgets::segmented(&mut fui, p, &options(&labels), self.filter.index(), false)
        {
            self.filter = Filter::from_index(i);
        }

        if draft.is_none() {
            self.draft_focused = false;
        }
        let body_rect = Rect::from_min_max(pos2(rect.left(), filter_rect.bottom() + 4.0), rect.max);
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body_rect));
        let mut shown: Vec<&Thread> = threads
            .iter()
            .filter(|t| self.filter.keeps(t, me))
            .collect();
        shown.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
        egui::ScrollArea::vertical()
            .id_salt("review")
            .auto_shrink([false, false])
            .show(&mut c, |ui| {
                egui::Frame::NONE
                    .inner_margin(Margin {
                        left: 10,
                        right: 10,
                        top: 6,
                        bottom: 14,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 8.0;
                        let card =
                            |ui: &mut Ui, is_active: bool, add: &mut dyn FnMut(&mut Ui)| {
                                let stroke = if is_active {
                                    Stroke::new(2.0, p.accent)
                                } else {
                                    Stroke::new(1.0, p.card_hairline)
                                };
                                egui::Frame::new()
                                    .fill(p.surface)
                                    .stroke(stroke)
                                    .corner_radius(theme::R_MD)
                                    .shadow(p.shadow_card)
                                    .inner_margin(Margin::symmetric(11, 10))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.spacing_mut().item_spacing.y = 6.0;
                                        add(ui);
                                    });
                            };
                        let quote = |ui: &mut Ui, q: &str| {
                            if q.trim().is_empty() {
                                return;
                            }
                            let r = egui::Frame::NONE
                                .inner_margin(Margin {
                                    left: 9,
                                    right: 4,
                                    top: 1,
                                    bottom: 1,
                                })
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(excerpt(q))
                                                .size(12.0)
                                                .italics()
                                                .color(p.muted),
                                        )
                                        .wrap(),
                                    );
                                });
                            let b = r.response.rect;
                            ui.painter().vline(
                                b.left() + 1.0,
                                b.y_range(),
                                Stroke::new(2.0, p.warn),
                            );
                        };
                        if let Some((file, line, q)) = draft {
                            let mut add = false;
                            let mut cancel = false;
                            card(ui, true, &mut |ui| {
                                ui.label(
                                    egui::RichText::new(format!("{file}:{line}"))
                                        .font(FontId::monospace(11.0))
                                        .color(p.faint),
                                );
                                quote(ui, q);
                                let r = widgets::text_area(
                                    ui,
                                    p,
                                    &mut self.text,
                                    "Write a comment",
                                    3,
                                    true,
                                );
                                if !self.draft_focused {
                                    r.request_focus();
                                    self.draft_focused = true;
                                }
                                if r.has_focus()
                                    && ui.input(|i| {
                                        i.key_pressed(egui::Key::Enter) && i.modifiers.command
                                    })
                                {
                                    add = true;
                                }
                                if (r.has_focus() || r.lost_focus())
                                    && ui.input_mut(|i| {
                                        i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                                    })
                                {
                                    cancel = true;
                                }
                                ui.allocate_ui_with_layout(
                                    vec2(ui.available_width(), 28.0),
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        if Button::new("Comment")
                                            .kind(Kind::Primary)
                                            .size(Size::Sm)
                                            .enabled(!self.text.trim().is_empty())
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            add = true;
                                        }
                                        if Button::new("Cancel").size(Size::Sm).show(ui, p).clicked()
                                        {
                                            cancel = true;
                                        }
                                    },
                                );
                            });
                            if add && !self.text.trim().is_empty() {
                                out.push(Action::Add(self.text.trim().to_owned()));
                                self.text.clear();
                            }
                            if cancel {
                                self.text.clear();
                                out.push(Action::CancelDraft);
                            }
                        }
                        if shown.is_empty() && draft.is_none() {
                            egui::Frame::NONE
                                .inner_margin(Margin::symmetric(4, 10))
                                .show(ui, |ui| {
                                    let t = if threads.is_empty() {
                                        "No comments yet. Select some text and choose Add comment (in the editor toolbar or the command palette)."
                                    } else if self.filter == Filter::Resolved {
                                        "No resolved comments."
                                    } else if self.filter == Filter::NeedsReply {
                                        "Nothing is waiting for your reply."
                                    } else {
                                        "No open comments."
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(t).size(12.5).color(p.muted),
                                        )
                                        .wrap(),
                                    );
                                });
                        }
                        for t in shown {
                            let is_active = active == Some(t.id.as_str());
                            card(ui, is_active, &mut |ui| {
                                if t.resolved {
                                    ui.set_opacity(0.75);
                                }
                                let head = ui
                                    .scope(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{}:{}",
                                                    t.file, t.line
                                                ))
                                                .font(FontId::monospace(11.0))
                                                .color(p.faint),
                                            );
                                            if awaiting_reply(t, me) {
                                                widgets::chip(
                                                    ui,
                                                    p,
                                                    None,
                                                    "Needs reply",
                                                    widgets::ChipTone::Warn,
                                                )
                                                .widget_info(|| {
                                                    egui::WidgetInfo::labeled(
                                                        egui::Role::Label,
                                                        true,
                                                        "Needs reply",
                                                    )
                                                });
                                            }
                                            let meta = format_meta(t.author.as_deref(), t.created);
                                            if !meta.is_empty() {
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.add(
                                                            egui::Label::new(
                                                                egui::RichText::new(meta)
                                                                    .size(11.0)
                                                                    .color(p.faint),
                                                            )
                                                            .truncate(),
                                                        );
                                                    },
                                                );
                                            }
                                        });
                                        quote(ui, &t.quote);
                                    })
                                    .response;
                                let head = ui
                                    .interact(
                                        head.rect,
                                        ui.scope_id().with(("thread", &t.id)),
                                        Sense::click(),
                                    )
                                    .on_hover_text("Show in the editor")
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                if head.clicked() {
                                    self.confirm_delete = None;
                                    out.push(Action::Select(t.clone()));
                                }
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&t.body).size(12.5).color(p.ink),
                                    )
                                    .wrap(),
                                );
                                for r in &t.replies {
                                    let fr = egui::Frame::NONE
                                        .inner_margin(Margin {
                                            left: 12,
                                            right: 0,
                                            top: 2,
                                            bottom: 2,
                                        })
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(&r.body)
                                                        .size(12.5)
                                                        .color(p.ink),
                                                )
                                                .wrap(),
                                            );
                                            let reply_meta =
                                                format_meta(r.author.as_deref(), r.created);
                                            if !reply_meta.is_empty() {
                                                ui.label(
                                                    egui::RichText::new(reply_meta)
                                                        .size(11.0)
                                                        .color(p.faint),
                                                );
                                            }
                                        });
                                    let b = fr.response.rect;
                                    ui.painter().vline(
                                        b.left() + 4.0,
                                        b.y_range(),
                                        Stroke::new(2.0, p.border),
                                    );
                                }
                                if is_active && !t.resolved {
                                    let reply = self.replies.entry(t.id.clone()).or_default();
                                    let mut submit_reply = false;
                                    let mut submit_reply_resolve = false;
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        let bw = 56.0;
                                        let iw = (ui.available_width() - bw - 6.0).max(80.0);
                                        let r = ui
                                            .allocate_ui(vec2(iw, 30.0), |ui| {
                                                widgets::text_input(ui, p, reply, "Reply", false)
                                            })
                                            .inner;
                                        ui.ctx().accesskit_node_builder(r.id, |n| {
                                            n.set_label("Reply")
                                        });
                                        if r.lost_focus()
                                            && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                            && !reply.trim().is_empty()
                                        {
                                            submit_reply = true;
                                        }
                                        if Button::new("Reply")
                                            .kind(Kind::Primary)
                                            .size(Size::Sm)
                                            .enabled(!reply.trim().is_empty())
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            submit_reply = true;
                                        }
                                    });
                                    // With an answer typed, it can also settle the thread.
                                    if !reply.trim().is_empty() {
                                        ui.allocate_ui_with_layout(
                                            vec2(ui.available_width(), 26.0),
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if Button::new("Reply & resolve")
                                                    .size(Size::Sm)
                                                    .show(ui, p)
                                                    .clicked()
                                                {
                                                    submit_reply_resolve = true;
                                                }
                                            },
                                        );
                                    }
                                    if submit_reply_resolve {
                                        out.push(Action::ReplyResolve(
                                            t.id.clone(),
                                            reply.trim().to_owned(),
                                        ));
                                        reply.clear();
                                    } else if submit_reply {
                                        out.push(Action::Reply(
                                            t.id.clone(),
                                            reply.trim().to_owned(),
                                        ));
                                        reply.clear();
                                    }
                                }
                                ui.allocate_ui_with_layout(
                                    vec2(ui.available_width(), 28.0),
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        if self.confirm_delete.as_deref() == Some(t.id.as_str()) {
                                            if Button::new("Delete for good")
                                                .size(Size::Sm)
                                                .fill(p.error)
                                                .ink(p.accent_ink)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                self.confirm_delete = None;
                                                self.replies.remove(&t.id);
                                                out.push(Action::Delete(t.id.clone()));
                                            }
                                            if Button::new("Cancel")
                                                .size(Size::Sm)
                                                .show(ui, p)
                                                .clicked()
                                            {
                                                self.confirm_delete = None;
                                            }
                                        } else {
                                            // Delete sits in a "…" menu, away from Resolve.
                                            let menu_id = egui::Id::unique(("comment-menu", &t.id));
                                            let was_open = ui.ctx().data(|d| d.get_temp::<bool>(menu_id)).unwrap_or(false);
                                            let more = Button::icon(icons::ELLIPSIS, "More actions for this comment")
                                                .size(Size::Sm)
                                                .kind(Kind::Ghost)
                                                .on(was_open)
                                                .show_icon(ui, p)
                                                .on_hover_text("More actions");
                                            let mut open = was_open ^ more.clicked();
                                            if open {
                                                let items = [MenuItem::new(icons::TRASH, "Delete…").danger()];
                                                match widgets::drop_menu(ui.ctx(), p, menu_id.with("menu"), more.rect, true, &items) {
                                                    MenuResult::Clicked(_) => {
                                                        open = false;
                                                        self.confirm_delete = Some(t.id.clone());
                                                    }
                                                    MenuResult::Closed => open = false,
                                                    MenuResult::Open => {}
                                                }
                                            }
                                            ui.ctx().data_mut(|d| d.insert_temp(menu_id, open));
                                        }
                                        if Button::new(if t.resolved {
                                            "Reopen"
                                        } else {
                                            "Resolve"
                                        })
                                        .size(Size::Sm)
                                        .show(ui, p)
                                        .clicked()
                                        {
                                            let next = !t.resolved;
                                            if next {
                                                self.replies.remove(&t.id);
                                            }
                                            out.push(Action::Resolve(t.id.clone(), next));
                                        }
                                    },
                                );
                            });
                        }
                    });
            });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str, file: &str, line: usize, body: &str, created: f64) -> Thread {
        Thread {
            id: id.into(),
            file: file.into(),
            line,
            quote: String::new(),
            body: body.into(),
            created,
            resolved: false,
            author: None,
            replies: vec![],
        }
    }

    // comments/model.test.ts
    #[test]
    fn round_trips_and_ignores_damaged_entries() {
        let mut t = thread("a", "main.tex", 1, "Check this", 1.0);
        t.author = Some("Alice".into());
        t.replies.push(Reply {
            body: "ok".into(),
            created: 2.0,
            author: Some("Bob".into()),
        });
        assert_eq!(
            parse(&serialize(std::slice::from_ref(&t))),
            Some((vec![t], false))
        );
        assert_eq!(
            parse(r#"{"threads":[{"id":1},{"id":"b","file":"x.tex","body":"b","line":-3}]}"#),
            Some((vec![thread("b", "x.tex", 1, "b", 0.0)], true))
        );
        // A reply without a time or author still reads.
        let (t, skipped) =
            parse(r#"[{"id":"a","file":"x.tex","body":"b","replies":[{"body":"r"}]}]"#).unwrap();
        assert!(!skipped && t[0].replies[0].created == 0.0 && t[0].replies[0].author.is_none());
        assert!(
            parse("not json").is_none(),
            "a broken file is told apart from an empty one"
        );
        assert!(new_id(1.7e12).contains('-'));
        assert!(valid_thread_id(&new_id(1.7e12)));
    }

    #[test]
    fn a_legacy_thread_with_an_unusable_file_is_skipped_instead_of_panicking() {
        for file in ["", "/etc/passwd", "../outside.tex", "a/../../b.tex"] {
            let json = format!(r#"{{"threads":[{{"id":"a","file":{file:?},"body":"b"}}]}}"#);
            assert_eq!(
                parse(&json),
                Some((vec![], true)),
                "{file:?} must be a damaged thread, not a crash"
            );
        }
        // A plain thread next to it still loads.
        let json = r#"{"threads":[{"id":"a","file":null,"body":"b"},
                                  {"id":"b","file":"main.tex","body":"ok"}]}"#;
        assert_eq!(
            parse(json),
            Some((vec![thread("b", "main.tex", 1, "ok", 0.0)], true))
        );
    }

    #[test]
    fn locates_quotes_near_their_line() {
        let text = "intro\nthe result\nmore\nmore\nthe result\nend";
        assert_eq!(locate(text, 4, "the result"), Some((27, 37, 5)));
        assert_eq!(locate(text, 1, "the result").map(|l| l.2), Some(2));
        let text = "one\ntwo\nthree";
        assert_eq!(locate(text, 2, "vanished"), Some((4, 7, 2)));
        assert_eq!(locate(text, 3, ""), Some((8, 13, 3)));
        assert_eq!(locate(text, 9, ""), None);
        assert_eq!(locate(text, 0, ""), None);
        // Overlapping copies (they share the middle ä), in chars, not bytes.
        assert_eq!(locate("ää\nä\nä", 2, "ä\nä"), Some((3, 6, 2)));
        assert_eq!(locate("ää\nä\nä", 1, "ä\nä"), Some((1, 4, 1)));
    }

    #[test]
    fn rope_locate_agrees_with_text_locate() {
        let texts = [
            "intro\nthe result\nmore\nmore\nthe result\nend",
            "one\ntwo\nthree",
            "ää\nä\nä",
            "a\r\nb\r\nquote here\r\nquote here",
            "no trailing newline\nsecond line",
            "\n\n\n",
            "",
        ];
        let quotes = [
            "the result",
            "vanished",
            "",
            "ä\nä",
            "quote here",
            "\n",
            "e",
            "zz",
        ];
        for text in texts {
            let rope = ropey::Rope::from_str(text);
            for line in 0..6 {
                for quote in quotes {
                    assert_eq!(
                        locate_rope(&rope, line, quote),
                        locate(text, line, quote),
                        "{text:?} line {line} quote {quote:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn rejects_missing_or_non_array_threads_and_flags_malformed_replies() {
        // BUG-073: missing or non-array "threads" and non-container roots must return None
        // rather than Some((vec![], false)) so callers never overwrite damaged files.
        assert_eq!(parse("{}"), None);
        assert_eq!(parse(r#"{"version":1}"#), None);
        assert_eq!(parse(r#"{"threads":null}"#), None);
        assert_eq!(parse(r#"{"threads":{}}"#), None);
        assert_eq!(parse(r#"{"threads":"corrupt"}"#), None);
        assert_eq!(parse(r#"{"threads":42}"#), None);
        assert_eq!(parse("null"), None);
        assert_eq!(parse("42"), None);
        assert_eq!(parse("\"hello\""), None);

        // Legitimate empty lists still parse cleanly with skipped == false.
        assert_eq!(
            parse(r#"{"version":1,"threads":[]}"#),
            Some((vec![], false))
        );
        assert_eq!(parse("[]"), Some((vec![], false)));

        // Malformed replies inside an otherwise valid thread must set skipped == true.
        let (threads, skipped) = parse(
            r#"{"threads":[{"id":"a","file":"main.tex","body":"check","replies":[{"body":"good","created":1.0},{"body":123},{"missing_body":true}]}]}"#,
        )
        .unwrap();
        assert!(skipped, "dropped replies must set skipped = true");
        assert_eq!(threads.len(), 1);
        assert_eq!(
            threads[0].replies,
            vec![Reply {
                body: "good".into(),
                created: 1.0,
                author: None,
            }]
        );

        // Non-array "replies" field on a thread must also set skipped == true.
        let (threads, skipped) = parse(
            r#"{"threads":[{"id":"a","file":"main.tex","body":"check","replies":"corrupt"}]}"#,
        )
        .unwrap();
        assert!(skipped, "non-array replies must set skipped = true");
        assert_eq!(threads.len(), 1);
        assert!(threads[0].replies.is_empty());
    }

    #[test]
    fn valid_thread_id_rejects_traversal_and_accepts_allowlist() {
        assert!(valid_thread_id("abc-123_XYZ"));
        assert!(valid_thread_id("a"));
        assert!(valid_thread_id(&"x".repeat(64)));

        assert!(!valid_thread_id(""));
        assert!(!valid_thread_id(&"x".repeat(65)));
        assert!(!valid_thread_id(".."));
        assert!(!valid_thread_id("../evil"));
        assert!(!valid_thread_id("a/b"));
        assert!(!valid_thread_id("a\\b"));
        assert!(!valid_thread_id(".hidden"));
        assert!(!valid_thread_id("id.json"));
        assert!(!valid_thread_id("with space"));
        assert!(!valid_thread_id("id\0null"));
        assert!(!valid_thread_id("über"));
    }

    #[test]
    fn save_load_and_delete_per_thread_files_atomically() {
        let tmp = crate::testing::tempdir().unwrap();
        let root = tmp.path();

        let mut t1 = thread("t-1", "main.tex", 10, "Verify bound", 100.0);
        t1.quote = "x < 1".into();
        t1.author = Some("Ada".into());
        save_thread(root, false, &t1).unwrap();

        let file = root.join(COMMENTS_DIR).join("t-1.json");
        assert!(file.is_file());
        let raw = std::fs::read_to_string(&file).unwrap();
        assert!(raw.contains("\"author\": \"Ada\""));

        let (loaded, broken, needs_migration) = load_project_threads(root, false);
        assert_eq!(loaded, vec![t1]);
        assert!(broken.is_none());
        assert!(!needs_migration);

        // Invalid thread IDs are rejected before touching disk.
        let bad = thread("../escape", "main.tex", 1, "nope", 0.0);
        assert!(save_thread(root, false, &bad).is_err());
        assert!(delete_thread_file(root, false, "../escape").is_err());
        assert!(!root.join("escape.json").exists());

        // Deleting removes the file cleanly and is idempotent.
        delete_thread_file(root, false, "t-1").unwrap();
        assert!(!file.exists());
        delete_thread_file(root, false, "t-1").unwrap();
    }

    #[test]
    fn migrate_legacy_renames_only_when_skipped_is_false() {
        // Case 1: Clean legacy file (`skipped == false`) -> writes per-thread files AND renames.
        let tmp_clean = crate::testing::tempdir().unwrap();
        let root_clean = tmp_clean.path();
        std::fs::create_dir_all(root_clean.join(".lemmata")).unwrap();
        let t1 = thread("leg-1", "main.tex", 3, "Legacy note", 50.0);
        std::fs::write(
            root_clean.join(LEGACY_FILE),
            serialize(std::slice::from_ref(&t1)),
        )
        .unwrap();

        let (loaded, broken, needs_migration) = load_project_threads(root_clean, false);
        assert_eq!(loaded, vec![t1.clone()]);
        assert!(broken.is_none());
        assert!(needs_migration);

        let renamed = migrate_legacy(root_clean, false, &loaded, false).unwrap();
        assert!(renamed);
        assert!(!root_clean.join(LEGACY_FILE).exists());
        assert!(root_clean.join(MIGRATED_FILE).is_file());
        assert!(root_clean.join(COMMENTS_DIR).join("leg-1.json").is_file());

        // Subsequent load sees per-thread file and no longer needs migration.
        let (reloaded, broken2, needs_mig2) = load_project_threads(root_clean, false);
        assert_eq!(reloaded, vec![t1.clone()]);
        assert!(broken2.is_none());
        assert!(!needs_mig2);

        // Case 2: Damaged legacy file (`skipped == true`) -> writes valid per-thread files but
        // MUST NOT rename `.lemmata/comments.json` so damaged entries are preserved.
        let tmp_dmg = crate::testing::tempdir().unwrap();
        let root_dmg = tmp_dmg.path();
        std::fs::create_dir_all(root_dmg.join(".lemmata")).unwrap();
        std::fs::write(
            root_dmg.join(LEGACY_FILE),
            r#"{"threads":[{"id":999},{"id":"ok-1","file":"main.tex","body":"keep me","line":2}]}"#,
        )
        .unwrap();

        let (loaded_dmg, broken_dmg, needs_mig_dmg) = load_project_threads(root_dmg, false);
        assert_eq!(loaded_dmg.len(), 1);
        assert_eq!(loaded_dmg[0].id, "ok-1");
        assert!(broken_dmg.is_some());
        assert!(!needs_mig_dmg);

        let renamed_dmg = migrate_legacy(root_dmg, false, &loaded_dmg, true).unwrap();
        assert!(!renamed_dmg);
        assert!(
            root_dmg.join(LEGACY_FILE).is_file(),
            "damaged legacy file must not be renamed"
        );
        assert!(!root_dmg.join(MIGRATED_FILE).exists());
        assert!(root_dmg.join(COMMENTS_DIR).join("ok-1.json").is_file());
    }

    #[test]
    fn load_merges_legacy_only_for_unseen_ids_and_formats_open_markdown() {
        let tmp = crate::testing::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join(".lemmata")).unwrap();

        // Newer version of t-1 in per-thread dir; t-2 only in legacy file.
        let mut t1_new = thread("t-1", "b.tex", 8, "Updated body", 20.0);
        t1_new.author = Some("Alice".into());
        t1_new.quote = "theorem text".into();
        t1_new.replies.push(Reply {
            body: "Done".into(),
            created: 30.0,
            author: Some("Bob".into()),
        });
        save_thread(root, false, &t1_new).unwrap();

        let t1_old = thread("t-1", "b.tex", 8, "Stale legacy body", 10.0);
        let mut t2 = thread("t-2", "a.tex", 2, "Fix typo", 15.0);
        t2.quote = "teh".into();
        let mut t3_resolved = thread("t-3", "a.tex", 5, "Already fixed", 16.0);
        t3_resolved.resolved = true;
        std::fs::write(
            root.join(LEGACY_FILE),
            serialize(&[t1_old, t2.clone(), t3_resolved.clone()]),
        )
        .unwrap();

        let (loaded, broken, needs_migration) = load_project_threads(root, false);
        assert!(broken.is_none());
        assert!(needs_migration);
        assert_eq!(loaded.len(), 3);
        assert_eq!(
            loaded.iter().find(|t| t.id == "t-1").unwrap().body,
            "Updated body"
        );

        let md = format_open_markdown(&loaded);
        assert!(md.contains("## a.tex\n\n- **Line 2**\n  > teh\n  Fix typo\n"));
        assert!(
            md.contains("## b.tex\n\n- **Line 8** (Alice)\n  > theorem text\n  Updated body\n  - **Bob:** Done\n")
        );
        assert!(!md.contains("Already fixed"));
        assert_eq!(format_open_markdown(&[t3_resolved]), "");
    }

    #[test]
    fn in_place_mutation_helpers_preserve_multiple_actions_in_one_frame() {
        let mut threads = vec![
            thread("t1", "main.tex", 1, "first", 1.0),
            thread("t2", "main.tex", 2, "second", 2.0),
        ];
        assert!(append_reply(
            &mut threads,
            "t1",
            "ack".into(),
            3.0,
            Some("Ada".into())
        ));
        assert!(set_resolved(&mut threads, "t1", true));
        assert!(remove_thread(&mut threads, "t2"));
        assert_eq!(threads.len(), 1);
        assert!(threads[0].resolved);
        assert_eq!(threads[0].replies.len(), 1);
        assert_eq!(threads[0].replies[0].author.as_deref(), Some("Ada"));
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_symlinks_are_rejected_for_comment_read_and_write() {
        let tmp = crate::testing::tempdir().unwrap();
        let root = tmp.path().join("proj");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root.join(".lemmata")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join(COMMENTS_DIR)).unwrap();

        let t = thread("t1", "main.tex", 1, "hi", 1.0);
        assert!(save_thread(&root, false, &t).is_err());
        assert!(delete_thread_file(&root, false, "t1").is_err());
        let (loaded, broken, _) = load_project_threads(&root, false);
        assert!(loaded.is_empty());
        assert!(broken.is_some());
    }

    #[test]
    fn review_panel_menu_emits_copy_markdown_and_share_in_git_actions() {
        use egui_kittest::kittest::Queryable;
        let mut h = crate::testing::cpu_harness_state(
            [320.0, 560.0],
            crate::theme::LIGHT,
            |ui, state: &mut (Review, Vec<String>)| {
                let mut t = thread("t1", "main.tex", 5, "Check equation", 10.0);
                t.author = Some("Alice".into());
                let actions = state
                    .0
                    .show(ui, &crate::theme::LIGHT, &[t], None, None, None);
                for a in actions {
                    match a {
                        Action::CopyOpenMarkdown => state.1.push("copy".into()),
                        Action::ShareInGit => state.1.push("share".into()),
                        _ => {}
                    }
                }
            },
            (Review::default(), Vec::new()),
        );
        h.run_steps(2);
        h.get_by_label("Comment actions").click();
        h.run_steps(2);
        h.get_by_label("Copy open comments as Markdown").click();
        h.run_steps(2);
        assert_eq!(h.state().1, vec!["copy"]);

        h.get_by_label("Comment actions").click();
        h.run_steps(2);
        h.get_by_label("Share comments in Git").click();
        h.run_steps(2);
        assert_eq!(h.state().1, vec!["copy", "share"]);
    }

    #[test]
    fn bug206_resolve_and_delete_clear_draft_reply_entries() {
        use egui_kittest::kittest::Queryable;

        struct ReviewState {
            review: Review,
            threads: Vec<Thread>,
            active: Option<String>,
            events: Vec<String>,
        }

        let mut review = Review::default();
        review.replies.insert("t1".into(), "draft for t1".into());
        review.replies.insert("t2".into(), "draft for t2".into());
        let threads = vec![
            thread("t1", "main.tex", 1, "First", 1.0),
            thread("t2", "main.tex", 2, "Second", 2.0),
        ];

        let mut h = crate::testing::cpu_harness_state(
            [320.0, 560.0],
            crate::theme::LIGHT,
            |ui, st: &mut ReviewState| {
                let actions = st.review.show(
                    ui,
                    &crate::theme::LIGHT,
                    &st.threads,
                    st.active.as_deref(),
                    None,
                    None,
                );
                for a in actions {
                    match a {
                        Action::Resolve(id, resolved) => {
                            set_resolved(&mut st.threads, &id, resolved);
                            st.events.push(format!("resolve:{id}:{resolved}"));
                        }
                        Action::Delete(id) => {
                            remove_thread(&mut st.threads, &id);
                            st.events.push(format!("delete:{id}"));
                        }
                        _ => {}
                    }
                }
            },
            ReviewState {
                review,
                threads,
                active: Some("t1".into()),
                events: Vec::new(),
            },
        );
        h.run_steps(2);
        assert!(h.state().review.replies.contains_key("t1"));
        assert!(h.state().review.replies.contains_key("t2"));

        // Resolving t1 removes its reply draft while preserving t2's draft.
        h.get_all_by_label("Resolve").next().unwrap().click();
        h.run_steps(2);
        assert_eq!(h.state().events, vec!["resolve:t1:true"]);
        assert!(!h.state().review.replies.contains_key("t1"));
        assert!(h.state().review.replies.contains_key("t2"));

        // Deleting t2 removes its reply draft too.
        h.get_by_label("More actions for this comment").click();
        h.run_steps(2);
        h.get_by_label("Delete…").click();
        h.run_steps(2);
        h.get_by_label("Delete for good").click();
        h.run_steps(2);
        assert_eq!(h.state().events, vec!["resolve:t1:true", "delete:t2"]);
        assert!(!h.state().review.replies.contains_key("t2"));
        assert!(h.state().review.replies.is_empty());
    }

    fn by(id: &str, author: Option<&str>, replies: &[(&str, f64, Option<&str>)]) -> Thread {
        let mut t = thread(id, "main.tex", 1, "Remark", 1.0);
        t.author = author.map(str::to_owned);
        t.replies = replies
            .iter()
            .map(|(body, created, author)| Reply {
                body: (*body).into(),
                created: *created,
                author: author.map(str::to_owned),
            })
            .collect();
        t
    }

    #[test]
    fn a_thread_waits_for_a_reply_when_the_last_word_is_somebody_elses() {
        let me = Some("Ada");
        // Grace's remark, no answer yet.
        assert!(awaiting_reply(&by("a", Some("Grace"), &[]), me));
        // Answered by me: the ball is in Grace's court.
        let answered = by("b", Some("Grace"), &[("ok", 5.0, Some("Ada"))]);
        assert!(!awaiting_reply(&answered, me));
        // Grace answers back: it waits for me again, whatever the order the replies are stored in.
        let back = by(
            "c",
            Some("Grace"),
            &[("again", 9.0, Some("Grace")), ("ok", 5.0, Some("Ada"))],
        );
        assert!(awaiting_reply(&back, me));
        // My own remark waits for nobody; names compare without regard to case and spaces.
        assert!(!awaiting_reply(&by("d", Some("Ada"), &[]), me));
        assert!(!awaiting_reply(&by("e", Some(" ada "), &[]), me));
    }

    #[test]
    fn nothing_waits_when_it_cannot_be_told_whose_turn_it_is() {
        let t = by("a", Some("Grace"), &[]);
        assert!(!awaiting_reply(&t, None), "no Git user name");
        assert!(!awaiting_reply(&t, Some("  ")), "an empty name");
        // An old thread without an author is nobody's to answer.
        assert!(!awaiting_reply(&by("b", None, &[]), Some("Ada")));
        // A resolved one never waits.
        let mut done = by("c", Some("Grace"), &[]);
        done.resolved = true;
        assert!(!awaiting_reply(&done, Some("Ada")));
    }

    #[test]
    fn the_filters_sort_threads_into_open_waiting_and_resolved() {
        let me = Some("Ada");
        let waiting = by("w", Some("Grace"), &[]);
        let mine = by("m", Some("Ada"), &[]);
        let mut closed = by("c", Some("Grace"), &[]);
        closed.resolved = true;
        let all = [&waiting, &mine, &closed];
        let ids = |f: Filter| -> Vec<&str> {
            all.iter()
                .filter(|t| f.keeps(t, me))
                .map(|t| t.id.as_str())
                .collect()
        };
        assert_eq!(ids(Filter::Open), ["w", "m"]);
        assert_eq!(ids(Filter::NeedsReply), ["w"]);
        assert_eq!(ids(Filter::Resolved), ["c"]);
    }

    #[test]
    fn replying_and_resolving_is_one_step_and_refuses_an_empty_answer() {
        let mut threads = vec![by("a", Some("Grace"), &[]), by("b", Some("Grace"), &[])];
        assert!(reply_and_resolve(
            &mut threads,
            "a",
            "  Fixed  ".into(),
            50.0,
            Some("Ada".into())
        ));
        assert!(threads[0].resolved);
        assert_eq!(threads[0].replies.len(), 1);
        assert_eq!(threads[0].replies[0].body, "Fixed");
        assert_eq!(threads[0].replies[0].author.as_deref(), Some("Ada"));
        assert_eq!(threads[0].replies[0].created, 50.0);
        // The other thread is not touched.
        assert!(!threads[1].resolved && threads[1].replies.is_empty());
        // Nothing to say, or no such thread: no change at all.
        assert!(!reply_and_resolve(
            &mut threads,
            "b",
            "   ".into(),
            1.0,
            None
        ));
        assert!(!reply_and_resolve(
            &mut threads,
            "zzz",
            "Hi".into(),
            1.0,
            None
        ));
        assert!(!threads[1].resolved && threads[1].replies.is_empty());
    }

    struct PanelState {
        review: Review,
        threads: Vec<Thread>,
        events: Vec<String>,
    }

    fn panel(threads: Vec<Thread>, review: Review) -> egui_kittest::Harness<'static, PanelState> {
        crate::testing::cpu_harness_state(
            [320.0, 560.0],
            crate::theme::LIGHT,
            |ui, st: &mut PanelState| {
                let actions = st.review.show(
                    ui,
                    &crate::theme::LIGHT,
                    &st.threads,
                    Some("w"),
                    None,
                    Some("Ada"),
                );
                for a in actions {
                    match a {
                        Action::ReplyResolve(id, body) => {
                            reply_and_resolve(&mut st.threads, &id, body.clone(), 9.0, None);
                            st.events.push(format!("reply+resolve:{id}:{body}"));
                        }
                        Action::Resolve(id, r) => {
                            set_resolved(&mut st.threads, &id, r);
                            st.events.push(format!("resolve:{id}:{r}"));
                        }
                        _ => {}
                    }
                }
            },
            PanelState {
                review,
                threads,
                events: Vec::new(),
            },
        )
    }

    #[test]
    fn the_panel_counts_flags_and_filters_the_threads_waiting_for_a_reply() {
        use egui_kittest::kittest::Queryable;
        let mut h = panel(
            vec![by("w", Some("Grace"), &[]), by("m", Some("Ada"), &[])],
            Review::default(),
        );
        h.run_steps(3);
        // Both are open; one waits for Ada, and says so.
        assert!(h.query_by_label("Open 2").is_some());
        assert!(h.query_by_label("Needs reply 1").is_some());
        assert_eq!(h.query_all_by_label("Needs reply").count(), 1);

        // The "Needs reply" list shows only the waiting thread.
        h.get_by_label("Needs reply 1").click();
        h.run_steps(3);
        assert_eq!(h.query_all_by_label("Needs reply").count(), 1);
        assert!(h.state().review.filter == Filter::NeedsReply);

        // Once resolved, the thread leaves it: the empty list says so.
        h.state_mut().threads[0].resolved = true;
        h.run_steps(3);
        assert!(
            h.query_by_label("Nothing is waiting for your reply.")
                .is_some()
        );
    }

    #[test]
    fn a_typed_answer_gets_a_reply_and_resolve_button_that_sends_both() {
        use egui_kittest::kittest::Queryable;
        let mut review = Review::default();
        // The active thread is "w"; Ada has typed an answer into its reply box.
        review.replies.insert("w".into(), "  Done  ".into());
        let mut h = panel(vec![by("w", Some("Grace"), &[])], review);
        h.run_steps(3);
        h.get_by_label("Reply & resolve").click();
        h.run_steps(3);
        assert_eq!(h.state().events, ["reply+resolve:w:Done"]);
        assert!(h.state().threads[0].resolved);
        assert!(
            h.state()
                .review
                .replies
                .get("w")
                .is_none_or(|s| s.is_empty()),
            "the typed answer is spent"
        );
    }

    #[test]
    fn without_an_answer_typed_there_is_only_plain_resolve() {
        use egui_kittest::kittest::Queryable;
        let mut h = panel(vec![by("w", Some("Grace"), &[])], Review::default());
        h.run_steps(3);
        assert!(h.query_by_label("Reply & resolve").is_none());
        h.get_by_label("Resolve").click();
        h.run_steps(3);
        assert_eq!(h.state().events, ["resolve:w:true"]);
    }
}
