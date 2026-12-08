//! Spell-check commands. The dictionary loads in milliseconds, so it's
//! loaded on demand when the language changes. Bundled dictionaries are
//! looked up first, then the ones downloaded into the app data folder.
//!
//! Concurrency & caching (`WR-8`, `WR-9`):
//! - Dictionary lookups (`spell_check`, `spell_check_flags`, `spell_suggest`) run concurrently
//!   under a shared `RwLock::read()` lock; only language switches and word mutations take
//!   `RwLock::write()`.
//! - Bounded two-generation swap caches (`TwoGenCache`) prevent cliff-eviction storms.
//! - User-global words persist in `<app_data>/personal.dic` (UTF-8, LF, sorted, 1 word/line) via
//!   re-read + explicit add/remove delta + `lemmata_env::fs::write_atomic` so deleting a word in
//!   one window is never resurrected by another window.
//! - `words_version: AtomicU64` increments on every dictionary or personal/project word change so
//!   UI callers can perform O(1) version checks per frame.

use crate::{CmdResult, LockSafe, Shell};
use lemmata_spell::{Available, Speller};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Explicit per-generation entry cap for the spell verdict cache (max `2 * CHECK_CACHE_CAP` entries).
pub const CHECK_CACHE_CAP: usize = 8_192;
/// Explicit per-generation entry cap for the suggestion cache (max `2 * SUGGEST_CACHE_CAP` entries).
pub const SUGGEST_CACHE_CAP: usize = 64;
const PERSONAL_DIC_FILE: &str = "personal.dic";
const SUGGEST_QUEUE_CAP: usize = 16;

/// Serializes in-process read-modify-write updates to `<app_data>/personal.dic`.
static PERSONAL_DIC_LOCK: Mutex<()> = Mutex::new(());

fn bundled_dir(state: &Shell) -> CmdResult<PathBuf> {
    Ok(state.dirs.resources.join("dictionaries"))
}

fn downloaded_dir(state: &Shell) -> CmdResult<PathBuf> {
    Ok(state.dirs.data.join("dictionaries"))
}

/// Bounded two-generation swap cache (`WR-9`): eliminates cliff-eviction storms by rotating
/// `active` into `warm` whenever `active` reaches `cap_per_gen`.
#[derive(Debug, Clone)]
pub struct TwoGenCache<K, V> {
    active: HashMap<K, V>,
    warm: HashMap<K, V>,
    cap_per_gen: usize,
}

impl<K: Eq + Hash, V> TwoGenCache<K, V> {
    pub fn new(cap_per_gen: usize) -> Self {
        Self {
            active: HashMap::new(),
            warm: HashMap::new(),
            cap_per_gen: cap_per_gen.max(1),
        }
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        self.active.get(key).or_else(|| self.warm.get(key))
    }

    pub fn insert(&mut self, key: K, value: V) {
        if self.active.len() >= self.cap_per_gen && !self.active.contains_key(&key) {
            self.warm = std::mem::take(&mut self.active);
        }
        self.active.insert(key, value);
    }

    pub fn clear(&mut self) {
        self.active.clear();
        self.warm.clear();
    }

    pub fn len(&self) -> usize {
        self.active.len() + self.warm.len()
    }

    pub fn is_empty(&self) -> bool {
        self.active.is_empty() && self.warm.is_empty()
    }

    pub fn cap_per_gen(&self) -> usize {
        self.cap_per_gen
    }
}

struct SpellerInner {
    active_lang: Option<String>,
    /// Small 2-entry LRU cache of loaded dictionaries so bilingual projects and personal-word
    /// updates never reload `.aff`/`.dic` from disk.
    cache: Vec<(String, Speller)>,
    user_words: Vec<String>,
    project_words: Vec<String>,
    /// Bounded 2-generation verdict cache for the active language + word sets.
    check_cache: Mutex<TwoGenCache<String, bool>>,
    /// Bounded 2-generation suggestion cache for the active language + word sets.
    suggest_cache: Mutex<TwoGenCache<String, Vec<String>>>,
}

