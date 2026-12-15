//! `lemmata`: the build tools and project checks without the GUI.

mod bib;
mod export;
mod lint;
mod mcp;
mod preflight;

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
        /// Build only the named target from lemmata.toml.
        #[arg(long, conflicts_with = "all_targets")]
        target: Option<String>,
        /// Build every target configured in lemmata.toml.
        #[arg(long, conflicts_with = "target")]
        all_targets: bool,
        /// Print diagnostics as JSON.
        #[arg(long)]
        json: bool,
        /// Wait for the precompiled preamble to be made, so the next build can start from it.
        #[arg(long)]
        warm: bool,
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
        /// Lint only the named target from lemmata.toml.
        #[arg(long, conflicts_with = "all_targets")]
        target: Option<String>,
        /// Lint every target configured in lemmata.toml.
        #[arg(long, conflicts_with = "target")]
        all_targets: bool,
        /// Print diagnostics as JSON.
        #[arg(long)]
        json: bool,
        /// Warnings also fail the check (exit 1).
        #[arg(long)]
        strict: bool,
    },
    /// Check the project against a journal, conference or thesis profile before you submit it:
    /// unresolved references and citations, missing files, overfull boxes, unused figures and
    /// bibliography entries, TODO markers, page and word limits, and for arXiv the upload's
    /// files. Exits 1 on failures. Reads the last build; `--build` compiles first.
    Preflight {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Submission profile (default: `[preflight] profile` in lemmata.toml, else generic).
        #[arg(
            long,
            value_parser = clap::builder::PossibleValuesParser::new(lemmata_preflight::PROFILE_NAMES)
        )]
        profile: Option<String>,
        /// Compile the project first, so the page count and overfull boxes are current.
        #[arg(long)]
        build: bool,
        /// Print the report as JSON.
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
        #[arg(
            long,
            value_name = "OUT.ZIP",
            required_unless_present_any = ["zip", "preflight"]
        )]
        arxiv: Option<PathBuf>,
        /// With --arxiv: merge \input and \include files into the main file.
        #[arg(long, requires = "arxiv")]
        flatten: bool,
        /// With --arxiv: keep the % comments in the .tex files.
        #[arg(long, requires = "arxiv")]
        keep_comments: bool,
        /// With --arxiv: export even if the build or preflight has errors.
        #[arg(long, requires = "arxiv")]
        anyway: bool,
        /// With --arxiv: include an arXiv v2 00README.json manifest in the zip.
        #[arg(long, requires = "arxiv")]
        readme: bool,
        /// Run arXiv submission preflight checks and print the report.
        #[arg(long, conflicts_with = "zip")]
        preflight: bool,
        /// With --preflight: warnings also fail the check (exit 1).
        #[arg(long, requires = "preflight")]
        strict: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Create a new project from a bundled or user template.
    New {
        /// Template id (pass --list to see available templates).
        #[arg(required_unless_present = "list")]
        template: Option<String>,
        /// Destination folder (defaults to the template name in the current folder).
        dir: Option<PathBuf>,
        /// List available bundled and user templates.
        #[arg(long)]
        list: bool,
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Initialize a minimal LaTeX project (main.tex and lemmata.toml) without overwriting existing files.
    Init {
        /// Project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print as JSON.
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
    /// Connect an external terminal agent over stdio to a live Lemmata window's MCP bridge.
    Mcp {
        /// Project folder (default: current directory).
        #[arg(default_value = ".")]
        dir: PathBuf,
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
    Some(lemmata_env::platform::user_data_dir()?.join("dev.briggen.lemmata"))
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
        Cmd::Mcp { dir } => return mcp::run(&dir).await,
        Cmd::Build {
            dir,
            target,
            all_targets,
            json,
            warm,
        } => {
            if target.is_none() && !all_targets {
                let ok = build(&dir, json).await?.status == Status::Success;
                if warm {
                    lemmata_tex::wait_background(&open(&dir)?.root).await;
                }
                ok
            } else {
                build_targets(&dir, target.as_deref(), all_targets, json).await?
            }
        }
        Cmd::Watch { dir, json } => return watch(dir, json).await,
        Cmd::Lint {
            dir,
            target,
            all_targets,
            json,
            strict,
        } => {
            if target.is_none() && !all_targets {
                lint::run(&dir, json, strict).await?
            } else {
                lint_targets(&dir, target.as_deref(), all_targets, json, strict).await?
            }
        }
        Cmd::Preflight {
            dir,
            profile,
            build,
            json,
            strict,
        } => preflight::run(&dir, profile.as_deref(), build, json, strict).await?,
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
            readme,
            preflight,
            strict,
            json,
        } => match (zip, arxiv) {
            (Some(zip), _) => export::run(&dir, &zip, with_pdf, None, json).await?,
            (None, Some(out)) => {
                let a = export::Arxiv {
                    strip: !keep_comments,
                    flatten,
                    anyway,
                    readme,
                    preflight,
                    strict,
                };
                export::run(&dir, &out, false, Some(a), json).await?
            }
            (None, None) if preflight => export::run_preflight(&dir, strict, json)?,
            (None, None) => unreachable!("clap requires --zip, --arxiv, or --preflight"),
        },
        Cmd::New {
            template,
            dir,
            list,
            json,
        } => return new_cmd(template.as_deref(), dir.as_deref(), list, json),
        Cmd::Init { dir, json } => return init_cmd(&dir, json),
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
        if e.is::<Interrupted>() {
            return Err(e);
        }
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
                if e.is::<Interrupted>() {
                    return Err(e);
                }
                eprintln!("{e:#}");
            }
        }
    }
    Ok(())
}

