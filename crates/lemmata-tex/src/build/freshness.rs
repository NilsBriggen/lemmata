use super::*;

/// A small text file in the build folder (a stamp), read only if it is a regular file within the
/// project text limit: the build folder's contents come from the project.
pub fn read_stamp(path: &Path) -> Option<String> {
    lemmata_env::fs::read_to_string(path).ok()
}

/// File times can trail the clock: FAT/exFAT and network shares round them, and
/// Linux stamps them from a coarse clock a few milliseconds behind.
pub const MTIME_SLACK: Duration = Duration::from_secs(2);

/// Whether `path` was written by a build that began at `started_at`.
pub fn written_since(path: &Path, started_at: SystemTime) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t + MTIME_SLACK >= started_at)
}

/// Length and time of a file, to tell whether a build actually replaced it: with
/// [`MTIME_SLACK`], `written_since` alone accepts a PDF from before the build.
pub fn file_signature(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.len(), meta.modified().ok()?))
}

pub const MAX_PASSES: usize = 5;

/// Written into the build folder after a successful build, holding the main
/// file. Its presence means the folder is in a state the direct build can continue from.
pub const OK_STAMP: &str = ".lemmata-ok";

/// Transient marker written while a build is in progress (`BD-3`), replacing premature deletion
/// of [`OK_STAMP`] before spawn.
pub const RUNNING_STAMP: &str = ".lemmata-running";

/// Written instead of [`OK_STAMP`] when a build failed but still wrote a valid PDF, so the
/// builds that follow while the error is being fixed can stay direct.
pub const PARTIAL_STAMP: &str = ".lemmata-partial";

/// Beside `OK_STAMP`: a hash of every project file's path and bytes when the last good build
/// began. Content, not times: an autosave just before a build is in it, an edit during it isn't,
/// and a deleted file or one synced in with an old time still shows.
pub const FILES_STAMP: &str = ".lemmata-files";

#[cfg(test)]
pub fn files_hash(project: &Project) -> String {
    files_hash_with_tree(
        project,
        &lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted),
    )
}

pub fn is_binary_asset(path: &str) -> bool {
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
pub struct StableHasher(ring::digest::Context);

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
pub struct FileVersion {
    pub(crate) len: u64,
    pub(crate) mtime: Option<SystemTime>,
    #[cfg(unix)]
    pub(crate) ctime: (i64, i64),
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
    pub(crate) fn settled(&self) -> bool {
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
pub const DIGEST_SETTLE: Duration = Duration::from_secs(2);

/// Whether a file version is enough to trust content by: on Unix ctime makes a same-size,
/// same-mtime edit visible; elsewhere a cache could hide one, so nothing is remembered.
pub const CACHE_FILE_VERSIONS: bool = cfg!(unix);

/// Content digests of the files [`files_hash_with_tree`] hashes, by path and version: every
/// build hashes every project file, and one after no edit would otherwise read them all again.
pub type DigestCache = std::sync::Mutex<HashMap<PathBuf, (FileVersion, [u8; 32])>>;
pub static FILE_DIGESTS: std::sync::LazyLock<DigestCache> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// How many files are remembered before the cache is emptied (a project has far fewer).
pub const FILE_DIGESTS_MAX: usize = 8192;

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

/// The SHA-256 of `path`'s content, reused from the cache when its version is unchanged.
pub fn file_digest(path: &Path, buf: &mut Vec<u8>) -> Option<[u8; 32]> {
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

pub fn files_hash_with_tree(project: &Project, entries: &[lemmata_project::Entry]) -> String {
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

pub fn main_stem(project: &Project) -> String {
    project
        .main
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "main".into())
}

/// Extracts all 4th braced arguments (`<out>` extensions) from `\@newglossary{name}{log}{in}{out}`
/// entries on `line`.
pub fn newglossary_outs(line: &str) -> Vec<&str> {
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
pub fn is_real_command_at(s: &str, pos: usize) -> bool {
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
pub fn needs_latexmk_for_indices(project: &Project) -> bool {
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
pub fn warm_ok_with_tree(project: &Project, tree: &[lemmata_project::Entry]) -> bool {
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

pub fn up_to_date_hashed(
    project: &Project,
    entries: &[lemmata_project::Entry],
    files: &str,
) -> bool {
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
pub fn others_changed(project: &Project, entries: &[lemmata_project::Entry], stamp: &Path) -> bool {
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
pub fn changed_since(project: &Project, stamp: &Path) -> bool {
    changed_since_with_tree(
        project,
        stamp,
        &lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted),
    )
}

pub fn changed_since_with_tree(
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
pub fn mark_ok(project: &Project, started_at: SystemTime, files: &str) {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    mark_ok_with_tree(project, started_at, files, &tree, false);
}

pub fn mark_ok_with_tree(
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

/// The contents, figure and table lists, which a pass writes for the next one to print.
pub fn toc_state(project: &Project) -> Vec<Vec<u8>> {
    ["toc", "lof", "lot"]
        .iter()
        .map(|e| read_capped(&out_file(project, e), LOG_CAP))
        .collect()
}

pub fn file_hash_prefixed(prefix: &str, paths: &[PathBuf], extra: &str) -> Option<String> {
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

pub fn glossary_fingerprint(project: &Project) -> Option<String> {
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
pub struct IndexAttempted {
    pub(crate) idx: Option<String>,
    pub(crate) nlo: Option<String>,
    pub(crate) glo: Option<String>,
}

/// Stamps index/glossary fingerprints after a successful `latexmk` build, only when the tool's
/// output was actually written during this build (preventing false stamps for skipped/untrusted
/// or un-run tools).
pub fn stamp_index_fingerprints_since(project: &Project, started_at: SystemTime) {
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
