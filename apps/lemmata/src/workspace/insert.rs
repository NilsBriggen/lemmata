//! Insert figure (FigureDialog.svelte), insert table (TableDialog.svelte), and pasted screenshots.

use super::{Tone, Workspace};
use crate::backend::{Backend, Msg};
use crate::icons;
use crate::theme::Palette;
use crate::widgets::{self, Button, Kind};
use crate::writing::{images as thumb_images, table};
use eframe::egui::{self, Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use std::path::Path;

/// Inserts `figure_snippet(rel)` safely (falling back to literal insert if the filename contains
/// `$0`, which `snippet::parse` would otherwise strip as an exit stop).
fn insert_figure_snippet(
    ed: &mut crate::editor::view::Editor,
    rel: &str,
    indent: crate::editor::commands::Indent,
) {
    let snippet = table::figure_snippet(rel);
    if table::sanitize_figure_path(rel).contains("$0") {
        ed.insert_literal_block(&snippet.replace("\\caption{${}}", "\\caption{}"), indent);
    } else {
        ed.insert_template(&snippet, indent);
    }
}

/// A figure at the selection, as a snippet. Returns where it ends.
fn insert_figure(
    ed: &mut crate::editor::view::Editor,
    rel: &str,
    indent: crate::editor::commands::Indent,
) -> usize {
    let sel = ed.doc.selection.main();
    let (from, replaced, before) = (sel.from(), sel.to() - sel.from(), ed.doc.len());
    insert_figure_snippet(ed, rel, indent);
    ed.refocus = true;
    from + ed.doc.len() + replaced - before
}

const IMAGE_EXTS: [&str; 11] = [
    "png", "jpg", "jpeg", "pdf", "svg", "eps", "gif", "webp", "tif", "tiff", "bmp",
];

const PREVIEW_EXTS: [&str; 9] = [
    "png", "jpg", "jpeg", "svg", "gif", "webp", "tif", "tiff", "bmp",
];

/// Max edge length (in logical px) for the `FigureDialog` thumbnail preview (`WR-6`).
const FIGURE_THUMB_MAX: f32 = 120.0;

fn is_previewable_image(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| PREVIEW_EXTS.contains(&ext.to_lowercase().as_str()))
}

/// Encodes an egui `ColorImage`'s raw pixels to PNG bytes. Runs off the UI thread inside
/// `Workspace::job` so large screenshots never stall the UI (`WR-6`).
fn encode_png_rgba(size: [usize; 2], pixels: &[Color32]) -> Result<Vec<u8>, String> {
    let w = u32::try_from(size[0]).map_err(|_| "Image width is too large.".to_owned())?;
    let h = u32::try_from(size[1]).map_err(|_| "Image height is too large.".to_owned())?;
    if w == 0 || h == 0 {
        return Err("Clipboard image is empty.".to_owned());
    }
    let rgba: Vec<u8> = pixels
        .iter()
        .flat_map(|c| c.to_srgba_unmultiplied())
        .collect();
    let buf = image::RgbaImage::from_raw(w, h, rgba)
        .ok_or_else(|| "Clipboard image dimensions did not match pixel data.".to_owned())?;
    let mut png = Vec::new();
    buf.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(png)
}

pub struct FigureDialog {
    path: String,
    caption: String,
    label: String,
    /// Width percentage of `\linewidth` (`10..=100`, `WR-6`).
    width: u32,
    placement: String,
    busy: bool,
    error: Option<String>,
}

pub struct TableDialog {
    rows: usize,
    cols: usize,
    rows_text: String,
    cols_text: String,
    hover: Option<(usize, usize)>,
    /// Per-column alignment (`'l'`, `'c'`, `'r'`), kept synced with `cols` (`WR-5`).
    col_align: Vec<char>,
    header: bool,
    booktabs: bool,
    caption: String,
    label: String,
}

impl TableDialog {
    fn sync_col_align(&mut self) {
        self.col_align.resize(self.cols, 'l');
    }
}

/// The project's images, for the Figure dialog's list.
fn images(entries: &[lemmata_project::Entry], out: &mut Vec<String>) {
    for e in entries {
        if e.is_dir {
            images(&e.children, out);
        } else if e
            .path
            .rsplit_once('.')
            .is_some_and(|(_, x)| IMAGE_EXTS.contains(&x.to_lowercase().as_str()))
        {
            out.push(e.path.clone());
        }
    }
}

