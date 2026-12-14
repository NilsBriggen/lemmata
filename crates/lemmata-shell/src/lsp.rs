//! Runs texlab for the open project and relays JSON-RPC between it and the
//! editor. Messages cross the IPC boundary as plain JSON strings; the
//! `Content-Length` framing stays on this side.

use crate::{Event, Sink};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Mutex;

pub struct Server {
    stdin: Arc<Mutex<ChildStdin>>,
    child: Child,
    /// Increases with every start, so the frontend can drop messages from
    /// a server that has since been replaced.
    pub generation: u64,
}

/// The texlab release Lemmata downloads on first use, and the checksums of its archives
/// (bump both with the version).
pub const TEXLAB_VERSION: &str = "v5.26.0";

fn texlab_asset() -> Option<(&'static str, &'static str)> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => (
            "x86_64-linux.tar.gz",
            "8697bd5e479d4584b14b7eed5c320c80ec4e1d91ebefbb6801e6bf38e9971300",
        ),
        ("linux", "aarch64") => (
            "aarch64-linux.tar.gz",
            "a85cdfcd22454b8d8550f4b0f0620c45ab51760f302fac7a12bc18a890f70f8c",
        ),
        ("macos", "x86_64") => (
            "x86_64-macos.tar.gz",
            "6091611f756b28e1a57612b130c196df4b0bb6e22dde5cf5d890578513397daf",
        ),
        ("macos", "aarch64") => (
            "aarch64-macos.tar.gz",
            "af7972ffd230711ba04ada9b69cc32ce9111d9196ba69538062872faefdbee56",
        ),
        ("windows", "x86_64") => (
            "x86_64-windows.zip",
            "cb028d44c3d2b85d36a2ed52d41a0ff43a341b1f04c500c56c4524c4eb72b316",
        ),
        _ => return None,
    })
}

fn exe_name() -> String {
    format!("texlab{}", std::env::consts::EXE_SUFFIX)
}

/// Where the downloaded texlab lives in the app's data folder.
pub fn downloaded_texlab(data: &Path) -> PathBuf {
    data.join("texlab").join(TEXLAB_VERSION).join(exe_name())
}

/// texlab next to our own executable (where a bundle puts the sidecar), the one downloaded
/// earlier, or one on PATH.
pub fn find_texlab(data: &Path) -> Option<PathBuf> {
    let exe = exe_name();
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(&exe)))
        .filter(|p| p.is_file())
        .or_else(|| Some(downloaded_texlab(data)).filter(|p| p.is_file()))
        .or_else(|| which::which("texlab").ok())
}

