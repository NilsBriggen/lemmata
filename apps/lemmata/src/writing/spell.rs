//! The spell checker's app side (`WR-8`, `WR-9`, `WR-10`, `BUG-041`, `BUG-117`, `BUG-124`):
//! single-source language registry from `lemmata-spell`, zero-alloc `checkable`, 2-generation
//! verdict cache synced via `shell.spell_words_version()`, non-mutating `session_ignored`,
//! 32-entry LRU suggestion cache over `shell.spell_suggest_pooled`, and panic/spawn-failure-safe
//! `in_flight` draining.

use eframe::egui;
use lemmata_shell::Shell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

/// Single source of truth for all supported languages (`WR-8`, `BUG-117`).
pub use lemmata_spell::{ALL_LANGUAGES as LANGUAGES, detect_language, label, magic_language};

/// Maximum entries per generation of `Spell`'s 2-gen known-word cache (25k active + 25k warm).
const KNOWN_GEN_CAP: usize = 25_000;
/// Maximum entries kept in the UI-side suggestion LRU cache (`WR-10`).
const SUGGEST_LRU_CAP: usize = 32;

/// Acronyms, mixed-case names (LaTeX, iPhone) and single letters aren't checked (`BUG-041`).
/// Zero heap allocations.
pub fn checkable(w: &str) -> bool {
    let mut chars = w.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let mut len = 1usize;
    let mut has_lower = first.is_lowercase();
    for c in chars {
        len += 1;
        if c.is_uppercase() {
            return false;
        }
        if c.is_lowercase() {
            has_lower = true;
        }
    }
    len > 1 && has_lower
}

/// True when `word` is Title Case (first char uppercase, remaining chars contain lowercase and no uppercase).
fn is_title_case(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_uppercase() {
        return false;
    }
    let mut has_lower = false;
    for c in chars {
        if c.is_uppercase() {
            return false;
        }
        if c.is_lowercase() {
            has_lower = true;
        }
    }
    has_lower
}

/// One completed background check batch: `(batch_gen, [(word, Some(ok) | None_on_panic)])`.
type BatchResult = (u64, Vec<(String, Option<bool>)>);
/// Completed pooled suggestion lookup: `(batch_gen, word, suggestions)`.
type SuggestResult = (u64, String, Vec<String>);

/// The checker's state as the editors see it.
#[derive(Default)]
pub struct Spell {
    /// The language loaded, or None when off (or not loaded yet).
    pub lang: Option<String>,
    /// Bumped whenever verdicts may have changed (another language, a word added, session ignore).
    pub generation: u64,
    /// Monotonic generation for discarding late background batches after a language/word change.
    batch_gen: u64,
    /// Last observed `shell.spell_words_version()` (`WR-9`).
    words_version: u64,
    /// Bounded 2-generation verdict cache (`true` = correct) eliminating cliff-clear stalls.
    known_active: HashMap<String, bool>,
    known_warm: HashMap<String, bool>,
    /// Words ignored for the current session only (does not mutate `personal.dic` or `lemmata.toml`, `WR-10`).
    pub session_ignored: HashSet<String>,
    /// Words queued for background checking this frame.
    queued: Vec<String>,
    /// Words currently in flight on the background check thread.
    in_flight: HashSet<String>,
    /// Completed background batch verdicts waiting to be merged into `known_*`.
    done: Arc<Mutex<Vec<BatchResult>>>,
    /// Completed pooled suggestion lookups waiting to populate `suggest_lru`.
    suggest_done: Arc<Mutex<Vec<SuggestResult>>>,
    /// 32-entry LRU cache of spelling suggestions for the active `(lang, words_version)` (`WR-10`).
    suggest_lru: VecDeque<(String, Vec<String>)>,
    /// Persistent background worker channel (avoids spawning an OS thread per frame).
    worker: Option<std::sync::mpsc::Sender<SpellJob>>,
    pub shell: Option<Arc<Shell>>,
}

struct SpellJob {
    shell: Arc<Shell>,
    generation: u64,
    batch: Vec<String>,
    done: Arc<Mutex<Vec<BatchResult>>>,
    ctx: egui::Context,
}

