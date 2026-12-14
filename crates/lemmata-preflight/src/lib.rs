//! Journal and conference pre-flight: the checks a project should pass before it is submitted.
//!
//! [`run`] reads the project and the log of its last build, applies a [`Profile`] (`arxiv`,
//! `ieee`, `acm`, `thesis` or `generic`, plus `[preflight]` overrides from `lemmata.toml`) and
//! returns a [`PreflightReport`]: one [`Item`] per finding, each `Pass`, `Warn` or `Fail`, with
//! `file:line` where the finding has a place. It never builds anything itself, so it is cheap;
//! callers that want a fresh build (`lemmata preflight --build`) build first.
//!
//! The checks: unresolved `\ref`/`\pageref`/`\cite`, missing input files, overfull hboxes (from
//! the build log), unused figures and `.bib` entries, `TODO`/`FIXME` markers, page and word
//! bounds, and for the `arxiv` profile forbidden files in the project folder.
//!
//! Everything here does blocking file I/O: call [`run`] off the UI thread.
//!
//! This is separate from `lemmata_project::export::preflight_arxiv`, the readiness check that
//! the arXiv export dialog runs against the files a build used (sizes, `00README.json`).

mod assets;
mod build;
mod counts;
mod hygiene;
mod inputs;
mod profile;
mod refs;
mod report;
mod source;
mod todos;

pub use profile::{Level, PROFILE_NAMES, Profile, ProfileName};
pub use report::{CheckId, Item, PreflightReport, Status, Summary};

use lemmata_project::Project;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error(
        "unknown pre-flight profile `{0}` (expected one of: arxiv, ieee, acm, thesis, generic)"
    )]
    UnknownProfile(String),
}

/// What every check reads.
pub(crate) struct Ctx<'a> {
    pub project: &'a Project,
    pub profile: &'a Profile,
    pub sources: &'a source::Sources,
    pub build: &'a build::Build,
}

/// `./sub\file.tex` as `sub/file.tex`.
pub(crate) fn normalize_file(file: &str) -> String {
    let file = file.replace('\\', "/");
    let mut rest = file.as_str();
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    rest.to_string()
}

/// Checks `project` against a profile: `profile` if given, else the one in `[preflight]` of
/// `lemmata.toml`, else `generic`.
pub fn run(project: &Project, profile: Option<ProfileName>) -> Result<PreflightReport, Error> {
    let profile = Profile::resolve(&project.config.preflight, profile)?;
    let sources = source::collect(project);
    let build = build::load(project, sources.newest_modified);
    let ctx = Ctx {
        project,
        profile: &profile,
        sources: &sources,
        build: &build,
    };
    let file_refs = inputs::scan(&sources);
    let words = lemmata_project::extras::counts(project).total_words;
    let pages = counts::pages(project, &build);

    // The order of `CheckId::ALL`.
    let mut items = Vec::new();
    build::check_build(&ctx, &mut items);
    refs::check(&ctx, &mut items);
    inputs::check(&ctx, &file_refs, &mut items);
    build::check_overfull(&ctx, &mut items);
    assets::check_figures(&ctx, &file_refs, &mut items);
    assets::check_bib(&ctx, &mut items);
    todos::check(&ctx, &mut items);
    counts::check_pages(&ctx, pages, &mut items);
    counts::check_words(&ctx, words, &mut items);
    hygiene::check(&ctx, &mut items);
    Ok(PreflightReport::new(profile.name, items, pages, words))
}
