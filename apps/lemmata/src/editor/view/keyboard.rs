//! The keyboard pass of `show`: the events of the frame go to the quick-fix and grammar popovers
//! first (arrows, Enter, Escape, 1 to 6, I), then to the editor. Split out of `show`.

use super::input::*;
use super::layout::*;
use super::*;

/// Where a pointer or a text position lands on screen, for code that runs after the scroll
/// area's closure: the line tops, the scroll origin and the text column's offset.
pub(super) struct Anchors<'a> {
    pub tops: &'a [f32],
    pub scroll_origin: Pos2,
    pub text_x: f32,
    pub cw: f32,
    pub tab: usize,
}

impl Anchors<'_> {
    /// The text position, line and x offset under a screen position that may lie outside the
    /// text (below the last line, left of the gutter).
    pub(super) fn hit_outside(
        &self,
        geo: &mut Geo,
        ui: &Ui,
        d: &Doc,
        pos: Pos2,
    ) -> (usize, usize, f32) {
        let y = pos.y - self.scroll_origin.y;
        let n = self
            .tops
            .partition_point(|&t| t <= y)
            .saturating_sub(1)
            .min(d.line_count() - 1);
        let local = vec2(
            pos.x - (self.scroll_origin.x + self.text_x),
            (y - self.tops[n]).max(0.0),
        );
        let (cw, tab) = (geo.lay.cw, geo.tab);
        let col = col_at(geo.line(ui, d, n), local, cw, tab);
        (d.line_start(n) + col.min(d.line_len(n)), n, local.x)
    }

    /// The screen position of the text position `pos`.
    pub(super) fn pos_anchor(&self, geo: &mut Geo, ui: &Ui, d: &Doc, pos: usize) -> Pos2 {
        let clamped = pos.min(d.len());
        let n = d.line_of(clamped);
        let col = clamped.saturating_sub(d.line_start(n));
        let pt = col_pos(geo.line(ui, d, n), col, self.cw, self.tab).0;
        let line_top = self.tops.get(n).copied().unwrap_or(0.0);
        self.scroll_origin + vec2(self.text_x, line_top) + pt.to_vec2()
    }
}