/// Applies a configured build target (`lemmata.toml` `[[targets]]`) to a copy of `base`.
fn apply_target(base: &Project, target: &lemmata_project::Target) -> anyhow::Result<Project> {
    let main = PathBuf::from(&target.main);
    if !lemmata_project::main_inside(&base.root, &main) {
        bail!(
            "Target {:?} names {}, which doesn't exist inside the project.",
            plain(&target.name),
            plain(&target.main)
        );
    }
    let mut p = base.clone();
    p.main = main;
    if let Some(engine) = target.engine {
        p.config.engine = engine;
    }
    Ok(p)
}

/// Resolves `--target <name>` or `--all-targets` against `project.config.targets` (`OV-8`).
fn resolve_targets(
    project: &Project,
    target: Option<&str>,
    all_targets: bool,
) -> anyhow::Result<Vec<(String, Project)>> {
    if all_targets {
        if project.config.targets.is_empty() {
            let name = project.main.to_string_lossy().replace('\\', "/");
            return Ok(vec![(name, project.clone())]);
        }
        let mut out = Vec::with_capacity(project.config.targets.len());
        for t in &project.config.targets {
            out.push((t.name.clone(), apply_target(project, t)?));
        }
        return Ok(out);
    }
    if let Some(name) = target {
        let Some(found) = project.config.targets.iter().find(|t| t.name == name) else {
            if project.config.targets.is_empty() {
                bail!("No build targets are configured in lemmata.toml.");
            }
            let available: Vec<String> = project
                .config
                .targets
                .iter()
                .map(|t| plain(&t.name))
                .collect();
            bail!(
                "Unknown target {:?}. Configured targets: {}",
                plain(name),
                available.join(", ")
            );
        };
        return Ok(vec![(found.name.clone(), apply_target(project, found)?)]);
    }
    let name = project.main.to_string_lossy().replace('\\', "/");
    Ok(vec![(name, project.clone())])
}

/// Compiles the project and prints its diagnostics.
async fn build(dir: &Path, json: bool) -> anyhow::Result<Outcome> {
    let project = open(dir)?;
    let outcome = compile(&project).await?;

    if json {
        println!("{}", serde_json::to_string_pretty(&outcome.diagnostics)?);
    } else {
        print_diagnostics(&outcome.diagnostics);
        print_build_summary(&project, &outcome);
    }
    Ok(outcome)
}

fn print_build_summary(project: &Project, outcome: &Outcome) {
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
    if let Some(s) = outcome.profile.summary() {
        println!("  {s}");
    }
}

/// Compiles one named target or all configured targets (`OV-8`), returning whether all succeeded.
async fn build_targets(
    dir: &Path,
    target: Option<&str>,
    all_targets: bool,
    json: bool,
) -> anyhow::Result<bool> {
    let base = open(dir)?;
    let list = resolve_targets(&base, target, all_targets)?;
    let mut all_ok = true;
    let mut passed = 0usize;
    let mut json_results = Vec::with_capacity(list.len());

    for (name, proj) in &list {
        let outcome = compile(proj).await?;
        let ok = outcome.status == Status::Success;
        if ok {
            passed += 1;
        } else {
            all_ok = false;
        }
        let main_str = proj.main.to_string_lossy().replace('\\', "/");
        if json {
            let pdf = outcome
                .pdf
                .as_ref()
                .map(|p| p.display().to_string())
                .or_else(|| {
                    (ok && proj.pdf_path().is_file()).then(|| proj.pdf_path().display().to_string())
                });
            json_results.push(serde_json::json!({
                "target": name,
                "main": main_str,
                "engine": proj.config.engine.binary(),
                "ok": ok,
                "duration_ms": outcome.duration_ms,
                "pdf": pdf,
                "diagnostics": outcome.diagnostics,
            }));
        } else {
            println!("=== Target: {} ({}) ===", plain(name), plain(&main_str));
            print_diagnostics(&outcome.diagnostics);
            print_build_summary(proj, &outcome);
        }
    }

    if json {
        if all_targets {
            println!("{}", serde_json::to_string_pretty(&json_results)?);
        } else if let Some(first) = json_results.first() {
            println!("{}", serde_json::to_string_pretty(first)?);
        }
    } else if all_targets {
        println!("{passed}/{} target(s) built successfully.", list.len());
    }
    Ok(all_ok)
}

