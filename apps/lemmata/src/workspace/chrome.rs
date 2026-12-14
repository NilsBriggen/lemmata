//! The editor screen's frame: Toolbar.svelte, Sidebar.svelte with Tree.svelte and Outline.svelte,
//! TabStrip.svelte, EditorToolbar.svelte, the status bar of App.svelte, and their menus.

use super::panels::SidePanel;
use super::{Action, Menu, Tone, Workspace, tree};
use crate::backend::Backend;
use crate::editor::commands::{self as cmd, Indent};
use crate::editor::view;
use crate::icons::{self, Icon};
use crate::paths::{FileKey, FolderKey};
use crate::shortcuts::{display, keys_of};
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, ChipTone, Kind, MenuItem, MenuResult, Size};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2,
    vec2,
};
use lemmata_project::Engine;

const ENGINES: [(Engine, &str); 4] = [
    (Engine::Pdflatex, "pdfLaTeX"),
    (Engine::Xelatex, "XeLaTeX"),
    (Engine::Lualatex, "LuaLaTeX"),
    (Engine::Tectonic, "Tectonic"),
];

fn engine_name(e: Engine) -> &'static str {
    ENGINES
        .iter()
        .find(|(x, _)| *x == e)
        .map_or("pdfLaTeX", |(_, n)| n)
}

// ── Left Icon Rail ─────────────────────────────────────────────────────────

pub fn rail(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    settings: &mut Settings,
    backend: &Backend,
) -> Option<Action> {
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, 0, p.app);
    let mut action = None;

    // Top logo mark (Version 2 Typeset Split) + 8 panel buttons.
    let top_rect = Rect::from_min_max(
        pos2(rect.left(), rect.top() + 8.0),
        pos2(rect.right(), rect.bottom() - 128.0),
    );
    let mut top = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(top_rect)
            .layout(egui::Layout::top_down(egui::Align::Center)),
    );
    top.spacing_mut().item_spacing.y = 4.0;
    let logo_resp = widgets::logo_button(&mut top, p, 32.0, "Lemmata");
    if logo_resp.on_hover_text("Back to all projects").clicked() {
        action = Some(Action::Library);
    }
    top.add_space(10.0);

    let errors = ws.build.errors();
    let warnings = ws.build.warnings();
    let issues = errors + warnings;
    let git_changes = ws.panels.git.status.len();
    let open_comments = ws
        .panels
        .comments
        .threads
        .iter()
        .filter(|t| !t.resolved)
        .count();
    let open = settings.sidebar_open && !ws.focus_mode;

    let nav_items: [(Icon, &str, &str, SidePanel); 3] = [
        (icons::FILES, "Files", "Project files", SidePanel::Files),
        (
            icons::LIST_TREE,
            "Outline",
            "Document outline",
            SidePanel::Outline,
        ),
        (
            icons::SEARCH,
            "Search",
            "Search in project (Ctrl+Shift+F)",
            SidePanel::Search,
        ),
    ];
    for (icon, label, tip, panel) in nav_items {
        if widgets::rail_button(
            &mut top,
            p,
            icon,
            label,
            open && ws.panels.side_panel == panel,
            true,
            None,
        )
        .on_hover_text(tip)
        .clicked()
            && ws.toggle_side(panel, backend, settings)
        {
            action = Some(Action::Settings);
        }
    }

    // Subtle 22 px horizontal divider between navigation and tools.
    top.add_space(3.0);
    let (sep_r, _) = top.allocate_exact_size(vec2(22.0, 1.0), Sense::hover());
    top.painter().hline(
        sep_r.x_range(),
        sep_r.center().y,
        Stroke::new(1.0, p.border),
    );
    top.add_space(3.0);

    let prob_badge = (issues > 0).then_some((
        issues,
        if errors > 0 {
            ChipTone::Error
        } else {
            ChipTone::Warn
        },
    ));
    let git_badge = (git_changes > 0).then_some((git_changes, ChipTone::Accent));
    let comment_badge = (open_comments > 0).then_some((open_comments, ChipTone::Accent));
    let git_tip = if ws.trusted {
        "Commit, pull and push with git"
    } else {
        "Git (disabled in restricted projects)"
    };
    type ToolItem<'a> = (Icon, &'a str, &'a str, SidePanel, Option<(usize, ChipTone)>);
    let tool_items: [ToolItem<'_>; 5] = [
        (
            icons::CIRCLE_ALERT,
            "Problems",
            "Build errors and warnings",
            SidePanel::Problems,
            prob_badge,
        ),
        (icons::GIT_BRANCH, "Git", git_tip, SidePanel::Git, git_badge),
        (
            icons::HISTORY,
            "History",
            "Snapshots of the project, to compare and restore",
            SidePanel::History,
            None,
        ),
        (
            icons::MESSAGE_SQUARE,
            "Comments",
            "Review comments",
            SidePanel::Comments,
            comment_badge,
        ),
        (
            icons::CIRCLE_CHECK,
            "To-dos",
            "TODO and FIXME notes",
            SidePanel::Todos,
            None,
        ),
    ];
    for (icon, label, tip, panel, badge) in tool_items {
        if widgets::rail_button(
            &mut top,
            p,
            icon,
            label,
            open && ws.panels.side_panel == panel,
            true,
            badge,
        )
        .on_hover_text(tip)
        .clicked()
            && ws.toggle_side(panel, backend, settings)
        {
            action = Some(Action::Settings);
        }
    }

    // Optional AI rail button: completely hidden unless enabled in Preferences and allowed for this project.
    if ws.ai_enabled(settings) {
        let ai_badge = (!ws.ai.pending_edits.is_empty())
            .then_some((ws.ai.pending_edits.len(), ChipTone::Accent));
        if widgets::rail_button(
            &mut top,
            p,
            icons::SPARKLES,
            "AI",
            open && ws.panels.side_panel == SidePanel::Ai,
            true,
            ai_badge,
        )
        .on_hover_text("AI assistant (Mod+K)")
        .clicked()
            && ws.toggle_side(SidePanel::Ai, backend, settings)
        {
            action = Some(Action::Settings);
        }
    }

    // Bottom pinned utilities: Notifications bell, All projects, Settings/Preferences.
    let bot_rect = Rect::from_min_max(
        pos2(rect.left(), rect.bottom() - 126.0),
        pos2(rect.right(), rect.bottom() - 10.0),
    );
    let mut bot = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bot_rect)
            .layout(egui::Layout::bottom_up(egui::Align::Center)),
    );
    bot.spacing_mut().item_spacing.y = 4.0;
    if widgets::rail_button(
        &mut bot,
        p,
        icons::SETTINGS,
        "Preferences",
        false,
        false,
        None,
    )
    .on_hover_text("Settings & preferences")
    .clicked()
    {
        action = Some(Action::Preferences);
    }
    if widgets::rail_button(
        &mut bot,
        p,
        icons::LAYOUT_GRID,
        "Back to all projects",
        false,
        false,
        None,
    )
    .on_hover_text("All projects")
    .clicked()
    {
        action = Some(Action::Library);
    }
    let bell_badge = (ws.unread_notices > 0).then_some((ws.unread_notices, ChipTone::Accent));
    let bell = widgets::rail_button(
        &mut bot,
        p,
        icons::BELL,
        "Notifications",
        matches!(ws.menu, Some(Menu::Notices(_))),
        true,
        bell_badge,
    )
    .on_hover_text(if ws.notice_log.is_empty() {
        "Notifications (none yet)"
    } else {
        "Notifications"
    });
    if bell.clicked() {
        ws.menu = if matches!(ws.menu, Some(Menu::Notices(_))) {
            None
        } else {
            ws.unread_notices = 0;
            Some(Menu::Notices(bell.rect))
        };
    }

    action
}

// ── Toolbar ────────────────────────────────────────────────────────────────

pub fn toolbar(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    settings: &mut Settings,
    backend: &Backend,
) -> Option<Action> {
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, 0, p.app);
    let mut action = None;
    let inner = Rect::from_min_max(
        pos2(rect.left() + 4.0, rect.top()),
        pos2(rect.right() - 8.0, rect.bottom()),
    );

    // Center: Editor | Split | PDF segmented control.
    let narrow = rect.width() < 960.0;
    let layout_options = [
        (Some(icons::FILE_CODE), "Editor"),
        (Some(icons::COLUMNS_2), "Split"),
        (Some(icons::FILE_TEXT), "PDF"),
    ];
    let center_w = widgets::segmented_width(ui, &layout_options, narrow);
    let center =
        Rect::from_center_size(pos2(rect.center().x, rect.center().y), vec2(center_w, 32.0));
    let mut c = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(center)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let layouts = ["editor", "split", "pdf"];
    let current = layouts
        .iter()
        .position(|l| *l == settings.layout)
        .unwrap_or(1);
    if let Some(i) = widgets::segmented(&mut c, p, &layout_options, current, narrow) {
        settings.layout = layouts[i].into();
        action = Some(Action::Settings);
    }

    // Left: Project menu trigger (project name + chevron) + / + active file path.
    let left = Rect::from_min_max(inner.min, pos2(center.left() - 12.0, inner.bottom()));
    let mut l = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(left)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    l.spacing_mut().item_spacing.x = 6.0;
    let proj_font = FontId::new(13.5, theme::font::sans_600());
    let proj_w = (l
        .painter()
        .layout_no_wrap(ws.info.name.clone(), proj_font.clone(), p.ink)
        .size()
        .x
        + 32.0)
        .min((left.width() * 0.65).max(80.0));
    let (prect, presp) = l.allocate_exact_size(vec2(proj_w, 30.0), Sense::click());
    presp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Project menu"));
    let menu_on = matches!(ws.menu, Some(Menu::Main(_)));
    if menu_on || presp.hovered() {
        l.painter().rect_filled(
            prect,
            CornerRadius::same(theme::R_MD),
            if menu_on { p.rail_active } else { p.surface_3 },
        );
    }
    let mut pjob = egui::text::LayoutJob::simple_singleline(ws.info.name.clone(), proj_font, p.ink);
    pjob.wrap.max_width = (prect.width() - 30.0).max(20.0);
    pjob.wrap.max_rows = 1;
    pjob.wrap.overflow_character = Some('…');
    let pg = l.fonts_mut(|f| f.layout_job(pjob));
    let pg_w = pg.size().x;
    l.painter().galley(
        pos2(prect.left() + 8.0, prect.center().y - pg.size().y / 2.0),
        pg,
        p.ink,
    );
    icons::paint(
        l.painter(),
        Rect::from_center_size(
            pos2(
                (prect.left() + 8.0 + pg_w + 10.0).min(prect.right() - 10.0),
                prect.center().y,
            ),
            Vec2::splat(13.0),
        ),
        icons::CHEVRON_DOWN,
        p.muted,
    );
    widgets::focus_ring(&l, &presp, prect, p, theme::R_MD);
    if presp
        .on_hover_text("Project menu")
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        ws.menu = if menu_on {
            None
        } else {
            Some(Menu::Main(prect))
        };
    }
    if let Some(active) = ws.tabs.active.as_deref()
        && l.available_width() > 64.0
    {
        l.label(egui::RichText::new("/").size(13.0).color(p.faint));
        l.add(egui::Label::new(egui::RichText::new(active).size(12.5).color(p.muted)).truncate());
    }

    // Right (right-to-left): Recompile split button, Build targets (if configured),
    // Build status indicator, Command palette pill (Ctrl+Shift+P).
    let right = Rect::from_min_max(pos2(center.right() + 12.0, inner.top()), inner.max);
    let mut r = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(right)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    r.spacing_mut().item_spacing.x = 0.0;
    let caret = Button::icon(icons::CHEVRON_DOWN, "Compile options")
        .kind(Kind::Primary)
        .radius(CornerRadius {
            nw: 0,
            sw: 0,
            ne: theme::R_MD,
            se: theme::R_MD,
        })
        .icon_size(14.0)
        .show_icon(&mut r, p);
    let div_col =
        Color32::from_rgba_unmultiplied(p.accent_ink.r(), p.accent_ink.g(), p.accent_ink.b(), 64);
    r.painter().vline(
        caret.rect.left(),
        caret.rect.y_range(),
        Stroke::new(1.0, div_col),
    );
    if caret.clicked() {
        ws.menu = if matches!(ws.menu, Some(Menu::Compile(_))) {
            None
        } else {
            Some(Menu::Compile(caret.rect))
        };
    }
    let building = ws.build.building;
    let angle = if building {
        r.ctx().request_repaint_after(theme::ANIMATION_FRAME);
        (r.input(|i| i.time) as f32 * std::f32::consts::TAU).rem_euclid(std::f32::consts::TAU)
    } else {
        0.0
    };
    let recompile = Button::new(if building { "Stop" } else { "Recompile" })
        .with_icon(icons::REFRESH_CW)
        .icon_angle(angle)
        .icon_size(14.0)
        .kind(Kind::Primary)
        .min_width(114.0)
        .radius(CornerRadius {
            nw: theme::R_MD,
            sw: theme::R_MD,
            ne: 0,
            se: 0,
        })
        .show(&mut r, p);
    if recompile.clicked() {
        if building {
            ws.stop_build(backend);
        } else {
            ws.recompile(backend, settings);
        }
    }
    let _ = recompile.on_hover_text(if building {
        "Stop compiling".to_owned()
    } else {
        format!("Recompile ({})", display(keys_of("recompile")))
    });

    r.add_space(8.0);
    r.spacing_mut().item_spacing.x = 8.0;

    // Optional build targets picker (only when lemmata.toml defines targets).
    if !ws.info.config.targets.is_empty() && r.available_width() > 96.0 {
        let active_target = ws
            .info
            .config
            .targets
            .iter()
            .find(|t| t.main == ws.info.main && t.engine.is_none_or(|e| e == ws.info.config.engine))
            .map(|t| t.name.as_str())
            .unwrap_or_else(|| tree::base_name(&ws.info.main));
        let tbtn = Button::new(&format!("{active_target} ▾"))
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .on(matches!(ws.menu, Some(Menu::Targets(_))))
            .show(&mut r, p)
            .on_hover_text("Switch build target");
        if tbtn.clicked() {
            ws.menu = if matches!(ws.menu, Some(Menu::Targets(_))) {
                None
            } else {
                Some(Menu::Targets(tbtn.rect))
            };
        }
    }

    // Build status indicator in the top bar.
    if let Some(o) = ws.build.outcome.as_ref().filter(|_| !ws.build.building)
        && r.available_width() > 90.0
    {
        use lemmata_tex::Status;
        if o.status == Status::Success {
            let secs = o.duration_ms as f64 / 1000.0;
            let partial = ws.build.partial.as_deref();
            let (visual, a11y) = match partial {
                Some(ch) => (
                    format!("Compiled {secs:.1} s · one chapter"),
                    format!("Compiled {ch} only, in {secs:.1} s"),
                ),
                None => (
                    format!("Compiled {secs:.1} s"),
                    format!("Compiled in {secs:.1} s"),
                ),
            };
            let g = r.painter().layout_no_wrap(
                visual.clone(),
                FontId::new(12.0, theme::font::sans_500()),
                p.ok,
            );
            let (srect, sresp) =
                r.allocate_exact_size(vec2(14.0 + g.size().x, 24.0), Sense::hover());
            sresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &a11y));
            r.painter()
                .circle_filled(pos2(srect.left() + 4.0, srect.center().y), 3.5, p.ok);
            r.painter().galley(
                pos2(srect.left() + 13.0, srect.center().y - g.size().y / 2.0),
                g,
                p.ok,
            );
            let finished = ws
                .build
                .finished_at
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|at| {
                    format!(
                        "Finished at {}",
                        crate::when::time_ms(at.as_millis() as f64)
                    )
                });
            let only = partial.map(|ch| {
                format!(
                    "Only {ch} was built while you type. Saving with Ctrl+S, Recompile and exports build all chapters."
                )
            });
            let hover = [only, finished, o.profile.summary()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n");
            if !hover.is_empty() {
                sresp.on_hover_text(hover);
            }
        } else {
            let errors = ws.build.errors();
            let text = match o.status {
                Status::Timeout => "Stopped: took too long".to_owned(),
                Status::Cancelled => "Stopped".to_owned(),
                _ if errors > 0 => {
                    format!("{errors} error{}", if errors == 1 { "" } else { "s" })
                }
                _ => "Compile failed".to_owned(),
            };
            if status_link(&mut r, text, p.error, "Build status: show problems", true).clicked()
                && ws.open_side(SidePanel::Problems, backend, settings)
            {
                action = Some(Action::Settings);
            }
        }
    }

    // Command palette pill (opens Command Palette — kept separate from Quick Open).
    let shortcut = display(keys_of("palette"));
    let kbd_g = r
        .painter()
        .layout_no_wrap(shortcut.clone(), FontId::monospace(10.5), p.faint);
    let pill_w = (26.0 + 74.0 + 8.0 + kbd_g.size().x + 16.0).max(204.0);
    if rect.width() >= 1140.0 && r.available_width() >= pill_w {
        let (prect, presp) = r.allocate_exact_size(vec2(pill_w, 30.0), Sense::click());
        presp
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Command palette"));
        let fill = if presp.hovered() {
            p.surface_2
        } else {
            p.surface
        };
        r.painter().rect(
            prect,
            CornerRadius::same(theme::R_MD),
            fill,
            Stroke::new(1.0, p.border),
            StrokeKind::Inside,
        );
        icons::paint(
            r.painter(),
            Rect::from_center_size(
                pos2(prect.left() + 15.0, prect.center().y),
                Vec2::splat(13.0),
            ),
            icons::SEARCH,
            p.faint,
        );
        let kbd_r = Rect::from_min_size(
            pos2(
                prect.right() - 7.0 - kbd_g.size().x - 8.0,
                prect.center().y - 9.0,
            ),
            vec2(kbd_g.size().x + 8.0, 18.0),
        );
        r.painter()
            .rect_filled(kbd_r, CornerRadius::same(4), p.surface_2);
        r.painter()
            .galley(kbd_r.center() - kbd_g.size() / 2.0, kbd_g, p.faint);
        let lbl_clip = Rect::from_min_max(
            pos2(prect.left() + 26.0, prect.top()),
            pos2(kbd_r.left() - 6.0, prect.bottom()),
        );
        r.painter().with_clip_rect(lbl_clip).text(
            pos2(prect.left() + 26.0, prect.center().y),
            Align2::LEFT_CENTER,
            "Commands…",
            FontId::proportional(12.0),
            p.muted,
        );
        widgets::focus_ring(&r, &presp, prect, p, theme::R_MD);
        if presp
            .on_hover_text(format!("Command palette ({shortcut})"))
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            ws.open_palette(super::palette::Kind::Commands, settings);
        }
    }

    action
}

