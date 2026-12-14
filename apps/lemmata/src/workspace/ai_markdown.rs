//! Markdown for the AI panel's assistant messages: a small parser for what chat models actually
//! write (headings, emphasis, inline code, links, lists, quotes, rules, fenced code, GFM tables) and
//! a renderer that lays every block out inside the width it is given, so nothing pushes the sidebar
//! wider.
//!
//! No Markdown crate: the subset is small, streaming text arrives half-finished (an unclosed fence
//! or `**` must render as it stands, then settle), and every new dependency needs its own
//! `[profile.release.package.*]` entry and licence review.

use crate::theme::{self, Palette};
use crate::widgets::{Button, Kind, Size};
use eframe::egui::{
    self, Align, CornerRadius, CursorIcon, FontId, Label, Layout, Margin, Sense, Stroke,
    TextFormat, Ui, WidgetText, text::LayoutJob, vec2,
};
use std::ops::Range;

/// Body text size in a message.
const BODY: f32 = 12.5;
/// Code (inline and fenced) is a touch smaller than the text around it.
const CODE: f32 = 11.5;
/// Lists nest this many points per level.
const INDENT: f32 = 14.0;
/// The bullet or number column of a list item.
const MARKER_W: f32 = 20.0;
/// Nesting deeper than this is drawn at this depth.
const MAX_DEPTH: usize = 4;

/// One run of inline text with a single style.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Marker {
    Bullet,
    Number(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Block {
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Paragraph(Vec<Span>),
    Item {
        depth: usize,
        marker: Marker,
        spans: Vec<Span>,
    },
    Quote(Vec<Span>),
    Code {
        lang: String,
        text: String,
    },
    /// A GFM table: one alignment per column, a header row and the body rows. Every row has exactly
    /// `aligns.len()` cells (short rows are padded, long ones cut).
    Table {
        aligns: Vec<ColAlign>,
        header: Vec<Vec<Span>>,
        rows: Vec<Vec<Vec<Span>>>,
    },
    Rule,
}

/// A table column's alignment, from the `:---`, `:---:` and `---:` of the delimiter row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColAlign {
    Left,
    Center,
    Right,
}

// ── Block parser ───────────────────────────────────────────────────────

/// What the lines read so far add up to, until a blank line or another block closes it.
enum Open {
    Paragraph(String),
    Item(usize, Marker, String),
    Quote(String),
}

impl Open {
    fn push_line(&mut self, line: &str) {
        let (Open::Paragraph(t) | Open::Item(_, _, t) | Open::Quote(t)) = self;
        t.push('\n');
        t.push_str(line);
    }

    fn close(self, out: &mut Vec<Block>) {
        out.push(match self {
            Open::Paragraph(t) => Block::Paragraph(parse_inline(&t)),
            Open::Item(depth, marker, t) => Block::Item {
                depth,
                marker,
                spans: parse_inline(&t),
            },
            Open::Quote(t) => Block::Quote(parse_inline(&t)),
        });
    }
}

pub(crate) fn parse(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut open: Option<Open> = None;
    let mut fence: Option<(String, String)> = None; // (language, collected text)

    let lines: Vec<&str> = text.lines().collect();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        at += 1;
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed
            .strip_prefix("```")
            .or_else(|| trimmed.strip_prefix("~~~"))
        {
            if let Some((lang, code)) = fence.take() {
                out.push(Block::Code {
                    lang,
                    text: code.trim_end_matches('\n').to_owned(),
                });
            } else {
                if let Some(o) = open.take() {
                    o.close(&mut out);
                }
                fence = Some((rest.trim().to_owned(), String::new()));
            }
            continue;
        }
        if let Some((_, code)) = &mut fence {
            code.push_str(line);
            code.push('\n');
            continue;
        }
        if trimmed.is_empty() {
            if let Some(o) = open.take() {
                o.close(&mut out);
            }
            continue;
        }
        if trimmed.contains('|')
            && !trimmed.starts_with('>')
            && let Some(delimiter) = lines.get(at)
            && let Some(aligns) = delimiter_row(delimiter)
        {
            let header = split_row(trimmed);
            if header.len() == aligns.len() {
                if let Some(o) = open.take() {
                    o.close(&mut out);
                }
                at += 1;
                let mut rows = Vec::new();
                while let Some(next) = lines.get(at) {
                    let t = next.trim();
                    // A body row needs a pipe: a plain line ends the table and starts a paragraph.
                    if t.is_empty() || !t.contains('|') || is_fence(t) {
                        break;
                    }
                    rows.push(table_cells(t, aligns.len()));
                    at += 1;
                }
                out.push(Block::Table {
                    header: table_cells(trimmed, aligns.len()),
                    aligns,
                    rows,
                });
                continue;
            }
        }
        if let Some(Open::Quote(_)) = &open
            && let Some(rest) = trimmed.strip_prefix('>')
            && let Some(o) = &mut open
        {
            o.push_line(rest.trim_start());
            continue;
        }
        if let Some(block) = line_block(line, trimmed) {
            if let Some(o) = open.take() {
                o.close(&mut out);
            }
            match block {
                Started::Done(b) => out.push(b),
                Started::Open(o) => open = Some(o),
            }
            continue;
        }
        match &mut open {
            Some(o) => o.push_line(trimmed),
            None => open = Some(Open::Paragraph(trimmed.to_owned())),
        }
    }
    // A fence still open is a code block being streamed.
    if let Some((lang, code)) = fence {
        out.push(Block::Code {
            lang,
            text: code.trim_end_matches('\n').to_owned(),
        });
    }
    if let Some(o) = open {
        o.close(&mut out);
    }
    out
}

