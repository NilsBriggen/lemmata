use super::*;

/// Outcome of one [`run_tool_with_stamp`] call.
pub enum ToolRun {
    /// The tool did not run: no binary, already attempted, or up to date.
    NotRun,
    /// The tool ran; `changed` says whether its outputs changed.
    Ran { changed: bool },
    /// The build was cancelled or timed out while the tool ran.
    Stopped(Status),
}

/// Runs one index/glossary tool and maintains its stamp, shared by the `.idx`, `.nlo` and
/// `.glo`/`.acn` steps of [`run_indices_and_glossaries`].
///
/// Skips the run when `fingerprint` was already attempted in this build or when the outputs are
/// present and the stamp records it. On success the stamp records the fingerprint; on a failed
/// run or spawn error it is removed. `changed` compares `snapshot()` before and after the run.
#[allow(clippy::too_many_arguments)]
pub async fn run_tool_with_stamp<S: PartialEq>(
    attempted: &mut Option<String>,
    fingerprint: String,
    outputs_present: bool,
    stamp: &Path,
    bin: impl FnOnce() -> Option<PathBuf>,
    args: impl FnOnce() -> Vec<OsString>,
    snapshot: impl Fn() -> S,
    project: &Project,
    opts: &BuildOptions<'_>,
    deadline: Instant,
    cancel: &mut oneshot::Receiver<()>,
) -> ToolRun {
    if attempted.as_deref() == Some(fingerprint.as_str())
        || (outputs_present && read_stamp(stamp).is_some_and(|s| s == fingerprint))
    {
        return ToolRun::NotRun;
    }
    let Some(bin) = bin() else {
        return ToolRun::NotRun;
    };
    *attempted = Some(fingerprint.clone());
    let before = snapshot();
    let mut cmd = Command::new(bin);
    cmd.args(args())
        .current_dir(project.outdir_abs())
        .env("openout_any", "p")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    set_path(&mut cmd, opts);
    match run_step(
        cmd,
        deadline.saturating_duration_since(Instant::now()),
        cancel,
    )
    .await
    {
        Ok(status) => {
            if let Some(s @ (Status::Cancelled | Status::Timeout)) = status {
                return ToolRun::Stopped(s);
            }
            if matches!(status, Some(Status::Success)) {
                let _ = write_build_file(stamp, &fingerprint);
            } else {
                let _ = std::fs::remove_file(stamp);
            }
            ToolRun::Ran {
                changed: snapshot() != before,
            }
        }
        Err(_) => {
            let _ = std::fs::remove_file(stamp);
            ToolRun::NotRun
        }
    }
}

/// Runs fingerprinted `makeindex` (`.idx`, `.nlo`) and `makeglossaries-lite` (fallback
/// `makeglossaries`) for standard `.glo`/`.acn` in `direct_build`, gated strictly on
/// `project.trusted` (`BD-2`, `EGM-B2`).
pub async fn run_indices_and_glossaries(
    project: &Project,
    opts: &BuildOptions<'_>,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
    attempted: &mut IndexAttempted,
) -> Result<Bib, Error> {
    // Strictly gated on `project.trusted`: MiKTeX ignores `openout_any=p`, and
    // `makeglossaries-lite` runs under `texlua` (a scripting interpreter).
    if !project.trusted {
        return Ok(Bib::Skipped);
    }
    let deadline = Instant::now() + limit;
    let stem = main_stem(project);
    let safe_stem = if stem.starts_with('-') {
        format!("./{stem}")
    } else {
        stem.clone()
    };
    let mut any_ran = false;
    let mut any_changed = false;

    // 1. Standard index (`<stem>.idx` -> `<stem>.ind`) via `makeindex`.
    let idx = out_file(project, "idx");
    if idx.is_file()
        && let Some(fp) = file_hash_prefixed("idx", std::slice::from_ref(&idx), "")
    {
        let ind = out_file(project, "ind");
        let stamp = out_file(project, "lemmata-idx");
        match run_tool_with_stamp(
            &mut attempted.idx,
            fp,
            ind.is_file(),
            &stamp,
            || helper(opts, "makeindex"),
            || vec![format!("{safe_stem}.idx").into()],
            || lemmata_env::fs::read(&ind).ok(),
            project,
            opts,
            deadline,
            cancel,
        )
        .await
        {
            ToolRun::Stopped(s) => return Ok(Bib::Stopped(s)),
            ToolRun::Ran { changed } => {
                any_ran = true;
                any_changed |= changed;
            }
            ToolRun::NotRun => {}
        }
    }

    // 2. Nomenclature (`<stem>.nlo` -> `<stem>.nls`) via `makeindex -s nomencl.ist`.
    let nlo = out_file(project, "nlo");
    if nlo.is_file()
        && let Some(fp) = file_hash_prefixed("nlo", std::slice::from_ref(&nlo), "")
    {
        let nls = out_file(project, "nls");
        let stamp = out_file(project, "lemmata-nlo");
        match run_tool_with_stamp(
            &mut attempted.nlo,
            fp,
            nls.is_file(),
            &stamp,
            || helper(opts, "makeindex"),
            || {
                vec![
                    format!("{safe_stem}.nlo").into(),
                    "-s".into(),
                    "nomencl.ist".into(),
                    "-o".into(),
                    format!("{safe_stem}.nls").into(),
                    "-t".into(),
                    format!("{safe_stem}.nlg").into(),
                ]
            },
            || lemmata_env::fs::read(&nls).ok(),
            project,
            opts,
            deadline,
            cancel,
        )
        .await
        {
            ToolRun::Stopped(s) => return Ok(Bib::Stopped(s)),
            ToolRun::Ran { changed } => {
                any_ran = true;
                any_changed |= changed;
            }
            ToolRun::NotRun => {}
        }
    }

    // 3. Standard glossaries/acronyms (`<stem>.glo` -> `.gls`, `<stem>.acn` -> `.acr`) via
    // `makeglossaries-lite` (preferred: works on Windows without Perl), fallback `makeglossaries`.
    if let Some(fp) = glossary_fingerprint(project) {
        let glo = out_file(project, "glo");
        let acn = out_file(project, "acn");
        let gls = out_file(project, "gls");
        let acr = out_file(project, "acr");
        let stamp = out_file(project, "lemmata-glo");
        let outputs_present =
            (!glo.is_file() || gls.is_file()) && (!acn.is_file() || acr.is_file());
        match run_tool_with_stamp(
            &mut attempted.glo,
            fp,
            outputs_present,
            &stamp,
            || {
                glossary_tool_with(
                    opts,
                    |n| which::which(n).ok(),
                    &crate::detect::helper_dirs(),
                )
            },
            || vec![safe_stem.clone().into()],
            || {
                (
                    lemmata_env::fs::read(&gls).ok(),
                    lemmata_env::fs::read(&acr).ok(),
                )
            },
            project,
            opts,
            deadline,
            cancel,
        )
        .await
        {
            ToolRun::Stopped(s) => return Ok(Bib::Stopped(s)),
            ToolRun::Ran { changed } => {
                any_ran = true;
                any_changed |= changed;
            }
            ToolRun::NotRun => {}
        }
    }

    if any_ran {
        Ok(Bib::Ran {
            changed: any_changed,
        })
    } else {
        Ok(Bib::Skipped)
    }
}
