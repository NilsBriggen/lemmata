//! `lemmata export`: the project's source files in one zip (`--zip`), an
//! arXiv-ready bundle (`--arxiv`), or arXiv submission preflight checks (`--preflight`).
//! All share their code with the app, in `lemmata_project::export`.

use crate::{compile, open, plain, print_diagnostics};
use anyhow::anyhow;
use lemmata_project::export::{self, ArxivOptions, PreflightReport, PreflightSeverity};
use lemmata_tex::Status;
use serde_json::json;
use std::path::Path;

/// What `--arxiv` does besides zipping.
pub struct Arxiv {
    pub strip: bool,
    pub flatten: bool,
    /// Export even when the build or preflight has errors.
    pub anyway: bool,
    /// Emit an arXiv v2 `00README.json` manifest inside the archive.
    pub readme: bool,
    /// Run and print arXiv submission preflight checks.
    pub preflight: bool,
    /// With `preflight`: treat warnings as errors.
    pub strict: bool,
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Prints a human-readable preflight report with all project-derived strings sanitized via `plain`.
fn print_preflight(report: &PreflightReport) {
    for check in &report.checks {
        let tag = match check.severity {
            PreflightSeverity::Ok => "ok   ",
            PreflightSeverity::Warning => "warn ",
            PreflightSeverity::Error => "error",
        };
        println!("[{tag}] {}: {}", plain(&check.label), plain(&check.detail));
    }
    println!(
        "Preflight: {} error(s), {} warning(s), {} file(s) ({})",
        report.error_count(),
        report.warning_count(),
        report.files.len(),
        format_bytes(report.total_bytes)
    );
}

/// Runs standalone arXiv preflight checks without writing a zip archive.
/// Returns `false` (exit 1) when errors are present (or warnings when `strict` is set).
pub fn run_preflight(dir: &Path, strict: bool, json: bool) -> anyhow::Result<bool> {
    let project = open(dir)?;
    let report = export::preflight_arxiv(&project);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_preflight(&report);
    }
    let failed = report.has_errors() || (strict && report.has_warnings());
    Ok(!failed)
}

/// Zips the project sources, or with `arxiv` the files of a fresh build.
/// Returns whether it succeeded.
pub async fn run(
    dir: &Path,
    out: &Path,
    with_pdf: bool,
    arxiv: Option<Arxiv>,
    json: bool,
) -> anyhow::Result<bool> {
    let project = open(dir)?;
    match arxiv {
        None => {
            let count = export::zip_project(&project, out, with_pdf).map_err(|e| anyhow!(e))?;
            if json {
                println!(
                    "{}",
                    json!({ "path": out.display().to_string(), "files": count })
                );
            } else {
                println!(
                    "{count} files written to {}",
                    plain(&out.display().to_string())
                );
            }
            Ok(true)
        }
        Some(a) => {
            // Like the app: build first, since the files used come from that build.
            let outcome = compile(&project).await?;
            if outcome.status != Status::Success && !a.anyway {
                if json {
                    println!("{}", serde_json::to_string_pretty(&outcome.diagnostics)?);
                } else {
                    print_diagnostics(&outcome.diagnostics);
                }
                eprintln!(
                    "The document doesn't build without errors, so arXiv would likely reject it. \
                     Fix them, or pass --anyway to export regardless."
                );
                return Ok(false);
            }
            let report = a.preflight.then(|| export::preflight_arxiv(&project));
            if let Some(ref report) = report {
                if !json {
                    print_preflight(report);
                }
                let blocked = report.has_errors() || (a.strict && report.has_warnings());
                if blocked && !a.anyway {
                    if json {
                        println!("{}", serde_json::to_string_pretty(report)?);
                    } else {
                        eprintln!(
                            "arXiv preflight found blocking issue(s). Fix them, or pass --anyway to export regardless."
                        );
                    }
                    return Ok(false);
                }
            }
            let count = export::zip_arxiv_with(
                &project,
                out,
                ArxivOptions {
                    include_readme: a.readme,
                    strip_comments: a.strip,
                    flatten: a.flatten,
                },
            )
            .map_err(|e| anyhow!(e))?;
            if json {
                if let Some(report) = report {
                    println!(
                        "{}",
                        json!({
                            "path": out.display().to_string(),
                            "files": count,
                            "preflight": report,
                        })
                    );
                } else {
                    println!(
                        "{}",
                        json!({ "path": out.display().to_string(), "files": count })
                    );
                }
            } else {
                println!(
                    "{count} files written to {}",
                    plain(&out.display().to_string())
                );
            }
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_preflight_blocks_on_errors_and_passes_warnings_unless_strict() {
        let tmp = crate::test_support::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n% TODO check\nHi\n\\end{document}\n",
        )
        .unwrap();
        // Unbuilt project has an Error -> fails even when non-strict.
        assert!(!run_preflight(tmp.path(), false, false).unwrap());

        // Built project with only a TODO warning -> passes when non-strict, fails when strict.
        let p = lemmata_project::Project::open(tmp.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.pdf_path(), b"%PDF-1.7\n%%EOF\n").unwrap();
        std::fs::write(p.outdir_abs().join("main.fls"), "INPUT main.tex\n").unwrap();
        assert!(run_preflight(tmp.path(), false, false).unwrap());
        assert!(!run_preflight(tmp.path(), true, false).unwrap());
    }
}