// ── Files & Outline Sidebar Panels ─────────────────────────────────────────

pub fn files_panel(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    settings: &mut Settings,
    backend: &Backend,
) -> bool {
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, 0, p.app);

    let mut sort_rect = None;
    let mut act_click: Option<&'static str> = None;
    let rest = super::panels::side_head(ui, p, "Files", |ui| {
        for (icon, label) in [
            (icons::ARROW_UP_DOWN, "Sort and view"),
            (icons::UPLOAD, "Add files"),
            (icons::FOLDER_PLUS, "New folder"),
            (icons::FILE_PLUS, "New file"),
        ] {
            let b = Button::icon(icon, label)
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .icon_size(14.0)
                .show_icon(ui, p);
            if b.clicked() {
                if label == "Sort and view" {
                    sort_rect = Some(b.rect);
                } else {
                    act_click = Some(label);
                }
            }
        }
    });
    match act_click {
        Some("Add files") => ws.upload(backend, None),
        Some("New folder") => ws.new_item(true, None),
        Some("New file") => ws.new_item(false, None),
        _ => {}
    }
    if let Some(r) = sort_rect {
        ws.menu = if matches!(ws.menu, Some(Menu::Sort(_))) {
            None
        } else {
            Some(Menu::Sort(r))
        };
    }

    // Optional bottom Git branch footer when the project is a git repo.
    let branch_info = if ws.trusted {
        match &ws.panels.git.overview {
            Some(lemmata_git::Overview::Repo(r)) => Some((
                r.branch.clone().unwrap_or_else(|| "detached".into()),
                ws.panels.git.status.len(),
            )),
            _ => None,
        }
    } else {
        None
    };
    let footer_h = if branch_info.is_some() { 34.0 } else { 0.0 };
    let body = Rect::from_min_max(rest.min, pos2(rest.right(), rest.bottom() - footer_h));

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
    egui::ScrollArea::vertical()
        .id_salt("tree")
        .auto_shrink(false)
        .show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            tree_rows(ui, p, ws, settings, backend);
            let rest_sp = ui.available_rect_before_wrap();
            let r = ui.interact(rest_sp, ui.scope_id().with("tree-space"), Sense::click());
            if r.clicked() {
                ws.sel.selected.clear();
                ws.sel.focused = true;
                ui.ctx().memory_mut(|m| {
                    if let Some(f) = m.focused() {
                        m.surrender_focus(f);
                    }
                });
            }
            if r.secondary_clicked()
                && let Some(at) = r.interact_pointer_pos()
            {
                ws.menu = Some(Menu::Tree(None, Rect::from_min_size(at, Vec2::ZERO)));
            }
        });

    if let Some((branch, changes)) = branch_info {
        let foot = Rect::from_min_max(pos2(rest.left(), body.bottom()), rest.max);
        ui.painter()
            .hline(foot.x_range(), foot.top() + 0.5, Stroke::new(1.0, p.border));
        let btn_r = foot.shrink2(vec2(6.0, 3.0));
        let resp = ui
            .interact(btn_r, ui.scope_id().with("files-git-foot"), Sense::click())
            .on_hover_text("Open Git panel")
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.hovered() {
            ui.painter()
                .rect_filled(btn_r, CornerRadius::same(6), p.rail_active);
        }
        icons::paint(
            ui.painter(),
            Rect::from_center_size(
                pos2(btn_r.left() + 14.0, btn_r.center().y),
                Vec2::splat(13.0),
            ),
            icons::GIT_BRANCH,
            p.muted,
        );
        ui.painter().text(
            pos2(btn_r.left() + 26.0, btn_r.center().y),
            Align2::LEFT_CENTER,
            &branch,
            FontId::new(12.0, theme::font::mono_500()),
            p.ink_2,
        );
        if changes > 0 {
            ui.painter().text(
                pos2(btn_r.right() - 8.0, btn_r.center().y),
                Align2::RIGHT_CENTER,
                format!("{changes}"),
                FontId::new(11.0, theme::font::sans_600()),
                p.accent_text,
            );
        }
        widgets::focus_ring(ui, &resp, btn_r, p, theme::R);
        if resp.clicked() {
            ws.open_side(SidePanel::Git, backend, settings);
            return true;
        }
    }
    false
}

/// Per-project transient UI state for the Outline sidebar (`WF-5`), stored in egui temp data so
/// `OutlineMeta` refreshes on project analysis never wipe the active filter or Figs/Tables toggle.
#[derive(Clone, Default)]
struct OutlineUiState {
    filter_open: bool,
    filter: String,
    focus_filter: bool,
    show_floats: bool,
    context: Option<OutlineContext>,
}

#[derive(Clone)]
struct OutlineContext {
    file: String,
    line: usize,
    label: Option<String>,
    anchor: Rect,
}

/// A figure or table entry shown in the Outline when `"Figs/Tables"` is toggled on (`WF-5`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutlineFloat {
    pub is_table: bool,
    pub file: String,
    pub line: u32,
    pub caption: String,
    pub label: Option<String>,
}

fn float_env_kind(env: &str) -> Option<bool> {
    match env.trim_end_matches('*') {
        "figure" | "subfigure" | "wrapfigure" | "sidewaysfigure" => Some(false),
        "table" | "subtable" | "sidewaystable" | "longtable" => Some(true),
        _ => None,
    }
}

fn is_section_env(env: &str) -> bool {
    matches!(
        env.trim_end_matches('*'),
        "part" | "chapter" | "section" | "subsection" | "subsubsection" | "paragraph"
    )
}

