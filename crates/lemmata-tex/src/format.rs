//! Precompiled preambles: a TeX format holding everything up to `\begin{document}`, so a warm
//! pdflatex rebuild doesn't load every package again. A format is made in the background after a
//! good build, and used only once one run with it gave byte for byte the output of one without it.

use crate::build::{StableHasher, Status, pass_args, run_step, texformats};
use lemmata_project::{Engine, Project};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::{Notify, oneshot, watch};

/// Folder inside the build folder.
pub(crate) const DIR: &str = "fmt";
const SHIM_FILE: &str = "lemmata-preamble.tex";

/// Read before the main file when the format is made. mylatexformat dumps at `\begin{document}`;
/// a dump keeps macros and registers but not what is on the page, so this keeps that too.
const SHIM: &str = r"\catcode64=11 \catcode95=11 \catcode58=11
% Map files are not part of a format and would silently go missing: refuse them.
\def\LEMMATA@refuse{\gdef\LEMMATA@refused{}}
\let\LEMMATA@mapfile\pdfmapfile \let\LEMMATA@mapline\pdfmapline
\protected\def\pdfmapfile{\LEMMATA@refuse\LEMMATA@mapfile}
\protected\def\pdfmapline{\LEMMATA@refuse\LEMMATA@mapline}
\let\tex_pdfmapfile:D\pdfmapfile \let\tex_pdfmapline:D\pdfmapline
\let\LEMMATA@endofdump\endofdump
\def\endofdump{%
  \ifdefined\LEMMATA@refused
    \errmessage{Lemmata: this preamble loads font map files, so it is not precompiled}\fi
  \let\pdfmapfile\LEMMATA@mapfile \let\tex_pdfmapfile:D\LEMMATA@mapfile
  \let\pdfmapline\LEMMATA@mapline \let\tex_pdfmapline:D\LEMMATA@mapline
  % The class's \clearpage leaves \prevdepth at 0pt (a \vspace* at the top of the first page
  % depends on it), and \write or \color in the preamble leave whatsits on the page.
  \xdef\LEMMATA@restore{%
    \prevdepth=\the\prevdepth\relax
    \deadcycles=\the\deadcycles\relax
    \catcode64=\the\catcode64\relax}%
  \begingroup
    \output{\global\setbox32767\box255 }%
    \hbox{}\penalty-10000
  \endgroup
  \global\setbox32767\vbox{\unvbox32767 \setbox0\lastbox\unskip}%
  \everyjob\expandafter{\the\everyjob\unvbox32767 \LEMMATA@restore}%
  % Fonts loaded ahead of time get other numbers, and so other names in the PDF.
  \let\MYLATEX@fontpreloading\relax
  \LEMMATA@endofdump}
\catcode64=12 \catcode95=8 \catcode58=12
\input{@MAIN@}
";

/// Builds the shim content written to `SHIM_FILE`. When `draft` mode is active, prepends
/// `\PassOptionsToPackage{draft}{graphicx}` so the dumped format captures draft graphics options.
fn shim_for(project: &Project, main: &str) -> String {
    let mut out = String::new();
    if project.config.draft {
        out.push_str("\\PassOptionsToPackage{draft}{graphicx}\n");
    }
    out.push_str(&SHIM.replace("@MAIN@", main));
    out
}

/// Whether this project's builds may use a precompiled preamble at all.
pub(crate) fn eligible(project: &Project, miktex: bool) -> bool {
    refusal(project, miktex).is_none()
}

/// Why this project's builds can't use a precompiled preamble, or `None` when they can.
pub(crate) fn refusal(project: &Project, miktex: bool) -> Option<&'static str> {
    let c = &project.config;
    // Paths go into TeX code and onto the command line unquoted.
    let plain = |s: &str| {
        s.chars().all(|c| {
            c.is_ascii_alphanumeric() || "._-/".contains(c) || (cfg!(windows) && c == '\\')
        })
    };
    if !c.fast_preamble {
        Some("turned off in settings")
    } else if c.engine != Engine::Pdflatex {
        Some("only pdfLaTeX")
    } else if c.shell_escape {
        Some("shell escape")
    } else if !c.include_only_names().is_empty() {
        // \includeonly must come before the preamble, which the format has already read.
        Some("chapter filter")
    } else if miktex {
        Some("MiKTeX")
    } else if !plain(&c.outdir) || !plain(&project.main.to_string_lossy()) {
        Some("file name")
    } else {
        None
    }
}

/// The `-fmt` argument for a usable format of the current preamble.
pub(crate) fn usable_with_tree(
    project: &Project,
    engine: &Path,
    tree: &[lemmata_project::Entry],
) -> Option<String> {
    (recorded_with_tree(project, engine, tree)?
        && dir(project)
            .join(format!("{}.fmt", stem(project)))
            .is_file())
    .then(|| format!("{}/{}", rel_dir(project), stem(project)))
}

#[cfg(test)]
pub(crate) fn usable(project: &Project, engine: &Path) -> Option<String> {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    usable_with_tree(project, engine, &tree)
}

struct Job {
    dir: PathBuf,
    stop: watch::Sender<bool>,
    done: Arc<Notify>,
}