impl SpellerInner {
    fn new() -> Self {
        Self {
            active_lang: None,
            cache: Vec::new(),
            user_words: Vec::new(),
            project_words: Vec::new(),
            check_cache: Mutex::new(TwoGenCache::new(CHECK_CACHE_CAP)),
            suggest_cache: Mutex::new(TwoGenCache::new(SUGGEST_CACHE_CAP)),
        }
    }

    fn active(&self) -> Option<&Speller> {
        let lang = self.active_lang.as_deref()?;
        self.cache.iter().find(|(l, _)| l == lang).map(|(_, s)| s)
    }

    fn active_mut(&mut self) -> Option<&mut Speller> {
        let lang = self.active_lang.as_deref()?;
        self.cache
            .iter_mut()
            .find(|(l, _)| l == lang)
            .map(|(_, s)| s)
    }

    fn clear_caches(&self) {
        self.check_cache.lock_safe().clear();
        self.suggest_cache.lock_safe().clear();
    }
}

pub(crate) struct SpellerState {
    /// Cloned in O(1) out of the outer `Shell.speller` mutex so readers (`spell_check`,
    /// `spell_check_flags`, `spell_suggest`) run concurrently under `RwLock::read()`.
    inner: Arc<RwLock<SpellerInner>>,
    /// Bumped on every dictionary switch, user-word delta, or project-word update (`WR-9`).
    words_version: Arc<AtomicU64>,
}

impl Default for SpellerState {
    fn default() -> Self {
        Self {
            inner: Arc::new(RwLock::new(SpellerInner::new())),
            words_version: Arc::new(AtomicU64::new(0)),
        }
    }
}

fn read_safe<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write_safe<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

fn clean_word(word: &str) -> CmdResult<&str> {
    let w = word.trim();
    if w.is_empty() {
        return Err("Dictionary word cannot be empty.".into());
    }
    if w.chars().any(char::is_control) {
        return Err("Dictionary word cannot contain control characters.".into());
    }
    Ok(w)
}

/// Reads `<app_data>/personal.dic` as a sorted, deduplicated word list (empty if absent).
fn read_personal_dic(path: &Path) -> CmdResult<Vec<String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Could not read personal dictionary: {e}")),
    };
    let set: BTreeSet<String> = text
        .lines()
        .map(str::trim)
        .filter(|w| !w.is_empty() && !w.chars().any(char::is_control))
        .map(ToOwned::to_owned)
        .collect();
    Ok(set.into_iter().collect())
}

/// Re-reads `path`, applies explicit `add`/`remove` deltas, sorts, and atomically writes UTF-8
/// LF (1 word/line) via `lemmata_env::fs::write_atomic` (`WR-8`). Because only explicit deltas are
/// applied to the freshly read disk file, a word deleted in another window is never resurrected.
fn apply_personal_dic_delta(path: &Path, add: &[&str], remove: &[&str]) -> CmdResult<Vec<String>> {
    let mut cleaned_add = Vec::with_capacity(add.len());
    for &w in add {
        cleaned_add.push(clean_word(w)?);
    }
    let cleaned_remove: Vec<&str> = remove
        .iter()
        .map(|w| w.trim())
        .filter(|w| !w.is_empty())
        .collect();

    let _guard = PERSONAL_DIC_LOCK.lock_safe();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(crate::err)?;
    }
    let mut words: BTreeSet<String> = read_personal_dic(path)?.into_iter().collect();
    for w in cleaned_remove {
        words.remove(w);
    }
    for w in cleaned_add {
        words.insert(w.to_owned());
    }
    let mut out = String::new();
    for w in &words {
        out.push_str(w);
        out.push('\n');
    }
    lemmata_env::fs::write_atomic(path, out.as_bytes()).map_err(crate::err)?;
    Ok(words.into_iter().collect())
}

type SuggestCallback = Box<dyn FnOnce(Vec<String>) + Send + 'static>;

struct SuggestRequest {
    shell: Arc<Shell>,
    word: String,
    on_done: SuggestCallback,
}

/// Single persistent worker pool for background `spell_suggest` lookups (`WR-9`, `WR-10`),
/// avoiding spawning a raw OS thread on every right-click / quick-fix invocation.
struct SuggestPool {
    queue: Mutex<VecDeque<SuggestRequest>>,
    cv: Condvar,
}

