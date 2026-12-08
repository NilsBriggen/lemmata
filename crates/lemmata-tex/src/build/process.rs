use super::*;

/// RAII marker for `.lemmata-running` (`BD-3`): replaces premature deletion of `OK_STAMP` before
/// spawn so clean cancellations preserve warm-build eligibility when `main.aux` and the PDF
/// remain intact.
pub struct RunningGuard {
    running_stamp: PathBuf,
    ok_stamp: PathBuf,
    partial_stamp: PathBuf,
    aux_path: PathBuf,
    pdf_path: PathBuf,
    last_good_pdf: PathBuf,
    prior_ok: bool,
    prior_partial: bool,
    done: bool,
}

impl RunningGuard {
    pub(crate) fn enter(project: &Project) -> Self {
        let outdir = project.outdir_abs();
        let running_stamp = outdir.join(RUNNING_STAMP);
        let ok_stamp = outdir.join(OK_STAMP);
        let partial_stamp = outdir.join(PARTIAL_STAMP);
        let aux_path = out_file(project, "aux");
        let pdf_path = project.pdf_path();
        let last_good_pdf = last_good_pdf_path(project);
        let had_crashed = running_stamp.exists();
        let prior_ok = !had_crashed
            && read_stamp(&ok_stamp).is_some_and(|s| s == project.main.to_string_lossy());
        let prior_partial = !had_crashed
            && !prior_ok
            && read_stamp(&partial_stamp).is_some_and(|s| s == project.main.to_string_lossy());
        if !prior_ok {
            let _ = std::fs::remove_file(out_file(project, "fdb_latexmk"));
            if had_crashed {
                let _ = std::fs::remove_file(&ok_stamp);
                let _ = std::fs::remove_file(&partial_stamp);
            }
        }
        let _ = write_build_file(&running_stamp, project.main.to_string_lossy().as_bytes());
        Self {
            running_stamp,
            ok_stamp,
            partial_stamp,
            aux_path,
            pdf_path,
            last_good_pdf,
            prior_ok,
            prior_partial,
            done: false,
        }
    }

    pub(crate) fn prior_ok(&self) -> bool {
        self.prior_ok
    }

    /// The last build failed but still wrote a valid PDF (`finish_partial`): its aux files came
    /// from complete passes, so the next build can go direct too.
    pub(crate) fn prior_partial(&self) -> bool {
        self.prior_partial
    }

    pub(crate) fn finish_success(mut self) {
        self.done = true;
        let _ = std::fs::remove_file(&self.running_stamp);
        let _ = std::fs::remove_file(&self.partial_stamp);
    }

    pub(crate) fn finish_failed(mut self) {
        self.done = true;
        let _ = std::fs::remove_file(&self.running_stamp);
        let _ = std::fs::remove_file(&self.ok_stamp);
        let _ = std::fs::remove_file(&self.partial_stamp);
    }

    /// Failed with errors, but nonstop mode wrote a valid PDF.
    pub(crate) fn finish_partial(mut self, main: &str) {
        self.done = true;
        let _ = std::fs::remove_file(&self.running_stamp);
        let _ = std::fs::remove_file(&self.ok_stamp);
        let _ = write_build_file(&self.partial_stamp, main.as_bytes());
    }

    pub(crate) fn finish_cancelled(mut self) {
        self.done = true;
        let _ = std::fs::remove_file(&self.running_stamp);
        if !cancel_artifacts_intact_paths(&self.aux_path, &self.pdf_path, &self.last_good_pdf) {
            let _ = std::fs::remove_file(&self.ok_stamp);
            let _ = std::fs::remove_file(&self.partial_stamp);
        }
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.running_stamp);
            if !cancel_artifacts_intact_paths(&self.aux_path, &self.pdf_path, &self.last_good_pdf) {
                let _ = std::fs::remove_file(&self.ok_stamp);
                let _ = std::fs::remove_file(&self.partial_stamp);
            }
        }
    }
}

/// The time a build may take: `timeout_secs`, where 0 (no limit, a day) is only for projects the
/// user trusts; a downloaded project can't make a runaway build fill the disk for a day.
/// How long a build may run. A day at most (0 asks for no limit); a project the user hasn't
/// trusted gets at most the default, whatever its lemmata.toml says.
pub fn time_limit(project: &Project) -> Duration {
    const DAY: u64 = 60 * 60 * 24;
    let default = lemmata_project::DEFAULT_TIMEOUT_SECS;
    Duration::from_secs(match project.config.timeout_secs {
        0 if project.trusted => DAY,
        n if project.trusted => n.min(DAY),
        0 => default,
        n => n.min(default),
    })
}

pub fn attach_tree_guard(child: &tokio::process::Child) -> Option<lemmata_env::proc::TreeGuard> {
    #[cfg(unix)]
    {
        child.id().map(lemmata_env::proc::TreeGuard::from_pid)
    }
    #[cfg(windows)]
    {
        let h = child.raw_handle()?;
        let job = lemmata_env::proc::JobHandle::new().ok()?;
        // SAFETY: `child` is a live `tokio::process::Child` whose handle remains open until
        // `child` is awaited/dropped.
        unsafe { job.assign_raw(h) }.ok()?;
        Some(lemmata_env::proc::TreeGuard::from_job(job))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = child;
        None
    }
}

