//! Exporting a project as a zip: the whole source tree, or an arXiv-ready
//! bundle. Shared by the app and the `lemmata` command.

use crate::Project;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Drops the `\\?\` prefix Windows puts on verbatim paths, so they compare
/// equal to the plain `C:\...` form latexmk writes in the `.fls` file.
fn plain(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s))
}

/// Project files the last build read, from latexmk's `.fls` recorder file.
pub fn used_files(fls: &str, root: &Path, outdir: &str) -> BTreeSet<PathBuf> {
    let root = plain(root);
    let pwd = fls
        .lines()
        .find_map(|l| l.strip_prefix("PWD "))
        .map(|p| plain(Path::new(p)))
        .unwrap_or_else(|| root.clone());
    fls.lines()
        .filter_map(|l| l.strip_prefix("INPUT "))
        .filter_map(|p| {
            let p = plain(Path::new(p));
            let abs = if p.is_absolute() { p } else { pwd.join(p) };
            let rel = abs.strip_prefix(&root).ok()?;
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
            (!in_outdir && !rel.to_string_lossy().starts_with('.') && rel.as_os_str() != "")
                .then_some(rel)
        })
        .collect()
}

/// Environments whose body is printed as written, so `%` is not a comment.
const VERBATIM_ENVS: [&str; 6] = [
    "verbatim",
    "Verbatim",
    "lstlisting",
    "minted",
    "alltt",
    "filecontents",
];

/// Commands whose argument is printed as written: `\verb|..|`, `\lstinline[opts]{..}`, …
const VERBATIM_CMDS: [&str; 5] = ["verb", "Verb", "lstinline", "path", "mintinline"];

/// Length of the braced argument at the start of `r` (after its `{`),
/// including the closing `}`; the whole string if it never closes.
fn braced_len(r: &str) -> usize {
    let mut depth = 1;
    for (n, c) in r.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return n + 1;
                }
            }
            _ => {}
        }
    }
    r.len()
}

/// Finds where a real comment starts on `line`, skipping `\verb`, `\url`,
/// `\href` and inline verbatim environments. Also returns the name of a
/// verbatim environment that is still open at the end of the line, and the
/// byte ranges of the skipped parts.
fn scan_line(line: &str) -> (Option<usize>, Option<String>, Vec<std::ops::Range<usize>>) {
    let mut skipped = Vec::new();
    let mut i = 0;
    while let Some(c) = line[i..].chars().next() {
        if c == '%' {
            return (Some(i), None, skipped);
        }
        if c != '\\' {
            i += c.len_utf8();
            continue;
        }
        let after = &line[i + 1..];
        let rest_start = |rest: &str| line.len() - rest.len();
        if let Some((cmd, r)) = VERBATIM_CMDS
            .iter()
            .find_map(|c| Some((*c, after.strip_prefix(c)?)))
            && !r.starts_with(|c: char| c.is_ascii_alphabetic())
        {
            // \verb|..| or \verb*|..|: any delimiter, closed on the same line. Some also take
            // [options], \mintinline a {language}, and the argument can be braced.
            let mut r = r.strip_prefix('*').unwrap_or(r);
            if let Some(o) = r.strip_prefix('[') {
                r = o.find(']').map_or("", |k| &o[k + 1..]);
            }
            if cmd == "mintinline"
                && let Some(o) = r.strip_prefix('{')
            {
                r = &o[braced_len(o)..];
            }
            if let Some(d) = r.chars().next() {
                let body = &r[d.len_utf8()..];
                let end = if d == '{' && cmd != "verb" {
                    braced_len(body)
                } else {
                    body.find(d).map_or(body.len(), |k| k + d.len_utf8())
                };
                let next = rest_start(body) + end;
                skipped.push(i..next);
                i = next;
                continue;
            }
        }
        if let Some(r) = ["url{", "href{"].iter().find_map(|c| after.strip_prefix(c)) {
            let next = rest_start(r) + braced_len(r);
            skipped.push(i..next);
            i = next;
            continue;
        }
        if let Some(r) = after.strip_prefix("begin{")
            && let Some(n) = r.find('}')
            && VERBATIM_ENVS.contains(&r[..n].trim_end_matches('*'))
        {
            let end = format!("\\end{{{}}}", &r[..n]);
            let body = &r[n + 1..];
            match body.find(&end) {
                Some(k) => {
                    let next = rest_start(body) + k + end.len();
                    skipped.push(i..next);
                    i = next;
                }
                None => {
                    skipped.push(i..line.len());
                    return (None, Some(r[..n].to_string()), skipped);
                }
            }
            continue;
        }
        // Any other escape (`\%`, `\\`): the next character is not special.
        i += 1 + after.chars().next().map_or(0, char::len_utf8);
    }
    (None, None, skipped)
}

/// Removes `%` comments (keeping `\%`), dropping lines that were only a comment.
/// Verbatim code, `\verb`, `\url` and `\href` are left alone.
pub fn strip_comments(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    let mut open: Option<String> = None;
    for line in tex.lines() {
        if let Some(env) = &open {
            if line.contains(&format!("\\end{{{env}}}")) {
                open = None;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let (cut, opened, _) = scan_line(line);
        open = opened;
        match cut {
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

/// Zips the whole project (not hidden files or the build folder), for a
/// backup or to share it. With `with_pdf`, the latest PDF is added too.
/// Returns the number of files written.
pub fn zip_project(p: &Project, dest: &Path, with_pdf: bool) -> Result<usize, String> {
    let (destination, file) = Destination::create(dest)?;
    let mut zip = zip::ZipWriter::new(file);
    let dest_rel = destination
        .path
        .strip_prefix(&p.root)
        .ok()
        .map(Path::to_path_buf)
        .or_else(|| {
            p.root
                .join(&destination.path)
                .strip_prefix(&p.root)
                .ok()
                .map(Path::to_path_buf)
        });
    let mut count = 0;
    for rel in project_files(&p.root, &p.config.outdir) {
        if dest_rel.as_ref().is_some_and(|d| d == Path::new(&rel)) {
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
        add(&mut zip, name, &pdf, mtime(&pdf_path))?;
        count += 1;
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
        let mut open: Option<String> = None;
        for line in text.lines() {
            let mut line = line;
            if let Some(env) = open.take() {
                let end = format!("\\end{{{env}}}");
                let Some(k) = line.find(&end) else {
                    open = Some(env);
                    out.push_str(line);
                    out.push('\n');
                    continue;
                };
                out.push_str(&line[..k + end.len()]);
                line = &line[k + end.len()..];
            }
            let (cut, opened, skipped) = scan_line(line);
            open = opened;
            let code = &line[..cut.unwrap_or(line.len())];
            let (mut i, mut j) = (0, 0);
            while let Some(d) = code[j..].find('\\') {
                let k = j + d;
                if skipped.iter().any(|r| r.contains(&k)) {
                    j = k + 1;
                    continue;
                }
                match self.command(code, k, base)? {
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
            out.push('\n');
        }
        Ok(out)
    }

    /// What replaces the command at `code[k..]`, and the index just past it.
    /// None leaves the command as it is.
    fn command(
        &mut self,
        code: &str,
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
        if !code[p..].trim().is_empty()
            && scan_line(body.rsplit('\n').next().unwrap_or(""))
                .0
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

/// Zips the files the last build used, plus the .bbl (arXiv doesn't run
/// biber), ready to upload to arXiv. With `strip`, `%` comments are removed
/// from the .tex files. With `flatten`, the main file has its inputs inlined,
/// and the files inlined are left out of the zip. Returns the number of files
/// written.
pub fn zip_arxiv(p: &Project, dest: &Path, strip: bool, flatten: bool) -> Result<usize, String> {
    if p.config.draft {
        return Err("Fast (draft) mode leaves figures out of the build, so they would be missing from the zip. Turn it off and build again.".into());
    }
    let stem = p
        .main
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("main")
        .to_string();
    let outdir = p.outdir_abs();
    let fls_path = outdir.join(format!("{stem}.fls"));
    let fls_text = lemmata_env::fs::may_read(&p.root, p.trusted, &fls_path)
        .then(|| lemmata_env::fs::read_to_string(&fls_path).ok())
        .flatten();
    let pdf_path = p.pdf_path();
    let files = match fls_text {
        Some(fls) => used_files(&fls, &p.root, p.config.outdir.trim_start_matches("./")),
        None if p.config.engine == crate::Engine::Tectonic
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
    let bbl_path = outdir.join(format!("{stem}.bbl"));
    let bbl = lemmata_env::fs::may_read(&p.root, p.trusted, &bbl_path)
        .then(|| lemmata_env::fs::read(&bbl_path).ok())
        .flatten();
    let flat = if flatten {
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
    let mut zip = zip::ZipWriter::new(file);
    let mut count = 0;
    for rel in &files {
        if flat.as_ref().is_some_and(|f| f.inlined.contains(rel)) {
            continue;
        }
        let name = rel
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let bytes = match &flat {
            Some(f) if *rel == p.main => f.text.as_bytes().to_vec(),
            _ => match export_bytes(p, &rel.to_string_lossy())? {
                Some(b) => b,
                None => continue,
            },
        };
        // Comments are only taken out of UTF-8 text: a latin1 file is sent as it is.
        let bytes = match std::str::from_utf8(&bytes) {
            Ok(text) if strip && name.ends_with(".tex") => strip_comments(text).into_bytes(),
            _ => bytes,
        };
        add(&mut zip, name, &bytes, mtime(&p.root.join(rel)))?;
        count += 1;
    }
    // The bibliography, already formatted, next to the main file.
    let main_dir = p
        .main
        .parent()
        .map(|d| d.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let bbl_inlined = flat.as_ref().is_some_and(|f| f.bbl_used);
    if let Some(bbl) = bbl.filter(|_| !bbl_inlined) {
        let name = if main_dir.is_empty() {
            format!("{stem}.bbl")
        } else {
            format!("{main_dir}/{stem}.bbl")
        };
        add(&mut zip, name, &bbl, mtime(&bbl_path))?;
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
}