impl SuggestPool {
    fn global() -> &'static Arc<Self> {
        static POOL: OnceLock<Arc<SuggestPool>> = OnceLock::new();
        POOL.get_or_init(|| {
            let pool = Arc::new(SuggestPool {
                queue: Mutex::new(VecDeque::new()),
                cv: Condvar::new(),
            });
            let worker_pool = Arc::clone(&pool);
            let _ = std::thread::Builder::new()
                .name("lemmata-spell-suggest".into())
                .spawn(move || {
                    loop {
                        let req = {
                            let mut q = worker_pool.queue.lock_safe();
                            while q.is_empty() {
                                q = worker_pool.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                            }
                            q.pop_front()
                        };
                        if let Some(req) = req {
                            let res =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    req.shell.spell_suggest(req.word)
                                }))
                                .unwrap_or_default();
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                (req.on_done)(res);
                            }));
                        }
                    }
                });
            pool
        })
    }

    fn submit(&self, req: SuggestRequest) {
        let dropped = {
            let mut q = self.queue.lock_safe();
            let dropped = if q.len() >= SUGGEST_QUEUE_CAP {
                q.pop_front()
            } else {
                None
            };
            q.push_back(req);
            self.cv.notify_one();
            dropped
        };
        if let Some(old) = dropped {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (old.on_done)(Vec::new());
            }));
        }
    }
}

impl Shell {
    fn speller_handles(&self) -> (Arc<RwLock<SpellerInner>>, Arc<AtomicU64>) {
        let s = self.speller.lock_safe();
        (Arc::clone(&s.inner), Arc::clone(&s.words_version))
    }

    /// Path to the user-global personal dictionary (`<app_data>/personal.dic`).
    pub fn personal_dic_path(&self) -> PathBuf {
        self.dirs.data.join(PERSONAL_DIC_FILE)
    }

    /// Monotonic version counter bumped whenever the loaded dictionary, user personal words,
    /// or project words change (`WR-9`). Lock-free O(1) for per-frame UI checks.
    pub fn spell_words_version(&self) -> u64 {
        let (_, ver) = self.speller_handles();
        ver.load(Ordering::Acquire)
    }

    /// Every language with whether it can be used now or needs a download.
    pub fn spell_available(&self) -> CmdResult<Vec<Available>> {
        Ok(lemmata_spell::available(
            &bundled_dir(self)?,
            &downloaded_dir(self)?,
        ))
    }

    /// Downloads a dictionary (checksum-verified) into the app data folder.
    pub async fn spell_download(&self, code: String) -> CmdResult<()> {
        lemmata_spell::download(&downloaded_dir(self)?, &code)
            .await
            .map_err(crate::err)
    }

    /// Downloads a dictionary with streaming chunked SHA-256 verification and progress callbacks
    /// (`on_progress(downloaded_bytes, total_bytes)`).
    pub async fn spell_download_with_progress(
        &self,
        code: String,
        on_progress: impl Fn(u64, Option<u64>) + Send + Sync,
    ) -> CmdResult<()> {
        lemmata_spell::download_with_progress(&downloaded_dir(self)?, &code, on_progress)
            .await
            .map_err(crate::err)
    }

    /// Reads the user-global personal dictionary from `<app_data>/personal.dic`.
    pub fn spell_user_words(&self) -> CmdResult<Vec<String>> {
        read_personal_dic(&self.personal_dic_path())
    }

