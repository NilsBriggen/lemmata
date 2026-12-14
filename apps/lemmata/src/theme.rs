//! Lemmata's visual tokens: a quiet stone ground (`app`) carrying elevated white/dark-slate
//! document cards (`surface`), paired with Lemmata blue (`accent`) and WCAG AA text contrast.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow,
    Stroke, TextStyle, Visuals,
};
use std::sync::Arc;

/// The colour tokens of `app.css`, one field per CSS variable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub app: Color32,
    pub surface: Color32,
    pub surface_2: Color32,
    pub surface_3: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub ink: Color32,
    pub ink_2: Color32,
    pub muted: Color32,
    pub faint: Color32,

    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_ink: Color32,
    pub accent_soft: Color32,
    /// Small accent text on `accent_soft` and quiet surfaces (4.5:1+ in both themes).
    pub accent_text: Color32,

    pub error: Color32,
    pub error_soft: Color32,
    pub warn: Color32,
    pub warn_soft: Color32,
    pub ok: Color32,
    pub ok_soft: Color32,

    pub code_bg: Color32,
    pub gutter: Color32,
    pub pdf_ground: Color32,
    pub atom: Color32,
    pub code_comment: Color32,

    /// Selected rail button, sidebar row and segment fill.
    pub rail_active: Color32,
    /// Editor caret line background.
    pub line_hl: Color32,
    /// Subtle 1 px hairline around cards, active rows and inputs.
    pub card_hairline: Color32,
    /// The chosen segment of a segmented control: lighter than its track in both themes.
    pub segment_on: Color32,
    /// An off switch's track: 3:1 against the surface so it reads as a control.
    pub toggle_off: Color32,

    // Semantic tokens (4.7.0). Components reach for these instead of a hex literal, so light and
    // dark stay in step.
    /// Elevation ladder: a card on the ground, a popover or raised row above it, and a modal on top.
    /// Light keeps all three white (depth comes from the shadows); dark lightens with height.
    pub elevation_1: Color32,
    pub elevation_2: Color32,
    pub elevation_3: Color32,
    /// The dimmed layer behind a modal, 36 % near-black; see `Palette::scrim_at` for other strengths.
    pub scrim: Color32,
    /// Diagnostic glyphs, bars and squiggles in the editor and PDF problems.
    pub diag_error: Color32,
    pub diag_warning: Color32,
    pub diag_info: Color32,
    /// Removed and added rows of a diff.
    pub diff_removed: Color32,
    pub diff_added: Color32,
    /// Other occurrences of the selected word.
    pub hl_selection_match: Color32,
    /// A comment's range, idle and active, with the line under it.
    pub hl_comment: Color32,
    pub hl_comment_active: Color32,
    pub hl_comment_edge: Color32,
    /// Search hits in a PDF: every hit, and the current one with its outline.
    pub hl_hit: Color32,
    pub hl_hit_current: Color32,
    pub hl_hit_current_edge: Color32,
    /// The find panel's gradient buttons and text field (CodeMirror's `.cm-button`/`.cm-textfield`).
    pub cm_top: Color32,
    pub cm_bottom: Color32,
    pub cm_edge: Color32,
    pub cm_field: Color32,
    pub cm_field_border: Color32,
    /// A miniature page: its paper, its title bar and its text lines.
    pub page_paper: Color32,
    pub thumb_title: Color32,
    pub thumb_line: Color32,
    /// The two squares of the transparency checkerboard.
    pub checker_a: Color32,
    pub checker_b: Color32,

    pub shadow_card: Shadow,
    pub shadow: Shadow,
    pub shadow_lg: Shadow,
    pub dark: bool,
}

/// The colour of every modal scrim, in both themes: near-black with a blue cast.
const SCRIM_RGB: [u8; 3] = [12, 17, 22];

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// `rgba(r, g, b, a)` from CSS.
const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied_const(r, g, b, (a * 255.0 + 0.5) as u8)
}

/// CSS box-shadow `0 y blur spread colour`.
const fn shadow(y: i8, blur: u8, spread: i8, color: Color32) -> Shadow {
    // epaint's spread grows the box; CSS's negative spread shrinks it, which epaint can't, so it is dropped
    // and the blur carries the look.
    let _ = spread;
    Shadow {
        offset: [0, y],
        blur,
        spread: 0,
        color,
    }
}

pub const LIGHT: Palette = Palette {
    app: hex(0xeceef1),
    surface: hex(0xffffff),
    surface_2: hex(0xf6f7f8),
    surface_3: hex(0xe4e7eb),
    border: hex(0xdfe3e7),
    border_strong: hex(0xc9cfd5),
    ink: hex(0x18212b),
    ink_2: hex(0x3a4652),
    muted: hex(0x5a6671),
    faint: hex(0x5c6670),

    accent: hex(0x2a71a4),
    accent_hover: hex(0x2d6b9b),
    accent_ink: hex(0xffffff),
    accent_soft: hex(0xe4f0f8),
    accent_text: hex(0x2a71a4),

    error: hex(0xb83c24),
    error_soft: hex(0xfbece8),
    warn: hex(0x8a5f08),
    warn_soft: hex(0xfbf3e1),
    ok: hex(0x2a7550),
    ok_soft: hex(0xe5f3eb),

    code_bg: hex(0xffffff),
    gutter: hex(0xffffff),
    pdf_ground: hex(0xe1e5e9),
    atom: hex(0x9a5b14),
    code_comment: hex(0x5f6b76),

    rail_active: hex(0xffffff),
    line_hl: hex(0xf4f6f8),
    card_hairline: rgba(16, 24, 32, 0.08),
    segment_on: hex(0xffffff),
    toggle_off: hex(0x8b96a1),

    elevation_1: hex(0xffffff),
    elevation_2: hex(0xffffff),
    elevation_3: hex(0xffffff),
    scrim: rgba(12, 17, 22, 0.36),
    diag_error: hex(0xb83c24),
    diag_warning: hex(0x8a5f08),
    diag_info: hex(0x7c8792),
    diff_removed: rgba(0xee, 0x44, 0x33, 0.157),
    diff_added: rgba(0x22, 0xbb, 0x22, 0.133),
    hl_selection_match: rgba(0x99, 0xff, 0x77, 0.5),
    hl_comment: rgba(240, 190, 40, 0.22),
    hl_comment_active: rgba(240, 190, 40, 0.42),
    hl_comment_edge: rgba(220, 160, 20, 0.70),
    hl_hit: rgba(0xf2, 0xc2, 0x30, 0.42),
    hl_hit_current: rgba(0xf0, 0x8a, 0x24, 0.55),
    hl_hit_current_edge: hex(0xf08a24),
    cm_top: hex(0xeff1f5),
    cm_bottom: hex(0xd9d9df),
    cm_edge: hex(0x888888),
    cm_field: hex(0xffffff),
    cm_field_border: hex(0xc0c0c0),
    page_paper: hex(0xffffff),
    thumb_title: hex(0xa6aeb6),
    thumb_line: hex(0xdfe3e7),
    checker_a: hex(0xffffff),
    checker_b: hex(0xececec),

    shadow_card: shadow(1, 2, 0, rgba(16, 24, 32, 0.06)),
    shadow: shadow(8, 24, -8, rgba(16, 24, 32, 0.18)),
    shadow_lg: shadow(24, 60, -20, rgba(16, 24, 32, 0.35)),
    dark: false,
};

