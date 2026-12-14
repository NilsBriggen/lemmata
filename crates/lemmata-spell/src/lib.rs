//! Spell checking with Hunspell dictionaries via spellbook.
//!
//! Dictionaries live in `<dir>/<lang>/index.{aff,dic}`: the bundled ones in
//! `data/dictionaries`, the others downloaded on demand (see `remote`).
//! `Speller::load` searches its directories in order. Swiss German uses the German dictionary and
//! accepts "ss" wherever standard German writes "ß".

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

mod remote;
pub use remote::{COMMIT, REMOTE, Remote, download, download_with_progress, remote};

/// Dictionaries that ship with the app.
pub const LANGUAGES: &[&str] = &["en", "en-GB", "de", "de-CH", "fr"];

/// Single source of truth for every supported spell-check language `(code, label)`:
/// bundled languages first, followed by downloadable languages (`WR-8`).
pub const ALL_LANGUAGES: &[(&str, &str)] = &[
    ("en", "English (US)"),
    ("en-GB", "English (UK)"),
    ("de", "Deutsch"),
    ("de-CH", "Deutsch (Schweiz)"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("pt-PT", "Português (Portugal)"),
    ("pt-BR", "Português (Brasil)"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("sv", "Svenska"),
    ("da", "Dansk"),
    ("nb", "Norsk bokmål"),
    ("cs", "Čeština"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("tr", "Türkçe"),
    ("el", "Ελληνικά"),
];

/// Display label for a supported language code, or `code` itself if unknown.
pub fn label(code: &str) -> &str {
    ALL_LANGUAGES
        .iter()
        .find(|(c, _)| *c == code)
        .map_or(code, |(_, l)| l)
}

/// Maps a babel / polyglossia language name (`ngerman`, `swissgerman`, `austrian`, `australian`,
/// `canadian`, `newzealand`, `brazilian`, ...) to a supported dictionary code.
fn lang_of(name: &str) -> Option<&'static str> {
    let main = name.trim().to_lowercase();
    if main.is_empty() {
        return None;
    }
    let has = |words: &[&str]| words.iter().any(|w| main.contains(w));
    if has(&["swiss"]) {
        return Some("de-CH");
    }
    if has(&["german", "deutsch", "austrian", "naustrian"]) {
        return Some("de");
    }
    if has(&["french", "francais", "français"]) {
        return Some("fr");
    }
    if has(&[
        "british",
        "ukenglish",
        "australian",
        "canadian",
        "newzealand",
    ]) {
        return Some("en-GB");
    }
    const OTHER: &[(&[&str], &str)] = &[
        (&["spanish", "espanol", "español"], "es"),
        (&["italian"], "it"),
        (&["brazil"], "pt-BR"),
        (&["portuguese"], "pt-PT"),
        (&["dutch"], "nl"),
        (&["polish"], "pl"),
        (&["swedish"], "sv"),
        (&["danish"], "da"),
        (&["norsk", "norwegian", "bokmal", "bokmål"], "nb"),
        (&["czech"], "cs"),
        (&["russian"], "ru"),
        (&["ukrainian"], "uk"),
        (&["turkish"], "tr"),
        (&["greek"], "el"),
        (&["english", "american", "usenglish"], "en"),
    ];
    OTHER.iter().find(|(w, _)| has(w)).map(|(_, c)| *c)
}

/// The main language of a comma-separated option list: `main=german`, else the last language named.
fn lang_in_options(opts: &str) -> Option<&'static str> {
    let items: Vec<&str> = opts.split(',').map(str::trim).collect();
    items
        .iter()
        .find_map(|o| {
            o.strip_prefix("main=")
                .or_else(|| o.strip_prefix("main ="))
                .and_then(lang_of)
        })
        .or_else(|| items.iter().rev().find_map(|o| lang_of(o)))
}

fn strip_tex_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.split('\n') {
        let bytes = line.as_bytes();
        let mut cut = line.len();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'%' && bytes[..i].iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 0 {
                cut = i;
                break;
            }
        }
        out.push_str(&line[..cut]);
        out.push('\n');
    }
    out
}

fn read_delimited(s: &str, open: char, close: char) -> Option<(&str, &str)> {
    let trimmed = s.trim_start();
    let rest = trimmed.strip_prefix(open)?;
    let mut depth = 1usize;
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            chars.next();
            continue;
        }
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some((&rest[..i], &rest[i + close.len_utf8()..]));
            }
        }
    }
    None
}

