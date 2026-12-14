//! Side-by-side PDF comparison: the current build next to an earlier one, scrolling and zooming
//! together so layout changes show up where they happen (`v4.9.0`).
//!
//! [`LockStep`] is the pure part: which of the two views the reader moved, and what the other
//! one has to do to follow. [`Compare`] draws the two views with their headings and toolbar.

use super::view::sync::Anchor;
use super::view::{Fit, PdfView, TexBudget};
use crate::icons;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, ChipTone, Kind, MenuItem, MenuResult, Size};
use eframe::egui::{self, CornerRadius, FontId, Rect, Stroke, Ui, pos2, vec2};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

/// What the lock-step needs to know about one view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewState {
    pub anchor: Option<Anchor>,
    pub fit: Fit,
}

/// What the follower has to do this frame.
#[derive(Debug, Default, PartialEq)]
pub struct SyncStep {
    pub scroll: Option<(Side, Anchor)>,
    pub fit: Option<(Side, Fit)>,
}

/// How close two places are before they count as the same: a hundredth of a page.
const SAME_PLACE: f32 = 0.01;
/// A follower that can't get to the leader's place (it ran out of pages) is asked this many
/// more times, then left: otherwise the two would fight at the end of the shorter document.
const RETRIES: u8 = 3;

fn same_anchor(a: Anchor, b: Anchor) -> bool {
    a.page == b.page && (a.frac - b.frac).abs() <= SAME_PLACE
}

fn same_fit(a: Fit, b: Fit) -> bool {
    match (a, b) {
        (Fit::Width, Fit::Width) | (Fit::Page, Fit::Page) => true,
        (Fit::Zoom(x), Fit::Zoom(y)) => (x - y).abs() < 1e-3,
        _ => false,
    }
}

fn differs(was: ViewState, now: ViewState) -> bool {
    let place = match (was.anchor, now.anchor) {
        (Some(a), Some(b)) => !same_anchor(a, b),
        (None, None) => false,
        _ => true,
    };
    place || !same_fit(was.fit, now.fit)
}

/// Keeps two views at the same place and zoom. Whichever view the reader moved leads; the other
/// follows. Call [`LockStep::step`] once a frame, after both views have been drawn.
#[derive(Debug)]
pub struct LockStep {
    pub enabled: bool,
    last: [Option<ViewState>; 2],
    /// The side a step was just sent to: its next change is the step arriving, not the reader.
    arriving: Option<Side>,
    /// The leader a follower still has to catch up with, and how many more tries it gets.
    owed: Option<(Side, u8)>,
}

impl Default for LockStep {
    fn default() -> Self {
        Self {
            enabled: true,
            last: [None, None],
            arriving: None,
            owed: None,
        }
    }
}

impl LockStep {
    pub fn step(&mut self, left: ViewState, right: ViewState) -> SyncStep {
        if !self.enabled {
            // Switched on again later, the right view is brought to the left's place.
            *self = Self {
                enabled: false,
                ..Self::default()
            };
            return SyncStep::default();
        }
        let leader = match self.last {
            [Some(l), Some(r)] => {
                let moved_left = self.arriving != Some(Side::Left) && differs(l, left);
                let moved_right = self.arriving != Some(Side::Right) && differs(r, right);
                if moved_left {
                    self.owed = Some((Side::Left, RETRIES));
                    Some(Side::Left)
                } else if moved_right {
                    self.owed = Some((Side::Right, RETRIES));
                    Some(Side::Right)
                } else if let Some((side, tries)) = self.owed {
                    self.owed = (tries > 1).then_some((side, tries - 1));
                    Some(side)
                } else {
                    None
                }
            }
            _ => {
                self.owed = Some((Side::Left, RETRIES));
                Some(Side::Left)
            }
        };
        self.arriving = None;
        self.last = [Some(left), Some(right)];
        let Some(lead) = leader else {
            return SyncStep::default();
        };
        let (from, to) = match lead {
            Side::Left => (left, right),
            Side::Right => (right, left),
        };
        let mut step = SyncStep::default();
        // A new zoom reflows the follower's pages first; its place is brought over afterwards.
        if !same_fit(from.fit, to.fit) {
            step.fit = Some((lead.other(), from.fit));
        } else if let Some(a) = from.anchor
            && to.anchor.is_none_or(|b| !same_anchor(a, b))
        {
            step.scroll = Some((lead.other(), a));
        }
        if step == SyncStep::default() {
            self.owed = None;
        } else {
            self.arriving = Some(lead.other());
        }
        step
    }
}

