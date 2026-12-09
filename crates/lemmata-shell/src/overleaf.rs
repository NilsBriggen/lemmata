//! Overleaf Git integration: OS-keychain token storage with session-memory fallback,
//! one-shot local IPC `GIT_ASKPASS` server/client, URL normalization, clone, and guided
//! sync state machine (`OV-5`).

use crate::{CmdResult, LockSafe, Shell, err};
use lemmata_git as g;
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use lemmata_git::normalize_overleaf_url;

/// OS keyring service name for the Overleaf Git authentication token.
pub const KEYRING_SERVICE: &str = "lemmata-overleaf";
/// OS keyring account/user name for the Overleaf Git authentication token.
pub const KEYRING_USER: &str = "git.overleaf.com";

/// Environment variable set to `"1"` when Git invokes Lemmata as `GIT_ASKPASS`.
pub const ASKPASS_MODE_ENV: &str = "LEMMATA_ASKPASS_MODE";
/// Environment variable carrying the parent's local IPC endpoint (`unix:<path>` or `tcp:127.0.0.1:<port>`).
pub const ASKPASS_ADDR_ENV: &str = "LEMMATA_ASKPASS_ADDR";
/// Environment variable carrying the per-invocation 256-bit hex authentication nonce.
pub const ASKPASS_NONCE_ENV: &str = "LEMMATA_ASKPASS_NONCE";

const STASH_MESSAGE: &str = "Lemmata Overleaf sync";
const IPC_IO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_IPC_LINE_BYTES: usize = 512;
const MAX_IPC_RESPONSE_BYTES: usize = 16 * 1024;
const MAX_FAILED_NONCE_ATTEMPTS: usize = 4;

/// Where the Overleaf Git token is currently stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TokenStorage {
    /// Persisted in the platform keychain (macOS Keychain, Windows Credential Manager, Linux Secret Service).
    Keyring,
    /// Held in process memory for this session only (used when no OS keyring daemon is available).
    SessionMemory,
}

/// Whether an Overleaf token is available and where it lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TokenStatus {
    pub has_token: bool,
    pub storage: Option<TokenStorage>,
}

/// How [`Shell::overleaf_sync`] handles local working-tree changes before syncing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStrategy {
    /// Sync directly if clean; otherwise return [`SyncOutcome::DirtyTree`] so the UI can prompt.
    Auto,
    /// Stage all changes, create a commit with the provided message, then sync.
    CommitAndSync(String),
    /// Stash uncommitted changes (including untracked files), sync, then restore the stash.
    StashAndSync,
}

/// Outcome of [`Shell::overleaf_sync`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum SyncOutcome {
    /// Sync completed (remote changes integrated and/or local commits pushed).
    Synced {
        message: String,
        restored_stash: bool,
    },
    /// Local `master` already matches Overleaf.
    UpToDate,
    /// Uncommitted or untracked changes exist under [`SyncStrategy::Auto`].
    DirtyTree {
        staged: usize,
        unstaged: usize,
        untracked: usize,
    },
    /// Current branch is not `master` (Overleaf's Git bridge only syncs `master`).
    WrongBranch { branch: Option<String> },
    /// Rebase (or stash restore) paused with merge conflicts to resolve via `OV-4` or abort.
    Conflicts {
        conflicted: Vec<String>,
        operation: Option<String>,
        stash_pending: bool,
    },
}

/// Returns `true` if `url` points to Overleaf's project or Git bridge host.
pub fn is_overleaf_remote(url: &str) -> bool {
    normalize_overleaf_url(url).is_ok()
}

trait KeyringBackend: Send + Sync {
    fn set(&self, token: &str) -> Result<(), keyring::Error>;
    fn get(&self) -> Result<String, keyring::Error>;
    fn delete(&self) -> Result<(), keyring::Error>;
}

struct OsKeyring;

impl OsKeyring {
    /// Runs `keyring` calls on a fresh OS thread so `async-secret-service` + `tokio` never
    /// deadlocks or panics when invoked from a Tokio worker or main thread.
    fn off_thread<T: Send + 'static>(
        f: impl FnOnce() -> Result<T, keyring::Error> + Send + 'static,
    ) -> Result<T, keyring::Error> {
        std::thread::spawn(f).join().unwrap_or_else(|_| {
            Err(keyring::Error::PlatformFailure(
                std::io::Error::other("keyring worker thread panicked").into(),
            ))
        })
    }
}

impl KeyringBackend for OsKeyring {
    fn set(&self, token: &str) -> Result<(), keyring::Error> {
        let token = token.to_string();
        Self::off_thread(move || {
            let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?;
            entry.set_password(&token)
        })
    }

    fn get(&self) -> Result<String, keyring::Error> {
        Self::off_thread(|| {
            let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?;
            entry.get_password()
        })
    }

    fn delete(&self) -> Result<(), keyring::Error> {
        Self::off_thread(|| {
            let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?;
            entry.delete_credential()
        })
    }
}

/// Token store combining OS keychain persistence with automatic session-memory fallback.
pub(crate) struct TokenStore {
    backend: Box<dyn KeyringBackend>,
    session: Mutex<Option<String>>,
}

impl std::fmt::Debug for TokenStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenStore")
            .field("has_session_token", &self.session.lock_safe().is_some())
            .finish()
    }
}

impl Default for TokenStore {
    fn default() -> Self {
        Self::new_os()
    }
}

