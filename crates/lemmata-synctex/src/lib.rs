//! Forward search (source → PDF) and backward search (PDF → source).
//!
//! The `.synctex.gz` file next to the PDF is parsed in process and cached
//! until it changes. The `synctex` command that ships with TeX Live and
//! MiKTeX is only run when that file cannot be read or parsed.
//!
//! Coordinates are PDF points (1/72 in) measured from the top-left corner
//! of the page, which is what `synctex` reports.

mod index;

use index::Index;
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not run synctex: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("synctex failed: {0}")]
    Failed(String),
    /// pdfLaTeX writes the position data at the end of a build, so it is missing while one runs.
    #[error(
        "The PDF has no position data yet. It is written at the end of a build: wait for the build to finish, or compile again."
    )]
    NoData,
}

pub type Result<T> = std::result::Result<T, Error>;

/// A box in the PDF that corresponds to a source position.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PdfBox {
    pub page: u32,
    pub x: f64,
    pub y: f64,
    /// Left edge.
    pub h: f64,
    /// Baseline.
    pub v: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SourceLocation {
    pub file: PathBuf,
    pub line: u32,
    pub column: Option<u32>,
}

/// Optional hints for forward search (`BD-10`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForwardHint {
    /// Enclosing environment closing line (e.g. `\end{align}` / `\end{tabular}`) tried
    /// before falling back to the nearest SyncTeX line by distance.
    pub fallback_line: Option<u32>,
    /// Currently displayed 1-based PDF page (e.g. Beamer overlay preservation).
    pub preferred_page: Option<u32>,
}

/// Where in the PDF a source line ended up.
pub fn forward(
    synctex: &Path,
    pdf: &Path,
    project_root: &Path,
    tex_file: &Path,
    line: u32,
    column: u32,
) -> Result<Vec<PdfBox>> {
    forward_with_hint(
        synctex,
        pdf,
        project_root,
        tex_file,
        line,
        column,
        ForwardHint::default(),
    )
}

/// Where in the PDF a source line ended up, using optional fallback line and preferred page hints.
pub fn forward_with_hint(
    synctex: &Path,
    pdf: &Path,
    project_root: &Path,
    tex_file: &Path,
    line: u32,
    column: u32,
    hint: ForwardHint,
) -> Result<Vec<PdfBox>> {
    match load(pdf, project_root) {
        LoadResult::Loaded(idx) => {
            return Ok(if hint == ForwardHint::default() {
                idx.forward(tex_file, line)
            } else {
                idx.forward_with_hint(tex_file, line, hint.fallback_line, hint.preferred_page)
            });
        }
        LoadResult::Rejected => {
            return Err(Error::Failed(
                "synctex file was rejected because it is oversized or not a regular file".into(),
            ));
        }
        LoadResult::MissingOrUnsupported => {}
    }
    if !has_data(pdf) {
        return Err(Error::NoData);
    }
    let input = format!("{line}:{column}:{}", tex_file.display());
    let out = run(
        synctex,
        &["view", "-i", &input, "-o", &pdf.to_string_lossy()],
    )?;
    let mut boxes = parse_view(&out);
    if boxes.is_empty()
        && let Some(fb) = hint.fallback_line
        && fb != line
    {
        let fb_input = format!("{fb}:0:{}", tex_file.display());
        let fb_out = run(
            synctex,
            &["view", "-i", &fb_input, "-o", &pdf.to_string_lossy()],
        )?;
        boxes = parse_view(&fb_out);
    }
    Ok(index::select_preferred_page(boxes, hint.preferred_page))
}

/// Which source line produced the point clicked in the PDF.
pub fn backward(
    synctex: &Path,
    pdf: &Path,
    project_root: &Path,
    page: u32,
    x: f64,
    y: f64,
) -> Result<Option<SourceLocation>> {
    match load(pdf, project_root) {
        LoadResult::Loaded(idx) => return Ok(idx.backward(page, x, y)),
        LoadResult::Rejected => {
            return Err(Error::Failed(
                "synctex file was rejected because it is oversized or not a regular file".into(),
            ));
        }
        LoadResult::MissingOrUnsupported => {}
    }
    // Without the file the synctex tool can't help either; it would only print its usage.
    if !has_data(pdf) {
        return Err(Error::NoData);
    }
    let output = format!("{page}:{x:.2}:{y:.2}:{}", pdf.display());
    let out = run(synctex, &["edit", "-o", &output])?;
    Ok(parse_edit(&out))
}

/// Which source line produced the point clicked in the PDF, escaping `.sty`/`.cls`/generated
/// wrapper nodes in favor of project files (parent box walk or nearest project leaf within 24pt).
pub fn backward_preferring<F>(
    synctex: &Path,
    pdf: &Path,
    project_root: &Path,
    page: u32,
    x: f64,
    y: f64,
    is_project_file: F,
) -> Result<Option<SourceLocation>>
where
    F: Fn(&Path) -> bool,
{
    match load(pdf, project_root) {
        LoadResult::Loaded(idx) => return Ok(idx.backward_preferring(page, x, y, is_project_file)),
        LoadResult::Rejected => {
            return Err(Error::Failed(
                "synctex file was rejected because it is oversized or not a regular file".into(),
            ));
        }
        LoadResult::MissingOrUnsupported => {}
    }
    if !has_data(pdf) {
        return Err(Error::NoData);
    }
    let output = format!("{page}:{x:.2}:{y:.2}:{}", pdf.display());
    let out = run(synctex, &["edit", "-o", &output])?;
    Ok(parse_edit(&out))
}

/// Whether the synctex file next to `pdf` exists (compressed or not).
fn has_data(pdf: &Path) -> bool {
    pdf.with_extension("synctex.gz").is_file() || pdf.with_extension("synctex").is_file()
}

#[derive(Clone)]
enum LoadResult {
    Loaded(Arc<Index>),
    /// Oversized, gzip-bomb, or non-regular file: never fall back to spawning the `synctex` CLI.
    Rejected,
    /// Missing or unreadable/unsupported syntax: external `synctex` CLI fallback is allowed.
    MissingOrUnsupported,
}

#[derive(Clone, PartialEq, Eq)]
struct CacheKey {
    path: PathBuf,
    project_root: PathBuf,
    len: u64,
    mtime: SystemTime,
}

struct CacheEntry {
    key: CacheKey,
    result: LoadResult,
    /// Approximate resident bytes of `result`, for the cache budget.
    bytes: usize,
}

/// How many parsed files the cache keeps (the main PDF plus a diff/last-good tab).
const CACHE_ENTRIES: usize = 4;
/// Rough cap on the memory the cached indexes may keep resident.
const CACHE_BYTES: usize = 256 << 20;

struct CacheState {
    generation: u64,
    /// Most recently used first.
    entries: Vec<CacheEntry>,
}

impl CacheState {
    const fn new() -> Self {
        Self {
            generation: 0,
            entries: Vec::new(),
        }
    }

    /// Drops the least recently used entries beyond the count and byte budgets.
    fn trim(&mut self) {
        self.entries.truncate(CACHE_ENTRIES);
        // The most recently used entry is always kept, even when it alone exceeds the budget:
        // evicting it would re-parse the file that was just used on the next lookup (PDF2-5).
        let mut total = 0usize;
        let mut keep = self.entries.len();
        for (i, e) in self.entries.iter().enumerate() {
            total = total.saturating_add(e.bytes);
            if i > 0 && total > CACHE_BYTES {
                keep = i;
                break;
            }
        }
        self.entries.truncate(keep);
    }
}

static CACHE: Mutex<CacheState> = Mutex::new(CacheState::new());

/// Evicts any cached SyncTeX index for `pdf` and bumps the cache generation so an in-flight
/// parse of an older build cannot overwrite newer state.
pub fn forget(pdf: &Path) {
    forget_in(&CACHE, pdf);
}

/// Evicts whatever SyncTeX index is currently cached (e.g. on project switch/close) and bumps
/// the cache generation.
pub fn forget_all() {
    forget_all_in(&CACHE);
}

fn forget_in(cache: &Mutex<CacheState>, pdf: &Path) {
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    guard.generation = guard.generation.wrapping_add(1);
    let candidates = [
        pdf.to_path_buf(),
        pdf.with_extension("synctex.gz"),
        pdf.with_extension("synctex"),
    ];
    guard.entries.retain(|e| {
        let entry_norm = normalize(&e.key.path.to_string_lossy());
        !candidates
            .iter()
            .any(|c| e.key.path == *c || entry_norm == normalize(&c.to_string_lossy()))
    });
}

fn forget_all_in(cache: &Mutex<CacheState>) {
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    guard.generation = guard.generation.wrapping_add(1);
    guard.entries.clear();
}

/// The parsed synctex file of `pdf`, re-read when its path, project root, file length, or mtime
/// changes, or after `forget`.
fn load(pdf: &Path, project_root: &Path) -> LoadResult {
    load_in(&CACHE, pdf, project_root)
}

fn load_in(cache: &Mutex<CacheState>, pdf: &Path, project_root: &Path) -> LoadResult {
    load_in_with(cache, pdf, project_root, parse_file)
}

