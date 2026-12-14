//! In-process reader for the `.synctex(.gz)` file TeX writes next to the PDF.
//!
//! The file is a flat list of records. Boxes (`[` vbox, `(` hbox) nest until
//! their `]` / `)`, everything else (`h`/`v` void boxes, `x` current, `k`
//! kern, `g` glue, `$` math) is a leaf. All coordinates are converted to PDF
//! points from the top-left corner while parsing, so queries never convert.

use crate::{PdfBox, SourceLocation};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const NONE: u32 = u32::MAX;
/// TeX scaled points per PDF point (65536 * 72.27 / 72).
const SP_PER_BP: f64 = 65781.76;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    VBox,
    HBox,
    Void,
    Kern,
    Glue,
    Math,
    /// `x`: the position TeX was at when it read a source line.
    Current,
}

#[derive(Clone, Debug)]
struct Node {
    kind: Kind,
    tag: u32,
    line: u32,
    page: u32,
    parent: u32,
    child: u32,
    next: u32,
    h: f32,
    v: f32,
    w: f32,
    height: f32,
    depth: f32,
}

impl Node {
    /// Where a hit on this node is shown: a kern is drawn from where it starts.
    fn visible_h(&self) -> f32 {
        if self.kind == Kind::Kern {
            self.h - self.w
        } else {
            self.h
        }
    }

    /// Horizontal extent a click can be measured against.
    fn h_span(&self) -> (f32, f32) {
        match self.kind {
            Kind::Kern | Kind::Glue | Kind::Math | Kind::Current => (self.h, self.h),
            _ => {
                let a = self.h;
                let b = self.h + self.w;
                (a.min(b), a.max(b))
            }
        }
    }

    fn v_span(&self) -> (f32, f32) {
        match self.kind {
            Kind::Kern | Kind::Glue | Kind::Math | Kind::Current => (self.v, self.v),
            _ => {
                let a = self.v - self.height;
                let b = self.v + self.depth;
                (a.min(b), a.max(b))
            }
        }
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        let (h0, h1) = (self.h, self.h + self.w);
        let (v0, v1) = (self.v - self.height, self.v + self.depth);
        x >= h0.min(h1) && x <= h0.max(h1) && y >= v0 && y <= v1
    }
}

#[derive(Debug)]
struct Sheet {
    page: u32,
    /// First top-level node.
    first: u32,
    /// The nodes of this page are `nodes[start..end]`.
    start: usize,
    end: usize,
}

/// Per-(tag, line) box lists, packed into one sorted array instead of a
/// `HashMap` of `Vec`s: a thesis index holds many small line entries, and the
/// map overhead was most of the resident memory.
#[derive(Debug, Default)]
struct LineIndex {
    /// Sorted by key; entry `i`'s boxes are `boxes[keys[i].1]`.
    keys: Vec<((u32, u32), std::ops::Range<u32>)>,
    /// Concatenated, sorted and deduplicated box indices.
    boxes: Vec<u32>,
}

impl LineIndex {
    fn from_pairs(mut pairs: Vec<((u32, u32), u32)>) -> Self {
        pairs.sort_unstable();
        pairs.dedup();
        let mut keys: Vec<((u32, u32), std::ops::Range<u32>)> = Vec::new();
        let mut boxes: Vec<u32> = Vec::with_capacity(pairs.len());
        for (key, b) in pairs {
            match keys.last_mut() {
                Some((k, range)) if *k == key => {
                    boxes.push(b);
                    range.end = boxes.len() as u32;
                }
                _ => {
                    let start = boxes.len() as u32;
                    boxes.push(b);
                    keys.push((key, start..start + 1));
                }
            }
        }
        Self { keys, boxes }
    }

    fn get(&self, key: (u32, u32)) -> &[u32] {
        match self.keys.binary_search_by_key(&key, |(k, _)| *k) {
            Ok(i) => {
                let r = self.keys[i].1.clone();
                &self.boxes[r.start as usize..r.end as usize]
            }
            Err(_) => &[],
        }
    }

    fn keys(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.keys.iter().map(|(k, _)| *k)
    }

