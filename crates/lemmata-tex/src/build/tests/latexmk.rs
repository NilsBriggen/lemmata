//! The latexmk step and its fallbacks: warm rebuilds, stopping, timeouts and reruns.

use super::*;

#[cfg(unix)]
#[tokio::test]
async fn a_timeout_covers_all_engine_passes() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let script = |name: &str, body: &str| {
        let p = tools.join(name);
        crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
        p
    };
    let latexmk = script("latexmk", "exit 0\n");
    script(
        "pdflatex",
        "sleep 0.4\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${a#-output-directory=};; esac; done\necho 'Label(s) may have changed. Rerun to get cross-references right.' > $out/main.log\necho pdf > $out/main.pdf\n",
    );
    let mut p = Project::open(d.path()).unwrap();
    p.config.timeout_secs = 1;
    let (_cancel, rx) = oneshot::channel();
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let started = Instant::now();
    let out = build_with(&p, &opts, rx, true, false).await.unwrap();
    assert_eq!(
        out.status,
        Status::Timeout,
        "the whole build must stop at one second"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[cfg(unix)]
#[tokio::test]
async fn a_warm_rebuild_skips_latexmk() {
    let f = Fake::new();
    let first = f.build().await;
    assert_eq!(first.status, Status::Success);
    assert_eq!(f.calls(), "latexmk");
    let second = f.build().await;
    assert_eq!(second.status, Status::Success);
    assert!(second.pdf.is_some() && !second.latexmk_failed);
    assert!(second.diagnostics.is_empty());
    assert_eq!(f.calls(), "pdflatex");
}

#[cfg(unix)]
#[tokio::test]
async fn latexmk_returns_after_a_failure_and_after_clearing_the_cache() {
    let f = Fake::new();
    f.build().await;
    f.calls();
    // The warm build fails and already went on past its errors: no second run by latexmk.
    std::fs::write(f.dir.path().join("fail"), "").unwrap();
    assert_eq!(f.build().await.status, Status::Failed);
    assert_eq!(f.calls(), "pdflatex");
    // It still wrote a PDF, so fixing the error is a direct build too.
    std::fs::remove_file(f.dir.path().join("fail")).unwrap();
    assert_eq!(f.build().await.status, Status::Success);
    assert_eq!(f.calls(), "pdflatex");
    assert_eq!(f.build().await.status, Status::Success);
    assert_eq!(f.calls(), "pdflatex");
    clean(&Project::open(f.dir.path()).unwrap()).unwrap();
    f.build().await;
    assert_eq!(f.calls(), "latexmk");
}

#[cfg(unix)]
#[tokio::test]
async fn a_latexmkrc_keeps_latexmk_in_charge() {
    for rc in ["latexmkrc", ".latexmkrc"] {
        let f = Fake::new();
        std::fs::write(f.dir.path().join(rc), "$pdflatex = 'x';").unwrap();
        f.build().await;
        f.build().await;
        f.build().await;
        assert_eq!(f.calls(), "latexmk latexmk latexmk", "{rc}");
    }
}

/// With real TeX: the second build is direct, and still has the PDF and resolved citations and references.
#[cfg(unix)]
#[tokio::test]
async fn two_real_builds_resolve_citations() {
    let (Ok(pdflatex), Ok(biber), Ok(latexmk)) = (
        which::which("pdflatex"),
        which::which("biber"),
        which::which("latexmk"),
    ) else {
        tex_missing("pdflatex, latexmk or biber");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\addbibresource{r.bib}\n\\begin{document}\nSee \\cite{k} and Section~\\ref{s}.\n\\section{A}\\label{s}\n\\printbibliography\n\\end{document}\n",
        )
        .unwrap();
    std::fs::write(
        d.path().join("r.bib"),
        "@book{k, author={Doe, Jane}, title={T}, year={2020}, publisher={P}}\n",
    )
    .unwrap();
    let p = Project::open(d.path()).unwrap();
    let bin = pdflatex.parent().unwrap().to_path_buf();
    let biber_dir = biber.parent().unwrap().to_path_buf();
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&bin),
        installer: None,
        miktex: false,
        perl_dir: Some(&biber_dir),
    };
    for round in 0..2 {
        if round == 1 {
            // A rebuild follows an edit; with nothing changed there is nothing to build.
            std::thread::sleep(Duration::from_millis(30));
            let main = p.root.join(&p.main);
            let text = std::fs::read_to_string(&main).unwrap();
            std::fs::write(&main, format!("{text}% edit\n")).unwrap();
        }
        let (_tx, rx) = oneshot::channel();
        let out = build(&p, &opts, rx).await.unwrap();
        let messages: Vec<&str> = out.diagnostics.iter().map(|x| x.message.as_str()).collect();
        assert_eq!(out.status, Status::Success, "round {round}: {messages:?}");
        assert!(out.pdf.is_some_and(|f| f.is_file()), "round {round}");
        assert!(messages.is_empty(), "round {round}: {messages:?}");
        if round == 0 {
            assert!(p.outdir_abs().join(OK_STAMP).is_file());
        }
    }
}