fn load_in_with(
    cache: &Mutex<CacheState>,
    pdf: &Path,
    project_root: &Path,
    parse: impl Fn(&Path, &Path) -> LoadResult,
) -> LoadResult {
    for path in [
        pdf.with_extension("synctex.gz"),
        pdf.with_extension("synctex"),
    ] {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            return LoadResult::Rejected;
        }
        let len = meta.len();
        let Ok(mtime) = meta.modified() else {
            return LoadResult::MissingOrUnsupported;
        };
        let key = CacheKey {
            path: path.clone(),
            project_root: project_root.to_path_buf(),
            len,
            mtime,
        };
        let start_gen = {
            let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(i) = guard.entries.iter().position(|e| e.key == key) {
                let entry = guard.entries.remove(i);
                let result = entry.result.clone();
                guard.entries.insert(0, entry);
                // A corrupt/unsupported file must not shadow the next candidate.
                if matches!(result, LoadResult::MissingOrUnsupported) {
                    continue;
                }
                return result;
            }
            guard.generation
        };
        // Parsed without the lock: `forget` and other lookups don't wait for a big file.
        let res = parse(&path, project_root);
        {
            let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.generation == start_gen {
                guard.generation = guard.generation.wrapping_add(1);
                let bytes = match &res {
                    LoadResult::Loaded(idx) => idx.approx_bytes(),
                    _ => 0,
                };
                guard.entries.retain(|e| e.key != key);
                guard.entries.insert(
                    0,
                    CacheEntry {
                        key,
                        result: res.clone(),
                        bytes,
                    },
                );
                guard.trim();
            }
        }
        if matches!(res, LoadResult::MissingOrUnsupported) {
            continue;
        }
        return res;
    }
    LoadResult::MissingOrUnsupported
}

fn parse_file(path: &Path, project_root: &Path) -> LoadResult {
    // A thesis's synctex is tens of megabytes; past this it is rejected to guard against gzip
    // bombs and runaway allocations, without falling back to the external `synctex` CLI.
    const LIMIT: u64 = 512 << 20;
    parse_file_with_limit(path, project_root, LIMIT)
}

fn parse_file_with_limit(path: &Path, project_root: &Path, limit: u64) -> LoadResult {
    use std::io::{BufRead, BufReader, Read};
    let Ok(pre) = std::fs::metadata(path) else {
        return LoadResult::MissingOrUnsupported;
    };
    if !pre.is_file() || pre.len() > limit {
        return LoadResult::Rejected;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return LoadResult::MissingOrUnsupported;
    };
    let Ok(post) = file.metadata() else {
        return LoadResult::MissingOrUnsupported;
    };
    if !post.is_file() || post.len() > limit {
        return LoadResult::Rejected;
    }
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(limit.saturating_add(1)));
    let Ok(head) = reader.fill_buf() else {
        return LoadResult::MissingOrUnsupported;
    };
    let is_gzip = head.starts_with(&[0x1f, 0x8b]);
    let Some(parent) = path.parent() else {
        return LoadResult::MissingOrUnsupported;
    };
    let parsed = if is_gzip {
        let gz = BufReader::with_capacity(
            64 * 1024,
            flate2::read::GzDecoder::new(reader).take(limit.saturating_add(1)),
        );
        Index::parse_reader(gz, project_root, parent, limit)
    } else {
        Index::parse_reader(reader, project_root, parent, limit)
    };
    match parsed {
        Ok(idx) => LoadResult::Loaded(Arc::new(idx)),
        Err(index::ParseError::Rejected) => LoadResult::Rejected,
        Err(index::ParseError::Unsupported) => LoadResult::MissingOrUnsupported,
    }
}

fn run(synctex: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new(synctex);
    lemmata_env::host(&mut cmd).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // The CLI is only a fallback; a hung binary or a wrapper stuck on a network
    // TeX install must not block the worker that asked for the sync point.
    let Some(out) = output_with_timeout(&mut cmd, CLI_TIMEOUT)? else {
        return Err(Error::Failed(
            "synctex did not answer in time and was stopped.".into(),
        ));
    };
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() && !stdout.contains("SyncTeX result begin") {
        return Err(Error::Failed(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(stdout)
}

/// How long the external `synctex` CLI may take before it is stopped.
const CLI_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs `cmd` with captured output, killing its process tree after `timeout`.
/// `None` means it was stopped; the caller decides how to report that.
fn output_with_timeout(cmd: &mut Command, timeout: Duration) -> std::io::Result<Option<Output>> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    lemmata_env::proc::isolate(cmd);
    let mut child = cmd.spawn()?;
    let mut guard = lemmata_env::proc::TreeGuard::attach(&child);
    let drain = |mut r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = r.read_to_end(&mut v);
            v
        })
    };
    let (so, se) = (
        drain(Box::new(child.stdout.take().unwrap())),
        drain(Box::new(child.stderr.take().unwrap())),
    );
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > timeout {
            guard.kill_child(&mut child, Duration::from_secs(2));
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    guard.disarm();
    Ok(Some(Output {
        status,
        stdout: so.join().unwrap_or_default(),
        stderr: se.join().unwrap_or_default(),
    }))
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.strip_prefix(key)?.strip_prefix(':')
}

fn parse_view(out: &str) -> Vec<PdfBox> {
    let mut boxes = Vec::new();
    let mut cur: Option<PdfBox> = None;
    for line in out.lines() {
        if let Some(v) = field(line, "Page") {
            if let Some(b) = cur.take() {
                boxes.push(b);
            }
            cur = Some(PdfBox {
                page: v.parse().unwrap_or(1),
                x: 0.0,
                y: 0.0,
                h: 0.0,
                v: 0.0,
                width: 0.0,
                height: 0.0,
            });
            continue;
        }
        let Some(b) = cur.as_mut() else { continue };
        let num = |s: &str| s.parse::<f64>().unwrap_or(0.0);
        if let Some(v) = field(line, "x") {
            b.x = num(v);
        } else if let Some(v) = field(line, "y") {
            b.y = num(v);
        } else if let Some(v) = field(line, "h") {
            b.h = num(v);
        } else if let Some(v) = field(line, "v") {
            b.v = num(v);
        } else if let Some(v) = field(line, "W") {
            b.width = num(v);
        } else if let Some(v) = field(line, "H") {
            b.height = num(v);
        }
    }
    boxes.extend(cur);
    boxes
}

fn parse_edit(out: &str) -> Option<SourceLocation> {
    let mut file = None;
    let mut line_no = None;
    let mut column = None;
    let has_markers = out.lines().any(|l| l.trim() == "SyncTeX result begin");
    let mut in_block = !has_markers;
    for raw_line in out.lines() {
        let line = raw_line.trim_end_matches('\r');
        if has_markers {
            let trimmed = line.trim();
            if trimmed == "SyncTeX result begin" {
                in_block = true;
                continue;
            }
            if trimmed == "SyncTeX result end" {
                if file.is_some() && line_no.is_some() {
                    break;
                }
                in_block = false;
                continue;
            }
            if !in_block {
                continue;
            }
        }
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        match key {
            "Input" if file.is_none() && !val.is_empty() => {
                file = Some(normalize(val));
            }
            "Line" if line_no.is_none() => {
                line_no = val.trim().parse().ok();
            }
            "Column" if column.is_none() => {
                column = Some(
                    val.trim()
                        .parse::<i64>()
                        .ok()
                        .filter(|c| *c >= 0)
                        .map(|c| c as u32),
                );
            }
            _ => {}
        }
    }
    Some(SourceLocation {
        file: file?,
        line: line_no?,
        column: column.flatten(),
    })
}

