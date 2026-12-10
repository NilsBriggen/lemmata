//! The app's identity for a project file: the exact path, plus a text form that can key maps.
//!
//! Open tabs, editors, viewers and the per-file pending state were keyed by `String`, the lossy
//! form of a path (`F10`). [`FileKey`] replaces it: it keeps the exact [`RelPath`] and the
//! reversible text key from [`lemmata_project::encode_path_key`]. A UTF-8 path is its own text,
//! so every existing `&str` call site and every session file written by an older version keeps
//! working, while a non-UTF-8 name is stored behind the NUL sentinel instead of collapsing onto
//! another file's name.

use lemmata_project::{RelPath, decode_path_key, encode_path_key};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Borrow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;

/// A project-relative file that keeps its exact bytes.
///
/// Both `Borrow<str>` and `Borrow<String>` are sound despite the `PathBuf` inside: equality and
/// hashing use only [`FileKey::as_str`], the reversible text key, so a `HashMap<FileKey, _>` can
/// still be queried with the `&str`/`&String` an old call site passes.
#[derive(Clone, Debug)]
pub struct FileKey {
    rel: RelPath,
    text: String,
}

impl FileKey {
    /// The key for an exact project-relative path.
    pub fn from_rel(rel: RelPath) -> Self {
        let text = encode_path_key(rel.as_path());
        Self { rel, text }
    }

    /// The exact project-relative path.
    pub fn rel(&self) -> &RelPath {
        &self.rel
    }

    /// The reversible text key: the path itself for UTF-8, a sentinel encoding otherwise.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

/// A UTF-8 string is a project-relative path in every current caller (tree entries, session
/// entries, shell results); an absolute or empty one would be a bug, and is rejected loudly
/// instead of being silently stored under a different key.
impl From<&str> for FileKey {
    fn from(text: &str) -> Self {
        Self::from_rel(RelPath::parse(text).expect("a tab key is a project-relative path"))
    }
}

impl From<String> for FileKey {
    fn from(text: String) -> Self {
        Self::from(text.as_str())
    }
}

impl From<&String> for FileKey {
    fn from(text: &String) -> Self {
        Self::from(text.as_str())
    }
}

impl From<RelPath> for FileKey {
    fn from(rel: RelPath) -> Self {
        Self::from_rel(rel)
    }
}

impl From<&RelPath> for FileKey {
    fn from(rel: &RelPath) -> Self {
        Self::from_rel(rel.clone())
    }
}

impl Borrow<str> for FileKey {
    fn borrow(&self) -> &str {
        &self.text
    }
}

impl Borrow<String> for FileKey {
    fn borrow(&self) -> &String {
        &self.text
    }
}

impl Deref for FileKey {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl AsRef<str> for FileKey {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

impl PartialEq for FileKey {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl Eq for FileKey {}

impl PartialEq<str> for FileKey {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for FileKey {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl PartialEq<String> for FileKey {
    fn eq(&self, other: &String) -> bool {
        self.text == *other
    }
}

impl Hash for FileKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Must match `str`'s hash for `Borrow<str>` to be sound.
        self.text.hash(state);
    }
}

impl PartialOrd for FileKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FileKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.text.cmp(&other.text)
    }
}

/// A label, never a path: invalid bytes are shown as `\xNN` so two look-alike names differ.
impl fmt::Display for FileKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.rel.display_escaped())
    }
}

impl Serialize for FileKey {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for FileKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        let path = decode_path_key(&text);
        let rel = RelPath::parse(&path)
            .ok_or_else(|| serde::de::Error::custom(format!("{text:?} isn't a project path")))?;
        Ok(Self::from_rel(rel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;

    #[test]
    fn a_utf8_path_is_its_own_key_and_old_lookups_still_work() {
        let key = FileKey::from("ch/intro.tex");
        assert_eq!(key.as_str(), "ch/intro.tex");
        assert_eq!(key.rel().as_path(), Path::new("ch/intro.tex"));
        assert_eq!(key.to_string(), "ch/intro.tex");
        let mut map = HashMap::new();
        map.insert(key.clone(), 1);
        assert_eq!(map.get("ch/intro.tex"), Some(&1));
        let owned = "ch/intro.tex".to_owned();
        assert_eq!(map.get(&owned), Some(&1));
        assert_eq!(map.get(&key), Some(&1));
        assert_eq!(map.get("ch/other.tex"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_name_keeps_its_bytes_and_never_collides_with_the_lossy_name() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let exact = RelPath::parse(Path::new(OsStr::from_bytes(b"ch/bad\xff.tex"))).unwrap();
        let key = FileKey::from_rel(exact);
        assert_eq!(
            key.rel().as_path().as_os_str().as_bytes(),
            b"ch/bad\xff.tex"
        );
        assert!(key.as_str().starts_with('\0'));
        assert_eq!(key.to_string(), "ch/bad\\xff.tex");
        let mut map = HashMap::new();
        map.insert(key.clone(), 1);
        // The lossy name is a different key, so a save can never land in the wrong file.
        assert_eq!(map.get("ch/bad\u{fffd}.tex"), None);
        assert_eq!(map.get(key.as_str()), Some(&1));
        // Serde round-trips it exactly.
        let json = serde_json::to_string(&key).unwrap();
        let back: FileKey = serde_json::from_str(&json).unwrap();
        assert_eq!(back, key);
    }

    #[test]
    fn an_old_session_string_deserializes_unchanged() {
        let key: FileKey = serde_json::from_str("\"main.tex\"").unwrap();
        assert_eq!(key, FileKey::from("main.tex"));
        assert!(serde_json::from_str::<FileKey>("\"../outside.tex\"").is_err());
    }
}
