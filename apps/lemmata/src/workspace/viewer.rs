//! FileViewer.svelte: images and PDFs of the project open read-only in a tab.

use super::*;

use crate::icons;
use crate::pdf::view::PdfView;
use crate::theme::Palette;
use crate::widgets::{self, Button, Kind, MenuItem, MenuResult, Size};
use eframe::egui::{
    self, Color32, ColorImage, FontId, Rect, Sense, Shadow, Stroke, TextureHandle, Ui, pos2, vec2,
};

/// Calm top banner shown above a generated `latexdiff` PDF tab (`OV-3`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffBanner {
    pub label: String,
    pub diff_tex: String,
}

/// One `.tex` reference (`\includegraphics`) pointing at an image opened in `Viewer::Image` (`OV-7`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageUse {
    pub file: String,
    pub line: usize,
}

/// Actions emitted by `viewer::show_actions` for `Workspace` to handle (`OV-3`, `OV-7`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    OpenUrl(String),
    /// Open the generated `diff.tex` source from a `DiffBanner` (`OV-3`).
    OpenDiffTex(String),
    /// Jump to an `\includegraphics` occurrence from the `"Used in N places"` popover (`OV-7`).
    JumpToUse {
        file: String,
        line: usize,
    },
    /// Insert a normalized `\includegraphics` snippet into the last active `.tex` buffer (`OV-7`).
    InsertInEditor {
        path: String,
        snippet: String,
    },
}

pub enum Viewer {
    Loading,
    Error(String),
    Pdf {
        view: Box<PdfView>,
        banner: Option<DiffBanner>,
    },
    Image {
        image: Option<ColorImage>,
        /// Full-resolution GPU texture owned exclusively by this viewer tab, kept strictly
        /// separate from `writing::images`'s 32 MiB thumbnail LRU (`OV-7`).
        tex: Option<TextureHandle>,
        size: [usize; 2],
        /// Original file byte length captured from the already-read bytes (zero extra `stat()`, `OV-7`).
        size_bytes: usize,
        /// Project `.tex` occurrences referencing this image (`OV-7`).
        uses: Vec<ImageUse>,
        /// Whether the `"Used in N places"` popover is currently open.
        uses_open: bool,
        /// Shown at 100 % instead of fitted; a click switches.
        actual: bool,
    },
}

#[allow(dead_code)]
impl Viewer {
    /// Replaces the PDF bytes of an already-open PDF tab, clearing stale rasterized textures so
    /// rebuilding `diff.pdf` updates the tab cleanly while preserving any `DiffBanner` (`OV-3`).
    pub fn reload_pdf_bytes(&mut self, bytes: Vec<u8>) {
        if let Viewer::Pdf { view, .. } = self {
            view.clear_textures();
            view.load(bytes);
        }
    }

    /// Attaches or clears a `DiffBanner` on an open PDF viewer tab (`OV-3`).
    pub fn set_diff_banner(&mut self, next: Option<DiffBanner>) {
        if let Viewer::Pdf { banner, .. } = self {
            *banner = next;
        }
    }

    /// Updates the `\includegraphics` usage list displayed in `Viewer::Image`'s toolbar (`OV-7`).
    pub fn set_image_uses(&mut self, next: Vec<ImageUse>) {
        if let Viewer::Image {
            uses, uses_open, ..
        } = self
        {
            *uses = next;
            if uses.is_empty() {
                *uses_open = false;
            }
        }
    }

    pub fn pdf_view(&self) -> Option<&PdfView> {
        match self {
            Viewer::Pdf { view, .. } => Some(view),
            _ => None,
        }
    }

    pub fn pdf_view_mut(&mut self) -> Option<&mut PdfView> {
        match self {
            Viewer::Pdf { view, .. } => Some(view),
            _ => None,
        }
    }
}

/// Formats an already-read image file size for the `Viewer::Image` toolbar (`OV-7`).
pub fn format_file_size(bytes: usize) -> String {
    super::tree::format_size(bytes as u64)
}

/// Builds the normalized forward-slash `\includegraphics` snippet for `"Insert in editor"` (`OV-7`).
pub fn includegraphics_snippet(path: &str) -> String {
    let safe = crate::writing::table::sanitize_figure_path(path);
    format!("\\includegraphics[width=0.8\\linewidth]{{{safe}}}")
}

/// Toolbar label for the image reference counter (`OV-7`).
pub fn used_in_label(count: usize) -> String {
    match count {
        0 => "Unused".to_owned(),
        1 => "Used in 1 place".to_owned(),
        n => format!("Used in {n} places"),
    }
}

/// Longest side a texture may have (wgpu's default limit): egui refuses bigger ones.
const MAX_SIDE: u32 = 8192;

/// Decodes an image file, off the UI thread.
pub fn decode(path: &str, bytes: &[u8]) -> Result<ColorImage, String> {
    decode_sized(path, bytes).map(|(image, _)| image)
}

