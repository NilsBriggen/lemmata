#![cfg_attr(debug_assertions, allow(dead_code))]
//! One Lemmata at a time, and `lemmata://` links (Tauri's single-instance and deep-link plugins).
//!
//! The first instance listens on a localhost port and writes the port with a random token into a
//! file only the user can read. A second launch finds the file, connects, sends its arguments with
//! the token and quits; the first opens what they name and comes to the front.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FILE: &str = "instance";
/// Exists from the first launch until it listens: others wait instead of starting too.
const STARTING: &str = "instance.starting";

#[derive(serde::Serialize, serde::Deserialize)]
struct Launch {
    token: String,
    /// With the program name first, as `std::env::args` gives them.
    args: Vec<String>,
    cwd: String,
}

fn file(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// Hands this launch to a running Lemmata. True when one took it: this process should quit.
/// Launches that start together (a file manager opening several files) don't all become first:
/// one claims the start, the others wait for it to listen.
pub fn forward(dir: &Path, args: &[String], cwd: &Path) -> bool {
    if send(dir, args, cwd) {
        return true;
    }
    if claim_start(dir) {
        return false;
    }
    wait_for_first(dir, args, cwd, 30, Duration::from_millis(100))
}

/// A claim this old was left by a launch that never got to listen.
const STALE_AFTER: Duration = Duration::from_secs(10);
/// Serialises stale-claim takeover. Never deleted: removing a lockfile would let two launches
/// lock different files.
const TAKEOVER: &str = "instance.starting.lock";

/// Tries to become the launch that starts: true when this one holds `instance.starting` now.
///
/// A missing claim is taken with `create_new(true)`, which is atomic by itself. A stale claim
/// cannot be taken by "check, remove, create" (BUG-098): two launches that both saw it stale
/// would have the second remove the first's fresh claim, and both would start. The takeover
/// therefore runs under an OS advisory lock (`flock` / `LockFileEx`, released by the OS if the
/// holder dies), and staleness is checked again inside it. Only the launch holding the lock
/// removes a stale claim, and whoever follows finds the fresh one.
fn claim_start(dir: &Path) -> bool {
    let claim = dir.join(STARTING);
    let _ = std::fs::create_dir_all(dir);
    let try_claim = || {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&claim)
            .is_ok()
    };
    let is_stale = || {
        std::fs::metadata(&claim)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().map_or(true, |e| e >= STALE_AFTER))
    };
    if try_claim() {
        return true;
    }
    if !is_stale() {
        return false;
    }
    let Ok(lock) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(TAKEOVER))
    else {
        return false;
    };
    // The critical section is a few syscalls; the bound only keeps a wedged lock from hanging a
    // launch, which then falls back to waiting like any other.
    let mut locked = false;
    for _ in 0..100 {
        match lock.try_lock() {
            Ok(()) => {
                locked = true;
                break;
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::Error(_)) => return false,
        }
    }
    if !locked {
        return false;
    }
    // Under the lock: the claim may have been replaced by a fresh one while we waited.
    if is_stale() {
        let _ = std::fs::remove_file(&claim);
    }
    let won = try_claim();
    let _ = lock.unlock();
    won
}

/// Waits for the launch that claimed the start to listen, handing this one over meanwhile;
/// `tries` × `delay` bounds the wait. False when it never did.
fn wait_for_first(dir: &Path, args: &[String], cwd: &Path, tries: u32, delay: Duration) -> bool {
    for _ in 0..tries {
        std::thread::sleep(delay);
        if send(dir, args, cwd) {
            return true;
        }
        if !dir.join(STARTING).exists() {
            break;
        }
    }
    false
}

fn send(dir: &Path, args: &[String], cwd: &Path) -> bool {
    let Ok(text) = lemmata_env::fs::read_to_string(file(dir)) else {
        return false;
    };
    let Some((port, token)) = text.trim().split_once(' ') else {
        return false;
    };
    let Ok(port) = port.parse::<u16>() else {
        return false;
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    // A listener on localhost answers in well under a millisecond. Windows retries a refused
    // connection for about two seconds, so the wait for a Lemmata that is gone is kept short.
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(150)) else {
        return false;
    };
    let launch = Launch {
        token: token.to_owned(),
        args: args.to_vec(),
        cwd: cwd.to_string_lossy().into_owned(),
    };
    let Ok(line) = serde_json::to_string(&launch) else {
        return false;
    };
    if writeln!(s, "{line}").is_err() {
        return false;
    }
    // The running app answers "ok" once it has the request.
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut answer = String::new();
    BufReader::new(s).read_line(&mut answer).is_ok() && answer.trim() == "ok"
}

