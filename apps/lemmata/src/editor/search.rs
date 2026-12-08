//! CodeMirror's search panel (@codemirror/search) as Editor.svelte used it: at the bottom of the
//! editor, on `--surface-2`, with find, replace and their options, plus the Go to line panel.

use super::buffer::{Change, ChangeSet, Doc, EditKind, Range, Selection};
use super::view::Editor;
use crate::theme::{self, Palette};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

pub struct Search {
    pub query: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub regexp: bool,
    pub whole_word: bool,
    /// The Go to line panel instead of search.
    pub goto: Option<String>,
    /// Matches as char ranges, for the text version and query they were found for.
    matches: Vec<(usize, usize)>,
    found_for: Option<(u64, String, bool, bool, bool)>,
    /// The document text the matches were found in, with its version: a query keystroke reuses
    /// it instead of copying the whole document again (`E-03`).
    doc_text: Option<(u64, String)>,
    /// The compiled query, by `(query, case_sensitive, regexp)`: typing reuses it (`E-03`).
    compiled: Option<(String, bool, bool, Option<regex::Regex>)>,
    current: Option<(usize, usize)>,
    focus_query: bool,
    /// The regular expression doesn't parse.
    invalid: bool,
    /// The Go-to-line input didn't parse when submitted.
    goto_invalid: bool,
}

impl Search {
    /// Mod-f: opens (or refocuses) search; a one-line selection becomes the query.
    pub fn open(previous: Option<Search>, selected: &str, regexp: bool) -> Self {
        let mut s = previous.unwrap_or_else(|| Self {
            query: String::new(),
            replace: String::new(),
            case_sensitive: false,
            regexp,
            whole_word: false,
            goto: None,
            matches: Vec::new(),
            found_for: None,
            doc_text: None,
            compiled: None,
            current: None,
            focus_query: true,
            invalid: false,
            goto_invalid: false,
        });
        if !selected.is_empty() && !selected.contains('\n') {
            s.query = selected.into();
        }
        s.goto = None;
        s.goto_invalid = false;
        s.focus_query = true;
        s
    }

    /// Mod-Alt-g: the Go to line panel.
    pub fn goto_line(previous: Option<Search>) -> Self {
        let mut s = Self::open(previous, "", false);
        s.goto = Some(String::new());
        s.goto_invalid = false;
        s
    }

    pub fn current(&self) -> Option<(usize, usize)> {
        self.current
    }

    /// The matches overlapping `from..to` (including multi-line matches that cross boundaries).
    pub fn matches_between(
        &self,
        from: usize,
        to: usize,
    ) -> impl Iterator<Item = (usize, usize)> + '_ {
        let start = self.matches.partition_point(|m| m.1 <= from);
        self.matches[start..]
            .iter()
            .copied()
            .take_while(move |m| m.0 < to || (from == to && m.0 < from))
            .filter(move |m| m.1 > from && (m.0 < to || (from == to && m.0 < from)))
    }

    /// Finds the matches again if the text or the query changed (the text is only copied then).
    fn refresh(&mut self, doc: &Doc) {
        // Compared field by field: building the key cloned the query every frame (`E-03`).
        let same = self.found_for.as_ref().is_some_and(|k| {
            k.0 == doc.version
                && k.1 == self.query
                && k.2 == self.case_sensitive
                && k.3 == self.regexp
                && k.4 == self.whole_word
        });
        if same {
            return;
        }
        // A query keystroke keeps the text copy; only an edit recopies the document.
        if self
            .doc_text
            .as_ref()
            .is_none_or(|(v, _)| *v != doc.version)
        {
            self.doc_text = Some((doc.version, doc.text()));
        }
        let whole_word = self.whole_word;
        self.ensure_compiled();
        let re = self.compiled.as_ref().and_then(|(_, _, _, r)| r.as_ref());
        let text = &self.doc_text.as_ref().expect("just filled").1;
        self.matches = match re {
            Some(re) => find_all_with(re, text, whole_word),
            None => Vec::new(),
        };
        self.found_for = Some((
            doc.version,
            self.query.clone(),
            self.case_sensitive,
            self.regexp,
            self.whole_word,
        ));
        self.invalid = self.regexp
            && !self.query.is_empty()
            && self
                .compiled
                .as_ref()
                .is_some_and(|(_, _, _, r)| r.is_none());
        if self.current.is_some_and(|c| !self.matches.contains(&c)) {
            self.current = None;
        }
    }

    /// The query as a compiled regex, rebuilt only when the query or its options change.
    fn ensure_compiled(&mut self) {
        let hit = self.compiled.as_ref().is_some_and(|(q, c, r, _)| {
            *q == self.query && *c == self.case_sensitive && *r == self.regexp
        });
        if !hit {
            let re = if self.query.is_empty() {
                None
            } else {
                regex(&self.query, self.case_sensitive, self.regexp).ok()
            };
            self.compiled = Some((self.query.clone(), self.case_sensitive, self.regexp, re));
        }
    }
}

