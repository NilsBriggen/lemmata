//! A project-relative path that keeps its exact OS bytes.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// A path relative to a project root: no root, no prefix, only plain names.
///
/// Stored with `/` separators on every platform (a name can contain neither `/` nor, on
/// Windows, `\`, so this is lossless), which keeps comparisons and the documented
/// "forward slashes" invariant working on Windows too.
///
/// This is the exact counterpart of the `String` paths in the tree and the shell API: it
/// round-trips a non-UTF-8 Unix name byte for byte, where `to_string_lossy` would collapse it
/// onto another file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelPath(PathBuf);

impl RelPath {
    /// `p` as a project-relative path, or `None` for an empty path, an absolute one, or one
    /// with a `..`, `.` or prefix component.
    pub fn parse(p: impl AsRef<Path>) -> Option<Self> {
        let p = p.as_ref();
        let mut out = std::ffi::OsString::new();
        let mut any = false;
        for component in p.components() {
            let Component::Normal(name) = component else {
                return None;
            };
            if any {
                out.push("/");
            }
            out.push(name);
            any = true;
        }
        any.then(|| Self(PathBuf::from(out)))
    }

    /// The path itself, always with `/` separators.
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// The owned path, always with `/` separators.
    pub fn to_path_buf(&self) -> PathBuf {
        self.0.clone()
    }

    /// This path under `root`.
    ///
    /// Each component is pushed separately, so the OS separator is used: `root.join("a/b")`
    /// is fine for a normal Windows root, but a verbatim `\\?\C:\…` root only accepts `\`.
    pub fn join(&self, root: &Path) -> PathBuf {
        let mut out = root.to_path_buf();
        for c in self.0.components() {
            out.push(c.as_os_str());
        }
        out
    }

    /// `self` with the project-relative path `rest` appended, always with `/` separators.
    ///
    /// `Path::join` writes the platform separator, so on Windows a project-relative path
    /// built that way becomes `a\b` and no longer matches the `/` text used by the tree,
    /// lemmata.toml, JSON keys or reference updates. `rest` may be empty (then this is
    /// returned unchanged). `None` when `rest` isn't a plain relative path.
    pub fn join_rel(&self, rest: impl AsRef<Path>) -> Option<Self> {
        let rest = rest.as_ref();
        if rest.as_os_str().is_empty() {
            return Some(self.clone());
        }
        let rest = Self::parse(rest)?;
        let mut out = self.0.as_os_str().to_os_string();
        out.push("/");
        out.push(rest.0.as_os_str());
        Some(Self(PathBuf::from(out)))
    }

    /// The exact text, only when every component is valid UTF-8.
    pub fn to_str(&self) -> Option<&str> {
        self.0.to_str()
    }

    /// The path for a UI label or a message: invalid bytes become U+FFFD. Never address a
    /// file with this; use [`RelPath::as_path`] or [`RelPath::display_escaped`].
    pub fn display(&self) -> Cow<'_, str> {
        self.0.to_string_lossy()
    }

    /// The path for a label or a message, with invalid bytes as `\xNN` (see
    /// [`lemmata_env::fs::display_escaped`]), so two look-alike names still differ.
    pub fn display_escaped(&self) -> String {
        lemmata_env::fs::display_escaped(&self.0)
    }

    /// Whether `other` names the same file. Exact bytes first; on Windows a case difference
    /// only counts when both sides are valid UTF-8 (Unicode case folding on arbitrary bytes
    /// has no correct answer).
    pub fn eq_path(&self, other: &Path) -> bool {
        if self.0 == other {
            return true;
        }
        if cfg!(windows)
            && let (Some(a), Some(b)) = (self.0.to_str(), other.to_str())
        {
            return same_path_text(a, b);
        }
        false
    }
}

/// Case-insensitive comparison of two path texts as a Windows filesystem sees them:
/// `\` and `/` both separate, and case is ignored.
///
/// Separate from [`RelPath::eq_path`] so the separator handling is tested on every
/// platform, not only where `cfg!(windows)` holds.
fn same_path_text(a: &str, b: &str) -> bool {
    a.replace('\\', "/").to_lowercase() == b.replace('\\', "/").to_lowercase()
}

impl std::ops::Deref for RelPath {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for RelPath {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl From<RelPath> for PathBuf {
    fn from(p: RelPath) -> Self {
        p.0
    }
}

impl From<&RelPath> for PathBuf {
    fn from(p: &RelPath) -> Self {
        p.0.clone()
    }
}

/// The escaped form (see [`RelPath::display_escaped`]): a message never shows two different
/// files as the same text.
impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_escaped())
    }
}

impl Serialize for RelPath {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.to_str() {
            Some(text) => s.serialize_str(text),
            None => Err(serde::ser::Error::custom(lemmata_env::fs::non_utf8_error(
                &self.0,
            ))),
        }
    }
}

impl<'de> Deserialize<'de> for RelPath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!("{text:?} isn't a path inside the project"))
        })
    }
}