fn run_spell_job(j: SpellJob) {
    let verdicts: Vec<(String, Option<bool>)> =
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            j.shell.spell_check_flags(&j.batch)
        })) {
            Ok(flags) if flags.len() == j.batch.len() => j
                .batch
                .into_iter()
                .zip(flags)
                .map(|(w, ok)| (w, Some(ok)))
                .collect(),
            _ => j.batch.into_iter().map(|w| (w, None)).collect(),
        };
    j.done
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((j.generation, verdicts));
    j.ctx.request_repaint();
}

impl Spell {
    fn known_get(&self, word: &str) -> Option<bool> {
        self.known_active
            .get(word)
            .or_else(|| self.known_warm.get(word))
            .copied()
    }

    fn known_insert(&mut self, word: String, ok: bool) {
        if self.known_active.len() >= KNOWN_GEN_CAP && !self.known_active.contains_key(&word) {
            self.known_warm = std::mem::take(&mut self.known_active);
        }
        self.known_active.insert(word, ok);
    }

    fn invalidate_caches(&mut self) {
        self.known_active.clear();
        self.known_warm.clear();
        self.queued.clear();
        self.in_flight.clear();
        self.suggest_lru.clear();
        self.batch_gen += 1;
        self.generation += 1;
    }

    /// Current lock-free `words_version` from `Shell` (0 when no shell is attached).
    pub fn shell_words_version(&self) -> u64 {
        self.shell.as_ref().map_or(0, |s| s.spell_words_version())
    }

    /// Invalidates cached verdicts and suggestions whenever `Shell::spell_words_version` advances
    /// (e.g., personal or project dictionary edited in Preferences / another panel, `WR-9`).
    pub fn sync_words_version(&mut self) {
        let Some(shell) = &self.shell else {
            return;
        };
        let v = shell.spell_words_version();
        if v != self.words_version {
            self.words_version = v;
            self.invalidate_caches();
        }
    }

    /// Explicitly drops cached verdicts/suggestions and bumps `generation` (e.g. after updating
    /// `personal.dic` or `lemmata.toml` off-thread).
    pub fn invalidate(&mut self) {
        if let Some(shell) = &self.shell {
            self.words_version = shell.spell_words_version();
        }
        self.invalidate_caches();
    }

    pub fn set_loaded(&mut self, lang: Option<String>) {
        self.lang = lang;
        if let Some(shell) = &self.shell {
            self.words_version = shell.spell_words_version();
        }
        self.invalidate_caches();
    }

    /// True when `word` (or its lowercase form for Title-Case words) is ignored for this session.
    pub fn is_session_ignored(&self, word: &str) -> bool {
        if self.session_ignored.contains(word) {
            return true;
        }
        if is_title_case(word) && self.session_ignored.contains(&word.to_lowercase()) {
            return true;
        }
        false
    }

    /// Ignores `word` for the rest of this session without writing to disk (`WR-10`).
    pub fn ignore_session(&mut self, word: &str) {
        let trimmed = word.trim();
        if trimmed.is_empty() {
            return;
        }
        self.in_flight.remove(trimmed);
        if self.session_ignored.insert(trimmed.to_owned()) {
            self.generation += 1;
        }
    }

    /// Marks `word` as accepted locally for immediate UI feedback before an async dictionary write
    /// finishes (without mutating `Shell`'s project word list). Drops cached `false` verdicts so
    /// Title-Case variants (`Eigenvalue`) and hyphenated compounds (`eigenvalue-based`) re-check
    /// cleanly instead of remaining stuck as misspelled (`WR-8`).
    pub fn mark_known(&mut self, word: &str) {
        self.known_active.retain(|_, ok| *ok);
        self.known_warm.retain(|_, ok| *ok);
        self.known_insert(word.to_owned(), true);
        self.in_flight.remove(word);
        self.suggest_lru.clear();
        self.generation += 1;
    }

    /// Test helper: seeds a word's spell verdict and cached suggestions without needing a hunspell dict.
    #[cfg(test)]
    pub fn seed_for_test(&mut self, word: &str, ok: bool, suggestions: Vec<String>) {
        self.in_flight.remove(word);
        self.known_insert(word.to_owned(), ok);
        if !ok {
            self.record_suggest_lru(word.to_owned(), suggestions);
        }
        self.generation += 1;
    }