/// The token this process listens with, so quitting removes only its own file.
static OWN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Stops handing launches to this process: it is quitting, and the next Lemmata takes over
/// without first trying to reach this one. Leaves another instance's file alone.
pub fn release(dir: &Path) {
    let Some(own) = OWN.get() else { return };
    if lemmata_env::fs::read_to_string(file(dir)).is_ok_and(|t| t.trim().ends_with(own.as_str())) {
        let _ = std::fs::remove_file(file(dir));
    }
}

/// Maximum number of concurrent incoming launch-forwarding connections handled at once (`BUG-185`).
const MAX_CONCURRENT_CONNECTIONS: usize = 8;

/// RAII guard decrementing the active handler counter when a connection thread finishes or fails.
struct ActiveGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

fn try_acquire_slot(active: &std::sync::atomic::AtomicUsize, limit: usize) -> bool {
    active
        .try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |cur| (cur < limit).then_some(cur + 1),
        )
        .is_ok()
}

/// Becomes the instance others hand their launches to: `on` gets each one's arguments and folder.
pub fn listen(
    dir: &Path,
    on: impl Fn(Vec<String>, String) + Send + Sync + 'static,
) -> std::io::Result<()> {
    listen_with_limit(dir, MAX_CONCURRENT_CONNECTIONS, on)
}

fn listen_with_limit(
    dir: &Path,
    max_concurrent: usize,
    on: impl Fn(Vec<String>, String) + Send + Sync + 'static,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let token = token().ok_or_else(|| std::io::Error::other("no secure random source"))?;
    std::fs::create_dir_all(dir)?;
    write_private(&file(dir), &format!("{port} {token}"))?;
    let _ = std::fs::remove_file(dir.join(STARTING));
    let _ = OWN.set(token.clone());
    let shared = std::sync::Arc::new((token, on));
    let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let limit = max_concurrent.max(1);
    std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for s in listener.incoming().flatten() {
                if !try_acquire_slot(&active, limit) {
                    // Cap concurrent handler threads so rapid/stalled connects cannot exhaust OS threads.
                    drop(s);
                    continue;
                }
                let guard = ActiveGuard(active.clone());
                // Each on its own thread, so a client that stalls holds up nobody else.
                let shared = shared.clone();
                let _ = std::thread::Builder::new()
                    .name("instance-conn".into())
                    .spawn(move || {
                        let _guard = guard;
                        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut line = String::new();
                        let Ok(reader) = s.try_clone().map(BufReader::new) else {
                            return;
                        };
                        // A launch is a few hundred bytes: more is not one, and must not fill memory.
                        if reader.take(64 * 1024).read_line(&mut line).is_err() {
                            return;
                        }
                        // Only someone who could read the file (this user) may ask.
                        let Ok(launch) = serde_json::from_str::<Launch>(&line) else {
                            return;
                        };
                        if launch.token != shared.0 {
                            return;
                        }
                        let mut s = s;
                        let _ = writeln!(s, "ok");
                        (shared.1)(launch.args, launch.cwd);
                    });
            }
        })?;
    Ok(())
}

/// 32 bytes from the OS's secure random source, as hex. None if it can't give any: then no
/// instance listens, rather than one with a guessable token.
fn token() -> Option<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).ok()?;
    Some(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(text.as_bytes())
}