/// `decode`, and the picture's own size in pixels: the texture may be a scaled-down copy.
pub fn decode_sized(path: &str, bytes: &[u8]) -> Result<(ColorImage, [usize; 2]), String> {
    if path.to_lowercase().ends_with(".svg") {
        return decode_svg(path, bytes).map(|i| {
            let size = i.size;
            (i, size)
        });
    }
    let bad = |e: image::ImageError| format!("Could not open {path}: {e}");
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Could not open {path}: {e}"))?;
    // A file can declare any size; past this it isn't a figure but a way to fill memory.
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(40_000);
    limits.max_image_height = Some(40_000);
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    use image::ImageDecoder;
    let mut decoder = reader.into_decoder().map_err(bad)?;
    // A phone's portrait photo is stored sideways, with a tag that says how to turn it.
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(bad)?;
    img.apply_orientation(orientation);
    let size = [img.width() as usize, img.height() as usize];
    // Textures are at most MAX_SIDE a side: a bigger image is shown scaled down.
    let img = if img.width() > MAX_SIDE || img.height() > MAX_SIDE {
        img.thumbnail(MAX_SIDE, MAX_SIDE)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok((
        ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], &rgba),
        size,
    ))
}

fn svg_fontdb() -> std::sync::Arc<resvg::usvg::fontdb::Database> {
    static DB: std::sync::OnceLock<std::sync::Arc<resvg::usvg::fontdb::Database>> =
        std::sync::OnceLock::new();
    DB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_font_data(crate::theme::IBM_PLEX_SANS_400.to_vec());
        std::sync::Arc::new(db)
    })
    .clone()
}

fn decode_svg(path: &str, bytes: &[u8]) -> Result<ColorImage, String> {
    const MAX_BYTES: usize = 8_000_000;
    const MAX_PIXELS: usize = 4_000_000;
    if bytes.len() > MAX_BYTES {
        return Err(format!("Could not open {path}: SVG is too large"));
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return Err(format!(
            "Could not open {path}: compressed SVG is not supported"
        ));
    }
    let mut options = resvg::usvg::Options {
        font_family: "IBM Plex Sans".into(),
        fontdb: svg_fontdb(),
        ..Default::default()
    };
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let tree = resvg::usvg::Tree::from_data(bytes, &options)
        .map_err(|e| format!("Could not open {path}: {e}"))?;
    let size = tree.size().to_int_size();
    let (w, h) = (size.width() as usize, size.height() as usize);
    if w == 0
        || h == 0
        || w.max(h) > MAX_SIDE as usize
        || w.checked_mul(h).is_none_or(|n| n > MAX_PIXELS)
    {
        return Err(format!(
            "Could not open {path}: SVG dimensions are too large"
        ));
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size.width(), size.height())
        .ok_or_else(|| format!("Could not open {path}: SVG dimensions are too large"))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::default(),
        &mut pixmap.as_mut(),
    );
    Ok(ColorImage::from_rgba_premultiplied([w, h], pixmap.data()))
}

