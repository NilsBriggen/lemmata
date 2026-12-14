//! Exporting a project as a zip: the whole source tree, or an arXiv-ready
//! bundle. Shared by the app and the `lemmata` command.

use crate::{Engine, Project};
use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Drops the `\\?\` prefix Windows puts on verbatim paths, so they compare
/// equal to the plain `C:\...` form latexmk writes in the `.fls` file.
fn plain(p: &Path) -> PathBuf {
    match p.to_str() {
        Some(s) => PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(s)),
        // No exact text form: leave the path as it is rather than re-parse a
        // lossy string into a different name (F10).
        None => p.to_path_buf(),
    }
}

/// Project files the last build read, from latexmk's `.fls` recorder file.
pub fn used_files(fls: &str, root: &Path, outdir: &str) -> BTreeSet<PathBuf> {
    let root_lex = plain(root);
    let root_canon = crate::canonical(&root_lex).unwrap_or_else(|_| root_lex.clone());
    let pwd_lex = fls
        .lines()
        .find_map(|l| l.strip_prefix("PWD "))
        .map(|p| plain(Path::new(p)))
        .unwrap_or_else(|| root_lex.clone());
    let pwd_canon = crate::canonical(&pwd_lex).unwrap_or_else(|_| pwd_lex.clone());
    let pwd_matches_root = pwd_canon == root_canon;

    let clean_rel = |rel: &Path| -> Option<PathBuf> {
        // "/project/../secret" starts with the project but is outside it.
        if rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return None;
        }
        // Normalise "./chapters/a.tex" and skip build output.
        let rel: PathBuf = rel
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect();
        // Whole path components: "build" must not match "buildings.tex".
        let in_outdir = !outdir.is_empty() && rel.starts_with(outdir);
        // A name that isn't UTF-8 can't be written as a zip entry faithfully:
        // it is left out rather than exported under a different name (F10).
        let exact = rel.to_str();
        (!in_outdir && exact.is_some_and(|text| !text.starts_with('.') && !text.is_empty()))
            .then_some(rel)
    };

    fls.lines()
        .filter_map(|l| l.strip_prefix("INPUT "))
        .filter_map(|p| {
            let p = plain(Path::new(p));
            if !p.is_absolute() {
                // Relative INPUT paths resolve against canonicalized PWD (`BUG-064`).
                let abs = pwd_canon.join(&p);
                if let Ok(rel) = abs.strip_prefix(&root_canon) {
                    return clean_rel(rel);
                }
                if let Ok(rel) = pwd_lex.join(&p).strip_prefix(&root_lex) {
                    return clean_rel(rel);
                }
                return None;
            }
            if let Ok(rel) = p.strip_prefix(&root_canon) {
                return clean_rel(rel);
            }
            if let Ok(rel) = p.strip_prefix(&root_lex) {
                return clean_rel(rel);
            }
            if pwd_matches_root && let Ok(rel) = p.strip_prefix(&pwd_lex) {
                return clean_rel(rel);
            }
            // Fallback when an absolute INPUT reaches the project through another symlink.
            if !p
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
                && let (Some(parent), Some(name)) = (p.parent(), p.file_name())
                && let Ok(parent_canon) = crate::canonical(parent)
                && let Ok(rel) = parent_canon.join(name).strip_prefix(&root_canon)
            {
                return clean_rel(rel);
            }
            if let Ok(canon) = crate::canonical(&p)
                && let Ok(rel) = canon.strip_prefix(&root_canon)
            {
                return clean_rel(rel);
            }
            None
        })
        .collect()
}

/// Removes `%` comments (keeping `\%`), dropping lines that were only a comment.
/// Verbatim code, `\verb`, `\url` and `\href` are left alone, using the shared `CodeScanner`
/// (`BUG-146`). Also strips trailing comments after `\end{verbatim}` on the same line.
pub fn strip_comments(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    let mut scanner = crate::CodeScanner::default();
    for line in tex.lines() {
        match scanner.comment_start(line) {
            Some(0) => continue,
            // Keep the % so TeX still joins the lines as the author intended.
            Some(i) if line[..i].trim().is_empty() => continue,
            Some(i) => {
                out.push_str(&line[..i]);
                out.push('%');
            }
            None => out.push_str(line),
        }
        out.push('\n');
    }
    out
}

/// Every project file a backup needs: the whole tree except hidden files
/// and the build folder.
pub fn project_files(root: &Path, outdir: &str) -> Vec<String> {
    fn walk(entries: &[crate::Entry], out: &mut Vec<String>) {
        for e in entries {
            if e.is_dir {
                walk(&e.children, out);
            } else {
                out.push(e.path.clone());
            }
        }
    }
    let mut out = Vec::new();
    walk(&crate::tree(root, outdir), &mut out);
    out
}

/// A project file's bytes for an export. None for a name that isn't a plain path inside the
/// project (a `\` in a name on Linux, say), and for a link out of a project the user hasn't
/// trusted: a project from elsewhere could link to a private file, which would then be sent out.
fn export_bytes(p: &Project, rel: &str) -> Result<Option<Vec<u8>>, String> {
    let Some(rel) = lemmata_env::fs::inside_rel(&rel.replace(std::path::MAIN_SEPARATOR, "/"))
    else {
        return Ok(None);
    };
    let path = p.root.join(&rel);
    if !lemmata_env::fs::may_read(&p.root, p.trusted, &path) {
        return Ok(None);
    }
    lemmata_env::fs::read(path)
        .map(Some)
        .map_err(|e| format!("{}: {e}", rel.display()))
}

fn io(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub struct Destination {
    pub path: PathBuf,
    staged: lemmata_env::fs::Staged,
}

impl Destination {
    pub fn create(path: &Path) -> Result<(Self, std::fs::File), String> {
        let (staged, file) = lemmata_env::fs::stage_file(path).map_err(io)?;
        Ok((
            Self {
                path: path.to_path_buf(),
                staged,
            },
            file,
        ))
    }

    pub fn temp_path(&self) -> &Path {
        self.staged.temp_path()
    }

    pub fn finish(self) -> Result<(), String> {
        self.staged.commit().map(|_| ()).map_err(io)
    }
}

pub fn atomic_copy(source: &Path, dest: &Path) -> Result<(), String> {
    lemmata_env::fs::copy_atomic(source, dest).map_err(io)
}

/// When `path` was last written.
fn mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// `t` as a zip entry's time (UTC; the format has no zone, and no year before 1980).
/// shortcut: without zip's `time` feature, so the days are counted here.
fn zip_time(t: std::time::SystemTime) -> Option<zip::DateTime> {
    let secs = i64::try_from(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()?;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970 to a calendar date (Howard Hinnant's civil_from_days).
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    zip::DateTime::from_date_and_time(
        u16::try_from(year).ok()?,
        month as u8,
        day as u8,
        (rest / 3600) as u8,
        (rest % 3600 / 60) as u8,
        (rest % 60) as u8,
    )
    .ok()
}

fn add(
    zip: &mut zip::ZipWriter<std::fs::File>,
    name: impl Into<String>,
    bytes: &[u8],
    modified: Option<std::time::SystemTime>,
) -> Result<(), String> {
    let mut opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    if let Some(t) = modified.and_then(zip_time) {
        opts = opts.last_modified_time(t);
    }
    zip.start_file(name.into(), opts).map_err(io)?;
    zip.write_all(bytes).map_err(io)
}

/// If `dest` resolves inside `root`, returns its normalized forward-slash relative path so
/// `zip_project` and `zip_arxiv_with` never include the output archive inside itself (`BUG-144`).
fn dest_rel_in_project(root: &Path, dest: &Path) -> Option<String> {
    let root_canon = crate::canonical(root).unwrap_or_else(|_| plain(root));
    let abs_dest = if dest.is_absolute() {
        dest.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(dest)
    };
    let resolved = if let (Some(parent), Some(name)) = (
        abs_dest.parent().filter(|p| !p.as_os_str().is_empty()),
        abs_dest.file_name(),
    ) {
        let parent_canon = crate::canonical(parent).unwrap_or_else(|_| plain(parent));
        parent_canon.join(name)
    } else {
        crate::canonical(&abs_dest).unwrap_or_else(|_| plain(&abs_dest))
    };
    let rel = resolved.strip_prefix(&root_canon).ok()?;
    let rel: PathBuf = rel
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    (!rel.as_os_str().is_empty()).then(|| {
        rel.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    })
}

/// Zips the whole project (not hidden files or the build folder), for a
/// backup or to share it. With `with_pdf`, the latest PDF is added too.
/// Returns the number of files written.
pub fn zip_project(p: &Project, dest: &Path, with_pdf: bool) -> Result<usize, String> {
    let (destination, file) = Destination::create(dest)?;
    let mut zip = zip::ZipWriter::new(file);
    let dest_rel = dest_rel_in_project(&p.root, &destination.path);
    let mut count = 0;
    // Names are compared case-insensitively: `Fig.png` and `fig.png` both in one zip overwrite
    // each other when extracted on a case-insensitive filesystem.
    let mut added: std::collections::HashSet<String> = std::collections::HashSet::new();
    for rel in project_files(&p.root, &p.config.outdir) {
        if dest_rel.as_deref() == Some(rel.as_str()) || !added.insert(rel.to_lowercase()) {
            continue;
        }
        let Some(bytes) = export_bytes(p, &rel)? else {
            continue;
        };
        add(&mut zip, &rel, &bytes, mtime(&p.root.join(&rel)))?;
        count += 1;
    }
    let pdf_path = p.pdf_path();
    if with_pdf
        && lemmata_env::fs::may_read(&p.root, p.trusted, &pdf_path)
        && let Ok(pdf) = lemmata_env::fs::read(&pdf_path)
    {
        let name = pdf_path
            .file_name()
            .map_or("main.pdf".into(), |n| n.to_string_lossy().into_owned());
        if added.insert(name.to_lowercase()) {
            add(&mut zip, name, &pdf, mtime(&pdf_path))?;
            count += 1;
        }
    }
    let file = zip.finish().map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    destination.finish()?;
    Ok(count)
}

/// How deep `\input` nesting may go before flattening gives up.
const MAX_DEPTH: usize = 32;

/// Replaces `\printbibliography` in a flattened file: biblatex output needs
/// its package, so the command and the .bbl stay.
const BIBLATEX_NOTE: &str = "% Lemmata: biblatex is kept as is; keep the .bbl next to this file.";

/// A flattened main file: its new text, the project files it absorbed (to
/// leave out of the zip), and whether the .bbl text replaced `\bibliography`.
#[derive(Debug)]
struct Flattened {
    text: String,
    inlined: BTreeSet<PathBuf>,
    bbl_used: bool,
}

/// `name` joined onto `base` (both relative to the project root), with `.`
/// and `..` folded. None for macros, absolute paths and paths that leave the
/// project, so an arXiv zip never holds files from outside it.
fn resolve(base: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['\\', '#']) {
        return None;
    }
    let mut out = PathBuf::new();
    for c in base.join(name).components() {
        match c {
            std::path::Component::Normal(s) => out.push(s),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The `{...}` argument at or after `p` in `s` (spaces allowed before it):
/// its text, and the index just past its closing `}`.
fn braced_arg(s: &str, p: usize) -> Option<(&str, usize)> {
    let trimmed = s[p..].trim_start_matches([' ', '\t']);
    let start = s.len() - trimmed.len();
    let body = trimmed.strip_prefix('{')?;
    let mut depth = 1;
    for (n, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&body[..n], start + 1 + n + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// The part of a subfile that `\subfile` prints: its document body, ignoring `%` comments.
fn subfile_body(text: &str) -> &str {
    const BEGIN: &str = "\\begin{document}";
    const END: &str = "\\end{document}";
    let mut offset = 0;
    let mut scanner = crate::CodeScanner::default();
    let mut start = None;
    let mut end = None;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let code = scanner.mask_line(line);
        if start.is_none()
            && let Some(k) = code.find(BEGIN)
        {
            start = Some(offset + k + BEGIN.len());
            if let Some(m) = code[k + BEGIN.len()..].find(END) {
                end = Some(offset + k + BEGIN.len() + m);
                break;
            }
        } else if start.is_some()
            && let Some(k) = code.find(END)
        {
            end = Some(offset + k);
            break;
        }
        offset += raw.len();
    }
    let s = start.unwrap_or(0);
    let e = end.unwrap_or(text.len());
    &text[s..e]
}

struct Flattener<'a> {
    read: &'a dyn Fn(&Path) -> Option<String>,
    bbl: Option<&'a str>,
    /// The main file's folder: `\import` paths are relative to it.
    top: PathBuf,
    /// Files being expanded, outermost first. Seeing one again is a cycle.
    stack: Vec<PathBuf>,
    inlined: BTreeSet<PathBuf>,
    bbl_used: bool,
}

impl Flattener<'_> {
    /// `text`, a file in folder `base`, with its inputs expanded. Comments and
    /// verbatim parts are copied as they are.
    fn expand(&mut self, text: &str, base: &Path) -> Result<String, String> {
        let mut out = String::with_capacity(text.len());
        let mut scanner = crate::CodeScanner::default();
        // Line by line with the original terminators kept: a flattened file must not turn CRLF
        // into LF, gain a final newline or lose a trailing blank line.
        for raw in text.split_inclusive('\n') {
            let (line, eol) = match raw.strip_suffix('\n') {
                Some(l) => match l.strip_suffix('\r') {
                    Some(l) => (l, "\r\n"),
                    None => (l, "\n"),
                },
                None => (raw, ""),
            };
            let (masked, cut) = scanner.scan_line(line);
            let code = masked.as_ref();
            let live_raw = &line[..cut.unwrap_or(line.len())];
            let (mut i, mut j) = (0, 0);
            while let Some(d) = code[j..].find('\\') {
                let k = j + d;
                match self.command(code, live_raw, k, base)? {
                    Some((rep, end)) => {
                        out.push_str(&line[i..k]);
                        out.push_str(&rep);
                        i = end;
                        j = end;
                    }
                    // Step over an escaped character too, so `\\input` is not a command.
                    None => j = k + 1 + code[k + 1..].chars().next().map_or(0, char::len_utf8),
                }
            }
            out.push_str(&line[i..]);
            out.push_str(eol);
        }
        Ok(out)
    }

    /// What replaces the command at `code[k..]`, and the index just past it.
    /// None leaves the command as it is.
    fn command(
        &mut self,
        code: &str,
        live_raw: &str,
        k: usize,
        base: &Path,
    ) -> Result<Option<(String, usize)>, String> {
        let name: String = code[k + 1..]
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect();
        let arity = match name.as_str() {
            "input" | "include" | "subfile" | "bibliography" => 1,
            "import" | "subimport" => 2,
            "printbibliography" => 0,
            _ => return Ok(None),
        };
        let mut p = k + 1 + name.len();
        let mut args = Vec::new();
        for _ in 0..arity {
            let Some((arg, next)) = braced_arg(code, p) else {
                return Ok(None);
            };
            args.push(arg);
            p = next;
        }
        match name.as_str() {
            "printbibliography" => {
                return Ok(Some((format!("{BIBLATEX_NOTE}\n\\printbibliography"), p)));
            }
            "bibliography" => {
                let Some(bbl) = self.bbl else {
                    return Ok(None);
                };
                self.bbl_used = true;
                return Ok(Some((bbl.trim_end().to_string(), p)));
            }
            _ => {}
        }
        // `\import` paths are relative to the main file's folder, `\subimport`
        // paths to the current one. Plain `\input`/`\include` check the current
        // import base first (import.sty's `\input@path`), then `self.top`, then
        // project root (where TeX runs).
        let (new_base, found) = if name == "import" || name == "subimport" {
            let top = if name == "import" {
                self.top.as_path()
            } else {
                base
            };
            let Some(dir) = resolve(top, args[0].trim()) else {
                return Ok(None);
            };
            let Some(target) = resolve(&dir, args[1].trim()) else {
                return Ok(None);
            };
            (dir, self.find(&target))
        } else {
            let file = args[0].trim();
            let mut bases: Vec<&Path> = Vec::with_capacity(3);
            bases.push(base);
            if self.top.as_path() != base {
                bases.push(self.top.as_path());
            }
            if !self.top.as_os_str().is_empty() && base != Path::new("") {
                bases.push(Path::new(""));
            }
            let hit = bases
                .into_iter()
                .filter_map(|b| resolve(b, file))
                .find_map(|target| self.find(&target));
            (base.to_path_buf(), hit)
        };
        let Some((rel, text)) = found else {
            return Ok(None);
        };
        if self.stack.contains(&rel) {
            return Err(format!(
                "{} includes itself, so \\{name} would loop forever.",
                rel.display()
            ));
        }
        if self.stack.len() > MAX_DEPTH {
            return Err(format!(
                "Files nest more than {MAX_DEPTH} levels deep, at {}.",
                rel.display()
            ));
        }
        let src = if name == "subfile" {
            subfile_body(&text)
        } else {
            text.as_str()
        };
        self.stack.push(rel.clone());
        let body = self.expand(src, &new_base);
        self.stack.pop();
        let body = body?;
        self.inlined.insert(rel);
        let body = body.trim_end_matches('\n');
        let mut rep = if name == "include" {
            format!("\\clearpage\n{body}\n\\clearpage")
        } else {
            body.to_string()
        };
        // Text after the command on its line must not follow a `% comment` that ends the file.
        if !live_raw[p..].trim().is_empty()
            && crate::CodeScanner::default()
                .comment_start(body.rsplit('\n').next().unwrap_or(""))
                .is_some()
        {
            rep.push('\n');
        }
        Ok(Some((rep, p)))
    }

    /// The first of `target.tex` and `target` that can be read, with its text.
    /// A name that already ends in `.tex` is only tried as it is.
    fn find(&self, target: &Path) -> Option<(PathBuf, String)> {
        let mut with_tex = target.as_os_str().to_owned();
        with_tex.push(".tex");
        let cands = if target.extension().is_some_and(|e| e == "tex") {
            vec![target.to_path_buf()]
        } else {
            vec![PathBuf::from(with_tex), target.to_path_buf()]
        };
        cands
            .into_iter()
            .find_map(|c| (self.read)(&c).map(|t| (c, t)))
    }
}

/// Inlines the inputs of the main file `files[0]` (paths relative to the
/// project root), and the .bbl text in place of `\bibliography` when `bbl` is
/// given. A missing or unsafe input is left as it is.
fn flatten_tex(
    main: &Path,
    read: &dyn Fn(&Path) -> Option<String>,
    bbl: Option<&str>,
) -> Result<Flattened, String> {
    let text = read(main).ok_or_else(|| {
        format!(
            "Can't flatten {}: it can't be read as UTF-8 text (latin1?). Export without flatten.",
            main.display()
        )
    })?;
    let top = main.parent().unwrap_or(Path::new("")).to_path_buf();
    let mut f = Flattener {
        read,
        bbl,
        top: top.clone(),
        stack: vec![main.to_path_buf()],
        inlined: BTreeSet::new(),
        bbl_used: false,
    };
    let text = f.expand(&text, &top)?;
    Ok(Flattened {
        text,
        inlined: f.inlined,
        bbl_used: f.bbl_used,
    })
}

/// Statically collects project files used when building from `p.main`, for engines such as
/// Tectonic that do not write a `.fls` recorder file.
fn used_files_without_fls(p: &Project) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let all: BTreeSet<PathBuf> = project_files(&p.root, &p.config.outdir)
        .into_iter()
        .map(PathBuf::from)
        .collect();
    // Always keep project-local TeX style/class/bibliography style files.
    for rel in &all {
        if rel.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "cls" | "sty" | "bst" | "bbx" | "cbx" | "cfg" | "def" | "clo"
            )
        }) {
            out.insert(rel.clone());
        }
    }
    let top = p.main.parent().unwrap_or(Path::new("")).to_path_buf();
    let mut queue = vec![(p.main.clone(), top.clone())];
    let mut visited = BTreeSet::new();
    let mut graphics_dirs: Vec<PathBuf> = vec![PathBuf::new()];
    if !top.as_os_str().is_empty() {
        graphics_dirs.push(top.clone());
    }
    if !p.config.figures_dir.is_empty() {
        graphics_dirs.push(PathBuf::from(&p.config.figures_dir));
    }

    let lookup =
        |all: &BTreeSet<PathBuf>, base: &Path, raw: &str, exts: &[&str]| -> Option<PathBuf> {
            let target = resolve(base, raw.trim())?;
            if all.contains(&target) {
                return Some(target);
            }
            // Allow dotted filenames (`sec2.1` -> `sec2.1.tex`, `fig.v2` -> `fig.v2.pdf`, `BUG-142`).
            for ext in exts {
                let mut cand = target.clone().into_os_string();
                cand.push(".");
                cand.push(ext);
                let cand = PathBuf::from(cand);
                if all.contains(&cand) {
                    return Some(cand);
                }
            }
            None
        };

    while let Some((rel, base)) = queue.pop() {
        if !visited.insert(rel.clone()) {
            continue;
        }
        if all.contains(&rel) {
            out.insert(rel.clone());
        }
        let Ok(text) = lemmata_env::fs::read_project_text(
            &p.root,
            p.trusted,
            &rel,
            lemmata_env::fs::TEXT_LIMIT,
        ) else {
            continue;
        };
        let mut scanner = crate::CodeScanner::default();
        for line in text.lines() {
            let masked = scanner.mask_line(line);
            let mut rest = masked.as_ref();
            while let Some(pos) = rest.find('\\') {
                rest = &rest[pos + 1..];
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect();
                let after = rest[name.len()..].trim_start_matches('*');
                match name.as_str() {
                    "graphicspath" => {
                        if let Some((outer, _)) = braced_arg(after, 0) {
                            let mut p = 0;
                            while let Some((dir, next)) = braced_arg(outer, p) {
                                if let Some(d) = resolve(&top, dir.trim())
                                    && !graphics_dirs.contains(&d)
                                {
                                    graphics_dirs.push(d);
                                }
                                p = next;
                            }
                        }
                    }
                    "input" | "include" | "subfile" => {
                        if let Some((arg, _)) = braced_arg(after, 0)
                            && let Some(found) = [&base, &top, &PathBuf::new()]
                                .into_iter()
                                .find_map(|b| lookup(&all, b, arg, &["tex"]))
                        {
                            queue.push((found, base.clone()));
                        }
                    }
                    "import" | "subimport" => {
                        if let Some((dir_arg, next)) = braced_arg(after, 0)
                            && let Some((file_arg, _)) = braced_arg(after, next)
                        {
                            let origin = if name == "import" { &top } else { &base };
                            if let Some(dir) = resolve(origin, dir_arg.trim())
                                && let Some(found) = lookup(&all, &dir, file_arg, &["tex"])
                            {
                                queue.push((found, dir));
                            }
                        }
                    }
                    "includegraphics" | "includepdf" | "includesvg" => {
                        let s = crate::skip_optional(after);
                        if let Some((arg, _)) = braced_arg(s, 0) {
                            let exts: &[&str] = if name == "includesvg" {
                                &["svg"]
                            } else if name == "includepdf" {
                                &["pdf"]
                            } else {
                                &["pdf", "png", "jpg", "jpeg", "eps", "svg"]
                            };
                            if let Some(found) = graphics_dirs
                                .iter()
                                .chain(std::iter::once(&base))
                                .find_map(|b| lookup(&all, b, arg, exts))
                            {
                                out.insert(found);
                            }
                        }
                    }
                    "bibliography" | "addbibresource" => {
                        let s = crate::skip_optional(after);
                        if let Some((arg, _)) = braced_arg(s, 0) {
                            for item in arg.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                                if let Some(found) = [&base, &top, &PathBuf::new()]
                                    .into_iter()
                                    .find_map(|b| lookup(&all, b, item, &["bib"]))
                                {
                                    out.insert(found);
                                }
                            }
                        }
                    }
                    "lstinputlisting" | "inputminted" => {
                        let s = crate::skip_optional(after);
                        let arg = if name == "inputminted" {
                            braced_arg(s, 0).and_then(|(_, next)| braced_arg(s, next))
                        } else {
                            braced_arg(s, 0)
                        };
                        if let Some((file_arg, _)) = arg
                            && let Some(found) = [&base, &top, &PathBuf::new()]
                                .into_iter()
                                .find_map(|b| lookup(&all, b, file_arg, &[]))
                        {
                            out.insert(found);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

/// arXiv total submission size limit (50 MiB).
pub const ARXIV_MAX_TOTAL_BYTES: u64 = 50 * 1024 * 1024;
/// arXiv single-file size limit (10 MiB).
pub const ARXIV_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Severity of an individual arXiv submission preflight check (`OV-6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PreflightSeverity {
    Ok,
    Warning,
    Error,
}

