//! Finds a TeX distribution. Apps launched from a desktop or the macOS Dock
//! don't inherit the shell's PATH, so besides PATH we probe the folders the
//! usual installers write to.

use crate::os::Family;
use lemmata_pkgmap::Installer;
use regex::Regex;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

/// TeX engines that can compile a document directly (even without `latexmk`).
pub const ENGINES: &[&str] = &["pdflatex", "xelatex", "lualatex"];
/// Primary engine shown as required; any engine in [`ENGINES`] still makes `tex_ready` true.
pub const REQUIRED: &[&str] = &["pdflatex"];
/// Recommended tools: `latexmk` handles multi-pass/custom builds (weighted highest when scoring
/// installations); `synctex` enables PDF ↔ source jumps; bibliography, index, and glossary tools
/// support citations and indexes.
pub const RECOMMENDED: &[&str] = &[
    "latexmk",
    "synctex",
    "biber",
    "bibtex",
    "xelatex",
    "lualatex",
    "makeindex",
    "makeglossaries",
    "makeglossaries-lite",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "name", rename_all = "lowercase")]
pub enum Distribution {
    TexLive { year: Option<u16> },
    Miktex { version: Option<String> },
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Tool {
    pub name: String,
    pub path: Option<PathBuf>,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Detection {
    /// Folder holding the TeX binaries, when one was found.
    pub bin_dir: Option<PathBuf>,
    pub distribution: Distribution,
    pub tools: Vec<Tool>,
    /// True when the app can build: at least one TeX engine was found, or Tectonic is available.
    pub ready: bool,
    /// True when any TeX engine (`pdflatex`, `xelatex`, `lualatex`) was found
    /// (`ready` also holds for Tectonic alone).
    pub tex_ready: bool,
    /// The Tectonic binary: the one Lemmata downloaded, else one on PATH.
    pub tectonic: Option<PathBuf>,
    /// TeX Live older than this gets a warning.
    pub outdated: bool,
}

impl Detection {
    pub fn tool(&self, name: &str) -> Option<&Path> {
        self.tools.iter().find(|t| t.name == name)?.path.as_deref()
    }

    /// How missing packages get installed with this TeX: the distro's
    /// package manager for TeX Live in /usr/bin, otherwise tlmgr or MiKTeX.
    pub fn installer(&self, family: Family) -> Installer<'static> {
        if matches!(self.distribution, Distribution::Miktex { .. }) {
            return Installer::Miktex;
        }
        let bin = self.bin_dir.as_deref().unwrap_or(Path::new(""));
        let distro_key = match family {
            Family::Arch | Family::Debian | Family::Fedora | Family::Suse => Some(family.key()),
            _ => None,
        };
        match distro_key {
            Some(key) if bin.starts_with("/usr/bin") => Installer::Distro(key),
            // A per-user TeX Live (e.g. ~/texlive) is writable without sudo.
            _ => Installer::Tlmgr {
                sudo: !cfg!(windows)
                    && !std::env::var_os("HOME").is_some_and(|h| bin.starts_with(h)),
            },
        }
    }
}

pub const MIN_TEXLIVE_YEAR: u16 = 2022;

fn has_any_engine(tools: &[Tool]) -> bool {
    ENGINES
        .iter()
        .any(|eng| tools.iter().any(|t| t.name == *eng && t.path.is_some()))
}

fn first_engine_path(tools: &[Tool]) -> Option<&Path> {
    ENGINES
        .iter()
        .find_map(|eng| tools.iter().find(|t| t.name == *eng)?.path.as_deref())
}

/// Scores a candidate TeX installation. Any engine in [`ENGINES`] makes it usable (`tex_ready`);
/// `latexmk` carries the highest non-engine weight so a complete install beats a bare engine.
fn source_score(tools: &[Tool]) -> usize {
    if !has_any_engine(tools) {
        return 0;
    }
    let mut score = 100;
    for t in tools.iter().filter(|t| t.path.is_some()) {
        score += match t.name.as_str() {
            "latexmk" => 50,
            "pdflatex" => 20,
            "xelatex" | "lualatex" => 5,
            _ => 1,
        };
    }
    score
}

/// `extra` folders (chosen by the user) are tried first.
pub fn detect(extra: &[PathBuf]) -> Detection {
    let mut best: Option<(usize, Vec<Tool>, Option<PathBuf>, bool)> = None;

    // User-chosen folders take precedence whenever any of them holds a TeX engine.
    for dir in extra {
        let tools = probe(&Source::Dir(dir.clone()));
        let score = source_score(&tools);
        if score > 0 && best.as_ref().is_none_or(|(s, _, _, _)| score > *s) {
            let bin_dir = first_engine_path(&tools).and_then(|p| p.parent().map(Path::to_path_buf));
            best = Some((score, tools, bin_dir, true));
        }
    }

    if best.is_none() {
        for source in system_sources() {
            let tools = probe(&source);
            let score = source_score(&tools);
            let bin_dir = first_engine_path(&tools).and_then(|p| p.parent().map(Path::to_path_buf));
            if best.as_ref().is_none_or(|(s, _, _, _)| score > *s) {
                let from_dir = matches!(source, Source::Dir(_));
                best = Some((score, tools, bin_dir, from_dir));
            }
        }
    }

    let (_, mut tools, bin_dir, from_dir) =
        best.unwrap_or_else(|| (0, probe(&Source::Path), None, false));

    // Fill missing non-engine helper tools (e.g. Arch's `/usr/bin/vendor_perl/biber`,
    // `~/.local/bin`, macOS Python frameworks, Windows `Python3*\Scripts`).
    let helpers = helper_dirs();
    fill_helpers_in(&mut tools, &helpers, from_dir);

    let distribution = first_engine_path(&tools)
        .map(identify)
        .unwrap_or(Distribution::Unknown);
    let outdated =
        matches!(distribution, Distribution::TexLive { year: Some(y) } if y < MIN_TEXLIVE_YEAR);

    // latexmk is a Perl script and MiKTeX does not ship Perl.
    if cfg!(windows) && matches!(distribution, Distribution::Miktex { .. }) {
        tools.push(Tool {
            name: "perl".into(),
            path: find_perl(),
            required: false,
        });
    }

    let tectonic = crate::tectonic::find();
    let tex_ready = has_any_engine(&tools);
    Detection {
        bin_dir,
        distribution,
        ready: tex_ready || tectonic.is_some(),
        tex_ready,
        tectonic,
        tools,
        outdated,
    }
}

fn fill_helpers_in(tools: &mut [Tool], dirs: &[PathBuf], fallback_path: bool) {
    for tool in tools.iter_mut() {
        if tool.path.is_some() || ENGINES.contains(&tool.name.as_str()) {
            continue;
        }
        tool.path = dirs.iter().find_map(|d| in_dir(d, &tool.name)).or_else(|| {
            fallback_path
                .then(|| which::which(&tool.name).ok())
                .flatten()
        });
    }
}

/// Perl on PATH, or where Strawberry Perl and Git for Windows put it (a
/// fresh install isn't on the PATH of an app that was already running).
pub fn find_perl() -> Option<PathBuf> {
    if let Ok(p) = which::which("perl") {
        return Some(p);
    }
    let mut dirs = vec![PathBuf::from(r"C:\Strawberry\perl\bin")];
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(pf) = std::env::var_os(var) {
            dirs.push(PathBuf::from(pf).join(r"Git\usr\bin"));
        }
    }
    dirs.into_iter()
        .map(|d| d.join(format!("perl{}", std::env::consts::EXE_SUFFIX)))
        .find(|p| p.is_file())
}