/// Runs build + static citation/label checks for one target or all configured targets (`OV-8`).
async fn lint_targets(
    dir: &Path,
    target: Option<&str>,
    all_targets: bool,
    json: bool,
    strict: bool,
) -> anyhow::Result<bool> {
    use lemmata_log::Kind;
    use lemmata_project::symbols::{self, Kind as Sym, Role};
    use std::collections::HashSet;

    let base = open(dir)?;
    let list = resolve_targets(&base, target, all_targets)?;
    let mut all_ok = true;
    let mut passed = 0usize;
    let mut json_results = Vec::with_capacity(list.len());

    for (name, proj) in &list {
        let outcome = compile(proj).await?;
        let missing: HashSet<String> = bib::missing_keys(proj).into_iter().collect();
        let occurrences = symbols::scan(proj);
        let defined_labels: HashSet<&str> = occurrences
            .iter()
            .filter(|o| o.kind == Sym::Label && o.role == Role::Def)
            .map(|o| o.name.as_str())
            .collect();
        let mut seen: HashSet<(bool, String)> = HashSet::new();
        let mut checks = Vec::new();
        for o in occurrences.iter().filter(|o| o.role == Role::Use) {
            if !seen.insert((o.kind == Sym::Cite, o.name.clone())) {
                continue;
            }
            let (kind, message, hint) = match o.kind {
                Sym::Cite if missing.contains(&o.name) => (
                    Kind::UndefinedCitation {
                        key: o.name.clone(),
                    },
                    format!("citation `{}` is in no .bib file", o.name),
                    "Check the spelling, or add the entry to a .bib file.",
                ),
                Sym::Label
                    if !defined_labels.contains(o.name.as_str())
                        && outcome.diagnostics.iter().any(|d| {
                            d.kind
                                == Kind::UndefinedReference {
                                    key: o.name.clone(),
                                }
                        }) =>
                {
                    (
                        Kind::UndefinedReference {
                            key: o.name.clone(),
                        },
                        format!("reference to label `{}`, which is never defined", o.name),
                        "Check the spelling, or add a \\label with this name.",
                    )
                }
                _ => continue,
            };
            checks.push(Diagnostic {
                severity: Severity::Error,
                kind,
                file: Some(o.file.clone()),
                line: Some(o.line),
                message,
                hint: Some(hint.into()),
                fix: None,
                secondary: false,
            });
        }

        let mut diagnostics: Vec<Diagnostic> = outcome
            .diagnostics
            .into_iter()
            .filter(|d| !checks.iter().any(|c| c.kind == d.kind))
            .collect();
        diagnostics.extend(checks);

        let errors = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count();
        let warnings = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count();
        let ok = outcome.status == Status::Success && errors == 0 && !(strict && warnings > 0);
        if ok {
            passed += 1;
        } else {
            all_ok = false;
        }
        let main_str = proj.main.to_string_lossy().replace('\\', "/");
        if json {
            json_results.push(serde_json::json!({
                "target": name,
                "main": main_str,
                "engine": proj.config.engine.binary(),
                "ok": ok,
                "errors": errors,
                "warnings": warnings,
                "diagnostics": diagnostics,
            }));
        } else {
            println!("=== Target: {} ({}) ===", plain(name), plain(&main_str));
            print_diagnostics(&diagnostics);
            if diagnostics.is_empty() {
                println!("No problems found.");
            } else {
                println!("{errors} error(s), {warnings} warning(s)");
            }
        }
    }

    if json {
        if all_targets {
            println!("{}", serde_json::to_string_pretty(&json_results)?);
        } else if let Some(first) = json_results.first() {
            println!("{}", serde_json::to_string_pretty(first)?);
        }
    } else if all_targets {
        println!("{passed}/{} target(s) passed lint.", list.len());
    }
    Ok(all_ok)
}

/// Lists available templates or creates a new project from a template (`OV-9`).
fn new_cmd(
    template: Option<&str>,
    dir: Option<&Path>,
    list: bool,
    json: bool,
) -> anyhow::Result<()> {
    use lemmata_project::templates;

    let bundled = templates::default_bundled_dir();
    let user = templates::default_user_dir();
    let available = templates::discover(bundled.as_deref(), user.as_deref());

    if list {
        if json {
            println!("{}", serde_json::to_string_pretty(&available)?);
        } else if available.is_empty() {
            println!("No templates found.");
        } else {
            for t in &available {
                println!(
                    "{:<20}  {:<16}  {}",
                    plain(&t.id),
                    plain(&t.name),
                    plain(&t.description)
                );
            }
        }
        return Ok(());
    }

    let query =
        template.ok_or_else(|| anyhow::anyhow!("Specify a template id, or pass --list."))?;
    let Some(found) = templates::find_template(&available, query) else {
        if available.is_empty() {
            bail!(
                "Template {:?} not found (no templates directory located).",
                plain(query)
            );
        }
        let ids: Vec<String> = available.iter().map(|t| plain(&t.id)).collect();
        bail!(
            "Unknown template {:?}. Available templates: {}",
            plain(query),
            ids.join(", ")
        );
    };

    let default_name = found
        .id
        .strip_prefix(templates::USER_PREFIX)
        .or_else(|| found.id.strip_prefix(templates::ONLINE_PREFIX))
        .unwrap_or(&found.id);
    let dest = dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(default_name));
    let created =
        templates::create_from_template_info(found, &dest).map_err(|e| anyhow::anyhow!(e))?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "template": found.id,
                "path": created.display().to_string(),
            })
        );
    } else {
        println!(
            "Created project in {} from template {}.",
            plain(&created.display().to_string()),
            plain(&found.id)
        );
    }
    Ok(())
}

/// Initializes minimal `main.tex` and `lemmata.toml` without overwriting existing files (`OV-9`).
fn init_cmd(dir: &Path, json: bool) -> anyhow::Result<()> {
    let res = lemmata_project::templates::init_project(dir).map_err(|e| anyhow::anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        for f in &res.created {
            println!("Created {}", plain(&res.dir.join(f).display().to_string()));
        }
        for f in &res.skipped {
            println!(
                "Kept existing {}",
                plain(&res.dir.join(f).display().to_string())
            );
        }
    }
    Ok(())
}

