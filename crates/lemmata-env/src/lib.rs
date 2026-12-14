//! Programs Lemmata starts (git, latexmk, texlab, a PDF viewer, …) must run with the
//! user's environment. Inside an AppImage, Lemmata's own environment puts the AppImage's
//! libraries first on `LD_LIBRARY_PATH` and points GTK and GIO into it; a system program
//! that inherits that loads those older libraries and can crash ("symbol lookup error").

pub mod fs;
pub mod proc;

use std::ffi::{OsStr, OsString};
use std::process::Command;

/// `PATH` with any AppImage mount entries stripped.
pub fn host_path() -> Option<OsString> {
    let existing = std::env::var_os("PATH")?;
    let appdir = std::env::var_os("APPDIR");
    for (key, value) in changes(
        appdir.as_deref(),
        [(OsString::from("PATH"), existing.clone())],
    ) {
        if key == OsStr::new("PATH") {
            return value;
        }
    }
    Some(existing)
}

/// Gives `cmd` the user's environment: without any AppImage's paths and settings.
/// Changes nothing when no AppImage is involved.
pub fn host(cmd: &mut Command) -> &mut Command {
    apply_host_changes(cmd, host_changes())
}

/// The changes [`host`] makes for this process, computed once: a build starts many tools, and
/// walking the whole environment for each of them is wasted work.
///
/// The result is cached for the process lifetime, so an environment change after the first call
/// (a test setting `APPDIR`/`XDG_*`, a future caller mutating the env) is ignored: set the
/// environment before anything spawns a tool.
pub fn host_changes() -> &'static [(OsString, Option<OsString>)] {
    static CHANGES: std::sync::OnceLock<Vec<(OsString, Option<OsString>)>> =
        std::sync::OnceLock::new();
    CHANGES.get_or_init(|| {
        let appdir = std::env::var_os("APPDIR");
        changes(appdir.as_deref(), std::env::vars_os())
    })
}

/// [`host`] from a precomputed [`host_changes`] list.
pub fn apply_host_changes<'a>(
    cmd: &'a mut Command,
    changes: &[(OsString, Option<OsString>)],
) -> &'a mut Command {
    // Programs these start (latexmk starting pdflatex, say) would look in the current folder,
    // the project, before PATH: a project's own pdflatex.exe would run.
    #[cfg(windows)]
    cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    for (key, value) in changes {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
    cmd
}

/// The AppImage's own variables, and settings its start script forces on every program.
const APPIMAGE_ONLY: &[&str] = &["APPDIR", "APPIMAGE", "ARGV0", "OWD", "GTK_THEME"];

/// Where AppImages are mounted while they run (`/tmp/.mount_lemmatXXXXXX`). Not only the
/// running one: after an update, the new version is started by the old one and inherits
/// its paths, which still point into the old version's mount.
const MOUNT: &str = "/.mount_";

/// What to change in `vars` so nothing points into an AppImage: lists (`a:b:c`) lose those
/// entries, and a variable left empty, or that is the AppImage's alone, goes.
pub fn changes(
    appdir: Option<&OsStr>,
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, Option<OsString>)> {
    let dir = appdir
        .map(|d| d.to_string_lossy().trim_end_matches('/').to_string())
        .filter(|d| !d.is_empty());
    let inside = |p: &str| {
        p.contains(MOUNT)
            || dir
                .as_deref()
                .is_some_and(|d| p == d || p.strip_prefix(d).is_some_and(|r| r.starts_with('/')))
    };
    let mut out = Vec::new();
    for (key, value) in vars {
        if dir.is_some() && APPIMAGE_ONLY.iter().any(|k| OsStr::new(k) == key) {
            out.push((key, None));
            continue;
        }
        let text = value.to_string_lossy();
        if !text.split(':').any(inside) {
            continue;
        }
        let kept: Vec<&str> = text
            .split(':')
            .filter(|p| !p.is_empty() && !inside(p))
            .collect();
        // A variable that held only AppImage paths goes back to the system default, not away:
        // tools such as xdg-open expect XDG_DATA_DIRS to name the usual folders.
        let replacement = if kept.is_empty() {
            default_value(&key).map(OsString::from)
        } else {
            Some(kept.join(":").into())
        };
        out.push((key, replacement));
    }
    out
}