/// An earlier PDF to compare the current build with.
#[derive(Clone, Debug)]
pub struct Baseline {
    /// Stable between rebuilds of the list: "previous" or a snapshot's file name.
    pub id: String,
    pub title: String,
    pub detail: String,
    /// Where a snapshot lives on disk; read when picked.
    pub path: Option<PathBuf>,
    pub bytes: Option<Arc<Vec<u8>>>,
}

impl Baseline {
    pub fn menu_label(&self) -> String {
        if self.detail.is_empty() {
            self.title.clone()
        } else {
            format!("{} · {}", self.title, self.detail)
        }
    }
}

/// "+2 pages", "-1 page", "same length", and the tone it is shown in: a longer document is a
/// warning (limits), a shorter one is fine.
pub fn page_delta(before: usize, after: usize) -> (String, ChipTone) {
    match after.cmp(&before) {
        std::cmp::Ordering::Equal => ("same length".to_owned(), ChipTone::Neutral),
        std::cmp::Ordering::Greater => {
            let n = after - before;
            (
                format!("+{n} {}", if n == 1 { "page" } else { "pages" }),
                ChipTone::Warn,
            )
        }
        std::cmp::Ordering::Less => {
            let n = before - after;
            (
                format!("−{n} {}", if n == 1 { "page" } else { "pages" }),
                ChipTone::Ok,
            )
        }
    }
}

/// What the compare view asks of the workspace.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Close,
    /// Keep the current build as a named snapshot on disk.
    PinSnapshot,
    /// Read this snapshot from disk (its bytes aren't loaded yet).
    Load(usize),
}

pub struct Compare {
    pub baselines: Vec<Baseline>,
    pub selected: usize,
    pub lock: LockStep,
    left: PdfView,
    right: PdfView,
    right_title: String,
    menu: Option<Rect>,
}

impl Compare {
    pub fn new(
        ctx: &egui::Context,
        baselines: Vec<Baseline>,
        current: Arc<Vec<u8>>,
        right_title: String,
    ) -> Self {
        let mut c = Self {
            baselines,
            selected: 0,
            lock: LockStep::default(),
            left: PdfView::with_budget(ctx, egui::Id::unique("compare-left"), TexBudget::shared()),
            right: PdfView::with_budget(
                ctx,
                egui::Id::unique("compare-right"),
                TexBudget::shared(),
            ),
            right_title,
            menu: None,
        };
        c.right.load(current.as_ref().clone());
        c.load_selected();
        c
    }

    fn load_selected(&mut self) {
        if let Some(bytes) = self
            .baselines
            .get(self.selected)
            .and_then(|b| b.bytes.clone())
        {
            self.left.load(bytes.as_ref().clone());
        }
    }

    /// Picks baseline `i`; `Some(i)` when it still has to be read from disk.
    pub fn select(&mut self, i: usize) -> Option<usize> {
        if i >= self.baselines.len() {
            return None;
        }
        self.selected = i;
        if self.baselines[i].bytes.is_some() {
            self.load_selected();
            None
        } else {
            Some(i)
        }
    }

    /// A snapshot's bytes arrived.
    pub fn loaded(&mut self, id: &str, bytes: Arc<Vec<u8>>) {
        if let Some(b) = self.baselines.iter_mut().find(|b| b.id == id) {
            b.bytes = Some(bytes);
        }
        if self
            .baselines
            .get(self.selected)
            .is_some_and(|b| b.id == id)
        {
            self.load_selected();
        }
    }

    /// A new build replaced the current PDF.
    pub fn set_current(&mut self, bytes: Arc<Vec<u8>>) {
        self.right.load(bytes.as_ref().clone());
    }

