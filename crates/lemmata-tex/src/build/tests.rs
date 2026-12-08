use crate::test_support as tempfile;

/// A test that needs real TeX skips without it, unless LEMMATA_REQUIRE_TEX is set (CI's
/// TeX job), where skipping would hide a broken install.
fn tex_missing(what: &str) {
    assert!(
        std::env::var_os("LEMMATA_REQUIRE_TEX").is_none(),
        "LEMMATA_REQUIRE_TEX is set, but {what} is missing"
    );
}

use super::*;

#[test]
fn outdir_mirrors_project_folders() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{report}").unwrap();
    std::fs::create_dir_all(d.path().join("chapters/appendix")).unwrap();
    let p = Project::open(d.path()).unwrap();
    prepare_outdir(&p);
    assert!(p.outdir_abs().join("chapters/appendix").is_dir());
    assert!(!p.outdir_abs().join(".lemmata").exists());
}

#[test]
fn huge_logs_and_endless_builds_are_bounded() {
    let d = tempfile::tempdir().unwrap();
    let big = d.path().join("big.log");
    let mut text = b"! First error.\n".to_vec();
    text.resize(LOG_CAP as usize + 1000, b'x');
    text.extend_from_slice(b"\n! Last error.\n");
    std::fs::write(&big, &text).unwrap();
    let read = read_capped(&big, LOG_CAP);
    assert!(read.len() <= LOG_CAP as usize + 100);
    assert!(read.starts_with(b"! First error.") && read.ends_with(b"! Last error.\n"));
    assert_eq!(read_tail(&big, 6), b"rror.\n");
    let short = read_capped(&big, 64 << 10);
    assert!(short.len() < (64 << 10) + 100);
    assert!(short.starts_with(b"! First error.") && short.ends_with(b"! Last error.\n"));
    assert!(String::from_utf8_lossy(&short).contains("left out"));
    let small = d.path().join("small.log");
    std::fs::write(&small, "! Only.\n").unwrap();
    assert_eq!(read_capped(&small, 64 << 10), b"! Only.\n");

    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.config.timeout_secs = 0;
    assert_eq!(
        time_limit(&p),
        Duration::from_secs(lemmata_project::DEFAULT_TIMEOUT_SECS),
        "not a day for a downloaded project"
    );
    p.trusted = true;
    assert_eq!(time_limit(&p), Duration::from_secs(60 * 60 * 24));
}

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

#[test]
fn args_respect_config() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    let args: Vec<String> = latexmk_args(&p, false)
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&"-pdf".to_string()));
    assert!(args.contains(&"-no-shell-escape".to_string()));
    assert!(
        args.contains(&"-norc".to_string()),
        "a project's latexmkrc doesn't run until it is trusted"
    );
    assert_eq!(args.last().unwrap(), "main.tex");

    p.config.engine = lemmata_project::Engine::Lualatex;
    p.config.shell_escape = true;
    let args: Vec<String> = latexmk_args(&p, false)
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&"-lualatex".to_string()));
    assert!(args.contains(&"-shell-escape".to_string()));
    assert!(args.contains(&"-f".to_string()));
    assert!(!args.iter().any(|a| a.starts_with("-usepretex")));
}

#[test]
fn a_main_file_named_like_an_option_stays_a_file() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.main = "-shell-escape.tex".into();
    let last = |a: Vec<OsString>| a.last().unwrap().to_string_lossy().into_owned();
    assert_eq!(last(latexmk_args(&p, false)), "./-shell-escape.tex");
    assert_eq!(
        last(crate::tectonic::tectonic_args(&p)),
        "./-shell-escape.tex"
    );
    assert_eq!(
        last(
            pass_args(&p, "out", None, false)
                .into_iter()
                .map(Into::into)
                .collect()
        ),
        "./-shell-escape.tex"
    );
}

#[cfg(unix)]
#[test]
fn a_backslash_in_a_main_name_is_kept_on_unix() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.main = "chapter\\1.tex".into();
    let args = pass_args(&p, "out", None, false);
    assert!(args.iter().any(|a| a == "chapter\\1.tex"), "{args:?}");
    assert!(
        !args.iter().any(|a| a.contains("chapter/1.tex")),
        "{args:?}"
    );
}

#[test]
fn draft_and_stop_on_error_change_args() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.config.draft = true;
    p.config.stop_on_error = true;
    let args: Vec<String> = latexmk_args(&p, false)
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&"-halt-on-error".to_string()));
    assert!(!args.contains(&"-f".to_string()));
    assert!(args.contains(&"-usepretex=\\PassOptionsToPackage{draft}{graphicx}".to_string()));
}

#[test]
fn included_chapters_only_reach_both_build_paths() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    let latexmk = |p: &Project| -> Vec<String> {
        latexmk_args(p, false)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };
    // Nothing chosen, or names that are not plain paths: a normal build.
    p.config.include_only = vec!["../x".into(), "a,b".into()];
    assert!(!latexmk(&p).iter().any(|a| a.contains("includeonly")));
    let plain = pass_args(&p, ".lemmata/build", None, false);
    assert_eq!(plain.last().unwrap(), "main.tex");
    assert!(!plain.iter().any(|a| a.starts_with("-jobname")));

    p.config.include_only = vec!["chapters/a".into(), "b".into(), "../x".into()];
    assert!(latexmk(&p).contains(&"-usepretex=\\includeonly{chapters/a,b}".to_string()));
    let direct = pass_args(&p, ".lemmata/build", None, false);
    assert_eq!(
        direct.last().unwrap(),
        "\\includeonly{chapters/a,b}\\input{main.tex}"
    );
    assert!(direct.contains(&"-jobname=main".to_string()));

    p.config.draft = true;
    assert!(
        latexmk(&p).contains(
            &"-usepretex=\\PassOptionsToPackage{draft}{graphicx}\\includeonly{chapters/a,b}"
                .to_string()
        )
    );
}

/// A project whose latexmk and pdflatex only record that they ran (in `calls`) and write a log and PDF.
/// Either fails, leaving a log, while a file `fail` exists in the project.
#[cfg(unix)]
struct Fake {
    dir: tempfile::TempDir,
    tools: PathBuf,
}

#[cfg(unix)]
impl Fake {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let body = |name: &str| {
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; -outdir=*) out=${{a#-outdir=}};; esac; done\necho {name} >> calls\necho done > $out/main.log\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > $out/main.pdf\n[ -f fail ] && exit 1\nexit 0\n"
            )
        };
        for name in ["latexmk", "pdflatex"] {
            let p = tools.join(name);
            crate::test_support::write_exe(&(p), body(name)).unwrap();
        }
        Fake { dir, tools }
    }
    /// Builds after an edit, like a rebuild in the app (with nothing changed, latexmk handles it).
    async fn build(&self) -> Outcome {
        // File times are only a few milliseconds fine; an edit right after a build could look older.
        std::thread::sleep(Duration::from_millis(30));
        let main = self.dir.path().join("main.tex");
        let mut text = std::fs::read_to_string(&main).unwrap_or_default();
        text.push_str("% edit\n");
        std::fs::write(&main, text).unwrap();
        let mut p = Project::open(self.dir.path()).unwrap();
        p.trusted = true; // these exercise the latexmk path
        let opts = BuildOptions {
            latexmk: &self.tools.join("latexmk"),
            bin_dir: Some(&self.tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        build(&p, &opts, rx).await.unwrap()
    }
    fn calls(&self) -> String {
        let c = std::fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default();
        let _ = std::fs::remove_file(self.dir.path().join("calls"));
        c.lines().collect::<Vec<_>>().join(" ")
    }
    fn outdir(&self) -> PathBuf {
        self.dir.path().join(".lemmata/build")
    }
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
#[test]
fn a_planted_stamp_link_is_not_read() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::os::unix::fs::symlink("/dev/zero", p.outdir_abs().join(OK_STAMP)).unwrap();
    let started = std::time::Instant::now();
    assert!(!up_to_date(&p));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "an endless stamp must not be read"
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

#[test]
fn an_edit_saved_during_a_build_still_counts_as_changed() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    let stamp = p.outdir_abs().join(OK_STAMP);
    // Nothing touched since well before the build began: up to date.
    mark_ok(
        &p,
        SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
        &files_hash(&p),
    );
    assert!(!changed_since(&p, &stamp));
    // Saved while the build ran, which then finished.
    let started = SystemTime::now();
    std::fs::write(p.root.join(&p.main), "\\documentclass{article}% edit").unwrap();
    std::thread::sleep(Duration::from_millis(30));
    mark_ok(&p, started, &files_hash(&p));
    assert!(changed_since(&p, &stamp));
}

#[test]
fn a_same_size_edit_with_the_old_mtime_is_not_taken_as_built() {
    let d = tempfile::tempdir().unwrap();
    let main = d.path().join("main.tex");
    std::fs::write(&main, "\\documentclass{article}").unwrap();
    let old = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&main)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(p.pdf_path(), "pdf").unwrap();
    std::fs::write(p.log_path(), "log").unwrap();
    let files = files_hash(&p);
    mark_ok(
        &p,
        SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
        &files,
    );
    assert!(up_to_date(&p));
    // Same length, and the mtime put back as a tool might: only the ctime tells.
    std::fs::write(&main, "\\documentclass{articlE}").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&main)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(
        !up_to_date(&p),
        "a same-size edit with the old mtime was taken as built"
    );
}

#[cfg(unix)]
#[test]
fn only_settled_file_versions_are_trusted_from_the_digest_cache() {
    let now = SystemTime::now();
    let old = now - Duration::from_secs(60);
    let version = |mtime: SystemTime, ctime: SystemTime| {
        let c = ctime.duration_since(std::time::UNIX_EPOCH).unwrap();
        FileVersion {
            len: 3,
            mtime: Some(mtime),
            ctime: (c.as_secs() as i64, c.subsec_nanos() as i64),
        }
    };
    assert!(version(old, old).settled());
    assert!(!version(now, now).settled());
    // A rewrite that put the mtime back is still recent by ctime.
    assert!(
        !version(old, now).settled(),
        "a fresh ctime must not be trusted"
    );
}

#[test]
fn a_save_just_before_a_build_is_in_its_pdf_and_one_during_it_is_not() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(p.pdf_path(), "pdf").unwrap();
    std::fs::write(p.log_path(), "log").unwrap();
    // Autosaved a moment before Ctrl+S built: well inside the times' slack.
    std::fs::write(p.root.join(&p.main), "\\documentclass{article}% a").unwrap();
    let (started, files) = (SystemTime::now(), files_hash(&p));
    mark_ok(&p, started, &files);
    assert!(
        up_to_date(&p),
        "a save just before the build counted as unbuilt"
    );
    // Saved while it ran.
    let (started, files) = (SystemTime::now(), files_hash(&p));
    std::fs::write(p.root.join(&p.main), "\\documentclass{article}% b").unwrap();
    mark_ok(&p, started, &files);
    assert!(
        !up_to_date(&p),
        "an edit made during the build counted as built"
    );
}

