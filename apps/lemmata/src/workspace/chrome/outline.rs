use crate::backend::Backend;
use crate::editor::commands::{self as cmd};
use crate::icons::{self};
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, MenuItem, MenuResult, Size};
use crate::workspace::{Tone, Workspace, tree};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2,
    vec2,
};

/// Per-project transient UI state for the Outline sidebar (`WF-5`), stored in egui temp data so
/// `OutlineMeta` refreshes on project analysis never wipe the active filter or Figs/Tables toggle.
#[derive(Clone, Default)]
pub(super) struct OutlineUiState {
    filter_open: bool,
    filter: String,
    focus_filter: bool,
    show_floats: bool,
    context: Option<OutlineContext>,
}

#[derive(Clone)]
pub(super) struct OutlineContext {
    file: String,
    line: usize,
    label: Option<String>,
    anchor: Rect,
}

/// A figure or table entry shown in the Outline when `"Figs/Tables"` is toggled on (`WF-5`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutlineFloat {
    pub is_table: bool,
    pub file: String,
    pub line: u32,
    pub caption: String,
    pub label: Option<String>,
}

pub(super) fn float_env_kind(env: &str) -> Option<bool> {
    match env.trim_end_matches('*') {
        "figure" | "subfigure" | "wrapfigure" | "sidewaysfigure" => Some(false),
        "table" | "subtable" | "sidewaystable" | "longtable" => Some(true),
        _ => None,
    }
}

pub(super) fn is_section_env(env: &str) -> bool {
    matches!(
        env.trim_end_matches('*'),
        "part" | "chapter" | "section" | "subsection" | "subsubsection" | "paragraph"
    )
}

