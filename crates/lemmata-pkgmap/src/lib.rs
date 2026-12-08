//! Answers "File `x.sty' not found" with the command that installs it on
//! this system.
//!
//! The file → TeX Live package → collection table is generated from
//! TeX Live's package database by `scripts/gen-pkgmap.py`. How distros split
//! TeX Live into their own packages lives in `data/distro-packages.toml`.

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::sync::OnceLock;

const PKGMAP_GZ: &[u8] = include_bytes!("../../../data/pkgmap.tsv.gz");
const DISTROS_TOML: &str = include_str!("../../../data/distro-packages.toml");

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Provider {
    /// TeX Live package, e.g. `pgf` for `tikz.sty`.
    pub package: String,
    /// TeX Live collection, e.g. `collection-pictures`. Empty if unknown.
    pub collection: String,
}

/// How TeX is installed, which decides the install command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installer<'a> {
    /// TeX Live from the distro's package manager; the key is a section of
    /// `data/distro-packages.toml` (arch, debian, fedora, suse).
    Distro(&'a str),
    /// Upstream TeX Live; `sudo` when it lives in a system folder.
    Tlmgr {
        sudo: bool,
    },
    Miktex,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fix {
    pub provider: Provider,
    /// Shell command to run, when there is one.
    pub command: Option<String>,
    /// One sentence for the user.
    pub explanation: String,
}

fn table() -> &'static HashMap<String, Provider> {
    static TABLE: OnceLock<HashMap<String, Provider>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut text = String::new();
        GzDecoder::new(PKGMAP_GZ)
            .read_to_string(&mut text)
            .expect("pkgmap.tsv.gz is valid gzip");
        text.lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let mut parts = l.split('\t');
                let (file, package, collection) =
                    (parts.next()?, parts.next()?, parts.next().unwrap_or(""));
                Some((
                    file.to_string(),
                    Provider {
                        package: package.into(),
                        collection: collection.into(),
                    },
                ))
            })
            .collect()
    })
}

#[derive(Deserialize)]
struct Distro {
    command: String,
    by: String,
    prefix: String,
    #[serde(default)]
    lang_dash: bool,
    #[serde(default)]
    rename: BTreeMap<String, String>,
}

fn distros() -> &'static BTreeMap<String, Distro> {
    static DISTROS: OnceLock<BTreeMap<String, Distro>> = OnceLock::new();
    DISTROS
        .get_or_init(|| toml::from_str(DISTROS_TOML).expect("data/distro-packages.toml is valid"))
}

/// Names of every LaTeX package (`.sty`) TeX Live ships, sorted, for
/// completing `\usepackage{…}`.
pub fn package_names() -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names: Vec<String> = table()
            .keys()
            .filter_map(|f| f.strip_suffix(".sty"))
            .filter(|n| !n.contains('/'))
            .map(String::from)
            .collect();
        names.sort_unstable();
        names
    })
}

/// The TeX Live package that provides `file` (e.g. `pgfplots.sty`).
pub fn lookup(file: &str) -> Option<&'static Provider> {
    table().get(file)
}

/// Damerau-Levenshtein (optimal string alignment) distance treating adjacent
/// character transpositions as a single edit.
fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let m = a.len();
    let n = b.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev2 = vec![0usize; n + 1];
    let mut prev1: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];

    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (prev1[j] + 1).min(curr[j - 1] + 1).min(prev1[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(prev2[j - 2] + 1);
            }
            curr[j] = best;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }
    prev1[n]
}

fn suggest_from_candidates<'a>(
    stem: &str,
    candidates: impl Iterator<Item = (&'a str, &'static str)>,
) -> Vec<&'static str> {
    if stem.is_empty() {
        return Vec::new();
    }
    let stem_lower = stem.to_ascii_lowercase();
    let stem_len = stem_lower.chars().count();
    let max_dist = max_dist_for(stem_len);

    let mut exact: Vec<&'static str> = Vec::new();
    let mut fuzzy: Vec<(usize, &'static str)> = Vec::new();

    for (cand_stem, value) in candidates {
        if cand_stem.eq_ignore_ascii_case(stem) {
            exact.push(value);
            continue;
        }
        if max_dist == 0 {
            continue;
        }
        let cand_len = cand_stem.chars().count();
        if cand_len.abs_diff(stem_len) > max_dist {
            continue;
        }
        let cand_lower = cand_stem.to_ascii_lowercase();
        let dist = damerau_levenshtein(&stem_lower, &cand_lower);
        if dist <= max_dist {
            fuzzy.push((dist, value));
        }
    }

    if !exact.is_empty() {
        exact.sort_unstable();
        exact.dedup();
        return exact;
    }

    fuzzy.sort_unstable();
    fuzzy.dedup_by(|a, b| a.1 == b.1);
    fuzzy.truncate(5);
    fuzzy.into_iter().map(|(_, v)| v).collect()
}

