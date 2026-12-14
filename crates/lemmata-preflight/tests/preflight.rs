//! Each pre-flight check and profile, against small projects written to a temp folder.

use lemmata_preflight::{CheckId, Error, PreflightReport, ProfileName, Status, run};
use lemmata_project::Project;
use std::fs;
use std::path::Path;

const MAIN: &str = "\\documentclass{article}
\\usepackage{graphicx}
\\begin{document}
Hello \\cite{knuth}, see Figure~\\ref{fig:a} on page \\pageref{fig:a}.
\\begin{figure}\\includegraphics{figures/a.png}\\label{fig:a}\\end{figure}
\\bibliographystyle{plain}
\\bibliography{refs}
\\end{document}
";
const BIB: &str = "@book{knuth,\n  title = {The Art},\n  author = {Knuth},\n  year = {1984}\n}\n";

/// A temp project: the clean paper, with `extra` files added or replacing the defaults.
fn project(extra: &[(&str, &str)]) -> (tempfile::TempDir, Project) {
    let tmp = tempfile::tempdir().unwrap();
    let mut files: Vec<(&str, &str)> = vec![
        ("main.tex", MAIN),
        ("refs.bib", BIB),
        ("figures/a.png", "png"),
    ];
    for (name, body) in extra {
        files.retain(|(n, _)| n != name);
        files.push((name, body));
    }
    for (name, body) in files {
        write(tmp.path(), name, body);
    }
    let project = Project::open(tmp.path()).unwrap();
    (tmp, project)
}

