//! Opening a project or file handed to us by the OS: file association, "Open
//! with", a command-line argument, a second launch while running, or (macOS)
//! an Apple Event; and `lemmata://` links from a web page or another program.
//! All of them end up as a [`Request`] that the frontend picks up with
//! `take_open_request` (first load) or the `open-request` event.

use crate::{Event, Shell};
use serde::Serialize;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

const LEMMATA_TOML: &str = "lemmata.toml";
const FILE_EXTENSIONS: [&str; 4] = ["tex", "bib", "sty", "cls"];
/// Magic comments only count near the top of the file.
const MAGIC_LINES: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenTarget {
    pub project_root: PathBuf,
    /// Path of the file to open, relative to `project_root` with `/` separators.
    pub file: Option<String>,
}

/// What the app is asked to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Request {
    Open(OpenTarget),
    /// `lemmata://clone?url=…`: the Clone dialog, filled in. Nothing is cloned until the user says so.
    Clone {
        url: String,
    },
    /// `lemmata://new?template=…`: the New project gallery with that template chosen.
    NewProject {
        template: String,
    },
}

const SCHEME: &str = "lemmata";

/// A `lemmata://open|clone|new?…` link. Links come from web pages, so every value is checked.
fn from_link(link: &str) -> Option<Request> {
    let url = url::Url::parse(link).ok()?;
    if url.scheme() != SCHEME {
        return None;
    }
    let param = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    match url.host_str()? {
        "open" => {
            let path = PathBuf::from(param("path")?);
            // A web page's link must not make the computer contact a server (`\\server\share`
            // on Windows sends the user's credentials to it). The trust question comes before
            // anything of a local folder is built or run.
            let network = {
                let s = path.to_string_lossy();
                s.starts_with("\\\\") || s.starts_with("//")
            };
            if !path.is_absolute() || network {
                return None;
            }
            target_from_path(&normalize(&path)).map(Request::Open)
        }
        "clone" => {
            let repo = param("url")?;
            let ok = repo.len() <= 500
                && url::Url::parse(&repo)
                    .is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some());
            ok.then_some(Request::Clone { url: repo })
        }
        "new" => {
            let template = param("template")?;
            let ok = !template.is_empty()
                && template.len() <= 64
                && template
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            ok.then_some(Request::NewProject { template })
        }
        _ => None,
    }
}

/// Lexically resolves `.` and `..` (no symlink or existence handling, so no
/// Windows `\\?\` paths that the rest of the app never sees).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// The value of a `% !TeX root = …` line.
fn tex_root_value(line: &str) -> Option<&str> {
    let rest = line
        .trim_start()
        .strip_prefix('%')?
        .trim_start()
        .strip_prefix('!')?;
    let rest = rest.trim_start();
    // ASCII-only prefix, so slicing at its length is safe.
    let rest = rest
        .get(..8)
        .filter(|p| p.eq_ignore_ascii_case("tex root"))
        .map(|_| &rest[8..])?;
    let value = rest.trim_start().strip_prefix('=')?.trim();
    (!value.is_empty()).then_some(value)
}

/// The main file named by a `% !TeX root = ../main.tex` comment, if it exists.
fn magic_root(file: &Path) -> Option<PathBuf> {
    use std::io::{BufRead, Read};
    // Only the top of the file: a big .bib or .sty needn't be read through.
    let head = std::fs::File::open(file).ok()?.take(16 << 10);
    let mut reader = std::io::BufReader::new(head);
    let mut buf = Vec::new();
    // Bytes, not `lines()`: a Windows-1252 comment before the directive must not stop the scan.
    for _ in 0..MAGIC_LINES {
        buf.clear();
        if reader.read_until(b'\n', &mut buf).ok()? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        if let Some(value) = tex_root_value(line.trim_end_matches(['\r', '\n'])) {
            return Some(normalize(&file.parent()?.join(value)));
        }
    }
    None
}

/// Whether `dir` is too broad (filesystem root or the user's home folder / an ancestor of it)
/// to be adopted as a LaTeX project root merely because of a stray `lemmata.toml`.
fn is_too_broad_root(dir: &Path) -> bool {
    if dir.parent().is_none() {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        let home = normalize(&home);
        if dir == home || home.starts_with(dir) {
            return true;
        }
    }
    false
}

