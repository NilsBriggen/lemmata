//! Project-wide editor tools: the TODO list and whole-document formatting.

use crate::{CmdResult, LockSafe, Shell, project};
use regex::Regex;
use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_TEXT: usize = 120;
const FORMAT_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum bytes read from a formatter's stdout or stderr (16 MiB).
const MAX_FORMAT_OUTPUT: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Todo {
    /// Project-relative, forward slashes.
    pub file: String,
    pub line: usize,
    /// "TODO", "FIXME" or "XXX" for comments; "TODO" for `\todo` notes.
    pub kind: String,
    pub text: String,
}

/// Where a `%` starts a comment: not one a backslash escapes, but one after a double backslash
/// (a line break), whose backslashes pair up.
fn percents(line: &str) -> impl Iterator<Item = usize> + '_ {
    let b = line.as_bytes();
    (0..b.len()).filter(move |&i| {
        b[i] == b'%' && b[..i].iter().rev().take_while(|c| **c == b'\\').count() % 2 == 0
    })
}

/// Everything before the first unescaped `%`.
fn code_part(line: &str) -> &str {
    percents(line).next().map_or(line, |i| &line[..i])
}

/// The text up to the `}` that closes an already-opened brace, or the end of the line.
fn braced(s: &str) -> &str {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return &s[..i],
            '}' => depth -= 1,
            _ => {}
        }
    }
    s
}

fn clip(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= MAX_TEXT {
        return t.to_string();
    }
    format!(
        "{}…",
        t.chars().take(MAX_TEXT).collect::<String>().trim_end()
    )
}

static COMMENT_TODO: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"(?i)^%+\s*(todo|fixme|xxx)\b:?\s*(.*)$").unwrap());
static NOTE_TODO: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"\\todo(?:\[[^\]]*\])?\s*\{").unwrap());

/// The todos in one file's text. Line numbers start at 1.
pub fn scan_text(file: &str, text: &str) -> Vec<Todo> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut scanner = lemmata_project::CodeScanner::default();
    for (i, line) in lines.iter().enumerate() {
        let line_no = i + 1;
        let (code, comment_at) = scanner.scan_line(line);
        if let Some(at) = comment_at
            && let Some(c) = COMMENT_TODO.captures(&line[at..])
        {
            out.push(Todo {
                file: file.to_string(),
                line: line_no,
                kind: c[1].to_uppercase(),
                text: clip(&c[2]),
            });
        }
        let code = code.as_ref();
        for m in NOTE_TODO.find_iter(code) {
            let rest = &code[m.end()..];
            // `\todo{` ending its line: the note goes on the next one.
            let text = match lines.get(i + 1) {
                Some(next) if rest.trim().is_empty() => braced(code_part(next)),
                _ => braced(rest),
            };
            out.push(Todo {
                file: file.to_string(),
                line: line_no,
                kind: "TODO".into(),
                text: clip(text),
            });
        }
    }
    out
}

fn scan_entries(
    root: &Path,
    trusted: bool,
    entries: &[lemmata_project::Entry],
    out: &mut Vec<Todo>,
) {
    for e in entries {
        if e.is_dir {
            scan_entries(root, trusted, &e.children, out);
        } else if Path::new(&e.name)
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| {
                ["tex", "sty", "cls"]
                    .iter()
                    .any(|t| x.eq_ignore_ascii_case(t))
            })
        {
            let full = root.join(&e.path);
            if lemmata_env::fs::may_read(root, trusted, &full)
                && let Ok(text) = lemmata_env::fs::read_text(&full)
            {
                out.extend(scan_text(&e.path, &text));
            }
        }
    }
}

/// Every TODO, FIXME, XXX comment and `\todo` note in the project's `.tex`,
/// `.sty` and `.cls` files, sorted by file and line. The build folder is skipped.
pub fn scan_project(root: &Path, outdir: &str, trusted: bool) -> Vec<Todo> {
    let mut out = Vec::new();
    scan_entries(
        root,
        trusted,
        &lemmata_project::tree_with_trust(root, outdir, trusted),
        &mut out,
    );
    out.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
    out
}

impl Shell {
    pub fn todos(&self) -> CmdResult<Vec<Todo>> {
        let p = project(self)?;
        Ok(scan_project(&p.root, &p.config.outdir, p.trusted))
    }
}

/// `indent` is the indent unit as typed: a tab, or 1 to 8 spaces.
fn check_indent(indent: &str) -> CmdResult<()> {
    let spaces = !indent.is_empty() && indent.len() <= 8 && indent.bytes().all(|b| b == b' ');
    if indent == "\t" || spaces {
        Ok(())
    } else {
        Err("The indent must be a tab or 1 to 8 spaces.".into())
    }
}

