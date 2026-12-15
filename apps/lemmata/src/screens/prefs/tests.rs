use super::modal::show;
use super::sections::{commit_relay_url, key_storage, saved_key_note};
use super::snippets::snippets_list_max_height;
use super::{AiModelState, AppSection, Out, Prefs, Scope};
use crate::store::{Settings, Snippet};
use crate::theme::{self, Palette};
use eframe::egui::{self};

#[test]
fn a_key_kept_only_for_this_session_says_so() {
    use lemmata_ai::SecretStorage;
    let (label, warn) = key_storage(SecretStorage::SessionMemory);
    assert!(warn && label.contains("session"), "{label}");
    let note = saved_key_note("Claude", SecretStorage::SessionMemory);
    assert!(note.contains("restart"), "{note}");
    assert!(!key_storage(SecretStorage::Keyring).1);
    assert!(!key_storage(SecretStorage::EnvVar).1);
}

#[test]
fn snippets_max_height_never_panics_on_small_viewports() {
    for vh in [
        f32::NAN,
        f32::NEG_INFINITY,
        f32::INFINITY,
        -100.0,
        0.0,
        50.0,
        100.0,
        160.0,
        186.7,
        256.0,
        279.0,
        280.0,
        400.0,
        900.0,
    ] {
        let h = snippets_list_max_height(vh);
        assert!(h >= 80.0 && h.is_finite(), "vh={vh} -> h={h}");
    }
    assert_eq!(snippets_list_max_height(f32::NAN), 80.0);
    assert_eq!(snippets_list_max_height(f32::INFINITY), 80.0);
    assert_eq!(snippets_list_max_height(-50.0), 80.0);
    assert_eq!(snippets_list_max_height(186.7), 80.0);
    assert_eq!(snippets_list_max_height(256.0), 80.0);
    assert_eq!(snippets_list_max_height(400.0), 150.0);
    assert_eq!(snippets_list_max_height(900.0), 450.0);
}

