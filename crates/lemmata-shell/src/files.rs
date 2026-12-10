//! Project file operations: search and replace, create, rename, move to
//! the trash, and a watcher for changes made outside Lemmata.

use crate::{CmdResult, LockSafe, Shell, err, project};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Files search and rename-reference updates look into: the text files the editor opens
/// (`isTextFile` in src/lib/treeModel.ts; files known by name, like Makefile, aren't searched).
const TEXT_EXTS: &[&str] = &[
    "tex", "bib", "sty", "cls", "bst", "txt", "md", "markdown", "toml", "tikz", "bbx", "cbx",
    "csv", "tsv", "json", "yaml", "yml", "xml", "ini", "cfg", "conf", "py", "r", "m", "jl", "sh",
    "lua",
];
/// Matching lines a project search lists, at most (plus the rest of its last file).
pub const MAX_MATCHES: usize = 2000;

/// A project-relative path that can't escape the project.
pub(crate) fn safe_rel(rel: &str) -> CmdResult<PathBuf> {
    safe_rel_os(Path::new(rel))
}

/// [`safe_rel`] for an exact OS path: same rule, and a non-UTF-8 name is fine.
pub(crate) fn safe_rel_os(rel: &Path) -> CmdResult<PathBuf> {
    lemmata_env::fs::inside_rel_os(rel).ok_or_else(|| {
        format!(
            "{} isn't a path inside the project.",
            lemmata_env::fs::display_escaped(rel)
        )
    })
}

/// [`safe_rel`] for a path that is about to be used under `root`: also refuses a name
/// that exists only in lossy form (a non-UTF-8 sibling that reads the same), so an
/// operation can never land on the file the UI showed as `rel` (F10).
pub(crate) fn safe_project_rel(root: &Path, rel: &str) -> CmdResult<PathBuf> {
    safe_project_rel_os(root, Path::new(rel))
}

/// [`safe_project_rel`] for an exact OS path: a non-UTF-8 name is allowed, a lossy shadow is not.
pub(crate) fn safe_project_rel_os(root: &Path, rel: &Path) -> CmdResult<PathBuf> {
    let path = safe_rel_os(rel)?;
    if let Some(shadow) = lemmata_env::fs::shadow_in_path(root, &path) {
        return Err(lemmata_env::fs::non_utf8_error(&shadow));
    }
    Ok(path)
}

/// Refuses `full` (under `root`) when a non-UTF-8 sibling would also read as it.
pub(crate) fn refuse_lossy(root: &Path, full: &Path) -> CmdResult<()> {
    let rel = full.strip_prefix(root).unwrap_or(full);
    match lemmata_env::fs::shadow_in_path(root, rel) {
        Some(shadow) => Err(lemmata_env::fs::non_utf8_error(&shadow)),
        None => Ok(()),
    }
}

pub(crate) fn text_files(project: &lemmata_project::Project) -> Vec<String> {
    text_files_in(&lemmata_project::tree_with_trust(
        &project.root,
        &project.config.outdir,
        project.trusted,
    ))
}

/// [`text_files`] for a tree the caller already walked.
fn text_files_in(entries: &[lemmata_project::Entry]) -> Vec<String> {
    fn walk(entries: &[lemmata_project::Entry], out: &mut Vec<String>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, out);
            } else if is_text_name(std::ffi::OsStr::new(&e.name)) {
                out.push(e.path.clone());
            }
        }
    }
    let mut out = Vec::new();
    walk(entries, &mut out);
    out
}

/// [`text_files`] with exact paths: what a `*_path` API should use.
pub(crate) fn text_files_exact(
    project: &lemmata_project::Project,
) -> Vec<lemmata_project::RelPath> {
    fn walk(entries: &[lemmata_project::Entry], out: &mut Vec<lemmata_project::RelPath>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, out);
            } else if is_text_name(e.name_exact())
                && let Some(path) = e.path_exact()
            {
                out.push(path);
            }
        }
    }
    let tree = lemmata_project::tree_all_with_trust(
        &project.root,
        &project.config.outdir,
        project.trusted,
    );
    let mut out = Vec::new();
    walk(&tree, &mut out);
    out
}

fn is_text_name(name: &std::ffi::OsStr) -> bool {
    Path::new(name)
        .extension()
        .and_then(|x| x.to_str())
        .is_some_and(|x| TEXT_EXTS.contains(&x.to_ascii_lowercase().as_str()))
}

#[derive(Deserialize, Clone)]
pub struct SearchOptions {
    pub query: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

fn build_regex(o: &SearchOptions) -> CmdResult<Regex> {
    let mut pattern = if o.regex {
        o.query.clone()
    } else {
        regex::escape(&o.query)
    };
    if o.whole_word {
        pattern = format!(r"\b(?:{pattern})\b");
    }
    RegexBuilder::new(&pattern)
        .case_insensitive(!o.case_sensitive)
        .build()
        .map_err(|e| format!("Invalid pattern: {e}"))
}

#[derive(Serialize)]
pub struct LineMatch {
    pub line: u32,
    pub text: String,
    /// Character (not byte) ranges within `text`.
    pub ranges: Vec<(usize, usize)>,
    /// The line as it would read after replacing, when a replacement was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced: Option<String>,
}

#[derive(Serialize)]
pub struct FileMatches {
    pub path: String,
    pub matches: Vec<LineMatch>,
}

pub fn search_in(text: &str, re: &Regex) -> Vec<LineMatch> {
    search_in_capped(text, re, usize::MAX).0
}

/// [`search_in`] that stops after `cap` matching lines, returning them and whether the cap cut
/// the search short. Character offsets are computed in one forward pass per line, so a broad
/// pattern on a very long line costs one pass over the line, not one pass per match, and a
/// capped search never allocates more than `cap` ranges.
pub fn search_in_capped(text: &str, re: &Regex, cap: usize) -> (Vec<LineMatch>, bool) {
    let mut out: Vec<LineMatch> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if out.len() >= cap {
            return (out, true);
        }
        let mut ranges = Vec::new();
        let mut chars_before = 0usize;
        let mut byte_cursor = 0usize;
        let mut cut = false;
        for m in re.find_iter(line).filter(|m| !m.is_empty()) {
            chars_before += line[byte_cursor..m.start()].chars().count();
            let start = chars_before;
            let len = line[m.start()..m.end()].chars().count();
            ranges.push((start, start + len));
            chars_before += len;
            byte_cursor = m.end();
            if out.len() + ranges.len() >= cap {
                cut = true;
                break;
            }
        }
        if !ranges.is_empty() {
            out.push(LineMatch {
                line: i as u32 + 1,
                text: line.to_string(),
                ranges,
                replaced: None,
            });
        }
        if cut {
            return (out, true);
        }
    }
    (out, false)
}

/// The text of one line after replacing every match in it.
fn replace_line(line: &str, re: &Regex, replacement: &str, regex_mode: bool) -> String {
    // Empty matches (`\d*` between letters) are skipped, as search_in skips them.
    let mut out = String::with_capacity(line.len());
    let mut last = 0;
    for c in re.captures_iter(line) {
        let m = c.get(0).unwrap();
        if m.is_empty() {
            continue;
        }
        out.push_str(&line[last..m.start()]);
        if regex_mode {
            c.expand(replacement, &mut out);
        } else {
            out.push_str(replacement);
        }
        last = m.end();
    }
    out.push_str(&line[last..]);
    out
}

/// Replaces matches only on the listed (1-based) lines. Returns the new text
/// and how many matches changed. Line endings are kept as they were.
pub fn replace_on_lines(
    text: &str,
    re: &Regex,
    replacement: &str,
    regex_mode: bool,
    lines: &std::collections::HashSet<u32>,
) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut count = 0;
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        if !lines.contains(&(i as u32 + 1)) {
            out.push_str(raw);
            continue;
        }
        let body = raw.strip_suffix('\n').unwrap_or(raw);
        let (body, eol) = match body.strip_suffix('\r') {
            Some(b) => (b, &raw[b.len()..]),
            None => (body, &raw[body.len()..]),
        };
        // The file may have changed since the search: a line with no match
        // any more is left alone (an empty match must not rewrite it).
        let n = re.find_iter(body).filter(|m| !m.is_empty()).count();
        if n == 0 {
            out.push_str(raw);
            continue;
        }
        count += n;
        out.push_str(&replace_line(body, re, replacement, regex_mode));
        out.push_str(eol);
    }
    (out, count)
}

impl Shell {
    pub fn search_project(
        &self,
        options: SearchOptions,
        replacement: Option<String>,
    ) -> CmdResult<Vec<FileMatches>> {
        if options.query.is_empty() {
            return Ok(Vec::new());
        }
        let p = project(self)?;
        let re = build_regex(&options)?;
        let mut out = Vec::new();
        let mut total = 0;
        for rel in text_files(&p) {
            let abs = p.root.join(&rel);
            if !lemmata_env::fs::may_read(&p.root, p.trusted, &abs) {
                continue;
            }
            let Ok(text) = lemmata_env::fs::read_text(&abs) else {
                continue;
            };
            let (mut matches, truncated) =
                search_in_capped(&text, &re, MAX_MATCHES.saturating_sub(total));
            if let Some(r) = &replacement {
                for m in &mut matches {
                    m.replaced = Some(replace_line(&m.text, &re, r, options.regex));
                }
            }
            if matches.is_empty() {
                continue;
            }
            total += matches.len();
            out.push(FileMatches { path: rel, matches });
            if truncated || total >= MAX_MATCHES {
                break;
            }
        }
        Ok(out)
    }
}

#[derive(Deserialize)]
pub struct ReplaceTarget {
    pub path: String,
    /// 1-based lines to replace on.
    pub lines: Vec<u32>,
}

impl Shell {
    /// Replaces matches on the chosen lines of the given files on disk. Files
    /// open with unsaved edits are saved by the frontend first.
    pub fn replace_in_files(
        &self,
        options: SearchOptions,
        replacement: String,
        targets: Vec<ReplaceTarget>,
    ) -> CmdResult<usize> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let re = build_regex(&options)?;
        replace_across(
            &p,
            &re,
            &replacement,
            options.regex,
            targets,
            Some(&self.written),
        )
    }
}

/// Computes every new text before writing any, so an unreadable file stops
/// the whole replace instead of leaving it half done.
fn replace_across(
    p: &lemmata_project::Project,
    re: &Regex,
    replacement: &str,
    regex_mode: bool,
    targets: Vec<ReplaceTarget>,
    written: Option<&Written>,
) -> CmdResult<usize> {
    // One entry per file, in case the same path is listed twice.
    let mut by_file: std::collections::BTreeMap<String, std::collections::HashSet<u32>> =
        Default::default();
    for t in targets {
        by_file.entry(t.path).or_default().extend(t.lines);
    }
    let mut count = 0;
    let mut writes = Vec::new();
    for (rel, lines) in by_file {
        let target = safe_project_rel(&p.root, &rel)?;
        let path = p.root.join(&target);
        let text = lemmata_env::fs::read_project_text(
            &p.root,
            p.trusted,
            &target,
            lemmata_env::fs::TEXT_LIMIT,
        )
        .map_err(|e| format!("Could not read {rel}: {e}"))?;
        let (new, n) = replace_on_lines(&text, re, replacement, regex_mode, &lines);
        if n > 0 {
            writes.push((path, new));
            count += n;
        }
    }
    write_all_atomic(p, &writes, written)?;
    Ok(count)
}

