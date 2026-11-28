//! `lemmata`: the build tools and project checks without the GUI.

mod bib;
mod export;
mod lint;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use lemmata_log::{Diagnostic, Severity};
use lemmata_project::Project;
use lemmata_tex::{BuildOptions, Outcome, Status};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "lemmata",
    version,
    about = "Build, check and export LaTeX projects the way the Lemmata app does",
    after_help = "Exit status: 0 on success, 1 when the check finds problems, 2 on usage errors. \
                  Every command takes a project folder (default: the current folder); \
                  --json prints machine-readable output."
)]
struct Cli {
    /// Let the project run programs: its latexmkrc, and shell escape when its lemmata.toml asks
    /// for it. Only for projects whose authors you trust.
    #[arg(long, global = true)]
    trust: bool,
    #[command(subcommand)]
    command: Cmd,
}

/// `--trust` was given.
static TRUST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Subcommand)]
enum Cmd {
    /// Compile a project once and print its diagnostics.
    Build {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print diagnostics as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Compile now, then again whenever a file in the project changes.
    Watch {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print diagnostics as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Compile, then report errors, missing citations and undefined labels.
    /// Exits 1 if there are any errors.
    Lint {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print diagnostics as JSON.
        #[arg(long)]
        json: bool,
        /// Warnings also fail the check (exit 1).
        #[arg(long)]
        strict: bool,
    },
    /// Count words in the document body, in total and per file.
    Wordcount {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print the full statistics as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the bibliography entries, or only the unused or missing keys.
    /// `--missing` exits 1 when a cited key is in no .bib file.
    Bib {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Entries that no .tex file cites.
        #[arg(long, conflicts_with = "missing")]
        unused: bool,
        /// Keys that are cited but defined in no .bib file.
        #[arg(long)]
        missing: bool,
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Zip the project's source files (no build output), or with --arxiv the
    /// files an upload to arXiv needs.
    Export {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Write all source files to this zip.
        #[arg(long, value_name = "OUT.ZIP", conflicts_with = "arxiv")]
        zip: Option<PathBuf>,
        /// With --zip: include the latest compiled PDF alongside the sources.
        #[arg(long, requires = "zip")]
        with_pdf: bool,
        /// Build, then write the files the build used, plus the compiled
        /// bibliography, to this zip, with comments removed.
        #[arg(long, value_name = "OUT.ZIP", required_unless_present = "zip")]
        arxiv: Option<PathBuf>,
        /// With --arxiv: merge \input and \include files into the main file.
        #[arg(long, requires = "arxiv")]
        flatten: bool,
        /// With --arxiv: keep the % comments in the .tex files.
        #[arg(long, requires = "arxiv")]
        keep_comments: bool,
        /// With --arxiv: export even if the build has errors.
        #[arg(long, requires = "arxiv")]
        anyway: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show the section tree with line numbers and word counts.
    Outline {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove cached build output files (.aux, .log, .bbl, ...).
    Clean {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Format a .tex file (or the project's main file) using tex-fmt or latexindent.
    Format {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Specific .tex file relative to the project folder (default: main file).
        #[arg(long)]
        file: Option<PathBuf>,
        /// Number of spaces per indent level (1..=8), or "tab".
        #[arg(long, default_value = "2")]
        indent: String,
        /// Check formatting without modifying files (exits 1 if changes are needed).
        #[arg(long)]
        check: bool,
    },
    /// Manage project snapshots (list, create, or restore).
    History {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print as JSON.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        action: HistoryCmd,
    },
    /// Inspect Git status, log, or branches for a trusted project.
    Git {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print as JSON.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        action: GitCmd,
    },
    /// Check the TeX installation.
    Doctor,
}

#[derive(Subcommand)]
enum HistoryCmd {
    /// List recorded snapshots.
    List {
        /// Maximum number of snapshots to show.
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Record a new snapshot of the project.
    Snapshot {
        /// Label for the snapshot.
        #[arg(default_value = "Snapshot")]
        label: String,
    },
    /// Restore a single file or the entire project from a snapshot.
    Restore {
        /// Snapshot commit id.
        id: String,
        /// Optional relative file path to restore (restores entire project when omitted).
        file: Option<String>,
    },
}

#[derive(Subcommand)]
enum GitCmd {
    /// Show repository branch and working-tree status.
    Status,
    /// Show recent commits.
    Log,
    /// List local branches.
    Branches,
}

/// The desktop app's data folder (matching `dev.briggen.lemmata`), shared for the downloaded
/// Tectonic binary and Lemmata's history-store registry (`BUG-093`).
fn app_data_dir() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let data = if cfg!(windows) {
        var("APPDATA")?
    } else if cfg!(target_os = "macos") {
        var("HOME")?.join("Library/Application Support")
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))?
    };
    Some(data.join("dev.briggen.lemmata"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Share the app's downloaded Tectonic and history-store registry (`BUG-093`).
    if let Some(data) = app_data_dir() {
        lemmata_tex::tectonic::set_install_dir(data.join("tectonic"));
        lemmata_history::set_registry(data.join("history-stores"));
    }
    let cli = Cli::parse();
    TRUST.store(cli.trust, std::sync::atomic::Ordering::Relaxed);
    let ok = match cli.command {
        Cmd::Doctor => return doctor(),
        Cmd::Build { dir, json } => build(&dir, json).await?.status == Status::Success,
        Cmd::Watch { dir, json } => return watch(dir, json).await,
        Cmd::Lint { dir, json, strict } => lint::run(&dir, json, strict).await?,
        Cmd::Wordcount { dir, json } => return wordcount(&dir, json),
        Cmd::Bib {
            dir,
            unused,
            missing,
            json,
        } => bib::run(&dir, bib::Filter::from_flags(unused, missing), json)?,
        Cmd::Export {
            dir,
            zip,
            with_pdf,
            arxiv,
            flatten,
            keep_comments,
            anyway,
            json,
        } => match (zip, arxiv) {
            (Some(zip), _) => export::run(&dir, &zip, with_pdf, None, json).await?,
            (None, Some(out)) => {
                let a = export::Arxiv {
                    strip: !keep_comments,
                    flatten,
                    anyway,
                };
                export::run(&dir, &out, false, Some(a), json).await?
            }
            (None, None) => unreachable!("clap requires --zip or --arxiv"),
        },
        Cmd::Outline { dir, json } => return outline(&dir, json),
        Cmd::Clean { dir, json } => return clean(&dir, json),
        Cmd::Format {
            dir,
            file,
            indent,
            check,
        } => format_cmd(&dir, file.as_deref(), &indent, check)?,
        Cmd::History { dir, json, action } => return history_cmd(&dir, json, action),
        Cmd::Git { dir, json, action } => return git_cmd(&dir, json, action),
    };
    if !ok {
        std::process::exit(1);
    }
    Ok(())
}

fn doctor() -> anyhow::Result<()> {
    let det = lemmata_tex::detect(&[]);
    let os = lemmata_tex::os::detect();
    println!("System:       {}", os.name);
    println!("Distribution: {:?}", det.distribution);
    for t in &det.tools {
        let mark = match (&t.path, t.required) {
            (Some(_), _) => "ok     ",
            (None, true) => "MISSING",
            (None, false) => "missing",
        };
        let path = t
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        println!("  {mark} {:<9} {path}", t.name);
    }
    if det.outdated {
        println!(
            "\nThis TeX Live is older than {}. Some packages may be missing features.",
            lemmata_tex::detect::MIN_TEXLIVE_YEAR
        );
    }
    if !det.ready {
        let i = lemmata_tex::os::instructions_for(os.family);
        println!("\nTo install TeX Live on {}:\n  {}", i.label, i.recommended);
        std::process::exit(1);
    }
    Ok(())
}

/// Whether the file was written, or on Unix moved or linked in (which keeps its old modified
/// time), after `since`.
fn touched_since(m: &std::fs::Metadata, since: std::time::SystemTime) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let changed = std::time::UNIX_EPOCH
            + std::time::Duration::new(m.ctime().max(0) as u64, m.ctime_nsec().max(0) as u32);
        if changed > since {
            return true;
        }
    }
    m.modified().is_ok_and(|t| t > since)
}

/// Build output artifacts ignored when `outdir` is the project root (`"."` / `""`), so
/// `lemmata watch` neither ignores source edits nor loops on its own build outputs (`BUG-094`).
fn is_build_artifact(rel: &Path) -> bool {
    let name = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".synctex.gz")
        || name.ends_with(".run.xml")
        || name.ends_with(".blx.bib")
        || name.ends_with(".bcf-save-error")
        || name.ends_with(".last-good.pdf")
        || name.ends_with(".last-good.synctex.gz")
    {
        return true;
    }
    let Some(ext) = rel
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return false;
    };
    if ext == "pdf" {
        // TeX writes `<stem>.pdf` at the outdir root; figures in subfolders stay watched.
        return rel.parent().is_none_or(|p| p.as_os_str().is_empty());
    }
    matches!(
        ext.as_str(),
        "aux"
            | "log"
            | "fls"
            | "fdb_latexmk"
            | "synctex"
            | "bbl"
            | "blg"
            | "bcf"
            | "out"
            | "toc"
            | "lof"
            | "lot"
            | "nav"
            | "snm"
            | "vrb"
            | "idx"
            | "ind"
            | "ilg"
            | "glo"
            | "gls"
            | "glg"
            | "acn"
            | "acr"
            | "alg"
            | "nlo"
            | "nls"
            | "nlg"
            | "dvi"
            | "xdv"
            | "fmt"
            | "brf"
            | "thm"
            | "lol"
    )
}

fn watch_path_relevant(
    root: &Path,
    outdir: &Path,
    path: &Path,
    last_build: std::time::SystemTime,
) -> bool {
    // A file that is gone was removed (or moved away) since: that is a change too.
    let changed = match std::fs::metadata(path) {
        Ok(m) => touched_since(&m, last_build),
        Err(_) => true,
    };
    changed
        && path.strip_prefix(root).is_ok_and(|rel| {
            let outdir: PathBuf = outdir
                .components()
                .filter(|c| matches!(c, std::path::Component::Normal(_)))
                .collect();
            let in_outdir = if outdir.as_os_str().is_empty() {
                is_build_artifact(rel)
            } else {
                rel.starts_with(&outdir)
            };
            rel.components().next().is_some()
                && !in_outdir
                && !rel
                    .components()
                    .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
                && !rel.to_string_lossy().ends_with(".lemmata-tmp")
        })
}

/// Keeps rebuilding while the project changes. Ctrl+C stops it.
async fn watch(dir: PathBuf, json: bool) -> anyhow::Result<()> {
    use notify::RecursiveMode;
    use notify_debouncer_mini::new_debouncer;
    use std::time::Duration;

    let project = open(&dir)?;
    let root = project.root.clone();
    let mut outdir = project.config.outdir.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut debouncer = new_debouncer(Duration::from_millis(400), move |res| {
        let _ = tx.send(res);
    })?;
    debouncer.watcher().watch(&root, RecursiveMode::Recursive)?;

    // A failing build isn't fatal here: the next edit (to lemmata.toml, say) may fix it.
    let mut last_build = std::time::SystemTime::now();
    if let Err(e) = build(&dir, json).await {
        eprintln!("{e:#}");
    }
    eprintln!(
        "Watching {} for changes. Press Ctrl+C to stop.",
        root.display()
    );
    while let Some(res) = rx.recv().await {
        let events = match res {
            Ok(events) => events,
            Err(e) => {
                // Changes may be missed from here on: say so instead of watching in silence.
                eprintln!("The file watcher reported an error: {e:?}");
                continue;
            }
        };
        // Reload `outdir` when `lemmata.toml` changes so edits to `outdir` take effect live.
        if events.iter().any(|e| {
            e.path
                .file_name()
                .is_some_and(|n| n == lemmata_project::CONFIG_FILE)
        }) && let Ok(updated) = Project::open(&dir)
        {
            outdir = updated.config.outdir;
        }
        // Reading a file during a build also raises an event, so only files
        // modified since the last build started count. Hidden files, our own
        // output and our temp files don't count either.
        let relevant = events
            .iter()
            .any(|e| watch_path_relevant(&root, Path::new(&outdir), &e.path, last_build));
        if relevant {
            eprintln!("\nChange detected, rebuilding…");
            last_build = std::time::SystemTime::now();
            if let Ok(updated) = Project::open(&dir) {
                outdir = updated.config.outdir;
            }
            if let Err(e) = build(&dir, json).await {
                eprintln!("{e:#}");
            }
        }
    }
    Ok(())
}

/// Compiles the project and prints its diagnostics.
async fn build(dir: &Path, json: bool) -> anyhow::Result<Outcome> {
    let project = open(dir)?;
    let outcome = compile(&project).await?;

    if json {
        println!("{}", serde_json::to_string_pretty(&outcome.diagnostics)?);
    } else {
        print_diagnostics(&outcome.diagnostics);
        match &outcome.pdf {
            Some(p) => println!(
                "{} in {} ms",
                plain(&p.display().to_string()),
                outcome.duration_ms
            ),
            // Nothing changed since the last good build, so TeX didn't write the PDF again.
            None if outcome.status == Status::Success && project.pdf_path().is_file() => println!(
                "{} is up to date ({} ms)",
                plain(&project.pdf_path().display().to_string()),
                outcome.duration_ms
            ),
            None => println!("no PDF written ({} ms)", outcome.duration_ms),
        }
    }
    Ok(outcome)
}

/// Builds the project without printing anything: with latexmk, or with Tectonic when the
/// project asks for it or no TeX is installed (the app's rule).
async fn compile(project: &Project) -> anyhow::Result<Outcome> {
    // Like the app: a project runs nothing of its own unless the user says so (--trust).
    let mut project = project.clone();
    project.trusted = project.trusted || TRUST.load(std::sync::atomic::Ordering::Relaxed);
    let project = &project;
    let det = lemmata_tex::detect(&[]);
    let has_engine = det.tool(project.config.engine.binary()).is_some();
    if project.config.engine == lemmata_project::Engine::Tectonic
        || (det.tool("latexmk").is_none() && !has_engine && det.tectonic.is_some())
    {
        let Some(exe) = det.tectonic.as_deref() else {
            bail!(
                "This project uses Tectonic, which isn't installed. Install it from Lemmata's start screen, or put tectonic on PATH."
            );
        };
        let (_cancel, rx) = tokio::sync::oneshot::channel();
        return Ok(lemmata_tex::tectonic::build(project, exe, rx, false, &|_| {}).await?);
    }
    let latexmk = match det.tool("latexmk") {
        Some(p) => p,
        None if has_engine => Path::new(""),
        None => bail!("latexmk not found. Run `lemmata doctor` for install instructions."),
    };
    let (_cancel, rx) = tokio::sync::oneshot::channel();
    let opts = BuildOptions {
        latexmk,
        bin_dir: det.bin_dir.as_deref(),
        installer: Some(det.installer(lemmata_tex::os::detect().family)),
        miktex: matches!(det.distribution, lemmata_tex::Distribution::Miktex { .. }),
        perl_dir: det.tool("perl").and_then(|p| p.parent()),
    };
    Ok(lemmata_tex::build_with(project, &opts, rx, !latexmk.is_file(), false).await?)
}

/// `s` without control characters other than line breaks and tabs: text from a document or a
/// log mustn't reach the terminal as escape sequences that rewrite what is shown.
pub(crate) fn plain(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// Formats one diagnostic block, compiler style, with every field sanitized via `plain()`.
fn format_diagnostic(d: &Diagnostic) -> String {
    let mut out = String::new();
    let file = d.file.as_deref().map(plain);
    let loc = match (&file, d.line) {
        (Some(f), Some(l)) => format!("{f}:{l}: "),
        (Some(f), None) => format!("{f}: "),
        _ => String::new(),
    };
    let sev = match d.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
    };
    out.push_str(&format!("{loc}{sev}: {}\n", plain(&d.message)));
    if let Some(h) = &d.hint {
        out.push_str(&format!("    {}\n", plain(h)));
    }
    if let Some(fix) = &d.fix {
        out.push_str(&format!("    {}\n", plain(&fix.explanation)));
        if let Some(cmd) = &fix.command {
            out.push_str(&format!("    Install it with: {}\n", plain(cmd)));
        }
    }
    out
}

/// One diagnostic per block, compiler style: `file:line: error: message`, then the hint.
fn print_diagnostics(diagnostics: &[Diagnostic]) {
    for d in diagnostics {
        print!("{}", format_diagnostic(d));
    }
}

fn wordcount(dir: &Path, json: bool) -> anyhow::Result<()> {
    let project = open(dir)?;
    let counts = lemmata_project::extras::counts(&project);
    if json {
        println!("{}", serde_json::to_string_pretty(&counts)?);
    } else {
        println!("{} words in total", counts.total_words);
        for f in &counts.files {
            println!("{:>8}  {}", f.words, plain(&f.file));
        }
    }
    Ok(())
}

fn outline(dir: &Path, json: bool) -> anyhow::Result<()> {
    let project = open(dir)?;
    let outline = lemmata_project::outline(&project);
    if json {
        println!("{}", serde_json::to_string_pretty(&outline)?);
    } else {
        for h in &outline.headings {
            println!(
                "{}:{}: {}{} ({} words)",
                plain(&h.file),
                h.line,
                "  ".repeat(usize::from(h.level)),
                plain(&h.title),
                h.words
            );
        }
        println!("{} words in total", outline.total_words);
    }
    Ok(())
}

fn open(dir: &Path) -> anyhow::Result<Project> {
    let mut project = Project::open(dir).with_context(|| format!("opening {}", dir.display()))?;
    project.trusted = TRUST.load(std::sync::atomic::Ordering::Relaxed);
    Ok(project)
}

fn clean(dir: &Path, json: bool) -> anyhow::Result<()> {
    let project = open(dir)?;
    let removed = lemmata_tex::clean(&project)?;
    if json {
        println!("{}", serde_json::json!({ "removed": removed }));
    } else {
        println!("Removed {removed} cached file(s).");
    }
    Ok(())
}

/// Resolves the target file for `lemmata format`, stripping leading `./` prefixes before
/// validating containment (`BUG-096`).
fn resolve_format_target(root: &Path, main: &Path, file: Option<&Path>) -> anyhow::Result<PathBuf> {
    match file {
        Some(f) => {
            let normalized = f.to_string_lossy().replace('\\', "/");
            let mut rel = normalized.as_str();
            while let Some(rest) = rel.strip_prefix("./") {
                rel = rest;
            }
            let safe = lemmata_env::fs::inside_rel(rel).with_context(|| {
                format!(
                    "{} isn't inside the project",
                    plain(&f.display().to_string())
                )
            })?;
            Ok(root.join(safe))
        }
        None => Ok(root.join(main)),
    }
}

/// Strictly validates UTF-8 output from the formatter so invalid bytes never corrupt a source
/// file via lossy replacement (`BUG-096`).
fn decode_formatter_output(stdout: Vec<u8>) -> anyhow::Result<String> {
    String::from_utf8(stdout).map_err(|_| {
        anyhow::anyhow!("The formatter returned invalid UTF-8, so the file was left unchanged.")
    })
}

fn format_cmd(
    dir: &Path,
    file: Option<&Path>,
    indent: &str,
    check_only: bool,
) -> anyhow::Result<bool> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let project = open(dir)?;
    let target = resolve_format_target(&project.root, &project.main, file)?;
    if !lemmata_env::fs::may_read(&project.root, project.trusted, &target) {
        bail!(
            "{} links to a file outside the project (pass --trust to allow reading it)",
            plain(&target.display().to_string())
        );
    }
    let text = lemmata_env::fs::read_text(&target)
        .with_context(|| format!("reading {}", plain(&target.display().to_string())))?;
    let unit = if indent.eq_ignore_ascii_case("tab") {
        "\t".to_string()
    } else {
        let n: usize = indent
            .parse()
            .ok()
            .filter(|&n| (1..=8).contains(&n))
            .ok_or_else(|| anyhow::anyhow!("--indent must be 1..=8 or \"tab\""))?;
        " ".repeat(n)
    };
    let det = lemmata_tex::detect(&[]);
    let find = |name: &str| {
        let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        det.bin_dir
            .as_deref()
            .map(|d| d.join(&exe))
            .filter(|p| p.is_file())
            .or_else(|| {
                std::env::var_os("PATH").and_then(|paths| {
                    std::env::split_paths(&paths)
                        .map(|d| d.join(&exe))
                        .find(|p| p.is_file())
                })
            })
    };
    let mut cmd = if unit != "\t"
        && let Some(bin) = find("tex-fmt")
    {
        let mut c = Command::new(bin);
        c.args(["--stdin", "--tabsize", &unit.len().to_string()]);
        c
    } else if let Some(bin) = find("latexindent") {
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let y = if unit == "\t" {
            "\"\\t\"".to_string()
        } else {
            format!("'{unit}'")
        };
        let mut c = Command::new(bin);
        c.args(["-g", null, &format!("-y=defaultIndent: {y}"), "-"]);
        c
    } else {
        bail!("Formatting needs tex-fmt or latexindent.");
    };
    lemmata_env::host(&mut cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("starting formatter")?;
    let input = text.as_bytes().to_vec();
    let writer = child.stdin.take().map(|mut stdin| {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        })
    });
    let out_reader = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let err_reader = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Formatter timed out after 30 seconds.");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    if let Some(t) = writer {
        let _ = t.join();
    }
    let stdout = out_reader.and_then(|t| t.join().ok()).unwrap_or_default();
    let stderr = err_reader.and_then(|t| t.join().ok()).unwrap_or_default();
    if !status.success() {
        bail!("{}", plain(String::from_utf8_lossy(&stderr).trim()));
    }
    let formatted = decode_formatter_output(stdout)?;
    if formatted == text {
        return Ok(true);
    }
    if check_only {
        println!(
            "{} would be reformatted",
            plain(&target.display().to_string())
        );
        return Ok(false);
    }
    lemmata_env::fs::may_write(&project.root, project.trusted, &target)?;
    let bytes = lemmata_env::fs::encode_like_disk(&target, &formatted)?;
    lemmata_env::fs::write_atomic(&target, &bytes)?;
    println!("Formatted {}", plain(&target.display().to_string()));
    Ok(true)
}

fn history_cmd(dir: &Path, json: bool, action: HistoryCmd) -> anyhow::Result<()> {
    let project = open(dir)?;
    let h = match lemmata_history::History::open(&project.root, project.trusted) {
        Ok(h) => h,
        Err(lemmata_history::Error::UntrustedRepo(_)) => {
            bail!(
                "This project is inside a git repository, which is not used without --trust \
                 (repositories can carry hooks and filters). Pass --trust to use its git history \
                 instead of creating a separate .lemmata/history store."
            );
        }
        Err(lemmata_history::Error::NotARepo(_))
            if matches!(action, HistoryCmd::Snapshot { .. }) =>
        {
            lemmata_history::History::init(&project.root)?
        }
        Err(e) => return Err(e.into()),
    };
    let _ = h.exclude_folder(&project.config.outdir);
    match action {
        HistoryCmd::List { limit } => {
            let list = h.list(limit)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                for s in &list {
                    println!(
                        "{}  {}  ({} file(s))",
                        &s.id[..s.id.len().min(8)],
                        plain(&s.label),
                        s.changes.len()
                    );
                }
            }
        }
        HistoryCmd::Snapshot { label } => {
            let id = h.snapshot(&label)?;
            if json {
                println!("{}", serde_json::json!({ "id": id }));
            } else if let Some(id) = id {
                println!("Saved snapshot {}", &id[..id.len().min(8)]);
            } else {
                println!("No changes since the last snapshot.");
            }
        }
        HistoryCmd::Restore { id, file } => {
            if let Some(f) = file {
                h.restore_file(&id, &f)?;
                if json {
                    println!("{}", serde_json::json!({ "restored": f }));
                } else {
                    println!("Restored {}", plain(&f));
                }
            } else {
                let n = h.restore_all(&id)?;
                if json {
                    println!("{}", serde_json::json!({ "restored_files": n }));
                } else {
                    println!("Restored {n} file(s).");
                }
            }
        }
    }
    Ok(())
}

