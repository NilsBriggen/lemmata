use crate::editor::commands::{self as cmd, Indent};
use crate::editor::view;
use crate::icons::{self, Icon};
use crate::shortcuts::{display, keys_of};
use crate::theme::{self, Palette};
use crate::widgets::{Button, Kind, Size};
use crate::workspace::{Menu, Workspace, tree};
use eframe::egui::{self, CornerRadius, FontId, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

// ── Formatting bar ─────────────────────────────────────────────────────────
/// What the edit bar asked for that needs more than the editor: "Go to PDF", "Comment".
pub fn edit_bar(ui: &mut Ui, p: &Palette, ws: &mut Workspace) -> (bool, bool, bool) {
    let mut sync = false;
    let mut cite = false;
    let mut comment = false;
    let rect = ui.max_rect();
    let edit_bar_r = if ws.focus_mode {
        CornerRadius {
            nw: theme::R_LG - 1,
            ne: theme::R_LG - 1,
            sw: 0,
            se: 0,
        }
    } else {
        CornerRadius::ZERO
    };
    ui.painter().rect_filled(rect, edit_bar_r, p.surface);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.border),
    );
    let disabled = !ws.tabs.active.as_deref().is_some_and(tree::is_tex);
    let has_editor = ws
        .tabs
        .active
        .as_deref()
        .is_some_and(|a| ws.tabs.editors.contains_key(a));
    let avail_w = rect.width() - 20.0;
    // Compact mode uses icons for Cite/Comment/Show in PDF so nothing clips in Split layout;
    // overflow mode moves secondary insert/list buttons into a `…` menu at narrow widths (< 490 px).
    let compact_labels = avail_w < 680.0;
    let overflow = avail_w < 490.0;
    let mut bar = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(10.0, 4.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    bar.spacing_mut().item_spacing.x = 2.0;
    let tip = |label: &str, id: &str| format!("{label} ({})", display(keys_of(id)));
    let ibtn = |ui: &mut Ui, icon: Icon, label: &str| {
        Button::icon(icon, label)
            .size(Size::Sm)
            .enabled(!disabled)
            .show_icon(ui, p)
    };
    let sep = |ui: &mut Ui| {
        let pad = if overflow { 3.0 } else { 5.0 };
        ui.add_space(pad);
        let (r, _) = ui.allocate_exact_size(vec2(1.0, 18.0), Sense::hover());
        ui.painter().rect_filled(r, 0, p.border);
        ui.add_space(pad);
    };
    #[allow(clippy::type_complexity)]
    let mut todo: Option<Box<dyn FnOnce(&mut Workspace)>> = None;
    let c = &mut bar;
    // Style picker ("Paragraph ▾" or current heading level; AccessKit label "Heading").
    let style_label = ws
        .tabs
        .active
        .as_deref()
        .and_then(|a| ws.tabs.editors.get(a))
        .map(|ed| {
            let line = ed.doc.line(ed.doc.line_of(ed.doc.selection.main().head));
            let trimmed = line.trim_start();
            for (cmd, name) in [
                ("\\chapter", "Chapter"),
                ("\\section", "Section"),
                ("\\subsection", "Subsection"),
                ("\\subsubsection", "Subsubsection"),
                ("\\paragraph", "Paragraph"),
            ] {
                if let Some(rest) = trimmed.strip_prefix(cmd)
                    && rest.trim_start_matches('*').starts_with(['[', '{'])
                {
                    return name;
                }
            }
            "Paragraph"
        })
        .unwrap_or("Paragraph");
    let show_style_text = avail_w >= 410.0;
    let style_g = show_style_text.then(|| {
        c.painter().layout_no_wrap(
            style_label.into(),
            FontId::new(12.0, theme::font::sans_500()),
            p.ink,
        )
    });
    let hw = match &style_g {
        Some(g) => 9.0 + g.size().x + 4.0 + 12.0 + 8.0,
        None => 9.0 + 16.0 + 2.0 + 12.0 + 9.0,
    };
    let (hrect, h) = c.allocate_exact_size(
        vec2(hw, 26.0),
        if disabled {
            Sense::hover()
        } else {
            Sense::click()
        },
    );
    h.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !disabled, "Heading"));
    if !disabled && (h.hovered() || matches!(ws.menu, Some(Menu::Heading(_)))) {
        c.painter()
            .rect_filled(hrect, CornerRadius::same(theme::R), p.surface_3);
    }
    let ink = if disabled {
        p.ink.gamma_multiply(0.5)
    } else {
        p.ink
    };
    if let Some(g) = style_g {
        let gw = g.size().x;
        c.painter().galley(
            pos2(hrect.left() + 9.0, hrect.center().y - g.size().y / 2.0),
            g,
            ink,
        );
        icons::paint(
            c.painter(),
            Rect::from_min_size(
                pos2(hrect.left() + 9.0 + gw + 4.0, hrect.center().y - 6.0),
                Vec2::splat(12.0),
            ),
            icons::CHEVRON_DOWN,
            if disabled { ink } else { p.muted },
        );
    } else {
        icons::paint(
            c.painter(),
            Rect::from_min_size(
                pos2(hrect.left() + 9.0, hrect.center().y - 8.0),
                Vec2::splat(16.0),
            ),
            icons::HEADING,
            ink,
        );
        icons::paint(
            c.painter(),
            Rect::from_min_size(
                pos2(hrect.left() + 27.0, hrect.center().y - 6.0),
                Vec2::splat(12.0),
            ),
            icons::CHEVRON_DOWN,
            ink,
        );
    }
    if h.on_hover_text("Heading / text style").clicked() {
        ws.menu = if matches!(ws.menu, Some(Menu::Heading(_))) {
            None
        } else {
            Some(Menu::Heading(hrect))
        };
    }
    sep(c);
    if ibtn(c, icons::BOLD, "Bold")
        .on_hover_text(tip("Bold", "bold"))
        .clicked()
    {
        todo = Some(Box::new(|ws| {
            with_editor(ws, |e, _| cmd::toggle_wrap(&mut e.doc, "textbf"))
        }));
    }
    if ibtn(c, icons::ITALIC, "Italic")
        .on_hover_text(tip("Italic", "italic"))
        .clicked()
    {
        todo = Some(Box::new(|ws| {
            with_editor(ws, |e, _| cmd::toggle_wrap(&mut e.doc, "textit"))
        }));
    }
    sep(c);
    if ibtn(c, icons::SIGMA, "Inline math ($…$)")
        .on_hover_text("Inline math ($…$)")
        .clicked()
    {
        todo = Some(Box::new(|ws| {
            with_editor(ws, |e, _| wrap_with(&mut e.doc, "$", "$"))
        }));
    }
    if ibtn(c, icons::PI, "Symbols")
        .on_hover_text(tip("Math & LaTeX symbols", "symbols"))
        .clicked()
    {
        todo = Some(Box::new(|ws| {
            ws.overlays.symbols = Some(Default::default())
        }));
    }
    if !overflow {
        if ibtn(c, icons::LINK, "Link")
            .on_hover_text("Insert link (\\href)")
            .clicked()
        {
            todo = Some(Box::new(move |ws| {
                with_editor(ws, |e, i| e.insert_template("\\href{${https://}}{${}}", i))
            }));
        }
        if ibtn(c, icons::IMAGE, "Figure")
            .on_hover_text("Insert figure")
            .clicked()
        {
            todo = Some(Box::new(|ws| ws.open_figure()));
        }
        if ibtn(c, icons::TABLE, "Table")
            .on_hover_text("Insert table")
            .clicked()
        {
            todo = Some(Box::new(|ws| ws.open_table()));
        }
        let code = ibtn(c, icons::CODE, "Code block");
        let at = code.rect;
        if code.on_hover_text("Code block").clicked() {
            todo = Some(Box::new(move |ws| {
                ws.menu = if matches!(ws.menu, Some(Menu::Code(_))) {
                    None
                } else {
                    Some(Menu::Code(at))
                };
            }));
        }
    }
    let cite_btn = if compact_labels {
        Button::icon(icons::BOOK_OPEN_TEXT, "Cite")
            .size(Size::Sm)
            .enabled(!disabled)
            .show_icon(c, p)
    } else {
        Button::new("Cite")
            .with_icon(icons::BOOK_OPEN_TEXT)
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .enabled(!disabled)
            .show(c, p)
    };
    if cite_btn
        .on_hover_text(tip("Insert a citation", "cite"))
        .clicked()
    {
        cite = true;
    }
    if !overflow {
        sep(c);
        for (icon, label, env) in [
            (icons::LIST, "Bulleted list", "itemize"),
            (icons::LIST_ORDERED, "Numbered list", "enumerate"),
        ] {
            if ibtn(c, icon, label).on_hover_text(label).clicked() {
                let t = format!("\\begin{{{env}}}\n\t\\item ${{}}\n\\end{{{env}}}");
                todo = Some(Box::new(move |ws| {
                    with_editor(ws, |e, i| e.insert_template(&t, i))
                }));
            }
        }
    } else {
        let more = Button::icon(icons::ELLIPSIS, "More formatting")
            .size(Size::Sm)
            .enabled(!disabled)
            .on(matches!(ws.menu, Some(Menu::EditMore(_))))
            .show_icon(c, p);
        let at = more.rect;
        if more.on_hover_text("More formatting and inserts").clicked() {
            ws.menu = if matches!(ws.menu, Some(Menu::EditMore(_))) {
                None
            } else {
                Some(Menu::EditMore(at))
            };
        }
    }
    sep(c);
    let comment_btn = if compact_labels {
        Button::icon(icons::MESSAGE_SQUARE_PLUS, "Comment")
            .size(Size::Sm)
            .enabled(has_editor)
            .show_icon(c, p)
    } else {
        Button::new("Comment")
            .with_icon(icons::MESSAGE_SQUARE_PLUS)
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .enabled(has_editor)
            .show(c, p)
    };
    if comment_btn
        .on_hover_text(tip("Add a comment on the selection", "add-comment"))
        .clicked()
    {
        comment = true;
    }
    let sync_btn = if compact_labels {
        Button::icon(icons::LOCATE, "Go to PDF")
            .size(Size::Sm)
            .enabled(!disabled)
            .show_icon(c, p)
    } else {
        let b = Button::new("Show in PDF")
            .with_icon(icons::LOCATE)
            .kind(Kind::Ghost)
            .size(Size::Sm)
            .enabled(!disabled)
            .show(c, p);
        c.ctx()
            .accesskit_node_builder(b.id, |n| n.set_label("Go to PDF"));
        b
    };
    if sync_btn.on_hover_text(tip("Show in PDF", "sync")).clicked() {
        sync = true;
    }
    if let Some(f) = todo {
        f(ws);
    }
    (sync, comment, cite)
}