pub const DARK: Palette = Palette {
    app: hex(0x0f1418),
    surface: hex(0x171d23),
    surface_2: hex(0x1b2229),
    surface_3: hex(0x232b33),
    // Card and field edges about 1.9:1 against the window (they vanished at 1.4:1).
    border: hex(0x3b4651),
    border_strong: hex(0x4e5a67),
    ink: hex(0xe2e8ed),
    ink_2: hex(0xc3ccd4),
    muted: hex(0x93a0ac),
    // AA (4.5:1) on the selected-row fill as well.
    faint: hex(0x95a0ab),

    accent: hex(0x4a97cf),
    accent_hover: hex(0x5aa5db),
    accent_ink: hex(0x0b1620),
    accent_soft: hex(0x1b2e3e),
    accent_text: hex(0x7cbbe6),

    error: hex(0xec7f69),
    error_soft: hex(0x3a211c),
    warn: hex(0xe4b55a),
    warn_soft: hex(0x362c16),
    ok: hex(0x67c493),
    ok_soft: hex(0x173126),

    code_bg: hex(0x171d23),
    gutter: hex(0x171d23),
    pdf_ground: hex(0x0b0f13),
    atom: hex(0xe0a85a),
    code_comment: hex(0x8a95a0),

    rail_active: hex(0x2a3540),
    line_hl: hex(0x1c232a),
    card_hairline: rgba(255, 255, 255, 0.12),
    segment_on: hex(0x3a4652),
    toggle_off: hex(0x5c6976),

    elevation_1: hex(0x171d23),
    elevation_2: hex(0x1b2229),
    elevation_3: hex(0x232b33),
    scrim: rgba(12, 17, 22, 0.36),
    diag_error: hex(0xec7f69),
    diag_warning: hex(0xe4b55a),
    diag_info: hex(0x93a0ac),
    diff_removed: rgba(0xee, 0x44, 0x33, 0.157),
    diff_added: rgba(0x22, 0xbb, 0x22, 0.133),
    hl_selection_match: rgba(0xaa, 0xfe, 0x66, 0.10),
    hl_comment: rgba(240, 190, 40, 0.22),
    hl_comment_active: rgba(240, 190, 40, 0.42),
    hl_comment_edge: rgba(220, 160, 20, 0.70),
    hl_hit: rgba(0xf2, 0xc2, 0x30, 0.42),
    hl_hit_current: rgba(0xf0, 0x8a, 0x24, 0.55),
    hl_hit_current_edge: hex(0xf08a24),
    cm_top: hex(0x393939),
    cm_bottom: hex(0x111111),
    cm_edge: hex(0x888888),
    cm_field: hex(0x1b2229),
    cm_field_border: hex(0x555555),
    page_paper: hex(0x171d23),
    thumb_title: hex(0x95a0ab),
    thumb_line: hex(0x4e5a67),
    checker_a: hex(0x20262e),
    checker_b: hex(0x28303a),

    shadow_card: shadow(1, 2, 0, rgba(0, 0, 0, 0.40)),
    shadow: shadow(8, 24, -8, rgba(0, 0, 0, 0.6)),
    shadow_lg: shadow(24, 60, -20, rgba(0, 0, 0, 0.75)),
    dark: true,
};

pub const R_SM: u8 = 4;
pub const R: u8 = 6;
pub const R_MD: u8 = 8;
pub const R_LG: u8 = 10;
pub const R_XL: u8 = 14;

/// The spacing scale (px): a 2/4/6/8/12/16/24 ladder. Gaps between related controls come from the
/// low end, panel padding and section breaks from the high end. Like a palette, a scale keeps steps
/// nothing has asked for yet.
#[allow(dead_code)]
pub mod space {
    pub const XXS: f32 = 2.0;
    pub const XS: f32 = 4.0;
    pub const SM: f32 = 6.0;
    pub const MD: f32 = 8.0;
    pub const LG: f32 = 12.0;
    pub const XL: f32 = 16.0;
    pub const XXL: f32 = 24.0;

    /// Every step, ascending.
    pub const SCALE: [f32; 7] = [XXS, XS, SM, MD, LG, XL, XXL];

