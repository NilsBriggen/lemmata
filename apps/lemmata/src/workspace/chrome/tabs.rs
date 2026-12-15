use crate::backend::Backend;
use crate::icons::{self};
use crate::paths::FileKey;
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::workspace::{Menu, Workspace, tree};
use eframe::egui::{self, CornerRadius, FontId, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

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
            if counts.get(base).copied().unwrap_or(0) > 1
                && !crate::workspace::files::parent_of(t).is_empty()
            {
                format!(
                    "{}/{base}",
                    tree::base_name(crate::workspace::files::parent_of(t))
                )
            } else {
                base.to_owned()
            }
        })
        .collect()
}

// ── Tabs ───────────────────────────────────────────────────────────────────
/// The tab strip's labels and laid-out galleys, kept while the tab list, the active tab and the
/// label colours stay the same (SH-12).
#[derive(Clone)]
pub(super) struct TabStrip {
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

/// Tabs to the right of `path`, or empty if `path` is missing or last (BUG-021).
pub(super) fn tabs_to_the_right<'a>(tabs: &'a [FileKey], path: &str) -> &'a [FileKey] {
    tabs.iter()
        .position(|t| t == path)
        .and_then(|i| i.checked_add(1))
        .and_then(|next| tabs.get(next..))
        .unwrap_or_default()
}
