//! PdfPane.svelte: the right pane, after Overleaf's. A bar (logs, pages, zoom, search, outline,
//! thumbnails, export), the PDF itself, or the build's logs in its place.

use super::engine::OutlineNode;
use super::problems::Problems;
use super::view::{Fit, Layout, PdfView};
use crate::icons::{self, Icon};
use crate::shortcuts::{display, keys_of};
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, MenuItem, MenuResult, Size};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use lemmata_log::{Diagnostic, Severity};
use lemmata_tex::{PdfFreshness, Status};
use std::collections::HashSet;

#[cfg(test)]
static PDF_THUMB_WIDGETS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static PDF_OUTLINE_WIDGETS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What the pane needs to know about the build.
pub struct Build<'a> {
    pub diagnostics: &'a [Diagnostic],
    pub building: bool,
    /// A plain-language note on what a long build is doing.
    pub note: Option<&'a str>,
    /// The last build ended without writing a PDF.
    pub failed: bool,
    pub status: Option<Status>,
    /// Freshness of the displayed PDF (`BD-9`).
    pub pdf_freshness: PdfFreshness,
    /// Changes after every build, so the raw log reloads.
    pub id: u64,
    /// True when the Problems panel is currently open in the left sidebar.
    pub problems_open: bool,
    /// True when the Raw TeX log is replacing the PDF canvas.
    pub raw_log_open: bool,
    /// Lines `from..=to` (1-based) of a project file, for the excerpts under errors; fewer
    /// at its end.
    pub source: &'a dyn Fn(&str, usize, usize) -> Vec<String>,
}

