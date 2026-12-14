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
use std::ffi::OsStr;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::path::Path;

/// A folder in the project tree: `None` is the project root, which no `FileKey` names
/// (a `RelPath` is never empty).
pub type FolderKey = Option<FileKey>;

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

    /// The key a text key names, or `None` when it isn't a project-relative path.
    ///
    /// The text key is decoded first (the NUL sentinel of a non-UTF-8 name), exactly like
    /// [`FileKey`]'s `Deserialize`, so a key read back from a map or a session file names the
    /// same file. Code taking paths from outside the app (AI tool arguments, legacy files)
    /// must use this instead of the panicking `From<&str>`.
    pub fn parse(text: &str) -> Option<Self> {
        RelPath::parse(decode_path_key(text)).map(Self::from_rel)
    }

    /// The exact project-relative path.
    pub fn rel(&self) -> &RelPath {
        &self.rel
    }

    /// The reversible text key: the path itself for UTF-8, a sentinel encoding otherwise.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The key of a tree entry, from its exact path.
    pub fn from_entry(e: &lemmata_project::Entry) -> Option<Self> {
        e.path_exact().map(Self::from_rel)
    }

    /// The file name, exactly.
    pub fn name(&self) -> &OsStr {
        self.rel.as_path().file_name().unwrap_or_default()
    }

    /// The folder holding this entry; `None` for a top-level one (the project root).
    pub fn parent(&self) -> FolderKey {
        self.rel
            .as_path()
            .parent()
            .and_then(RelPath::parse)
            .map(Self::from_rel)
    }

    /// `name` inside `folder` (`None` is the project root), or `None` when `name` is not a
    /// single plain component (`""`, `a/b`, `..`).
    pub fn in_folder(folder: FolderKey, name: &OsStr) -> Option<Self> {
        let name = Path::new(name);
        let mut components = name.components();
        if !matches!(components.next(), Some(std::path::Component::Normal(_)))
            || components.next().is_some()
        {
            return None;
        }
        let rel = match &folder {
            // `join_rel`, not `Path::join`: a `\` from Windows is not a project separator.
            Some(f) => f.rel.join_rel(name)?,
            None => RelPath::parse(name)?,
        };
        Some(Self::from_rel(rel))
    }

    /// Whether this is `other` or inside it (by path component, never by text prefix).
    pub fn starts_with(&self, other: &Self) -> bool {
        self.rel.as_path().starts_with(other.rel.as_path())
    }

    /// This path after `from` was renamed or moved to `to`.
    pub fn remap(&self, from: &Self, to: &Self) -> Self {
        if self == from {
            return to.clone();
        }
        match self.rel.as_path().strip_prefix(from.rel.as_path()) {
            Ok(rest) if !rest.as_os_str().is_empty() => to
                .rel
                .join_rel(rest)
                .map(Self::from_rel)
                .unwrap_or_else(|| self.clone()),
            _ => self.clone(),
        }
    }
}

/// A text key from inside the app (a tab, a session entry, a shell result): a UTF-8 path is
/// its own key, and the NUL sentinel of a non-UTF-8 name is decoded back to its exact path.
///
/// This still panics on a string that isn't project-relative: every remaining caller has an
/// exact key already. Code taking a path from outside the app (AI tool arguments, legacy
/// comment files, OS input) uses [`FileKey::parse`] and reports a bad path instead.
impl From<&str> for FileKey {
    fn from(text: &str) -> Self {
        Self::parse(text).expect("a tab key is a project-relative path")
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

impl AsRef<Path> for FileKey {
    fn as_ref(&self) -> &Path {
        self.rel.as_path()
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
        Self::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("{text:?} isn't a project path")))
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
        // So does the text-key conversion the save path uses (`&FileKey` -> `&str` -> key).
        assert_eq!(FileKey::from(key.as_str()), key);
    }

    #[test]
    fn folder_and_remap_keys_keep_forward_slashes() {
        let folder = FileKey::from("ch/sub");
        let k = FileKey::in_folder(Some(folder.clone()), OsStr::new("a.tex")).unwrap();
        assert_eq!(k.as_str(), "ch/sub/a.tex");
        assert!(!k.as_str().contains('\\'));
        let moved = k.remap(&folder, &FileKey::from("chapters/deep"));
        assert_eq!(moved.as_str(), "chapters/deep/a.tex");
        assert!(!moved.as_str().contains('\\'));
    }

    #[test]
    fn parse_decodes_a_text_key_and_rejects_a_path_outside_the_project() {
        let key = FileKey::from("ch/intro.tex");
        assert_eq!(FileKey::parse(key.as_str()), Some(key));
        for bad in [
            "",
            "/etc/passwd",
            "../outside.tex",
            "./main.tex",
            "ch/../../x.tex",
        ] {
            assert_eq!(FileKey::parse(bad), None, "{bad:?} must not be a key");
        }
    }

    #[test]
    fn an_old_session_string_deserializes_unchanged() {
        let key: FileKey = serde_json::from_str("\"main.tex\"").unwrap();
        assert_eq!(key, FileKey::from("main.tex"));
        assert!(serde_json::from_str::<FileKey>("\"../outside.tex\"").is_err());
    }
}
