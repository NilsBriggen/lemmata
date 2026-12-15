//! Files the sources point at: `\input`, `\include`, `\includegraphics`, `\bibliography`…
//! A pointer to a file that is not there fails the build, or worse, only the upload.

use crate::Ctx;
use crate::report::{CheckId, Item, Status, push_findings};
use crate::source::Sources;
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `\input`, `\include`, `\subfile`: the name, or the name plus `.tex`.
    Tex,
    /// `\includegraphics`, `\includepdf`: the name, or the name plus an image extension.
    Graphics,
    /// `\bibliography` (name plus `.bib`) and `\addbibresource` (the exact name).
    Bib,
}

#[derive(Debug, Clone)]
pub(crate) struct FileRef {
    pub kind: Kind,
    pub name: String,
    pub file: String,
    pub line: u32,
}

pub(crate) struct Refs {
    pub refs: Vec<FileRef>,
    /// `\graphicspath{{figures/}{img/}}`, relative to the project root.
    pub graphics_dirs: Vec<String>,
}

/// The extensions a graphics name may leave out.
const IMAGE_EXTS: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "eps", "svg", "gif", "tif", "tiff", "mps", "bmp",
];

static COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\\(input|include|subfile|includegraphics|includesvg|includepdf|bibliography|addbibresource)\*?\s*(?:\[[^\]]*\])?\s*\{([^{}]*)\}",
    )
    .unwrap()
});
static GRAPHICSPATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\graphicspath\s*\{((?:\s*\{[^{}]*\}\s*)+)\}").unwrap());
static BRACED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^{}]*)\}").unwrap());

fn is_command(code: &str, at: usize) -> bool {
    code.as_bytes()[..at]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 0
}

/// `dir` and `name` joined as a project-relative path with forward slashes, or `None` when the
/// result leaves the project.
fn join(dir: &str, name: &str) -> Option<String> {
    let name = name.trim().trim_start_matches("./");
    let dir = dir.trim().trim_start_matches("./").trim_end_matches('/');
    let joined = if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    };
    let rel = lemmata_env::fs::inside_rel(&joined.replace('\\', "/"))?;
    Some(rel.to_string_lossy().replace('\\', "/"))
}

pub(crate) fn scan(sources: &Sources) -> Refs {
    let mut refs = Vec::new();
    let mut graphics_dirs = Vec::new();
    for source in &sources.files {
        for (i, line) in source.lines.iter().enumerate() {
            let code = &line.code;
            if let Some(c) = GRAPHICSPATH.captures(code) {
                graphics_dirs.extend(BRACED.captures_iter(&c[1]).map(|b| b[1].to_string()));
            }
            for c in COMMAND.captures_iter(code) {
                let whole = c.get(0).unwrap();
                if !is_command(code, whole.start()) {
                    continue;
                }
                let (kind, split) = match &c[1] {
                    "input" | "include" | "subfile" => (Kind::Tex, false),
                    "includegraphics" | "includesvg" | "includepdf" => (Kind::Graphics, false),
                    "bibliography" => (Kind::Bib, true),
                    _ => (Kind::Bib, false),
                };
                let names: Vec<&str> = if split {
                    c[2].split(',').collect()
                } else {
                    vec![&c[2]]
                };
                for name in names {
                    let name = name.trim();
                    // A name built by a macro, a URL, or a file outside the project is not ours.
                    if name.is_empty()
                        || name.contains(['\\', '#', '$'])
                        || name.contains("://")
                        || Path::new(name).is_absolute()
                    {
                        continue;
                    }
                    refs.push(FileRef {
                        kind,
                        name: name.to_string(),
                        file: source.rel.clone(),
                        line: i as u32 + 1,
                    });
                }
            }
        }
    }
    Refs {
        refs,
        graphics_dirs,
    }
}

/// The existing project files `r` can mean, as project-relative paths. Empty when it names
/// none: the file is missing.
pub(crate) fn resolve(ctx: &Ctx, graphics_dirs: &[String], r: &FileRef) -> Vec<String> {
    let main_dir = ctx
        .project
        .main
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let mut dirs: Vec<String> = vec![String::new()];
    if !main_dir.is_empty() {
        dirs.push(main_dir.clone());
    }
    if r.kind == Kind::Graphics {
        for g in graphics_dirs {
            dirs.push(g.clone());
            if !main_dir.is_empty() {
                dirs.push(format!("{main_dir}/{g}"));
            }
        }
    }
    let suffixes: Vec<String> = match r.kind {
        Kind::Tex => vec![String::new(), ".tex".into()],
        Kind::Graphics => std::iter::once(String::new())
            .chain(IMAGE_EXTS.iter().map(|e| format!(".{e}")))
            .collect(),
        Kind::Bib => vec![".bib".into(), String::new()],
    };
    // `\addbibresource` takes the exact name; `\bibliography` adds `.bib` (and is lenient here).
    let mut found = Vec::new();
    for dir in &dirs {
        for suffix in &suffixes {
            let Some(rel) = join(dir, &format!("{}{suffix}", r.name)) else {
                continue;
            };
            let full = ctx.project.root.join(&rel);
            if lemmata_env::fs::may_read(&ctx.project.root, ctx.project.trusted, &full)
                && full.is_file()
                && !found.contains(&rel)
            {
                found.push(rel);
            }
        }
    }
    found
}

pub(crate) fn check(ctx: &Ctx, refs: &Refs, out: &mut Vec<Item>) {
    let mut seen = std::collections::HashSet::new();
    let found: Vec<Item> = refs
        .refs
        .iter()
        .filter(|r| seen.insert((r.file.clone(), r.line, r.name.clone())))
        .filter(|r| resolve(ctx, &refs.graphics_dirs, r).is_empty())
        .map(|r| {
            let what = match r.kind {
                Kind::Tex => "input file",
                Kind::Graphics => "image",
                Kind::Bib => "bibliography file",
            };
            Item::new(
                CheckId::MissingInputs,
                Status::Fail,
                format!("The {what} `{}` does not exist", r.name),
            )
            .at(&r.file, Some(r.line))
            .hint("Check the name and the folder, or add the file to the project.")
        })
        .collect();
    push_findings(out, CheckId::MissingInputs, Status::Fail, found, || {
        "Every \\input, \\include, \\includegraphics and bibliography file exists".into()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_stays_inside_the_project() {
        assert_eq!(join("", "./a/b.tex").as_deref(), Some("a/b.tex"));
        assert_eq!(join("figs/", "x").as_deref(), Some("figs/x"));
        assert_eq!(join("./figs", "./x").as_deref(), Some("figs/x"));
        assert_eq!(join("", "../x"), None);
        assert_eq!(join("..", "x"), None);
    }
}
