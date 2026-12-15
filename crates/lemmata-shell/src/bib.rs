//! Citation picker, bibliography manager, and Zotero sync commands.

use crate::{CmdResult, LockSafe, Shell, project, rel_string};
use lemmata_bib::Entry;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Serialize)]
pub struct Bibliography {
    pub files: Vec<String>,
    pub entries: Vec<Entry>,
    /// What adding the first reference would add to the main file (LaTeX lines); empty when
    /// the document already prints a bibliography.
    pub setup: Vec<String>,
    /// Whether new entries should be written for biblatex (else classic BibTeX).
    pub biblatex: bool,
    /// The main file, relative to the project, for applying the setup to an open buffer.
    pub main: String,
}

/// The bibliography tool for a document that doesn't show one yet: the project's choice, and
/// biblatex under "Auto" unless the engine is Tectonic, which can't run Biber.
pub fn prefers_biblatex(p: &lemmata_project::Project) -> bool {
    use lemmata_project::{Bib, Engine};
    match p.config.bib {
        _ if p.config.engine == Engine::Tectonic => false,
        Bib::Biber => true,
        Bib::Bibtex => false,
        Bib::Auto => true,
    }
}

#[derive(Serialize)]
pub struct SetupDone {
    pub main: String,
    pub added: Vec<String>,
}

impl Shell {
    pub fn bib_entries(&self) -> CmdResult<Bibliography> {
        let p = project(self)?;
        let files = lemmata_bib::bib_files(&p);
        let entries = lemmata_bib::entries(&p.root, p.trusted, &files);
        let main_abs = p.main_abs();
        let main = rel_string(main_abs.strip_prefix(&p.root).unwrap_or(&main_abs));
        let bib = files.first().cloned().unwrap_or_else(|| "refs.bib".into());
        let plan = lemmata_env::fs::read_text(&main_abs)
            .ok()
            .and_then(|t| lemmata_bib::manual::setup(&t, &bib, prefers_biblatex(&p), false));
        let biblatex = match &plan {
            Some(s) => s.biblatex,
            None => lemmata_project::detect_bib_style(&p) == lemmata_project::BibStyle::Biblatex,
        };
        Ok(Bibliography {
            files,
            entries,
            setup: plan.map(|s| s.added).unwrap_or_default(),
            biblatex,
            main,
        })
    }

    /// Gives the main file on disk what it needs to print a bibliography from `bib_file` (see
    /// [`lemmata_bib::manual::setup`]). For a main file open in an editor, the app applies the
    /// same edit to the buffer instead. `None` when nothing was missing.
    pub fn bib_setup(&self, bib_file: String, needs_url: bool) -> CmdResult<Option<SetupDone>> {
        let p = project(self)?;
        // The main file may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let main = p.main_abs();
        let text = lemmata_env::fs::read_text(&main).map_err(crate::err)?;
        let Some(s) = lemmata_bib::manual::setup(&text, &bib_file, prefers_biblatex(&p), needs_url)
        else {
            return Ok(None);
        };
        writable(&p, &main)?;
        let bytes = lemmata_env::fs::encode_like_disk(&main, &s.text).map_err(crate::err)?;
        lemmata_env::fs::write_atomic(&main, bytes.as_ref()).map_err(crate::err)?;
        Ok(Some(SetupDone {
            main: rel_string(main.strip_prefix(&p.root).unwrap_or(&main)),
            added: s.added,
        }))
    }

    /// Appends a hand-made entry exactly as written (`text`, built with `key`), under `key` or,
    /// when that's taken, the next free one.
    pub fn bib_add_manual(&self, text: String, key: String, file: String) -> CmdResult<Added> {
        let p = project(self)?;
        let norm_file = normalize_bib_rel(&file)?;
        if !lemmata_bib::manage::valid_key(&key) {
            return Err("A key can't hold spaces, commas, braces, quotes or # % ~.".into());
        }
        let taken: Vec<String> =
            lemmata_bib::manage::library(&p.root, p.trusted, &lemmata_bib::bib_files(&p), &[])
                .entries
                .into_iter()
                .map(|e| e.entry.key)
                .collect();
        let free = lemmata_bib::manage::free_key(&key, &taken);
        // Rename the entry's real key (it may be `@misc{ key,` or spaced), not a `{key,` that
        // could sit inside a field value.
        let found = lemmata_bib::manage::scan(&text)
            .into_iter()
            .next()
            .ok_or_else(|| "The entry couldn't be read back: it holds no entry.".to_string())?;
        let text = lemmata_bib::manage::rename_entry(&text, &found.key, found.line, &free)
            .map_err(|e| format!("The entry couldn't be read back: {e}"))?;
        lemmata_bib::parse_bib(&text)
            .map_err(|e| format!("The entry couldn't be read back: {e}"))?;
        append_and_record(self, &p, &p.root.join(&norm_file), &text)?;
        Ok(Added {
            key: free,
            file: norm_file,
        })
    }

    /// The repository's CITATION.cff, if it has one. Goes online only on the user's click.
    pub async fn bib_cff(
        &self,
        repo: String,
        git_ref: String,
    ) -> CmdResult<Option<lemmata_bib::manual::Cff>> {
        lemmata_bib::manual::fetch_cff(&repo, &git_ref)
            .await
            .map_err(crate::err)
    }

    /// A web page's title and author. Goes online only on the user's click.
    pub async fn bib_page(&self, url: String) -> CmdResult<(String, String)> {
        lemmata_bib::manual::fetch_page(&url)
            .await
            .map_err(crate::err)
    }
}

#[derive(Serialize)]
pub struct Added {
    pub key: String,
    pub file: String,
}

/// Result of [`Shell::bib_merge_duplicates`] (`OV-2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeResult {
    /// Project-relative paths of all `.tex` and `.bib` files modified (for UI reload).
    pub changed_files: Vec<String>,
    /// Number of `\cite*` occurrences rewritten across `.tex` files.
    pub rewritten_citations: usize,
    /// Number of discarded `.bib` entries removed.
    pub removed_entries: usize,
}