impl TokenStore {
    pub(crate) fn new_os() -> Self {
        Self {
            backend: Box::new(OsKeyring),
            session: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn with_backend(backend: Box<dyn KeyringBackend>) -> Self {
        Self {
            backend,
            session: Mutex::new(None),
        }
    }

    pub(crate) fn set_token(&self, token: &str) -> CmdResult<TokenStorage> {
        let token = token.trim();
        if token.is_empty() || token.contains(['\r', '\n', '\0']) {
            return Err("Enter a valid Overleaf Git authentication token.".into());
        }
        match self.backend.set(token) {
            Ok(()) => {
                *self.session.lock_safe() = None;
                Ok(TokenStorage::Keyring)
            }
            Err(_) => {
                *self.session.lock_safe() = Some(token.to_string());
                Ok(TokenStorage::SessionMemory)
            }
        }
    }

    pub(crate) fn get_token(&self) -> Option<(String, TokenStorage)> {
        if let Some(tok) = self.session.lock_safe().clone()
            && !tok.is_empty()
        {
            return Some((tok, TokenStorage::SessionMemory));
        }
        match self.backend.get() {
            Ok(tok) if !tok.is_empty() => Some((tok, TokenStorage::Keyring)),
            _ => None,
        }
    }

    pub(crate) fn status(&self) -> TokenStatus {
        match self.get_token() {
            Some((_, storage)) => TokenStatus {
                has_token: true,
                storage: Some(storage),
            },
            None => TokenStatus {
                has_token: false,
                storage: None,
            },
        }
    }

    pub(crate) fn clear_token(&self) -> CmdResult<()> {
        *self.session.lock_safe() = None;
        match self.backend.delete() {
            Ok(())
            | Err(keyring::Error::NoEntry)
            | Err(keyring::Error::PlatformFailure(_))
            | Err(keyring::Error::NoStorageAccess(_)) => Ok(()),
            Err(e) => Err(format!(
                "Could not remove Overleaf token from keychain: {e}"
            )),
        }
    }
}

/// Resolves the binary path Git should execute for `GIT_ASKPASS`.
/// On Linux AppImage, `APPIMAGE` points to the outer AppImage executable rather than the
/// ephemeral FUSE mount inside `/tmp/.mount_*`.
pub fn resolve_askpass_binary() -> CmdResult<PathBuf> {
    resolve_askpass_binary_with(
        #[cfg(target_os = "linux")]
        std::env::var_os("APPIMAGE"),
        #[cfg(not(target_os = "linux"))]
        None,
        std::env::current_exe(),
    )
}

fn resolve_askpass_binary_with(
    appimage: Option<std::ffi::OsString>,
    current_exe: std::io::Result<PathBuf>,
) -> CmdResult<PathBuf> {
    if let Some(path) = appimage.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    current_exe.map_err(|e| format!("Could not determine Lemmata executable path: {e}"))
}

fn random_hex(bytes: usize) -> CmdResult<String> {
    let rng = SystemRandom::new();
    let mut buf = vec![0u8; bytes];
    rng.fill(&mut buf)
        .map_err(|_| "Could not generate cryptographic nonce.".to_string())?;
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    Username,
    Password,
}

impl PromptKind {
    fn from_git_prompt(prompt: &str) -> Option<Self> {
        let lower = prompt.to_ascii_lowercase();
        if lower.contains("username") {
            Some(Self::Username)
        } else if lower.contains("password") || lower.contains("token") {
            Some(Self::Password)
        } else {
            None
        }
    }

    fn as_wire(self) -> &'static str {
        match self {
            Self::Username => "username",
            Self::Password => "password",
        }
    }

    fn from_wire(s: &str) -> Option<Self> {
        match s {
            "username" => Some(Self::Username),
            "password" => Some(Self::Password),
            _ => None,
        }
    }
}

struct ServerState {
    nonce: String,
    token: Option<String>,
    username_served: bool,
    failed_attempts: usize,
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

impl ServerState {
    /// Processes one IPC request line and returns `(wire_response, should_stop_server)`.
    fn handle_line(&mut self, line: &str) -> (String, bool) {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let Some((nonce, kind_str)) = trimmed.split_once(' ') else {
            self.failed_attempts += 1;
            return (
                "ERR\n".into(),
                self.failed_attempts >= MAX_FAILED_NONCE_ATTEMPTS,
            );
        };
        if !ct_eq(nonce.as_bytes(), self.nonce.as_bytes()) {
            self.failed_attempts += 1;
            let stop = self.failed_attempts >= MAX_FAILED_NONCE_ATTEMPTS;
            if stop {
                self.token = None;
            }
            return ("ERR\n".into(), stop);
        }
        match PromptKind::from_wire(kind_str) {
            Some(PromptKind::Username) => {
                if !self.username_served && self.token.is_some() {
                    self.username_served = true;
                    ("OK git\n".into(), false)
                } else {
                    ("ERR\n".into(), false)
                }
            }
            Some(PromptKind::Password) => {
                if let Some(secret) = self.token.take() {
                    (format!("OK {secret}\n"), true)
                } else {
                    ("ERR\n".into(), true)
                }
            }
            None => ("ERR\n".into(), false),
        }
    }
}

fn serve_stream<S: Read + Write>(stream: &mut S, state: &mut ServerState) -> bool {
    let mut limited = Read::by_ref(stream).take(MAX_IPC_LINE_BYTES as u64);
    let mut line = String::new();
    let mut reader = BufReader::new(&mut limited);
    if reader.read_line(&mut line).is_err() || line.is_empty() {
        return false;
    }
    let (resp, stop) = state.handle_line(&line);
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
    stop
}

/// Ephemeral, nonce-authenticated local IPC server for one-shot `GIT_ASKPASS` credential delivery.
///
/// On Unix, binds a private Unix domain socket (`0o700` temp directory + `0o600` socket).
/// On Windows, binds an ephemeral loopback-only TCP listener (`127.0.0.1:0`).
///
/// Serves at most one `"git"` username response and one token password response for the exact
/// 256-bit nonce, then immediately discards the token and shuts down. Dropping the server wakes
/// the listener thread and removes any temporary socket path.
pub struct AskpassServer {
    addr: String,
    nonce: String,
    shutdown: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    #[cfg(unix)]
    cleanup_dir: Option<PathBuf>,
}

impl std::fmt::Debug for AskpassServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AskpassServer")
            .field("addr", &self.addr)
            .finish()
    }
}