    /// Side-panel header (Files, Outline, Search, Git, History, To-dos, AI, ...): one height and one
    /// title inset for all of them, so switching panels never makes the title jump. Windows shorter
    /// than `COMPACT_WINDOW_H` give back four pixels of every header to the content below.
    pub const PANEL_HEADER_H: f32 = 32.0;
    pub const PANEL_HEADER_COMPACT_H: f32 = 28.0;
    pub const COMPACT_WINDOW_H: f32 = 560.0;
    /// Title inset from the panel's left edge, and the actions' inset from its right edge.
    pub const PANEL_INSET: f32 = LG;
    pub const PANEL_ACTIONS_INSET: f32 = MD;
    /// Gap between the header's action buttons.
    pub const PANEL_ACTIONS_GAP: f32 = XXS;

    /// The header's height in a window `window_h` tall.
    pub fn panel_header_h(window_h: f32) -> f32 {
        if window_h < COMPACT_WINDOW_H {
            PANEL_HEADER_COMPACT_H
        } else {
            PANEL_HEADER_H
        }
    }
}

/// Sizes shared by the controls of every bar: the PDF toolbar, the presenter's header and footer,
/// and the buttons themselves, so a pill beside a button is never a pixel off.
pub mod control {
    /// A compact control: `Size::Sm` buttons, pills and chips in a bar.
    pub const SM_H: f32 = 26.0;
    /// The default control, and the one primary action of a bar (End presentation).
    pub const MD_H: f32 = 30.0;
    /// A large control (`Size::Lg`).
    pub const LG_H: f32 = 38.0;
    /// The hairline between two groups of a bar and the room it takes (the line sits in the middle).
    pub const DIVIDER_H: f32 = 16.0;
    pub const DIVIDER_SLOT: f32 = 6.0;
    /// Space between the groups of a bar in a roomy and in a narrow bar, and between the buttons
    /// of one group.
    pub const GAP: f32 = 10.0;
    pub const GAP_NARROW: f32 = 6.0;
    pub const GAP_GROUP: f32 = 2.0;
    /// Bars narrower than this use `GAP_NARROW`.
    pub const NARROW_BAR_W: f32 = 620.0;

    /// The gap between groups in a bar `width` wide.
    pub fn gap(width: f32) -> f32 {
        if width <= NARROW_BAR_W {
            GAP_NARROW
        } else {
            GAP
        }
    }
}

/// Colours that deliberately do not follow the light/dark theme: the always-dark terminal box,
/// the editor's lint glyphs (CodeMirror's), and presentation-stage tools drawn on a slide.
pub mod fixed {
    use super::{Color32, hex, rgba};

    /// The command box in onboarding and PDF problems.
    pub mod terminal {
        use super::*;
        pub const BG: Color32 = hex(0x0f1418);
        pub const INK: Color32 = hex(0xd5dde3);
        pub const PROMPT: Color32 = hex(0x6c99bb);
        pub const BORDER: Color32 = hex(0x252f38);
        pub const BTN: Color32 = hex(0x1d252c);
        pub const BTN_HOVER: Color32 = hex(0x263039);
        pub const BTN_BORDER: Color32 = hex(0x2c343d);
        pub const BTN_OK: Color32 = hex(0x1b3b2b);
        pub const BTN_OK_BORDER: Color32 = hex(0x2f7a52);
    }

    /// The editor gutter's lint markers: `(fill, outline)` of the error circle, warning triangle
    /// and info square.
    pub const LINT_ERROR: (Color32, Color32) = (hex(0xff8877), hex(0xff4433));
    pub const LINT_WARNING: (Color32, Color32) = (hex(0xffee88), hex(0xffdd77));
    pub const LINT_INFO: (Color32, Color32) = (hex(0xaaaaff), hex(0x7777ee));

    /// The presentation stage: ink on a (white) slide, whatever the app theme.
    pub mod stage {
        use super::*;
        pub const PEN_CRIMSON: Color32 = hex(0xe83b3b);
        pub const PEN_SKY: Color32 = hex(0x1f8dd6);
        pub const PEN_AMBER: Color32 = hex(0xd97706);
        pub const PEN_EMERALD: Color32 = hex(0x1f8a5b);
        pub const LASER: Color32 = hex(0xe03b3b);
        /// A laser trail segment fades from this colour with alpha `a`.
        pub const fn laser_trail(a: u8) -> Color32 {
            Color32::from_rgba_unmultiplied_const(255, 56, 56, a)
        }
        pub const LASER_GLOW: Color32 = rgba(255, 45, 45, 0.216);
        pub const LASER_DOT: Color32 = rgba(255, 48, 48, 0.863);
        pub const LASER_CORE: Color32 = hex(0xffebeb);
        pub const SPOTLIGHT_SCRIM: Color32 = rgba(5, 8, 12, 0.647);
        pub const SPOTLIGHT_RING: Color32 = rgba(255, 255, 255, 0.765);
        /// The slide's hairline and ruled-grid lines.
        pub const SLIDE_EDGE: Color32 = rgba(16, 24, 32, 0.086);
        pub const SLIDE_GRID: Color32 = rgba(42, 113, 164, 0.133);
        pub const SLIDE_PAPER: Color32 = hex(0xffffff);
        /// Placeholder text on the audience view.
        pub const CAPTION: Color32 = Color32::from_gray(200);
    }
}

/// The 0.12 s hover and pop transitions.
pub const EASE_SECS: f32 = 0.12;

/// "Reduce motion" (Preferences): transitions and smooth scrolls happen at once.
static REDUCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn reduce_motion(ctx: &egui::Context, on: bool) {
    REDUCED.store(on, std::sync::atomic::Ordering::Relaxed);
    ctx.all_styles_mut(|s| s.animation_time = ease_secs());
}

pub fn reduced_motion() -> bool {
    REDUCED.load(std::sync::atomic::Ordering::Relaxed)
}

/// How long a transition takes: `EASE_SECS`, or none with Reduce motion on.
pub fn ease_secs() -> f32 {
    if reduced_motion() { 0.0 } else { EASE_SECS }
}