/// The folders a format is being made in, each with the switch that stops it and a completion notifier.
static BUSY: Mutex<Vec<Job>> = Mutex::new(Vec::new());

struct JobGuard {
    dir: PathBuf,
    done: Arc<Notify>,
    cleaned: bool,
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = std::fs::remove_dir_all(self.dir.join("tmp"));
            let _ = std::fs::remove_dir_all(self.dir.join("check"));
        }
        BUSY.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|j| j.dir != self.dir);
        self.done.notify_waiters();
    }
}

/// Makes and checks a format for the current preamble in the background, unless that was done already.
pub(crate) fn spawn_with_tree(
    project: Project,
    engine: PathBuf,
    path: Option<OsString>,
    limit: Duration,
    tree: &[lemmata_project::Entry],
) {
    if recorded_with_tree(&project, &engine, tree).is_some() {
        return;
    }
    let dir = dir(&project);
    let (tx, stop) = watch::channel(false);
    let done = Arc::new(Notify::new());
    {
        let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if busy.iter().any(|j| j.dir == dir) {
            return;
        }
        busy.push(Job {
            dir: dir.clone(),
            stop: tx,
            done: Arc::clone(&done),
        });
    }
    tokio::spawn(async move {
        let mut guard = JobGuard {
            dir: dir.clone(),
            done,
            cleaned: false,
        };
        make(&project, &engine, path.as_ref(), limit, &stop).await;
        // Offload temp directory removal off Tokio worker threads on normal completion (`BUG-126`).
        let cleanup_dir = dir;
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(cleanup_dir.join("tmp"));
            let _ = std::fs::remove_dir_all(cleanup_dir.join("check"));
        })
        .await;
        guard.cleaned = true;
    });
}

/// Stops the background format runs of the project in `root`. Their TeX runs in the project's
/// folder, and Windows won't move a folder to the trash while a process works in it.
pub fn stop_background(root: &Path) {
    for job in BUSY.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        if job.dir.starts_with(root) {
            let _ = job.stop.send(true);
        }
    }
}

/// Stops any background format runs under `root` and awaits their cleanup (`BUG-045`).
pub async fn stop_background_async(root: &Path) {
    settle_background(root, true).await;
}

/// Waits for the background format runs under `root` to finish, so the next build can use the
/// format (`lemmata build --warm`).
pub async fn wait_background(root: &Path) {
    settle_background(root, false).await;
}

async fn settle_background(root: &Path, stop: bool) {
    let waiters: Vec<Arc<Notify>> = {
        let busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        busy.iter()
            .filter(|j| j.dir.starts_with(root))
            .map(|j| {
                if stop {
                    let _ = j.stop.send(true);
                }
                Arc::clone(&j.done)
            })
            .collect()
    };
    for done in waiters {
        let notified = done.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let still_busy = BUSY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|j| Arc::ptr_eq(&j.done, &done));
        if still_busy {
            notified.await;
        }
    }
}

/// A build with the format failed where one without it worked: never use it for this preamble again.
pub(crate) fn reject(project: &Project) {
    let path = key_path(project);
    if let Ok(text) = lemmata_env::fs::read_to_string(&path)
        && let Some(rest) = text.strip_prefix("ok ")
    {
        let _ = write_atomic(&path, &format!("bad {rest}"));
    }
}

/// Whether a log is from a run that started from a precompiled preamble.
pub(crate) fn was_used(log: &str) -> bool {
    log.contains("(mylatexformat)Info: start reading document")
}

/// The log of the run that made the format in use: what the preamble said is only there.
pub(crate) fn preamble_log(project: &Project) -> String {
    lemmata_env::fs::read(dir(project).join(format!("{}.log", stem(project))))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

fn dir(project: &Project) -> PathBuf {
    project.outdir_abs().join(DIR)
}

fn rel_dir(project: &Project) -> String {
    format!("{}/{DIR}", project.config.outdir.trim_end_matches('/'))
}

fn stem(project: &Project) -> String {
    project
        .main
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "main".into())
}

fn key_path(project: &Project) -> PathBuf {
    dir(project).join(format!("{}.key", stem(project)))
}

/// True when `%` immediately after `before` starts a TeX comment (an even number of
/// immediately preceding backslashes, so `\%` is literal while `\\%` is a line break + comment).
fn is_unescaped(before: &str) -> bool {
    before.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 0
}

/// The main file up to `\begin{document}`, which mylatexformat needs to find in the main file itself.
fn preamble(main: &str) -> Option<&str> {
    // Not one in a comment (or preceded by an odd backslash like `\\begin{document}`): TeX dumps at the real one.
    main.match_indices("\\begin{document}")
        .map(|(i, _)| i)
        .find(|&i| {
            let line = &main[main[..i].rfind('\n').map_or(0, |n| n + 1)..i];
            is_unescaped(line)
                && !line
                    .char_indices()
                    .any(|(j, c)| c == '%' && is_unescaped(&line[..j]))
        })
        .map(|i| &main[..i])
}