/// Formats a `lemmata git status` overview for plain terminal output with all untrusted strings
/// sanitized via `plain()`.
fn format_git_overview(ov: &lemmata_git::Overview) -> anyhow::Result<String> {
    let mut out = String::new();
    match ov {
        lemmata_git::Overview::NoGit { message } => bail!("{}", plain(message)),
        lemmata_git::Overview::NotARepo => out.push_str("Not a git repository.\n"),
        lemmata_git::Overview::Repo(s) => {
            out.push_str(&format!(
                "Branch: {}\n",
                s.branch
                    .as_deref()
                    .map(plain)
                    .unwrap_or_else(|| "(detached HEAD)".to_string())
            ));
            if let Some(op) = &s.operation {
                out.push_str(&format!("In progress: {}\n", plain(op)));
            }
            for (label, list) in [
                ("Conflicted", &s.conflicted),
                ("Staged", &s.staged),
                ("Unstaged", &s.unstaged),
                ("Untracked", &s.untracked),
            ] {
                for c in list {
                    out.push_str(&format!(
                        "  {:<10} {} {}\n",
                        label,
                        plain(&c.status),
                        plain(&c.path)
                    ));
                }
            }
        }
    }
    Ok(out)
}

fn git_cmd(dir: &Path, json: bool, action: GitCmd) -> anyhow::Result<()> {
    let project = open(dir)?;
    if !TRUST.load(std::sync::atomic::Ordering::Relaxed) {
        bail!(
            "Git commands are off for restricted projects (repositories can carry hooks and filters). Pass --trust to run git here."
        );
    }
    match action {
        GitCmd::Status => {
            let ov = lemmata_git::overview(&project.root);
            if json {
                println!("{}", serde_json::to_string_pretty(&ov)?);
            } else {
                print!("{}", format_git_overview(&ov)?);
            }
        }
        GitCmd::Log => {
            let commits = lemmata_git::log(&project.root)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&commits)?);
            } else {
                for c in &commits {
                    println!(
                        "{}  {}  ({})",
                        plain(&c.hash),
                        plain(&c.subject),
                        plain(&c.date)
                    );
                }
            }
        }
        GitCmd::Branches => {
            let list = lemmata_git::branches(&project.root)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                for b in &list {
                    println!("{}", plain(b));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences_from_a_document_never_reach_the_terminal() {
        assert_eq!(plain("a\u{1b}]52;c;x\u{7}b\u{9b}2J"), "a]52;c;xb2J");
        assert_eq!(plain("line\n\tnext"), "line\n\tnext");
    }

    #[test]
    fn diagnostics_and_git_overview_strip_escape_sequences() {
        let d = Diagnostic {
            severity: Severity::Error,
            kind: lemmata_log::Kind::Other,
            file: Some("main\x1b[31m.tex".into()),
            line: Some(10),
            message: "bad\u{9b}2Jmsg".into(),
            hint: Some("hint\x1b]0;title\x07".into()),
            fix: Some(lemmata_log::Fix {
                explanation: "fix\x1b[31m explanation\u{9b}1m".into(),
                command: Some("cmd \x1b]52;c;pwn\x07".into()),
                package: None,
                action: None,
            }),
            secondary: false,
        };
        let rendered = format_diagnostic(&d);
        assert!(
            !rendered
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "{rendered:?}"
        );
        assert!(rendered.contains("fix[31m explanation1m"), "{rendered}");
        assert!(
            rendered.contains("Install it with: cmd ]52;c;pwn"),
            "{rendered}"
        );

        let ov = lemmata_git::Overview::Repo(Box::new(lemmata_git::Status {
            branch: Some("feat/\u{9b}2J\x1b[31mred".into()),
            operation: Some("merge\x1b[0m".into()),
            ..Default::default()
        }));
        let out = format_git_overview(&ov).unwrap();
        assert!(
            !out.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "{out:?}"
        );
        assert!(out.contains("Branch: feat/2J[31mred"), "{out}");

        let no_git = lemmata_git::Overview::NoGit {
            message: "err\x1b[31m\u{9b}2J".into(),
        };
        let err = format_git_overview(&no_git).unwrap_err().to_string();
        assert!(
            !err.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "{err:?}"
        );
    }

    #[test]
    fn watch_ignores_only_the_configured_output_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for name in [
            "build/main.pdf",
            "build/nested/main.log",
            "build-notes/main.tex",
            ".git/main.tex",
            "main.lemmata-tmp",
            "main.tex",
        ] {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let outdir = Path::new("./build");
        let since = std::time::SystemTime::UNIX_EPOCH;
        assert!(!watch_path_relevant(
            root,
            outdir,
            &root.join("build/main.pdf"),
            since
        ));
        assert!(!watch_path_relevant(
            root,
            outdir,
            &root.join("./build/main.log"),
            since
        ));
        assert!(!watch_path_relevant(
            root,
            outdir,
            &root.join("build/nested/main.log"),
            since,
        ));
        assert!(watch_path_relevant(
            root,
            outdir,
            &root.join("build-notes/main.tex"),
            since,
        ));
        assert!(!watch_path_relevant(
            root,
            outdir,
            &root.join(".git/main.tex"),
            since
        ));
        assert!(!watch_path_relevant(
            root,
            outdir,
            &root.join("main.lemmata-tmp"),
            since
        ));
        assert!(watch_path_relevant(
            root,
            outdir,
            &root.join("main.tex"),
            since
        ));
        assert!(!watch_path_relevant(root, outdir, root, since));
        // A deleted figure, and (on Unix) one moved in with an old modified time, rebuild.
        let now = std::time::SystemTime::now();
        assert!(watch_path_relevant(
            root,
            outdir,
            &root.join("figures/gone.pdf"),
            now
        ));
        #[cfg(unix)]
        {
            let moved = root.join("moved.pdf");
            let f = std::fs::File::create(&moved).unwrap();
            f.set_modified(std::time::UNIX_EPOCH).unwrap();
            let before = now - std::time::Duration::from_secs(5);
            assert!(watch_path_relevant(root, outdir, &moved, before));
        }
    }

    /// BUG-094: `lemmata watch` still rebuilds on source edits when `outdir` is `"."` or `""`,
    /// while ignoring build artifacts written to the project root.
    #[test]
    fn watch_handles_root_outdir_without_ignoring_sources_or_looping_on_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for name in [
            "main.tex",
            "chapters/intro.tex",
            "figures/plot.pdf",
            "main.pdf",
            "main.aux",
            "main.log",
            "main.fls",
            "main.fdb_latexmk",
            "main.synctex.gz",
            "main.last-good.pdf",
            "main.run.xml",
        ] {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let since = std::time::SystemTime::UNIX_EPOCH;
        for outdir in [Path::new("."), Path::new("")] {
            assert!(watch_path_relevant(
                root,
                outdir,
                &root.join("main.tex"),
                since
            ));
            assert!(watch_path_relevant(
                root,
                outdir,
                &root.join("chapters/intro.tex"),
                since
            ));
            assert!(watch_path_relevant(
                root,
                outdir,
                &root.join("figures/plot.pdf"),
                since
            ));
            for artifact in [
                "main.pdf",
                "main.aux",
                "main.log",
                "main.fls",
                "main.fdb_latexmk",
                "main.synctex.gz",
                "main.last-good.pdf",
                "main.run.xml",
            ] {
                assert!(
                    !watch_path_relevant(root, outdir, &root.join(artifact), since),
                    "{artifact} should be ignored when outdir={}",
                    outdir.display()
                );
            }
        }
    }

    /// BUG-096: `resolve_format_target` strips leading `./` and `decode_formatter_output` rejects
    /// invalid UTF-8 rather than corrupting files with U+FFFD.
    #[test]
    fn format_helpers_strip_dot_slash_and_enforce_strict_utf8() {
        let root = Path::new("/proj");
        let main = Path::new("main.tex");
        assert_eq!(
            resolve_format_target(root, main, Some(Path::new("./main.tex"))).unwrap(),
            PathBuf::from("/proj/main.tex")
        );
        assert_eq!(
            resolve_format_target(root, main, Some(Path::new("././chapters/ch1.tex"))).unwrap(),
            PathBuf::from("/proj/chapters/ch1.tex")
        );
        assert!(resolve_format_target(root, main, Some(Path::new("../secret.tex"))).is_err());

        assert_eq!(
            decode_formatter_output(b"hello \\alpha\n".to_vec()).unwrap(),
            "hello \\alpha\n"
        );
        assert!(decode_formatter_output(vec![0xff, 0xfe, b'\n']).is_err());
    }

    /// BUG-093: `History::open(..., false)` returns `Error::UntrustedRepo` for both repo roots
    /// and nested subdirectories without creating a shadow store.
    #[test]
    fn enclosing_git_repo_returns_untrusted_repo_error() {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(matches!(
            lemmata_history::History::open(&plain, false),
            Err(lemmata_history::Error::NotARepo(_) | lemmata_history::Error::NoGit)
        ));

        let repo = tmp.path().join("repo");
        let nested = repo.join("papers/thesis");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        assert!(matches!(
            lemmata_history::History::open(&repo, false),
            Err(lemmata_history::Error::UntrustedRepo(_) | lemmata_history::Error::NoGit)
        ));
        assert!(matches!(
            lemmata_history::History::open(&nested, false),
            Err(lemmata_history::Error::UntrustedRepo(_) | lemmata_history::Error::NoGit)
        ));
    }
}
