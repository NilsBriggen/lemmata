//! Spelling and grammar for the open project: which language, loading its dictionary (or
//! offering to download it), and sending paragraphs to LanguageTool.

use super::{Notice, NoticeAction, Tone, Workspace, tree};
use crate::backend::{Backend, Msg};
use crate::store::Settings;

impl Workspace {
    /// The spell-check language: a `% !TeX spellcheck` comment in the open file, the project's
    /// choice, or the app's default (guessed from babel or polyglossia for "auto").
    pub(super) fn spell_language(&mut self, settings: &Settings) -> String {
        let magic = self.magic_language();
        let fallback = if settings.spell_default == "auto" {
            self.analysis.detected.to_owned()
        } else {
            settings.spell_default.clone()
        };
        magic
            .or_else(|| self.info.config.spellcheck.clone())
            .unwrap_or(fallback)
    }

    /// The open file's `% !TeX spellcheck`, re-read only when the file or its text changed: this
    /// runs twice a frame, and scanning the first lines allocates a line string each.
    fn magic_language(&mut self) -> Option<String> {
        let key = self
            .tabs
            .active
            .as_ref()
            .filter(|a| tree::is_tex(a))
            .and_then(|a| {
                self.tabs
                    .editors
                    .get(a)
                    .map(|e| (a.as_str().to_owned(), e.doc.version))
            })?;
        if let Some((cached, lang)) = &self.spelling.spell_magic
            && *cached == key
        {
            return lang.clone();
        }
        let lang = self.tabs.editors.get(&key.0).and_then(|e| {
            let head: Vec<String> = (0..e.doc.line_count().min(30))
                .map(|n| e.doc.line(n))
                .collect();
            crate::writing::spell::magic_language(&head.join("\n"))
        });
        self.spelling.spell_magic = Some((key, lang.clone()));
        lang
    }

    /// Loads another spell-check language when the file, project or settings ask for one, and
    /// points grammar checking at the same language.
    pub(super) fn apply_language(&mut self, backend: &Backend, settings: &Settings) {
        let lang = self.spell_language(settings);
        let lang = if crate::writing::spell::LANGUAGES
            .iter()
            .any(|(c, _)| *c == lang)
        {
            lang
        } else {
            "off".to_owned()
        };
        // Compared in place: this runs every frame, and the words are often hundreds.
        let same = self
            .spelling
            .spell_asked
            .as_ref()
            .is_some_and(|(l, w)| *l == lang && *w == self.info.config.words);
        if !same {
            let words = self.info.config.words.clone();
            self.spelling.spell_asked = Some((lang.clone(), words.clone()));
            let l = lang.clone();
            self.spawn(backend, move |shell| {
                let r = shell.spell_set_language(l.clone(), words);
                Msg::SpellLoaded((l != "off").then_some(l), r)
            });
            // A language whose dictionary isn't here yet is offered, once a session.
            if lang != "off" && self.spelling.dictionaries_offered.insert(lang.clone()) {
                self.spawn(backend, move |shell| match shell.spell_available() {
                    Ok(list) => match list.into_iter().find(|d| d.code == lang && !d.installed) {
                        Some(d) => Msg::Dictionary(d),
                        None => Msg::Done(Ok(())),
                    },
                    Err(_) => Msg::Done(Ok(())),
                });
            }
        }
        let lang = self
            .spelling
            .spell_asked
            .as_ref()
            .map_or("off", |a| a.0.as_str());
        self.spelling
            .checks
            .grammar
            .configure(&settings.grammar, &settings.grammar_url, lang);
        self.spelling
            .checks
            .grammar
            .set_ignored(&self.info.config.grammar_ignore);
    }

