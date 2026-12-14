//! Exact path-to-text encodings for persisted stores and UI boundaries.
//!
//! JSON object keys and TOML values are text: a path that isn't valid UTF-8 cannot be
//! written there as-is. Two shapes are used:
//!
//! - A *sibling field*: keep the old lossy `path: String` for old readers and add
//!   `path_os: Option<String>` ([`path_os`] / [`path_from`]) holding the exact encoding.
//! - A *map key*: [`encode_path_key`] leaves a plain UTF-8 key alone and prefixes anything
//!   else with a NUL sentinel (NUL can never appear in a real path), so old files keep
//!   loading and old readers simply see a key they never look up.
//!
//! A UTF-8 path is always stored as itself, so every file written by an older version
//! deserializes unchanged.

use std::path::{Path, PathBuf};

/// Prefix for an encoded non-UTF-8 key on Unix (base64 of the raw bytes).
#[cfg(unix)]
const KEY_UNIX: &str = "\0b64:";
/// Prefix for an encoded non-UTF-8 key on Windows (base64 of the UTF-16 code units).
#[cfg(windows)]
const KEY_WIDE: &str = "\0u16:";

#[cfg(unix)]
fn os_bytes(os: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    os.as_bytes().to_vec()
}

#[cfg(unix)]
fn os_from_wide(bytes: &[u8]) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes.to_vec()))
}

#[cfg(windows)]
fn os_bytes(os: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    os.encode_wide().flat_map(u16::to_le_bytes).collect()
}

#[cfg(windows)]
fn os_from_wide(bytes: &[u8]) -> Option<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    (units.len() * 2 == bytes.len()).then(|| std::ffi::OsString::from_wide(&units))
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}

/// A path as a text key: the path itself when it is UTF-8, else a NUL-sentinel encoding
/// that [`decode_path_key`] reverses exactly.
pub fn encode_path_key(path: &Path) -> String {
    if let Some(text) = path.to_str() {
        return text.to_owned();
    }
    #[cfg(windows)]
    let prefix = KEY_WIDE;
    #[cfg(not(windows))]
    let prefix = KEY_UNIX;
    format!("{prefix}{}", b64(&os_bytes(path.as_os_str())))
}

/// The path [`encode_path_key`] encoded, or a plain key read as a path.
///
/// A sentinel written on the other platform is left as the plain key: its bytes mean
/// something else here, and guessing could name a different file.
pub fn decode_path_key(key: &str) -> PathBuf {
    #[cfg(windows)]
    let rest = key.strip_prefix(KEY_WIDE);
    #[cfg(not(windows))]
    let rest = key.strip_prefix(KEY_UNIX);
    if let Some(os) = rest.and_then(unb64).and_then(|b| os_from_wide(&b)) {
        return PathBuf::from(os);
    }
    PathBuf::from(key)
}

/// Whether `key` is a plain (already UTF-8) path key.
pub fn path_key_is_plain(key: &str) -> bool {
    !key.starts_with('\0')
}

/// The exact encoding of `path` for a `path_os` sibling field: `None` when `path` is UTF-8
/// (the old `path: String` field already holds it).
pub fn path_os(path: &Path) -> Option<String> {
    path.to_str().is_none().then(|| encode_path_key(path))
}

/// The path a `(path, path_os)` pair names: the exact encoding when present, else the old
/// lossy field (which is exact for everything written by an old version).
pub fn path_from(path: &str, path_os: Option<&str>) -> PathBuf {
    match path_os {
        Some(exact) => decode_path_key(exact),
        None => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_utf8_keys_round_trip_unchanged() {
        let p = Path::new("/home/u/thèse/main.tex");
        let key = encode_path_key(p);
        assert_eq!(key, "/home/u/thèse/main.tex");
        assert_eq!(decode_path_key(&key), p);
        assert!(path_key_is_plain(&key));
        assert_eq!(path_os(p), None);
        assert_eq!(path_from(&key, None), p);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_key_round_trips_through_the_sentinel() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let p = PathBuf::from(OsStr::from_bytes(b"/home/u/caf\xe9/\xff.tex"));
        let key = encode_path_key(&p);
        assert!(key.starts_with(KEY_UNIX), "{key:?}");
        assert!(!path_key_is_plain(&key));
        assert_eq!(decode_path_key(&key), p);

        let exact = path_os(&p).unwrap();
        assert_eq!(path_from(&p.to_string_lossy(), Some(&exact)), p);
        // An old reader only sees the lossy field, which still names a file-shaped path.
        assert_eq!(
            path_from(&p.to_string_lossy(), None),
            Path::new("/home/u/caf\u{fffd}/\u{fffd}.tex")
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_lone_surrogate_key_round_trips_through_the_sentinel() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        // An unpaired surrogate can't be a `str`, only a UTF-16 name.
        let p = PathBuf::from(OsString::from_wide(&[0xD800, b'x' as u16]));
        let key = encode_path_key(&p);
        assert!(key.starts_with(KEY_WIDE));
        assert_eq!(decode_path_key(&key), p);
    }
}