    fn approx_bytes(&self) -> usize {
        self.keys.capacity() * std::mem::size_of::<((u32, u32), std::ops::Range<u32>)>()
            + self.boxes.capacity() * std::mem::size_of::<u32>()
    }
}

#[derive(Debug)]
pub struct Index {
    nodes: Vec<Node>,
    sheets: Vec<Sheet>,
    /// For each (input tag, line): the boxes that are on that line or hold a
    /// node of it, in document order.
    by_line: LineIndex,
    /// (tag, path); relative paths are resolved against project_root or synctex_dir.
    inputs: Vec<(u32, PathBuf)>,
}

impl Index {
    /// Rough resident size of the parsed index, for the cache budget.
    pub(crate) fn approx_bytes(&self) -> usize {
        self.nodes.capacity() * std::mem::size_of::<Node>()
            + self.sheets.capacity() * std::mem::size_of::<Sheet>()
            + self.by_line.approx_bytes()
            + self.inputs.capacity() * std::mem::size_of::<(u32, PathBuf)>()
            + self
                .inputs
                .iter()
                .map(|(_, p)| p.as_os_str().len())
                .sum::<usize>()
    }
}

/// Generated TeX build output extensions that live in `synctex_dir` (e.g. `.lemmata/build`)
/// and never need a `project_root` filesystem probe during `Input:` resolution.
const GENERATED_EXTS: &[&str] = &[
    "aux", "toc", "bbl", "out", "nav", "snm", "vrb", "lof", "lot", "bcf", "idx", "ind", "glo",
    "gls", "acn", "acr",
];

const CASE_INSENSITIVE_FS: bool = lemmata_env::platform::CASE_INSENSITIVE_FS;

/// Maximum distance in PDF points to escape a `.sty`/`.cls`/generated node to a nearby
/// project-file leaf during `backward_preferring`.
const MAX_ESCAPE_DIST: f32 = 24.0;

fn is_generated_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| GENERATED_EXTS.iter().any(|g| ext.eq_ignore_ascii_case(g)))
}

/// Whether `rel` stays lexically confined beneath a root directory (no `..` escaping above depth 0,
/// no root/prefix component, no NUL byte).
fn stays_inside_root(rel: &Path) -> bool {
    if rel.as_os_str().as_encoded_bytes().contains(&0) {
        return false;
    }
    let mut depth: usize = 0;
    for c in rel.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::ParentDir => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return false,
        }
    }
    true
}

fn is_absolute_input(raw: &str) -> bool {
    let b = raw.as_bytes();
    Path::new(raw).is_absolute()
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'/' | b'\\'))
        || raw.starts_with(r"\\")
}

/// Resolves a SyncTeX `Input:` path:
/// - Absolute paths are normalized directly without any filesystem probe.
/// - Known generated extensions (`.aux`, `.toc`, `.bbl`, ...) resolve directly against
///   `synctex_dir` without probing `project_root`.
/// - Other relative paths resolve against `project_root` first when lexically confined and
///   permitted by `lemmata_env::fs::may_read` (regular file inside `project_root`), falling back
///   to `synctex_dir`.
fn resolve_input_path(raw: &str, project_root: &Path, synctex_dir: &Path) -> PathBuf {
    if is_absolute_input(raw) {
        return crate::normalize(raw);
    }
    let p = Path::new(raw);
    if is_generated_ext(p) || project_root == synctex_dir {
        return crate::normalize(&synctex_dir.join(p).to_string_lossy());
    }
    if stays_inside_root(p) {
        let in_root = project_root.join(p);
        if lemmata_env::fs::may_read(project_root, false, &in_root)
            && std::fs::metadata(&in_root).is_ok_and(|m| m.is_file())
        {
            return crate::normalize(&in_root.to_string_lossy());
        }
    }
    crate::normalize(&synctex_dir.join(p).to_string_lossy())
}

