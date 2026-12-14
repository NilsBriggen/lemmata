use super::edit_bar::{heading, with_editor};
use super::tabs::tabs_to_the_right;
use super::toolbar::{ENGINES, engine_name};
use crate::backend::Backend;
use crate::icons::{self};
use crate::paths::FileKey;
use crate::shortcuts::{display, keys_of};
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, MenuItem, MenuResult, Size};
use crate::workspace::{Action, Menu, Tone, Workspace, tree};
use eframe::egui::{self, CornerRadius, FontId, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use lemmata_project::Engine;

// ── Menus ──────────────────────────────────────────────────────────────────
pub fn menus(
    ctx: &egui::Context,
    p: &Palette,
    ws: &mut Workspace,
    settings: &mut Settings,
    backend: &Backend,
    action: &mut Option<Action>,
) {
    let Some(menu) = ws.menu.clone() else { return };
    let id = egui::Id::unique(("workspace-menu", std::mem::discriminant(&menu)));
    match menu {
        Menu::Main(anchor) => {
            use crate::workspace::palette::label;
            // The palette's commands, by id; "" is a separator, "#…" a heading.
            const MENU: [&str; 30] = [
                "#Project",
                "close",
                "project-settings",
                "save-template",
                "words",
                "preflight",
                "",
                "#Tools",
                "git",
                "history",
                "snapshot",
                "comments",
                "todos",
                "bib-manager",
                "format",
                "reindent",
                "focus",
                "",
                "#Export",
                "preflight",
                "export-pdf",
                "export-zip",
                "export-arxiv",
                "export-arxiv-flat",
                "",
                "#Help",
                "preferences",
                "shortcuts",
                "guide",
                "report",
                "palette",
            ];
            let hints: Vec<String> = MENU
                .iter()
                .map(|id| match *id {
                    "snapshot" | "focus" | "shortcuts" | "palette" | "reindent" => {
                        display(keys_of(id))
                    }
                    _ => String::new(),
                })
                .collect();
            let items: Vec<MenuItem> = MENU
                .iter()
                .zip(&hints)
                .map(|(id, hint)| match *id {
                    "" => MenuItem::Separator,
                    h if h.starts_with('#') => MenuItem::Heading(&h[1..]),
                    "palette" => MenuItem::plain("Command palette").hint(hint),
                    id if hint.is_empty() => MenuItem::plain(label(id, ws.focus_mode)),
                    id => MenuItem::plain(label(id, ws.focus_mode)).hint(hint),
                })
                .collect();
            match widgets::drop_menu(ctx, p, id, anchor, false, &items) {
                MenuResult::Open => {}
                MenuResult::Closed => ws.menu = None,
                MenuResult::Clicked(i) => {
                    ws.menu = None;
                    match MENU[i] {
                        "palette" => {
                            ws.open_palette(crate::workspace::palette::Kind::Commands, settings)
                        }
                        id => {
                            if let Some(a) = ws.run_command(ctx, id, backend, settings) {
                                *action = Some(a);
                            }
                        }
                    }
                }
            }
        }
        Menu::Compile(anchor) => {
            let cfg = ws.info.config.clone();
            let chapters = ws.main_included_chapters();
            let live_inc = ws.main_has_live_includeonly();
            let chapters_label = if cfg.include_only.is_empty() {
                "Chapters (All)".to_owned()
            } else {
                format!("Chapters ({}/{})", cfg.include_only.len(), chapters.len())
            };
            let chapters_hint = if live_inc { "! ▸" } else { "▸" };
            let mut items = vec![
                MenuItem::Heading("Compile"),
                MenuItem::check("Every save", settings.auto_compile),
                MenuItem::check("Only on Ctrl+S", !settings.auto_compile),
                MenuItem::Separator,
                MenuItem::Heading("Compiler"),
            ];
            for (e, label) in ENGINES {
                if e == Engine::Tectonic && !ws.tectonic_installed && cfg.engine != Engine::Tectonic
                {
                    items.push(
                        MenuItem::check(label, false)
                            .hint("not installed")
                            .enabled(false),
                    );
                } else {
                    items.push(MenuItem::check(label, cfg.engine == e));
                }
            }
            items.extend([
                MenuItem::Separator,
                MenuItem::Heading("Mode"),
                MenuItem::check("Normal", !cfg.draft),
                MenuItem::check("Fast (draft)", cfg.draft),
            ]);
            if !chapters.is_empty() {
                items.push(MenuItem::Separator);
                items.push(MenuItem::plain(&chapters_label).hint(chapters_hint));
            }
            items.extend([
                MenuItem::Separator,
                MenuItem::Heading("When there's an error"),
                MenuItem::check("Keep going", !cfg.stop_on_error),
                MenuItem::check("Stop at the first error", cfg.stop_on_error),
                MenuItem::Separator,
                MenuItem::plain("Clear cached files"),
            ]);
            if ws.build.building {
                items.push(MenuItem::plain("Stop compiling"));
            }
            match widgets::drop_menu(ctx, p, id, anchor, true, &items) {
                MenuResult::Open => {}
                MenuResult::Closed => ws.menu = None,
                // By label: the positions shift with the engine list, chapters item, and Stop item.
                MenuResult::Clicked(i) => {
                    if let MenuItem::Item { label, .. } = items[i] {
                        match label {
                            "Every save" | "Only on Ctrl+S" => {
                                settings.auto_compile = label == "Every save";
                                *action = Some(Action::Settings);
                            }
                            "Normal" | "Fast (draft)" => ws.set_config(backend, settings, |c| {
                                c.draft = label == "Fast (draft)"
                            }),
                            "Keep going" | "Stop at the first error" => {
                                ws.set_config(backend, settings, |c| {
                                    c.stop_on_error = label == "Stop at the first error"
                                })
                            }
                            "Clear cached files" => {
                                ws.menu = None;
                                ws.clean(backend);
                            }
                            "Stop compiling" => {
                                ws.menu = None;
                                ws.stop_build(backend);
                            }
                            l if l == chapters_label => {
                                ws.menu = Some(Menu::Chapters(anchor));
                            }
                            _ => {
                                if let Some((e, _)) = ENGINES.iter().find(|(_, l)| *l == label) {
                                    let e = *e;
                                    // Keep `c.bib` unmutated on Tectonic selection (BUG-081 / EGM-M3):
                                    // Tectonic uses BibTeX internally without clobbering `lemmata.toml`.
                                    ws.set_config(backend, settings, |c| c.engine = e);
                                }
                            }
                        }
                    }
                }
            }
        }
        Menu::Chapters(anchor) => {
            chapters_menu(ctx, p, id, ws, settings, backend, anchor);
        }
        Menu::Targets(anchor) => {
            let targets = ws.info.config.targets.clone();
            let hints: Vec<String> = targets
                .iter()
                .map(|t| match t.engine {
                    Some(e) => format!("{} · {}", t.main, engine_name(e)),
                    None => t.main.clone(),
                })
                .collect();
            let mut items: Vec<MenuItem> = vec![MenuItem::Heading("Build targets")];
            for (t, h) in targets.iter().zip(&hints) {
                let on =
                    t.main == ws.info.main && t.engine.is_none_or(|e| e == ws.info.config.engine);
                items.push(MenuItem::check(&t.name, on).hint(h));
            }
            match widgets::drop_menu(ctx, p, id, anchor, false, &items) {
                MenuResult::Open => {}
                MenuResult::Closed => ws.menu = None,
                MenuResult::Clicked(i) => {
                    ws.menu = None;
                    if let Some(target) = targets.get(i.saturating_sub(1)).cloned() {
                        ws.select_target(backend, settings, target);
                    }
                }
            }
        }
        Menu::Notices(anchor) => {
            let screen = ctx.content_rect();
            let width = 360.0f32.min(screen.width() - 24.0);
            let max_h = 340.0f32.min(screen.height() - 80.0);
            let pos = pos2(
                (anchor.right() + 8.0).clamp(screen.left() + 8.0, screen.right() - width - 8.0),
                anchor
                    .bottom()
                    .clamp(screen.top() + 80.0, screen.bottom() - 8.0),
            );
            let seen_id = id.with("notices-seen");
            let frame = ctx.cumulative_frame_nr();
            let first = ctx
                .data(|d| d.get_temp::<u64>(seen_id))
                .is_none_or(|f| frame > f + 1);
            ctx.data_mut(|d| d.insert_temp(seen_id, frame));
            let mut close = !ws.modal_open()
                && !ws.app_modal_open
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            let mut clear = false;
            let area = egui::Area::new(egui::Id::unique("notices-drawer"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::LEFT_BOTTOM)
                .fixed_pos(pos)
                .show(ctx, |ui| {
                    ui.set_width(width);
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(theme::R_LG)
                        .shadow(p.shadow_lg)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(width - 20.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("Notifications")
                                        .font(FontId::new(13.0, theme::font::sans_600()))
                                        .color(p.ink),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if !ws.notice_log.is_empty()
                                            && Button::new("Clear")
                                                .kind(Kind::Ghost)
                                                .size(Size::Sm)
                                                .show(ui, p)
                                                .clicked()
                                        {
                                            clear = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(6.0);
                            if ws.notice_log.is_empty() {
                                ui.label(
                                    egui::RichText::new("No notifications yet.")
                                        .size(12.5)
                                        .color(p.muted),
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("notice-history")
                                    .max_height(max_h - 48.0)
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 6.0;
                                        for entry in &ws.notice_log {
                                            let (icon, color) = match entry.tone {
                                                Tone::Ok => (icons::CIRCLE_CHECK, p.ok),
                                                Tone::Error => (icons::CIRCLE_ALERT, p.error),
                                                Tone::Info => (icons::INFO, p.accent),
                                            };
                                            egui::Frame::new()
                                                .fill(p.surface_2)
                                                .corner_radius(theme::R)
                                                .inner_margin(egui::Margin::symmetric(8, 6))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal_top(|ui| {
                                                        ui.spacing_mut().item_spacing.x = 8.0;
                                                        icons::show(ui, icon, 14.0, color);
                                                        ui.vertical(|ui| {
                                                            ui.spacing_mut().item_spacing.y = 2.0;
                                                            ui.add(
                                                                egui::Label::new(
                                                                    egui::RichText::new(
                                                                        &entry.text,
                                                                    )
                                                                    .size(12.5)
                                                                    .color(p.ink),
                                                                )
                                                                .wrap(),
                                                            );
                                                            ui.label(
                                                                egui::RichText::new(
                                                                    crate::when::time_ms(
                                                                        entry.time_ms,
                                                                    ),
                                                                )
                                                                .size(11.0)
                                                                .color(p.muted),
                                                            );
                                                        });
                                                    });
                                                });
                                        }
                                    });
                            }
                        });
                });
            if clear {
                ws.notice_log.clear();
                ws.unread_notices = 0;
            }
            if !first
                && ctx.input(|i| i.pointer.any_pressed())
                && ctx
                    .pointer_interact_pos()
                    .is_some_and(|pt| !area.response.rect.contains(pt) && !anchor.contains(pt))
            {
                close = true;
            }
            if close {
                ctx.data_mut(|d| d.remove::<u64>(seen_id));
                ws.menu = None;
            }
        }
        Menu::EditMore(anchor) => {
            let items = [
                MenuItem::new(icons::LINK, "Link (\\href)"),
                MenuItem::new(icons::IMAGE, "Insert figure…"),
                MenuItem::new(icons::TABLE, "Insert table…"),
                MenuItem::new(icons::CODE, "Code block…"),
                MenuItem::Separator,
                MenuItem::new(icons::LIST, "Bulleted list"),
                MenuItem::new(icons::LIST_ORDERED, "Numbered list"),
            ];
            match widgets::drop_menu(ctx, p, id, anchor, false, &items) {
                MenuResult::Open => {}
                MenuResult::Closed => ws.menu = None,
                MenuResult::Clicked(i) => {
                    ws.menu = None;
                    match i {
                        0 => with_editor(ws, |e, ind| {
                            e.insert_template("\\href{${https://}}{${}}", ind)
                        }),
                        1 => ws.open_figure(),
                        2 => ws.open_table(),
                        3 => ws.menu = Some(Menu::Code(anchor)),
                        5 => with_editor(ws, |e, ind| {
                            e.insert_template("\\begin{itemize}\n\t\\item ${}\n\\end{itemize}", ind)
                        }),
                        6 => with_editor(ws, |e, ind| {
                            e.insert_template(
                                "\\begin{enumerate}\n\t\\item ${}\n\\end{enumerate}",
                                ind,
                            )
                        }),
                        _ => {}
                    }
                }
            }
        }
        Menu::Sort(anchor) => {
            let sorts = [
                ("name", "Name"),
                ("type", "Type"),
                ("modified", "Last modified"),
                ("size", "Size"),
            ];
            let mut items = vec![MenuItem::Heading("Sort by")];
            for (k, l) in sorts {
                items.push(MenuItem::check(l, settings.tree_sort == k));
            }
            items.extend([
                MenuItem::Separator,
                MenuItem::check("Folders first", settings.tree_folders_first),
                MenuItem::Separator,
                MenuItem::plain("Collapse all folders"),
                MenuItem::plain("Expand all folders"),
            ]);
            match widgets::drop_menu(ctx, p, id, anchor, true, &items) {
                MenuResult::Open => {}
                MenuResult::Closed => ws.menu = None,
                MenuResult::Clicked(i) => match i {
                    1..=4 => {
                        settings.tree_sort = sorts[i - 1].0.into();
                        *action = Some(Action::Settings);
                    }
                    6 => {
                        settings.tree_folders_first = !settings.tree_folders_first;
                        *action = Some(Action::Settings);
                    }
                    8 => {
                        crate::workspace::files::all_dir_paths(&ws.info.tree, &mut ws.collapsed);
                        ws.menu = None;
                    }
                    9 => {
                        ws.collapsed.clear();
                        ws.menu = None;
                    }
                    _ => {}
                },
            }
        }
        Menu::Heading(anchor) => {
            let hs = [
                ("section", "Section"),
                ("subsection", "Subsection"),
                ("subsubsection", "Subsubsection"),
                ("paragraph", "Paragraph"),
                ("chapter", "Chapter"),
            ];
            let items: Vec<MenuItem> = hs.iter().map(|(_, l)| MenuItem::plain(l)).collect();
            match widgets::drop_menu(ctx, p, id, anchor, false, &items) {
                MenuResult::Open => {}
                MenuResult::Closed => ws.menu = None,
                MenuResult::Clicked(i) => {
                    ws.menu = None;
                    let name = hs[i].0;
                    with_editor(ws, |e, ind| heading(e, name, ind));
                }
            }
        }
        Menu::Code(anchor) => {
            let langs = crate::editor::complete::CODE_LANGUAGES;
            let mut items = vec![MenuItem::Heading("Code block")];
            items.extend(langs.iter().map(|(l, _, _)| MenuItem::plain(l)));
            match widgets::drop_menu(ctx, p, id, anchor, false, &items) {
                MenuResult::Open => {}
                MenuResult::Closed => ws.menu = None,
                MenuResult::Clicked(i) => {
                    ws.menu = None;
                    let lang = langs[i - 1].0;
                    // minted when the document already loads it; listings needs no shell escape.
                    Workspace::job(
                        backend,
                        |shell| shell.has_package("minted".into()).unwrap_or(false),
                        move |ws, b, minted| {
                            let (t, pkg) = crate::editor::complete::code_block(lang, minted);
                            with_editor(ws, |e, i| e.insert_template(&t, i));
                            ws.needs_package(b, pkg.into());
                        },
                    );
                }
            }
        }
        Menu::Tree(entry, at) => ws.tree_menu(ctx, p, backend, settings, entry, at),
        Menu::Tab(path, anchor) => {
            let pinned = ws.tabs.pinned.iter().any(|p| p.as_str() == path.as_str());
            let has_unpinned_others = ws
                .tabs
                .list
                .iter()
                .any(|t| *t != path && !ws.tabs.pinned.contains(t));
            let has_unpinned_right = tabs_to_the_right(&ws.tabs.list, &path)
                .iter()
                .any(|t| !ws.tabs.pinned.contains(t));
            let has_unpinned_any = ws.tabs.list.iter().any(|t| !ws.tabs.pinned.contains(t));
            let reopen = ws
                .tabs
                .closed
                .first()
                .map(|c| format!("Reopen {}", tree::base_name(c)));
            let mut items = vec![
                MenuItem::plain(if pinned { "Unpin" } else { "Pin" }),
                MenuItem::Separator,
                MenuItem::plain("Close").enabled(!pinned),
                MenuItem::plain("Close others").enabled(has_unpinned_others),
                MenuItem::plain("Close to the right").enabled(has_unpinned_right),
                MenuItem::plain("Close all").enabled(has_unpinned_any),
            ];
            if let Some(r) = &reopen {
                items.push(MenuItem::Separator);
                items.push(MenuItem::plain(r));
            }
            match widgets::drop_menu(ctx, p, id, anchor, false, &items) {
                MenuResult::Open => {}
                MenuResult::Closed => ws.menu = None,
                MenuResult::Clicked(k) => {
                    ws.menu = None;
                    // Closing "the others" or "all" leaves pinned tabs alone.
                    let unpinned = |ws: &Workspace, list: Vec<FileKey>| {
                        list.into_iter()
                            .filter(|t| !ws.tabs.pinned.contains(t))
                            .collect::<Vec<_>>()
                    };
                    let victims = match k {
                        0 => {
                            ws.toggle_pin(&path);
                            vec![]
                        }
                        2 => unpinned(ws, vec![FileKey::from(&path)]),
                        3 => unpinned(
                            ws,
                            ws.tabs
                                .list
                                .iter()
                                .filter(|t| **t != path)
                                .cloned()
                                .collect(),
                        ),
                        4 => unpinned(ws, tabs_to_the_right(&ws.tabs.list, &path).to_vec()),
                        5 => unpinned(ws, ws.tabs.list.clone()),
                        7 => {
                            ws.reopen_closed(backend);
                            vec![]
                        }
                        _ => vec![],
                    };
                    for t in victims {
                        ws.close_tab(backend, t.as_str(), settings);
                    }
                }
            }
        }
    }
}

