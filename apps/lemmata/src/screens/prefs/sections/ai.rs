use super::super::rows::setting_switch;
use super::super::{Prefs, spawn_ai_model_fetch};
use crate::icons::{self};
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, Size};
use eframe::egui::{self, FontId, Margin, RichText, Stroke, Ui, vec2};

/// Where a saved API key lives, in words short enough for the label beside the field, and
/// whether to warn: without an OS keychain the key is in memory only, gone after a restart.
pub(in crate::screens::prefs) fn key_storage(s: lemmata_ai::SecretStorage) -> (&'static str, bool) {
    match s {
        lemmata_ai::SecretStorage::Keyring => ("In OS keychain", false),
        lemmata_ai::SecretStorage::EnvVar => ("From env variable", false),
        lemmata_ai::SecretStorage::SessionMemory => ("This session only", true),
    }
}

pub(in crate::screens::prefs) fn saved_key_note(
    profile: &str,
    s: lemmata_ai::SecretStorage,
) -> String {
    if key_storage(s).1 {
        format!(
            "Saved API key for {profile} for this session only: no OS keychain was found, so enter it again after a restart."
        )
    } else {
        format!("Saved API key for {profile}.")
    }
}

pub(super) fn show(ui: &mut Ui, p: &Palette, st: &mut Prefs, s: &mut Settings) -> bool {
    let mut changed = false;
    changed |= setting_switch(
        ui,
        p,
        "Enable AI assistant",
        Some(
            "Off by default. When disabled, all AI panels, shortcuts, and network calls are hidden.",
        ),
        &mut s.ai.enabled,
        "Enable AI assistant",
        false,
    );
    if s.ai.enabled {
        changed |= setting_switch(
            ui,
            p,
            "External MCP bridge (lemmata mcp)",
            Some(
                "Let terminal agents (Claude Code, Codex, Gemini CLI) connect to this live window via `lemmata mcp` using a 0600 token file.",
            ),
            &mut s.ai.external_mcp,
            "External MCP bridge",
            false,
        );
        if s.ai.external_mcp {
            changed |= setting_switch(
                ui,
                p,
                "Allow gated tools over external MCP",
                Some(
                    "Expose file delete, lemmata.toml edits, Git commits, and shell tools to external MCP (each still requires in-app approval).",
                ),
                &mut s.ai.external_mcp_allow_gated,
                "Allow gated tools over external MCP",
                false,
            );
        }

        ui.add_space(10.0);
        ui.label(
            RichText::new("Local CLI harnesses")
                .font(FontId::new(13.0, theme::font::sans_600()))
                .color(p.ink),
        );
        ui.label(
                    RichText::new("Use your existing Claude Code, Gemini CLI, Codex, or OpenCode subscription without an API key.")
                        .size(12.0)
                        .color(p.muted),
                );
        ui.add_space(6.0);
        let harnesses = st
            .ai_harnesses
            .get_or_insert_with(lemmata_ai::detect_harnesses)
            .clone();
        ui.horizontal_wrapped(|ui| {
            for h in &harnesses {
                let found = h.path.is_some();
                let lbl = if found {
                    format!("+ {} (found)", h.label)
                } else {
                    format!("{} (not on PATH)", h.label)
                };
                if Button::new(&lbl)
                    .kind(Kind::Ghost)
                    .size(Size::Sm)
                    .enabled(found)
                    .show(ui, p)
                    .clicked()
                {
                    let id = format!("{}-{}", h.id, s.ai.profiles.len() + 1);
                    let mut prof = lemmata_ai::AiProfile::preset(id.clone(), h.kind);
                    prof.name = h.label.into();
                    prof.binary = Some(h.binary.into());
                    prof.args = h.default_args.iter().map(|a| (*a).into()).collect();
                    s.ai.profiles.push(prof);
                    if s.ai.active_profile.is_none() {
                        s.ai.active_profile = Some(id);
                    }
                    changed = true;
                }
            }
        });

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Provider profiles")
                    .font(FontId::new(13.0, theme::font::sans_600()))
                    .color(p.ink),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (lbl, kind) in [
                    ("+ Gemini", lemmata_ai::ProviderKind::Gemini),
                    ("+ Ollama", lemmata_ai::ProviderKind::OpenAiCompatible),
                    ("+ OpenAI", lemmata_ai::ProviderKind::OpenAi),
                    ("+ Anthropic", lemmata_ai::ProviderKind::Anthropic),
                ] {
                    if Button::new(lbl)
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        let id = format!("prof-{}", s.ai.profiles.len() + 1);
                        s.ai.profiles
                            .push(lemmata_ai::AiProfile::preset(id.clone(), kind));
                        if s.ai.active_profile.is_none() {
                            s.ai.active_profile = Some(id);
                        }
                        changed = true;
                    }
                }
            });
        });
        ui.add_space(6.0);

        let store = crate::workspace::ai::secret_store();

        // Drain completed background model-discovery fetches.
        while let Ok((prof_id, sig, res)) = st.ai_model_rx.try_recv() {
            let entry = st.ai_models.entry(prof_id.clone()).or_default();
            entry.loading = false;
            entry.fetched_sig = Some(sig);
            match res {
                Ok(models) => {
                    if let Some(pr) = s.ai.profiles.iter_mut().find(|p| p.id == prof_id)
                        && pr.model.trim().is_empty()
                        && let Some(first) = models.first()
                    {
                        pr.model = first.id.clone();
                        changed = true;
                    }
                    entry.models = models;
                    entry.error = None;
                }
                Err(err) => {
                    entry.error = Some(err);
                }
            }
        }

        let mut remove_idx: Option<usize> = None;
        let mut pending_fetches: Vec<(lemmata_ai::AiProfile, String, Option<String>)> = Vec::new();
        for (i, prof) in s.ai.profiles.iter_mut().enumerate() {
            let is_active = s.ai.active_profile.as_deref() == Some(&prof.id);
            let key_pair = store.get(&prof.id, prof.env_var.as_deref());
            let key_status = key_pair.as_ref().map(|(_, st)| *st);
            let resolved_key = key_pair.map(|(k, _)| k);
            let sig = format!(
                "{:?}|{}|{}|{}",
                prof.kind,
                prof.base_url.as_deref().unwrap_or(""),
                prof.binary.as_deref().unwrap_or(""),
                key_status.is_some()
            );

            #[cfg(not(test))]
            {
                let should_auto_fetch = match prof.kind {
                    lemmata_ai::ProviderKind::Anthropic
                    | lemmata_ai::ProviderKind::OpenAi
                    | lemmata_ai::ProviderKind::Gemini => key_status.is_some(),
                    lemmata_ai::ProviderKind::OpenAiCompatible => true,
                    lemmata_ai::ProviderKind::ClaudeCode => key_status.is_some(),
                    lemmata_ai::ProviderKind::Acp => {
                        let bin = prof.binary.as_deref().unwrap_or("gemini");
                        harnesses
                            .iter()
                            .any(|h| h.binary == bin && h.path.is_some())
                    }
                };
                let m_entry = st.ai_models.entry(prof.id.clone()).or_default();
                if should_auto_fetch
                    && !m_entry.loading
                    && m_entry.fetched_sig.as_deref() != Some(sig.as_str())
                {
                    pending_fetches.push((prof.clone(), sig.clone(), resolved_key.clone()));
                }
            }

            let prof_id = prof.id.clone();
            ui.push_id(prof_id, |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(
                        1.0,
                        if is_active { p.accent } else { p.border },
                    ))
                    .corner_radius(theme::R_MD)
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        let card_w = ui.available_width();
                        ui.set_width(card_w);
                        ui.spacing_mut().item_spacing.y = 8.0;

                        let label_w = 64.0;
                        let field_lbl = |ui: &mut Ui, text: &str| {
                            ui.allocate_ui_with_layout(
                                vec2(label_w, 32.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.label(RichText::new(text).size(12.0).color(p.muted));
                                },
                            );
                        };

                        // Row 1: profile name, kind badge, Active / Set active + Remove.
                        ui.allocate_ui_with_layout(
                            vec2(card_w, 32.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if ui
                                    .allocate_ui(vec2(156.0, 32.0), |ui| {
                                        let r = widgets::text_input(
                                            ui,
                                            p,
                                            &mut prof.name,
                                            "Profile name",
                                            false,
                                        );
                                        ui.ctx().accesskit_node_builder(r.id, |n| {
                                            n.set_label("Profile name")
                                        });
                                        r
                                    })
                                    .inner
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.label(
                                    RichText::new(prof.kind.label()).size(11.5).color(p.muted),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if Button::new("Remove")
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .show(ui, p)
                                            .clicked()
                                        {
                                            remove_idx = Some(i);
                                        }
                                        if !is_active
                                            && Button::new("Set active")
                                                .kind(Kind::Ghost)
                                                .size(Size::Sm)
                                                .show(ui, p)
                                                .clicked()
                                        {
                                            s.ai.active_profile = Some(prof.id.clone());
                                            changed = true;
                                        } else if is_active {
                                            ui.label(
                                                RichText::new("Active")
                                                    .size(11.5)
                                                    .color(p.accent_text),
                                            );
                                        }
                                    },
                                );
                            },
                        );

                        // Row 2: dynamic Model dropdown + Refresh button.
                        let m_state = st.ai_models.get(&prof.id).cloned().unwrap_or_default();
                        let mut merged = lemmata_ai::immediate_models(prof.kind);
                        for m in &m_state.models {
                            if !merged.iter().any(|e| e.id == m.id) {
                                merged.push(m.clone());
                            }
                        }

                        let custom_mode = st.ai_custom_model.contains(&prof.id);
                        let mut opts_owned: Vec<(String, String)> = Vec::new();
                        if merged.is_empty() && prof.model.trim().is_empty() {
                            let placeholder = if m_state.loading {
                                "Loading available models…"
                            } else if prof.kind.needs_api_key() && key_status.is_none() {
                                "Save API key below to load models"
                            } else {
                                "Click refresh to load available models"
                            };
                            opts_owned.push((String::new(), placeholder.to_owned()));
                        } else if !prof.model.trim().is_empty()
                            && !custom_mode
                            && !merged.iter().any(|m| m.id == prof.model)
                        {
                            opts_owned.push((prof.model.clone(), prof.model.clone()));
                        }
                        for m in &merged {
                            opts_owned.push((m.id.clone(), m.label.clone()));
                        }
                        opts_owned.push(("__custom__".into(), "Custom model ID…".into()));

                        let mut sel_val = if custom_mode {
                            "__custom__".to_owned()
                        } else {
                            prof.model.clone()
                        };
                        let opt_refs: Vec<(&str, &str)> = opts_owned
                            .iter()
                            .map(|(v, l)| (v.as_str(), l.as_str()))
                            .collect();

                        ui.allocate_ui_with_layout(
                            vec2(card_w, 32.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                field_lbl(ui, "Model");
                                let select_w = (ui.available_width() - 34.0).max(120.0);
                                let select_changed = ui
                                    .allocate_ui(vec2(select_w, 32.0), |ui| {
                                        widgets::select(ui, p, "Model", &mut sel_val, &opt_refs)
                                    })
                                    .inner;
                                if select_changed {
                                    if sel_val == "__custom__" {
                                        st.ai_custom_model.insert(prof.id.clone());
                                    } else {
                                        st.ai_custom_model.remove(&prof.id);
                                        prof.model = sel_val;
                                        changed = true;
                                    }
                                }
                                let refresh_tip = if m_state.loading {
                                    "Refreshing models…"
                                } else {
                                    "Refresh available models"
                                };
                                if Button::icon(icons::REFRESH_CW, "Refresh models")
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .icon_size(14.0)
                                    .enabled(!m_state.loading)
                                    .show_icon(ui, p)
                                    .on_hover_text(refresh_tip)
                                    .clicked()
                                {
                                    pending_fetches.push((
                                        prof.clone(),
                                        sig.clone(),
                                        resolved_key.clone(),
                                    ));
                                }
                            },
                        );

                        if st.ai_custom_model.contains(&prof.id) {
                            ui.allocate_ui_with_layout(
                                vec2(card_w, 32.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    field_lbl(ui, "Model ID");
                                    let w = ui.available_width().max(100.0);
                                    if ui
                                        .allocate_ui(vec2(w, 32.0), |ui| {
                                            let r = widgets::text_input(
                                                ui,
                                                p,
                                                &mut prof.model,
                                                "Enter exact model ID…",
                                                true,
                                            );
                                            ui.ctx().accesskit_node_builder(r.id, |n| {
                                                n.set_label("Custom model ID")
                                            });
                                            r
                                        })
                                        .inner
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                },
                            );
                        }

                        if let Some(err) = &m_state.error {
                            ui.label(RichText::new(err).size(11.0).color(p.warn));
                        }

                        // Row 3 (primary setup only): API key for cloud APIs, or Server URL for local Ollama.
                        if prof.kind.needs_api_key() {
                            let key_buf = st.ai_key_inputs.entry(prof.id.clone()).or_default();
                            ui.allocate_ui_with_layout(
                                vec2(card_w, 32.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    field_lbl(ui, "API key");
                                    let btn_reserve =
                                        if key_status.is_some() { 180.0 } else { 84.0 };
                                    let w = (ui.available_width() - btn_reserve).max(100.0);
                                    ui.allocate_ui(vec2(w, 32.0), |ui| {
                                        let r = widgets::masked_input(
                                            ui,
                                            p,
                                            key_buf,
                                            "Stored in OS keychain",
                                        );
                                        ui.ctx().accesskit_node_builder(r.id, |n| {
                                            n.set_label("API key")
                                        });
                                    });
                                    if Button::new("Save key")
                                        .kind(Kind::Ghost)
                                        .size(Size::Sm)
                                        .enabled(!key_buf.trim().is_empty())
                                        .show(ui, p)
                                        .clicked()
                                        && let Ok(where_stored) = store.set(&prof.id, key_buf)
                                    {
                                        let saved_key = key_buf.trim().to_owned();
                                        st.ai_status_note =
                                            Some(saved_key_note(&prof.name, where_stored));
                                        key_buf.clear();
                                        if let Some(m) = st.ai_models.get_mut(&prof.id) {
                                            m.fetched_sig = None;
                                        }
                                        pending_fetches.push((
                                            prof.clone(),
                                            format!("{sig}|saved"),
                                            Some(saved_key),
                                        ));
                                    }
                                    if let Some(where_stored) = key_status {
                                        let (label, warn) = key_storage(where_stored);
                                        ui.label(RichText::new(label).size(11.0).color(if warn {
                                            p.warn
                                        } else {
                                            p.ok
                                        }));
                                    }
                                },
                            );
                        } else if prof.kind == lemmata_ai::ProviderKind::OpenAiCompatible {
                            ui.allocate_ui_with_layout(
                                vec2(card_w, 32.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    field_lbl(ui, "Server");
                                    let mut url = prof.base_url.clone().unwrap_or_default();
                                    let w = ui.available_width().max(100.0);
                                    if ui
                                        .allocate_ui(vec2(w, 32.0), |ui| {
                                            let r = widgets::text_input(
                                                ui,
                                                p,
                                                &mut url,
                                                "http://localhost:11434/v1",
                                                true,
                                            );
                                            ui.ctx().accesskit_node_builder(r.id, |n| {
                                                n.set_label("Server URL")
                                            });
                                            r
                                        })
                                        .inner
                                        .changed()
                                    {
                                        prof.base_url = if url.trim().is_empty() {
                                            None
                                        } else {
                                            Some(url)
                                        };
                                        changed = true;
                                    }
                                },
                            );
                        }

                        // Collapsible Advanced disclosure for low-level overrides (binary path, CLI args,
                        // custom proxy Base URL, optional local-server token, shell permission).
                        let adv_open = st.ai_advanced_open.contains(&prof.id);
                        let adv_icon = if adv_open {
                            icons::CHEVRON_DOWN
                        } else {
                            icons::CHEVRON_RIGHT
                        };
                        let adv_resp = Button::new("Advanced")
                            .with_icon(adv_icon)
                            .icon_size(13.0)
                            .kind(Kind::Ghost)
                            .size(Size::Sm)
                            .show(ui, p);
                        if adv_resp.clicked() {
                            if adv_open {
                                st.ai_advanced_open.remove(&prof.id);
                            } else {
                                st.ai_advanced_open.insert(prof.id.clone());
                            }
                        }

                        if st.ai_advanced_open.contains(&prof.id) {
                            if prof.kind.is_local_harness() {
                                ui.allocate_ui_with_layout(
                                    vec2(card_w, 32.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        field_lbl(ui, "Binary");
                                        let mut bin = prof.binary.clone().unwrap_or_default();
                                        let default_bin =
                                            prof.kind.default_binary().unwrap_or("claude");
                                        let w = ui.available_width().max(100.0);
                                        if ui
                                            .allocate_ui(vec2(w, 32.0), |ui| {
                                                let r = widgets::text_input(
                                                    ui,
                                                    p,
                                                    &mut bin,
                                                    default_bin,
                                                    true,
                                                );
                                                ui.ctx().accesskit_node_builder(r.id, |n| {
                                                    n.set_label("Binary")
                                                });
                                                r
                                            })
                                            .inner
                                            .changed()
                                        {
                                            prof.binary = if bin.trim().is_empty() {
                                                None
                                            } else {
                                                Some(bin)
                                            };
                                            changed = true;
                                        }
                                    },
                                );
                                if prof.kind == lemmata_ai::ProviderKind::Acp {
                                    ui.allocate_ui_with_layout(
                                        vec2(card_w, 32.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 8.0;
                                            field_lbl(ui, "CLI args");
                                            let mut joined = prof.args.join(" ");
                                            let w = ui.available_width().max(100.0);
                                            if ui
                                                .allocate_ui(vec2(w, 32.0), |ui| {
                                                    let r = widgets::text_input(
                                                        ui,
                                                        p,
                                                        &mut joined,
                                                        "--experimental-acp",
                                                        true,
                                                    );
                                                    ui.ctx().accesskit_node_builder(r.id, |n| {
                                                        n.set_label("CLI arguments")
                                                    });
                                                    r
                                                })
                                                .inner
                                                .changed()
                                            {
                                                prof.args = joined
                                                    .split_whitespace()
                                                    .map(str::to_owned)
                                                    .collect();
                                                changed = true;
                                            }
                                        },
                                    );
                                }
                            } else if prof.kind != lemmata_ai::ProviderKind::OpenAiCompatible {
                                ui.allocate_ui_with_layout(
                                    vec2(card_w, 32.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        field_lbl(ui, "Base URL");
                                        let mut url = prof.base_url.clone().unwrap_or_default();
                                        let w = ui.available_width().max(100.0);
                                        if ui
                                            .allocate_ui(vec2(w, 32.0), |ui| {
                                                let r = widgets::text_input(
                                                    ui,
                                                    p,
                                                    &mut url,
                                                    "https://…",
                                                    true,
                                                );
                                                ui.ctx().accesskit_node_builder(r.id, |n| {
                                                    n.set_label("Base URL")
                                                });
                                                r
                                            })
                                            .inner
                                            .changed()
                                        {
                                            prof.base_url = if url.trim().is_empty() {
                                                None
                                            } else {
                                                Some(url)
                                            };
                                            changed = true;
                                        }
                                    },
                                );
                            } else {
                                let key_buf = st.ai_key_inputs.entry(prof.id.clone()).or_default();
                                ui.allocate_ui_with_layout(
                                    vec2(card_w, 32.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        field_lbl(ui, "API key");
                                        let w = (ui.available_width() - 84.0).max(100.0);
                                        ui.allocate_ui(vec2(w, 32.0), |ui| {
                                            let r = widgets::masked_input(
                                                ui,
                                                p,
                                                key_buf,
                                                "Optional bearer token",
                                            );
                                            ui.ctx().accesskit_node_builder(r.id, |n| {
                                                n.set_label("API key")
                                            });
                                        });
                                        if Button::new("Save key")
                                            .kind(Kind::Ghost)
                                            .size(Size::Sm)
                                            .enabled(!key_buf.trim().is_empty())
                                            .show(ui, p)
                                            .clicked()
                                            && let Ok(where_stored) = store.set(&prof.id, key_buf)
                                        {
                                            st.ai_status_note =
                                                Some(saved_key_note(&prof.name, where_stored));
                                            key_buf.clear();
                                        }
                                    },
                                );
                            }

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if widgets::switch(
                                    ui,
                                    p,
                                    &mut prof.allow_shell,
                                    "Allow approval-gated shell commands in trusted projects",
                                )
                                .clicked()
                                {
                                    changed = true;
                                }
                                ui.label(
                                    RichText::new(
                                        "Allow approval-gated shell commands in trusted projects",
                                    )
                                    .size(12.5)
                                    .color(p.ink),
                                );
                            });
                        }
                    });
            });
            ui.add_space(6.0);
        }
        for (prof, sig, key) in pending_fetches {
            spawn_ai_model_fetch(st, ui.ctx(), &prof, sig, key);
        }
        if let Some(idx) = remove_idx {
            let removed = s.ai.profiles.remove(idx);
            store.delete(&removed.id);
            if s.ai.active_profile.as_deref() == Some(&removed.id) {
                s.ai.active_profile = s.ai.profiles.first().map(|p| p.id.clone());
            }
            changed = true;
        }
        if let Some(note) = &st.ai_status_note {
            ui.label(RichText::new(note).size(12.0).color(p.muted));
        }
    }
    changed
}