/// Entry count threshold above which [`ZoteroSyncResult::large_warning`] is set (`OV-1`).
pub const ZOTERO_LARGE_THRESHOLD: usize = 1000;

/// Result of [`Shell::zotero_sync_collection`] (`OV-1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZoteroSyncResult {
    /// Number of entries in the exported Zotero collection.
    pub entry_count: usize,
    /// `true` if `zotero.bib` was created or updated (SHA-256 differed from disk).
    pub changed: bool,
    /// `true` when `entry_count > 1000`.
    pub large_warning: bool,
    /// Whether the document already loads `zotero.bib`.
    pub linked: bool,
}

const ZOTERO_HEADER: &str = "% Exported from Zotero by Lemmata. Changes here are overwritten on the next sync;\n% edit the references in Zotero instead.\n\n";

/// Verifies the open project has not been switched or closed across an `.await` (`BUG-128`).
fn ensure_same_project(state: &Shell, generation: u64, root: &Path) -> CmdResult<()> {
    let still_open = state
        .project
        .lock_safe()
        .as_ref()
        .is_some_and(|cur| cur.root == root);
    if state.current_project() != generation || !still_open {
        return Err("The project changed before the bibliography could be saved.".into());
    }
    Ok(())
}

/// Records an atomic write in `Shell::written` (suppressing spurious file-watcher reload events)
/// and invalidates any cached `.bib` entries for the written path (`BUG-128`).
fn record_written(state: &Shell, requested: &Path, committed: &Path, bytes: &[u8]) {
    let hash = crate::files::hash_bytes(bytes);
    {
        let mut written = state.written.lock_safe();
        written.insert(committed.to_path_buf(), hash);
        if committed != requested {
            written.insert(requested.to_path_buf(), hash);
        }
    }
    let mut cache = state.bib_cache.lock_safe();
    cache.remove(committed);
    cache.remove(requested);
}

/// Atomically writes `bytes` to `path` after verifying `may_write`, updating `self.written`
/// and invalidating `self.bib_cache` (`BUG-128`).
fn write_and_record(
    state: &Shell,
    p: &lemmata_project::Project,
    path: &Path,
    bytes: &[u8],
) -> CmdResult<()> {
    writable(p, path)?;
    // The files may change: no cached tree may outlive this (`F6`).
    lemmata_project::invalidate_tree(&p.root);
    let committed = lemmata_env::fs::write_atomic(path, bytes).map_err(crate::err)?;
    record_written(state, path, &committed, bytes);
    Ok(())
}

/// Atomically appends a BibTeX entry block to `path`, updating `self.written` and `self.bib_cache`.
fn append_and_record(
    state: &Shell,
    p: &lemmata_project::Project,
    path: &Path,
    entry: &str,
) -> CmdResult<()> {
    writable(p, path)?;
    let mut bytes = match lemmata_env::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(crate::err(e)),
    };
    let sep: &[u8] = match bytes.as_slice() {
        [] => b"",
        [.., b'\n', b'\n'] => b"",
        [.., b'\n'] => b"\n",
        _ => b"\n\n",
    };
    bytes.extend_from_slice(sep);
    bytes.extend_from_slice(entry.trim_end().as_bytes());
    bytes.push(b'\n');
    write_and_record(state, p, path, &bytes)
}