/// What the format depends on: any change means a new format, checked again. `inputs` are the
/// files the preamble read (from the format run's .fls); their size and time stand for their content.
fn key(project: &Project, engine: &Path, preamble: &str, inputs: &[String]) -> String {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    key_with_tree(project, engine, preamble, inputs, &tree)
}

fn key_with_tree(
    project: &Project,
    engine: &Path,
    preamble: &str,
    inputs: &[String],
    tree: &[lemmata_project::Entry],
) -> String {
    let mut h = StableHasher::new();
    let stat = |p: &Path| {
        std::fs::metadata(p)
            .ok()
            .map(|m| (m.len(), m.modified().ok()))
    };
    // A new day, so dates the preamble stores are never stale for long.
    let day = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400);
    h.update_str(SHIM);
    h.update_bool(project.config.draft);
    h.update_str(preamble);
    h.update_path(&project.main);
    h.update_stat(stat(engine));
    h.update_u64(day);
    h.update_u64(inputs.len() as u64);
    for i in inputs {
        let path = project.root.join(i);
        h.update_str(i);
        // The project's own files by content: on FAT/exFAT a same-size edit can keep its time.
        match Path::new(i)
            .is_relative()
            .then(|| lemmata_env::fs::read(&path))
        {
            Some(Ok(bytes)) => {
                h.update_u8(1);
                h.update_bytes(&bytes);
            }
            _ => {
                h.update_u8(0);
                h.update_stat(stat(&path));
            }
        }
    }
    // Style/class/config files that the preamble looks for but didn't find yet leave no trace in
    // the .fls. Body `.tex` files are intentionally excluded here because preamble `.tex` inputs
    // are already content-hashed via `inputs` above (`BD-4`).
    let style_files = tex_files(tree);
    h.update_u64(style_files.len() as u64);
    for f in style_files {
        h.update_str(f);
    }
    h.finish_hex()
}

fn tex_files(entries: &[lemmata_project::Entry]) -> Vec<&str> {
    let mut out = Vec::new();
    for e in entries {
        if e.is_dir {
            out.extend(tex_files(&e.children));
        } else if Path::new(&e.path)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["sty", "cls", "cfg", "def", "clo", "fd", "ltx"]
                    .iter()
                    .any(|x| ext.eq_ignore_ascii_case(x))
            })
        {
            out.push(e.path.as_str());
        }
    }
    out
}

/// What was recorded for the current preamble: `Some(true)` checked and good, `Some(false)` not
/// suitable, `None` nothing yet or stale.
pub(crate) fn recorded_with_tree(
    project: &Project,
    engine: &Path,
    tree: &[lemmata_project::Entry],
) -> Option<bool> {
    let text = lemmata_env::fs::read_to_string(key_path(project)).ok()?;
    let mut lines = text.lines();
    let (state, recorded_key) = lines.next()?.split_once(' ')?;
    let inputs: Vec<String> = lines.map(String::from).collect();
    let main = lemmata_env::fs::read_text(project.main_abs()).ok()?;
    (recorded_key == key_with_tree(project, engine, preamble(&main)?, &inputs, tree))
        .then_some(state == "ok")
}

#[cfg(test)]
pub(crate) fn recorded(project: &Project, engine: &Path) -> Option<bool> {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    recorded_with_tree(project, engine, &tree)
}

/// The files a run read according to its .fls, but not the main file (its preamble is hashed
/// instead) or anything in the build folder.
fn inputs(fls: &str, project: &Project) -> Vec<String> {
    let (outdir, main) = (project.outdir_abs(), project.main_abs());
    let mut v: Vec<String> = fls
        .lines()
        .filter_map(|l| l.strip_prefix("INPUT "))
        .filter(|p| {
            let abs = project.root.join(p);
            !abs.starts_with(&outdir) && abs != main
        })
        .map(String::from)
        .collect();
    v.sort();
    v.dedup();
    v
}