#[test]
fn a_deleted_or_old_dated_file_makes_the_pdf_stale() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    std::fs::write(d.path().join("ch.tex"), "x").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(p.pdf_path(), "pdf").unwrap();
    std::fs::write(p.log_path(), "log").unwrap();
    mark_ok(
        &p,
        SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
        &files_hash(&p),
    );
    assert!(up_to_date(&p));
    std::fs::remove_file(d.path().join("ch.tex")).unwrap();
    assert!(!up_to_date(&p), "a deleted include");
    mark_ok(
        &p,
        SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
        &files_hash(&p),
    );
    assert!(up_to_date(&p));
    // Unzipped or synced in, keeping the time it had elsewhere.
    let old = SystemTime::now() - Duration::from_secs(86_400);
    let f = std::fs::File::create(d.path().join("ch.tex")).unwrap();
    f.set_modified(old).unwrap();
    assert!(!up_to_date(&p), "an old-dated new file");
}

/// A figure over 1 MB counts by size and time, not by reading it: replaced by one of the same
/// size, its new time still makes the PDF stale.
#[test]
fn a_changed_big_figure_makes_the_pdf_stale() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let fig = d.path().join("photo.png");
    std::fs::write(&fig, vec![1u8; 2 << 20]).unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(p.pdf_path(), "pdf").unwrap();
    std::fs::write(p.log_path(), "log").unwrap();
    mark_ok(
        &p,
        SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
        &files_hash(&p),
    );
    assert!(up_to_date(&p));
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&fig, vec![2u8; 2 << 20]).unwrap();
    assert!(!up_to_date(&p), "a replaced figure was taken as unchanged");
}

/// A project's link to an endless file (/dev/zero) or a huge one is hashed by what it names,
/// not read to the end.
#[cfg(unix)]
#[test]
fn a_link_to_an_endless_file_is_not_read() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    std::os::unix::fs::symlink("/dev/zero", d.path().join("data.csv")).unwrap();
    let p = Project::open(d.path()).unwrap();
    let started = std::time::Instant::now();
    assert_eq!(files_hash(&p), files_hash(&p));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn same_size_and_timestamp_content_is_still_stale() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("main.tex");
    std::fs::write(&file, "\\documentclass{article}").unwrap();
    let p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(p.pdf_path(), "pdf").unwrap();
    std::fs::write(p.log_path(), "log").unwrap();
    mark_ok(
        &p,
        SystemTime::now() + MTIME_SLACK + Duration::from_millis(50),
        &files_hash(&p),
    );
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
    std::fs::write(&file, "\\documentclass{articlX}").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(!up_to_date(&p), "different bytes were accepted as current");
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

#[test]
fn build_time_limits_are_bounded() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    let limit = |p: &Project, secs: u64| {
        let mut p = p.clone();
        p.config.timeout_secs = secs;
        time_limit(&p).as_secs()
    };
    let day = 60 * 60 * 24;
    assert_eq!(limit(&p, u64::MAX), lemmata_project::DEFAULT_TIMEOUT_SECS);
    assert_eq!(limit(&p, 0), lemmata_project::DEFAULT_TIMEOUT_SECS);
    assert_eq!(limit(&p, 10), 10);
    p.trusted = true;
    assert_eq!(limit(&p, u64::MAX), day, "no overflow past the deadline");
    assert_eq!(limit(&p, 0), day);
    assert_eq!(limit(&p, 3600), 3600);
}

#[test]
fn an_untrusted_project_never_gets_shell_escape() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    std::fs::write(d.path().join("lemmata.toml"), "shell_escape = true\n").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    assert!(p.config.shell_escape);
    let r = restrict(&p).expect("a restricted copy");
    assert!(pass_args(&r, ".lemmata/build", None, false).contains(&"-no-shell-escape".to_string()));
    p.trusted = true;
    assert!(
        restrict(&p).is_none(),
        "a trusted project keeps what it asks for"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_build_folder_that_links_out_of_the_project_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), d.path().join(".lemmata")).unwrap();
    let p = Project::open(d.path()).unwrap();
    assert!(outdir_leaves_project(&p));
    let latexmk = d.path().join("no-latexmk");
    std::fs::write(&latexmk, "").unwrap();
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: None,
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    let e = build_with(&p, &opts, rx, false, true).await.unwrap_err();
    assert!(matches!(e, Error::Refused(_)), "{e}");
    assert!(
        std::fs::read_dir(elsewhere.path())
            .unwrap()
            .next()
            .is_none(),
        "wrote outside"
    );
    // A link that stays inside the project is fine.
    std::fs::remove_file(d.path().join(".lemmata")).unwrap();
    std::fs::create_dir_all(d.path().join("real")).unwrap();
    std::os::unix::fs::symlink(d.path().join("real"), d.path().join(".lemmata")).unwrap();
    assert!(!outdir_leaves_project(&Project::open(d.path()).unwrap()));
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

/// With real TeX: names a shell would act on are passed to the engine as they are, trusted or
/// not, and ordinary names with umlauts and spaces build in both modes.
#[cfg(unix)]
#[tokio::test]
async fn file_names_never_reach_a_shell_and_unusual_names_build() {
    let (Ok(pdflatex), Ok(latexmk)) = (which::which("pdflatex"), which::which("latexmk")) else {
        tex_missing("pdflatex, latexmk or biber");
        return; // no TeX on this machine: the CI job with TeX runs this
    };
    let bin = pdflatex.parent().unwrap().to_path_buf();
    let doc = "\\documentclass{article}\\begin{document}x\\end{document}\n";
    for trusted in [false, true] {
        for (main, outdir) in [
            ("a`touch marker`.tex", ".lemmata/build"),
            ("main.tex", "$(touch marker)"),
            ("Einführung.tex", ".lemmata/build"),
            ("my chapter.tex", "out dir"),
        ] {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join(main), doc).unwrap();
            std::fs::write(
                d.path().join("lemmata.toml"),
                format!("main = {main:?}\noutdir = {outdir:?}\n"),
            )
            .unwrap();
            let mut p = Project::open(d.path()).unwrap();
            assert_eq!(
                p.config.outdir, outdir,
                "{outdir:?} is a folder name like any other"
            );
            p.trusted = trusted;
            let opts = BuildOptions {
                latexmk: &latexmk,
                bin_dir: Some(&bin),
                installer: None,
                miktex: false,
                perl_dir: None,
            };
            let (_tx, rx) = oneshot::channel();
            let out = build_with(&p, &opts, rx, false, true).await.unwrap();
            assert!(
                !d.path().join("marker").exists(),
                "{main} / {outdir}: a shell ran it"
            );
            assert_eq!(
                out.status,
                Status::Success,
                "{main} / {outdir} (trusted {trusted}): {:?}",
                out.diagnostics
            );
            assert!(out.pdf.is_some_and(|p| p.is_file()), "{main} / {outdir}");
        }
    }
}

/// With real TeX: the direct build needs biber and a second pass to resolve
/// \ref and \cite, and still reports what really is undefined.
#[cfg(unix)]
#[tokio::test]
async fn direct_build_resolves_references_and_citations() {
    let (Ok(pdflatex), Ok(_), true) = (which::which("pdflatex"), which::which("biber"), true)
    else {
        tex_missing("pdflatex or biber");
        return; // no TeX on this machine: the CI job with TeX runs this
    };
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article");
    let d = tempfile::tempdir().unwrap();
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if src.is_dir() {
                copy(&src, &dst)
            } else {
                std::fs::copy(&src, &dst).map(|_| ()).unwrap()
            }
        }
    }
    copy(&fixture, d.path());
    let latexmk = d.path().join("latexmk-fake");
    crate::test_support::write_exe(&(latexmk), "#!/bin/sh\nexit 1\n").unwrap();
    let p = Project::open(d.path()).unwrap();
    let (_tx, rx) = oneshot::channel();
    let bin = pdflatex.parent().unwrap().to_path_buf();
    // biber lives elsewhere on some systems (vendor_perl); put its folder on PATH as the app would.
    let biber_dir = which::which("biber")
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&bin),
        installer: None,
        miktex: false,
        perl_dir: Some(&biber_dir),
    };
    let out = build(&p, &opts, rx).await.unwrap();
    let messages: Vec<&str> = out.diagnostics.iter().map(|x| x.message.as_str()).collect();
    assert!(out.pdf.is_some(), "{messages:?}");
    assert!(
        messages.iter().any(|m| m.contains("nobody2020")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("sec:missing")),
        "{messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|m| m.contains("schulman2017ppo") || m.contains("eq:objective")),
        "{messages:?}"
    );
}