/// Fuzzy-match gate by stem length: no fuzz for short stems, one edit for medium, two for long.
fn max_dist_for(stem_len: usize) -> usize {
    match stem_len {
        0..=3 => 0,
        4..=6 => 1,
        _ => 2,
    }
}

/// A candidate stem and the value to suggest for it.
type Candidate = (&'static str, &'static str);
/// Candidates grouped by stem length.
type ByLength = HashMap<usize, Vec<Candidate>>;

/// The pkgmap table and package names grouped by extension and stem length, so a typo
/// suggestion only compares against candidates the length gate can accept.
struct SuggestIndex {
    by_ext: HashMap<String, ByLength>,
    packages: ByLength,
}

fn suggest_index() -> &'static SuggestIndex {
    static INDEX: OnceLock<SuggestIndex> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut by_ext: HashMap<String, ByLength> = HashMap::new();
        for file in table().keys() {
            let Some((stem, ext)) = file.rsplit_once('.') else {
                continue;
            };
            by_ext
                .entry(ext.to_ascii_lowercase())
                .or_default()
                .entry(stem.chars().count())
                .or_default()
                .push((stem, file.as_str()));
        }
        let mut packages: HashMap<usize, Vec<(&'static str, &'static str)>> = HashMap::new();
        for p in package_names() {
            packages
                .entry(p.chars().count())
                .or_default()
                .push((p.as_str(), p.as_str()));
        }
        SuggestIndex { by_ext, packages }
    })
}

/// The candidates in `by_len` whose stem length is within the edit-distance gate for `stem`.
fn within_gate<'a>(by_len: &'a ByLength, stem: &str) -> impl Iterator<Item = Candidate> + 'a {
    let len = stem.chars().count();
    let max = max_dist_for(len);
    (len.saturating_sub(max)..=len + max)
        .filter_map(move |n| by_len.get(&n))
        .flatten()
        .copied()
}

/// Suggests similar known CTAN filenames (or `.sty` package names when `name`
/// has no extension) for casing and typo mistakes such as `Amsmath.sty` or
/// `graphix.sty`.
///
/// Exact case-insensitive matches are checked first for all lengths. Otherwise,
/// Damerau-Levenshtein matching is gated by stem length: `<= 1` for `4..=6`
/// characters, `<= 2` for `>= 7` characters, and disabled for shorter stems.
pub fn suggest_similar(name: &str) -> Vec<&'static str> {
    let name = name.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return Vec::new();
    }

    match name.rsplit_once('.') {
        Some((stem, ext)) => match suggest_index().by_ext.get(&ext.to_ascii_lowercase()) {
            Some(by_len) => suggest_from_candidates(stem, within_gate(by_len, stem)),
            None => Vec::new(),
        },
        None => suggest_from_candidates(name, within_gate(&suggest_index().packages, name)),
    }
}

fn distro_package(d: &Distro, p: &Provider) -> Option<String> {
    if d.by == "package" {
        return Some(format!("{}{}", d.prefix, p.package));
    }
    let short = p.collection.strip_prefix("collection-")?;
    if let Some(name) = d.rename.get(short) {
        return Some(name.clone());
    }
    if d.lang_dash
        && let Some(lang) = short.strip_prefix("lang")
    {
        return Some(format!("{}lang-{lang}", d.prefix));
    }
    Some(format!("{}{short}", d.prefix))
}

