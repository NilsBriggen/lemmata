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

/// Amplitude of a wavy underline, and its half-thickness.
const WAVE: f32 = 1.2;

/// Appends the quad of one 1 px-thick segment to the batched mesh.
fn wavy_segment(mesh: &mut egui::epaint::Mesh, a: Pos2, b: Pos2, color: Color32) {
    let d = b - a;
    let len = d.length();
    if len <= f32::EPSILON {
        return;
    }
    // Square caps: neighbouring segments of the zigzag overlap at the bends.
    let along = d / len * 0.5;
    let across = vec2(-d.y, d.x) / len * 0.5;
    let (a, b) = (a - along, b + along);
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(a + across, color);
    mesh.colored_vertex(a - across, color);
    mesh.colored_vertex(b - across, color);
    mesh.colored_vertex(b + across, color);
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
}

/// A wavy line from x0 to x1 around y, like `text-decoration-style: wavy`.
///
/// Every squiggle of a pass is appended to ONE mesh shape per painter layer (`E-25`), so the
/// only allocation left is that mesh's own growth, not a point vector per underline.
pub(super) fn wavy(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    let ctx = painter.ctx();
    let pass = ctx.cumulative_pass_nr();
    let id = egui::Id::unique(("editor-wavy-mesh", painter.layer_id()));
    let idx = match ctx.data(|d| d.get_temp::<(u64, egui::layers::ShapeIdx)>(id)) {
        Some((p, idx)) if p == pass => idx,
        _ => {
            let idx = painter.add(egui::Shape::Mesh(Arc::new(egui::epaint::Mesh::default())));
            ctx.data_mut(|d| d.insert_temp(id, (pass, idx)));
            idx
        }
    };
    ctx.graphics_mut(|g| {
        let Some(list) = g.get_mut(painter.layer_id()) else {
            return;
        };
        list.mutate_shape(idx, |cs| {
            let egui::Shape::Mesh(shared) = &mut cs.shape else {
                return;
            };
            let Some(mesh) = Arc::get_mut(shared) else {
                return;
            };
            let mut x = x0;
            let mut up = true;
            let mut prev = pos2(x, if up { y - WAVE } else { y + WAVE });
            x += 2.0;
            up = !up;
            while x <= x1 {
                let next = pos2(x, if up { y - WAVE } else { y + WAVE });
                wavy_segment(mesh, prev, next, color);
                prev = next;
                x += 2.0;
                up = !up;
            }
        });
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Every squiggle of a pass goes into one mesh shape (no point vector per underline), and
    /// the next pass starts a fresh one (`E-25`).
    #[test]
    fn wavy_underlines_share_one_mesh_per_pass() {
        let ctx = egui::Context::default();
        let layer = egui::LayerId::background();
        let shapes = |ctx: &egui::Context| -> Vec<egui::Shape> {
            ctx.graphics(|g| {
                g.get(layer)
                    .map(|l| l.all_entries().map(|c| c.shape.clone()).collect())
                    .unwrap_or_default()
            })
        };
        ctx.begin_pass(egui::RawInput::default());
        let painter = egui::Painter::new(ctx.clone(), layer, Rect::EVERYTHING);
        wavy(&painter, 0.0, 10.0, 5.0, Color32::RED);
        wavy(&painter, 20.0, 34.0, 5.0, Color32::BLUE);
        let drawn = shapes(&ctx);
        assert_eq!(drawn.len(), 1, "one shape for both squiggles");
        let egui::Shape::Mesh(mesh) = &drawn[0] else {
            panic!("the squiggles are a mesh, not a path: {drawn:?}");
        };
        // 11 px is 5 segments, 34 px is 7: 4 vertices and 6 indices each.
        assert_eq!(mesh.vertices.len(), 4 * 12);
        assert_eq!(mesh.indices.len(), 6 * 12);
        assert!(mesh.is_valid());
        let mut out = ctx.end_pass();
        out.textures_delta.clear();

        // A later pass paints into a new shape.
        ctx.begin_pass(egui::RawInput::default());
        let painter = egui::Painter::new(ctx.clone(), layer, Rect::EVERYTHING);
        wavy(&painter, 0.0, 10.0, 5.0, Color32::RED);
        assert_eq!(shapes(&ctx).len(), 1);
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
    }
}