/// Runs a command on the open file's editor with its indentation, and shows the result.
pub(super) fn with_editor(ws: &mut Workspace, f: impl FnOnce(&mut view::Editor, Indent)) {
    let indent = ws.indent;
    let Some(active) = ws.tabs.active.clone() else {
        return;
    };
    if let Some(ed) = ws.tabs.editors.get_mut(&active) {
        let before = ed.doc.version;
        f(ed, indent);
        view::after_command(ed);
        if ed.doc.version != before {
            ed.mark_reported();
            let delay = ws.saves.buffers.autosave_ms;
            ws.saves
                .buffers
                .edit(&active, std::time::Instant::now(), delay);
        }
    }
}

/// Surrounds each selection with `open` and `close`, or removes them when already there.
pub(super) fn wrap_with(d: &mut crate::editor::buffer::Doc, open: &str, close: &str) {
    use crate::editor::buffer::{Change, EditKind, Range};
    let (no, nc) = (open.chars().count(), close.chars().count());
    let (c, s) = d.change_by_range(|d, r| {
        let before = d.slice(r.from().saturating_sub(no), r.from());
        let after = d.slice(r.to(), r.to() + nc);
        if before == open && after == close {
            return (
                vec![
                    Change::delete(r.from() - no, r.from()),
                    Change::delete(r.to(), r.to() + nc),
                ],
                Range::new(r.from() - no, r.to() - no),
            );
        }
        (
            vec![
                Change::insert(r.from(), open),
                Change::insert(r.to(), close),
            ],
            Range::new(r.from() + no, r.to() + no),
        )
    });
    d.apply(c, s, EditKind::Other);
}

