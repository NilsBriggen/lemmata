//! The Git panel's backend. Everything goes through the system `git` (like
//! lemmata-history), so the user's credential helper, SSH keys and config
//! apply. Nothing here rewrites history or discards work: no reset --hard, no
//! force push, no clean, no checkout of files.
//!
//! Every command runs with `GIT_TERMINAL_PROMPT=0` and a timeout, so a
//! missing password produces an error instead of a hang.

use serde::Serialize;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Slow clean filters, commit hooks and a gpg passphrase prompt count as local work too.
const LOCAL: Duration = Duration::from_secs(120);
/// A first push of a thesis with big figures on a slow uplink needs minutes.
const NETWORK: Duration = Duration::from_secs(600);
const CLONE: Duration = Duration::from_secs(600);
/// Per-file extraction limit when streaming blobs out of a Git tree (`OV-3`, `BUG-138`).
const MAX_EXTRACT_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Total extraction limit across all files in a Git tree (`OV-3`, `BUG-138`).
const MAX_EXTRACT_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
/// First line of a Git LFS pointer file.
const LFS_POINTER_HEADER: &str = "version https://git-lfs.github.com/spec/v1";
/// Git LFS pointer files are small key-value text stubs well under 1 KiB.
const LFS_POINTER_MAX_BYTES: u64 = 1024;
/// Cap on how much stdout/stderr a command keeps: a huge diff, log or status
/// is truncated instead of buffered whole in memory.
const MAX_DRAIN_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Git isn't installed. Install git to use the Git panel.")]
    NoGit,
    #[error("This folder isn't a git repository.")]
    NotARepo,
    #[error("{0}")]
    Msg(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

fn msg<T>(s: impl Into<String>) -> Result<T> {
    Err(Error::Msg(s.into()))
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FileChange {
    /// Relative to the repository root, with forward slashes.
    pub path: String,
    /// "M" modified, "A" added, "D" deleted, "R" renamed, "?" untracked, "U" conflicted.
    pub status: String,
    /// The old name of a renamed file.
    pub from: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// None while HEAD is detached.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub has_commits: bool,
    pub staged: Vec<FileChange>,
    pub unstaged: Vec<FileChange>,
    pub untracked: Vec<FileChange>,
    pub conflicted: Vec<FileChange>,
    /// Active multi-step operation ("merge" or "rebase"), when one is paused on conflicts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
}

impl Status {
    /// Tracked files differ from HEAD (untracked files don't count).
    pub fn dirty(&self) -> bool {
        !(self.staged.is_empty() && self.unstaged.is_empty() && self.conflicted.is_empty())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Overview {
    NoGit { message: String },
    NotARepo,
    Repo(Box<Status>),
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub subject: String,
    pub author: String,
    /// "3 days ago".
    pub date: String,
}

/// Result of extracting a Git tree into a destination folder (`extract_tree`).
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ExtractedTree {
    /// Number of regular files written to `dest`.
    pub files: usize,
    /// Repository-relative paths whose extracted blobs are Git LFS pointer stubs.
    pub lfs_pointers: Vec<String>,
}

/// Caller-supplied environment variables for non-interactive Git authentication
/// (for example `GIT_ASKPASS`, `LEMMATA_ASKPASS_MODE`, and IPC endpoint/nonce vars).
///
/// `GIT_TERMINAL_PROMPT=0` is always enforced by `lemmata-git` and cannot be overridden.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitAuthEnv {
    pub envs: Vec<(String, String)>,
}

impl GitAuthEnv {
    pub fn new(envs: Vec<(String, String)>) -> Self {
        Self { envs }
    }

    pub fn is_empty(&self) -> bool {
        self.envs.is_empty()
    }
}

/// Turns `git status --porcelain=v2 --branch -z` output into a [`Status`].
pub fn parse_status(z: &str) -> Status {
    let mut s = Status::default();
    let mut parts = z.split('\0');
    let letter = |c: char| match c {
        'A' => "A",
        'D' => "D",
        'R' | 'C' => "R",
        _ => "M",
    };
    while let Some(e) = parts.next() {
        if let Some(h) = e.strip_prefix("# ") {
            match h.split_once(' ') {
                Some(("branch.oid", oid)) => s.has_commits = oid != "(initial)",
                Some(("branch.head", b)) => s.branch = (b != "(detached)").then(|| b.to_string()),
                Some(("branch.upstream", u)) => s.upstream = Some(u.to_string()),
                Some(("branch.ab", ab)) => {
                    let n = |t: Option<&str>| t.and_then(|t| t.get(1..)?.parse().ok()).unwrap_or(0);
                    let mut it = ab.split(' ');
                    (s.ahead, s.behind) = (n(it.next()), n(it.next()));
                }
                _ => {}
            }
            continue;
        }
        let kind = e.chars().next().unwrap_or(' ');
        let fields = match kind {
            '1' => 9,
            '2' => 10,
            'u' => 11,
            '?' => {
                if let Some(path) = e.strip_prefix("? ") {
                    s.untracked.push(FileChange {
                        path: path.into(),
                        status: "?".into(),
                        from: None,
                    });
                }
                continue;
            }
            _ => continue,
        };
        let f: Vec<&str> = e.splitn(fields, ' ').collect();
        let (Some(xy), Some(path)) = (f.get(1), f.get(fields - 1)) else {
            continue;
        };
        let from = (kind == '2').then(|| parts.next().unwrap_or("").to_string());
        let mut c = xy.chars();
        let (x, y) = (c.next().unwrap_or('.'), c.next().unwrap_or('.'));
        let change = |st: &str| FileChange {
            path: path.to_string(),
            status: st.into(),
            from: from.clone(),
        };
        if kind == 'u' {
            s.conflicted.push(change("U"));
            continue;
        }
        if x != '.' {
            s.staged.push(change(letter(x)));
        }
        if y != '.' {
            s.unstaged.push(change(letter(y)));
        }
    }
    s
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
/// that opens an install dialog when the Command Line Tools are missing.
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

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// Runs git with no stdin, never prompting, killed after `timeout`.
fn exec<S: AsRef<OsStr>>(
    git: &Path,
    dir: Option<&Path>,
    args: &[S],
    timeout: Duration,
) -> Result<Out> {
    exec_with_env(git, dir, args, timeout, None)
}

/// Runs git with optional caller-supplied auth environment variables, never prompting on a
/// terminal, killed after `timeout`.
fn exec_with_env<S: AsRef<OsStr>>(
    git: &Path,
    dir: Option<&Path>,
    args: &[S],
    timeout: Duration,
    auth: Option<&GitAuthEnv>,
) -> Result<Out> {
    exec_with_opts(git, dir, args, timeout, auth, true)
}

/// Runs git with configurable `GIT_LITERAL_PATHSPECS` handling (disabled for `git stash push
/// --include-untracked`, which breaks under Git 2.56 when `GIT_LITERAL_PATHSPECS=1` is set).
fn exec_with_opts<S: AsRef<OsStr>>(
    git: &Path,
    dir: Option<&Path>,
    args: &[S],
    timeout: Duration,
    auth: Option<&GitAuthEnv>,
    literal_pathspecs: bool,
) -> Result<Out> {
    let mut c = Command::new(git);
    if let Some(d) = dir {
        c.arg("-C").arg(d);
    }
    c.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        // English messages, so the error handling below can recognise them. LC_ALL, because a
        // user's own LC_ALL would win over LC_MESSAGES.
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // ssh would ask for a passphrase on the terminal; fail instead, unless the user chose their own command.
    let network = matches!(
        args.first().and_then(|a| a.as_ref().to_str()),
        Some("clone" | "fetch" | "pull" | "push")
    );
    // GIT_SSH_COMMAND would win over the user's GIT_SSH (plink) and GIT_SSH_VARIANT.
    if network
        && ["GIT_SSH_COMMAND", "GIT_SSH", "GIT_SSH_VARIANT"]
            .iter()
            .all(|k| std::env::var_os(k).is_none())
    {
        // The repository's own setting (a deploy key) counts too.
        let mut own = Command::new(git);
        if let Some(d) = dir {
            own.arg("-C").arg(d);
        }
        no_window(&mut own);
        let own = own.args(["config", "core.sshCommand"]).output();
        if own.is_ok_and(|o| o.stdout.is_empty()) {
            c.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
    }
    no_window(&mut c);
    if literal_pathspecs {
        c.env("GIT_LITERAL_PATHSPECS", "1");
    } else {
        c.env_remove("GIT_LITERAL_PATHSPECS");
    }
    // Apply caller auth env vars after `no_window` (`lemmata_env::host`) so askpass vars are
    // never stripped, while always re-asserting `GIT_TERMINAL_PROMPT=0`.
    if let Some(auth) = auth {
        for (k, v) in &auth.envs {
            if k.is_empty()
                || k.contains(['=', '\0'])
                || v.contains('\0')
                || k.eq_ignore_ascii_case("GIT_TERMINAL_PROMPT")
            {
                continue;
            }
            c.env(k, v);
        }
    }
    c.env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    let mut child = c.spawn()?;
    let drain = |mut r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = r.by_ref().take(MAX_DRAIN_BYTES).read_to_end(&mut v);
            let truncated = v.len() as u64 == MAX_DRAIN_BYTES && {
                let mut probe = [0u8; 1];
                matches!(r.read(&mut probe), Ok(n) if n > 0)
            };
            // Keep draining so git never blocks on a full pipe, but drop the rest.
            let _ = std::io::copy(&mut r, &mut std::io::sink());
            let mut s = String::from_utf8_lossy(&v).into_owned();
            if truncated {
                s.push_str("\n… (output truncated)");
            }
            s
        })
    };
    let (so, se) = (
        drain(Box::new(child.stdout.take().unwrap())),
        drain(Box::new(child.stderr.take().unwrap())),
    );
    let start = Instant::now();
    let mut poll_ms = 1u64;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() > timeout {
            // The reader threads are left to finish on their own: a helper process may still hold the pipes.
            #[cfg(unix)]
            if let Ok(group) = i32::try_from(child.id()) {
                // SAFETY: `kill(2)` with `-group` (`group` is this child's pid, which leads its own
                // process group via `process_group` above) signals only that group. TERM first, so
                // git removes its lock files (index.lock) before it goes.
                unsafe { libc::kill(-group, libc::SIGTERM) };
                let grace = Instant::now();
                while grace.elapsed() < Duration::from_secs(3) && child.try_wait()?.is_none() {
                    std::thread::sleep(Duration::from_millis(15));
                }
                // SAFETY: same group as above; SIGKILL on a group whose leader may already be
                // reaped can at worst fail with ESRCH, which is ignored.
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
            #[cfg(windows)]
            {
                let mut tk = Command::new("taskkill");
                tk.args(["/T", "/F", "/PID", &child.id().to_string()]);
                no_window(&mut tk);
                let _ = tk.status();
            }
            let _ = child.kill();
            let _ = child.wait();
            let n = timeout.as_secs();
            return msg(if network {
                format!(
                    "Git got no answer for {n} seconds and was stopped. Check your connection and try again."
                )
            } else {
                format!("Git didn't finish in {n} seconds and was stopped.")
            });
        }
        std::thread::sleep(Duration::from_millis(poll_ms));
        poll_ms = (poll_ms * 2).min(15);
    };
    Ok(Out {
        ok: status.success(),
        stdout: so.join().unwrap_or_default(),
        stderr: se.join().unwrap_or_default(),
    })
}

/// Git's message, trimmed, with passwords and tokens hidden.
fn tidy(s: &str) -> String {
    let mut out = String::new();
    for line in s.trim().lines() {
        let line = mask_url_auth(line);
        let line = mask_query(&line);
        out.push_str(&mask_scp_auth(&line));
        out.push('\n');
    }
    let out = out.trim_end();
    match out.char_indices().nth(800) {
        Some((i, _)) => format!("{}…", &out[..i]),
        None => out.to_string(),
    }
}

/// `scheme://user:secret@host/x` → `scheme://***@host/x`.
fn mask_url_auth(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail.find(['/', ' ']).unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str("***");
                rest = &tail[at..];
            }
            None => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

/// Query parameters that commonly carry credentials.
fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("token")
        || k.contains("password")
        || k.contains("passwd")
        || k.contains("secret")
        || matches!(k.as_str(), "key" | "api_key" | "apikey" | "auth")
}

/// `https://h/x?token=abc&a=1` → `https://h/x?token=***&a=1`.
fn mask_query(line: &str) -> String {
    let Some(q) = line.find('?') else {
        return line.to_owned();
    };
    let (head, query) = line.split_at(q + 1);
    let mut out = String::from(head);
    for (i, part) in query.split('&').enumerate() {
        if i > 0 {
            out.push('&');
        }
        match part.split_once('=') {
            Some((k, _)) if is_secret_key(k) => {
                out.push_str(k);
                out.push_str("=***");
            }
            _ => out.push_str(part),
        }
    }
    out
}

/// `user:token@host:path` (scp-style remote) → `user:***@host:path`.
fn mask_scp_auth(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find('@') {
        // Userinfo never contains whitespace, and a '/' before the ':' means it is a path.
        let start = rest[..at]
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8());
        match rest[start..at].rfind(':') {
            Some(colon) if !rest[start..at].contains('/') => {
                out.push_str(&rest[..start + colon + 1]);
                out.push_str("***");
                rest = &rest[at..];
            }
            _ => {
                out.push_str(&rest[..at + 1]);
                rest = &rest[at + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn auth_failure(stderr: &str) -> bool {
    [
        "Authentication failed",
        "could not read Username",
        "could not read Password",
        "terminal prompts disabled",
        "Permission denied",
        "Invalid username or password",
        "Host key verification failed",
        "The requested URL returned error: 403",
        "The requested URL returned error: 401",
    ]
    .iter()
    .any(|m| stderr.contains(m))
}

/// A failed network command, verbatim but trimmed, with a hint when it was about signing in.
fn net_error(stderr: &str) -> Error {
    let mut m = tidy(stderr);
    if auth_failure(stderr) {
        m.push_str(
            "\n\nLemmata uses the system git and its saved credentials (the credential manager or your SSH keys). \
             Run `git push` or `git pull` once in a terminal in this folder to sign in, then try again.",
        );
    }
    Error::Msg(m)
}

struct Repo {
    git: PathBuf,
    top: PathBuf,
    /// The project folder inside the repository ("" when it is the top): status and staging stay in it.
    prefix: String,
    /// See `lemmata_env::git_guard`: the panel shows status and the log unasked. What the user
    /// asks for (stage, commit, pull) runs with the repository's own config, as in a terminal.
    guard: Vec<String>,
    git_dir: PathBuf,
}

#[derive(Clone, PartialEq, Eq)]
struct ConfigStamp {
    config: Option<(u64, std::time::SystemTime)>,
    worktree: Option<(u64, std::time::SystemTime)>,
    common: Option<(u64, std::time::SystemTime)>,
}

#[derive(Clone)]
struct CachedRepo {
    top: PathBuf,
    prefix: String,
    git_dir: PathBuf,
    guard: Vec<String>,
    config_stamp: ConfigStamp,
}

/// Stats a git config file and returns `None` if it is unreadable or contains an `[include` /
/// `[includeIf` directive whose external target could change without altering this file's stamp.
/// Returns `Some(None)` when the file does not exist and `Some(Some(stamp))` when cacheable.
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

/// Rejects branch/remote names that could be parsed as git flags or carry control characters.
fn valid_ref_arg(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && !name.chars().any(char::is_control)
}

impl Repo {
    fn open(root: &Path) -> Result<Repo> {
        static CACHE: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<PathBuf, CachedRepo>>,
        > = std::sync::OnceLock::new();
        let git = find_git().ok_or(Error::NoGit)?;
        let cache = CACHE.get_or_init(Default::default);
        if let Some(hit) = cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(root)
            .cloned()
            && hit.git_dir.exists()
            && config_stamp(&hit.git_dir).as_ref() == Some(&hit.config_stamp)
        {
            return Ok(Repo {
                git,
                top: hit.top,
                prefix: hit.prefix,
                guard: hit.guard,
                git_dir: hit.git_dir,
            });
        }
        let o = exec(
            &git,
            Some(root),
            &[
                "rev-parse",
                "--show-toplevel",
                "--show-prefix",
                "--absolute-git-dir",
            ],
            LOCAL,
        )?;
        if !o.ok {
            cache.lock().unwrap_or_else(|e| e.into_inner()).remove(root);
            return if o.stderr.contains("not a git repository") {
                Err(Error::NotARepo)
            } else {
                msg(tidy(&o.stderr))
            };
        }
        let mut lines = o.stdout.lines();
        let top = PathBuf::from(lines.next().unwrap_or_default().trim());
        let prefix = lines.next().unwrap_or_default().trim().to_string();
        let git_dir = PathBuf::from(lines.next().unwrap_or_default().trim());
        let Some(guard) = lemmata_env::git_guard(&git, &top) else {
            cache.lock().unwrap_or_else(|e| e.into_inner()).remove(root);
            return msg(
                "This repository's config names a filter Lemmata can't turn off, so the Git panel is off.",
            );
        };
        {
            let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(stamp) = config_stamp(&git_dir) {
                if map.len() > 32 {
                    map.clear();
                }
                map.insert(
                    root.to_path_buf(),
                    CachedRepo {
                        top: top.clone(),
                        prefix: prefix.clone(),
                        git_dir: git_dir.clone(),
                        guard: guard.clone(),
                        config_stamp: stamp,
                    },
                );
            } else {
                map.remove(root);
            }
        }
        Ok(Repo {
            git,
            top,
            prefix,
            guard,
            git_dir,
        })
    }

    /// Runs a read-only / automatic git command with `self.guard` disabling repo hooks, filters,
    /// diff drivers, pagers, and signatures.
    fn run_guarded(&self, args: &[&str], timeout: Duration) -> Result<Out> {
        self.run_guarded_opts(args, timeout, true)
    }

    /// [`Self::run_guarded`] with control over `GIT_LITERAL_PATHSPECS` (see `exec_with_opts`).
    fn run_guarded_opts(
        &self,
        args: &[&str],
        timeout: Duration,
        literal_pathspecs: bool,
    ) -> Result<Out> {
        let mut all: Vec<&str> = Vec::with_capacity(self.guard.len() + args.len());
        all.extend(self.guard.iter().map(String::as_str));
        all.extend(args);
        exec_with_opts(
            &self.git,
            Some(&self.top),
            &all,
            timeout,
            None,
            literal_pathspecs,
        )
    }

    /// Runs a user-initiated git command with the repository's own config (as in a terminal).
    fn run_user(&self, args: &[&str], timeout: Duration) -> Result<Out> {
        self.run_user_with_env(args, timeout, None)
    }

    /// Runs a user-initiated git command with optional auth environment variables.
    fn run_user_with_env(
        &self,
        args: &[&str],
        timeout: Duration,
        auth: Option<&GitAuthEnv>,
    ) -> Result<Out> {
        exec_with_env(&self.git, Some(&self.top), args, timeout, auth)
    }

    /// Guarded stdout on success; git's trimmed message otherwise.
    fn ok_guarded(&self, args: &[&str]) -> Result<String> {
        let o = self.run_guarded(args, LOCAL)?;
        if o.ok {
            Ok(o.stdout)
        } else {
            msg(tidy(&o.stderr))
        }
    }

    /// User-initiated stdout on success; git's trimmed message otherwise.
    fn ok_user(&self, args: &[&str]) -> Result<String> {
        let o = self.run_user(args, LOCAL)?;
        if o.ok {
            Ok(o.stdout)
        } else {
            msg(tidy(&o.stderr))
        }
    }

    fn status(&self) -> Result<Status> {
        let o = self.run_guarded(
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                // Not into nested repositories: their own config was never looked at.
                "--ignore-submodules=all",
                "--",
                // The whole repository when the project is its top.
                if self.prefix.is_empty() {
                    "."
                } else {
                    &self.prefix
                },
            ],
            LOCAL,
        )?;
        if !o.ok {
            return msg(tidy(&o.stderr));
        }
        let mut status = parse_status(&o.stdout);
        status.operation = self.in_progress().map(str::to_string);
        Ok(status)
    }

    fn in_progress(&self) -> Option<&'static str> {
        let gd = &self.git_dir;
        if gd.join("MERGE_HEAD").exists() {
            Some("merge")
        } else if gd.join("rebase-merge").exists() || gd.join("rebase-apply").exists() {
            Some("rebase")
        } else {
            None
        }
    }

    fn paths(&self, verb: &[&str], paths: &[String]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args: Vec<&str> = verb.to_vec();
        args.push("--");
        args.extend(paths.iter().map(String::as_str));
        // Guarded: staging/restoring must not run the repository's clean filters.
        self.ok_guarded(&args).map(|_| ())
    }
}

const NO_IDENTITY: &str = "Git doesn't know who you are yet, so it can't sign a commit. Run these two commands in a terminal, then try again:\n\n\
    git config --global user.name \"Your Name\"\n\
    git config --global user.email \"you@example.com\"";

fn check_identity(git: &Path, dir: &Path) -> Result<()> {
    // No guessing from the login and computer name: on a Mac that gives something like
    // you@Your-MacBook.local, which git accepts and GitHub or Overleaf can't link to anyone.
    let args = ["-c", "user.useConfigOnly=true", "var", "GIT_AUTHOR_IDENT"];
    let o = exec(git, Some(dir), &args, LOCAL)?;
    if o.ok { Ok(()) } else { msg(NO_IDENTITY) }
}

pub fn overview(root: &Path) -> Overview {
    match Repo::open(root).and_then(|r| r.status()) {
        Ok(s) => Overview::Repo(Box::new(s)),
        Err(Error::NoGit) => Overview::NoGit {
            message: Error::NoGit.to_string(),
        },
        Err(Error::NotARepo) => Overview::NotARepo,
        // A broken repository still gets a panel with the reason.
        Err(e) => Overview::NoGit {
            message: e.to_string(),
        },
    }
}

fn is_lemmata_dir_ignore(trimmed: &str) -> bool {
    matches!(
        trimmed,
        ".lemmata" | ".lemmata/" | "/.lemmata" | "/.lemmata/"
    )
}

fn is_lemmata_star_ignore(trimmed: &str) -> bool {
    matches!(trimmed, ".lemmata/*" | "/.lemmata/*")
}

fn is_comments_unignore(trimmed: &str) -> bool {
    matches!(
        trimmed,
        "!.lemmata/comments/"
            | "!.lemmata/comments"
            | "!/.lemmata/comments/"
            | "!/.lemmata/comments"
    )
}

/// Rewrites any `.lemmata/` ignore rule into `.lemmata/*` and ensures `!.lemmata/comments/`
/// appears after it. Returns `Some(updated)` only when the content actually changes.
fn rewrite_comments_unignored(content: &str, add_if_absent: bool) -> Option<String> {
    let eol = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut changed = false;
    for line in &mut lines {
        if is_lemmata_dir_ignore(line.trim()) {
            *line = ".lemmata/*".to_string();
            changed = true;
        }
    }
    let last_ignore = lines.iter().rposition(|l| is_lemmata_star_ignore(l.trim()));
    let last_unignore = lines.iter().rposition(|l| is_comments_unignore(l.trim()));
    match last_ignore {
        Some(ign_idx) => {
            if last_unignore.is_none_or(|unign_idx| unign_idx < ign_idx) {
                lines.push("!.lemmata/comments/".to_string());
                changed = true;
            }
        }
        None => {
            if add_if_absent && last_unignore.is_none() {
                lines.push(".lemmata/*".to_string());
                lines.push("!.lemmata/comments/".to_string());
                changed = true;
            }
        }
    }
    if !changed {
        return None;
    }
    let mut out = lines.join(eol);
    out.push_str(eol);
    Some(out)
}

/// Ensures `.lemmata/comments/` is not ignored by Git (`OV-10`).
///
/// Rewrites any `.lemmata/` directory ignore rule in `.gitignore` to `.lemmata/*` before adding
/// `!.lemmata/comments/` (since Git cannot re-include files beneath an excluded directory), and
/// updates `.git/info/exclude` as well if it contains a `.lemmata/` ignore rule.
///
/// Writes atomically via `lemmata_env::fs::write_atomic`. Returns `Ok(true)` if any ignore file
/// was created or modified, or `Ok(false)` when already configured.
pub fn ensure_comments_unignored(root: &Path) -> Result<bool> {
    let ignore = root.join(".gitignore");
    let existing = if ignore.exists() {
        lemmata_env::fs::read_to_string(&ignore)?
    } else {
        String::new()
    };
    let mut changed = false;
    if let Some(updated) = rewrite_comments_unignored(&existing, true) {
        lemmata_env::fs::write_atomic(&ignore, updated.as_bytes())?;
        changed = true;
    }
    // If `.git/info/exclude` also ignores `.lemmata/`, Git skips `.lemmata/` before checking
    // `.gitignore` negations, so rewrite it there too when present.
    let exclude = Repo::open(root)
        .ok()
        .map(|r| r.git_dir.join("info/exclude"))
        .or_else(|| {
            let p = root.join(".git/info/exclude");
            p.is_file().then_some(p)
        });
    if let Some(exclude_path) = exclude
        && exclude_path.is_file()
    {
        let excl_text = lemmata_env::fs::read_to_string(&exclude_path)?;
        if let Some(updated_excl) = rewrite_comments_unignored(&excl_text, false) {
            lemmata_env::fs::write_atomic(&exclude_path, updated_excl.as_bytes())?;
            changed = true;
        }
    }
    Ok(changed)
}

/// `git init` and a first commit of everything (with a small .gitignore for
/// Lemmata's own folder when the project has none).
pub fn init(root: &Path) -> Result<()> {
    let git = find_git().ok_or(Error::NoGit)?;
    check_identity(&git, root)?;
    let run = |args: &[&str]| -> Result<()> {
        let o = exec(&git, Some(root), args, LOCAL)?;
        if o.ok { Ok(()) } else { msg(tidy(&o.stderr)) }
    };
    run(&["init"])?;
    let ignore = root.join(".gitignore");
    if !ignore.exists() {
        lemmata_env::fs::write_atomic(&ignore, b".lemmata/*\n!.lemmata/comments/\n")?;
    } else {
        // The user's own .gitignore stays as it is; the build output and snapshots still stay out,
        // while `.lemmata/comments/` stays shareable when co-authors opt in.
        let exclude = root.join(".git/info/exclude");
        let text = lemmata_env::fs::read_to_string(&exclude).unwrap_or_default();
        if let Some(updated) = rewrite_comments_unignored(&text, true) {
            std::fs::create_dir_all(root.join(".git/info"))?;
            lemmata_env::fs::write_atomic(&exclude, updated.as_bytes())?;
        }
    }
    run(&["add", "-A"])?;
    run(&["commit", "-m", "Initial commit", "--allow-empty"])
}

pub fn stage(root: &Path, paths: &[String]) -> Result<()> {
    Repo::open(root)?.paths(&["add"], paths)
}

pub fn stage_all(root: &Path) -> Result<()> {
    let r = Repo::open(root)?;
    // Not `.`: the repository's top is where git runs, and only the project's folder is staged.
    let all = if r.prefix.is_empty() { "." } else { &r.prefix };
    // Guarded: `git add` would otherwise run the repository's clean filters.
    r.ok_guarded(&["add", "-A", "--", all]).map(|_| ())
}

/// Takes files out of the next commit; their contents stay as they are.
pub fn unstage(root: &Path, paths: &[String]) -> Result<()> {
    let r = Repo::open(root)?;
    if r.status()?.has_commits {
        r.paths(&["restore", "--staged"], paths)
    } else {
        r.paths(&["rm", "--cached", "-r", "-q"], paths)
    }
}

pub fn commit(root: &Path, message: &str) -> Result<()> {
    let r = Repo::open(root)?;
    if message.trim().is_empty() {
        return msg("Write a commit message first.");
    }
    if r.status()?.staged.is_empty() {
        return msg("Nothing is staged. Tick the files to include, or press Stage all.");
    }
    check_identity(&r.git, &r.top)?;
    let o = r.run_user(&["commit", "-m", message], LOCAL)?;
    if o.ok {
        Ok(())
    } else if o.stderr.contains("Please tell me who you are") || o.stderr.contains("empty ident") {
        msg(NO_IDENTITY)
    } else {
        msg(tidy(&format!("{}\n{}", o.stdout, o.stderr)))
    }
}

fn fetch_inner(root: &Path, auth: Option<&GitAuthEnv>) -> Result<String> {
    let r = Repo::open(root)?;
    let o = r.run_user_with_env(&["fetch"], NETWORK, auth)?;
    if o.ok {
        Ok("Fetched.".into())
    } else {
        Err(net_error(&o.stderr))
    }
}

pub fn fetch(root: &Path) -> Result<String> {
    fetch_inner(root, None)
}

pub fn fetch_with_auth(root: &Path, auth: &GitAuthEnv) -> Result<String> {
    fetch_inner(root, Some(auth))
}

/// How `pull_mode` reconciles diverged history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullMode {
    FfOnly,
    Merge,
    Rebase,
}

pub fn pull(root: &Path) -> Result<String> {
    pull_mode(root, PullMode::FfOnly)
}

fn pull_mode_inner(root: &Path, mode: PullMode, auth: Option<&GitAuthEnv>) -> Result<String> {
    let r = Repo::open(root)?;
    let flag = match mode {
        PullMode::FfOnly => "--ff-only",
        PullMode::Merge => "--no-rebase",
        PullMode::Rebase => "--rebase",
    };
    let o = r.run_user_with_env(&["pull", flag], NETWORK, auth)?;
    if o.ok {
        return Ok(tidy(&o.stdout));
    }
    let e = &o.stderr;
    if mode == PullMode::FfOnly
        && [
            "Not possible to fast-forward",
            "divergent branches",
            "have diverged",
        ]
        .iter()
        .any(|m| e.contains(m))
    {
        msg(
            "Your branch and the remote have both changed. Use Pull (merge) or Pull (rebase) to combine them.",
        )
    } else if e.contains("no tracking information") {
        msg(
            "This branch isn't linked to a remote branch yet. Push it first; that sets the link up.",
        )
    } else {
        let detail = if e.trim().is_empty() { &o.stdout } else { e };
        Err(net_error(detail))
    }
}

pub fn pull_mode(root: &Path, mode: PullMode) -> Result<String> {
    pull_mode_inner(root, mode, None)
}

pub fn pull_mode_with_auth(root: &Path, mode: PullMode, auth: &GitAuthEnv) -> Result<String> {
    pull_mode_inner(root, mode, Some(auth))
}

pub fn pull_ff_only_with_auth(root: &Path, auth: &GitAuthEnv) -> Result<String> {
    pull_mode_inner(root, PullMode::FfOnly, Some(auth))
}

pub fn pull_rebase_with_auth(root: &Path, auth: &GitAuthEnv) -> Result<String> {
    pull_mode_inner(root, PullMode::Rebase, Some(auth))
}

/// Aborts an in-progress merge or rebase, putting the working tree back cleanly.
pub fn abort(root: &Path) -> Result<String> {
    let r = Repo::open(root)?;
    match r.in_progress() {
        Some("merge") => {
            r.ok_user(&["merge", "--abort"])?;
            Ok("Merge aborted.".into())
        }
        Some("rebase") => {
            r.ok_user(&["rebase", "--abort"])?;
            Ok("Rebase aborted.".into())
        }
        _ => msg("No merge or rebase is in progress."),
    }
}

/// Finishes an in-progress merge or rebase once its conflicts are resolved and staged.
pub fn continue_op(root: &Path) -> Result<String> {
    let r = Repo::open(root)?;
    let Some(op) = r.in_progress() else {
        return msg("No merge or rebase is in progress.");
    };
    if !r.status()?.conflicted.is_empty() {
        return msg("Some files still have conflicts. Resolve them and stage them first.");
    }
    check_identity(&r.git, &r.top)?;
    // There is no terminal to edit the commit message in: keep the one git prepared.
    let no_editor = GitAuthEnv::new(vec![("GIT_EDITOR".into(), "true".into())]);
    let args: &[&str] = if op == "merge" {
        &["commit", "--no-edit"]
    } else {
        &["rebase", "--continue"]
    };
    let o = r.run_user_with_env(args, LOCAL, Some(&no_editor))?;
    if !o.ok {
        return msg(tidy(&format!("{}\n{}", o.stdout, o.stderr)));
    }
    Ok(if op == "merge" {
        "Merge finished.".into()
    } else {
        "Rebase finished.".into()
    })
}

/// Aborts an in-progress rebase, returning an error if no rebase is active.
pub fn rebase_abort(root: &Path) -> Result<String> {
    let r = Repo::open(root)?;
    if r.in_progress() != Some("rebase") {
        return msg("No rebase is in progress.");
    }
    r.ok_user(&["rebase", "--abort"])?;
    Ok("Rebase aborted.".into())
}

/// Aborts an in-progress merge, returning an error if no merge is active.
pub fn merge_abort(root: &Path) -> Result<String> {
    let r = Repo::open(root)?;
    if r.in_progress() != Some("merge") {
        return msg("No merge is in progress.");
    }
    r.ok_user(&["merge", "--abort"])?;
    Ok("Merge aborted.".into())
}

/// Remote-tracking branches (`origin/feature`, excluding `HEAD` pointers).
pub fn remote_branches(root: &Path) -> Result<Vec<String>> {
    let out = Repo::open(root)?.ok_guarded(&[
        "for-each-ref",
        "--format=%(refname:short)",
        "refs/remotes",
    ])?;
    Ok(out
        .lines()
        .filter(|l| !l.ends_with("/HEAD") && l.contains('/'))
        .map(str::to_string)
        .collect())
}

/// Creates a local tracking branch from a remote branch (e.g. `origin/feature`).
pub fn checkout_remote_branch(root: &Path, remote_branch: &str) -> Result<String> {
    if !valid_ref_arg(remote_branch) {
        return msg(format!("Invalid branch name: {remote_branch}."));
    }
    let local = remote_branch
        .split_once('/')
        .map_or(remote_branch, |(_, rest)| rest);
    if !valid_ref_arg(local) {
        return msg(format!("Invalid branch name: {local}."));
    }
    let r = Repo::open(root)?;
    if !remote_branches(root)?.iter().any(|b| b == remote_branch) {
        return msg(format!("There is no remote branch called {remote_branch}."));
    }
    if r.status()?.dirty() {
        return msg(
            "You have uncommitted changes. Commit or stash them first before switching branches.",
        );
    }
    if branches(root)?.iter().any(|b| b == local) {
        r.ok_user(&["switch", "--no-guess", "--end-of-options", local])?;
    } else {
        r.ok_user(&["switch", "--track", "--end-of-options", remote_branch])?;
    }
    Ok(local.to_string())
}

/// Deletes a merged local branch safely (`git branch -d`, never `-D`).
pub fn delete_branch(root: &Path, name: &str) -> Result<()> {
    let name = name.trim();
    if !valid_ref_arg(name) {
        return msg(format!("Invalid branch name: {name}."));
    }
    let r = Repo::open(root)?;
    if !branches(root)?.iter().any(|b| b == name) {
        return msg(format!("There is no branch called {name}."));
    }
    if r.status()?.branch.as_deref() == Some(name) {
        return msg("Switch to another branch before deleting the current one.");
    }
    r.ok_user(&["branch", "-d", "--", name]).map(|_| ())
}

fn validate_remote_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty()
        || name.starts_with('-')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return msg("Remote name can only contain letters, digits, -, _ and .");
    }
    Ok(name)
}

