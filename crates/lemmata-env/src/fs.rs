//! Writing user files so a crash, a full disk or a link planted by a project can't damage them,
//! and checking names that come from snapshots, archives and documents before they become paths.

use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The most of a project's text file that is read: more is no LaTeX source.
pub const TEXT_LIMIT: u64 = 64 << 20;
/// The most of any other project file (a PDF, an image) that is read.
pub const FILE_LIMIT: u64 = 1 << 30;

fn format_size_limit(limit: u64) -> String {
    if limit >= 1 << 20 {
        format!("{} MB", limit >> 20)
    } else if limit >= 1 << 10 {
        format!("{} KB", limit >> 10)
    } else if limit == 1 {
        "1 byte".to_string()
    } else {
        format!("{limit} bytes")
    }
}

/// The bytes of `path`, a file a project may have planted, at most `limit` of them. Only a
/// regular file is read: a link to /dev/zero never ends and one to a named pipe never answers.
pub fn read_limited(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if meta.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds maximum size of {}", format_size_limit(limit)),
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds maximum size of {}", format_size_limit(limit)),
        ));
    }
    Ok(bytes)
}

/// `std::fs::read` for files a project may have planted (see `read_limited`).
pub fn read(path: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
    read_limited(path.as_ref(), FILE_LIMIT)
}

/// `std::fs::read_to_string` for files a project may have planted (see `read_limited`).
pub fn read_to_string(path: impl AsRef<Path>) -> std::io::Result<String> {
    String::from_utf8(read_limited(path.as_ref(), TEXT_LIMIT)?)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Windows-1252's characters for 0x80..=0x9F; the five it leaves out stay the C1 controls of
/// the same number, so every byte comes back as it was.
const CP1252_HIGH: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

/// A text file's text: UTF-8, else Windows-1252, which older documents with
/// `\usepackage[latin1]{inputenc}` (or cp1252) are written in. True when it was the latter.
pub fn decode_text(bytes: Vec<u8>) -> (String, bool) {
    match String::from_utf8(bytes) {
        Ok(text) => (text, false),
        Err(e) => {
            let text = e
                .as_bytes()
                .iter()
                .map(|&b| match b {
                    0x80..=0x9f => CP1252_HIGH[usize::from(b - 0x80)],
                    _ => char::from(b),
                })
                .collect();
            (text, true)
        }
    }
}

/// `text` in Windows-1252, or the first character it can't hold.
pub fn encode_cp1252(text: &str) -> Result<Vec<u8>, char> {
    text.chars()
        .map(|c| match u32::from(c) {
            n @ (0..=0x7f | 0xa0..=0xff) => Ok(n as u8),
            _ => CP1252_HIGH
                .iter()
                .position(|&h| h == c)
                .map(|i| 0x80 + i as u8)
                .ok_or(c),
        })
        .collect()
}

/// A project's text file as the editor reads it: UTF-8, else Windows-1252 (see `decode_text`).
/// Unlike `read_to_string`, an old latin1 document is not an error.
pub fn read_text(path: impl AsRef<Path>) -> std::io::Result<String> {
    Ok(decode_text(read_limited(path.as_ref(), TEXT_LIMIT)?).0)
}

/// `text` as the bytes to write over `path`: in Windows-1252 when the file on disk is not UTF-8,
/// so an edit keeps the encoding the document declares.
pub fn encode_like_disk(path: &Path, text: &str) -> std::io::Result<Vec<u8>> {
    if read_limited(path, TEXT_LIMIT).is_ok_and(|d| std::str::from_utf8(&d).is_err()) {
        return encode_cp1252(text).map_err(|c| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "it is written in Windows-1252 (latin1), which has no {c:?}. Remove the character, or convert the file to UTF-8"
                ),
            )
        });
    }
    Ok(text.as_bytes().to_vec())
}

/// `std::fs::copy` for files a project may have planted: only a regular file, as copying a link to
/// /dev/zero would fill the disk and one to a named pipe would wait forever.
pub fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>) -> std::io::Result<u64> {
    if !std::fs::metadata(from.as_ref())?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", from.as_ref().display()),
        ));
    }
    std::fs::copy(from, to)
}

/// `rel` as a path inside a folder: relative, made only of plain names (no `..`, no `.`, nothing
/// empty), and without a backslash (a separator on Windows) or, on Windows, a colon (a drive
/// letter). Names from snapshots, archives and documents go through this before they are joined
/// onto a project folder.
pub fn inside_rel(rel: &str) -> Option<PathBuf> {
    // The text-level check keeps the old answer for every `str` (it also rejects the
    // non-ASCII control characters, which have no single byte in their encoded form).
    if rel.chars().any(char::is_control) {
        return None;
    }
    inside_rel_os(Path::new(rel))
}

/// [`inside_rel`] for a path that may not be UTF-8 (an `OsStr` name from a snapshot or an
/// archive): relative, made only of plain names, no `\` separator (a legal name byte on Unix,
/// but a path written on Windows could smuggle one) and, on Windows, no `:` drive letter.
/// Control bytes are checked in the platform encoding, so a non-UTF-8 name is still rejected.
pub fn inside_rel_os(rel: &Path) -> Option<PathBuf> {
    let bytes = rel.as_os_str().as_encoded_bytes();
    let plain = !bytes.is_empty()
        && !bytes.contains(&b'\\')
        && !crate::platform::bytes_have_reserved_colon(bytes)
        && !bytes.iter().any(|b| *b < 0x20 || *b == 0x7f)
        && !rel.is_absolute()
        && rel.components().all(|c| matches!(c, Component::Normal(_)));
    plain.then(|| rel.to_path_buf())
}

/// The user-facing reason a path can't be used as a `String`: the UI and every
/// project-relative API address files by text, and a lossy conversion of this name would
/// address a different file.
pub const NON_UTF8_PATH: &str =
    "This file/folder name isn't valid UTF-8; Lemmata can't safely edit it. Rename it to open it.";

/// `path` as text only when that text names the same file: the exact conversion, never
/// `to_string_lossy`.
pub fn exact_str(path: &Path) -> Option<&str> {
    path.to_str()
}