fn write(root: &Path, name: &str, body: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// A build log, written after the sources so it counts as current.
fn log(root: &Path, body: &str) {
    write(root, ".lemmata/build/main.log", body);
}

fn pages_log(pages: u32) -> String {
    format!(
        "This is pdfTeX\n(./main.tex\n)\nOutput written on main.pdf ({pages} pages, 12345 bytes).\n"
    )
}

fn report(p: &Project, profile: ProfileName) -> PreflightReport {
    run(p, Some(profile)).unwrap()
}

fn messages(r: &PreflightReport, check: CheckId, status: Status) -> Vec<String> {
    r.items_for(check)
        .filter(|i| i.status == status)
        .map(|i| i.message.clone())
        .collect()
}

#[test]
fn a_clean_project_passes_every_generic_check() {
    let (tmp, p) = project(&[]);
    log(tmp.path(), &pages_log(3));
    let r = report(&p, ProfileName::Generic);
    assert_eq!(r.summary.fail + r.summary.warn, 0, "{:#?}", r.items);
    assert!(r.passed(true));
    assert_eq!(r.pages, Some(3));
    assert!(r.words > 0);
    for check in [
        CheckId::Build,
        CheckId::UnresolvedRefs,
        CheckId::UnresolvedCites,
        CheckId::MissingInputs,
        CheckId::Overfull,
        CheckId::UnusedFigures,
        CheckId::UnusedBib,
        CheckId::Todos,
    ] {
        assert_eq!(r.status_of(check), Some(Status::Pass), "{check:?}");
    }
    // The generic profile has no bounds and no hygiene check.
    for check in [CheckId::Pages, CheckId::Words, CheckId::ForbiddenFiles] {
        assert_eq!(r.status_of(check), None, "{check:?}");
    }
}

#[test]
fn unresolved_refs_pagerefs_and_cites_fail_with_their_first_use() {
    let main = "\\documentclass{article}
\\begin{document}
See \\ref{sec:gone}, \\pageref{fig:gone} and \\eqref{eq:gone}.
Again \\ref{sec:gone}. Known \\ref{sec:here}\\label{sec:here}.
Cited \\cite{knuth,nobody} and \\citep{ghost}.
\\bibliography{refs}
\\end{document}
";
    let (_tmp, p) = project(&[("main.tex", main)]);
    let r = report(&p, ProfileName::Generic);
    let refs: Vec<_> = r.items_for(CheckId::UnresolvedRefs).collect();
    assert_eq!(refs.len(), 3, "each label once: {refs:#?}");
    assert!(refs.iter().all(|i| i.status == Status::Fail));
    assert_eq!(
        (refs[0].file.as_deref(), refs[0].line),
        (Some("main.tex"), Some(3))
    );
    assert!(refs[0].message.contains("sec:gone"));
    assert!(refs[1].message.contains("fig:gone"), "\\pageref is checked");
    assert!(refs[2].message.contains("eq:gone"), "\\eqref is checked");

    let cites: Vec<_> = r.items_for(CheckId::UnresolvedCites).collect();
    assert_eq!(cites.len(), 2, "{cites:#?}");
    assert_eq!(cites[0].line, Some(5));
    assert!(cites[0].message.contains("nobody") && cites[1].message.contains("ghost"));
    assert!(r.has_failures() && !r.passed(false));
}

#[test]
fn a_hand_written_bibliography_and_a_commented_ref_are_not_unresolved() {
    let main = "\\documentclass{article}
\\begin{document}
% \\ref{commented} \\cite{commented}
Item \\cite{own}.
\\begin{thebibliography}{9}
\\bibitem{own} Someone.
\\end{thebibliography}
\\end{document}
";
    let (_tmp, p) = project(&[("main.tex", main), ("refs.bib", "")]);
    let r = report(&p, ProfileName::Generic);
    assert_eq!(r.status_of(CheckId::UnresolvedRefs), Some(Status::Pass));
    assert_eq!(r.status_of(CheckId::UnresolvedCites), Some(Status::Pass));
}

#[test]
fn a_label_a_macro_makes_is_trusted_when_a_current_build_log_has_no_complaint() {
    let main = "\\documentclass{article}
\\newcommand{\\mylabel}[1]{\\label{#1}}
\\begin{document}
\\mylabel{made}See \\ref{made}.
\\end{document}
";
    let (tmp, p) = project(&[("main.tex", main)]);
    // Without a log, the scan alone decides.
    let r = report(&p, ProfileName::Generic);
    assert_eq!(r.status_of(CheckId::UnresolvedRefs), Some(Status::Fail));
    // A current log that does not call the label undefined clears it.
    log(tmp.path(), &pages_log(1));
    let r = report(&p, ProfileName::Generic);
    assert_eq!(r.status_of(CheckId::UnresolvedRefs), Some(Status::Pass));
    // And one that does keeps it failing.
    log(
        tmp.path(),
        "(./main.tex\nLaTeX Warning: Reference `made' on page 1 undefined on input line 4.\n)\n",
    );
    let r = report(&p, ProfileName::Generic);
    assert_eq!(r.status_of(CheckId::UnresolvedRefs), Some(Status::Fail));
}

#[test]
fn missing_inputs_are_reported_where_they_are_named() {
    let main = "\\documentclass{article}
\\usepackage{graphicx}
\\graphicspath{{img/}}
\\begin{document}
\\input{sections/intro}
\\input{sections/gone}
\\include{chap}
\\includegraphics{logo}
\\includegraphics{missing-fig}
\\includegraphics[width=3cm]{figures/a}
\\input{\\jobname-generated}
% \\input{commented-out}
\\bibliography{refs,absent}
\\end{document}
";
    let (_tmp, p) = project(&[
        ("main.tex", main),
        ("sections/intro.tex", "Intro.\n"),
        ("chap.tex", "Chapter.\n"),
        ("img/logo.pdf", "pdf"),
    ]);
    let r = report(&p, ProfileName::Generic);
    let missing: Vec<_> = r
        .items_for(CheckId::MissingInputs)
        .map(|i| (i.line, i.message.clone()))
        .collect();
    assert_eq!(missing.len(), 3, "{missing:#?}");
    assert_eq!(missing[0].0, Some(6));
    assert!(missing[0].1.contains("sections/gone"));
    assert_eq!(missing[1].0, Some(9));
    assert!(missing[1].1.contains("missing-fig") && missing[1].1.contains("image"));
    assert_eq!(missing[2].0, Some(13));
    assert!(missing[2].1.contains("absent") && missing[2].1.contains("bibliography"));
    assert!(
        r.items_for(CheckId::MissingInputs)
            .all(|i| i.status == Status::Fail)
    );
}

#[test]
fn overfull_hboxes_come_from_the_log_with_file_and_line() {
    let (tmp, p) = project(&[]);
    log(
        tmp.path(),
        "This is pdfTeX\n(./main.tex\nOverfull \\hbox (12.5pt too wide) in paragraph at lines 4--5\n[]\\OT1/cmr/m/n/10 Hello\n []\n\nOverfull \\hbox (0.4pt too wide) in paragraph at lines 6--7\n []\n\nUnderfull \\hbox (badness 10000) in paragraph at lines 8--9\n []\n\n)\nOutput written on main.pdf (1 pages, 100 bytes).\n",
    );
    let r = report(&p, ProfileName::Generic);
    let hits: Vec<_> = r.items_for(CheckId::Overfull).collect();
    assert_eq!(
        hits.len(),
        1,
        "0.4pt is within the 1pt tolerance, underfull is not asked for: {hits:#?}"
    );
    assert_eq!(hits[0].status, Status::Warn);
    assert_eq!(
        (hits[0].file.as_deref(), hits[0].line),
        (Some("main.tex"), Some(4))
    );
    assert!(hits[0].message.contains("12.5pt"));

    // IEEE tolerates nothing.
    let r = report(&p, ProfileName::Ieee);
    assert_eq!(r.items_for(CheckId::Overfull).count(), 2);
}

#[test]
fn the_overfull_tolerance_is_an_override() {
    let (tmp, p) = project(&[("lemmata.toml", "[preflight]\noverfull_tolerance_pt = 20\n")]);
    log(
        tmp.path(),
        "(./main.tex\nOverfull \\hbox (12.5pt too wide) in paragraph at lines 4--5\n []\n\n)\n",
    );
    let r = report(&p, ProfileName::Generic);
    assert_eq!(r.status_of(CheckId::Overfull), Some(Status::Pass));
}

#[test]
fn no_build_log_and_a_stale_one_are_both_warnings() {
    let (tmp, p) = project(&[]);
    let r = report(&p, ProfileName::Generic);
    assert_eq!(r.status_of(CheckId::Build), Some(Status::Warn));
    assert!(
        r.items_for(CheckId::Build)
            .next()
            .unwrap()
            .message
            .contains("not been built")
    );
    assert_eq!(r.items_for(CheckId::Overfull).count(), 0, "nothing to read");

    log(tmp.path(), &pages_log(1));
    assert_eq!(
        report(&p, ProfileName::Generic).status_of(CheckId::Build),
        Some(Status::Pass)
    );

    // Touch a source so it is newer than the log.
    let main = fs::File::options()
        .write(true)
        .open(tmp.path().join("main.tex"))
        .unwrap();
    main.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
        .unwrap();
    let r = report(&p, ProfileName::Generic);
    assert_eq!(r.status_of(CheckId::Build), Some(Status::Warn));
    assert!(
        r.items_for(CheckId::Build)
            .next()
            .unwrap()
            .message
            .contains("changed after")
    );
}

#[test]
fn unused_figures_are_found_by_what_includegraphics_resolves() {
    let main = "\\documentclass{article}
\\usepackage{graphicx}
\\graphicspath{{plots/}}
\\begin{document}
\\includegraphics{figures/a.png}
\\includegraphics{curve}
\\includegraphics[width=1cm]{figures/noext}
% \\includegraphics{figures/commented.png}
\\end{document}
";
    let (_tmp, p) = project(&[
        ("main.tex", main),
        ("plots/curve.pdf", "pdf"),
        ("figures/noext.jpg", "jpg"),
        ("figures/unused.png", "png"),
        ("figures/commented.png", "png"),
        ("figures/also-unused.pdf", "pdf"),
        ("related/paper.pdf", "a cited paper, not a figure"),
        ("notes.txt", "x"),
    ]);
    let r = report(&p, ProfileName::Generic);
    let unused: Vec<_> = r
        .items_for(CheckId::UnusedFigures)
        .map(|i| (i.status, i.file.clone().unwrap()))
        .collect();
    assert_eq!(
        unused,
        vec![
            (Status::Warn, "figures/also-unused.pdf".to_string()),
            (Status::Warn, "figures/commented.png".to_string()),
            (Status::Warn, "figures/unused.png".to_string()),
        ]
    );
}

#[test]
fn unused_figures_can_be_allowed_or_made_blocking() {
    let (_tmp, p) = project(&[
        ("figures/unused.png", "png"),
        ("lemmata.toml", "[preflight]\nallow_unused_figures = true\n"),
    ]);
    assert_eq!(
        report(&p, ProfileName::Generic).status_of(CheckId::UnusedFigures),
        None
    );

    let (_tmp, p) = project(&[
        ("figures/unused.png", "png"),
        (
            "lemmata.toml",
            "[preflight]\nallow_unused_figures = false\n",
        ),
    ]);
    assert_eq!(
        report(&p, ProfileName::Generic).status_of(CheckId::UnusedFigures),
        Some(Status::Fail)
    );
}

#[test]
fn unused_bib_entries_are_listed_with_their_line() {
    let bib = format!(
        "{BIB}\n@article{{unread,\n  title = {{Nobody}},\n}}\n\n@misc{{alsounread, title={{X}}}}\n"
    );
    let (_tmp, p) = project(&[("refs.bib", &bib)]);
    let r = report(&p, ProfileName::Generic);
    let found: Vec<_> = r
        .items_for(CheckId::UnusedBib)
        .map(|i| {
            (
                i.status,
                i.file.clone().unwrap(),
                i.line.unwrap(),
                i.message.clone(),
            )
        })
        .collect();
    assert_eq!(found.len(), 2, "{found:#?}");
    assert_eq!(
        (found[0].0, found[0].1.as_str(), found[0].2),
        (Status::Warn, "refs.bib", 7)
    );
    assert!(found[0].3.contains("unread"));
    assert!(found[1].3.contains("alsounread"));
}

#[test]
fn nocite_star_cites_everything_and_allow_unused_bib_hides_the_check() {
    let bib = format!("{BIB}@misc{{extra, title={{X}}}}\n");
    let nocite = MAIN.replace("\\bibliography{refs}", "\\nocite{*}\n\\bibliography{refs}");
    let (_tmp, p) = project(&[("refs.bib", &bib), ("main.tex", &nocite)]);
    assert_eq!(
        report(&p, ProfileName::Generic).status_of(CheckId::UnusedBib),
        Some(Status::Pass)
    );

    let (_tmp, p) = project(&[
        ("refs.bib", &bib),
        ("lemmata.toml", "[preflight]\nallow_unused_bib = true\n"),
    ]);
    assert_eq!(
        report(&p, ProfileName::Generic).status_of(CheckId::UnusedBib),
        None
    );
}

#[test]
fn todo_markers_are_found_in_comments_macros_and_text_but_not_in_verbatim_or_line_breaks() {
    let main = "\\documentclass{article}
\\begin{document}
% TODO: write the intro
%fixme lower case
% remember the TODO later
\\todo[inline]{cite more}
Plain TODO in the text and FIXME too.
Line break\\\\todo is not a note.
% a todolist package remark
\\begin{verbatim}
TODO inside code
\\end{verbatim}
\\end{document}
";
    let (_tmp, p) = project(&[("main.tex", main)]);
    let r = report(&p, ProfileName::Generic);
    let lines: Vec<_> = r
        .items_for(CheckId::Todos)
        .map(|i| i.line.unwrap())
        .collect();
    assert_eq!(lines, vec![3, 4, 5, 6, 7]);
    assert!(
        r.items_for(CheckId::Todos)
            .all(|i| i.status == Status::Warn)
    );
    assert!(
        r.items_for(CheckId::Todos)
            .all(|i| i.file.as_deref() == Some("main.tex"))
    );
}

#[test]
fn todos_block_in_strict_profiles_unless_the_project_allows_them() {
    let main = MAIN.replace("Hello", "% TODO\nHello");
    let (_tmp, p) = project(&[("main.tex", &main)]);
    for (profile, status) in [
        (ProfileName::Generic, Status::Warn),
        (ProfileName::Arxiv, Status::Warn),
        (ProfileName::Ieee, Status::Fail),
        (ProfileName::Acm, Status::Fail),
        (ProfileName::Thesis, Status::Fail),
    ] {
        assert_eq!(
            report(&p, profile).status_of(CheckId::Todos),
            Some(status),
            "{profile}"
        );
    }

    let (_tmp, p) = project(&[
        ("main.tex", &main),
        ("lemmata.toml", "[preflight]\nallow_todos = true\n"),
    ]);
    let r = report(&p, ProfileName::Thesis);
    assert_eq!(
        r.status_of(CheckId::Todos),
        Some(Status::Warn),
        "still shown, no longer blocking"
    );
    assert!(r.passed(false));

    let (_tmp, p) = project(&[
        ("main.tex", &main),
        ("lemmata.toml", "[preflight]\nallow_todos = false\n"),
    ]);
    assert_eq!(
        report(&p, ProfileName::Generic).status_of(CheckId::Todos),
        Some(Status::Fail)
    );
}

#[test]
fn many_findings_are_capped_with_a_count_of_the_rest() {
    let todos: String = (0..30).map(|i| format!("% TODO {i}\n")).collect();
    let main = MAIN.replace(
        "\\begin{document}",
        &format!("\\begin{{document}}\n{todos}"),
    );
    let (_tmp, p) = project(&[("main.tex", &main)]);
    let r = report(&p, ProfileName::Generic);
    let items: Vec<_> = r.items_for(CheckId::Todos).collect();
    assert_eq!(items.len(), 26, "25 located items and one summary");
    let last = items.last().unwrap();
    assert!(
        last.message.contains("5 more") && last.file.is_none(),
        "{last:?}"
    );
}

#[test]
fn the_page_limit_comes_from_the_log_and_the_profile() {
    let (tmp, p) = project(&[]);
    log(tmp.path(), &pages_log(9));
    let r = report(&p, ProfileName::Ieee);
    assert_eq!(r.pages, Some(9));
    assert_eq!(messages(&r, CheckId::Pages, Status::Fail).len(), 1);
    assert!(
        r.items_for(CheckId::Pages)
            .next()
            .unwrap()
            .message
            .contains("9 pages is over the limit of 8")
    );

    log(tmp.path(), &pages_log(8));
    assert_eq!(
        report(&p, ProfileName::Ieee).status_of(CheckId::Pages),
        Some(Status::Pass)
    );

    log(tmp.path(), &pages_log(10));
    assert_eq!(
        report(&p, ProfileName::Acm).status_of(CheckId::Pages),
        Some(Status::Pass)
    );
    log(tmp.path(), &pages_log(11));
    assert_eq!(
        report(&p, ProfileName::Acm).status_of(CheckId::Pages),
        Some(Status::Fail)
    );
    // Thesis, arXiv and generic have no page limit.
    for profile in [
        ProfileName::Thesis,
        ProfileName::Arxiv,
        ProfileName::Generic,
    ] {
        assert_eq!(
            report(&p, profile).status_of(CheckId::Pages),
            None,
            "{profile}"
        );
    }
}

#[test]
fn page_bounds_can_be_overridden_and_include_a_minimum() {
    let (tmp, p) = project(&[(
        "lemmata.toml",
        "[preflight]\nprofile = \"ieee\"\nmax_pages = 12\nmin_pages = 4\n",
    )]);
    log(tmp.path(), &pages_log(12));
    let r = run(&p, None).unwrap();
    assert_eq!(r.profile, ProfileName::Ieee);
    assert_eq!(r.status_of(CheckId::Pages), Some(Status::Pass));
    log(tmp.path(), &pages_log(13));
    assert_eq!(
        run(&p, None).unwrap().status_of(CheckId::Pages),
        Some(Status::Fail)
    );
    log(tmp.path(), &pages_log(3));
    let r = run(&p, None).unwrap();
    assert_eq!(r.status_of(CheckId::Pages), Some(Status::Fail));
    assert!(
        r.items_for(CheckId::Pages)
            .next()
            .unwrap()
            .message
            .contains("minimum of 4")
    );
}

#[test]
fn an_unknown_page_count_cannot_verify_a_limit() {
    let (tmp, p) = project(&[]);
    let r = report(&p, ProfileName::Ieee);
    assert_eq!(r.pages, None);
    assert_eq!(r.status_of(CheckId::Pages), Some(Status::Warn));
    assert!(r.passed(false), "unknown is a warning, not a failure");
    assert!(!r.passed(true));

    // The PDF is counted when the log has no `Output written` line.
    log(tmp.path(), "(./main.tex)\n");
    let pdf = "%PDF-1.4\n1 0 obj<</Type/Pages/Count 2>>endobj\n2 0 obj<</Type/Page>>endobj\n3 0 obj<</Type /Page>>endobj\n%%EOF\n";
    write(tmp.path(), ".lemmata/build/main.pdf", pdf);
    let r = report(&p, ProfileName::Ieee);
    assert_eq!(r.pages, Some(2));
    assert_eq!(r.status_of(CheckId::Pages), Some(Status::Pass));
}

#[test]
fn the_word_bounds_are_an_override_of_a_profile_without_any() {
    let (_tmp, p) = project(&[("lemmata.toml", "[preflight]\nmax_words = 3\n")]);
    let r = report(&p, ProfileName::Thesis);
    assert_eq!(r.status_of(CheckId::Words), Some(Status::Fail));
    assert!(
        r.items_for(CheckId::Words)
            .next()
            .unwrap()
            .message
            .contains("over the limit of 3")
    );

    let (_tmp, p) = project(&[(
        "lemmata.toml",
        "[preflight]\nmax_words = 3000\nmin_words = 2\n",
    )]);
    assert_eq!(
        report(&p, ProfileName::Thesis).status_of(CheckId::Words),
        Some(Status::Pass)
    );
    let (_tmp, p) = project(&[("lemmata.toml", "[preflight]\nmin_words = 5000\n")]);
    let r = report(&p, ProfileName::Thesis);
    assert_eq!(r.status_of(CheckId::Words), Some(Status::Fail));
    assert!(
        r.items_for(CheckId::Words)
            .next()
            .unwrap()
            .message
            .contains("minimum of 5000")
    );
}

#[test]
fn the_arxiv_profile_rejects_junk_in_the_upload() {
    let (_tmp, p) = project(&[
        (".DS_Store", "x"),
        ("main.aux", "x"),
        ("main.pdf", "%PDF"),
        ("main.bbl", "needed"),
        ("my figure.png", "png"),
        ("notes.tex~", "x"),
        ("data/archive.zip", "x"),
        ("__MACOSX/x", "x"),
        (".git/config", "x"),
        (".gitignore", "x"),
        (".lemmata/build/main.log", "x"),
        ("good_name-1.png", "png"),
    ]);
    let r = report(&p, ProfileName::Arxiv);
    let flagged: Vec<String> = r
        .items_for(CheckId::ForbiddenFiles)
        .map(|i| i.file.clone().unwrap())
        .collect();
    assert_eq!(
        flagged,
        vec![
            ".DS_Store",
            "__MACOSX",
            "data/archive.zip",
            "main.aux",
            "main.pdf",
            "my figure.png",
            "notes.tex~",
        ]
    );
    assert!(
        r.items_for(CheckId::ForbiddenFiles)
            .all(|i| i.status == Status::Fail)
    );
    assert!(
        r.items_for(CheckId::ForbiddenFiles)
            .all(|i| i.line.is_none())
    );

    // Other profiles do not look.
    assert_eq!(
        report(&p, ProfileName::Generic).status_of(CheckId::ForbiddenFiles),
        None
    );
    assert_eq!(
        report(&p, ProfileName::Ieee).status_of(CheckId::ForbiddenFiles),
        None
    );
}

#[test]
fn a_tidy_arxiv_folder_passes_the_hygiene_check() {
    let (_tmp, p) = project(&[("main.bbl", "x")]);
    let r = report(&p, ProfileName::Arxiv);
    assert_eq!(r.status_of(CheckId::ForbiddenFiles), Some(Status::Pass));
}

#[test]
fn the_profile_comes_from_the_flag_then_the_config_then_generic() {
    let (_tmp, p) = project(&[]);
    assert_eq!(run(&p, None).unwrap().profile, ProfileName::Generic);
    let (_tmp, p) = project(&[("lemmata.toml", "[preflight]\nprofile = \"acm\"\n")]);
    assert_eq!(run(&p, None).unwrap().profile, ProfileName::Acm);
    assert_eq!(
        run(&p, Some(ProfileName::Thesis)).unwrap().profile,
        ProfileName::Thesis
    );
}

#[test]
fn an_unknown_profile_in_lemmata_toml_is_an_error_not_a_silent_default() {
    let (_tmp, p) = project(&[("lemmata.toml", "[preflight]\nprofile = \"nature\"\n")]);
    assert_eq!(
        run(&p, None).unwrap_err(),
        Error::UnknownProfile("nature".into())
    );
    assert!(run(&p, Some(ProfileName::Arxiv)).is_ok());
}

#[test]
fn the_report_serializes_to_the_documented_json() {
    let (tmp, p) = project(&[("main.tex", &MAIN.replace("Hello", "% TODO\nHello"))]);
    log(tmp.path(), &pages_log(9));
    let r = report(&p, ProfileName::Ieee);
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(json["profile"], "ieee");
    assert_eq!(json["pages"], 9);
    assert_eq!(json["summary"]["fail"], 2);
    let todo = json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["check"] == "todos")
        .unwrap();
    assert_eq!(todo["status"], "fail");
    assert_eq!(todo["file"], "main.tex");
    assert_eq!(todo["line"], 4);
    let build = json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["check"] == "build")
        .unwrap();
    assert!(
        build.get("file").is_none() && build.get("line").is_none(),
        "{build}"
    );
    assert!(
        todo["message"]
            .as_str()
            .unwrap()
            .starts_with("Unfinished marker")
    );
}

#[test]
fn a_symlink_out_of_an_untrusted_project_is_not_read() {
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "secret.tex", "% TODO outside\n");
        let (tmp, p) = project(&[]);
        std::os::unix::fs::symlink(
            outside.path().join("secret.tex"),
            tmp.path().join("linked.tex"),
        )
        .unwrap();
        assert!(!p.trusted);
        let r = report(&p, ProfileName::Generic);
        assert_eq!(
            r.status_of(CheckId::Todos),
            Some(Status::Pass),
            "{:#?}",
            r.items
        );
        // Trusting the project is what lets the link be followed.
        let mut trusted = p.clone();
        trusted.trusted = true;
        let r = report(&trusted, ProfileName::Generic);
        assert_eq!(
            r.status_of(CheckId::Todos),
            Some(Status::Warn),
            "{:#?}",
            r.items
        );
    }
}
