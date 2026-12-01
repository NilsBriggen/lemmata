//! A reference typed in by hand (a website, a repository, a report…): the BibTeX entry for it,
//! what a link says about it, and the edit that gives a document its first bibliography.

/// What is being cited. Each kind shows only its own fields and becomes its own entry type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    Website,
    #[default]
    Software,
    Report,
    Book,
    Article,
    Thesis,
    Dataset,
}

impl Source {
    pub const ALL: [Source; 7] = [
        Source::Website,
        Source::Software,
        Source::Report,
        Source::Book,
        Source::Article,
        Source::Thesis,
        Source::Dataset,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Source::Website => "Website",
            Source::Software => "Software or repository",
            Source::Report => "Report",
            Source::Book => "Book",
            Source::Article => "Article",
            Source::Thesis => "Thesis",
            Source::Dataset => "Dataset",
        }
    }

    /// Which optional fields this kind asks for.
    pub fn has(self, f: Field) -> bool {
        use Field::*;
        use Source::*;
        match f {
            Version => matches!(self, Software | Dataset),
            Accessed => matches!(self, Website | Software | Dataset),
            Publisher => matches!(self, Website | Software | Book | Dataset),
            Institution => matches!(self, Report | Thesis),
            Journal => self == Article,
            PhdThesis => self == Thesis,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Version,
    Accessed,
    Publisher,
    Institution,
    Journal,
    PhdThesis,
}

/// The form's values, as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manual {
    pub source: Source,
    /// Separated by `;`. "Last, First" or "First Last" is a person; one word or `{Name}` is an
    /// organisation, kept whole.
    pub authors: String,
    pub title: String,
    pub year: String,
    pub url: String,
    /// `YYYY-MM-DD`.
    pub accessed: String,
    pub version: String,
    pub publisher: String,
    pub institution: String,
    pub journal: String,
    pub phd: bool,
    pub note: String,
}