    /// Adds `word` to the user-global personal dictionary (`<app_data>/personal.dic`, `WR-8`)
    /// off the UI thread and invalidates cached spell marks.
    pub(super) fn add_user_word(&mut self, backend: &Backend, word: String) {
        let trimmed = word.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return;
        }
        let w = trimmed.to_owned();
        self.spelling.checks.spell.mark_known(&w);
        Workspace::job(
            backend,
            move |shell| shell.spell_add_user_word(w),
            |ws, _, res| match res {
                Ok(_) => ws.spelling.checks.spell.invalidate(),
                Err(e) => {
                    ws.spelling.checks.spell.invalidate();
                    ws.notice(e, Tone::Error);
                }
            },
        );
    }

    /// Adds `word` to the open project's dictionary (`lemmata.toml` `words`, `WR-8`), updating
    /// the active speller off the UI thread and saving config through the serialized config-write queue.
    pub(super) fn add_project_word(&mut self, backend: &Backend, word: String) {
        let trimmed = word.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return;
        }
        let w = trimmed.to_owned();
        self.spelling.checks.spell.mark_known(&w);
        let w_speller = w.clone();
        Workspace::job(
            backend,
            move |shell| {
                shell.spell_add(w_speller);
            },
            |ws, _, ()| ws.spelling.checks.spell.invalidate(),
        );
        self.update_config(backend, |c| {
            c.words.push(w);
            c.words.sort();
            c.words.dedup();
        });
    }

    /// Sends waiting paragraphs to LanguageTool, two at a time.
    /// Wraps the async check in `tokio::spawn` so even a worker panic still emits
    /// `Msg::GrammarFound(Err)` and drains `grammar_out` / `asked` (`BUG-124`).
    pub(super) fn pump_grammar(&mut self, backend: &Backend) {
        let Some(target) = self.spelling.checks.grammar.target.clone() else {
            self.spelling.grammar_queue.clear();
            return;
        };
        while self.spelling.grammar_out < 2 && !self.spelling.grammar_queue.is_empty() {
            let text = self.spelling.grammar_queue.remove(0);
            self.spelling.grammar_out += 1;
            let t = target.clone();
            self.spawn_async(backend, move |shell| async move {
                let (url, lang, body) = (t.0.clone(), t.1.clone(), text.clone());
                let r =
                    match tokio::spawn(async move { shell.grammar_check(url, lang, body).await })
                        .await
                    {
                        Ok(res) => res,
                        Err(_) => Err(crate::backend::PANIC_MESSAGE.into()),
                    };
                Msg::GrammarFound(t, text, r)
            });
        }
    }

    /// A dictionary loaded or downloaded, one is missing, or LanguageTool answered.
    pub(super) fn on_check_msg(&mut self, backend: &Backend, msg: Msg) {
        match msg {
            Msg::SpellLoaded(lang, Ok(())) => {
                if self
                    .spelling
                    .spell_asked
                    .as_ref()
                    .map(|a| (a.0 != "off").then(|| a.0.clone()))
                    == Some(lang.clone())
                {
                    self.spelling.checks.spell.set_loaded(lang);
                }
            }
            Msg::SpellLoaded(lang, Err(_)) => {
                // No word is marked. Not asked again until the language or words change or the
                // dictionary is downloaded, or this would retry on every frame.
                if self
                    .spelling
                    .spell_asked
                    .as_ref()
                    .map(|a| (a.0 != "off").then(|| a.0.clone()))
                    == Some(lang)
                {
                    self.spelling.checks.spell.set_loaded(None);
                }
            }
            Msg::Dictionary(d) => {
                let size = (d.size_kb / 1024).max(1);
                self.push_notice(
                    Notice::new(
                        format!(
                            "Spell check in {} needs its dictionary (downloads {size} MB).",
                            d.label
                        ),
                        Tone::Info,
                    )
                    .action(NoticeAction::Download(d.code)),
                );
            }
            Msg::SpellDownloaded(code, Ok(())) => {
                self.spelling.spell_asked = None;
                self.notice(
                    format!(
                        "Spell check in {} is on.",
                        crate::writing::spell::label(&code)
                    ),
                    Tone::Ok,
                );
            }
            Msg::SpellDownloaded(_, Err(e)) => self.notice(e, Tone::Error),
            Msg::GrammarFound(target, text, result) => {
                self.spelling.grammar_out = self.spelling.grammar_out.saturating_sub(1);
                if self.spelling.checks.grammar.target.as_ref() == Some(&target) {
                    match result {
                        Ok(m) => self.spelling.checks.grammar.store(text, m),
                        Err(e) => {
                            // Stops at the first failure; a later edit retries, and the paragraphs
                            // that were waiting are asked for again.
                            self.spelling.checks.grammar.asked.remove(&text);
                            let first =
                                self.spelling.checks.grammar.error.as_deref() != Some(e.as_str());
                            self.spelling.checks.grammar.error = Some(e.clone());
                            for t in self.spelling.grammar_queue.drain(..) {
                                self.spelling.checks.grammar.asked.remove(&t);
                            }
                            if first {
                                self.notice(format!("Grammar check failed: {e}"), Tone::Info);
                            }
                        }
                    }
                }
                self.pump_grammar(backend);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Dirs, Settings};
    use std::time::{Duration, Instant};

    fn test_workspace() -> (
        crate::testing::TempDir,
        std::path::PathBuf,
        Dirs,
        Backend,
        Workspace,
    ) {
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHello.\n\\end{document}\n",
        )
        .unwrap();
        let dirs = Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        (tmp, proj, dirs, backend, ws)
    }

    #[test]
    fn wr8_add_user_word_persists_personal_dic_without_mutating_project_config() {
        let (_tmp, proj, dirs, backend, mut ws) = test_workspace();
        let settings = Settings::default();
        let gen_before = ws.spelling.checks.spell.generation;
        let words_ver_before = backend.shell.spell_words_version();

        ws.add_user_word(&backend, "  Eigenvalue  ".into());
        assert!(ws.spelling.checks.spell.generation > gen_before);

        let deadline = Instant::now() + Duration::from_secs(5);
        while backend.shell.spell_words_version() == words_ver_before {
            assert!(
                Instant::now() < deadline,
                "timed out persisting personal.dic"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Drain completion callback too.
        while let Ok(msg) = backend.rx.try_recv() {
            ws.on_msg(&backend, &settings, msg);
        }

        assert!(
            backend
                .shell
                .spell_user_words()
                .unwrap()
                .contains(&"Eigenvalue".to_owned())
        );
        let personal_dic = std::fs::read_to_string(dirs.data.join("personal.dic")).unwrap();
        assert!(personal_dic.lines().any(|l| l == "Eigenvalue"));
        assert!(!ws.info.config.words.contains(&"Eigenvalue".to_owned()));
        assert!(!proj.join("lemmata.toml").exists());
    }

    #[test]
    fn wr8_add_project_word_persists_lemmata_toml_without_touching_personal_dic() {
        let (_tmp, proj, dirs, backend, mut ws) = test_workspace();
        let settings = Settings::default();

        ws.add_project_word(&backend, "Qubit".into());
        assert!(ws.info.config.words.contains(&"Qubit".to_owned()));

        let deadline = Instant::now() + Duration::from_secs(5);
        while !proj.join("lemmata.toml").exists() {
            assert!(Instant::now() < deadline, "timed out saving lemmata.toml");
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let toml = std::fs::read_to_string(proj.join("lemmata.toml")).unwrap();
        assert!(toml.contains("Qubit"), "lemmata.toml missing Qubit: {toml}");
        assert!(!dirs.data.join("personal.dic").exists());
        assert!(
            !backend
                .shell
                .spell_user_words()
                .unwrap()
                .contains(&"Qubit".to_owned())
        );
    }

    #[test]
    fn bug124_grammar_error_drains_in_flight_and_asked_queue() {
        let (_tmp, _proj, _dirs, backend, mut ws) = test_workspace();
        ws.spelling
            .checks
            .grammar
            .configure("custom", "http://127.0.0.1:8010/v2/check", "en");
        let target = ws.spelling.checks.grammar.target.clone().unwrap();
        ws.spelling
            .checks
            .grammar
            .asked
            .insert("First paragraph.".into());
        ws.spelling
            .checks
            .grammar
            .asked
            .insert("Second paragraph.".into());
        ws.spelling.grammar_queue.push("Second paragraph.".into());
        ws.spelling.grammar_out = 1;
        ws.notices.clear();

        ws.on_check_msg(
            &backend,
            Msg::GrammarFound(
                target,
                "First paragraph.".into(),
                Err(crate::backend::PANIC_MESSAGE.into()),
            ),
        );

        assert_eq!(ws.spelling.grammar_out, 0, "in-flight counter must drain");
        assert!(
            ws.spelling.grammar_queue.is_empty(),
            "queued paragraphs must drain"
        );
        assert!(
            !ws.spelling
                .checks
                .grammar
                .asked
                .contains("First paragraph.")
                && !ws
                    .spelling
                    .checks
                    .grammar
                    .asked
                    .contains("Second paragraph."),
            "asked set must be cleared so a later edit can retry"
        );
        assert_eq!(ws.notices.len(), 1);
    }

    #[test]
    fn bug210_dictionary_notice_routes_through_push_notice_for_log_and_cap() {
        let (_tmp, _proj, _dirs, backend, mut ws) = test_workspace();
        ws.notices.clear();
        ws.notice_log.clear();
        ws.unread_notices = 0;

        for i in 0..8 {
            ws.push_notice(Notice::new(format!("Existing notice {i}"), Tone::Info));
        }
        assert_eq!(ws.notices.len(), 8);
        let unread_before = ws.unread_notices;

        ws.on_check_msg(
            &backend,
            Msg::Dictionary(lemmata_spell::Available {
                code: "de".into(),
                label: "German".into(),
                installed: false,
                bundled: false,
                size_kb: 2048,
            }),
        );

        assert_eq!(
            ws.notices.len(),
            8,
            "BUG-210: dictionary notice must respect push_notice 8-toast cap"
        );
        assert!(
            ws.notices
                .last()
                .is_some_and(|n| n.text.contains("German") && n.text.contains("2 MB")),
            "expected German dictionary notice in active toasts"
        );
        assert!(
            ws.notice_log
                .first()
                .is_some_and(|e| e.text.contains("German")),
            "BUG-210: dictionary notice must be recorded in notice_log"
        );
        assert_eq!(ws.unread_notices, unread_before + 1);
    }
}
