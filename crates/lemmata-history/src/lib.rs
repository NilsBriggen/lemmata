//! Snapshots of a project, stored as commits on the private ref
//! `refs/lemmata/snapshots`: in the project's own git repository when it is
//! one, otherwise in a repository of Lemmata's own at `.lemmata/history`
//! (the project folder stays a plain folder).
//!
//! Every git call uses a separate index file, so the user's HEAD, branches,
//! staging area and stash are never touched. Snapshots respect .gitignore.

mod latexdiff;
pub use latexdiff::{
    DiffMode, LATEXDIFF_DIR, MISSING_LATEXDIFF, Tools, find_latexdiff, latexdiff_from_tree,
    latexdiff_pdf, latexdiff_pdf_with_mode,
};

use serde::Serialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const SNAPSHOT_REF: &str = "refs/lemmata/snapshots";
/// Renamed snapshots keep their new label as a git note under this ref.
pub const NOTES_REF: &str = "refs/notes/lemmata";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "Git isn't installed, so history is off. Install git to keep snapshots of your project."
    )]
    NoGit,
    #[error("{0} isn't a git repository yet.")]
    NotARepo(PathBuf),
    #[error("git failed: {0}")]
    Git(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// A TeX tool (latexdiff, latexmk) failed or couldn't run.
    #[error("{0}")]
    Tool(String),
    /// The project brought a history folder Lemmata didn't make on this computer, and isn't trusted.
    #[error(
        "this project came with a history folder of its own (.lemmata/history), which could run programs. Trust the project in its settings to use it."
    )]
    Foreign,
    /// The project sits inside a git repository and isn't trusted yet, so neither its git
    /// repository nor a shadow `.lemmata/history` store should be used (`BUG-093`).
    #[error(
        "this project is inside a git repository, which isn't used until the project is trusted (repositories can carry hooks and filters)."
    )]
    UntrustedRepo(PathBuf),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Snapshot {
    pub id: String,
    /// Seconds since the Unix epoch.
    pub time: i64,
    pub label: String,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Change {
    /// "added", "modified" or "deleted".
    pub status: &'static str,
    pub path: String,
}

/// A file's state in the user's own working tree, as `git status` sees it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FileStatus {
    /// Relative to the project folder, with forward slashes.
    pub path: String,
    /// "M" modified, "A" added, "D" deleted, "R" renamed, "?" untracked,
    /// "U" conflicted.
    pub status: String,
}

/// Turns `git status --porcelain=v1 -z` output into statuses for files
/// inside `prefix` (the project's folder relative to the repository root,
/// "" or ending in "/").
pub fn parse_status(z: &str, prefix: &str) -> Vec<FileStatus> {
    let mut out = Vec::new();
    let mut parts = z.split('\0');
    while let Some(entry) = parts.next() {
        // "XY path": two status letters, a space, then the path.
        if entry.len() <= 3 || !entry.is_char_boundary(3) {
            continue;
        }
        let (xy, path) = (&entry[..2], &entry[3..]);
        let mut chars = xy.chars();
        let (x, y) = (chars.next().unwrap_or(' '), chars.next().unwrap_or(' '));
        // A rename lists the old name as the next entry.
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            parts.next();
        }
        let status = match (x, y) {
            ('?', '?') => "?",
            ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D') => "U",
            ('R', _) | ('C', _) => "R",
            ('A', _) => "A",
            ('D', _) | (_, 'D') => "D",
            _ => "M",
        };
        if let Some(rel) = path.strip_prefix(prefix) {
            out.push(FileStatus {
                path: rel.to_string(),
                status: status.into(),
            });
        }
    }
    out
}

/// Caches only `Some(path)` in `cache` so a missing `git` binary is never latched forever (`BUG-137`).
fn probe_git_with(
    cache: &std::sync::OnceLock<PathBuf>,
    finder: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(git) = cache.get() {
        return Some(git.clone());
    }
    let git = finder()?;
    Some(cache.get_or_init(|| git).clone())
}

/// The git program, if there is a usable one. On macOS, /usr/bin/git is a stub
/// that opens an install dialog when the Command Line Tools are missing, and
/// Lemmata calls git after every save, so it only counts when they are there.
fn find_git() -> Option<PathBuf> {
    static GIT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    probe_git_with(&GIT, || {
        let git = which::which("git").ok()?;
        if cfg!(target_os = "macos") && git == Path::new("/usr/bin/git") {
            let tools = Command::new("xcode-select").arg("-p").output();
            return tools.is_ok_and(|o| o.status.success()).then_some(git);
        }
        Some(git)
    })
}

/// No console window flashes up on Windows, and git runs with the user's
/// environment, not an AppImage's (see lemmata-env).
fn no_window(c: &mut Command) {
    lemmata_env::host(c);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let _ = c;
}

/// How long one git call may take before its whole process tree is stopped.
const GIT_TIMEOUT: Duration = Duration::from_secs(120);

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

/// Whether `root` is inside a git repository, judged by a `.git` entry (a
/// folder, or a file for worktrees) in `root` or a folder above it via `symlink_metadata`
/// without invoking `git`. Lemmata's own store is `.lemmata/history`, below `root`, so it never counts.
fn in_repository(root: &Path) -> bool {
    root.ancestors()
        .any(|dir| dir.join(".git").symlink_metadata().is_ok())
}

/// Which files of the project differ from the last commit. Empty when the
/// folder isn't in a git repository (or git isn't installed). Never changes
/// anything in the repository.
/// `text` (a git config file) with only the `[core]` and `[extensions]` keys `git init` writes.
fn safe_config_text(text: &str) -> String {
    const KEYS: [&str; 8] = [
        "repositoryformatversion",
        "filemode",
        "bare",
        "logallrefupdates",
        "ignorecase",
        "precomposeunicode",
        "symlinks",
        "objectformat",
    ];
    let mut out = String::new();
    let mut keep = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            let name = t.trim_matches(['[', ']']).trim().to_ascii_lowercase();
            keep = name == "core" || name == "extensions";
            if keep {
                out.push_str(&format!("[{name}]\n"));
            }
        } else if keep && !t.starts_with(['#', ';']) && t.contains('=') {
            let key = t
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if KEYS.contains(&key.as_str()) {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

#[derive(Clone, PartialEq, Eq)]
struct ConfigStamp {
    config: Option<(u64, std::time::SystemTime)>,
    worktree: Option<(u64, std::time::SystemTime)>,
    common: Option<(u64, std::time::SystemTime)>,
}

#[derive(Clone)]
struct RepoSettings {
    guard: Vec<String>,
    prefix: String,
    git_dir: PathBuf,
    stamp: ConfigStamp,
}

const MAX_SETTINGS_CACHE: usize = 64;

fn stamp_config_file(path: &Path) -> Option<Option<(u64, std::time::SystemTime)>> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
        Ok(m) => {
            let bytes = lemmata_env::fs::read_limited(path, 1 << 20).ok()?;
            if String::from_utf8_lossy(&bytes)
                .to_ascii_lowercase()
                .contains("[include")
            {
                return None;
            }
            Some(Some((m.len(), m.modified().ok()?)))
        }
    }
}

fn common_config_path(git_dir: &Path) -> Option<PathBuf> {
    let commondir = git_dir.join("commondir");
    if !commondir.is_file() {
        return None;
    }
    let text = lemmata_env::fs::read_to_string(&commondir).ok()?;
    let rel = text.trim();
    if rel.is_empty() {
        return None;
    }
    Some(git_dir.join(rel).join("config"))
}