/// Popover menu for `OV-8` partial-chapter builds (`\includeonly`), reachable both from the
/// Recompile dropdown (`Chapters (All)` / `Chapters (N/M)`) and the amber status-bar pill.
pub(super) fn chapters_menu(
    ctx: &egui::Context,
    p: &Palette,
    id: egui::Id,
    ws: &mut Workspace,
    settings: &Settings,
    backend: &Backend,
    anchor: Rect,
) {
    let chapters = ws.main_included_chapters();
    if chapters.is_empty() {
        ws.menu = None;
        return;
    }
    let live_inc = ws.main_has_live_includeonly();
    let include_only = ws.info.config.include_only.clone();
    let all_included = include_only.is_empty();
    let screen = ctx.content_rect();
    let width = 268.0_f32.min((screen.width() - 16.0).max(120.0));
    let max_h = 340.0_f32.min((screen.height() - 24.0).max(120.0));
    let size_id = id.with("chapters-size");
    let prev_size: Vec2 = ctx
        .data(|d| d.get_temp(size_id))
        .unwrap_or(vec2(width, 200.0_f32.min(max_h)));
    let menu_h = prev_size.y.min(max_h);
    let avail_below = screen.bottom() - anchor.bottom() - 12.0;
    let avail_above = anchor.top() - screen.top() - 12.0;
    let left_min = screen.left() + 8.0;
    let left_max = (screen.right() - width - 8.0).max(left_min);
    let left = (anchor.right() - width).clamp(left_min, left_max);
    let top_min = screen.top() + 8.0;
    let top_max = (screen.bottom() - menu_h - 8.0).max(top_min);
    let top = if menu_h <= avail_below {
        anchor.bottom() + 6.0
    } else if menu_h <= avail_above {
        anchor.top() - menu_h - 6.0
    } else if avail_below >= avail_above {
        (anchor.bottom() + 6.0).min(top_max)
    } else {
        (anchor.top() - menu_h - 6.0).max(top_min)
    }
    .clamp(top_min, top_max);

    let seen_id = id.with("chapters-seen");
    let frame = ctx.cumulative_frame_nr();
    let first = ctx
        .data(|d| d.get_temp::<u64>(seen_id))
        .is_none_or(|f| frame > f + 1);
    ctx.data_mut(|d| d.insert_temp(seen_id, frame));

    let mut close = !ws.modal_open()
        && !ws.app_modal_open
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let mut select_all = false;
    let mut toggle_chapter: Option<String> = None;

    let count_badge = if all_included {
        "All".to_owned()
    } else {
        format!("{}/{}", include_only.len(), chapters.len())
    };
    let inner_w = (width - 14.0).max(80.0);

    let area = egui::Area::new(egui::Id::unique("chapters-popover"))
        .order(egui::Order::Foreground)
        .constrain_to(screen.shrink(4.0))
        .fixed_pos(pos2(left, top))
        .show(ctx, |ui| {
            ui.set_width(width);
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(theme::R_LG)
                .shadow(p.shadow)
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(inner_w);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    // Header row.
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("CHAPTERS")
                                .font(FontId::new(11.0, theme::font::sans_600()))
                                .color(p.faint),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(&count_badge)
                                    .font(FontId::monospace(11.0))
                                    .color(if all_included { p.faint } else { p.warn }),
                            );
                        });
                    });

                    // Live `\includeonly{...}` warning when main.tex already sets it manually.
                    if live_inc {
                        egui::Frame::new()
                            .fill(p.warn_soft)
                            .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.35)))
                            .corner_radius(theme::R)
                            .inner_margin(egui::Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_width((inner_w - 16.0).max(60.0));
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    icons::show(ui, icons::TRIANGLE_ALERT, 14.0, p.warn);
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(
                                                "main.tex contains a live \\includeonly{…} command that may override this selection.",
                                            )
                                            .size(11.5)
                                            .color(p.ink_2),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                    }

                    // "All chapters" row.
                    if chapter_menu_row(ui, p, inner_w, "All chapters", all_included, true) {
                        select_all = true;
                    }

                    // Hairline separator.
                    let sep_y = ui.cursor().top();
                    ui.painter().hline(
                        (ui.max_rect().left() + 2.0)..=(ui.max_rect().left() + inner_w - 2.0),
                        sep_y,
                        Stroke::new(1.0, p.border),
                    );
                    ui.add_space(2.0);

                    // Chapter rows.
                    let scroll_h = (max_h - 110.0).clamp(80.0, 220.0);
                    egui::ScrollArea::vertical()
                        .id_salt("chapters-popover-list")
                        .max_height(scroll_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            let row_w = ui.available_width().max(60.0);
                            for ch in &chapters {
                                let checked = include_only.iter().any(|x| x == ch);
                                if chapter_menu_row(ui, p, row_w, ch, checked, false) {
                                    toggle_chapter = Some(ch.clone());
                                }
                            }
                        });
                });
        });
    ctx.data_mut(|d| d.insert_temp(size_id, area.response.rect.size()));

    if select_all {
        ws.clear_include_only(backend, settings);
    } else if let Some(ch) = toggle_chapter {
        ws.toggle_include_only_chapter(backend, settings, &ch);
    }

    if !first
        && ctx.input(|i| i.pointer.any_pressed())
        && ctx
            .pointer_interact_pos()
            .is_some_and(|pt| !area.response.rect.contains(pt) && !anchor.contains(pt))
    {
        close = true;
    }
    if close {
        ctx.data_mut(|d| d.remove::<u64>(seen_id));
        ws.menu = None;
    }
}

pub(super) fn chapter_menu_row(
    ui: &mut Ui,
    p: &Palette,
    width: f32,
    label: &str,
    checked: bool,
    emphasize: bool,
) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
    r.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::MenuItemCheckBox, true, checked, label)
    });
    if r.hovered() || r.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::R_SM), p.surface_3);
    }
    let check_x = rect.left() + 8.0;
    if checked {
        icons::paint(
            ui.painter(),
            Rect::from_min_size(pos2(check_x, rect.center().y - 6.5), Vec2::splat(13.0)),
            icons::CHECK,
            p.accent,
        );
    }
    let text_x = check_x + 20.0;
    let font = if emphasize {
        FontId::new(12.5, theme::font::sans_500())
    } else {
        FontId::proportional(12.5)
    };
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), font, p.ink);
    job.wrap.max_width = (rect.right() - text_x - 8.0).max(20.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let g = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter()
        .galley(pos2(text_x, rect.center().y - g.size().y / 2.0), g, p.ink);
    widgets::focus_ring(ui, &r, rect, p, theme::R_SM);
    r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}