/// The query as a regex; `^` and `$` match at every line (also before `\r\n`).
fn regex(query: &str, case_sensitive: bool, regexp: bool) -> Result<regex::Regex, regex::Error> {
    let pattern = if regexp {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    let flags = if case_sensitive { "(?mR)" } else { "(?imR)" };
    regex::Regex::new(&format!("{flags}{pattern}"))
}

/// The replacement for the match at char `from`: in regexp mode `$1` and `${name}` are expanded.
fn replacement(
    s: &Search,
    re: Option<&regex::Regex>,
    text: &str,
    byte_of: &[usize],
    from: usize,
) -> String {
    let Some(re) = re else {
        return s.replace.clone();
    };
    let at = byte_of.get(from).copied().unwrap_or(text.len());
    re.captures_at(text, at)
        .filter(|c| c.get(0).is_some_and(|m| m.start() == at))
        .map_or_else(
            || s.replace.clone(),
            |c| {
                let mut out = String::new();
                c.expand(&s.replace, &mut out);
                out
            },
        )
}

/// Byte offset of every char, and of the end.
fn byte_offsets(text: &str) -> Vec<usize> {
    let mut v: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    v.push(text.len());
    v
}

/// Every match of the query, as char ranges.
pub fn find_all(
    text: &str,
    query: &str,
    case_sensitive: bool,
    regexp: bool,
    whole_word: bool,
) -> Vec<(usize, usize)> {
    if query.is_empty() {
        return Vec::new();
    }
    let Ok(re) = regex(query, case_sensitive, regexp) else {
        return Vec::new();
    };
    find_all_with(&re, text, whole_word)
}

/// [`find_all`] with the query already compiled (the Find panel keeps it across keystrokes, `E-03`).
fn find_all_with(re: &regex::Regex, text: &str, whole_word: bool) -> Vec<(usize, usize)> {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    // Byte offsets to char offsets, counted on from the previous match.
    let (mut byte, mut ch) = (0, 0);
    let mut char_at = |b: usize| {
        ch += text[byte..b].chars().count();
        byte = b;
        ch
    };
    re.find_iter(text)
        .filter(|m| !m.as_str().is_empty())
        .filter(|m| {
            !whole_word
                || (!word(text[..m.start()].chars().next_back())
                    && !word(text[m.end()..].chars().next()))
        })
        .map(|m| (char_at(m.start()), char_at(m.end())))
        .collect()
}

/// Mod-g / Enter: selects the next match after the selection (wrapping around); Shift goes back.
pub fn find_next(ed: &mut Editor, forward: bool) {
    let Some(s) = ed.search.as_mut() else { return };
    s.refresh(&ed.doc);
    if s.matches.is_empty() {
        return;
    }
    let main = ed.doc.selection.main();
    let m = if forward {
        s.matches
            .iter()
            .find(|m| m.0 >= main.to() && (m.0, m.1) != (main.from(), main.to()))
            .or(s.matches.first())
    } else {
        s.matches
            .iter()
            .rev()
            .find(|m| m.1 <= main.from())
            .or(s.matches.last())
    };
    if let Some(&(a, b)) = m {
        s.current = Some((a, b));
        ed.doc.selection = Selection::single(Range::new(a, b));
        ed.reveal = true;
    }
}

/// Mod-Shift-l / "all": selects every match.
pub fn select_all_matches(ed: &mut Editor) {
    // Without a search open, the main selection is what to look for (selectSelectionMatches).
    let matches = match ed.search.as_mut() {
        Some(s) => {
            s.refresh(&ed.doc);
            s.matches.clone()
        }
        None => {
            let sel = ed.selected_text();
            if sel.is_empty() {
                return;
            }
            find_all(&ed.doc.text(), &sel, true, false, false)
        }
    };
    if matches.is_empty() {
        return;
    }
    let ranges = matches.iter().map(|&(a, b)| Range::new(a, b)).collect();
    ed.doc.selection = Selection::normalized(ranges, 0);
}

/// "replace": the current match (if selected) becomes the replacement, then the next one is selected.
fn replace_next(ed: &mut Editor) {
    let Some(s) = ed.search.as_mut() else { return };
    s.refresh(&ed.doc);
    let main = ed.doc.selection.main();
    if s.matches.contains(&(main.from(), main.to())) {
        let text = ed.doc.text();
        let re = s
            .regexp
            .then(|| regex(&s.query, s.case_sensitive, true).ok())
            .flatten();
        let replacement = replacement(s, re.as_ref(), &text, &byte_offsets(&text), main.from());
        let n = replacement.chars().count();
        let cs = ChangeSet::new(vec![Change {
            from: main.from(),
            to: main.to(),
            insert: replacement,
        }]);
        ed.doc
            .apply(cs, Selection::cursor(main.from() + n), EditKind::Other);
    }
    find_next(ed, true);
}

fn replace_all(ed: &mut Editor) {
    let Some(s) = ed.search.as_mut() else { return };
    s.refresh(&ed.doc);
    if s.matches.is_empty() {
        return;
    }
    let text = ed.doc.text();
    let bytes = byte_offsets(&text);
    let re = s
        .regexp
        .then(|| regex(&s.query, s.case_sensitive, true).ok())
        .flatten();
    let changes = s
        .matches
        .iter()
        .map(|&(a, b)| Change {
            from: a,
            to: b,
            insert: replacement(s, re.as_ref(), &text, &bytes, a),
        })
        .collect();
    let cs = ChangeSet::new(changes);
    let head = cs.map(ed.doc.selection.main().head, 1);
    ed.doc.apply(cs, Selection::cursor(head), EditKind::Other);
}

/// "line", "line:col", "+n"/"-n" (relative) or "n%" (of the document), as CodeMirror's gotoLine.
pub fn parse_goto(
    input: &str,
    current_line: usize,
    lines: usize,
) -> Option<(usize, Option<usize>)> {
    if lines == 0 {
        return None;
    }
    let t = input.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let v: f64 = pct.parse().ok()?;
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        let n = ((v / 100.0) * lines as f64)
            .round()
            .clamp(1.0, lines as f64) as usize;
        return Some((n.clamp(1, lines), None));
    }
    let (line, col) = match t.split_once(':') {
        Some((l, c)) => (l, Some(c.parse::<usize>().ok()?)),
        None => (t, None),
    };
    let n = if let Some(r) = line.strip_prefix('+') {
        current_line.saturating_add(r.parse::<usize>().ok()?)
    } else if let Some(r) = line.strip_prefix('-') {
        current_line.saturating_sub(r.parse::<usize>().ok()?)
    } else {
        line.parse().ok()?
    };
    Some((n.clamp(1, lines), col))
}