/// Shows the file and returns any viewer action (PDF URL, `DiffBanner` `"Open diff .tex"`,
/// image `"Used in N places"` jump, or `"Insert in editor"`, `OV-3` / `OV-7`).
pub fn show_actions(ui: &mut Ui, p: &Palette, path: &str, v: &mut Viewer) -> Option<Action> {
    let mut action = None;
    let area = ui.max_rect();
    ui.painter().rect_filled(area, 0, p.pdf_ground);
    let msg = |ui: &mut Ui, text: &str| {
        ui.painter().text(
            area.min + vec2(24.0, 24.0),
            egui::Align2::LEFT_TOP,
            text,
            FontId::proportional(13.0),
            p.muted,
        );
    };
    match v {
        Viewer::Loading => msg(ui, "Loading…"),
        Viewer::Error(e) => msg(ui, e),
        Viewer::Pdf { view, banner } => {
            let pdf_area = if let Some(b) = banner.as_ref() {
                let bar_h = 36.0_f32.min(area.height().max(0.0));
                let bar = Rect::from_min_size(area.min, vec2(area.width().max(0.0), bar_h));
                ui.painter().rect_filled(bar, 0, p.surface);
                ui.painter().hline(
                    bar.x_range(),
                    bar.bottom() - 0.5,
                    Stroke::new(1.0, p.border),
                );
                if bar.width() >= 28.0 && bar.height() >= 20.0 {
                    let inner = bar.shrink2(vec2(12.0_f32.min(bar.width() * 0.25), 0.0));
                    let mut tb = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(inner)
                            .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    );
                    tb.set_clip_rect(inner);
                    tb.spacing_mut().item_spacing.x = 8.0;
                    if !b.diff_tex.is_empty() && inner.width() >= 110.0 {
                        let btn_label = if inner.width() >= 220.0 {
                            "Open diff .tex"
                        } else {
                            "Diff .tex"
                        };
                        if Button::new(btn_label)
                            .size(Size::Sm)
                            .with_icon(icons::FILE_TEXT)
                            .show(&mut tb, p)
                            .clicked()
                        {
                            action = Some(Action::OpenDiffTex(b.diff_tex.clone()));
                        }
                    }
                    tb.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        icons::show(ui, icons::GIT_BRANCH, 14.0, p.accent);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&b.label)
                                    .font(FontId::new(12.5, crate::theme::font::sans_500()))
                                    .color(p.ink),
                            )
                            .truncate(),
                        );
                    });
                }
                Rect::from_min_max(pos2(area.left(), bar.bottom()), area.max)
            } else {
                area
            };
            // A PDF of the project: no SyncTeX.
            let mut pdf_ui = ui.new_child(egui::UiBuilder::new().max_rect(pdf_area));
            if let Some(super::super::pdf::view::Event::OpenUrl(u)) = view.show(&mut pdf_ui, p) {
                action = Some(Action::OpenUrl(u));
            }
        }
        Viewer::Image {
            image,
            tex,
            size,
            size_bytes,
            uses,
            uses_open,
            actual,
        } => {
            let tex = tex.get_or_insert_with(|| {
                ui.ctx().load_texture(
                    format!("viewer-{path}"),
                    image.take().unwrap_or_default(),
                    egui::TextureOptions::LINEAR,
                )
            });
            // Compact 4.0 image viewer toolbar (replaces the hidden LaTeX formatting bar).
            let bar_h = 40.0_f32.min(area.height().max(0.0));
            let bar = Rect::from_min_size(area.min, vec2(area.width().max(0.0), bar_h));
            ui.painter().rect_filled(bar, 0, p.surface);
            ui.painter().hline(
                bar.x_range(),
                bar.bottom() - 0.5,
                Stroke::new(1.0, p.border),
            );
            let name = path.rsplit('/').next().unwrap_or(path);
            let size_text = (*size_bytes > 0).then(|| format_file_size(*size_bytes));
            if bar.width() >= 28.0 && bar.height() >= 20.0 {
                let inner = bar.shrink2(vec2(12.0_f32.min(bar.width() * 0.25), 0.0));
                let mut tb = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                );
                tb.set_clip_rect(inner);
                tb.spacing_mut().item_spacing.x = 6.0;
                if Button::new("100%")
                    .size(Size::Sm)
                    .kind(if *actual { Kind::Primary } else { Kind::Ghost })
                    .show(&mut tb, p)
                    .clicked()
                {
                    *actual = true;
                }
                if Button::new("Fit")
                    .size(Size::Sm)
                    .kind(if !*actual { Kind::Primary } else { Kind::Ghost })
                    .show(&mut tb, p)
                    .clicked()
                {
                    *actual = false;
                }
                if bar.width() >= 340.0 {
                    let insert_lbl = if bar.width() >= 440.0 {
                        "Insert in editor"
                    } else {
                        "Insert"
                    };
                    if Button::new(insert_lbl)
                        .size(Size::Sm)
                        .with_icon(icons::PLUS)
                        .show(&mut tb, p)
                        .on_hover_text("Insert \\includegraphics into the active .tex file")
                        .clicked()
                    {
                        action = Some(Action::InsertInEditor {
                            path: path.to_owned(),
                            snippet: includegraphics_snippet(path),
                        });
                    }
                }
                if bar.width() >= 480.0 {
                    let was_open = *uses_open;
                    let lbl = used_in_label(uses.len());
                    let resp = Button::new(&lbl)
                        .size(Size::Sm)
                        .kind(Kind::Ghost)
                        .enabled(!uses.is_empty())
                        .on(*uses_open && !uses.is_empty())
                        .show(&mut tb, p);
                    let resp = if uses.is_empty() {
                        resp.on_disabled_hover_text(
                            "Not referenced by \\includegraphics in this project",
                        )
                    } else {
                        resp.on_hover_text("Show where this image is included")
                    };
                    if resp.clicked() && !uses.is_empty() {
                        *uses_open = !was_open;
                    }
                    if *uses_open && !uses.is_empty() {
                        let labels: Vec<String> = uses
                            .iter()
                            .map(|u| format!("{}:{}", u.file, u.line))
                            .collect();
                        let items: Vec<MenuItem<'_>> = labels
                            .iter()
                            .map(|l| MenuItem::new(icons::FILE_TEXT, l))
                            .collect();
                        match widgets::drop_menu(
                            ui.ctx(),
                            p,
                            egui::Id::unique(("image-uses-menu", path)),
                            resp.rect,
                            true,
                            &items,
                        ) {
                            MenuResult::Clicked(idx) => {
                                *uses_open = false;
                                if let Some(u) = uses.get(idx) {
                                    action = Some(Action::JumpToUse {
                                        file: u.file.clone(),
                                        line: u.line,
                                    });
                                }
                            }
                            MenuResult::Closed => *uses_open = false,
                            MenuResult::Open => {}
                        }
                    }
                } else {
                    *uses_open = false;
                }
                tb.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    icons::show(ui, icons::IMAGE, 14.5, p.muted);
                    if ui.available_width() > 140.0 {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(name)
                                    .font(FontId::new(13.0, crate::theme::font::sans_500()))
                                    .color(p.ink),
                            )
                            .truncate(),
                        );
                        let meta = match &size_text {
                            Some(sz) => format!("{} × {} px · {sz}", size[0], size[1]),
                            None => format!("{} × {} px", size[0], size[1]),
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(meta)
                                    .font(FontId::monospace(11.5))
                                    .color(p.muted),
                            )
                            .truncate(),
                        );
                    } else {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(name)
                                    .font(FontId::new(13.0, crate::theme::font::sans_500()))
                                    .color(p.ink),
                            )
                            .truncate(),
                        );
                    }
                });
            }

            let canvas = Rect::from_min_max(pos2(area.left(), bar.bottom()), area.max);
            let natural =
                vec2(size[0].max(1) as f32, size[1].max(1) as f32) / ui.ctx().pixels_per_point();
            let pad = 24.0_f32.min(canvas.width().min(canvas.height()).max(0.0) * 0.25);
            let stage = canvas.shrink(pad);
            let fitted = if stage.width() > 0.0 && stage.height() > 0.0 {
                let k = (stage.width() / natural.x)
                    .min(stage.height() / natural.y)
                    .clamp(0.0, 1.0);
                natural * k
            } else {
                vec2(0.0, 0.0)
            };
            let dark_mode = p.dark;
            let mut clicked = false;
            let mut draw = |ui: &mut Ui, rect: Rect| {
                let painter = ui.painter();
                painter.add(
                    Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(40),
                    }
                    .as_shape(rect, 0),
                );
                painter.add(
                    Shadow {
                        offset: [0, 1],
                        blur: 3,
                        spread: 0,
                        color: Color32::from_black_alpha(46),
                    }
                    .as_shape(rect, 0),
                );
                checkerboard(painter, rect, dark_mode);
                painter.image(
                    tex.id(),
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                let r = ui.interact(rect, ui.scope_id().with("image"), Sense::click());
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, path));
                if r.on_hover_cursor(if *actual {
                    egui::CursorIcon::ZoomOut
                } else {
                    egui::CursorIcon::ZoomIn
                })
                .clicked()
                {
                    clicked = true;
                }
            };
            if *actual {
                if canvas.width() > 0.0 && canvas.height() > 0.0 {
                    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(canvas));
                    egui::ScrollArea::both()
                        .id_salt(("viewer", path))
                        .auto_shrink([false, false])
                        .show(&mut c, |ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(natural + vec2(48.0, 48.0), Sense::hover());
                            draw(
                                ui,
                                Rect::from_min_size(rect.min + vec2(24.0, 24.0), natural),
                            );
                        });
                }
            } else if fitted.x > 0.0 && fitted.y > 0.0 {
                draw(ui, Rect::from_center_size(stage.center(), fitted));
            }
            if clicked {
                *actual = !*actual;
            }
            // Quiet status pill at bottom-left, truncated to fit inside `canvas`.
            if canvas.width() >= 64.0 && canvas.height() >= 36.0 {
                let text = match &size_text {
                    Some(sz) => format!(
                        "{name} · {} × {} px · {sz} · click to {}",
                        size[0],
                        size[1],
                        if *actual { "fit" } else { "view at 100%" }
                    ),
                    None => format!(
                        "{name} · {} × {} px · click to {}",
                        size[0],
                        size[1],
                        if *actual { "fit" } else { "view at 100%" }
                    ),
                };
                let mut job = egui::text::LayoutJob::simple_singleline(
                    text,
                    FontId::proportional(12.0),
                    p.muted,
                );
                job.wrap.max_width = (canvas.width() - 42.0).max(20.0);
                job.wrap.max_rows = 1;
                job.wrap.overflow_character = Some('…');
                let g = ui.fonts_mut(|f| f.layout_job(job));
                let r = Rect::from_min_size(
                    pos2(
                        canvas.left() + 12.0,
                        (canvas.bottom() - 10.0 - g.size().y - 6.0).max(canvas.top() + 4.0),
                    ),
                    vec2(
                        (g.size().x + 18.0).min(canvas.width() - 24.0),
                        g.size().y + 6.0,
                    ),
                );
                let pill_painter = ui.painter().with_clip_rect(canvas);
                pill_painter.rect(
                    r,
                    crate::theme::R_SM,
                    p.surface,
                    Stroke::new(1.0, p.border),
                    egui::StrokeKind::Inside,
                );
                pill_painter
                    .with_clip_rect(r.shrink2(vec2(4.0, 0.0)))
                    .galley(r.min + vec2(9.0, 3.0), g, p.muted);
            }
        }
    }
    action
}