fn validate_remote_url(url: &str) -> Result<&str> {
    let url = url.trim();
    if url.is_empty()
        || url.starts_with('-')
        || url.contains("::")
        || url.chars().any(char::is_control)
    {
        return msg("Enter a valid remote URL.");
    }
    Ok(url)
}

/// Adds a named remote (e.g. `origin`).
pub fn add_remote(root: &Path, name: &str, url: &str) -> Result<()> {
    let r = Repo::open(root)?;
    let name = validate_remote_name(name)?;
    let url = validate_remote_url(url)?;
    r.ok_user(&["remote", "add", "--", name, url]).map(|_| ())
}

/// Updates the URL of an existing named remote (e.g. `origin`).
pub fn set_remote_url(root: &Path, name: &str, url: &str) -> Result<()> {
    let r = Repo::open(root)?;
    let name = validate_remote_name(name)?;
    let url = validate_remote_url(url)?;
    r.ok_user(&["remote", "set-url", "--", name, url])
        .map(|_| ())
}

/// Returns the configured URL for remote `name`, or `Ok(None)` if that remote doesn't exist.
pub fn remote_url(root: &Path, name: &str) -> Result<Option<String>> {
    let r = Repo::open(root)?;
    let name = validate_remote_name(name)?;
    let o = r.run_guarded(&["remote", "get-url", "--", name], LOCAL)?;
    if o.ok {
        Ok(Some(o.stdout.trim().to_string()))
    } else if o.stderr.contains("No such remote") {
        Ok(None)
    } else {
        msg(tidy(&o.stderr))
    }
}