/// Downloads the pinned texlab into the data folder, checked against its checksum. Blocking.
pub fn install_texlab(data: &Path) -> Result<PathBuf, String> {
    use lemmata_tex::tectonic::{run_tool, sha256_hex};
    use std::ffi::OsString;
    let (asset, sum) = texlab_asset().ok_or("There is no texlab download for this computer.")?;
    let dest = downloaded_texlab(data);
    let dir = dest.parent().expect("a folder");
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let work = dir.join(format!(".download-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| {
        let archive = work.join("archive");
        let url = format!(
            "https://github.com/latex-lsp/texlab/releases/download/{TEXLAB_VERSION}/texlab-{asset}"
        );
        let args: Vec<OsString> = [
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--retry",
            "2",
            "--connect-timeout",
            "20",
            "--max-time",
            "300",
            "--output",
        ]
        .map(OsString::from)
        .into_iter()
        .chain([archive.clone().into(), url.into()])
        .collect();
        run_tool("curl", &args.iter().collect::<Vec<_>>())
            .map_err(|e| format!("Downloading texlab failed: {e}"))?;
        if !sha256_hex(&archive)
            .map_err(|e| e.to_string())?
            .eq_ignore_ascii_case(sum)
        {
            return Err(
                "The texlab download did not match its checksum, so it was discarded.".to_string(),
            );
        }
        // GNU tar needs -z for gzip; bsdtar (macOS, Windows) reads zip and ignores the flag.
        let flag = if asset.ends_with(".zip") {
            "-xf"
        } else {
            "-xzf"
        };
        let args: Vec<OsString> = vec![
            flag.into(),
            archive.into(),
            "-C".into(),
            work.clone().into(),
        ];
        run_tool("tar", &args.iter().collect::<Vec<_>>())
            .map_err(|e| format!("Unpacking texlab failed: {e}"))?;
        let bin = work.join(exe_name());
        if !bin.is_file() {
            return Err("The texlab download holds no texlab program.".to_string());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| e.to_string())?;
        }
        // Never delete a working texlab first: on Windows a running one holds its binary, so
        // the remove is silently ignored and the rename then fails after the download was
        // verified. The destination is versioned, so an existing binary is the same version and
        // can simply be kept.
        match std::fs::rename(&bin, &dest) {
            Ok(()) => {}
            Err(e) if dest.is_file() => {
                let _ = e;
            }
            Err(e) => return Err(e.to_string()),
        }
        Ok(dest.clone())
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// A `latexmk` that does nothing, put first on texlab's PATH for a project the user hasn't
/// trusted: texlab runs latexmk to read a latexmkrc it finds, and a latexmkrc is a Perl program.
/// On Windows it is the app itself under that name; `main` exits at once when started so.
pub fn latexmk_stub(data: &Path) -> std::io::Result<PathBuf> {
    static STUB_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = STUB_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = data.join("latexmk-stub");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let stub = dir.join("latexmk");
        let body = "#!/bin/sh\nexit 1\n";
        let ok = lemmata_env::fs::read_to_string(&stub).ok().as_deref() == Some(body)
            && std::fs::metadata(&stub).is_ok_and(|m| (m.permissions().mode() & 0o777) == 0o755);
        if !ok {
            // Stage with 0o755 before atomic rename so concurrent `lsp_start` calls and running
            // texlab instances never hit ETXTBSY or partial stub files (`BUG-049`).
            let mut staged = lemmata_env::fs::stage(&stub, body.as_bytes())?;
            staged.set_permissions(std::fs::Permissions::from_mode(0o755))?;
            staged.commit()?;
        }
    }
    #[cfg(windows)]
    {
        let stub = dir.join("latexmk.exe");
        let exe = std::env::current_exe()?;
        let same_content = std::fs::metadata(&stub)
            .ok()
            .zip(std::fs::metadata(&exe).ok())
            .is_some_and(|(a, b)| {
                a.len() == b.len()
                    && lemmata_tex::tectonic::sha256_hex(&stub).ok()
                        == lemmata_tex::tectonic::sha256_hex(&exe).ok()
            });
        if !same_content {
            lemmata_env::fs::copy_atomic(&exe, &stub)?;
        }
    }
    Ok(dir)
}

/// texlab's PATH: the stub first when the project isn't trusted, then the TeX folder (texlab runs
/// kpsewhich to find packages for completion), then the PATH Lemmata started with.
fn texlab_path(
    stub: Option<&Path>,
    tex_bin: Option<&Path>,
    inherited: Option<&std::ffi::OsStr>,
) -> Option<std::ffi::OsString> {
    let mut paths: Vec<PathBuf> = stub
        .into_iter()
        .chain(tex_bin)
        .map(Path::to_path_buf)
        .collect();
    if paths.is_empty() {
        return None;
    }
    if let Some(existing) = inherited {
        paths.extend(std::env::split_paths(existing));
    }
    std::env::join_paths(paths).ok()
}

pub async fn start(
    sink: Sink,
    root: &Path,
    data: &Path,
    tex_bin: Option<&Path>,
    trusted: bool,
    generation: u64,
) -> Result<Server, String> {
    // Without the stub texlab could run the project's latexmkrc: then it doesn't start at all.
    let stub = if trusted {
        None
    } else {
        Some(latexmk_stub(data).map_err(|e| {
            format!("texlab is off for this restricted project, as it couldn't be kept from running latexmk: {e}")
        })?)
    };
    let texlab = match find_texlab(data) {
        Some(t) => t,
        // First use: download it, off the async threads.
        None => {
            let data = data.to_owned();
            tokio::task::spawn_blocking(move || {
                // One download at a time: a second start (trust changed meanwhile) waits for the
                // first and finds texlab there, instead of deleting its half-written files.
                static INSTALLING: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
                match find_texlab(&data) {
                    Some(t) => Ok(t),
                    None => install_texlab(&data),
                }
            })
            .await
            .map_err(|e| e.to_string())??
        }
    };
    let mut cmd = Command::new(texlab);
    lemmata_env::host(cmd.as_std_mut());
    cmd.current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let host_path = lemmata_env::host_path();
    if let Some(path) = texlab_path(stub.as_deref(), tex_bin, host_path.as_deref()) {
        cmd.env("PATH", path);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let mut child = lemmata_env::proc::retry_executable_busy(|| cmd.spawn())
        .map_err(|e| format!("Could not start texlab: {e}"))?;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");

    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_message(&mut reader).await {
                Ok(Some(body)) => {
                    sink(Event::LspMessage { generation, body });
                }
                _ => {
                    sink(Event::LspExit { generation });
                    break;
                }
            }
        }
    });

    Ok(Server {
        stdin: Arc::new(Mutex::new(stdin)),
        child,
        generation,
    })
}