/// Validates and normalizes a project-relative `.bib` path (forward slashes, no `./`).
fn normalize_bib_rel(file: &str) -> CmdResult<String> {
    if !file.ends_with(".bib") {
        return Err("Choose a .bib file inside the project.".into());
    }
    let rel = crate::files::safe_rel(file)
        .map_err(|_| "Choose a .bib file inside the project.".to_string())?;
    Ok(rel_string(&rel))
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

impl Shell {
    /// Looks up a DOI or arXiv ID on doi.org and appends it to `file` (a .bib
    /// file in the project; created if missing). Network access happens only
    /// here, when the user asks for it.
    pub async fn bib_add_reference(&self, id: String, file: String) -> CmdResult<Added> {
        let generation = self.current_project();
        let p = project(self)?;
        let norm_file = normalize_bib_rel(&file)?;
        let path = p.root.join(&norm_file);
        writable(&p, &path)?;
        let doi = lemmata_bib::to_doi(&id).ok_or("That doesn't look like a DOI or an arXiv ID.")?;
        // Already in the library: cite that entry rather than add a second copy.
        let lib =
            lemmata_bib::manage::library(&p.root, p.trusted, &lemmata_bib::bib_files(&p), &[]);
        if let Some(e) = lib.with_doi(&doi) {
            return Ok(Added {
                key: e.entry.key.clone(),
                file: e.entry.file.clone(),
            });
        }
        let bibtex = lemmata_bib::fetch_bibtex(&doi).await.map_err(crate::err)?;
        ensure_same_project(self, generation, &p.root)?;
        let existing: Vec<String> = lib.entries.into_iter().map(|e| e.entry.key).collect();
        let (key, text) = lemmata_bib::prepare_entry(&bibtex, &existing).map_err(crate::err)?;
        append_and_record(self, &p, &path, &text)?;
        Ok(Added {
            key,
            file: norm_file,
        })
    }

    /// Appends the BibTeX the user pasted to `file`, as `bib_add_reference` does a looked-up
    /// one: keys made unique, an entry whose DOI the library has already not added again.
    pub fn bib_add_bibtex(&self, text: String, file: String) -> CmdResult<Vec<Added>> {
        let p = project(self)?;
        let norm_file = normalize_bib_rel(&file)?;
        let lib =
            lemmata_bib::manage::library(&p.root, p.trusted, &lemmata_bib::bib_files(&p), &[]);
        let known: Vec<(String, String)> = lib
            .entries
            .into_iter()
            .map(|e| (e.entry.key, e.doi))
            .collect();
        let prepared = lemmata_bib::prepare_pasted(&text, &known).map_err(crate::err)?;
        let new: Vec<&str> = prepared.iter().filter_map(|(_, t)| t.as_deref()).collect();
        if !new.is_empty() {
            let path = p.root.join(&norm_file);
            append_and_record(self, &p, &path, &new.join("\n\n"))?;
        }
        Ok(prepared
            .into_iter()
            .map(|(key, _)| Added {
                key,
                file: norm_file.clone(),
            })
            .collect())
    }

    /// Searches Crossref by title, author or keywords. The query leaves the
    /// computer only here, when the user clicks "Search online".
    pub async fn bib_search_online(
        &self,
        query: String,
    ) -> CmdResult<Vec<lemmata_bib::search::Hit>> {
        lemmata_bib::search::search_online(&query)
            .await
            .map_err(crate::err)
    }

    /// Every entry with its place in the file, duplicates, and which keys are
    /// cited or missing, for the bibliography manager.
    pub fn bib_library(&self) -> CmdResult<lemmata_bib::manage::Library> {
        let p = project(self)?;
        let files = lemmata_bib::bib_files(&p);
        Ok(lemmata_bib::manage::library(
            &p.root,
            p.trusted,
            &files,
            &lemmata_bib::cited_keys(&p),
        ))
    }
}

/// Reads `file` (a .bib file in the project), applies `edit` and writes it
/// back atomically. Returns the changed paths for the app to reload.
fn edit_bib(
    state: &Shell,
    file: &str,
    edit: impl FnOnce(&str) -> Result<String, lemmata_bib::Error>,
) -> CmdResult<Vec<String>> {
    let p = project(state)?;
    let norm_file = normalize_bib_rel(file)?;
    let path = p.root.join(&norm_file);
    writable(&p, &path)?;
    let text = edit(&lemmata_env::fs::read_text(&path).map_err(crate::err)?).map_err(crate::err)?;
    let bytes = lemmata_env::fs::encode_like_disk(&path, &text).map_err(crate::err)?;
    write_and_record(state, &p, &path, &bytes)?;
    Ok(vec![norm_file])
}

impl Shell {
    /// Deletes the entry `key` that starts on `line` of `file`; the rest of the
    /// file stays as it was.
    pub fn bib_remove_entry(
        &self,
        file: String,
        key: String,
        line: usize,
    ) -> CmdResult<Vec<String>> {
        edit_bib(self, &file, |src| {
            lemmata_bib::manage::remove_entry(src, &key, line)
        })
    }

    /// Bulk-removes multiple bibliography entries `(file, key, line)` grouped by `.bib` file in
    /// descending byte-offset order (`OV-2`). All affected files are staged before any is
    /// committed. Returns the total number of entries removed.
    pub fn bib_remove_entries(&self, targets: Vec<(String, String, usize)>) -> CmdResult<usize> {
        if targets.is_empty() {
            return Ok(0);
        }
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let mut by_file: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new();
        for (file, key, line) in &targets {
            let norm = normalize_bib_rel(file)?;
            by_file.entry(norm).or_default().push((key.clone(), *line));
        }
        let mut staged = Vec::with_capacity(by_file.len());
        for (rel, entries) in &by_file {
            let path = p.root.join(rel);
            writable(&p, &path)?;
            let src = lemmata_env::fs::read_text(&path).map_err(crate::err)?;
            let refs: Vec<(&str, usize)> = entries.iter().map(|(k, l)| (k.as_str(), *l)).collect();
            let updated = lemmata_bib::manage::remove_entries(&src, &refs).map_err(crate::err)?;
            let bytes = lemmata_env::fs::encode_like_disk(&path, &updated).map_err(crate::err)?;
            let s = lemmata_env::fs::stage(&path, &bytes).map_err(crate::err)?;
            staged.push((path, s, bytes));
        }
        for (path, s, bytes) in staged {
            let committed = s.commit().map_err(crate::err)?;
            record_written(self, &path, &committed, &bytes);
        }
        Ok(targets.len())
    }

    /// Merges missing fields (case-insensitive) from `discarded` entries `(file, key, line)` into
    /// `(kept_file, kept_key, kept_line)`, rewrites all `\cite*` keys across `.tex` files to
    /// `kept_key`, and deletes the discarded `.bib` entries (`OV-2`).
    ///
    /// Aborts without mutating any `.bib` file if any `.tex` rewrite or commit fails.
    pub fn bib_merge_duplicates(
        &self,
        kept_file: String,
        kept_key: String,
        kept_line: usize,
        discarded: Vec<(String, String, usize)>,
    ) -> CmdResult<MergeResult> {
        self.bib_merge_duplicates_with(kept_file, kept_key, kept_line, discarded, |_, _| Ok(()))
    }

    fn bib_merge_duplicates_with(
        &self,
        kept_file: String,
        kept_key: String,
        kept_line: usize,
        discarded: Vec<(String, String, usize)>,
        mut before_tex_commit: impl FnMut(&str, &Path) -> CmdResult<()>,
    ) -> CmdResult<MergeResult> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let kept_rel = normalize_bib_rel(&kept_file)?;
        if discarded.is_empty() {
            return Ok(MergeResult {
                changed_files: Vec::new(),
                rewritten_citations: 0,
                removed_entries: 0,
            });
        }
        if !lemmata_bib::manage::valid_key(&kept_key) {
            return Err("The kept citation key is not valid.".into());
        }

        let mut norm_discarded = Vec::with_capacity(discarded.len());
        let mut bib_files_needed = BTreeMap::<String, String>::new();
        for (file, key, line) in discarded {
            let rel = normalize_bib_rel(&file)?;
            if rel == kept_rel && key == kept_key && line == kept_line {
                return Err("Cannot discard the kept entry itself.".into());
            }
            norm_discarded.push((rel, key, line));
        }

        // Read and check writability of every involved `.bib` file before touching disk.
        let kept_path = p.root.join(&kept_rel);
        writable(&p, &kept_path)?;
        bib_files_needed.insert(
            kept_rel.clone(),
            lemmata_env::fs::read_text(&kept_path).map_err(crate::err)?,
        );
        for (rel, _, _) in &norm_discarded {
            if !bib_files_needed.contains_key(rel) {
                let path = p.root.join(rel);
                writable(&p, &path)?;
                bib_files_needed.insert(
                    rel.clone(),
                    lemmata_env::fs::read_text(&path).map_err(crate::err)?,
                );
            }
        }

        // Partition discarded entries into same-file and other-file groups.
        let mut same_file_discarded: Vec<(&str, usize)> = Vec::new();
        let mut other_file_discarded: Vec<(&str, &str, usize)> = Vec::new();
        let mut other_files_grouped: BTreeMap<&str, Vec<(&str, usize)>> = BTreeMap::new();
        for (rel, key, line) in &norm_discarded {
            if rel == &kept_rel {
                same_file_discarded.push((key.as_str(), *line));
            } else {
                let src = bib_files_needed[rel].as_str();
                other_file_discarded.push((src, key.as_str(), *line));
                other_files_grouped
                    .entry(rel.as_str())
                    .or_default()
                    .push((key.as_str(), *line));
            }
        }

        // Compute every `.bib` transformation in memory first so stale/malformed entries fail early.
        let mut bib_updates: Vec<(String, PathBuf, Vec<u8>)> = Vec::new();
        let kept_updated = lemmata_bib::manage::merge_entry_fields_and_remove(
            &bib_files_needed[&kept_rel],
            &kept_key,
            kept_line,
            &same_file_discarded,
            &other_file_discarded,
        )
        .map_err(crate::err)?;
        let kept_bytes =
            lemmata_env::fs::encode_like_disk(&kept_path, &kept_updated).map_err(crate::err)?;
        bib_updates.push((kept_rel.clone(), kept_path, kept_bytes));

        for (rel, entries) in other_files_grouped {
            let path = p.root.join(rel);
            let updated = lemmata_bib::manage::remove_entries(&bib_files_needed[rel], &entries)
                .map_err(crate::err)?;
            let bytes = lemmata_env::fs::encode_like_disk(&path, &updated).map_err(crate::err)?;
            bib_updates.push((rel.to_string(), path, bytes));
        }

        // Collect unique discarded citation keys that differ from `kept_key`.
        let mut keys_to_rewrite = Vec::new();
        let mut seen_keys = HashSet::new();
        for (_, key, _) in &norm_discarded {
            if key != &kept_key && seen_keys.insert(key.clone()) {
                keys_to_rewrite.push(key.clone());
            }
        }

        // Compute `.tex` citation rewrites in memory and verify writability before staging.
        let mut tex_updates: Vec<(String, PathBuf, Vec<u8>)> = Vec::new();
        let mut rewritten_citations = 0usize;
        if !keys_to_rewrite.is_empty() {
            for rel in crate::files::text_files(&p)
                .into_iter()
                .filter(|f| f.ends_with(".tex"))
            {
                let abs = p.root.join(&rel);
                if !lemmata_env::fs::may_read(&p.root, p.trusted, &abs) || !abs.is_file() {
                    continue;
                }
                let text = lemmata_env::fs::read_text(&abs)
                    .map_err(|e| format!("Could not read {rel}: {e}"))?;
                let mut current = text;
                let mut file_rewrites = 0usize;
                for old_key in &keys_to_rewrite {
                    let (next, n) = lemmata_project::symbols::rename_in_text(
                        &rel,
                        &current,
                        false,
                        lemmata_project::symbols::Kind::Cite,
                        old_key,
                        &kept_key,
                    );
                    if n > 0 {
                        current = next;
                        file_rewrites += n;
                    }
                }
                if file_rewrites > 0 {
                    writable(&p, &abs)?;
                    let bytes = lemmata_env::fs::encode_like_disk(&abs, &current)
                        .map_err(|e| format!("Could not save {rel}: {e}"))?;
                    tex_updates.push((rel, abs, bytes));
                    rewritten_citations += file_rewrites;
                }
            }
        }

        // Stage all `.tex` files first, then all `.bib` files; any failure aborts cleanly.
        let mut staged_tex = Vec::with_capacity(tex_updates.len());
        for (rel, path, bytes) in tex_updates {
            let s = lemmata_env::fs::stage(&path, &bytes)
                .map_err(|e| format!("Could not save {rel}: {e}"))?;
            staged_tex.push((rel, path, s, bytes));
        }
        let mut staged_bib = Vec::with_capacity(bib_updates.len());
        for (rel, path, bytes) in bib_updates {
            let s = lemmata_env::fs::stage(&path, &bytes)
                .map_err(|e| format!("Could not save {rel}: {e}"))?;
            staged_bib.push((rel, path, s, bytes));
        }

        // Commit `.tex` rewrites FIRST; if any fails, staged `.bib` files drop without touching `.bib`.
        let mut changed_files = Vec::with_capacity(staged_tex.len() + staged_bib.len());
        for (rel, path, s, bytes) in staged_tex {
            before_tex_commit(&rel, &path)?;
            let committed = s
                .commit()
                .map_err(|e| format!("Could not save {rel}: {e}"))?;
            record_written(self, &path, &committed, &bytes);
            changed_files.push(rel);
        }
        for (rel, path, s, bytes) in staged_bib {
            let committed = s
                .commit()
                .map_err(|e| format!("Could not save {rel}: {e}"))?;
            record_written(self, &path, &committed, &bytes);
            changed_files.push(rel);
        }
        changed_files.sort();
        changed_files.dedup();

        Ok(MergeResult {
            changed_files,
            rewritten_citations,
            removed_entries: norm_discarded.len(),
        })
    }

    /// Gives the entry `key` at `line` of `file` a new key. Citations in the
    /// .tex files are not touched: this is for fixing a key that two entries share.
    pub fn bib_rename_key(
        &self,
        file: String,
        key: String,
        line: usize,
        new_key: String,
    ) -> CmdResult<Vec<String>> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let taken = lemmata_bib::entries(&p.root, p.trusted, &lemmata_bib::bib_files(&p))
            .into_iter()
            .any(|e| e.key.eq_ignore_ascii_case(&new_key));
        if taken {
            return Err("Another entry already uses that key.".into());
        }
        edit_bib(self, &file, |src| {
            lemmata_bib::manage::rename_entry(src, &key, line, &new_key)
        })
    }

    pub async fn zotero_status(&self) -> lemmata_bib::zotero::Status {
        lemmata_bib::zotero::status().await
    }

    /// Opens Zotero's own citation picker; returns the chosen keys.
    pub async fn zotero_pick(&self) -> CmdResult<Vec<String>> {
        lemmata_bib::zotero::pick().await.map_err(crate::err)
    }

    /// Lists Zotero collections via Better BibTeX (`OV-1`).
    pub async fn zotero_collections(
        &self,
    ) -> CmdResult<Vec<lemmata_bib::zotero::ZoteroCollection>> {
        lemmata_bib::zotero::collections().await.map_err(crate::err)
    }
}