/// Extracts braced argument of the first `\cmd*?[...]{...}` in `s` (handles balanced nested braces).
pub(super) fn extract_braced_arg(s: &str, cmd: &str) -> Option<String> {
    if cmd.is_empty() {
        return None;
    }
    let mut search_from = 0usize;
    while let Some(rel) = s[search_from..].find(cmd) {
        let idx = search_from + rel;
        let after_cmd = idx + cmd.len();
        search_from = after_cmd;

        if cmd.starts_with('\\') {
            let backslashes = s[..idx].bytes().rev().take_while(|&b| b == b'\\').count();
            if backslashes % 2 == 1 {
                continue;
            }
        }

        let mut rest = &s[after_cmd..];
        // Require a command boundary so `\captionsetup` / `\labelformat` never collide with
        // `\caption` / `\label`.
        if rest.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        rest = rest.trim_start();
        // Skip optional `*` (e.g. `\caption*{...}`).
        if let Some(after_star) = rest.strip_prefix('*') {
            rest = after_star.trim_start();
        }
        // Skip optional `[...]` argument.
        if rest.starts_with('[') {
            let mut depth = 0usize;
            let mut end = None;
            for (i, ch) in rest.char_indices() {
                match ch {
                    '[' => depth += 1,
                    ']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            end = Some(i + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(e) = end else {
                continue;
            };
            rest = rest[e..].trim_start();
        }
        if !rest.starts_with('{') {
            continue;
        }
        let mut depth = 0usize;
        let mut start = None;
        for (i, ch) in rest.char_indices() {
            match ch {
                '{' => {
                    if depth == 0 {
                        start = Some(i + 1);
                    }
                    depth += 1;
                }
                '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return start.map(|a| rest[a..i].to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Scans an already-open `.tex` editor buffer in memory (zero disk I/O) for `\begin{figure}` /
/// `\begin{table}` floats, extracting their caption and label while respecting comments/verbatim.
pub(crate) fn scan_tex_floats(file: &str, text: &str) -> Vec<OutlineFloat> {
    use std::sync::LazyLock;
    static ENV_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\\(begin|end)\s*\{([^}]*)\}").unwrap());

    let mut scanner = lemmata_project::CodeScanner::default();
    let lines: Vec<String> = text
        .lines()
        .map(|l| scanner.mask_line(l).into_owned())
        .collect();
    let code = lines.join("\n");
    let mut starts = Vec::with_capacity(lines.len());
    let mut at = 0usize;
    for l in &lines {
        starts.push(at);
        at += l.len() + 1;
    }
    struct OpenFloat {
        env: String,
        is_table: bool,
        line: u32,
        body_from: usize,
    }
    let mut stack: Vec<OpenFloat> = Vec::new();
    let mut out = Vec::new();
    for m in ENV_RE.captures_iter(&code) {
        let whole = m.get(0).unwrap();
        let kind = &m[1];
        let env = &m[2];
        if kind == "begin" {
            if let Some(is_table) = float_env_kind(env) {
                let line = starts.partition_point(|&s| s <= whole.start()) as u32;
                stack.push(OpenFloat {
                    env: env.to_owned(),
                    is_table,
                    line: line.max(1),
                    body_from: whole.end(),
                });
            }
        } else if let Some(pos) = stack.iter().rposition(|o| o.env == env) {
            let open = stack.remove(pos);
            let body = &code[open.body_from..whole.start()];
            let caption = extract_braced_arg(body, "\\caption")
                .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            let label = extract_braced_arg(body, "\\label")
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty());
            out.push(OutlineFloat {
                is_table: open.is_table,
                file: file.to_owned(),
                line: open.line,
                caption,
                label,
            });
        }
    }
    for open in stack {
        let body = &code[open.body_from..];
        let caption = extract_braced_arg(body, "\\caption")
            .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let label = extract_braced_arg(body, "\\label")
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty());
        out.push(OutlineFloat {
            is_table: open.is_table,
            file: file.to_owned(),
            line: open.line,
            caption,
            label,
        });
    }
    out.sort_by_key(|f| f.line);
    out
}

/// Attaches figures and tables to headings in `\input` document order via `headings` (`WF-5`).
/// Returns `(before_heading, after_heading, top_level)` where `before_heading[i]` holds floats
/// appearing before the first heading in `headings[i].file`, `after_heading[i]` holds floats
/// under heading `i`, and `top_level` holds `main_file` floats when `headings` is empty.
pub(crate) fn attach_floats_in_document_order(
    headings: &[lemmata_project::Heading],
    floats: &[OutlineFloat],
    main_file: &str,
) -> (
    Vec<Vec<OutlineFloat>>,
    Vec<Vec<OutlineFloat>>,
    Vec<OutlineFloat>,
) {
    let n = headings.len();
    let mut before_heading = vec![Vec::new(); n];
    let mut after_heading = vec![Vec::new(); n];
    let mut top_level = Vec::new();
    let mut first_in_file: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for (i, h) in headings.iter().enumerate() {
        first_in_file.entry(&h.file).or_insert(i);
    }
    for f in floats {
        if let Some(idx) = headings
            .iter()
            .enumerate()
            .rfind(|(_, h)| h.file == f.file && h.line <= f.line)
            .map(|(i, _)| i)
        {
            after_heading[idx].push(f.clone());
        } else if let Some(&first_idx) = first_in_file.get(f.file.as_str()) {
            before_heading[first_idx].push(f.clone());
        } else if headings.is_empty() && f.file == main_file {
            top_level.push(f.clone());
        }
    }
    let sort_bucket = |bucket: &mut Vec<OutlineFloat>| {
        bucket.sort_by(|a, b| {
            a.line
                .cmp(&b.line)
                .then_with(|| a.is_table.cmp(&b.is_table))
                .then_with(|| a.label.cmp(&b.label))
        });
    };
    for b in &mut before_heading {
        sort_bucket(b);
    }
    for b in &mut after_heading {
        sort_bucket(b);
    }
    sort_bucket(&mut top_level);
    (before_heading, after_heading, top_level)
}

pub(super) fn float_matches_query(f: &OutlineFloat, q_lower: &str) -> bool {
    if q_lower.is_empty() {
        return true;
    }
    f.caption.to_lowercase().contains(q_lower)
        || f.label
            .as_deref()
            .is_some_and(|l| l.to_lowercase().contains(q_lower))
        || (if f.is_table { "table" } else { "figure" }).contains(q_lower)
}

/// Filters outline headings by `query`, preserving all ancestor headings of any matched heading
/// or attached figure/table (`WF-5`). Returns `(visible, direct_match)` parallel to `headings`.
pub(crate) fn filter_outline_with_floats(
    headings: &[lemmata_project::Heading],
    before_floats: &[Vec<OutlineFloat>],
    after_floats: &[Vec<OutlineFloat>],
    query: &str,
    show_floats: bool,
) -> (Vec<bool>, Vec<bool>) {
    let n = headings.len();
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return (vec![true; n], vec![true; n]);
    }
    let mut visible = vec![false; n];
    let mut direct = vec![false; n];
    let mut ancestors: Vec<(u8, usize)> = Vec::new();
    for (i, h) in headings.iter().enumerate() {
        while ancestors.last().is_some_and(|&(lvl, _)| lvl >= h.level) {
            ancestors.pop();
        }
        let heading_hit = h.title.to_lowercase().contains(&q);
        let float_hit = show_floats
            && (before_floats
                .get(i)
                .is_some_and(|v| v.iter().any(|f| float_matches_query(f, &q)))
                || after_floats
                    .get(i)
                    .is_some_and(|v| v.iter().any(|f| float_matches_query(f, &q))));
        if heading_hit {
            direct[i] = true;
        }
        if heading_hit || float_hit {
            visible[i] = true;
            for &(_, anc_idx) in &ancestors {
                visible[anc_idx] = true;
            }
        }
        ancestors.push((h.level, i));
    }
    (visible, direct)
}

/// Collects project figures/tables strictly in memory: cached per-version scan of open `.tex`
/// editors combined with `ws.analysis.lookups.labels` for closed files (zero UI-thread disk I/O).
pub(super) fn collect_outline_floats(ctx: &egui::Context, ws: &Workspace) -> Vec<OutlineFloat> {
    let mut floats = Vec::new();
    let mut open_tex: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (path, ed) in &ws.tabs.editors {
        if !tree::is_tex(path) {
            continue;
        }
        open_tex.insert(path.as_str());
        let cache_id = egui::Id::unique(("outline-editor-floats", ws.project, path));
        let cached: Option<(u64, std::sync::Arc<Vec<OutlineFloat>>)> =
            ctx.data(|d| d.get_temp(cache_id));
        let list = match cached {
            Some((v, list)) if v == ed.doc.version => list,
            _ => {
                let scanned = std::sync::Arc::new(scan_tex_floats(path, &ed.doc.text()));
                ctx.data_mut(|d| d.insert_temp(cache_id, (ed.doc.version, scanned.clone())));
                scanned
            }
        };
        floats.extend(list.iter().cloned());
    }
    for l in &ws.analysis.lookups.labels {
        if open_tex.contains(l.file.as_str()) {
            continue;
        }
        let Some(is_table) = float_env_kind(&l.env) else {
            continue;
        };
        floats.push(OutlineFloat {
            is_table,
            file: l.file.clone(),
            line: l.line.max(1),
            caption: l.snippet.clone(),
            label: (!l.label.is_empty()).then(|| l.label.clone()),
        });
    }
    floats
}

/// Finds the `\label{...}` attached to heading `idx` purely in memory (open editor buffer or
/// `ws.analysis.lookups.labels`), for *Copy `\ref{...}`* in the outline row context menu (`WF-5`).
pub(super) fn heading_label(ws: &Workspace, idx: usize) -> Option<String> {
    let h = ws.analysis.headings.get(idx)?;
    let next_line = ws.analysis.headings[idx + 1..]
        .iter()
        .find(|other| other.file == h.file)
        .map_or(u32::MAX, |other| other.line);
    if let Some(ed) = ws.tabs.editors.get(&h.file) {
        let start = (h.line as usize).saturating_sub(1);
        let max_line = ((h.line.saturating_add(3)).min(next_line.saturating_sub(1)) as usize)
            .min(ed.doc.line_count());
        for ln in start..max_line {
            let raw = ed.doc.line(ln);
            let live = match cmd::comment_start(&raw) {
                Some(ci) => raw.chars().take(ci).collect::<String>(),
                None => raw,
            };
            if let Some(lbl) = extract_braced_arg(&live, "\\label") {
                let lbl = lbl.trim();
                if !lbl.is_empty() {
                    return Some(lbl.to_owned());
                }
            }
        }
        return None;
    }
    ws.analysis
        .lookups
        .labels
        .iter()
        .find(|l| {
            l.file == h.file
                && l.line >= h.line
                && l.line <= h.line.saturating_add(3)
                && l.line < next_line
                && (l.env.is_empty() || is_section_env(&l.env))
        })
        .map(|l| l.label.clone())
}

pub fn outline_panel(ui: &mut Ui, p: &Palette, ws: &mut Workspace, backend: &Backend) {
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, 0, p.app);
    let state_id = egui::Id::unique(("outline-ui-state", ws.project));
    let mut state: OutlineUiState = ui.ctx().data(|d| d.get_temp(state_id)).unwrap_or_default();
    if ws.menu.is_some() {
        state.context = None;
    }
    let words = ws.analysis.total_words;
    let rest = crate::workspace::panels::side_head(ui, p, "Outline", |ui| {
        // Right-to-left: search toggle button, Figs/Tables toggle pill, optional word count.
        let filter_active = state.filter_open || !state.filter.trim().is_empty();
        let fbtn = Button::icon(icons::SEARCH, "Filter outline")
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .icon_size(13.0)
            .on(filter_active)
            .show_icon(ui, p)
            .on_hover_text("Filter outline headings");
        if fbtn.clicked() {
            state.filter_open = !state.filter_open;
            if state.filter_open {
                state.focus_filter = true;
            } else {
                state.filter.clear();
            }
        }
        let ft_on = state.show_floats;
        let ft_g = ui.painter().layout_no_wrap(
            "Figs/Tables".into(),
            FontId::new(11.0, theme::font::sans_500()),
            if ft_on { p.accent_text } else { p.muted },
        );
        let (ft_r, ft_resp) =
            ui.allocate_exact_size(vec2(ft_g.size().x + 12.0, 20.0), Sense::click());
        ft_resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, ft_on, "Figs/Tables")
        });
        ui.painter().rect(
            ft_r,
            CornerRadius::same(theme::R_SM),
            if ft_on {
                p.accent_soft
            } else if ft_resp.hovered() {
                p.surface_3
            } else {
                Color32::TRANSPARENT
            },
            Stroke::new(1.0, if ft_on { p.accent } else { p.border }),
            StrokeKind::Inside,
        );
        ui.painter().galley(
            ft_r.center() - ft_g.size() / 2.0,
            ft_g,
            if ft_on { p.accent_text } else { p.muted },
        );
        if ft_resp
            .on_hover_text("Show figures and tables in document order")
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            state.show_floats = !state.show_floats;
        }
        if words > 0 && ui.available_width() > 96.0 {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(format!(
                    "{}w",
                    crate::workspace::sheets::group_digits(words)
                ))
                .font(FontId::monospace(11.0))
                .color(p.faint),
            );
        }
    });
    let list_top = if state.filter_open {
        let bar = Rect::from_min_max(
            pos2(rest.left() + 8.0, rest.top() + 2.0),
            pos2(rest.right() - 8.0, rest.top() + 34.0),
        );
        let mut fc = ui.new_child(egui::UiBuilder::new().max_rect(bar));
        let r = widgets::text_input(&mut fc, p, &mut state.filter, "Filter outline…", false);
        ui.ctx()
            .accesskit_node_builder(r.id, |n| n.set_label("Filter outline headings"));
        if std::mem::take(&mut state.focus_filter) {
            r.request_focus();
        }
        if r.has_focus()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            state.filter.clear();
            state.filter_open = false;
        }
        bar.bottom() + 4.0
    } else {
        rest.top()
    };
    let list_rect = Rect::from_min_max(pos2(rest.left(), list_top), rest.max);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list_rect));
    egui::ScrollArea::vertical()
        .id_salt("outline")
        .auto_shrink(false)
        .show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            outline_rows(ui, p, ws, backend, &mut state);
        });
    if let Some(ctx_menu) = state.context.clone() {
        let copy_title = ctx_menu
            .label
            .as_ref()
            .map(|l| format!("Copy \\ref{{{l}}}"));
        let mut items = vec![
            MenuItem::new(icons::FILE_CODE, "Jump to source"),
            MenuItem::new(icons::LOCATE, "Show in PDF"),
        ];
        if let Some(ct) = &copy_title {
            items.push(MenuItem::Separator);
            items.push(MenuItem::new(icons::COPY, ct));
        }
        let id = egui::Id::unique(("outline-row-menu", ws.project));
        match widgets::drop_menu(ui.ctx(), p, id, ctx_menu.anchor, false, &items) {
            MenuResult::Open => {}
            MenuResult::Closed => state.context = None,
            MenuResult::Clicked(i) => {
                state.context = None;
                match i {
                    0 => ws.goto(backend, &ctx_menu.file, ctx_menu.line),
                    1 => ws.show_in_pdf_at(backend, &ctx_menu.file, ctx_menu.line),
                    3 => {
                        if let Some(lbl) = &ctx_menu.label {
                            let text = format!("\\ref{{{lbl}}}");
                            ui.ctx().copy_text(text.clone());
                            ws.notice(format!("Copied {text}"), Tone::Ok);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(state_id, state));
}

/// Precomputed outline metadata (O(N) subtree word totals and deduplicated fold keys) built once
/// per project analysis instead of O(N^2) every UI frame (`BUG-162`).
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct OutlineMeta {
    pub min_level: u8,
    pub totals: Vec<u32>,
    pub keys: Vec<String>,
}

impl OutlineMeta {
    /// Computes `min_level`, subtree word `totals` (single-pass O(N) prefix sums + monotonic
    /// stack), and unique fold `keys` in O(N) (`BUG-162`).
    pub fn from_headings(headings: &[lemmata_project::Heading]) -> Self {
        let n = headings.len();
        if n == 0 {
            return Self::default();
        }
        let mut min_level = u8::MAX;
        let mut prefix: Vec<u64> = Vec::with_capacity(n + 1);
        prefix.push(0);
        let mut seen: std::collections::HashMap<(&str, u8, &str), usize> =
            std::collections::HashMap::with_capacity(n);
        let mut keys: Vec<String> = Vec::with_capacity(n);
        for h in headings {
            min_level = min_level.min(h.level);
            prefix.push(prefix.last().copied().unwrap_or(0) + h.words as u64);
            let count = seen.entry((&h.file, h.level, &h.title)).or_default();
            *count += 1;
            keys.push(format!("{}:{}:{}:{count}", h.file, h.level, h.title));
        }
        let mut totals = vec![0u32; n];
        let mut stack: Vec<usize> = Vec::new();
        for i in (0..n).rev() {
            let level = headings[i].level;
            while let Some(&top) = stack.last() {
                if headings[top].level > level {
                    stack.pop();
                } else {
                    break;
                }
            }
            let end = stack.last().copied().unwrap_or(n);
            totals[i] = (prefix[end] - prefix[i]) as u32;
            stack.push(i);
        }
        Self {
            min_level: min_level.min(4),
            totals,
            keys,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_outline_float_row(
    ui: &mut Ui,
    p: &Palette,
    w: f32,
    indent: f32,
    f: &OutlineFloat,
    row_id: egui::Id,
    jump: &mut Option<(String, usize)>,
    ctx_menu: &mut Option<OutlineContext>,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(w, 24.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let row_pill = rect.shrink2(vec2(6.0, 0.0));
    let entry = Rect::from_min_max(pos2(rect.left() + indent, rect.top()), rect.max);
    let r = ui.interact(entry, row_id, Sense::click());
    let prefix = if f.is_table { "Tab" } else { "Fig" };
    let text = if !f.caption.is_empty() {
        format!("{prefix}: {}", f.caption)
    } else if let Some(lbl) = &f.label {
        format!("{prefix}: {lbl}")
    } else if f.is_table {
        "Table (untitled)".to_owned()
    } else {
        "Figure (untitled)".to_owned()
    };
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &text));
    if r.hovered() {
        ui.painter()
            .rect_filled(row_pill, CornerRadius::same(6), p.surface_3);
    }
    let ico = if f.is_table {
        icons::TABLE
    } else {
        icons::IMAGE
    };
    let ico_rect = Rect::from_min_size(
        pos2(entry.left() + 2.0, entry.center().y - 6.0),
        Vec2::splat(12.0),
    );
    icons::paint(ui.painter(), ico_rect, ico, p.faint);
    let tx = ico_rect.right() + 5.0;
    let ink = if r.hovered() { p.ink_2 } else { p.muted };
    let mut job = egui::text::LayoutJob::simple_singleline(text, FontId::proportional(11.5), ink);
    job.wrap.max_width = (row_pill.right() - tx - 8.0).max(16.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let g = ui.fonts_mut(|fo| fo.layout_job(job));
    ui.painter()
        .galley(pos2(tx, entry.center().y - g.size().y / 2.0), g, ink);
    let tip = match &f.label {
        Some(lbl) => format!("{}:{} · \\label{{{lbl}}}", f.file, f.line),
        None => format!("{}:{}", f.file, f.line),
    };
    let r = r
        .on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if r.clicked() {
        *jump = Some((f.file.clone(), (f.line as usize).max(1)));
    }
    if r.secondary_clicked() {
        let at = r.interact_pointer_pos().unwrap_or(rect.left_bottom());
        *ctx_menu = Some(OutlineContext {
            file: f.file.clone(),
            line: (f.line as usize).max(1),
            label: f.label.clone(),
            anchor: Rect::from_min_size(at, Vec2::ZERO),
        });
    }
}

pub(super) fn outline_rows(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    backend: &Backend,
    state: &mut OutlineUiState,
) {
    let floats = if state.show_floats {
        collect_outline_floats(ui.ctx(), ws)
    } else {
        Vec::new()
    };
    let (before_floats, after_floats, top_level_floats) = if state.show_floats {
        attach_floats_in_document_order(&ws.analysis.headings, &floats, &ws.info.main)
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    if ws.analysis.headings.is_empty() && top_level_floats.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(
                egui::RichText::new("Add a \\section to see the outline here.")
                    .size(12.0)
                    .color(p.muted),
            );
        });
        return;
    }
    if ws.analysis.outline_meta.totals.len() != ws.analysis.headings.len() {
        ws.analysis.outline_meta = OutlineMeta::from_headings(&ws.analysis.headings);
    }
    let filtering = !state.filter.trim().is_empty();
    let q_lower = state.filter.trim().to_lowercase();
    let (visible, direct) = filter_outline_with_floats(
        &ws.analysis.headings,
        &before_floats,
        &after_floats,
        &state.filter,
        state.show_floats,
    );
    let min_level = ws.analysis.outline_meta.min_level;
    let totals = &ws.analysis.outline_meta.totals;
    let keys = &ws.analysis.outline_meta.keys;
    let current = ws.current_heading();
    let has_children = |i: usize| {
        i + 1 < ws.analysis.headings.len()
            && ws.analysis.headings[i + 1].level > ws.analysis.headings[i].level
    };
    let w = ui.available_width();
    let mut hide_below: Option<u8> = None;
    let mut jump = None;
    let mut fold = None;
    let mut ctx_menu: Option<OutlineContext> = None;
    let mut shown_any = false;
    for (fi, f) in top_level_floats.iter().enumerate() {
        if filtering && !float_matches_query(f, &q_lower) {
            continue;
        }
        shown_any = true;
        draw_outline_float_row(
            ui,
            p,
            w,
            14.0,
            f,
            ui.make_persistent_id(("outline-top-float", fi)),
            &mut jump,
            &mut ctx_menu,
        );
    }
    for (i, h) in ws.analysis.headings.iter().enumerate() {
        if !filtering {
            if let Some(l) = hide_below {
                if h.level > l {
                    continue;
                }
                hide_below = None;
            }
            let folded = ws.outline_folded.contains(&keys[i]);
            if folded && has_children(i) {
                hide_below = Some(h.level);
            }
        }
        if !visible[i] {
            continue;
        }
        shown_any = true;
        let indent = 10.0 + (h.level.saturating_sub(min_level)) as f32 * 13.0;
        if state.show_floats
            && let Some(bf) = before_floats.get(i)
        {
            for (fi, f) in bf.iter().enumerate() {
                if filtering && !float_matches_query(f, &q_lower) {
                    continue;
                }
                draw_outline_float_row(
                    ui,
                    p,
                    w,
                    indent + 14.0,
                    f,
                    ui.make_persistent_id(("outline-before-float", i, fi)),
                    &mut jump,
                    &mut ctx_menu,
                );
            }
        }
        let folded = !filtering && ws.outline_folded.contains(&keys[i]);
        let (rect, _) = ui.allocate_exact_size(vec2(w, 27.0), Sense::hover());
        if ui.is_rect_visible(rect) {
            let row_pill = rect.shrink2(vec2(6.0, 0.0));
            let twist =
                Rect::from_min_size(pos2(rect.left() + indent, rect.top()), vec2(14.0, 27.0));
            let entry = Rect::from_min_max(pos2(twist.right(), rect.top()), rect.max);
            let er = ui.interact(entry, ui.make_persistent_id(("heading", i)), Sense::click());
            let title = if h.title.is_empty() {
                "(untitled)".to_owned()
            } else {
                h.title.clone()
            };
            er.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &title));
            let on = current == Some(i);
            if on {
                ui.painter()
                    .rect_filled(row_pill, CornerRadius::same(6), p.rail_active);
            } else if er.hovered() {
                ui.painter()
                    .rect_filled(row_pill, CornerRadius::same(6), p.surface_3);
            }
            if has_children(i) && !filtering {
                let tr = ui.interact(twist, ui.make_persistent_id(("twist", i)), Sense::click());
                tr.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Button,
                        true,
                        if folded { "Expand" } else { "Collapse" },
                    )
                });
                let g =
                    ui.painter()
                        .layout_no_wrap("▾".into(), FontId::proportional(11.0), p.faint);
                let center = twist.center();
                let rot = if folded {
                    -std::f32::consts::FRAC_PI_2
                } else {
                    0.0
                };
                ui.painter().add(
                    egui::epaint::TextShape::new(center - g.size() / 2.0, g, p.faint)
                        .with_angle_and_anchor(rot, Align2::CENTER_CENTER),
                );
                if tr.clicked() {
                    fold = Some(keys[i].clone());
                }
            }
            let ancestor_only = filtering && !direct[i];
            let ink = if on {
                p.ink
            } else if ancestor_only {
                p.faint
            } else if er.hovered() || h.level == min_level {
                p.ink_2
            } else {
                p.muted
            };
            let n = format!("{}w", totals[i]);
            let ng = ui
                .painter()
                .layout_no_wrap(n, FontId::monospace(10.5), p.faint);
            let nx = row_pill.right() - 8.0 - ng.size().x;
            ui.painter()
                .galley(pos2(nx, entry.center().y - ng.size().y / 2.0), ng, p.faint);
            let mut job = egui::text::LayoutJob::simple_singleline(
                title,
                FontId::new(
                    12.5,
                    if (on || h.level == min_level) && !ancestor_only {
                        theme::font::sans_500()
                    } else {
                        egui::FontFamily::Proportional
                    },
                ),
                ink,
            );
            job.wrap.max_width = (nx - entry.left() - 4.0 - 8.0).max(16.0);
            job.wrap.max_rows = 1;
            job.wrap.overflow_character = Some('…');
            let tg = ui.fonts_mut(|f| f.layout_job(job));
            ui.painter().galley(
                pos2(entry.left() + 4.0, entry.center().y - tg.size().y / 2.0),
                tg,
                ink,
            );
            let er = er
                .on_hover_text(format!("{}:{} · {} words", h.file, h.line, totals[i]))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if er.clicked() {
                jump = Some((h.file.clone(), (h.line as usize).max(1)));
            }
            if er.secondary_clicked() {
                let at = er.interact_pointer_pos().unwrap_or(rect.left_bottom());
                ctx_menu = Some(OutlineContext {
                    file: h.file.clone(),
                    line: (h.line as usize).max(1),
                    label: heading_label(ws, i),
                    anchor: Rect::from_min_size(at, Vec2::ZERO),
                });
            }
        }
        if state.show_floats
            && !folded
            && let Some(af) = after_floats.get(i)
        {
            for (fi, f) in af.iter().enumerate() {
                if filtering && !direct[i] && !float_matches_query(f, &q_lower) {
                    continue;
                }
                draw_outline_float_row(
                    ui,
                    p,
                    w,
                    indent + 24.0,
                    f,
                    ui.make_persistent_id(("outline-after-float", i, fi)),
                    &mut jump,
                    &mut ctx_menu,
                );
            }
        }
    }
    if filtering && !shown_any {
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(
                egui::RichText::new("No outline items match.")
                    .size(12.0)
                    .color(p.muted),
            );
        });
    }
    if let Some(k) = fold
        && !ws.outline_folded.remove(&k)
    {
        ws.outline_folded.insert(k);
    }
    if let Some(c) = ctx_menu {
        ws.menu = None;
        state.context = Some(c);
    }
    if let Some((file, line)) = jump {
        ws.goto(backend, &file, line);
    }
}
