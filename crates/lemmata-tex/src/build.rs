//! Runs latexmk for a project and parses the resulting log.

use crate::format;
use lemmata_log::Diagnostic;
use lemmata_project::Project;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};
use tokio::process::Command;
use tokio::sync::oneshot;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("latexmk was not found. Install TeX Live, or choose its folder in settings.")]
    NoLatexmk,
    #[error(
        "Tectonic was not found. Use Tectonic from the start screen, or choose another compiler in the project settings."
    )]
    NoTectonic,
    #[error("could not start {0}: {1}")]
    SpawnTool(String, std::io::Error),
    /// The project is set up in a way that could make a build act outside it.
    #[error("{0}")]
    Refused(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Success,
    Failed,
    Cancelled,
    /// Stopped because it ran longer than the project's time limit.
    Timeout,
}

/// Freshness of the PDF available to the viewer after a build (`BD-9`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PdfFreshness {
    /// The build succeeded and produced an up-to-date PDF.
    Fresh,
    /// The build reported errors, but nonstop mode still produced a valid partial PDF.
    PartialWithErrors,
    /// This build did not produce a valid PDF; a prior `.last-good.pdf` backup survives.
    Stale,
    /// No valid PDF is available.
    #[default]
    None,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub status: Status,
    pub duration_ms: u64,
    /// The PDF written by this build, when valid (or fresh on a successful build).
    /// `None` on failed builds that truncated or left an invalid PDF; see [`Self::last_good_pdf`].
    pub pdf: Option<PathBuf>,
    /// Freshness of the PDF available after this build (`BD-9`).
    pub pdf_freshness: PdfFreshness,
    /// Surviving stem-keyed `<stem>.last-good.pdf` backup when present and valid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_good_pdf: Option<PathBuf>,
    /// Surviving stem-keyed `<stem>.last-good.synctex.gz` backup when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_good_synctex: Option<PathBuf>,
    pub diagnostics: Vec<Diagnostic>,
    /// latexmk could not run and the engine was run directly. Callers can pass
    /// `skip_latexmk` to `build_with` next time to avoid the failed start.
    #[serde(skip)]
    pub latexmk_failed: bool,
    /// Where the time went, for the timing readout and the benchmark.
    pub profile: Profile,
}

/// The tools a build ran and why it did or didn't start from the precompiled preamble.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Profile {
    /// Each tool run in order (`pdflatex`, `bibtex`, `latexmk`...) with its wall time in ms.
    pub steps: Vec<(String, u64)>,
    /// `"precompiled"`, or why the preamble was read again (`"cold build"`, `"explicit
    /// recompile"`, `"not ready yet"`, or the reason the project can't have one). `None` when
    /// no TeX ran (nothing changed) or the build used Tectonic.
    pub preamble: Option<&'static str>,
}

impl Profile {
    /// One line for people: each tool's time in order, then the preamble state.
    pub fn summary(&self) -> Option<String> {
        let mut parts: Vec<String> = self
            .steps
            .iter()
            .map(|(name, ms)| format!("{name} {:.1} s", *ms as f64 / 1000.0))
            .collect();
        if let Some(p) = self.preamble {
            parts.push(format!("preamble: {p}"));
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }
}

tokio::task_local! {
    /// Steps of the build running on this task; [`run_step`] appends to it when it is set.
    static STEPS: std::cell::RefCell<Vec<(String, u64)>>;
    /// Where [`build_with_early`] wants the first pass's PDF.
    static EARLY: Box<dyn Fn(PathBuf) + Send + Sync>;
    /// What this build computes once and reuses (see [`BuildMemo`]).
    static MEMO: std::cell::RefCell<BuildMemo>;
}

/// What one build computes once and reuses: the injected preamble code, the minted scan behind
/// it, the resolved bibliography backend and its fingerprint. Scoped per build like [`STEPS`],
/// so two builds never share stale state.
#[derive(Default)]
struct BuildMemo {
    pretex: Option<String>,
    minted: Option<MintedPreamble>,
    bib: Option<ResolvedBib>,
    bib_fingerprint: Option<(bool, Option<String>)>,
}

impl BuildMemo {
    fn pretex(&mut self, project: &Project) -> String {
        if let Some(p) = &self.pretex {
            return p.clone();
        }
        let p = pretex_with(project, self);
        self.pretex = Some(p.clone());
        p
    }

    fn minted(&mut self, project: &Project) -> MintedPreamble {
        if let Some(m) = self.minted {
            return m;
        }
        let m = scan_minted_preamble(project);
        self.minted = Some(m);
        m
    }

    fn resolved_bib(&mut self, project: &Project) -> ResolvedBib {
        if let Some(b) = self.bib {
            return b;
        }
        let b = resolve_bib_backend_uncached(project);
        self.bib = Some(b);
        b
    }

    fn bib_fingerprint(
        &mut self,
        project: &Project,
        biber: bool,
        tree: &[lemmata_project::Entry],
    ) -> Option<String> {
        if let Some((was_biber, fp)) = &self.bib_fingerprint
            && *was_biber == biber
        {
            return fp.clone();
        }
        let fp = bib_fingerprint_uncached(project, biber, tree);
        self.bib_fingerprint = Some((biber, fp.clone()));
        fp
    }
}

/// Runs `f` with a fresh [`BuildMemo`] in scope.
pub(crate) async fn with_memo<F: std::future::Future>(f: F) -> F::Output {
    MEMO.scope(std::cell::RefCell::new(BuildMemo::default()), f)
        .await
}

/// [`build_with`], also handing `early` a copy of the first pass's PDF when more passes will
/// follow (references, contents, bibliography), so it can be shown while they run. Only the
/// direct build calls it; latexmk runs its passes out of sight.
pub async fn build_with_early(
    project: &Project,
    opts: &BuildOptions<'_>,
    cancel: oneshot::Receiver<()>,
    skip_latexmk: bool,
    force: bool,
    early: impl Fn(PathBuf) + Send + Sync + 'static,
) -> Result<Outcome, Error> {
    EARLY
        .scope(
            Box::new(early),
            build_with(project, opts, cancel, skip_latexmk, force),
        )
        .await
}

/// Copies this pass's PDF aside (the next pass rewrites it) and hands it to [`build_with_early`]'s
/// callback, when there is one and the pass wrote a valid PDF.
fn publish_early(project: &Project, pass_started: SystemTime) {
    if EARLY.try_with(|_| ()).is_err() {
        return;
    }
    let pdf = project.pdf_path();
    if !written_since(&pdf, pass_started) || !is_valid_pdf(&pdf) {
        return;
    }
    let early = out_file(project, "early.pdf");
    let tmp = out_file(project, "early.pdf.tmp");
    unlink_if_symlink(&early);
    unlink_if_symlink(&tmp);
    if copy_reflink_or_atomic(&pdf, &tmp).is_ok() && std::fs::rename(&tmp, &early).is_ok() {
        let _ = EARLY.try_with(|f| f(early));
    }
}

impl Outcome {
    /// The best PDF path to show after this build: the freshly written (or partial) PDF when one
    /// was produced, the surviving `.last-good.pdf` backup when the build is stale, or `None` when
    /// no new PDF needs loading (e.g. a cached up-to-date build) or no valid PDF exists.
    pub fn display_pdf(&self) -> Option<&Path> {
        match self.pdf_freshness {
            PdfFreshness::Fresh | PdfFreshness::PartialWithErrors => self.pdf.as_deref(),
            PdfFreshness::Stale => self.last_good_pdf.as_deref(),
            PdfFreshness::None => None,
        }
    }
}

/// Validates that `path` is a regular file of at least 64 bytes starting with `%PDF-` and
/// containing `%%EOF` within its final 1024 bytes (`BD-9`).
pub fn is_valid_pdf(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(meta) = f.metadata() else {
        return false;
    };
    let len = meta.len();
    if !meta.is_file() || len < 64 {
        return false;
    }
    let mut header = [0u8; 5];
    if f.read_exact(&mut header).is_err() || &header != b"%PDF-" {
        return false;
    }
    let tail_len = len.min(1024);
    if f.seek(SeekFrom::Start(len - tail_len)).is_err() {
        return false;
    }
    let mut tail = Vec::with_capacity(tail_len as usize);
    if f.take(tail_len).read_to_end(&mut tail).is_err() {
        return false;
    }
    tail.windows(5).any(|w| w == b"%%EOF")
}

/// Stem-keyed backup path `<outdir>/<stem>.last-good.pdf` (`BD-9`, Contract 2).
pub fn last_good_pdf_path(project: &Project) -> PathBuf {
    out_file(project, "last-good.pdf")
}

/// Stem-keyed backup path `<outdir>/<stem>.last-good.synctex.gz` (`BD-9`, Contract 2).
pub fn last_good_synctex_path(project: &Project) -> PathBuf {
    out_file(project, "last-good.synctex.gz")
}

/// Returns the surviving `<stem>.last-good.pdf` backup if it exists and passes [`is_valid_pdf`].
pub fn last_good_pdf(project: &Project) -> Option<PathBuf> {
    let p = last_good_pdf_path(project);
    is_valid_pdf(&p).then_some(p)
}

/// Returns the surviving `<stem>.last-good.synctex.gz` backup if it exists as a regular file.
pub fn last_good_synctex(project: &Project) -> Option<PathBuf> {
    let p = last_good_synctex_path(project);
    std::fs::metadata(&p)
        .is_ok_and(|m| m.is_file())
        .then_some(p)
}

/// Returns the primary `<stem>.pdf` if valid, otherwise falls back to `<stem>.last-good.pdf`.
pub fn usable_pdf(project: &Project) -> Option<PathBuf> {
    let primary = project.pdf_path();
    if is_valid_pdf(&primary) {
        Some(primary)
    } else {
        last_good_pdf(project)
    }
}

/// Returns the SyncTeX file matching [`usable_pdf`]: `<stem>.synctex.gz` when the primary PDF
/// is valid, otherwise `<stem>.last-good.synctex.gz` when `<stem>.last-good.pdf` is valid.
pub fn usable_synctex(project: &Project) -> Option<PathBuf> {
    let primary_pdf = project.pdf_path();
    if is_valid_pdf(&primary_pdf) {
        let st = out_file(project, "synctex.gz");
        std::fs::metadata(&st)
            .is_ok_and(|m| m.is_file())
            .then_some(st)
    } else {
        last_good_pdf(project).and_then(|_| last_good_synctex(project))
    }
}

/// Removes `path` if it is a symbolic link so writing Lemmata's own build-folder artifacts can
/// never follow a symlink planted by an untrusted project.
pub(crate) fn unlink_if_symlink(path: &Path) {
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        let _ = std::fs::remove_file(path);
    }
}

pub(crate) fn write_build_file(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    unlink_if_symlink(path);
    std::fs::write(path, bytes)
}

/// Copies a regular file `src` to `dst` using OS copy-on-write reflink when available (`FICLONE`
/// on Linux, `clonefile` on macOS), falling back to `lemmata_env::fs::copy_atomic`. Never uses
/// `hard_link`, so truncating `src` (`O_TRUNC`) can never damage `dst` (`BD-9`).
pub(crate) fn copy_reflink_or_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    if try_reflink_linux(src, dst).is_ok() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if try_reflink_macos(src, dst).is_ok() {
        return Ok(());
    }
    lemmata_env::fs::copy_atomic(src, dst)
}

#[cfg(target_os = "linux")]
fn try_reflink_linux(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // Linux FICLONE ioctl (`_IOW(0x94, 9, int)`).
    const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;
    if !std::fs::metadata(src)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "source is not a regular file",
        ));
    }
    let src_file = std::fs::File::open(src)?;
    if !src_file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "source is not a regular file",
        ));
    }
    let (staged, dst_file) = lemmata_env::fs::stage_file(dst)?;
    // SAFETY: Both descriptors are open regular files; `FICLONE` clones extents CoW-safely
    // into `dst_file` without sharing an inode.
    let rc = unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE, src_file.as_raw_fd()) };
    drop(dst_file);
    drop(src_file);
    if rc == 0 {
        staged.commit()?;
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
fn try_reflink_macos(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    unsafe extern "C" {
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32)
        -> libc::c_int;
    }
    static N: AtomicU64 = AtomicU64::new(0);
    if !std::fs::metadata(src)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "source is not a regular file",
        ));
    }
    let dir = dst.parent().unwrap_or(Path::new("."));
    let stamp = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let n = N.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".last-good.{}-{stamp:x}-{n}.lemmata-clone",
        std::process::id()
    ));
    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    let c_tmp = CString::new(tmp.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    // SAFETY: `c_src` and `c_tmp` are valid NUL-terminated paths; `clonefile` fails with EEXIST
    // if `c_tmp` exists and creates a distinct CoW inode otherwise.
    let rc = unsafe { clonefile(c_src.as_ptr(), c_tmp.as_ptr(), 0) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if let Err(e) = std::fs::rename(&tmp, dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Zero-copy backup before `direct_build` spawns TeX: renames a valid `<stem>.pdf` (and matching
/// `<stem>.synctex.gz`) to `<stem>.last-good.*`, falling back to `copy_atomic` if locked on Windows.
pub(crate) fn preserve_last_good_rename(project: &Project) {
    let pdf = project.pdf_path();
    if !is_valid_pdf(&pdf) {
        return;
    }
    let dst_pdf = last_good_pdf_path(project);
    unlink_if_symlink(&dst_pdf);
    let moved_pdf = std::fs::rename(&pdf, &dst_pdf)
        .or_else(|_| lemmata_env::fs::copy_atomic(&pdf, &dst_pdf))
        .is_ok();
    if !moved_pdf {
        return;
    }
    let st = out_file(project, "synctex.gz");
    let dst_st = last_good_synctex_path(project);
    unlink_if_symlink(&dst_st);
    if std::fs::metadata(&st).is_ok_and(|m| m.is_file()) {
        let _ =
            std::fs::rename(&st, &dst_st).or_else(|_| lemmata_env::fs::copy_atomic(&st, &dst_st));
    } else {
        let _ = std::fs::remove_file(&dst_st);
    }
}

/// Non-destructive backup for `latexmk` and `tectonic` (keeping `<stem>.pdf` mtime intact):
/// clones via OS reflink when available, else `lemmata_env::fs::copy_atomic`.
pub(crate) fn preserve_last_good_copy(project: &Project) {
    let pdf = project.pdf_path();
    if !is_valid_pdf(&pdf) {
        return;
    }
    let dst_pdf = last_good_pdf_path(project);
    unlink_if_symlink(&dst_pdf);
    if copy_reflink_or_atomic(&pdf, &dst_pdf).is_err() {
        return;
    }
    let st = out_file(project, "synctex.gz");
    let dst_st = last_good_synctex_path(project);
    unlink_if_symlink(&dst_st);
    if std::fs::metadata(&st).is_ok_and(|m| m.is_file()) {
        let _ = copy_reflink_or_atomic(&st, &dst_st);
    } else {
        let _ = std::fs::remove_file(&dst_st);
    }
}

/// Removes `<stem>.pdf` and `<stem>.synctex.gz` when prior primary outputs came from a failed
/// build or when entering `PdfFreshness::Stale`, so stale/partial outputs cannot falsely satisfy
/// `written_since` within `MTIME_SLACK` or override `<stem>.last-good.*` in `usable_pdf()` /
/// `usable_synctex()` (`BD-9`).
pub(crate) fn remove_stale_primary_outputs(project: &Project) {
    let _ = std::fs::remove_file(project.pdf_path());
    let _ = std::fs::remove_file(out_file(project, "synctex.gz"));
}

pub struct BuildOptions<'a> {
    pub latexmk: &'a Path,
    /// TeX bin folder, put first on PATH so latexmk finds the matching engine.
    pub bin_dir: Option<&'a Path>,
    /// Used to suggest install commands for missing packages.
    pub installer: Option<lemmata_pkgmap::Installer<'a>>,
    /// True when the detected TeX distribution is MiKTeX (which ignores Kpathsea env vars and
    /// needs explicit CLI flags for installer mode, line length, and output directory).
    pub miktex: bool,
    /// Folder holding `perl`, when it isn't on the PATH Lemmata started with.
    pub perl_dir: Option<&'a Path>,
}

/// Applies TeX Live environment variables for wrap-free logs (`BD-7`) and output-directory
/// discovery by helper packages like `minted` v3 (`BD-6`).
pub(crate) fn set_tex_env(cmd: &mut Command, project: &Project) {
    cmd.env("TEXMF_OUTPUT_DIRECTORY", &project.config.outdir)
        .env("max_print_line", "10000")
        .env("error_line", "254")
        .env("half_error_line", "230");
}

/// The latexmk arguments for a project.
pub fn latexmk_args(project: &Project, miktex: bool) -> Vec<OsString> {
    let c = &project.config;
    let mut args: Vec<OsString> = vec![
        c.engine.latexmk_flag().into(),
        "-synctex=1".into(),
        "-interaction=nonstopmode".into(),
        "-file-line-error".into(),
        if c.stop_on_error {
            "-halt-on-error"
        } else {
            // Keep going past errors (run biber, rerun for references) so the
            // user still gets the most complete PDF possible, like Overleaf.
            "-f"
        }
        .into(),
        if c.shell_escape {
            "-shell-escape"
        } else {
            "-no-shell-escape"
        }
        .into(),
        format!("-outdir={}", c.outdir).into(),
    ];
    if matches!(
        c.bib,
        lemmata_project::Bib::Auto | lemmata_project::Bib::Bibtex
    ) {
        args.push("-bibtex".into());
    }
    if miktex {
        let (flag, bin) = match c.engine {
            lemmata_project::Engine::Pdflatex => ("-pdflatex", "pdflatex"),
            lemmata_project::Engine::Xelatex => ("-xelatex", "xelatex"),
            lemmata_project::Engine::Lualatex => ("-lualatex", "lualatex"),
            // Tectonic builds never come here (see tectonic::build).
            lemmata_project::Engine::Tectonic => ("-xelatex", "xelatex"),
        };
        // MiKTeX ignores `max_print_line` env var (`EGM-B2`) and can hang on interactive package
        // prompts without an explicit installer mode: disable auto-install on untrusted projects,
        // allow unattended auto-install on trusted projects.
        let installer_flag = if project.trusted {
            "--enable-installer"
        } else {
            "--disable-installer"
        };
        args.push(format!("{flag}={bin} {installer_flag} --max-print-line=10000 %O %S").into());
    }
    let pretex = pretex(project);
    if !pretex.is_empty() && !main_has_tex_active_chars(&project.main) {
        args.push(format!("-usepretex={pretex}").into());
    }
    // A project's latexmkrc is a Perl program: only a trusted project's runs. The user's own
    // rc files still apply.
    if !project.trusted {
        args.push("-norc".into());
        for rc in user_rcs().into_iter().filter(|p| p.is_file()) {
            args.push("-r".into());
            args.push(rc.into());
        }
    }
    args.push(main_arg(&project.main));
    args
}

/// TeX code that runs before the main file: draft mode, `minted` `outputdir` (when `shell_escape`
/// is on and no `outputdir=` is set across the `\input`-traversed preamble), and `\includeonly`.
pub(crate) fn pretex(project: &Project) -> String {
    match MEMO.try_with(|m| m.borrow_mut().pretex(project)) {
        Ok(p) => p,
        Err(_) => pretex_with(project, &mut BuildMemo::default()),
    }
}

fn pretex_with(project: &Project, memo: &mut BuildMemo) -> String {
    let c = &project.config;
    let mut pre = String::new();
    if c.draft {
        pre.push_str("\\PassOptionsToPackage{draft}{graphicx}");
    }
    if c.shell_escape
        && let Some(outdir_opt) = minted_outputdir_option(project, memo)
    {
        pre.push_str(&format!(
            "\\PassOptionsToPackage{{outputdir={outdir_opt}}}{{minted}}"
        ));
    }
    let names = c.include_only_names();
    if !names.is_empty() {
        pre.push_str(&format!("\\includeonly{{{}}}", names.join(",")));
    }
    pre
}

fn minted_outputdir_option(project: &Project, memo: &mut BuildMemo) -> Option<String> {
    // Avoid injecting pretex (which wraps `\input{<main>}`) when `main` holds TeX-active chars;
    // `TEXMF_OUTPUT_DIRECTORY` still covers minted v3 without refusing the build.
    if main_has_tex_active_chars(&project.main) {
        return None;
    }
    let outdir_fwd = project.config.outdir.replace('\\', "/");
    let trimmed = outdir_fwd.trim_end_matches('/');
    let safe_ascii = !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "._-/".contains(ch));
    if !safe_ascii {
        return None;
    }
    let state = memo.minted(project);
    (state.loads_minted && !state.has_outputdir).then(|| trimmed.to_string())
}

#[derive(Default, Clone, Copy)]
struct MintedPreamble {
    loads_minted: bool,
    has_outputdir: bool,
}

fn options_have_outputdir(opts: &str) -> bool {
    opts.split(',').any(|part| {
        part.trim_start()
            .strip_prefix("outputdir")
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    })
}

fn take_balanced(s: &str, open: char, close: char) -> Option<(&str, &str)> {
    let rest = s.trim_start();
    if !rest.starts_with(open) {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((&rest[open.len_utf8()..idx], &rest[idx + close.len_utf8()..]));
            }
        }
    }
    None
}

fn mask_tex_lines(text: &str) -> String {
    let mut scanner = lemmata_project::CodeScanner::default();
    text.lines()
        .map(|l| scanner.mask_line(l).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn preamble_slice_or_all(text: &str) -> &str {
    let mut offset = 0;
    let mut scanner = lemmata_project::CodeScanner::default();
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let code = scanner.mask_line(line);
        if let Some((pos, _)) = code.match_indices("\\begin{document}").find(|(pos, _)| {
            code.as_bytes()[..*pos]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count()
                % 2
                == 0
        }) {
            return &text[..offset + pos];
        }
        offset += raw.len();
    }
    text
}

/// Traverses `project.main`'s preamble (and `\input`/`\include`/`\import`/`\subimport`/local `.sty`
/// files up to depth 8, sandboxed via `read_project_text`) to check whether `minted` is loaded and
/// whether any `outputdir=` option is already provided (`BD-6`).
fn scan_minted_preamble(project: &Project) -> MintedPreamble {
    let Ok(main_text) = lemmata_env::fs::read_project_text(
        &project.root,
        project.trusted,
        &project.main,
        lemmata_env::fs::TEXT_LIMIT,
    ) else {
        return MintedPreamble::default();
    };
    let main_dir = project
        .main
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut seen = HashSet::new();
    seen.insert(project.main.clone());
    let mut state = MintedPreamble::default();

    fn walk(
        project: &Project,
        text: &str,
        base: &Path,
        main_dir: &Path,
        seen: &mut HashSet<PathBuf>,
        state: &mut MintedPreamble,
        depth: usize,
    ) {
        if depth > 8 {
            return;
        }
        let masked = mask_tex_lines(text);
        let bytes = masked.as_bytes();
        let clean_rel = |p: PathBuf| -> PathBuf {
            p.components()
                .filter(|c| !matches!(c, std::path::Component::CurDir))
                .collect()
        };
        let append_ext = |p: &Path, ext: &str| -> PathBuf {
            let mut s = p.as_os_str().to_os_string();
            s.push(".");
            s.push(ext);
            PathBuf::from(s)
        };
        let read_if_file = |rel: &Path| -> Option<String> {
            lemmata_env::fs::read_project_text(
                &project.root,
                project.trusted,
                rel,
                lemmata_env::fs::TEXT_LIMIT,
            )
            .ok()
        };
        let mut i = 0;
        while let Some(rel_pos) = masked[i..].find('\\') {
            let bs = i + rel_pos;
            let preceding = bytes[..bs]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            if preceding % 2 == 1 {
                i = bs + 1;
                continue;
            }
            let rest = &masked[bs + 1..];
            let name_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
            let name = &rest[..name_len];
            let after = rest[name_len..].trim_start_matches('*');
            i = bs + 1 + name_len;

            match name {
                "documentclass" => {
                    let (opts, after_opts) = match take_balanced(after, '[', ']') {
                        Some((o, r)) => (Some(o), r),
                        None => (None, after),
                    };
                    if opts.is_some_and(options_have_outputdir) {
                        state.has_outputdir = true;
                    }
                    if let Some((cls, _)) = take_balanced(after_opts, '{', '}') {
                        let cls = cls.trim();
                        if !cls.is_empty() {
                            let raw = Path::new(cls);
                            let found = [main_dir.join(raw), raw.to_path_buf()]
                                .into_iter()
                                .map(clean_rel)
                                .find_map(|p| {
                                    let mut cands = Vec::with_capacity(2);
                                    if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("cls"))
                                    {
                                        cands.push(append_ext(&p, "cls"));
                                    }
                                    cands.push(p);
                                    cands
                                        .into_iter()
                                        .find_map(|c| read_if_file(&c).map(|body| (c, body)))
                                });
                            if let Some((child, body)) = found
                                && seen.insert(child.clone())
                            {
                                let next_base =
                                    child.parent().map(Path::to_path_buf).unwrap_or_default();
                                walk(project, &body, &next_base, main_dir, seen, state, depth + 1);
                            }
                        }
                    }
                }
                "tcbuselibrary" => {
                    if let Some((libs, _)) = take_balanced(after, '{', '}')
                        && libs.split(',').any(|l| l.trim() == "minted")
                    {
                        state.loads_minted = true;
                    }
                }
                "PassOptionsToPackage" => {
                    if let Some((opts, after_opts)) = take_balanced(after, '{', '}')
                        && let Some((pkgs, _)) = take_balanced(after_opts, '{', '}')
                        && pkgs.split(',').any(|p| p.trim() == "minted")
                        && options_have_outputdir(opts)
                    {
                        state.has_outputdir = true;
                    }
                }
                "usepackage" | "RequirePackage" => {
                    let (opts, after_opts) = match take_balanced(after, '[', ']') {
                        Some((o, r)) => (Some(o), r),
                        None => (None, after),
                    };
                    if let Some((pkgs, _)) = take_balanced(after_opts, '{', '}') {
                        for pkg in pkgs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            if pkg == "minted" {
                                state.loads_minted = true;
                                if opts.is_some_and(options_have_outputdir) {
                                    state.has_outputdir = true;
                                }
                                continue;
                            }
                            if pkg == "tcolorbox"
                                && opts.is_some_and(|o| {
                                    o.split(',').any(|part| part.trim() == "minted")
                                })
                            {
                                state.loads_minted = true;
                            }
                            let raw = Path::new(pkg);
                            let found = [main_dir.join(raw), raw.to_path_buf()]
                                .into_iter()
                                .map(clean_rel)
                                .find_map(|p| {
                                    let mut cands = Vec::with_capacity(2);
                                    if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("sty"))
                                    {
                                        cands.push(append_ext(&p, "sty"));
                                    }
                                    cands.push(p);
                                    cands
                                        .into_iter()
                                        .find_map(|c| read_if_file(&c).map(|body| (c, body)))
                                });
                            if let Some((child, body)) = found
                                && seen.insert(child.clone())
                            {
                                let next_base =
                                    child.parent().map(Path::to_path_buf).unwrap_or_default();
                                walk(project, &body, &next_base, main_dir, seen, state, depth + 1);
                            }
                        }
                    }
                }
                "input" | "include" | "import" | "subimport" => {
                    let target = if name == "import" || name == "subimport" {
                        take_balanced(after, '{', '}').and_then(|(dir, after_dir)| {
                            take_balanced(after_dir, '{', '}')
                                .map(|(file, _)| format!("{}{}", dir.trim(), file.trim()))
                        })
                    } else {
                        take_balanced(after, '{', '}').map(|(t, _)| t.trim().to_string())
                    };
                    let Some(target) = target.filter(|t| !t.is_empty()) else {
                        continue;
                    };
                    let raw = Path::new(&target);
                    let bases: [&Path; 3] = if name == "subimport" {
                        [base, main_dir, Path::new("")]
                    } else {
                        [main_dir, Path::new(""), base]
                    };
                    let found = bases
                        .into_iter()
                        .map(|b| clean_rel(b.join(raw)))
                        .find_map(|p| {
                            let mut cands = Vec::with_capacity(2);
                            if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("tex")) {
                                cands.push(append_ext(&p, "tex"));
                            }
                            cands.push(p);
                            cands
                                .into_iter()
                                .find_map(|c| read_if_file(&c).map(|body| (c, body)))
                        });
                    if let Some((child, body)) = found
                        && seen.insert(child.clone())
                    {
                        let next_base = child.parent().map(Path::to_path_buf).unwrap_or_default();
                        walk(project, &body, &next_base, main_dir, seen, state, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    walk(
        project,
        preamble_slice_or_all(&main_text),
        &main_dir,
        &main_dir,
        &mut seen,
        &mut state,
        0,
    );
    state
}

/// The main file as a command-line argument. A file named `-shell-escape.tex` would be read as
/// an option (past `-norc`), `&x.tex` as a format and `\x.tex` as TeX code: `./` keeps each a file.
pub(crate) fn main_arg(main: &Path) -> OsString {
    let mut arg = OsString::new();
    if main.to_string_lossy().starts_with(['-', '&', '\\']) {
        arg.push("./");
    }
    arg.push(main);
    arg
}

/// The user's own latexmk rc files, where latexmk looks for them.
fn user_rcs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    home.into_iter()
        .flat_map(|h| {
            [
                h.join(".latexmkrc"),
                h.join(".config").join("latexmk").join("latexmkrc"),
            ]
        })
        .collect()
}

/// Builds the project. Sending on `cancel` (or dropping the sender) stops the
/// build and everything latexmk started.
pub async fn build(
    project: &Project,
    opts: &BuildOptions<'_>,
    cancel: oneshot::Receiver<()>,
) -> Result<Outcome, Error> {
    build_with(project, opts, cancel, false, false).await
}

/// Checks whether build artifacts survived cancellation cleanly (`BD-3`): `main.aux` is a
/// non-empty regular file and either `<stem>.pdf` is valid or (`direct_build` renamed it to
/// `<stem>.last-good.pdf` before TeX opened a new PDF and `<stem>.pdf` was never truncated).
#[cfg(test)]
pub(crate) fn cancel_artifacts_intact(project: &Project) -> bool {
    cancel_artifacts_intact_paths(
        &out_file(project, "aux"),
        &project.pdf_path(),
        &last_good_pdf_path(project),
    )
}

fn cancel_artifacts_intact_paths(aux: &Path, pdf: &Path, last_good: &Path) -> bool {
    let aux_ok = std::fs::metadata(aux).is_ok_and(|m| m.is_file() && m.len() > 0);
    if !aux_ok {
        return false;
    }
    is_valid_pdf(pdf) || (!pdf.exists() && is_valid_pdf(last_good))
}

/// RAII marker for `.lemmata-running` (`BD-3`): replaces premature deletion of `OK_STAMP` before
/// spawn so clean cancellations preserve warm-build eligibility when `main.aux` and the PDF
/// remain intact.
pub(crate) struct RunningGuard {
    running_stamp: PathBuf,
    ok_stamp: PathBuf,
    partial_stamp: PathBuf,
    aux_path: PathBuf,
    pdf_path: PathBuf,
    last_good_pdf: PathBuf,
    prior_ok: bool,
    prior_partial: bool,
    done: bool,
}

impl RunningGuard {
    pub(crate) fn enter(project: &Project) -> Self {
        let outdir = project.outdir_abs();
        let running_stamp = outdir.join(RUNNING_STAMP);
        let ok_stamp = outdir.join(OK_STAMP);
        let partial_stamp = outdir.join(PARTIAL_STAMP);
        let aux_path = out_file(project, "aux");
        let pdf_path = project.pdf_path();
        let last_good_pdf = last_good_pdf_path(project);
        let had_crashed = running_stamp.exists();
        let prior_ok = !had_crashed
            && read_stamp(&ok_stamp).is_some_and(|s| s == project.main.to_string_lossy());
        let prior_partial = !had_crashed
            && !prior_ok
            && read_stamp(&partial_stamp).is_some_and(|s| s == project.main.to_string_lossy());
        if !prior_ok {
            let _ = std::fs::remove_file(out_file(project, "fdb_latexmk"));
            if had_crashed {
                let _ = std::fs::remove_file(&ok_stamp);
                let _ = std::fs::remove_file(&partial_stamp);
            }
        }
        let _ = write_build_file(&running_stamp, project.main.to_string_lossy().as_bytes());
        Self {
            running_stamp,
            ok_stamp,
            partial_stamp,
            aux_path,
            pdf_path,
            last_good_pdf,
            prior_ok,
            prior_partial,
            done: false,
        }
    }

    pub(crate) fn prior_ok(&self) -> bool {
        self.prior_ok
    }

    /// The last build failed but still wrote a valid PDF (`finish_partial`): its aux files came
    /// from complete passes, so the next build can go direct too.
    pub(crate) fn prior_partial(&self) -> bool {
        self.prior_partial
    }

    pub(crate) fn finish_success(mut self) {
        self.done = true;
        let _ = std::fs::remove_file(&self.running_stamp);
        let _ = std::fs::remove_file(&self.partial_stamp);
    }

    pub(crate) fn finish_failed(mut self) {
        self.done = true;
        let _ = std::fs::remove_file(&self.running_stamp);
        let _ = std::fs::remove_file(&self.ok_stamp);
        let _ = std::fs::remove_file(&self.partial_stamp);
    }

    /// Failed with errors, but nonstop mode wrote a valid PDF.
    pub(crate) fn finish_partial(mut self, main: &str) {
        self.done = true;
        let _ = std::fs::remove_file(&self.running_stamp);
        let _ = std::fs::remove_file(&self.ok_stamp);
        let _ = write_build_file(&self.partial_stamp, main.as_bytes());
    }

    pub(crate) fn finish_cancelled(mut self) {
        self.done = true;
        let _ = std::fs::remove_file(&self.running_stamp);
        if !cancel_artifacts_intact_paths(&self.aux_path, &self.pdf_path, &self.last_good_pdf) {
            let _ = std::fs::remove_file(&self.ok_stamp);
            let _ = std::fs::remove_file(&self.partial_stamp);
        }
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.running_stamp);
            if !cancel_artifacts_intact_paths(&self.aux_path, &self.pdf_path, &self.last_good_pdf) {
                let _ = std::fs::remove_file(&self.ok_stamp);
                let _ = std::fs::remove_file(&self.partial_stamp);
            }
        }
    }
}

