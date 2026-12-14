//! `lemmata preflight`: checks the project against a journal, conference or thesis profile.

use crate::{compile, open, plain};
use lemmata_preflight::{PreflightReport, ProfileName, Status};
use std::path::Path;

/// Prints the report and returns whether the project passed: no failures, and with `strict`
/// no warnings either. With `build`, compiles first so the log the checks read is current.
pub async fn run(
    dir: &Path,
    profile: Option<&str>,
    build: bool,
    json: bool,
    strict: bool,
) -> anyhow::Result<bool> {
    let project = open(dir)?;
    let profile: Option<ProfileName> = profile.map(str::parse).transpose()?;
    if build {
        compile(&project).await?;
    }
    let report = lemmata_preflight::run(&project, profile)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report));
    }
    Ok(report.passed(strict))
}

/// The human-readable report, every project-derived string passed through [`plain`].
fn render(report: &PreflightReport) -> String {
    let mut out = String::new();
    let pages = report
        .pages
        .map_or_else(|| "pages unknown".to_string(), |p| format!("{p} pages"));
    out.push_str(&format!(
        "Pre-flight, {} profile: {pages}, {} words\n",
        report.profile, report.words
    ));
    for item in &report.items {
        let tag = match item.status {
            Status::Pass => "pass",
            Status::Warn => "warn",
            Status::Fail => "fail",
        };
        let place = item
            .location()
            .map(|l| format!("{}: ", plain(&l)))
            .unwrap_or_default();
        out.push_str(&format!(" {tag}  {place}{}\n", plain(&item.message)));
        if item.status != Status::Pass
            && let Some(hint) = &item.hint
        {
            out.push_str(&format!("       {}\n", plain(hint)));
        }
    }
    let s = report.summary;
    out.push_str(&format!(
        "{} failure(s), {} warning(s), {} passed\n",
        s.fail, s.warn, s.pass
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lemmata_project::Project;

    fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, Project) {
        let tmp = crate::test_support::tempdir().unwrap();
        for (name, body) in files {
            let path = tmp.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let p = Project::open(tmp.path()).unwrap();
        (tmp, p)
    }

    #[test]
    fn the_text_report_lists_places_hints_and_a_summary_and_strips_control_characters() {
        let (_tmp, p) = project(&[(
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n% TODO \u{1b}[31mfix\nSee \\ref{nope}.\n\\end{document}\n",
        )]);
        let report = lemmata_preflight::run(&p, Some(ProfileName::Thesis)).unwrap();
        let text = render(&report);
        assert!(
            text.starts_with("Pre-flight, thesis profile: pages unknown, "),
            "{text}"
        );
        assert!(
            text.contains(" fail  main.tex:3: Unfinished marker: % TODO [31mfix"),
            "{text}"
        );
        assert!(
            text.contains(" fail  main.tex:4: Reference to label `nope`"),
            "{text}"
        );
        assert!(
            text.contains("       Check the spelling"),
            "hints follow failures: {text}"
        );
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(text.ends_with("passed\n"), "{text}");
    }
}
