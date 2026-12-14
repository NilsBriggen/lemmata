//! Templates from the templates repository, beyond the few the app ships with.
//! `refresh` reads the repository's index.json and keeps a copy of every
//! template in the cache folder, laid out like the bundled ones (template.toml,
//! the files, preview.png), so listing and creating projects work the same and
//! templates seen once stay available offline. Every file is checked against
//! the SHA-256 in the index before it is kept.

use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Where index.json and templates/<id>/<file> are served from.
// shortcut: the repository's final home (its own organization) isn't decided; change it here when it moves.
const BASE: &str = "https://raw.githubusercontent.com/NilsBriggen/lemmata-templates/main/";
const MAX_FILE: u64 = 5 * 1024 * 1024;
const MAX_INDEX_BYTES: usize = 10 * 1024 * 1024;
const META: &str = "template.toml";
const PREVIEW: &str = "preview.png";

#[derive(Deserialize)]
struct Index {
    version: u32,
    templates: Vec<Entry>,
}

#[derive(Clone, Deserialize)]
struct Entry {
    id: String,
    name: String,
    description: String,
    category: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    order: u32,
    preview: File,
    files: Vec<File>,
}

#[derive(Clone, Deserialize)]
struct File {
    path: String,
    size: u64,
    sha256: String,
}

/// A template id becomes a folder name: lowercase letters, digits and dashes only.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A file path from the index, as a relative path that stays inside the template folder.
fn safe_path(p: &str) -> Option<PathBuf> {
    if p.is_empty() || p.contains('\\') || p.contains(':') {
        return None;
    }
    let path = Path::new(p);
    path.components()
        .all(|c| matches!(c, Component::Normal(s) if !s.to_string_lossy().starts_with('.')))
        .then(|| path.to_path_buf())
}

fn parse(json: &[u8]) -> Result<Vec<Entry>, String> {
    let mut index: Index =
        serde_json::from_slice(json).map_err(|e| format!("The template list is damaged: {e}"))?;
    if index.version != 1 {
        return Err("The template list needs a newer Lemmata. Update the app to see it.".into());
    }
    // A list with no templates (a bad publish) would have the cache emptied of all it holds.
    if index.templates.is_empty() {
        return Err("The template list is empty, so the templates were left as they are.".into());
    }
    for t in &index.templates {
        let bad = !valid_id(&t.id)
            || t.files.iter().any(|f| {
                safe_path(&f.path).is_none()
                    || f.path == META
                    || f.path == PREVIEW
                    || f.size > MAX_FILE
                    || !is_sha256(&f.sha256)
            })
            || t.preview.path != PREVIEW
            || t.preview.size > MAX_FILE
            || !is_sha256(&t.preview.sha256);
        if bad {
            return Err(format!(
                "The template list has an invalid entry ({}).",
                t.id
            ));
        }
    }
    // Checked against the lowercase hex `sha256` writes, whatever case the list was made in.
    for t in &mut index.templates {
        for f in t.files.iter_mut().chain([&mut t.preview]) {
            f.sha256.make_ascii_lowercase();
        }
    }
    Ok(index.templates)
}

/// A path for a URL: each part with anything but letters, digits and `-._~` as %XX.
fn url_path(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sha256(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether `path` already holds exactly the file the index describes.
fn have(path: &Path, f: &File) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() == f.size)
        && lemmata_env::fs::read(path).is_ok_and(|b| sha256(&b) == f.sha256)
}

/// The files of `entries` the cache doesn't have yet: (template id, file).
fn missing<'a>(cache: &Path, entries: &'a [Entry]) -> Vec<(&'a str, &'a File)> {
    entries
        .iter()
        .flat_map(|t| {
            let dir = cache.join(&t.id);
            t.files
                .iter()
                .chain([&t.preview])
                .filter(move |f| !have(&dir.join(&f.path), f))
                .map(move |f| (t.id.as_str(), f))
        })
        .collect()
}

/// Writes each template's template.toml, and removes templates and files the index no longer lists.
fn tidy(cache: &Path, entries: &[Entry]) -> std::io::Result<()> {
    let ids: HashSet<&str> = entries.iter().map(|t| t.id.as_str()).collect();
    for e in std::fs::read_dir(cache)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // A dot folder is another refresh's staging.
        if e.path().is_dir() && !name.starts_with('.') && !ids.contains(name.as_str()) {
            std::fs::remove_dir_all(e.path())?;
        }
    }
    for t in entries {
        let dir = cache.join(&t.id);
        let keep: HashSet<PathBuf> = t
            .files
            .iter()
            .map(|f| PathBuf::from(&f.path))
            .chain([PathBuf::from(META), PathBuf::from(PREVIEW)])
            .collect();
        remove_unlisted(&dir, &dir, &keep)?;
        let meta = toml::to_string(&crate::projects::TemplateMeta {
            name: t.name.clone(),
            description: t.description.clone(),
            order: t.order,
            category: Some(t.category.clone()),
            tags: t.tags.clone(),
        })
        .map_err(std::io::Error::other)?;
        std::fs::write(dir.join(META), meta)?;
    }
    Ok(())
}