/// One item in an arXiv submission preflight report (`OV-6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreflightCheck {
    pub severity: PreflightSeverity,
    pub label: String,
    pub detail: String,
}

/// Result of [`preflight_arxiv`]: readiness checks, files to bundle, uncompressed total size,
/// and whether `00README.json` is recommended for this project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreflightReport {
    pub checks: Vec<PreflightCheck>,
    pub files: Vec<(String, u64)>,
    pub total_bytes: u64,
    pub recommend_readme: bool,
}

impl PreflightReport {
    pub fn has_errors(&self) -> bool {
        self.checks
            .iter()
            .any(|c| c.severity == PreflightSeverity::Error)
    }

    pub fn has_warnings(&self) -> bool {
        self.checks
            .iter()
            .any(|c| c.severity == PreflightSeverity::Warning)
    }

    pub fn error_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.severity == PreflightSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.severity == PreflightSeverity::Warning)
            .count()
    }
}

/// Options controlling [`zip_arxiv_with`] (`OV-6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArxivOptions {
    pub include_readme: bool,
    pub strip_comments: bool,
    pub flatten: bool,
}

impl Default for ArxivOptions {
    fn default() -> Self {
        Self {
            include_readme: false,
            strip_comments: true,
            flatten: false,
        }
    }
}

