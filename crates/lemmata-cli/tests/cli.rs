//! Runs the `lemmata` binary on the article fixture.

use lemmata_project::Project;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/article")
}

fn lemmata(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lemmata"))
        .args(args)
        .output()
        .expect("runs the lemmata binary")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&o.stdout)))
}

fn tool_runs(name: &str) -> bool {
    Command::new(name).arg("--version").output().is_ok()
}

/// Builds need latexmk, pdflatex and biber (the fixture uses biblatex).
fn can_build() -> bool {
    let ready = lemmata_tex::detect(&[]).tool("latexmk").is_some()
        && tool_runs("pdflatex")
        && tool_runs("biber");
    if !ready {
        assert!(
            std::env::var_os("LEMMATA_REQUIRE_TEX").is_none(),
            "LEMMATA_REQUIRE_TEX is set, but latexmk, pdflatex or biber is missing"
        );
        eprintln!("skipping: needs latexmk, pdflatex and biber");
    }
    ready
}

/// A writable copy of the fixture: builds write into the project folder.
fn article_copy() -> crate::test_support::TempDir {
    let dir = crate::test_support::tempdir().unwrap();
    copy_dir(&fixture(), dir.path());
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            fs::copy(e.path(), dest).unwrap();
        }
    }
}

fn arg(dir: &Path) -> &str {
    dir.to_str().unwrap()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn help_lists_every_command() {
    let o = lemmata(&["--help"]);
    assert!(o.status.success());
    let text = stdout(&o);
    for c in [
        "build",
        "watch",
        "lint",
        "preflight",
        "wordcount",
        "bib",
        "export",
        "outline",
        "doctor",
    ] {
        assert!(text.contains(c), "--help doesn't mention {c}");
    }
}

#[test]
fn a_missing_folder_is_an_error() {
    let o = lemmata(&["wordcount", "/nonexistent/lemmata-test-folder"]);
    assert_eq!(code(&o), 1);
    assert!(String::from_utf8_lossy(&o.stderr).contains("opening"));
}

#[test]
fn wordcount_matches_the_app_count() {
    let dir = fixture();
    let o = lemmata(&["wordcount", arg(&dir), "--json"]);
    assert_eq!(code(&o), 0);
    let v = json(&o);
    let expected = lemmata_project::extras::counts(&Project::open(&dir).unwrap());
    assert_eq!(
        v["total_words"].as_u64(),
        Some(u64::from(expected.total_words))
    );
    let per_file: u64 = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["words"].as_u64().unwrap())
        .sum();
    assert_eq!(per_file, u64::from(expected.total_words));
    assert!(v["files"].to_string().contains("chapters/method.tex"));

    let plain = lemmata(&["wordcount", arg(&dir)]);
    assert!(stdout(&plain).contains("words in total"));
}

#[test]
fn outline_gives_headings_with_their_lines() {
    let dir = fixture();
    let o = lemmata(&["outline", arg(&dir), "--json"]);
    assert_eq!(code(&o), 0);
    let v = json(&o);
    let h = &v["headings"][0];
    assert_eq!(h["title"], "Method");
    assert_eq!(h["level"], 2);
    assert_eq!(h["file"], "chapters/method.tex");
    assert_eq!(h["line"], 1);

    let plain = stdout(&lemmata(&["outline", arg(&dir)]));
    assert!(plain.contains("chapters/method.tex:1:"), "{plain}");
    assert!(plain.contains("Method ("), "{plain}");
}

#[test]
fn bib_lists_entries_and_missing_keys() {
    let dir = fixture();
    let listed = lemmata(&["bib", arg(&dir)]);
    assert_eq!(code(&listed), 0);
    assert!(stdout(&listed).contains("schulman2017ppo"));

    let missing = lemmata(&["bib", arg(&dir), "--missing", "--json"]);
    assert_eq!(code(&missing), 1, "a cited key is in no .bib file");
    assert_eq!(json(&missing), json!(["nobody2020"]));
}

