//! Machine-local chat thread persistence under `<app_data>/ai/sessions/<project-hash>/`
//! and trusted project instruction loading (`AGENTS.md`, `CLAUDE.md`).

use crate::types::Thread;
use std::path::{Path, PathBuf};

const MAX_INSTRUCTION_BYTES: u64 = 64 * 1024;
const MAX_THREADS_PER_PROJECT: usize = 50;
/// Thread files above this are skipped instead of parsed at project open.
const MAX_THREAD_BYTES: u64 = 4 * 1024 * 1024;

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
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
            .map(|path| {
                let meta = std::fs::metadata(&path).ok();
                let mtime = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(std::time::UNIX_EPOCH);
                let size = meta.map(|m| m.len()).unwrap_or(0);
                (mtime, size, path)
            })
            // A huge or corrupt file must not be read into memory at project open.
            .filter(|(_, size, _)| *size <= MAX_THREAD_BYTES)
            .collect();
        files.sort_by_key(|(mtime, _, _)| std::cmp::Reverse(*mtime));
        // Twice the cap as margin: mtime can disagree with `updated_unix_secs` (copied files).
        let mut threads = Vec::new();
        for (_, _, path) in files {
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
        lemmata_env::fs::write_atomic(&path, &json).map(|_| ())?;
        self.prune();
        Ok(())
    }

    /// Keeps the store at `MAX_THREADS_PER_PROJECT` files (oldest mtime first out), so
    /// thread files don't grow without bound.
    fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
            .filter_map(|path| {
                std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .map(|mtime| (mtime, path))
            })
            .collect();
        if files.len() <= MAX_THREADS_PER_PROJECT {
            return;
        }
        files.sort_by_key(|(mtime, _)| std::cmp::Reverse(*mtime));
        for (_, path) in files.into_iter().skip(MAX_THREADS_PER_PROJECT) {
            let _ = std::fs::remove_file(path);
        }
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
        std::fs::create_dir_all(&store.dir).unwrap();
        let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        // Files are seeded directly (not through `save`, which prunes) so `list`'s
        // parse window is exercised on a large store.
        let write_thread = |id: &str, updated: u64, secs: u64| {
            let json = serde_json::to_vec(&Thread::new(id, updated)).unwrap();
            let path = store.dir.join(format!("{id}.json"));
            std::fs::write(&path, json).unwrap();
            let f = std::fs::File::options().write(true).open(&path).unwrap();
            f.set_modified(base + std::time::Duration::from_secs(secs))
                .unwrap();
        };
        // 200 threads; file i has mtime i and updated_unix_secs i.
        for i in 0..200u64 {
            write_thread(&format!("t{i}"), i, i);
        }
        // Newest file by mtime is corrupt: it must be skipped, not cost a slot.
        std::fs::write(store.dir.join("broken.json"), "{not json").unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(store.dir.join("broken.json"))
            .unwrap();
        f.set_modified(base + std::time::Duration::from_secs(10_000))
            .unwrap();
        // Recently touched file with an older `updated_unix_secs` still sorts by the field.
        write_thread("touched", 5, 9_000);
        // Oldest mtime: past the parse window, so never read even though its field is newest.
        write_thread("old-file", 1_000_000, 0);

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
    fn save_prunes_old_threads_and_list_skips_oversized_files() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::for_project(tmp.path(), "/tmp/prune");
        let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        for i in 0..(MAX_THREADS_PER_PROJECT + 5) as u64 {
            let id = format!("t{i}");
            store.save(&Thread::new(&id, i)).unwrap();
            let path = store.dir.join(format!("{id}.json"));
            let f = std::fs::File::options().write(true).open(&path).unwrap();
            f.set_modified(base + std::time::Duration::from_secs(i))
                .unwrap();
        }
        let count = std::fs::read_dir(&store.dir).unwrap().count();
        assert_eq!(count, MAX_THREADS_PER_PROJECT);
        assert!(!store.dir.join("t0.json").exists(), "oldest pruned");
        assert!(store.dir.join("t54.json").exists(), "newest kept");

        // A thread file above the size cap is skipped, not parsed.
        std::fs::write(
            store.dir.join("huge.json"),
            vec![b'x'; (MAX_THREAD_BYTES + 1) as usize],
        )
        .unwrap();
        let listed = store.list();
        assert!(listed.iter().all(|t| t.id != "huge"));
        assert_eq!(listed.len(), MAX_THREADS_PER_PROJECT);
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
