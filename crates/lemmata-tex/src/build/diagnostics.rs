use super::*;

/// Why a build did or didn't start from the precompiled preamble (`Profile::preamble`).
pub fn preamble_note(
    used: bool,
    warm: bool,
    after_errors: bool,
    force: bool,
    project: &Project,
    miktex: bool,
) -> &'static str {
    if used {
        "precompiled"
    } else if force {
        "explicit recompile"
    } else if !warm {
        "cold build"
    } else if after_errors {
        "last build had errors"
    } else {
        format::refusal(project, miktex).unwrap_or("not ready yet")
    }
}

/// What a build of a project the user hasn't trusted leaves out, said once per build.
pub fn restricted_notes(project: &Project, had_shell_escape: bool) -> Vec<Diagnostic> {
    let note = |message: &str| Diagnostic {
        severity: lemmata_log::Severity::Info,
        kind: lemmata_log::Kind::Other,
        file: None,
        line: None,
        message: message.into(),
        hint: Some("Trust the project in its settings if you know where it comes from.".into()),
        fix: None,
        secondary: false,
    };
    let mut notes = Vec::new();
    if had_shell_escape {
        notes.push(note(
            "This project asks for shell escape, which can run external programs, so restricted builds keep it turned off.",
        ));
    }
    if has_project_latexmkrc(project) {
        notes.push(note(
            "This project has a latexmkrc, which can run programs, so restricted builds leave it out.",
        ));
    }
    let index = std::fs::read_dir(project.outdir_abs()).is_ok_and(|d| {
        d.flatten().any(|e| {
            e.path()
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| ["idx", "glo", "nlo", "acn"].contains(&x))
        })
    });
    if index {
        notes.push(note(
            "This document makes an index or glossary. Restricted builds don't run the tools that sort them.",
        ));
    }
    notes
}

pub fn format_did_you_mean(suggestions: &[&str]) -> String {
    let shown: Vec<String> = suggestions
        .iter()
        .take(3)
        .map(|s| format!("`{s}`"))
        .collect();
    match shown.as_slice() {
        [] => String::new(),
        [a] => format!("Did you mean {a}?"),
        [a, b] => format!("Did you mean {a} or {b}?"),
        [a, b, c, ..] => format!("Did you mean {a}, {b}, or {c}?"),
    }
}

/// Runs shared diagnostic post-processing (`.blg` merge, outdir stripping, `pkgmap` install fix
/// or `suggest_similar` typo hints, Tectonic bundle hints, `restricted_notes`, and cascade
/// collapsing). Shared by `build_with`, `tectonic::build`, and `cached_outcome_with` (`BUG-046`).
pub fn post_process_diagnostics(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    started_at: SystemTime,
    tree: &[lemmata_project::Entry],
    installer: Option<lemmata_pkgmap::Installer<'_>>,
    had_shell_escape: bool,
    tectonic: bool,
) {
    merge_blg_with_tree(project, diagnostics, started_at, tree);
    finalize_diagnostics(project, diagnostics, installer, had_shell_escape, tectonic);
}

/// [`post_process_diagnostics`] with the `.blg` merge, which reads files, on the blocking pool.
pub async fn post_process_off_thread(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    started_at: SystemTime,
    tree: &[lemmata_project::Entry],
    installer: Option<lemmata_pkgmap::Installer<'_>>,
    had_shell_escape: bool,
) {
    let (p, t, mut d) = (project.clone(), tree.to_vec(), std::mem::take(diagnostics));
    d = tokio::task::spawn_blocking(move || {
        merge_blg_with_tree(&p, &mut d, started_at, &t);
        d
    })
    .await
    .unwrap_or_default();
    finalize_diagnostics(project, &mut d, installer, had_shell_escape, false);
    *diagnostics = d;
}