/// How to get `file` installed with this installer.
pub fn fix_for(file: &str, installer: Installer) -> Option<Fix> {
    let provider = lookup(file)?.clone();
    let (command, explanation) = match installer {
        Installer::Distro(key) => match distros()
            .get(key)
            .and_then(|d| Some((d, distro_package(d, &provider)?)))
        {
            Some((d, pkg)) => (
                Some(d.command.replace("{packages}", &pkg)),
                format!(
                    "{file} is part of the TeX Live package \"{}\", which your system ships in {pkg}.",
                    provider.package
                ),
            ),
            None => (
                None,
                format!(
                    "{file} is part of the TeX Live package \"{}\".",
                    provider.package
                ),
            ),
        },
        Installer::Tlmgr { sudo } => (
            Some(format!(
                "{}tlmgr install {}",
                if sudo { "sudo " } else { "" },
                provider.package
            )),
            format!(
                "{file} is part of the TeX Live package \"{}\".",
                provider.package
            ),
        ),
        Installer::Miktex => (
            Some(format!("miktex packages install {}", provider.package)),
            format!(
                "{file} is part of \"{}\". MiKTeX installs it automatically if \"install missing packages on-the-fly\" is on.",
                provider.package
            ),
        ),
    };
    Some(Fix {
        provider,
        command,
        explanation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_package_names() {
        let n = package_names();
        assert!(n.iter().any(|x| x == "amsmath"));
        assert!(n.iter().any(|x| x == "tikz"));
        assert!(n.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn finds_providers() {
        assert_eq!(lookup("tikz.sty").unwrap().package, "pgf");
        assert_eq!(
            lookup("pgfplots.sty").unwrap().collection,
            "collection-pictures"
        );
        assert_eq!(lookup("IEEEtran.cls").unwrap().package, "ieeetran");
        assert!(lookup("lemmata-does-not-exist.sty").is_none());
    }

    #[test]
    fn distro_commands() {
        let arch = fix_for("pgfplots.sty", Installer::Distro("arch")).unwrap();
        assert_eq!(
            arch.command.as_deref(),
            Some("sudo pacman -S --needed texlive-pictures")
        );

        let deb = fix_for("siunitx.sty", Installer::Distro("debian")).unwrap();
        assert_eq!(
            deb.command.as_deref(),
            Some("sudo apt install texlive-science")
        );

        let fedora = fix_for("tikz.sty", Installer::Distro("fedora")).unwrap();
        assert_eq!(
            fedora.command.as_deref(),
            Some("sudo dnf install texlive-pgf")
        );
    }

    #[test]
    fn debian_language_collections() {
        let babel_german = table()
            .iter()
            .find(|(_, p)| p.collection == "collection-langgerman")
            .map(|(f, _)| f.clone())
            .unwrap();
        let fix = fix_for(&babel_german, Installer::Distro("debian")).unwrap();
        assert_eq!(
            fix.command.as_deref(),
            Some("sudo apt install texlive-lang-german")
        );
    }

    #[test]
    fn tlmgr_and_miktex() {
        let f = fix_for("minted.sty", Installer::Tlmgr { sudo: true }).unwrap();
        assert_eq!(f.command.as_deref(), Some("sudo tlmgr install minted"));
        let m = fix_for("minted.sty", Installer::Miktex).unwrap();
        assert_eq!(m.command.as_deref(), Some("miktex packages install minted"));
    }

    #[test]
    fn suggest_similar_exact_case_insensitive_all_lengths() {
        assert_eq!(suggest_similar("Amsmath.sty"), vec!["amsmath.sty"]);
        assert_eq!(suggest_similar("Amsmath"), vec!["amsmath"]);
        assert_eq!(suggest_similar("BM.sty"), vec!["bm.sty"]);
        assert_eq!(suggest_similar("ieeetran.cls"), vec!["IEEEtran.cls"]);
        assert_eq!(suggest_similar("Amsmath.STY"), vec!["amsmath.sty"]);
    }

    #[test]
    fn suggest_similar_damerau_levenshtein_and_length_gates() {
        // Length < 4: no fuzzy suggestions unless exact case-insensitive match.
        assert!(suggest_similar("foo.sty").is_empty());
        assert!(suggest_similar("bx.sty").is_empty());

        // Length 4..=6: distance <= 1 (including adjacent transpositions), rejects distance 2.
        let trans = suggest_similar("tizk.sty");
        assert!(trans.contains(&"tikz.sty"), "{trans:?}");
        assert!(suggest_similar("tikzz.sty").contains(&"tikz.sty"));
        assert!(!suggest_similar("tizzk.sty").contains(&"tikz.sty"));

        // Length >= 7: distance <= 2, closest match first.
        let gfx = suggest_similar("graphix.sty");
        assert_eq!(gfx.first().copied(), Some("graphicx.sty"), "{gfx:?}");
        let gfx_bare = suggest_similar("graphix");
        assert_eq!(gfx_bare.first().copied(), Some("graphicx"), "{gfx_bare:?}");
        let trans7 = suggest_similar("grahpicx.sty");
        assert_eq!(trans7.first().copied(), Some("graphicx.sty"), "{trans7:?}");
        assert_eq!(suggest_similar("geometery.sty"), vec!["geometry.sty"]);
        assert_eq!(
            suggest_similar("plainat.bst").first().copied(),
            Some("plainnat.bst")
        );

        // Deduplicated and no false positives for local/unknown files or paths.
        let unique: std::collections::HashSet<&str> = gfx.iter().copied().collect();
        assert_eq!(unique.len(), gfx.len());
        assert!(suggest_similar("mycustom.sty").is_empty());
        assert!(suggest_similar("local.tex").is_empty());
        assert!(suggest_similar("./graphix.sty").is_empty());
        assert!(suggest_similar("").is_empty());
    }
}