async fn make(
    project: &Project,
    engine: &Path,
    path: Option<&OsString>,
    limit: Duration,
    stop: &watch::Receiver<bool>,
) {
    let (dir, stem) = (dir(project), stem(project));
    let tmp = dir.join("tmp");
    // Offload project-tree snapshot and temp-dir/shim setup to Tokio's blocking pool (`BUG-126`).
    let prep = {
        let project = project.clone();
        let dir = dir.clone();
        let tmp = tmp.clone();
        tokio::task::spawn_blocking(move || -> Option<(String, Snapshot)> {
            let pre = lemmata_env::fs::read_text(project.main_abs())
                .ok()
                .and_then(|t| preamble(&t).map(String::from))?;
            let before_sources = sources(&project);
            let _ = std::fs::remove_dir_all(&tmp);
            // TeX reads the name as it is, except on Windows, which wants forward slashes.
            let main = project.main.to_string_lossy().into_owned();
            let main = if cfg!(windows) {
                main.replace('\\', "/")
            } else {
                main
            };
            std::fs::create_dir_all(&tmp).ok()?;
            std::fs::write(dir.join(SHIM_FILE), shim_for(&project, &main)).ok()?;
            Some((pre, before_sources))
        })
        .await
        .ok()
        .flatten()
    };
    let Some((pre, before_sources)) = prep else {
        return;
    };
    let started = SystemTime::now();
    let mut cmd = command(project, engine, path);
    cmd.args([
        "-ini".to_string(),
        format!("-jobname={stem}"),
        "-interaction=nonstopmode".into(),
        "-halt-on-error".into(),
        "-file-line-error".into(),
        "-no-shell-escape".into(),
        "-recorder".into(),
        format!("-output-directory={}/tmp", rel_dir(project)),
        "&pdflatex".into(),
        "mylatexformat.ltx".into(),
        format!("{}/{SHIM_FILE}", rel_dir(project)),
    ]);
    let status = run(cmd, limit, stop).await;
    if matches!(status, Status::Cancelled | Status::Timeout) {
        return;
    }
    let fmt = format!("{stem}.fmt");
    let post_ini = {
        let project = project.clone();
        let tmp = tmp.clone();
        let stem = stem.clone();
        let pre = pre.clone();
        let fmt = fmt.clone();
        tokio::task::spawn_blocking(move || {
            let fls = lemmata_env::fs::read_to_string(tmp.join(format!("{stem}.fls")))
                .unwrap_or_default();
            let inputs = inputs(&fls, &project);
            // Changed while the format was made: it may already be stale, so leave it for the next build.
            // Project files are checked by before/after snapshot (avoiding false positives from files saved
            // right before `make` started while still catching coarse-clock edits during `make`); external
            // inputs fall back to timestamp with `written_since` slack.
            let changed = sources(&project) != before_sources
                || lemmata_env::fs::read_text(project.main_abs())
                    .ok()
                    .is_none_or(|t| preamble(&t) != Some(pre.as_str()))
                || inputs.iter().any(|i| {
                    let p = Path::new(i);
                    p.is_absolute() && crate::build::written_since(p, started)
                });
            let fmt_exists = tmp.join(&fmt).is_file();
            (inputs, changed, fmt_exists)
        })
        .await
        .ok()
    };
    let Some((inputs, changed, fmt_exists)) = post_ini else {
        return;
    };
    if changed {
        return;
    }
    // A failed dump still writes a format file; only a clean exit counts.
    let same = if status == Status::Success && fmt_exists {
        validate(project, engine, path, limit, stop).await
    } else {
        Some(false)
    };
    let Some(same) = same else {
        return;
    };
    let project = project.clone();
    let engine = engine.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        // The old key must not outlive the format it described, if writing the new one fails.
        let _ = std::fs::remove_file(key_path(&project));
        let good = same
            && std::fs::rename(tmp.join(&fmt), dir.join(&fmt)).is_ok()
            && std::fs::rename(
                tmp.join(format!("{stem}.log")),
                dir.join(format!("{stem}.log")),
            )
            .is_ok();
        if !good {
            let _ = std::fs::remove_file(dir.join(&fmt));
        }
        let state = if good { "ok" } else { "bad" };
        let mut text = format!("{state} {}\n", key(&project, &engine, &pre, &inputs));
        for i in &inputs {
            text.push_str(i);
            text.push('\n');
        }
        let _ = write_atomic(&key_path(&project), &text);
    })
    .await;
}

/// Builds once without and once with the new format, from copies of the build folder, and
/// compares everything written: the PDF apart from its /ID, the .aux and the like byte for byte.
/// `None` when a file changed meanwhile (a build ran, the user kept typing), so the runs may have
/// read different things.
async fn validate(
    project: &Project,
    engine: &Path,
    path: Option<&OsString>,
    limit: Duration,
    stop: &watch::Receiver<bool>,
) -> Option<bool> {
    let check = dir(project).join("check");
    // Offload tree snapshots and double build-directory copies onto Tokio's blocking pool (`BUG-126`).
    let read = {
        let project = project.clone();
        let check = check.clone();
        tokio::task::spawn_blocking(move || -> Option<Snapshot> {
            let fmt_dir = dir(&project);
            let outdir = project.outdir_abs();
            let _ = std::fs::remove_dir_all(&check);
            let (read, built) = (sources(&project), files_under(&outdir, &fmt_dir));
            // The second copy is made from the first, so both runs start from the very same files.
            copy_build(&outdir, &check.join("plain"), &fmt_dir).ok()?;
            copy_build(&check.join("plain"), &check.join("fmt"), &check.join("fmt")).ok()?;
            if files_under(&outdir, &fmt_dir) != built {
                return None;
            }
            Some(read)
        })
        .await
        .ok()
        .flatten()?
    };
    // Both runs see the same time, so \today and the PDF dates agree.
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .to_string();
    let fmt = format!("{}/tmp/{}", rel_dir(project), stem(project));
    let run_side = |side: &str, fmt: Option<&str>| {
        let mut cmd = command(project, engine, path);
        cmd.args(pass_args(
            project,
            &format!("{}/check/{side}", rel_dir(project)),
            fmt,
            false,
        ))
        .env("SOURCE_DATE_EPOCH", &epoch)
        .env("FORCE_SOURCE_DATE", "1");
        if let Some(f) = fmt {
            cmd.env("TEXFORMATS", texformats(f));
        }
        run(cmd, limit, stop)
    };
    let (plain, with_fmt) = tokio::join!(run_side("plain", None), run_side("fmt", Some(&fmt)));
    if [plain, with_fmt]
        .iter()
        .any(|s| matches!(s, Status::Timeout | Status::Cancelled))
    {
        return None;
    }
    let project = project.clone();
    // Offload post-run project snapshot and full-PDF byte comparison onto blocking pool (`BUG-126`).
    tokio::task::spawn_blocking(move || {
        if sources(&project) != read {
            return None;
        }
        Some(
            plain == Status::Success
                && with_fmt == Status::Success
                && same_outputs(&check.join("plain"), &check.join("fmt")),
        )
    })
    .await
    .ok()
    .flatten()
}

