//! History commands: thin wrappers around lemmata-history for the open project.

use crate::{CmdResult, LockSafe, Shell, err, rel_string};
use lemmata_history::{DiffMode, Error, History, Snapshot};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum HistoryStatus {
    On,
    /// The folder isn't a git repository; history can be turned on.
    NotARepo,
    /// The folder is inside a git repository and isn't trusted yet (`BUG-093`).
    UntrustedRepo,
    /// Git isn't installed.
    NoGit {
        message: String,
    },
}

/// Output of [`Shell::latexdiff_snapshot`] and [`Shell::latexdiff_git`] (`OV-3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffResult {
    /// Project-relative path to the compiled `diff.pdf`.
    pub pdf_rel: String,
    /// Project-relative path to the generated `diff.tex`.
    pub tex_rel: String,
    /// Repository-relative paths of any Git LFS pointer files encountered during extraction.
    pub lfs_warnings: Vec<String>,
}

fn root_and_outdir(state: &Shell) -> CmdResult<(PathBuf, String)> {
    let guard = state.project.lock_safe();
    let p = guard.as_ref().ok_or("No project is open.")?;
    Ok((p.root.clone(), p.config.outdir.clone()))
}

/// Runs `f` on the project's history, serialized via the unified `Shell::git_lock` (`BUG-129`).
fn with<T>(state: &Shell, f: impl FnOnce(&History) -> lemmata_history::Result<T>) -> CmdResult<T> {
    let (root, outdir) = root_and_outdir(state)?;
    let _one_at_a_time = state.git_lock.lock_safe();
    let h = History::open(&root, state.trusted()).map_err(err)?;
    let _ = h.exclude_folder(&outdir);
    f(&h).map_err(err)
}

/// Snapshot ids are commit hashes; anything else (an option such as `--help`) is refused.
fn snapshot_id(id: &str) -> CmdResult<&str> {
    if id.len() >= 4 && id.len() <= 64 && id.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(id)
    } else {
        Err(format!("{id} is not a snapshot."))
    }
}

struct LatexdiffEnv {
    project: lemmata_project::Project,
    latexdiff: PathBuf,
    latexmk: PathBuf,
    detection: lemmata_tex::detect::Detection,
}

fn prepare_latexdiff_env(state: &Shell) -> CmdResult<LatexdiffEnv> {
    // latexmk builds shell command lines from names the document chooses.
    if !state.trusted() {
        return Err("The PDF of the changes is built with latexmk, which restricted projects don't run. Trust the project in its settings to use it.".into());
    }
    let project = state
        .project
        .lock_safe()
        .clone()
        .ok_or("No project is open.")?;
    let known = state.detection.lock_safe().clone();
    let detection = match known {
        Some(d) => d,
        None => crate::first_or_fresh_detection(state, false),
    };
    let latexdiff = lemmata_history::find_latexdiff(detection.bin_dir.as_deref())
        .ok_or(lemmata_history::MISSING_LATEXDIFF)?;
    let latexmk = detection
        .tool("latexmk")
        .ok_or("latexmk was not found. Install TeX Live first.")?
        .to_path_buf();
    Ok(LatexdiffEnv {
        project,
        latexdiff,
        latexmk,
        detection,
    })
}

fn run_latexdiff_with_env(
    env: &LatexdiffEnv,
    old_dir: &std::path::Path,
    out_dir: &std::path::Path,
    mode: DiffMode,
) -> CmdResult<PathBuf> {
    let miktex = matches!(
        env.detection.distribution,
        lemmata_tex::Distribution::Miktex { .. }
    );
    let engine = env.project.config.engine;
    let miktex_bin = match engine {
        lemmata_project::Engine::Tectonic => "xelatex",
        other => other.binary(),
    };
    let tools = lemmata_history::Tools {
        latexdiff: &env.latexdiff,
        latexmk: &env.latexmk,
        engine_flag: engine.latexmk_flag(),
        installer: Some(env.detection.installer(lemmata_tex::os::detect().family)),
        extra_args: if miktex {
            vec![format!("-{miktex_bin}={miktex_bin} --enable-installer %O %S").into()]
        } else {
            Vec::new()
        },
        path_dirs: [
            env.detection.bin_dir.clone(),
            env.detection
                .tool("perl")
                .and_then(|p| p.parent().map(PathBuf::from)),
        ]
        .into_iter()
        .flatten()
        .collect(),
        timeout: std::time::Duration::from_secs(120),
    };
    lemmata_history::latexdiff_from_tree(
        &env.project.root,
        old_dir,
        &env.project.main,
        out_dir,
        mode,
        &tools,
    )
    .map_err(err)
}

impl Shell {
    pub fn history_status(&self) -> CmdResult<HistoryStatus> {
        let (root, outdir) = root_and_outdir(self)?;
        let _one_at_a_time = self.git_lock.lock_safe();
        Ok(match History::open(&root, self.trusted()) {
            Ok(h) => {
                let _ = h.exclude_folder(&outdir);
                HistoryStatus::On
            }
            Err(Error::NotARepo(_)) => HistoryStatus::NotARepo,
            Err(Error::UntrustedRepo(_)) => HistoryStatus::UntrustedRepo,
            Err(e @ Error::NoGit) => HistoryStatus::NoGit {
                message: e.to_string(),
            },
            Err(e) => return Err(e.to_string()),
        })
    }