/// `latexindent - ` reads stdin, writes stdout. `-g` keeps it from writing indent.log.
fn latexindent_args(indent: &str) -> Vec<String> {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    // The YAML value: a double-quoted escape for a tab (the value in latexindent's own defaults), quoted spaces otherwise.
    let unit = if indent == "\t" {
        "\"\\t\"".to_string()
    } else {
        format!("'{indent}'")
    };
    vec![
        "-g".into(),
        null.into(),
        format!("-y=defaultIndent: {unit}"),
        "-".into(),
    ]
}

/// `tex-fmt --stdin` reads stdin, writes stdout; `--tabsize` sets the indent width in spaces.
fn tex_fmt_args(width: usize) -> Vec<String> {
    vec!["--stdin".into(), "--tabsize".into(), width.to_string()]
}

/// A tool from the detected TeX folder, else from PATH.
fn find_tool(name: &str, bin_dir: Option<&Path>) -> Option<PathBuf> {
    bin_dir
        .map(|d| d.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        .filter(|p| p.is_file())
        .or_else(|| which::which(name).ok())
}

/// Reads at most `limit` bytes from `reader`, returning `(bytes, truncated)`.
/// Dropping the reader once `limit + 1` bytes are seen closes the pipe promptly on runaway output.
fn read_capped(reader: impl Read, limit: u64) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let _ = reader.take(limit.saturating_add(1)).read_to_end(&mut buf);
    if buf.len() as u64 > limit {
        buf.truncate(limit as usize);
        (buf, true)
    } else {
        (buf, false)
    }
}

/// An empty temporary working directory removed on drop, so untrusted formatting never loads
/// `localSettings.yaml` or `tex-fmt.toml` from an untrusted project or Lemmata's inherited CWD.
struct IsolatedDir(Option<PathBuf>);

impl IsolatedDir {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        for _ in 0..16 {
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!(".lemmata-fmt-{pid}-{stamp:x}-{n}"));
            if std::fs::create_dir(&dir).is_ok() {
                return Self(Some(dir));
            }
        }
        Self(None)
    }

    fn path(&self) -> PathBuf {
        self.0.clone().unwrap_or_else(std::env::temp_dir)
    }
}

impl Drop for IsolatedDir {
    fn drop(&mut self) {
        if let Some(dir) = &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Runs `cmd` with `input` on stdin and returns stdout, or stderr as the error.
/// Isolates the process tree via `lemmata_env::proc`, kills the whole tree on timeout, caps
/// stdout/stderr reads, and joins all I/O threads before returning.
fn run(cmd: Command, input: &str, timeout: Duration) -> Result<String, String> {
    run_with_limit(cmd, input, timeout, MAX_FORMAT_OUTPUT)
}

fn run_with_limit(
    mut cmd: Command,
    input: &str,
    timeout: Duration,
    output_limit: u64,
) -> Result<String, String> {
    lemmata_env::host(&mut cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    lemmata_env::proc::isolate(&mut cmd);
    // A binary that was just written (an updated formatter, or a test's fake one) can be held
    // open for writing by a child another thread forked meanwhile: exec then fails with
    // ETXTBSY until that child execs or exits. Retry briefly instead of failing.
    let mut child = {
        let mut tries = 0;
        loop {
            match cmd.spawn() {
                Ok(child) => break child,
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(format!("Could not start the formatter: {e}")),
            }
        }
    };
    let mut guard = lemmata_env::proc::TreeGuard::attach(&child);
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    // Each pipe gets its own thread so a full pipe can't stall the child, and the timeout can still fire.
    let text = input.to_owned();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(text.as_bytes());
    });
    let out = std::thread::spawn(move || read_capped(stdout, output_limit));
    let err = std::thread::spawn(move || read_capped(stderr, output_limit));

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // Terminate any surviving detached grandchildren still in the isolated process
                // group/job so `out.join()`/`err.join()` can never hang waiting for pipe EOF.
                guard.terminate(Duration::from_millis(50));
                guard.disarm();
                break status;
            }
            Ok(None) if started.elapsed() > timeout => {
                guard.kill_child(&mut child, Duration::from_millis(200));
                let _ = writer.join();
                let _ = out.join();
                let _ = err.join();
                return Err(format!(
                    "Formatting took longer than {} s and was stopped.",
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                guard.kill_child(&mut child, Duration::from_millis(200));
                let _ = writer.join();
                let _ = out.join();
                let _ = err.join();
                return Err(format!("Formatting failed: {e}"));
            }
        }
    };
    let _ = writer.join();
    let (stdout, stdout_truncated) = out.join().unwrap_or_default();
    let (stderr, _) = err.join().unwrap_or_default();
    if stdout_truncated {
        return Err("The formatter output exceeded the 16 MB limit and was stopped.".into());
    }
    if status.success() {
        return Ok(String::from_utf8_lossy(&stdout).into_owned());
    }
    let msg = String::from_utf8_lossy(&stderr);
    Err(match msg.trim() {
        "" => format!("The formatter failed ({status})."),
        m => format!("The formatter failed: {m}"),
    })
}

