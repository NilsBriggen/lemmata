//! Cross-platform process-tree isolation and termination helpers shared across `lemmata-tex`,
//! `lemmata-shell`, and `lemmata-cli`.
//!
//! - On Unix, [`isolate`] places the child in its own process group (`process_group(0)`), and
//!   `signal_process_group` / `kill_process_group` / [`TreeGuard`] signal `-pgid` so the
//!   child and every grandchild (such as `pdflatex` or `biber` spawned by `latexmk`, or
//!   subprocesses spawned by `latexindent`) are terminated together.
//! - On Windows, `JobHandle` wraps a Win32 Job Object configured with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` using raw `kernel32` FFI bindings (zero extra crate
//!   dependencies), ensuring the entire process tree is terminated on `JobHandle::terminate` or
//!   when the handle is dropped.

use std::io;
use std::process::{Child, Command};
use std::time::Duration;

/// Configures `cmd` so the spawned child runs in an isolated process tree.
///
/// - On Unix, calls `CommandExt::process_group(0)` so the child becomes the leader of its own
///   process group (PGID == child PID).
/// - On Windows, this is a no-op on `Command` (so it never overwrites caller `creation_flags`
///   such as `CREATE_NO_WINDOW`); attach the spawned child to a `JobHandle` or [`TreeGuard`]
///   immediately after `spawn()`.
///
/// Works for `tokio::process::Command` as well via `isolate(cmd.as_std_mut())`.
pub fn isolate(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

/// True for the error `exec` returns while the program file is still open for writing
/// somewhere else (`ETXTBSY`).
fn executable_busy(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::ExecutableFileBusy {
        return true;
    }
    #[cfg(unix)]
    {
        // ETXTBSY is 26 on every Unix we run on (Linux, macOS, the BSDs); the stable
        // ErrorKind for it exists, but older toolchains may not map the raw error.
        if e.raw_os_error() == Some(26) {
            return true;
        }
    }
    false
}

/// Runs `spawn` until it succeeds or fails with something other than `ETXTBSY`.
///
/// A program that was just written (an updated tool, or a test's fake one) can be held
/// open for writing by a child that another thread forked meanwhile: `exec` then fails
/// with `ETXTBSY` until that child execs or exits. Retry briefly instead of failing.
pub fn retry_executable_busy<T>(mut spawn: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    const TRIES: u32 = 10;
    let mut tries = 0;
    loop {
        match spawn() {
            Err(e) if executable_busy(&e) && tries < TRIES => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

/// [`Command::spawn`] with [`retry_executable_busy`] around it.
pub fn spawn(cmd: &mut Command) -> io::Result<Child> {
    retry_executable_busy(|| cmd.spawn())
}

#[cfg(unix)]
mod unix {
    use std::io;
    use std::time::{Duration, Instant};

    const SIGKILL: core::ffi::c_int = 9;
    const SIGTERM: core::ffi::c_int = 15;
    const EPERM: i32 = 1;
    const ESRCH: i32 = 3;

    // SAFETY: declares libc's `int kill(pid_t, int)` (`pid_t` is `i32` on every supported Unix
    // target); libc is always linked, and each call site documents why its arguments are valid.
    unsafe extern "C" {
        fn kill(pid: core::ffi::c_int, sig: core::ffi::c_int) -> core::ffi::c_int;
    }

    fn valid_pgid(pid: u32) -> io::Result<i32> {
        // Reject 0 (our own process group), 1 (init/systemd), and values > i32::MAX (which would
        // wrap negative and address an unintended PID when negated).
        i32::try_from(pid).ok().filter(|&p| p > 1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to signal invalid process group {pid}"),
            )
        })
    }

    /// Sends `SIGTERM` (`force == false`) or `SIGKILL` (`force == true`) to process group `-pid`.
    ///
    /// Non-blocking; suited for async callers (e.g., `lemmata-tex`) that manage their own grace
    /// timeout with `tokio::time::timeout`.
    pub fn signal_process_group(pid: u32, force: bool) -> io::Result<()> {
        let pgid = valid_pgid(pid)?;
        let sig = if force { SIGKILL } else { SIGTERM };
        // SAFETY: `kill(2)` with `-pgid` where `pgid > 1` signals only that process group.
        let rc = unsafe { kill(-pgid, sig) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) const ESRCH_CODE: i32 = ESRCH;

    pub(super) fn signal_pid(pid: u32, force: bool) -> io::Result<()> {
        let p = valid_pgid(pid)?;
        let sig = if force { SIGKILL } else { SIGTERM };
        // SAFETY: `kill(2)` with positive `p > 1` signals only that single process.
        let rc = unsafe { kill(p, sig) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Returns `true` if at least one process (including an unreaped zombie) currently exists in
    /// process group `pid`.
    pub fn process_group_alive(pid: u32) -> bool {
        let Ok(pgid) = valid_pgid(pid) else {
            return false;
        };
        // SAFETY: signal 0 performs existence/permission check only and delivers no signal.
        let rc = unsafe { kill(-pgid, 0) };
        if rc == 0 {
            return true;
        }
        io::Error::last_os_error().raw_os_error() == Some(EPERM)
    }

    /// Terminates process group `pid`: sends `SIGTERM`, waits up to `grace` (polling
    /// [`process_group_alive`]), then sends `SIGKILL` if any member remains. When `grace` is zero,
    /// sends `SIGKILL` immediately.
    ///
    /// Note: on POSIX, an exited child that has not yet been reaped with `wait`/`try_wait` remains
    /// a zombie in its process group, so `kill(-pgid, 0)` continues to report `true` until reaped.
    /// Callers holding a `std::process::Child` should prefer [`super::TreeGuard::kill_child`]
    /// (which polls `child.try_wait()`), and async callers should combine
    /// [`signal_process_group`] with `child.wait()`.
    pub fn kill_process_group(pid: u32, grace: Duration) {
        if valid_pgid(pid).is_err() {
            return;
        }
        if grace.is_zero() {
            let _ = signal_process_group(pid, true);
            return;
        }
        if let Err(e) = signal_process_group(pid, false)
            && e.raw_os_error() == Some(ESRCH)
        {
            return;
        }
        let deadline = Instant::now() + grace;
        let step = Duration::from_millis(10);
        loop {
            if !process_group_alive(pid) {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(step));
        }
        let _ = signal_process_group(pid, true);
    }
}

#[cfg(unix)]
pub use unix::{kill_process_group, process_group_alive, signal_process_group};

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::process::Child;

    type Handle = *mut c_void;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    // Verify exact Win32 ABI struct sizes and field offsets on both 64-bit and 32-bit Windows.
    #[cfg(target_pointer_width = "64")]
    const _: () = {
        use std::mem::{offset_of, size_of};
        assert!(size_of::<JobObjectBasicLimitInformation>() == 64);
        assert!(size_of::<IoCounters>() == 48);
        assert!(size_of::<JobObjectExtendedLimitInformation>() == 144);
        assert!(offset_of!(JobObjectBasicLimitInformation, per_process_user_time_limit) == 0);
        assert!(offset_of!(JobObjectBasicLimitInformation, per_job_user_time_limit) == 8);
        assert!(offset_of!(JobObjectBasicLimitInformation, limit_flags) == 16);
        assert!(offset_of!(JobObjectBasicLimitInformation, minimum_working_set_size) == 24);
        assert!(offset_of!(JobObjectBasicLimitInformation, maximum_working_set_size) == 32);
        assert!(offset_of!(JobObjectBasicLimitInformation, active_process_limit) == 40);
        assert!(offset_of!(JobObjectBasicLimitInformation, affinity) == 48);
        assert!(offset_of!(JobObjectBasicLimitInformation, priority_class) == 56);
        assert!(offset_of!(JobObjectBasicLimitInformation, scheduling_class) == 60);
        assert!(offset_of!(JobObjectExtendedLimitInformation, basic_limit_information) == 0);
        assert!(offset_of!(JobObjectExtendedLimitInformation, io_info) == 64);
        assert!(offset_of!(JobObjectExtendedLimitInformation, process_memory_limit) == 112);
        assert!(offset_of!(JobObjectExtendedLimitInformation, job_memory_limit) == 120);
        assert!(offset_of!(JobObjectExtendedLimitInformation, peak_process_memory_used) == 128);
        assert!(offset_of!(JobObjectExtendedLimitInformation, peak_job_memory_used) == 136);
    };

    #[cfg(target_pointer_width = "32")]
    const _: () = {
        use std::mem::{offset_of, size_of};
        assert!(size_of::<JobObjectBasicLimitInformation>() == 48);
        assert!(size_of::<IoCounters>() == 48);
        assert!(size_of::<JobObjectExtendedLimitInformation>() == 112);
        assert!(offset_of!(JobObjectBasicLimitInformation, per_process_user_time_limit) == 0);
        assert!(offset_of!(JobObjectBasicLimitInformation, per_job_user_time_limit) == 8);
        assert!(offset_of!(JobObjectBasicLimitInformation, limit_flags) == 16);
        assert!(offset_of!(JobObjectBasicLimitInformation, minimum_working_set_size) == 20);
        assert!(offset_of!(JobObjectBasicLimitInformation, maximum_working_set_size) == 24);
        assert!(offset_of!(JobObjectBasicLimitInformation, active_process_limit) == 28);
        assert!(offset_of!(JobObjectBasicLimitInformation, affinity) == 32);
        assert!(offset_of!(JobObjectBasicLimitInformation, priority_class) == 36);
        assert!(offset_of!(JobObjectBasicLimitInformation, scheduling_class) == 40);
        assert!(offset_of!(JobObjectExtendedLimitInformation, basic_limit_information) == 0);
        assert!(offset_of!(JobObjectExtendedLimitInformation, io_info) == 48);
        assert!(offset_of!(JobObjectExtendedLimitInformation, process_memory_limit) == 96);
        assert!(offset_of!(JobObjectExtendedLimitInformation, job_memory_limit) == 100);
        assert!(offset_of!(JobObjectExtendedLimitInformation, peak_process_memory_used) == 104);
        assert!(offset_of!(JobObjectExtendedLimitInformation, peak_job_memory_used) == 108);
    };

    // SAFETY: each declaration matches the Win32 prototype in `kernel32` (`HANDLE` = pointer,
    // `BOOL` = `i32`, `DWORD` = `u32`, `LPCWSTR` = `*const u16`), and `kernel32` is always loaded.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> Handle;
        fn SetInformationJobObject(
            h_job: Handle,
            job_object_information_class: i32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> i32;
        fn TerminateJobObject(h_job: Handle, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
    }

    /// RAII wrapper around a Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    ///
    /// Assigning a child process to this job ensures every descendant process it spawns is
    /// terminated together on [`JobHandle::terminate`] or when the `JobHandle` is dropped.
    pub struct JobHandle {
        handle: Handle,
    }

    // SAFETY: A Win32 Job Object HANDLE is a process-wide kernel object identifier; Win32 job
    // functions are thread-safe, and `CloseHandle` runs exclusively in `Drop` (`&mut self`).
    unsafe impl Send for JobHandle {}
    // SAFETY: every `&self` method (`assign_*`, `terminate`, `as_raw_handle`) only passes the
    // handle to thread-safe Win32 job calls and never mutates `JobHandle` itself.
    unsafe impl Sync for JobHandle {}

    impl JobHandle {
        /// Creates a new anonymous Win32 Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
        pub fn new() -> io::Result<Self> {
            // SAFETY: Passing NULL security attributes and NULL name creates an anonymous job
            // object owned by this process; returns NULL on failure.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            // Wrap immediately so `Drop` closes `handle` if `SetInformationJobObject` fails.
            let job = Self { handle };
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `job.handle` is a valid job handle and `info` matches
            // `JobObjectExtendedLimitInformation` (class 9) in layout and byte length.
            let ok = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&raw const info).cast::<c_void>(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }

        /// Assigns a `std::process::Child` to this job object.
        pub fn assign_child(&self, child: &Child) -> io::Result<()> {
            // SAFETY: `child.as_raw_handle()` is an open process handle owned by `child`, which the
            // `&Child` borrow keeps alive for the duration of the call.
            unsafe { self.assign_raw(child.as_raw_handle()) }
        }

        /// Assigns a raw Win32 process handle (for example from `tokio::process::Child::raw_handle`)
        /// to this job object.
        ///
        /// # Safety
        /// `process_handle` must be a valid, open Win32 process `HANDLE` with at least
        /// `PROCESS_SET_QUOTA` and `PROCESS_TERMINATE` rights (or null, which returns `InvalidInput`).
        pub unsafe fn assign_raw(&self, process_handle: RawHandle) -> io::Result<()> {
            if process_handle.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "null process handle",
                ));
            }
            // SAFETY: `self.handle` is a valid job handle and the caller guarantees
            // `process_handle` is a valid open process handle.
            let ok = unsafe { AssignProcessToJobObject(self.handle, process_handle) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Immediately terminates all processes currently associated with this job object.
        pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
            // SAFETY: `self.handle` is a valid open job handle owned by `self`.
            let ok = unsafe { TerminateJobObject(self.handle, exit_code) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Returns the underlying raw Win32 `HANDLE`.
        pub fn as_raw_handle(&self) -> RawHandle {
            self.handle
        }
    }

    impl AsRawHandle for JobHandle {
        fn as_raw_handle(&self) -> RawHandle {
            self.handle
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: `self.handle` was returned by `CreateJobObjectW` and is closed once here.
                unsafe {
                    CloseHandle(self.handle);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use windows::JobHandle;

/// Cross-platform RAII guard for a child process tree spawned after [`isolate`].
///
/// - On Unix, tracks the child's process group ID (`pid`) and kills `-pgid` on [`Self::terminate`],
///   [`Self::kill_child`], or `Drop` (unless [`Self::disarm`] was called after normal exit/wait).
/// - On Windows, holds a `JobHandle` configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so all
///   descendants die on [`Self::terminate`], [`Self::kill_child`], or `Drop`.
pub struct TreeGuard {
    #[cfg(unix)]
    pid: u32,
    #[cfg(unix)]
    disarmed: bool,
    #[cfg(windows)]
    job: Option<JobHandle>,
}

impl TreeGuard {
    /// Attaches a tree guard to a freshly spawned `std::process::Child`.
    ///
    /// On Unix, assumes [`isolate`] was called before `spawn()` so `child.id()` is the process
    /// group ID. On Windows, creates a `JobHandle` and assigns `child` to it (degrading
    /// gracefully if the OS refuses job assignment).
    pub fn attach(child: &Child) -> Self {
        #[cfg(unix)]
        {
            Self {
                pid: child.id(),
                disarmed: false,
            }
        }
        #[cfg(windows)]
        {
            let job = JobHandle::new()
                .ok()
                .and_then(|j| j.assign_child(child).ok().map(|()| j));
            Self { job }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = child;
            Self {}
        }
    }

    /// Creates a Unix tree guard from an isolated child's PID (for example from
    /// `tokio::process::Child::id()`).
    #[cfg(unix)]
    pub fn from_pid(pid: u32) -> Self {
        Self {
            pid,
            disarmed: false,
        }
    }

    /// Wraps an already-configured [`JobHandle`].
    #[cfg(windows)]
    pub fn from_job(job: JobHandle) -> Self {
        Self { job: Some(job) }
    }

    /// Creates a Windows tree guard by creating a [`JobHandle`] and assigning a raw process handle
    /// (for example from `tokio::process::Child::raw_handle()`).
    ///
    /// # Safety
    /// `process_handle` must be a valid, open Win32 process `HANDLE` (or null).
    #[cfg(windows)]
    pub unsafe fn attach_raw(process_handle: *mut core::ffi::c_void) -> Self {
        let job = JobHandle::new().ok().and_then(|j| {
            // SAFETY: caller upholds `JobHandle::assign_raw`'s handle validity contract.
            unsafe { j.assign_raw(process_handle) }.ok().map(|()| j)
        });
        Self { job }
    }

    /// Sends a non-blocking termination signal to the process tree.
    ///
    /// - On Unix: `SIGTERM` when `force == false`, `SIGKILL` when `force == true` (no-op once
    ///   [`Self::disarm`] has been called, avoiding signaling a reused PID).
    /// - On Windows: calls `TerminateJobObject` immediately.
    pub fn signal(&self, force: bool) {
        #[cfg(unix)]
        {
            if !self.disarmed {
                let _ = signal_process_group(self.pid, force);
            }
        }
        #[cfg(windows)]
        {
            let _ = force;
            if let Some(job) = &self.job {
                let _ = job.terminate(1);
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = force;
        }
    }

    /// Terminates the process tree, waiting up to `grace` between `SIGTERM` and `SIGKILL` on Unix.
    pub fn terminate(&mut self, grace: Duration) {
        #[cfg(unix)]
        {
            if !self.disarmed {
                kill_process_group(self.pid, grace);
                self.disarmed = true;
            }
        }
        #[cfg(windows)]
        {
            let _ = grace;
            if let Some(job) = &self.job {
                let _ = job.terminate(1);
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = grace;
        }
    }

    /// Terminates the entire process tree for `child` and reaps `child`.
    ///
    /// On Unix, sends `SIGTERM` to `-pgid` (falling back to `SIGTERM` on `child` if [`isolate`]
    /// was not called), polls `child.try_wait()` up to `grace` so fast exits return immediately
    /// without sleeping the full grace period, then sends `SIGKILL` to mop up any surviving leader
    /// or grandchildren before ensuring `child` is reaped. No-op once [`Self::disarm`] was called.
    pub fn kill_child(&mut self, child: &mut Child, grace: Duration) {
        #[cfg(unix)]
        {
            use std::time::Instant;
            if self.disarmed {
                return;
            }
            let mut in_own_group = true;
            if !grace.is_zero() {
                if let Err(e) = signal_process_group(self.pid, false)
                    && e.raw_os_error() == Some(unix::ESRCH_CODE)
                {
                    in_own_group = false;
                    // Either `isolate()` wasn't called or the process already exited; if `child` is
                    // still live and unreaped, send `SIGTERM` directly to `self.pid`.
                    if matches!(child.try_wait(), Ok(None)) {
                        let _ = unix::signal_pid(self.pid, false);
                    }
                }
                let deadline = Instant::now() + grace;
                let step = Duration::from_millis(10);
                loop {
                    if let Ok(Some(_)) = child.try_wait() {
                        // Leader exited; ensure no grandchild still holds the process group.
                        if in_own_group && process_group_alive(self.pid) {
                            let _ = signal_process_group(self.pid, true);
                        }
                        self.disarmed = true;
                        return;
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    std::thread::sleep(remaining.min(step));
                }
            }
            if in_own_group {
                let _ = signal_process_group(self.pid, true);
            }
            let _ = child.kill();
            let _ = child.wait();
            self.disarmed = true;
        }
        #[cfg(windows)]
        {
            let _ = grace;
            if let Some(job) = &self.job {
                let _ = job.terminate(1);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = grace;
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Disarms automatic Unix `SIGKILL` on `Drop` (call once `child.wait()` has already reaped a
    /// normally exited process, preventing signaling a potentially reused PID).
    pub fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.disarmed = true;
        }
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TreeGuard>();
};

impl Drop for TreeGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !self.disarmed {
            let _ = signal_process_group(self.pid, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn pid_alive(pid: u32) -> bool {
        let Ok(p) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: declares libc's `int kill(pid_t, int)`; libc is always linked.
        unsafe extern "C" {
            fn kill(pid: core::ffi::c_int, sig: core::ffi::c_int) -> core::ffi::c_int;
        }
        // SAFETY: signal 0 only checks whether process `p` exists.
        if unsafe { kill(p, 0) } != 0 {
            return false;
        }
        // In PID-namespace sandboxes or containers where PID 1 does not reap reparented orphans
        // promptly, a terminated grandchild remains a zombie (`Z`) for which `kill(p, 0)` still
        // returns 0. Treat zombies/dead tasks as terminated.
        #[cfg(target_os = "linux")]
        if let Ok(status) = std::fs::read_to_string(format!("/proc/{p}/status"))
            && status
                .lines()
                .any(|l| l.starts_with("State:\tZ") || l.starts_with("State:\tX"))
        {
            return false;
        }
        true
    }

    #[cfg(unix)]
    fn wait_until_dead(pid: u32, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if !pid_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        !pid_alive(pid)
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_signal_invalid_process_group_ids() {
        assert!(signal_process_group(0, false).is_err());
        assert!(signal_process_group(1, false).is_err());
        assert!(signal_process_group(u32::MAX, true).is_err());
        assert!(!process_group_alive(0));
        assert!(!process_group_alive(1));
        assert!(!process_group_alive(u32::MAX));
    }

    #[cfg(unix)]
    #[test]
    fn kill_process_group_kills_child_and_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &script]);
        isolate(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut guard = TreeGuard::attach(&child);

        // Wait until the grandchild PID file is written.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let grandchild_pid: u32 = loop {
            if let Ok(s) = std::fs::read_to_string(&pid_file)
                && let Ok(p) = s.trim().parse::<u32>()
            {
                break p;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for grandchild pid file"
            );
            std::thread::sleep(Duration::from_millis(15));
        };

        assert!(pid_alive(grandchild_pid), "grandchild should be running");
        guard.kill_child(&mut child, Duration::from_millis(200));

        assert!(
            wait_until_dead(grandchild_pid, Duration::from_secs(3)),
            "grandchild {grandchild_pid} survived process-group kill"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sigkill_kills_sigterm_ignoring_child_and_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        // Both parent shell and grandchild ignore SIGTERM; SIGKILL after grace must stop both.
        let script = format!(
            "trap '' TERM; (trap '' TERM; exec sleep 60) & echo $! > '{}'; wait",
            pid_file.display()
        );
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &script]);
        isolate(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let child_pid = child.id();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let grandchild_pid: u32 = loop {
            if let Ok(s) = std::fs::read_to_string(&pid_file)
                && let Ok(p) = s.trim().parse::<u32>()
            {
                break p;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for grandchild pid file"
            );
            std::thread::sleep(Duration::from_millis(15));
        };

        assert!(pid_alive(grandchild_pid));
        kill_process_group(child_pid, Duration::from_millis(100));
        let _ = child.wait();

        assert!(
            wait_until_dead(grandchild_pid, Duration::from_secs(3)),
            "SIGTERM-ignoring grandchild {grandchild_pid} survived SIGKILL"
        );
    }

    #[cfg(unix)]
    #[test]
    fn tree_guard_drop_cleans_up_unwaited_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &script]);
        isolate(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let guard = TreeGuard::attach(&child);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let grandchild_pid: u32 = loop {
            if let Ok(s) = std::fs::read_to_string(&pid_file)
                && let Ok(p) = s.trim().parse::<u32>()
            {
                break p;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
        };

        assert!(pid_alive(grandchild_pid));
        drop(guard);
        let _ = child.wait();

        assert!(
            wait_until_dead(grandchild_pid, Duration::from_secs(3)),
            "grandchild {grandchild_pid} survived TreeGuard drop"
        );
    }

    #[cfg(unix)]
    #[test]
    fn kill_child_returns_promptly_on_sigterm_and_mops_up_stray_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        // Leader exits on SIGTERM, while grandchild ignores SIGTERM.
        let script = format!(
            "(trap '' TERM; exec sleep 60) & echo $! > '{}'; wait",
            pid_file.display()
        );
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &script]);
        isolate(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut guard = TreeGuard::attach(&child);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let grandchild_pid: u32 = loop {
            if let Ok(s) = std::fs::read_to_string(&pid_file)
                && let Ok(p) = s.trim().parse::<u32>()
            {
                break p;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
        };

        assert!(pid_alive(grandchild_pid));
        let start = std::time::Instant::now();
        // Long grace period: leader dies on SIGTERM immediately, so kill_child must NOT sleep 5s,
        // yet must still SIGKILL the surviving SIGTERM-ignoring grandchild.
        guard.kill_child(&mut child, Duration::from_secs(5));
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "kill_child slept unnecessarily: {:?}",
            start.elapsed()
        );
        assert!(
            wait_until_dead(grandchild_pid, Duration::from_secs(3)),
            "stray grandchild {grandchild_pid} survived after leader exited"
        );
    }

    #[cfg(unix)]
    #[test]
    fn tree_guard_disarm_after_normal_exit() {
        let mut cmd = Command::new("true");
        isolate(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut guard = TreeGuard::attach(&child);
        assert!(child.wait().unwrap().success());
        guard.disarm();
        drop(guard);
    }

    #[cfg(unix)]
    #[test]
    fn disarmed_tree_guard_does_not_signal_process_group() {
        let mut cmd = Command::new("sleep");
        cmd.arg("60");
        isolate(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let pid = child.id();
        let mut guard = TreeGuard::attach(&child);
        guard.disarm();
        // Once disarmed, signal/terminate/kill_child must all be no-ops so a reused PID is never hit.
        guard.signal(true);
        guard.terminate(Duration::ZERO);
        guard.kill_child(&mut child, Duration::ZERO);
        std::thread::sleep(Duration::from_millis(50));
        assert!(pid_alive(pid), "disarmed guard signaled live process");
        // Clean up the test process cleanly.
        let _ = signal_process_group(pid, true);
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn kill_child_stops_non_isolated_child_promptly_with_sigterm() {
        // Deliberately omit `isolate(&mut cmd)` to verify fallback SIGTERM avoids sleeping full grace.
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let mut guard = TreeGuard::attach(&child);
        let start = std::time::Instant::now();
        guard.kill_child(&mut child, Duration::from_secs(5));
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "kill_child stalled on non-isolated child: {:?}",
            start.elapsed()
        );
    }

    #[cfg(windows)]
    #[test]
    fn job_handle_terminates_assigned_child() {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "ping -n 60 127.0.0.1 >nul"]);
        let mut child = cmd.spawn().unwrap();
        let job = JobHandle::new().unwrap();
        job.assign_child(&child).unwrap();
        job.terminate(1).unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
    }

    #[test]
    fn retry_executable_busy_retries_then_succeeds() {
        let mut calls = 0;
        let got = retry_executable_busy(|| {
            calls += 1;
            if calls < 3 {
                Err(io::Error::new(io::ErrorKind::ExecutableFileBusy, "busy"))
            } else {
                Ok(calls)
            }
        });
        assert_eq!(got.unwrap(), 3);
    }

    #[test]
    fn retry_executable_busy_gives_up_after_ten_tries_and_keeps_other_errors() {
        let mut calls = 0;
        let err = retry_executable_busy::<()>(|| {
            calls += 1;
            Err(io::Error::new(io::ErrorKind::ExecutableFileBusy, "busy"))
        })
        .unwrap_err();
        assert_eq!(calls, 11);
        assert_eq!(err.kind(), io::ErrorKind::ExecutableFileBusy);

        let mut calls = 0;
        let err = retry_executable_busy::<()>(|| {
            calls += 1;
            Err(io::Error::new(io::ErrorKind::NotFound, "gone"))
        })
        .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn a_raw_etxtbsy_error_counts_as_busy() {
        assert!(executable_busy(&io::Error::from_raw_os_error(26)));
        assert!(!executable_busy(&io::Error::from_raw_os_error(2)));
    }
}
