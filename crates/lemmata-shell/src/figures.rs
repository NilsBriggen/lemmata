//! Bringing images into the project: dropped files are copied, pasted
//! screenshots are saved, both into the project's figures folder.

use crate::{CmdResult, Shell, err, project};
use std::path::{Path, PathBuf};

const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "pdf", "eps", "svg", "tif", "tiff", "bmp",
];

/// A file name not yet used in `dir`: `name.ext`, `name-2.ext`, ...
fn unique(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut n = 1;
    loop {
        let name = if n == 1 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{n}.{ext}")
        };
        let p = dir.join(name);
        // Check `symlink_metadata` so broken symlinks are treated as occupied (`BUG-131`).
        if p.symlink_metadata().is_err() {
            return p;
        }
        n += 1;
    }
}

/// Turns "My Plot (final).PNG" into "my-plot-final", safe for \includegraphics.
fn slug(stem: &str) -> String {
    let s: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s = s
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if s.is_empty() { "figure".into() } else { s }
}

fn rel_exact(p: &lemmata_project::Project, abs: &Path) -> CmdResult<lemmata_project::RelPath> {
    let rel = abs.strip_prefix(&p.root).unwrap_or(abs);
    lemmata_project::RelPath::parse(rel).ok_or_else(|| {
        format!(
            "{} isn't a path inside the project.",
            lemmata_env::fs::display_escaped(rel)
        )
    })
}

/// A figures folder or a name in it that links out of the project is written through only in a
/// trusted one.
fn writable(p: &lemmata_project::Project, dest: &std::path::Path) -> CmdResult<()> {
    lemmata_env::fs::may_write(&p.root, p.trusted, dest).map_err(|e| format!("{e}."))
}

impl Shell {
    /// Copies an image into the figures folder, unless it's already inside the
    /// project. Returns its project-relative path.
    pub fn import_figure(&self, path: String) -> CmdResult<String> {
        let rel = self.import_figure_path(Path::new(&path))?;
        match rel.to_str() {
            Some(text) => Ok(text.to_owned()),
            None => Err(lemmata_env::fs::non_utf8_error(rel.as_path())),
        }
    }

    /// [`Shell::import_figure`] for an exact source path; returns the exact project-relative path.
    pub fn import_figure_path(&self, path: &Path) -> CmdResult<lemmata_project::RelPath> {
        let p = project(self)?;
        // The figure may be copied into the project: no cached tree may outlive it (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let src = path.to_path_buf();
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase)
            .unwrap_or_default();
        if !IMAGE_EXTS.contains(&ext.as_str()) {
            return Err(format!(
                "{} isn't an image LaTeX can include (PNG, JPEG, PDF, EPS, SVG, TIFF or BMP).",
                lemmata_env::fs::display_escaped(&src)
            ));
        }
        if let Ok(canon) = lemmata_project::canonical(&src)
            && canon.starts_with(&p.root)
        {
            return rel_exact(&p, &canon);
        }
        let dir = p.root.join(&p.config.figures_dir);
        let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("figure");
        let dest = unique(&dir, &slug(stem), &ext);
        writable(&p, &dest)?;
        std::fs::create_dir_all(&dir).map_err(err)?;
        lemmata_env::fs::copy(&src, &dest).map_err(|e| format!("Could not copy the image: {e}"))?;
        rel_exact(&p, &dest)
    }

    /// Saves a pasted image (PNG bytes).
    pub fn save_pasted_image(&self, bytes: &[u8]) -> CmdResult<String> {
        let rel = self.save_pasted_image_path(bytes)?;
        match rel.to_str() {
            Some(text) => Ok(text.to_owned()),
            None => Err(lemmata_env::fs::non_utf8_error(rel.as_path())),
        }
    }

    /// [`Shell::save_pasted_image`] returning the exact project-relative path.
    pub fn save_pasted_image_path(&self, bytes: &[u8]) -> CmdResult<lemmata_project::RelPath> {
        use std::io::Write;
        let p = project(self)?;
        // The image is saved into the project: no cached tree may outlive it (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        if !bytes.starts_with(b"\x89PNG") {
            return Err("Only PNG screenshots can be pasted.".into());
        }
        let dir = p.root.join(&p.config.figures_dir);
        writable(&p, &dir)?;
        std::fs::create_dir_all(&dir).map_err(err)?;
        // Reserve the filename atomically via `create_new(true)` so concurrent pastes never
        // collide or follow broken symlinks (`BUG-131`).
        let mut n = 1usize;
        loop {
            let name = if n == 1 {
                "pasted-figure.png".to_string()
            } else {
                format!("pasted-figure-{n}.png")
            };
            let dest = dir.join(name);
            if dest.symlink_metadata().is_ok() {
                n += 1;
                continue;
            }
            writable(&p, &dest)?;
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)
            {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(bytes) {
                        drop(f);
                        let _ = std::fs::remove_file(&dest);
                        return Err(err(e));
                    }
                    return rel_exact(&p, &dest);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    n += 1;
                }
                Err(e) => return Err(err(e)),
            }
        }
    }

    /// Whether the project preamble loads `package` (directly, via `\input`/`.sty`/`.cls`, or
    /// implicitly via `beamer` -> `graphicx`, `ED-3`).
    pub fn has_package(&self, package: String) -> CmdResult<bool> {
        let p = project(self)?;
        let text = lemmata_env::fs::read_project_text(
            &p.root,
            p.trusted,
            &p.main,
            lemmata_env::fs::TEXT_LIMIT,
        )
        .map_err(err)?;
        if text_has_package(&text, &package) {
            return Ok(true);
        }
        let loaded = lemmata_project::loaded_packages(&p);
        Ok(loaded.iter().any(|pkg| pkg == &package)
            || (package == "graphicx" && loaded.iter().any(|pkg| pkg == "beamer")))
    }
}

