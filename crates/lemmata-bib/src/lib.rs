//! The project's bibliography: which .bib files it uses, their entries for
//! the citation picker, and adding a reference by DOI or arXiv ID.

pub mod bibitem;
pub mod manage;
pub mod manual;
pub mod search;
pub mod zotero;

use biblatex::{Bibliography, ChunksExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub kind: String,
    pub title: String,
    /// "Knuth", "Schulman et al.", or empty.
    pub authors: String,
    /// All authors (else editors) as written, for searching.
    pub names: String,
    pub year: String,
    /// The .bib file, relative to the project root.
    pub file: String,
    /// 1-based line number of the `@type{key,` entry in `file` (0 if unknown).
    #[serde(default)]
    pub line: u32,
}

/// Live LaTeX code with comments and verbatim blocks/commands masked out.
fn live_tex(text: &str) -> String {
    let mut scanner = lemmata_project::CodeScanner::default();
    text.lines()
        .map(|l| scanner.mask_line(l).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

static BIB_COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\\(?:addbibresource(?:\[[^\]]*\])?|bibliography)\{([^}]*)\}").unwrap()
});

/// The .bib files the document names (`\addbibresource`, `\bibliography`),
/// or every .bib file in the project when it names none.
pub fn bib_files(project: &lemmata_project::Project) -> Vec<String> {
    bib_files_with_tree(
        project,
        &lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted),
    )
}

pub fn bib_files_with_tree(
    project: &lemmata_project::Project,
    entries: &[lemmata_project::Entry],
) -> Vec<String> {
    let sources = lemmata_project::source_snapshot(project, entries);
    bib_files_with_sources(project, entries, &sources)
}

pub fn bib_files_with_sources(
    project: &lemmata_project::Project,
    entries: &[lemmata_project::Entry],
    sources: &lemmata_project::Sources,
) -> Vec<String> {
    let mut named = Vec::new();
    for rel in project_tex_files(entries) {
        let Some(text) = sources.get(Path::new(&rel)) else {
            continue;
        };
        for c in BIB_COMMAND.captures_iter(&live_tex(text)) {
            for name in c[1].split(',').map(str::trim).filter(|n| !n.is_empty()) {
                let mut p = PathBuf::from(name);
                if p.extension().is_none() {
                    p.set_extension("bib");
                }
                let raw = p.to_string_lossy().replace('\\', "/");
                // Strip leading `./` before deduplicating so `./refs.bib` and `refs.bib` match (`BUG-054`).
                let p = raw.trim_start_matches("./").to_string();
                // Outside the project only for a trusted one: on Windows a network path makes
                // the computer contact that server, and an untrusted symlink must not escape root.
                let inside = lemmata_env::fs::inside_rel(&p).is_some();
                let full = project.root.join(&p);
                if (inside || project.trusted)
                    && lemmata_env::fs::may_read(&project.root, project.trusted, &full)
                    && full.is_file()
                    && !named.contains(&p)
                {
                    named.push(p);
                }
            }
        }
    }
    if named.is_empty() {
        named = all_files(entries, "bib")
            .into_iter()
            .filter(|p| {
                let full = project.root.join(p);
                lemmata_env::fs::may_read(&project.root, project.trusted, &full) && full.is_file()
            })
            .collect();
    }
    named
}

fn project_tex_files(entries: &[lemmata_project::Entry]) -> Vec<String> {
    all_files(entries, "tex")
}

fn all_files(entries: &[lemmata_project::Entry], ext: &str) -> Vec<String> {
    let mut out = Vec::new();
    for e in entries {
        if e.is_dir {
            out.extend(all_files(&e.children, ext));
        } else if e.name.ends_with(&format!(".{ext}")) {
            out.push(e.path.clone());
        }
    }
    out
}

static CITE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\\([A-Za-z]*[Cc]ite[A-Za-z]*)\*?(?:\s*\([^()]*\)){0,2}(?:\s*\[[^\]]*\]){0,2}\s*\{([^{}]*)\}",
    )
    .unwrap()
});
/// The next argument of `\parencites[pre]{a}[post]{b}{c}`, after the first.
static MORE_KEYS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:\[[^\]]*\]\s*){0,2}\{([^{}]*)\}").unwrap());

/// Every citation key the project's .tex files use, in first-use order. Comments and verbatim
/// blocks/commands are ignored. `*` (from `\nocite{*}`) stands for every entry.
pub fn cited_keys(project: &lemmata_project::Project) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut add = |group: &str| {
        for k in group
            .replace('%', "")
            .split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty() && !k.starts_with('#'))
        {
            if !keys.iter().any(|x| x == k) {
                keys.push(k.to_string());
            }
        }
    };
    for rel in project_tex_files(&lemmata_project::tree_with_trust(
        &project.root,
        &project.config.outdir,
        project.trusted,
    )) {
        let Ok(text) = lemmata_env::fs::read_project_text(
            &project.root,
            project.trusted,
            Path::new(&rel),
            lemmata_env::fs::TEXT_LIMIT,
        ) else {
            continue;
        };
        let code = live_tex(&text);
        for c in CITE.captures_iter(&code) {
            let name = &c[1];
            if matches!(
                name,
                "setcitestyle" | "citestyle" | "defcitealias" | "citetext"
            ) {
                continue;
            }
            add(&c[2]);
            // \parencites{a}{b}: every group is a list of keys.
            let mut end = c.get(0).map_or(0, |m| m.end());
            while name.ends_with('s')
                && let Some(m) = MORE_KEYS.captures(&code[end..])
            {
                add(&m[1]);
                end += m.get(0).map_or(0, |m| m.end());
            }
        }
    }
    keys
}

/// `Bibliography::parse` made safe for any file. biblatex resolves `@string` names and
/// `crossref`/`xdata` parents by recursion, so a loop among them, a very long chain, or braces
/// nested thousands deep would overflow the stack and end the app. Such links are cut first:
/// a looping `@string` stands for its own name, and a looping or too deep entry loses its
/// `crossref` and `xdata`; the rest of the file reads as usual.
pub fn parse_bib(src: &str) -> Result<Bibliography, String> {
    parse_bib_with_lines(src).map(|(bib, _)| bib)
}

