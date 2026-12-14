//! Keyboard shortcuts and the small edit commands they trigger.

use super::*;

impl Workspace {
    /// Aligns `&` and `\\` columns inside the `tabular`-family environment around the cursor as
    /// a single undoable edit (`WR-5`). Returns `true` when the active document was updated.
    pub fn align_table_columns(&mut self, settings: &Settings) -> bool {
        let Some(active) = self.tabs.active.clone() else {
            return false;
        };
        let Some(ed) = self.tabs.editors.get_mut(&active) else {
            return false;
        };
        let cursor_line = ed.doc.line_of(ed.doc.selection.main().head);
        let text = ed.doc.text();
        let Some((from, to, replacement)) =
            crate::writing::table::align_table_columns(&text, cursor_line)
        else {
            ed.refocus = true;
            return false;
        };
        let cs = crate::editor::buffer::ChangeSet::new(vec![crate::editor::buffer::Change {
            from,
            to,
            insert: replacement,
        }]);
        let sel = crate::editor::buffer::Selection::normalized(
            ed.doc
                .selection
                .ranges
                .iter()
                .map(|r| crate::editor::buffer::Range::new(cs.map(r.anchor, 1), cs.map(r.head, 1)))
                .collect(),
            ed.doc.selection.main,
        );
        ed.doc.break_group();
        ed.doc
            .apply(cs, sel, crate::editor::buffer::EditKind::Other);
        ed.doc.break_group();
        crate::editor::view::after_command(ed);
        ed.mark_reported();
        ed.refocus = true;
        self.saves
            .buffers
            .edit(&active, Instant::now(), Self::autosave_ms(settings));
        true
    }

    pub(super) fn shortcuts(
        &mut self,
        ctx: &egui::Context,
        backend: &Backend,
        settings: &mut Settings,
        action: &mut Option<Action>,
    ) {
        let ctx = ctx.clone();
        if crate::shortcuts::consume(&ctx, "save") {
            if settings.auto_compile {
                self.save_all(backend, settings);
            } else {
                self.recompile(backend, settings);
            }
        }
        if crate::shortcuts::consume(&ctx, "close-tab")
            && let Some(a) = self.tabs.active.clone()
        {
            self.close_tab(backend, &a, settings);
        }
        if crate::shortcuts::consume(&ctx, "recompile") {
            self.recompile(backend, settings);
        }
        let has_editor = self
            .tabs
            .active
            .as_deref()
            .is_some_and(|a| self.tabs.editors.contains_key(a));
        if has_editor && crate::shortcuts::consume(&ctx, "symbols") {
            self.overlays.symbols = Some(Default::default());
        }
        if crate::shortcuts::consume(&ctx, "snapshot") {
            self.panels.history.label = Some(String::new());
        }
        if has_editor
            && crate::shortcuts::consume(&ctx, "add-comment")
            && self.add_comment(backend, settings)
        {
            *action = Some(Action::Settings);
        }
        if has_editor && crate::shortcuts::consume(&ctx, "cite") {
            self.open_cite(backend, None);
        }
        if has_editor && crate::shortcuts::consume(&ctx, "rename") {
            self.open_rename(backend);
        }
        for (id, kind) in [
            ("palette", palette::Kind::Commands),
            ("quick-open", palette::Kind::Files),
            ("goto-heading", palette::Kind::Headings),
            ("goto-symbol", palette::Kind::Symbols),
        ] {
            if crate::shortcuts::consume(&ctx, id) {
                self.open_palette(kind, settings);
            }
        }
        if crate::shortcuts::consume(&ctx, "shortcuts") {
            self.overlays.shortcut_sheet = Some(String::new());
        }
        if crate::shortcuts::consume(&ctx, "search") {
            self.open_search_with_selection(backend);
        }
        for (id, delta) in [("next-search-result", 1isize), ("prev-search-result", -1)] {
            if crate::shortcuts::consume(&ctx, id)
                && let Some((file, line, col, _)) = self
                    .panels
                    .search
                    .as_mut()
                    .and_then(|s| s.step_result(delta))
            {
                self.goto_col(backend, &file, line, col);
            }
        }
        let (mouse_back, mouse_fwd) = ctx.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Extra1),
                i.pointer.button_pressed(egui::PointerButton::Extra2),
            )
        });
        let nav_back = crate::shortcuts::consume(&ctx, "nav-back") || mouse_back;
        let nav_fwd = crate::shortcuts::consume(&ctx, "nav-forward") || mouse_fwd;
        if nav_back {
            if self.pane.is_hovered_or_focused() {
                self.pane.view.nav_back();
            } else {
                self.nav_back(backend);
            }
        } else if nav_fwd {
            if self.pane.is_hovered_or_focused() {
                self.pane.view.nav_forward();
            } else {
                self.nav_forward(backend);
            }
        }
        if crate::shortcuts::consume(&ctx, "sync") {
            self.sync_forward(backend);
        }
        if crate::shortcuts::consume(&ctx, "reopen-tab") {
            self.reopen_closed(backend);
        }
        if crate::shortcuts::consume(&ctx, "focus") {
            self.focus_mode = !self.focus_mode;
        }
        for (id, step) in [("next-tab", 1isize), ("prev-tab", -1)] {
            if crate::shortcuts::consume(&ctx, id)
                && let Some(a) = &self.tabs.active
                && let Some(i) = self.tabs.list.iter().position(|t| t == a)
            {
                let n = self.tabs.list.len() as isize;
                let next = self.tabs.list[((i as isize + step).rem_euclid(n)) as usize].clone();
                self.open_file(backend, &next);
            }
        }
    }
}