/// Extracts braced argument of the first `\cmd*?[...]{...}` in `s` (handles balanced nested braces).
fn extract_braced_arg(s: &str, cmd: &str) -> Option<String> {
    if cmd.is_empty() {
        return None;
    }
    let mut search_from = 0usize;
    while let Some(rel) = s[search_from..].find(cmd) {
        let idx = search_from + rel;
        let after_cmd = idx + cmd.len();
        search_from = after_cmd;

        if cmd.starts_with('\\') {
            let backslashes = s[..idx].bytes().rev().take_while(|&b| b == b'\\').count();
            if backslashes % 2 == 1 {
                continue;
            }
        }

        let mut rest = &s[after_cmd..];
        // Require a command boundary so `\captionsetup` / `\labelformat` never collide with
        // `\caption` / `\label`.
        if rest.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        rest = rest.trim_start();
        // Skip optional `*` (e.g. `\caption*{...}`).
        if let Some(after_star) = rest.strip_prefix('*') {
            rest = after_star.trim_start();
        }
        // Skip optional `[...]` argument.
        if rest.starts_with('[') {
            let mut depth = 0usize;
            let mut end = None;
            for (i, ch) in rest.char_indices() {
                match ch {
                    '[' => depth += 1,
                    ']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            end = Some(i + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(e) = end else {
                continue;
            };
            rest = rest[e..].trim_start();
        }
        if !rest.starts_with('{') {
            continue;
        }
        let mut depth = 0usize;
        let mut start = None;
        for (i, ch) in rest.char_indices() {
            match ch {
                '{' => {
                    if depth == 0 {
                        start = Some(i + 1);
                    }
                    depth += 1;
                }
                '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return start.map(|a| rest[a..i].to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Scans an already-open `.tex` editor buffer in memory (zero disk I/O) for `\begin{figure}` /
/// `\begin{table}` floats, extracting their caption and label while respecting comments/verbatim.
pub(crate) fn scan_tex_floats(file: &str, text: &str) -> Vec<OutlineFloat> {
    use std::sync::LazyLock;
    static ENV_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\\(begin|end)\s*\{([^}]*)\}").unwrap());

    let mut scanner = lemmata_project::CodeScanner::default();
    let lines: Vec<String> = text
        .lines()
        .map(|l| scanner.mask_line(l).into_owned())
        .collect();
    let code = lines.join("\n");
    let mut starts = Vec::with_capacity(lines.len());
    let mut at = 0usize;
    for l in &lines {
        starts.push(at);
        at += l.len() + 1;
    }
    struct OpenFloat {
        env: String,
        is_table: bool,
        line: u32,
        body_from: usize,
    }
    let mut stack: Vec<OpenFloat> = Vec::new();
    let mut out = Vec::new();
    for m in ENV_RE.captures_iter(&code) {
        let whole = m.get(0).unwrap();
        let kind = &m[1];
        let env = &m[2];
        if kind == "begin" {
            if let Some(is_table) = float_env_kind(env) {
                let line = starts.partition_point(|&s| s <= whole.start()) as u32;
                stack.push(OpenFloat {
                    env: env.to_owned(),
                    is_table,
                    line: line.max(1),
                    body_from: whole.end(),
                });
            }
        } else if let Some(pos) = stack.iter().rposition(|o| o.env == env) {
            let open = stack.remove(pos);
            let body = &code[open.body_from..whole.start()];
            let caption = extract_braced_arg(body, "\\caption")
                .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            let label = extract_braced_arg(body, "\\label")
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty());
            out.push(OutlineFloat {
                is_table: open.is_table,
                file: file.to_owned(),
                line: open.line,
                caption,
                label,
            });
        }
    }
    for open in stack {
        let body = &code[open.body_from..];
        let caption = extract_braced_arg(body, "\\caption")
            .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let label = extract_braced_arg(body, "\\label")
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty());
        out.push(OutlineFloat {
            is_table: open.is_table,
            file: file.to_owned(),
            line: open.line,
            caption,
            label,
        });
    }
    out.sort_by_key(|f| f.line);
    out
}

/// Attaches figures and tables to headings in `\input` document order via `headings` (`WF-5`).
/// Returns `(before_heading, after_heading, top_level)` where `before_heading[i]` holds floats
/// appearing before the first heading in `headings[i].file`, `after_heading[i]` holds floats
/// under heading `i`, and `top_level` holds `main_file` floats when `headings` is empty.
pub(crate) fn attach_floats_in_document_order(
    headings: &[lemmata_project::Heading],
    floats: &[OutlineFloat],
    main_file: &str,
) -> (
    Vec<Vec<OutlineFloat>>,
    Vec<Vec<OutlineFloat>>,
    Vec<OutlineFloat>,
) {
    let n = headings.len();
    let mut before_heading = vec![Vec::new(); n];
    let mut after_heading = vec![Vec::new(); n];
    let mut top_level = Vec::new();
    let mut first_in_file: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for (i, h) in headings.iter().enumerate() {
        first_in_file.entry(&h.file).or_insert(i);
    }
    for f in floats {
        if let Some(idx) = headings
            .iter()
            .enumerate()
            .rfind(|(_, h)| h.file == f.file && h.line <= f.line)
            .map(|(i, _)| i)
        {
            after_heading[idx].push(f.clone());
        } else if let Some(&first_idx) = first_in_file.get(f.file.as_str()) {
            before_heading[first_idx].push(f.clone());
        } else if headings.is_empty() && f.file == main_file {
            top_level.push(f.clone());
        }
    }
    let sort_bucket = |bucket: &mut Vec<OutlineFloat>| {
        bucket.sort_by(|a, b| {
            a.line
                .cmp(&b.line)
                .then_with(|| a.is_table.cmp(&b.is_table))
                .then_with(|| a.label.cmp(&b.label))
        });
    };
    for b in &mut before_heading {
        sort_bucket(b);
    }
    for b in &mut after_heading {
        sort_bucket(b);
    }
    sort_bucket(&mut top_level);
    (before_heading, after_heading, top_level)
}

fn float_matches_query(f: &OutlineFloat, q_lower: &str) -> bool {
    if q_lower.is_empty() {
        return true;
    }
    f.caption.to_lowercase().contains(q_lower)
        || f.label
            .as_deref()
            .is_some_and(|l| l.to_lowercase().contains(q_lower))
        || (if f.is_table { "table" } else { "figure" }).contains(q_lower)
}

/// Filters outline headings by `query`, preserving all ancestor headings of any matched heading
/// or attached figure/table (`WF-5`). Returns `(visible, direct_match)` parallel to `headings`.
pub(crate) fn filter_outline_with_floats(
    headings: &[lemmata_project::Heading],
    before_floats: &[Vec<OutlineFloat>],
    after_floats: &[Vec<OutlineFloat>],
    query: &str,
    show_floats: bool,
) -> (Vec<bool>, Vec<bool>) {
    let n = headings.len();
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return (vec![true; n], vec![true; n]);
    }
    let mut visible = vec![false; n];
    let mut direct = vec![false; n];
    let mut ancestors: Vec<(u8, usize)> = Vec::new();
    for (i, h) in headings.iter().enumerate() {
        while ancestors.last().is_some_and(|&(lvl, _)| lvl >= h.level) {
            ancestors.pop();
        }
        let heading_hit = h.title.to_lowercase().contains(&q);
        let float_hit = show_floats
            && (before_floats
                .get(i)
                .is_some_and(|v| v.iter().any(|f| float_matches_query(f, &q)))
                || after_floats
                    .get(i)
                    .is_some_and(|v| v.iter().any(|f| float_matches_query(f, &q))));
        if heading_hit {
            direct[i] = true;
        }
        if heading_hit || float_hit {
            visible[i] = true;
            for &(_, anc_idx) in &ancestors {
                visible[anc_idx] = true;
            }
        }
        ancestors.push((h.level, i));
    }
    (visible, direct)
}

/// Collects project figures/tables strictly in memory: cached per-version scan of open `.tex`
/// editors combined with `ws.analysis.lookups.labels` for closed files (zero UI-thread disk I/O).
fn collect_outline_floats(ctx: &egui::Context, ws: &Workspace) -> Vec<OutlineFloat> {
    let mut floats = Vec::new();
    let mut open_tex: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (path, ed) in &ws.tabs.editors {
        if !tree::is_tex(path) {
            continue;
        }
        open_tex.insert(path.as_str());
        let cache_id = egui::Id::unique(("outline-editor-floats", ws.project, path));
        let cached: Option<(u64, std::sync::Arc<Vec<OutlineFloat>>)> =
            ctx.data(|d| d.get_temp(cache_id));
        let list = match cached {
            Some((v, list)) if v == ed.doc.version => list,
            _ => {
                let scanned = std::sync::Arc::new(scan_tex_floats(path, &ed.doc.text()));
                ctx.data_mut(|d| d.insert_temp(cache_id, (ed.doc.version, scanned.clone())));
                scanned
            }
        };
        floats.extend(list.iter().cloned());
    }
    for l in &ws.analysis.lookups.labels {
        if open_tex.contains(l.file.as_str()) {
            continue;
        }
        let Some(is_table) = float_env_kind(&l.env) else {
            continue;
        };
        floats.push(OutlineFloat {
            is_table,
            file: l.file.clone(),
            line: l.line.max(1),
            caption: l.snippet.clone(),
            label: (!l.label.is_empty()).then(|| l.label.clone()),
        });
    }
    floats
}

/// Finds the `\label{...}` attached to heading `idx` purely in memory (open editor buffer or
/// `ws.analysis.lookups.labels`), for *Copy `\ref{...}`* in the outline row context menu (`WF-5`).
fn heading_label(ws: &Workspace, idx: usize) -> Option<String> {
    let h = ws.analysis.headings.get(idx)?;
    let next_line = ws.analysis.headings[idx + 1..]
        .iter()
        .find(|other| other.file == h.file)
        .map_or(u32::MAX, |other| other.line);
    if let Some(ed) = ws.tabs.editors.get(&h.file) {
        let start = (h.line as usize).saturating_sub(1);
        let max_line = ((h.line.saturating_add(3)).min(next_line.saturating_sub(1)) as usize)
            .min(ed.doc.line_count());
        for ln in start..max_line {
            let raw = ed.doc.line(ln);
            let live = match cmd::comment_start(&raw) {
                Some(ci) => raw.chars().take(ci).collect::<String>(),
                None => raw,
            };
            if let Some(lbl) = extract_braced_arg(&live, "\\label") {
                let lbl = lbl.trim();
                if !lbl.is_empty() {
                    return Some(lbl.to_owned());
                }
            }
        }
        return None;
    }
    ws.analysis
        .lookups
        .labels
        .iter()
        .find(|l| {
            l.file == h.file
                && l.line >= h.line
                && l.line <= h.line.saturating_add(3)
                && l.line < next_line
                && (l.env.is_empty() || is_section_env(&l.env))
        })
        .map(|l| l.label.clone())
}

pub fn outline_panel(ui: &mut Ui, p: &Palette, ws: &mut Workspace, backend: &Backend) {
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, 0, p.app);
    let state_id = egui::Id::unique(("outline-ui-state", ws.project));
    let mut state: OutlineUiState = ui.ctx().data(|d| d.get_temp(state_id)).unwrap_or_default();
    if ws.menu.is_some() {
        state.context = None;
    }
    let words = ws.analysis.total_words;
    let rest = super::panels::side_head(ui, p, "Outline", |ui| {
        // Right-to-left: search toggle button, Figs/Tables toggle pill, optional word count.
        let filter_active = state.filter_open || !state.filter.trim().is_empty();
        let fbtn = Button::icon(icons::SEARCH, "Filter outline")
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .icon_size(13.0)
            .on(filter_active)
            .show_icon(ui, p)
            .on_hover_text("Filter outline headings");
        if fbtn.clicked() {
            state.filter_open = !state.filter_open;
            if state.filter_open {
                state.focus_filter = true;
            } else {
                state.filter.clear();
            }
        }
        let ft_on = state.show_floats;
        let ft_g = ui.painter().layout_no_wrap(
            "Figs/Tables".into(),
            FontId::new(11.0, theme::font::sans_500()),
            if ft_on { p.accent_text } else { p.muted },
        );
        let (ft_r, ft_resp) =
            ui.allocate_exact_size(vec2(ft_g.size().x + 12.0, 20.0), Sense::click());
        ft_resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, ft_on, "Figs/Tables")
        });
        ui.painter().rect(
            ft_r,
            CornerRadius::same(theme::R_SM),
            if ft_on {
                p.accent_soft
            } else if ft_resp.hovered() {
                p.surface_3
            } else {
                Color32::TRANSPARENT
            },
            Stroke::new(1.0, if ft_on { p.accent } else { p.border }),
            StrokeKind::Inside,
        );
        ui.painter().galley(
            ft_r.center() - ft_g.size() / 2.0,
            ft_g,
            if ft_on { p.accent_text } else { p.muted },
        );
        if ft_resp
            .on_hover_text("Show figures and tables in document order")
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            state.show_floats = !state.show_floats;
        }
        if words > 0 && ui.available_width() > 96.0 {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(format!("{}w", super::sheets::group_digits(words)))
                    .font(FontId::monospace(11.0))
                    .color(p.faint),
            );
        }
    });
    let list_top = if state.filter_open {
        let bar = Rect::from_min_max(
            pos2(rest.left() + 8.0, rest.top() + 2.0),
            pos2(rest.right() - 8.0, rest.top() + 34.0),
        );
        let mut fc = ui.new_child(egui::UiBuilder::new().max_rect(bar));
        let r = widgets::text_input(&mut fc, p, &mut state.filter, "Filter outline…", false);
        ui.ctx()
            .accesskit_node_builder(r.id, |n| n.set_label("Filter outline headings"));
        if std::mem::take(&mut state.focus_filter) {
            r.request_focus();
        }
        if r.has_focus()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            state.filter.clear();
            state.filter_open = false;
        }
        bar.bottom() + 4.0
    } else {
        rest.top()
    };
    let list_rect = Rect::from_min_max(pos2(rest.left(), list_top), rest.max);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list_rect));
    egui::ScrollArea::vertical()
        .id_salt("outline")
        .auto_shrink(false)
        .show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            outline_rows(ui, p, ws, backend, &mut state);
        });
    if let Some(ctx_menu) = state.context.clone() {
        let copy_title = ctx_menu
            .label
            .as_ref()
            .map(|l| format!("Copy \\ref{{{l}}}"));
        let mut items = vec![
            MenuItem::new(icons::FILE_CODE, "Jump to source"),
            MenuItem::new(icons::LOCATE, "Show in PDF"),
        ];
        if let Some(ct) = &copy_title {
            items.push(MenuItem::Separator);
            items.push(MenuItem::new(icons::COPY, ct));
        }
        let id = egui::Id::unique(("outline-row-menu", ws.project));
        match widgets::drop_menu(ui.ctx(), p, id, ctx_menu.anchor, false, &items) {
            MenuResult::Open => {}
            MenuResult::Closed => state.context = None,
            MenuResult::Clicked(i) => {
                state.context = None;
                match i {
                    0 => ws.goto(backend, &ctx_menu.file, ctx_menu.line),
                    1 => ws.show_in_pdf_at(backend, &ctx_menu.file, ctx_menu.line),
                    3 => {
                        if let Some(lbl) = &ctx_menu.label {
                            let text = format!("\\ref{{{lbl}}}");
                            ui.ctx().copy_text(text.clone());
                            ws.notice(format!("Copied {text}"), Tone::Ok);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(state_id, state));
}

fn kind_icon(k: tree::Kind, p: &Palette) -> (Icon, Color32) {
    match k {
        tree::Kind::Tex => (icons::FILE_TEXT, p.accent_text),
        tree::Kind::Bib => (icons::BOOK_OPEN, p.atom),
        tree::Kind::Image => (icons::FILE_IMAGE, p.ok),
        tree::Kind::Code => (icons::BRACES, p.muted),
        tree::Kind::Config => (icons::SETTINGS, p.muted),
        tree::Kind::File => (icons::FILE, p.muted),
    }
}

fn tree_rows(ui: &mut Ui, p: &Palette, ws: &mut Workspace, settings: &Settings, backend: &Backend) {
    // Sorting and flattening a big tree every frame costs more than drawing it.
    let (sort, first) = (&settings.tree_sort, settings.tree_folders_first);
    if !ws
        .tree_rows
        .as_ref()
        .is_some_and(|r| r.fits(sort, first, &ws.collapsed))
    {
        ws.tree_rows = Some(tree::Rows::new(&ws.info.tree, sort, first, &ws.collapsed));
    }
    let rows = ws
        .tree_rows
        .as_ref()
        .map(|r| r.rows.clone())
        .unwrap_or_default();
    let w = ui.available_width();
    let mut open = None;
    let mut toggle: Option<FileKey> = None;
    let mut click = None;
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let os_hover = ui.input(|i| !i.raw.hovered_files.is_empty());
    let (dropped, bad_drop): (Vec<String>, Option<std::path::PathBuf>) = ui.input(|i| {
        let mut exact = Vec::new();
        let mut bad = None;
        for f in &i.raw.dropped_files {
            let path = f.path();
            // Exact only: a lossy name could copy another file (F10).
            match path.to_str() {
                Some(text) => exact.push(text.to_string()),
                None => bad = Some(path.to_path_buf()),
            }
        }
        (exact, bad)
    });
    if let Some(bad) = bad_drop {
        ws.notice(lemmata_env::fs::non_utf8_error(&bad), Tone::Error);
    }
    // What the pointer is over this frame, for the next one's highlight.
    let mut over_folder: Option<FolderKey> = None;
    // The git status is asked for every row every frame: indexed once here instead of a linear
    // search per row (and a `format!` per folder for the dot).
    let git_status: std::collections::HashMap<String, String> =
        ws.panels.git.status.iter().cloned().collect();
    let git_dirs: std::collections::HashSet<String> = ws
        .panels
        .git
        .status
        .iter()
        .flat_map(|(path, _)| {
            let mut dirs = Vec::new();
            let mut s = path.as_str();
            while let Some(i) = s.rfind('/') {
                s = &s[..i];
                dirs.push(s.to_owned());
            }
            dirs
        })
        .collect();
    for (e, depth, count) in rows.iter() {
        let (rect, r) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click_and_drag());
        let key = FileKey::from_entry(e).unwrap_or_else(|| FileKey::from(e.path.clone()));
        // The exact name as text: a non-UTF-8 name shows its bytes, never a look-alike.
        let shown = tree::display_name(e);
        if ws.tree_cursor.as_ref() == Some(&key) {
            ws.sel.cursor_rect = Some(rect);
        }
        // Rows scrolled out of the panel only keep their place.
        if !ui.is_rect_visible(rect) {
            continue;
        }
        // A folder takes what is dropped on it; a file's row stands for its folder.
        let folder: FolderKey = if e.is_dir {
            Some(key.clone())
        } else {
            key.parent()
        };
        if pointer.is_some_and(|pt| rect.contains(pt) && ui.clip_rect().contains(pt)) {
            over_folder = Some(folder.clone());
        }
        if r.drag_started() && !ui.input(|i| i.modifiers.command || i.modifiers.shift) {
            let paths = ws.targets(Some(&key));
            let name = if paths.len() > 1 {
                format!("{} items", paths.len())
            } else {
                shown.clone()
            };
            ws.tree_drag = Some(super::files::TreeDrag {
                paths,
                name,
                target: None,
            });
        }
        let dragging = ws
            .tree_drag
            .as_ref()
            .is_some_and(|d| d.paths.contains(&key));
        let drop_here = e.is_dir
            && (ws
                .tree_drag
                .as_ref()
                .is_some_and(|d| d.target.as_ref() == Some(&folder))
                || ws.os_drop.as_ref() == Some(&folder));
        let row_pill = rect.shrink2(vec2(6.0, 0.0));
        if drop_here {
            ui.painter().rect(
                row_pill,
                CornerRadius::same(6),
                p.accent_soft,
                Stroke::new(1.0, p.accent),
                StrokeKind::Inside,
            );
        }
        let active = ws.tabs.active.as_ref() == Some(&key);
        let cursor = ws.tree_cursor.as_ref() == Some(&key);
        let selected = ws.sel.is_selected(&key);
        r.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::TreeItem,
                true,
                active || cursor || selected,
                &shown,
            )
        });
        let painter = ui.painter();
        if selected && !active {
            painter.rect_filled(row_pill, CornerRadius::same(6), p.accent_soft);
        }
        if active {
            painter.rect_filled(row_pill, CornerRadius::same(6), p.rail_active);
        } else if r.hovered() {
            painter.rect_filled(row_pill, CornerRadius::same(6), p.surface_3);
        }
        let opens = tree::is_text_file_path(key.rel().as_path())
            || tree::is_viewer_file_path(key.rel().as_path());
        let ink = if active {
            p.ink
        } else if !e.is_dir && !opens {
            p.faint
        } else {
            p.ink_2
        };
        let mut x = rect.left() + 12.0 + *depth as f32 * 14.0;
        if e.is_dir {
            let open_dir = !ws.collapsed.contains(&key);
            icons::paint_rotated(
                painter,
                Rect::from_min_size(pos2(x, rect.center().y - 6.0), Vec2::splat(12.0)),
                icons::CHEVRON_RIGHT,
                p.faint,
                if open_dir {
                    std::f32::consts::FRAC_PI_2
                } else {
                    0.0
                },
            );
            x += 12.0 + 5.0;
            icons::paint(
                painter,
                Rect::from_min_size(pos2(x, rect.center().y - 7.0), Vec2::splat(14.0)),
                if open_dir {
                    icons::FOLDER_OPEN
                } else {
                    icons::FOLDER
                },
                p.warn,
            );
            x += 14.0 + 6.0;
            let has_git_dot = git_dirs.contains(&e.path);
            let count_g = (!open_dir).then(|| {
                painter.layout_no_wrap(count.to_string(), FontId::proportional(11.0), p.faint)
            });
            let right_reserve = if has_git_dot { 24.0 } else { 14.0 }
                + count_g.as_ref().map_or(0.0, |g| g.size().x + 18.0);
            let max_name_w = (rect.right() - right_reserve - x).max(20.0);
            let mut job = egui::text::LayoutJob::simple_singleline(
                shown.clone(),
                FontId::new(
                    12.5,
                    if active {
                        theme::font::sans_500()
                    } else {
                        egui::FontFamily::Proportional
                    },
                ),
                ink,
            );
            job.wrap.max_width = max_name_w;
            job.wrap.max_rows = 1;
            job.wrap.overflow_character = Some('…');
            let ng = ui.fonts_mut(|f| f.layout_job(job));
            let name_w = ng.size().x.min(max_name_w);
            let painter = ui.painter();
            painter.galley(pos2(x, rect.center().y - ng.size().y / 2.0), ng, ink);
            if has_git_dot {
                painter.circle_filled(pos2(rect.right() - 16.0, rect.center().y), 3.0, p.warn);
            }
            if let Some(g) = count_g {
                let b = Rect::from_min_size(
                    pos2(x + name_w + 6.0, rect.center().y - 8.0),
                    vec2(g.size().x + 10.0, 16.0),
                );
                painter.rect_filled(b, CornerRadius::same(8), p.surface_3);
                painter.galley(b.center() - g.size() / 2.0, g, p.faint);
            }
            if r.clicked() {
                toggle = e.path_exact().map(FileKey::from_rel);
            }
        } else {
            x += 14.0;
            let (icon, color) = kind_icon(tree::kind(&shown), p);
            icons::paint(
                painter,
                Rect::from_min_size(pos2(x, rect.center().y - 7.0), Vec2::splat(14.0)),
                icon,
                color,
            );
            x += 14.0 + 6.0;
            let git_entry = git_status.get(e.path.as_str());
            let is_main = e.path_exact().and_then(|p| p.to_str().map(str::to_owned))
                == Some(ws.info.main.clone());
            let right_reserve = 14.0
                + if is_main { 46.0 } else { 0.0 }
                + if git_entry.is_some() { 18.0 } else { 0.0 };
            let max_name_w = (rect.right() - right_reserve - x).max(20.0);
            let mut job = egui::text::LayoutJob::simple_singleline(
                shown.clone(),
                FontId::new(
                    12.5,
                    if active {
                        theme::font::sans_500()
                    } else {
                        egui::FontFamily::Proportional
                    },
                ),
                ink,
            );
            job.wrap.max_width = max_name_w;
            job.wrap.max_rows = 1;
            job.wrap.overflow_character = Some('…');
            let name = ui.fonts_mut(|f| f.layout_job(job));
            let painter = ui.painter();
            painter.galley(pos2(x, rect.center().y - name.size().y / 2.0), name, ink);
            let mut git_note = String::new();
            if let Some(st) = git_entry {
                let (c, title) = match st.as_str() {
                    "M" => (p.warn, "Changed since the last git commit"),
                    "R" => (p.warn, "Renamed, not committed yet"),
                    "A" => (p.ok, "Added to git, not committed yet"),
                    "?" => (p.ok, "Not tracked by git"),
                    "D" => (p.error, "Deleted, not committed yet"),
                    _ => (p.error, "Merge conflict"),
                };
                let right = if is_main {
                    rect.right() - 60.0
                } else {
                    rect.right() - 12.0
                };
                let gr =
                    Rect::from_min_size(pos2(right - 14.0, rect.top()), vec2(14.0, rect.height()));
                painter.text(
                    gr.center(),
                    Align2::CENTER_CENTER,
                    st,
                    FontId::new(10.5, theme::font::mono_500()),
                    c,
                );
                git_note = format!("\n{title}");
            }
            if is_main {
                let mut job = egui::text::LayoutJob::default();
                job.append(
                    "MAIN",
                    0.0,
                    egui::TextFormat {
                        font_id: FontId::new(9.5, theme::font::sans_600()),
                        color: p.accent_text,
                        extra_letter_spacing: 0.65,
                        ..Default::default()
                    },
                );
                let g = ui.fonts_mut(|f| f.layout_job(job));
                let b = Rect::from_min_size(
                    pos2(
                        rect.right() - 12.0 - g.size().x - 8.0,
                        rect.center().y - 7.5,
                    ),
                    vec2(g.size().x + 8.0, 15.0),
                );
                let painter = ui.painter();
                painter.rect_filled(b, CornerRadius::same(4), p.accent_soft);
                painter.galley(b.center() - g.size() / 2.0, g, p.accent_text);
            }
            // Built only when the pointer is over the row, not for every row every frame.
            let hovered = r.clone().on_hover_ui(|ui| {
                let tip = format!(
                    "{}{}{}{git_note}",
                    e.path,
                    if opens { "" } else { " (not a text file)" },
                    if e.size > 0 {
                        format!("\n{}", tree::format_size(e.size))
                    } else {
                        String::new()
                    }
                );
                ui.label(tip);
            });
            if hovered.clicked() && opens {
                open = Some(key.clone());
            }
        }
        if dragging {
            ui.painter()
                .rect_filled(row_pill, CornerRadius::same(6), p.app.gamma_multiply(0.55));
        }
        if r.clicked() {
            click = Some((key.clone(), ui.input(|i| i.modifiers)));
        }
        if r.secondary_clicked()
            && let Some(at) = r.interact_pointer_pos()
        {
            ws.menu = Some(Menu::Tree(
                Some(key.clone()),
                Rect::from_min_size(at, Vec2::ZERO),
            ));
        }
    }
    tree_drops(ui, p, ws, backend, settings, over_folder, os_hover, dropped);
    if let Some((path, mods)) = click {
        let paths: Vec<FileKey> = rows
            .iter()
            .filter_map(|(e, ..)| FileKey::from_entry(e))
            .collect();
        ws.tree_click(&path, &paths, mods);
        ui.ctx().memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
        // With Ctrl or Shift a click only selects.
        if mods.command || mods.shift {
            open = None;
            toggle = None;
        }
    }
    if let Some(t) = toggle
        && !ws.collapsed.remove(&t)
    {
        ws.collapsed.insert(t);
    }
    if let Some(path) = open {
        ws.open_file_key(backend, &path);
    }
}

