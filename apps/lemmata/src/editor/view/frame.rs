//! What the passes inside the scroll area's closure of `show` share: the palette and style,
//! the painter, the geometry of the gutter and the text, and the frame's focus and time.

use super::keyboard::Anchors;
use super::*;

pub(super) struct Frame<'a> {
    pub p: &'a Palette,
    pub style: &'a Style,
    pub id: egui::Id,
    pub painter: &'a egui::Painter,
    /// The part of the content on screen, in screen coordinates.
    pub visible: Rect,
    /// The line tops, the scroll origin and the text column.
    pub anchors: Anchors<'a>,
    pub gutter_w: f32,
    /// The width of the line numbers inside the gutter.
    pub numbers_w: f32,
    pub content_w: f32,
    /// The width of the area the editor fills.
    pub area_w: f32,
    pub focused: bool,
    pub win_focused: bool,
    pub mods: Modifiers,
    pub now: f64,
}

impl Frame<'_> {
    /// The screen position of the content position `(x, y)`.
    pub(super) fn screen(&self, x: f32, y: f32) -> Pos2 {
        self.anchors.scroll_origin + vec2(x, y)
    }

    /// The gutter's rectangle.
    pub(super) fn gutter(&self) -> Rect {
        Rect::from_min_size(self.visible.min, vec2(self.gutter_w, self.visible.height()))
    }
}