impl Palette {
    /// `--indent-guide` follows `--border-strong` in every theme.
    pub fn indent_guide(&self) -> Color32 {
        self.border_strong
    }

    /// `color-mix(in srgb, c pct%, transparent)`.
    pub fn mix(c: Color32, pct: f32) -> Color32 {
        c.gamma_multiply(pct / 100.0)
    }

    /// The modal scrim at another strength (`alpha` 0-255): lighter for a popover, heavier for a dialog.
    pub fn scrim_at(&self, alpha: u8) -> Color32 {
        let [r, g, b] = SCRIM_RGB;
        Color32::from_rgba_unmultiplied(r, g, b, alpha)
    }

    /// The fill at elevation `level`: 0 is the window ground, 1 a card, 2 a popover, 3 and up a modal.
    pub fn elevation(&self, level: u8) -> Color32 {
        match level {
            0 => self.app,
            1 => self.elevation_1,
            2 => self.elevation_2,
            _ => self.elevation_3,
        }
    }

    /// `::selection`, 28 % accent.
    pub fn selection(&self) -> Color32 {
        Self::mix(self.accent, 28.0)
    }
}

/// Font families. egui has no weights, so each weight the CSS uses is its own family.
pub mod font {
    use super::FontFamily;
    pub fn display() -> FontFamily {
        FontFamily::Name("display".into())
    }
    pub fn sans_500() -> FontFamily {
        FontFamily::Name("sans-500".into())
    }
    pub fn sans_600() -> FontFamily {
        FontFamily::Name("sans-600".into())
    }
    pub fn mono_500() -> FontFamily {
        FontFamily::Name("mono-500".into())
    }
}

/// Shared IBM Plex Sans 400 bytes (also reused by the SVG viewer's font database).
pub(crate) const IBM_PLEX_SANS_400: &[u8] =
    include_bytes!("../assets/fonts/ibm-plex-sans-latin-400.ttf");

/// The latin and latin-ext subsets the Svelte bundle ships. Glyphs outside them fall through to the
/// system fonts eframe's `system_fonts` feature adds.
const FONT_FILES: [(&str, &[u8]); 12] = [
    (
        "young-serif-latin-400",
        include_bytes!("../assets/fonts/young-serif-latin-400.ttf"),
    ),
    (
        "young-serif-latin-ext-400",
        include_bytes!("../assets/fonts/young-serif-latin-ext-400.ttf"),
    ),
    ("ibm-plex-sans-latin-400", IBM_PLEX_SANS_400),
    (
        "ibm-plex-sans-latin-ext-400",
        include_bytes!("../assets/fonts/ibm-plex-sans-latin-ext-400.ttf"),
    ),
    (
        "ibm-plex-sans-latin-500",
        include_bytes!("../assets/fonts/ibm-plex-sans-latin-500.ttf"),
    ),
    (
        "ibm-plex-sans-latin-ext-500",
        include_bytes!("../assets/fonts/ibm-plex-sans-latin-ext-500.ttf"),
    ),
    (
        "ibm-plex-sans-latin-600",
        include_bytes!("../assets/fonts/ibm-plex-sans-latin-600.ttf"),
    ),
    (
        "ibm-plex-sans-latin-ext-600",
        include_bytes!("../assets/fonts/ibm-plex-sans-latin-ext-600.ttf"),
    ),
    (
        "ibm-plex-mono-latin-400",
        include_bytes!("../assets/fonts/ibm-plex-mono-latin-400.ttf"),
    ),
    (
        "ibm-plex-mono-latin-ext-400",
        include_bytes!("../assets/fonts/ibm-plex-mono-latin-ext-400.ttf"),
    ),
    (
        "ibm-plex-mono-latin-500",
        include_bytes!("../assets/fonts/ibm-plex-mono-latin-500.ttf"),
    ),
    (
        "ibm-plex-mono-latin-ext-500",
        include_bytes!("../assets/fonts/ibm-plex-mono-latin-ext-500.ttf"),
    ),
];

pub fn install_fonts(ctx: &egui::Context) {
    ctx.set_fonts(definitions(&[]));
}

/// An editor font looked up on this computer: its name, its data if found, and the pass that
/// A system font loaded in the background for the editor, cached across frames.
#[derive(Clone)]
struct SystemFont {
    name: String,
    data: Option<Arc<FontData>>,
}

#[derive(Clone)]
enum FontSlot {
    Loading,
    Found(Arc<FontData>),
    Missing(std::time::Instant),
}

/// Maximum number of system font lookups retained in `font_cache` (`BUG-154`).
const MAX_FONT_CACHE_ENTRIES: usize = 32;

struct BoundedFontCache {
    entries: std::collections::HashMap<String, (u64, FontSlot)>,
    clock: u64,
    cap: usize,
}

impl BoundedFontCache {
    fn new(cap: usize) -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            clock: 0,
            cap: cap.max(1),
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut FontSlot> {
        if let Some((used, slot)) = self.entries.get_mut(key) {
            self.clock = self.clock.wrapping_add(1);
            *used = self.clock;
            Some(slot)
        } else {
            None
        }
    }

    fn insert(&mut self, key: String, slot: FontSlot) {
        self.clock = self.clock.wrapping_add(1);
        let now = self.clock;
        if let Some(entry) = self.entries.get_mut(&key) {
            *entry = (now, slot);
            return;
        }
        while self.entries.len() >= self.cap {
            // Prefer evicting settled entries (Found/Missing) over an in-flight Loading entry.
            let victim = self
                .entries
                .iter()
                .filter(|(_, (_, s))| !matches!(s, FontSlot::Loading))
                .min_by_key(|(_, (used, _))| *used)
                .or_else(|| self.entries.iter().min_by_key(|(_, (used, _))| *used))
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else { break };
            self.entries.remove(&victim);
        }
        self.entries.insert(key, (now, slot));
    }
}

type FontCache = std::sync::Arc<std::sync::Mutex<BoundedFontCache>>;