/// `path` for a message or a label: invalid bytes are shown as `\xNN` (and a Windows lone
/// surrogate as its WTF-8 bytes), so two look-alike names still differ.
pub fn display_escaped(path: &Path) -> String {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                return out;
            }
            Err(e) => {
                let (valid, after) = rest.split_at(e.valid_up_to());
                out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                let bad = e.error_len().unwrap_or(after.len());
                for b in &after[..bad] {
                    out.push_str(&format!("\\x{b:02x}"));
                }
                rest = &after[bad..];
            }
        }
    }
}

/// [`NON_UTF8_PATH`] naming `path` in [`display_escaped`] form.
pub fn non_utf8_error(path: &Path) -> String {
    format!("{NON_UTF8_PATH} ({})", display_escaped(path))
}

/// A child of `parent` whose name is not valid UTF-8 but reads as `name` when converted
/// lossily: acting on `name` would open, save over or move that other file. `name` must
/// itself be UTF-8 (it came from a `String` path).
pub fn lossy_shadow(parent: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
    let wanted = name.to_str()?;
    let read = std::fs::read_dir(parent).ok()?;
    read.flatten().find_map(|e| {
        let real = e.file_name();
        (real.to_str().is_none() && real.to_string_lossy() == wanted).then(|| e.path())
    })
}

/// [`lossy_shadow`] for every component of `rel` under `root`: `Some` when any folder or file
/// on the way is only nameable in lossy form, with its real path. Checked even when the exact
/// path exists: with both `bad\xff.tex` and `bad\u{fffd}.tex` present, either name is ambiguous
/// and neither should be touched.
pub fn shadow_in_path(root: &Path, rel: &Path) -> Option<PathBuf> {
    let mut cur = root.to_path_buf();
    for component in rel.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        if let Some(shadow) = lossy_shadow(&cur, name) {
            return Some(shadow);
        }
        cur.push(name);
    }
    None
}

/// `path` canonicalized, on Windows without the `\\?\` prefix `canonicalize` adds.
fn canonical_clean(path: &Path) -> Option<PathBuf> {
    let real = path.canonicalize().ok()?;
    #[cfg(windows)]
    {
        let s = real.to_string_lossy();
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return Some(PathBuf::from(format!(r"\\{unc}")));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
        {
            return Some(PathBuf::from(rest));
        }
    }
    Some(real)
}

/// Resolves `path` through its longest existing ancestor, failing if `path` is empty, if any
/// existing component is a dangling symlink, or if a missing tail contains non-normal segments
/// (`..`).
fn resolved_checked(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        if cur.as_os_str().is_empty() {
            let base = canonical_clean(Path::new("."))?;
            return Some(tail.into_iter().rev().fold(base, |p, c| p.join(c)));
        }
        if cur.symlink_metadata().is_ok() {
            // An existing file, folder or link: canonicalize resolves links and fails on a
            // dangling symlink.
            let base = canonical_clean(cur)?;
            return Some(tail.into_iter().rev().fold(base, |p, c| p.join(c)));
        }
        // `file_name` returns `None` for `..`, `.` and roots, rejecting traversal in missing tails.
        let name = cur.file_name()?.to_os_string();
        tail.push(name);
        cur = cur.parent()?;
    }
}

/// `path` with links resolved, as far as it exists; on Windows without the `\\?\` prefix
/// `canonicalize` adds.
fn resolved(path: &Path) -> PathBuf {
    resolved_checked(path).unwrap_or_else(|| path.to_path_buf())
}

#[cfg(windows)]
fn has_foreign_prefix(root: &Path, full: &Path) -> bool {
    use std::path::Prefix;
    let unc_pair = |p: &Path| match p.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some((
                server.to_string_lossy().to_ascii_lowercase(),
                share.to_string_lossy().to_ascii_lowercase(),
            )),
            _ => None,
        },
        _ => None,
    };
    let verbatim_ns = |p: &Path| match p.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Verbatim(ns) => Some(ns.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        },
        _ => None,
    };
    match full.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => unc_pair(full) != unc_pair(root),
            Prefix::Verbatim(_) => verbatim_ns(full) != verbatim_ns(root),
            Prefix::DeviceNS(_) => true,
            _ => false,
        },
        _ => false,
    }
}

#[cfg(not(windows))]
fn has_foreign_prefix(_root: &Path, _full: &Path) -> bool {
    false
}

/// Whether `rel` is lexically confined beneath a project root (no absolute root, Windows prefix /
/// UNC share, `..` traversal, or NUL byte).
fn is_safe_project_rel(rel: &Path) -> bool {
    if rel.as_os_str().as_encoded_bytes().contains(&0) {
        return false;
    }
    rel.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Whether `full`, a path associated with the project in `root`, may be read.
/// Always `true` when `trusted`; otherwise requires `full` to exist and canonicalize inside
/// `canonical(root)` (handling Windows `\\?\` / UNC prefixes and macOS `/var -> /private/var`).
pub fn may_read(root: &Path, trusted: bool, full: &Path) -> bool {
    if trusted {
        return true;
    }
    if has_foreign_prefix(root, full) {
        return false;
    }
    let (Some(root_real), Some(target)) = (canonical_clean(root), canonical_clean(full)) else {
        return false;
    };
    target.starts_with(&root_real)
}

/// Reads raw bytes of a project file at `rel` under `root`, enforcing:
/// - lexical and canonical containment under `root` when `!trusted` (blocking symlinks outside
///   `root`, `..` traversal, absolute paths, and Windows UNC shares),
/// - `metadata().is_file()` before open and `file.metadata()?.is_file()` after open (rejecting
///   FIFOs, devices, and directories),
/// - a strict `max_bytes` size limit (returning `ErrorKind::InvalidData` when exceeded).
pub fn read_project_bytes(
    root: &Path,
    trusted: bool,
    rel: &Path,
    max_bytes: u64,
) -> std::io::Result<Vec<u8>> {
    if !trusted && !is_safe_project_rel(rel) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is outside the project, and Lemmata reads outside the project only when trusted",
                rel.display()
            ),
        ));
    }
    let full = root.join(rel);
    if trusted {
        return read_limited(&full, max_bytes);
    }
    if !may_read(root, false, &full) {
        let root_real = canonical_clean(root);
        if root_real.is_none()
            && root
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} not found", rel.display()),
            ));
        }
        if let (Some(root_real), Some(target)) = (root_real, resolved_checked(&full))
            && target.starts_with(&root_real)
            && full.symlink_metadata().is_err()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} not found", rel.display()),
            ));
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is outside the project, and Lemmata reads outside the project only when trusted",
                rel.display()
            ),
        ));
    }
    read_confined(&full, root, rel, max_bytes)
}