fn babelprovide_has_main(opts: &str) -> bool {
    opts.split(',').map(str::trim).any(|item| {
        if item.eq_ignore_ascii_case("main") {
            return true;
        }
        if let Some((k, v)) = item.split_once('=')
            && k.trim().eq_ignore_ascii_case("main")
        {
            return !v.trim().eq_ignore_ascii_case("false");
        }
        false
    })
}

/// Guesses the document's main language from polyglossia (`\setdefaultlanguage`/`\setmainlanguage`),
/// `\babelprovide[...main...]{lang}`, `\usepackage[...]{babel}`, or `\documentclass[...]` options
/// in the preamble (`WR-8`). Falls back to `"en"`.
pub fn detect_language(source: &str) -> &'static str {
    let clean = strip_tex_comments(source);
    let bytes = clean.as_bytes();
    let mut poly: Option<&'static str> = None;
    let mut babel_provide: Option<&'static str> = None;
    let mut babel_pkg: Option<&'static str> = None;
    let mut doc_class: Option<&'static str> = None;

    let mut i = 0;
    while let Some(rel) = clean[i..].find('\\') {
        let bs = i + rel;
        let backslashes = bytes[..bs]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count();
        if backslashes % 2 == 1 {
            i = bs + 1;
            continue;
        }
        let rest = &clean[bs + 1..];
        let name_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        let name = &rest[..name_len];
        let after = &rest[name_len..];
        i = bs + 1 + name_len;

        match name {
            "setdefaultlanguage" | "setmainlanguage" if poly.is_none() => {
                let (opts, after_opts) = match read_delimited(after, '[', ']') {
                    Some((o, r)) => (Some(o), r),
                    None => (None, after),
                };
                if let Some((lang, _)) = read_delimited(after_opts, '{', '}') {
                    let variant = opts.and_then(|o| {
                        o.split(',').map(str::trim).find_map(|item| {
                            item.split_once('=')
                                .filter(|(k, _)| k.trim().eq_ignore_ascii_case("variant"))
                                .and_then(|(_, v)| lang_of(v))
                        })
                    });
                    poly = variant.or_else(|| lang_of(lang));
                }
            }
            "babelprovide" if babel_provide.is_none() => {
                if let Some((opts, after_opts)) = read_delimited(after, '[', ']')
                    && babelprovide_has_main(opts)
                    && let Some((lang, _)) = read_delimited(after_opts, '{', '}')
                {
                    babel_provide = lang_of(lang);
                }
            }
            "usepackage" if babel_pkg.is_none() => {
                if let Some((opts, after_opts)) = read_delimited(after, '[', ']')
                    && let Some((pkgs, _)) = read_delimited(after_opts, '{', '}')
                    && pkgs.split(',').any(|p| p.trim() == "babel")
                {
                    babel_pkg = lang_in_options(opts);
                }
            }
            "documentclass" if doc_class.is_none() => {
                if let Some((opts, _)) = read_delimited(after, '[', ']') {
                    doc_class = lang_in_options(opts);
                }
            }
            _ => {}
        }
    }

    poly.or(babel_provide)
        .or(babel_pkg)
        .or(doc_class)
        .unwrap_or("en")
}

/// `"de_DE"` → `"de"`, `"en_GB"` → `"en-GB"`, `"de-CH"` → `"de-CH"`; `None` when unsupported.
pub fn normalize_language(code: &str) -> Option<String> {
    let code = code.trim().replacen('_', "-", 1);
    let mut parts = code.split('-');
    let l = parts.next().filter(|l| !l.is_empty())?.to_lowercase();
    let r = parts.next().map(str::to_uppercase);
    let known = |c: &str| ALL_LANGUAGES.iter().any(|(k, _)| *k == c);
    let exact = match &r {
        Some(r) => format!("{l}-{r}"),
        None => l.clone(),
    };
    if known(&exact) {
        return Some(exact);
    }
    let plain = match l.as_str() {
        "pt" => "pt-PT".to_owned(),
        "no" => "nb".to_owned(),
        _ => l,
    };
    known(&plain).then_some(plain)
}