/// A build stopped midway leaves no log, synctex or stamp, and latexmk's record of the last good
/// build. Back at that text (an undo), the next build must run, not call the old PDF up to date.
#[cfg(unix)]
#[tokio::test]
async fn after_a_stopped_build_undoing_back_still_builds() {
    let (Ok(pdflatex), Ok(latexmk)) = (which::which("pdflatex"), which::which("latexmk")) else {
        tex_missing("pdflatex, latexmk or biber");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let good = "\\documentclass{article}\n\\begin{document}\nHello.\n\\end{document}\n";
    let main = d.path().join("main.tex");
    std::fs::write(&main, good).unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.config.fast_preamble = false;
    let bin = pdflatex.parent().unwrap().to_path_buf();
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&bin),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    let first = build(&p, &opts, rx).await.unwrap();
    assert_eq!(first.status, Status::Success, "{:?}", first.diagnostics);
    // What a run killed while building a broken edit leaves behind.
    let out = p.outdir_abs();
    for f in ["main.log", "main.synctex.gz", OK_STAMP] {
        let _ = std::fs::remove_file(out.join(f));
    }
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(&main, good).unwrap();
    let (_tx, rx) = oneshot::channel();
    assert_eq!(build(&p, &opts, rx).await.unwrap().status, Status::Success);
    assert!(
        out.join("main.synctex.gz").is_file() && p.log_path().is_file(),
        "latexmk didn't run"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_dropped_cancel_sender_does_not_stop_the_step() {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "sleep 0.2; exit 0"]);
    let (tx, mut rx) = oneshot::channel::<()>();
    drop(tx);
    let status = run_step(cmd, Duration::from_secs(10), &mut rx)
        .await
        .unwrap();
    assert_eq!(status, Some(Status::Success));
}

/// latexmk dies without a log (Perl blocked); the engine is run directly, twice because the first log asks for a rerun.
#[cfg(unix)]
#[tokio::test]
async fn builds_without_latexmk_when_it_cannot_start() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let script = |name: &str, body: &str| {
        let p = tools.join(name);
        crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
        p
    };
    let latexmk = script(
        "latexmk",
        "echo 'Windows API error 4551: blocked' >&2\nexit 1\n",
    );
    script(
        "pdflatex",
        "out=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${a#-output-directory=};; esac; done\nn=$(cat .count 2>/dev/null || echo 0); n=$((n+1)); echo $n > .count\nif [ $n -eq 1 ]; then echo 'LaTeX Warning: Label(s) may have changed. Rerun to get cross-references right.' > $out/main.log; else echo done > $out/main.log; fi\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > $out/main.pdf\n",
    );
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true; // these exercise the latexmk path
    let (_tx, rx) = oneshot::channel();
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let out = build(&p, &opts, rx).await.unwrap();
    assert_eq!(out.status, Status::Success);
    assert_eq!(
        std::fs::read_to_string(d.path().join(".count"))
            .unwrap()
            .trim(),
        "2"
    );
    assert!(out.pdf.is_some());
    let note = out
        .diagnostics
        .iter()
        .find(|x| x.message.contains("built with pdflatex directly"))
        .expect("a note about the fallback");
    assert_eq!(note.severity, lemmata_log::Severity::Info);
    assert!(note.message.contains("blocked"), "{}", note.message);
}