/// Runs one command to the end, killing it and its children on timeout or
/// cancel. `None` means it could not be started.
pub async fn run_step(
    mut cmd: Command,
    limit: Duration,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Option<Status>, Error> {
    // Preserve any custom PATH already prepared by `set_path` so `lemmata_env::host` doesn't
    // overwrite `bin_dir` / `perl_dir` when running inside an AppImage.
    let custom_path = cmd
        .as_std()
        .get_envs()
        .find(|(k, _)| *k == std::ffi::OsStr::new("PATH"))
        .and_then(|(_, v)| v.map(std::ffi::OsStr::to_os_string));
    // Every TeX tool starts here: with the user's environment, not an AppImage's.
    lemmata_env::host(cmd.as_std_mut());
    if let Some(p) = custom_path {
        cmd.env("PATH", p);
    }
    cmd.kill_on_drop(true);
    lemmata_env::proc::isolate(cmd.as_std_mut());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let program = Path::new(cmd.as_std().get_program())
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut child = match lemmata_env::proc::retry_executable_busy(|| cmd.spawn()) {
        Ok(c) => c,
        Err(e) => return Err(Error::SpawnTool(program, e)),
    };
    let mut guard = attach_tree_guard(&child);
    let step_started = Instant::now();
    let deadline = tokio::time::Instant::now() + limit;
    // A dropped sender is not a cancel: only an explicit send stops the step.
    let mut cancel_armed = true;
    let status = loop {
        let cancel_now = &mut *cancel;
        let wait_cancel = async move {
            if cancel_armed {
                cancel_now.await
            } else {
                std::future::pending::<Result<(), oneshot::error::RecvError>>().await
            }
        };
        tokio::select! {
            res = child.wait() => {
                if let Some(g) = guard.as_mut() {
                    g.disarm();
                }
                break match res {
                    Ok(s) if s.success() => Status::Success,
                    _ => Status::Failed,
                };
            }
            _ = tokio::time::sleep_until(deadline) => {
                stop(&mut child, guard.as_mut()).await;
                break Status::Timeout;
            }
            res = wait_cancel => match res {
                Ok(()) => {
                    stop(&mut child, guard.as_mut()).await;
                    break Status::Cancelled;
                }
                Err(_) => cancel_armed = false,
            },
        }
    };
    let ms = step_started.elapsed().as_millis() as u64;
    let name = program.strip_suffix(".exe").unwrap_or(&program).to_owned();
    // Unset outside `build_with` (format making, tests): nothing to record then.
    let _ = STEPS.try_with(|s| s.borrow_mut().push((name, ms)));
    Ok(Some(status))
}

/// How long a build gets to exit after the polite kill before it is forced.
pub const KILL_GRACE: Duration = Duration::from_secs(2);

/// Kills the child and everything it started via `lemmata_env::proc::TreeGuard` (process group on
/// Unix, Win32 Job Object on Windows with async `taskkill` fallback), without ever blocking the
/// Tokio runtime (`BD-3`).
pub async fn stop(
    child: &mut tokio::process::Child,
    guard: Option<&mut lemmata_env::proc::TreeGuard>,
) {
    let pid = child.id();
    if let Some(g) = guard {
        g.signal(false);
        #[cfg(windows)]
        {
            if tokio::time::timeout(Duration::from_millis(250), child.wait())
                .await
                .is_err()
            {
                g.signal(true);
                kill_tree_async(pid).await;
                let _ = tokio::time::timeout(KILL_GRACE, child.wait()).await;
            }
            g.disarm();
            return;
        }
        #[cfg(not(windows))]
        {
            if tokio::time::timeout(KILL_GRACE, child.wait())
                .await
                .is_err()
            {
                g.signal(true);
                let _ = tokio::time::timeout(KILL_GRACE, child.wait()).await;
            }
            // On Unix, if the leader exited on SIGTERM while a grandchild survived in the group,
            // send SIGKILL to the process group before disarming.
            #[cfg(unix)]
            if let Some(p) = pid
                && lemmata_env::proc::process_group_alive(p)
            {
                let _ = lemmata_env::proc::signal_process_group(p, true);
            }
            g.disarm();
        }
    } else {
        #[cfg(unix)]
        if let Some(p) = pid {
            let _ = lemmata_env::proc::signal_process_group(p, false);
        }
        #[cfg(windows)]
        kill_tree_async(pid).await;
        if tokio::time::timeout(KILL_GRACE, child.wait())
            .await
            .is_err()
        {
            #[cfg(unix)]
            if let Some(p) = pid {
                let _ = lemmata_env::proc::signal_process_group(p, true);
            }
            #[cfg(windows)]
            kill_tree_async(pid).await;
            let _ = tokio::time::timeout(KILL_GRACE, child.wait()).await;
        }
    }
}

/// Async Windows `taskkill /T /F /PID` fallback when Job Object assignment was unavailable (`BD-3`).
#[cfg(windows)]
pub async fn kill_tree_async(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    let exe = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join(r"System32\taskkill.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("taskkill"));
    let mut cmd = Command::new(exe);
    cmd.args(["/T", "/F", "/PID", &pid.to_string()])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = tokio::time::timeout(KILL_GRACE, cmd.status()).await;
}