fn font_cache() -> &'static FontCache {
    static CACHE: std::sync::OnceLock<FontCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        std::sync::Arc::new(std::sync::Mutex::new(BoundedFontCache::new(
            MAX_FONT_CACHE_ENTRIES,
        )))
    })
}

/// The system font currently installed into `ctx`'s `FontDefinitions`, and the pass it was installed.
#[derive(Clone, Default)]
struct InstalledFont {
    name: Option<String>,
    pass: u64,
}

fn installed_font_id() -> egui::Id {
    egui::Id::unique("installed-editor-font")
}

/// The editor's font for the Font setting: Plex Mono ("plex"), the system's monospace ("system"),
/// or a named font when it is installed, with Plex Mono behind it for missing glyphs.
pub fn editor_family(ctx: &egui::Context, setting: &str) -> FontFamily {
    let setting = setting.trim();
    let pass = ctx.cumulative_pass_nr();
    let installed: InstalledFont = ctx
        .data(|d| d.get_temp(installed_font_id()))
        .unwrap_or_default();
    if setting == "plex" || setting.is_empty() {
        if installed.name.is_some() {
            ctx.set_fonts(definitions(&[]));
            ctx.data_mut(|d| {
                d.insert_temp(installed_font_id(), InstalledFont { name: None, pass });
            });
            ctx.request_repaint();
        }
        return FontFamily::Monospace;
    }
    let state = {
        let mut map = font_cache().lock().unwrap_or_else(|e| e.into_inner());
        match map.get_mut(setting).cloned() {
            Some(FontSlot::Missing(at)) if at.elapsed() >= std::time::Duration::from_secs(30) => {
                map.insert(setting.to_owned(), FontSlot::Loading);
                None
            }
            Some(slot) => Some(slot),
            None => {
                map.insert(setting.to_owned(), FontSlot::Loading);
                None
            }
        }
    };
    if state.is_none() {
        let name = setting.to_owned();
        let ctx_bg = ctx.clone();
        let queued = crate::jobs::submit(crate::jobs::Lane::Io, move || {
            let found = find_system_font(&name)
                .and_then(|path| lemmata_env::fs::read(path).ok())
                .map(|b| Arc::new(FontData::from_owned(b)));
            let slot = match found {
                Some(data) => FontSlot::Found(data),
                None => FontSlot::Missing(std::time::Instant::now()),
            };
            if let Ok(mut map) = font_cache().lock() {
                map.insert(name, slot);
            }
            ctx_bg.request_repaint();
        });
        if queued.is_err() {
            // The I/O queue is full: forget the pending mark so the next frame asks again.
            font_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entries
                .remove(setting);
            ctx.request_repaint();
        }
        return FontFamily::Monospace;
    }
    match state {
        Some(FontSlot::Found(data)) => {
            if installed.name.as_deref() == Some(setting) && pass > installed.pass {
                FontFamily::Name(format!("editor:{setting}").into())
            } else {
                if installed.name.as_deref() != Some(setting) {
                    let only = [SystemFont {
                        name: setting.to_owned(),
                        data: Some(data),
                    }];
                    ctx.set_fonts(definitions(&only));
                    ctx.data_mut(|d| {
                        d.insert_temp(
                            installed_font_id(),
                            InstalledFont {
                                name: Some(setting.to_owned()),
                                pass,
                            },
                        );
                    });
                    ctx.request_repaint();
                }
                FontFamily::Monospace
            }
        }
        _ => FontFamily::Monospace,
    }
}