fn parse_bib_with_lines(src: &str) -> Result<(Bibliography, HashMap<String, u32>), String> {
    const MAX_DEPTH: usize = 64;
    let (mut depth, mut deepest) = (0usize, 0usize);
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if depth == 0 => {
                // Skip `%` comment lines outside entries.
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'\\' => {
                // Skip escaped braces (`\{`, `\}`) and `\\`.
                i += 2;
                continue;
            }
            b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    if deepest > MAX_DEPTH {
        return Err(format!("braces are nested more than {MAX_DEPTH} deep"));
    }
    let mut raw = biblatex::RawBibliography::parse(src).map_err(|e| e.to_string())?;

    // @string names that loop, nest too deep, or expand past the size cap.
    // Normalize keys to ASCII lowercase and merge duplicate definitions so
    // case-mismatched or repeated `@string` keys cannot bypass cycle detection.
    let mut uses: HashMap<String, NodeSpec> = HashMap::new();
    for p in &raw.abbreviations {
        let spec = uses.entry(p.key.v.to_ascii_lowercase()).or_default();
        for c in &p.value.v {
            match c.v {
                biblatex::RawChunk::Abbreviation(n) => {
                    spec.kids.push(n.to_ascii_lowercase());
                }
                biblatex::RawChunk::Normal(s) => {
                    spec.base_size = spec.base_size.saturating_add(s.len());
                }
            }
        }
    }
    let abbrev_audit = audit_graph(&uses, MAX_DEPTH, MAX_EXPANDED);
    let mut kept_abbrev_bytes = 0usize;
    let mut cut_abbrevs = abbrev_audit.bad;
    for p in &mut raw.abbreviations {
        let key_lower = p.key.v.to_ascii_lowercase();
        let over_total = if cut_abbrevs.contains(&key_lower) {
            true
        } else {
            let sz = abbrev_audit
                .safe_sizes
                .get(&key_lower)
                .copied()
                .unwrap_or(1);
            kept_abbrev_bytes = kept_abbrev_bytes.saturating_add(sz);
            kept_abbrev_bytes > MAX_TOTAL_EXPANDED
        };
        if over_total {
            cut_abbrevs.insert(key_lower);
            let span = p.value.span.clone();
            p.value.v = vec![biblatex::Spanned::new(
                biblatex::RawChunk::Normal(p.key.v),
                span,
            )];
        }
    }

    // Prevent an entry field from concatenating safe `@string`s past `MAX_EXPANDED`.
    for e in &mut raw.entries {
        for f in &mut e.v.fields {
            let mut has_abbrev = false;
            let mut expanded = 0usize;
            for c in &f.value.v {
                match c.v {
                    biblatex::RawChunk::Normal(s) => {
                        expanded = expanded.saturating_add(s.len());
                    }
                    biblatex::RawChunk::Abbreviation(n) => {
                        has_abbrev = true;
                        let key_lower = n.to_ascii_lowercase();
                        let sz = if cut_abbrevs.contains(&key_lower) {
                            n.len().max(1)
                        } else {
                            abbrev_audit
                                .safe_sizes
                                .get(&key_lower)
                                .copied()
                                .unwrap_or_else(|| n.len().max(1))
                        };
                        expanded = expanded.saturating_add(sz);
                    }
                }
            }
            if has_abbrev && expanded > MAX_EXPANDED {
                for c in &mut f.value.v {
                    if let biblatex::RawChunk::Abbreviation(n) = c.v {
                        c.v = biblatex::RawChunk::Normal(n);
                    }
                }
            }
        }
    }

    // Entries whose crossref/xdata parents loop, go on too long, or form an exponential DAG.
    let text = |f: &biblatex::Field| -> String {
        f.iter()
            .map(|c| match c.v {
                biblatex::RawChunk::Normal(s) | biblatex::RawChunk::Abbreviation(s) => s,
            })
            .collect()
    };
    let mut parents: HashMap<String, NodeSpec> = HashMap::new();
    for e in &raw.entries {
        let mut ps = Vec::new();
        for f in &e.v.fields {
            if f.key.v.eq_ignore_ascii_case("crossref") || f.key.v.eq_ignore_ascii_case("xdata") {
                ps.extend(
                    text(&f.value.v)
                        .split(',')
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty()),
                );
            }
        }
        if !ps.is_empty() {
            let spec = parents.entry(e.v.key.v.to_ascii_lowercase()).or_default();
            spec.base_size = spec.base_size.max(1);
            spec.kids.extend(ps);
        }
    }
    if !parents.is_empty() {
        let cut = audit_graph(&parents, MAX_DEPTH, MAX_XREF_VISITS).bad;
        if !cut.is_empty() {
            for e in &mut raw.entries {
                if cut.contains(&e.v.key.v.to_ascii_lowercase()) {
                    e.v.fields.retain(|f| {
                        !f.key.v.eq_ignore_ascii_case("crossref")
                            && !f.key.v.eq_ignore_ascii_case("xdata")
                    });
                }
            }
        }
    }
    let mut entry_lines: HashMap<String, u32> = HashMap::with_capacity(raw.entries.len());
    let mut cursor = 0usize;
    let mut cur_line = 1u32;
    for e in &raw.entries {
        let mut at = e.span.start.min(src.len());
        while at < src.len() && src.as_bytes()[at].is_ascii_whitespace() {
            at += 1;
        }
        let line = if at >= cursor {
            cur_line += src[cursor..at].bytes().filter(|&b| b == b'\n').count() as u32;
            cursor = at;
            cur_line
        } else {
            (src[..at].bytes().filter(|&b| b == b'\n').count() + 1) as u32
        };
        entry_lines
            .entry(e.v.key.v.to_ascii_lowercase())
            .or_insert(line);
    }
    let bib = Bibliography::from_raw(raw).map_err(|e| e.to_string())?;
    Ok((bib, entry_lines))
}

/// Maximum expanded byte size allowed for a single `@string` / entry field (1 MiB).
const MAX_EXPANDED: usize = 1 << 20;
/// Cumulative expanded byte budget across all `@string` definitions in one file (4 MiB).
const MAX_TOTAL_EXPANDED: usize = 4 << 20;
/// Maximum recursive `crossref`/`xdata` resolution weight per entry (prevents diamond-DAG blowup).
const MAX_XREF_VISITS: usize = 256;

#[derive(Default)]
struct NodeSpec {
    base_size: usize,
    kids: Vec<String>,
}

struct GraphAudit {
    bad: std::collections::HashSet<String>,
    safe_sizes: HashMap<String, usize>,
}