    /// Files that differ from the last commit in the user's own git repository.
    pub fn git_status(&self) -> CmdResult<Vec<lemmata_history::FileStatus>> {
        if !self.trusted() {
            return Err(crate::NEEDS_TRUST_GIT.into());
        }
        let root = root_and_outdir(self)?.0;
        let _one_at_a_time = self.git_lock.lock_safe();
        Ok(lemmata_history::working_status(&root))
    }

    pub fn history_enable(&self) -> CmdResult<()> {
        let (root, outdir) = root_and_outdir(self)?;
        let _one_at_a_time = self.git_lock.lock_safe();
        // Never create a shadow `.lemmata/history` store inside an untrusted `.git` repo (`BUG-093`).
        if let Err(e @ Error::UntrustedRepo(_)) = History::open(&root, self.trusted()) {
            return Err(err(e));
        }
        let h = History::init(&root).map_err(err)?;
        let _ = h.exclude_folder(&outdir);
        h.snapshot("History turned on").map_err(err)?;
        Ok(())
    }

    pub fn history_snapshot(&self, label: String) -> CmdResult<Option<String>> {
        with(self, |h| h.snapshot(&label))
    }

    pub fn history_list(&self, limit: usize) -> CmdResult<Vec<Snapshot>> {
        with(self, |h| h.list(limit))
    }

    pub fn history_file(&self, id: String, path: String) -> CmdResult<Option<String>> {
        self.history_file_path(&id, Path::new(&path))
    }

    /// [`Shell::history_file`] for an exact project-relative path. The history store keeps paths
    /// as text, so a non-UTF-8 name is refused rather than looked up lossily.
    pub fn history_file_path(&self, id: &str, path: &Path) -> CmdResult<Option<String>> {
        crate::files::safe_project_rel_os(&crate::project(self)?.root, path)?;
        let exact = path
            .to_str()
            .ok_or_else(|| lemmata_env::fs::non_utf8_error(path))?;
        let id = snapshot_id(id)?;
        with(self, |h| h.file_at(id, exact))
    }

    pub fn history_restore(&self, id: String, path: String) -> CmdResult<()> {
        self.history_restore_path(&id, Path::new(&path))
    }

    /// [`Shell::history_restore`] for an exact project-relative path.
    pub fn history_restore_path(&self, id: &str, path: &Path) -> CmdResult<()> {
        crate::files::safe_project_rel_os(&crate::project(self)?.root, path)?;
        let exact = path
            .to_str()
            .ok_or_else(|| lemmata_env::fs::non_utf8_error(path))?;
        let id = snapshot_id(id)?;
        with(self, |h| h.restore_file(id, exact))
    }

    pub fn history_restore_all(&self, id: String) -> CmdResult<usize> {
        let id = snapshot_id(&id)?;
        with(self, |h| h.restore_all(id))
    }

    pub fn history_compare(&self, a: String, b: String) -> CmdResult<Vec<lemmata_history::Change>> {
        let (a, b) = (snapshot_id(&a)?, snapshot_id(&b)?);
        with(self, |h| h.compare(a, b))
    }

    pub fn history_relabel(&self, id: String, label: String) -> CmdResult<()> {
        let id = snapshot_id(&id)?;
        with(self, |h| h.relabel(id, &label))
    }

    /// A PDF of the changes since snapshot `id`, made with latexdiff: the old main
    /// file and everything it includes are compared with the current files.
    /// Returns the PDF's path.
    pub fn history_latexdiff(&self, id: String) -> CmdResult<PathBuf> {
        let diff = self.latexdiff_snapshot(id, DiffMode::Default)?;
        let project = crate::project(self)?;
        let _ = std::fs::remove_dir_all(
            project
                .root
                .join(lemmata_history::LATEXDIFF_DIR)
                .join("old"),
        );
        Ok(project.root.join(diff.pdf_rel))
    }

    /// Builds a `latexdiff` PDF comparing History snapshot `id` with the current working tree
    /// using `mode` (`OV-3`). Preserves the extracted old tree so 1-click retries work cleanly.
    pub fn latexdiff_snapshot(&self, id: String, mode: DiffMode) -> CmdResult<DiffResult> {
        let id = snapshot_id(&id)?.to_string();
        let env = prepare_latexdiff_env(self)?;
        let out_dir = PathBuf::from(lemmata_history::LATEXDIFF_DIR);
        let old_dir = env.project.root.join(&out_dir).join("old");
        with(self, |h| h.extract_tree(&id, &old_dir))?;
        let pdf = run_latexdiff_with_env(&env, &old_dir, &out_dir, mode)?;
        let pdf_rel = pdf
            .strip_prefix(&env.project.root)
            .map(rel_string)
            .unwrap_or_else(|_| rel_string(&out_dir.join("diff.pdf")));
        let tex_rel = rel_string(&out_dir.join("diff.tex"));
        Ok(DiffResult {
            pdf_rel,
            tex_rel,
            lfs_warnings: Vec::new(),
        })
    }