/// The 16 px checkerboard behind transparent images, adapted for light and dark themes.
fn checkerboard(painter: &egui::Painter, rect: Rect, dark: bool) {
    let (base, alt) = if dark {
        (
            Color32::from_rgb(0x20, 0x26, 0x2e),
            Color32::from_rgb(0x28, 0x30, 0x3a),
        )
    } else {
        (Color32::WHITE, Color32::from_rgb(0xec, 0xec, 0xec))
    };
    painter.rect_filled(rect, 0, base);
    // Only the cells on screen: an 8192 px image at 100 % has half a million of them.
    let visible = rect.intersect(painter.clip_rect());
    let c = painter.with_clip_rect(visible);
    let mut row = ((visible.top() - rect.top()) / 8.0).floor().max(0.0) as u32;
    while rect.top() + row as f32 * 8.0 < visible.bottom() {
        let y = rect.top() + row as f32 * 8.0;
        let off = if row.is_multiple_of(2) { 8.0 } else { 0.0 };
        let first = ((visible.left() - rect.left() - off) / 16.0)
            .floor()
            .max(0.0);
        let mut x = rect.left() + off + first * 16.0;
        while x < visible.right() {
            c.rect_filled(Rect::from_min_size(pos2(x, y), vec2(8.0, 8.0)), 0, alt);
            x += 16.0;
        }
        row += 1;
    }
}