/// Like `build`. With `skip_latexmk` (set after an earlier build reported
/// `latexmk_failed`) the engine is run directly at once, when it can be.
pub async fn build_with(
    project: &Project,
    opts: &BuildOptions<'_>,
    cancel: oneshot::Receiver<()>,
    skip_latexmk: bool,
    // Build even when no project file changed (an explicit Recompile).
    force: bool,
) -> Result<Outcome, Error> {
    STEPS
        .scope(std::cell::RefCell::new(Vec::new()), async {
            let mut res = with_memo(build_steps(project, opts, cancel, skip_latexmk, force)).await;
            if let Ok(o) = &mut res {
                o.profile.steps = STEPS.with(|s| s.take());
            }
            res
        })
        .await
}

/// Why a build did or didn't start from the precompiled preamble (`Profile::preamble`).
fn preamble_note(
    used: bool,
    warm: bool,
    after_errors: bool,
    force: bool,
    project: &Project,
    miktex: bool,
) -> &'static str {
    if used {
        "precompiled"
    } else if force {
        "explicit recompile"
    } else if !warm {
        "cold build"
    } else if after_errors {
        "last build had errors"
    } else {
        format::refusal(project, miktex).unwrap_or("not ready yet")
    }
}

async fn build_steps(
    project: &Project,
    opts: &BuildOptions<'_>,
    cancel: oneshot::Receiver<()>,
    skip_latexmk: bool,
    force: bool,
) -> Result<Outcome, Error> {
    let engine = tool(opts, project.config.engine.binary());
    let has_latexmk = opts.latexmk.is_file();
    let can_go_direct = engine.is_some();
    if !has_latexmk && !can_go_direct {
        return Err(Error::NoLatexmk);
    }
    // Capture whether the project requested shell escape BEFORE `restrict()` strips it (`BD-6`),
    // so restricted builds always explain why shell escape is off.
    let had_shell_escape = !project.trusted && project.config.shell_escape;
    let restricted = restrict(project);
    let project = restricted.as_ref().unwrap_or(project);
    refuse_unsafe(project)?;
    let started = Instant::now();
    // What the build reads, once (off the async worker threads): for "nothing changed" and for the stamp it leaves.
    let project_for_hash = project.clone();
    let (tree, files) = tokio::task::spawn_blocking(move || {
        let tree = lemmata_project::tree_with_trust(
            &project_for_hash.root,
            &project_for_hash.config.outdir,
            project_for_hash.trusted,
        );
        let files = files_hash_with_tree(&project_for_hash, &tree);
        (tree, files)
    })
    .await
    .map_err(|e| Error::SpawnTool("latexmk".into(), std::io::Error::other(e.to_string())))?;
    // Nothing changed since the last good build: no TeX run at all, just its result again.
    if !force
        && let Some(o) = cached_outcome_with(
            project,
            started,
            &tree,
            &files,
            opts.installer,
            had_shell_escape,
            false,
        )
    {
        return Ok(o);
    }
    let started_at = SystemTime::now();
    // The PDF as it was before this build: with the mtime slack, an old one can look fresh.
    let pdf_before = file_signature(&project.pdf_path());
    // Folder preparation, stamp reads and key hashing touch the disk: keep them off the async workers.
    {
        let (p, t) = (project.clone(), tree.clone());
        let _ = tokio::task::spawn_blocking(move || prepare_outdir_with_tree(&p, &t)).await;
    }
    // With the slack in written_since, last build's log would look fresh; no log is the signal that latexmk never ran TeX.
    let _ = std::fs::remove_file(project.log_path());

    // latexmk's own output is the only explanation when it dies before TeX
    // writes a log (no Perl, a MiKTeX prompt), so keep it in a file.
    let output_path = project.outdir_abs().join("latexmk-output.txt");
    let limit = time_limit(project);
    let deadline = started + limit;
    let mut cancel = cancel;
    // latexmk runs the project's latexmkrc and builds shell command lines from file names. A
    // project the user hasn't trusted, one whose names a shell would act on, or a setup without
    // latexmk gets the engine run directly instead, with its arguments passed as they are.
    let no_latexmk = !has_latexmk
        || !project.trusted
        || lemmata_project::shell_unsafe(&project.main.to_string_lossy())
        || lemmata_project::shell_unsafe(&project.config.outdir);
    if no_latexmk && !can_go_direct {
        return Err(Error::SpawnTool(
            project.config.engine.binary().into(),
            std::io::Error::other("not found"),
        ));
    }
    // BUG-046: treat `skip_latexmk && can_go_direct` like `no_latexmk` for warm & fmt eligibility.
    let direct_only = no_latexmk || (skip_latexmk && can_go_direct);
    // Like latexmk's -f: past errors to the most complete PDF, unless the project asks to stop.
    let keep_going = direct_only && !project.config.stop_on_error;
    // Check warm eligibility BEFORE writing `.lemmata-running` so a leftover `.lemmata-running`
    // from an earlier hard crash disables warm builds while our own marker does not.
    let warm_candidate = can_go_direct && {
        let (p, t) = (project.clone(), tree.clone());
        tokio::task::spawn_blocking(move || warm_ok_with_tree(&p, &t))
            .await
            .unwrap_or(false)
    };
    // Write transient `.lemmata-running` instead of deleting `OK_STAMP` before spawn (`BD-3`).
    let running_guard = {
        let p = project.clone();
        tokio::task::spawn_blocking(move || RunningGuard::enter(&p))
            .await
            .map_err(|e| Error::SpawnTool("latexmk".into(), std::io::Error::other(e.to_string())))?
    };
    let prior_ok = running_guard.prior_ok();
    if !prior_ok {
        // Any existing `<stem>.pdf` / `.synctex.gz` did not come from a clean build (e.g. came
        // from `PartialWithErrors` or an earlier failure). Clear it before spawning so a fatal
        // non-truncating failure cannot falsely pass `written_since` within `MTIME_SLACK` or
        // shadow `<stem>.last-good.*` (`BD-9`).
        remove_stale_primary_outputs(project);
    }
    // After a build with errors that still wrote a PDF the next one goes direct too, without the
    // precompiled preamble: a failure with it would cost a second run to clear it.
    let warm = warm_candidate && (prior_ok || running_guard.prior_partial());
    // A warm rebuild can start from the precompiled preamble; an explicit Recompile never does.
    let fmt = match &engine {
        Some(e) if warm && prior_ok && !force && format::eligible(project, opts.miktex) => {
            format::usable_with_tree(project, e, &tree)
        }
        _ => None,
    };
    let preamble = preamble_note(fmt.is_some(), warm, !prior_ok, force, project, opts.miktex);
    let mut backed_up = false;
    // On skipping, the earlier failure's output file stays to explain the note below.
    let mut status = Status::Failed;
    let mut direct_log: Option<String> = None;
    let mut needs_latexmk = false;
    let mut ran_latexmk = false;
    if warm {
        if prior_ok && !backed_up {
            preserve_last_good_rename(project);
            backed_up = true;
        }
        match direct_build(
            project,
            opts,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
            fmt.as_deref(),
            // Warm builds exclude what only latexmk handles (latexmkrc, custom indexes), so they
            // keep going past errors themselves, as latexmk -f would.
            !project.config.stop_on_error,
            &tree,
            !direct_only,
        )
        .await
        {
            Ok(res) => {
                status = res.status;
                direct_log = res.log;
                needs_latexmk = res.needs_latexmk;
            }
            // The engine could not start: latexmk can still run it (and say why not).
            Err(_) if has_latexmk => needs_latexmk = true,
            Err(_) => {}
        }
    }
    let fmt_failed = fmt.is_some() && status == Status::Failed && !needs_latexmk;
    if fmt_failed {
        // Its errors could be the format's own: only a build without it gets to report them.
        let _ = std::fs::remove_file(project.log_path());
        direct_log = None;
    }
    // A failed warm build already went on past its errors; only one that started from the
    // precompiled preamble runs again without it, in case the errors are the format's.
    let settled = warm && !needs_latexmk && (status != Status::Failed || !fmt_failed);
    let mut fell_back = false;
    if !settled && (no_latexmk || (fmt_failed && can_go_direct)) {
        if prior_ok && !backed_up {
            preserve_last_good_rename(project);
        }
        let res = direct_build(
            project,
            opts,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
            None,
            // Without latexmk, or after the format failed in a warm build: on past errors.
            !project.config.stop_on_error,
            &tree,
            false,
        )
        .await?;
        status = res.status;
        direct_log = res.log;
    } else if !settled && skip_latexmk && can_go_direct {
        if prior_ok && !backed_up {
            preserve_last_good_rename(project);
        }
        let res = direct_build(
            project,
            opts,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
            None,
            keep_going,
            &tree,
            false,
        )
        .await?;
        status = res.status;
        direct_log = res.log;
        // Cold direct build under `skip_latexmk` preserves the one-time fallback note without
        // spamming it on subsequent warm rebuilds (`BUG-046`).
        fell_back = !warm;
    } else if !settled {
        direct_log = None;
        ran_latexmk = true;
        // Clear any log left by a failed warm direct_build pass so `log_fresh` reflects only
        // whether latexmk itself managed to invoke TeX.
        let _ = std::fs::remove_file(project.log_path());
        if prior_ok && !backed_up {
            preserve_last_good_copy(project);
        }
        unlink_if_symlink(&output_path);
        let (out, err) =
            match std::fs::File::create(&output_path).and_then(|f| f.try_clone().map(|g| (f, g))) {
                Ok((f, g)) => (Stdio::from(f), Stdio::from(g)),
                Err(_) => (Stdio::null(), Stdio::null()),
            };
        let mut cmd = Command::new(opts.latexmk);
        cmd.args(latexmk_args(project, opts.miktex))
            .current_dir(&project.root)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        set_path(&mut cmd, opts);
        set_tex_env(&mut cmd, project);
        status = match run_step(
            cmd,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
        )
        .await
        {
            Ok(s) => s.ok_or_else(|| {
                Error::SpawnTool("latexmk".into(), std::io::Error::other("could not start"))
            })?,
            // Blocked from starting (a Windows policy): the direct build below can still work.
            Err(Error::SpawnTool(_, e)) if can_go_direct => {
                let _ = std::fs::write(&output_path, e.to_string());
                Status::Failed
            }
            Err(e) => {
                running_guard.finish_failed();
                return Err(e);
            }
        };
    }

    // latexmk can fail to start at all (Perl missing, or blocked by a Windows
    // application control policy) and then writes no log. Rather than give up,
    // run the engine ourselves: the same passes, without latexmk.
    let log_fresh = written_since(&project.log_path(), started_at);
    if !direct_only && status == Status::Failed && !log_fresh && can_go_direct {
        match direct_build(
            project,
            opts,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
            None,
            !project.config.stop_on_error,
            &tree,
            false,
        )
        .await
        {
            Ok(res) => {
                status = res.status;
                direct_log = res.log;
                fell_back = true;
                ran_latexmk = false;
            }
            Err(e) => eprintln!("lemmata: building without latexmk failed too: {e}"),
        }
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    if status == Status::Cancelled {
        running_guard.finish_cancelled();
        let last_good = last_good_pdf(project);
        let last_st = last_good.as_ref().and_then(|_| last_good_synctex(project));
        let freshness = if last_good.is_some() {
            PdfFreshness::Stale
        } else {
            PdfFreshness::None
        };
        return Ok(Outcome {
            status,
            duration_ms,
            pdf: None,
            pdf_freshness: freshness,
            last_good_pdf: last_good,
            last_good_synctex: last_st,
            diagnostics: Vec::new(),
            latexmk_failed: false,
            profile: Profile {
                steps: Vec::new(),
                preamble: Some(preamble),
            },
        });
    }
    if status == Status::Timeout {
        running_guard.finish_failed();
        let mut d = read_log_with(project, None, Some(started_at));
        d.insert(
            0,
            Diagnostic {
                severity: lemmata_log::Severity::Error,
                kind: lemmata_log::Kind::Other,
                file: None,
                line: None,
                message: format!(
                    "The build took longer than {} seconds and was stopped.",
                    limit.as_secs()
                ),
                hint: Some(
                    "Try Fast mode in the Recompile menu, or look for an endless loop in a macro. You can change the limit with timeout_secs in lemmata.toml.".into(),
                ),
                fix: None,
                secondary: false,
            },
        );
        let last_good = last_good_pdf(project);
        let last_st = last_good.as_ref().and_then(|_| last_good_synctex(project));
        let freshness = if last_good.is_some() {
            remove_stale_primary_outputs(project);
            PdfFreshness::Stale
        } else {
            PdfFreshness::None
        };
        return Ok(Outcome {
            status,
            duration_ms,
            pdf: None,
            pdf_freshness: freshness,
            last_good_pdf: last_good,
            last_good_synctex: last_st,
            diagnostics: d,
            latexmk_failed: false,
            profile: Profile {
                steps: Vec::new(),
                preamble: Some(preamble),
            },
        });
    }

    let pdf = project.pdf_path();
    let fresh = written_since(&pdf, started_at) && file_signature(&pdf) != pdf_before;
    let mut diagnostics = read_log_with(project, direct_log, Some(started_at));
    post_process_off_thread(
        project,
        &mut diagnostics,
        started_at,
        &tree,
        opts.installer,
        had_shell_escape,
    )
    .await;

    if fell_back {
        let tail = tail_of(
            &String::from_utf8_lossy(&read_tail(&output_path, 16_000)),
            4000,
        );
        let mut note = lemmata_log::launcher::launcher_failure(&tail);
        note.severity = lemmata_log::Severity::Info;
        note.message = format!(
            "latexmk could not run, so Lemmata built with {} directly. {}",
            project.config.engine.binary(),
            note.message
        );
        diagnostics.push(note);
    }

    // Failed without a single error in the log: latexmk never got to TeX.
    if status == Status::Failed
        && !diagnostics
            .iter()
            .any(|d| d.severity == lemmata_log::Severity::Error)
    {
        let tail = tail_of(
            &String::from_utf8_lossy(&read_tail(&output_path, 16_000)),
            4000,
        );
        diagnostics.insert(0, lemmata_log::launcher::launcher_failure(&tail));
    }

    let pdf_valid = is_valid_pdf(&pdf);
    let (out_pdf, pdf_freshness) = if status == Status::Success && fresh && pdf_valid {
        running_guard.finish_success();
        preserve_last_good_copy(project);
        {
            let (p, f, t) = (project.clone(), files.clone(), tree.clone());
            let _ = tokio::task::spawn_blocking(move || {
                mark_ok_with_tree(&p, started_at, &f, &t, ran_latexmk)
            })
            .await;
        }
        if fmt_failed {
            format::reject(project);
        }
        if let Some(e) = engine
            && format::eligible(project, opts.miktex)
        {
            let (p, path, t) = (project.clone(), path_env(opts), tree.clone());
            let _ =
                tokio::task::spawn_blocking(move || format::spawn_with_tree(p, e, path, limit, &t))
                    .await;
        }
        (Some(pdf), PdfFreshness::Fresh)
    } else if status == Status::Failed && fresh && pdf_valid {
        running_guard.finish_partial(&project.main.to_string_lossy());
        (Some(pdf), PdfFreshness::PartialWithErrors)
    } else {
        running_guard.finish_failed();
        let freshness = if last_good_pdf(project).is_some() {
            if status != Status::Success || !pdf_valid {
                remove_stale_primary_outputs(project);
            }
            PdfFreshness::Stale
        } else {
            PdfFreshness::None
        };
        (None, freshness)
    };

    let last_good = last_good_pdf(project);
    let last_st = last_good.as_ref().and_then(|_| last_good_synctex(project));
    Ok(Outcome {
        status,
        duration_ms,
        pdf: out_pdf,
        pdf_freshness,
        last_good_pdf: last_good,
        last_good_synctex: last_st,
        diagnostics,
        latexmk_failed: fell_back,
        profile: Profile {
            steps: Vec::new(),
            preamble: Some(preamble),
        },
    })
}

/// A project the user hasn't trusted never gets shell escape, whatever its lemmata.toml asks
/// for. Returns the changed copy when there is something to change.
pub(crate) fn restrict(project: &Project) -> Option<Project> {
    (!project.trusted && project.config.shell_escape).then(|| {
        let mut p = project.clone();
        p.config.shell_escape = false;
        p
    })
}

/// Whether `main` contains characters TeX interprets inside `\input{...}` (`{`, `}`, `%`, `#`,
/// `~`, or `\`), which could inject TeX code or break `\input{<main>}` under `draft`/`include_only`.
pub(crate) fn main_has_tex_active_chars(main: &Path) -> bool {
    main.components().any(|c| match c {
        std::path::Component::Normal(s) => s
            .to_string_lossy()
            .contains(['{', '}', '%', '#', '~', '\\']),
        _ => false,
    })
}

/// Refuses a project whose main file name holds control characters (or TeX-active characters when
/// `draft`/`include_only` injects a `pretex` wrapper), or whose build folder (or a folder on the
/// way to it) is invalid or links out of the project: the build would write where the link points.
pub(crate) fn refuse_unsafe(project: &Project) -> Result<(), Error> {
    if project.main.to_string_lossy().chars().any(char::is_control) {
        return Err(Error::Refused(
            "The main file's name holds control characters. Rename it to build the project.".into(),
        ));
    }
    if !pretex(project).is_empty() && main_has_tex_active_chars(&project.main) {
        return Err(Error::Refused(
            "The main file's name contains TeX-active characters ({, }, %, #, ~, or \\), which cannot be used with Fast (draft) mode or chapter filtering (\\includeonly). Rename the file, or turn off Fast mode and chapter filtering.".into(),
        ));
    }
    if outdir_leaves_project(project) {
        return Err(Error::Refused(format!(
            "The build folder {} links to somewhere outside the project, so nothing is built there. Remove the link.",
            project.config.outdir
        )));
    }
    Ok(())
}

pub(crate) fn outdir_leaves_project(project: &Project) -> bool {
    if !lemmata_project::valid_outdir(&project.config.outdir) {
        return true;
    }
    let Ok(root) = lemmata_project::canonical(&project.root) else {
        return true;
    };
    let mut p = project.root.clone();
    for c in Path::new(&project.config.outdir).components() {
        if matches!(c, std::path::Component::CurDir) {
            continue;
        }
        p.push(c);
        match lemmata_project::canonical(&p) {
            Ok(real) if !real.starts_with(&root) || real == root => return true,
            Ok(_) => {}
            // A link to nowhere: creating the folder would follow it.
            Err(_) if p.symlink_metadata().is_ok() => return true,
            // Not there yet: prepare_outdir makes it inside the project.
            Err(_) => break,
        }
    }
    false
}

fn has_project_latexmkrc(project: &Project) -> bool {
    let mut cfg = project.config.clone();
    cfg.shell_escape = false;
    lemmata_project::runs_programs(&project.root, &cfg)
}

/// What a build of a project the user hasn't trusted leaves out, said once per build.
fn restricted_notes(project: &Project, had_shell_escape: bool) -> Vec<Diagnostic> {
    let note = |message: &str| Diagnostic {
        severity: lemmata_log::Severity::Info,
        kind: lemmata_log::Kind::Other,
        file: None,
        line: None,
        message: message.into(),
        hint: Some("Trust the project in its settings if you know where it comes from.".into()),
        fix: None,
        secondary: false,
    };
    let mut notes = Vec::new();
    if had_shell_escape {
        notes.push(note(
            "This project asks for shell escape, which can run external programs, so restricted builds keep it turned off.",
        ));
    }
    if has_project_latexmkrc(project) {
        notes.push(note(
            "This project has a latexmkrc, which can run programs, so restricted builds leave it out.",
        ));
    }
    let index = std::fs::read_dir(project.outdir_abs()).is_ok_and(|d| {
        d.flatten().any(|e| {
            e.path()
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| ["idx", "glo", "nlo", "acn"].contains(&x))
        })
    });
    if index {
        notes.push(note(
            "This document makes an index or glossary. Restricted builds don't run the tools that sort them.",
        ));
    }
    notes
}

fn format_did_you_mean(suggestions: &[&str]) -> String {
    let shown: Vec<String> = suggestions
        .iter()
        .take(3)
        .map(|s| format!("`{s}`"))
        .collect();
    match shown.as_slice() {
        [] => String::new(),
        [a] => format!("Did you mean {a}?"),
        [a, b] => format!("Did you mean {a} or {b}?"),
        [a, b, c, ..] => format!("Did you mean {a}, {b}, or {c}?"),
    }
}

/// Runs shared diagnostic post-processing (`.blg` merge, outdir stripping, `pkgmap` install fix
/// or `suggest_similar` typo hints, Tectonic bundle hints, `restricted_notes`, and cascade
/// collapsing). Shared by `build_with`, `tectonic::build`, and `cached_outcome_with` (`BUG-046`).
pub(crate) fn post_process_diagnostics(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    started_at: SystemTime,
    tree: &[lemmata_project::Entry],
    installer: Option<lemmata_pkgmap::Installer<'_>>,
    had_shell_escape: bool,
    tectonic: bool,
) {
    merge_blg_with_tree(project, diagnostics, started_at, tree);
    finalize_diagnostics(project, diagnostics, installer, had_shell_escape, tectonic);
}

/// [`post_process_diagnostics`] with the `.blg` merge, which reads files, on the blocking pool.
async fn post_process_off_thread(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    started_at: SystemTime,
    tree: &[lemmata_project::Entry],
    installer: Option<lemmata_pkgmap::Installer<'_>>,
    had_shell_escape: bool,
) {
    let (p, t, mut d) = (project.clone(), tree.to_vec(), std::mem::take(diagnostics));
    d = tokio::task::spawn_blocking(move || {
        merge_blg_with_tree(&p, &mut d, started_at, &t);
        d
    })
    .await
    .unwrap_or_default();
    finalize_diagnostics(project, &mut d, installer, had_shell_escape, false);
    *diagnostics = d;
}

/// Runs diagnostic refinement after `.blg` merging (and any engine-specific stderr diagnostics):
/// strips build-folder paths, attaches `pkgmap` fixes or `suggest_similar` typo hints, applies
/// Tectonic bundle hints, appends untrusted `restricted_notes`, and collapses cascade errors.
pub(crate) fn finalize_diagnostics(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    installer: Option<lemmata_pkgmap::Installer<'_>>,
    had_shell_escape: bool,
    tectonic: bool,
) {
    // Files in the build folder (.bbl, .aux) aren't something the user can edit.
    let norm_rel = |s: &str| {
        let mut norm = s.replace('\\', "/");
        while let Some(rest) = norm.strip_prefix("./") {
            norm = rest.to_string();
        }
        norm
    };
    let outdir = norm_rel(&project.config.outdir)
        .trim_end_matches('/')
        .to_string();
    for d in diagnostics.iter_mut() {
        if d.file.as_deref().is_some_and(|f| {
            let nf = norm_rel(f);
            !outdir.is_empty()
                && (nf == outdir || nf.strip_prefix(&outdir).is_some_and(|r| r.starts_with('/')))
        }) {
            d.file = None;
            d.line = None;
        }
        if let lemmata_log::Kind::MissingFile { name } = &d.kind {
            if lemmata_pkgmap::lookup(name).is_some() {
                if !tectonic
                    && let Some(installer) = installer
                    && let Some(f) = lemmata_pkgmap::fix_for(name, installer)
                {
                    d.fix = Some(lemmata_log::Fix {
                        explanation: f.explanation,
                        command: f.command,
                        package: None,
                        action: None,
                    });
                }
            } else {
                let similar = lemmata_pkgmap::suggest_similar(name);
                if !similar.is_empty() {
                    d.hint = Some(format!(
                        "{} Check the spelling of `{name}`.",
                        format_did_you_mean(&similar)
                    ));
                }
            }
        }
    }
    if tectonic {
        crate::tectonic::refine_tectonic_diagnostics(diagnostics);
    }
    if !project.trusted {
        diagnostics.extend(restricted_notes(project, had_shell_escape));
    }
    lemmata_log::mark_cascades(diagnostics);
}

/// The result of the last good build again, when nothing changed since; `tree` and `files`
/// (its `files_hash_with_tree`) are what this build reads.
pub(crate) fn cached_outcome_with(
    project: &Project,
    started: Instant,
    tree: &[lemmata_project::Entry],
    files: &str,
    installer: Option<lemmata_pkgmap::Installer<'_>>,
    had_shell_escape: bool,
    tectonic: bool,
) -> Option<Outcome> {
    if !up_to_date_hashed(project, tree, files) {
        return None;
    }
    let stamp_time = std::fs::metadata(project.outdir_abs().join(OK_STAMP))
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut diagnostics = read_log(project);
    post_process_diagnostics(
        project,
        &mut diagnostics,
        stamp_time,
        tree,
        installer,
        had_shell_escape,
        tectonic,
    );
    let last_good = last_good_pdf(project);
    let last_st = last_good.as_ref().and_then(|_| last_good_synctex(project));
    Some(Outcome {
        status: Status::Success,
        duration_ms: started.elapsed().as_millis() as u64,
        pdf: None,
        pdf_freshness: PdfFreshness::Fresh,
        last_good_pdf: last_good,
        last_good_synctex: last_st,
        diagnostics,
        latexmk_failed: false,
        profile: Default::default(),
    })
}

/// The bibliography tool's own log explains what the main log can't.
#[cfg(test)]
pub(crate) fn merge_blg(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    started_at: SystemTime,
) {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    merge_blg_with_tree(project, diagnostics, started_at, &tree);
}

pub(crate) fn merge_blg_with_tree(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    started_at: SystemTime,
    tree: &[lemmata_project::Entry],
) {
    let blg_path = out_file(project, "blg");
    // The tool is rightly skipped when its input is unchanged: its log from the last run still holds.
    let resolved = resolve_bib_backend(project);
    let expected_fp = match resolved {
        ResolvedBib::Biber => bib_fingerprint_with_tree(project, true, tree),
        ResolvedBib::Bibtex => bib_fingerprint_with_tree(project, false, tree),
        ResolvedBib::None => None,
    };
    let blg_ok = written_since(&blg_path, started_at)
        || (blg_path.is_file()
            && expected_fp.is_some_and(|fp| {
                read_stamp(&out_file(project, "lemmata-bib")).is_some_and(|s| s == fp)
            }));
    if blg_ok && let Ok(bytes) = lemmata_env::fs::read(&blg_path) {
        for d in lemmata_log::parse_blg(&String::from_utf8_lossy(&bytes)) {
            // A missing key is already reported from the main log.
            let known = matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. })
                && diagnostics.iter().any(|x| x.kind == d.kind);
            if !known {
                diagnostics.push(d);
            }
        }
    } else if diagnostics
        .iter()
        .any(|d| matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. }))
    {
        for d in diagnostics.iter_mut() {
            if matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. }) {
                d.hint = Some("The bibliography tool did not run, most often because a .bib file named in \\addbibresource{} or \\bibliography{} is missing from the project. Also check that biber (or bibtex) is installed.".into());
            }
        }
    }
}

/// Where TeX and its helpers write `ext` output for the main file. They put it
/// flat in the build folder, so `src/main.tex` gives `main.ext`, not `src/main.ext`.
pub(crate) fn out_file(project: &Project, ext: &str) -> PathBuf {
    let stem = project.main.file_stem().unwrap_or_default();
    let mut name = stem.to_os_string();
    name.push(".");
    name.push(ext);
    project.outdir_abs().join(name)
}

/// The time a build may take: `timeout_secs`, where 0 (no limit, a day) is only for projects the
/// user trusts; a downloaded project can't make a runaway build fill the disk for a day.
/// How long a build may run. A day at most (0 asks for no limit); a project the user hasn't
/// trusted gets at most the default, whatever its lemmata.toml says.
pub(crate) fn time_limit(project: &Project) -> Duration {
    const DAY: u64 = 60 * 60 * 24;
    let default = lemmata_project::DEFAULT_TIMEOUT_SECS;
    Duration::from_secs(match project.config.timeout_secs {
        0 if project.trusted => DAY,
        n if project.trusted => n.min(DAY),
        0 => default,
        n => n.min(default),
    })
}

/// Logs bigger than this are read as their first and last half: a runaway document can write
/// gigabytes, and errors sit near the start or the end.
pub(crate) const LOG_CAP: u64 = 32 << 20;

/// A small text file in the build folder (a stamp), read only if it is a regular file within the
/// project text limit: the build folder's contents come from the project.
fn read_stamp(path: &Path) -> Option<String> {
    lemmata_env::fs::read_to_string(path).ok()
}

/// Opens `path` and validates on the opened descriptor that it is a regular file (preventing
/// pre-open `stat` TOCTOU races and rejecting FIFOs/devices without blocking on Unix).
fn open_regular_file(path: &Path) -> Option<(std::fs::File, std::fs::Metadata)> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let f = opts.open(path).ok()?;
    let meta = f.metadata().ok()?;
    meta.is_file().then_some((f, meta))
}

/// A file, or only its first and last `cap / 2` bytes when it is bigger than `cap`.
pub fn read_capped(path: &Path, cap: u64) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let Some((mut f, meta)) = open_regular_file(path) else {
        return Vec::new();
    };
    let len = meta.len();
    let mut out = Vec::new();
    if len <= cap {
        let _ = f.take(cap).read_to_end(&mut out);
        return out;
    }
    let half = cap / 2;
    let _ = (&mut f).take(half).read_to_end(&mut out);
    out.extend_from_slice(b"\n[... the middle of a very long log is left out ...]\n");
    if f.seek(SeekFrom::End(-(half as i64))).is_ok() {
        let _ = f.take(half).read_to_end(&mut out);
    }
    out
}

/// The last `n` bytes of a file.
pub(crate) fn read_tail(path: &Path, n: u64) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let Some((mut f, meta)) = open_regular_file(path) else {
        return Vec::new();
    };
    let len = meta.len();
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(n)));
    let mut out = Vec::new();
    let _ = f.take(n).read_to_end(&mut out);
    out
}