fn config_stamp(git_dir: &Path) -> Option<ConfigStamp> {
    let config = stamp_config_file(&git_dir.join("config"))?;
    let worktree = stamp_config_file(&git_dir.join("config.worktree"))?;
    let common = match common_config_path(git_dir) {
        Some(p) => stamp_config_file(&p)?,
        None => None,
    };
    if config.is_none() && common.is_none() {
        return None;
    }
    Some(ConfigStamp {
        config,
        worktree,
        common,
    })
}

pub(crate) fn valid_rev(id: &str) -> Result<&str> {
    if (4..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(id)
    } else {
        Err(Error::Git(format!("{id} is not a valid snapshot id")))
    }
}

pub fn working_status(root: &Path) -> Vec<FileStatus> {
    // Checked without spawning git, since this runs after every save.
    if !in_repository(root) {
        return Vec::new();
    }
    let Some(git) = find_git() else {
        return Vec::new();
    };
    static SETTINGS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, RepoSettings>>,
    > = std::sync::OnceLock::new();
    let cache = SETTINGS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let cached = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(root)
        .cloned()
        .filter(|hit| {
            hit.git_dir.exists() && config_stamp(&hit.git_dir).as_ref() == Some(&hit.stamp)
        });
    let (guard, prefix) = match cached {
        Some(settings) => (settings.guard, settings.prefix),
        None => {
            let Some(guard) = lemmata_env::git_guard(&git, root) else {
                cache.lock().unwrap_or_else(|e| e.into_inner()).remove(root);
                return Vec::new();
            };
            let run = |args: &[&str]| {
                let mut c = Command::new(&git);
                c.arg("-C")
                    .arg(root)
                    .env("GIT_OPTIONAL_LOCKS", "0")
                    .args(&guard)
                    .args(args);
                no_window(&mut c);
                output_with_timeout(&mut c, GIT_TIMEOUT)
                    .ok()
                    .flatten()
                    .filter(|o| o.status.success())
            };
            let Some(rev) = run(&["rev-parse", "--show-prefix", "--absolute-git-dir"]) else {
                cache.lock().unwrap_or_else(|e| e.into_inner()).remove(root);
                return Vec::new();
            };
            let stdout = String::from_utf8_lossy(&rev.stdout);
            let mut lines = stdout.lines();
            let prefix = lines.next().unwrap_or_default().trim().to_string();
            let git_dir = PathBuf::from(lines.next().unwrap_or_default().trim());
            let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
            if !git_dir.as_os_str().is_empty()
                && let Some(stamp) = config_stamp(&git_dir)
            {
                if map.len() >= MAX_SETTINGS_CACHE && !map.contains_key(root) {
                    map.clear();
                }
                map.insert(
                    root.to_path_buf(),
                    RepoSettings {
                        guard: guard.clone(),
                        prefix: prefix.clone(),
                        git_dir,
                        stamp,
                    },
                );
            } else {
                map.remove(root);
            }
            (guard, prefix)
        }
    };
    let run = |args: &[&str]| {
        let mut c = Command::new(&git);
        c.arg("-C")
            .arg(root)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(&guard)
            .args(args);
        no_window(&mut c);
        output_with_timeout(&mut c, GIT_TIMEOUT)
            .ok()
            .flatten()
            .filter(|o| o.status.success())
    };
    let Some(out) = run(&[
        "status",
        "--porcelain=v1",
        "-z",
        "-uall",
        "--ignore-submodules",
    ]) else {
        return Vec::new();
    };
    parse_status(&String::from_utf8_lossy(&out.stdout), &prefix)
}

/// Lemmata's own snapshot store for projects that aren't git repositories.
pub const STORE: &str = ".lemmata/history";

pub struct History {
    git: PathBuf,
    root: PathBuf,
    git_dir: PathBuf,
    /// See `lemmata_env::git_guard`: snapshots happen unasked.
    guard: Vec<String>,
    /// The store is `STORE`, not the user's repository: git is told where both live.
    separate: bool,
}

/// The ids of the snapshot stores Lemmata made on this computer, one per line; see `set_registry`.
static REGISTRY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
/// Made in this run, for when no registry file is set (tests, the command line).
static MADE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
const ID_FILE: &str = "lemmata-store-id";

/// Where the list of this computer's own stores is kept (in the app's data folder). A store a
/// project brings along isn't on it, so it isn't used until the project is trusted.
pub fn set_registry(path: PathBuf) {
    let _ = REGISTRY.set(path);
}

fn registered() -> Vec<String> {
    let guard = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let mut ids = guard.clone();
    if let Some(text) = REGISTRY
        .get()
        .and_then(|p| lemmata_env::fs::read_to_string(p).ok())
    {
        ids.extend(text.lines().map(str::to_string));
    }
    ids
}

fn register_with(registry: Option<&Path>, id: &str) {
    // Hold `MADE` across the entire in-memory + on-disk read-modify-write so concurrent
    // `History::init` / `History::open` calls never lose updates to the registry file (`BUG-134`).
    let mut guard = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.iter().any(|existing| existing == id) {
        guard.push(id.to_string());
    }
    if let Some(p) = registry {
        let mut text = lemmata_env::fs::read_to_string(p).unwrap_or_default();
        if !text.lines().any(|l| l == id) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(id);
            text.push('\n');
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = lemmata_env::fs::write_atomic(p, text.as_bytes());
        }
    }
}

fn register(id: &str) {
    register_with(REGISTRY.get().map(PathBuf::as_path), id);
}

/// A store's id, written when Lemmata makes it.
fn store_id(store: &Path) -> Option<String> {
    let id = lemmata_env::fs::read_to_string(store.join(ID_FILE)).ok()?;
    let id = id.trim();
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_string())
}

/// 128 random bits as hex, from the standard library's randomly seeded hasher.
fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let half = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        h.write_u32(std::process::id());
        h.finish()
    };
    format!("{:016x}{:016x}", half(), half())
}

/// A store that came with a project can be set up to read config, hooks or objects from
/// elsewhere, or link its files out of the project. Such a store is never used.
fn store_is_plain(root: &Path, store: &Path) -> bool {
    let link = |p: &Path| {
        p.symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
    };
    let redirects = [
        "commondir",
        "gitdir",
        "config.worktree",
        "objects/info/alternates",
    ]
    .iter()
    .any(|f| store.join(f).symlink_metadata().is_ok());
    let links = [
        root.join(".lemmata"),
        store.to_path_buf(),
        store.join("HEAD"),
        store.join("hooks"),
        store.join("config"),
        store.join("info"),
        store.join("info/exclude"),
        store.join(ID_FILE),
    ]
    .iter()
    .any(|p| link(p));
    !redirects && !links
}