impl Workspace {
    pub fn open_figure(&mut self) {
        let mut list = Vec::new();
        images(&self.info.tree, &mut list);
        self.overlays.figure = Some(FigureDialog {
            path: list.first().cloned().unwrap_or_default(),
            caption: String::new(),
            label: String::new(),
            width: 80,
            placement: "htbp".into(),
            busy: false,
            error: None,
        });
    }

    pub fn open_table(&mut self) {
        self.overlays.table = Some(TableDialog {
            rows: 3,
            cols: 3,
            rows_text: "3".into(),
            cols_text: "3".into(),
            hover: None,
            col_align: vec!['l'; 3],
            header: true,
            booktabs: true,
            caption: String::new(),
            label: String::new(),
        });
    }

    /// A screenshot pasted into a .tex file: encoded off the UI thread, saved in the project,
    /// then inserted as a figure (`WR-6`).
    pub(crate) fn paste_image(&mut self, backend: &Backend, path: &str, img: &egui::ColorImage) {
        let size = img.size;
        let pixels = img.pixels.clone();
        let file = path.to_owned();
        Workspace::job(
            backend,
            move |shell| {
                let png = encode_png_rgba(size, &pixels)?;
                shell.save_pasted_image(&png)
            },
            move |ws, b, r| match r {
                Ok(rel) => {
                    ws.spawn(b, |shell| Msg::Info(shell.project_info_cmd()));
                    let indent = ws.indent;
                    if let Some(ed) = ws.tabs.editors.get_mut(&file) {
                        insert_figure_snippet(ed, &rel, indent);
                        ed.mark_reported();
                        let delay = ws.saves.buffers.autosave_ms;
                        ws.saves
                            .buffers
                            .edit(&file, std::time::Instant::now(), delay);
                    }
                    ws.needs_package(b, "graphicx".into());
                }
                Err(e) => ws.notice(e, Tone::Error),
            },
        );
    }

    /// Applies a completed `format_document` result if `path` is still open and unchanged since
    /// formatting began, immediately marking the buffer dirty even if it is not the active tab.
    pub(crate) fn apply_formatted(&mut self, path: &str, before: &str, formatted: &str) -> bool {
        let Some(ed) = self.tabs.editors.get_mut(path) else {
            return false;
        };
        // Typing while it ran: the formatted text is out of date.
        if ed.doc.text() != before {
            return false;
        }
        if formatted != before {
            ed.doc.replace_all(formatted);
            crate::editor::view::after_command(ed);
            ed.mark_reported();
            let delay = self.saves.buffers.autosave_ms;
            self.saves
                .buffers
                .edit(path, std::time::Instant::now(), delay);
        }
        true
    }

    /// Format document: latexindent or tex-fmt over the whole file, as one step Undo takes back.
    pub fn format_document(&mut self, backend: &Backend) {
        let Some(path) = self
            .tabs
            .active
            .clone()
            .filter(|a| self.tabs.editors.contains_key(a))
        else {
            return;
        };
        let text = self.tabs.editors[&path].doc.text();
        let unit = self.indent.unit();
        Workspace::job(
            backend,
            move |s| s.format_tex(text.clone(), unit).map(|f| (text, f)),
            move |ws, _, r| match r {
                Ok((before, formatted)) => {
                    if ws.apply_formatted(&path, &before, &formatted) {
                        ws.notice(
                            "Formatted the document. Undo brings the old layout back.",
                            Tone::Ok,
                        );
                    }
                }
                Err(e) => ws.notice(e, Tone::Error),
            },
        );
    }