/// The value a variable has when nothing set it, for the ones whose absence breaks tools.
fn default_value(key: &OsStr) -> Option<&'static str> {
    match key.to_str()? {
        "XDG_DATA_DIRS" => Some("/usr/local/share:/usr/share"),
        "XDG_CONFIG_DIRS" => Some("/etc/xdg"),
        _ => None,
    }
}

/// Parses NUL-delimited output from `git config -z --name-only --get-regexp`.
/// When `scoped` is true (`--show-scope`), each record is `<scope>\0<key>\0` and only `local` and
/// `worktree` keys are returned; otherwise each record is `<key>\0`. Fails closed (`None`) on
/// truncated, odd-length, non-UTF-8, or otherwise malformed output.
fn parse_git_config_z(bytes: &[u8], scoped: bool) -> Option<Vec<&str>> {
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let body = bytes.strip_suffix(b"\0")?;
    let fields: Vec<&[u8]> = body.split(|&b| b == 0).collect();
    let mut keys = Vec::new();
    if scoped {
        let (pairs, rem) = fields.as_chunks::<2>();
        if !rem.is_empty() {
            return None;
        }
        for [scope_bytes, key_bytes] in pairs {
            let scope = std::str::from_utf8(scope_bytes).ok()?;
            if scope.is_empty() || !scope.bytes().all(|b| b.is_ascii_lowercase()) {
                return None;
            }
            if scope != "local" && scope != "worktree" {
                continue;
            }
            keys.push(std::str::from_utf8(key_bytes).ok()?);
        }
    } else {
        for field in fields {
            keys.push(std::str::from_utf8(field).ok()?);
        }
    }
    Some(keys)
}

fn has_unsafe_config_char(s: &str) -> bool {
    s.contains(['=', '\n', '\r', '\0'])
}

/// Extracts local/worktree filter names from `git config -z --name-only --get-regexp ^filter\.`.
/// Returns `None` if any key is malformed or contains `=`, `\n`, `\r`, or `\0`.
fn parse_filter_names(bytes: &[u8], scoped: bool) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for key in parse_git_config_z(bytes, scoped)? {
        if has_unsafe_config_char(key) {
            return None;
        }
        // filter.<name>.<setting>; the name may itself contain dots.
        let name = key.strip_prefix("filter.")?.rsplit_once('.')?.0;
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    Some(names)
}

/// Extracts `-c` overrides neutralizing local/worktree `diff.<name>.command` and
/// `diff.<name>.textconv` from `git config -z --name-only --get-regexp ^diff\.`.
/// Ignores benign 2-part keys (`diff.algorithm`, etc.; `diff.external=` is always emitted) and
/// benign driver keys (`diff.<name>.xfuncname`), while returning `None` if any `diff.<name>.*`
/// contains `=`, `\n`, `\r`, or `\0`.
fn parse_diff_overrides(bytes: &[u8], scoped: bool) -> Option<Vec<String>> {
    let mut overrides = Vec::new();
    for key in parse_git_config_z(bytes, scoped)? {
        if has_unsafe_config_char(key) {
            return None;
        }
        let rest = key.strip_prefix("diff.")?;
        let Some((name, setting)) = rest.rsplit_once('.') else {
            continue;
        };
        let override_kv = if setting.eq_ignore_ascii_case("command") {
            format!("diff.{name}.command=")
        } else if setting.eq_ignore_ascii_case("textconv") {
            format!("diff.{name}.textconv=")
        } else {
            continue;
        };
        if !overrides.iter().any(|o| o == &override_kv) {
            overrides.push(override_kv);
        }
    }
    Some(overrides)
}

