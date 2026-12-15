//! Bibliography and index/glossary steps: which tool runs, when, and what its log reports.

use super::*;

#[cfg(unix)]
#[tokio::test]
async fn index_files_keep_latexmk_in_charge() {
    let f = Fake::new();
    f.build().await;
    assert_eq!(f.calls(), "latexmk");
    // BD-2: standard single `main.idx` is handled by `direct_build`, whereas multiple `.idx`
    // files, `.xdy`, or custom `\@newglossary` outputs keep `latexmk` in charge.
    std::fs::write(f.outdir().join("main.idx"), "").unwrap();
    std::fs::write(f.outdir().join("names.idx"), "").unwrap();
    f.build().await;
    assert_eq!(f.calls(), "latexmk");
    std::fs::remove_file(f.outdir().join("names.idx")).unwrap();
    std::fs::write(f.outdir().join("custom.xdy"), "").unwrap();
    f.build().await;
    assert_eq!(f.calls(), "latexmk");
    std::fs::remove_file(f.outdir().join("custom.xdy")).unwrap();
    std::fs::remove_file(f.outdir().join("main.idx")).unwrap();
    f.build().await;
    assert_eq!(f.calls(), "pdflatex");
}

#[test]
fn a_bib_saved_during_a_build_runs_bibtex_again() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    std::fs::write(d.path().join("r.bib"), "@misc{k, title={K}}").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    // What bibtex or biber read, whichever the project uses.
    std::fs::write(out_file(&p, "aux"), "\\citation{k}\n\\bibdata{r}\n").unwrap();
    std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
    let fp = || std::fs::read_to_string(out_file(&p, "lemmata-bib")).ok();
    mark_ok(
        &p,
        SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
        &files_hash(&p),
    );
    assert!(fp().is_some());
    let started = SystemTime::now();
    std::fs::write(d.path().join("r.bib"), "@misc{k, title={Changed}}").unwrap();
    mark_ok(&p, started, &files_hash(&p));
    assert_eq!(fp(), None, "the next build must not skip bibtex");
}

#[test]
fn rewriting_a_bib_with_the_same_entries_does_not_rerun_the_tool() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.config.bib = lemmata_project::Bib::Bibtex;
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(out_file(&p, "aux"), "\\citation{k}\n\\bibdata{r}\n").unwrap();
    let bib = d.path().join("r.bib");
    std::fs::write(&bib, "@misc{k, title={Same}}").unwrap();
    let before = bib_fingerprint(&p, false);
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&bib, "@misc{k, title={Same}}").unwrap();
    assert_eq!(bib_fingerprint(&p, false), before, "same bytes, new time");
    std::fs::write(&bib, "@misc{k, title={Diff}}").unwrap();
    assert_ne!(bib_fingerprint(&p, false), before, "same size, other bytes");
}