/// After one fallback, the caller can skip latexmk: this latexmk would leave a marker if it ran.
#[cfg(unix)]
#[tokio::test]
async fn skip_latexmk_goes_straight_to_the_engine() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let script = |name: &str, body: &str| {
        let p = tools.join(name);
        crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
        p
    };
    let latexmk = script("latexmk", "touch latexmk-ran\nexit 1\n");
    script(
        "pdflatex",
        "out=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${a#-output-directory=};; esac; done\necho done > $out/main.log\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > $out/main.pdf\n",
    );
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true; // these exercise the latexmk path
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    let out = build_with(&p, &opts, rx, true, false).await.unwrap();
    assert_eq!(out.status, Status::Success);
    assert!(out.latexmk_failed);
    assert!(!d.path().join("latexmk-ran").exists());
    assert!(
        out.diagnostics
            .iter()
            .any(|x| x.message.contains("built with pdflatex directly"))
    );
}

/// Without a working latexmk the engine still goes on past a nonfatal error, so references resolve.
#[cfg(unix)]
#[tokio::test]
async fn the_latexmk_fallback_goes_on_past_a_failed_pass() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let script = |name: &str, body: &str| {
        let p = tools.join(name);
        crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
        p
    };
    let latexmk = script("latexmk", "exit 1\n");
    script(
        "pdflatex",
        "out=.lemmata/build\necho x >> passes\nif [ $(wc -l < passes) -eq 1 ]; then echo 'Label(s) may have changed.' > $out/main.log; echo pdf > $out/main.pdf; exit 1; fi\necho done > $out/main.log\necho pdf > $out/main.pdf\n",
    );
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true;
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    build_with(&p, &opts, rx, false, false).await.unwrap();
    let passes = std::fs::read_to_string(d.path().join("passes")).unwrap();
    assert_eq!(passes.lines().count(), 2, "went on past the failed pass");
}

/// A pass that writes a new contents list, or a log asking for "Rerun LaTeX.", gets another pass.
#[cfg(unix)]
#[tokio::test]
async fn a_changed_contents_list_or_a_rerun_request_runs_the_engine_again() {
    // (what the engine writes to the log, a contents list from an earlier build, passes expected)
    let cases = [
        ("ok", None, 2),
        ("ok", Some("a"), 1),
        ("Table widths have changed. Rerun LaTeX.", Some("a"), 2),
    ];
    for (log, old_toc, passes) in cases {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let tools = d.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let engine = tools.join("pdflatex");
        // The second pass of the "rerun" case is silent, so it ends the build.
        crate::test_support::write_exe(&(engine),
                format!(
                    "#!/bin/sh\nout=.lemmata/build\necho x >> passes\nprintf a > $out/main.toc\necho pdf > $out/main.pdf\nif [ $(wc -l < passes) -eq 1 ]; then echo '{log}' > $out/main.log; else echo ok > $out/main.log; fi\n"
                ),
            )
            .unwrap();
        let p = Project::open(d.path()).unwrap();
        assert!(!p.trusted);
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        if let Some(t) = old_toc {
            std::fs::write(out_file(&p, "toc"), t).unwrap();
        }
        let opts = BuildOptions {
            latexmk: &tools,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        build_with(&p, &opts, rx, false, false).await.unwrap();
        let n = std::fs::read_to_string(d.path().join("passes"))
            .unwrap()
            .lines()
            .count();
        assert_eq!(n, passes, "{log:?} with toc {old_toc:?}");
    }
}

/// An untrusted project never reaches latexmk (it runs a project's latexmkrc and builds shell
/// command lines), and a pass that reports errors doesn't stop the build, as latexmk -f wouldn't.
#[cfg(unix)]
#[tokio::test]
async fn an_untrusted_project_is_built_without_latexmk_and_past_errors() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    std::fs::write(d.path().join("latexmkrc"), "").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let script = |name: &str, body: &str| {
        let p = tools.join(name);
        crate::test_support::write_exe(&(p), format!("#!/bin/sh\n{body}")).unwrap();
        p
    };
    let latexmk = script("latexmk", "touch latexmk-ran\n");
    // Each pass appends to `passes`; the first asks for a rerun and fails, like an error in nonstop mode.
    script(
        "pdflatex",
        "out=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${a#-output-directory=};; esac; done\necho x >> passes\nif [ $(wc -l < passes) -eq 1 ]; then echo 'Label(s) may have changed.' > $out/main.log; echo pdf > $out/main.pdf; exit 1; fi\necho done > $out/main.log\necho pdf > $out/main.pdf\n",
    );
    let p = Project::open(d.path()).unwrap();
    assert!(!p.trusted);
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    let out = build_with(&p, &opts, rx, false, false).await.unwrap();
    assert!(!d.path().join("latexmk-ran").exists(), "latexmk ran");
    let passes = std::fs::read_to_string(d.path().join("passes")).unwrap();
    assert_eq!(passes.lines().count(), 2, "went on past the failed pass");
    assert_eq!(
        out.status,
        Status::Failed,
        "a pass with errors still counts"
    );
    assert!(
        out.diagnostics
            .iter()
            .any(|x| x.message.contains("latexmkrc") && x.severity == lemmata_log::Severity::Info),
        "says why the latexmkrc was left out: {:?}",
        out.diagnostics
    );
}

