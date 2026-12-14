//! Journal and conference pre-flight for the open project, for the app. The checks and the
//! report live in `lemmata_preflight`, shared with `lemmata preflight`.

use crate::{CmdResult, Shell, project};
use lemmata_preflight::{PreflightReport, ProfileName};

impl Shell {
    /// Checks the open project against `profile` (`arxiv`, `ieee`, `acm`, `thesis` or
    /// `generic`; `None`: the one in `[preflight]` of lemmata.toml, else `generic`). It reads the
    /// last build's log and does not build, and does blocking file I/O: call it from a job.
    pub fn preflight(&self, profile: Option<String>) -> CmdResult<PreflightReport> {
        let profile: Option<ProfileName> = profile
            .map(|p| p.parse())
            .transpose()
            .map_err(|e: lemmata_preflight::Error| e.to_string())?;
        lemmata_preflight::run(&project(self)?, profile).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lemmata_preflight::{CheckId, Status};

    #[test]
    fn preflight_checks_the_open_project_with_a_profile_and_rejects_a_bad_one() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n% TODO: write\nSee \\ref{gone}.\n\\end{document}\n",
        )
        .unwrap();
        let data = crate::test_support::tempdir().unwrap();
        let shell = Shell::new(
            crate::Dirs {
                resources: data.path().into(),
                data: data.path().into(),
                cache: data.path().into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        );
        assert!(
            shell.preflight(None).is_err(),
            "no project is open yet: {:?}",
            shell.preflight(None)
        );
        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();

        let report = shell.preflight(None).unwrap();
        assert_eq!(report.profile, ProfileName::Generic);
        assert_eq!(report.status_of(CheckId::Todos), Some(Status::Warn));
        let gone = report.items_for(CheckId::UnresolvedRefs).next().unwrap();
        assert_eq!(
            (gone.file.as_deref(), gone.line),
            (Some("main.tex"), Some(4))
        );

        let thesis = shell.preflight(Some("Thesis".into())).unwrap();
        assert_eq!(thesis.profile, ProfileName::Thesis);
        assert_eq!(thesis.status_of(CheckId::Todos), Some(Status::Fail));

        let err = shell.preflight(Some("nature".into())).unwrap_err();
        assert!(err.contains("unknown pre-flight profile `nature`"), "{err}");
    }
}