#[derive(Serialize)]
pub struct ZoteroSync {
    /// Entries written to zotero.bib.
    pub written: usize,
    /// Cited keys neither in the project's other .bib files nor in Zotero.
    pub missing: Vec<String>,
    /// Whether the document already loads zotero.bib.
    pub linked: bool,
}

pub const ZOTERO_BIB: &str = "zotero.bib";

impl Shell {
    /// Writes zotero.bib with every key the document cites that isn't already
    /// in another .bib file of the project, exported from Zotero.
    pub async fn zotero_sync(&self) -> CmdResult<ZoteroSync> {
        let generation = self.current_project();
        let p = project(self)?;
        let dest = p.root.join(ZOTERO_BIB);
        writable(&p, &dest)?;
        let files = lemmata_bib::bib_files(&p);
        let others: Vec<String> = files
            .iter()
            .filter(|f| f.as_str() != ZOTERO_BIB)
            .cloned()
            .collect();
        let known: HashSet<String> = lemmata_bib::entries(&p.root, p.trusted, &others)
            .into_iter()
            .map(|e| e.key.to_ascii_lowercase())
            .collect();
        let wanted: Vec<String> = lemmata_bib::cited_keys(&p)
            .into_iter()
            .filter(|k| k != "*" && !known.contains(&k.to_ascii_lowercase()))
            .collect();
        let (text, missing) = if wanted.is_empty() {
            (String::new(), Vec::new())
        } else {
            let bib = match lemmata_project::detect_bib_style(&p) {
                lemmata_project::BibStyle::Biblatex => lemmata_project::Bib::Biber,
                lemmata_project::BibStyle::Bibtex => lemmata_project::Bib::Bibtex,
            };
            lemmata_bib::zotero::export_for(&wanted, bib)
                .await
                .map_err(crate::err)?
        };
        // Re-check project identity after network `.await` so stale switches never write (`BUG-128`).
        ensure_same_project(self, generation, &p.root)?;
        // Not one key came back: more likely a Zotero problem than a document citing nothing it
        // has. zotero.bib stays as it was.
        if !wanted.is_empty() && missing.len() == wanted.len() {
            return Err(format!(
                "Zotero knows none of the {} cited keys, so zotero.bib was left as it is. Check that Better BibTeX's citation keys match the document.",
                wanted.len()
            ));
        }
        let content = format!("{ZOTERO_HEADER}{}", text.trim_start());
        write_and_record(self, &p, &dest, content.as_bytes())?;
        Ok(ZoteroSync {
            written: wanted.len() - missing.len(),
            missing,
            linked: lemmata_bib::bib_files(&p).iter().any(|f| f == ZOTERO_BIB),
        })
    }

