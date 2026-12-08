use super::*;

impl Presentation {
    /// Renders the presenter console inside `ui`. Returns `false` when the user ends the show.
    pub(crate) fn presenter_ui(&mut self, ui: &mut Ui, pal: &Palette) -> bool {
        let eff_pal = self.effective_palette(pal);
        if eff_pal.dark != ui.visuals().dark_mode {
            apply_local_palette_style(ui, eff_pal);
        }
        stage::presenter_ui(self, ui, pal)
    }

    /// Shared keyboard handler for both audience and presenter windows.
    /// Returns `false` on `Esc` when no overlay or blanking state is active.
    pub(crate) fn keys(&mut self, ctx: &egui::Context, presenter: bool) -> bool {
        // Clear hidden notes-editing mode if overview, hidden notes panel, or Beamer second-screen
        // notes replaced it.
        if self.editing_notes
            && (self.overview || !self.notes_visible() || self.current_slide_has_beamer_notes())
        {
            self.commit_editing_notes();
        }
        // When typing inside inline speaker notes or slide-jump text box, Escape or Cmd/Ctrl+Enter
        // exits editing cleanly.
        if presenter && (self.editing_notes || self.editing_slide_jump) {
            let exit = ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                    || (self.editing_notes
                        && i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
            });
            if exit {
                self.commit_editing_notes();
                self.editing_slide_jump = false;
            }
            return true;
        }
        // While shortcuts overlay or a popover menu is open, block all underlying stage shortcuts
        // so keys cannot mutate slides/tools/blanking behind the overlay.
        if self.shortcuts_open
            || self.target_menu_open
            || self.export_menu_open
            || self.view_menu_open
            || self.sections_menu_open
        {
            let (esc, toggle_help) = ctx.input_mut(|i| {
                use egui::{Key, Modifiers};
                let esc = i.consume_key(Modifiers::NONE, Key::Escape);
                let help = self.shortcuts_open
                    && (i.consume_key(Modifiers::NONE, Key::Questionmark)
                        || i.consume_key(Modifiers::SHIFT, Key::Slash)
                        || i.consume_key(Modifiers::NONE, Key::H));
                (esc, help)
            });
            if esc || toggle_help {
                if self.shortcuts_open {
                    self.shortcuts_open = false;
                } else {
                    self.target_menu_open = false;
                    self.export_menu_open = false;
                    self.view_menu_open = false;
                    self.sections_menu_open = false;
                }
            }
            return true;
        }
        if self
            .jump_at
            .is_some_and(|t| t.elapsed().as_secs_f32() > 2.0)
        {
            self.jump_digits.clear();
            self.jump_at = None;
        }
        let mut next = false;
        let mut back = false;
        let mut next_section = false;
        let mut prev_section = false;
        let mut keep = true;
        let mut enter = false;
        let mut digit: Option<char> = None;
        let mut backspace = false;
        let mut toggle_blackout = false;
        let mut toggle_whiteout = false;
        let mut toggle_freeze = false;
        let mut toggle_overview = false;
        let mut toggle_filmstrip = false;
        let mut toggle_notes = false;
        let mut toggle_shortcuts = false;
        let mut toggle_laser = false;
        let mut toggle_spotlight = false;
        let mut toggle_zoom = false;
        let mut toggle_pen = false;
        let mut toggle_highlighter = false;
        let mut insert_whiteboard = false;
        let mut toggle_swap_viewports = false;
        let mut stroke_size_delta: isize = 0;
        let mut clear_strokes = false;
        let mut undo_stroke = false;
        let total = self.total();