impl Workspace {
    /// The editor of the open file.
    pub fn active_editor(&mut self) -> Option<&mut Editor> {
        let a = self.tabs.active.clone()?;
        self.tabs.editors.get_mut(&a)
    }

    // ── OV-7: Image viewer usages & actions ───────────────────────────────────

    /// Finds `\includegraphics` / `\includesvg` references to `path` across currently open `.tex`
    /// editors (instantaneous, zero UI-thread disk I/O). Closed `.tex` files are scanned off-thread
    /// by [`Self::refresh_image_uses_async`].
    pub(crate) fn image_uses(&self, path: &str) -> Vec<viewer::ImageUse> {
        let mut uses = Vec::new();
        let mut open_tex: Vec<&FileKey> = self
            .tabs
            .editors
            .keys()
            .filter(|k| k.to_ascii_lowercase().ends_with(".tex"))
            .collect();
        open_tex.sort();
        for file in open_tex {
            let text = self.tabs.editors[file].doc.text();
            uses.extend(scan_image_uses_in_text(
                path,
                file,
                &text,
                &self.analysis.lookups.graphicspaths,
                &self.analysis.lookups.files,
            ));
        }
        uses.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
        uses.dedup();
        uses
    }

    /// Scans all project `.tex` files off-thread (preferring unsaved open editor buffers) and
    /// updates `Viewer::Image`'s `"Used in N places"` list without blocking the UI thread (`OV-7`).
    pub(super) fn refresh_image_uses_async(&self, backend: &Backend, image_path: &str) {
        let target = image_path.to_owned();
        let root = self.info.root.clone();
        let trusted = self.trusted;
        let graphicspaths = self.analysis.lookups.graphicspaths.clone();
        let project_files = self.analysis.lookups.files.clone();
        let open_tex: HashMap<String, String> = self
            .tabs
            .editors
            .iter()
            .filter(|(k, _)| k.to_ascii_lowercase().ends_with(".tex"))
            .map(|(k, ed)| (k.as_str().to_owned(), ed.doc.text()))
            .collect();
        let mut tex_files: Vec<String> = project_files
            .iter()
            .filter(|f| f.to_ascii_lowercase().ends_with(".tex"))
            .cloned()
            .collect();
        for k in open_tex.keys() {
            if !tex_files.contains(k) {
                tex_files.push(k.clone());
            }
        }
        tex_files.sort();
        Self::job(
            backend,
            move |_| {
                let mut uses = Vec::new();
                for file in &tex_files {
                    let text = if let Some(open) = open_tex.get(file) {
                        open.clone()
                    } else {
                        let Ok(disk) = lemmata_env::fs::read_project_text(
                            &root,
                            trusted,
                            std::path::Path::new(file),
                            lemmata_env::fs::TEXT_LIMIT,
                        ) else {
                            continue;
                        };
                        disk
                    };
                    uses.extend(scan_image_uses_in_text(
                        &target,
                        file,
                        &text,
                        &graphicspaths,
                        &project_files,
                    ));
                }
                uses.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
                uses.dedup();
                (target, uses)
            },
            move |ws, _, (path, uses)| {
                if let Some(v) = ws.tabs.viewers.get_mut(&path) {
                    v.set_image_uses(uses);
                }
            },
        );
    }