/// Normalizes a path string for matching: strips Windows `\\?\` prefixes, normalizes `\` to `/`,
/// collapses `/./` and redundant `/`, and lowercases when `case_insensitive` is set.
pub(crate) fn path_key(path: &Path, case_insensitive: bool) -> String {
    let raw = path.to_string_lossy();
    let mut s = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!("//{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    if s.contains('\\') {
        s = s.replace('\\', "/");
    }
    let unc_prefix = s.starts_with("//");
    while s.contains("/./") {
        s = s.replace("/./", "/");
    }
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    if unc_prefix {
        s.insert(0, '/');
    }
    while let Some(rest) = s.strip_prefix("./") {
        if rest.is_empty() {
            break;
        }
        s = rest.to_string();
    }
    if case_insensitive {
        s.to_lowercase()
    } else {
        s
    }
}

fn file_name_key(key: &str) -> Option<&str> {
    let trimmed = key.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.rsplit('/').next().unwrap_or(trimmed))
}

fn canonical_key(path: &Path, case_insensitive: bool) -> Option<String> {
    path.canonicalize()
        .ok()
        .map(|c| path_key(&c, case_insensitive))
}

/// Filters candidate boxes to `preferred_page` when that page is present in `boxes`;
/// otherwise returns all candidate boxes unchanged in document order.
pub(crate) fn select_preferred_page(
    boxes: Vec<PdfBox>,
    preferred_page: Option<u32>,
) -> Vec<PdfBox> {
    if let Some(pref) = preferred_page
        && boxes.iter().any(|b| b.page == pref)
    {
        return boxes.into_iter().filter(|b| b.page == pref).collect();
    }
    boxes
}

fn dist(span: (f32, f32), p: f32) -> f32 {
    if p < span.0 {
        span.0 - p
    } else if p > span.1 {
        p - span.1
    } else {
        0.0
    }
}

/// Why in-process SyncTeX parsing failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParseError {
    /// Exceeded byte or line limits (e.g. a gzip bomb): callers must NOT fall back to the CLI.
    Rejected,
    /// Unrecognized, malformed, or unreadable content: CLI fallback may be tried.
    Unsupported,
}

