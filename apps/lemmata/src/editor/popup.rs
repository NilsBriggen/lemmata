//! The completion list (CodeMirror's `.cm-tooltip-autocomplete` with Editor.svelte's theme): a
//! type icon, the label with the typed letters underlined, a rendered maths glyph, the detail in
//! italics, and an info panel beside the list for the selected item.

use super::complete::{Item, Kind};
use crate::theme::{self, Palette};
use eframe::egui::{
    self, Align2, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Ui, pos2, text::LayoutJob, vec2,
};

/// An open completion list.
pub struct Completion {
    pub items: Vec<(Item, Vec<usize>)>,
    pub selected: usize,
    pub explicit: bool,
    /// What it was computed for: document version, cursor, lookups generation.
    pub key: (u64, usize, u64),
    /// The first row shown.
    pub top: usize,
    /// Wheel pixels not yet worth a whole row: smooth and touchpad scrolling come a few at a time.
    pub scrolled: f32,
    /// Where the list was drawn last frame.
    pub rect: Rect,
}

const ROWS: usize = 6;

/// Estimated height of the documentation footer for `it`. The footer is laid out later in the
/// same `Area`, so its exact height is unknown when the popup decides to open below or above the
/// line; overestimating keeps it on screen (`E-33`). Only free-form documentation text can grow
/// unboundedly; a rendered maths preview has a small fixed height.
fn footer_estimate(it: &Item) -> f32 {
    if let Some(info) = &it.info {
        // ~36 chars per line at the footer width; explicit line breaks count too.
        let lines: usize = info.lines().map(|l| (l.chars().count() / 36).max(1)).sum();
        (lines as f32 * 16.0 + 16.0).max(42.0)
    } else {
        42.0
    }
}

impl Completion {
    pub fn step(&mut self, by: isize) {
        let n = self.items.len() as isize;
        if n == 0 {
            return;
        }
        // CodeMirror wraps around at the ends for single steps, stops for pages.
        let next = self.selected as isize + by;
        self.selected = if by.abs() == 1 {
            next.rem_euclid(n)
        } else {
            next.clamp(0, n - 1)
        } as usize;
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + ROWS {
            self.top = self.selected + 1 - ROWS;
        }
    }
}

/// 18×18 rounded kind badge matching Screen 6 (`.comp-item .k`).
fn kind_badge(ui: &Ui, p: &Palette, rect: Rect, item: &Item) {
    let (bg, fg, glyph) = match item.kind {
        Kind::Function => (p.surface_3, p.muted, "\\"),
        Kind::Class => (p.ok_soft, p.ok, "{}"),
        Kind::Constant => (p.warn_soft, p.warn, "#"),
        Kind::Keyword => (p.accent_soft, p.accent_text, "Σ"),
        Kind::Namespace => (p.surface_3, p.muted, "[]"),
        Kind::Text => {
            if matches!(item.apply, super::complete::Apply::Text(_)) {
                (p.accent_soft, p.accent_text, "@")
            } else {
                (p.surface_3, p.muted, "ab")
            }
        }
        Kind::File => (p.surface_3, p.muted, "/"),
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(theme::R_SM), bg);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        FontId::new(10.0, theme::font::sans_600()),
        fg,
    );
}

/// Builds a `LayoutJob` for a completion label, coalescing contiguous matched/unmatched
/// character runs into `&label[byte_start..byte_end]` slices instead of per-char `String`s (`BUG-111`).
fn build_label_job(
    label: &str,
    hits: &[usize],
    mono: &FontId,
    mono_bold: &FontId,
    base_ink: egui::Color32,
    accent: egui::Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = |matched: bool| egui::TextFormat {
        font_id: if matched {
            mono_bold.clone()
        } else {
            mono.clone()
        },
        color: if matched { accent } else { base_ink },
        ..Default::default()
    };
    let mut run_start = 0usize;
    let mut run_matched: Option<bool> = None;
    for (ci, (byte_idx, _)) in label.char_indices().enumerate() {
        let matched = hits.contains(&ci);
        match run_matched {
            Some(prev) if prev == matched => {}
            Some(prev) => {
                job.append(&label[run_start..byte_idx], 0.0, fmt(prev));
                run_start = byte_idx;
                run_matched = Some(matched);
            }
            None => {
                run_start = byte_idx;
                run_matched = Some(matched);
            }
        }
    }
    if run_start < label.len() {
        job.append(&label[run_start..], 0.0, fmt(run_matched.unwrap_or(false)));
    }
    job
}