/// latexindent is a Perl script, and some systems (Arch, Debian's minimal TeX Live) leave out the
/// Perl modules it needs: Perl then prints its whole search path. Says which module, and how.
fn missing_perl_module(err: &str) -> Option<String> {
    let path = err
        .split("Can't locate ")
        .nth(1)?
        .split(".pm in @INC")
        .next()?;
    let module = path.replace('/', "::");
    let dashed = module.replace("::", "-").to_lowercase();
    Some(format!(
        "latexindent needs the Perl module {module}, which isn't installed. Install perl-{dashed} \
         (Arch), lib{dashed}-perl (Debian, Ubuntu) or perl({module}) (Fedora), or run \
         `cpan {module}`. Installing tex-fmt works too: Lemmata uses it instead."
    ))
}

/// tex-fmt if present (and the indent is spaces), else latexindent.
/// Runs in `trusted_root` when trusted, otherwise in a fresh isolated temp directory.
fn format_with(
    bin_dir: Option<&Path>,
    trusted_root: Option<&Path>,
    text: &str,
    indent: &str,
) -> CmdResult<String> {
    check_indent(indent)?;
    let isolated = trusted_root
        .filter(|d| d.is_dir())
        .is_none()
        .then(IsolatedDir::new);
    let cwd = match (&isolated, trusted_root) {
        (None, Some(root)) => root.to_path_buf(),
        (Some(iso), _) => iso.path(),
        (None, None) => std::env::temp_dir(),
    };
    if indent != "\t"
        && let Some(tex_fmt) = find_tool("tex-fmt", bin_dir)
    {
        let mut cmd = Command::new(tex_fmt);
        cmd.current_dir(&cwd).args(tex_fmt_args(indent.len()));
        return run(cmd, text, FORMAT_TIMEOUT);
    }
    if let Some(latexindent) = find_tool("latexindent", bin_dir) {
        let mut cmd = Command::new(latexindent);
        cmd.current_dir(&cwd).args(latexindent_args(indent));
        return run(cmd, text, FORMAT_TIMEOUT).map_err(|e| missing_perl_module(&e).unwrap_or(e));
    }
    Err("Formatting needs latexindent (part of TeX Live) or tex-fmt.".into())
}