/// The language a file asks for in its first 30 lines (`% !TeX spellcheck = de_DE`,
/// `%!TEX lang=fr`, `% !TeX language = en-GB`).
pub fn magic_language(source: &str) -> Option<String> {
    for line in source.split('\n').take(30) {
        // Non-magic lines are common (the magic comment may sit after
        // `\documentclass`), so skip them instead of aborting the scan.
        let Some(rest) = line.trim_start().strip_prefix('%') else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('!') else {
            continue;
        };
        // `get(..3)` is a byte range: it is `None` when byte 3 is not a char
        // boundary (`%!xyü`) or the line is too short, so no panic.
        let Some(prefix) = rest.get(..3) else {
            continue;
        };
        if !prefix.eq_ignore_ascii_case("tex") {
            continue;
        }
        let rest = &rest[3..];
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim_start();
        let key_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        let key = &rest[..key_len];
        if !(key.eq_ignore_ascii_case("spellcheck")
            || key.eq_ignore_ascii_case("lang")
            || key.eq_ignore_ascii_case("language"))
        {
            continue;
        }
        let rest = rest[key_len..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let raw = rest.trim_start();
        let tok_len = raw
            .bytes()
            .take_while(|b| b.is_ascii_alphabetic() || *b == b'-' || *b == b'_')
            .count();
        if tok_len >= 2
            && let Some(norm) = normalize_language(&raw[..tok_len])
        {
            return Some(norm);
        }
    }
    None
}

pub struct Speller {
    dict: spellbook::Dictionary,
    swiss: bool,
    /// User-global personal dictionary (`<app_data>/personal.dic`).
    user_words: HashSet<String>,
    /// Project-local dictionary (`lemmata.toml` `words`).
    project_words: HashSet<String>,
}

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// What a language picker needs to know about one dictionary.
#[derive(Debug, serde::Serialize)]
pub struct Available {
    pub code: String,
    pub label: String,
    pub installed: bool,
    pub bundled: bool,
    /// Download size; 0 for bundled languages.
    pub size_kb: u32,
}

fn has_dict(dir: &Path) -> bool {
    dir.join("index.dic").exists() || dir.join("index.dic.gz").exists()
}

/// Every supported language: the bundled ones, then the downloadable ones,
/// with whether each is usable now. `bundled`/`downloaded` are the two roots
/// `Speller::load` searches.
pub fn available(bundled: &Path, downloaded: &Path) -> Vec<Available> {
    let has = |root: &Path, code: &str| has_dict(&root.join(code));
    let builtin = LANGUAGES.iter().map(|&code| {
        let dict_code = if code == "de-CH" { "de" } else { code };
        Available {
            code: code.into(),
            label: label(code).into(),
            installed: has(bundled, dict_code) || has(downloaded, dict_code),
            bundled: true,
            size_kb: 0,
        }
    });
    let remote = REMOTE.iter().map(|r| {
        let bundled = has(bundled, r.code);
        Available {
            code: r.code.into(),
            label: r.label.into(),
            installed: bundled || has(downloaded, r.code),
            bundled,
            size_kb: r.size_kb,
        }
    });
    builtin.chain(remote).collect()
}

/// The first of `dirs` that has a dictionary named `name`.
fn find(dirs: &[&Path], name: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(name)).find(|f| has_dict(f))
}

fn read_dict_file(base: &Path, name: &str, lang: &str) -> Result<String, Error> {
    let plain = base.join(name);
    if plain.exists() {
        return std::fs::read_to_string(&plain)
            .map_err(|e| Error(format!("Could not read the {lang} dictionary: {e}")));
    }
    let gz = base.join(format!("{name}.gz"));
    let file = std::fs::File::open(&gz)
        .map_err(|e| Error(format!("Could not read the {lang} dictionary: {e}")))?;
    let mut decoder = flate2::read::GzDecoder::new(std::io::BufReader::new(file));
    let mut out = String::new();
    decoder
        .read_to_string(&mut out)
        .map_err(|e| Error(format!("Could not read the {lang} dictionary: {e}")))?;
    Ok(out)
}

/// True when `word` is Title Case (first char uppercase, remaining chars contain at least one
/// lowercase letter and no uppercase letters, e.g. `"Eigenvalue"`, `"Über"`, `"Don't"`).
fn is_title_case(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_uppercase() {
        return false;
    }
    let mut has_lower = false;
    for c in chars {
        if c.is_uppercase() {
            return false;
        }
        if c.is_lowercase() {
            has_lower = true;
        }
    }
    has_lower
}