    /// Builds a `latexdiff` PDF comparing Git revision `rev` (commit, tag, or branch) with the
    /// current working tree using `mode` (`OV-3`). Trusted projects only; surfaces any Git LFS
    /// pointer stubs encountered during extraction in [`DiffResult::lfs_warnings`].
    pub fn latexdiff_git(&self, rev: String, mode: DiffMode) -> CmdResult<DiffResult> {
        let env = prepare_latexdiff_env(self)?;
        let out_dir = PathBuf::from(lemmata_history::LATEXDIFF_DIR);
        let old_dir = env.project.root.join(&out_dir).join("old");
        let extracted = {
            let _one_at_a_time = self.git_lock.lock_safe();
            lemmata_git::extract_tree(&env.project.root, &rev, &old_dir).map_err(err)?
        };
        let pdf = run_latexdiff_with_env(&env, &old_dir, &out_dir, mode)?;
        let pdf_rel = pdf
            .strip_prefix(&env.project.root)
            .map(rel_string)
            .unwrap_or_else(|_| rel_string(&out_dir.join("diff.pdf")));
        let tex_rel = rel_string(&out_dir.join("diff.tex"));
        Ok(DiffResult {
            pdf_rel,
            tex_rel,
            lfs_warnings: extracted.lfs_pointers,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn test_shell(dir: &Path) -> Shell {
        Shell::new(
            crate::Dirs {
                resources: dir.into(),
                data: dir.into(),
                cache: dir.into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        )
    }

    #[test]
    fn latexdiff_methods_require_trust() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}Hi\\end{document}\n",
        )
        .unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();

        assert!(
            shell
                .latexdiff_snapshot("deadbeef".into(), DiffMode::Default)
                .is_err()
        );
        assert!(
            shell
                .latexdiff_git("HEAD".into(), DiffMode::SafeMath)
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn latexdiff_git_and_snapshot_return_diff_result_with_lfs_warnings() {
        if which::which("git").is_err() {
            return;
        }
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        let run_git = |args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        run_git(&["init", "-q", "-b", "main"]);
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}v1\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("fig.png"),
            "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n",
        )
        .unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "v1"]);
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}v2\\end{document}\n",
        )
        .unwrap();

        let bin = d.path().join("fakebin");
        std::fs::create_dir(&bin).unwrap();
        let fake_latexdiff = bin.join("latexdiff");
        crate::test_support::write_exe(&(fake_latexdiff),
            "#!/bin/sh\nprintf '%% args: %s\\n\\\\documentclass{article}\\n\\\\begin{document}diff\\\\end{document}\\n' \"$*\"\nexit 0\n",
        )
        .unwrap();

        let fake_latexmk = bin.join("latexmk");
        crate::test_support::write_exe(&(fake_latexmk),
            "#!/bin/sh\nmkdir -p .lemmata/build/latexdiff\nprintf '%%PDF-1.4\\n%%%%EOF\\n' > .lemmata/build/latexdiff/diff.pdf\nexit 0\n",
        )
        .unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        *shell.detection.lock_safe() = Some(lemmata_tex::Detection {
            bin_dir: Some(bin),
            distribution: lemmata_tex::Distribution::TexLive { year: Some(2024) },
            tools: vec![lemmata_tex::detect::Tool {
                name: "latexmk".into(),
                path: Some(fake_latexmk),
                required: true,
            }],
            ready: true,
            tex_ready: true,
            tectonic: None,
            outdated: false,
        });

        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();

        let res = shell
            .latexdiff_git("HEAD".into(), DiffMode::SafeMath)
            .unwrap();
        assert_eq!(res.pdf_rel, ".lemmata/build/latexdiff/diff.pdf");
        assert_eq!(res.tex_rel, ".lemmata/build/latexdiff/diff.tex");
        assert_eq!(res.lfs_warnings, vec!["fig.png".to_string()]);
        let diff_tex = std::fs::read_to_string(root.join(&res.tex_rel)).unwrap();
        assert!(diff_tex.contains("--math-markup=0"), "{diff_tex}");
        assert!(diff_tex.contains("--allow-spaces"), "{diff_tex}");

        // Snapshot path also works cleanly and returns `DiffResult`.
        let rev = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let head_hash = String::from_utf8_lossy(&rev.stdout).trim().to_string();
        let snap = shell
            .latexdiff_snapshot(head_hash, DiffMode::NoFlatten)
            .unwrap();
        assert_eq!(snap.pdf_rel, ".lemmata/build/latexdiff/diff.pdf");
        assert_eq!(snap.tex_rel, ".lemmata/build/latexdiff/diff.tex");
        assert!(snap.lfs_warnings.is_empty());
        let snap_tex = std::fs::read_to_string(root.join(&snap.tex_rel)).unwrap();
        assert!(!snap_tex.contains("--flatten"), "{snap_tex}");
    }
}
