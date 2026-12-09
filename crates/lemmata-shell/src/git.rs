//! Git panel commands: thin async wrappers around lemmata-git for the open project.
//! Each runs on a blocking thread, so a slow network never freezes the window.

use crate::{CmdResult, LockSafe, Shell, err};
use lemmata_git as g;
use std::path::PathBuf;

fn root(state: &Shell) -> CmdResult<PathBuf> {
    let guard = state.project.lock_safe();
    Ok(guard.as_ref().ok_or("No project is open.")?.root.clone())
}

/// Runs `f` on the project's repository, serialized via `Shell::git_lock` (`BUG-129`).
async fn with<T: Send + 'static>(
    state: &Shell,
    f: impl FnOnce(PathBuf) -> g::Result<T> + Send + 'static,
) -> CmdResult<T> {
    let root = root(state)?;
    // A repository that came with the project brings its own hooks, filters and helpers.
    if !state.trusted() {
        return Err(crate::NEEDS_TRUST_GIT.into());
    }
    let git_lock = state.git_lock.clone();
    tokio::task::spawn_blocking(move || {
        let _one_at_a_time = git_lock.lock_safe();
        f(root).map_err(err)
    })
    .await
    .map_err(err)?
}

impl Shell {
    pub async fn git_overview(&self) -> CmdResult<g::Overview> {
        with(self, |r| Ok(g::overview(&r))).await
    }

    pub async fn git_init(&self) -> CmdResult<()> {
        with(self, |r| g::init(&r)).await
    }

    pub async fn git_stage(&self, paths: Vec<String>) -> CmdResult<()> {
        with(self, move |r| g::stage(&r, &paths)).await
    }

    pub async fn git_unstage(&self, paths: Vec<String>) -> CmdResult<()> {
        with(self, move |r| g::unstage(&r, &paths)).await
    }

    pub async fn git_stage_all(&self) -> CmdResult<()> {
        with(self, |r| g::stage_all(&r)).await
    }

    pub async fn git_commit(&self, message: String) -> CmdResult<()> {
        with(self, move |r| g::commit(&r, &message)).await
    }

    pub async fn git_fetch(&self) -> CmdResult<String> {
        with(self, |r| g::fetch(&r)).await
    }

    pub async fn git_pull(&self) -> CmdResult<String> {
        with(self, |r| g::pull(&r)).await
    }

    pub async fn git_pull_mode(&self, mode: g::PullMode) -> CmdResult<String> {
        with(self, move |r| g::pull_mode(&r, mode)).await
    }

    pub async fn git_abort(&self) -> CmdResult<String> {
        with(self, |r| g::abort(&r)).await
    }

    pub async fn git_continue(&self) -> CmdResult<String> {
        with(self, |r| g::continue_op(&r)).await
    }

    pub async fn git_push(&self) -> CmdResult<String> {
        with(self, |r| g::push(&r)).await
    }

    pub async fn git_branches(&self) -> CmdResult<Vec<String>> {
        with(self, |r| g::branches(&r)).await
    }

    pub async fn git_remote_branches(&self) -> CmdResult<Vec<String>> {
        with(self, |r| g::remote_branches(&r)).await
    }

    pub async fn git_switch(&self, name: String) -> CmdResult<()> {
        with(self, move |r| g::switch_branch(&r, &name)).await
    }

    pub async fn git_checkout_remote(&self, name: String) -> CmdResult<String> {
        with(self, move |r| g::checkout_remote_branch(&r, &name)).await
    }

    pub async fn git_create_branch(&self, name: String) -> CmdResult<()> {
        with(self, move |r| g::create_branch(&r, &name)).await
    }

    pub async fn git_delete_branch(&self, name: String) -> CmdResult<()> {
        with(self, move |r| g::delete_branch(&r, &name)).await
    }

    pub async fn git_add_remote(&self, name: String, url: String) -> CmdResult<()> {
        with(self, move |r| g::add_remote(&r, &name, &url)).await
    }

    pub async fn git_remote_url(&self, name: String) -> CmdResult<Option<String>> {
        with(self, move |r| g::remote_url(&r, &name)).await
    }

    pub async fn git_set_remote_url(&self, name: String, url: String) -> CmdResult<()> {
        with(self, move |r| g::set_remote_url(&r, &name, &url)).await
    }

    /// Ensures `.lemmata/comments/` is unignored in `.gitignore` (and `.git/info/exclude`) so
    /// per-thread review comments can be shared with co-authors via Git (`OV-10`).
    pub async fn git_share_comments(&self) -> CmdResult<bool> {
        with(self, |r| g::ensure_comments_unignored(&r)).await
    }

