//! The bibliography manager's side: every entry with its place in the file,
//! duplicates, and minimal edits (remove or rename exactly one entry).

use crate::{Entry, Error, make_entry};
use biblatex::ChunksExt;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// Where one `@type{key, …}` sits in a .bib file (byte offsets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub kind: String,
    pub key: String,
    pub start: usize,
    pub end: usize,
    pub key_start: usize,
    pub key_end: usize,
    /// 1-based line of the `@`.
    pub line: usize,
    /// False when the file ends before the entry does: its span runs to the end of the file.
    pub closed: bool,
}

/// The entries of a .bib text, without `@comment`, `@string` and `@preamble`.
pub fn scan(src: &str) -> Vec<Span> {
    let mut all = blocks(src);
    all.retain(|s| {
        !matches!(
            s.kind.to_lowercase().as_str(),
            "comment" | "string" | "preamble"
        )
    });
    all
}

/// Every `@kind{…}` block of a .bib text, `@string` and the like included.
/// Skips `%` comments outside entries and tracks `"..."` quoted strings inside entry bodies.
fn blocks(src: &str) -> Vec<Span> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut line, mut counted) = (0, 1, 0);
    while i < b.len() {
        if b[i] == b'%' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i] != b'@' {
            i += 1;
            continue;
        }
        line += src[counted..i].matches('\n').count();
        counted = i;
        let start = i;
        let mut j = i + 1;
        while j < b.len() && b[j].is_ascii_alphabetic() {
            j += 1;
        }
        let kind = src[i + 1..j].to_string();
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let close = match b.get(j) {
            Some(b'{') => b'}',
            Some(b'(') => b')',
            _ => {
                i += 1;
                continue;
            }
        };
        let body = j + 1;
        // Braces nest; a backslash escapes the next byte; quotes at brace depth 0 hide `close`.
        let (mut depth, mut in_quote, mut k) = (0usize, false, body);
        while k < b.len() {
            match b[k] {
                b'\\' => k += 1,
                b'"' if depth == 0 => in_quote = !in_quote,
                b'{' => depth += 1,
                b'}' if close == b'}' && depth == 0 && !in_quote => break,
                b'}' => depth = depth.saturating_sub(1),
                c if c == close && depth == 0 && !in_quote => break,
                _ => {}
            }
            k += 1;
        }
        let end = (k + 1).min(b.len());
        i = end;
        // Up to the closing delimiter, so an entry without a comma (`@misc{k}`) has the key `k`.
        let inner = k.min(b.len());
        let comma = src[body..inner].find(',').map_or(inner, |c| body + c);
        let raw = &src[body..comma];
        let lead = raw.len() - raw.trim_start().len();
        let key = raw.trim().to_string();
        out.push(Span {
            kind,
            key_start: body + lead,
            key_end: body + lead + key.len(),
            key,
            start,
            end,
            line,
            closed: k < b.len(),
        });
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct ManagedEntry {
    #[serde(flatten)]
    pub entry: Entry,
    /// 1-based line of the entry in `file`.
    #[serde(skip_serializing)]
    pub line: usize,
    pub doi: String,
    /// All fields, by name.
    pub fields: BTreeMap<String, String>,
    /// Whether any .tex file of the project cites the key.
    pub cited: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Duplicate {
    /// "key", "doi" or "title".
    pub kind: &'static str,
    pub value: String,
    /// Indices into `Library::entries`.
    pub entries: Vec<usize>,
}

#[derive(Debug, Serialize)]
pub struct Library {
    pub files: Vec<String>,
    pub entries: Vec<ManagedEntry>,
    pub duplicates: Vec<Duplicate>,
    /// Cited in the .tex files but defined in no .bib file.
    pub missing: Vec<String>,
}

/// Every entry of `files` with its line, fields and duplicate groups.
/// `cited` is the project's cited keys (see `cited_keys`).
/// When `!trusted`, files that escape `root` (including external symlinks) are skipped.
pub fn library(root: &Path, trusted: bool, files: &[String], cited: &[String]) -> Library {
    let cited_set: HashSet<&str> = cited.iter().map(String::as_str).collect();
    let all_cited = cited_set.contains("*");
    let mut entries = Vec::new();
    let mut kept_files = Vec::new();
    for file in files {
        let Ok(src) = lemmata_env::fs::read_project_text(
            root,
            trusted,
            Path::new(file),
            lemmata_env::fs::TEXT_LIMIT,
        ) else {
            continue;
        };
        kept_files.push(file.clone());
        for (span, parsed) in parse_spans(&src) {
            let fields: BTreeMap<String, String> = parsed
                .as_ref()
                .map(|e| {
                    e.fields
                        .iter()
                        .map(|(k, v)| (k.clone(), v.format_verbatim()))
                        .collect()
                })
                .unwrap_or_default();
            entries.push(ManagedEntry {
                cited: all_cited || cited_set.contains(span.key.as_str()),
                doi: fields.get("doi").cloned().unwrap_or_default(),
                line: span.line,
                fields,
                entry: entry_of(&span, &parsed, file),
            });
        }
    }
    let known: HashSet<&str> = entries.iter().map(|e| e.entry.key.as_str()).collect();
    let missing = cited
        .iter()
        .filter(|k| *k != "*" && !known.contains(k.as_str()))
        .cloned()
        .collect();
    let duplicates = duplicates(&entries);
    Library {
        files: kept_files,
        entries,
        duplicates,
        missing,
    }
}

impl Library {
    /// The entry whose DOI is `doi` (any spelling of it: a URL, `doi:`, upper case).
    pub fn with_doi(&self, doi: &str) -> Option<&ManagedEntry> {
        let want = norm_doi(doi);
        self.entries
            .iter()
            .find(|e| !want.is_empty() && norm_doi(&e.doi) == want)
    }
}

/// Each entry of `src` with its place. Fast-paths whole-file `parse_bib(src)` in O(N) time
/// (`BUG-138`), falling back to per-entry parsing (with the file's `@string` prefix) only when
/// the whole file fails to parse or its entries do not align 1-to-1 with `scan(src)` (e.g. a
/// syntax error, duplicate key, or undefined `@string` abbreviation).
pub(crate) fn parse_spans(src: &str) -> Vec<(Span, Option<biblatex::Entry>)> {
    let all_blocks = blocks(src);
    let mut spans = Vec::new();
    let mut string_slices: Vec<&str> = Vec::new();
    for s in all_blocks {
        if s.kind.eq_ignore_ascii_case("string") {
            string_slices.push(&src[s.start..s.end]);
        } else if !s.kind.eq_ignore_ascii_case("comment")
            && !s.kind.eq_ignore_ascii_case("preamble")
        {
            spans.push(s);
        }
    }
    if spans.is_empty() {
        return Vec::new();
    }

    if let Ok(bib) = crate::parse_bib(src)
        && bib.len() == spans.len()
    {
        if bib.iter().zip(&spans).all(|(e, s)| e.key == s.key) {
            return spans.into_iter().zip(bib.into_iter().map(Some)).collect();
        }
        let mut unique = HashSet::with_capacity(spans.len());
        if spans.iter().all(|s| unique.insert(s.key.as_str())) {
            let mut by_key: HashMap<String, biblatex::Entry> =
                bib.into_iter().map(|e| (e.key.clone(), e)).collect();
            if spans.iter().all(|s| by_key.contains_key(&s.key)) {
                return spans
                    .into_iter()
                    .map(|s| {
                        let e = by_key.remove(&s.key);
                        (s, e)
                    })
                    .collect();
            }
        }
    }

    let prefix = string_slices.join("\n");
    spans
        .into_iter()
        .map(|span| {
            let parsed = if prefix.is_empty() {
                crate::parse_bib(&src[span.start..span.end])
            } else {
                let slice = format!("{prefix}\n{}", &src[span.start..span.end]);
                crate::parse_bib(&slice)
            }
            .ok()
            .and_then(|b| b.iter().next().cloned());
            (span, parsed)
        })
        .collect()
}

/// The picker's entry for `span`; a blank one with the key and kind when it didn't parse.
pub(crate) fn entry_of(span: &Span, parsed: &Option<biblatex::Entry>, file: &str) -> Entry {
    let line = u32::try_from(span.line).unwrap_or(u32::MAX);
    let mut entry = match parsed {
        Some(e) => make_entry(e, file, line),
        None => Entry {
            key: span.key.clone(),
            kind: span.kind.to_lowercase(),
            title: String::new(),
            authors: String::new(),
            names: String::new(),
            year: String::new(),
            file: file.to_string(),
            line,
        },
    };
    // The text's own spelling of the key, which is what \cite must match.
    entry.key = span.key.clone();
    entry
}

pub fn norm_doi(doi: &str) -> String {
    let d = doi.trim().to_lowercase();
    let d = d
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("dx.doi.org/")
        .trim_start_matches("doi.org/")
        .trim_start_matches("doi:");
    d.trim().to_string()
}

fn norm_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Groups of entries sharing a key (BibTeX ignores case), a DOI or a title.
/// Titles under 10 letters are too generic to count.
pub fn duplicates(entries: &[ManagedEntry]) -> Vec<Duplicate> {
    let mut out: Vec<Duplicate> = Vec::new();
    let mut seen: HashSet<Vec<usize>> = HashSet::new();
    for kind in ["key", "doi", "title"] {
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, e) in entries.iter().enumerate() {
            let id = match kind {
                "key" => e.entry.key.to_lowercase(),
                "doi" => norm_doi(&e.doi),
                _ => norm_title(&e.entry.title),
            };
            if id.is_empty() || (kind == "title" && id.chars().count() < 10) {
                continue;
            }
            groups.entry(id).or_default().push(i);
        }
        for (value, ids) in groups {
            // Two entries with one key often share a title too; report it once.
            if ids.len() > 1 && seen.insert(ids.clone()) {
                out.push(Duplicate {
                    kind,
                    value,
                    entries: ids,
                });
            }
        }
    }
    out
}