    /// Exports an entire Zotero collection to `zotero.bib`, resolving `Bib::Auto` via
    /// [`lemmata_project::detect_bib_style`], comparing SHA-256 before rewriting, warning above
    /// 1,000 entries, and checking `current_project()` after `.await` (`OV-1`, `BUG-128`).
    pub async fn zotero_sync_collection(
        &self,
        library_id: u64,
        collection_key: String,
    ) -> CmdResult<ZoteroSyncResult> {
        let generation = self.current_project();
        let p = project(self)?;
        let dest = p.root.join(ZOTERO_BIB);
        writable(&p, &dest)?;
        let style = lemmata_project::detect_bib_style(&p);
        let exported = lemmata_bib::zotero::export_collection(library_id, &collection_key, style)
            .await
            .map_err(crate::err)?;
        self.finish_zotero_collection_sync(generation, &p, &exported)
    }

    fn finish_zotero_collection_sync(
        &self,
        generation: u64,
        p: &lemmata_project::Project,
        exported: &str,
    ) -> CmdResult<ZoteroSyncResult> {
        ensure_same_project(self, generation, &p.root)?;
        let dest = p.root.join(ZOTERO_BIB);
        writable(p, &dest)?;
        let content = format!("{ZOTERO_HEADER}{}", exported.trim_start());
        let entry_count = lemmata_bib::manage::scan(&content).len();
        let new_hash = sha256_bytes(content.as_bytes());
        let existing_hash = lemmata_env::fs::read(&dest).ok().map(|b| sha256_bytes(&b));
        let changed = existing_hash != Some(new_hash);
        if changed {
            write_and_record(self, p, &dest, content.as_bytes())?;
        }
        let linked = lemmata_bib::bib_files(p).iter().any(|f| f == ZOTERO_BIB);
        Ok(ZoteroSyncResult {
            entry_count,
            changed,
            large_warning: entry_count > ZOTERO_LARGE_THRESHOLD,
            linked,
        })
    }

