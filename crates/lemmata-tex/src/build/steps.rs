use super::*;

/// [`build_with`], also handing `early` a copy of the first pass's PDF when more passes will
/// follow (references, contents, bibliography), so it can be shown while they run. Only the
/// direct build calls it; latexmk runs its passes out of sight.
pub async fn build_with_early(
    project: &Project,
    opts: &BuildOptions<'_>,
    cancel: oneshot::Receiver<()>,
    skip_latexmk: bool,
    force: bool,
    early: impl Fn(PathBuf) + Send + Sync + 'static,
) -> Result<Outcome, Error> {
    EARLY
        .scope(
            Box::new(early),
            build_with(project, opts, cancel, skip_latexmk, force),
        )
        .await
}

/// Copies this pass's PDF aside (the next pass rewrites it) and hands it to [`build_with_early`]'s
/// callback, when there is one and the pass wrote a valid PDF.
pub fn publish_early(project: &Project, pass_started: SystemTime) {
    if EARLY.try_with(|_| ()).is_err() {
        return;
    }
    let pdf = project.pdf_path();
    if !written_since(&pdf, pass_started) || !is_valid_pdf(&pdf) {
        return;
    }
    let early = out_file(project, "early.pdf");
    let tmp = out_file(project, "early.pdf.tmp");
    unlink_if_symlink(&early);
    unlink_if_symlink(&tmp);
    if copy_reflink_or_atomic(&pdf, &tmp).is_ok() && std::fs::rename(&tmp, &early).is_ok() {
        let _ = EARLY.try_with(|f| f(early));
    }
}

/// Builds the project. Sending on `cancel` (or dropping the sender) stops the
/// build and everything latexmk started.
pub async fn build(
    project: &Project,
    opts: &BuildOptions<'_>,
    cancel: oneshot::Receiver<()>,
) -> Result<Outcome, Error> {
    build_with(project, opts, cancel, false, false).await
}

/// Like `build`. With `skip_latexmk` (set after an earlier build reported
/// `latexmk_failed`) the engine is run directly at once, when it can be.
pub async fn build_with(
    project: &Project,
    opts: &BuildOptions<'_>,
    cancel: oneshot::Receiver<()>,
    skip_latexmk: bool,
    // Build even when no project file changed (an explicit Recompile).
    force: bool,
) -> Result<Outcome, Error> {
    STEPS
        .scope(std::cell::RefCell::new(Vec::new()), async {
            let mut res = with_memo(build_steps(project, opts, cancel, skip_latexmk, force)).await;
            if let Ok(o) = &mut res {
                o.profile.steps = STEPS.with(|s| s.take());
            }
            res
        })
        .await
}