/// What the pane asks of the workspace.
pub enum Action {
    /// Toggle the Problems sidebar panel (PDF bar issues chip).
    Problems,
    /// Unconditionally open the Problems sidebar panel (error banner / empty state).
    OpenProblems,
    /// Open or close the raw TeX log view in the PDF card.
    RawLog(bool),
    SourceClick(usize, f32, f32),
    /// Right-click "Add review comment…" on a PDF page (`WF-7`).
    CommentAt {
        page: usize,
        x: f32,
        y: f32,
        quote: String,
    },
    OpenUrl(String),
    Goto(String, usize),
    AddPackage(String),
    /// Switch the project compiler engine (`BD-8` 1-click fix).
    SwitchEngine(String),
    /// Request enabling shell escape (`BD-8` 1-click fix; untrusted projects open trust settings).
    EnableShellEscape,
    /// Open the AI sidebar with this diagnostic attached (only shown when AI is enabled).
    FixWithAi(lemmata_log::Diagnostic),
    Export,
    /// Share for review: the Share button (or the More menu) was pressed; the rectangle is where
    /// the active share's popover opens.
    Share(Rect),
    OpenExternally,
    /// Compare the PDF with the previous build or a kept snapshot, side by side.
    Compare,
    Present,
    /// Launch presentation directly with the dual-window Presenter Console open (`WF-8`).
    PresentConsole,
    Layout(&'static str),
    /// Opens the log through the backend; answered with `set_log`.
    ReadLog,
    OpenTerminal(String),
    /// Runs an allowlisted helper tool install command in a terminal.
    InstallTool(lemmata_shell::ToolInstall),
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Outline,
    Thumbs,
}

#[derive(Clone, PartialEq)]
enum Menu {
    Zoom(Rect),
    Present(Rect),
    More(Rect),
}

struct FlatOutlineRow {
    path: Vec<usize>,
    depth: usize,
    has_children: bool,
    open: bool,
}

pub struct Pane {
    pub view: PdfView,
    pub problems: Problems,
    page_input: String,
    focus_page: bool,
    search_open: bool,
    focus_search: bool,
    search_focused: bool,
    pages_in_bar: bool,
    zoom_btns_in_bar: bool,
    share_in_bar: bool,
    side_btns_in_bar: bool,
    present_in_bar: bool,
    query: String,
    /// When the query last changed; it is searched 180 ms later.
    query_at: Option<f64>,
    side: Option<Side>,
    outline_closed: HashSet<Vec<usize>>,
    outline_rows: Vec<FlatOutlineRow>,
    outline_key: Option<(u64, usize, usize, u64)>,
    outline_rev: u64,
    menu: Option<Menu>,
    /// The page whose thumbnail was last scrolled into view.
    thumb_page: usize,
    /// Last drawn PDF pane rect & frame for hover/focus navigation dispatch (`WF-6`).
    last_rect: Option<Rect>,
    last_drawn_frame: Option<u64>,
    /// Set by `Workspace` to `false` when a modal, sheet, or menu is open above the pane.
    pub allow_shortcuts: bool,
    /// Share for review is switched on in Preferences: its button is on the bar.
    pub share_visible: bool,
    /// This project has an active share: the button shows as on.
    pub share_active: bool,
}

impl Pane {
    /// Background work the PDF pane still has in flight, named for a test's settle timeout.
    #[cfg(test)]
    pub(crate) fn pending_work(&self) -> Vec<&'static str> {
        let mut pending = self.view.pending_work();
        if self.query_at.is_some() {
            pending.push("the PDF search debounce");
        }
        pending
    }

    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            view: PdfView::new(ctx, egui::Id::unique("pdf-view")),
            problems: Problems::default(),
            page_input: String::new(),
            focus_page: false,
            search_open: false,
            focus_search: false,
            search_focused: false,
            pages_in_bar: true,
            zoom_btns_in_bar: true,
            share_in_bar: true,
            side_btns_in_bar: true,
            present_in_bar: true,
            query: String::new(),
            query_at: None,
            side: None,
            outline_closed: HashSet::new(),
            outline_rows: Vec::new(),
            outline_key: None,
            outline_rev: 0,
            menu: None,
            thumb_page: 0,
            last_rect: None,
            last_drawn_frame: None,
            allow_shortcuts: true,
            share_visible: false,
            share_active: false,
        }
    }

    pub fn has_pdf(&self) -> bool {
        self.view.page_count() > 0
    }

    pub fn set_has_synctex(&mut self, has: bool) {
        self.view.set_has_synctex(has);
    }

    pub fn is_hovered_or_focused(&self) -> bool {
        let stale = self
            .last_drawn_frame
            .is_some_and(|f| self.view.ctx_frame().saturating_sub(f) > 1);
        if stale {
            return false;
        }
        if self.view.focused || self.search_focused {
            return true;
        }
        self.last_rect.is_some_and(|r| self.view.pointer_in_rect(r))
    }

    pub fn open_search(&mut self) {
        self.search_open = true;
        self.focus_search = true;
    }

    fn close_search(&mut self) {
        self.search_open = false;
        self.query.clear();
        self.query_at = None;
        self.view.clear_search();
    }

    fn step_search(&mut self, dir: isize) {
        if self.query_at.take().is_some() {
            let q = self.query.clone();
            self.view.search(&q, true);
        } else {
            self.view.search_step(dir);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, p: &Palette, b: &Build) -> Vec<Action> {
        let mut out = Vec::new();
        let rect = ui.max_rect();
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::R_LG - 1), p.pdf_ground);
        let ctx = ui.ctx().clone();
        let has_pdf = self.has_pdf();
        if b.raw_log_open || !has_pdf {
            self.menu = None;
        }
        self.last_drawn_frame = Some(ctx.cumulative_frame_nr());
        self.last_rect = (!b.raw_log_open && has_pdf).then_some(rect);

        // Ctrl+F while the PDF (or its search bar) has focus searches the PDF, not the editor.
        if self.allow_shortcuts
            && (self.view_focused(&ctx) || self.search_focused)
            && crate::shortcuts::consume(&ctx, "pdf-search")
        {
            out.push(Action::RawLog(false));
            self.open_search();
        }
        // Mod+L while the PDF has focus focuses the page number input on the same frame (`WF-6`).
        if self.allow_shortcuts
            && !b.raw_log_open
            && has_pdf
            && self.pages_in_bar
            && self.menu.is_none()
            && !self.view.has_context_menu()
            && self.view_focused(&ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::L))
        {
            self.focus_page = true;
        }
        if self.allow_shortcuts
            && self.search_open
            && !b.raw_log_open
            && (self.view_focused(&ctx) || self.search_focused)
        {
            let f3 = ctx.input_mut(|i| {
                if i.consume_key(egui::Modifiers::SHIFT, egui::Key::F3) {
                    Some(-1)
                } else if i.consume_key(egui::Modifiers::NONE, egui::Key::F3) {
                    Some(1)
                } else {
                    None
                }
            });
            if let Some(dir) = f3 {
                self.step_search(dir);
            }
        }

        // .bar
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
        self.bar(
            &mut ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(8.0, 0.0)))),
            p,
            b,
            &mut out,
        );

        // .progress: a third of the width sliding across while building.
        let progress =
            Rect::from_min_size(pos2(rect.left(), bar.bottom()), vec2(rect.width(), 2.0));
        if b.building {
            let t = (ui.input(|i| i.time) / 1.1).fract() as f32;
            let w = rect.width() * 0.35;
            let x = progress.left() - w + t * 4.0 * w;
            let r = Rect::from_min_size(pos2(x, progress.top()), vec2(w, 2.0)).intersect(progress);
            ui.painter().rect_filled(r, 0, p.accent);
            ctx.request_repaint_after(crate::theme::ANIMATION_FRAME);
        }
        let mut y = progress.bottom();

        if self.search_open && !b.raw_log_open {
            let r = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), 35.0));
            ui.painter().rect_filled(r, 0, p.surface);
            ui.painter()
                .hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, p.border));
            self.search_row(
                &mut ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(8.0, 4.0)))),
                p,
            );
            y = r.bottom();
        } else {
            self.search_focused = false;
        }
        if let Some(at) = self.query_at
            && ui.input(|i| i.time) - at >= 0.18
        {
            self.query_at = None;
            let q = self.query.clone();
            self.view.search(&q, true);
        } else if self.query_at.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }

        let mut body = Rect::from_min_max(pos2(rect.left(), y), rect.max);
        if let Some(side) = self.side.filter(|_| !b.raw_log_open) {
            let side_w = (body.width() * 0.30).clamp(120.0, 200.0);
            let r = Rect::from_min_size(body.min, vec2(side_w, body.height()));
            ui.painter().rect_filled(
                r,
                CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: theme::R_LG - 1,
                    se: 0,
                },
                p.surface,
            );
            ui.painter()
                .vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, p.border));
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(6.0, 8.0))));
            match side {
                Side::Thumbs => self.thumbnails(&mut c, p),
                Side::Outline => {
                    if let Some(action) = self.outline(&mut c, p) {
                        out.push(action);
                    }
                }
            }
            body.min.x = r.right();
        }
        if b.building
            && let Some(note) = b.note
        {
            let h = 30.0;
            let r = Rect::from_min_size(body.min, vec2(body.width(), h));
            ui.painter().rect_filled(r, 0, p.accent_soft);
            ui.painter()
                .hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, p.border));
            ui.painter().text(
                pos2(r.left() + 10.0, r.center().y),
                egui::Align2::LEFT_CENTER,
                note,
                FontId::proportional(12.5),
                p.ink,
            );
            body.min.y = r.bottom();
        }
        let freshness_banner = if has_pdf && !b.raw_log_open && !b.building {
            match b.pdf_freshness {
                PdfFreshness::Stale => Some((
                    p.error_soft,
                    p.error,
                    icons::CIRCLE_ALERT,
                    "Showing last successful PDF — build has errors",
                )),
                PdfFreshness::PartialWithErrors => Some((
                    p.warn_soft,
                    p.warn,
                    icons::TRIANGLE_ALERT,
                    "PDF updated with errors",
                )),
                PdfFreshness::None if b.failed => Some((
                    p.error_soft,
                    p.error,
                    icons::CIRCLE_ALERT,
                    "Showing last successful PDF — build has errors",
                )),
                PdfFreshness::Fresh | PdfFreshness::None => None,
            }
        } else {
            None
        };
        if let Some((bg, icon_color, icon, label)) = freshness_banner {
            let r = Rect::from_min_size(body.min, vec2(body.width(), 36.0));
            ui.painter().rect_filled(r, 0, bg);
            ui.painter()
                .hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, p.border));
            let mut c = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(r.shrink2(vec2(10.0, 0.0)))
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            if Button::new("View problems")
                .size(Size::Sm)
                .show(&mut c, p)
                .clicked()
            {
                out.push(Action::OpenProblems);
            }
            c.with_layout(egui::Layout::left_to_right(egui::Align::Center), |c| {
                c.spacing_mut().item_spacing.x = 6.0;
                icons::show(c, icon, 14.0, icon_color);
                c.add(
                    egui::Label::new(egui::RichText::new(label).size(12.5).color(p.ink)).truncate(),
                );
            });
            body.min.y = r.bottom();
        }

        self.view.allow_shortcuts = self.allow_shortcuts && self.menu.is_none();
        self.view.corner_radius = CornerRadius {
            nw: 0,
            ne: 0,
            sw: if self.side.is_some() && !b.raw_log_open {
                0
            } else {
                theme::R_LG - 1
            },
            se: theme::R_LG - 1,
        };
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body));
        if b.raw_log_open {
            // Not drawn, so it can't tell that it lost focus: Ctrl+F is the raw log's own meanwhile.
            self.view.focused = false;
            out.extend(
                self.problems
                    .show_raw_log(&mut c, p, b, self.allow_shortcuts),
            );
        } else if has_pdf {
            match self.view.show(&mut c, p) {
                Some(super::view::Event::SourceClick(n, x, y)) => {
                    out.push(Action::SourceClick(n, x, y));
                }
                Some(super::view::Event::CommentAt { page, x, y, quote }) => {
                    out.push(Action::CommentAt { page, x, y, quote });
                }
                Some(super::view::Event::OpenUrl(url)) => out.push(Action::OpenUrl(url)),
                Some(super::view::Event::FocusPageInput) if self.pages_in_bar => {
                    self.focus_page = true;
                    ctx.request_repaint();
                }
                Some(super::view::Event::FocusPageInput) | None => {}
            }
        } else {
            self.view.show(&mut c, p);
            if self.view.error.is_none() && empty_state(&mut c, p, b) {
                out.push(Action::OpenProblems);
            }
        }
        self.menus(&ctx, p, &mut out);
        out
    }

    fn view_focused(&self, _ctx: &egui::Context) -> bool {
        self.view.focused
    }

    fn bar(&mut self, ui: &mut Ui, p: &Palette, b: &Build, out: &mut Vec<Action>) {
        let width = ui.max_rect().width() + 16.0;
        let has_nav = self.view.can_nav_back() || self.view.can_nav_forward();
        let eff_w = width - if has_nav { 60.0 } else { 0.0 };
        let fit = BarFit::for_width(eff_w, self.share_visible);
        self.zoom_btns_in_bar = fit.zoom_btns;
        self.share_in_bar = fit.share;
        self.side_btns_in_bar = fit.side_btns;
        self.present_in_bar = fit.present;
        self.pages_in_bar = fit.pages;
        let show_more = fit.more();
        let show_group = fit.show_group();
        ui.spacing_mut().item_spacing.x = theme::control::gap(eff_w);
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let errors = b
                .diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .count();
            let warnings = b
                .diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Warning)
                .count();
            if b.raw_log_open {
                if Button::new("Back to PDF")
                    .with_icon(icons::CHEVRON_LEFT)
                    .kind(Kind::Ghost)
                    .size(Size::Sm)
                    .icon_size(14.0)
                    .show(ui, p)
                    .clicked()
                {
                    out.push(Action::RawLog(false));
                }
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("Raw TeX log")
                        .font(FontId::new(13.0, theme::font::sans_600()))
                        .color(p.ink),
                );
                return;
            }
            let chip_text = super::problems::summary(errors, warnings);
            let (chip_icon, chip_tone) = if errors > 0 {
                (Some(icons::CIRCLE_X), widgets::ChipTone::Error)
            } else if warnings > 0 {
                (Some(icons::TRIANGLE_ALERT), widgets::ChipTone::Warn)
            } else {
                (Some(icons::CHECK), widgets::ChipTone::Ok)
            };
            let chip =
                widgets::chip_button(ui, p, chip_icon, &chip_text, "Build issues", chip_tone)
                    .on_hover_text("Open Problems panel");
            if b.problems_open {
                ui.painter().rect_stroke(
                    chip.rect,
                    CornerRadius::same(12),
                    Stroke::new(1.5, p.accent),
                    StrokeKind::Inside,
                );
            }
            if chip.clicked() {
                out.push(Action::Problems);
            }
            if !self.has_pdf() {
                return;
            }
            // A hairline between the issues chip and the navigation and pager.
            widgets::bar_divider(ui, p, theme::control::DIVIDER_H);
            if has_nav {
                group(ui, |ui| {
                    if ghost(ui, p, icons::ARROW_LEFT, "Navigate back", 15.0)
                        .enabled(self.view.can_nav_back())
                        .show_icon(ui, p)
                        .on_hover_text("Navigate back")
                        .clicked()
                    {
                        self.view.nav_back();
                    }
                    if ghost(ui, p, icons::ARROW_RIGHT, "Navigate forward", 15.0)
                        .enabled(self.view.can_nav_forward())
                        .show_icon(ui, p)
                        .on_hover_text("Navigate forward")
                        .clicked()
                    {
                        self.view.nav_forward();
                    }
                });
            }
            let n = self.view.page_count();
            let cur = self.view.current_page;
            if self.pages_in_bar {
                // The page box is the one control that grows with the bar; it does so only once there is
                // room to spare, not at a width where the others have just been squeezed in.
                let box_w = if eff_w <= 510.0 { 30.0 } else { 38.0 };
                group(ui, |ui| {
                    if ghost(ui, p, icons::CHEVRON_LEFT, "Previous page", 16.0)
                        .enabled(cur > 1)
                        .show_icon(ui, p)
                        .clicked()
                    {
                        self.view.goto_page(cur - 1);
                    }
                    self.page_box(ui, p, cur, box_w);
                    ui.label(
                        egui::RichText::new(format!("/ {n}"))
                            .size(12.0)
                            .color(p.muted),
                    );
                    if ghost(ui, p, icons::CHEVRON_RIGHT, "Next page", 16.0)
                        .enabled(cur < n)
                        .show_icon(ui, p)
                        .clicked()
                    {
                        self.view.goto_page(cur + 1);
                    }
                });
            }
            group(ui, |ui| {
                if self.zoom_btns_in_bar
                    && ghost(ui, p, icons::ZOOM_OUT, "Zoom out", 16.0)
                        .show_icon(ui, p)
                        .clicked()
                {
                    self.view.zoom_by(1.0 / 1.15);
                }
                let text = match self.view.fit {
                    Fit::Width => "Fit width".to_owned(),
                    Fit::Page => "Fit page".to_owned(),
                    Fit::Zoom(_) => format!("{}%", self.view.percent),
                };
                let z = Button::new(&text)
                    .kind(Kind::Ghost)
                    .size(Size::Sm)
                    .trailing_icon(icons::CHEVRON_DOWN)
                    .icon_size(13.0)
                    .min_width(64.0)
                    .show(ui, p);
                ui.ctx()
                    .accesskit_node_builder(z.id, |n| n.set_label("Zoom level"));
                if z.clicked() {
                    self.menu = toggle(&self.menu, Menu::Zoom(z.rect));
                }
                if self.zoom_btns_in_bar
                    && ghost(ui, p, icons::ZOOM_IN, "Zoom in", 16.0)
                        .show_icon(ui, p)
                        .clicked()
                {
                    self.view.zoom_by(1.15);
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = theme::control::GAP_GROUP;
                if show_more {
                    let m = ghost(ui, p, icons::ELLIPSIS, "More", 15.0)
                        .show_icon(ui, p)
                        .on_hover_text("More");
                    if m.clicked() {
                        self.menu = toggle(&self.menu, Menu::More(m.rect));
                    }
                }
                if ghost(ui, p, icons::DOWNLOAD, "Export PDF", 15.0)
                    .show_icon(ui, p)
                    .on_hover_text("Export PDF")
                    .clicked()
                {
                    out.push(Action::Export);
                }
                if self.share_visible && self.share_in_bar {
                    let share = ghost(ui, p, icons::UPLOAD, "Share for review", 15.0)
                        .on(self.share_active)
                        .show_icon(ui, p)
                        .on_hover_text("Share for review: an encrypted link");
                    if share.clicked() {
                        out.push(Action::Share(share.rect));
                    }
                }
                // Right to left: take away | show | look.
                // Too narrow for hairlines: they would only take the room of a control.
                if fit.pages {
                    widgets::bar_divider(ui, p, theme::control::DIVIDER_H);
                }
                if self.side_btns_in_bar
                    && ghost(ui, p, icons::EXTERNAL_LINK, "Open in external viewer", 15.0)
                        .show_icon(ui, p)
                        .on_hover_text("Open in the system's PDF viewer")
                        .clicked()
                {
                    out.push(Action::OpenExternally);
                }
                if self.present_in_bar {
                    let pr = ghost(ui, p, icons::PRESENTATION, "Present full screen", 15.0)
                        .on(matches!(self.menu, Some(Menu::Present(_))))
                        .show_icon(ui, p)
                        .on_hover_text("Present");
                    if pr.clicked() {
                        self.menu = toggle(&self.menu, Menu::Present(pr.rect));
                    }
                }
                if show_group {
                    widgets::bar_divider(ui, p, theme::control::DIVIDER_H);
                }
                if self.side_btns_in_bar {
                    let thumbs = self.side == Some(Side::Thumbs);
                    if ghost(ui, p, icons::PANEL_LEFT, "Page thumbnails", 15.0)
                        .on(thumbs)
                        .show_icon(ui, p)
                        .on_hover_text("Page thumbnails")
                        .clicked()
                    {
                        self.toggle_side(Side::Thumbs);
                    }
                    let outline = self.side == Some(Side::Outline);
                    if ghost(ui, p, icons::LIST_TREE, "Document outline", 15.0)
                        .on(outline)
                        .show_icon(ui, p)
                        .on_hover_text("Document outline")
                        .clicked()
                    {
                        self.toggle_side(Side::Outline);
                    }
                }
                let tip = format!("Search in the PDF ({})", display(keys_of("pdf-search")));
                if ghost(ui, p, icons::SEARCH, "Search in the PDF", 15.0)
                    .on(self.search_open)
                    .show_icon(ui, p)
                    .on_hover_text(tip)
                    .clicked()
                {
                    if self.search_open {
                        self.close_search();
                    } else {
                        self.open_search();
                    }
                }
            });
        });
    }

    fn toggle_side(&mut self, s: Side) {
        self.side = if self.side == Some(s) { None } else { Some(s) };
    }

    /// `.page-input`: 38×24 (30×24 on narrow panes), the current page as its placeholder; Enter goes there.
    fn page_box(&mut self, ui: &mut Ui, p: &Palette, cur: usize, box_w: f32) {
        let fill = ui.painter().add(egui::Shape::Noop);
        let hint = ui.painter().add(egui::Shape::Noop);
        let r = egui::TextEdit::singleline(&mut self.page_input)
            .font(FontId::proportional(12.0))
            .text_color(p.ink)
            .frame(egui::Frame::NONE)
            .align(egui::Align2::CENTER_CENTER)
            .min_size(vec2(box_w, 24.0))
            .desired_width(box_w)
            .show(ui)
            .response
            .response;
        ui.ctx()
            .accesskit_node_builder(r.id, |n| n.set_label("Page"));
        if std::mem::take(&mut self.focus_page) {
            r.request_focus();
        }
        let focused = r.has_focus();
        // The placeholder is the current page in ink, faint while typing (egui greys hints).
        if self.page_input.is_empty() {
            let color = if focused { p.faint } else { p.ink };
            let g = ui
                .painter()
                .layout_no_wrap(cur.to_string(), FontId::proportional(12.0), color);
            ui.painter().set(
                hint,
                egui::Shape::galley(r.rect.center() - g.size() / 2.0, g, color),
            );
        }
        let border = if focused { p.accent } else { p.border_strong };
        ui.painter().set(
            fill,
            egui::Shape::rect_filled(r.rect, CornerRadius::same(theme::R_SM), p.surface),
        );
        ui.painter().rect_stroke(
            r.rect,
            CornerRadius::same(theme::R_SM),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        if r.lost_focus() {
            if ui.input(|i| i.key_pressed(egui::Key::Enter))
                && let Ok(n) = self.page_input.trim().parse::<usize>()
                && n > 0
            {
                self.view.goto_page(n);
            }
            // Clicking away drops what was typed: the box shows the page the viewer is on.
            self.page_input.clear();
        }
    }

    fn search_row(&mut self, ui: &mut Ui, p: &Palette) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let count = self.view.match_count();
            if ghost(ui, p, icons::X, "Close search", 15.0)
                .show_icon(ui, p)
                .clicked()
            {
                self.close_search();
                return;
            }
            let can_step = count > 0 || (self.query_at.is_some() && !self.query.trim().is_empty());
            if ghost(ui, p, icons::CHEVRON_DOWN, "Next match", 15.0)
                .enabled(can_step)
                .show_icon(ui, p)
                .clicked()
            {
                self.step_search(1);
            }
            if ghost(ui, p, icons::CHEVRON_UP, "Previous match", 15.0)
                .enabled(can_step)
                .show_icon(ui, p)
                .clicked()
            {
                self.step_search(-1);
            }
            let searching = self.query_at.is_some() || self.view.is_searching();
            let text = if self.query.trim().is_empty() {
                String::new()
            } else if count > 0 {
                if self.view.match_index > 0 {
                    format!("{} of {count}", self.view.match_index)
                } else {
                    format!("{count} match{}", if count == 1 { "" } else { "es" })
                }
            } else if searching {
                "Searching…".into()
            } else {
                "No matches".into()
            };
            if !text.is_empty() {
                ui.add(
                    egui::Label::new(egui::RichText::new(text).size(12.0).color(p.muted)).extend(),
                );
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                icons::show(ui, icons::SEARCH, 14.0, p.muted);
                let fill = ui.painter().add(egui::Shape::Noop);
                let out = egui::TextEdit::singleline(&mut self.query)
                    .hint_text(egui::RichText::new("Search the PDF").color(p.faint))
                    .font(FontId::proportional(13.0))
                    .text_color(p.ink)
                    .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 0)))
                    .align(egui::Align2::LEFT_CENTER)
                    .min_size(vec2(0.0, 26.0))
                    .desired_width(ui.available_width())
                    .show(ui);
                let r = out.response.response;
                ui.ctx()
                    .accesskit_node_builder(r.id, |n| n.set_label("Search the PDF"));
                ui.painter().set(
                    fill,
                    egui::Shape::rect_filled(r.rect, CornerRadius::same(theme::R_SM), p.surface),
                );
                let border = if r.has_focus() {
                    p.accent
                } else {
                    p.border_strong
                };
                ui.painter().rect_stroke(
                    r.rect,
                    CornerRadius::same(theme::R_SM),
                    Stroke::new(1.0, border),
                    StrokeKind::Inside,
                );
                if std::mem::take(&mut self.focus_search) {
                    r.request_focus();
                }
                self.search_focused = r.has_focus();
                if r.changed() {
                    self.query_at = Some(ui.input(|i| i.time));
                }
                if r.has_focus() || r.lost_focus() {
                    let (esc, enter, shift) = ui.input_mut(|i| {
                        (
                            i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                            i.key_pressed(egui::Key::Enter),
                            i.modifiers.shift,
                        )
                    });
                    if esc {
                        self.close_search();
                    } else if enter {
                        self.step_search(if shift { -1 } else { 1 });
                        r.request_focus();
                    }
                }
            });
        });
    }

    /// PdfOutline.svelte: the PDF's own bookmarks as a tree.
    fn outline(&mut self, ui: &mut Ui, p: &Palette) -> Option<Action> {
        if self.view.outline.is_empty() {
            ui.add_space(6.0);
            widgets::Rich::new()
                .add(
                    "This PDF has no bookmarks. Load ",
                    FontId::proportional(12.0),
                    p.muted,
                )
                .add("hyperref", FontId::monospace(11.5), p.ink_2)
                .add(
                    " to get them from your sections.",
                    FontId::proportional(12.0),
                    p.muted,
                )
                .line_height(18.0)
                .wrap(ui.available_width() - 12.0)
                .show(ui);
            return None;
        }
        let key = (
            self.view.shown_doc(),
            self.view.outline.as_ptr() as usize,
            self.view.outline.len(),
            self.outline_rev,
        );
        if self.outline_key != Some(key) {
            self.outline_rows.clear();
            let mut path = Vec::new();
            flatten_outline(
                &self.view.outline,
                &mut path,
                &self.outline_closed,
                &mut self.outline_rows,
            );
            self.outline_key = Some(key);
        }
        let mut go = None;
        let mut toggled: Option<(Vec<usize>, bool)> = None;
        let total_rows = self.outline_rows.len();
        let rows = &self.outline_rows;
        let outline = &self.view.outline;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("pdf-outline")
                .auto_shrink([false, false])
                .show_rows(ui, 22.0, total_rows, |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for idx in range {
                        let item = &rows[idx];
                        let Some(n) = outline_node_at(outline, &item.path) else {
                            continue;
                        };
                        #[cfg(test)]
                        PDF_OUTLINE_WIDGETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let (row, _) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                        if !ui.is_rect_visible(row) {
                            continue;
                        }
                        let row = row.with_min_x(row.left() + item.depth as f32 * 14.0);
                        let twist = Rect::from_min_size(row.min, vec2(18.0, 22.0));
                        if item.has_children {
                            let r = ui.interact(
                                twist,
                                ui.scope_id().with(("twist", item.path.as_slice())),
                                Sense::click(),
                            );
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    true,
                                    if item.open { "Collapse" } else { "Expand" },
                                )
                            });
                            let angle = if item.open {
                                std::f32::consts::FRAC_PI_2
                            } else {
                                0.0
                            };
                            icons::paint_rotated(
                                ui.painter(),
                                Rect::from_center_size(twist.center(), vec2(12.0, 12.0)),
                                icons::CHEVRON_RIGHT,
                                p.muted,
                                angle,
                            );
                            if r.clicked() {
                                toggled = Some((item.path.clone(), item.open));
                            }
                        }
                        let title =
                            Rect::from_min_max(pos2(twist.right() + 2.0, row.top()), row.max);
                        let r = ui.interact(
                            title,
                            ui.scope_id().with(("title", item.path.as_slice())),
                            Sense::click(),
                        );
                        r.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, &n.title)
                        });
                        if r.hovered() {
                            ui.painter().rect_filled(
                                title,
                                CornerRadius::same(theme::R_SM),
                                p.accent_soft,
                            );
                        }
                        let g = ui.painter().layout_no_wrap(
                            n.title.clone(),
                            FontId::proportional(12.5),
                            p.ink,
                        );
                        let clip = ui.painter().with_clip_rect(title.shrink2(vec2(6.0, 0.0)));
                        clip.galley(
                            pos2(title.left() + 6.0, title.center().y - g.size().y / 2.0),
                            g,
                            p.ink,
                        );
                        let r = r.on_hover_text(&n.title);
                        if r.clicked() {
                            go = n.target.clone();
                        }
                    }
                });
        });
        if let Some((path, was_open)) = toggled {
            if was_open {
                self.outline_closed.insert(path);
            } else {
                self.outline_closed.remove(&path);
            }
            self.outline_rev = self.outline_rev.wrapping_add(1);
        }
        if let Some(t) = go
            && let Some(url) = self.view.goto_target(&t)
            && super::view::is_link_to_open(&url)
        {
            return Some(Action::OpenUrl(url));
        }
        None
    }

    /// PdfThumbnails.svelte: a small render of every page, drawn as it scrolls into view.
    fn thumbnails(&mut self, ui: &mut Ui, p: &Palette) {
        let ctx = ui.ctx().clone();
        let current = self.view.current_page;
        let last = std::mem::replace(&mut self.thumb_page, current);
        // Follow only discrete jumps: a smooth scroll animates through every page in between,
        // and re-centring on each would fight the user's own scrolling of the list.
        let follow = last != current && last.abs_diff(current) > 1;
        egui::ScrollArea::vertical()
            .id_salt("pdf-thumbs")
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                let w = ui.available_width().min(176.0);
                let x = ui.max_rect().left() + (ui.available_width() - w) / 2.0;
                let origin = ui.max_rect().min;
                let (rects, content_y) = self.view.thumbnail_geometry(w);
                let near = viewport.expand2(vec2(0.0, viewport.height() * 0.5));
                let first = rects.partition_point(|r| r.bottom() <= near.min.y);
                let last = rects.partition_point(|r| r.top() < near.max.y);
                if follow && (1..=rects.len()).contains(&current) {
                    let all = rects[current - 1].translate(vec2(x, origin.y));
                    ui.scroll_to_rect(all, None);
                }
                for i in first..last {
                    #[cfg(test)]
                    PDF_THUMB_WIDGETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let all = rects[i].translate(vec2(x, origin.y));
                    let img = Rect::from_min_size(all.min, vec2(w, all.height() - 18.0));
                    let resp = ui.interact(all, ui.scope_id().with(("thumb", i)), Sense::click());
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Button,
                            true,
                            format!("Page {}", i + 1),
                        )
                    });
                    let painter = ui.painter();
                    painter.add(
                        egui::Shadow {
                            offset: [0, 1],
                            blur: 3,
                            spread: 0,
                            color: Color32::from_black_alpha(51),
                        }
                        .as_shape(img, 2),
                    );
                    painter.rect_filled(img, 2, Color32::WHITE);
                    if let Some((tex, _)) = self.view.thumbnail(&ctx, i) {
                        painter.image(
                            tex,
                            img.shrink(2.0),
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    let is = i + 1 == current;
                    let border = if is {
                        p.accent
                    } else if resp.hovered() {
                        p.border_strong
                    } else {
                        Color32::TRANSPARENT
                    };
                    painter.rect_stroke(img, 2, Stroke::new(2.0, border), StrokeKind::Inside);
                    painter.text(
                        pos2(img.center().x, img.bottom() + 3.0),
                        egui::Align2::CENTER_TOP,
                        (i + 1).to_string(),
                        FontId::proportional(11.0),
                        if is { p.accent } else { p.muted },
                    );
                    if resp.clicked() {
                        self.thumb_page = i + 1;
                        self.view.goto_page(i + 1);
                    }
                }
                ui.allocate_rect(
                    Rect::from_min_max(origin, pos2(ui.max_rect().right(), origin.y + content_y)),
                    Sense::hover(),
                );
            });
    }

    fn menus(&mut self, ctx: &egui::Context, p: &Palette, out: &mut Vec<Action>) {
        let Some(menu) = self.menu.clone() else {
            return;
        };
        let id = egui::Id::unique("pdf-menu");
        match menu {
            Menu::Zoom(anchor) => {
                let l = self.view.layout;
                let fit = self.view.fit;
                let mut items = vec![
                    MenuItem::check("Fit width", fit == Fit::Width),
                    MenuItem::check("Fit page", fit == Fit::Page),
                    MenuItem::Separator,
                    MenuItem::check("Single page", l == Layout::Single),
                    MenuItem::check("Two pages", l == Layout::Spread),
                    MenuItem::check("Start with two pages", l == Layout::SpreadFirst),
                    MenuItem::Separator,
                ];
                const ZOOMS: [(f32, &str); 8] = [
                    (0.5, "50%"),
                    (0.75, "75%"),
                    (1.0, "100%"),
                    (1.25, "125%"),
                    (1.5, "150%"),
                    (2.0, "200%"),
                    (3.0, "300%"),
                    (4.0, "400%"),
                ];
                items.extend(ZOOMS.iter().map(|(z, t)| {
                    let on = matches!(fit, Fit::Zoom(cur) if (cur - *z).abs() < 0.005);
                    MenuItem::check(t, on)
                }));
                items.push(MenuItem::Separator);
                items.push(MenuItem::new(
                    icons::COLUMNS_2,
                    "Compare with an earlier PDF…",
                ));
                match widgets::drop_menu(ctx, p, id, anchor, false, &items) {
                    MenuResult::Open => {}
                    MenuResult::Closed => self.menu = None,
                    MenuResult::Clicked(i) => {
                        self.menu = None;
                        match i {
                            0 => self.view.set_fit(Fit::Width),
                            1 => self.view.set_fit(Fit::Page),
                            3..=5 => {
                                let (layout, name) = [
                                    (Layout::Single, "single"),
                                    (Layout::Spread, "spread"),
                                    (Layout::SpreadFirst, "spread-first"),
                                ][i - 3];
                                self.view.set_layout(layout);
                                out.push(Action::Layout(name));
                            }
                            i if (7..7 + ZOOMS.len()).contains(&i) => {
                                self.view.set_fit(Fit::Zoom(ZOOMS[i - 7].0))
                            }
                            i if i == 8 + ZOOMS.len() => out.push(Action::Compare),
                            _ => {}
                        }
                    }
                }
            }
            Menu::Present(anchor) => {
                let items = [
                    MenuItem::new(icons::PRESENTATION, "Present full screen"),
                    MenuItem::new(icons::MONITOR, "Present with Presenter Console"),
                ];
                match widgets::drop_menu(ctx, p, id, anchor, true, &items) {
                    MenuResult::Open => {}
                    MenuResult::Closed => self.menu = None,
                    MenuResult::Clicked(0) => {
                        self.menu = None;
                        out.push(Action::Present);
                    }
                    MenuResult::Clicked(1) => {
                        self.menu = None;
                        out.push(Action::PresentConsole);
                    }
                    MenuResult::Clicked(_) => self.menu = None,
                }
            }
            Menu::More(anchor) => {
                #[derive(Clone, Copy)]
                enum MoreAct {
                    ZoomIn,
                    ZoomOut,
                    Outline,
                    Thumbs,
                    Present,
                    PresentConsole,
                    External,
                    Share,
                    PrevPage,
                    NextPage,
                }
                let (cur, n) = (self.view.current_page, self.view.page_count());
                let place = format!("{cur} / {n}");
                let mut items = Vec::new();
                let mut actions: Vec<Option<MoreAct>> = Vec::new();
                let push_sep = |items: &mut Vec<MenuItem<'_>>, acts: &mut Vec<Option<MoreAct>>| {
                    if !items.is_empty() && !matches!(items.last(), Some(MenuItem::Separator)) {
                        items.push(MenuItem::Separator);
                        acts.push(None);
                    }
                };
                if !self.zoom_btns_in_bar {
                    items.push(MenuItem::new(icons::ZOOM_IN, "Zoom in"));
                    actions.push(Some(MoreAct::ZoomIn));
                    items.push(MenuItem::new(icons::ZOOM_OUT, "Zoom out"));
                    actions.push(Some(MoreAct::ZoomOut));
                }
                if !self.side_btns_in_bar {
                    push_sep(&mut items, &mut actions);
                    items.push(MenuItem::check(
                        "Document outline",
                        self.side == Some(Side::Outline),
                    ));
                    actions.push(Some(MoreAct::Outline));
                    items.push(MenuItem::check(
                        "Page thumbnails",
                        self.side == Some(Side::Thumbs),
                    ));
                    actions.push(Some(MoreAct::Thumbs));
                }
                if !self.present_in_bar || !self.side_btns_in_bar {
                    push_sep(&mut items, &mut actions);
                    if !self.present_in_bar {
                        items.push(MenuItem::new(icons::PRESENTATION, "Present full screen"));
                        actions.push(Some(MoreAct::Present));
                    }
                    items.push(MenuItem::new(
                        icons::MONITOR,
                        "Present with Presenter Console",
                    ));
                    actions.push(Some(MoreAct::PresentConsole));
                    if !self.side_btns_in_bar {
                        items.push(MenuItem::new(
                            icons::EXTERNAL_LINK,
                            "Open in external viewer",
                        ));
                        actions.push(Some(MoreAct::External));
                    }
                }
                if self.share_visible && !self.share_in_bar {
                    push_sep(&mut items, &mut actions);
                    items.push(MenuItem::new(icons::UPLOAD, "Share for review…"));
                    actions.push(Some(MoreAct::Share));
                }
                if !self.pages_in_bar {
                    push_sep(&mut items, &mut actions);
                    items.push(
                        MenuItem::new(icons::CHEVRON_LEFT, "Previous page")
                            .hint(&place)
                            .enabled(cur > 1),
                    );
                    actions.push(Some(MoreAct::PrevPage));
                    items.push(
                        MenuItem::new(icons::CHEVRON_RIGHT, "Next page")
                            .hint(&place)
                            .enabled(cur < n),
                    );
                    actions.push(Some(MoreAct::NextPage));
                }
                match widgets::drop_menu(ctx, p, id, anchor, true, &items) {
                    MenuResult::Open => {}
                    MenuResult::Closed => self.menu = None,
                    MenuResult::Clicked(i) => {
                        self.menu = None;
                        if let Some(Some(act)) = actions.get(i).copied() {
                            match act {
                                MoreAct::ZoomIn => self.view.zoom_by(1.15),
                                MoreAct::ZoomOut => self.view.zoom_by(1.0 / 1.15),
                                MoreAct::Outline => self.toggle_side(Side::Outline),
                                MoreAct::Thumbs => self.toggle_side(Side::Thumbs),
                                MoreAct::Present => out.push(Action::Present),
                                MoreAct::PresentConsole => out.push(Action::PresentConsole),
                                MoreAct::External => out.push(Action::OpenExternally),
                                MoreAct::Share => out.push(Action::Share(anchor)),
                                MoreAct::PrevPage => {
                                    self.view.goto_page(cur.saturating_sub(1).max(1))
                                }
                                MoreAct::NextPage => self.view.goto_page((cur + 1).min(n)),
                            }
                        }
                    }
                }
            }
        }
    }
}

