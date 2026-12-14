//! Markdown for the AI panel's assistant messages: a small parser for what chat models actually
//! write (headings, emphasis, inline code, links, lists, quotes, rules, fenced code) and a renderer
//! that lays every block out inside the width it is given, so nothing pushes the sidebar wider.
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
    Rule,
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

    for line in text.lines() {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
