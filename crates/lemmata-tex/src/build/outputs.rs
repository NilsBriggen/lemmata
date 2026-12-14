use super::*;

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
pub fn unlink_if_symlink(path: &Path) {
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        let _ = std::fs::remove_file(path);
    }
}

pub fn write_build_file(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    unlink_if_symlink(path);
    std::fs::write(path, bytes)
}

/// Copies a regular file `src` to `dst` using OS copy-on-write reflink when available (`FICLONE`
/// on Linux, `clonefile` on macOS), falling back to `lemmata_env::fs::copy_atomic`. Never uses
/// `hard_link`, so truncating `src` (`O_TRUNC`) can never damage `dst` (`BD-9`).
pub fn copy_reflink_or_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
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
pub fn try_reflink_linux(src: &Path, dst: &Path) -> std::io::Result<()> {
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
pub fn try_reflink_macos(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    // SAFETY: declares Darwin's `int clonefile(const char *, const char *, uint32_t)`, which
    // `libSystem` always provides on the macOS versions we support (10.12+).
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
pub fn preserve_last_good_rename(project: &Project) {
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
pub fn preserve_last_good_copy(project: &Project) {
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
pub fn remove_stale_primary_outputs(project: &Project) {
    let _ = std::fs::remove_file(project.pdf_path());
    let _ = std::fs::remove_file(out_file(project, "synctex.gz"));
}

/// Checks whether build artifacts survived cancellation cleanly (`BD-3`): `main.aux` is a
/// non-empty regular file and either `<stem>.pdf` is valid or (`direct_build` renamed it to
/// `<stem>.last-good.pdf` before TeX opened a new PDF and `<stem>.pdf` was never truncated).
#[cfg(test)]
pub fn cancel_artifacts_intact(project: &Project) -> bool {
    cancel_artifacts_intact_paths(
        &out_file(project, "aux"),
        &project.pdf_path(),
        &last_good_pdf_path(project),
    )
}

pub fn cancel_artifacts_intact_paths(aux: &Path, pdf: &Path, last_good: &Path) -> bool {
    let aux_ok = std::fs::metadata(aux).is_ok_and(|m| m.is_file() && m.len() > 0);
    if !aux_ok {
        return false;
    }
    is_valid_pdf(pdf) || (!pdf.exists() && is_valid_pdf(last_good))
}

/// Where TeX and its helpers write `ext` output for the main file. They put it
/// flat in the build folder, so `src/main.tex` gives `main.ext`, not `src/main.ext`.
pub fn out_file(project: &Project, ext: &str) -> PathBuf {
    let stem = project.main.file_stem().unwrap_or_default();
    let mut name = stem.to_os_string();
    name.push(".");
    name.push(ext);
    project.outdir_abs().join(name)
}
