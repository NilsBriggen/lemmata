//! Where the side panel lives: docked on the left or the right of the editor, or floating over it.
//!
//! The geometry is pure (`width_bounds`, `layout`) so it is tested without a window. The header
//! button every panel gets from `panels::side_head` is the only UI: it opens a small menu and hands
//! the choice back to the frame as a `Request`, through the egui context, because the panels draw
//! their headers without knowing about the workspace layout.

use super::panels::SidePanel;
use crate::icons::{self, Icon};
use crate::store::Settings;
use crate::theme::Palette;
use crate::widgets::{self, Button, MenuItem, MenuResult, Size};
use eframe::egui::{self, Rect, Ui, vec2};

/// The quiet gap between a docked panel and the editor and PDF cards.
pub const CARD_PAD: f32 = 8.0;
/// Narrowest a compact panel (Files, Outline) and a tool panel may be on a roomy window.
pub const MIN_COMPACT_W: f32 = 180.0;
pub const MIN_WIDE_W: f32 = 240.0;
/// Narrowest any panel may get, however small the window.
pub const MIN_FLOOR_W: f32 = 160.0;
pub const MAX_W: f32 = 480.0;
/// The editor keeps at least this much next to a docked panel.
pub const EDITOR_MIN_W: f32 = 360.0;
/// Windows narrower than this let the panels shrink towards `MIN_FLOOR_W`.
pub const SMALL_VIEWPORT_W: f32 = 1280.0;
/// At this window width or below the panel is always a drawer over the editor.
pub const DRAWER_MAX_W: f32 = 1000.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dock {
    #[default]
    Left,
    Right,
    /// Undocked: over the editor, without taking its room.
    Float,
}

impl Dock {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Float => "float",
        }
    }

    /// Anything unknown (a hand-edited settings file) is the default, left.
    pub fn from_str(s: &str) -> Self {
        match s {
            "right" => Self::Right,
            "float" => Self::Float,
            _ => Self::Left,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "Dock on the left",
            Self::Right => "Dock on the right",
            Self::Float => "Undock (float over the editor)",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Left => icons::PANEL_LEFT,
            Self::Right => icons::PANEL_RIGHT,
            Self::Float => icons::PICTURE_IN_PICTURE_2,
        }
    }
}

/// How wide a panel may be: `(min, max)` in a window `viewport_w` wide whose panes are `panes_w`
/// wide. On windows under `SMALL_VIEWPORT_W` the minimum gives way (down to `MIN_FLOOR_W`) so the
/// editor and the PDF keep their room; the maximum always leaves the editor `EDITOR_MIN_W`.
pub fn width_bounds(wide: bool, panes_w: f32, viewport_w: f32) -> (f32, f32) {
    let base = if wide { MIN_WIDE_W } else { MIN_COMPACT_W };
    let min = if viewport_w < SMALL_VIEWPORT_W {
        (panes_w * 0.22).clamp(MIN_FLOOR_W, base)
    } else {
        base
    };
    let max = MAX_W
        .min((panes_w - EDITOR_MIN_W).max(min))
        .min((panes_w * 0.45).max(min));
    (min, max)
}

/// Where everything goes for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// The panel.
    pub side: Rect,
    /// The room left for the editor and PDF cards.
    pub cards: Rect,
    /// The x of the resize handle.
    pub edge_x: f32,
    /// A drag towards the left makes the panel wider (it is docked on the right).
    pub grows_left: bool,
    /// Drawn over the cards instead of beside them (a drawer, or undocked).
    pub overlay: bool,
}

/// Splits `panes` between the panel and the cards. `open` is the panel's visibility (already false
/// in focus mode); `drawer` is the narrow-window mode, where the panel is an overlay whatever the
/// user chose.
pub fn layout(
    dock: Dock,
    panes: Rect,
    side_w: f32,
    open: bool,
    drawer: bool,
    focus_mode: bool,
) -> Layout {
    let overlay = open && (drawer || dock == Dock::Float);
    let docked = open && !overlay;
    let mut left = if focus_mode {
        panes.left() + CARD_PAD
    } else {
        panes.left()
    };
    let mut right = panes.right() - CARD_PAD;
    if docked {
        match dock {
            Dock::Left => left = panes.left() + side_w + CARD_PAD,
            Dock::Right => right = panes.right() - side_w - CARD_PAD,
            Dock::Float => {}
        }
    }
    let cards = Rect::from_min_max(
        egui::pos2(left, panes.top()),
        egui::pos2(right.max(left), panes.bottom() - CARD_PAD),
    );
    let (side, edge_x, grows_left) = if !open {
        (
            Rect::from_min_size(panes.min, vec2(0.0, panes.height())),
            panes.left(),
            false,
        )
    } else if overlay {
        let w = side_w.min((panes.width() - 44.0).max(200.0));
        let side = Rect::from_min_size(panes.min, vec2(w, panes.height()));
        (side, side.right(), false)
    } else if dock == Dock::Right {
        let side = Rect::from_min_size(
            egui::pos2(panes.right() - side_w, panes.top()),
            vec2(side_w, panes.height()),
        );
        (side, side.left() - CARD_PAD / 2.0, true)
    } else {
        let side = Rect::from_min_size(panes.min, vec2(side_w, panes.height()));
        (side, side.right() + CARD_PAD / 2.0, false)
    };
    Layout {
        side,
        cards,
        edge_x,
        grows_left,
        overlay,
    }
}

/// The setting that holds `panel`'s width, and its default.
fn width_slot(settings: &mut Settings, panel: SidePanel) -> (&mut f64, f64) {
    let d = Settings::default();
    if panel == SidePanel::Ai {
        (&mut settings.ai.sidebar_width, d.ai.sidebar_width)
    } else if panel.is_wide() {
        (&mut settings.tool_sidebar_width, d.tool_sidebar_width)
    } else {
        (&mut settings.sidebar_width, d.sidebar_width)
    }
}