#[cfg(test)]
tokio::task_local! {
    static TEST_TEX_BIN: PathBuf;
}

/// Ctrl+C stopped the build.
#[derive(Debug)]
struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Interrupted.")
    }
}

impl std::error::Error for Interrupted {}

/// The running build's stop switch, and whether Ctrl+C used it.
static RUNNING: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>> =
    std::sync::Mutex::new(None);
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A stop signal for one build that Ctrl+C fires. TeX runs in its own process group, so the
/// terminal's SIGINT reaches only us; stopping the build kills TeX's whole process tree. Once
/// tokio handles SIGINT it no longer ends the process, so Ctrl+C with no build running exits.
fn ctrl_c_cancel() -> tokio::sync::oneshot::Receiver<()> {
    static LISTENER: std::sync::Once = std::sync::Once::new();
    LISTENER.call_once(|| {
        tokio::spawn(async {
            while tokio::signal::ctrl_c().await.is_ok() {
                if !interrupt() {
                    std::process::exit(130);
                }
            }
        });
    });
    let (tx, rx) = tokio::sync::oneshot::channel();
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    rx
}

/// Stops the running build, if there is one.
fn interrupt() -> bool {
    let Some(tx) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return false;
    };
    INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = tx.send(());
    true
}

/// Builds the project without printing anything; Ctrl+C stops it with [`Interrupted`].
async fn compile(project: &Project) -> anyhow::Result<Outcome> {
    let res = run_compile(project, ctrl_c_cancel()).await;
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take();
    if INTERRUPTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return Err(Interrupted.into());
    }
    res
}

/// Builds with latexmk, or with Tectonic when the project asks for it or no TeX is installed
/// (the app's rule).
async fn run_compile(
    project: &Project,
    cancel: tokio::sync::oneshot::Receiver<()>,
) -> anyhow::Result<Outcome> {
    // Like the app: a project runs nothing of its own unless the user says so (--trust).
    let mut project = project.clone();
    project.trusted = project.trusted || TRUST.load(std::sync::atomic::Ordering::Relaxed);
    let project = &project;
    #[cfg(test)]
    if let Ok(bin) = TEST_TEX_BIN.try_with(|p| p.clone()) {
        let latexmk = bin.join("latexmk");
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(&bin),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        return Ok(lemmata_tex::build_with(project, &opts, cancel, false, false).await?);
    }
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
        return Ok(lemmata_tex::tectonic::build(project, exe, cancel, false, &|_| {}).await?);
    }
    let latexmk = match det.tool("latexmk") {
        Some(p) => p,
        None if has_engine => Path::new(""),
        None => bail!("latexmk not found. Run `lemmata doctor` for install instructions."),
    };
    let opts = BuildOptions {
        latexmk,
        bin_dir: det.bin_dir.as_deref(),
        installer: Some(det.installer(lemmata_tex::os::detect().family)),
        miktex: matches!(det.distribution, lemmata_tex::Distribution::Miktex { .. }),
        perl_dir: det.tool("perl").and_then(|p| p.parent()),
    };
    Ok(lemmata_tex::build_with(project, &opts, cancel, !latexmk.is_file(), false).await?)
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

/// Locates a formatter binary in `bin_dir` or on `search_path`.
fn find_formatter_in(
    name: &str,
    bin_dir: Option<&Path>,
    search_path: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    bin_dir
        .map(|d| d.join(&exe))
        .filter(|p| p.is_file())
        .or_else(|| {
            search_path.and_then(|paths| {
                std::env::split_paths(paths)
                    .map(|d| d.join(&exe))
                    .find(|p| p.is_file())
            })
        })
}

/// Locates a formatter binary in `bin_dir` or on the host's `PATH` (with AppImage mounts
/// stripped via `lemmata_env::host_path()`, `BUG-184`).
fn find_formatter(name: &str, bin_dir: Option<&Path>) -> Option<PathBuf> {
    find_formatter_in(name, bin_dir, lemmata_env::host_path().as_deref())
}