/// Lists saved stashes (`stash@{0}: ...`).
pub fn stash_list(root: &Path) -> Result<Vec<String>> {
    let out = Repo::open(root)?.ok_guarded(&["stash", "list", "--format=%gd: %gs"])?;
    Ok(out.lines().map(str::to_string).collect())
}

/// Saves uncommitted changes into a stash entry.
pub fn stash_push(root: &Path, message: &str) -> Result<String> {
    let r = Repo::open(root)?;
    let args: Vec<&str> = if message.trim().is_empty() {
        vec!["stash", "push", "--include-untracked"]
    } else {
        vec!["stash", "push", "--include-untracked", "-m", message.trim()]
    };
    // Avoid `GIT_LITERAL_PATHSPECS=1` here: Git 2.56 breaks `stash push --include-untracked`
    // when literal pathspecs are forced globally, leaving untracked files on disk.
    // Guarded so the repository's filters/hooks don't run for a plain stash.
    let o = r.run_guarded_opts(&args, LOCAL, false)?;
    if o.ok {
        Ok(tidy(&o.stdout))
    } else {
        msg(tidy(&o.stderr))
    }
}

/// Reapplies and removes the most recent stash entry.
pub fn stash_pop(root: &Path) -> Result<String> {
    let r = Repo::open(root)?;
    let out = r.ok_guarded(&["stash", "pop"])?;
    Ok(tidy(&out))
}