/// Runs diagnostic refinement after `.blg` merging (and any engine-specific stderr diagnostics):
/// strips build-folder paths, attaches `pkgmap` fixes or `suggest_similar` typo hints, applies
/// Tectonic bundle hints, appends untrusted `restricted_notes`, and collapses cascade errors.
pub fn finalize_diagnostics(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    installer: Option<lemmata_pkgmap::Installer<'_>>,
    had_shell_escape: bool,
    tectonic: bool,
) {
    // Files in the build folder (.bbl, .aux) aren't something the user can edit.
    let norm_rel = |s: &str| {
        let mut norm = s.replace('\\', "/");
        while let Some(rest) = norm.strip_prefix("./") {
            norm = rest.to_string();
        }
        norm
    };
    let outdir = norm_rel(&project.config.outdir)
        .trim_end_matches('/')
        .to_string();
    for d in diagnostics.iter_mut() {
        if d.file.as_deref().is_some_and(|f| {
            let nf = norm_rel(f);
            !outdir.is_empty()
                && (nf == outdir || nf.strip_prefix(&outdir).is_some_and(|r| r.starts_with('/')))
        }) {
            d.file = None;
            d.line = None;
        }
        if let lemmata_log::Kind::MissingFile { name } = &d.kind {
            if lemmata_pkgmap::lookup(name).is_some() {
                if !tectonic
                    && let Some(installer) = installer
                    && let Some(f) = lemmata_pkgmap::fix_for(name, installer)
                {
                    d.fix = Some(lemmata_log::Fix {
                        explanation: f.explanation,
                        command: f.command,
                        package: None,
                        action: None,
                    });
                }
            } else {
                let similar = lemmata_pkgmap::suggest_similar(name);
                if !similar.is_empty() {
                    d.hint = Some(format!(
                        "{} Check the spelling of `{name}`.",
                        format_did_you_mean(&similar)
                    ));
                }
            }
        }
    }
    if tectonic {
        crate::tectonic::refine_tectonic_diagnostics(diagnostics);
    }
    if !project.trusted {
        diagnostics.extend(restricted_notes(project, had_shell_escape));
    }
    lemmata_log::mark_cascades(diagnostics);
}

/// The result of the last good build again, when nothing changed since; `tree` and `files`
/// (its `files_hash_with_tree`) are what this build reads.
pub fn cached_outcome_with(
    project: &Project,
    started: Instant,
    tree: &[lemmata_project::Entry],
    files: &str,
    installer: Option<lemmata_pkgmap::Installer<'_>>,
    had_shell_escape: bool,
    tectonic: bool,
) -> Option<Outcome> {
    if !up_to_date_hashed(project, tree, files) {
        return None;
    }
    let stamp_time = std::fs::metadata(project.outdir_abs().join(OK_STAMP))
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut diagnostics = read_log(project);
    post_process_diagnostics(
        project,
        &mut diagnostics,
        stamp_time,
        tree,
        installer,
        had_shell_escape,
        tectonic,
    );
    let last_good = last_good_pdf(project);
    let last_st = last_good.as_ref().and_then(|_| last_good_synctex(project));
    Some(Outcome {
        status: Status::Success,
        duration_ms: started.elapsed().as_millis() as u64,
        pdf: None,
        pdf_freshness: PdfFreshness::Fresh,
        last_good_pdf: last_good,
        last_good_synctex: last_st,
        diagnostics,
        latexmk_failed: false,
        profile: Default::default(),
    })
}

/// The bibliography tool's own log explains what the main log can't.
#[cfg(test)]
pub fn merge_blg(project: &Project, diagnostics: &mut Vec<Diagnostic>, started_at: SystemTime) {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    merge_blg_with_tree(project, diagnostics, started_at, &tree);
}

pub fn merge_blg_with_tree(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
    started_at: SystemTime,
    tree: &[lemmata_project::Entry],
) {
    let blg_path = out_file(project, "blg");
    // The tool is rightly skipped when its input is unchanged: its log from the last run still holds.
    let resolved = resolve_bib_backend(project);
    let expected_fp = match resolved {
        ResolvedBib::Biber => bib_fingerprint_with_tree(project, true, tree),
        ResolvedBib::Bibtex => bib_fingerprint_with_tree(project, false, tree),
        ResolvedBib::None => None,
    };
    let blg_ok = written_since(&blg_path, started_at)
        || (blg_path.is_file()
            && expected_fp.is_some_and(|fp| {
                read_stamp(&out_file(project, "lemmata-bib")).is_some_and(|s| s == fp)
            }));
    if blg_ok && let Ok(bytes) = lemmata_env::fs::read(&blg_path) {
        for d in lemmata_log::parse_blg(&String::from_utf8_lossy(&bytes)) {
            // A missing key is already reported from the main log.
            let known = matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. })
                && diagnostics.iter().any(|x| x.kind == d.kind);
            if !known {
                diagnostics.push(d);
            }
        }
    } else if diagnostics
        .iter()
        .any(|d| matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. }))
    {
        for d in diagnostics.iter_mut() {
            if matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. }) {
                d.hint = Some("The bibliography tool did not run, most often because a .bib file named in \\addbibresource{} or \\bibliography{} is missing from the project. Also check that biber (or bibtex) is installed.".into());
            }
        }
    }
}