/// What fits on the PDF toolbar at a given width. The bar gives up its controls in this order,
/// each one while there is still a few pixels between the left controls and the right ones
/// (the hairlines between the groups take room too):
/// - > 644 px: everything (-/+ zoom, Share, Outline, Thumbnails, Present, External, Export, Search)
/// - 597..=644 px: Share, when offered, moves into `More`, and the -/+ zoom buttons go with it
/// - 546..=596 px: no -/+ zoom buttons either (the zoom menu stays)
/// - 479..=545 px: Outline, Thumbnails and External move into `More`; Present stays
/// - 443..=478 px: Present moves into `More` as well
/// - <= 442 px: the page arrows move into `More` too
///
/// A `More` button that only exists to hold Share takes room of its own, so with Share on offer the
/// -/+ zoom, Outline, Thumbnails and External buttons give way a little earlier (zoom with Share).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BarFit {
    share: bool,
    /// `More` is there only because Share does not fit.
    more_for_share: bool,
    zoom_btns: bool,
    side_btns: bool,
    present: bool,
    pages: bool,
}

impl BarFit {
    /// Width of the `More` button and the gap before it.
    const MORE_W: f32 = 30.0;

    /// `eff_w` is the bar's width without the navigate-back/forward pair, when it is showing;
    /// `share_offered` whether the project can be shared at all.
    fn for_width(eff_w: f32, share_offered: bool) -> Self {
        let share = eff_w > 644.0;
        let more_for_share = share_offered && !share;
        let side_w = eff_w - if more_for_share { Self::MORE_W } else { 0.0 };
        Self {
            share,
            more_for_share,
            zoom_btns: eff_w > 596.0 && !more_for_share,
            side_btns: side_w > 545.0,
            present: eff_w > 478.0,
            pages: eff_w > 442.0,
        }
    }