/// With real TeX and programs that count their starts: a fresh build takes the passes latexmk would,
/// and an unchanged one starts pdflatex once and biber not at all.
#[cfg(unix)]
#[tokio::test]
async fn direct_build_is_incremental() {
    let (Ok(pdflatex), Ok(biber)) = (which::which("pdflatex"), which::which("biber")) else {
        tex_missing("pdflatex, latexmk or biber");
        return;
    };
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article");
    let d = tempfile::tempdir().unwrap();
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if src.is_dir() {
                copy(&src, &dst)
            } else {
                std::fs::copy(&src, &dst).map(|_| ()).unwrap()
            }
        }
    }
    copy(&fixture, d.path());
    // Files saved just before a build count as changed (MTIME_SLACK); a real project's are older.
    fn age(dir: &Path) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                age(&e.path());
            } else {
                let old = SystemTime::now() - Duration::from_secs(60);
                std::fs::File::options()
                    .write(true)
                    .open(e.path())
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
        }
    }
    let tools = tempfile::tempdir().unwrap();
    let calls = tools.path().join("calls");
    let wrap = |name: &str, real: &Path| {
        let p = tools.path().join(name);
        crate::test_support::write_exe(
            &(p),
            format!(
                "#!/bin/sh\necho {name} >> {}\nexec {} \"$@\"\n",
                calls.display(),
                real.display()
            ),
        )
        .unwrap();
    };
    wrap("pdflatex", &pdflatex);
    wrap("biber", &biber);
    let latexmk = d.path().join("latexmk-fake");
    crate::test_support::write_exe(&(latexmk), "#!/bin/sh\nexit 1\n").unwrap();
    age(d.path());
    let mut p = Project::open(d.path()).unwrap();
    // A precompiled preamble is made with pdflatex in the background, which would count too.
    p.config.fast_preamble = false;
    let count = |name: &str| {
        std::fs::read_to_string(&calls)
            .unwrap_or_default()
            .lines()
            .filter(|l| *l == name)
            .count()
    };
    let run = || async {
        let (_tx, rx) = oneshot::channel();
        let opts = BuildOptions {
            latexmk: &latexmk,
            bin_dir: Some(tools.path()),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        build(&p, &opts, rx).await.unwrap()
    };
    let first = run().await;
    assert!(
        first.pdf.is_some(),
        "{:?} {:?}",
        first.status,
        first.diagnostics
    );
    let (latex_first, biber_first) = (count("pdflatex"), count("biber"));
    assert_eq!(biber_first, 1, "biber runs once on a fresh build");
    assert!(
        (2..=3).contains(&latex_first),
        "a fresh build needs two or three passes, not {latex_first}"
    );
    run().await;
    assert_eq!(
        count("pdflatex") - latex_first,
        0,
        "an unchanged project isn't built again"
    );
    assert_eq!(count("biber"), biber_first, "and biber is not asked again");
    // A new citation changes what biber reads, so it runs again.
    std::thread::sleep(Duration::from_millis(30)); // file times are only a few ms fine
    let text = std::fs::read_to_string(d.path().join("chapters/method.tex")).unwrap();
    std::fs::write(
        d.path().join("chapters/method.tex"),
        text.replace("schulman2017ppo", "schulman2017ppo,mnih2015human"),
    )
    .unwrap();
    run().await;
    assert_eq!(count("biber"), biber_first + 1);
}

#[test]
fn miktex_installs_packages_unattended() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    // Untrusted MiKTeX builds disable interactive/unsolicited package installation and set
    // `--max-print-line=10000` (`BD-6`, `EGM-B2`).
    let untrusted_args: Vec<String> = latexmk_args(&p, true)
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(untrusted_args.contains(
        &"-pdflatex=pdflatex --disable-installer --max-print-line=10000 %O %S".to_string()
    ));
    assert_eq!(untrusted_args.last().unwrap(), "main.tex");
    let untrusted_direct = pass_args(&p, ".lemmata/build", None, true);
    assert!(untrusted_direct.contains(&"--max-print-line=10000".to_string()));
    assert!(untrusted_direct.contains(&"--disable-installer".to_string()));
    assert!(untrusted_direct.contains(&"--output-directory=.lemmata/build".to_string()));

    // Trusted MiKTeX builds enable unattended package installation and still cap print width.
    p.trusted = true;
    let trusted_args: Vec<String> = latexmk_args(&p, true)
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(trusted_args.contains(
        &"-pdflatex=pdflatex --enable-installer --max-print-line=10000 %O %S".to_string()
    ));
    let trusted_direct = pass_args(&p, ".lemmata/build", None, true);
    assert!(trusted_direct.contains(&"--max-print-line=10000".to_string()));
    assert!(trusted_direct.contains(&"--enable-installer".to_string()));
    assert!(trusted_direct.contains(&"--output-directory=.lemmata/build".to_string()));
}

#[test]
fn tail_cuts_on_a_character_boundary() {
    assert_eq!(tail_of("abcdef", 3), "def");
    assert_eq!(tail_of("aéé", 3), "é");
    assert_eq!(tail_of("ab", 10), "ab");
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

#[test]
fn clean_keeps_the_pdf_and_never_removes_sources() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    prepare_outdir(&p);
    let out = p.outdir_abs();
    std::fs::write(out.join("main.aux"), "").unwrap();
    std::fs::write(out.join("main.log"), "").unwrap();
    std::fs::write(out.join("notes.tex"), "a source that ended up here").unwrap();
    std::fs::create_dir_all(out.join("chapters")).unwrap();
    std::fs::write(p.pdf_path(), "pdf").unwrap();
    assert_eq!(
        clean(&p).unwrap(),
        3,
        "aux, log and the now-empty mirror folder"
    );
    assert!(p.pdf_path().exists());
    assert!(out.join("notes.tex").exists());
    assert!(!out.join("main.aux").exists());
    assert!(!out.join("chapters").exists());

    // A build folder that is the project itself is refused outright.
    p.config.outdir = ".".into();
    assert!(clean(&p).is_err());
    assert!(d.path().join("main.tex").exists());
}

#[cfg(unix)]
#[test]
fn clean_refuses_a_build_folder_that_links_outside() {
    let d = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("thesis.log"), "keep me").unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    std::fs::create_dir(d.path().join(".lemmata")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), d.path().join(".lemmata/build")).unwrap();
    let p = Project::open(d.path()).unwrap();
    assert!(clean(&p).is_err());
    assert!(elsewhere.path().join("thesis.log").exists());
}

#[test]
fn clean_refuses_a_folder_lemmata_did_not_create() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    // A folder of the user's own; Lemmata's default .lemmata/build is always its own.
    std::fs::write(d.path().join("lemmata.toml"), "outdir = \"out\"\n").unwrap();
    let p = Project::open(d.path()).unwrap();
    // The folder exists and holds an artefact-looking file, but no build ever prepared it.
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    std::fs::write(p.outdir_abs().join("mine.log"), "keep me").unwrap();
    assert!(clean(&p).is_err());
    assert!(p.outdir_abs().join("mine.log").exists());
    // A build into someone's folder does not make it Lemmata's.
    prepare_outdir(&p);
    assert!(clean(&p).is_err());
    assert!(p.outdir_abs().join("mine.log").exists());
    std::fs::remove_file(p.outdir_abs().join("mine.log")).unwrap();
    prepare_outdir(&p);
    std::fs::write(p.outdir_abs().join("main.log"), "").unwrap();
    assert_eq!(clean(&p).unwrap(), 1);
    assert!(
        p.outdir_abs().join(MARKER).exists(),
        "the marker survives a clean"
    );
}

#[test]
fn outputs_are_flat_in_the_build_folder() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("src")).unwrap();
    std::fs::write(d.path().join("src/main.tex"), "\\documentclass{article}").unwrap();
    std::fs::write(d.path().join("lemmata.toml"), "main = \"src/main.tex\"\n").unwrap();
    let p = Project::open(d.path()).unwrap();
    assert_eq!(p.main, Path::new("src/main.tex"));
    for ext in ["blg", "bbl", "log", "pdf", "lemmata-bib"] {
        assert_eq!(
            out_file(&p, ext),
            p.outdir_abs().join(format!("main.{ext}"))
        );
    }
    assert_eq!(out_file(&p, "pdf"), p.pdf_path());
    assert_eq!(out_file(&p, "log"), p.log_path());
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

/// With the build folder "build", an error in builder.tex keeps its file and line.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_only_starts_like_the_build_folder_keeps_its_location() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    std::fs::write(d.path().join("lemmata.toml"), "outdir = \"build\"\n").unwrap();
    let fake = d.path().join("fake-latexmk");
    crate::test_support::write_exe(&(fake),
            "#!/bin/sh\nprintf './builder.tex:12: Undefined control sequence.\\nl.12 \\\\foo\\n' > build/main.log\necho pdf > build/main.pdf\nexit 1\n",
        )
        .unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true;
    let (_tx, rx) = oneshot::channel();
    let opts = BuildOptions {
        latexmk: &fake,
        bin_dir: None,
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let out = build(&p, &opts, rx).await.unwrap();
    assert!(
        out.diagnostics
            .iter()
            .any(|x| x.file.as_deref() == Some("./builder.tex") && x.line == Some(12)),
        "{:?}",
        out.diagnostics
    );
}

fn blg_project(d: &Path) -> Project {
    std::fs::write(d.join("main.tex"), "\\documentclass{article}").unwrap();
    let p = Project::open(d).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    p
}

