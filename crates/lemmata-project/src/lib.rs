//! A Lemmata project is a plain folder. `lemmata.toml` is optional; without
//! it the main file is the `.tex` file containing `\documentclass`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub mod export;
pub mod extras;
pub mod paths;
pub mod prose;
pub mod relpath;
pub mod symbols;
pub mod templates;

pub use paths::{decode_path_key, encode_path_key, path_from, path_key_is_plain, path_os};
pub use relpath::{RelPath, rel_text};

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
    #[error("{}", lemmata_env::fs::non_utf8_error(.0))]
    NonUtf8Path(PathBuf),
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
    Auto,
    Biber,
    Bibtex,
}

impl Bib {
    pub fn is_auto(&self) -> bool {
        matches!(self, Bib::Auto)
    }
}

/// Bibliography style detected for a project, resolving `Bib::Auto` for callers such as Zotero
/// export (`BD-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BibStyle {
    Biblatex,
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

/// Optional repository-level AI lock in `lemmata.toml` (`[ai] disabled = true`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiProjectConfig {
    /// When true, Lemmata disables AI for this repository regardless of user preferences.
    #[serde(skip_serializing_if = "is_false")]
    pub disabled: bool,
}

impl AiProjectConfig {
    pub fn is_default(&self) -> bool {
        !self.disabled
    }
}

/// `[preflight]` in `lemmata.toml`: which submission profile `lemmata preflight` checks against,
/// and per-project overrides of that profile's limits. Every key is optional; an unset key keeps
/// the profile's own value (`lemmata-preflight` owns the profiles).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PreflightConfig {
    /// `arxiv`, `ieee`, `acm`, `thesis` or `generic`. Unset means `generic`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The PDF may not have more pages than this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_pages: Option<u32>,
    /// The PDF may not have fewer pages than this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_pages: Option<u32>,
    /// The document body may not have more words than this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_words: Option<u32>,
    /// The document body may not have fewer words than this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_words: Option<u32>,
    /// `true`: `TODO`/`FIXME` markers are reported but never block. `false`: they always do.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_todos: Option<bool>,
    /// `true`: figure files no `\includegraphics` uses are not reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_unused_figures: Option<bool>,
    /// `true`: `.bib` entries nothing cites are not reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_unused_bib: Option<bool>,
    /// Overfull hboxes up to this many points (whole points) are not reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overfull_tolerance_pt: Option<u32>,
}

impl PreflightConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub main: Option<String>,
    pub engine: Engine,
    #[serde(skip_serializing_if = "Bib::is_auto")]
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
    /// Optional repository-level AI lock (`[ai] disabled = true`).
    #[serde(default, skip_serializing_if = "AiProjectConfig::is_default")]
    pub ai: AiProjectConfig,
    /// Submission pre-flight profile and its overrides (`[preflight]`).
    #[serde(skip_serializing_if = "PreflightConfig::is_default")]
    pub preflight: PreflightConfig,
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

    /// `main` as a path, relative to the project root.
    pub fn main_path(&self) -> Option<PathBuf> {
        self.main.as_deref().map(PathBuf::from)
    }

    /// `outdir` as a path, relative to the project root.
    pub fn outdir_path(&self) -> PathBuf {
        PathBuf::from(&self.outdir)
    }

    /// `figures_dir` as a path, relative to the project root.
    pub fn figures_dir_path(&self) -> PathBuf {
        PathBuf::from(&self.figures_dir)
    }

    /// The text TOML can hold for `path`. lemmata.toml is UTF-8, so a non-UTF-8 name has no
    /// representation: it is refused rather than saved as U+FFFD, which would point at a
    /// different file the next time the project opens.
    fn toml_path(path: &Path) -> Result<String> {
        match path.to_str() {
            Some(text) => Ok(text.to_owned()),
            None => Err(Error::NonUtf8Path(path.to_path_buf())),
        }
    }

    /// Sets `main` from an exact path (or clears it), refusing a name TOML can't store.
    pub fn set_main(&mut self, main: Option<&Path>) -> Result<()> {
        self.main = main.map(Self::toml_path).transpose()?;
        Ok(())
    }

    /// Sets `outdir` from an exact path, refusing a name TOML can't store.
    pub fn set_outdir(&mut self, outdir: &Path) -> Result<()> {
        self.outdir = Self::toml_path(outdir)?;
        Ok(())
    }

    /// Sets `figures_dir` from an exact path, refusing a name TOML can't store.
    pub fn set_figures_dir(&mut self, figures_dir: &Path) -> Result<()> {
        self.figures_dir = Self::toml_path(figures_dir)?;
        Ok(())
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

/// True when the `\` at `backslash_pos` starts a real LaTeX command: an even number of
/// backslashes precedes it. So `\\section` (a line break, then the word "section") is not a
/// command, while `\\\section` is (`BUG-143`).
pub(crate) fn is_real_command(line: &str, backslash_pos: usize) -> bool {
    let preceding = line.as_bytes()[..backslash_pos]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count();
    preceding % 2 == 0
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
            ai: AiProjectConfig::default(),
            preflight: PreflightConfig::default(),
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
        Self::open_with_tree_trusted(root, false)
    }

    /// [`open_with_tree`](Self::open_with_tree), walking the tree once for a project the user
    /// already trusts (so a symlink's target size and kind are resolved from the start).
    pub fn open_with_tree_trusted(
        root: impl AsRef<Path>,
        trusted: bool,
    ) -> Result<(Project, Vec<Entry>)> {
        Self::open_with_tree_kind(root.as_ref(), trusted, false)
    }

    /// [`open_with_tree_trusted`](Self::open_with_tree_trusted), listing non-UTF-8 names too
    /// ([`tree_all`]): entries keep their exact path in [`Entry::path_exact`].
    pub fn open_with_tree_all_trusted(
        root: impl AsRef<Path>,
        trusted: bool,
    ) -> Result<(Project, Vec<Entry>)> {
        Self::open_with_tree_kind(root.as_ref(), trusted, true)
    }

    fn open_with_tree_kind(root: &Path, trusted: bool, all: bool) -> Result<(Project, Vec<Entry>)> {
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
        let entries = if all {
            tree_all_with_trust(&root, &config.outdir, trusted)
        } else {
            tree_with_trust(&root, &config.outdir, trusted)
        };
        let main_candidates = find_main_candidates(&root, &entries);
        let main = match &config.main {
            Some(m) => {
                let m = tidy_main(Path::new(m));
                if !main_inside(&root, &m) {
                    return Err(Error::MainMissing(m));
                }
                m
            }
            None => {
                let picked = pick_main(&root, &main_candidates)
                    .ok_or_else(|| Error::NoMainFile(root.clone()))?;
                // "% !TeX root = ../thesis.tex" in the picked file names the real main file.
                resolve_root_for(&root, &picked).unwrap_or(picked)
            }
        };
        // "% !TeX program = xelatex" sets the engine when lemmata.toml doesn't.
        if !sets_key(&root, "engine")
            && let Some(engine) = magic_engine(&root.join(&main))
        {
            config.engine = engine;
        }
        Ok((
            Project {
                root,
                config,
                main,
                main_candidates,
                trusted,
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
        lemmata_env::fs::write_atomic(&path, doc.to_string().as_bytes())
            .map(|_| ())
            .map_err(|source| Error::Io { path, source })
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
    "ai",
    "preflight",
];

/// `main` as written in `lemmata.toml` without its `.` components: `./main.tex` and
/// `.\main.tex` (a Windows editor writes the latter) name `main.tex`. The interface keys its
/// tabs by project-relative paths, which have no `.` component, so the open project's main file
/// must not keep one. Anything else (`..`, an absolute path) is left for [`main_inside`] to
/// refuse.
pub fn tidy_main(main: &Path) -> PathBuf {
    main.components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect()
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
    let p = match p.to_str() {
        Some(s) => PathBuf::from(strip_verbatim(s)),
        // A name with a lone surrogate has no exact text form: re-parsing the
        // lossy string would point at another file (F10).
        None => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                lemmata_env::fs::non_utf8_error(&p),
            ));
        }
    };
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
    // At open time the project is untrusted by definition: only in-project content is read, so
    // a `lemmata.toml` link pointing outside it is not followed. The project still opens with
    // the defaults; saving its settings then fails on the write side (see `may_write`).
    match lemmata_env::fs::read_project_text(
        root,
        false,
        Path::new(CONFIG_FILE),
        lemmata_env::fs::TEXT_LIMIT,
    ) {
        Ok(text) => Ok(toml::from_str(&text)?),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            Ok(Config::default())
        }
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
            if file_has_documentclass(&full) {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    visit(root, entries, &mut found);
    found.sort_by_key(|p| (p.components().count(), p.clone()));
    found
}

/// Byte index of an unescaped `\documentclass` command in a `CodeScanner`-masked line.
fn find_documentclass_pos(code: &str) -> Option<usize> {
    let needle = "\\documentclass";
    let bytes = code.as_bytes();
    let mut at = 0;
    while let Some(rel) = code[at..].find(needle) {
        let pos = at + rel;
        let preceding = bytes[..pos]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count();
        let after = pos + needle.len();
        let next_alpha = code[after..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic());
        if preceding % 2 == 0 && !next_alpha {
            return Some(pos);
        }
        at = after;
    }
    None
}

/// Reads `full` line-by-line with lossy UTF-8 decoding (tolerating Windows-1252 / Latin-1 `.tex`
/// files, `BUG-060`) to check whether it contains an uncommented `\documentclass`.
fn file_has_documentclass(full: &Path) -> bool {
    use std::io::{BufRead, Read};
    let Ok(file) = fs::File::open(full) else {
        return false;
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut reader = std::io::BufReader::new(file.take(lemmata_env::fs::TEXT_LIMIT));
    let mut buf = Vec::new();
    let mut scanner = CodeScanner::default();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => return false,
            Ok(_) => {
                let raw = String::from_utf8_lossy(&buf);
                let line = raw.trim_end_matches(['\r', '\n']);
                let masked = scanner.mask_line(line);
                if find_documentclass_pos(masked.as_ref()).is_some() {
                    return true;
                }
            }
            Err(_) => return false,
        }
    }
}

/// Extracts the class name from masked text starting at `\documentclass...`.
fn extract_documentclass_name(from_cmd: &str) -> Option<String> {
    let after = from_cmd.strip_prefix("\\documentclass")?;
    let rest = skip_optional(after);
    braced(rest).map(|s| s.trim().to_string())
}

/// Reads the class name of the first uncommented `\documentclass[...]{class}` in `full`,
/// tolerating Windows-1252 / Latin-1 files and multi-line optional arguments.
fn file_documentclass_name(full: &Path) -> Option<String> {
    use std::io::{BufRead, Read};
    let file = fs::File::open(full).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut reader = std::io::BufReader::new(file.take(lemmata_env::fs::TEXT_LIMIT));
    let mut buf = Vec::new();
    let mut scanner = CodeScanner::default();
    let mut pending: Option<String> = None;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => return None,
            Ok(_) => {
                let raw = String::from_utf8_lossy(&buf);
                let line = raw.trim_end_matches(['\r', '\n']);
                let masked = scanner.mask_line(line);
                if let Some(acc) = pending.as_mut() {
                    acc.push('\n');
                    acc.push_str(masked.as_ref());
                    if let Some(name) = extract_documentclass_name(acc) {
                        return Some(name);
                    }
                    if acc.len() > 8192 {
                        return None;
                    }
                } else if let Some(pos) = find_documentclass_pos(masked.as_ref()) {
                    let tail = &masked.as_ref()[pos..];
                    if let Some(name) = extract_documentclass_name(tail) {
                        return Some(name);
                    }
                    pending = Some(tail.to_string());
                }
            }
            Err(_) => return None,
        }
    }
}

