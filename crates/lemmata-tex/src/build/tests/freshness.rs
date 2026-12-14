//! Whether a built PDF is still current: stamps, digests, timestamps and cancelled builds.

use super::*;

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
