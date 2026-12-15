//! Pure data models, timers, geometry helpers, `.tex` speaker-note extraction, and persistence
//! for Lemmata's presentation & presenter view.

use crate::theme;
use eframe::egui::{Color32, Pos2, Rect, pos2};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

/// Relative path inside a project where presenter notes, annotations, and layout are saved.
/// Never touches the user's `.tex` files.
pub const PRESENTER_FILE: &str = ".lemmata/presenter.json";

/// Which part of a page to show: Beamer's "show notes on second screen=right" puts the slide on
/// the left half of each page and its notes on the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Full,
    Left,
    Right,
}

/// Slides are 4:3 (1.33) or 16:9 (1.78); with notes beside them the page is about twice that
/// (2.66 or 3.56). A plausible range keeps wide posters and other non-Beamer pages from being
/// split into slide + bogus notes halves.
pub fn has_notes_page(width: f32, height: f32) -> bool {
    height > 0.0 && {
        let ratio = width / height;
        (2.4..=4.0).contains(&ratio)
    }
}

/// Where the slide and the notes are on a page (with optional swap for `second screen=left`).
pub fn regions_swapped(width: f32, height: f32, swap: bool) -> (Region, Option<Region>) {
    if has_notes_page(width, height) {
        if swap {
            (Region::Right, Some(Region::Left))
        } else {
            (Region::Left, Some(Region::Right))
        }
    } else {
        (Region::Full, None)
    }
}

/// Where the slide and the notes are on a page (Beamer default: notes on right).
#[cfg(test)]
pub fn regions(width: f32, height: f32) -> (Region, Option<Region>) {
    regions_swapped(width, height, false)
}

/// The size of a region of a page and where it starts, in the page's own units.
pub fn region_size(width: f32, height: f32, region: Region) -> (f32, f32, f32) {
    match region {
        Region::Full => (width, height, 0.0),
        Region::Left => (width / 2.0, height, 0.0),
        Region::Right => (width / 2.0, height, width / 2.0),
    }
}

/// The scale that fits a region into a box without cutting it off.
pub fn fit_scale(w: f32, h: f32, box_w: f32, box_h: f32) -> f32 {
    if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
        1.0
    } else if !box_w.is_finite() || !box_h.is_finite() {
        0.0
    } else {
        (box_w.max(0.0) / w).min(box_h.max(0.0) / h)
    }
}

/// 83 -> "1:23", 3725 -> "1:02:05".
pub fn format_elapsed(seconds: f64) -> String {
    let s = seconds.max(0.0).floor() as u64;
    let (h, m, ss) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{ss:02}")
    } else {
        format!("{m}:{ss:02}")
    }
}

/// Formats remaining time when a target talk duration is set:
/// positive -> "14:20", zero -> "0:00", overtime (`<= -1.0s`) -> "+0:01", "+1:05".
pub fn format_remaining(remaining_seconds: f64) -> String {
    if remaining_seconds <= -1.0 {
        format!("+{}", format_elapsed(-remaining_seconds))
    } else {
        format_elapsed(remaining_seconds.max(0.0))
    }
}

/// Keeps a slide number (1-based) inside the document.
pub fn clamp_page(page: f64, total: usize) -> usize {
    let p = if page.is_nan() { 1.0 } else { page.round() };
    (p.max(1.0) as usize).min(total.max(1))
}

/// Maps a screen point inside `slide_rect` into normalized slide coordinates `[0, 1] x [0, 1]`.
pub fn to_norm(pos: Pos2, slide_rect: Rect) -> Option<[f32; 2]> {
    if slide_rect.width() <= 0.0 || slide_rect.height() <= 0.0 || !slide_rect.contains(pos) {
        return None;
    }
    let u = ((pos.x - slide_rect.left()) / slide_rect.width()).clamp(0.0, 1.0);
    let v = ((pos.y - slide_rect.top()) / slide_rect.height()).clamp(0.0, 1.0);
    Some([u, v])
}