enum Started {
    Done(Block),
    Open(Open),
}

fn is_fence(trimmed: &str) -> bool {
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

/// The cells of one table row, outer pipes optional and `\|` kept as a literal pipe.
fn split_row(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // Keep the backslash: the inline parser turns `\|` into `|`.
            '\\' if chars.peek() == Some(&'|') => {
                cur.push_str("\\|");
                chars.next();
            }
            '|' => cells.push(std::mem::take(&mut cur).trim().to_owned()),
            _ => cur.push(c),
        }
    }
    // No closing pipe: the last cell is still being written.
    if !cur.trim().is_empty() {
        cells.push(cur.trim().to_owned());
    }
    cells
}

/// `| --- | :-: | --: |`: the alignments, if `line` is a table's delimiter row.
fn delimiter_row(line: &str) -> Option<Vec<ColAlign>> {
    // A pipe keeps `---` (a rule) and `-` (a list) from passing as a one-column delimiter.
    if !line.contains('|') {
        return None;
    }
    let cells = split_row(line);
    if cells.is_empty() {
        return None;
    }
    cells
        .iter()
        .map(|c| {
            let left = c.starts_with(':');
            let right = c.ends_with(':');
            let dashes = c.trim_matches(':');
            if dashes.is_empty() || !dashes.bytes().all(|b| b == b'-') {
                return None;
            }
            Some(match (left, right) {
                (true, true) => ColAlign::Center,
                (false, true) => ColAlign::Right,
                _ => ColAlign::Left,
            })
        })
        .collect()
}

/// A row's cells as inline spans, padded or cut to `n` columns.
fn table_cells(line: &str, n: usize) -> Vec<Vec<Span>> {
    let mut cells: Vec<Vec<Span>> = split_row(line).iter().map(|c| parse_inline(c)).collect();
    cells.resize_with(n, Vec::new);
    cells
}

/// The block a line starts, if it starts one (otherwise it continues the open paragraph).
fn line_block(line: &str, trimmed: &str) -> Option<Started> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes)
        && let Some(rest) = trimmed[hashes..].strip_prefix(' ')
    {
        return Some(Started::Done(Block::Heading {
            level: hashes as u8,
            spans: parse_inline(rest.trim().trim_end_matches('#').trim_end()),
        }));
    }
    if is_rule(trimmed) {
        return Some(Started::Done(Block::Rule));
    }
    if let Some(rest) = trimmed.strip_prefix('>') {
        return Some(Started::Open(Open::Quote(rest.trim_start().to_owned())));
    }
    let indent = line.len() - trimmed.len();
    let depth = (indent / 2).min(MAX_DEPTH);
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(bullet) {
            return Some(Started::Open(Open::Item(
                depth,
                Marker::Bullet,
                rest.trim_start().to_owned(),
            )));
        }
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&digits)
        && let Some(rest) = trimmed[digits..]
            .strip_prefix(". ")
            .or_else(|| trimmed[digits..].strip_prefix(") "))
    {
        return Some(Started::Open(Open::Item(
            depth,
            Marker::Number(format!("{}.", &trimmed[..digits])),
            rest.trim_start().to_owned(),
        )));
    }
    None
}

fn is_rule(trimmed: &str) -> bool {
    let mut chars = trimmed.chars().filter(|c| !c.is_whitespace());
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && chars.clone().all(|c| c == first) && chars.count() >= 2
}

// ── Inline parser ──────────────────────────────────────────────────────

pub(crate) fn parse_inline(s: &str) -> Vec<Span> {
    let mut out = Vec::new();
    inline_into(s, &Span::default(), 0, &mut out);
    out
}

