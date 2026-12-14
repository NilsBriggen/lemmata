use crate::backend::Backend;
use crate::icons::{self, Icon};
use crate::paths::{FileKey, FolderKey};
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, Size};
use crate::workspace::panels::SidePanel;
use crate::workspace::{Menu, Tone, Workspace, tree};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2,
    vec2,
};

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
    let rest = crate::workspace::panels::side_head(ui, p, "Files", |ui| {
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

pub(super) fn kind_icon(k: tree::Kind, p: &Palette) -> (Icon, Color32) {
    match k {
        tree::Kind::Tex => (icons::FILE_TEXT, p.accent_text),
        tree::Kind::Bib => (icons::BOOK_OPEN, p.atom),
        tree::Kind::Image => (icons::FILE_IMAGE, p.ok),
        tree::Kind::Code => (icons::BRACES, p.muted),
        tree::Kind::Config => (icons::SETTINGS, p.muted),
        tree::Kind::File => (icons::FILE, p.muted),
    }
}

pub(super) fn tree_rows(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    settings: &Settings,
    backend: &Backend,
) {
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
            ws.tree_drag = Some(crate::workspace::files::TreeDrag {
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
pub(super) fn tree_drops(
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
            .filter(|f| crate::workspace::files::can_move(&d.paths, f.clone()));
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