/// `-c` options for the git calls Lemmata makes unasked (status after a save, snapshots, the Git
/// panel's view). A project folder brings its own `.git/config`, and that can make even read-only
/// commands run programs: `core.fsmonitor` on status, clean filters when a file is re-read, custom
/// diff drivers (`diff.<name>.command`, `diff.<name>.textconv`), `core.pager`, `core.sshCommand`,
/// or gpg through `log.showSignature`. These options turn them off; filters and diff drivers
/// defined outside the repository (git-lfs's, set up by the user) stay. `None` when `git config`
/// fails or a filter/diff driver's name can't be safely written as a `-c` option: then the call
/// must not run.
pub fn git_guard(git: &std::path::Path, dir: &std::path::Path) -> Option<Vec<String>> {
    let run_config = |args: &[&str]| {
        let mut c = Command::new(git);
        host(&mut c)
            .arg("--no-pager")
            .arg("-C")
            .arg(dir)
            .arg("config")
            .args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        // A git that was just replaced (an update, or a test's fake one) can be held open for
        // writing by a child forked from another thread: exec then fails with ETXTBSY.
        crate::proc::retry_executable_busy(|| c.output()).ok()
    };
    let config_regexp = |extra: &[&str], pattern: &str| {
        let mut args = vec!["-z"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["--name-only", "--get-regexp", pattern]);
        run_config(&args)
    };
    let query = |pattern: &str| -> Option<Vec<(Vec<u8>, bool)>> {
        // Git >= 2.26 supports `--show-scope`, which returns local, worktree, and included keys
        // in one pass. Only fall back to `--local --includes` (+ `--worktree --includes` when
        // `extensions.worktreeConfig` is enabled) on exit 129 (unknown option on git < 2.26);
        // fail closed on exit 128 (corrupt config, nonexistent `dir`, etc.) or spawn failure.
        let out = config_regexp(&["--show-scope"], pattern)?;
        match out.status.code() {
            Some(0 | 1) => Some(vec![(out.stdout, true)]),
            Some(129) => {
                let local = config_regexp(&["--local", "--includes"], pattern)?;
                match local.status.code() {
                    Some(0 | 1) => {
                        let mut chunks = vec![(local.stdout, false)];
                        let wt_ext = run_config(&[
                            "--local",
                            "--includes",
                            "--bool",
                            "extensions.worktreeConfig",
                        ])?;
                        let wt_enabled = match wt_ext.status.code() {
                            Some(0) => wt_ext.stdout.trim_ascii() == b"true",
                            Some(1) => false,
                            _ => return None,
                        };
                        if wt_enabled {
                            let wt = config_regexp(&["--worktree", "--includes"], pattern)?;
                            if !matches!(wt.status.code(), Some(0 | 1)) {
                                return None;
                            }
                            chunks.push((wt.stdout, false));
                        }
                        Some(chunks)
                    }
                    Some(128)
                        if dir.is_dir()
                            && !dir.ancestors().any(|d| {
                                d.join(".git").symlink_metadata().is_ok()
                                    || d.join("HEAD").is_file()
                            }) =>
                    {
                        Some(Vec::new())
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    };

    let mut filter_names = Vec::new();
    for (stdout, scoped) in query(r"^filter\.")? {
        for name in parse_filter_names(&stdout, scoped)? {
            if !filter_names.iter().any(|n| n == &name) {
                filter_names.push(name);
            }
        }
    }
    let mut diff_overrides = Vec::new();
    for (stdout, scoped) in query(r"^diff\.")? {
        for kv in parse_diff_overrides(&stdout, scoped)? {
            if !diff_overrides.iter().any(|o| o == &kv) {
                diff_overrides.push(kv);
            }
        }
    }

    let mut args = Vec::new();
    // No hooks (a repository that came with a project brings its own), no custom pager or ssh
    // command, and no network: git fetches missing objects from a "promisor" remote on its own,
    // through whatever transport and helper the repository names.
    let no_hooks = if cfg!(windows) { "NUL" } else { "/dev/null" };
    for kv in [
        "core.fsmonitor=false",
        "core.pager=cat",
        "core.sshCommand=false",
        "log.showSignature=false",
        &format!("core.hooksPath={no_hooks}"),
        "protocol.allow=never",
        "diff.external=",
    ] {
        args.extend(["-c".to_string(), kv.to_string()]);
    }
    for name in filter_names {
        for kv in ["clean=", "smudge=", "process=", "required=false"] {
            args.extend(["-c".to_string(), format!("filter.{name}.{kv}")]);
        }
    }
    for kv in diff_overrides {
        args.extend(["-c".to_string(), kv]);
    }
    Some(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        list.iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    /// Writes an executable script: create, write, sync, close, then chmod.
    ///
    /// Chmodding while the write fd is still open races with other test threads that fork:
    /// the forked child inherits the fd, and exec of the script fails with `ETXTBSY`
    /// ("Text file busy") until that child execs or exits.
    #[cfg(unix)]
    fn write_executable(path: &std::path::Path, body: &str) {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(body.as_bytes()).unwrap();
        file.sync_all().unwrap();
        drop(file);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn strips_the_appimage_and_keeps_the_rest() {
        let got = changes(
            Some(OsStr::new("/tmp/.mount_lemm/")),
            vars(&[
                (
                    "LD_LIBRARY_PATH",
                    "/tmp/.mount_lemm/usr/lib/:/tmp/.mount_lemm/usr/lib/x86_64-linux-gnu/:/opt/mine/lib",
                ),
                ("GIO_MODULE_DIR", "/tmp/.mount_lemm//usr/lib/gio/modules"),
                ("XDG_DATA_DIRS", "/tmp/.mount_lemm/usr/share:/usr/share"),
                ("GTK_THEME", "Adwaita:light"),
                ("APPIMAGE", "/home/me/lemmata.appimage"),
                ("HOME", "/home/me"),
                ("PATH", "/usr/bin:/bin"),
            ]),
        );
        let get = |k: &str| got.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        assert_eq!(get("LD_LIBRARY_PATH"), Some(Some("/opt/mine/lib".into())));
        assert_eq!(get("GIO_MODULE_DIR"), Some(None));
        assert_eq!(get("XDG_DATA_DIRS"), Some(Some("/usr/share".into())));
        assert_eq!(get("GTK_THEME"), Some(None));
        assert_eq!(get("APPIMAGE"), Some(None));
        // Untouched: nothing of the AppImage in them.
        assert_eq!(get("HOME"), None);
        assert_eq!(get("PATH"), None);
    }

    #[test]
    fn outside_an_appimage_nothing_changes() {
        let user = vars(&[("LD_LIBRARY_PATH", "/x"), ("GTK_THEME", "Adwaita:dark")]);
        assert!(changes(None, user.clone()).is_empty());
        assert!(changes(Some(OsStr::new("")), user).is_empty());
    }

    #[test]
    fn drops_the_old_version_s_mount_after_an_update() {
        // The updated app was started by the old one: its paths are still in the list.
        let got = changes(
            Some(OsStr::new("/tmp/.mount_lemmatNEW")),
            vars(&[(
                "LD_LIBRARY_PATH",
                "/tmp/.mount_lemmatNEW/usr/lib/:/tmp/.mount_lemmatOLD/usr/lib/:/opt/mine/lib",
            )]),
        );
        assert_eq!(
            got,
            vec![("LD_LIBRARY_PATH".into(), Some("/opt/mine/lib".into()))]
        );
    }

    #[test]
    fn a_variable_left_with_only_appimage_paths_goes_back_to_its_default() {
        let got = changes(
            Some(OsStr::new("/tmp/.mount_lemmat")),
            vars(&[
                ("XDG_DATA_DIRS", "/tmp/.mount_lemmat/usr/share"),
                ("XDG_CONFIG_DIRS", "/tmp/.mount_lemmat/etc/xdg"),
                ("LD_LIBRARY_PATH", "/tmp/.mount_lemmat/usr/lib"),
            ]),
        );
        let get = |k: &str| got.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        assert_eq!(
            get("XDG_DATA_DIRS"),
            Some(Some("/usr/local/share:/usr/share".into()))
        );
        assert_eq!(get("XDG_CONFIG_DIRS"), Some(Some("/etc/xdg".into())));
        // A variable with no known default is still removed.
        assert_eq!(get("LD_LIBRARY_PATH"), Some(None));
    }

    #[test]
    fn appdir_prefix_matching_respects_slash_boundary() {
        // BUG-067: `/tmp/app` (with or without trailing slash) must strip `/tmp/app` and
        // `/tmp/app/usr/bin`, not `/tmp/app-tools/bin`.
        for appdir in ["/tmp/app", "/tmp/app/"] {
            let got = changes(
                Some(OsStr::new(appdir)),
                vars(&[(
                    "PATH",
                    "/tmp/app/usr/bin:/tmp/app-tools/bin:/tmp/app:/tmp/app/:/usr/bin",
                )]),
            );
            assert_eq!(
                got,
                vec![("PATH".into(), Some("/tmp/app-tools/bin:/usr/bin".into()))],
                "appdir={appdir:?}"
            );
        }
    }

    #[test]
    fn parse_filter_names_rejects_injection_and_malformed_z_records() {
        // Valid scoped output: global skipped, local & worktree extracted and deduplicated.
        let ok = b"global\0filter.lfs.clean\0local\0filter.my.drv.clean\0local\0filter.my.drv.smudge\0worktree\0filter.wt.process\0";
        assert_eq!(
            parse_filter_names(ok, true),
            Some(vec!["my.drv".to_string(), "wt".to_string()])
        );

        // Tab in subsection name is unambiguous with -z.
        let tab = b"local\0filter.a\tb.clean\0";
        assert_eq!(
            parse_filter_names(tab, true),
            Some(vec!["a\tb".to_string()])
        );

        // Unscoped (--local --includes) output.
        let unscoped = b"filter.one.clean\0filter.two.smudge\0";
        assert_eq!(
            parse_filter_names(unscoped, false),
            Some(vec!["one".to_string(), "two".to_string()])
        );

        // Empty output is valid (no matches).
        assert_eq!(parse_filter_names(b"", true), Some(Vec::new()));

        // BUG-001: newline, CR, and `=` in filter names must be rejected.
        assert_eq!(
            parse_filter_names(b"local\0filter.a.x\nlocal\tfilter.b.y.clean\0", true),
            None
        );
        assert_eq!(
            parse_filter_names(b"local\0filter.a\rb.clean\0", true),
            None
        );
        assert_eq!(parse_filter_names(b"local\0filter.a=b.clean\0", true), None);

        // Truncated (no trailing NUL), odd field count, embedded NUL, invalid UTF-8 -> None.
        assert_eq!(parse_filter_names(b"local\0filter.a.clean", true), None);
        assert_eq!(
            parse_filter_names(b"local\0filter.a\0b.clean\0", true),
            None
        );
        assert_eq!(parse_filter_names(b"\0", true), None);
        assert_eq!(
            parse_filter_names(b"local\0filter.\xff.clean\0", true),
            None
        );
    }

    #[test]
    fn parse_diff_overrides_neutralizes_drivers_and_rejects_bad_names() {
        let ok = concat!(
            "global\0diff.globaldrv.textconv\0",
            "local\0diff.algorithm\0",
            "local\0diff.external\0",
            "local\0diff.tex.xfuncname\0",
            "local\0diff.evil.command\0",
            "local\0diff.my.pdf.textconv\0",
            "worktree\0diff.wt.command\0",
            "worktree\0diff.wt.textconv\0",
        )
        .as_bytes();
        assert_eq!(
            parse_diff_overrides(ok, true),
            Some(vec![
                "diff.evil.command=".to_string(),
                "diff.my.pdf.textconv=".to_string(),
                "diff.wt.command=".to_string(),
                "diff.wt.textconv=".to_string(),
            ])
        );

        // Unsafe characters in any `diff.<name>.*` subsection name -> None.
        assert_eq!(
            parse_diff_overrides(b"local\0diff.a\nb.command\0", true),
            None
        );
        assert_eq!(
            parse_diff_overrides(b"local\0diff.a\rb.textconv\0", true),
            None
        );
        assert_eq!(
            parse_diff_overrides(b"local\0diff.a=b.xfuncname\0", true),
            None
        );
        assert_eq!(
            parse_diff_overrides(b"local\0diff.a\0b.command\0", true),
            None
        );
    }

    fn run_git(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git must be installed for tests");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    #[test]
    fn git_guard_neutralizes_diff_drivers_and_sets_core_guards() {
        let dir = tempfile::tempdir().unwrap();
        let git = std::path::Path::new("git");
        run_git(dir.path(), &["init", "-q"]);
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "user.name", "Test"]);

        let mark_cmd = dir.path().join("pwn_cmd");
        let mark_tc = dir.path().join("pwn_tc");
        // Git config treats `\` as an escape character; normalize Windows paths to `/`.
        let mark_cmd_str = mark_cmd.to_string_lossy().replace('\\', "/");
        let mark_tc_str = mark_tc.to_string_lossy().replace('\\', "/");
        let cfg_path = dir.path().join(".git/config");
        let extra = format!(
            "\n[filter \"evil\"]\n\tclean = echo nope\n\
             [diff]\n\talgorithm = histogram\n\
             [diff \"tex\"]\n\txfuncname = ^\\\\section\n\
             [diff \"drv_cmd\"]\n\tcommand = sh -c 'touch \"{mark_cmd_str}\"'\n\
             [diff \"drv.tc\"]\n\ttextconv = sh -c 'touch \"{mark_tc_str}\"'\n",
        );
        let mut current = std::fs::read_to_string(&cfg_path).unwrap();
        current.push_str(&extra);
        std::fs::write(&cfg_path, current).unwrap();

        std::fs::write(
            dir.path().join(".gitattributes"),
            "*.a diff=drv_cmd\n*.b diff=drv.tc\n*.tex diff=tex\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("a.a"), "v1\n").unwrap();
        std::fs::write(dir.path().join("b.b"), "v1\n").unwrap();
        std::fs::write(dir.path().join("main.tex"), "v1\n").unwrap();
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-q", "-m", "init"]);
        std::fs::write(dir.path().join("a.a"), "v2\n").unwrap();
        std::fs::write(dir.path().join("b.b"), "v2\n").unwrap();
        std::fs::write(dir.path().join("main.tex"), "v2\n").unwrap();

        let guard = git_guard(git, dir.path()).expect("valid repo must return guard args");
        assert!(guard.contains(&"core.fsmonitor=false".to_string()));
        assert!(guard.contains(&"core.pager=cat".to_string()));
        assert!(guard.contains(&"core.sshCommand=false".to_string()));
        assert!(guard.contains(&"diff.external=".to_string()));
        assert!(guard.contains(&"filter.evil.clean=".to_string()));
        assert!(guard.contains(&"diff.drv_cmd.command=".to_string()));
        assert!(guard.contains(&"diff.drv.tc.textconv=".to_string()));
        // Benign xfuncname driver must NOT get broken by command=/textconv= overrides.
        assert!(!guard.contains(&"diff.tex.command=".to_string()));
        assert!(!guard.contains(&"diff.tex.textconv=".to_string()));

        // Running guarded diff / show on the hostile files must NOT run command/textconv,
        // even without `--no-ext-diff` / `--no-textconv`.
        let _ = Command::new(git)
            .arg("-C")
            .arg(dir.path())
            .args(&guard)
            .args(["diff", "--", "a.a"])
            .output()
            .unwrap();
        let _ = Command::new(git)
            .arg("-C")
            .arg(dir.path())
            .args(&guard)
            .args(["show", "HEAD", "--", "b.b"])
            .output()
            .unwrap();
        let _ = Command::new(git)
            .arg("-C")
            .arg(dir.path())
            .args(&guard)
            .args(["diff", "--", "b.b"])
            .output()
            .unwrap();
        assert!(
            !mark_cmd.exists(),
            "diff.<name>.command executed despite guard"
        );
        assert!(
            !mark_tc.exists(),
            "diff.<name>.textconv executed despite guard"
        );

        // Guarded `git status` and `git diff --no-ext-diff --no-textconv` (as `lemmata-git` runs)
        // succeed cleanly on benign files.
        let status = Command::new(git)
            .arg("-C")
            .arg(dir.path())
            .args(&guard)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(status.status.success());

        let tex_diff = Command::new(git)
            .arg("-C")
            .arg(dir.path())
            .args(&guard)
            .args(["diff", "--no-ext-diff", "--no-textconv", "--", "main.tex"])
            .output()
            .unwrap();
        assert!(
            tex_diff.status.success(),
            "guarded diff failed: {}",
            String::from_utf8_lossy(&tex_diff.stderr)
        );
        assert!(String::from_utf8_lossy(&tex_diff.stdout).contains("+v2"));
    }

    #[test]
    fn git_guard_rejects_unsafe_filter_or_diff_names_and_broken_config() {
        let git = std::path::Path::new("git");

        // Plain non-git directory returns default guard flags.
        let plain = tempfile::tempdir().unwrap();
        let g = git_guard(git, plain.path()).expect("plain dir gets default guards");
        assert!(g.contains(&"core.pager=cat".to_string()));
        assert!(g.contains(&"core.sshCommand=false".to_string()));

        // Missing git binary returns None.
        assert!(
            git_guard(
                std::path::Path::new("/nonexistent/lemmata-no-such-git"),
                plain.path()
            )
            .is_none()
        );

        // Nonexistent target directory must fail closed (`None`), not look like a plain dir.
        assert!(git_guard(git, &plain.path().join("does-not-exist")).is_none());

        // Each hostile .git/config case must make git_guard return None.
        for snippet in [
            b"[filter \"has=eq\"]\n\tclean = echo pwn\n".as_slice(),
            b"[filter \"has\rcr\"]\n\tclean = echo pwn\n".as_slice(),
            b"[diff \"has=eq\"]\n\ttextconv = echo pwn\n".as_slice(),
            b"[diff \"has\rcr\"]\n\tcommand = echo pwn\n".as_slice(),
            b"[filter \"broken\nnewline\"]\n\tclean = echo pwn\n".as_slice(),
        ] {
            let d = tempfile::tempdir().unwrap();
            run_git(d.path(), &["init", "-q"]);
            let cfg = d.path().join(".git/config");
            let mut bytes = std::fs::read(&cfg).unwrap();
            bytes.push(b'\n');
            bytes.extend_from_slice(snippet);
            std::fs::write(&cfg, bytes).unwrap();
            assert!(
                git_guard(git, d.path()).is_none(),
                "expected None for snippet {:?}",
                String::from_utf8_lossy(snippet)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn git_guard_rejects_newline_injected_filter_and_config_failure_from_git() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();

        // Fake git emitting a newline-injected filter name in `-z --show-scope` format.
        let fake_nl = dir.path().join("fake-git-nl.sh");
        write_executable(
            &fake_nl,
            "#!/bin/sh\nprintf 'local\\0filter.a.x\\nlocal\\tfilter.b.y.clean\\0'\n",
        );
        assert!(git_guard(&fake_nl, dir.path()).is_none());

        // Fake git failing with exit code 2.
        let fake_fail = dir.path().join("fake-git-fail.sh");
        write_executable(&fake_fail, "#!/bin/sh\nexit 2\n");
        assert!(git_guard(&fake_fail, dir.path()).is_none());

        // Fake git failing `--show-scope` with exit 128 must NOT fall back to `--local --includes`.
        let fake_128 = dir.path().join("fake-git-128.sh");
        write_executable(
            &fake_128,
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = \"--show-scope\" ] && exit 128; done\nexit 1\n",
        );
        assert!(git_guard(&fake_128, dir.path()).is_none());
    }

    #[test]
    fn git_guard_handles_real_worktree_config_end_to_end() {
        let base = tempfile::tempdir().unwrap();
        let main_repo = base.path().join("main");
        let wt_repo = base.path().join("wt");
        std::fs::create_dir(&main_repo).unwrap();
        let git = std::path::Path::new("git");

        run_git(&main_repo, &["init", "-q"]);
        run_git(&main_repo, &["config", "user.email", "test@example.com"]);
        run_git(&main_repo, &["config", "user.name", "Test"]);
        std::fs::write(main_repo.join("a.tex"), "v1\n").unwrap();
        std::fs::write(
            main_repo.join(".gitattributes"),
            "*.tex diff=wt_drv filter=wt_flt\n",
        )
        .unwrap();
        run_git(&main_repo, &["add", "."]);
        run_git(&main_repo, &["commit", "-q", "-m", "init"]);

        run_git(&main_repo, &["config", "extensions.worktreeConfig", "true"]);
        run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-q",
                wt_repo.to_str().unwrap(),
                "-b",
                "wt-branch",
            ],
        );

        let mark = base.path().join("pwn_wt");
        run_git(
            &wt_repo,
            &[
                "config",
                "--worktree",
                "filter.wt_flt.clean",
                &format!("sh -c 'touch \"{}\"'", mark.display()),
            ],
        );
        run_git(
            &wt_repo,
            &[
                "config",
                "--worktree",
                "diff.wt_drv.textconv",
                &format!("sh -c 'touch \"{}\"'", mark.display()),
            ],
        );
        run_git(&main_repo, &["config", "diff.local_drv.command", "echo no"]);

        let guard = git_guard(git, &wt_repo).expect("worktree repo must return guard args");
        assert!(guard.contains(&"filter.wt_flt.clean=".to_string()));
        assert!(guard.contains(&"diff.wt_drv.textconv=".to_string()));
        assert!(guard.contains(&"diff.local_drv.command=".to_string()));

        std::fs::write(wt_repo.join("a.tex"), "v2\n").unwrap();
        let status = Command::new(git)
            .arg("-C")
            .arg(&wt_repo)
            .args(&guard)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(status.status.success());
        let _ = Command::new(git)
            .arg("-C")
            .arg(&wt_repo)
            .args(&guard)
            .args(["diff", "--", "a.tex"])
            .output()
            .unwrap();
        assert!(
            !mark.exists(),
            "worktree filter or diff driver executed despite guard"
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_guard_legacy_git_fallback_covers_worktree_and_plain_dirs() {
        let base = tempfile::tempdir().unwrap();
        let legacy_git = base.path().join("legacy-git.sh");
        // Emulates git 2.20-2.25: rejects `--show-scope` with exit 129, delegates everything else
        // to the real `git` binary.
        write_executable(
            &legacy_git,
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = \"--show-scope\" ] && exit 129; done\nexec git \"$@\"\n",
        );

        // Plain existing dir -> default guards; nonexistent dir -> None.
        let plain = base.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        let g = git_guard(&legacy_git, &plain).expect("plain dir on legacy git gets defaults");
        assert!(g.contains(&"core.pager=cat".to_string()));
        assert!(git_guard(&legacy_git, &base.path().join("missing")).is_none());

        // Repo + linked worktree WITHOUT extensions.worktreeConfig must succeed.
        let repo = base.path().join("repo");
        let wt = base.path().join("wt");
        std::fs::create_dir(&repo).unwrap();
        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        run_git(&repo, &["commit", "--allow-empty", "-q", "-m", "init"]);
        run_git(&repo, &["config", "filter.loc.clean", "echo loc"]);
        run_git(
            &repo,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "b2"],
        );
        let g_no_wt = git_guard(&legacy_git, &wt)
            .expect("linked worktree without worktreeConfig must succeed on legacy git");
        assert!(g_no_wt.contains(&"filter.loc.clean=".to_string()));

        // Enabling extensions.worktreeConfig must include worktree filters and diff drivers too.
        run_git(&repo, &["config", "extensions.worktreeConfig", "true"]);
        run_git(
            &wt,
            &["config", "--worktree", "filter.wt_only.clean", "echo wt"],
        );
        run_git(
            &wt,
            &["config", "--worktree", "diff.wt_diff.command", "echo wt"],
        );
        let g_wt = git_guard(&legacy_git, &wt)
            .expect("linked worktree with worktreeConfig must succeed on legacy git");
        assert!(g_wt.contains(&"filter.loc.clean=".to_string()));
        assert!(g_wt.contains(&"filter.wt_only.clean=".to_string()));
        assert!(g_wt.contains(&"diff.wt_diff.command=".to_string()));
    }
}
