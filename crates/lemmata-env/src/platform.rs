//! Everything that differs between Windows, macOS and the other Unixes, in one place.
//!
//! Callers ask this module a question ("what is the null device?", "where does the app keep
//! its data?") instead of writing `cfg!(windows)` branches of their own. Each answer that
//! depends on the OS is computed by a function that takes the [`Os`] as an argument, so the
//! tests can cover all three on any host.
//!
//! What stays out: code that needs `std::os::unix` / `std::os::windows` APIs (signals, job
//! objects, symlink permissions). Those are `#[cfg]`-gated items, not values, and live next
//! to the code that uses them (see [`crate::proc`] for process trees).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The operating systems Lemmata has different behaviour for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    MacOs,
    /// Linux and every other Unix.
    Linux,
}

/// The OS this binary was built for.
pub const OS: Os = if cfg!(windows) {
    Os::Windows
} else if cfg!(target_os = "macos") {
    Os::MacOs
} else {
    Os::Linux
};

pub const IS_WINDOWS: bool = cfg!(windows);
pub const IS_MACOS: bool = cfg!(target_os = "macos");
pub const IS_UNIX: bool = cfg!(unix);

/// Whether the file system folds case (NTFS and the default APFS do), so `Main.tex` and
/// `main.tex` name one file.
pub const CASE_INSENSITIVE_FS: bool = OS.case_insensitive_fs();

/// The file a program writes to when its output should be thrown away, as a path on the
/// command line (`core.hooksPath=…`, `latexindent -g …`).
pub const NULL_DEVICE: &str = OS.null_device();

impl Os {
    pub const fn case_insensitive_fs(self) -> bool {
        matches!(self, Os::Windows | Os::MacOs)
    }

    pub const fn null_device(self) -> &'static str {
        match self {
            Os::Windows => "NUL",
            Os::MacOs | Os::Linux => "/dev/null",
        }
    }
}

/// `CREATE_NO_WINDOW`: a console program started by a GUI program gets no console window.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Keeps a console window from flashing up when `cmd` runs. Does nothing off Windows.
///
/// With a `tokio::process::Command`, pass `cmd.as_std_mut()`.
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// A path as TeX wants it on the command line: TeX reads the name as it is, except on
/// Windows, which wants forward slashes.
pub fn tex_path(path: &str) -> String {
    tex_path_for(OS, path)
}