    pub fn spell_set_language(&self, lang: String, words: Vec<String>) -> CmdResult<()> {
        let (lock, version) = self.speller_handles();
        if lang == "off" {
            let mut slot = write_safe(&lock);
            slot.active_lang = None;
            slot.project_words = words;
            slot.clear_caches();
            version.fetch_add(1, Ordering::Release);
            return Ok(());
        }
        // Re-read `<app_data>/personal.dic` so edits from another window are picked up cleanly.
        let user_words = read_personal_dic(&self.personal_dic_path()).unwrap_or_default();
        // Fast path: reuse an already-loaded dictionary for this language and update word sets
        // in place (zero `.aff`/`.dic` disk I/O when adding a word or switching between 2 langs).
        {
            let mut slot = write_safe(&lock);
            if let Some(pos) = slot.cache.iter().position(|(l, _)| l == &lang) {
                let mut entry = slot.cache.remove(pos);
                entry.1.set_user_words(user_words.iter().cloned());
                entry.1.set_project_words(words.iter().cloned());
                slot.cache.insert(0, entry);
                slot.active_lang = Some(lang);
                slot.user_words = user_words;
                slot.project_words = words;
                slot.clear_caches();
                version.fetch_add(1, Ordering::Release);
                return Ok(());
            }
        }
        let (bundled, downloaded) = (bundled_dir(self)?, downloaded_dir(self)?);
        // Loaded before the write lock is taken: concurrent readers keep running during disk load.
        let mut speller = Speller::load(&[&bundled, &downloaded], &lang).map_err(crate::err)?;
        speller.set_user_words(user_words.iter().cloned());
        speller.set_project_words(words.iter().cloned());
        let mut slot = write_safe(&lock);
        slot.cache.retain(|(l, _)| l != &lang);
        slot.cache.insert(0, (lang.clone(), speller));
        slot.cache.truncate(2);
        slot.active_lang = Some(lang);
        slot.user_words = user_words;
        slot.project_words = words;
        slot.clear_caches();
        version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// The words from `words` that are misspelled. Runs under a shared `RwLock::read()`.
    pub fn spell_check(&self, words: Vec<String>) -> Vec<String> {
        let flags = self.spell_check_flags(&words);
        words
            .into_iter()
            .zip(flags)
            .filter_map(|(w, ok)| (!ok).then_some(w))
            .collect()
    }

    /// `true` for each word in `words` that is correctly spelled.
    /// Runs under a shared `RwLock::read()` with a bounded 2-generation swap cache (`WR-9`).
    pub fn spell_check_flags(&self, words: &[String]) -> Vec<bool> {
        let (lock, _) = self.speller_handles();
        let slot = read_safe(&lock);
        let Some(speller) = slot.active() else {
            return vec![true; words.len()];
        };
        let mut results = vec![true; words.len()];
        let mut misses: Vec<(usize, &str)> = Vec::new();
        {
            let cache = slot.check_cache.lock_safe();
            for (idx, w) in words.iter().enumerate() {
                if let Some(&ok) = cache.get(w) {
                    results[idx] = ok;
                } else {
                    misses.push((idx, w.as_str()));
                }
            }
        }
        if misses.is_empty() {
            return results;
        }
        // Run Hunspell checks WITHOUT holding the cache mutex so concurrent readers run freely.
        let computed: Vec<(usize, &str, bool)> = misses
            .into_iter()
            .map(|(idx, w)| (idx, w, speller.check(w)))
            .collect();
        {
            let mut cache = slot.check_cache.lock_safe();
            for &(idx, w, ok) in &computed {
                results[idx] = ok;
                cache.insert(w.to_owned(), ok);
            }
        }
        results
    }

    /// Spelling suggestions for `word`. Runs under a shared `RwLock::read()` with a bounded
    /// 2-generation suggestion cache so it never blocks on concurrent `spell_check_flags` (`WR-9`).
    pub fn spell_suggest(&self, word: String) -> Vec<String> {
        let (lock, _) = self.speller_handles();
        let slot = read_safe(&lock);
        let Some(speller) = slot.active() else {
            return Vec::new();
        };
        if let Some(hit) = slot.suggest_cache.lock_safe().get(&word).cloned() {
            return hit;
        }
        let suggestions = speller.suggest(&word);
        slot.suggest_cache
            .lock_safe()
            .insert(word, suggestions.clone());
        suggestions
    }

    /// Runs `spell_suggest` on a shared persistent worker thread (zero per-call OS thread spawns)
    /// and invokes `on_done` with the results (`WR-9`, `WR-10`).
    pub fn spell_suggest_pooled(
        self: &Arc<Self>,
        word: String,
        on_done: impl FnOnce(Vec<String>) + Send + 'static,
    ) {
        SuggestPool::global().submit(SuggestRequest {
            shell: Arc::clone(self),
            word,
            on_done: Box::new(on_done),
        });
    }

    /// Async helper running `spell_suggest` on Tokio's blocking pool (`WR-9`).
    pub async fn spell_suggest_async(self: &Arc<Self>, word: String) -> Vec<String> {
        let shell = Arc::clone(self);
        tokio::task::spawn_blocking(move || shell.spell_suggest(word))
            .await
            .unwrap_or_default()
    }

    /// Accepts `word` in the active in-memory project dictionary, clears caches, and bumps
    /// `words_version`. (Existing callers persist `lemmata.toml` separately; new callers may use
    /// [`Self::spell_add_project_word`] or [`Self::spell_add_user_word`].)
    pub fn spell_add(&self, word: String) {
        let (lock, version) = self.speller_handles();
        let mut slot = write_safe(&lock);
        if !slot.project_words.iter().any(|w| w == &word) {
            slot.project_words.push(word.clone());
        }
        if let Some(s) = slot.active_mut() {
            s.add_project_word(&word);
        }
        slot.clear_caches();
        version.fetch_add(1, Ordering::Release);
    }

    /// Adds `word` to `<app_data>/personal.dic` using an atomic add-delta (preserving concurrent
    /// additions and deletions from other windows), updates all loaded dictionaries, clears
    /// caches, and bumps `words_version` (`WR-8`, `WR-9`).
    pub fn spell_add_user_word(&self, word: String) -> CmdResult<Vec<String>> {
        let updated = apply_personal_dic_delta(&self.personal_dic_path(), &[word.as_str()], &[])?;
        let (lock, version) = self.speller_handles();
        let mut slot = write_safe(&lock);
        for (_, sp) in &mut slot.cache {
            sp.set_user_words(updated.iter().cloned());
        }
        slot.user_words = updated.clone();
        slot.clear_caches();
        version.fetch_add(1, Ordering::Release);
        Ok(updated)
    }

    /// Removes `word` from `<app_data>/personal.dic` using an atomic remove-delta so it is never
    /// resurrected by another window, updates all loaded dictionaries, clears caches, and bumps
    /// `words_version` (`WR-8`, `WR-9`).
    pub fn spell_remove_user_word(&self, word: String) -> CmdResult<Vec<String>> {
        let updated = apply_personal_dic_delta(&self.personal_dic_path(), &[], &[word.as_str()])?;
        let (lock, version) = self.speller_handles();
        let mut slot = write_safe(&lock);
        for (_, sp) in &mut slot.cache {
            sp.set_user_words(updated.iter().cloned());
        }
        slot.user_words = updated.clone();
        slot.clear_caches();
        version.fetch_add(1, Ordering::Release);
        Ok(updated)
    }

    /// Adds `word` to the open project's `lemmata.toml` `words` list (using clone-then-swap
    /// atomic persistence), updates the active speller, clears caches, and bumps `words_version`.
    pub fn spell_add_project_word(&self, word: String) -> CmdResult<Vec<String>> {
        let w = clean_word(&word)?.to_owned();
        let updated = {
            let mut guard = self.project.lock_safe();
            let p = guard.as_mut().ok_or("No project is open.")?;
            let mut candidate = p.clone();
            if !candidate.config.words.iter().any(|x| x == &w) {
                candidate.config.words.push(w.clone());
                candidate.save_config().map_err(crate::err)?;
                *p = candidate;
            }
            p.config.words.clone()
        };
        let (lock, version) = self.speller_handles();
        let mut slot = write_safe(&lock);
        if let Some(s) = slot.active_mut() {
            s.set_project_words(updated.iter().cloned());
        }
        slot.project_words = updated.clone();
        slot.clear_caches();
        version.fetch_add(1, Ordering::Release);
        Ok(updated)
    }

    /// Removes `word` from the open project's `lemmata.toml` `words` list, updates the active
    /// speller, clears caches, and bumps `words_version`.
    pub fn spell_remove_project_word(&self, word: String) -> CmdResult<Vec<String>> {
        let w = word.trim().to_owned();
        let updated = {
            let mut guard = self.project.lock_safe();
            let p = guard.as_mut().ok_or("No project is open.")?;
            let mut candidate = p.clone();
            let before = candidate.config.words.len();
            candidate.config.words.retain(|x| x != &w);
            if candidate.config.words.len() != before {
                candidate.save_config().map_err(crate::err)?;
                *p = candidate;
            }
            p.config.words.clone()
        };
        let (lock, version) = self.speller_handles();
        let mut slot = write_safe(&lock);
        if let Some(s) = slot.active_mut() {
            s.set_project_words(updated.iter().cloned());
        }
        slot.project_words = updated.clone();
        slot.clear_caches();
        version.fetch_add(1, Ordering::Release);
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dirs;
    use std::sync::Barrier;

    fn test_shell() -> (crate::test_support::TempDir, Arc<Shell>) {
        let tmp = crate::test_support::tempdir().unwrap();
        let resources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let dirs = Dirs {
            resources,
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
            home: Some(tmp.path().to_path_buf()),
        };
        let shell = Arc::new(Shell::new(dirs, Arc::new(|_| {})));
        (tmp, shell)
    }

    #[test]
    fn two_gen_cache_rotates_without_cliff_clearing() {
        let mut c = TwoGenCache::new(3);
        c.insert("a", 1);
        c.insert("b", 2);
        c.insert("c", 3);
        assert_eq!(c.len(), 3);
        // 4th distinct insert moves {a, b, c} to `warm` and starts fresh `active = {d}`.
        c.insert("d", 4);
        assert_eq!(c.get(&"a"), Some(&1));
        assert_eq!(c.get(&"d"), Some(&4));
        assert_eq!(c.len(), 4);
        // Filling active again rotates {d, e, f} to `warm` and drops old `warm = {a, b, c}`.
        c.insert("e", 5);
        c.insert("f", 6);
        c.insert("g", 7);
        assert_eq!(c.get(&"a"), None);
        assert_eq!(c.get(&"d"), Some(&4));
        assert_eq!(c.get(&"g"), Some(&7));
        assert!(c.len() <= 2 * c.cap_per_gen());
    }

    #[test]
    fn personal_dic_atomic_delta_prevents_resurrection_across_windows() {
        // WR-8: Window A deletes "beta"; Window B (with stale memory) adds "gamma".
        // Re-reading + applying explicit add/remove deltas must keep "alpha" and "gamma"
        // without resurrecting "beta", stored sorted UTF-8 LF 1 word/line.
        let tmp = crate::test_support::tempdir().unwrap();
        let data = tmp.path().join("data");
        let resources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let make_shell = || {
            Arc::new(Shell::new(
                Dirs {
                    resources: resources.clone(),
                    data: data.clone(),
                    cache: tmp.path().join("cache"),
                    home: Some(tmp.path().to_path_buf()),
                },
                Arc::new(|_| {}),
            ))
        };

        let win_a = make_shell();
        let win_b = make_shell();

        // Use non-dictionary domain terms so `spell_check_flags` reflects `personal.dic` state.
        win_a.spell_add_user_word("qxbeta".into()).unwrap();
        win_a.spell_add_user_word("qxalpha".into()).unwrap();
        win_a.spell_set_language("en".into(), vec![]).unwrap();
        win_b.spell_set_language("en".into(), vec![]).unwrap();
        assert_eq!(
            win_b.spell_check_flags(&["qxalpha".into(), "qxbeta".into()]),
            [true, true]
        );

        // Window A removes "qxbeta".
        let after_a = win_a.spell_remove_user_word("qxbeta".into()).unwrap();
        assert_eq!(after_a, ["qxalpha"]);

        // Window B still had "qxbeta" cached in memory, then adds "qxgamma".
        let after_b = win_b.spell_add_user_word("qxgamma".into()).unwrap();
        assert_eq!(after_b, ["qxalpha", "qxgamma"]);

        // File on disk is UTF-8, LF, sorted, 1 word/line, and "qxbeta" stays deleted.
        let raw = std::fs::read_to_string(win_a.personal_dic_path()).unwrap();
        assert_eq!(raw, "qxalpha\nqxgamma\n");
        assert_eq!(
            win_b.spell_check_flags(&[
                "qxalpha".into(),
                "qxbeta".into(),
                "qxgamma".into(),
                "Qxgamma".into()
            ]),
            [true, false, true, true]
        );

        // Invalid words (empty or newline injection) are rejected.
        assert!(win_a.spell_add_user_word("   ".into()).is_err());
        assert!(win_a.spell_add_user_word("good\nevil".into()).is_err());
    }

    #[test]
    fn rwlock_readers_run_concurrently_and_words_version_bumps() {
        let (_tmp, shell) = test_shell();
        let v0 = shell.spell_words_version();
        shell.spell_set_language("en".into(), vec![]).unwrap();
        let v1 = shell.spell_words_version();
        assert!(v1 > v0);

        // Prove two threads can acquire `RwLock::read()` concurrently without deadlocking.
        let (lock, _) = shell.speller_handles();
        let barrier = Arc::new(Barrier::new(2));
        let (l1, b1) = (Arc::clone(&lock), Arc::clone(&barrier));
        let (l2, b2) = (Arc::clone(&lock), Arc::clone(&barrier));
        let t1 = std::thread::spawn(move || {
            let g = read_safe(&l1);
            b1.wait();
            assert!(g.active().unwrap().check("methods"));
        });
        let t2 = std::thread::spawn(move || {
            let g = read_safe(&l2);
            b2.wait();
            assert!(!g.active().unwrap().suggest("recieve").is_empty());
        });
        t1.join().unwrap();
        t2.join().unwrap();

        // User-word add/remove and project-word add bump `words_version` and invalidate caches.
        assert_eq!(
            shell.spell_check_flags(&["quuxword".into(), "Quuxword".into()]),
            [false, false]
        );
        shell.spell_add_user_word("quuxword".into()).unwrap();
        let v2 = shell.spell_words_version();
        assert!(v2 > v1);
        assert_eq!(
            shell.spell_check_flags(&["quuxword".into(), "Quuxword".into()]),
            [true, true]
        );

        shell.spell_remove_user_word("quuxword".into()).unwrap();
        let v3 = shell.spell_words_version();
        assert!(v3 > v2);
        assert_eq!(shell.spell_check_flags(&["quuxword".into()]), [false]);

        shell.spell_add("projword".into());
        let v4 = shell.spell_words_version();
        assert!(v4 > v3);
        assert_eq!(
            shell.spell_check_flags(&["projword".into(), "Projword".into()]),
            [true, true]
        );
    }

    #[test]
    fn project_word_add_and_remove_persist_to_lemmata_toml() {
        let (tmp, shell) = test_shell();
        let proj_dir = tmp.path().join("paper");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(
            proj_dir.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        shell
            .open_project(1, proj_dir.to_string_lossy().into_owned(), false)
            .unwrap();
        shell.spell_set_language("en".into(), vec![]).unwrap();

        let v0 = shell.spell_words_version();
        let words = shell.spell_add_project_word("eigenmode".into()).unwrap();
        assert_eq!(words, ["eigenmode"]);
        assert!(shell.spell_words_version() > v0);
        assert_eq!(
            shell.spell_check_flags(&["eigenmode".into(), "Eigenmode".into()]),
            [true, true]
        );
        let toml = std::fs::read_to_string(proj_dir.join("lemmata.toml")).unwrap();
        assert!(toml.contains("eigenmode"), "{toml}");

        let words = shell.spell_remove_project_word("eigenmode".into()).unwrap();
        assert!(words.is_empty());
        assert_eq!(shell.spell_check_flags(&["eigenmode".into()]), [false]);
    }

    #[tokio::test]
    async fn pooled_and_async_spell_suggest_work() {
        let (_tmp, shell) = test_shell();
        shell.spell_set_language("en".into(), vec![]).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        shell.spell_suggest_pooled("recieve".into(), move |s| {
            let _ = tx.send(s);
        });
        let pooled = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(pooled.first().map(String::as_str), Some("receive"));

        let async_res = shell.spell_suggest_async("recieve".into()).await;
        assert_eq!(async_res.first().map(String::as_str), Some("receive"));
    }
}
