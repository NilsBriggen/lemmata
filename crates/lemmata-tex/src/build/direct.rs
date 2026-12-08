use super::*;

pub struct DirectOutcome {
    pub(crate) status: Status,
    pub(crate) log: Option<String>,
    pub(crate) needs_latexmk: bool,
}

/// The part of latexmk that matters, without latexmk: run the engine, run
/// biber or bibtex once when citations need it, run fingerprinted makeindex /
/// makeglossaries-lite for standard index/glossary files when trusted (`BD-2`),
/// and run the engine again while the log asks for another pass.
#[allow(clippy::too_many_arguments)]
pub async fn direct_build(
    project: &Project,
    opts: &BuildOptions<'_>,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
    fmt: Option<&str>,
    // On past a pass that reported errors, as latexmk -f does.
    keep_going: bool,
    tree: &[lemmata_project::Entry],
    // When true, bail out after pass 0 if custom glossaries / `.xdy` / multi-`.idx` appear.
    allow_latexmk_bailout: bool,
) -> Result<DirectOutcome, Error> {
    let engine = project.config.engine.binary();
    let engine_path = tool(opts, engine)
        .ok_or_else(|| Error::SpawnTool(engine.into(), std::io::Error::other("not found")))?;
    let deadline = Instant::now() + limit;
    let mut bib_checked = false;
    let mut index_attempted = IndexAttempted::default();
    let mut status = Status::Failed;
    let mut failed = false;
    let mut last_log = None;
    // This writes over latexmk's outputs without latexmk knowing: its record would later call a
    // stale PDF up to date (e.g. after undoing a broken edit) and skip the build.
    let _ = std::fs::remove_file(out_file(project, "fdb_latexmk"));

    for pass in 0..MAX_PASSES {
        let pass_started = SystemTime::now();
        let before = toc_state(project);
        // Remove the previous pass's log so `MTIME_SLACK` cannot mistake Pass 0's log for a fresh
        // log from Pass 1 if the engine fails before opening its log file.
        let _ = std::fs::remove_file(out_file(project, "log"));
        let mut cmd = Command::new(&engine_path);
        cmd.args(pass_args(project, &project.config.outdir, fmt, opts.miktex));
        if let Some(f) = fmt {
            cmd.env("TEXFORMATS", texformats(f));
        }
        cmd.current_dir(&project.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        set_path(&mut cmd, opts);
        set_tex_env(&mut cmd, project);
        status = run_step(
            cmd,
            deadline.saturating_duration_since(Instant::now()),
            cancel,
        )
        .await?
        .unwrap_or(Status::Failed);
        let wrote_log = written_since(&out_file(project, "log"), pass_started);
        if status == Status::Failed && keep_going && wrote_log {
            failed = true;
        } else if status != Status::Success {
            return Ok(DirectOutcome {
                status,
                log: None,
                needs_latexmk: false,
            });
        }

        let log =
            String::from_utf8_lossy(&read_capped(&out_file(project, "log"), LOG_CAP)).into_owned();
        let rerun = [
            "Rerun to get",
            "Please rerun LaTeX",
            "Label(s) may have changed",
            "Rerun LaTeX",
        ]
        .iter()
        .any(|m| log.contains(m));
        last_log = Some(log);

        // If pass 0 newly introduced custom glossaries (beyond glo/acn), `.xdy`, or multiple
        // `.idx` files while `latexmk` is available, hand off to `latexmk` (`BD-2`).
        if pass == 0 && allow_latexmk_bailout && needs_latexmk_for_indices(project) {
            return Ok(DirectOutcome {
                status: Status::Failed,
                log: None,
                needs_latexmk: true,
            });
        }

        // The bibliography tool runs at most once, and only when what it reads has changed.
        // A contents list that changed in this pass needs another one to print it.
        let mut again = rerun || toc_state(project) != before;
        // More passes follow: the first one's PDF can be shown meanwhile.
        let early_sent = pass == 0 && again;
        if early_sent {
            publish_early(project, pass_started);
        }
        if !bib_checked && pass < MAX_PASSES - 1 {
            bib_checked = true;
            match run_bibliography_with_tree(
                project,
                opts,
                deadline.saturating_duration_since(Instant::now()),
                cancel,
                tree,
            )
            .await?
            {
                Bib::Stopped(s) => {
                    return Ok(DirectOutcome {
                        status: s,
                        log: None,
                        needs_latexmk: false,
                    });
                }
                // The new .bbl only matters if it differs from the one the last pass used.
                Bib::Ran { changed } => again |= changed,
                Bib::Skipped => {}
            }
        }
        if pass < MAX_PASSES - 1 {
            match run_indices_and_glossaries(
                project,
                opts,
                deadline.saturating_duration_since(Instant::now()),
                cancel,
                &mut index_attempted,
            )
            .await?
            {
                Bib::Stopped(s) => {
                    return Ok(DirectOutcome {
                        status: s,
                        log: None,
                        needs_latexmk: false,
                    });
                }
                Bib::Ran { changed } => again |= changed,
                Bib::Skipped => {}
            }
        }
        if pass == 0 && again && !early_sent {
            publish_early(project, pass_started);
        }
        if !again {
            break;
        }
    }
    Ok(DirectOutcome {
        status: if failed { Status::Failed } else { status },
        log: last_log,
        needs_latexmk: false,
    })
}
