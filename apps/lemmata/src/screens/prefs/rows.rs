use super::Scope;
use crate::theme::{self, Palette};
use crate::widgets::{self};
use eframe::egui::{
    self, CornerRadius, FontId, Margin, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};

/// `.setting`: left title + description, right-aligned control (stacks on narrow widths), with a
/// subtle bottom hairline unless `last` is true.
pub(super) fn setting_row<R>(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    desc: Option<&str>,
    last: bool,
    control: impl FnOnce(&mut Ui) -> R,
) -> R {
    let w = ui.available_width();
    let stack = w < 460.0;
    let out = egui::Frame::new()
        .inner_margin(Margin::symmetric(0, 9))
        .show(ui, |ui| {
            ui.set_width(w);
            if stack {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(title)
                        .font(FontId::new(13.5, theme::font::sans_500()))
                        .color(p.ink),
                );
                if let Some(d) = desc {
                    ui.add(egui::Label::new(RichText::new(d).size(12.5).color(p.muted)).wrap());
                }
                ui.horizontal(|ui| control(ui)).inner
            } else {
                let ctl_w = (w * 0.39).clamp(190.0, 250.0);
                let label_w = (w - ctl_w - 20.0).max(140.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 20.0;
                    ui.allocate_ui_with_layout(
                        vec2(label_w, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(label_w);
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(
                                RichText::new(title)
                                    .font(FontId::new(13.5, theme::font::sans_500()))
                                    .color(p.ink),
                            );
                            if let Some(d) = desc {
                                ui.add(
                                    egui::Label::new(RichText::new(d).size(12.5).color(p.muted))
                                        .wrap(),
                                );
                            }
                        },
                    );
                    ui.allocate_ui_with_layout(
                        vec2(ctl_w, 32.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| control(ui),
                    )
                    .inner
                })
                .inner
            }
        })
        .inner;
    if !last {
        let y = ui.cursor().top();
        ui.painter()
            .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, p.border));
    }
    out
}

pub(super) fn setting_switch(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    desc: Option<&str>,
    value: &mut bool,
    a11y_label: &str,
    last: bool,
) -> bool {
    setting_row(ui, p, title, desc, last, |ui| {
        widgets::switch(ui, p, value, a11y_label).clicked()
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn setting_select(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    desc: Option<&str>,
    a11y_label: &str,
    value: &mut String,
    options: &[(&str, &str)],
    last: bool,
) -> bool {
    setting_row(ui, p, title, desc, last, |ui| {
        ui.allocate_ui(vec2(ui.available_width(), 32.0), |ui| {
            widgets::select(ui, p, a11y_label, value, options)
        })
        .inner
    })
}

/// Equal-width two-option scope switcher (`Lemmata` | `<project>`) matching `.scope`.
pub(super) fn scope_switch(
    ui: &mut Ui,
    p: &Palette,
    project_name: &str,
    scope: Scope,
) -> Option<Scope> {
    let w = ui.available_width();
    let (track, _) = ui.allocate_exact_size(vec2(w, 32.0), Sense::hover());
    let painter = ui.painter().clone();
    painter.rect_filled(track, CornerRadius::same(9), p.surface_3);
    let btn_w = ((w - 8.0) / 2.0).max(40.0);
    let mut picked = None;
    for (i, (sc, text)) in [(Scope::App, "All projects"), (Scope::Project, project_name)]
        .into_iter()
        .enumerate()
    {
        let rect = Rect::from_min_size(
            pos2(
                track.left() + 3.0 + i as f32 * (btn_w + 2.0),
                track.top() + 3.0,
            ),
            vec2(btn_w, 26.0),
        );
        let on = scope == sc;
        let r = ui.interact(rect, ui.scope_id().with(("scope", i)), Sense::click());
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, text));
        let hovered = r.hovered();
        if on {
            painter.add(p.shadow_card.as_shape(rect, CornerRadius::same(theme::R)));
            painter.rect(
                rect,
                CornerRadius::same(theme::R),
                p.surface,
                Stroke::new(1.0, p.card_hairline),
                StrokeKind::Inside,
            );
        }
        let ink = if on || hovered { p.ink } else { p.muted };
        let mut job = egui::text::LayoutJob::simple_singleline(
            text.to_owned(),
            FontId::new(12.0, theme::font::sans_500()),
            ink,
        );
        job.wrap.max_width = (rect.width() - 12.0).max(16.0);
        job.wrap.max_rows = 1;
        job.wrap.overflow_character = Some('…');
        let g = ui.fonts_mut(|f| f.layout_job(job));
        painter.galley(rect.center() - g.size() / 2.0, g, ink);
        widgets::focus_ring(ui, &r, rect, p, theme::R);
        if r.on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(text)
            .clicked()
        {
            picked = Some(sc);
        }
    }
    picked
}