    /// Test helper: marks `word` as currently in-flight on a slow worker thread (without pushing to
    /// `queued`), so tests can deterministically exercise pending-verdict cache behavior.
    #[cfg(test)]
    pub fn mark_pending_for_test(&mut self, word: &str) {
        self.in_flight.insert(word.to_owned());
    }

    /// Test helper: simulates worker panic draining `in_flight` without caching a verdict or
    /// bumping `generation` (`BUG-124`).
    #[cfg(test)]
    pub fn simulate_panic_drain_for_test(&mut self, word: &str) {
        self.in_flight.remove(word);
    }

    /// Test helper: whether `word` is currently tracked as in-flight.
    #[cfg(test)]
    pub fn is_in_flight_for_test(&self, word: &str) -> bool {
        self.in_flight.contains(word)
    }

    fn record_suggest_lru(&mut self, word: String, suggestions: Vec<String>) {
        if let Some(pos) = self.suggest_lru.iter().position(|(w, _)| w == &word) {
            self.suggest_lru.remove(pos);
        }
        while self.suggest_lru.len() >= SUGGEST_LRU_CAP {
            self.suggest_lru.pop_front();
        }
        self.suggest_lru.push_back((word, suggestions));
    }

    fn get_suggest_lru(&mut self, word: &str) -> Option<Vec<String>> {
        let pos = self.suggest_lru.iter().position(|(w, _)| w == word)?;
        let (k, v) = self.suggest_lru.remove(pos)?;
        let out = v.clone();
        self.suggest_lru.push_back((k, v));
        Some(out)
    }

    /// Fetches spelling suggestions via the 32-entry LRU cache or `Shell::spell_suggest_pooled`
    /// (zero per-call OS thread spawns, `WR-9`, `WR-10`).
    pub fn suggest_async(
        &mut self,
        word: &str,
        ctx: &egui::Context,
    ) -> Arc<Mutex<Option<Vec<String>>>> {
        self.poll();
        if let Some(cached) = self.get_suggest_lru(word) {
            return Arc::new(Mutex::new(Some(cached)));
        }
        let cell = Arc::new(Mutex::new(None));
        if let Some(shell) = self.shell.clone() {
            let (c, w, ctx, done_q, batch_gen) = (
                cell.clone(),
                word.to_owned(),
                ctx.clone(),
                self.suggest_done.clone(),
                self.batch_gen,
            );
            let w_for_cache = w.clone();
            shell.spell_suggest_pooled(w, move |suggestions| {
                *c.lock().unwrap_or_else(|e| e.into_inner()) = Some(suggestions.clone());
                done_q.lock().unwrap_or_else(|e| e.into_inner()).push((
                    batch_gen,
                    w_for_cache,
                    suggestions,
                ));
                ctx.request_repaint();
            });
        } else {
            *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(Vec::new());
        }
        cell
    }

    /// Merges any finished background spell-check batches and pooled suggestion results.
    pub fn poll(&mut self) {
        self.sync_words_version();
        let finished: Vec<BatchResult> = {
            let mut lock = self.done.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *lock)
        };
        let mut changed = false;
        for (generation, verdicts) in finished {
            if generation != self.batch_gen {
                continue;
            }
            for (word, ok_opt) in verdicts {
                self.in_flight.remove(&word);
                if let Some(ok) = ok_opt
                    && self.known_get(&word).is_none()
                {
                    self.known_insert(word, ok);
                    changed = true;
                }
            }
        }
        if changed {
            self.generation += 1;
        }