/// Handles this frame's key and text events for the focused editor.
#[allow(clippy::too_many_arguments)]
pub(super) fn keyboard(
    ui: &mut Ui,
    ed: &mut Editor,
    style: &Style,
    id: egui::Id,
    visible: Rect,
    spell_words: &[(usize, usize, String)],
    checks: &mut crate::writing::Checks,
    geo: &mut Geo,
    anchors: &Anchors,
    out: &mut Output,
    now: f64,
) {
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            egui::EventFilter {
                tab: true,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            },
        )
    });
    // Moved out instead of cloned: a paste payload can be megabytes (`E-15`). Handed back
    // below, once the editor has read them, so outer panels still see this frame's events.
    let events = ui.input_mut(|i| std::mem::take(&mut i.events));
    let page = (visible.height() / style.line_height).floor().max(1.0) as usize;
    let mut quick_fix_consumed = false;
    let mut open_quick_fix = |ed: &mut Editor, geo: &mut Geo| {
        let head = ed.doc.selection.main().head;
        if let Some(&(from, to, ref word)) = spell_words.iter().find(|w| head >= w.0 && head <= w.1)
        {
            let raw = ed.doc.slice(from, to);
            let cell = checks.spell.suggest_async(word, ui.ctx());
            let at = anchors.pos_anchor(geo, ui, &ed.doc, from) + vec2(0.0, style.line_height);
            ed.grammar_tip = None;
            ed.completion = None;
            ed.hover = None;
            ed.spell_menu = Some(SpellMenu {
                doc_version: ed.doc.version,
                word: word.clone(),
                raw,
                from,
                to,
                at,
                quick_fix: true,
                selected: 0,
                suggestions: cell,
            });
        } else if let Some(g) = ed
            .grammar_marks
            .1
            .iter()
            .find(|g| head >= g.from && head <= g.to)
            .cloned()
        {
            let at = anchors.pos_anchor(geo, ui, &ed.doc, g.from);
            ed.spell_menu = None;
            ed.completion = None;
            ed.hover = None;
            ed.grammar_tip = Some(GrammarTip {
                doc_version: ed.doc.version,
                mark: g,
                at,
                keyboard: true,
                selected: 0,
            });
        }
    };

    if ed.queued == Some("quick-fix") {
        ed.queued = None;
        open_quick_fix(ed, geo);
        quick_fix_consumed = true;
    } else if let Some(q) = ed.queued.take() {
        let indent = style.indent;
        key_press(
            ui,
            ed,
            style,
            Key::F35,
            Modifiers::NONE,
            geo,
            page,
            out,
            indent,
            Some(q),
        );
    }

    // Pre-pass for keyboard quick-fix trigger (`Alt+Enter` / macOS `Cmd+.`) and popover
    // navigation (`↑`/`↓`/`Enter`/`Esc`/`1`–`6`/`I`), suppressing paired `Event::Text` so
    // digits or `i` never leak into `ed.doc` (`WR-10`). Also consumes `Escape` (or closes on
    // typing) for mouse right-click `SpellMenu` so Escape doesn't also dismiss Find/selections.
    for e in &events {
        let Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } = e
        else {
            continue;
        };
        if shortcuts::pressed("quick-fix", *modifiers, *key) {
            open_quick_fix(ed, geo);
            quick_fix_consumed = true;
            break;
        }
        let plain = !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd;
        let num_idx = (!modifiers.shift)
            .then_some(match key {
                Key::Num1 => Some(0usize),
                Key::Num2 => Some(1),
                Key::Num3 => Some(2),
                Key::Num4 => Some(3),
                Key::Num5 => Some(4),
                Key::Num6 => Some(5),
                _ => None,
            })
            .flatten();
        if let Some(m) = &ed.spell_menu
            && !m.quick_fix
        {
            ed.spell_menu = None;
            if *key == Key::Escape {
                quick_fix_consumed = true;
                break;
            }
        } else if ed.spell_menu.as_ref().is_some_and(|m| m.quick_fix) {
            let (word, raw, from, to, suggestions, selected) = {
                let m = ed.spell_menu.as_ref().unwrap();
                let sugs = match m.suggestions.lock() {
                    Ok(g) => g.clone(),
                    Err(e) => e.into_inner().clone().or_else(|| Some(Vec::new())),
                };
                (
                    m.word.clone(),
                    m.raw.clone(),
                    m.from,
                    m.to,
                    sugs,
                    m.selected,
                )
            };
            let sug_count = suggestions.as_ref().map_or(0, |l| l.len().min(6));
            let total = sug_count + 3;
            if *key == Key::Escape {
                ed.spell_menu = None;
                quick_fix_consumed = true;
                break;
            } else if plain && *key == Key::I && !word.is_empty() {
                checks.spell.ignore_session(&word);
                ed.spell_menu = None;
                quick_fix_consumed = true;
                break;
            } else if plain
                && let Some(idx) = num_idx
                && let Some(list) = &suggestions
                && let Some(sgn) = list.get(idx)
            {
                if apply_spell_replacement(ed, from, to, &raw, sgn) {
                    ed.last_activity = now;
                    ed.reveal = true;
                }
                ed.spell_menu = None;
                quick_fix_consumed = true;
                break;
            } else if plain && !modifiers.shift && *key == Key::ArrowDown {
                if let Some(m) = &mut ed.spell_menu {
                    m.selected = (selected + 1) % total;
                }
                quick_fix_consumed = true;
                break;
            } else if plain && !modifiers.shift && *key == Key::ArrowUp {
                if let Some(m) = &mut ed.spell_menu {
                    m.selected = if selected == 0 {
                        total - 1
                    } else {
                        (selected.min(total - 1)) - 1
                    };
                }
                quick_fix_consumed = true;
                break;
            } else if plain && !modifiers.shift && *key == Key::Enter {
                let sel = selected.min(total - 1);
                if let Some(list) = &suggestions
                    && let Some(sgn) = list.get(sel)
                {
                    if apply_spell_replacement(ed, from, to, &raw, sgn) {
                        ed.last_activity = now;
                        ed.reveal = true;
                    }
                } else if sel == sug_count {
                    checks.spell.ignore_session(&word);
                } else if sel == sug_count + 1 {
                    checks.spell.mark_known(&word);
                    out.add_word = Some(word);
                } else {
                    checks.spell.mark_known(&word);
                    out.add_project_word = Some(word);
                }
                ed.spell_menu = None;
                quick_fix_consumed = true;
                break;
            } else {
                ed.spell_menu = None;
            }
        } else if ed.grammar_tip.as_ref().is_some_and(|t| t.keyboard) {
            let (mark, selected) = {
                let t = ed.grammar_tip.as_ref().unwrap();
                (t.mark.clone(), t.selected)
            };
            let rep_count = if mark.editable {
                mark.replacements.len().min(6)
            } else {
                0
            };
            let total = rep_count + 1;
            if *key == Key::Escape {
                ed.grammar_tip = None;
                quick_fix_consumed = true;
                break;
            } else if plain && *key == Key::I {
                out.ignore_rule = Some(mark.rule);
                ed.grammar_tip = None;
                quick_fix_consumed = true;
                break;
            } else if plain
                && mark.editable
                && let Some(idx) = num_idx
                && let Some(rep) = mark.replacements.get(idx)
            {
                if apply_grammar_replacement(ed, &mark, rep) {
                    ed.last_activity = now;
                    ed.reveal = true;
                }
                ed.grammar_tip = None;
                quick_fix_consumed = true;
                break;
            } else if plain && !modifiers.shift && matches!(key, Key::ArrowDown | Key::ArrowRight) {
                if let Some(t) = &mut ed.grammar_tip {
                    t.selected = (selected + 1) % total;
                }
                quick_fix_consumed = true;
                break;
            } else if plain && !modifiers.shift && matches!(key, Key::ArrowUp | Key::ArrowLeft) {
                if let Some(t) = &mut ed.grammar_tip {
                    t.selected = if selected == 0 {
                        total - 1
                    } else {
                        (selected.min(total - 1)) - 1
                    };
                }
                quick_fix_consumed = true;
                break;
            } else if plain && !modifiers.shift && *key == Key::Enter {
                let sel = selected.min(total - 1);
                if mark.editable
                    && let Some(rep) = mark.replacements.get(sel)
                {
                    if apply_grammar_replacement(ed, &mark, rep) {
                        ed.last_activity = now;
                        ed.reveal = true;
                    }
                } else {
                    out.ignore_rule = Some(mark.rule);
                }
                ed.grammar_tip = None;
                quick_fix_consumed = true;
                break;
            } else {
                ed.grammar_tip = None;
            }
        }
    }

    if !quick_fix_consumed {
        for e in &events {
            // An edit inside a \begin or \end name renames its partner in the same undo step.
            let sync = ed.tex
                && style.env_sync
                && matches!(
                    e,
                    Event::Text(_)
                        | Event::Paste(_)
                        | Event::Key {
                            key: Key::Backspace | Key::Delete,
                            pressed: true,
                            ..
                        }
                )
                && cmd_is_plain(e)
                && envs::near_token(&ed.doc, ed.doc.line_of(ed.doc.selection.main().head));
            let before = sync.then(|| (envs::tokens(&ed.doc), ed.doc.journal.len()));
            if handle_event(ui, ed, style, e, geo, page, out) {
                ed.last_activity = now;
            }
            if let Some((toks, len)) = before
                && ed.doc.journal.len() == len + 1
                && let Some(p) = envs::paired_edit(&toks, &ed.doc.journal[len].clone(), &ed.doc)
            {
                ed.doc.apply_merged(p);
            }
        }
    }
    // Hand the events back for the rest of the frame: outer panels (References, global
    // shortcuts, dialogs) still read them, exactly as they did when this list was cloned.
    // Moving it back keeps the no-copy win for the editor's own pass (`E-15`).
    ui.input_mut(|i| i.events = events);
}