/// Reads `full`, a path just checked to be inside `root`, through a single opened file. The
/// descriptor must be a regular file within `max_bytes`, and on Unix it must be the file the
/// containment check resolves to now, so a link swapped in after the check can neither redirect
/// the read outside the project nor hang it on a pipe.
fn read_confined(full: &Path, root: &Path, rel: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let outside = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is outside the project, and Lemmata reads outside the project only when trusted",
                rel.display()
            ),
        )
    };
    // Reject a pipe or device before opening: opening a FIFO would wait for a writer.
    if !std::fs::metadata(full)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file = std::fs::File::open(full)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if meta.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "file exceeds maximum size of {}",
                format_size_limit(max_bytes)
            ),
        ));
    }
    let (Some(root_real), Some(target)) = (canonical_clean(root), canonical_clean(full)) else {
        return Err(outside());
    };
    if !target.starts_with(&root_real) {
        return Err(outside());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let resolved = std::fs::metadata(&target).map_err(|_| outside())?;
        if (resolved.dev(), resolved.ino()) != (meta.dev(), meta.ino()) {
            return Err(outside());
        }
    }
    #[cfg(not(unix))]
    let _ = &target;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "file exceeds maximum size of {}",
                format_size_limit(max_bytes)
            ),
        ));
    }
    Ok(bytes)
}

/// Reads a project text file at `rel` under `root` with the same sandbox, regular-file, and
/// `max_bytes` guarantees as [`read_project_bytes`], decoding UTF-8 with Windows-1252 fallback
/// (via [`decode_text`]).
pub fn read_project_text(
    root: &Path,
    trusted: bool,
    rel: &Path,
    max_bytes: u64,
) -> std::io::Result<String> {
    Ok(decode_text(read_project_bytes(root, trusted, rel, max_bytes)?).0)
}

/// Whether `path`, a file of the project in `root`, may be written. A link there is followed by
/// `stage`; one that leads out of the project only in a project the user trusts, so a project
/// can't point its `refs.bib` at `~/.bashrc` and have an edit or a sync overwrite it.
pub fn may_write(root: &Path, trusted: bool, path: &Path) -> std::io::Result<()> {
    if trusted {
        return Ok(());
    }
    // Resolve both root and target through their longest existing ancestor: handles macOS's
    // `/var -> /private/var` even for nested missing folders, while rejecting symlinked folders
    // pointing outside the project and dangling links.
    if !has_foreign_prefix(root, path)
        && let (Some(root_real), Some(target)) = (resolved_checked(root), resolved_checked(path))
        && target.starts_with(&root_real)
    {
        return Ok(());
    }
    let name = path.strip_prefix(root).unwrap_or(path).display();
    Err(std::io::Error::other(format!(
        "{name} links to a file outside the project, and Lemmata writes through such a link only in a project you trust"
    )))
}

/// Truncates `name` to at most `max_bytes` on a UTF-8 character boundary so staged temp filenames
/// never hit `ENAMETOOLONG` on 255-byte filesystems (`BUG-140`).
fn truncate_name(name: &str, max_bytes: usize) -> &str {
    if name.len() <= max_bytes {
        return name;
    }
    let mut end = max_bytes;
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

fn is_replace_blocked(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(5 | 32 | 33)) {
        return true;
    }
    false
}

fn needs_defer_perms(perms: &std::fs::Permissions) -> bool {
    if perms.readonly() {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if (perms.mode() & 0o600) != 0o600 {
            return true;
        }
    }
    false
}

/// Fallback when atomic rename is refused (Windows open-file lock, or a read-only folder containing
/// a writable file): stream the staged temp file into `dst` in place without buffering in memory.
fn overwrite_in_place(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(src) {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if (mode & 0o400) == 0 {
            let _ = std::fs::set_permissions(src, std::fs::Permissions::from_mode(mode | 0o400));
        }
    }
    let mut reader = std::fs::File::open(src)?;
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dst)?;
    std::io::copy(&mut reader, &mut writer)?;
    writer.sync_all()?;
    Ok(())
}

/// New content for one file, written beside it and not yet in place. Dropped without `commit`, it
/// removes the temporary file and leaves the target as it was.
pub struct Staged {
    tmp: PathBuf,
    target: PathBuf,
    preserve_perms: Option<std::fs::Permissions>,
    done: bool,
}

/// Creates a uniquely named temporary file beside `path` using `create_new(true)` (PID, timestamp,
/// and atomic counter) and returns `(Staged, File)` for streaming writes. A link at `path` is
/// followed to its resolved target so the link itself stays intact.
pub fn stage_file(path: &Path) -> std::io::Result<(Staged, std::fs::File)> {
    static N: AtomicU64 = AtomicU64::new(0);
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "destination path has no file name",
        ));
    }
    let target = resolved(path);
    let raw_name = target
        .file_name()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "destination path has no file name",
            )
        })?
        .to_string_lossy()
        .into_owned();
    let preserve_perms = match std::fs::metadata(&target) {
        Ok(meta) if meta.is_dir() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                format!("{} is a directory", target.display()),
            ));
        }
        Ok(meta) => Some(meta.permissions()),
        Err(_) => None,
    };
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = truncate_name(&raw_name, 64);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    for _ in 0..16 {
        let n = N.fetch_add(1, Ordering::Relaxed);
        // Hidden, so file watchers and the tree ignore it.
        let tmp = dir.join(format!(
            ".{name}.{}-{stamp:x}-{n}.lemmata-tmp",
            std::process::id()
        ));
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let mut deferred_perms = None;
        if let Some(perms) = preserve_perms {
            if needs_defer_perms(&perms) {
                deferred_perms = Some(perms);
            } else {
                let _ = std::fs::set_permissions(&tmp, perms);
            }
        }
        let staged = Staged {
            tmp,
            target,
            preserve_perms: deferred_perms,
            done: false,
        };
        return Ok((staged, file));
    }
    Err(std::io::Error::other(
        "no free name for a temporary file beside it",
    ))
}