impl Index {
    /// Streams lines from `reader` using a single reused buffer, avoiding materializing the
    /// entire uncompressed `.synctex` file in memory at once.
    pub(crate) fn parse_reader<R: std::io::BufRead>(
        mut reader: R,
        project_root: &Path,
        synctex_dir: &Path,
        limit: u64,
    ) -> Result<Index, ParseError> {
        let (mut unit, mut mag, mut xoff, mut yoff) = (1.0f64, 1000.0f64, 0.0f64, 0.0f64);
        let (mut f, mut ox, mut oy) = (0.0f64, 0.0f64, 0.0f64);
        let mut inputs = Vec::new();
        let mut nodes: Vec<Node> = Vec::new();
        let mut sheets = Vec::new();
        let mut in_content = false;
        let mut in_sheet = false;
        let mut page = 0u32;
        // Open boxes, and the last node added at each level (sheet level first).
        let mut open: Vec<u32> = Vec::new();
        let mut last: Vec<u32> = vec![NONE];
        let mut saw_header = false;
        // No legitimate SyncTeX record exceeds 1 MiB; capping per-line reads prevents a single
        // newline-free stream from allocating up to `limit` bytes before failing.
        const MAX_LINE: u64 = 1 << 20;
        let mut buf = Vec::with_capacity(256);
        let mut total_bytes = 0u64;

        loop {
            buf.clear();
            let remaining = limit.saturating_sub(total_bytes).saturating_add(1);
            let step = remaining.min(MAX_LINE.saturating_add(1));
            let n = {
                use std::io::{BufRead, Read};
                reader
                    .by_ref()
                    .take(step)
                    .read_until(b'\n', &mut buf)
                    .map_err(|_| ParseError::Unsupported)?
            };
            if n == 0 {
                break;
            }
            if n as u64 > MAX_LINE {
                return Err(ParseError::Rejected);
            }
            total_bytes = total_bytes.saturating_add(n as u64);
            if total_bytes > limit {
                return Err(ParseError::Rejected);
            }
            if buf.ends_with(b"\n") {
                buf.pop();
                if buf.ends_with(b"\r") {
                    buf.pop();
                }
            }
            let raw_cow = String::from_utf8_lossy(&buf);
            let raw = raw_cow.as_ref();
            if !saw_header {
                saw_header = true;
                if !raw.starts_with("SyncTeX Version") {
                    return Err(ParseError::Unsupported);
                }
                continue;
            }
            let Some(c) = raw.chars().next() else {
                continue;
            };
            let rest = &raw[c.len_utf8()..];
            // Inputs are listed before the content and again after it (aux files).
            if let Some(r) = raw.strip_prefix("Input:") {
                let (tag, path) = r.split_once(':').ok_or(ParseError::Unsupported)?;
                let resolved = resolve_input_path(path, project_root, synctex_dir);
                inputs.push((tag.parse().map_err(|_| ParseError::Unsupported)?, resolved));
                continue;
            }
            if !in_content {
                let num = |k: &str| {
                    raw.strip_prefix(k)
                        .and_then(|v| v.trim().parse::<f64>().ok())
                };
                if raw == "Content:" {
                    f = unit * mag / 1000.0 / SP_PER_BP;
                    ox = xoff / SP_PER_BP;
                    oy = yoff / SP_PER_BP;
                    in_content = true;
                } else if let Some(v) = num("Magnification:") {
                    mag = v;
                } else if let Some(v) = num("Unit:") {
                    unit = v;
                } else if let Some(v) = num("X Offset:") {
                    xoff = v;
                } else if let Some(v) = num("Y Offset:") {
                    yoff = v;
                }
                continue;
            }
            match c {
                '{' => {
                    if let Some(prev) = sheets
                        .last_mut()
                        .filter(|s: &&mut Sheet| s.end == usize::MAX)
                    {
                        prev.end = nodes.len();
                    }
                    page = rest.trim().parse().map_err(|_| ParseError::Unsupported)?;
                    sheets.push(Sheet {
                        page,
                        first: NONE,
                        start: nodes.len(),
                        end: usize::MAX,
                    });
                    in_sheet = true;
                    open.clear();
                    last = vec![NONE];
                }
                '}' => {
                    if in_sheet {
                        if let Some(s) = sheets.last_mut() {
                            s.end = nodes.len();
                        }
                        in_sheet = false;
                    }
                    open.clear();
                    last = vec![NONE];
                }
                ']' | ')' => {
                    if !in_sheet {
                        continue;
                    }
                    if open.pop().is_some() {
                        last.pop();
                    }
                }
                '[' | '(' | 'h' | 'v' | 'x' | 'k' | 'g' | '$' => {
                    if !in_sheet {
                        continue;
                    }
                    let mut parts = rest.split(':');
                    let mut ids = parts.next().ok_or(ParseError::Unsupported)?.split(',');
                    let tag: u32 = ids
                        .next()
                        .ok_or(ParseError::Unsupported)?
                        .parse()
                        .map_err(|_| ParseError::Unsupported)?;
                    let line: u32 = ids
                        .next()
                        .ok_or(ParseError::Unsupported)?
                        .parse()
                        .map_err(|_| ParseError::Unsupported)?;
                    let mut pos = parts.next().ok_or(ParseError::Unsupported)?.split(',');
                    let h = pos
                        .next()
                        .ok_or(ParseError::Unsupported)?
                        .parse::<i64>()
                        .map_err(|_| ParseError::Unsupported)? as f64;
                    let v = pos
                        .next()
                        .ok_or(ParseError::Unsupported)?
                        .parse::<i64>()
                        .map_err(|_| ParseError::Unsupported)? as f64;
                    // Width, height and depth, as many as the record has.
                    let mut dims = [0.0f64; 3];
                    for (slot, n) in dims
                        .iter_mut()
                        .zip(parts.next().into_iter().flat_map(|s| s.split(',')))
                    {
                        *slot = n.parse::<i64>().map_err(|_| ParseError::Unsupported)? as f64 * f;
                    }
                    let d = |i: usize| dims[i];
                    let kind = match c {
                        '[' => Kind::VBox,
                        '(' => Kind::HBox,
                        'h' | 'v' => Kind::Void,
                        'k' => Kind::Kern,
                        'g' => Kind::Glue,
                        '$' => Kind::Math,
                        _ => Kind::Current,
                    };
                    let idx = nodes.len() as u32;
                    let parent = open.last().copied().unwrap_or(NONE);
                    nodes.push(Node {
                        kind,
                        tag,
                        line,
                        page,
                        parent,
                        child: NONE,
                        next: NONE,
                        h: (h * f + ox) as f32,
                        v: (v * f + oy) as f32,
                        w: d(0) as f32,
                        height: if kind == Kind::Kern { 0.0 } else { d(1) as f32 },
                        depth: if kind == Kind::Kern { 0.0 } else { d(2) as f32 },
                    });
                    // Link as the next sibling, or as the first child of the open box.
                    let prev = *last.last().ok_or(ParseError::Unsupported)?;
                    if prev != NONE {
                        nodes[prev as usize].next = idx;
                    } else if parent != NONE {
                        nodes[parent as usize].child = idx;
                    } else if let Some(s) = sheets.last_mut() {
                        s.first = idx;
                    }
                    *last.last_mut().ok_or(ParseError::Unsupported)? = idx;
                    if matches!(c, '[' | '(') {
                        open.push(idx);
                        last.push(NONE);
                    }
                }
                _ => {}
            }
        }
        if !in_content || sheets.is_empty() {
            return Err(ParseError::Unsupported);
        }
        if let Some(s) = sheets.last_mut().filter(|s| s.end == usize::MAX) {
            s.end = nodes.len();
        }
        let mut pairs: Vec<((u32, u32), u32)> = Vec::with_capacity(nodes.len());
        for (i, n) in nodes.iter().enumerate() {
            let boxed = if matches!(n.kind, Kind::VBox | Kind::HBox) {
                i as u32
            } else {
                n.parent
            };
            if n.line > 0 && boxed != NONE {
                pairs.push(((n.tag, n.line), boxed));
            }
        }
        let by_line = LineIndex::from_pairs(pairs);
        Ok(Index {
            nodes,
            sheets,
            by_line,
            inputs,
        })
    }