fn undefined_cite() -> Diagnostic {
    Diagnostic {
        severity: lemmata_log::Severity::Warning,
        kind: lemmata_log::Kind::UndefinedCitation { key: "k".into() },
        file: None,
        line: None,
        message: "Citation `k' undefined".into(),
        hint: None,
        fix: None,
        secondary: false,
    }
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
fn freshness_allows_two_seconds_of_slack() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("x.log");
    std::fs::write(&f, "").unwrap();
    let started = SystemTime::now();
    let set = |ago: u64| {
        let t = started - Duration::from_secs(ago);
        std::fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(t)
            .unwrap();
    };
    set(1);
    assert!(written_since(&f, started));
    set(5);
    assert!(!written_since(&f, started));
    assert!(!written_since(&d.path().join("missing"), started));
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

/// A project built with this machine's TeX, for the precompiled preamble. None without
/// pdflatex, latexmk or mylatexformat (the CI job with TeX runs these).
#[cfg(unix)]
struct Real {
    dir: tempfile::TempDir,
    latexmk: PathBuf,
    bin: PathBuf,
}

#[cfg(unix)]
impl Real {
    fn new(main: &str, toml: &str) -> Option<Self> {
        let (Ok(pdflatex), Ok(latexmk)) = (which::which("pdflatex"), which::which("latexmk"))
        else {
            tex_missing("pdflatex or latexmk");
            return None;
        };
        let has_mylatexformat = std::process::Command::new("kpsewhich")
            .arg("mylatexformat.ltx")
            .output()
            .is_ok_and(|o| !o.stdout.is_empty());
        if !has_mylatexformat {
            tex_missing("mylatexformat");
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.tex"), main).unwrap();
        std::fs::write(dir.path().join("lemmata.toml"), toml).unwrap();
        let bin = pdflatex.parent().unwrap().to_path_buf();
        Some(Real { dir, latexmk, bin })
    }
    fn project(&self) -> Project {
        let mut p = Project::open(self.dir.path()).unwrap();
        p.trusted = true;
        p
    }
    fn edit(&self, from: &str, to: &str) {
        // File times are only a few milliseconds fine; an edit right after a build could look older.
        std::thread::sleep(Duration::from_millis(30));
        let main = self.dir.path().join("main.tex");
        let text = std::fs::read_to_string(&main).unwrap();
        assert!(text.contains(from), "{from}");
        std::fs::write(&main, text.replacen(from, to, 1)).unwrap();
    }
    /// Builds after an edit to the body, as a rebuild in the app.
    async fn build(&self) -> Outcome {
        self.edit("\\end{document}", "\\end{document}\n% edit");
        let opts = BuildOptions {
            latexmk: &self.latexmk,
            bin_dir: Some(&self.bin),
            installer: None,
            miktex: false,
            perl_dir: None,
        };
        let (_tx, rx) = oneshot::channel();
        build(&self.project(), &opts, rx).await.unwrap()
    }
    fn used_format(&self) -> bool {
        format::was_used(&std::fs::read_to_string(self.project().log_path()).unwrap_or_default())
    }
    /// Waits for the background work to settle on the current preamble: usable or not.
    async fn verdict(&self) -> bool {
        for _ in 0..600 {
            if let Some(ok) = format::recorded(&self.project(), &self.bin.join("pdflatex")) {
                return ok;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no verdict on the precompiled preamble within a minute");
    }
    fn errors(out: &Outcome) -> Vec<&str> {
        out.diagnostics
            .iter()
            .filter(|d| d.severity == lemmata_log::Severity::Error)
            .map(|d| d.message.as_str())
            .collect()
    }
}

/// The case that once moved the title up by 12.7pt: \vspace* at the top of the first page.
#[cfg(unix)]
const TITLEPAGE: &str = "\\documentclass{article}\n\\PackageWarningNoLine{demo}{said in the preamble}\n\\begin{document}\n\\begin{titlepage}\\vspace*{3cm}{\\Huge Title\\par}\\end{titlepage}\nText.\n\\end{document}\n";

#[cfg(unix)]
#[tokio::test]
async fn a_warm_rebuild_starts_from_the_checked_preamble() {
    let Some(r) = Real::new(TITLEPAGE, "") else {
        return;
    };
    let first = r.build().await;
    assert_eq!(first.status, Status::Success);
    assert!(!r.used_format(), "the first build has no format yet");
    assert!(r.verdict().await, "the title page comes out the same");
    let fmt = r.project().outdir_abs().join("fmt/main.fmt");
    assert!(fmt.is_file());
    let second = r.build().await;
    assert_eq!(second.status, Status::Success);
    assert!(second.pdf.is_some());
    assert!(r.used_format());
    // What the preamble said is still reported, though this run never read the preamble.
    assert!(
        second
            .diagnostics
            .iter()
            .any(|d| d.message.contains("said in the preamble")),
        "{:?}",
        second.diagnostics
    );
    assert_eq!(first.diagnostics.len(), second.diagnostics.len());
    // A deliberate Recompile builds without it.
    let opts = BuildOptions {
        latexmk: &r.latexmk,
        bin_dir: Some(&r.bin),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    r.edit("Text.", "More text.");
    let (_tx, rx) = oneshot::channel();
    let forced = build_with(&r.project(), &opts, rx, false, true)
        .await
        .unwrap();
    assert_eq!(forced.status, Status::Success);
    assert!(!r.used_format());
    // Clearing the cache removes it.
    clean(&r.project()).unwrap();
    assert!(!fmt.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn changing_the_preamble_or_a_file_it_reads_drops_the_format() {
    let Some(r) = Real::new(
        "\\documentclass{article}\n\\input{macros}\n\\begin{document}\n\\x\n\\end{document}\n",
        "",
    ) else {
        return;
    };
    std::fs::write(r.dir.path().join("macros.tex"), "\\newcommand\\x{one}\n").unwrap();
    assert_eq!(r.build().await.status, Status::Success);
    assert!(r.verdict().await);
    r.build().await;
    assert!(r.used_format());

    r.edit(
        "\\begin{document}",
        "\\usepackage{amsmath}\n\\begin{document}",
    );
    let out = r.build().await;
    assert_eq!(out.status, Status::Success);
    assert!(!r.used_format(), "the old format holds the old preamble");
    assert!(r.verdict().await, "a new one is made");
    r.build().await;
    assert!(r.used_format());

    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(r.dir.path().join("macros.tex"), "\\newcommand\\x{two}\n").unwrap();
    let out = r.build().await;
    assert_eq!(out.status, Status::Success);
    assert!(!r.used_format(), "macros.tex changed");
}

#[cfg(unix)]
#[tokio::test]
async fn a_preamble_a_format_cannot_hold_is_never_used() {
    // Map lines are not kept in a format; an object written at once goes missing from the PDF.
    for preamble in [
        "\\pdfmapline{=cmr10 CMR10 <cmr10.pfb}",
        "\\immediate\\pdfobj{<< /Lemmata 1 >>}",
    ] {
        let Some(r) = Real::new(
            &format!(
                "\\documentclass{{article}}\n{preamble}\n\\begin{{document}}\nA\n\\end{{document}}\n"
            ),
            "",
        ) else {
            return;
        };
        assert_eq!(r.build().await.status, Status::Success);
        assert!(!r.verdict().await, "{preamble}");
        let out = r.build().await;
        assert_eq!(out.status, Status::Success);
        assert!(!r.used_format(), "{preamble}");
        assert!(!r.project().outdir_abs().join("fmt/main.fmt").exists());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn draft_and_xelatex_builds_never_use_a_format() {
    let doc = "\\documentclass{article}\n\\begin{document}\nA\n\\end{document}\n";
    let Some(r) = Real::new(doc, "") else {
        return;
    };
    r.build().await;
    assert!(r.verdict().await);
    std::fs::write(r.dir.path().join("lemmata.toml"), "draft = true\n").unwrap();
    let out = r.build().await;
    assert_eq!(out.status, Status::Success);
    assert!(!r.used_format(), "draft");

    if which::which("xelatex").is_err() {
        return;
    }
    let Some(r) = Real::new(doc, "engine = \"xelatex\"\n") else {
        return;
    };
    r.build().await;
    let out = r.build().await;
    assert_eq!(out.status, Status::Success);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!r.used_format());
    assert!(!r.project().outdir_abs().join("fmt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_broken_format_or_preamble_falls_back_cleanly() {
    let Some(r) = Real::new(TITLEPAGE, "") else {
        return;
    };
    r.build().await;
    assert!(r.verdict().await);
    // A format that dies: the build is redone without it, shows no error of its own, and drops it.
    let fmt = r.project().outdir_abs().join("fmt/main.fmt");
    std::fs::write(&fmt, "not a format").unwrap();
    let out = r.build().await;
    assert_eq!(out.status, Status::Success, "{:?}", Real::errors(&out));
    assert!(Real::errors(&out).is_empty(), "{:?}", Real::errors(&out));
    assert!(!r.used_format());
    assert_eq!(
        format::recorded(&r.project(), &r.bin.join("pdflatex")),
        Some(false)
    );

    // A preamble error is reported as without a format.
    r.edit(
        "\\begin{document}",
        "\\usepackage{lemmata-no-such-package}\n\\begin{document}",
    );
    let out = r.build().await;
    assert_eq!(out.status, Status::Failed);
    assert!(!r.used_format());
    assert!(
        out.diagnostics.iter().any(|d| matches!(
            &d.kind,
            lemmata_log::Kind::MissingFile { name } if name.contains("lemmata-no-such-package")
        )),
        "{:?}",
        out.diagnostics
    );
}

#[test]
fn refuse_unsafe_and_pretex_reject_tex_active_main_filenames() {
    // BUG-027: TeX-active chars (`{`, `}`, `%`, `#`, `~`, `\`) in `project.main` must be
    // refused when `draft` or `include_only` is active, and bypassed in `pass_args`/`latexmk_args`.
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let base = Project::open(d.path()).unwrap();

    let mut bad_names = vec![
        "draft} \\typeout{INJECTED} %.tex",
        "report%1.tex",
        "a{b}.tex",
        "a}b.tex",
        "a#1.tex",
        "a~1.tex",
    ];
    #[cfg(not(windows))]
    bad_names.push(r"a\b.tex");

    for name in bad_names {
        let mut p = base.clone();
        p.main = PathBuf::from(name);

        // Without draft/include_only, pretex is empty so `refuse_unsafe` allows it.
        assert!(refuse_unsafe(&p).is_ok(), "non-pretex {name:?}");

        // With draft enabled, `refuse_unsafe` rejects it with a clear diagnostic.
        p.config.draft = true;
        let err = refuse_unsafe(&p).unwrap_err();
        assert!(matches!(err, Error::Refused(_)), "{name:?}: {err}");
        assert!(
            !pass_args(&p, ".lemmata/build", None, false)
                .iter()
                .any(|a| a.contains("\\input{")),
            "pass_args must bypass pretex wrapper for {name:?}"
        );
        assert!(
            !latexmk_args(&p, false)
                .iter()
                .any(|a| a.to_string_lossy().starts_with("-usepretex")),
            "latexmk_args must bypass -usepretex for {name:?}"
        );

        // Same for `include_only`.
        p.config.draft = false;
        p.config.include_only = vec!["chapters/a".into()];
        assert!(
            matches!(refuse_unsafe(&p), Err(Error::Refused(_))),
            "include_only {name:?}"
        );
    }

    // Normal subdir main file with draft/include_only still works.
    let mut ok = base;
    ok.main = PathBuf::from("chapters").join("main.tex");
    ok.config.draft = true;
    assert!(refuse_unsafe(&ok).is_ok());
    assert!(
        pass_args(&ok, ".lemmata/build", None, false)
            .iter()
            .any(|a| a.contains("\\input{chapters/main.tex}"))
    );
}

#[test]
fn outdir_leaves_project_rejects_traversal_through_missing_prefix() {
    // BUG-100: `missing/../../outside` must be rejected even though `missing` does not exist.
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let base = Project::open(d.path()).unwrap();

    for bad in [
        "missing/../../outside",
        "../outside",
        "..",
        ".",
        "./",
        "/tmp/outside",
        "a/../b",
    ] {
        let mut p = base.clone();
        p.config.outdir = bad.into();
        assert!(
            outdir_leaves_project(&p),
            "expected outdir_leaves_project({bad:?}) == true"
        );
        assert!(
            matches!(refuse_unsafe(&p), Err(Error::Refused(_))),
            "expected refuse_unsafe to reject {bad:?}"
        );
    }
}

fn valid_pdf_bytes(tag: &str) -> Vec<u8> {
    let mut out = format!("%PDF-1.4\n% {tag}\n").into_bytes();
    while out.len() < 80 {
        out.push(b'0');
    }
    out.extend_from_slice(b"\n%%EOF\n");
    out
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
async fn bd_3_cancel_preserves_ok_stamp_when_artifacts_intact_and_clears_when_corrupt() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true;
    p.config.fast_preamble = false;
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let mode_file = d.path().join("mode.txt");
    let pdf_fixture = d.path().join("fixture.pdf");
    std::fs::write(&pdf_fixture, valid_pdf_bytes("cancel")).unwrap();
    let pdflatex = tools.join("pdflatex");
    crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nMODE=$(cat '{}')\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\ncase \"$MODE\" in\n  ok)\n    cp '{}' \"$out/main.pdf\"\n    printf '\\\\relax\\n' > \"$out/main.aux\"\n    printf 'ok\\n' > \"$out/main.log\"\n    exit 0\n    ;;\n  sleep-clean)\n    sleep 10\n    exit 0\n    ;;\n  truncate-then-sleep)\n    : > \"$out/main.pdf\"\n    sleep 10\n    exit 0\n    ;;\nesac\n",
                mode_file.display(),
                pdf_fixture.display(),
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

    // 1. Clean build writes OK_STAMP and valid main.pdf + main.aux.
    std::fs::write(&mode_file, "ok").unwrap();
    let (_tx, rx) = oneshot::channel();
    assert_eq!(build(&p, &opts, rx).await.unwrap().status, Status::Success);
    assert!(p.outdir_abs().join(OK_STAMP).is_file());
    assert!(!p.outdir_abs().join(RUNNING_STAMP).exists());
    assert!(cancel_artifacts_intact(&p));

    // 2. Clean cancellation before TeX opens main.pdf preserves OK_STAMP (`BD-3`) and
    // preserves the renamed `.last-good.pdf` (`BD-9`).
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n% e1\n",
    )
    .unwrap();
    std::fs::write(&mode_file, "sleep-clean").unwrap();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _ = tx.send(());
    });
    let o_cancel = build(&p, &opts, rx).await.unwrap();
    assert_eq!(o_cancel.status, Status::Cancelled);
    assert!(
        p.outdir_abs().join(OK_STAMP).is_file(),
        "clean cancel must preserve OK_STAMP"
    );
    assert!(!p.outdir_abs().join(RUNNING_STAMP).exists());
    assert!(
        o_cancel
            .last_good_pdf
            .as_ref()
            .is_some_and(|f| is_valid_pdf(f))
    );
    assert_eq!(o_cancel.pdf_freshness, PdfFreshness::Stale);

    // 3. Cancellation AFTER TeX truncated main.pdf clears OK_STAMP, while `.last-good.pdf` survives.
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n% e2\n",
    )
    .unwrap();
    std::fs::write(&mode_file, "truncate-then-sleep").unwrap();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        let _ = tx.send(());
    });
    let o_trunc = build(&p, &opts, rx).await.unwrap();
    assert_eq!(o_trunc.status, Status::Cancelled);
    assert!(
        !p.outdir_abs().join(OK_STAMP).exists(),
        "corrupt/truncated PDF on cancel must clear OK_STAMP"
    );
    assert!(!p.outdir_abs().join(RUNNING_STAMP).exists());
    assert!(
        o_trunc
            .last_good_pdf
            .as_ref()
            .is_some_and(|f| is_valid_pdf(f))
    );

    // 4. Empty main.aux also causes cancel_artifacts_intact to return false.
    std::fs::write(out_file(&p, "aux"), "").unwrap();
    assert!(!cancel_artifacts_intact(&p));
}

#[cfg(unix)]
#[tokio::test]
async fn bd_4_draft_builds_compile_and_use_draft_format() {
    let doc = "\\documentclass{article}\n\\begin{document}\nDraft hello.\n\\end{document}\n";
    let Some(r) = Real::new(doc, "draft = true\n") else {
        return;
    };
    let first = r.build().await;
    assert_eq!(first.status, Status::Success, "{:?}", Real::errors(&first));
    assert!(r.verdict().await, "draft preamble format should validate");
    let second = r.build().await;
    assert_eq!(
        second.status,
        Status::Success,
        "{:?}",
        Real::errors(&second)
    );
    assert!(
        r.used_format(),
        "warm draft rebuild should use the precompiled draft format"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_profile_names_the_tools_and_the_preamble_state() {
    let doc = "\\documentclass{article}\n\\begin{document}\nTimed.\n\\end{document}\n";
    let Some(r) = Real::new(doc, "") else {
        return;
    };
    let cold = r.build().await;
    assert_eq!(cold.status, Status::Success, "{:?}", Real::errors(&cold));
    assert_eq!(cold.profile.preamble, Some("cold build"));
    assert!(
        !cold.profile.steps.is_empty(),
        "a cold build runs at least one tool"
    );
    assert!(r.verdict().await, "preamble format should validate");
    let warm = r.build().await;
    assert_eq!(warm.profile.preamble, Some("precompiled"));
    assert!(
        warm.profile.steps.iter().all(|(n, _)| n == "pdflatex"),
        "{:?}",
        warm.profile.steps
    );
    let opts = BuildOptions {
        latexmk: &r.latexmk,
        bin_dir: Some(&r.bin),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    let same = build(&r.project(), &opts, rx).await.unwrap();
    assert_eq!(
        same.profile,
        Profile::default(),
        "nothing changed, nothing ran"
    );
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

#[test]
fn a_build_of_some_chapters_is_not_one_of_all() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{book}\n").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    let tree = lemmata_project::tree_with_trust(&p.root, &p.config.outdir, true);
    let all = files_hash_with_tree(&p, &tree);
    p.config.include_only = vec!["chapters/a".into()];
    assert_ne!(files_hash_with_tree(&p, &tree), all);
    p.config.include_only.clear();
    assert_eq!(files_hash_with_tree(&p, &tree), all);
}

#[test]
fn profile_summary_lists_steps_then_preamble() {
    assert_eq!(Profile::default().summary(), None);
    let p = Profile {
        steps: vec![("pdflatex".into(), 900), ("bibtex".into(), 120)],
        preamble: Some("cold build"),
    };
    assert_eq!(
        p.summary().as_deref(),
        Some("pdflatex 0.9 s, bibtex 0.1 s, preamble: cold build")
    );
}

#[test]
fn format_refusal_names_the_reason() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    assert_eq!(format::refusal(&p, false), None);
    assert_eq!(format::refusal(&p, true), Some("MiKTeX"));
    p.config.engine = lemmata_project::Engine::Lualatex;
    assert_eq!(format::refusal(&p, false), Some("only pdfLaTeX"));
    p.config.engine = lemmata_project::Engine::Pdflatex;
    p.config.include_only = vec!["chapters/a".into()];
    assert_eq!(format::refusal(&p, false), Some("chapter filter"));
}

#[test]
fn bd_6_minted_outputdir_injection_traverses_preamble_and_respects_guards() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n\\usepackage{minted}\n\\begin{document}x\\end{document}\n",
    )
    .unwrap();
    let mut p = Project::open(d.path()).unwrap();
    // shell_escape off -> no minted outputdir injection.
    assert!(!pretex(&p).contains("minted"));

    // shell_escape on -> injects outputdir=.lemmata/build.
    p.config.shell_escape = true;
    assert_eq!(
        pretex(&p),
        "\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"
    );

    // Windows-style backslashes in outdir normalize to forward slashes.
    p.config.outdir = ".lemmata\\build".into();
    assert_eq!(
        pretex(&p),
        "\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"
    );

    // Non-ASCII or space-containing outdir is skipped.
    p.config.outdir = "build dir".into();
    assert!(!pretex(&p).contains("minted"));
    p.config.outdir = "café/build".into();
    assert!(!pretex(&p).contains("minted"));
    p.config.outdir = ".lemmata/build".into();

    // \input-ted preamble loading minted -> injects.
    std::fs::write(d.path().join("preamble.tex"), "\\usepackage{minted}\n").unwrap();
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n\\input{preamble}\n\\begin{document}x\\end{document}\n",
    )
    .unwrap();
    assert!(pretex(&p).contains("\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"));

    // \input-ted preamble that already specifies outputdir= -> suppresses injection.
    std::fs::write(
        d.path().join("preamble.tex"),
        "\\usepackage[outputdir=custom]{minted}\n",
    )
    .unwrap();
    assert!(!pretex(&p).contains("minted"));

    // \PassOptionsToPackage{outputdir=...}{minted} in preamble -> suppresses injection.
    std::fs::write(
        d.path().join("preamble.tex"),
        "\\PassOptionsToPackage{outputdir=custom}{minted}\n\\usepackage{minted}\n",
    )
    .unwrap();
    assert!(!pretex(&p).contains("minted"));

    // Local .cls loading \RequirePackage{minted} -> injects.
    std::fs::write(
        d.path().join("mycls.cls"),
        "\\LoadClass{article}\n\\RequirePackage{minted}\n",
    )
    .unwrap();
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{mycls}\n\\begin{document}x\\end{document}\n",
    )
    .unwrap();
    assert!(pretex(&p).contains("\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"));

    // \tcbuselibrary{minted} -> injects.
    std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\tcbuselibrary{skins,minted}\n\\begin{document}x\\end{document}\n",
        )
        .unwrap();
    assert!(pretex(&p).contains("\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"));

    // Commented-out minted -> does not inject.
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n% \\usepackage{minted}\n\\begin{document}x\\end{document}\n",
    )
    .unwrap();
    assert!(!pretex(&p).contains("minted"));
}