/// The pointer's part of dragging: where files dragged in the tree or from the computer would go,
/// and what happens when they are let go. `over` is the folder of the row under the pointer;
/// below the rows is the project root.
#[allow(clippy::too_many_arguments)]
fn tree_drops(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    backend: &Backend,
    settings: &Settings,
    over: Option<FolderKey>,
    os_hover: bool,
    dropped: Vec<String>,
) {
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let rest = ui.available_rect_before_wrap();
    let in_tree = pointer.is_some_and(|pt| ui.clip_rect().contains(pt));
    let folder: Option<FolderKey> =
        over.or_else(|| (in_tree && pointer.is_some_and(|pt| pt.y >= rest.top())).then_some(None));
    if let Some(d) = &mut ws.tree_drag {
        d.target = folder
            .clone()
            .filter(|f| super::files::can_move(&d.paths, f.clone()));
        if ui.input(|i| !i.pointer.any_down()) {
            let d = ws.tree_drag.take().expect("dragging");
            if let Some(f) = d.target {
                ws.move_paths(backend, settings, d.paths, f);
            }
        } else if let Some(pt) = pointer {
            // The ghost: the name next to the pointer.
            egui::Area::new(egui::Id::unique("tree-ghost"))
                .order(egui::Order::Tooltip)
                .fixed_pos(pt + vec2(12.0, 8.0))
                .interactable(false)
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(crate::theme::R_MD)
                        .shadow(p.shadow)
                        .inner_margin(egui::Margin::symmetric(9, 4))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(&d.name).size(12.5).color(p.ink))
                        });
                });
        }
    }
    ws.os_drop = if os_hover { folder.clone() } else { None };
    if ws
        .tree_drag
        .as_ref()
        .is_some_and(|d| d.target.as_ref().is_some_and(|t| t.is_none()))
        || ws.os_drop.as_ref().is_some_and(|t| t.is_none())
    {
        ui.painter().rect_stroke(
            ui.clip_rect(),
            CornerRadius::same(theme::R_MD),
            Stroke::new(2.0, p.accent),
            StrokeKind::Inside,
        );
    }
    if !dropped.is_empty()
        && let Some(f) = folder
    {
        ws.add_dropped(backend, dropped, f);
    }
}

/// Precomputed outline metadata (O(N) subtree word totals and deduplicated fold keys) built once
/// per project analysis instead of O(N^2) every UI frame (`BUG-162`).
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct OutlineMeta {
    pub min_level: u8,
    pub totals: Vec<u32>,
    pub keys: Vec<String>,
}

impl OutlineMeta {
    /// Computes `min_level`, subtree word `totals` (single-pass O(N) prefix sums + monotonic
    /// stack), and unique fold `keys` in O(N) (`BUG-162`).
    pub fn from_headings(headings: &[lemmata_project::Heading]) -> Self {
        let n = headings.len();
        if n == 0 {
            return Self::default();
        }
        let mut min_level = u8::MAX;
        let mut prefix: Vec<u64> = Vec::with_capacity(n + 1);
        prefix.push(0);
        let mut seen: std::collections::HashMap<(&str, u8, &str), usize> =
            std::collections::HashMap::with_capacity(n);
        let mut keys: Vec<String> = Vec::with_capacity(n);
        for h in headings {
            min_level = min_level.min(h.level);
            prefix.push(prefix.last().copied().unwrap_or(0) + h.words as u64);
            let count = seen.entry((&h.file, h.level, &h.title)).or_default();
            *count += 1;
            keys.push(format!("{}:{}:{}:{count}", h.file, h.level, h.title));
        }
        let mut totals = vec![0u32; n];
        let mut stack: Vec<usize> = Vec::new();
        for i in (0..n).rev() {
            let level = headings[i].level;
            while let Some(&top) = stack.last() {
                if headings[top].level > level {
                    stack.pop();
                } else {
                    break;
                }
            }
            let end = stack.last().copied().unwrap_or(n);
            totals[i] = (prefix[end] - prefix[i]) as u32;
            stack.push(i);
        }
        Self {
            min_level: min_level.min(4),
            totals,
            keys,
        }
    }
}

/// Computes tab display labels in O(T), disambiguating duplicate basenames with their parent
/// folder name (`BUG-162`).
pub(crate) fn tab_display_names(tabs: &[FileKey]) -> Vec<String> {
    let mut counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::with_capacity(tabs.len());
    for t in tabs {
        *counts.entry(tree::base_name(t)).or_default() += 1;
    }
    tabs.iter()
        .map(|t| {
            let base = tree::base_name(t);
            if counts.get(base).copied().unwrap_or(0) > 1 && !super::files::parent_of(t).is_empty()
            {
                format!("{}/{base}", tree::base_name(super::files::parent_of(t)))
            } else {
                base.to_owned()
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn draw_outline_float_row(
    ui: &mut Ui,
    p: &Palette,
    w: f32,
    indent: f32,
    f: &OutlineFloat,
    row_id: egui::Id,
    jump: &mut Option<(String, usize)>,
    ctx_menu: &mut Option<OutlineContext>,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(w, 24.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let row_pill = rect.shrink2(vec2(6.0, 0.0));
    let entry = Rect::from_min_max(pos2(rect.left() + indent, rect.top()), rect.max);
    let r = ui.interact(entry, row_id, Sense::click());
    let prefix = if f.is_table { "Tab" } else { "Fig" };
    let text = if !f.caption.is_empty() {
        format!("{prefix}: {}", f.caption)
    } else if let Some(lbl) = &f.label {
        format!("{prefix}: {lbl}")
    } else if f.is_table {
        "Table (untitled)".to_owned()
    } else {
        "Figure (untitled)".to_owned()
    };
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &text));
    if r.hovered() {
        ui.painter()
            .rect_filled(row_pill, CornerRadius::same(6), p.surface_3);
    }
    let ico = if f.is_table {
        icons::TABLE
    } else {
        icons::IMAGE
    };
    let ico_rect = Rect::from_min_size(
        pos2(entry.left() + 2.0, entry.center().y - 6.0),
        Vec2::splat(12.0),
    );
    icons::paint(ui.painter(), ico_rect, ico, p.faint);
    let tx = ico_rect.right() + 5.0;
    let ink = if r.hovered() { p.ink_2 } else { p.muted };
    let mut job = egui::text::LayoutJob::simple_singleline(text, FontId::proportional(11.5), ink);
    job.wrap.max_width = (row_pill.right() - tx - 8.0).max(16.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let g = ui.fonts_mut(|fo| fo.layout_job(job));
    ui.painter()
        .galley(pos2(tx, entry.center().y - g.size().y / 2.0), g, ink);
    let tip = match &f.label {
        Some(lbl) => format!("{}:{} · \\label{{{lbl}}}", f.file, f.line),
        None => format!("{}:{}", f.file, f.line),
    };
    let r = r
        .on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if r.clicked() {
        *jump = Some((f.file.clone(), (f.line as usize).max(1)));
    }
    if r.secondary_clicked() {
        let at = r.interact_pointer_pos().unwrap_or(rect.left_bottom());
        *ctx_menu = Some(OutlineContext {
            file: f.file.clone(),
            line: (f.line as usize).max(1),
            label: f.label.clone(),
            anchor: Rect::from_min_size(at, Vec2::ZERO),
        });
    }
}

fn outline_rows(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    backend: &Backend,
    state: &mut OutlineUiState,
) {
    let floats = if state.show_floats {
        collect_outline_floats(ui.ctx(), ws)
    } else {
        Vec::new()
    };
    let (before_floats, after_floats, top_level_floats) = if state.show_floats {
        attach_floats_in_document_order(&ws.analysis.headings, &floats, &ws.info.main)
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    if ws.analysis.headings.is_empty() && top_level_floats.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(
                egui::RichText::new("Add a \\section to see the outline here.")
                    .size(12.0)
                    .color(p.muted),
            );
        });
        return;
    }
    if ws.analysis.outline_meta.totals.len() != ws.analysis.headings.len() {
        ws.analysis.outline_meta = OutlineMeta::from_headings(&ws.analysis.headings);
    }
    let filtering = !state.filter.trim().is_empty();
    let q_lower = state.filter.trim().to_lowercase();
    let (visible, direct) = filter_outline_with_floats(
        &ws.analysis.headings,
        &before_floats,
        &after_floats,
        &state.filter,
        state.show_floats,
    );
    let min_level = ws.analysis.outline_meta.min_level;
    let totals = &ws.analysis.outline_meta.totals;
    let keys = &ws.analysis.outline_meta.keys;
    let current = ws.current_heading();
    let has_children = |i: usize| {
        i + 1 < ws.analysis.headings.len()
            && ws.analysis.headings[i + 1].level > ws.analysis.headings[i].level
    };
    let w = ui.available_width();
    let mut hide_below: Option<u8> = None;
    let mut jump = None;
    let mut fold = None;
    let mut ctx_menu: Option<OutlineContext> = None;
    let mut shown_any = false;
    for (fi, f) in top_level_floats.iter().enumerate() {
        if filtering && !float_matches_query(f, &q_lower) {
            continue;
        }
        shown_any = true;
        draw_outline_float_row(
            ui,
            p,
            w,
            14.0,
            f,
            ui.make_persistent_id(("outline-top-float", fi)),
            &mut jump,
            &mut ctx_menu,
        );
    }
    for (i, h) in ws.analysis.headings.iter().enumerate() {
        if !filtering {
            if let Some(l) = hide_below {
                if h.level > l {
                    continue;
                }
                hide_below = None;
            }
            let folded = ws.outline_folded.contains(&keys[i]);
            if folded && has_children(i) {
                hide_below = Some(h.level);
            }
        }
        if !visible[i] {
            continue;
        }
        shown_any = true;
        let indent = 10.0 + (h.level.saturating_sub(min_level)) as f32 * 13.0;
        if state.show_floats
            && let Some(bf) = before_floats.get(i)
        {
            for (fi, f) in bf.iter().enumerate() {
                if filtering && !float_matches_query(f, &q_lower) {
                    continue;
                }
                draw_outline_float_row(
                    ui,
                    p,
                    w,
                    indent + 14.0,
                    f,
                    ui.make_persistent_id(("outline-before-float", i, fi)),
                    &mut jump,
                    &mut ctx_menu,
                );
            }
        }
        let folded = !filtering && ws.outline_folded.contains(&keys[i]);
        let (rect, _) = ui.allocate_exact_size(vec2(w, 27.0), Sense::hover());
        if ui.is_rect_visible(rect) {
            let row_pill = rect.shrink2(vec2(6.0, 0.0));
            let twist =
                Rect::from_min_size(pos2(rect.left() + indent, rect.top()), vec2(14.0, 27.0));
            let entry = Rect::from_min_max(pos2(twist.right(), rect.top()), rect.max);
            let er = ui.interact(entry, ui.make_persistent_id(("heading", i)), Sense::click());
            let title = if h.title.is_empty() {
                "(untitled)".to_owned()
            } else {
                h.title.clone()
            };
            er.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &title));
            let on = current == Some(i);
            if on {
                ui.painter()
                    .rect_filled(row_pill, CornerRadius::same(6), p.rail_active);
            } else if er.hovered() {
                ui.painter()
                    .rect_filled(row_pill, CornerRadius::same(6), p.surface_3);
            }
            if has_children(i) && !filtering {
                let tr = ui.interact(twist, ui.make_persistent_id(("twist", i)), Sense::click());
                tr.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Button,
                        true,
                        if folded { "Expand" } else { "Collapse" },
                    )
                });
                let g =
                    ui.painter()
                        .layout_no_wrap("▾".into(), FontId::proportional(11.0), p.faint);
                let center = twist.center();
                let rot = if folded {
                    -std::f32::consts::FRAC_PI_2
                } else {
                    0.0
                };
                ui.painter().add(
                    egui::epaint::TextShape::new(center - g.size() / 2.0, g, p.faint)
                        .with_angle_and_anchor(rot, Align2::CENTER_CENTER),
                );
                if tr.clicked() {
                    fold = Some(keys[i].clone());
                }
            }
            let ancestor_only = filtering && !direct[i];
            let ink = if on {
                p.ink
            } else if ancestor_only {
                p.faint
            } else if er.hovered() || h.level == min_level {
                p.ink_2
            } else {
                p.muted
            };
            let n = format!("{}w", totals[i]);
            let ng = ui
                .painter()
                .layout_no_wrap(n, FontId::monospace(10.5), p.faint);
            let nx = row_pill.right() - 8.0 - ng.size().x;
            ui.painter()
                .galley(pos2(nx, entry.center().y - ng.size().y / 2.0), ng, p.faint);
            let mut job = egui::text::LayoutJob::simple_singleline(
                title,
                FontId::new(
                    12.5,
                    if (on || h.level == min_level) && !ancestor_only {
                        theme::font::sans_500()
                    } else {
                        egui::FontFamily::Proportional
                    },
                ),
                ink,
            );
            job.wrap.max_width = (nx - entry.left() - 4.0 - 8.0).max(16.0);
            job.wrap.max_rows = 1;
            job.wrap.overflow_character = Some('…');
            let tg = ui.fonts_mut(|f| f.layout_job(job));
            ui.painter().galley(
                pos2(entry.left() + 4.0, entry.center().y - tg.size().y / 2.0),
                tg,
                ink,
            );
            let er = er
                .on_hover_text(format!("{}:{} · {} words", h.file, h.line, totals[i]))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if er.clicked() {
                jump = Some((h.file.clone(), (h.line as usize).max(1)));
            }
            if er.secondary_clicked() {
                let at = er.interact_pointer_pos().unwrap_or(rect.left_bottom());
                ctx_menu = Some(OutlineContext {
                    file: h.file.clone(),
                    line: (h.line as usize).max(1),
                    label: heading_label(ws, i),
                    anchor: Rect::from_min_size(at, Vec2::ZERO),
                });
            }
        }
        if state.show_floats
            && !folded
            && let Some(af) = after_floats.get(i)
        {
            for (fi, f) in af.iter().enumerate() {
                if filtering && !direct[i] && !float_matches_query(f, &q_lower) {
                    continue;
                }
                draw_outline_float_row(
                    ui,
                    p,
                    w,
                    indent + 24.0,
                    f,
                    ui.make_persistent_id(("outline-after-float", i, fi)),
                    &mut jump,
                    &mut ctx_menu,
                );
            }
        }
    }
    if filtering && !shown_any {
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(
                egui::RichText::new("No outline items match.")
                    .size(12.0)
                    .color(p.muted),
            );
        });
    }
    if let Some(k) = fold
        && !ws.outline_folded.remove(&k)
    {
        ws.outline_folded.insert(k);
    }
    if let Some(c) = ctx_menu {
        ws.menu = None;
        state.context = Some(c);
    }
    if let Some((file, line)) = jump {
        ws.goto(backend, &file, line);
    }
}

// ── Tabs ───────────────────────────────────────────────────────────────────

/// The tab strip's labels and laid-out galleys, kept while the tab list, the active tab and the
/// label colours stay the same (SH-12).
#[derive(Clone)]
struct TabStrip {
    tabs: Vec<FileKey>,
    active: Option<FileKey>,
    ink: egui::Color32,
    muted: egui::Color32,
    names: Vec<String>,
    galleys: Vec<std::sync::Arc<egui::Galley>>,
}