    /// Adds `\addbibresource{zotero.bib}` (biblatex) or extends `\bibliography{}`.
    pub fn zotero_link(&self) -> CmdResult<()> {
        let p = project(self)?;
        let main = p.main_abs();
        if !lemmata_env::fs::may_read(&p.root, p.trusted, &main) {
            return Err(format!(
                "{} links to a file outside the project, and Lemmata reads outside the project only when trusted.",
                p.main.display()
            ));
        }
        let text = lemmata_env::fs::read_text(&main).map_err(crate::err)?;
        // The bibliography may be declared in a file the main one includes.
        let others = crate::files::text_files(&p)
            .into_iter()
            .filter(|f| f.ends_with(".tex"))
            .map(|f| p.root.join(f))
            .filter(|f| *f != main);
        let mut first_error = None;
        for (file, text) in std::iter::once((main.clone(), text)).chain(others.filter_map(|f| {
            lemmata_env::fs::may_read(&p.root, p.trusted, &f)
                .then(|| lemmata_env::fs::read_text(&f).ok().map(|t| (f, t)))
                .flatten()
        })) {
            match link_zotero(&text) {
                Ok(new) => {
                    writable(&p, &file)?;
                    let bytes =
                        lemmata_env::fs::encode_like_disk(&file, &new).map_err(crate::err)?;
                    return write_and_record(self, &p, &file, &bytes);
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        Err(first_error.unwrap_or_default())
    }
}

/// A link out of the project is written through only in a trusted one.
fn writable(p: &lemmata_project::Project, path: &std::path::Path) -> CmdResult<()> {
    crate::files::refuse_lossy(&p.root, path)?;
    lemmata_env::fs::may_write(&p.root, p.trusted, path).map_err(|e| format!("{e}."))
}

/// The first `command` not in a `%` comment.
fn find_live(text: &str, command: &str) -> Option<usize> {
    text.match_indices(command).map(|(i, _)| i).find(|&i| {
        let line = &text[text[..i].rfind('\n').map_or(0, |n| n + 1)..i];
        let bytes = line.as_bytes();
        !line.char_indices().any(|(k, c)| {
            c == '%' && bytes[..k].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 0
        })
    })
}

/// `text` loading zotero.bib too.
fn link_zotero(text: &str) -> CmdResult<String> {
    if let Some(pos) = find_live(text, "\\bibliography{") {
        let close = text[pos..].find('}').ok_or("Unclosed \\bibliography{.")? + pos;
        let inner = &text[pos + "\\bibliography{".len()..close];
        if inner.trim().is_empty() {
            Ok(format!(
                "{}zotero{}",
                &text[..pos + "\\bibliography{".len()],
                &text[close..]
            ))
        } else {
            Ok(format!("{},zotero{}", &text[..close], &text[close..]))
        }
    } else if let Some(pos) = find_live(text, "\\addbibresource") {
        let line_end = text[pos..].find('\n').map_or(text.len(), |e| pos + e);
        Ok(format!(
            "{}\n\\addbibresource{{{ZOTERO_BIB}}}{}",
            &text[..line_end],
            &text[line_end..]
        ))
    } else {
        Err("The document has no bibliography yet. Add \\addbibresource{zotero.bib} (biblatex) or \\bibliography{zotero} yourself.".into())
    }
}

#[cfg(test)]
mod link_tests {
    use super::link_zotero;

    #[test]
    fn links_the_live_bibliography_not_a_commented_one() {
        let t = "% \\bibliography{old}\n\\bibliography{refs}\n";
        assert_eq!(
            link_zotero(t).unwrap(),
            "% \\bibliography{old}\n\\bibliography{refs,zotero}\n"
        );
        let t = "\\addbibresource{refs.bib}\nText";
        assert_eq!(
            link_zotero(t).unwrap(),
            "\\addbibresource{refs.bib}\n\\addbibresource{zotero.bib}\nText"
        );
        assert!(link_zotero("% \\addbibresource{x.bib}").is_err());
        // BUG-047: `\\` before `%` starts a real comment, so `\bibliography{old}` is commented.
        let t = "line1\\\\% \\bibliography{old}\n\\bibliography{refs}\n";
        assert_eq!(
            link_zotero(t).unwrap(),
            "line1\\\\% \\bibliography{old}\n\\bibliography{refs,zotero}\n"
        );
    }
}

#[cfg(test)]
mod zotero_link_in_an_included_file_tests {
    #[test]
    fn the_bibliography_can_be_declared_in_an_included_file() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path().join("p");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\\input{pre}\n",
        )
        .unwrap();
        std::fs::write(root.join("pre.tex"), "\\addbibresource{refs.bib}\n").unwrap();
        let dirs = crate::Dirs {
            resources: d.path().into(),
            data: d.path().into(),
            cache: d.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();
        shell.zotero_link().unwrap();
        let pre = std::fs::read_to_string(root.join("pre.tex")).unwrap();
        assert!(pre.contains("\\addbibresource{zotero.bib}"), "{pre}");
    }
}

#[cfg(test)]
mod phase4_tests {
    use super::*;
    use crate::LockSafe;

    fn test_shell(dir: &Path) -> Shell {
        let dirs = crate::Dirs {
            resources: dir.into(),
            data: dir.into(),
            cache: dir.into(),
            home: None,
        };
        Shell::new(dirs, std::sync::Arc::new(|_| {}))
    }

    #[test]
    fn bib_remove_entries_groups_by_file_descending_and_records_written() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\bibliography{a,b}\n\\begin{document}\\cite{keep1}\\end{document}\n",
        )
        .unwrap();
        // Compact entries on the same line test descending byte-offset removal.
        std::fs::write(
            root.join("a.bib"),
            "@article{drop1, title={One}} @article{keep1, title={Keep}} @article{drop2, title={Two}}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("b.bib"),
            "@book{drop3,\n  title = {Three}\n}\n\n@book{keep2,\n  title = {Keep Two}\n}\n",
        )
        .unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();

        let removed = shell
            .bib_remove_entries(vec![
                ("a.bib".into(), "drop1".into(), 1),
                ("a.bib".into(), "drop2".into(), 1),
                ("b.bib".into(), "drop3".into(), 1),
            ])
            .unwrap();
        assert_eq!(removed, 3);

        let a = std::fs::read_to_string(root.join("a.bib")).unwrap();
        assert!(!a.contains("drop1") && !a.contains("drop2"), "{a}");
        assert!(a.contains("keep1"), "{a}");

        let b = std::fs::read_to_string(root.join("b.bib")).unwrap();
        assert!(!b.contains("drop3") && b.contains("keep2"), "{b}");

        // BUG-128: `self.written` records hashes for both modified `.bib` files.
        let written = shell.written.lock_safe();
        assert_eq!(
            written.get(&root.join("a.bib")).copied(),
            Some(crate::files::hash_bytes(a.as_bytes()))
        );
        assert_eq!(
            written.get(&root.join("b.bib")).copied(),
            Some(crate::files::hash_bytes(b.as_bytes()))
        );
    }

