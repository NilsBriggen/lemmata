use crate::backend::Backend;
use crate::icons::{self, Icon};
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{self, ChipTone};
use crate::workspace::panels::SidePanel;
use crate::workspace::{Action, Menu, Workspace};
use eframe::egui::{self, Rect, Sense, Stroke, Ui, pos2, vec2};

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