/// With real TeX: a build stopped after its direct pass leaves a newer PDF and file list but
/// no log; the next build must still run TeX and report the error, not take them as current.
#[cfg(unix)]
#[tokio::test]
async fn an_error_after_a_stopped_build_is_reported() {
    let (Ok(pdflatex), Ok(latexmk)) = (which::which("pdflatex"), which::which("latexmk")) else {
        tex_missing("pdflatex, latexmk or biber");
        return; // no TeX on this machine: the CI job with TeX runs this
    };
    let bin = pdflatex.parent().unwrap().to_path_buf();
    let d = tempfile::tempdir().unwrap();
    let main = d.path().join("main.tex");
    std::fs::write(
        &main,
        "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
    )
    .unwrap();
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&bin),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true;
    p.config.fast_preamble = false;
    let (_tx, rx) = oneshot::channel();
    assert_eq!(
        build_with(&p, &opts, rx, false, false)
            .await
            .unwrap()
            .status,
        Status::Success
    );
    std::thread::sleep(Duration::from_millis(1100));
    std::fs::write(
        &main,
        "\\documentclass{article}\n\\begin{document}\nx\\notacommand\n\\end{document}\n",
    )
    .unwrap();
    // A build stopped after its direct pass: a newer PDF and file list, no log, no stamp.
    let pass = std::process::Command::new(&pdflatex)
        .args(pass_args(&p, &p.config.outdir, None, false))
        .current_dir(d.path())
        .output()
        .unwrap();
    assert!(!pass.status.success());
    let _ = std::fs::remove_file(p.log_path());
    let _ = std::fs::remove_file(p.outdir_abs().join(OK_STAMP));
    let (_tx, rx) = oneshot::channel();
    let out = build_with(&p, &opts, rx, false, false).await.unwrap();
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.severity == lemmata_log::Severity::Error),
        "{:?} {:?}",
        out.status,
        out.diagnostics
    );
}

/// latexmk exits 1 without ever writing a log: the build must say why.
#[cfg(unix)]
#[tokio::test]
async fn a_latexmk_that_never_reaches_tex_is_explained() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let fake = d.path().join("fake-latexmk");
    crate::test_support::write_exe(
        &(fake),
        "#!/bin/sh\necho 'perl: command not found' >&2\nexit 1\n",
    )
    .unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true; // these exercise the latexmk path
    let (_tx, rx) = oneshot::channel();
    let opts = BuildOptions {
        latexmk: &fake,
        bin_dir: Some(d.path()), // no engine in there: nothing to fall back to
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let out = build(&p, &opts, rx).await.unwrap();
    assert_eq!(out.status, Status::Failed);
    assert_eq!(out.diagnostics.len(), 1);
    assert!(out.diagnostics[0].message.contains("Perl"));
}

/// A build that ignores SIGTERM must still be stopped within a few seconds, by timeout and by cancel.
#[cfg(unix)]
#[tokio::test]
async fn a_build_that_ignores_sigterm_is_still_stopped() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let fake = d.path().join("fake-latexmk");
    crate::test_support::write_exe(&(fake), "#!/bin/sh\ntrap '' TERM\nsleep 60\n").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true; // these exercise the latexmk path
    p.config.timeout_secs = 1;
    let opts = BuildOptions {
        latexmk: &fake,
        bin_dir: None,
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let t = Instant::now();
    let (_tx, rx) = oneshot::channel();
    let out = build(&p, &opts, rx).await.unwrap();
    assert_eq!(out.status, Status::Timeout);
    assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());

    p.config.timeout_secs = 0;
    let t = Instant::now();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = tx.send(());
    });
    let out = build(&p, &opts, rx).await.unwrap();
    assert_eq!(out.status, Status::Cancelled);
    assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
}