    /// The list of baselines changed (a build, a pinned snapshot): keeps the pick if it's there.
    pub fn set_baselines(&mut self, baselines: Vec<Baseline>) {
        let was = self.baselines.get(self.selected).map(|b| b.id.clone());
        let was_bytes = self
            .baselines
            .get(self.selected)
            .and_then(|b| b.bytes.clone());
        self.baselines = baselines;
        match was.and_then(|id| self.baselines.iter().position(|b| b.id == id)) {
            Some(i) => {
                let changed = match (&was_bytes, &self.baselines[i].bytes) {
                    (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                    _ => false,
                };
                self.selected = i;
                if changed {
                    self.load_selected();
                }
            }
            None => {
                self.selected = 0;
                self.load_selected();
            }
        }
    }

    pub fn pages(&self) -> (usize, usize) {
        (self.left.page_count(), self.right.page_count())
    }

    fn state_of(v: &PdfView) -> ViewState {
        ViewState {
            anchor: v.viewport_anchor(),
            fit: v.fit,
        }
    }

    /// Zooms both views by `factor`, whether or not they are locked.
    pub fn zoom_by(&mut self, factor: f32) {
        self.left.zoom_by(factor);
        self.right.zoom_by(factor);
    }

    pub fn set_fit(&mut self, fit: Fit) {
        self.left.set_fit(fit);
        self.right.set_fit(fit);
    }

    pub fn show(&mut self, ui: &mut Ui, p: &Palette, dark: bool) -> Vec<Action> {
        let mut out = Vec::new();
        let rect = ui.max_rect();
        let ctx = ui.ctx().clone();
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::R_LG - 1), p.pdf_ground);