/// `path` as project-relative text, always with `/` separators.
///
/// A path written on Windows carries `\`; a project-relative path never does
/// (`lemmata_env::fs::inside_rel_os` refuses one as a smuggled separator), so it is
/// normalized on every platform, not just where `\` is the OS separator. `None` for a
/// non-UTF-8 path: a TOML value or a JSON key can't hold it exactly, and the lossy form
/// could name a different file.
pub fn rel_text(path: &Path) -> Option<String> {
    path.to_str().map(|s| s.replace('\\', "/"))
}

/// `path` for a label: [`RelPath::display_escaped`] when it is inside the project, the plain
/// escaped path otherwise (a root or a `..` is shown, never silently rewritten).
pub fn rel_display(root: &Path, path: &Path) -> String {
    match RelPath::parse(path.strip_prefix(root).unwrap_or(path)) {
        Some(rel) if path.starts_with(root) => rel.display_escaped(),
        _ => lemmata_env::fs::display_escaped(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rejects_escapes_and_absolute_paths() {
        assert!(RelPath::parse("").is_none());
        assert!(RelPath::parse("/etc/passwd").is_none());
        assert!(RelPath::parse("../x").is_none());
        assert!(RelPath::parse("a/../../x").is_none());
        assert!(RelPath::parse("./a").is_none());
        assert_eq!(
            RelPath::parse("ch/Einführung.tex").unwrap().as_path(),
            Path::new("ch/Einführung.tex")
        );
        assert_eq!(RelPath::parse("a//b").unwrap().as_path(), Path::new("a/b"));
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_relpath_keeps_its_bytes() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let rel = RelPath::parse(Path::new(OsStr::from_bytes(b"ch/bad\xff.tex"))).unwrap();
        assert_eq!(rel.as_path().as_os_str().as_bytes(), b"ch/bad\xff.tex");
        assert_eq!(rel.to_str(), None);
        assert_eq!(rel.display_escaped(), "ch/bad\\xff.tex");
        assert_eq!(rel.display(), "ch/bad\u{fffd}.tex");
        assert!(!rel.eq_path(Path::new("ch/bad\u{fffd}.tex")));
        assert!(rel.eq_path(Path::new(OsStr::from_bytes(b"ch/bad\xff.tex"))));
        // JSON can't carry it: serialization refuses instead of writing U+FFFD.
        assert!(serde_json::to_string(&rel).is_err());
    }

    #[test]
    fn eq_path_is_exact_and_case_insensitive_only_when_utf8() {
        let rel = RelPath::parse("Main.TEX").unwrap();
        assert!(rel.eq_path(Path::new("Main.TEX")));
        assert_eq!(rel.eq_path(Path::new("main.tex")), cfg!(windows));
    }

    #[test]
    fn serde_round_trips_plain_paths() {
        let rel = RelPath::parse("ch/a.tex").unwrap();
        let json = serde_json::to_string(&rel).unwrap();
        assert_eq!(json, "\"ch/a.tex\"");
        assert_eq!(serde_json::from_str::<RelPath>(&json).unwrap(), rel);
        assert!(serde_json::from_str::<RelPath>("\"../x\"").is_err());
    }

    #[test]
    fn join_puts_the_relative_path_under_the_root() {
        let rel = RelPath::parse("ch/a.tex").unwrap();
        assert_eq!(rel.join(Path::new("root")), Path::new("root/ch/a.tex"));
    }

    #[test]
    fn join_rel_appends_with_a_forward_slash() {
        let base = RelPath::parse("ch/sub").unwrap();
        let joined = base.join_rel("intro.tex").unwrap();
        assert_eq!(joined.to_str(), Some("ch/sub/intro.tex"));
        assert!(!joined.as_path().to_string_lossy().contains('\\'));
        // An empty rest is the base itself.
        assert_eq!(base.join_rel("").unwrap(), base);
        // Escapes are refused like in `parse`.
        assert!(base.join_rel("../x").is_none());
        // A nested rest keeps every component.
        assert_eq!(
            base.join_rel("a/b.tex").unwrap().to_str(),
            Some("ch/sub/a/b.tex")
        );
    }

    /// The text form of a project-relative path is `/` on every platform: a path built
    /// with `Path::join` carries `\` on Windows, and this catches that even on Linux CI.
    #[test]
    fn rel_text_normalizes_windows_separators_everywhere() {
        assert_eq!(
            rel_text(Path::new("text\\main.tex")).as_deref(),
            Some("text/main.tex")
        );
        assert_eq!(
            rel_text(Path::new("text/main.tex")).as_deref(),
            Some("text/main.tex")
        );
        assert_eq!(rel_text(Path::new("main.tex")).as_deref(), Some("main.tex"));
    }

    #[cfg(unix)]
    #[test]
    fn rel_text_refuses_a_non_utf8_path() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(
            rel_text(Path::new(OsStr::from_bytes(b"ch/bad\xff.tex"))),
            None
        );
    }

    /// The Windows case-folding path also has to treat `\` as a separator, and this runs on
    /// Linux CI too because the comparison is textual.
    #[test]
    fn same_path_text_ignores_case_and_backslash_separators() {
        assert!(same_path_text("Ch\\Intro.TEX", "ch/intro.tex"));
        assert!(same_path_text("a/b/c.tex", "A\\B\\C.tex"));
        assert!(!same_path_text("a/b.tex", "a/c.tex"));
    }
}
