use super::*;

pub enum Bib {
    Skipped,
    Ran { changed: bool },
    Stopped(Status),
}

/// Deterministic runtime bibliography backend for a build (`BD-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedBib {
    Biber,
    Bibtex,
    None,
}

pub fn read_aux_with_chapters(project: &Project) -> Option<String> {
    let mut aux = lemmata_env::fs::read_to_string(out_file(project, "aux")).ok()?;
    // \include sends its \citation and \bibdata lines to the chapter's own .aux, which main.aux names.
    let chapters: Vec<String> = aux
        .lines()
        .filter_map(|l| l.strip_prefix("\\@input{")?.strip_suffix('}'))
        .filter_map(lemmata_env::fs::inside_rel)
        .map(|n| lemmata_env::fs::read_to_string(project.outdir_abs().join(n)).unwrap_or_default())
        .collect();
    if !chapters.is_empty() {
        aux.push('\n');
        aux.push_str(&chapters.join("\n"));
    }
    Some(aux)
}

pub fn aux_has_bibdata(project: &Project) -> bool {
    read_aux_with_chapters(project).is_some_and(|aux| aux.contains("\\bibdata{"))
}

/// Checks `.fls` `OUTPUT` records for `<stem>.bcf`. Returns `None` when no `.fls` file exists.
pub fn fls_outputs_bcf(project: &Project) -> Option<bool> {
    let bytes = read_capped(&out_file(project, "fls"), LOG_CAP);
    if bytes.is_empty() {
        return None;
    }
    let fls = String::from_utf8_lossy(&bytes);
    let want = format!("{}.bcf", main_stem(project));
    let found = fls
        .lines()
        .filter_map(|l| l.strip_prefix("OUTPUT "))
        .any(|raw| {
            let norm = raw.trim().replace('\\', "/");
            let name = norm.rsplit('/').next().unwrap_or(&norm);
            if cfg!(windows) {
                name.eq_ignore_ascii_case(&want)
            } else {
                name == want
            }
        });
    Some(found)
}

/// Deterministically resolves which bibliography backend to run (`BD-1`):
/// - Explicit `Bib::Biber` / `Bib::Bibtex` in `project.config.bib` wins.
/// - For `Engine::Tectonic` with `Bib::Auto`, uses BibTeX at runtime without mutating `Config.bib`.
/// - Respects `% !BIB TS-program` / `% !BIB program` when `bib` is `Auto` and unset in `lemmata.toml`.
/// - Otherwise reads `.fls` `OUTPUT` entries for `<stem>.bcf` (→ Biber) and `.aux` + `\@input`
///   files for `\bibdata{` (→ BibTeX, deleting stale `<stem>.bcf` when switching from biblatex).
pub fn resolve_bib_backend(project: &Project) -> ResolvedBib {
    match MEMO.try_with(|m| m.borrow_mut().resolved_bib(project)) {
        Ok(b) => b,
        Err(_) => resolve_bib_backend_uncached(project),
    }
}

pub fn resolve_bib_backend_uncached(project: &Project) -> ResolvedBib {
    match project.config.bib {
        lemmata_project::Bib::Biber => return ResolvedBib::Biber,
        lemmata_project::Bib::Bibtex => return ResolvedBib::Bibtex,
        lemmata_project::Bib::Auto => {}
    }
    if project.config.engine == lemmata_project::Engine::Tectonic {
        return ResolvedBib::Bibtex;
    }
    if !lemmata_project::config_sets_key(&project.root, "bib")
        && let Some(magic) = lemmata_project::magic_bib(&project.main_abs())
    {
        return match magic {
            lemmata_project::Bib::Biber => ResolvedBib::Biber,
            lemmata_project::Bib::Bibtex => {
                if fls_outputs_bcf(project) == Some(false) {
                    let _ = std::fs::remove_file(out_file(project, "bcf"));
                }
                ResolvedBib::Bibtex
            }
            lemmata_project::Bib::Auto => ResolvedBib::None,
        };
    }
    let bcf = out_file(project, "bcf");
    match fls_outputs_bcf(project) {
        Some(true) if bcf.is_file() => ResolvedBib::Biber,
        Some(_) => {
            if bcf.is_file() {
                let _ = std::fs::remove_file(&bcf);
            }
            if aux_has_bibdata(project) {
                ResolvedBib::Bibtex
            } else {
                ResolvedBib::None
            }
        }
        None => {
            if aux_has_bibdata(project) {
                ResolvedBib::Bibtex
            } else if bcf.is_file() {
                ResolvedBib::Biber
            } else {
                ResolvedBib::None
            }
        }
    }
}

