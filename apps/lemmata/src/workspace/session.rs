//! Where you left off, per project (session.ts): open tabs, the active file, its cursor line and
//! the PDF position. Stored like tauri-plugin-store did, in `sessions.json` keyed by project root,
//! so sessions from the Tauri app carry over.

use crate::paths::FileKey;
use crate::store::Dirs;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub tabs: Vec<FileKey>,
    pub active: Option<FileKey>,
    pub line: usize,
    /// Folders collapsed in the file tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<Vec<FileKey>>,
    /// Tabs that stay put at the left and can't be closed by accident.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<Vec<FileKey>>,
    /// Folded sections per file, as the line numbers of their first lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folds: Option<BTreeMap<FileKey, Vec<usize>>>,
    /// `{ fit: "width" | "page" | number, scroll }`; kept as it was written.
    #[serde(default)]
    pub pdf: Value,
}

fn path(dirs: &Dirs) -> std::path::PathBuf {
    dirs.config.join("sessions.json")
}

/// The sessions file: an empty map when there is none yet, and None when there is one that can't
/// be read (saving over it would drop every other project's session).
fn read_all(dirs: &Dirs) -> Option<serde_json::Map<String, Value>> {
    match lemmata_env::fs::read(path(dirs)) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(all)) => Some(all),
            _ => {
                // The next save writes a new file: what is there stays as sessions.json.bak.
                crate::store::backup_unreadable(&path(dirs));
                Some(Default::default())
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Default::default()),
        Err(_) => None,
    }
}

/// `sessions.json.lock` for the length of one read-modify-write, so two windows don't each write
/// the file from what they read before the other saved.
struct Lock(Option<std::path::PathBuf>);

impl Lock {
    fn take(dirs: &Dirs) -> Self {
        let p = dirs.config.join("sessions.json.lock");
        if std::fs::create_dir_all(&dirs.config).is_err() {
            return Self(None);
        }
        for _ in 0..20 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
            {
                Ok(_) => return Self(Some(p)),
                // A window that crashed mid-save must not block the others forever.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > std::time::Duration::from_secs(10));
                    if stale {
                        let _ = std::fs::remove_file(&p);
                        continue;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => return Self(None),
            }
        }
        Self(None)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The key is the root's reversible text form (the path itself when UTF-8), so
/// sessions.json written by an older version still match.
pub fn load(dirs: &Dirs, root: &Path) -> Option<Session> {
    let key = lemmata_project::encode_path_key(root);
    serde_json::from_value(read_all(dirs)?.get(&key)?.clone()).ok()
}

/// Not remembering a session is harmless, so failures are ignored; a file that can't be read is
/// left alone rather than replaced with only this project.
pub fn save(dirs: &Dirs, root: &Path, session: &Session) {
    let _lock = Lock::take(dirs);
    let Some(mut all) = read_all(dirs) else {
        return;
    };
    all.insert(
        lemmata_project::encode_path_key(root),
        serde_json::to_value(session).unwrap_or(Value::Null),
    );
    let p = path(dirs);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = lemmata_env::fs::write_atomic(
        &p,
        &serde_json::to_vec_pretty(&Value::Object(all)).unwrap_or_default(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_reads_the_svelte_format() {
        let dir = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: dir.path().into(),
            data: dir.path().into(),
            cache: dir.path().into(),
        };
        std::fs::write(
            dir.path().join("sessions.json"),
            r#"{"/p": {"tabs": ["main.tex"], "active": "main.tex", "line": 7, "pdf": {"fit": "width", "scroll": 0}}}"#,
        )
        .unwrap();
        let s = load(&dirs, std::path::Path::new("/p")).unwrap();
        assert_eq!(
            (s.tabs.as_slice(), s.active.as_deref(), s.line),
            ([FileKey::from("main.tex")].as_slice(), Some("main.tex"), 7)
        );
        let mut s2 = s.clone();
        s2.pinned = Some(vec!["main.tex".into()]);
        save(&dirs, std::path::Path::new("/q"), &s2);
        assert_eq!(load(&dirs, std::path::Path::new("/q")), Some(s2));
        assert_eq!(
            load(&dirs, std::path::Path::new("/p")),
            Some(s),
            "other projects' sessions stay"
        );
        assert_eq!(load(&dirs, std::path::Path::new("/none")), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_tab_round_trips_exactly() {
        use lemmata_project::RelPath;
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let dir = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: dir.path().into(),
            data: dir.path().into(),
            cache: dir.path().into(),
        };
        let bad =
            RelPath::parse(std::path::Path::new(OsStr::from_bytes(b"ch/bad\xff.tex"))).unwrap();
        let s = Session {
            tabs: vec![bad.clone().into()],
            active: Some(bad.into()),
            line: 2,
            ..Default::default()
        };
        save(&dirs, std::path::Path::new("/p"), &s);
        let back = load(&dirs, std::path::Path::new("/p")).unwrap();
        assert_eq!(back.tabs, s.tabs);
        assert_eq!(back.active, s.active);
        assert_eq!(
            back.tabs[0].rel().as_path().as_os_str().as_bytes(),
            b"ch/bad\xff.tex",
            "the exact bytes survive the text-only sessions file"
        );
    }

    #[test]
    fn an_unreadable_file_is_kept_aside_before_it_is_replaced() {
        let dir = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: dir.path().into(),
            data: dir.path().into(),
            cache: dir.path().into(),
        };
        std::fs::write(dir.path().join("sessions.json"), r#"{"/a": {},}"#).unwrap();
        save(&dirs, std::path::Path::new("/b"), &Session::default());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("sessions.json.bak")).unwrap(),
            r#"{"/a": {},}"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_is_not_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: dir.path().into(),
            data: dir.path().into(),
            cache: dir.path().into(),
        };
        let file = dir.path().join("sessions.json");
        let original =
            r#"{"/a": {"tabs": ["main.tex"], "active": "main.tex", "line": 3, "pdf": null}}"#;
        std::fs::write(&file, original).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&file).is_ok() {
            // Running as root: permissions don't keep it from being read.
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            return;
        }
        save(&dirs, std::path::Path::new("/b"), &Session::default());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            original,
            "another project's session must not be dropped"
        );
    }
}