/// A `% !<prefix> <key> = value` comment (also `TS-<key>`) near the top of a file,
/// as TeXShop, TeXstudio and VS Code read them.
fn magic_directive(file: &Path, prefix: &str, key: &str) -> Option<String> {
    let text = lemmata_env::fs::read_text(file).ok()?;
    text.lines().take(40).find_map(|line| {
        let rest = line
            .trim_start()
            .strip_prefix('%')?
            .trim_start()
            .strip_prefix('!')?
            .trim_start();
        let rest = rest
            .get(..prefix.len())
            .filter(|t| t.eq_ignore_ascii_case(prefix))
            .map(|_| &rest[prefix.len()..])?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let (name, value) = rest.trim_start().split_once('=')?;
        let name = name.trim().to_ascii_lowercase();
        (name == key || name == format!("ts-{key}"))
            .then(|| value.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

/// A `% !TeX <key> = value` comment (also `TS-<key>`) near the top of `file`.
fn magic(file: &Path, key: &str) -> Option<String> {
    magic_directive(file, "tex", key)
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

/// Parses a bibliography engine name from a `% !BIB program` / `% !BIB TS-program` directive.
pub fn bib_named(program: &str) -> Option<Bib> {
    match program.trim().to_ascii_lowercase().as_str() {
        "biber" => Some(Bib::Biber),
        "bibtex" | "bibtex8" | "bibtexu" => Some(Bib::Bibtex),
        _ => None,
    }
}

/// Reads a `% !TeX program = ...` / `% !TeX TS-program = ...` directive near the top of `file`.
pub fn magic_engine(file: &Path) -> Option<Engine> {
    magic(file, "program").and_then(|p| engine_named(&p))
}

/// Reads a `% !BIB program = ...` / `% !BIB TS-program = ...` directive near the top of `file`.
pub fn magic_bib(file: &Path) -> Option<Bib> {
    magic_directive(file, "bib", "program").and_then(|p| bib_named(&p))
}

/// Whether `lemmata.toml` in `root` explicitly sets `key`.
pub fn config_sets_key(root: &Path, key: &str) -> bool {
    sets_key(root, key)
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

/// Resolves a `% !TeX root = ...` chain starting from `active_file` (relative to `root`, or an
/// absolute path inside `root`), enforcing a depth cap of 8 hops, cycle safety, and
/// `inside_rel` / `main_inside` containment (`BD-5`).
///
/// Returns `None` when `active_file` declares no valid in-project `% !TeX root`, escapes `root`,
/// forms a cycle, or exceeds 8 hops.
pub fn resolve_root_for(root: &Path, active_file: &Path) -> Option<PathBuf> {
    const MAX_DEPTH: usize = 8;
    let root_canon = canonical(root).ok()?;
    let start = if active_file.is_absolute() {
        let rel = active_file
            .strip_prefix(root)
            .or_else(|_| active_file.strip_prefix(&root_canon))
            .ok()?;
        normalize(rel)
    } else {
        normalize(active_file)
    };
    // Exact text only: a lossy name could name a different file, whose directive
    // would then be followed (F10).
    let start_str = start.to_str().map(|s| s.replace('\\', "/"))?;
    let start = lemmata_env::fs::inside_rel(&start_str)?;
    if !main_inside(&root_canon, &start) {
        return None;
    }

    let resolve_step = |cur: &Path, raw: &str| -> Option<PathBuf> {
        let raw_norm = raw.replace('\\', "/");
        let dir = cur.parent().unwrap_or(Path::new(""));
        let next = normalize(&dir.join(&raw_norm));
        let next_str = next.to_str().map(|s| s.replace('\\', "/"))?;
        if let Some(rel) = lemmata_env::fs::inside_rel(&next_str)
            && main_inside(&root_canon, &rel)
        {
            return Some(rel);
        }
        if next.extension().is_none() {
            let mut with_tex = next.into_os_string();
            with_tex.push(".tex");
            let with_tex = PathBuf::from(with_tex);
            let with_tex_str = with_tex.to_str().map(|s| s.replace('\\', "/"))?;
            if let Some(rel) = lemmata_env::fs::inside_rel(&with_tex_str)
                && main_inside(&root_canon, &rel)
            {
                return Some(rel);
            }
        }
        None
    };

    let mut cur = start;
    let mut seen = std::collections::HashSet::new();
    seen.insert(cur.clone());
    let mut followed = false;

    for _ in 0..MAX_DEPTH {
        let Some(raw) = magic(&root_canon.join(&cur), "root") else {
            return followed.then_some(cur);
        };
        let Some(next) = resolve_step(&cur, &raw) else {
            return followed.then_some(cur);
        };
        if next == cur {
            return Some(cur);
        }
        if !seen.insert(next.clone()) {
            return None;
        }
        cur = next;
        followed = true;
    }

    // At MAX_DEPTH hops, accept if `cur` is terminal (no directive, invalid directive, or self-root),
    // otherwise reject chains deeper than MAX_DEPTH.
    match magic(&root_canon.join(&cur), "root") {
        None => Some(cur),
        Some(raw) => match resolve_step(&cur, &raw) {
            None => Some(cur),
            Some(next) if next == cur => Some(cur),
            Some(_) => None,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateRole {
    Root,
    Subfile,
}

fn candidate_role(root: &Path, candidate: &Path) -> CandidateRole {
    if file_documentclass_name(&root.join(candidate))
        .is_some_and(|c| matches!(c.as_str(), "subfiles" | "standalone"))
    {
        return CandidateRole::Subfile;
    }
    if resolve_root_for(root, candidate).is_some_and(|resolved| resolved != candidate) {
        return CandidateRole::Subfile;
    }
    CandidateRole::Root
}

/// Prefers non-subfile/standalone root documents (`BD-5`), then `main.tex`, then the shallowest
/// candidate.
fn pick_main(root: &Path, candidates: &[PathBuf]) -> Option<PathBuf> {
    let pick_among = |list: &[&PathBuf]| -> Option<PathBuf> {
        list.iter()
            .find(|p| p.file_name().is_some_and(|n| n == "main.tex"))
            .or_else(|| list.first())
            .map(|p| (*p).clone())
    };
    let roots: Vec<&PathBuf> = candidates
        .iter()
        .filter(|p| candidate_role(root, p) == CandidateRole::Root)
        .collect();
    if !roots.is_empty() {
        return pick_among(&roots);
    }
    let all: Vec<&PathBuf> = candidates.iter().collect();
    pick_among(&all)
}

/// Detects whether `project` uses BibLaTeX or classic BibTeX (`BD-1`).
///
/// Honors explicit `project.config.bib` first; under `Bib::Auto`, checks `% !BIB program` /
/// `% !BIB TS-program`, preamble `\usepackage...{biblatex}` / `\RequirePackage...{biblatex}` /
/// `\addbibresource` (following local `\input` / `\usepackage` files inside the preamble), and
/// `<outdir>/<stem>.bcf` presence.
pub fn detect_bib_style(project: &Project) -> BibStyle {
    match project.config.bib {
        Bib::Biber => return BibStyle::Biblatex,
        Bib::Bibtex => return BibStyle::Bibtex,
        Bib::Auto => {}
    }
    if let Some(bib) = magic_bib(&project.main_abs()) {
        return match bib {
            Bib::Biber => BibStyle::Biblatex,
            Bib::Bibtex => BibStyle::Bibtex,
            Bib::Auto => BibStyle::Bibtex,
        };
    }
    if preamble_uses_biblatex(project) {
        return BibStyle::Biblatex;
    }
    let mut bcf_name = project.main.file_stem().unwrap_or_default().to_os_string();
    bcf_name.push(".bcf");
    if project.outdir_abs().join(bcf_name).is_file() {
        return BibStyle::Biblatex;
    }
    BibStyle::Bibtex
}

/// Masks comments, verbatim and URLs like `CodeScanner`, keeping the length of `text` exactly
/// (line endings included), so offsets into the result are offsets into `text`.
fn mask_lines(text: &str) -> String {
    let mut scanner = CodeScanner::default();
    let mut out = String::with_capacity(text.len());
    for raw in text.split_inclusive('\n') {
        let body = raw.trim_end_matches(['\r', '\n']);
        let masked = scanner.mask_line(body);
        out.push_str(&masked);
        // `mask_line` stops at a comment (and returns nothing while a verbatim environment stays
        // open), so the rest of the line is not in `masked`. Mask it too, one space per UTF-8
        // byte of each char: the result has `text`'s exact length and char boundaries, so every
        // offset into it is an offset into `text`.
        for c in body[masked.len()..].chars() {
            out.extend(std::iter::repeat_n(' ', c.len_utf8()));
        }
        out.push_str(&raw[body.len()..]);
    }
    out
}

/// The preamble of `text` before the first uncommented `\begin{document}`, or all of `text` if no
/// `\begin{document}` is present yet.
fn preamble_or_all(text: &str) -> &str {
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
    text
}

/// What a preamble walk meets, in reading order.
enum PreambleItem<'a> {
    /// The file's own text between commands (masked, but at the original offsets).
    Text(&'a str),
    /// A command: its name, the rest of the line after it, and its own source text
    /// (`\name`, or `\name*`).
    Command {
        name: &'a str,
        after: &'a str,
        raw: &'a str,
    },
}

/// Whether a visit stops the walk.
enum Visit {
    Continue,
    Stop,
}

/// Walks `main_text`'s preamble and every project file it loads (`\input`/`\include`,
/// `\usepackage` `.sty`, `\documentclass` `.cls`), in reading order, each file once and at
/// most eight levels deep. `read` returns a project file's text, so callers can read from disk
/// or from a snapshot. `visit` sees each file's text interleaved with its commands, and the
/// depth of the file it came from (0 for the main file, 1 for what it loads, ...).
fn walk_preamble(
    project: &Project,
    main_text: &str,
    mut read: impl FnMut(&Path) -> Option<String>,
    mut visit: impl FnMut(PreambleItem<'_>, usize) -> Visit,
) {
    let main_dir = project
        .main
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut seen = std::collections::HashSet::from([project.main.clone()]);

    fn clean_rel(p: PathBuf) -> PathBuf {
        p.components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect()
    }

    fn append_ext(p: &Path, ext: &str) -> PathBuf {
        let mut s = p.as_os_str().to_os_string();
        s.push(".");
        s.push(ext);
        PathBuf::from(s)
    }

    /// Reads the first of `bases` (with `ext` tried first) that exists, then walks it.
    /// Returns whether the walk stopped.
    fn follow(
        bases: [PathBuf; 3],
        ext: &str,
        main_dir: &Path,
        seen: &mut std::collections::HashSet<PathBuf>,
        depth: usize,
        read: &mut impl FnMut(&Path) -> Option<String>,
        visit: &mut impl FnMut(PreambleItem<'_>, usize) -> Visit,
    ) -> bool {
        let found = bases.into_iter().map(clean_rel).find_map(|p| {
            let mut cands = Vec::with_capacity(2);
            if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case(ext)) {
                cands.push(append_ext(&p, ext));
            }
            cands.push(p);
            cands
                .into_iter()
                .find_map(|c| read(&c).map(|body| (c, body)))
        });
        let Some((child, body)) = found else {
            return false;
        };
        if !seen.insert(child.clone()) {
            return false;
        }
        let next_base = child.parent().map(Path::to_path_buf).unwrap_or_default();
        recurse(&body, &next_base, main_dir, seen, depth + 1, read, visit)
    }

    fn recurse(
        text: &str,
        base: &Path,
        main_dir: &Path,
        seen: &mut std::collections::HashSet<PathBuf>,
        depth: usize,
        read: &mut impl FnMut(&Path) -> Option<String>,
        visit: &mut impl FnMut(PreambleItem<'_>, usize) -> Visit,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        let masked = mask_lines(text);
        let mut cursor = 0;
        let mut i = 0;
        while let Some(rel_pos) = masked[i..].find('\\') {
            let bs = i + rel_pos;
            i = bs + 1;
            // `\\section` after a line break is not a command (`BUG-143`).
            if !is_real_command(&masked, bs) {
                continue;
            }
            let rest = &masked[bs + 1..];
            let name_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
            let name = &rest[..name_len];
            let after = rest[name_len..].trim_start_matches('*');
            let cmd_end = bs + 1 + name_len + (rest[name_len..].len() - after.len());
            i = cmd_end;
            if matches!(
                visit(PreambleItem::Text(&text[cursor..bs]), depth),
                Visit::Stop
            ) || matches!(
                visit(
                    PreambleItem::Command {
                        name,
                        after,
                        raw: &text[bs..cmd_end],
                    },
                    depth
                ),
                Visit::Stop
            ) {
                return true;
            }
            cursor = cmd_end;
            let (bases, ext) = match name {
                "usepackage" | "RequirePackage" | "RequirePackageWithOptions" => {
                    let Some(pkgs) = braced(skip_optional(after)) else {
                        continue;
                    };
                    for pkg in pkgs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        let p = Path::new(pkg);
                        let bases = [main_dir.join(p), p.to_path_buf(), base.join(p)];
                        if follow(bases, "sty", main_dir, seen, depth, &mut *read, &mut *visit) {
                            return true;
                        }
                    }
                    continue;
                }
                "documentclass" | "LoadClass" | "LoadClassWithOptions" => {
                    let Some(cls) = braced(skip_optional(after)) else {
                        continue;
                    };
                    let p = Path::new(cls.trim());
                    if cls.trim().is_empty() {
                        continue;
                    }
                    ([main_dir.join(p), p.to_path_buf(), base.join(p)], "cls")
                }
                _ => {
                    let Some(target) = include_target(name, after) else {
                        continue;
                    };
                    let p = Path::new(target.trim());
                    let bases = if name == "subimport" {
                        [base.join(p), main_dir.join(p), p.to_path_buf()]
                    } else {
                        [main_dir.join(p), p.to_path_buf(), base.join(p)]
                    };
                    (bases, "tex")
                }
            };
            if follow(bases, ext, main_dir, seen, depth, &mut *read, &mut *visit) {
                return true;
            }
        }
        matches!(
            visit(PreambleItem::Text(&text[cursor..]), depth),
            Visit::Stop
        )
    }

    recurse(
        main_text, &main_dir, &main_dir, &mut seen, 0, &mut read, &mut visit,
    );
}

/// A project file's text from disk, if it may be read.
fn preamble_file(project: &Project, rel: &Path) -> Option<String> {
    lemmata_env::fs::read_project_text(
        &project.root,
        project.trusted,
        rel,
        lemmata_env::fs::TEXT_LIMIT,
    )
    .ok()
}

fn preamble_uses_biblatex(project: &Project) -> bool {
    let Ok(main_text) = lemmata_env::fs::read_project_text(
        &project.root,
        project.trusted,
        &project.main,
        lemmata_env::fs::TEXT_LIMIT,
    ) else {
        return false;
    };
    let mut found = false;
    walk_preamble(
        project,
        preamble_or_all(&main_text),
        |rel| preamble_file(project, rel),
        |item, _| {
            if let PreambleItem::Command { name, after, .. } = item {
                match name {
                    "addbibresource" => found = true,
                    "usepackage" | "RequirePackage" => {
                        if let Some(pkgs) = braced(skip_optional(after))
                            && pkgs.split(',').any(|p| p.trim() == "biblatex")
                        {
                            found = true;
                        }
                    }
                    _ => {}
                }
            }
            if found { Visit::Stop } else { Visit::Continue }
        },
    );
    found
}

/// Collects all package names loaded across `project`'s preamble (`ED-3`), recursively following
/// `\input`/`\include`/`\import`/`\subimport` files, local `.sty` packages, and local `.cls`
/// classes (respecting `project.trusted` containment and capping recursion depth).
pub fn loaded_packages(project: &Project) -> Vec<String> {
    let Ok(main_text) = lemmata_env::fs::read_project_text(
        &project.root,
        project.trusted,
        &project.main,
        lemmata_env::fs::TEXT_LIMIT,
    ) else {
        return Vec::new();
    };
    let mut pkgs = std::collections::BTreeSet::new();
    walk_preamble(
        project,
        preamble_or_all(&main_text),
        |rel| preamble_file(project, rel),
        |item, _| {
            if let PreambleItem::Command { name, after, .. } = item {
                match name {
                    "usepackage" | "RequirePackage" | "RequirePackageWithOptions" => {
                        if let Some(list) = braced(skip_optional(after)) {
                            for pkg in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                                pkgs.insert(pkg.to_owned());
                            }
                        }
                    }
                    "documentclass" | "LoadClass" | "LoadClassWithOptions" => {
                        if let Some(cls) = braced(skip_optional(after)) {
                            let cls = cls.trim();
                            if !cls.is_empty() {
                                pkgs.insert(cls.to_owned());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Visit::Continue
        },
    );
    pkgs.into_iter().collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// The file name for display: the exact name when it is UTF-8, U+FFFD for invalid bytes.
    /// Address the file with [`Entry::name_exact`].
    pub name: String,
    /// Relative to the project root, with forward slashes. For a non-UTF-8 name this is the
    /// lossy projection for display; address the file with [`Entry::path_exact`].
    pub path: String,
    pub is_dir: bool,
    /// Bytes; 0 for folders.
    pub size: u64,
    /// Last change, seconds since the Unix epoch; 0 when unknown.
    pub modified: u64,
    pub children: Vec<Entry>,
    /// The exact project-relative path. Skipped by serde: the JSON/MCP boundary is UTF-8-only
    /// and refuses non-UTF-8 names through [`RelPath`]'s serialization.
    #[serde(skip)]
    pub path_os: Option<RelPath>,
    /// The exact file name (`tree_all` fills it; `tree` only lists UTF-8 names).
    #[serde(skip)]
    pub name_os: Option<std::ffi::OsString>,
}

impl Entry {
    /// The exact project-relative path, never re-parsed from the lossy `path`.
    ///
    /// `tree`/`tree_all` always fill this. A hand-built entry without it falls back to
    /// parsing `path`, which is exact only when `path` itself is.
    pub fn path_exact(&self) -> Option<RelPath> {
        self.path_os.clone().or_else(|| RelPath::parse(&self.path))
    }

    /// The exact file name.
    pub fn name_exact(&self) -> &std::ffi::OsStr {
        self.name_os
            .as_deref()
            .unwrap_or_else(|| std::ffi::OsStr::new(&self.name))
    }
}

/// Maximum directory nesting depth walked by [`tree`] (`BUG-145`).
pub const MAX_TREE_DEPTH: usize = 32;

/// The project's files for the sidebar, folders first, hidden files and the
/// build folder left out. Only UTF-8 names: the app addresses files by the
/// `String` fields. [`tree_all`] lists the others too, exactly.
pub fn tree(root: &Path, outdir: &str) -> Vec<Entry> {
    tree_with_trust(root, outdir, false)
}

/// Like [`tree`], but when `trusted` is `true`, resolves target size and modification time for
/// symlinks pointing outside `root` (still never descending into symlinked directories).
pub fn tree_with_trust(root: &Path, outdir: &str, trusted: bool) -> Vec<Entry> {
    cached_tree(
        (root.to_path_buf(), outdir.to_owned(), trusted, false),
        || utf8_tree(walk_all(root, outdir, trusted)),
    )
}

/// A walk cached per root while a watcher keeps it honest (`F6`).
#[derive(Default)]
struct TreeCache {
    /// Roots whose changes a watcher reports: only their walks may be cached.
    watched: std::collections::HashSet<PathBuf>,
    /// Bumped by every invalidation of a root. A walk that started under an older generation
    /// saw a tree that has changed since, so it must not be cached.
    generation: std::collections::HashMap<PathBuf, u64>,
    entries: std::collections::HashMap<TreeKey, std::sync::Arc<Vec<Entry>>>,
}

impl TreeCache {
    fn generation_of(&self, root: &Path) -> u64 {
        self.generation.get(root).copied().unwrap_or(0)
    }

    /// Drops `root`'s walks and makes every walk still running for it uncacheable.
    fn invalidate(&mut self, root: &Path) {
        *self.generation.entry(root.to_path_buf()).or_insert(0) += 1;
        self.entries.retain(|key, _| key.0 != root);
    }
}

/// Root, outdir, trusted, and whether the exact (non-UTF-8) tree was asked for.
type TreeKey = (PathBuf, String, bool, bool);

static TREE_CACHE: std::sync::LazyLock<std::sync::Mutex<TreeCache>> =
    std::sync::LazyLock::new(Default::default);

fn tree_cache() -> std::sync::MutexGuard<'static, TreeCache> {
    TREE_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Marks whether a watcher reports `root`'s changes. While one does, the tree walks of `root`
/// are cached until [`invalidate_tree`]; when none does (a watcher that could not start),
/// every call walks again rather than serve a stale tree.
pub fn set_tree_watched(root: &Path, watched: bool) {
    let mut cache = tree_cache();
    if watched {
        cache.watched.insert(root.to_path_buf());
    } else {
        cache.watched.remove(root);
        cache.invalidate(root);
    }
}

/// Drops the cached walks of `root`. Every change to its files calls this: watcher events and
/// the shell's own mutations (create, rename, move, trash, restore, write).
pub fn invalidate_tree(root: &Path) {
    tree_cache().invalidate(root);
}

/// `walk`'s result, cached while `root` is watched.
fn cached_tree(key: TreeKey, walk: impl FnOnce() -> Vec<Entry>) -> Vec<Entry> {
    // Never hold the cache lock while walking (a walk can be slow, and the lock is global).
    let (watched, generation, cached) = {
        let cache = tree_cache();
        (
            cache.watched.contains(&key.0),
            cache.generation_of(&key.0),
            cache.entries.get(&key).map(|e| e.as_ref().clone()),
        )
    };
    if !watched {
        return walk();
    }
    if let Some(entries) = cached {
        return entries;
    }
    let entries = std::sync::Arc::new(walk());
    let mut cache = tree_cache();
    // The tree changed while we walked (a trash, a rename, a watcher event): what we saw may
    // predate it, so answer with it but cache nothing, or every later call would read it.
    if cache.generation_of(&key.0) != generation {
        return cache
            .entries
            .get(&key)
            .map(|e| e.as_ref().clone())
            .unwrap_or_else(|| entries.as_ref().clone());
    }
    // Two workers may have walked the same tree at once: keep the first.
    cache.entries.entry(key).or_insert(entries).as_ref().clone()
}

/// Drops entries whose path has no exact UTF-8 form (and so their children, which
/// contain that name too).
fn utf8_tree(entries: Vec<Entry>) -> Vec<Entry> {
    entries
        .into_iter()
        .filter(|e| e.path_exact().is_some_and(|p| p.to_str().is_some()))
        .map(|mut e| {
            e.children = utf8_tree(e.children);
            e
        })
        .collect()
}

/// Every project file, including names that are not UTF-8: their `name`/`path`
/// are the lossy display forms, their `path_os`/`name_os` the exact ones.
/// Callers that address files must use [`Entry::path_exact`].
pub fn tree_all(root: &Path, outdir: &str) -> Vec<Entry> {
    tree_all_with_trust(root, outdir, false)
}

/// Like [`tree_all`], with the same `trusted` handling as [`tree_with_trust`].
pub fn tree_all_with_trust(root: &Path, outdir: &str, trusted: bool) -> Vec<Entry> {
    cached_tree(
        (root.to_path_buf(), outdir.to_owned(), trusted, true),
        || walk_all(root, outdir, trusted),
    )
}

fn walk_all(root: &Path, outdir: &str, trusted: bool) -> Vec<Entry> {
    let root_canon = canonical(root).ok();
    fn walk(
        dir: &Path,
        root: &Path,
        root_canon: Option<&Path>,
        outdir: &str,
        trusted: bool,
        depth: usize,
    ) -> Vec<Entry> {
        if depth >= MAX_TREE_DEPTH {
            return Vec::new();
        }
        let Ok(read) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut entries: Vec<Entry> = read
            .filter_map(|e| e.ok())
            .filter(|e| {
                let name = e.file_name();
                // Hidden folders and node_modules are skipped by exact name, so a name
                // that isn't UTF-8 is not mistaken for either. `tree` still drops it
                // (see `utf8_tree`); `tree_all` keeps it.
                let hidden_or_dep = name.as_encoded_bytes().first() == Some(&b'.')
                    || name == std::ffi::OsStr::new("node_modules");
                !hidden_or_dep && !is_outdir(root, &e.path(), outdir)
            })
            .filter_map(|e| {
                let path = e.path();
                // file_type() doesn't follow links. A linked folder is shown as
                // a folder but never entered: a link to "." or to ~ would loop
                // or walk the whole disk on every build.
                let ft = e.file_type().ok();
                let real_dir = ft.is_some_and(|t| t.is_dir());
                let is_symlink = ft.is_some_and(|t| t.is_symlink());
                // BUG-145: DirEntry::metadata() uses lstat on Unix, reporting the symlink path
                // string length instead of the target's size/mtime. Follow fs::metadata only when
                // trusted or when the canonical target stays inside `root`.
                let meta = if is_symlink {
                    let allowed = if trusted {
                        true
                    } else {
                        canonical(&path)
                            .ok()
                            .is_some_and(|t| root_canon.is_some_and(|r| t.starts_with(r)))
                    };
                    if allowed {
                        fs::metadata(&path).ok()
                    } else {
                        None
                    }
                } else {
                    e.metadata().ok()
                };
                let is_dir = real_dir || (is_symlink && meta.as_ref().is_some_and(|m| m.is_dir()));
                // The walk goes through the exact RelPath; the String fields are its
                // display projection (exact whenever the name is UTF-8).
                let path_exact = RelPath::parse(path.strip_prefix(root).unwrap_or(&path))?;
                let name = e.file_name();
                let rel = path_exact
                    .to_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| path_exact.display().into_owned());
                Some(Entry {
                    name: name.to_string_lossy().into_owned(),
                    path: rel,
                    is_dir,
                    size: meta
                        .as_ref()
                        .filter(|m| !is_dir && m.is_file())
                        .map_or(0, |m| m.len()),
                    modified: meta
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs()),
                    children: if real_dir {
                        walk(&path, root, root_canon, outdir, trusted, depth + 1)
                    } else {
                        Vec::new()
                    },
                    path_os: Some(path_exact),
                    name_os: Some(name),
                })
            })
            .collect();
        // Two names that differ only in invalid bytes share a display name: the byte
        // tiebreak keeps the order total and stable.
        entries.sort_by_cached_key(|e| {
            (
                !e.is_dir,
                e.name.to_lowercase(),
                e.path_os
                    .as_ref()
                    .map(|p| p.as_path().as_os_str().as_encoded_bytes().to_vec())
                    .unwrap_or_default(),
            )
        });
        entries
    }
    walk(root, root, root_canon.as_deref(), outdir, trusted, 0)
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

/// The text the maths previews read macros from: every file the main file's preamble `\input`s
/// (recursively) or `.sty`/`.cls` it loads, expanded in reading order, and then the preamble
/// itself. Included files come first so the main file's own definitions win, and the main
/// preamble stays the text's suffix (the app splits it off to swap in unsaved edits).
fn macro_text(project: &Project, sources: &Sources) -> String {
    let Some(main) = sources.get(&project.main) else {
        return String::new();
    };
    let preamble = preamble_slice(main);
    let mut out = String::new();
    walk_preamble(
        project,
        preamble,
        |rel| sources.get(rel).cloned(),
        |item, depth| {
            // The preamble is appended whole below: emit only what the includes expand to.
            if depth > 0 {
                match item {
                    PreambleItem::Text(text) | PreambleItem::Command { raw: text, .. } => {
                        out.push_str(text);
                    }
                }
            }
            Visit::Continue
        },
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
        // Ignore commented/verbatim `\begin{document}` and scan the tail after `\begin{document}`
        // on the same line (`BUG-061`).
        let has_begin_document = is_main && {
            let mut probe = CodeScanner::default();
            text.lines()
                .any(|raw| probe.mask_line(raw).as_ref().contains("\\begin{document}"))
        };
        let mut in_body = !has_begin_document;
        let mut scanner = CodeScanner::default();
        for (i, raw) in text.lines().enumerate() {
            let masked = scanner.mask_line(raw);
            let code = masked.as_ref();
            let (raw_body, code_body) = if !in_body {
                if let Some(pos) = code.find("\\begin{document}") {
                    in_body = true;
                    let after = pos + "\\begin{document}".len();
                    let raw_after = raw.get(after..).unwrap_or("");
                    (raw_after, &code[after..])
                } else {
                    continue;
                }
            } else {
                (raw, code)
            };
            self.line(root, &file, i, raw_body, code_body, depth);
        }
    }

    fn line(&mut self, root: &Path, file: &str, i: usize, raw: &str, code: &str, depth: usize) {
        let mut counted = false;
        let mut at = 0;
        while let Some(pos) = code[at..].find('\\') {
            let bs = at + pos;
            at = bs + 1;
            // `\\section{X}` after a line break is not a section (`BUG-143`).
            if !is_real_command(code, bs) {
                continue;
            }
            let rest = &code[bs + 1..];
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
        let line = masked.as_ref();
        let mut at = 0;
        while let Some(pos) = line[at..].find('\\') {
            let bs = at + pos;
            at = bs + 1;
            // `\\include{a}` after a line break is not an include (`BUG-143`).
            if !is_real_command(line, bs) {
                continue;
            }
            let rest = &line[bs + 1..];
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
pub const CODE_VERBATIM_ENVS: &[&str] = &[
    "verbatim",
    "verbatim*",
    "Verbatim",
    "Verbatim*",
    "lstlisting",
    "lstlisting*",
    "minted",
    "minted*",
    "alltt",
    "alltt*",
    "filecontents",
    "filecontents*",
    "comment",
    "comment*",
];

/// Inline commands whose argument is literal text, not LaTeX commands.
const CODE_VERBATIM_CMDS: &[&str] = &["verb", "Verb", "lstinline", "path", "mintinline"];

/// Zero-allocation search for `\end{<env>}` in `haystack`. Returns `(start, end)` byte offsets.
pub(crate) fn find_end_env(haystack: &str, env: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find("\\end{") {
        let start = offset + pos;
        let after = &haystack[start + 5..];
        if let Some(rest) = after.strip_prefix(env)
            && rest.starts_with('}')
        {
            return Some((start, start + 5 + env.len() + 1));
        }
        offset = start + 5;
    }
    None
}

/// Length of the braced argument starting right after `{` in `r`, including the closing `}` (or
/// `r.len()` if unclosed). Respects `\{`, `\}`, and `\\` escapes.
fn scanner_braced_len(r: &str) -> usize {
    let mut depth = 1usize;
    let mut chars = r.char_indices();
    while let Some((n, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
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

/// Length of the optional `[...]` argument starting right after `[` in `r`, including the closing
/// `]` (or `r.len()` if unclosed). Balances nested `[...]` and `{...}` and respects `\` escapes.
fn scanner_bracketed_len(r: &str) -> usize {
    let mut bracket_depth = 1usize;
    let mut brace_depth = 0usize;
    let mut chars = r.char_indices();
    while let Some((n, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '{' => brace_depth += 1,
            '}' => brace_depth = brace_depth.saturating_sub(1),
            '[' if brace_depth == 0 => bracket_depth += 1,
            ']' if brace_depth == 0 => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    return n + 1;
                }
            }
            _ => {}
        }
    }
    r.len()
}

/// Tracks multi-line verbatim environments across lines and masks inline verbatim spans,
/// `\url`/`\nolinkurl`/`\href` URL arguments, and `%` comments while preserving exact byte
/// offsets for live LaTeX code. Shared by outline, labels, symbols, `export`, and `prose`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CodeScanner {
    env: Option<&'static str>,
}

impl CodeScanner {
    /// Whether the scanner is currently inside an open multi-line verbatim environment.
    pub fn in_verbatim(&self) -> bool {
        self.env.is_some()
    }

    /// The name of the currently open multi-line verbatim environment, if any.
    pub fn verbatim_env(&self) -> Option<&'static str> {
        self.env
    }

    /// If inside a multi-line verbatim environment, scans `line` for its closing `\end{env}`.
    /// Returns `Some(next_byte_offset)` where live scanning should begin (0 when not in verbatim),
    /// or `None` if the entire line remains inside the verbatim environment.
    pub(crate) fn advance_open_verbatim(&mut self, line: &str) -> Option<usize> {
        let Some(env) = self.env else {
            return Some(0);
        };
        if let Some((_, next)) = find_end_env(line, env) {
            self.env = None;
            Some(next)
        } else {
            None
        }
    }

    /// If `line[i..]` (with `line.as_bytes()[i] == b'\\'`) begins a verbatim environment
    /// (`\begin{verbatim}`, `\begin{minted}`, ...), advances past it if closed on the same line
    /// or records `self.env` and returns `Some(line.len())` if it stays open past EOL.
    pub(crate) fn open_verbatim_env(&mut self, line: &str, i: usize) -> Option<usize> {
        let after = line.get(i + 1..)?;
        let r = after.strip_prefix("begin{")?;
        let n = r.find('}')?;
        let env_name = CODE_VERBATIM_ENVS.iter().copied().find(|&e| e == &r[..n])?;
        let body = &r[n + 1..];
        let body_start = line.len() - body.len();
        match find_end_env(body, env_name) {
            Some((_, end_rel)) => Some(body_start + end_rel),
            None => {
                self.env = Some(env_name);
                Some(line.len())
            }
        }
    }

    /// If `line[i..]` (with `line.as_bytes()[i] == b'\\'`) begins an inline verbatim command
    /// (`\verb`, `\Verb`, `\lstinline`, `\mintinline`, `\path`) or URL argument (`\url`,
    /// `\nolinkurl`, `\href[...]{url}`), returns the byte index immediately past the skipped span.
    pub(crate) fn skip_inline_verbatim_or_url(line: &str, i: usize) -> Option<usize> {
        let after = line.get(i + 1..)?;
        let rest_start = |rest: &str| line.len() - rest.len();

        if let Some((cmd, r)) = CODE_VERBATIM_CMDS
            .iter()
            .find_map(|c| Some((*c, after.strip_prefix(c)?)))
            && !r.starts_with(|ch: char| ch.is_ascii_alphabetic())
            // TikZ's `\path[draw] (0,0) …` is not url's `\path{…}` / `\path|…|`.
            && !(cmd == "path"
                && r.chars().next().is_none_or(|d| {
                    d == '[' || d == '(' || d.is_alphanumeric() || d.is_whitespace()
                }))
        {
            let mut r = r.strip_prefix('*').unwrap_or(r);
            if cmd != "verb" {
                if cmd != "path" {
                    let r_opt = if cmd == "Verb" { r } else { r.trim_start() };
                    if let Some(o) = r_opt.strip_prefix('[') {
                        r = &o[scanner_bracketed_len(o)..];
                    }
                }
                if cmd == "mintinline" {
                    let r_lang = r.trim_start();
                    if let Some(o) = r_lang.strip_prefix('{') {
                        r = &o[scanner_braced_len(o)..];
                    }
                }
                if cmd != "Verb" {
                    r = r.trim_start();
                }
            }
            if let Some(d) = r.chars().next() {
                let body = &r[d.len_utf8()..];
                let end = if d == '{' && cmd != "verb" {
                    scanner_braced_len(body)
                } else {
                    body.find(d).map_or(body.len(), |k| k + d.len_utf8())
                };
                return Some(rest_start(body) + end);
            }
        }

        // Skip `\url{...}` / `\url|...|` / `\nolinkurl{...}` so percent-encoded URLs never
        // truncate the rest of the line as a comment (`BUG-062`).
        if let Some(r) = ["url", "nolinkurl"]
            .iter()
            .find_map(|c| after.strip_prefix(c))
            && !r.starts_with(|ch: char| ch.is_ascii_alphabetic())
        {
            let r_trim = r.trim_start();
            if let Some(body) = r_trim.strip_prefix('{') {
                return Some(rest_start(body) + scanner_braced_len(body));
            }
            if let Some(d) = r.chars().next()
                && !d.is_whitespace()
                && !d.is_ascii_alphabetic()
            {
                let body = &r[d.len_utf8()..];
                let end = body.find(d).map_or(body.len(), |k| k + d.len_utf8());
                return Some(rest_start(body) + end);
            }
        }

        // Skip `\href[...]{url}` (first braced argument only), leaving `{link text}` live.
        if let Some(r) = after.strip_prefix("href")
            && !r.starts_with(|ch: char| ch.is_ascii_alphabetic())
        {
            let mut r = r.trim_start();
            if let Some(o) = r.strip_prefix('[') {
                r = o[scanner_bracketed_len(o)..].trim_start();
            }
            if let Some(body) = r.strip_prefix('{') {
                return Some(rest_start(body) + scanner_braced_len(body));
            }
        }

        None
    }

    /// Zero-allocation scan of `line` updating verbatim state and returning the byte index of the
    /// first real `%` comment outside verbatim environments, inline verbatim, and URLs.
    pub fn comment_start(&mut self, line: &str) -> Option<usize> {
        let mut i = self.advance_open_verbatim(line)?;
        while let Some(c) = line[i..].chars().next() {
            if c == '%' {
                return Some(i);
            }
            if c != '\\' {
                i += c.len_utf8();
                continue;
            }
            if let Some(next) = Self::skip_inline_verbatim_or_url(line, i) {
                i = next;
                continue;
            }
            if let Some(next) = self.open_verbatim_env(line, i) {
                i = next;
                continue;
            }
            let after = &line[i + 1..];
            i += 1 + after.chars().next().map_or(0, char::len_utf8);
        }
        None
    }

    /// Scans `line`, returning `(masked_code, comment_start)` where `masked_code` has the exact
    /// byte offsets of live code up to any real `%` comment (verbatim/URL spans replaced with
    /// ASCII spaces so byte offsets remain valid) and `comment_start` is the byte index of the
    /// real `%` comment outside verbatim, if any.
    pub fn scan_line<'a>(&mut self, line: &'a str) -> (std::borrow::Cow<'a, str>, Option<usize>) {
        let mut masked_ranges: Vec<std::ops::Range<usize>> = Vec::new();
        let Some(mut i) = self.advance_open_verbatim(line) else {
            return (std::borrow::Cow::Borrowed(""), None);
        };
        if i > 0 {
            masked_ranges.push(0..i);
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
            if let Some(next) = Self::skip_inline_verbatim_or_url(line, i) {
                masked_ranges.push(i..next);
                i = next;
                continue;
            }
            if let Some(next) = self.open_verbatim_env(line, i) {
                masked_ranges.push(i..next);
                i = next;
                if self.in_verbatim() {
                    break;
                }
                continue;
            }
            // Any other escape (`\%`, `\\`): step over the escaped char so `\\%` sees `%` next.
            let after = &line[i + 1..];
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

    /// Expanded in reading order, not deepest-first: a definition after an `\input` wins over the
    /// included file's, and an included file's text comes before what it includes (`F11`).
    #[test]
    fn macro_text_expands_includes_in_source_order() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\def\\X{one}\n\\input{b}\n\\def\\X{three}\n\\begin{document}\n\\end{document}\n",
        );
        write(d.path(), "b.tex", "\\def\\X{two}\n\\input{c}\n");
        write(d.path(), "c.tex", "\\def\\X{two-and-a-half}\n");
        let p = Project::open(d.path()).unwrap();
        let a = analyze(&p, &tree(&p.root, &p.config.outdir));
        let two = a.macro_text.find("\\def\\X{two}").unwrap();
        let half = a.macro_text.find("\\def\\X{two-and-a-half}").unwrap();
        assert!(two < half, "{}", a.macro_text);
        let last = a.macro_text.rfind("\\def\\X").unwrap();
        assert!(
            a.macro_text[last..].starts_with("\\def\\X{three}"),
            "{}",
            a.macro_text
        );
    }

    /// The app swaps unsaved edits into the main preamble by splitting `macro_text` at the
    /// preamble's text (a suffix), so `\input`ed files must expand before it, never inside it.
    #[test]
    fn macro_text_keeps_the_main_preamble_as_its_suffix() {
        let d = tempfile::tempdir().unwrap();
        let preamble = "\\documentclass{article}\n\\input{b}\n\\newcommand{\\mine}{m}\n";
        write(
            d.path(),
            "main.tex",
            &format!("{preamble}\\begin{{document}}\n\\end{{document}}\n"),
        );
        write(
            d.path(),
            "b.tex",
            "\\newcommand{\\R}{\\mathbb{R}}\n\\input{c}\n",
        );
        write(d.path(), "c.tex", "\\newcommand{\\S}{S}\n");
        let p = Project::open(d.path()).unwrap();
        let a = analyze(&p, &tree(&p.root, &p.config.outdir));
        assert!(
            a.macro_text.ends_with(preamble),
            "the main preamble is not the suffix: {}",
            a.macro_text
        );
        assert!(a.macro_text.contains("\\R") && a.macro_text.contains("\\S"));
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
    fn a_watched_tree_is_cached_until_invalidated() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::write(root.join("a.tex"), "a").unwrap();
        let names = |t: &[Entry]| t.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        set_tree_watched(root, true);
        assert_eq!(names(&tree(root, "build")), ["a.tex"]);
        // What a watcher would report is not seen until it invalidates.
        std::fs::write(root.join("b.tex"), "b").unwrap();
        assert_eq!(names(&tree(root, "build")), ["a.tex"], "cached");
        invalidate_tree(root);
        assert_eq!(names(&tree(root, "build")), ["a.tex", "b.tex"]);
        // Without a watcher every call walks again.
        set_tree_watched(root, false);
        std::fs::write(root.join("c.tex"), "c").unwrap();
        assert_eq!(names(&tree(root, "build")), ["a.tex", "b.tex", "c.tex"]);
        // The exact and the UTF-8 tree do not share an entry.
        set_tree_watched(root, true);
        assert_eq!(names(&tree_all(root, "build")), ["a.tex", "b.tex", "c.tex"]);
        invalidate_tree(root);
        assert_eq!(names(&tree(root, "build")), ["a.tex", "b.tex", "c.tex"]);
        set_tree_watched(root, false);
    }

    #[test]
    fn a_walk_that_started_before_an_invalidation_is_not_cached() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::write(root.join("a.tex"), "a").unwrap();
        let names = |t: &[Entry]| t.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        let key = (root.to_path_buf(), "build".to_owned(), false, false);
        set_tree_watched(root, true);
        let stale = walk_all(root, "build", false);
        assert_eq!(names(&stale), ["a.tex"]);
        // A walk starts, and while it runs the file goes away and the tree is invalidated
        // (what the shell does after a trash). It still holds the old listing when it ends.
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let slow = std::thread::spawn(move || {
            cached_tree(key, || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                stale
            })
        });
        started_rx.recv().unwrap();
        std::fs::remove_file(root.join("a.tex")).unwrap();
        invalidate_tree(root);
        release_tx.send(()).unwrap();
        slow.join().unwrap();
        // Its result must not be cached: the next call walks and sees the deletion.
        assert!(names(&tree(root, "build")).is_empty());
        set_tree_watched(root, false);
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

    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn tree_skips_names_that_are_not_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        fs::write(d.path().join(OsStr::from_bytes(b"bad\xff.tex")), "x").unwrap();
        let dir = d.path().join(OsStr::from_bytes(b"ch\xff"));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("inside.tex"), "x").unwrap();
        let t = tree(d.path(), ".lemmata/build");
        let names: Vec<_> = t.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["main.tex"],
            "a lossy name could address another file"
        );
    }

    #[cfg(unix)]
    #[test]
    fn config_path_setters_refuse_names_toml_cannot_store() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let mut c = Config::default();
        c.set_main(Some(Path::new("ch/ok.tex"))).unwrap();
        assert_eq!(c.main_path(), Some(PathBuf::from("ch/ok.tex")));
        c.set_outdir(Path::new("build")).unwrap();
        assert_eq!(c.outdir_path(), PathBuf::from("build"));
        c.set_figures_dir(Path::new("fig")).unwrap();
        assert_eq!(c.figures_dir_path(), PathBuf::from("fig"));
        let bad = Path::new(OsStr::from_bytes(b"ch/bad\xff.tex"));
        assert!(matches!(c.set_main(Some(bad)), Err(Error::NonUtf8Path(_))));
        assert_eq!(
            c.main,
            Some("ch/ok.tex".to_string()),
            "a refused value must not be written lossily"
        );
    }

    #[test]
    fn tree_entries_keep_their_exact_path() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\\\documentclass{article}");
        write(d.path(), "figures/a.png", "");
        let t = tree(d.path(), ".lemmata/build");
        let fig = t.iter().find(|e| e.name == "figures").unwrap();
        assert_eq!(fig.name_exact(), std::ffi::OsStr::new("figures"));
        assert_eq!(fig.path_exact().unwrap().as_path(), Path::new("figures"));
        assert_eq!(
            fig.children[0].path_exact().unwrap().as_path(),
            Path::new("figures/a.png")
        );
        assert_eq!(fig.children[0].path, "figures/a.png");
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

    /// `main = "./main.tex"` (or `.\main.tex` from a Windows editor) names the same file as
    /// `main.tex`. The open project's main file is a project-relative path the interface turns
    /// into a tab key, which refuses a `.` component: it must be gone by then, not panic the
    /// window when the project opens.
    #[test]
    fn a_main_file_written_with_a_dot_component_is_normalized() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "main.tex", "\\documentclass{article}");
        write(d.path(), "sub/ok.tex", "x");
        for (written, expected) in [
            ("./main.tex", "main.tex"),
            ("./sub/./ok.tex", "sub/ok.tex"),
            ("sub//ok.tex", "sub/ok.tex"),
        ] {
            write(d.path(), CONFIG_FILE, &format!("main = \"{written}\"\n"));
            let project = Project::open(d.path()).unwrap();
            assert_eq!(project.main, PathBuf::from(expected), "{written}");
            assert!(RelPath::parse(&project.main).is_some(), "{written}");
        }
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

    /// `\\include{a}` is a line break followed by the word "include", not a chapter (`BUG-143`).
    #[test]
    fn escaped_line_breaks_are_not_includes() {
        let main = "\\\\include{a}\n\\\\\\include{b}\n\\include{c}\n";
        assert_eq!(included_chapters(main), ["b", "c"]);
    }

    /// The same rule in the outline: `\\section{X}` after a line break is not a heading.
    #[test]
    fn escaped_section_is_not_a_heading() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\n\\\\section{Not}\n\\section{Yes}\n\\end{document}\n",
        );
        let p = Project::open(d.path()).unwrap();
        let titles: Vec<_> = outline(&p)
            .headings
            .iter()
            .map(|h| h.title.clone())
            .collect();
        assert_eq!(titles, ["Yes"]);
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

    #[test]
    fn bib_auto_default_skips_serialization_and_detects_style() {
        // BD-1: `Bib::Auto` is the default and omitted from `lemmata.toml` for v4.2.x safety.
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        );
        let mut p = Project::open(d.path()).unwrap();
        assert_eq!(p.config.bib, Bib::Auto);
        assert!(p.config.bib.is_auto());
        p.save_config().unwrap();
        let toml = fs::read_to_string(d.path().join(CONFIG_FILE)).unwrap();
        assert!(!toml.contains("bib"), "Auto must not serialize: {toml}");

        // Explicit `bib = "bibtex"` serializes; resetting to `Auto` removes the key.
        p.config.bib = Bib::Bibtex;
        p.save_config().unwrap();
        assert!(
            fs::read_to_string(d.path().join(CONFIG_FILE))
                .unwrap()
                .contains("bib = \"bibtex\"")
        );
        p.config.bib = Bib::Auto;
        p.save_config().unwrap();
        assert!(
            !fs::read_to_string(d.path().join(CONFIG_FILE))
                .unwrap()
                .contains("bib")
        );

        // Plain article without biblatex or `.bcf` -> Bibtex.
        assert_eq!(detect_bib_style(&p), BibStyle::Bibtex);

        // Commented `% \usepackage{biblatex}` stays Bibtex.
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n% \\usepackage{biblatex}\n\\begin{document}\nHi\n\\end{document}\n",
        );
        assert_eq!(detect_bib_style(&p), BibStyle::Bibtex);

        // `\usepackage[backend=biber]{biblatex}` -> Biblatex.
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\begin{document}\nHi\n\\end{document}\n",
        );
        assert_eq!(detect_bib_style(&p), BibStyle::Biblatex);

        // Explicit `Bib::Bibtex` overrides preamble `biblatex`.
        p.config.bib = Bib::Bibtex;
        assert_eq!(detect_bib_style(&p), BibStyle::Bibtex);
        p.config.bib = Bib::Auto;

        // `\addbibresource` in an `\input`-ted preamble file -> Biblatex.
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\input{preamble.v1}\n\\begin{document}\nHi\n\\end{document}\n",
        );
        write(d.path(), "preamble.v1.tex", "\\addbibresource{refs.bib}\n");
        assert_eq!(detect_bib_style(&p), BibStyle::Biblatex);

        // Custom class without biblatex in preamble, but `<stem>.bcf` present -> Biblatex.
        write(
            d.path(),
            "main.tex",
            "\\documentclass{customclass}\n\\begin{document}\nHi\n\\end{document}\n",
        );
        assert_eq!(detect_bib_style(&p), BibStyle::Bibtex);
        fs::create_dir_all(p.outdir_abs()).unwrap();
        fs::write(p.outdir_abs().join("main.bcf"), "<bcf/>").unwrap();
        assert_eq!(detect_bib_style(&p), BibStyle::Biblatex);
        fs::remove_file(p.outdir_abs().join("main.bcf")).unwrap();

        // `% !BIB TS-program` / `% !BIB program` directives.
        write(
            d.path(),
            "main.tex",
            "% !BIB TS-program = biber\n\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        );
        assert_eq!(magic_bib(&p.main_abs()), Some(Bib::Biber));
        assert_eq!(detect_bib_style(&p), BibStyle::Biblatex);

        write(
            d.path(),
            "main.tex",
            "% !BIB program = bibtex8\n\\documentclass{article}\n\\usepackage{biblatex}\n\\begin{document}\nHi\n\\end{document}\n",
        );
        assert_eq!(magic_bib(&p.main_abs()), Some(Bib::Bibtex));
        assert_eq!(detect_bib_style(&p), BibStyle::Bibtex);
    }

    #[test]
    fn pick_main_deprioritizes_subfiles_and_standalone_and_resolve_root_for_handles_chains() {
        // BD-5: `subfiles` and `standalone` candidates rank below regular roots even if named
        // earlier alphabetically or named `main.tex`.
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "a_sub.tex",
            "\\documentclass[thesis.tex]{subfiles}\n\\begin{document}\nSub\n\\end{document}\n",
        );
        write(
            d.path(),
            "main.tex",
            "\\documentclass[tikz]{standalone}\n\\begin{document}\nFig\n\\end{document}\n",
        );
        write(
            d.path(),
            "thesis.tex",
            "\\documentclass{book}\n\\begin{document}\nBook\n\\end{document}\n",
        );
        let p = Project::open(d.path()).unwrap();
        assert_eq!(p.main, PathBuf::from("thesis.tex"));

        // A project containing ONLY a `standalone` file still opens cleanly.
        let solo = tempfile::tempdir().unwrap();
        write(
            solo.path(),
            "fig.tex",
            "\\documentclass{standalone}\n\\begin{document}\nTikZ\n\\end{document}\n",
        );
        assert_eq!(
            Project::open(solo.path()).unwrap().main,
            PathBuf::from("fig.tex")
        );

        // `resolve_root_for`: multi-hop chain, self-root, no-directive, cycle, outside escape,
        // and depth cap 8.
        let r = tempfile::tempdir().unwrap();
        write(r.path(), "root.tex", "\\documentclass{book}\n");
        write(r.path(), "mid.tex", "% !TeX root = root.tex\n");
        write(r.path(), "chapters/ch1.tex", "% !TeX root = ../mid.tex\n");
        write(r.path(), "self.tex", "% !TeX root = self.tex\n");
        write(r.path(), "cyc_a.tex", "% !TeX root = cyc_b.tex\n");
        write(r.path(), "cyc_b.tex", "% !TeX root = cyc_a.tex\n");
        write(r.path(), "escape.tex", "% !TeX root = ../outside.tex\n");

        assert_eq!(
            resolve_root_for(r.path(), Path::new("chapters/ch1.tex")),
            Some(PathBuf::from("root.tex"))
        );
        assert_eq!(
            resolve_root_for(r.path(), &r.path().join("chapters/ch1.tex")),
            Some(PathBuf::from("root.tex"))
        );
        assert_eq!(resolve_root_for(r.path(), Path::new("root.tex")), None);
        assert_eq!(
            resolve_root_for(r.path(), Path::new("self.tex")),
            Some(PathBuf::from("self.tex"))
        );
        assert_eq!(resolve_root_for(r.path(), Path::new("cyc_a.tex")), None);
        assert_eq!(resolve_root_for(r.path(), Path::new("escape.tex")), None);
        assert_eq!(
            resolve_root_for(r.path(), Path::new("../outside.tex")),
            None
        );

        // Exact depth 8 succeeds; depth 9 is rejected.
        write(r.path(), "d8.tex", "\\documentclass{article}\n");
        for i in (0..8).rev() {
            write(
                r.path(),
                &format!("d{i}.tex"),
                &format!("% !TeX root = d{}.tex\n", i + 1),
            );
        }
        assert_eq!(
            resolve_root_for(r.path(), Path::new("d0.tex")),
            Some(PathBuf::from("d8.tex"))
        );
        write(r.path(), "d9.tex", "\\documentclass{article}\n");
        write(r.path(), "d8.tex", "% !TeX root = d9.tex\n");
        assert_eq!(resolve_root_for(r.path(), Path::new("d0.tex")), None);
    }

    #[test]
    fn find_main_candidates_opens_windows_1252_tex_projects() {
        // BUG-060: Latin-1 / Windows-1252 bytes before `\documentclass` must not cause
        // `find_main_candidates` to abort reading the file.
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join("main.tex"),
            b"% Autor: M\xfcller (\x80)\n\\documentclass{article}\n\\begin{document}\nHallo\n\\end{document}\n",
        )
        .unwrap();
        let p = Project::open(d.path()).unwrap();
        assert_eq!(p.main, PathBuf::from("main.tex"));
    }

    #[test]
    fn outline_ignores_commented_begin_document_and_scans_begin_document_tail() {
        // BUG-061: commented/verbatim `\begin{document}` must not blank out a body-less document,
        // and headings/words on the `\begin{document}` line itself must not be dropped.
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n% \\begin{document}\n\\begin{verbatim}\n\\begin{document}\n\\end{verbatim}\n\\section{Still Found}\nTwo words.\n",
        );
        let o1 = outline(&Project::open(d.path()).unwrap());
        let titles1: Vec<&str> = o1.headings.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(titles1, ["Still Found"]);
        assert!(o1.total_words >= 4, "got {}", o1.total_words);

        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\\section{Inline Intro} Hello world.\n\\end{document}\n",
        );
        let o2 = outline(&Project::open(d.path()).unwrap());
        let titles2: Vec<&str> = o2.headings.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(titles2, ["Inline Intro"]);
        assert_eq!(o2.total_words, 4);
    }

    #[test]
    fn code_scanner_skips_url_and_href_percent_encoding() {
        // BUG-062: `%` inside `\url{...}` or `\href{...}{...}` must not start a comment.
        let mut sc = CodeScanner::default();
        let line = "\\href{https://example.com/a%20b}{click}\\label{sec:link} % real comment";
        let (masked, comment_at) = sc.scan_line(line);
        assert_eq!(comment_at, line.rfind('%'));
        assert!(masked.contains("\\label{sec:link}"), "masked={masked:?}");
        assert!(masked.contains("{click}"), "masked={masked:?}");
        assert!(!masked.contains("real comment"));
        // Byte offsets of `\label{sec:link}` match the original line verbatim.
        assert_eq!(
            masked.find("\\label{sec:link}"),
            line.find("\\label{sec:link}")
        );

        let url_line = "See \\url{https://example.com/x%20y} and \\cite{knuth84} % trailing";
        let (masked_url, url_comment) = sc.scan_line(url_line);
        assert_eq!(url_comment, url_line.rfind('%'));
        assert!(
            masked_url.contains("\\cite{knuth84}"),
            "masked={masked_url:?}"
        );
        assert_eq!(
            masked_url.find("\\cite{knuth84}"),
            url_line.find("\\cite{knuth84}")
        );

        let delim_url = "See \\url|https://example.com/x%20y| \\label{sec:delim}";
        let (masked_delim, delim_comment) = sc.scan_line(delim_url);
        assert_eq!(delim_comment, None);
        assert!(masked_delim.contains("\\label{sec:delim}"));

        // BUG-146: `\verb[...[` uses `[` as delimiter (not optional arg), and `comment_start`
        // agrees with `scan_line` across multi-line verbatim environments.
        let mut sc2 = CodeScanner::default();
        let verb_bracket = r"\verb[50%[ \label{sec:vb} % tail";
        let (masked_vb, vb_comment) = sc2.scan_line(verb_bracket);
        assert_eq!(vb_comment, verb_bracket.rfind('%'));
        assert!(masked_vb.contains("\\label{sec:vb}"));
        let mut sc3 = CodeScanner::default();
        assert_eq!(sc3.comment_start(verb_bracket), vb_comment);

        // TikZ's `\path[draw] (0,0) -- (1,1);` is a drawing command, not url's `\path{...}`.
        let tikz = r"\path[draw] (0,0) -- (1,1); \label{fig:p} % tail";
        let (masked_tikz, tikz_comment) = CodeScanner::default().scan_line(tikz);
        assert_eq!(tikz_comment, tikz.rfind('%'));
        assert!(masked_tikz.contains("\\label{fig:p}"));
    }

    #[test]
    fn macro_text_follows_dotted_tex_and_sty_filenames() {
        // BUG-142: `\input{macros.v2}` and `\usepackage{my.macros}` must resolve dotted filenames.
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            "\\documentclass{article}\n\\usepackage{my.macros}\n\\input{defs.v2}\n\\begin{document}\nHi\n\\end{document}\n",
        );
        write(d.path(), "my.macros.sty", "\\newcommand{\\StyCmd}{S}\n");
        write(d.path(), "defs.v2.tex", "\\newcommand{\\TexCmd}{T}\n");
        let p = Project::open(d.path()).unwrap();
        let a = analyze(&p, &tree(&p.root, &p.config.outdir));
        assert!(
            a.macro_text.contains("\\StyCmd"),
            "missing dotted .sty macro: {}",
            a.macro_text
        );
        assert!(
            a.macro_text.contains("\\TexCmd"),
            "missing dotted .tex macro: {}",
            a.macro_text
        );
    }

    #[test]
    fn loaded_packages_walks_preamble_inputs_sty_and_cls_safely() {
        // ED-3: project-wide recursive preamble package walker covering `\input`, local `.sty`,
        // and local `.cls` `\RequirePackage`, while skipping comments, escaped `\\`, body text,
        // and cycles.
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            concat!(
                "\\documentclass[11pt]{myclass}\n",
                "\\usepackage[utf8]{amsmath, graphicx}\n",
                "\\usepackage{mystyle}\n",
                "\\input{preamble}\n",
                "% \\usepackage{commentedpkg}\n",
                "\\\\usepackage{escapedpkg}\n",
                "\\begin{document}\n",
                "\\usepackage{bodypkg}\n",
                "\\end{document}\n",
            ),
        );
        write(
            d.path(),
            "myclass.cls",
            "\\LoadClass{article}\n\\RequirePackage{booktabs}\n",
        );
        write(
            d.path(),
            "mystyle.sty",
            "\\RequirePackage[dvipsnames]{xcolor, cleveref}\n\\RequirePackage{mystyle}\n",
        );
        write(
            d.path(),
            "preamble.tex",
            "\\usepackage{siunitx}\n\\input{preamble}\n",
        );
        let p = Project::open(d.path()).unwrap();
        let pkgs = loaded_packages(&p);
        for want in [
            "myclass", "article", "amsmath", "graphicx", "mystyle", "booktabs", "xcolor",
            "cleveref", "siunitx",
        ] {
            assert!(
                pkgs.iter().any(|x| x == want),
                "expected {want} in {pkgs:?}"
            );
        }
        for bad in ["commentedpkg", "escapedpkg", "bodypkg"] {
            assert!(
                !pkgs.iter().any(|x| x == bad),
                "unexpected {bad} in {pkgs:?}"
            );
        }
    }

    #[test]
    fn loaded_packages_resolves_subimport_and_blocks_untrusted_symlinks() {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "leak.sty", "\\RequirePackage{secretpkg}\n");
        write(
            d.path(),
            "main.tex",
            concat!(
                "\\documentclass{article}\n",
                "\\subimport{pre/}{init}\n",
                "\\usepackage{evil}\n",
                "\\begin{document}\n\\end{document}\n",
            ),
        );
        write(d.path(), "pre/init.tex", "\\subimport{nested/}{defs}\n");
        write(d.path(), "pre/nested/defs.tex", "\\usepackage{mathtools}\n");
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path().join("leak.sty"), d.path().join("evil.sty"))
            .unwrap();

        let mut p = Project::open(d.path()).unwrap();
        p.trusted = false;
        let pkgs = loaded_packages(&p);
        assert!(pkgs.iter().any(|x| x == "mathtools"), "{pkgs:?}");
        assert!(
            !pkgs.iter().any(|x| x == "secretpkg"),
            "untrusted symlink must not be followed: {pkgs:?}"
        );
    }

    /// A multi-byte comment must not shift the offsets the preamble walk slices `text` at:
    /// `mask_lines` used to shorten commented lines, so later slices landed mid-char and
    /// panicked (`panic = "abort"` in release). Covers every public entry point that walks.
    #[test]
    fn multibyte_comments_keep_preamble_walk_offsets() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            concat!(
                "% é\n",
                "\\documentclass{article}\n",
                "% Ünïcödé 中文 comment\n",
                "\\usepackage{amsmath}\n",
                "%\u{a0}\n",
                "\\addbibresource{refs.bib}\n",
                "\\input{macros}\n",
                "\\begin{document}\n",
                "\\end{document}\n",
            ),
        );
        write(
            d.path(),
            "macros.tex",
            "% é comment\n\\newcommand{\\R}{\\mathbb{R}}\n",
        );
        let p = Project::open(d.path()).unwrap();

        let pkgs = loaded_packages(&p);
        assert!(pkgs.iter().any(|x| x == "amsmath"), "{pkgs:?}");

        assert_eq!(detect_bib_style(&p), BibStyle::Biblatex);

        let a = analyze(&p, &tree(&p.root, &p.config.outdir));
        assert!(a.macro_text.contains("\\R"), "{}", a.macro_text);
    }

    /// R-3: the padding loop has two more branches than a `%` comment at the start of a line:
    /// a line inside an open verbatim environment (masked to nothing at all) and a comment
    /// after multibyte code. Both must still pad one space per UTF-8 byte, or the walk slices
    /// `text` mid-char.
    #[test]
    fn mask_lines_pads_open_verbatim_and_inline_multibyte_comments() {
        let text = concat!(
            "% é\n",
            "é % 中\n",
            "\\begin{verbatim}\n",
            "éé 中文\n",
            "\\end{verbatim}\n",
            "\\input{macros}\n",
        );
        let masked = mask_lines(text);
        assert_eq!(masked.len(), text.len());
        for (raw, m) in text.split_inclusive('\n').zip(masked.split_inclusive('\n')) {
            assert_eq!(raw.len(), m.len(), "masked {raw:?} as {m:?}");
        }

        // The same lines in a real project: the walk finds the file after them.
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "main.tex",
            &format!(
                "{text}\\documentclass{{article}}\n\\usepackage{{amsmath}}\n\\begin{{document}}\n\\end{{document}}\n"
            ),
        );
        write(d.path(), "macros.tex", "\\newcommand{\\R}{\\mathbb{R}}\n");
        let p = Project::open(d.path()).unwrap();
        let pkgs = loaded_packages(&p);
        assert!(pkgs.iter().any(|x| x == "amsmath"), "{pkgs:?}");
        let a = analyze(&p, &tree(&p.root, &p.config.outdir));
        assert!(a.macro_text.contains("\\R"), "{}", a.macro_text);
    }

    #[test]
    fn tree_enforces_depth_cap_of_32() {
        // BUG-145: deeply nested directories stop at MAX_TREE_DEPTH (32) rather than overflowing.
        let d = tempfile::tempdir().unwrap();
        let mut cur = d.path().to_path_buf();
        for i in 0..40 {
            cur = cur.join(format!("d{i:02}"));
        }
        fs::create_dir_all(&cur).unwrap();
        fs::write(cur.join("leaf.tex"), "deep\n").unwrap();

        fn max_depth(entries: &[Entry]) -> usize {
            entries
                .iter()
                .map(|e| 1 + max_depth(&e.children))
                .max()
                .unwrap_or(0)
        }

        let entries = tree(d.path(), ".lemmata/build");
        assert_eq!(max_depth(&entries), MAX_TREE_DEPTH);
        assert_eq!(MAX_TREE_DEPTH, 32);
    }

    #[cfg(unix)]
    #[test]
    fn tree_reports_symlink_target_size_safely() {
        // BUG-145: in-project file symlinks report their target's size/mtime (not lstat string len),
        // while external symlinks never leak external metadata when untrusted.
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let payload = "x".repeat(250);
        write(d.path(), "shared/local.bib", &payload);
        write(outside.path(), "external.bib", &payload);
        std::os::unix::fs::symlink(
            d.path().join("shared/local.bib"),
            d.path().join("local_link.bib"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("external.bib"),
            d.path().join("ext_link.bib"),
        )
        .unwrap();
        std::os::unix::fs::symlink("missing.tex", d.path().join("broken.tex")).unwrap();

        fn find<'a>(list: &'a [Entry], name: &str) -> &'a Entry {
            list.iter().find(|e| e.name == name).unwrap()
        }
        let untrusted = tree(d.path(), ".lemmata/build");
        assert_eq!(find(&untrusted, "local_link.bib").size, 250);
        assert!(find(&untrusted, "local_link.bib").modified > 1_600_000_000);
        assert_eq!(find(&untrusted, "ext_link.bib").size, 0);
        assert_eq!(find(&untrusted, "broken.tex").size, 0);

        let trusted = tree_with_trust(d.path(), ".lemmata/build", true);
        assert_eq!(find(&trusted, "ext_link.bib").size, 250);
        assert_eq!(find(&trusted, "broken.tex").size, 0);
    }

    /// `tree` keeps the app's UTF-8-only contract; `tree_all` lists a non-UTF-8 name exactly.
    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn tree_all_lists_a_non_utf8_name_that_tree_leaves_out() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let name = OsStr::from_bytes(b"bad\xff.tex");
        std::fs::write(d.path().join(name), "x").unwrap();
        std::fs::write(d.path().join("good.tex"), "y").unwrap();

        let plain = tree(d.path(), ".lemmata/build");
        assert!(plain.iter().any(|e| e.path == "good.tex"));
        assert_eq!(plain.len(), 1, "{plain:?}");

        let all = tree_all(d.path(), ".lemmata/build");
        let bad = all.iter().find(|e| e.name_exact() == name).unwrap();
        assert_eq!(
            bad.path_exact().unwrap().as_path().as_os_str().as_bytes(),
            b"bad\xff.tex"
        );
        assert_eq!(
            bad.path, "bad\u{fffd}.tex",
            "the String field is display-only"
        );
        // JSON can't carry the exact path: the boundary refuses instead of writing U+FFFD.
        assert!(serde_json::to_string(&bad.path_exact().unwrap()).is_err());
    }
}