/// Project root for a file: the nearest folder above it with a `lemmata.toml` (ignoring a stray
/// file in the home folder or filesystem root, and preferring an explicit `% !TeX root` when
/// nearer); else the folder of the main file a `% !TeX root` comment points to, if that main
/// lies in a parent folder; else the file's own folder.
fn project_root_of(file: &Path) -> PathBuf {
    let dir = file.parent().unwrap_or(file);
    let magic_dir = magic_root(file)
        .filter(|m| m.is_file())
        .and_then(|m| m.parent().map(Path::to_path_buf))
        .filter(|d| dir.starts_with(d));
    let toml_dir = dir
        .ancestors()
        .take_while(|d| !is_too_broad_root(d))
        .find(|d| d.join(LEMMATA_TOML).is_file())
        .map(Path::to_path_buf);
    match (toml_dir, magic_dir) {
        (Some(t), Some(m)) => {
            // Pick whichever is deeper (more specific to this file).
            if m.components().count() > t.components().count() {
                m
            } else {
                t
            }
        }
        (Some(t), None) => t,
        (None, Some(m)) => m,
        (None, None) => dir.to_path_buf(),
    }
}

fn target_from_path(path: &Path) -> Option<OpenTarget> {
    if path.is_dir() {
        // A web link (or a stray argument) must not adopt `/` or the home folder as a project.
        if is_too_broad_root(path) {
            return None;
        }
        return Some(OpenTarget {
            project_root: path.to_path_buf(),
            file: None,
        });
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !path.is_file() || !FILE_EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    let project_root = project_root_of(path);
    let rel = path.strip_prefix(&project_root).ok()?;
    let mut parts = Vec::new();
    for c in rel.components() {
        // Exact only: a lossy component could open a different file (F10).
        parts.push(c.as_os_str().to_str()?);
    }
    Some(OpenTarget {
        project_root,
        file: Some(parts.join("/")),
    })
}

/// The first of `args` that is a `lemmata://` link or names a project folder or a
/// .tex/.bib/.sty/.cls file. `args` excludes the program name; relative paths are
/// taken from `cwd`. Flags (`--`, `-psn_0_123`, ...) and anything that isn't there are skipped.
pub(crate) fn request_from_args(args: &[std::ffi::OsString], cwd: &Path) -> Option<Request> {
    args.iter()
        .filter(|a| !a.is_empty() && a.as_encoded_bytes().first() != Some(&b'-'))
        .find_map(|a| {
            if let Some(text) = a.to_str()
                && text.starts_with(&format!("{SCHEME}:"))
            {
                return from_link(text);
            }
            target_from_path(&normalize(&cwd.join(a))).map(Request::Open)
        })
}

/// What the frontend has not picked up yet.
#[derive(Default)]
pub(crate) struct OpenRequest {
    pending: Mutex<Option<Request>>,
    /// Set by the first `take_open_request`: from then on the page listens, so requests are emitted.
    page_ready: Mutex<bool>,
}

impl OpenRequest {
    /// Remembers the target from this launch's command line.
    pub(crate) fn from_command_line() -> Self {
        // Kept as OS strings: a non-UTF-8 project path can still be opened exactly (F10).
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let cwd = std::env::current_dir().unwrap_or_default();
        OpenRequest {
            pending: Mutex::new(request_from_args(&args, &cwd)),
            ..Default::default()
        }
    }
}

impl Shell {
    /// Hands a target to the running app: sent as `Event::OpenRequest` when the page listens, stored
    /// otherwise. Focusing the window is the app's job.
    fn deliver(&self, target: Request) {
        let state = &self.open_request;
        // Both under the pending lock, as in `take_open_request`: the target is either emitted or
        // stored before the page takes it, never stored after.
        let mut pending = state.pending.lock().unwrap_or_else(|e| e.into_inner());
        if *state.page_ready.lock().unwrap_or_else(|e| e.into_inner()) {
            drop(pending);
            self.emit(Event::OpenRequest(target));
        } else {
            *pending = Some(target);
        }
    }

    /// Call from the single-instance callback (`args` still has the program name first).
    pub fn on_second_launch(&self, args: &[String], cwd: &str) {
        let args: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
        self.on_second_launch_os(&args, Path::new(cwd));
    }

    /// [`Shell::on_second_launch`] for exact arguments and working directory.
    pub fn on_second_launch_os(&self, args: &[std::ffi::OsString], cwd: &Path) {
        if let Some(t) = request_from_args(args.get(1..).unwrap_or_default(), cwd) {
            self.deliver(t);
        }
    }

    /// Call when the OS hands over files or links as URLs (macOS Apple Events).
    pub fn on_opened(&self, urls: &[url::Url]) {
        // file:// URLs for opened files, lemmata:// for links. The file path is kept as a
        // Path, never round-tripped through a lossy String (F10).
        for u in urls {
            let target = if u.scheme() == "file" {
                match u.to_file_path() {
                    Ok(p) => target_from_path(&normalize(&p)).map(Request::Open),
                    Err(_) => None,
                }
            } else {
                from_link(u.as_str())
            };
            if let Some(t) = target {
                self.deliver(t);
                return;
            }
        }
    }

    /// The page calls this once, after registering its `open-request` listener.
    pub fn take_open_request(&self) -> Option<Request> {
        let state = &self.open_request;
        let mut pending = state.pending.lock().unwrap_or_else(|e| e.into_inner());
        *state.page_ready.lock().unwrap_or_else(|e| e.into_inner()) = true;
        pending.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn international_host_names_still_resolve() {
        // idna_adapter is pinned to 1.1 (apps/lemmata/Cargo.toml) to leave ICU4X out.
        let u = url::Url::parse("https://münchen.de/x").unwrap();
        assert_eq!(u.host_str(), Some("xn--mnchen-3ya.de"));
    }
    use std::fs;

    fn args(a: &[&str]) -> Vec<std::ffi::OsString> {
        a.iter().map(std::ffi::OsString::from).collect()
    }

    fn at(root: &Path, file: Option<&str>) -> Option<Request> {
        Some(Request::Open(OpenTarget {
            project_root: root.to_path_buf(),
            file: file.map(String::from),
        }))
    }

    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_utf8_path_is_not_opened_through_a_lossy_name() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = crate::test_support::tempdir().unwrap();
        let f = d.path().join(OsStr::from_bytes(b"bad\xff.tex"));
        fs::write(&f, "x").unwrap();
        assert_eq!(target_from_path(&f), None);
        // And the mangled name names nothing: no other file is opened for it.
        assert_eq!(target_from_path(&d.path().join("bad\u{FFFD}.tex")), None);
    }

    #[test]
    fn folder_is_a_project() {
        let d = crate::test_support::tempdir().unwrap();
        let p = d.path();
        assert_eq!(
            request_from_args(&args(&["--", "-psn_0_42", "proj"]), p),
            None
        );
        fs::create_dir(p.join("proj")).unwrap();
        assert_eq!(
            request_from_args(&args(&["--", "-psn_0_42", "proj"]), p),
            at(&p.join("proj"), None)
        );
        assert_eq!(
            request_from_args(&args(&["./proj/../proj/."]), p),
            at(&p.join("proj"), None)
        );
    }

    #[test]
    fn file_without_config_opens_its_folder() {
        let d = crate::test_support::tempdir().unwrap();
        let p = d.path();
        fs::create_dir(p.join("a")).unwrap();
        fs::write(p.join("a/main.TEX"), "\\documentclass{article}").unwrap();
        fs::write(p.join("a/notes.txt"), "x").unwrap();
        assert_eq!(
            request_from_args(&args(&["a/main.TEX"]), p),
            at(&p.join("a"), Some("main.TEX"))
        );
        assert_eq!(request_from_args(&args(&["a/notes.txt"]), p), None);
        // The first usable argument wins.
        assert_eq!(
            request_from_args(&args(&["a/notes.txt", "a/main.TEX"]), p),
            at(&p.join("a"), Some("main.TEX"))
        );
    }

    #[test]
    fn lemmata_toml_above_decides_the_root() {
        let d = crate::test_support::tempdir().unwrap();
        let p = d.path();
        fs::create_dir_all(p.join("thesis/chapters")).unwrap();
        fs::write(p.join("thesis/lemmata.toml"), "").unwrap();
        fs::write(p.join("thesis/chapters/one.tex"), "x").unwrap();
        let f: std::ffi::OsString = p
            .join("thesis/chapters/one.tex")
            .to_string_lossy()
            .into_owned()
            .into();
        assert_eq!(
            request_from_args(&[f], Path::new("/nonexistent")),
            at(&p.join("thesis"), Some("chapters/one.tex"))
        );
    }

    #[test]
    fn tex_root_comment_points_to_a_parent_main() {
        let d = crate::test_support::tempdir().unwrap();
        let p = d.path();
        fs::create_dir_all(p.join("book/ch")).unwrap();
        fs::write(p.join("book/main.tex"), "\\documentclass{book}").unwrap();
        fs::write(p.join("book/ch/a.tex"), "% !TEX root = ../main.tex\ntext").unwrap();
        fs::write(p.join("book/ch/b.tex"), "% !TeX root = ../missing.tex\n").unwrap();
        fs::create_dir_all(p.join("other")).unwrap();
        fs::write(p.join("book/ch/c.tex"), "%!TeX root=../../other/x.tex\n").unwrap();
        fs::write(p.join("other/x.tex"), "").unwrap();
        assert_eq!(
            request_from_args(&args(&["book/ch/a.tex"]), p),
            at(&p.join("book"), Some("ch/a.tex"))
        );
        // Missing main, or one that is not in a parent folder: the file's own folder.
        assert_eq!(
            request_from_args(&args(&["book/ch/b.tex"]), p),
            at(&p.join("book/ch"), Some("b.tex"))
        );
        assert_eq!(
            request_from_args(&args(&["book/ch/c.tex"]), p),
            at(&p.join("book/ch"), Some("c.tex"))
        );
    }

    /// A Windows-1252 comment before the root directive must not stop the scan (`F22`).
    #[test]
    fn tex_root_comment_survives_a_non_utf8_line() {
        let d = crate::test_support::tempdir().unwrap();
        let p = d.path();
        fs::create_dir_all(p.join("book/ch")).unwrap();
        fs::write(p.join("book/main.tex"), "\\documentclass{book}").unwrap();
        fs::write(
            p.join("book/ch/a.tex"),
            b"% Gr\xfc\xdfe\n% !TeX root = ../main.tex\ntext",
        )
        .unwrap();
        assert_eq!(
            request_from_args(&args(&["book/ch/a.tex"]), p),
            at(&p.join("book"), Some("ch/a.tex"))
        );
    }

    /// A link must not adopt the home folder or a filesystem root as a project (`F21`).
    #[test]
    fn a_directory_target_that_is_too_broad_is_refused() {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        if let Some(home) = home.filter(|h| h.is_dir()) {
            assert_eq!(target_from_path(&home), None);
        }
        assert_eq!(
            target_from_path(Path::new(std::path::MAIN_SEPARATOR_STR)),
            None
        );
    }

    #[test]
    fn links_open_clone_and_start_projects_and_refuse_anything_else() {
        let d = crate::test_support::tempdir().unwrap();
        let p = d.path();
        fs::create_dir(p.join("proj")).unwrap();
        let open = format!("lemmata://open?path={}", p.join("proj").display());
        assert_eq!(
            request_from_args(&args(&[&open]), p),
            at(&p.join("proj"), None)
        );
        assert_eq!(
            request_from_args(
                &args(&["lemmata://clone?url=https%3A%2F%2Fgithub.com%2Fa%2Fb.git"]),
                p
            ),
            Some(Request::Clone {
                url: "https://github.com/a/b.git".into()
            })
        );
        assert_eq!(
            request_from_args(&args(&["lemmata://new?template=ieee"]), p),
            Some(Request::NewProject {
                template: "ieee".into()
            })
        );
        for bad in [
            "lemmata://open?path=proj",
            "lemmata://open?path=%5C%5Cattacker%5Cshare%5Cproj",
            "lemmata://open?path=//attacker/share/proj",
            "lemmata://clone?url=file:///etc",
            "lemmata://clone?url=ext::sh%20-c%20x",
            "lemmata://new?template=../x",
            "lemmata://run?cmd=x",
            "other://new?template=ieee",
        ] {
            assert_eq!(request_from_args(&args(&[bad]), p), None, "{bad}");
        }
    }
}