/// Runs a formatter subprocess with host environment, isolated process tree, and `TreeGuard`
/// cleanup so timeouts terminate the child and any grandchildren (`BUG-184`).
fn run_formatter_command(
    mut cmd: std::process::Command,
    input: &[u8],
    timeout: std::time::Duration,
) -> anyhow::Result<Vec<u8>> {
    use std::io::{Read, Write};
    use std::process::Stdio;

    // The most of a formatter's output that is kept: a runaway formatter must not exhaust memory.
    const MAX_OUTPUT: u64 = 16 * 1024 * 1024;
    fn read_capped(reader: impl std::io::Read, limit: u64) -> (Vec<u8>, bool) {
        let mut buf = Vec::new();
        let _ = reader.take(limit.saturating_add(1)).read_to_end(&mut buf);
        if buf.len() as u64 > limit {
            buf.truncate(limit as usize);
            (buf, true)
        } else {
            (buf, false)
        }
    }

    lemmata_env::host(&mut cmd);
    lemmata_env::proc::isolate(&mut cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("starting formatter")?;
    let mut guard = lemmata_env::proc::TreeGuard::attach(&child);
    let input = input.to_vec();
    let writer = child.stdin.take().map(|mut stdin| {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        })
    });
    let out_reader = child
        .stdout
        .take()
        .map(|s| std::thread::spawn(move || read_capped(s, MAX_OUTPUT)));
    let err_reader = child
        .stderr
        .take()
        .map(|s| std::thread::spawn(move || read_capped(s, MAX_OUTPUT)));
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            guard.disarm();
            break st;
        }
        if std::time::Instant::now() >= deadline {
            guard.kill_child(&mut child, std::time::Duration::from_millis(500));
            if let Some(t) = writer {
                let _ = t.join();
            }
            if let Some(t) = out_reader {
                let _ = t.join();
            }
            if let Some(t) = err_reader {
                let _ = t.join();
            }
            bail!("Formatter timed out after {} seconds.", timeout.as_secs());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    if let Some(t) = writer {
        let _ = t.join();
    }
    let (stdout, truncated) = out_reader.and_then(|t| t.join().ok()).unwrap_or_default();
    let (stderr, _) = err_reader.and_then(|t| t.join().ok()).unwrap_or_default();
    if truncated {
        bail!("The formatter output exceeded the 16 MB limit and was stopped.");
    }
    if !status.success() {
        bail!("{}", plain(String::from_utf8_lossy(&stderr).trim()));
    }
    Ok(stdout)
}

/// An empty temporary working directory removed on drop, so the formatter never reads
/// `localSettings.yaml` or `tex-fmt.toml` from an untrusted project or the user's CWD.
struct IsolatedDir(Option<PathBuf>);

impl IsolatedDir {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..16 {
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!(".lemmata-fmt-{pid}-{n}"));
            if std::fs::create_dir(&dir).is_ok() {
                return Self(Some(dir));
            }
        }
        Self(None)
    }

    /// The isolated directory, or `None` when none could be created: callers must then fail
    /// rather than fall back to the shared temp root, where a planted config could be read.
    fn path(&self) -> Option<PathBuf> {
        self.0.clone()
    }
}

impl Drop for IsolatedDir {
    fn drop(&mut self) {
        if let Some(dir) = &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn format_cmd(
    dir: &Path,
    file: Option<&Path>,
    indent: &str,
    check_only: bool,
) -> anyhow::Result<bool> {
    use std::process::Command;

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
    // The formatter reads its settings from its working directory: the project only when the
    // user trusts it, else an empty folder, never wherever `lemmata` happened to be run.
    let isolated = (!project.trusted).then(IsolatedDir::new);
    let cwd = match &isolated {
        Some(iso) => iso
            .path()
            .ok_or_else(|| anyhow::anyhow!("Could not create an isolated formatter directory."))?,
        None => project.root.clone(),
    };
    let det = lemmata_tex::detect(&[]);
    let bin_dir = det.bin_dir.as_deref();
    let cmd = if unit != "\t"
        && let Some(bin) = find_formatter("tex-fmt", bin_dir)
    {
        let mut c = Command::new(bin);
        c.current_dir(&cwd)
            .args(["--stdin", "--tabsize", &unit.len().to_string()]);
        c
    } else if let Some(bin) = find_formatter("latexindent", bin_dir) {
        let null = lemmata_env::platform::NULL_DEVICE;
        let y = if unit == "\t" {
            "\"\\t\"".to_string()
        } else {
            format!("'{unit}'")
        };
        let mut c = Command::new(bin);
        c.current_dir(&cwd)
            .args(["-g", null, &format!("-y=defaultIndent: {y}"), "-"]);
        c
    } else {
        bail!("Formatting needs tex-fmt or latexindent.");
    };
    let stdout = run_formatter_command(cmd, text.as_bytes(), std::time::Duration::from_secs(30))?;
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
        let tmp = crate::test_support::tempdir().unwrap();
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
        let tmp = crate::test_support::tempdir().unwrap();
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
        let tmp = crate::test_support::tempdir().unwrap();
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

    #[test]
    fn cli_parses_new_init_export_preflight_readme_and_multi_target_flags() {
        // `lemmata new --list`
        let cli = Cli::try_parse_from(["lemmata", "new", "--list"]).unwrap();
        assert!(matches!(
            cli.command,
            Cmd::New {
                template: None,
                list: true,
                ..
            }
        ));

        // `lemmata new article my-paper`
        let cli = Cli::try_parse_from(["lemmata", "new", "article", "my-paper"]).unwrap();
        assert!(matches!(
            cli.command,
            Cmd::New {
                template: Some(ref t),
                dir: Some(ref d),
                list: false,
                ..
            } if t == "article" && d == Path::new("my-paper")
        ));

        // `lemmata new` without template or --list fails usage check
        assert!(Cli::try_parse_from(["lemmata", "new"]).is_err());

        // `lemmata init [dir]`
        let cli = Cli::try_parse_from(["lemmata", "init", "proj"]).unwrap();
        assert!(matches!(cli.command, Cmd::Init { ref dir, .. } if dir == Path::new("proj")));

        // `lemmata export --arxiv out.zip --preflight --readme`
        let cli = Cli::try_parse_from([
            "lemmata",
            "export",
            "proj",
            "--arxiv",
            "out.zip",
            "--preflight",
            "--readme",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Cmd::Export {
                arxiv: Some(_),
                preflight: true,
                readme: true,
                ..
            }
        ));

        // Standalone `lemmata export proj --preflight --strict`
        let cli =
            Cli::try_parse_from(["lemmata", "export", "proj", "--preflight", "--strict"]).unwrap();
        assert!(matches!(
            cli.command,
            Cmd::Export {
                arxiv: None,
                preflight: true,
                strict: true,
                ..
            }
        ));

        // `lemmata build --target` / `--all-targets` and `lemmata lint --target` / `--all-targets`
        let cli = Cli::try_parse_from(["lemmata", "build", "proj", "--all-targets"]).unwrap();
        assert!(matches!(
            cli.command,
            Cmd::Build {
                target: None,
                all_targets: true,
                ..
            }
        ));
        let cli = Cli::try_parse_from(["lemmata", "lint", "proj", "--target", "slides"]).unwrap();
        assert!(matches!(
            cli.command,
            Cmd::Lint {
                target: Some(ref t),
                all_targets: false,
                ..
            } if t == "slides"
        ));
        // Conflicting `--target` and `--all-targets` rejected by clap
        assert!(
            Cli::try_parse_from(["lemmata", "build", "--target", "paper", "--all-targets"])
                .is_err()
        );
    }

    #[test]
    fn resolve_targets_selects_named_and_all_configured_targets() {
        let tmp = crate::test_support::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("paper.tex"),
            "\\documentclass{article}\n\\begin{document}Paper\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("slides.tex"),
            "\\documentclass{beamer}\n\\begin{document}Slides\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("lemmata.toml"),
            concat!(
                "main = \"paper.tex\"\n",
                "[[targets]]\nname = \"paper\"\nmain = \"paper.tex\"\n",
                "[[targets]]\nname = \"slides\"\nmain = \"slides.tex\"\nengine = \"xelatex\"\n",
            ),
        )
        .unwrap();
        let p = Project::open(tmp.path()).unwrap();

        let all = resolve_targets(&p, None, true).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].0, "paper");
        assert_eq!(all[0].1.main, PathBuf::from("paper.tex"));
        assert_eq!(all[0].1.config.engine, lemmata_project::Engine::Pdflatex);
        assert_eq!(all[1].0, "slides");
        assert_eq!(all[1].1.main, PathBuf::from("slides.tex"));
        assert_eq!(all[1].1.config.engine, lemmata_project::Engine::Xelatex);