#[test]
fn bib_counts_a_hand_written_bibliography_as_defined() {
    let d = article_copy();
    let method = d.path().join("chapters/method.tex");
    let mut text = fs::read_to_string(&method).unwrap();
    text.push_str("\\begin{thebibliography}{9}\n\\bibitem[Nobody(2020)]{nobody2020} A.\n\\end{thebibliography}\n");
    fs::write(&method, text).unwrap();

    let o = lemmata(&["bib", arg(d.path()), "--missing", "--json"]);
    assert_eq!(code(&o), 0, "{}", stdout(&o));
    assert_eq!(json(&o), json!([]));
}

#[test]
fn bib_unused_lists_entries_nothing_cites() {
    let d = article_copy();
    let mut bib = fs::read_to_string(d.path().join("refs.bib")).unwrap();
    bib.push_str("\n@book{unusedbook2001,\n  title = {Never Cited},\n  year = {2001}\n}\n");
    fs::write(d.path().join("refs.bib"), bib).unwrap();

    let o = lemmata(&["bib", arg(d.path()), "--unused", "--json"]);
    assert_eq!(code(&o), 0);
    let v = json(&o);
    let list = v.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["key"], "unusedbook2001");
    assert_eq!(list[0]["cited"], false);
}

#[test]
fn bib_unused_and_missing_conflict() {
    let dir = fixture();
    let o = lemmata(&["bib", arg(&dir), "--unused", "--missing"]);
    assert_eq!(code(&o), 2);
}

#[test]
fn export_zips_sources_but_not_build_output() {
    let d = article_copy();
    fs::create_dir_all(d.path().join(".lemmata/build")).unwrap();
    fs::write(d.path().join(".lemmata/build/main.pdf"), b"%PDF-1.5").unwrap();
    let out = crate::test_support::tempdir().unwrap();
    let zip = out.path().join("project.zip");

    let o = lemmata(&["export", arg(d.path()), "--zip", zip.to_str().unwrap()]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let bytes = fs::read(&zip).unwrap();
    assert!(bytes.starts_with(b"PK\x03\x04"));
    assert!(contains(&bytes, b"chapters/method.tex"));
    assert!(contains(&bytes, b"refs.bib"));
    assert!(!contains(&bytes, b".lemmata"), "build output was exported");
    assert!(!contains(&bytes, b"%PDF-1.5"));

    // Check the archive with unzip when it is installed.
    if tool_runs("unzip") {
        let t = Command::new("unzip").arg("-tq").arg(&zip).output().unwrap();
        assert!(t.status.success(), "unzip -t rejected the zip");
        let main = Command::new("unzip")
            .arg("-p")
            .arg(&zip)
            .arg("main.tex")
            .output()
            .unwrap();
        assert_eq!(
            main.stdout,
            fs::read(fixture().join("main.tex")).unwrap(),
            "main.tex differs after the round trip"
        );
    } else {
        eprintln!("unzip not installed: archive check skipped");
    }
}

#[test]
fn lint_reports_the_missing_citation_and_label() {
    if !can_build() {
        return;
    }
    let d = article_copy();
    let o = lemmata(&["lint", arg(d.path())]);
    let text = stdout(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(
        text.contains("chapters/method.tex:7: error: citation `nobody2020` is in no .bib file"),
        "{text}"
    );
    assert!(
        text.contains("chapters/method.tex:7: error: reference to label `sec:missing`"),
        "{text}"
    );
    // The build's own "undefined reference" warning for the label is replaced by the located error.
    assert_eq!(text.matches("sec:missing").count(), 1, "{text}");
    assert!(text.contains("2 error(s)"), "{text}");
}

#[test]
fn lint_json_has_located_diagnostics() {
    if !can_build() {
        return;
    }
    let d = article_copy();
    let o = lemmata(&["lint", arg(d.path()), "--json"]);
    assert_eq!(code(&o), 1);
    let v = json(&o);
    let errors: Vec<&Value> = v
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["severity"] == "error")
        .collect();
    assert_eq!(errors.len(), 2, "{v}");
    assert!(
        errors
            .iter()
            .any(|x| x["kind"]["type"] == "undefined-citation"
                && x["kind"]["key"] == "nobody2020"
                && x["line"] == 7)
    );
    assert!(
        errors.iter().any(
            |x| x["kind"]["type"] == "undefined-reference" && x["kind"]["key"] == "sec:missing"
        )
    );
}

/// A second build with nothing changed reuses the PDF, and says so instead of "no PDF written".
#[test]
fn an_unchanged_project_reports_its_pdf_as_up_to_date() {
    if !can_build() {
        return;
    }
    let d = crate::test_support::tempdir().unwrap();
    fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\\begin{document}Hi\\end{document}\n",
    )
    .unwrap();
    let o = lemmata(&["build", arg(d.path())]);
    assert_eq!(code(&o), 0, "{}", stdout(&o));
    let o = lemmata(&["build", arg(d.path())]);
    assert_eq!(code(&o), 0, "{}", stdout(&o));
    assert!(
        stdout(&o).contains("main.pdf is up to date"),
        "{}",
        stdout(&o)
    );
}