enum Source {
    Path,
    Dir(PathBuf),
}

fn system_sources() -> Vec<Source> {
    let mut out = vec![Source::Path];
    out.extend(known_dirs().into_iter().map(Source::Dir));
    out
}

/// Parses a Python 3 minor version from folder names like `Python312` (`12`), `Python39` (`9`),
/// or `3.12` (`12`). Used to sort newest-first numerically rather than lexicographically.
pub(crate) fn parse_python3_minor(name: &str) -> Option<u32> {
    if let Some(rest) = name
        .strip_prefix("Python3")
        .or_else(|| name.strip_prefix("python3"))
    {
        return (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            .then(|| rest.parse().ok())
            .flatten();
    }
    if let Some(rest) = name.strip_prefix("3.") {
        return (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            .then(|| rest.parse().ok())
            .flatten();
    }
    None
}

/// Finds `Python3*\Scripts` directories inside `root`, sorted descending by parsed minor version
/// (so `Python312\Scripts` precedes `Python39\Scripts`).
pub(crate) fn windows_python_scripts_in(root: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, PathBuf)> = read
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name();
            let minor = parse_python3_minor(&name.to_string_lossy())?;
            let scripts = e.path().join("Scripts");
            scripts.is_dir().then_some((minor, scripts))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, p)| p).collect()
}

