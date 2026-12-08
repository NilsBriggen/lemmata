//! Input handling: keyboard and IME events, movement, deletion and snippet acceptance.

use super::layout::*;
use super::*;

/// Moves the dragged end of the selection.
pub(super) fn drag_to(ed: &mut Editor, geo: &mut Geo, ui: &Ui, at: usize, line: usize, x: f32) {
    let Some(d) = &ed.drag else { return };
    let mut ranges = d.keep.clone();
    match (d.rect, d.unit) {
        (Some((l0, x0)), _) => {
            // One range per line between the press and here, from x0 to x.
            let (a, b) = (l0.min(line), l0.max(line));
            // Folded lines can't be seen, so they aren't selected.
            for n in (a..=b).filter(|&n| !geo.hidden.get(n).copied().unwrap_or(false)) {
                let from = geo.at(ui, &ed.doc, n, 0, x0.min(x));
                let to = geo.at(ui, &ed.doc, n, 0, x0.max(x));
                ranges.push(if x < x0 {
                    Range::new(to, from)
                } else {
                    Range::new(from, to)
                });
            }
        }
        (None, DragUnit::Char) => ranges.push(Range::new(d.origin, at)),
        (None, DragUnit::Word) => {
            let (a0, b0) = cmd::word_at(&ed.doc, d.origin);
            let (a1, b1) = cmd::word_at(&ed.doc, at);
            ranges.push(if at < d.origin {
                Range::new(b0, a1)
            } else {
                Range::new(a0, b1.max(b0))
            });
        }
        (None, DragUnit::Line) => {
            let span = |p: usize| {
                let n = ed.doc.line_of(p);
                let end = if n + 1 < ed.doc.line_count() {
                    ed.doc.line_start(n + 1)
                } else {
                    ed.doc.len()
                };
                (ed.doc.line_start(n), end)
            };
            let (a0, b0) = span(d.origin);
            let (a1, b1) = span(at);
            ranges.push(if at < d.origin {
                Range::new(b0, a1)
            } else {
                Range::new(a0, b1)
            });
        }
    }
    let main = ranges.len() - 1;
    ed.doc.selection = Selection::normalized(ranges, main);
}