/// CodeMirror's `.cm-button`: a small gradient button at 70 % of the editor's font size.
fn cm_button(ui: &mut Ui, p: &Palette, label: &str, size: f32) -> egui::Response {
    let font = FontId::proportional(size * 0.7);
    let g = ui.painter().layout_no_wrap(label.into(), font, p.ink);
    let (rect, r) = ui.allocate_exact_size(
        vec2(
            g.size().x + 2.0 * size * 0.7,
            g.size().y + 0.4 * size * 0.7 + 2.0,
        ),
        Sense::click(),
    );
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let (top, bottom) = if p.dark {
        (
            Color32::from_rgb(0x39, 0x39, 0x39),
            Color32::from_rgb(0x11, 0x11, 0x11),
        )
    } else {
        (
            Color32::from_rgb(0xef, 0xf1, 0xf5),
            Color32::from_rgb(0xd9, 0xd9, 0xdf),
        )
    };
    let (top, bottom) = if r.is_pointer_button_down_on() {
        (bottom, top)
    } else {
        (top, bottom)
    };
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    ui.painter().add(egui::Shape::mesh(mesh));
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(1),
        Stroke::new(1.0, Color32::from_rgb(0x88, 0x88, 0x88)),
        StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.center() - g.size() / 2.0, g, p.ink);
    r
}