/// A \cite in an \include'd chapter lands in the chapter's .aux, which main.aux only names.
#[cfg(unix)]
#[tokio::test]
async fn a_cite_in_an_included_chapter_runs_bibtex_from_the_build_folder() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.config.bib = lemmata_project::Bib::Bibtex;
    std::fs::create_dir_all(p.outdir_abs().join("chapters")).unwrap();
    std::fs::write(
        out_file(&p, "aux"),
        "\\@input{chapters/a.aux}\n\\bibdata{r}\n\\bibstyle{plain}\n",
    )
    .unwrap();
    let chapter = p.outdir_abs().join("chapters/a.aux");
    std::fs::write(&chapter, "\\citation{k1}\n").unwrap();
    let fp1 = bib_fingerprint(&p, false);
    std::fs::write(&chapter, "\\citation{k1,k2}\n").unwrap();
    assert_ne!(bib_fingerprint(&p, false), fp1);

    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let bibtex = tools.join("bibtex");
    crate::test_support::write_exe(&(bibtex), "#!/bin/sh\npwd > cwd\necho \"$@\" > args\n")
        .unwrap();
    let opts = BuildOptions {
        latexmk: &tools,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_keep, mut rx) = oneshot::channel();
    run_bibliography(&p, &opts, Duration::from_secs(5), &mut rx)
        .await
        .unwrap();
    let out = p.outdir_abs();
    assert_eq!(
        std::fs::read_to_string(out.join("args")).unwrap().trim(),
        "main"
    );
    assert!(out.join("cwd").is_file(), "bibtex ran in the build folder");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_bibliography_run_is_not_cached() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
    std::fs::write(out_file(&p, "bbl"), "old").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let biber = tools.join("biber");
    crate::test_support::write_exe(&(biber), "#!/bin/sh\necho x >> calls\nexit 1\n").unwrap();
    let opts = BuildOptions {
        latexmk: &tools,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_keep, mut rx) = oneshot::channel();
    for _ in 0..2 {
        let _ = run_bibliography(&p, &opts, Duration::from_secs(1), &mut rx)
            .await
            .unwrap();
    }
    assert!(
        !out_file(&p, "lemmata-bib").exists(),
        "failure was stamped as success"
    );
    assert_eq!(
        std::fs::read_to_string(d.path().join("calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

/// A bibliography tool that cannot start is named in the error and does not stop the build.
#[cfg(unix)]
#[tokio::test]
async fn a_bibliography_tool_that_cannot_start_is_skipped() {
    use std::os::unix::fs::PermissionsExt;
    let (_keep, mut rx) = oneshot::channel();
    let err = run_step(
        Command::new("/nonexistent/biber"),
        Duration::from_secs(1),
        &mut rx,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("biber") && !err.contains("latexmk"), "{err}");

    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let biber = tools.join("biber");
    std::fs::write(&biber, "").unwrap(); // not executable
    std::fs::set_permissions(&biber, std::fs::Permissions::from_mode(0o644)).unwrap();
    let opts = BuildOptions {
        latexmk: &tools,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let r = run_bibliography(&p, &opts, Duration::from_secs(1), &mut rx).await;
    assert!(matches!(r, Ok(Bib::Skipped)));
}

/// latexmk writes the .blg flat even for src/main.tex; its errors must reach the user.
#[cfg(unix)]
#[tokio::test]
async fn the_blg_of_a_main_file_in_a_subfolder_is_read() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("src")).unwrap();
    std::fs::write(d.path().join("src/main.tex"), "\\documentclass{article}").unwrap();
    std::fs::write(d.path().join("lemmata.toml"), "main = \"src/main.tex\"\n").unwrap();
    let fake = d.path().join("fake-latexmk");
    crate::test_support::write_exe(&(fake),
            "#!/bin/sh\nout=.lemmata/build\necho x > $out/main.log\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > $out/main.pdf\necho \"ERROR - BibTeX subsystem: Cannot find 'refs.bib'\" > $out/main.blg\n",
        )
        .unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true; // these exercise the latexmk path
    assert_eq!(p.config.outdir, ".lemmata/build");
    let (_tx, rx) = oneshot::channel();
    let opts = BuildOptions {
        latexmk: &fake,
        bin_dir: None,
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let out = build(&p, &opts, rx).await.unwrap();
    assert!(out.pdf.is_some());
    assert!(
        out.diagnostics
            .iter()
            .any(|x| x.message.contains("refs.bib")),
        "{:?}",
        out.diagnostics
    );
}

#[test]
fn a_bib_error_is_kept_next_to_any_other_warning() {
    let d = tempfile::tempdir().unwrap();
    let p = blg_project(d.path());
    std::fs::write(
        out_file(&p, "blg"),
        "ERROR - BibTeX subsystem: Cannot find 'refs.bib'",
    )
    .unwrap();
    let mut diags = vec![Diagnostic {
        kind: lemmata_log::Kind::Other,
        message: "There were undefined references.".into(),
        ..undefined_cite()
    }];
    merge_blg(&p, &mut diags, SystemTime::now() - Duration::from_secs(60));
    assert!(
        diags.iter().any(|x| x.message.contains("refs.bib")),
        "{diags:?}"
    );
}

#[test]
fn the_blg_of_a_skipped_biber_run_is_still_read() {
    let d = tempfile::tempdir().unwrap();
    let mut p = blg_project(d.path());
    p.config.bib = lemmata_project::Bib::Biber;
    std::fs::write(out_file(&p, "bcf"), "cites").unwrap();
    std::fs::write(
        out_file(&p, "blg"),
        "WARN - I didn't find a database entry for 'k'",
    )
    .unwrap();
    let old = SystemTime::now() - Duration::from_secs(600);
    let run = |p: &Project| {
        let mut diags = vec![undefined_cite()];
        merge_blg(p, &mut diags, SystemTime::now());
        diags
    };
    std::fs::File::options()
        .write(true)
        .open(out_file(&p, "blg"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    // No stamp: biber did not run on this input.
    let diags = run(&p);
    assert!(diags[0].hint.as_deref().unwrap().contains("did not run"));
    std::fs::write(
        out_file(&p, "lemmata-bib"),
        bib_fingerprint(&p, true).unwrap(),
    )
    .unwrap();
    let diags = run(&p);
    assert!(
        !diags[0]
            .hint
            .clone()
            .unwrap_or_default()
            .contains("did not run")
    );
}

#[test]
fn bd_1_bib_auto_resolves_fls_bcf_aux_bibdata_and_cleans_stale_bcf() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    assert_eq!(p.config.bib, lemmata_project::Bib::Auto);
    std::fs::create_dir_all(p.outdir_abs()).unwrap();

    // latexmk receives `-bibtex` for Auto and Bibtex, and omits it for Biber.
    let has_bibtex_flag = |p: &Project| {
        latexmk_args(p, false)
            .iter()
            .any(|a| a.to_string_lossy() == "-bibtex")
    };
    assert!(has_bibtex_flag(&p));
    p.config.bib = lemmata_project::Bib::Bibtex;
    assert!(has_bibtex_flag(&p));
    p.config.bib = lemmata_project::Bib::Biber;
    assert!(!has_bibtex_flag(&p));
    p.config.bib = lemmata_project::Bib::Auto;

    // Nothing written yet -> None.
    assert_eq!(resolve_bib_backend(&p), ResolvedBib::None);

    // .fls records OUTPUT main.bcf and main.bcf exists -> Biber.
    std::fs::write(
        out_file(&p, "fls"),
        "PWD /tmp\nOUTPUT .lemmata/build/main.aux\nOUTPUT .lemmata/build/main.bcf\n",
    )
    .unwrap();
    std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
    assert_eq!(resolve_bib_backend(&p), ResolvedBib::Biber);

    // Switching from biblatex to BibTeX: pass 0 .fls no longer outputs main.bcf,
    // main.aux has \bibdata{refs}, and stale main.bcf is left over -> resolves BibTeX
    // and deletes the stale main.bcf!
    std::fs::write(
        out_file(&p, "fls"),
        "PWD /tmp\nOUTPUT .lemmata/build/main.aux\n",
    )
    .unwrap();
    std::fs::write(out_file(&p, "aux"), "\\relax\n\\bibdata{refs}\n").unwrap();
    assert_eq!(resolve_bib_backend(&p), ResolvedBib::Bibtex);
    assert!(!out_file(&p, "bcf").exists(), "stale .bcf must be deleted");

    // \bibdata inside an \@input chapter .aux is also detected.
    std::fs::create_dir_all(p.outdir_abs().join("chapters")).unwrap();
    std::fs::write(out_file(&p, "aux"), "\\relax\n\\@input{chapters/ch1.aux}\n").unwrap();
    std::fs::write(
        p.outdir_abs().join("chapters/ch1.aux"),
        "\\citation{k}\n\\bibdata{refs}\n",
    )
    .unwrap();
    assert_eq!(resolve_bib_backend(&p), ResolvedBib::Bibtex);

    // Explicit config overrides auto detection.
    p.config.bib = lemmata_project::Bib::Biber;
    assert_eq!(resolve_bib_backend(&p), ResolvedBib::Biber);
}

#[test]
fn bd_1_magic_bib_respected_when_unset_and_overridden_by_lemmata_toml() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("main.tex"),
        "% !BIB TS-program = bibtex\n\\documentclass{article}\n",
    )
    .unwrap();
    let p = Project::open(d.path()).unwrap();
    assert_eq!(p.config.bib, lemmata_project::Bib::Auto);
    assert_eq!(resolve_bib_backend(&p), ResolvedBib::Bibtex);

    std::fs::write(
        d.path().join("main.tex"),
        "% !BIB program = biber\n\\documentclass{article}\n",
    )
    .unwrap();
    assert_eq!(resolve_bib_backend(&p), ResolvedBib::Biber);

    // Explicitly writing `bib = "auto"` in lemmata.toml suppresses the magic comment.
    std::fs::write(d.path().join("lemmata.toml"), "bib = \"auto\"\n").unwrap();
    let p_auto = Project::open(d.path()).unwrap();
    assert_eq!(p_auto.config.bib, lemmata_project::Bib::Auto);
    assert_eq!(resolve_bib_backend(&p_auto), ResolvedBib::None);
}

#[test]
fn bd_1_bib_fingerprint_prefix_invalidates_on_backend_switch() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(out_file(&p, "bcf"), "<bcf/>").unwrap();
    std::fs::write(
        out_file(&p, "aux"),
        "\\relax\n\\citation{k}\n\\bibdata{refs}\n",
    )
    .unwrap();
    let fp_biber = bib_fingerprint(&p, true).unwrap();
    let fp_bibtex = bib_fingerprint(&p, false).unwrap();
    assert!(fp_biber.starts_with("biber:"), "{fp_biber}");
    assert!(fp_bibtex.starts_with("bibtex:"), "{fp_bibtex}");
    assert_ne!(fp_biber, fp_bibtex);
}

#[cfg(unix)]
#[tokio::test]
async fn bd_1_untrusted_natbib_project_builds_citations_with_bib_auto() {
    let (Ok(pdflatex), Ok(bibtex)) = (which::which("pdflatex"), which::which("bibtex")) else {
        tex_missing("pdflatex or bibtex");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("refs.bib"),
        "@article{k, author={Doe, Jane}, title={Title}, journal={J}, year={2024}}\n",
    )
    .unwrap();
    // Backdate refs.bib past MTIME_SLACK so mark_ok_with_tree records `lemmata-bib`
    // rather than treating refs.bib as edited mid-build.
    let old = SystemTime::now() - Duration::from_secs(10);
    std::fs::File::options()
        .write(true)
        .open(d.path().join("refs.bib"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nSee \\cite{k}.\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n",
        )
        .unwrap();
    let p = Project::open(d.path()).unwrap();
    assert!(!p.trusted);
    assert_eq!(p.config.bib, lemmata_project::Bib::Auto);
    let bin = pdflatex.parent().unwrap().to_path_buf();
    let bib_dir = bibtex.parent().unwrap().to_path_buf();
    let opts = BuildOptions {
        latexmk: Path::new("/nonexistent/latexmk"),
        bin_dir: Some(&bin),
        installer: None,
        miktex: false,
        perl_dir: Some(&bib_dir),
    };
    let (_tx, rx) = oneshot::channel();
    let out = build(&p, &opts, rx).await.unwrap();
    assert_eq!(out.status, Status::Success, "{:?}", out.diagnostics);
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. })),
        "untrusted Bib::Auto BibTeX citations must resolve: {:?}",
        out.diagnostics
    );
    assert!(
        std::fs::read_to_string(out_file(&p, "lemmata-bib"))
            .unwrap_or_default()
            .starts_with("bibtex:")
    );
}

