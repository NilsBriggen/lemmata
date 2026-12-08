//! Runs latexmk for a project and parses the resulting log.

tokio::task_local! {
    /// Steps of the build running on this task; [`run_step`] appends to it when it is set.
    static STEPS: std::cell::RefCell<Vec<(String, u64)>>;
    /// Where [`build_with_early`] wants the first pass's PDF.
    static EARLY: Box<dyn Fn(PathBuf) + Send + Sync>;
    /// What this build computes once and reuses (see [`BuildMemo`]).
    static MEMO: std::cell::RefCell<BuildMemo>;
}

// Shared imports for the submodules: each one starts with `use super::*;`.
pub(crate) use crate::format;
pub(crate) use lemmata_log::Diagnostic;
pub(crate) use lemmata_project::Project;
pub(crate) use serde::Serialize;
pub(crate) use std::collections::{HashMap, HashSet};
pub(crate) use std::ffi::OsString;
pub(crate) use std::path::{Path, PathBuf};
pub(crate) use std::process::Stdio;
pub(crate) use std::time::{Duration, Instant, SystemTime};
pub(crate) use tokio::process::Command;
pub(crate) use tokio::sync::oneshot;

mod args;
mod bib;
mod clean;
mod diagnostics;
mod direct;
mod freshness;
mod index;
mod io;
mod outputs;
mod preamble;
mod process;
mod safety;
mod steps;
mod types;

#[cfg(test)]
mod tests;

// The module tree is an implementation detail: keep every `crate::build::` path that
// existed before the split working by re-exporting each submodule at the root.
pub(crate) use self::args::*;
pub(crate) use self::bib::*;
pub(crate) use self::clean::*;
pub(crate) use self::diagnostics::*;
pub(crate) use self::direct::*;
pub(crate) use self::freshness::*;
pub(crate) use self::index::*;
pub(crate) use self::io::*;
pub(crate) use self::outputs::*;
pub(crate) use self::preamble::*;
pub(crate) use self::process::*;
pub(crate) use self::safety::*;
pub(crate) use self::steps::*;
pub(crate) use self::types::*;

// The public API of the crate (previously the `pub` items of the single build.rs).
pub use self::args::BuildOptions;
pub use self::args::latexmk_args;
pub use self::clean::clean;
pub use self::freshness::up_to_date;
pub use self::freshness::up_to_date_with_tree;
pub use self::io::read_capped;
pub use self::outputs::is_valid_pdf;
pub use self::outputs::last_good_pdf;
pub use self::outputs::last_good_pdf_path;
pub use self::outputs::last_good_synctex;
pub use self::outputs::last_good_synctex_path;
pub use self::outputs::usable_pdf;
pub use self::outputs::usable_synctex;
pub use self::steps::build;
pub use self::steps::build_with;
pub use self::steps::build_with_early;
pub use self::types::Error;
pub use self::types::Outcome;
pub use self::types::PdfFreshness;
pub use self::types::Profile;
pub use self::types::Status;