/// Audits `graph` in O(V + E) time via iterative 3-color DFS (`Unvisited | Active | Safe(depth, size)`
/// plus `Rejected`), identifying every node that leads to a cycle, exceeds `max_depth` steps, or
/// expands past `max_size` bytes. Without recursion, so no input can overflow the stack here either.
fn audit_graph(graph: &HashMap<String, NodeSpec>, max_depth: usize, max_size: usize) -> GraphAudit {
    #[derive(Clone, Copy)]
    enum Color {
        Unvisited,
        Active,
        Safe(usize, usize),
        Rejected,
    }

    struct Frame<'a> {
        node: &'a str,
        next: usize,
        depth: usize,
        size: usize,
        rejected: bool,
    }

    let mut colors: HashMap<&str, Color> = graph
        .keys()
        .map(|k| (k.as_str(), Color::Unvisited))
        .collect();
    let mut stack: Vec<Frame<'_>> = Vec::new();

    for start in graph.keys() {
        let start = start.as_str();
        if !matches!(colors.get(start), Some(Color::Unvisited)) {
            continue;
        }
        colors.insert(start, Color::Active);
        let base = graph[start].base_size;
        stack.push(Frame {
            node: start,
            next: 0,
            depth: 0,
            size: base,
            rejected: base > max_size,
        });

        while let Some(top) = stack.last_mut() {
            let kids = &graph[top.node].kids;
            if top.next >= kids.len() {
                let frame = stack.pop().unwrap();
                let final_size = frame.size.max(1);
                let result = if frame.rejected || frame.depth > max_depth || final_size > max_size {
                    Color::Rejected
                } else {
                    Color::Safe(frame.depth, final_size)
                };
                colors.insert(frame.node, result);
                if let Some(parent) = stack.last_mut() {
                    match result {
                        Color::Safe(child_depth, child_size) => {
                            parent.depth = parent.depth.max(child_depth.saturating_add(1));
                            parent.size = parent.size.saturating_add(child_size);
                            if parent.depth > max_depth || parent.size > max_size {
                                parent.rejected = true;
                            }
                        }
                        Color::Rejected | Color::Active | Color::Unvisited => {
                            parent.rejected = true;
                        }
                    }
                }
                continue;
            }

            let kid = kids[top.next].as_str();
            top.next += 1;
            match colors.get(kid).copied() {
                Some(Color::Unvisited) => {
                    colors.insert(kid, Color::Active);
                    let base = graph[kid].base_size;
                    stack.push(Frame {
                        node: kid,
                        next: 0,
                        depth: 0,
                        size: base,
                        rejected: base > max_size,
                    });
                }
                Some(Color::Active) | Some(Color::Rejected) => {
                    top.rejected = true;
                }
                Some(Color::Safe(child_depth, child_size)) => {
                    top.depth = top.depth.max(child_depth.saturating_add(1));
                    top.size = top.size.saturating_add(child_size);
                    if top.depth > max_depth || top.size > max_size {
                        top.rejected = true;
                    }
                }
                None => {
                    top.depth = top.depth.max(1);
                    top.size = top.size.saturating_add(kid.len().max(1));
                    if top.depth > max_depth || top.size > max_size {
                        top.rejected = true;
                    }
                }
            }
        }
    }

    let mut bad = std::collections::HashSet::new();
    let mut safe_sizes = HashMap::new();
    for (node, color) in colors {
        match color {
            Color::Safe(_, size) => {
                safe_sizes.insert(node.to_string(), size);
            }
            Color::Rejected | Color::Active | Color::Unvisited => {
                bad.insert(node.to_string());
            }
        }
    }
    GraphAudit { bad, safe_sizes }
}

/// Parses every entry in `src` (associated with `file`), populating each entry's 1-based `line`.
/// A file that doesn't parse as a whole (a duplicate key, an unknown `@string`) is read entry by
/// entry, so one bad entry doesn't hide the rest.
pub fn parse_entries(src: &str, file: &str) -> Vec<Entry> {
    match parse_bib_with_lines(src) {
        Ok((bib, lines)) => bib
            .iter()
            .map(|e| {
                let line = lines.get(&e.key.to_ascii_lowercase()).copied().unwrap_or(1);
                make_entry(e, file, line)
            })
            .collect(),
        Err(_) => manage::parse_spans(src)
            .iter()
            .map(|(s, e)| manage::entry_of(s, e, file))
            .collect(),
    }
}

/// Every entry in the given .bib files. A file that doesn't parse as a whole (a duplicate key,
/// an unknown `@string`) is read entry by entry, so one bad entry doesn't hide the rest.
/// When `!trusted`, files that escape `root` (including external symlinks) are skipped.
pub fn entries(root: &Path, trusted: bool, files: &[String]) -> Vec<Entry> {
    let mut out = Vec::new();
    for file in files {
        let Ok(src) = lemmata_env::fs::read_project_text(
            root,
            trusted,
            Path::new(file),
            lemmata_env::fs::TEXT_LIMIT,
        ) else {
            continue;
        };
        out.extend(parse_entries(&src, file));
    }
    out
}

fn make_entry(e: &biblatex::Entry, file: &str, line: u32) -> Entry {
    let field = |k: &str| e.get(k).map(|c| c.format_verbatim()).unwrap_or_default();
    let year = {
        let y = field("year");
        if y.is_empty() {
            field("date").chars().take(4).collect()
        } else {
            y
        }
    };
    let names = if e.get("author").is_some() {
        field("author")
    } else {
        field("editor")
    };
    Entry {
        key: e.key.clone(),
        kind: e.entry_type.to_string(),
        title: clean(&field("title")),
        authors: short_authors(&names),
        names,
        year,
        file: file.to_string(),
        line,
    }
}

fn clean(s: &str) -> String {
    s.replace(['{', '}'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// "Schulman, John and Wolski, Filip" → "Schulman et al."
fn short_authors(names: &str) -> String {
    let people: Vec<&str> = names
        .split(" and ")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let surname = |p: &str| -> String {
        let p = clean(p);
        match p.split_once(',') {
            Some((last, _)) => last.trim().to_string(),
            None => p.split_whitespace().last().unwrap_or("").to_string(),
        }
    };
    match people.as_slice() {
        [] => String::new(),
        [one] => surname(one),
        [a, b] => format!("{} and {}", surname(a), surname(b)),
        [a, ..] => format!("{} et al.", surname(a)),
    }
}

static DOI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(10\.\d{4,9}/[^\s]+)").unwrap());
static ARXIV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:arxiv[:./\s]*(?:abs/|pdf/)?)?(\d{4}\.\d{4,5}|[a-z-]+(?:\.[A-Z]{2})?/\d{7})(?:v\d+)?").unwrap()
});

/// The DOI to look up for what the user pasted: a DOI, a doi.org link, an
/// arXiv ID or an arXiv link (arXiv papers have DataCite DOIs).
pub fn to_doi(input: &str) -> Option<String> {
    let input = input.trim();
    if let Some(c) = DOI.captures(input) {
        return Some(trim_doi(&c[1]).to_string());
    }
    let c = ARXIV.captures(input)?;
    Some(format!("10.48550/arXiv.{}", &c[1]))
}

/// A DOI without the punctuation that follows it in prose: `.,;`, and a closing bracket or quote
/// that has no opening one inside the DOI (`(doi:10.1/x)`, `<https://doi.org/10.1/x>`).
fn trim_doi(doi: &str) -> &str {
    let mut d = doi;
    while let Some(last) = d.chars().last() {
        let open = match last {
            '.' | ',' | ';' | '>' | '"' | '\'' | '}' => None,
            ')' => Some('('),
            ']' => Some('['),
            _ => break,
        };
        if open.is_some_and(|o| d.matches(o).count() >= d.matches(last).count()) {
            break;
        }
        d = &d[..d.len() - last.len_utf8()];
    }
    d
}

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Maximum HTTP response body size for bibliography metadata / BibTeX lookups (10 MiB).
pub(crate) const MAX_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

