//! A Lemmata project is a plain folder. `lemmata.toml` is optional; without
//! it the main file is the `.tex` file containing `\documentclass`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub mod export;
pub mod extras;
pub mod prose;
pub mod symbols;

pub const CONFIG_FILE: &str = "lemmata.toml";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} is not a folder")]
    NotADirectory(PathBuf),
    // The app recognises this message (App.svelte openProject) to offer creating a main.tex.
    #[error("no .tex file with \\documentclass found in {0}")]
    NoMainFile(PathBuf),
    #[error("The main file {} set in lemmata.toml doesn't exist.", .0.display())]
    MainMissing(PathBuf),
    #[error("could not read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("lemmata.toml is invalid: {0}")]
    Config(#[from] toml::de::Error),
    #[error("could not write lemmata.toml: {0}")]
    ConfigWrite(#[from] toml::ser::Error),
    #[error("lemmata.toml is invalid: {0}")]
    ConfigEdit(#[from] toml_edit::TomlError),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Pdflatex,
    Xelatex,
    Lualatex,
    /// Tectonic: a self-contained XeTeX-based engine that fetches packages as needed.
    Tectonic,
}

impl Engine {
    /// The latexmk flag selecting this engine.
    pub fn latexmk_flag(self) -> &'static str {
        match self {
            Engine::Pdflatex => "-pdf",
            Engine::Xelatex => "-xelatex",
            Engine::Lualatex => "-lualatex",
            // Never run through latexmk; XeTeX is what Tectonic is built on.
            Engine::Tectonic => "-xelatex",
        }
    }

    pub fn binary(self) -> &'static str {
        match self {
            Engine::Pdflatex => "pdflatex",
            Engine::Xelatex => "xelatex",
            Engine::Lualatex => "lualatex",
            Engine::Tectonic => "tectonic",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bib {
    #[default]
    Biber,
    Bibtex,
}

/// A named way to build the project: another main file, and optionally
/// another compiler (a paper and its slides, say). Picking one in the
/// toolbar sets `main` and `engine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub name: String,
    pub main: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<Engine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub main: Option<String>,
    pub engine: Engine,
    pub bib: Bib,
    /// Lets the document run shell commands. Off by default because opening
    /// someone else's project must never run their code.
    pub shell_escape: bool,
    pub outdir: String,
    /// Spell-check language ("en", "en-GB", "de", "de-CH", "fr" or "off").
    /// None means: guess from babel or polyglossia.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spellcheck: Option<String>,
    /// Words the spell checker should accept in this project.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<String>,
    /// Grammar rules (LanguageTool rule ids) the author chose to ignore in this project.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub grammar_ignore: Vec<String>,
    /// Where dropped and pasted images go.
    pub figures_dir: String,
    /// Fast mode: images are drawn as empty boxes so big figures don't slow
    /// every build. The final PDF should be built without it.
    #[serde(skip_serializing_if = "is_false")]
    pub draft: bool,
    /// Stop at the first error instead of pushing on to a complete PDF.
    #[serde(skip_serializing_if = "is_false")]
    pub stop_on_error: bool,
    /// A build running longer than this is stopped. 0 means no limit.
    #[serde(skip_serializing_if = "is_default_timeout")]
    pub timeout_secs: u64,
    /// Named build presets; empty for a project with one main file.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<Target>,
    /// Precompile the preamble (pdflatex only) so rebuilds after an edit start faster.
    /// Each precompiled preamble is checked once against a normal build before it is used.
    #[serde(skip_serializing_if = "is_true")]
    pub fast_preamble: bool,
    /// Build only these `\include`d chapters (`\includeonly`), named as in `\include{...}`.
    /// Empty builds everything.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include_only: Vec<String>,
}

impl Config {
    /// The `include_only` names that can go into `\includeonly{...}`: plain relative paths with
    /// nothing TeX would read as code or as a list separator. Others are ignored.
    pub fn include_only_names(&self) -> Vec<&str> {
        self.include_only
            .iter()
            .map(String::as_str)
            .filter(|n| {
                lemmata_env::fs::inside_rel(n).is_some()
                    && !n.contains(['{', '}', ',', '%', '#', '~', '^', '&', '$', ' '])
            })
            .collect()
    }
}

pub const DEFAULT_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_OUTDIR: &str = ".lemmata/build";

/// Is `outdir` a folder strictly inside the project? A project can come from
/// anywhere, and the build folder gets cleaned, so "." or "../x" or an
/// absolute path must never be honoured.
pub fn valid_outdir(outdir: &str) -> bool {
    let p = Path::new(outdir);
    !outdir.trim().is_empty()
        && !outdir.chars().any(char::is_control)
        && p.is_relative()
        && !p.components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
        && p.components()
            .any(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Does `s` hold a character that `sh` or `cmd.exe` acts on? latexmk puts the main file and the
/// build folder into shell command lines, so such names are built without it.
pub fn shell_unsafe(s: &str) -> bool {
    shell_unsafe_for(s, cfg!(windows))
}

fn shell_unsafe_for(s: &str, windows: bool) -> bool {
    let bad_backslash = if windows {
        s.ends_with('\\')
    } else {
        s.contains('\\')
    };
    bad_backslash
        || s.chars()
            .any(|c| c.is_control() || "`$\"';&|<>()*?!%^#[]{}~".contains(c))
}

/// Can opening or building this project run programs of its own? A `latexmkrc` anywhere in it
/// (latexmk, and texlab through latexmk, read one in any folder), or shell escape asked for.
pub fn runs_programs(root: &Path, config: &Config) -> bool {
    fn rc_in(dir: &Path, root: &Path, outdir: &str, depth: usize) -> bool {
        let Ok(read) = fs::read_dir(dir) else {
            return false;
        };
        read.flatten().any(|e| {
            let name = e.file_name();
            let name_str = name.to_string_lossy();
            let path = e.path();
            if name_str.eq_ignore_ascii_case("latexmkrc")
                || name_str.eq_ignore_ascii_case(".latexmkrc")
            {
                return true;
            }
            // Not into links (they may loop), git's folders or the build output.
            e.file_type().is_ok_and(|t| t.is_dir())
                && depth < 12
                && name != ".git"
                && !is_outdir(root, &path, outdir)
                && rc_in(&path, root, outdir, depth + 1)
        })
    }
    config.shell_escape || rc_in(root, root, &config.outdir, 0)
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(b: &bool) -> bool {
    *b
}

fn is_default_timeout(t: &u64) -> bool {
    *t == DEFAULT_TIMEOUT_SECS
}

impl Default for Config {
    fn default() -> Self {
        Config {
            main: None,
            engine: Engine::default(),
            bib: Bib::default(),
            shell_escape: false,
            outdir: DEFAULT_OUTDIR.into(),
            spellcheck: None,
            words: Vec::new(),
            grammar_ignore: Vec::new(),
            figures_dir: "figures".into(),
            draft: false,
            stop_on_error: false,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            targets: Vec::new(),
            fast_preamble: true,
            include_only: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Project {
    pub root: PathBuf,
    pub config: Config,
    /// Main file, relative to `root`.
    pub main: PathBuf,
    /// Every file that could be the main file, relative to `root`.
    pub main_candidates: Vec<PathBuf>,
    /// The project may run its own latexmkrc (Perl). Off for a project just opened: the app
    /// turns it on for projects the user allowed to run programs.
    pub trusted: bool,
}

impl Project {
    pub fn open(root: impl AsRef<Path>) -> Result<Project> {
        Self::open_with_tree(root).map(|(project, _)| project)
    }

    pub fn open_with_tree(root: impl AsRef<Path>) -> Result<(Project, Vec<Entry>)> {
        let root = root.as_ref();
        if !root.is_dir() {
            return Err(Error::NotADirectory(root.to_path_buf()));
        }
        let root = canonical(root).map_err(|source| Error::Io {
            path: root.into(),
            source,
        })?;
        let mut config = read_config(&root)?;
        // An unsafe build folder (".", "..", absolute) falls back to the default.
        if !valid_outdir(&config.outdir) {
            config.outdir = DEFAULT_OUTDIR.into();
        }
        // So does a figures folder outside the project: pasted images go there.
        if !valid_outdir(&config.figures_dir) {
            config.figures_dir = "figures".into();
        }
        let entries = tree(&root, &config.outdir);
        let main_candidates = find_main_candidates(&root, &entries);
        let main = match &config.main {
            Some(m) => {
                let m = PathBuf::from(m);
                if !main_inside(&root, &m) {
                    return Err(Error::MainMissing(m));
                }
                m
            }
            None => {
                let picked =
                    pick_main(&main_candidates).ok_or_else(|| Error::NoMainFile(root.clone()))?;
                // "% !TeX root = ../thesis.tex" in the picked file names the real main file.
                magic(&root.join(&picked), "root")
                    .map(|r| {
                        let dir = picked.parent().unwrap_or(Path::new(""));
                        normalize(&dir.join(r))
                    })
                    .filter(|r| main_inside(&root, r))
                    .unwrap_or(picked)
            }
        };
        // "% !TeX program = xelatex" sets the engine when lemmata.toml doesn't.
        if !sets_key(&root, "engine")
            && let Some(engine) = magic(&root.join(&main), "program").and_then(|p| engine_named(&p))
        {
            config.engine = engine;
        }
        Ok((
            Project {
                root,
                config,
                main,
                main_candidates,
                trusted: false,
            },
            entries,
        ))
    }

    pub fn main_abs(&self) -> PathBuf {
        self.root.join(&self.main)
    }

    pub fn outdir_abs(&self) -> PathBuf {
        self.root.join(&self.config.outdir)
    }

    /// The PDF latexmk writes for the main file.
    pub fn pdf_path(&self) -> PathBuf {
        // Stem plus ".pdf", not `with_extension`: for paper.v2.tex that would give paper.pdf.
        let mut name = self.main.file_stem().unwrap_or_default().to_os_string();
        name.push(".pdf");
        self.outdir_abs().join(name)
    }

    pub fn log_path(&self) -> PathBuf {
        self.pdf_path().with_extension("log")
    }

    /// Writes the settings into lemmata.toml, changing only the keys that
    /// differ so the user's comments, key order and unknown keys survive.
    pub fn save_config(&self) -> Result<()> {
        let path = self.root.join(CONFIG_FILE);
        lemmata_env::fs::may_write(&self.root, self.trusted, &path).map_err(|source| {
            Error::Io {
                path: path.clone(),
                source,
            }
        })?;
        let old_text = match lemmata_env::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => return Err(Error::Io { path, source }),
        };
        let old: toml::Table = toml::from_str(&old_text)?;
        let new = toml::Table::try_from(&self.config)?;
        let mut doc = old_text.parse::<toml_edit::DocumentMut>()?;
        let new_doc = toml::to_string_pretty(&new)?.parse::<toml_edit::DocumentMut>()?;
        for (key, item) in new_doc.iter() {
            if old.get(key) == new.get(key) {
                continue;
            }
            let mut item = item.clone();
            // Keep a trailing comment like `engine = "xelatex" # for the font`.
            if let (Some(was), Some(now)) =
                (doc.get(key).and_then(|i| i.as_value()), item.as_value_mut())
            {
                *now.decor_mut() = was.decor().clone();
            }
            doc.insert(key, item);
        }
        // Optional settings that are now unset or default are not serialised.
        for key in CONFIG_KEYS {
            if old.contains_key(*key) && !new.contains_key(*key) {
                doc.remove(key);
            }
        }
        write_atomic(&path, &doc.to_string()).map_err(|source| Error::Io { path, source })
    }
}

/// Every key `Config` can write; anything else in the file is the user's.
const CONFIG_KEYS: &[&str] = &[
    "main",
    "engine",
    "bib",
    "shell_escape",
    "outdir",
    "spellcheck",
    "words",
    "grammar_ignore",
    "figures_dir",
    "draft",
    "stop_on_error",
    "timeout_secs",
    "targets",
    "fast_preamble",
    "include_only",
];

/// A crash mid-write must not leave a half-written file: see `lemmata_env::fs::write_atomic`.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    lemmata_env::fs::write_atomic(path, text.as_bytes()).map(|_| ())
}

/// Is `main` (relative to `root`) an existing file inside the project?
pub fn main_inside(root: &Path, main: &Path) -> bool {
    main.is_relative()
        && !main
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && canonical(&root.join(main)).is_ok_and(|p| p.starts_with(root) && p.is_file())
}

/// `canonicalize`, minus the `\\?\` prefix Windows adds, which breaks path
/// comparisons and looks odd in the UI.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let p = path.canonicalize()?;
    #[cfg(windows)]
    let p = PathBuf::from(strip_verbatim(&p.to_string_lossy()));
    Ok(p)
}

/// `\\?\C:\x` becomes `C:\x` and `\\?\UNC\srv\share` becomes `\\srv\share`.
/// Other verbatim paths (volume GUIDs) can't be written any shorter.
#[cfg_attr(not(windows), allow(dead_code))]
fn strip_verbatim(path: &str) -> String {
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return path.to_string();
    };
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        format!(r"\\{unc}")
    } else if rest.as_bytes().get(1) == Some(&b':') {
        rest.to_string()
    } else {
        path.to_string()
    }
}

fn read_config(root: &Path) -> Result<Config> {
    let path = root.join(CONFIG_FILE);
    match lemmata_env::fs::read_to_string(&path) {
        Ok(text) => Ok(toml::from_str(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(source) => Err(Error::Io { path, source }),
    }
}

/// Whether `path` is the build folder itself; `chapters/build` is not the folder `build`.
fn is_outdir(root: &Path, path: &Path, outdir: &str) -> bool {
    let want = Path::new(outdir)
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir));
    path.strip_prefix(root)
        .is_ok_and(|rel| rel.components().eq(want))
}

fn find_main_candidates(root: &Path, entries: &[Entry]) -> Vec<PathBuf> {
    fn visit(root: &Path, entries: &[Entry], found: &mut Vec<PathBuf>) {
        use std::io::BufRead;
        for entry in entries {
            if entry.is_dir {
                visit(root, &entry.children, found);
                continue;
            }
            let path = PathBuf::from(&entry.path);
            if path.components().count() > 3 || path.extension().is_none_or(|x| x != "tex") {
                continue;
            }
            // Only a regular file, and only so much of it: a link to /dev/zero is one endless
            // line, and opening a named pipe waits for a writer forever.
            let full = root.join(&path);
            if !fs::metadata(&full).is_ok_and(|m| m.is_file()) {
                continue;
            }
            if fs::File::open(&full).is_ok_and(|file| {
                std::io::BufReader::new(std::io::Read::take(file, lemmata_env::fs::TEXT_LIMIT))
                    .lines()
                    .map_while(std::io::Result::ok)
                    .any(|line| has_documentclass(&line))
            }) {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    visit(root, entries, &mut found);
    found.sort_by_key(|p| (p.components().count(), p.clone()));
    found
}

fn has_documentclass(text: &str) -> bool {
    text.lines().any(|l| {
        let code = l.split('%').next().unwrap_or("");
        code.contains("\\documentclass")
    })
}

/// Prefers `main.tex`, then the shallowest candidate.
/// A `% !TeX <key> = value` comment (also `TS-program`) near the top of a file, as TeXShop, TeXstudio and VS Code read them.
fn magic(file: &Path, key: &str) -> Option<String> {
    let text = lemmata_env::fs::read_text(file).ok()?;
    text.lines().take(40).find_map(|line| {
        let rest = line
            .trim_start()
            .strip_prefix('%')?
            .trim_start()
            .strip_prefix('!')?
            .trim_start();
        let rest = rest
            .get(..3)
            .filter(|t| t.eq_ignore_ascii_case("tex"))
            .map(|_| &rest[3..])?;
        let (name, value) = rest.trim_start().split_once('=')?;
        let name = name.trim().to_ascii_lowercase();
        (name == key || name == format!("ts-{key}"))
            .then(|| value.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

fn engine_named(program: &str) -> Option<Engine> {
    match program.to_ascii_lowercase().as_str() {
        "pdflatex" | "pdftex" | "latex" => Some(Engine::Pdflatex),
        "xelatex" | "xetex" => Some(Engine::Xelatex),
        "lualatex" | "luatex" | "lualatex-dev" => Some(Engine::Lualatex),
        "tectonic" => Some(Engine::Tectonic),
        _ => None,
    }
}

/// Whether lemmata.toml sets `key` itself (rather than leaving the default).
fn sets_key(root: &Path, key: &str) -> bool {
    lemmata_env::fs::read_to_string(root.join(CONFIG_FILE))
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .is_some_and(|t| t.contains_key(key))
}

/// `chapters/../main.tex` → `main.tex`, without touching the disk. A path that climbs above the root keeps its `..`, so main_inside rejects it.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn pick_main(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|p| p.file_name().is_some_and(|n| n == "main.tex"))
        .or_else(|| candidates.first())
        .cloned()
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub name: String,
    /// Relative to the project root, with forward slashes.
    pub path: String,
    pub is_dir: bool,
    /// Bytes; 0 for folders.
    pub size: u64,
    /// Last change, seconds since the Unix epoch; 0 when unknown.
    pub modified: u64,
    pub children: Vec<Entry>,
}

/// The project's files for the sidebar, folders first, hidden files and the
/// build folder left out.
pub fn tree(root: &Path, outdir: &str) -> Vec<Entry> {
    fn walk(dir: &Path, root: &Path, outdir: &str) -> Vec<Entry> {
        let Ok(read) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut entries: Vec<Entry> = read
            .filter_map(|e| e.ok())
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                !name.starts_with('.')
                    && name != "node_modules"
                    && !is_outdir(root, &e.path(), outdir)
            })
            .map(|e| {
                let path = e.path();
                let meta = e.metadata().ok();
                // file_type() doesn't follow links. A linked folder is shown as
                // a folder but never entered: a link to "." or to ~ would loop
                // or walk the whole disk on every build.
                let ft = e.file_type().ok();
                let real_dir = ft.is_some_and(|t| t.is_dir());
                let is_dir = real_dir || ft.is_some_and(|t| t.is_symlink()) && path.is_dir();
                let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy();
                // Only Windows separates with `\`; elsewhere it is part of a name, and
                // `a\..\..\x` must not become a path that climbs out of the project.
                let rel = if cfg!(windows) {
                    rel.replace('\\', "/")
                } else {
                    rel.into_owned()
                };
                Entry {
                    name: e.file_name().to_string_lossy().into_owned(),
                    path: rel,
                    is_dir,
                    size: meta.as_ref().filter(|_| !is_dir).map_or(0, |m| m.len()),
                    modified: meta
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs()),
                    children: if real_dir {
                        walk(&path, root, outdir)
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect();
        entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
        entries
    }
    walk(root, root, outdir)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Heading {
    /// 0 = \part, 1 = \chapter, 2 = \section, 3 = \subsection, 4 = \subsubsection,
    /// 5 = \paragraph. Beamer frames count as 3.
    pub level: u8,
    pub title: String,
    /// Relative to the project root, with forward slashes.
    pub file: String,
    /// 1-based.
    pub line: u32,
    /// Prose words from this heading up to the next one (of any level).
    pub words: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Outline {
    pub headings: Vec<Heading>,
    /// Prose words in the whole document body.
    pub total_words: u32,
}

const HEADINGS: &[(&str, u8)] = &[
    ("part", 0),
    ("chapter", 1),
    ("section", 2),
    ("subsection", 3),
    ("subsubsection", 4),
    ("paragraph", 5),
    // Beamer slides sit at subsection depth.
    ("frametitle", 3),
];

#[derive(Debug, Clone, Serialize)]
pub struct Analysis {
    pub outline: Outline,
    pub labels: Vec<extras::Label>,
    /// Where the maths previews find the preamble's macros: see `macro_text`.
    pub macro_text: String,
}

pub type Sources = std::collections::HashMap<PathBuf, String>;

pub fn analyze(project: &Project, entries: &[Entry]) -> Analysis {
    analyze_with(project, entries, |path| {
        let rel = path.strip_prefix(&project.root).unwrap_or(path);
        lemmata_env::fs::read_project_text(
            &project.root,
            project.trusted,
            rel,
            lemmata_env::fs::TEXT_LIMIT,
        )
    })
}

pub fn source_snapshot(project: &Project, entries: &[Entry]) -> Sources {
    source_snapshot_with(project, entries, |path| {
        let rel = path.strip_prefix(&project.root).unwrap_or(path);
        lemmata_env::fs::read_project_text(
            &project.root,
            project.trusted,
            rel,
            lemmata_env::fs::TEXT_LIMIT,
        )
    })
}

pub fn source_snapshot_with(
    project: &Project,
    entries: &[Entry],
    mut read: impl FnMut(&Path) -> std::io::Result<String>,
) -> Sources {
    fn collect(
        root: &Path,
        trusted: bool,
        entries: &[Entry],
        read: &mut impl FnMut(&Path) -> std::io::Result<String>,
        sources: &mut Sources,
    ) {
        for entry in entries {
            if entry.is_dir {
                collect(root, trusted, &entry.children, read, sources);
            } else if Path::new(&entry.path)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("tex") || e.eq_ignore_ascii_case("sty"))
            {
                let full = root.join(&entry.path);
                if !lemmata_env::fs::may_read(root, trusted, &full) {
                    continue;
                }
                if let Ok(text) = read(&full) {
                    sources.insert(PathBuf::from(&entry.path), text);
                }
            }
        }
    }
    let mut sources = Sources::new();
    collect(
        &project.root,
        project.trusted,
        entries,
        &mut read,
        &mut sources,
    );
    sources
}

fn analyze_with(
    project: &Project,
    entries: &[Entry],
    read: impl FnMut(&Path) -> std::io::Result<String>,
) -> Analysis {
    let sources = source_snapshot_with(project, entries, read);
    analyze_with_sources(project, entries, &sources)
}

pub fn analyze_with_sources(project: &Project, entries: &[Entry], sources: &Sources) -> Analysis {
    let outline = outline_with(project, sources);
    let labels = extras::labels_with(project, entries, sources);
    Analysis {
        outline,
        labels,
        macro_text: macro_text(project, sources),
    }
}

/// The preamble portion of `text` before the first uncommented `\begin{document}` (or `""` if none).
fn preamble_slice(text: &str) -> &str {
    let mut offset = 0;
    let mut scanner = CodeScanner::default();
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let code = scanner.mask_line(line);
        if let Some(pos) = code.find("\\begin{document}") {
            return &text[..offset + pos];
        }
        offset += raw.len();
    }
    ""
}

/// The text the maths previews read macros from: files the main file's preamble `\input`s
/// (recursively) and local `.sty` packages loaded via `\usepackage`, then the preamble itself,
/// so the main file's own definitions win.
fn macro_text(project: &Project, sources: &Sources) -> String {
    let Some(main) = sources.get(&project.main) else {
        return String::new();
    };
    let preamble = preamble_slice(main);
    let main_dir = project
        .main
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut out = String::new();
    let mut seen = std::collections::HashSet::new();
    seen.insert(project.main.clone());

    fn collect_from(
        text: &str,
        base: &Path,
        main_dir: &Path,
        sources: &Sources,
        seen: &mut std::collections::HashSet<PathBuf>,
        out: &mut String,
        depth: usize,
    ) {
        if depth > 8 {
            return;
        }
        let mut scanner = CodeScanner::default();
        for line in text.lines() {
            let masked = scanner.mask_line(line);
            let mut rest = masked.as_ref();
            while let Some(pos) = rest.find('\\') {
                rest = &rest[pos + 1..];
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect();
                let after = rest[name.len()..].trim_start_matches('*');
                if name == "usepackage" || name == "RequirePackage" {
                    if let Some(pkgs) = braced(skip_optional(after)) {
                        for pkg in pkgs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            let mut cand = PathBuf::from(pkg);
                            if cand.extension().is_none() {
                                cand.set_extension("sty");
                            }
                            let resolved = [main_dir.join(&cand), cand]
                                .into_iter()
                                .map(|p| {
                                    p.components()
                                        .filter(|c| !matches!(c, std::path::Component::CurDir))
                                        .collect::<PathBuf>()
                                })
                                .find(|p| sources.contains_key(p));
                            if let Some(child) = resolved
                                && seen.insert(child.clone())
                                && let Some(body) = sources.get(&child)
                            {
                                let next_base =
                                    child.parent().map(Path::to_path_buf).unwrap_or_default();
                                collect_from(
                                    body,
                                    &next_base,
                                    main_dir,
                                    sources,
                                    seen,
                                    out,
                                    depth + 1,
                                );
                                out.push_str(body);
                                out.push('\n');
                            }
                        }
                    }
                    continue;
                }
                if let Some(target) = include_target(&name, after) {
                    let target = target.trim();
                    let raw = Path::new(target);
                    let with_tex = |p: PathBuf| {
                        let mut p = p;
                        if p.extension().is_none() {
                            p.set_extension("tex");
                        }
                        p
                    };
                    let bases: Vec<&Path> = if name == "subimport" {
                        vec![base, main_dir, Path::new("")]
                    } else {
                        vec![main_dir, Path::new(""), base]
                    };
                    let resolved = bases
                        .into_iter()
                        .map(|b| {
                            with_tex(
                                b.join(raw)
                                    .components()
                                    .filter(|c| !matches!(c, std::path::Component::CurDir))
                                    .collect(),
                            )
                        })
                        .find(|p| sources.contains_key(p));
                    if let Some(child) = resolved
                        && seen.insert(child.clone())
                        && let Some(body) = sources.get(&child)
                    {
                        let next_base = child.parent().map(Path::to_path_buf).unwrap_or_default();
                        collect_from(body, &next_base, main_dir, sources, seen, out, depth + 1);
                        out.push_str(body);
                        out.push('\n');
                    }
                }
            }
        }
    }

    collect_from(
        preamble, &main_dir, &main_dir, sources, &mut seen, &mut out, 0,
    );
    out.push_str(preamble);
    out
}

/// The document's headings in reading order with word counts, following
/// `\input`, `\include` and `\subfile` from the main file.
pub fn outline(project: &Project) -> Outline {
    let mut walk = Walk {
        trusted: project.trusted,
        top: project
            .main
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        ..Walk::default()
    };
    walk.file(&project.root, &project.main, 0, true);
    walk.out
}

fn outline_with(
    project: &Project,
    sources: &std::collections::HashMap<PathBuf, String>,
) -> Outline {
    let mut walk = Walk {
        sources: Some(sources),
        trusted: project.trusted,
        top: project
            .main
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        ..Walk::default()
    };
    walk.file(&project.root, &project.main, 0, true);
    walk.out
}

#[derive(Default)]
struct Walk<'a> {
    out: Outline,
    seen: std::collections::HashSet<PathBuf>,
    prose: prose::State,
    sources: Option<&'a std::collections::HashMap<PathBuf, String>>,
    /// Follows `\input` out of the project only for a trusted project: on Windows, reading a
    /// network path (`\\server\share\x`) makes the computer contact that server.
    trusted: bool,
    /// The main file's folder: `\input` and `\import` paths start there.
    top: PathBuf,
}

impl Walk<'_> {
    /// Whether the project has this file (as read for the analysis, or on disk).
    fn has(&self, root: &Path, rel: &Path) -> bool {
        if self.sources.is_some_and(|s| s.contains_key(rel)) {
            return true;
        }
        let full = root.join(rel);
        lemmata_env::fs::may_read(root, self.trusted, &full) && full.is_file()
    }

    fn count(&mut self, line: &str) {
        let n = prose::words(line, &mut self.prose).len() as u32;
        self.out.total_words += n;
        if let Some(h) = self.out.headings.last_mut() {
            h.words += n;
        }
    }

    /// In the main file, words count only after `\begin{document}`.
    fn file(&mut self, root: &Path, rel: &Path, depth: usize, is_main: bool) {
        if depth > 16 || !self.seen.insert(rel.to_path_buf()) {
            return;
        }
        let text = self
            .sources
            .and_then(|sources| sources.get(rel).map(std::borrow::Cow::Borrowed))
            .or_else(|| {
                lemmata_env::fs::read_project_text(
                    root,
                    self.trusted,
                    rel,
                    lemmata_env::fs::TEXT_LIMIT,
                )
                .ok()
                .map(std::borrow::Cow::Owned)
            });
        let Some(text) = text else { return };
        let file = rel.to_string_lossy().replace('\\', "/");
        let mut in_body = !is_main || !text.contains("\\begin{document}");
        let mut scanner = CodeScanner::default();
        for (i, raw) in text.lines().enumerate() {
            let masked = scanner.mask_line(raw);
            if !in_body {
                in_body = masked.contains("\\begin{document}");
                continue;
            }
            self.line(root, &file, i, raw, masked.as_ref(), depth);
        }
    }

    fn line(&mut self, root: &Path, file: &str, i: usize, raw: &str, code: &str, depth: usize) {
        let mut rest = code;
        let mut counted = false;
        while let Some(pos) = rest.find('\\') {
            rest = &rest[pos + 1..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            let after = rest[name.len()..].trim_start_matches('*');
            if let Some(&(_, level)) = HEADINGS.iter().find(|(h, _)| *h == name) {
                if let Some(title) = braced(skip_optional(after)) {
                    self.out.headings.push(Heading {
                        level,
                        title: clean_title(&title),
                        file: file.to_string(),
                        line: i as u32 + 1,
                        words: 0,
                    });
                }
            } else if name == "begin"
                && let Some(env) = braced(after)
                && env == "frame"
                // From where `braced` found it: `after` may start with (Unicode) white space.
                && let Some(rest) = after.trim_start().get(env.len() + 2..)
                && let Some(title) = braced(skip_optional(rest))
            {
                self.out.headings.push(Heading {
                    level: 3,
                    title: clean_title(&title),
                    file: file.to_string(),
                    line: i as u32 + 1,
                    words: 0,
                });
            } else if let Some(target) = include_target(&name, after) {
                let target = target.trim();
                if target.is_empty() || (!self.trusted && target.contains('\\')) {
                    continue;
                }
                // `\subimport` paths start in the including file's folder, the others in the main's.
                let base = if name == "subimport" {
                    Path::new(file)
                        .parent()
                        .unwrap_or(Path::new(""))
                        .to_path_buf()
                } else {
                    self.top.clone()
                };
                let mut child: PathBuf = base
                    .join(target)
                    .components()
                    .filter(|c| !matches!(c, std::path::Component::CurDir))
                    .collect();
                // `/` again: on Windows the parts were joined with `\`, which inside_rel refuses.
                // Check lexical containment before probing the disk so Windows UNC paths never
                // trigger an outbound SMB lookup.
                let rel = child
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
                if !self.trusted && lemmata_env::fs::inside_rel(&rel).is_none() {
                    continue;
                }
                // LaTeX tries name.tex first, so `sec2.1` is sec2.1.tex.
                let mut with_tex = child.clone().into_os_string();
                with_tex.push(".tex");
                let with_tex = PathBuf::from(with_tex);
                if child.extension().is_none_or(|e| e != "tex") && self.has(root, &with_tex) {
                    child = with_tex;
                } else if child.extension().is_none() {
                    child.set_extension("tex");
                }
                // This line's own text counts before the first included file's.
                if !counted {
                    self.count(raw);
                    counted = true;
                }
                self.file(root, &child, depth + 1, false);
            }
        }
        if !counted {
            self.count(raw);
        }
    }
}

/// The names the main file's text gives to `\include`, as written (what `\includeonly` takes).
pub fn included_chapters(main: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut scanner = CodeScanner::default();
    for raw in main.lines() {
        let masked = scanner.mask_line(raw);
        let mut rest = masked.as_ref();
        while let Some(pos) = rest.find('\\') {
            rest = &rest[pos + 1..];
            let name: String = rest.chars().take_while(char::is_ascii_alphabetic).collect();
            if name == "include"
                && let Some(t) = braced(&rest[name.len()..])
                && !out.contains(&t.trim().to_string())
            {
                out.push(t.trim().to_string());
            }
        }
    }
    out
}

/// The file named by `\input`, `\include`, `\subfile` or `\import{dir}{file}`.
/// `\input file` without braces is accepted too.
fn include_target(name: &str, after: &str) -> Option<String> {
    match name {
        "input" | "include" | "subfile" => braced(after).or_else(|| {
            let bare: String = after
                .trim_start()
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '\\' && *c != '{')
                .collect();
            (!bare.is_empty() && after.starts_with(char::is_whitespace)).then_some(bare)
        }),
        "import" | "subimport" | "includefrom" | "inputfrom" => {
            let dir = braced(after)?;
            let rest = after.trim_start();
            let file = braced(&rest[dir.len() + 2..])?;
            Some(format!("{}/{}", dir.trim_end_matches('/'), file))
        }
        _ => None,
    }
}

/// Everything on `line` before the first unescaped `%` (`\%` is escaped; `\\%` starts a comment).
pub fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'%' && bytes[..i].iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 0 {
            return &line[..i];
        }
    }
    line
}

/// Environments whose body is not interpreted as normal LaTeX commands.
const CODE_VERBATIM_ENVS: &[&str] = &[
    "verbatim",
    "Verbatim",
    "lstlisting",
    "minted",
    "alltt",
    "filecontents",
    "comment",
];

/// Inline commands whose argument is literal text, not LaTeX commands.
const CODE_VERBATIM_CMDS: &[&str] = &["verb", "Verb", "lstinline", "path", "mintinline"];

fn scanner_braced_len(r: &str) -> usize {
    let mut depth = 1;
    for (n, c) in r.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return n + 1;
                }
            }
            _ => {}
        }
    }
    r.len()
}

/// Tracks multi-line verbatim environments across lines and masks inline verbatim spans and
/// `%` comments while preserving exact byte offsets for live LaTeX code.
#[derive(Debug, Default, Clone)]
pub struct CodeScanner {
    env: Option<String>,
}

impl CodeScanner {
    /// Scans `line`, returning `(masked_code, comment_start)` where `masked_code` has the exact
    /// byte offsets of live code up to any real `%` comment (verbatim spans replaced with ASCII
    /// spaces so byte offsets remain valid) and `comment_start` is the byte index of the real `%`
    /// comment outside verbatim, if any.
    pub fn scan_line<'a>(&mut self, line: &'a str) -> (std::borrow::Cow<'a, str>, Option<usize>) {
        let mut masked_ranges: Vec<std::ops::Range<usize>> = Vec::new();
        let mut i = 0;

        if let Some(env) = self.env.take() {
            let end = format!("\\end{{{env}}}");
            match line.find(&end) {
                Some(k) => {
                    let next = k + end.len();
                    masked_ranges.push(0..next);
                    i = next;
                }
                None => {
                    self.env = Some(env);
                    return (std::borrow::Cow::Borrowed(""), None);
                }
            }
        }

        let mut comment_at = None;
        while let Some(c) = line[i..].chars().next() {
            if c == '%' {
                comment_at = Some(i);
                break;
            }
            if c != '\\' {
                i += c.len_utf8();
                continue;
            }
            let after = &line[i + 1..];
            let rest_start = |rest: &str| line.len() - rest.len();
            if let Some((cmd, r)) = CODE_VERBATIM_CMDS
                .iter()
                .find_map(|c| Some((*c, after.strip_prefix(c)?)))
                && !r.starts_with(|ch: char| ch.is_ascii_alphabetic())
            {
                let mut r = r.strip_prefix('*').unwrap_or(r);
                if let Some(o) = r.strip_prefix('[') {
                    r = o.find(']').map_or("", |k| &o[k + 1..]);
                }
                if cmd == "mintinline"
                    && let Some(o) = r.strip_prefix('{')
                {
                    r = &o[scanner_braced_len(o)..];
                }
                if let Some(d) = r.chars().next() {
                    let body = &r[d.len_utf8()..];
                    let end = if d == '{' && cmd != "verb" {
                        scanner_braced_len(body)
                    } else {
                        body.find(d).map_or(body.len(), |k| k + d.len_utf8())
                    };
                    let next = rest_start(body) + end;
                    masked_ranges.push(i..next);
                    i = next;
                    continue;
                }
            }
            if let Some(r) = after.strip_prefix("begin{")
                && let Some(n) = r.find('}')
                && CODE_VERBATIM_ENVS.contains(&r[..n].trim_end_matches('*'))
            {
                let env_name = &r[..n];
                let end = format!("\\end{{{env_name}}}");
                let body = &r[n + 1..];
                match body.find(&end) {
                    Some(k) => {
                        let next = rest_start(body) + k + end.len();
                        masked_ranges.push(i..next);
                        i = next;
                    }
                    None => {
                        masked_ranges.push(i..line.len());
                        self.env = Some(env_name.to_string());
                        break;
                    }
                }
                continue;
            }
            // Any other escape (`\%`, `\\`): step over the escaped char so `\\%` sees `%` next.
            i += 1 + after.chars().next().map_or(0, char::len_utf8);
        }

        let live = &line[..comment_at.unwrap_or(line.len())];
        if masked_ranges.is_empty() {
            return (std::borrow::Cow::Borrowed(live), comment_at);
        }
        let mut bytes = live.as_bytes().to_vec();
        for range in masked_ranges {
            let start = range.start.min(bytes.len());
            let end = range.end.min(bytes.len());
            for b in &mut bytes[start..end] {
                *b = b' ';
            }
        }
        // Replacing whole UTF-8 spans with ASCII spaces preserves valid UTF-8 and byte indices.
        let out = String::from_utf8(bytes).unwrap_or_else(|_| " ".repeat(live.len()));
        (std::borrow::Cow::Owned(out), comment_at)
    }

    /// Returns the live LaTeX portion of `line` with verbatim spans masked to spaces and comments
    /// stripped, preserving byte offsets.
    pub fn mask_line<'a>(&mut self, line: &'a str) -> std::borrow::Cow<'a, str> {
        self.scan_line(line).0
    }
}