/// Damerau-Levenshtein edit distance bounded to `max_dist` (returns `None` when distance exceeds
/// `max_dist`). Used to suggest close matches from personal dictionaries.
fn bounded_edit_distance(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > max_dist {
        return None;
    }
    let (m, n) = (a.len(), b.len());
    let mut prev2 = vec![0usize; n + 1];
    let mut prev1: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        let mut row_min = i;
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut val = (prev1[j] + 1).min(curr[j - 1] + 1).min(prev1[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                val = val.min(prev2[j - 2] + 1);
            }
            curr[j] = val;
            row_min = row_min.min(val);
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }
    (prev1[n] <= max_dist).then_some(prev1[n])
}

impl Speller {
    /// Loads `lang` from the first of `dirs` that has it (bundled folder
    /// first, then the downloads folder).
    pub fn load(dirs: &[&Path], lang: &str) -> Result<Speller, Error> {
        if !LANGUAGES.contains(&lang) && remote(lang).is_none() {
            return Err(Error(format!("No dictionary for {lang}.")));
        }
        let swiss = lang == "de-CH";
        let name = if swiss { "de" } else { lang };
        let folder = find(dirs, name).ok_or_else(|| {
            let label = remote(lang).map_or(lang, |r| r.label);
            Error(format!("The {label} dictionary isn't downloaded yet."))
        })?;
        // en-GB ships no index.aff of its own: it is byte-identical to en's.
        let affix_folder = if lang == "en-GB" {
            find(dirs, "en").unwrap_or_else(|| folder.clone())
        } else {
            folder.clone()
        };
        let aff = read_dict_file(&affix_folder, "index.aff", lang)?;
        let dict = spellbook::Dictionary::new(&aff, &read_dict_file(&folder, "index.dic", lang)?)
            .map_err(|e| Error(format!("The {lang} dictionary is invalid: {e}")))?;
        Ok(Speller {
            dict,
            swiss,
            user_words: HashSet::new(),
            project_words: HashSet::new(),
        })
    }

    /// Adds a word to the project-level dictionary (backwards-compatible alias for [`Self::add_project_word`]).
    pub fn add(&mut self, word: &str) {
        self.add_project_word(word);
    }

    /// Replaces the project-level dictionary (backwards-compatible alias for [`Self::set_project_words`]).
    pub fn set_personal(&mut self, words: impl IntoIterator<Item = String>) {
        self.set_project_words(words);
    }

    /// Replaces the user-global dictionary (`<app_data>/personal.dic`).
    pub fn set_user_words(&mut self, words: impl IntoIterator<Item = String>) {
        self.user_words.clear();
        self.user_words.extend(words);
    }

    /// Replaces the project-local dictionary (`lemmata.toml` `words`).
    pub fn set_project_words(&mut self, words: impl IntoIterator<Item = String>) {
        self.project_words.clear();
        self.project_words.extend(words);
    }

    pub fn add_user_word(&mut self, word: &str) {
        self.user_words.insert(word.to_string());
    }

    pub fn remove_user_word(&mut self, word: &str) -> bool {
        self.user_words.remove(word)
    }

    pub fn add_project_word(&mut self, word: &str) {
        self.project_words.insert(word.to_string());
    }

    pub fn remove_project_word(&mut self, word: &str) -> bool {
        self.project_words.remove(word)
    }

    fn contains_personal_exact(&self, word: &str) -> bool {
        self.user_words.contains(word) || self.project_words.contains(word)
    }

    /// Checks `user_words` and `project_words` with exact match first, falling back to lowercase
    /// for Title-Case words (`"Eigenvalue"` matches `"eigenvalue"`).
    fn in_personal(&self, word: &str) -> bool {
        if self.contains_personal_exact(word) {
            return true;
        }
        if is_title_case(word) {
            let lower = word.to_lowercase();
            return self.contains_personal_exact(&lower);
        }
        false
    }

    fn check_single(&self, word: &str) -> bool {
        if self.in_personal(word) || self.dict.check(word) {
            return true;
        }
        // Title-Case fallback against the Hunspell dictionary if a minimal/custom dictionary only
        // lists the lowercase form.
        if is_title_case(word) {
            let lower = word.to_lowercase();
            if self.dict.check(&lower) {
                return true;
            }
            if self.swiss
                && lower.contains("ss")
                && sharp_s_variants(&lower)
                    .any(|v| self.contains_personal_exact(&v) || self.dict.check(&v))
            {
                return true;
            }
        }
        // Swiss spelling: try ß for each "ss" (Strasse → Straße, Grösse → Größe).
        self.swiss
            && word.contains("ss")
            && sharp_s_variants(word).any(|v| self.in_personal(&v) || self.dict.check(&v))
    }