    /// Images dropped onto a .tex file: each copied into the project and inserted as a figure
    /// where it was dropped.
    pub(crate) fn drop_figures(
        &mut self,
        backend: &Backend,
        path: &str,
        files: Vec<String>,
        at: usize,
    ) {
        let file = path.to_owned();
        // The drop point holds while the text is as it was; after typing, the figure goes to the cursor.
        let version = self.tabs.editors.get(path).map(|e| e.doc.version);
        Workspace::job(
            backend,
            move |s| {
                files
                    .into_iter()
                    .map(|f| s.import_figure(f))
                    .collect::<Vec<_>>()
            },
            move |ws, b, results| {
                let indent = ws.indent;
                // Where the next figure goes: after the one before, not into its caption.
                let mut next = None;
                let mut edited = false;
                for r in results {
                    match r {
                        Ok(rel) => {
                            if let Some(ed) = ws.tabs.editors.get_mut(&file) {
                                if let Some(at) = next {
                                    ed.doc.selection = crate::editor::buffer::Selection::cursor(
                                        usize::min(at, ed.doc.len()),
                                    );
                                } else if Some(ed.doc.version) == version {
                                    ed.doc.selection = crate::editor::buffer::Selection::cursor(
                                        at.min(ed.doc.len()),
                                    );
                                }
                                next = Some(insert_figure(ed, &rel, indent));
                                ed.mark_reported();
                                edited = true;
                            }
                            ws.needs_package(b, "graphicx".into());
                        }
                        Err(e) => ws.notice(e, Tone::Error),
                    }
                }
                if edited {
                    let delay = ws.saves.buffers.autosave_ms;
                    ws.saves
                        .buffers
                        .edit(&file, std::time::Instant::now(), delay);
                }
                ws.spawn(b, |shell| Msg::Info(shell.project_info_cmd()));
            },
        );
    }

    /// "Browse…": an image from the computer, copied into the project.
    fn browse_figure(&mut self, backend: &Backend) {
        if let Some(f) = &mut self.overlays.figure {
            f.busy = true;
            f.error = None;
        }
        Workspace::job_async(
            backend,
            |shell| async move {
                let picked = rfd::AsyncFileDialog::new()
                    .set_title("Choose an image")
                    .add_filter("Images", &IMAGE_EXTS)
                    .pick_file()
                    .await
                    .map(|h| h.path().to_path_buf());
                match picked {
                    // Exact only: a lossy name could copy another file (F10).
                    Some(p) => match p.to_str() {
                        Some(p) => Some(shell.import_figure(p.to_string())),
                        None => Some(Err(lemmata_env::fs::non_utf8_error(&p))),
                    },
                    None => None,
                }
            },
            |ws, _, r| {
                let Some(f) = &mut ws.overlays.figure else {
                    return;
                };
                f.busy = false;
                match r {
                    Some(Ok(path)) => f.path = path,
                    Some(Err(e)) => f.error = Some(e),
                    None => {}
                }
            },
        );
    }