#[cfg(unix)]
#[tokio::test]
async fn bd_6_untrusted_shell_escape_emits_info_note_and_clean_removes_minted_dirs_safely() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    std::fs::write(d.path().join("lemmata.toml"), "shell_escape = true\n").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let pdf_fixture = d.path().join("fixture.pdf");
    std::fs::write(&pdf_fixture, valid_pdf_bytes("shell")).unwrap();
    let pdflatex = tools.join("pdflatex");
    crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nprintf 'ok\\n' > \"$out/main.log\"\ncp '{}' \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\n",
                pdf_fixture.display()
            ),
        )
        .unwrap();

    let mut p = Project::open(d.path()).unwrap();
    p.config.fast_preamble = false;
    assert!(!p.trusted);
    assert!(p.config.shell_escape);
    let opts = BuildOptions {
        latexmk: Path::new("/nonexistent/latexmk"),
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    let out = build(&p, &opts, rx).await.unwrap();
    assert_eq!(out.status, Status::Success);
    assert!(
        out.diagnostics.iter().any(
            |d| d.severity == lemmata_log::Severity::Info && d.message.contains("shell escape")
        ),
        "untrusted project with shell_escape=true must report Info diagnostic: {:?}",
        out.diagnostics
    );

    // Cached up-to-date outcome also retains the shell_escape Info diagnostic (`BUG-046`).
    let (_tx, rx) = oneshot::channel();
    let cached = build(&p, &opts, rx).await.unwrap();
    assert_eq!(cached.status, Status::Success);
    assert!(
        cached.diagnostics.iter().any(
            |d| d.severity == lemmata_log::Severity::Info && d.message.contains("shell escape")
        ),
        "{:?}",
        cached.diagnostics
    );

    // clean() removes real `_minted-*` dirs without following symlinks outside outdir.
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("keep.txt");
    std::fs::write(&victim, "precious").unwrap();
    let minted_real = p.outdir_abs().join("_minted-main/sub");
    std::fs::create_dir_all(&minted_real).unwrap();
    std::fs::write(minted_real.join("snippet.pygtex"), "code").unwrap();
    let minted_link = p.outdir_abs().join("_minted-evil");
    std::os::unix::fs::symlink(outside.path(), &minted_link).unwrap();

    clean(&p).unwrap();
    assert!(!p.outdir_abs().join("_minted-main").exists());
    assert!(
        victim.is_file(),
        "symlink target outside outdir must survive"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bd_6_and_bd_7_tex_env_vars_reach_engine_and_fls_inputs_filter_stray_parens() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let env_dump = d.path().join("env.txt");
    let pdflatex = tools.join("pdflatex");
    crate::test_support::write_exe(&(pdflatex),
            format!(
                "#!/bin/sh\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nprintf 'OUT=%s\\nMPL=%s\\nEL=%s\\nHEL=%s\\n' \"$TEXMF_OUTPUT_DIRECTORY\" \"$max_print_line\" \"$error_line\" \"$half_error_line\" > '{}'\nprintf 'ok\\n' > \"$out/main.log\"\nprintf 'pdf' > \"$out/main.pdf\"\n",
                env_dump.display(),
            ),
        )
        .unwrap();

    let p = Project::open(d.path()).unwrap();
    let opts = BuildOptions {
        latexmk: Path::new("/nonexistent/latexmk"),
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    let _ = build(&p, &opts, rx).await.unwrap();
    let dumped = std::fs::read_to_string(&env_dump).unwrap();
    assert!(dumped.contains("OUT=.lemmata/build\n"), "{dumped}");
    assert!(dumped.contains("MPL=10000\n"), "{dumped}");
    assert!(dumped.contains("EL=254\n"), "{dumped}");
    assert!(dumped.contains("HEL=230\n"), "{dumped}");

    // .fls INPUT validation stops stray parens in logs from hijacking FileStack attribution.
    std::fs::write(
        out_file(&p, "fls"),
        format!("PWD {}\nINPUT ./main.tex\n", p.root.display()),
    )
    .unwrap();
    let log = "(./main.tex\n(./fake-paren-not-in-fls.tex\n! Undefined control sequence.\nl.7 \\bogus\n)\n";
    std::fs::write(p.log_path(), log).unwrap();
    let diags = read_log(&p);
    let err = diags
        .iter()
        .find(|d| d.kind == lemmata_log::Kind::UndefinedControlSequence)
        .unwrap();
    assert_eq!(
        err.file.as_deref().map(|f| f.trim_start_matches("./")),
        Some("main.tex"),
        "{diags:?}"
    );
}

#[test]
fn bd_8_missing_package_suggests_similar_typos_and_preserves_exact_pkgmap_fixes() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true;
    std::fs::create_dir_all(p.outdir_abs()).unwrap();

    let mut diags = vec![
        Diagnostic {
            severity: lemmata_log::Severity::Error,
            kind: lemmata_log::Kind::MissingFile {
                name: "Amsmath.sty".into(),
            },
            file: Some("main.tex".into()),
            line: Some(2),
            message: "File `Amsmath.sty' not found.".into(),
            hint: None,
            fix: None,
            secondary: false,
        },
        Diagnostic {
            severity: lemmata_log::Severity::Error,
            kind: lemmata_log::Kind::MissingFile {
                name: "graphix.sty".into(),
            },
            file: Some("main.tex".into()),
            line: Some(3),
            message: "File `graphix.sty' not found.".into(),
            hint: None,
            fix: None,
            secondary: false,
        },
        Diagnostic {
            severity: lemmata_log::Severity::Error,
            kind: lemmata_log::Kind::MissingFile {
                name: "amsmath.sty".into(),
            },
            file: Some("main.tex".into()),
            line: Some(4),
            message: "File `amsmath.sty' not found.".into(),
            hint: None,
            fix: None,
            secondary: false,
        },
    ];
    finalize_diagnostics(
        &p,
        &mut diags,
        Some(lemmata_pkgmap::Installer::Tlmgr { sudo: false }),
        false,
        false,
    );

    assert!(
        diags[0].hint.as_deref().unwrap().contains("Did you mean")
            && diags[0].hint.as_deref().unwrap().contains("amsmath.sty"),
        "{:?}",
        diags[0]
    );
    assert!(
        diags[1].hint.as_deref().unwrap().contains("Did you mean")
            && diags[1].hint.as_deref().unwrap().contains("graphicx.sty"),
        "{:?}",
        diags[1]
    );
    assert!(
        diags[2]
            .fix
            .as_ref()
            .and_then(|f| f.command.as_deref())
            .is_some_and(|c| c.contains("tlmgr install")),
        "{:?}",
        diags[2]
    );
}

#[test]
fn bd_9_is_valid_pdf_edge_cases() {
    let d = tempfile::tempdir().unwrap();
    assert!(!is_valid_pdf(&d.path().join("missing.pdf")));
    assert!(!is_valid_pdf(d.path()));

    // Too short (< 64 bytes).
    let short = d.path().join("short.pdf");
    std::fs::write(&short, b"%PDF-1.4\n%%EOF\n").unwrap();
    assert!(!is_valid_pdf(&short));

    // Missing %PDF- header.
    let bad_hdr = d.path().join("bad_hdr.pdf");
    std::fs::write(&bad_hdr, format!("XXXX-1.4\n{}\n%%EOF\n", "0".repeat(80))).unwrap();
    assert!(!is_valid_pdf(&bad_hdr));

    // Missing %%EOF marker.
    let no_eof = d.path().join("no_eof.pdf");
    std::fs::write(&no_eof, format!("%PDF-1.4\n{}\n", "0".repeat(80))).unwrap();
    assert!(!is_valid_pdf(&no_eof));

    // %%EOF outside the final 1024 bytes.
    let early_eof = d.path().join("early_eof.pdf");
    std::fs::write(
        &early_eof,
        format!("%PDF-1.4\n%%EOF\n{}\n", "x".repeat(1200)),
    )
    .unwrap();
    assert!(!is_valid_pdf(&early_eof));

    // Valid 64+ byte PDF with %PDF- and %%EOF in tail 1024 bytes.
    let valid = d.path().join("valid.pdf");
    std::fs::write(&valid, valid_pdf_bytes("ok")).unwrap();
    assert!(is_valid_pdf(&valid));
}

#[cfg(unix)]
#[tokio::test]
async fn bd_9_stem_keyed_last_good_paths_and_survival_across_truncation() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    std::fs::write(d.path().join("slides.tex"), "\\documentclass{beamer}\n").unwrap();

    let mut p_main = Project::open(d.path()).unwrap();
    p_main.trusted = true;
    let mut p_slides = p_main.clone();
    p_slides.main = PathBuf::from("slides.tex");
    assert_eq!(
        last_good_pdf_path(&p_main).file_name().unwrap(),
        "main.last-good.pdf"
    );
    assert_eq!(
        last_good_synctex_path(&p_main).file_name().unwrap(),
        "main.last-good.synctex.gz"
    );
    assert_eq!(
        last_good_pdf_path(&p_slides).file_name().unwrap(),
        "slides.last-good.pdf"
    );
    assert_ne!(last_good_pdf_path(&p_main), last_good_pdf_path(&p_slides));

    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let mode_file = d.path().join("mode.txt");
    let good_pdf = valid_pdf_bytes("good-v1");
    let partial_pdf = valid_pdf_bytes("partial-v2");
    let good_path = d.path().join("fixture-good.pdf");
    let partial_path = d.path().join("fixture-partial.pdf");
    std::fs::write(&good_path, &good_pdf).unwrap();
    std::fs::write(&partial_path, &partial_pdf).unwrap();

    let script = |name: &str| {
        let p = tools.join(name);
        crate::test_support::write_exe(&(p),
                format!(
                    "#!/bin/sh\nMODE=$(cat '{}')\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; -outdir=*) out=${{a#-outdir=}};; esac; done\ncase \"$MODE\" in\n  good)\n    cp '{}' \"$out/main.pdf\"\n    printf 'synctex-v1' > \"$out/main.synctex.gz\"\n    printf '\\\\relax\\n' > \"$out/main.aux\"\n    printf 'ok\\n' > \"$out/main.log\"\n    exit 0\n    ;;\n  truncate-fail)\n    : > \"$out/main.pdf\"\n    printf '! Undefined control sequence.\\nl.1 \\\\boom\\n' > \"$out/main.log\"\n    exit 1\n    ;;\n  partial-fail)\n    cp '{}' \"$out/main.pdf\"\n    printf '! Undefined control sequence.\\nl.1 \\\\boom\\n' > \"$out/main.log\"\n    exit 1\n    ;;\nesac\n",
                    mode_file.display(),
                    good_path.display(),
                    partial_path.display(),
                ),
            )
            .unwrap();
        p
    };
    let latexmk = script("latexmk");
    script("pdflatex");
    let opts = BuildOptions {
        latexmk: &latexmk,
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };

    // 1. First latexmk build succeeds: Fresh + `.last-good.*` copied cleanly (never hard-linked!).
    std::fs::write(&mode_file, "good").unwrap();
    let (_tx, rx) = oneshot::channel();
    let o1 = build(&p_main, &opts, rx).await.unwrap();
    assert_eq!(o1.status, Status::Success);
    assert_eq!(o1.pdf_freshness, PdfFreshness::Fresh);
    assert_eq!(o1.pdf.as_deref(), Some(p_main.pdf_path().as_path()));
    assert_eq!(
        std::fs::read(last_good_pdf_path(&p_main)).unwrap(),
        good_pdf
    );
    assert_eq!(
        std::fs::read(last_good_synctex_path(&p_main)).unwrap(),
        b"synctex-v1"
    );
    // Verify distinct inodes (never hard_link).
    {
        use std::os::unix::fs::MetadataExt;
        let m_primary = std::fs::metadata(p_main.pdf_path()).unwrap();
        let m_backup = std::fs::metadata(last_good_pdf_path(&p_main)).unwrap();
        assert_ne!(m_primary.ino(), m_backup.ino());
    }

    // 2. Warm direct_build (then latexmk fallback) fails and truncates main.pdf (`O_TRUNC`).
    // `.last-good.pdf` and `.last-good.synctex.gz` MUST survive with exact v1 bytes!
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n% broken\n",
    )
    .unwrap();
    std::fs::write(&mode_file, "truncate-fail").unwrap();
    let (_tx, rx) = oneshot::channel();
    let o2 = build(&p_main, &opts, rx).await.unwrap();
    assert_eq!(o2.status, Status::Failed);
    assert!(o2.pdf.is_none());
    assert_eq!(o2.pdf_freshness, PdfFreshness::Stale);
    assert_eq!(
        o2.last_good_pdf.as_deref(),
        Some(last_good_pdf_path(&p_main).as_path())
    );
    assert_eq!(
        o2.display_pdf(),
        Some(last_good_pdf_path(&p_main).as_path())
    );
    assert_eq!(
        std::fs::read(last_good_pdf_path(&p_main)).unwrap(),
        good_pdf
    );
    assert_eq!(usable_pdf(&p_main), Some(last_good_pdf_path(&p_main)));
    assert_eq!(
        usable_synctex(&p_main),
        Some(last_good_synctex_path(&p_main))
    );

    // 3. Failing build with a valid partial PDF reports PartialWithErrors and does NOT
    // overwrite `.last-good.pdf` with the broken partial PDF!
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n% partial\n",
    )
    .unwrap();
    std::fs::write(&mode_file, "partial-fail").unwrap();
    let (_tx, rx) = oneshot::channel();
    let o3 = build(&p_main, &opts, rx).await.unwrap();
    assert_eq!(o3.status, Status::Failed);
    assert_eq!(o3.pdf.as_deref(), Some(p_main.pdf_path().as_path()));
    assert_eq!(o3.pdf_freshness, PdfFreshness::PartialWithErrors);
    assert_eq!(
        std::fs::read(last_good_pdf_path(&p_main)).unwrap(),
        good_pdf,
        "partial PDF must never clobber .last-good.pdf"
    );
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
async fn bd_4_draft_format_validates_with_graphicx_includegraphics() {
    // Real TeX Live: draft format with graphicx + includegraphics validates byte-for-byte.
    let png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let doc = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\nHi \\includegraphics[width=2cm]{fig.png}\n\\end{document}\n";
    let Some(r) = Real::new(doc, "draft = true\n") else {
        return;
    };
    std::fs::write(r.project().root.join("fig.png"), png).unwrap();
    let first = r.build().await;
    assert_eq!(first.status, Status::Success, "{:?}", Real::errors(&first));
    assert!(
        r.verdict().await,
        "draft preamble format with graphicx must validate byte-for-byte"
    );
    let second = r.build().await;
    assert_eq!(
        second.status,
        Status::Success,
        "{:?}",
        Real::errors(&second)
    );
    assert!(
        r.used_format(),
        "warm draft rebuild should use draft format"
    );
}

