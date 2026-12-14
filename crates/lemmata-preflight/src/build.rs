//! What the last build left behind: the log (for overfull boxes, undefined references and the
//! page count) and whether it is current.

use crate::report::{CheckId, Item, Status, push_findings};
use crate::{Ctx, normalize_file};
use lemmata_log::{Diagnostic, Kind};
use lemmata_project::Project;
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

pub(crate) struct Build {
    /// The build log's text; `None` when the project was not built (or the log is unreadable).
    pub log: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
    /// The log is at least as new as every source file.
    pub fresh: bool,
    /// From TeX's `Output written on x.pdf (N pages, …)`.
    pub pages_in_log: Option<u32>,
}

static OUTPUT_WRITTEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Output written on .+? \((\d+) pages?\b").unwrap());
static OVERFULL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Overfull \\hbox \((-?\d+(?:\.\d+)?)pt too wide").unwrap());

pub(crate) fn load(project: &Project, newest_source: u64) -> Build {
    let stem = project.main.file_stem().unwrap_or_default().to_os_string();
    let mut name = stem;
    name.push(".log");
    let rel = Path::new(&project.config.outdir).join(name);
    let log = lemmata_env::fs::read_project_text(
        &project.root,
        project.trusted,
        &rel,
        lemmata_env::fs::TEXT_LIMIT,
    )
    .ok();
    let Some(text) = &log else {
        return Build {
            log: None,
            diagnostics: Vec::new(),
            fresh: false,
            pages_in_log: None,
        };
    };
    let built_at = std::fs::metadata(project.root.join(&rel))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Build {
        diagnostics: lemmata_log::parse(text),
        fresh: built_at >= newest_source,
        pages_in_log: OUTPUT_WRITTEN
            .captures_iter(text)
            .last()
            .and_then(|c| c[1].parse().ok()),
        log,
    }
}

impl Build {
    /// Labels the build itself found undefined; `None` when the log cannot vouch for the sources
    /// (no log, or the sources changed since).
    pub fn undefined_labels(&self) -> Option<HashSet<&str>> {
        if self.log.is_none() || !self.fresh {
            return None;
        }
        Some(
            self.diagnostics
                .iter()
                .filter_map(|d| match &d.kind {
                    Kind::UndefinedReference { key } => Some(key.as_str()),
                    _ => None,
                })
                .collect(),
        )
    }
}

pub(crate) fn check_build(ctx: &Ctx, out: &mut Vec<Item>) {
    let item = if ctx.build.log.is_none() {
        Item::new(
            CheckId::Build,
            Status::Warn,
            "No build log: the project has not been built, so overfull boxes and the page count could not be checked",
        )
        .hint("Build the project first, or run `lemmata preflight --build`.")
    } else if !ctx.build.fresh {
        Item::new(
            CheckId::Build,
            Status::Warn,
            "The sources changed after the last build, so the build log may be out of date",
        )
        .hint("Build again before trusting the page count and the overfull boxes.")
    } else {
        Item::pass(CheckId::Build, "The build log is up to date")
    };
    out.push(item);
}

pub(crate) fn check_overfull(ctx: &Ctx, out: &mut Vec<Item>) {
    let Some(status) = ctx.profile.overfull.status() else {
        return;
    };
    if ctx.build.log.is_none() {
        return;
    }
    let tolerance = f64::from(ctx.profile.overfull_tolerance_pt);
    let found: Vec<Item> = ctx
        .build
        .diagnostics
        .iter()
        .filter(|d| d.kind == Kind::BadBox)
        .filter_map(|d| {
            let c = OVERFULL.captures(&d.message)?;
            let pt: f64 = c[1].parse().ok()?;
            if pt <= tolerance {
                return None;
            }
            let item = Item::new(
                CheckId::Overfull,
                status,
                format!("Overfull \\hbox, {pt}pt too wide"),
            )
            .hint("Rephrase the line, allow hyphenation, or resize the figure or table.");
            Some(match &d.file {
                Some(file) => item.at(normalize_file(file), d.line),
                None => item,
            })
        })
        .collect();
    push_findings(out, CheckId::Overfull, status, found, || {
        if tolerance > 0.0 {
            format!("No overfull \\hbox wider than {tolerance}pt")
        } else {
            "No overfull \\hbox".to_string()
        }
    });
}