pub async fn build_steps(
    project: &Project,
    opts: &BuildOptions<'_>,
    cancel: oneshot::Receiver<()>,
    skip_latexmk: bool,
    force: bool,
) -> Result<Outcome, Error> {
    let engine = tool(opts, project.config.engine.binary());
    let has_latexmk = opts.latexmk.is_file();
    let can_go_direct = engine.is_some();
    if !has_latexmk && !can_go_direct {
        return Err(Error::NoLatexmk);
    }
    // Capture whether the project requested shell escape BEFORE `restrict()` strips it (`BD-6`),
    // so restricted builds always explain why shell escape is off.
    let had_shell_escape = !project.trusted && project.config.shell_escape;
    let restricted = restrict(project);
    let project = restricted.as_ref().unwrap_or(project);
    refuse_unsafe(project)?;
    let started = Instant::now();
    // What the build reads, once (off the async worker threads): for "nothing changed" and for the stamp it leaves.
    let project_for_hash = project.clone();
    let (tree, files) = tokio::task::spawn_blocking(move || {
        let tree = lemmata_project::tree_with_trust(
            &project_for_hash.root,
            &project_for_hash.config.outdir,
            project_for_hash.trusted,
        );
        let files = files_hash_with_tree(&project_for_hash, &tree);
        (tree, files)
    })
    .await
    .map_err(|e| Error::SpawnTool("latexmk".into(), std::io::Error::other(e.to_string())))?;
    // Nothing changed since the last good build: no TeX run at all, just its result again.
    if !force
        && let Some(o) = cached_outcome_with(
            project,
            started,
            &tree,
            &files,
            opts.installer,
            had_shell_escape,
            false,
        )
    {
        return Ok(o);
    }
    let started_at = SystemTime::now();
    // The PDF as it was before this build: with the mtime slack, an old one can look fresh.
    let pdf_before = file_signature(&project.pdf_path());
    // Folder preparation, stamp reads and key hashing touch the disk: keep them off the async workers.
    {
        let (p, t) = (project.clone(), tree.clone());
        let _ = tokio::task::spawn_blocking(move || prepare_outdir_with_tree(&p, &t)).await;
    }
    // With the slack in written_since, last build's log would look fresh; no log is the signal that latexmk never ran TeX.
    let _ = std::fs::remove_file(project.log_path());

    // latexmk's own output is the only explanation when it dies before TeX
    // writes a log (no Perl, a MiKTeX prompt), so keep it in a file.
    let output_path = project.outdir_abs().join("latexmk-output.txt");
    let limit = time_limit(project);
    let deadline = started + limit;
    let mut cancel = cancel;
    // latexmk runs the project's latexmkrc and builds shell command lines from file names. A
    // project the user hasn't trusted, one whose names a shell would act on, or a setup without
    // latexmk gets the engine run directly instead, with its arguments passed as they are.
    let no_latexmk = !has_latexmk
        || !project.trusted
        || lemmata_project::shell_unsafe(&project.main.to_string_lossy())
        || lemmata_project::shell_unsafe(&project.config.outdir);
    if no_latexmk && !can_go_direct {
        return Err(Error::SpawnTool(
            project.config.engine.binary().into(),
            std::io::Error::other("not found"),
        ));
    }
    // BUG-046: treat `skip_latexmk && can_go_direct` like `no_latexmk` for warm & fmt eligibility.
    let direct_only = no_latexmk || (skip_latexmk && can_go_direct);
    // Like latexmk's -f: past errors to the most complete PDF, unless the project asks to stop.
    let keep_going = direct_only && !project.config.stop_on_error;
    // Check warm eligibility BEFORE writing `.lemmata-running` so a leftover `.lemmata-running`
    // from an earlier hard crash disables warm builds while our own marker does not.
    let warm_candidate = can_go_direct && {
        let (p, t) = (project.clone(), tree.clone());
        tokio::task::spawn_blocking(move || warm_ok_with_tree(&p, &t))
            .await
            .unwrap_or(false)
    };
    // Write transient `.lemmata-running` instead of deleting `OK_STAMP` before spawn (`BD-3`).
    let running_guard = {
        let p = project.clone();
        tokio::task::spawn_blocking(move || RunningGuard::enter(&p))
            .await
            .map_err(|e| Error::SpawnTool("latexmk".into(), std::io::Error::other(e.to_string())))?
    };
    let prior_ok = running_guard.prior_ok();
    if !prior_ok {
        // Any existing `<stem>.pdf` / `.synctex.gz` did not come from a clean build (e.g. came
        // from `PartialWithErrors` or an earlier failure). Clear it before spawning so a fatal
        // non-truncating failure cannot falsely pass `written_since` within `MTIME_SLACK` or
        // shadow `<stem>.last-good.*` (`BD-9`).
        remove_stale_primary_outputs(project);
    }
    // After a build with errors that still wrote a PDF the next one goes direct too, without the
    // precompiled preamble: a failure with it would cost a second run to clear it.
    let warm = warm_candidate && (prior_ok || running_guard.prior_partial());
    // A warm rebuild can start from the precompiled preamble; an explicit Recompile never does.
    let fmt = match &engine {
        Some(e) if warm && prior_ok && !force && format::eligible(project, opts.miktex) => {
            format::usable_with_tree(project, e, &tree)
        }
        _ => None,
    };
    let preamble = preamble_note(fmt.is_some(), warm, !prior_ok, force, project, opts.miktex);
    let mut backed_up = false;
    // On skipping, the earlier failure's output file stays to explain the note below.
    let mut status = Status::Failed;
    let mut direct_log: Option<String> = None;
    let mut needs_latexmk = false;
    let mut ran_latexmk = false;
    if warm {
        if prior_ok && !backed_up {
            preserve_last_good_rename(project);
            backed_up = true;
        }
        match direct_build(
            project,
            opts,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
            fmt.as_deref(),
            // Warm builds exclude what only latexmk handles (latexmkrc, custom indexes), so they
            // keep going past errors themselves, as latexmk -f would.
            !project.config.stop_on_error,
            &tree,
            !direct_only,
        )
        .await
        {
            Ok(res) => {
                status = res.status;
                direct_log = res.log;
                needs_latexmk = res.needs_latexmk;
            }
            // The engine could not start: latexmk can still run it (and say why not).
            Err(_) if has_latexmk => needs_latexmk = true,
            Err(_) => {}
        }
    }
    let fmt_failed = fmt.is_some() && status == Status::Failed && !needs_latexmk;
    if fmt_failed {
        // Its errors could be the format's own: only a build without it gets to report them.
        let _ = std::fs::remove_file(project.log_path());
        direct_log = None;
    }
    // A failed warm build already went on past its errors; only one that started from the
    // precompiled preamble runs again without it, in case the errors are the format's.
    let settled = warm && !needs_latexmk && (status != Status::Failed || !fmt_failed);
    let mut fell_back = false;
    if !settled && (no_latexmk || (fmt_failed && can_go_direct)) {
        if prior_ok && !backed_up {
            preserve_last_good_rename(project);
        }
        let res = direct_build(
            project,
            opts,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
            None,
            // Without latexmk, or after the format failed in a warm build: on past errors.
            !project.config.stop_on_error,
            &tree,
            false,
        )
        .await?;
        status = res.status;
        direct_log = res.log;
    } else if !settled && skip_latexmk && can_go_direct {
        if prior_ok && !backed_up {
            preserve_last_good_rename(project);
        }
        let res = direct_build(
            project,
            opts,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
            None,
            keep_going,
            &tree,
            false,
        )
        .await?;
        status = res.status;
        direct_log = res.log;
        // Cold direct build under `skip_latexmk` preserves the one-time fallback note without
        // spamming it on subsequent warm rebuilds (`BUG-046`).
        fell_back = !warm;
    } else if !settled {
        direct_log = None;
        ran_latexmk = true;
        // Clear any log left by a failed warm direct_build pass so `log_fresh` reflects only
        // whether latexmk itself managed to invoke TeX.
        let _ = std::fs::remove_file(project.log_path());
        if prior_ok && !backed_up {
            preserve_last_good_copy(project);
        }
        unlink_if_symlink(&output_path);
        let (out, err) =
            match std::fs::File::create(&output_path).and_then(|f| f.try_clone().map(|g| (f, g))) {
                Ok((f, g)) => (Stdio::from(f), Stdio::from(g)),
                Err(_) => (Stdio::null(), Stdio::null()),
            };
        let mut cmd = Command::new(opts.latexmk);
        cmd.args(latexmk_args(project, opts.miktex))
            .current_dir(&project.root)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        set_path(&mut cmd, opts);
        set_tex_env(&mut cmd, project);
        status = match run_step(
            cmd,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
        )
        .await
        {
            Ok(s) => s.ok_or_else(|| {
                Error::SpawnTool("latexmk".into(), std::io::Error::other("could not start"))
            })?,
            // Blocked from starting (a Windows policy): the direct build below can still work.
            Err(Error::SpawnTool(_, e)) if can_go_direct => {
                let _ = std::fs::write(&output_path, e.to_string());
                Status::Failed
            }
            Err(e) => {
                running_guard.finish_failed();
                return Err(e);
            }
        };
    }

    // latexmk can fail to start at all (Perl missing, or blocked by a Windows
    // application control policy) and then writes no log. Rather than give up,
    // run the engine ourselves: the same passes, without latexmk.
    let log_fresh = written_since(&project.log_path(), started_at);
    if !direct_only && status == Status::Failed && !log_fresh && can_go_direct {
        match direct_build(
            project,
            opts,
            deadline.saturating_duration_since(Instant::now()),
            &mut cancel,
            None,
            !project.config.stop_on_error,
            &tree,
            false,
        )
        .await
        {
            Ok(res) => {
                status = res.status;
                direct_log = res.log;
                fell_back = true;
                ran_latexmk = false;
            }
            Err(e) => eprintln!("lemmata: building without latexmk failed too: {e}"),
        }
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    if status == Status::Cancelled {
        running_guard.finish_cancelled();
        let last_good = last_good_pdf(project);
        let last_st = last_good.as_ref().and_then(|_| last_good_synctex(project));
        let freshness = if last_good.is_some() {
            PdfFreshness::Stale
        } else {
            PdfFreshness::None
        };
        return Ok(Outcome {
            status,
            duration_ms,
            pdf: None,
            pdf_freshness: freshness,
            last_good_pdf: last_good,
            last_good_synctex: last_st,
            diagnostics: Vec::new(),
            latexmk_failed: false,
            profile: Profile {
                steps: Vec::new(),
                preamble: Some(preamble),
            },
        });
    }
    if status == Status::Timeout {
        running_guard.finish_failed();
        let mut d = read_log_with(project, None, Some(started_at));
        d.insert(
            0,
            Diagnostic {
                severity: lemmata_log::Severity::Error,
                kind: lemmata_log::Kind::Other,
                file: None,
                line: None,
                message: format!(
                    "The build took longer than {} seconds and was stopped.",
                    limit.as_secs()
                ),
                hint: Some(
                    "Try Fast mode in the Recompile menu, or look for an endless loop in a macro. You can change the limit with timeout_secs in lemmata.toml.".into(),
                ),
                fix: None,
                secondary: false,
            },
        );
        let last_good = last_good_pdf(project);
        let last_st = last_good.as_ref().and_then(|_| last_good_synctex(project));
        let freshness = if last_good.is_some() {
            remove_stale_primary_outputs(project);
            PdfFreshness::Stale
        } else {
            PdfFreshness::None
        };
        return Ok(Outcome {
            status,
            duration_ms,
            pdf: None,
            pdf_freshness: freshness,
            last_good_pdf: last_good,
            last_good_synctex: last_st,
            diagnostics: d,
            latexmk_failed: false,
            profile: Profile {
                steps: Vec::new(),
                preamble: Some(preamble),
            },
        });
    }

    let pdf = project.pdf_path();
    let fresh = written_since(&pdf, started_at) && file_signature(&pdf) != pdf_before;
    let mut diagnostics = read_log_with(project, direct_log, Some(started_at));
    post_process_off_thread(
        project,
        &mut diagnostics,
        started_at,
        &tree,
        opts.installer,
        had_shell_escape,
    )
    .await;

    if fell_back {
        let tail = tail_of(
            &String::from_utf8_lossy(&read_tail(&output_path, 16_000)),
            4000,
        );
        let mut note = lemmata_log::launcher::launcher_failure(&tail);
        note.severity = lemmata_log::Severity::Info;
        note.message = format!(
            "latexmk could not run, so Lemmata built with {} directly. {}",
            project.config.engine.binary(),
            note.message
        );
        diagnostics.push(note);
    }

    // Failed without a single error in the log: latexmk never got to TeX.
    if status == Status::Failed
        && !diagnostics
            .iter()
            .any(|d| d.severity == lemmata_log::Severity::Error)
    {
        let tail = tail_of(
            &String::from_utf8_lossy(&read_tail(&output_path, 16_000)),
            4000,
        );
        diagnostics.insert(0, lemmata_log::launcher::launcher_failure(&tail));
    }

    let pdf_valid = is_valid_pdf(&pdf);
    let (out_pdf, pdf_freshness) = if status == Status::Success && fresh && pdf_valid {
        running_guard.finish_success();
        preserve_last_good_copy(project);
        {
            let (p, f, t) = (project.clone(), files.clone(), tree.clone());
            let _ = tokio::task::spawn_blocking(move || {
                mark_ok_with_tree(&p, started_at, &f, &t, ran_latexmk)
            })
            .await;
        }
        if fmt_failed {
            format::reject(project);
        }
        if let Some(e) = engine
            && format::eligible(project, opts.miktex)
        {
            let (p, path, t) = (project.clone(), path_env(opts), tree.clone());
            let _ =
                tokio::task::spawn_blocking(move || format::spawn_with_tree(p, e, path, limit, &t))
                    .await;
        }
        (Some(pdf), PdfFreshness::Fresh)
    } else if status == Status::Failed && fresh && pdf_valid {
        running_guard.finish_partial(&project.main.to_string_lossy());
        (Some(pdf), PdfFreshness::PartialWithErrors)
    } else {
        running_guard.finish_failed();
        let freshness = if last_good_pdf(project).is_some() {
            if status != Status::Success || !pdf_valid {
                remove_stale_primary_outputs(project);
            }
            PdfFreshness::Stale
        } else {
            PdfFreshness::None
        };
        (None, freshness)
    };

    let last_good = last_good_pdf(project);
    let last_st = last_good.as_ref().and_then(|_| last_good_synctex(project));
    Ok(Outcome {
        status,
        duration_ms,
        pdf: out_pdf,
        pdf_freshness,
        last_good_pdf: last_good,
        last_good_synctex: last_st,
        diagnostics,
        latexmk_failed: fell_back,
        profile: Profile {
            steps: Vec::new(),
            preamble: Some(preamble),
        },
    })
}