/// Finds macOS Python `bin` folders under framework (`Versions/*/bin`) and user
/// (`~/Library/Python/*/bin`) roots, sorted descending by parsed minor version.
pub(crate) fn macos_python_bins_in(
    framework_versions: &Path,
    user_python: Option<&Path>,
) -> Vec<PathBuf> {
    let collect = |root: &Path| -> Vec<PathBuf> {
        let Ok(read) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        let mut versioned: Vec<(u32, PathBuf)> = Vec::new();
        let mut fallback: Vec<PathBuf> = Vec::new();
        for e in read.flatten() {
            let bin = e.path().join("bin");
            if !bin.is_dir() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if let Some(minor) = parse_python3_minor(&name) {
                versioned.push((minor, bin));
            } else if name == "Current" {
                fallback.push(bin);
            }
        }
        versioned.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut out: Vec<PathBuf> = versioned.into_iter().map(|(_, p)| p).collect();
        out.extend(fallback);
        out
    };
    let mut dirs = Vec::new();
    if let Some(user) = user_python {
        dirs.extend(collect(user));
    }
    dirs.extend(collect(framework_versions));
    dirs
}

/// Extra directories where TeX/LaTeX helper tools (`biber`, `pygmentize`, `latexminted`, etc.)
/// commonly live when Lemmata is launched from a desktop session without a login shell PATH.
pub fn helper_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(unix) {
        dirs.push(PathBuf::from("/usr/bin/vendor_perl"));
        dirs.push(PathBuf::from("/usr/bin/core_perl"));
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.push(home.join(".local/bin"));
            if cfg!(target_os = "macos") {
                let user_py = home.join("Library/Python");
                dirs.extend(macos_python_bins_in(
                    Path::new("/Library/Frameworks/Python.framework/Versions"),
                    Some(&user_py),
                ));
                dirs.push(PathBuf::from("/opt/homebrew/bin"));
                dirs.push(PathBuf::from("/usr/local/bin"));
            }
        } else if cfg!(target_os = "macos") {
            dirs.extend(macos_python_bins_in(
                Path::new("/Library/Frameworks/Python.framework/Versions"),
                None,
            ));
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
        }
    }
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.extend(windows_python_scripts_in(&local.join(r"Programs\Python")));
        }
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            dirs.extend(windows_python_scripts_in(&appdata.join("Python")));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            dirs.push(profile.join(r".local\bin"));
        }
    }
    let mut out = Vec::new();
    for d in dirs {
        if d.is_dir() && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

fn known_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/Library/TeX/texbin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/opt/local/bin")); // MacPorts
    }
    if cfg!(unix) {
        // Vanilla TeX Live: /usr/local/texlive/<year>/bin/<platform>, newest year first.
        dirs.extend(year_dirs(Path::new("/usr/local/texlive"), |y| {
            y.join("bin")
        }));
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.extend(year_dirs(&home.join("texlive"), |y| y.join("bin")));
            // TinyTeX lives under ~/Library on macOS and ~/.TinyTeX elsewhere.
            let tiny = if cfg!(target_os = "macos") {
                "Library/TinyTeX"
            } else {
                ".TinyTeX"
            };
            dirs.extend(subdirs(&home.join(tiny).join("bin")));
        }
        dirs.push(PathBuf::from("/usr/bin"));
    }
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join(r"Programs\MiKTeX\miktex\bin\x64"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(appdata).join(r"TinyTeX\bin\windows"));
        }
        dirs.push(PathBuf::from(r"C:\Program Files\MiKTeX\miktex\bin\x64"));
        dirs.extend(year_dirs(Path::new(r"C:\texlive"), |y| y.join("bin")));
    }
    dirs
}