/// Normalized `.fls` `INPUT` paths from the current build so `lemmata_log::parse_with_inputs`
/// validates pushed `FileStack` entries instead of getting fooled by stray parens in logs (`BD-7`).
///
/// When `since` is `Some`, ignores stale `.fls` files written before that build started so an
/// earlier build's file list never masks newly added `.tex` files after an early failure/timeout.
pub(crate) fn fls_inputs_since(
    project: &Project,
    since: Option<SystemTime>,
) -> Option<HashSet<String>> {
    // Tectonic does not write `.fls` files; any leftover `.fls` belongs to another engine.
    if project.config.engine == lemmata_project::Engine::Tectonic {
        return None;
    }
    let fls_path = out_file(project, "fls");
    if let Some(started) = since
        && !written_since(&fls_path, started)
    {
        return None;
    }
    let bytes = read_capped(&fls_path, LOG_CAP);
    if bytes.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let pwd = text
        .lines()
        .find_map(|l| l.strip_prefix("PWD "))
        .map(|s| s.trim().replace('\\', "/"))
        .map(|s| s.trim_end_matches('/').to_string());
    let root_norm = project
        .root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    let mut out = HashSet::new();
    for raw in text.lines().filter_map(|l| l.strip_prefix("INPUT ")) {
        let norm = raw.trim().replace('\\', "/");
        if norm.is_empty() {
            continue;
        }
        if let Some(pwd) = &pwd {
            if let Some(rel) = norm
                .strip_prefix(pwd.as_str())
                .and_then(|r| r.strip_prefix('/'))
            {
                out.insert(rel.to_string());
            } else if !Path::new(&norm).is_absolute() {
                let stripped = norm.trim_start_matches("./");
                if !stripped.is_empty() {
                    out.insert(format!("{pwd}/{stripped}"));
                }
            }
        }
        if !root_norm.is_empty()
            && let Some(rel) = norm
                .strip_prefix(root_norm.as_str())
                .and_then(|r| r.strip_prefix('/'))
        {
            out.insert(rel.to_string());
        }
        out.insert(norm);
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
pub(crate) fn fls_inputs(project: &Project) -> Option<HashSet<String>> {
    fls_inputs_since(project, None)
}

/// The diagnostics in the main log. A run from the precompiled preamble didn't read the preamble,
/// so what it said then comes from the log of the run that made the format.
pub(crate) fn read_log(project: &Project) -> Vec<Diagnostic> {
    read_log_with(project, None, None)
}

fn read_log_with(
    project: &Project,
    cached_log: Option<String>,
    since: Option<SystemTime>,
) -> Vec<Diagnostic> {
    let mut log = cached_log.unwrap_or_else(|| {
        String::from_utf8_lossy(&read_capped(&project.log_path(), LOG_CAP)).into_owned()
    });
    if project.config.engine == lemmata_project::Engine::Tectonic {
        log = crate::tectonic::normalize_log(&log);
    }
    let known = fls_inputs_since(project, since);
    let outdir = project.config.outdir.trim_start_matches("./");
    let mut d = lemmata_log::parse_with_inputs(&log, known.as_ref(), Some(outdir));
    if format::was_used(&log) {
        let mut pre =
            lemmata_log::parse_with_inputs(&format::preamble_log(project), None, Some(outdir));
        pre.retain(|x| !d.contains(x));
        pre.append(&mut d);
        d = pre;
    }
    d
}

/// File times can trail the clock: FAT/exFAT and network shares round them, and
/// Linux stamps them from a coarse clock a few milliseconds behind.
const MTIME_SLACK: Duration = Duration::from_secs(2);

/// Whether `path` was written by a build that began at `started_at`.
pub(crate) fn written_since(path: &Path, started_at: SystemTime) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t + MTIME_SLACK >= started_at)
}

/// Length and time of a file, to tell whether a build actually replaced it: with
/// [`MTIME_SLACK`], `written_since` alone accepts a PDF from before the build.
fn file_signature(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.len(), meta.modified().ok()?))
}

/// Puts the TeX and Perl folders first on PATH (and appends detected helper folders).
fn set_path(cmd: &mut Command, opts: &BuildOptions<'_>) {
    if let Some(p) = path_env(opts) {
        cmd.env("PATH", p);
    }
}

/// Appends detected helper folders (`vendor_perl`, `~/.local/bin`, Python Scripts/framework bins)
/// onto host PATH for tools such as Tectonic that don't have a TeX `bin_dir`.
pub(crate) fn set_helper_path(cmd: &mut Command) {
    let helpers = crate::detect::helper_dirs();
    if !helpers.is_empty()
        && let Some(p) = prepend_paths(&[], &helpers)
    {
        cmd.env("PATH", p);
    }
}

/// PATH with the TeX and Perl folders first, host PATH next, and extra helper folders last.
fn path_env(opts: &BuildOptions<'_>) -> Option<OsString> {
    let mut path_dirs: Vec<&Path> = Vec::new();
    path_dirs.extend(opts.bin_dir);
    path_dirs.extend(opts.perl_dir);
    let helpers = crate::detect::helper_dirs();
    if path_dirs.is_empty() && helpers.is_empty() {
        return None;
    }
    prepend_paths(&path_dirs, &helpers)
}

fn attach_tree_guard(child: &tokio::process::Child) -> Option<lemmata_env::proc::TreeGuard> {
    #[cfg(unix)]
    {
        child.id().map(lemmata_env::proc::TreeGuard::from_pid)
    }
    #[cfg(windows)]
    {
        let h = child.raw_handle()?;
        let job = lemmata_env::proc::JobHandle::new().ok()?;
        // SAFETY: `child` is a live `tokio::process::Child` whose handle remains open until
        // `child` is awaited/dropped.
        unsafe { job.assign_raw(h) }.ok()?;
        Some(lemmata_env::proc::TreeGuard::from_job(job))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = child;
        None
    }
}

/// Runs one command to the end, killing it and its children on timeout or
/// cancel. `None` means it could not be started.
pub(crate) async fn run_step(
    mut cmd: Command,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Option<Status>, Error> {
    // Preserve any custom PATH already prepared by `set_path` so `lemmata_env::host` doesn't
    // overwrite `bin_dir` / `perl_dir` when running inside an AppImage.
    let custom_path = cmd
        .as_std()
        .get_envs()
        .find(|(k, _)| *k == std::ffi::OsStr::new("PATH"))
        .and_then(|(_, v)| v.map(std::ffi::OsStr::to_os_string));
    // Every TeX tool starts here: with the user's environment, not an AppImage's.
    lemmata_env::host(cmd.as_std_mut());
    if let Some(p) = custom_path {
        cmd.env("PATH", p);
    }
    cmd.kill_on_drop(true);
    lemmata_env::proc::isolate(cmd.as_std_mut());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let program = Path::new(cmd.as_std().get_program())
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut child = match lemmata_env::proc::retry_executable_busy(|| cmd.spawn()) {
        Ok(c) => c,
        Err(e) => return Err(Error::SpawnTool(program, e)),
    };
    let mut guard = attach_tree_guard(&child);
    let step_started = Instant::now();
    let deadline = tokio::time::Instant::now() + limit;
    // A dropped sender is not a cancel: only an explicit send stops the step.
    let mut cancel_armed = true;
    let status = loop {
        let cancel_now = &mut *cancel;
        let wait_cancel = async move {
            if cancel_armed {
                cancel_now.await
            } else {
                std::future::pending::<Result<(), oneshot::error::RecvError>>().await
            }
        };
        tokio::select! {
            res = child.wait() => {
                if let Some(g) = guard.as_mut() {
                    g.disarm();
                }
                break match res {
                    Ok(s) if s.success() => Status::Success,
                    _ => Status::Failed,
                };
            }
            _ = tokio::time::sleep_until(deadline) => {
                stop(&mut child, guard.as_mut()).await;
                break Status::Timeout;
            }
            res = wait_cancel => match res {
                Ok(()) => {
                    stop(&mut child, guard.as_mut()).await;
                    break Status::Cancelled;
                }
                Err(_) => cancel_armed = false,
            },
        }
    };
    let ms = step_started.elapsed().as_millis() as u64;
    let name = program.strip_suffix(".exe").unwrap_or(&program).to_owned();
    // Unset outside `build_with` (format making, tests): nothing to record then.
    let _ = STEPS.try_with(|s| s.borrow_mut().push((name, ms)));
    Ok(Some(status))
}

/// A tool by name from one folder, if it is there.
fn in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    Some(dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))).filter(|p| p.is_file())
}

/// The engine must be the one TeX was detected with: from its folder, or from
/// PATH when no folder is known.
fn tool(opts: &BuildOptions<'_>, name: &str) -> Option<PathBuf> {
    match opts.bin_dir {
        Some(dir) => in_dir(dir, name),
        None => which::which(name).ok(),
    }
}

fn helper_with(
    opts: &BuildOptions<'_>,
    name: &str,
    path_lookup: impl Fn(&str) -> Option<PathBuf>,
    helpers: &[PathBuf],
) -> Option<PathBuf> {
    opts.bin_dir
        .and_then(|d| in_dir(d, name))
        .or_else(|| opts.perl_dir.and_then(|d| in_dir(d, name)))
        .or_else(|| path_lookup(name))
        .or_else(|| helpers.iter().find_map(|d| in_dir(d, name)))
}

/// biber, bibtex, makeindex, and makeglossaries can live elsewhere than the engine (Arch puts
/// biber in vendor_perl): the TeX folder, the Perl folder, PATH, then detected helper folders.
fn helper(opts: &BuildOptions<'_>, name: &str) -> Option<PathBuf> {
    let helpers = crate::detect::helper_dirs();
    helper_with(opts, name, |n| which::which(n).ok(), &helpers)
}

fn glossary_tool_with(
    opts: &BuildOptions<'_>,
    path_lookup: impl Fn(&str) -> Option<PathBuf>,
    helpers: &[PathBuf],
) -> Option<PathBuf> {
    helper_with(opts, "makeglossaries-lite", &path_lookup, helpers)
        .or_else(|| helper_with(opts, "makeglossaries", &path_lookup, helpers))
}

const MAX_PASSES: usize = 5;

/// Written into the build folder after a successful build, holding the main
/// file. Its presence means the folder is in a state the direct build can continue from.
pub(crate) const OK_STAMP: &str = ".lemmata-ok";

/// Transient marker written while a build is in progress (`BD-3`), replacing premature deletion
/// of [`OK_STAMP`] before spawn.
pub(crate) const RUNNING_STAMP: &str = ".lemmata-running";

/// Written instead of [`OK_STAMP`] when a build failed but still wrote a valid PDF, so the
/// builds that follow while the error is being fixed can stay direct.
pub(crate) const PARTIAL_STAMP: &str = ".lemmata-partial";

/// Beside `OK_STAMP`: a hash of every project file's path and bytes when the last good build
/// began. Content, not times: an autosave just before a build is in it, an edit during it isn't,
/// and a deleted file or one synced in with an old time still shows.
const FILES_STAMP: &str = ".lemmata-files";

#[cfg(test)]
pub(crate) fn files_hash(project: &Project) -> String {
    files_hash_with_tree(
        project,
        &lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted),
    )
}

fn is_binary_asset(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "pdf"
            | "eps"
            | "svg"
            | "tif"
            | "tiff"
            | "bmp"
            | "webp"
            | "gif"
            | "mp4"
            | "mov"
            | "zip"
            | "gz"
            | "xz"
            | "csv"
            | "dat"
    )
}

/// Deterministic, Rust-version-independent SHA-256 hasher for cache keys persisted to disk (`BUG-193`).
pub(crate) struct StableHasher(ring::digest::Context);

impl StableHasher {
    pub(crate) fn new() -> Self {
        Self(ring::digest::Context::new(&ring::digest::SHA256))
    }

    pub(crate) fn update_u8(&mut self, v: u8) {
        self.0.update(&[v]);
    }

    pub(crate) fn update_bool(&mut self, v: bool) {
        self.update_u8(u8::from(v));
    }

    pub(crate) fn update_u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(crate) fn update_bytes(&mut self, bytes: &[u8]) {
        self.update_u64(bytes.len() as u64);
        self.0.update(bytes);
    }

    pub(crate) fn update_str(&mut self, s: &str) {
        self.update_bytes(s.as_bytes());
    }

    pub(crate) fn update_path(&mut self, p: &Path) {
        self.update_bytes(p.as_os_str().as_encoded_bytes());
    }

    pub(crate) fn update_system_time(&mut self, t: Option<SystemTime>) {
        match t {
            Some(st) => match st.duration_since(std::time::UNIX_EPOCH) {
                Ok(d) => {
                    self.update_u8(1);
                    self.update_u64(d.as_secs());
                    self.0.update(&d.subsec_nanos().to_le_bytes());
                }
                Err(e) => {
                    let d = e.duration();
                    self.update_u8(2);
                    self.update_u64(d.as_secs());
                    self.0.update(&d.subsec_nanos().to_le_bytes());
                }
            },
            None => self.update_u8(0),
        }
    }

    pub(crate) fn update_stat(&mut self, stat: Option<(u64, Option<SystemTime>)>) {
        match stat {
            Some((len, mtime)) => {
                self.update_u8(1);
                self.update_u64(len);
                self.update_system_time(mtime);
            }
            None => self.update_u8(0),
        }
    }

    pub(crate) fn finish_hex(self) -> String {
        use std::fmt::Write;
        let digest = self.0.finish();
        let mut out = String::with_capacity(digest.as_ref().len() * 2);
        for b in digest.as_ref() {
            let _ = write!(out, "{b:02x}");
        }
        out
    }
}

/// A file version: size, mtime, and on Unix ctime, which a rewrite bumps even when a tool
/// restores the mtime.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileVersion {
    len: u64,
    mtime: Option<SystemTime>,
    #[cfg(unix)]
    ctime: (i64, i64),
}

impl FileVersion {
    fn of(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: meta.len(),
                mtime: meta.modified().ok(),
                ctime: (meta.ctime(), meta.ctime_nsec()),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: meta.len(),
                mtime: meta.modified().ok(),
            }
        }
    }

    /// Whether a rewrite would have moved its times even on a filesystem with coarse
    /// timestamps: only then may a cached digest for this version be reused. A file written a
    /// moment ago can be rewritten within one tick (same length, mtime put back, and the same
    /// ctime too when the filesystem rounds it), which a cache keyed on stat alone would hide.
    fn settled(&self) -> bool {
        let now = SystemTime::now();
        let old = |t: SystemTime| now.duration_since(t).is_ok_and(|age| age >= DIGEST_SETTLE);
        let mtime_old = self.mtime.is_some_and(old);
        #[cfg(unix)]
        {
            let secs = u64::try_from(self.ctime.0).unwrap_or(0);
            let nanos = u32::try_from(self.ctime.1).unwrap_or(0).min(999_999_999);
            mtime_old && old(std::time::UNIX_EPOCH + Duration::new(secs, nanos))
        }
        #[cfg(not(unix))]
        {
            mtime_old
        }
    }
}

/// How old a file's times must be before its cached digest is trusted: within one tick of a
/// write, a rewrite may not move them on a coarse filesystem (the watcher assumes the same).
const DIGEST_SETTLE: Duration = Duration::from_secs(2);

/// Whether a file version is enough to trust content by: on Unix ctime makes a same-size,
/// same-mtime edit visible; elsewhere a cache could hide one, so nothing is remembered.
const CACHE_FILE_VERSIONS: bool = cfg!(unix);

/// Content digests of the files [`files_hash_with_tree`] hashes, by path and version: every
/// build hashes every project file, and one after no edit would otherwise read them all again.
type DigestCache = std::sync::Mutex<HashMap<PathBuf, (FileVersion, [u8; 32])>>;
static FILE_DIGESTS: std::sync::LazyLock<DigestCache> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// How many files are remembered before the cache is emptied (a project has far fewer).
const FILE_DIGESTS_MAX: usize = 8192;

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

/// The SHA-256 of `path`'s content, reused from the cache when its version is unchanged.
fn file_digest(path: &Path, buf: &mut Vec<u8>) -> Option<[u8; 32]> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    // Work from the opened descriptor: the path may have changed since the tree was listed.
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let version = FileVersion::of(&meta);
    let cacheable = CACHE_FILE_VERSIONS && version.settled();
    if cacheable {
        let cache = FILE_DIGESTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached, digest)) = cache.get(path)
            && *cached == version
        {
            return Some(*digest);
        }
    }
    buf.clear();
    f.read_to_end(buf).ok()?;
    let digest = sha256(buf);
    if cacheable {
        let mut cache = FILE_DIGESTS.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= FILE_DIGESTS_MAX {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (version, digest));
    }
    Some(digest)
}

pub(crate) fn files_hash_with_tree(
    project: &Project,
    entries: &[lemmata_project::Entry],
) -> String {
    // Figures and data files aren't edited in the app: their size and time (to the
    // nanosecond) stand for their content. Sources, which an autosave rewrites right before a
    // build, are hashed by content using a single reused read buffer.
    const BIG: u64 = 1 << 20;
    fn walk(
        root: &Path,
        entries: &[lemmata_project::Entry],
        buf: &mut Vec<u8>,
        h: &mut StableHasher,
    ) {
        h.update_u64(entries.len() as u64);
        for e in entries {
            h.update_str(&e.path);
            h.update_bool(e.is_dir);
            h.update_u64(e.size);
            if e.is_dir {
                walk(root, &e.children, buf, h);
                continue;
            }
            // What a link names decides, not the link: one to /dev/zero or a huge file isn't read.
            let path = root.join(&e.path);
            match std::fs::metadata(&path) {
                Ok(m) if m.is_file() && m.len() <= BIG && !is_binary_asset(&e.path) => {
                    match file_digest(&path, buf) {
                        Some(digest) => {
                            h.update_u8(1);
                            h.update_bytes(&digest);
                        }
                        None => {
                            h.update_u8(2);
                            h.update_str(&e.path);
                        }
                    }
                }
                Ok(m) => {
                    h.update_u8(3);
                    h.update_stat(Some((m.len(), m.modified().ok())));
                }
                Err(e) => {
                    h.update_u8(4);
                    h.update_str(&e.to_string());
                }
            }
        }
    }
    let mut h = StableHasher::new();
    let mut buf = Vec::with_capacity(64 * 1024);
    walk(&project.root, entries, &mut buf, &mut h);
    // A chapter filter set for one build only (the app's focus build) is in no file: a build of
    // only some chapters must not pass for one of all of them.
    let names = project.config.include_only_names();
    if !names.is_empty() {
        h.update_str(&names.join(","));
    }
    h.finish_hex()
}

fn main_stem(project: &Project) -> String {
    project
        .main
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "main".into())
}

/// Extracts all 4th braced arguments (`<out>` extensions) from `\@newglossary{name}{log}{in}{out}`
/// entries on `line`.
fn newglossary_outs(line: &str) -> Vec<&str> {
    let mut outs = Vec::new();
    for (pos, _) in line.match_indices("\\@newglossary") {
        let mut rest = &line[pos + "\\@newglossary".len()..];
        let mut out_arg = None;
        for i in 0..4 {
            let Some((arg, tail)) = take_balanced(rest, '{', '}') else {
                out_arg = None;
                break;
            };
            if i == 3 {
                out_arg = Some(arg.trim());
            }
            rest = tail;
        }
        if let Some(arg) = out_arg {
            outs.push(arg);
        }
    }
    outs
}

/// True when the backslash at byte offset `pos` in `s` starts a real control sequence (even
/// number of preceding backslashes, so `\\newglossary` is a line break + text, not a command).
fn is_real_command_at(s: &str, pos: usize) -> bool {
    s.as_bytes()[..pos]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 0
}

/// Returns `true` when the project uses custom index/glossary machinery that `direct_build`
/// leaves to `latexmk`: custom `\@newglossary` outputs beyond `glo`/`acn`, `.xdy` (xindy),
/// multiple `.idx` files, or index/glossary files whose stem does not match `<main_stem>` (`BD-2`).
pub(crate) fn needs_latexmk_for_indices(project: &Project) -> bool {
    let outdir = project.outdir_abs();
    let stem = main_stem(project);
    let mut idx_count = 0usize;
    if let Ok(entries) = std::fs::read_dir(&outdir) {
        for e in entries.flatten() {
            let p = e.path();
            let Some(ext) = p.extension().and_then(|x| x.to_str()) else {
                continue;
            };
            let ext_lower = ext.to_ascii_lowercase();
            if ext_lower == "xdy" {
                return true;
            }
            if matches!(ext_lower.as_str(), "idx" | "nlo" | "glo" | "acn") {
                if ext_lower == "idx" {
                    idx_count += 1;
                    if idx_count > 1 {
                        return true;
                    }
                }
                let file_stem = p.file_stem().map(|s| s.to_string_lossy());
                if file_stem.as_deref() != Some(stem.as_str()) {
                    return true;
                }
            }
        }
    }
    if let Ok(aux) = lemmata_env::fs::read_text(out_file(project, "aux")) {
        for line in aux.lines() {
            if newglossary_outs(line)
                .into_iter()
                .any(|out_ext| !matches!(out_ext, "glo" | "acn"))
            {
                return true;
            }
            if line.match_indices("\\@istfilename").any(|(pos, _)| {
                take_balanced(&line[pos + "\\@istfilename".len()..], '{', '}')
                    .is_some_and(|(ist, _)| ist.trim().to_ascii_lowercase().ends_with(".xdy"))
            }) {
                return true;
            }
        }
    }
    if let Ok(text) = lemmata_env::fs::read_project_text(
        &project.root,
        project.trusted,
        &project.main,
        lemmata_env::fs::TEXT_LIMIT,
    ) {
        let mut scanner = lemmata_project::CodeScanner::default();
        for line in text.lines() {
            let code = scanner.mask_line(line);
            let s = code.as_ref();
            // `\makegloss` (the old `gloss` package, not `\makeglossaries`) or `\newglossary`
            // (custom glossary, not `\newglossaryentry`) or named multi-index `\makeindex[name=...]`.
            let has_cmd = |cmd: &str| {
                s.match_indices(cmd).any(|(pos, _)| {
                    if !is_real_command_at(s, pos) {
                        return false;
                    }
                    let after = &s[pos + cmd.len()..];
                    !after
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                })
            };
            if has_cmd("\\makegloss") || has_cmd("\\newglossary") {
                return true;
            }
            if s.match_indices("\\makeindex").any(|(pos, _)| {
                is_real_command_at(s, pos)
                    && take_balanced(&s[pos + "\\makeindex".len()..], '[', ']').is_some_and(
                        |(opts, _)| {
                            opts.split(',').any(|part| {
                                part.trim_start()
                                    .strip_prefix("name")
                                    .is_some_and(|r| r.trim_start().starts_with('='))
                            })
                        },
                    )
            }) {
                return true;
            }
        }
    }
    false
}

/// Whether the engine can be run directly instead of latexmk: the last build here
/// succeeded, and nothing configures steps that only latexmk runs.
fn warm_ok_with_tree(project: &Project, tree: &[lemmata_project::Entry]) -> bool {
    let outdir = project.outdir_abs();
    let main = project.main.to_string_lossy();
    if outdir.join(RUNNING_STAMP).exists() {
        return false;
    }
    let Some(stamp) = [OK_STAMP, PARTIAL_STAMP]
        .into_iter()
        .map(|s| outdir.join(s))
        .find(|s| read_stamp(s).is_some_and(|s| s == main))
    else {
        return false;
    };
    // Nothing changed since the last build: latexmk sees that at once (faster than an engine run).
    if !changed_since_with_tree(project, &stamp, tree) {
        return false;
    }
    if has_project_latexmkrc(project) || user_rcs().into_iter().any(|p| p.exists()) {
        return false;
    }
    !needs_latexmk_for_indices(project)
}

/// The last build succeeded, its PDF and log are there, and every project file is as it was when it began.
pub fn up_to_date(project: &Project) -> bool {
    up_to_date_with_tree(
        project,
        &lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted),
    )
}

pub fn up_to_date_with_tree(project: &Project, entries: &[lemmata_project::Entry]) -> bool {
    // The cheap checks first: the hash reads every project file.
    let outdir = project.outdir_abs();
    let stamp = outdir.join(OK_STAMP);
    let main = project.main.to_string_lossy();
    !outdir.join(RUNNING_STAMP).exists()
        && read_stamp(&stamp).is_some_and(|s| s == main)
        && project.pdf_path().is_file()
        && project.log_path().is_file()
        && up_to_date_hashed(project, entries, &files_hash_with_tree(project, entries))
}

fn up_to_date_hashed(project: &Project, entries: &[lemmata_project::Entry], files: &str) -> bool {
    let outdir = project.outdir_abs();
    let stamp = outdir.join(OK_STAMP);
    let main = project.main.to_string_lossy();
    !outdir.join(RUNNING_STAMP).exists()
        && read_stamp(&stamp).is_some_and(|s| s == main)
        && project.pdf_path().is_file()
        && project.log_path().is_file()
        && read_stamp(&outdir.join(FILES_STAMP)).is_some_and(|s| s == files)
        && !others_changed(project, entries, &stamp)
}

/// Files the last build read (its .fls) that the project's hash doesn't cover: outside the
/// project (`\input{../common/macros}`, a .sty in TEXMFHOME), in a linked folder, or hidden.
/// Changed since the stamp's time, the PDF is out of date. By time, as these aren't hashed: at
/// worst one build too many.
fn others_changed(project: &Project, entries: &[lemmata_project::Entry], stamp: &Path) -> bool {
    let Ok(since) = std::fs::metadata(stamp).and_then(|m| m.modified()) else {
        return true;
    };
    let fls_bytes = read_capped(&out_file(project, "fls"), LOG_CAP);
    if fls_bytes.is_empty() {
        return false;
    }
    let fls = String::from_utf8_lossy(&fls_bytes);
    fn files(entries: &[lemmata_project::Entry], out: &mut std::collections::HashSet<String>) {
        for e in entries {
            if e.is_dir {
                files(&e.children, out);
            } else {
                out.insert(e.path.clone());
            }
        }
    }
    let mut hashed = std::collections::HashSet::new();
    files(entries, &mut hashed);
    let pwd = fls
        .lines()
        .find_map(|l| l.strip_prefix("PWD "))
        .map_or(project.root.clone(), PathBuf::from);
    let outdir = project.outdir_abs();
    let read: std::collections::HashSet<&str> = fls
        .lines()
        .filter_map(|l| l.strip_prefix("INPUT "))
        .collect();
    read.into_iter().any(|p| {
        let abs = pwd.join(p);
        let rel = abs.strip_prefix(&project.root).ok().map(|r| {
            r.to_string_lossy()
                .trim_start_matches("./")
                .replace('\\', "/")
        });
        if abs.starts_with(&outdir) || rel.as_deref().is_some_and(|r| hashed.contains(r)) {
            return false;
        }
        std::fs::metadata(&abs)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t + MTIME_SLACK >= since)
    })
}

/// True when some project file was modified after the time on `stamp`, the start of the last good build
/// (or up to `MTIME_SLACK` before it: at worst one build too many, never an edit left out).
#[cfg(test)]
fn changed_since(project: &Project, stamp: &Path) -> bool {
    changed_since_with_tree(
        project,
        stamp,
        &lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted),
    )
}

fn changed_since_with_tree(
    project: &Project,
    stamp: &Path,
    entries: &[lemmata_project::Entry],
) -> bool {
    let Ok(since) = std::fs::metadata(stamp).and_then(|m| m.modified()) else {
        return true;
    };
    fn any_newer(
        root: &Path,
        entries: &[lemmata_project::Entry],
        since: std::time::SystemTime,
    ) -> bool {
        entries.iter().any(|e| {
            if e.is_dir {
                any_newer(root, &e.children, since)
            } else {
                std::fs::metadata(root.join(&e.path))
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t + MTIME_SLACK >= since)
            }
        })
    }
    any_newer(&project.root, entries, since)
}

/// Records a successful build, and what the bibliography tool read, so the next one can go direct without running it again.
/// `files` is `files_hash` from when the build began.
#[cfg(test)]
pub(crate) fn mark_ok(project: &Project, started_at: SystemTime, files: &str) {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    mark_ok_with_tree(project, started_at, files, &tree, false);
}

pub(crate) fn mark_ok_with_tree(
    project: &Project,
    started_at: SystemTime,
    files: &str,
    tree: &[lemmata_project::Entry],
    stamp_indices: bool,
) {
    // A .bib saved while the build ran was maybe not what the tool read: then it runs next time.
    let bib_edited = bib_files_with_tree(tree).iter().any(|e| {
        std::fs::metadata(project.root.join(&e.path))
            .and_then(|m| m.modified())
            .is_ok_and(|t| t + MTIME_SLACK >= started_at)
    });
    let bib_fp = match resolve_bib_backend(project) {
        ResolvedBib::Biber => bib_fingerprint_with_tree(project, true, tree),
        ResolvedBib::Bibtex => bib_fingerprint_with_tree(project, false, tree),
        ResolvedBib::None => None,
    };
    match bib_fp {
        Some(fp) if !bib_edited => {
            let _ = write_build_file(&out_file(project, "lemmata-bib"), fp);
        }
        _ => {
            let _ = std::fs::remove_file(out_file(project, "lemmata-bib"));
        }
    }
    if stamp_indices {
        stamp_index_fingerprints_since(project, started_at);
    }
    let stamp = project.outdir_abs().join(OK_STAMP);
    let _ = write_build_file(&stamp, project.main.to_string_lossy().as_bytes());
    let _ = write_build_file(&project.outdir_abs().join(FILES_STAMP), files);
    // Dated when the build began: a file saved while it ran was maybe not read, so it still counts as changed.
    let _ = std::fs::File::options()
        .write(true)
        .open(&stamp)
        .and_then(|f| f.set_modified(started_at));
}

/// The engine's arguments for one pass writing to `outdir`, from the format `fmt` if given.
pub(crate) fn pass_args(
    project: &Project,
    outdir: &str,
    fmt: Option<&str>,
    miktex: bool,
) -> Vec<String> {
    let c = &project.config;
    // Only the format's name: with a folder in it, pdfTeX's -recorder writes into a folder of that
    // name under the output folder, which doesn't exist. The folder goes in TEXFORMATS (`texformats`).
    let mut args: Vec<String> = fmt
        .map(|f| {
            let name = Path::new(f)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            format!("-fmt={}", name.unwrap_or_else(|| f.to_string()))
        })
        .into_iter()
        .collect();
    args.extend(
        [
            "-interaction=nonstopmode",
            "-file-line-error",
            "-synctex=1",
            // The .fls list of files read and written, as latexmk asks for it: the arXiv export uses it.
            "-recorder",
            if c.shell_escape {
                "-shell-escape"
            } else {
                "-no-shell-escape"
            },
        ]
        .map(String::from),
    );
    if c.stop_on_error {
        args.push("-halt-on-error".into());
    }
    if miktex {
        // MiKTeX ignores Kpathsea env vars (`max_print_line`, `TEXMF_OUTPUT_DIRECTORY`, `EGM-B2`)
        // and requires explicit CLI flags to prevent log wrapping and interactive installer prompts.
        args.push("--max-print-line=10000".into());
        args.push(
            if project.trusted {
                "--enable-installer"
            } else {
                "--disable-installer"
            }
            .into(),
        );
        args.push(format!("--output-directory={outdir}"));
    } else {
        args.push(format!("-output-directory={outdir}"));
    }
    // TeX reads the name as it is, except on Windows, which wants forward slashes.
    let main = main_arg(&project.main).to_string_lossy().into_owned();
    let main = if cfg!(windows) {
        main.replace('\\', "/")
    } else {
        main
    };
    // When running from a precompiled `.fmt`, `draft` was already baked into the format shim
    // (and `shell_escape` / `include_only` are excluded by `format::eligible`), so pass `main`
    // directly for `mylatexformat` to skip the preamble cleanly (`BD-4`).
    let pretex = if fmt.is_some() {
        String::new()
    } else {
        pretex(project)
    };
    if pretex.is_empty() || main_has_tex_active_chars(&project.main) {
        args.push(main);
    } else {
        // Code before the file: its name is the job's, or the outputs would be texput.*.
        let stem = project.main.file_stem().unwrap_or_default();
        args.push(format!("-jobname={}", stem.to_string_lossy()));
        args.push(format!("{pretex}\\input{{{main}}}"));
    }
    args
}

/// TEXFORMATS for a run from the format `fmt` (as `pass_args` takes it): its folder, then the
/// usual places (an empty last entry).
pub(crate) fn texformats(fmt: &str) -> OsString {
    let dir = Path::new(fmt).parent().unwrap_or(Path::new("."));
    std::env::join_paths([dir, Path::new("")]).unwrap_or_default()
}

struct DirectOutcome {
    status: Status,
    log: Option<String>,
    needs_latexmk: bool,
}

