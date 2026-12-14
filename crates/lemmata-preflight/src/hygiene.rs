//! arXiv bundle hygiene: files an upload of the project folder must not carry.
//!
//! The walk looks at what `lemmata export --zip` would pack (no hidden folders, no build
//! folder), plus hidden *files* that are known junk (`.DS_Store`). It reads names only.

use crate::Ctx;
use crate::report::{CheckId, Item, push_findings};
use std::path::Path;

/// Stop after this many entries, so a project holding a huge data folder stays quick.
const MAX_ENTRIES: usize = 50_000;
const MAX_DEPTH: usize = 12;

const OS_JUNK: &[&str] = &[".ds_store", "thumbs.db", "desktop.ini", "__macosx"];
/// Files a build leaves next to the sources; arXiv builds its own.
const ARTIFACT_SUFFIXES: &[&str] = &[
    ".aux",
    ".log",
    ".fls",
    ".fdb_latexmk",
    ".blg",
    ".bcf",
    ".toc",
    ".lof",
    ".lot",
    ".nav",
    ".snm",
    ".vrb",
    ".xdv",
    ".synctex.gz",
    ".run.xml",
];
const BACKUP_SUFFIXES: &[&str] = &["~", ".bak", ".swp", ".swo", ".orig", ".rej", ".tmp"];
const NESTED_SUFFIXES: &[&str] = &[
    ".zip", ".tar", ".tgz", ".gz", ".7z", ".rar", ".exe", ".dll", ".so", ".dylib", ".app",
];

/// What is wrong with the file called `name` (lower-cased by the caller), if anything.
fn problem(name: &str) -> Option<&'static str> {
    if OS_JUNK.contains(&name) {
        return Some("is an operating-system file");
    }
    if ARTIFACT_SUFFIXES.iter().any(|s| name.ends_with(s)) {
        return Some("is a build by-product; arXiv compiles the sources itself");
    }
    if BACKUP_SUFFIXES.iter().any(|s| name.ends_with(s))
        || name.starts_with(".#")
        || (name.starts_with('#') && name.ends_with('#'))
    {
        return Some("is an editor backup or temporary file");
    }
    if NESTED_SUFFIXES.iter().any(|s| name.ends_with(s)) {
        return Some("is an archive or program; arXiv rejects those");
    }
    None
}

/// arXiv accepts letters, digits and `_ + - . , =` in names.
fn is_portable(name: &str) -> bool {
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | '.' | ',' | '='))
}

fn walk(
    root: &Path,
    dir: &Path,
    outdir_rel: &Path,
    compiled_main: &str,
    depth: usize,
    budget: &mut usize,
    found: &mut Vec<(String, String)>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_text = rel.to_string_lossy().replace('\\', "/");
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        // A link is not followed: it may lead out of the project.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if rel == outdir_rel || (name.starts_with('.') && lower != "__macosx") {
                continue;
            }
            if lower == "__macosx" {
                found.push((rel_text, "is an operating-system folder".to_string()));
                continue;
            }
            if !is_portable(&name) {
                found.push((
                    rel_text.clone(),
                    "has characters arXiv does not accept in names (allowed: letters, digits and _ + - . , =)".to_string(),
                ));
            }
            walk(
                root,
                &path,
                outdir_rel,
                compiled_main,
                depth + 1,
                budget,
                found,
            );
        } else if kind.is_file() {
            if let Some(why) = problem(&lower) {
                found.push((rel_text, why.to_string()));
            } else if name.starts_with('.') {
                // Other hidden files (.gitignore…) are not packed by the exporter.
            } else if rel_text == compiled_main {
                found.push((
                    rel_text,
                    "is the compiled main document; arXiv rejects a PDF built from the sources you upload"
                        .to_string(),
                ));
            } else if !is_portable(&name) {
                found.push((
                    rel_text,
                    "has characters arXiv does not accept in names (allowed: letters, digits and _ + - . , =)".to_string(),
                ));
            }
        }
    }
}

pub(crate) fn check(ctx: &Ctx, out: &mut Vec<Item>) {
    let Some(status) = ctx.profile.bundle_hygiene.status() else {
        return;
    };
    let project = ctx.project;
    let compiled_main = project
        .main
        .with_extension("pdf")
        .to_string_lossy()
        .replace('\\', "/");
    let mut found = Vec::new();
    let mut budget = MAX_ENTRIES;
    walk(
        &project.root,
        &project.root,
        &lemmata_project::tidy_main(Path::new(&project.config.outdir)),
        &compiled_main,
        0,
        &mut budget,
        &mut found,
    );
    let items: Vec<Item> = found
        .into_iter()
        .map(|(rel, why)| {
            Item::new(CheckId::ForbiddenFiles, status, format!("`{rel}` {why}"))
                .at(&rel, None)
                .hint("Remove or rename it, or build the upload with `lemmata export --arxiv`, which packs only the files the build used.")
        })
        .collect();
    push_findings(out, CheckId::ForbiddenFiles, status, items, || {
        "No forbidden files in the project folder".into()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_classified() {
        assert!(problem(".ds_store").is_some());
        assert!(problem("main.aux").is_some());
        assert!(problem("main.synctex.gz").is_some());
        assert!(problem("notes.tex~").is_some());
        assert!(problem("#main.tex#").is_some());
        assert!(problem("data.zip").is_some());
        assert!(problem("main.tex").is_none());
        assert!(problem("main.bbl").is_none(), "arXiv needs the .bbl");
        assert!(is_portable("fig_1-a+b=c,d.png"));
        assert!(!is_portable("my figure.png"));
        assert!(!is_portable("größe.png"));
    }
}
