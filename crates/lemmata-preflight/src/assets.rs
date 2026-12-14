//! Things the project carries that the document does not use: image files and `.bib` entries.

use crate::Ctx;
use crate::inputs::{self, Kind, Refs};
use crate::report::{CheckId, Item, push_findings};
use crate::source::flatten;
use std::collections::HashSet;
use std::path::Path;

/// Extensions of files `\includegraphics` can load.
const IMAGE_EXTS: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "eps", "svg", "gif", "tif", "tiff", "mps", "bmp",
];

/// Folder names that mark a PDF as a figure rather than, say, a cited paper.
const FIGURE_DIRS: &[&str] = &[
    "figures", "figure", "figs", "fig", "images", "image", "img", "imgs", "graphics", "plots",
    "pictures", "assets",
];

fn is_figure_candidate(rel: &str, figures_dir: &str) -> bool {
    let path = Path::new(rel);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !IMAGE_EXTS.contains(&ext.as_str()) {
        return false;
    }
    if ext != "pdf" {
        return true;
    }
    let figures_dir = figures_dir.trim_matches('/').trim_start_matches("./");
    (!figures_dir.is_empty() && rel.starts_with(&format!("{figures_dir}/")))
        || path
            .parent()
            .into_iter()
            .flat_map(Path::components)
            .any(|c| {
                c.as_os_str()
                    .to_str()
                    .is_some_and(|n| FIGURE_DIRS.contains(&n.to_ascii_lowercase().as_str()))
            })
}

pub(crate) fn check_figures(ctx: &Ctx, refs: &Refs, out: &mut Vec<Item>) {
    let Some(status) = ctx.profile.unused_figures.status() else {
        return;
    };
    let mut files = Vec::new();
    flatten(&ctx.sources.tree, &mut files);
    let candidates: Vec<String> = files
        .into_iter()
        .map(|e| e.path)
        .filter(|p| is_figure_candidate(p, &ctx.project.config.figures_dir))
        .collect();

    let mut used: HashSet<String> = HashSet::new();
    for r in refs.refs.iter().filter(|r| r.kind == Kind::Graphics) {
        used.extend(inputs::resolve(ctx, &refs.graphics_dirs, r));
    }
    // A file named in full anywhere in the live code (`\input{plot.tikz}`, a macro default)
    // counts as used too.
    let code: String = ctx
        .sources
        .files
        .iter()
        .flat_map(|s| s.lines.iter().map(|l| l.code.as_str()))
        .collect::<Vec<_>>()
        .join("\n");

    let found: Vec<Item> = candidates
        .iter()
        .filter(|rel| !used.contains(*rel))
        .filter(|rel| {
            let name = rel.rsplit('/').next().unwrap_or(rel);
            !code.contains(name)
        })
        .map(|rel| {
            Item::new(
                CheckId::UnusedFigures,
                status,
                format!("`{rel}` is never used by an \\includegraphics"),
            )
            .at(rel, None)
            .hint("Delete it, or include it. A figure used only through a macro looks unused.")
        })
        .collect();
    push_findings(out, CheckId::UnusedFigures, status, found, || {
        "Every image file is used".into()
    });
}

pub(crate) fn check_bib(ctx: &Ctx, out: &mut Vec<Item>) {
    let Some(status) = ctx.profile.unused_bib.status() else {
        return;
    };
    let files = lemmata_bib::bib_files(ctx.project);
    let cited = lemmata_bib::cited_keys(ctx.project);
    let library =
        lemmata_bib::manage::library(&ctx.project.root, ctx.project.trusted, &files, &cited);
    let found: Vec<Item> = library
        .entries
        .iter()
        .filter(|e| !e.cited)
        .map(|e| {
            Item::new(
                CheckId::UnusedBib,
                status,
                format!("Bibliography entry `{}` is never cited", e.entry.key),
            )
            .at(&e.entry.file, u32::try_from(e.line).ok())
            .hint("Remove it, or cite it.")
        })
        .collect();
    push_findings(out, CheckId::UnusedBib, status, found, || {
        "Every bibliography entry is cited".into()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_is_a_figure_only_in_a_figure_folder() {
        assert!(is_figure_candidate("figures/plot.pdf", "figures"));
        assert!(is_figure_candidate("chapters/img/plot.PDF", "figures"));
        assert!(is_figure_candidate("art/plot.pdf", "art"));
        assert!(!is_figure_candidate("related/other-paper.pdf", "figures"));
        assert!(!is_figure_candidate("main.pdf", "figures"));
        assert!(is_figure_candidate("logo.png", "figures"));
        assert!(!is_figure_candidate("notes.txt", "figures"));
    }
}