        let one = resolve_targets(&p, Some("slides"), false).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].1.main, PathBuf::from("slides.tex"));

        let err = resolve_targets(&p, Some("missing"), false).unwrap_err();
        assert!(err.to_string().contains("paper, slides"), "{err}");
    }

    #[test]
    fn new_and_init_commands_create_projects_safely() {
        let tmp = crate::test_support::tempdir().unwrap();
        // `lemmata new --list` succeeds.
        new_cmd(None, None, true, false).unwrap();

        // `lemmata new article <dest>` creates a valid project without template.toml.
        let dest = tmp.path().join("my-article");
        new_cmd(Some("article"), Some(&dest), false, false).unwrap();
        assert!(dest.join("main.tex").is_file());
        assert!(!dest.join("template.toml").exists());
        assert!(Project::open(&dest).is_ok());

        // `lemmata init <dir>` creates main.tex + lemmata.toml and preserves existing files.
        let init_dir = tmp.path().join("inited");
        init_cmd(&init_dir, false).unwrap();
        assert!(init_dir.join("main.tex").is_file());
        assert!(init_dir.join("lemmata.toml").is_file());
        std::fs::write(
            init_dir.join("main.tex"),
            "% keep me\n\\documentclass{article}\n",
        )
        .unwrap();
        init_cmd(&init_dir, false).unwrap();
        assert!(
            std::fs::read_to_string(init_dir.join("main.tex"))
                .unwrap()
                .contains("% keep me")
        );
    }

    /// BUG-184: `run_formatter_command` isolates the process tree and terminates both child and
    /// grandchildren when the timeout expires.
    #[cfg(unix)]
    #[test]
    fn formatter_timeout_kills_grandchild_process_group() {
        let tmp = crate::test_support::tempdir().unwrap();
        let pidfile = tmp.path().join("grandchild.pid");
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(format!(
            "sleep 30 & echo $! > '{}' ; wait",
            pidfile.display()
        ));
        let err =
            run_formatter_command(cmd, b"", std::time::Duration::from_millis(250)).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");

        if let Ok(raw) = std::fs::read_to_string(&pidfile)
            && let Ok(gpid) = raw.trim().parse::<u32>()
        {
            // Give the kernel a moment to transition the killed grandchild out of runnable state.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if !lemmata_env::proc::process_group_alive(gpid) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // Verify via /proc on Linux (ignoring unreaped zombies) or kill(-pgid, 0).
            #[cfg(target_os = "linux")]
            {
                let alive =
                    std::fs::read_to_string(format!("/proc/{gpid}/status")).is_ok_and(|s| {
                        !s.lines()
                            .any(|l| l.starts_with("State:\tZ") || l.starts_with("State:\tX"))
                    });
                assert!(!alive, "grandchild PID {gpid} survived formatter timeout");
            }
        }
    }

    /// BUG-184: AppImage-stripped host PATH ignores binaries inside `APPDIR` / `/.mount_*`.
    #[cfg(unix)]
    #[test]
    fn host_path_filtering_skips_appimage_formatter_entries() {
        let tmp = crate::test_support::tempdir().unwrap();
        let appdir = tmp.path().join("appdir");
        let app_bin = appdir.join("usr/bin");
        let host_bin = tmp.path().join("host-bin");
        std::fs::create_dir_all(&app_bin).unwrap();
        std::fs::create_dir_all(&host_bin).unwrap();
        std::fs::write(app_bin.join("tex-fmt"), "#!/bin/sh\n").unwrap();
        std::fs::write(host_bin.join("tex-fmt"), "#!/bin/sh\n").unwrap();

        let raw_path = std::env::join_paths([&app_bin, &host_bin]).unwrap();
        let cleaned = lemmata_env::changes(
            Some(appdir.as_os_str()),
            [(std::ffi::OsString::from("PATH"), raw_path)],
        )
        .into_iter()
        .find_map(|(k, v)| (k == "PATH").then_some(v))
        .flatten();
        assert_eq!(
            find_formatter_in("tex-fmt", None, cleaned.as_deref()),
            Some(host_bin.join("tex-fmt"))
        );
    }

    /// Builds share one Ctrl+C switch: tests that build take turns.
    #[cfg(unix)]
    static BUILDS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Ctrl+C during a build stops the TeX process, which runs in its own process group and so
    /// never sees the terminal's SIGINT itself.
    #[cfg(unix)]
    #[tokio::test]
    async fn ctrl_c_stops_the_running_tex_process() {
        use std::os::unix::fs::PermissionsExt;
        let _turn = BUILDS.lock().await;
        let tmp = crate::test_support::tempdir().unwrap();
        let (proj, bin) = (tmp.path().join("proj"), tmp.path().join("bin"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
        )
        .unwrap();
        let pid_file = tmp.path().join("tex.pid");
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = \"--version\" ] && {{ echo 'latexmk 4.83'; exit 0; }}\necho $$ > '{}'\nexec sleep 30\n",
            pid_file.display()
        );
        for tool in ["latexmk", "pdflatex"] {
            let path = bin.join(tool);
            std::fs::write(&path, &script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let project = Project::open(&proj).unwrap();
        let run = TEST_TEX_BIN.scope(bin, async move { compile(&project).await });
        let build = tokio::spawn(run);
        let started = std::time::Instant::now();
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                break pid;
            }
            assert!(started.elapsed().as_secs() < 10, "TeX never started");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        assert!(interrupt(), "a build was running");
        let res = tokio::time::timeout(std::time::Duration::from_secs(10), build)
            .await
            .expect("the build stopped")
            .unwrap();
        assert!(res.unwrap_err().is::<Interrupted>());
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "TeX is still running");
        assert!(!interrupt(), "nothing to stop once the build is over");
    }

    /// `lemmata preflight --build` compiles first; without it the page limit cannot be checked.
    #[cfg(unix)]
    #[tokio::test]
    async fn preflight_build_compiles_first_so_the_page_count_is_known() {
        use std::os::unix::fs::PermissionsExt;
        let _turn = BUILDS.lock().await;
        let tmp = crate::test_support::tempdir().unwrap();
        let (proj, bin) = (tmp.path().join("proj"), tmp.path().join("bin"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("lemmata.toml"),
            "[preflight]\nprofile = \"ieee\"\n",
        )
        .unwrap();
        let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'pdfTeX 3.14\n'; exit 0; fi
mkdir -p .lemmata/build
printf '%s\n%s\n%s\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > .lemmata/build/main.pdf
printf 'Output written on main.pdf (12 pages, 100 bytes).\n' > .lemmata/build/main.log
"#;
        for tool in ["latexmk", "pdflatex"] {
            let path = bin.join(tool);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        TEST_TEX_BIN
            .scope(bin, async {
                // No build yet: the page count is unknown, which only warns.
                assert!(
                    preflight::run(&proj, None, false, true, false)
                        .await
                        .unwrap()
                );
                assert!(
                    !preflight::run(&proj, None, false, true, true)
                        .await
                        .unwrap(),
                    "--strict fails on the warning"
                );
                // Built first, the 12 pages break the 8-page IEEE limit.
                assert!(
                    !preflight::run(&proj, None, true, true, false)
                        .await
                        .unwrap()
                );
                assert!(proj.join(".lemmata/build/main.log").is_file());
                // Another profile has no page limit.
                assert!(
                    preflight::run(&proj, Some("thesis"), false, true, false)
                        .await
                        .unwrap()
                );
            })
            .await;
    }

    /// End-to-end async test covering `lemmata build --all-targets`, `lemmata lint --all-targets`,
    /// and `lemmata export --arxiv --preflight --readme` using an isolated mock `latexmk`.
    #[cfg(unix)]
    #[tokio::test]
    async fn build_all_targets_lint_all_targets_and_export_arxiv_preflight_readme() {
        use std::os::unix::fs::PermissionsExt;
        let _turn = BUILDS.lock().await;

        let tmp = crate::test_support::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&bin).unwrap();

        std::fs::write(
            proj.join("paper.tex"),
            "\\documentclass{article}\n\\begin{document}\n% private note\nPaper body.\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("slides.tex"),
            "\\documentclass{beamer}\n\\begin{document}\nSlides body.\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("lemmata.toml"),
            concat!(
                "main = \"paper.tex\"\n",
                "[[targets]]\nname = \"paper\"\nmain = \"paper.tex\"\n",
                "[[targets]]\nname = \"slides\"\nmain = \"slides.tex\"\nengine = \"xelatex\"\n",
            ),
        )
        .unwrap();

        // Mock latexmk/pdflatex/xelatex: handle `--version`, parse `-outdir=`/`-output-directory=`
        // and the `.tex` arg, and write valid PDF, log, and `.fls` recorder files.
        let mock_script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf 'pdfTeX 3.141592653 (TeX Live 2024)\n'
  exit 0
fi
outdir=".lemmata/build"
tex=""
for arg in "$@"; do
  case "$arg" in
    -outdir=*) outdir="${arg#-outdir=}" ;;
    -output-directory=*) outdir="${arg#-output-directory=}" ;;
    *.tex) tex="$arg" ;;
  esac