        // Toolbar.
        let bar = Rect::from_min_size(rect.min, vec2(rect.width(), 40.0));
        ui.painter().rect_filled(
            bar,
            CornerRadius {
                nw: theme::R_LG - 1,
                ne: theme::R_LG - 1,
                sw: 0,
                se: 0,
            },
            p.surface,
        );
        ui.painter().hline(
            bar.x_range(),
            bar.bottom() - 0.5,
            Stroke::new(1.0, p.border),
        );
        let wide = bar.width() >= 640.0;
        let mut b = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar.shrink2(vec2(10.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        b.set_clip_rect(bar);
        b.spacing_mut().item_spacing.x = theme::control::GAP_NARROW;
        icons::show(&mut b, icons::COLUMNS_2, 15.0, p.accent_text);
        if wide {
            b.label(
                egui::RichText::new("Compare PDFs")
                    .font(FontId::new(13.0, theme::font::sans_600()))
                    .color(p.ink),
            );
        }
        let pick_label = self
            .baselines
            .get(self.selected)
            .map_or("No earlier PDF".to_owned(), |x| x.title.clone());
        let pick = Button::new(&pick_label)
            .trailing_icon(icons::CHEVRON_DOWN)
            .kind(if self.menu.is_some() {
                Kind::Default
            } else {
                Kind::Ghost
            })
            .on(self.menu.is_some())
            .size(Size::Sm)
            .icon_size(12.5)
            .show(&mut b, p)
            .on_hover_text("Choose what to compare the current build with");
        if pick.clicked() {
            self.menu = match self.menu {
                Some(_) => None,
                None => Some(pick.rect),
            };
        }
        b.with_layout(egui::Layout::right_to_left(egui::Align::Center), |r| {
            r.spacing_mut().item_spacing.x = theme::control::GAP_NARROW;
            if Button::icon(icons::X, "Close comparison")
                .size(Size::Sm)
                .show_icon(r, p)
                .on_hover_text("Back to the PDF")
                .clicked()
            {
                out.push(Action::Close);
            }
            if Button::icon(icons::PIN, "Keep current build as snapshot")
                .size(Size::Sm)
                .show_icon(r, p)
                .on_hover_text("Keep the current build as a snapshot to compare with later")
                .clicked()
            {
                out.push(Action::PinSnapshot);
            }
            widgets::bar_divider(r, p, theme::control::DIVIDER_H);
            let sync = Button::new("Sync")
                .with_icon(icons::LINK)
                .kind(if self.lock.enabled {
                    Kind::Default
                } else {
                    Kind::Ghost
                })
                .on(self.lock.enabled)
                .size(Size::Sm)
                .icon_size(13.0)
                .show(r, p)
                .on_hover_text("Scroll and zoom both PDFs together");
            if sync.clicked() {
                self.lock.enabled = !self.lock.enabled;
            }
            widgets::bar_divider(r, p, theme::control::DIVIDER_H);
            if Button::new("Fit width")
                .kind(Kind::Ghost)
                .size(Size::Sm)
                .show(r, p)
                .on_hover_text("Fit both PDFs to the width of their side")
                .clicked()
            {
                self.set_fit(Fit::Width);
            }
            if Button::icon(icons::ZOOM_IN, "Zoom in")
                .size(Size::Sm)
                .show_icon(r, p)
                .on_hover_text("Zoom in")
                .clicked()
            {
                self.zoom_by(1.15);
            }
            if Button::icon(icons::ZOOM_OUT, "Zoom out")
                .size(Size::Sm)
                .show_icon(r, p)
                .on_hover_text("Zoom out")
                .clicked()
            {
                self.zoom_by(1.0 / 1.15);
            }
        });

        // Headings, one over each side.
        let heads = Rect::from_min_size(pos2(rect.left(), bar.bottom()), vec2(rect.width(), 30.0));
        ui.painter().rect_filled(heads, 0, p.surface_2);
        ui.painter().hline(
            heads.x_range(),
            heads.bottom() - 0.5,
            Stroke::new(1.0, p.border),
        );
        let half = ((rect.width() - 1.0) / 2.0).floor();
        let left_rect = Rect::from_min_max(
            pos2(rect.left(), bar.bottom()),
            pos2(rect.left() + half, rect.bottom()),
        );
        let right_rect = Rect::from_min_max(
            pos2(rect.left() + half + 1.0, bar.bottom()),
            pos2(rect.right(), rect.bottom()),
        );
        let (lp, rp) = self.pages();
        let left_title = self
            .baselines
            .get(self.selected)
            .map_or("Nothing to compare yet".to_owned(), Baseline::menu_label);
        let (delta, tone) = page_delta(lp, rp);
        for (side, side_rect, tag, title, pages, chip_tone) in [
            (
                Side::Left,
                left_rect,
                "BEFORE",
                left_title.as_str(),
                lp,
                ChipTone::Neutral,
            ),
            (
                Side::Right,
                right_rect,
                "AFTER",
                self.right_title.as_str(),
                rp,
                ChipTone::Accent,
            ),
        ] {
            let head = Rect::from_min_size(side_rect.min, vec2(side_rect.width(), 30.0));
            let mut h = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(head.shrink2(vec2(10.0, 0.0)))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            h.set_clip_rect(head);
            h.spacing_mut().item_spacing.x = 8.0;
            widgets::chip(&mut h, p, None, tag, chip_tone)
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, tag));
            h.add(
                egui::Label::new(
                    egui::RichText::new(title)
                        .font(FontId::new(12.0, theme::font::sans_500()))
                        .color(p.ink),
                )
                .truncate(),
            );
            if pages > 0 && head.width() >= 300.0 {
                let txt = format!("{pages} {}", if pages == 1 { "page" } else { "pages" });
                h.label(
                    egui::RichText::new(txt)
                        .font(FontId::monospace(11.0))
                        .color(p.muted),
                );
                if side == Side::Right && lp > 0 {
                    let chip = widgets::chip(&mut h, p, None, &delta, tone);
                    chip.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Label,
                            true,
                            format!("Length change: {delta}"),
                        )
                    });
                }
            }
        }

        // The two views and the hairline between them.
        let body_top = heads.bottom();
        let (lb, rb) = (
            Rect::from_min_max(pos2(left_rect.left(), body_top), left_rect.max),
            Rect::from_min_max(pos2(right_rect.left(), body_top), right_rect.max),
        );
        ui.painter().vline(
            rect.left() + half + 0.5,
            lb.y_range(),
            Stroke::new(1.0, p.border_strong),
        );
        self.left.dark = dark;
        self.right.dark = dark;
        let no_corner = |bottom_left: bool, bottom_right: bool| CornerRadius {
            nw: 0,
            ne: 0,
            sw: if bottom_left { theme::R_LG - 1 } else { 0 },
            se: if bottom_right { theme::R_LG - 1 } else { 0 },
        };
        self.left.corner_radius = no_corner(true, false);
        self.right.corner_radius = no_corner(false, true);
        self.left.allow_shortcuts = self.menu.is_none();
        self.right.allow_shortcuts = self.menu.is_none();
        let mut lui = ui.new_child(egui::UiBuilder::new().max_rect(lb));
        lui.set_clip_rect(lb);
        self.left.show(&mut lui, p);
        let mut rui = ui.new_child(egui::UiBuilder::new().max_rect(rb));
        rui.set_clip_rect(rb);
        self.right.show(&mut rui, p);
        if self.baselines.is_empty() {
            ui.painter().text(
                lb.center(),
                egui::Align2::CENTER_CENTER,
                "Nothing to compare with yet. Build again, or keep this build as a snapshot.",
                FontId::proportional(13.0),
                p.muted,
            );
        }

        // Lock-step, after both are drawn so it sees where they ended up this frame.
        let step = self
            .lock
            .step(Self::state_of(&self.left), Self::state_of(&self.right));
        if let Some((side, fit)) = step.fit {
            self.view_mut(side).set_fit(fit);
            ctx.request_repaint();
        }
        if let Some((side, anchor)) = step.scroll {
            self.view_mut(side).scroll_to_anchor(anchor);
        }

        // The baseline picker.
        if let Some(anchor) = self.menu {
            let labels: Vec<String> = self.baselines.iter().map(Baseline::menu_label).collect();
            let mut items: Vec<MenuItem> = labels
                .iter()
                .enumerate()
                .map(|(i, l)| MenuItem::check(l, i == self.selected))
                .collect();
            if items.is_empty() {
                items.push(MenuItem::plain("No earlier PDF yet").enabled(false));
            }
            match widgets::drop_menu(
                &ctx,
                p,
                egui::Id::unique("compare-menu"),
                anchor,
                false,
                &items,
            ) {
                MenuResult::Open => {}
                MenuResult::Closed => self.menu = None,
                MenuResult::Clicked(i) => {
                    self.menu = None;
                    if let Some(need) = self.select(i) {
                        out.push(Action::Load(need));
                    }
                }
            }
        }
        out
    }

    fn view_mut(&mut self, side: Side) -> &mut PdfView {
        match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(page: usize, frac: f32) -> ViewState {
        ViewState {
            anchor: Some(Anchor { page, frac }),
            fit: Fit::Width,
        }
    }

    #[test]
    fn the_first_frame_brings_the_right_view_to_the_left_ones_place() {
        let mut l = LockStep::default();
        let s = l.step(at(2, 0.5), at(0, 0.0));
        assert_eq!(s.scroll, Some((Side::Right, Anchor { page: 2, frac: 0.5 })));
        assert_eq!(s.fit, None);
    }

    #[test]
    fn whichever_view_the_reader_moves_leads_and_the_other_follows() {
        let mut l = LockStep::default();
        l.step(at(0, 0.0), at(0, 0.0));
        // Both settle.
        assert_eq!(l.step(at(0, 0.0), at(0, 0.0)), SyncStep::default());
        // The reader scrolls the right view.
        let s = l.step(at(0, 0.0), at(3, 0.25));
        assert_eq!(
            s.scroll,
            Some((
                Side::Left,
                Anchor {
                    page: 3,
                    frac: 0.25
                }
            ))
        );
        // The left view arrives next frame: that is the step landing, not the reader.
        assert_eq!(l.step(at(3, 0.25), at(3, 0.25)), SyncStep::default());
        // Now the left one is scrolled: the right follows.
        let s = l.step(at(4, 0.0), at(3, 0.25));
        assert_eq!(s.scroll.map(|(side, _)| side), Some(Side::Right));
    }

    #[test]
    fn a_follower_that_cannot_get_there_does_not_fight_the_leader() {
        let mut l = LockStep::default();
        l.step(at(0, 0.0), at(0, 0.0));
        l.step(at(0, 0.0), at(0, 0.0));
        // Left scrolls to page 9; the right document only has 3 pages and stops on page 2.
        let mut leader_flips = 0;
        let mut s = l.step(at(9, 0.0), at(0, 0.0));
        assert_eq!(s.scroll.map(|(side, _)| side), Some(Side::Right));
        for _ in 0..20 {
            s = l.step(at(9, 0.0), at(2, 0.9));
            if s.scroll.map(|(side, _)| side) == Some(Side::Left) {
                leader_flips += 1;
            }
        }
        assert_eq!(
            leader_flips, 0,
            "the shorter document never drags the longer back"
        );
        assert_eq!(s, SyncStep::default(), "it stops asking after a few tries");
    }

    #[test]
    fn zoom_goes_first_then_the_place_follows() {
        let mut l = LockStep::default();
        l.step(at(1, 0.5), at(1, 0.5));
        l.step(at(1, 0.5), at(1, 0.5));
        let zoomed = ViewState {
            anchor: Some(Anchor { page: 1, frac: 0.5 }),
            fit: Fit::Zoom(1.5),
        };
        let s = l.step(zoomed, at(1, 0.5));
        assert_eq!(s.fit, Some((Side::Right, Fit::Zoom(1.5))));
        assert_eq!(
            s.scroll, None,
            "scrolling waits until the follower has reflowed"
        );
        // The follower reflowed and ended up elsewhere: the owed place is sent next.
        let right = ViewState {
            anchor: Some(Anchor { page: 1, frac: 0.2 }),
            fit: Fit::Zoom(1.5),
        };
        let s = l.step(zoomed, right);
        assert_eq!(s.fit, None);
        assert_eq!(s.scroll, Some((Side::Right, Anchor { page: 1, frac: 0.5 })));
    }

    #[test]
    fn nothing_moves_while_sync_is_off_and_it_realigns_when_switched_on() {
        let mut l = LockStep::default();
        l.step(at(0, 0.0), at(0, 0.0));
        l.enabled = false;
        assert_eq!(l.step(at(5, 0.0), at(1, 0.0)), SyncStep::default());
        assert_eq!(l.step(at(6, 0.0), at(1, 0.0)), SyncStep::default());
        l.enabled = true;
        let s = l.step(at(6, 0.0), at(1, 0.0));
        assert_eq!(s.scroll.map(|(side, _)| side), Some(Side::Right));
    }

    #[test]
    fn views_not_laid_out_yet_are_left_alone() {
        let none = ViewState {
            anchor: None,
            fit: Fit::Width,
        };
        let mut l = LockStep::default();
        assert_eq!(l.step(none, none), SyncStep::default());
        // Only the left has pages: the right is moved once it has some.
        assert_eq!(l.step(none, none), SyncStep::default());
    }

    #[test]
    fn page_delta_reads_naturally_and_warns_only_when_longer() {
        assert_eq!(page_delta(8, 8), ("same length".into(), ChipTone::Neutral));
        assert_eq!(page_delta(8, 9), ("+1 page".into(), ChipTone::Warn));
        assert_eq!(page_delta(8, 11), ("+3 pages".into(), ChipTone::Warn));
        assert_eq!(page_delta(8, 7), ("−1 page".into(), ChipTone::Ok));
        assert_eq!(page_delta(8, 2), ("−6 pages".into(), ChipTone::Ok));
    }

    /// A PDF with `n` letter pages and a correct xref table.
    fn pdf_pages(n: usize) -> Arc<Vec<u8>> {
        let mut objs: Vec<String> = vec!["<< /Type /Catalog /Pages 2 0 R >>".into()];
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect();
        objs.push(format!(
            "<< /Type /Pages /Count {n} /Kids [{}] >>",
            kids.join(" ")
        ));
        for _ in 0..n {
            objs.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".into());
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
        );
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        Arc::new(out)
    }

    struct Rig {
        compare: Compare,
        actions: Vec<Action>,
    }

    fn rig(before: usize, after: usize) -> egui_kittest::Harness<'static, Rig> {
        let baseline = Baseline {
            id: "previous".into(),
            title: "Previous build".into(),
            detail: "built 10:00".into(),
            path: None,
            bytes: Some(pdf_pages(before)),
        };
        let compare = Compare::new(
            &egui::Context::default(),
            vec![baseline],
            pdf_pages(after),
            "Current build".into(),
        );
        let mut h = crate::testing::cpu_harness_state(
            [1100.0, 700.0],
            theme::LIGHT,
            |ui, r: &mut Rig| {
                let acts = r.compare.show(ui, &theme::LIGHT, false);
                r.actions.extend(acts);
            },
            Rig {
                compare,
                actions: Vec::new(),
            },
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while h.state().compare.pages() != (before, after) {
            assert!(
                std::time::Instant::now() < deadline,
                "the PDFs never loaded: {:?}",
                h.state().compare.pages()
            );
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        h.run_steps(4);
        h
    }

    fn anchors(h: &egui_kittest::Harness<'_, Rig>) -> (Anchor, Anchor) {
        let (l, r) = (&h.state().compare.left, &h.state().compare.right);
        (l.viewport_anchor().unwrap(), r.viewport_anchor().unwrap())
    }

    #[test]
    fn both_sides_are_headed_and_the_length_change_is_announced() {
        use egui_kittest::kittest::Queryable;
        let h = rig(2, 5);
        assert!(h.query_all_by_label("BEFORE").next().is_some());
        assert!(h.query_all_by_label("AFTER").next().is_some());
        assert!(
            h.query_all_by_label("Length change: +3 pages")
                .next()
                .is_some()
        );
        crate::testing::assert_ui_geometry(&h, "compare view");
    }

    #[test]
    fn scrolling_one_side_scrolls_the_other_to_the_same_place() {
        let mut h = rig(5, 5);
        let a = Anchor { page: 3, frac: 0.5 };
        h.state_mut().compare.right.scroll_to_anchor(a);
        h.run_steps(12);
        let (l, r) = anchors(&h);
        assert_eq!(
            r.page, 3,
            "the side the reader moved keeps its place: {r:?}"
        );
        assert_eq!(l.page, 3, "the other side followed: {l:?}");
        assert!(
            (l.frac - 0.5).abs() < 0.05 && (r.frac - 0.5).abs() < 0.05,
            "{l:?} {r:?}"
        );
    }

    #[test]
    fn a_shorter_before_follows_to_its_last_page_without_dragging_the_after_back() {
        let mut h = rig(2, 6);
        h.state_mut()
            .compare
            .right
            .scroll_to_anchor(Anchor { page: 5, frac: 0.4 });
        h.run_steps(30);
        let (l, r) = anchors(&h);
        assert_eq!(l.page, 1, "2 pages: it stops at the last: {l:?}");
        assert_eq!(r.page, 5, "{r:?}");
    }

    #[test]
    fn switching_sync_off_lets_the_sides_part_and_on_again_realigns_them() {
        use egui_kittest::kittest::Queryable;
        let mut h = rig(5, 5);
        h.get_by_label("Sync").click();
        h.run_steps(3);
        assert!(!h.state().compare.lock.enabled);
        h.state_mut()
            .compare
            .right
            .scroll_to_anchor(Anchor { page: 4, frac: 0.0 });
        h.run_steps(12);
        let (l, r) = anchors(&h);
        assert_eq!(r.page, 4);
        assert_eq!(l.page, 0, "unlocked: the left stays put: {l:?}");
        h.get_by_label("Sync").click();
        h.run_steps(12);
        let (l, _) = anchors(&h);
        assert_eq!(l.page, 0, "switching on aligns the right to the left");
        assert_eq!(anchors(&h).1.page, 0);
    }

    #[test]
    fn zooming_one_side_zooms_the_other_and_the_buttons_zoom_both() {
        use egui_kittest::kittest::Queryable;
        let mut h = rig(3, 3);
        h.state_mut().compare.right.set_fit(Fit::Zoom(1.5));
        h.run_steps(12);
        assert_eq!(h.state().compare.left.fit, Fit::Zoom(1.5));
        h.get_by_label("Fit width").click();
        h.run_steps(6);
        assert_eq!(h.state().compare.left.fit, Fit::Width);
        assert_eq!(h.state().compare.right.fit, Fit::Width);
        h.get_by_label("Zoom in").click();
        h.run_steps(6);
        let (l, r) = (h.state().compare.left.fit, h.state().compare.right.fit);
        assert!(matches!(l, Fit::Zoom(_)) && same_fit(l, r), "{l:?} {r:?}");
    }

    #[test]
    fn the_toolbar_asks_to_close_or_keep_a_snapshot() {
        use egui_kittest::kittest::Queryable;
        let mut h = rig(1, 1);
        h.get_by_label("Keep current build as snapshot").click();
        h.run_steps(2);
        h.get_by_label("Close comparison").click();
        h.run_steps(2);
        assert_eq!(h.state().actions, [Action::PinSnapshot, Action::Close]);
    }

    #[test]
    fn a_new_build_replaces_the_right_side_and_a_changed_list_keeps_the_pick() {
        let mut h = rig(2, 2);
        let newer = pdf_pages(4);
        h.state_mut().compare.set_current(newer);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while h.state().compare.pages().1 != 4 {
            assert!(std::time::Instant::now() < deadline, "never reloaded");
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let c = &mut h.state_mut().compare;
        let mut list = c.baselines.clone();
        list.push(Baseline {
            id: "20261214-194233.pdf".into(),
            title: "Snapshot".into(),
            detail: "14 Dec 19:42".into(),
            path: Some("/nowhere/20261214-194233.pdf".into()),
            bytes: None,
        });
        c.set_baselines(list);
        assert_eq!(c.selected, 0, "the pick is the same baseline");
        // Picking a snapshot that isn't read yet asks for it; one in memory is just shown.
        assert_eq!(c.select(1), Some(1));
        assert_eq!(c.select(0), None);
        assert_eq!(c.select(9), None);
        c.loaded("20261214-194233.pdf", pdf_pages(3));
        assert!(c.baselines[1].bytes.is_some());
    }
}