    pub async fn git_stash_list(&self) -> CmdResult<Vec<String>> {
        with(self, |r| g::stash_list(&r)).await
    }

    pub async fn git_stash_push(&self, message: String) -> CmdResult<String> {
        with(self, move |r| g::stash_push(&r, &message)).await
    }

    pub async fn git_stash_pop(&self) -> CmdResult<String> {
        with(self, |r| g::stash_pop(&r)).await
    }

    pub async fn git_diff(&self, path: Option<String>, staged: bool) -> CmdResult<String> {
        with(self, move |r| g::diff(&r, path.as_deref(), staged)).await
    }

    pub async fn git_log(&self) -> CmdResult<Vec<g::Commit>> {
        with(self, |r| g::log(&r)).await
    }

    /// Clones into `parent/name` (the name defaults to the URL's last part) and returns the new folder.
    /// Needs no open project: it runs from the start screen.
    pub async fn git_clone(&self, url: String, parent: String, name: String) -> CmdResult<String> {
        let cloned = tokio::task::spawn_blocking(move || g::clone(&url, parent.as_ref(), &name))
            .await
            .map_err(err)?
            .map_err(err)?;
        // The app opens this path as a String: a lossy one could open another project (F10).
        match cloned.to_str() {
            Some(path) => Ok(path.to_string()),
            None => Err(lemmata_env::fs::non_utf8_error(&cloned)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn test_shell(dir: &std::path::Path) -> Arc<Shell> {
        Arc::new(Shell::new(
            crate::Dirs {
                resources: dir.into(),
                data: dir.into(),
                cache: dir.into(),
                home: None,
            },
            Arc::new(|_| {}),
        ))
    }

    #[test]
    fn git_share_comments_rewrites_gitignore_and_requires_trust() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}Hi\\end{document}\n",
        )
        .unwrap();
        std::fs::write(root.join(".gitignore"), ".lemmata/\n*.aux\n").unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());

        // Untrusted project refuses Git operations.
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(rt.block_on(shell.git_share_comments()).is_err());

        // Trusted project rewrites `.lemmata/` -> `.lemmata/*` + `!.lemmata/comments/`.
        shell.set_trusted(true);
        assert!(rt.block_on(shell.git_share_comments()).unwrap());
        let gi = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(gi.contains(".lemmata/*"), "{gi}");
        assert!(gi.contains("!.lemmata/comments/"), "{gi}");
        assert!(!gi.lines().any(|l| l.trim() == ".lemmata/"), "{gi}");

        // Second call is a no-op returning `Ok(false)`.
        assert!(!rt.block_on(shell.git_share_comments()).unwrap());
    }

    #[test]
    fn bug_129_git_and_history_share_single_git_lock() {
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
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            // Hold the unified `git_lock` on a dedicated thread and verify both `git_overview`
            // (git.rs) and `git_status` / `history_status` (history.rs) wait for it rather than racing.
            let (locked_tx, locked_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let holder_lock = shell.git_lock.clone();
            let holder = std::thread::spawn(move || {
                let _guard = holder_lock.lock_safe();
                locked_tx.send(()).unwrap();
                let _ = release_rx.recv();
            });
            locked_rx.recv().unwrap();

            let git_done = Arc::new(AtomicBool::new(false));
            let git_done_flag = git_done.clone();
            let shell_git = shell.clone();
            let git_task = tokio::spawn(async move {
                let _ = shell_git.git_overview().await;
                git_done_flag.store(true, Ordering::SeqCst);
            });

            let hist_done = Arc::new(AtomicBool::new(false));
            let hist_done_flag = hist_done.clone();
            let shell_hist = shell.clone();
            let hist_thread = std::thread::spawn(move || {
                let _ = shell_hist.git_status();
                let _ = shell_hist.history_status();
                hist_done_flag.store(true, Ordering::SeqCst);
            });

            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            assert!(
                !git_done.load(Ordering::SeqCst),
                "git_overview must wait on unified git_lock"
            );
            assert!(
                !hist_done.load(Ordering::SeqCst),
                "git_status/history_status must wait on unified git_lock"
            );

            release_tx.send(()).unwrap();
            holder.join().unwrap();
            git_task.await.unwrap();
            hist_thread.join().unwrap();
            assert!(git_done.load(Ordering::SeqCst));
            assert!(hist_done.load(Ordering::SeqCst));
        });
    }
}
