//! The direct (latexmk-free) engine path, precompiled formats and preambles, and build profiles.

use super::*;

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