    pub fn check(&self, word: &str) -> bool {
        if self.check_single(word) {
            return true;
        }
        // Non-recursive hyphenated compound fallback (`WR-8`): accept when there are >= 2
        // non-empty parts (no leading/trailing/consecutive '-') and every part > 1 char is valid.
        if !word.contains('-') || word.starts_with('-') || word.ends_with('-') {
            return false;
        }
        let mut parts = 0usize;
        for part in word.split('-') {
            if part.is_empty() {
                return false;
            }
            parts += 1;
            if part.chars().count() > 1 && !self.check_single(part) {
                return false;
            }
        }
        parts >= 2
    }

    pub fn suggest(&self, word: &str) -> Vec<String> {
        let mut out = Vec::new();
        self.dict.suggest(word, &mut out);
        if self.swiss {
            for s in &mut out {
                *s = s.replace('ß', "ss");
            }
            let mut seen = HashSet::new();
            out.retain(|s| seen.insert(s.clone()) && s != word);
        }
        out.truncate(6);
        if out.len() < 6 {
            let lower = word.to_lowercase();
            let mut best: Option<(usize, &str)> = None;
            for cand in self.user_words.iter().chain(self.project_words.iter()) {
                if cand == word || out.iter().any(|s| s == cand) {
                    continue;
                }
                let d = bounded_edit_distance(&lower, &cand.to_lowercase(), 2);
                if let Some(dist) = d
                    && best.is_none_or(|(bd, bc)| dist < bd || (dist == bd && cand.as_str() < bc))
                {
                    best = Some((dist, cand.as_str()));
                }
            }
            if let Some((_, cand)) = best {
                out.push(cand.to_owned());
            }
        }
        out
    }
}