fn stale_entry_error() -> Error {
    Error(
        "That entry has changed since the list was read. Reopen the manager and try again.".into(),
    )
}

fn find<'a>(spans: &'a [Span], key: &str, line: usize) -> Result<&'a Span, Error> {
    spans
        .iter()
        .find(|s| s.line == line && s.key == key)
        .ok_or_else(stale_entry_error)
}

/// True when an entry lacks its closing brace and runs on over another `@type{...}` block.
fn entry_swallows(src: &str, s: &Span) -> bool {
    src[s.start + 1..s.end].lines().skip(1).any(|l| {
        let l = l.trim_start();
        let kind = l.strip_prefix('@').unwrap_or("");
        let name = kind.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        l.starts_with('@') && name.len() < kind.len() && name.trim_start().starts_with(['{', '('])
    })
}

fn check_well_formed(src: &str, s: &Span) -> Result<(), Error> {
    if !s.closed || entry_swallows(src, s) {
        return Err(Error(format!(
            "The entry {} has no closing brace, so editing it would affect everything after it. Fix it in the .bib file first.",
            s.key
        )));
    }
    Ok(())
}

fn remove_span_from_buffer(out: &mut String, s: &Span) {
    // Take the entry's whole lines, unless other text shares them.
    let line_start = out[..s.start].rfind('\n').map_or(0, |n| n + 1);
    let a = if out[line_start..s.start].trim().is_empty() {
        line_start
    } else {
        s.start
    };
    let line_end = out[s.end..].find('\n').map_or(out.len(), |n| s.end + n + 1);
    let b = if a == line_start && out[s.end..line_end].trim().is_empty() {
        line_end
    } else {
        s.end
    };
    let (head, mut tail) = (&out[..a], &out[b..]);
    // Don't leave two blank lines where one entry used to be.
    if head.is_empty() || head.ends_with("\n\n") || head.ends_with("\r\n\r\n") {
        tail = tail.trim_start_matches(['\n', '\r']);
    }
    let mut next = format!("{head}{tail}");
    if tail.is_empty() {
        if next.ends_with("\r\n\r\n") {
            next.truncate(next.len() - 2);
        } else if next.ends_with("\n\n") {
            next.pop();
        }
    }
    *out = next;
}

