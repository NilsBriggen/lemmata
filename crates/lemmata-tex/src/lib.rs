//! Everything Lemmata needs from the TeX distribution: finding it, telling
//! the user how to install it, and running builds.

pub mod build;
pub mod detect;
mod format;
pub mod os;
pub mod tectonic;

pub use build::{
    BuildOptions, Outcome, PdfFreshness, Profile, Status, build, build_with, build_with_early,
    clean, is_valid_pdf, last_good_pdf, last_good_pdf_path, last_good_synctex,
    last_good_synctex_path, up_to_date, up_to_date_with_tree, usable_pdf, usable_synctex,
};
pub use detect::{Detection, Distribution, detect};
pub use format::{stop_background, stop_background_async, wait_background};

/// Helpers shared by the crate's inline test modules.
#[cfg(test)]
pub(crate) mod test_support {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, Once};

    pub(crate) use ::tempfile::*;

    /// Writes a fake executable, flushes it to disk and closes it, then makes it executable.
    ///
    /// Closing before the chmod keeps the ETXTBSY window small: a child forked by another
    /// test thread while the write handle is open would inherit it, and exec of the file
    /// would fail until that child execs or exits.
    pub(crate) fn write_exe(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
        let mut file = std::fs::File::create(path)?;
        file.write_all(contents.as_ref())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    /// Test directories still on disk, removed when the test binary exits.
    static KEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    extern "C" fn remove_kept() {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        for path in kept.drain(..) {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    /// A temporary directory that lives until the test binary exits.
    ///
    /// This TeX Live's kpathsea walks every ancestor of a TeX program's working
    /// directory when it starts, and exits fatally if a directory entry vanishes
    /// between listing it and looking it up. Tests run in parallel and drop their
    /// temporary directories all the time, so a TeX run in one test would die when
    /// another test's directory disappeared. Keeping the directories until exit
    /// leaves nothing to vanish; they are removed by an `atexit` handler.
    pub(crate) fn tempdir() -> std::io::Result<TempDir> {
        // SAFETY: declares libc's `int atexit(void (*)(void))`; libc is always linked.
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
        }
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| {
            // SAFETY: the handler only touches a static list and the filesystem,
            // and runs after the test harness has joined every test thread.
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