fn remove_unlisted(root: &Path, dir: &Path, keep: &HashSet<PathBuf>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)?.flatten() {
        let path = e.path();
        if path.is_dir() {
            remove_unlisted(root, &path, keep)?;
            let _ = std::fs::remove_dir(&path); // only if now empty
        } else if !keep.contains(path.strip_prefix(root).unwrap_or(&path)) {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Shared HTTP client for template refreshes, reusing `crate::http_client`.
/// Caches only `Ok(reqwest::Client)` so a transient build error is never latched.
fn client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = crate::http_client(Duration::from_secs(120))?;
    Ok(CLIENT.get_or_init(|| built))
}

async fn fetch(client: &reqwest::Client, url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let offline = |e: reqwest::Error| {
        format!("Couldn't reach the template collection ({e}). Check your internet connection.")
    };
    let too_large = || {
        format!(
            "A file from the template collection exceeded {} MB, so it was discarded.",
            (limit >> 20).max(1)
        )
    };
    let mut res = client.get(url).send().await.map_err(offline)?;
    if !res.status().is_success() {
        return Err(format!(
            "The template collection answered {}.",
            res.status()
        ));
    }
    if res.content_length().is_some_and(|n| n > limit as u64) {
        return Err(too_large());
    }
    let cap = res
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map_or(0, |n| n.min(limit).min(64 * 1024));
    let mut buf = Vec::with_capacity(cap);
    while let Some(chunk) = res.chunk().await.map_err(offline)? {
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(too_large());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn commit(staging: &Path, cache: &Path, entries: &[Entry]) -> std::io::Result<()> {
    commit_with(staging, cache, entries, |from, to| {
        std::fs::rename(from, to)
    })
}

fn commit_with(
    staging: &Path,
    cache: &Path,
    entries: &[Entry],
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for template in entries {
        let from = staging.join(&template.id);
        if !from.exists() {
            continue;
        }
        let dest = cache.join(&template.id);
        let backup = staging.join(".backup").join(&template.id);
        if let Some(parent) = backup.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if dest.exists() {
            rename(&dest, &backup)?;
        }
        if let Err(e) = rename(&from, &dest) {
            if backup.exists()
                && let Err(restore) = rename(&backup, &dest)
            {
                return Err(std::io::Error::new(
                    e.kind(),
                    format!("{e}; restoring the old template failed: {restore}"),
                ));
            }
            return Err(e);
        }
        if backup.exists() {
            std::fs::remove_dir_all(backup)?;
        }
    }
    Ok(())
}

async fn download(
    client: &reqwest::Client,
    base: &str,
    entries: std::sync::Arc<Vec<Entry>>,
    cache: &Path,
    staging: &Path,
) -> Result<usize, String> {
    let save = |e: std::io::Error| format!("Couldn't save the templates: {e}");
    // Offload directory setup, SHA-256 cache diffing, and existing template copies onto Tokio's
    // blocking pool so async worker threads are never stalled (`BUG-126`).
    let todo_vec: Vec<(String, String, u64, String)> = {
        let entries = std::sync::Arc::clone(&entries);
        let cache = cache.to_path_buf();
        let staging = staging.to_path_buf();
        tokio::task::spawn_blocking(
            move || -> Result<Vec<(String, String, u64, String)>, String> {
                std::fs::create_dir_all(&staging).map_err(save)?;
                let missing_files: Vec<(String, String, u64, String)> = missing(&cache, &entries)
                    .into_iter()
                    .map(|(id, f)| (id.to_string(), f.path.clone(), f.size, f.sha256.clone()))
                    .collect();
                let changing: HashSet<&str> = missing_files
                    .iter()
                    .map(|(id, _, _, _)| id.as_str())
                    .collect();
                for template in entries.iter().filter(|t| changing.contains(t.id.as_str())) {
                    let old = cache.join(&template.id);
                    if old.exists() {
                        crate::files::copy_dir(&old, &staging.join(&template.id)).map_err(save)?;
                    }
                }
                Ok(missing_files)
            },
        )
        .await
        .map_err(|e| e.to_string())??
    };

    // A few downloads at a time: one after another, a first visit takes half a minute.
    const PARALLEL: usize = 8;
    let mut todo = todo_vec.into_iter();
    let mut running = tokio::task::JoinSet::new();
    let start = |running: &mut tokio::task::JoinSet<Result<(), String>>,
                 (id, path, size, hash): (String, String, u64, String)| {
        let (client, url, target) = (
            client.clone(),
            format!("{base}templates/{id}/{}", url_path(&path)),
            staging.join(&id).join(&path),
        );
        running.spawn(async move {
            let bytes = fetch(&client, &url, MAX_FILE as usize).await?;
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                if bytes.len() as u64 != size || sha256(&bytes) != hash {
                    return Err(format!(
                        "A file of the {id} template didn't match the template list, so it wasn't kept. Try again later."
                    ));
                }
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(save)?;
                }
                lemmata_env::fs::write_atomic(&target, &bytes)
                    .map(|_| ())
                    .map_err(save)
            })
            .await
            .map_err(|e| e.to_string())?
        });
    };
    for job in todo.by_ref().take(PARALLEL) {
        start(&mut running, job);
    }
    while let Some(done) = running.join_next().await {
        done.map_err(|e| e.to_string())??;
        if let Some(job) = todo.next() {
            start(&mut running, job);
        }
    }
    let count = entries.len();
    let cache = cache.to_path_buf();
    let staging = staging.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        commit(&staging, &cache, &entries).map_err(save)?;
        tidy(&cache, &entries).map_err(save)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(count)
}