/// Maps normalized slide coordinates `[0, 1] x [0, 1]` back into a display rect.
pub fn from_norm(uv: [f32; 2], slide_rect: Rect) -> Pos2 {
    pos2(
        slide_rect.left() + uv[0].clamp(0.0, 1.0) * slide_rect.width(),
        slide_rect.top() + uv[1].clamp(0.0, 1.0) * slide_rect.height(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceState {
    Idle,
    OnPace,
    Warning,
    Overtime,
}

#[derive(Default)]
pub struct Timer {
    pub started: Option<Instant>,
    pub running: bool,
    carried: f64,
}

impl Timer {
    pub fn elapsed(&self) -> f64 {
        self.carried
            + if self.running {
                self.started.map_or(0.0, |s| s.elapsed().as_secs_f64())
            } else {
                0.0
            }
    }

    /// Start, pause or resume.
    pub fn toggle(&mut self) {
        if self.running {
            self.carried = self.elapsed();
            self.running = false;
        } else {
            self.started = Some(Instant::now());
            self.running = true;
        }
    }

    pub fn reset(&mut self) {
        self.carried = 0.0;
        // Paused: back to "Start", not "Resume" at 0:00.
        self.started = self.running.then(Instant::now);
    }

    /// Pacing status relative to an optional target duration in minutes.
    pub fn pace(&self, target_minutes: Option<u32>) -> PaceState {
        let Some(mins) = target_minutes.filter(|&m| m > 0) else {
            return if self.running {
                PaceState::OnPace
            } else {
                PaceState::Idle
            };
        };
        let target = mins as f64 * 60.0;
        let elapsed = self.elapsed();
        if !self.running && elapsed < 0.5 {
            return PaceState::Idle;
        }
        let rem = target - elapsed;
        if rem <= -1.0 {
            PaceState::Overtime
        } else if rem <= (target * 0.15).max(120.0).min(target * 0.5) {
            PaceState::Warning
        } else {
            PaceState::OnPace
        }
    }
}

/// What the presenter's timer shows: the big readout, what it is counting, and how far through the
/// talk it is. Pure so the elapsed and countdown readings (and overtime) are checked without a UI.
#[derive(Clone, Debug, PartialEq)]
pub struct TimerReadout {
    pub text: String,
    /// "ELAPSED", "REMAINING" or "OVERTIME": the word under the digits.
    pub caption: &'static str,
    /// The share of the target time used, 0..=1; `None` without a target.
    pub progress: Option<f32>,
}

/// The reading for `elapsed` seconds. A countdown needs a target talk length; without one the
/// timer can only count up.
pub fn timer_readout(elapsed: f64, target_minutes: Option<u32>, countdown: bool) -> TimerReadout {
    let target = target_minutes
        .filter(|&m| m > 0)
        .map(|m| f64::from(m) * 60.0);
    let progress = target.map(|t| (elapsed / t).clamp(0.0, 1.0) as f32);
    match (countdown, target) {
        (true, Some(t)) => {
            let remaining = t - elapsed;
            TimerReadout {
                text: format_remaining(remaining),
                caption: if remaining <= -1.0 {
                    "OVERTIME"
                } else {
                    "REMAINING"
                },
                progress,
            }
        }
        _ => TimerReadout {
            text: format_elapsed(elapsed),
            caption: "ELAPSED",
            progress,
        },
    }
}

/// A bigger or smaller speaker-notes text, one step (2 pt) at a time between 13 and 28 pt.
pub const NOTES_FONT_MIN: f32 = 13.0;
pub const NOTES_FONT_MAX: f32 = 28.0;

pub fn step_notes_font(current: f32, larger: bool) -> f32 {
    let next = if larger { current + 2.0 } else { current - 2.0 };
    next.clamp(NOTES_FONT_MIN, NOTES_FONT_MAX)
}

/// The height of the next-slide preview that hugs a slide of `aspect` (width / height) in a
/// column `width` wide, never taller than `max_h`, and never shorter than a thumbnail can read.
pub fn next_preview_height(width: f32, max_h: f32, aspect: f32) -> f32 {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect.clamp(0.4, 4.0)
    } else {
        4.0 / 3.0
    };
    // The slide is drawn with 8 px of paper around it.
    let h = (width - 16.0).max(1.0) / aspect + 16.0;
    h.clamp(80.0_f32.min(max_h), max_h.max(0.0))
}

/// Audience screen blanking / hold modes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenMode {
    #[default]
    Normal,
    Blackout,
    Whiteout,
}

/// Interactive stage tool synced between presenter preview and audience screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StageTool {
    #[default]
    None,
    Laser,
    Spotlight,
    Zoom,
    Pen,
    Highlighter,
}

/// One entry in the presentation's logical slide sequence: either a compiled PDF page or an
/// inserted blank whiteboard slide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeckItem {
    /// 0-based page index into the compiled PDF.
    Pdf(usize),
    /// Unique 1-based identifier into `PresenterStore::whiteboards`.
    Whiteboard(usize),
}

/// Persisted timing analytics from a presentation rehearsal (`WF-8`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RehearsalSummary {
    pub total_secs: u64,
    pub target_minutes: Option<u32>,
    pub slide_secs: BTreeMap<usize, u64>,
}

impl RehearsalSummary {
    /// Returns up to `limit` slides as `(page_1based, actual_secs, budget_secs)`:
    /// - When `target_minutes` is `Some(m)` with `m > 0`, computes a per-slide budget
    ///   `m * 60 / slide_count` and returns slides exceeding that budget sorted by worst
    ///   overrun (`actual_secs - budget_secs`) descending.
    /// - When `target_minutes` is `None` (or `Some(0)`), returns the longest timed slides
    ///   (`actual_secs > 0`) sorted by `actual_secs` descending with `budget_secs == 0`.
    pub fn top_over_budget(&self, limit: usize) -> Vec<(usize, u64, u64)> {
        if limit == 0 || self.slide_secs.is_empty() {
            return Vec::new();
        }
        let target_secs = self
            .target_minutes
            .filter(|&m| m > 0)
            .map(|m| u64::from(m) * 60);
        let mut rows: Vec<(usize, u64, u64)> = if let Some(total_budget) = target_secs {
            let count = self.slide_secs.len().max(1) as u64;
            let budget = (total_budget / count).max(1);
            self.slide_secs
                .iter()
                .filter_map(|(&page, &actual)| (actual > budget).then_some((page, actual, budget)))
                .collect()
        } else {
            self.slide_secs
                .iter()
                .filter_map(|(&page, &actual)| (actual > 0).then_some((page, actual, 0)))
                .collect()
        };
        rows.sort_by(|a, b| {
            let over_a = a.1.saturating_sub(a.2);
            let over_b = b.1.saturating_sub(b.2);
            over_b
                .cmp(&over_a)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.0.cmp(&b.0))
        });
        rows.truncate(limit);
        rows
    }
}

/// High-contrast ink colors readable on both light and dark Beamer themes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PenColor {
    #[default]
    Crimson,
    Sky,
    Amber,
    Emerald,
}