#[test]
fn bd_6_minted_tcolorbox_tex_active_main_and_windows_outdir_stripping() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\usepackage[most,minted]{tcolorbox}\n\\begin{document}\nx\n\\end{document}\n",
        )
        .unwrap();
    let mut p = Project::open(d.path()).unwrap();
    p.trusted = true;
    p.config.shell_escape = true;
    assert_eq!(
        pretex(&p),
        "\\PassOptionsToPackage{outputdir=.lemmata/build}{minted}"
    );

    // Main file with TeX-active `#` and minted loaded (without draft/include_only) must skip
    // pretex injection rather than refusing the build with a bogus draft/include_only error.
    std::fs::write(
        d.path().join("paper#1.tex"),
        "\\documentclass{article}\n\\usepackage{minted}\n\\begin{document}\nx\n\\end{document}\n",
    )
    .unwrap();
    p.main = PathBuf::from("paper#1.tex");
    assert!(pretex(&p).is_empty());
    assert!(refuse_unsafe(&p).is_ok());

    // Windows backslash outdir paths are stripped from diagnostics by finalize_diagnostics.
    let mut diags = vec![Diagnostic {
        severity: lemmata_log::Severity::Warning,
        kind: lemmata_log::Kind::Other,
        file: Some(r".\.lemmata\build\main.aux".into()),
        line: Some(4),
        message: "Some warning".into(),
        hint: None,
        fix: None,
        secondary: false,
    }];
    finalize_diagnostics(&p, &mut diags, None, false, false);
    assert_eq!(diags[0].file, None);
    assert_eq!(diags[0].line, None);
}