/// Formats an executable path as a quoted argument for a freedesktop `.desktop` `Exec=` entry,
/// escaping both general Desktop Entry string sequences and `Exec` quoting/field codes (`BUG-185`).
#[cfg(any(target_os = "linux", test))]
fn escape_desktop_exec_arg(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            // Per the freedesktop Desktop Entry Specification, general string unescaping runs
            // before Exec quoting, so `\` needs four backslashes (`\\\\`) and `"`, `$`, `` ` ``
            // need two backslashes (`\\"`, `\\$`, `` \\` ``). `%` is escaped as `%%`.
            '\\' => out.push_str(r"\\\\"),
            '"' => out.push_str(r#"\\""#),
            '$' => out.push_str(r"\\$"),
            '`' => out.push_str(r"\\`"),
            '%' => out.push_str("%%"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Makes this program the handler of `lemmata://` links, as the deep-link plugin did at start:
/// a `.desktop` entry and `xdg-mime` on Linux, the user's registry on Windows. macOS takes the
/// scheme from the app bundle.
pub fn register_scheme() {
    let Ok(bin) = std::env::current_exe() else {
        return;
    };
    #[cfg(target_os = "linux")]
    {
        // An AppImage registers itself, not the binary inside its mount.
        let exec = std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .unwrap_or(bin.clone());
        let name = format!(
            "{}-handler.desktop",
            bin.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "lemmata".into())
        );
        let Some(data) = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")))
        else {
            return;
        };
        let dir = data.join("applications");
        let exec_arg = escape_desktop_exec_arg(&exec.to_string_lossy());
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Lemmata\nExec={exec_arg} %u\nTerminal=false\nNoDisplay=true\nMimeType=x-scheme-handler/lemmata\n",
        );
        let path = dir.join(&name);
        if lemmata_env::fs::read_to_string(&path).ok().as_deref() != Some(entry.as_str()) {
            if std::fs::create_dir_all(&dir)
                .and_then(|_| std::fs::write(&path, &entry))
                .is_err()
            {
                return;
            }
            let run = |cmd: &str, args: &[&str]| {
                let mut c = std::process::Command::new(cmd);
                lemmata_env::host(&mut c);
                // Their complaints (a missing qtpaths, say) are no business of the app's output.
                let _ = c
                    .args(args)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            };
            run("update-desktop-database", &[&dir.to_string_lossy()]);
            run("xdg-mime", &["default", &name, "x-scheme-handler/lemmata"]);
        }
    }
    #[cfg(windows)]
    {
        let exe = bin.display().to_string();
        let key = r"HKCU\Software\Classes\lemmata";
        for (sub, name, value) in [
            ("", "", "URL:dev.briggen.lemmata protocol".to_owned()),
            ("", "URL Protocol", String::new()),
            (r"\DefaultIcon", "", format!("{exe},0")),
            (r"\shell\open\command", "", format!("\"{exe}\" \"%1\"")),
        ] {
            let mut c = std::process::Command::new("reg");
            c.arg("add").arg(format!("{key}{sub}")).arg("/f");
            if name.is_empty() {
                c.arg("/ve");
            } else {
                c.args(["/v", name]);
            }
            c.args(["/d", &value]);
            lemmata_tex::tectonic::no_window_std(&mut c);
            let _ = c.status();
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = bin;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_launch_that_starts_together_with_another_waits_for_it() {
        let dir = crate::testing::tempdir().unwrap();
        assert!(!forward(dir.path(), &["lemmata".into()], Path::new("/")));
        let (tx, rx) = mpsc::channel();
        let d = dir.path().to_path_buf();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            listen(&d, move |args, _| tx.send(args).unwrap()).unwrap();
        });
        let args = vec!["lemmata".to_owned(), "b.tex".to_owned()];
        assert!(
            forward(dir.path(), &args, Path::new("/")),
            "handed over, not a second window"
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), args);
    }

    #[test]
    fn a_second_launch_hands_over_its_arguments() {
        let dir = crate::testing::tempdir().unwrap();
        assert!(
            !forward(dir.path(), &["lemmata".into()], Path::new("/")),
            "nobody to hand to yet"
        );
        let (tx, rx) = mpsc::channel();
        listen(dir.path(), move |args, cwd| tx.send((args, cwd)).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file(dir.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "only the user reads the token");
        }
        let args = vec!["lemmata".to_owned(), "thesis/main.tex".to_owned()];
        assert!(forward(dir.path(), &args, Path::new("/home/x")));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            (args, "/home/x".to_owned())
        );
        // A wrong token is ignored.
        let text = std::fs::read_to_string(file(dir.path())).unwrap();
        let port = text.split(' ').next().unwrap();
        std::fs::write(file(dir.path()), format!("{port} wrong")).unwrap();
        assert!(!forward(dir.path(), &["lemmata".into()], Path::new("/")));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        // Quitting leaves another instance's file alone, and removes its own.
        release(dir.path());
        assert!(file(dir.path()).exists(), "not ours any more");
        std::fs::write(file(dir.path()), format!("{port} {}", OWN.get().unwrap())).unwrap();
        release(dir.path());
        assert!(!file(dir.path()).exists());
    }

    #[test]
    fn stale_starting_lockfile_is_atomically_reclaimed_for_concurrent_launches() {
        let dir = crate::testing::tempdir().unwrap();
        let claim = dir.path().join(STARTING);
        let f = std::fs::File::create(&claim).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        drop(f);

        // First launch removes the stale lockfile and atomically re-creates a fresh `instance.starting`.
        assert!(
            !forward(dir.path(), &["lemmata".into()], Path::new("/")),
            "first launch should claim start after stale lockfile"
        );
        assert!(
            claim.exists(),
            "winner must hold a fresh instance.starting lockfile until listen()"
        );

        // A second launch arriving while the first is still starting must wait and forward,
        // instead of launching a second competing window (BUG-098).
        let (tx, rx) = mpsc::channel();
        let d = dir.path().to_path_buf();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            listen(&d, move |args, _| tx.send(args).unwrap()).unwrap();
        });
        let args = vec!["lemmata".to_owned(), "second.tex".to_owned()];
        assert!(
            forward(dir.path(), &args, Path::new("/")),
            "second launch should forward to the winner"
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), args);
    }

    /// BUG-098: many launches see the same pre-aged claim at once; exactly one may take it.
    /// Repeated, because the old check/remove/create interleaving only hit now and then.
    #[test]
    fn concurrent_launches_on_a_stale_claim_have_exactly_one_winner() {
        const THREADS: usize = 16;
        for round in 0..40 {
            let dir = crate::testing::tempdir().unwrap();
            let claim = dir.path().join(STARTING);
            let f = std::fs::File::create(&claim).unwrap();
            f.set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
                .unwrap();
            drop(f);
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let (b, d) = (barrier.clone(), dir.path().to_path_buf());
                    std::thread::spawn(move || {
                        b.wait();
                        claim_start(&d)
                    })
                })
                .collect();
            let wins = handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .filter(|won| *won)
                .count();
            assert_eq!(wins, 1, "round {round}: exactly one launch may start");
            let age = std::fs::metadata(&claim)
                .and_then(|m| m.modified())
                .unwrap()
                .elapsed()
                .unwrap_or_default();
            assert!(
                age < STALE_AFTER,
                "the claim left is the winner's fresh one"
            );
        }
    }

    #[test]
    fn waiting_for_a_start_that_never_listens_times_out() {
        let dir = crate::testing::tempdir().unwrap();
        let claim = dir.path().join(STARTING);
        std::fs::write(&claim, "").unwrap();
        let start = std::time::Instant::now();
        assert!(
            !wait_for_first(
                dir.path(),
                &["lemmata".into()],
                Path::new("/"),
                3,
                Duration::from_millis(10)
            ),
            "a launch that never listens must not be waited for forever"
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        // The first launch gave up and removed its claim: the wait ends at once.
        std::fs::remove_file(&claim).unwrap();
        let start = std::time::Instant::now();
        assert!(!wait_for_first(
            dir.path(),
            &["lemmata".into()],
            Path::new("/"),
            100,
            Duration::from_millis(50)
        ));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn bug185_desktop_exec_arg_escapes_freedesktop_special_chars() {
        assert_eq!(
            escape_desktop_exec_arg("/usr/bin/lemmata"),
            "\"/usr/bin/lemmata\""
        );
        assert_eq!(
            escape_desktop_exec_arg("/home/user/My Apps/Lemmata 100% $1 \"a\" `b` \\c.AppImage"),
            r#""/home/user/My Apps/Lemmata 100%% \\$1 \\"a\\" \\`b\\` \\\\c.AppImage""#
        );
        assert_eq!(
            escape_desktop_exec_arg("/tmp/a\nb\rc\td"),
            r#""/tmp/a\nb\rc\td""#
        );
    }

    #[test]
    fn bug185_listen_caps_concurrent_connection_handlers() {
        assert_eq!(MAX_CONCURRENT_CONNECTIONS, 8);
        let dir = crate::testing::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        listen_with_limit(dir.path(), 2, move |args, _| {
            let _ = tx.send(args);
        })
        .unwrap();
        let text = std::fs::read_to_string(file(dir.path())).unwrap();
        let port: u16 = text.split(' ').next().unwrap().parse().unwrap();
        let addr = SocketAddr::from(([127, 0, 0, 1], port));

        // Hold both concurrent slots open with stalled clients that never send a newline.
        let c1 = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap();
        let c2 = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap();
        std::thread::sleep(Duration::from_millis(60));

        // While all 2 slots are occupied, a 3rd launch is rejected without spawning another thread.
        assert!(
            !send(
                dir.path(),
                &["lemmata".into(), "blocked.tex".into()],
                Path::new("/")
            ),
            "connections beyond the concurrency cap must be rejected"
        );

        // Once the stalled clients disconnect, slots are released and new launches succeed.
        drop(c1);
        drop(c2);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let ok_args = vec!["lemmata".to_owned(), "after.tex".to_owned()];
        while !send(dir.path(), &ok_args, Path::new("/")) {
            assert!(
                std::time::Instant::now() < deadline,
                "listener should accept again after stalled connections drop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), ok_args);
    }
}