/// Skips balanced `open..close` delimiter pair (with `\` escapes), returning `(inner, rest)`.
fn take_balanced(s: &str, open: char, close: char) -> Option<(&str, &str)> {
    let rest = s.trim_start();
    if !rest.starts_with(open) {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((&rest[open.len_utf8()..idx], &rest[idx + close.len_utf8()..]));
            }
        }
    }
    None
}

/// Whether `text` loads `package` in a `\usepackage[...]{...}` / `\RequirePackage[...]{...}`
/// `{...}` argument list (ignoring `[...]` options and comments, `BUG-131`), or uses the `beamer`
/// document class (which loads `graphicx` implicitly).
fn text_has_package(text: &str, package: &str) -> bool {
    if package.is_empty() {
        return false;
    }
    let mut scanner = lemmata_project::CodeScanner::default();
    let masked = text
        .lines()
        .map(|l| scanner.mask_line(l).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    let bytes = masked.as_bytes();
    let mut i = 0;
    while let Some(rel) = masked[i..].find('\\') {
        let bs = i + rel;
        let preceding = bytes[..bs]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count();
        if preceding % 2 == 1 {
            i = bs + 1;
            continue;
        }
        let rest = &masked[bs + 1..];
        let name_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        let name = &rest[..name_len];
        let after = &rest[name_len..];
        i = bs + 1 + name_len;
        match name {
            "usepackage" | "RequirePackage" => {
                let after_opts = match take_balanced(after, '[', ']') {
                    Some((_, tail)) => tail,
                    None => after,
                };
                if let Some((pkgs, _)) = take_balanced(after_opts, '{', '}')
                    && pkgs.split(',').any(|part| part.trim() == package)
                {
                    return true;
                }
            }
            "documentclass" if package == "graphicx" => {
                let after_opts = match take_balanced(after, '[', ']') {
                    Some((_, tail)) => tail,
                    None => after,
                };
                if let Some((cls, _)) = take_balanced(after_opts, '{', '}')
                    && cls.trim() == "beamer"
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_unique_names() {
        assert_eq!(slug("My Plot (final)"), "my-plot-final");
        assert_eq!(slug("ü"), "figure");
        let d = crate::test_support::tempdir().unwrap();
        std::fs::write(d.path().join("a.png"), "").unwrap();
        assert!(unique(d.path(), "a", "png").ends_with("a-2.png"));
        assert!(unique(d.path(), "b", "png").ends_with("b.png"));
    }

    /// BUG-131: `has_package` parses only `{...}` package lists, ignoring `[...]` options.
    #[test]
    fn has_package_parses_only_braced_package_list() {
        assert!(!text_has_package(
            "\\documentclass{article}\n\\usepackage[a,graphicx,b]{foo}\n",
            "graphicx"
        ));
        assert!(text_has_package(
            "\\documentclass{article}\n\\usepackage[a,graphicx,b]{foo}\n",
            "foo"
        ));
        assert!(text_has_package(
            "\\documentclass{article}\n\\usepackage[dvipsnames]{xcolor, graphicx}\n",
            "graphicx"
        ));
        assert!(!text_has_package(
            "\\documentclass{article}\n\\usepackage[dvipsnames]{xcolor, graphicx}\n",
            "dvipsnames"
        ));
        assert!(!text_has_package(
            "\\documentclass{article}\n\\usepackage[\n  graphicx\n]{foo}\n",
            "graphicx"
        ));
        assert!(text_has_package(
            "\\documentclass[aspectratio=169]{beamer}\n",
            "graphicx"
        ));
        assert!(!text_has_package(
            "\\documentclass[beamer]{article}\n",
            "graphicx"
        ));
        assert!(!text_has_package(
            "\\documentclass{article}\n% \\usepackage{graphicx}\n",
            "graphicx"
        ));
        assert!(!text_has_package("\\usepackage{graphicx}\n", ""));
    }

    /// ED-3: `Shell::has_package` follows `\input` / `.sty` / `.cls` and preserves `beamer` -> `graphicx`.
    #[test]
    fn shell_has_package_follows_inputs_sty_cls_and_beamer() {
        let proj = crate::test_support::tempdir().unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(proj.path()).unwrap();
        std::fs::write(
            root.join("main.tex"),
            concat!(
                "\\documentclass{myclass}\n",
                "\\input{preamble}\n",
                "\\usepackage{mystyle}\n",
                "\\begin{document}\nHi\n\\end{document}\n",
            ),
        )
        .unwrap();
        std::fs::write(root.join("preamble.tex"), "\\usepackage{booktabs}\n").unwrap();
        std::fs::write(root.join("mystyle.sty"), "\\RequirePackage{siunitx}\n").unwrap();
        std::fs::write(
            root.join("myclass.cls"),
            "\\LoadClass{beamer}\n\\RequirePackage{xcolor}\n",
        )
        .unwrap();

        let shell = crate::Shell::new(
            crate::Dirs {
                resources: data.path().into(),
                data: data.path().into(),
                cache: data.path().into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        );
        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();

        assert!(shell.has_package("booktabs".into()).unwrap());
        assert!(shell.has_package("siunitx".into()).unwrap());
        assert!(shell.has_package("xcolor".into()).unwrap());
        assert!(shell.has_package("graphicx".into()).unwrap());
        assert!(!shell.has_package("minted".into()).unwrap());
        assert!(!shell.has_package(String::new()).unwrap());
    }

    /// BUG-131: `unique()` skips broken symlinks and concurrent `save_pasted_image` calls never collide.
    #[cfg(unix)]
    #[test]
    fn unique_and_save_pasted_image_skip_broken_symlinks_and_avoid_toctou() {
        let proj = crate::test_support::tempdir().unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(proj.path()).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let figs = root.join("figures");
        std::fs::create_dir_all(&figs).unwrap();

        // Broken symlink must be treated as occupied by both `unique()` and `save_pasted_image`.
        let broken = figs.join("pasted-figure.png");
        std::os::unix::fs::symlink(data.path().join("does-not-exist.png"), &broken).unwrap();
        assert!(unique(&figs, "pasted-figure", "png").ends_with("pasted-figure-2.png"));

        let shell = std::sync::Arc::new(crate::Shell::new(
            crate::Dirs {
                resources: data.path().into(),
                data: data.path().into(),
                cache: data.path().into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        ));
        shell
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();

        let handles: Vec<_> = (0..6u8)
            .map(|i| {
                let shell = shell.clone();
                std::thread::spawn(move || {
                    let bytes = [0x89, b'P', b'N', b'G', i];
                    (i, shell.save_pasted_image(&bytes).unwrap())
                })
            })
            .collect();
        let mut seen = std::collections::HashSet::new();
        for h in handles {
            let (i, rel_path) = h.join().unwrap();
            assert_ne!(rel_path, "figures/pasted-figure.png");
            assert!(seen.insert(rel_path.clone()), "duplicate path {rel_path}");
            assert_eq!(
                std::fs::read(root.join(&rel_path)).unwrap(),
                vec![0x89, b'P', b'N', b'G', i]
            );
        }
        assert!(!data.path().join("does-not-exist.png").exists());
    }
}