impl History {
    /// Opens history for a project folder: Lemmata's own store if it has one, else the git
    /// repository the folder is (inside of). `trusted`: the user trusts the project. Without it
    /// only a store Lemmata made on this computer is used, never one the project brought and
    /// never the project's own repository, as either could run programs (hooks, filters).
    pub fn open(root: &Path, trusted: bool) -> Result<History> {
        let git = find_git().ok_or(Error::NoGit)?;
        let store = root.join(STORE);
        if store.join("HEAD").is_file() {
            if !store_is_plain(root, &store) {
                return Err(Error::Foreign);
            }
            match store_id(&store) {
                Some(id) if registered().contains(&id) => {}
                // A store from before ids, or from elsewhere: once trusted, it is ours.
                _ if trusted => {
                    let id = store_id(&store).unwrap_or_else(new_id);
                    std::fs::write(store.join(ID_FILE), &id)?;
                    register(&id);
                }
                _ => return Err(Error::Foreign),
            }
            let guard = lemmata_env::git_guard(&git, root).ok_or_else(|| {
                Error::Git("the repository's config names a filter that can't be turned off".into())
            })?;
            let h = History {
                git,
                root: root.to_path_buf(),
                git_dir: store,
                guard,
                separate: true,
            };
            h.exclude_build_folder()?;
            h.safe_config()?;
            return Ok(h);
        }
        if !trusted {
            if in_repository(root) {
                return Err(Error::UntrustedRepo(root.to_path_buf()));
            }
            return Err(Error::NotARepo(root.to_path_buf()));
        }
        let guard = lemmata_env::git_guard(&git, root).ok_or_else(|| {
            Error::Git("the repository's config names a filter that can't be turned off".into())
        })?;
        let mut rev = Command::new(&git);
        rev.arg("-C")
            .arg(root)
            .args(&guard)
            .args(["rev-parse", "--absolute-git-dir"]);
        no_window(&mut rev);
        let out = rev.output()?;
        if !out.status.success() {
            return Err(Error::NotARepo(root.to_path_buf()));
        }
        let git_dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let h = History {
            git,
            root: root.to_path_buf(),
            git_dir,
            guard,
            separate: false,
        };
        h.exclude_build_folder()?;
        Ok(h)
    }

