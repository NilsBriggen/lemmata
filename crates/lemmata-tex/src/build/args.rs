use super::*;

pub struct BuildOptions<'a> {
    pub latexmk: &'a Path,
    /// TeX bin folder, put first on PATH so latexmk finds the matching engine.
    pub bin_dir: Option<&'a Path>,
    /// Used to suggest install commands for missing packages.
    pub installer: Option<lemmata_pkgmap::Installer<'a>>,
    /// True when the detected TeX distribution is MiKTeX (which ignores Kpathsea env vars and
    /// needs explicit CLI flags for installer mode, line length, and output directory).
    pub miktex: bool,
    /// Folder holding `perl`, when it isn't on the PATH Lemmata started with.
    pub perl_dir: Option<&'a Path>,
}

/// Applies TeX Live environment variables for wrap-free logs (`BD-7`) and output-directory
/// discovery by helper packages like `minted` v3 (`BD-6`).
pub fn set_tex_env(cmd: &mut Command, project: &Project) {
    cmd.env("TEXMF_OUTPUT_DIRECTORY", &project.config.outdir)
        .env("max_print_line", "10000")
        .env("error_line", "254")
        .env("half_error_line", "230");
}

/// The latexmk arguments for a project.
pub fn latexmk_args(project: &Project, miktex: bool) -> Vec<OsString> {
    let c = &project.config;
    let mut args: Vec<OsString> = vec![
        c.engine.latexmk_flag().into(),
        "-synctex=1".into(),
        "-interaction=nonstopmode".into(),
        "-file-line-error".into(),
        if c.stop_on_error {
            "-halt-on-error"
        } else {
            // Keep going past errors (run biber, rerun for references) so the
            // user still gets the most complete PDF possible, like Overleaf.
            "-f"
        }
        .into(),
        if c.shell_escape {
            "-shell-escape"
        } else {
            "-no-shell-escape"
        }
        .into(),
        format!("-outdir={}", c.outdir).into(),
    ];
    if matches!(
        c.bib,
        lemmata_project::Bib::Auto | lemmata_project::Bib::Bibtex
    ) {
        args.push("-bibtex".into());
    }
    if miktex {
        let (flag, bin) = match c.engine {
            lemmata_project::Engine::Pdflatex => ("-pdflatex", "pdflatex"),
            lemmata_project::Engine::Xelatex => ("-xelatex", "xelatex"),
            lemmata_project::Engine::Lualatex => ("-lualatex", "lualatex"),
            // Tectonic builds never come here (see tectonic::build).
            lemmata_project::Engine::Tectonic => ("-xelatex", "xelatex"),
        };
        // MiKTeX ignores `max_print_line` env var (`EGM-B2`) and can hang on interactive package
        // prompts without an explicit installer mode: disable auto-install on untrusted projects,
        // allow unattended auto-install on trusted projects.
        let installer_flag = if project.trusted {
            "--enable-installer"
        } else {
            "--disable-installer"
        };
        args.push(format!("{flag}={bin} {installer_flag} --max-print-line=10000 %O %S").into());
    }
    let pretex = pretex(project);
    if !pretex.is_empty() && !main_has_tex_active_chars(&project.main) {
        args.push(format!("-usepretex={pretex}").into());
    }
    // A project's latexmkrc is a Perl program: only a trusted project's runs. The user's own
    // rc files still apply.
    if !project.trusted {
        args.push("-norc".into());
        for rc in user_rcs().into_iter().filter(|p| p.is_file()) {
            args.push("-r".into());
            args.push(rc.into());
        }
    }
    args.push(main_arg(&project.main));
    args
}

/// The main file as a command-line argument. A file named `-shell-escape.tex` would be read as
/// an option (past `-norc`), `&x.tex` as a format and `\x.tex` as TeX code: `./` keeps each a file.
pub fn main_arg(main: &Path) -> OsString {
    let mut arg = OsString::new();
    if main.to_string_lossy().starts_with(['-', '&', '\\']) {
        arg.push("./");
    }
    arg.push(main);
    arg
}

/// The user's own latexmk rc files, where latexmk looks for them.
pub fn user_rcs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    home.into_iter()
        .flat_map(|h| {
            [
                h.join(".latexmkrc"),
                h.join(".config").join("latexmk").join("latexmkrc"),
            ]
        })
        .collect()
}

pub fn has_project_latexmkrc(project: &Project) -> bool {
    let mut cfg = project.config.clone();
    cfg.shell_escape = false;
    lemmata_project::runs_programs(&project.root, &cfg)
}

/// Puts the TeX and Perl folders first on PATH (and appends detected helper folders).
pub fn set_path(cmd: &mut Command, opts: &BuildOptions<'_>) {
    if let Some(p) = path_env(opts) {
        cmd.env("PATH", p);
    }
}

/// Appends detected helper folders (`vendor_perl`, `~/.local/bin`, Python Scripts/framework bins)
/// onto host PATH for tools such as Tectonic that don't have a TeX `bin_dir`.
pub fn set_helper_path(cmd: &mut Command) {
    let helpers = crate::detect::helper_dirs();
    if !helpers.is_empty()
        && let Some(p) = prepend_paths(&[], &helpers)
    {
        cmd.env("PATH", p);
    }
}