/// Writes every file beside itself first and only then puts them in place, so a failure (a full
/// disk, say) almost always happens before the first real file is touched. A file that is a link
/// keeps it: the file it names gets the text (see `lemmata_env::fs::may_write`).
fn write_all_atomic(
    p: &lemmata_project::Project,
    writes: &[(PathBuf, String)],
    written: Option<&Written>,
) -> CmdResult<()> {
    let mut staged = Vec::with_capacity(writes.len());
    for (path, text) in writes {
        refuse_lossy(&p.root, path)?;
        lemmata_env::fs::may_write(&p.root, p.trusted, path)
            .map_err(|e| format!("Could not save {}: {e}.", path.display()))?;
        let bytes = lemmata_env::fs::encode_like_disk(path, text)
            .map_err(|e| format!("Could not save {}: {e}", path.display()))?;
        let s = lemmata_env::fs::stage(path, &bytes)
            .map_err(|e| format!("Could not save {}: {e}", path.display()))?;
        staged.push((s, hash_bytes(&bytes)));
    }
    // Commit one by one, remembering what each file held, so a failure halfway puts the files
    // already written back instead of leaving the caller told nothing changed.
    let mut committed: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    for (s, hash) in staged {
        let shown = s.target().display().to_string();
        let before = lemmata_env::fs::read(s.target()).ok();
        match s.commit() {
            Ok(target) => {
                if let Some(w) = written {
                    w.lock_safe().insert(target.clone(), hash);
                }
                committed.push((target, before));
            }
            Err(e) => {
                for (path, before) in committed.into_iter().rev() {
                    if let Some(bytes) = before
                        && let Ok(s) = lemmata_env::fs::stage(&path, &bytes)
                    {
                        let _ = s.commit();
                    }
                    if let Some(w) = written {
                        w.lock_safe().remove(&path);
                    }
                }
                return Err(format!("Could not save {shown}: {e}"));
            }
        }
    }
    Ok(())
}

impl Shell {
    /// Where labels and citation keys are defined, for "Go to label or citation".
    pub fn symbol_defs(&self) -> CmdResult<Vec<lemmata_project::symbols::Occurrence>> {
        let p = project(self)?;
        Ok(lemmata_project::symbols::scan(&p)
            .into_iter()
            .filter(|o| o.role == lemmata_project::symbols::Role::Def)
            .collect())
    }

    /// Every mention of a label or key, to preview a rename or list its uses.
    pub fn symbol_uses(
        &self,
        kind: lemmata_project::symbols::Kind,
        name: String,
    ) -> CmdResult<Vec<lemmata_project::symbols::Occurrence>> {
        let p = project(self)?;
        Ok(lemmata_project::symbols::scan(&p)
            .into_iter()
            .filter(|o| o.kind == kind && o.name == name)
            .collect())
    }

    /// Renames a label or citation key in every .tex and .bib file. Returns the
    /// files that changed. The caller saves open files first and reloads after.
    pub fn rename_symbol(
        &self,
        kind: lemmata_project::symbols::Kind,
        old: String,
        new: String,
    ) -> CmdResult<Vec<String>> {
        use lemmata_project::symbols::{Role, rename_in_text, scan, valid_name};
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        if !valid_name(&new) {
            return Err(
                "A name can't be empty or contain spaces, commas, braces or backslashes.".into(),
            );
        }
        let all = scan(&p);
        if new != old
            && all
                .iter()
                .any(|o| o.kind == kind && o.role == Role::Def && o.name == new)
        {
            return Err(format!("{new} is already defined."));
        }
        let mut files: Vec<String> = all
            .iter()
            .filter(|o| o.kind == kind && o.name == old)
            .map(|o| o.file.clone())
            .collect();
        files.sort();
        files.dedup();
        // Read and compute everything first; write only if all of it worked.
        let mut changed = Vec::new();
        let mut writes = Vec::new();
        for f in files {
            let target = safe_project_rel(&p.root, &f)?;
            let path = p.root.join(&target);
            let text = lemmata_env::fs::read_project_text(
                &p.root,
                p.trusted,
                &target,
                lemmata_env::fs::TEXT_LIMIT,
            )
            .map_err(|e| format!("Could not read {f}: {e}"))?;
            let (out, n) = rename_in_text(&f, &text, f.ends_with(".bib"), kind, &old, &new);
            if n > 0 {
                writes.push((path, out));
                changed.push(f);
            }
        }
        write_all_atomic(&p, &writes, Some(&self.written))?;
        Ok(changed)
    }

    pub fn create_path(&self, path: String, dir: bool) -> CmdResult<()> {
        self.create_path_os(Path::new(&path), dir)
    }

    /// [`Shell::create_path`] for an exact OS path.
    pub fn create_path_os(&self, path: &Path, dir: bool) -> CmdResult<()> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let full = p.root.join(safe_project_rel_os(&p.root, path)?);
        lemmata_env::fs::may_write(&p.root, p.trusted, &full).map_err(err)?;
        if full.exists() {
            return Err(format!(
                "{} already exists.",
                lemmata_env::fs::display_escaped(path)
            ));
        }
        if dir {
            std::fs::create_dir_all(&full).map_err(err)
        } else {
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).map_err(err)?;
            }
            std::fs::write(&full, "").map_err(err)
        }
    }
}

pub(crate) const MAX_COPY_DEPTH: usize = 32;

pub(crate) fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut visited = std::collections::HashSet::new();
    if let Ok(real) = std::fs::canonicalize(from) {
        visited.insert(real);
    }
    copy_dir_bounded(from, to, None, true, 0, &mut visited)
}

pub(crate) fn copy_dir_bounded(
    from: &Path,
    to: &Path,
    boundary: Option<&Path>,
    trusted: bool,
    depth: usize,
    visited: &mut std::collections::HashSet<PathBuf>,
) -> std::io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Err(std::io::Error::other(
            "directory nesting exceeds maximum depth",
        ));
    }
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dest = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if let Some(root) = boundary
                && !lemmata_env::fs::may_read(root, trusted, &src)
            {
                continue;
            }
            let real = std::fs::canonicalize(&src).ok();
            if let Some(ref r) = real
                && !visited.insert(r.clone())
            {
                continue;
            }
            let res = copy_dir_bounded(&src, &dest, boundary, trusted, depth + 1, visited);
            if let Some(r) = real {
                visited.remove(&r);
            }
            res?;
        } else if kind.is_symlink() && src.is_dir() {
            // A link to a folder is left out: following it could loop, and `copy` can't read a folder.
        } else {
            if let Some(root) = boundary
                && !lemmata_env::fs::may_read(root, trusted, &src)
            {
                continue;
            }
            lemmata_env::fs::copy(&src, &dest)?;
        }
    }
    Ok(())
}

impl Shell {
    /// Copies a file or folder inside the project.
    pub fn copy_path(&self, from: String, to: String) -> CmdResult<()> {
        self.copy_path_os(Path::new(&from), Path::new(&to))
    }

    /// [`Shell::copy_path`] for exact OS paths.
    pub fn copy_path_os(&self, from: &Path, to: &Path) -> CmdResult<()> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let (src, dest) = (
            p.root.join(safe_project_rel_os(&p.root, from)?),
            p.root.join(safe_project_rel_os(&p.root, to)?),
        );
        let (from, to) = (
            lemmata_env::fs::display_escaped(from),
            lemmata_env::fs::display_escaped(to),
        );
        if src.symlink_metadata().is_err() {
            return Err(format!("{from} does not exist."));
        }
        if !lemmata_env::fs::may_read(&p.root, p.trusted, &src) {
            return Err(format!(
                "{from} links to a file outside the project, and Lemmata reads outside the project only when trusted."
            ));
        }
        lemmata_env::fs::may_write(&p.root, p.trusted, &dest).map_err(err)?;
        if dest.exists() {
            return Err(format!("{to} already exists."));
        }
        if src.is_dir() {
            if dest.starts_with(&src) {
                return Err("A folder can't be copied into itself.".into());
            }
            // A copy that stops halfway is not left in the project.
            let mut visited = std::collections::HashSet::new();
            if let Ok(real) = std::fs::canonicalize(&src) {
                visited.insert(real);
            }
            copy_dir_bounded(&src, &dest, Some(&p.root), p.trusted, 0, &mut visited)
                .map_err(err)
                .inspect_err(|_| {
                    let _ = std::fs::remove_dir_all(&dest);
                })
        } else {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(err)?;
            }
            lemmata_env::fs::copy(&src, &dest).map(|_| ()).map_err(err)
        }
    }
}

const MAX_BINARY: u64 = 64 * 1024 * 1024;

impl Shell {
    /// A project file's bytes, for the image and PDF viewers.
    pub fn read_binary(&self, path: String) -> CmdResult<Vec<u8>> {
        self.read_binary_path(Path::new(&path))
    }

    /// [`Shell::read_binary`] for an exact OS path.
    pub fn read_binary_path(&self, path: &Path) -> CmdResult<Vec<u8>> {
        let p = project(self)?;
        let rel = safe_project_rel_os(&p.root, path)?;
        let shown = lemmata_env::fs::display_escaped(path);
        match lemmata_env::fs::read_project_bytes(&p.root, p.trusted, &rel, MAX_BINARY) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                Err(format!("{shown} is too large to preview."))
            }
            Err(e) => Err(format!("Could not open {shown}: {e}")),
        }
    }

    /// Moves a file or folder to the system trash, so it can be recovered.
    pub fn trash_path(&self, path: String) -> CmdResult<()> {
        self.trash_path_os(Path::new(&path))
    }

    /// [`Shell::trash_path`] for an exact OS path.
    pub fn trash_path_os(&self, path: &Path) -> CmdResult<()> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let full = p.root.join(safe_project_rel_os(&p.root, path)?);
        check_trash_target(&p.root, p.trusted, &full)?;
        trash::delete(&full).map_err(|e| {
            format!(
                "Could not move {} to the trash: {e}",
                lemmata_env::fs::display_escaped(path)
            )
        })?;
        self.latin1.lock_safe().retain(|k| !k.starts_with(&full));
        Ok(())
    }
}

#[derive(Serialize)]
pub struct Reference {
    /// The file as a lossy string, for the UI. Use [`Reference::file_path`] to act on it.
    pub file: String,
    /// The exact file the reference was found in.
    #[serde(skip)]
    pub file_path: lemmata_project::RelPath,
    pub line: u32,
    pub text: String,
}

/// How `\input`, `\include`, `\includegraphics`, `\bibliography` etc. would name `rel`.
fn reference_names(rel: &str) -> Vec<String> {
    let mut names = vec![rel.to_string()];
    let is_known_ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "tex"
                    | "bib"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "pdf"
                    | "eps"
                    | "svg"
                    | "tif"
                    | "tiff"
                    | "bmp"
            )
        });
    if is_known_ext {
        let stem = strip_ext(rel);
        if stem != rel {
            names.push(stem);
        }
    }
    names
}

fn reference_regex(rel: &str) -> Regex {
    let mut alts: Vec<String> = reference_names(rel)
        .iter()
        .map(|n| regex::escape(n))
        .collect();
    // A folder: everything named inside it.
    alts.push(format!("{}/[^}}]+", regex::escape(rel)));
    Regex::new(&format!(
        r"(\\(?:input|include|subfile|includegraphics|includepdf|includesvg|addbibresource|lstinputlisting)\*?(?:\[[^\]]*\])?\{{|\\inputminted\*?(?:\[[^\]]*\])?\{{[^{{}}]*\}}\s*\{{)(\./)?({})(\}})",
        alts.join("|")
    ))
    .unwrap()
}

fn import_regex() -> &'static Regex {
    static RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(\\(?:import|subimport)\*?\s*\{)([^{}]*)(\}\s*\{)([^{}]*)(\})").unwrap()
    });
    &RE
}

fn bib_list_regex() -> &'static Regex {
    static RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(\\bibliography\s*\{)([^{}]*)(\})").unwrap());
    &RE
}

fn rewrite_target(item: &str, from: &str, to: &str, names: &[String]) -> Option<String> {
    let (dot, clean) = match item.strip_prefix("./") {
        Some(rest) => ("./", rest),
        None => ("", item),
    };
    let replaced = if clean == from {
        to.to_string()
    } else if names.iter().skip(1).any(|n| n == clean) {
        strip_ext(to)
    } else {
        let rest = clean.strip_prefix(from).and_then(|r| r.strip_prefix('/'))?;
        format!("{to}/{rest}")
    };
    Some(format!("{dot}{replaced}"))
}

