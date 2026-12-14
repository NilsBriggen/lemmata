//! Argument planning, build limits and the guards that keep unusual or hostile project files from reaching a shell.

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