pub fn tabs(ui: &mut Ui, p: &Palette, ws: &mut Workspace, settings: &Settings, backend: &Backend) {
    let rect = ui.max_rect();
    ui.set_clip_rect(ui.clip_rect().intersect(rect));
    ui.painter().rect_filled(
        rect,
        CornerRadius {
            nw: theme::R_LG - 1,
            ne: theme::R_LG - 1,
            sw: 0,
            se: 0,
        },
        p.surface_2,
    );
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.border),
    );
    let mut select = None;
    let mut close = None;
    let mut pin = None;
    let drag_id = egui::Id::unique("tab-drag");
    let dragging: Option<FileKey> = ui.data(|d| d.get_temp(drag_id));
    let mut drop_at = None;
    let tabs = ws.tabs.list.clone();
    let mut tab_rects = Vec::new();
    // Names and galleys are laid out once per tab-list/look change, not every frame (SH-12).
    let cache_id = egui::Id::unique("tab-strip-layout");
    let cached: Option<TabStrip> = ui.data(|d| d.get_temp(cache_id));
    let fresh = cached.as_ref().is_some_and(|c| {
        c.tabs == tabs && c.active == ws.tabs.active && c.ink == p.ink && c.muted == p.muted
    });
    let strip = if fresh {
        cached.unwrap()
    } else {
        let names = tab_display_names(&tabs);
        let galleys = tabs
            .iter()
            .zip(&names)
            .map(|(t, name)| {
                let on = ws.tabs.active.as_deref() == Some(t.as_str());
                let ink = if on { p.ink } else { p.muted };
                ui.painter().layout_no_wrap(
                    name.clone(),
                    FontId::new(
                        12.5,
                        if on {
                            theme::font::sans_500()
                        } else {
                            egui::FontFamily::Proportional
                        },
                    ),
                    ink,
                )
            })
            .collect();
        let strip = TabStrip {
            tabs: tabs.clone(),
            active: ws.tabs.active.clone(),
            ink: p.ink,
            muted: p.muted,
            names,
            galleys,
        };
        ui.data_mut(|d| d.insert_temp(cache_id, strip.clone()));
        strip
    };
    let names = &strip.names;
    let label_galleys = &strip.galleys;
    let naturals: Vec<f32> = tabs
        .iter()
        .zip(label_galleys)
        .map(|(t, g)| {
            let dirty_w = if ws.saves.buffers.is_dirty(t) {
                10.0
            } else {
                0.0
            };
            ((if ws.tabs.pinned.contains(t) {
                10.0
            } else {
                14.0
            }) + if tree::is_viewer_file(t) { 18.0 } else { 0.0 }
                + g.size().x
                + dirty_w
                + 4.0
                + 24.0
                + 6.0)
                .min(220.0)
        })
        .collect();
    let total: f32 = naturals.iter().sum();
    let widths: Vec<f32> = if total > rect.width() {
        let k = rect.width() / total;
        naturals
            .iter()
            .map(|w| (w * k).max(72.0_f32.min(*w)))
            .collect()
    } else {
        naturals
    };
    let full: f32 = widths.iter().sum();
    let scroll_id = ui.make_persistent_id("tab-scroll");
    let (mut off, seen): (f32, Option<FileKey>) =
        ui.data(|d| d.get_temp(scroll_id)).unwrap_or((0.0, None));
    if seen != ws.tabs.active
        && let Some(i) = tabs.iter().position(|t| Some(t) == ws.tabs.active.as_ref())
    {
        let (a0, a1) = (
            widths[..i].iter().sum::<f32>(),
            widths[..=i].iter().sum::<f32>(),
        );
        off = off.max(a1 - rect.width()).min(a0);
    }
    if full > rect.width() && ui.rect_contains_pointer(rect) {
        let d = ui.input(|i| i.smooth_scroll_delta);
        off -= d.x + d.y;
    }
    off = off.clamp(0.0, (full - rect.width()).max(0.0));
    ui.data_mut(|d| d.insert_temp(scroll_id, (off, ws.tabs.active.clone())));
    let mut x = rect.left() - off;
    for (idx, t) in tabs.iter().enumerate() {
        let name = names[idx].clone();
        let viewer = tree::is_viewer_file(t);
        let pinned = ws.tabs.pinned.contains(t);
        let dirty = ws.saves.buffers.is_dirty(t);
        let w = widths[idx];
        let tr = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height() - 1.0));
        tab_rects.push(tr);
        // A scrolled-out tab keeps its slot (the widths need every tab) but isn't drawn or
        // interacted with: nothing of it would be visible anyway (SH-12).
        if !tr.intersects(rect) {
            x = tr.right();
            continue;
        }
        let on = ws.tabs.active.as_deref() == Some(t.as_str());
        let r = ui.interact(
            tr,
            ui.make_persistent_id(("tab", t)),
            Sense::click_and_drag(),
        );
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, &name));
        r.clone().on_hover_text(t.as_str());
        let painter = ui.painter();
        let tab_radius = CornerRadius {
            nw: if tr.left() <= rect.left() + 0.5 {
                theme::R_LG - 1
            } else {
                0
            },
            ne: if tr.right() >= rect.right() - 0.5 {
                theme::R_LG - 1
            } else {
                0
            },
            sw: 0,
            se: 0,
        };
        if on {
            let active_r = tr.with_max_y(rect.bottom());
            painter.rect_filled(active_r, tab_radius, p.code_bg);
        } else if r.hovered() {
            painter.rect_filled(tr, tab_radius, p.surface_3.gamma_multiply(0.55));
        }
        if dragging.as_deref() == Some(t.as_str()) {
            painter.rect_filled(tr, tab_radius, p.surface_2.gamma_multiply(0.5));
        }
        painter.vline(tr.right() - 0.5, tr.y_range(), Stroke::new(1.0, p.border));
        let ink = if on { p.ink } else { p.muted };
        let mut tx = tr.left() + if pinned { 10.0 } else { 14.0 };
        if viewer {
            icons::paint(
                painter,
                Rect::from_min_size(pos2(tx, tr.center().y - 6.5), Vec2::splat(13.0)),
                icons::FILE_IMAGE,
                ink,
            );
            tx += 18.0;
        }
        let dirty_space = if dirty { 10.0 } else { 0.0 };
        let max_label_w = (tr.right() - 4.0 - 24.0 - dirty_space - 4.0 - tx).max(16.0);
        let g = if label_galleys[idx].size().x <= max_label_w {
            label_galleys[idx].clone()
        } else {
            let mut job = egui::text::LayoutJob::simple_singleline(
                name.clone(),
                FontId::new(
                    12.5,
                    if on {
                        theme::font::sans_500()
                    } else {
                        egui::FontFamily::Proportional
                    },
                ),
                ink,
            );
            job.wrap.max_width = max_label_w;
            job.wrap.max_rows = 1;
            job.wrap.overflow_character = Some('…');
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let gw = g.size().x;
        painter.galley(pos2(tx, tr.center().y - g.size().y / 2.0), g, ink);
        if dirty && !pinned {
            // Dirty warn dot shown beside filename before the close button.
            painter.circle_filled(
                pos2((tx + gw + 7.0).min(tr.right() - 32.0), tr.center().y),
                3.0,
                p.warn,
            );
        }
        let xr = Rect::from_min_size(
            pos2(tr.right() - 1.0 - 4.0 - 24.0, tr.center().y - 12.0),
            Vec2::splat(24.0),
        );
        let xresp = ui.interact(xr, ui.make_persistent_id(("tab-x", t)), Sense::click());
        let label = if pinned {
            format!("Unpin {t}")
        } else if dirty {
            format!("{t} has unsaved changes; close")
        } else {
            format!("Close {t}")
        };
        xresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        if xresp.hovered() {
            ui.painter()
                .rect_filled(xr, CornerRadius::same(theme::R_SM), p.surface_3);
        }
        let hover = r.hovered() || xresp.hovered();
        if pinned {
            icons::paint(
                ui.painter(),
                Rect::from_center_size(xr.center(), Vec2::splat(12.0)),
                icons::PIN,
                p.accent,
            );
            if dirty {
                ui.painter()
                    .circle_filled(xr.right_top() + vec2(-5.5, 5.5), 3.0, p.warn);
            }
        } else if hover || on {
            icons::paint(
                ui.painter(),
                Rect::from_center_size(xr.center(), Vec2::splat(13.0)),
                icons::X,
                if xresp.hovered() { p.ink } else { p.faint },
            );
        }
        if xresp.clicked() {
            if pinned {
                pin = Some(t.clone())
            } else {
                close = Some(t.clone())
            }
        } else if r.clicked() {
            select = Some(t.clone());
        }
        if r.middle_clicked() && !pinned {
            close = Some(t.clone());
        }
        if r.secondary_clicked() {
            let at = r.interact_pointer_pos().unwrap_or(tr.left_bottom());
            ws.menu = Some(Menu::Tab(
                t.as_str().to_owned(),
                Rect::from_min_size(at, Vec2::ZERO),
            ));
        }
        if r.drag_started() {
            ui.data_mut(|d| d.insert_temp(drag_id, t.clone()));
        }
        x = tr.right();
    }
    // Drag to reorder: a 2 px accent marker where the tab will land.
    if let Some(dragged) = dragging {
        if let Some(pos) = ui.ctx().pointer_interact_pos() {
            let over = tab_rects
                .iter()
                .position(|r| pos.x < r.center().x)
                .unwrap_or(tab_rects.len());
            let mx = tab_rects.get(over).map_or(x, |r| r.left());
            ui.painter()
                .vline(mx, rect.y_range(), Stroke::new(2.0, p.accent));
            drop_at = Some((dragged.clone(), over));
        }
        if !ui.input(|i| i.pointer.any_down()) {
            ui.data_mut(|d| d.remove::<FileKey>(drag_id));
            if let Some((path, mut to)) = drop_at
                && let Some(from) = ws.tabs.list.iter().position(|t| *t == path)
            {
                let t = ws.tabs.list.remove(from);
                if to > from {
                    to -= 1;
                }
                ws.tabs.list.insert(to.min(ws.tabs.list.len()), t);
                ws.pin_first();
            }
        }
    }
    if let Some(t) = select {
        ws.open_file(backend, &t);
    }
    if let Some(t) = close {
        ws.close_tab(backend, &t, settings);
    }
    if let Some(t) = pin {
        ws.toggle_pin(&t);
    }
}

// ── Formatting bar ─────────────────────────────────────────────────────────

/// What the edit bar asked for that needs more than the editor: "Go to PDF", "Comment".
pub fn edit_bar(ui: &mut Ui, p: &Palette, ws: &mut Workspace) -> (bool, bool, bool) {
    let mut sync = false;
    let mut cite = false;
    let mut comment = false;
    let rect = ui.max_rect();
    let edit_bar_r = if ws.focus_mode {
        CornerRadius {
            nw: theme::R_LG - 1,
            ne: theme::R_LG - 1,
            sw: 0,
            se: 0,
        }
    } else {
        CornerRadius::ZERO
    };
    ui.painter().rect_filled(rect, edit_bar_r, p.surface);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.border),
    );
    let disabled = !ws.tabs.active.as_deref().is_some_and(tree::is_tex);
    let has_editor = ws
        .tabs
        .active
        .as_deref()
        .is_some_and(|a| ws.tabs.editors.contains_key(a));
    let avail_w = rect.width() - 20.0;
    // Compact mode uses icons for Cite/Comment/Show in PDF so nothing clips in Split layout;
    // overflow mode moves secondary insert/list buttons into a `…` menu at narrow widths (< 490 px).
    let compact_labels = avail_w < 680.0;
    let overflow = avail_w < 490.0;
    let mut bar = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(10.0, 4.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    bar.spacing_mut().item_spacing.x = 2.0;
    let tip = |label: &str, id: &str| format!("{label} ({})", display(keys_of(id)));
    let ibtn = |ui: &mut Ui, icon: Icon, label: &str| {
        Button::icon(icon, label)
            .size(Size::Sm)
            .enabled(!disabled)
            .show_icon(ui, p)
    };
    let sep = |ui: &mut Ui| {
        let pad = if overflow { 3.0 } else { 5.0 };
        ui.add_space(pad);
        let (r, _) = ui.allocate_exact_size(vec2(1.0, 18.0), Sense::hover());
        ui.painter().rect_filled(r, 0, p.border);
        ui.add_space(pad);
    };
    #[allow(clippy::type_complexity)]
    let mut todo: Option<Box<dyn FnOnce(&mut Workspace)>> = None;
    let c = &mut bar;
    // Style picker ("Paragraph ▾" or current heading level; AccessKit label "Heading").
    let style_label = ws
        .tabs
        .active
        .as_deref()
        .and_then(|a| ws.tabs.editors.get(a))
        .map(|ed| {
            let line = ed.doc.line(ed.doc.line_of(ed.doc.selection.main().head));
            let trimmed = line.trim_start();
            for (cmd, name) in [
                ("\\chapter", "Chapter"),
                ("\\section", "Section"),
                ("\\subsection", "Subsection"),
                ("\\subsubsection", "Subsubsection"),
                ("\\paragraph", "Paragraph"),
            ] {
                if let Some(rest) = trimmed.strip_prefix(cmd)
                    && rest.trim_start_matches('*').starts_with(['[', '{'])
                {
                    return name;
                }
            }
            "Paragraph"
        })
        .unwrap_or("Paragraph");
    let show_style_text = avail_w >= 410.0;
    let style_g = show_style_text.then(|| {
        c.painter().layout_no_wrap(
            style_label.into(),
            FontId::new(12.0, theme::font::sans_500()),
            p.ink,
        )
    });
    let hw = match &style_g {
        Some(g) => 9.0 + g.size().x + 4.0 + 12.0 + 8.0,
        None => 9.0 + 16.0 + 2.0 + 12.0 + 9.0,
    };
    let (hrect, h) = c.allocate_exact_size(
        vec2(hw, 26.0),
        if disabled {
            Sense::hover()
        } else {
            Sense::click()
        },
    );
    h.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !disabled, "Heading"));
    if !disabled && (h.hovered() || matches!(ws.menu, Some(Menu::Heading(_)))) {
        c.painter()
            .rect_filled(hrect, CornerRadius::same(theme::R), p.surface_3);
    }
    let ink = if disabled {
        p.ink.gamma_multiply(0.5)
    } else {
        p.ink
    };
    if let Some(g) = style_g {
        let gw = g.size().x;
        c.painter().galley(
            pos2(hrect.left() + 9.0, hrect.center().y - g.size().y / 2.0),
            g,
            ink,
        );
        icons::paint(
            c.painter(),
            Rect::from_min_size(
                pos2(hrect.left() + 9.0 + gw + 4.0, hrect.center().y - 6.0),
                Vec2::splat(12.0),
            ),
            icons::CHEVRON_DOWN,
            if disabled { ink } else { p.muted },
        );
    } else {
        icons::paint(
            c.painter(),
            Rect::from_min_size(
                pos2(hrect.left() + 9.0, hrect.center().y - 8.0),
                Vec2::splat(16.0),
            ),
            icons::HEADING,
            ink,
        );
        icons::paint(
            c.painter(),
            Rect::from_min_size(
                pos2(hrect.left() + 27.0, hrect.center().y - 6.0),
                Vec2::splat(12.0),
            ),
            icons::CHEVRON_DOWN,
            ink,
        );
    }
    if h.on_hover_text("Heading / text style").clicked() {
        ws.menu = if matches!(ws.menu, Some(Menu::Heading(_))) {
            None
        } else {
            Some(Menu::Heading(hrect))
        };
    }
    sep(c);
    if ibtn(c, icons::BOLD, "Bold")
        .on_hover_text(tip("Bold", "bold"))
        .clicked()
    {
        todo = Some(Box::new(|ws| {
            with_editor(ws, |e, _| cmd::toggle_wrap(&mut e.doc, "textbf"))
        }));
    }
    if ibtn(c, icons::ITALIC, "Italic")
        .on_hover_text(tip("Italic", "italic"))
        .clicked()
    {
        todo = Some(Box::new(|ws| {
            with_editor(ws, |e, _| cmd::toggle_wrap(&mut e.doc, "textit"))
        }));
    }
    sep(c);
    if ibtn(c, icons::SIGMA, "Inline math ($…$)")
        .on_hover_text("Inline math ($…$)")
        .clicked()
    {
        todo = Some(Box::new(|ws| {
            with_editor(ws, |e, _| wrap_with(&mut e.doc, "$", "$"))
        }));
    }
    if ibtn(c, icons::PI, "Symbols")
        .on_hover_text(tip("Math & LaTeX symbols", "symbols"))
        .clicked()
    {
        todo = Some(Box::new(|ws| {
            ws.overlays.symbols = Some(Default::default())
        }));
    }
    if !overflow {
        if ibtn(c, icons::LINK, "Link")
            .on_hover_text("Insert link (\\href)")
            .clicked()
        {
            todo = Some(Box::new(move |ws| {
                with_editor(ws, |e, i| e.insert_template("\\href{${https://}}{${}}", i))
            }));
        }
        if ibtn(c, icons::IMAGE, "Figure")
            .on_hover_text("Insert figure")
            .clicked()
        {
            todo = Some(Box::new(|ws| ws.open_figure()));
        }
        if ibtn(c, icons::TABLE, "Table")
            .on_hover_text("Insert table")
            .clicked()
        {
            todo = Some(Box::new(|ws| ws.open_table()));
        }
        let code = ibtn(c, icons::CODE, "Code block");
        let at = code.rect;
        if code.on_hover_text("Code block").clicked() {
            todo = Some(Box::new(move |ws| {
                ws.menu = if matches!(ws.menu, Some(Menu::Code(_))) {
                    None
                } else {
                    Some(Menu::Code(at))
                };
            }));
        }
    }
    let cite_btn = if compact_labels {
        Button::icon(icons::BOOK_OPEN_TEXT, "Cite")
            .size(Size::Sm)
            .enabled(!disabled)
            .show_icon(c, p)
    } else {
        Button::new("Cite")
            .with_icon(icons::BOOK_OPEN_TEXT)
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .enabled(!disabled)
            .show(c, p)
    };
    if cite_btn
        .on_hover_text(tip("Insert a citation", "cite"))
        .clicked()
    {
        cite = true;
    }
    if !overflow {
        sep(c);
        for (icon, label, env) in [
            (icons::LIST, "Bulleted list", "itemize"),
            (icons::LIST_ORDERED, "Numbered list", "enumerate"),
        ] {
            if ibtn(c, icon, label).on_hover_text(label).clicked() {
                let t = format!("\\begin{{{env}}}\n\t\\item ${{}}\n\\end{{{env}}}");
                todo = Some(Box::new(move |ws| {
                    with_editor(ws, |e, i| e.insert_template(&t, i))
                }));
            }
        }
    } else {
        let more = Button::icon(icons::ELLIPSIS, "More formatting")
            .size(Size::Sm)
            .enabled(!disabled)
            .on(matches!(ws.menu, Some(Menu::EditMore(_))))
            .show_icon(c, p);
        let at = more.rect;
        if more.on_hover_text("More formatting and inserts").clicked() {
            ws.menu = if matches!(ws.menu, Some(Menu::EditMore(_))) {
                None
            } else {
                Some(Menu::EditMore(at))
            };
        }
    }
    sep(c);
    let comment_btn = if compact_labels {
        Button::icon(icons::MESSAGE_SQUARE_PLUS, "Comment")
            .size(Size::Sm)
            .enabled(has_editor)
            .show_icon(c, p)
    } else {
        Button::new("Comment")
            .with_icon(icons::MESSAGE_SQUARE_PLUS)
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .enabled(has_editor)
            .show(c, p)
    };
    if comment_btn
        .on_hover_text(tip("Add a comment on the selection", "add-comment"))
        .clicked()
    {
        comment = true;
    }
    let sync_btn = if compact_labels {
        Button::icon(icons::LOCATE, "Go to PDF")
            .size(Size::Sm)
            .enabled(!disabled)
            .show_icon(c, p)
    } else {
        let b = Button::new("Show in PDF")
            .with_icon(icons::LOCATE)
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .enabled(!disabled)
            .show(c, p);
        c.ctx()
            .accesskit_node_builder(b.id, |n| n.set_label("Go to PDF"));
        b
    };
    if sync_btn.on_hover_text(tip("Show in PDF", "sync")).clicked() {
        sync = true;
    }
    if let Some(f) = todo {
        f(ws);
    }
    (sync, comment, cite)
}