fn skip_optional(s: &str) -> &str {
    let s = s.trim_start();
    if let Some(rest) = s.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        return rest[end + 1..].trim_start();
    }
    s
}

/// The contents of a `{...}` group at the start of `s`, braces balanced.
fn braced(s: &str) -> Option<String> {
    let s = s.trim_start().strip_prefix('{')?;
    let mut depth = 1;
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(s[..i].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// Drops simple markup like `\emph{x}` → `x` for display.
fn clean_title(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                while chars.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                    chars.next();
                }
            }
            '{' | '}' | '$' => {}
            '~' => out.push(' '),
            _ => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn magic_comments_pick_the_root_and_the_engine() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("chapters")).unwrap();
        std::fs::write(
            d.path().join("thesis.tex"),
            "% !TEX TS-program = xelatex\n\\documentclass{book}\n",
        )
        .unwrap();
        // The only file with \documentclass that would be picked first points elsewhere.
        std::fs::write(
            d.path().join("main.tex"),
            "%!TeX root = thesis.tex\n\\documentclass{article}\n",
        )
        .unwrap();
        let p = Project::open(d.path()).unwrap();
        assert_eq!(p.main, PathBuf::from("thesis.tex"));
        assert_eq!(p.config.engine, Engine::Xelatex);
        // An engine set in lemmata.toml wins over the comment.
        std::fs::write(d.path().join(CONFIG_FILE), "engine = \"pdflatex\"\n").unwrap();
        assert_eq!(
            Project::open(d.path()).unwrap().config.engine,
            Engine::Pdflatex
        );
        // A root outside the project is ignored.
        std::fs::remove_file(d.path().join(CONFIG_FILE)).unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "% !TeX root = ../elsewhere.tex\n\\documentclass{article}\n",
        )
        .unwrap();
        assert_eq!(
            Project::open(d.path()).unwrap().main,
            PathBuf::from("main.tex")
        );
        assert_eq!(
            magic(&d.path().join("thesis.tex"), "program").as_deref(),
            Some("xelatex")
        );
        assert_eq!(engine_named("LuaLaTeX"), Some(Engine::Lualatex));
        assert_eq!(engine_named("context"), None);
    }

    use super::*;

    #[test]
    fn macro_text_has_the_preamble_and_the_files_it_inputs() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\input{macros}\n\\newcommand{\\mine}{m}\n\\begin{document}\n\\input{ch}\n\\end{document}\n",
        );
        write(d.path(), "macros.tex", "\\newcommand{\\R}{\\mathbb{R}}\n");
        write(d.path(), "ch.tex", "\\newcommand{\\late}{l}\n");
        let p = Project::open(d.path()).unwrap();
        let a = analyze(&p, &tree(&p.root, &p.config.outdir));
        let (r, mine) = (
            a.macro_text.find("\\R").unwrap(),
            a.macro_text.find("\\mine"),
        );
        assert!(mine.is_some_and(|m| r < m), "the main preamble comes last");
        assert!(!a.macro_text.contains("\\late"));
    }

    #[test]
    fn outline_handles_paragraphs_frames_and_imports() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{beamer}\n\\begin{document}\n\\begin{frame}{Intro}\nHi\n\\end{frame}\n\\frametitle{Two}\n\\paragraph{Para}\n\\input sub/a\n\\import{sub/}{b}\n\\end{document}\n",
        );
        write(d.path(), "sub/a.tex", "\\section{A}\n");
        write(d.path(), "sub/b.tex", "\\section{B}\n");
        let p = Project::open(d.path()).unwrap();
        let got: Vec<_> = outline(&p)
            .headings
            .iter()
            .map(|h| (h.level, h.title.clone()))
            .collect();
        assert_eq!(
            got,
            [
                (3, "Intro".into()),
                (3, "Two".into()),
                (5, "Para".into()),
                (2, "A".into()),
                (2, "B".into()),
            ]
        );
    }

    fn write(dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn finds_main_by_documentclass() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "thesis.tex",
            "\\documentclass{book}\n\\input{chapters/a}",
        );
        write(
            d.path(),
            "chapters/a.tex",
            "% \\documentclass{article}\nHello",
        );
        let p = Project::open(d.path()).unwrap();
        assert_eq!(p.main, PathBuf::from("thesis.tex"));
        assert_eq!(p.main_candidates.len(), 1);
        assert!(p.pdf_path().ends_with(".lemmata/build/thesis.pdf"));
    }

    #[test]
    fn prefers_main_tex_and_respects_config() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.tex", "\\documentclass{article}");
        write(d.path(), "main.tex", "\\documentclass{article}");
        assert_eq!(
            Project::open(d.path()).unwrap().main,
            PathBuf::from("main.tex")
        );

        write(
            d.path(),
            CONFIG_FILE,
            "main = \"a.tex\"\nengine = \"xelatex\"\n",
        );
        let p = Project::open(d.path()).unwrap();
        assert_eq!(p.main, PathBuf::from("a.tex"));
        assert_eq!(p.config.engine, Engine::Xelatex);
        assert!(!p.config.shell_escape);
    }

    #[test]
    fn a_frame_after_unicode_space_doesnt_panic() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{beamer}\n\\begin{document}\n\\begin\u{3000}\u{3000}\u{3000}{frame}{Title}\n\\end{frame}\n\\end{document}\n",
        )
        .unwrap();
        let p = Project::open(d.path()).unwrap();
        let _ = outline(&p);
    }

    /// A project's link to /dev/zero and a named pipe, as .tex files and as an \input: opening
    /// and analysing it neither fills memory nor waits forever.
    #[cfg(unix)]
    #[test]
    fn endless_files_and_pipes_are_not_read() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\section{A}\n\\input{zero}\n\\input{pipe}\n\\end{document}\n",
        )
        .unwrap();
        std::os::unix::fs::symlink("/dev/zero", root.join("zero.tex")).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(root.join("pipe.tex"))
                .status()
                .unwrap()
                .success()
        );
        let started = std::time::Instant::now();
        let p = Project::open(root).unwrap();
        assert_eq!(p.main, PathBuf::from("main.tex"));
        let a = analyze(&p, &tree(&p.root, &p.config.outdir));
        assert_eq!(a.outline.headings.len(), 1);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn an_untrusted_outline_stays_inside_the_project() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("p");
        std::fs::create_dir_all(root.join("ch")).unwrap();
        std::fs::write(d.path().join("outside.tex"), "\\section{Outside}\n").unwrap();
        std::fs::write(root.join("ch/in.tex"), "\\section{Inside}\n").unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\input{./ch/in}\n\\input{../outside}\n\\end{document}\n",
        )
        .unwrap();
        let mut p = Project::open(&root).unwrap();
        let titles = |p: &Project| {
            outline(p)
                .headings
                .into_iter()
                .map(|h| h.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(titles(&p), ["Inside"]);
        p.trusted = true;
        assert_eq!(titles(&p), ["Inside", "Outside"]);
    }

    #[test]
    fn a_main_file_with_dots_has_its_own_pdf() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("paper.v2.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        assert!(
            p.pdf_path().ends_with(".lemmata/build/paper.v2.pdf"),
            "{:?}",
            p.pdf_path()
        );
        assert!(
            p.log_path().ends_with(".lemmata/build/paper.v2.log"),
            "{:?}",
            p.log_path()
        );
    }

    #[test]
    fn names_a_shell_would_act_on_are_spotted() {
        for bad in ["a`id`.tex", "$(id)", "a;b", "x|y", "a\"b", "%PATH%", "a\nb"] {
            assert!(shell_unsafe(bad), "{bad:?}");
        }
        for good in [
            "main.tex",
            "Einführung.tex",
            "my chapter.tex",
            "src/ch-1_a.tex",
            ".lemmata/build",
        ] {
            assert!(!shell_unsafe(good), "{good:?}");
        }
    }

    #[test]
    fn a_latexmkrc_anywhere_or_shell_escape_runs_programs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let config = Config::default();
        assert!(!runs_programs(d.path(), &config));
        std::fs::create_dir_all(d.path().join("ch/deep")).unwrap();
        std::fs::write(d.path().join("ch/deep/.latexmkrc"), "").unwrap();
        assert!(
            runs_programs(d.path(), &config),
            "a latexmkrc in a subfolder"
        );
        std::fs::remove_file(d.path().join("ch/deep/.latexmkrc")).unwrap();
        // The build folder's contents are the build's own.
        std::fs::create_dir_all(d.path().join(".lemmata/build")).unwrap();
        std::fs::write(d.path().join(".lemmata/build/latexmkrc"), "").unwrap();
        assert!(!runs_programs(d.path(), &config));
        let escape = Config {
            shell_escape: true,
            ..Config::default()
        };
        assert!(runs_programs(d.path(), &escape));
    }

    #[test]
    fn unsafe_build_folders_fall_back_to_the_default() {
        for bad in [".", "./", "..", "../out", "/tmp/x", "", "a/../..", "out\nx"] {
            assert!(!valid_outdir(bad), "{bad:?}");
        }
        for good in [".lemmata/build", "build", "out/pdf", "./build"] {
            assert!(valid_outdir(good), "{good:?}");
        }
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        write(
            d.path(),
            "lemmata.toml",
            "outdir = \".\"\nfigures_dir = \"../..\"\n",
        );
        let p = Project::open(d.path()).unwrap();
        assert_eq!(p.config.outdir, DEFAULT_OUTDIR);
        assert_eq!(
            p.config.figures_dir, "figures",
            "pasted images stay inside the project"
        );
    }

    #[test]
    fn targets_survive_a_config_round_trip() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        write(d.path(), "slides.tex", "\\documentclass{beamer}");
        let mut p = Project::open(d.path()).unwrap();
        p.config.targets = vec![
            Target {
                name: "Paper".into(),
                main: "main.tex".into(),
                engine: None,
            },
            Target {
                name: "Slides".into(),
                main: "slides.tex".into(),
                engine: Some(Engine::Xelatex),
            },
        ];
        p.save_config().unwrap();
        let text = fs::read_to_string(d.path().join("lemmata.toml")).unwrap();
        assert!(text.contains("[[targets]]") && text.contains("xelatex"));
        let again = Project::open(d.path()).unwrap();
        assert_eq!(again.config.targets, p.config.targets);
        // Projects without targets don't gain an empty table.
        let q = tempfile::tempdir().unwrap();
        write(q.path(), "main.tex", "\\documentclass{article}");
        let plain = Project::open(q.path()).unwrap();
        plain.save_config().unwrap();
        assert!(
            !fs::read_to_string(q.path().join("lemmata.toml"))
                .unwrap()
                .contains("targets")
        );
    }

    #[test]
    fn tree_skips_hidden_and_build() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        write(d.path(), ".lemmata/build/main.pdf", "");
        write(d.path(), ".git/HEAD", "");
        write(d.path(), "figures/a.png", "");
        let t = tree(d.path(), ".lemmata/build");
        let names: Vec<_> = t.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["figures", "main.tex"]);
        assert_eq!(t[0].children[0].path, "figures/a.png");
    }

    #[test]
    fn only_the_build_folder_itself_is_left_out() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        write(d.path(), "build/main.pdf", "");
        write(d.path(), "chapters/build/notes.tex", "");
        for outdir in ["build", "./build", "build/"] {
            let t = tree(d.path(), outdir);
            let names: Vec<_> = t.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, ["chapters", "main.tex"], "{outdir}");
            assert_eq!(t[0].children[0].name, "build");
        }
    }

    #[test]
    fn tree_reports_size_and_modified_time() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "12345");
        write(d.path(), "figures/a.png", "");
        let t = tree(d.path(), ".lemmata/build");
        let main = t.iter().find(|e| e.name == "main.tex").unwrap();
        assert_eq!(main.size, 5);
        assert!(main.modified > 1_600_000_000);
        assert_eq!(t[0].size, 0, "folders have no size");
    }

    #[test]
    fn explicit_main_must_be_a_file_inside_the_project() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        write(d.path(), "sub/ok.tex", "x");
        fs::create_dir(d.path().join("dir.tex")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "out.tex", "x");
        let abs = outside.path().join("out.tex");
        let abs = abs.to_string_lossy().replace('\\', "/");
        for bad in ["gone.tex", "dir.tex", "../out.tex", abs.as_str()] {
            write(d.path(), CONFIG_FILE, &format!("main = \"{bad}\"\n"));
            match Project::open(d.path()) {
                Err(Error::MainMissing(m)) => assert_eq!(m, PathBuf::from(bad)),
                other => panic!("{bad}: {other:?}"),
            }
        }
        let msg = Error::MainMissing("gone.tex".into()).to_string();
        assert_eq!(
            msg,
            "The main file gone.tex set in lemmata.toml doesn't exist."
        );
        write(d.path(), CONFIG_FILE, "main = \"sub/ok.tex\"\n");
        assert_eq!(
            Project::open(d.path()).unwrap().main,
            PathBuf::from("sub/ok.tex")
        );
    }

    #[test]
    fn strips_the_windows_verbatim_prefix() {
        assert_eq!(strip_verbatim(r"\\?\C:\Users\a"), r"C:\Users\a");
        assert_eq!(strip_verbatim(r"\\?\UNC\srv\share\x"), r"\\srv\share\x");
        assert_eq!(strip_verbatim(r"\\?\Volume{1}\x"), r"\\?\Volume{1}\x");
        assert_eq!(strip_verbatim("/home/a"), "/home/a");
        assert_eq!(strip_verbatim(r"C:\a"), r"C:\a");
    }

    #[cfg(unix)]
    #[test]
    fn tree_does_not_follow_symlinked_folders() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        write(d.path(), "real/a.tex", "");
        std::os::unix::fs::symlink(".", d.path().join("loop")).unwrap();
        std::os::unix::fs::symlink("real", d.path().join("alias")).unwrap();
        let t = tree(d.path(), ".lemmata/build");
        let names: Vec<_> = t.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alias", "loop", "real", "main.tex"]);
        for link in &t[..2] {
            assert!(link.is_dir && link.children.is_empty(), "{}", link.name);
        }
        assert_eq!(t[2].children.len(), 1);
    }

    #[test]
    fn save_config_keeps_comments_and_unknown_keys() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        write(
            d.path(),
            CONFIG_FILE,
            "# my project\nfuture_option = 42\nengine = \"xelatex\" # for the font\nwords = [\"foo\"]\n",
        );
        let mut p = Project::open(d.path()).unwrap();
        p.config.bib = Bib::Bibtex;
        p.config.words.clear();
        p.save_config().unwrap();
        let text = fs::read_to_string(d.path().join(CONFIG_FILE)).unwrap();
        assert!(
            text.starts_with("# my project\nfuture_option = 42\n"),
            "{text}"
        );
        assert!(
            text.contains("engine = \"xelatex\" # for the font"),
            "{text}"
        );
        assert!(
            text.contains("bib = \"bibtex\"") && !text.contains("words"),
            "{text}"
        );
        assert!(!d.path().join("lemmata.toml.tmp").exists());
        let again = Project::open(d.path()).unwrap();
        assert_eq!(
            (again.config.engine, again.config.bib),
            (Engine::Xelatex, Bib::Bibtex)
        );
        // Changing a value that has a trailing comment keeps the comment.
        p.config.engine = Engine::Lualatex;
        p.save_config().unwrap();
        let text = fs::read_to_string(d.path().join(CONFIG_FILE)).unwrap();
        assert!(
            text.contains("engine = \"lualatex\" # for the font"),
            "{text}"
        );
    }

    #[test]
    fn ignored_grammar_rules_and_words_round_trip_and_can_be_removed() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        let mut p = Project::open(d.path()).unwrap();
        p.config.words = vec!["lemmata".into(), "synctex".into()];
        p.config.grammar_ignore = vec!["EN_QUOTES".into()];
        p.save_config().unwrap();
        let mut again = Project::open(d.path()).unwrap();
        assert_eq!(again.config.grammar_ignore, ["EN_QUOTES"]);
        // Removing them in Project settings takes the keys out of the file.
        again.config.words.retain(|w| w != "lemmata");
        again.config.grammar_ignore.clear();
        again.save_config().unwrap();
        let text = fs::read_to_string(d.path().join(CONFIG_FILE)).unwrap();
        assert!(
            text.contains("synctex")
                && !text.contains("lemmata\"")
                && !text.contains("grammar_ignore"),
            "{text}"
        );
    }

    #[test]
    fn save_config_creates_the_file() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        Project::open(d.path()).unwrap().save_config().unwrap();
        assert!(
            fs::read_to_string(d.path().join(CONFIG_FILE))
                .unwrap()
                .contains("engine")
        );
    }

    #[test]
    fn fast_preamble_is_on_unless_turned_off() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        let mut p = Project::open(d.path()).unwrap();
        assert!(p.config.fast_preamble);
        p.config.fast_preamble = false;
        p.save_config().unwrap();
        let text = fs::read_to_string(d.path().join(CONFIG_FILE)).unwrap();
        assert!(text.contains("fast_preamble = false"), "{text}");
        assert!(!Project::open(d.path()).unwrap().config.fast_preamble);
        p.config.fast_preamble = true;
        p.save_config().unwrap();
        let text = fs::read_to_string(d.path().join(CONFIG_FILE)).unwrap();
        assert!(!text.contains("fast_preamble"), "{text}");
    }

    #[test]
    fn the_chapters_a_main_file_includes_are_listed_once() {
        let main = "\\include{a}\n% \\include{b}\n\\include{chapters/c} \\input{d} \\include{a}\n";
        assert_eq!(included_chapters(main), ["a", "chapters/c"]);
    }

    #[test]
    fn include_only_is_saved_and_only_plain_names_are_used() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        let mut p = Project::open(d.path()).unwrap();
        p.config.include_only = ["chapters/a", "../x", "/etc/passwd", "a,b", "c}\\input{x"]
            .map(String::from)
            .to_vec();
        p.save_config().unwrap();
        let again = Project::open(d.path()).unwrap();
        assert_eq!(again.config.include_only.len(), 5);
        assert_eq!(again.config.include_only_names(), ["chapters/a"]);
        p.config.include_only.clear();
        p.save_config().unwrap();
        let text = fs::read_to_string(d.path().join(CONFIG_FILE)).unwrap();
        assert!(!text.contains("include_only"), "{text}");
    }

    #[test]
    fn empty_folder_has_no_main() {
        let d = tempfile::tempdir().unwrap();
        assert!(matches!(Project::open(d.path()), Err(Error::NoMainFile(_))));
    }

    #[test]
    fn outline_follows_inputs_in_order() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{report}\n\\begin{document}\n\\chapter{Intro}\n% \\section{Hidden}\n\\input{chapters/method}\n\\section*{Coda with \\emph{style}}\n\\end{document}\n",
        );
        write(
            d.path(),
            "chapters/method.tex",
            "\\section[Short]{Method $x$}\\label{sec:m}\n\\subsection{Setup}\n\\input{chapters/method}\n",
        );
        let p = Project::open(d.path()).unwrap();
        let o = outline(&p).headings;
        let got: Vec<_> = o
            .iter()
            .map(|h| (h.level, h.title.as_str(), h.file.as_str(), h.line))
            .collect();
        assert_eq!(
            got,
            [
                (1, "Intro", "main.tex", 3),
                (2, "Method x", "chapters/method.tex", 1),
                (3, "Setup", "chapters/method.tex", 2),
                (2, "Coda with style", "main.tex", 6),
            ]
        );
    }

    #[test]
    fn the_outline_follows_dotted_names_and_subimport_like_latex_does() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\input{sec2.1}\n\\input{chapters/a}\n\\end{document}\n",
        );
        write(d.path(), "sec2.1.tex", "\\section{Dotted}\n");
        write(d.path(), "chapters/a.tex", "\\subimport{figs/}{b}\n");
        write(d.path(), "chapters/figs/b.tex", "\\section{Imported}\n");
        let o = outline(&Project::open(d.path()).unwrap());
        let titles: Vec<_> = o.headings.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(titles, ["Dotted", "Imported"]);
    }

    #[test]
    fn counts_words_per_section_in_the_body() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\title{Not counted}\n\\begin{document}\nTwo words.\n\\section{Intro}\nThree more words~\\cite{k}.\n\\input{b}\n\\end{document}\n",
        );
        write(d.path(), "b.tex", "\\subsection{Sub}\nFour words in b.\n");
        let o = outline(&Project::open(d.path()).unwrap());
        let counts: Vec<_> = o
            .headings
            .iter()
            .map(|h| (h.title.as_str(), h.words))
            .collect();
        // Heading titles count as words of their section.
        assert_eq!(counts, [("Intro", 4), ("Sub", 5)]);
        assert_eq!(o.total_words, 11);
    }

    #[test]
    fn one_analysis_batch_reads_each_source_once() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\\label{sec:i}\n\\input{chapters/method}\n\\end{document}\n",
        );
        write(
            d.path(),
            "chapters/method.tex",
            "\\section{Method}\\label{sec:m}\n",
        );
        let p = Project::open(d.path()).unwrap();
        let entries = tree(&p.root, &p.config.outdir);
        let mut reads = Vec::new();
        let analysis = analyze_with(&p, &entries, |path| {
            reads.push(path.to_owned());
            fs::read_to_string(path)
        });
        reads.sort();
        assert_eq!(
            reads,
            [p.root.join("chapters/method.tex"), p.root.join("main.tex")]
        );
        assert_eq!(analysis.outline.headings.len(), 2);
        assert_eq!(analysis.labels.len(), 2);
    }

    #[test]
    fn shell_unsafe_catches_extended_metacharacters() {
        // BUG-031: `#`, `[`, `]`, `{`, `}`, `~` are always rejected; `\` is rejected anywhere on
        // Unix and rejected when trailing on Windows while normal Windows path separators pass.
        for bad in [
            "a#b.tex",
            "a[0].tex",
            "a]b.tex",
            "{a,b}.tex",
            "a}b.tex",
            "~user/main.tex",
            "trailing\\",
        ] {
            assert!(shell_unsafe(bad), "expected shell_unsafe({bad:?}) == true");
            assert!(shell_unsafe_for(bad, false));
            assert!(shell_unsafe_for(bad, true));
        }
        // Internal backslashes: rejected on Unix, allowed as path separators on Windows.
        for win_path in [r"a\b.tex", r"chapters\main.tex", r".lemmata\build"] {
            assert!(shell_unsafe_for(win_path, false), "unix: {win_path:?}");
            assert!(!shell_unsafe_for(win_path, true), "windows: {win_path:?}");
            assert_eq!(shell_unsafe(win_path), !cfg!(windows));
        }
    }

    #[test]
    fn runs_programs_detects_case_insensitive_latexmkrc() {
        // BUG-013: mixed/upper case Latexmkrc / .LATEXMKRC must trigger runs_programs.
        let config = Config::default();
        for name in ["Latexmkrc", "LATEXMKRC", ".Latexmkrc", ".LATEXMKRC"] {
            let d = tempfile::tempdir().unwrap();
            write(d.path(), "main.tex", "\\documentclass{article}");
            write(d.path(), name, "# perl\n");
            assert!(
                runs_programs(d.path(), &config),
                "root {name} must be detected"
            );

            let sub = tempfile::tempdir().unwrap();
            write(sub.path(), "main.tex", "\\documentclass{article}");
            write(sub.path(), &format!("chapters/{name}"), "# perl\n");
            assert!(
                runs_programs(sub.path(), &config),
                "nested {name} must be detected"
            );

            // Still ignored inside build outdir.
            let out = tempfile::tempdir().unwrap();
            write(out.path(), "main.tex", "\\documentclass{article}");
            write(out.path(), &format!(".lemmata/build/{name}"), "# perl\n");
            assert!(
                !runs_programs(out.path(), &config),
                "outdir {name} must be ignored"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_outline_and_source_snapshot_reject_external_symlinks_and_unc() {
        // BUG-012: symlinks pointing outside the project and Windows UNC targets must not be read
        // when `project.trusted == false`.
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "secret.tex", "\\section{Secret}\n");
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\section{Local}\n\\input{chapters/leak}\n\\input{\\\\attacker.example\\share\\x}\n\\end{document}\n",
        );
        fs::create_dir_all(d.path().join("chapters")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.tex"),
            d.path().join("chapters/leak.tex"),
        )
        .unwrap();

        let mut p = Project::open(d.path()).unwrap();
        let entries = tree(&p.root, &p.config.outdir);

        // Untrusted: symlink is omitted from source_snapshot, source_snapshot_with, outline, and analyze.
        let snap = source_snapshot(&p, &entries);
        assert!(!snap.contains_key(Path::new("chapters/leak.tex")));
        let mut read_paths = Vec::new();
        let snap_custom = source_snapshot_with(&p, &entries, |path| {
            read_paths.push(path.to_path_buf());
            fs::read_to_string(path)
        });
        assert!(!snap_custom.contains_key(Path::new("chapters/leak.tex")));
        assert!(
            !read_paths.iter().any(|r| r.ends_with("leak.tex")),
            "custom reader must not even be invoked for untrusted external symlink"
        );
        let titles: Vec<_> = outline(&p).headings.into_iter().map(|h| h.title).collect();
        assert_eq!(titles, ["Local"]);
        let analysis = analyze(&p, &entries);
        let a_titles: Vec<_> = analysis
            .outline
            .headings
            .into_iter()
            .map(|h| h.title)
            .collect();
        assert_eq!(a_titles, ["Local"]);

        // Trusted: external symlink is allowed.
        p.trusted = true;
        let snap_trusted = source_snapshot(&p, &entries);
        assert!(snap_trusted.contains_key(Path::new("chapters/leak.tex")));
        let titles_trusted: Vec<_> = outline(&p).headings.into_iter().map(|h| h.title).collect();
        assert_eq!(titles_trusted, ["Local", "Secret"]);
    }
}