    /// Tags of the recorded inputs that are the same file as `path`.
    fn tags_for(&self, path: &Path) -> Vec<u32> {
        self.tags_for_with_case(path, CASE_INSENSITIVE_FS)
    }

    /// Cross-platform testable helper for `tags_for`, allowing explicit case sensitivity control.
    pub(crate) fn tags_for_with_case(&self, path: &Path, case_insensitive: bool) -> Vec<u32> {
        let want_key = path_key(path, case_insensitive);
        let want_name = file_name_key(&want_key);
        let mut want_canon: Option<Option<String>> = None;
        self.inputs
            .iter()
            .filter(|(_, p)| {
                let p_key = path_key(p, case_insensitive);
                if p_key == want_key {
                    return true;
                }
                if want_name.is_some() && file_name_key(&p_key) == want_name {
                    let wc =
                        want_canon.get_or_insert_with(|| canonical_key(path, case_insensitive));
                    wc.is_some() && canonical_key(p, case_insensitive) == *wc
                } else {
                    false
                }
            })
            .map(|(t, _)| *t)
            .collect()
    }

    pub fn forward(&self, tex_file: &Path, line: u32) -> Vec<PdfBox> {
        self.forward_with_hint(tex_file, line, None, None)
    }

    /// Forward search with optional `fallback_line` (e.g. closing `\end{align}` / `\end{tabular}`
    /// tried before nearest-line `abs_diff`) and optional `preferred_page` (1-based PDF page kept
    /// when candidate hits span multiple pages, e.g. Beamer overlays).
    pub fn forward_with_hint(
        &self,
        tex_file: &Path,
        line: u32,
        fallback_line: Option<u32>,
        preferred_page: Option<u32>,
    ) -> Vec<PdfBox> {
        let tags = self.tags_for(tex_file);
        if tags.is_empty() {
            return Vec::new();
        }
        let exact = self.hits(&tags, line);
        if !exact.is_empty() {
            return select_preferred_page(exact, preferred_page);
        }
        if let Some(fb) = fallback_line
            && fb != line
        {
            let fb_hits = self.hits(&tags, fb);
            if !fb_hits.is_empty() {
                return select_preferred_page(fb_hits, preferred_page);
            }
        }
        let mut lines: Vec<u32> = self
            .by_line
            .keys()
            .filter(|(t, _)| tags.contains(t))
            .map(|(_, l)| l)
            .collect();
        // Nearest line with a hit, a later one if two are equally far (like synctex).
        lines.sort_unstable_by_key(|&l| (l.abs_diff(line), l < line));
        lines.dedup();
        for l in lines.into_iter().take(32) {
            let hits = self.hits(&tags, l);
            if !hits.is_empty() {
                return select_preferred_page(hits, preferred_page);
            }
        }
        Vec::new()
    }