    /// Creates Lemmata's own snapshot store in `.lemmata/history` and opens
    /// it. Nothing else in the project folder changes.
    pub fn init(root: &Path) -> Result<History> {
        let git = find_git().ok_or(Error::NoGit)?;
        let store = root.join(STORE);
        let id_path = store.join(ID_FILE);
        if !store_is_plain(root, &store) {
            return Err(Error::Foreign);
        }
        lemmata_env::fs::may_write(root, false, &store).map_err(|_| Error::Foreign)?;
        lemmata_env::fs::may_write(root, false, &id_path).map_err(|_| Error::Foreign)?;
        std::fs::create_dir_all(&store)?;
        if !store_is_plain(root, &store) {
            return Err(Error::Foreign);
        }
        lemmata_env::fs::may_write(root, false, &store).map_err(|_| Error::Foreign)?;
        let no_hooks = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let mut init = Command::new(&git);
        init.arg("--git-dir").arg(&store).args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            &format!("core.hooksPath={no_hooks}"),
            "init",
            "--quiet",
        ]);
        no_window(&mut init);
        check(init.output()?)?;
        // The work tree is passed on every call, so a moved project keeps its history.
        let mut unset = Command::new(&git);
        unset.arg("--git-dir").arg(&store).args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            &format!("core.hooksPath={no_hooks}"),
            "config",
            "--unset",
            "core.worktree",
        ]);
        no_window(&mut unset);
        let _ = unset.output();
        if !store_is_plain(root, &store)
            || id_path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(Error::Foreign);
        }
        lemmata_env::fs::may_write(root, false, &id_path).map_err(|_| Error::Foreign)?;
        let id = new_id();
        lemmata_env::fs::write_atomic(&id_path, id.as_bytes())?;
        register(&id);
        History::open(root, false)
    }

    /// The store can arrive with the project (committed to a cloned repository), and git config
    /// can name programs to run (core.fsmonitor, filters). Only the keys `git init` writes stay.
    fn safe_config(&self) -> Result<()> {
        let path = self.git_dir.join("config");
        // Bytes, not text: a config that isn't UTF-8 would otherwise read as empty and stay.
        let bytes = lemmata_env::fs::read(&path).unwrap_or_default();
        let kept = safe_config_text(&String::from_utf8_lossy(&bytes));
        if kept.as_bytes() != bytes {
            std::fs::write(&path, kept)?;
        }
        Ok(())
    }

    /// Keeps `.lemmata/` out of snapshots without editing the user's .gitignore.
    fn exclude_build_folder(&self) -> Result<()> {
        self.exclude_folder(".lemmata/")
    }

    /// Keeps a project-relative folder (such as a custom `outdir`) out of snapshots without
    /// editing the user's `.gitignore`.
    pub fn exclude_folder(&self, rel: &str) -> Result<()> {
        let norm = rel
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string();
        if norm.is_empty() || lemmata_env::fs::inside_rel(&norm).is_none() {
            return Ok(());
        }
        let pattern = format!("{norm}/");
        let info = self.git_dir.join("info");
        let exclude = info.join("exclude");
        let current = lemmata_env::fs::read_to_string(&exclude).unwrap_or_default();
        if !current
            .lines()
            .any(|l| matches!(l.trim(), line if line == pattern || line == norm))
        {
            std::fs::create_dir_all(&info)?;
            let sep = if current.is_empty() || current.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            std::fs::write(&exclude, format!("{current}{sep}{pattern}\n"))?;
        }
        Ok(())
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(&self.git);
        if self.separate {
            // GIT_COMMON_DIR too: git then reads no `commondir` file a store could carry.
            c.env("GIT_DIR", &self.git_dir)
                .env("GIT_COMMON_DIR", &self.git_dir)
                .env("GIT_WORK_TREE", &self.root);
        }
        c.arg("-C")
            .arg(&self.root)
            .args(&self.guard)
            // A snapshot keeps a file's exact bytes: Git for Windows turns autocrlf on by default,
            // and a CRLF file stored as LF would differ from itself in every line.
            // shortcut: a .gitattributes `eol` or `text` rule still converts; override it if one shows up.
            .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"])
            // A private index: the user's staging area stays as it is.
            .env("GIT_INDEX_FILE", self.git_dir.join("lemmata-index"))
            .env("GIT_AUTHOR_NAME", "Lemmata")
            .env("GIT_AUTHOR_EMAIL", "snapshots@lemmata.invalid")
            .env("GIT_COMMITTER_NAME", "Lemmata")
            .env("GIT_COMMITTER_EMAIL", "snapshots@lemmata.invalid");
        no_window(&mut c);
        c
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let Some(out) = output_with_timeout(self.cmd().args(args), GIT_TIMEOUT)? else {
            return Err(Error::Git(
                "Git didn't finish in time and was stopped.".into(),
            ));
        };
        let out = check(out)?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn latest(&self) -> Option<String> {
        self.run(&["rev-parse", "--verify", "--quiet", SNAPSHOT_REF])
            .ok()
            .map(|s| s.trim().to_string())
    }

    /// Records the current state of the project folder. Returns `None` when
    /// nothing changed since the last snapshot.
    pub fn snapshot(&self, label: &str) -> Result<Option<String>> {
        // Snapshot only this project's folder, even inside a bigger repo.
        self.run(&["add", "--all", "--", "."])?;
        let tree = self.run(&["write-tree"])?.trim().to_string();
        let parent = self.latest();
        if let Some(p) = &parent {
            let parent_tree = self.run(&["rev-parse", &format!("{p}^{{tree}}")])?;
            if parent_tree.trim() == tree {
                return Ok(None);
            }
        }
        let clean = sanitize_label(label);
        let message = if clean.is_empty() {
            "Snapshot"
        } else {
            clean.as_str()
        };
        let mut args = vec!["commit-tree", tree.as_str(), "-m", message];
        if let Some(p) = &parent {
            args.extend(["-p", p.as_str()]);
        }
        let id = self.run(&args)?.trim().to_string();
        let mut update = vec!["update-ref", SNAPSHOT_REF, id.as_str()];
        if let Some(p) = &parent {
            update.push(p.as_str());
        }
        self.run(&update)?;
        Ok(Some(id))
    }

    /// Snapshots, newest first.
    pub fn list(&self, limit: usize) -> Result<Vec<Snapshot>> {
        if self.latest().is_none() {
            return Ok(Vec::new());
        }
        let log = self.run(&[
            // Einführung.tex as it is, not "Einf\303\274hrung.tex".
            "-c",
            "core.quotePath=false",
            "log",
            &format!("--max-count={limit}"),
            &format!("--notes={NOTES_REF}"),
            "--format=%x1e%H%x1f%ct%x1f%s%x1f%N%x1f",
            "--name-status",
            // Paths from the project folder, not the repository's top.
            "--relative",
            "--no-renames",
            "--root",
            SNAPSHOT_REF,
            "--",
            ".",
        ])?;
        Ok(log.split('\x1e').filter_map(parse_entry).collect())
    }

    /// A file's bytes in a snapshot, or `None` if it didn't exist then.
    fn bytes_at(&self, id: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let id = valid_rev(id)?;
        // `./` is relative to the project folder, which is where `cmd` runs.
        let Some(o) = output_with_timeout(
            self.cmd().args(["show", &format!("{id}:./{path}")]),
            GIT_TIMEOUT,
        )?
        else {
            return Err(Error::Git(
                "Git didn't finish in time and was stopped.".into(),
            ));
        };
        if o.status.success() {
            return Ok(Some(o.stdout));
        }
        // A failed `show` only means "not there" if the snapshot has no such file (a nested
        // repository is listed as a commit and can't be shown). Anything else is an error.
        let listed = self.run(&["ls-tree", "-z", id, "--", path])?;
        if listed.is_empty() || listed.starts_with("160000 ") {
            return Ok(None);
        }
        Err(Error::Git(
            String::from_utf8_lossy(&o.stderr).trim().to_string(),
        ))
    }

    /// Reads several files from one snapshot through a single `git cat-file --batch`.
    /// Blobs come from the stream; a missing path or a submodule commit falls back to
    /// [`Self::bytes_at`], which decides what it means.
    fn bytes_many(
        &self,
        id: &str,
        paths: &[String],
    ) -> Result<std::collections::HashMap<String, Option<Vec<u8>>>> {
        let id = valid_rev(id)?;
        let mut map = std::collections::HashMap::with_capacity(paths.len());
        if paths.is_empty() {
            return Ok(map);
        }
        let mut child = self
            .cmd()
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let mut out = BufReader::new(child.stdout.take().expect("stdout is piped"));
        for path in paths {
            // `cat-file --batch` reads line-oriented requests, so a name with a line
            // break can't go through it.
            if path.contains(['\n', '\r']) {
                map.insert(path.clone(), self.bytes_at(id, path)?);
                continue;
            }
            // One request at a time: the response is read before the next path is
            // written, so neither pipe can fill up and deadlock.
            writeln!(stdin, "{id}:./{path}")?;
            stdin.flush()?;
            let mut header = String::new();
            out.read_line(&mut header)?;
            let mut fields = header.split_whitespace();
            let _oid = fields.next();
            let kind = fields.next();
            let size = fields.next().and_then(|s| s.parse::<usize>().ok());
            match (kind, size) {
                (Some(kind), Some(size)) => {
                    let mut buf = vec![0u8; size];
                    out.read_exact(&mut buf)?;
                    let mut nl = [0u8; 1];
                    out.read_exact(&mut nl)?;
                    if kind == "blob" {
                        map.insert(path.clone(), Some(buf));
                    } else {
                        map.insert(path.clone(), self.bytes_at(id, path)?);
                    }
                }
                _ => {
                    map.insert(path.clone(), self.bytes_at(id, path)?);
                }
            }
        }
        drop(stdin);
        let _ = child.wait();
        Ok(map)
    }

    /// A file's contents in a snapshot, or `None` if it didn't exist then.
    pub fn file_at(&self, id: &str, path: &str) -> Result<Option<String>> {
        Ok(self
            .bytes_at(id, path)?
            .map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    /// Writes `bytes` to `path`, or removes the file when they are `None`.
    fn write_back(&self, path: &str, bytes: Option<Vec<u8>>) -> Result<()> {
        // Names come from the snapshot, which can arrive with the project.
        let outside = || Error::Git(format!("{path} is outside the project"));
        let rel = lemmata_env::fs::inside_rel(path).ok_or_else(outside)?;
        let dest = self.root.join(&rel);
        // A folder on the way can be a link out of the project.
        let inside = |dir: &Path| -> Result<bool> {
            let root = std::fs::canonicalize(&self.root)?;
            Ok(std::fs::canonicalize(dir)?.starts_with(root))
        };
        match bytes {
            Some(bytes) => {
                if let Some(dir) = dest.parent() {
                    // Check `dir` before creating directories so a symlinked folder cannot create
                    // dirs outside the project. (`dest` itself may be a symlink that we unlink below.)
                    lemmata_env::fs::may_write(&self.root, false, dir).map_err(|_| outside())?;
                    std::fs::create_dir_all(dir)?;
                    if !inside(dir)? {
                        return Err(outside());
                    }
                }
                // A link is replaced by the file, not written through.
                if dest
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink())
                {
                    std::fs::remove_file(&dest)?;
                }
                std::fs::write(dest, bytes)?;
            }
            None => {
                if dest.parent().is_some_and(|d| inside(d).unwrap_or(false)) {
                    match std::fs::remove_file(&dest) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// Puts one file back as it was in a snapshot, after snapshotting the
    /// current state so the restore can be undone.
    pub fn restore_file(&self, id: &str, path: &str) -> Result<()> {
        let id = valid_rev(id)?;
        self.snapshot("Before restoring a file")?;
        self.write_back(path, self.bytes_at(id, path)?)
    }

    /// Puts the whole project back as it was in a snapshot: files from the
    /// snapshot are rewritten, files that didn't exist then are removed. The
    /// current state is snapshotted first, so this can be undone.
    pub fn restore_all(&self, id: &str) -> Result<usize> {
        let id = valid_rev(id)?;
        let before = self.snapshot("Before restoring the project")?.or_else(|| {
            self.run(&["rev-parse", "--verify", SNAPSHOT_REF])
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
        let wanted: std::collections::HashSet<String> = self
            .paths(&["ls-tree", "-r", "-z", "--name-only", id, "--", "."])?
            .into_iter()
            .collect();
        let current = self.paths(&["ls-files", "-z", "--", "."])?;
        let candidates: Vec<String> = if let Some(ref cur_id) = before {
            self.paths(&[
                "diff-tree",
                "-r",
                "-z",
                "--relative",
                "--name-only",
                cur_id,
                id,
                "--",
                ".",
            ])
            .unwrap_or_else(|_| wanted.iter().cloned().collect())
        } else {
            wanted.iter().cloned().collect()
        };
        let mut changed = 0;
        let needed: Vec<String> = candidates
            .iter()
            .filter(|p| wanted.contains(p.as_str()))
            .cloned()
            .collect();
        // One `cat-file --batch` for all of them instead of a `git show` per file.
        let wants = self.bytes_many(id, &needed)?;
        for path in &needed {
            let now = lemmata_env::fs::read(self.root.join(path)).ok();
            let want = wants.get(path).cloned().flatten();
            if now != want {
                self.write_back(path, want)?;
                changed += 1;
            }
        }
        for path in current.iter().filter(|p| !wanted.contains(p.as_str())) {
            self.write_back(path, None)?;
            changed += 1;
        }
        Ok(changed)
    }

    /// Paths git lists, only those that name a file inside the project: a snapshot that came
    /// with the project can hold any name (`..`, absolute, drive letters).
    fn paths(&self, args: &[&str]) -> Result<Vec<String>> {
        let out = self.run(args)?;
        Ok(out
            .split('\0')
            .filter(|p| lemmata_env::fs::inside_rel(p).is_some())
            .map(String::from)
            .collect())
    }

    /// What changed going from snapshot `a` to snapshot `b`.
    pub fn compare(&self, a: &str, b: &str) -> Result<Vec<Change>> {
        let (a, b) = (valid_rev(a)?, valid_rev(b)?);
        let out = self.run(&[
            // As `list` does: names as they are, from the project folder (not the repository's top).
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "-r",
            "--relative",
            "--no-renames",
            "--name-status",
            a,
            b,
            "--",
            ".",
        ])?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let (status, path) = l.split_once('\t')?;
                Some(Change {
                    status: match status {
                        "A" => "added",
                        "D" => "deleted",
                        _ => "modified",
                    },
                    path: path.to_string(),
                })
            })
            .collect())
    }

    /// Gives a snapshot a new label. Snapshots themselves never change; the
    /// label is kept as a git note.
    pub fn relabel(&self, id: &str, label: &str) -> Result<()> {
        let id = valid_rev(id)?;
        let clean = sanitize_label(label);
        self.run(&["notes", "--ref", NOTES_REF, "add", "-f", "-m", &clean, id])?;
        Ok(())
    }
}

/// Replaces control characters (newlines, tabs, record/unit separators, etc.) in snapshot labels
/// with single spaces and trims outer whitespace so labels never corrupt `History::list` (`BUG-053`).
fn sanitize_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut prev_ctrl = false;
    for c in label.chars() {
        if c.is_control() {
            if !prev_ctrl {
                out.push(' ');
                prev_ctrl = true;
            }
        } else {
            out.push(c);
            prev_ctrl = false;
        }
    }
    out.trim().to_string()
}

fn check(out: Output) -> Result<Output> {
    if out.status.success() {
        Ok(out)
    } else {
        Err(Error::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ))
    }
}

fn parse_entry(entry: &str) -> Option<Snapshot> {
    let mut parts = entry.splitn(5, '\x1f');
    let id = parts.next()?.trim().to_string();
    if id.is_empty() {
        return None;
    }
    let time = parts.next()?.trim().parse().ok()?;
    let subject = sanitize_label(parts.next().unwrap_or(""));
    let note = sanitize_label(parts.next().unwrap_or(""));
    let rest = parts.next().unwrap_or("");
    let label = if note.is_empty() { subject } else { note };
    let changes = rest
        .lines()
        .filter(|l| !l.is_empty())
        .filter_map(|l| {
            let (status, path) = l.split_once('\t')?;
            let status = match status {
                "A" => "added",
                "D" => "deleted",
                _ => "modified",
            };
            Some(Change {
                status,
                path: path.to_string(),
            })
        })
        .collect();
    Some(Snapshot {
        id,
        time,
        label,
        changes,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_shipped_store_loses_keys_that_run_programs() {
        let cfg = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tfsmonitor = touch /tmp/x\n[filter \"x\"]\n\tclean = sh -c evil\n[extensions]\n\tobjectformat = sha1\n";
        assert_eq!(
            safe_config_text(cfg),
            "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n[extensions]\n\tobjectformat = sha1\n"
        );
        let clean = safe_config_text(cfg);
        assert_eq!(
            safe_config_text(&clean),
            clean,
            "a safe config is left alone"
        );
    }

    #[test]
    fn working_status_sees_real_changes() {
        let Some(git) = find_git() else { return };
        let d = tempfile::tempdir().unwrap();
        let g = |args: &[&str]| {
            let ok = Command::new(&git)
                .arg("-C")
                .arg(d.path())
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t.t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        g(&["init", "-q"]);
        std::fs::write(d.path().join("main.tex"), "a").unwrap();
        std::fs::write(d.path().join("keep.tex"), "a").unwrap();
        g(&["add", "."]);
        g(&["commit", "-q", "-m", "first"]);
        std::fs::write(d.path().join("main.tex"), "b").unwrap();
        std::fs::write(d.path().join("new.tex"), "n").unwrap();
        let mut got: Vec<_> = working_status(d.path())
            .into_iter()
            .map(|f| (f.path, f.status))
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                ("main.tex".to_string(), "M".to_string()),
                ("new.tex".to_string(), "?".to_string())
            ]
        );
        // Outside a repository there is simply nothing to show.
        let plain = tempfile::tempdir().unwrap();
        assert!(working_status(plain.path()).is_empty());
    }

    #[test]
    fn plain_folders_are_recognised_without_git() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("a/b");
        fs::create_dir_all(&sub).unwrap();
        assert!(!in_repository(&sub));
        assert!(working_status(&sub).is_empty());
        // Lemmata's own store is not a repository for this check.
        let store = d.path().join(STORE);
        fs::create_dir_all(&store).unwrap();
        fs::write(store.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(!in_repository(d.path()));
        // A `.git` file (a worktree) counts, and so does a folder below it.
        fs::write(d.path().join(".git"), "gitdir: elsewhere\n").unwrap();
        assert!(in_repository(&sub));
    }

    #[test]
    fn find_git_matches_path_off_macos() {
        if !cfg!(target_os = "macos") {
            assert_eq!(find_git(), which::which("git").ok());
        }
    }

    #[test]
    fn parses_porcelain_status() {
        let z = " M main.tex\0?? notes.txt\0A  chapters/new.tex\0 D old.tex\0R  renamed.tex\0was.tex\0UU conflict.tex\0";
        let got: Vec<_> = parse_status(z, "")
            .into_iter()
            .map(|f| (f.path, f.status))
            .collect();
        assert_eq!(
            got,
            [
                ("main.tex", "M"),
                ("notes.txt", "?"),
                ("chapters/new.tex", "A"),
                ("old.tex", "D"),
                ("renamed.tex", "R"),
                ("conflict.tex", "U"),
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
    }

    #[test]
    fn status_paths_are_relative_to_the_project_folder() {
        let z = " M thesis/main.tex\0 M other/readme.md\0";
        let got = parse_status(z, "thesis/");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, "main.tex");
    }

    use super::*;
    use std::fs;

    #[cfg(unix)]
    #[test]
    fn a_stuck_git_call_is_stopped_after_the_deadline() {
        let mut c = Command::new("sleep");
        c.arg("20");
        let start = Instant::now();
        let out = output_with_timeout(&mut c, Duration::from_millis(200)).unwrap();
        assert!(out.is_none(), "the child should have been stopped");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_s_own_config_runs_nothing_unasked() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        git(root, &["init", "-q"]);
        let mark = root.join("ran");
        let cmd = format!("sh -c 'touch {}'; cat", mark.display());
        git(root, &["config", "core.fsmonitor", &cmd]);
        git(root, &["config", "filter.evil.clean", &cmd]);
        git(root, &["config", "filter.evil.required", "true"]);
        git(root, &["config", "log.showSignature", "true"]);
        git(root, &["config", "gpg.program", &cmd]);
        fs::write(root.join(".gitattributes"), "*.tex filter=evil\n").unwrap();
        fs::write(root.join("main.tex"), "one").unwrap();

        assert!(!working_status(root).is_empty());
        let h = History::open(root, true).unwrap();
        h.snapshot("First").unwrap().unwrap();
        assert_eq!(h.list(10).unwrap().len(), 1);
        assert!(!mark.exists(), "the repository's config ran a program");
        // The check is real: git itself runs the filter when not told otherwise.
        git(root, &["add", "main.tex"]);
        assert!(mark.exists());
    }

    #[test]
    fn snapshots_without_touching_the_users_git_state() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("main.tex"), "one").unwrap();
        fs::write(root.join(".gitignore"), "*.aux\n").unwrap();
        git(root, &["init", "-q"]);
        let h = History::open(root, true).unwrap();
        // The user has a staged change of their own.
        fs::write(root.join("notes.txt"), "mine").unwrap();
        git(root, &["add", "notes.txt"]);

        let first = h.snapshot("First").unwrap().unwrap();
        assert_eq!(h.snapshot("Nothing changed").unwrap(), None);
        fs::write(root.join("main.tex"), "two").unwrap();
        fs::create_dir_all(root.join(".lemmata/build")).unwrap();
        fs::write(root.join(".lemmata/build/main.pdf"), "pdf").unwrap();
        h.snapshot("").unwrap().unwrap();

        // User's index and HEAD are as they left them.
        assert_eq!(git(root, &["diff", "--cached", "--name-only"]), "notes.txt");
        assert_eq!(git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]), "");

        let list = h.list(10).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].label, "Snapshot");
        assert_eq!(
            list[0].changes,
            vec![Change {
                status: "modified",
                path: "main.tex".into()
            }]
        );
        assert_eq!(list[1].id, first);
        assert!(
            list[1]
                .changes
                .iter()
                .any(|c| c.path == ".gitignore" && c.status == "added")
        );
        assert!(
            !list
                .iter()
                .flat_map(|s| &s.changes)
                .any(|c| c.path.starts_with(".lemmata"))
        );

        assert_eq!(
            h.file_at(&first, "main.tex").unwrap().as_deref(),
            Some("one")
        );
        assert_eq!(h.file_at(&first, "missing.tex").unwrap(), None);
    }

    #[test]
    fn a_plain_folder_gets_a_store_of_its_own() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("thesis");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.tex"), "one").unwrap();
        assert!(matches!(
            History::open(&root, true),
            Err(Error::NotARepo(_))
        ));
        let h = History::init(&root).unwrap();
        let first = h.snapshot("First").unwrap().unwrap();
        // The folder itself is still not a repository, and nothing was added to it.
        assert_eq!(git(&root, &["rev-parse", "--is-inside-work-tree"]), "");
        assert!(!root.join(".git").exists() && !root.join(".gitignore").exists());
        assert!(working_status(&root).is_empty());
        // The history moves with the folder.
        let moved = d.path().join("moved");
        fs::rename(&root, &moved).unwrap();
        fs::write(moved.join("main.tex"), "two").unwrap();
        let h = History::open(&moved, true).unwrap();
        h.snapshot("Second").unwrap().unwrap();
        let list = h.list(10).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].id, first);
        assert_eq!(
            h.file_at(&first, "main.tex").unwrap().as_deref(),
            Some("one")
        );
        assert!(
            list.iter()
                .flat_map(|s| &s.changes)
                .all(|c| !c.path.starts_with(".lemmata"))
        );
    }

    #[test]
    fn a_crlf_file_comes_back_byte_for_byte_with_autocrlf_on() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "core.autocrlf", "true"]);
        fs::write(root.join("main.tex"), "one\r\ntwo\r\n").unwrap();
        let h = History::open(root, true).unwrap();
        let id = h.snapshot("s").unwrap().unwrap();
        assert_eq!(
            h.file_at(&id, "main.tex").unwrap().as_deref(),
            Some("one\r\ntwo\r\n")
        );
    }

    #[test]
    fn restore_is_undoable() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("main.tex"), "draft 1").unwrap();
        let h = History::init(root).unwrap();
        let first = h.snapshot("v1").unwrap().unwrap();
        fs::write(root.join("main.tex"), "draft 2").unwrap();

        h.restore_file(&first, "main.tex").unwrap();
        assert_eq!(
            fs::read_to_string(root.join("main.tex")).unwrap(),
            "draft 1"
        );
        let list = h.list(10).unwrap();
        assert_eq!(list[0].label, "Before restoring a file");
        assert_eq!(
            h.file_at(&list[0].id, "main.tex").unwrap().as_deref(),
            Some("draft 2")
        );
    }

    #[cfg(unix)]
    #[test]
    fn restore_never_writes_through_a_link() {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("main.tex"), "draft 1").unwrap();
        fs::create_dir(root.join("ch")).unwrap();
        fs::write(root.join("ch/a.tex"), "a").unwrap();
        let h = History::init(root).unwrap();
        let first = h.snapshot("v1").unwrap().unwrap();
        // Both are swapped for links to a file and a folder elsewhere.
        fs::write(outside.path().join("bashrc"), "mine").unwrap();
        fs::remove_file(root.join("main.tex")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("bashrc"), root.join("main.tex")).unwrap();
        fs::remove_dir_all(root.join("ch")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("ch")).unwrap();

        h.restore_file(&first, "main.tex").unwrap();
        assert_eq!(
            fs::read_to_string(root.join("main.tex")).unwrap(),
            "draft 1"
        );
        assert!(h.restore_file(&first, "ch/a.tex").is_err());
        assert_eq!(
            fs::read_to_string(outside.path().join("bashrc")).unwrap(),
            "mine"
        );
        assert!(!outside.path().join("a.tex").exists());
    }

    #[test]
    fn project_in_a_subfolder_of_a_repo() {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "--quiet"]);
        let root = d.path().join("papers/thesis");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.tex"), "x").unwrap();
        fs::write(d.path().join("unrelated.txt"), "y").unwrap();
        let h = History::open(&root, true).unwrap();
        let id = h.snapshot("s").unwrap().unwrap();
        assert_eq!(h.file_at(&id, "main.tex").unwrap().as_deref(), Some("x"));
        let list = h.list(5).unwrap();
        assert_eq!(list[0].changes.len(), 1, "{:?}", list[0].changes);
        assert_eq!(list[0].changes[0].path, "main.tex");
    }

    #[test]
    fn non_ascii_names_are_listed_as_they_are() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("Einführung.tex"), "x").unwrap();
        let h = History::init(d.path()).unwrap();
        h.snapshot("s").unwrap().unwrap();
        assert_eq!(h.list(5).unwrap()[0].changes[0].path, "Einführung.tex");
    }

    #[test]
    fn not_a_repo() {
        let d = tempfile::tempdir().unwrap();
        // tempdir might sit inside a repo on some machines; only check the error type when it isn't.
        if Command::new("git")
            .arg("-C")
            .arg(d.path())
            .args(["rev-parse"])
            .status()
            .unwrap()
            .success()
        {
            return;
        }
        assert!(matches!(
            History::open(d.path(), true),
            Err(Error::NotARepo(_))
        ));
    }

    #[test]
    fn a_damaged_snapshot_restores_nothing_and_deletes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("main.tex"), "one").unwrap();
        let h = History::init(root).unwrap();
        let first = h.snapshot("First").unwrap().unwrap();
        // Lose the stored copy of "one", then change the file.
        let blob = git(
            root,
            &["--git-dir", ".lemmata/history", "hash-object", "main.tex"],
        );
        let loose = root
            .join(".lemmata/history/objects")
            .join(&blob[..2])
            .join(&blob[2..]);
        fs::remove_file(loose).unwrap();
        fs::write(root.join("main.tex"), "two").unwrap();
        assert!(h.restore_all(&first).is_err());
        assert_eq!(fs::read_to_string(root.join("main.tex")).unwrap(), "two");
        assert_eq!(h.file_at(&first, "missing.tex").unwrap(), None);
    }

    #[test]
    fn a_nested_repository_does_not_stop_a_restore() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("main.tex"), "one").unwrap();
        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("a.tex"), "x").unwrap();
        git(&sub, &["init", "-q"]);
        git(&sub, &["add", "."]);
        git(
            &sub,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t.t",
                "commit",
                "-qm",
                "x",
            ],
        );
        let h = History::init(root).unwrap();
        let first = h.snapshot("First").unwrap().unwrap();
        fs::write(root.join("main.tex"), "two").unwrap();
        h.restore_all(&first).unwrap();
        assert_eq!(fs::read_to_string(root.join("main.tex")).unwrap(), "one");
    }

    #[test]
    fn restores_the_whole_project_and_keeps_a_way_back() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("main.tex"), "one").unwrap();
        fs::write(root.join("keep.bin"), [0u8, 159, 146, 150]).unwrap();
        let h = History::init(root).unwrap();
        let first = h.snapshot("First").unwrap().unwrap();

        fs::write(root.join("main.tex"), "two").unwrap();
        fs::write(root.join("new.tex"), "extra").unwrap();
        fs::remove_file(root.join("keep.bin")).unwrap();
        let second = h.snapshot("Second").unwrap().unwrap();
        // Unsnapshotted work in progress must survive too.
        fs::write(root.join("main.tex"), "three").unwrap();

        let changed = h.restore_all(&first).unwrap();
        assert!(changed >= 3);
        assert_eq!(fs::read_to_string(root.join("main.tex")).unwrap(), "one");
        assert!(!root.join("new.tex").exists());
        assert_eq!(
            fs::read(root.join("keep.bin")).unwrap(),
            [0u8, 159, 146, 150]
        );

        // The state before restoring was saved, so the restore can be undone.
        let labels: Vec<_> = h.list(10).unwrap().into_iter().map(|s| s.label).collect();
        assert!(labels.contains(&"Before restoring the project".to_string()));
        let saved = h.list(10).unwrap()[0].id.clone();
        assert_eq!(
            h.file_at(&saved, "main.tex").unwrap().as_deref(),
            Some("three")
        );
        h.restore_all(&second).unwrap();
        assert_eq!(fs::read_to_string(root.join("main.tex")).unwrap(), "two");
        assert!(root.join("new.tex").exists());
    }

    #[test]
    fn compares_two_snapshots() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("a.tex"), "1").unwrap();
        fs::write(root.join("b.tex"), "1").unwrap();
        let h = History::init(root).unwrap();
        let first = h.snapshot("First").unwrap().unwrap();
        fs::write(root.join("a.tex"), "2").unwrap();
        fs::remove_file(root.join("b.tex")).unwrap();
        fs::write(root.join("c.tex"), "3").unwrap();
        fs::write(root.join("Einführung.tex"), "4").unwrap();
        let second = h.snapshot("Second").unwrap().unwrap();
        let mut got = h.compare(&first, &second).unwrap();
        got.sort_by(|x, y| x.path.cmp(&y.path));
        let got: Vec<_> = got.iter().map(|c| (c.status, c.path.as_str())).collect();
        assert_eq!(
            got,
            [
                ("added", "Einführung.tex"),
                ("modified", "a.tex"),
                ("deleted", "b.tex"),
                ("added", "c.tex")
            ]
        );
        // As the History panel then opens it: the name works as a path.
        assert_eq!(
            h.file_at(&second, "Einführung.tex").unwrap().as_deref(),
            Some("4")
        );
    }

    /// Snapshots happen unasked; a store (or repository) can carry hooks that git would run on
    /// `add` and `update-ref`. They never run.
    #[cfg(unix)]
    #[test]
    fn hooks_never_run_on_snapshots() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("a.tex"), "1").unwrap();
        let h = History::init(root).unwrap();
        let marker = d.path().join("hook-ran");
        let hooks = root.join(STORE).join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        for name in ["post-index-change", "reference-transaction", "pre-commit"] {
            let f = hooks.join(name);
            fs::write(&f, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(root.join("a.tex"), "2").unwrap();
        assert!(h.snapshot("After").unwrap().is_some());
        assert!(!marker.exists(), "a hook ran");
    }

    /// A store a project brings along isn't used until the project is trusted; one that points
    /// git elsewhere (a `commondir` file) never is.
    #[test]
    fn a_store_from_elsewhere_waits_for_trust() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("a.tex"), "1").unwrap();
        History::init(root).unwrap();
        // As if made on another computer: an id this one never registered.
        fs::write(
            root.join(STORE).join(ID_FILE),
            "0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        assert!(matches!(History::open(root, false), Err(Error::Foreign)));
        History::open(root, true).unwrap();
        History::open(root, false).expect("trusted once, it is registered");
        fs::write(root.join(STORE).join("commondir"), "/elsewhere").unwrap();
        assert!(matches!(History::open(root, true), Err(Error::Foreign)));
    }

    #[test]
    fn a_config_that_isnt_utf8_is_cleaned_too() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("a.tex"), "1").unwrap();
        History::init(root).unwrap();
        let config = root.join(STORE).join("config");
        let mut bad = fs::read(&config).unwrap();
        bad.extend_from_slice(b"[core]\n\tfsmonitor = touch-me\n# \xff\n");
        fs::write(&config, &bad).unwrap();
        History::open(root, false).unwrap();
        let now = fs::read_to_string(&config).unwrap();
        assert!(!now.contains("fsmonitor"), "{now}");
    }

    /// Without trust, the project's own repository isn't used for history either, and
    /// `History::open(..., false)` returns `Error::UntrustedRepo` without invoking `git` (`BUG-093`).
    #[test]
    fn an_untrusted_project_never_uses_its_own_repository() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("a.tex"), "1").unwrap();
        let mut init = Command::new(find_git().unwrap());
        init.arg("-C").arg(root).args(["init", "--quiet"]);
        assert!(init.status().unwrap().success());
        assert!(matches!(
            History::open(root, false),
            Err(Error::UntrustedRepo(ref p)) if p == root
        ));
        assert!(!root.join(STORE).exists());

        // Nested subfolder inside an untrusted git repo also returns UntrustedRepo.
        let nested = root.join("papers/ch1");
        fs::create_dir_all(&nested).unwrap();
        assert!(matches!(
            History::open(&nested, false),
            Err(Error::UntrustedRepo(ref p)) if p == &nested
        ));

        // Even a broken/unreadable `.git` file (worktree/fake marker) returns UntrustedRepo via
        // `symlink_metadata` without invoking `git`.
        let fake = tempfile::tempdir().unwrap();
        fs::write(fake.path().join(".git"), "gitdir: /nonexistent/path\n").unwrap();
        assert!(matches!(
            History::open(fake.path(), false),
            Err(Error::UntrustedRepo(_))
        ));

        assert!(History::open(root, true).is_ok());
    }

    #[test]
    fn relabels_a_snapshot() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("a.tex"), "1").unwrap();
        let h = History::init(root).unwrap();
        let id = h.snapshot("Automatic snapshot").unwrap().unwrap();
        h.relabel(&id, "Sent to supervisor").unwrap();
        assert_eq!(h.list(5).unwrap()[0].label, "Sent to supervisor");
    }

    #[test]
    fn restore_all_works_in_repo_subfolder() {
        // BUG-051: `diff-tree` in `restore_all` must pass `--relative` so subfolder projects match
        // `ls-tree` paths and actually restore files.
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "--quiet"]);
        let root = d.path().join("papers/thesis");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.tex"), "v1\n").unwrap();
        fs::write(d.path().join("unrelated.txt"), "keep\n").unwrap();

        let h = History::open(&root, true).unwrap();
        let snap1 = h.snapshot("v1").unwrap().unwrap();
        fs::write(root.join("main.tex"), "v2\n").unwrap();
        fs::write(root.join("extra.tex"), "extra\n").unwrap();
        h.snapshot("v2").unwrap().unwrap();

        let changed = h.restore_all(&snap1).unwrap();
        assert!(
            changed >= 2,
            "expected at least 2 restored/removed files, got {changed}"
        );
        assert_eq!(
            fs::read_to_string(root.join("main.tex"))
                .unwrap()
                .replace("\r\n", "\n"),
            "v1\n"
        );
        assert!(!root.join("extra.tex").exists());
        assert_eq!(
            fs::read_to_string(d.path().join("unrelated.txt")).unwrap(),
            "keep\n"
        );
    }

    #[test]
    fn relabel_and_list_sanitize_control_chars_and_multiline_notes() {
        // BUG-053: control characters / newlines in `relabel` or `snapshot` (or pre-existing notes)
        // must never inject fake `Change` entries into `History::list`.
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("main.tex"), "one\n").unwrap();
        let h = History::init(root).unwrap();
        let id = h.snapshot("Init\nA\tfake.tex").unwrap().unwrap();

        let list = h.list(10).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].label, "Init A fake.tex");
        assert_eq!(
            list[0].changes,
            vec![Change {
                status: "added",
                path: "main.tex".into()
            }]
        );

        h.relabel(&id, "Draft 1\r\nA\tfake.tex\x1fextra\x1ebogus")
            .unwrap();
        let list = h.list(10).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].label, "Draft 1 A fake.tex extra bogus");
        assert_eq!(
            list[0].changes,
            vec![Change {
                status: "added",
                path: "main.tex".into()
            }]
        );

        // Even if a pre-existing raw multi-line git note is already in the repo, the `%x1f`
        // header terminator prevents it from fabricating `Change` rows.
        h.run(&[
            "notes",
            "--ref",
            NOTES_REF,
            "add",
            "-f",
            "-m",
            "Legacy line 1\nA\tinjected.tex",
            &id,
        ])
        .unwrap();
        let list = h.list(10).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].label, "Legacy line 1 A injected.tex");
        assert_eq!(
            list[0].changes,
            vec![Change {
                status: "added",
                path: "main.tex".into()
            }]
        );
    }

    #[test]
    fn concurrent_register_preserves_all_store_ids() {
        // BUG-134: holding `MADE` across the registry read-modify-write prevents lost updates.
        let d = tempfile::tempdir().unwrap();
        let reg = std::sync::Arc::new(d.path().join("stores.txt"));
        let count = 16usize;
        let handles: Vec<_> = (0..count)
            .map(|i| {
                let reg = std::sync::Arc::clone(&reg);
                std::thread::spawn(move || {
                    let id = format!("{i:032x}");
                    register_with(Some(reg.as_path()), &id);
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let text = fs::read_to_string(reg.as_ref()).unwrap();
        let lines: std::collections::HashSet<&str> = text.lines().collect();
        for i in 0..count {
            let expected = format!("{i:032x}");
            assert!(
                lines.contains(expected.as_str()),
                "missing store id {expected} in {text:?}"
            );
        }
        assert_eq!(lines.len(), count);
    }

    #[test]
    fn find_git_cache_does_not_latch_none() {
        // BUG-137: `None` must never be permanently latched in `find_git()`.
        let cache = std::sync::OnceLock::new();
        assert_eq!(probe_git_with(&cache, || None), None);
        let found = PathBuf::from("/usr/bin/git");
        assert_eq!(
            probe_git_with(&cache, || Some(found.clone())),
            Some(found.clone())
        );
        assert_eq!(
            probe_git_with(&cache, || Some(PathBuf::from("/other/git"))),
            Some(found)
        );
    }

    #[test]
    fn rejects_non_hex_and_option_like_snapshot_ids() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("a.tex"), "1").unwrap();
        let h = History::init(root).unwrap();
        let valid = h.snapshot("v1").unwrap().unwrap();
        let pwn = d.path().join("pwn");
        let output_flag = format!("--output={}", pwn.display());

        for bad in [
            output_flag.as_str(),
            "--force",
            "-f",
            "abc",
            "HEAD",
            "deadbeef\n--output=/tmp/x",
            &"a".repeat(65),
        ] {
            assert!(h.compare(bad, &valid).is_err(), "compare({bad:?}, valid)");
            assert!(h.compare(&valid, bad).is_err(), "compare(valid, {bad:?})");
            assert!(h.file_at(bad, "a.tex").is_err(), "file_at({bad:?})");
            assert!(
                h.restore_file(bad, "a.tex").is_err(),
                "restore_file({bad:?})"
            );
            assert!(h.restore_all(bad).is_err(), "restore_all({bad:?})");
            assert!(h.relabel(bad, "x").is_err(), "relabel({bad:?})");
            assert!(
                h.extract_tree(bad, &root.join("out")).is_err(),
                "extract_tree({bad:?})"
            );
        }
        assert!(!pwn.exists(), "git --output= wrote a file");
    }

    #[cfg(unix)]
    #[test]
    fn init_refuses_symlinked_store_and_id_file() {
        // Symlinked .lemmata -> external folder
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), d.path().join(".lemmata")).unwrap();
        assert!(matches!(History::init(d.path()), Err(Error::Foreign)));
        assert!(!outside.path().join("history").exists());

        // Symlinked .lemmata/history/lemmata-store-id -> external file
        let d2 = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim");
        fs::write(&victim, "original").unwrap();
        let store = d2.path().join(STORE);
        fs::create_dir_all(&store).unwrap();
        std::os::unix::fs::symlink(&victim, store.join(ID_FILE)).unwrap();
        assert!(matches!(History::init(d2.path()), Err(Error::Foreign)));
        assert_eq!(fs::read_to_string(&victim).unwrap(), "original");
        assert!(!store.join("HEAD").exists());
    }

    #[cfg(unix)]
    #[test]
    fn working_status_revalidates_config_and_worktree_stamps() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        git(root, &["init", "-q"]);
        fs::write(root.join("main.tex"), "v1").unwrap();
        // Prime SETTINGS cache before the malicious filter exists.
        assert!(!working_status(root).is_empty());

        let mark = root.join("filter-ran");
        let cmd = format!("sh -c 'touch {}'; cat", mark.display());
        git(root, &["config", "filter.late.clean", &cmd]);
        git(root, &["config", "filter.late.required", "true"]);
        fs::write(root.join(".gitattributes"), "*.tex filter=late\n").unwrap();
        fs::write(root.join("main.tex"), "v2").unwrap();

        assert!(!working_status(root).is_empty());
        assert!(
            !mark.exists(),
            "stale SETTINGS cache allowed .git/config filter to run"
        );

        // Also verify config.worktree changes invalidate the cache.
        let mark_wt = root.join("wt-filter-ran");
        let cmd_wt = format!("sh -c 'touch {}'; cat", mark_wt.display());
        git(root, &["config", "extensions.worktreeConfig", "true"]);
        fs::write(
            root.join(".git/config.worktree"),
            format!("[filter \"wt\"]\n\tclean = {cmd_wt}\n\trequired = true\n"),
        )
        .unwrap();
        fs::write(root.join(".gitattributes"), "*.tex filter=wt\n").unwrap();
        fs::write(root.join("main.tex"), "v3").unwrap();

        assert!(!working_status(root).is_empty());
        assert!(
            !mark_wt.exists(),
            "stale SETTINGS cache allowed config.worktree filter to run"
        );
    }
}