/// `src` without the entry `key` at `line`, and without the line(s) it
/// occupied. The rest of the file is untouched.
pub fn remove_entry(src: &str, key: &str, line: usize) -> Result<String, Error> {
    remove_entries(src, &[(key, line)])
}

/// `src` without the entries matching each `(key, line)` in `targets` (1-based starting line).
/// Matched spans are sorted by descending `span.start` byte offset so multiple removals in the
/// same file — including compact entries sharing a single line — never shift earlier offsets.
pub fn remove_entries(src: &str, targets: &[(&str, usize)]) -> Result<String, Error> {
    if targets.is_empty() {
        return Ok(src.to_string());
    }
    let spans = scan(src);
    let mut used = HashSet::with_capacity(targets.len());
    let mut matched: Vec<&Span> = Vec::with_capacity(targets.len());
    for &(key, line) in targets {
        let Some((idx, s)) = spans
            .iter()
            .enumerate()
            .find(|(idx, s)| !used.contains(idx) && s.line == line && s.key == key)
        else {
            return Err(stale_entry_error());
        };
        if !s.closed || entry_swallows(src, s) {
            return Err(Error(format!(
                "The entry {key} has no closing brace, so removing it would take everything after it. Fix it in the .bib file first."
            )));
        }
        used.insert(idx);
        matched.push(s);
    }
    matched.sort_by_key(|s| std::cmp::Reverse(s.start));
    let mut out = src.to_string();
    for s in matched {
        remove_span_from_buffer(&mut out, s);
    }
    Ok(out)
}

struct RawField<'a> {
    name: &'a str,
    name_start: usize,
    value: &'a str,
    val_end: usize,
    has_comma: bool,
}

struct EntryBody<'a> {
    has_header_comma: bool,
    fields: Vec<RawField<'a>>,
}