    pub(super) fn refresh_open_image_viewers_uses(&self, backend: &Backend) {
        let image_tabs: Vec<FileKey> = self
            .tabs
            .viewers
            .iter()
            .filter(|(_, v)| matches!(v, viewer::Viewer::Image { .. }))
            .map(|(k, _)| k.clone())
            .collect();
        for path in image_tabs {
            self.refresh_image_uses_async(backend, path.as_str());
        }
    }

    /// Last active `.tex` editor tab (falling back to open `info.main` or the latest open `.tex`
    /// tab) for `"Insert in editor"` from an image viewer (`OV-7`).
    fn target_tex_editor(&self) -> Option<FileKey> {
        if let Some(p) = &self.tabs.last_tex_editor
            && self.tabs.editors.contains_key(p)
            && p.to_ascii_lowercase().ends_with(".tex")
        {
            return Some(p.clone());
        }
        if self.tabs.editors.contains_key(&self.info.main)
            && self.info.main.to_ascii_lowercase().ends_with(".tex")
        {
            return Some(self.info.main.as_str().into());
        }
        self.tabs
            .list
            .iter()
            .rev()
            .find(|t| {
                self.tabs.editors.contains_key(*t) && t.to_ascii_lowercase().ends_with(".tex")
            })
            .cloned()
    }

    /// Dispatches actions returned by [`viewer::show_actions`] (`OV-3`, `OV-7`).
    pub(crate) fn handle_viewer_action(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        action: viewer::Action,
    ) {
        match action {
            viewer::Action::OpenUrl(url) => {
                self.spawn(backend, move |shell| Msg::Done(shell.open_url(url)));
            }
            viewer::Action::OpenDiffTex(tex_rel) => {
                self.open_file(backend, &tex_rel);
            }
            viewer::Action::JumpToUse { file, line } => {
                self.goto(backend, &file, line);
            }
            viewer::Action::InsertInEditor { path: _, snippet } => {
                let Some(target) = self.target_tex_editor() else {
                    self.notice("Open a .tex file first to insert this figure.", Tone::Info);
                    return;
                };
                let indent = self.indent;
                if let Some(ed) = self.tabs.editors.get_mut(&target) {
                    let before = ed.doc.version;
                    ed.insert_literal_block(&snippet, indent);
                    if ed.doc.version != before {
                        ed.mark_reported();
                        self.saves.buffers.edit(
                            &target,
                            Instant::now(),
                            Self::autosave_ms(settings),
                        );
                    }
                }
                if !self.tabs.list.iter().any(|t| t == &target) {
                    self.tabs.list.push(target.clone());
                }
                self.tabs.active = Some(target.clone());
                self.tabs.last_tex_editor = Some(target);
                self.needs_package(backend, "graphicx".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn the_checkerboard_paints_only_what_is_on_screen() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let clip = Rect::from_min_size(pos2(4000.0, 4000.0), vec2(100.0, 100.0));
            let painter = ui.painter().with_clip_rect(clip);
            checkerboard(
                &painter,
                Rect::from_min_size(pos2(0.0, 0.0), vec2(8192.0, 8192.0)),
                false,
            );
        });
        out.textures_delta.clear();
        assert!(out.shapes.len() < 500, "{} shapes", out.shapes.len());
        assert!(out.shapes.len() > 50);
    }

    #[test]
    fn tiff_and_bmp_open_and_a_huge_picture_reports_its_own_size() {
        for format in [image::ImageFormat::Tiff, image::ImageFormat::Bmp] {
            let mut bytes = Vec::new();
            image::RgbImage::from_pixel(3, 2, image::Rgb([9, 9, 9]))
                .write_to(&mut std::io::Cursor::new(&mut bytes), format)
                .unwrap();
            let (img, size) = decode_sized("f", &bytes).unwrap();
            assert_eq!((img.size, size), ([3, 2], [3, 2]));
        }
        let mut wide = Vec::new();
        image::RgbImage::new(9000, 1)
            .write_to(
                &mut std::io::Cursor::new(&mut wide),
                image::ImageFormat::Png,
            )
            .unwrap();
        let (img, size) = decode_sized("wide.png", &wide).unwrap();
        assert_eq!(size, [9000, 1]);
        assert_eq!(img.size[0], 8192, "the texture is the scaled copy");
    }

    #[test]
    fn svg_paths_text_and_transparency_render_offline() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><path fill="#ff0000" d="M0 0h20v10H0z"/><text x="2" y="8" fill="#000000">A</text></svg>"##;
        let img = decode("figure.svg", svg).unwrap();
        assert_eq!(img.size, [20, 10]);
        assert_eq!(img.pixels[0], Color32::RED);
        let transparent = br##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><path fill="#ff0000" d="M0 0h2v2H0z"/></svg>"##;
        let img = decode("transparent.svg", transparent).unwrap();
        assert_eq!(img.pixels[0], Color32::RED);
        assert_eq!(img.pixels[15], Color32::TRANSPARENT);
    }