/// A heading command on the cursor's line (changing the one there), or a new one (Editor.svelte heading).
pub(super) fn heading(e: &mut view::Editor, name: &str, indent: Indent) {
    let d = &mut e.doc;
    let n = d.line_of(d.selection.main().head);
    let text = d.line(n);
    let trimmed = text.trim_start();
    let ws = text.chars().count() - trimmed.chars().count();
    for h in [
        "part",
        "chapter",
        "section",
        "subsection",
        "subsubsection",
        "paragraph",
    ] {
        if let Some(rest) = trimmed.strip_prefix(&format!("\\{h}"))
            && rest.trim_start_matches('*').starts_with(['[', '{'])
        {
            use crate::editor::buffer::{Change, ChangeSet, EditKind, Range, Selection};
            let from = d.line_start(n) + ws + 1;
            let sel = d.selection.clone();
            let cs = ChangeSet::new(vec![Change {
                from,
                to: from + h.len(),
                insert: name.into(),
            }]);
            // BUG-164: map cursor & selection offsets cleanly through the command-length delta.
            let ranges = sel
                .ranges
                .iter()
                .map(|r| Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
                .collect();
            let mapped = Selection::normalized(ranges, sel.main);
            d.apply(cs, mapped, EditKind::Other);
            return;
        }
    }
    if d.selection.main().is_empty() {
        e.insert_template(&format!("\\{name}{{${{}}}}"), indent);
    } else {
        cmd::toggle_wrap(d, name);
    }
}
