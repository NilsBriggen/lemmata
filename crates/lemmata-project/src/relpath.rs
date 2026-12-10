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
    pub fn join(&self, root: &Path) -> PathBuf {
        root.join(&self.0)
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
            return a.to_lowercase() == b.to_lowercase();
        }
        false
    }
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
}