/// `.cm-textfield`: 70 % font, a silver border, white (or the panel's colour when dark).
fn cm_field(
    ui: &mut Ui,
    p: &Palette,
    text: &mut String,
    hint: &str,
    size: f32,
    width: f32,
) -> egui::Response {
    let font = FontId::proportional(size * 0.7);
    let fill = if p.dark { p.surface_2 } else { Color32::WHITE };
    let border = if p.dark {
        Color32::from_rgb(0x55, 0x55, 0x55)
    } else {
        Color32::from_rgb(0xc0, 0xc0, 0xc0)
    };
    let out = egui::TextEdit::singleline(text)
        .font(font)
        .hint_text(hint)
        .text_color(p.ink)
        .desired_width(width)
        .frame(
            egui::Frame::NONE
                .fill(fill)
                .stroke(Stroke::new(1.0, border))
                .inner_margin(egui::Margin::symmetric(
                    (size * 0.7 * 0.5) as i8,
                    (size * 0.7 * 0.2) as i8,
                )),
        )
        .show(ui);
    let r = out.response.response;
    ui.ctx().accesskit_node_builder(r.id, |n| n.set_label(hint));
    r
}

fn cm_check(ui: &mut Ui, p: &Palette, value: &mut bool, label: &str, size: f32) -> bool {
    let font = FontId::proportional(size * 0.8);
    let g = ui.painter().layout_no_wrap(label.into(), font, p.ink);
    let (rect, r) = ui.allocate_exact_size(
        vec2(13.0 + 3.0 + g.size().x, g.size().y.max(13.0)),
        Sense::click(),
    );
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, *value, label));
    let bx = Rect::from_min_size(pos2(rect.left(), rect.center().y - 6.5), Vec2::splat(13.0));
    if *value {
        ui.painter()
            .rect_filled(bx, CornerRadius::same(2), p.accent);
        crate::icons::paint(
            ui.painter(),
            bx.shrink(2.0),
            crate::icons::CHECK,
            p.accent_ink,
        );
    } else {
        ui.painter().rect(
            bx,
            CornerRadius::same(2),
            p.surface,
            Stroke::new(1.0, p.faint),
            StrokeKind::Inside,
        );
    }
    ui.painter().galley(
        pos2(bx.right() + 3.0, rect.center().y - g.size().y / 2.0),
        g,
        p.ink,
    );
    if r.clicked() {
        *value = !*value;
        return true;
    }
    false
}