/// PATH with the TeX and Perl folders first, host PATH next, and extra helper folders last.
pub fn path_env(opts: &BuildOptions<'_>) -> Option<OsString> {
    let mut path_dirs: Vec<&Path> = Vec::new();
    path_dirs.extend(opts.bin_dir);
    path_dirs.extend(opts.perl_dir);
    let helpers = crate::detect::helper_dirs();
    if path_dirs.is_empty() && helpers.is_empty() {
        return None;
    }
    prepend_paths(&path_dirs, &helpers)
}

/// A tool by name from one folder, if it is there.
pub fn in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    Some(dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))).filter(|p| p.is_file())
}

/// The engine must be the one TeX was detected with: from its folder, or from
/// PATH when no folder is known.
pub fn tool(opts: &BuildOptions<'_>, name: &str) -> Option<PathBuf> {
    match opts.bin_dir {
        Some(dir) => in_dir(dir, name),
        None => which::which(name).ok(),
    }
}

pub fn helper_with(
    opts: &BuildOptions<'_>,
    name: &str,
    path_lookup: impl Fn(&str) -> Option<PathBuf>,
    helpers: &[PathBuf],
) -> Option<PathBuf> {
    opts.bin_dir
        .and_then(|d| in_dir(d, name))
        .or_else(|| opts.perl_dir.and_then(|d| in_dir(d, name)))
        .or_else(|| path_lookup(name))
        .or_else(|| helpers.iter().find_map(|d| in_dir(d, name)))
}

/// biber, bibtex, makeindex, and makeglossaries can live elsewhere than the engine (Arch puts
/// biber in vendor_perl): the TeX folder, the Perl folder, PATH, then detected helper folders.
pub fn helper(opts: &BuildOptions<'_>, name: &str) -> Option<PathBuf> {
    let helpers = crate::detect::helper_dirs();
    helper_with(opts, name, |n| which::which(n).ok(), &helpers)
}

pub fn glossary_tool_with(
    opts: &BuildOptions<'_>,
    path_lookup: impl Fn(&str) -> Option<PathBuf>,
    helpers: &[PathBuf],
) -> Option<PathBuf> {
    helper_with(opts, "makeglossaries-lite", &path_lookup, helpers)
        .or_else(|| helper_with(opts, "makeglossaries", &path_lookup, helpers))
}

/// The engine's arguments for one pass writing to `outdir`, from the format `fmt` if given.
pub fn pass_args(project: &Project, outdir: &str, fmt: Option<&str>, miktex: bool) -> Vec<String> {
    let c = &project.config;
    // Only the format's name: with a folder in it, pdfTeX's -recorder writes into a folder of that
    // name under the output folder, which doesn't exist. The folder goes in TEXFORMATS (`texformats`).
    let mut args: Vec<String> = fmt
        .map(|f| {
            let name = Path::new(f)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            format!("-fmt={}", name.unwrap_or_else(|| f.to_string()))
        })
        .into_iter()
        .collect();
    args.extend(
        [
            "-interaction=nonstopmode",
            "-file-line-error",
            "-synctex=1",
            // The .fls list of files read and written, as latexmk asks for it: the arXiv export uses it.
            "-recorder",
            if c.shell_escape {
                "-shell-escape"
            } else {
                "-no-shell-escape"
            },
        ]
        .map(String::from),
    );
    if c.stop_on_error {
        args.push("-halt-on-error".into());
    }
    if miktex {
        // MiKTeX ignores Kpathsea env vars (`max_print_line`, `TEXMF_OUTPUT_DIRECTORY`, `EGM-B2`)
        // and requires explicit CLI flags to prevent log wrapping and interactive installer prompts.
        args.push("--max-print-line=10000".into());
        args.push(
            if project.trusted {
                "--enable-installer"
            } else {
                "--disable-installer"
            }
            .into(),
        );
        args.push(format!("--output-directory={outdir}"));
    } else {
        args.push(format!("-output-directory={outdir}"));
    }
    // TeX reads the name as it is, except on Windows, which wants forward slashes.
    let main = main_arg(&project.main).to_string_lossy().into_owned();
    let main = if cfg!(windows) {
        main.replace('\\', "/")
    } else {
        main
    };
    // When running from a precompiled `.fmt`, `draft` was already baked into the format shim
    // (and `shell_escape` / `include_only` are excluded by `format::eligible`), so pass `main`
    // directly for `mylatexformat` to skip the preamble cleanly (`BD-4`).
    let pretex = if fmt.is_some() {
        String::new()
    } else {
        pretex(project)
    };
    if pretex.is_empty() || main_has_tex_active_chars(&project.main) {
        args.push(main);
    } else {
        // Code before the file: its name is the job's, or the outputs would be texput.*.
        let stem = project.main.file_stem().unwrap_or_default();
        args.push(format!("-jobname={}", stem.to_string_lossy()));
        args.push(format!("{pretex}\\input{{{main}}}"));
    }
    args
}

/// TEXFORMATS for a run from the format `fmt` (as `pass_args` takes it): its folder, then the
/// usual places (an empty last entry).
pub fn texformats(fmt: &str) -> OsString {
    let dir = Path::new(fmt).parent().unwrap_or(Path::new("."));
    std::env::join_paths([dir, Path::new("")]).unwrap_or_default()
}

pub fn prepend_paths(dirs: &[&Path], append_helpers: &[PathBuf]) -> Option<OsString> {
    let mut paths: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
    if let Some(existing) = lemmata_env::host_path() {
        paths.extend(std::env::split_paths(&existing));
    }
    for h in append_helpers {
        if !paths.contains(h) {
            paths.push(h.clone());
        }
    }
    std::env::join_paths(paths).ok()
}