fn tex_path_for(os: Os, path: &str) -> String {
    if os == Os::Windows {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

/// Whether two file names (not paths) are the same file name: case-blind on Windows only.
/// (macOS folds case too, but a name TeX or latexmk reports comes from the same file system
/// that holds it, so only Windows needs the lenient comparison.)
pub fn file_name_eq(a: &str, b: &str) -> bool {
    file_name_eq_for(OS, a, b)
}

fn file_name_eq_for(os: Os, a: &str, b: &str) -> bool {
    if os == Os::Windows {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Whether `name` holds a `:`, which Windows reserves (drive letters, alternate data
/// streams). Always false elsewhere: a colon is an ordinary character in a Unix file name.
pub fn has_reserved_colon(name: &str) -> bool {
    IS_WINDOWS && name.contains(':')
}

/// [`has_reserved_colon`] for a path's raw bytes.
pub fn bytes_have_reserved_colon(bytes: &[u8]) -> bool {
    IS_WINDOWS && bytes.contains(&b':')
}

/// The per-user folder applications keep their data in: `%APPDATA%`,
/// `~/Library/Application Support` or `$XDG_DATA_HOME` (`~/.local/share`).
/// `None` when the variables it needs are unset or empty.
pub fn user_data_dir() -> Option<PathBuf> {
    user_data_dir_for(OS, &|k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
}

fn user_data_dir_for(os: Os, var: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    match os {
        Os::Windows => var("APPDATA"),
        Os::MacOs => Some(var("HOME")?.join("Library/Application Support")),
        Os::Linux => var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share"))),
    }
}

/// Where Tectonic keeps its package cache (its own convention, which differs from
/// [`user_data_dir`]): `%LOCALAPPDATA%\TectonicProject\Tectonic`, `~/Library/Caches/Tectonic`
/// or `$XDG_CACHE_HOME/tectonic` (`~/.cache/tectonic`).
pub fn tectonic_cache_dir() -> Option<PathBuf> {
    tectonic_cache_dir_for(OS, &|k| std::env::var_os(k).map(PathBuf::from))
}

fn tectonic_cache_dir_for(os: Os, var: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    match os {
        Os::Windows => var("LOCALAPPDATA").map(|d| d.join(r"TectonicProject\Tectonic")),
        Os::MacOs => var("HOME").map(|h| h.join("Library/Caches/Tectonic")),
        Os::Linux => var("XDG_CACHE_HOME")
            .or_else(|| var("HOME").map(|h| h.join(".cache")))
            .map(|d| d.join("tectonic")),
    }
}

/// The git a PATH lookup found, if it can be used. On macOS, `/usr/bin/git` is a stub that
/// opens an install dialog when the Command Line Tools are missing, so it only counts when
/// `xcode-select -p` says they are there.
pub fn usable_git(git: PathBuf) -> Option<PathBuf> {
    usable_git_for(OS, git, || {
        Command::new("xcode-select")
            .arg("-p")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

fn usable_git_for(os: Os, git: PathBuf, tools_installed: impl FnOnce() -> bool) -> Option<PathBuf> {
    if os == Os::MacOs && git == Path::new("/usr/bin/git") {
        return tools_installed().then_some(git);
    }
    Some(git)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars<'a>(list: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<PathBuf> + 'a {
        move |k| {
            list.iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| PathBuf::from(v))
        }
    }

    #[test]
    fn the_current_os_matches_the_cfg_flags() {
        assert_eq!(OS == Os::Windows, IS_WINDOWS);
        assert_eq!(OS == Os::MacOs, IS_MACOS);
        assert_eq!(OS != Os::Windows, IS_UNIX);
        assert_eq!(NULL_DEVICE, if IS_WINDOWS { "NUL" } else { "/dev/null" });
    }

    #[test]
    fn case_folding_file_systems() {
        assert!(Os::Windows.case_insensitive_fs());
        assert!(Os::MacOs.case_insensitive_fs());
        assert!(!Os::Linux.case_insensitive_fs());
    }

    #[test]
    fn tex_wants_forward_slashes_on_windows_only() {
        assert_eq!(tex_path_for(Os::Windows, r"sub\main.tex"), "sub/main.tex");
        assert_eq!(tex_path_for(Os::Linux, r"sub\main.tex"), r"sub\main.tex");
        assert_eq!(tex_path_for(Os::MacOs, "sub/main.tex"), "sub/main.tex");
    }

    #[test]
    fn file_names_compare_case_blind_on_windows_only() {
        assert!(file_name_eq_for(Os::Windows, "Main.TEX", "main.tex"));
        assert!(!file_name_eq_for(Os::Linux, "Main.TEX", "main.tex"));
        assert!(!file_name_eq_for(Os::MacOs, "Main.TEX", "main.tex"));
        assert!(file_name_eq_for(Os::Linux, "main.tex", "main.tex"));
    }

    #[test]
    fn colon_is_reserved_on_windows_only() {
        assert_eq!(has_reserved_colon("C:x"), IS_WINDOWS);
        assert_eq!(bytes_have_reserved_colon(b"Fig: a"), IS_WINDOWS);
        assert!(!has_reserved_colon("plain"));
        assert!(!bytes_have_reserved_colon(b"plain"));
    }

    #[test]
    fn data_dir_per_os() {
        let env = vars(&[
            ("APPDATA", "/win/appdata"),
            ("HOME", "/home/me"),
            ("XDG_DATA_HOME", "/xdg/data"),
        ]);
        assert_eq!(
            user_data_dir_for(Os::Windows, &env),
            Some("/win/appdata".into())
        );
        assert_eq!(
            user_data_dir_for(Os::MacOs, &env),
            Some("/home/me/Library/Application Support".into())
        );
        assert_eq!(user_data_dir_for(Os::Linux, &env), Some("/xdg/data".into()));
        // Without XDG_DATA_HOME, the XDG default.
        let home_only = vars(&[("HOME", "/home/me")]);
        assert_eq!(
            user_data_dir_for(Os::Linux, &home_only),
            Some("/home/me/.local/share".into())
        );
        // Nothing to go on.
        let none = vars(&[]);
        for os in [Os::Windows, Os::MacOs, Os::Linux] {
            assert_eq!(user_data_dir_for(os, &none), None, "{os:?}");
        }
    }

    #[test]
    fn tectonic_cache_per_os() {
        let env = vars(&[
            ("LOCALAPPDATA", "/win/local"),
            ("HOME", "/home/me"),
            ("XDG_CACHE_HOME", "/xdg/cache"),
        ]);
        assert_eq!(
            tectonic_cache_dir_for(Os::Windows, &env),
            Some(PathBuf::from("/win/local").join(r"TectonicProject\Tectonic"))
        );
        assert_eq!(
            tectonic_cache_dir_for(Os::MacOs, &env),
            Some("/home/me/Library/Caches/Tectonic".into())
        );
        assert_eq!(
            tectonic_cache_dir_for(Os::Linux, &env),
            Some("/xdg/cache/tectonic".into())
        );
        let home_only = vars(&[("HOME", "/home/me")]);
        assert_eq!(
            tectonic_cache_dir_for(Os::Linux, &home_only),
            Some("/home/me/.cache/tectonic".into())
        );
        assert_eq!(tectonic_cache_dir_for(Os::Linux, &vars(&[])), None);
    }

    #[test]
    fn only_the_macos_git_stub_needs_the_command_line_tools() {
        let stub = PathBuf::from("/usr/bin/git");
        let never = || panic!("probe must not run");
        assert_eq!(
            usable_git_for(Os::Linux, stub.clone(), never),
            Some(stub.clone())
        );
        assert_eq!(
            usable_git_for(Os::MacOs, "/opt/homebrew/bin/git".into(), never),
            Some("/opt/homebrew/bin/git".into())
        );
        assert_eq!(usable_git_for(Os::MacOs, stub.clone(), || false), None);
        assert_eq!(usable_git_for(Os::MacOs, stub.clone(), || true), Some(stub));
    }

    #[test]
    fn no_window_leaves_the_command_usable() {
        let mut cmd = Command::new("tool");
        no_window(&mut cmd).arg("x");
        assert_eq!(cmd.get_program(), "tool");
        assert_eq!(cmd.get_args().count(), 1);
    }
}