/// Draws the panel at the bottom of `area`; returns its height.
pub fn panel(ui: &mut Ui, p: &Palette, ed: &mut Editor, area: Rect, id: egui::Id) -> f32 {
    let size = 13.0;
    let goto = ed.search.as_ref().is_some_and(|s| s.goto.is_some());
    let h = if goto { 34.0 } else { 64.0 };
    let rect = Rect::from_min_max(pos2(area.left(), area.bottom() - h), area.max);
    ui.painter().rect_filled(rect, 0, p.surface_2);
    ui.painter()
        .hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, p.border));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                pos2(rect.left() + 6.0, rect.top() + 5.0),
                pos2(
                    (rect.right() - 22.0).max(rect.left() + 20.0),
                    rect.bottom() - 4.0,
                ),
            ))
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    let ui = &mut child;
    ui.spacing_mut().item_spacing = vec2(0.6 * size * 0.7, 5.0);
    let lines = ed.doc.line_count();
    let current_line = ed.cursor_line();
    let mut act: Option<&str> = None;
    let mut panel_focused = false;
    {
        let s = ed.search.as_mut().unwrap();
        if let Some(target) = s.goto.as_mut() {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Go to line:")
                        .size(size * 0.8)
                        .color(p.ink),
                );
                let r = cm_field(ui, p, target, "", size, 80.0);
                if r.changed() {
                    s.goto_invalid = false;
                }
                if s.focus_query {
                    r.request_focus();
                    s.focus_query = false;
                }
                if r.has_focus() || r.lost_focus() {
                    panel_focused = true;
                }
                if (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    | cm_button(ui, p, "go", size).clicked()
                {
                    act = Some("goto");
                }
                if s.goto_invalid {
                    ui.label(
                        egui::RichText::new("Enter a line number, line:col, +n, -n, or n%")
                            .size(size * 0.8)
                            .color(p.error),
                    );
                }
            });
        } else {
            s.refresh(&ed.doc);
            ui.horizontal(|ui| {
                let r = cm_field(ui, p, &mut s.query, "Find", size, 140.0);
                if s.focus_query {
                    r.request_focus();
                    s.focus_query = false;
                }
                if r.has_focus() || r.lost_focus() {
                    panel_focused = true;
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    act = Some(if ui.input(|i| i.modifiers.shift) {
                        "prev"
                    } else {
                        "next"
                    });
                    r.request_focus();
                }
                if cm_button(ui, p, "next", size).clicked() {
                    act = Some("next");
                }
                if cm_button(ui, p, "previous", size).clicked() {
                    act = Some("prev");
                }
                if cm_button(ui, p, "all", size).clicked() {
                    act = Some("all");
                }
                cm_check(ui, p, &mut s.case_sensitive, "match case", size);
                cm_check(ui, p, &mut s.regexp, "regexp", size);
                cm_check(ui, p, &mut s.whole_word, "by word", size);
                if s.invalid {
                    ui.label(
                        egui::RichText::new("invalid pattern")
                            .size(size * 0.8)
                            .color(p.error),
                    );
                } else if !s.query.is_empty() {
                    let count = if s.matches.is_empty() {
                        "No matches".to_owned()
                    } else if let Some(cur) = s.current
                        && let Some(idx) = s.matches.iter().position(|m| *m == cur)
                    {
                        format!("{} of {}", idx + 1, s.matches.len())
                    } else {
                        let n = s.matches.len();
                        format!("{n} match{}", if n == 1 { "" } else { "es" })
                    };
                    ui.label(egui::RichText::new(count).size(size * 0.8).color(p.muted));
                }
            });
            ui.horizontal(|ui| {
                let r = cm_field(ui, p, &mut s.replace, "Replace", size, 140.0);
                if r.has_focus() || r.lost_focus() {
                    panel_focused = true;
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    act = Some("replace");
                    r.request_focus();
                }
                if cm_button(ui, p, "replace", size).clicked() {
                    act = Some("replace");
                }
                if cm_button(ui, p, "replace all", size).clicked() {
                    act = Some("replace-all");
                }
            });
            // Handle Find/Find-next/Find-prev shortcuts while focus is in the search inputs.
            if panel_focused && act.is_none() {
                if crate::shortcuts::consume(ui.ctx(), "find") {
                    s.focus_query = true;
                } else if crate::shortcuts::consume(ui.ctx(), "find-next")
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F3))
                {
                    act = Some("next");
                } else if crate::shortcuts::consume(ui.ctx(), "find-prev")
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F3))
                {
                    act = Some("prev");
                }
            }
        }
    }
    // The close button, top right.
    let close = Rect::from_min_size(
        pos2(rect.right() - 4.0 - 14.0, rect.top() + 3.0),
        vec2(14.0, 16.0),
    );
    let cr = ui.interact(close, id.with("search-close"), Sense::click());
    cr.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "close"));
    ui.painter().text(
        close.center(),
        egui::Align2::CENTER_CENTER,
        "×",
        FontId::proportional(size * 1.1),
        p.ink,
    );
    let esc_here = (panel_focused || ui.memory(|m| m.has_focus(id)))
        && ui.input(|i| i.key_pressed(egui::Key::Escape));
    if cr.clicked() || esc_here {
        ed.search = None;
        ui.memory_mut(|m| m.request_focus(id));
        return h;
    }
    match act {
        Some("next") => find_next(ed, true),
        Some("prev") => find_next(ed, false),
        Some("all") => select_all_matches(ed),
        Some("replace") => replace_next(ed),
        Some("replace-all") => replace_all(ed),
        Some("goto") => {
            let input = ed
                .search
                .as_ref()
                .and_then(|s| s.goto.clone())
                .unwrap_or_default();
            if let Some((line, col)) = parse_goto(&input, current_line, lines) {
                ed.goto_line(line);
                if let Some(c) = col {
                    let start = ed.doc.line_start(line - 1);
                    let len = ed.doc.line(line - 1).chars().count();
                    ed.doc.selection = Selection::cursor(start + (c.saturating_sub(1)).min(len));
                }
                ed.search = None;
                ui.memory_mut(|m| m.request_focus(id));
            } else if let Some(s) = ed.search.as_mut() {
                s.goto_invalid = true;
                s.focus_query = true;
            }
        }
        _ => {}
    }
    let _ = theme::R;
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_literal_case_regexp_and_whole_words() {
        let t = "Lemma lemma dilemma Grüße";
        assert_eq!(
            find_all(t, "lemma", false, false, false),
            vec![(0, 5), (6, 11), (14, 19)]
        );
        assert_eq!(
            find_all(t, "lemma", true, false, false),
            vec![(6, 11), (14, 19)]
        );
        assert_eq!(
            find_all(t, "lemma", false, false, true),
            vec![(0, 5), (6, 11)]
        );
        assert_eq!(find_all(t, "gr..e", false, true, false), vec![(20, 25)]);
        assert_eq!(
            find_all(t, "(", false, true, false),
            vec![],
            "a broken pattern finds nothing"
        );
        assert_eq!(find_all(t, "(", false, false, false), vec![]);
        // ^ and $ are per line, also with CRLF line ends.
        assert_eq!(
            find_all("a x\r\nb x\nc", r"x$", true, true, false),
            vec![(2, 3), (7, 8)]
        );
        assert_eq!(find_all("ab\nab", "^a", true, true, false).len(), 2);
    }

    #[test]
    fn regexp_replacements_expand_groups() {
        let mut ed = Editor::new("see \\ref{a} and \\ref{b}", true);
        let mut s = Search::open(None, "", true);
        assert!(s.regexp, "BUG-186: Search::open must wire regexp parameter");
        assert!(!Search::open(None, "", false).regexp);
        s.query = r"\\ref\{(\w+)\}".into();
        s.replace = r"\autoref{$1}".into();
        ed.search = Some(s);
        replace_all(&mut ed);
        assert_eq!(ed.doc.text(), "see \\autoref{a} and \\autoref{b}");
        let s = ed.search.as_mut().unwrap();
        s.query = "(".into();
        s.refresh(&ed.doc);
        assert!(s.invalid);
    }

    #[test]
    fn goto_reads_lines_columns_offsets_and_percentages() {
        assert_eq!(parse_goto("12", 1, 100), Some((12, None)));
        assert_eq!(parse_goto("12:4", 1, 100), Some((12, Some(4))));
        assert_eq!(parse_goto("+3", 10, 100), Some((13, None)));
        assert_eq!(parse_goto("-30", 10, 100), Some((1, None)));
        assert_eq!(parse_goto("50%", 1, 200), Some((100, None)));
        assert_eq!(parse_goto("999", 1, 100), Some((100, None)));
        assert_eq!(parse_goto("x", 1, 100), None);
    }

    #[test]
    fn goto_saturates_relative_overflow_and_validates_percentages() {
        // BUG-015: huge relative offsets must saturate rather than overflow/wrap.
        let max = format!("+{}", usize::MAX);
        assert_eq!(parse_goto(&max, 10, 100), Some((100, None)));
        assert_eq!(parse_goto("+1", usize::MAX, 100), Some((100, None)));
        assert_eq!(
            parse_goto(&format!("{max}:5"), 10, 100),
            Some((100, Some(5)))
        );
        assert_eq!(
            parse_goto(&format!("-{}", usize::MAX), 10, 100),
            Some((1, None))
        );

        // Percentages: non-finite or negative are rejected; >100% and 0% clamp to 1..=lines.
        assert_eq!(parse_goto("200%", 1, 100), Some((100, None)));
        assert_eq!(parse_goto("0%", 1, 100), Some((1, None)));
        assert_eq!(parse_goto("1e308%", 1, 1000), Some((1000, None)));
        assert_eq!(parse_goto("inf%", 1, 100), None);
        assert_eq!(parse_goto("-inf%", 1, 100), None);
        assert_eq!(parse_goto("NaN%", 1, 100), None);
        assert_eq!(parse_goto("-10%", 1, 100), None);

        // Zero-line guard prevents clamp(1, 0) panic.
        assert_eq!(parse_goto("1", 1, 0), None);
        assert_eq!(parse_goto("50%", 1, 0), None);
    }

    #[test]
    fn next_wraps_and_replace_all_replaces() {
        let mut ed = Editor::new("a b a b a", false);
        ed.search = Some(Search::open(None, "", false));
        ed.search.as_mut().unwrap().query = "a".into();
        // From a cursor at 0 the match at 0 comes first, as in CodeMirror.
        find_next(&mut ed, true);
        assert_eq!(ed.doc.selection.main(), Range::new(0, 1));
        find_next(&mut ed, true);
        assert_eq!(ed.doc.selection.main(), Range::new(4, 5));
        find_next(&mut ed, true);
        find_next(&mut ed, true);
        assert_eq!(ed.doc.selection.main(), Range::new(0, 1), "wrapped around");
        find_next(&mut ed, false);
        assert_eq!(
            ed.doc.selection.main(),
            Range::new(8, 9),
            "backwards wraps too"
        );
        ed.search.as_mut().unwrap().replace = "xy".into();
        replace_all(&mut ed);
        assert_eq!(ed.doc.text(), "xy b xy b xy");
    }

    #[test]
    fn multiline_regex_matches_overlap_every_spanned_line() {
        // BUG-039: multi-line regex matches must be returned by matches_between on every line they cross.
        let doc = Doc::new("foo\n\nbar\nbaz");
        let mut s = Search::open(None, "", true);
        s.query = r"foo\n\nbar".into();
        s.refresh(&doc);
        assert_eq!(s.matches, vec![(0, 8)]);
        // Line 0: "foo" (0..3)
        assert_eq!(s.matches_between(0, 3).collect::<Vec<_>>(), vec![(0, 8)]);
        // Line 1: "" (4..4)
        assert_eq!(s.matches_between(4, 4).collect::<Vec<_>>(), vec![(0, 8)]);
        // Line 2: "bar" (5..8)
        assert_eq!(s.matches_between(5, 8).collect::<Vec<_>>(), vec![(0, 8)]);
        // Line 3: "baz" (9..12) — does not overlap
        assert!(s.matches_between(9, 12).collect::<Vec<_>>().is_empty());
    }

    #[test]
    fn a_query_keystroke_reuses_the_document_copy_and_the_compiled_regex() {
        // E-03: typing in Find must not re-copy the whole document.
        let doc = Doc::new(&"some text to search\n".repeat(2000));
        let mut s = Search::open(None, "", false);
        s.query = "text".into();
        s.refresh(&doc);
        assert_eq!(s.matches.len(), 2000);
        let before = s.doc_text.as_ref().unwrap().1.as_ptr();
        s.query = "text t".into();
        s.refresh(&doc);
        let after = s.doc_text.as_ref().unwrap().1.as_ptr();
        assert_eq!(before, after, "a query keystroke must keep the text copy");
        assert_eq!(s.matches.len(), 2000);
        assert_eq!(s.compiled.as_ref().unwrap().0, "text t", "compiled once");
    }

    #[test]
    fn typing_in_find_over_a_large_file_stays_quick() {
        // E-29: a non-ignored latency guard with a generous bound, so a regression to
        // copy-and-compile per keystroke shows up in CI rather than only on a user's laptop.
        let text: String = (0..20_000)
            .map(|i| format!("Line {i}: the quick brown fox jumps over the lazy dog. \\alpha\n"))
            .collect();
        let doc = Doc::new(&text);
        let mut s = Search::open(None, "", false);
        let t = std::time::Instant::now();
        for q in ["q", "qu", "qui", "quic", "quick", "quick b", "quick br"] {
            s.query = q.into();
            s.refresh(&doc);
        }
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert!(!s.matches.is_empty());
        assert!(ms < 5000.0, "seven Find keystrokes took {ms:.0} ms");
    }
}
