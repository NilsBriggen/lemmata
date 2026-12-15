//! Build folder contents: clean, last-good PDFs and SyncTeX, diagnostics and bounded reads.

use super::*;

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
        // The libtest name of this test: its module path without the crate's name.
        let name = format!(
            "{}::build_tool_output_never_reaches_the_parents_stdout",
            module_path!().split_once("::").unwrap().1
        );
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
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