    #[test]
    fn bib_merge_duplicates_merges_fields_rewrites_cites_and_aborts_on_tex_failure() {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\addbibresource{extra.bib}\n\\begin{document}\nSee \\cite{dup_same} and \\parencite[p.~2]{dup_other, kept}.\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("chapters/ch1.tex"),
            "Also \\textcite{dup_other}.\n",
        )
        .unwrap();
        let refs_orig = "@article{kept,\n  title = {Original Title},\n  year = {2024}\n}\n\n@article{dup_same,\n  TITLE = {Ignored Case Dup},\n  doi = {10.1000/test}\n}\n";
        let extra_orig =
            "@article{dup_other,\n  author = {Ada Lovelace},\n  journal = {Computing}\n}\n";
        std::fs::write(root.join("refs.bib"), refs_orig).unwrap();
        std::fs::write(root.join("extra.bib"), extra_orig).unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();

        // Failure while committing `.tex` MUST abort BEFORE mutating any `.bib` file.
        let err = shell
            .bib_merge_duplicates_with(
                "refs.bib".into(),
                "kept".into(),
                1,
                vec![
                    ("refs.bib".into(), "dup_same".into(), 6),
                    ("extra.bib".into(), "dup_other".into(), 1),
                ],
                |rel, _| Err(format!("simulated tex commit failure on {rel}")),
            )
            .unwrap_err();
        assert!(err.contains("simulated tex commit failure"), "{err}");
        assert_eq!(
            std::fs::read_to_string(root.join("refs.bib")).unwrap(),
            refs_orig
        );
        assert_eq!(
            std::fs::read_to_string(root.join("extra.bib")).unwrap(),
            extra_orig
        );

        // Successful merge copies missing fields (case-insensitive), rewrites `.tex` citations,
        // removes both discarded entries, and records every modified file in `self.written`.
        let res = shell
            .bib_merge_duplicates(
                "refs.bib".into(),
                "kept".into(),
                1,
                vec![
                    ("refs.bib".into(), "dup_same".into(), 6),
                    ("extra.bib".into(), "dup_other".into(), 1),
                ],
            )
            .unwrap();
        assert_eq!(res.rewritten_citations, 3);
        assert_eq!(res.removed_entries, 2);
        assert_eq!(
            res.changed_files,
            vec!["chapters/ch1.tex", "extra.bib", "main.tex", "refs.bib"]
        );

        let refs_after = std::fs::read_to_string(root.join("refs.bib")).unwrap();
        assert!(refs_after.contains("Original Title"), "{refs_after}");
        assert!(!refs_after.contains("Ignored Case Dup"), "{refs_after}");
        assert!(refs_after.contains("doi = {10.1000/test}"), "{refs_after}");
        assert!(
            refs_after.contains("author = {Ada Lovelace}"),
            "{refs_after}"
        );
        assert!(refs_after.contains("journal = {Computing}"), "{refs_after}");
        assert!(!refs_after.contains("dup_same"), "{refs_after}");

        let extra_after = std::fs::read_to_string(root.join("extra.bib")).unwrap();
        assert!(!extra_after.contains("dup_other"), "{extra_after}");

        let main_after = std::fs::read_to_string(root.join("main.tex")).unwrap();
        assert!(main_after.contains("\\cite{kept}"), "{main_after}");
        assert!(
            main_after.contains("\\parencite[p.~2]{kept, kept}"),
            "{main_after}"
        );
        let ch1_after = std::fs::read_to_string(root.join("chapters/ch1.tex")).unwrap();
        assert!(ch1_after.contains("\\textcite{kept}"), "{ch1_after}");

        // BUG-128: every modified file is recorded in `self.written`.
        let written = shell.written.lock_safe();
        assert!(written.contains_key(&root.join("refs.bib")));
        assert!(written.contains_key(&root.join("extra.bib")));
        assert!(written.contains_key(&root.join("main.tex")));
        assert!(written.contains_key(&root.join("chapters/ch1.tex")));
    }

    #[test]
    fn zotero_collection_sync_sha256_large_warning_and_bug_128_project_switch() {
        let d = crate::test_support::tempdir().unwrap();
        let proj_a = d.path().join("proj-a");
        let proj_b = d.path().join("proj-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();
        std::fs::write(
            proj_a.join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{zotero.bib}\n\\begin{document}\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            proj_b.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\\end{document}\n",
        )
        .unwrap();

        let data = crate::test_support::tempdir().unwrap();
        let shell = test_shell(data.path());
        shell
            .open_project(1, proj_a.to_string_lossy().into_owned(), true)
            .unwrap();
        let p_a = project(&shell).unwrap();

        // First sync writes `zotero.bib`, records `self.written`, and reports `changed = true`.
        let bib_small = "@article{k1, title={First}}\n@article{k2, title={Second}}\n";
        let first = shell
            .finish_zotero_collection_sync(1, &p_a, bib_small)
            .unwrap();
        assert_eq!(
            first,
            ZoteroSyncResult {
                entry_count: 2,
                changed: true,
                large_warning: false,
                linked: true,
            }
        );
        let zotero_path = p_a.root.join(ZOTERO_BIB);
        let bytes = std::fs::read(&zotero_path).unwrap();
        assert_eq!(
            shell.written.lock_safe().get(&zotero_path).copied(),
            Some(crate::files::hash_bytes(&bytes))
        );

        // Identical export skips rewriting (`changed == false`).
        let second = shell
            .finish_zotero_collection_sync(1, &p_a, bib_small)
            .unwrap();
        assert_eq!(second.entry_count, 2);
        assert!(!second.changed);
        assert!(!second.large_warning);

        // > 1,000 entries sets `large_warning = true`.
        let mut bib_large = String::new();
        for i in 0..1001 {
            bib_large.push_str(&format!("@misc{{k{i}, title={{T{i}}}}}\n"));
        }
        let large = shell
            .finish_zotero_collection_sync(1, &p_a, &bib_large)
            .unwrap();
        assert_eq!(large.entry_count, 1001);
        assert!(large.changed);
        assert!(large.large_warning);

        // BUG-128: switching to project B invalidates generation 1 so a late finish refuses to write.
        shell
            .open_project(2, proj_b.to_string_lossy().into_owned(), true)
            .unwrap();
        let stale = shell.finish_zotero_collection_sync(1, &p_a, "@misc{late, title={Late}}\n");
        assert!(stale.is_err());
        assert!(
            !std::fs::read_to_string(&zotero_path)
                .unwrap()
                .contains("late"),
            "stale sync must never write into previous project"
        );
        assert!(!proj_b.join(ZOTERO_BIB).exists());
    }
}