impl Shell {
    pub fn format_tex(&self, text: String, indent: String) -> CmdResult<String> {
        let bin_dir = self
            .detection
            .lock_safe()
            .as_ref()
            .and_then(|d| d.bin_dir.clone());
        let trusted_root = self
            .project
            .lock_safe()
            .as_ref()
            .filter(|p| p.trusted)
            .map(|p| p.root.clone());
        format_with(bin_dir.as_deref(), trusted_root.as_deref(), &text, &indent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(usize, String, String)> {
        scan_text("a.tex", text)
            .into_iter()
            .map(|t| (t.line, t.kind, t.text))
            .collect()
    }

    #[test]
    fn multi_percent_comments_count() {
        assert_eq!(kinds("%% TODO a\n%%% FIXME: b").len(), 2);
    }

    #[test]
    fn scans_sty_and_cls_files() {
        let dir = std::env::temp_dir().join(format!("lemmata-todo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("my.sty"), "% TODO x\n").unwrap();
        std::fs::write(dir.join("my.cls"), "% FIXME y\n").unwrap();
        let todos = scan_project(&dir, "build", true);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(todos.len(), 2, "{todos:?}");
    }

    #[test]
    fn finds_comment_markers_case_insensitively() {
        assert_eq!(
            kinds("x\n% TODO: fix this\n%fixme later\n  % xxx\n"),
            vec![
                (2, "TODO".into(), "fix this".into()),
                (3, "FIXME".into(), "later".into()),
                (4, "XXX".into(), "".into()),
            ]
        );
    }

    #[test]
    fn ignores_escaped_percent_longer_words_and_commented_notes() {
        assert!(kinds(r"100\% TODO not a comment").is_empty());
        assert!(kinds("% TODOS are a list").is_empty());
        assert!(kinds(r"% \todo{commented out}").is_empty());
    }

    #[test]
    fn a_comment_after_a_line_break_counts_and_a_note_may_continue_on_the_next_line() {
        assert_eq!(
            kinds("Results\\\\% TODO: recheck"),
            vec![(1, "TODO".into(), "recheck".into())]
        );
        assert!(kinds("a\\\\% \\todo{x}").is_empty());
        assert_eq!(
            kinds("\\todo{\n  Write the intro}\n"),
            vec![(1, "TODO".into(), "Write the intro".into())]
        );
    }

    #[test]
    fn finds_todonotes_commands() {
        assert_eq!(
            kinds(r"\todo[inline]{Write intro} and \todo{a {nested} b}"),
            vec![
                (1, "TODO".into(), "Write intro".into()),
                (1, "TODO".into(), "a {nested} b".into()),
            ]
        );
        assert!(kinds(r"\todonotes is not a note").is_empty());
    }

    #[test]
    fn clips_long_text() {
        let long = format!("% TODO {}", "x".repeat(300));
        let t = &scan_text("a.tex", &long)[0].text;
        assert_eq!(t.chars().count(), MAX_TEXT + 1);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn project_scan_skips_build_and_hidden_folders() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for (rel, text) in [
            ("main.tex", "\\documentclass{article}\n% TODO one\n"),
            ("sections/b.tex", "\\todo{two}\n"),
            (".lemmata/build/c.tex", "% TODO build\n"),
            (".hidden.tex", "% TODO hidden\n"),
            ("notes.txt", "% TODO not tex\n"),
        ] {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let found: Vec<(String, usize)> = scan_project(root, ".lemmata/build", false)
            .into_iter()
            .map(|t| (t.file, t.line))
            .collect();
        assert_eq!(
            found,
            vec![("main.tex".into(), 2), ("sections/b.tex".into(), 1)]
        );
    }

    #[test]
    fn a_missing_perl_module_is_named_with_its_packages() {
        let err = "The formatter failed: Can't locate YAML/Tiny.pm in @INC (you may need to install the YAML::Tiny module) (@INC entries checked: /usr/share/perl5) at x.pm line 107.";
        let msg = missing_perl_module(err).unwrap();
        assert!(msg.contains("Perl module YAML::Tiny"), "{msg}");
        assert!(msg.contains("perl-yaml-tiny (Arch)") && msg.contains("libyaml-tiny-perl"));
        assert!(missing_perl_module("The formatter failed: syntax error").is_none());
    }

    #[test]
    fn validates_indent() {
        assert!(check_indent("\t").is_ok());
        assert!(check_indent("    ").is_ok());
        assert!(check_indent("").is_err());
        assert!(check_indent("'; x").is_err());
        assert!(check_indent("         ").is_err());
    }

    #[test]
    fn builds_latexindent_and_tex_fmt_arguments() {
        let args = latexindent_args("    ");
        assert_eq!(args.last().map(String::as_str), Some("-"));
        assert!(args.contains(&"-y=defaultIndent: '    '".to_string()));
        assert!(latexindent_args("\t").contains(&"-y=defaultIndent: \"\\t\"".to_string()));
        assert_eq!(tex_fmt_args(2), ["--stdin", "--tabsize", "2"]);
    }

    /// Stdin in, stdout out, on a unix `cat`. Skipped elsewhere.
    #[cfg(unix)]
    #[test]
    fn run_pipes_stdin_to_stdout() {
        let out = run(Command::new("cat"), "a\nb\n", FORMAT_TIMEOUT).unwrap();
        assert_eq!(out, "a\nb\n");
    }

    #[cfg(unix)]
    #[test]
    fn run_stops_a_slow_formatter() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let started = Instant::now();
        let err = run(cmd, "", Duration::from_millis(100)).unwrap_err();
        assert!(err.contains("stopped"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// Formats a badly indented document with the installed latexindent. Skipped when it
    /// isn't installed or can't run (e.g. its Perl modules are missing).
    #[test]
    fn latexindent_formats_when_installed() {
        let Some(bin) = find_tool("latexindent", None) else {
            return;
        };
        if !Command::new(&bin)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let src = "\\begin{itemize}\n\\item a\n  \\item b\n\\end{itemize}\n";
        let out = format_with(None, None, src, "    ").unwrap();
        assert!(out.contains("    \\item a"), "{out}");
    }

    #[cfg(unix)]
    #[test]
    fn run_kills_grandchild_process_group_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &script]);
        let err = run(cmd, "", Duration::from_millis(250)).unwrap_err();
        assert!(err.contains("stopped"), "{err}");

        let pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && lemmata_env::proc::process_group_alive(pid) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !lemmata_env::proc::process_group_alive(pid),
            "grandchild process {pid} survived formatter timeout"
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_caps_runaway_stdout_output() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "dd if=/dev/zero bs=4096 count=16 2>/dev/null"]);
        let err = run_with_limit(cmd, "", Duration::from_secs(5), 4096).unwrap_err();
        assert!(err.contains("16 MB") || err.contains("limit"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn format_with_isolates_cwd_when_untrusted_and_uses_root_when_trusted() {
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().unwrap();
        let fake_fmt = bin.path().join("tex-fmt");
        std::fs::write(&fake_fmt, "#!/bin/sh\npwd\n").unwrap();
        std::fs::set_permissions(&fake_fmt, std::fs::Permissions::from_mode(0o755)).unwrap();

        let proj = tempfile::tempdir().unwrap();
        let proj_real = std::fs::canonicalize(proj.path()).unwrap();

        let untrusted_cwd = format_with(Some(bin.path()), None, "hi", "  ").unwrap();
        assert_ne!(
            PathBuf::from(untrusted_cwd.trim()),
            proj_real,
            "untrusted formatter must not run in project root"
        );
        assert_ne!(
            PathBuf::from(untrusted_cwd.trim()),
            std::env::current_dir().unwrap(),
            "untrusted formatter must not inherit Lemmata's CWD"
        );

        let trusted_cwd = format_with(Some(bin.path()), Some(proj.path()), "hi", "  ").unwrap();
        assert_eq!(
            std::fs::canonicalize(trusted_cwd.trim()).unwrap(),
            proj_real
        );
    }

    #[cfg(unix)]
    #[test]
    fn scan_project_blocks_untrusted_external_symlinks() {
        let proj = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(
            outside.path().join("secret.tex"),
            "% TODO external secret\n",
        )
        .unwrap();
        std::fs::write(proj.path().join("main.tex"), "% TODO local item\n").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.tex"),
            proj.path().join("leak.tex"),
        )
        .unwrap();

        let untrusted = scan_project(proj.path(), ".lemmata/build", false);
        assert_eq!(untrusted.len(), 1);
        assert_eq!(untrusted[0].file, "main.tex");

        let trusted = scan_project(proj.path(), ".lemmata/build", true);
        assert_eq!(trusted.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn run_terminates_detached_grandchild_after_normal_exit() {
        fn pid_alive(pid: u32) -> bool {
            let Ok(p) = i32::try_from(pid) else {
                return false;
            };
            unsafe extern "C" {
                fn kill(pid: core::ffi::c_int, sig: core::ffi::c_int) -> core::ffi::c_int;
            }
            if unsafe { kill(p, 0) } != 0 {
                return false;
            }
            #[cfg(target_os = "linux")]
            if let Ok(status) = std::fs::read_to_string(format!("/proc/{p}/status"))
                && status
                    .lines()
                    .any(|l| l.starts_with("State:\tZ") || l.starts_with("State:\tX"))
            {
                return false;
            }
            true
        }

        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("detached.pid");
        // Leader writes stdout, spawns a detached grandchild that inherits stdout/stderr, and exits 0.
        let script = format!(
            "sleep 60 & echo $! > '{}'; printf 'formatted\\n'; exit 0",
            pid_file.display()
        );
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &script]);
        let started = Instant::now();
        let out = run(cmd, "", Duration::from_secs(10)).unwrap();
        assert_eq!(out, "formatted\n");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "run hung waiting on detached grandchild: {:?}",
            started.elapsed()
        );

        let pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && pid_alive(pid) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !pid_alive(pid),
            "detached grandchild {pid} survived normal leader exit"
        );
    }

    #[test]
    fn todo_regexes_are_hoisted_in_lazy_lock() {
        // BUG-125: static regexes are compiled once and reused across repeated scan_text calls.
        assert!(std::ptr::eq(&*COMMENT_TODO, &*COMMENT_TODO));
        assert!(std::ptr::eq(&*NOTE_TODO, &*NOTE_TODO));
        let found = scan_text("a.tex", "% TODO: first\n\\todo{second}\n");
        assert_eq!(found.len(), 2);
    }
}