    /// The boxes holding source line `line`, in document order.
    fn hits(&self, tags: &[u32], line: u32) -> Vec<PdfBox> {
        let mine = |n: &Node| n.line == line && tags.contains(&n.tag);
        let mut out = Vec::new();
        let mut boxes: Vec<u32> = tags
            .iter()
            .flat_map(|&t| self.by_line.get((t, line)))
            .copied()
            .collect();
        boxes.sort_unstable();
        boxes.dedup();
        for b in boxes.into_iter().map(|i| &self.nodes[i as usize]) {
            // `best` is the node of the line to point at: a lone "current" mark
            // gives way to what follows it, but only before the first kern, glue
            // or math node; anything of another line in between starts over.
            let (mut best, mut seen_other) = (None::<&Node>, false);
            let (mut first, mut stray) = (None::<&Node>, false);
            let kids = self.children(b.child, |k, g| mine(k) && mine(g));
            for (_, n) in kids {
                first.get_or_insert(n);
                match n.kind {
                    Kind::VBox | Kind::HBox => {}
                    Kind::Void => {
                        seen_other = true;
                        if !mine(n) {
                            if best.is_none_or(|p| p.kind == Kind::Current) {
                                best = None;
                            }
                            stray = true;
                        }
                    }
                    Kind::Current => {
                        if mine(n) && best.is_none_or(|p| p.kind == Kind::Current && !seen_other) {
                            best = Some(n);
                        }
                    }
                    Kind::Kern | Kind::Glue | Kind::Math => {
                        seen_other = true;
                        if !mine(n) {
                            if best.is_none_or(|p| p.kind == Kind::Current) {
                                best = None;
                            }
                            stray = true;
                        } else if best.is_none_or(|p| p.kind == Kind::Current) {
                            best = Some(n);
                        }
                    }
                }
            }
            let whole_box = b.kind == Kind::HBox && mine(b) && first.is_some_and(mine) && !stray;
            let (x, y, mut shown) = if whole_box {
                // A box whose own line this is is framed by the line it sits in.
                (b.h, b.v, self.parent_hbox(b).unwrap_or(b))
            } else if let Some(n) = best {
                (n.visible_h(), n.v, b)
            } else {
                continue;
            };
            // Boxes wrapping nothing but this one are the same line.
            while let Some(p) = self.parent_hbox(shown).filter(|p| self.only_child(p)) {
                shown = p;
            }
            out.push(PdfBox {
                page: b.page,
                x: x as f64,
                y: y as f64,
                h: shown.h as f64,
                v: (shown.v + shown.depth) as f64,
                width: shown.w as f64,
                height: (shown.height + shown.depth) as f64,
            });
        }
        out
    }

    pub fn backward(&self, page: u32, x: f64, y: f64) -> Option<SourceLocation> {
        let (x, y) = (x as f32, y as f32);
        let n = self.hit_node(page, x, y)?;
        let path = self.input_path(n.tag)?;
        Some(SourceLocation {
            file: path.to_path_buf(),
            line: n.line,
            column: None,
        })
    }