/// Scans top-level `name = value` fields directly from the raw BibTeX entry `span` so raw value
/// formatting (protective braces, `@string` identifiers, `#` concatenation) is preserved verbatim.
fn scan_entry_fields<'a>(src: &'a str, span: &Span) -> EntryBody<'a> {
    let b = src.as_bytes();
    let close_pos = span.end.saturating_sub(1);
    let mut pos = span.key_end.min(close_pos);
    while pos < close_pos && b[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos >= close_pos || b[pos] != b',' {
        return EntryBody {
            has_header_comma: false,
            fields: Vec::new(),
        };
    }
    pos += 1;
    let mut fields = Vec::new();
    while pos < close_pos {
        while pos < close_pos && b[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= close_pos {
            break;
        }
        if b[pos] == b'%' {
            while pos < close_pos && b[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        let name_start = pos;
        while pos < close_pos
            && !b[pos].is_ascii_whitespace()
            && !matches!(
                b[pos],
                b'=' | b',' | b'{' | b'}' | b'(' | b')' | b'"' | b'#' | b'%'
            )
        {
            pos += 1;
        }
        let name_end = pos;
        if name_start == name_end {
            break;
        }
        while pos < close_pos && b[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= close_pos || b[pos] != b'=' {
            break;
        }
        pos += 1;
        while pos < close_pos && b[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let val_start = pos;
        let (mut depth, mut in_quote) = (0usize, false);
        while pos < close_pos {
            match b[pos] {
                b'\\' => {
                    if pos + 1 < close_pos {
                        pos += 2;
                        continue;
                    }
                }
                b'"' if depth == 0 => in_quote = !in_quote,
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                b',' if depth == 0 && !in_quote => break,
                _ => {}
            }
            pos += 1;
        }
        let trimmed_val = src[val_start..pos].trim_end();
        let val_end = val_start + trimmed_val.len();
        let has_comma = pos < close_pos && b[pos] == b',';
        if has_comma {
            pos += 1;
        }
        if !trimmed_val.is_empty() {
            fields.push(RawField {
                name: &src[name_start..name_end],
                name_start,
                value: trimmed_val,
                val_end,
                has_comma,
            });
        }
    }
    EntryBody {
        has_header_comma: true,
        fields,
    }
}

fn detect_field_indent<'a>(src: &'a str, span: &Span, fields: &[RawField<'_>]) -> &'a str {
    for f in fields {
        if let Some(rel) = src[span.start..f.name_start].rfind('\n') {
            let line_start = span.start + rel + 1;
            let prefix = &src[line_start..f.name_start];
            if prefix.bytes().all(|b| b == b' ' || b == b'\t') {
                return prefix;
            }
        }
    }
    "  "
}

fn build_merged_entry(
    kept_src: &str,
    kept_span: &Span,
    kept_body: &EntryBody<'_>,
    added: &[(&str, &str)],
) -> String {
    let close_idx = kept_span.end - 1;
    let entry_slice = &kept_src[kept_span.start..kept_span.end];
    let multiline = entry_slice.contains('\n');
    let newline = if entry_slice.contains("\r\n") || (!multiline && kept_src.contains("\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    let indent = detect_field_indent(kept_src, kept_span, &kept_body.fields);
    let b = kept_src.as_bytes();
    let mut tail_ws_start = close_idx;
    while tail_ws_start > kept_span.key_end && b[tail_ws_start - 1].is_ascii_whitespace() {
        tail_ws_start -= 1;
    }

    let format_added = |trailing_comma: bool| -> String {
        let mut buf = String::new();
        for (idx, (name, val)) in added.iter().enumerate() {
            let comma = if trailing_comma || idx + 1 < added.len() {
                ","
            } else {
                ""
            };
            if multiline {
                buf.push_str(newline);
                buf.push_str(indent);
                buf.push_str(name);
                buf.push_str(" = ");
                buf.push_str(val);
                buf.push_str(comma);
            } else {
                buf.push(' ');
                buf.push_str(name);
                buf.push_str(" = ");
                buf.push_str(val);
                buf.push_str(comma);
            }
        }
        buf
    };

    if let Some(last) = kept_body.fields.last() {
        let formatted = format_added(last.has_comma);
        if last.has_comma {
            format!(
                "{}{formatted}{}",
                &kept_src[kept_span.start..tail_ws_start],
                &kept_src[tail_ws_start..kept_span.end]
            )
        } else {
            format!(
                "{},{}{formatted}{}",
                &kept_src[kept_span.start..last.val_end],
                &kept_src[last.val_end..tail_ws_start],
                &kept_src[tail_ws_start..kept_span.end]
            )
        }
    } else {
        let trailing_comma = multiline && kept_body.has_header_comma;
        let formatted = format_added(trailing_comma);
        if kept_body.has_header_comma {
            format!(
                "{}{formatted}{}",
                &kept_src[kept_span.start..tail_ws_start],
                &kept_src[tail_ws_start..kept_span.end]
            )
        } else {
            format!(
                "{},{}{formatted}{}",
                &kept_src[kept_span.start..kept_span.key_end],
                &kept_src[kept_span.key_end..tail_ws_start],
                &kept_src[tail_ws_start..kept_span.end]
            )
        }
    }
}

/// Copies any fields present in `discarded` entries whose ASCII-lowercased name is not already
/// present in the kept entry (`kept_key` at 1-based `kept_line` of `kept_src`), inserting them
/// cleanly before the kept entry's closing delimiter without altering existing fields or
/// formatting. Each element of `discarded` is `(src, key, line)`.
pub fn merge_entry_fields(
    kept_src: &str,
    kept_key: &str,
    kept_line: usize,
    discarded: &[(&str, &str, usize)],
) -> Result<String, Error> {
    merge_entry_fields_and_remove(kept_src, kept_key, kept_line, &[], discarded)
}

/// Merges missing fields from both `same_file_discarded` (entries in `kept_src`) and
/// `other_file_discarded` (entries in other `.bib` files) into the kept entry, and removes
/// `same_file_discarded` from `kept_src` in a single descending-offset pass so neither inserted
/// field lines nor removed entries can shift earlier offsets.
pub fn merge_entry_fields_and_remove(
    kept_src: &str,
    kept_key: &str,
    kept_line: usize,
    same_file_discarded: &[(&str, usize)],
    other_file_discarded: &[(&str, &str, usize)],
) -> Result<String, Error> {
    let kept_spans = scan(kept_src);
    let (kept_idx, kept_span) = kept_spans
        .iter()
        .enumerate()
        .find(|(_, s)| s.line == kept_line && s.key == kept_key)
        .ok_or_else(stale_entry_error)?;
    check_well_formed(kept_src, kept_span)?;

    let mut used = HashSet::with_capacity(same_file_discarded.len() + 1);
    used.insert(kept_idx);
    let mut same_spans: Vec<&Span> = Vec::with_capacity(same_file_discarded.len());
    for &(key, line) in same_file_discarded {
        let Some((idx, s)) = kept_spans
            .iter()
            .enumerate()
            .find(|(idx, s)| !used.contains(idx) && s.line == line && s.key == key)
        else {
            return Err(stale_entry_error());
        };
        check_well_formed(kept_src, s)?;
        used.insert(idx);
        same_spans.push(s);
    }

    let kept_body = scan_entry_fields(kept_src, kept_span);
    let mut seen_fields: HashSet<String> = kept_body
        .fields
        .iter()
        .map(|f| f.name.to_ascii_lowercase())
        .collect();
    let mut added: Vec<(String, String)> = Vec::new();

    for s in &same_spans {
        let body = scan_entry_fields(kept_src, s);
        for f in body.fields {
            if seen_fields.insert(f.name.to_ascii_lowercase()) {
                added.push((f.name.to_string(), f.value.to_string()));
            }
        }
    }
    for &(disc_src, disc_key, disc_line) in other_file_discarded {
        let disc_spans = scan(disc_src);
        let disc_span = find(&disc_spans, disc_key, disc_line)?;
        check_well_formed(disc_src, disc_span)?;
        let body = scan_entry_fields(disc_src, disc_span);
        for f in body.fields {
            if seen_fields.insert(f.name.to_ascii_lowercase()) {
                added.push((f.name.to_string(), f.value.to_string()));
            }
        }
    }

    let merged_entry = if added.is_empty() {
        None
    } else {
        let added_refs: Vec<(&str, &str)> = added
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        Some(build_merged_entry(
            kept_src,
            kept_span,
            &kept_body,
            &added_refs,
        ))
    };

    enum Edit<'a> {
        Merge(&'a Span, String),
        Remove(&'a Span),
    }

    let mut edits: Vec<Edit<'_>> = same_spans.into_iter().map(Edit::Remove).collect();
    if let Some(merged) = merged_entry {
        edits.push(Edit::Merge(kept_span, merged));
    }
    if edits.is_empty() {
        return Ok(kept_src.to_string());
    }
    edits.sort_by_key(|edit| {
        let start = match edit {
            Edit::Merge(s, _) | Edit::Remove(s) => s.start,
        };
        std::cmp::Reverse(start)
    });

    let mut out = kept_src.to_string();
    for edit in edits {
        match edit {
            Edit::Merge(s, replacement) => {
                out.replace_range(s.start..s.end, &replacement);
            }
            Edit::Remove(s) => {
                remove_span_from_buffer(&mut out, s);
            }
        }
    }
    Ok(out)
}

/// A key BibTeX accepts: no spaces or any of `, { } " # % ' ( ) =`.
pub fn valid_key(k: &str) -> bool {
    !k.is_empty()
        && !k
            .chars()
            .any(|c| c.is_whitespace() || ",{}\"#%'()=\\".contains(c))
}

/// `src` with the key of the entry `key` at `line` changed to `new_key`.
pub fn rename_entry(src: &str, key: &str, line: usize, new_key: &str) -> Result<String, Error> {
    if !valid_key(new_key) {
        return Err(Error(
            "A key can't be empty or contain spaces, commas, braces or quotes.".into(),
        ));
    }
    let spans = scan(src);
    let s = find(&spans, key, line)?;
    Ok(format!(
        "{}{new_key}{}",
        &src[..s.key_start],
        &src[s.key_end..]
    ))
}

/// A free key based on `base`: `base`, then `basea`, `baseb`, …, then `base26`, `base27`, …
pub fn free_key(base: &str, taken: &[String]) -> String {
    crate::unique_key(base.to_string(), taken)
}

/// A crash mid-write must not leave a half-written file, and a .bib that is a link (a library
/// shared between projects) stays one: see `lemmata_env::fs::write_atomic`.
pub fn write_atomic(path: &Path, text: impl AsRef<[u8]>) -> std::io::Result<()> {
    lemmata_env::fs::write_atomic(path, text.as_ref()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIB: &str = "% my refs\n@string{acm = \"ACM\"}\n\n@article{a,\n  title = {First {One}},\n  author = {Doe, Jane},\n  year = {2020},\n  doi = {10.1/abc},\n}\n\n@book{b, title={Second}, year=2001}\n\n@misc{c,\n  title={Third},\n}\n";

    #[test]
    fn scans_entries_with_lines() {
        let s = scan(BIB);
        let got: Vec<_> = s.iter().map(|s| (s.key.as_str(), s.line)).collect();
        assert_eq!(got, [("a", 4), ("b", 11), ("c", 13)]);
        assert_eq!(
            &BIB[s[1].start..s[1].end],
            "@book{b, title={Second}, year=2001}"
        );
        assert_eq!(&BIB[s[0].key_start..s[0].key_end], "a");
    }

    #[test]
    fn removes_one_entry_and_keeps_the_rest() {
        let out = remove_entry(BIB, "b", 11).unwrap();
        assert_eq!(
            out,
            BIB.replace("@book{b, title={Second}, year=2001}\n\n", "")
        );
        let last = remove_entry(BIB, "c", 13).unwrap();
        assert!(last.ends_with("year=2001}\n"), "{last:?}");
        let first = remove_entry(BIB, "a", 4).unwrap();
        assert!(
            first.starts_with("% my refs\n@string{acm = \"ACM\"}\n\n@book{b"),
            "{first:?}"
        );
        // A stale line number must not delete anything.
        assert!(remove_entry(BIB, "b", 12).is_err());
    }

    #[test]
    fn an_entry_without_its_closing_brace_is_not_removed() {
        let at_end = "@misc{a, title={A}}\n@misc{b, title={B}\n";
        assert!(remove_entry(at_end, "b", 2).is_err());
        let before_others = "@misc{a, title={A}\n\n@misc{b, title={B}}\n@misc{c, title={C}}\n";
        assert!(remove_entry(before_others, "a", 1).is_err());
        // An @ inside a value, as in an address, is not an entry.
        let email = "@misc{a, note={write to\n  me@home.org}}\n";
        assert!(remove_entry(email, "a", 1).is_ok());
    }

    #[test]
    fn removes_only_the_entry_when_text_shares_the_line() {
        let src = "@misc{x, title={X}} % note\n@misc{y, title={Y}}\n";
        assert_eq!(
            remove_entry(src, "x", 1).unwrap(),
            " % note\n@misc{y, title={Y}}\n"
        );
    }

    #[test]
    fn renames_the_second_of_two_equal_keys() {
        let src = "@misc{k, title={One}}\n@misc{ k , title={Two}}\n";
        let out = rename_entry(src, "k", 2, "k2").unwrap();
        assert_eq!(out, "@misc{k, title={One}}\n@misc{ k2 , title={Two}}\n");
        assert!(rename_entry(src, "k", 2, "bad key").is_err());
        assert_eq!(free_key("k", &["K".into(), "ka".into()]), "kb");
    }

    #[test]
    fn entries_using_string_macros_keep_their_fields() {
        let d = tempfile::tempdir().unwrap();
        let src = "@string{jfm={J. Fluid Mech.}}\n@article{ok, title={A Long Enough Title}, author={Doe, Jane}, doi={10.1/x}, journal=jfm}\n@article{bad, journal=undefined_name}\n";
        std::fs::write(d.path().join("r.bib"), src).unwrap();
        let lib = library(d.path(), false, &["r.bib".to_string()], &[]);
        let ok = &lib.entries[0];
        assert_eq!(ok.entry.title, "A Long Enough Title");
        assert_eq!(ok.fields["journal"], "J. Fluid Mech.");
        assert_eq!(ok.doi, "10.1/x");
        assert!(lib.entries[1].entry.title.is_empty());
    }

    #[test]
    fn finds_an_entry_by_any_spelling_of_its_doi() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("r.bib"),
            "@article{s17, doi={https://doi.org/10.48550/arXiv.1707.06347}}\n",
        )
        .unwrap();
        let lib = library(d.path(), false, &["r.bib".to_string()], &[]);
        let doi = crate::to_doi("arXiv:1707.06347").unwrap();
        assert_eq!(lib.with_doi(&doi).unwrap().entry.key, "s17");
        assert!(lib.with_doi("10.1/other").is_none());
    }

    #[test]
    fn an_entry_without_a_comma_has_its_key_and_renames_cleanly() {
        let src = "@misc{k}\n@misc{j, title={J}}\n";
        let s = scan(src);
        assert_eq!(s[0].key, "k");
        assert_eq!(
            rename_entry(src, "k", 1, "k2").unwrap(),
            "@misc{k2}\n@misc{j, title={J}}\n"
        );
    }

    #[test]
    fn finds_duplicates_and_missing_keys() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("one.bib"),
            "@article{a, title={A Very Long Title!}, doi={10.1/X}}\n@misc{dup, title={Other}}\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("two.bib"),
            "@article{a2, title={a very long title}, doi={https://doi.org/10.1/x}}\n@misc{DUP, title={Short}}\n@misc{lonely, title={Lonely entry here}}\n",
        )
        .unwrap();
        let files = vec!["one.bib".to_string(), "two.bib".to_string()];
        let cited = vec!["a".to_string(), "ghost".to_string()];
        let lib = library(d.path(), false, &files, &cited);
        assert_eq!(lib.entries.len(), 5);
        assert_eq!(lib.missing, ["ghost"]);
        let kinds: Vec<_> = lib
            .duplicates
            .iter()
            .map(|d| (d.kind, d.entries.clone()))
            .collect();
        // Same DOI also means same title; it is reported once, as the DOI.
        assert_eq!(kinds, [("key", vec![1, 3]), ("doi", vec![0, 2])]);
        assert!(lib.entries[0].cited && !lib.entries[1].cited);
        assert_eq!(lib.entries[3].line, 2);
    }

    #[test]
    fn nocite_star_cites_every_entry() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("r.bib"), BIB).unwrap();
        let cited = vec!["*".to_string()];
        let lib = library(d.path(), false, &["r.bib".to_string()], &cited);
        assert!(lib.entries.iter().all(|e| e.cited));
        assert!(lib.missing.is_empty(), "{:?}", lib.missing);
    }

    #[test]
    fn parse_spans_fast_path_handles_strings_and_large_files_and_falls_back_cleanly() {
        // Fast path: 1,000 entries + 100 @string definitions parse in one whole-file pass.
        let mut big = String::new();
        for i in 0..100 {
            big.push_str(&format!("@string{{s{i} = \"Venue {i}\"}}\n"));
        }
        for i in 0..1000 {
            big.push_str(&format!(
                "@article{{k{i},\n  title = {{Paper {i}}},\n  journal = s{},\n  year = {{2024}}\n}}\n",
                i % 100
            ));
        }
        let parsed = parse_spans(&big);
        assert_eq!(parsed.len(), 1000);
        assert_eq!(parsed[0].0.key, "k0");
        assert_eq!(
            parsed[0]
                .1
                .as_ref()
                .unwrap()
                .get("journal")
                .unwrap()
                .format_verbatim(),
            "Venue 0"
        );
        assert_eq!(parsed[999].0.key, "k999");
        assert_eq!(
            parsed[999]
                .1
                .as_ref()
                .unwrap()
                .get("journal")
                .unwrap()
                .format_verbatim(),
            "Venue 99"
        );

        // Fallback path: duplicate key or unknown @string still parses every valid entry.
        let dup_src = "@string{jfm = {J. Fluid Mech.}}\n@article{dup, title={First}, journal=jfm}\n@article{dup, title={Second}, year={2021}}\n@article{bad, journal=missing_macro}\n";
        let fallback = parse_spans(dup_src);
        assert_eq!(fallback.len(), 3);
        assert_eq!(
            fallback[0]
                .1
                .as_ref()
                .unwrap()
                .get("title")
                .unwrap()
                .format_verbatim(),
            "First"
        );
        assert_eq!(
            fallback[1]
                .1
                .as_ref()
                .unwrap()
                .get("title")
                .unwrap()
                .format_verbatim(),
            "Second"
        );
        assert!(fallback[2].1.is_none());
    }

    #[test]
    fn merge_entry_fields_unions_case_insensitively_without_clobbering() {
        let kept = "@article{k,\n  Author = {Doe, Jane},\n  title = {Original {Title}},\n  year = {2020}\n}\n";
        let disc1 = "@article{d1,\n  author = {J. Doe},\n  TITLE = {Other Title},\n  doi = {10.1000/abc},\n  journal = jfm,\n  pages = {10--20},\n}\n";
        let disc2 = "@article{d2,\n  DOI = {10.1000/ignored},\n  url = \"https://example.com/{a,b}\",\n  note = {See {A, B}},\n}\n";

        let merged =
            merge_entry_fields(kept, "k", 1, &[(disc1, "d1", 1), (disc2, "d2", 1)]).unwrap();
        assert_eq!(
            merged,
            "@article{k,\n  Author = {Doe, Jane},\n  title = {Original {Title}},\n  year = {2020},\n  doi = {10.1000/abc},\n  journal = jfm,\n  pages = {10--20},\n  url = \"https://example.com/{a,b}\",\n  note = {See {A, B}}\n}\n"
        );
        // Existing fields were not clobbered, and result parses cleanly (with @string for jfm).
        let check = format!("@string{{jfm={{J. Fluid Mech.}}}}\n{merged}");
        let bib = crate::parse_bib(&check).unwrap();
        let e = bib.get("k").unwrap();
        assert_eq!(e.get("author").unwrap().format_verbatim(), "Doe, Jane");
        assert_eq!(e.get("doi").unwrap().format_verbatim(), "10.1000/abc");
        assert_eq!(
            e.get("journal").unwrap().format_verbatim(),
            "J. Fluid Mech."
        );
        assert_eq!(e.get("pages").unwrap().format_verbatim(), "10–20");
        assert_eq!(
            e.get("url").unwrap().format_verbatim(),
            "https://example.com/a,b"
        );
    }

    #[test]
    fn merge_entry_fields_handles_trailing_comma_compact_empty_and_noop() {
        // Multiline with trailing comma keeps trailing comma style.
        let kept_comma = "@article{k,\n    title = {A},\n}\n";
        let disc = "@article{d,\n  doi = {10.1/x},\n}\n";
        assert_eq!(
            merge_entry_fields(kept_comma, "k", 1, &[(disc, "d", 1)]).unwrap(),
            "@article{k,\n    title = {A},\n    doi = {10.1/x},\n}\n"
        );

        // Single-line compact entry stays single-line.
        let compact = "@book{b, title={B}, year=2001}\n";
        assert_eq!(
            merge_entry_fields(compact, "b", 1, &[(disc, "d", 1)]).unwrap(),
            "@book{b, title={B}, year=2001, doi = {10.1/x}}\n"
        );

        // Empty entry without comma after key.
        let empty = "@misc{m}\n";
        assert_eq!(
            merge_entry_fields(empty, "m", 1, &[(disc, "d", 1)]).unwrap(),
            "@misc{m, doi = {10.1/x}}\n"
        );

        // No missing fields -> returns kept_src untouched.
        let same = "@article{d2, DOI = {10.1/other}}\n";
        let kept_with_doi = "@article{k,\n  doi = {10.1/keep},\n}\n";
        assert_eq!(
            merge_entry_fields(kept_with_doi, "k", 1, &[(same, "d2", 1)]).unwrap(),
            kept_with_doi
        );
    }

    #[test]
    fn merge_entry_fields_and_remove_handles_same_file_above_and_below_kept() {
        let src = "@article{above,\n  doi = {10.1/above},\n}\n\n@article{kept,\n  title = {Kept Paper},\n}\n\n@article{below,\n  pages = {1--9},\n  doi = {10.1/ignored},\n}\n";
        let out = merge_entry_fields_and_remove(src, "kept", 5, &[("above", 1), ("below", 9)], &[])
            .unwrap();
        assert_eq!(
            out,
            "@article{kept,\n  title = {Kept Paper},\n  doi = {10.1/above},\n  pages = {1--9},\n}\n"
        );
    }

    #[test]
    fn remove_entries_handles_multiple_and_same_line_entries() {
        // Multiple entries across the file (passed in ascending order — must still sort descending).
        let out = remove_entries(BIB, &[("a", 4), ("c", 13)]).unwrap();
        assert_eq!(
            out,
            "% my refs\n@string{acm = \"ACM\"}\n\n@book{b, title={Second}, year=2001}\n"
        );

        // Multiple compact entries sharing the EXACT same line!
        let same_line =
            "@misc{a, title={A}} @misc{b, title={B}} @misc{c, title={C}}\n@misc{d, title={D}}\n";
        assert_eq!(
            remove_entries(same_line, &[("a", 1), ("b", 1), ("c", 1)]).unwrap(),
            "@misc{d, title={D}}\n"
        );
        assert_eq!(
            remove_entries(same_line, &[("a", 1), ("c", 1)]).unwrap(),
            " @misc{b, title={B}} \n@misc{d, title={D}}\n"
        );

        // Empty targets -> untouched.
        assert_eq!(remove_entries(BIB, &[]).unwrap(), BIB);

        // Any stale target or unclosed entry aborts without partial removal.
        assert!(remove_entries(BIB, &[("a", 4), ("missing", 99)]).is_err());
        let unclosed = "@misc{a, title={A}}\n@misc{b, title={B}\n";
        assert!(remove_entries(unclosed, &[("a", 1), ("b", 2)]).is_err());
    }

    #[test]
    fn remove_entry_and_remove_entries_preserve_clean_crlf_separators() {
        let crlf = concat!(
            "% my refs\r\n",
            "\r\n",
            "@article{a,\r\n",
            "  title = {First}\r\n",
            "}\r\n",
            "\r\n",
            "@book{b, title={Second}}\r\n",
            "\r\n",
            "@misc{c,\r\n",
            "  title = {Third}\r\n",
            "}\r\n",
        );

        // Removing the last entry strips the trailing blank CRLF line (no leftover `\r\n\r\n`).
        let no_last = remove_entry(crlf, "c", 9).unwrap();
        assert_eq!(
            no_last,
            "% my refs\r\n\r\n@article{a,\r\n  title = {First}\r\n}\r\n\r\n@book{b, title={Second}}\r\n"
        );
        assert!(!no_last.ends_with("\r\n\r\n"));

        // Removing the middle entry collapses the duplicate blank line cleanly.
        let no_mid = remove_entry(crlf, "b", 7).unwrap();
        assert_eq!(
            no_mid,
            "% my refs\r\n\r\n@article{a,\r\n  title = {First}\r\n}\r\n\r\n@misc{c,\r\n  title = {Third}\r\n}\r\n"
        );
        assert!(!no_mid.contains("\r\n\r\n\r\n"));

        // Removing first and last via `remove_entries` keeps a single CRLF blank line after the header.
        let only_mid = remove_entries(crlf, &[("a", 3), ("c", 9)]).unwrap();
        assert_eq!(only_mid, "% my refs\r\n\r\n@book{b, title={Second}}\r\n");

        // Removing the first entry with no header strips the leading blank CRLF line.
        let no_header = "@misc{a, title={A}}\r\n\r\n@misc{b, title={B}}\r\n";
        assert_eq!(
            remove_entry(no_header, "a", 1).unwrap(),
            "@misc{b, title={B}}\r\n"
        );

        // Removing the last entry when the file itself had a trailing blank CRLF line.
        let trailing_blank = "@misc{a, title={A}}\r\n\r\n@misc{b, title={B}}\r\n\r\n";
        assert_eq!(
            remove_entry(trailing_blank, "b", 3).unwrap(),
            "@misc{a, title={A}}\r\n"
        );
    }
}