/// Hash of what the bibliography tool would read: the citations TeX collected
/// (from the .bcf for biber, the \citation lines of the .aux for bibtex) and the
/// size and time of every .bib file, prefixed with `biber:` or `bibtex:` (`BD-1`).
pub fn bib_fingerprint_with_tree(
    project: &Project,
    biber: bool,
    tree: &[lemmata_project::Entry],
) -> Option<String> {
    match MEMO.try_with(|m| m.borrow_mut().bib_fingerprint(project, biber, tree)) {
        Ok(fp) => fp,
        Err(_) => bib_fingerprint_uncached(project, biber, tree),
    }
}

pub fn bib_fingerprint_uncached(
    project: &Project,
    biber: bool,
    tree: &[lemmata_project::Entry],
) -> Option<String> {
    let mirror = |ext: &str| out_file(project, ext);
    let mut h = StableHasher::new();
    if biber {
        h.update_u8(1);
        h.update_bytes(&lemmata_env::fs::read(mirror("bcf")).ok()?);
    } else {
        h.update_u8(0);
        let aux = read_aux_with_chapters(project)?;
        if !aux.contains("\\bibdata{") {
            return None;
        }
        for line in aux.lines().filter(|l| {
            l.starts_with("\\citation") || l.starts_with("\\bibstyle") || l.starts_with("\\bibdata")
        }) {
            h.update_u8(1);
            h.update_str(line);
        }
        h.update_u8(0);
    }
    let bibs = bib_files_with_tree(tree);
    h.update_u64(bibs.len() as u64);
    for e in &bibs {
        h.update_str(&e.path);
        update_bib_source(&mut h, &project.root.join(&e.path));
    }
    // The sources the tool read last time, as its log names them: a .bib outside the project
    // (`\addbibresource{~/library.bib}`) is not among the project's files.
    let blg = read_stamp(&mirror("blg")).unwrap_or_default();
    for line in blg.lines() {
        let named = line
            .split_once("Found BibTeX data source '")
            .and_then(|(_, r)| r.split_once('\''))
            .map(|(p, _)| p)
            .or_else(|| {
                line.strip_prefix("Database file #")
                    .and_then(|r| r.split_once(": "))
                    .map(|(_, p)| p.trim())
            });
        if let Some(p) = named {
            let path = [project.root.join(p), project.outdir_abs().join(p)]
                .into_iter()
                .find(|p| p.is_file());
            h.update_u8(1);
            h.update_str(p);
            match path {
                Some(path) => update_bib_source(&mut h, &path),
                None => h.update_stat(None),
            }
        }
    }
    h.update_u8(0);
    let tag = if biber { "biber" } else { "bibtex" };
    Some(format!("{tag}:{}", h.finish_hex()))
}

/// A bibliography source by content, so a reference manager writing the same file again (Better
/// BibTeX does on every library change) doesn't rerun the bibliography tool. By size and time
/// when it is very large.
pub fn update_bib_source(h: &mut StableHasher, path: &Path) {
    const CAP: u64 = 32 << 20;
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= CAP => match lemmata_env::fs::read(path) {
            Ok(bytes) => {
                h.update_u8(2);
                h.update_bytes(&bytes);
            }
            Err(_) => h.update_u8(3),
        },
        m => h.update_stat(m.ok().map(|m| (m.len(), m.modified().ok()))),
    }
}