impl AskpassServer {
    /// Starts a new one-shot IPC server that will deliver `"git"` (once) and `token` (once).
    pub fn start(token: String) -> CmdResult<Self> {
        #[cfg(unix)]
        {
            Self::start_unix(token)
        }
        #[cfg(not(unix))]
        {
            Self::start_tcp(token)
        }
    }

    #[cfg(unix)]
    fn start_unix(token: String) -> CmdResult<Self> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        use std::os::unix::net::UnixListener;

        let nonce = random_hex(32)?;
        let tag = random_hex(6)?;
        let dir = std::env::temp_dir().join(format!("lmt-ap-{}-{tag}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("Could not create askpass socket directory: {e}"))?;
        let sock_path = dir.join("s");
        let listener = match UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(format!("Could not bind askpass Unix socket: {e}"));
            }
        };
        if let Err(e) = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))
        {
            drop(listener);
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!("Could not secure askpass socket permissions: {e}"));
        }

        let addr = format!("unix:{}", sock_path.to_string_lossy());
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let mut state = ServerState {
            nonce: nonce.clone(),
            token: Some(token),
            username_served: false,
            failed_attempts: 0,
        };
        let handle = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = conn else {
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    continue;
                };
                let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
                if serve_stream(&mut stream, &mut state) {
                    break;
                }
            }
        });

        Ok(Self {
            addr,
            nonce,
            shutdown,
            handle: Some(handle),
            cleanup_dir: Some(dir),
        })
    }

    #[cfg(any(not(unix), test))]
    fn start_tcp(token: String) -> CmdResult<Self> {
        let nonce = random_hex(32)?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Could not bind askpass loopback listener: {e}"))?;
        let local = listener
            .local_addr()
            .map_err(|e| format!("Could not inspect askpass loopback address: {e}"))?;
        let addr = format!("tcp:{local}");
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let mut state = ServerState {
            nonce: nonce.clone(),
            token: Some(token),
            username_served: false,
            failed_attempts: 0,
        };
        let handle = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = conn else {
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    continue;
                };
                let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
                if serve_stream(&mut stream, &mut state) {
                    break;
                }
            }
        });

        Ok(Self {
            addr,
            nonce,
            shutdown,
            handle: Some(handle),
            #[cfg(unix)]
            cleanup_dir: None,
        })
    }

    /// IPC endpoint string (`unix:<path>` or `tcp:127.0.0.1:<port>`).
    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// Per-invocation 256-bit hex authentication nonce.
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// Builds the `GitAuthEnv` passed to `lemmata-git::*_with_auth` functions.
    pub fn auth_env(&self) -> CmdResult<g::GitAuthEnv> {
        let exe = resolve_askpass_binary()?;
        Ok(g::GitAuthEnv::new(vec![
            ("GIT_ASKPASS".into(), exe.to_string_lossy().into_owned()),
            (ASKPASS_MODE_ENV.into(), "1".into()),
            (ASKPASS_ADDR_ENV.into(), self.addr.clone()),
            (ASKPASS_NONCE_ENV.into(), self.nonce.clone()),
        ]))
    }
}