/// The part of latexmk that matters, without latexmk: run the engine, run
/// biber or bibtex once when citations need it, run fingerprinted makeindex /
/// makeglossaries-lite for standard index/glossary files when trusted (`BD-2`),
/// and run the engine again while the log asks for another pass.
#[allow(clippy::too_many_arguments)]
async fn direct_build(
    project: &Project,
    opts: &BuildOptions<'_>,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
    fmt: Option<&str>,
    // On past a pass that reported errors, as latexmk -f does.
    keep_going: bool,
    tree: &[lemmata_project::Entry],
    // When true, bail out after pass 0 if custom glossaries / `.xdy` / multi-`.idx` appear.
    allow_latexmk_bailout: bool,
) -> Result<DirectOutcome, Error> {
    let engine = project.config.engine.binary();
    let engine_path = tool(opts, engine)
        .ok_or_else(|| Error::SpawnTool(engine.into(), std::io::Error::other("not found")))?;
    let deadline = Instant::now() + limit;
    let mut bib_checked = false;
    let mut index_attempted = IndexAttempted::default();
    let mut status = Status::Failed;
    let mut failed = false;
    let mut last_log = None;
    // This writes over latexmk's outputs without latexmk knowing: its record would later call a
    // stale PDF up to date (e.g. after undoing a broken edit) and skip the build.
    let _ = std::fs::remove_file(out_file(project, "fdb_latexmk"));

    for pass in 0..MAX_PASSES {
        let pass_started = SystemTime::now();
        let before = toc_state(project);
        // Remove the previous pass's log so `MTIME_SLACK` cannot mistake Pass 0's log for a fresh
        // log from Pass 1 if the engine fails before opening its log file.
        let _ = std::fs::remove_file(out_file(project, "log"));
        let mut cmd = Command::new(&engine_path);
        cmd.args(pass_args(project, &project.config.outdir, fmt, opts.miktex));
        if let Some(f) = fmt {
            cmd.env("TEXFORMATS", texformats(f));
        }
        cmd.current_dir(&project.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        set_path(&mut cmd, opts);
        set_tex_env(&mut cmd, project);
        status = run_step(
            cmd,
            deadline.saturating_duration_since(Instant::now()),
            cancel,
        )
        .await?
        .unwrap_or(Status::Failed);
        let wrote_log = written_since(&out_file(project, "log"), pass_started);
        if status == Status::Failed && keep_going && wrote_log {
            failed = true;
        } else if status != Status::Success {
            return Ok(DirectOutcome {
                status,
                log: None,
                needs_latexmk: false,
            });
        }

        let log =
            String::from_utf8_lossy(&read_capped(&out_file(project, "log"), LOG_CAP)).into_owned();
        let rerun = [
            "Rerun to get",
            "Please rerun LaTeX",
            "Label(s) may have changed",
            "Rerun LaTeX",
        ]
        .iter()
        .any(|m| log.contains(m));
        last_log = Some(log);

        // If pass 0 newly introduced custom glossaries (beyond glo/acn), `.xdy`, or multiple
        // `.idx` files while `latexmk` is available, hand off to `latexmk` (`BD-2`).
        if pass == 0 && allow_latexmk_bailout && needs_latexmk_for_indices(project) {
            return Ok(DirectOutcome {
                status: Status::Failed,
                log: None,
                needs_latexmk: true,
            });
        }

        // The bibliography tool runs at most once, and only when what it reads has changed.
        // A contents list that changed in this pass needs another one to print it.
        let mut again = rerun || toc_state(project) != before;
        // More passes follow: the first one's PDF can be shown meanwhile.
        let early_sent = pass == 0 && again;
        if early_sent {
            publish_early(project, pass_started);
        }
        if !bib_checked && pass < MAX_PASSES - 1 {
            bib_checked = true;
            match run_bibliography_with_tree(
                project,
                opts,
                deadline.saturating_duration_since(Instant::now()),
                cancel,
                tree,
            )
            .await?
            {
                Bib::Stopped(s) => {
                    return Ok(DirectOutcome {
                        status: s,
                        log: None,
                        needs_latexmk: false,
                    });
                }
                // The new .bbl only matters if it differs from the one the last pass used.
                Bib::Ran { changed } => again |= changed,
                Bib::Skipped => {}
            }
        }
        if pass < MAX_PASSES - 1 {
            match run_indices_and_glossaries(
                project,
                opts,
                deadline.saturating_duration_since(Instant::now()),
                cancel,
                &mut index_attempted,
            )
            .await?
            {
                Bib::Stopped(s) => {
                    return Ok(DirectOutcome {
                        status: s,
                        log: None,
                        needs_latexmk: false,
                    });
                }
                Bib::Ran { changed } => again |= changed,
                Bib::Skipped => {}
            }
        }
        if pass == 0 && again && !early_sent {
            publish_early(project, pass_started);
        }
        if !again {
            break;
        }
    }
    Ok(DirectOutcome {
        status: if failed { Status::Failed } else { status },
        log: last_log,
        needs_latexmk: false,
    })
}

/// The contents, figure and table lists, which a pass writes for the next one to print.
fn toc_state(project: &Project) -> Vec<Vec<u8>> {
    ["toc", "lof", "lot"]
        .iter()
        .map(|e| read_capped(&out_file(project, e), LOG_CAP))
        .collect()
}

fn file_hash_prefixed(prefix: &str, paths: &[PathBuf], extra: &str) -> Option<String> {
    let mut h = StableHasher::new();
    let mut any = false;
    for p in paths {
        if let Ok(bytes) = lemmata_env::fs::read(p) {
            any = true;
            match p.file_name() {
                Some(name) => {
                    h.update_u8(1);
                    h.update_bytes(name.as_encoded_bytes());
                }
                None => h.update_u8(0),
            }
            h.update_bytes(&bytes);
        }
    }
    if !any {
        return None;
    }
    h.update_str(extra);
    Some(format!("{prefix}:{}", h.finish_hex()))
}

fn glossary_fingerprint(project: &Project) -> Option<String> {
    let glo = out_file(project, "glo");
    let acn = out_file(project, "acn");
    if !glo.is_file() && !acn.is_file() {
        return None;
    }
    let ist = out_file(project, "ist");
    let aux_meta: String = lemmata_env::fs::read_text(out_file(project, "aux"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("\\@newglossary") || l.contains("\\@istfilename"))
        .collect::<Vec<_>>()
        .join("\n");
    file_hash_prefixed("glo", &[glo, acn, ist], &aux_meta)
}

/// Records index/glossary fingerprints already attempted during a single `direct_build` so a
/// failing or outputless run is never repeated on passes 1..MAX_PASSES unless the input changes.
#[derive(Default)]
struct IndexAttempted {
    idx: Option<String>,
    nlo: Option<String>,
    glo: Option<String>,
}

/// Stamps index/glossary fingerprints after a successful `latexmk` build, only when the tool's
/// output was actually written during this build (preventing false stamps for skipped/untrusted
/// or un-run tools).
fn stamp_index_fingerprints_since(project: &Project, started_at: SystemTime) {
    let stamp_pair = |in_ext: &str, out_ext: &str, stamp_ext: &str| {
        let inp = out_file(project, in_ext);
        let outp = out_file(project, out_ext);
        let stamp = out_file(project, stamp_ext);
        if inp.is_file()
            && outp.is_file()
            && written_since(&outp, started_at)
            && let Some(fp) = file_hash_prefixed(in_ext, std::slice::from_ref(&inp), "")
        {
            let _ = write_build_file(&stamp, fp);
        } else if !inp.is_file() || !outp.is_file() {
            let _ = std::fs::remove_file(stamp);
        }
    };
    stamp_pair("idx", "ind", "lemmata-idx");
    stamp_pair("nlo", "nls", "lemmata-nlo");
    let glo = out_file(project, "glo");
    let acn = out_file(project, "acn");
    let gls = out_file(project, "gls");
    let acr = out_file(project, "acr");
    let glo_fresh = (!glo.is_file() || (gls.is_file() && written_since(&gls, started_at)))
        && (!acn.is_file() || (acr.is_file() && written_since(&acr, started_at)));
    let glo_stamp = out_file(project, "lemmata-glo");
    if glo_fresh && let Some(fp) = glossary_fingerprint(project) {
        let _ = write_build_file(&glo_stamp, fp);
    } else if !glo.is_file() && !acn.is_file() {
        let _ = std::fs::remove_file(glo_stamp);
    }
}

/// Runs fingerprinted `makeindex` (`.idx`, `.nlo`) and `makeglossaries-lite` (fallback
/// `makeglossaries`) for standard `.glo`/`.acn` in `direct_build`, gated strictly on
/// `project.trusted` (`BD-2`, `EGM-B2`).
async fn run_indices_and_glossaries(
    project: &Project,
    opts: &BuildOptions<'_>,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
    attempted: &mut IndexAttempted,
) -> Result<Bib, Error> {
    // Strictly gated on `project.trusted`: MiKTeX ignores `openout_any=p`, and
    // `makeglossaries-lite` runs under `texlua` (a scripting interpreter).
    if !project.trusted {
        return Ok(Bib::Skipped);
    }
    let deadline = Instant::now() + limit;
    let stem = main_stem(project);
    let safe_stem = if stem.starts_with('-') {
        format!("./{stem}")
    } else {
        stem.clone()
    };
    let mut any_ran = false;
    let mut any_changed = false;

    // 1. Standard index (`<stem>.idx` -> `<stem>.ind`) via `makeindex`.
    let idx = out_file(project, "idx");
    if idx.is_file()
        && let Some(fp) = file_hash_prefixed("idx", std::slice::from_ref(&idx), "")
        && attempted.idx.as_deref() != Some(fp.as_str())
    {
        let ind = out_file(project, "ind");
        let stamp = out_file(project, "lemmata-idx");
        let up_to_date = ind.is_file() && read_stamp(&stamp).is_some_and(|s| s == fp);
        if !up_to_date && let Some(bin) = helper(opts, "makeindex") {
            attempted.idx = Some(fp.clone());
            let before = lemmata_env::fs::read(&ind).ok();
            let mut cmd = Command::new(bin);
            cmd.args([format!("{safe_stem}.idx")])
                .current_dir(project.outdir_abs())
                .env("openout_any", "p")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            set_path(&mut cmd, opts);
            if let Ok(status) = run_step(
                cmd,
                deadline.saturating_duration_since(Instant::now()),
                cancel,
            )
            .await
            {
                if let Some(s @ (Status::Cancelled | Status::Timeout)) = status {
                    return Ok(Bib::Stopped(s));
                }
                any_ran = true;
                let succeeded = matches!(status, Some(Status::Success));
                if succeeded {
                    let _ = write_build_file(&stamp, &fp);
                } else {
                    let _ = std::fs::remove_file(&stamp);
                }
                any_changed |= lemmata_env::fs::read(&ind).ok() != before;
            } else {
                let _ = std::fs::remove_file(&stamp);
            }
        }
    }

    // 2. Nomenclature (`<stem>.nlo` -> `<stem>.nls`) via `makeindex -s nomencl.ist`.
    let nlo = out_file(project, "nlo");
    if nlo.is_file()
        && let Some(fp) = file_hash_prefixed("nlo", std::slice::from_ref(&nlo), "")
        && attempted.nlo.as_deref() != Some(fp.as_str())
    {
        let nls = out_file(project, "nls");
        let stamp = out_file(project, "lemmata-nlo");
        let up_to_date = nls.is_file() && read_stamp(&stamp).is_some_and(|s| s == fp);
        if !up_to_date && let Some(bin) = helper(opts, "makeindex") {
            attempted.nlo = Some(fp.clone());
            let before = lemmata_env::fs::read(&nls).ok();
            let mut cmd = Command::new(bin);
            cmd.args([
                format!("{safe_stem}.nlo"),
                "-s".into(),
                "nomencl.ist".into(),
                "-o".into(),
                format!("{safe_stem}.nls"),
                "-t".into(),
                format!("{safe_stem}.nlg"),
            ])
            .current_dir(project.outdir_abs())
            .env("openout_any", "p")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            set_path(&mut cmd, opts);
            if let Ok(status) = run_step(
                cmd,
                deadline.saturating_duration_since(Instant::now()),
                cancel,
            )
            .await
            {
                if let Some(s @ (Status::Cancelled | Status::Timeout)) = status {
                    return Ok(Bib::Stopped(s));
                }
                any_ran = true;
                let succeeded = matches!(status, Some(Status::Success));
                if succeeded {
                    let _ = write_build_file(&stamp, &fp);
                } else {
                    let _ = std::fs::remove_file(&stamp);
                }
                any_changed |= lemmata_env::fs::read(&nls).ok() != before;
            } else {
                let _ = std::fs::remove_file(&stamp);
            }
        }
    }

    // 3. Standard glossaries/acronyms (`<stem>.glo` -> `.gls`, `<stem>.acn` -> `.acr`) via
    // `makeglossaries-lite` (preferred: works on Windows without Perl), fallback `makeglossaries`.
    if let Some(fp) = glossary_fingerprint(project)
        && attempted.glo.as_deref() != Some(fp.as_str())
    {
        let glo = out_file(project, "glo");
        let acn = out_file(project, "acn");
        let gls = out_file(project, "gls");
        let acr = out_file(project, "acr");
        let stamp = out_file(project, "lemmata-glo");
        let outputs_present =
            (!glo.is_file() || gls.is_file()) && (!acn.is_file() || acr.is_file());
        let up_to_date = outputs_present && read_stamp(&stamp).is_some_and(|s| s == fp);
        if !up_to_date
            && let Some(bin) = glossary_tool_with(
                opts,
                |n| which::which(n).ok(),
                &crate::detect::helper_dirs(),
            )
        {
            attempted.glo = Some(fp.clone());
            let before = (
                lemmata_env::fs::read(&gls).ok(),
                lemmata_env::fs::read(&acr).ok(),
            );
            let mut cmd = Command::new(bin);
            cmd.args([safe_stem])
                .current_dir(project.outdir_abs())
                .env("openout_any", "p")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            set_path(&mut cmd, opts);
            if let Ok(status) = run_step(
                cmd,
                deadline.saturating_duration_since(Instant::now()),
                cancel,
            )
            .await
            {
                if let Some(s @ (Status::Cancelled | Status::Timeout)) = status {
                    return Ok(Bib::Stopped(s));
                }
                any_ran = true;
                let succeeded = matches!(status, Some(Status::Success));
                if succeeded {
                    let _ = write_build_file(&stamp, &fp);
                } else {
                    let _ = std::fs::remove_file(&stamp);
                }
                let after = (
                    lemmata_env::fs::read(&gls).ok(),
                    lemmata_env::fs::read(&acr).ok(),
                );
                any_changed |= after != before;
            } else {
                let _ = std::fs::remove_file(&stamp);
            }
        }
    }

    if any_ran {
        Ok(Bib::Ran {
            changed: any_changed,
        })
    } else {
        Ok(Bib::Skipped)
    }
}

enum Bib {
    Skipped,
    Ran { changed: bool },
    Stopped(Status),
}

/// Deterministic runtime bibliography backend for a build (`BD-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolvedBib {
    Biber,
    Bibtex,
    None,
}

fn read_aux_with_chapters(project: &Project) -> Option<String> {
    let mut aux = lemmata_env::fs::read_to_string(out_file(project, "aux")).ok()?;
    // \include sends its \citation and \bibdata lines to the chapter's own .aux, which main.aux names.
    let chapters: Vec<String> = aux
        .lines()
        .filter_map(|l| l.strip_prefix("\\@input{")?.strip_suffix('}'))
        .filter_map(lemmata_env::fs::inside_rel)
        .map(|n| lemmata_env::fs::read_to_string(project.outdir_abs().join(n)).unwrap_or_default())
        .collect();
    if !chapters.is_empty() {
        aux.push('\n');
        aux.push_str(&chapters.join("\n"));
    }
    Some(aux)
}

fn aux_has_bibdata(project: &Project) -> bool {
    read_aux_with_chapters(project).is_some_and(|aux| aux.contains("\\bibdata{"))
}

/// Checks `.fls` `OUTPUT` records for `<stem>.bcf`. Returns `None` when no `.fls` file exists.
fn fls_outputs_bcf(project: &Project) -> Option<bool> {
    let bytes = read_capped(&out_file(project, "fls"), LOG_CAP);
    if bytes.is_empty() {
        return None;
    }
    let fls = String::from_utf8_lossy(&bytes);
    let want = format!("{}.bcf", main_stem(project));
    let found = fls
        .lines()
        .filter_map(|l| l.strip_prefix("OUTPUT "))
        .any(|raw| {
            let norm = raw.trim().replace('\\', "/");
            let name = norm.rsplit('/').next().unwrap_or(&norm);
            if cfg!(windows) {
                name.eq_ignore_ascii_case(&want)
            } else {
                name == want
            }
        });
    Some(found)
}

/// Deterministically resolves which bibliography backend to run (`BD-1`):
/// - Explicit `Bib::Biber` / `Bib::Bibtex` in `project.config.bib` wins.
/// - For `Engine::Tectonic` with `Bib::Auto`, uses BibTeX at runtime without mutating `Config.bib`.
/// - Respects `% !BIB TS-program` / `% !BIB program` when `bib` is `Auto` and unset in `lemmata.toml`.
/// - Otherwise reads `.fls` `OUTPUT` entries for `<stem>.bcf` (→ Biber) and `.aux` + `\@input`
///   files for `\bibdata{` (→ BibTeX, deleting stale `<stem>.bcf` when switching from biblatex).
pub(crate) fn resolve_bib_backend(project: &Project) -> ResolvedBib {
    match MEMO.try_with(|m| m.borrow_mut().resolved_bib(project)) {
        Ok(b) => b,
        Err(_) => resolve_bib_backend_uncached(project),
    }
}

fn resolve_bib_backend_uncached(project: &Project) -> ResolvedBib {
    match project.config.bib {
        lemmata_project::Bib::Biber => return ResolvedBib::Biber,
        lemmata_project::Bib::Bibtex => return ResolvedBib::Bibtex,
        lemmata_project::Bib::Auto => {}
    }
    if project.config.engine == lemmata_project::Engine::Tectonic {
        return ResolvedBib::Bibtex;
    }
    if !lemmata_project::config_sets_key(&project.root, "bib")
        && let Some(magic) = lemmata_project::magic_bib(&project.main_abs())
    {
        return match magic {
            lemmata_project::Bib::Biber => ResolvedBib::Biber,
            lemmata_project::Bib::Bibtex => {
                if fls_outputs_bcf(project) == Some(false) {
                    let _ = std::fs::remove_file(out_file(project, "bcf"));
                }
                ResolvedBib::Bibtex
            }
            lemmata_project::Bib::Auto => ResolvedBib::None,
        };
    }
    let bcf = out_file(project, "bcf");
    match fls_outputs_bcf(project) {
        Some(true) if bcf.is_file() => ResolvedBib::Biber,
        Some(_) => {
            if bcf.is_file() {
                let _ = std::fs::remove_file(&bcf);
            }
            if aux_has_bibdata(project) {
                ResolvedBib::Bibtex
            } else {
                ResolvedBib::None
            }
        }
        None => {
            if aux_has_bibdata(project) {
                ResolvedBib::Bibtex
            } else if bcf.is_file() {
                ResolvedBib::Biber
            } else {
                ResolvedBib::None
            }
        }
    }
}

/// Hash of what the bibliography tool would read: the citations TeX collected
/// (from the .bcf for biber, the \citation lines of the .aux for bibtex) and the
/// size and time of every .bib file, prefixed with `biber:` or `bibtex:` (`BD-1`).
fn bib_fingerprint_with_tree(
    project: &Project,
    biber: bool,
    tree: &[lemmata_project::Entry],
) -> Option<String> {
    match MEMO.try_with(|m| m.borrow_mut().bib_fingerprint(project, biber, tree)) {
        Ok(fp) => fp,
        Err(_) => bib_fingerprint_uncached(project, biber, tree),
    }
}

fn bib_fingerprint_uncached(
    project: &Project,
    biber: bool,
    tree: &[lemmata_project::Entry],
) -> Option<String> {
    let mirror = |ext: &str| out_file(project, ext);
    let mut h = StableHasher::new();
    if biber {
        h.update_u8(1);
        h.update_bytes(&lemmata_env::fs::read(mirror("bcf")).ok()?);
    } else {
        h.update_u8(0);
        let aux = read_aux_with_chapters(project)?;
        if !aux.contains("\\bibdata{") {
            return None;
        }
        for line in aux.lines().filter(|l| {
            l.starts_with("\\citation") || l.starts_with("\\bibstyle") || l.starts_with("\\bibdata")
        }) {
            h.update_u8(1);
            h.update_str(line);
        }
        h.update_u8(0);
    }
    let bibs = bib_files_with_tree(tree);
    h.update_u64(bibs.len() as u64);
    for e in &bibs {
        h.update_str(&e.path);
        update_bib_source(&mut h, &project.root.join(&e.path));
    }
    // The sources the tool read last time, as its log names them: a .bib outside the project
    // (`\addbibresource{~/library.bib}`) is not among the project's files.
    let blg = read_stamp(&mirror("blg")).unwrap_or_default();
    for line in blg.lines() {
        let named = line
            .split_once("Found BibTeX data source '")
            .and_then(|(_, r)| r.split_once('\''))
            .map(|(p, _)| p)
            .or_else(|| {
                line.strip_prefix("Database file #")
                    .and_then(|r| r.split_once(": "))
                    .map(|(_, p)| p.trim())
            });
        if let Some(p) = named {
            let path = [project.root.join(p), project.outdir_abs().join(p)]
                .into_iter()
                .find(|p| p.is_file());
            h.update_u8(1);
            h.update_str(p);
            match path {
                Some(path) => update_bib_source(&mut h, &path),
                None => h.update_stat(None),
            }
        }
    }
    h.update_u8(0);
    let tag = if biber { "biber" } else { "bibtex" };
    Some(format!("{tag}:{}", h.finish_hex()))
}

/// A bibliography source by content, so a reference manager writing the same file again (Better
/// BibTeX does on every library change) doesn't rerun the bibliography tool. By size and time
/// when it is very large.
fn update_bib_source(h: &mut StableHasher, path: &Path) {
    const CAP: u64 = 32 << 20;
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= CAP => match lemmata_env::fs::read(path) {
            Ok(bytes) => {
                h.update_u8(2);
                h.update_bytes(&bytes);
            }
            Err(_) => h.update_u8(3),
        },
        m => h.update_stat(m.ok().map(|m| (m.len(), m.modified().ok()))),
    }
}

/// The project's .bib files, extracted from an existing project tree.
fn bib_files_with_tree(entries: &[lemmata_project::Entry]) -> Vec<&lemmata_project::Entry> {
    fn walk<'a>(entries: &'a [lemmata_project::Entry], out: &mut Vec<&'a lemmata_project::Entry>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, out);
            } else if e.path.ends_with(".bib") {
                out.push(e);
            }
        }
    }
    let mut out = Vec::new();
    walk(entries, &mut out);
    out
}

#[cfg(test)]
fn bib_fingerprint(project: &Project, biber: bool) -> Option<String> {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    bib_fingerprint_with_tree(project, biber, &tree)
}

#[cfg(test)]
async fn run_bibliography(
    project: &Project,
    opts: &BuildOptions<'_>,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Bib, Error> {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    run_bibliography_with_tree(project, opts, limit, cancel, &tree).await
}

/// Runs biber or bibtex when the .bbl is missing or what the tool reads changed since it last ran.
async fn run_bibliography_with_tree(
    project: &Project,
    opts: &BuildOptions<'_>,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
    tree: &[lemmata_project::Entry],
) -> Result<Bib, Error> {
    let biber = match resolve_bib_backend(project) {
        ResolvedBib::Biber => true,
        ResolvedBib::Bibtex => false,
        ResolvedBib::None => return Ok(Bib::Skipped),
    };
    let mirror = |ext: &str| out_file(project, ext);
    let Some(fingerprint) = bib_fingerprint_with_tree(project, biber, tree) else {
        return Ok(Bib::Skipped);
    };
    let (bbl, stamp) = (mirror("bbl"), mirror("lemmata-bib"));
    if bbl.is_file() && read_stamp(&stamp).is_some_and(|s| s == fingerprint) {
        return Ok(Bib::Skipped);
    }
    let stem = main_stem(project);
    let outdir = project.config.outdir.trim_end_matches('/');
    let (name, args) = if biber {
        (
            "biber",
            vec![
                format!("--input-directory={outdir}"),
                format!("--output-directory={outdir}"),
                "--".into(),
                stem,
            ],
        )
    } else {
        // From the build folder, as latexmk does: the chapters' .aux files are named relative to it.
        let safe_stem = if stem.starts_with('-') {
            format!("./{stem}")
        } else {
            stem
        };
        ("bibtex", vec![safe_stem])
    };
    let Some(path) = helper(opts, name) else {
        return Ok(Bib::Skipped);
    };
    let before = lemmata_env::fs::read(&bbl).ok();
    let mut cmd = Command::new(path);
    cmd.args(args)
        .current_dir(if biber {
            project.root.clone()
        } else {
            project.outdir_abs()
        })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    set_path(&mut cmd, opts);
    if !biber {
        // The project's .bib and .bst files, then the user's own folders and the usual places.
        for var in ["BIBINPUTS", "BSTINPUTS"] {
            let mut dirs = vec![project.root.clone()];
            if let Some(old) = std::env::var_os(var) {
                dirs.extend(std::env::split_paths(&old).filter(|d| !d.as_os_str().is_empty()));
            }
            dirs.push(PathBuf::new());
            cmd.env(var, std::env::join_paths(dirs).unwrap_or_default());
        }
    }
    // A failing bibliography run shows up in the .blg; the next pass still matters.
    // A tool that cannot start (blocked by a policy) is like a missing one: the PDF is still built.
    let Ok(status) = run_step(cmd, limit, cancel).await else {
        let _ = std::fs::remove_file(&stamp);
        return Ok(Bib::Skipped);
    };
    if let Some(s @ (Status::Cancelled | Status::Timeout)) = status {
        return Ok(Bib::Stopped(s));
    }
    let succeeded = matches!(status, Some(Status::Success));
    if succeeded {
        let _ = write_build_file(&stamp, &fingerprint);
    } else {
        let _ = std::fs::remove_file(&stamp);
    }
    Ok(Bib::Ran {
        changed: !succeeded || lemmata_env::fs::read(&bbl).ok() != before,
    })
}

/// The last `max` bytes of `text`, cut at a character boundary.
pub(crate) fn tail_of(text: &str, max: usize) -> String {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

/// Written into the build folder when Lemmata prepares it. `clean` deletes
/// only where it finds this, so a build folder pointed at someone's own folder is safe.
const MARKER: &str = ".lemmata-build";

/// File types TeX and its helpers write next to the PDF. "Clear cached
/// files" removes only these, so a build folder that was ever pointed at a
/// source folder can't take sources with it.
const ARTEFACTS: &[&str] = &[
    "aux",
    "log",
    "toc",
    "lof",
    "lot",
    "out",
    "bbl",
    "blg",
    "bcf",
    "fls",
    "fdb_latexmk",
    "gz",
    "xml",
    "nav",
    "snm",
    "vrb",
    "xdv",
    "idx",
    "ind",
    "ilg",
    "nlo",
    "nls",
    "nlg",
    "glo",
    "gls",
    "glg",
    "ist",
    "xdy",
    "acn",
    "acr",
    "alg",
    "thm",
    "tdo",
    "spl",
    "pyg",
    "cut",
    "dvi",
    "run",
    "synctex",
    "bak",
    "mw",
    "loa",
    "lol",
    "brf",
    "lemmata-bib",
    "lemmata-idx",
    "lemmata-nlo",
    "lemmata-glo",
];

fn is_artefact(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            name.ends_with(".synctex.gz")
                || name.ends_with(".run.xml")
                || name.ends_with("-blx.bib")
                || path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| ARTEFACTS.contains(&e))
        })
        // The PDF is what the preview shows; it is kept.
        && path.extension().is_none_or(|e| e != "pdf")
}

/// Removes a non-symlink `_minted-*` / `_minted` directory without ever following symlinks (`BD-6`).
fn remove_minted_dir(dir: &Path) -> std::io::Result<usize> {
    let mut removed = 0;
    for e in std::fs::read_dir(dir)?.flatten() {
        let path = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            removed += remove_minted_dir(&path)?;
        } else if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    if std::fs::remove_dir(dir).is_ok() {
        removed += 1;
    }
    Ok(removed)
}

fn clean_dir(dir: &Path, keep: &Path) -> std::io::Result<usize> {
    let mut removed = 0;
    for e in std::fs::read_dir(dir)?.flatten() {
        let path = e.path();
        // Never follow links out of the build folder.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("_minted-") || n == "_minted")
            {
                removed += remove_minted_dir(&path)?;
                continue;
            }
            removed += clean_dir(&path, keep)?;
            // Mirrored folders are kept for the next build; drop them only when they are empty.
            if std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none())
                && std::fs::remove_dir(&path).is_ok()
            {
                removed += 1;
            }
        } else if path != keep && meta.is_file() && is_artefact(&path) {
            std::fs::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Deletes the TeX byproducts in the build folder (aux files, logs, synctex
/// data) except the PDF, so the next build starts from scratch. Returns how
/// many entries were removed. Refuses to touch a folder that contains the
/// project itself.
pub fn clean(project: &Project) -> std::io::Result<usize> {
    let outdir = project.outdir_abs();
    if !lemmata_project::valid_outdir(&project.config.outdir) || project.root.starts_with(&outdir) {
        return Err(std::io::Error::other(
            "the build folder is not a folder inside the project",
        ));
    }
    if !outdir.is_dir() {
        return Ok(0);
    }
    // A project can bring `.lemmata` or the build folder as a link to somewhere else.
    let inside = lemmata_project::canonical(&outdir).is_ok_and(|o| {
        lemmata_project::canonical(&project.root).is_ok_and(|r| o.starts_with(&r) && o != r)
    });
    if !inside {
        return Err(std::io::Error::other(
            "the build folder links to somewhere outside the project, so it is left alone",
        ));
    }
    // Lemmata's own default folder is safe even when a build from before the marker existed made it.
    if !outdir.join(MARKER).is_file() && project.config.outdir != lemmata_project::DEFAULT_OUTDIR {
        return Err(std::io::Error::other(
            "the build folder was not created by Lemmata, so it is left alone",
        ));
    }
    // Preserve a clean PDF to `.last-good.pdf` before removing `OK_STAMP` if no backup exists yet,
    // so a failed build right after `clean()` can still fall back cleanly (`BD-9`).
    if read_stamp(&outdir.join(OK_STAMP)).is_some_and(|s| s == project.main.to_string_lossy())
        && last_good_pdf(project).is_none()
    {
        preserve_last_good_copy(project);
    }
    let _ = std::fs::remove_file(outdir.join(OK_STAMP));
    let _ = std::fs::remove_file(outdir.join(PARTIAL_STAMP));
    let _ = std::fs::remove_file(outdir.join(RUNNING_STAMP));
    let _ = std::fs::remove_dir_all(outdir.join(format::DIR));
    clean_dir(&outdir, &project.pdf_path())
}

#[cfg(test)]
pub(crate) fn prepare_outdir(project: &Project) {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    prepare_outdir_with_tree(project, &tree);
}

/// `\include{chapters/x}` writes `chapters/x.aux` inside the output folder,
/// and TeX can't create folders, so mirror the project's folders there.
pub(crate) fn prepare_outdir_with_tree(project: &Project, tree: &[lemmata_project::Entry]) {
    fn mirror(entries: &[lemmata_project::Entry], outdir: &Path) {
        for e in entries.iter().filter(|e| e.is_dir) {
            let _ = std::fs::create_dir_all(outdir.join(&e.path));
            mirror(&e.children, outdir);
        }
    }
    let outdir = project.outdir_abs();
    // Only a folder Lemmata made (or found empty) is marked as its own; someone's data folder is not.
    let ours = std::fs::read_dir(&outdir).is_ok_and(|mut d| d.next().is_none()) || !outdir.exists();
    let _ = std::fs::create_dir_all(&outdir);
    if ours {
        let _ = std::fs::write(outdir.join(MARKER), "");
    }
    // A TeX run stopped part way leaves its file list as `pdflatex12345.fls`; one per cancel.
    for e in std::fs::read_dir(&outdir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let stray = name
            .strip_suffix(".fls")
            .and_then(|n| {
                ["pdflatex", "xelatex", "lualatex"]
                    .iter()
                    .find_map(|p| n.strip_prefix(p))
            })
            .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()));
        if stray {
            let _ = std::fs::remove_file(e.path());
        }
    }
    mirror(tree, &outdir);
}

fn prepend_paths(dirs: &[&Path], append_helpers: &[PathBuf]) -> Option<OsString> {
    let mut paths: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
    if let Some(existing) = lemmata_env::host_path() {
        paths.extend(std::env::split_paths(&existing));
    }
    for h in append_helpers {
        if !paths.contains(h) {
            paths.push(h.clone());
        }
    }
    std::env::join_paths(paths).ok()
}

/// How long a build gets to exit after the polite kill before it is forced.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// Kills the child and everything it started via `lemmata_env::proc::TreeGuard` (process group on
/// Unix, Win32 Job Object on Windows with async `taskkill` fallback), without ever blocking the
/// Tokio runtime (`BD-3`).
async fn stop(child: &mut tokio::process::Child, guard: Option<&mut lemmata_env::proc::TreeGuard>) {
    let pid = child.id();
    if let Some(g) = guard {
        g.signal(false);
        #[cfg(windows)]
        {
            if tokio::time::timeout(Duration::from_millis(250), child.wait())
                .await
                .is_err()
            {
                g.signal(true);
                kill_tree_async(pid).await;
                let _ = tokio::time::timeout(KILL_GRACE, child.wait()).await;
            }
            g.disarm();
            return;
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
            // On Unix, if the leader exited on SIGTERM while a grandchild survived in the group,
            // send SIGKILL to the process group before disarming.
            #[cfg(unix)]
            if let Some(p) = pid
                && lemmata_env::proc::process_group_alive(p)
            {
                let _ = lemmata_env::proc::signal_process_group(p, true);
            }
            g.disarm();
        }
    } else {
        #[cfg(unix)]
        if let Some(p) = pid {
            let _ = lemmata_env::proc::signal_process_group(p, false);
        }
        #[cfg(windows)]
        kill_tree_async(pid).await;
        if tokio::time::timeout(KILL_GRACE, child.wait())
            .await
            .is_err()
        {
            #[cfg(unix)]
            if let Some(p) = pid {
                let _ = lemmata_env::proc::signal_process_group(p, true);
            }
            #[cfg(windows)]
            kill_tree_async(pid).await;
            let _ = tokio::time::timeout(KILL_GRACE, child.wait()).await;
        }
    }
}