/// What the user did with the list this frame.
pub enum Picked {
    None,
    Item(usize),
}

/// Draws the list under `anchor` (the start of the completed word on its line, `line_h` tall);
/// `glyph` renders an item's maths preview, `info` renders the documentation footer or side card.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ctx: &egui::Context,
    p: &Palette,
    font: &FontId,
    anchor: Pos2,
    line_h: f32,
    c: &mut Completion,
    glyph: &mut dyn FnMut(&Ui, &str, Pos2, f32) -> f32,
    info: &mut dyn FnMut(&mut Ui, &Item),
) -> Picked {
    let mut picked = Picked::None;
    let size = font.size;
    let row_h = (size * 1.2 + 12.0).round().max(28.0);
    let rows = c.items.len().min(ROWS);
    c.top = c.top.min(c.items.len().saturating_sub(rows));
    if !c.items.is_empty() {
        c.selected = c.selected.min(c.items.len() - 1);
    }
    let screen = ctx.content_rect();
    let list_pad = 4.0;
    let list_h = rows as f32 * row_h + list_pad * 2.0 + 2.0;
    let has_info = c
        .items
        .get(c.selected)
        .is_some_and(|(it, _)| it.info.is_some() || it.preview.is_some());
    let est_h = list_h
        + if has_info {
            c.items
                .get(c.selected)
                .map_or(42.0, |(it, _)| footer_estimate(it))
        } else {
            0.0
        };
    // Below the line, or above it anchored at LEFT_BOTTOM so tall info footers never cover the line (`BUG-110`).
    let below = anchor.y + line_h + 4.0 + est_h <= screen.bottom();
    let (pivot, pos) = if below {
        (
            Align2::LEFT_TOP,
            pos2(anchor.x - 4.0, anchor.y + line_h + 4.0),
        )
    } else {
        (Align2::LEFT_BOTTOM, pos2(anchor.x - 4.0, anchor.y - 4.0))
    };
    let mono = FontId::monospace(size);
    let mono_bold = FontId::new(size, theme::font::mono_500());
    let det_font = FontId::proportional(12.0);
    let selected_item = c.items.get(c.selected).map(|(it, _)| it.clone());
    let area = egui::Area::new(egui::Id::unique("completion"))
        .order(egui::Order::Tooltip)
        .pivot(pivot)
        .fixed_pos(pos)
        .constrain_to(screen.shrink(4.0))
        .show(ctx, |ui| {
            // Lay out each visible row once and reuse the galleys for both width and painting (`BUG-111`).
            let visible = c.top..(c.top + rows).min(c.items.len());
            let mut laid_out = Vec::with_capacity(visible.len());
            let max_w = (screen.width() - 12.0).clamp(180.0, 480.0);
            let mut width = 280.0f32.min(max_w);
            for i in visible {
                let (it, hits) = &c.items[i];
                let selected = i == c.selected;
                let base_ink = if selected { p.ink } else { p.ink_2 };
                let label = it.display.as_deref().unwrap_or(it.label.as_ref());
                let job = build_label_job(label, hits, &mono, &mono_bold, base_ink, p.accent_text);
                let label_g = ui.fonts_mut(|f| f.layout_job(job));
                let detail_g = it.detail.as_deref().map(|d| {
                    ui.fonts_mut(|f| f.layout_no_wrap(d.into(), det_font.clone(), p.faint))
                });
                let w = label_g.size().x;
                let d = detail_g.as_ref().map_or(0.0, |dg| dg.size().x + 16.0);
                let g = if it.preview.is_some() { 48.0 } else { 0.0 };
                width = width.max(48.0 + w + g + d);
                laid_out.push((i, label_g, detail_g));
            }
            width = width.min(max_w);
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(theme::R_LG)
                .shadow(p.shadow)
                .show(ui, |ui| {
                    ui.set_width(width - 2.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let (rect, list) = ui.allocate_exact_size(
                        vec2(width - 2.0, rows as f32 * row_h + list_pad * 2.0),
                        Sense::hover(),
                    );
                    list.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::ListBox, true, "Suggestions")
                    });
                    let clip = rect;
                    for (k, (i, g, detail_g)) in laid_out.into_iter().enumerate() {
                        let (it, _) = &c.items[i];
                        let r = Rect::from_min_size(
                            pos2(
                                rect.left() + list_pad,
                                rect.top() + list_pad + k as f32 * row_h,
                            ),
                            vec2(rect.width() - list_pad * 2.0, row_h),
                        );
                        let resp =
                            ui.interact(r, egui::Id::unique(("completion-row", i)), Sense::click());
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::ListBoxOption,
                                true,
                                it.display.as_deref().unwrap_or(it.label.as_ref()),
                            )
                        });
                        let selected = i == c.selected;
                        if selected {
                            ui.painter().with_clip_rect(clip).rect_filled(
                                r,
                                CornerRadius::same(theme::R),
                                p.accent_soft,
                            );
                        }
                        if resp.clicked() {
                            picked = Picked::Item(i);
                        }
                        let mut x = r.left() + 8.0;
                        let badge_rect =
                            Rect::from_min_size(pos2(x, r.center().y - 9.0), vec2(18.0, 18.0));
                        kind_badge(ui, p, badge_rect, it);
                        x = badge_rect.right() + 8.0;
                        let base_ink = if selected { p.ink } else { p.ink_2 };
                        let gy = r.center().y - g.size().y / 2.0;
                        let gw = g.size().x;
                        let right_edge = r.right() - 8.0;
                        let det_w = detail_g
                            .as_ref()
                            .map_or(0.0, |dg| dg.size().x.min(r.width() * 0.4) + 10.0);
                        let label_clip = Rect::from_min_max(
                            pos2(x, r.top()),
                            pos2((right_edge - det_w).max(x + 20.0), r.bottom()),
                        );
                        ui.painter()
                            .with_clip_rect(label_clip)
                            .galley(pos2(x, gy), g, base_ink);
                        x += gw;
                        if let Some(tex) = &it.preview
                            && x + 10.0 < right_edge - det_w
                        {
                            x += 10.0;
                            let _ = glyph(ui, tex, pos2(x, r.center().y), size * 0.95);
                        }
                        if let Some(dg) = detail_g {
                            let dw = dg.size().x.min(r.width() * 0.4);
                            let dclip = Rect::from_min_max(
                                pos2(right_edge - dw, r.top()),
                                pos2(right_edge, r.bottom()),
                            );
                            ui.painter().with_clip_rect(dclip).galley(
                                pos2(
                                    right_edge - dg.size().x.min(dw),
                                    r.center().y - dg.size().y / 2.0,
                                ),
                                dg,
                                p.faint,
                            );
                        }
                    }
                    // Thin scrollbar when more rows exist.
                    if c.items.len() > rows {
                        let track = Rect::from_min_max(
                            pos2(rect.right() - 4.0, rect.top() + 4.0),
                            pos2(rect.right() - 1.0, rect.bottom() - 4.0),
                        );
                        let frac = rows as f32 / c.items.len() as f32;
                        let h = (track.height() * frac).max(12.0);
                        let grab = ui.interact(
                            track.with_max_x(rect.right()),
                            ui.scope_id().with("completion-bar"),
                            Sense::click_and_drag(),
                        );
                        if let Some(at) = grab.interact_pointer_pos()
                            && (grab.dragged() || grab.clicked())
                        {
                            let span = (track.height() - h).max(1.0);
                            let t = ((at.y - track.top() - h / 2.0) / span).clamp(0.0, 1.0);
                            c.top = (t * (c.items.len() - rows) as f32).round() as usize;
                        }
                        let y = track.top()
                            + (track.height() - h) * (c.top as f32 / (c.items.len() - rows) as f32);
                        ui.painter().rect_filled(
                            Rect::from_min_size(pos2(track.left(), y), vec2(3.0, h)),
                            2,
                            p.faint.gamma_multiply(0.55),
                        );
                    }
                    // Wheel scrolling.
                    if ui.rect_contains_pointer(rect) {
                        c.scrolled -= ui.input(|i| i.smooth_scroll_delta.y);
                        let steps = (c.scrolled / row_h).trunc();
                        c.scrolled -= steps * row_h;
                        let max = c.items.len().saturating_sub(rows);
                        c.top = (c.top as isize + steps as isize).clamp(0, max as isize) as usize;
                    }
                    // Integrated documentation footer for the selected item (`.comp-doc`).
                    if let Some(it) = &selected_item
                        && (it.info.is_some() || it.preview.is_some())
                    {
                        let y = ui.cursor().top();
                        ui.painter()
                            .hline(rect.x_range(), y + 0.5, Stroke::new(1.0, p.border));
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.set_width((width - 26.0).max(120.0));
                                info(ui, it);
                            });
                    }
                });
        });
    c.rect = area.response.rect;
    picked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::complete::{Apply, Item, Kind};

    #[test]
    fn bug110_above_anchor_popup_stays_above_line_with_tall_footer() {
        // When opened above the active line (`!below`), `Align2::LEFT_BOTTOM` must keep the
        // popup's bottom edge at or above `anchor.y - 4.0` even with a tall multi-line footer.
        let item = Item {
            label: "\\section".into(),
            display: None,
            detail: None,
            info: Some(
                "Line 1 of documentation\nLine 2 of documentation\nLine 3 of documentation\n\
                 Line 4 of documentation\nLine 5 of documentation\nLine 6 of documentation"
                    .into(),
            ),
            preview: None,
            kind: Kind::Function,
            boost: 0,
            apply: Apply::Text("\\section".into()),
            pkg: None,
            from: 0,
            to: 0,
        };
        let comp = Completion {
            items: vec![(item, vec![0, 1])],
            selected: 0,
            explicit: true,
            key: (0, 0, 0),
            top: 99, // also exercises defensive `c.top` clamping
            scrolled: 0.0,
            rect: Rect::NOTHING,
        };
        let anchor = pos2(40.0, 320.0);
        let p = theme::LIGHT;
        let mut h = egui_kittest::Harness::builder()
            .with_size([500.0, 360.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, c: &mut Completion| {
                    let mut no_glyph = |_: &Ui, _: &str, _: Pos2, _: f32| 0.0;
                    let mut render_info = |ui: &mut Ui, it: &Item| {
                        if let Some(txt) = &it.info {
                            ui.label(txt.as_ref());
                        }
                    };
                    show(
                        ui.ctx(),
                        &p,
                        &FontId::monospace(14.0),
                        anchor,
                        20.0,
                        c,
                        &mut no_glyph,
                        &mut render_info,
                    );
                },
                comp,
            );
        h.run_steps(3);
        let r = h.state().rect;
        assert!(r.height() > 100.0, "expected tall popup with footer: {r:?}");
        assert!(
            r.bottom() <= anchor.y - 4.0 + 1.0,
            "above-anchor popup overlapped active line: rect={r:?}, anchor={anchor:?}"
        );
        assert_eq!(h.state().top, 0);
    }

    #[test]
    fn bug111_label_job_coalesces_contiguous_runs_and_handles_utf8() {
        let mono = FontId::monospace(14.0);
        let bold = FontId::new(14.0, theme::font::mono_500());
        let ink = egui::Color32::BLACK;
        let accent = egui::Color32::BLUE;

        // Contiguous prefix match `\sec` + unmatched `tion` -> 2 sections (not 8).
        let span = |s: &egui::text::LayoutSection| s.byte_range.start.0..s.byte_range.end.0;
        let job = build_label_job("\\section", &[0, 1, 2, 3], &mono, &bold, ink, accent);
        assert_eq!(job.text, "\\section");
        assert_eq!(job.sections.len(), 2);
        assert_eq!(span(&job.sections[0]), 0..4);
        assert_eq!(job.sections[0].format.color, accent);
        assert_eq!(span(&job.sections[1]), 4..8);
        assert_eq!(job.sections[1].format.color, ink);

        // No hits -> single section.
        let plain = build_label_job("\\alpha", &[], &mono, &bold, ink, accent);
        assert_eq!(plain.sections.len(), 1);
        assert_eq!(span(&plain.sections[0]), 0..6);

        // Multi-byte UTF-8 coalesces on byte boundaries safely.
        let utf8 = build_label_job("müller2020", &[1, 2, 6, 7], &mono, &bold, ink, accent);
        assert_eq!(utf8.text, "müller2020");
        assert_eq!(utf8.sections.len(), 5);
        assert_eq!(&utf8.text[span(&utf8.sections[1])], "ül");
        assert_eq!(&utf8.text[span(&utf8.sections[3])], "20");
    }
}