        ctx.input_mut(|i| {
            use egui::{Key, Modifiers};
            for (k, ch) in [
                (Key::Num0, '0'),
                (Key::Num1, '1'),
                (Key::Num2, '2'),
                (Key::Num3, '3'),
                (Key::Num4, '4'),
                (Key::Num5, '5'),
                (Key::Num6, '6'),
                (Key::Num7, '7'),
                (Key::Num8, '8'),
                (Key::Num9, '9'),
            ] {
                if i.consume_key(Modifiers::NONE, k) {
                    digit = Some(ch);
                }
            }
            if i.consume_key(Modifiers::COMMAND, Key::Z) {
                undo_stroke = true;
            }
            if i.consume_key(Modifiers::SHIFT, Key::ArrowRight) {
                next_section = true;
            }
            if i.consume_key(Modifiers::SHIFT, Key::ArrowLeft) {
                prev_section = true;
            }
            if i.consume_key(Modifiers::NONE, Key::B) || i.consume_key(Modifiers::NONE, Key::Period)
            {
                toggle_blackout = true;
            }
            if i.consume_key(Modifiers::NONE, Key::W) {
                toggle_whiteout = true;
            }
            if i.consume_key(Modifiers::NONE, Key::F) {
                toggle_freeze = true;
            }
            if i.consume_key(Modifiers::NONE, Key::G) {
                toggle_overview = true;
            }
            if presenter && i.consume_key(Modifiers::NONE, Key::M) {
                toggle_filmstrip = true;
            }
            if presenter && i.consume_key(Modifiers::NONE, Key::N) {
                toggle_notes = true;
            }
            if i.consume_key(Modifiers::NONE, Key::K) {
                insert_whiteboard = true;
            }
            if i.consume_key(Modifiers::NONE, Key::X) {
                toggle_swap_viewports = true;
            }
            if i.consume_key(Modifiers::NONE, Key::L) {
                toggle_laser = true;
            }
            if i.consume_key(Modifiers::NONE, Key::S) {
                toggle_spotlight = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Z) {
                toggle_zoom = true;
            }
            if i.consume_key(Modifiers::NONE, Key::D) {
                toggle_pen = true;
            }
            if i.consume_key(Modifiers::NONE, Key::U) {
                toggle_highlighter = true;
            }
            if matches!(self.tool, StageTool::Pen | StageTool::Highlighter) {
                if i.consume_key(Modifiers::NONE, Key::OpenBracket) {
                    stroke_size_delta = -1;
                }
                if i.consume_key(Modifiers::NONE, Key::CloseBracket) {
                    stroke_size_delta = 1;
                }
            }
            // Require Shift+C so a stray unmodified C tap never wipes slide ink (`BUG-091`).
            if i.consume_key(Modifiers::SHIFT, Key::C) {
                clear_strokes = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Questionmark)
                || i.consume_key(Modifiers::SHIFT, Key::Slash)
                || i.consume_key(Modifiers::NONE, Key::H)
            {
                toggle_shortcuts = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Enter) {
                enter = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Backspace) {
                backspace = true;
            }
            for k in [Key::ArrowRight, Key::ArrowDown, Key::PageDown, Key::Space] {
                next |= i.consume_key(Modifiers::NONE, k);
            }
            for k in [Key::ArrowLeft, Key::ArrowUp, Key::PageUp] {
                back |= i.consume_key(Modifiers::NONE, k);
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                if !self.jump_digits.is_empty() {
                    self.jump_digits.clear();
                    self.jump_at = None;
                } else if self.shortcuts_open {
                    self.shortcuts_open = false;
                } else if self.target_menu_open
                    || self.export_menu_open
                    || self.view_menu_open
                    || self.sections_menu_open
                {
                    self.target_menu_open = false;
                    self.export_menu_open = false;
                    self.view_menu_open = false;
                    self.sections_menu_open = false;
                } else if self.overview {
                    self.overview = false;
                } else if self.screen != ScreenMode::Normal {
                    self.set_screen(ScreenMode::Normal);
                } else if self.tool != StageTool::None {
                    self.toggle_tool(self.tool);
                } else {
                    keep = false;
                }
            }
        });

        if undo_stroke {
            self.undo_stroke();
        }
        if let Some(ch) = digit {
            if self.jump_digits.len() < 4 {
                self.jump_digits.push(ch);
            }
            self.jump_at = Some(Instant::now());
        } else if enter {
            if !self.jump_digits.is_empty() {
                if let Ok(n) = self.jump_digits.parse::<usize>() {
                    self.go(n as f64);
                    self.overview = false;
                }
                self.jump_digits.clear();
                self.jump_at = None;
            } else if self.overview {
                self.overview = false;
            } else if !self.shortcuts_open {
                next = true;
            }
        } else if backspace {
            if !self.jump_digits.is_empty() {
                self.jump_digits.pop();
                self.jump_at = (!self.jump_digits.is_empty()).then(Instant::now);
            } else {
                back = true;
            }
        }
        if toggle_blackout {
            self.toggle_blackout();
        }
        if toggle_whiteout {
            self.toggle_whiteout();
        }
        if toggle_freeze {
            self.toggle_freeze();
        }
        if toggle_overview {
            self.overview = !self.overview;
            if self.overview {
                self.commit_editing_notes();
                self.editing_slide_jump = false;
            }
            self.invalidate_renders();
        }
        if toggle_filmstrip {
            self.store.filmstrip = !self.store.filmstrip;
            self.mark_store_dirty();
            self.invalidate_renders();
        }
        if toggle_notes {
            self.toggle_notes_panel();
        }
        if insert_whiteboard {
            self.insert_whiteboard_after_current();
        }
        if toggle_swap_viewports {
            self.toggle_swap_viewports();
        }
        if toggle_shortcuts {
            self.shortcuts_open = !self.shortcuts_open;
            if self.shortcuts_open {
                self.target_menu_open = false;
                self.export_menu_open = false;
                self.view_menu_open = false;
                self.sections_menu_open = false;
            }
        }
        if toggle_laser {
            self.toggle_tool(StageTool::Laser);
        }
        if toggle_spotlight {
            self.toggle_tool(StageTool::Spotlight);
        }
        if toggle_zoom {
            self.toggle_tool(StageTool::Zoom);
        }
        if toggle_pen {
            self.toggle_tool(StageTool::Pen);
        }
        if toggle_highlighter {
            self.toggle_tool(StageTool::Highlighter);
        }
        if stroke_size_delta != 0 {
            self.step_active_stroke_size(stroke_size_delta);
        }
        if clear_strokes {
            self.clear_slide_strokes();
        }
        if next_section {
            self.jump_section(1);
        } else if prev_section {
            self.jump_section(-1);
        } else if next {
            self.go(self.page as f64 + 1.0);
        } else if back {
            self.go(self.page as f64 - 1.0);
        }
        let (home, end, p, t, r) = ctx.input_mut(|i| {
            use egui::{Key, Modifiers};
            (
                i.consume_key(Modifiers::NONE, Key::Home),
                i.consume_key(Modifiers::NONE, Key::End),
                !presenter && i.consume_key(Modifiers::NONE, Key::P),
                presenter && i.consume_key(Modifiers::NONE, Key::T),
                presenter && i.consume_key(Modifiers::NONE, Key::R),
            )
        });
        if home {
            self.go(1.0);
        }
        if end {
            self.go(total as f64);
        }
        if p {
            self.presenter = true;
        }
        if t {
            self.toggle_timer();
        }
        if r {
            self.reset_timer();
        }
        keep
    }
}
