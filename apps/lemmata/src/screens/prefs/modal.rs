use super::rows::{scope_switch, setting_switch};
use super::sections::{commit_relay_url, show_app_section};
use super::snippets::snippets;
use super::{AppSection, Out, Prefs, ProjectCtx, Scope};
use crate::icons::{self};
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, Size};
use crate::workspace::project_settings::{self, ProjectSection};
use eframe::egui::{
    self, Align2, CornerRadius, FontId, Margin, Rect, RichText, Sense, Stroke, StrokeKind, pos2,
    vec2,
};

pub fn show(
    ctx: &egui::Context,
    p: &Palette,
    st: &mut Prefs,
    s: &mut Settings,
    tex: Option<&lemmata_shell::TexStatus>,
    system_dark: bool,
    mut project: Option<ProjectCtx<'_>>,
) -> Option<Out> {
    if st.snippets.is_some() {
        return snippets(ctx, p, st, s);
    }
    if st.only_snippets {
        return Some(Out::Close);
    }
    if project.is_none() {
        st.scope = Scope::App;
        st.unsaved_prompt = false;
    }

    let project_busy = project
        .as_ref()
        .and_then(|pr| pr.settings.as_deref())
        .is_some_and(|ps| ps.busy);
    let project_valid = project
        .as_ref()
        .and_then(|pr| pr.settings.as_deref())
        .is_none_or(|ps| ps.is_valid());
    let project_dirty = project
        .as_ref()
        .and_then(|pr| pr.settings.as_deref())
        .is_some_and(|ps| ps.is_dirty());
    let in_project_scope = st.scope == Scope::Project && project.is_some();
    // Preserve modal_editing safety on Project scope: clicking the scrim never discards edits.
    let backdrop_closes = !in_project_scope;

    let screen = ctx.content_rect();
    let w = 920.0f32.min(screen.width() - 40.0).max(320.0);
    let h = 660.0f32.min(screen.height() - 40.0).max(360.0);
    let compact = w < 740.0;

    let previous_focus = widgets::modal_focus_enter(ctx, "settings-modal");
    let any_popup_open = egui::Popup::is_any_open(ctx);
    let backdrop = egui::Area::new(egui::Id::unique("settings-backdrop"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, r) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(rect, 0, p.scrim_at(82));
            r
        });

    let mut out: Option<Out> = None;
    let mut close_requested = false;

    let searching = st.searching();
    let hits = if searching {
        crate::screens::prefs_search::search(&st.search).len()
    } else {
        0
    };
    let section_title = if searching {
        "Search results"
    } else {
        match st.scope {
            Scope::App => st.app_section.title(),
            Scope::Project => match st.project_section {
                ProjectSection::Build => "Build",
                ProjectSection::Trust => "Trust & safety",
            },
        }
    };
    let subtitle = match st.scope {
        Scope::App if searching => crate::screens::prefs_search::summary(&st.search, hits),
        Scope::App => "These apply to every project.".to_owned(),
        Scope::Project => format!(
            "Only for {}.",
            project.as_ref().map_or("this project", |pr| pr.name)
        ),
    };

    let area = egui::Area::new(egui::Id::unique("settings-modal"))
        .kind(egui::UiKind::Modal)
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_CENTER)
        .fixed_pos(screen.center());
    let layer = area.layer();
    ctx.memory_mut(|m| m.set_modal_layer(layer));
    let panel = area.show(ctx, |ui| {
        let (outer, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let rad = CornerRadius::same(theme::R_XL);
        ui.painter().add(p.shadow_lg.as_shape(outer, rad));
        ui.painter().rect(
            outer,
            rad,
            p.surface,
            Stroke::new(1.0, p.border),
            StrokeKind::Inside,
        );
        let inner = outer.shrink(1.0);
        let nav_w = 224.0;
        let (nav_rect, main_rect) = if compact {
            let nav_h = if project.is_some() { 94.0 } else { 52.0 };
            (
                Rect::from_min_size(inner.min, vec2(inner.width(), nav_h)),
                Rect::from_min_max(pos2(inner.left(), inner.top() + nav_h), inner.max),
            )
        } else {
            (
                Rect::from_min_size(inner.min, vec2(nav_w, inner.height())),
                Rect::from_min_max(pos2(inner.left() + nav_w, inner.top()), inner.max),
            )
        };

        // Sidebar nav surface (`surface_2`).
        let nav_rad = if compact {
            CornerRadius {
                nw: theme::R_XL - 1,
                ne: theme::R_XL - 1,
                sw: 0,
                se: 0,
            }
        } else {
            CornerRadius {
                nw: theme::R_XL - 1,
                ne: 0,
                sw: theme::R_XL - 1,
                se: 0,
            }
        };
        ui.painter().rect_filled(nav_rect, nav_rad, p.surface_2);
        if compact {
            ui.painter().hline(
                nav_rect.x_range(),
                nav_rect.bottom() - 0.5,
                Stroke::new(1.0, p.border),
            );
        } else {
            ui.painter().vline(
                nav_rect.right() - 0.5,
                nav_rect.y_range(),
                Stroke::new(1.0, p.border),
            );
        }

        // Left/top navigation content.
        let nav_inner = nav_rect.shrink2(if compact {
            vec2(12.0, 10.0)
        } else {
            vec2(12.0, 16.0)
        });
        let mut nav = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(nav_inner)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        if !compact {
            nav.horizontal(|ui| {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Settings")
                        .font(FontId::new(20.0, theme::font::display()))
                        .color(p.ink),
                );
            });
            nav.add_space(10.0);
        }
        if let Some(pr) = project.as_ref() {
            let picked = nav
                .add_enabled_ui(!project_busy, |ui| scope_switch(ui, p, pr.name, st.scope))
                .inner;
            if let Some(picked) = picked
                && picked != st.scope
            {
                match picked {
                    Scope::Project => {
                        st.unsaved_prompt = false;
                        if pr.settings.is_some() {
                            st.scope = Scope::Project;
                        } else {
                            out = Some(Out::OpenProjectScope);
                        }
                    }
                    Scope::App => {
                        if project_dirty {
                            st.unsaved_prompt = true;
                        } else {
                            st.scope = Scope::App;
                            st.unsaved_prompt = false;
                            out = Some(Out::DiscardProjectAndSwitchApp);
                        }
                    }
                }
            }
            nav.add_space(if compact { 8.0 } else { 12.0 });
        }
        if compact {
            egui::ScrollArea::horizontal()
                .id_salt("settings-nav-h")
                .show(&mut nav, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if st.scope == Scope::App {
                            ui.allocate_ui(vec2(170.0, 32.0), |ui| {
                                crate::screens::prefs_search::field(ui, p, &mut st.search);
                            });
                        }
                        match st.scope {
                            Scope::App => {
                                for sec in AppSection::ALL {
                                    if Button::new(sec.title())
                                        .with_icon(sec.icon())
                                        .kind(Kind::Ghost)
                                        .size(Size::Sm)
                                        .on(!searching && st.app_section == sec)
                                        .show(ui, p)
                                        .clicked()
                                    {
                                        st.app_section = sec;
                                        st.search.clear();
                                    }
                                }
                            }
                            Scope::Project => {
                                for (sec, icon, name) in [
                                    (ProjectSection::Build, icons::REFRESH_CW, "Build"),
                                    (ProjectSection::Trust, icons::FLAG, "Trust & safety"),
                                ] {
                                    if Button::new(name)
                                        .with_icon(icon)
                                        .kind(Kind::Ghost)
                                        .size(Size::Sm)
                                        .on(st.project_section == sec)
                                        .show(ui, p)
                                        .clicked()
                                    {
                                        st.project_section = sec;
                                    }
                                }
                            }
                        }
                    });
                });
        } else {
            nav.spacing_mut().item_spacing.y = 2.0;
            if st.scope == Scope::App {
                crate::screens::prefs_search::field(&mut nav, p, &mut st.search);
                nav.add_space(10.0);
            }
            match st.scope {
                Scope::App => {
                    for sec in AppSection::ALL {
                        if widgets::side_row(
                            &mut nav,
                            p,
                            Some(sec.icon()),
                            None,
                            sec.title(),
                            !searching && st.app_section == sec,
                            None,
                        )
                        .clicked()
                        {
                            st.app_section = sec;
                            st.search.clear();
                        }
                    }
                }
                Scope::Project => {
                    for (sec, icon, name) in [
                        (ProjectSection::Build, icons::REFRESH_CW, "Build"),
                        (ProjectSection::Trust, icons::FLAG, "Trust & safety"),
                    ] {
                        if widgets::side_row(
                            &mut nav,
                            p,
                            Some(icon),
                            None,
                            name,
                            st.project_section == sec,
                            None,
                        )
                        .clicked()
                        {
                            st.project_section = sec;
                        }
                    }
                }
            }
            // Version footer pinned at bottom of nav rail.
            let ver_rect = Rect::from_min_max(
                pos2(nav_inner.left() + 8.0, nav_inner.bottom() - 22.0),
                nav_inner.max,
            );
            ui.painter().text(
                pos2(ver_rect.left(), ver_rect.center().y),
                Align2::LEFT_CENTER,
                format!("Lemmata {}", env!("CARGO_PKG_VERSION")),
                FontId::proportional(12.0),
                p.faint,
            );
        }

        // Right main pane: header, scrollable body, footer.
        let head_h = 64.0;
        let foot_h = 52.0;
        let head_rect = Rect::from_min_size(main_rect.min, vec2(main_rect.width(), head_h));
        let foot_rect = Rect::from_min_max(
            pos2(main_rect.left(), main_rect.bottom() - foot_h),
            main_rect.max,
        );
        let body_rect = Rect::from_min_max(
            pos2(main_rect.left(), head_rect.bottom()),
            pos2(main_rect.right(), foot_rect.top()),
        );

        // Header (`s-head`).
        let mut head = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    pos2(head_rect.left() + 26.0, head_rect.top() + 18.0),
                    pos2(head_rect.right() - 18.0, head_rect.bottom() - 8.0),
                ))
                .layout(egui::Layout::left_to_right(egui::Align::Min)),
        );
        head.vertical(|ui| {
            ui.set_width((ui.available_width() - 40.0).max(120.0));
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                RichText::new(section_title)
                    .font(FontId::new(17.0, theme::font::sans_600()))
                    .color(p.ink),
            );
            ui.label(RichText::new(&subtitle).size(13.0).color(p.muted));
        });
        head.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            if Button::icon(icons::X, "Close")
                .enabled(!project_busy)
                .show_icon(ui, p)
                .clicked()
            {
                close_requested = true;
            }
        });

        // Scrollable body (`s-body`).
        let body_pad = Rect::from_min_max(
            pos2(body_rect.left() + 26.0, body_rect.top()),
            pos2(body_rect.right() - 18.0, body_rect.bottom()),
        );
        let mut body_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(body_pad)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let body_scroll = egui::ScrollArea::vertical()
            .id_salt((
                "settings-body",
                st.scope as u8,
                st.app_section as u8,
                st.project_section as u8,
            ))
            .auto_shrink([false, false])
            .show(&mut body_ui, |ui| {
                let content_w = (ui.available_width() - 8.0).max(160.0);
                ui.set_width(content_w);
                ui.spacing_mut().item_spacing.y = 0.0;

                if !project_dirty {
                    st.unsaved_prompt = false;
                }
                if st.unsaved_prompt && in_project_scope && project_dirty {
                    egui::Frame::new()
                        .fill(p.warn_soft)
                        .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.35)))
                        .corner_radius(theme::R_MD)
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                                icons::show(ui, icons::TRIANGLE_ALERT, 15.0, p.warn);
                                ui.label(
                                    RichText::new("You have unsaved project settings.")
                                        .font(FontId::new(12.5, theme::font::sans_500()))
                                        .color(p.ink),
                                );
                                if Button::new("Save & switch")
                                    .kind(Kind::Primary)
                                    .size(Size::Sm)
                                    .enabled(project_valid && !project_busy)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    st.close_after_project_save = false;
                                    out = Some(Out::SaveProject);
                                }
                                if Button::new("Discard & switch")
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .enabled(!project_busy)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    st.scope = Scope::App;
                                    st.unsaved_prompt = false;
                                    out = Some(Out::DiscardProjectAndSwitchApp);
                                }
                            });
                        });
                    ui.add_space(10.0);
                }

                match st.scope {
                    Scope::App if searching => {
                        if let Some(i) = crate::screens::prefs_search::results(ui, p, &st.search) {
                            st.jump_to_setting(i);
                        }
                    }
                    Scope::App => {
                        show_app_section(ui, p, st, s, tex, system_dark, &mut out);
                    }
                    Scope::Project => {
                        ui.spacing_mut().item_spacing.y = 14.0;
                        if let Some(pr) = project.as_mut()
                            && let Some(ps) = pr.settings.as_deref_mut()
                        {
                            if let Some(err_msg) = ps.error.clone() {
                                egui::Frame::new()
                                    .fill(p.error_soft)
                                    .stroke(Stroke::new(1.0, p.error.gamma_multiply(0.35)))
                                    .corner_radius(theme::R_MD)
                                    .inner_margin(Margin::symmetric(12, 10))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                                            icons::show(ui, icons::CIRCLE_ALERT, 15.0, p.error);
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(err_msg)
                                                        .size(12.5)
                                                        .color(p.error),
                                                )
                                                .wrap(),
                                            );
                                        });
                                    });
                            }
                            ui.add_enabled_ui(!project_busy, |ui| match st.project_section {
                                ProjectSection::Build => {
                                    project_settings::show_build_section(ui, p, ps, pr.candidates)
                                }
                                ProjectSection::Trust => {
                                    project_settings::show_trust_section(
                                        ui,
                                        p,
                                        ps,
                                        pr.trusted,
                                        pr.was_shell_escape,
                                    );
                                    if !pr.trust_key.is_empty() {
                                        ui.add_space(10.0);
                                        let mut local_on = !s
                                            .ai
                                            .disabled_projects
                                            .iter()
                                            .any(|k| k == pr.trust_key);
                                        if setting_switch(
                                            ui,
                                            p,
                                            "AI for this project, on this computer only",
                                            Some("Only affects you. Your collaborators keep their own choice."),
                                            &mut local_on,
                                            "AI for this project, on this computer only",
                                            false,
                                        ) {
                                            s.ai.set_project_disabled(pr.trust_key, !local_on);
                                            if out.is_none() {
                                                out = Some(Out::Changed);
                                            }
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
                ui.add_space(16.0);
            });
        widgets::scroll_fade(ui, p.surface, &body_scroll);

        // Footer (`s-foot`).
        ui.painter().hline(
            foot_rect.x_range(),
            foot_rect.top() + 0.5,
            Stroke::new(1.0, p.border),
        );
        let mut foot = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    pos2(foot_rect.left() + 26.0, foot_rect.top()),
                    pos2(foot_rect.right() - 20.0, foot_rect.bottom()),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        foot.spacing_mut().item_spacing.x = 8.0;
        if in_project_scope {
            let save_lbl = if project_busy { "Saving…" } else { "Save" };
            if Button::new(save_lbl)
                .kind(Kind::Primary)
                .enabled(project_valid && !project_busy)
                .show(&mut foot, p)
                .clicked()
            {
                st.close_after_project_save = true;
                out = Some(Out::SaveProject);
            }
            if Button::new("Cancel")
                .kind(Kind::Ghost)
                .enabled(!project_busy)
                .show(&mut foot, p)
                .clicked()
            {
                close_requested = true;
            }
            foot.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new("Save writes them to lemmata.toml, so they travel with the project.")
                            .size(12.5)
                            .color(p.faint),
                    )
                    .truncate(),
                );
            });
        } else {
            if Button::new("Done")
                .kind(Kind::Primary)
                .show(&mut foot, p)
                .clicked()
            {
                close_requested = true;
            }
            foot.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new("Changes apply at once.")
                        .size(12.5)
                        .color(p.faint),
                );
            });
        }
    });

    panel
        .response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Dialog, true, "Settings"));

    if backdrop_closes
        && !project_busy
        && !any_popup_open
        && backdrop.inner.clicked()
        && !panel
            .response
            .rect
            .contains(backdrop.inner.interact_pointer_pos().unwrap_or_default())
    {
        close_requested = true;
    }
    if !project_busy
        && ctx.memory(|m| m.top_modal_layer() == Some(layer))
        && !any_popup_open
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        // Escape first ends a search, then closes the window.
        if st.searching() {
            st.search.clear();
        } else {
            close_requested = true;
        }
    }

    if close_requested {
        widgets::modal_focus_restore(ctx, "settings-modal", previous_focus);
        // A relay address still being typed counts if it is a usable one.
        let relay_typed = st
            .relay_url_edit
            .take()
            .is_some_and(|typed| matches!(commit_relay_url(s, &typed), Ok(true)));
        st.relay_url_error = None;
        if relay_typed || st.grammar_url_dirty || matches!(out, Some(Out::Changed)) {
            s.grammar_url = s.grammar_url.trim().to_owned();
            st.grammar_url_dirty = false;
            return Some(Out::CloseAndSave);
        }
        return Some(Out::Close);
    }
    out
}