/// Whether `00README.json` should be pre-selected given `engine` and the project's file `tree`:
/// true for XeLaTeX/LuaLaTeX (which arXiv will not select automatically) or multi-`.tex` projects.
pub fn should_include_readme_from_tree(engine: Engine, tree: &[crate::Entry]) -> bool {
    if matches!(engine, Engine::Xelatex | Engine::Lualatex) {
        return true;
    }
    fn count_tex(entries: &[crate::Entry]) -> usize {
        entries
            .iter()
            .map(|e| {
                if e.is_dir {
                    count_tex(&e.children)
                } else if Path::new(&e.name)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tex"))
                {
                    1
                } else {
                    0
                }
            })
            .sum()
    }
    count_tex(tree) > 1
}

/// Whether `00README.json` should be pre-selected for `project`: true for XeLaTeX/LuaLaTeX
/// (which arXiv will not select automatically) or multi-`.tex` projects.
pub fn should_include_readme(project: &Project) -> bool {
    let tree = crate::tree_with_trust(&project.root, &project.config.outdir, project.trusted);
    should_include_readme_from_tree(project.config.engine, &tree)
}

/// Generates an arXiv v2 `00README.json` manifest (`spec_version: 1`) for `project` (`OV-6`).
///
/// Emits `process.compiler` for `pdflatex`, `xelatex`, and `lualatex`, and omits `process` for
/// `tectonic` because arXiv does not accept `"tectonic"` as a compiler identifier.
pub fn arxiv_readme_json(project: &Project) -> String {
    let main = project
        .main
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    let compiler = match project.config.engine {
        Engine::Pdflatex => Some("pdflatex"),
        Engine::Xelatex => Some("xelatex"),
        Engine::Lualatex => Some("lualatex"),
        Engine::Tectonic => None,
    };
    let value = match compiler {
        Some(c) => serde_json::json!({
            "spec_version": 1,
            "sources": [
                {
                    "filename": main,
                    "usage": "toplevel"
                }
            ],
            "process": {
                "compiler": c
            }
        }),
        None => serde_json::json!({
            "spec_version": 1,
            "sources": [
                {
                    "filename": main,
                    "usage": "toplevel"
                }
            ]
        }),
    };
    serde_json::to_string_pretty(&value).unwrap_or_default() + "\n"
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

fn normalize_rel(p: &Path) -> PathBuf {
    p.components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect()
}

fn main_stem(p: &Project) -> String {
    p.main
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("main")
        .to_string()
}

fn bbl_entry_name(p: &Project, stem: &str) -> String {
    let main_dir = p
        .main
        .parent()
        .map(|d| d.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if main_dir.is_empty() {
        format!("{stem}.bbl")
    } else {
        format!("{main_dir}/{stem}.bbl")
    }
}

/// Skips a balanced `[...]` optional argument at the start of `s`, respecting nested `[]`/`{}`.
fn skip_balanced_optional(s: &str) -> &str {
    let s = s.trim_start();
    let Some(rest) = s.strip_prefix('[') else {
        return s;
    };
    let mut b_depth = 1usize;
    let mut c_depth = 0usize;
    let mut chars = rest.char_indices();
    while let Some((i, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '{' => c_depth += 1,
            '}' => c_depth = c_depth.saturating_sub(1),
            '[' if c_depth == 0 => b_depth += 1,
            ']' if c_depth == 0 => {
                b_depth -= 1;
                if b_depth == 0 {
                    return rest[i + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    ""
}

fn is_real_cmd(line: &str, bs_pos: usize) -> bool {
    line.as_bytes()[..bs_pos]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 0
}

/// Citation keys defined via `\bibitem[...]{key}` in `.tex`/`.bbl` or biblatex `\entry{key}` in
/// the compiled `.bbl`.
fn local_defined_cite_keys(
    project: &Project,
    tex_files: &[String],
    bbl_path: &Path,
) -> HashSet<String> {
    let mut keys = HashSet::new();
    let mut paths: Vec<(PathBuf, bool)> = tex_files
        .iter()
        .map(|f| (project.root.join(f), false))
        .collect();
    if lemmata_env::fs::may_read(&project.root, project.trusted, bbl_path) && bbl_path.is_file() {
        paths.push((bbl_path.to_path_buf(), true));
    }
    for (path, is_bbl) in paths {
        if !lemmata_env::fs::may_read(&project.root, project.trusted, &path) {
            continue;
        }
        let Ok(text) = lemmata_env::fs::read_text(&path) else {
            continue;
        };
        let mut scanner = crate::CodeScanner::default();
        for line in text.lines() {
            let masked = scanner.mask_line(line);
            let code = masked.as_ref();
            let mut offset = 0;
            while let Some(rel) = code[offset..].find("\\bibitem") {
                let pos = offset + rel;
                let after_cmd = pos + "\\bibitem".len();
                let next_alpha = code[after_cmd..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic());
                if is_real_cmd(code, pos) && !next_alpha {
                    let after_opt = skip_balanced_optional(&code[after_cmd..]);
                    if let Some((key, _)) = braced_arg(after_opt, 0) {
                        let k = key.trim();
                        if !k.is_empty() {
                            keys.insert(k.to_string());
                        }
                    }
                }
                offset = after_cmd;
            }
            if is_bbl {
                let mut rest = code;
                while let Some(at) = rest.find("\\entry{") {
                    rest = &rest[at + "\\entry{".len()..];
                    if let Some((key, _)) = rest.split_once('}') {
                        let k = key.trim();
                        if !k.is_empty() {
                            keys.insert(k.to_string());
                        }
                    }
                }
            }
        }
    }
    keys
}

static PREFLIGHT_COMMENT_TODO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^%\s*(todo|fixme|xxx)\b").unwrap());
static PREFLIGHT_NOTE_TODO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\todo(?:\[[^\]]*\])?\s*\{").unwrap());

/// Counts `% TODO`/`% FIXME`/`% XXX` comments and `\todo{...}` macros across `tex_files`.
fn count_project_todos(project: &Project, tex_files: &[String]) -> usize {
    let mut count = 0usize;
    for f in tex_files {
        let Ok(text) = lemmata_env::fs::read_project_text(
            &project.root,
            project.trusted,
            Path::new(f),
            lemmata_env::fs::TEXT_LIMIT,
        ) else {
            continue;
        };
        let mut scanner = crate::CodeScanner::default();
        for line in text.lines() {
            let (code, comment_at) = scanner.scan_line(line);
            if let Some(at) = comment_at
                && PREFLIGHT_COMMENT_TODO.is_match(&line[at..])
            {
                count += 1;
            }
            let code = code.as_ref();
            for m in PREFLIGHT_NOTE_TODO.find_iter(code) {
                if is_real_cmd(code, m.start()) {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Counts unresolved review comments from `.lemmata/comments/*.json` (`OV-10`) or legacy
/// `.lemmata/comments.json`.
fn count_open_review_comments(project: &Project) -> usize {
    use serde_json::Value;
    let is_open_thread = |v: &Value| -> bool {
        v.get("id").and_then(Value::as_str).is_some()
            && v.get("body").and_then(Value::as_str).is_some()
            && v.get("resolved").and_then(Value::as_bool) != Some(true)
    };

    let dir = project.root.join(".lemmata").join("comments");
    if lemmata_env::fs::may_read(&project.root, project.trusted, &dir) && dir.is_dir() {
        let mut dir_count = 0usize;
        let mut any_json = false;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_none_or(|e| !e.eq_ignore_ascii_case("json"))
                {
                    continue;
                }
                if !lemmata_env::fs::may_read(&project.root, project.trusted, &path) {
                    continue;
                }
                any_json = true;
                if let Ok(text) = lemmata_env::fs::read_to_string(&path)
                    && let Ok(val) = serde_json::from_str::<Value>(&text)
                    && is_open_thread(&val)
                {
                    dir_count += 1;
                }
            }
        }
        if any_json {
            return dir_count;
        }
    }

    let legacy = project.root.join(".lemmata").join("comments.json");
    if lemmata_env::fs::may_read(&project.root, project.trusted, &legacy)
        && legacy.is_file()
        && let Ok(text) = lemmata_env::fs::read_to_string(&legacy)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
    {
        let list = match &val {
            Value::Array(a) => Some(a),
            Value::Object(m) => m.get("threads").and_then(Value::as_array),
            _ => None,
        };
        if let Some(threads) = list {
            return threads.iter().filter(|t| is_open_thread(t)).count();
        }
    }
    0
}

/// Checks whether any project `.tex`/`.sty`/`.cls` file invokes `\setmainfont`, `\setsansfont`,
/// or `\setmonofont` outside comments and verbatim blocks.
fn find_system_font_commands(project: &Project, files: &[String]) -> Vec<String> {
    let mut hits = BTreeSet::new();
    for f in files {
        if !Path::new(f)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                e.eq_ignore_ascii_case("tex")
                    || e.eq_ignore_ascii_case("sty")
                    || e.eq_ignore_ascii_case("cls")
            })
        {
            continue;
        }
        let Ok(text) = lemmata_env::fs::read_project_text(
            &project.root,
            project.trusted,
            Path::new(f),
            lemmata_env::fs::TEXT_LIMIT,
        ) else {
            continue;
        };
        let mut scanner = crate::CodeScanner::default();
        for line in text.lines() {
            let masked = scanner.mask_line(line);
            let code = masked.as_ref();
            for cmd in ["\\setmainfont", "\\setsansfont", "\\setmonofont"] {
                let mut at = 0;
                while let Some(rel) = code[at..].find(cmd) {
                    let pos = at + rel;
                    let after = pos + cmd.len();
                    let next_alpha = code[after..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic());
                    if is_real_cmd(code, pos) && !next_alpha {
                        hits.insert(cmd.to_string());
                    }
                    at = after;
                }
            }
        }
    }
    hits.into_iter().collect()
}

fn summarize_keys(keys: &[String]) -> String {
    const LIMIT: usize = 5;
    if keys.len() <= LIMIT {
        keys.join(", ")
    } else {
        format!(
            "{} (+{} more)",
            keys[..LIMIT].join(", "),
            keys.len() - LIMIT
        )
    }
}

/// Runs local arXiv submission readiness checks on `project` (`OV-6`).
///
/// Checks build output & PDF presence, `draft` mode, `include_only`, unresolved labels/citations,
/// remaining TODOs and open review comments, arXiv's 50 MB total / 10 MB per-file size limits,
/// XeLaTeX/LuaLaTeX `\setmainfont`/`\setsansfont`/`\setmonofont` usage, and Tectonic compiler
/// compatibility.
pub fn preflight_arxiv(project: &Project) -> PreflightReport {
    let mut checks = Vec::new();
    let stem = main_stem(project);
    let outdir = project.outdir_abs();
    let fls_path = outdir.join(format!("{stem}.fls"));
    let pdf_path = project.pdf_path();
    let log_path = project.log_path();
    let bbl_path = outdir.join(format!("{stem}.bbl"));

    // 1. Draft mode check.
    if project.config.draft {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Error,
            label: "Draft mode enabled".into(),
            detail: "Fast (draft) mode is enabled in lemmata.toml and omits figures from the build. Turn draft off and rebuild before exporting.".into(),
        });
    }

    // 2. Partial build (`include_only`) check (shared with OV-8).
    if !project.config.include_only.is_empty() {
        let count = project.config.include_only.len();
        let list = project.config.include_only.join(", ");
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Warning,
            label: "Partial build (include_only active)".into(),
            detail: format!(
                "Only {count} chapter(s) are selected via include_only ({list}); omitted chapters may be missing from the submission."
            ),
        });
    }

    // 3. Build health / PDF & .fls presence.
    let pdf_ok =
        lemmata_env::fs::may_read(&project.root, project.trusted, &pdf_path) && pdf_path.is_file();
    let fls_text = lemmata_env::fs::may_read(&project.root, project.trusted, &fls_path)
        .then(|| lemmata_env::fs::read_to_string(&fls_path).ok())
        .flatten();
    let log_has_error = lemmata_env::fs::may_read(&project.root, project.trusted, &log_path)
        .then(|| lemmata_env::fs::read_text(&log_path).ok())
        .flatten()
        .is_some_and(|log| log.lines().any(|l| l.starts_with("! ")));

    let main_rel = normalize_rel(&project.main);
    let (used, build_ready) = match fls_text {
        Some(fls) => {
            let u = used_files(
                &fls,
                &project.root,
                project.config.outdir.trim_start_matches("./"),
            );
            if u.contains(&main_rel) {
                (u, true)
            } else {
                checks.push(PreflightCheck {
                    severity: PreflightSeverity::Error,
                    label: "Main file missing from build recorder".into(),
                    detail: format!(
                        "{stem}.fls did not list {}; rebuild the project before exporting.",
                        main_rel.display()
                    ),
                });
                (used_files_without_fls(project), false)
            }
        }
        None if project.config.engine == Engine::Tectonic && pdf_ok => {
            (used_files_without_fls(project), true)
        }
        None => {
            checks.push(PreflightCheck {
                severity: PreflightSeverity::Error,
                label: "Project not built".into(),
                detail: "Build the project once before exporting so Lemmata knows which files it uses and can verify the PDF.".into(),
            });
            (used_files_without_fls(project), false)
        }
    };

    if build_ready {
        if !pdf_ok {
            checks.push(PreflightCheck {
                severity: PreflightSeverity::Error,
                label: "Compiled PDF missing".into(),
                detail: format!(
                    "No compiled PDF found at {}; fix build errors and rebuild.",
                    pdf_path.display()
                ),
            });
        } else if log_has_error {
            checks.push(PreflightCheck {
                severity: PreflightSeverity::Warning,
                label: "Build log contains errors".into(),
                detail: format!(
                    "{stem}.log contains TeX error lines (`! ...`); check diagnostics before submitting."
                ),
            });
        } else {
            checks.push(PreflightCheck {
                severity: PreflightSeverity::Ok,
                label: "Build health".into(),
                detail: "Compiled PDF and build file list are present.".into(),
            });
        }
    }

    // 4. File preview list and arXiv 50 MB total / 10 MB single-file limits.
    let mut files: Vec<(String, u64)> = Vec::new();
    let mut total_bytes = 0u64;
    for rel in &used {
        let full = project.root.join(rel);
        if !lemmata_env::fs::may_read(&project.root, project.trusted, &full) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&full) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = rel
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        files.push((name, len));
    }
    if lemmata_env::fs::may_read(&project.root, project.trusted, &bbl_path)
        && let Ok(meta) = std::fs::metadata(&bbl_path)
        && meta.is_file()
    {
        let bbl_name = bbl_entry_name(project, &stem);
        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        files.push((bbl_name, len));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let oversized: Vec<&(String, u64)> = files
        .iter()
        .filter(|(_, sz)| *sz > ARXIV_MAX_FILE_BYTES)
        .collect();
    if total_bytes > ARXIV_MAX_TOTAL_BYTES {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Warning,
            label: "Bundle exceeds 50 MB arXiv limit".into(),
            detail: format!(
                "Total uncompressed size is {} across {} file(s) (arXiv limit is 50 MB).",
                format_bytes(total_bytes),
                files.len()
            ),
        });
    }
    for (name, sz) in &oversized {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Warning,
            label: "File exceeds 10 MB arXiv limit".into(),
            detail: format!(
                "{name} is {} (arXiv single-file limit is 10 MB).",
                format_bytes(*sz)
            ),
        });
    }
    if total_bytes <= ARXIV_MAX_TOTAL_BYTES && oversized.is_empty() {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Ok,
            label: "Bundle size".into(),
            detail: format!(
                "{} file(s), {} total (within arXiv 50 MB / 10 MB limits).",
                files.len(),
                format_bytes(total_bytes)
            ),
        });
    }

    // 5. Unresolved references and citations.
    let all_project_files = project_files(&project.root, &project.config.outdir);
    let tex_files: Vec<String> = all_project_files
        .iter()
        .filter(|f| {
            Path::new(f)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("tex"))
        })
        .cloned()
        .collect();
    let occurrences = crate::symbols::scan(project);
    let defined_labels: HashSet<&str> = occurrences
        .iter()
        .filter(|o| o.kind == crate::symbols::Kind::Label && o.role == crate::symbols::Role::Def)
        .map(|o| o.name.as_str())
        .collect();
    let mut defined_cites: HashSet<String> = occurrences
        .iter()
        .filter(|o| o.kind == crate::symbols::Kind::Cite && o.role == crate::symbols::Role::Def)
        .map(|o| o.name.clone())
        .collect();
    defined_cites.extend(local_defined_cite_keys(project, &tex_files, &bbl_path));

    let missing_refs: Vec<String> = occurrences
        .iter()
        .filter(|o| o.kind == crate::symbols::Kind::Label && o.role == crate::symbols::Role::Use)
        .filter(|o| !defined_labels.contains(o.name.as_str()))
        .map(|o| o.name.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let missing_cites: Vec<String> = occurrences
        .iter()
        .filter(|o| o.kind == crate::symbols::Kind::Cite && o.role == crate::symbols::Role::Use)
        .filter(|o| o.name != "*" && !defined_cites.contains(&o.name))
        .map(|o| o.name.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    if !missing_refs.is_empty() {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Warning,
            label: "Unresolved references".into(),
            detail: format!(
                "{} undefined label(s): {}",
                missing_refs.len(),
                summarize_keys(&missing_refs)
            ),
        });
    }
    if !missing_cites.is_empty() {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Warning,
            label: "Unresolved citations".into(),
            detail: format!(
                "{} undefined citation key(s): {}",
                missing_cites.len(),
                summarize_keys(&missing_cites)
            ),
        });
    }
    if missing_refs.is_empty() && missing_cites.is_empty() {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Ok,
            label: "References and citations".into(),
            detail: "All scanned labels and citations resolve.".into(),
        });
    }

    // 6. Remaining TODOs and open review comments.
    let todo_count = count_project_todos(project, &tex_files);
    if todo_count > 0 {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Warning,
            label: "Remaining TODOs".into(),
            detail: format!("{todo_count} TODO/FIXME/\\todo marker(s) found in .tex files."),
        });
    }
    let open_comments = count_open_review_comments(project);
    if open_comments > 0 {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Warning,
            label: "Open review comments".into(),
            detail: format!("{open_comments} unresolved review comment thread(s) remain."),
        });
    }

    // 7. XeLaTeX / LuaLaTeX system font warning.
    if matches!(project.config.engine, Engine::Xelatex | Engine::Lualatex) {
        let font_cmds = find_system_font_commands(project, &all_project_files);
        if !font_cmds.is_empty() {
            checks.push(PreflightCheck {
                severity: PreflightSeverity::Warning,
                label: "System fonts in XeLaTeX/LuaLaTeX".into(),
                detail: format!(
                    "Found {} — arXiv's TeX Live may not include locally installed fonts; verify font availability or bundle font files.",
                    font_cmds.join(", ")
                ),
            });
        }
    }

    // 8. Tectonic compiler compatibility note.
    if project.config.engine == Engine::Tectonic {
        checks.push(PreflightCheck {
            severity: PreflightSeverity::Warning,
            label: "Tectonic compiler".into(),
            detail: "arXiv does not run Tectonic directly; 00README.json omits process.compiler. Verify the bundle builds with XeLaTeX or pdfLaTeX.".into(),
        });
    }

    let recommend_readme = should_include_readme(project);
    PreflightReport {
        checks,
        files,
        total_bytes,
        recommend_readme,
    }
}

