//! A PDF of the changes since a snapshot or Git revision: the old tree is
//! unpacked, `latexdiff` marks the differences from there to the current files,
//! and latexmk compiles that.

use crate::{Error, History, Result, no_window};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Below the project folder; the old tree, `diff.tex`, `diff.pdf` and logs go here.
pub const LATEXDIFF_DIR: &str = ".lemmata/build/latexdiff";

/// Per-file extraction cap when streaming blobs out of a snapshot (`BUG-138` part 2).
const MAX_EXTRACT_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Total extraction cap across all files in a snapshot (`BUG-138` part 2).
const MAX_EXTRACT_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

/// Controls which `latexdiff` flags are used when generating `diff.tex` (`OV-3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffMode {
    /// Default mode: `--allow-spaces --flatten`.
    #[default]
    Default,
    /// Safer math & citation markup (`--math-markup=0 --disable-citation-markup`) for complex
    /// equations or citation styles that break default markup.
    SafeMath,
    /// Main-file-only diff omitting `--flatten` (for `\subfile` or complex `\input` setups).
    NoFlatten,
}

pub struct Tools<'a> {
    pub latexdiff: &'a Path,
    pub latexmk: &'a Path,
    /// latexmk's engine flag: `-pdf`, `-xelatex` or `-lualatex`.
    pub engine_flag: &'a str,
    /// How packages are installed here, for the hint when one is missing.
    pub installer: Option<lemmata_pkgmap::Installer<'a>>,
    /// Extra latexmk arguments (MiKTeX's unattended package installs).
    pub extra_args: Vec<OsString>,
    /// Folders put first on PATH: the TeX bin folder, Perl's.
    pub path_dirs: Vec<PathBuf>,
    pub timeout: Duration,
}

/// `latexdiff` in the TeX folder, else on PATH.
pub fn find_latexdiff(bin_dir: Option<&Path>) -> Option<PathBuf> {
    let names = ["latexdiff", "latexdiff.exe", "latexdiff.bat"];
    bin_dir
        .and_then(|d| names.iter().map(|n| d.join(n)).find(|p| p.is_file()))
        .or_else(|| which::which("latexdiff").ok())
}

pub const MISSING_LATEXDIFF: &str = "latexdiff isn't installed. It ships with TeX Live: install it with `tlmgr install latexdiff`, or the distribution's package (Debian/Ubuntu: texlive-extra-utils, Fedora: texlive-latexdiff, Arch: texlive-binextra). With MiKTeX, install the latexdiff package; it also needs Perl.";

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

impl History {
    /// Writes every regular file the project had in snapshot `id` below `dest`
    /// (emptied first) using a single `git cat-file --batch` stream with per-file
    /// (`16 MiB`) and total (`128 MiB`) byte caps (`BUG-138` part 2). Returns how many files.
    pub fn extract_tree(&self, id: &str, dest: &Path) -> Result<usize> {
        self.extract_tree_with_limits(id, dest, MAX_EXTRACT_FILE_BYTES, MAX_EXTRACT_TOTAL_BYTES)
    }