    /// Something moved into the `More` menu.
    fn more(self) -> bool {
        self.more_for_share || !self.side_btns || !self.present || !self.pages
    }

    /// The right-hand controls come in three groups (look: Search, Outline, Thumbnails; show:
    /// Present, External; take away: Share, Export, More), a hairline between each. The middle
    /// one has nothing left on a narrow bar, and then there is a hairline fewer.
    fn show_group(self) -> bool {
        self.present || self.side_btns
    }
}

fn toggle(cur: &Option<Menu>, next: Menu) -> Option<Menu> {
    let same = matches!(
        (cur, &next),
        (Some(Menu::Zoom(_)), Menu::Zoom(_))
            | (Some(Menu::Present(_)), Menu::Present(_))
            | (Some(Menu::More(_)), Menu::More(_))
    );
    if same { None } else { Some(next) }
}

fn ghost<'a>(_ui: &Ui, _p: &Palette, icon: Icon, label: &'a str, size: f32) -> Button<'a> {
    Button::icon(icon, label).size(Size::Sm).icon_size(size)
}

/// `.group`: buttons `control::GAP_GROUP` apart.
fn group(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = theme::control::GAP_GROUP;
        add(ui);
    });
}

fn flatten_outline(
    nodes: &[OutlineNode],
    path: &mut Vec<usize>,
    closed: &HashSet<Vec<usize>>,
    out: &mut Vec<FlatOutlineRow>,
) {
    for (i, n) in nodes.iter().enumerate() {
        path.push(i);
        let depth = path.len() - 1;
        let has_children = !n.children.is_empty();
        let open = !closed.contains(path);
        out.push(FlatOutlineRow {
            path: path.clone(),
            depth,
            has_children,
            open,
        });
        if open && has_children {
            flatten_outline(&n.children, path, closed, out);
        }
        path.pop();
    }
}