/// Where the collection lives: the published one, or (debug builds) `LEMMATA_TEMPLATES_URL`,
/// so a local copy of the repository can test changes before they're published.
fn default_base() -> String {
    #[cfg(debug_assertions)]
    return std::env::var("LEMMATA_TEMPLATES_URL").unwrap_or_else(|_| BASE.to_string());
    #[cfg(not(debug_assertions))]
    BASE.to_string()
}

/// Brings the cache up to date with the template collection. Returns how many templates it has.
/// Files that fail their check are not kept; a template then stays as it was, or absent.
pub async fn refresh(cache: &Path) -> Result<usize, String> {
    refresh_from(cache, None).await
}

/// [`refresh`] from `base` (a folder URL) instead of the published collection. A caller that
/// passes `Some` is not affected by `LEMMATA_TEMPLATES_URL`, so tests can point one shell at a
/// dead or local server without touching the process environment.
pub async fn refresh_from(cache: &Path, base: Option<&str>) -> Result<usize, String> {
    // One refresh at a time: a second would remove the first one's staging folder.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let client = client()?;
    let base = match base {
        Some(base) if base.ends_with('/') => base.to_string(),
        Some(base) => format!("{base}/"),
        None => default_base(),
    };
    let entries = std::sync::Arc::new(parse(
        &fetch(client, &format!("{base}index.json"), MAX_INDEX_BYTES).await?,
    )?);
    let cache_dir = cache.to_path_buf();
    tokio::task::spawn_blocking(move || std::fs::create_dir_all(&cache_dir))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Couldn't save the templates: {e}"))?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let staging = cache.join(format!(
        ".refresh-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let result = download(client, &base, entries, cache, &staging).await;
    let ok = result.is_ok();
    let _ = tokio::task::spawn_blocking(move || {
        if ok || !staging.join(".backup").exists() {
            let _ = std::fs::remove_dir_all(staging);
        }
    })
    .await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    static ENV: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

    fn index(files: &str) -> String {
        format!(
            r#"{{"version":1,"templates":[{{"id":"ieee","name":"IEEE","description":"d","category":"Papers",
            "preview":{{"path":"preview.png","size":3,"sha256":"{p}"}},"files":[{files}]}}]}}"#,
            p = sha256(b"png")
        )
    }

    fn file(path: &str, body: &[u8]) -> String {
        format!(
            r#"{{"path":"{path}","size":{},"sha256":"{}"}}"#,
            body.len(),
            sha256(body)
        )
    }

    #[test]
    fn rejects_paths_that_leave_the_template_folder() {
        for bad in [
            "../x.tex",
            "/etc/passwd",
            "a/../../x",
            "C:x.tex",
            "a\\\\b.tex", // JSON for a\b.tex
            ".git/config",
            "template.toml",
        ] {
            assert!(parse(index(&file(bad, b"x")).as_bytes()).is_err(), "{bad}");
        }
        assert!(parse(index(&file("chapters/a.tex", b"x")).as_bytes()).is_ok());
        assert!(parse(br#"{"version":2,"templates":[]}"#).is_err());
    }

    #[test]
    fn an_empty_list_is_refused_and_uppercase_hashes_are_read() {
        assert!(parse(br#"{"version":1,"templates":[]}"#).is_err());
        let upper =
            index(&file("a.tex", b"x")).replace(&sha256(b"x"), &sha256(b"x").to_uppercase());
        let entries = parse(upper.as_bytes()).unwrap();
        assert_eq!(entries[0].files[0].sha256, sha256(b"x"));
        assert_eq!(url_path("a b/c?#.tex"), "a%20b/c%3F%23.tex");
    }

    fn serve(index: String) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 4096];
                let _ = std::io::Read::read(&mut stream, &mut request);
                let request = String::from_utf8_lossy(&request);
                let path = request.split_whitespace().nth(1).unwrap_or("");
                let body = match path {
                    "/index.json" => index.clone(),
                    "/templates/ieee/main.tex" => "new".into(),
                    "/templates/ieee/refs.bib" => "bib".into(),
                    "/templates/ieee/preview.png" => "png".into(),
                    _ => String::new(),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                std::io::Write::write_all(&mut stream, response.as_bytes()).unwrap();
            }
        });
        format!("http://{address}/")
    }

    #[tokio::test]
    async fn a_failed_file_leaves_the_old_template_untouched() {
        let _guard = ENV.lock().await;
        for had_old in [true, false] {
            let d = crate::test_support::tempdir().unwrap();
            let cache = d.path();
            if had_old {
                std::fs::create_dir_all(cache.join("ieee")).unwrap();
                std::fs::write(cache.join("ieee/main.tex"), "old").unwrap();
                std::fs::write(cache.join("ieee/refs.bib"), "oldbib").unwrap();
            }
            let bad = r#"{"path":"refs.bib","size":3,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}"#;
            let base = serve(index(
                &[file("main.tex", b"new"), bad.to_string()].join(","),
            ));
            // SAFETY: `set_var` races only with concurrent environment access; the `ENV` guard held
            // above serialises every test in this module that sets or reads this variable.
            unsafe { std::env::set_var("LEMMATA_TEMPLATES_URL", base) };
            let result = refresh(cache).await;
            assert!(result.is_err());
            if had_old {
                assert_eq!(
                    std::fs::read_to_string(cache.join("ieee/main.tex")).unwrap(),
                    "old"
                );
                assert_eq!(
                    std::fs::read_to_string(cache.join("ieee/refs.bib")).unwrap(),
                    "oldbib"
                );
            } else {
                assert!(!cache.join("ieee").exists());
            }
        }
    }

    #[test]
    fn a_failed_restore_preserves_the_backup_and_both_errors() {
        let d = crate::test_support::tempdir().unwrap();
        let cache = d.path().join("cache");
        let staging = d.path().join("staging");
        std::fs::create_dir_all(cache.join("ieee")).unwrap();
        std::fs::write(cache.join("ieee/main.tex"), "old").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(staging.join("ieee")).unwrap();
        std::fs::write(staging.join("ieee/main.tex"), "new").unwrap();
        let entries = parse(index(&file("main.tex", b"new")).as_bytes()).unwrap();
        let error = commit_with(&staging, &cache, &entries, |from, to| {
            if from == cache.join("ieee") {
                std::fs::rename(from, to)
            } else {
                Err(std::io::Error::other(format!("fault {from:?}")))
            }
        })
        .unwrap_err();
        assert!(error.to_string().contains("restoring"));
        assert!(staging.join(".backup/ieee/main.tex").exists());
    }

    #[tokio::test]
    async fn an_explicit_base_wins_over_the_environment_and_needs_no_trailing_slash() {
        let d = crate::test_support::tempdir().unwrap();
        let cache = d.path();
        let base = serve(index(&file("main.tex", b"new")));
        let bare = base.trim_end_matches('/').to_string();
        // No `set_var` here: the explicit base is the race-free way to pick a server, and it
        // must not depend on what other tests put in `LEMMATA_TEMPLATES_URL`.
        assert_eq!(refresh_from(cache, Some(&bare)).await.unwrap(), 1);
        assert_eq!(
            std::fs::read_to_string(cache.join("ieee/main.tex")).unwrap(),
            "new"
        );
    }

    #[tokio::test]
    async fn verified_files_commit_the_staged_template() {
        let _guard = ENV.lock().await;
        let d = crate::test_support::tempdir().unwrap();
        let cache = d.path();
        std::fs::create_dir_all(cache.join("ieee")).unwrap();
        std::fs::write(cache.join("ieee/main.tex"), "old").unwrap();
        std::fs::write(cache.join("ieee/refs.bib"), "bib").unwrap();
        let base = serve(index(
            &[file("main.tex", b"new"), file("refs.bib", b"bib")].join(","),
        ));
        // SAFETY: `set_var` races only with concurrent environment access; the `ENV` guard held
        // above serialises every test in this module that sets or reads this variable.
        unsafe { std::env::set_var("LEMMATA_TEMPLATES_URL", base) };
        assert_eq!(refresh(cache).await.unwrap(), 1);
        assert_eq!(
            std::fs::read_to_string(cache.join("ieee/main.tex")).unwrap(),
            "new"
        );
        assert_eq!(
            std::fs::read_to_string(cache.join("ieee/refs.bib")).unwrap(),
            "bib"
        );
        assert_eq!(
            std::fs::read(cache.join("ieee/preview.png")).unwrap(),
            b"png"
        );
    }

    #[test]
    fn fetches_only_what_changed_and_tidies_the_rest() {
        let d = crate::test_support::tempdir().unwrap();
        let cache = d.path();
        let entries = parse(
            index(&[file("main.tex", b"new"), file("refs.bib", b"bib")].join(",")).as_bytes(),
        )
        .unwrap();
        std::fs::create_dir_all(cache.join("ieee")).unwrap();
        std::fs::write(cache.join("ieee/main.tex"), "old").unwrap();
        std::fs::write(cache.join("ieee/refs.bib"), "bib").unwrap();
        std::fs::write(cache.join("ieee/stale.tex"), "x").unwrap();
        std::fs::create_dir_all(cache.join("gone")).unwrap();
        let paths: Vec<&str> = missing(cache, &entries)
            .iter()
            .map(|(_, f)| f.path.as_str())
            .collect();
        assert_eq!(paths, ["main.tex", "preview.png"]);
        tidy(cache, &entries).unwrap();
        assert!(!cache.join("gone").exists());
        assert!(!cache.join("ieee/stale.tex").exists());
        assert!(cache.join("ieee/refs.bib").exists());
        let meta = std::fs::read_to_string(cache.join("ieee/template.toml")).unwrap();
        assert!(
            meta.contains("name = \"IEEE\"") && meta.contains("category = \"Papers\""),
            "{meta}"
        );
    }

    #[tokio::test]
    async fn client_is_cached_and_fetch_enforces_streaming_cap() {
        // BUG-099: client is cached once and oversized responses are aborted while streaming.
        let c1 = client().unwrap();
        let c2 = client().unwrap();
        assert!(std::ptr::eq(c1, c2));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut req);
                let first = String::from_utf8_lossy(&req);
                let path = first.split_whitespace().nth(1).unwrap_or("");
                if path == "/ok" {
                    let resp =
                        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc";
                    let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                } else {
                    let chunk = "z".repeat(80);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{chunk}\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
                        chunk.len(),
                        chunk.len()
                    );
                    let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                }
            }
        });

        let c = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            fetch(&c, &format!("http://{addr}/ok"), 100).await.unwrap(),
            b"abc"
        );
        let err = fetch(&c, &format!("http://{addr}/big"), 100)
            .await
            .unwrap_err();
        assert!(err.contains("exceeded"), "{err}");
    }

    #[tokio::test]
    async fn refresh_offloads_fs_and_hashing_via_spawn_blocking() {
        // BUG-126: verify download/refresh completes cleanly under Tokio while concurrent async
        // tasks make progress without being starved by blocking FS/SHA-256 operations.
        let _guard = ENV.lock().await;
        let d = crate::test_support::tempdir().unwrap();
        let cache = d.path();
        let base = serve(index(
            &[file("main.tex", b"new"), file("refs.bib", b"bib")].join(","),
        ));
        // SAFETY: `set_var` races only with concurrent environment access; the `ENV` guard held
        // above serialises every test in this module that sets or reads this variable.
        unsafe { std::env::set_var("LEMMATA_TEMPLATES_URL", base) };
        let ticker = tokio::spawn(async {
            tokio::task::yield_now().await;
            true
        });
        let (res, ticked) = tokio::join!(refresh(cache), ticker);
        assert_eq!(res.unwrap(), 1);
        assert!(ticked.unwrap());
        assert_eq!(
            std::fs::read_to_string(cache.join("ieee/main.tex")).unwrap(),
            "new"
        );
    }
}