fn push_text(out: &mut Vec<Span>, style: &Span, text: &mut String) {
    if text.is_empty() {
        return;
    }
    out.push(Span {
        text: std::mem::take(text),
        ..style.clone()
    });
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

fn inline_into(s: &str, style: &Span, depth: u8, out: &mut Vec<Span>) {
    let b = s.as_bytes();
    let mut i = 0;
    let mut plain = String::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b'\\' if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() => {
                plain.push(b[i + 1] as char);
                i += 2;
            }
            b'`' => {
                let run = b[i..].iter().take_while(|&&x| x == b'`').count();
                match find_run(b, i + run, b'`', run) {
                    Some(close) => {
                        push_text(out, style, &mut plain);
                        let inner = &s[i + run..close];
                        let inner = match (inner.strip_prefix(' '), inner.strip_suffix(' ')) {
                            (Some(_), Some(_)) if inner.trim().len() + 2 <= inner.len() => {
                                &inner[1..inner.len() - 1]
                            }
                            _ => inner,
                        };
                        out.push(Span {
                            text: inner.to_owned(),
                            code: true,
                            ..style.clone()
                        });
                        i = close + run;
                    }
                    None => {
                        plain.push_str(&s[i..i + run]);
                        i += run;
                    }
                }
            }
            b'[' | b'!' if style.link.is_none() && depth < 4 => {
                let bang = c == b'!';
                let open = if bang { i + 1 } else { i };
                if let Some((label, url, end)) = link_at(s, open) {
                    push_text(out, style, &mut plain);
                    let linked = Span {
                        link: Some(url.to_owned()),
                        ..style.clone()
                    };
                    let before = out.len();
                    inline_into(label, &linked, depth + 1, out);
                    if out.len() == before {
                        out.push(Span {
                            text: url.to_owned(),
                            ..linked
                        });
                    }
                    i = end;
                } else {
                    plain.push(c as char);
                    i += 1;
                }
            }
            b'*' | b'_' | b'~' if depth < 4 => {
                let run = b[i..].iter().take_while(|&&x| x == c).count();
                let n = if run >= 2 { 2 } else { 1 };
                let prev = s[..i].chars().next_back();
                let after = i + n;
                let opens = c != b'~' || n == 2;
                let next = s[after..].chars().next();
                let can_open = opens
                    && next.is_some_and(|x| !x.is_whitespace())
                    && (c != b'_' || !is_word(prev));
                let closing = if can_open {
                    find_close(s, after, c, n)
                } else {
                    None
                };
                match closing {
                    Some((inner_end, close_end)) => {
                        push_text(out, style, &mut plain);
                        let mut inner_style = style.clone();
                        match (c, n) {
                            (b'~', _) => inner_style.strike = true,
                            (_, 2) => inner_style.bold = true,
                            _ => inner_style.italic = true,
                        }
                        inline_into(&s[after..inner_end], &inner_style, depth + 1, out);
                        i = close_end;
                    }
                    None => {
                        plain.push_str(&s[i..i + run]);
                        i += run;
                    }
                }
            }
            b'h' if style.link.is_none()
                && !is_word(s[..i].chars().next_back())
                && (s[i..].starts_with("http://") || s[i..].starts_with("https://")) =>
            {
                let end = s[i..]
                    .find(|ch: char| ch.is_whitespace() || ch == '<' || ch == '>')
                    .map_or(s.len(), |n| i + n);
                let url = trim_url(&s[i..end]);
                push_text(out, style, &mut plain);
                out.push(Span {
                    text: url.to_owned(),
                    link: Some(url.to_owned()),
                    ..style.clone()
                });
                i += url.len();
            }
            _ => {
                let ch = s[i..].chars().next().unwrap_or(' ');
                plain.push(ch);
                i += ch.len_utf8().max(1);
            }
        }
    }
    push_text(out, style, &mut plain);
}

/// A bare URL without the sentence punctuation that follows it.
fn trim_url(url: &str) -> &str {
    let mut url = url;
    loop {
        let trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '"', ']']);
        let trimmed = match trimmed.strip_suffix(')') {
            Some(t) if !trimmed.contains('(') => t,
            _ => trimmed,
        };
        if trimmed.len() == url.len() {
            return url;
        }
        url = trimmed;
    }
}

/// The start of the next run of exactly `len` of `ch` at or after `from`.
fn find_run(b: &[u8], from: usize, ch: u8, len: usize) -> Option<usize> {
    let mut j = from;
    while j < b.len() {
        if b[j] == ch {
            let run = b[j..].iter().take_while(|&&x| x == ch).count();
            if run == len {
                return Some(j);
            }
            j += run;
        } else {
            j += 1;
        }
    }
    None
}

/// The close of an emphasis opened just before `from`: `(end of inner text, end of delimiter)`.
fn find_close(s: &str, from: usize, ch: u8, n: usize) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let mut j = from;
    while j < b.len() {
        match b[j] {
            b'`' => {
                // Delimiters inside a code span are not emphasis.
                let run = b[j..].iter().take_while(|&&x| x == b'`').count();
                j = find_run(b, j + run, b'`', run).map_or(j + run, |c| c + run);
            }
            b'\\' => j += 2,
            x if x == ch => {
                let run = b[j..].iter().take_while(|&&y| y == ch).count();
                let prev = s[..j].chars().next_back();
                let closes = run >= n
                    && j > from
                    && prev.is_some_and(|p| !p.is_whitespace())
                    && (n == 2 || run == 1)
                    && (ch != b'_' || !is_word(s[j + run..].chars().next()));
                if closes {
                    // `***x***`: the delimiter is the last `n` of the run.
                    let start = j + run - n;
                    return Some((start, start + n));
                }
                j += run;
            }
            _ => j += 1,
        }
    }
    None
}

/// `[label](url)` at byte `open` (the `[`): `(label, url, end of the link)`.
fn link_at(s: &str, open: usize) -> Option<(&str, &str, usize)> {
    let b = s.as_bytes();
    if b.get(open) != Some(&b'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut j = open;
    let close = loop {
        match *b.get(j)? {
            b'\\' => j += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    break j;
                }
            }
            _ => {}
        }
        j += 1;
    };
    if b.get(close + 1) != Some(&b'(') {
        return None;
    }
    let mut parens = 1usize;
    let mut k = close + 2;
    while k < b.len() {
        match b[k] {
            b'(' => parens += 1,
            b')' => {
                parens -= 1;
                if parens == 0 {
                    break;
                }
            }
            b' ' if parens == 1 => break, // a title follows; the url ends here
            _ => {}
        }
        k += 1;
    }
    let url_end = k;
    let end = if b.get(k) == Some(&b')') {
        k + 1
    } else {
        let rest = s[k..].find(')')?;
        k + rest + 1
    };
    let url = s[close + 2..url_end].trim().trim_matches(['<', '>']);
    if url.is_empty() {
        return None;
    }
    Some((&s[open + 1..close], url, end))
}