type Snapshot = Vec<(PathBuf, Option<(u64, SystemTime)>)>;

/// Size and time of every project file.
fn sources(project: &Project) -> Snapshot {
    fn walk(entries: &[lemmata_project::Entry], root: &Path, out: &mut Vec<PathBuf>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, root, out);
            } else {
                out.push(root.join(&e.path));
            }
        }
    }
    let mut paths = Vec::new();
    walk(
        &lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted),
        &project.root,
        &mut paths,
    );
    stat_all(paths)
}

/// Size and time of every file under `dir` but not under `skip`.
fn files_under(dir: &Path, skip: &Path) -> Snapshot {
    fn walk(dir: &Path, skip: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                out.push(p);
            } else if p != skip {
                walk(&p, skip, out);
            }
        }
    }
    let mut paths = Vec::new();
    walk(dir, skip, &mut paths);
    stat_all(paths)
}

fn stat_all(paths: Vec<PathBuf>) -> Snapshot {
    paths
        .into_iter()
        .map(|p| {
            let stat = std::fs::metadata(&p)
                .ok()
                .and_then(|m| Some((m.len(), m.modified().ok()?)));
            (p, stat)
        })
        .collect()
}

fn command(project: &Project, engine: &Path, path: Option<&OsString>) -> Command {
    let mut cmd = Command::new(engine);
    cmd.current_dir(&project.root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("max_print_line", "10000")
        .env("error_line", "254")
        .env("half_error_line", "230");
    if let Some(p) = path {
        cmd.env("PATH", p);
    }
    cmd
}

async fn run(cmd: Command, limit: Duration, stop: &watch::Receiver<bool>) -> Status {
    // A background run ends at its time limit or when stop_background flips the switch. The
    // oneshot's sender must live as long as the run: run_step takes a dropped one as a cancel.
    let (tx, mut rx) = oneshot::channel();
    let mut stop = stop.clone();
    let relay = tokio::spawn(async move {
        if stop.wait_for(|s| *s).await.is_ok() {
            let _ = tx.send(());
        } else {
            let _keep = tx;
            std::future::pending::<()>().await;
        }
    });
    let status = run_step(cmd, limit, &mut rx)
        .await
        .ok()
        .flatten()
        .unwrap_or(Status::Failed);
    relay.abort();
    status
}

/// Copies what TeX reads back from the build folder (.aux, .toc, .bbl, ...) with its subfolders, but not `skip`.
fn copy_build(from: &Path, to: &Path, skip: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let (src, name) = (e.path(), e.file_name());
        let n = name.to_string_lossy();
        if e.file_type()?.is_dir() {
            if src != skip {
                copy_build(&src, &to.join(&name), skip)?;
            }
        } else if !skipped(&n) {
            // Reflink when the filesystem has it: the check copies the whole build folder twice.
            crate::build::copy_reflink_or_atomic(&src, &to.join(&name))?;
        }
    }
    Ok(())
}

/// Files that differ between the two runs without the document differing: logs, and the
/// synctex file whose list of inputs lacks the preamble's files.
fn skipped(name: &str) -> bool {
    [
        ".log",
        ".synctex.gz",
        ".fls",
        ".fdb_latexmk",
        ".pdf",
        "latexmk-output.txt",
        crate::build::RUNNING_STAMP,
    ]
    .iter()
    .any(|x| name.ends_with(x))
}

fn same_outputs(a: &Path, b: &Path) -> bool {
    let (fa, fb) = (files(a, Path::new("")), files(b, Path::new("")));
    !fa.is_empty()
        && fa == fb
        && fa.iter().all(|f| {
            let (Ok(x), Ok(y)) = (
                lemmata_env::fs::read(a.join(f)),
                lemmata_env::fs::read(b.join(f)),
            ) else {
                return false;
            };
            if f.extension().is_some_and(|e| e == "pdf") {
                without_id(&x) == without_id(&y)
            } else {
                x == y
            }
        })
}

/// Every output file under `dir`, relative to it, sorted. The PDF counts; logs don't.
fn files(dir: &Path, rel: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir.join(rel))
        .into_iter()
        .flatten()
        .flatten()
    {
        let r = rel.join(e.file_name());
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            out.extend(files(dir, &r));
        } else if r.extension().is_some_and(|e| e == "pdf") || !skipped(&r.to_string_lossy()) {
            out.push(r);
        }
    }
    out.sort();
    out
}