/// Lazily yields every unique way of turning one or more non-overlapping "ss" in `word` into "ß".
fn sharp_s_variants(word: &str) -> impl Iterator<Item = String> + '_ {
    // Include overlapping positions so "sss" (Grossstadt) yields both Großstadt and Grosßtadt,
    // while skipping masks that pick overlapping positions (`p < last`) to avoid duplicates.
    // Cap combinations to keep this cheap; real German compounds have at most a handful.
    let positions: Vec<usize> = (0..word.len().saturating_sub(1))
        .filter(|&i| word.is_char_boundary(i) && word[i..].starts_with("ss"))
        .take(8)
        .collect();
    let limit = 1u32 << positions.len();
    (1u32..limit).filter_map(move |mask| {
        let mut last = 0;
        for (bit, &p) in positions.iter().enumerate() {
            if mask & (1 << bit) != 0 {
                if p < last {
                    return None;
                }
                last = p + 2;
            }
        }
        let mut s = String::with_capacity(word.len());
        let mut last = 0;
        for (bit, &p) in positions.iter().enumerate() {
            if mask & (1 << bit) != 0 {
                s.push_str(&word[last..p]);
                s.push('ß');
                last = p + 2;
            }
        }
        s.push_str(&word[last..]);
        Some(s)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/dictionaries")
    }

    #[test]
    fn all_languages_registry_matches_bundled_and_remote() {
        assert_eq!(ALL_LANGUAGES.len(), LANGUAGES.len() + REMOTE.len());
        assert_eq!(ALL_LANGUAGES.len(), 19);
        for (i, &code) in LANGUAGES.iter().enumerate() {
            assert_eq!(ALL_LANGUAGES[i].0, code);
            assert_eq!(label(code), ALL_LANGUAGES[i].1);
        }
        for (i, r) in REMOTE.iter().enumerate() {
            let entry = ALL_LANGUAGES[LANGUAGES.len() + i];
            assert_eq!(entry.0, r.code);
            assert_eq!(entry.1, r.label);
            assert_eq!(label(r.code), r.label);
        }
        assert_eq!(label("unknown"), "unknown");
    }

    #[test]
    fn detect_language_handles_variants_and_babelprovide() {
        assert_eq!(
            detect_language("\\usepackage[english,ngerman]{babel}"),
            "de"
        );
        assert_eq!(detect_language("\\usepackage[swissgerman]{babel}"), "de-CH");
        assert_eq!(detect_language("\\usepackage[austrian]{babel}"), "de");
        assert_eq!(detect_language("\\usepackage[naustrian]{babel}"), "de");
        assert_eq!(detect_language("\\usepackage[australian]{babel}"), "en-GB");
        assert_eq!(detect_language("\\usepackage[canadian]{babel}"), "en-GB");
        assert_eq!(detect_language("\\usepackage[newzealand]{babel}"), "en-GB");
        assert_eq!(detect_language("\\setdefaultlanguage{french}"), "fr");
        assert_eq!(
            detect_language("\\setmainlanguage[variant=british]{english}"),
            "en-GB"
        );
        assert_eq!(
            detect_language("\\setmainlanguage[variant=swiss]{german}"),
            "de-CH"
        );
        assert_eq!(detect_language("\\usepackage[british]{babel}"), "en-GB");
        assert_eq!(detect_language("\\usepackage[brazilian]{babel}"), "pt-BR");
        assert_eq!(detect_language("nothing"), "en");
        assert_eq!(
            detect_language("\\documentclass[a4paper,ngerman]{scrartcl}\n\\usepackage{babel}"),
            "de"
        );
        assert_eq!(
            detect_language("% \\usepackage[german]{babel}\n\\usepackage[english]{babel}"),
            "en"
        );
        assert_eq!(
            detect_language("\\usepackage[main=german,english]{babel}"),
            "de"
        );
        assert_eq!(
            detect_language("\\usepackage[ngerman,shorthands=off]{babel}"),
            "de"
        );
        // `\babelprovide` with `main` selects main language; secondary without `main` is skipped.
        assert_eq!(
            detect_language(
                "\\babelprovide[import]{french}\n\\babelprovide[import, main]{naustrian}"
            ),
            "de"
        );
        assert_eq!(
            detect_language("\\babelprovide[main=true]{australian}"),
            "en-GB"
        );
        assert_eq!(
            detect_language("\\babelprovide[main=false]{french}\n\\usepackage[spanish]{babel}"),
            "es"
        );
        assert_eq!(
            detect_language("% \\babelprovide[main]{french}\n\\babelprovide[main]{canadian}"),
            "en-GB"
        );
        // `normalize_language` and `magic_language`.
        assert_eq!(normalize_language("de_DE").as_deref(), Some("de"));
        assert_eq!(normalize_language("en_GB").as_deref(), Some("en-GB"));
        assert_eq!(normalize_language("de-CH").as_deref(), Some("de-CH"));
        assert_eq!(normalize_language("pt").as_deref(), Some("pt-PT"));
        assert_eq!(normalize_language("no").as_deref(), Some("nb"));
        assert_eq!(normalize_language("xx"), None);
        assert_eq!(
            magic_language("% !TeX spellcheck = de_DE\n\\documentclass{article}").as_deref(),
            Some("de")
        );
        assert_eq!(magic_language("%!TEX lang=fr").as_deref(), Some("fr"));
        assert_eq!(magic_language("\\documentclass{article}"), None);
        // A non-magic line before the magic comment must not abort the scan.
        assert_eq!(
            magic_language("\\documentclass{article}\n% !TeX spellcheck = de_DE").as_deref(),
            Some("de")
        );
        assert_eq!(
            magic_language("text\n% !TeX lang=fr\nmore").as_deref(),
            Some("fr")
        );
        // A `%!` line whose 4th byte is inside a multi-byte char must not panic.
        assert_eq!(magic_language("%!xyü"), None);
        assert_eq!(magic_language("%!TeXü"), None);
        assert_eq!(
            magic_language("% !TeX spellcheck = de_DE\n%!xyü").as_deref(),
            Some("de")
        );
    }

    #[test]
    fn english_and_british() {
        let en = Speller::load(&[&dir()], "en").unwrap();
        assert!(en.check("methods") && !en.check("recieve"));
        assert_eq!(en.suggest("recieve")[0], "receive");
        // en-GB has no index.aff of its own, so this also checks the en fallback.
        let gb = Speller::load(&[&dir()], "en-GB").unwrap();
        assert!(gb.check("colour") && gb.check("methods") && !gb.check("recieve"));
    }

    #[test]
    fn title_case_and_two_tier_personal_words() {
        let mut en = Speller::load(&[&dir()], "en").unwrap();
        assert!(!en.check("qxdomain") && !en.check("Qxdomain"));
        en.add_user_word("qxdomain");
        assert!(en.check("qxdomain"));
        assert!(
            en.check("Qxdomain"),
            "Title-Case matches lowercase user word"
        );
        assert!(
            !en.check("QXDOMAIN"),
            "all-caps does not fall back to lowercase personal word"
        );
        assert!(
            !en.check("QxDomain"),
            "mixed-case does not fall back to lowercase personal word"
        );

        en.add_project_word("lemmata");
        assert!(en.check("lemmata") && en.check("Lemmata"));

        // Removing a user word does not affect project words and vice versa.
        assert!(en.remove_user_word("qxdomain"));
        assert!(!en.check("qxdomain") && !en.check("Qxdomain"));
        assert!(en.check("lemmata"));

        // Close misspelling of a personal word is suggested when < 6 Hunspell suggestions exist.
        en.add_user_word("xyzzymodel");
        let sug = en.suggest("xyzzymodle");
        assert!(sug.contains(&"xyzzymodel".to_string()), "{sug:?}");
    }

    #[test]
    fn non_recursive_hyphenated_compound_fallback() {
        // Use a minimal dictionary without Hunspell `BREAK` rules to exercise our compound
        // fallback directly (and also check against the real `en` dictionary below).
        let tmp = tempfile::tempdir().unwrap();
        let es = tmp.path().join("es");
        std::fs::create_dir_all(&es).unwrap();
        // `BREAK 0` disables Hunspell's built-in default hyphen breaking so we test our own fallback.
        std::fs::write(es.join("index.aff"), "SET UTF-8\nBREAK 0\n").unwrap();
        std::fs::write(
            es.join("index.dic"),
            "7\nwell\nknown\nfine\ntuned\naxis\nbased\nstate\n",
        )
        .unwrap();
        let mut sp = Speller::load(&[tmp.path()], "es").unwrap();

        assert!(sp.check("well-known"));
        assert!(sp.check("fine-tuned"));
        assert!(sp.check("Fine-tuned"));
        assert!(sp.check("x-axis"));
        assert!(!sp.check("well-knwon"));
        assert!(!sp.check("-well"));
        assert!(!sp.check("well-"));
        assert!(!sp.check("well--known"));

        sp.add_user_word("eigenvalue");
        assert!(sp.check("eigenvalue-based"));
        assert!(sp.check("Eigenvalue-based"));
        assert!(!sp.check("eigenvalue-basde"));

        // Also verify with the real bundled English dictionary + personal word.
        let mut en = Speller::load(&[&dir()], "en").unwrap();
        en.add_user_word("qxtoken");
        assert!(en.check("qxtoken-based"));
        assert!(en.check("Qxtoken-based"));
        assert!(!en.check("qxtoken-basde"));
        assert!(!en.check("-qxtoken"));
        assert!(!en.check("qxtoken-"));
        assert!(!en.check("qxtoken--based"));
    }

    #[test]
    fn german_compounds() {
        let de = Speller::load(&[&dir()], "de").unwrap();
        for w in ["Übersetzung", "Größe", "Forschungsergebnisse"] {
            assert!(de.check(w), "{w}");
        }
        assert!(!de.check("Ubersetzung"));
    }

    #[test]
    fn swiss_german_writes_ss() {
        let ch = Speller::load(&[&dir()], "de-CH").unwrap();
        for w in ["Grösse", "Strasse", "Grüsse", "Übersetzung"] {
            assert!(ch.check(w), "{w}");
        }
        assert!(!ch.check("Grösee"));
        assert!(ch.suggest("Strase").iter().all(|s| !s.contains('ß')));
    }

    #[test]
    fn french_and_personal_words() {
        let mut fr = Speller::load(&[&dir()], "fr").unwrap();
        assert!(fr.check("l'ordinateur") && !fr.check("ordinatuer"));
        assert!(!fr.check("Lemmata"));
        fr.add("Lemmata");
        assert!(fr.check("Lemmata"));
    }

    #[test]
    fn lookup_prefers_the_bundled_folder() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let put = |root: &Path, word: &str| {
            let f = root.join("es");
            std::fs::create_dir_all(&f).unwrap();
            std::fs::write(f.join("index.aff"), "SET UTF-8\n").unwrap();
            std::fs::write(f.join("index.dic"), format!("1\n{word}\n")).unwrap();
        };
        let err = Speller::load(&[a.path(), b.path()], "es").err().unwrap();
        assert!(err.0.contains("isn't downloaded"), "{err}");
        put(b.path(), "segundo");
        assert!(
            Speller::load(&[a.path(), b.path()], "es")
                .unwrap()
                .check("segundo")
        );
        put(a.path(), "primero");
        let sp = Speller::load(&[a.path(), b.path()], "es").unwrap();
        assert!(sp.check("primero") && !sp.check("segundo"));
        let es = |root: &Path| {
            available(root, b.path())
                .into_iter()
                .find(|l| l.code == "es")
                .unwrap()
        };
        assert!(es(a.path()).bundled && es(a.path()).installed);
        let none = tempfile::tempdir().unwrap();
        assert_eq!(
            available(none.path(), none.path())
                .iter()
                .filter(|l| !l.installed)
                .count(),
            LANGUAGES.len() + REMOTE.len()
        );
        assert_eq!(
            available(&dir(), none.path())
                .iter()
                .filter(|l| !l.installed)
                .count(),
            REMOTE.len()
        );
        assert!(Speller::load(&[a.path()], "zz").is_err());
    }

    #[test]
    fn available_checks_bundled_dictionaries_on_disk() {
        // BUG-136: bundled languages are only `installed: true` when present on disk, and
        // `de-CH` shares the `de` dictionary.
        let bundled = tempfile::tempdir().unwrap();
        let downloaded = tempfile::tempdir().unwrap();

        let empty = available(bundled.path(), downloaded.path());
        assert!(
            empty
                .iter()
                .filter(|l| LANGUAGES.contains(&l.code.as_str()))
                .all(|l| l.bundled && !l.installed)
        );

        let de_dir = bundled.path().join("de");
        std::fs::create_dir_all(&de_dir).unwrap();
        std::fs::write(de_dir.join("index.dic"), "1\nHallo\n").unwrap();

        let partial = available(bundled.path(), downloaded.path());
        let is_installed = |code: &str| partial.iter().find(|l| l.code == code).unwrap().installed;
        assert!(is_installed("de"));
        assert!(is_installed("de-CH"));
        assert!(!is_installed("en"));
        assert!(!is_installed("en-GB"));
        assert!(!is_installed("fr"));

        // Real bundled data folder reports all 5 builtin languages installed.
        let real = available(&dir(), downloaded.path());
        for &code in LANGUAGES {
            let item = real.iter().find(|l| l.code == code).unwrap();
            assert!(item.bundled && item.installed, "{code}");
        }
    }

    #[test]
    fn error_implements_std_error() {
        fn into_boxed() -> Result<(), Box<dyn std::error::Error>> {
            Err(Error("missing dict".into()))?;
            Ok(())
        }
        let err = into_boxed().unwrap_err();
        assert_eq!(err.to_string(), "missing dict");
        let _: Box<dyn std::error::Error + Send + Sync> = Box::new(Error("ok".into()));
    }

    #[test]
    fn variants_deduplicate_overlapping_ss_and_evaluate_lazily() {
        let single: Vec<String> = sharp_s_variants("Strasse").collect();
        assert_eq!(single, ["Straße"]);

        // "sss" has overlapping "ss" at indices 3 and 4; must emit each variant exactly once.
        let sss: Vec<String> = sharp_s_variants("Grossstadt").collect();
        assert_eq!(sss, ["Großstadt", "Grosßtadt"]);

        // "ssss" has overlapping positions 0, 1, 2; valid non-overlapping masks yield 4 unique items.
        let ssss: Vec<String> = sharp_s_variants("ssss").collect();
        assert_eq!(ssss, ["ßss", "sßs", "ssß", "ßß"]);

        // Multi-"ss" compound yields all 2^n - 1 non-overlapping combinations without duplicates.
        let multi: Vec<String> = sharp_s_variants("Strassenmass").collect();
        assert_eq!(multi, ["Straßenmass", "Strassenmaß", "Straßenmaß"]);

        // Lazy evaluation stops on the first match instead of generating all 255 combinations.
        let many_ss = "assbssassbssassbssassbss"; // 8 non-overlapping "ss" -> 255 possible variants
        let mut evaluated = 0usize;
        let hit = sharp_s_variants(many_ss)
            .inspect(|_| evaluated += 1)
            .any(|v| v.starts_with("aßb"));
        assert!(hit);
        assert_eq!(evaluated, 1);

        // Swiss German spell checking still accepts compounds with "sss" and multiple "ss".
        let ch = Speller::load(&[&dir()], "de-CH").unwrap();
        assert!(ch.check("Grossstadt"));
    }
}