// ── Rendering ──────────────────────────────────────────────────────────

/// Only these open from a click: a model must not be able to launch `file:` or custom schemes.
pub(crate) fn link_is_openable(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

/// The text of `spans` as one wrapped layout, with the character range of every link in it.
fn layout(
    spans: &[Span],
    p: &Palette,
    size: f32,
    heading: bool,
    width: f32,
) -> (LayoutJob, Vec<(Range<usize>, String)>) {
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    let mut links = Vec::new();
    let mut chars = 0usize;
    for span in spans {
        let font_id = if span.code {
            FontId::monospace(size - 1.0)
        } else if span.bold || heading {
            FontId::new(size, theme::font::sans_600())
        } else {
            FontId::proportional(size)
        };
        let linked = span.link.as_ref().is_some_and(|u| link_is_openable(u));
        let color = if linked { p.accent_text } else { p.ink };
        job.append(
            &span.text,
            0.0,
            TextFormat {
                font_id,
                color,
                italics: span.italic,
                background: if span.code {
                    p.surface_3
                } else {
                    egui::Color32::TRANSPARENT
                },
                underline: if linked {
                    Stroke::new(1.0, p.accent_text)
                } else {
                    Stroke::NONE
                },
                strikethrough: if span.strike {
                    Stroke::new(1.0, p.muted)
                } else {
                    Stroke::NONE
                },
                line_height: Some((size * 1.45).round()),
                ..Default::default()
            },
        );
        let len = span.text.chars().count();
        if linked && let Some(url) = &span.link {
            links.push((chars..chars + len, url.clone()));
        }
        chars += len;
    }
    (job, links)
}

/// One run of styled text that wraps at the width left to it and opens its links on click.
fn rich_text(ui: &mut Ui, p: &Palette, spans: &[Span], size: f32, heading: bool) {
    let width = ui.available_width();
    let (job, links) = layout(spans, p, size, heading, width);
    if links.is_empty() {
        ui.add(Label::new(job));
        return;
    }
    let probe = job.clone();
    let resp = ui.add(Label::new(WidgetText::from(job)).sense(Sense::click()));
    let Some(pos) = resp.hover_pos() else { return };
    let galley = ui.ctx().fonts_mut(|f| f.layout_job(probe));
    let at: usize = galley.cursor_from_pos(pos - resp.rect.min).index.into();
    if let Some((_, url)) = links.iter().find(|(r, _)| r.contains(&at)) {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        resp.clone().on_hover_text(url);
        if resp.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }
}

/// Renders assistant Markdown inside the width `ui` has left. Returns the code of a fenced block
/// whose "Insert" button was clicked.
pub(crate) fn render(ui: &mut Ui, p: &Palette, text: &str) -> Option<String> {
    // Nothing below may ask for more than the panel gives: blocks wrap, they never extend.
    let width = ui.available_width();
    ui.scope(|ui| {
        ui.set_max_width(width);
        ui.spacing_mut().item_spacing.y = 4.0;
        let mut to_insert = None;
        for block in parse(text) {
            match block {
                Block::Heading { level, spans } => {
                    ui.add_space(if level <= 2 { 6.0 } else { 3.0 });
                    let size = match level {
                        1 => 15.0,
                        2 => 14.0,
                        3 => 13.0,
                        _ => BODY,
                    };
                    rich_text(ui, p, &spans, size, true);
                }
                Block::Paragraph(spans) => {
                    rich_text(ui, p, &spans, BODY, false);
                    ui.add_space(2.0);
                }
                Block::Item {
                    depth,
                    marker,
                    spans,
                } => list_item(ui, p, depth, &marker, &spans),
                Block::Quote(spans) => quote(ui, p, &spans),
                Block::Code { lang, text } => {
                    if code_block(ui, p, &lang, &text) {
                        to_insert = Some(text);
                    }
                }
                Block::Table {
                    aligns,
                    header,
                    rows,
                } => {
                    table(ui, p, &aligns, &header, &rows);
                    ui.add_space(4.0);
                }
                Block::Rule => {
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
                    ui.painter().hline(
                        rect.x_range(),
                        rect.center().y,
                        Stroke::new(1.0, p.border_strong),
                    );
                }
            }
        }
        to_insert
    })
    .inner
}

fn quote(ui: &mut Ui, p: &Palette, spans: &[Span]) {
    let r = egui::Frame::new()
        .inner_margin(Margin {
            left: 10,
            right: 0,
            top: 1,
            bottom: 1,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            rich_text(ui, p, spans, BODY, false);
        });
    let rect = r.response.rect;
    ui.painter().line_segment(
        [
            rect.left_top() + vec2(2.0, 0.0),
            rect.left_bottom() + vec2(2.0, 0.0),
        ],
        Stroke::new(2.0, p.border_strong),
    );
}

fn list_item(ui: &mut Ui, p: &Palette, depth: usize, marker: &Marker, spans: &[Span]) {
    let indent = depth as f32 * INDENT;
    let rest = (ui.available_width() - indent - MARKER_W).max(40.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(indent);
        let (rect, _) =
            ui.allocate_exact_size(vec2(MARKER_W, (BODY * 1.45).round()), Sense::hover());
        let (label, color) = match marker {
            Marker::Bullet if depth == 0 => ("•", p.muted),
            Marker::Bullet => ("–", p.muted),
            Marker::Number(n) => (n.as_str(), p.muted),
        };
        ui.painter().text(
            rect.right_center() - vec2(6.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            label,
            FontId::proportional(BODY),
            color,
        );
        ui.vertical(|ui| {
            ui.set_width(rest);
            rich_text(ui, p, spans, BODY, false);
        });
    });
}

/// A fenced block with Copy and Insert. Long lines wrap inside the block. True when Insert was hit.
fn code_block(ui: &mut Ui, p: &Palette, lang: &str, text: &str) -> bool {
    let mut insert = false;
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Button::new("Insert")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        insert = true;
                    }
                    if Button::new("Copy")
                        .kind(Kind::Ghost)
                        .size(Size::Sm)
                        .show(ui, p)
                        .clicked()
                    {
                        ui.ctx().copy_text(text.to_owned());
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let name = if lang.is_empty() { "code" } else { lang };
                        ui.add(
                            Label::new(egui::RichText::new(name).size(10.5).color(p.muted))
                                .truncate(),
                        );
                    });
                });
            });
            ui.add_space(2.0);
            let mut job = LayoutJob::single_section(
                text.to_owned(),
                TextFormat {
                    font_id: FontId::monospace(CODE),
                    color: p.ink,
                    line_height: Some((CODE * 1.4).round()),
                    ..Default::default()
                },
            );
            job.wrap.max_width = ui.available_width();
            job.wrap.break_anywhere = true;
            ui.add(Label::new(job));
        });
    ui.add_space(2.0);
    insert
}

