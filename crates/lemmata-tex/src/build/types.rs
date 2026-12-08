use super::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("latexmk was not found. Install TeX Live, or choose its folder in settings.")]
    NoLatexmk,
    #[error(
        "Tectonic was not found. Use Tectonic from the start screen, or choose another compiler in the project settings."
    )]
    NoTectonic,
    #[error("could not start {0}: {1}")]
    SpawnTool(String, std::io::Error),
    /// The project is set up in a way that could make a build act outside it.
    #[error("{0}")]
    Refused(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Success,
    Failed,
    Cancelled,
    /// Stopped because it ran longer than the project's time limit.
    Timeout,
}

/// Freshness of the PDF available to the viewer after a build (`BD-9`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PdfFreshness {
    /// The build succeeded and produced an up-to-date PDF.
    Fresh,
    /// The build reported errors, but nonstop mode still produced a valid partial PDF.
    PartialWithErrors,
    /// This build did not produce a valid PDF; a prior `.last-good.pdf` backup survives.
    Stale,
    /// No valid PDF is available.
    #[default]
    None,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub status: Status,
    pub duration_ms: u64,
    /// The PDF written by this build, when valid (or fresh on a successful build).
    /// `None` on failed builds that truncated or left an invalid PDF; see [`Self::last_good_pdf`].
    pub pdf: Option<PathBuf>,
    /// Freshness of the PDF available after this build (`BD-9`).
    pub pdf_freshness: PdfFreshness,
    /// Surviving stem-keyed `<stem>.last-good.pdf` backup when present and valid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_good_pdf: Option<PathBuf>,
    /// Surviving stem-keyed `<stem>.last-good.synctex.gz` backup when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_good_synctex: Option<PathBuf>,
    pub diagnostics: Vec<Diagnostic>,
    /// latexmk could not run and the engine was run directly. Callers can pass
    /// `skip_latexmk` to `build_with` next time to avoid the failed start.
    #[serde(skip)]
    pub latexmk_failed: bool,
    /// Where the time went, for the timing readout and the benchmark.
    pub profile: Profile,
}

/// The tools a build ran and why it did or didn't start from the precompiled preamble.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Profile {
    /// Each tool run in order (`pdflatex`, `bibtex`, `latexmk`...) with its wall time in ms.
    pub steps: Vec<(String, u64)>,
    /// `"precompiled"`, or why the preamble was read again (`"cold build"`, `"explicit
    /// recompile"`, `"not ready yet"`, or the reason the project can't have one). `None` when
    /// no TeX ran (nothing changed) or the build used Tectonic.
    pub preamble: Option<&'static str>,
}

impl Profile {
    /// One line for people: each tool's time in order, then the preamble state.
    pub fn summary(&self) -> Option<String> {
        let mut parts: Vec<String> = self
            .steps
            .iter()
            .map(|(name, ms)| format!("{name} {:.1} s", *ms as f64 / 1000.0))
            .collect();
        if let Some(p) = self.preamble {
            parts.push(format!("preamble: {p}"));
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }
}

/// What one build computes once and reuses: the injected preamble code, the minted scan behind
/// it, the resolved bibliography backend and its fingerprint. Scoped per build like [`STEPS`],
/// so two builds never share stale state.
#[derive(Default)]
pub struct BuildMemo {
    pretex: Option<String>,
    minted: Option<MintedPreamble>,
    bib: Option<ResolvedBib>,
    bib_fingerprint: Option<(bool, Option<String>)>,
}

impl BuildMemo {
    pub(crate) fn pretex(&mut self, project: &Project) -> String {
        if let Some(p) = &self.pretex {
            return p.clone();
        }
        let p = pretex_with(project, self);
        self.pretex = Some(p.clone());
        p
    }

    pub(crate) fn minted(&mut self, project: &Project) -> MintedPreamble {
        if let Some(m) = self.minted {
            return m;
        }
        let m = scan_minted_preamble(project);
        self.minted = Some(m);
        m
    }

    pub(crate) fn resolved_bib(&mut self, project: &Project) -> ResolvedBib {
        if let Some(b) = self.bib {
            return b;
        }
        let b = resolve_bib_backend_uncached(project);
        self.bib = Some(b);
        b
    }

    pub(crate) fn bib_fingerprint(
        &mut self,
        project: &Project,
        biber: bool,
        tree: &[lemmata_project::Entry],
    ) -> Option<String> {
        if let Some((was_biber, fp)) = &self.bib_fingerprint
            && *was_biber == biber
        {
            return fp.clone();
        }
        let fp = bib_fingerprint_uncached(project, biber, tree);
        self.bib_fingerprint = Some((biber, fp.clone()));
        fp
    }
}

/// Runs `f` with a fresh [`BuildMemo`] in scope.
pub async fn with_memo<F: std::future::Future>(f: F) -> F::Output {
    MEMO.scope(std::cell::RefCell::new(BuildMemo::default()), f)
        .await
}

impl Outcome {
    /// The best PDF path to show after this build: the freshly written (or partial) PDF when one
    /// was produced, the surviving `.last-good.pdf` backup when the build is stale, or `None` when
    /// no new PDF needs loading (e.g. a cached up-to-date build) or no valid PDF exists.
    pub fn display_pdf(&self) -> Option<&Path> {
        match self.pdf_freshness {
            PdfFreshness::Fresh | PdfFreshness::PartialWithErrors => self.pdf.as_deref(),
            PdfFreshness::Stale => self.last_good_pdf.as_deref(),
            PdfFreshness::None => None,
        }
    }
}