impl PenColor {
    pub const ALL: [PenColor; 4] = [
        PenColor::Crimson,
        PenColor::Sky,
        PenColor::Amber,
        PenColor::Emerald,
    ];

    pub fn color32(self) -> Color32 {
        match self {
            PenColor::Crimson => theme::fixed::stage::PEN_CRIMSON,
            PenColor::Sky => theme::fixed::stage::PEN_SKY,
            PenColor::Amber => theme::fixed::stage::PEN_AMBER,
            PenColor::Emerald => theme::fixed::stage::PEN_EMERALD,
        }
    }

    pub fn rgb_f32(self) -> (f32, f32, f32) {
        let c = self.color32();
        (
            c.r() as f32 / 255.0,
            c.g() as f32 / 255.0,
            c.b() as f32 / 255.0,
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            PenColor::Crimson => "Red ink",
            PenColor::Sky => "Blue ink",
            PenColor::Amber => "Amber ink",
            PenColor::Emerald => "Green ink",
        }
    }
}

/// Three basic stroke thicknesses for Pen and Highlighter, persisted independently per tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StrokeSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl StrokeSize {
    pub const ALL: [StrokeSize; 3] = [StrokeSize::Small, StrokeSize::Medium, StrokeSize::Large];

    /// Relative pen width as a fraction of slide height.
    pub fn pen_width(self) -> f32 {
        match self {
            StrokeSize::Small => 0.0034,
            StrokeSize::Medium => 0.0058,
            StrokeSize::Large => 0.0100,
        }
    }

    /// Relative highlighter width as a fraction of slide height.
    pub fn highlighter_width(self) -> f32 {
        match self {
            StrokeSize::Small => 0.014,
            StrokeSize::Medium => 0.024,
            StrokeSize::Large => 0.038,
        }
    }

    /// Visual indicator dot radius (in UI points) for the 3-dot thickness picker.
    pub fn dot_radius(self) -> f32 {
        match self {
            StrokeSize::Small => 2.4,
            StrokeSize::Medium => 4.2,
            StrokeSize::Large => 6.2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StrokeSize::Small => "Fine stroke",
            StrokeSize::Medium => "Medium stroke",
            StrokeSize::Large => "Bold stroke",
        }
    }

    pub fn step(self, delta: isize) -> Self {
        let idx = match self {
            StrokeSize::Small => 0isize,
            StrokeSize::Medium => 1,
            StrokeSize::Large => 2,
        };
        match (idx + delta).clamp(0, 2) {
            0 => StrokeSize::Small,
            1 => StrokeSize::Medium,
            _ => StrokeSize::Large,
        }
    }
}

/// One freehand or straight-line annotation stroke in slide-normalized `[0, 1] x [0, 1]` coords.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrokePath {
    pub color: PenColor,
    /// Relative stroke width as a fraction of slide height (e.g. `0.0055` pen, `0.022` highlighter).
    pub width: f32,
    /// When true, renders as a translucent highlighter that keeps text beneath legible.
    #[serde(default)]
    pub highlighter: bool,
    pub points: Vec<[f32; 2]>,
}

/// An inserted blank drawable whiteboard slide anchored after a 1-based PDF page (`0` = before 1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WhiteboardSlide {
    pub id: usize,
    pub after_pdf_page: usize,
    #[serde(default)]
    pub grid: bool,
    #[serde(default)]
    pub strokes: Vec<StrokePath>,
}

fn default_true() -> bool {
    true
}

fn default_notes_width() -> f32 {
    0.24
}

fn default_next_width() -> f32 {
    0.20
}

/// Persistent presenter state stored in `<project>/.lemmata/presenter.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresenterStore {
    pub target_minutes: Option<u32>,
    pub countdown: bool,
    pub notes_font_size: f32,
    pub split_x: f32,
    pub split_y: f32,
    /// `None` = automatic (open when the deck has speaker notes or Beamer notes, hidden otherwise).
    pub show_notes: Option<bool>,
    #[serde(default = "default_true")]
    pub show_next: bool,
    #[serde(default = "default_notes_width")]
    pub notes_width: f32,
    #[serde(default = "default_next_width")]
    pub next_width: f32,
    /// When true, puts Speaker notes on the right and Next slide on the left.
    pub notes_on_right: bool,
    /// When true, renders the presenter console in dark mode even while Lemmata is in light mode.
    pub force_dark: bool,
    pub filmstrip: bool,
    pub swap_notes_half: bool,
    #[serde(default)]
    pub pen_size: StrokeSize,
    #[serde(default)]
    pub highlighter_size: StrokeSize,
    /// 1-based PDF slide number -> speaker notes text.
    pub notes: BTreeMap<usize, String>,
    /// 1-based PDF slide number -> drawn ink/highlighter strokes.
    pub annotations: BTreeMap<usize, Vec<StrokePath>>,
    /// Inserted blank whiteboard slides (ordered by insertion, anchored after a PDF page).
    #[serde(default)]
    pub whiteboards: Vec<WhiteboardSlide>,
    /// Persisted unswapped fullscreen state of the presenter console window (`WF-8`).
    #[serde(default)]
    pub presenter_fullscreen: bool,
    /// Persisted unswapped inner size `[width, height]` of the presenter console window (`WF-8`).
    #[serde(default)]
    pub presenter_inner_size: Option<[f32; 2]>,
    /// Rehearsal timing analytics from the most recent timed session (`WF-8`).
    #[serde(default)]
    pub last_rehearsal: Option<RehearsalSummary>,
    /// True if an existing `.lemmata/presenter.json` failed to parse; prevents silent overwrite.
    #[serde(skip)]
    pub load_failed: bool,
}