    /// Inverse search that prefers project files over `.sty`/`.cls`/generated wrapper nodes:
    /// 1. If the directly hit node belongs to a project file with `line > 0`, return it.
    /// 2. Otherwise walk enclosing `parent` boxes looking for the closest `line > 0` ancestor
    ///    belonging to a project file.
    /// 3. Otherwise pick the nearest project-file leaf on `page` within `24pt`.
    /// 4. If none exists within `24pt`, fall back to the directly hit node.
    pub fn backward_preferring<F: Fn(&Path) -> bool>(
        &self,
        page: u32,
        x: f64,
        y: f64,
        is_project_file: F,
    ) -> Option<SourceLocation> {
        let (x32, y32) = (x as f32, y as f32);
        let n = self.hit_node(page, x32, y32)?;
        if n.line > 0
            && let Some(path) = self.input_path(n.tag)
            && is_project_file(path)
        {
            return Some(SourceLocation {
                file: path.to_path_buf(),
                line: n.line,
                column: None,
            });
        }

        // Escape `.sty`/macro wrapper leaves by walking parent boxes.
        let mut cur = n.parent;
        while cur != NONE {
            let Some(pnode) = self.nodes.get(cur as usize) else {
                break;
            };
            if pnode.line > 0
                && let Some(path) = self.input_path(pnode.tag)
                && is_project_file(path)
            {
                return Some(SourceLocation {
                    file: path.to_path_buf(),
                    line: pnode.line,
                    column: None,
                });
            }
            cur = pnode.parent;
        }

        // No project ancestor: pick the nearest project-file leaf on the same page within 24pt.
        let project_tags: HashMap<u32, &Path> = self
            .inputs
            .iter()
            .filter(|(_, p)| is_project_file(p))
            .map(|(t, p)| (*t, p.as_path()))
            .collect();
        if !project_tags.is_empty() {
            let max_d2 = MAX_ESCAPE_DIST * MAX_ESCAPE_DIST;
            let mut best: Option<(f32, bool, &Path, u32)> = None;
            for cand in self.page_nodes(page) {
                if cand.line == 0 || cand.child != NONE {
                    continue;
                }
                let Some(&path) = project_tags.get(&cand.tag) else {
                    continue;
                };
                let dx = dist(cand.h_span(), x32);
                let dy = dist(cand.v_span(), y32);
                let d2 = dx * dx + dy * dy;
                if d2 > max_d2 {
                    continue;
                }
                let echo = self.is_echo(cand);
                let better = match best {
                    None => true,
                    Some((bd2, becho, _, _)) => {
                        d2 < bd2 - 1e-3 || ((d2 - bd2).abs() <= 1e-3 && !echo && becho)
                    }
                };
                if better {
                    best = Some((d2, echo, path, cand.line));
                }
            }
            if let Some((_, _, path, line)) = best {
                return Some(SourceLocation {
                    file: path.to_path_buf(),
                    line,
                    column: None,
                });
            }
        }

        let path = self.input_path(n.tag)?;
        Some(SourceLocation {
            file: path.to_path_buf(),
            line: n.line,
            column: None,
        })
    }

    fn hit_node(&self, page: u32, x: f32, y: f32) -> Option<&Node> {
        if self.over_text(page, x, y) {
            self.descend(page, x, y)
        } else {
            self.nearest(self.page_nodes(page).iter(), x, y)
        }
    }