/// TeX records inputs like `/home/x/thesis/./chapters/a.tex` or mixed `/.\` / `\./` on Windows.
fn normalize(p: &str) -> PathBuf {
    let mut s = p.to_string();
    loop {
        let next = s
            .replace("/./", "/")
            .replace("\\.\\", "\\")
            .replace("/.\\", "/")
            .replace("\\./", "\\");
        if next == s {
            break;
        }
        s = next;
    }
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;
    use std::sync::MutexGuard;
    use std::time::{Duration, Instant};

    /// Serializes tests that touch the process-global `CACHE`: it is shared state with a
    /// `CACHE_ENTRIES`-sized LRU, so a parallel test inserting entries (or calling
    /// `forget`/`forget_all`) would evict the entry another test is asserting on.
    static CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Acquires [`CACHE_TEST_LOCK`]; a panicking test must not poison the tests after it.
    fn lock_cache() -> MutexGuard<'static, ()> {
        CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn bp(pt: f64) -> i64 {
        (pt * 65781.76).round() as i64
    }

    fn write_gz(path: &Path, text: &str) {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, text.as_bytes()).unwrap();
        std::fs::write(path, gz.finish().unwrap()).unwrap();
    }

    #[test]
    fn a_rejected_synctex_file_is_not_parsed_again_when_size_and_mtime_match() {
        let d = crate::test_support::tempdir().unwrap();
        let pdf = d.path().join("main.pdf");
        let file = d.path().join("main.synctex");
        let good = format!(
            "SyncTeX Version:1\nInput:1:{d}/./main.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n!1\n{{1\n[1,9:4736286,46220574:26673152,41484288,0\n(1,8:5000000,10000000:20000000,500000,100000\nx1,3:9000000,10000000\n)\n]\n}}1\nPostamble:\nCount:1\n",
            d = d.path().display()
        );
        // Same byte length as `good`, but invalid content.
        let bad = "X".repeat(good.len());
        std::fs::write(&file, &bad).unwrap();
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        let cache = Mutex::new(CacheState::new());
        assert!(matches!(
            load_in(&cache, &pdf, d.path()),
            LoadResult::MissingOrUnsupported
        ));
        // Overwrite with identical byte length and mtime: cached verdict stands until `forget`.
        std::fs::write(&file, &good).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert!(
            cache
                .lock()
                .unwrap()
                .entries
                .first()
                .is_some_and(|c| matches!(c.result, LoadResult::MissingOrUnsupported))
        );
        assert!(matches!(
            load_in(&cache, &pdf, d.path()),
            LoadResult::MissingOrUnsupported
        ));
        // BUG-057: `forget(pdf)` evicts immediately even when len & mtime did not change.
        forget_in(&cache, &pdf);
        assert!(matches!(
            load_in(&cache, &pdf, d.path()),
            LoadResult::Loaded(_)
        ));
    }

    #[test]
    fn a_corrupt_synctex_gz_falls_through_to_the_plain_file() {
        let d = crate::test_support::tempdir().unwrap();
        let pdf = d.path().join("main.pdf");
        let good = format!(
            "SyncTeX Version:1\nInput:1:{d}/main.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n{{1\n[1,1:0,10000000:20000000,500000,100000\n(1,1:0,10000000:20000000,500000,100000\nx1,10:1000000,10000000\n)\n]\n}}1\nPostamble:\nCount:1\n",
            d = d.path().display()
        );
        std::fs::write(pdf.with_extension("synctex"), &good).unwrap();
        // Not gzip, and not valid synctex text either: it must not shadow the good file.
        std::fs::write(pdf.with_extension("synctex.gz"), b"not a synctex file").unwrap();
        let cache = Mutex::new(CacheState::new());
        let idx = unwrap_loaded(load_in(&cache, &pdf, d.path()));
        assert_eq!(idx.backward(1, 15.0, 152.0).unwrap().line, 10);
    }

    #[test]
    fn the_cache_keeps_a_few_files_and_respects_its_budgets() {
        let d = crate::test_support::tempdir().unwrap();
        let good = format!(
            "SyncTeX Version:1\nInput:1:{d}/main.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n{{1\n[1,1:0,10000000:20000000,500000,100000\n(1,1:0,10000000:20000000,500000,100000\nx1,10:1000000,10000000\n)\n]\n}}1\nPostamble:\nCount:1\n",
            d = d.path().display()
        );
        let (a, b) = (d.path().join("a.pdf"), d.path().join("b.pdf"));
        for pdf in [&a, &b] {
            std::fs::write(pdf.with_extension("synctex"), &good).unwrap();
        }
        let cache = Mutex::new(CacheState::new());
        let calls = std::cell::Cell::new(0);
        let parse = |p: &Path, root: &Path| {
            calls.set(calls.get() + 1);
            parse_file(p, root)
        };
        // Alternating between two PDFs must not re-parse on every call.
        for pdf in [&a, &b, &a, &b] {
            let _ = load_in_with(&cache, pdf, d.path(), parse);
        }
        assert_eq!(calls.get(), 2, "each file is parsed once");
        assert!(!cache.lock().unwrap().entries.is_empty());

        // Count and byte budgets drop the least recently used entries.
        let entry = |bytes: usize| CacheEntry {
            key: CacheKey {
                path: PathBuf::from("x"),
                project_root: PathBuf::new(),
                len: 0,
                mtime: SystemTime::UNIX_EPOCH,
            },
            result: LoadResult::MissingOrUnsupported,
            bytes,
        };
        let mut state = CacheState::new();
        for _ in 0..CACHE_ENTRIES + 2 {
            state.entries.insert(0, entry(0));
        }
        state.trim();
        assert_eq!(state.entries.len(), CACHE_ENTRIES);
        let mut state = CacheState::new();
        state.entries.insert(0, entry(CACHE_BYTES));
        state.entries.insert(0, entry(1));
        state.trim();
        assert_eq!(state.entries.len(), 1, "the byte budget evicts the oldest");

        // PDF2-5: the most recently used entry is kept even when it alone exceeds the budget;
        // evicting it would re-parse the file just used on the next lookup.
        let mut state = CacheState::new();
        state.entries.insert(0, entry(CACHE_BYTES + 1));
        state.trim();
        assert_eq!(
            state.entries.len(),
            1,
            "an oversized MRU entry must not evict itself"
        );
        state.entries.insert(0, entry(CACHE_BYTES + 2));
        state.trim();
        assert_eq!(state.entries.len(), 1);
        assert_eq!(state.entries[0].bytes, CACHE_BYTES + 2);
    }

    #[test]
    fn cache_invalidates_on_same_mtime_different_size_and_blocks_stale_race() {
        // BUG-057: same-second rebuild with different file length must invalidate the cache,
        // and a concurrent `forget` or newer commit during parsing must prevent stale overwrite.
        let d = crate::test_support::tempdir().unwrap();
        let pdf = d.path().join("main.pdf");
        let file = d.path().join("main.synctex");
        let v1 = format!(
            "SyncTeX Version:1\nInput:1:{d}/main.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n{{1\n[1,1:0,10000000:20000000,500000,100000\n(1,1:0,10000000:20000000,500000,100000\nx1,10:1000000,10000000\n)\n]\n}}1\n",
            d = d.path().display()
        );
        let v2 = format!(
            "SyncTeX Version:1\nInput:1:{d}/main.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n{{1\n[1,1:0,10000000:20000000,500000,100000\n(1,1:0,10000000:20000000,500000,100000\nx1,25:1000000,10000000\n)\n]\n}}1\nPostamble:\nCount:1\n",
            d = d.path().display()
        );
        assert_ne!(v1.len(), v2.len());
        std::fs::write(&file, &v1).unwrap();
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();

        let cache = Mutex::new(CacheState::new());
        let idx1 = unwrap_loaded(load_in(&cache, &pdf, d.path()));
        assert_eq!(idx1.backward(1, 15.0, 152.0).unwrap().line, 10);

        // Rewrite with a different length but identical mtime.
        std::fs::write(&file, &v2).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let idx2 = unwrap_loaded(load_in(&cache, &pdf, d.path()));
        assert_eq!(idx2.backward(1, 15.0, 152.0).unwrap().line, 25);

        // `forget` for a different PDF does not drop `main.pdf`'s cached entry.
        forget_in(&cache, &d.path().join("other.pdf"));
        assert!(!cache.lock().unwrap().entries.is_empty());

        // Generation race: Thread A starts parsing while `forget` runs concurrently.
        // Thread A's parse result must NOT be written back into the cache.
        forget_all_in(&cache);
        let res = load_in_with(&cache, &pdf, d.path(), |p, root| {
            // Simulate `forget(&pdf)` arriving while this parse is in flight.
            forget_in(&cache, &pdf);
            parse_file(p, root)
        });
        assert!(matches!(res, LoadResult::Loaded(_)));
        assert!(
            cache.lock().unwrap().entries.is_empty(),
            "stale parse committed into cache despite concurrent forget()"
        );

        // Generation race: Thread A starts parsing, Thread B finishes a newer parse first.
        let newer = unwrap_loaded(load_in_with(&cache, &pdf, d.path(), |p, root| {
            // Simulate Thread B completing and caching v2 while Thread A is still parsing v1.
            let _ = load_in(&cache, &pdf, root);
            // Thread A finishes with stale v1.
            let stale = Index::parse_reader(
                BufReader::new(v1.as_bytes()),
                root,
                p.parent().unwrap(),
                1 << 20,
            )
            .unwrap();
            LoadResult::Loaded(Arc::new(stale))
        }));
        assert_eq!(newer.backward(1, 15.0, 152.0).unwrap().line, 10);
        // Cache must still hold Thread B's v2 (line 25), NOT Thread A's stale v1 (line 10).
        let cached = unwrap_loaded(load_in(&cache, &pdf, d.path()));
        assert_eq!(cached.backward(1, 15.0, 152.0).unwrap().line, 25);
    }

    #[test]
    fn a_pdf_without_position_data_says_so() {
        let _cache = lock_cache();
        let d = crate::test_support::tempdir().unwrap();
        let pdf = d.path().join("main.pdf");
        std::fs::write(&pdf, "%PDF").unwrap();
        let e = backward(Path::new("synctex"), &pdf, d.path(), 1, 10.0, 10.0).unwrap_err();
        assert!(matches!(e, Error::NoData), "{e}");
        assert!(
            forward(
                Path::new("synctex"),
                &pdf,
                d.path(),
                Path::new("main.tex"),
                1,
                0
            )
            .is_err()
        );
    }

    #[test]
    fn parses_view_output() {
        let out = "This is SyncTeX command line utility, version 1.5\nSyncTeX result begin\nOutput:/p/main.pdf\nPage:2\nx:133.7\ny:250.1\nh:72.0\nv:252.0\nW:451.2\nH:9.5\nbefore:\noffset:0\nmiddle:\nafter:\nSyncTeX result end\n";
        let b = parse_view(out);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].page, 2);
        assert_eq!(b[0].v, 252.0);
        assert_eq!(b[0].width, 451.2);
    }

    #[test]
    fn parses_edit_output() {
        let out = "SyncTeX result begin\nOutput:/p/main.pdf\nInput:/p/./chapters/method.tex\nLine:16\nColumn:-1\nOffset:0\nContext:\nSyncTeX result end\n";
        let loc = parse_edit(out).unwrap();
        assert_eq!(loc.file, PathBuf::from("/p/chapters/method.tex"));
        assert_eq!(loc.line, 16);
        assert_eq!(loc.column, None);
    }

    #[test]
    fn parse_edit_handles_subsequent_malformed_line_colons_spaces_and_windows_drives() {
        // BUG-059: a subsequent malformed `Line:-1` must not abort an already parsed `Line:16`.
        let multi = "SyncTeX result begin\nOutput:/p/main.pdf\nInput:/p/./chapters/method.tex\nLine:16\nColumn:4\nInput:/p/other.tex\nLine:-1\nColumn:-1\nSyncTeX result end\n";
        let loc = parse_edit(multi).unwrap();
        assert_eq!(loc.file, PathBuf::from("/p/chapters/method.tex"));
        assert_eq!(loc.line, 16);
        assert_eq!(loc.column, Some(4));

        // Leading malformed Line:-1 followed by valid Line:42 recovers cleanly.
        let leading_bad = "SyncTeX result begin\nInput:/p/a.tex\nLine:-1\nLine:42\nColumn:-1\nSyncTeX result end\n";
        let loc = parse_edit(leading_bad).unwrap();
        assert_eq!(loc.line, 42);
        assert_eq!(loc.column, None);

        // Paths with colons, spaces, and Windows drive letters preserve everything after `Input:`.
        let win = "This is SyncTeX\nSyncTeX result begin\nOutput:C:\\Users\\My Name\\main.pdf\nInput:C:\\Users\\My Name\\My:Paper\\.\\chapters\\sec 1.tex\nLine:27\nColumn:8\nSyncTeX result end\n";
        let loc = parse_edit(win).unwrap();
        assert_eq!(
            loc.file,
            PathBuf::from(r"C:\Users\My Name\My:Paper\chapters\sec 1.tex")
        );
        assert_eq!(loc.line, 27);
        assert_eq!(loc.column, Some(8));

        let unix_colon = "SyncTeX result begin\nInput:/home/alice/my thesis/ch 1: intro/./sec 2.tex\nLine:9\nColumn:-1\nSyncTeX result end\n";
        let loc = parse_edit(unix_colon).unwrap();
        assert_eq!(
            loc.file,
            PathBuf::from("/home/alice/my thesis/ch 1: intro/sec 2.tex")
        );
        assert_eq!(loc.line, 9);
        assert_eq!(loc.column, None);
    }

    #[test]
    fn edit_without_result_is_none() {
        assert_eq!(
            parse_edit("SyncTeX result begin\nSyncTeX result end\n"),
            None
        );
    }

    #[test]
    fn relative_inputs_resolve_against_project_root_and_skip_generated_extensions() {
        // BD-12: when `.synctex.gz` sits in `.lemmata/build`, relative source inputs resolve
        // against `project_root`, generated files resolve directly to `synctex_dir` without
        // probing `project_root`, and build-only `.tex` files fall back to `synctex_dir`.
        let dir = crate::test_support::tempdir().unwrap();
        let root = dir.path();
        let build = root.join(".lemmata").join("build");
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::fs::create_dir_all(&build).unwrap();

        let main_tex = root.join("main.tex");
        let ch_tex = root.join("chapters/intro.tex");
        std::fs::write(&main_tex, "\\documentclass{article}\n").unwrap();
        std::fs::write(&ch_tex, "\\section{Intro}\n").unwrap();
        // Plant stale generated files in `project_root` too; they MUST still resolve to `build`.
        for ext in [
            "aux", "toc", "bbl", "out", "nav", "snm", "vrb", "lof", "lot", "bcf", "idx", "ind",
            "glo", "gls", "acn", "acr",
        ] {
            std::fs::write(root.join(format!("main.{ext}")), "stale").unwrap();
        }
        // A generated `.tex` only present in `.lemmata/build` falls back to `synctex_dir`.
        let build_only_tex = build.join("generated.tex");
        std::fs::write(&build_only_tex, "% generated").unwrap();

        let text = format!(
            "SyncTeX Version:1\n\
             Input:1:./main.tex\n\
             Input:2:chapters/intro.tex\n\
             Input:3:main.aux\n\
             Input:4:main.toc\n\
             Input:5:main.bbl\n\
             Input:6:main.acr\n\
             Input:7:generated.tex\n\
             Input:8:../../outside.tex\n\
             Output:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\n\
             Content:\n\
             {{1\n\
             [1,1:{h0},{v0}:{w},{ht},0\n\
             (1,10:{h0},{v1}:{w},{lht},0\nx1,10:{h1},{v1}\n)\n\
             (2,20:{h0},{v2}:{w},{lht},0\nx2,20:{h1},{v2}\n)\n\
             (3,30:{h0},{v3}:{w},{lht},0\nx3,30:{h1},{v3}\n)\n\
             (4,31:{h0},{v4}:{w},{lht},0\nx4,31:{h1},{v4}\n)\n\
             (5,32:{h0},{v5}:{w},{lht},0\nx5,32:{h1},{v5}\n)\n\
             (6,33:{h0},{v6}:{w},{lht},0\nx6,33:{h1},{v6}\n)\n\
             (7,40:{h0},{v7}:{w},{lht},0\nx7,40:{h1},{v7}\n)\n\
             (8,50:{h0},{v8}:{w},{lht},0\nx8,50:{h1},{v8}\n)\n\
             ]\n\
             }}1\n",
            h0 = bp(72.0),
            h1 = bp(100.0),
            w = bp(400.0),
            v0 = bp(700.0),
            ht = bp(650.0),
            lht = bp(10.0),
            v1 = bp(100.0),
            v2 = bp(130.0),
            v3 = bp(160.0),
            v4 = bp(190.0),
            v5 = bp(220.0),
            v6 = bp(250.0),
            v7 = bp(280.0),
            v8 = bp(310.0),
        );

        let pdf = build.join("main.pdf");
        std::fs::write(&pdf, "%PDF").unwrap();
        write_gz(&build.join("main.synctex.gz"), &text);

        let cache = Mutex::new(CacheState::new());
        let idx = unwrap_loaded(load_in(&cache, &pdf, root));

        // Forward and backward for project-root files succeed!
        assert_eq!(idx.forward(&main_tex, 10).len(), 1);
        assert_eq!(idx.forward(&ch_tex, 20).len(), 1);
        assert_eq!(idx.backward(1, 100.0, 96.0).unwrap().file, main_tex);
        assert_eq!(idx.backward(1, 100.0, 126.0).unwrap().file, ch_tex);

        // Generated extensions skip `project_root` and resolve directly to `build`.
        assert_eq!(
            idx.backward(1, 100.0, 156.0).unwrap().file,
            build.join("main.aux")
        );
        assert_eq!(
            idx.backward(1, 100.0, 186.0).unwrap().file,
            build.join("main.toc")
        );
        assert_eq!(
            idx.backward(1, 100.0, 216.0).unwrap().file,
            build.join("main.bbl")
        );
        assert_eq!(
            idx.backward(1, 100.0, 246.0).unwrap().file,
            build.join("main.acr")
        );

        // Non-generated `.tex` missing from `project_root` falls back to `build`.
        assert_eq!(idx.backward(1, 100.0, 276.0).unwrap().file, build_only_tex);
        // `..` escaping `project_root` is never probed in `project_root` (falls back to `build`).
        assert_eq!(
            idx.backward(1, 100.0, 306.0).unwrap().file,
            build.join("../../outside.tex")
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_input_symlink_escaping_project_root_is_not_resolved_to_root() {
        // BD-12 + may_read sandbox safety: a symlink inside `project_root` pointing outside
        // must not pass the `project_root` resolution check.
        let outside = crate::test_support::tempdir().unwrap();
        let secret = outside.path().join("secret.tex");
        std::fs::write(&secret, "secret").unwrap();

        let proj = crate::test_support::tempdir().unwrap();
        let root = proj.path();
        let build = root.join(".lemmata/build");
        std::fs::create_dir_all(&build).unwrap();
        std::os::unix::fs::symlink(&secret, root.join("leak.tex")).unwrap();

        let text = format!(
            "SyncTeX Version:1\nInput:1:leak.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n{{1\n[1,1:{h},{v}:{w},{ht},0\n(1,5:{h},{v}:{w},{ht},0\nx1,5:{h},{v}\n)\n]\n}}1\n",
            h = bp(72.0),
            v = bp(100.0),
            w = bp(200.0),
            ht = bp(12.0),
        );
        let idx =
            Index::parse_reader(BufReader::new(text.as_bytes()), root, &build, 1 << 20).unwrap();
        let hit = idx.backward(1, 100.0, 96.0).unwrap();
        assert_eq!(hit.file, build.join("leak.tex"));
    }

    #[test]
    fn tags_for_case_tolerant_matching_for_windows_and_macos() {
        let dir = crate::test_support::tempdir().unwrap();
        let text = format!(
            "SyncTeX Version:1\n\
             Input:1:C:/Users/Alice/Proj/./Chapters/Intro.tex\n\
             Input:2:{d}/Main.tex\n\
             Output:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\n\
             Content:\n{{1\n[1,1:0,1000000:1000000,100000,0\n(1,1:0,1000000:1000000,100000,0\nx1,1:100000,1000000\n)\n]\n}}1\n",
            d = dir.path().display()
        );
        let idx = Index::parse_reader(
            BufReader::new(text.as_bytes()),
            dir.path(),
            dir.path(),
            1 << 20,
        )
        .unwrap();

        // Case-insensitive (Windows/macOS): backslashes, `\\?\`, drive case, folder/file case.
        assert_eq!(
            idx.tags_for_with_case(
                Path::new(r"\\?\c:\users\alice\proj\chapters\intro.tex"),
                true
            ),
            vec![1]
        );
        assert_eq!(
            idx.tags_for_with_case(Path::new(r"C:\Users\Alice\Proj\CHAPTERS\INTRO.TEX"), true),
            vec![1]
        );
        assert_eq!(
            idx.tags_for_with_case(&dir.path().join("main.tex"), true),
            vec![2]
        );

        // Case-sensitive (Linux): different casing does not collide, exact casing matches.
        assert!(
            idx.tags_for_with_case(&dir.path().join("main.tex"), false)
                .is_empty()
        );
        assert_eq!(
            idx.tags_for_with_case(&dir.path().join("Main.tex"), false),
            vec![2]
        );
    }

    #[test]
    fn records_outside_sheets_do_not_corrupt_previous_sheet() {
        // BUG-058: stray node records before `{1`, between `}1` and `{2}`, or after `}2`
        // (such as SyncTeX XObject form nodes) must be ignored instead of overwriting `s.first`.
        let dir = crate::test_support::tempdir().unwrap();
        let main = dir.path().join("main.tex");
        let text = format!(
            "SyncTeX Version:1\n\
             Input:1:{m}\n\
             Output:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\n\
             Content:\n\
             [1,99:{h},{v1}:{w},{ht},0\n\
             (1,99:{h},{v1}:{w},{ht},0\n\
             x1,99:{h},{v1}\n\
             )\n\
             ]\n\
             {{1\n\
             [1,1:{h},{v2}:{w},{ht},0\n\
             (1,12:{h},{v1}:{w},{ht},0\n\
             x1,12:{h1},{v1}\n\
             )\n\
             ]\n\
             }}1\n\
             <1\n\
             [1,77:{h},{v1}:{w},{ht},0\n\
             (1,77:{h},{v1}:{w},{ht},0\n\
             x1,77:{h1},{v1}\n\
             )\n\
             ]\n\
             >\n\
             {{2\n\
             [1,2:{h},{v2}:{w},{ht},0\n\
             (1,24:{h},{v1}:{w},{ht},0\n\
             x1,24:{h1},{v1}\n\
             )\n\
             ]\n\
             }}2\n\
             x1,88:{h1},{v1}\n\
             Postamble:\nCount:2\n",
            m = main.display(),
            h = bp(72.0),
            h1 = bp(100.0),
            w = bp(200.0),
            v1 = bp(100.0),
            v2 = bp(120.0),
            ht = bp(12.0),
        );
        let idx = Index::parse_reader(
            BufReader::new(text.as_bytes()),
            dir.path(),
            dir.path(),
            1 << 20,
        )
        .unwrap();

        // Sheet 1 and Sheet 2 remain completely intact.
        assert_eq!(idx.backward(1, 100.0, 96.0).unwrap().line, 12);
        assert_eq!(idx.backward(2, 100.0, 96.0).unwrap().line, 24);
        // Out-of-sheet lines 99, 77, 88 were never indexed (so forward on 77 falls back to 24).
        let hits = idx.forward(&main, 12);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].page, 1);
        let hits2 = idx.forward(&main, 24);
        assert_eq!(hits2.len(), 1);
        assert_eq!(hits2[0].page, 2);
    }

    #[test]
    fn forward_with_hint_supports_multibox_fallback_line_and_beamer_preferred_page() {
        let _cache = lock_cache();
        // BD-10:
        // 1. Wrapped paragraph line returns ALL boxes on the page.
        // 2. Enclosing math/tabular `fallback_line` (\end{align}) beats closer unrelated lines.
        // 3. Beamer overlays preserve `preferred_page` when present and return all pages otherwise.
        let dir = crate::test_support::tempdir().unwrap();
        let slides = dir.path().join("slides.tex");
        let text = format!(
            "SyncTeX Version:1\n\
             Input:1:{s}\n\
             Output:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\n\
             Content:\n\
             {{1\n\
             [1,1:{h0},{vbot}:{w},{ht_page},0\n\
             (1,5:{h0},{y1}:{w},{lht},0\nx1,5:{h1},{y1}\n)\n\
             (1,5:{h0},{y2}:{w},{lht},0\nx1,5:{h1},{y2}\n)\n\
             (1,10:{h0},{y3}:{w},{lht},0\nx1,10:{h1},{y3}\n)\n\
             (1,17:{h0},{y4}:{w},{lht},0\n$1,17:{h1},{y4}\n)\n\
             ]\n\
             }}1\n\
             {{3\n\
             [1,30:{h0},{vbot}:{w},{ht_page},0\n\
             (1,30:{h0},{y1}:{w},{lht},0\nx1,30:{h1},{y1}\n)\n\
             ]\n\
             }}3\n\
             {{4\n\
             [1,30:{h0},{vbot}:{w},{ht_page},0\n\
             (1,30:{h0},{y1}:{w},{lht},0\nx1,30:{h1},{y1}\n)\n\
             (1,30:{h0},{y2}:{w},{lht},0\nx1,30:{h1},{y2}\n)\n\
             ]\n\
             }}4\n\
             {{5\n\
             [1,30:{h0},{vbot}:{w},{ht_page},0\n\
             (1,30:{h0},{y1}:{w},{lht},0\nx1,30:{h1},{y1}\n)\n\
             ]\n\
             }}5\n",
            s = slides.display(),
            h0 = bp(72.0),
            h1 = bp(90.0),
            w = bp(300.0),
            vbot = bp(600.0),
            ht_page = bp(550.0),
            lht = bp(10.0),
            y1 = bp(100.0),
            y2 = bp(114.0),
            y3 = bp(140.0),
            y4 = bp(180.0),
        );
        let pdf = dir.path().join("slides.pdf");
        std::fs::write(&pdf, "%PDF").unwrap();
        write_gz(&dir.path().join("slides.synctex.gz"), &text);

        let idx = unwrap_loaded(load(&pdf, dir.path()));

        // Multi-box: wrapped line 5 returns both boxes on page 1 in document order.
        let wrapped = idx.forward_with_hint(&slides, 5, None, None);
        assert_eq!(wrapped.len(), 2);
        assert!(wrapped.iter().all(|b| b.page == 1));
        assert!(wrapped[0].v < wrapped[1].v);

        // Math fallback: cursor is on line 12 inside `\begin{align}..\end{align}` (lines 11..17).
        // Without fallback_line, nearest line is line 10 (distance 2 vs 5).
        let without_fb = idx.forward_with_hint(&slides, 12, None, None);
        assert_eq!(without_fb.len(), 1);
        assert!((without_fb[0].v - 140.0).abs() < 0.5);
        // With fallback_line = Some(17), jumps to `\end{align}` at y = 180pt!
        let with_fb = idx.forward_with_hint(&slides, 12, Some(17), None);
        assert_eq!(with_fb.len(), 1);
        assert!((with_fb[0].v - 180.0).abs() < 0.5);
        // Exact line 10 still wins over fallback_line = Some(17).
        let exact = idx.forward_with_hint(&slides, 10, Some(17), None);
        assert_eq!(exact.len(), 1);
        assert!((exact[0].v - 140.0).abs() < 0.5);

        // Beamer overlay line 30 appears on pages 3, 4 (2 boxes), and 5.
        let all_overlays = idx.forward_with_hint(&slides, 30, None, None);
        assert_eq!(
            all_overlays.iter().map(|b| b.page).collect::<Vec<_>>(),
            vec![3, 4, 4, 5]
        );
        // Staying on overlay page 4 preserves page 4 and returns all its boxes.
        let pref_4 = idx.forward_with_hint(&slides, 30, None, Some(4));
        assert_eq!(pref_4.len(), 2);
        assert!(pref_4.iter().all(|b| b.page == 4));
        // If `preferred_page` is not among candidate pages, all overlays are returned for
        // downstream `\pause` tie-breaking.
        let pref_1 = idx.forward_with_hint(&slides, 30, None, Some(1));
        assert_eq!(
            pref_1.iter().map(|b| b.page).collect::<Vec<_>>(),
            vec![3, 4, 4, 5]
        );

        // Verify top-level `forward_with_hint` wrapper forwards `ForwardHint`.
        let via_lib = forward_with_hint(
            Path::new("synctex-missing"),
            &pdf,
            dir.path(),
            &slides,
            30,
            0,
            ForwardHint {
                fallback_line: None,
                preferred_page: Some(5),
            },
        )
        .unwrap();
        assert_eq!(via_lib.len(), 1);
        assert_eq!(via_lib[0].page, 5);
    }

    #[test]
    fn descend_2d_tie_breaking_picks_right_column_in_twocolumn_layout() {
        // BD-11 Part A: two columns at identical vertical spans inside a page VBox must use
        // horizontal `secondary` distance to break vertical `primary` ties.
        let dir = crate::test_support::tempdir().unwrap();
        let paper = dir.path().join("paper.tex");
        let text = format!(
            "SyncTeX Version:1\n\
             Input:1:{p}\n\
             Output:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\n\
             Content:\n\
             {{1\n\
             [1,1:{lh},{vbot}:{page_w},{vht},0\n\
             [1,10:{lh},{vbot}:{col_w},{vht},0\n\
             (1,11:{lh},{y1}:{col_w},{lht},0\nx1,11:{lx},{y1}\n)\n\
             (1,12:{lh},{y2}:{col_w},{lht},0\nx1,12:{lx},{y2}\n)\n\
             ]\n\
             [1,40:{rh},{vbot}:{col_w},{vht},0\n\
             (1,41:{rh},{y1}:{col_w},{lht},0\nx1,41:{rx},{y1}\n)\n\
             (1,42:{rh},{y2}:{col_w},{lht},0\nx1,42:{rx},{y2}\n)\n\
             ]\n\
             ]\n\
             }}1\n",
            p = paper.display(),
            lh = bp(72.0),
            rh = bp(320.0),
            col_w = bp(210.0),
            page_w = bp(460.0),
            vbot = bp(700.0),
            vht = bp(628.0),
            lht = bp(12.0),
            y1 = bp(200.0),
            y2 = bp(220.0),
            lx = bp(150.0),
            rx = bp(380.0),
        );
        let idx = Index::parse_reader(
            BufReader::new(text.as_bytes()),
            dir.path(),
            dir.path(),
            1 << 20,
        )
        .unwrap();

        // Click in the right column: must hit lines 41 / 42, NEVER left-column lines 11 / 12.
        let right_top = idx.backward(1, 380.0, 196.0).unwrap();
        assert_eq!(right_top.file, paper);
        assert_eq!(right_top.line, 41);

        let right_bot = idx.backward(1, 380.0, 216.0).unwrap();
        assert_eq!(right_bot.line, 42);

        // Click in the left column: must still hit left-column lines 11 / 12.
        let left_top = idx.backward(1, 150.0, 196.0).unwrap();
        assert_eq!(left_top.line, 11);

        let left_bot = idx.backward(1, 150.0, 216.0).unwrap();
        assert_eq!(left_bot.line, 12);
    }

    #[test]
    fn backward_preferring_escapes_beamer_sty_via_parent_walk_or_24pt_leaf() {
        let _cache = lock_cache();
        // BD-11 Part A: escaping `.sty` macro wrappers via (1) parent box walk, (2) nearest
        // project-file leaf within 24pt, and (3) falling back to `.sty` beyond 24pt.
        let dir = crate::test_support::tempdir().unwrap();
        let texmf = crate::test_support::tempdir().unwrap();
        let slides = dir.path().join("slides.tex");
        let beamer_sty = texmf.path().join("beamerbaseframe.sty");
        let text = format!(
            "SyncTeX Version:1\n\
             Input:1:{s}\n\
             Input:2:{sty}\n\
             Output:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\n\
             Content:\n\
             {{1\n\
             [2,1:{h0},{vbot}:{w},{vht},0\n\
             (1,42:{h0},{y_parent}:{w},{lht},0\n\
             k2,99:{x_parent},{y_parent}:{kw}\n\
             )\n\
             (2,100:{h0},{y_near_sty}:{w},{lht},0\n\
             x2,100:{x_near},{y_near_sty}\n\
             )\n\
             (2,101:{h0},{y_near_proj}:{w},{lht},0\n\
             x1,55:{x_near},{y_near_proj}\n\
             )\n\
             (2,200:{h0},{y_far_sty}:{w},{lht},0\n\
             x2,200:{x_near},{y_far_sty}\n\
             )\n\
             ]\n\
             }}1\n",
            s = slides.display(),
            sty = beamer_sty.display(),
            h0 = bp(72.0),
            w = bp(300.0),
            vbot = bp(500.0),
            vht = bp(450.0),
            lht = bp(12.0),
            kw = bp(5.0),
            // Case 1: `.sty` kern inside project HBox (slides.tex:42).
            y_parent = bp(100.0),
            x_parent = bp(120.0),
            // Case 2: `.sty` leaf at y=200 with ONLY `.sty` ancestors, but `slides.tex:55` leaf
            // sits 12pt away at y=212 (<= 24pt).
            y_near_sty = bp(200.0),
            y_near_proj = bp(212.0),
            x_near = bp(120.0),
            // Case 3: `.sty` leaf at y=350 with nearest project leaf 138pt away (> 24pt).
            y_far_sty = bp(350.0),
        );
        let pdf = dir.path().join("slides.pdf");
        std::fs::write(&pdf, "%PDF").unwrap();
        write_gz(&dir.path().join("slides.synctex.gz"), &text);

        let is_project = |p: &Path| p.starts_with(dir.path());
        let idx = unwrap_loaded(load(&pdf, dir.path()));

        // Raw `backward` lands on `beamerbaseframe.sty` in all three cases.
        assert_eq!(idx.backward(1, 120.0, 96.0).unwrap().file, beamer_sty);
        assert_eq!(idx.backward(1, 120.0, 196.0).unwrap().file, beamer_sty);
        assert_eq!(idx.backward(1, 120.0, 346.0).unwrap().file, beamer_sty);

        // Case 1: parent walk escapes to `slides.tex:42`.
        let hit_parent = idx.backward_preferring(1, 120.0, 96.0, is_project).unwrap();
        assert_eq!(hit_parent.file, slides);
        assert_eq!(hit_parent.line, 42);

        // Case 2: nearest project leaf within 24pt escapes to `slides.tex:55` (via lib wrapper too).
        let hit_near = backward_preferring(
            Path::new("synctex-missing"),
            &pdf,
            dir.path(),
            1,
            120.0,
            196.0,
            is_project,
        )
        .unwrap()
        .unwrap();
        assert_eq!(hit_near.file, slides);
        assert_eq!(hit_near.line, 55);

        // Case 3: beyond 24pt with no project ancestor falls back to `.sty`.
        let hit_far = idx
            .backward_preferring(1, 120.0, 346.0, is_project)
            .unwrap();
        assert_eq!(hit_far.file, beamer_sty);
        assert_eq!(hit_far.line, 200);

        // Case 4: clicking directly on a project leaf returns it immediately.
        let hit_direct = idx
            .backward_preferring(1, 120.0, 208.0, is_project)
            .unwrap();
        assert_eq!(hit_direct.file, slides);
        assert_eq!(hit_direct.line, 55);
    }

    #[test]
    fn descend_2d_tie_breaking_works_horizontally_and_public_forget_evicts_global_cache() {
        let _cache = lock_cache();
        // Verify `along_h = true` 2D tie-breaking inside an HBox (stacked math/sub-boxes at
        // identical `h` with different `v`), plus public `forget(&pdf)` and `forget_all()`.
        let dir = crate::test_support::tempdir().unwrap();
        let main = dir.path().join("main.tex");
        let text_v1 = format!(
            "SyncTeX Version:1\n\
             Input:1:{m}\n\
             Output:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\n\
             Content:\n\
             {{1\n\
             [1,1:{h0},{vbot}:{w},{vht},0\n\
             (1,1:{h0},{y_bot}:{w},{hbox_ht},0\n\
             x1,15:{x_col},{y_top}\n\
             x1,16:{x_col},{y_bot}\n\
             )\n\
             ]\n\
             }}1\n",
            m = main.display(),
            h0 = bp(72.0),
            w = bp(200.0),
            vbot = bp(300.0),
            vht = bp(250.0),
            hbox_ht = bp(40.0),
            x_col = bp(150.0),
            y_top = bp(120.0),
            y_bot = bp(140.0),
        );
        let text_v2 = text_v1.replace("x1,16:", "x1,99:");
        assert_eq!(text_v1.len(), text_v2.len());

        let pdf = dir.path().join("global_forget.pdf");
        let syn = dir.path().join("global_forget.synctex");
        std::fs::write(&pdf, "%PDF").unwrap();
        std::fs::write(&syn, &text_v1).unwrap();
        let mtime = std::fs::metadata(&syn).unwrap().modified().unwrap();

        // Inside the HBox (`along_h = true`), both leaves share x=150pt; vertical secondary
        // distance picks y=120 (line 15) vs y=140 (line 16).
        let top = backward(
            Path::new("synctex-missing"),
            &pdf,
            dir.path(),
            1,
            150.0,
            118.0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(top.line, 15);
        let bot = backward(
            Path::new("synctex-missing"),
            &pdf,
            dir.path(),
            1,
            150.0,
            139.0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(bot.line, 16);

        // Overwrite with identical length and mtime: cached until `forget(&pdf)`.
        std::fs::write(&syn, &text_v2).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&syn)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let still_cached = backward(
            Path::new("synctex-missing"),
            &pdf,
            dir.path(),
            1,
            150.0,
            139.0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(still_cached.line, 16);

        forget(&pdf);
        let refreshed = backward(
            Path::new("synctex-missing"),
            &pdf,
            dir.path(),
            1,
            150.0,
            139.0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(refreshed.line, 99);

        forget_all();
    }

    #[cfg(unix)]
    #[test]
    fn tags_for_case_tolerant_handles_unicode_and_symlinks() {
        let dir = crate::test_support::tempdir().unwrap();
        let real_dir = dir.path().join("real");
        std::fs::create_dir_all(&real_dir).unwrap();
        let real_file = real_dir.join("Übung.tex");
        std::fs::write(&real_file, "% tex\n").unwrap();
        let link_dir = dir.path().join("link");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        let text = format!(
            "SyncTeX Version:1\nInput:1:{f}\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n{{1\n[1,1:0,1000000:1000000,100000,0\n(1,1:0,1000000:1000000,100000,0\nx1,1:100000,1000000\n)\n]\n}}1\n",
            f = real_file.display()
        );
        let idx = Index::parse_reader(
            BufReader::new(text.as_bytes()),
            dir.path(),
            dir.path(),
            1 << 20,
        )
        .unwrap();

        // Symlink with same casing matches even in case-sensitive mode.
        assert_eq!(
            idx.tags_for_with_case(&link_dir.join("Übung.tex"), false),
            vec![1]
        );
        // Unicode case-folding matches in case-insensitive mode (macOS/Windows).
        assert_eq!(
            idx.tags_for_with_case(&real_dir.join("übung.tex"), true),
            vec![1]
        );
        assert!(
            idx.tags_for_with_case(&real_dir.join("übung.tex"), false)
                .is_empty()
        );
    }

    fn tex_available() -> bool {
        Command::new("pdflatex").arg("--version").output().is_ok()
            && Command::new("synctex").arg("help").output().is_ok()
    }

    const MAIN: &str = "\\documentclass{article}
\\usepackage{amsmath}
\\begin{document}
\\section{Intro}
W W
W

\\input{chapters/a}

\\begin{equation}
 x^2 + y^2 = \\frac{a}{b}
\\end{equation}
Final text\\footnote{a note} here.
\\begin{align}
 a &= b \\\\
 c &= d
\\end{align}
\\clearpage
W W W
W

% comment line
W
\\end{document}
";

    const CHAPTER: &str = "\\subsection{A}
W W W
W

Inline $a+b=c$ math, W
\\begin{itemize}
\\item one
\\item two W W
\\end{itemize}
\\begin{tabular}{ll}
a & b \\\\
c & d
\\end{tabular}
";

    /// A two page, two file document built with the real pdflatex.
    fn build_doc(dir: &Path) -> PathBuf {
        let w = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua";
        std::fs::create_dir_all(dir.join("chapters")).unwrap();
        std::fs::write(dir.join("main.tex"), MAIN.replace('W', w)).unwrap();
        std::fs::write(dir.join("chapters/a.tex"), CHAPTER.replace('W', w)).unwrap();
        let out = Command::new("pdflatex")
            .args(["-synctex=1", "-interaction=nonstopmode", "main.tex"])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "pdflatex failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        dir.join("main.pdf")
    }

    fn forward_cached(pdf: &Path, root: &Path, tex: &Path, line: u32) -> Vec<PdfBox> {
        forward(Path::new("synctex-missing"), pdf, root, tex, line, 1).unwrap()
    }

    fn close(a: &PdfBox, b: &PdfBox) -> bool {
        let c = |x: f64, y: f64| (x - y).abs() < 1.0;
        a.page == b.page
            && c(a.x, b.x)
            && c(a.y, b.y)
            && c(a.h, b.h)
            && c(a.v, b.v)
            && c(a.width, b.width)
            && c(a.height, b.height)
    }

    /// Lines of plain text, headings and paragraph ends, where the answer is
    /// unambiguous; displayed maths, lists and tables are only checked loosely.
    const PLAIN: &[(&str, u32)] = &[
        ("main.tex", 1),
        ("main.tex", 4),
        ("main.tex", 5),
        ("main.tex", 6),
        ("main.tex", 7),
        ("main.tex", 8),
        ("main.tex", 19),
        ("main.tex", 20),
        ("main.tex", 21),
        ("main.tex", 22),
        ("main.tex", 23),
        ("chapters/a.tex", 1),
        ("chapters/a.tex", 2),
        ("chapters/a.tex", 3),
        ("chapters/a.tex", 4),
        ("chapters/a.tex", 5),
    ];

    fn unwrap_loaded(res: LoadResult) -> Arc<Index> {
        match res {
            LoadResult::Loaded(idx) => idx,
            LoadResult::Rejected => panic!("expected Loaded, got Rejected"),
            LoadResult::MissingOrUnsupported => panic!("expected Loaded, got MissingOrUnsupported"),
        }
    }

    #[test]
    fn agrees_with_the_synctex_command() {
        let _cache = lock_cache();
        if !tex_available() {
            eprintln!("skipped: pdflatex or synctex not installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("lemmata-synctex-{}", std::process::id()));
        let pdf = build_doc(&dir);
        let cli = Path::new("synctex");
        let t = Instant::now();
        let idx = unwrap_loaded(load(&pdf, &dir));
        let first_load = t.elapsed();

        let (mut cli_time, mut new_time, mut n) = (Duration::ZERO, Duration::ZERO, 0u32);
        let mut loose_exact = 0;
        let mut loose_total = 0;
        for (file, last) in [("main.tex", 25), ("chapters/a.tex", 14)] {
            let tex = dir.join(file);
            for line in (1..=last).chain([500]) {
                let input = format!("{line}:1:{}", tex.display());
                let t = Instant::now();
                let out = run(cli, &["view", "-i", &input, "-o", &pdf.to_string_lossy()]).unwrap();
                cli_time += t.elapsed();
                let want = parse_view(&out);
                let t = Instant::now();
                let got = forward_cached(&pdf, &dir, &tex, line);
                new_time += t.elapsed();
                n += 1;
                assert!(!got.is_empty(), "{file}:{line} found nothing");
                let same =
                    got.len() == want.len() && want.iter().all(|w| got.iter().any(|g| close(g, w)));
                if PLAIN.contains(&(file, line)) {
                    assert!(same, "{file}:{line}\n  got  {got:?}\n  want {want:?}");
                } else {
                    // Loosely: the same pages, and a box on a line the CLI also marks.
                    let pages = |v: &[PdfBox]| {
                        let mut p: Vec<_> = v.iter().map(|b| b.page).collect();
                        p.dedup();
                        p
                    };
                    assert_eq!(pages(&got), pages(&want), "{file}:{line}");
                    loose_total += 1;
                    loose_exact += same as u32;
                }
            }
        }

        let (mut back_cli, mut back_new, mut back_n) = (Duration::ZERO, Duration::ZERO, 0u32);
        let (mut over_text, mut off_text, mut off_text_same) = (0, 0, 0);
        for page in 1..=2 {
            for xi in 0..60 {
                for yi in 0..80 {
                    let (x, y) = (xi as f64 * 10.0 + 3.3, yi as f64 * 10.0 + 1.7);
                    let out = format!("{page}:{x:.2}:{y:.2}:{}", pdf.display());
                    let t = Instant::now();
                    let want = parse_edit(&run(cli, &["edit", "-o", &out]).unwrap());
                    back_cli += t.elapsed();
                    let t = Instant::now();
                    let got = idx.backward(page, x, y);
                    back_new += t.elapsed();
                    back_n += 1;
                    if idx.over_text(page, x as f32, y as f32) {
                        over_text += 1;
                        assert_eq!(got, want, "page {page} at {x},{y}");
                    } else {
                        off_text += 1;
                        off_text_same += (got == want) as u32;
                        assert!(got.is_some());
                    }
                }
            }
        }
        eprintln!("first parse {first_load:?}");
        eprintln!(
            "forward x{n}: CLI {:?}/call, parsed {:?}/call; {} plain lines exact, {loose_exact}/{loose_total} other lines exact",
            cli_time / n,
            new_time / n,
            PLAIN.len()
        );
        eprintln!(
            "backward x{back_n}: CLI {:?}/call, parsed {:?}/call; {over_text} points over text exact, {off_text_same}/{off_text} off the text",
            back_cli / back_n,
            back_new / back_n
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A tiny hand written file: no TeX needed.
    #[test]
    fn answers_from_a_synctex_file() {
        let _cache = lock_cache();
        let dir = std::env::temp_dir().join(format!("lemmata-synctex-hand-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = format!(
            "SyncTeX Version:1\nInput:1:{d}/./main.tex\nInput:2:{d}/./b.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n!1\n{{1\n[1,9:4736286,46220574:26673152,41484288,0\n(1,8:5000000,10000000:20000000,500000,100000\nk1,3:6000000,10000000:131072\nx1,3:9000000,10000000\n)\n(2,9:5000000,20000000:20000000,500000,100000\nx2,5:6000000,20000000\ng2,5:8000000,20000000\n)\n]\n}}1\nPostamble:\nCount:1\n",
            d = dir.display()
        );
        let pdf = dir.join("main.pdf");
        std::fs::write(&pdf, "").unwrap();
        write_gz(&dir.join("main.synctex.gz"), &text);

        let idx = unwrap_loaded(load(&pdf, &dir));
        // Line 4 has nothing: the next line (5) answers. Units are bp: sp / 65781.76.
        let b = idx.forward(&dir.join("b.tex"), 4);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].page, 1);
        assert!((b[0].h - 5000000.0 / 65781.76).abs() < 0.01);
        assert!((b[0].width - 20000000.0 / 65781.76).abs() < 0.01);
        // A kern is shown from where it starts.
        let b = idx.forward(&dir.join("main.tex"), 3);
        assert!((b[0].x - (6000000.0 - 131072.0) / 65781.76).abs() < 0.01);
        // Clicking on the second box finds b.tex, with the `/./` removed.
        let hit = idx.backward(1, 100.0, 305.0).unwrap();
        assert_eq!(hit.file, dir.join("b.tex"));
        assert_eq!(hit.line, 5);
        assert!(idx.forward(&dir.join("other.tex"), 1).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Numbers for the doc comment above `load`: parse once, then look up.
    #[test]
    fn timing_on_a_longer_document() {
        let _cache = lock_cache();
        if !tex_available() {
            eprintln!("skipped: pdflatex or synctex not installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("lemmata-synctex-long-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let para = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua ut enim ad minim veniam quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat";
        let mut tex = String::from("\\documentclass{article}\n\\begin{document}\n");
        for i in 0..600 {
            tex += &format!("{para} {para} $x_{i}^2$ {para}\n\n");
        }
        tex += "\\end{document}\n";
        std::fs::write(dir.join("main.tex"), tex).unwrap();
        let out = Command::new("pdflatex")
            .args(["-synctex=1", "-interaction=nonstopmode", "main.tex"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        let (pdf, tex) = (dir.join("main.pdf"), dir.join("main.tex"));
        let size = std::fs::metadata(dir.join("main.synctex.gz"))
            .unwrap()
            .len();

        let t = Instant::now();
        let idx = unwrap_loaded(load(&pdf, &dir));
        let parse = t.elapsed();
        let t = Instant::now();
        for _ in 0..100 {
            let _ = unwrap_loaded(load(&pdf, &dir));
        }
        let cached_load = t.elapsed() / 100;

        let lines = [3, 300, 900, 1500, 2200];
        let t = Instant::now();
        for l in lines {
            let input = format!("{l}:1:{}", tex.display());
            run(
                Path::new("synctex"),
                &["view", "-i", &input, "-o", &pdf.to_string_lossy()],
            )
            .unwrap();
        }
        let cli_fwd = t.elapsed() / lines.len() as u32;
        let t = Instant::now();
        for l in lines {
            assert!(!idx.forward(&tex, l).is_empty());
        }
        let new_fwd = t.elapsed() / lines.len() as u32;
        let t = Instant::now();
        for _ in 0..5 {
            run(
                Path::new("synctex"),
                &["edit", "-o", &format!("20:200:300:{}", pdf.display())],
            )
            .unwrap();
        }
        let cli_back = t.elapsed() / 5;
        let t = Instant::now();
        for _ in 0..100 {
            assert!(idx.backward(20, 200.0, 300.0).is_some());
        }
        let new_back = t.elapsed() / 100;
        eprintln!(
            "long document ({} KB synctex.gz): parse {parse:?}, cache hit {cached_load:?}\n  forward  CLI {cli_fwd:?}, parsed {new_fwd:?}\n  backward CLI {cli_back:?}, parsed {new_back:?}",
            size / 1024
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_synctex_file_falls_back_to_the_command() {
        let _cache = lock_cache();
        let dir = std::env::temp_dir().join(format!("lemmata-synctex-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("main.pdf");
        std::fs::write(dir.join("main.synctex.gz"), b"not gzip").unwrap();
        // The command is missing too, so the fallback shows up as its spawn error.
        let err = forward(
            Path::new("synctex-missing"),
            &pdf,
            &dir,
            &dir.join("main.tex"),
            1,
            1,
        );
        assert!(matches!(err, Err(Error::Spawn(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gzip_bomb_synctex_is_bounded_and_rejected() {
        // BUG-005: a small .synctex.gz decompressing to multi-MB without newlines must be rejected
        // promptly without OOMing.
        let dir = crate::test_support::tempdir().unwrap();
        let gz_path = dir.path().join("bomb.synctex.gz");
        {
            let f = std::fs::File::create(&gz_path).unwrap();
            let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::best());
            std::io::Write::write_all(&mut enc, b"SyncTeX Version:1\n").unwrap();
            let zeros = vec![b'A'; 64 * 1024];
            // 4 MiB of newline-free payload compresses to a few kilobytes.
            for _ in 0..64 {
                std::io::Write::write_all(&mut enc, &zeros).unwrap();
            }
            enc.finish().unwrap();
        }
        assert!(std::fs::metadata(&gz_path).unwrap().len() < 32 * 1024);

        let started = Instant::now();
        // Hits per-line cap / take cap even under the full production 512 MiB limit.
        assert!(matches!(
            parse_file(&gz_path, dir.path()),
            LoadResult::Rejected
        ));
        // And under a tight byte cap.
        assert!(matches!(
            parse_file_with_limit(&gz_path, dir.path(), 32 * 1024),
            LoadResult::Rejected
        ));
        assert!(started.elapsed() < Duration::from_secs(2));

        // Multi-line gzip bomb exceeding `limit` bytes across lines.
        let lines_path = dir.path().join("lines.synctex.gz");
        {
            let f = std::fs::File::create(&lines_path).unwrap();
            let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            std::io::Write::write_all(&mut enc, b"SyncTeX Version:1\n").unwrap();
            for _ in 0..2000 {
                std::io::Write::write_all(&mut enc, b"Input:1:main.tex\n").unwrap();
            }
            enc.finish().unwrap();
        }
        assert!(matches!(
            parse_file_with_limit(&lines_path, dir.path(), 4 * 1024),
            LoadResult::Rejected
        ));
    }

    #[test]
    fn rejected_gzip_bomb_never_falls_back_to_external_synctex_cli() {
        let _cache = lock_cache();
        let dir = crate::test_support::tempdir().unwrap();
        let pdf = dir.path().join("bomb.pdf");
        std::fs::write(&pdf, "%PDF").unwrap();
        let gz_path = dir.path().join("bomb.synctex.gz");
        {
            let f = std::fs::File::create(&gz_path).unwrap();
            let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::best());
            std::io::Write::write_all(&mut enc, b"SyncTeX Version:1\n").unwrap();
            let chunk = vec![b'A'; 64 * 1024];
            for _ in 0..32 {
                std::io::Write::write_all(&mut enc, &chunk).unwrap();
            }
            enc.finish().unwrap();
        }

        // If `forward`/`backward`/`forward_with_hint`/`backward_preferring` attempted to spawn
        // the external CLI, it would return `Error::Spawn` or execute our canary script on Unix.
        let missing = Path::new("synctex-must-not-be-spawned");
        let fwd = forward(
            missing,
            &pdf,
            dir.path(),
            &dir.path().join("main.tex"),
            1,
            1,
        );
        assert!(matches!(fwd, Err(Error::Failed(_))), "{fwd:?}");
        let fwd_hint = forward_with_hint(
            missing,
            &pdf,
            dir.path(),
            &dir.path().join("main.tex"),
            1,
            1,
            ForwardHint {
                fallback_line: Some(2),
                preferred_page: Some(1),
            },
        );
        assert!(matches!(fwd_hint, Err(Error::Failed(_))), "{fwd_hint:?}");
        let back = backward(missing, &pdf, dir.path(), 1, 10.0, 10.0);
        assert!(matches!(back, Err(Error::Failed(_))), "{back:?}");
        let back_pref = backward_preferring(missing, &pdf, dir.path(), 1, 10.0, 10.0, |_| true);
        assert!(matches!(back_pref, Err(Error::Failed(_))), "{back_pref:?}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let marker = dir.path().join("cli-was-spawned");
            let fake_cli = dir.path().join("fake-synctex");
            std::fs::write(
                &fake_cli,
                format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display()),
            )
            .unwrap();
            std::fs::set_permissions(&fake_cli, std::fs::Permissions::from_mode(0o755)).unwrap();

            assert!(matches!(
                forward(
                    &fake_cli,
                    &pdf,
                    dir.path(),
                    &dir.path().join("main.tex"),
                    1,
                    1
                ),
                Err(Error::Failed(_))
            ));
            assert!(matches!(
                forward_with_hint(
                    &fake_cli,
                    &pdf,
                    dir.path(),
                    &dir.path().join("main.tex"),
                    1,
                    1,
                    ForwardHint::default()
                ),
                Err(Error::Failed(_))
            ));
            assert!(matches!(
                backward(&fake_cli, &pdf, dir.path(), 1, 10.0, 10.0),
                Err(Error::Failed(_))
            ));
            assert!(matches!(
                backward_preferring(&fake_cli, &pdf, dir.path(), 1, 10.0, 10.0, |_| true),
                Err(Error::Failed(_))
            ));
            assert!(
                !marker.exists(),
                "external synctex CLI was spawned for a rejected gzip bomb!"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_regular_synctex_files_are_refused_without_blocking() {
        let _cache = lock_cache();
        // BUG-005: FIFOs and /dev/zero symlinks must never hang, loop forever, or spawn CLI.
        let dir = crate::test_support::tempdir().unwrap();
        let pdf_fifo = dir.path().join("fifo.pdf");
        std::fs::write(&pdf_fifo, "%PDF").unwrap();
        let fifo = dir.path().join("fifo.synctex");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let cache = Mutex::new(CacheState::new());
        let started = Instant::now();
        assert!(matches!(
            load_in(&cache, &pdf_fifo, dir.path()),
            LoadResult::Rejected
        ));
        assert!(matches!(
            parse_file(&fifo, dir.path()),
            LoadResult::Rejected
        ));
        assert!(matches!(
            forward(
                Path::new("synctex-must-not-be-spawned"),
                &pdf_fifo,
                dir.path(),
                &dir.path().join("main.tex"),
                1,
                1,
            ),
            Err(Error::Failed(_))
        ));
        assert!(matches!(
            backward(
                Path::new("synctex-must-not-be-spawned"),
                &pdf_fifo,
                dir.path(),
                1,
                10.0,
                10.0
            ),
            Err(Error::Failed(_))
        ));

        let pdf_zero = dir.path().join("zero.pdf");
        std::fs::write(&pdf_zero, "%PDF").unwrap();
        let zero = dir.path().join("zero.synctex");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        assert!(matches!(
            load_in(&cache, &pdf_zero, dir.path()),
            LoadResult::Rejected
        ));
        assert!(matches!(
            parse_file(&zero, dir.path()),
            LoadResult::Rejected
        ));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}

/// Helpers shared by the crate's inline test modules.
#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) use ::tempfile::*;

    /// Test directories still on disk, removed when the test binary exits.
    static KEPT: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

    extern "C" fn remove_kept() {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        for path in kept.drain(..) {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    /// A temporary directory that lives until the test binary exits.
    ///
    /// This TeX Live's kpathsea walks every ancestor of a TeX program's working directory
    /// when it starts, and exits fatally if a directory entry vanishes between listing it and
    /// looking it up. Tests run in parallel and drop their temporary directories all the
    /// time, so a TeX run in one test would die when another test's directory disappeared.
    /// Keeping the directories until exit leaves nothing to vanish; an `atexit` handler
    /// removes them at the end.
    pub(crate) fn tempdir() -> std::io::Result<TempDir> {
        // SAFETY: declares libc's `int atexit(void (*)(void))`; libc is always linked.
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
        }
        static REGISTER: std::sync::Once = std::sync::Once::new();
        REGISTER.call_once(|| {
            // SAFETY: the handler only touches a static list and the filesystem, and runs
            // after the test harness has joined every test thread.
            unsafe {
                atexit(remove_kept);
            }
        });
        let mut dir = ::tempfile::tempdir()?;
        dir.disable_cleanup(true);
        KEPT.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(dir.path().to_path_buf());
        Ok(dir)
    }
}