pub fn width_of(settings: &mut Settings, panel: SidePanel) -> f32 {
    *width_slot(settings, panel).0 as f32
}

pub fn set_width(settings: &mut Settings, panel: SidePanel, w: f32) {
    *width_slot(settings, panel).0 = f64::from(w);
}

pub fn reset_width(settings: &mut Settings, panel: SidePanel) {
    let (slot, default) = width_slot(settings, panel);
    *slot = default;
}

/// The resize handle on the panel's inner edge: drag, arrow keys (16 px, 64 with Shift) or a
/// double click to go back to the default width. True when the width changed, so the caller saves
/// the settings. `y` is the vertical extent of the handle, `bounds` the `width_bounds`.
pub fn resize_handle(
    ui: &mut Ui,
    p: &Palette,
    settings: &mut Settings,
    panel: SidePanel,
    lay: &Layout,
    y: egui::Rangef,
    bounds: (f32, f32),
) -> bool {
    let w = width_of(settings, panel).clamp(bounds.0, bounds.1);
    match widgets::splitter(
        ui,
        p,
        egui::Id::unique("split-side"),
        lay.edge_x,
        y,
        w,
        bounds.0,
        bounds.1,
        lay.grows_left,
        "Resize the side panel",
    ) {
        widgets::SplitterChange::Reset => {
            reset_width(settings, panel);
            true
        }
        widgets::SplitterChange::Dragged(w) => {
            set_width(settings, panel, w);
            true
        }
        widgets::SplitterChange::None => false,
    }
}

/// What the header menu asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Dock(Dock),
    ResetWidth,
}

impl Request {
    /// Applies it to the settings; true when something changed.
    pub fn apply(self, settings: &mut Settings, panel: SidePanel) -> bool {
        match self {
            Self::Dock(d) => {
                let changed = Dock::from_str(&settings.side_dock) != d;
                settings.side_dock = d.as_str().into();
                changed
            }
            Self::ResetWidth => {
                let before = width_of(settings, panel);
                reset_width(settings, panel);
                (width_of(settings, panel) - before).abs() > f32::EPSILON
            }
        }
    }
}

/// What the frame tells the headers before it draws the panel.
#[derive(Clone, Copy, Debug)]
pub struct HeaderState {
    pub dock: Dock,
}

fn state_id() -> egui::Id {
    egui::Id::unique("side-dock-state")
}

fn request_id() -> egui::Id {
    egui::Id::unique("side-dock-request")
}

fn menu_id() -> egui::Id {
    egui::Id::unique("side-dock-menu")
}

/// Turns the header's dock button on (with the current dock) or off (`None`: a drawer, which has
/// no dock to change) for the panel drawn next.
pub fn publish(ctx: &egui::Context, state: Option<HeaderState>) {
    ctx.data_mut(|d| match state {
        Some(s) => {
            d.insert_temp(state_id(), s);
        }
        None => d.remove::<HeaderState>(state_id()),
    });
}

/// The choice made in a header since the last call.
pub fn take_request(ctx: &egui::Context) -> Option<Request> {
    ctx.data_mut(|d| {
        let r = d.get_temp::<Request>(request_id());
        d.remove::<Request>(request_id());
        r
    })
}

fn menu_items(current: Dock) -> [MenuItem<'static>; 6] {
    [
        MenuItem::Heading("Panel position"),
        MenuItem::check(Dock::Left.label(), current == Dock::Left),
        MenuItem::check(Dock::Right.label(), current == Dock::Right),
        MenuItem::check(Dock::Float.label(), current == Dock::Float),
        MenuItem::Separator,
        MenuItem::new(icons::ROTATE_CCW, "Reset width"),
    ]
}

/// The request behind row `i` of `menu_items` (the heading and the separator ask for nothing).
fn request_for_item(i: usize) -> Option<Request> {
    match i {
        1 => Some(Request::Dock(Dock::Left)),
        2 => Some(Request::Dock(Dock::Right)),
        3 => Some(Request::Dock(Dock::Float)),
        5 => Some(Request::ResetWidth),
        _ => None,
    }
}

/// The dock button at the right end of a panel header, with its menu. Nothing when the frame has
/// not published a `HeaderState` (a panel drawn on its own, or a drawer).
pub fn header_button(ui: &mut Ui, p: &Palette) {
    let ctx = ui.ctx().clone();
    let Some(state) = ctx.data(|d| d.get_temp::<HeaderState>(state_id())) else {
        return;
    };
    let open = ctx.data(|d| d.get_temp::<bool>(menu_id())).unwrap_or(false);
    let resp = Button::icon(state.dock.icon(), "Panel position")
        .size(Size::Sm)
        .icon_size(14.0)
        .on(open)
        .show_icon(ui, p)
        .on_hover_text("Dock, undock or reset the width of this panel");
    if resp.clicked() {
        ctx.data_mut(|d| d.insert_temp(menu_id(), !open));
    }
    if !open && !resp.clicked() {
        return;
    }
    let items = menu_items(state.dock);
    let close = |ctx: &egui::Context| {
        ctx.data_mut(|d| {
            d.insert_temp(menu_id(), false);
        })
    };
    match widgets::drop_menu(&ctx, p, menu_id().with("popup"), resp.rect, true, &items) {
        MenuResult::Clicked(i) => {
            if let Some(request) = request_for_item(i) {
                ctx.data_mut(|d| d.insert_temp(request_id(), request));
            }
            close(&ctx);
        }
        MenuResult::Closed => close(&ctx),
        _ => {}
    }
}

#[cfg(test)]
mod tests;