    #[test]
    fn svg_text_uses_bundled_fonts() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><text x="1" y="16" font-size="16" fill="#000000">A</text></svg>"##;
        let img = decode("text.svg", svg).unwrap();
        assert!(img.pixels.iter().any(|p| p.a() > 0), "text did not render");
    }

    #[test]
    fn gzip_svg_is_rejected_before_decompression() {
        let bytes = [
            31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 21, 204, 49, 14, 131, 48, 12, 64, 209, 171, 88, 238,
            142, 173, 148, 9, 37, 153, 187, 244, 16, 72, 144, 56, 82, 104, 81, 99, 97, 196, 233,
            75, 182, 63, 60, 125, 223, 142, 12, 231, 86, 63, 45, 160, 168, 238, 19, 145, 153, 13,
            246, 28, 190, 191, 76, 142, 153, 233, 22, 8, 86, 22, 149, 128, 35, 130, 172, 37, 139,
            246, 140, 126, 159, 85, 32, 149, 90, 3, 62, 82, 186, 49, 35, 44, 1, 223, 12, 44, 238,
            112, 47, 190, 144, 162, 239, 135, 248, 7, 13, 82, 69, 78, 105, 0, 0, 0,
        ];
        assert!(decode("bomb.svg", &bytes).is_err());
    }

    #[test]
    fn svg_embedded_png_is_allowed_but_external_hrefs_are_not_read() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="4" height="4"><image xlink:href="data:image/png;base64,{data}" width="4" height="4"/></svg>"#
        );
        let img = decode("embedded.svg", svg.as_bytes()).unwrap();
        assert_eq!(img.pixels[0], Color32::RED);
        for href in ["file:///etc/passwd", "https://example.com/spy.png"] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="4" height="4"><image xlink:href="{href}" width="4" height="4"/></svg>"#
            );
            let img = decode("external.svg", svg.as_bytes()).unwrap();
            assert!(img.pixels.iter().all(|p| *p == Color32::TRANSPARENT));
        }
    }

    #[test]
    fn svg_malformed_xml_and_excessive_dimensions_are_rejected() {
        assert!(decode("broken.svg", b"<svg><path></svg>").is_err());
        let huge = br#"<svg xmlns="http://www.w3.org/2000/svg" width="1000000000" height="1000000000"><path d="M0 0h1v1H0z"/></svg>"#;
        assert!(decode("huge.svg", huge).is_err());
    }

    #[test]
    fn image_viewer_geometry_stays_valid_across_viewport_matrix() {
        for &size in crate::testing::VIEWPORT_MATRIX {
            let mut h = crate::testing::cpu_harness_state(
                size,
                crate::theme::LIGHT,
                |ui, v: &mut Option<Viewer>| {
                    let viewer = v.get_or_insert_with(|| {
                        let img = egui::ColorImage::filled([8, 8], Color32::RED);
                        let tex =
                            ui.ctx()
                                .load_texture("test-img", img, egui::TextureOptions::LINEAR);
                        Viewer::Image {
                            image: None,
                            tex: Some(tex),
                            size: [1920, 1080],
                            size_bytes: 1_468_006,
                            uses: vec![
                                ImageUse {
                                    file: "main.tex".into(),
                                    line: 42,
                                },
                                ImageUse {
                                    file: "appendix.tex".into(),
                                    line: 12,
                                },
                            ],
                            uses_open: false,
                            actual: false,
                        }
                    });
                    show_actions(
                        ui,
                        &crate::theme::LIGHT,
                        "figures/very_long_diagram_filename_for_overlap_check.png",
                        viewer,
                    );
                },
                None,
            );
            h.run_steps(2);
            crate::testing::assert_ui_geometry(&h, &format!("image viewer size={size:?}"));
        }
    }

    #[test]
    fn pdf_diff_banner_renders_cleanly_and_emits_open_diff_tex_action() {
        use egui_kittest::kittest::Queryable;
        for &size in crate::testing::VIEWPORT_MATRIX {
            let mut h = crate::testing::cpu_harness_state(
                size,
                crate::theme::LIGHT,
                |ui, v: &mut Option<Viewer>| {
                    let viewer = v.get_or_insert_with(|| Viewer::Pdf {
                        view: Box::new(PdfView::new(ui.ctx(), egui::Id::unique("diff-test-pdf"))),
                        banner: Some(DiffBanner {
                            label: "Changes since v1.0 (3f91a2c)".into(),
                            diff_tex: ".lemmata/diff/diff.tex".into(),
                        }),
                    });
                    show_actions(ui, &crate::theme::LIGHT, ".lemmata/diff/diff.pdf", viewer);
                },
                None,
            );
            h.run_steps(2);
            crate::testing::assert_ui_geometry(&h, &format!("diff banner size={size:?}"));
        }

        // Clicking "Open diff .tex" emits Action::OpenDiffTex with the exact diff_tex path.
        let mut h = crate::testing::cpu_harness_state(
            [800.0, 500.0],
            crate::theme::LIGHT,
            |ui, state: &mut (Option<Viewer>, Option<Action>)| {
                let viewer = state.0.get_or_insert_with(|| Viewer::Pdf {
                    view: Box::new(PdfView::new(ui.ctx(), egui::Id::unique("diff-click-pdf"))),
                    banner: Some(DiffBanner {
                        label: "Changes since v1.0".into(),
                        diff_tex: ".lemmata/diff/diff.tex".into(),
                    }),
                });
                if let Some(a) =
                    show_actions(ui, &crate::theme::LIGHT, ".lemmata/diff/diff.pdf", viewer)
                {
                    state.1 = Some(a);
                }
            },
            (None, None),
        );
        h.run_steps(2);
        h.get_by_label("Open diff .tex").click();
        h.run_steps(2);
        assert_eq!(
            h.state().1,
            Some(Action::OpenDiffTex(".lemmata/diff/diff.tex".into()))
        );
    }

    #[test]
    fn image_toolbar_emits_insert_and_used_in_jump_actions() {
        use egui_kittest::kittest::Queryable;
        let mut h = crate::testing::cpu_harness_state(
            [900.0, 560.0],
            crate::theme::LIGHT,
            |ui, state: &mut (Option<Viewer>, Vec<Action>)| {
                let viewer = state.0.get_or_insert_with(|| {
                    let img = egui::ColorImage::filled([8, 8], Color32::RED);
                    let tex =
                        ui.ctx()
                            .load_texture("test-img-act", img, egui::TextureOptions::LINEAR);
                    Viewer::Image {
                        image: None,
                        tex: Some(tex),
                        size: [640, 480],
                        size_bytes: 12_288,
                        uses: vec![
                            ImageUse {
                                file: "main.tex".into(),
                                line: 27,
                            },
                            ImageUse {
                                file: "sec/results.tex".into(),
                                line: 9,
                            },
                        ],
                        uses_open: false,
                        actual: false,
                    }
                });
                if let Some(a) = show_actions(ui, &crate::theme::LIGHT, r"figures\plot.png", viewer)
                {
                    state.1.push(a);
                }
            },
            (None, Vec::new()),
        );
        h.run_steps(2);
        h.get_by_label("Insert in editor").click();
        h.run_steps(2);
        assert_eq!(
            h.state().1.last(),
            Some(&Action::InsertInEditor {
                path: r"figures\plot.png".into(),
                snippet: r"\includegraphics[width=0.8\linewidth]{figures/plot.png}".into(),
            })
        );

        // Open "Used in 2 places" popover and click the second reference.
        h.get_by_label("Used in 2 places").click();
        h.run_steps(2);
        h.get_by_label("sec/results.tex:9").click();
        h.run_steps(2);
        assert_eq!(
            h.state().1.last(),
            Some(&Action::JumpToUse {
                file: "sec/results.tex".into(),
                line: 9,
            })
        );
    }

    #[test]
    fn file_size_formatting_usage_labels_and_includegraphics_snippet() {
        assert_eq!(format_file_size(0), "0 B");
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2.0 KB");
        assert_eq!(format_file_size(1_468_006), "1.4 MB");

        assert_eq!(used_in_label(0), "Unused");
        assert_eq!(used_in_label(1), "Used in 1 place");
        assert_eq!(used_in_label(3), "Used in 3 places");

        assert_eq!(
            includegraphics_snippet(r".\figures\plot_100%.png"),
            r"\includegraphics[width=0.8\linewidth]{figures/plot_100\%.png}"
        );
    }

    #[test]
    fn reload_pdf_bytes_preserves_diff_banner() {
        let ctx = egui::Context::default();
        let banner = DiffBanner {
            label: "Changes since HEAD~1".into(),
            diff_tex: ".lemmata/diff/diff.tex".into(),
        };
        let mut viewer = Viewer::Pdf {
            view: Box::new(PdfView::new(&ctx, egui::Id::unique("reload-diff-test"))),
            banner: Some(banner.clone()),
        };
        viewer.reload_pdf_bytes(b"%PDF-1.4\n%%EOF\n".to_vec());
        match &viewer {
            Viewer::Pdf { banner: got, .. } => assert_eq!(got.as_ref(), Some(&banner)),
            _ => panic!("expected Viewer::Pdf"),
        }
    }
}
