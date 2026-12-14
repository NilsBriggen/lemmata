use super::*;

/// Written into the build folder when Lemmata prepares it. `clean` deletes
/// only where it finds this, so a build folder pointed at someone's own folder is safe.
pub const MARKER: &str = ".lemmata-build";

/// File types TeX and its helpers write next to the PDF. "Clear cached
/// files" removes only these, so a build folder that was ever pointed at a
/// source folder can't take sources with it.
pub const ARTEFACTS: &[&str] = &[
    "aux",
    "log",
    "toc",
    "lof",
    "lot",
    "out",
    "bbl",
    "blg",
    "bcf",
    "fls",
    "fdb_latexmk",
    "gz",
    "xml",
    "nav",
    "snm",
    "vrb",
    "xdv",
    "idx",
    "ind",
    "ilg",
    "nlo",
    "nls",
    "nlg",
    "glo",
    "gls",
    "glg",
    "ist",
    "xdy",
    "acn",
    "acr",
    "alg",
    "thm",
    "tdo",
    "spl",
    "pyg",
    "cut",
    "dvi",
    "run",
    "synctex",
    "bak",
    "mw",
    "loa",
    "lol",
    "brf",
    "lemmata-bib",
    "lemmata-idx",
    "lemmata-nlo",
    "lemmata-glo",
];

pub fn is_artefact(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            name.ends_with(".synctex.gz")
                || name.ends_with(".run.xml")
                || name.ends_with("-blx.bib")
                || path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| ARTEFACTS.contains(&e))
        })
        // The PDF is what the preview shows; it is kept.
        && path.extension().is_none_or(|e| e != "pdf")
}

/// Removes a non-symlink `_minted-*` / `_minted` directory without ever following symlinks (`BD-6`).
pub fn remove_minted_dir(dir: &Path) -> std::io::Result<usize> {
    let mut removed = 0;
    for e in std::fs::read_dir(dir)?.flatten() {
        let path = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            removed += remove_minted_dir(&path)?;
        } else if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    if std::fs::remove_dir(dir).is_ok() {
        removed += 1;
    }
    Ok(removed)
}

pub fn clean_dir(dir: &Path, keep: &Path) -> std::io::Result<usize> {
    let mut removed = 0;
    for e in std::fs::read_dir(dir)?.flatten() {
        let path = e.path();
        // Never follow links out of the build folder.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("_minted-") || n == "_minted")
            {
                removed += remove_minted_dir(&path)?;
                continue;
            }
            removed += clean_dir(&path, keep)?;
            // Mirrored folders are kept for the next build; drop them only when they are empty.
            if std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none())
                && std::fs::remove_dir(&path).is_ok()
            {
                removed += 1;
            }
        } else if path != keep && meta.is_file() && is_artefact(&path) {
            std::fs::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Deletes the TeX byproducts in the build folder (aux files, logs, synctex
/// data) except the PDF, so the next build starts from scratch. Returns how
/// many entries were removed. Refuses to touch a folder that contains the
/// project itself.
pub fn clean(project: &Project) -> std::io::Result<usize> {
    let outdir = project.outdir_abs();
    if !lemmata_project::valid_outdir(&project.config.outdir) || project.root.starts_with(&outdir) {
        return Err(std::io::Error::other(
            "the build folder is not a folder inside the project",
        ));
    }
    if !outdir.is_dir() {
        return Ok(0);
    }
    // A project can bring `.lemmata` or the build folder as a link to somewhere else.
    let inside = lemmata_project::canonical(&outdir).is_ok_and(|o| {
        lemmata_project::canonical(&project.root).is_ok_and(|r| o.starts_with(&r) && o != r)
    });
    if !inside {
        return Err(std::io::Error::other(
            "the build folder links to somewhere outside the project, so it is left alone",
        ));
    }
    // Lemmata's own default folder is safe even when a build from before the marker existed made it.
    if !outdir.join(MARKER).is_file() && project.config.outdir != lemmata_project::DEFAULT_OUTDIR {
        return Err(std::io::Error::other(
            "the build folder was not created by Lemmata, so it is left alone",
        ));
    }
    // Preserve a clean PDF to `.last-good.pdf` before removing `OK_STAMP` if no backup exists yet,
    // so a failed build right after `clean()` can still fall back cleanly (`BD-9`).
    if read_stamp(&outdir.join(OK_STAMP)).is_some_and(|s| s == project.main.to_string_lossy())
        && last_good_pdf(project).is_none()
    {
        preserve_last_good_copy(project);
    }
    let _ = std::fs::remove_file(outdir.join(OK_STAMP));
    let _ = std::fs::remove_file(outdir.join(PARTIAL_STAMP));
    let _ = std::fs::remove_file(outdir.join(RUNNING_STAMP));
    let _ = std::fs::remove_dir_all(outdir.join(format::DIR));
    clean_dir(&outdir, &project.pdf_path())
}

#[cfg(test)]
pub fn prepare_outdir(project: &Project) {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    prepare_outdir_with_tree(project, &tree);
}

/// `\include{chapters/x}` writes `chapters/x.aux` inside the output folder,
/// and TeX can't create folders, so mirror the project's folders there.
pub fn prepare_outdir_with_tree(project: &Project, tree: &[lemmata_project::Entry]) {
    fn mirror(entries: &[lemmata_project::Entry], outdir: &Path) {
        for e in entries.iter().filter(|e| e.is_dir) {
            let _ = std::fs::create_dir_all(outdir.join(&e.path));
            mirror(&e.children, outdir);
        }
    }
    let outdir = project.outdir_abs();
    // Only a folder Lemmata made (or found empty) is marked as its own; someone's data folder is not.
    let ours = std::fs::read_dir(&outdir).is_ok_and(|mut d| d.next().is_none()) || !outdir.exists();
    let _ = std::fs::create_dir_all(&outdir);
    if ours {
        let _ = std::fs::write(outdir.join(MARKER), "");
    }
    // A TeX run stopped part way leaves its file list as `pdflatex12345.fls`; one per cancel.
    for e in std::fs::read_dir(&outdir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let stray = name
            .strip_suffix(".fls")
            .and_then(|n| {
                ["pdflatex", "xelatex", "lualatex"]
                    .iter()
                    .find_map(|p| n.strip_prefix(p))
            })
            .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()));
        if stray {
            let _ = std::fs::remove_file(e.path());
        }
    }
    mirror(tree, &outdir);
}