/// Writes `bytes` beside `path` and waits until they are on the disk, so the rename in `commit`
/// can't leave an empty file after a power cut. A link at `path` is followed: the file it names
/// gets the text, the link stays (a bibliography shared between projects). The temporary file is
/// created anew under a fresh name, so a link a project planted there can't redirect the write.
pub fn stage(path: &Path, bytes: &[u8]) -> std::io::Result<Staged> {
    let (staged, mut file) = stage_file(path)?;
    let res = file.write_all(bytes).and_then(|()| file.sync_all());
    // Close the handle before returning on error so Windows allows `Drop` to unlink `tmp`.
    drop(file);
    res?;
    Ok(staged)
}

fn remove_tmp(path: &Path) {
    if std::fs::remove_file(path).is_err() {
        #[cfg(windows)]
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                // Windows-only: clears FILE_ATTRIBUTE_READONLY so the staged temp file can be unlinked.
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(path, perms);
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

impl Staged {
    /// The file the content goes to: the one a link at the given path names.
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// The uniquely named temporary file currently holding the staged content.
    pub fn temp_path(&self) -> &Path {
        &self.tmp
    }

    /// Explicitly sets permissions on the staged file (overriding any permissions preserved from an
    /// existing target). Useful for executable updates (`0o755` on Unix).
    pub fn set_permissions(&mut self, perm: std::fs::Permissions) -> std::io::Result<()> {
        std::fs::set_permissions(&self.tmp, perm)?;
        self.preserve_perms = None;
        Ok(())
    }

    /// Puts the staged content in place. Windows refuses to rename over a file another program
    /// holds open (TeX keeps its input open while it runs); then the file is overwritten in place.
    pub fn commit(mut self) -> std::io::Result<PathBuf> {
        // The file keeps its existing permissions (an edited script stays executable) unless the
        // caller explicitly called `set_permissions`.
        if let Some(perms) = self.preserve_perms.take() {
            let _ = std::fs::set_permissions(&self.tmp, perms);
        }
        match std::fs::rename(&self.tmp, &self.target) {
            Ok(()) => {
                self.done = true;
                Ok(std::mem::take(&mut self.target))
            }
            Err(e) if is_replace_blocked(&e) => {
                let res = overwrite_in_place(&self.tmp, &self.target);
                remove_tmp(&self.tmp);
                self.done = true;
                res.map(|()| std::mem::take(&mut self.target))
            }
            Err(e) => Err(e),
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.done {
            remove_tmp(&self.tmp);
        }
    }
}

/// `stage` and `commit` in one go. Returns the file written, as `Staged::target`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    stage(path, bytes)?.commit()
}

/// Copies a regular file `src` to `dst` atomically via [`stage_file`] (unique `create_new(true)`
/// temp file beside `dst`, `sync_all`, and atomic rename with Windows in-place fallback).
/// Rejects non-regular files (FIFOs, devices, directories) both before and after opening `src`,
/// and cleans up the temporary file on any error.
pub fn copy_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
    if !std::fs::metadata(src)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", src.display()),
        ));
    }
    let mut reader = std::fs::File::open(src)?;
    if !reader.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", src.display()),
        ));
    }
    let (staged, mut writer) = stage_file(dst)?;
    let copy_res = std::io::copy(&mut reader, &mut writer).and_then(|_| writer.sync_all());
    // Close both handles before returning or committing so Windows never blocks unlink/rename.
    drop(writer);
    drop(reader);
    copy_res?;
    staged.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_names_inside_the_folder_pass() {
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "./a",
            "a\\..\\b",
            "a\nb",
        ] {
            assert!(inside_rel(bad).is_none(), "{bad:?}");
        }
        for good in [
            "main.tex",
            "ch/Einführung.tex",
            "my chapter.tex",
            ".lemmata/x",
        ] {
            assert_eq!(inside_rel(good), Some(PathBuf::from(good)), "{good:?}");
        }
        // A colon is a drive letter only on Windows; elsewhere it is a name like any other.
        assert_eq!(inside_rel("C:x").is_none(), cfg!(windows));
        assert_eq!(inside_rel("Fig: a.pdf").is_none(), cfg!(windows));
    }

    #[cfg(unix)]
    #[test]
    fn inside_rel_os_keeps_non_utf8_names_but_rejects_escapes() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let ok = Path::new(OsStr::from_bytes(b"ch/caf\xe9/\xff.tex"));
        assert_eq!(inside_rel_os(ok), Some(ok.to_path_buf()));
        for bad in [
            &b""[..],
            b"/etc/passwd",
            b"../x",
            b"a/../../x",
            b"./a",
            b"a\\..\\b",
            b"a\nb",
            b"a\x7fb",
        ] {
            let p = Path::new(OsStr::from_bytes(bad));
            assert!(inside_rel_os(p).is_none(), "{bad:?}");
        }
    }

    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_utf8_name_is_escaped_and_never_looks_exact() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad = Path::new(OsStr::from_bytes(b"dir/bad\xff.tex"));
        assert_eq!(exact_str(bad), None);
        assert_eq!(display_escaped(bad), "dir/bad\\xff.tex");
        assert!(non_utf8_error(bad).contains("isn't valid UTF-8"));
        assert!(non_utf8_error(bad).contains("bad\\xff.tex"));

        let good = Path::new("dir/ok.tex");
        assert_eq!(exact_str(good), Some("dir/ok.tex"));
        assert_eq!(display_escaped(good), "dir/ok.tex");

        // A real file and the U+FFFD name its lossy conversion gives: the exact-looking
        // name is ambiguous and must be refused, with the real file named.
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join(OsStr::from_bytes(b"bad\xff.tex"));
        std::fs::write(&real, "real").unwrap();
        assert_eq!(
            shadow_in_path(d.path(), Path::new("bad\u{fffd}.tex")),
            Some(real.clone())
        );
        std::fs::write(d.path().join("bad\u{fffd}.tex"), "look").unwrap();
        assert_eq!(
            shadow_in_path(d.path(), Path::new("bad\u{fffd}.tex")),
            Some(real)
        );
        assert_eq!(shadow_in_path(d.path(), Path::new("other.tex")), None);

        // Also for a folder on the way, not just the final name.
        let dir = d.path().join(OsStr::from_bytes(b"ch\xff"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.tex"), "a").unwrap();
        assert_eq!(
            shadow_in_path(d.path(), Path::new("ch\u{fffd}/a.tex")),
            Some(dir)
        );
    }

    #[test]
    fn a_latin1_file_reads_as_text_and_is_written_back_as_latin1() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a.tex");
        std::fs::write(&f, b"M\xfcller").unwrap();
        assert!(read_to_string(&f).is_err());
        assert_eq!(read_text(&f).unwrap(), "M\u{fc}ller");
        assert_eq!(encode_like_disk(&f, "M\u{fc}ller!").unwrap(), b"M\xfcller!");
        assert!(encode_like_disk(&f, "\u{4e2d}").is_err());
        std::fs::write(&f, "plain").unwrap();
        assert_eq!(
            encode_like_disk(&f, "M\u{fc}").unwrap(),
            "M\u{fc}".as_bytes()
        );
    }

    #[test]
    fn a_write_replaces_the_file_and_leaves_nothing_beside_it() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a.tex");
        std::fs::write(&f, "old").unwrap();
        write_atomic(&f, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
        // Dropped before commit: the file stays as it was.
        drop(stage(&f, b"never").unwrap());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    /// Windows refuses to rename over a file TeX holds open; a read-only folder refuses it here too,
    /// while the file itself stays writable.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cant_be_replaced_is_written_in_place() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("main.tex");
        std::fs::write(&f, "old").unwrap();
        let staged = stage(&f, b"new").unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = staged.commit();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new");
    }

    /// A link to an endless device or a pipe is refused at once, and a file over the limit too.
    #[cfg(unix)]
    #[test]
    fn only_regular_files_up_to_the_limit_are_read() {
        let d = tempfile::tempdir().unwrap();
        let zero = d.path().join("zero.tex");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        assert!(read_to_string(&zero).is_err());
        assert!(read(&zero).is_err());
        let fifo = d.path().join("pipe.tex");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(read_to_string(&fifo).is_err(), "a pipe must not block");
        let f = d.path().join("a.tex");
        std::fs::write(&f, "0123456789").unwrap();
        assert_eq!(read_to_string(&f).unwrap(), "0123456789");
        assert!(read_limited(&f, 9).is_err());
        assert_eq!(read_limited(&f, 10).unwrap().len(), 10);
        assert!(copy(&zero, d.path().join("out")).is_err());
        assert!(copy(&fifo, d.path().join("out")).is_err());
        assert_eq!(copy(&f, d.path().join("out")).unwrap(), 10);
    }

    #[cfg(unix)]
    #[test]
    fn links_at_the_file_are_followed_and_planted_temp_links_are_not() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        let library = shared.path().join("library.bib");
        std::fs::write(&library, "old").unwrap();
        std::fs::set_permissions(&library, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = d.path().join("refs.bib");
        std::os::unix::fs::symlink(&library, &link).unwrap();
        // The temp names the writers before 3.2 used, planted by a project to point elsewhere.
        let victim = shared.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        for name in [
            ".library.bib.0.lemmata-tmp",
            "library.bib.lemmata-tmp",
            ".library.bib.lemmata-tmp",
        ] {
            std::os::unix::fs::symlink(&victim, shared.path().join(name)).unwrap();
        }
        // A link out of the project is written through only when the project is trusted; one
        // that stays inside it always.
        assert!(may_write(d.path(), false, &link).is_err());
        assert!(may_write(d.path(), true, &link).is_ok());
        std::fs::write(d.path().join("real.bib"), "").unwrap();
        std::os::unix::fs::symlink("real.bib", d.path().join("inner.bib")).unwrap();
        assert!(may_write(d.path(), false, &d.path().join("inner.bib")).is_ok());
        assert!(may_write(d.path(), false, &d.path().join("new.bib")).is_ok());
        // The project reached through a link, as macOS's temp folder always is.
        let via = shared.path().join("via");
        std::os::unix::fs::symlink(d.path(), &via).unwrap();
        assert!(may_write(&via, false, &via.join("new.bib")).is_ok());
        assert!(may_write(&via, false, &via.join("newsub/deep/new.bib")).is_ok());
        assert!(may_write(&via, false, &via.join("inner.bib")).is_ok());
        assert!(may_write(&via, false, &via.join("refs.bib")).is_err());
        // A symlinked directory pointing out of the project with a nonexistent subdirectory.
        std::os::unix::fs::symlink(shared.path(), d.path().join("out_dir")).unwrap();
        assert!(may_write(d.path(), false, &d.path().join("out_dir/sub/file.tex")).is_err());
        assert!(may_write(d.path(), true, &d.path().join("out_dir/sub/file.tex")).is_ok());
        std::os::unix::fs::symlink(shared.path().join("nowhere"), d.path().join("dangling.png"))
            .unwrap();
        assert!(may_write(d.path(), false, &d.path().join("dangling.png")).is_err());
        assert!(may_write(d.path(), false, &d.path().join("dangling.png/sub/file.tex")).is_err());
        let written = write_atomic(&link, b"new").unwrap();
        assert_eq!(written, library.canonicalize().unwrap());
        assert!(
            link.symlink_metadata().unwrap().file_type().is_symlink(),
            "the link stays"
        );
        assert_eq!(std::fs::read_to_string(&library).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        let mode = std::fs::metadata(&library).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "keeps its permissions");
    }

    /// `write_atomic` is the one atomic writer in the workspace (the `lemmata-bib`, `-project` and
    /// `-tex` copies were folded into it), so its symlink handling is what every caller relies on.
    #[cfg(unix)]
    mod symlinks {
        use super::*;
        use std::os::unix::fs::symlink;

        fn is_link(p: &Path) -> bool {
            p.symlink_metadata().unwrap().file_type().is_symlink()
        }

        /// Nothing but the named files is left in `dir`: no `.lemmata-tmp` leftovers.
        fn names(dir: &Path) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        }

        #[test]
        fn a_relative_link_is_followed_and_stays_a_link() {
            let d = tempfile::tempdir().unwrap();
            std::fs::create_dir(d.path().join("shared")).unwrap();
            std::fs::write(d.path().join("shared/library.bib"), "old").unwrap();
            symlink("shared/library.bib", d.path().join("refs.bib")).unwrap();

            let written = write_atomic(&d.path().join("refs.bib"), b"new").unwrap();

            assert_eq!(
                written,
                d.path().join("shared/library.bib").canonicalize().unwrap()
            );
            assert!(is_link(&d.path().join("refs.bib")), "the link stays a link");
            assert_eq!(
                std::fs::read_to_string(d.path().join("shared/library.bib")).unwrap(),
                "new"
            );
            assert_eq!(names(d.path()), ["refs.bib", "shared"]);
            assert_eq!(names(&d.path().join("shared")), ["library.bib"]);
        }

        #[test]
        fn a_chain_of_links_is_followed_to_its_end() {
            let d = tempfile::tempdir().unwrap();
            let real = d.path().join("real.txt");
            std::fs::write(&real, "old").unwrap();
            symlink(&real, d.path().join("b")).unwrap();
            symlink(d.path().join("b"), d.path().join("a")).unwrap();

            write_atomic(&d.path().join("a"), b"new").unwrap();

            assert!(is_link(&d.path().join("a")) && is_link(&d.path().join("b")));
            assert!(!is_link(&real));
            assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        }

        #[test]
        fn a_link_in_a_parent_folder_is_followed() {
            let d = tempfile::tempdir().unwrap();
            let elsewhere = tempfile::tempdir().unwrap();
            symlink(elsewhere.path(), d.path().join("out")).unwrap();

            write_atomic(&d.path().join("out/new.tex"), b"text").unwrap();

            assert_eq!(
                std::fs::read_to_string(elsewhere.path().join("new.tex")).unwrap(),
                "text"
            );
            assert_eq!(names(elsewhere.path()), ["new.tex"]);
        }

        #[test]
        fn a_dangling_link_is_replaced_and_never_written_through() {
            let d = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let victim = outside.path().join("not-yet.txt");
            symlink(&victim, d.path().join("trap.txt")).unwrap();

            write_atomic(&d.path().join("trap.txt"), b"data").unwrap();

            assert!(!victim.exists(), "the link's target was created");
            assert!(!is_link(&d.path().join("trap.txt")));
            assert_eq!(
                std::fs::read_to_string(d.path().join("trap.txt")).unwrap(),
                "data"
            );
            assert!(names(outside.path()).is_empty());
        }

        #[test]
        fn a_link_to_a_folder_is_an_error_and_the_folder_is_untouched() {
            let d = tempfile::tempdir().unwrap();
            let dir = d.path().join("dir");
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("inside"), "keep").unwrap();
            symlink(&dir, d.path().join("link")).unwrap();

            let err = write_atomic(&d.path().join("link"), b"x").unwrap_err();

            assert_eq!(err.kind(), std::io::ErrorKind::IsADirectory);
            assert!(is_link(&d.path().join("link")));
            assert_eq!(names(&dir), ["inside"]);
        }

        #[test]
        fn a_staged_write_that_is_dropped_leaves_the_file_and_the_folder_as_they_were() {
            let d = tempfile::tempdir().unwrap();
            let real = d.path().join("real.bib");
            std::fs::write(&real, "old").unwrap();
            symlink("real.bib", d.path().join("refs.bib")).unwrap();

            let staged = stage(&d.path().join("refs.bib"), b"new").unwrap();
            assert_eq!(staged.target(), real.canonicalize().unwrap());
            // Next to the resolved target: canonical, as macOS's temp folder sits behind a link
            // (/var -> /private/var).
            assert!(
                staged
                    .temp_path()
                    .starts_with(d.path().canonicalize().unwrap())
            );
            drop(staged);

            assert_eq!(std::fs::read_to_string(&real).unwrap(), "old");
            assert_eq!(names(d.path()), ["real.bib", "refs.bib"]);
        }
    }

    #[test]
    fn copy_atomic_replaces_cleanly_and_handles_same_file_and_long_names() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src.pdf");
        let dst = d.path().join("dst.pdf");
        std::fs::write(&src, b"%PDF-1.7\x00binary\xff").unwrap();

        copy_atomic(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"%PDF-1.7\x00binary\xff");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2);

        // Overwrite existing destination atomically.
        std::fs::write(&src, b"updated-bytes").unwrap();
        copy_atomic(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"updated-bytes");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2);

        // Copying a file onto itself must not truncate it.
        copy_atomic(&dst, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"updated-bytes");

        // Non-existent parent fails without leaving stray files.
        assert!(copy_atomic(&src, &d.path().join("nope/out.pdf")).is_err());

        // Long filenames (>225 bytes) and multi-byte UTF-8 names must not hit ENAMETOOLONG (BUG-140).
        let long_ascii = format!("{}.tex", "a".repeat(235));
        let long_dst = d.path().join(&long_ascii);
        copy_atomic(&src, &long_dst).unwrap();
        assert_eq!(std::fs::read(&long_dst).unwrap(), b"updated-bytes");

        // `stage()` directly on a 250-byte filename keeps temp component well below 255 bytes.
        let very_long = format!("{}.tex", "b".repeat(246));
        let very_long_dst = d.path().join(&very_long);
        let staged = stage(&very_long_dst, b"staged-ok").unwrap();
        let tmp_name_len = staged.temp_path().file_name().unwrap().len();
        assert!(
            tmp_name_len <= 128,
            "temp filename too long: {tmp_name_len}"
        );
        staged.commit().unwrap();
        assert_eq!(std::fs::read(&very_long_dst).unwrap(), b"staged-ok");

        let long_utf8 = format!("{}.tex", "ü".repeat(100)); // 200 UTF-8 bytes
        let utf8_dst = d.path().join(&long_utf8);
        write_atomic(&utf8_dst, b"ok").unwrap();
        assert_eq!(std::fs::read(&utf8_dst).unwrap(), b"ok");
    }

    #[test]
    fn truncate_name_respects_utf8_boundaries() {
        assert_eq!(truncate_name("short.tex", 64), "short.tex");
        // 3-byte UTF-8 chars ('€'): 64 bytes -> 21 chars = 63 bytes.
        let euros = "€".repeat(30);
        let t = truncate_name(&euros, 64);
        assert_eq!(t.len(), 63);
        assert_eq!(t.chars().count(), 21);
        // 4-byte UTF-8 chars ('🦀'): 64 bytes -> 16 chars = 64 bytes; 63 -> 15 chars = 60 bytes.
        let crabs = "🦀".repeat(20);
        assert_eq!(truncate_name(&crabs, 64).len(), 64);
        assert_eq!(truncate_name(&crabs, 63).len(), 60);
    }

    #[cfg(unix)]
    #[test]
    fn copy_atomic_rejects_non_regular_files_and_stage_file_supports_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let zero = d.path().join("zero");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        let fifo = d.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let subdir = d.path().join("sub");
        std::fs::create_dir(&subdir).unwrap();
        let out = d.path().join("out");

        assert_eq!(
            copy_atomic(&zero, &out).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            copy_atomic(&fifo, &out).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            copy_atomic(&subdir, &out).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert!(!out.exists());

        // `stage_file` + `set_permissions` (for AppImage updater 0o755 & streaming zip exports).
        let bin = d.path().join("app.bin");
        let (mut staged, mut f) = stage_file(&bin).unwrap();
        let tmp = staged.temp_path().to_path_buf();
        assert!(tmp.exists());
        f.write_all(b"#!/bin/sh\n").unwrap();
        f.sync_all().unwrap();
        drop(f);
        staged
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .unwrap();
        staged.commit().unwrap();
        assert!(!tmp.exists());
        assert_eq!(
            std::fs::metadata(&bin).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn may_read_and_read_project_text_enforce_sandbox_caps_and_encoding() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("proj");
        let sibling = parent.path().join("proj-evil");
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();

        let main = root.join("main.tex");
        let ch1 = root.join("chapters/ch1.tex");
        let latin1 = root.join("latin1.tex");
        let secret = sibling.join("secret.tex");
        std::fs::write(&main, "hello utf-8").unwrap();
        std::fs::write(&ch1, "chapter 1").unwrap();
        std::fs::write(&latin1, b"% Autor: M\xfcller \x80 \x93\x94\n").unwrap();
        std::fs::write(&secret, "top secret").unwrap();

        // Containment checks.
        assert!(may_read(&root, false, &main));
        assert!(may_read(&root, false, &ch1));
        assert!(!may_read(&root, false, &secret));
        assert!(may_read(&root, true, &secret));
        assert!(!may_read(&root, false, &root.join("missing.tex")));

        // Reading UTF-8, ./relative, Windows-1252, and raw bytes.
        assert_eq!(
            read_project_text(&root, false, Path::new("main.tex"), TEXT_LIMIT).unwrap(),
            "hello utf-8"
        );
        assert_eq!(
            read_project_text(&root, false, Path::new("./chapters/ch1.tex"), TEXT_LIMIT).unwrap(),
            "chapter 1"
        );
        assert_eq!(
            read_project_text(&root, false, Path::new("latin1.tex"), TEXT_LIMIT).unwrap(),
            "% Autor: M\u{fc}ller \u{20ac} \u{201c}\u{201d}\n"
        );
        assert_eq!(
            read_project_bytes(&root, false, Path::new("latin1.tex"), TEXT_LIMIT).unwrap(),
            b"% Autor: M\xfcller \x80 \x93\x94\n"
        );

        // Missing file inside root -> NotFound.
        assert_eq!(
            read_project_text(&root, false, Path::new("missing.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );

        // Traversal & absolute path escapes -> PermissionDenied when untrusted, allowed when trusted.
        assert_eq!(
            read_project_text(
                &root,
                false,
                Path::new("../proj-evil/secret.tex"),
                TEXT_LIMIT
            )
            .unwrap_err()
            .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            read_project_text(&root, false, &secret, TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            read_project_text(
                &root,
                true,
                Path::new("../proj-evil/secret.tex"),
                TEXT_LIMIT
            )
            .unwrap(),
            "top secret"
        );
        assert_eq!(
            read_project_text(&root, true, &secret, TEXT_LIMIT).unwrap(),
            "top secret"
        );

        // Directory rejected with InvalidInput.
        assert_eq!(
            read_project_text(&root, false, Path::new("chapters"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            read_project_text(&root, false, Path::new("."), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );

        // Byte cap enforcement including boundary and 0 / u64::MAX edge cases.
        let ten = root.join("ten.tex");
        let empty = root.join("empty.tex");
        std::fs::write(&ten, "0123456789").unwrap();
        std::fs::write(&empty, "").unwrap();

        assert_eq!(
            read_project_text(&root, false, Path::new("ten.tex"), 10).unwrap(),
            "0123456789"
        );
        assert_eq!(
            read_project_text(&root, false, Path::new("ten.tex"), 9)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_project_text(&root, false, Path::new("empty.tex"), 0).unwrap(),
            ""
        );
        assert_eq!(
            read_project_text(&root, false, Path::new("ten.tex"), 0)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_project_text(&root, false, Path::new("ten.tex"), u64::MAX).unwrap(),
            "0123456789"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_project_text_blocks_symlinks_outside_root_and_fifos() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("proj");
        let outside = parent.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let real = root.join("real.tex");
        let secret = outside.join("secret.tex");
        std::fs::write(&real, "inside").unwrap();
        std::fs::write(&secret, "secret").unwrap();

        // Inner symlink stays inside project -> allowed even when untrusted.
        let inner_link = root.join("inner.tex");
        std::os::unix::fs::symlink("real.tex", &inner_link).unwrap();
        assert!(may_read(&root, false, &inner_link));
        assert_eq!(
            read_project_text(&root, false, Path::new("inner.tex"), TEXT_LIMIT).unwrap(),
            "inside"
        );

        // Outer symlink escapes project -> blocked when untrusted, allowed when trusted.
        let escape_link = root.join("escape.tex");
        std::os::unix::fs::symlink(&secret, &escape_link).unwrap();
        assert!(!may_read(&root, false, &escape_link));
        assert!(may_read(&root, true, &escape_link));
        assert_eq!(
            read_project_text(&root, false, Path::new("escape.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            read_project_text(&root, true, Path::new("escape.tex"), TEXT_LIMIT).unwrap(),
            "secret"
        );

        // Symlinked directory pointing outside project.
        let out_dir = root.join("linked_dir");
        std::os::unix::fs::symlink(&outside, &out_dir).unwrap();
        assert!(!may_read(&root, false, &out_dir.join("secret.tex")));
        assert_eq!(
            read_project_text(&root, false, Path::new("linked_dir/secret.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );

        // Dangling symlink -> PermissionDenied (not NotFound).
        let dangling = root.join("dangling.tex");
        std::os::unix::fs::symlink(outside.join("missing.tex"), &dangling).unwrap();
        assert!(!may_read(&root, false, &dangling));
        assert_eq!(
            read_project_text(&root, false, Path::new("dangling.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );

        // Project root reached through a symlink (like macOS /var -> /private/var).
        let via = parent.path().join("via");
        std::os::unix::fs::symlink(&root, &via).unwrap();
        assert!(may_read(&via, false, &via.join("real.tex")));
        assert!(may_read(&via, false, &via.join("inner.tex")));
        assert!(!may_read(&via, false, &via.join("escape.tex")));
        assert_eq!(
            read_project_text(&via, false, Path::new("real.tex"), TEXT_LIMIT).unwrap(),
            "inside"
        );
        assert_eq!(
            read_project_text(&via, false, Path::new("escape.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );

        // FIFO inside project -> rejected immediately without blocking even when trusted!
        let fifo = root.join("pipe.tex");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            read_project_text(&root, false, Path::new("pipe.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            read_project_text(&root, true, Path::new("pipe.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );

        // Symlink to /dev/zero -> blocked when untrusted, InvalidInput when trusted.
        let zero = root.join("zero.tex");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        assert_eq!(
            read_project_text(&root, false, Path::new("zero.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            read_project_text(&root, true, Path::new("zero.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );

        // Nonexistent project root -> NotFound (not misleading PermissionDenied); dangling root
        // symlink -> PermissionDenied.
        let missing_root = parent.path().join("no-such-project");
        assert_eq!(
            read_project_text(&missing_root, false, Path::new("main.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        let dangling_root = parent.path().join("dangling-root");
        std::os::unix::fs::symlink(parent.path().join("absent"), &dangling_root).unwrap();
        assert_eq!(
            read_project_text(&dangling_root, false, Path::new("main.tex"), TEXT_LIMIT)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn stage_file_and_copy_atomic_reject_empty_root_and_directory_targets() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src.tex");
        let sub = d.path().join("sub");
        std::fs::write(&src, "hello").unwrap();
        std::fs::create_dir(&sub).unwrap();

        assert_eq!(
            stage_file(Path::new("")).err().unwrap().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            copy_atomic(&src, Path::new("")).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            copy_atomic(&src, Path::new("/")).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            copy_atomic(&src, &sub).unwrap_err().kind(),
            std::io::ErrorKind::IsADirectory
        );
        // No stray temp files left in parent directory `d` or `sub`.
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(&sub).unwrap().count(), 0);
        // Empty path must never pass `may_write`.
        assert!(may_write(d.path(), false, Path::new("")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn write_only_file_in_readonly_dir_commits_via_in_place_fallback() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("writeonly.tex");
        std::fs::write(&f, "old").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o222)).unwrap();
        let staged = stage(&f, b"updated").unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let res = staged.commit();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        res.unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "updated");
    }

    #[test]
    fn read_limited_handles_u64_max_and_formats_sub_mib_limits_cleanly() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("sample.tex");
        std::fs::write(&f, vec![b'a'; 3000]).unwrap();

        // `u64::MAX` must not overflow `limit + 1`.
        assert_eq!(read_limited(&f, u64::MAX).unwrap().len(), 3000);

        // Sub-KiB limit formats as bytes, never "0 MB".
        let err_bytes = read_limited(&f, 512).unwrap_err();
        assert_eq!(err_bytes.kind(), std::io::ErrorKind::InvalidData);
        let msg_bytes = err_bytes.to_string();
        assert!(msg_bytes.contains("512 bytes"), "{msg_bytes}");
        assert!(!msg_bytes.contains("0 MB"), "{msg_bytes}");

        // KiB-range limit formats as KB, never "0 MB".
        let err_kb = read_limited(&f, 2048).unwrap_err();
        assert_eq!(err_kb.kind(), std::io::ErrorKind::InvalidData);
        let msg_kb = err_kb.to_string();
        assert!(msg_kb.contains("2 KB"), "{msg_kb}");
        assert!(!msg_kb.contains("0 MB"), "{msg_kb}");

        // MiB-range and singular limits format cleanly too.
        assert_eq!(format_size_limit(1), "1 byte");
        assert_eq!(format_size_limit(0), "0 bytes");
        assert_eq!(format_size_limit(64 << 20), "64 MB");
    }
}
