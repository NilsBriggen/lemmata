use super::*;

/// Logs bigger than this are read as their first and last half: a runaway document can write
/// gigabytes, and errors sit near the start or the end.
pub const LOG_CAP: u64 = 32 << 20;

/// Opens `path` and validates on the opened descriptor that it is a regular file (preventing
/// pre-open `stat` TOCTOU races and rejecting FIFOs/devices without blocking on Unix).
pub fn open_regular_file(path: &Path) -> Option<(std::fs::File, std::fs::Metadata)> {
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
pub fn read_tail(path: &Path, n: u64) -> Vec<u8> {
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
pub fn fls_inputs_since(project: &Project, since: Option<SystemTime>) -> Option<HashSet<String>> {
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
pub fn fls_inputs(project: &Project) -> Option<HashSet<String>> {
    fls_inputs_since(project, None)
}

/// The diagnostics in the main log. A run from the precompiled preamble didn't read the preamble,
/// so what it said then comes from the log of the run that made the format.
pub fn read_log(project: &Project) -> Vec<Diagnostic> {
    read_log_with(project, None, None)
}

pub fn read_log_with(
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

/// The last `max` bytes of `text`, cut at a character boundary.
pub fn tail_of(text: &str, max: usize) -> String {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}