impl Default for PresenterStore {
    fn default() -> Self {
        Self {
            target_minutes: None,
            countdown: false,
            notes_font_size: 16.0,
            split_x: 0.62,
            split_y: 0.42,
            show_notes: None,
            show_next: true,
            notes_width: default_notes_width(),
            next_width: default_next_width(),
            notes_on_right: false,
            force_dark: false,
            filmstrip: false,
            swap_notes_half: false,
            pen_size: StrokeSize::Medium,
            highlighter_size: StrokeSize::Medium,
            notes: BTreeMap::new(),
            annotations: BTreeMap::new(),
            whiteboards: Vec::new(),
            presenter_fullscreen: false,
            presenter_inner_size: None,
            last_rehearsal: None,
            load_failed: false,
        }
    }
}

impl PresenterStore {
    pub fn load(project_root: &Path) -> Self {
        let path = project_root.join(PRESENTER_FILE);
        // Only a missing file is a normal first run. Any other read error (permissions,
        // I/O, non-UTF-8) must set `load_failed` so the next save does not overwrite notes/ink.
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(_) => {
                return Self {
                    load_failed: true,
                    ..Self::default()
                };
            }
        };
        let mut store: Self = match serde_json::from_str(&raw) {
            Ok(s) => s,
            Err(_) => {
                return Self {
                    load_failed: !raw.trim().is_empty(),
                    ..Self::default()
                };
            }
        };
        store.notes_font_size = store.notes_font_size.clamp(13.0, 28.0);
        store.split_x = store.split_x.clamp(0.38, 0.78);
        store.split_y = store.split_y.clamp(0.22, 0.72);
        store.notes_width = store.notes_width.clamp(0.16, 0.40);
        store.next_width = store.next_width.clamp(0.14, 0.36);
        store.presenter_inner_size = store.presenter_inner_size.and_then(|[w, h]| {
            (w.is_finite() && h.is_finite() && w >= 320.0 && h >= 240.0)
                .then(|| [w.clamp(480.0, 7680.0), h.clamp(320.0, 4320.0)])
        });
        store
    }

    pub fn save(&self, project_root: &Path) -> Result<(), String> {
        if self.load_failed {
            return Err(
                "Skipped overwriting malformed .lemmata/presenter.json to preserve existing data."
                    .into(),
            );
        }
        let path = project_root.join(PRESENTER_FILE);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        lemmata_env::fs::write_atomic(&path, body.as_bytes())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn annotated_slide_count(&self) -> usize {
        self.annotations.values().filter(|v| !v.is_empty()).count()
            + self
                .whiteboards
                .iter()
                .filter(|w| !w.strokes.is_empty())
                .count()
    }

    pub fn has_any_custom_notes(&self) -> bool {
        self.notes.values().any(|s| !s.trim().is_empty())
    }

    /// Builds the ordered logical deck of PDF pages interleaved with inserted whiteboard slides.
    pub fn build_deck(&self, pdf_pages: usize) -> Vec<DeckItem> {
        let mut out = Vec::with_capacity(pdf_pages + self.whiteboards.len());
        for wb in &self.whiteboards {
            if wb.after_pdf_page == 0 {
                out.push(DeckItem::Whiteboard(wb.id));
            }
        }
        for page_idx in 0..pdf_pages {
            out.push(DeckItem::Pdf(page_idx));
            let pdf_num = page_idx + 1;
            for wb in &self.whiteboards {
                if wb.after_pdf_page == pdf_num {
                    out.push(DeckItem::Whiteboard(wb.id));
                }
            }
        }
        // Any whiteboard anchored past the current PDF page count (e.g. after deck shortened)
        // stays reachable at the end rather than disappearing.
        if pdf_pages > 0 {
            for wb in &self.whiteboards {
                if wb.after_pdf_page > pdf_pages {
                    out.push(DeckItem::Whiteboard(wb.id));
                }
            }
        }
        out
    }

    pub fn whiteboard(&self, id: usize) -> Option<&WhiteboardSlide> {
        self.whiteboards.iter().find(|w| w.id == id)
    }

    pub fn whiteboard_mut(&mut self, id: usize) -> Option<&mut WhiteboardSlide> {
        self.whiteboards.iter_mut().find(|w| w.id == id)
    }

    pub fn next_whiteboard_id(&self) -> usize {
        self.whiteboards.iter().map(|w| w.id).max().unwrap_or(0) + 1
    }
}

/// Moves frame-numbered notes (from [`extract_tex_notes`]) onto every PDF page their frame
/// produced, using the `\beamer@framepages{first}{last}` lines Beamer writes to `<job>.nav`, so
/// notes stay on their frame after overlays. Without a usable `.nav`, frame numbers stand in.
/// shortcut: frames are matched by order, so a `\begin{frame}` that makes several frames
/// (`\AtBeginSection`, `allowframebreaks`) or `\againframe` shifts later notes; match on frame
/// labels or titles if that gets reported.
pub fn notes_by_page(notes: BTreeMap<usize, String>, nav: Option<&str>) -> BTreeMap<usize, String> {
    let frames: Vec<(usize, usize)> = nav
        .unwrap_or("")
        .lines()
        .filter_map(|l| {
            let (first, rest) = l.split_once("\\beamer@framepages {")?.1.split_once("}{")?;
            let last = rest.split_once('}')?.0;
            Some((first.trim().parse().ok()?, last.trim().parse().ok()?))
        })
        .collect();
    if frames.is_empty() {
        return notes;
    }
    let mut out = BTreeMap::new();
    for (frame, text) in notes {
        let Some(&(first, last)) = frame.checked_sub(1).and_then(|i| frames.get(i)) else {
            continue; // the .nav predates this frame; it shows after the next build
        };
        for page in first..=last.min(first + 1000) {
            out.insert(page, text.clone());
        }
    }
    out
}