#[test]
fn lint_passes_once_the_references_resolve() {
    if !can_build() {
        return;
    }
    let d = article_copy();
    let path = d.path().join("chapters/method.tex");
    let fixed = fs::read_to_string(&path)
        .unwrap()
        .replace("sec:missing", "sec:method")
        .replace("nobody2020", "schulman2017ppo");
    fs::write(&path, fixed).unwrap();

    let o = lemmata(&["lint", arg(d.path()), "--json"]);
    assert_eq!(code(&o), 0, "{}", stdout(&o));
    let v = json(&o);
    assert!(
        v.as_array()
            .unwrap()
            .iter()
            .all(|x| x["severity"] != "error"),
        "{v}"
    );
}

#[test]
fn preflight_reports_the_fixtures_unresolved_citation_with_its_place() {
    // No --build: the fixture has no build log, so this runs without TeX.
    let d = article_copy();
    let o = lemmata(&["preflight", arg(d.path())]);
    let text = stdout(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.starts_with("Pre-flight, generic profile:"), "{text}");
    assert!(
        text.contains(" fail  chapters/method.tex:7: Citation `nobody2020` is in no .bib file"),
        "{text}"
    );
    assert!(text.contains(" warn  No build log"), "{text}");

    let j = json(&lemmata(&["preflight", arg(d.path()), "--json"]));
    assert_eq!(j["profile"], "generic");
    assert!(j["summary"]["fail"].as_u64().unwrap() >= 2, "{j}");
    let cite = j["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["check"] == "unresolved-cites")
        .unwrap();
    assert_eq!(cite["status"], "fail");
    assert_eq!(cite["file"], "chapters/method.tex");
    assert_eq!(cite["line"], 7);
}

#[test]
fn preflight_profile_and_strict_decide_the_exit_status() {
    let d = crate::test_support::tempdir().unwrap();
    let tex = "\\documentclass{article}\n\\begin{document}\n% TODO: finish\nDone and dusted.\n\\end{document}\n";
    fs::write(d.path().join("main.tex"), tex).unwrap();

    // A TODO is a warning for generic and arXiv, a failure for a thesis.
    assert_eq!(code(&lemmata(&["preflight", arg(d.path())])), 0);
    assert_eq!(code(&lemmata(&["preflight", arg(d.path()), "--strict"])), 1);
    assert_eq!(
        code(&lemmata(&[
            "preflight",
            arg(d.path()),
            "--profile",
            "arxiv"
        ])),
        0
    );
    let thesis = lemmata(&["preflight", arg(d.path()), "--profile", "thesis", "--json"]);
    assert_eq!(code(&thesis), 1);
    assert_eq!(json(&thesis)["profile"], "thesis");

    // lemmata.toml picks the profile, and overrides what it checks.
    fs::write(
        d.path().join("lemmata.toml"),
        "[preflight]\nprofile = \"thesis\"\n",
    )
    .unwrap();
    assert_eq!(code(&lemmata(&["preflight", arg(d.path())])), 1);
    fs::write(
        d.path().join("lemmata.toml"),
        "[preflight]\nprofile = \"thesis\"\nallow_todos = true\n",
    )
    .unwrap();
    assert_eq!(code(&lemmata(&["preflight", arg(d.path())])), 0);
    fs::write(
        d.path().join("lemmata.toml"),
        "[preflight]\nprofile = \"thesis\"\nallow_todos = true\nmax_words = 1\n",
    )
    .unwrap();
    assert_eq!(
        code(&lemmata(&["preflight", arg(d.path())])),
        1,
        "the word limit fails"
    );
}

#[test]
fn preflight_refuses_an_unknown_profile_as_a_usage_error() {
    let o = lemmata(&["preflight", "--profile", "nature"]);
    assert_eq!(code(&o), 2);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(err.contains("nature") && err.contains("arxiv"), "{err}");

    // A bad profile in lemmata.toml is an error too, not a silent default.
    let d = crate::test_support::tempdir().unwrap();
    fs::write(
        d.path().join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
    )
    .unwrap();
    fs::write(
        d.path().join("lemmata.toml"),
        "[preflight]\nprofile = \"nature\"\n",
    )
    .unwrap();
    let o = lemmata(&["preflight", arg(d.path())]);
    assert_eq!(code(&o), 1);
    assert!(String::from_utf8_lossy(&o.stderr).contains("unknown pre-flight profile"));
}

/// A file of the zip through `unzip`; None when it isn't installed.
fn unzipped(zip: &Path, name: &str) -> Option<String> {
    if !tool_runs("unzip") {
        eprintln!("unzip not installed: zip content check skipped");
        return None;
    }
    let o = Command::new("unzip")
        .arg("-p")
        .arg(zip)
        .arg(name)
        .output()
        .unwrap();
    assert!(o.status.success(), "{name} is not in the zip");
    Some(String::from_utf8_lossy(&o.stdout).into_owned())
}

#[test]
fn export_arxiv_builds_and_zips_what_the_build_used() {
    if !can_build() {
        return;
    }
    let d = article_copy();
    let main = d.path().join("main.tex");
    let src = fs::read_to_string(&main).unwrap();
    fs::write(&main, format!("% private note\n{src}")).unwrap();
    let out = crate::test_support::tempdir().unwrap();
    let zip = out.path().join("arxiv.zip");

    let o = lemmata(&["export", arg(d.path()), "--arxiv", zip.to_str().unwrap()]);
    assert_eq!(
        code(&o),
        0,
        "{}{}",
        stdout(&o),
        String::from_utf8_lossy(&o.stderr)
    );
    let bytes = fs::read(&zip).unwrap();
    for name in ["main.tex", "chapters/method.tex", "main.bbl"] {
        assert!(contains(&bytes, name.as_bytes()), "{name} is missing");
    }
    assert!(!contains(&bytes, b"refs.bib"), "the .bib is not needed");
    assert!(!contains(&bytes, b".lemmata"));
    if let Some(m) = unzipped(&zip, "main.tex") {
        assert!(!m.contains("private note"), "comments were kept");
    }

    // --keep-comments leaves them in.
    let kept = out.path().join("kept.zip");
    let o = lemmata(&[
        "export",
        arg(d.path()),
        "--arxiv",
        kept.to_str().unwrap(),
        "--keep-comments",
    ]);
    assert_eq!(code(&o), 0);
    if let Some(m) = unzipped(&kept, "main.tex") {
        assert!(m.contains("private note"), "comments were removed");
    }
}

#[test]
fn export_arxiv_flatten_merges_the_inputs() {
    if !can_build() {
        return;
    }
    let d = article_copy();
    let out = crate::test_support::tempdir().unwrap();
    let zip = out.path().join("flat.zip");

    let o = lemmata(&[
        "export",
        arg(d.path()),
        "--arxiv",
        zip.to_str().unwrap(),
        "--flatten",
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", stdout(&o));
    assert_eq!(json(&o)["files"], 2, "main.tex and main.bbl");
    let bytes = fs::read(&zip).unwrap();
    assert!(!contains(&bytes, b"chapters/method.tex"));
    if let Some(m) = unzipped(&zip, "main.tex") {
        assert!(m.contains("The objective maximises"), "{m}");
        assert!(!m.contains("\\input{chapters/method}"), "{m}");
    }
}

#[test]
fn export_arxiv_flags_need_arxiv() {
    let dir = fixture();
    let o = lemmata(&["export", arg(&dir), "--flatten"]);
    assert_eq!(code(&o), 2);
    let o = lemmata(&["export", arg(&dir)]);
    assert_eq!(code(&o), 2);
    let o = lemmata(&["export", arg(&dir), "--zip", "a.zip", "--arxiv", "b.zip"]);
    assert_eq!(code(&o), 2);
}

#[test]
fn export_arxiv_refuses_a_document_that_does_not_build() {
    if !can_build() {
        return;
    }
    let d = article_copy();
    let method = d.path().join("chapters/method.tex");
    fs::write(&method, "\\undefinedcommand\n").unwrap();
    let out = crate::test_support::tempdir().unwrap();
    let zip = out.path().join("bad.zip");

    let o = lemmata(&["export", arg(d.path()), "--arxiv", zip.to_str().unwrap()]);
    assert_eq!(code(&o), 1);
    assert!(String::from_utf8_lossy(&o.stderr).contains("--anyway"));
    assert!(!zip.exists());

    // With --json the diagnostics are on stdout, for a script to read.
    let o = lemmata(&[
        "export",
        arg(d.path()),
        "--arxiv",
        zip.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code(&o), 1);
    assert!(json(&o).is_array());

    let o = lemmata(&[
        "export",
        arg(d.path()),
        "--arxiv",
        zip.to_str().unwrap(),
        "--anyway",
    ]);
    assert_eq!(code(&o), 0);
    assert!(zip.exists());
}

#[cfg(unix)]
#[test]
fn watch_ignores_its_visible_build_folder() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = crate::test_support::tempdir().unwrap();
    let project = tmp.path().join("project");
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir(&bin).unwrap();
    fs::write(project.join("lemmata.toml"), "outdir = \"build\"\n").unwrap();
    fs::write(
        project.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nOne\n\\end{document}\n",
    )
    .unwrap();
    let script = "#!/bin/sh\nmkdir -p build\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > build/main.pdf\nprintf 'Output written on main.pdf.\\n' > build/main.log\n";
    for (name, body) in [
        ("latexmk", script),
        (
            "pdflatex",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then exit 0; fi\nmkdir -p build\nprintf '%s\\n%s\\n%s\\n' '%PDF-1.4' '% minimal valid pdf fixture padding for is_valid_pdf validation check' '%%EOF' > build/main.pdf\nprintf 'Output written on main.pdf.\\n' > build/main.log\n",
        ),
    ] {
        let tool = bin.join(name);
        fs::write(&tool, body).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let log = tmp.path().join("watch.log");
    /// Kills `lemmata watch` when the test ends, also when an assert fails.
    struct Watcher(std::process::Child);
    impl Drop for Watcher {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Watcher(
        Command::new(env!("CARGO_BIN_EXE_lemmata"))
            .arg("watch")
            .arg(&project)
            .env("PATH", path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stderr = child.0.stderr.take().unwrap();
    let mut file = fs::File::create(&log).unwrap();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut stderr, &mut file);
    });
    let changes = || {
        fs::read_to_string(&log)
            .map(|text| text.matches("Change detected, rebuilding").count())
            .unwrap_or(0)
    };
    let start = std::time::Instant::now();
    while !project.join("build/main.pdf").is_file() {
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(changes(), 0, "build output retriggered the watcher");
    let mut source = fs::OpenOptions::new()
        .append(true)
        .open(project.join("main.tex"))
        .unwrap();
    std::io::Write::write_all(&mut source, b"% source edit\n").unwrap();
    source.sync_all().unwrap();
    drop(source);
    let start = std::time::Instant::now();
    while changes() < 1 {
        assert!(start.elapsed() < std::time::Duration::from_secs(30));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(changes(), 1, "a source edit should rebuild exactly once");
}

/// BUG-093: CLI configures history store registry at startup so snapshot -> list works across
/// invocations without `--trust`, and refuses to shadow an untrusted `.git` repo.
#[test]
fn history_cli_persists_registry_and_does_not_shadow_untrusted_git_repo() {
    if !tool_runs("git") {
        return;
    }
    let tmp = crate::test_support::tempdir().unwrap();
    let data = tmp.path().join("xdg-data");
    let home = tmp.path().join("home");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&home).unwrap();

    // 1. Plain project without `--trust`: snapshot registers store, second process `list` succeeds.
    let plain = tmp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    fs::write(
        plain.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_lemmata"))
            .args(args)
            .env("XDG_DATA_HOME", &data)
            .env("HOME", &home)
            .env("APPDATA", &data)
            .output()
            .expect("runs lemmata")
    };
    let snap = run(&["history", arg(&plain), "snapshot", "v1"]);
    assert_eq!(
        code(&snap),
        0,
        "snapshot failed: {}{}",
        stdout(&snap),
        String::from_utf8_lossy(&snap.stderr)
    );
    let listed = run(&["history", arg(&plain), "--json", "list"]);
    assert_eq!(
        code(&listed),
        0,
        "list failed after snapshot: {}{}",
        stdout(&listed),
        String::from_utf8_lossy(&listed.stderr)
    );
    let items = json(&listed);
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["label"], "v1");

    // 2. Existing git repository without `--trust`: must NOT create shadow `.lemmata/history`.
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(
        repo.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
    )
    .unwrap();
    let refused = run(&["history", arg(&repo), "snapshot", "v1"]);
    assert_ne!(code(&refused), 0, "must refuse untrusted git repo");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("--trust"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        !repo.join(".lemmata/history").exists(),
        "must not create shadow .lemmata/history inside an untrusted git repo"
    );
}

/// BUG-095: `--trust` is honored by `lemmata bib` and `lemmata export` via `open(dir)`.
#[cfg(unix)]
#[test]
fn trust_flag_is_honored_by_bib_and_export() {
    let tmp = crate::test_support::tempdir().unwrap();
    let proj = tmp.path().join("proj");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&proj).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("shared.bib"),
        "@misc{shared2025, title={Shared Entry}, year={2025}}\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.join("shared.bib"), proj.join("refs.bib")).unwrap();
    fs::write(
        proj.join("main.tex"),
        "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\cite{shared2025}\n\\end{document}\n",
    )
    .unwrap();

    // Without `--trust`, external symlink `refs.bib` is blocked -> `shared2025` is missing.
    let untrusted = lemmata(&["bib", arg(&proj), "--missing", "--json"]);
    assert_eq!(code(&untrusted), 1);
    assert_eq!(json(&untrusted), json!(["shared2025"]));

    // With `--trust`, external symlink `refs.bib` is readable -> no missing keys.
    let trusted = lemmata(&["--trust", "bib", arg(&proj), "--missing", "--json"]);
    assert_eq!(
        code(&trusted),
        0,
        "{}{}",
        stdout(&trusted),
        String::from_utf8_lossy(&trusted.stderr)
    );
    assert_eq!(json(&trusted), json!([]));

    // Same for `lemmata export --zip`: untrusted skips external symlink, `--trust` includes it.
    let zip_untrusted = tmp.path().join("untrusted.zip");
    let o = lemmata(&["export", arg(&proj), "--zip", arg(&zip_untrusted)]);
    assert_eq!(code(&o), 0);
    assert!(!contains(&fs::read(&zip_untrusted).unwrap(), b"refs.bib"));

    let zip_trusted = tmp.path().join("trusted.zip");
    let o = lemmata(&["--trust", "export", arg(&proj), "--zip", arg(&zip_trusted)]);
    assert_eq!(code(&o), 0);
    assert!(contains(&fs::read(&zip_trusted).unwrap(), b"refs.bib"));
    if let Some(bib) = unzipped(&zip_trusted, "refs.bib") {
        assert!(bib.contains("shared2025"), "{bib}");
    }
}

/// BUG-096: `lemmata format --file ./main.tex` strips leading `./` and rejects invalid UTF-8
/// output without corrupting the source file.
#[cfg(unix)]
#[test]
fn format_cli_accepts_dot_slash_and_rejects_non_utf8_output() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = crate::test_support::tempdir().unwrap();
    let proj = tmp.path().join("proj");
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&proj).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let original = "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n";
    fs::write(proj.join("main.tex"), original).unwrap();

    // 1. Formatter emitting invalid UTF-8 must fail and leave `main.tex` intact.
    let bad_fmt = bin.join("tex-fmt");
    fs::write(&bad_fmt, "#!/bin/sh\nprintf '\\377\\376\\n'\n").unwrap();
    fs::set_permissions(&bad_fmt, fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let bad = Command::new(env!("CARGO_BIN_EXE_lemmata"))
        .args(["format", arg(&proj), "--file", "./main.tex"])
        .env("PATH", &path_env)
        .output()
        .unwrap();
    assert_ne!(code(&bad), 0, "invalid UTF-8 formatter output must fail");
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("UTF-8"),
        "{}",
        String::from_utf8_lossy(&bad.stderr)
    );
    assert_eq!(fs::read_to_string(proj.join("main.tex")).unwrap(), original);

    // 2. Valid UTF-8 formatter with `--file ./main.tex` succeeds and updates `main.tex`.
    let formatted = "\\documentclass{article}\n\\begin{document}\nFormatted\n\\end{document}\n";
    fs::write(
        &bad_fmt,
        format!("#!/bin/sh\nprintf '%s' '{}'\n", formatted),
    )
    .unwrap();
    let ok = Command::new(env!("CARGO_BIN_EXE_lemmata"))
        .args(["format", arg(&proj), "--file", "./main.tex"])
        .env("PATH", &path_env)
        .output()
        .unwrap();
    assert_eq!(
        code(&ok),
        0,
        "{}{}",
        stdout(&ok),
        String::from_utf8_lossy(&ok.stderr)
    );
    assert_eq!(
        fs::read_to_string(proj.join("main.tex")).unwrap(),
        formatted
    );
}

/// Helpers shared by this integration test.
mod test_support {
    pub(crate) use ::tempfile::*;

    /// Test directories still on disk, removed when the test binary exits.
    static KEPT: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

    extern "C" fn remove_kept() {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        for path in kept.drain(..) {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    /// A temporary directory that lives until the test binary exits.
    ///
    /// This TeX Live's kpathsea walks every ancestor of a TeX program's working directory
    /// when it starts, and exits fatally if a directory entry vanishes between listing it and
    /// looking it up. The tests here run real builds in parallel with tests that drop their
    /// directories, so keeping them until exit leaves nothing to vanish; an `atexit` handler
    /// removes them at the end.
    pub(crate) fn tempdir() -> std::io::Result<TempDir> {
        // SAFETY: declares libc's `int atexit(void (*)(void))`; libc is always linked.
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
        }
        static REGISTER: std::sync::Once = std::sync::Once::new();
        REGISTER.call_once(|| {
            // SAFETY: the handler only touches a static list and the filesystem, and runs
            // after the test harness has joined every test thread.
            unsafe {
                atexit(remove_kept);
            }
        });
        let mut dir = ::tempfile::tempdir()?;
        dir.disable_cleanup(true);
        KEPT.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(dir.path().to_path_buf());
        Ok(dir)
    }
}