/// Zips the files the last build used, plus the .bbl (arXiv doesn't run
/// biber), ready to upload to arXiv. With `strip`, `%` comments are removed
/// from the .tex files. With `flatten`, the main file has its inputs inlined,
/// and the files inlined are left out of the zip. Returns the number of files
/// written.
pub fn zip_arxiv(p: &Project, dest: &Path, strip: bool, flatten: bool) -> Result<usize, String> {
    zip_arxiv_with(
        p,
        dest,
        ArxivOptions {
            include_readme: false,
            strip_comments: strip,
            flatten,
        },
    )
}

/// Like [`zip_arxiv`], taking [`ArxivOptions`] so callers can also emit an arXiv v2
/// `00README.json` manifest (`OV-6`). Returns the number of files written.
pub fn zip_arxiv_with(p: &Project, dest: &Path, opts: ArxivOptions) -> Result<usize, String> {
    if p.config.draft {
        return Err("Fast (draft) mode leaves figures out of the build, so they would be missing from the zip. Turn it off and build again.".into());
    }
    let stem = main_stem(p);
    let outdir = p.outdir_abs();
    let fls_path = outdir.join(format!("{stem}.fls"));
    let fls_text = lemmata_env::fs::may_read(&p.root, p.trusted, &fls_path)
        .then(|| lemmata_env::fs::read_to_string(&fls_path).ok())
        .flatten();
    let pdf_path = p.pdf_path();
    let files = match fls_text {
        Some(fls) => used_files(&fls, &p.root, p.config.outdir.trim_start_matches("./")),
        None if p.config.engine == Engine::Tectonic
            && lemmata_env::fs::may_read(&p.root, p.trusted, &pdf_path)
            && pdf_path.is_file() =>
        {
            // Tectonic writes no .fls recorder file; trace the project's inputs from main.
            used_files_without_fls(p)
        }
        None => {
            return Err(
                "Build the project once before exporting, so Lemmata knows which files it uses."
                    .to_string(),
            );
        }
    };
    let main_rel = normalize_rel(&p.main);
    if !files.contains(&main_rel) {
        return Err(format!(
            "The build recorder did not list the main file ({}). Rebuild the project and try again.",
            main_rel.display()
        ));
    }
    let bbl_path = outdir.join(format!("{stem}.bbl"));
    let bbl = lemmata_env::fs::may_read(&p.root, p.trusted, &bbl_path)
        .then(|| lemmata_env::fs::read(&bbl_path).ok())
        .flatten();
    let flat = if opts.flatten {
        // A file that isn't UTF-8 (latin1) stays out of the merge, with its \input, as it is.
        let read = |rel: &Path| {
            export_bytes(p, &rel.to_string_lossy())
                .ok()
                .flatten()
                .and_then(|b| String::from_utf8(b).ok())
        };
        let bbl_text = bbl
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned());
        Some(flatten_tex(&p.main, &read, bbl_text.as_deref())?)
    } else {
        None
    };

    let (destination, file) = Destination::create(dest)?;
    let dest_rel = dest_rel_in_project(&p.root, &destination.path);
    let mut zip = zip::ZipWriter::new(file);
    let mut count = 0;
    // `Fig.png` and `fig.png` would overwrite each other on extraction: keep the first only.
    let mut added: std::collections::HashSet<String> = std::collections::HashSet::new();
    for rel in &files {
        if flat.as_ref().is_some_and(|f| f.inlined.contains(rel)) {
            continue;
        }
        let name = rel
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if dest_rel.as_deref() == Some(name.as_str()) {
            continue;
        }
        if opts.include_readme && name.eq_ignore_ascii_case("00README.json") {
            continue;
        }
        if !added.insert(name.to_lowercase()) {
            continue;
        }
        let bytes = match &flat {
            Some(f) if *rel == main_rel => f.text.as_bytes().to_vec(),
            _ => match export_bytes(p, &rel.to_string_lossy())? {
                Some(b) => b,
                None => continue,
            },
        };
        // Comments are only taken out of UTF-8 text: a latin1 file is sent as it is.
        let bytes = match std::str::from_utf8(&bytes) {
            Ok(text) if opts.strip_comments && name.ends_with(".tex") => {
                strip_comments(text).into_bytes()
            }
            _ => bytes,
        };
        add(&mut zip, name, &bytes, mtime(&p.root.join(rel)))?;
        count += 1;
    }
    // The bibliography, already formatted, next to the main file.
    let bbl_inlined = flat.as_ref().is_some_and(|f| f.bbl_used);
    if let Some(bbl) = bbl.filter(|_| !bbl_inlined) {
        let name = bbl_entry_name(p, &stem);
        add(&mut zip, name, &bbl, mtime(&bbl_path))?;
        count += 1;
    }
    if opts.include_readme {
        let readme = arxiv_readme_json(p);
        add(
            &mut zip,
            "00README.json",
            readme.as_bytes(),
            Some(std::time::SystemTime::now()),
        )?;
        count += 1;
    }
    let file = zip.finish().map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    destination.finish()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_files_skip_hidden_and_build_output() {
        let d = tempfile::tempdir().unwrap();
        for (f, t) in [
            ("main.tex", "x"),
            ("chapters/a.tex", "y"),
            (".lemmata/build/main.pdf", "z"),
            (".git/HEAD", "h"),
        ] {
            let full = d.path().join(f);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, t).unwrap();
        }
        assert_eq!(
            project_files(d.path(), ".lemmata/build"),
            ["chapters/a.tex", "main.tex"]
        );
    }

    #[test]
    fn an_archive_inside_the_project_does_not_include_itself() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let p = Project::open(d.path()).unwrap();
        let dest = d.path().join("paper.zip");
        zip_project(&p, &dest, false).unwrap();
        let names: Vec<String> = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap())
            .unwrap()
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        assert!(!names.iter().any(|n| n == "paper.zip"), "{names:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_export_preserves_the_existing_archive() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::os::unix::fs::symlink("missing.tex", d.path().join("bad.tex")).unwrap();
        let mut p = Project::open(d.path()).unwrap();
        // Trusted, so the broken link is read (and fails) rather than left out.
        p.trusted = true;
        let dest = d.path().join("paper.zip");
        std::fs::write(&dest, b"known good").unwrap();
        let e = zip_project(&p, &dest, false).unwrap_err();
        assert!(e.contains("bad.tex"), "{e}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"known good");
    }

    /// A zip entry has the file's own date, not 1980.
    #[cfg(unix)]
    #[test]
    fn zip_entries_keep_the_files_modified_time() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(d.path().join("main.tex"))
            .unwrap();
        // 2021-03-04 05:06:08 UTC
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_614_834_368))
            .unwrap();
        let p = Project::open(d.path()).unwrap();
        let dest = d.path().join("out.zip");
        zip_project(&p, &dest, false).unwrap();
        let mut z = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
        let t = z.by_name("main.tex").unwrap().last_modified().unwrap();
        assert_eq!(
            (t.year(), t.month(), t.day(), t.hour(), t.minute()),
            (2021, 3, 4, 5, 6)
        );
    }

    /// A colon is an ordinary name character off Windows: the figure is not left out.
    #[cfg(unix)]
    #[test]
    fn a_name_with_a_colon_is_exported() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::create_dir(d.path().join("figures")).unwrap();
        std::fs::write(d.path().join("figures/Fig: results.pdf"), "pdf").unwrap();
        let p = Project::open(d.path()).unwrap();
        let dest = d.path().join("out.zip");
        zip_project(&p, &dest, false).unwrap();
        let z = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
        assert!(
            z.file_names()
                .any(|n| n.unwrap() == "figures/Fig: results.pdf")
        );
    }

    /// A project from elsewhere can't get a private file into a zip the user sends out, nor a name
    /// that unpacks outside the folder it is unpacked into.
    #[cfg(unix)]
    #[test]
    fn an_untrusted_export_leaves_out_links_out_of_the_project_and_odd_names() {
        let d = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("id_ed25519"), "private").unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path().join("id_ed25519"),
            d.path().join("refs.bib"),
        )
        .unwrap();
        std::fs::write(d.path().join("a\\..\\..\\x.tex"), "odd").unwrap();
        std::fs::create_dir(d.path().join("ch")).unwrap();
        std::fs::write(d.path().join("ch/one.tex"), "one").unwrap();
        std::os::unix::fs::symlink(d.path().join("ch/one.tex"), d.path().join("same.tex")).unwrap();
        let names = |p: &Project| {
            let out = tempfile::tempdir().unwrap();
            let dest = out.path().join("p.zip");
            zip_project(p, &dest, false).unwrap();
            let mut n: Vec<String> = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap())
                .unwrap()
                .file_names()
                .map(|n| n.unwrap().into_owned())
                .collect();
            n.sort();
            n
        };
        let mut p = Project::open(d.path()).unwrap();
        assert_eq!(names(&p), ["ch/one.tex", "main.tex", "same.tex"]);
        p.trusted = true;
        assert_eq!(
            names(&p),
            ["ch/one.tex", "main.tex", "refs.bib", "same.tex"]
        );
    }

    #[test]
    fn arxiv_export_refuses_a_draft_build() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.outdir_abs().join("main.fls"), "INPUT main.tex\n").unwrap();
        let dest = d.path().join("out.zip");
        p.config.draft = true;
        let err = zip_arxiv(&p, &dest, false, false).unwrap_err();
        assert!(err.contains("draft") && !dest.exists(), "{err}");
        p.config.draft = false;
        assert!(zip_arxiv(&p, &dest, false, false).is_ok());
    }

    #[test]
    fn collects_project_inputs_from_fls() {
        let fls = "PWD /p/thesis\nINPUT /usr/share/texmf/tex/latex/base/report.cls\nINPUT main.tex\nINPUT .lemmata/build/main.aux\nINPUT ./chapters/one.tex\nINPUT ./chapters/one.tex\nINPUT /p/thesis/figures/a.pdf\nINPUT ../secret.tex\nINPUT /p/thesis/../../home/me/.ssh/id_ed25519\nOUTPUT main.pdf\n";
        let got: Vec<_> = used_files(fls, Path::new("/p/thesis"), ".lemmata/build")
            .into_iter()
            .collect();
        assert_eq!(
            got,
            [
                PathBuf::from("chapters/one.tex"),
                PathBuf::from("figures/a.pdf"),
                PathBuf::from("main.tex")
            ]
        );
    }

    #[test]
    fn strips_comments_but_not_escaped_percent() {
        let tex = "% header\nText 50\\% done % note\n  % indented\nkeep\n";
        assert_eq!(strip_comments(tex), "Text 50\\% done %\nkeep\n");
    }

    #[test]
    fn keeps_percent_in_verbatim_environments() {
        for env in ["verbatim", "Verbatim", "verbatim*", "lstlisting", "minted"] {
            let tex =
                format!("a % x\n\\begin{{{env}}}\n% kept\nx = 5 % kept\n\\end{{{env}}}\nb % y\n");
            assert_eq!(
                strip_comments(&tex),
                format!("a %\n\\begin{{{env}}}\n% kept\nx = 5 % kept\n\\end{{{env}}}\nb %\n")
            );
        }
        // Arguments on the \begin line belong to the environment too.
        assert_eq!(
            strip_comments("\\begin{minted}[linenos]{c} % kept\n% kept\n\\end{minted}\n"),
            "\\begin{minted}[linenos]{c} % kept\n% kept\n\\end{minted}\n"
        );
    }

    #[test]
    fn keeps_percent_in_verb_with_any_delimiter() {
        assert_eq!(strip_comments("\\verb|50%| ok % c\n"), "\\verb|50%| ok %\n");
        assert_eq!(strip_comments("\\verb+a%b+ x % c\n"), "\\verb+a%b+ x %\n");
        assert_eq!(strip_comments("\\verb*!a%b! x % c\n"), "\\verb*!a%b! x %\n");
        assert_eq!(strip_comments("\\verb|a%\n"), "\\verb|a%\n");
    }

    #[test]
    fn keeps_percent_in_other_verbatim_commands() {
        for code in [
            "\\Verb|50%|",
            "\\Verb[x]|50%|",
            "\\lstinline|50%|",
            "\\lstinline[language=C]{printf(\"%d\")}",
            "\\path{a%b}",
            "\\mintinline{c}{x % y}",
            "\\mintinline{c}|x % y|",
        ] {
            assert_eq!(
                strip_comments(&format!("{code} ok % c\n")),
                format!("{code} ok %\n")
            );
        }
        let fc = "\\begin{filecontents*}{x.dat}\n50% kept\n\\end{filecontents*}\n";
        assert_eq!(strip_comments(fc), fc);
    }

    #[test]
    fn keeps_percent_in_url_and_href() {
        assert_eq!(
            strip_comments("\\url{http://a.b/c%20d} text % c\n"),
            "\\url{http://a.b/c%20d} text %\n"
        );
        assert_eq!(
            strip_comments("\\href{http://a.b/c%20d}{link} % c\n"),
            "\\href{http://a.b/c%20d}{link} %\n"
        );
        assert_eq!(
            strip_comments("\\href[pdfnewwindow]{http://a.b/c%20d}{link} % c\n"),
            "\\href[pdfnewwindow]{http://a.b/c%20d}{link} %\n"
        );
    }

    #[test]
    fn strip_comments_uses_code_scanner_for_post_verbatim_tail_and_verb_brackets() {
        // BUG-146 / BUG-065: comments after `\end{verbatim}` on the same line are stripped,
        // and `\verb[...[` uses `[` as its delimiter rather than an optional argument.
        assert_eq!(
            strip_comments("\\begin{verbatim}\nprintf(\"%d\");\n\\end{verbatim} % private TODO\n"),
            "\\begin{verbatim}\nprintf(\"%d\");\n\\end{verbatim} %\n"
        );
        assert_eq!(
            strip_comments("\\verb[50%[ ok % note\n"),
            "\\verb[50%[ ok %\n"
        );
    }

    #[test]
    fn comment_after_escaped_backslash_is_stripped() {
        assert_eq!(
            strip_comments("a \\\\ % c\nb\\\\% c\n"),
            "a \\\\ %\nb\\\\%\n"
        );
    }

    #[test]
    fn outdir_match_is_by_path_component() {
        let fls = "PWD /p\nINPUT main.tex\nINPUT buildings.tex\nINPUT build-notes/a.tex\nINPUT build/main.aux\nINPUT build/sub/x.tex\n";
        let got: Vec<_> = used_files(fls, Path::new("/p"), "build")
            .into_iter()
            .collect();
        assert_eq!(
            got,
            [
                PathBuf::from("build-notes/a.tex"),
                PathBuf::from("buildings.tex"),
                PathBuf::from("main.tex")
            ]
        );
    }

    #[test]
    fn verbatim_windows_prefix_is_ignored() {
        assert_eq!(plain(Path::new(r"\\?\C:\proj")), PathBuf::from(r"C:\proj"));
        // A verbatim root still matches the plain paths in the .fls.
        let fls = "PWD /p\nINPUT main.tex\nINPUT /p/a.tex\n";
        let got: Vec<_> = used_files(fls, Path::new(r"\\?\/p"), "build")
            .into_iter()
            .collect();
        assert_eq!(got, [PathBuf::from("a.tex"), PathBuf::from("main.tex")]);
    }

    /// Flattens the first file, with the others readable as project files.
    fn run(files: &[(&str, &str)], bbl: Option<&str>) -> Result<Flattened, String> {
        let read = |p: &Path| {
            files
                .iter()
                .find(|(n, _)| Path::new(n) == p)
                .map(|(_, t)| t.to_string())
        };
        flatten_tex(Path::new(files[0].0), &read, bbl)
    }

    fn text(files: &[(&str, &str)]) -> String {
        run(files, None).unwrap().text
    }

    #[test]
    fn flatten_keeps_line_endings_and_a_missing_final_newline() {
        // CRLF stays CRLF, and a file without a final newline doesn't gain one (`F23`).
        assert_eq!(text(&[("main.tex", "a\r\nb\r\n")]), "a\r\nb\r\n");
        assert_eq!(text(&[("main.tex", "a\nb")]), "a\nb");
        assert_eq!(text(&[("main.tex", "a\n\n")]), "a\n\n");
    }

    #[test]
    fn flatten_expands_nested_inputs() {
        let f = run(
            &[
                ("main.tex", "\\input{a}\n"),
                ("a.tex", "A \\input{b} A\n"),
                ("b.tex", "B\n"),
            ],
            None,
        )
        .unwrap();
        assert_eq!(f.text, "A B A\n");
        assert_eq!(
            f.inlined.into_iter().collect::<Vec<_>>(),
            [PathBuf::from("a.tex"), PathBuf::from("b.tex")]
        );
    }

    #[test]
    fn flatten_keeps_text_after_an_input_out_of_the_files_last_comment() {
        let t = text(&[("main.tex", "\\input{a} more\n"), ("a.tex", "x % note\n")]);
        assert_eq!(t, "x % note\n more\n");
    }

    #[test]
    fn flatten_include_adds_clearpage() {
        assert_eq!(
            text(&[("main.tex", "\\include{ch}\n"), ("ch.tex", "CH\n")]),
            "\\clearpage\nCH\n\\clearpage\n"
        );
    }

    #[test]
    fn flatten_input_without_extension() {
        assert_eq!(
            text(&[
                ("main.tex", "\\input{a}\n\\input{b.tex}\n"),
                ("a.tex", "A\n"),
                ("b.tex", "B\n"),
            ]),
            "A\nB\n"
        );
    }

    #[test]
    fn flatten_leaves_comments_alone() {
        let f = run(
            &[
                ("main.tex", "% \\input{a}\n\\input{a} % \\input{a}\n"),
                ("a.tex", "A\n"),
            ],
            None,
        )
        .unwrap();
        assert_eq!(f.text, "% \\input{a}\nA % \\input{a}\n");
        assert_eq!(f.inlined.len(), 1);
    }

    #[test]
    fn flatten_leaves_verbatim_alone() {
        assert_eq!(
            text(&[
                (
                    "main.tex",
                    "\\begin{verbatim}\n\\input{a}\n\\end{verbatim}\n\\input{a}\nx \\verb|\\input{a}| y\n"
                ),
                ("a.tex", "A\n"),
            ]),
            "\\begin{verbatim}\n\\input{a}\n\\end{verbatim}\nA\nx \\verb|\\input{a}| y\n"
        );
    }

    #[test]
    fn flatten_import_and_subimport_change_the_folder() {
        // \import is relative to the main folder, \subimport to the current one.
        assert_eq!(
            text(&[
                ("main.tex", "\\import{sec}{intro}\n"),
                (
                    "sec/intro.tex",
                    "\\subimport{sub}{x}\n\\import{other}{y}\n\\input{z}\n"
                ),
                ("sec/sub/x.tex", "X\n"),
                ("other/y.tex", "Y\n"),
                ("sec/z.tex", "Z\n"),
            ]),
            "X\nY\nZ\n"
        );
        // A main file in a subfolder: \import is relative to that folder.
        let f = run(
            &[
                ("thesis/main.tex", "\\import{ch}{a}\n"),
                ("thesis/ch/a.tex", "A\n"),
            ],
            None,
        )
        .unwrap();
        assert_eq!(f.text, "A\n");
        assert!(f.inlined.contains(Path::new("thesis/ch/a.tex")));
    }

    #[test]
    fn flatten_stops_on_cycles() {
        let err = run(
            &[
                ("main.tex", "\\input{a}\n"),
                ("a.tex", "\\input{b}\n"),
                ("b.tex", "\\input{a}\n"),
            ],
            None,
        )
        .unwrap_err();
        assert!(err.contains("loop forever"), "{err}");
        let err = run(&[("main.tex", "\\input{main}\n")], None).unwrap_err();
        assert!(err.contains("loop forever"), "{err}");
    }

    #[test]
    fn flatten_never_reads_outside_the_project() {
        let src = "\\input{../secret}\n\\input{/etc/x}\n";
        assert_eq!(text(&[("main.tex", src), ("secret.tex", "S\n")]), src);
    }

    #[test]
    fn flatten_subfile_takes_only_the_body() {
        assert_eq!(
            text(&[
                ("main.tex", "\\subfile{s}\n"),
                (
                    "s.tex",
                    "\\documentclass{article}\n\\begin{document}\nS\n\\end{document}\n"
                ),
            ]),
            "\nS\n"
        );
    }

    #[test]
    fn flatten_inlines_bibtex_bibliography() {
        let bbl = "\\begin{thebibliography}{1}\n\\end{thebibliography}\n";
        let f = run(
            &[(
                "main.tex",
                "Text \\bibliography{refs}\n% \\bibliography{x}\n",
            )],
            Some(bbl),
        )
        .unwrap();
        assert_eq!(
            f.text,
            "Text \\begin{thebibliography}{1}\n\\end{thebibliography}\n% \\bibliography{x}\n"
        );
        assert!(f.bbl_used);
    }

    #[test]
    fn flatten_keeps_biblatex_bibliography() {
        let f = run(&[("main.tex", "\\printbibliography\n")], Some("bbl")).unwrap();
        assert_eq!(f.text, format!("{BIBLATEX_NOTE}\n\\printbibliography\n"));
        assert!(!f.bbl_used);
    }

    #[cfg(unix)]
    #[test]
    fn destination_and_exports_ignore_planted_temp_symlinks() {
        // BUG-008: planted `.name.lemmata-tmp -> victim` symlinks must never be overwritten, and
        // unfinished Destinations must clean up their unique temp file while committed ones don't
        // unlink anything after finish.
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, b"untouched").unwrap();

        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        let zip_dest = d.path().join("paper.zip");
        let pdf_src = d.path().join("built.pdf");
        let pdf_dest = d.path().join("paper.pdf");
        std::fs::write(&pdf_src, b"%PDF-1.7").unwrap();
        std::os::unix::fs::symlink(&victim, d.path().join(".paper.zip.lemmata-tmp")).unwrap();
        std::os::unix::fs::symlink(&victim, d.path().join(".paper.pdf.lemmata-tmp")).unwrap();

        let p = Project::open(d.path()).unwrap();
        zip_project(&p, &zip_dest, false).unwrap();
        atomic_copy(&pdf_src, &pdf_dest).unwrap();

        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(std::fs::read(&pdf_dest).unwrap(), b"%PDF-1.7");
        assert!(zip_dest.is_file());

        // Dropped unfinished Destination cleans up its unique temp file.
        let abort_dest = d.path().join("aborted.zip");
        let (dest, mut file) = Destination::create(&abort_dest).unwrap();
        let tmp = dest.temp_path().to_path_buf();
        assert!(tmp.is_file());
        assert_ne!(tmp, d.path().join(".aborted.zip.lemmata-tmp"));
        file.write_all(b"partial").unwrap();
        drop(file);
        drop(dest);
        assert!(!tmp.exists());
        assert!(!abort_dest.exists());
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_zip_project_and_arxiv_do_not_exfiltrate_symlinked_pdf_or_bbl() {
        // BUG-010: symlinks at `main.pdf` or `main.bbl` pointing outside the project must not be
        // bundled into exports when `!p.trusted`.
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("id_ed25519");
        std::fs::write(&secret, b"PRIVATE-KEY-SECRET").unwrap();

        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.outdir_abs().join("main.fls"), "INPUT main.tex\n").unwrap();
        std::os::unix::fs::symlink(&secret, p.pdf_path()).unwrap();
        std::os::unix::fs::symlink(&secret, p.outdir_abs().join("main.bbl")).unwrap();

        let out = tempfile::tempdir().unwrap();
        let proj_zip = out.path().join("proj.zip");
        zip_project(&p, &proj_zip, true).unwrap();
        let proj_names: Vec<String> = zip::ZipArchive::new(std::fs::File::open(&proj_zip).unwrap())
            .unwrap()
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        assert!(
            !proj_names.iter().any(|n| n == "main.pdf"),
            "{proj_names:?}"
        );

        let arxiv_zip = out.path().join("arxiv.zip");
        zip_arxiv(&p, &arxiv_zip, false, false).unwrap();
        let arxiv_names: Vec<String> =
            zip::ZipArchive::new(std::fs::File::open(&arxiv_zip).unwrap())
                .unwrap()
                .file_names()
                .map(|n| n.unwrap().into_owned())
                .collect();
        assert!(
            !arxiv_names.iter().any(|n| n == "main.bbl"),
            "{arxiv_names:?}"
        );

        // When trusted, both are included as expected.
        p.trusted = true;
        let proj_zip_t = out.path().join("proj-trusted.zip");
        zip_project(&p, &proj_zip_t, true).unwrap();
        let proj_names_t: Vec<String> =
            zip::ZipArchive::new(std::fs::File::open(&proj_zip_t).unwrap())
                .unwrap()
                .file_names()
                .map(|n| n.unwrap().into_owned())
                .collect();
        assert!(proj_names_t.iter().any(|n| n == "main.pdf"));

        let arxiv_zip_t = out.path().join("arxiv-trusted.zip");
        zip_arxiv(&p, &arxiv_zip_t, false, false).unwrap();
        let arxiv_names_t: Vec<String> =
            zip::ZipArchive::new(std::fs::File::open(&arxiv_zip_t).unwrap())
                .unwrap()
                .file_names()
                .map(|n| n.unwrap().into_owned())
                .collect();
        assert!(arxiv_names_t.iter().any(|n| n == "main.bbl"));
    }

    #[test]
    fn used_files_without_fls_resolves_dotted_tex_image_and_bib_names() {
        // BUG-142: dotted stems (`ch1.intro` -> `ch1.intro.tex`, `fig.v2` -> `fig.v2.pdf`,
        // `refs.2024` -> `refs.2024.bib`) must resolve in static dependency discovery.
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("figures")).unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\input{ch1.intro}\n\\includegraphics{fig.v2}\n\\bibliography{refs.2024}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(d.path().join("ch1.intro.tex"), "Hello.\n").unwrap();
        std::fs::write(d.path().join("figures/fig.v2.pdf"), "%PDF-1.7\n").unwrap();
        std::fs::write(d.path().join("refs.2024.bib"), "@misc{a, title={A}}\n").unwrap();
        let p = Project::open(d.path()).unwrap();
        let used = used_files_without_fls(&p);
        assert!(used.contains(&PathBuf::from("main.tex")), "{used:?}");
        assert!(used.contains(&PathBuf::from("ch1.intro.tex")), "{used:?}");
        assert!(
            used.contains(&PathBuf::from("figures/fig.v2.pdf")),
            "{used:?}"
        );
        assert!(used.contains(&PathBuf::from("refs.2024.bib")), "{used:?}");
    }

    #[cfg(unix)]
    #[test]
    fn used_files_resolves_symlinked_project_root_both_ways() {
        // BUG-064: symlinked project root must not produce empty used_files or allow traversal.
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real_proj");
        let link = tmp.path().join("link_proj");
        std::fs::create_dir_all(real.join("figures")).unwrap();
        std::fs::write(real.join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(real.join("figures/a.pdf"), "%PDF-1.7\n").unwrap();
        std::fs::write(tmp.path().join("secret.tex"), "secret\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let real_canon = crate::canonical(&real).unwrap();

        // Case 1: root is canonical, .fls records symlinked PWD and absolute symlinked INPUT.
        let fls_sym = format!(
            "PWD {}\nINPUT main.tex\nINPUT {}/figures/a.pdf\nINPUT {}/../secret.tex\n",
            link.display(),
            link.display(),
            link.display()
        );
        let got1: Vec<_> = used_files(&fls_sym, &real_canon, ".lemmata/build")
            .into_iter()
            .collect();
        assert_eq!(
            got1,
            [PathBuf::from("figures/a.pdf"), PathBuf::from("main.tex")]
        );

        // Case 2: root passed as symlink, .fls records canonical PWD.
        let fls_real = format!(
            "PWD {}\nINPUT main.tex\nINPUT {}/figures/a.pdf\n",
            real_canon.display(),
            real_canon.display()
        );
        let got2: Vec<_> = used_files(&fls_real, &link, ".lemmata/build")
            .into_iter()
            .collect();
        assert_eq!(
            got2,
            [PathBuf::from("figures/a.pdf"), PathBuf::from("main.tex")]
        );

        // Case 3: zip_arxiv_with refuses an .fls that omits `p.main`.
        let p = Project::open(&link).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(
            p.outdir_abs().join("main.fls"),
            "PWD /unrelated\nINPUT x.tex\n",
        )
        .unwrap();
        let out = tmp.path().join("out.zip");
        let err = zip_arxiv(&p, &out, false, false).unwrap_err();
        assert!(err.contains("main.tex"), "{err}");
    }

    #[test]
    fn strip_comments_strips_post_end_verbatim_tail_across_envs() {
        // BUG-065 regression tests: trailing comments on the same line after `\end{<verbatim>}`
        // must be stripped across verbatim environments, while escaped `\%` and reopened blocks
        // stay intact.
        for env in ["verbatim", "Verbatim", "lstlisting", "minted"] {
            let src = format!("\\begin{{{env}}}\n100% kept\n\\end{{{env}}} % private TODO\n");
            assert_eq!(
                strip_comments(&src),
                format!("\\begin{{{env}}}\n100% kept\n\\end{{{env}}} %\n")
            );
        }
        assert_eq!(
            strip_comments("\\begin{verbatim}50%\\end{verbatim} text \\% ok % leak\n"),
            "\\begin{verbatim}50%\\end{verbatim} text \\% ok %\n"
        );
        assert_eq!(
            strip_comments(
                "\\begin{verbatim}\na % 1\n\\end{verbatim}\\begin{verbatim}\nb % 2\n\\end{verbatim} % leak\n"
            ),
            "\\begin{verbatim}\na % 1\n\\end{verbatim}\\begin{verbatim}\nb % 2\n\\end{verbatim} %\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn zip_project_and_arxiv_self_exclusion_handles_symlinks_and_relative_paths() {
        // BUG-144: writing through a symlinked project path excludes the destination itself,
        // and dest_rel_in_project resolves relative paths against CWD rather than `p.root`.
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("proj");
        let link = tmp.path().join("proj-link");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(real.join("existing.zip"), b"keep me").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let p = Project::open(&real).unwrap();
        // Relative path not matching current_dir == p.root must NOT wrongly exclude `p.root/existing.zip`.
        assert_eq!(
            dest_rel_in_project(&p.root, Path::new("existing.zip")),
            None
        );

        // Overwriting an existing zip inside `p.root` through a symlinked path must exclude it.
        let dest_via_link = link.join("existing.zip");
        assert_eq!(
            dest_rel_in_project(&p.root, &dest_via_link).as_deref(),
            Some("existing.zip")
        );
        zip_project(&p, &dest_via_link, false).unwrap();
        let names: Vec<String> = zip::ZipArchive::new(std::fs::File::open(&dest_via_link).unwrap())
            .unwrap()
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        assert_eq!(names, ["main.tex"]);

        // `zip_arxiv_with` also excludes `dest` even if listed in `.fls`.
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(
            p.outdir_abs().join("main.fls"),
            "INPUT main.tex\nINPUT bundle.zip\n",
        )
        .unwrap();
        std::fs::write(real.join("bundle.zip"), b"old").unwrap();
        let arxiv_dest = link.join("bundle.zip");
        zip_arxiv_with(&p, &arxiv_dest, ArxivOptions::default()).unwrap();
        let arxiv_names: Vec<String> =
            zip::ZipArchive::new(std::fs::File::open(&arxiv_dest).unwrap())
                .unwrap()
                .file_names()
                .map(|n| n.unwrap().into_owned())
                .collect();
        assert_eq!(arxiv_names, ["main.tex"]);
    }

    #[test]
    fn arxiv_readme_json_schema_and_zip_emission() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.tex"), "\\documentclass{article}\n").unwrap();
        let mut p = Project::open(d.path()).unwrap();
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.outdir_abs().join("main.fls"), "INPUT main.tex\n").unwrap();

        for (engine, expected_compiler) in [
            (Engine::Pdflatex, Some("pdflatex")),
            (Engine::Xelatex, Some("xelatex")),
            (Engine::Lualatex, Some("lualatex")),
            (Engine::Tectonic, None),
        ] {
            p.config.engine = engine;
            let raw = arxiv_readme_json(&p);
            let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(v["spec_version"], 1);
            assert_eq!(
                v["sources"],
                serde_json::json!([{ "filename": "main.tex", "usage": "toplevel" }])
            );
            match expected_compiler {
                Some(c) => assert_eq!(v["process"]["compiler"], c),
                None => assert!(v.get("process").is_none(), "{v}"),
            }
        }

        // `zip_arxiv_with` writes `00README.json` when `include_readme` is true.
        p.config.engine = Engine::Xelatex;
        let out = d.path().join("arxiv.zip");
        let n = zip_arxiv_with(
            &p,
            &out,
            ArxivOptions {
                include_readme: true,
                strip_comments: true,
                flatten: false,
            },
        )
        .unwrap();
        assert_eq!(n, 2);
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&out).unwrap()).unwrap();
        let mut readme_text = String::new();
        std::io::Read::read_to_string(
            &mut archive.by_name("00README.json").unwrap(),
            &mut readme_text,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&readme_text).unwrap();
        assert_eq!(parsed["spec_version"], 1);
        assert_eq!(parsed["process"]["compiler"], "xelatex");
    }

    #[test]
    fn preflight_arxiv_checks_all_readiness_conditions() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            concat!(
                "\\documentclass{article}\n",
                "\\setmainfont{Inter}\n",
                "\\begin{document}\n",
                "% TODO finish abstract\n",
                "\\todo{check numbers}\n",
                "See \\ref{sec:missing} and \\cite{missing2025, known2024}.\n",
                "\\nocite{*}\n",
                "\\begin{thebibliography}{1}\n",
                "\\bibitem[Author [2024]]{known2024} Known.\n",
                "\\end{thebibliography}\n",
                "\\end{document}\n",
            ),
        )
        .unwrap();
        std::fs::create_dir_all(d.path().join(".lemmata/comments")).unwrap();
        std::fs::write(
            d.path().join(".lemmata/comments/t1.json"),
            r#"{"id":"t1","file":"main.tex","line":1,"body":"Fix typo","resolved":false}"#,
        )
        .unwrap();
        std::fs::write(
            d.path().join(".lemmata/comments/t2.json"),
            r#"{"id":"t2","file":"main.tex","line":2,"body":"Done","resolved":true}"#,
        )
        .unwrap();

        let mut p = Project::open(d.path()).unwrap();
        p.config.draft = true;
        p.config.include_only = vec!["chapters/intro".into()];
        p.config.engine = Engine::Xelatex;

        // Before build: draft error + unbuilt error + warnings.
        let report = preflight_arxiv(&p);
        assert!(report.has_errors());
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.severity == PreflightSeverity::Error && c.label.contains("Draft"))
        );
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.severity == PreflightSeverity::Error && c.label.contains("not built"))
        );
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.severity == PreflightSeverity::Warning
                    && c.label.contains("include_only"))
        );
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.severity == PreflightSeverity::Warning
                    && c.label.contains("Unresolved references")
                    && c.detail.contains("sec:missing"))
        );
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.severity == PreflightSeverity::Warning
                    && c.label.contains("Unresolved citations")
                    && c.detail.contains("missing2025")
                    && !c.detail.contains("known2024"))
        );
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.severity == PreflightSeverity::Warning
                    && c.label.contains("TODO")
                    && c.detail.contains("2 TODO"))
        );
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.severity == PreflightSeverity::Warning
                    && c.label.contains("Open review comments")
                    && c.detail.contains("1 unresolved"))
        );
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.severity == PreflightSeverity::Warning
                    && c.label.contains("System fonts")
                    && c.detail.contains("\\setmainfont"))
        );

        // Tectonic note + large file (>10 MB) + total (>50 MB) size limits.
        std::fs::create_dir_all(p.outdir_abs()).unwrap();
        std::fs::write(p.pdf_path(), b"%PDF-1.7\n%%EOF\n").unwrap();
        let big = d.path().join("big.pdf");
        let big_file = std::fs::File::create(&big).unwrap();
        big_file.set_len(ARXIV_MAX_TOTAL_BYTES + 1024).unwrap();
        std::fs::write(
            p.outdir_abs().join("main.fls"),
            "INPUT main.tex\nINPUT big.pdf\n",
        )
        .unwrap();
        p.config.draft = false;
        p.config.include_only.clear();
        p.config.engine = Engine::Tectonic;
        let report2 = preflight_arxiv(&p);
        assert!(!report2.has_errors(), "{:?}", report2.checks);
        assert!(report2.total_bytes > ARXIV_MAX_TOTAL_BYTES);
        assert!(report2.checks.iter().any(|c| c.label.contains("50 MB")));
        assert!(
            report2
                .checks
                .iter()
                .any(|c| c.label.contains("10 MB") && c.detail.contains("big.pdf"))
        );
        assert!(report2.checks.iter().any(|c| c.label.contains("Tectonic")));
    }
}