fn matches_reference_line(line: &str, re: &Regex, from: &str, names: &[String]) -> bool {
    if re.is_match(line) {
        return true;
    }
    let imp = import_regex();
    for c in imp.captures_iter(line) {
        let dir = c[2].trim().trim_start_matches("./").trim_end_matches('/');
        let file = c[4].trim();
        let joined = if dir.is_empty() {
            file.to_string()
        } else {
            format!("{dir}/{file}")
        };
        if rewrite_target(&joined, from, from, names).is_some() {
            return true;
        }
    }
    let bib = bib_list_regex();
    for c in bib.captures_iter(line) {
        if c[2]
            .split(',')
            .any(|part| rewrite_target(part.trim(), from, from, names).is_some())
        {
            return true;
        }
    }
    false
}

impl Shell {
    /// Lines that refer to `path` by name, so a rename can offer to update them.
    pub fn find_references(&self, path: String) -> CmdResult<Vec<Reference>> {
        self.find_references_path(Path::new(&path))
    }

    /// [`Shell::find_references`] for an exact OS path. A reference is written in the source
    /// as text, so a name that isn't UTF-8 can't be one, and is refused with a clear error.
    pub fn find_references_path(&self, path: &Path) -> CmdResult<Vec<Reference>> {
        let p = project(self)?;
        let exact = path
            .to_str()
            .ok_or_else(|| lemmata_env::fs::non_utf8_error(path))?;
        let re = reference_regex(exact);
        let names = reference_names(exact);
        let mut out = Vec::new();
        for rel in text_files_exact(&p) {
            let abs = rel.join(&p.root);
            if !lemmata_env::fs::may_read(&p.root, p.trusted, &abs) {
                continue;
            }
            let Ok(text) = lemmata_env::fs::read_text(&abs) else {
                continue;
            };
            for (i, line) in text.lines().enumerate() {
                if matches_reference_line(line, &re, exact, &names) {
                    out.push(Reference {
                        file: rel.display().into_owned(),
                        file_path: rel.clone(),
                        line: i as u32 + 1,
                        text: line.trim().to_string(),
                    });
                }
            }
        }
        Ok(out)
    }
}

pub fn rewrite_references(text: &str, from: &str, to: &str) -> String {
    rewrite_references_with(
        text,
        from,
        to,
        &reference_regex(from),
        &reference_names(from),
    )
}

/// [`rewrite_references`] with the `from` regex and names already compiled, for a caller that
/// rewrites many files for one rename.
fn rewrite_references_with(
    text: &str,
    from: &str,
    to: &str,
    re: &Regex,
    names: &[String],
) -> String {
    let step1 = re.replace_all(text, |c: &regex::Captures| {
        // Keep the reader's style: with or without the extension.
        let new = if c[3] == *from {
            to.to_string()
        } else if let Some(rest) = c[3].strip_prefix(from).and_then(|r| r.strip_prefix('/')) {
            format!("{to}/{rest}")
        } else {
            strip_ext(to)
        };
        format!(
            "{}{}{}{}",
            &c[1],
            c.get(2).map_or("", |m| m.as_str()),
            new,
            &c[4]
        )
    });
    let imp = import_regex();
    let step2 = imp.replace_all(&step1, |c: &regex::Captures| {
        let raw_dir = &c[2];
        let had_slash = raw_dir.trim_end().ends_with('/');
        let dir = raw_dir
            .trim()
            .trim_start_matches("./")
            .trim_end_matches('/');
        let file = c[4].trim();
        let joined = if dir.is_empty() {
            file.to_string()
        } else {
            format!("{dir}/{file}")
        };
        if let Some(updated) = rewrite_target(&joined, from, to, names) {
            let (new_dir, new_file) = match updated.rsplit_once('/') {
                Some((d, f)) => (
                    if had_slash && !d.is_empty() {
                        format!("{d}/")
                    } else {
                        d.to_string()
                    },
                    f.to_string(),
                ),
                None => (String::new(), updated),
            };
            format!("{}{}{}{}{}", &c[1], new_dir, &c[3], new_file, &c[5])
        } else {
            c[0].to_string()
        }
    });
    let bib = bib_list_regex();
    bib.replace_all(&step2, |c: &regex::Captures| {
        let mut changed = false;
        let items: Vec<String> = c[2]
            .split(',')
            .map(|part| {
                let lead = &part[..part.len() - part.trim_start().len()];
                let trail = &part[part.trim_end().len()..];
                let core = part.trim();
                if let Some(updated) = rewrite_target(core, from, to, names) {
                    changed = true;
                    format!("{lead}{updated}{trail}")
                } else {
                    part.to_string()
                }
            })
            .collect();
        if changed {
            format!("{}{}{}", &c[1], items.join(","), &c[3])
        } else {
            c[0].to_string()
        }
    })
    .into_owned()
}

fn strip_ext(p: &str) -> String {
    match Path::new(p).extension() {
        // Not by length: "a.tex/" has the extension "tex" but doesn't end with it.
        Some(e) => p
            .strip_suffix(&format!(".{}", e.to_string_lossy()))
            .unwrap_or(p)
            .to_string(),
        None => p.to_string(),
    }
}

/// Renames a file or folder inside the project and, with `update_references`,
/// rewrites the `\input{...}` lines that name it.
fn rename_one(
    state: &Shell,
    p: &lemmata_project::Project,
    from: &Path,
    to: &Path,
    update_references: bool,
) -> CmdResult<usize> {
    let src = p.root.join(safe_project_rel_os(&p.root, from)?);
    let dst = p.root.join(safe_project_rel_os(&p.root, to)?);
    lemmata_env::fs::may_write(&p.root, p.trusted, &src).map_err(err)?;
    lemmata_env::fs::may_write(&p.root, p.trusted, &dst).map_err(err)?;
    rename_on_disk(&src, &dst, to)?;
    // Update tracked latin1 paths for renamed files/folders.
    {
        let mut latin1 = state.latin1.lock_safe();
        let moved: Vec<PathBuf> = latin1
            .iter()
            .filter(|k| k.starts_with(&src))
            .cloned()
            .collect();
        for old in moved {
            latin1.remove(&old);
            if let Ok(rest) = old.strip_prefix(&src) {
                latin1.insert(if rest.as_os_str().is_empty() {
                    dst.clone()
                } else {
                    dst.join(rest)
                });
            }
        }
    }
    // From here the move has happened: nothing below may report it as failed, or the app would
    // keep editing the old path. What can't be updated is left as it was and not counted.
    {
        let mut guard = state.project.lock_safe();
        if let Some(proj) = guard.as_mut()
            && repoint_config(proj, from, to)
        {
            // In memory the main file and targets follow even if lemmata.toml can't be written.
            let _ = proj.save_config();
        }
    }
    let mut updated = 0;
    // References are text in the source: a non-UTF-8 name can't be written there, so there is
    // nothing to update. Guessing with its lossy form could rewrite the wrong reference, and
    // reporting an error here would tell the caller the move failed after it happened.
    if update_references
        && let (Some(from_text), Some(to_text)) = (
            lemmata_project::rel_text(from),
            lemmata_project::rel_text(to),
        )
    {
        let re = reference_regex(&from_text);
        let names = reference_names(&from_text);
        for rel in text_files_exact(p) {
            let path = rel.join(&p.root);
            if !lemmata_env::fs::may_read(&p.root, p.trusted, &path) {
                continue;
            }
            let Ok(text) = lemmata_env::fs::read_text(&path) else {
                continue;
            };
            let new = rewrite_references_with(&text, &from_text, &to_text, &re, &names);
            if new != text && write_all_atomic(p, &[(path, new)], Some(&state.written)).is_ok() {
                updated += 1;
            }
        }
    }
    Ok(updated)
}

/// `path` after `from` was renamed to `to`, if it was `from` or inside it.
/// Compared by path components, never through a lossy string, so a rename of a
/// different file can't repoint a non-UTF-8 main file (F10). The result keeps `/`
/// separators: it is project-relative text, not an OS path (`W11`).
fn path_after_rename(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let path = lemmata_project::RelPath::parse(normalized(path))?;
    let from = lemmata_project::RelPath::parse(normalized(from))?;
    let to = lemmata_project::RelPath::parse(normalized(to))?;
    let rest = path.as_path().strip_prefix(from.as_path()).ok()?;
    to.join_rel(rest).map(|p| p.to_path_buf())
}

/// `p` without `.` components, so `./a.tex` and `a.tex` compare equal.
fn normalized(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Rewrites the main file and every target's main file that sat at or inside
/// `from`. True when something changed and the config needs saving.
fn repoint_config(proj: &mut lemmata_project::Project, from: &Path, to: &Path) -> bool {
    let mut changed = false;
    if let Some(new) = path_after_rename(&proj.main, from, to) {
        // lemmata.toml is TOML (UTF-8 only): a non-UTF-8 main keeps its old
        // configured value instead of a lossy one that would name another file.
        if let Some(text) = lemmata_project::rel_text(&new) {
            proj.config.main = Some(text);
        }
        proj.main = new;
        changed = true;
    }
    for t in &mut proj.config.targets {
        if let Some(new) = path_after_rename(Path::new(&t.main), from, to)
            && let Some(new) = lemmata_project::rel_text(&new)
        {
            t.main = new;
            changed = true;
        }
    }
    changed
}

/// Moves `src` to `dst`, refusing to overwrite. A rename that only changes
/// the case (Intro.tex -> intro.tex) hits the same file on Windows and macOS,
/// where the destination "exists", so it goes through a temporary name.
fn rename_on_disk(src: &Path, dst: &Path, to: &Path) -> CmdResult<()> {
    if dst.exists() {
        if !is_same_file(src, dst) {
            return Err(format!(
                "{} already exists.",
                lemmata_env::fs::display_escaped(to)
            ));
        }
        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned());
        let tmp = dst.with_file_name(format!(".{}.lemmata-rename", name.unwrap_or_default()));
        std::fs::rename(src, &tmp).map_err(err)?;
        return std::fs::rename(&tmp, dst).map_err(|e| {
            if std::fs::rename(&tmp, src).is_err() {
                // The file is under a name the tree hides: say where it is.
                return format!("{} (the file is now at {})", err(e), tmp.display());
            }
            err(e)
        });
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(err)?;
    }
    std::fs::rename(src, dst).map_err(err)
}

/// Do both paths name one file? Only names that differ by case can, so a
/// case-sensitive file system (Linux) still sees two files there.
fn is_same_file(a: &Path, b: &Path) -> bool {
    // Full Unicode case-folding so non-ASCII case-only renames like `Übung.tex` -> `übung.tex`
    // reach the canonical/inode identity check on case-insensitive filesystems (`BUG-132`).
    // A name that isn't UTF-8 has no exact lowercase form, and comparing lossy text could
    // equate two different files, so only the identity checks below decide (F10).
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) if a.to_lowercase() == b.to_lowercase() => {}
        _ => return false,
    }
    let sym_a = std::fs::symlink_metadata(a).ok();
    let sym_b = std::fs::symlink_metadata(b).ok();
    if let (Some(ma), Some(mb)) = (&sym_a, &sym_b)
        && ma.file_type().is_symlink() != mb.file_type().is_symlink()
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Some(x), Some(y)) = (&sym_a, &sym_b) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

impl Shell {
    /// Renames a file or folder; with `update_references`, also rewrites
    /// `\input{...}` and friends that name it.
    pub fn rename_path(
        &self,
        from: String,
        to: String,
        update_references: bool,
    ) -> CmdResult<usize> {
        self.rename_path_os(Path::new(&from), Path::new(&to), update_references)
    }

    /// [`Shell::rename_path`] for exact OS paths. Updating references needs both names to be
    /// UTF-8 (they are written into the source text); the rename itself does not.
    pub fn rename_path_os(
        &self,
        from: &Path,
        to: &Path,
        update_references: bool,
    ) -> CmdResult<usize> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        rename_one(self, &p, from, to, update_references)
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    /// Project-relative, exact. Serialized as text: the JSON boundary refuses a non-UTF-8 name
    /// rather than writing a look-alike.
    pub from: PathBuf,
    pub to: PathBuf,
}