/// Escapes a font family name for a Fontconfig `fc-match` pattern (`BUG-154`).
#[cfg(any(target_os = "linux", test))]
fn fontconfig_query(family: &str) -> Option<String> {
    let family = family.trim();
    if family.is_empty() {
        return None;
    }
    if family == "system" {
        return Some("monospace:weight=regular:slant=roman:width=normal".to_owned());
    }
    let mut escaped = String::with_capacity(family.len() + 36);
    for ch in family.chars() {
        if matches!(ch, '\\' | '-' | ':' | ',') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push_str(":weight=regular:slant=roman:width=normal");
    Some(escaped)
}

/// Scans `dirs` for the best matching regular face of `family`, rejecting blank/punctuation-only
/// queries and ranking Regular faces above Bold/Italic/Condensed variants (`BUG-154`).
fn find_font_in_dirs(family: &str, dirs: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    let family = family.trim();
    if family.is_empty() {
        return None;
    }
    let want: String = family
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    if want.is_empty() {
        return None;
    }
    const STRONG_VARIANT: &[&str] = &[
        "bold",
        "italic",
        "oblique",
        "slant",
        "condensed",
        "narrow",
        "compressed",
        "expanded",
        "extended",
        "semibold",
        "demibold",
        "extrabold",
        "ultrabold",
        "black",
        "heavy",
        "thin",
        "hairline",
        "ultralight",
        "extralight",
    ];
    const MILD_VARIANT: &[&str] = &["light", "medium", "book", "demi"];

    let mut best: Option<((u8, usize, String), std::path::PathBuf)> = None;
    for dir in dirs {
        let Ok(list) = std::fs::read_dir(dir) else {
            continue;
        };
        for f in list.flatten() {
            let path = f.path();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            if !["ttf", "otf", "ttc"].contains(&ext.as_str()) {
                continue;
            }
            let stem: String = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase();
            if stem.is_empty() {
                continue;
            }
            // Consolas is consola.ttf: the name may drop its last letter.
            let prefix_match = stem.starts_with(&want);
            let short_match = want.starts_with(&stem) && stem.len() + 1 >= want.len();
            if !(prefix_match || short_match) {
                continue;
            }
            let rest = stem.strip_prefix(&want).unwrap_or("");
            let has_strong = STRONG_VARIANT.iter().any(|kw| rest.contains(kw));
            let has_mild = MILD_VARIANT.iter().any(|kw| rest.contains(kw));
            let rank = if stem == want
                || rest == "regular"
                || rest == "roman"
                || rest == "normal"
                || short_match
            {
                0
            } else if !has_strong && !has_mild && rest.ends_with("regular") {
                1
            } else if !has_strong && !has_mild {
                2
            } else if !has_strong {
                3
            } else {
                4
            };
            let key = (rank, stem.len(), path.to_string_lossy().into_owned());
            if best.as_ref().is_none_or(|(k, _)| key < *k) {
                best = Some((key, path));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// Where a font family's regular face is on this computer, if anywhere.
fn find_system_font(family: &str) -> Option<std::path::PathBuf> {
    let family = family.trim();
    if family.is_empty() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let query = fontconfig_query(family)?;
        let out = std::process::Command::new("fc-match")
            .args(["-f", "%{file}\n%{family}", &query])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (file, families) = text.split_once('\n')?;
        // fc-match always answers; only a match by name counts for a named font.
        let named = family == "system"
            || families
                .split(',')
                .any(|f| f.trim().eq_ignore_ascii_case(family));
        return (named && !file.is_empty()).then(|| file.into());
    }
    #[allow(unreachable_code)]
    {
        let family = match family {
            "system" if cfg!(target_os = "macos") => "Menlo",
            "system" => "Consolas",
            f => f,
        };
        let mut dirs: Vec<std::path::PathBuf> = vec![
            "/System/Library/Fonts".into(),
            "/Library/Fonts".into(),
            "C:\\Windows\\Fonts".into(),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(std::path::Path::new(&home).join("Library/Fonts"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(std::path::Path::new(&local).join("Microsoft\\Windows\\Fonts"));
        }
        find_font_in_dirs(family, &dirs)
    }
}

/// The bundled fonts, and the editor fonts loaded from the system so far.
fn definitions(system: &[SystemFont]) -> FontDefinitions {
    let mut defs = FontDefinitions::empty();
    for (name, bytes) in FONT_FILES {
        defs.font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
    }
    let set = |defs: &mut FontDefinitions, family: FontFamily, font: &str, weight: u16| {
        defs.families.insert(
            family,
            vec![
                format!("{font}-latin-{weight}"),
                format!("{font}-latin-ext-{weight}"),
            ],
        );
    };
    set(&mut defs, FontFamily::Proportional, "ibm-plex-sans", 400);
    set(&mut defs, font::sans_500(), "ibm-plex-sans", 500);
    set(&mut defs, font::sans_600(), "ibm-plex-sans", 600);
    set(&mut defs, FontFamily::Monospace, "ibm-plex-mono", 400);
    set(&mut defs, font::mono_500(), "ibm-plex-mono", 500);
    set(&mut defs, font::display(), "young-serif", 400);
    for f in system {
        let Some(data) = &f.data else { continue };
        let key = format!("editor:{}", f.name);
        defs.font_data.insert(key.clone(), data.clone());
        let mut chain = vec![key.clone()];
        chain.extend(defs.families[&FontFamily::Monospace].iter().cloned());
        defs.families.insert(FontFamily::Name(key.into()), chain);
    }
    defs
}

/// The egui style for one theme: body text 13 px, controls as `.btn` and `.input`, menus as `.menu`.
/// Spinners and progress bars redraw about 30 times a second, not at the display's rate: a
/// build can run for minutes, and each frame costs CPU that the build could use.
pub const ANIMATION_FRAME: std::time::Duration = std::time::Duration::from_millis(33);

pub fn apply(ctx: &egui::Context, p: &Palette) {
    let mut visuals = if p.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.panel_fill = p.app;
    visuals.window_fill = p.surface;
    visuals.extreme_bg_color = p.surface;
    visuals.faint_bg_color = p.surface_2;
    visuals.code_bg_color = p.surface_3;
    visuals.override_text_color = Some(p.ink);
    visuals.hyperlink_color = p.accent;
    visuals.selection.bg_fill = p.selection();
    visuals.selection.stroke = Stroke::new(1.0, p.ink);
    visuals.error_fg_color = p.error;
    visuals.warn_fg_color = p.warn;
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.window_corner_radius = CornerRadius::same(R_LG);
    visuals.menu_corner_radius = CornerRadius::same(R_LG);
    visuals.window_shadow = p.shadow_lg;
    visuals.popup_shadow = p.shadow;

    let w = &mut visuals.widgets;
    for (state, fill, stroke) in [
        (&mut w.inactive, p.surface, p.border_strong),
        (&mut w.hovered, p.surface_2, p.faint),
        (&mut w.active, p.surface_3, p.faint),
        (&mut w.open, p.surface_3, p.border_strong),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, stroke);
        state.fg_stroke = Stroke::new(1.0, p.ink);
        state.corner_radius = CornerRadius::same(R);
        state.expansion = 0.0;
    }
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.ink);
    w.noninteractive.corner_radius = CornerRadius::same(R);

    let theme = if p.dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(theme);
    ctx.set_visuals_of(theme, visuals);
    ctx.all_styles_mut(|s| s.interaction.selectable_labels = false);
    ctx.style_mut_of(theme, |s| {
        // Labels are the interface's text, not a document: no I-beam over them, as in the
        // Svelte app. Text worth copying turns selection back on where it is drawn.
        s.interaction.selectable_labels = false;
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(13.0)),
            (TextStyle::Button, FontId::new(13.0, font::sans_500())),
            (TextStyle::Heading, FontId::new(14.0, font::sans_600())),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        s.spacing.button_padding = egui::vec2(12.0, 0.0);
        s.spacing.interact_size.y = 30.0;
        s.spacing.menu_margin = Margin::same(5);
        s.spacing.item_spacing = egui::vec2(6.0, 6.0);
        s.animation_time = ease_secs();
        // `scrollbar-width: thin`, no fading of the content at the edges.
        s.spacing.scroll = egui::style::ScrollStyle::thin();
        s.spacing.scroll.fade.strength = 0.0;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_match_redesign_spec() {
        assert_eq!(LIGHT.app, Color32::from_rgb(0xec, 0xee, 0xf1));
        assert_eq!(LIGHT.accent, Color32::from_rgb(0x2a, 0x71, 0xa4));
        assert_eq!(LIGHT.error, Color32::from_rgb(0xb8, 0x3c, 0x24));
        assert_eq!(DARK.app, Color32::from_rgb(0x0f, 0x14, 0x18));
        assert_eq!(DARK.rail_active, Color32::from_rgb(0x2a, 0x35, 0x40));
        assert_eq!(DARK.accent_text, Color32::from_rgb(0x7c, 0xbb, 0xe6));
    }

    /// WCAG AA contrast (>= 4.5:1) for every foreground/background text pair in both palettes.
    #[test]
    fn every_redesign_text_pair_meets_wcag_aa() {
        let lum = |c: Color32| {
            let f = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
        };
        let ratio = |a: Color32, b: Color32| {
            let (la, lb) = (lum(a), lum(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        };
        for (theme, p) in [("light", &LIGHT), ("dark", &DARK)] {
            let pairs: [(&str, Color32, &str, Color32); 33] = [
                ("ink", p.ink, "app", p.app),
                ("ink", p.ink, "surface", p.surface),
                ("ink", p.ink, "surface_2", p.surface_2),
                ("ink", p.ink, "surface_3", p.surface_3),
                ("ink", p.ink, "rail_active", p.rail_active),
                ("ink", p.ink, "segment_on", p.segment_on),
                ("ink_2", p.ink_2, "app", p.app),
                ("ink_2", p.ink_2, "surface", p.surface),
                ("ink_2", p.ink_2, "surface_2", p.surface_2),
                ("ink_2", p.ink_2, "rail_active", p.rail_active),
                ("muted", p.muted, "app", p.app),
                ("muted", p.muted, "surface", p.surface),
                ("muted", p.muted, "surface_2", p.surface_2),
                ("muted", p.muted, "rail_active", p.rail_active),
                ("faint", p.faint, "app", p.app),
                ("faint", p.faint, "surface", p.surface),
                ("faint", p.faint, "surface_2", p.surface_2),
                ("faint", p.faint, "surface_3", p.surface_3),
                ("faint", p.faint, "rail_active", p.rail_active),
                ("ok", p.ok, "app", p.app),
                ("ok", p.ok, "surface", p.surface),
                ("ok", p.ok, "ok_soft", p.ok_soft),
                ("warn", p.warn, "warn_soft", p.warn_soft),
                ("warn", p.warn, "surface", p.surface),
                ("error", p.error, "error_soft", p.error_soft),
                ("error", p.error, "surface", p.surface),
                ("error", p.error, "app", p.app),
                ("accent_text", p.accent_text, "accent_soft", p.accent_soft),
                ("accent_text", p.accent_text, "surface", p.surface),
                ("accent_text", p.accent_text, "app", p.app),
                ("accent_ink", p.accent_ink, "accent", p.accent),
                ("accent_ink", p.accent_ink, "error", p.error),
                ("code_comment", p.code_comment, "line_hl", p.line_hl),
            ];
            for (fg_n, fg, bg_n, bg) in pairs {
                let r = ratio(fg, bg);
                assert!(r >= 4.5, "{theme}: {fg_n} on {bg_n} = {r:.2}:1 (< 4.5)");
            }
        }
    }

    fn lum(c: Color32) -> f64 {
        let f = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }

    fn ratio(a: Color32, b: Color32) -> f64 {
        let (la, lb) = (lum(a), lum(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn elevation_rises_in_dark_and_stays_white_in_light() {
        assert_eq!(LIGHT.elevation(1), LIGHT.surface);
        assert_eq!(LIGHT.elevation(2), LIGHT.surface);
        assert_eq!(LIGHT.elevation(3), LIGHT.surface);
        assert_eq!(DARK.elevation(1), DARK.surface);
        assert_eq!(DARK.elevation(2), DARK.surface_2);
        assert_eq!(DARK.elevation(3), DARK.surface_3);
        assert!(lum(DARK.elevation(0)) < lum(DARK.elevation(1)));
        assert!(lum(DARK.elevation(1)) < lum(DARK.elevation(2)));
        assert!(lum(DARK.elevation(2)) < lum(DARK.elevation(3)));
        assert_eq!(DARK.elevation(9), DARK.elevation(3), "the top step caps");
    }

    /// Diagnostic marks must stand out from the editor ground in both themes (3:1, WCAG's bar for
    /// graphical objects), and the three severities must be told apart.
    #[test]
    fn diagnostic_tokens_read_on_the_editor_ground_and_differ() {
        for (name, p) in [("light", &LIGHT), ("dark", &DARK)] {
            for (tok, c) in [
                ("diag_error", p.diag_error),
                ("diag_warning", p.diag_warning),
                ("diag_info", p.diag_info),
            ] {
                let r = ratio(c, p.surface);
                assert!(r >= 3.0, "{name}: {tok} on surface = {r:.2}:1 (< 3)");
            }
            assert_ne!(p.diag_error, p.diag_warning, "{name}");
            assert_ne!(p.diag_warning, p.diag_info, "{name}");
            assert_ne!(p.diag_error, p.diag_info, "{name}");
        }
    }

    #[test]
    fn highlight_and_diff_tokens_are_translucent_so_text_shows_through() {
        for (name, p) in [("light", &LIGHT), ("dark", &DARK)] {
            for (tok, c) in [
                ("hl_selection_match", p.hl_selection_match),
                ("hl_comment", p.hl_comment),
                ("hl_comment_active", p.hl_comment_active),
                ("hl_hit", p.hl_hit),
                ("hl_hit_current", p.hl_hit_current),
                ("diff_removed", p.diff_removed),
                ("diff_added", p.diff_added),
                ("scrim", p.scrim),
            ] {
                assert!(c.a() > 0 && c.a() < 200, "{name}: {tok} alpha {}", c.a());
            }
            assert!(p.hl_comment_active.a() > p.hl_comment.a(), "{name}");
            assert!(p.hl_hit_current.a() > p.hl_hit.a(), "{name}");
        }
    }

    #[test]
    fn scrim_strengths_keep_the_hue_and_change_only_the_alpha() {
        for p in [&LIGHT, &DARK] {
            let soft = p.scrim_at(48);
            assert_eq!(soft.a(), 48);
            assert_eq!(
                soft,
                Color32::from_rgba_unmultiplied(12, 17, 22, 48),
                "the 4.6 modal scrim, unchanged"
            );
            assert_eq!(p.scrim, Color32::from_rgba_unmultiplied(12, 17, 22, 92));
            assert!(p.scrim_at(107).a() > p.scrim_at(48).a());
        }
    }

    /// The pieces drawn from tokens differ between the two themes where the ground does.
    #[test]
    fn grounds_follow_the_theme() {
        assert_ne!(LIGHT.checker_a, DARK.checker_a);
        assert_ne!(LIGHT.checker_a, LIGHT.checker_b, "the squares differ");
        assert_ne!(DARK.checker_a, DARK.checker_b, "the squares differ");
        assert_eq!(LIGHT.page_paper, Color32::WHITE);
        assert_eq!(DARK.page_paper, DARK.surface);
        for p in [&LIGHT, &DARK] {
            assert!(ratio(p.thumb_title, p.page_paper) >= 1.8, "title bar shows");
            assert!(ratio(p.thumb_line, p.page_paper) >= 1.2, "text lines show");
            assert!(ratio(p.cm_edge, p.cm_field) >= 1.5, "find-bar edge shows");
        }
    }

    #[test]
    fn the_spacing_and_radius_scales_ascend() {
        assert!(space::SCALE.windows(2).all(|w| w[0] < w[1]));
        let radii = [R_SM, R, R_MD, R_LG, R_XL];
        assert!(radii.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn panel_headers_give_back_height_in_short_windows() {
        assert_eq!(space::panel_header_h(900.0), space::PANEL_HEADER_H);
        assert_eq!(space::panel_header_h(560.0), space::PANEL_HEADER_H);
        assert_eq!(space::panel_header_h(559.0), space::PANEL_HEADER_COMPACT_H);
        assert_eq!(space::panel_header_h(360.0), space::PANEL_HEADER_COMPACT_H);
        // The small ghost buttons in the header still fit its compact height.
        const { assert!(space::PANEL_HEADER_COMPACT_H >= 26.0) };
    }

    /// The point of the semantic tokens: product code names a role, not a colour. No source file
    /// outside `theme.rs` may spell a literal colour (derived ones, from a palette field, are fine).
    #[test]
    fn no_hardcoded_colour_literals_outside_the_theme() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk(&src, &mut files);
        assert!(files.len() > 50, "found the source tree");
        let mut offenders = Vec::new();
        for file in files {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            if name == "theme.rs" || name == "tests.rs" || name == "testing.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap();
            for (n, line) in code.lines().enumerate() {
                let literal = |needle: &str| {
                    line.match_indices(needle).any(|(i, _)| {
                        line[i + needle.len()..]
                            .trim_start()
                            .starts_with(|c: char| c.is_ascii_digit())
                    })
                };
                if literal("Color32::from_rgb(")
                    || literal("Color32::from_gray(")
                    || literal("Color32::from_rgba_unmultiplied(")
                {
                    offenders.push(format!("{}:{}", file.display(), n + 1));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "literal colours outside theme.rs (use a Palette token or theme::fixed): {offenders:#?}"
        );
    }

    #[test]
    fn bug154_find_system_font_rejects_whitespace_and_prefers_regular_faces() {
        let tmp = crate::testing::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        for name in [
            "JetBrainsMono-Bold.ttf",
            "JetBrainsMono-Italic.ttf",
            "JetBrainsMono-Condensed.ttf",
            "JetBrainsMono-Light.ttf",
            "JetBrainsMono-Regular.ttf",
            "consolab.ttf",
            "consolai.ttf",
            "consola.ttf",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let dirs = [dir.clone()];
        assert_eq!(find_font_in_dirs("", &dirs), None);
        assert_eq!(find_font_in_dirs("   \t ", &dirs), None);
        assert_eq!(find_font_in_dirs("---", &dirs), None);
        assert_eq!(find_system_font("   "), None);
        assert_eq!(fontconfig_query("   "), None);
        assert_eq!(
            fontconfig_query("system").as_deref(),
            Some("monospace:weight=regular:slant=roman:width=normal")
        );
        assert_eq!(
            fontconfig_query("JetBrains Mono").as_deref(),
            Some("JetBrains Mono:weight=regular:slant=roman:width=normal")
        );
        assert_eq!(
            find_font_in_dirs("JetBrains Mono", &dirs),
            Some(dir.join("JetBrainsMono-Regular.ttf"))
        );
        assert_eq!(
            find_font_in_dirs("Consolas", &dirs),
            Some(dir.join("consola.ttf"))
        );
    }

    #[test]
    fn bug154_bounded_font_cache_evicts_least_recently_used() {
        let mut cache = BoundedFontCache::new(3);
        let missing = || FontSlot::Missing(std::time::Instant::now());
        cache.insert("a".into(), missing());
        cache.insert("b".into(), missing());
        cache.insert("c".into(), missing());
        // Touch "a" so "b" becomes the least recently used entry.
        assert!(cache.get_mut("a").is_some());
        cache.insert("d".into(), missing());
        assert_eq!(cache.entries.len(), 3);
        assert!(cache.entries.contains_key("a"));
        assert!(!cache.entries.contains_key("b"));
        assert!(cache.entries.contains_key("c"));
        assert!(cache.entries.contains_key("d"));
    }
}
