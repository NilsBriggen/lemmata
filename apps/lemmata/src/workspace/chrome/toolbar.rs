use super::status::status_link;
use crate::backend::Backend;
use crate::icons::{self};
use crate::shortcuts::{display, keys_of};
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, Size};
use crate::workspace::panels::SidePanel;
use crate::workspace::{Action, Menu, Workspace, tree};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2,
    vec2,
};
use lemmata_project::Engine;

pub(super) const ENGINES: [(Engine, &str); 4] = [
    (Engine::Pdflatex, "pdfLaTeX"),
    (Engine::Xelatex, "XeLaTeX"),
    (Engine::Lualatex, "LuaLaTeX"),
    (Engine::Tectonic, "Tectonic"),
];

pub(super) fn engine_name(e: Engine) -> &'static str {
    ENGINES
        .iter()
        .find(|(x, _)| *x == e)
        .map_or("pdfLaTeX", |(_, n)| n)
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
            ws.open_palette(crate::workspace::palette::Kind::Commands, settings);
        }
    }

    action
}