#[test]
fn bd_7_fls_inputs_ignores_tectonic_and_stale_fls() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();
    let fls = out_file(&p, "fls");
    std::fs::write(
        &fls,
        format!(
            "PWD {}\nINPUT ./main.tex\nINPUT ./chapters/ch1.tex\n",
            p.root.display()
        ),
    )
    .unwrap();
    let known = fls_inputs(&p).unwrap();
    assert!(known.contains("./chapters/ch1.tex"));
    let abs_ch1 = format!(
        "{}/chapters/ch1.tex",
        p.root
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
    );
    assert!(known.contains(&abs_ch1));

    // Stale `.fls` older than `since` (beyond MTIME_SLACK) is ignored.
    let old = SystemTime::now() - Duration::from_secs(60);
    let _ = std::fs::File::options()
        .write(true)
        .open(&fls)
        .and_then(|f| f.set_modified(old));
    assert!(fls_inputs_since(&p, Some(SystemTime::now())).is_none());

    // Tectonic never reads leftover `.fls` files from other engines.
    p.config.engine = lemmata_project::Engine::Tectonic;
    assert!(fls_inputs(&p).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn bd_9_display_pdf_cached_symlink_safety_and_timeout_limit_message() {
    use std::os::unix::fs::symlink;
    let d = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim.txt");
    std::fs::write(&victim, "DO-NOT-OVERWRITE").unwrap();

    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let mut p = Project::open(d.path()).unwrap();
    std::fs::create_dir_all(p.outdir_abs()).unwrap();

    // 1. Outcome::display_pdf() on cached Fresh (pdf: None) never returns stale last_good_pdf.
    let cached = Outcome {
        status: Status::Success,
        duration_ms: 1,
        pdf: None,
        pdf_freshness: PdfFreshness::Fresh,
        last_good_pdf: Some(last_good_pdf_path(&p)),
        last_good_synctex: None,
        diagnostics: Vec::new(),
        latexmk_failed: false,
        profile: Default::default(),
    };
    assert_eq!(cached.display_pdf(), None);

    // 2. usable_synctex returns None when primary PDF is invalid and last-good PDF is absent,
    // even if an orphaned `.last-good.synctex.gz` exists.
    std::fs::write(p.pdf_path(), "trunc").unwrap();
    std::fs::write(last_good_synctex_path(&p), "orphan").unwrap();
    assert_eq!(usable_synctex(&p), None);
    let _ = std::fs::remove_file(last_good_synctex_path(&p));

    // 3. Planted symlinks for `.last-good.pdf` and `.lemmata-running` are unlinked and never
    // overwrite external targets!
    std::fs::write(p.pdf_path(), valid_pdf_bytes("safe")).unwrap();
    symlink(&victim, last_good_pdf_path(&p)).unwrap();
    preserve_last_good_copy(&p);
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "DO-NOT-OVERWRITE"
    );
    assert!(is_valid_pdf(&last_good_pdf_path(&p)));
    assert!(
        !last_good_pdf_path(&p)
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );

    symlink(&victim, p.outdir_abs().join(RUNNING_STAMP)).unwrap();
    let guard = RunningGuard::enter(&p);
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "DO-NOT-OVERWRITE"
    );
    guard.finish_success();

    // 4. Timeout message reports effective `limit.as_secs()`, not raw `timeout_secs` (0).
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let slow = tools.join("pdflatex");
    crate::test_support::write_exe(&(slow), "#!/bin/sh\nsleep 10\n").unwrap();
    p.trusted = false;
    p.config.timeout_secs = 1;
    let opts = BuildOptions {
        latexmk: Path::new("/nonexistent/latexmk"),
        bin_dir: Some(&tools),
        installer: None,
        miktex: false,
        perl_dir: None,
    };
    let (_tx, rx) = oneshot::channel();
    let out = build(&p, &opts, rx).await.unwrap();
    assert_eq!(out.status, Status::Timeout);
    assert!(
        out.diagnostics[0].message.contains("1 seconds"),
        "{:?}",
        out.diagnostics[0]
    );
}

