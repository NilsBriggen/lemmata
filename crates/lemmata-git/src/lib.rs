//! The Git panel's backend. Everything goes through the system `git` (like
//! lemmata-history), so the user's credential helper, SSH keys and config
//! apply. Nothing here rewrites history or discards work: no reset --hard, no
//! force push, no clean, no checkout of files.
//!
//! Every command runs with `GIT_TERMINAL_PROMPT=0` and a timeout, so a
//! missing password produces an error instead of a hang.

use serde::Serialize;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Slow clean filters, commit hooks and a gpg passphrase prompt count as local work too.
const LOCAL: Duration = Duration::from_secs(120);
/// A first push of a thesis with big figures on a slow uplink needs minutes.
const NETWORK: Duration = Duration::from_secs(600);
const CLONE: Duration = Duration::from_secs(600);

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
        let (Some(xy), Some(path)) = (f.get(1), f.last()) else {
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
    let mut c = Command::new(git);
    if let Some(d) = dir {
        c.arg("-C").arg(d);
    }
    c.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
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
        lemmata_env::host(&mut own);
        no_window(&mut own);
        let own = own.args(["config", "core.sshCommand"]).output();
        if own.is_ok_and(|o| o.stdout.is_empty()) {
            c.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
    }
    no_window(&mut c);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    let mut child = c.spawn()?;
    let drain = |mut r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = r.read_to_end(&mut v);
            String::from_utf8_lossy(&v).into_owned()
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
                // Safe: a plain signal to the group git leads (process_group above). TERM first,
                // so git removes its lock files (index.lock) before it goes.
                unsafe { libc::kill(-group, libc::SIGTERM) };
                let grace = Instant::now();
                while grace.elapsed() < Duration::from_secs(3) && child.try_wait()?.is_none() {
                    std::thread::sleep(Duration::from_millis(15));
                }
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

/// Git's message, trimmed, with passwords in URLs hidden.
fn tidy(s: &str) -> String {
    let mut out = String::new();
    for line in s.trim().lines() {
        let mut rest = line;
        while let Some(i) = rest.find("://") {
            let (head, tail) = rest.split_at(i + 3);
            out.push_str(head);
            let end = tail.find(['/', ' ']).unwrap_or(tail.len());
            // "https://user:secret@host/x" -> "https://***@host/x"
            match tail[..end].rfind('@') {
                Some(at) => {
                    out.push_str("***");
                    rest = &tail[at..];
                }
                None => rest = tail,
            }
        }
        out.push_str(rest);
        out.push('\n');
    }
    let out = out.trim_end();
    match out.char_indices().nth(800) {
        Some((i, _)) => format!("{}…", &out[..i]),
        None => out.to_string(),
    }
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
        let mut all: Vec<&str> = Vec::with_capacity(self.guard.len() + args.len());
        all.extend(self.guard.iter().map(String::as_str));
        all.extend(args);
        exec(&self.git, Some(&self.top), &all, timeout)
    }

    /// Runs a user-initiated git command with the repository's own config (as in a terminal).
    fn run_user(&self, args: &[&str], timeout: Duration) -> Result<Out> {
        exec(&self.git, Some(&self.top), args, timeout)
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
        self.ok_user(&args).map(|_| ())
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
        std::fs::write(&ignore, ".lemmata/\n")?;
    } else {
        // The user's own .gitignore stays as it is; the build output and snapshots still stay out.
        let exclude = root.join(".git/info/exclude");
        let mut text = lemmata_env::fs::read_to_string(&exclude).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(".lemmata/\n");
        std::fs::create_dir_all(root.join(".git/info"))?;
        std::fs::write(&exclude, text)?;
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
    r.ok_user(&["add", "-A", "--", all]).map(|_| ())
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

pub fn fetch(root: &Path) -> Result<String> {
    let r = Repo::open(root)?;
    let o = r.run_user(&["fetch"], NETWORK)?;
    if o.ok {
        Ok("Fetched.".into())
    } else {
        Err(net_error(&o.stderr))
    }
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

pub fn pull_mode(root: &Path, mode: PullMode) -> Result<String> {
    let r = Repo::open(root)?;
    let flag = match mode {
        PullMode::FfOnly => "--ff-only",
        PullMode::Merge => "--no-rebase",
        PullMode::Rebase => "--rebase",
    };
    let o = r.run_user(&["pull", flag], NETWORK)?;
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
        Err(net_error(e))
    }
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

/// Adds a named remote (e.g. `origin`).
pub fn add_remote(root: &Path, name: &str, url: &str) -> Result<()> {
    let r = Repo::open(root)?;
    let (name, url) = (name.trim(), url.trim());
    if name.is_empty()
        || name.starts_with('-')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return msg("Remote name can only contain letters, digits, -, _ and .");
    }
    if url.is_empty() || url.starts_with('-') || url.contains("::") {
        return msg("Enter a valid remote URL.");
    }
    r.ok_user(&["remote", "add", "--", name, url]).map(|_| ())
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
    let out = r.ok_user(&args)?;
    Ok(tidy(&out))
}

/// Reapplies and removes the most recent stash entry.
pub fn stash_pop(root: &Path) -> Result<String> {
    let r = Repo::open(root)?;
    let out = r.ok_user(&["stash", "pop"])?;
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

/// The first push of a branch sets its upstream (`-u`).
pub fn push(root: &Path) -> Result<String> {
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
        r.run_user(&["push"], NETWORK)?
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
        r.run_user(&["push", "-u", remote, "--", &refspec], NETWORK)?
    };
    if o.ok {
        Ok("Pushed.".into())
    } else if o.stderr.contains("non-fast-forward") || o.stderr.contains("fetch first") {
        msg("The remote has commits you don't have. Pull first, then push again.")
    } else {
        Err(net_error(&o.stderr))
    }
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
    r.ok_user(&["switch", "-c", name]).map(|_| ())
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
                date: f.next()?.into(),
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

/// Clones `url` into `parent/name` (the name comes from the URL when empty) and returns that folder.
pub fn clone(url: &str, parent: &Path, name: &str) -> Result<PathBuf> {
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
    let o = exec(&git, None, &clone_args, CLONE);
    let failure = match o {
        Ok(o) if o.ok => return Ok(target),
        Ok(o) => net_error(&o.stderr),
        Err(e) => e,
    };
    // The folder didn't exist before, so a half-finished clone is ours to remove.
    let _ = std::fs::remove_dir_all(&target);
    Err(failure)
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
        std::fs::create_dir(&non_utf8_dir).unwrap();
        let cloned = clone(&remote.path().to_string_lossy(), &non_utf8_dir, "repo").unwrap();
        assert!(cloned.join("a.tex").is_file());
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
}