/// Drops entries that sit inside another entry of the list (moving a folder
/// already moves what is in it), and duplicates.
pub fn top_level(paths: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let inside = paths
            .iter()
            .any(|o| o != p && p.starts_with(&format!("{o}/")));
        if !inside && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// [`top_level`] for exact paths: an entry inside another one (or a duplicate) is dropped.
pub fn top_level_os(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        let inside = paths
            .iter()
            .any(|o| !o.as_os_str().is_empty() && o != p && p != o && p.starts_with(o));
        if !inside && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

fn join_rel(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

/// [`join_rel`] for exact paths: always `/`, never the platform separator. The shell's
/// exact-path API takes the `RelPath` form, and on Windows `Path::join` would write `\`,
/// which `inside_rel_os` refuses (a move into a folder would fail there).
fn join_rel_os(folder: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let mut out = std::ffi::OsString::new();
    for part in folder
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n),
            _ => None,
        })
        .chain(std::iter::once(name))
    {
        if !out.is_empty() {
            out.push("/");
        }
        out.push(part);
    }
    PathBuf::from(out)
}

impl Shell {
    /// Moves files and folders into `folder` ("" is the project root). Every move is checked
    /// before the first one happens; if one still fails on disk, the ones before it are returned.
    pub fn move_paths(
        &self,
        paths: Vec<String>,
        folder: String,
        update_references: bool,
    ) -> CmdResult<Vec<Moved>> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let plan = plan_moves(&p.root, &paths, &folder)?;
        let mut done = Vec::new();
        for m in plan {
            match rename_one(
                self,
                &p,
                Path::new(&m.from),
                Path::new(&m.to),
                update_references,
            ) {
                Ok(_) => done.push(m),
                // The moves already made stand, so the app follows them; it tells the rest.
                Err(e) if done.is_empty() => return Err(e),
                Err(_) => break,
            }
        }
        Ok(done)
    }

    /// [`Shell::move_paths`] for exact paths, returning the moves that happened.
    pub fn move_paths_os(
        &self,
        paths: &[PathBuf],
        folder: &Path,
        update_references: bool,
    ) -> CmdResult<Vec<(PathBuf, PathBuf)>> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let plan = plan_moves_os(&p.root, paths, folder)?;
        let mut done = Vec::new();
        for (from, to) in plan {
            match rename_one(self, &p, &from, &to, update_references) {
                Ok(_) => done.push((from, to)),
                // The moves already made stand, so the app follows them; it tells the rest.
                Err(e) if done.is_empty() => return Err(e),
                Err(_) => break,
            }
        }
        Ok(done)
    }
}

/// What moving `paths` into `folder` would do, or why it can't be done.
pub fn plan_moves(root: &Path, paths: &[String], folder: &str) -> CmdResult<Vec<Moved>> {
    if !folder.is_empty() {
        safe_project_rel(root, folder)?;
    }
    let mut plan: Vec<Moved> = Vec::new();
    for from in top_level(paths) {
        safe_project_rel(root, &from)?;
        let name = from.rsplit('/').next().unwrap_or(&from).to_string();
        let to = join_rel(folder, &name);
        if to == from {
            continue;
        }
        if folder == from || folder.starts_with(&format!("{from}/")) {
            return Err(format!("{from} can't be moved into itself."));
        }
        if root.join(&to).exists() || plan.iter().any(|m| m.to == Path::new(&to)) {
            return Err(format!("{to} already exists."));
        }
        plan.push(Moved {
            from: from.into(),
            to: to.into(),
        });
    }
    Ok(plan)
}

/// [`plan_moves`] for exact paths: what moving `paths` into `folder` would do, as
/// `(from, to)` pairs.
pub fn plan_moves_os(
    root: &Path,
    paths: &[PathBuf],
    folder: &Path,
) -> CmdResult<Vec<(PathBuf, PathBuf)>> {
    if !folder.as_os_str().is_empty() {
        safe_project_rel_os(root, folder)?;
    }
    let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
    for from in top_level_os(paths) {
        safe_project_rel_os(root, &from)?;
        let name = from.file_name().unwrap_or_default();
        let to = join_rel_os(folder, name);
        if to == from {
            continue;
        }
        if folder == from || folder.starts_with(&from) {
            return Err(format!(
                "{} can't be moved into itself.",
                lemmata_env::fs::display_escaped(&from)
            ));
        }
        if root.join(&to).exists() || plan.iter().any(|(_, t)| t == &to) {
            return Err(format!(
                "{} already exists.",
                lemmata_env::fs::display_escaped(&to)
            ));
        }
        plan.push((from, to));
    }
    Ok(plan)
}

const TRASH_DIR: &str = ".lemmata/trash";
const MANIFEST: &str = "manifest.json";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TrashBatch {
    /// Milliseconds since the epoch; also the folder name.
    pub id: String,
    /// The trashed paths, exactly as persisted: a UTF-8 path is itself, a non-UTF-8 one is
    /// its sentinel encoding (see `lemmata_project::decode_path_key`). Read them with
    /// [`TrashBatch::exact_paths`].
    pub paths: Vec<String>,
}

impl TrashBatch {
    /// The paths as real paths: old manifests (plain UTF-8 strings) decode unchanged.
    pub fn exact_paths(&self) -> Vec<PathBuf> {
        self.paths
            .iter()
            .map(|p| lemmata_project::decode_path_key(p))
            .collect()
    }
}

/// Verifies that the parent directory of `full` does not escape `root` via a symlink when
/// `!trusted`, while still allowing trashing a symlink entry itself (including a dangling one).
fn check_trash_target(root: &Path, trusted: bool, full: &Path) -> CmdResult<()> {
    let parent = full.parent().unwrap_or(root);
    lemmata_env::fs::may_write(root, trusted, parent).map_err(err)
}

/// Verifies `.lemmata` and `.lemmata/trash` are not symlinks and remain inside `root`.
fn check_trash_dir(root: &Path) -> CmdResult<PathBuf> {
    let dot = root.join(".lemmata");
    if dot
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(".lemmata is a symbolic link and cannot be used for trash.".into());
    }
    let trash = root.join(TRASH_DIR);
    if trash
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(".lemmata/trash is a symbolic link and cannot be used for trash.".into());
    }
    lemmata_env::fs::may_write(root, false, &trash).map_err(err)?;
    Ok(trash)
}

impl Shell {
    /// Moves files and folders into `.lemmata/trash/<id>/`, keeping their
    /// project-relative paths, so "Undo" can put them back exactly.
    pub fn trash_paths(&self, paths: Vec<String>) -> CmdResult<TrashBatch> {
        let exact: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        self.trash_paths_os(&exact)
    }

    /// [`Shell::trash_paths`] for exact OS paths; the manifest keeps them losslessly.
    pub fn trash_paths_os(&self, paths: &[PathBuf]) -> CmdResult<TrashBatch> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        let batch = trash_into_with_os(&p.root, p.trusted, paths)?;
        let mut latin1 = self.latin1.lock_safe();
        for rel in batch.exact_paths() {
            let full = p.root.join(rel);
            latin1.retain(|k| !k.starts_with(&full));
        }
        Ok(batch)
    }
}

pub fn trash_into(root: &Path, paths: &[String]) -> CmdResult<TrashBatch> {
    let exact: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    trash_into_os(root, &exact)
}

/// [`trash_into`] for exact OS paths; the manifest stores them losslessly.
pub fn trash_into_os(root: &Path, paths: &[PathBuf]) -> CmdResult<TrashBatch> {
    trash_into_with_os(root, false, paths)
}

fn trash_into_with_os(root: &Path, trusted: bool, paths: &[PathBuf]) -> CmdResult<TrashBatch> {
    let trash_dir = check_trash_dir(root)?;
    let mut millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    // Two deletes in one millisecond must not share a folder (and a manifest).
    while trash_dir
        .join(millis.to_string())
        .symlink_metadata()
        .is_ok()
    {
        millis += 1;
    }
    let id = millis.to_string();
    let batch = trash_dir.join(&id);
    let paths = top_level_os(paths);
    for rel in &paths {
        let safe = safe_project_rel_os(root, rel)?;
        let full = root.join(safe);
        check_trash_target(root, trusted, &full)?;
        // A link counts, even one pointing nowhere.
        if std::fs::symlink_metadata(&full).is_err() {
            return Err(format!(
                "{} no longer exists.",
                lemmata_env::fs::display_escaped(rel)
            ));
        }
    }
    let pairs: Vec<(PathBuf, PathBuf)> = paths
        .iter()
        .map(|rel| (root.join(rel), batch.join(rel)))
        .collect();
    move_all(&pairs, "to the trash").inspect_err(|_| prune_empty(&batch))?;
    let result = TrashBatch {
        id,
        paths: paths
            .iter()
            .map(|p| lemmata_project::encode_path_key(p))
            .collect(),
    };
    let manifest = serde_json::to_vec(&result).map_err(err).and_then(|bytes| {
        lemmata_env::fs::write_atomic(&batch.join(MANIFEST), &bytes).map_err(err)
    });
    if let Err(e) = manifest {
        // Without a manifest the batch can't be restored, so put it back.
        undo_moves(&pairs);
        prune_empty(&batch);
        return Err(e);
    }
    Ok(result)
}

/// Renames each `(from, to)` in turn. If one fails, the ones already done are
/// moved back, so the caller sees all or nothing.
/// Moves every pair or, when one fails, puts back the ones already moved. `what` ends the
/// message: "to the trash", "back".
fn move_all(pairs: &[(PathBuf, PathBuf)], what: &str) -> CmdResult<()> {
    for (i, (from, to)) in pairs.iter().enumerate() {
        let moved = to
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::rename(from, to));
        if let Err(e) = moved {
            undo_moves(&pairs[..i]);
            let name = from.file_name().unwrap_or_default().to_string_lossy();
            return Err(format!("Could not move {name} {what}: {e}"));
        }
    }
    Ok(())
}

/// Removes `dir` and the folders in it that are empty, never a file.
fn prune_empty(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            prune_empty(&e.path());
        }
    }
    let _ = std::fs::remove_dir(dir);
}

fn undo_moves(done: &[(PathBuf, PathBuf)]) {
    for (from, to) in done.iter().rev() {
        let _ = std::fs::rename(to, from);
    }
}

impl Shell {
    /// Puts a trashed batch back where it came from. Nothing is restored if any
    /// of the original paths is taken again.
    pub fn restore_trash(&self, id: String) -> CmdResult<Vec<String>> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        restore_from(&p.root, &id)
    }

    /// [`Shell::restore_trash`] with exact paths.
    pub fn restore_trash_paths(&self, id: String) -> CmdResult<Vec<PathBuf>> {
        let p = project(self)?;
        // The files may change: no cached tree may outlive this (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        restore_from_exact(&p.root, &id)
    }
}

pub fn restore_from(root: &Path, id: &str) -> CmdResult<Vec<String>> {
    let exact = restore_from_exact(root, id)?;
    Ok(exact
        .iter()
        .map(|p| lemmata_project::encode_path_key(p))
        .collect())
}

/// [`restore_from`] returning exact paths: the manifest's sentinel-encoded names decode
/// back to the bytes they were written with.
pub fn restore_from_exact(root: &Path, id: &str) -> CmdResult<Vec<PathBuf>> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err("Unknown trash entry.".into());
    }
    let batch = root.join(TRASH_DIR).join(id);
    lemmata_env::fs::may_write(root, false, &batch).map_err(err)?;
    let manifest: TrashBatch = serde_json::from_slice(
        &lemmata_env::fs::read(batch.join(MANIFEST))
            .map_err(|_| "That deletion can't be undone anymore.")?,
    )
    .map_err(err)?;
    let exact = manifest.exact_paths();
    for rel in &exact {
        safe_project_rel_os(root, rel)?;
        let dest = root.join(rel);
        lemmata_env::fs::may_write(root, false, &dest).map_err(err)?;
        if dest.exists() {
            return Err(format!(
                "{} exists again, so it can't be restored.",
                lemmata_env::fs::display_escaped(rel)
            ));
        }
    }
    // All or nothing, so a failed restore can be tried again.
    let pairs: Vec<(PathBuf, PathBuf)> = exact
        .iter()
        .map(|rel| (batch.join(rel), root.join(rel)))
        .collect();
    move_all(&pairs, "back")?;
    let _ = std::fs::remove_dir_all(&batch);
    Ok(exact)
}

