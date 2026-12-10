//! Exporting the PDF, and a source zip. The zip logic is shared with the
//! `lemmata` command, in `lemmata_project::export`.

use crate::{CmdResult, Shell, project};
use lemmata_project::export;
use std::path::{Path, PathBuf};

impl Shell {
    pub fn export_pdf(&self, dest: String) -> CmdResult<()> {
        self.export_pdf_path(Path::new(&dest))
    }

    /// [`Shell::export_pdf`] for an exact destination.
    pub fn export_pdf_path(&self, dest: &Path) -> CmdResult<()> {
        let p = project(self)?;
        let pdf =
            lemmata_tex::usable_pdf(&p).ok_or("Build the project first; there's no PDF yet.")?;
        export::atomic_copy(&pdf, dest)
    }

    /// Zips the whole project (not hidden files or the build folder), for a
    /// backup or to share it. With `with_pdf`, the latest PDF is added too.
    pub fn export_zip(&self, dest: String, with_pdf: bool) -> CmdResult<usize> {
        self.export_zip_path(Path::new(&dest), with_pdf)
    }

    /// [`Shell::export_zip`] for an exact destination.
    pub fn export_zip_path(&self, dest: &Path, with_pdf: bool) -> CmdResult<usize> {
        export::zip_project(&project(self)?, dest, with_pdf)
    }

    /// Zips the files the last build used, plus the .bbl (arXiv doesn't run
    /// biber), ready to upload to arXiv. With `flatten`, the main file has its
    /// inputs inlined, and the files inlined are left out of the zip.
    pub fn export_arxiv(
        &self,
        dest: String,
        strip: bool,
        flatten: Option<bool>,
    ) -> CmdResult<usize> {
        self.export_arxiv_path(Path::new(&dest), strip, flatten)
    }

    /// [`Shell::export_arxiv`] for an exact destination.
    pub fn export_arxiv_path(
        &self,
        dest: &Path,
        strip: bool,
        flatten: Option<bool>,
    ) -> CmdResult<usize> {
        export::zip_arxiv(&project(self)?, dest, strip, flatten.unwrap_or(false))
    }

    /// Runs local arXiv submission readiness checks on the open project (`OV-6`).
    pub fn preflight_arxiv(&self) -> CmdResult<export::PreflightReport> {
        Ok(export::preflight_arxiv(&project(self)?))
    }

    /// Builds an arXiv submission zip with explicit [`export::ArxivOptions`] (including optional
    /// `00README.json` emission, comment stripping, and flattening, `OV-6`).
    pub fn export_arxiv_with(&self, dest: PathBuf, opts: export::ArxivOptions) -> CmdResult<usize> {
        export::zip_arxiv_with(&project(self)?, &dest, opts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn test_shell(dir: &Path) -> Shell {
        Shell::new(
            crate::Dirs {
                resources: dir.into(),
                data: dir.into(),
                cache: dir.into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        )
    }

    #[test]
    fn preflight_arxiv_and_export_arxiv_with_readme() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        let build = root.join(".lemmata/build");
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n% TODO: polish abstract\n\\begin{document}\nHello.\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(root.join("lemmata.toml"), "engine = \"xelatex\"\n").unwrap();
        std::fs::write(
            build.join("main.fls"),
            format!(
                "PWD {}\nINPUT ./main.tex\n",
                root.to_string_lossy().replace('\\', "/")
            ),
        )
        .unwrap();
        std::fs::write(build.join("main.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();

        let report = shell.preflight_arxiv().unwrap();
        assert!(!report.has_errors(), "{:?}", report.checks);
        assert!(
            report.has_warnings(),
            "expected TODO warning: {:?}",
            report.checks
        );
        assert!(
            report.files.iter().any(|(name, _)| name == "main.tex"),
            "{:?}",
            report.files
        );

        let dest = data.path().join("arxiv.zip");
        let count = shell
            .export_arxiv_with(
                dest.clone(),
                export::ArxivOptions {
                    include_readme: true,
                    strip_comments: true,
                    flatten: false,
                },
            )
            .unwrap();
        assert_eq!(count, 2);

        let mut zip = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
        let mut readme = String::new();
        zip.by_name("00README.json")
            .unwrap()
            .read_to_string(&mut readme)
            .unwrap();
        assert!(readme.contains("\"spec_version\": 1"), "{readme}");
        assert!(readme.contains("\"compiler\": \"xelatex\""), "{readme}");

        let mut tex = String::new();
        zip.by_name("main.tex")
            .unwrap()
            .read_to_string(&mut tex)
            .unwrap();
        assert!(!tex.contains("TODO"), "comments should be stripped: {tex}");
    }
}
