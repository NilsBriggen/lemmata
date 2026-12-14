//! Reading and setting where a view is scrolled in document terms (page and the fraction of it),
//! so two views of different documents can be kept side by side (`pdf::compare`).

use super::*;

/// The top of the viewport as a place in the document: a 0-based page and how far down it that
/// is, as a fraction of the page's height. Negative above the first page's top, above 1 in the
/// gap below a page; both survive a round trip, so differently tall documents stay aligned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub page: usize,
    pub frac: f32,
}

/// The place `y` (content coordinates) is at, given every page's rectangle.
pub fn anchor_at(rects: &[Rect], y: f32) -> Option<Anchor> {
    if rects.is_empty() || !y.is_finite() || rects.iter().any(|r| !r.is_finite()) {
        return None;
    }
    // Two pages of a spread share a row: the first of the row is the anchor.
    let page = rects.iter().rposition(|r| r.top() <= y).map_or(0, |last| {
        let top = rects[last].top();
        rects.iter().position(|r| r.top() == top).unwrap_or(last)
    });
    let r = rects[page];
    Some(Anchor {
        page,
        frac: (y - r.top()) / r.height().max(1.0),
    })
}

/// The content `y` of a place: the inverse of [`anchor_at`] for the same layout. A page past the
/// end is the last page, so a shorter document follows a longer one to its end.
pub fn offset_of(rects: &[Rect], a: Anchor) -> Option<f32> {
    if rects.is_empty() || !a.frac.is_finite() || rects.iter().any(|r| !r.is_finite()) {
        return None;
    }
    let r = rects[a.page.min(rects.len() - 1)];
    Some((r.top() + a.frac * r.height().max(1.0)).max(0.0))
}

impl PdfView {
    /// Where the viewport's top is in the document, once the pages are laid out.
    pub fn viewport_anchor(&self) -> Option<Anchor> {
        anchor_at(&self.rects, self.scroll_y)
    }

    /// Scrolls (on the next frame, without animation) so the top of the viewport is at `a`.
    pub fn scroll_to_anchor(&mut self, a: Anchor) {
        if let Some(y) = offset_of(&self.rects, a) {
            self.smooth_scroll = None;
            self.jump = Some(Jump::Offset(vec2(self.scroll_x, y)));
            self.ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(heights: &[f32]) -> Vec<Rect> {
        let mut y = 20.0;
        heights
            .iter()
            .map(|h| {
                let r = Rect::from_min_size(pos2(0.0, y), vec2(100.0, *h));
                y += h + 10.0;
                r
            })
            .collect()
    }

    #[test]
    fn a_place_survives_the_round_trip() {
        let rects = column(&[100.0, 100.0, 100.0]);
        for y in [0.0, 20.0, 70.0, 125.0, 150.0, 290.0] {
            let a = anchor_at(&rects, y).unwrap();
            let back = offset_of(&rects, a).unwrap();
            assert!((back - y).abs() < 1e-3, "{y} -> {a:?} -> {back}");
        }
        assert_eq!(anchor_at(&rects, 20.0).unwrap().page, 0);
        let a = anchor_at(&rects, 190.0).unwrap();
        assert_eq!((a.page, (a.frac * 100.0).round()), (1, 60.0));
    }

    #[test]
    fn above_the_first_page_is_a_negative_fraction_of_it() {
        let rects = column(&[100.0]);
        let a = anchor_at(&rects, 0.0).unwrap();
        assert_eq!(a.page, 0);
        assert!(a.frac < 0.0);
        assert_eq!(offset_of(&rects, a), Some(0.0));
    }

    #[test]
    fn the_same_place_in_a_document_with_taller_pages_is_further_down() {
        let short = column(&[100.0, 100.0]);
        let tall = column(&[200.0, 200.0]);
        let a = anchor_at(&short, 20.0 + 110.0 + 50.0).unwrap();
        assert_eq!(a.page, 1);
        let y = offset_of(&tall, a).unwrap();
        assert!((y - (20.0 + 210.0 + 100.0)).abs() < 1e-3, "{y}");
    }

    #[test]
    fn a_shorter_document_follows_to_its_last_page() {
        let long = column(&[100.0; 5]);
        let short = column(&[100.0; 2]);
        let a = anchor_at(&long, 20.0 + 4.0 * 110.0 + 30.0).unwrap();
        assert_eq!(a.page, 4);
        let y = offset_of(&short, a).unwrap();
        assert!((y - (20.0 + 110.0 + 30.0)).abs() < 1e-3);
    }

    #[test]
    fn a_spread_row_anchors_on_its_first_page() {
        let rects = vec![
            Rect::from_min_size(pos2(0.0, 20.0), vec2(50.0, 100.0)),
            Rect::from_min_size(pos2(60.0, 20.0), vec2(50.0, 100.0)),
            Rect::from_min_size(pos2(0.0, 130.0), vec2(50.0, 100.0)),
            Rect::from_min_size(pos2(60.0, 130.0), vec2(50.0, 100.0)),
        ];
        assert_eq!(anchor_at(&rects, 50.0).unwrap().page, 0);
        assert_eq!(anchor_at(&rects, 140.0).unwrap().page, 2);
    }

    #[test]
    fn an_unlaid_out_document_has_no_place() {
        assert_eq!(anchor_at(&[], 10.0), None);
        assert_eq!(anchor_at(&[Rect::NOTHING], 10.0), None);
        assert_eq!(
            offset_of(&[Rect::NOTHING], Anchor { page: 0, frac: 0.0 }),
            None
        );
        let rects = column(&[100.0]);
        assert_eq!(anchor_at(&rects, f32::NAN), None);
        assert_eq!(
            offset_of(
                &rects,
                Anchor {
                    page: 0,
                    frac: f32::NAN
                }
            ),
            None
        );
    }

    #[test]
    fn a_view_scrolls_to_a_place_on_its_next_frame() {
        let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("sync"));
        view.rects = column(&[100.0, 100.0]);
        view.scroll_y = 0.0;
        assert_eq!(view.viewport_anchor().unwrap().page, 0);
        view.scroll_to_anchor(Anchor { page: 1, frac: 0.5 });
        match view.jump {
            Some(Jump::Offset(o)) => assert!((o.y - (130.0 + 50.0)).abs() < 1e-3, "{o:?}"),
            _ => panic!("expected an exact offset"),
        }
    }
}