    fn extract_tree_with_limits(
        &self,
        id: &str,
        dest: &Path,
        max_file_bytes: u64,
        max_total_bytes: u64,
    ) -> Result<usize> {
        let id = crate::valid_rev(id)?;
        let listed = self.run(&["ls-tree", "-r", "-z", id, "--", "."])?;
        let mut entries: Vec<(String, String, PathBuf)> = Vec::new();
        for entry in listed.split('\0').filter(|s| !s.is_empty()) {
            let Some((meta, path)) = entry.split_once('\t') else {
                continue;
            };
            let mut parts = meta.split_whitespace();
            let (Some(mode), Some(obj_type), Some(oid)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            // Skip `120000` symlinks, `160000` gitlinks (submodules / nested repos), and non-blobs.
            if mode == "120000" || mode == "160000" || obj_type != "blob" {
                continue;
            }
            if !(40..=64).contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            // `ls-tree` only lists names inside the folder; checked again where the file goes.
            let Some(rel) = lemmata_env::fs::inside_rel(path) else {
                continue;
            };
            entries.push((oid.to_string(), path.to_string(), rel));
        }

        reset_dir(dest)?;
        if entries.is_empty() {
            return Ok(0);
        }

        let mut cmd = self.cmd();
        cmd.args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        lemmata_env::proc::isolate(&mut cmd);
        let mut child = cmd.spawn()?;
        let mut guard = lemmata_env::proc::TreeGuard::attach(&child);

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
        let stream_result: Result<usize> = (|| {
            let mut reader = BufReader::new(stdout);
            let mut header = String::new();
            let mut total_bytes: u64 = 0;
            let mut count = 0usize;
            let mut chunk = [0u8; 32 * 1024];

            for (oid, raw_path, rel) in &entries {
                header.clear();
                let n = reader.read_line(&mut header)?;
                if n == 0 {
                    return Err(Error::Git(format!(
                        "cat-file --batch ended unexpectedly while reading {raw_path}"
                    )));
                }
                let trimmed = header.trim_end_matches(['\r', '\n']);
                let mut fields = trimmed.split(' ');
                let (Some(resp_oid), Some(resp_type), Some(size_str), None) =
                    (fields.next(), fields.next(), fields.next(), fields.next())
                else {
                    return Err(Error::Git(format!(
                        "cat-file --batch could not read {raw_path}: {trimmed}"
                    )));
                };
                if resp_oid != oid || resp_type != "blob" {
                    return Err(Error::Git(format!(
                        "unexpected object for {raw_path}: {trimmed}"
                    )));
                }
                let size: u64 = size_str.parse().map_err(|_| {
                    Error::Git(format!("invalid blob size for {raw_path}: {size_str}"))
                })?;
                if size > max_file_bytes {
                    return Err(Error::Git(format!(
                        "file {raw_path} exceeds the {max_file_bytes}-byte extraction limit ({size} bytes)"
                    )));
                }
                let Some(next_total) = total_bytes
                    .checked_add(size)
                    .filter(|&t| t <= max_total_bytes)
                else {
                    return Err(Error::Git(format!(
                        "snapshot tree exceeds the {max_total_bytes}-byte total extraction limit"
                    )));
                };
                total_bytes = next_total;

                let to = dest.join(rel);
                if let Some(dir) = to.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let mut out = BufWriter::new(std::fs::File::create(&to)?);
                let mut remaining = size;
                while remaining > 0 {
                    let want = (remaining as usize).min(chunk.len());
                    let got = reader.read(&mut chunk[..want])?;
                    if got == 0 {
                        return Err(Error::Git(format!(
                            "cat-file --batch truncated blob for {raw_path}"
                        )));
                    }
                    out.write_all(&chunk[..got])?;
                    remaining -= got as u64;
                }
                out.flush()?;

                let mut sep = [0u8; 1];
                reader.read_exact(&mut sep)?;
                if sep[0] != b'\n' {
                    return Err(Error::Git(
                        "malformed cat-file --batch output (missing record separator)".into(),
                    ));
                }
                count += 1;
            }
            Ok(count)
        })();

        match stream_result {
            Ok(count) => {
                let _ = writer_handle.join();
                let status = child.wait()?;
                guard.disarm();
                let stderr_text = stderr_handle.join().unwrap_or_default();
                if !status.success() {
                    let _ = std::fs::remove_dir_all(dest);
                    return Err(Error::Git(stderr_text.trim().to_string()));
                }
                Ok(count)
            }
            Err(err) => {
                guard.kill_child(&mut child, Duration::from_millis(200));
                let _ = writer_handle.join();
                let _ = stderr_handle.join();
                let _ = std::fs::remove_dir_all(dest);
                Err(err)
            }
        }
    }
}

/// Runs `cmd` with its output going to files, killing it after `timeout`.
fn run(mut cmd: Command, out: &Path, err: &Path, timeout: Duration) -> Result<bool> {
    let custom_path = cmd
        .get_envs()
        .find(|(k, _)| *k == std::ffi::OsStr::new("PATH"))
        .and_then(|(_, v)| v.map(std::ffi::OsStr::to_os_string));
    cmd.stdin(Stdio::null())
        .stdout(std::fs::File::create(out)?)
        .stderr(std::fs::File::create(err)?);
    no_window(&mut cmd);
    if let Some(p) = custom_path {
        cmd.env("PATH", p);
    }
    // A group of its own, so a timeout can stop latexmk and the engine it started.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd.spawn().map_err(|e| {
        Error::Tool(format!(
            "Couldn't start {}: {e}",
            Path::new(cmd.get_program()).display()
        ))
    })?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if started.elapsed() > timeout {
            #[cfg(unix)]
            {
                let pgid = format!("-{}", child.id());
                let kill_ok = lemmata_env::host(&mut Command::new("kill"))
                    .args(["-KILL", "--", &pgid])
                    .status()
                    .is_ok_and(|s| s.success());
                if !kill_ok {
                    for bin in ["/bin/kill", "/usr/bin/kill"] {
                        if Path::new(bin).is_file() {
                            let _ = lemmata_env::host(&mut Command::new(bin))
                                .args(["-KILL", "--", &pgid])
                                .status();
                            break;
                        }
                    }
                }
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
            return Err(Error::Tool(format!(
                "Making the PDF of the changes took longer than {} seconds and was stopped.",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn last_lines(text: &str) -> String {
    let lines: Vec<_> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

fn read(path: &Path) -> String {
    lemmata_env::fs::read_text(path).unwrap_or_default()
}

/// Why the diff document didn't compile, in plain words. A missing package says how to install it.
fn explain_tex_failure(
    log: &str,
    latexmk_out: &str,
    installer: Option<lemmata_pkgmap::Installer>,
) -> String {
    let first = lemmata_log::parse(log)
        .into_iter()
        .find(|d| d.severity == lemmata_log::Severity::Error);
    let Some(d) = first else {
        return format!(
            "The PDF of the changes couldn't be made. {}",
            last_lines(latexmk_out)
        );
    };
    if let lemmata_log::Kind::MissingFile { name } = &d.kind {
        let fix = installer.and_then(|i| lemmata_pkgmap::fix_for(name, i));
        let how = match fix.as_ref().map(|f| (&f.explanation, &f.command)) {
            Some((why, Some(cmd))) => format!("{why} Install it with `{cmd}` and try again."),
            Some((why, None)) => format!("{why} Install it and try again."),
            None => match lemmata_pkgmap::lookup(name) {
                Some(p) => format!(
                    "It is part of the TeX Live package \"{}\". Install that with your TeX distribution and try again.",
                    p.package
                ),
                None => "Install it with your TeX distribution and try again.".into(),
            },
        };
        return format!(
            "The PDF of the changes needs {name}, which isn't installed. latexdiff's markup uses it. {how}"
        );
    }
    let hint = d.hint.map(|h| format!(" {h}")).unwrap_or_default();
    format!(
        "The PDF of the changes couldn't be made. TeX says: {}{hint}",
        d.message
    )
}

/// Why latexdiff itself failed, in plain words.
fn explain_latexdiff_failure(stderr: &str) -> String {
    if let Some(module) = stderr
        .split("Can't locate ")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
    {
        return format!(
            "latexdiff couldn't run because its Perl module {module} is missing. Reinstall latexdiff or Perl with your package manager so that the module is available."
        );
    }
    format!("latexdiff failed. {}", last_lines(stderr))
}

/// Marks the changes between the snapshot already unpacked at
/// `root/LATEXDIFF_DIR/old` (see `History::extract_tree`) and the current
/// files, starting from the main file `main` (relative to `root`), and
/// compiles the result. Returns the PDF's path. Unpacked files are removed afterwards.
pub fn latexdiff_pdf(root: &Path, main: &Path, tools: &Tools) -> Result<PathBuf> {
    latexdiff_pdf_with_mode(root, main, DiffMode::Default, tools)
}

/// Like [`latexdiff_pdf`], using `mode` to select `latexdiff` flags (e.g., [`DiffMode::SafeMath`]
/// or [`DiffMode::NoFlatten`]). Unpacked files are removed afterwards.
pub fn latexdiff_pdf_with_mode(
    root: &Path,
    main: &Path,
    mode: DiffMode,
    tools: &Tools,
) -> Result<PathBuf> {
    let work = PathBuf::from(LATEXDIFF_DIR);
    let old_dir = work.join("old");
    let result = latexdiff_from_tree(root, &old_dir, main, &work, mode, tools);
    for side in ["old", "new", "staged-old"] {
        let _ = std::fs::remove_dir_all(root.join(&work).join(side));
    }
    result
}

/// Marks the changes between an already-extracted tree at `old_dir` (e.g. from
/// `lemmata_git::extract_tree` or `History::extract_tree`) and the current files under `root`,
/// starting from `main` (relative to `root`), writing `diff.tex`, `diff.pdf`, and logs into
/// `out_dir`.
///
/// Temporary staging directories inside `out_dir` are cleaned up afterwards; `old_dir` itself is
/// preserved so callers can retry with [`DiffMode::SafeMath`] or [`DiffMode::NoFlatten`] without
/// re-extracting.
pub fn latexdiff_from_tree(
    root: &Path,
    old_dir: &Path,
    main: &Path,
    out_dir: &Path,
    mode: DiffMode,
    tools: &Tools,
) -> Result<PathBuf> {
    let main_rel = main
        .to_str()
        .map(|s| s.replace(std::path::MAIN_SEPARATOR, "/"))
        .and_then(|s| lemmata_env::fs::inside_rel(&s))
        .ok_or_else(|| {
            Error::Tool(format!(
                "{} is outside the project, so it cannot be compared.",
                main.display()
            ))
        })?;
    let main = main_rel.as_path();
    let abs_old = if old_dir.is_absolute() {
        old_dir.to_path_buf()
    } else {
        root.join(old_dir)
    };
    let abs_out = if out_dir.is_absolute() {
        out_dir.to_path_buf()
    } else {
        root.join(out_dir)
    };
    if !abs_old.join(main).is_file() {
        return Err(Error::Tool(format!(
            "{} didn't exist yet in that snapshot, so there is nothing to compare it with.",
            main.display()
        )));
    }
    if !root.join(main).is_file() {
        return Err(Error::Tool(format!(
            "{} doesn't exist any more, so there is nothing to compare the snapshot with.",
            main.display()
        )));
    }
    std::fs::create_dir_all(&abs_out)?;
    let work_arg = if out_dir.is_relative() {
        out_dir.to_path_buf()
    } else if let Ok(rel) = abs_out.strip_prefix(root) {
        rel.to_path_buf()
    } else {
        abs_out.clone()
    };
    let result = diff_and_compile(root, &abs_old, main, &work_arg, &abs_out, mode, tools);
    for side in ["new", "staged-old"] {
        let _ = std::fs::remove_dir_all(abs_out.join(side));
    }
    result
}

/// Name of the main file's copy at the top of a staged folder.
const STAGED_MAIN: &str = "lemmata-main.tex";

/// latexdiff looks for `\input` files next to the main file, TeX next to the project folder (where
/// latexmk runs). With the main file in a subfolder the two differ, so each side's .tex files get a
/// folder of their own with the main file at its top. Returns the staged old and new main files
/// (relative to `root` when `work_arg` is relative).
fn stage_trees(
    root: &Path,
    abs_old: &Path,
    main: &Path,
    work_arg: &Path,
    abs_out: &Path,
) -> Result<(PathBuf, PathBuf)> {
    let staged_old = abs_out.join("staged-old");
    let staged_new = abs_out.join("new");
    let _ = std::fs::remove_dir_all(&staged_old);
    let _ = std::fs::remove_dir_all(&staged_new);
    copy_tex_files(abs_old, &staged_old)?;
    copy_tex_files(root, &staged_new)?;
    lemmata_env::fs::copy(abs_old.join(main), staged_old.join(STAGED_MAIN))?;
    lemmata_env::fs::copy(root.join(main), staged_new.join(STAGED_MAIN))?;
    Ok((
        work_arg.join("staged-old").join(STAGED_MAIN),
        work_arg.join("new").join(STAGED_MAIN),
    ))
}

/// Builds the CLI flags passed to `latexdiff` before the old and new input paths.
fn latexdiff_args(mode: DiffMode, encoding: &str) -> Vec<String> {
    let mut args = vec!["--allow-spaces".to_string()];
    match mode {
        DiffMode::Default => {
            args.push("--flatten".to_string());
        }
        DiffMode::SafeMath => {
            args.push("--flatten".to_string());
            args.push("--math-markup=0".to_string());
            args.push("--disable-citation-markup".to_string());
        }
        DiffMode::NoFlatten => {}
    }
    args.push(format!("--encoding={encoding}"));
    args.push("--".to_string());
    args
}

/// Copies the .tex files below `from` to `to`, keeping the folder structure. Folders starting
/// with a dot (.git, Lemmata's own) and symlinks are skipped so a link cycle cannot loop or copy
/// files from outside the project.
fn copy_tex_files(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let file = entry.file_name();
        if file.to_string_lossy().starts_with('.') {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            copy_tex_files(&path, &to.join(&file))?;
        } else if ft.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("tex"))
        {
            lemmata_env::fs::copy(&path, to.join(&file))?;
        }
    }
    Ok(())
}

/// Picks the `--encoding` argument for `latexdiff` from the bytes of the two files: UTF-8 unless
/// either file is non-UTF-8 (Latin-1 / Windows-1252).
fn diff_encoding(old: &Path, new: &Path) -> &'static str {
    let mut non_utf8 = false;
    let mut has_cp1252_high = false;
    for path in [old, new] {
        if let Ok(bytes) = lemmata_env::fs::read(path)
            && std::str::from_utf8(&bytes).is_err()
        {
            non_utf8 = true;
            if bytes.iter().any(|&b| (0x80..=0x9f).contains(&b)) {
                has_cp1252_high = true;
            }
        }
    }
    if !non_utf8 {
        "utf8"
    } else if has_cp1252_high {
        "cp1252"
    } else {
        "latin1"
    }
}

fn diff_and_compile(
    root: &Path,
    abs_old: &Path,
    main: &Path,
    work_arg: &Path,
    abs_out: &Path,
    mode: DiffMode,
    tools: &Tools,
) -> Result<PathBuf> {
    let path_env = |c: &mut Command| {
        let mut dirs = tools.path_dirs.clone();
        dirs.extend(
            lemmata_env::host_path()
                .iter()
                .flat_map(std::env::split_paths),
        );
        if let Ok(p) = std::env::join_paths(dirs) {
            c.env("PATH", p);
        }
    };
    let (tex, pdf) = (abs_out.join("diff.tex"), abs_out.join("diff.pdf"));
    let _ = std::fs::remove_file(&pdf);
    let started = Instant::now();

    // Relative to the project folder: it is also where latexmk runs, so the
    // figures and bibliographies the document names are found as in a normal build.
    let in_subfolder = main.parent().is_some_and(|p| !p.as_os_str().is_empty());
    let (old_main, new_main) = if in_subfolder && mode != DiffMode::NoFlatten {
        stage_trees(root, abs_old, main, work_arg, abs_out)?
    } else {
        let old_arg = match abs_old.strip_prefix(root) {
            Ok(rel) => rel.join(main),
            Err(_) => abs_old.join(main),
        };
        (old_arg, main.to_path_buf())
    };
    let abs_old_main = if old_main.is_absolute() {
        old_main.clone()
    } else {
        root.join(&old_main)
    };
    let abs_new_main = if new_main.is_absolute() {
        new_main.clone()
    } else {
        root.join(&new_main)
    };
    let encoding = diff_encoding(&abs_old_main, &abs_new_main);
    let mut diff = Command::new(tools.latexdiff);
    diff.current_dir(root)
        .args(latexdiff_args(mode, encoding))
        .arg(&old_main)
        .arg(&new_main);
    path_env(&mut diff);
    let log = abs_out.join("latexdiff.log");
    if !run(diff, &tex, &log, tools.timeout)? {
        return Err(Error::Tool(explain_latexdiff_failure(&read(&log))));
    }

    let mut mk = Command::new(tools.latexmk);
    mk.current_dir(root)
        .arg(tools.engine_flag)
        .args([
            "-interaction=nonstopmode",
            "-file-line-error",
            "-f",
            "-no-shell-escape",
            // The project's latexmkrc is a Perl program; the diff never needs it.
            "-norc",
        ])
        .arg(format!("-outdir={}", work_arg.display()))
        .args(&tools.extra_args)
        .arg(work_arg.join("diff.tex"));
    path_env(&mut mk);
    let left = tools.timeout.saturating_sub(started.elapsed());
    let out = abs_out.join("latexmk.out");
    // -f keeps going past errors, so a failing run can still leave a PDF.
    run(mk, &out, &abs_out.join("latexmk.err"), left)?;
    if !pdf.is_file() {
        return Err(Error::Tool(explain_tex_failure(
            &read(&abs_out.join("diff.log")),
            &read(&out),
            tools.installer,
        )));
    }
    Ok(pdf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn project() -> (tempfile::TempDir, History) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::create_dir_all(root.join("chapters")).unwrap();
        fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nIntro text.\n\\input{chapters/one}\n\\end{document}\n",
        )
        .unwrap();
        fs::write(
            root.join("chapters/one.tex"),
            "The first chapter says hello.\n",
        )
        .unwrap();
        let h = History::init(root).unwrap();
        (d, h)
    }

    #[test]
    fn extracts_a_snapshots_whole_tree() {
        let (d, h) = project();
        let root = d.path();
        let first = h.snapshot("v1").unwrap().unwrap();
        fs::write(root.join("chapters/one.tex"), "changed\n").unwrap();
        fs::write(root.join("extra.tex"), "new\n").unwrap();
        h.snapshot("v2").unwrap().unwrap();

        let dest = root.join(LATEXDIFF_DIR).join("old");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("stale.tex"), "x").unwrap();
        assert_eq!(h.extract_tree(&first, &dest).unwrap(), 2);
        assert_eq!(
            fs::read_to_string(dest.join("chapters/one.tex")).unwrap(),
            "The first chapter says hello.\n"
        );
        assert!(!dest.join("extra.tex").exists() && !dest.join("stale.tex").exists());
        // Lemmata's own folder never gets into a snapshot, so not into the unpacked tree either.
        assert!(!dest.join(".lemmata").exists());
    }

    #[test]
    fn extract_tree_skips_nested_git_repos_and_submodules() {
        // BUG-052: `160000` gitlinks in a snapshot must be skipped instead of failing `git show`.
        let (d, h) = project();
        let root = d.path();
        let sub = root.join("nested_sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("sub.tex"), "nested\n").unwrap();
        let run_git = |dir: &Path, args: &[&str]| {
            let st = Command::new("git")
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
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        run_git(&sub, &["init", "-q"]);
        run_git(&sub, &["add", "."]);
        run_git(&sub, &["commit", "-q", "-m", "init sub"]);

        let snap = h.snapshot("with submodule").unwrap().unwrap();
        let dest = root.join(LATEXDIFF_DIR).join("old");
        let count = h.extract_tree(&snap, &dest).unwrap();
        assert_eq!(count, 2);
        assert!(dest.join("main.tex").is_file());
        assert!(dest.join("chapters/one.tex").is_file());
        assert!(!dest.join("nested_sub").exists());
    }

    const MISSING_ULEM_LOG: &str = "(/usr/share/texmf-dist/tex/latex/base/article.cls)\n! LaTeX Error: File `ulem.sty' not found.\n\nType X to quit or <RETURN> to proceed,\nor enter new name. (Default extension: sty)\n\nEnter file name: \n./.lemmata/build/latexdiff/diff.tex:8: Emergency stop.\n<read *> \n";

    #[test]
    fn a_missing_ulem_says_how_to_install_it() {
        use lemmata_pkgmap::Installer;
        let m = explain_tex_failure(MISSING_ULEM_LOG, "", Some(Installer::Tlmgr { sudo: true }));
        assert!(
            m.contains("needs ulem.sty") && m.contains("`sudo tlmgr install ulem`"),
            "{m}"
        );
        let m = explain_tex_failure(MISSING_ULEM_LOG, "", Some(Installer::Distro("arch")));
        assert!(m.contains("pacman"), "{m}");
        let m = explain_tex_failure(MISSING_ULEM_LOG, "", None);
        assert!(m.contains("TeX Live package \"ulem\""), "{m}");
    }

    #[test]
    fn other_tex_failures_are_in_plain_words() {
        let log =
            "./.lemmata/build/latexdiff/diff.tex:30: Undefined control sequence.\nl.30 \\foo\n";
        let m = explain_tex_failure(log, "", None);
        assert!(
            m.contains("TeX says: LaTeX doesn't know the command \\foo"),
            "{m}"
        );
        // No error in the log: what latexmk said is all there is.
        let m = explain_tex_failure("", "one\n\ntwo\n", None);
        assert!(m.ends_with("one\ntwo"), "{m}");
    }

    #[test]
    fn latexdiff_failures_are_explained() {
        let m =
            explain_latexdiff_failure("Can't locate Text/Foo.pm in @INC (you may need to install)");
        assert!(m.contains("Perl module Text/Foo.pm is missing"), "{m}");
        assert_eq!(
            explain_latexdiff_failure("boom\n"),
            "latexdiff failed. boom"
        );
    }

    #[test]
    fn staging_puts_each_sides_tex_files_under_the_main_file() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for (path, text) in [
            ("paper/main.tex", "new main"),
            ("paper/sec.tex", "new sec"),
            ("paper/fig.png", "x"),
            (".git/hidden.tex", "x"),
            (".lemmata/build/latexdiff/old/paper/main.tex", "old main"),
            (".lemmata/build/latexdiff/old/paper/sec.tex", "old sec"),
        ] {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(root.join(path), text).unwrap();
        }
        let work = Path::new(LATEXDIFF_DIR);
        let abs_work = root.join(work);
        let abs_old = abs_work.join("old");
        let (old, new) =
            stage_trees(root, &abs_old, Path::new("paper/main.tex"), work, &abs_work).unwrap();
        assert_eq!(fs::read_to_string(root.join(&old)).unwrap(), "old main");
        assert_eq!(fs::read_to_string(root.join(&new)).unwrap(), "new main");
        let staged_old = abs_work.join("staged-old");
        assert_eq!(
            fs::read_to_string(staged_old.join("paper/sec.tex")).unwrap(),
            "old sec"
        );
        // `old` itself is not mutated by staging.
        assert!(!abs_old.join(STAGED_MAIN).exists());
        let tree = abs_work.join("new");
        assert_eq!(
            fs::read_to_string(tree.join("paper/sec.tex")).unwrap(),
            "new sec"
        );
        assert!(!tree.join("paper/fig.png").exists() && !tree.join(".git").exists());
    }

    #[test]
    fn extract_tree_skips_symlinks_and_enforces_byte_caps() {
        let (d, h) = project();
        let root = d.path();
        fs::write(root.join("big.tex"), "a".repeat(200)).unwrap();
        fs::write(root.join("other.tex"), "b".repeat(120)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", root.join("link.tex")).unwrap();

        let snap = h.snapshot("with-sizes").unwrap().unwrap();

        // Normal extraction writes regular files and skips symlinks.
        let ok_dest = root.join(LATEXDIFF_DIR).join("ok-old");
        let count = h.extract_tree(&snap, &ok_dest).unwrap();
        assert_eq!(count, 4);
        assert!(!ok_dest.join("link.tex").exists());
        assert_eq!(
            fs::read_to_string(ok_dest.join("big.tex")).unwrap().len(),
            200
        );

        // Per-file cap exceeded cleans up `dest` and errors.
        let file_cap_dest = root.join(LATEXDIFF_DIR).join("file-cap");
        let err = h
            .extract_tree_with_limits(&snap, &file_cap_dest, 150, 10_000)
            .unwrap_err()
            .to_string();
        assert!(err.contains("extraction limit"), "{err}");
        assert!(!file_cap_dest.exists());

        // Total cap exceeded cleans up `dest` and errors.
        let total_cap_dest = root.join(LATEXDIFF_DIR).join("total-cap");
        let err = h
            .extract_tree_with_limits(&snap, &total_cap_dest, 500, 260)
            .unwrap_err()
            .to_string();
        assert!(err.contains("total extraction limit"), "{err}");
        assert!(!total_cap_dest.exists());
    }

    #[test]
    fn latexdiff_args_include_allow_spaces_and_respect_diff_mode() {
        let def = latexdiff_args(DiffMode::Default, "utf8");
        assert!(def.contains(&"--allow-spaces".to_string()), "{def:?}");
        assert!(def.contains(&"--flatten".to_string()), "{def:?}");
        assert!(!def.contains(&"--math-markup=0".to_string()), "{def:?}");
        assert_eq!(def.last().map(String::as_str), Some("--"));

        let safe = latexdiff_args(DiffMode::SafeMath, "utf8");
        assert!(safe.contains(&"--allow-spaces".to_string()), "{safe:?}");
        assert!(safe.contains(&"--flatten".to_string()), "{safe:?}");
        assert!(safe.contains(&"--math-markup=0".to_string()), "{safe:?}");
        assert!(
            safe.contains(&"--disable-citation-markup".to_string()),
            "{safe:?}"
        );

        let no_flat = latexdiff_args(DiffMode::NoFlatten, "latin1");
        assert!(
            no_flat.contains(&"--allow-spaces".to_string()),
            "{no_flat:?}"
        );
        assert!(!no_flat.contains(&"--flatten".to_string()), "{no_flat:?}");
        assert!(
            no_flat.contains(&"--encoding=latin1".to_string()),
            "{no_flat:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn latexdiff_from_tree_passes_mode_flags_and_preserves_old_dir_for_retries() {
        use std::os::unix::fs::PermissionsExt;

        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(root.join("main.tex"), "new text\n").unwrap();

        let old_dir = root.join(".lemmata/build/custom-diff/old");
        let out_dir = root.join(".lemmata/build/custom-diff");
        fs::create_dir_all(&old_dir).unwrap();
        fs::write(old_dir.join("main.tex"), "old text\n").unwrap();

        let argv_log = root.join("latexdiff-argv.txt");
        let fake_latexdiff = root.join("fake-latexdiff.sh");
        fs::write(
            &fake_latexdiff,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf '%% diff tex\\n'\n",
                argv_log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_latexdiff, fs::Permissions::from_mode(0o755)).unwrap();

        let fake_latexmk = root.join("fake-latexmk.sh");
        fs::write(
            &fake_latexmk,
            "#!/bin/sh\noutdir='.'\nfor a in \"$@\"; do\n  case \"$a\" in\n    -outdir=*) outdir=\"${a#-outdir=}\" ;;\n  esac\ndone\nprintf '%%PDF-1.4\\n' > \"$outdir/diff.pdf\"\n",
        )
        .unwrap();
        fs::set_permissions(&fake_latexmk, fs::Permissions::from_mode(0o755)).unwrap();

        let tools = Tools {
            latexdiff: &fake_latexdiff,
            latexmk: &fake_latexmk,
            engine_flag: "-pdf",
            installer: None,
            extra_args: Vec::new(),
            path_dirs: Vec::new(),
            timeout: Duration::from_secs(10),
        };

        // 1. Default mode via `latexdiff_from_tree`: passes `--allow-spaces` + `--flatten`, preserves `old_dir`.
        let pdf = latexdiff_from_tree(
            root,
            &old_dir,
            Path::new("main.tex"),
            &out_dir,
            DiffMode::Default,
            &tools,
        )
        .unwrap();
        assert_eq!(pdf, out_dir.join("diff.pdf"));
        assert!(pdf.is_file());
        assert!(
            old_dir.join("main.tex").is_file(),
            "old_dir must stay for retries"
        );
        let args: Vec<String> = fs::read_to_string(&argv_log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert!(args.contains(&"--allow-spaces".to_string()), "{args:?}");
        assert!(args.contains(&"--flatten".to_string()), "{args:?}");

        // 2. Retry directly with `DiffMode::SafeMath` reusing the same `old_dir`.
        latexdiff_from_tree(
            root,
            &old_dir,
            Path::new("main.tex"),
            &out_dir,
            DiffMode::SafeMath,
            &tools,
        )
        .unwrap();
        let args: Vec<String> = fs::read_to_string(&argv_log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert!(args.contains(&"--allow-spaces".to_string()), "{args:?}");
        assert!(args.contains(&"--math-markup=0".to_string()), "{args:?}");
        assert!(
            args.contains(&"--disable-citation-markup".to_string()),
            "{args:?}"
        );

        // 3. Retry directly with `DiffMode::NoFlatten` omitting `--flatten`.
        latexdiff_from_tree(
            root,
            &old_dir,
            Path::new("main.tex"),
            &out_dir,
            DiffMode::NoFlatten,
            &tools,
        )
        .unwrap();
        let args: Vec<String> = fs::read_to_string(&argv_log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert!(args.contains(&"--allow-spaces".to_string()), "{args:?}");
        assert!(!args.contains(&"--flatten".to_string()), "{args:?}");

        // 4. `latexdiff_pdf_with_mode` still cleans up `LATEXDIFF_DIR/old` afterwards.
        let std_old = root.join(LATEXDIFF_DIR).join("old");
        fs::create_dir_all(&std_old).unwrap();
        fs::write(std_old.join("main.tex"), "old text\n").unwrap();
        let pdf2 = latexdiff_pdf_with_mode(root, Path::new("main.tex"), DiffMode::SafeMath, &tools)
            .unwrap();
        assert_eq!(pdf2, root.join(LATEXDIFF_DIR).join("diff.pdf"));
        assert!(!std_old.exists());
    }

    #[test]
    fn a_main_file_deleted_since_is_explained() {
        let d = tempfile::tempdir().unwrap();
        let old = d.path().join(LATEXDIFF_DIR).join("old");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("main.tex"), "x").unwrap();
        let tools = Tools {
            latexdiff: Path::new("latexdiff"),
            latexmk: Path::new("latexmk"),
            engine_flag: "-pdf",
            installer: None,
            extra_args: Vec::new(),
            path_dirs: Vec::new(),
            timeout: Duration::from_secs(1),
        };
        let e = latexdiff_pdf(d.path(), Path::new("main.tex"), &tools).unwrap_err();
        assert!(e.to_string().contains("doesn't exist any more"));
    }

    #[test]
    fn a_main_file_that_did_not_exist_is_explained() {
        let d = tempfile::tempdir().unwrap();
        let tools = Tools {
            latexdiff: Path::new("latexdiff"),
            latexmk: Path::new("latexmk"),
            engine_flag: "-pdf",
            installer: None,
            extra_args: Vec::new(),
            path_dirs: Vec::new(),
            timeout: Duration::from_secs(1),
        };
        let e = latexdiff_pdf(d.path(), Path::new("main.tex"), &tools).unwrap_err();
        assert!(e.to_string().contains("didn't exist yet"));
    }

    #[test]
    fn latexdiff_pdf_rejects_path_traversal_main() {
        let d = tempfile::tempdir().unwrap();
        let tools = Tools {
            latexdiff: Path::new("latexdiff"),
            latexmk: Path::new("latexmk"),
            engine_flag: "-pdf",
            installer: None,
            extra_args: Vec::new(),
            path_dirs: Vec::new(),
            timeout: Duration::from_secs(1),
        };
        for bad in [
            "../../etc/passwd",
            "/etc/passwd",
            "../outside.tex",
            "./main.tex",
            "",
        ] {
            let e = latexdiff_pdf(d.path(), Path::new(bad), &tools).unwrap_err();
            assert!(
                e.to_string().contains("outside the project"),
                "bad={bad:?}: {e}"
            );
        }
    }
}