done
[ -z "$tex" ] && exit 0
stem="$(basename "$tex" .tex)"
mkdir -p "$outdir"
printf '%s\n%s\n%s\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > "$outdir/$stem.pdf"
printf 'Output written on %s.pdf.\n' "$stem" > "$outdir/$stem.log"
printf 'PWD %s\nINPUT %s\n' "$PWD" "$tex" > "$outdir/$stem.fls"
"#;
        for tool in ["latexmk", "pdflatex", "xelatex"] {
            let path = bin.join(tool);
            std::fs::write(&path, mock_script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        TEST_TEX_BIN
            .scope(bin.clone(), async {
                // 1. `lemmata build --all-targets` builds both paper.pdf and slides.pdf.
                assert!(build_targets(&proj, None, true, true).await.unwrap());
                assert!(proj.join(".lemmata/build/paper.pdf").is_file());
                assert!(proj.join(".lemmata/build/slides.pdf").is_file());

                // 2. `lemmata build --target slides` succeeds for the named target.
                assert!(
                    build_targets(&proj, Some("slides"), false, false)
                        .await
                        .unwrap()
                );

                // 3. `lemmata lint --all-targets` succeeds across all targets.
                assert!(lint_targets(&proj, None, true, true, false).await.unwrap());

                // 4. `lemmata export --arxiv out.zip --preflight --readme` writes zip + 00README.json.
                let out_zip = tmp.path().join("arxiv.zip");
                let ok = export::run(
                    &proj,
                    &out_zip,
                    false,
                    Some(export::Arxiv {
                        strip: true,
                        flatten: false,
                        anyway: false,
                        readme: true,
                        preflight: true,
                        strict: false,
                    }),
                    true,
                )
                .await
                .unwrap();
                assert!(ok);
                assert!(out_zip.is_file());
                let zip_bytes = std::fs::read(&out_zip).unwrap();
                assert!(zip_bytes.starts_with(b"PK\x03\x04"));
                assert!(
                    zip_bytes
                        .windows(b"00README.json".len())
                        .any(|w| w == b"00README.json"),
                    "00README.json missing from archive"
                );
                assert!(
                    zip_bytes
                        .windows(b"paper.tex".len())
                        .any(|w| w == b"paper.tex"),
                    "paper.tex missing from archive"
                );
                if let Ok(readme_out) = std::process::Command::new("unzip")
                    .args(["-p", &out_zip.to_string_lossy(), "00README.json"])
                    .output()
                    && readme_out.status.success()
                {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&readme_out.stdout).unwrap();
                    assert_eq!(parsed["spec_version"], 1);
                    assert_eq!(parsed["sources"][0]["filename"], "paper.tex");
                    assert_eq!(parsed["sources"][0]["usage"], "toplevel");
                    assert_eq!(parsed["process"]["compiler"], "pdflatex");
                }
                if let Ok(tex_out) = std::process::Command::new("unzip")
                    .args(["-p", &out_zip.to_string_lossy(), "paper.tex"])
                    .output()
                    && tex_out.status.success()
                {
                    let tex = String::from_utf8_lossy(&tex_out.stdout);
                    assert!(!tex.contains("private note"), "{tex}");
                }
            })
            .await;
    }
}