/// Unified diff of unstaged or staged changes, optionally scoped to `path`.
pub fn diff(root: &Path, path: Option<&str>, staged: bool) -> Result<String> {
    let r = Repo::open(root)?;
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
    if staged {
        args.push("--cached");
    }
    if let Some(p) = path {
        args.push("--");
        args.push(p);
    } else if !r.prefix.is_empty() {
        args.push("--");
        args.push(&r.prefix);
    }
    r.ok_guarded(&args)
}

fn push_inner(root: &Path, auth: Option<&GitAuthEnv>) -> Result<String> {
    let r = Repo::open(root)?;
    let s = r.status()?;
    let Some(branch) = s.branch else {
        return msg("HEAD isn't on a branch. Switch to a branch before pushing.");
    };
    if !valid_ref_arg(&branch) {
        return msg(format!(
            "Refusing to push branch with unsafe name: {branch}."
        ));
    }
    let o = if s.upstream.is_some() {
        r.run_user_with_env(&["push"], NETWORK, auth)?
    } else {
        let remotes = r.ok_guarded(&["remote"])?;
        let mut names = remotes.lines();
        let Some(first) = names.next() else {
            return msg(
                "This repository has no remote yet. Add one in a terminal, for example:\n\ngit remote add origin <url>",
            );
        };
        let remote = if remotes.lines().any(|n| n == "origin") {
            "origin"
        } else {
            first
        };
        if !valid_ref_arg(remote) {
            return msg(format!(
                "Refusing to push to remote with unsafe name: {remote}."
            ));
        }
        let refspec = format!("refs/heads/{branch}");
        r.run_user_with_env(&["push", "-u", remote, "--", &refspec], NETWORK, auth)?
    };
    if o.ok {
        Ok("Pushed.".into())
    } else if o.stderr.contains("non-fast-forward") || o.stderr.contains("fetch first") {
        msg("The remote has commits you don't have. Pull first, then push again.")
    } else {
        Err(net_error(&o.stderr))
    }
}

/// The first push of a branch sets its upstream (`-u`).
pub fn push(root: &Path) -> Result<String> {
    push_inner(root, None)
}

/// Like [`push`], passing caller-supplied auth environment variables (such as `GIT_ASKPASS`).
pub fn push_with_auth(root: &Path, auth: &GitAuthEnv) -> Result<String> {
    push_inner(root, Some(auth))
}

pub fn branches(root: &Path) -> Result<Vec<String>> {
    let out = Repo::open(root)?.ok_guarded(&[
        "for-each-ref",
        "--format=%(refname:short)",
        "refs/heads",
    ])?;
    Ok(out.lines().map(str::to_string).collect())
}