impl Shell {
    /// What is in the project's trash, newest first, for "Recently deleted".
    pub fn trash_batches(&self) -> CmdResult<Vec<TrashBatch>> {
        Ok(batches_in(&project(self)?.root))
    }
}

pub fn batches_in(root: &Path) -> Vec<TrashBatch> {
    let mut list: Vec<TrashBatch> = std::fs::read_dir(root.join(TRASH_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            serde_json::from_slice(&lemmata_env::fs::read(e.path().join(MANIFEST)).ok()?).ok()
        })
        .collect();
    list.sort_by_key(|b: &TrashBatch| std::cmp::Reverse(b.id.parse::<u128>().unwrap_or(0)));
    list
}

impl Shell {
    /// Deletes trash batches older than `days`. Called when a project opens.
    pub fn purge_trash(&self, days: u64) -> CmdResult<usize> {
        let p = project(self)?;
        // Restoring or emptying the trash changes what a project lists (`F6`).
        lemmata_project::invalidate_tree(&p.root);
        Ok(purge_in(&p.root, days, now_ms()))
    }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

pub fn purge_in(root: &Path, days: u64, now: u128) -> usize {
    let limit = u128::from(days) * 24 * 60 * 60 * 1000;
    let trash = root.join(TRASH_DIR);
    if lemmata_env::fs::may_write(root, false, &trash).is_err()
        || !trash.symlink_metadata().is_ok_and(|m| m.is_dir())
    {
        return 0;
    }
    let mut removed = 0;
    let Ok(read) = std::fs::read_dir(&trash) else {
        return 0;
    };
    for e in read.flatten() {
        let old = e
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u128>().ok())
            .is_some_and(|id| now.saturating_sub(id) > limit);
        if old && std::fs::remove_dir_all(e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

impl Shell {
    /// [`Shell::unused_files`] exactly: a non-UTF-8 name is listed too (and kept by its exact
    /// bytes), never dropped or collapsed onto a look-alike.
    pub fn unused_files_exact(&self) -> CmdResult<Vec<lemmata_project::RelPath>> {
        let p = project(self)?;
        let tree = lemmata_project::tree_all_with_trust(&p.root, &p.config.outdir, p.trusted);
        let sources: Vec<String> = text_files_in_exact(&tree)
            .iter()
            .filter_map(|rel| {
                let abs = rel.join(&p.root);
                lemmata_env::fs::may_read(&p.root, p.trusted, &abs)
                    .then(|| lemmata_env::fs::read_text(&abs).ok())
                    .flatten()
            })
            .collect();
        let main = p.main.strip_prefix(&p.root).unwrap_or(&p.main);
        let main = main.to_string_lossy().replace('\\', "/");
        let mut unused = unused_in_exact(&all_files_exact(&tree), &sources, &main);
        // The main files of the other build targets are not referred to by name, and still used.
        unused.retain(|f| {
            !p.config.targets.iter().any(|t| {
                lemmata_project::RelPath::parse(t.main.replace('\\', "/"))
                    .is_some_and(|m| m.eq_path(f.as_path()))
            })
        });
        Ok(unused)
    }
}

/// Text files of `entries` exactly, including non-UTF-8 names.
fn text_files_in_exact(entries: &[lemmata_project::Entry]) -> Vec<lemmata_project::RelPath> {
    fn walk(entries: &[lemmata_project::Entry], out: &mut Vec<lemmata_project::RelPath>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, out);
            } else if is_text_name(e.name_exact())
                && let Some(rel) = e.path_exact()
            {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(entries, &mut out);
    out
}

/// Every file of `entries` exactly.
fn all_files_exact(entries: &[lemmata_project::Entry]) -> Vec<lemmata_project::RelPath> {
    fn walk(entries: &[lemmata_project::Entry], out: &mut Vec<lemmata_project::RelPath>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, out);
            } else if let Some(rel) = e.path_exact() {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(entries, &mut out);
    out
}

/// [`unused_in`] exactly: `files` keeps its bytes; matching against the source text uses the
/// displayed name, which can only over-keep (a file whose name looks referenced is never listed).
pub fn unused_in_exact(
    files: &[lemmata_project::RelPath],
    sources: &[String],
    main: &str,
) -> Vec<lemmata_project::RelPath> {
    let base_of = |name: &str| -> String {
        let name = name.trim().trim_start_matches("./");
        let stem = strip_ext(name);
        stem.rsplit('/').next().unwrap_or(&stem).to_string()
    };
    static BRACE_GROUP: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\{([^{}]*)\}").unwrap());
    let mut names = std::collections::HashSet::new();
    for src in sources {
        for c in BRACE_GROUP.captures_iter(src) {
            for part in c[1].split(',') {
                let part = part.trim();
                if !part.is_empty() {
                    names.insert(base_of(part));
                }
            }
        }
    }
    files
        .iter()
        .filter(|f| f.display() != main)
        .filter(|f| {
            f.extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| CANDIDATE_EXTS.contains(&x.to_ascii_lowercase().as_str()))
        })
        .filter(|f| !names.contains(&base_of(&f.display())))
        .cloned()
        .collect()
}

const CANDIDATE_EXTS: &[&str] = &[
    "tex", "bib", "sty", "cls", "png", "jpg", "jpeg", "pdf", "eps", "svg", "tikz",
];

/// Hashes of the files the app itself last wrote, so the watcher can tell
/// its own saves from edits made elsewhere.
pub type Written = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<PathBuf, u64>>>;

/// FNV-1a (32 bit), the same as `contentHash` in the frontend (src/lib/contentHash.ts).
pub fn content_hash(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |h, &b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

pub fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// What the watcher reports for one batch of events.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Project-relative paths that exist and differ from what the app wrote.
    pub changed: Vec<PathBuf>,
    /// Paths that no longer exist (a deleted folder is reported once, as itself).
    pub removed: Vec<PathBuf>,
    /// The repository's index, HEAD or branches changed (a commit or checkout in a terminal).
    pub git: bool,
    /// Shared review comments (`.lemmata/comments/`) changed, e.g. after a pull.
    pub comments: bool,
}

/// Sorts raw event paths into `changed` and `removed`: hidden files and
/// folders (`.git`), `node_modules` and the build folder are ignored, and so
/// are files whose content is exactly what the app last wrote.
pub fn classify(root: &Path, outdir: &str, written: &Written, paths: &[PathBuf]) -> Changes {
    use std::path::Component;
    let outdir = Path::new(outdir.trim_start_matches("./").trim_end_matches('/'));
    let mut out = Changes::default();
    for abs in paths {
        let Ok(rel) = abs.strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        // Inside hidden folders, only what changes git status or the shared comments counts.
        if [".git/index", ".git/HEAD", ".git/MERGE_HEAD"]
            .iter()
            .any(|p| rel == Path::new(p))
            || (rel.starts_with(".git/refs") && rel.extension().is_none_or(|e| e != "lock"))
        {
            out.git = true;
            continue;
        }
        if rel.starts_with(".lemmata/comments") {
            out.comments = true;
            continue;
        }
        let hidden = rel.components().any(|c| match c {
            Component::Normal(n) => {
                n.as_encoded_bytes().first() == Some(&b'.') || n == "node_modules"
            }
            _ => true,
        });
        if hidden || (!outdir.as_os_str().is_empty() && rel.starts_with(outdir)) {
            continue;
        }
        if !abs.exists() {
            out.removed.push(rel.to_path_buf());
            continue;
        }
        if abs.is_file()
            && let Some(&known) = written.lock_safe().get(abs)
            && lemmata_env::fs::read(abs).is_ok_and(|b| hash_bytes(&b) == known)
        {
            continue;
        }
        out.changed.push(rel.to_path_buf());
    }
    out.changed.sort();
    out.changed.dedup();
    out.removed.sort();
    out.removed.dedup();
    // Files inside a removed folder add nothing to "the folder is gone".
    let folders = out.removed.clone();
    out.removed
        .retain(|p| !folders.iter().any(|f| f != p && p.starts_with(f)));
    out
}

/// What a file looked like when last seen: its size and modification time.
/// What a file looked like when last seen: size, modification time, and the content's hash
/// while that time is too recent to tell two writes apart.
#[derive(Clone, Copy)]
struct Stamp {
    len: u64,
    modified: std::time::SystemTime,
    hash: Option<u64>,
}

impl Stamp {
    fn same(&self, other: &Stamp) -> bool {
        self.len == other.len
            && self.modified == other.modified
            && self.hash.zip(other.hash).is_none_or(|(a, b)| a == b)
    }
}

/// Modification times tick coarsely (a few ms on Linux, 2 s on FAT): within this of a write,
/// another same-length write can carry the same time.
const TICK: std::time::Duration = std::time::Duration::from_secs(2);

/// Drops paths that look as this watcher saw them last time: on Linux every
/// open is an event, so reading a file or listing a folder (the app does both
/// when handling a change) would otherwise report itself forever. So it is a
/// stat, and a read only within `TICK` of a write: that keeps waking for those
/// two seconds, then stops.
fn drop_unchanged(
    root: &Path,
    seen: &mut std::collections::HashMap<PathBuf, Option<Stamp>>,
    changes: &mut Changes,
) {
    for p in &changes.removed {
        let abs = root.join(p);
        seen.retain(|k, _| !k.starts_with(&abs));
    }
    changes.changed.retain(|p| {
        let abs = root.join(p);
        let now = match std::fs::metadata(&abs) {
            Ok(m) if m.is_dir() => None,
            Ok(m) => {
                let modified = m.modified().unwrap_or(std::time::UNIX_EPOCH);
                let recent = modified.elapsed().is_ok_and(|d| d < TICK);
                let hash = if recent && m.len() <= (1 << 20) {
                    match lemmata_env::fs::read(&abs) {
                        Ok(b) => Some(hash_bytes(&b)),
                        Err(_) => return true,
                    }
                } else {
                    None
                };
                Some(Stamp {
                    len: m.len(),
                    modified,
                    hash,
                })
            }
            Err(_) => return true,
        };
        match (seen.insert(abs, now), now) {
            (Some(Some(was)), Some(now)) => !was.same(&now),
            (Some(None), None) => false,
            _ => true,
        }
    });
}

/// Watches the project folder and sends `Event::FilesChanged` with the changes
/// (build output and hidden folders ignored).
pub fn watch(
    sink: crate::Sink,
    root: PathBuf,
    outdir: String,
    written: Written,
) -> CmdResult<notify_debouncer_mini::Debouncer<notify::RecommendedWatcher>> {
    use notify_debouncer_mini::{DebounceEventResult, new_debouncer};
    let watch_root = root.clone();
    let mut seen = std::collections::HashMap::new();
    let mut debouncer = new_debouncer(
        std::time::Duration::from_millis(400),
        move |res: DebounceEventResult| {
            let Ok(events) = res else { return };
            // Any change may alter the tree: drop its cached walk before the debounce filter
            // decides what to report (`F6`).
            lemmata_project::invalidate_tree(&root);
            let paths: Vec<PathBuf> = events.into_iter().map(|e| e.path).collect();
            let mut changes = classify(&root, &outdir, &written, &paths);
            drop_unchanged(&root, &mut seen, &mut changes);
            if changes != Changes::default() {
                sink(crate::Event::FilesChanged {
                    changed: changes.changed,
                    removed: changes.removed,
                    git: changes.git,
                    comments: changes.comments,
                });
            }
        },
    )
    .map_err(err)?;
    debouncer
        .watcher()
        .watch(&watch_root, notify::RecursiveMode::Recursive)
        .map_err(err)?;
    Ok(debouncer)
}

#[cfg(test)]
mod tests {
    #[test]
    fn extensions_are_stripped_by_name_not_length() {
        assert_eq!(super::strip_ext("ch/a.tex"), "ch/a");
        assert_eq!(super::strip_ext("a.é//"), "a.é//", "once panicked");
        assert_eq!(super::strip_ext("noext"), "noext");
    }

    /// `Path::join` writes `\` on Windows, and `inside_rel_os` refuses it: the exact-path
    /// move target must keep `/` on every OS or moving into a folder fails there.
    #[test]
    fn a_move_target_is_built_with_forward_slashes() {
        let name = std::ffi::OsStr::new("a.tex");
        let to = super::join_rel_os(Path::new("chapters/sub"), name);
        assert_eq!(to, Path::new("chapters/sub/a.tex"));
        assert!(!to.to_string_lossy().contains('\\'), "{to:?}");
        assert!(lemmata_env::fs::inside_rel_os(&to).is_some());
        assert_eq!(super::join_rel_os(Path::new(""), name), Path::new("a.tex"));
    }

    #[test]
    fn content_hash_matches_the_frontend() {
        // The same vectors are checked in src/lib/contentHash.test.ts.
        assert_eq!(super::content_hash(b""), 0x811c_9dc5);
        assert_eq!(super::content_hash(b"hello"), 0x4f9f_2cab);
    }

    use super::*;

    fn touch(root: &Path, rel: &str, text: &str) {
        let full = root.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    #[test]
    fn deletes_in_the_same_millisecond_keep_their_own_batches() {
        let d = crate::test_support::tempdir().unwrap();
        touch(d.path(), "a.tex", "a");
        touch(d.path(), "b.tex", "b");
        let ids: std::collections::HashSet<String> = ["a.tex", "b.tex"]
            .iter()
            .map(|f| trash_into(d.path(), &[f.to_string()]).unwrap().id)
            .collect();
        assert_eq!(ids.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_nowhere_can_be_deleted_and_a_linked_folder_does_not_stop_a_copy() {
        let d = crate::test_support::tempdir().unwrap();
        touch(d.path(), "f/a.tex", "a");
        touch(d.path(), "shared/x.png", "x");
        std::os::unix::fs::symlink("../shared", d.path().join("f/figs")).unwrap();
        std::os::unix::fs::symlink("gone.tex", d.path().join("dead.tex")).unwrap();
        copy_dir(&d.path().join("f"), &d.path().join("g")).unwrap();
        assert!(d.path().join("g/a.tex").is_file());
        trash_into(d.path(), &["dead.tex".to_string()]).unwrap();
    }

    #[test]
    fn replaces_only_the_chosen_lines_and_keeps_line_endings() {
        let re = build_regex(&SearchOptions {
            query: "cat".into(),
            regex: false,
            case_sensitive: true,
            whole_word: false,
        })
        .unwrap();
        let text = "cat one\r\ncat two\ncat cat three";
        let lines = [1, 3].into_iter().collect();
        let (new, n) = replace_on_lines(text, &re, "dog", false, &lines);
        assert_eq!(new, "dog one\r\ncat two\ndog dog three");
        assert_eq!(n, 3);
    }

    #[test]
    fn a_pattern_that_can_match_nothing_replaces_only_what_it_found() {
        let re = Regex::new(r"\d*").unwrap();
        assert_eq!(search_in("a1b", &re).len(), 1);
        assert_eq!(replace_line("a1b", &re, "N", true), "aNb");
        assert_eq!(replace_line("a1b", &re, "N", false), "aNb");
    }

    #[test]
    fn regex_replacements_use_groups_and_literal_ones_do_not() {
        let mk = |regex: bool, q: &str| {
            build_regex(&SearchOptions {
                query: q.into(),
                regex,
                case_sensitive: true,
                whole_word: false,
            })
            .unwrap()
        };
        assert_eq!(
            replace_line("ab12", &mk(true, r"([a-z]+)(\d+)"), "$2$1", true),
            "12ab"
        );
        assert_eq!(replace_line("a.b", &mk(false, "."), "$1", false), "a$1b");
    }

    #[test]
    fn top_level_drops_children_and_duplicates() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            top_level(&v(&["a", "a/b.tex", "a", "ab.tex", "c/d"])),
            v(&["a", "ab.tex", "c/d"])
        );
    }

    #[test]
    fn plans_moves_and_refuses_clashes_and_cycles() {
        let d = crate::test_support::tempdir().unwrap();
        touch(d.path(), "a.tex", "");
        touch(d.path(), "chapters/a.tex", "");
        touch(d.path(), "chapters/b.tex", "");
        touch(d.path(), "figs/x.png", "");
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let plan = plan_moves(d.path(), &v(&["chapters/b.tex", "figs"]), "").unwrap();
        assert_eq!(
            plan,
            [
                Moved {
                    from: "chapters/b.tex".into(),
                    to: "b.tex".into()
                },
                // figs already sits in the root: nothing to do for it.
            ]
        );
        assert!(
            plan_moves(d.path(), &v(&["a.tex"]), "chapters").is_err(),
            "name taken"
        );
        assert!(
            plan_moves(d.path(), &v(&["chapters"]), "chapters/sub").is_err(),
            "into itself"
        );
        assert!(
            plan_moves(d.path(), &v(&["../x"]), "").is_err(),
            "escapes the project"
        );
    }

    #[test]
    fn trash_and_restore_round_trip() {
        let d = crate::test_support::tempdir().unwrap();
        touch(d.path(), "chapters/one.tex", "one");
        touch(d.path(), "chapters/two.tex", "two");
        touch(d.path(), "refs.bib", "bib");
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let batch =
            trash_into(d.path(), &v(&["chapters", "chapters/one.tex", "refs.bib"])).unwrap();
        assert_eq!(batch.paths, v(&["chapters", "refs.bib"]));
        assert!(!d.path().join("chapters").exists());
        assert!(!d.path().join("refs.bib").exists());
        // Listed for "Recently deleted" until it's restored, also after a restart (it's on disk).
        assert_eq!(batches_in(d.path()), vec![batch.clone()]);
        let back = restore_from(d.path(), &batch.id).unwrap();
        assert!(batches_in(d.path()).is_empty());
        assert_eq!(back, v(&["chapters", "refs.bib"]));
        assert_eq!(
            std::fs::read_to_string(d.path().join("chapters/two.tex")).unwrap(),
            "two"
        );
        assert!(!d.path().join(TRASH_DIR).join(&batch.id).exists());
    }

    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_utf8_file_is_trashed_and_restored_exactly() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = crate::test_support::tempdir().unwrap();
        let name = OsStr::from_bytes(b"bad\xff.tex");
        std::fs::create_dir(d.path().join("ch")).unwrap();
        std::fs::write(d.path().join("ch").join(name), "x").unwrap();
        let rel = PathBuf::from("ch").join(name);
        let batch = trash_into_os(d.path(), std::slice::from_ref(&rel)).unwrap();
        assert!(!d.path().join(&rel).exists());
        assert!(
            batch.paths[0].starts_with('\0'),
            "a non-UTF-8 name is persisted losslessly: {:?}",
            batch.paths
        );
        assert_eq!(batch.exact_paths(), vec![rel.clone()]);
        assert_eq!(batches_in(d.path()).len(), 1);
        let back = restore_from_exact(d.path(), &batch.id).unwrap();
        assert_eq!(back, vec![rel.clone()]);
        assert_eq!(std::fs::read(d.path().join(&rel)).unwrap(), b"x");
    }

    #[test]
    fn restore_refuses_when_the_path_is_taken_again() {
        let d = crate::test_support::tempdir().unwrap();
        touch(d.path(), "a.tex", "old");
        let batch = trash_into(d.path(), &["a.tex".to_string()]).unwrap();
        touch(d.path(), "a.tex", "new");
        assert!(restore_from(d.path(), &batch.id).is_err());
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.tex")).unwrap(),
            "new"
        );
        assert!(restore_from(d.path(), "../etc").is_err());
    }

    #[test]
    fn purge_removes_only_old_batches() {
        let d = crate::test_support::tempdir().unwrap();
        let day = 24 * 60 * 60 * 1000u128;
        let now = 100 * day;
        for id in [now - 8 * day, now - day] {
            touch(d.path(), &format!("{TRASH_DIR}/{id}/x.tex"), "");
        }
        assert_eq!(purge_in(d.path(), 7, now), 1);
        assert!(
            d.path()
                .join(TRASH_DIR)
                .join((now - day).to_string())
                .exists()
        );
    }

    #[test]
    fn unused_files_ignores_referenced_ones() {
        let files: Vec<lemmata_project::RelPath> = [
            "main.tex",
            "chapters/a.tex",
            "chapters/b.tex",
            "figs/x.png",
            "figs/old.png",
            "refs.bib",
            "notes.txt",
        ]
        .iter()
        .map(|s| lemmata_project::RelPath::parse(s).unwrap())
        .collect();
        let sources =
            vec!["\\input{chapters/a}\\includegraphics{x}\\addbibresource{refs.bib}".to_string()];
        let unused: Vec<String> = unused_in_exact(&files, &sources, "main.tex")
            .iter()
            .map(|p| p.as_path().to_string_lossy().into_owned())
            .collect();
        assert_eq!(unused, ["chapters/b.tex", "figs/old.png"]);
    }

    #[test]
    fn search_reports_character_ranges() {
        let re = build_regex(&SearchOptions {
            query: "größe".into(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
        })
        .unwrap();
        let m = search_in("Die Größe und GRÖSSE\nnichts", &re);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].ranges, vec![(4, 9)]);
    }