/// CodeMirror's Mod: Ctrl, or ⌘ on a Mac.
pub(super) fn cmd_key(m: &Modifiers) -> bool {
    if MAC { m.mac_cmd } else { m.ctrl }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeleteScope {
    Char,
    Word,
    Line,
}

/// Resolves the deletion unit for `Backspace`/`Delete` (`BUG-191`):
/// - macOS: `Cmd` deletes to line start/end, `Option` (`Alt`) deletes one word/group.
/// - Non-macOS: `Ctrl` deletes one word/group.
pub(super) fn delete_scope(mac: bool, m: Modifiers) -> DeleteScope {
    if mac {
        if m.mac_cmd {
            DeleteScope::Line
        } else if m.alt {
            DeleteScope::Word
        } else {
            DeleteScope::Char
        }
    } else if m.ctrl {
        DeleteScope::Word
    } else {
        DeleteScope::Char
    }
}

pub(super) fn apply_delete(
    doc: &mut Doc,
    forward: bool,
    mac: bool,
    m: Modifiers,
    indent: Indent,
    auto_close_pairs: bool,
) {
    match (forward, delete_scope(mac, m)) {
        (false, DeleteScope::Line) => cmd::delete_to_line_start(doc),
        (true, DeleteScope::Line) => cmd::delete_to_line_end(doc),
        (false, DeleteScope::Word) => cmd::delete_group_backward(doc),
        (true, DeleteScope::Word) => cmd::delete_group_forward(doc),
        (false, DeleteScope::Char) => cmd::delete_char_backward(doc, indent, auto_close_pairs),
        (true, DeleteScope::Char) => cmd::delete_char_forward(doc),
    }
}

/// The pipeline a typed character runs: auto-close, insert, indent, completion trigger. Shared
/// by `Event::Text` and IME commits so composed text behaves like typed text (`E-20`).
pub(super) fn insert_typed_text(ed: &mut Editor, style: &Style, t: &str) {
    let mut chars = t.chars();
    if let (Some(ch), None) = (chars.next(), chars.next())
        && style.auto_close
        && ed.tex
        && cmd::close_brackets_input(&mut ed.doc, ch)
    {
    } else {
        cmd::insert_text(&mut ed.doc, t);
    }
    ed.goal_x = None;
    ed.reveal = true;
    if ed.tex {
        cmd::indent_on_input(&mut ed.doc, style.indent);
    }
    if ed.tex && style.autocomplete {
        ed.complete_wanted = Some(ed.complete_wanted.unwrap_or(false));
    }
}

/// One input event; true when it did something.
pub(super) fn handle_event(
    ui: &Ui,
    ed: &mut Editor,
    style: &Style,
    e: &Event,
    geo: &mut Geo,
    page: usize,
    out: &mut Output,
) -> bool {
    let indent = style.indent;
    match e {
        Event::Text(t) => {
            if ed.preedit.is_some() {
                return false;
            }
            insert_typed_text(ed, style, t);
            true
        }
        Event::PasteImage(img) if ed.tex => {
            out.pasted_image = Some(img.clone());
            false
        }
        Event::Paste(t)
            if ed.doc.selection.ranges.len() == 1
                && ed.doc.selection.main().is_empty()
                && ed.linewise_clip.as_deref() == Some(t.replace("\r\n", "\n").as_str()) =>
        {
            cmd::paste_lines_above(&mut ed.doc, t);
            ed.reveal = true;
            true
        }
        Event::Paste(t) => {
            // Cells copied from a spreadsheet become a booktabs table outside tabular envs, or
            // bare rows inside an existing tabular-family env (`WR-5`); a toast can revert to plain text.
            let from = ed.doc.selection.main().from();
            match (ed.tex && ed.doc.selection.ranges.len() == 1)
                .then(|| crate::writing::table::tsv_for_context(&ed.doc, from, t))
                .flatten()
            {
                Some((raw_table, needs_booktabs)) => {
                    let table: String = if needs_booktabs {
                        let unit = indent.unit();
                        raw_table
                            .split('\n')
                            .map(|l| {
                                let n = l.chars().take_while(|c| *c == ' ').count() / 2;
                                format!("{}{}", unit.repeat(n), &l[n * 2..])
                            })
                            .collect::<Vec<_>>()
                            .join(ed.doc.eol)
                    } else {
                        let line_n = ed.doc.line_of(from);
                        let line_start = ed.doc.line_start(line_n);
                        let before = ed.doc.slice(line_start, from);
                        let lead: String = before
                            .chars()
                            .take_while(|c| *c == ' ' || *c == '\t')
                            .collect();
                        raw_table
                            .split('\n')
                            .enumerate()
                            .map(|(idx, l)| {
                                if idx == 0 {
                                    l.to_owned()
                                } else {
                                    format!("{lead}{l}")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(ed.doc.eol)
                    };
                    // Use `cmd::paste` (`EditKind::Other`) so Ctrl+Z undoes just the table paste.
                    cmd::paste(&mut ed.doc, &table);
                    if needs_booktabs {
                        out.needs_package = Some("booktabs".into());
                    }
                    out.pasted_table = Some((from, table, t.clone()));
                }
                None => cmd::paste(&mut ed.doc, t),
            }
            ed.reveal = true;
            true
        }
        Event::Copy | Event::Cut => {
            let cut = matches!(e, Event::Cut);
            // An empty selection copies (or cuts) its whole line, as CodeMirror does.
            let lines = ed.doc.selection.ranges.iter().all(|r| r.is_empty());
            let text = if lines {
                ed.doc
                    .selection
                    .ranges
                    .iter()
                    .map(|r| ed.doc.line(ed.doc.line_of(r.head)) + "\n")
                    .collect::<String>()
            } else {
                ed.doc
                    .selection
                    .ranges
                    .iter()
                    .filter(|r| !r.is_empty())
                    .map(|r| ed.doc.slice(r.from(), r.to()))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            ed.linewise_clip = lines.then(|| text.clone());
            ui.ctx().copy_text(text);
            if cut {
                if lines {
                    cmd::delete_line(&mut ed.doc);
                } else {
                    // Only what was copied: an empty cursor among the selections cuts nothing.
                    let (c, sel) = ed.doc.change_by_range(|_, r| {
                        (
                            vec![crate::editor::buffer::Change::delete(r.from(), r.to())],
                            crate::editor::buffer::Range::cursor(r.from()),
                        )
                    });
                    ed.doc
                        .apply(c, sel, crate::editor::buffer::EditKind::Delete);
                }
                ed.reveal = true;
            }
            true
        }
        Event::Ime(ime) => {
            match ime {
                egui::ImeEvent::Preedit { text, .. } => {
                    ed.preedit = (!text.is_empty()).then(|| text.clone())
                }
                egui::ImeEvent::Commit(text) => {
                    ed.preedit = None;
                    if !text.is_empty() {
                        insert_typed_text(ed, style, text);
                    }
                }
                egui::ImeEvent::DeleteSurrounding {
                    before_chars,
                    after_chars,
                } => {
                    let (b, a) = (*before_chars, *after_chars);
                    let (c, s) = ed.doc.change_by_range(|d, r| {
                        let from = r.head.saturating_sub(b);
                        let to = (r.head + a).min(d.len());
                        (
                            vec![crate::editor::buffer::Change::delete(from, to)],
                            Range::cursor(from),
                        )
                    });
                    ed.doc.apply(c, s, crate::editor::buffer::EditKind::Delete);
                }
                #[allow(deprecated)]
                egui::ImeEvent::Enabled | egui::ImeEvent::Disabled => ed.preedit = None,
            }
            true
        }
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => key_press(
            ui, ed, style, *key, *modifiers, geo, page, out, indent, None,
        ),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn key_press(
    ui: &Ui,
    ed: &mut Editor,
    style: &Style,
    key: Key,
    m: Modifiers,
    geo: &mut Geo,
    page: usize,
    out: &mut Output,
    indent: Indent,
    queued: Option<&str>,
) -> bool {
    let shift = m.shift;
    let modk = cmd_key(&m);
    let on = |id: &str| queued.map_or_else(|| shortcuts::pressed(id, m, key), |q| q == id);
    // The list is worked out after the frame's events; one computed before an edit earlier in
    // this frame holds positions of the old text, so it goes (and the key does its own work).
    if ed
        .completion
        .as_ref()
        .is_some_and(|c| c.key.0 != ed.doc.version)
    {
        ed.completion = None;
    }
    // completionKeymap: the open list takes plain arrows/Page keys, Enter, Tab and Escape.
    // Shift+Arrow / Shift+Enter remain free for text selection / plain newline (`BUG-122`), and
    // plain Tab accepts an open completion ahead of active snippet stops (`ED-2`).
    if let Some(c) = &mut ed.completion
        && !modk
        && !m.alt
        && !shift
    {
        match key {
            Key::ArrowDown => {
                return {
                    c.step(1);
                    true
                };
            }
            Key::ArrowUp => {
                return {
                    c.step(-1);
                    true
                };
            }
            Key::PageDown => {
                return {
                    c.step(6);
                    true
                };
            }
            Key::PageUp => {
                return {
                    c.step(-6);
                    true
                };
            }
            Key::Enter | Key::Tab => {
                let i = c.selected;
                accept(ed, i, style.indent, style.env_sync, out);
                return true;
            }
            Key::Escape => {
                ed.completion = None;
                ed.awaiting_server = None;
                return true;
            }
            _ => {}
        }
    }
    if ed.tex && m.ctrl && !m.alt && !shift && key == Key::Space {
        ed.complete_wanted = Some(true);
        return true;
    }
    // Smart Enter for TeX (`ED-7`, bypassed by Shift+Enter):
    // 1. close unclosed `\begin{X}`, 2. close standalone `\[`, 3. opt-in `\item` continuation
    //    (ahead of `{|}` so empty `\bibitem{|}` clears instead of expanding), 4. expand `{|}` / `\[|\]`.
    if ed.tex && key == Key::Enter && !modk && !m.alt && !shift {
        let handled = (style.env_sync && envs::close_environment(&mut ed.doc, style.indent))
            || (style.env_sync && cmd::close_display_math(&mut ed.doc, style.indent))
            || (style.auto_item && cmd::continue_list_item(&mut ed.doc, style.indent))
            || cmd::expand_pair_enter(&mut ed.doc, style.indent);
        if handled {
            return reveal(ed);
        }
    }
    let d = &mut ed.doc;
    let keep_goal = matches!(
        key,
        Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown
    ) && !m.alt;
    if !keep_goal {
        ed.goal_x = None;
    }
    // The formatting keys of TeX files come first (editor/shortcuts.ts formattingKeymap).
    if ed.tex {
        if on("bold") {
            cmd::toggle_wrap(d, "textbf");
            return reveal(ed);
        }
        if on("italic") {
            cmd::toggle_wrap(d, "textit");
            return reveal(ed);
        }
        if on("heading-down") && cmd::shift_heading(d, 1) {
            return reveal(ed);
        }
        if on("heading-up") && cmd::shift_heading(d, -1) {
            return reveal(ed);
        }
        if on("wrap-env") {
            out.wrap_environment = true;
            return true;
        }
        if on("next-problem") {
            out.next_problem = Some(1);
            return true;
        }
        if on("prev-problem") {
            out.next_problem = Some(-1);
            return true;
        }
    }
    if on("reindent") {
        cmd::reindent_lines(&mut ed.doc, indent);
        return reveal(ed);
    }
    for (id, forward) in [("next-todo", true), ("prev-todo", false)] {
        if on(id) {
            ed.next_todo(forward);
            return true;
        }
    }
    for (id, forward) in [("next-comment", true), ("prev-comment", false)] {
        if on(id) {
            ed.next_comment(forward);
            return true;
        }
    }
    if on("comment") {
        cmd::toggle_comment(d);
        return reveal(ed);
    }
    if on("sync") {
        let h = d.selection.main().head;
        let n = d.line_of(h);
        out.sync = Some((n + 1, h - d.line_start(n)));
        return true;
    }
    // The search keys (searchKeymap).
    if on("find") {
        ed.search = Some(Search::open(ed.search.take(), &ed.selected_text(), false));
        return true;
    }
    if on("goto-line") {
        ed.search = Some(Search::goto_line(ed.search.take()));
        return true;
    }
    if on("find-next") {
        search::find_next(ed, true);
        return true;
    }
    if on("find-prev") {
        search::find_next(ed, false);
        return true;
    }
    if on("select-all-matches") {
        search::select_all_matches(ed);
        return true;
    }
    if on("select-next") {
        cmd::select_next_occurrence(d);
        return reveal(ed);
    }
    // Go to definition / find references (texlab when ready, offline fallback in Workspace).
    let is_bib = ed.path.to_ascii_lowercase().ends_with(".bib");
    if (ed.tex || is_bib) && (on("definition") || on("references")) {
        let h = ed.doc.selection.main().head;
        let n = ed.doc.line_of(h);
        out.server_goto = Some((n, h - ed.doc.line_start(n), on("references")));
        return true;
    }
    // foldKeymap: fold or unfold at the cursor, and everything.
    if ed.tex && style.folding {
        if on("fold") {
            fold_at_cursor(ed);
            return reveal(ed);
        }
        if on("unfold") {
            let n = ed.doc.line_of(ed.doc.selection.main().head);
            if ed.folds.unfold_line(&ed.doc, n) {
                ed.folds_gen += 1;
            }
            return true;
        }
        if on("fold-all") {
            ed.folds.fold_all(&ed.doc);
            // Nested folds inside an outer one stay folded; the cursor's own block opens.
            let h = ed.doc.selection.main().head;
            ed.folds.reveal(h);
            ed.folds_gen += 1;
            return true;
        }
        if on("unfold-all") {
            ed.folds.0.clear();
            ed.folds_gen += 1;
            return true;
        }
    }
    let d = &mut ed.doc;
    // History.
    if on("undo") {
        d.undo();
        return reveal(ed);
    }
    if on("redo") {
        d.redo();
        return reveal(ed);
    }
    match key {
        Key::ArrowLeft | Key::ArrowRight => {
            let right = key == Key::ArrowRight;
            if MAC && m.mac_cmd {
                vertical_boundary(ed, geo, ui, right, shift);
            } else if (modk && !MAC) || (MAC && m.alt) || (!MAC && m.alt) {
                if right {
                    cmd::group_right(&mut ed.doc, shift)
                } else {
                    cmd::group_left(&mut ed.doc, shift)
                }
            } else if right {
                cmd::char_right(&mut ed.doc, shift);
            } else {
                cmd::char_left(&mut ed.doc, shift);
            }
            skip_folds(ed, right);
            reveal(ed)
        }
        Key::ArrowUp | Key::ArrowDown => {
            let down = key == Key::ArrowDown;
            if m.alt && modk {
                add_cursor_vertical(ed, geo, ui, down);
            } else if m.alt && shift {
                cmd::copy_lines(&mut ed.doc, down);
            } else if m.alt {
                cmd::move_lines(&mut ed.doc, down);
            } else if MAC && m.mac_cmd {
                if down {
                    cmd::doc_end(&mut ed.doc, shift)
                } else {
                    cmd::doc_start(&mut ed.doc, shift)
                }
            } else {
                move_vertical(ed, geo, ui, down, shift, 1);
            }
            reveal(ed)
        }
        Key::PageUp | Key::PageDown => {
            move_vertical(ed, geo, ui, key == Key::PageDown, shift, page);
            reveal(ed)
        }
        Key::Home if modk => {
            cmd::doc_start(&mut ed.doc, shift);
            reveal(ed)
        }
        Key::End if modk => {
            cmd::doc_end(&mut ed.doc, shift);
            reveal(ed)
        }
        Key::Home | Key::End => {
            vertical_boundary(ed, geo, ui, key == Key::End, shift);
            reveal(ed)
        }
        Key::Enter if !modk && !m.alt => {
            cmd::insert_newline_and_indent(&mut ed.doc, indent);
            reveal(ed)
        }
        Key::Backspace => {
            apply_delete(
                &mut ed.doc,
                false,
                MAC,
                m,
                indent,
                style.auto_close && ed.tex,
            );
            reveal(ed)
        }
        Key::Delete => {
            apply_delete(&mut ed.doc, true, MAC, m, indent, false);
            reveal(ed)
        }
        Key::A if modk && !shift && !m.alt => {
            cmd::select_all(&mut ed.doc);
            true
        }
        Key::Escape if ed.hover.is_some() => {
            ed.hover = None;
            true
        }
        Key::Escape if ed.snippet.is_some() => {
            ed.end_snippet();
            true
        }
        Key::Escape if ed.math_shown.is_some() => {
            ed.math_hidden = ed.math_shown.take();
            true
        }
        Key::Escape => {
            if ed.search.is_some() {
                ed.search = None;
            } else {
                cmd::simplify_selection(&mut ed.doc);
            }
            true
        }
        _ if on("select-line") => {
            cmd::select_line(&mut ed.doc);
            true
        }
        _ if on("delete-line") => {
            cmd::delete_line(&mut ed.doc);
            reveal(ed)
        }
        Key::Backslash if modk && shift => {
            cmd::cursor_matching_bracket(&mut ed.doc, false);
            reveal(ed)
        }
        Key::OpenBracket | Key::CloseBracket if modk && !shift => {
            // Outside TeX files (where they change heading levels): indentation.
            if key == Key::CloseBracket {
                cmd::indent_more(&mut ed.doc, indent)
            } else {
                cmd::indent_less(&mut ed.doc, indent)
            }
            reveal(ed)
        }
        Key::Tab if !modk && !m.alt && ed.snippet.is_some() => {
            // nextSnippetField / prevSnippetField: keep the snippet active on the last field so
            // Shift-Tab can step back; pressing Tab past the last field jumps to the exit stop (`ED-5`).
            let s = ed.snippet.as_mut().unwrap();
            if !shift && s.current + 1 >= s.fields.len() {
                let mut now = s.clone();
                now.map(&ed.doc.journal);
                let end = now.exit.unwrap_or_else(|| {
                    now.fields[s.current]
                        .first()
                        .map(|&(_, b)| b)
                        .unwrap_or_else(|| ed.doc.selection.main().to())
                });
                ed.snippet = None;
                ed.doc.selection = Selection::cursor(end.min(ed.doc.len()));
                ed.doc.break_group();
                return reveal(ed);
            }
            let next = if shift {
                s.current.checked_sub(1)
            } else {
                Some(s.current + 1)
            };
            if let Some(k) = next.filter(|k| *k < s.fields.len()) {
                s.current = k;
                // Edits earlier in this frame aren't in the fields yet (they are mapped once per
                // frame): a copy brought up to date picks the field.
                let mut now = s.clone();
                now.map(&ed.doc.journal);
                ed.doc.selection = now.select(k);
                ed.doc.break_group();
            }
            reveal(ed)
        }
        Key::Tab if !modk && !m.alt => {
            // indentWithTab: Tab indents the lines, Shift-Tab outdents them.
            if shift {
                cmd::indent_less(&mut ed.doc, indent)
            } else {
                cmd::indent_more(&mut ed.doc, indent)
            }
            reveal(ed)
        }
        _ => false,
    }
}

/// Ctrl-Shift-[: folds the innermost block that contains the cursor's line.
pub(super) fn fold_at_cursor(ed: &mut Editor) {
    let n = ed.doc.line_of(ed.doc.selection.main().head);
    for k in (0..=n).rev() {
        if ed.folds.starting(&ed.doc, k).is_some() {
            continue;
        }
        if let Some((_, last)) = fold::fold_lines(&ed.doc, k)
            && (k == n || last >= n)
        {
            ed.toggle_fold(k);
            return;
        }
    }
}

/// Arrow keys step over a folded block instead of into it, like CodeMirror's atomic folds.
pub(super) fn skip_folds(ed: &mut Editor, forward: bool) {
    let folds = ed.folds.0.clone();
    if folds.is_empty() {
        return;
    }
    let ranges: Vec<Range> = ed
        .doc
        .selection
        .ranges
        .iter()
        .map(
            |r| match folds.iter().find(|f| r.head > f.0 && r.head <= f.1) {
                Some(f) => {
                    // Forward lands at the start of the line after the fold.
                    let head = if forward {
                        (f.1 + 1).min(ed.doc.len())
                    } else {
                        f.0
                    };
                    if r.is_empty() {
                        Range::cursor(head)
                    } else {
                        Range::new(r.anchor, head)
                    }
                }
                None => *r,
            },
        )
        .collect();
    ed.doc.selection = Selection::normalized(ranges, ed.doc.selection.main);
}

/// Leading command prefix (`\cmd` or `cmd`, optional `*`) of a snippet immediately followed by `{` or `[`.
pub(super) fn snippet_cmd_prefix(t: &str) -> Option<&str> {
    let lead_bs = usize::from(t.starts_with('\\'));
    let rest = &t[lead_bs..];
    let n = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
    if n == 0 {
        return None;
    }
    let star = usize::from(rest.as_bytes().get(n) == Some(&b'*'));
    let prefix_len = lead_bs + n + star;
    t[prefix_len..]
        .starts_with(['{', '['])
        .then_some(&t[..prefix_len])
}

/// Inserts completion `i` and closes the list (`\begin` opens the list of environments next).
pub(super) fn accept(ed: &mut Editor, i: usize, indent: Indent, env_sync: bool, out: &mut Output) {
    let Some(c) = ed.completion.take() else {
        return;
    };
    ed.awaiting_server = None;
    let Some((it, _)) = c.items.into_iter().nth(i) else {
        return;
    };
    let head = ed.doc.selection.main().head;
    let to = it.to.max(head).min(ed.doc.len());
    // ED-2: brace-aware insertion — when `{` or `[` already immediately follows `to`, strip the
    // snippet's duplicate opening delimiters and insert just the bare command name.
    let next_ch = (to < ed.doc.len())
        .then(|| ed.doc.slice(to, to + 1).chars().next())
        .flatten();
    let has_following_delim = matches!(next_ch, Some('{' | '['));
    let stripped_cmd: Option<&str> = if has_following_delim
        && matches!(it.kind, complete::Kind::Function | complete::Kind::Keyword)
    {
        match &it.apply {
            Apply::Snippet(t) | Apply::LspSnippet(t) => snippet_cmd_prefix(t),
            Apply::Begin if next_ch == Some('{') => Some("\\begin"),
            Apply::Begin | Apply::Text(_) => None,
        }
    } else {
        None
    };
    if let Some(insert) = stripped_cmd {
        let insert = insert.to_owned();
        let at = it.from + insert.chars().count();
        ed.doc.apply(
            crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change {
                from: it.from,
                to,
                insert,
            }]),
            Selection::cursor(at),
            crate::editor::buffer::EditKind::Other,
        );
    } else {
        match &it.apply {
            Apply::Snippet(t) => ed.apply_snippet(it.from, to, t, indent),
            Apply::LspSnippet(t) => ed.apply_lsp_snippet(it.from, to, t, indent),
            Apply::Text(t) => {
                // ED-2: preserve an active outer snippet when accepting plain text (e.g. a label
                // or citation key inside a snippet field).
                // ED-9: snapshot environment tokens before the edit so paired `\end{...}` syncs
                // in the same undo step when renaming an environment via autocomplete.
                let sync_toks = (ed.tex
                    && env_sync
                    && envs::near_token(&ed.doc, ed.doc.line_of(it.from.min(ed.doc.len()))))
                .then(|| envs::tokens(&ed.doc));
                let env_preserved_close = it.kind == complete::Kind::Class
                    && !t.starts_with('\\')
                    && !t.ends_with('}')
                    && next_ch == Some('}');
                let change =
                    crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change {
                        from: it.from,
                        to,
                        insert: t.to_string(),
                    }]);
                // UTF-8 safe char offset (`ED-9`): advance past preserved `}` on ENV completions.
                let at = it.from + t.chars().count() + usize::from(env_preserved_close);
                ed.doc.apply(
                    change.clone(),
                    Selection::cursor(at),
                    crate::editor::buffer::EditKind::Other,
                );
                if let Some(toks) = sync_toks
                    && let Some(p) = envs::paired_edit(&toks, &change, &ed.doc)
                {
                    ed.doc.apply_merged(p);
                }
            }
            Apply::Begin => {
                let t = "\\begin{";
                ed.doc.apply(
                    crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change {
                        from: it.from,
                        to,
                        insert: t.into(),
                    }]),
                    Selection::cursor(it.from + t.chars().count()),
                    crate::editor::buffer::EditKind::Other,
                );
                ed.complete_wanted = Some(true);
            }
        }
    }
    ed.doc.break_group();
    ed.reveal = true;
    if it.pkg.is_some() {
        out.needs_package = it.pkg.as_deref().map(str::to_owned);
    }
}

/// A text edit without Ctrl/Alt (those are commands, not typing).
pub(super) fn cmd_is_plain(e: &Event) -> bool {
    match e {
        Event::Key { modifiers, .. } => !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd,
        _ => true,
    }
}

pub(super) fn reveal(ed: &mut Editor) -> bool {
    ed.reveal = true;
    true
}

/// Up/Down by visual rows, keeping the goal x across presses.
pub(super) fn move_vertical(
    ed: &mut Editor,
    geo: &mut Geo,
    ui: &Ui,
    down: bool,
    extend: bool,
    times: usize,
) {
    let mut goal = ed.goal_x;
    let ranges: Vec<Range> = ed
        .doc
        .selection
        .ranges
        .iter()
        .map(|r| {
            // Without Shift, a selection first collapses to its edge in the direction of travel.
            let mut head = if !extend && !r.is_empty() {
                if down { r.to() } else { r.from() }
            } else {
                r.head
            };
            let mut g = goal;
            for _ in 0..times {
                let (h, x) = geo.vertical(ui, &ed.doc, head, down, g);
                head = h;
                g = Some(x);
            }
            goal = g;
            if extend {
                Range::new(r.anchor, head)
            } else {
                Range::cursor(head)
            }
        })
        .collect();
    ed.goal_x = goal;
    ed.doc.selection = Selection::normalized(ranges, ed.doc.selection.main);
    ed.doc.break_group();
}

/// Home/End: to the start or end of each cursor's visual row, then of its line (Home: indentation first).
pub(super) fn vertical_boundary(
    ed: &mut Editor,
    geo: &mut Geo,
    ui: &Ui,
    forward: bool,
    extend: bool,
) {
    cmd::move_ranges(&mut ed.doc, extend, |d, r| {
        let (n, row, _) = geo.place(ui, d, r.head);
        let rows = geo.rows(ui, d, n);
        if rows > 1 {
            let target = if forward {
                geo.at(ui, d, n, row, 1e6)
            } else {
                geo.at(ui, d, n, row, -1e6)
            };
            if target != r.head && !(forward && row + 1 == rows) && !(!forward && row == 0) {
                return target;
            }
        }
        if forward {
            d.line_end(n)
        } else {
            let start = d.line_start(n);
            let text = d.line(n);
            let ws = text.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            let first = start + ws;
            if r.head == first { start } else { first }
        }
    });
}

/// Mod-Alt-Up/Down: another cursor a row above or below the main one.
pub(super) fn add_cursor_vertical(ed: &mut Editor, geo: &mut Geo, ui: &Ui, down: bool) {
    let main = ed.doc.selection.main();
    let (h, _) = geo.vertical(ui, &ed.doc, main.head, down, None);
    if h == main.head {
        return;
    }
    let mut ranges = ed.doc.selection.ranges.clone();
    ranges.push(Range::cursor(h));
    let n = ranges.len() - 1;
    ed.doc.selection = Selection::normalized(ranges, n);
}

/// Marks an edit made from outside (a toolbar button) as its own undo step and shows its cursor.
pub fn after_command(ed: &mut Editor) {
    ed.doc.break_group();
    ed.reveal = true;
}