/// Runs a command on the open file's editor with its indentation, and shows the result.
fn with_editor(ws: &mut Workspace, f: impl FnOnce(&mut view::Editor, Indent)) {
    let indent = ws.indent;
    let Some(active) = ws.tabs.active.clone() else {
        return;
    };
    if let Some(ed) = ws.tabs.editors.get_mut(&active) {
        let before = ed.doc.version;
        f(ed, indent);
        view::after_command(ed);
        if ed.doc.version != before {
            ed.mark_reported();
            let delay = ws.saves.buffers.autosave_ms;
            ws.saves
                .buffers
                .edit(&active, std::time::Instant::now(), delay);
        }
    }
}

/// Surrounds each selection with `open` and `close`, or removes them when already there.
fn wrap_with(d: &mut crate::editor::buffer::Doc, open: &str, close: &str) {
    use crate::editor::buffer::{Change, EditKind, Range};
    let (no, nc) = (open.chars().count(), close.chars().count());
    let (c, s) = d.change_by_range(|d, r| {
        let before = d.slice(r.from().saturating_sub(no), r.from());
        let after = d.slice(r.to(), r.to() + nc);
        if before == open && after == close {
            return (
                vec![
                    Change::delete(r.from() - no, r.from()),
                    Change::delete(r.to(), r.to() + nc),
                ],
                Range::new(r.from() - no, r.to() - no),
            );
        }
        (
            vec![
                Change::insert(r.from(), open),
                Change::insert(r.to(), close),
            ],
            Range::new(r.from() + no, r.to() + no),
        )
    });
    d.apply(c, s, EditKind::Other);
}

// ── Status bar ─────────────────────────────────────────────────────────────

/// Compact clickable chip for `< 340 px` status bars so Tier 1 active exceptions (`OV-8`
/// chapters, `Restricted`) survive narrow widths without clipping or overlapping.
#[allow(clippy::too_many_arguments)]
fn status_chip(
    ui: &mut Ui,
    p: &Palette,
    icon: Option<Icon>,
    text: &str,
    a11y_label: &str,
    tone: ChipTone,
    compact: bool,
) -> egui::Response {
    if !compact {
        return widgets::chip_button(ui, p, icon, text, a11y_label, tone);
    }
    let (bg, fg) = tone.soft_colors(p);
    let g = ui.painter().layout_no_wrap(
        text.to_owned(),
        FontId::new(10.5, theme::font::sans_600()),
        fg,
    );
    let icon_w = if icon.is_some() { 11.0 + 3.0 } else { 0.0 };
    let pad = 5.0;
    let width = (pad * 2.0 + icon_w + g.size().x).max(20.0);
    let (rect, r) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, a11y_label));
    if ui.is_rect_visible(rect) {
        let fill = if r.hovered() {
            bg.lerp_to_gamma(fg, 0.08)
        } else {
            bg
        };
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
        let mut x = rect.left() + pad;
        if let Some(ico) = icon {
            icons::paint(
                ui.painter(),
                Rect::from_min_size(pos2(x, rect.center().y - 5.5), Vec2::splat(11.0)),
                ico,
                fg,
            );
            x += 14.0;
        }
        ui.painter()
            .galley(pos2(x, rect.center().y - g.size().y / 2.0), g, fg);
        widgets::focus_ring(ui, &r, rect, p, 6);
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Clickable `WF-5` current-heading breadcrumb pill (`§ <title>`), strictly capped at `<= 160 px`.
fn heading_breadcrumb(ui: &mut Ui, p: &Palette, title: &str, max_w: f32, tip: &str) -> StatusLink {
    let display_title = if title.is_empty() {
        "(untitled)"
    } else {
        title
    };
    let text = format!("§ {display_title}");
    let cap = max_w.clamp(40.0, 160.0);
    let pad_x = 6.0;
    let mut job = egui::text::LayoutJob::simple_singleline(
        text,
        FontId::new(11.5, theme::font::sans_500()),
        p.muted,
    );
    job.wrap.max_width = (cap - pad_x * 2.0).max(16.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let g = ui.fonts_mut(|f| f.layout_job(job));
    let w = (g.size().x + pad_x * 2.0).min(cap);
    let (rect, r) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
    let a11y = format!("Current section: {display_title}");
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &a11y));
    let keyboard = r.has_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space));
    if r.hovered() || r.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::R_SM), p.surface_3);
    }
    let ink = if r.hovered() || r.has_focus() {
        p.ink
    } else {
        p.muted
    };
    ui.painter().with_clip_rect(rect).galley(
        pos2(rect.left() + pad_x, rect.center().y - g.size().y / 2.0),
        g,
        ink,
    );
    widgets::focus_ring(ui, &r, rect, p, theme::R_SM);
    StatusLink(
        r.on_hover_text(tip)
            .on_hover_cursor(egui::CursorIcon::PointingHand),
        keyboard,
    )
}

/// Exception-prioritized 4-tier status bar (Contract 7 / `WF-5`):
/// - Tier 1 (Active Exceptions — ALWAYS survive even `< 340 px`): Errors, Restricted, Draft,
///   `OV-8` amber `N/M chapters` pill, failed save.
/// - Tier 2 (Core context): `Ln/Col`, save state, word count (`>= 340 px`).
/// - Tier 3 (Contextual breadcrumb — `>= 580 px` or Focus Mode `F11`): clickable `§ heading`
///   capped at `<= 160 px`.
/// - Tier 4 (Secondary indicators — hidden progressively at narrow widths): Compiler (`>= 340 px`),
///   spell language / grammar / Old TeX Live / LSP (`>= 430 px`).
///
/// True when a setting changed.
pub fn status_bar(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    settings: &mut Settings,
    backend: &Backend,
) -> bool {
    let mut changed = false;
    let rect = ui.max_rect();
    ui.painter().rect_filled(
        rect,
        CornerRadius {
            nw: 0,
            ne: 0,
            sw: theme::R_LG - 1,
            se: theme::R_LG - 1,
        },
        p.surface_2,
    );
    ui.painter()
        .hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, p.border));
    let bar_w = rect.width();
    let tight = bar_w < 340.0;
    let show_secondary_wide = bar_w >= 430.0;
    let show_breadcrumb = bar_w >= 580.0 || ws.focus_mode;
    let pad_x = if tight { 6.0 } else { 12.0 };
    let gap = if tight { 6.0 } else { 14.0 };
    let mut c = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(pad_x, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    c.spacing_mut().item_spacing.x = gap;
    let small = |t: String, color: Color32| {
        egui::RichText::new(t)
            .size(if tight { 10.5 } else { 11.5 })
            .color(color)
    };
    let is_editor = ws
        .tabs
        .active
        .as_deref()
        .is_some_and(|a| ws.tabs.editors.contains_key(a));

    // Precompute right-side Tier 1 Active Exceptions so they are always reserved and never
    // displaced by Tier 2/3/4 indicators.
    let chapters = ws.main_included_chapters();
    let has_chapters_pill = !ws.info.config.include_only.is_empty() && !chapters.is_empty();
    let chapters_text = if has_chapters_pill {
        format!(
            "{}/{} chapters",
            ws.info.config.include_only.len(),
            chapters.len()
        )
    } else {
        String::new()
    };
    let live_inc = has_chapters_pill && ws.main_has_live_includeonly();
    let has_restricted = !ws.trusted;
    let has_draft = ws.info.config.draft;
    let draft_text = if tight { "Draft" } else { "Draft mode" };
    let mut tier1_right_w = 0.0f32;
    let chip_est = |ui: &Ui, text: &str, has_icon: bool| -> f32 {
        let sz = if tight { 10.5 } else { 12.5 };
        let pad = if tight { 10.0 } else { 20.0 };
        let ico = if has_icon {
            if tight { 14.0 } else { 19.0 }
        } else {
            0.0
        };
        ui.painter()
            .layout_no_wrap(
                text.to_owned(),
                FontId::new(sz, theme::font::sans_600()),
                p.ink,
            )
            .size()
            .x
            + pad
            + ico
    };
    if has_restricted {
        tier1_right_w += chip_est(&c, "Restricted", false) + gap;
    }
    if has_chapters_pill {
        tier1_right_w += chip_est(&c, &chapters_text, live_inc) + gap;
    }
    if has_draft {
        tier1_right_w += c
            .painter()
            .layout_no_wrap(
                draft_text.to_owned(),
                FontId::proportional(if tight { 11.0 } else { 12.0 }),
                p.warn,
            )
            .size()
            .x
            + gap;
    }

    // Tier 2 (Left): Core cursor / file context + Save state.
    if is_editor {
        let line = if ws.cursor.0.is_empty() {
            1
        } else {
            ws.cursor.1
        };
        let col = ws.cursor_col.max(1);
        c.label(small(format!("Ln {line}, Col {col}"), p.muted));
        if ws.selection_words > 0 && !tight {
            c.label(small(format!("{} selected", ws.selection_words), p.muted))
                .on_hover_text("Words in the selection");
        }
        if let Some(a) = ws.tabs.active.clone() {
            let failed = ws.saves.buffers.failed.iter().any(|f| f == a.as_str());
            if failed {
                // Failed save is an active exception (Tier 1): always visible.
                c.label(
                    small("Not saved".into(), p.error)
                        .font(FontId::new(11.5, theme::font::sans_600())),
                );
            } else if !tight {
                let text = if ws.saves.buffers.is_dirty(&a) {
                    "Unsaved"
                } else {
                    "Saved"
                };
                c.label(small(text.into(), p.faint));
            }
        }
    } else if let Some(a) = ws.tabs.active.as_deref() {
        c.label(small(tree::base_name(a).to_owned(), p.muted));
    }

    // Tier 1 (Left): Active build errors / warnings ALWAYS survive even `< 340 px`.
    let errors = ws.build.errors();
    let warnings = ws.build.warnings();
    if errors > 0 || warnings > 0 {
        let mut parts = Vec::new();
        if errors > 0 {
            if tight {
                parts.push(format!("{errors} err"));
            } else {
                parts.push(format!(
                    "{errors} error{}",
                    if errors == 1 { "" } else { "s" }
                ));
            }
        }
        if warnings > 0 && (!tight || errors == 0) {
            if tight {
                parts.push(format!("{warnings} warn"));
            } else {
                parts.push(format!(
                    "{warnings} warning{}",
                    if warnings == 1 { "" } else { "s" }
                ));
            }
        }
        let col = if errors > 0 { p.error } else { p.warn };
        if status_link(&mut c, parts.join(" · "), col, "Show problems", errors > 0).clicked()
            && ws.open_side(SidePanel::Problems, backend, settings)
        {
            changed = true;
        }
    } else if ws.build.failed()
        && status_link(
            &mut c,
            if tight {
                "Failed".into()
            } else {
                "Build failed".into()
            },
            p.error,
            "Show problems",
            true,
        )
        .clicked()
        && ws.open_side(SidePanel::Problems, backend, settings)
    {
        changed = true;
    }

    // Tier 3 (Left): Contextual current heading breadcrumb (`>= 580 px` or Focus Mode `F11`),
    // capped at `<= 160 px` and never crowding out Tier 1 exceptions.
    if show_breadcrumb
        && let Some(idx) = ws.current_heading()
        && let Some(title) = ws.analysis.headings.get(idx).map(|h| h.title.clone())
    {
        let room = c.available_width() - tier1_right_w - 8.0;
        if room >= 48.0 {
            let tip = format!(
                "§ {} — click to jump to a section ({})",
                if title.is_empty() {
                    "(untitled)"
                } else {
                    title.as_str()
                },
                display(keys_of("goto-heading"))
            );
            if heading_breadcrumb(&mut c, p, &title, room.min(160.0), &tip).clicked() {
                ws.open_palette(super::palette::Kind::Headings, settings);
            }
        }
    }

    // Right side (right-to-left): reserve space for Tier 1 exceptions so Tier 4/2 secondary items
    // hide progressively while Tier 1 (`Restricted`, `OV-8` chapters, `Draft`) always survive.
    c.with_layout(egui::Layout::right_to_left(egui::Align::Center), |c| {
        c.spacing_mut().item_spacing.x = gap;
        let text_w = |ui: &Ui, s: &str| {
            ui.painter()
                .layout_no_wrap(s.to_owned(), FontId::proportional(12.0), p.muted)
                .size()
                .x
        };
        let mut remaining_t1 = tier1_right_w;

        // Tier 4: Compiler (`>= 340 px`, drops if space needed for Tier 1).
        if !tight {
            let eng = engine_name(ws.info.config.engine);
            let need = text_w(c, eng) + gap + remaining_t1;
            if c.available_width() >= need
                && status_link(
                    c,
                    eng.into(),
                    p.muted,
                    "Compiler: change it in Project settings",
                    false,
                )
                .clicked()
            {
                ws.open_project_settings();
            }
        }
        // Tier 2: Word count (`>= 340 px`, drops only if space needed for Tier 1).
        if !tight && ws.analysis.total_words > 0 {
            let words_txt = format!("{} words", super::sheets::group_digits(ws.analysis.total_words));
            let need = text_w(c, &words_txt) + gap + remaining_t1;
            if c.available_width() >= need
                && status_link(
                    c,
                    words_txt,
                    p.muted,
                    "Words in the document body, without commands, maths or comments. Click for the count per file.",
                    false,
                )
                .clicked()
            {
                ws.open_word_count(backend);
            }
        }
        // Tier 4: Spell language (`>= 430 px`, drops if space needed for Tier 1).
        let lang = ws.spell_language(settings);
        if show_secondary_wide && lang != "off" {
            let need = text_w(c, &lang) + gap + remaining_t1;
            if c.available_width() >= need
                && status_link(
                    c,
                    lang,
                    p.muted,
                    "Spell-check language: change it in Project settings",
                    false,
                )
                .clicked()
            {
                ws.open_project_settings();
            }
        }

        // Tier 1 Active Exceptions: ALWAYS rendered regardless of width (`< 340 px` included).
        if has_restricted {
            let est = chip_est(c, "Restricted", false) + gap;
            remaining_t1 = (remaining_t1 - est).max(0.0);
            if status_chip(
                c,
                p,
                None,
                "Restricted",
                "Restricted project: click to manage trust",
                ChipTone::Warn,
                tight,
            )
            .on_hover_text("Restricted project: external tools and git are disabled. Click to change in Project settings.")
            .clicked()
            {
                ws.open_project_trust_settings();
            }
        }
        if has_chapters_pill {
            let est = chip_est(c, &chapters_text, live_inc) + gap;
            remaining_t1 = (remaining_t1 - est).max(0.0);
            let n = ws.info.config.include_only.len();
            let m = chapters.len();
            let tip = if live_inc {
                format!(
                    "Partial build: {n} of {m} chapters selected (warning: main.tex also has \\includeonly{{…}}). Click to change chapters."
                )
            } else {
                format!(
                    "Partial build: only {n} of {m} chapters are compiled. Click to change or include all chapters."
                )
            };
            let pill = status_chip(
                c,
                p,
                live_inc.then_some(icons::TRIANGLE_ALERT),
                &chapters_text,
                &chapters_text,
                ChipTone::Warn,
                tight,
            )
            .on_hover_text(tip);
            if pill.clicked() {
                ws.menu = if matches!(ws.menu, Some(Menu::Chapters(_))) {
                    None
                } else {
                    Some(Menu::Chapters(pill.rect))
                };
            }
        }
        if has_draft {
            let est = text_w(c, draft_text) + gap;
            remaining_t1 = (remaining_t1 - est).max(0.0);
            if status_link(
                c,
                draft_text.into(),
                p.warn,
                "Figures are drawn as boxes. Click to build normally again.",
                false,
            )
            .clicked()
            {
                ws.set_config(backend, settings, |c| c.draft = false);
            }
        }

        // Tier 4 secondary statuses (`>= 430 px`, only when ample room remains).
        if show_secondary_wide
            && let Some(err) = ws.spelling.checks.grammar.error.clone()
            && c.available_width() >= text_w(c, "Grammar error") + gap + remaining_t1
            && status_link(
                c,
                "Grammar error".into(),
                p.warn,
                &format!("LanguageTool failed: {err}. Click to retry."),
                false,
            )
            .clicked()
        {
            ws.spelling.checks.grammar.error = None;
            ws.spelling.checks.grammar.asked.clear();
            ws.spelling.checks.grammar.generation += 1;
            ws.notice(format!("Retrying grammar check ({err})"), Tone::Info);
        }
        if show_secondary_wide
            && ws.tex_outdated
            && c.available_width() >= text_w(c, "Old TeX Live") + gap + remaining_t1
        {
            c.label(small("Old TeX Live".into(), p.warn))
                .on_hover_text("Some packages may lack newer features");
        }
        if show_secondary_wide {
            match &ws.lsp.state {
                crate::lsp::State::Starting
                    if c.available_width()
                        >= text_w(c, "Starting completion") + 24.0 + gap + remaining_t1 =>
                {
                    let r = c
                        .label(small("Starting completion".into(), p.muted))
                        .on_hover_text("The language server is starting");
                    let ring = Rect::from_center_size(
                        pos2(r.rect.left() - 10.0, r.rect.center().y),
                        vec2(8.0, 8.0),
                    );
                    let t = c.input(|i| i.time) as f32;
                    c.painter().add(egui::Shape::Path(egui::epaint::PathShape::line(
                        (0..=12)
                            .map(|k| {
                                let a = t * std::f32::consts::TAU / 0.8 + k as f32 * 0.4;
                                ring.center() + vec2(a.cos(), a.sin()) * 3.5
                            })
                            .collect(),
                        Stroke::new(1.5, p.muted),
                    )));
                    c.add_space(8.0);
                    c.ctx().request_repaint_after(theme::ANIMATION_FRAME);
                }
                crate::lsp::State::Failed(_)
                    if c.available_width() >= text_w(c, "No completion") + gap + remaining_t1
                        && status_link(
                            c,
                            "No completion".into(),
                            p.muted,
                            "Why is completion off?",
                            false,
                        )
                        .clicked() =>
                {
                    ws.notice("Completion, hover and go to definition come from texlab, which Lemmata downloads the first time it's needed but couldn't start. Check the internet connection, or install texlab yourself (your package manager, or cargo install texlab), then reopen the project.", Tone::Info);
                }
                _ => {}
            }
        }
    });
    changed
}