    #[test]
    fn whole_word_and_literal() {
        let re = build_regex(&SearchOptions {
            query: "a.b".into(),
            regex: false,
            case_sensitive: true,
            whole_word: true,
        })
        .unwrap();
        assert_eq!(search_in("a.b axb xa.b", &re)[0].ranges, vec![(0, 3)]);
    }

    /// A broad pattern on a long line is bounded by the cap: ranges stop at it, and the
    /// offsets stay character offsets, not byte ones.
    #[test]
    fn capped_search_bounds_ranges_on_a_long_line() {
        let re = regex::Regex::new("ä").unwrap();
        let line = "ä".repeat(50_000);
        let (m, truncated) = search_in_capped(&line, &re, 10);
        assert!(truncated);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].ranges.len(), 10);
        assert_eq!(m[0].ranges[9], (9, 10));
        // Uncapped, every match is found and the offsets are still characters.
        let all = search_in(&line, &re);
        assert_eq!(all[0].ranges.len(), 50_000);
        assert_eq!(all[0].ranges[49_999], (49_999, 50_000));
        // The cap stops after that many matching lines.
        let (m, truncated) = search_in_capped("x\nx\nx", &regex::Regex::new("x").unwrap(), 2);
        assert_eq!(m.len(), 2);
        assert!(truncated);
    }

    #[test]
    fn rewrites_references_keeping_style() {
        let text = "\\input{chapters/intro}\n\\include{chapters/intro.tex}\n\\input{chapters/intro2}\n\\includegraphics[width=3cm]{./figures/a}";
        let out = rewrite_references(text, "chapters/intro.tex", "chapters/introduction.tex");
        assert_eq!(
            out.lines().next().unwrap(),
            "\\input{chapters/introduction}"
        );
        assert_eq!(
            out.lines().nth(1).unwrap(),
            "\\include{chapters/introduction.tex}"
        );
        assert_eq!(out.lines().nth(2).unwrap(), "\\input{chapters/intro2}");
        let fig = rewrite_references(text, "figures/a.png", "figures/b.png");
        assert!(
            fig.ends_with("\\includegraphics[width=3cm]{./figures/b}"),
            "{fig}"
        );
        // Moving a folder follows the files named inside it, and only those.
        let moved = rewrite_references(text, "figures", "assets/figures");
        assert!(moved.ends_with("{./assets/figures/a}"), "{moved}");
        assert_eq!(
            rewrite_references("\\input{figures2/x}", "figures", "f"),
            "\\input{figures2/x}"
        );
    }

    #[test]
    fn rejects_escaping_paths() {
        assert!(safe_rel("../x").is_err());
        assert!(safe_rel("/etc/passwd").is_err());
        assert!(safe_rel("a/../../b").is_err());
        assert!(safe_rel("chapters/a.tex").is_ok());
    }

    #[test]
    fn copies_folders_recursively() {
        let d = crate::test_support::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("a/b")).unwrap();
        std::fs::write(d.path().join("a/b/x.tex"), "x").unwrap();
        copy_dir(&d.path().join("a"), &d.path().join("copy")).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("copy/b/x.tex")).unwrap(),
            "x"
        );
    }

    fn written() -> Written {
        Written::default()
    }

    #[test]
    fn ignores_our_own_writes_but_not_other_edits() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let f = root.join("main.tex");
        std::fs::write(&f, "ours").unwrap();
        let w = written();
        w.lock_safe().insert(f.clone(), hash_bytes(b"ours"));
        assert_eq!(
            classify(&root, ".lemmata/build", &w, std::slice::from_ref(&f)),
            Changes::default()
        );
        // Someone else edits it.
        std::fs::write(&f, "theirs").unwrap();
        let c = classify(&root, ".lemmata/build", &w, &[f]);
        assert_eq!(c.changed, [PathBuf::from("main.tex")]);
        assert!(c.removed.is_empty());
    }

    #[test]
    fn reading_a_file_or_folder_is_not_a_change() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("ch")).unwrap();
        std::fs::write(root.join("main.tex"), "a").unwrap();
        let mut seen = std::collections::HashMap::new();
        let mut run = |changed: &[&str], removed: &[&str]| {
            let mut c = Changes {
                changed: changed.iter().map(PathBuf::from).collect(),
                removed: removed.iter().map(PathBuf::from).collect(),
                ..Changes::default()
            };
            drop_unchanged(&root, &mut seen, &mut c);
            c.changed
        };
        // The first sight of each is reported, opening them again is not.
        assert_eq!(
            run(&["ch", "main.tex"], &[]),
            ["ch", "main.tex"].map(PathBuf::from)
        );
        assert!(run(&["ch", "main.tex"], &[]).is_empty());
        std::fs::write(root.join("main.tex"), "b").unwrap();
        assert_eq!(
            run(&["ch", "main.tex"], &[]),
            ["main.tex"].map(PathBuf::from)
        );
        // Another same-length write within the same timestamp tick, as on CI's disks.
        let when = std::fs::metadata(root.join("main.tex"))
            .unwrap()
            .modified()
            .unwrap();
        std::fs::write(root.join("main.tex"), "c").unwrap();
        std::fs::File::options()
            .write(true)
            .open(root.join("main.tex"))
            .unwrap()
            .set_modified(when)
            .unwrap();
        assert_eq!(run(&["main.tex"], &[]), ["main.tex"].map(PathBuf::from));
        assert!(run(&["main.tex"], &[]).is_empty());
        // A folder deleted and made again counts as new.
        assert!(run(&[], &["ch"]).is_empty());
        assert_eq!(run(&["ch"], &[]), ["ch"].map(PathBuf::from));
    }

    #[test]
    fn reports_a_deleted_folder_once() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let gone = [root.join("chapters"), root.join("chapters/a.tex")];
        let c = classify(&root, ".lemmata/build", &written(), &gone);
        assert_eq!(c.removed, [PathBuf::from("chapters")]);
        assert!(c.changed.is_empty());
    }

    #[test]
    fn skips_hidden_temp_files_and_the_build_folder_by_whole_segment() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        for rel in [
            ".main.tex.lemmata-tmp",
            ".git/HEAD",
            "build/main.pdf",
            "build2/x.tex",
        ] {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x").unwrap();
        }
        let all: Vec<PathBuf> = [
            ".main.tex.lemmata-tmp",
            ".git/HEAD",
            "build/main.pdf",
            "build2/x.tex",
        ]
        .iter()
        .map(|r| root.join(r))
        .collect();
        let c = classify(&root, "build", &written(), &all);
        // "build2" is not the build folder, even though its name starts with it.
        assert_eq!(c.changed, [PathBuf::from("build2/x.tex")]);
        // An empty output folder name must not hide everything.
        assert_eq!(
            classify(&root, "", &written(), &all[3..]).changed,
            [PathBuf::from("build2/x.tex")]
        );
    }

    #[test]
    fn git_state_and_shared_comments_are_flagged_not_listed() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let at = |rels: &[&str]| -> Vec<PathBuf> { rels.iter().map(|r| root.join(r)).collect() };
        let c = classify(
            &root,
            "build",
            &written(),
            &at(&[".git/index", ".git/objects/ab/cd"]),
        );
        assert!(c.git && !c.comments);
        assert!(c.changed.is_empty() && c.removed.is_empty());
        let c = classify(&root, "build", &written(), &at(&[".git/refs/heads/main"]));
        assert!(c.git);
        let c = classify(
            &root,
            "build",
            &written(),
            &at(&[".git/objects/ab/cd", ".git/index.lock"]),
        );
        assert!(!c.git, "objects and lock files are not status changes");
        let c = classify(
            &root,
            "build",
            &written(),
            &at(&[".lemmata/comments/t1.json"]),
        );
        assert!(c.comments && !c.git && c.changed.is_empty());
    }

    #[test]
    fn ignores_git_node_modules_and_the_build_folder_without_touching_disk() {
        let d = crate::test_support::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        // None of these exist: a deleted file would otherwise count as removed.
        let all: Vec<PathBuf> = [
            ".git/index.lock",
            "node_modules/pkg/index.js",
            "web/node_modules/x.js",
            "out/main.pdf",
            "src/main.tex",
        ]
        .iter()
        .map(|r| root.join(r))
        .collect();
        let c = classify(&root, "./out/", &written(), &all);
        assert!(c.changed.is_empty());
        assert_eq!(c.removed, [PathBuf::from("src/main.tex")]);
    }

    fn mk_project(root: &Path) -> lemmata_project::Project {
        touch(root, "ch/main.tex", "\\documentclass{article}");
        touch(root, "ch/other.tex", "\\documentclass{article}");
        let mut p = lemmata_project::Project::open(root).unwrap();
        p.main = PathBuf::from("ch/main.tex");
        p.config.main = Some("ch/main.tex".into());
        p.config.targets = vec![
            lemmata_project::Target {
                name: "slides".into(),
                main: "ch/other.tex".into(),
                engine: None,
            },
            lemmata_project::Target {
                name: "paper".into(),
                main: "chapters/x.tex".into(),
                engine: None,
            },
        ];
        p
    }

    #[test]
    fn renaming_a_folder_repoints_main_and_targets() {
        let d = crate::test_support::tempdir().unwrap();
        let mut p = mk_project(d.path());
        assert!(repoint_config(&mut p, Path::new("ch"), Path::new("text")));
        assert_eq!(p.main, Path::new("text/main.tex"));
        assert_eq!(p.config.main.as_deref(), Some("text/main.tex"));
        assert_eq!(p.config.targets[0].main, "text/other.tex");
        // "chapters" merely starts with "ch": not inside it.
        assert_eq!(p.config.targets[1].main, "chapters/x.tex");
        assert!(!repoint_config(
            &mut p,
            Path::new("figs"),
            Path::new("pics")
        ));
        // Renaming the main file itself works too.
        assert!(repoint_config(
            &mut p,
            Path::new("text/main.tex"),
            Path::new("text/paper.tex")
        ));
        assert_eq!(p.config.main.as_deref(), Some("text/paper.tex"));
    }

    /// A save started for one project lands there even after another project opened.
    #[test]
    fn a_save_lands_in_its_own_project() {
        let d = crate::test_support::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        touch(&a, "main.tex", "\\documentclass{article}");
        touch(&b, "main.tex", "\\documentclass{article}");
        let dirs = crate::Dirs {
            resources: d.path().into(),
            data: d.path().into(),
            cache: d.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, b.to_string_lossy().into_owned(), false)
            .unwrap();
        let a = lemmata_project::canonical(&a).unwrap();
        shell
            .write_text(&a, "ch/x.tex".into(), "from a".into(), None)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(a.join("ch/x.tex")).unwrap(),
            "from a"
        );
        assert!(!b.join("ch").exists());
    }

    /// A move whose reference can't be rewritten still happens, and says so by its count.
    #[cfg(unix)]
    #[test]
    fn a_move_stands_when_a_reference_cant_be_updated() {
        use std::os::unix::fs::PermissionsExt;
        let d = crate::test_support::tempdir().unwrap();
        let r = d.path().join("p");
        touch(&r, "main.tex", "\\documentclass{article}\\input{sub/chap}");
        touch(&r, "intro.tex", "x");
        touch(&r, "sub/chap.tex", "\\input{intro}");
        std::fs::create_dir(r.join("ch")).unwrap();
        let dirs = crate::Dirs {
            resources: d.path().into(),
            data: d.path().into(),
            cache: d.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, r.to_string_lossy().into_owned(), false)
            .unwrap();
        // sub/ is read-only: the rewrite of sub/chap.tex can't be saved there.
        std::fs::set_permissions(r.join("sub"), std::fs::Permissions::from_mode(0o555)).unwrap();
        let moved = shell.move_paths(vec!["intro.tex".into()], "ch".into(), true);
        std::fs::set_permissions(r.join("sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            moved.unwrap().len(),
            1,
            "the move is reported, so the app follows it"
        );
        assert!(r.join("ch/intro.tex").exists() && !r.join("intro.tex").exists());
        assert_eq!(
            std::fs::read_to_string(r.join("sub/chap.tex")).unwrap(),
            "\\input{intro}"
        );
    }

    /// M1: a non-UTF-8 name can't be written in the source, so a move that asks for reference
    /// updating must still be reported as done and return the exact paths: the file moved.
    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn moving_a_non_utf8_name_reports_the_move() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = crate::test_support::tempdir().unwrap();
        let r = d.path().join("p");
        std::fs::create_dir_all(&r).unwrap();
        let r = lemmata_project::canonical(&r).unwrap();
        touch(&r, "main.tex", "\\documentclass{article}");
        let name = OsStr::from_bytes(b"bad\xff.tex");
        std::fs::write(r.join(name), "original").unwrap();
        std::fs::create_dir(r.join("ch")).unwrap();
        let dirs = crate::Dirs {
            resources: d.path().into(),
            data: d.path().into(),
            cache: d.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, r.to_string_lossy().into_owned(), false)
            .unwrap();
        let moved = shell
            .move_paths_os(&[PathBuf::from(name)], Path::new("ch"), true)
            .unwrap();
        assert_eq!(
            moved,
            [(PathBuf::from(name), Path::new("ch").join(name))],
            "the exact paths, so the app follows the move"
        );
        assert!(!r.join(name).exists());
        assert_eq!(std::fs::read(r.join("ch").join(name)).unwrap(), b"original");
    }

    /// F10: a file whose name isn't UTF-8 can only reach the UI in lossy form. Every
    /// operation on that form must refuse instead of touching another file.
    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_utf8_name_is_never_acted_on_through_its_lossy_form() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = crate::test_support::tempdir().unwrap();
        let r = d.path().join("p");
        std::fs::create_dir_all(&r).unwrap();
        let r = lemmata_project::canonical(&r).unwrap();
        touch(&r, "main.tex", "\\documentclass{article}");
        touch(&r, "notes.tex", "notes");
        let bad = r.join(OsStr::from_bytes(b"bad\xff.tex"));
        std::fs::write(&bad, "original").unwrap();
        // What the tree or a dialog could show: the invalid byte becomes U+FFFD.
        let lossy = "bad\u{FFFD}.tex";
        assert!(!r.join(lossy).exists());

        let dirs = crate::Dirs {
            resources: d.path().into(),
            data: d.path().into(),
            cache: d.path().into(),
            home: None,
        };
        let shell = crate::Shell::new(dirs, std::sync::Arc::new(|_| {}));
        shell
            .open_project(1, r.to_string_lossy().into_owned(), false)
            .unwrap();

        let refuses = |e: String| {
            assert!(e.contains("isn't valid UTF-8"), "{e}");
            assert!(e.contains("bad\\xff.tex"), "it names the real file: {e}");
        };

        // Write through the mangled name: refused, nothing created, real file unchanged.
        refuses(
            shell
                .write_text(&r, lossy.into(), "hijacked".into(), None)
                .unwrap_err(),
        );
        assert!(!r.join(lossy).exists());
        assert_eq!(std::fs::read(&bad).unwrap(), b"original");

        // Rename: refused, nothing moved.
        refuses(
            shell
                .rename_path(lossy.into(), "renamed.tex".into(), false)
                .unwrap_err(),
        );
        assert!(bad.exists() && !r.join("renamed.tex").exists());

        // Trash, move plans and reads: refused, file still there.
        refuses(shell.trash_paths(vec![lossy.into()]).unwrap_err());
        refuses(plan_moves(&r, &[lossy.into()], "").unwrap_err());
        refuses(shell.read_text(lossy.into()).unwrap_err());
        assert!(bad.exists());

        // Even when a file with the lossy name exists, both names are ambiguous and
        // neither is touched.
        std::fs::write(r.join(lossy), "look-alike").unwrap();
        refuses(
            shell
                .write_text(&r, lossy.into(), "hijacked".into(), None)
                .unwrap_err(),
        );
        assert_eq!(
            std::fs::read_to_string(r.join(lossy)).unwrap(),
            "look-alike"
        );
        assert_eq!(std::fs::read(&bad).unwrap(), b"original");

        // Everything else keeps working: edit, rename, trash and restore.
        shell
            .write_text(&r, "notes.tex".into(), "edited".into(), None)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(r.join("notes.tex")).unwrap(),
            "edited"
        );
        shell
            .rename_path("notes.tex".into(), "notes-2.tex".into(), false)
            .unwrap();
        assert!(r.join("notes-2.tex").exists());
        let batch = shell.trash_paths(vec!["notes-2.tex".into()]).unwrap();
        shell.restore_trash(batch.id).unwrap();
        assert!(r.join("notes-2.tex").exists());
    }

    /// The watcher must not publish a lossy path the app would then reload or save.
    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_watcher_lists_non_utf8_names_exactly() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = crate::test_support::tempdir().unwrap();
        let f = d.path().join(OsStr::from_bytes(b"bad\xff.tex"));
        std::fs::write(&f, "x").unwrap();
        let written: Written = Default::default();
        // Shown escaped for a label, but kept as the exact bytes for the app to address.
        let c = classify(d.path(), "", &written, &[f]);
        assert_eq!(
            c.changed,
            [PathBuf::from(OsStr::from_bytes(b"bad\xff.tex"))]
        );
        assert!(c.removed.is_empty());
    }

    #[test]
    fn case_only_rename_works_and_other_clashes_are_refused() {
        let d = crate::test_support::tempdir().unwrap();
        let r = d.path();
        touch(r, "Intro.tex", "intro");
        rename_on_disk(
            &r.join("Intro.tex"),
            &r.join("intro.tex"),
            Path::new("intro.tex"),
        )
        .unwrap();
        let names: Vec<_> = std::fs::read_dir(r)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["intro.tex"]);
        assert_eq!(
            std::fs::read_to_string(r.join("intro.tex")).unwrap(),
            "intro"
        );

        // A different file that exists is never overwritten.
        touch(r, "a.tex", "a");
        touch(r, "b.tex", "b");
        let e = rename_on_disk(&r.join("a.tex"), &r.join("b.tex"), Path::new("b.tex")).unwrap_err();
        assert_eq!(e, "b.tex already exists.");
        // On a case-sensitive file system these are two files, so also a clash.
        touch(r, "X.tex", "1");
        if r.join("x.tex").exists() {
            // Case-insensitive: that is the same file, so no clash.
            assert!(rename_on_disk(&r.join("X.tex"), &r.join("x.tex"), Path::new("x.tex")).is_ok());
        } else {
            touch(r, "x.tex", "2");
            assert!(
                rename_on_disk(&r.join("X.tex"), &r.join("x.tex"), Path::new("x.tex")).is_err()
            );
        }
    }

    fn opts(q: &str) -> Regex {
        build_regex(&SearchOptions {
            query: q.into(),
            regex: false,
            case_sensitive: true,
            whole_word: false,
        })
        .unwrap()
    }

    fn target(path: &str, lines: &[u32]) -> ReplaceTarget {
        ReplaceTarget {
            path: path.into(),
            lines: lines.to_vec(),
        }
    }

    /// A project in `root` with a main file beside the test's own files.
    fn article(root: &Path) -> lemmata_project::Project {
        touch(root, "main.tex", "\\documentclass{article}");
        lemmata_project::Project::open(root).unwrap()
    }

    #[test]
    fn replace_writes_nothing_when_one_target_cannot_be_read() {
        let d = crate::test_support::tempdir().unwrap();
        touch(d.path(), "a.tex", "cat\n");
        let targets = vec![target("a.tex", &[1]), target("missing.tex", &[1])];
        assert!(
            replace_across(
                &article(d.path()),
                &opts("cat"),
                "dog",
                false,
                targets,
                None
            )
            .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.tex")).unwrap(),
            "cat\n"
        );
    }

    #[test]
    fn replace_skips_lines_that_no_longer_match() {
        let d = crate::test_support::tempdir().unwrap();
        touch(d.path(), "a.tex", "cat\nbird\ncat\n");
        // Line 2 changed since the search, and line 9 is gone.
        let targets = vec![target("a.tex", &[1, 2, 9])];
        let n = replace_across(
            &article(d.path()),
            &opts("cat"),
            "dog",
            false,
            targets,
            None,
        )
        .unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.tex")).unwrap(),
            "dog\nbird\ncat\n"
        );
        // No hidden temp file is left behind.
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_failed_trash_move_puts_the_earlier_ones_back() {
        let d = crate::test_support::tempdir().unwrap();
        let r = d.path();
        touch(r, "a.tex", "a");
        touch(r, "c.tex", "c");
        let t = r.join("trash");
        let pairs = [
            (r.join("a.tex"), t.join("a.tex")),
            (r.join("gone.tex"), t.join("gone.tex")),
            (r.join("c.tex"), t.join("c.tex")),
        ];
        assert!(move_all(&pairs, "to the trash").is_err());
        assert_eq!(std::fs::read_to_string(r.join("a.tex")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(r.join("c.tex")).unwrap(), "c");
        assert!(!t.join("a.tex").exists());
    }

    #[cfg(unix)]
    #[test]
    fn purge_in_ignores_symlinked_trash_directory() {
        let proj = crate::test_support::tempdir().unwrap();
        let outside = crate::test_support::tempdir().unwrap();
        let victim = outside.path().join("1000");
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("important.txt"), "keep").unwrap();
        std::fs::create_dir_all(proj.path().join(".lemmata")).unwrap();
        std::os::unix::fs::symlink(outside.path(), proj.path().join(".lemmata/trash")).unwrap();
        assert_eq!(purge_in(proj.path(), 0, u128::MAX), 0);
        assert!(victim.join("important.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn trash_into_and_trash_path_refuse_symlink_escapes() {
        let proj = crate::test_support::tempdir().unwrap();
        let outside = crate::test_support::tempdir().unwrap();
        let root = proj.path();
        touch(root, "main.tex", "\\documentclass{article}\n");
        let external_file = outside.path().join("important.txt");
        std::fs::write(&external_file, "secret").unwrap();

        // 1. Symlinked .lemmata/trash -> outside dir must fail without writing to outside.
        std::fs::create_dir_all(root.join(".lemmata")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join(".lemmata/trash")).unwrap();
        assert!(trash_into(root, &["main.tex".into()]).is_err());
        assert!(root.join("main.tex").is_file());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
        std::fs::remove_file(root.join(".lemmata/trash")).unwrap();

        // 2. Symlinked parent directory -> outside dir must refuse trashing children inside it.
        std::os::unix::fs::symlink(outside.path(), root.join("linked_dir")).unwrap();
        assert!(trash_into(root, &["linked_dir/important.txt".into()]).is_err());
        assert!(external_file.is_file());

        // 3. Shell::trash_path must also refuse linked_dir/important.txt when untrusted.
        let data = crate::test_support::tempdir().unwrap();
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
            .open_project(1, root.to_string_lossy().into_owned(), false)
            .unwrap();
        assert!(shell.trash_path("linked_dir/important.txt".into()).is_err());
        assert!(external_file.is_file());

        // 4. Trashing a symlink entry itself (direct child of root) still works without touching target.
        std::os::unix::fs::symlink(&external_file, root.join("link.tex")).unwrap();
        trash_into(root, &["link.tex".into()]).unwrap();
        assert!(root.join("link.tex").symlink_metadata().is_err());
        assert_eq!(std::fs::read_to_string(&external_file).unwrap(), "secret");
    }

    /// BUG-048: `reference_names` must use `strip_ext` so trailing slashes neither corrupt stems
    /// nor panic on UTF-8 char boundaries.
    #[test]
    fn reference_names_handles_trailing_slashes_and_utf8() {
        assert_eq!(
            reference_names("chapters/a.tex"),
            vec!["chapters/a.tex", "chapters/a"]
        );
        assert_eq!(reference_names("chapters/a.tex/"), vec!["chapters/a.tex/"]);
        assert_eq!(reference_names("é.tex"), vec!["é.tex", "é"]);
        assert_eq!(reference_names("é.tex/"), vec!["é.tex/"]);
        // Calling `rewrite_references` with a trailing-slash non-ASCII path must not panic.
        assert_eq!(
            rewrite_references("\\input{é}\n", "é.tex/", "new.tex/"),
            "\\input{é}\n"
        );
    }

    /// BUG-132: `is_same_file` uses full Unicode case-folding plus canonical/inode identity.
    #[cfg(unix)]
    #[test]
    fn is_same_file_handles_unicode_case_fold_and_distinct_files() {
        let d = crate::test_support::tempdir().unwrap();
        let upper = d.path().join("Übung.tex");
        let lower = d.path().join("übung.tex");
        let other = d.path().join("other.tex");
        std::fs::write(&upper, "a").unwrap();

        // On case-sensitive filesystems, simulate a case-insensitive FS via hard link; on
        // case-insensitive filesystems (macOS APFS), `lower` already refers to `upper`.
        let case_insensitive = match std::fs::hard_link(&upper, &lower) {
            Ok(()) => false,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => true,
            Err(e) => panic!("hard_link upper -> lower failed: {e}"),
        };
        std::fs::hard_link(&upper, &other).unwrap();
        assert!(
            is_same_file(&upper, &lower),
            "Unicode case-only rename of same inode must be recognized as same file"
        );
        assert!(
            !is_same_file(&upper, &other),
            "different filenames sharing an inode must not silently overwrite each other"
        );

        // Two distinct files on a case-sensitive FS differing only by Unicode case are NOT the same file.
        if !case_insensitive {
            std::fs::remove_file(&lower).unwrap();
            std::fs::write(&lower, "b").unwrap();
            assert!(!is_same_file(&upper, &lower));
        }
    }

    #[test]
    fn reference_line_regexes_are_hoisted_in_lazy_lock() {
        // BUG-125: `import_regex` and `bib_list_regex` are compiled once via `LazyLock`.
        assert!(std::ptr::eq(import_regex(), import_regex()));
        assert!(std::ptr::eq(bib_list_regex(), bib_list_regex()));
        let re = reference_regex("chapters/a.tex");
        assert!(matches_reference_line(
            r"\import{chapters/}{a}",
            &re,
            "chapters/a.tex",
            &reference_names("chapters/a.tex")
        ));
        let re_bib = reference_regex("refs.bib");
        assert!(matches_reference_line(
            r"\bibliography{other, refs}",
            &re_bib,
            "refs.bib",
            &reference_names("refs.bib")
        ));
    }
}