    fn input_path(&self, tag: u32) -> Option<&Path> {
        self.inputs
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, p)| p.as_path())
    }

    /// Off the text: the closest kern, glue or math node on the page.
    fn nearest<'a>(
        &self,
        nodes: impl Iterator<Item = &'a Node>,
        x: f32,
        y: f32,
    ) -> Option<&'a Node> {
        let mut best: Option<(f32, &Node)> = None;
        for n in nodes {
            if matches!(n.kind, Kind::VBox | Kind::HBox | Kind::Void)
                || n.line == 0
                || self.is_echo(n)
            {
                continue;
            }
            let d = (n.h - x).powi(2) + (n.v - y).powi(2);
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, n));
            }
        }
        best.map(|b| b.1)
    }

    /// A "current" mark with the line of its own box only repeats the box.
    fn is_echo(&self, n: &Node) -> bool {
        n.kind == Kind::Current
            && self
                .nodes
                .get(n.parent as usize)
                .is_some_and(|p| (p.tag, p.line) == (n.tag, n.line))
    }

    /// Walks down the boxes, always into the child nearest the point using 2D `(primary,
    /// secondary)` distance with `1e-3` epsilon tie-breaking so multi-column layouts never snap
    /// to the wrong column.
    fn descend(&self, page: u32, x: f32, y: f32) -> Option<&Node> {
        const EPS: f32 = 1e-3;
        let is_point =
            |n: &Node| matches!(n.kind, Kind::Kern | Kind::Glue | Kind::Math | Kind::Current);
        let mut level = self.sheet(page)?.first;
        let mut along_h = false;
        let mut hit = None;
        while level != NONE {
            let kids = self.children(level, |k, g| (k.tag, k.line) == (g.tag, g.line));
            let only_echoes = kids.iter().all(|(_, n)| self.is_echo(n));
            let primary_of = |n: &Node| {
                if along_h {
                    dist(n.h_span(), x)
                } else {
                    dist(n.v_span(), y)
                }
            };
            let mut min_primary = f32::INFINITY;
            for &(_, n) in &kids {
                if self.is_echo(n) && !only_echoes {
                    continue;
                }
                let p = primary_of(n);
                if p < min_primary {
                    min_primary = p;
                }
            }
            // Inside an HBox, SyncTeX point leaves (`k`, `g`, `x`, `$`) carry only baseline `v`
            // with no height/depth, whereas sibling boxes (such as zero-width `\strut` boxes)
            // span `[v - height, v + depth]`. When both appear at the same primary distance,
            // compare baselines so a strut box on the same line never hijacks a leaf.
            let (mut has_point, mut has_box) = (false, false);
            if along_h {
                for &(_, n) in &kids {
                    if self.is_echo(n) && !only_echoes {
                        continue;
                    }
                    if primary_of(n) <= min_primary + EPS {
                        if is_point(n) {
                            has_point = true;
                        } else {
                            has_box = true;
                        }
                    }
                }
            }
            let use_baseline = along_h && has_point && has_box;
            let mut best: Option<(f32, u32)> = None;
            for (i, n) in kids {
                if self.is_echo(n) && !only_echoes {
                    continue;
                }
                if primary_of(n) <= min_primary + EPS {
                    let secondary = if along_h {
                        if use_baseline {
                            (n.v - y).abs()
                        } else {
                            dist(n.v_span(), y)
                        }
                    } else {
                        dist(n.h_span(), x)
                    };
                    if best.is_none_or(|(bs, _)| secondary < bs - EPS) {
                        best = Some((secondary, i));
                    }
                }
            }
            // A box with nothing to choose from (only echoes, say): the box itself is the answer.
            let Some((_, i)) = best else { break };
            let n = &self.nodes[i as usize];
            hit = Some(n);
            level = n.child;
            along_h = n.kind != Kind::VBox;
        }
        hit
    }
}

impl Index {
    fn parent_hbox(&self, n: &Node) -> Option<&Node> {
        self.nodes
            .get(n.parent as usize)
            .filter(|p| p.kind == Kind::HBox)
    }

    fn only_child(&self, p: &Node) -> bool {
        p.child != NONE && self.nodes[p.child as usize].next == NONE
    }

    /// The nodes from `first` on, without the kern and glue that close a
    /// line (`\parfillskip`) when `closing` accepts the pair: they are not a target.
    fn children(&self, first: u32, closing: impl Fn(&Node, &Node) -> bool) -> Vec<(u32, &Node)> {
        let mut kids = Vec::new();
        let mut i = first;
        while i != NONE {
            kids.push((i, &self.nodes[i as usize]));
            i = self.nodes[i as usize].next;
        }
        if let [.., (_, k), (_, g)] = kids[..]
            && k.kind == Kind::Kern
            && g.kind == Kind::Glue
            && closing(k, g)
        {
            kids.truncate(kids.len() - 2);
        }
        kids
    }
}

impl Index {
    /// Whether the point is inside a horizontal box, i.e. on a line of text.
    pub fn over_text(&self, page: u32, x: f32, y: f32) -> bool {
        self.page_nodes(page)
            .iter()
            .any(|n| n.kind == Kind::HBox && n.contains(x, y))
    }

    fn sheet(&self, page: u32) -> Option<&Sheet> {
        self.sheets.iter().find(|s| s.page == page)
    }

    fn page_nodes(&self, page: u32) -> &[Node] {
        self.sheet(page)
            .map_or(&[], |s| &self.nodes[s.start..s.end.min(self.nodes.len())])
    }
}
