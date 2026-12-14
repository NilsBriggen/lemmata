//! The structured result of a pre-flight run: one [`Item`] per finding, each with a [`Status`]
//! and, when the source is known, `file:line`.

use crate::profile::ProfileName;
use serde::Serialize;

/// How bad a finding is. Ordered: `Pass < Warn < Fail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Warn,
    Fail,
}

/// Which check an [`Item`] belongs to. The kebab-case name is the stable id in `--json` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckId {
    /// Is there a build log, and is it newer than the sources?
    Build,
    /// `\ref`, `\pageref`, `\eqref`, `\cref`… to a label that is never defined.
    UnresolvedRefs,
    /// `\cite`… of a key no `.bib` file, `\bibitem` or `.bbl` defines.
    UnresolvedCites,
    /// `\input`, `\include`, `\includegraphics`, `\bibliography`… of a file that is not there.
    MissingInputs,
    /// Overfull `\hbox` warnings from the build log.
    Overfull,
    /// Image files in the project that no `\includegraphics` uses.
    UnusedFigures,
    /// `.bib` entries that nothing cites.
    UnusedBib,
    /// `TODO`, `FIXME`, `XXX` comments and `\todo{…}` notes.
    Todos,
    /// Page count against the profile's bounds.
    Pages,
    /// Word count against the profile's bounds.
    Words,
    /// Files an arXiv upload must not contain.
    ForbiddenFiles,
}

impl CheckId {
    /// Every check, in the order a report lists them.
    pub const ALL: [CheckId; 11] = [
        CheckId::Build,
        CheckId::UnresolvedRefs,
        CheckId::UnresolvedCites,
        CheckId::MissingInputs,
        CheckId::Overfull,
        CheckId::UnusedFigures,
        CheckId::UnusedBib,
        CheckId::Todos,
        CheckId::Pages,
        CheckId::Words,
        CheckId::ForbiddenFiles,
    ];

    /// The id as it appears in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            CheckId::Build => "build",
            CheckId::UnresolvedRefs => "unresolved-refs",
            CheckId::UnresolvedCites => "unresolved-cites",
            CheckId::MissingInputs => "missing-inputs",
            CheckId::Overfull => "overfull",
            CheckId::UnusedFigures => "unused-figures",
            CheckId::UnusedBib => "unused-bib",
            CheckId::Todos => "todos",
            CheckId::Pages => "pages",
            CheckId::Words => "words",
            CheckId::ForbiddenFiles => "forbidden-files",
        }
    }

    /// A short human title.
    pub fn title(self) -> &'static str {
        match self {
            CheckId::Build => "Build",
            CheckId::UnresolvedRefs => "Unresolved references",
            CheckId::UnresolvedCites => "Unresolved citations",
            CheckId::MissingInputs => "Missing input files",
            CheckId::Overfull => "Overfull boxes",
            CheckId::UnusedFigures => "Unused figures",
            CheckId::UnusedBib => "Unused bibliography entries",
            CheckId::Todos => "TODO markers",
            CheckId::Pages => "Page count",
            CheckId::Words => "Word count",
            CheckId::ForbiddenFiles => "Bundle hygiene",
        }
    }
}

/// One finding. `file` is relative to the project root with forward slashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub check: CheckId,
    pub status: Status,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// 1-based.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl Item {
    pub fn new(check: CheckId, status: Status, message: impl Into<String>) -> Item {
        Item {
            check,
            status,
            message: message.into(),
            file: None,
            line: None,
            hint: None,
        }
    }

    pub fn pass(check: CheckId, message: impl Into<String>) -> Item {
        Item::new(check, Status::Pass, message)
    }

    /// Where the finding is.
    pub fn at(mut self, file: impl Into<String>, line: Option<u32>) -> Item {
        self.file = Some(file.into());
        self.line = line;
        self
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Item {
        self.hint = Some(hint.into());
        self
    }

    /// `file:line` (or `file`), when the item has a place.
    pub fn location(&self) -> Option<String> {
        let file = self.file.as_deref()?;
        Some(match self.line {
            Some(line) => format!("{file}:{line}"),
            None => file.to_string(),
        })
    }
}

/// How many items of each status a report holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub pass: usize,
    pub warn: usize,
    pub fail: usize,
}

/// What `lemmata preflight` and the app show: the profile that was applied, every item, and the
/// measured page and word counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreflightReport {
    pub profile: ProfileName,
    pub items: Vec<Item>,
    pub summary: Summary,
    /// From the last build; `None` when there is no build or its log has no page count.
    pub pages: Option<u32>,
    pub words: u32,
}

impl PreflightReport {
    pub(crate) fn new(
        profile: ProfileName,
        items: Vec<Item>,
        pages: Option<u32>,
        words: u32,
    ) -> Self {
        let mut summary = Summary::default();
        for item in &items {
            match item.status {
                Status::Pass => summary.pass += 1,
                Status::Warn => summary.warn += 1,
                Status::Fail => summary.fail += 1,
            }
        }
        PreflightReport {
            profile,
            items,
            summary,
            pages,
            words,
        }
    }

    /// Whether anything failed.
    pub fn has_failures(&self) -> bool {
        self.summary.fail > 0
    }

    /// Whether the project is ready: nothing failed, and with `strict` nothing warns either.
    pub fn passed(&self, strict: bool) -> bool {
        self.summary.fail == 0 && !(strict && self.summary.warn > 0)
    }

    /// The items of one check.
    pub fn items_for(&self, check: CheckId) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(move |i| i.check == check)
    }

    /// The worst status of one check, or `None` when the profile does not run it.
    pub fn status_of(&self, check: CheckId) -> Option<Status> {
        self.items_for(check).map(|i| i.status).max()
    }
}

/// Most located items one check reports before the rest are folded into a single line.
pub(crate) const MAX_ITEMS_PER_CHECK: usize = 25;

/// Pushes `found` onto `out`, at most [`MAX_ITEMS_PER_CHECK`] of them, then one line saying how
/// many more there were. With nothing found, pushes `pass` instead.
pub(crate) fn push_findings(
    out: &mut Vec<Item>,
    check: CheckId,
    status: Status,
    found: Vec<Item>,
    pass: impl FnOnce() -> String,
) {
    if found.is_empty() {
        out.push(Item::pass(check, pass()));
        return;
    }
    let extra = found.len().saturating_sub(MAX_ITEMS_PER_CHECK);
    out.extend(found.into_iter().take(MAX_ITEMS_PER_CHECK));
    if extra > 0 {
        out.push(Item::new(
            check,
            status,
            format!("…and {extra} more (only the first {MAX_ITEMS_PER_CHECK} are listed)"),
        ));
    }
}