impl Server {
    pub async fn send(&self, body: &str) -> Result<(), String> {
        let mut stdin = self.stdin.lock().await;
        let frame = format!("Content-Length: {}\r\n\r\n{body}", body.len());
        stdin
            .write_all(frame.as_bytes())
            .await
            .map_err(|e| format!("texlab stopped: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("texlab stopped: {e}"))
    }

    /// Ends texlab and waits for it: on Windows its folder can't be moved while it runs there.
    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
    }
}

/// Reads one `Content-Length`-framed message. `Ok(None)` at end of stream.
async fn read_message<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<String>> {
    // A real header is a few dozen bytes; a corrupt or looping server must not grow it forever.
    const MAX_LINE: usize = 8 * 1024;
    const MAX_HEADER: usize = 64 * 1024;
    let mut length: Option<usize> = None;
    let mut total = 0;
    loop {
        let mut line = String::new();
        // Read at most MAX_LINE bytes: `read_line` alone would grow `line` without bound.
        let n = {
            let mut limited = reader.take(MAX_LINE as u64);
            limited.read_line(&mut line).await?
        };
        if n == 0 {
            return Ok(None);
        }
        total += n;
        if total > MAX_HEADER || (line.len() >= MAX_LINE && !line.ends_with('\n')) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "message header too large",
            ));
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok();
        }
    }
    let Some(len) = length else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "message without Content-Length",
        ));
    };
    // A message is far smaller; a wrong length must not allocate gigabytes.
    if len > 64 << 20 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    let mut buf = vec![0; len];
    reader.read_exact(&mut buf).await?;
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// texlab runs latexmk on a latexmkrc it finds, and a latexmkrc is a Perl program: for a
    /// restricted project it must only find the stub. Trusted, the same latexmkrc runs, which
    /// shows the test would notice. Needs texlab and latexmk; the CI job with TeX has both.
    #[cfg(unix)]
    #[tokio::test]
    async fn texlab_cannot_run_a_restricted_projects_latexmkrc() {
        if which::which("texlab").is_err() || which::which("latexmk").is_err() {
            return;
        }
        for trusted in [false, true] {
            let d = crate::test_support::tempdir().unwrap();
            let data = crate::test_support::tempdir().unwrap();
            let marker = d.path().join("marker");
            let main = "\\documentclass{article}\\begin{document}x\\end{document}\n";
            std::fs::write(d.path().join("main.tex"), main).unwrap();
            std::fs::write(
                d.path().join("latexmkrc"),
                format!("system('touch {}');\n", marker.display()),
            )
            .unwrap();
            let sink: Sink = Arc::new(|_| {});
            let server = start(sink, d.path(), data.path(), None, trusted, 1)
                .await
                .unwrap();
            let uri = format!("file://{}", d.path().display());
            let msg = |v: serde_json::Value| v.to_string();
            server
                .send(&msg(
                    serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {"processId": null, "rootUri": uri, "capabilities": {},
                    "workspaceFolders": [{"uri": uri, "name": "p"}]}}),
                ))
                .await
                .unwrap();
            server
                .send(&msg(
                    serde_json::json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
                ))
                .await
                .unwrap();
            server
                .send(&msg(
                    serde_json::json!({"jsonrpc": "2.0", "method": "textDocument/didOpen",
                    "params": {"textDocument": {"uri": format!("{uri}/main.tex"),
                    "languageId": "latex", "version": 1, "text": main}}}),
                ))
                .await
                .unwrap();
            let until = std::time::Instant::now()
                + std::time::Duration::from_secs(if trusted { 20 } else { 6 });
            while !marker.exists() && std::time::Instant::now() < until {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            server.stop().await;
            assert_eq!(marker.exists(), trusted, "trusted {trusted}");
        }
    }

    /// Downloads the real release; run by hand: `cargo test -p lemmata-shell -- --ignored texlab`.
    #[test]
    #[ignore]
    fn downloads_and_verifies_texlab() {
        let dir = crate::test_support::tempdir().unwrap();
        let bin = install_texlab(dir.path()).unwrap();
        assert!(bin.is_file());
        assert!(find_texlab(dir.path()).is_some());
        let out = std::process::Command::new(&bin)
            .arg("--version")
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("5.26"),
            "{out:?}"
        );
    }

    #[tokio::test]
    async fn reads_framed_messages() {
        let data =
            b"Content-Length: 7\r\nContent-Type: x\r\n\r\n{\"a\":1}Content-Length: 2\r\n\r\n{}";
        let mut r = BufReader::new(&data[..]);
        assert_eq!(
            read_message(&mut r).await.unwrap().as_deref(),
            Some("{\"a\":1}")
        );
        assert_eq!(read_message(&mut r).await.unwrap().as_deref(), Some("{}"));
        assert_eq!(read_message(&mut r).await.unwrap(), None);
        // A wrong length is an error, not a huge allocation.
        let mut r = BufReader::new(&b"Content-Length: 99999999999999\r\n\r\n{}"[..]);
        assert!(read_message(&mut r).await.is_err());

        // Header names are matched ASCII case-insensitively (`BUG-195`).
        let mixed = b"content-length: 7\r\n\r\n{\"a\":1}CONTENT-LENGTH: 2\r\n\r\n{}";
        let mut r = BufReader::new(&mixed[..]);
        assert_eq!(
            read_message(&mut r).await.unwrap().as_deref(),
            Some("{\"a\":1}")
        );
        assert_eq!(read_message(&mut r).await.unwrap().as_deref(), Some("{}"));
        assert_eq!(read_message(&mut r).await.unwrap(), None);

        // A header line that never ends is an error, not unbounded memory.
        let giant = vec![b'x'; 32 * 1024];
        let mut r = BufReader::new(&giant[..]);
        assert!(read_message(&mut r).await.is_err());
    }

    /// BUG-049: `latexmk_stub` writes atomically under concurrency and `texlab_path` works with
    /// cleaned `lemmata_env::host_path()` entries.
    #[test]
    fn latexmk_stub_is_atomic_under_concurrency_and_texlab_path_preserves_order() {
        let d = crate::test_support::tempdir().unwrap();
        let data = std::sync::Arc::new(d.path().to_path_buf());
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let data = data.clone();
                std::thread::spawn(move || latexmk_stub(&data).unwrap())
            })
            .collect();
        let stub_dir = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .next()
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let stub = stub_dir.join("latexmk");
            assert_eq!(
                std::fs::read_to_string(&stub).unwrap(),
                "#!/bin/sh\nexit 1\n"
            );
            assert_eq!(
                std::fs::metadata(&stub).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        // No leftover temp files beside the stub.
        let leftover: Vec<_> = std::fs::read_dir(&stub_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".lemmata-tmp"))
            .collect();
        assert!(leftover.is_empty(), "{leftover:?}");

        // `texlab_path` prepends stub and tex_bin before the cleaned inherited host PATH.
        let fake_tex = d.path().join("texbin");
        let cleaned = lemmata_env::changes(
            Some(std::ffi::OsStr::new("/tmp/app")),
            [(
                std::ffi::OsString::from("PATH"),
                std::ffi::OsString::from("/tmp/app/usr/bin:/usr/local/bin:/usr/bin"),
            )],
        )
        .into_iter()
        .find(|(k, _)| k == "PATH")
        .and_then(|(_, v)| v);
        let joined = texlab_path(Some(&stub_dir), Some(&fake_tex), cleaned.as_deref()).unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parts[0], stub_dir);
        assert_eq!(parts[1], fake_tex);
        assert!(
            !parts
                .iter()
                .any(|p| p.to_string_lossy().contains("/tmp/app"))
        );
    }
}