struct StatusLink(egui::Response, bool);

impl StatusLink {
    fn clicked(&self) -> bool {
        self.0.clicked() || self.1
    }
}

/// `.status-link`: plain text until hovered or focused, then underlined (`.bad` ones always are).
fn status_link(ui: &mut Ui, text: String, color: Color32, tip: &str, bad: bool) -> StatusLink {
    let r = ui.add(
        egui::Label::new(egui::RichText::new(text).size(12.0).color(color)).sense(Sense::click()),
    );
    let keyboard = r.has_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space));
    if bad || r.hovered() || r.has_focus() {
        ui.painter().hline(
            r.rect.x_range(),
            r.rect.bottom() - 1.0,
            Stroke::new(1.0, color),
        );
    }
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    StatusLink(
        r.on_hover_text(tip)
            .on_hover_cursor(egui::CursorIcon::PointingHand),
        keyboard,
    )
}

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
            use super::palette::label;
            // The palette's commands, by id; "" is a separator, "#…" a heading.
            const MENU: [&str; 29] = [
                "#Project",
                "close",
                "project-settings",
                "save-template",
                "words",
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
                        "palette" => ws.open_palette(super::palette::Kind::Commands, settings),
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
                        super::files::all_dir_paths(&ws.info.tree, &mut ws.collapsed);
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
fn chapters_menu(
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

fn chapter_menu_row(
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

/// A heading command on the cursor's line (changing the one there), or a new one (Editor.svelte heading).
fn heading(e: &mut view::Editor, name: &str, indent: Indent) {
    let d = &mut e.doc;
    let n = d.line_of(d.selection.main().head);
    let text = d.line(n);
    let trimmed = text.trim_start();
    let ws = text.chars().count() - trimmed.chars().count();
    for h in [
        "part",
        "chapter",
        "section",
        "subsection",
        "subsubsection",
        "paragraph",
    ] {
        if let Some(rest) = trimmed.strip_prefix(&format!("\\{h}"))
            && rest.trim_start_matches('*').starts_with(['[', '{'])
        {
            use crate::editor::buffer::{Change, ChangeSet, EditKind, Range, Selection};
            let from = d.line_start(n) + ws + 1;
            let sel = d.selection.clone();
            let cs = ChangeSet::new(vec![Change {
                from,
                to: from + h.len(),
                insert: name.into(),
            }]);
            // BUG-164: map cursor & selection offsets cleanly through the command-length delta.
            let ranges = sel
                .ranges
                .iter()
                .map(|r| Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
                .collect();
            let mapped = Selection::normalized(ranges, sel.main);
            d.apply(cs, mapped, EditKind::Other);
            return;
        }
    }
    if d.selection.main().is_empty() {
        e.insert_template(&format!("\\{name}{{${{}}}}"), indent);
    } else {
        cmd::toggle_wrap(d, name);
    }
}

/// Tabs to the right of `path`, or empty if `path` is missing or last (BUG-021).
fn tabs_to_the_right<'a>(tabs: &'a [FileKey], path: &str) -> &'a [FileKey] {
    tabs.iter()
        .position(|t| t == path)
        .and_then(|i| i.checked_add(1))
        .and_then(|next| tabs.get(next..))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{FileKey, tabs_to_the_right};

    #[test]
    fn tabs_to_the_right_handles_empty_missing_and_boundary_tabs() {
        let s = |xs: &[&str]| {
            xs.iter()
                .map(|x| crate::paths::FileKey::from(*x))
                .collect::<Vec<_>>()
        };
        assert!(tabs_to_the_right(&[], "main.tex").is_empty());
        assert!(tabs_to_the_right(&s(&["a.tex", "b.tex"]), "gone.tex").is_empty());
        assert!(tabs_to_the_right(&s(&["a.tex", "b.tex"]), "b.tex").is_empty());
        assert_eq!(
            tabs_to_the_right(&s(&["a.tex", "b.tex", "c.tex"]), "a.tex"),
            &s(&["b.tex", "c.tex"])[..]
        );
        assert_eq!(
            tabs_to_the_right(&s(&["a.tex", "b.tex", "c.tex"]), "b.tex"),
            &s(&["c.tex"])[..]
        );
    }

    #[test]
    fn compile_menu_tectonic_selection_does_not_mutate_config_bib() {
        // BUG-081 / EGM-M3: switching compiler to Tectonic via Menu::Compile updates only
        // `config.engine` and leaves `config.bib` (Auto or Biber) unmutated.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("lemmata.toml"), "bib = \"biber\"\n").unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = crate::store::Settings::default();
        assert_eq!(ws.info.config.bib, lemmata_project::Bib::Biber);

        let (e, _) = super::ENGINES
            .iter()
            .find(|(_, l)| *l == "Tectonic")
            .copied()
            .unwrap();
        ws.set_config(&backend, &settings, |c| c.engine = e);
        assert_eq!(ws.info.config.engine, lemmata_project::Engine::Tectonic);
        assert_eq!(
            ws.info.config.bib,
            lemmata_project::Bib::Biber,
            "BUG-081: selecting Tectonic must not mutate Config.bib"
        );
    }

    #[test]
    fn outline_meta_computes_subtree_totals_and_keys_in_linear_time() {
        // BUG-162: O(N) stack pass matches O(N^2) subtree sum semantics for nested, skipped,
        // and duplicate headings and scales cleanly to large theses.
        let h = |file: &str, level: u8, title: &str, words: u32| lemmata_project::Heading {
            file: file.into(),
            line: 1,
            level,
            title: title.into(),
            words,
        };
        let headings = vec![
            h("main.tex", 1, "Intro", 10),
            h("main.tex", 3, "Deep Note", 20), // skipped level 2
            h("main.tex", 2, "Background", 30),
            h("main.tex", 3, "Details", 40),
            h("main.tex", 1, "Intro", 50), // duplicate title/level/file
            h("ch2.tex", 2, "Methods", 60),
            h("ch2.tex", 0, "Part II", 5),
            h("ch2.tex", 1, "Results", 70),
        ];
        let brute: Vec<u32> = (0..headings.len())
            .map(|i| {
                headings[i..]
                    .iter()
                    .enumerate()
                    .take_while(|(k, x)| *k == 0 || x.level > headings[i].level)
                    .map(|(_, x)| x.words)
                    .sum()
            })
            .collect();
        let meta = super::OutlineMeta::from_headings(&headings);
        assert_eq!(meta.totals, brute);
        assert_eq!(meta.totals, vec![100, 20, 70, 40, 110, 60, 75, 70]);
        assert_eq!(meta.min_level, 0);
        assert_eq!(meta.keys[0], "main.tex:1:Intro:1");
        assert_eq!(meta.keys[4], "main.tex:1:Intro:2");

        // Large-thesis smoke test (5,000 headings).
        let big: Vec<lemmata_project::Heading> = (0..5_000)
            .map(|i| h("thesis.tex", (i % 4) as u8, &format!("S{i}"), 1))
            .collect();
        let big_meta = super::OutlineMeta::from_headings(&big);
        assert_eq!(big_meta.totals.len(), 5_000);
        assert_eq!(big_meta.totals[0], 4); // level 0 covers levels 1, 2, 3 before next level 0
        assert_eq!(big_meta.totals[1], 3); // level 1 covers levels 2, 3
        assert_eq!(big_meta.totals[2], 2); // level 2 covers level 3
        assert_eq!(big_meta.totals[3], 1); // level 3 is a leaf
        assert!(super::OutlineMeta::from_headings(&[]).totals.is_empty());
    }

    #[test]
    fn tab_display_names_disambiguates_duplicates_in_linear_time() {
        // BUG-162: O(T) HashMap basename count matches exact disambiguation semantics.
        let tabs: Vec<FileKey> = [
            "main.tex",
            "chapters/intro.tex",
            "appendix/intro.tex",
            "notes.tex",
            "sub/main.tex",
        ]
        .into_iter()
        .map(FileKey::from)
        .collect();
        assert_eq!(
            super::tab_display_names(&tabs),
            vec![
                "main.tex",
                "chapters/intro.tex",
                "appendix/intro.tex",
                "notes.tex",
                "sub/main.tex",
            ]
        );

        let many: Vec<FileKey> = (0..1_000)
            .map(|i| FileKey::from(format!("dir{}/section_{}.tex", i, i % 500)))
            .collect();
        let names = super::tab_display_names(&many);
        assert_eq!(names.len(), 1_000);
        assert_eq!(names[0], "dir0/section_0.tex");
        assert_eq!(names[500], "dir500/section_0.tex");
    }

    #[test]
    fn ov8_chapters_submenu_status_pill_and_live_includeonly_warning() {
        use egui_kittest::kittest::Queryable;

        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("thesis");
        std::fs::create_dir_all(&proj).unwrap();
        let main_tex = "\
\\documentclass{book}
\\includeonly{ch1}
\\begin{document}
\\include{ch1}
\\include{ch2}
\\include{ch3}
\\end{document}
";
        std::fs::write(proj.join("main.tex"), main_tex).unwrap();
        for ch in ["ch1.tex", "ch2.tex", "ch3.tex"] {
            std::fs::write(proj.join(ch), "Chapter body.\n").unwrap();
        }

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = crate::store::Settings::default();

        // Populate main.tex editor live so chapters & live `\includeonly` are immediate.
        let mut ed = crate::editor::view::Editor::new(main_tex, true);
        ed.path = "main.tex".into();
        ws.tabs.editors.insert("main.tex".into(), ed);
        ws.tabs.active = Some("main.tex".into());
        assert_eq!(
            ws.main_included_chapters(),
            vec!["ch1".to_owned(), "ch2".to_owned(), "ch3".to_owned()]
        );
        assert!(ws.main_has_live_includeonly());

        // 1. Open `Menu::Compile` -> click `"Chapters (All)"` -> transitions to `Menu::Chapters`.
        let anchor = eframe::egui::Rect::from_min_size(
            eframe::egui::pos2(720.0, 12.0),
            eframe::egui::vec2(30.0, 30.0),
        );
        ws.menu = Some(super::Menu::Compile(anchor));
        let mut h = crate::testing::cpu_harness_state(
            [900.0, 560.0],
            crate::theme::LIGHT,
            |ui,
             (ws, backend, settings): &mut (
                super::Workspace,
                crate::backend::Backend,
                crate::store::Settings,
            )| {
                let mut action = None;
                let rect = ui.max_rect();
                let bar = eframe::egui::Rect::from_min_max(
                    eframe::egui::pos2(rect.left(), rect.bottom() - 30.0),
                    rect.max,
                );
                super::status_bar(
                    &mut ui.new_child(eframe::egui::UiBuilder::new().max_rect(bar)),
                    &crate::theme::LIGHT,
                    ws,
                    settings,
                    backend,
                );
                super::menus(
                    ui.ctx(),
                    &crate::theme::LIGHT,
                    ws,
                    settings,
                    backend,
                    &mut action,
                );
            },
            (ws, backend, settings),
        );
        h.run_steps(3);
        h.get_by_label("Chapters (All)").click();
        h.run_steps(3);
        assert!(matches!(h.state().0.menu, Some(super::Menu::Chapters(_))));
        crate::testing::assert_ui_geometry(&h, "OV-8 chapters submenu with live includeonly");

        // 2. Toggle `ch1` inside the Chapters popover -> `include_only == ["ch1"]`, triggers build.
        h.get_by_label("ch1").click();
        h.run_steps(3);
        assert_eq!(h.state().0.info.config.include_only, vec!["ch1".to_owned()]);
        assert!(h.state().0.build.after_config);

        // 3. Close popover and verify amber `1/3 chapters` status-bar pill appears and re-opens
        // `Menu::Chapters` on click!
        h.state_mut().0.menu = None;
        h.run_steps(2);
        h.get_by_label("1/3 chapters").click();
        h.run_steps(3);
        assert!(matches!(h.state().0.menu, Some(super::Menu::Chapters(_))));

        // 4. Selecting all remaining chapters normalizes back to empty (`All chapters`).
        h.get_by_label("ch2").click();
        h.run_steps(2);
        assert_eq!(
            h.state().0.info.config.include_only,
            vec!["ch1".to_owned(), "ch2".to_owned()]
        );
        h.get_by_label("ch3").click();
        h.run_steps(2);
        assert!(
            h.state().0.info.config.include_only.is_empty(),
            "selecting all chapters must normalize to empty (All chapters)"
        );

        // 5. Re-select `ch2` then click `"All chapters"` to clear.
        h.get_by_label("ch2").click();
        h.run_steps(2);
        assert_eq!(h.state().0.info.config.include_only, vec!["ch2".to_owned()]);
        h.get_by_label("All chapters").click();
        h.run_steps(2);
        assert!(h.state().0.info.config.include_only.is_empty());
    }

    #[test]
    fn bug164_heading_maps_cursor_and_selection_through_command_length_change() {
        use crate::editor::buffer::{Range, Selection};
        use crate::editor::commands::Indent;
        use crate::editor::view::Editor;

        // 1. Cursor inside `{Intro}` stays on the same character when `\section` -> `\subsubsection`.
        let mut ed = Editor::new("\\section{Intro}\n", true);
        let title_start = "\\section{".len();
        ed.doc.selection = Selection::cursor(title_start + 2); // between "In" and "tro"
        super::heading(&mut ed, "subsubsection", Indent::Spaces(2));
        assert_eq!(ed.doc.text(), "\\subsubsection{Intro}\n");
        let head = ed.doc.selection.main().head;
        assert_eq!(
            ed.doc.slice(head, head + 3),
            "tro",
            "cursor must remain right before 'tro'"
        );

        // 2. Non-empty selection over "Intro" stays strictly over "Intro" when shrinking `\subsubsection` -> `\part`.
        let sel_from = "\\subsubsection{".len();
        let sel_to = sel_from + "Intro".len();
        ed.doc.selection = Selection::single(Range::new(sel_from, sel_to));
        super::heading(&mut ed, "part", Indent::Spaces(2));
        assert_eq!(ed.doc.text(), "\\part{Intro}\n");
        let main = ed.doc.selection.main();
        assert_eq!(
            ed.doc.slice(main.from(), main.to()),
            "Intro",
            "selection must remain strictly on 'Intro' after shrinking command"
        );

        // 3. Preserves leading indentation and starred headings (`\section*{Title}`).
        let mut ed2 = Editor::new("  \\section*{Title}\n", true);
        let s = "  \\section*{".len();
        ed2.doc.selection = Selection::single(Range::new(s, s + "Title".len()));
        super::heading(&mut ed2, "subsection", Indent::Spaces(2));
        assert_eq!(ed2.doc.text(), "  \\subsection*{Title}\n");
        let main2 = ed2.doc.selection.main();
        assert_eq!(ed2.doc.slice(main2.from(), main2.to()), "Title");
    }

    #[test]
    fn wf5_outline_filter_preserves_ancestors_and_orders_floats_by_input_document_order() {
        let h = |file: &str, line: u32, level: u8, title: &str| lemmata_project::Heading {
            file: file.into(),
            line,
            level,
            title: title.into(),
            words: 10,
        };
        // Headings already follow `\input` document order: `ch2.tex` appears BEFORE `ch1.tex`!
        let headings = vec![
            h("ch2.tex", 1, 1, "Chapter Two"),
            h("ch2.tex", 5, 2, "Architecture"),
            h("ch1.tex", 1, 1, "Chapter One"),
            h("ch1.tex", 8, 2, "Evaluation"),
            h("ch1.tex", 12, 3, "Ablation Study"),
        ];
        let floats = vec![
            // Alphabetically ch1 comes before ch2, and unused.tex is outside document order.
            super::OutlineFloat {
                is_table: true,
                file: "ch1.tex".into(),
                line: 15,
                caption: "Ablation numbers".into(),
                label: Some("tab:ablation".into()),
            },
            super::OutlineFloat {
                is_table: false,
                file: "ch2.tex".into(),
                line: 9,
                caption: "System diagram".into(),
                label: Some("fig:arch".into()),
            },
            super::OutlineFloat {
                is_table: false,
                file: "unused_draft.tex".into(),
                line: 3,
                caption: "Unused".into(),
                label: Some("fig:unused".into()),
            },
        ];
        let (before, after, top) =
            super::attach_floats_in_document_order(&headings, &floats, "main.tex");
        assert!(top.is_empty());
        // Document order: fig:arch attaches to heading[1] (ch2 Architecture), tab:ablation to heading[4] (ch1 Ablation Study).
        assert_eq!(after[1].len(), 1);
        assert_eq!(after[1][0].label.as_deref(), Some("fig:arch"));
        assert_eq!(after[4].len(), 1);
        assert_eq!(after[4][0].label.as_deref(), Some("tab:ablation"));
        assert!(
            after
                .iter()
                .chain(&before)
                .all(|b| b.iter().all(|f| f.file != "unused_draft.tex")),
            "floats in files outside ws.analysis.headings must be omitted"
        );

        // Filtering by "ablation" preserves ancestor chain: Chapter One -> Evaluation -> Ablation Study, hiding Chapter Two.
        let (visible, direct) =
            super::filter_outline_with_floats(&headings, &before, &after, "ablation", true);
        assert_eq!(visible, vec![false, false, true, true, true]);
        assert_eq!(direct, vec![false, false, false, false, true]);

        // Filtering by a figure caption ("system diagram") preserves ancestor headings Chapter Two -> Architecture.
        let (vis_f, dir_f) =
            super::filter_outline_with_floats(&headings, &before, &after, "system diagram", true);
        assert_eq!(vis_f, vec![true, true, false, false, false]);
        assert_eq!(dir_f, vec![false, false, false, false, false]);

        // Live in-memory `.tex` float scanner ignores comments and extracts captions/labels.
        let tex = "\
% \\begin{figure}\\caption{Commented out}\\end{figure}
\\begin{figure}[t]
  \\centering
  \\caption[Short]{Live figure caption}
  \\label{fig:live}
\\end{figure}
\\begin{table*}
  \\caption{Results table}
  \\label{tab:res}
\\end{table*}
";
        let scanned = super::scan_tex_floats("main.tex", tex);
        assert_eq!(scanned.len(), 2);
        assert!(!scanned[0].is_table);
        assert_eq!(scanned[0].caption, "Live figure caption");
        assert_eq!(scanned[0].label.as_deref(), Some("fig:live"));
        assert!(scanned[1].is_table);
        assert_eq!(scanned[1].caption, "Results table");
        assert_eq!(scanned[1].label.as_deref(), Some("tab:res"));
    }

    #[test]
    fn wf5_outline_panel_filter_figs_tables_and_context_menu() {
        use egui_kittest::kittest::Queryable;

        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        let main_tex = "\
\\documentclass{article}
\\begin{document}
\\section{Intro}
\\label{sec:intro}
\\subsection{Details}
\\begin{figure}
  \\caption{Plot overview}
  \\label{fig:plot}
\\end{figure}
\\section{Conclusion}
\\end{document}
";
        std::fs::write(proj.join("main.tex"), main_tex).unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = eframe::egui::Context::default();
        let backend = crate::backend::Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, true);
        let mut ed = crate::editor::view::Editor::new(main_tex, true);
        ed.path = "main.tex".into();
        ws.tabs.editors.insert("main.tex".into(), ed);
        ws.tabs.active = Some("main.tex".into());
        ws.analysis.headings = vec![
            lemmata_project::Heading {
                level: 2,
                title: "Intro".into(),
                file: "main.tex".into(),
                line: 3,
                words: 12,
            },
            lemmata_project::Heading {
                level: 3,
                title: "Details".into(),
                file: "main.tex".into(),
                line: 5,
                words: 8,
            },
            lemmata_project::Heading {
                level: 2,
                title: "Conclusion".into(),
                file: "main.tex".into(),
                line: 10,
                words: 5,
            },
        ];

        let mut h = crate::testing::cpu_harness_state(
            [260.0, 500.0],
            crate::theme::LIGHT,
            |ui, (ws, backend): &mut (super::Workspace, crate::backend::Backend)| {
                super::outline_panel(ui, &crate::theme::LIGHT, ws, backend);
            },
            (ws, backend),
        );
        h.run_steps(2);
        assert!(h.query_by_label("Intro").is_some());
        assert!(h.query_by_label("Conclusion").is_some());
        assert!(h.query_by_label_contains("Plot overview").is_none());

        // Toggle Figs/Tables on -> figure caption appears in outline.
        h.get_by_label("Figs/Tables").click();
        h.run_steps(2);
        assert!(h.query_by_label_contains("Fig: Plot overview").is_some());

        // Toggle Filter outline -> type "Details" -> preserves ancestor "Intro", hides "Conclusion".
        h.get_by_label("Filter outline").click();
        h.run_steps(2);
        h.get_by_label("Filter outline headings")
            .type_text("Details");
        h.run_steps(2);
        assert!(h.query_by_label("Intro").is_some());
        assert!(h.query_by_label("Details").is_some());
        assert!(h.query_by_label("Conclusion").is_none());

        // Right-click "Intro" -> context menu offers Jump to source, Show in PDF, Copy \ref{sec:intro}.
        h.get_by_label("Intro").click_secondary();
        h.run_steps(3);
        assert!(h.query_by_label("Jump to source").is_some());
        assert!(h.query_by_label("Show in PDF").is_some());
        assert!(h.query_by_label("Copy \\ref{sec:intro}").is_some());
    }

    #[test]
    fn contract7_exception_prioritized_four_tier_status_bar_widths_and_focus_mode() {
        use egui_kittest::kittest::Queryable;

        let make_ws = |tmp: &crate::testing::TempDir| {
            let proj = tmp.path().join("thesis");
            std::fs::create_dir_all(&proj).unwrap();
            let main_tex = "\
\\documentclass{book}
\\begin{document}
\\include{ch1}
\\include{ch2}
\\section{A Very Long Methodology Section Title That Must Truncate Cleanly}
Body words here.
\\end{document}
";
            std::fs::write(proj.join("main.tex"), main_tex).unwrap();
            std::fs::write(proj.join("ch1.tex"), "Ch1\n").unwrap();
            std::fs::write(proj.join("ch2.tex"), "Ch2\n").unwrap();
            let dirs = crate::store::Dirs {
                config: tmp.path().join("config"),
                data: tmp.path().join("data"),
                cache: tmp.path().join("cache"),
            };
            let ctx = eframe::egui::Context::default();
            let backend = crate::backend::Backend::new(ctx, &dirs);
            let project = backend.next_project();
            let analysis = backend
                .shell
                .open_project(project, proj.to_string_lossy().into_owned(), true)
                .unwrap();
            let mut ws = super::Workspace::open(analysis, &dirs, &backend, true, project, false);
            let mut ed = crate::editor::view::Editor::new(main_tex, true);
            ed.path = "main.tex".into();
            ws.tabs.editors.insert("main.tex".into(), ed);
            ws.tabs.active = Some("main.tex".into());
            ws.cursor = ("main.tex".into(), 6);
            ws.cursor_col = 3;
            ws.analysis.total_words = 1234;
            ws.analysis.headings = vec![lemmata_project::Heading {
                level: 2,
                title: "A Very Long Methodology Section Title That Must Truncate Cleanly".into(),
                file: "main.tex".into(),
                line: 5,
                words: 1234,
            }];
            // Enable ALL 4 Tier 1 active exceptions simultaneously!
            ws.trusted = false;
            ws.info.config.draft = true;
            ws.info.config.include_only = vec!["ch1".into()];
            ws.build.diagnostics = vec![lemmata_log::Diagnostic {
                severity: lemmata_log::Severity::Error,
                file: Some("main.tex".into()),
                line: Some(5),
                message: "Undefined control sequence".into(),
                secondary: false,
                kind: lemmata_log::Kind::Other,
                hint: None,
                fix: None,
            }];
            let settings = crate::store::Settings {
                spell_default: "en_US".into(),
                ..Default::default()
            };
            (ws, backend, settings)
        };

        let render_at = |width: f32, focus_mode: bool, with_exceptions: bool| {
            let tmp = crate::testing::tempdir().unwrap();
            let (mut ws, backend, settings) = make_ws(&tmp);
            ws.focus_mode = focus_mode;
            if !with_exceptions {
                ws.trusted = true;
                ws.info.config.draft = false;
                ws.info.config.include_only.clear();
                ws.build.diagnostics.clear();
            }
            let mut h = crate::testing::cpu_harness_state(
                [width, 32.0],
                crate::theme::LIGHT,
                |ui,
                 (ws, backend, settings): &mut (
                    super::Workspace,
                    crate::backend::Backend,
                    crate::store::Settings,
                )| {
                    super::status_bar(ui, &crate::theme::LIGHT, ws, settings, backend);
                },
                (ws, backend, settings),
            );
            h.run_steps(2);
            (tmp, h)
        };

        // 1. Narrow `320 px` (< 340 px): ALL Tier 1 active exceptions survive; Tier 3 & Tier 4 hidden.
        let (_t1, h320) = render_at(320.0, false, true);
        assert!(h320.query_by_label("Show problems").is_some());
        assert!(
            h320.query_by_label("Restricted project: click to manage trust")
                .is_some()
        );
        assert!(h320.query_by_label("1/2 chapters").is_some());
        assert!(
            h320.query_by_label("Figures are drawn as boxes. Click to build normally again.")
                .is_some()
        );
        assert!(
            h320.query_by_label("Compiler: change it in Project settings")
                .is_none()
        );
        assert!(
            h320.query_by_label_contains("Current section:").is_none(),
            "breadcrumb must be hidden at 320 px outside Focus Mode"
        );

        // 2. Medium `520 px` (< 580 px, normal mode): Tier 2/4 visible, Tier 3 breadcrumb still hidden.
        let (_t2, h520) = render_at(520.0, false, false);
        assert!(
            h520.query_by_label("Compiler: change it in Project settings")
                .is_some()
        );
        assert!(
            h520.query_by_label("Spell-check language: change it in Project settings")
                .is_some()
        );
        assert!(
            h520.query_by_label_contains("Current section:").is_none(),
            "breadcrumb must stay hidden below 580 px outside Focus Mode"
        );

        // 3. Wide `640 px` (>= 580 px): Tier 3 clickable heading breadcrumb appears and is <= 160 px.
        let (_t3, mut h640) = render_at(640.0, false, false);
        let crumb = h640.get_by_label_contains("Current section:");
        let crumb_w = crumb.rect().width();
        assert!(
            crumb_w <= 160.5,
            "heading breadcrumb width must be capped at <= 160 px, got {crumb_w}"
        );
        crumb.click();
        h640.run_steps(2);
        assert_eq!(
            h640.state().0.overlays.palette.as_ref().map(|p| p.kind),
            Some(super::super::palette::Kind::Headings),
            "clicking heading breadcrumb must open Headings palette"
        );

        // 4. Focus Mode (`F11`) at `520 px` (< 580 px): Tier 3 breadcrumb appears!
        let (_t4, h_focus) = render_at(520.0, true, false);
        let fcrumb = h_focus.get_by_label_contains("Current section:");
        assert!(fcrumb.rect().width() <= 160.5);
    }

    #[test]
    fn wf5_extract_braced_arg_handles_prefix_collisions_and_starred_caption() {
        assert_eq!(
            super::extract_braced_arg("\\captionsetup{font=small}\\caption{Plot}", "\\caption"),
            Some("Plot".into())
        );
        assert_eq!(
            super::extract_braced_arg("\\caption*{Starred}", "\\caption"),
            Some("Starred".into())
        );
        assert_eq!(
            super::extract_braced_arg("\\caption*[Short]{Starred opt}", "\\caption"),
            Some("Starred opt".into())
        );
        assert_eq!(
            super::extract_braced_arg("\\labelformat{figure}{Fig.~#1}\\label{fig:1}", "\\label"),
            Some("fig:1".into())
        );

        let tex = "\
\\begin{figure}
  \\captionsetup{font=small}
  \\caption{Plot}
  \\labelformat{figure}{Fig.~#1}
  \\label{fig:1}
\\end{figure}
\\begin{figure}
  \\caption*{Starred}
\\end{figure}
";
        let scanned = super::scan_tex_floats("main.tex", tex);
        assert_eq!(scanned.len(), 2);
        assert_eq!(scanned[0].caption, "Plot");
        assert_eq!(scanned[0].label.as_deref(), Some("fig:1"));
        assert_eq!(scanned[1].caption, "Starred");
        assert_eq!(scanned[1].label, None);
    }
}