#[test]
fn bd_2_needs_latexmk_for_indices_detects_custom_glossaries_xdy_and_multi_idx() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\makeglossaries\n\\newglossaryentry{a}{name=a,description=b}\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();

    // Standard single idx, nlo, glo, acn + standard \@newglossary entries -> direct_build OK.
    std::fs::write(out_file(&p, "idx"), "\\indexentry{a}{1}\n").unwrap();
    std::fs::write(out_file(&p, "nlo"), "\\nomenclatureentry{a}{1}\n").unwrap();
    std::fs::write(out_file(&p, "glo"), "\\glossaryentry{a}{1}\n").unwrap();
    std::fs::write(out_file(&p, "acn"), "\\glossaryentry{b}{1}\n").unwrap();
    std::fs::write(
        out_file(&p, "aux"),
        "\\@newglossary{main}{glg}{gls}{glo}\n\\@newglossary{acronym}{alg}{acr}{acn}\n",
    )
    .unwrap();
    assert!(!needs_latexmk_for_indices(&p));

    // Custom \@newglossary output extension (beyond glo/acn) -> latexmk.
    std::fs::write(
        out_file(&p, "aux"),
        "\\@newglossary{symbols}{slg}{sls}{slo}\n",
    )
    .unwrap();
    assert!(needs_latexmk_for_indices(&p));

    // .xdy in \@istfilename -> latexmk.
    std::fs::write(out_file(&p, "aux"), "\\@istfilename{main.xdy}\n").unwrap();
    assert!(needs_latexmk_for_indices(&p));
    std::fs::write(out_file(&p, "aux"), "\\relax\n").unwrap();
    assert!(!needs_latexmk_for_indices(&p));

    // Multiple .idx files -> latexmk.
    std::fs::write(p.outdir_abs().join("authors.idx"), "").unwrap();
    assert!(needs_latexmk_for_indices(&p));
    std::fs::remove_file(p.outdir_abs().join("authors.idx")).unwrap();
    assert!(!needs_latexmk_for_indices(&p));

    // Named multi-index in main.tex -> latexmk.
    std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\makeindex[name=authors,title=Authors]\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
    assert!(needs_latexmk_for_indices(&p));
}