    pub(super) fn insert_dialogs(&mut self, ctx: &egui::Context, p: &Palette, backend: &Backend) {
        if let Some(f) = &mut self.overlays.figure {
            let mut list = Vec::new();
            images(&self.info.tree, &mut list);
            let root = self.info.root.clone();
            let trusted = self.trusted;
            let generation = self.analysis.lookups.generation;
            let (mut insert, mut cancel, mut browse) = (false, false, false);
            let can = !f.path.is_empty() && !f.busy;
            let r = widgets::modal_editing(
                ctx,
                p,
                "Insert figure",
                Some("Images stay in your project's folder."),
                520.0,
                |ui| figure_body(ui, p, f, &list, &root, trusted, generation, &mut browse),
                Some(&mut |ui: &mut Ui| {
                    if Button::new("Insert")
                        .kind(Kind::Primary)
                        .enabled(can)
                        .show(ui, p)
                        .clicked()
                    {
                        insert = true;
                    }
                    if Button::new("Cancel").show(ui, p).clicked() {
                        cancel = true;
                    }
                }),
            );
            if insert && can {
                let text = table::figure_block(&table::FigureOptions {
                    path: &f.path,
                    caption: &f.caption,
                    label: &f.label,
                    width: f.width.clamp(10, 100),
                    placement: &f.placement,
                });
                let placement = std::mem::take(&mut f.placement);
                self.overlays.figure = None;
                let indent = self.indent;
                if let Some(active) = self.tabs.active.clone()
                    && let Some(ed) = self.tabs.editors.get_mut(&active)
                {
                    let before = ed.doc.version;
                    ed.insert_literal_block(&format!("{text}\n"), indent);
                    if ed.doc.version != before {
                        ed.mark_reported();
                        let delay = self.saves.buffers.autosave_ms;
                        self.saves
                            .buffers
                            .edit(&active, std::time::Instant::now(), delay);
                    }
                }
                self.needs_package(backend, "graphicx".into());
                if placement.contains('H') {
                    self.needs_package(backend, "float".into());
                }
            } else if r.closed || cancel {
                self.overlays.figure = None;
            } else if browse {
                self.browse_figure(backend);
            }
        }
        if let Some(t) = &mut self.overlays.table {
            let (mut insert, mut cancel) = (false, false);
            let cols_ok = t
                .cols_text
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&n| (1..=20).contains(&n));
            let rows_ok = t
                .rows_text
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&n| (1..=100).contains(&n));
            let valid = cols_ok.is_some() && rows_ok.is_some();
            let r = widgets::modal_editing(
                ctx,
                p,
                "Insert table",
                None,
                460.0,
                |ui| table_body(ui, p, t),
                Some(&mut |ui: &mut Ui| {
                    if Button::new("Insert")
                        .kind(Kind::Primary)
                        .enabled(valid)
                        .show(ui, p)
                        .clicked()
                    {
                        insert = true;
                    }
                    if Button::new("Cancel").show(ui, p).clicked() {
                        cancel = true;
                    }
                }),
            );
            if insert && let (Some(cols), Some(rows)) = (cols_ok, rows_ok) {
                t.cols = cols;
                t.rows = rows;
                t.sync_col_align();
                let o = table::TableOptions {
                    rows: t.rows,
                    cols: t.cols,
                    col_align: &t.col_align,
                    header: t.header,
                    booktabs: t.booktabs,
                    caption: &t.caption,
                    label: &t.label,
                };
                let (text, has_fields) = table::table_block(&o, true);
                let booktabs = t.booktabs;
                self.overlays.table = None;
                let indent = self.indent;
                if let Some(active) = self.tabs.active.clone()
                    && let Some(ed) = self.tabs.editors.get_mut(&active)
                {
                    let before = ed.doc.version;
                    if has_fields {
                        ed.insert_template(&format!("{text}\n"), indent);
                    } else {
                        ed.insert_literal_block(&format!("{text}\n"), indent);
                    }
                    ed.refocus = true;
                    if ed.doc.version != before {
                        ed.mark_reported();
                        let delay = self.saves.buffers.autosave_ms;
                        self.saves
                            .buffers
                            .edit(&active, std::time::Instant::now(), delay);
                    }
                }
                if booktabs {
                    self.needs_package(backend, "booktabs".into());
                }
            } else if r.closed || cancel {
                self.overlays.table = None;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn figure_body(
    ui: &mut Ui,
    p: &Palette,
    f: &mut FigureDialog,
    list: &[String],
    root: &Path,
    trusted: bool,
    generation: u64,
    browse: &mut bool,
) {
    widgets::field(ui, p, "Image", |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let bw = 100.0;
            ui.allocate_ui(
                vec2((ui.available_width() - bw - 8.0).max(40.0), 32.0),
                |ui| {
                    if list.is_empty() && f.path.is_empty() {
                        ui.add_sized(
                            vec2(ui.available_width(), 32.0),
                            egui::Label::new(
                                egui::RichText::new("No images in this project yet.")
                                    .color(p.muted),
                            ),
                        );
                    } else {
                        let mut opts: Vec<(&str, &str)> = Vec::new();
                        if !f.path.is_empty() && !list.contains(&f.path) {
                            opts.push((&f.path, &f.path));
                        }
                        opts.extend(list.iter().map(|x| (x.as_str(), x.as_str())));
                        let mut v = f.path.clone();
                        widgets::select(ui, p, "Image", &mut v, &opts);
                        f.path = v;
                    }
                },
            );
            if Button::new("Browse…")
                .with_icon(icons::FOLDER_OPEN)
                .enabled(!f.busy)
                .show(ui, p)
                .clicked()
            {
                *browse = true;
            }
        });
        if let Some(e) = &f.error {
            ui.label(egui::RichText::new(e).size(12.0).color(p.error));
        }
    });
    // 120 px thumbnail preview via the shared 2-thread 32 MiB LRU cache (`WR-6`).
    if !f.path.is_empty() {
        ui.add_space(2.0);
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    if !is_previewable_image(&f.path) {
                        ui.label(
                            egui::RichText::new("Preview unavailable for this format.")
                                .size(12.0)
                                .color(p.muted),
                        );
                    } else {
                        match thumb_images::state_with_gen(
                            ui.ctx(),
                            root,
                            trusted,
                            &root.join(&f.path),
                            generation,
                        ) {
                            thumb_images::State::Ready(tex) => {
                                let size = tex.size_vec2() / ui.ctx().pixels_per_point();
                                let k = if size.x > 0.0 && size.y > 0.0 {
                                    (FIGURE_THUMB_MAX / size.x)
                                        .min(FIGURE_THUMB_MAX / size.y)
                                        .min(1.0)
                                } else {
                                    1.0
                                };
                                let rect = ui
                                    .add(
                                        egui::Image::new((tex.id(), size * k))
                                            .bg_fill(Color32::WHITE),
                                    )
                                    .rect;
                                ui.painter().rect_stroke(
                                    rect,
                                    4,
                                    Stroke::new(1.0, p.border),
                                    StrokeKind::Outside,
                                );
                            }
                            thumb_images::State::Loading => {
                                ui.label(
                                    egui::RichText::new("Loading preview…")
                                        .size(12.0)
                                        .color(p.muted),
                                );
                            }
                            thumb_images::State::Failed => {
                                ui.label(
                                    egui::RichText::new("Could not load preview.")
                                        .size(12.0)
                                        .color(p.muted),
                                );
                            }
                        }
                    }
                });
            });
    }
    widgets::field(ui, p, "Caption", |ui| {
        widgets::text_input(ui, p, &mut f.caption, "Optional", false)
    });
    widgets::field(ui, p, "Label", |ui| {
        widgets::text_input(ui, p, &mut f.label, "made from the caption", true)
    });
    let width_label = format!("Width ({})", table::linewidth_expr(f.width));
    widgets::field(ui, p, &width_label, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            ui.scope(|ui| {
                let visuals = ui.visuals_mut();
                visuals.widgets.inactive.bg_fill = p.surface_3;
                visuals.widgets.hovered.bg_fill = p.border_strong;
                visuals.widgets.active.bg_fill = p.accent;
                visuals.selection.bg_fill = p.accent;
                ui.spacing_mut().slider_width = 140.0;
                ui.add(
                    egui::Slider::new(&mut f.width, 10..=100)
                        .suffix("%")
                        .trailing_fill(true),
                )
                .on_hover_text("Figure width (% of \\linewidth)");
            });
            for preset in [30u32, 50, 80, 100] {
                let label = format!("{preset}%");
                let resp = Button::new(&label)
                    .size(widgets::Size::Sm)
                    .on(f.width == preset)
                    .show(ui, p)
                    .on_hover_text(table::linewidth_expr(preset));
                if resp.clicked() {
                    f.width = preset;
                }
            }
        });
    });
    widgets::field(ui, p, "Placement", |ui| {
        const PLACES: [(&str, &str); 4] = [
            ("htbp", "Automatic"),
            ("H", "Right here"),
            ("t", "Top"),
            ("", "Default"),
        ];
        let options: Vec<(Option<icons::Icon>, &str)> =
            PLACES.iter().map(|(_, n)| (None, *n)).collect();
        let sel = PLACES
            .iter()
            .position(|(v, _)| *v == f.placement)
            .unwrap_or(0);
        if let Some(i) = widgets::segmented(ui, p, &options, sel, false) {
            f.placement = PLACES[i].0.into();
        }
    });
}