/// Helpers shared by the crate's inline test modules.
#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) use ::tempfile::*;

    /// Test directories still on disk, removed when the test binary exits.
    static KEPT: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

    extern "C" fn remove_kept() {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        for path in kept.drain(..) {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    /// A temporary directory that lives until the test binary exits.
    ///
    /// This TeX Live's kpathsea walks every ancestor of a TeX program's working directory
    /// when it starts, and exits fatally if a directory entry vanishes between listing it and
    /// looking it up. Tests run in parallel and drop their temporary directories all the
    /// time, so a TeX run in one test would die when another test's directory disappeared.
    /// Keeping the directories until exit leaves nothing to vanish; an `atexit` handler
    /// removes them at the end.
    pub(crate) fn tempdir() -> std::io::Result<TempDir> {
        // SAFETY: declares libc's `int atexit(void (*)(void))`; libc is always linked.
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
        }
        static REGISTER: std::sync::Once = std::sync::Once::new();
        REGISTER.call_once(|| {
            // SAFETY: the handler only touches a static list and the filesystem, and runs
            // after the test harness has joined every test thread.
            unsafe {
                atexit(remove_kept);
            }
        });
        let mut dir = ::tempfile::tempdir()?;
        dir.disable_cleanup(true);
        KEPT.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(dir.path().to_path_buf());
        Ok(dir)
    }
}