impl Drop for AskpassServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Unblock `listener.accept()` with a local poke; ignore errors if already exited.
        if let Some(rest) = self.addr.strip_prefix("tcp:") {
            let _ = std::net::TcpStream::connect(rest);
        }
        #[cfg(unix)]
        if let Some(rest) = self.addr.strip_prefix("unix:") {
            let _ = std::os::unix::net::UnixStream::connect(rest);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        #[cfg(unix)]
        if let Some(dir) = self.cleanup_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn exchange_over_stream<S: Read + Write>(
    stream: &mut S,
    nonce: &str,
    kind: PromptKind,
) -> CmdResult<String> {
    let req = format!("{nonce} {}\n", kind.as_wire());
    stream
        .write_all(req.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("Askpass IPC write failed: {e}"))?;
    let mut buf = Vec::new();
    Read::by_ref(stream)
        .take(MAX_IPC_RESPONSE_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Askpass IPC read failed: {e}"))?;
    let text = String::from_utf8(buf).map_err(|_| "Askpass IPC response was not UTF-8.")?;
    let line = text.trim_end_matches(['\r', '\n']);
    let Some(secret) = line.strip_prefix("OK ") else {
        return Err("Askpass request was rejected.".into());
    };
    Ok(secret.to_string())
}

/// Connects to `addr`, authenticates with `nonce`, and fetches `"git"` or the Overleaf token
/// corresponding to Git's `prompt`.
pub fn askpass_client_exchange(addr: &str, nonce: &str, prompt: &str) -> CmdResult<String> {
    let kind = PromptKind::from_git_prompt(prompt)
        .ok_or_else(|| "Unsupported Git askpass prompt.".to_string())?;
    if let Some(host_port) = addr.strip_prefix("tcp:") {
        let sock_addr: std::net::SocketAddr = host_port
            .parse()
            .map_err(|_| "Invalid askpass TCP address.".to_string())?;
        if !sock_addr.ip().is_loopback() {
            return Err("Refusing non-loopback askpass endpoint.".into());
        }
        let mut stream = std::net::TcpStream::connect_timeout(&sock_addr, IPC_IO_TIMEOUT)
            .map_err(|e| format!("Could not connect to askpass server: {e}"))?;
        let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
        return exchange_over_stream(&mut stream, nonce, kind);
    }
    #[cfg(unix)]
    if let Some(sock_path) = addr.strip_prefix("unix:") {
        let mut stream = std::os::unix::net::UnixStream::connect(sock_path)
            .map_err(|e| format!("Could not connect to askpass socket: {e}"))?;
        let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
        return exchange_over_stream(&mut stream, nonce, kind);
    }
    Err("Unsupported askpass IPC address.".into())
}

/// Intercepts `GIT_ASKPASS` invocations when `LEMMATA_ASKPASS_MODE=1` (`OV-5`).
///
/// Must be called on line 1 of `apps/lemmata/src/main.rs` before `instance::forward` and
/// `eframe::run_native`. Returns `None` during normal GUI launches, or `Some(exit_code)` when
/// acting as Git's askpass helper (caller should immediately call `std::process::exit(code)`).
pub fn run_askpass_client_if_requested() -> Option<i32> {
    if std::env::var_os(ASKPASS_MODE_ENV).as_deref() != Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    let prompt = std::env::args().nth(1).unwrap_or_default();
    let Ok(addr) = std::env::var(ASKPASS_ADDR_ENV) else {
        return Some(1);
    };
    let Ok(nonce) = std::env::var(ASKPASS_NONCE_ENV) else {
        return Some(1);
    };
    if addr.is_empty() || nonce.is_empty() {
        return Some(1);
    }
    match askpass_client_exchange(&addr, &nonce, &prompt) {
        Ok(value) => {
            let mut out = std::io::stdout().lock();
            if out.write_all(value.as_bytes()).is_ok()
                && out.write_all(b"\n").is_ok()
                && out.flush().is_ok()
            {
                Some(0)
            } else {
                Some(1)
            }
        }
        Err(_) => Some(1),
    }
}

fn run_with_askpass<T>(
    token: &str,
    f: impl FnOnce(&g::GitAuthEnv) -> g::Result<T>,
) -> CmdResult<T> {
    let server = AskpassServer::start(token.to_string())?;
    let auth = server.auth_env()?;
    let result = f(&auth).map_err(err);
    drop(server);
    result
}

fn require_repo_status(root: &Path) -> CmdResult<g::Status> {
    match g::overview(root) {
        g::Overview::Repo(status) => Ok(*status),
        g::Overview::NotARepo => Err("This folder isn't a git repository.".into()),
        g::Overview::NoGit { message } => Err(message),
    }
}

fn conflicted_paths(status: &g::Status) -> Vec<String> {
    status.conflicted.iter().map(|c| c.path.clone()).collect()
}

fn overleaf_sync_blocking(
    root: &Path,
    strategy: SyncStrategy,
    tokens: &TokenStore,
    stashed_slot: &Mutex<Option<PathBuf>>,
) -> CmdResult<SyncOutcome> {
    let status = require_repo_status(root)?;
    if !status.conflicted.is_empty() || status.operation.is_some() {
        let stash_pending = stashed_slot.lock_safe().as_ref().is_some_and(|p| p == root);
        return Ok(SyncOutcome::Conflicts {
            conflicted: conflicted_paths(&status),
            operation: status.operation,
            stash_pending,
        });
    }
    if status.branch.as_deref() != Some("master") {
        return Ok(SyncOutcome::WrongBranch {
            branch: status.branch,
        });
    }

    let has_changes = status.dirty() || !status.untracked.is_empty();
    let mut committed = false;
    let mut stashed = false;

    match &strategy {
        SyncStrategy::Auto => {
            if has_changes {
                return Ok(SyncOutcome::DirtyTree {
                    staged: status.staged.len(),
                    unstaged: status.unstaged.len(),
                    untracked: status.untracked.len(),
                });
            }
        }
        SyncStrategy::CommitAndSync(msg) => {
            if has_changes && msg.trim().is_empty() {
                return Err("Write a commit message first.".into());
            }
        }
        SyncStrategy::StashAndSync => {}
    }

    // Verify we have a token BEFORE mutating the working tree with a commit or stash.
    let Some((token, _)) = tokens.get_token() else {
        return Err("No Overleaf Git token is saved. Add your Overleaf token first.".into());
    };

    if has_changes {
        match &strategy {
            SyncStrategy::Auto => unreachable!(),
            SyncStrategy::CommitAndSync(msg) => {
                g::stage_all(root).map_err(err)?;
                g::commit(root, msg).map_err(err)?;
                committed = true;
            }
            SyncStrategy::StashAndSync => {
                g::stash_push(root, STASH_MESSAGE).map_err(err)?;
                stashed = true;
            }
        }
    }

    let restore_stash_on_err = |stashed: bool| {
        if stashed {
            let _ = g::stash_pop(root);
        }
    };

    if let Err(e) = run_with_askpass(&token, |auth| g::fetch_with_auth(root, auth)) {
        restore_stash_on_err(stashed);
        return Err(e);
    }

    let after_fetch = match require_repo_status(root) {
        Ok(s) => s,
        Err(e) => {
            restore_stash_on_err(stashed);
            return Err(e);
        }
    };

    let mut pulled = false;
    if after_fetch.behind > 0 && after_fetch.ahead == 0 {
        if let Err(e) = run_with_askpass(&token, |auth| g::pull_ff_only_with_auth(root, auth)) {
            restore_stash_on_err(stashed);
            return Err(e);
        }
        pulled = true;
    } else if after_fetch.behind > 0 && after_fetch.ahead > 0 {
        if let Err(e) = run_with_askpass(&token, |auth| g::pull_rebase_with_auth(root, auth)) {
            if let Ok(cur) = require_repo_status(root)
                && (!cur.conflicted.is_empty() || cur.operation.is_some())
            {
                if stashed {
                    *stashed_slot.lock_safe() = Some(root.to_path_buf());
                }
                return Ok(SyncOutcome::Conflicts {
                    conflicted: conflicted_paths(&cur),
                    operation: cur.operation,
                    stash_pending: stashed,
                });
            }
            restore_stash_on_err(stashed);
            return Err(e);
        }
        pulled = true;
    }

    let after_pull = match require_repo_status(root) {
        Ok(s) => s,
        Err(e) => {
            restore_stash_on_err(stashed);
            return Err(e);
        }
    };

    let mut pushed = false;
    if after_pull.ahead > 0 || after_pull.upstream.is_none() {
        if let Err(e) = run_with_askpass(&token, |auth| g::push_with_auth(root, auth)) {
            restore_stash_on_err(stashed);
            return Err(e);
        }
        pushed = true;
    }

    if stashed {
        if let Err(e) = g::stash_pop(root).map_err(err) {
            if let Ok(cur) = require_repo_status(root)
                && !cur.conflicted.is_empty()
            {
                return Ok(SyncOutcome::Conflicts {
                    conflicted: conflicted_paths(&cur),
                    operation: cur.operation,
                    stash_pending: true,
                });
            }
            return Err(e);
        }
        let mut slot = stashed_slot.lock_safe();
        if slot.as_deref() == Some(root) {
            *slot = None;
        }
    }

    if !pulled && !pushed && !committed && !stashed {
        return Ok(SyncOutcome::UpToDate);
    }

    let message = match (pulled, pushed) {
        (true, true) => "Synced with Overleaf.".to_string(),
        (true, false) => "Pulled latest changes from Overleaf.".to_string(),
        (false, true) => "Pushed changes to Overleaf.".to_string(),
        (false, false) => "Already up to date with Overleaf.".to_string(),
    };
    Ok(SyncOutcome::Synced {
        message,
        restored_stash: stashed,
    })
}

impl Shell {
    /// Stores the Overleaf Git token in the OS keychain, automatically falling back to
    /// session memory when no OS keyring daemon is available.
    pub fn overleaf_set_token(&self, token: String) -> CmdResult<TokenStorage> {
        self.overleaf_tokens.set_token(&token)
    }

    /// Reports whether an Overleaf Git token is available and where it is stored.
    pub fn overleaf_has_token(&self) -> TokenStatus {
        self.overleaf_tokens.status()
    }

    /// Removes the Overleaf Git token from session memory and the OS keychain.
    pub fn overleaf_clear_token(&self) -> CmdResult<()> {
        self.overleaf_tokens.clear_token()
    }

    /// Normalizes an Overleaf browser or Git URL and clones it using the stored Overleaf token
    /// via a one-shot local `GIT_ASKPASS` IPC server (never embedding credentials in the URL).
    pub async fn overleaf_clone(
        &self,
        url: String,
        parent: String,
        name: String,
    ) -> CmdResult<String> {
        let normalized = normalize_overleaf_url(&url).map_err(err)?;
        let tokens = self.overleaf_tokens.clone();
        tokio::task::spawn_blocking(move || {
            let Some((token, _)) = tokens.get_token() else {
                return Err(
                    "No Overleaf Git token is saved. Add your Overleaf token first.".into(),
                );
            };
            let cloned = run_with_askpass(&token, |auth| {
                g::clone_with_auth(&normalized, Path::new(&parent), &name, auth)
            })?;
            // The app opens this path as a String: a lossy one could open another project (F10).
            match cloned.to_str() {
                Some(path) => Ok(path.to_string()),
                None => Err(lemmata_env::fs::non_utf8_error(&cloned)),
            }
        })
        .await
        .map_err(err)?
    }

    /// Runs the guided Overleaf sync state machine on the open trusted project:
    /// `master` branch guard → dirty-tree handling → `fetch` → `pull --ff-only` / `pull --rebase`
    /// → `push` (plus stash restore when using [`SyncStrategy::StashAndSync`]).
    pub async fn overleaf_sync(&self, strategy: SyncStrategy) -> CmdResult<SyncOutcome> {
        let root = {
            let guard = self.project.lock_safe();
            guard.as_ref().ok_or("No project is open.")?.root.clone()
        };
        if !self.trusted() {
            return Err(crate::NEEDS_TRUST_GIT.into());
        }
        let git_lock = self.git_lock.clone();
        let tokens = self.overleaf_tokens.clone();
        let stashed = self.overleaf_stashed.clone();
        tokio::task::spawn_blocking(move || {
            let _one_at_a_time = git_lock.lock_safe();
            overleaf_sync_blocking(&root, strategy, &tokens, &stashed)
        })
        .await
        .map_err(err)?
    }

    /// Aborts an in-progress Overleaf sync rebase/merge and restores any stash created by
    /// [`SyncStrategy::StashAndSync`] for this project.
    pub async fn overleaf_abort_sync(&self) -> CmdResult<String> {
        let root = {
            let guard = self.project.lock_safe();
            guard.as_ref().ok_or("No project is open.")?.root.clone()
        };
        if !self.trusted() {
            return Err(crate::NEEDS_TRUST_GIT.into());
        }
        let git_lock = self.git_lock.clone();
        let stashed = self.overleaf_stashed.clone();
        tokio::task::spawn_blocking(move || {
            let _one_at_a_time = git_lock.lock_safe();
            let msg = g::abort(&root).map_err(err)?;
            let had_stash = {
                let mut slot = stashed.lock_safe();
                if slot.as_deref() == Some(root.as_path()) {
                    *slot = None;
                    true
                } else {
                    false
                }
            };
            if had_stash {
                g::stash_pop(&root).map_err(err)?;
                return Ok(format!("{msg} Stashed changes restored."));
            }
            Ok(msg)
        })
        .await
        .map_err(err)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    struct MemoryBackend {
        slot: Mutex<Option<String>>,
    }

    impl MemoryBackend {
        fn new() -> Self {
            Self {
                slot: Mutex::new(None),
            }
        }
    }

    impl KeyringBackend for MemoryBackend {
        fn set(&self, token: &str) -> Result<(), keyring::Error> {
            *self.slot.lock_safe() = Some(token.to_string());
            Ok(())
        }

        fn get(&self) -> Result<String, keyring::Error> {
            self.slot.lock_safe().clone().ok_or(keyring::Error::NoEntry)
        }

        fn delete(&self) -> Result<(), keyring::Error> {
            let mut guard = self.slot.lock_safe();
            if guard.take().is_some() {
                Ok(())
            } else {
                Err(keyring::Error::NoEntry)
            }
        }
    }

    struct FailingBackend;

    impl KeyringBackend for FailingBackend {
        fn set(&self, _token: &str) -> Result<(), keyring::Error> {
            Err(keyring::Error::NoStorageAccess(
                std::io::Error::other("no secret service daemon").into(),
            ))
        }

        fn get(&self) -> Result<String, keyring::Error> {
            Err(keyring::Error::NoStorageAccess(
                std::io::Error::other("no secret service daemon").into(),
            ))
        }

        fn delete(&self) -> Result<(), keyring::Error> {
            Err(keyring::Error::NoStorageAccess(
                std::io::Error::other("no secret service daemon").into(),
            ))
        }
    }

    #[test]
    fn askpass_ipc_round_trip_wrong_nonce_and_one_shot() {
        // Valid Username -> "git", valid Password -> token, second request -> rejected (one-shot).
        let server = AskpassServer::start("olp_secret_token_123".into()).unwrap();
        let addr = server.addr().to_string();
        let nonce = server.nonce().to_string();
        assert_eq!(nonce.len(), 64);

        // Wrong nonce is rejected without leaking credentials or consuming the valid token.
        let wrong = "0".repeat(64);
        assert!(
            askpass_client_exchange(&addr, &wrong, "Password for 'https://git.overleaf.com': ")
                .is_err()
        );

        // Unsupported prompt (e.g. SSH passphrase) is rejected client-side.
        assert!(
            askpass_client_exchange(&addr, &nonce, "Enter passphrase for key '/id_ed25519': ")
                .is_err()
        );

        // Valid Username prompt returns "git".
        let user =
            askpass_client_exchange(&addr, &nonce, "Username for 'https://git.overleaf.com': ")
                .unwrap();
        assert_eq!(user, "git");

        // Second Username request is rejected (one-shot username).
        assert!(
            askpass_client_exchange(&addr, &nonce, "Username for 'https://git.overleaf.com': ")
                .is_err()
        );

        // Valid Password prompt returns the exact token once.
        let pass = askpass_client_exchange(
            &addr,
            &nonce,
            "Password for 'https://git@git.overleaf.com': ",
        )
        .unwrap();
        assert_eq!(pass, "olp_secret_token_123");

        // Second Password request is rejected (one-shot token + server shut down).
        assert!(
            askpass_client_exchange(
                &addr,
                &nonce,
                "Password for 'https://git@git.overleaf.com': ",
            )
            .is_err()
        );
    }

    #[test]
    fn askpass_tcp_loopback_round_trip_and_one_shot() {
        let server = AskpassServer::start_tcp("olp_tcp_token".into()).unwrap();
        let addr = server.addr().to_string();
        let nonce = server.nonce().to_string();
        assert!(addr.starts_with("tcp:127.0.0.1:"), "{addr}");

        assert!(
            askpass_client_exchange(
                &addr,
                "bad-nonce",
                "Password for 'https://git.overleaf.com':"
            )
            .is_err()
        );
        assert_eq!(
            askpass_client_exchange(&addr, &nonce, "Username for 'https://git.overleaf.com':")
                .unwrap(),
            "git"
        );
        assert_eq!(
            askpass_client_exchange(
                &addr,
                &nonce,
                "Password for 'https://git@git.overleaf.com':"
            )
            .unwrap(),
            "olp_tcp_token"
        );
        // Second password request is rejected.
        assert!(
            askpass_client_exchange(
                &addr,
                &nonce,
                "Password for 'https://git@git.overleaf.com':"
            )
            .is_err()
        );
        // Non-loopback TCP endpoint is refused by the client.
        assert!(
            askpass_client_exchange(
                "tcp:192.0.2.1:12345",
                &nonce,
                "Password for 'https://git@git.overleaf.com':"
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn askpass_unix_socket_has_0600_perms_and_cleans_up_on_drop() {
        use std::os::unix::fs::PermissionsExt;

        let server = AskpassServer::start("olp_perm_test".into()).unwrap();
        let sock = PathBuf::from(server.addr().strip_prefix("unix:").unwrap());
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket perms should be 0o600, got {mode:o}");
        let dir = sock.parent().unwrap().to_path_buf();
        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            dir_mode, 0o700,
            "dir perms should be 0o700, got {dir_mode:o}"
        );
        drop(server);
        assert!(!sock.exists(), "socket must be removed on drop");
        assert!(!dir.exists(), "socket dir must be removed on drop");
    }

    #[test]
    fn resolve_askpass_binary_prefers_appimage() {
        let resolved = resolve_askpass_binary_with(
            Some(std::ffi::OsString::from("/opt/Lemmata.AppImage")),
            Ok(PathBuf::from("/tmp/.mount_xyz/usr/bin/lemmata")),
        )
        .unwrap();
        assert_eq!(resolved, PathBuf::from("/opt/Lemmata.AppImage"));

        let fallback = resolve_askpass_binary_with(
            Some(std::ffi::OsString::new()),
            Ok(PathBuf::from("/usr/bin/lemmata")),
        )
        .unwrap();
        assert_eq!(fallback, PathBuf::from("/usr/bin/lemmata"));
    }

    #[test]
    fn normalize_overleaf_url_and_token_store_session_fallback() {
        let id = "65f1a2b3c4d5e6f708192a3b";
        assert_eq!(
            normalize_overleaf_url(&format!("https://www.overleaf.com/project/{id}")).unwrap(),
            format!("https://git.overleaf.com/{id}")
        );
        assert_eq!(
            normalize_overleaf_url(&format!("git.overleaf.com/{id}.git")).unwrap(),
            format!("https://git.overleaf.com/{id}")
        );
        assert!(
            normalize_overleaf_url(&format!("https://git:secret@git.overleaf.com/{id}")).is_err()
        );
        assert!(is_overleaf_remote(&format!(
            "https://git.overleaf.com/{id}"
        )));
        assert!(!is_overleaf_remote("https://github.com/user/repo.git"));

        // Working OS keyring backend stores in Keyring.
        let kr = TokenStore::with_backend(Box::new(MemoryBackend::new()));
        assert!(!kr.status().has_token);
        assert_eq!(kr.set_token("olp_kr_1").unwrap(), TokenStorage::Keyring);
        assert_eq!(
            kr.status(),
            TokenStatus {
                has_token: true,
                storage: Some(TokenStorage::Keyring),
            }
        );
        assert_eq!(
            kr.get_token(),
            Some(("olp_kr_1".into(), TokenStorage::Keyring))
        );
        kr.clear_token().unwrap();
        assert!(!kr.status().has_token);

        // Unavailable OS keyring automatically falls back to SessionMemory.
        let mem = TokenStore::with_backend(Box::new(FailingBackend));
        assert_eq!(
            mem.set_token("olp_mem_1").unwrap(),
            TokenStorage::SessionMemory
        );
        assert_eq!(
            mem.status(),
            TokenStatus {
                has_token: true,
                storage: Some(TokenStorage::SessionMemory),
            }
        );
        assert_eq!(
            mem.get_token(),
            Some(("olp_mem_1".into(), TokenStorage::SessionMemory))
        );
        // Rejects empty or newline-containing tokens.
        assert!(mem.set_token("   ").is_err());
        assert!(mem.set_token("bad\ntoken").is_err());
        mem.clear_token().unwrap();
        assert!(!mem.status().has_token);
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn setup_overleaf_local_pair() -> (crate::test_support::TempDir, PathBuf, PathBuf, PathBuf) {
        let d = crate::test_support::tempdir().unwrap();
        let remote = d.path().join("remote.git");
        let local = d.path().join("local");
        let peer = d.path().join("peer");
        std::fs::create_dir_all(&remote).unwrap();
        run_git(&remote, &["init", "-q", "--bare", "-b", "master"]);

        std::fs::create_dir_all(&local).unwrap();
        run_git(&local, &["init", "-q", "-b", "master"]);
        run_git(&local, &["config", "user.name", "Author"]);
        run_git(&local, &["config", "user.email", "author@example.com"]);
        run_git(&local, &["config", "commit.gpgsign", "false"]);
        std::fs::write(
            local.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nLine 1\n\\end{document}\n",
        )
        .unwrap();
        run_git(&local, &["add", "main.tex"]);
        run_git(&local, &["commit", "-q", "-m", "Initial"]);
        run_git(
            &local,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        );
        run_git(&local, &["push", "-q", "-u", "origin", "master"]);

        // Clone a second working tree to simulate remote Overleaf edits.
        let status = Command::new("git")
            .args(["clone", "-q"])
            .arg(&remote)
            .arg(&peer)
            .status()
            .unwrap();
        assert!(status.success());
        run_git(&peer, &["config", "user.name", "Coauthor"]);
        run_git(&peer, &["config", "user.email", "co@example.com"]);
        run_git(&peer, &["config", "commit.gpgsign", "false"]);
        (d, remote, local, peer)
    }

    #[test]
    fn overleaf_sync_guards_branch_dirty_tree_ff_rebase_and_conflict_abort() {
        if which::which("git").is_err() {
            return;
        }
        let (_d, _remote, local, peer) = setup_overleaf_local_pair();
        let tokens = TokenStore::with_backend(Box::new(FailingBackend));
        tokens.set_token("olp_local_test").unwrap();
        let stashed = Mutex::new(None);

        // Clean & synced -> UpToDate.
        assert_eq!(
            overleaf_sync_blocking(&local, SyncStrategy::Auto, &tokens, &stashed).unwrap(),
            SyncOutcome::UpToDate
        );

        // Wrong branch guard.
        run_git(&local, &["switch", "-q", "-c", "draft"]);
        assert_eq!(
            overleaf_sync_blocking(&local, SyncStrategy::Auto, &tokens, &stashed).unwrap(),
            SyncOutcome::WrongBranch {
                branch: Some("draft".into()),
            }
        );
        run_git(&local, &["switch", "-q", "master"]);

        // Dirty tree check under Auto, then CommitAndSync.
        std::fs::write(local.join("notes.tex"), "draft notes\n").unwrap();
        assert_eq!(
            overleaf_sync_blocking(&local, SyncStrategy::Auto, &tokens, &stashed).unwrap(),
            SyncOutcome::DirtyTree {
                staged: 0,
                unstaged: 0,
                untracked: 1,
            }
        );
        let synced = overleaf_sync_blocking(
            &local,
            SyncStrategy::CommitAndSync("Add notes".into()),
            &tokens,
            &stashed,
        )
        .unwrap();
        assert!(matches!(
            synced,
            SyncOutcome::Synced {
                restored_stash: false,
                ..
            }
        ));

        // Remote advances cleanly -> ff-only pull; StashAndSync preserves dirty tracked edits.
        run_git(&peer, &["pull", "-q", "--ff-only"]);
        std::fs::write(peer.join("extra.tex"), "from overleaf\n").unwrap();
        run_git(&peer, &["add", "extra.tex"]);
        run_git(&peer, &["commit", "-q", "-m", "Overleaf edit"]);
        run_git(&peer, &["push", "-q"]);

        std::fs::write(local.join("notes.tex"), "wip local edit\n").unwrap();
        let stashed_sync =
            overleaf_sync_blocking(&local, SyncStrategy::StashAndSync, &tokens, &stashed).unwrap();
        assert!(matches!(
            stashed_sync,
            SyncOutcome::Synced {
                restored_stash: true,
                ..
            }
        ));
        assert!(local.join("extra.tex").is_file());
        assert_eq!(
            std::fs::read_to_string(local.join("notes.tex"))
                .unwrap()
                .replace("\r\n", "\n"),
            "wip local edit\n"
        );
        run_git(&local, &["checkout", "--", "notes.tex"]);

        // Diverged conflicting edit -> Conflicts state with rebase operation, then abort.
        std::fs::write(peer.join("main.tex"), "remote conflict line\n").unwrap();
        run_git(&peer, &["add", "main.tex"]);
        run_git(&peer, &["commit", "-q", "-m", "Remote main edit"]);
        run_git(&peer, &["push", "-q"]);

        std::fs::write(local.join("main.tex"), "local conflict line\n").unwrap();
        run_git(&local, &["add", "main.tex"]);
        run_git(&local, &["commit", "-q", "-m", "Local main edit"]);

        let conflict =
            overleaf_sync_blocking(&local, SyncStrategy::Auto, &tokens, &stashed).unwrap();
        match conflict {
            SyncOutcome::Conflicts {
                conflicted,
                operation,
                stash_pending,
            } => {
                assert_eq!(conflicted, vec!["main.tex".to_string()]);
                assert_eq!(operation.as_deref(), Some("rebase"));
                assert!(!stash_pending);
            }
            other => panic!("expected Conflicts, got {other:?}"),
        }
        g::abort(&local).unwrap();
        assert!(require_repo_status(&local).unwrap().operation.is_none());
    }

    #[test]
    fn overleaf_stash_and_sync_stashes_and_restores_untracked_only_changes() {
        if which::which("git").is_err() {
            return;
        }
        let (_d, _remote, local, peer) = setup_overleaf_local_pair();
        let tokens = TokenStore::with_backend(Box::new(FailingBackend));
        tokens.set_token("olp_local_test").unwrap();
        let stashed = Mutex::new(None);

        // Remote advances with a new file while local has ONLY an untracked file.
        std::fs::write(peer.join("remote_update.tex"), "from remote\n").unwrap();
        run_git(&peer, &["add", "remote_update.tex"]);
        run_git(&peer, &["commit", "-q", "-m", "Remote update"]);
        run_git(&peer, &["push", "-q"]);

        std::fs::write(local.join("untracked_wip.tex"), "local untracked draft\n").unwrap();

        assert_eq!(
            overleaf_sync_blocking(&local, SyncStrategy::Auto, &tokens, &stashed).unwrap(),
            SyncOutcome::DirtyTree {
                staged: 0,
                unstaged: 0,
                untracked: 1,
            }
        );

        let synced =
            overleaf_sync_blocking(&local, SyncStrategy::StashAndSync, &tokens, &stashed).unwrap();
        assert!(
            matches!(
                synced,
                SyncOutcome::Synced {
                    restored_stash: true,
                    ..
                }
            ),
            "expected StashAndSync to stash and restore untracked-only changes, got {synced:?}"
        );
        assert!(local.join("remote_update.tex").is_file());
        assert_eq!(
            std::fs::read_to_string(local.join("untracked_wip.tex"))
                .unwrap()
                .replace("\r\n", "\n"),
            "local untracked draft\n"
        );
        let status = require_repo_status(&local).unwrap();
        assert!(
            status
                .untracked
                .iter()
                .any(|f| f.path == "untracked_wip.tex"),
            "restored file should remain untracked: {:?}",
            status.untracked
        );
        assert!(g::stash_list(&local).unwrap().is_empty());
    }
}