#[cfg(unix)]
#[tokio::test]
async fn bd_2_trusted_vs_untrusted_makeindex_nomencl_and_makeglossaries_lite() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let log_file = d.path().join("helper-calls.txt");
    let make_tool = |name: &str, body: &str| {
        let p = tools.join(name);
        crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
        p
    };
    let pdf_fixture = d.path().join("fixture.pdf");
    std::fs::write(&pdf_fixture, valid_pdf_bytes("idx")).unwrap();
    make_tool(
        "pdflatex",
        &format!(
            "out=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\necho pdflatex >> '{}'\nprintf 'done\\n' > \"$out/main.log\"\ncp '{}' \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\nprintf '\\\\indexentry{{foo}}{{1}}\\n' > \"$out/main.idx\"\nprintf '\\\\nomenclatureentry{{bar}}{{1}}\\n' > \"$out/main.nlo\"\nprintf '\\\\glossaryentry{{baz}}{{1}}\\n' > \"$out/main.glo\"\n",
            log_file.display(),
            pdf_fixture.display(),
        ),
    );
    make_tool(
        "makeindex",
        &format!(
            "echo \"makeindex $*\" >> '{}'\ncase \"$1\" in\n  *.idx) echo ind > main.ind ;;\n  *.nlo) echo nls > main.nls ;;\nesac\n",
            log_file.display()
        ),
    );
    make_tool(
        "makeglossaries-lite",
        &format!(
            "echo \"makeglossaries-lite $*\" >> '{}'\necho gls > main.gls\n",
            log_file.display()
        ),
    );

    let opts = BuildOptions {
        latexmk: Path::new("/nonexistent/latexmk"),
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };

    // 1. Untrusted project MUST NOT run makeindex or makeglossaries-lite, and emits Info note.
    let mut untrusted = Project::open(d.path()).unwrap();
    untrusted.config.fast_preamble = false;
    assert!(!untrusted.trusted);
    let (_tx, rx) = oneshot::channel();
    let out_u = build(&untrusted, &opts, rx).await.unwrap();
    assert_eq!(out_u.status, Status::Success);
    let calls_u = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(!calls_u.contains("makeindex"), "{calls_u}");
    assert!(!calls_u.contains("makeglossaries-lite"), "{calls_u}");
    assert!(
        out_u
            .diagnostics
            .iter()
            .any(|d| d.severity == lemmata_log::Severity::Info
                && d.message.contains("index or glossary")),
        "{:?}",
        out_u.diagnostics
    );
    let _ = std::fs::remove_file(&log_file);

    // 2. Trusted project runs makeindex (.idx + .nlo) and makeglossaries-lite, writes stamps,
    // and reruns pdflatex once to include newly created .ind/.nls/.gls.
    let mut trusted = Project::open(d.path()).unwrap();
    trusted.trusted = true;
    trusted.config.fast_preamble = false;
    let (_tx, rx) = oneshot::channel();
    let out_t1 = build_with(&trusted, &opts, rx, false, true).await.unwrap();
    assert_eq!(out_t1.status, Status::Success);
    let calls_t1 = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(calls_t1.contains("makeindex main.idx"), "{calls_t1}");
    assert!(
        calls_t1.contains("makeindex main.nlo -s nomencl.ist"),
        "{calls_t1}"
    );
    assert!(calls_t1.contains("makeglossaries-lite main"), "{calls_t1}");
    assert_eq!(
        calls_t1.lines().filter(|l| *l == "pdflatex").count(),
        2,
        "{calls_t1}"
    );
    let _ = std::fs::remove_file(&log_file);

    // 3. Second trusted build with unchanged .idx/.nlo/.glo skips all helpers (fingerprinted!).
    let (_tx, rx) = oneshot::channel();
    let out_t2 = build_with(&trusted, &opts, rx, false, true).await.unwrap();
    assert_eq!(out_t2.status, Status::Success);
    let calls_t2 = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(!calls_t2.contains("makeindex"), "{calls_t2}");
    assert!(!calls_t2.contains("makeglossaries-lite"), "{calls_t2}");
    assert_eq!(
        calls_t2.lines().filter(|l| *l == "pdflatex").count(),
        1,
        "{calls_t2}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bd_1_real_biblatex_backend_bibtex_and_no_bib_cleans_stale_bcf() {
    // Real TeX Live: `\usepackage[backend=bibtex]{biblatex}` resolves to BibTeX under `Bib::Auto`.
    let (Ok(pdflatex), Ok(bibtex)) = (which::which("pdflatex"), which::which("bibtex")) else {
        tex_missing("pdflatex or bibtex");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("refs.bib"),
        "@article{k, author={Doe, Jane}, title={Title}, journal={J}, year={2024}}\n",
    )
    .unwrap();
    let old = SystemTime::now() - Duration::from_secs(60);
    let _ = std::fs::File::options()
        .write(true)
        .open(d.path().join("refs.bib"))
        .and_then(|f| f.set_modified(old));
    std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\usepackage[backend=bibtex]{biblatex}\n\\addbibresource{refs.bib}\n\\begin{document}\nSee \\cite{k}.\n\\printbibliography\n\\end{document}\n",
        )
        .unwrap();
    let p = Project::open(d.path()).unwrap();
    assert!(!p.trusted);
    assert_eq!(p.config.bib, lemmata_project::Bib::Auto);
    let opts = BuildOptions {
        latexmk: Path::new("/nonexistent/latexmk"),
        bin_dir: pdflatex.parent(),
        installer: None,
        miktex: false,
        perl_dir: bibtex.parent(),
    };
    let (_tx, rx) = oneshot::channel();
    let out = build(&p, &opts, rx).await.unwrap();
    assert_eq!(out.status, Status::Success, "{:?}", out.diagnostics);
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| matches!(d.kind, lemmata_log::Kind::UndefinedCitation { .. })),
        "biblatex backend=bibtex citations should resolve under Bib::Auto: {:?}",
        out.diagnostics
    );
    let bib_stamp = std::fs::read_to_string(out_file(&p, "lemmata-bib")).unwrap();
    assert!(bib_stamp.starts_with("bibtex:"), "{bib_stamp}");

    // Switching from biblatex to no bibliography at all still deletes stale `<stem>.bcf`.
    std::fs::write(out_file(&p, "bcf"), "<stale-bcf/>").unwrap();
    std::fs::write(out_file(&p, "aux"), "\\relax\n").unwrap();
    std::fs::write(
        out_file(&p, "fls"),
        "PWD /tmp\nOUTPUT .lemmata/build/main.aux\n",
    )
    .unwrap();
    assert_eq!(resolve_bib_backend(&p), ResolvedBib::None);
    assert!(!out_file(&p, "bcf").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn bd_2_untrusted_never_stamps_stale_ind_and_failing_makeindex_runs_once_per_build() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% line break before text: \\\\newglossary not a cmd\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
    let mut p = Project::open(d.path()).unwrap();
    // `\\newglossary` (escaped line break + text) must NOT trigger `needs_latexmk_for_indices`.
    assert!(!needs_latexmk_for_indices(&p));

    // Multiple `\@newglossary` entries on one line with a custom output extension are caught.
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(
        out_file(&p, "aux"),
        "\\@newglossary{main}{glg}{gls}{glo}\\@newglossary{sym}{slg}{sls}{slo}\n",
    )
    .unwrap();
    assert!(needs_latexmk_for_indices(&p));
    let _ = std::fs::remove_file(out_file(&p, "aux"));

    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let pdf_fixture = d.path().join("fixture.pdf");
    std::fs::write(&pdf_fixture, valid_pdf_bytes("bd2-idx")).unwrap();
    let calls = d.path().join("calls.log");
    let pass_count = d.path().join("passes");
    let mode = d.path().join("idx_mode");
    let pdflatex = tools.join("pdflatex");
    crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nn=$(cat '{}' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{}'\nif [ $n -eq 1 ]; then printf 'LaTeX Warning: Label(s) may have changed. Rerun to get cross-references right.\\n' > \"$out/main.log\"; else printf 'ok\\n' > \"$out/main.log\"; fi\ncp '{}' \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\nprintf '\\\\indexentry{{foo}}{{1}}\\n' > \"$out/main.idx\"\n",
                pass_count.display(),
                pass_count.display(),
                pdf_fixture.display(),
            ),
        )
        .unwrap();

    let makeindex = tools.join("makeindex");
    crate::test_support::write_exe(&(makeindex),
            format!(
                "#!/bin/sh\necho makeindex >> '{}'\nif [ \"$(cat '{}')\" = \"fail\" ]; then exit 1; fi\nprintf 'sorted\\n' > main.ind\n",
                calls.display(),
                mode.display(),
            ),
        )
        .unwrap();

    let opts = BuildOptions {
        latexmk: Path::new("/nonexistent/latexmk"),
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };

    // Pre-existing stale `main.ind`: untrusted build must NOT run makeindex AND must NOT
    // stamp `main.lemmata-idx` as up-to-date!
    std::fs::write(out_file(&p, "ind"), "stale-ind").unwrap();
    std::fs::write(&mode, "ok").unwrap();
    p.trusted = false;
    let (_tx, rx) = oneshot::channel();
    let o1 = build(&p, &opts, rx).await.unwrap();
    assert_eq!(o1.status, Status::Success);
    assert!(!calls.exists(), "untrusted build must not invoke makeindex");
    assert!(
        !out_file(&p, "lemmata-idx").exists(),
        "untrusted build must not stamp stale main.ind as up-to-date"
    );

    // Once trusted, a rebuild MUST run makeindex (not skipped by a bogus stamp!).
    p.trusted = true;
    let _ = std::fs::remove_file(&pass_count);
    let (_tx, rx) = oneshot::channel();
    let o2 = build_with(&p, &opts, rx, true, true).await.unwrap();
    assert_eq!(o2.status, Status::Success);
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    assert_eq!(
        std::fs::read_to_string(out_file(&p, "ind")).unwrap(),
        "sorted\n"
    );

    // A failing makeindex run must remove any stale stamp and run at most once for an
    // unchanged `.idx` even when TeX reruns for labels.
    let _ = std::fs::remove_file(&calls);
    let _ = std::fs::remove_file(&pass_count);
    std::fs::write(&mode, "fail").unwrap();
    // Change `.idx` so it isn't considered up-to-date.
    std::fs::write(out_file(&p, "lemmata-idx"), "idx:stale").unwrap();
    let (_tx, rx) = oneshot::channel();
    let o3 = build_with(&p, &opts, rx, true, true).await.unwrap();
    assert_eq!(o3.status, Status::Success);
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap().lines().count(),
        1,
        "failing makeindex must not re-run on pass 1 for an unchanged .idx"
    );
    assert!(
        !out_file(&p, "lemmata-idx").exists(),
        "failing makeindex must clear stale .lemmata-idx stamp"
    );

    // `makeglossaries-lite` falls back to `makeglossaries` when lite is absent.
    let mg = tools.join(format!("makeglossaries{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&mg, "#!/bin/sh\nexit 0\n").unwrap();
    assert_eq!(
        glossary_tool_with(&opts, |_| None, &[]),
        Some(mg.clone()),
        "must fall back to makeglossaries when makeglossaries-lite is absent"
    );
    let mgl = tools.join(format!(
        "makeglossaries-lite{}",
        std::env::consts::EXE_SUFFIX
    ));
    std::fs::write(&mgl, "#!/bin/sh\nexit 0\n").unwrap();
    assert_eq!(
        glossary_tool_with(&opts, |_| None, &[]),
        Some(mgl),
        "must prefer makeglossaries-lite when available"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn index_tool_helper_runs_once_per_fingerprint_and_maintains_the_stamp() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let tool = tools.join("makeindex");
    crate::test_support::write_exe(
        &tool,
        "#!/bin/sh\necho \"$@\" >> ran.txt\nprintf 'out\\n' > main.ind\n",
    )
    .unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    let opts = BuildOptions {
        latexmk: Path::new("/nonexistent/latexmk"),
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let out = out_file(&p, "ind");
    let stamp = out_file(&p, "lemmata-idx");
    let runs = || {
        std::fs::read_to_string(p.outdir_abs().join("ran.txt"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let (_tx, mut rx) = oneshot::channel();
    let deadline = Instant::now() + Duration::from_secs(30);
    macro_rules! run {
        ($attempted:expr, $fp:expr) => {
            run_tool_with_stamp(
                $attempted,
                $fp.to_string(),
                out.is_file(),
                &stamp,
                || Some(tool.clone()),
                || vec!["main.idx".into()],
                || lemmata_env::fs::read(&out).ok(),
                &p,
                &opts,
                deadline,
                &mut rx,
            )
            .await
        };
    }

    // First run: executes the tool, records the stamp and reports the changed output.
    let mut attempted = None;
    assert!(matches!(
        run!(&mut attempted, "fp1"),
        ToolRun::Ran { changed: true }
    ));
    assert_eq!(std::fs::read_to_string(&stamp).unwrap(), "fp1");
    assert_eq!(runs(), 1);

    // The same fingerprint is not attempted twice in one build.
    assert!(matches!(run!(&mut attempted, "fp1"), ToolRun::NotRun));
    assert_eq!(runs(), 1);

    // A fresh build with present outputs and a matching stamp is up to date.
    let mut attempted = None;
    assert!(matches!(run!(&mut attempted, "fp1"), ToolRun::NotRun));
    assert!(attempted.is_none());
    assert_eq!(runs(), 1);

    // A new fingerprint runs again; unchanged output content reports no change.
    assert!(matches!(
        run!(&mut attempted, "fp2"),
        ToolRun::Ran { changed: false }
    ));
    assert_eq!(std::fs::read_to_string(&stamp).unwrap(), "fp2");
    assert_eq!(runs(), 2);

    // A failing tool removes the stamp instead of recording the fingerprint.
    let failing = tools.join("makeindex-fail");
    crate::test_support::write_exe(&failing, "#!/bin/sh\nexit 1\n").unwrap();
    let mut attempted = None;
    let failed = run_tool_with_stamp(
        &mut attempted,
        "fp3".to_string(),
        out.is_file(),
        &stamp,
        || Some(failing.clone()),
        Vec::new,
        || lemmata_env::fs::read(&out).ok(),
        &p,
        &opts,
        deadline,
        &mut rx,
    )
    .await;
    assert!(matches!(failed, ToolRun::Ran { changed: false }));
    assert!(!stamp.exists());
}