fn outline_node_at<'a>(mut nodes: &'a [OutlineNode], path: &[usize]) -> Option<&'a OutlineNode> {
    let mut current = None;
    for &idx in path {
        let node = nodes.get(idx)?;
        current = Some(node);
        nodes = &node.children;
    }
    current
}

/// `.empty`: what the pane says before there is a PDF. True when "Show logs" was clicked.
fn empty_state(ui: &mut Ui, p: &Palette, b: &Build) -> bool {
    let area = ui.max_rect();
    let w = 340.0f32.min(area.width() * 0.8);
    let top = area.top() + area.height() * 0.34;
    let mut c = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_size(
                pos2(area.center().x - w / 2.0, top),
                vec2(w, area.bottom() - top),
            ))
            .layout(egui::Layout::top_down(egui::Align::Center)),
    );
    c.spacing_mut().item_spacing.y = 8.0;
    let para = |c: &mut Ui, bold: &str, rest: &str| {
        let mut r = widgets::Rich::new();
        if !bold.is_empty() {
            r = r.add(bold, FontId::new(13.0, theme::font::sans_600()), p.ink_2);
        }
        r.add(rest, FontId::proportional(13.0), p.muted)
            .line_height(20.8)
            .wrap(w)
            .centered()
            .show(c);
    };
    let mut clicked = false;
    if b.building {
        para(
            &mut c,
            "Compiling…",
            " your PDF appears here when it's done.",
        );
    } else if b.failed {
        para(
            &mut c,
            "No PDF was produced.",
            " The last compile failed before it could write one.",
        );
        para(
            &mut c,
            "",
            "Open the logs to see what went wrong; fixing the first error is usually enough.",
        );
        clicked = Button::new("Show logs")
            .size(Size::Sm)
            .show(&mut c, p)
            .clicked();
    } else {
        para(&mut c, "Your PDF appears here", " after the first compile.");
        let keys = display(keys_of("sync"));
        para(
            &mut c,
            "",
            &format!(
                "Double-click in the PDF to jump to the source. Press {keys} in the editor to find the current line here."
            ),
        );
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thumbnail_harness() -> egui_kittest::Harness<'static, Pane> {
        let p = crate::theme::LIGHT;
        let mut pane = Pane::new(&egui::Context::default());
        pane.view.pages = vec![vec2(600.0, 800.0); 1_000];
        egui_kittest::Harness::builder()
            .with_size([220.0, 600.0])
            .with_context_setup(move |ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, &p);
            })
            .wgpu()
            .build_ui_state(
                move |ui, pane: &mut Pane| {
                    pane.thumbnails(ui, &p);
                },
                pane,
            )
    }

    #[test]
    fn a_page_typed_but_not_entered_is_dropped_when_focus_leaves() {
        use egui_kittest::kittest::Queryable;
        let p = crate::theme::LIGHT;
        let mut pane = Pane::new(&egui::Context::default());
        pane.view.pages = vec![vec2(600.0, 800.0); 20];
        let mut h = egui_kittest::Harness::builder()
            .with_size([300.0, 200.0])
            .with_context_setup(crate::theme::install_fonts)
            .build_ui_state(
                move |ui, pane: &mut Pane| {
                    pane.page_box(ui, &p, 3, 38.0);
                },
                pane,
            );
        h.run();
        h.get_by_label("Page").click();
        h.run();
        h.get_by_label("Page").type_text("12");
        h.run();
        assert_eq!(h.state().page_input, "12");
        for pressed in [true, false] {
            h.input_mut().events.push(egui::Event::PointerButton {
                pos: pos2(250.0, 150.0),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run();
        }
        assert_eq!(h.state().page_input, "");
    }

    #[test]
    fn unchanged_thumbnail_frames_create_only_nearby_widgets() {
        let mut h = thumbnail_harness();
        h.run();
        PDF_THUMB_WIDGETS.store(0, std::sync::atomic::Ordering::Relaxed);
        h.step();
        assert!(PDF_THUMB_WIDGETS.load(std::sync::atomic::Ordering::Relaxed) < 100);
    }

    #[test]
    #[ignore]
    fn unchanged_frames_in_a_1000_page_thumbnail_list_stay_fast() {
        let mut h = thumbnail_harness();
        h.run();
        let mut frames: Vec<_> = (0..50)
            .map(|_| {
                let start = std::time::Instant::now();
                h.step();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        frames.sort_by(f64::total_cmp);
        eprintln!(
            "1k-page unchanged thumbnails: median {:.3} ms, p95 {:.3} ms",
            frames[25], frames[47]
        );
    }

    #[test]
    fn pdf_bar_progressive_collapse_keeps_controls_visible_without_overlap() {
        use egui_kittest::kittest::Queryable;
        for w in [
            700.0, 620.0, 590.0, 560.0, 525.0, 480.0, 460.0, 430.0, 360.0, 320.0,
        ] {
            let mut h = crate::testing::cpu_harness_state(
                [w, 400.0],
                crate::theme::LIGHT,
                |ui, pane: &mut Option<Pane>| {
                    let pane = pane.get_or_insert_with(|| {
                        let mut pn = Pane::new(ui.ctx());
                        pn.view.pages = vec![vec2(600.0, 800.0); 12];
                        pn.view.current_page = 2;
                        pn
                    });
                    let b = Build {
                        diagnostics: &[],
                        building: false,
                        note: None,
                        failed: false,
                        status: None,
                        pdf_freshness: PdfFreshness::Fresh,
                        id: 0,
                        problems_open: false,
                        raw_log_open: false,
                        source: &|_, _, _| Vec::new(),
                    };
                    pane.show(ui, &crate::theme::LIGHT, &b);
                },
                None,
            );
            h.run_steps(2);
            crate::testing::assert_ui_geometry(&h, &format!("pdf bar w={w}"));

            // Verify progressive visibility.
            assert_eq!(h.query_by_label("Zoom in").is_some(), w > 596.0, "w={w}");
            assert_eq!(
                h.query_by_label("Document outline").is_some(),
                w > 545.0,
                "w={w}"
            );
            assert_eq!(
                h.query_by_label("Present full screen").is_some(),
                w > 478.0,
                "w={w}"
            );
            assert_eq!(h.query_by_label("More").is_some(), w <= 545.0, "w={w}");

            // Verify left-side controls (Zoom level / Zoom in) NEVER overlap right-side buttons!
            let left_edge = h
                .query_by_label("Zoom in")
                .or_else(|| h.query_by_label("Zoom level"))
                .unwrap()
                .rect()
                .right();
            let right_edge = [
                "Search in the PDF",
                "Document outline",
                "Page thumbnails",
                "Present full screen",
                "Export PDF",
                "More",
            ]
            .into_iter()
            .filter_map(|lbl| h.query_by_label(lbl).map(|n| n.rect().left()))
            .fold(f32::INFINITY, f32::min);
            assert!(
                left_edge + 4.0 <= right_edge,
                "PDF toolbar controls crowd each other at w={w}: left_edge={left_edge}, right_edge={right_edge}"
            );
        }
    }

    #[test]
    fn freshness_banners_show_for_stale_and_partial_pdf_and_omit_for_fresh() {
        use egui_kittest::kittest::Queryable;

        for (freshness, expected_text) in [
            (
                PdfFreshness::Stale,
                Some("Showing last successful PDF — build has errors"),
            ),
            (
                PdfFreshness::PartialWithErrors,
                Some("PDF updated with errors"),
            ),
            (PdfFreshness::Fresh, None),
        ] {
            let mut h = crate::testing::cpu_harness_state(
                [640.0, 420.0],
                crate::theme::LIGHT,
                move |ui, (pane, actions): &mut (Option<Pane>, Vec<Action>)| {
                    let pane = pane.get_or_insert_with(|| {
                        let mut pn = Pane::new(ui.ctx());
                        pn.view.pages = vec![vec2(600.0, 800.0)];
                        pn.view.current_page = 1;
                        pn
                    });
                    let b = Build {
                        diagnostics: &[],
                        building: false,
                        note: None,
                        failed: freshness == PdfFreshness::Stale,
                        status: Some(if freshness == PdfFreshness::Fresh {
                            Status::Success
                        } else {
                            Status::Failed
                        }),
                        pdf_freshness: freshness,
                        id: 1,
                        problems_open: false,
                        raw_log_open: false,
                        source: &|_, _, _| Vec::new(),
                    };
                    actions.extend(pane.show(ui, &crate::theme::LIGHT, &b));
                },
                (None, Vec::new()),
            );
            h.run_steps(2);
            if let Some(text) = expected_text {
                assert!(
                    h.query_by_label(text).is_some(),
                    "expected banner {text:?} for {freshness:?}"
                );
                h.get_by_label("View problems").click();
                h.run_steps(2);
                assert!(
                    h.state()
                        .1
                        .iter()
                        .any(|a| matches!(a, Action::OpenProblems)),
                    "View problems button should emit OpenProblems for {freshness:?}"
                );
            } else {
                assert!(
                    h.query_by_label("View problems").is_none(),
                    "Fresh PDF must not show freshness banner"
                );
            }
        }
    }

    #[test]
    fn wf6_pane_nav_buttons_hover_focus_and_mod_l() {
        use egui_kittest::kittest::Queryable;

        for w in [700.0, 560.0, 480.0, 420.0, 340.0] {
            let mut h = crate::testing::cpu_harness_state(
                [w, 420.0],
                crate::theme::LIGHT,
                |ui, pane: &mut Option<Pane>| {
                    let pane = pane.get_or_insert_with(|| {
                        let mut pn = Pane::new(ui.ctx());
                        pn.view.pages = vec![vec2(600.0, 800.0); 12];
                        pn.view.current_page = 1;
                        pn
                    });
                    let b = Build {
                        diagnostics: &[],
                        building: false,
                        note: None,
                        failed: false,
                        status: None,
                        pdf_freshness: PdfFreshness::Fresh,
                        id: 0,
                        problems_open: false,
                        raw_log_open: false,
                        source: &|_, _, _| Vec::new(),
                    };
                    pane.show(ui, &crate::theme::LIGHT, &b);
                },
                None,
            );
            h.run_steps(2);
            // Initially hidden when no history exists.
            assert!(h.query_by_label("Navigate back").is_none(), "w={w}");
            assert!(h.query_by_label("Navigate forward").is_none(), "w={w}");

            // Trigger a jump -> conditional < / > buttons appear without overlapping toolbar controls.
            h.state_mut().as_mut().unwrap().view.goto_page(6);
            h.run_steps(2);
            assert!(h.query_by_label("Navigate back").is_some(), "w={w}");
            assert!(h.query_by_label("Navigate forward").is_some(), "w={w}");
            crate::testing::assert_ui_geometry(&h, &format!("pdf bar with nav w={w}"));
        }

        // Verify hover/focus tracking, nav button clicks, and Mod+L focusing page box.
        let mut h = crate::testing::cpu_harness_state(
            [700.0, 460.0],
            crate::theme::LIGHT,
            |ui, pane: &mut Option<Pane>| {
                let pane = pane.get_or_insert_with(|| {
                    let mut pn = Pane::new(ui.ctx());
                    pn.view.pages = vec![vec2(600.0, 800.0); 12];
                    pn.view.current_page = 1;
                    pn
                });
                let b = Build {
                    diagnostics: &[],
                    building: false,
                    note: None,
                    failed: false,
                    status: None,
                    pdf_freshness: PdfFreshness::Fresh,
                    id: 0,
                    problems_open: false,
                    raw_log_open: false,
                    source: &|_, _, _| Vec::new(),
                };
                pane.show(ui, &crate::theme::LIGHT, &b);
            },
            None,
        );
        h.run_steps(2);
        assert!(!h.state().as_ref().unwrap().is_hovered_or_focused());

        // Hover inside pane rect -> is_hovered_or_focused() is true.
        h.event(egui::Event::PointerMoved(pos2(350.0, 220.0)));
        h.step();
        assert!(h.state().as_ref().unwrap().is_hovered_or_focused());

        // Jump to page 8, click Navigate back, then click Navigate forward.
        h.state_mut().as_mut().unwrap().view.goto_page(8);
        h.run();
        assert!(h.state().as_ref().unwrap().view.can_nav_back());
        h.get_by_label("Navigate back").click();
        h.run();
        assert!(h.state().as_ref().unwrap().view.can_nav_forward());
        h.get_by_label("Navigate forward").click();
        h.run();
        assert!(h.state().as_ref().unwrap().view.can_nav_back());

        // Focus PDF canvas, press Mod+L -> focuses the Page number input.
        let pt = pos2(350.0, 260.0);
        h.event(egui::Event::PointerMoved(pt));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: pt,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run();
        }
        assert!(h.state().as_ref().unwrap().view.focused);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::L);
        h.run();
        h.get_by_label("Page").type_text("4");
        h.run();
        assert_eq!(h.state().as_ref().unwrap().page_input, "4");
    }

    #[test]
    fn wf8_present_menus_expose_present_console_action() {
        use egui_kittest::kittest::Queryable;

        // Wide bar: Present icon opens Present menu containing Present with Presenter Console.
        let mut h = crate::testing::cpu_harness_state(
            [680.0, 420.0],
            crate::theme::LIGHT,
            |ui, (pane, actions): &mut (Option<Pane>, Vec<Action>)| {
                let pane = pane.get_or_insert_with(|| {
                    let mut pn = Pane::new(ui.ctx());
                    pn.view.pages = vec![vec2(600.0, 800.0); 4];
                    pn
                });
                let b = Build {
                    diagnostics: &[],
                    building: false,
                    note: None,
                    failed: false,
                    status: None,
                    pdf_freshness: PdfFreshness::Fresh,
                    id: 0,
                    problems_open: false,
                    raw_log_open: false,
                    source: &|_, _, _| Vec::new(),
                };
                actions.extend(pane.show(ui, &crate::theme::LIGHT, &b));
            },
            (None, Vec::new()),
        );
        h.run_steps(2);
        h.get_by_label("Present full screen").click();
        h.run_steps(2);
        h.get_by_label("Present with Presenter Console").click();
        h.run_steps(2);
        assert!(
            h.state()
                .1
                .iter()
                .any(|a| matches!(a, Action::PresentConsole)),
            "WF-8: wide Present menu must emit Action::PresentConsole"
        );

        // Narrow bar (<= 450 px): More menu also exposes Present with Presenter Console.
        let mut h2 = crate::testing::cpu_harness_state(
            [420.0, 420.0],
            crate::theme::LIGHT,
            |ui, (pane, actions): &mut (Option<Pane>, Vec<Action>)| {
                let pane = pane.get_or_insert_with(|| {
                    let mut pn = Pane::new(ui.ctx());
                    pn.view.pages = vec![vec2(600.0, 800.0); 4];
                    pn
                });
                let b = Build {
                    diagnostics: &[],
                    building: false,
                    note: None,
                    failed: false,
                    status: None,
                    pdf_freshness: PdfFreshness::Fresh,
                    id: 0,
                    problems_open: false,
                    raw_log_open: false,
                    source: &|_, _, _| Vec::new(),
                };
                actions.extend(pane.show(ui, &crate::theme::LIGHT, &b));
            },
            (None, Vec::new()),
        );
        h2.run_steps(2);
        h2.get_by_label("More").click();
        h2.run_steps(2);
        h2.get_by_label("Present with Presenter Console").click();
        h2.run_steps(2);
        assert!(
            h2.state()
                .1
                .iter()
                .any(|a| matches!(a, Action::PresentConsole)),
            "WF-8: narrow More menu must emit Action::PresentConsole"
        );
    }

    #[test]
    fn bug089_search_row_shows_searching_while_in_flight() {
        use egui_kittest::kittest::Queryable;

        let mut h = crate::testing::cpu_harness_state(
            [560.0, 320.0],
            crate::theme::LIGHT,
            |ui, pane: &mut Option<Pane>| {
                let pane = pane.get_or_insert_with(|| {
                    let mut pn = Pane::new(ui.ctx());
                    pn.view.seed_loaded_for_test(3);
                    pn.open_search();
                    pn.query = "theorem".into();
                    pn.view.search("theorem", true);
                    pn
                });
                let b = Build {
                    diagnostics: &[],
                    building: false,
                    note: None,
                    failed: false,
                    status: None,
                    pdf_freshness: PdfFreshness::Fresh,
                    id: 0,
                    problems_open: false,
                    raw_log_open: false,
                    source: &|_, _, _| Vec::new(),
                };
                pane.show(ui, &crate::theme::LIGHT, &b);
            },
            None,
        );
        h.run_steps(2);
        assert!(
            h.query_by_label("Searching…").is_some(),
            "BUG-089: must display 'Searching…' while async search is in flight"
        );
        assert!(
            h.query_by_label("No matches").is_none(),
            "BUG-089: must not flash 'No matches' while search is in flight"
        );

        // When the first hit arrives asynchronously, search jumps to #1 and shows "1 of 1" (never "0 of 1").
        h.state_mut()
            .as_mut()
            .unwrap()
            .view
            .deliver_test_decoration(1, "theorem");
        h.run_steps(2);
        assert!(
            h.query_by_label("1 of 1").is_some(),
            "BUG-089: must display '1 of 1' once first hit arrives"
        );
        assert!(
            h.query_by_label("0 of 1").is_none(),
            "BUG-089: must never display '0 of 1'"
        );
    }

    #[test]
    fn bug182_outline_viewport_culling_limits_widgets_for_large_trees() {
        use egui_kittest::kittest::Queryable;

        let p = crate::theme::LIGHT;
        let mut pane = Pane::new(&egui::Context::default());
        pane.view.pages = vec![vec2(600.0, 800.0); 100];
        pane.view.outline = (0..300)
            .map(|c| OutlineNode {
                title: format!("Chapter {c}"),
                target: Some(super::super::engine::Target::Page {
                    index: c % 100,
                    top: None,
                }),
                children: (0..4)
                    .map(|s| OutlineNode {
                        title: format!("Section {c}.{s}"),
                        target: Some(super::super::engine::Target::Page {
                            index: c % 100,
                            top: Some(s as f32 * 50.0),
                        }),
                        children: Vec::new(),
                    })
                    .collect(),
            })
            .collect(); // 1,500 total visible bookmark rows!

        let mut h = egui_kittest::Harness::builder()
            .with_size([220.0, 400.0])
            .with_context_setup(move |ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, &p);
            })
            .build_ui_state(
                move |ui, pane: &mut Pane| {
                    pane.outline(ui, &p);
                },
                pane,
            );
        h.run();
        assert_eq!(h.state().outline_rows.len(), 1_500);
        PDF_OUTLINE_WIDGETS.store(0, std::sync::atomic::Ordering::Relaxed);
        h.step();
        let laid_out = PDF_OUTLINE_WIDGETS.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            laid_out > 0 && laid_out < 60,
            "BUG-182: expected viewport-culled outline (<60 rows), laid out {laid_out} of 1500"
        );

        // Collapsing Chapter 0 hides its 4 children cleanly.
        h.get_all_by_label("Collapse").next().unwrap().click();
        h.run();
        assert_eq!(h.state().outline_rows.len(), 1_496);
    }

    #[test]
    fn bug211_raw_log_or_missing_pdf_clears_menu_and_search_buttons_flush_debounce() {
        use egui_kittest::kittest::Queryable;

        struct PaneState {
            pane: Option<Pane>,
            raw_log_open: bool,
        }

        let mut h = crate::testing::cpu_harness_state(
            [680.0, 420.0],
            crate::theme::LIGHT,
            |ui, st: &mut PaneState| {
                let pane = st.pane.get_or_insert_with(|| {
                    let mut pn = Pane::new(ui.ctx());
                    pn.view.seed_loaded_for_test(2);
                    pn.view.deliver_test_decoration(0, "alpha beta");
                    pn.view.deliver_test_decoration(1, "beta gamma");
                    pn
                });
                let b = Build {
                    diagnostics: &[],
                    building: false,
                    note: None,
                    failed: false,
                    status: None,
                    pdf_freshness: PdfFreshness::Fresh,
                    id: 0,
                    problems_open: false,
                    raw_log_open: st.raw_log_open,
                    source: &|_, _, _| Vec::new(),
                };
                pane.show(ui, &crate::theme::LIGHT, &b);
            },
            PaneState {
                pane: None,
                raw_log_open: false,
            },
        );
        h.run_steps(2);

        // 1. Opening the Zoom menu and switching to Raw Log must clear the menu immediately.
        h.get_by_label("Zoom level").click();
        h.run_steps(2);
        assert!(h.state().pane.as_ref().unwrap().menu.is_some());
        assert!(h.query_by_label("Fit width").is_some());

        h.state_mut().raw_log_open = true;
        h.run_steps(2);
        assert!(
            h.state().pane.as_ref().unwrap().menu.is_none(),
            "BUG-211: raw_log_open must clear open dropdown menu"
        );
        assert!(h.query_by_label("Fit width").is_none());

        // 2. Switching back to PDF and losing the PDF (`!has_pdf`) also clears any open menu.
        h.state_mut().raw_log_open = false;
        h.run_steps(2);
        h.get_by_label("Zoom level").click();
        h.run_steps(2);
        assert!(h.state().pane.as_ref().unwrap().menu.is_some());
        h.state_mut().pane.as_mut().unwrap().view.pages.clear();
        h.run_steps(2);
        assert!(
            h.state().pane.as_ref().unwrap().menu.is_none(),
            "BUG-211: !has_pdf must clear open dropdown menu"
        );

        // 3. Clicking Next/Prev while a debounced query is pending must flush `query_at` right away.
        {
            let pane = h.state_mut().pane.as_mut().unwrap();
            pane.view.seed_loaded_for_test(2);
            pane.view.deliver_test_decoration(0, "alpha beta");
            pane.view.deliver_test_decoration(1, "beta gamma");
            pane.open_search();
        }
        h.run_steps(2);
        {
            let now = h.ctx.input(|i| i.time);
            let pane = h.state_mut().pane.as_mut().unwrap();
            pane.query = "beta".into();
            pane.query_at = Some(now);
        }
        h.step();
        h.get_by_label("Next match").click();
        h.step();
        {
            let pane = h.state().pane.as_ref().unwrap();
            assert!(
                pane.query_at.is_none(),
                "BUG-211: Next match click must flush debounced query_at"
            );
            assert_eq!(pane.view.match_count(), 2);
        }

        // Same for Previous match when changing the query within the debounce window.
        {
            let now = h.ctx.input(|i| i.time);
            let pane = h.state_mut().pane.as_mut().unwrap();
            pane.query = "gamma".into();
            pane.query_at = Some(now);
        }
        h.step();
        h.get_by_label("Previous match").click();
        h.step();
        {
            let pane = h.state().pane.as_ref().unwrap();
            assert!(
                pane.query_at.is_none(),
                "BUG-211: Previous match click must flush debounced query_at"
            );
            assert_eq!(pane.view.match_count(), 1);
        }
    }

    #[test]
    fn the_bar_gives_up_its_controls_at_the_documented_widths() {
        let fit = |w| BarFit::for_width(w, false);
        assert_eq!(
            fit(700.0),
            BarFit {
                share: true,
                more_for_share: false,
                zoom_btns: true,
                side_btns: true,
                present: true,
                pages: true
            }
        );
        // The edges are exclusive: 596 is no longer wide enough for the -/+ buttons.
        assert!(fit(644.1).share && !fit(644.0).share);
        assert!(fit(596.1).zoom_btns && !fit(596.0).zoom_btns);
        assert!(fit(545.1).side_btns && !fit(545.0).side_btns);
        assert!(fit(478.1).present && !fit(478.0).present);
        assert!(fit(442.1).pages && !fit(442.0).pages);
        assert!(!fit(700.0).more() && fit(545.0).more() && fit(300.0).more());
        // Narrower never brings a control back.
        let mut w = 700.0;
        let mut last = fit(w);
        while w > 100.0 {
            w -= 7.0;
            let now = fit(w);
            assert!(
                (!now.share || last.share)
                    && (!now.zoom_btns || last.zoom_btns)
                    && (!now.side_btns || last.side_btns)
                    && (!now.present || last.present)
                    && (!now.pages || last.pages),
                "w={w}"
            );
            last = now;
        }
    }

    #[test]
    fn a_more_button_held_by_share_makes_the_side_buttons_give_way_earlier() {
        // Without Share on offer nothing changes.
        assert!(BarFit::for_width(560.0, false).side_btns);
        assert!(!BarFit::for_width(560.0, false).more());
        // With it, `More` is there as soon as Share has no room, and it takes room of its own.
        let fit = BarFit::for_width(560.0, true);
        assert!(fit.more_for_share && fit.more() && !fit.side_btns);
        assert!(BarFit::for_width(580.0, true).side_btns);
        assert!(
            !BarFit::for_width(620.0, true).zoom_btns && BarFit::for_width(620.0, false).zoom_btns
        );
        // Roomy: Share is on the bar and there is no `More`.
        let roomy = BarFit::for_width(700.0, true);
        assert!(roomy.share && !roomy.more_for_share && !roomy.more());
    }
    #[test]
    fn the_middle_group_of_the_bar_vanishes_with_its_hairline() {
        assert!(BarFit::for_width(700.0, false).show_group());
        // Present alone keeps the group; below 478 px there is nothing in it.
        assert!(BarFit::for_width(500.0, false).show_group());
        assert!(!BarFit::for_width(460.0, false).show_group());
    }

    #[test]
    fn the_bar_spaces_its_groups_by_the_shared_tokens() {
        assert_eq!(theme::control::gap(700.0), theme::control::GAP);
        assert_eq!(theme::control::gap(620.0), theme::control::GAP_NARROW);
        assert_eq!(theme::control::gap(300.0), theme::control::GAP_NARROW);
        const { assert!(theme::control::GAP_GROUP < theme::control::GAP_NARROW) };
    }

    /// Every hairline in the PDF bar is a `bar_divider`: one fixed height, so the groups read as
    /// one row. The full bar has: chip | pager | zoom ... take away | show | look.
    #[test]
    fn the_full_bar_draws_every_group_divider_at_the_shared_height() {
        let mut h = crate::testing::cpu_harness_state(
            [760.0, 120.0],
            crate::theme::LIGHT,
            |ui, pane: &mut Option<Pane>| {
                let pane = pane.get_or_insert_with(|| {
                    let mut pn = Pane::new(ui.ctx());
                    pn.view.pages = vec![vec2(600.0, 800.0); 4];
                    pn
                });
                let b = Build {
                    diagnostics: &[],
                    building: false,
                    note: None,
                    failed: false,
                    status: None,
                    pdf_freshness: PdfFreshness::Fresh,
                    id: 0,
                    problems_open: false,
                    raw_log_open: false,
                    source: &|_, _, _| Vec::new(),
                };
                pane.show(ui, &crate::theme::LIGHT, &b);
            },
            None,
        );
        h.run_steps(2);
        // The three right-hand groups are in order, separated: look | show | take away.
        let x = |label: &str| h.get_by_label(label).rect().center().x;
        use egui_kittest::kittest::Queryable;
        assert!(x("Search in the PDF") < x("Page thumbnails"));
        assert!(x("Page thumbnails") < x("Present full screen"));
        assert!(x("Present full screen") < x("Open in external viewer"));
        assert!(x("Open in external viewer") < x("Export PDF"));
        // A divider's slot is wider than the 2 px between buttons of a group.
        let gap =
            |a: &str, b: &str| h.get_by_label(b).rect().left() - h.get_by_label(a).rect().right();
        let in_group = gap("Document outline", "Page thumbnails");
        let across = gap("Page thumbnails", "Present full screen");
        assert!(
            across > in_group + theme::control::DIVIDER_SLOT - 1.0,
            "a divider separates the groups: {across} vs {in_group}"
        );
    }

    /// The left controls (pager, zoom) and the right ones (the groups with their hairlines) keep
    /// a few pixels apart at every width, also where a control has just come back, and with
    /// Share on offer.
    #[test]
    fn no_width_crowds_the_left_and_right_controls_of_the_bar() {
        use egui_kittest::kittest::Queryable;
        let mut w = 330.0_f32;
        while w <= 900.0 {
            let mut h = crate::testing::cpu_harness_state(
                [w, 120.0],
                crate::theme::LIGHT,
                |ui, pane: &mut Option<Pane>| {
                    let pane = pane.get_or_insert_with(|| {
                        let mut pn = Pane::new(ui.ctx());
                        pn.share_visible = true;
                        pn.view.pages = vec![vec2(600.0, 800.0); 12];
                        pn.view.current_page = 2;
                        pn
                    });
                    let b = Build {
                        diagnostics: &[],
                        building: false,
                        note: None,
                        failed: false,
                        status: None,
                        pdf_freshness: PdfFreshness::Fresh,
                        id: 0,
                        problems_open: false,
                        raw_log_open: false,
                        source: &|_, _, _| Vec::new(),
                    };
                    pane.show(ui, &crate::theme::LIGHT, &b);
                },
                None,
            );
            h.run_steps(2);
            let left_edge = h
                .query_by_label("Zoom in")
                .or_else(|| h.query_by_label("Zoom level"))
                .unwrap()
                .rect()
                .right();
            let right_edge = [
                "Search in the PDF",
                "Document outline",
                "Page thumbnails",
                "Present full screen",
                "Open in external viewer",
                "Share for review",
                "Export PDF",
                "More",
            ]
            .into_iter()
            .filter_map(|lbl| h.query_by_label(lbl).map(|n| n.rect().left()))
            .fold(f32::INFINITY, f32::min);
            assert!(
                left_edge + 4.0 <= right_edge,
                "w={w}: left controls end at {left_edge}, right ones start at {right_edge}"
            );
            // Share is on the bar when there is room, and in `More` otherwise.
            assert_eq!(
                h.query_by_label("Share for review").is_some(),
                w > 644.0,
                "w={w}"
            );
            w += 3.0;
        }
    }
}
