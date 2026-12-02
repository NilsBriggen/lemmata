//! Machine-local chat thread persistence under `<app_data>/ai/sessions/<project-hash>/`
//! and trusted project instruction loading (`AGENTS.md`, `CLAUDE.md`).

use crate::types::Thread;
use std::path::{Path, PathBuf};

const MAX_INSTRUCTION_BYTES: u64 = 64 * 1024;
const MAX_THREADS_PER_PROJECT: usize = 50;

pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    /// Creates a store rooted at `<app_data>/ai/sessions/<fnv1a(project_trust_key)>/`.
    pub fn for_project(app_data_dir: &Path, project_trust_key: &str) -> Self {
        let hash = fnv1a_64(project_trust_key.as_bytes());
        let dir = app_data_dir
            .join("ai")
            .join("sessions")
            .join(format!("{hash:016x}"));
        Self { dir }
    }

    pub fn list(&self) -> Vec<Thread> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        // Newest files first by mtime, so only a few are parsed at project open.
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
            .map(|path| {
                let mtime = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                (mtime, path)
            })
            .collect();
        files.sort_by_key(|(mtime, _)| std::cmp::Reverse(*mtime));
        // Twice the cap as margin: mtime can disagree with `updated_unix_secs` (copied files).
        let mut threads = Vec::new();
        for (_, path) in files {
            if threads.len() >= 2 * MAX_THREADS_PER_PROJECT {
                break;
            }
            if let Ok(raw) = std::fs::read_to_string(&path)
                && let Ok(t) = serde_json::from_str::<Thread>(&raw)
            {
                threads.push(t);
            }
        }
        threads.sort_by_key(|a| std::cmp::Reverse(a.updated_unix_secs));
        threads.truncate(MAX_THREADS_PER_PROJECT);
        threads
    }

    pub fn save(&self, thread: &Thread) -> std::io::Result<()> {
        if !is_safe_id(&thread.id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid thread id",
            ));
        }
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("{}.json", thread.id));
        let json = serde_json::to_vec_pretty(thread)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        lemmata_env::fs::write_atomic(&path, &json).map(|_| ())
    }

    pub fn delete(&self, thread_id: &str) {
        if !is_safe_id(thread_id) {
            return;
        }
        let path = self.dir.join(format!("{thread_id}.json"));
        let _ = std::fs::remove_file(path);
    }
}

/// Reads project-level AI instructions (`AGENTS.md`, `CLAUDE.md`) ONLY when `trusted == true`.
/// In Restricted projects this always returns `None` to prevent prompt injection from untrusted folders.
pub fn read_project_instructions(project_root: &Path, trusted: bool) -> Option<String> {
    if !trusted {
        return None;
    }
    let mut parts = Vec::new();
    for name in ["AGENTS.md", "CLAUDE.md"] {
        if let Ok(text) = lemmata_env::fs::read_project_text(
            project_root,
            trusted,
            Path::new(name),
            MAX_INSTRUCTION_BYTES,
        ) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                parts.push(format!("### {name}\n{trimmed}"));
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Message;

    #[test]
    fn roundtrip_session_persistence() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::for_project(tmp.path(), "/tmp/my-thesis");
        let mut t = Thread::new("thread-1", 100);
        t.title = "Fix equations".into();
        t.messages.push(Message::user("hello", vec![]));
        store.save(&t).unwrap();

        let listed = store.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title, "Fix equations");

        store.delete("thread-1");
        assert!(store.list().is_empty());
    }

    #[test]
    fn list_parses_only_the_newest_files_but_still_returns_fifty_valid_threads() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::for_project(tmp.path(), "/tmp/many");
        let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let set_mtime = |id: &str, secs: u64| {
            let f = std::fs::File::options()
                .write(true)
                .open(store.dir.join(format!("{id}.json")))
                .unwrap();
            f.set_modified(base + std::time::Duration::from_secs(secs))
                .unwrap();
        };
        // 200 threads; file i has mtime i and updated_unix_secs i.
        for i in 0..200u64 {
            let id = format!("t{i}");
            store.save(&Thread::new(&id, i)).unwrap();
            set_mtime(&id, i);
        }
        // Newest file by mtime is corrupt: it must be skipped, not cost a slot.
        std::fs::write(store.dir.join("broken.json"), "{not json").unwrap();
        set_mtime("broken", 10_000);
        // Recently touched file with an older `updated_unix_secs` still sorts by the field.
        store.save(&Thread::new("touched", 5)).unwrap();
        set_mtime("touched", 9_000);

        // Oldest mtime: past the parse window, so never read even though its field is newest.
        store.save(&Thread::new("old-file", 1_000_000)).unwrap();
        set_mtime("old-file", 0);

        let listed = store.list();
        assert_eq!(listed.len(), MAX_THREADS_PER_PROJECT);
        assert!(
            listed.iter().all(|t| t.id != "old-file"),
            "only the newest files are parsed"
        );
        let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids[0], "t199");
        assert_eq!(ids[49], "t150");
        assert!(
            !ids.contains(&"touched"),
            "sorted by updated_unix_secs, not mtime"
        );
    }

    #[test]
    fn instructions_blocked_when_untrusted() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("AGENTS.md"), "Use amsmath.").unwrap();
        assert!(read_project_instructions(tmp.path(), false).is_none());
        let text = read_project_instructions(tmp.path(), true).unwrap();
        assert!(text.contains("Use amsmath."));
    }
}