/// For each `<root>/<year>`, newest first, every platform folder inside `bin(year)`.
fn year_dirs(root: &Path, bin: impl Fn(&Path) -> PathBuf) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut years: Vec<PathBuf> = read
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.len() == 4 && n.chars().all(|c| c.is_ascii_digit()))
        })
        .collect();
    years.sort();
    years.reverse();
    years.iter().flat_map(|y| subdirs(&bin(y))).collect()
}

/// The folders directly inside `dir`, or none when it doesn't exist.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect()
}

fn probe(source: &Source) -> Vec<Tool> {
    probe_with(|name| match source {
        Source::Path => which::which(name).ok(),
        Source::Dir(dir) => in_dir(dir, name),
    })
}

fn in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    Some(dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))).filter(|p| p.is_file())
}

/// `find` locates one tool by name (a PATH search can take long on Windows).
/// Once an engine (`pdflatex`, else `xelatex`, else `lualatex`) is found, the other tools are
/// looked for in its folder first, where they almost always are, and `find` only runs for the
/// ones missing there.
fn probe_with(find: impl Fn(&str) -> Option<PathBuf>) -> Vec<Tool> {
    let mut probed: Vec<(&str, Option<PathBuf>)> = Vec::with_capacity(ENGINES.len());
    let mut sibling_dir: Option<PathBuf> = None;
    for &eng in ENGINES {
        let p = find(eng);
        let dir = p.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        probed.push((eng, p));
        if dir.is_some() {
            sibling_dir = dir;
            break;
        }
    }
    REQUIRED
        .iter()
        .map(|n| (*n, true))
        .chain(RECOMMENDED.iter().map(|n| (*n, false)))
        .map(|(n, required)| {
            let path = if let Some((_, p)) = probed.iter().find(|(e, _)| *e == n) {
                p.clone()
            } else {
                sibling_dir
                    .as_deref()
                    .and_then(|d| in_dir(d, n))
                    .or_else(|| find(n))
            };
            Tool {
                name: n.to_string(),
                path,
                required,
            }
        })
        .collect()
}

/// Names the distribution from where it is installed, without starting a
/// program. Starting `pdflatex` can take seconds on a Windows setup that checks
/// every launch, and the answer is in the path for the usual installs.
pub fn identify_by_path(pdflatex: &Path) -> Option<Distribution> {
    let path = pdflatex.to_string_lossy().to_lowercase().replace('\\', "/");
    if path.contains("/miktex/") {
        return Some(Distribution::Miktex { version: None });
    }
    // .../texlive/2025/bin/<platform>/pdflatex
    let after = &path[path.find("/texlive/")? + "/texlive/".len()..];
    let year = after.split('/').next()?;
    (year.len() == 4 && year.chars().all(|c| c.is_ascii_digit())).then(|| Distribution::TexLive {
        year: year.parse().ok(),
    })
}

/// Maximum bytes retained from `<engine> --version` stdout (`BUG-133`).
const VERSION_CAP: usize = 4096;