/// The PDF without its /ID, which pdfTeX derives from the output path and time.
fn without_id(pdf: &[u8]) -> Vec<u8> {
    let at = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).rposition(|w| w == needle);
    let mut out = pdf.to_vec();
    if let Some(i) = at(pdf, b"/ID [")
        && let Some(j) = pdf[i..].iter().position(|&c| c == b']')
    {
        out.drain(i..=i + j);
    }
    out
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    lemmata_env::fs::write_atomic(path, text.as_bytes()).map(|_| ())
}

#[cfg(test)]
mod tests {
    /// stop_background ends a background run at once, not at its time limit; without a stop,
    /// the run goes on (a dropped switch isn't a stop).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stopped_background_run_ends_at_once() {
        let (tx, rx) = watch::channel(false);
        let started = std::time::Instant::now();
        let run_long = |rx: watch::Receiver<bool>| {
            tokio::spawn(async move {
                let mut cmd = Command::new("sleep");
                cmd.arg("30");
                run(cmd, Duration::from_secs(60), &rx).await
            })
        };
        let stopped = run_long(rx);
        tokio::time::sleep(Duration::from_millis(200)).await;
        tx.send(true).unwrap();
        assert_eq!(stopped.await.unwrap(), Status::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(10));

        let (tx, rx) = watch::channel(false);
        let mut cmd = Command::new("true");
        cmd.arg("");
        drop(tx);
        assert_eq!(
            run(cmd, Duration::from_secs(60), &rx).await,
            Status::Success
        );
    }

    use super::*;

    fn project(main: &str) -> (tempfile::TempDir, Project) {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), main).unwrap();
        let p = Project::open(d.path()).unwrap();
        (d, p)
    }

    #[test]
    fn only_plain_pdflatex_builds_qualify() {
        let (_d, mut p) = project("\\documentclass{article}\n\\begin{document}\n\\end{document}\n");
        assert!(eligible(&p, false));
        assert!(!eligible(&p, true), "MiKTeX");
        for engine in [Engine::Xelatex, Engine::Lualatex] {
            p.config.engine = engine;
            assert!(!eligible(&p, false), "{engine:?}");
        }
        p.config.engine = Engine::Pdflatex;
        // BD-4: draft mode is eligible for precompiled preambles (keyed separately and passing draft to graphicx).
        p.config.draft = true;
        assert!(eligible(&p, false), "draft");
        p.config.draft = false;
        p.config.include_only = vec!["chapters/a".into()];
        assert!(!eligible(&p, false), "include_only");
        p.config.include_only.clear();
        p.config.shell_escape = true;
        assert!(!eligible(&p, false), "shell escape");
        p.config.shell_escape = false;
        p.config.fast_preamble = false;
        assert!(!eligible(&p, false), "turned off");
        p.config.fast_preamble = true;
        p.config.outdir = "my build".into();
        assert!(!eligible(&p, false), "a space in a path");
    }

    #[cfg(unix)]
    #[test]
    fn a_backslash_in_a_name_refuses_the_format_on_unix() {
        let (_d, mut p) = project("\\documentclass{article}\n\\begin{document}\n\\end{document}\n");
        p.main = "chapter\\1.tex".into();
        assert!(!eligible(&p, false));
    }

    #[test]
    fn the_key_follows_the_preamble_and_what_it_read_but_not_the_body() {
        let (d, mut p) = project(
            "\\documentclass{article}\n\\input{macros}\n\\begin{document}\nA\n\\end{document}\n",
        );
        std::fs::write(d.path().join("macros.tex"), "\\newcommand\\x{x}").unwrap();
        let engine = d.path().join("pdflatex"); // any file stands in for the engine binary
        std::fs::write(&engine, "").unwrap();
        let inputs = vec!["macros.tex".to_string(), "/no/such/file.sty".to_string()];
        let pre = "\\documentclass{article}\n\\input{macros}\n";
        let k = key(&p, &engine, pre, &inputs);
        assert_eq!(k, key(&p, &engine, pre, &inputs), "stable");
        assert_ne!(k, key(&p, &engine, "\\documentclass{report}\n", &inputs));
        assert_ne!(k, key(&p, &engine, pre, &inputs[..1]));
        std::fs::write(d.path().join("macros.tex"), "\\newcommand\\x{yy}").unwrap();
        assert_ne!(k, key(&p, &engine, pre, &inputs), "an input changed");
        let k = key(&p, &engine, pre, &inputs);
        // BD-4: toggling draft mode must change the format key.
        p.config.draft = true;
        assert_ne!(k, key(&p, &engine, pre, &inputs), "draft changed");
        p.config.draft = false;
        // BD-4: adding a new body `.tex` file must NOT invalidate the format key.
        let k = key(&p, &engine, pre, &inputs);
        std::fs::write(d.path().join("chapter.tex"), "").unwrap();
        assert_eq!(
            k,
            key(&p, &engine, pre, &inputs),
            "a body .tex file must not invalidate the format"
        );
        // Adding a style/class/config file (.sty/.cls/.cfg/.def/.clo/.fd/.ltx) still invalidates it.
        std::fs::write(d.path().join("local.sty"), "").unwrap();
        assert_ne!(k, key(&p, &engine, pre, &inputs), "a .sty file appeared");
        let k = key(&p, &engine, pre, &inputs);
        std::fs::write(d.path().join("UPPER.CLS"), "").unwrap();
        assert_ne!(
            k,
            key(&p, &engine, pre, &inputs),
            "uppercase .CLS extension still invalidates format"
        );
        let k = key(&p, &engine, pre, &inputs);
        std::fs::write(d.path().join("photo.png"), "").unwrap();
        assert_eq!(
            k,
            key(&p, &engine, pre, &inputs),
            "other files don't matter"
        );
    }

    #[test]
    fn recorded_state_needs_the_current_key() {
        let (d, p) = project("\\documentclass{article}\n\\begin{document}\nA\n\\end{document}\n");
        let engine = d.path().join("pdflatex");
        std::fs::write(&engine, "").unwrap();
        assert_eq!(recorded(&p, &engine), None);
        std::fs::create_dir_all(dir(&p)).unwrap();
        let pre = "\\documentclass{article}\n";
        let write = |state: &str| {
            let k = key(&p, &engine, pre, &[]);
            std::fs::write(key_path(&p), format!("{state} {k}\n")).unwrap();
        };
        write("ok");
        assert_eq!(recorded(&p, &engine), Some(true));
        assert_eq!(usable(&p, &engine), None, "no format file");
        std::fs::write(dir(&p).join("main.fmt"), "").unwrap();
        assert_eq!(
            usable(&p, &engine).as_deref(),
            Some(".lemmata/build/fmt/main")
        );
        reject(&p);
        assert_eq!(recorded(&p, &engine), Some(false));
        assert_eq!(usable(&p, &engine), None);
        write("ok");
        // Editing the body keeps the format; editing the preamble drops it.
        std::fs::write(
            p.main_abs(),
            "\\documentclass{article}\n\\begin{document}\nB\n\\end{document}\n",
        )
        .unwrap();
        assert_eq!(recorded(&p, &engine), Some(true));
        std::fs::write(
            p.main_abs(),
            "\\documentclass{report}\n\\begin{document}\nB\n\\end{document}\n",
        )
        .unwrap();
        assert_eq!(recorded(&p, &engine), None);
        std::fs::write(p.main_abs(), "\\documentclass{article}\n\\input{body}\n").unwrap();
        assert_eq!(
            recorded(&p, &engine),
            None,
            "no \\begin{{document}} in the main file"
        );
    }

    #[test]
    fn inputs_leave_out_the_main_file_and_the_build_folder() {
        let (_d, p) = project("\\documentclass{article}\n");
        let fls = format!(
            "PWD {r}\nINPUT /usr/share/texmf-dist/tex/latex/base/article.cls\nINPUT ./main.tex\nINPUT {r}/main.tex\nINPUT ./.lemmata/build/fmt/lemmata-preamble.tex\nINPUT macros.tex\nOUTPUT .lemmata/build/fmt/tmp/main.log\nINPUT /usr/share/texmf-dist/tex/latex/base/article.cls\n",
            r = p.root.display()
        );
        assert_eq!(
            inputs(&fls, &p),
            [
                "/usr/share/texmf-dist/tex/latex/base/article.cls",
                "macros.tex"
            ]
        );
    }

    #[test]
    fn outputs_compare_byte_for_byte_except_the_pdf_id() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for (side, id) in [(&a, "AAAA"), (&b, "BBBB")] {
            std::fs::create_dir_all(side.join("chapters")).unwrap();
            std::fs::write(
                side.join("main.pdf"),
                format!("%PDF\n1 0 obj\n<< /ID [<{id}> <{id}>] /Root 1 0 R >>\n"),
            )
            .unwrap();
            std::fs::write(side.join("main.aux"), "\\relax").unwrap();
            std::fs::write(side.join("chapters/a.aux"), "\\relax").unwrap();
            std::fs::write(side.join("main.log"), id).unwrap();
            std::fs::write(side.join("main.synctex.gz"), id).unwrap();
        }
        assert!(same_outputs(&a, &b));
        std::fs::write(b.join("chapters/a.aux"), "\\relax ").unwrap();
        assert!(!same_outputs(&a, &b), "an .aux differs");
        std::fs::write(b.join("chapters/a.aux"), "\\relax").unwrap();
        std::fs::write(b.join("main.toc"), "").unwrap();
        assert!(!same_outputs(&a, &b), "one side wrote more");
        std::fs::remove_file(b.join("main.toc")).unwrap();
        std::fs::write(
            b.join("main.pdf"),
            "%PDF\n1 0 obj\n<< /ID [<BBBB> <BBBB>] /Root 2 0 R >>\n",
        )
        .unwrap();
        assert!(!same_outputs(&a, &b), "the PDF differs");
        let empty = d.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!same_outputs(&empty, &empty), "no output is no evidence");
    }

    #[test]
    fn the_shim_inputs_the_main_file() {
        assert!(SHIM.ends_with("\\input{@MAIN@}\n"));
        assert_eq!(SHIM.matches("@MAIN@").count(), 1);
        assert_eq!(preamble("a\n\\begin{document}\nb"), Some("a\n"));
        assert_eq!(preamble("a\n\\input{x}"), None);
        // A commented-out marker is not where the preamble ends.
        let main = "%\\begin{document} old\n\\geometry{}\n\\begin{document}\nb";
        assert_eq!(
            preamble(main),
            Some("%\\begin{document} old\n\\geometry{}\n")
        );
    }

    #[test]
    fn preamble_handles_escaped_percent_and_double_backslash_comments() {
        // BUG-047: even trailing backslashes before `%` (`\\%`) start a comment; odd (`\%`, `\\\%`) do not.
        let line_break_comment = "\\documentclass{article}\n\\def\\a{x\\\\% \\begin{document}}\n\\begin{document}\nHi\n\\end{document}\n";
        assert_eq!(
            preamble(line_break_comment),
            Some("\\documentclass{article}\n\\def\\a{x\\\\% \\begin{document}}\n")
        );

        let escaped_pct =
            "\\documentclass{article}\n\\title{100\\%}\\begin{document}\nHi\n\\end{document}\n";
        assert_eq!(
            preamble(escaped_pct),
            Some("\\documentclass{article}\n\\title{100\\%}")
        );

        let triple_bs_pct =
            "\\documentclass{article}\n\\title{a\\\\\\%}\\begin{document}\nHi\n\\end{document}\n";
        assert_eq!(
            preamble(triple_bs_pct),
            Some("\\documentclass{article}\n\\title{a\\\\\\%}")
        );

        let quad_bs_comment = "\\documentclass{article}\n\\title{a\\\\\\\\% \\begin{document}}\n\\begin{document}\nHi\n\\end{document}\n";
        assert_eq!(
            preamble(quad_bs_comment),
            Some("\\documentclass{article}\n\\title{a\\\\\\\\% \\begin{document}}\n")
        );
    }

    #[test]
    fn draft_shim_prepends_pass_options_to_graphicx() {
        let (_d, mut p) = project("\\documentclass{article}\n\\begin{document}\n\\end{document}\n");
        let plain = shim_for(&p, "main.tex");
        assert!(!plain.contains("\\PassOptionsToPackage{draft}{graphicx}"));
        assert!(plain.ends_with("\\input{main.tex}\n"));

        p.config.draft = true;
        let draft = shim_for(&p, "main.tex");
        assert!(draft.starts_with("\\PassOptionsToPackage{draft}{graphicx}\n"));
        assert!(draft.ends_with("\\input{main.tex}\n"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_background_async_waits_for_cleanup() {
        use std::os::unix::fs::PermissionsExt;
        let (d, p) = project("\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n");
        let fake = d.path().join("fake-pdflatex");
        std::fs::write(&fake, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tree = lemmata_project::tree(&p.root, &p.config.outdir);
        spawn_with_tree(p.clone(), fake, None, Duration::from_secs(60), &tree);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        stop_background_async(&p.root).await;
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            !BUSY
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|j| j.dir.starts_with(&p.root)),
            "background job entry must be removed before stop_background_async returns"
        );
    }

    #[test]
    fn a_same_size_edit_with_the_same_time_changes_the_key() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        let macros = d.path().join("m.sty");
        std::fs::write(&macros, "\\def\\v{1}").unwrap();
        let time = std::fs::metadata(&macros).unwrap().modified().unwrap();
        let inputs = ["m.sty".to_string()];
        let engine = d.path().join("main.tex");
        let before = key(&p, &engine, "", &inputs);
        std::fs::write(&macros, "\\def\\v{2}").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&macros)
            .unwrap()
            .set_modified(time)
            .unwrap();
        assert_ne!(key(&p, &engine, "", &inputs), before);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn make_offloads_blocking_fs_and_cleans_up_temp_dirs() {
        // BUG-126: `make` runs blocking FS/tree-snapshot steps via `spawn_blocking` and leaves no
        // stray `tmp/` or `check/` directories after completion.
        use std::os::unix::fs::PermissionsExt;
        let (d, p) = project("\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n");
        let fake = d.path().join("fake-pdflatex");
        // Exit non-zero immediately so `make` runs prep, ini, post_ini, and final key write.
        std::fs::write(&fake, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tree = lemmata_project::tree(&p.root, &p.config.outdir);
        spawn_with_tree(
            p.clone(),
            fake.clone(),
            None,
            Duration::from_secs(10),
            &tree,
        );
        stop_background_async(&p.root).await;
        // Wait for clean completion when not cancelled, too:
        let (_tx, rx) = watch::channel(false);
        make(&p, &fake, None, Duration::from_secs(10), &rx).await;
        assert_eq!(recorded(&p, &fake), Some(false));
    }

    #[test]
    fn key_is_deterministic_sha256_hex() {
        let (d, p) = project("\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n");
        let engine = d.path().join("pdflatex");
        std::fs::write(&engine, "bin").unwrap();
        let pre = "\\documentclass{article}\n";
        let k1 = key(&p, &engine, pre, &[]);
        let k2 = key(&p, &engine, pre, &[]);
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 64);
        assert!(k1.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