/// Lightweight parser that extracts Beamer `\note{...}` commands and `% NOTE:` comments
/// grouped by `\begin{frame}...\end{frame}` (1-based frame index). Used to pre-seed
/// speaker notes when a deck does not yet have saved presenter notes.
pub fn extract_tex_notes(source: &str) -> BTreeMap<usize, String> {
    let mut out = BTreeMap::new();
    let mut frame_idx = 0usize;
    let mut in_frame = false;
    let mut current: Vec<String> = Vec::new();
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    // Inside a verbatim-like environment nothing is a command or a comment.
    let mut verbatim_env: Option<&'static str> = None;
    const VERBATIM_ENVS: [&str; 6] = [
        "verbatim",
        "Verbatim",
        "lstlisting",
        "minted",
        "alltt",
        "comment",
    ];

    let flush = |idx: usize, buf: &mut Vec<String>, map: &mut BTreeMap<usize, String>| {
        if idx > 0 && !buf.is_empty() {
            let text = buf.join("\n").trim().to_owned();
            if !text.is_empty() {
                map.entry(idx)
                    .and_modify(|e| {
                        e.push('\n');
                        e.push_str(&text);
                    })
                    .or_insert(text);
            }
        }
        buf.clear();
    };

    while pos < bytes.len() {
        let rest = &source[pos..];
        if let Some(env) = verbatim_env {
            if rest.starts_with("\\end{")
                && rest[5..].starts_with(env)
                && rest.as_bytes().get(5 + env.len()) == Some(&b'}')
            {
                pos += 5 + env.len() + 1;
                verbatim_env = None;
            } else {
                pos += source[pos..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if rest.starts_with("\\begin{")
            && let Some(env) = VERBATIM_ENVS.into_iter().find(|env| {
                rest[7..].starts_with(env) && rest.as_bytes().get(7 + env.len()) == Some(&b'}')
            })
        {
            pos += 7 + env.len() + 1;
            verbatim_env = Some(env);
            continue;
        }
        if rest.starts_with("\\begin{frame}") {
            flush(frame_idx, &mut current, &mut out);
            frame_idx += 1;
            in_frame = true;
            pos += "\\begin{frame}".len();
            continue;
        }
        if rest.starts_with("\\end{frame}") {
            flush(frame_idx, &mut current, &mut out);
            in_frame = false;
            pos += "\\end{frame}".len();
            continue;
        }
        if rest.starts_with("\\note")
            && !bytes
                .get(pos + "\\note".len())
                .is_some_and(u8::is_ascii_alphabetic)
        {
            let after_cmd = pos + "\\note".len();
            let mut cursor = after_cmd;
            // Skip optional overlay spec `<...>` and/or `[...]` in any order.
            loop {
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if cursor < bytes.len()
                    && bytes[cursor] == b'<'
                    && let Some(end) = source[cursor..].find('>')
                {
                    cursor += end + 1;
                    continue;
                }
                if cursor < bytes.len()
                    && bytes[cursor] == b'['
                    && let Some(end) = source[cursor..].find(']')
                {
                    cursor += end + 1;
                    continue;
                }
                break;
            }
            if cursor < bytes.len() && bytes[cursor] == b'{' {
                let start = cursor + 1;
                let mut depth = 1i32;
                let mut i = start;
                while i < bytes.len() && depth > 0 {
                    match bytes[i] {
                        b'\\' => {
                            i += 1;
                            if i < bytes.len() {
                                i += source[i..].chars().next().map_or(1, char::len_utf8);
                            }
                        }
                        b'{' => {
                            depth += 1;
                            i += 1;
                        }
                        b'}' => {
                            depth -= 1;
                            i += 1;
                        }
                        _ => i += source[i..].chars().next().map_or(1, char::len_utf8),
                    }
                }
                if depth == 0 {
                    let note = source[start..i - 1].trim();
                    if !note.is_empty() {
                        let target = if frame_idx == 0 { 1 } else { frame_idx };
                        if in_frame {
                            current.push(note.to_owned());
                        } else {
                            // \note{...} placed immediately after \end{frame} belongs to that frame.
                            out.entry(target)
                                .and_modify(|e| {
                                    e.push('\n');
                                    e.push_str(note);
                                })
                                .or_insert_with(|| note.to_owned());
                        }
                    }
                    pos = i;
                    continue;
                }
            }
        }
        // Skip escaped characters (such as `\%`, `\\`) so `\%` is not mistaken for a comment.
        if bytes[pos] == b'\\' {
            // `\verb|...|` / `\verb*|...|`: its body is literal, so a `%` or `\note` inside is
            // not a comment or command.
            if rest.starts_with("\\verb")
                && !bytes.get(pos + 5).is_some_and(u8::is_ascii_alphabetic)
            {
                let mut i = pos + 5;
                if bytes.get(i) == Some(&b'*') {
                    i += 1;
                }
                if i < bytes.len() {
                    let delim = bytes[i];
                    if let Some(end) = bytes[i + 1..].iter().position(|&b| b == delim) {
                        pos = i + 1 + end + 1;
                        continue;
                    }
                }
            }
            pos += 1;
            if pos < bytes.len() {
                pos += source[pos..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if bytes[pos] == b'%' {
            let line_end = source[pos..].find('\n').map_or(bytes.len(), |n| pos + n);
            let comment = source[pos + 1..line_end].trim();
            if let Some(note) = comment
                .strip_prefix("NOTE:")
                .or_else(|| comment.strip_prefix("note:"))
            {
                let trimmed = note.trim();
                if !trimmed.is_empty() && frame_idx > 0 {
                    if in_frame {
                        current.push(trimmed.to_owned());
                    } else {
                        out.entry(frame_idx)
                            .and_modify(|e| {
                                e.push('\n');
                                e.push_str(trimmed);
                            })
                            .or_insert_with(|| trimmed.to_owned());
                    }
                }
            }
            pos = line_end;
            continue;
        }
        pos += source[pos..].chars().next().map_or(1, char::len_utf8);
    }
    flush(frame_idx, &mut current, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_pages_are_told_apart() {
        assert!(!has_notes_page(455.0, 256.0));
        assert!(!has_notes_page(362.0, 272.0));
        assert!(has_notes_page(910.0, 256.0));
        assert!(has_notes_page(724.0, 272.0));
        assert!(!has_notes_page(595.0, 842.0));
        assert!(!has_notes_page(100.0, 0.0));
        assert_eq!(regions(910.0, 256.0), (Region::Left, Some(Region::Right)));
        assert_eq!(
            regions_swapped(910.0, 256.0, true),
            (Region::Right, Some(Region::Left))
        );
        assert_eq!(regions(455.0, 256.0), (Region::Full, None));
        assert_eq!(region_size(910.0, 256.0, Region::Left), (455.0, 256.0, 0.0));
        assert_eq!(
            region_size(910.0, 256.0, Region::Right),
            (455.0, 256.0, 455.0)
        );
        assert_eq!(region_size(455.0, 256.0, Region::Full), (455.0, 256.0, 0.0));
    }

    #[test]
    fn a_reset_timer_offers_start_again() {
        let mut t = Timer::default();
        t.toggle();
        t.toggle();
        assert!(t.started.is_some());
        t.reset();
        assert!(t.started.is_none() && t.elapsed() == 0.0);
    }

    #[test]
    fn a_pause_keeps_the_time_and_start_adds_to_it() {
        let mut t = Timer {
            carried: 90.0,
            ..Timer::default()
        };
        assert_eq!(t.elapsed(), 90.0);
        t.toggle();
        assert!(t.running && t.elapsed() >= 90.0);
        t.toggle();
        assert!(!t.running);
        let held = t.elapsed();
        assert!(held >= 90.0);
        assert_eq!(t.elapsed(), held, "paused time does not move");
        t.reset();
        assert_eq!(t.elapsed(), 0.0);
    }

    #[test]
    fn the_readout_counts_up_without_a_talk_length_even_when_countdown_is_asked_for() {
        let r = timer_readout(83.0, None, true);
        assert_eq!(
            (r.text.as_str(), r.caption, r.progress),
            ("1:23", "ELAPSED", None)
        );
        let r = timer_readout(83.0, Some(0), true);
        assert_eq!(r.caption, "ELAPSED");
        assert_eq!(r.progress, None);
    }

    #[test]
    fn the_readout_counts_down_and_names_overtime() {
        let r = timer_readout(5.0 * 60.0, Some(20), true);
        assert_eq!((r.text.as_str(), r.caption), ("15:00", "REMAINING"));
        assert_eq!(r.progress, Some(0.25));
        let r = timer_readout(20.0 * 60.0, Some(20), true);
        assert_eq!((r.text.as_str(), r.caption), ("0:00", "REMAINING"));
        assert_eq!(r.progress, Some(1.0));
        let r = timer_readout(20.0 * 60.0 + 65.0, Some(20), true);
        assert_eq!((r.text.as_str(), r.caption), ("+1:05", "OVERTIME"));
        assert_eq!(
            r.progress,
            Some(1.0),
            "progress stops at the end of the talk"
        );
    }

    #[test]
    fn the_readout_can_count_up_against_a_talk_length_too() {
        let r = timer_readout(10.0 * 60.0, Some(40), false);
        assert_eq!((r.text.as_str(), r.caption), ("10:00", "ELAPSED"));
        assert_eq!(r.progress, Some(0.25));
    }

    #[test]
    fn notes_text_steps_by_two_and_stops_at_its_ends() {
        assert_eq!(step_notes_font(15.0, true), 17.0);
        assert_eq!(step_notes_font(15.0, false), 13.0);
        assert_eq!(step_notes_font(NOTES_FONT_MAX, true), NOTES_FONT_MAX);
        assert_eq!(step_notes_font(NOTES_FONT_MIN, false), NOTES_FONT_MIN);
        assert_eq!(step_notes_font(27.0, true), NOTES_FONT_MAX);
    }

    #[test]
    fn the_next_slide_preview_hugs_the_slides_shape() {
        // A wide column: 16:9 is shorter than 4:3, and both fit.
        let wide = next_preview_height(300.0, 600.0, 16.0 / 9.0);
        let boxy = next_preview_height(300.0, 600.0, 4.0 / 3.0);
        assert!(wide < boxy, "{wide} < {boxy}");
        assert!((wide - ((300.0 - 16.0) / (16.0 / 9.0) + 16.0)).abs() < 1e-3);
        // Never taller than the room, never too small to read, and junk aspects fall back to 4:3.
        assert_eq!(next_preview_height(300.0, 120.0, 1.0), 120.0);
        assert_eq!(next_preview_height(60.0, 600.0, 4.0), 80.0);
        assert_eq!(next_preview_height(300.0, 600.0, f32::NAN), boxy);
        assert_eq!(next_preview_height(300.0, 600.0, 0.0), boxy);
        assert_eq!(next_preview_height(300.0, 40.0, 1.5), 40.0);
    }

    #[test]
    fn helpers_and_normalized_coords() {
        assert_eq!(fit_scale(400.0, 200.0, 800.0, 800.0), 2.0);
        assert_eq!(fit_scale(400.0, 200.0, 800.0, 200.0), 1.0);
        assert_eq!(fit_scale(0.0, 0.0, 800.0, 600.0), 1.0);
        assert_eq!(format_elapsed(0.0), "0:00");
        assert_eq!(format_elapsed(83.0), "1:23");
        assert_eq!(format_elapsed(3725.0), "1:02:05");
        assert_eq!(format_elapsed(-4.0), "0:00");
        assert_eq!(format_remaining(90.0), "1:30");
        assert_eq!(format_remaining(-65.0), "+1:05");
        assert_eq!(clamp_page(0.0, 10), 1);
        assert_eq!(clamp_page(11.0, 10), 10);
        assert_eq!(clamp_page(4.6, 10), 5);
        assert_eq!(clamp_page(f64::NAN, 10), 1);
        assert_eq!(clamp_page(3.0, 0), 1);

        let r = Rect::from_min_max(pos2(100.0, 50.0), pos2(300.0, 250.0));
        let uv = to_norm(pos2(200.0, 100.0), r).unwrap();
        assert!((uv[0] - 0.5).abs() < 1e-5);
        assert!((uv[1] - 0.25).abs() < 1e-5);
        assert_eq!(from_norm(uv, r), pos2(200.0, 100.0));
        assert!(to_norm(pos2(50.0, 100.0), r).is_none());
    }

    #[test]
    fn notes_follow_frames_onto_their_overlay_pages() {
        // Frame 1 has a `\pause` (pages 1-2); frame 2 is page 3; frame 3 is pages 4-5.
        let tex = "\\begin{frame}A\\pause B\\note{one}\\end{frame}\n\\begin{frame}C\\note{two}\\end{frame}\n\\begin{frame}D\\only<2>{E}\\note{three}\\end{frame}\n";
        let nav = "\\headcommand {\\slideentry {0}{0}{1}{1/2}{}{0}}\n\\headcommand {\\beamer@framepages {1}{2}}\n\\headcommand {\\beamer@framepages {3}{3}}\n\\headcommand {\\beamer@framepages {4}{5}}\n\\headcommand {\\beamer@documentpages {5}}\n";
        let notes = notes_by_page(extract_tex_notes(tex), Some(nav));
        let at = |p| notes.get(&p).map(String::as_str);
        assert_eq!(
            [at(1), at(2), at(3), at(4), at(5)],
            [
                Some("one"),
                Some("one"),
                Some("two"),
                Some("three"),
                Some("three")
            ]
        );
        // No `.nav` yet (never built): frame numbers stand in for pages.
        let plain = notes_by_page(extract_tex_notes(tex), None);
        assert_eq!(plain.get(&2).map(String::as_str), Some("two"));
    }

    #[test]
    fn extracts_beamer_notes_and_comments() {
        let tex = r#"
\begin{frame}{Intro}
  Hello world.
  \note{Pause for questions here.}
\end{frame}
\begin{frame}{Method}
  % NOTE: Emphasize the convergence rate.
  Equation goes here.
\end{frame}
\note[item]{Mention appendix proof.}
"#;
        let notes = extract_tex_notes(tex);
        assert_eq!(
            notes.get(&1).map(String::as_str),
            Some("Pause for questions here.")
        );
        assert_eq!(
            notes.get(&2).map(String::as_str),
            Some("Emphasize the convergence rate.\nMention appendix proof.")
        );
    }

    #[test]
    fn presenter_store_round_trips() {
        let tmp = crate::testing::tempdir().unwrap();
        let mut s = PresenterStore {
            target_minutes: Some(20),
            countdown: true,
            notes_font_size: 20.0,
            ..PresenterStore::default()
        };
        s.notes.insert(1, "Opening remark".into());
        s.annotations.insert(
            1,
            vec![StrokePath {
                color: PenColor::Crimson,
                width: 0.005,
                highlighter: false,
                points: vec![[0.1, 0.2], [0.4, 0.5]],
            }],
        );
        s.save(tmp.path()).unwrap();
        let loaded = PresenterStore::load(tmp.path());
        assert_eq!(loaded, s);
        assert_eq!(loaded.annotated_slide_count(), 1);
    }

    #[test]
    fn corrupt_presenter_json_is_not_silently_overwritten() {
        let tmp = crate::testing::tempdir().unwrap();
        let dir = tmp.path().join(".lemmata");
        std::fs::create_dir_all(&dir).unwrap();
        let bad = "{ broken json";
        std::fs::write(dir.join("presenter.json"), bad).unwrap();
        let loaded = PresenterStore::load(tmp.path());
        assert!(loaded.load_failed);
        assert!(loaded.save(tmp.path()).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("presenter.json")).unwrap(),
            bad
        );
    }

    #[test]
    fn unreadable_or_non_utf8_presenter_json_is_not_silently_overwritten() {
        let tmp = crate::testing::tempdir().unwrap();
        let dir = tmp.path().join(".lemmata");
        std::fs::create_dir_all(&dir).unwrap();
        // Invalid UTF-8: read_to_string fails with InvalidData, not NotFound.
        std::fs::write(dir.join("presenter.json"), [0xff, 0xfe, 0x00]).unwrap();
        let loaded = PresenterStore::load(tmp.path());
        assert!(loaded.load_failed);
        assert!(loaded.save(tmp.path()).is_err());
        assert_eq!(
            std::fs::read(dir.join("presenter.json")).unwrap(),
            [0xff, 0xfe, 0x00]
        );
        // A missing file is still a normal first run.
        let fresh = crate::testing::tempdir().unwrap();
        assert!(!PresenterStore::load(fresh.path()).load_failed);
    }

    #[test]
    fn extract_tex_notes_ignores_verbatim_and_verb_bodies() {
        let tex = "\\begin{frame}\n\\begin{verbatim}\n% NOTE: not a note\n\\note{not a note}\n\\begin{frame}\n\\end{verbatim}\n\\verb|% NOTE: nope| and \\verb*+\\note{nope}+\n\\note{real}\n\\end{frame}\n";
        let notes = extract_tex_notes(tex);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes.get(&1).map(String::as_str), Some("real"));
    }

    #[test]
    fn extract_tex_notes_handles_escapes_utf8_and_overlay_orders() {
        let tex = r"\begin{frame}
100\% complete! \note[item]<1-2>{Ümlaut \ö and \{braces\}}
\end{frame}";
        let notes = extract_tex_notes(tex);
        assert_eq!(
            notes.get(&1).map(String::as_str),
            Some(r"Ümlaut \ö and \{braces\}")
        );
    }

    #[test]
    fn remaining_time_never_flashes_plus_zero_and_fit_scale_clamps_negative_boxes() {
        for step in -200..=200 {
            let rem = step as f64 * 0.05;
            let text = format_remaining(rem);
            assert_ne!(text, "+0:00", "rem={rem} produced +0:00");
        }
        assert_eq!(fit_scale(400.0, 200.0, -10.0, 200.0), 0.0);
        assert_eq!(fit_scale(400.0, 200.0, f32::NAN, 200.0), 0.0);
    }

    #[test]
    fn rehearsal_summary_top_over_budget_with_and_without_target() {
        let mut slide_secs = BTreeMap::new();
        slide_secs.insert(1, 80);
        slide_secs.insert(2, 260);
        slide_secs.insert(3, 150);
        slide_secs.insert(4, 195);
        slide_secs.insert(5, 0);

        // With 10 min target (600 s) across 5 slides -> 120 s/slide budget.
        let with_target = RehearsalSummary {
            total_secs: 685,
            target_minutes: Some(10),
            slide_secs: slide_secs.clone(),
        };
        // Slides exceeding 120 s: slide 2 (+140), slide 4 (+75), slide 3 (+30).
        assert_eq!(
            with_target.top_over_budget(3),
            vec![(2, 260, 120), (4, 195, 120), (3, 150, 120)]
        );
        assert_eq!(
            with_target.top_over_budget(2),
            vec![(2, 260, 120), (4, 195, 120)]
        );
        assert!(with_target.top_over_budget(0).is_empty());

        // When every slide stays within budget, no slides are flagged as over budget.
        let on_pace = RehearsalSummary {
            total_secs: 180,
            target_minutes: Some(10),
            slide_secs: BTreeMap::from([(1, 60), (2, 120), (3, 0)]),
        };
        assert!(on_pace.top_over_budget(3).is_empty());

        // Without a target duration, returns top longest non-zero slides with budget == 0.
        let no_target = RehearsalSummary {
            total_secs: 685,
            target_minutes: None,
            slide_secs,
        };
        assert_eq!(
            no_target.top_over_budget(3),
            vec![(2, 260, 0), (4, 195, 0), (3, 150, 0)]
        );
        assert_eq!(no_target.top_over_budget(10).len(), 4); // slide 5 (0 s) excluded
    }

    #[test]
    fn presenter_store_persists_window_geometry_and_rehearsal_atomically() {
        let tmp = crate::testing::tempdir().unwrap();
        let rehearsal = RehearsalSummary {
            total_secs: 420,
            target_minutes: Some(10),
            slide_secs: BTreeMap::from([(1, 100), (2, 320)]),
        };
        let store = PresenterStore {
            presenter_fullscreen: true,
            presenter_inner_size: Some([1440.0, 900.0]),
            last_rehearsal: Some(rehearsal.clone()),
            ..PresenterStore::default()
        };
        store.save(tmp.path()).unwrap();

        let loaded = PresenterStore::load(tmp.path());
        assert!(loaded.presenter_fullscreen);
        assert_eq!(loaded.presenter_inner_size, Some([1440.0, 900.0]));
        assert_eq!(loaded.last_rehearsal, Some(rehearsal));

        // Corrupt/out-of-bounds presenter_inner_size is safely sanitized on load.
        let path = tmp.path().join(PRESENTER_FILE);
        std::fs::write(&path, r#"{"presenter_inner_size":[0.0,-10.0]}"#).unwrap();
        assert_eq!(PresenterStore::load(tmp.path()).presenter_inner_size, None);

        std::fs::write(&path, r#"{"presenter_inner_size":[99999.0,500.0]}"#).unwrap();
        assert_eq!(
            PresenterStore::load(tmp.path()).presenter_inner_size,
            Some([7680.0, 500.0])
        );
    }
}