pub fn switch_branch(root: &Path, name: &str) -> Result<()> {
    if !valid_ref_arg(name) {
        return msg(format!("Invalid branch name: {name}."));
    }
    let r = Repo::open(root)?;
    if !branches(root)?.iter().any(|b| b == name) {
        return msg(format!("There is no branch called {name}."));
    }
    if r.status()?.dirty() {
        return msg(
            "You have uncommitted changes. Commit them first, so switching branches can't mix up or lose your work.",
        );
    }
    r.ok_user(&["switch", "--no-guess", "--end-of-options", name])
        .map(|_| ())
}

/// A new branch at HEAD, which becomes the current one. Uncommitted work comes along unchanged.
pub fn create_branch(root: &Path, name: &str) -> Result<()> {
    let r = Repo::open(root)?;
    let name = name.trim();
    let valid = valid_ref_arg(name)
        && r.run_guarded(&["check-ref-format", "--branch", name], LOCAL)?
            .ok;
    if !valid {
        return msg(format!(
            "\"{name}\" can't be a branch name. Use letters, digits, - and /, without spaces."
        ));
    }
    if branches(root)?.iter().any(|b| b == name) {
        return msg(format!("A branch called {name} already exists."));
    }
    r.ok_user(&["switch", "-c", name, "--end-of-options"])
        .map(|_| ())
}

/// git's relative date, with "0 seconds ago" and the like read as "just now".
fn humane_age(ar: &str) -> String {
    if ar.ends_with(" seconds ago") || ar.ends_with(" second ago") {
        "just now".into()
    } else {
        ar.into()
    }
}

/// The last 50 commits of the current branch.
pub fn log(root: &Path) -> Result<Vec<Commit>> {
    let r = Repo::open(root)?;
    let o = r.run_guarded(
        &["log", "-50", "--format=%h%x1f%s%x1f%an%x1f%ar%x1e"],
        LOCAL,
    )?;
    if !o.ok {
        if o.stderr.contains("does not have any commits yet")
            || o.stderr.contains("ambiguous argument 'HEAD'")
        {
            return Ok(Vec::new());
        }
        return msg(tidy(&o.stderr));
    }
    Ok(o.stdout
        .split('\x1e')
        .filter_map(|rec| {
            let mut f = rec.trim_start_matches('\n').split('\x1f');
            Some(Commit {
                hash: f.next().filter(|h| !h.is_empty())?.into(),
                subject: f.next()?.into(),
                author: f.next()?.into(),
                date: humane_age(f.next()?),
            })
        })
        .collect())
}

/// The folder name git would pick for a URL: `https://git.overleaf.com/abc123` gives `abc123`.
pub fn repo_name(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    let u = u.strip_suffix(".git").unwrap_or(u);
    let name = u.rsplit(['/', ':', '\\']).next().unwrap_or("");
    if name.is_empty() {
        "repository".into()
    } else {
        name.into()
    }
}

fn is_overleaf_project_id(id: &str) -> bool {
    id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Normalizes an Overleaf browser or Git bridge URL into `https://git.overleaf.com/<24-hex-id>` (`OV-5`).
///
/// Accepts:
/// - `https://www.overleaf.com/project/<24-hex>` (also `http://`, without `www.`, or without scheme)
/// - `https://git.overleaf.com/<24-hex>` (also `http://`, without scheme, or with `.git` suffix)
///
/// Rejects URLs containing embedded `@` credentials, non-Overleaf hosts, or malformed project IDs.
pub fn normalize_overleaf_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains("::")
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return msg(
            "Enter an Overleaf project URL, such as https://www.overleaf.com/project/<id>.",
        );
    }
    if trimmed.contains('@') {
        return msg(
            "Do not embed credentials or tokens in the Overleaf URL. Lemmata stores your Overleaf token securely.",
        );
    }
    let rest = if let Some((scheme, after)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return msg("Overleaf URLs must use https:// (or omit the scheme).");
        }
        after
    } else {
        if trimmed
            .split_once('/')
            .is_some_and(|(host, _)| host.contains(':'))
            || (!trimmed.contains('/') && trimmed.contains(':'))
        {
            return msg("Enter an Overleaf project URL without a custom scheme or port.");
        }
        trimmed
    };
    let Some((host, path)) = rest.split_once('/') else {
        return msg("Overleaf URL must include a 24-character project ID.");
    };
    let host_lower = host.to_ascii_lowercase();
    let path_clean = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    let id = match host_lower.as_str() {
        "overleaf.com" | "www.overleaf.com" => {
            let Some(id) = path_clean.strip_prefix("project/") else {
                return msg(
                    "Overleaf project URLs must have the form https://www.overleaf.com/project/<24-hex-id>.",
                );
            };
            id
        }
        "git.overleaf.com" => path_clean.strip_suffix(".git").unwrap_or(path_clean),
        _ => {
            return msg(
                "Not an Overleaf URL. Expected overleaf.com/project/<id> or git.overleaf.com/<id>.",
            );
        }
    };
    if !is_overleaf_project_id(id) {
        return msg("Overleaf project ID must be exactly 24 hexadecimal characters.");
    }
    Ok(format!("https://git.overleaf.com/{id}"))
}

fn valid_tree_rev(rev: &str) -> bool {
    !rev.is_empty()
        && !rev.starts_with('-')
        && !rev.chars().any(|c| c.is_control() || c.is_whitespace())
        && !rev.contains("..")
        && !rev.contains(':')
}

fn is_lfs_pointer(size: u64, prefix: &[u8]) -> bool {
    if size > LFS_POINTER_MAX_BYTES {
        return false;
    }
    let Ok(text) = std::str::from_utf8(prefix) else {
        return false;
    };
    text.lines().next() == Some(LFS_POINTER_HEADER)
}

fn reset_dir(dest: &Path) -> std::io::Result<()> {
    if let Ok(meta) = dest.symlink_metadata() {
        if meta.file_type().is_symlink() || meta.is_file() {
            std::fs::remove_file(dest)?;
        } else {
            std::fs::remove_dir_all(dest)?;
        }
    }
    std::fs::create_dir_all(dest)
}

