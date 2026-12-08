//! Painting helpers: bucketing marks by line, squiggles, lint markers and problem text.

use super::*;

/// Marks bucketed by the lines they touch, so painting a line doesn't scan every mark (`E-24`).
/// Values are indices into the source list; spans too long to bucket are returned separately
/// and checked on every line.
pub(super) fn bucket_spans(
    doc: &Doc,
    spans: impl Iterator<Item = (usize, usize)>,
) -> (HashMap<usize, Vec<usize>>, Vec<usize>) {
    let mut by_line: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut long = Vec::new();
    for (i, (from, to)) in spans.enumerate() {
        let a = doc.line_of(from.min(doc.len()));
        let b = doc.line_of(to.min(doc.len()));
        if b.saturating_sub(a) <= 64 {
            for n in a..=b {
                by_line.entry(n).or_default().push(i);
            }
        } else {
            long.push(i);
        }
    }
    (by_line, long)
}

/// The indices bucketed for line `n`, then the long spans.
pub(super) fn marks_on<'a>(
    by_line: &'a HashMap<usize, Vec<usize>>,
    long: &'a [usize],
    n: usize,
) -> impl Iterator<Item = usize> + 'a {
    by_line
        .get(&n)
        .map_or(&[][..], |v| v)
        .iter()
        .chain(long)
        .copied()
}

pub(super) fn severity_color(s: Severity, p: &Palette) -> Color32 {
    match s {
        Severity::Error => p.error,
        Severity::Warning => p.warn,
        Severity::Info => Color32::from_gray(0x99),
    }
}

/// A wavy line from x0 to x1 around y, like `text-decoration-style: wavy`.
pub(super) fn wavy(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    // The point list is owned by `Shape::line`, so it can't be reused; allocating it once at
    // its exact size avoids the growth reallocations (`E-25`).
    let steps = (((x1 - x0) / 2.0).floor() as usize).saturating_add(1);
    let mut pts = Vec::with_capacity(steps);
    let mut x = x0;
    let mut up = true;
    while x <= x1 {
        pts.push(pos2(x, if up { y - 1.2 } else { y + 1.2 }));
        x += 2.0;
        up = !up;
    }
    painter.add(egui::Shape::line(pts, Stroke::new(1.0, color)));
}

/// CodeMirror's lint markers: a red circle, a yellow triangle, a blue square.
pub(super) fn lint_marker(painter: &egui::Painter, r: Rect, s: Severity) {
    let k = r.width() / 40.0;
    let at = |x: f32, y: f32| r.min + vec2(x * k, y * k);
    let stroke = |c: u32| {
        Stroke::new(
            6.0 * k,
            Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8),
        )
    };
    let fill = |c: u32| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    match s {
        Severity::Error => {
            painter.circle(r.center(), 15.0 * k, fill(0xff8877), stroke(0xff4433));
        }
        Severity::Warning => {
            painter.add(egui::Shape::convex_polygon(
                vec![at(20.0, 6.0), at(37.0, 35.0), at(3.0, 35.0)],
                fill(0xffee88),
                stroke(0xffdd77),
            ));
        }
        Severity::Info => {
            painter.add(egui::Shape::convex_polygon(
                vec![at(5.0, 5.0), at(35.0, 5.0), at(35.0, 35.0), at(5.0, 35.0)],
                fill(0xaaaaff),
                stroke(0x7777ee),
            ));
        }
    }
}

/// texlab's hover note (`.cm-lsp-hover-tooltip`) as plain text.
pub(super) fn problem_tooltip_text(ui: &Ui, p: &Palette, at: Pos2, text: &str) {
    egui::Area::new(egui::Id::unique("lsp-hover"))
        .order(egui::Order::Tooltip)
        .fixed_pos(at)
        .constrain_to(ui.ctx().content_rect().shrink(4.0))
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(8)
                .shadow(p.shadow)
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.label(
                        egui::RichText::new(text.replace("```latex", "").replace("```", ""))
                            .color(p.ink),
                    );
                });
        });
}