        let sug_finished: Vec<SuggestResult> = {
            let mut lock = self.suggest_done.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *lock)
        };
        for (generation, word, suggestions) in sug_finished {
            if generation == self.batch_gen {
                self.record_suggest_lru(word, suggestions);
            }
        }
    }

    /// Dispatches any newly discovered words for asynchronous spell-checking off the UI thread.
    /// Drains `in_flight` on thread-spawn failure or worker panic (`BUG-124`).
    pub fn flush(&mut self, ctx: &egui::Context) {
        self.flush_with_spawner(ctx, |rx| {
            std::thread::Builder::new()
                .name("lemmata-spell".into())
                .spawn(move || {
                    while let Ok(j) = rx.recv() {
                        run_spell_job(j);
                    }
                })
                .map(|_| ())
        });
    }

    fn flush_with_spawner(
        &mut self,
        ctx: &egui::Context,
        spawn_worker: impl FnOnce(std::sync::mpsc::Receiver<SpellJob>) -> std::io::Result<()>,
    ) {
        self.poll();
        if self.queued.is_empty() || self.lang.is_none() {
            for w in self.queued.drain(..) {
                self.in_flight.remove(&w);
            }
            return;
        }
        let Some(shell) = self.shell.clone() else {
            for w in self.queued.drain(..) {
                self.in_flight.remove(&w);
            }
            return;
        };
        let batch = std::mem::take(&mut self.queued);
        let generation = self.batch_gen;
        let done = self.done.clone();
        let ctx = ctx.clone();
        let job = SpellJob {
            shell,
            generation,
            batch,
            done,
            ctx,
        };
        let failed_job = match &self.worker {
            Some(tx) => tx.send(job).err().map(|e| e.0),
            None => Some(job),
        };
        if let Some(job) = failed_job {
            let (tx, rx) = std::sync::mpsc::channel::<SpellJob>();
            if spawn_worker(rx).is_ok() {
                match tx.send(job) {
                    Ok(()) => {
                        self.worker = Some(tx);
                    }
                    Err(e) => {
                        self.worker = None;
                        for w in e.0.batch {
                            self.in_flight.remove(&w);
                        }
                    }
                }
            } else {
                // BUG-124: worker spawn failed; clear worker and drain `in_flight` so words can retry.
                self.worker = None;
                for w in job.batch {
                    self.in_flight.remove(&w);
                }
            }
        }
    }

    /// Checks `word` and returns `(is_bad, is_pending)`.
    /// `is_pending` is `true` when a `Shell` is attached and `word` has no cached verdict yet
    /// (queued/in-flight), so per-line spell caches do not falsely cache an unverified line as clean
    /// (which would also prevent `BUG-124` retry after worker panic or spawn failure).
    pub fn check_word(&mut self, word: &str) -> (bool, bool) {
        if self.lang.is_none() || !checkable(word) {
            return (false, false);
        }
        if self.is_session_ignored(word) {
            return (false, false);
        }
        if let Some(ok) = self.known_get(word) {
            return (!ok, false);
        }
        if self.shell.is_some() {
            // Only allocate when the word is new: this runs for every word of every visible
            // line, every frame.
            if !self.in_flight.contains(word) {
                self.in_flight.insert(word.to_owned());
                self.queued.push(word.to_owned());
            }
            return (false, true);
        }
        (false, false)
    }

    /// Whether `word` is known to be misspelled; unseen words are queued asynchronously.
    #[cfg(test)]
    pub fn bad(&mut self, word: &str) -> bool {
        self.check_word(word).0
    }

    /// Accepts a word in the active project dictionary (the app keeps it in `lemmata.toml` too).
    /// Drops cached `false` verdicts so Title-Case and hyphenated compound forms re-evaluate (`WR-8`).
    #[cfg(test)]
    pub fn add(&mut self, word: &str) {
        self.known_active.retain(|_, ok| *ok);
        self.known_warm.retain(|_, ok| *ok);
        self.known_insert(word.to_owned(), true);
        self.in_flight.remove(word);
        if let Some(s) = &self.shell {
            s.spell_add(word.to_owned());
            self.words_version = s.spell_words_version();
        }
        self.suggest_lru.clear();
        self.batch_gen += 1;
        self.generation += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lemmata_spell::normalize_language;

    fn test_shell(tmp: &std::path::Path) -> Arc<Shell> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data")
            .parent()
            .unwrap()
            .join("data");
        Arc::new(Shell::new(
            lemmata_shell::Dirs {
                resources,
                data: tmp.join("data"),
                cache: tmp.join("cache"),
                home: Some(tmp.to_path_buf()),
            },
            Arc::new(|_| {}),
        ))
    }

    // spell/service.test.ts, magic.test.ts
    #[test]
    fn detects_languages_from_babel_polyglossia_and_magic_comments() {
        assert_eq!(
            detect_language("\\usepackage[english,ngerman]{babel}"),
            "de"
        );
        assert_eq!(detect_language("\\usepackage[swissgerman]{babel}"), "de-CH");
        assert_eq!(detect_language("\\setdefaultlanguage{french}"), "fr");
        assert_eq!(detect_language("\\usepackage[british]{babel}"), "en-GB");
        assert_eq!(detect_language("\\usepackage[brazilian]{babel}"), "pt-BR");
        assert_eq!(detect_language("\\usepackage[austrian]{babel}"), "de");
        assert_eq!(detect_language("\\usepackage[australian]{babel}"), "en-GB");
        assert_eq!(detect_language("\\usepackage[canadian]{babel}"), "en-GB");
        assert_eq!(
            detect_language("\\babelprovide[import, main]{german}"),
            "de"
        );
        assert_eq!(detect_language("nothing"), "en");
        assert_eq!(
            detect_language("\\documentclass[a4paper,ngerman]{scrartcl}\n\\usepackage{babel}"),
            "de"
        );
        assert_eq!(
            detect_language("% \\usepackage[german]{babel}\n\\usepackage[english]{babel}"),
            "en"
        );
        assert_eq!(
            detect_language("\\usepackage[main=german,english]{babel}"),
            "de"
        );
        assert_eq!(
            detect_language("\\usepackage[ngerman,shorthands=off]{babel}"),
            "de"
        );
        assert_eq!(normalize_language("de_DE").as_deref(), Some("de"));
        assert_eq!(normalize_language("en_GB").as_deref(), Some("en-GB"));
        assert_eq!(normalize_language("de-CH").as_deref(), Some("de-CH"));
        assert_eq!(normalize_language("pt").as_deref(), Some("pt-PT"));
        assert_eq!(normalize_language("xx"), None);
        assert_eq!(
            magic_language("% !TeX spellcheck = de_DE\n\\documentclass{article}").as_deref(),
            Some("de")
        );
        assert_eq!(magic_language("%!TEX lang=fr").as_deref(), Some("fr"));
        assert_eq!(magic_language("\\documentclass{article}"), None);
        // Single source of truth (`BUG-117`, `WR-8`).
        assert_eq!(LANGUAGES, lemmata_spell::ALL_LANGUAGES);
        assert_eq!(crate::spell::LANGUAGES, lemmata_spell::ALL_LANGUAGES);
    }

    #[test]
    fn skips_acronyms_and_names() {
        assert!(checkable("word") && checkable("Word") && checkable("Über"));
        assert!(
            !checkable("")
                && !checkable("a")
                && !checkable("NASA")
                && !checkable("LaTeX")
                && !checkable("iPhone")
                && !checkable("123")
                && !checkable("A'")
        );
    }

    #[test]
    fn wr10_session_ignore_and_32_entry_suggest_lru() {
        let mut s = Spell::default();
        s.set_loaded(Some("en".into()));
        s.known_insert("quuxword".into(), false);
        s.known_insert("Quuxword".into(), false);
        assert!(s.bad("quuxword"));
        assert!(s.bad("Quuxword"));

        let gen_before = s.generation;
        s.ignore_session("quuxword");
        assert_eq!(s.generation, gen_before + 1);
        assert!(!s.bad("quuxword"));
        // Title-Case match on session_ignored word too.
        assert!(!s.bad("Quuxword"));

        // 32-entry LRU eviction + MRU touch.
        for i in 0..32 {
            s.record_suggest_lru(format!("w{i}"), vec![format!("fix{i}")]);
        }
        assert_eq!(s.suggest_lru.len(), SUGGEST_LRU_CAP);
        // Touch w0 so w1 becomes the oldest entry.
        assert_eq!(s.get_suggest_lru("w0"), Some(vec!["fix0".into()]));
        s.record_suggest_lru("w32".into(), vec!["fix32".into()]);
        assert_eq!(s.suggest_lru.len(), SUGGEST_LRU_CAP);
        assert!(s.get_suggest_lru("w0").is_some(), "w0 was touched as MRU");
        assert!(s.get_suggest_lru("w1").is_none(), "w1 was LRU and evicted");
        assert!(s.get_suggest_lru("w32").is_some());

        // LRU serves immediately from suggest_async even without a Shell.
        let ctx = egui::Context::default();
        let cell = s.suggest_async("w0", &ctx);
        assert_eq!(
            cell.lock().unwrap().as_deref(),
            Some(&["fix0".to_owned()][..])
        );
    }

    #[test]
    fn bug124_spawn_failure_and_worker_panic_drain_in_flight() {
        let tmp = crate::testing::tempdir().unwrap();
        let shell = test_shell(tmp.path());
        let ctx = egui::Context::default();
        let mut s = Spell {
            shell: Some(shell),
            ..Default::default()
        };
        s.set_loaded(Some("en".into()));

        // Queue words and simulate OS thread spawn failure.
        assert!(!s.bad("mispelled"));
        assert!(!s.bad("anothr"));
        assert!(s.in_flight.contains("mispelled"));
        assert!(s.in_flight.contains("anothr"));

        s.flush_with_spawner(&ctx, |_rx| {
            Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "simulated spawn failure",
            ))
        });
        assert!(
            s.in_flight.is_empty(),
            "spawn failure must drain in_flight: {:?}",
            s.in_flight
        );
        assert!(s.worker.is_none());

        // Simulate worker panic returning `None` verdicts: must drain `in_flight` without caching.
        assert!(!s.bad("mispelled"));
        assert!(s.in_flight.contains("mispelled"));
        s.done
            .lock()
            .unwrap()
            .push((s.batch_gen, vec![("mispelled".into(), None)]));
        s.poll();
        assert!(!s.in_flight.contains("mispelled"));
        assert!(
            s.known_get("mispelled").is_none(),
            "panic recovery must not cache a fake verdict"
        );
    }

    #[test]
    fn wr9_words_version_bump_invalidates_known_and_suggest_lru() {
        let tmp = crate::testing::tempdir().unwrap();
        let shell = test_shell(tmp.path());
        let mut s = Spell {
            shell: Some(Arc::clone(&shell)),
            ..Default::default()
        };
        s.set_loaded(Some("en".into()));
        s.known_insert("customterm".into(), false);
        s.record_suggest_lru("customterm".into(), vec!["custom".into()]);
        let gen0 = s.generation;

        // Mutating personal.dic bumps `shell.spell_words_version()`.
        shell.spell_add_user_word("customterm".into()).unwrap();
        s.poll();
        assert!(s.generation > gen0);
        assert!(s.known_get("customterm").is_none());
        assert!(s.suggest_lru.is_empty());
    }

    #[test]
    fn wr8_mark_known_and_add_clear_stale_false_title_case_and_compound_verdicts() {
        let mut s = Spell::default();
        s.set_loaded(Some("en".into()));
        s.known_insert("eigenvalue".into(), false);
        s.known_insert("Eigenvalue".into(), false);
        s.known_insert("eigenvalue-based".into(), false);
        s.known_insert("validword".into(), true);

        s.mark_known("eigenvalue");
        assert_eq!(s.known_get("eigenvalue"), Some(true));
        assert_eq!(s.known_get("validword"), Some(true));
        assert_eq!(
            s.known_get("Eigenvalue"),
            None,
            "Title-Case variant must be evicted so it re-checks as valid"
        );
        assert_eq!(
            s.known_get("eigenvalue-based"),
            None,
            "hyphenated compound must be evicted so it re-checks as valid"
        );

        let tmp = crate::testing::tempdir().unwrap();
        let shell = test_shell(tmp.path());
        shell.spell_set_language("en".into(), vec![]).unwrap();
        let mut s2 = Spell {
            shell: Some(Arc::clone(&shell)),
            ..Default::default()
        };
        s2.set_loaded(Some("en".into()));
        s2.known_insert("qxterm".into(), false);
        s2.known_insert("Qxterm".into(), false);
        s2.add("qxterm");
        assert_eq!(s2.known_get("qxterm"), Some(true));
        assert_eq!(
            s2.known_get("Qxterm"),
            None,
            "Spell::add must not leave Title-Case cached as false"
        );
        // Check `check_word` pending reporting when a Shell is attached.
        assert_eq!(s2.check_word("unseenword"), (false, true));
        s2.known_insert("unseenword".into(), false);
        assert_eq!(s2.check_word("unseenword"), (true, false));
    }
}
