//! The project's source text, read once and shared by the checks.
//!
//! Every file goes through [`lemmata_env::fs::read_project_text`], so an untrusted project's
//! symlinks out of its folder are not followed.

use lemmata_project::{CodeScanner, Entry, Project};
use std::path::Path;

/// One source line with comments and verbatim text masked out of `code`.
pub(crate) struct Line {
    /// The live LaTeX of the line (byte offsets as in the file).
    pub code: String,
    /// The `%` comment, from the `%` on.
    pub comment: Option<String>,
}

pub(crate) struct Source {
    /// Relative to the project root, with forward slashes.
    pub rel: String,
    /// A `.tex` file (as opposed to a `.sty` or `.cls` one).
    pub is_tex: bool,
    pub lines: Vec<Line>,
}

pub(crate) struct Sources {
    /// Every `.tex`, `.sty` and `.cls` file in the project (not the build folder).
    pub files: Vec<Source>,
    /// The project's files as the sidebar lists them (no hidden files, no build folder).
    pub tree: Vec<Entry>,
    /// Newest change among the sources the build reads, in seconds since the epoch.
    pub newest_modified: u64,
}

pub(crate) fn flatten(entries: &[Entry], out: &mut Vec<Entry>) {
    for e in entries {
        if e.is_dir {
            flatten(&e.children, out);
        } else {
            out.push(Entry {
                children: Vec::new(),
                ..e.clone()
            });
        }
    }
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

pub(crate) fn collect(project: &Project) -> Sources {
    let tree =
        lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    let mut flat = Vec::new();
    flatten(&tree, &mut flat);

    let mut files = Vec::new();
    let mut newest_modified = 0;
    for entry in &flat {
        let ext = extension(&entry.path);
        if matches!(ext.as_str(), "tex" | "bib" | "sty" | "cls" | "bst") {
            newest_modified = newest_modified.max(entry.modified);
        }
        if !matches!(ext.as_str(), "tex" | "sty" | "cls") {
            continue;
        }
        let Ok(text) = lemmata_env::fs::read_project_text(
            &project.root,
            project.trusted,
            Path::new(&entry.path),
            lemmata_env::fs::TEXT_LIMIT,
        ) else {
            continue;
        };
        let mut scanner = CodeScanner::default();
        let lines = text
            .lines()
            .map(|raw| {
                let (code, comment_at) = scanner.scan_line(raw);
                Line {
                    code: code.into_owned(),
                    comment: comment_at.and_then(|at| raw.get(at..)).map(str::to_string),
                }
            })
            .collect();
        files.push(Source {
            rel: entry.path.clone(),
            is_tex: ext == "tex",
            lines,
        });
    }
    Sources {
        files,
        tree,
        newest_modified,
    }
}
