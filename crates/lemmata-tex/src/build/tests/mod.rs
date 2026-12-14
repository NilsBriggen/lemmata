//! Tests for the build, grouped by what they exercise. Fixtures shared by several groups
//! (`Fake`, `Real`, `tex_missing`, …) live here; each group imports them with `use super::*`.

use super::*;
use crate::test_support as tempfile;

mod args_safety;
mod bib_index;
mod direct;
mod freshness;
mod latexmk;
mod outputs;

/// A test that needs real TeX skips without it, unless LEMMATA_REQUIRE_TEX is set (CI's
/// TeX job), where skipping would hide a broken install.
fn tex_missing(what: &str) {
    assert!(
        std::env::var_os("LEMMATA_REQUIRE_TEX").is_none(),
        "LEMMATA_REQUIRE_TEX is set, but {what} is missing"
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

fn valid_pdf_bytes(tag: &str) -> Vec<u8> {
    let mut out = format!("%PDF-1.4\n% {tag}\n").into_bytes();
    while out.len() < 80 {
        out.push(b'0');
    }
    out.extend_from_slice(b"\n%%EOF\n");
    out
}