#[test]
fn snippets_modal_renders_under_high_zoom_small_viewport() {
    let p = theme::LIGHT;
    let mut settings = Settings::default();
    let mut st = Prefs {
        snippets: Some(vec![Snippet {
            trigger: "thm".into(),
            body: "\\begin{theorem}\n  ${}\n\\end{theorem}".into(),
            description: "Theorem".into(),
        }]),
        only_snippets: true,
        ..Prefs::default()
    };
    let mut h = egui_kittest::Harness::builder()
        .with_size([300.0, 180.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .build_ui(move |ui| {
            let _ = show(ui.ctx(), &p, &mut st, &mut settings, None, false, None);
        });
    h.run_steps(2);
}

#[test]
fn language_section_routes_personal_dic_through_backend_shell_and_serializes_removal() {
    use crate::backend::{Backend, Msg, PrefsMsg};
    use crate::store::Dirs;
    use egui_kittest::kittest::Queryable;

    // WR-8: Language preferences routes `personal.dic` reads and removals through
    // `Backend`/`Shell` using `dirs.data` (isolated from `Dirs::system().data`), serializes
    // removals via `personal_words_busy` + monotonic op-id, and syncs `Shell::spell_words_version`.
    let tmp = crate::testing::tempdir().unwrap();
    let dirs = Dirs {
        config: tmp.path().join("config"),
        data: tmp.path().join("custom-data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir_all(&dirs.data).unwrap();
    let dic = dirs.data.join("personal.dic");
    std::fs::write(&dic, "beta\nalpha\ngamma\n").unwrap();

    let p = theme::LIGHT;
    let backend = Backend::new(egui::Context::default(), &dirs);
    let words_ver_before = backend.shell.spell_words_version();

    struct HarnessState {
        prefs: Prefs,
        settings: Settings,
        backend: Backend,
        last_out: Option<String>,
    }

    let state = HarnessState {
        prefs: Prefs {
            app_section: AppSection::Language,
            personal_words_open: true,
            ..Prefs::default()
        },
        settings: Settings::default(),
        backend,
        last_out: None,
    };

    let mut h = crate::testing::cpu_harness_state(
        [920.0, 660.0],
        p,
        move |ui, hs: &mut HarnessState| {
            while let Ok(msg) = hs.backend.rx.try_recv() {
                if let Msg::Prefs(PrefsMsg::PersonalWords { op, result, .. }) = msg {
                    hs.prefs.apply_personal_words(op, result);
                }
            }
            match show(
                ui.ctx(),
                &p,
                &mut hs.prefs,
                &mut hs.settings,
                None,
                false,
                None,
            ) {
                Some(Out::LoadPersonalWords) => {
                    let op = hs.prefs.begin_personal_words_op();
                    hs.last_out = Some("load".into());
                    hs.backend.spawn(move |shell| {
                        Msg::Prefs(PrefsMsg::PersonalWords {
                            op,
                            removed: false,
                            result: shell.spell_user_words(),
                        })
                    });
                }
                Some(Out::RemovePersonalWord(word)) => {
                    let op = hs.prefs.begin_personal_words_op();
                    hs.last_out = Some(format!("remove:{word}"));
                    hs.backend.spawn(move |shell| {
                        Msg::Prefs(PrefsMsg::PersonalWords {
                            op,
                            removed: true,
                            result: shell.spell_remove_user_word(word),
                        })
                    });
                }
                _ => {}
            }
        },
        state,
    );

    // Initial render triggers `Out::LoadPersonalWords` -> `shell.spell_user_words()` on `dirs.data`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.state().prefs.personal_words.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out loading personal.dic through Backend/Shell"
        );
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        h.state().prefs.personal_words.as_deref(),
        Some(&["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()][..])
    );
    assert!(!h.state().prefs.personal_words_busy);

    // Concurrent addition from another window / workspace before removal must be preserved.
    h.state()
        .backend
        .shell
        .spell_add_user_word("delta".into())
        .unwrap();

    // While an op is in flight (`personal_words_busy == true`), Remove buttons are disabled
    // and stale out-of-order responses from older op ids are ignored.
    let in_flight_op = h.state_mut().prefs.begin_personal_words_op();
    h.state_mut().last_out = None;
    h.run_steps(1);
    h.get_by_label("Remove beta").click();
    h.run_steps(1);
    assert_eq!(
        h.state().last_out,
        None,
        "Remove button must be disabled while a personal-word op is in flight"
    );
    // Stale reply (op - 1) must not clear `busy` or overwrite `personal_words`.
    h.state_mut()
        .prefs
        .apply_personal_words(in_flight_op - 1, Ok(vec!["stale_ghost".to_owned()]));
    assert!(h.state().prefs.personal_words_busy);
    assert_eq!(
        h.state().prefs.personal_words.as_deref(),
        Some(&["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()][..])
    );
    // Finish the simulated op so buttons re-enable.
    h.state_mut().prefs.apply_personal_words(
        in_flight_op,
        Ok(vec![
            "alpha".to_owned(),
            "beta".to_owned(),
            "delta".to_owned(),
            "gamma".to_owned(),
        ]),
    );
    assert!(!h.state().prefs.personal_words_busy);
    h.run_steps(1);

    // Clicking Remove on "beta" routes through `Shell::spell_remove_user_word`, preserves
    // "delta", updates `dirs.data/personal.dic`, and bumps `shell.spell_words_version()`.
    h.get_by_label("Remove beta").click();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.state().prefs.personal_words_busy
        || h.state()
            .prefs
            .personal_words
            .as_ref()
            .is_some_and(|w| w.iter().any(|x| x == "beta"))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out removing personal word through Backend/Shell"
        );
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        h.state().prefs.personal_words.as_deref(),
        Some(&["alpha".to_owned(), "delta".to_owned(), "gamma".to_owned()][..])
    );
    assert_eq!(
        std::fs::read_to_string(&dic).unwrap(),
        "alpha\ndelta\ngamma\n"
    );
    assert!(
        h.state().backend.shell.spell_words_version() > words_ver_before,
        "removing a personal word through Shell must bump spell_words_version for Workspace sync"
    );
}

#[test]
fn bug156_deleting_snippet_preserves_stable_text_edit_ids_for_remaining_rows() {
    use egui_kittest::kittest::Queryable;

    let p = theme::LIGHT;
    struct SnipState {
        prefs: Prefs,
        settings: Settings,
    }
    let state = SnipState {
        prefs: Prefs {
            snippets: Some(vec![
                Snippet {
                    trigger: "aa".into(),
                    body: "first".into(),
                    description: "First".into(),
                },
                Snippet {
                    trigger: "bb".into(),
                    body: "second".into(),
                    description: "Second".into(),
                },
                Snippet {
                    trigger: "cc".into(),
                    body: "third".into(),
                    description: "Third".into(),
                },
            ]),
            only_snippets: true,
            ..Prefs::default()
        },
        settings: Settings::default(),
    };
    let mut h = crate::testing::cpu_harness_state(
        [760.0, 620.0],
        p,
        move |ui, s: &mut SnipState| {
            let _ = show(
                ui.ctx(),
                &p,
                &mut s.prefs,
                &mut s.settings,
                None,
                false,
                None,
            );
        },
        state,
    );
    h.run_steps(2);
    // Focus the 2nd snippet's Trigger field (`bb`) and capture its egui widget ID.
    h.query_all_by_label("Trigger").nth(1).unwrap().click();
    h.run_steps(2);
    let second_trigger_id = h
        .ctx
        .memory(|m| m.focused())
        .expect("second trigger input must be focused");

    // Delete the 1st snippet (`aa`): row IDs must stay bound to `bb` and `cc`.
    h.query_all_by_label("Delete snippet")
        .next()
        .unwrap()
        .click();
    h.run_steps(2);
    let remaining: Vec<String> = h
        .state()
        .prefs
        .snippets
        .as_ref()
        .unwrap()
        .iter()
        .map(|sn| sn.trigger.clone())
        .collect();
    assert_eq!(remaining, vec!["bb", "cc"]);
    // Clicking the remaining 1st Trigger input (`bb`) must focus the exact same widget ID,
    // proving egui TextEdit state did not shift onto `cc`.
    h.query_all_by_label("Trigger").next().unwrap().click();
    h.run_steps(2);
    let bb_trigger_id = h
        .ctx
        .memory(|m| m.focused())
        .expect("bb trigger input must be focused");
    assert_eq!(
        bb_trigger_id, second_trigger_id,
        "deleting an earlier snippet must not shift widget IDs onto the next row"
    );
}

#[test]
fn ai_profile_inputs_render_cleanly() {
    use egui_kittest::kittest::{NodeT, Queryable};

    let p = theme::LIGHT;
    struct AiState {
        prefs: Prefs,
        settings: Settings,
    }
    let mut settings = Settings::default();
    settings.ai.enabled = true;
    let mut claude =
        lemmata_ai::AiProfile::preset("claude-1", lemmata_ai::ProviderKind::ClaudeCode);
    claude.name = "Claude Code".into();
    let mut anthropic =
        lemmata_ai::AiProfile::preset("anth-2", lemmata_ai::ProviderKind::Anthropic);
    anthropic.model = "claude-sonnet-live".into();
    settings.ai.profiles = vec![claude, anthropic];
    settings.ai.active_profile = Some("claude-1".into());
    let mut prefs = Prefs {
        app_section: AppSection::Ai,
        ..Prefs::default()
    };
    prefs.ai_models.insert(
        "anth-2".into(),
        AiModelState {
            loading: false,
            fetched_sig: Some("cached".into()),
            models: vec![
                lemmata_ai::ModelInfo::new(
                    "claude-sonnet-live",
                    "Claude Sonnet Live (claude-sonnet-live)",
                ),
                lemmata_ai::ModelInfo::new(
                    "claude-opus-live",
                    "Claude Opus Live (claude-opus-live)",
                ),
            ],
            error: None,
        },
    );
    let state = AiState { prefs, settings };
    let mut h = egui_kittest::Harness::builder()
        .with_size([780.0, 920.0])
        .with_context_setup(move |ctx| {
            theme::install_fonts(ctx);
            theme::apply(ctx, &p);
        })
        .wgpu()
        .build_ui_state(
            move |ui, s: &mut AiState| {
                let _ = show(
                    ui.ctx(),
                    &p,
                    &mut s.prefs,
                    &mut s.settings,
                    None,
                    false,
                    None,
                );
            },
            state,
        );
    h.run_steps(3);
    let first_input = |h: &egui_kittest::Harness<'_, AiState>, label: &str| {
        h.query_all_by_label(label)
            .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
            .unwrap_or_else(|| panic!("no TextInput labeled {label}"))
            .rect()
    };
    let first_label = |h: &egui_kittest::Harness<'_, AiState>, label: &str| {
        h.query_all_by_label(label)
            .find(|n| n.accesskit_node().role() == egui::accesskit::Role::Label)
            .unwrap_or_else(|| panic!("no Label labeled {label}"))
            .rect()
    };
    let name_box = first_input(&h, "Profile name");
    let model_lbl = first_label(&h, "Model");
    let model_select = h
        .query_all_by_label("Model")
        .find(|n| n.accesskit_node().role() != egui::accesskit::Role::Label)
        .expect("Model dropdown must exist")
        .rect();
    assert!((name_box.height() - 32.0).abs() <= 1.0, "{name_box:?}");
    assert!(
        (model_select.height() - 32.0).abs() <= 1.0,
        "{model_select:?}"
    );
    assert!(
        (model_lbl.center().y - model_select.center().y).abs() <= 2.0,
        "Model label ({model_lbl:?}) must be vertically centered with Model select ({model_select:?})"
    );
    // By default, low-level Binary and Base URL fields are tucked away under `Advanced`.
    assert_eq!(
        h.query_all_by_label("Binary").count(),
        0,
        "Binary override must be hidden until Advanced is opened"
    );
    assert_eq!(
        h.query_all_by_label("Base URL").count(),
        0,
        "Base URL override must be hidden until Advanced is opened"
    );

    if let Ok(dir) = std::env::var("LEMMATA_AI_PREVIEW_DIR") {
        let _ = std::fs::create_dir_all(&dir);
        let img = h.render().unwrap();
        img.save(std::path::Path::new(&dir).join("ai-prefs-collapsed.png"))
            .unwrap();
    }

    // Expand `Advanced` via click on card 1, and also open card 2 to verify Base URL bounds.
    h.query_all_by_label("Advanced").next().unwrap().click();
    h.run_steps(2);
    assert!(h.state().prefs.ai_advanced_open.contains("claude-1"));
    h.state_mut().prefs.ai_advanced_open.insert("anth-2".into());
    h.run_steps(2);
    h.query_all_by_label("Base URL")
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        .unwrap()
        .scroll_to_me();
    h.run_steps(2);

    let bin_box = first_input(&h, "Binary");
    let url_box = first_input(&h, "Base URL");
    assert!((bin_box.height() - 32.0).abs() <= 1.0, "{bin_box:?}");
    assert!(
        url_box.right() <= 760.0,
        "API Base URL input must stay inside the Settings dialog, got {url_box:?}"
    );

    if let Ok(dir) = std::env::var("LEMMATA_AI_PREVIEW_DIR") {
        let img = h.render().unwrap();
        img.save(std::path::Path::new(&dir).join("ai-prefs-expanded.png"))
            .unwrap();
    }
}

#[test]
fn a_typed_relay_address_is_cleaned_or_refused_and_the_saved_one_stays() {
    let mut s = Settings::default();
    assert_eq!(
        commit_relay_url(&mut s, " https://relay.example.org/ "),
        Ok(true)
    );
    assert_eq!(s.relay_url, "https://relay.example.org");
    assert_eq!(
        commit_relay_url(&mut s, "https://relay.example.org"),
        Ok(false),
        "the same address changes nothing"
    );
    let err = commit_relay_url(&mut s, "relay.example.org").unwrap_err();
    assert!(err.contains("not a web address"), "{err}");
    assert!(commit_relay_url(&mut s, "ftp://relay.example.org").is_err());
    assert_eq!(
        s.relay_url, "https://relay.example.org",
        "a bad address is not kept"
    );
}

#[test]
fn the_relay_section_is_listed_after_ai_and_before_updates() {
    let titles: Vec<&str> = AppSection::ALL.iter().map(|s| s.title()).collect();
    let at = |t: &str| titles.iter().position(|x| *x == t).unwrap();
    assert!(at("Relay / Privacy") == at("AI") + 1 && at("Relay / Privacy") + 1 == at("Updates"));
}

/// The Preferences window over a state, at `size`, as the app draws it.
fn prefs_harness(
    size: [f32; 2],
    p: Palette,
    st: Prefs,
) -> egui_kittest::Harness<'static, (Prefs, Settings)> {
    crate::testing::cpu_harness_state(
        size,
        p,
        move |ui, (st, s): &mut (Prefs, Settings)| {
            let _ = show(ui.ctx(), &p, st, s, None, false, None);
        },
        (st, Settings::default()),
    )
}

#[test]
fn typing_in_the_search_box_swaps_the_section_for_results() {
    use egui_kittest::kittest::Queryable;
    for (name, p) in [("light", theme::LIGHT), ("dark", theme::DARK)] {
        let mut h = prefs_harness([1000.0, 700.0], p, Prefs::default());
        h.run_steps(2);
        assert!(h.query_by_label("Search results").is_none(), "{name}");
        h.get_by_label("Search settings").click();
        h.get_by_label("Search settings").type_text("share");
        h.run_steps(3);
        assert_eq!(h.state().0.search, "share", "{name}");
        assert!(
            h.query_all_by_label("Search results").next().is_some(),
            "{name}"
        );
        assert!(
            h.query_all_by_label("Share for review, in Relay / Privacy")
                .next()
                .is_some(),
            "{name}: the matching setting is listed with its section"
        );
        // Unrelated settings are not.
        assert!(
            h.query_all_by_label("Indentation, in Editing")
                .next()
                .is_none(),
            "{name}"
        );
    }
}

#[test]
fn a_result_opens_its_section_and_ends_the_search() {
    use egui_kittest::kittest::Queryable;
    let st = Prefs {
        search: "indent".into(),
        ..Prefs::default()
    };
    let mut h = prefs_harness([1000.0, 700.0], theme::LIGHT, st);
    h.run_steps(2);
    assert!(h.state().0.searching());
    h.get_by_label("Indentation, in Editing").click();
    h.run_steps(3);
    let st = &h.state().0;
    assert!(!st.searching(), "the search is over");
    assert_eq!(st.app_section, AppSection::Editing);
    assert!(h.query_all_by_label("Search results").next().is_none());
    // The Editing section's own rows are back.
    assert!(h.query_all_by_label("Wrap long lines").next().is_some());
}

#[test]
fn a_search_with_no_match_says_so() {
    use egui_kittest::kittest::Queryable;
    let st = Prefs {
        search: "qqqzzz".into(),
        ..Prefs::default()
    };
    let mut h = prefs_harness([1000.0, 700.0], theme::DARK, st);
    h.run_steps(2);
    assert!(
        h.query_all_by_label("Nothing matches “qqqzzz”.")
            .next()
            .is_some()
    );
}

#[test]
fn escape_ends_a_search_before_it_closes_the_window() {
    let st = Prefs {
        search: "font".into(),
        ..Prefs::default()
    };
    let mut h = prefs_harness([1000.0, 700.0], theme::LIGHT, st);
    h.run_steps(2);
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert!(h.state().0.search.is_empty(), "the first Escape clears it");
}

#[test]
fn the_search_box_is_there_in_a_small_window_too() {
    use egui_kittest::kittest::Queryable;
    let mut h = prefs_harness([560.0, 420.0], theme::LIGHT, Prefs::default());
    h.run_steps(2);
    assert!(h.query_all_by_label("Search settings").next().is_some());
    crate::testing::assert_ui_geometry(&h, "compact prefs");
}

#[test]
fn jumping_to_a_setting_selects_its_section_and_clears_the_search() {
    let mut st = Prefs {
        search: "anything".into(),
        scope: Scope::Project,
        ..Prefs::default()
    };
    let i = crate::screens::prefs_search::index_of("Crash reports").unwrap();
    st.jump_to_setting(i);
    assert_eq!(st.scope, Scope::App);
    assert_eq!(st.app_section, AppSection::Privacy);
    assert!(st.search.is_empty() && !st.searching());
    // An index out of range changes the section of nothing.
    st.jump_to_setting(usize::MAX);
    assert_eq!(st.app_section, AppSection::Privacy);
}