/// Async Windows `taskkill /T /F /PID` fallback when Job Object assignment was unavailable (`BD-3`).
#[cfg(windows)]
async fn kill_tree_async(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    let exe = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join(r"System32\taskkill.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("taskkill"));
    let mut cmd = Command::new(exe);
    cmd.args(["/T", "/F", "/PID", &pid.to_string()])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = tokio::time::timeout(KILL_GRACE, cmd.status()).await;
}

#[cfg(test)]
mod tests {
    use crate::test_support as tempfile;

    /// A test that needs real TeX skips without it, unless LEMMATA_REQUIRE_TEX is set (CI's
    /// TeX job), where skipping would hide a broken install.
    fn tex_missing(what: &str) {
        assert!(
            std::env::var_os("LEMMATA_REQUIRE_TEX").is_none(),
            "LEMMATA_REQUIRE_TEX is set, but {what} is missing"
        );
    }

    use super::*;

    #[test]
    fn outdir_mirrors_project_folders() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{report}").unwrap();
        std::fs::create_dir_all(d.path().join("chapters/appendix")).unwrap();
        let p = Project::open(d.path()).unwrap();
        prepare_outdir(&p);
        assert!(p.outdir_abs().join("chapters/appendix").is_dir());
        assert!(!p.outdir_abs().join(".lemmata").exists());
    }

    #[test]
    fn huge_logs_and_endless_builds_are_bounded() {
        let d = tempfile::tempdir().unwrap();
        let big = d.path().join("big.log");
        let mut text = b"! First error.\n".to_vec();
        text.resize(LOG_CAP as usize + 1000, b'x');
        text.extend_from_slice(b"\n! Last error.\n");
        std::fs::write(&big, &text).unwrap();
        let read = read_capped(&big, LOG_CAP);
        assert!(read.len() <= LOG_CAP as usize + 100);
        assert!(read.starts_with(b"! First error.") && read.ends_with(b"! Last error.\n"));
        assert_eq!(read_tail(&big, 6), b"rror.\n");
        let short = read_capped(&big, 64 << 10);
        assert!(short.len() < (64 << 10) + 100);
        assert!(short.starts_with(b"! First error.") && short.ends_with(b"! Last error.\n"));
        assert!(String::from_utf8_lossy(&short).contains("left out"));
        let small = d.path().join("small.log");
        std::fs::write(&small, "! Only.\n").unwrap();
        assert_eq!(read_capped(&small, 64 << 10), b"! Only.\n");

        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.config.timeout_secs = 0;
        assert_eq!(
            time_limit(&p),
            Duration::from_secs(lemmata_project::DEFAULT_TIMEOUT_SECS),
            "not a day for a downloaded project"
        );
        p.trusted = true;
        assert_eq!(time_limit(&p), Duration::from_secs(60 * 60 * 24));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_covers_all_engine_passes() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let script = |name: &str, body: &str| {
            let p = tools.join(name);
            crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
            p
        };
        let latexmk = script("latexmk", "exit 0\n");
        script(
            "pdflatex",
            "sleep 0.4\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${a#-output-directory=};; esac; done\necho 'Label(s) may have changed. Rerun to get cross-references right.' > $out/main.log\necho pdf > $out/main.pdf\n",
        );
        let mut p = Project::open(d.path()).unwrap();
        p.config.timeout_secs = 1;
        let (_cancel, rx) = oneshot::channel();
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let started = Instant::now();
        let out = build_with(&p, &opts, rx, true, false).await.unwrap();
        assert_eq!(
            out.status,
            Status::Timeout,
            "the whole build must stop at one second"
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn args_respect_config() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        let args: Vec<String> = latexmk_args(&p, false)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"-pdf".to_string()));
        assert!(args.contains(&"-no-shell-escape".to_string()));
        assert!(
            args.contains(&"-norc".to_string()),
            "a project's latexmkrc doesn't run until it is trusted"
        );
        assert_eq!(args.last().unwrap(), "main.tex");

        p.config.engine = lemmata_project::Engine::Lualatex;
        p.config.shell_escape = true;
        let args: Vec<String> = latexmk_args(&p, false)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"-lualatex".to_string()));
        assert!(args.contains(&"-shell-escape".to_string()));
        assert!(args.contains(&"-f".to_string()));
        assert!(!args.iter().any(|a| a.starts_with("-usepretex")));
    }

    #[test]
    fn a_main_file_named_like_an_option_stays_a_file() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.main = "-shell-escape.tex".into();
        let last = |a: Vec<OsString>| a.last().unwrap().to_string_lossy().into_owned();
        assert_eq!(last(latexmk_args(&p, false)), "./-shell-escape.tex");
        assert_eq!(
            last(crate::tectonic::tectonic_args(&p)),
            "./-shell-escape.tex"
        );
        assert_eq!(
            last(
                pass_args(&p, "out", None, false)
                    .into_iter()
                    .map(Into::into)
                    .collect()
            ),
            "./-shell-escape.tex"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_backslash_in_a_main_name_is_kept_on_unix() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.main = "chapter\\1.tex".into();
        let args = pass_args(&p, "out", None, false);
        assert!(args.iter().any(|a| a == "chapter\\1.tex"), "{args:?}");
        assert!(
            !args.iter().any(|a| a.contains("chapter/1.tex")),
            "{args:?}"
        );
    }

    #[test]
    fn draft_and_stop_on_error_change_args() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.config.draft = true;
        p.config.stop_on_error = true;
        let args: Vec<String> = latexmk_args(&p, false)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"-halt-on-error".to_string()));
        assert!(!args.contains(&"-f".to_string()));
        assert!(args.contains(&"-usepretex=\\PassOptionsToPackage{draft}{graphicx}".to_string()));
    }

    #[test]
    fn included_chapters_only_reach_both_build_paths() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        let latexmk = |p: &Project| -> Vec<String> {
            latexmk_args(p, false)
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        // Nothing chosen, or names that are not plain paths: a normal build.
        p.config.include_only = vec!["../x".into(), "a,b".into()];
        assert!(!latexmk(&p).iter().any(|a| a.contains("includeonly")));
        let plain = pass_args(&p, ".lemmata/build", None, false);
        assert_eq!(plain.last().unwrap(), "main.tex");
        assert!(!plain.iter().any(|a| a.starts_with("-jobname")));

        p.config.include_only = vec!["chapters/a".into(), "b".into(), "../x".into()];
        assert!(latexmk(&p).contains(&"-usepretex=\\includeonly{chapters/a,b}".to_string()));
        let direct = pass_args(&p, ".lemmata/build", None, false);
        assert_eq!(
            direct.last().unwrap(),
            "\\includeonly{chapters/a,b}\\input{main.tex}"
        );
        assert!(direct.contains(&"-jobname=main".to_string()));

        p.config.draft = true;
        assert!(
            latexmk(&p).contains(
                &"-usepretex=\\PassOptionsToPackage{draft}{graphicx}\\includeonly{chapters/a,b}"
                    .to_string()
            )
        );
    }

    /// A project whose latexmk and pdflatex only record that they ran (in `calls`) and write a log and PDF.
    /// Either fails, leaving a log, while a file `fail` exists in the project.
    #[cfg(unix)]
    struct Fake {
        dir: tempfile::TempDir,
        tools: PathBuf,
    }

    #[cfg(unix)]
    impl Fake {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("main.tex"), "\\documentclass{article}").unwrap();
            let tools = dir.path().join("tools");
            std::fs::create_dir_all(&tools).unwrap();
            let body = |name: &str| {
                format!(
                    "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; -outdir=*) out=${{a#-outdir=}};; esac; done\necho {name} >> calls\necho done > $out/main.log\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > $out/main.pdf\n[ -f fail ] && exit 1\nexit 0\n"
                )
            };
            for name in ["latexmk", "pdflatex"] {
                let p = tools.join(name);
                crate::test_support::write_exe(&(p), body(name)).unwrap();
            }
            Fake { dir, tools }
        }
        /// Builds after an edit, like a rebuild in the app (with nothing changed, latexmk handles it).
        async fn build(&self) -> Outcome {
            // File times are only a few milliseconds fine; an edit right after a build could look older.
            std::thread::sleep(Duration::from_millis(30));
            let main = self.dir.path().join("main.tex");
            let mut text = std::fs::read_to_string(&main).unwrap_or_default();
            text.push_str("% edit\n");
            std::fs::write(&main, text).unwrap();
            let mut p = Project::open(self.dir.path()).unwrap();
            p.trusted = true; // these exercise the latexmk path
            let opts = BuildOptions {
                latexmk: &self.tools.join("latexmk"),
                bin_dir: Some(&self.tools),
                installer: None,
                miktex: false,
                perl_dir: None,
            };
            let (_tx, rx) = oneshot::channel();
            build(&p, &opts, rx).await.unwrap()
        }
        fn calls(&self) -> String {
            let c = std::fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default();
            let _ = std::fs::remove_file(self.dir.path().join("calls"));
            c.lines().collect::<Vec<_>>().join(" ")
        }
        fn outdir(&self) -> PathBuf {
            self.dir.path().join(".lemmata/build")
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_warm_rebuild_skips_latexmk() {
        let f = Fake::new();
        let first = f.build().await;
        assert_eq!(first.status, Status::Success);
        assert_eq!(f.calls(), "latexmk");
        let second = f.build().await;
        assert_eq!(second.status, Status::Success);
        assert!(second.pdf.is_some() && !second.latexmk_failed);
        assert!(second.diagnostics.is_empty());
        assert_eq!(f.calls(), "pdflatex");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn latexmk_returns_after_a_failure_and_after_clearing_the_cache() {
        let f = Fake::new();
        f.build().await;
        f.calls();
        // The warm build fails and already went on past its errors: no second run by latexmk.
        std::fs::write(f.dir.path().join("fail"), "").unwrap();
        assert_eq!(f.build().await.status, Status::Failed);
        assert_eq!(f.calls(), "pdflatex");
        // It still wrote a PDF, so fixing the error is a direct build too.
        std::fs::remove_file(f.dir.path().join("fail")).unwrap();
        assert_eq!(f.build().await.status, Status::Success);
        assert_eq!(f.calls(), "pdflatex");
        assert_eq!(f.build().await.status, Status::Success);
        assert_eq!(f.calls(), "pdflatex");
        clean(&Project::open(f.dir.path()).unwrap()).unwrap();
        f.build().await;
        assert_eq!(f.calls(), "latexmk");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_latexmkrc_keeps_latexmk_in_charge() {
        for rc in ["latexmkrc", ".latexmkrc"] {
            let f = Fake::new();
            std::fs::write(f.dir.path().join(rc), "$pdflatex = 'x';").unwrap();
            f.build().await;
            f.build().await;
            f.build().await;
            assert_eq!(f.calls(), "latexmk latexmk latexmk", "{rc}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn index_files_keep_latexmk_in_charge() {
        let f = Fake::new();
        f.build().await;
        assert_eq!(f.calls(), "latexmk");
        // BD-2: standard single `main.idx` is handled by `direct_build`, whereas multiple `.idx`
        // files, `.xdy`, or custom `\@newglossary` outputs keep `latexmk` in charge.
        std::fs::write(f.outdir().join("main.idx"), "").unwrap();
        std::fs::write(f.outdir().join("names.idx"), "").unwrap();
        f.build().await;
        assert_eq!(f.calls(), "latexmk");
        std::fs::remove_file(f.outdir().join("names.idx")).unwrap();
        std::fs::write(f.outdir().join("custom.xdy"), "").unwrap();
        f.build().await;
        assert_eq!(f.calls(), "latexmk");
        std::fs::remove_file(f.outdir().join("custom.xdy")).unwrap();
        std::fs::remove_file(f.outdir().join("main.idx")).unwrap();
        f.build().await;
        assert_eq!(f.calls(), "pdflatex");
    }

    /// With real TeX: the second build is direct, and still has the PDF and resolved citations and references.
    #[cfg(unix)]
    #[tokio::test]
    async fn two_real_builds_resolve_citations() {
        let (Ok(pdflatex), Ok(biber), Ok(latexmk)) = (
            which::which("pdflatex"),
            which::which("biber"),
            which::which("latexmk"),
        ) else {
            tex_missing("pdflatex, latexmk or biber");
            return;
        };
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\addbibresource{r.bib}\n\\begin{document}\nSee \\cite{k} and Section~\\ref{s}.\n\\section{A}\\label{s}\n\\printbibliography\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("r.bib"),
            "@book{k, author={Doe, Jane}, title={T}, year={2020}, publisher={P}}\n",
        )
        .unwrap();
        let p = Project::open(d.path()).unwrap();
        let bin = pdflatex.parent().unwrap().to_path_buf();
        let biber_dir = biber.parent().unwrap().to_path_buf();
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&bin),
            installer: None,
            miktex: false,
            perl_dir: Some(&biber_dir),
        };
        for round in 0..2 {
            if round == 1 {
                // A rebuild follows an edit; with nothing changed there is nothing to build.
                std::thread::sleep(Duration::from_millis(30));
                let main = p.root.join(&p.main);
                let text = std::fs::read_to_string(&main).unwrap();
                std::fs::write(&main, format!("{text}% edit\n")).unwrap();
            }
            let (_tx, rx) = oneshot::channel();
            let out = build(&p, &opts, rx).await.unwrap();
            let messages: Vec<&str> = out.diagnostics.iter().map(|x| x.message.as_str()).collect();
            assert_eq!(out.status, Status::Success, "round {round}: {messages:?}");
            assert!(out.pdf.is_some_and(|f| f.is_file()), "round {round}");
            assert!(messages.is_empty(), "round {round}: {messages:?}");
            if round == 0 {
                assert!(p.outdir_abs().join(OK_STAMP).is_file());
            }
        }
    }

    /// A build stopped midway leaves no log, synctex or stamp, and latexmk's record of the last good
    /// build. Back at that text (an undo), the next build must run, not call the old PDF up to date.
    #[cfg(unix)]
    #[tokio::test]
    async fn after_a_stopped_build_undoing_back_still_builds() {
        let (Ok(pdflatex), Ok(latexmk)) = (which::which("pdflatex"), which::which("latexmk"))
        else {
            tex_missing("pdflatex, latexmk or biber");
            return;
        };
        let d = tempfile::tempdir().unwrap();
        let good = "\\documentclass{article}\n\\begin{document}\nHello.\n\\end{document}\n";
        let main = d.path().join("main.tex");
        std::fs::write(&main, good).unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.config.fast_preamble = false;
        let bin = pdflatex.parent().unwrap().to_path_buf();
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&bin),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        let first = build(&p, &opts, rx).await.unwrap();
        assert_eq!(first.status, Status::Success, "{:?}", first.diagnostics);
        // What a run killed while building a broken edit leaves behind.
        let out = p.outdir_abs();
        for f in ["main.log", "main.synctex.gz", OK_STAMP] {
            let _ = std::fs::remove_file(out.join(f));
        }
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(&main, good).unwrap();
        let (_tx, rx) = oneshot::channel();
        assert_eq!(build(&p, &opts, rx).await.unwrap().status, Status::Success);
        assert!(
            out.join("main.synctex.gz").is_file() && p.log_path().is_file(),
            "latexmk didn't run"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_stamp_link_is_not_read() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::os::unix::fs::symlink("/dev/zero", p.outdir_abs().join(OK_STAMP)).unwrap();
        let started = std::time::Instant::now();
        assert!(!up_to_date(&p));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "an endless stamp must not be read"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_cancel_sender_does_not_stop_the_step() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 0.2; exit 0"]);
        let (tx, mut rx) = oneshot::channel::<()>();
        drop(tx);
        let status = run_step(cmd, Duration::from_secs(10), &mut rx)
            .await
            .unwrap();
        assert_eq!(status, Some(Status::Success));
    }

    #[test]
    fn an_edit_saved_during_a_build_still_counts_as_changed() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        let stamp = p.outdir_abs().join(OK_STAMP);
        // Nothing touched since well before the build began: up to date.
        mark_ok(
            &p,
            SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
            &files_hash(&p),
        );
        assert!(!changed_since(&p, &stamp));
        // Saved while the build ran, which then finished.
        let started = SystemTime::now();
        std::fs::write(p.root.join(&p.main), "\\documentclass{article}% edit").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        mark_ok(&p, started, &files_hash(&p));
        assert!(changed_since(&p, &stamp));
    }

    #[test]
    fn a_same_size_edit_with_the_old_mtime_is_not_taken_as_built() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("main.tex");
        std::fs::write(&main, "\\documentclass{article}").unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&main)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.pdf_path(), "pdf").unwrap();
        std::fs::write(p.log_path(), "log").unwrap();
        let files = files_hash(&p);
        mark_ok(
            &p,
            SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
            &files,
        );
        assert!(up_to_date(&p));
        // Same length, and the mtime put back as a tool might: only the ctime tells.
        std::fs::write(&main, "\\documentclass{articlE}").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&main)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(
            !up_to_date(&p),
            "a same-size edit with the old mtime was taken as built"
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_settled_file_versions_are_trusted_from_the_digest_cache() {
        let now = SystemTime::now();
        let old = now - Duration::from_secs(60);
        let version = |mtime: SystemTime, ctime: SystemTime| {
            let c = ctime.duration_since(std::time::UNIX_EPOCH).unwrap();
            FileVersion {
                len: 3,
                mtime: Some(mtime),
                ctime: (c.as_secs() as i64, c.subsec_nanos() as i64),
            }
        };
        assert!(version(old, old).settled());
        assert!(!version(now, now).settled());
        // A rewrite that put the mtime back is still recent by ctime.
        assert!(
            !version(old, now).settled(),
            "a fresh ctime must not be trusted"
        );
    }

    #[test]
    fn a_save_just_before_a_build_is_in_its_pdf_and_one_during_it_is_not() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.pdf_path(), "pdf").unwrap();
        std::fs::write(p.log_path(), "log").unwrap();
        // Autosaved a moment before Ctrl+S built: well inside the times' slack.
        std::fs::write(p.root.join(&p.main), "\\documentclass{article}% a").unwrap();
        let (started, files) = (SystemTime::now(), files_hash(&p));
        mark_ok(&p, started, &files);
        assert!(
            up_to_date(&p),
            "a save just before the build counted as unbuilt"
        );
        // Saved while it ran.
        let (started, files) = (SystemTime::now(), files_hash(&p));
        std::fs::write(p.root.join(&p.main), "\\documentclass{article}% b").unwrap();
        mark_ok(&p, started, &files);
        assert!(
            !up_to_date(&p),
            "an edit made during the build counted as built"
        );
    }

    #[test]
    fn a_deleted_or_old_dated_file_makes_the_pdf_stale() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(d.path().join("ch.tex"), "x").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.pdf_path(), "pdf").unwrap();
        std::fs::write(p.log_path(), "log").unwrap();
        mark_ok(
            &p,
            SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
            &files_hash(&p),
        );
        assert!(up_to_date(&p));
        std::fs::remove_file(d.path().join("ch.tex")).unwrap();
        assert!(!up_to_date(&p), "a deleted include");
        mark_ok(
            &p,
            SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
            &files_hash(&p),
        );
        assert!(up_to_date(&p));
        // Unzipped or synced in, keeping the time it had elsewhere.
        let old = SystemTime::now() - Duration::from_secs(86_400);
        let f = std::fs::File::create(d.path().join("ch.tex")).unwrap();
        f.set_modified(old).unwrap();
        assert!(!up_to_date(&p), "an old-dated new file");
    }

    /// A figure over 1 MB counts by size and time, not by reading it: replaced by one of the same
    /// size, its new time still makes the PDF stale.
    #[test]
    fn a_changed_big_figure_makes_the_pdf_stale() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let fig = d.path().join("photo.png");
        std::fs::write(&fig, vec![1u8; 2 << 20]).unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.pdf_path(), "pdf").unwrap();
        std::fs::write(p.log_path(), "log").unwrap();
        mark_ok(
            &p,
            SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
            &files_hash(&p),
        );
        assert!(up_to_date(&p));
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&fig, vec![2u8; 2 << 20]).unwrap();
        assert!(!up_to_date(&p), "a replaced figure was taken as unchanged");
    }

    /// A project's link to an endless file (/dev/zero) or a huge one is hashed by what it names,
    /// not read to the end.
    #[cfg(unix)]
    #[test]
    fn a_link_to_an_endless_file_is_not_read() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::os::unix::fs::symlink("/dev/zero", d.path().join("data.csv")).unwrap();
        let p = Project::open(d.path()).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(files_hash(&p), files_hash(&p));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn same_size_and_timestamp_content_is_still_stale() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("main.tex");
        std::fs::write(&file, "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.pdf_path(), "pdf").unwrap();
        std::fs::write(p.log_path(), "log").unwrap();
        mark_ok(
            &p,
            SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
            &files_hash(&p),
        );
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, "\\documentclass{articlX}").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(!up_to_date(&p), "different bytes were accepted as current");
    }

    #[test]
    fn a_bib_saved_during_a_build_runs_bibtex_again() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(d.path().join("r.bib"), "@misc{k, title={K}}").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        // What bibtex or biber read, whichever the project uses.
        std::fs::write(out_file(&p, "aux"), "\\citation{k}\n\\bibdata{r}\n").unwrap();
        std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
        let fp = || std::fs::read_to_string(out_file(&p, "lemmata-bib")).ok();
        mark_ok(
            &p,
            SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
            &files_hash(&p),
        );
        assert!(fp().is_some());
        let started = SystemTime::now();
        std::fs::write(d.path().join("r.bib"), "@misc{k, title={Changed}}").unwrap();
        mark_ok(&p, started, &files_hash(&p));
        assert_eq!(fp(), None, "the next build must not skip bibtex");
    }

    #[test]
    fn rewriting_a_bib_with_the_same_entries_does_not_rerun_the_tool() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.config.bib = lemmata_project::Bib::Bibtex;
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(out_file(&p, "aux"), "\\citation{k}\n\\bibdata{r}\n").unwrap();
        let bib = d.path().join("r.bib");
        std::fs::write(&bib, "@misc{k, title={Same}}").unwrap();
        let before = bib_fingerprint(&p, false);
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&bib, "@misc{k, title={Same}}").unwrap();
        assert_eq!(bib_fingerprint(&p, false), before, "same bytes, new time");
        std::fs::write(&bib, "@misc{k, title={Diff}}").unwrap();
        assert_ne!(bib_fingerprint(&p, false), before, "same size, other bytes");
    }

    /// A \cite in an \include'd chapter lands in the chapter's .aux, which main.aux only names.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cite_in_an_included_chapter_runs_bibtex_from_the_build_folder() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.config.bib = lemmata_project::Bib::Bibtex;
        std::fs::create_dir_all(p.outdir_abs().join("chapters")).unwrap();
        std::fs::write(
            out_file(&p, "aux"),
            "\\@input{chapters/a.aux}\n\\bibdata{r}\n\\bibstyle{plain}\n",
        )
        .unwrap();
        let chapter = p.outdir_abs().join("chapters/a.aux");
        std::fs::write(&chapter, "\\citation{k1}\n").unwrap();
        let fp1 = bib_fingerprint(&p, false);
        std::fs::write(&chapter, "\\citation{k1,k2}\n").unwrap();
        assert_ne!(bib_fingerprint(&p, false), fp1);

        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let bibtex = tools.join("bibtex");
        crate::test_support::write_exe(&(bibtex), "#!/bin/sh\npwd > cwd\necho \"$@\" > args\n")
            .unwrap();
        let opts = BuildOptions {
            latexmk: &tools,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_keep, mut rx) = oneshot::channel();
        run_bibliography(&p, &opts, Duration::from_secs(5), &mut rx)
            .await
            .unwrap();
        let out = p.outdir_abs();
        assert_eq!(
            std::fs::read_to_string(out.join("args")).unwrap().trim(),
            "main"
        );
        assert!(out.join("cwd").is_file(), "bibtex ran in the build folder");
    }

    /// latexmk dies without a log (Perl blocked); the engine is run directly, twice because the first log asks for a rerun.
    #[cfg(unix)]
    #[tokio::test]
    async fn builds_without_latexmk_when_it_cannot_start() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let script = |name: &str, body: &str| {
            let p = tools.join(name);
            crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
            p
        };
        let latexmk = script(
            "latexmk",
            "echo 'Windows API error 4551: blocked' >&2\nexit 1\n",
        );
        script(
            "pdflatex",
            "out=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${a#-output-directory=};; esac; done\nn=$(cat .count 2>/dev/null || echo 0); n=$((n+1)); echo $n > .count\nif [ $n -eq 1 ]; then echo 'LaTeX Warning: Label(s) may have changed. Rerun to get cross-references right.' > $out/main.log; else echo done > $out/main.log; fi\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > $out/main.pdf\n",
        );
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true; // these exercise the latexmk path
        let (_tx, rx) = oneshot::channel();
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let out = build(&p, &opts, rx).await.unwrap();
        assert_eq!(out.status, Status::Success);
        assert_eq!(
            std::fs::read_to_string(d.path().join(".count"))
                .unwrap()
                .trim(),
            "2"
        );
        assert!(out.pdf.is_some());
        let note = out
            .diagnostics
            .iter()
            .find(|x| x.message.contains("built with pdflatex directly"))
            .expect("a note about the fallback");
        assert_eq!(note.severity, lemmata_log::Severity::Info);
        assert!(note.message.contains("blocked"), "{}", note.message);
    }

    /// After one fallback, the caller can skip latexmk: this latexmk would leave a marker if it ran.
    #[cfg(unix)]
    #[tokio::test]
    async fn skip_latexmk_goes_straight_to_the_engine() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let script = |name: &str, body: &str| {
            let p = tools.join(name);
            crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
            p
        };
        let latexmk = script("latexmk", "touch latexmk-ran\nexit 1\n");
        script(
            "pdflatex",
            "out=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${a#-output-directory=};; esac; done\necho done > $out/main.log\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > $out/main.pdf\n",
        );
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true; // these exercise the latexmk path
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        let out = build_with(&p, &opts, rx, true, false).await.unwrap();
        assert_eq!(out.status, Status::Success);
        assert!(out.latexmk_failed);
        assert!(!d.path().join("latexmk-ran").exists());
        assert!(
            out.diagnostics
                .iter()
                .any(|x| x.message.contains("built with pdflatex directly"))
        );
    }

    /// Without a working latexmk the engine still goes on past a nonfatal error, so references resolve.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_latexmk_fallback_goes_on_past_a_failed_pass() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let script = |name: &str, body: &str| {
            let p = tools.join(name);
            crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
            p
        };
        let latexmk = script("latexmk", "exit 1\n");
        script(
            "pdflatex",
            "out=.lemmata/build\necho x >> passes\nif [ $(wc -l < passes) -eq 1 ]; then echo 'Label(s) may have changed.' > $out/main.log; echo pdf > $out/main.pdf; exit 1; fi\necho done > $out/main.log\necho pdf > $out/main.pdf\n",
        );
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true;
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        build_with(&p, &opts, rx, false, false).await.unwrap();
        let passes = std::fs::read_to_string(d.path().join("passes")).unwrap();
        assert_eq!(passes.lines().count(), 2, "went on past the failed pass");
    }

    /// A pass that writes a new contents list, or a log asking for "Rerun LaTeX.", gets another pass.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_changed_contents_list_or_a_rerun_request_runs_the_engine_again() {
        // (what the engine writes to the log, a contents list from an earlier build, passes expected)
        let cases = [
            ("ok", None, 2),
            ("ok", Some("a"), 1),
            ("Table widths have changed. Rerun LaTeX.", Some("a"), 2),
        ];
        for (log, old_toc, passes) in cases {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
            let tools = d.path().join("tools");
            std::fs::create_dir_all(&tools).unwrap();
            let engine = tools.join("pdflatex");
            // The second pass of the "rerun" case is silent, so it ends the build.
            crate::test_support::write_exe(&(engine),
                format!(
                    "#!/bin/sh\nout=.lemmata/build\necho x >> passes\nprintf a > $out/main.toc\necho pdf > $out/main.pdf\nif [ $(wc -l < passes) -eq 1 ]; then echo '{log}' > $out/main.log; else echo ok > $out/main.log; fi\n"
                ),
            )
            .unwrap();
            let p = Project::open(d.path()).unwrap();
            assert!(!p.trusted);
            std::fs::create_dir_all(p.outdir_abs()).unwrap();
            if let Some(t) = old_toc {
                std::fs::write(out_file(&p, "toc"), t).unwrap();
            }
            let opts = BuildOptions {
                latexmk: &tools,
                bin_dir: Some(&tools),
                installer: None,
                miktex: false,
                perl_dir: None,
            };
            let (_tx, rx) = oneshot::channel();
            build_with(&p, &opts, rx, false, false).await.unwrap();
            let n = std::fs::read_to_string(d.path().join("passes"))
                .unwrap()
                .lines()
                .count();
            assert_eq!(n, passes, "{log:?} with toc {old_toc:?}");
        }
    }

    /// An untrusted project never reaches latexmk (it runs a project's latexmkrc and builds shell
    /// command lines), and a pass that reports errors doesn't stop the build, as latexmk -f wouldn't.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_untrusted_project_is_built_without_latexmk_and_past_errors() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(d.path().join("latexmkrc"), "").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let script = |name: &str, body: &str| {
            let p = tools.join(name);
            crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
            p
        };
        let latexmk = script("latexmk", "touch latexmk-ran\n");
        // Each pass appends to `passes`; the first asks for a rerun and fails, like an error in nonstop mode.
        script(
            "pdflatex",
            "out=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${a#-output-directory=};; esac; done\necho x >> passes\nif [ $(wc -l < passes) -eq 1 ]; then echo 'Label(s) may have changed.' > $out/main.log; echo pdf > $out/main.pdf; exit 1; fi\necho done > $out/main.log\necho pdf > $out/main.pdf\n",
        );
        let p = Project::open(d.path()).unwrap();
        assert!(!p.trusted);
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        let out = build_with(&p, &opts, rx, false, false).await.unwrap();
        assert!(!d.path().join("latexmk-ran").exists(), "latexmk ran");
        let passes = std::fs::read_to_string(d.path().join("passes")).unwrap();
        assert_eq!(passes.lines().count(), 2, "went on past the failed pass");
        assert_eq!(
            out.status,
            Status::Failed,
            "a pass with errors still counts"
        );
        assert!(
            out.diagnostics
                .iter()
                .any(|x| x.message.contains("latexmkrc")
                    && x.severity == lemmata_log::Severity::Info),
            "says why the latexmkrc was left out: {:?}",
            out.diagnostics
        );
    }

    #[test]
    fn build_time_limits_are_bounded() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        let limit = |p: &Project, secs: u64| {
            let mut p = p.clone();
            p.config.timeout_secs = secs;
            time_limit(&p).as_secs()
        };
        let day = 60 * 60 * 24;
        assert_eq!(limit(&p, u64::MAX), lemmata_project::DEFAULT_TIMEOUT_SECS);
        assert_eq!(limit(&p, 0), lemmata_project::DEFAULT_TIMEOUT_SECS);
        assert_eq!(limit(&p, 10), 10);
        p.trusted = true;
        assert_eq!(limit(&p, u64::MAX), day, "no overflow past the deadline");
        assert_eq!(limit(&p, 0), day);
        assert_eq!(limit(&p, 3600), 3600);
    }

    #[test]
    fn an_untrusted_project_never_gets_shell_escape() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(d.path().join("lemmata.toml"), "shell_escape = true\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        assert!(p.config.shell_escape);
        let r = restrict(&p).expect("a restricted copy");
        assert!(
            pass_args(&r, ".lemmata/build", None, false).contains(&"-no-shell-escape".to_string())
        );
        p.trusted = true;
        assert!(
            restrict(&p).is_none(),
            "a trusted project keeps what it asks for"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_build_folder_that_links_out_of_the_project_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), d.path().join(".lemmata")).unwrap();
        let p = Project::open(d.path()).unwrap();
        assert!(outdir_leaves_project(&p));
        let latexmk = d.path().join("no-latexmk");
        std::fs::write(&latexmk, "").unwrap();
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: None,
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        let e = build_with(&p, &opts, rx, false, true).await.unwrap_err();
        assert!(matches!(e, Error::Refused(_)), "{e}");
        assert!(
            std::fs::read_dir(elsewhere.path())
                .unwrap()
                .next()
                .is_none(),
            "wrote outside"
        );
        // A link that stays inside the project is fine.
        std::fs::remove_file(d.path().join(".lemmata")).unwrap();
        std::fs::create_dir_all(d.path().join("real")).unwrap();
        std::os::unix::fs::symlink(d.path().join("real"), d.path().join(".lemmata")).unwrap();
        assert!(!outdir_leaves_project(&Project::open(d.path()).unwrap()));
    }

    /// With real TeX: a build stopped after its direct pass leaves a newer PDF and file list but
    /// no log; the next build must still run TeX and report the error, not take them as current.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_error_after_a_stopped_build_is_reported() {
        let (Ok(pdflatex), Ok(latexmk)) = (which::which("pdflatex"), which::which("latexmk"))
        else {
            tex_missing("pdflatex, latexmk or biber");
            return; // no TeX on this machine: the CI job with TeX runs this
        };
        let bin = pdflatex.parent().unwrap().to_path_buf();
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("main.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
        )
        .unwrap();
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&bin),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true;
        p.config.fast_preamble = false;
        let (_tx, rx) = oneshot::channel();
        assert_eq!(
            build_with(&p, &opts, rx, false, false)
                .await
                .unwrap()
                .status,
            Status::Success
        );
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\nx\\notacommand\n\\end{document}\n",
        )
        .unwrap();
        // A build stopped after its direct pass: a newer PDF and file list, no log, no stamp.
        let pass = std::process::Command::new(&pdflatex)
            .args(pass_args(&p, &p.config.outdir, None, false))
            .current_dir(d.path())
            .output()
            .unwrap();
        assert!(!pass.status.success());
        let _ = std::fs::remove_file(p.log_path());
        let _ = std::fs::remove_file(p.outdir_abs().join(OK_STAMP));
        let (_tx, rx) = oneshot::channel();
        let out = build_with(&p, &opts, rx, false, false).await.unwrap();
        assert!(
            out.diagnostics
                .iter()
                .any(|d| d.severity == lemmata_log::Severity::Error),
            "{:?} {:?}",
            out.status,
            out.diagnostics
        );
    }

    /// With real TeX: names a shell would act on are passed to the engine as they are, trusted or
    /// not, and ordinary names with umlauts and spaces build in both modes.
    #[cfg(unix)]
    #[tokio::test]
    async fn file_names_never_reach_a_shell_and_unusual_names_build() {
        let (Ok(pdflatex), Ok(latexmk)) = (which::which("pdflatex"), which::which("latexmk"))
        else {
            tex_missing("pdflatex, latexmk or biber");
            return; // no TeX on this machine: the CI job with TeX runs this
        };
        let bin = pdflatex.parent().unwrap().to_path_buf();
        let doc = "\\documentclass{article}\\begin{document}x\\end{document}\n";
        for trusted in [false, true] {
            for (main, outdir) in [
                ("a`touch marker`.tex", ".lemmata/build"),
                ("main.tex", "$(touch marker)"),
                ("Einführung.tex", ".lemmata/build"),
                ("my chapter.tex", "out dir"),
            ] {
                let d = tempfile::tempdir().unwrap();
                std::fs::write(d.path().join(main), doc).unwrap();
                std::fs::write(
                    d.path().join("lemmata.toml"),
                    format!("main = {main:?}\noutdir = {outdir:?}\n"),
                )
                .unwrap();
                let mut p = Project::open(d.path()).unwrap();
                assert_eq!(
                    p.config.outdir, outdir,
                    "{outdir:?} is a folder name like any other"
                );
                p.trusted = trusted;
                let opts = BuildOptions {
                    latexmk: &latexmk,
                    bin_dir: Some(&bin),
                    installer: None,
                    miktex: false,
                    perl_dir: None,
                };
                let (_tx, rx) = oneshot::channel();
                let out = build_with(&p, &opts, rx, false, true).await.unwrap();
                assert!(
                    !d.path().join("marker").exists(),
                    "{main} / {outdir}: a shell ran it"
                );
                assert_eq!(
                    out.status,
                    Status::Success,
                    "{main} / {outdir} (trusted {trusted}): {:?}",
                    out.diagnostics
                );
                assert!(out.pdf.is_some_and(|p| p.is_file()), "{main} / {outdir}");
            }
        }
    }

    /// With real TeX: the direct build needs biber and a second pass to resolve
    /// \ref and \cite, and still reports what really is undefined.
    #[cfg(unix)]
    #[tokio::test]
    async fn direct_build_resolves_references_and_citations() {
        let (Ok(pdflatex), Ok(_), true) = (which::which("pdflatex"), which::which("biber"), true)
        else {
            tex_missing("pdflatex or biber");
            return; // no TeX on this machine: the CI job with TeX runs this
        };
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article");
        let d = tempfile::tempdir().unwrap();
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for e in std::fs::read_dir(from).unwrap().flatten() {
                let (src, dst) = (e.path(), to.join(e.file_name()));
                if src.is_dir() {
                    copy(&src, &dst)
                } else {
                    std::fs::copy(&src, &dst).map(|_| ()).unwrap()
                }
            }
        }
        copy(&fixture, d.path());
        let latexmk = d.path().join("latexmk-fake");
        crate::test_support::write_exe(&(latexmk), "#!/bin/sh\nexit 1\n").unwrap();
        let p = Project::open(d.path()).unwrap();
        let (_tx, rx) = oneshot::channel();
        let bin = pdflatex.parent().unwrap().to_path_buf();
        // biber lives elsewhere on some systems (vendor_perl); put its folder on PATH as the app would.
        let biber_dir = which::which("biber")
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&bin),
            installer: None,
            miktex: false,
            perl_dir: Some(&biber_dir),
        };
        let out = build(&p, &opts, rx).await.unwrap();
        let messages: Vec<&str> = out.diagnostics.iter().map(|x| x.message.as_str()).collect();
        assert!(out.pdf.is_some(), "{messages:?}");
        assert!(
            messages.iter().any(|m| m.contains("nobody2020")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("sec:missing")),
            "{messages:?}"
        );
        assert!(
            !messages
                .iter()
                .any(|m| m.contains("schulman2017ppo") || m.contains("eq:objective")),
            "{messages:?}"
        );
    }

    /// With real TeX and programs that count their starts: a fresh build takes the passes latexmk would,
    /// and an unchanged one starts pdflatex once and biber not at all.
    #[cfg(unix)]
    #[tokio::test]
    async fn direct_build_is_incremental() {
        let (Ok(pdflatex), Ok(biber)) = (which::which("pdflatex"), which::which("biber")) else {
            tex_missing("pdflatex, latexmk or biber");
            return;
        };
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article");
        let d = tempfile::tempdir().unwrap();
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for e in std::fs::read_dir(from).unwrap().flatten() {
                let (src, dst) = (e.path(), to.join(e.file_name()));
                if src.is_dir() {
                    copy(&src, &dst)
                } else {
                    std::fs::copy(&src, &dst).map(|_| ()).unwrap()
                }
            }
        }
        copy(&fixture, d.path());
        // Files saved just before a build count as changed (MTIME_SLACK); a real project's are older.
        fn age(dir: &Path) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                if e.path().is_dir() {
                    age(&e.path());
                } else {
                    let old = SystemTime::now() - Duration::from_secs(60);
                    std::fs::File::options()
                        .write(true)
                        .open(e.path())
                        .unwrap()
                        .set_modified(old)
                        .unwrap();
                }
            }
        }
        let tools = tempfile::tempdir().unwrap();
        let calls = tools.path().join("calls");
        let wrap = |name: &str, real: &Path| {
            let p = tools.path().join(name);
            crate::test_support::write_exe(
                &(p),
                format!(
                    "#!/bin/sh\necho {name} >> {}\nexec {} \"$@\"\n",
                    calls.display(),
                    real.display()
                ),
            )
            .unwrap();
        };
        wrap("pdflatex", &pdflatex);
        wrap("biber", &biber);
        let latexmk = d.path().join("latexmk-fake");
        crate::test_support::write_exe(&(latexmk), "#!/bin/sh\nexit 1\n").unwrap();
        age(d.path());
        let mut p = Project::open(d.path()).unwrap();
        // A precompiled preamble is made with pdflatex in the background, which would count too.
        p.config.fast_preamble = false;
        let count = |name: &str| {
            std::fs::read_to_string(&calls)
                .unwrap_or_default()
                .lines()
                .filter(|l| *l == name)
                .count()
        };
        let run = || async {
            let (_tx, rx) = oneshot::channel();
            let opts = BuildOptions {
                latexmk: &latexmk,
                bin_dir: Some(tools.path()),
                installer: None,
                miktex: false,
                perl_dir: None,
            };
            build(&p, &opts, rx).await.unwrap()
        };
        let first = run().await;
        assert!(
            first.pdf.is_some(),
            "{:?} {:?}",
            first.status,
            first.diagnostics
        );
        let (latex_first, biber_first) = (count("pdflatex"), count("biber"));
        assert_eq!(biber_first, 1, "biber runs once on a fresh build");
        assert!(
            (2..=3).contains(&latex_first),
            "a fresh build needs two or three passes, not {latex_first}"
        );
        run().await;
        assert_eq!(
            count("pdflatex") - latex_first,
            0,
            "an unchanged project isn't built again"
        );
        assert_eq!(count("biber"), biber_first, "and biber is not asked again");
        // A new citation changes what biber reads, so it runs again.
        std::thread::sleep(Duration::from_millis(30)); // file times are only a few ms fine
        let text = std::fs::read_to_string(d.path().join("chapters/method.tex")).unwrap();
        std::fs::write(
            d.path().join("chapters/method.tex"),
            text.replace("schulman2017ppo", "schulman2017ppo,mnih2015human"),
        )
        .unwrap();
        run().await;
        assert_eq!(count("biber"), biber_first + 1);
    }

    #[test]
    fn miktex_installs_packages_unattended() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        // Untrusted MiKTeX builds disable interactive/unsolicited package installation and set
        // `--max-print-line=10000` (`BD-6`, `EGM-B2`).
        let untrusted_args: Vec<String> = latexmk_args(&p, true)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(untrusted_args.contains(
            &"-pdflatex=pdflatex --disable-installer --max-print-line=10000 %O %S".to_string()
        ));
        assert_eq!(untrusted_args.last().unwrap(), "main.tex");
        let untrusted_direct = pass_args(&p, ".lemmata/build", None, true);
        assert!(untrusted_direct.contains(&"--max-print-line=10000".to_string()));
        assert!(untrusted_direct.contains(&"--disable-installer".to_string()));
        assert!(untrusted_direct.contains(&"--output-directory=.lemmata/build".to_string()));

        // Trusted MiKTeX builds enable unattended package installation and still cap print width.
        p.trusted = true;
        let trusted_args: Vec<String> = latexmk_args(&p, true)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(trusted_args.contains(
            &"-pdflatex=pdflatex --enable-installer --max-print-line=10000 %O %S".to_string()
        ));
        let trusted_direct = pass_args(&p, ".lemmata/build", None, true);
        assert!(trusted_direct.contains(&"--max-print-line=10000".to_string()));
        assert!(trusted_direct.contains(&"--enable-installer".to_string()));
        assert!(trusted_direct.contains(&"--output-directory=.lemmata/build".to_string()));
    }

    #[test]
    fn tail_cuts_on_a_character_boundary() {
        assert_eq!(tail_of("abcdef", 3), "def");
        assert_eq!(tail_of("aéé", 3), "é");
        assert_eq!(tail_of("ab", 10), "ab");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_bibliography_run_is_not_cached() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
        std::fs::write(out_file(&p, "bbl"), "old").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let biber = tools.join("biber");
        crate::test_support::write_exe(&(biber), "#!/bin/sh\necho x >> calls\nexit 1\n").unwrap();
        let opts = BuildOptions {
            latexmk: &tools,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_keep, mut rx) = oneshot::channel();
        for _ in 0..2 {
            let _ = run_bibliography(&p, &opts, Duration::from_secs(1), &mut rx)
                .await
                .unwrap();
        }
        assert!(
            !out_file(&p, "lemmata-bib").exists(),
            "failure was stamped as success"
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("calls"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    /// A bibliography tool that cannot start is named in the error and does not stop the build.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_bibliography_tool_that_cannot_start_is_skipped() {
        use std::os::unix::fs::PermissionsExt;
        let (_keep, mut rx) = oneshot::channel();
        let err = run_step(
            Command::new("/nonexistent/biber"),
            Duration::from_secs(1),
            &mut rx,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("biber") && !err.contains("latexmk"), "{err}");

        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let biber = tools.join("biber");
        std::fs::write(&biber, "").unwrap(); // not executable
        std::fs::set_permissions(&biber, std::fs::Permissions::from_mode(0o644)).unwrap();
        let opts = BuildOptions {
            latexmk: &tools,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let r = run_bibliography(&p, &opts, Duration::from_secs(1), &mut rx).await;
        assert!(matches!(r, Ok(Bib::Skipped)));
    }

    /// latexmk exits 1 without ever writing a log: the build must say why.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_latexmk_that_never_reaches_tex_is_explained() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let fake = d.path().join("fake-latexmk");
        crate::test_support::write_exe(
            &(fake),
            "#!/bin/sh\necho 'perl: command not found' >&2\nexit 1\n",
        )
        .unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true; // these exercise the latexmk path
        let (_tx, rx) = oneshot::channel();
        let opts = BuildOptions {
            latexmk: &fake,
            bin_dir: Some(d.path()), // no engine in there: nothing to fall back to
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let out = build(&p, &opts, rx).await.unwrap();
        assert_eq!(out.status, Status::Failed);
        assert_eq!(out.diagnostics.len(), 1);
        assert!(out.diagnostics[0].message.contains("Perl"));
    }

    #[test]
    fn clean_keeps_the_pdf_and_never_removes_sources() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        prepare_outdir(&p);
        let out = p.outdir_abs();
        std::fs::write(out.join("main.aux"), "").unwrap();
        std::fs::write(out.join("main.log"), "").unwrap();
        std::fs::write(out.join("notes.tex"), "a source that ended up here").unwrap();
        std::fs::create_dir_all(out.join("chapters")).unwrap();
        std::fs::write(p.pdf_path(), "pdf").unwrap();
        assert_eq!(
            clean(&p).unwrap(),
            3,
            "aux, log and the now-empty mirror folder"
        );
        assert!(p.pdf_path().exists());
        assert!(out.join("notes.tex").exists());
        assert!(!out.join("main.aux").exists());
        assert!(!out.join("chapters").exists());

        // A build folder that is the project itself is refused outright.
        p.config.outdir = ".".into();
        assert!(clean(&p).is_err());
        assert!(d.path().join("main.tex").exists());
    }

    #[cfg(unix)]
    #[test]
    fn clean_refuses_a_build_folder_that_links_outside() {
        let d = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("thesis.log"), "keep me").unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::create_dir(d.path().join(".lemmata")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), d.path().join(".lemmata/build")).unwrap();
        let p = Project::open(d.path()).unwrap();
        assert!(clean(&p).is_err());
        assert!(elsewhere.path().join("thesis.log").exists());
    }

    #[test]
    fn clean_refuses_a_folder_lemmata_did_not_create() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        // A folder of the user's own; Lemmata's default .lemmata/build is always its own.
        std::fs::write(d.path().join("lemmata.toml"), "outdir = \"out\"\n").unwrap();
        let p = Project::open(d.path()).unwrap();
        // The folder exists and holds an artefact-looking file, but no build ever prepared it.
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.outdir_abs().join("mine.log"), "keep me").unwrap();
        assert!(clean(&p).is_err());
        assert!(p.outdir_abs().join("mine.log").exists());
        // A build into someone's folder does not make it Lemmata's.
        prepare_outdir(&p);
        assert!(clean(&p).is_err());
        assert!(p.outdir_abs().join("mine.log").exists());
        std::fs::remove_file(p.outdir_abs().join("mine.log")).unwrap();
        prepare_outdir(&p);
        std::fs::write(p.outdir_abs().join("main.log"), "").unwrap();
        assert_eq!(clean(&p).unwrap(), 1);
        assert!(
            p.outdir_abs().join(MARKER).exists(),
            "the marker survives a clean"
        );
    }

    #[test]
    fn outputs_are_flat_in_the_build_folder() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(d.path().join("lemmata.toml"), "main = \"src/main.tex\"\n").unwrap();
        let p = Project::open(d.path()).unwrap();
        assert_eq!(p.main, Path::new("src/main.tex"));
        for ext in ["blg", "bbl", "log", "pdf", "lemmata-bib"] {
            assert_eq!(
                out_file(&p, ext),
                p.outdir_abs().join(format!("main.{ext}"))
            );
        }
        assert_eq!(out_file(&p, "pdf"), p.pdf_path());
        assert_eq!(out_file(&p, "log"), p.log_path());
    }

    /// latexmk writes the .blg flat even for src/main.tex; its errors must reach the user.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_blg_of_a_main_file_in_a_subfolder_is_read() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(d.path().join("lemmata.toml"), "main = \"src/main.tex\"\n").unwrap();
        let fake = d.path().join("fake-latexmk");
        crate::test_support::write_exe(&(fake),
            "#!/bin/sh\nout=.lemmata/build\necho x > $out/main.log\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > $out/main.pdf\necho \"ERROR - BibTeX subsystem: Cannot find 'refs.bib'\" > $out/main.blg\n",
        )
        .unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true; // these exercise the latexmk path
        assert_eq!(p.config.outdir, ".lemmata/build");
        let (_tx, rx) = oneshot::channel();
        let opts = BuildOptions {
            latexmk: &fake,
            bin_dir: None,
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let out = build(&p, &opts, rx).await.unwrap();
        assert!(out.pdf.is_some());
        assert!(
            out.diagnostics
                .iter()
                .any(|x| x.message.contains("refs.bib")),
            "{:?}",
            out.diagnostics
        );
    }

    /// With the build folder "build", an error in builder.tex keeps its file and line.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_that_only_starts_like_the_build_folder_keeps_its_location() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(d.path().join("lemmata.toml"), "outdir = \"build\"\n").unwrap();
        let fake = d.path().join("fake-latexmk");
        crate::test_support::write_exe(&(fake),
            "#!/bin/sh\nprintf './builder.tex:12: Undefined control sequence.\\nl.12 \\\\foo\\n' > build/main.log\necho pdf > build/main.pdf\nexit 1\n",
        )
        .unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true;
        let (_tx, rx) = oneshot::channel();
        let opts = BuildOptions {
            latexmk: &fake,
            bin_dir: None,
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let out = build(&p, &opts, rx).await.unwrap();
        assert!(
            out.diagnostics
                .iter()
                .any(|x| x.file.as_deref() == Some("./builder.tex") && x.line == Some(12)),
            "{:?}",
            out.diagnostics
        );
    }

    fn blg_project(d: &Path) -> Project {
        std::fs::write(d.join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        p
    }

    fn undefined_cite() -> Diagnostic {
        Diagnostic {
            severity: lemmata_log::Severity::Warning,
            kind: lemmata_log::Kind::UndefinedCitation { key: "k".into() },
            file: None,
            line: None,
            message: "Citation `k' undefined".into(),
            hint: None,
            fix: None,
            secondary: false,
        }
    }

    #[test]
    fn a_bib_error_is_kept_next_to_any_other_warning() {
        let d = tempfile::tempdir().unwrap();
        let p = blg_project(d.path());
        std::fs::write(
            out_file(&p, "blg"),
            "ERROR - BibTeX subsystem: Cannot find 'refs.bib'",
        )
        .unwrap();
        let mut diags = vec![Diagnostic {
            kind: lemmata_log::Kind::Other,
            message: "There were undefined references.".into(),
            ..undefined_cite()
        }];
        merge_blg(&p, &mut diags, SystemTime::now() - Duration::from_secs(60));
        assert!(
            diags.iter().any(|x| x.message.contains("refs.bib")),
            "{diags:?}"
        );
    }

    #[test]
    fn the_blg_of_a_skipped_biber_run_is_still_read() {
        let d = tempfile::tempdir().unwrap();
        let mut p = blg_project(d.path());
        p.config.bib = lemmata_project::Bib::Biber;
        std::fs::write(out_file(&p, "bcf"), "cites").unwrap();
        std::fs::write(
            out_file(&p, "blg"),
            "WARN - I didn't find a database entry for 'k'",
        )
        .unwrap();
        let old = SystemTime::now() - Duration::from_secs(600);
        let run = |p: &Project| {
            let mut diags = vec![undefined_cite()];
            merge_blg(p, &mut diags, SystemTime::now());
            diags
        };
        std::fs::File::options()
            .write(true)
            .open(out_file(&p, "blg"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        // No stamp: biber did not run on this input.
        let diags = run(&p);
        assert!(diags[0].hint.as_deref().unwrap().contains("did not run"));
        std::fs::write(
            out_file(&p, "lemmata-bib"),
            bib_fingerprint(&p, true).unwrap(),
        )
        .unwrap();
        let diags = run(&p);
        assert!(
            !diags[0]
                .hint
                .clone()
                .unwrap_or_default()
                .contains("did not run")
        );
    }

    #[test]
    fn freshness_allows_two_seconds_of_slack() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("x.log");
        std::fs::write(&f, "").unwrap();
        let started = SystemTime::now();
        let set = |ago: u64| {
            let t = started - Duration::from_secs(ago);
            std::fs::File::options()
                .write(true)
                .open(&f)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        set(1);
        assert!(written_since(&f, started));
        set(5);
        assert!(!written_since(&f, started));
        assert!(!written_since(&d.path().join("missing"), started));
    }

    /// A build that ignores SIGTERM must still be stopped within a few seconds, by timeout and by cancel.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_build_that_ignores_sigterm_is_still_stopped() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let fake = d.path().join("fake-latexmk");
        crate::test_support::write_exe(&(fake), "#!/bin/sh\ntrap '' TERM\nsleep 60\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true; // these exercise the latexmk path
        p.config.timeout_secs = 1;
        let opts = BuildOptions {
            latexmk: &fake,
            bin_dir: None,
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let t = Instant::now();
        let (_tx, rx) = oneshot::channel();
        let out = build(&p, &opts, rx).await.unwrap();
        assert_eq!(out.status, Status::Timeout);
        assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());

        p.config.timeout_secs = 0;
        let t = Instant::now();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = tx.send(());
        });
        let out = build(&p, &opts, rx).await.unwrap();
        assert_eq!(out.status, Status::Cancelled);
        assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
    }

    /// A project built with this machine's TeX, for the precompiled preamble. None without
    /// pdflatex, latexmk or mylatexformat (the CI job with TeX runs these).
    #[cfg(unix)]
    struct Real {
        dir: tempfile::TempDir,
        latexmk: PathBuf,
        bin: PathBuf,
    }

    #[cfg(unix)]
    impl Real {
        fn new(main: &str, toml: &str) -> Option<Self> {
            let (Ok(pdflatex), Ok(latexmk)) = (which::which("pdflatex"), which::which("latexmk"))
            else {
                tex_missing("pdflatex or latexmk");
                return None;
            };
            let has_mylatexformat = std::process::Command::new("kpsewhich")
                .arg("mylatexformat.ltx")
                .output()
                .is_ok_and(|o| !o.stdout.is_empty());
            if !has_mylatexformat {
                tex_missing("mylatexformat");
                return None;
            }
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("main.tex"), main).unwrap();
            std::fs::write(dir.path().join("lemmata.toml"), toml).unwrap();
            let bin = pdflatex.parent().unwrap().to_path_buf();
            Some(Real { dir, latexmk, bin })
        }
        fn project(&self) -> Project {
            let mut p = Project::open(self.dir.path()).unwrap();
            p.trusted = true;
            p
        }
        fn edit(&self, from: &str, to: &str) {
            // File times are only a few milliseconds fine; an edit right after a build could look older.
            std::thread::sleep(Duration::from_millis(30));
            let main = self.dir.path().join("main.tex");
            let text = std::fs::read_to_string(&main).unwrap();
            assert!(text.contains(from), "{from}");
            std::fs::write(&main, text.replacen(from, to, 1)).unwrap();
        }
        /// Builds after an edit to the body, as a rebuild in the app.
        async fn build(&self) -> Outcome {
            self.edit("\\end{document}", "\\end{document}\n% edit");
            let opts = BuildOptions {
                latexmk: &self.latexmk,
                bin_dir: Some(&self.bin),
                installer: None,
                miktex: false,
                perl_dir: None,
            };
            let (_tx, rx) = oneshot::channel();
            build(&self.project(), &opts, rx).await.unwrap()
        }
        fn used_format(&self) -> bool {
            format::was_used(
                &std::fs::read_to_string(self.project().log_path()).unwrap_or_default(),
            )
        }
        /// Waits for the background work to settle on the current preamble: usable or not.
        async fn verdict(&self) -> bool {
            for _ in 0..600 {
                if let Some(ok) = format::recorded(&self.project(), &self.bin.join("pdflatex")) {
                    return ok;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("no verdict on the precompiled preamble within a minute");
        }
        fn errors(out: &Outcome) -> Vec<&str> {
            out.diagnostics
                .iter()
                .filter(|d| d.severity == lemmata_log::Severity::Error)
                .map(|d| d.message.as_str())
                .collect()
        }
    }

    /// The case that once moved the title up by 12.7pt: \vspace* at the top of the first page.
    #[cfg(unix)]
    const TITLEPAGE: &str = "\\documentclass{article}\n\\PackageWarningNoLine{demo}{said in the preamble}\n\\begin{document}\n\\begin{titlepage}\\vspace*{3cm}{\\Huge Title\\par}\\end{titlepage}\nText.\n\\end{document}\n";

    #[cfg(unix)]
    #[tokio::test]
    async fn a_warm_rebuild_starts_from_the_checked_preamble() {
        let Some(r) = Real::new(TITLEPAGE, "") else {
            return;
        };
        let first = r.build().await;
        assert_eq!(first.status, Status::Success);
        assert!(!r.used_format(), "the first build has no format yet");
        assert!(r.verdict().await, "the title page comes out the same");
        let fmt = r.project().outdir_abs().join("fmt/main.fmt");
        assert!(fmt.is_file());
        let second = r.build().await;
        assert_eq!(second.status, Status::Success);
        assert!(second.pdf.is_some());
        assert!(r.used_format());
        // What the preamble said is still reported, though this run never read the preamble.
        assert!(
            second
                .diagnostics
                .iter()
                .any(|d| d.message.contains("said in the preamble")),
            "{:?}",
            second.diagnostics
        );
        assert_eq!(first.diagnostics.len(), second.diagnostics.len());
        // A deliberate Recompile builds without it.
        let opts = BuildOptions {
            latexmk: &r.latexmk,
            bin_dir: Some(&r.bin),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        r.edit("Text.", "More text.");
        let (_tx, rx) = oneshot::channel();
        let forced = build_with(&r.project(), &opts, rx, false, true)
            .await
            .unwrap();
        assert_eq!(forced.status, Status::Success);
        assert!(!r.used_format());
        // Clearing the cache removes it.
        clean(&r.project()).unwrap();
        assert!(!fmt.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn changing_the_preamble_or_a_file_it_reads_drops_the_format() {
        let Some(r) = Real::new(
            "\\documentclass{article}\n\\input{macros}\n\\begin{document}\n\\x\n\\end{document}\n",
            "",
        ) else {
            return;
        };
        std::fs::write(r.dir.path().join("macros.tex"), "\\newcommand\\x{one}\n").unwrap();
        assert_eq!(r.build().await.status, Status::Success);
        assert!(r.verdict().await);
        r.build().await;
        assert!(r.used_format());

        r.edit(
            "\\begin{document}",
            "\\usepackage{amsmath}\n\\begin{document}",
        );
        let out = r.build().await;
        assert_eq!(out.status, Status::Success);
        assert!(!r.used_format(), "the old format holds the old preamble");
        assert!(r.verdict().await, "a new one is made");
        r.build().await;
        assert!(r.used_format());

        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(r.dir.path().join("macros.tex"), "\\newcommand\\x{two}\n").unwrap();
        let out = r.build().await;
        assert_eq!(out.status, Status::Success);
        assert!(!r.used_format(), "macros.tex changed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_preamble_a_format_cannot_hold_is_never_used() {
        // Map lines are not kept in a format; an object written at once goes missing from the PDF.
        for preamble in [
            "\\pdfmapline{=cmr10 CMR10 <cmr10.pfb}",
            "\\immediate\\pdfobj{<< /Lemmata 1 >>}",
        ] {
            let Some(r) = Real::new(
                &format!(
                    "\\documentclass{{article}}\n{preamble}\n\\begin{{document}}\nA\n\\end{{document}}\n"
                ),
                "",
            ) else {
                return;
            };
            assert_eq!(r.build().await.status, Status::Success);
            assert!(!r.verdict().await, "{preamble}");
            let out = r.build().await;
            assert_eq!(out.status, Status::Success);
            assert!(!r.used_format(), "{preamble}");
            assert!(!r.project().outdir_abs().join("fmt/main.fmt").exists());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn draft_and_xelatex_builds_never_use_a_format() {
        let doc = "\\documentclass{article}\n\\begin{document}\nA\n\\end{document}\n";
        let Some(r) = Real::new(doc, "") else {
            return;
        };
        r.build().await;
        assert!(r.verdict().await);
        std::fs::write(r.dir.path().join("lemmata.toml"), "draft = true\n").unwrap();
        let out = r.build().await;
        assert_eq!(out.status, Status::Success);
        assert!(!r.used_format(), "draft");

        if which::which("xelatex").is_err() {
            return;
        }
        let Some(r) = Real::new(doc, "engine = \"xelatex\"\n") else {
            return;
        };
        r.build().await;
        let out = r.build().await;
        assert_eq!(out.status, Status::Success);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!r.used_format());
        assert!(!r.project().outdir_abs().join("fmt").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_broken_format_or_preamble_falls_back_cleanly() {
        let Some(r) = Real::new(TITLEPAGE, "") else {
            return;
        };
        r.build().await;
        assert!(r.verdict().await);
        // A format that dies: the build is redone without it, shows no error of its own, and drops it.
        let fmt = r.project().outdir_abs().join("fmt/main.fmt");
        std::fs::write(&fmt, "not a format").unwrap();
        let out = r.build().await;
        assert_eq!(out.status, Status::Success, "{:?}", Real::errors(&out));
        assert!(Real::errors(&out).is_empty(), "{:?}", Real::errors(&out));
        assert!(!r.used_format());
        assert_eq!(
            format::recorded(&r.project(), &r.bin.join("pdflatex")),
            Some(false)
        );

        // A preamble error is reported as without a format.
        r.edit(
            "\\begin{document}",
            "\\usepackage{lemmata-no-such-package}\n\\begin{document}",
        );
        let out = r.build().await;
        assert_eq!(out.status, Status::Failed);
        assert!(!r.used_format());
        assert!(
            out.diagnostics.iter().any(|d| matches!(
                &d.kind,
                lemmata_log::Kind::MissingFile { name } if name.contains("lemmata-no-such-package")
            )),
            "{:?}",
            out.diagnostics
        );
    }

    #[test]
    fn refuse_unsafe_and_pretex_reject_tex_active_main_filenames() {
        // BUG-027: TeX-active chars (`{`, `}`, `%`, `#`, `~`, `\`) in `project.main` must be
        // refused when `draft` or `include_only` is active, and bypassed in `pass_args`/`latexmk_args`.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let base = Project::open(d.path()).unwrap();

        let mut bad_names = vec![
            "draft} \\typeout{INJECTED} %.tex",
            "report%1.tex",
            "a{b}.tex",
            "a}b.tex",
            "a#1.tex",
            "a~1.tex",
        ];
        #[cfg(not(windows))]
        bad_names.push(r"a\b.tex");

        for name in bad_names {
            let mut p = base.clone();
            p.main = PathBuf::from(name);

            // Without draft/include_only, pretex is empty so `refuse_unsafe` allows it.
            assert!(refuse_unsafe(&p).is_ok(), "non-pretex {name:?}");

            // With draft enabled, `refuse_unsafe` rejects it with a clear diagnostic.
            p.config.draft = true;
            let err = refuse_unsafe(&p).unwrap_err();
            assert!(matches!(err, Error::Refused(_)), "{name:?}: {err}");
            assert!(
                !pass_args(&p, ".lemmata/build", None, false)
                    .iter()
                    .any(|a| a.contains("\\input{")),
                "pass_args must bypass pretex wrapper for {name:?}"
            );
            assert!(
                !latexmk_args(&p, false)
                    .iter()
                    .any(|a| a.to_string_lossy().starts_with("-usepretex")),
                "latexmk_args must bypass -usepretex for {name:?}"
            );

            // Same for `include_only`.
            p.config.draft = false;
            p.config.include_only = vec!["chapters/a".into()];
            assert!(
                matches!(refuse_unsafe(&p), Err(Error::Refused(_))),
                "include_only {name:?}"
            );
        }

        // Normal subdir main file with draft/include_only still works.
        let mut ok = base;
        ok.main = PathBuf::from("chapters").join("main.tex");
        ok.config.draft = true;
        assert!(refuse_unsafe(&ok).is_ok());
        assert!(
            pass_args(&ok, ".lemmata/build", None, false)
                .iter()
                .any(|a| a.contains("\\input{chapters/main.tex}"))
        );
    }

    #[test]
    fn outdir_leaves_project_rejects_traversal_through_missing_prefix() {
        // BUG-100: `missing/../../outside` must be rejected even though `missing` does not exist.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let base = Project::open(d.path()).unwrap();

        for bad in [
            "missing/../../outside",
            "../outside",
            "..",
            ".",
            "./",
            "/tmp/outside",
            "a/../b",
        ] {
            let mut p = base.clone();
            p.config.outdir = bad.into();
            assert!(
                outdir_leaves_project(&p),
                "expected outdir_leaves_project({bad:?}) == true"
            );
            assert!(
                matches!(refuse_unsafe(&p), Err(Error::Refused(_))),
                "expected refuse_unsafe to reject {bad:?}"
            );
        }
    }

    fn valid_pdf_bytes(tag: &str) -> Vec<u8> {
        let mut out = format!("%PDF-1.4\n% {tag}\n").into_bytes();
        while out.len() < 80 {
            out.push(b'0');
        }
        out.extend_from_slice(b"\n%%EOF\n");
        out
    }

    #[test]
    fn bd_1_bib_auto_resolves_fls_bcf_aux_bibdata_and_cleans_stale_bcf() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        assert_eq!(p.config.bib, lemmata_project::Bib::Auto);
        std::fs::create_dir_all(p.outdir_abs()).unwrap();

        // latexmk receives `-bibtex` for Auto and Bibtex, and omits it for Biber.
        let has_bibtex_flag = |p: &Project| {
            latexmk_args(p, false)
                .iter()
                .any(|a| a.to_string_lossy() == "-bibtex")
        };
        assert!(has_bibtex_flag(&p));
        p.config.bib = lemmata_project::Bib::Bibtex;
        assert!(has_bibtex_flag(&p));
        p.config.bib = lemmata_project::Bib::Biber;
        assert!(!has_bibtex_flag(&p));
        p.config.bib = lemmata_project::Bib::Auto;

        // Nothing written yet -> None.
        assert_eq!(resolve_bib_backend(&p), ResolvedBib::None);

        // .fls records OUTPUT main.bcf and main.bcf exists -> Biber.
        std::fs::write(
            out_file(&p, "fls"),
            "PWD /tmp\nOUTPUT .lemmata/build/main.aux\nOUTPUT .lemmata/build/main.bcf\n",
        )
        .unwrap();
        std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
        assert_eq!(resolve_bib_backend(&p), ResolvedBib::Biber);

        // Switching from biblatex to BibTeX: pass 0 .fls no longer outputs main.bcf,
        // main.aux has \bibdata{refs}, and stale main.bcf is left over -> resolves BibTeX
        // and deletes the stale main.bcf!
        std::fs::write(
            out_file(&p, "fls"),
            "PWD /tmp\nOUTPUT .lemmata/build/main.aux\n",
        )
        .unwrap();
        std::fs::write(out_file(&p, "aux"), "\\relax\n\\bibdata{refs}\n").unwrap();
        assert_eq!(resolve_bib_backend(&p), ResolvedBib::Bibtex);
        assert!(!out_file(&p, "bcf").exists(), "stale .bcf must be deleted");

        // \bibdata inside an \@input chapter .aux is also detected.
        std::fs::create_dir_all(p.outdir_abs().join("chapters")).unwrap();
        std::fs::write(out_file(&p, "aux"), "\\relax\n\\@input{chapters/ch1.aux}\n").unwrap();
        std::fs::write(
            p.outdir_abs().join("chapters/ch1.aux"),
            "\\citation{k}\n\\bibdata{refs}\n",
        )
        .unwrap();
        assert_eq!(resolve_bib_backend(&p), ResolvedBib::Bibtex);

        // Explicit config overrides auto detection.
        p.config.bib = lemmata_project::Bib::Biber;
        assert_eq!(resolve_bib_backend(&p), ResolvedBib::Biber);
    }

    #[test]
    fn bd_1_magic_bib_respected_when_unset_and_overridden_by_lemmata_toml() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "% !BIB TS-program = bibtex\n\\documentclass{article}\n",
        )
        .unwrap();
        let p = Project::open(d.path()).unwrap();
        assert_eq!(p.config.bib, lemmata_project::Bib::Auto);
        assert_eq!(resolve_bib_backend(&p), ResolvedBib::Bibtex);

        std::fs::write(
            d.path().join("main.tex"),
            "% !BIB program = biber\n\\documentclass{article}\n",
        )
        .unwrap();
        assert_eq!(resolve_bib_backend(&p), ResolvedBib::Biber);

        // Explicitly writing `bib = "auto"` in lemmata.toml suppresses the magic comment.
        std::fs::write(d.path().join("lemmata.toml"), "bib = \"auto\"\n").unwrap();
        let p_auto = Project::open(d.path()).unwrap();
        assert_eq!(p_auto.config.bib, lemmata_project::Bib::Auto);
        assert_eq!(resolve_bib_backend(&p_auto), ResolvedBib::None);
    }

    #[test]
    fn bd_1_bib_fingerprint_prefix_invalidates_on_backend_switch() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
        std::fs::write(
            out_file(&p, "aux"),
            "\\relax\n\\citation{k}\n\\bibdata{refs}\n",
        )
        .unwrap();
        let fp_biber = bib_fingerprint(&p, true).unwrap();
        let fp_bibtex = bib_fingerprint(&p, false).unwrap();
        assert!(fp_biber.starts_with("biber:"), "{fp_biber}");
        assert!(fp_bibtex.starts_with("bibtex:"), "{fp_bibtex}");
        assert_ne!(fp_biber, fp_bibtex);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_1_untrusted_natbib_project_builds_citations_with_bib_auto() {
        let (Ok(pdflatex), Ok(bibtex)) = (which::which("pdflatex"), which::which("bibtex")) else {
            tex_missing("pdflatex or bibtex");
            return;
        };
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("refs.bib"),
            "@article{k, author={Doe, Jane}, title={Title}, journal={J}, year={2024}}\n",
        )
        .unwrap();
        // Backdate refs.bib past MTIME_SLACK so mark_ok_with_tree records `lemmata-bib`
        // rather than treating refs.bib as edited mid-build.
        let old = SystemTime::now() - Duration::from_secs(10);
        std::fs::File::options()
            .write(true)
            .open(d.path().join("refs.bib"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nSee \\cite{k}.\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n",
        )
        .unwrap();
        let p = Project::open(d.path()).unwrap();
        assert!(!p.trusted);
        assert_eq!(p.config.bib, lemmata_project::Bib::Auto);
        let bin = pdflatex.parent().unwrap().to_path_buf();
        let bib_dir = bibtex.parent().unwrap().to_path_buf();
        let opts = BuildOptions {
            latexmk: Path::new("/nonexistent/latexmk"),
            bin_dir: Some(&bin),
            installer: None,
            miktex: false,
            perl_dir: Some(&bib_dir),
        };
        let (_tx, rx) = oneshot::channel();
        let out = build(&p, &opts, rx).await.unwrap();
        assert_eq!(out.status, Status::Success, "{:?}", out.diagnostics);
        assert!(
            !out.diagnostics
                .iter()
                .any(|d| matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. })),
            "untrusted Bib::Auto BibTeX citations must resolve: {:?}",
            out.diagnostics
        );
        assert!(
            std::fs::read_to_string(out_file(&p, "lemmata-bib"))
                .unwrap_or_default()
                .starts_with("bibtex:")
        );
    }

    #[test]
    fn bd_2_needs_latexmk_for_indices_detects_custom_glossaries_xdy_and_multi_idx() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\makeglossaries\n\\newglossaryentry{a}{name=a,description=b}\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
        let p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();

        // Standard single idx, nlo, glo, acn + standard \@newglossary entries -> direct_build OK.
        std::fs::write(out_file(&p, "idx"), "\\indexentry{a}{1}\n").unwrap();
        std::fs::write(out_file(&p, "nlo"), "\\nomenclatureentry{a}{1}\n").unwrap();
        std::fs::write(out_file(&p, "glo"), "\\glossaryentry{a}{1}\n").unwrap();
        std::fs::write(out_file(&p, "acn"), "\\glossaryentry{b}{1}\n").unwrap();
        std::fs::write(
            out_file(&p, "aux"),
            "\\@newglossary{main}{glg}{gls}{glo}\n\\@newglossary{acronym}{alg}{acr}{acn}\n",
        )
        .unwrap();
        assert!(!needs_latexmk_for_indices(&p));

        // Custom \@newglossary output extension (beyond glo/acn) -> latexmk.
        std::fs::write(
            out_file(&p, "aux"),
            "\\@newglossary{symbols}{slg}{sls}{slo}\n",
        )
        .unwrap();
        assert!(needs_latexmk_for_indices(&p));

        // .xdy in \@istfilename -> latexmk.
        std::fs::write(out_file(&p, "aux"), "\\@istfilename{main.xdy}\n").unwrap();
        assert!(needs_latexmk_for_indices(&p));
        std::fs::write(out_file(&p, "aux"), "\\relax\n").unwrap();
        assert!(!needs_latexmk_for_indices(&p));

        // Multiple .idx files -> latexmk.
        std::fs::write(p.outdir_abs().join("authors.idx"), "").unwrap();
        assert!(needs_latexmk_for_indices(&p));
        std::fs::remove_file(p.outdir_abs().join("authors.idx")).unwrap();
        assert!(!needs_latexmk_for_indices(&p));

        // Named multi-index in main.tex -> latexmk.
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\makeindex[name=authors,title=Authors]\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
        assert!(needs_latexmk_for_indices(&p));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_2_trusted_vs_untrusted_makeindex_nomencl_and_makeglossaries_lite() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let log_file = d.path().join("helper-calls.txt");
        let make_tool = |name: &str, body: &str| {
            let p = tools.join(name);
            crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
            p
        };
        let pdf_fixture = d.path().join("fixture.pdf");
        std::fs::write(&pdf_fixture, valid_pdf_bytes("idx")).unwrap();
        make_tool(
            "pdflatex",
            &format!(
                "out=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\necho pdflatex >> '{}'\nprintf 'done\\n' > \"$out/main.log\"\ncp '{}' \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\nprintf '\\\\indexentry{{foo}}{{1}}\\n' > \"$out/main.idx\"\nprintf '\\\\nomenclatureentry{{bar}}{{1}}\\n' > \"$out/main.nlo\"\nprintf '\\\\glossaryentry{{baz}}{{1}}\\n' > \"$out/main.glo\"\n",
                log_file.display(),
                pdf_fixture.display(),
            ),
        );
        make_tool(
            "makeindex",
            &format!(
                "echo \"makeindex $*\" >> '{}'\ncase \"$1\" in\n  *.idx) echo ind > main.ind ;;\n  *.nlo) echo nls > main.nls ;;\nesac\n",
                log_file.display()
            ),
        );
        make_tool(
            "makeglossaries-lite",
            &format!(
                "echo \"makeglossaries-lite $*\" >> '{}'\necho gls > main.gls\n",
                log_file.display()
            ),
        );

        let opts = BuildOptions {
            latexmk: Path::new("/nonexistent/latexmk"),
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };

        // 1. Untrusted project MUST NOT run makeindex or makeglossaries-lite, and emits Info note.
        let mut untrusted = Project::open(d.path()).unwrap();
        untrusted.config.fast_preamble = false;
        assert!(!untrusted.trusted);
        let (_tx, rx) = oneshot::channel();
        let out_u = build(&untrusted, &opts, rx).await.unwrap();
        assert_eq!(out_u.status, Status::Success);
        let calls_u = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert!(!calls_u.contains("makeindex"), "{calls_u}");
        assert!(!calls_u.contains("makeglossaries-lite"), "{calls_u}");
        assert!(
            out_u
                .diagnostics
                .iter()
                .any(|d| d.severity == lemmata_log::Severity::Info
                    && d.message.contains("index or glossary")),
            "{:?}",
            out_u.diagnostics
        );
        let _ = std::fs::remove_file(&log_file);

        // 2. Trusted project runs makeindex (.idx + .nlo) and makeglossaries-lite, writes stamps,
        // and reruns pdflatex once to include newly created .ind/.nls/.gls.
        let mut trusted = Project::open(d.path()).unwrap();
        trusted.trusted = true;
        trusted.config.fast_preamble = false;
        let (_tx, rx) = oneshot::channel();
        let out_t1 = build_with(&trusted, &opts, rx, false, true).await.unwrap();
        assert_eq!(out_t1.status, Status::Success);
        let calls_t1 = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert!(calls_t1.contains("makeindex main.idx"), "{calls_t1}");
        assert!(
            calls_t1.contains("makeindex main.nlo -s nomencl.ist"),
            "{calls_t1}"
        );
        assert!(calls_t1.contains("makeglossaries-lite main"), "{calls_t1}");
        assert_eq!(
            calls_t1.lines().filter(|l| *l == "pdflatex").count(),
            2,
            "{calls_t1}"
        );
        let _ = std::fs::remove_file(&log_file);

        // 3. Second trusted build with unchanged .idx/.nlo/.glo skips all helpers (fingerprinted!).
        let (_tx, rx) = oneshot::channel();
        let out_t2 = build_with(&trusted, &opts, rx, false, true).await.unwrap();
        assert_eq!(out_t2.status, Status::Success);
        let calls_t2 = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert!(!calls_t2.contains("makeindex"), "{calls_t2}");
        assert!(!calls_t2.contains("makeglossaries-lite"), "{calls_t2}");
        assert_eq!(
            calls_t2.lines().filter(|l| *l == "pdflatex").count(),
            1,
            "{calls_t2}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_3_cancel_preserves_ok_stamp_when_artifacts_intact_and_clears_when_corrupt() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true;
        p.config.fast_preamble = false;
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let mode_file = d.path().join("mode.txt");
        let pdf_fixture = d.path().join("fixture.pdf");
        std::fs::write(&pdf_fixture, valid_pdf_bytes("cancel")).unwrap();
        let pdflatex = tools.join("pdflatex");
        crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nMODE=$(cat '{}')\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\ncase \"$MODE\" in\n  ok)\n    cp '{}' \"$out/main.pdf\"\n    printf '\\\\relax\\n' > \"$out/main.aux\"\n    printf 'ok\\n' > \"$out/main.log\"\n    exit 0\n    ;;\n  sleep-clean)\n    sleep 10\n    exit 0\n    ;;\n  truncate-then-sleep)\n    : > \"$out/main.pdf\"\n    sleep 10\n    exit 0\n    ;;\nesac\n",
                mode_file.display(),
                pdf_fixture.display(),
            ),
        )
        .unwrap();

        let opts = BuildOptions {
            latexmk: Path::new("/nonexistent/latexmk"),
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };

        // 1. Clean build writes OK_STAMP and valid main.pdf + main.aux.
        std::fs::write(&mode_file, "ok").unwrap();
        let (_tx, rx) = oneshot::channel();
        assert_eq!(build(&p, &opts, rx).await.unwrap().status, Status::Success);
        assert!(p.outdir_abs().join(OK_STAMP).is_file());
        assert!(!p.outdir_abs().join(RUNNING_STAMP).exists());
        assert!(cancel_artifacts_intact(&p));

        // 2. Clean cancellation before TeX opens main.pdf preserves OK_STAMP (`BD-3`) and
        // preserves the renamed `.last-good.pdf` (`BD-9`).
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% e1\n",
        )
        .unwrap();
        std::fs::write(&mode_file, "sleep-clean").unwrap();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = tx.send(());
        });
        let o_cancel = build(&p, &opts, rx).await.unwrap();
        assert_eq!(o_cancel.status, Status::Cancelled);
        assert!(
            p.outdir_abs().join(OK_STAMP).is_file(),
            "clean cancel must preserve OK_STAMP"
        );
        assert!(!p.outdir_abs().join(RUNNING_STAMP).exists());
        assert!(
            o_cancel
                .last_good_pdf
                .as_ref()
                .is_some_and(|f| is_valid_pdf(f))
        );
        assert_eq!(o_cancel.pdf_freshness, PdfFreshness::Stale);

        // 3. Cancellation AFTER TeX truncated main.pdf clears OK_STAMP, while `.last-good.pdf` survives.
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% e2\n",
        )
        .unwrap();
        std::fs::write(&mode_file, "truncate-then-sleep").unwrap();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let _ = tx.send(());
        });
        let o_trunc = build(&p, &opts, rx).await.unwrap();
        assert_eq!(o_trunc.status, Status::Cancelled);
        assert!(
            !p.outdir_abs().join(OK_STAMP).exists(),
            "corrupt/truncated PDF on cancel must clear OK_STAMP"
        );
        assert!(!p.outdir_abs().join(RUNNING_STAMP).exists());
        assert!(
            o_trunc
                .last_good_pdf
                .as_ref()
                .is_some_and(|f| is_valid_pdf(f))
        );

        // 4. Empty main.aux also causes cancel_artifacts_intact to return false.
        std::fs::write(out_file(&p, "aux"), "").unwrap();
        assert!(!cancel_artifacts_intact(&p));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_4_draft_builds_compile_and_use_draft_format() {
        let doc = "\\documentclass{article}\n\\begin{document}\nDraft hello.\n\\end{document}\n";
        let Some(r) = Real::new(doc, "draft = true\n") else {
            return;
        };
        let first = r.build().await;
        assert_eq!(first.status, Status::Success, "{:?}", Real::errors(&first));
        assert!(r.verdict().await, "draft preamble format should validate");
        let second = r.build().await;
        assert_eq!(
            second.status,
            Status::Success,
            "{:?}",
            Real::errors(&second)
        );
        assert!(
            r.used_format(),
            "warm draft rebuild should use the precompiled draft format"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_profile_names_the_tools_and_the_preamble_state() {
        let doc = "\\documentclass{article}\n\\begin{document}\nTimed.\n\\end{document}\n";
        let Some(r) = Real::new(doc, "") else {
            return;
        };
        let cold = r.build().await;
        assert_eq!(cold.status, Status::Success, "{:?}", Real::errors(&cold));
        assert_eq!(cold.profile.preamble, Some("cold build"));
        assert!(
            !cold.profile.steps.is_empty(),
            "a cold build runs at least one tool"
        );
        assert!(r.verdict().await, "preamble format should validate");
        let warm = r.build().await;
        assert_eq!(warm.profile.preamble, Some("precompiled"));
        assert!(
            warm.profile.steps.iter().all(|(n, _)| n == "pdflatex"),
            "{:?}",
            warm.profile.steps
        );
        let opts = BuildOptions {
            latexmk: &r.latexmk,
            bin_dir: Some(&r.bin),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        let same = build(&r.project(), &opts, rx).await.unwrap();
        assert_eq!(
            same.profile,
            Profile::default(),
            "nothing changed, nothing ran"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_build_that_reruns_hands_over_its_first_pdf() {
        let doc = "\\documentclass{article}\n\\begin{document}\nSee~\\ref{a}.\n\\section{A}\\label{a}\n\\end{document}\n";
        let Some(r) = Real::new(doc, "") else {
            return;
        };
        let cold = r.build().await;
        assert_eq!(cold.status, Status::Success, "{:?}", Real::errors(&cold));
        let opts = BuildOptions {
            latexmk: &r.latexmk,
            bin_dir: Some(&r.bin),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let early_build = || async {
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let s = std::sync::Arc::clone(&seen);
            let (_tx, rx) = oneshot::channel();
            let out = build_with_early(&r.project(), &opts, rx, false, false, move |p| {
                s.lock().unwrap().push(p)
            })
            .await
            .unwrap();
            let seen = seen.lock().unwrap().clone();
            (out, seen)
        };
        // A plain edit needs one pass: nothing to show early.
        r.edit("See~", "Now see~");
        let (plain, seen) = early_build().await;
        assert_eq!(plain.status, Status::Success, "{:?}", Real::errors(&plain));
        assert!(seen.is_empty(), "{seen:?}");
        // A new label needs a second pass: its first PDF comes first.
        r.edit(
            "\\end{document}",
            "\\section{B}\\label{b} And~\\ref{b}.\n\\end{document}",
        );
        let (rerun, seen) = early_build().await;
        assert_eq!(rerun.status, Status::Success, "{:?}", Real::errors(&rerun));
        assert!(rerun.profile.steps.len() >= 2, "{:?}", rerun.profile.steps);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(is_valid_pdf(&seen[0]));
    }

    #[test]
    fn a_build_of_some_chapters_is_not_one_of_all() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{book}\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        let tree = lemmata_project::tree_with_trust(&p.root, &p.config.outdir, true);
        let all = files_hash_with_tree(&p, &tree);
        p.config.include_only = vec!["chapters/a".into()];
        assert_ne!(files_hash_with_tree(&p, &tree), all);
        p.config.include_only.clear();
        assert_eq!(files_hash_with_tree(&p, &tree), all);
    }

    #[test]
    fn profile_summary_lists_steps_then_preamble() {
        assert_eq!(Profile::default().summary(), None);
        let p = Profile {
            steps: vec![("pdflatex".into(), 900), ("bibtex".into(), 120)],
            preamble: Some("cold build"),
        };
        assert_eq!(
            p.summary().as_deref(),
            Some("pdflatex 0.9 s, bibtex 0.1 s, preamble: cold build")
        );
    }

    #[test]
    fn format_refusal_names_the_reason() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        assert_eq!(format::refusal(&p, false), None);
        assert_eq!(format::refusal(&p, true), Some("MiKTeX"));
        p.config.engine = lemmata_project::Engine::Lualatex;
        assert_eq!(format::refusal(&p, false), Some("only pdfLaTeX"));
        p.config.engine = lemmata_project::Engine::Pdflatex;
        p.config.include_only = vec!["chapters/a".into()];
        assert_eq!(format::refusal(&p, false), Some("chapter filter"));
    }

    #[test]
    fn bd_6_minted_outputdir_injection_traverses_preamble_and_respects_guards() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\usepackage{minted}\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
        let mut p = Project::open(d.path()).unwrap();
        // shell_escape off -> no minted outputdir injection.
        assert!(!pretex(&p).contains("minted"));

        // shell_escape on -> injects outputdir=.lemmata/build.
        p.config.shell_escape = true;
        assert_eq!(
            pretex(&p),
            "\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"
        );

        // Windows-style backslashes in outdir normalize to forward slashes.
        p.config.outdir = ".lemmata\\build".into();
        assert_eq!(
            pretex(&p),
            "\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"
        );

        // Non-ASCII or space-containing outdir is skipped.
        p.config.outdir = "build dir".into();
        assert!(!pretex(&p).contains("minted"));
        p.config.outdir = "café/build".into();
        assert!(!pretex(&p).contains("minted"));
        p.config.outdir = ".lemmata/build".into();

        // \input-ted preamble loading minted -> injects.
        std::fs::write(d.path().join("preamble.tex"), "\\usepackage{minted}\n").unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\input{preamble}\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
        assert!(pretex(&p).contains("\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"));

        // \input-ted preamble that already specifies outputdir= -> suppresses injection.
        std::fs::write(
            d.path().join("preamble.tex"),
            "\\usepackage[outputdir=custom]{minted}\n",
        )
        .unwrap();
        assert!(!pretex(&p).contains("minted"));

        // \PassOptionsToPackage{outputdir=...}{minted} in preamble -> suppresses injection.
        std::fs::write(
            d.path().join("preamble.tex"),
            "\\PassOptionsToPackage{outputdir=custom}{minted}\n\\usepackage{minted}\n",
        )
        .unwrap();
        assert!(!pretex(&p).contains("minted"));

        // Local .cls loading \RequirePackage{minted} -> injects.
        std::fs::write(
            d.path().join("mycls.cls"),
            "\\LoadClass{article}\n\\RequirePackage{minted}\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{mycls}\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
        assert!(pretex(&p).contains("\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"));

        // \tcbuselibrary{minted} -> injects.
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\tcbuselibrary{skins,minted}\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
        assert!(pretex(&p).contains("\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"));

        // Commented-out minted -> does not inject.
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% \\usepackage{minted}\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
        assert!(!pretex(&p).contains("minted"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_6_untrusted_shell_escape_emits_info_note_and_clean_removes_minted_dirs_safely() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(d.path().join("lemmata.toml"), "shell_escape = true\n").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let pdf_fixture = d.path().join("fixture.pdf");
        std::fs::write(&pdf_fixture, valid_pdf_bytes("shell")).unwrap();
        let pdflatex = tools.join("pdflatex");
        crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nprintf 'ok\\n' > \"$out/main.log\"\ncp '{}' \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\n",
                pdf_fixture.display()
            ),
        )
        .unwrap();

        let mut p = Project::open(d.path()).unwrap();
        p.config.fast_preamble = false;
        assert!(!p.trusted);
        assert!(p.config.shell_escape);
        let opts = BuildOptions {
            latexmk: Path::new("/nonexistent/latexmk"),
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        let out = build(&p, &opts, rx).await.unwrap();
        assert_eq!(out.status, Status::Success);
        assert!(
            out.diagnostics
                .iter()
                .any(|d| d.severity == lemmata_log::Severity::Info
                    && d.message.contains("shell escape")),
            "untrusted project with shell_escape=true must report Info diagnostic: {:?}",
            out.diagnostics
        );

        // Cached up-to-date outcome also retains the shell_escape Info diagnostic (`BUG-046`).
        let (_tx, rx) = oneshot::channel();
        let cached = build(&p, &opts, rx).await.unwrap();
        assert_eq!(cached.status, Status::Success);
        assert!(
            cached
                .diagnostics
                .iter()
                .any(|d| d.severity == lemmata_log::Severity::Info
                    && d.message.contains("shell escape")),
            "{:?}",
            cached.diagnostics
        );

        // clean() removes real `_minted-*` dirs without following symlinks outside outdir.
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("keep.txt");
        std::fs::write(&victim, "precious").unwrap();
        let minted_real = p.outdir_abs().join("_minted-main/sub");
        std::fs::create_dir_all(&minted_real).unwrap();
        std::fs::write(minted_real.join("snippet.pygtex"), "code").unwrap();
        let minted_link = p.outdir_abs().join("_minted-evil");
        std::os::unix::fs::symlink(outside.path(), &minted_link).unwrap();

        clean(&p).unwrap();
        assert!(!p.outdir_abs().join("_minted-main").exists());
        assert!(
            victim.is_file(),
            "symlink target outside outdir must survive"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_6_and_bd_7_tex_env_vars_reach_engine_and_fls_inputs_filter_stray_parens() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let env_dump = d.path().join("env.txt");
        let pdflatex = tools.join("pdflatex");
        crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nprintf 'OUT=%s\\nMPL=%s\\nEL=%s\\nHEL=%s\\n' \"$TEXMF_OUTPUT_DIRECTORY\" \"$max_print_line\" \"$error_line\" \"$half_error_line\" > '{}'\nprintf 'ok\\n' > \"$out/main.log\"\nprintf 'pdf' > \"$out/main.pdf\"\n",
                env_dump.display(),
            ),
        )
        .unwrap();

        let p = Project::open(d.path()).unwrap();
        let opts = BuildOptions {
            latexmk: Path::new("/nonexistent/latexmk"),
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        let _ = build(&p, &opts, rx).await.unwrap();
        let dumped = std::fs::read_to_string(&env_dump).unwrap();
        assert!(dumped.contains("OUT=.lemmata/build\n"), "{dumped}");
        assert!(dumped.contains("MPL=10000\n"), "{dumped}");
        assert!(dumped.contains("EL=254\n"), "{dumped}");
        assert!(dumped.contains("HEL=230\n"), "{dumped}");

        // .fls INPUT validation stops stray parens in logs from hijacking FileStack attribution.
        std::fs::write(
            out_file(&p, "fls"),
            format!("PWD {}\nINPUT ./main.tex\n", p.root.display()),
        )
        .unwrap();
        let log = "(./main.tex\n(./fake-paren-not-in-fls.tex\n! Undefined control sequence.\nl.7 \\bogus\n)\n";
        std::fs::write(p.log_path(), log).unwrap();
        let diags = read_log(&p);
        let err = diags
            .iter()
            .find(|d| d.kind == lemmata_log::Kind::UndefinedControlSequence)
            .unwrap();
        assert_eq!(
            err.file.as_deref().map(|f| f.trim_start_matches("./")),
            Some("main.tex"),
            "{diags:?}"
        );
    }

    #[test]
    fn bd_8_missing_package_suggests_similar_typos_and_preserves_exact_pkgmap_fixes() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true;
        std::fs::create_dir_all(p.outdir_abs()).unwrap();

        let mut diags = vec![
            Diagnostic {
                severity: lemmata_log::Severity::Error,
                kind: lemmata_log::Kind::MissingFile {
                    name: "Amsmath.sty".into(),
                },
                file: Some("main.tex".into()),
                line: Some(2),
                message: "File `Amsmath.sty' not found.".into(),
                hint: None,
                fix: None,
                secondary: false,
            },
            Diagnostic {
                severity: lemmata_log::Severity::Error,
                kind: lemmata_log::Kind::MissingFile {
                    name: "graphix.sty".into(),
                },
                file: Some("main.tex".into()),
                line: Some(3),
                message: "File `graphix.sty' not found.".into(),
                hint: None,
                fix: None,
                secondary: false,
            },
            Diagnostic {
                severity: lemmata_log::Severity::Error,
                kind: lemmata_log::Kind::MissingFile {
                    name: "amsmath.sty".into(),
                },
                file: Some("main.tex".into()),
                line: Some(4),
                message: "File `amsmath.sty' not found.".into(),
                hint: None,
                fix: None,
                secondary: false,
            },
        ];
        finalize_diagnostics(
            &p,
            &mut diags,
            Some(lemmata_pkgmap::Installer::Tlmgr { sudo: false }),
            false,
            false,
        );

        assert!(
            diags[0].hint.as_deref().unwrap().contains("Did you mean")
                && diags[0].hint.as_deref().unwrap().contains("amsmath.sty"),
            "{:?}",
            diags[0]
        );
        assert!(
            diags[1].hint.as_deref().unwrap().contains("Did you mean")
                && diags[1].hint.as_deref().unwrap().contains("graphicx.sty"),
            "{:?}",
            diags[1]
        );
        assert!(
            diags[2]
                .fix
                .as_ref()
                .and_then(|f| f.command.as_deref())
                .is_some_and(|c| c.contains("tlmgr install")),
            "{:?}",
            diags[2]
        );
    }

    #[test]
    fn bd_9_is_valid_pdf_edge_cases() {
        let d = tempfile::tempdir().unwrap();
        assert!(!is_valid_pdf(&d.path().join("missing.pdf")));
        assert!(!is_valid_pdf(d.path()));

        // Too short (< 64 bytes).
        let short = d.path().join("short.pdf");
        std::fs::write(&short, b"%PDF-1.4\n%%EOF\n").unwrap();
        assert!(!is_valid_pdf(&short));

        // Missing %PDF- header.
        let bad_hdr = d.path().join("bad_hdr.pdf");
        std::fs::write(&bad_hdr, format!("XXXX-1.4\n{}\n%%EOF\n", "0".repeat(80))).unwrap();
        assert!(!is_valid_pdf(&bad_hdr));

        // Missing %%EOF marker.
        let no_eof = d.path().join("no_eof.pdf");
        std::fs::write(&no_eof, format!("%PDF-1.4\n{}\n", "0".repeat(80))).unwrap();
        assert!(!is_valid_pdf(&no_eof));

        // %%EOF outside the final 1024 bytes.
        let early_eof = d.path().join("early_eof.pdf");
        std::fs::write(
            &early_eof,
            format!("%PDF-1.4\n%%EOF\n{}\n", "x".repeat(1200)),
        )
        .unwrap();
        assert!(!is_valid_pdf(&early_eof));

        // Valid 64+ byte PDF with %PDF- and %%EOF in tail 1024 bytes.
        let valid = d.path().join("valid.pdf");
        std::fs::write(&valid, valid_pdf_bytes("ok")).unwrap();
        assert!(is_valid_pdf(&valid));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_9_stem_keyed_last_good_paths_and_survival_across_truncation() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(d.path().join("slides.tex"), "\\documentclass{beamer}\n").unwrap();

        let mut p_main = Project::open(d.path()).unwrap();
        p_main.trusted = true;
        let mut p_slides = p_main.clone();
        p_slides.main = PathBuf::from("slides.tex");
        assert_eq!(
            last_good_pdf_path(&p_main).file_name().unwrap(),
            "main.last-good.pdf"
        );
        assert_eq!(
            last_good_synctex_path(&p_main).file_name().unwrap(),
            "main.last-good.synctex.gz"
        );
        assert_eq!(
            last_good_pdf_path(&p_slides).file_name().unwrap(),
            "slides.last-good.pdf"
        );
        assert_ne!(last_good_pdf_path(&p_main), last_good_pdf_path(&p_slides));

        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let mode_file = d.path().join("mode.txt");
        let good_pdf = valid_pdf_bytes("good-v1");
        let partial_pdf = valid_pdf_bytes("partial-v2");
        let good_path = d.path().join("fixture-good.pdf");
        let partial_path = d.path().join("fixture-partial.pdf");
        std::fs::write(&good_path, &good_pdf).unwrap();
        std::fs::write(&partial_path, &partial_pdf).unwrap();

        let script = |name: &str| {
            let p = tools.join(name);
            crate::test_support::write_exe(&(p),
                format!(
                    "#!/bin/sh\nMODE=$(cat '{}')\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; -outdir=*) out=${{a#-outdir=}};; esac; done\ncase \"$MODE\" in\n  good)\n    cp '{}' \"$out/main.pdf\"\n    printf 'synctex-v1' > \"$out/main.synctex.gz\"\n    printf '\\\\relax\\n' > \"$out/main.aux\"\n    printf 'ok\\n' > \"$out/main.log\"\n    exit 0\n    ;;\n  truncate-fail)\n    : > \"$out/main.pdf\"\n    printf '! Undefined control sequence.\\nl.1 \\\\boom\\n' > \"$out/main.log\"\n    exit 1\n    ;;\n  partial-fail)\n    cp '{}' \"$out/main.pdf\"\n    printf '! Undefined control sequence.\\nl.1 \\\\boom\\n' > \"$out/main.log\"\n    exit 1\n    ;;\nesac\n",
                    mode_file.display(),
                    good_path.display(),
                    partial_path.display(),
                ),
            )
            .unwrap();
            p
        };
        let latexmk = script("latexmk");
        script("pdflatex");
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };

        // 1. First latexmk build succeeds: Fresh + `.last-good.*` copied cleanly (never hard-linked!).
        std::fs::write(&mode_file, "good").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o1 = build(&p_main, &opts, rx).await.unwrap();
        assert_eq!(o1.status, Status::Success);
        assert_eq!(o1.pdf_freshness, PdfFreshness::Fresh);
        assert_eq!(o1.pdf.as_deref(), Some(p_main.pdf_path().as_path()));
        assert_eq!(
            std::fs::read(last_good_pdf_path(&p_main)).unwrap(),
            good_pdf
        );
        assert_eq!(
            std::fs::read(last_good_synctex_path(&p_main)).unwrap(),
            b"synctex-v1"
        );
        // Verify distinct inodes (never hard_link).
        {
            use std::os::unix::fs::MetadataExt;
            let m_primary = std::fs::metadata(p_main.pdf_path()).unwrap();
            let m_backup = std::fs::metadata(last_good_pdf_path(&p_main)).unwrap();
            assert_ne!(m_primary.ino(), m_backup.ino());
        }

        // 2. Warm direct_build (then latexmk fallback) fails and truncates main.pdf (`O_TRUNC`).
        // `.last-good.pdf` and `.last-good.synctex.gz` MUST survive with exact v1 bytes!
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% broken\n",
        )
        .unwrap();
        std::fs::write(&mode_file, "truncate-fail").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o2 = build(&p_main, &opts, rx).await.unwrap();
        assert_eq!(o2.status, Status::Failed);
        assert!(o2.pdf.is_none());
        assert_eq!(o2.pdf_freshness, PdfFreshness::Stale);
        assert_eq!(
            o2.last_good_pdf.as_deref(),
            Some(last_good_pdf_path(&p_main).as_path())
        );
        assert_eq!(
            o2.display_pdf(),
            Some(last_good_pdf_path(&p_main).as_path())
        );
        assert_eq!(
            std::fs::read(last_good_pdf_path(&p_main)).unwrap(),
            good_pdf
        );
        assert_eq!(usable_pdf(&p_main), Some(last_good_pdf_path(&p_main)));
        assert_eq!(
            usable_synctex(&p_main),
            Some(last_good_synctex_path(&p_main))
        );

        // 3. Failing build with a valid partial PDF reports PartialWithErrors and does NOT
        // overwrite `.last-good.pdf` with the broken partial PDF!
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% partial\n",
        )
        .unwrap();
        std::fs::write(&mode_file, "partial-fail").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o3 = build(&p_main, &opts, rx).await.unwrap();
        assert_eq!(o3.status, Status::Failed);
        assert_eq!(o3.pdf.as_deref(), Some(p_main.pdf_path().as_path()));
        assert_eq!(o3.pdf_freshness, PdfFreshness::PartialWithErrors);
        assert_eq!(
            std::fs::read(last_good_pdf_path(&p_main)).unwrap(),
            good_pdf,
            "partial PDF must never clobber .last-good.pdf"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bug_046_skip_latexmk_allows_warm_direct_and_cached_outcome_post_processes() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let pdf_fixture = d.path().join("fixture.pdf");
        std::fs::write(&pdf_fixture, valid_pdf_bytes("bug046")).unwrap();
        let pdflatex = tools.join("pdflatex");
        crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nprintf 'LaTeX Warning: Citation `missingkey\\x27 on page 1 undefined on input line 3.\\n' > \"$out/main.log\"\ncp '{}' \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\n",
                pdf_fixture.display(),
            ),
        )
        .unwrap();
        let fake_latexmk = tools.join("latexmk");
        crate::test_support::write_exe(&(fake_latexmk), "#!/bin/sh\nexit 1\n").unwrap();

        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true;
        p.config.fast_preamble = false;
        let opts = BuildOptions {
            latexmk: &fake_latexmk,
            bin_dir: Some(&tools),
            installer: Some(lemmata_pkgmap::Installer::Tlmgr { sudo: false }),
            miktex: false,
            perl_dir: None,
        };

        // 1. Cold build with skip_latexmk=true sets latexmk_failed=true and emits the fallback note once.
        let (_tx, rx) = oneshot::channel();
        let cold = build_with(&p, &opts, rx, true, false).await.unwrap();
        assert_eq!(cold.status, Status::Success);
        assert!(cold.latexmk_failed);
        assert!(
            cold.diagnostics
                .iter()
                .any(|d| d.message.contains("latexmk could not run"))
        );

        // 2. Warm rebuild with skip_latexmk=true takes the warm direct path without spamming
        // the fallback note (`BUG-046`).
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% warm\n",
        )
        .unwrap();
        let (_tx, rx) = oneshot::channel();
        let warm = build_with(&p, &opts, rx, true, false).await.unwrap();
        assert_eq!(warm.status, Status::Success);
        assert!(!warm.latexmk_failed);
        assert!(
            !warm
                .diagnostics
                .iter()
                .any(|d| d.message.contains("latexmk could not run")),
            "warm rebuild under skip_latexmk must not spam fallback note: {:?}",
            warm.diagnostics
        );

        // 3. Cached up-to-date outcome runs full post_process_diagnostics (including .blg merge!).
        std::fs::write(
            out_file(&p, "blg"),
            "ERROR - BibTeX subsystem: Cannot find 'missing.bib'\n",
        )
        .unwrap();
        let (_tx, rx) = oneshot::channel();
        let cached = build_with(&p, &opts, rx, true, false).await.unwrap();
        assert_eq!(cached.status, Status::Success);
        assert!(
            cached
                .diagnostics
                .iter()
                .any(|d| d.message.contains("missing.bib")),
            "cached_outcome_with must preserve .blg diagnostics: {:?}",
            cached.diagnostics
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_1_real_biblatex_backend_bibtex_and_no_bib_cleans_stale_bcf() {
        // Real TeX Live: `\usepackage[backend=bibtex]{biblatex}` resolves to BibTeX under `Bib::Auto`.
        let (Ok(pdflatex), Ok(bibtex)) = (which::which("pdflatex"), which::which("bibtex")) else {
            tex_missing("pdflatex or bibtex");
            return;
        };
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("refs.bib"),
            "@article{k, author={Doe, Jane}, title={Title}, journal={J}, year={2024}}\n",
        )
        .unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        let _ = std::fs::File::options()
            .write(true)
            .open(d.path().join("refs.bib"))
            .and_then(|f| f.set_modified(old));
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\usepackage[backend=bibtex]{biblatex}\n\\addbibresource{refs.bib}\n\\begin{document}\nSee \\cite{k}.\n\\printbibliography\n\\end{document}\n",
        )
        .unwrap();
        let p = Project::open(d.path()).unwrap();
        assert!(!p.trusted);
        assert_eq!(p.config.bib, lemmata_project::Bib::Auto);
        let opts = BuildOptions {
            latexmk: Path::new("/nonexistent/latexmk"),
            bin_dir: pdflatex.parent(),
            installer: None,
            miktex: false,
            perl_dir: bibtex.parent(),
        };
        let (_tx, rx) = oneshot::channel();
        let out = build(&p, &opts, rx).await.unwrap();
        assert_eq!(out.status, Status::Success, "{:?}", out.diagnostics);
        assert!(
            !out.diagnostics
                .iter()
                .any(|d| matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. })),
            "biblatex backend=bibtex citations should resolve under Bib::Auto: {:?}",
            out.diagnostics
        );
        let bib_stamp = std::fs::read_to_string(out_file(&p, "lemmata-bib")).unwrap();
        assert!(bib_stamp.starts_with("bibtex:"), "{bib_stamp}");

        // Switching from biblatex to no bibliography at all still deletes stale `<stem>.bcf`.
        std::fs::write(out_file(&p, "bcf"), "<stale-bcf/>").unwrap();
        std::fs::write(out_file(&p, "aux"), "\\relax\n").unwrap();
        std::fs::write(
            out_file(&p, "fls"),
            "PWD /tmp\nOUTPUT .lemmata/build/main.aux\n",
        )
        .unwrap();
        assert_eq!(resolve_bib_backend(&p), ResolvedBib::None);
        assert!(!out_file(&p, "bcf").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_2_untrusted_never_stamps_stale_ind_and_failing_makeindex_runs_once_per_build() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% line break before text: \\\\newglossary not a cmd\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        let mut p = Project::open(d.path()).unwrap();
        // `\\newglossary` (escaped line break + text) must NOT trigger `needs_latexmk_for_indices`.
        assert!(!needs_latexmk_for_indices(&p));

        // Multiple `\@newglossary` entries on one line with a custom output extension are caught.
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(
            out_file(&p, "aux"),
            "\\@newglossary{main}{glg}{gls}{glo}\\@newglossary{sym}{slg}{sls}{slo}\n",
        )
        .unwrap();
        assert!(needs_latexmk_for_indices(&p));
        let _ = std::fs::remove_file(out_file(&p, "aux"));

        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let pdf_fixture = d.path().join("fixture.pdf");
        std::fs::write(&pdf_fixture, valid_pdf_bytes("bd2-idx")).unwrap();
        let calls = d.path().join("calls.log");
        let pass_count = d.path().join("passes");
        let mode = d.path().join("idx_mode");
        let pdflatex = tools.join("pdflatex");
        crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nn=$(cat '{}' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{}'\nif [ $n -eq 1 ]; then printf 'LaTeX Warning: Label(s) may have changed. Rerun to get cross-references right.\\n' > \"$out/main.log\"; else printf 'ok\\n' > \"$out/main.log\"; fi\ncp '{}' \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\nprintf '\\\\indexentry{{foo}}{{1}}\\n' > \"$out/main.idx\"\n",
                pass_count.display(),
                pass_count.display(),
                pdf_fixture.display(),
            ),
        )
        .unwrap();

        let makeindex = tools.join("makeindex");
        crate::test_support::write_exe(&(makeindex),
            format!(
                "#!/bin/sh\necho makeindex >> '{}'\nif [ \"$(cat '{}')\" = \"fail\" ]; then exit 1; fi\nprintf 'sorted\\n' > main.ind\n",
                calls.display(),
                mode.display(),
            ),
        )
        .unwrap();

        let opts = BuildOptions {
            latexmk: Path::new("/nonexistent/latexmk"),
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };

        // Pre-existing stale `main.ind`: untrusted build must NOT run makeindex AND must NOT
        // stamp `main.lemmata-idx` as up-to-date!
        std::fs::write(out_file(&p, "ind"), "stale-ind").unwrap();
        std::fs::write(&mode, "ok").unwrap();
        p.trusted = false;
        let (_tx, rx) = oneshot::channel();
        let o1 = build(&p, &opts, rx).await.unwrap();
        assert_eq!(o1.status, Status::Success);
        assert!(!calls.exists(), "untrusted build must not invoke makeindex");
        assert!(
            !out_file(&p, "lemmata-idx").exists(),
            "untrusted build must not stamp stale main.ind as up-to-date"
        );

        // Once trusted, a rebuild MUST run makeindex (not skipped by a bogus stamp!).
        p.trusted = true;
        let _ = std::fs::remove_file(&pass_count);
        let (_tx, rx) = oneshot::channel();
        let o2 = build_with(&p, &opts, rx, true, true).await.unwrap();
        assert_eq!(o2.status, Status::Success);
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
        assert_eq!(
            std::fs::read_to_string(out_file(&p, "ind")).unwrap(),
            "sorted\n"
        );

        // A failing makeindex run must remove any stale stamp and run at most once for an
        // unchanged `.idx` even when TeX reruns for labels.
        let _ = std::fs::remove_file(&calls);
        let _ = std::fs::remove_file(&pass_count);
        std::fs::write(&mode, "fail").unwrap();
        // Change `.idx` so it isn't considered up-to-date.
        std::fs::write(out_file(&p, "lemmata-idx"), "idx:stale").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o3 = build_with(&p, &opts, rx, true, true).await.unwrap();
        assert_eq!(o3.status, Status::Success);
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap().lines().count(),
            1,
            "failing makeindex must not re-run on pass 1 for an unchanged .idx"
        );
        assert!(
            !out_file(&p, "lemmata-idx").exists(),
            "failing makeindex must clear stale .lemmata-idx stamp"
        );

        // `makeglossaries-lite` falls back to `makeglossaries` when lite is absent.
        let mg = tools.join(format!("makeglossaries{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&mg, "#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(
            glossary_tool_with(&opts, |_| None, &[]),
            Some(mg.clone()),
            "must fall back to makeglossaries when makeglossaries-lite is absent"
        );
        let mgl = tools.join(format!(
            "makeglossaries-lite{}",
            std::env::consts::EXE_SUFFIX
        ));
        std::fs::write(&mgl, "#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(
            glossary_tool_with(&opts, |_| None, &[]),
            Some(mgl),
            "must prefer makeglossaries-lite when available"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_4_draft_format_validates_with_graphicx_includegraphics() {
        // Real TeX Live: draft format with graphicx + includegraphics validates byte-for-byte.
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let doc = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\nHi \\includegraphics[width=2cm]{fig.png}\n\\end{document}\n";
        let Some(r) = Real::new(doc, "draft = true\n") else {
            return;
        };
        std::fs::write(r.project().root.join("fig.png"), png).unwrap();
        let first = r.build().await;
        assert_eq!(first.status, Status::Success, "{:?}", Real::errors(&first));
        assert!(
            r.verdict().await,
            "draft preamble format with graphicx must validate byte-for-byte"
        );
        let second = r.build().await;
        assert_eq!(
            second.status,
            Status::Success,
            "{:?}",
            Real::errors(&second)
        );
        assert!(
            r.used_format(),
            "warm draft rebuild should use draft format"
        );
    }

    #[test]
    fn bd_6_minted_tcolorbox_tex_active_main_and_windows_outdir_stripping() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\usepackage[most,minted]{tcolorbox}\n\\begin{document}\nx\n\\end{document}\n",
        )
        .unwrap();
        let mut p = Project::open(d.path()).unwrap();
        p.trusted = true;
        p.config.shell_escape = true;
        assert_eq!(
            pretex(&p),
            "\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"
        );

        // Main file with TeX-active `#` and minted loaded (without draft/include_only) must skip
        // pretex injection rather than refusing the build with a bogus draft/include_only error.
        std::fs::write(
            d.path().join("paper#1.tex"),
            "\\documentclass{article}\n\\usepackage{minted}\n\\begin{document}\nx\n\\end{document}\n",
        )
        .unwrap();
        p.main = PathBuf::from("paper#1.tex");
        assert!(pretex(&p).is_empty());
        assert!(refuse_unsafe(&p).is_ok());

        // Windows backslash outdir paths are stripped from diagnostics by finalize_diagnostics.
        let mut diags = vec![Diagnostic {
            severity: lemmata_log::Severity::Warning,
            kind: lemmata_log::Kind::Other,
            file: Some(r".\.lemmata\build\main.aux".into()),
            line: Some(4),
            message: "Some warning".into(),
            hint: None,
            fix: None,
            secondary: false,
        }];
        finalize_diagnostics(&p, &mut diags, None, false, false);
        assert_eq!(diags[0].file, None);
        assert_eq!(diags[0].line, None);
    }

    #[test]
    fn bd_7_fls_inputs_ignores_tectonic_and_stale_fls() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        let fls = out_file(&p, "fls");
        std::fs::write(
            &fls,
            format!(
                "PWD {}\nINPUT ./main.tex\nINPUT ./chapters/ch1.tex\n",
                p.root.display()
            ),
        )
        .unwrap();
        let known = fls_inputs(&p).unwrap();
        assert!(known.contains("./chapters/ch1.tex"));
        let abs_ch1 = format!(
            "{}/chapters/ch1.tex",
            p.root
                .to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
        );
        assert!(known.contains(&abs_ch1));

        // Stale `.fls` older than `since` (beyond MTIME_SLACK) is ignored.
        let old = SystemTime::now() - Duration::from_secs(60);
        let _ = std::fs::File::options()
            .write(true)
            .open(&fls)
            .and_then(|f| f.set_modified(old));
        assert!(fls_inputs_since(&p, Some(SystemTime::now())).is_none());

        // Tectonic never reads leftover `.fls` files from other engines.
        p.config.engine = lemmata_project::Engine::Tectonic;
        assert!(fls_inputs(&p).is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bd_9_display_pdf_cached_symlink_safety_and_timeout_limit_message() {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "DO-NOT-OVERWRITE").unwrap();

        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();

        // 1. Outcome::display_pdf() on cached Fresh (pdf: None) never returns stale last_good_pdf.
        let cached = Outcome {
            status: Status::Success,
            duration_ms: 1,
            pdf: None,
            pdf_freshness: PdfFreshness::Fresh,
            last_good_pdf: Some(last_good_pdf_path(&p)),
            last_good_synctex: None,
            diagnostics: Vec::new(),
            latexmk_failed: false,
            profile: Default::default(),
        };
        assert_eq!(cached.display_pdf(), None);

        // 2. usable_synctex returns None when primary PDF is invalid and last-good PDF is absent,
        // even if an orphaned `.last-good.synctex.gz` exists.
        std::fs::write(p.pdf_path(), "trunc").unwrap();
        std::fs::write(last_good_synctex_path(&p), "orphan").unwrap();
        assert_eq!(usable_synctex(&p), None);
        let _ = std::fs::remove_file(last_good_synctex_path(&p));

        // 3. Planted symlinks for `.last-good.pdf` and `.lemmata-running` are unlinked and never
        // overwrite external targets!
        std::fs::write(p.pdf_path(), valid_pdf_bytes("safe")).unwrap();
        symlink(&victim, last_good_pdf_path(&p)).unwrap();
        preserve_last_good_copy(&p);
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "DO-NOT-OVERWRITE"
        );
        assert!(is_valid_pdf(&last_good_pdf_path(&p)));
        assert!(
            !last_good_pdf_path(&p)
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );

        symlink(&victim, p.outdir_abs().join(RUNNING_STAMP)).unwrap();
        let guard = RunningGuard::enter(&p);
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "DO-NOT-OVERWRITE"
        );
        guard.finish_success();

        // 4. Timeout message reports effective `limit.as_secs()`, not raw `timeout_secs` (0).
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let slow = tools.join("pdflatex");
        crate::test_support::write_exe(&(slow), "#!/bin/sh\nsleep 10\n").unwrap();
        p.trusted = false;
        p.config.timeout_secs = 1;
        let opts = BuildOptions {
            latexmk: Path::new("/nonexistent/latexmk"),
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        let out = build(&p, &opts, rx).await.unwrap();
        assert_eq!(out.status, Status::Timeout);
        assert!(
            out.diagnostics[0].message.contains("1 seconds"),
            "{:?}",
            out.diagnostics[0]
        );
    }

    /// BD-9: clean v1 -> `PartialWithErrors` v2 -> fatal non-truncating Build 3 (both within
    /// `MTIME_SLACK` < 2 s AND after > 2 s) must return `PdfFreshness::Stale`, and `usable_pdf()` /
    /// `usable_synctex()` must resolve to clean v1 (`main.last-good.*`), NEVER broken v2. Also
    /// verifies `is_valid_pdf` on `Status::Success`, `direct_build` `.last-good.*` protection, and
    /// `clean()` preservation of `.last-good.pdf`.
    #[cfg(unix)]
    #[tokio::test]
    async fn bd_9_partial_with_errors_then_fatal_non_truncating_falls_back_to_last_good() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();

        let mode_file = d.path().join("mode.txt");
        let v1_bytes = valid_pdf_bytes("clean-v1");
        let v2_bytes = valid_pdf_bytes("partial-broken-v2");
        let v1_fixture = d.path().join("v1.pdf");
        let v2_fixture = d.path().join("v2.pdf");
        std::fs::write(&v1_fixture, &v1_bytes).unwrap();
        std::fs::write(&v2_fixture, &v2_bytes).unwrap();

        let script_body = format!(
            "#!/bin/sh\nMODE=$(cat '{}')\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; -outdir=*) out=${{a#-outdir=}};; esac; done\ncase \"$MODE\" in\n  good)\n    cp '{}' \"$out/main.pdf\"\n    printf 'synctex-v1' > \"$out/main.synctex.gz\"\n    printf '\\\\relax\\n' > \"$out/main.aux\"\n    printf 'ok\\n' > \"$out/main.log\"\n    exit 0\n    ;;\n  partial)\n    cp '{}' \"$out/main.pdf\"\n    printf 'synctex-v2-broken' > \"$out/main.synctex.gz\"\n    printf '! Undefined control sequence.\\nl.2 \\\\oops\\n' > \"$out/main.log\"\n    exit 1\n    ;;\n  fatal-no-touch)\n    printf '! Emergency stop.\\n' > \"$out/main.log\"\n    exit 1\n    ;;\n  short-ok)\n    printf '%%PDF-1.4\\n' > \"$out/main.pdf\"\n    printf 'ok\\n' > \"$out/main.log\"\n    exit 0\n    ;;\nesac\n",
            mode_file.display(),
            v1_fixture.display(),
            v2_fixture.display(),
        );
        for name in ["latexmk", "pdflatex"] {
            let p_tool = tools.join(name);
            crate::test_support::write_exe(&(p_tool), &script_body).unwrap();
        }

        // Exercise BOTH direct_build (untrusted / no latexmk) AND latexmk paths.
        for (label, trusted, use_latexmk) in
            [("direct_build", false, false), ("latexmk", true, true)]
        {
            let sub = tempfile::tempdir().unwrap();
            std::fs::write(sub.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
            let mut p = Project::open(sub.path()).unwrap();
            p.trusted = trusted;
            p.config.fast_preamble = false;
            let latexmk_path = if use_latexmk {
                tools.join("latexmk")
            } else {
                PathBuf::from("/nonexistent/latexmk")
            };
            let opts = BuildOptions {
                latexmk: &latexmk_path,
                bin_dir: Some(&tools),
                installer: None,
                miktex: false,
                perl_dir: None,
            };

            // 1. Clean v1 succeeds -> Fresh + `.last-good.*` protected cleanly.
            std::fs::write(&mode_file, "good").unwrap();
            let (_tx, rx) = oneshot::channel();
            let o1 = build_with(&p, &opts, rx, false, true).await.unwrap();
            assert_eq!(o1.status, Status::Success, "{label}");
            assert_eq!(o1.pdf_freshness, PdfFreshness::Fresh, "{label}");
            assert_eq!(
                std::fs::read(last_good_pdf_path(&p)).unwrap(),
                v1_bytes,
                "{label}: clean build must populate .last-good.pdf"
            );
            assert_eq!(
                std::fs::read(last_good_synctex_path(&p)).unwrap(),
                b"synctex-v1",
                "{label}: clean build must populate .last-good.synctex.gz"
            );

            // 2. PartialWithErrors v2 writes broken PDF v2 + broken synctex v2 while preserving v1.
            std::fs::write(&mode_file, "partial").unwrap();
            let (_tx, rx) = oneshot::channel();
            let o2 = build_with(&p, &opts, rx, false, true).await.unwrap();
            assert_eq!(o2.status, Status::Failed, "{label}");
            assert_eq!(o2.pdf_freshness, PdfFreshness::PartialWithErrors, "{label}");
            assert_eq!(o2.pdf.as_deref(), Some(p.pdf_path().as_path()), "{label}");
            assert_eq!(std::fs::read(last_good_pdf_path(&p)).unwrap(), v1_bytes);

            // 3a. Fatal non-truncating Build 3 IMMEDIATELY (within 2 s MTIME_SLACK): must NOT
            // falsely report PartialWithErrors and usable_pdf()/usable_synctex() MUST return v1!
            std::fs::write(&mode_file, "fatal-no-touch").unwrap();
            let (_tx, rx) = oneshot::channel();
            let o3_fast = build_with(&p, &opts, rx, false, true).await.unwrap();
            assert_eq!(o3_fast.status, Status::Failed, "{label} (<2s)");
            assert_eq!(
                o3_fast.pdf_freshness,
                PdfFreshness::Stale,
                "{label} (<2s): must not falsely report PartialWithErrors"
            );
            assert!(o3_fast.pdf.is_none(), "{label} (<2s)");
            assert_eq!(
                usable_pdf(&p),
                Some(last_good_pdf_path(&p)),
                "{label} (<2s): usable_pdf must return v1 last-good"
            );
            assert_eq!(
                std::fs::read(usable_pdf(&p).unwrap()).unwrap(),
                v1_bytes,
                "{label} (<2s): usable_pdf bytes must be v1, never broken v2"
            );
            assert_eq!(
                usable_synctex(&p),
                Some(last_good_synctex_path(&p)),
                "{label} (<2s): usable_synctex must return v1 last-good"
            );
            assert_eq!(
                std::fs::read(usable_synctex(&p).unwrap()).unwrap(),
                b"synctex-v1"
            );

            // 3b. Repeat PartialWithErrors v2, backdate v2's mtime beyond MTIME_SLACK (> 2 s),
            // then run fatal non-truncating Build 3: must STILL return Stale + v1 (never v2!).
            std::fs::write(&mode_file, "partial").unwrap();
            let (_tx, rx) = oneshot::channel();
            let o2b = build_with(&p, &opts, rx, false, true).await.unwrap();
            assert_eq!(
                o2b.pdf_freshness,
                PdfFreshness::PartialWithErrors,
                "{label}"
            );
            let old = SystemTime::now() - Duration::from_secs(10);
            std::fs::File::options()
                .write(true)
                .open(p.pdf_path())
                .unwrap()
                .set_modified(old)
                .unwrap();

            std::fs::write(&mode_file, "fatal-no-touch").unwrap();
            let (_tx, rx) = oneshot::channel();
            let o3_old = build_with(&p, &opts, rx, false, true).await.unwrap();
            assert_eq!(o3_old.status, Status::Failed, "{label} (>2s)");
            assert_eq!(o3_old.pdf_freshness, PdfFreshness::Stale, "{label} (>2s)");
            assert!(o3_old.pdf.is_none(), "{label} (>2s)");
            assert_eq!(
                usable_pdf(&p),
                Some(last_good_pdf_path(&p)),
                "{label} (>2s)"
            );
            assert_eq!(
                std::fs::read(usable_pdf(&p).unwrap()).unwrap(),
                v1_bytes,
                "{label} (>2s): usable_pdf must return v1, never broken v2"
            );

            // 4. Status::Success with an invalid (< 64-byte) PDF must NOT report Fresh or clobber v1.
            std::fs::write(&mode_file, "short-ok").unwrap();
            let (_tx, rx) = oneshot::channel();
            let o4 = build_with(&p, &opts, rx, false, true).await.unwrap();
            assert_eq!(o4.pdf_freshness, PdfFreshness::Stale, "{label} (short-ok)");
            assert!(o4.pdf.is_none(), "{label} (short-ok)");
            assert_eq!(
                std::fs::read(usable_pdf(&p).unwrap()).unwrap(),
                v1_bytes,
                "{label} (short-ok): invalid PDF on exit 0 must not overwrite v1"
            );

            // 5. After `clean()` removes OK_STAMP, `.last-good.pdf` remains valid even if `.last-good`
            // was missing before `clean()`.
            std::fs::write(&mode_file, "good").unwrap();
            let (_tx, rx) = oneshot::channel();
            assert_eq!(
                build_with(&p, &opts, rx, false, true)
                    .await
                    .unwrap()
                    .pdf_freshness,
                PdfFreshness::Fresh
            );
            let _ = std::fs::remove_file(last_good_pdf_path(&p));
            clean(&p).unwrap();
            assert_eq!(
                std::fs::read(last_good_pdf_path(&p)).unwrap(),
                v1_bytes,
                "{label}: clean() must preserve clean PDF in .last-good.pdf before dropping OK_STAMP"
            );
        }
    }

    #[test]
    fn stable_hasher_and_persisted_fingerprints_are_deterministic_sha256() {
        // Known SHA-256 of empty stream confirms deterministic hashing independent of Rust stdlib (`BUG-193`).
        assert_eq!(
            StableHasher::new().finish_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // Domain separation: ("a", "bc") != ("ab", "c").
        let mut h1 = StableHasher::new();
        h1.update_str("a");
        h1.update_str("bc");
        let mut h2 = StableHasher::new();
        h2.update_str("ab");
        h2.update_str("c");
        assert_ne!(h1.finish_hex(), h2.finish_hex());

        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let p = Project::open(d.path()).unwrap();
        let fh = files_hash(&p);
        assert_eq!(fh.len(), 64);
        assert!(fh.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(fh, files_hash(&p));

        let outdir = p.outdir_abs();
        std::fs::create_dir_all(&outdir).unwrap();
        std::fs::write(outdir.join("main.aux"), "\\citation{a}\n\\bibdata{refs}\n").unwrap();
        let fp = bib_fingerprint(&p, false).unwrap();
        let hex = fp.strip_prefix("bibtex:").unwrap();
        assert_eq!(hex.len(), 64);
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(fp, bib_fingerprint(&p, false).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn read_capped_and_read_tail_reject_non_regular_files_without_blocking() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("dir");
        std::fs::create_dir(&sub).unwrap();
        assert!(read_capped(&sub, 1024).is_empty());
        assert!(read_tail(&sub, 1024).is_empty());

        let zero = d.path().join("zero");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        assert!(read_capped(&zero, 1024).is_empty());
        assert!(read_tail(&zero, 1024).is_empty());

        let fifo = d.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(read_capped(&fifo, 1024).is_empty());
        assert!(read_tail(&fifo, 1024).is_empty());
    }

    /// A tool the build runs must never write to the process's own stdout/stderr: the CLI's
    /// `--json` output and the app's logs share them, so a chatty TeX would corrupt both.
    /// The build runs in a child of this test binary, so its inherited descriptors are
    /// observable from here.
    #[cfg(unix)]
    #[test]
    fn build_tool_output_never_reaches_the_parents_stdout() {
        const MARKER: &str = "LEMMATA-TOOL-OUTPUT-LEAK";
        const CHILD: &str = "LEMMATA_STDOUT_LEAK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "build::tests::build_tool_output_never_reaches_the_parents_stdout",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "the child build failed:\n{stderr}");
            // Guard against the filter matching nothing, which would make this vacuous.
            assert!(
                stdout.contains("1 passed"),
                "the child ran no test:\n{stdout}"
            );
            assert!(
                !stdout.contains(MARKER),
                "the tool's stdout leaked into ours:\n{stdout}"
            );
            assert!(
                !stderr.contains(MARKER),
                "the tool's stderr leaked into ours:\n{stderr}"
            );
            return;
        }
        // Child: an engine that is loud on both streams but still builds cleanly.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
            let tools = d.path().join("tools");
            std::fs::create_dir_all(&tools).unwrap();
            crate::test_support::write_exe(
                &tools.join("pdflatex"),
                format!(
                    "#!/bin/sh\necho {MARKER}\necho {MARKER} >&2\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nprintf 'ok\\n' > \"$out/main.log\"\nprintf 'pdf' > \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\n"
                ),
            )
            .unwrap();
            let p = Project::open(d.path()).unwrap();
            std::fs::create_dir_all(p.outdir_abs()).unwrap();
            let opts = BuildOptions {
                latexmk: Path::new("/nonexistent/latexmk"),
                bin_dir: Some(&tools),
                installer: None,
                miktex: false,
                perl_dir: None,
            };
            let (_tx, mut rx) = oneshot::channel();
            let out = direct_build(
                &p,
                &opts,
                Duration::from_secs(30),
                &mut rx,
                None,
                false,
                &[],
                false,
            )
            .await
            .unwrap();
            assert_eq!(out.status, Status::Success);
        });
    }
}