fn version_output(engine: &Path, limit: std::time::Duration) -> Option<std::process::Output> {
    use std::io::Read;
    let mut cmd = Command::new(engine);
    lemmata_env::host(&mut cmd)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    lemmata_env::proc::isolate(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let mut guard = lemmata_env::proc::TreeGuard::attach(&child);
    let mut stdout_pipe = child.stdout.take()?;
    // Drain stdout continuously on a background thread (retaining at most `VERSION_CAP` bytes) so
    // a wrapper script emitting >64 KiB can never deadlock on a full OS pipe buffer (`BUG-133`).
    let reader = std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stdout_pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if kept.len() < VERSION_CAP {
                        let take = (VERSION_CAP - kept.len()).min(n);
                        kept.extend_from_slice(&buf[..take]);
                    }
                }
            }
        }
        kept
    });
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                guard.disarm();
                break Some(status);
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                guard.kill_child(&mut child, std::time::Duration::ZERO);
                break None;
            }
        }
    };
    let status = status?;
    let stdout = reader.join().ok().unwrap_or_default();
    Some(std::process::Output {
        status,
        stdout,
        stderr: Vec::new(),
    })
}

fn identify(pdflatex: &Path) -> Distribution {
    if let Some(known) = identify_by_path(pdflatex) {
        return known;
    }
    // Ask the program itself, but not for long: a slow start must not hold up the app.
    version_output(pdflatex, std::time::Duration::from_secs(4))
        .map(|out| parse_version(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or(Distribution::Unknown)
}

pub fn parse_version(text: &str) -> Distribution {
    static MIKTEX_VERSION: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\(MiKTeX ([\d.]+)\)").unwrap());
    static TEXLIVE_YEAR: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"TeX Live (\d{4})").unwrap());
    let first = text.lines().next().unwrap_or("");
    if first.contains("MiKTeX") {
        let version = MIKTEX_VERSION.captures(first).map(|c| c[1].to_string());
        return Distribution::Miktex { version };
    }
    if let Some(c) = TEXLIVE_YEAR.captures(first) {
        return Distribution::TexLive {
            year: c[1].parse().ok(),
        };
    }
    Distribution::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_the_usual_installs_from_their_path() {
        let id = |p: &str| identify_by_path(Path::new(p));
        assert_eq!(
            id(r"C:\Users\Jan\AppData\Local\Programs\MiKTeX\miktex\bin\x64\pdflatex.exe"),
            Some(Distribution::Miktex { version: None })
        );
        assert_eq!(
            id(r"C:\texlive\2025\bin\windows\pdflatex.exe"),
            Some(Distribution::TexLive { year: Some(2025) })
        );
        assert_eq!(
            id("/usr/local/texlive/2024/bin/x86_64-linux/pdflatex"),
            Some(Distribution::TexLive { year: Some(2024) })
        );
        assert_eq!(id("/usr/bin/pdflatex"), None);
        assert_eq!(id("/opt/texlive/current/bin/pdflatex"), None);
    }

    #[test]
    fn identifies_distributions() {
        assert_eq!(
            parse_version(
                "pdfTeX 3.141592653-2.6-1.40.27 (TeX Live 2025/Arch Linux)\nkpathsea version 6.4.1"
            ),
            Distribution::TexLive { year: Some(2025) }
        );
        assert_eq!(
            parse_version("MiKTeX-pdfTeX 4.20 (MiKTeX 24.4)"),
            Distribution::Miktex {
                version: Some("24.4".into())
            }
        );
        assert_eq!(parse_version("something else"), Distribution::Unknown);
    }

    #[test]
    fn lists_only_platform_folders() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("x86_64-linux")).unwrap();
        std::fs::create_dir(d.path().join("universal-darwin")).unwrap();
        std::fs::write(d.path().join("readme.txt"), "").unwrap();
        let mut got = subdirs(d.path());
        got.sort();
        assert_eq!(
            got,
            [
                d.path().join("universal-darwin"),
                d.path().join("x86_64-linux")
            ]
        );
    }

    #[test]
    fn user_folder_wins() {
        let d = tempfile::tempdir().unwrap();
        for n in REQUIRED {
            let p = d
                .path()
                .join(format!("{n}{}", std::env::consts::EXE_SUFFIX));
            std::fs::write(&p, "").unwrap();
        }
        let det = detect(&[d.path().to_path_buf()]);
        assert!(det.ready);
        assert_eq!(det.bin_dir.as_deref(), Some(d.path()));
    }

    #[test]
    fn sibling_tools_are_found_without_a_path_search() {
        let d = tempfile::tempdir().unwrap();
        let exe = |n: &str| {
            d.path()
                .join(format!("{n}{}", std::env::consts::EXE_SUFFIX))
        };
        for n in ["pdflatex", "latexmk", "synctex", "xelatex"] {
            std::fs::write(exe(n), "").unwrap();
        }
        let searched = std::cell::RefCell::new(Vec::new());
        let tools = probe_with(|n| {
            searched.borrow_mut().push(n.to_string());
            (n == "pdflatex").then(|| exe("pdflatex"))
        });
        let path = |n: &str| tools.iter().find(|t| t.name == n).unwrap().path.clone();
        assert_eq!(path("latexmk"), Some(exe("latexmk")));
        assert_eq!(path("xelatex"), Some(exe("xelatex")));
        assert_eq!(path("biber"), None);
        // Only pdflatex, then the tools missing from its folder, were searched for.
        assert_eq!(
            *searched.borrow(),
            [
                "pdflatex",
                "biber",
                "bibtex",
                "lualatex",
                "makeindex",
                "makeglossaries",
                "makeglossaries-lite",
            ]
        );
    }

    #[test]
    fn recommended_includes_latexmk_and_index_glossary_tools() {
        for tool in [
            "latexmk",
            "makeindex",
            "makeglossaries",
            "makeglossaries-lite",
        ] {
            assert!(RECOMMENDED.contains(&tool), "missing {tool} in RECOMMENDED");
        }
        assert!(!REQUIRED.contains(&"latexmk"));
    }

    #[test]
    fn any_engine_makes_tex_ready_without_latexmk_and_latexmk_weighs_most() {
        for eng in ENGINES {
            let d = tempfile::tempdir().unwrap();
            let p = d
                .path()
                .join(format!("{eng}{}", std::env::consts::EXE_SUFFIX));
            std::fs::write(&p, "").unwrap();
            let det = detect(&[d.path().to_path_buf()]);
            assert!(det.tex_ready, "{eng} alone must set tex_ready");
            assert!(det.ready);
            assert_eq!(det.bin_dir.as_deref(), Some(d.path()));
        }

        // Among two candidate directories, one with `latexmk` outscores one with all other tools.
        let with_latexmk = tempfile::tempdir().unwrap();
        for n in ["pdflatex", "latexmk"] {
            std::fs::write(
                with_latexmk
                    .path()
                    .join(format!("{n}{}", std::env::consts::EXE_SUFFIX)),
                "",
            )
            .unwrap();
        }
        let without_latexmk = tempfile::tempdir().unwrap();
        for n in [
            "pdflatex",
            "xelatex",
            "lualatex",
            "synctex",
            "biber",
            "bibtex",
            "makeindex",
            "makeglossaries",
            "makeglossaries-lite",
        ] {
            std::fs::write(
                without_latexmk
                    .path()
                    .join(format!("{n}{}", std::env::consts::EXE_SUFFIX)),
                "",
            )
            .unwrap();
        }
        let score_with = source_score(&probe(&Source::Dir(with_latexmk.path().to_path_buf())));
        let score_without =
            source_score(&probe(&Source::Dir(without_latexmk.path().to_path_buf())));
        assert!(
            score_with > score_without,
            "latexmk must carry the highest source weight: {score_with} vs {score_without}"
        );
        let det = detect(&[
            without_latexmk.path().to_path_buf(),
            with_latexmk.path().to_path_buf(),
        ]);
        assert_eq!(det.bin_dir.as_deref(), Some(with_latexmk.path()));
    }

    #[test]
    fn python_helper_dirs_sort_descending_by_minor_version() {
        assert_eq!(parse_python3_minor("Python39"), Some(9));
        assert_eq!(parse_python3_minor("Python312"), Some(12));
        assert_eq!(parse_python3_minor("3.9"), Some(9));
        assert_eq!(parse_python3_minor("3.13"), Some(13));
        assert_eq!(parse_python3_minor("Python3"), None);
        assert_eq!(parse_python3_minor("Current"), None);

        let win = tempfile::tempdir().unwrap();
        for name in [
            "Python39",
            "Python311",
            "Python313",
            "Python310",
            "NotPython",
        ] {
            std::fs::create_dir_all(win.path().join(name).join("Scripts")).unwrap();
        }
        let got = windows_python_scripts_in(win.path());
        assert_eq!(
            got,
            vec![
                win.path().join("Python313/Scripts"),
                win.path().join("Python311/Scripts"),
                win.path().join("Python310/Scripts"),
                win.path().join("Python39/Scripts"),
            ]
        );

        let mac_fw = tempfile::tempdir().unwrap();
        for name in ["3.9", "3.12", "3.11", "Current"] {
            std::fs::create_dir_all(mac_fw.path().join(name).join("bin")).unwrap();
        }
        let mac_user = tempfile::tempdir().unwrap();
        for name in ["3.9", "3.13"] {
            std::fs::create_dir_all(mac_user.path().join(name).join("bin")).unwrap();
        }
        let got_mac = macos_python_bins_in(mac_fw.path(), Some(mac_user.path()));
        assert_eq!(
            got_mac,
            vec![
                mac_user.path().join("3.13/bin"),
                mac_user.path().join("3.9/bin"),
                mac_fw.path().join("3.12/bin"),
                mac_fw.path().join("3.11/bin"),
                mac_fw.path().join("3.9/bin"),
                mac_fw.path().join("Current/bin"),
            ]
        );
    }

    #[test]
    fn fill_helpers_resolves_missing_helper_tools_without_overriding_engines() {
        let helper_dir = tempfile::tempdir().unwrap();
        let exe = |n: &str| {
            helper_dir
                .path()
                .join(format!("{n}{}", std::env::consts::EXE_SUFFIX))
        };
        std::fs::write(exe("biber"), "").unwrap();
        std::fs::write(exe("xelatex"), "").unwrap();
        let mut tools = vec![
            Tool {
                name: "pdflatex".into(),
                path: Some(PathBuf::from("/tex/pdflatex")),
                required: true,
            },
            Tool {
                name: "xelatex".into(),
                path: None,
                required: false,
            },
            Tool {
                name: "biber".into(),
                path: None,
                required: false,
            },
        ];
        fill_helpers_in(&mut tools, &[helper_dir.path().to_path_buf()], false);
        assert_eq!(tools[2].path, Some(exe("biber")));
        assert_eq!(
            tools[1].path, None,
            "engines are not pulled from helper dirs"
        );
    }

    #[cfg(unix)]
    #[test]
    fn version_output_drains_large_stdout_without_deadlocking_and_caps_at_4kib() {
        use std::os::unix::fs::PermissionsExt;

        // BUG-133: >64 KiB stdout (exceeding the Linux pipe buffer) must not deadlock or exceed 4 KiB.
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("pdflatex");
        std::fs::write(
            &exe,
            "#!/bin/sh\nprintf 'pdfTeX 3.14 (TeX Live 2025)\\n'\nhead -c 262144 /dev/zero | tr '\\0' 'x'\n",
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::time::Instant::now();
        let out = version_output(&exe, std::time::Duration::from_secs(3))
            .expect("large stdout probe must succeed instead of timing out");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(
            out.stdout.len() <= VERSION_CAP,
            "got {} bytes",
            out.stdout.len()
        );
        assert_eq!(
            parse_version(&String::from_utf8_lossy(&out.stdout)),
            Distribution::TexLive { year: Some(2025) }
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_probe_is_killed_and_reaped() {
        use std::os::unix::fs::PermissionsExt;

        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("pdflatex");
        let pid = d.path().join("pid");
        std::fs::write(
            &exe,
            format!("#!/bin/sh\necho $$ > '{}'\nsleep 30\n", pid.display()),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(version_output(&exe, std::time::Duration::from_millis(50)).is_none());
        let pid: i32 = std::fs::read_to_string(pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal 0 only checks whether this specific child still exists.
        assert_ne!(
            unsafe { libc::kill(pid, 0) },
            0,
            "the probe is still running"
        );
    }
}