pub(crate) enum BodyError {
    TooLarge(usize),
    Transport(reqwest::Error),
}

/// Streams a `reqwest::Response` body up to `limit` bytes, rejecting oversized responses early
/// without buffering unbounded data into memory.
pub(crate) async fn read_body_limited(
    mut res: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, BodyError> {
    if res.content_length().is_some_and(|n| n > limit as u64) {
        return Err(BodyError::TooLarge(limit));
    }
    let cap = res
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map_or(0, |n| n.min(limit).min(64 * 1024));
    let mut buf = Vec::with_capacity(cap);
    while let Some(chunk) = res.chunk().await.map_err(BodyError::Transport)? {
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(BodyError::TooLarge(limit));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// A client builder with ring installed as rustls' crypto provider (reqwest
/// is built without its own, so only one TLS crypto stack is compiled in).
pub(crate) fn client_builder() -> reqwest::ClientBuilder {
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        // Err means another provider is already installed, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    reqwest::Client::builder()
}

/// Shared HTTP client for online bibliography lookups (doi.org, Crossref).
/// Caches only `Ok(reqwest::Client)` so a transient build error is never latched.
pub(crate) fn http_client() -> Result<&'static reqwest::Client, Error> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = client_builder()
        .user_agent(concat!(
            "Lemmata/",
            env!("CARGO_PKG_VERSION"),
            " (https://lemmata.briggen.dev)"
        ))
        .build()
        .map_err(|e| Error(e.to_string()))?;
    Ok(CLIENT.get_or_init(|| built))
}

/// Percent-encodes one `/`-separated segment of a DOI for a `https://doi.org/...` path so
/// characters such as `#`, `?`, `%`, whitespace, and angle brackets are never interpreted as URL
/// syntax (`BUG-056`).
fn encode_doi_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        let safe = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'('
                    | b')'
                    | b':'
                    | b';'
                    | b'+'
                    | b','
                    | b'='
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'*'
            );
        if safe {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn doi_url(base: &str, doi: &str) -> Result<reqwest::Url, Error> {
    let trimmed = doi.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.split('/').any(|seg| matches!(seg, "." | "..")) {
        return Err(Error(format!("Invalid DOI: {doi}")));
    }
    let encoded = trimmed
        .split('/')
        .map(encode_doi_segment)
        .collect::<Vec<_>>()
        .join("/");
    let raw = format!("{}/{encoded}", base.trim_end_matches('/'));
    reqwest::Url::parse(&raw).map_err(|e| Error(format!("Invalid DOI {doi}: {e}")))
}

async fn fetch_bibtex_at(client: &reqwest::Client, base: &str, doi: &str) -> Result<String, Error> {
    let url = doi_url(base, doi)?;
    let res = client
        .get(url)
        .timeout(Duration::from_secs(15))
        .header("Accept", "application/x-bibtex; charset=utf-8")
        .send()
        .await
        .map_err(|e| Error(format!("Couldn't reach doi.org: {e}")))?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(Error(format!("No reference found for {doi}.")));
    }
    if !res.status().is_success() {
        return Err(Error(format!("doi.org answered {}.", res.status())));
    }
    let bytes = read_body_limited(res, MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| match e {
            BodyError::TooLarge(limit) => {
                Error(format!("doi.org's response exceeded {} MB.", limit >> 20))
            }
            BodyError::Transport(err) => Error(err.to_string()),
        })?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Fetches BibTeX for a DOI from doi.org (content negotiation).
pub async fn fetch_bibtex(doi: &str) -> Result<String, Error> {
    fetch_bibtex_at(http_client()?, "https://doi.org", doi).await
}

/// Renames the fetched entry to a readable key (`schulman2017proximal`),
/// unique among `existing`, and returns the key and the BibTeX to append.
pub fn prepare_entry(bibtex: &str, existing: &[String]) -> Result<(String, String), Error> {
    let bib =
        parse_bib(bibtex).map_err(|e| Error(format!("The reference couldn't be read: {e}")))?;
    let mut entry = bib
        .iter()
        .next()
        .cloned()
        .ok_or_else(|| Error("The reference was empty.".into()))?;
    let field = |k: &str| {
        entry
            .get(k)
            .map(|c| c.format_verbatim())
            .unwrap_or_default()
    };
    let surname = short_authors(&field("author"))
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase();
    let surname: String = surname.chars().filter(|c| c.is_alphanumeric()).collect();
    let year: String = {
        let y = field("year");
        let raw = if y.is_empty() {
            field("date").chars().take(4).collect()
        } else {
            y
        };
        raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
    };
    const SKIP: &[&str] = &[
        "a", "an", "the", "on", "of", "for", "and", "in", "to", "with", "towards", "toward",
    ];
    let word: String = clean(&field("title"))
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .find(|w| w.len() > 2 && !SKIP.contains(&w.as_str()))
        .unwrap_or_default();
    let base = format!(
        "{}{}{}",
        if surname.is_empty() { "ref" } else { &surname },
        year,
        word
    );
    let key = unique_key(base, existing);
    entry.key = key.clone();
    let text = entry
        .to_bibtex_string()
        .unwrap_or_else(|_| entry.to_biblatex_string());
    Ok((key, text))
}

/// `base`, or `basea`, `baseb`, … (then `base26`, …) when `existing` has it (without case).
fn unique_key(base: String, existing: &[String]) -> String {
    let mut key = base.clone();
    let mut n = 0u32;
    while existing.iter().any(|k| k.eq_ignore_ascii_case(&key)) {
        key = match u8::try_from(n).ok().filter(|n| *n < 26) {
            Some(n) => format!("{base}{}", (b'a' + n) as char),
            None => format!("{base}{n}"),
        };
        n += 1;
    }
    key
}

/// The entries of BibTeX the user pasted; none unless the text starts with `@` and parses.
pub fn parse_pasted(text: &str) -> Vec<biblatex::Entry> {
    let text = text.trim();
    if !text.starts_with('@') {
        return Vec::new();
    }
    parse_bib(text).map_or_else(|_| Vec::new(), |b| b.iter().cloned().collect())
}

/// What to append for pasted BibTeX, one `(key, text)` per entry. `known` are the library's
/// `(key, doi)`. The pasted key stays when it is free, else gets a letter; an entry whose DOI is
/// already in the library (or earlier in the paste) is not added again: its text is `None`.
pub fn prepare_pasted(
    text: &str,
    known: &[(String, String)],
) -> Result<Vec<(String, Option<String>)>, Error> {
    let entries = parse_pasted(text);
    if entries.is_empty() {
        return Err(Error("That isn't BibTeX.".into()));
    }
    let mut keys: Vec<String> = known.iter().map(|k| k.0.clone()).collect();
    let mut dois: Vec<(String, String)> = known
        .iter()
        .filter(|k| !k.1.is_empty())
        .map(|k| (manage::norm_doi(&k.1), k.0.clone()))
        .collect();
    let mut out = Vec::new();
    for mut e in entries {
        let doi = e
            .get("doi")
            .map(|c| manage::norm_doi(&c.format_verbatim()))
            .unwrap_or_default();
        if let Some((_, k)) = dois.iter().find(|(d, _)| !doi.is_empty() && *d == doi) {
            out.push((k.clone(), None));
            continue;
        }
        let key = unique_key(e.key.clone(), &keys);
        e.key = key.clone();
        keys.push(key.clone());
        if !doi.is_empty() {
            dois.push((doi, key.clone()));
        }
        let text = e
            .to_bibtex_string()
            .unwrap_or_else(|_| e.to_biblatex_string());
        out.push((key, Some(text)));
    }
    Ok(out)
}

/// Appends an entry to a .bib file, separated by a blank line. The file's bytes are kept as they
/// are (it may not be UTF-8), and it is replaced in one step.
pub fn append(path: &Path, entry: &str) -> std::io::Result<()> {
    let mut bytes = match lemmata_env::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let crlf = bytes.windows(2).any(|w| w == b"\r\n");
    let sep: &[u8] = match bytes.as_slice() {
        [] | [.., b'\r', b'\n', b'\r', b'\n'] | [.., b'\n', b'\r', b'\n'] | [.., b'\n', b'\n'] => {
            b""
        }
        [.., b'\r', b'\n'] => b"\r\n",
        [.., b'\n'] => b"\n",
        _ if crlf => b"\r\n\r\n",
        _ => b"\n\n",
    };
    bytes.extend_from_slice(sep);
    let trimmed = entry.trim_end();
    if crlf {
        for (i, line) in trimmed.split('\n').enumerate() {
            if i > 0 {
                bytes.extend_from_slice(b"\r\n");
            }
            bytes.extend_from_slice(line.strip_suffix('\r').unwrap_or(line).as_bytes());
        }
        bytes.extend_from_slice(b"\r\n");
    } else {
        bytes.extend_from_slice(trimmed.as_bytes());
        bytes.push(b'\n');
    }
    lemmata_env::fs::write_atomic(path, bytes.as_ref()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each of these once overflowed the stack inside biblatex, which ends the whole app.
    #[test]
    fn loops_and_deep_nesting_in_a_bib_file_dont_crash() {
        let ok = |src: &str| parse_bib(src).unwrap_or_else(|e| panic!("{e}: {src}"));
        let b = ok("@string{a = b}\n@string{b = a}\n@misc{k, title = a}\n");
        assert_eq!(b.get("k").unwrap().title().unwrap().format_verbatim(), "a");
        let b = ok("@misc{k, crossref = {k}, title = {T}}\n");
        assert!(b.get("k").is_some());
        ok(
            "@misc{a, crossref = {b}}\n@misc{b, xdata = {c}}\n@misc{c, crossref = {a}}\n@misc{d, crossref = {a}, title = {D}}\n",
        );
        let chain: String = (0..500)
            .map(|i| format!("@misc{{e{i}, crossref = {{e{}}}, title = {{T}}}}\n", i + 1))
            .collect();
        ok(&chain);
        let deep = format!(
            "@misc{{k, title = {}{}}}\n",
            "{".repeat(5000),
            "}".repeat(5000)
        );
        assert!(parse_bib(&deep).is_err());
        // An ordinary crossref still resolves.
        let b = ok(
            "@book{p, title = {Proceedings}, year = {2020}}\n@inproceedings{c, crossref = {p}, title = {Paper}}\n",
        );
        // biblatex keeps an inherited year as `date`, and the book's title as `booktitle`.
        assert!(
            b.get("c").unwrap().get("booktitle").is_some(),
            "inherited from its parent"
        );
    }

    #[test]
    fn pasted_bibtex_gets_free_keys_and_skips_known_dois() {
        let known = [
            ("smith".to_string(), "10.1/known".to_string()),
            ("old".to_string(), String::new()),
        ];
        let paste = "@article{smith, title={New One}, doi={10.1/new}}\n@book{old, title={Again}}\n@misc{dup, doi={https://doi.org/10.1/KNOWN}}";
        let got = prepare_pasted(paste, &known).unwrap();
        assert_eq!(got[0].0, "smitha");
        assert!(got[0].1.as_deref().unwrap().contains("smitha"));
        assert_eq!(got[1].0, "olda");
        assert_eq!(got[2], ("smith".to_string(), None));
        assert!(prepare_pasted("just words", &known).is_err());
        assert!(parse_pasted("@article{a, title={Half").is_empty());
    }

    #[test]
    fn appending_keeps_a_file_that_isnt_utf8() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("refs.bib");
        std::fs::write(&p, b"@book{m, author={M\xfcller}}\n").unwrap();
        append(&p, "@misc{x, title={X}}").unwrap();
        assert_eq!(
            std::fs::read(&p).unwrap(),
            b"@book{m, author={M\xfcller}}\n\n@misc{x, title={X}}\n"
        );
        let new = d.path().join("new.bib");
        append(&new, "@misc{y}").unwrap();
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "@misc{y}\n");
    }

    #[test]
    fn recognises_dois_and_arxiv_ids() {
        assert_eq!(
            to_doi("10.1145/3292500.3330701").as_deref(),
            Some("10.1145/3292500.3330701")
        );
        assert_eq!(
            to_doi("https://doi.org/10.1038/nature14539.").as_deref(),
            Some("10.1038/nature14539")
        );
        assert_eq!(
            to_doi("arXiv:1707.06347v2").as_deref(),
            Some("10.48550/arXiv.1707.06347")
        );
        assert_eq!(
            to_doi("https://arxiv.org/abs/2106.09685").as_deref(),
            Some("10.48550/arXiv.2106.09685")
        );
        assert_eq!(
            to_doi("hep-th/9901001").as_deref(),
            Some("10.48550/arXiv.hep-th/9901001")
        );
        assert_eq!(to_doi("not an id"), None);
    }

    #[test]
    fn readable_unique_keys() {
        let fetched = "@article{Schulman_2017, title={Proximal Policy Optimization Algorithms}, author={Schulman, John and Wolski, Filip}, year={2017}, journal={arXiv}}";
        let (key, text) = prepare_entry(fetched, &[]).unwrap();
        assert_eq!(key, "schulman2017proximal");
        assert!(text.contains("@article{schulman2017proximal,"), "{text}");
        let (key2, _) = prepare_entry(fetched, &["schulman2017proximal".into()]).unwrap();
        assert_eq!(key2, "schulman2017proximala");
    }

    #[test]
    fn finds_bib_files_and_entries() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\bibliography{more}\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("refs.bib"),
            "@book{knuth1984, author={Knuth, Donald E.}, title={The {\\TeX}book}, year={1984}, publisher={AW}}\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("more.bib"),
            "@misc{x, author={A and B and C}, title={T}, date={2020-05-01}}\n",
        )
        .unwrap();
        std::fs::write(d.path().join("unused.bib"), "@misc{y, title={U}}\n").unwrap();
        let p = lemmata_project::Project::open(d.path()).unwrap();
        let files = bib_files(&p);
        assert_eq!(files, ["refs.bib", "more.bib"]);
        let e = entries(&p.root, p.trusted, &files);
        assert_eq!(e[0].authors, "Knuth");
        assert_eq!(e[0].title, "The TeXbook");
        assert_eq!(e[1].authors, "A et al.");
        assert_eq!(e[1].year, "2020");
    }

    #[test]
    fn bibliography_discovery_matches_the_supplied_source_snapshot() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{refs.bib}\n",
        )
        .unwrap();
        std::fs::write(d.path().join("refs.bib"), "@misc{x, title={X}}\n").unwrap();
        std::fs::write(d.path().join("snapshot.bib"), "@misc{y, title={Y}}\n").unwrap();
        let p = lemmata_project::Project::open(d.path()).unwrap();
        let tree = lemmata_project::tree(&p.root, &p.config.outdir);
        let mut sources = lemmata_project::Sources::new();
        sources.insert(
            PathBuf::from("main.tex"),
            "\\addbibresource{snapshot.bib}\n".into(),
        );
        assert_eq!(
            bib_files_with_sources(&p, &tree, &sources),
            ["snapshot.bib"]
        );
        sources.clear();
        assert_eq!(
            bib_files_with_sources(&p, &tree, &sources),
            ["refs.bib", "snapshot.bib"]
        );
    }

    #[test]
    fn append_keeps_a_blank_line() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("refs.bib");
        std::fs::write(&p, "@misc{a, title={A}}").unwrap();
        append(&p, "@misc{b, title={B}}").unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "@misc{a, title={A}}\n\n@misc{b, title={B}}\n"
        );
    }

    /// Hits doi.org; run with `cargo test -p lemmata-bib -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn fetches_from_doi_org() {
        let bib = fetch_bibtex(&to_doi("arXiv:1707.06347").unwrap())
            .await
            .unwrap();
        let (key, _) = prepare_entry(&bib, &[]).unwrap();
        assert!(key.starts_with("schulman2017"), "{key}");
    }

    #[test]
    fn collects_cited_keys_in_order() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\nSee \\cite{a, b} and \\parencite[p.~2]{c}.\n% \\cite{hidden}\n\\textcite{a}\\nocite{*}\n",
        )
        .unwrap();
        let p = lemmata_project::Project::open(d.path()).unwrap();
        // `*` (from `\\nocite{*}`) stands for every entry.
        assert_eq!(cited_keys(&p), ["a", "b", "c", "*"]);
        std::fs::write(
            d.path().join("main.tex"),
            "\\setcitestyle{authoryear,round}\nup 50\\% \\cite{x}\n\\cite{a,\n b} \\parencites[p.~1]{c}[2]{d}{e}\n\\Textcite{f}\n% \\cite{hidden}\n\\cite{ unfinished\n\\section{Intro}\n",
        )
        .unwrap();
        assert_eq!(cited_keys(&p), ["x", "a", "b", "c", "d", "e", "f"]);
    }

    #[test]
    fn a_commented_out_bib_resource_is_not_used() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("old.bib"), "@misc{o}\n").unwrap();
        std::fs::write(d.path().join("refs.bib"), "@misc{r}\n").unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n% \\addbibresource{old.bib}\n\\addbibresource{refs.bib}\n",
        )
        .unwrap();
        let p = lemmata_project::Project::open(d.path()).unwrap();
        assert_eq!(bib_files(&p), ["refs.bib"]);
    }

    #[test]
    fn one_bad_entry_does_not_hide_the_file() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("refs.bib"),
            "@string{jfm = {J. Fluid Mech.}}\n@article{a, title={One Title Here}, journal=jfm}\n@article{a, title={Dup}}\n@article{b, title={Bee}, journal=nosuchstring}\n",
        )
        .unwrap();
        let got = entries(d.path(), false, &["refs.bib".to_string()]);
        let titles: Vec<_> = got
            .iter()
            .map(|e| (e.key.as_str(), e.title.as_str()))
            .collect();
        assert_eq!(titles, [("a", "One Title Here"), ("a", "Dup"), ("b", "")]);
    }

    #[test]
    fn a_latin1_bib_file_is_read() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("refs.bib"),
            b"@book{m, author={M\xfcller, A}}\n",
        )
        .unwrap();
        let got = entries(d.path(), false, &["refs.bib".to_string()]);
        assert_eq!(got[0].authors, "M\u{fc}ller");
    }

    #[test]
    fn dois_lose_the_brackets_and_quotes_around_them() {
        for s in [
            "(doi:10.1038/nature14539)",
            "<https://doi.org/10.1038/nature14539>",
            "\"10.1038/nature14539\".",
            "[10.1038/nature14539]",
        ] {
            assert_eq!(to_doi(s).as_deref(), Some("10.1038/nature14539"), "{s}");
        }
        // A bracket that belongs to the DOI stays.
        assert_eq!(
            to_doi("10.1002/(SICI)1097-4571(199806)49:8<693::AID-ASI4>3.0.CO;2-O").as_deref(),
            Some("10.1002/(SICI)1097-4571(199806)49:8<693::AID-ASI4>3.0.CO;2-O")
        );
    }

    #[test]
    fn diamond_dag_and_case_mismatched_bib_do_not_hang_or_oom() {
        // BUG-004: 30-level diamond DAG (2^30 expansion) completes in O(V+E) time without OOM.
        let mut dag = String::new();
        for i in 0..30 {
            dag.push_str(&format!("@string{{s{i} = s{} # s{}}}\n", i + 1, i + 1));
        }
        dag.push_str("@string{s30 = \"x\"}\n@misc{k, title = s0}\n");
        let start = std::time::Instant::now();
        let b = parse_bib(&dag).expect("diamond DAG must be cut safely");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "diamond DAG took too long: {:?}",
            start.elapsed()
        );
        // s0 exceeded 1 MiB so it was cut to its own name.
        assert_eq!(b.get("k").unwrap().title().unwrap().format_verbatim(), "s0");

        // Empty-string diamond DAG must also be rejected (minimum node weight >= 1).
        let mut empty_dag = String::new();
        for i in 0..25 {
            empty_dag.push_str(&format!("@string{{e{i} = e{} # e{}}}\n", i + 1, i + 1));
        }
        empty_dag.push_str("@string{e25 = \"\"}\n@misc{k, title = e0}\n");
        let b = parse_bib(&empty_dag).expect("empty diamond DAG must be cut safely");
        assert_eq!(b.get("k").unwrap().title().unwrap().format_verbatim(), "e0");

        // Case-insensitive `@string` cycle and duplicate-key merging.
        let ci_str = "@string{A = \"ok\"}\n@string{a = b}\n@string{B = a}\n@misc{k, title = A}\n";
        let b = parse_bib(ci_str).expect("case-mismatched @string cycle must be cut");
        assert_eq!(b.get("k").unwrap().title().unwrap().format_verbatim(), "A");

        // Case-insensitive `crossref` cycle.
        let ci_xref =
            "@misc{A, crossref = {b}, title = {TA}}\n@misc{B, crossref = {a}, title = {TB}}\n";
        let b = parse_bib(ci_xref).expect("case-mismatched crossref cycle must be cut");
        assert!(b.get("A").is_some() && b.get("B").is_some());

        // Exponential xdata diamond DAG (2^22 paths) must be cut in O(V+E).
        let mut xdata_dag = String::new();
        for i in 0..22 {
            xdata_dag.push_str(&format!(
                "@misc{{x{i}, xdata = {{x{}, x{}}}, title = {{T}}}}\n",
                i + 1,
                i + 1
            ));
        }
        xdata_dag.push_str("@misc{x22, publisher = {P}}\n");
        let start = std::time::Instant::now();
        let b = parse_bib(&xdata_dag).expect("xdata diamond DAG must be cut safely");
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(b.get("x0").is_some());

        // Entry field concatenating safe @strings past 1 MiB must be cut too.
        let mut big = String::new();
        big.push_str("@string{b0 = \"");
        big.push_str(&"a".repeat(1024));
        big.push_str("\"}\n");
        for i in 1..=9 {
            // b9 = 512 KiB (under 1 MiB limit, so safe individually).
            big.push_str(&format!("@string{{b{i} = b{} # b{}}}\n", i - 1, i - 1));
        }
        big.push_str("@misc{k, title = b9 # b9 # b9}\n");
        let b = parse_bib(&big).expect("entry field over 1 MiB must be cut safely");
        assert!(b.get("k").unwrap().title().unwrap().format_verbatim().len() < 100);
    }

    #[tokio::test]
    async fn http_client_is_cached_and_read_body_limited_enforces_cap() {
        // BUG-099: client is cached once and reused across calls.
        let c1 = http_client().unwrap();
        let c2 = http_client().unwrap();
        assert!(std::ptr::eq(c1, c2));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                let mut stream = stream.unwrap();
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut req);
                let first = String::from_utf8_lossy(&req);
                let path = first.split_whitespace().nth(1).unwrap_or("");
                match path {
                    "/ok" => {
                        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
                        let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                    }
                    "/cl-big" => {
                        let body = vec![b'x'; 200];
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = std::io::Write::write_all(&mut stream, head.as_bytes());
                        let _ = std::io::Write::write_all(&mut stream, &body);
                    }
                    _ => {
                        // Chunked (no Content-Length) exceeding limit.
                        let chunk = "a".repeat(60);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{chunk}\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
                            chunk.len(),
                            chunk.len()
                        );
                        let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                    }
                }
            }
        });

        let c = crate::client_builder().no_proxy().build().unwrap();
        let ok = c.get(format!("http://{addr}/ok")).send().await.unwrap();
        assert_eq!(
            read_body_limited(ok, 100).await.ok().as_deref(),
            Some(b"hello".as_slice())
        );

        let cl_big = c.get(format!("http://{addr}/cl-big")).send().await.unwrap();
        assert!(matches!(
            read_body_limited(cl_big, 100).await,
            Err(BodyError::TooLarge(100))
        ));

        let chunked = c
            .get(format!("http://{addr}/chunked"))
            .send()
            .await
            .unwrap();
        assert!(matches!(
            read_body_limited(chunked, 100).await,
            Err(BodyError::TooLarge(100))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn appending_to_a_linked_bib_writes_the_shared_file_and_keeps_the_link() {
        let proj = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        let library = shared.path().join("library.bib");
        std::fs::write(&library, "@book{a, title={A}}\n").unwrap();
        let link = proj.path().join("refs.bib");
        std::os::unix::fs::symlink(&library, &link).unwrap();

        append(&link, "@book{b, title={B}}").unwrap();

        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(&library).unwrap(),
            "@book{a, title={A}}\n\n@book{b, title={B}}\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_external_symlinks_are_blocked_in_bib_files_entries_and_cited_keys() {
        let proj = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(
            outside.path().join("secret.bib"),
            "@article{secretkey, title={Secret Title}, author={Eve}}\n",
        )
        .unwrap();
        std::fs::write(
            outside.path().join("secret.tex"),
            "External citation \\cite{secretcite}.\n",
        )
        .unwrap();
        std::fs::create_dir_all(proj.path().join("chapters")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.bib"),
            proj.path().join("refs.bib"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.tex"),
            proj.path().join("chapters/leak.tex"),
        )
        .unwrap();
        std::fs::write(
            proj.path().join("local.bib"),
            "@article{localkey, title={Local Title}}\n",
        )
        .unwrap();
        std::fs::write(
            proj.path().join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\cite{localcite}\n\\end{document}\n",
        )
        .unwrap();

        let mut p = lemmata_project::Project::open(proj.path()).unwrap();
        assert!(!p.trusted);

        // Named external symlink `refs.bib` is rejected; fallback picks only `local.bib`.
        assert_eq!(bib_files(&p), ["local.bib"]);
        // Direct calls to `entries` and `manage::library` with untrusted external symlink return nothing.
        assert!(entries(&p.root, false, &["refs.bib".to_string()]).is_empty());
        let lib = manage::library(&p.root, false, &["refs.bib".to_string()], &[]);
        assert!(lib.entries.is_empty());
        assert!(lib.files.is_empty());
        // `cited_keys` skips `chapters/leak.tex`.
        assert_eq!(cited_keys(&p), ["localcite"]);

        // Fallback discovery also rejects external symlinks when no local .bib exists.
        std::fs::remove_file(proj.path().join("local.bib")).unwrap();
        assert!(bib_files(&p).is_empty());

        // Once trusted, external symlinks work as shared libraries/chapters.
        p.trusted = true;
        assert_eq!(bib_files(&p), ["refs.bib"]);
        let trusted_entries = entries(&p.root, true, &["refs.bib".to_string()]);
        assert_eq!(trusted_entries.len(), 1);
        assert_eq!(trusted_entries[0].key, "secretkey");
        let trusted_lib = manage::library(&p.root, true, &["refs.bib".to_string()], &[]);
        assert_eq!(trusted_lib.entries.len(), 1);
        assert_eq!(trusted_lib.entries[0].entry.key, "secretkey");
        let keys = cited_keys(&p);
        assert!(keys.contains(&"localcite".to_string()));
        assert!(keys.contains(&"secretcite".to_string()));
    }

    #[test]
    fn bib_files_deduplicates_leading_dot_slash() {
        // BUG-054: `./refs.bib`, `././refs.bib`, and `refs.bib` must collapse to one `"refs.bib"`.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{./refs.bib}\n\\addbibresource{././refs.bib}\n\\input{ch1}\n",
        )
        .unwrap();
        std::fs::write(d.path().join("ch1.tex"), "\\addbibresource{refs.bib}\n").unwrap();
        std::fs::write(d.path().join("refs.bib"), "@misc{k, title={T}}\n").unwrap();
        let p = lemmata_project::Project::open(d.path()).unwrap();
        let files = bib_files(&p);
        assert_eq!(files, ["refs.bib"]);
        let ents = entries(&p.root, p.trusted, &files);
        assert_eq!(ents.len(), 1);
    }

    #[tokio::test]
    async fn fetch_bibtex_percent_encodes_special_doi_characters() {
        // BUG-056: `#`, `?`, `%`, spaces, and angle brackets in DOIs must be percent-encoded.
        let url = doi_url("https://doi.org", "10.1002/(SICI)1097-4571#1?x=1%20a b").unwrap();
        assert!(url.fragment().is_none(), "fragment leaked: {url}");
        assert!(url.query().is_none(), "query leaked: {url}");
        assert_eq!(
            url.as_str(),
            "https://doi.org/10.1002/(SICI)1097-4571%231%3Fx=1%2520a%20b"
        );
        // Dot segments are rejected so a DOI cannot traverse URL paths.
        assert!(doi_url("https://doi.org", "10.1000/../x").is_err());
        assert!(doi_url("https://doi.org", "10.1000/./x").is_err());
        assert!(doi_url("https://doi.org", "").is_err());
        // Angle brackets in SICI DOIs are percent-encoded too.
        assert_eq!(
            doi_url(
                "https://doi.org",
                "10.1002/(SICI)1097-4571(199806)49:8<693::AID-ASI4>3.0.CO;2-O"
            )
            .unwrap()
            .as_str(),
            "https://doi.org/10.1002/(SICI)1097-4571(199806)49:8%3C693::AID-ASI4%3E3.0.CO;2-O"
        );
        // Normal DOIs with multiple slashes keep `/` as separators.
        assert_eq!(
            doi_url("https://doi.org", "10.48550/arXiv.hep-th/9901001")
                .unwrap()
                .as_str(),
            "https://doi.org/10.48550/arXiv.hep-th/9901001"
        );

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = std::io::Read::read(&mut stream, &mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let req_path = req.split_whitespace().nth(1).unwrap_or("").to_string();
            let _ = tx.send(req_path);
            let body = "@article{k, title={Encoded}}";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
        });

        let client = crate::client_builder().no_proxy().build().unwrap();
        let got = fetch_bibtex_at(
            &client,
            &format!("http://{addr}"),
            "10.1002/(SICI)1097-4571#1?v=2%50 ok",
        )
        .await
        .unwrap();
        assert_eq!(got, "@article{k, title={Encoded}}");
        assert_eq!(
            rx.recv().unwrap(),
            "/10.1002/(SICI)1097-4571%231%3Fv=2%2550%20ok"
        );
    }

    #[test]
    fn wf1_entry_line_numbers_populated_for_valid_crlf_and_fallback_bib() {
        // Whole-file parse path (including comments, @string, and CRLF).
        let src = "% header comment\r\n@string{jfm = {J. Fluid Mech.}}\r\n\r\n@article{knuth1984,\r\n  author = {Knuth, Donald},\r\n  title = {The TeXbook},\r\n  year = {1984}\r\n}\r\n\r\n  @book{lamport1994,\r\n    title = {LaTeX}\r\n  }\r\n";
        let got = parse_entries(src, "refs.bib");
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].key.as_str(), got[0].line), ("knuth1984", 4));
        assert_eq!((got[1].key.as_str(), got[1].line), ("lamport1994", 10));

        // Per-entry fallback path (duplicate key forces manage::parse_spans).
        let dup = "% note\n@article{a,\n  title = {One}\n}\n\n@article{a,\n  title = {Two}\n}\n@misc{b, journal = unknownstring}\n";
        let fallback = parse_entries(dup, "dup.bib");
        assert_eq!(
            fallback
                .iter()
                .map(|e| (e.key.as_str(), e.line))
                .collect::<Vec<_>>(),
            vec![("a", 2), ("a", 6), ("b", 9)]
        );

        // `#[serde(default)]` deserializes legacy JSON lacking `line` as 0.
        let legacy: Entry = serde_json::from_str(
            r#"{"key":"k","kind":"misc","title":"T","authors":"","names":"","year":"2020","file":"r.bib"}"#,
        )
        .unwrap();
        assert_eq!(legacy.line, 0);
    }

    #[test]
    fn error_implements_std_error() {
        fn into_boxed() -> Result<(), Box<dyn std::error::Error>> {
            Err(Error("bad bib".into()))?;
            Ok(())
        }
        let err = into_boxed().unwrap_err();
        assert_eq!(err.to_string(), "bad bib");
        let _: Box<dyn std::error::Error + Send + Sync> = Box::new(Error("ok".into()));
    }

    #[test]
    fn append_handles_crlf_without_extra_blank_lines() {
        let d = tempfile::tempdir().unwrap();

        // Already ending in `\r\n\r\n`: no extra blank line inserted.
        let p1 = d.path().join("blank.bib");
        std::fs::write(&p1, "@misc{a, title={A}}\r\n\r\n").unwrap();
        append(&p1, "@misc{b,\n  title={B}\n}").unwrap();
        assert_eq!(
            std::fs::read(&p1).unwrap(),
            b"@misc{a, title={A}}\r\n\r\n@misc{b,\r\n  title={B}\r\n}\r\n"
        );

        // Ending in single `\r\n`: adds one `\r\n` separator.
        let p2 = d.path().join("single.bib");
        std::fs::write(&p2, "@misc{a, title={A}}\r\n").unwrap();
        append(&p2, "@misc{b, title={B}}").unwrap();
        assert_eq!(
            std::fs::read(&p2).unwrap(),
            b"@misc{a, title={A}}\r\n\r\n@misc{b, title={B}}\r\n"
        );

        // CRLF file without trailing newline: adds `\r\n\r\n` separator.
        let p3 = d.path().join("notrail.bib");
        std::fs::write(&p3, "@misc{a,\r\n  title={A}}").unwrap();
        append(&p3, "@misc{b, title={B}}").unwrap();
        assert_eq!(
            std::fs::read(&p3).unwrap(),
            b"@misc{a,\r\n  title={A}}\r\n\r\n@misc{b, title={B}}\r\n"
        );
    }
}