/// The project's .bib files, extracted from an existing project tree.
pub fn bib_files_with_tree(entries: &[lemmata_project::Entry]) -> Vec<&lemmata_project::Entry> {
    fn walk<'a>(entries: &'a [lemmata_project::Entry], out: &mut Vec<&'a lemmata_project::Entry>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, out);
            } else if e.path.ends_with(".bib") {
                out.push(e);
            }
        }
    }
    let mut out = Vec::new();
    walk(entries, &mut out);
    out
}

#[cfg(test)]
pub fn bib_fingerprint(project: &Project, biber: bool) -> Option<String> {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    bib_fingerprint_with_tree(project, biber, &tree)
}

#[cfg(test)]
pub async fn run_bibliography(
    project: &Project,
    opts: &BuildOptions<'_>,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Bib, Error> {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    run_bibliography_with_tree(project, opts, limit, cancel, &tree).await
}

/// Runs biber or bibtex when the .bbl is missing or what the tool reads changed since it last ran.
pub async fn run_bibliography_with_tree(
    project: &Project,
    opts: &BuildOptions<'_>,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
    tree: &[lemmata_project::Entry],
) -> Result<Bib, Error> {
    let biber = match resolve_bib_backend(project) {
        ResolvedBib::Biber => true,
        ResolvedBib::Bibtex => false,
        ResolvedBib::None => return Ok(Bib::Skipped),
    };
    let mirror = |ext: &str| out_file(project, ext);
    let Some(fingerprint) = bib_fingerprint_with_tree(project, biber, tree) else {
        return Ok(Bib::Skipped);
    };
    let (bbl, stamp) = (mirror("bbl"), mirror("lemmata-bib"));
    if bbl.is_file() && read_stamp(&stamp).is_some_and(|s| s == fingerprint) {
        return Ok(Bib::Skipped);
    }
    let stem = main_stem(project);
    let outdir = project.config.outdir.trim_end_matches('/');
    let (name, args) = if biber {
        (
            "biber",
            vec![
                format!("--input-directory={outdir}"),
                format!("--output-directory={outdir}"),
                "--".into(),
                stem,
            ],
        )
    } else {
        // From the build folder, as latexmk does: the chapters' .aux files are named relative to it.
        let safe_stem = if stem.starts_with('-') {
            format!("./{stem}")
        } else {
            stem
        };
        ("bibtex", vec![safe_stem])
    };
    let Some(path) = helper(opts, name) else {
        return Ok(Bib::Skipped);
    };
    let before = lemmata_env::fs::read(&bbl).ok();
    let mut cmd = Command::new(path);
    cmd.args(args)
        .current_dir(if biber {
            project.root.clone()
        } else {
            project.outdir_abs()
        })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    set_path(&mut cmd, opts);
    if !biber {
        // The project's .bib and .bst files, then the user's own folders and the usual places.
        for var in ["BIBINPUTS", "BSTINPUTS"] {
            let mut dirs = vec![project.root.clone()];
            if let Some(old) = std::env::var_os(var) {
                dirs.extend(std::env::split_paths(&old).filter(|d| !d.as_os_str().is_empty()));
            }
            dirs.push(PathBuf::new());
            cmd.env(var, std::env::join_paths(dirs).unwrap_or_default());
        }
    }
    // A failing bibliography run shows up in the .blg; the next pass still matters.
    // A tool that cannot start (blocked by a policy) is like a missing one: the PDF is still built.
    let Ok(status) = run_step(cmd, limit, cancel).await else {
        let _ = std::fs::remove_file(&stamp);
        return Ok(Bib::Skipped);
    };
    if let Some(s @ (Status::Cancelled | Status::Timeout)) = status {
        return Ok(Bib::Stopped(s));
    }
    let succeeded = matches!(status, Some(Status::Success));
    if succeeded {
        let _ = write_build_file(&stamp, &fingerprint);
    } else {
        let _ = std::fs::remove_file(&stamp);
    }
    Ok(Bib::Ran {
        changed: !succeeded || lemmata_env::fs::read(&bbl).ok() != before,
    })
}