// ── Tables ─────────────────────────────────────────────────────────────

/// Table text is a notch smaller than a paragraph so more columns fit a narrow panel.
const TABLE_TEXT: f32 = 12.0;
const CELL_PAD_X: f32 = 8.0;
const CELL_PAD_Y: f32 = 5.0;
/// No column is squeezed below this (padding included) while there is room to scroll instead.
const MIN_COL_W: f32 = 40.0;
/// A column's narrowest width is its longest word, but never more than this (padding excluded).
const MAX_WORD_FLOOR: f32 = 110.0;

/// Column widths for a table that wants `natural` and can shrink columns to `floor` (both include
/// padding): natural widths when they fit `avail`, otherwise every column gives up the same
/// share of what it wants beyond its floor. The sum is `avail`, or more when even the floors
/// don't fit: the caller scrolls then.
fn fit_columns(natural: &[f32], floor: &[f32], avail: f32) -> Vec<f32> {
    if natural.iter().sum::<f32>() <= avail {
        return natural.to_vec();
    }
    let floors: Vec<f32> = floor.iter().zip(natural).map(|(f, n)| f.min(*n)).collect();
    let floor_total: f32 = floors.iter().sum();
    if floor_total >= avail {
        return floors;
    }
    let want: Vec<f32> = natural.iter().zip(&floors).map(|(n, f)| n - f).collect();
    let want_total: f32 = want.iter().sum();
    let spare = avail - floor_total;
    floors
        .iter()
        .zip(&want)
        .map(|(f, w)| f + spare * w / want_total)
        .collect()
}

