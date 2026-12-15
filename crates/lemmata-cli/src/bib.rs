//! `lemmata bib`: the project's bibliography, with unused and missing keys.

use crate::open;
pub use lemmata_bib::bibitem::missing_keys;
use lemmata_bib::manage::{Library, ManagedEntry};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Unused,
    Missing,
}

impl Filter {
    pub fn from_flags(unused: bool, missing: bool) -> Filter {
        match (unused, missing) {
            (_, true) => Filter::Missing,
            (true, _) => Filter::Unused,
            _ => Filter::All,
        }
    }
}

/// Prints the chosen list and returns whether it is free of problems.
/// Only `Missing` counts as a problem: an unused entry is a tidying chore.
pub fn run(dir: &Path, filter: Filter, json: bool) -> anyhow::Result<bool> {
    let project = open(dir)?;
    if filter == Filter::Missing {
        let missing = missing_keys(&project);
        if json {
            println!("{}", serde_json::to_string_pretty(&missing)?);
        } else {
            for key in &missing {
                println!("{}", crate::plain(key));
            }
        }
        return Ok(missing.is_empty());
    }

    let files = lemmata_bib::bib_files(&project);
    let cited = lemmata_bib::cited_keys(&project);
    let lib: Library = lemmata_bib::manage::library(&project.root, project.trusted, &files, &cited);
    let entries: Vec<&ManagedEntry> = lib
        .entries
        .iter()
        .filter(|e| filter == Filter::All || !e.cited)
        .collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else {
        for e in &entries {
            println!(
                "{:<28} {:<4}  {}  ({}:{})",
                crate::plain(&e.entry.key),
                crate::plain(&e.entry.year),
                crate::plain(&e.entry.title),
                crate::plain(&e.entry.file),
                e.line
            );
        }
    }
    Ok(true)
}