fn table_body(ui: &mut Ui, p: &Palette, t: &mut TableDialog) {
    ui.spacing_mut().item_spacing.y = 12.0;
    let (sr, sc) = t.hover.unwrap_or((t.rows, t.cols));
    widgets::field(ui, p, &format!("Size: {sc} × {sr}"), |ui| {
        // An 8 × 8 grid of 22 px cells, 3 px apart.
        const MAX: usize = 8;
        let (area, _) = ui.allocate_exact_size(
            vec2(MAX as f32 * 25.0 - 3.0, MAX as f32 * 25.0 - 3.0),
            Sense::hover(),
        );
        let mut hovered = None;
        for r in 1..=MAX {
            for c in 1..=MAX {
                let rect = Rect::from_min_size(
                    pos2(
                        area.left() + (c - 1) as f32 * 25.0,
                        area.top() + (r - 1) as f32 * 25.0,
                    ),
                    vec2(22.0, 22.0),
                );
                let resp = ui.interact(rect, ui.scope_id().with(("cell", r, c)), Sense::click());
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Button,
                        true,
                        format!("{c} columns by {r} rows"),
                    )
                });
                if resp.hovered() {
                    hovered = Some((r, c));
                }
                if resp.clicked() {
                    t.rows = r;
                    t.cols = c;
                    t.rows_text = r.to_string();
                    t.cols_text = c.to_string();
                    t.sync_col_align();
                }
                let on = r <= sr && c <= sc;
                ui.painter().rect(
                    rect,
                    CornerRadius::same(4),
                    if on { p.accent_soft } else { p.surface },
                    Stroke::new(1.0, if on { p.accent } else { p.border_strong }),
                    StrokeKind::Inside,
                );
            }
        }
        t.hover = hovered;
    });
    ui.columns(2, |c| {
        widgets::field(&mut c[0], p, "Columns", |ui| {
            widgets::text_input(ui, p, &mut t.cols_text, "1–20", false);
            if t.cols_text
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&n| (1..=20).contains(&n))
                .is_none()
            {
                ui.label(
                    egui::RichText::new("Enter 1 to 20.")
                        .size(11.5)
                        .color(p.error),
                );
            }
        });
        widgets::field(&mut c[1], p, "Rows", |ui| {
            widgets::text_input(ui, p, &mut t.rows_text, "1–100", false);
            if t.rows_text
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&n| (1..=100).contains(&n))
                .is_none()
            {
                ui.label(
                    egui::RichText::new("Enter 1 to 100.")
                        .size(11.5)
                        .color(p.error),
                );
            }
        });
    });
    // Sync grid preview whenever typed values are valid, without mutating the user's text mid-edit.
    if let Ok(n) = t.cols_text.trim().parse::<usize>()
        && (1..=20).contains(&n)
    {
        t.cols = n;
        t.sync_col_align();
    }
    if let Ok(n) = t.rows_text.trim().parse::<usize>()
        && (1..=100).contains(&n)
    {
        t.rows = n;
    }
    t.sync_col_align();
    // Per-column L / C / R alignment pills (`WR-5`), explicitly row-chunked so nested horizontal
    // groups wrap cleanly inside the modal width instead of overflowing to the right.
    widgets::field(ui, p, "Column alignment", |ui| {
        let avail = ui.available_width().max(96.0);
        // Each group: 16 px index + 3 × 22 px pills + 3 × 2 px inner gaps = 88 px, plus 10 px gap.
        let per_row = ((avail + 10.0) / 98.0).floor().max(1.0) as usize;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            for row_start in (0..t.cols).step_by(per_row) {
                let row_end = (row_start + per_row).min(t.cols);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    for c in row_start..row_end {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            ui.add_sized(
                                vec2(16.0, 22.0),
                                egui::Label::new(
                                    egui::RichText::new(format!("{}", c + 1))
                                        .size(11.5)
                                        .color(p.muted),
                                ),
                            );
                            for (code, label, desc) in [
                                ('l', "L", "left"),
                                ('c', "C", "center"),
                                ('r', "R", "right"),
                            ] {
                                let active = t.col_align[c] == code;
                                let (rect, resp) =
                                    ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                resp.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::Role::Button,
                                        true,
                                        active,
                                        format!("Column {} {desc}", c + 1),
                                    )
                                });
                                if resp.clicked() {
                                    t.col_align[c] = code;
                                }
                                let hovered = resp.hovered();
                                let (fill, stroke, ink) = if active {
                                    (p.accent_soft, p.accent, p.accent)
                                } else if hovered {
                                    (p.surface_2, p.faint, p.ink)
                                } else {
                                    (p.surface, p.border_strong, p.muted)
                                };
                                ui.painter().rect(
                                    rect,
                                    CornerRadius::same(4),
                                    fill,
                                    Stroke::new(1.0, stroke),
                                    StrokeKind::Inside,
                                );
                                widgets::centered_text(
                                    ui,
                                    rect,
                                    label,
                                    egui::FontId::new(11.5, crate::theme::font::sans_500()),
                                    ink,
                                );
                            }
                        });
                    }
                });
            }
        });
    });
    widgets::checkbox(ui, p, &mut t.header, "First row is a header");
    widgets::checkbox(ui, p, &mut t.booktabs, "Clean rules (booktabs)");
    widgets::field(ui, p, "Caption", |ui| {
        widgets::text_input(
            ui,
            p,
            &mut t.caption,
            "Leave empty to type it in the document",
            false,
        )
    });
    widgets::field(ui, p, "Label", |ui| {
        widgets::text_input(ui, p, &mut t.label, "made from the caption", true)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::buffer::Selection;
    use crate::editor::commands::Indent;
    use crate::editor::view::Editor;

    #[test]
    fn figures_dropped_together_follow_each_other_instead_of_nesting() {
        let mut ed = Editor::new("para\n", true);
        ed.doc.selection = Selection::cursor(0);
        let end = insert_figure(&mut ed, "a.png", Indent::Spaces(2));
        ed.doc.selection = Selection::cursor(end);
        insert_figure(&mut ed, "b.png", Indent::Spaces(2));
        let text = ed.doc.text();
        let (first_end, second) = (
            text.find("\\end{figure}").unwrap(),
            text.rfind("\\begin{figure}").unwrap(),
        );
        assert!(
            second > first_end,
            "the second figure starts inside the first:\n{text}"
        );
    }

    #[test]
    fn wr6_encode_png_rgba_round_trips_and_rejects_empty() {
        let img =
            egui::ColorImage::filled([3, 2], Color32::from_rgba_unmultiplied(10, 20, 30, 255));
        let png = encode_png_rgba(img.size, &img.pixels).expect("valid PNG bytes");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (3, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [10, 20, 30, 255]);

        assert!(encode_png_rgba([0, 2], &[]).is_err());
        assert!(encode_png_rgba([2, 2], &[Color32::RED]).is_err());
        assert!(is_previewable_image("figs/plot.PNG"));
        assert!(is_previewable_image("figs/diagram.svg"));
        assert!(!is_previewable_image("figs/vector.pdf"));
        assert!(!is_previewable_image("figs/legacy.eps"));
    }

    #[test]
    fn wr5_table_dialog_col_align_syncs_with_column_count() {
        let mut dlg = TableDialog {
            rows: 2,
            cols: 3,
            rows_text: "2".into(),
            cols_text: "3".into(),
            hover: None,
            col_align: vec!['l', 'c', 'r'],
            header: true,
            booktabs: true,
            caption: String::new(),
            label: String::new(),
        };
        dlg.cols = 5;
        dlg.sync_col_align();
        assert_eq!(dlg.col_align, vec!['l', 'c', 'r', 'l', 'l']);
        dlg.cols = 2;
        dlg.sync_col_align();
        assert_eq!(dlg.col_align, vec!['l', 'c']);
    }

    #[test]
    fn review_insert_figure_preserves_dollar_zero_in_filename() {
        let mut ed = Editor::new("", true);
        insert_figure(&mut ed, "figs/cost $0.png", Indent::Spaces(2));
        assert!(
            ed.doc.text().contains("{figs/cost $0.png}"),
            "snippet parser must not strip $0 from figure filename: {}",
            ed.doc.text()
        );
    }

    #[test]
    fn review_figure_dialog_ui_thumbnail_presets_and_narrow_layout() {
        use crate::testing::{assert_settles, assert_ui_geometry, cpu_harness_state};
        use egui_kittest::kittest::{NodeT, Queryable};

        thumb_images::invalidate_all();
        let dir = crate::testing::tempdir().unwrap();
        let png_path = dir.path().join("wide.png");
        image::RgbaImage::new(400, 200).save(&png_path).unwrap();
        let root = dir.path().to_path_buf();
        let list = vec!["wide.png".to_owned(), "vector.pdf".to_owned()];

        let dlg = FigureDialog {
            path: "wide.png".into(),
            caption: String::new(),
            label: String::new(),
            width: 80,
            placement: "htbp".into(),
            busy: false,
            error: None,
        };
        let p = crate::theme::LIGHT;
        let root_clone = root.clone();
        let list_clone = list.clone();
        let mut h = cpu_harness_state(
            [900.0, 700.0],
            p,
            move |ui, f: &mut FigureDialog| {
                let mut browse = false;
                widgets::modal_editing(
                    ui.ctx(),
                    &p,
                    "Insert figure",
                    Some("Images stay in your project's folder."),
                    520.0,
                    |ui| figure_body(ui, &p, f, &list_clone, &root_clone, false, 1, &mut browse),
                    None,
                );
            },
            dlg,
        );
        // Wait for the background thumbnail worker to deliver the decoded 400x200 image.
        let start = std::time::Instant::now();
        loop {
            h.step();
            if matches!(
                thumb_images::state_with_gen(&h.ctx, &root, false, &png_path, 1),
                thumb_images::State::Ready(_)
            ) {
                break;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_settles(&mut h, "FigureDialog desktop");
        assert_ui_geometry(&h, "FigureDialog desktop");

        // Verify all 4 preset buttons are clickable, update `f.width`, and stay inside modal width.
        let modal_right = (900.0 + 520.0) * 0.5 + 1.0;
        for (label, expected) in [("30%", 30u32), ("50%", 50), ("100%", 100), ("80%", 80)] {
            let btn = h.get_by_label(label);
            if let Some(b) = btn.accesskit_node().raw_bounds() {
                assert!(
                    b.x1 <= modal_right,
                    "preset {label} overflowed modal right edge: {b:?} > {modal_right}"
                );
            }
            btn.click();
            h.run();
            assert_eq!(h.state().width, expected);
        }

        // Switching to a non-previewable PDF renders the fallback message cleanly.
        h.state_mut().path = "vector.pdf".into();
        assert_settles(&mut h, "FigureDialog PDF fallback");
        assert!(
            h.query_by_label("Preview unavailable for this format.")
                .is_some()
        );

        // Narrow viewport layout sweep must settle with valid non-negative geometry.
        let dlg_narrow = FigureDialog {
            path: "wide.png".into(),
            caption: String::new(),
            label: String::new(),
            width: 80,
            placement: "htbp".into(),
            busy: false,
            error: None,
        };
        let mut hn = cpu_harness_state(
            [420.0, 500.0],
            p,
            move |ui, f: &mut FigureDialog| {
                let mut browse = false;
                widgets::modal_editing(
                    ui.ctx(),
                    &p,
                    "Insert figure",
                    Some("Images stay in your project's folder."),
                    520.0,
                    |ui| figure_body(ui, &p, f, &list, &root, false, 1, &mut browse),
                    None,
                );
            },
            dlg_narrow,
        );
        assert_settles(&mut hn, "FigureDialog narrow");
        assert_ui_geometry(&hn, "FigureDialog narrow");
    }

    #[test]
    fn review_table_dialog_ui_alignment_pills_and_20_columns_wrapping() {
        use crate::testing::{assert_settles, assert_ui_geometry, cpu_harness_state};
        use egui_kittest::kittest::{NodeT, Queryable};

        let p = crate::theme::LIGHT;
        let dlg = TableDialog {
            rows: 3,
            cols: 3,
            rows_text: "3".into(),
            cols_text: "3".into(),
            hover: None,
            col_align: vec!['l'; 3],
            header: true,
            booktabs: true,
            caption: String::new(),
            label: String::new(),
        };
        let mut h = cpu_harness_state(
            [900.0, 750.0],
            p,
            move |ui, t: &mut TableDialog| {
                widgets::modal_editing(
                    ui.ctx(),
                    &p,
                    "Insert table",
                    None,
                    460.0,
                    |ui| table_body(ui, &p, t),
                    None,
                );
            },
            dlg,
        );
        assert_settles(&mut h, "TableDialog 3 cols");
        assert_ui_geometry(&h, "TableDialog 3 cols");

        h.get_by_label("Column 2 center").click();
        h.run();
        h.get_by_label("Column 3 right").click();
        h.run();
        assert_eq!(h.state().col_align, vec!['l', 'c', 'r']);

        // Expand to 20 columns and verify all pill groups wrap cleanly inside the 460 px modal.
        {
            let st = h.state_mut();
            st.cols = 20;
            st.cols_text = "20".into();
            st.sync_col_align();
        }
        assert_settles(&mut h, "TableDialog 20 cols");
        assert_ui_geometry(&h, "TableDialog 20 cols");
        let modal_right = (900.0 + 460.0) * 0.5 + 1.0;
        let last_pill = h.get_by_label("Column 20 right");
        if let Some(b) = last_pill.accesskit_node().raw_bounds() {
            assert!(
                b.x1 <= modal_right,
                "Column 20 right pill overflowed 460 px modal: {b:?} > {modal_right}"
            );
        }
    }
}
