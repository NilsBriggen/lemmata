use super::*;

// ── Small Lemmata-themed presenter helpers ───────────────────────────────────

pub(super) fn sep_v(ui: &mut Ui, pal: &Palette, h: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(6.0, h), Sense::hover());
    ui.painter()
        .vline(r.center().x, r.y_range(), Stroke::new(1.0, pal.border));
}

pub(super) fn live_status_chip(ui: &mut Ui, pal: &Palette, text: &str) {
    let g = ui.painter().layout_no_wrap(
        text.to_owned(),
        FontId::new(12.0, theme::font::sans_600()),
        pal.ok,
    );
    let width = 10.0 + 6.5 + 6.0 + g.size().x + 10.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), pal.ok_soft);
        ui.painter()
            .circle_filled(pos2(rect.left() + 13.0, rect.center().y), 3.25, pal.ok);
        ui.painter().galley(
            pos2(rect.left() + 22.5, rect.center().y - g.size().y * 0.5),
            g,
            pal.ok,
        );
    }
}

pub(super) fn slide_counter_pill(
    ui: &mut Ui,
    pal: &Palette,
    text: &str,
    disabled: bool,
) -> egui::Response {
    let g = ui.painter().layout_no_wrap(
        text.to_owned(),
        FontId::new(13.0, theme::font::mono_500()),
        pal.ink,
    );
    let width = (g.size().x + 22.0).max(58.0);
    let sense = if disabled {
        Sense::hover()
    } else {
        Sense::click()
    };
    let (rect, r) = ui.allocate_exact_size(vec2(width, 26.0), sense);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !disabled, text));
    if ui.is_rect_visible(rect) {
        let fill = if r.hovered() && !disabled {
            pal.surface_3
        } else {
            pal.surface_2
        };
        let stroke = if r.hovered() && !disabled {
            pal.border_strong
        } else {
            pal.border
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(theme::R_MD),
            fill,
            Stroke::new(1.0, stroke),
            StrokeKind::Inside,
        );
        ui.painter().galley(
            rect.center() - g.size() * 0.5,
            g,
            if disabled { pal.muted } else { pal.ink },
        );
        widgets::focus_ring(ui, &r, rect, pal, theme::R_MD);
    }
    if disabled {
        r
    } else {
        r.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}

pub(super) fn end_presentation_btn(ui: &mut Ui, pal: &Palette, compact: bool) -> egui::Response {
    let visible = if compact { "End" } else { "End presentation" };
    let g = ui.painter().layout_no_wrap(
        visible.to_owned(),
        FontId::new(13.0, theme::font::sans_500()),
        pal.error,
    );
    let (rect, r) = ui.allocate_exact_size(vec2(g.size().x + 22.0, 30.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "End presentation"));
    if ui.is_rect_visible(rect) {
        let fill = if r.hovered() {
            pal.error_soft.lerp_to_gamma(pal.error, 0.12)
        } else {
            pal.error_soft
        };
        let border = pal.error.gamma_multiply(if pal.dark { 0.45 } else { 0.28 });
        ui.painter().rect(
            rect,
            CornerRadius::same(theme::R_MD),
            fill,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        ui.painter()
            .galley(rect.center() - g.size() * 0.5, g, pal.error);
        widgets::focus_ring(ui, &r, rect, pal, theme::R_MD);
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}