/// BD-9: clean v1 -> `PartialWithErrors` v2 -> fatal non-truncating Build 3 (both within
/// `MTIME_SLACK` < 2 s AND after > 2 s) must return `PdfFreshness::Stale`, and `usable_pdf()` /
/// `usable_synctex()` must resolve to clean v1 (`main.last-good.*`), NEVER broken v2. Also
/// verifies `is_valid_pdf` on `Status::Success`, `direct_build` `.last-good.*` protection, and
/// `clean()` preservation of `.last-good.pdf`.
#[cfg(unix)]
#[tokio::test]
async fn bd_9_partial_with_errors_then_fatal_non_truncating_falls_back_to_last_good() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let tools = d.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();

    let mode_file = d.path().join("mode.txt");
    let v1_bytes = valid_pdf_bytes("clean-v1");
    let v2_bytes = valid_pdf_bytes("partial-broken-v2");
    let v1_fixture = d.path().join("v1.pdf");
    let v2_fixture = d.path().join("v2.pdf");
    std::fs::write(&v1_fixture, &v1_bytes).unwrap();
    std::fs::write(&v2_fixture, &v2_bytes).unwrap();

    let script_body = format!(
        "#!/bin/sh\nMODE=$(cat '{}')\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; -outdir=*) out=${{a#-outdir=}};; esac; done\ncase \"$MODE\" in\n  good)\n    cp '{}' \"$out/main.pdf\"\n    printf 'synctex-v1' > \"$out/main.synctex.gz\"\n    printf '\\\\relax\\n' > \"$out/main.aux\"\n    printf 'ok\\n' > \"$out/main.log\"\n    exit 0\n    ;;\n  partial)\n    cp '{}' \"$out/main.pdf\"\n    printf 'synctex-v2-broken' > \"$out/main.synctex.gz\"\n    printf '! Undefined control sequence.\\nl.2 \\\\oops\\n' > \"$out/main.log\"\n    exit 1\n    ;;\n  fatal-no-touch)\n    printf '! Emergency stop.\\n' > \"$out/main.log\"\n    exit 1\n    ;;\n  short-ok)\n    printf '%%PDF-1.4\\n' > \"$out/main.pdf\"\n    printf 'ok\\n' > \"$out/main.log\"\n    exit 0\n    ;;\nesac\n",
        mode_file.display(),
        v1_fixture.display(),
        v2_fixture.display(),
    );
    for name in ["latexmk", "pdflatex"] {
        let p_tool = tools.join(name);
        crate::test_support::write_exe(&(p_tool), &script_body).unwrap();
    }

    // Exercise BOTH direct_build (untrusted / no latexmk) AND latexmk paths.
    for (label, trusted, use_latexmk) in [("direct_build", false, false), ("latexmk", true, true)] {
        let sub = tempfile::tempdir().unwrap();
        std::fs::write(sub.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let mut p = Project::open(sub.path()).unwrap();
        p.trusted = trusted;
        p.config.fast_preamble = false;
        let latexmk_path = if use_latexmk {
            tools.join("latexmk")
        } else {
            PathBuf::from("/nonexistent/latexmk")
        };
        let opts = BuildOptions {
            latexmk: &latexmk_path,
            bin_dir: Some(&tools),
            installer: None,
            miktex: false,
            perl_dir: None,
        };

        // 1. Clean v1 succeeds -> Fresh + `.last-good.*` protected cleanly.
        std::fs::write(&mode_file, "good").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o1 = build_with(&p, &opts, rx, false, true).await.unwrap();
        assert_eq!(o1.status, Status::Success, "{label}");
        assert_eq!(o1.pdf_freshness, PdfFreshness::Fresh, "{label}");
        assert_eq!(
            std::fs::read(last_good_pdf_path(&p)).unwrap(),
            v1_bytes,
            "{label}: clean build must populate .last-good.pdf"
        );
        assert_eq!(
            std::fs::read(last_good_synctex_path(&p)).unwrap(),
            b"synctex-v1",
            "{label}: clean build must populate .last-good.synctex.gz"
        );

        // 2. PartialWithErrors v2 writes broken PDF v2 + broken synctex v2 while preserving v1.
        std::fs::write(&mode_file, "partial").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o2 = build_with(&p, &opts, rx, false, true).await.unwrap();
        assert_eq!(o2.status, Status::Failed, "{label}");
        assert_eq!(o2.pdf_freshness, PdfFreshness::PartialWithErrors, "{label}");
        assert_eq!(o2.pdf.as_deref(), Some(p.pdf_path().as_path()), "{label}");
        assert_eq!(std::fs::read(last_good_pdf_path(&p)).unwrap(), v1_bytes);

        // 3a. Fatal non-truncating Build 3 IMMEDIATELY (within 2 s MTIME_SLACK): must NOT
        // falsely report PartialWithErrors and usable_pdf()/usable_synctex() MUST return v1!
        std::fs::write(&mode_file, "fatal-no-touch").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o3_fast = build_with(&p, &opts, rx, false, true).await.unwrap();
        assert_eq!(o3_fast.status, Status::Failed, "{label} (<2s)");
        assert_eq!(
            o3_fast.pdf_freshness,
            PdfFreshness::Stale,
            "{label} (<2s): must not falsely report PartialWithErrors"
        );
        assert!(o3_fast.pdf.is_none(), "{label} (<2s)");
        assert_eq!(
            usable_pdf(&p),
            Some(last_good_pdf_path(&p)),
            "{label} (<2s): usable_pdf must return v1 last-good"
        );
        assert_eq!(
            std::fs::read(usable_pdf(&p).unwrap()).unwrap(),
            v1_bytes,
            "{label} (<2s): usable_pdf bytes must be v1, never broken v2"
        );
        assert_eq!(
            usable_synctex(&p),
            Some(last_good_synctex_path(&p)),
            "{label} (<2s): usable_synctex must return v1 last-good"
        );
        assert_eq!(
            std::fs::read(usable_synctex(&p).unwrap()).unwrap(),
            b"synctex-v1"
        );

        // 3b. Repeat PartialWithErrors v2, backdate v2's mtime beyond MTIME_SLACK (> 2 s),
        // then run fatal non-truncating Build 3: must STILL return Stale + v1 (never v2!).
        std::fs::write(&mode_file, "partial").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o2b = build_with(&p, &opts, rx, false, true).await.unwrap();
        assert_eq!(
            o2b.pdf_freshness,
            PdfFreshness::PartialWithErrors,
            "{label}"
        );
        let old = SystemTime::now() - Duration::from_secs(10);
        std::fs::File::options()
            .write(true)
            .open(p.pdf_path())
            .unwrap()
            .set_modified(old)
            .unwrap();

        std::fs::write(&mode_file, "fatal-no-touch").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o3_old = build_with(&p, &opts, rx, false, true).await.unwrap();
        assert_eq!(o3_old.status, Status::Failed, "{label} (>2s)");
        assert_eq!(o3_old.pdf_freshness, PdfFreshness::Stale, "{label} (>2s)");
        assert!(o3_old.pdf.is_none(), "{label} (>2s)");
        assert_eq!(
            usable_pdf(&p),
            Some(last_good_pdf_path(&p)),
            "{label} (>2s)"
        );
        assert_eq!(
            std::fs::read(usable_pdf(&p).unwrap()).unwrap(),
            v1_bytes,
            "{label} (>2s): usable_pdf must return v1, never broken v2"
        );

        // 4. Status::Success with an invalid (< 64-byte) PDF must NOT report Fresh or clobber v1.
        std::fs::write(&mode_file, "short-ok").unwrap();
        let (_tx, rx) = oneshot::channel();
        let o4 = build_with(&p, &opts, rx, false, true).await.unwrap();
        assert_eq!(o4.pdf_freshness, PdfFreshness::Stale, "{label} (short-ok)");
        assert!(o4.pdf.is_none(), "{label} (short-ok)");
        assert_eq!(
            std::fs::read(usable_pdf(&p).unwrap()).unwrap(),
            v1_bytes,
            "{label} (short-ok): invalid PDF on exit 0 must not overwrite v1"
        );

        // 5. After `clean()` removes OK_STAMP, `.last-good.pdf` remains valid even if `.last-good`
        // was missing before `clean()`.
        std::fs::write(&mode_file, "good").unwrap();
        let (_tx, rx) = oneshot::channel();
        assert_eq!(
            build_with(&p, &opts, rx, false, true)
                .await
                .unwrap()
                .pdf_freshness,
            PdfFreshness::Fresh
        );
        let _ = std::fs::remove_file(last_good_pdf_path(&p));
        clean(&p).unwrap();
        assert_eq!(
            std::fs::read(last_good_pdf_path(&p)).unwrap(),
            v1_bytes,
            "{label}: clean() must preserve clean PDF in .last-good.pdf before dropping OK_STAMP"
        );
    }
}

#[test]
fn stable_hasher_and_persisted_fingerprints_are_deterministic_sha256() {
    // Known SHA-256 of empty stream confirms deterministic hashing independent of Rust stdlib (`BUG-193`).
    assert_eq!(
        StableHasher::new().finish_hex(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    // Domain separation: ("a", "bc") != ("ab", "c").
    let mut h1 = StableHasher::new();
    h1.update_str("a");
    h1.update_str("bc");
    let mut h2 = StableHasher::new();
    h2.update_str("ab");
    h2.update_str("c");
    assert_ne!(h1.finish_hex(), h2.finish_hex());

    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
    let p = Project::open(d.path()).unwrap();
    let fh = files_hash(&p);
    assert_eq!(fh.len(), 64);
    assert!(fh.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(fh, files_hash(&p));

    let outdir = p.outdir_abs();
    std::fs::create_dir_all(&outdir).unwrap();
    std::fs::write(outdir.join("main.aux"), "\\citation{a}\n\\bibdata{refs}\n").unwrap();
    let fp = bib_fingerprint(&p, false).unwrap();
    let hex = fp.strip_prefix("bibtex:").unwrap();
    assert_eq!(hex.len(), 64);
    assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(fp, bib_fingerprint(&p, false).unwrap());
}

#[cfg(unix)]
#[test]
fn read_capped_and_read_tail_reject_non_regular_files_without_blocking() {
    let d = tempfile::tempdir().unwrap();
    let sub = d.path().join("dir");
    std::fs::create_dir(&sub).unwrap();
    assert!(read_capped(&sub, 1024).is_empty());
    assert!(read_tail(&sub, 1024).is_empty());

    let zero = d.path().join("zero");
    std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
    assert!(read_capped(&zero, 1024).is_empty());
    assert!(read_tail(&zero, 1024).is_empty());

    let fifo = d.path().join("pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    assert!(read_capped(&fifo, 1024).is_empty());
    assert!(read_tail(&fifo, 1024).is_empty());
}

/// A tool the build runs must never write to the process's own stdout/stderr: the CLI's
/// `--json` output and the app's logs share them, so a chatty TeX would corrupt both.
/// The build runs in a child of this test binary, so its inherited descriptors are
/// observable from here.
#[cfg(unix)]
#[test]
fn build_tool_output_never_reaches_the_parents_stdout() {
    const MARKER: &str = "LEMMATA-TOOL-OUTPUT-LEAK";
    const CHILD: &str = "LEMMATA_STDOUT_LEAK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "build::tests::build_tool_output_never_reaches_the_parents_stdout",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "the child build failed:\n{stderr}");
        // Guard against the filter matching nothing, which would make this vacuous.
        assert!(
            stdout.contains("1 passed"),
            "the child ran no test:\n{stdout}"
        );
        assert!(
            !stdout.contains(MARKER),
            "the tool's stdout leaked into ours:\n{stdout}"
        );
        assert!(
            !stderr.contains(MARKER),
            "the tool's stderr leaked into ours:\n{stderr}"
        );
        return;
    }
    // Child: an engine that is loud on both streams but still builds cleanly.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
            let tools = d.path().join("tools");
            std::fs::create_dir_all(&tools).unwrap();
            crate::test_support::write_exe(
                &tools.join("pdflatex"),
                format!(
                    "#!/bin/sh\necho {MARKER}\necho {MARKER} >&2\nout=.lemmata/build\nfor a in \"$@\"; do case $a in -output-directory=*) out=${{a#-output-directory=}};; esac; done\nprintf 'ok\\n' > \"$out/main.log\"\nprintf 'pdf' > \"$out/main.pdf\"\nprintf '\\\\relax\\n' > \"$out/main.aux\"\n"
                ),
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
            let (_tx, mut rx) = oneshot::channel();
            let out = direct_build(
                &p,
                &opts,
                Duration::from_secs(30),
                &mut rx,
                None,
                false,
                &[],
                false,
            )
            .await
            .unwrap();
            assert_eq!(out.status, Status::Success);
        });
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