#[cfg(unix)]
#[tokio::test]
async fn a_build_that_reruns_hands_over_its_first_pdf() {
    let doc = "\\documentclass{article}\n\\begin{document}\nSee~\\ref{a}.\n\\section{A}\\label{a}\n\\end{document}\n";
    let Some(r) = Real::new(doc, "") else {
        return;
    };
    let cold = r.build().await;
    assert_eq!(cold.status, Status::Success, "{:?}", Real::errors(&cold));
    let opts = BuildOptions {
        latexmk: &r.latexmk,
        bin_dir: Some(&r.bin),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let early_build = || async {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let s = std::sync::Arc::clone(&seen);
        let (_tx, rx) = oneshot::channel();
        let out = build_with_early(&r.project(), &opts, rx, false, false, move |p| {
            s.lock().unwrap().push(p)
        })
        .await
        .unwrap();
        let seen = seen.lock().unwrap().clone();
        (out, seen)
    };
    // A plain edit needs one pass: nothing to show early.
    r.edit("See~", "Now see~");
    let (plain, seen) = early_build().await;
    assert_eq!(plain.status, Status::Success, "{:?}", Real::errors(&plain));
    assert!(seen.is_empty(), "{seen:?}");
    // A new label needs a second pass: its first PDF comes first.
    r.edit(
        "\\end{document}",
        "\\section{B}\\label{b} And~\\ref{b}.\n\\end{document}",
    );
    let (rerun, seen) = early_build().await;
    assert_eq!(rerun.status, Status::Success, "{:?}", Real::errors(&rerun));
    assert!(rerun.profile.steps.len() >= 2, "{:?}", rerun.profile.steps);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(is_valid_pdf(&seen[0]));
}

#[cfg(unix)]
#[tokio::test]
async fn bug_046_skip_latexmk_allows_warm_direct_and_cached_outcome_post_processes() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let pdf_fixture = d.path().join("fixture.pdf");
    std::fs::write(&pdf_fixture, valid_pdf_bytes("bug046")).unwrap();
    let pdflatex = tools.join("pdflatex");
    crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nprintf 'LaTeX Warning: Citation `missingkey\\x27 on page 1 undefined on input line 3.\\n' > \"$out/main.log\"\ncp '{}' \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\n",
                pdf_fixture.display(),
            ),
        )
        .unwrap();
    let fake_latexmk = tools.join("latexmk");
    crate::test_support::write_exe(&(fake_latexmk), "#!/bin/sh\nexit 1\n").unwrap();

    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true;
    p.config.fast_preamble = false;
    let opts = BuildOptions {
        latexmk: &fake_latexmk,
        bin_dir: Some(&tools),
        installer: Some(lemmata_pkgmap::Installer::Tlmgr { sudo: false }),
        miktex: false,
        perl_dir: None,
    };

    // 1. Cold build with skip_latexmk=true sets latexmk_failed=true and emits the fallback note once.
    let (_tx, rx) = oneshot::channel();
    let cold = build_with(&p, &opts, rx, true, false).await.unwrap();
    assert_eq!(cold.status, Status::Success);
    assert!(cold.latexmk_failed);
    assert!(
        cold.diagnostics
            .iter()
            .any(|d| d.message.contains("latexmk could not run"))
    );

    // 2. Warm rebuild with skip_latexmk=true takes the warm direct path without spamming
    // the fallback note (`BUG-046`).
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n% warm\n",
    )
    .unwrap();
    let (_tx, rx) = oneshot::channel();
    let warm = build_with(&p, &opts, rx, true, false).await.unwrap();
    assert_eq!(warm.status, Status::Success);
    assert!(!warm.latexmk_failed);
    assert!(
        !warm
            .diagnostics
            .iter()
            .any(|d| d.message.contains("latexmk could not run")),
        "warm rebuild under skip_latexmk must not spam fallback note: {:?}",
        warm.diagnostics
    );

    // 3. Cached up-to-date outcome runs full post_process_diagnostics (including .blg merge!).
    std::fs::write(
        out_file(&p, "blg"),
        "ERROR - BibTeX subsystem: Cannot find 'missing.bib'\n",
    )
    .unwrap();
    let (_tx, rx) = oneshot::channel();
    let cached = build_with(&p, &opts, rx, true, false).await.unwrap();
    assert_eq!(cached.status, Status::Success);
    assert!(
        cached
            .diagnostics
            .iter()
            .any(|d| d.message.contains("missing.bib")),
        "cached_outcome_with must preserve .blg diagnostics: {:?}",
        cached.diagnostics
    );
}