/// `value` safe inside a BibTeX field: `& % # _` are escaped unless they already are, and
/// unbalanced braces are escaped too, so a stray `}` can't end the field. Other TeX (`$x$`,
/// `\"o`) is kept, so a title may still hold maths.
pub fn escape(value: &str) -> String {
    let balanced = {
        let mut depth = 0i32;
        let mut ok = true;
        let mut prev = '\0';
        for c in value.chars() {
            if prev != '\\' {
                if c == '{' {
                    depth += 1;
                } else if c == '}' {
                    depth -= 1;
                    ok &= depth >= 0;
                }
            }
            prev = c;
        }
        ok && depth == 0
    };
    let mut out = String::with_capacity(value.len() + 8);
    let mut prev = '\0';
    for c in value.chars() {
        let special = matches!(c, '&' | '%' | '#' | '_') || (!balanced && matches!(c, '{' | '}'));
        if special && prev != '\\' {
            out.push('\\');
        }
        out.push(c);
        prev = c;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A URL inside `\url{…}` or a verbatim `url` field: only `%` (a comment otherwise) and braces
/// need care.
fn url_value(url: &str) -> String {
    url.trim()
        .chars()
        .filter(|c| !matches!(c, '{' | '}') && !c.is_whitespace())
        .map(|c| {
            if c == '%' {
                "\\%".to_owned()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// The `author` field: people joined by `and`, organisations in an extra pair of braces.
pub fn authors_field(authors: &str) -> String {
    authors
        .split(';')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| {
            let braced = a.starts_with('{') && a.ends_with('}');
            if braced || a.contains(',') || a.split_whitespace().count() > 1 {
                escape(a)
            } else {
                format!("{{{}}}", escape(a))
            }
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

/// A readable key: the first author's (last) name, the year and the first real title word, all
/// lower-case ASCII: `anthropics2026formal`. Uniqueness is the caller's job (`free_key`).
pub fn suggest_key(m: &Manual) -> String {
    let first = m.authors.split(';').next().unwrap_or("").trim();
    let name = if let Some((last, _)) = first.split_once(',') {
        last
    } else {
        first.rsplit(char::is_whitespace).next().unwrap_or(first)
    };
    const SKIP: [&str; 6] = ["a", "an", "the", "on", "of", "and"];
    let word = m
        .title
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| !w.is_empty() && !SKIP.contains(&w.to_lowercase().as_str()))
        .unwrap_or("");
    let ascii = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let year: String = m
        .year
        .chars()
        .filter(char::is_ascii_digit)
        .take(4)
        .collect();
    let key = format!("{}{}{}", ascii(name), year, ascii(word));
    if key.is_empty() {
        "ref".to_owned()
    } else {
        key
    }
}

/// The entry for `m`, in the dialect the project's bibliography tool reads.
pub fn entry(m: &Manual, key: &str, biblatex: bool) -> String {
    let s = m.source;
    let url = url_value(&m.url);
    let mut f: Vec<(&str, String)> = Vec::new();
    let mut put = |name: &'static str, value: String| {
        if !value.trim().is_empty() {
            f.push((name, value));
        }
    };
    put("author", authors_field(&m.authors));
    put("title", escape(&m.title));
    let ty;
    if biblatex {
        ty = match s {
            Source::Website => "online",
            Source::Software => "software",
            Source::Report => "report",
            Source::Book => "book",
            Source::Article => "article",
            Source::Thesis => "thesis",
            Source::Dataset => "dataset",
        };
        if s.has(Field::Journal) {
            put("journaltitle", escape(&m.journal));
        }
        if s.has(Field::Institution) {
            put("institution", escape(&m.institution));
        }
        if s.has(Field::PhdThesis) {
            put(
                "type",
                if m.phd { "phdthesis" } else { "mathesis" }.to_owned(),
            );
        }
        if s.has(Field::Publisher) {
            put(
                if s == Source::Website {
                    "organization"
                } else {
                    "publisher"
                },
                escape(&m.publisher),
            );
        }
        if s.has(Field::Version) {
            put("version", escape(&m.version));
        }
        put("year", escape(&m.year));
        put("url", url);
        if s.has(Field::Accessed) && !m.url.trim().is_empty() {
            put("urldate", escape(&m.accessed));
        }
        put("note", escape(&m.note));
    } else {
        ty = match s {
            Source::Website | Source::Software | Source::Dataset => "misc",
            Source::Report => "techreport",
            Source::Book => "book",
            Source::Article => "article",
            Source::Thesis if m.phd => "phdthesis",
            Source::Thesis => "mastersthesis",
        };
        if s.has(Field::Journal) {
            put("journal", escape(&m.journal));
        }
        if s.has(Field::Institution) {
            put(
                if s == Source::Thesis {
                    "school"
                } else {
                    "institution"
                },
                escape(&m.institution),
            );
        }
        if s == Source::Book {
            put("publisher", escape(&m.publisher));
        }
        put("year", escape(&m.year));
        let misc = ty == "misc";
        if misc && !url.is_empty() {
            put("howpublished", format!("\\url{{{url}}}"));
        }
        // Classic styles have no version, url or access date fields: they go in the note.
        let mut note: Vec<String> = Vec::new();
        if s.has(Field::Version) && !m.version.trim().is_empty() {
            note.push(format!("Version {}", escape(&m.version)));
        }
        if misc && s.has(Field::Publisher) && !m.publisher.trim().is_empty() {
            note.push(escape(&m.publisher));
        }
        if !misc && !url.is_empty() {
            note.push(format!("\\url{{{url}}}"));
        }
        if !m.note.trim().is_empty() {
            note.push(escape(&m.note));
        }
        if s.has(Field::Accessed) && !url.is_empty() && !m.accessed.trim().is_empty() {
            note.push(format!("Accessed {}", escape(&m.accessed)));
        }
        put("note", note.join(". "));
    }
    let width = f.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    let mut out = format!("@{ty}{{{key},\n");
    for (k, v) in &f {
        out.push_str(&format!("  {k:<width$} = {{{v}}},\n"));
    }
    out.push('}');
    out
}

/// What a link says by itself, with nothing fetched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prefill {
    pub authors: String,
    pub title: String,
    pub version: String,
    pub note: String,
    /// For fetching CITATION.cff: `owner/repo` and the ref (`HEAD` when none).
    pub github: Option<(String, String)>,
}

/// `github.com/<owner>/<repo>[/tree|blob/<ref>[/<path>]]`: the owner as an organisation author,
/// `<repo>: <last path part>` as the title, a commit hash as the version and a branch as a note.
/// `None` for any other link.
pub fn prefill_from_url(url: &str) -> Option<Prefill> {
    let rest = url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.");
    let rest = rest.strip_prefix("github.com/")?;
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let (owner, repo) = (*parts.first()?, parts.get(1)?.trim_end_matches(".git"));
    let mut p = Prefill {
        authors: owner.to_owned(),
        title: repo.to_owned(),
        github: Some((format!("{owner}/{repo}"), "HEAD".to_owned())),
        ..Default::default()
    };
    if matches!(parts.get(2), Some(&"tree" | &"blob" | &"commit"))
        && let Some(r) = parts.get(3)
    {
        let hash = r.len() >= 7 && r.len() <= 40 && r.chars().all(|c| c.is_ascii_hexdigit());
        if hash {
            p.version = r.chars().take(7).collect();
        } else {
            p.note = format!("Branch {r}");
        }
        p.github = Some((format!("{owner}/{repo}"), (*r).to_owned()));
        if let Some(last) = parts.get(4..).and_then(|rest| rest.last()) {
            p.title = format!("{repo}: {last}");
        }
    }
    Some(p)
}

/// The parts of a `CITATION.cff` a citation needs. Only the plain YAML that file uses is read
/// (top-level `key: value` lines and the `authors:` list); anything else is ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cff {
    pub title: String,
    pub version: String,
    pub year: String,
    pub authors: String,
}

pub fn parse_cff(text: &str) -> Cff {
    let unquote = |v: &str| v.trim().trim_matches(['"', '\'']).trim().to_owned();
    let mut c = Cff::default();
    let mut in_authors = false;
    let mut people: Vec<(String, String, String)> = Vec::new(); // (family, given, name)
    for line in text.lines().take(2000) {
        if line.trim_start().starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let top = !line.starts_with([' ', '-', '\t']);
        if top {
            in_authors = false;
            if let Some((k, v)) = line.split_once(':') {
                let v = unquote(v);
                match k.trim() {
                    "title" => c.title = v,
                    "version" => c.version = v,
                    "date-released" => c.year = v.chars().take(4).collect(),
                    "authors" => in_authors = true,
                    _ => {}
                }
            }
            continue;
        }
        if !in_authors {
            continue;
        }
        let item = line.trim_start();
        let item = if let Some(rest) = item.strip_prefix("- ") {
            people.push(Default::default());
            rest
        } else {
            item
        };
        if let (Some(person), Some((k, v))) = (people.last_mut(), item.split_once(':')) {
            match k.trim() {
                "family-names" => person.0 = unquote(v),
                "given-names" => person.1 = unquote(v),
                "name" => person.2 = unquote(v),
                _ => {}
            }
        }
    }
    c.authors = people
        .into_iter()
        .filter_map(
            |(family, given, name)| match (family.is_empty(), name.is_empty()) {
                (false, _) if given.is_empty() => Some(family),
                (false, _) => Some(format!("{family}, {given}")),
                (true, false) => Some(format!("{{{name}}}")),
                _ => None,
            },
        )
        .collect::<Vec<_>>()
        .join("; ");
    c
}

/// A page's title and author from its `<head>`: `citation_title`/`citation_author` (the tags
/// Google Scholar reads), then Open Graph, then `<title>`.
pub fn parse_page(html: &str) -> (String, String) {
    let head = &html[..html.len().min(256 * 1024)];
    let head = head
        .get(..head.find("</head>").unwrap_or(head.len()))
        .unwrap_or(head);
    let meta = |name: &str| -> Option<String> {
        let lower = head.to_ascii_lowercase();
        let mut from = 0;
        while let Some(i) = lower[from..].find("<meta") {
            let start = from + i;
            let end = lower[start..].find('>').map_or(lower.len(), |e| start + e);
            let tag = &head[start..end];
            let tag_l = &lower[start..end];
            let named = [format!("name=\"{name}\""), format!("property=\"{name}\"")]
                .iter()
                .any(|n| tag_l.contains(n.as_str()));
            if named && let Some(c) = tag_l.find("content=\"") {
                let v = &tag[c + 9..];
                return Some(decode(&v[..v.find('"').unwrap_or(v.len())]));
            }
            from = end;
        }
        None
    };
    let title = meta("citation_title")
        .or_else(|| meta("og:title"))
        .or_else(|| {
            let lower = head.to_ascii_lowercase();
            let s = lower.find("<title")?;
            let open = s + lower[s..].find('>')? + 1;
            let close = open + lower[open..].find("</title>")?;
            Some(decode(head[open..close].trim()))
        })
        .unwrap_or_default();
    let author = meta("citation_author")
        .or_else(|| meta("author"))
        .unwrap_or_default();
    (title, author)
}

/// The few HTML entities titles use.
fn decode(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

const CFF_LIMIT: usize = 256 * 1024;
const PAGE_LIMIT: usize = 1024 * 1024;

/// The repository's `CITATION.cff` at `git_ref`, from GitHub. Only on the user's click.
pub async fn fetch_cff(repo: &str, git_ref: &str) -> Result<Option<Cff>, crate::Error> {
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
            && !s.contains("..")
    };
    if !ok(repo) || !ok(git_ref) {
        return Err(crate::Error("That isn't a GitHub repository link.".into()));
    }
    let url = format!("https://raw.githubusercontent.com/{repo}/{git_ref}/CITATION.cff");
    match get_text(&url, CFF_LIMIT, "GitHub").await? {
        Some(t) => Ok(Some(parse_cff(&t))),
        None => Ok(None),
    }
}

/// A web page's title and author. Only on the user's click; only http(s).
pub async fn fetch_page(url: &str) -> Result<(String, String), crate::Error> {
    let u = reqwest::Url::parse(url.trim())
        .map_err(|_| crate::Error("That isn't a web address.".into()))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(crate::Error(
            "Only http and https links can be read.".into(),
        ));
    }
    let host = u.host_str().unwrap_or("the website").to_owned();
    match get_text(u.as_str(), PAGE_LIMIT, &host).await? {
        Some(t) => Ok(parse_page(&t)),
        None => Err(crate::Error(format!("{host} has no page at that address."))),
    }
}

/// The body as text, `None` on a 404, an error for anything else.
async fn get_text(url: &str, limit: usize, who: &str) -> Result<Option<String>, crate::Error> {
    let res = crate::http_client()?
        .get(url)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| crate::Error(format!("Couldn't reach {who}: {e}")))?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !res.status().is_success() {
        return Err(crate::Error(format!("{who} answered {}.", res.status())));
    }
    let bytes = crate::read_body_limited(res, limit)
        .await
        .map_err(|e| match e {
            crate::BodyError::TooLarge(_) => crate::Error(format!("{who}'s answer was too large.")),
            crate::BodyError::Transport(err) => crate::Error(err.to_string()),
        })?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

// ── A document's first bibliography ─────────────────────────────────────────────

/// What [`setup`] added, for the notice, and the new text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub text: String,
    /// One line per addition, as LaTeX ("\\addbibresource{refs.bib}").
    pub added: Vec<String>,
    pub biblatex: bool,
}

/// The first offset of `needle` that isn't inside a `%` comment.
fn find_live(text: &str, needle: &str) -> Option<usize> {
    text.match_indices(needle).map(|(i, _)| i).find(|&i| {
        let line = &text[text[..i].rfind('\n').map_or(0, |n| n + 1)..i];
        !line
            .char_indices()
            .any(|(k, c)| c == '%' && !line[..k].ends_with('\\'))
    })
}

/// Whether a live `\usepackage[…]{…}` loads `pkg` (also in a list: `{url,hyperref}`).
fn loads(text: &str, pkg: &str) -> bool {
    let mut from = 0;
    while let Some(i) = find_live(&text[from..], "\\usepackage").map(|i| i + from) {
        let rest = &text[i..];
        let open = rest.find('{').unwrap_or(rest.len());
        let close = rest[open..].find('}').map_or(rest.len(), |c| open + c);
        if rest
            .get(open + 1..close)
            .is_some_and(|names| names.split(',').any(|n| n.trim() == pkg))
        {
            return true;
        }
        from = i + 1;
    }
    false
}

/// Gives `tex` (a main file) what it needs to print a bibliography from `bib` (`refs.bib`), and
/// `\usepackage{url}` when `needs_url` (an entry uses `\url`) under BibTeX. `prefer_biblatex` is
/// the project's choice; a choice the document already shows wins. Only what's missing is added.
/// `None` when nothing is missing, or the file has no `\begin{document}`…`\end{document}`.
pub fn setup(tex: &str, bib: &str, prefer_biblatex: bool, needs_url: bool) -> Option<Setup> {
    let begin = find_live(tex, "\\begin{document}")?;
    let end = find_live(tex, "\\end{document}")?;
    let preamble = &tex[..begin];
    let biblatex =
        if loads(preamble, "biblatex") || find_live(preamble, "\\addbibresource").is_some() {
            true
        } else if loads(preamble, "natbib")
            || loads(preamble, "cite")
            || find_live(tex, "\\bibliographystyle").is_some()
            || find_live(tex, "\\bibliography{").is_some()
        {
            false
        } else {
            prefer_biblatex
        };
    let beamer = find_live(preamble, "\\documentclass").is_some_and(|i| {
        preamble[i..]
            .lines()
            .next()
            .is_some_and(|l| l.contains("{beamer}"))
    });
    let stem = bib.trim_end_matches(".bib");

    let mut pre: Vec<String> = Vec::new();
    let mut post: Vec<String> = Vec::new();
    if biblatex {
        if !loads(preamble, "biblatex") {
            if (loads(preamble, "babel") || loads(preamble, "polyglossia"))
                && !loads(preamble, "csquotes")
            {
                pre.push("\\usepackage{csquotes}".into());
            }
            pre.push("\\usepackage[backend=biber]{biblatex}".into());
        }
        if find_live(preamble, "\\addbibresource").is_none() {
            pre.push(format!("\\addbibresource{{{bib}}}"));
        }
        if find_live(tex, "\\printbibliography").is_none() {
            post.push(if beamer {
                "\\begin{frame}[allowframebreaks]{References}\n  \\printbibliography\n\\end{frame}"
                    .into()
            } else {
                "\\printbibliography".into()
            });
        }
    } else {
        if needs_url && !loads(preamble, "url") && !loads(preamble, "hyperref") {
            pre.push("\\usepackage{url}".into());
        }
        if find_live(tex, "\\bibliography{").is_none() {
            if find_live(tex, "\\bibliographystyle").is_none() {
                let style = if loads(preamble, "natbib") {
                    "plainnat"
                } else {
                    "plain"
                };
                post.push(format!("\\bibliographystyle{{{style}}}"));
            }
            post.push(format!("\\bibliography{{{stem}}}"));
        }
    }
    if pre.is_empty() && post.is_empty() {
        return None;
    }
    // After the last live \usepackage, else after the \documentclass line, else at the top.
    let mut at = 0;
    let mut from = 0;
    while let Some(i) = find_live(&preamble[from..], "\\usepackage").map(|i| i + from) {
        at = preamble[i..].find('\n').map_or(begin, |n| i + n + 1);
        from = i + 1;
    }
    if at == 0
        && let Some(i) = find_live(preamble, "\\documentclass")
    {
        at = preamble[i..].find('\n').map_or(begin, |n| i + n + 1);
    }
    let block = |lines: &[String]| lines.iter().map(|l| format!("{l}\n")).collect::<String>();
    let end_line = tex[..end].rfind('\n').map_or(0, |n| n + 1);
    let mut text = String::with_capacity(tex.len() + 200);
    text.push_str(&tex[..at]);
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&block(&pre));
    text.push_str(&tex[at..end_line]);
    if !post.is_empty() {
        if !text.ends_with("\n\n") && !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&block(&post));
    }
    text.push_str(&tex[end_line..]);
    Some(Setup {
        text,
        added: pre.into_iter().chain(post).collect(),
        biblatex,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> Manual {
        Manual {
            source: Source::Software,
            authors: "anthropics".into(),
            title: "formal-math: lattices".into(),
            year: "2026".into(),
            url: "https://github.com/anthropics/formal-math/tree/main/lattices".into(),
            accessed: "2026-12-01".into(),
            note: "Branch main".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_repository_becomes_software_for_biblatex_and_misc_for_bibtex() {
        let m = repo();
        let bl = entry(&m, "k", true);
        assert!(bl.starts_with("@software{k,"), "{bl}");
        assert!(bl.contains("author  = {{anthropics}}"), "{bl}");
        assert!(
            bl.contains("url     = {https://github.com/anthropics/formal-math/tree/main/lattices}")
        );
        assert!(bl.contains("urldate = {2026-12-01}"));
        let bt = entry(&m, "k", false);
        assert!(bt.starts_with("@misc{k,"), "{bt}");
        assert!(bt.contains("howpublished = {\\url{https://github.com/anthropics/formal-math/tree/main/lattices}}"), "{bt}");
        assert!(
            bt.contains("note         = {Branch main. Accessed 2026-12-01}"),
            "{bt}"
        );
        // Both parse as BibTeX.
        assert!(crate::parse_bib(&bl).is_ok() && crate::parse_bib(&bt).is_ok());
    }

    #[test]
    fn every_source_and_dialect_gives_an_entry_that_parses() {
        for s in Source::ALL {
            for biblatex in [true, false] {
                let m = Manual {
                    source: s,
                    authors: "Doe, Jane; {ACME Lab}".into(),
                    title: "On 50% & more_things #1".into(),
                    year: "2024".into(),
                    url: "https://example.org/a_b%20c".into(),
                    accessed: "2024-05-01".into(),
                    version: "1.2".into(),
                    publisher: "Pub".into(),
                    institution: "ETH Zurich".into(),
                    journal: "J. Things".into(),
                    note: String::new(),
                    phd: true,
                };
                let e = entry(&m, "doe2024", biblatex);
                crate::parse_bib(&e).unwrap_or_else(|err| panic!("{s:?} {biblatex}: {err}\n{e}"));
                assert!(
                    e.contains("author") && e.contains("Doe, Jane and {ACME Lab}"),
                    "{e}"
                );
                assert!(e.contains(r"On 50\% \& more\_things \#1"), "{e}");
            }
        }
        let thesis = |phd| Manual {
            source: Source::Thesis,
            phd,
            ..repo()
        };
        assert!(entry(&thesis(true), "k", false).starts_with("@phdthesis"));
        assert!(entry(&thesis(false), "k", false).starts_with("@mastersthesis"));
        assert!(entry(&thesis(false), "k", true).contains("{mathesis}"));
    }

    #[test]
    fn escaping_keeps_maths_and_closes_no_field_early() {
        assert_eq!(escape("A $\\alpha$ test"), "A $\\alpha$ test");
        assert_eq!(escape("already \\& done"), "already \\& done");
        assert_eq!(escape("bad } brace"), "bad \\} brace");
        assert_eq!(escape("ok {braces}"), "ok {braces}");
    }

    #[test]
    fn keys_are_readable_ascii() {
        assert_eq!(suggest_key(&repo()), "anthropics2026formal");
        let m = Manual {
            authors: "Müller, Jörg; Doe, J.".into(),
            title: "The Art of Things".into(),
            year: "c. 1999".into(),
            ..Default::default()
        };
        assert_eq!(suggest_key(&m), "mller1999art");
        assert_eq!(suggest_key(&Manual::default()), "ref");
    }

    #[test]
    fn github_links_fill_in_what_they_say() {
        let p = prefill_from_url("https://github.com/anthropics/formal-math/tree/main/lattices")
            .unwrap();
        assert_eq!(p.authors, "anthropics");
        assert_eq!(p.title, "formal-math: lattices");
        assert_eq!(p.note, "Branch main");
        assert_eq!(p.version, "");
        assert_eq!(
            p.github,
            Some(("anthropics/formal-math".into(), "main".into()))
        );
        let p = prefill_from_url("github.com/o/r/blob/3f2a1c9d8e7f/src/x.rs").unwrap();
        assert_eq!(
            (p.version.as_str(), p.title.as_str()),
            ("3f2a1c9", "r: x.rs")
        );
        let p = prefill_from_url("https://github.com/o/r.git").unwrap();
        assert_eq!((p.title.as_str(), p.note.as_str()), ("r", ""));
        assert_eq!(p.github, Some(("o/r".into(), "HEAD".into())));
        assert_eq!(prefill_from_url("https://github.com/o"), None);
        assert_eq!(prefill_from_url("https://example.org/o/r"), None);
    }

    #[test]
    fn citation_cff_gives_authors_title_version_and_year() {
        let cff = "cff-version: 1.2.0\nmessage: If you use this, cite it\ntitle: \"Formal Math\"\nversion: 0.3.1\ndate-released: 2025-02-03\nauthors:\n  - family-names: Doe\n    given-names: Jane\n  - name: \"ACME Lab\"\n  - family-names: Solo\nkeywords:\n  - maths\n";
        let c = parse_cff(cff);
        assert_eq!(c.title, "Formal Math");
        assert_eq!(c.version, "0.3.1");
        assert_eq!(c.year, "2025");
        assert_eq!(c.authors, "Doe, Jane; {ACME Lab}; Solo");
    }

    #[test]
    fn pages_give_scholar_tags_then_og_then_title() {
        let html = r#"<html><head><title>Fallback &amp; Co</title><meta property="og:title" content="OG"><meta name="citation_title" content="Real Title"><meta name="citation_author" content="Doe, Jane"></head><body>x</body></html>"#;
        assert_eq!(parse_page(html), ("Real Title".into(), "Doe, Jane".into()));
        assert_eq!(
            parse_page("<head><title>\n  Just &amp; this\n</title></head>").0,
            "Just & this"
        );
        assert_eq!(parse_page("<p>no head</p>").0, "");
    }

    const DOC: &str = "\\documentclass{article}\n\\usepackage{amsmath}\n\\begin{document}\nHello \\cite{x}.\n\\end{document}\n";

    #[test]
    fn a_first_citation_sets_up_biblatex_or_bibtex() {
        let s = setup(DOC, "refs.bib", true, false).unwrap();
        assert_eq!(
            s.text,
            "\\documentclass{article}\n\\usepackage{amsmath}\n\\usepackage[backend=biber]{biblatex}\n\\addbibresource{refs.bib}\n\\begin{document}\nHello \\cite{x}.\n\n\\printbibliography\n\\end{document}\n"
        );
        assert!(s.biblatex);
        assert_eq!(s.added.len(), 3);
        // Run again: nothing is missing any more.
        assert_eq!(setup(&s.text, "refs.bib", true, false), None);

        let s = setup(DOC, "refs.bib", false, true).unwrap();
        assert!(!s.biblatex);
        assert!(
            s.text
                .contains("\\usepackage{amsmath}\n\\usepackage{url}\n\\begin{document}"),
            "{}",
            s.text
        );
        assert!(
            s.text
                .contains("\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}"),
            "{}",
            s.text
        );
        assert_eq!(setup(&s.text, "refs.bib", false, true), None);
    }

    #[test]
    fn the_document_choice_wins_and_only_missing_pieces_are_added() {
        // natbib means BibTeX even when the project prefers biblatex.
        let natbib = DOC.replace("{amsmath}", "{natbib}");
        let s = setup(&natbib, "refs.bib", true, false).unwrap();
        assert!(
            !s.biblatex && s.text.contains("\\bibliographystyle{plainnat}"),
            "{}",
            s.text
        );
        // biblatex loaded without a resource: only \addbibresource and \printbibliography.
        let half = DOC.replace("\\usepackage{amsmath}", "\\usepackage[style=apa]{biblatex}");
        let s = setup(&half, "refs.bib", false, false).unwrap();
        assert!(s.biblatex);
        assert_eq!(
            s.added,
            ["\\addbibresource{refs.bib}", "\\printbibliography"]
        );
        assert_eq!(s.text.matches("{biblatex}").count(), 1);
        // A commented-out declaration doesn't count.
        let commented = DOC.replace(
            "\\usepackage{amsmath}",
            "% \\usepackage{biblatex}\n\\usepackage{babel}",
        );
        let s = setup(&commented, "refs.bib", true, false).unwrap();
        assert_eq!(s.added[0], "\\usepackage{csquotes}", "babel wants csquotes");
        // hyperref already provides \url.
        let hyper = DOC.replace("{amsmath}", "{amsmath,hyperref}");
        assert!(
            !setup(&hyper, "refs.bib", false, true)
                .unwrap()
                .text
                .contains("{url}")
        );
    }

    #[test]
    fn beamer_gets_a_references_frame_and_odd_files_are_left_alone() {
        let beamer = DOC.replace("{article}", "{beamer}");
        let s = setup(&beamer, "refs.bib", true, false).unwrap();
        assert!(
            s.text
                .contains("\\begin{frame}[allowframebreaks]{References}"),
            "{}",
            s.text
        );
        assert_eq!(
            setup("no document environment", "refs.bib", true, false),
            None
        );
        // No \usepackage at all: right after \documentclass.
        let bare = "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}";
        let s = setup(bare, "refs.bib", true, false).unwrap();
        assert!(
            s.text
                .starts_with("\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n"),
            "{}",
            s.text
        );
        assert!(
            s.text.ends_with("\\printbibliography\n\\end{document}"),
            "{}",
            s.text
        );
    }
}