/// The text of `spans` without styling.
fn plain_text(spans: &[Span]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

/// A GFM table inside the panel's width: columns shrink and cells wrap, and only when even the
/// narrowest columns don't fit does the table scroll sideways instead of widening the panel.
fn table(
    ui: &mut Ui,
    p: &Palette,
    aligns: &[ColAlign],
    header: &[Vec<Span>],
    rows: &[Vec<Vec<Span>>],
) {
    let avail = ui.available_width();
    let cols = aligns.len();
    let mut natural = vec![MIN_COL_W; cols];
    let mut floor = vec![MIN_COL_W; cols];
    for (r, row) in std::iter::once(header)
        .chain(rows.iter().map(Vec::as_slice))
        .enumerate()
    {
        for (c, cell) in row.iter().enumerate().take(cols) {
            let (job, _) = layout(cell, p, TABLE_TEXT, r == 0, f32::INFINITY);
            let width = ui.fonts_mut(|f| f.layout_job(job)).size().x;
            natural[c] = natural[c].max(width + 2.0 * CELL_PAD_X);
            let word = plain_text(cell)
                .split_whitespace()
                .max_by_key(|w| w.chars().count())
                .map_or(0.0, |w| {
                    let font = if r == 0 {
                        FontId::new(TABLE_TEXT, theme::font::sans_600())
                    } else {
                        FontId::proportional(TABLE_TEXT)
                    };
                    ui.fonts_mut(|f| f.layout_no_wrap(w.to_owned(), font, p.ink))
                        .size()
                        .x
                });
            floor[c] = floor[c].max(word.min(MAX_WORD_FLOOR) + 2.0 * CELL_PAD_X);
        }
    }
    let widths = fit_columns(&natural, &floor, avail);
    if widths.iter().sum::<f32>() > avail + 0.5 {
        egui::ScrollArea::horizontal()
            .auto_shrink([false, true])
            .show(ui, |ui| paint_table(ui, p, aligns, &widths, header, rows));
    } else {
        paint_table(ui, p, aligns, &widths, header, rows);
    }
}

/// Lays the cells out at `widths`, then draws the grid under them: a tinted header, hairlines
/// between cells, and a quiet stripe on every other body row.
fn paint_table(
    ui: &mut Ui,
    p: &Palette,
    aligns: &[ColAlign],
    widths: &[f32],
    header: &[Vec<Span>],
    rows: &[Vec<Vec<Span>>],
) {
    let all: Vec<&[Vec<Span>]> = std::iter::once(header)
        .chain(rows.iter().map(Vec::as_slice))
        .collect();
    let heights: Vec<f32> = all
        .iter()
        .enumerate()
        .map(|(r, row)| {
            let tallest = row
                .iter()
                .zip(widths)
                .map(|(cell, w)| {
                    let (job, _) = layout(cell, p, TABLE_TEXT, r == 0, w - 2.0 * CELL_PAD_X);
                    ui.fonts_mut(|f| f.layout_job(job)).size().y
                })
                .fold(0.0, f32::max);
            tallest.max((TABLE_TEXT * 1.45).round()) + 2.0 * CELL_PAD_Y
        })
        .collect();
    let total = vec2(widths.iter().sum(), heights.iter().sum());
    let (rect, _) = ui.allocate_exact_size(total, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let radius = CornerRadius::same(5);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, p.elevation(1));
    let mut y = rect.top();
    for (r, h) in heights.iter().enumerate() {
        let band = egui::Rect::from_min_size(egui::pos2(rect.left(), y), vec2(rect.width(), *h));
        if r == 0 {
            painter.rect_filled(
                band,
                CornerRadius {
                    nw: 5,
                    ne: 5,
                    sw: 0,
                    se: 0,
                },
                p.surface_3,
            );
        } else if r % 2 == 0 {
            painter.rect_filled(band, 0, p.surface_2);
        }
        y += h;
        if r + 1 < heights.len() {
            let line = if r == 0 { p.border_strong } else { p.border };
            painter.hline(rect.x_range(), y, Stroke::new(1.0, line));
        }
    }
    let mut x = rect.left();
    for w in &widths[..widths.len().saturating_sub(1)] {
        x += w;
        painter.vline(x, rect.y_range(), Stroke::new(1.0, p.border));
    }
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, p.border_strong),
        egui::StrokeKind::Inside,
    );

    let mut y = rect.top();
    for (r, row) in all.iter().enumerate() {
        let mut x = rect.left();
        for ((cell, w), align) in row.iter().zip(widths).zip(aligns) {
            let cell_rect = egui::Rect::from_min_size(
                egui::pos2(x, y + CELL_PAD_Y),
                vec2(*w, heights[r] - 2.0 * CELL_PAD_Y),
            )
            .shrink2(vec2(CELL_PAD_X, 0.0));
            let cross = match align {
                ColAlign::Left => Align::Min,
                ColAlign::Center => Align::Center,
                ColAlign::Right => Align::Max,
            };
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(cell_rect)
                    .layout(Layout::top_down(cross)),
            );
            child.set_clip_rect(cell_rect.intersect(ui.clip_rect()));
            child.spacing_mut().item_spacing = vec2(0.0, 0.0);
            rich_text(&mut child, p, cell, TABLE_TEXT, r == 0);
            x += w;
        }
        y += heights[r];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    fn plain(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn blocks_cover_headings_lists_quotes_rules_and_fences() {
        let md = "# Title\n\nSome *text*.\n\n- one\n  - nested\n2. two\n\n> quoted\n\n---\n\n```tex\n\\section{A}\n```\n";
        let blocks = parse(md);
        assert!(
            matches!(&blocks[0], Block::Heading { level: 1, spans } if plain(spans) == "Title")
        );
        assert!(matches!(&blocks[1], Block::Paragraph(s) if plain(s) == "Some text."));
        assert!(matches!(
            &blocks[2],
            Block::Item {
                depth: 0,
                marker: Marker::Bullet,
                ..
            }
        ));
        assert!(matches!(
            &blocks[3],
            Block::Item {
                depth: 1,
                marker: Marker::Bullet,
                ..
            }
        ));
        assert!(matches!(&blocks[4], Block::Item { marker: Marker::Number(n), .. } if n == "2."));
        assert!(matches!(&blocks[5], Block::Quote(s) if plain(s) == "quoted"));
        assert_eq!(blocks[6], Block::Rule);
        assert_eq!(
            blocks[7],
            Block::Code {
                lang: "tex".into(),
                text: "\\section{A}".into()
            }
        );
        assert_eq!(blocks.len(), 8);
    }

    #[test]
    fn an_unclosed_fence_is_a_code_block_while_streaming() {
        let blocks = parse("Here:\n```latex\n\\begin{align}\nx &= 1");
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            blocks[1],
            Block::Code {
                lang: "latex".into(),
                text: "\\begin{align}\nx &= 1".into()
            }
        );
    }

    #[test]
    fn markup_inside_a_fence_stays_literal() {
        let blocks = parse("```\n# not a heading\n- not a list\n**x**\n```");
        assert_eq!(
            blocks,
            vec![Block::Code {
                lang: String::new(),
                text: "# not a heading\n- not a list\n**x**".into()
            }]
        );
    }

    #[test]
    fn inline_styles() {
        let s = parse_inline("a **bold** and *it* and `co*de*` and ~~gone~~ end");
        let get = |t: &str| {
            s.iter()
                .find(|x| x.text == t)
                .unwrap_or_else(|| panic!("{t}"))
        };
        assert!(get("bold").bold && !get("bold").italic);
        assert!(get("it").italic);
        assert!(get("co*de*").code);
        assert!(get("gone").strike);
        assert_eq!(plain(&s), "a bold and it and co*de* and gone end");
    }

    #[test]
    fn nested_and_triple_emphasis() {
        let s = parse_inline("***both*** and **b *i* b**");
        assert!(s[0].bold && s[0].italic && s[0].text == "both");
        let i = s.iter().find(|x| x.text == "i").unwrap();
        assert!(i.bold && i.italic);
    }

    #[test]
    fn snake_case_and_stray_markers_are_not_emphasis() {
        for text in [
            "my_var_name and other_thing",
            "2 * 3 * 4",
            "unclosed **bold",
            "a_b",
        ] {
            let s = parse_inline(text);
            assert_eq!(plain(&s), text, "{text}");
            assert!(s.iter().all(|x| !x.bold && !x.italic), "{text}");
        }
    }

    #[test]
    fn links_and_bare_urls() {
        let s = parse_inline("see [the **docs**](https://a.b/c) or https://x.y/z. Done");
        let docs: Vec<_> = s
            .iter()
            .filter(|x| x.link.as_deref() == Some("https://a.b/c"))
            .collect();
        assert_eq!(docs.len(), 2);
        assert!(docs[1].bold);
        let bare = s.iter().find(|x| x.text == "https://x.y/z").unwrap();
        assert_eq!(bare.link.as_deref(), Some("https://x.y/z"));
        assert!(plain(&s).ends_with(". Done"));
    }

    #[test]
    fn escapes_and_unicode_survive() {
        let s = parse_inline(r"\*not\* ünïcode ∑ `x` 日本語");
        assert_eq!(plain(&s), "*not* ünïcode ∑ x 日本語");
    }

    #[test]
    fn only_web_and_mail_links_open() {
        assert!(link_is_openable("https://example.org"));
        assert!(link_is_openable("mailto:a@b.c"));
        assert!(!link_is_openable("file:///etc/passwd"));
        assert!(!link_is_openable("javascript:alert(1)"));
    }

    #[test]
    fn hostile_input_does_not_panic() {
        for text in [
            "|",
            "| a |\n|",
            "| a |\n| - |",
            "|||\n|||",
            "a|b\n-|-\n|",
            "| a | b |\n|:-:|\n| 1",
            "\\|\n\\|",
            "| a | b |\n| --- | --- |\n| `x | y` | \\| |\n```",
            "[",
            "[a](",
            "[a](b",
            "![",
            "**",
            "*",
            "`",
            "``a`",
            "~~",
            "[[[[[[a]]]]]]",
            "](",
            "\\",
            "[a]( )",
            "* ",
            "#",
            "1.",
            "> ",
            "```",
            "[x](<",
        ] {
            let _ = parse(text);
        }
        let deep = "*".repeat(500) + "a" + &"*".repeat(500);
        let _ = parse(&deep);
    }

    const TABLE: &str = "Intro\n\n| Name | Role | Score |\n| :--- | :---: | ---: |\n| Alice | Author | 9 |\n| Bob | **Editor** | 7 |\n\nAfter";

    #[test]
    fn a_gfm_table_parses_with_alignments_and_inline_cells() {
        let blocks = parse(TABLE);
        assert_eq!(blocks.len(), 3, "{blocks:?}");
        assert!(matches!(&blocks[0], Block::Paragraph(s) if plain(s) == "Intro"));
        assert!(matches!(&blocks[2], Block::Paragraph(s) if plain(s) == "After"));
        let Block::Table {
            aligns,
            header,
            rows,
        } = &blocks[1]
        else {
            panic!("not a table: {:?}", blocks[1]);
        };
        assert_eq!(aligns, &[ColAlign::Left, ColAlign::Center, ColAlign::Right]);
        assert_eq!(
            header.iter().map(|c| plain(c)).collect::<Vec<_>>(),
            ["Name", "Role", "Score"]
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(plain(&rows[0][0]), "Alice");
        assert!(rows[1][1][0].bold, "inline markup works in a cell");
        assert_eq!(plain(&rows[1][2]), "7");
    }

    #[test]
    fn table_rows_are_padded_cut_and_may_omit_outer_pipes() {
        let blocks = parse("a | b | c\n--|--|--\n1 | 2\n1 | 2 | 3 | 4\n| x |");
        let Block::Table { rows, .. } = &blocks[0] else {
            panic!("{blocks:?}");
        };
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.len() == 3), "{rows:?}");
        assert!(rows[0][2].is_empty(), "a short row is padded");
        assert_eq!(plain(&rows[1][2]), "3", "a long row is cut");
    }

    #[test]
    fn an_escaped_pipe_stays_inside_its_cell() {
        let blocks = parse("| a | b |\n|---|---|\n| x \\| y | z |");
        let Block::Table { rows, .. } = &blocks[0] else {
            panic!("{blocks:?}");
        };
        assert_eq!(plain(&rows[0][0]), "x | y");
        assert_eq!(plain(&rows[0][1]), "z");
    }

    #[test]
    fn a_table_ends_at_a_blank_line_a_plain_line_or_a_fence() {
        for end in ["\n\ntext", "\ntext", "\n```\ncode\n```"] {
            let blocks = parse(&format!("| a |\n|---|\n| 1 |{end}"));
            let Block::Table { rows, .. } = &blocks[0] else {
                panic!("{blocks:?}");
            };
            assert_eq!(rows.len(), 1, "{end:?}");
            assert!(blocks.len() >= 2, "{end:?}: {blocks:?}");
        }
    }

    #[test]
    fn pipes_without_a_delimiter_row_stay_text() {
        for text in [
            "a | b\nplain text",
            "a | b\n---",
            "| a | b |\n| - | - | - |",
            "- not | a table\n- list",
        ] {
            assert!(
                parse(text)
                    .iter()
                    .all(|b| !matches!(b, Block::Table { .. })),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_table_streaming_in_settles_row_by_row() {
        // Header and delimiter are enough for a table; the half-written row pads out.
        let blocks = parse("| a | b |\n|---|---|\n| 1 | 2 |\n| 3");
        let Block::Table { rows, .. } = &blocks[0] else {
            panic!("{blocks:?}");
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(plain(&rows[1][0]), "3");
        assert!(rows[1][1].is_empty());
    }

    #[test]
    fn fit_columns_keeps_natural_widths_when_they_fit() {
        assert_eq!(
            fit_columns(&[50.0, 80.0], &[40.0, 40.0], 200.0),
            [50.0, 80.0]
        );
    }

    #[test]
    fn fit_columns_squeezes_wide_columns_not_narrow_ones_to_the_width() {
        let w = fit_columns(&[60.0, 400.0, 100.0], &[40.0, 60.0, 50.0], 300.0);
        assert!((w.iter().sum::<f32>() - 300.0).abs() < 0.01, "{w:?}");
        for ((w, n), f) in w.iter().zip([60.0, 400.0, 100.0]).zip([40.0, 60.0, 50.0]) {
            assert!(*w <= n + 0.01 && *w >= f - 0.01, "{w} not in {f}..{n}");
        }
        // The wide column takes most of the squeeze.
        assert!(w[1] < 400.0 && w[0] > 40.0);
    }

    #[test]
    fn fit_columns_returns_the_floors_when_even_they_do_not_fit() {
        let w = fit_columns(&[300.0, 300.0], &[120.0, 120.0], 200.0);
        assert_eq!(w, [120.0, 120.0]);
    }

    /// Renders `md` in a panel `width` wide and returns the harness.
    fn panel(md: &str, p: Palette, width: f32) -> egui_kittest::Harness<'static, String> {
        let mut h = crate::testing::cpu_harness_state(
            [width, 500.0],
            p,
            move |ui, md: &mut String| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    render(ui, &p, md);
                });
            },
            md.to_owned(),
        );
        h.run_steps(3);
        h
    }

    #[test]
    fn a_table_fits_a_narrow_panel_in_light_and_dark() {
        for (name, p) in [("light", theme::LIGHT), ("dark", theme::DARK)] {
            let width = 260.0;
            let h = panel(TABLE, p, width);
            for label in ["Name", "Role", "Score", "Alice", "Editor", "9"] {
                let cell = h
                    .query_all_by_label(label)
                    .next()
                    .unwrap_or_else(|| panic!("{name}: no cell {label:?}"));
                let r = cell.rect();
                assert!(
                    r.min.x >= -0.5 && r.max.x <= width + 0.5,
                    "{name}: {label:?} at {r:?} leaves the {width}px panel"
                );
            }
            crate::testing::assert_ui_geometry(&h, name);
        }
    }

    #[test]
    fn a_table_is_painted_with_the_active_themes_tokens() {
        let fills = |h: &egui_kittest::Harness<'_, String>| -> Vec<egui::Color32> {
            h.output()
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) => Some(r.fill),
                    _ => None,
                })
                .collect()
        };
        for p in [theme::LIGHT, theme::DARK] {
            let h = panel(TABLE, p, 360.0);
            let f = fills(&h);
            assert!(f.contains(&p.surface_3), "header fill, dark={}", p.dark);
            assert!(f.contains(&p.elevation(1)), "body fill, dark={}", p.dark);
            // Header, body and stripe must be told apart from one another.
            assert_ne!(p.surface_3, p.elevation(1));
            assert_ne!(p.surface_2, p.surface_3);
        }
    }

    #[test]
    fn a_wide_table_scrolls_instead_of_widening_the_panel() {
        let wide = "| a_very_long_unbreakable_word_1 | a_very_long_unbreakable_word_2 | a_very_long_unbreakable_word_3 | a_very_long_unbreakable_word_4 |\n|---|---|---|---|\n| 1 | 2 | 3 | 4 |";
        let h = panel(wide, theme::LIGHT, 240.0);
        // The panel's own scroll area never grows past its window: no widget lies fully outside
        // it on the left, and the content stays reachable.
        assert!(h.query_all_by_label("1").next().is_some());
        crate::testing::assert_ui_geometry(&h, "wide table");
    }
}