#[cfg(test)]
mod first_citation_tests {
    use super::*;

    fn opened(main: &str) -> (crate::test_support::TempDir, std::path::PathBuf, Shell) {
        let d = crate::test_support::tempdir().unwrap();
        let root = lemmata_project::canonical(d.path()).unwrap();
        std::fs::write(root.join("main.tex"), main).unwrap();
        let dirs = crate::Dirs {
            resources: d.path().into(),
            data: d.path().into(),
            cache: d.path().into(),
            home: None,
        };
        let shell = Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, root.to_string_lossy().into_owned(), true)
            .unwrap();
        (d, root, shell)
    }

    #[test]
    fn a_manual_entry_and_the_first_setup_give_a_working_bibliography() {
        let (_d, root, shell) = opened(
            "\\documentclass{article}\n\\usepackage{amsmath}\n\\begin{document}\nx\n\\end{document}\n",
        );
        // No bibliography yet: the plan says what setting up would add, for biblatex.
        let before = shell.bib_entries().unwrap();
        assert!(before.files.is_empty() && before.biblatex);
        assert_eq!(before.setup.len(), 3, "{:?}", before.setup);
        assert_eq!(before.main, "main.tex");

        let m = lemmata_bib::manual::Manual {
            authors: "anthropics".into(),
            title: "formal-math".into(),
            year: "2026".into(),
            url: "https://github.com/anthropics/formal-math".into(),
            ..Default::default()
        };
        let text = lemmata_bib::manual::entry(&m, "anthropics2026formal", true);
        let a = shell
            .bib_add_manual(
                text.clone(),
                "anthropics2026formal".into(),
                "refs.bib".into(),
            )
            .unwrap();
        assert_eq!(a.key, "anthropics2026formal");
        let bib = std::fs::read_to_string(root.join("refs.bib")).unwrap();
        assert!(
            bib.starts_with("@software{anthropics2026formal,"),
            "kept as written: {bib}"
        );

        let done = shell.bib_setup("refs.bib".into(), false).unwrap().unwrap();
        assert_eq!(done.main, "main.tex");
        let main = std::fs::read_to_string(root.join("main.tex")).unwrap();
        assert!(
            main.contains("\\addbibresource{refs.bib}") && main.contains("\\printbibliography")
        );
        // Now the document declares refs.bib: its entry is found and nothing is left to set up.
        let after = shell.bib_entries().unwrap();
        assert_eq!(after.files, ["refs.bib"]);
        assert_eq!(after.entries.len(), 1);
        assert!(after.setup.is_empty());
        assert!(shell.bib_setup("refs.bib".into(), false).unwrap().is_none());

        // The same key again gets the next free one, and a bad key is refused.
        let b = shell
            .bib_add_manual(text, "anthropics2026formal".into(), "refs.bib".into())
            .unwrap();
        assert_ne!(b.key, "anthropics2026formal");
        assert!(
            shell
                .bib_add_manual("@misc{a b,}".into(), "a b".into(), "refs.bib".into())
                .is_err()
        );
    }

    /// A hand-made entry's real key is renamed: `@misc{ key,` kept its key with a literal
    /// `{key,` replace, and a `{key,` inside a field value was the one touched (`F17`).
    #[test]
    fn a_manual_entry_renames_its_real_key_not_a_field_value() {
        let (_d, root, shell) =
            opened("\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n");
        // Takes `key`, so the next one must get a free variant of it.
        shell
            .bib_add_manual(
                "@misc{key,\n  title = {T},\n}\n".into(),
                "key".into(),
                "refs.bib".into(),
            )
            .unwrap();
        // Spaced key, now taken: it must still be renamed.
        let a = shell
            .bib_add_manual(
                "@misc{ key,\n  title = {U},\n}\n".into(),
                "key".into(),
                "refs.bib".into(),
            )
            .unwrap();
        assert_eq!(a.key, "keya");
        let bib = std::fs::read_to_string(root.join("refs.bib")).unwrap();
        assert!(bib.contains("keya,"), "the spaced key was renamed: {bib}");
        // A field value that looks like `{key,` is not the key.
        let b = shell
            .bib_add_manual(
                "@misc{other,\n  note = {key, not a key},\n}\n".into(),
                "other".into(),
                "refs.bib".into(),
            )
            .unwrap();
        assert_eq!(b.key, "other");
        let bib = std::fs::read_to_string(root.join("refs.bib")).unwrap();
        assert!(
            bib.contains("note = {key, not a key}"),
            "the field value was left alone: {bib}"
        );
    }

    #[test]
    fn tectonic_projects_are_set_up_for_bibtex() {
        let (_d, root, shell) =
            opened("\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n");
        std::fs::write(root.join("lemmata.toml"), "engine = \"tectonic\"\n").unwrap();
        shell
            .open_project(2, root.to_string_lossy().into_owned(), true)
            .unwrap();
        let plan = shell.bib_entries().unwrap();
        assert!(!plan.biblatex, "{:?}", plan.setup);
        assert!(plan.setup.iter().any(|l| l == "\\bibliography{refs}"));
    }
}