fn extract_tree_with_limits(
    root: &Path,
    rev: &str,
    dest: &Path,
    max_file_bytes: u64,
    max_total_bytes: u64,
) -> Result<ExtractedTree> {
    if !valid_tree_rev(rev) {
        return msg(format!("Invalid Git revision: {rev}."));
    }
    let r = Repo::open(root)?;
    let tree_spec = format!("{rev}^{{tree}}");
    let resolved = r.run_guarded(
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &tree_spec,
        ],
        LOCAL,
    )?;
    if !resolved.ok {
        let detail = tidy(&resolved.stderr);
        return msg(if detail.is_empty() {
            format!("Unknown Git revision: {rev}.")
        } else {
            detail
        });
    }
    let tree_oid = resolved.stdout.trim();
    if !(40..=64).contains(&tree_oid.len()) || !tree_oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return msg(format!("Could not resolve Git tree for {rev}."));
    }

    // List files relative to `root` (project folder), even when `root` is nested inside `r.top`.
    let mut ls_args: Vec<&str> = Vec::with_capacity(r.guard.len() + 6);
    ls_args.extend(r.guard.iter().map(String::as_str));
    ls_args.extend(["ls-tree", "-r", "-z", tree_oid, "--", "."]);
    let listed = exec(&r.git, Some(root), &ls_args, LOCAL)?;
    if !listed.ok {
        return msg(tidy(&listed.stderr));
    }

    let mut entries: Vec<(String, String, PathBuf)> = Vec::new();
    for record in listed.stdout.split('\0').filter(|s| !s.is_empty()) {
        let Some((meta, path)) = record.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let (Some(mode), Some(obj_type), Some(oid)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        // Skip symlinks (`120000`), submodules (`160000`), and any non-blob entries.
        if mode == "120000" || mode == "160000" || obj_type != "blob" {
            continue;
        }
        if !(40..=64).contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some(rel) = lemmata_env::fs::inside_rel(path) else {
            continue;
        };
        entries.push((oid.to_string(), path.to_string(), rel));
    }

    reset_dir(dest)?;
    if entries.is_empty() {
        return Ok(ExtractedTree::default());
    }

    // Stream all blobs through a single `git cat-file --batch` subprocess (`BUG-138` part 2).
    let mut c = Command::new(&r.git);
    c.arg("-C")
        .arg(&r.top)
        .args(&r.guard)
        .args(["cat-file", "--batch"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_window(&mut c);
    lemmata_env::proc::isolate(&mut c);
    let mut child = c.spawn()?;
    let mut tree_guard = lemmata_env::proc::TreeGuard::attach(&child);

    let oids: Vec<String> = entries.iter().map(|(oid, _, _)| oid.clone()).collect();
    let stdin = child.stdin.take().unwrap();
    let writer_handle = std::thread::spawn(move || {
        let mut w = BufWriter::new(stdin);
        for oid in oids {
            if w.write_all(oid.as_bytes()).is_err() || w.write_all(b"\n").is_err() {
                break;
            }
        }
        let _ = w.flush();
    });

    let stderr = child.stderr.take().unwrap();
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.take(64 * 1024).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    let stdout = child.stdout.take().unwrap();
    let stream_result: Result<ExtractedTree> = (|| {
        let mut reader = BufReader::new(stdout);
        let mut header = String::new();
        let mut total_bytes: u64 = 0;
        let mut lfs_pointers = Vec::new();
        let mut files = 0usize;
        let mut chunk = [0u8; 32 * 1024];
        let mut lfs_prefix = Vec::with_capacity(LFS_POINTER_MAX_BYTES as usize);

        for (oid, raw_path, rel) in &entries {
            header.clear();
            let n = reader.read_line(&mut header)?;
            if n == 0 {
                return msg(format!(
                    "git cat-file --batch ended unexpectedly while reading {raw_path}."
                ));
            }
            let trimmed = header.trim_end_matches(['\r', '\n']);
            let mut fields = trimmed.split(' ');
            let (Some(resp_oid), Some(resp_type), Some(size_str), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return msg(format!(
                    "git cat-file --batch could not read {raw_path}: {trimmed}"
                ));
            };
            if resp_oid != oid || resp_type != "blob" {
                return msg(format!("Unexpected git object for {raw_path}: {trimmed}"));
            }
            let size: u64 = size_str
                .parse()
                .map_err(|_| Error::Msg(format!("Invalid blob size for {raw_path}: {size_str}")))?;
            if size > max_file_bytes {
                return msg(format!(
                    "File {raw_path} in {rev} exceeds the {max_file_bytes}-byte extraction limit ({size} bytes)."
                ));
            }
            let Some(next_total) = total_bytes
                .checked_add(size)
                .filter(|&t| t <= max_total_bytes)
            else {
                return msg(format!(
                    "Extracted tree for {rev} exceeds the {max_total_bytes}-byte total extraction limit."
                ));
            };
            total_bytes = next_total;

            let to = dest.join(rel);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = BufWriter::new(std::fs::File::create(&to)?);
            let mut remaining = size;
            lfs_prefix.clear();
            while remaining > 0 {
                let want = (remaining as usize).min(chunk.len());
                let got = reader.read(&mut chunk[..want])?;
                if got == 0 {
                    return msg(format!(
                        "git cat-file --batch truncated blob for {raw_path}."
                    ));
                }
                out.write_all(&chunk[..got])?;
                if size <= LFS_POINTER_MAX_BYTES
                    && lfs_prefix.len() < LFS_POINTER_MAX_BYTES as usize
                {
                    let take = got.min(LFS_POINTER_MAX_BYTES as usize - lfs_prefix.len());
                    lfs_prefix.extend_from_slice(&chunk[..take]);
                }
                remaining -= got as u64;
            }
            out.flush()?;

            let mut sep = [0u8; 1];
            reader.read_exact(&mut sep)?;
            if sep[0] != b'\n' {
                return msg("Malformed git cat-file --batch output (missing record separator).");
            }
            if is_lfs_pointer(size, &lfs_prefix) {
                lfs_pointers.push(raw_path.clone());
            }
            files += 1;
        }
        Ok(ExtractedTree {
            files,
            lfs_pointers,
        })
    })();

    match stream_result {
        Ok(extracted) => {
            let _ = writer_handle.join();
            let status = child.wait()?;
            tree_guard.disarm();
            let stderr_text = stderr_handle.join().unwrap_or_default();
            if !status.success() {
                let _ = std::fs::remove_dir_all(dest);
                return msg(tidy(&stderr_text));
            }
            Ok(extracted)
        }
        Err(err) => {
            tree_guard.kill_child(&mut child, Duration::from_millis(200));
            let _ = writer_handle.join();
            let _ = stderr_handle.join();
            let _ = std::fs::remove_dir_all(dest);
            Err(err)
        }
    }
}

/// Extracts all regular files from Git revision `rev` under `root` into `dest` (emptied first)
/// using `git_guard` and a single `git cat-file --batch` stream (`OV-3`, `BUG-138` part 2).
///
/// Skips symlinks (`120000`), submodules (`160000`), and invalid paths; enforces per-file
/// (`16 MiB`) and total (`128 MiB`) extraction caps; and reports any Git LFS pointer files.
pub fn extract_tree(root: &Path, rev: &str, dest: &Path) -> Result<ExtractedTree> {
    extract_tree_with_limits(
        root,
        rev,
        dest,
        MAX_EXTRACT_FILE_BYTES,
        MAX_EXTRACT_TOTAL_BYTES,
    )
}

fn clone_inner(url: &str, parent: &Path, name: &str, auth: Option<&GitAuthEnv>) -> Result<PathBuf> {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') || url.contains("::") {
        return msg(
            "Enter the repository's URL, such as https://github.com/you/thesis.git or git@github.com:you/thesis.git.",
        );
    }
    let git = find_git().ok_or(Error::NoGit)?;
    let name = if name.trim().is_empty() {
        repo_name(url)
    } else {
        name.trim().to_string()
    };
    if name.contains(['/', '\\'])
        || (cfg!(windows) && name.contains(':'))
        || name.chars().any(char::is_control)
        || name == ".."
        || name == "."
    {
        return msg("The folder name can't contain slashes.");
    }
    if !parent.is_dir() {
        return msg(format!("{} isn't a folder.", parent.display()));
    }
    let target = parent.join(&name);
    if target.symlink_metadata().is_ok() {
        return msg(format!(
            "{} already exists. Pick another folder name.",
            target.display()
        ));
    }
    let clone_args: [&OsStr; 4] = [
        OsStr::new("clone"),
        OsStr::new("--"),
        OsStr::new(url),
        target.as_os_str(),
    ];
    let o = exec_with_env(&git, None, &clone_args, CLONE, auth);
    let failure = match o {
        Ok(o) if o.ok => return Ok(target),
        Ok(o) => net_error(&o.stderr),
        Err(e) => e,
    };
    // The folder didn't exist before, so a half-finished clone is ours to remove.
    let _ = std::fs::remove_dir_all(&target);
    Err(failure)
}

/// Clones `url` into `parent/name` (the name comes from the URL when empty) and returns that folder.
pub fn clone(url: &str, parent: &Path, name: &str) -> Result<PathBuf> {
    clone_inner(url, parent, name, None)
}

/// Like [`clone`], passing caller-supplied auth environment variables (such as `GIT_ASKPASS`).
pub fn clone_with_auth(url: &str, parent: &Path, name: &str, auth: &GitAuthEnv) -> Result<PathBuf> {
    clone_inner(url, parent, name, Some(auth))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod security_tests {
    use super::*;

    fn raw_git(dir: &Path, args: &[&str]) -> Out {
        exec(
            &find_git().expect("git"),
            Some(dir),
            args,
            Duration::from_secs(30),
        )
        .unwrap()
    }

    fn init_repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        assert!(raw_git(d.path(), &["init", "-q", "-b", "main"]).ok);
        assert!(raw_git(d.path(), &["config", "user.name", "Test"]).ok);
        assert!(raw_git(d.path(), &["config", "user.email", "t@example.com"]).ok);
        assert!(raw_git(d.path(), &["config", "commit.gpgsign", "false"]).ok);
        assert!(raw_git(d.path(), &["config", "core.autocrlf", "false"]).ok);
        std::fs::write(d.path().join("a.tex"), "hello\n").unwrap();
        assert!(raw_git(d.path(), &["add", "a.tex"]).ok);
        assert!(raw_git(d.path(), &["commit", "-q", "-m", "init"]).ok);
        d
    }

    #[test]
    fn rejects_option_like_and_control_branch_and_remote_names() {
        let d = init_repo();
        let remote = tempfile::tempdir().unwrap();
        assert!(raw_git(remote.path(), &["init", "-q", "--bare", "-b", "main"]).ok);
        assert!(
            raw_git(
                d.path(),
                &["remote", "add", "origin", &remote.path().to_string_lossy()]
            )
            .ok
        );
        // Push main first, then force-create a branch named `--force` via plumbing.
        push(d.path()).unwrap();
        let head = raw_git(d.path(), &["rev-parse", "HEAD"]).stdout;
        let head = head.trim();
        assert!(raw_git(d.path(), &["update-ref", "refs/heads/--force", head]).ok);
        assert!(raw_git(d.path(), &["update-ref", "refs/heads/-D", head]).ok);

        assert!(switch_branch(d.path(), "--force").is_err());
        assert!(switch_branch(d.path(), "main\n--force").is_err());
        assert!(delete_branch(d.path(), "-D").is_err());
        assert!(delete_branch(d.path(), "--force").is_err());
        assert!(checkout_remote_branch(d.path(), "--track").is_err());
        assert!(checkout_remote_branch(d.path(), "origin/--force").is_err());
        assert!(checkout_remote_branch(d.path(), "origin/bad\x1bname").is_err());

        // Even if HEAD is pointing directly at a branch named `--force`, push refuses it.
        assert!(raw_git(d.path(), &["symbolic-ref", "HEAD", "refs/heads/--force"]).ok);
        assert!(push(d.path()).is_err());

        // Normal branches still switch and delete safely.
        assert!(raw_git(d.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]).ok);
        create_branch(d.path(), "feature").unwrap();
        switch_branch(d.path(), "main").unwrap();
        delete_branch(d.path(), "feature").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn stash_list_runs_with_git_guard() {
        let d = init_repo();
        std::fs::write(d.path().join("a.tex"), "modified\n").unwrap();
        stash_push(d.path(), "wip").unwrap();
        let marker = d.path().join("gpg-ran");
        let cmd = format!("sh -c 'touch {}'; false", marker.display());
        assert!(raw_git(d.path(), &["config", "log.showSignature", "true"]).ok);
        assert!(raw_git(d.path(), &["config", "gpg.program", &cmd]).ok);

        let list = stash_list(d.path()).unwrap();
        assert_eq!(list.len(), 1);
        assert!(!marker.exists(), "stash_list executed gpg.program");
    }

    #[test]
    fn stash_push_and_pop_handle_mixed_dirty_and_untracked_files() {
        let d = init_repo();
        let root = d.path();
        std::fs::write(root.join("a.tex"), "modified tracked\n").unwrap();
        std::fs::write(root.join("notes.tex"), "new untracked\n").unwrap();

        stash_push(root, "mixed wip").unwrap();
        assert!(
            !root.join("notes.tex").exists(),
            "untracked file must be removed from worktree when stashed"
        );
        let st = match overview(root) {
            Overview::Repo(s) => *s,
            other => panic!("expected repo overview, got {other:?}"),
        };
        assert!(
            !st.dirty(),
            "expected clean worktree after stash_push, got {st:?}"
        );
        assert!(st.untracked.is_empty());

        stash_pop(root).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.tex"))
                .unwrap()
                .replace("\r\n", "\n"),
            "modified tracked\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("notes.tex"))
                .unwrap()
                .replace("\r\n", "\n"),
            "new untracked\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn clone_rejects_dangling_symlink_and_handles_non_utf8_parent() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let remote = init_repo();
        let parent = tempfile::tempdir().unwrap();
        let dangling = parent.path().join("dangling");
        std::os::unix::fs::symlink(parent.path().join("nowhere"), &dangling).unwrap();
        let err = clone(&remote.path().to_string_lossy(), parent.path(), "dangling")
            .unwrap_err()
            .to_string();
        assert!(err.contains("already exists"), "{err}");
        assert!(dangling.symlink_metadata().is_ok());

        let non_utf8_dir = parent
            .path()
            .join(OsString::from_vec(b"dir-\xff-test".to_vec()));
        // Filesystems such as macOS APFS reject non-UTF-8 directory names with EILSEQ.
        if std::fs::create_dir(&non_utf8_dir).is_ok() {
            let cloned = clone(&remote.path().to_string_lossy(), &non_utf8_dir, "repo").unwrap();
            assert!(cloned.join("a.tex").is_file());
        }
    }

    #[cfg(unix)]
    #[test]
    fn repo_open_cache_tracks_worktree_config_and_bypasses_includes() {
        let d = init_repo();
        let root = d.path();
        // Prime cache.
        assert!(matches!(overview(root), Overview::Repo(_)));

        // Enable worktreeConfig and add a malicious filter in config.worktree after caching.
        let marker = root.join("wt-filter-ran");
        let cmd = format!("sh -c 'touch {}'; cat", marker.display());
        assert!(raw_git(root, &["config", "extensions.worktreeConfig", "true"]).ok);
        std::fs::write(
            root.join(".git/config.worktree"),
            format!("[filter \"wt\"]\n\tclean = {cmd}\n\trequired = true\n"),
        )
        .unwrap();
        std::fs::write(root.join(".gitattributes"), "*.tex filter=wt\n").unwrap();
        std::fs::write(root.join("a.tex"), "changed-1\n").unwrap();

        assert!(matches!(overview(root), Overview::Repo(_)));
        assert!(!marker.exists(), "worktree filter ran via stale Repo cache");

        // Now test `[include]`: cache must be bypassed so changes to the included file are seen.
        let d2 = init_repo();
        let root2 = d2.path();
        let inc = root2.join("extra.gitconfig");
        std::fs::write(&inc, "# empty\n").unwrap();
        assert!(raw_git(root2, &["config", "include.path", &inc.to_string_lossy()]).ok);
        assert!(matches!(overview(root2), Overview::Repo(_)));

        let marker2 = root2.join("inc-filter-ran");
        let cmd2 = format!("sh -c 'touch {}'; cat", marker2.display());
        std::fs::write(
            &inc,
            format!("[filter \"inc\"]\n\tclean = {cmd2}\n\trequired = true\n"),
        )
        .unwrap();
        std::fs::write(root2.join(".gitattributes"), "*.tex filter=inc\n").unwrap();
        std::fs::write(root2.join("a.tex"), "changed-2\n").unwrap();

        assert!(matches!(overview(root2), Overview::Repo(_)));
        assert!(
            !marker2.exists(),
            "included config filter ran because Repo::open cached [include]"
        );
    }

    #[test]
    fn find_git_cache_does_not_latch_none() {
        // BUG-137: a `None` result must not be cached permanently, while `Some(path)` is cached.
        let cache = std::sync::OnceLock::new();
        assert_eq!(probe_git_with(&cache, || None), None);
        assert_eq!(probe_git_with(&cache, || None), None);
        let found = PathBuf::from("/usr/bin/git");
        assert_eq!(
            probe_git_with(&cache, || Some(found.clone())),
            Some(found.clone())
        );
        // Once cached, subsequent calls return the cached path without calling the finder.
        assert_eq!(
            probe_git_with(&cache, || Some(PathBuf::from("/other/git"))),
            Some(found)
        );
    }

    #[test]
    fn extract_tree_streams_blobs_skips_symlinks_submodules_and_detects_lfs() {
        let d = init_repo();
        let root = d.path();

        // Add nested files, an empty file, a UTF-8 filename, and a Git LFS pointer stub.
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::fs::write(root.join("chapters/one.tex"), "chapter one\n").unwrap();
        std::fs::write(root.join("empty.tex"), "").unwrap();
        std::fs::write(root.join("Einführung.tex"), "Grüße\n").unwrap();
        let lfs_body = "version https://git-lfs.github.com/spec/v1\n\
                        oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n\
                        size 12345\n";
        std::fs::write(root.join("fig.png"), lfs_body).unwrap();

        // Add a nested git repository (`160000` gitlink / submodule).
        let sub = root.join("nested_sub");
        std::fs::create_dir(&sub).unwrap();
        assert!(raw_git(&sub, &["init", "-q", "-b", "main"]).ok);
        assert!(raw_git(&sub, &["config", "user.name", "Test"]).ok);
        assert!(raw_git(&sub, &["config", "user.email", "t@example.com"]).ok);
        assert!(raw_git(&sub, &["config", "commit.gpgsign", "false"]).ok);
        std::fs::write(sub.join("sub.tex"), "nested\n").unwrap();
        assert!(raw_git(&sub, &["add", "."]).ok);
        assert!(raw_git(&sub, &["commit", "-q", "-m", "sub"]).ok);

        // Add a `120000` symlink pointing outside the repo.
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", root.join("evil-link.tex")).unwrap();

        assert!(raw_git(root, &["add", "."]).ok);
        assert!(raw_git(root, &["commit", "-q", "-m", "rich tree"]).ok);
        assert!(raw_git(root, &["tag", "v1"]).ok);

        // Modify working tree and commit v2 so we verify extracting an older revision (`v1` / `HEAD~1`).
        std::fs::write(root.join("a.tex"), "v2 content\n").unwrap();
        std::fs::write(root.join("only-v2.tex"), "later\n").unwrap();
        assert!(raw_git(root, &["add", "."]).ok);
        assert!(raw_git(root, &["commit", "-q", "-m", "v2"]).ok);

        let dest_holder = tempfile::tempdir().unwrap();
        let dest = dest_holder.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("stale.tex"), "remove me").unwrap();

        let extracted = extract_tree(root, "v1", &dest).unwrap();
        assert_eq!(extracted.files, 5);
        assert_eq!(extracted.lfs_pointers, vec!["fig.png".to_string()]);
        assert_eq!(
            std::fs::read_to_string(dest.join("a.tex")).unwrap(),
            "hello\n"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("chapters/one.tex")).unwrap(),
            "chapter one\n"
        );
        assert_eq!(std::fs::read_to_string(dest.join("empty.tex")).unwrap(), "");
        assert_eq!(
            std::fs::read_to_string(dest.join("Einführung.tex")).unwrap(),
            "Grüße\n"
        );
        assert!(!dest.join("stale.tex").exists());
        assert!(!dest.join("only-v2.tex").exists());
        assert!(!dest.join("nested_sub").exists());
        assert!(!dest.join("evil-link.tex").exists());

        // Subfolder project extracts only files under that subfolder with project-relative paths.
        let sub_dest = dest_holder.path().join("sub-out");
        let sub_extracted = extract_tree(&root.join("chapters"), "HEAD~1", &sub_dest).unwrap();
        assert_eq!(sub_extracted.files, 1);
        assert!(sub_extracted.lfs_pointers.is_empty());
        assert_eq!(
            std::fs::read_to_string(sub_dest.join("one.tex")).unwrap(),
            "chapter one\n"
        );
        assert!(!sub_dest.join("a.tex").exists());
    }

    #[test]
    fn extract_tree_rejects_bad_revs_and_enforces_byte_caps() {
        let d = init_repo();
        let root = d.path();
        std::fs::write(root.join("big.tex"), "x".repeat(200)).unwrap();
        std::fs::write(root.join("b.tex"), "y".repeat(120)).unwrap();
        assert!(raw_git(root, &["add", "."]).ok);
        assert!(raw_git(root, &["commit", "-q", "-m", "sized"]).ok);

        let dest_holder = tempfile::tempdir().unwrap();
        let dest = dest_holder.path().join("keep");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("marker.tex"), "untouched").unwrap();

        for bad in [
            "",
            "-p",
            "--all",
            "HEAD..main",
            "HEAD:a.tex",
            "HEAD\nfoo",
            "HEAD bar",
            "no-such-rev",
        ] {
            assert!(extract_tree(root, bad, &dest).is_err(), "rev={bad:?}");
        }
        // Failed revision validation must not clobber existing `dest`.
        assert!(dest.join("marker.tex").is_file());

        // Per-file cap exceeded -> error and partial extraction cleaned up.
        let cap_dest = dest_holder.path().join("file-cap");
        let err = extract_tree_with_limits(root, "HEAD", &cap_dest, 150, 1024)
            .unwrap_err()
            .to_string();
        assert!(err.contains("extraction limit"), "{err}");
        assert!(!cap_dest.exists());

        // Total cap exceeded (each file <= 250, sum > 260) -> error and cleanup.
        let total_dest = dest_holder.path().join("total-cap");
        let err = extract_tree_with_limits(root, "HEAD", &total_dest, 250, 260)
            .unwrap_err()
            .to_string();
        assert!(err.contains("total extraction limit"), "{err}");
        assert!(!total_dest.exists());
    }

    #[cfg(unix)]
    #[test]
    fn extract_tree_runs_with_git_guard() {
        let d = init_repo();
        let root = d.path();
        let marker = root.join("extract-filter-ran");
        let cmd = format!("sh -c 'touch {}'; cat", marker.display());
        assert!(raw_git(root, &["config", "filter.evil.smudge", &cmd]).ok);
        assert!(raw_git(root, &["config", "filter.evil.clean", &cmd]).ok);
        assert!(raw_git(root, &["config", "core.fsmonitor", &cmd]).ok);
        std::fs::write(root.join(".gitattributes"), "*.tex filter=evil\n").unwrap();

        let dest = tempfile::tempdir().unwrap();
        let extracted = extract_tree(root, "HEAD", &dest.path().join("out")).unwrap();
        assert_eq!(extracted.files, 1);
        assert!(
            !marker.exists(),
            "extract_tree executed repository filter/fsmonitor"
        );
    }

    #[test]
    fn normalize_overleaf_url_handles_valid_forms_and_rejects_credentials() {
        let id = "64f0c1a2b3c4d5e6f7a8b9c0";
        let expected = format!("https://git.overleaf.com/{id}");

        for valid in [
            format!("https://www.overleaf.com/project/{id}"),
            format!("https://www.overleaf.com/project/{id}/"),
            format!("https://overleaf.com/project/{id}"),
            format!("http://www.overleaf.com/project/{id}"),
            format!("overleaf.com/project/{id}"),
            format!("www.overleaf.com/project/{id}?tab=files#sec"),
            format!("https://git.overleaf.com/{id}"),
            format!("https://git.overleaf.com/{id}/"),
            format!("https://git.overleaf.com/{id}.git"),
            format!("http://git.overleaf.com/{id}"),
            format!("git.overleaf.com/{id}"),
            format!("  HTTPS://WWW.OVERLEAF.COM/project/{id}  "),
        ] {
            assert_eq!(
                normalize_overleaf_url(&valid).unwrap(),
                expected,
                "valid={valid:?}"
            );
        }

        for with_creds in [
            format!("https://git:olp_secret@git.overleaf.com/{id}"),
            format!("https://user@www.overleaf.com/project/{id}"),
            format!("git@git.overleaf.com:{id}"),
            format!("https://www.overleaf.com/project/{id}?token=a@b"),
        ] {
            let err = normalize_overleaf_url(&with_creds).unwrap_err().to_string();
            assert!(
                err.contains("credentials") || err.contains("token"),
                "with_creds={with_creds:?}: {err}"
            );
        }

        for bad in [
            "",
            "-u",
            "ext::sh -c x",
            "https://github.com/user/repo",
            &format!("https://overleaf.com.evil.com/project/{id}"),
            &format!("https://evil.com/project/{id}"),
            &format!("ftp://overleaf.com/project/{id}"),
            "https://www.overleaf.com/project/short",
            "https://www.overleaf.com/project/64f0c1a2b3c4d5e6f7a8b9c0extra",
            "https://www.overleaf.com/project/zzzzzzzzzzzzzzzzzzzzzzzz",
            &format!("https://www.overleaf.com/project/{id}/nested"),
            &format!("https://git.overleaf.com/project/{id}"),
            &format!("overleaf.com:8080/project/{id}"),
        ] {
            assert!(normalize_overleaf_url(bad).is_err(), "bad={bad:?}");
        }
    }

    #[test]
    fn ensure_comments_unignored_rewrites_and_is_idempotent() {
        let d = init_repo();
        let root = d.path();

        // Case 1: existing `.gitignore` with `.lemmata/` -> rewrites to `.lemmata/*` + `!.lemmata/comments/`.
        std::fs::write(root.join(".gitignore"), "*.aux\n.lemmata/\n*.log\n").unwrap();
        assert!(ensure_comments_unignored(root).unwrap());
        let text = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert_eq!(text, "*.aux\n.lemmata/*\n*.log\n!.lemmata/comments/\n");
        // Idempotent second call returns false and leaves content unchanged.
        assert!(!ensure_comments_unignored(root).unwrap());
        assert_eq!(
            std::fs::read_to_string(root.join(".gitignore")).unwrap(),
            text
        );

        // Real git check: `.lemmata/comments/t1.json` is visible while `.lemmata/build/x.pdf` stays ignored.
        std::fs::create_dir_all(root.join(".lemmata/comments")).unwrap();
        std::fs::create_dir_all(root.join(".lemmata/build")).unwrap();
        std::fs::write(root.join(".lemmata/comments/t1.json"), "{}\n").unwrap();
        std::fs::write(root.join(".lemmata/build/x.pdf"), "pdf").unwrap();
        let porcelain = raw_git(root, &["status", "--porcelain", "--ignored", "-uall"]).stdout;
        assert!(
            porcelain.contains("?? .lemmata/comments/t1.json"),
            "{porcelain}"
        );
        assert!(porcelain.contains("!! .lemmata/build/x.pdf"), "{porcelain}");

        // Case 2: legacy `.git/info/exclude` containing `.lemmata/` is also rewritten so Git won't hide comments.
        std::fs::create_dir_all(root.join(".git/info")).unwrap();
        std::fs::write(root.join(".git/info/exclude"), ".lemmata/\n").unwrap();
        assert!(ensure_comments_unignored(root).unwrap());
        assert_eq!(
            std::fs::read_to_string(root.join(".git/info/exclude")).unwrap(),
            ".lemmata/*\n!.lemmata/comments/\n"
        );
        assert!(!ensure_comments_unignored(root).unwrap());

        // Case 3: `!.lemmata/comments/` appearing BEFORE `.lemmata/` gets a trailing negation after rewrite.
        let plain = tempfile::tempdir().unwrap();
        std::fs::write(
            plain.path().join(".gitignore"),
            "# .lemmata/\n!.lemmata/comments/\n/.lemmata/\n",
        )
        .unwrap();
        assert!(ensure_comments_unignored(plain.path()).unwrap());
        assert_eq!(
            std::fs::read_to_string(plain.path().join(".gitignore")).unwrap(),
            "# .lemmata/\n!.lemmata/comments/\n.lemmata/*\n!.lemmata/comments/\n"
        );
        assert!(!ensure_comments_unignored(plain.path()).unwrap());

        // Case 4: missing `.gitignore` creates canonical `.lemmata/*\n!.lemmata/comments/\n`.
        let empty = tempfile::tempdir().unwrap();
        assert!(ensure_comments_unignored(empty.path()).unwrap());
        assert_eq!(
            std::fs::read_to_string(empty.path().join(".gitignore")).unwrap(),
            ".lemmata/*\n!.lemmata/comments/\n"
        );
        assert!(!ensure_comments_unignored(empty.path()).unwrap());
    }

    #[test]
    fn a_merge_or_rebase_paused_on_conflicts_can_be_continued() {
        for op in ["merge", "rebase"] {
            let d = init_repo();
            let root = d.path();
            // An editor that fails: continuing must not need one (there is no terminal).
            assert!(raw_git(root, &["config", "core.editor", "false"]).ok);
            assert!(raw_git(root, &["checkout", "-q", "-b", "other"]).ok);
            std::fs::write(root.join("a.tex"), "theirs\n").unwrap();
            assert!(raw_git(root, &["commit", "-qam", "theirs"]).ok);
            assert!(raw_git(root, &["checkout", "-q", "main"]).ok);
            std::fs::write(root.join("a.tex"), "ours\n").unwrap();
            assert!(raw_git(root, &["commit", "-qam", "ours"]).ok);
            assert!(!raw_git(root, &[op, "other"]).ok, "{op} should conflict");

            let early = continue_op(root).unwrap_err().to_string();
            assert!(early.contains("conflict"), "{op}: {early}");
            std::fs::write(root.join("a.tex"), "both\n").unwrap();
            stage(root, &["a.tex".into()]).unwrap();
            let done = continue_op(root).unwrap();
            assert!(done.contains("finished"), "{op}: {done}");
            assert_eq!(Repo::open(root).unwrap().in_progress(), None, "{op}");
            assert_eq!(
                std::fs::read_to_string(root.join("a.tex")).unwrap(),
                "both\n"
            );
        }
    }

    #[test]
    fn ages_under_a_minute_read_just_now() {
        assert_eq!(humane_age("0 seconds ago"), "just now");
        assert_eq!(humane_age("1 second ago"), "just now");
        assert_eq!(humane_age("3 minutes ago"), "3 minutes ago");
    }

    #[test]
    fn auth_env_remotes_and_abort_helpers_work() {
        let remote = tempfile::tempdir().unwrap();
        assert!(raw_git(remote.path(), &["init", "-q", "--bare", "-b", "main"]).ok);
        let d = init_repo();
        let root = d.path();

        assert_eq!(remote_url(root, "origin").unwrap(), None);
        add_remote(root, "origin", "https://example.invalid/old.git").unwrap();
        assert_eq!(
            remote_url(root, "origin").unwrap().as_deref(),
            Some("https://example.invalid/old.git")
        );
        set_remote_url(root, "origin", &remote.path().to_string_lossy()).unwrap();
        assert_eq!(
            remote_url(root, "origin").unwrap().as_deref(),
            Some(remote.path().to_string_lossy().as_ref())
        );

        let auth = GitAuthEnv::new(vec![
            ("LEMMATA_ASKPASS_MODE".into(), "1".into()),
            ("LEMMATA_ASKPASS_NONCE".into(), "deadbeef".into()),
            // Attempting to re-enable terminal prompts must be ignored.
            ("GIT_TERMINAL_PROMPT".into(), "1".into()),
        ]);
        push_with_auth(root, &auth).unwrap();

        let parent = tempfile::tempdir().unwrap();
        let cloned =
            clone_with_auth(&remote.path().to_string_lossy(), parent.path(), "c", &auth).unwrap();
        assert!(raw_git(&cloned, &["config", "user.name", "Test"]).ok);
        assert!(raw_git(&cloned, &["config", "user.email", "t@example.com"]).ok);
        assert!(raw_git(&cloned, &["config", "commit.gpgsign", "false"]).ok);

        // Commit on clone, push, then fetch + pull_ff_only_with_auth on root.
        std::fs::write(cloned.join("b.tex"), "from clone\n").unwrap();
        assert!(raw_git(&cloned, &["add", "b.tex"]).ok);
        assert!(raw_git(&cloned, &["commit", "-q", "-m", "b"]).ok);
        push_with_auth(&cloned, &auth).unwrap();

        fetch_with_auth(root, &auth).unwrap();
        pull_ff_only_with_auth(root, &auth).unwrap();
        assert!(root.join("b.tex").is_file());

        // Create a conflicting divergence to test `pull_rebase_with_auth` + `rebase_abort`.
        std::fs::write(root.join("a.tex"), "local change\n").unwrap();
        assert!(raw_git(root, &["add", "a.tex"]).ok);
        assert!(raw_git(root, &["commit", "-q", "-m", "local"]).ok);

        std::fs::write(cloned.join("a.tex"), "remote change\n").unwrap();
        assert!(raw_git(&cloned, &["add", "a.tex"]).ok);
        assert!(raw_git(&cloned, &["commit", "-q", "-m", "remote"]).ok);
        push_with_auth(&cloned, &auth).unwrap();

        assert!(pull_rebase_with_auth(root, &auth).is_err());
        assert!(merge_abort(root).is_err());
        assert_eq!(rebase_abort(root).unwrap(), "Rebase aborted.");

        // Also test `merge_abort` on a merge conflict.
        assert!(pull_mode_with_auth(root, PullMode::Merge, &auth).is_err());
        assert!(rebase_abort(root).is_err());
        assert_eq!(merge_abort(root).unwrap(), "Merge aborted.");

        // Verify `exec_with_env` passes auth env vars and forces `GIT_TERMINAL_PROMPT=0`.
        #[cfg(unix)]
        {
            let probe = exec_with_env(
                &find_git().unwrap(),
                Some(root),
                &[
                    "-c",
                    "alias.envprobe=!printf '%s|%s' \"$LEMMATA_ASKPASS_NONCE\" \"$GIT_TERMINAL_PROMPT\"",
                    "envprobe",
                ],
                LOCAL,
                Some(&auth),
            )
            .unwrap();
            assert!(probe.ok, "{}", probe.stderr);
            assert_eq!(probe.stdout, "deadbeef|0");
        }
    }
}
