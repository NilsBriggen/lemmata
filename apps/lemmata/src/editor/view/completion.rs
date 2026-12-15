//! The completion list: recomputed when the text, the cursor or the lookups change, then drawn and
//! accepted. Called once a frame from `show` (`E-23`).

use super::input::*;
use super::layout::*;
use super::support::*;
use super::*;

impl Editor {
    /// The completion list: recomputed when the text, the cursor or the lookups change, and the
    /// popup drawn and accepted. Extracted from `show` (`E-23`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_completion(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        style: &Style,
        look: &Lookups,
        id: egui::Id,
        out: &mut Output,
        tops: &[f32],
        geo: &mut Geo<'_>,
        cw: f32,
        tab: usize,
        scroll_origin: Pos2,
        text_x: f32,
        layout_doc_version: u64,
    ) {
        // The completion list: computed again when the text, the cursor or the lookups change.
        let main = self.doc.selection.main();
        let key = (self.doc.version, main.head, look.generation);
        let wanted = self.complete_wanted.take();
        // egui counts a click on the list as one outside the editor and takes its focus away.
        if self.completion.as_ref().is_some_and(|c| {
            ui.input(|i| i.pointer.interact_pos())
                .is_some_and(|at| c.rect.contains(at))
        }) && !ui.memory(|m| m.has_focus(id))
        {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let focused = ui.memory(|m| m.has_focus(id));
        // A composition the editor lost focus in is over; left set, it would swallow typing.
        if !focused {
            self.preedit = None;
        }
        let cmd_span = |d: &Doc, head: usize| -> (usize, usize, String) {
            let n = d.line_of(head);
            let before = d.slice(d.line_start(n), head);
            let after = d.slice(head, d.line_end(n));
            let name: String = before
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let tail = after
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .count();
            (head - name.chars().count(), head + tail, name)
        };
        if !focused || !main.is_empty() || self.doc.selection.ranges.len() > 1 {
            self.completion = None;
            self.awaiting_server = None;
        } else if let Some(explicit) = wanted
            .or_else(|| {
                self.completion
                    .as_ref()
                    .filter(|c| c.key != key)
                    .map(|c| c.explicit)
            })
            .or_else(|| {
                // texlab answered for this command after the list closed (or never opened).
                self.awaiting_server
                    .as_ref()
                    .and_then(|(req_from, _, _, e, _)| {
                        let (cur_from, _, cur_typed) = cmd_span(&self.doc, main.head);
                        (*req_from == cur_from
                            && look
                                .server
                                .as_ref()
                                .is_some_and(|s| s.matches(&self.path, cur_from, &cur_typed)))
                        .then_some(*e)
                    })
            })
        {
            // Patch highlighter before querying verbatim state so edits typed earlier in this frame
            // never read stale states (`ED-1`, `ED-10`).
            sync_line_caches(self);
            // Budgeted: completion must not synchronously scan to line 20k on the first key after a
            // jump. An unknown state counts as not verbatim and repaints later (`E-14`).
            let in_verbatim = if self.tex {
                let (verbatim, exact) = self
                    .hl
                    .is_verbatim_line_budgeted(&self.doc, self.doc.line_of(main.head));
                if !exact {
                    ui.ctx().request_repaint();
                }
                verbatim
            } else {
                false
            };
            let mut found: Vec<complete::Found> = [
                complete::latex_with_verbatim(&self.doc, main.head, look, explicit, in_verbatim),
                complete::snippets_with_verbatim(&self.doc, main.head, look, in_verbatim),
            ]
            .into_iter()
            .flatten()
            .collect();
            // texlab's extra commands arrive on their own and join the list (lspCommandCompletions, ED-4).
            if complete::wants_server_with_verbatim(&self.doc, main.head, explicit, in_verbatim) {
                let (cur_from, cur_to, cur_typed) = cmd_span(&self.doc, main.head);
                match &look.server {
                    Some(cache) if cache.matches(&self.path, cur_from, &cur_typed) => {
                        self.awaiting_server = None;
                        found.push(complete::Found {
                            items: complete::server_items(&cache.items, cur_from, cur_to),
                            filter: true,
                        });
                    }
                    _ => {
                        let already_pending =
                            self.awaiting_server
                                .as_ref()
                                .is_some_and(|(f, h, p, _, ver)| {
                                    *f == cur_from
                                        && *h == main.head
                                        && *p == cur_typed
                                        && *ver == self.doc.version
                                });
                        if !already_pending {
                            out.server_complete = Some((main.head, cur_from));
                            self.awaiting_server =
                                Some((cur_from, main.head, cur_typed, explicit, self.doc.version));
                        }
                    }
                }
            } else {
                self.awaiting_server = None;
            }
            let prev_selected = if wanted.is_none() {
                self.completion
                    .as_ref()
                    .and_then(|c| c.items.get(c.selected).map(|(it, _)| it.label.clone()))
            } else {
                None
            };
            let items = complete::rank(&self.doc, found);
            let selected = prev_selected
                .as_deref()
                .and_then(|label| items.iter().position(|(it, _)| &*it.label == label))
                .unwrap_or(0);
            let top = if selected >= 6 {
                selected.saturating_sub(5)
            } else {
                0
            };
            self.completion = (!items.is_empty()).then_some(Completion {
                items,
                selected,
                explicit,
                key,
                top,
                scrolled: 0.0,
                rect: Rect::NOTHING,
            });
        }
        // Always compute `popup_anchor` after `self.completion` is finalized (`BUG-190`) so switching
        // completion contexts (e.g. accepting `\begin` into `\begin{|}`) never lags by one frame.
        let popup_anchor = self.completion.as_ref().and_then(|c| {
            let (it, _) = c.items.first()?;
            let n = self.doc.line_of(it.from.min(self.doc.len()));
            let &line_top = tops.get(n)?;
            if self.doc.version != layout_doc_version {
                geo.layouts.remove(&n);
            }
            let col = it.from.saturating_sub(self.doc.line_start(n));
            let pt = col_pos(geo.line(ui, &self.doc, n), col, cw, tab).0;
            Some(scroll_origin + vec2(text_x, line_top) + pt.to_vec2())
        });
        if let (Some(anchor), Some(c)) = (popup_anchor, &mut self.completion) {
            // A small rendered glyph beside each maths item (.cm-math-glyph, KaTeX's 1.21 em).
            let mut glyph =
                |ui: &Ui, tex: &str, at: Pos2, size: f32| match crate::writing::render::render(
                    ui.ctx(),
                    tex,
                    false,
                    size * 1.21,
                    p.ink,
                ) {
                    Ok(m) => {
                        let r = Rect::from_min_size(pos2(at.x, at.y - m.size.y / 2.0), m.size);
                        ui.painter().image(
                            m.texture.id(),
                            r,
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        m.size.x
                    }
                    Err(_) => 0.0,
                };
            let mut info = |ui: &mut Ui, it: &complete::Item| {
                if let Some(t) = &it.info {
                    ui.label(egui::RichText::new(t.as_ref()).color(p.ink));
                } else if let Some(t) = &it.preview {
                    // .cm-math-info: the symbol large, the code it inserts under it.
                    ui.spacing_mut().item_spacing.y = 6.0;
                    if let Ok(m) =
                        crate::writing::render::render(ui.ctx(), t, true, 13.0 * 1.21, p.ink)
                    {
                        ui.image((m.texture.id(), m.size));
                    }
                    let code = match &it.apply {
                        Apply::Snippet(a) => a.replace("${}", "▢"),
                        Apply::LspSnippet(a) => crate::editor::snippet::parse_lsp(a).text,
                        _ => t.to_string(),
                    };
                    ui.label(
                        egui::RichText::new(code)
                            .font(FontId::monospace(11.0))
                            .color(p.muted),
                    );
                }
            };
            if let popup::Picked::Item(i) = popup::show(
                ui.ctx(),
                p,
                &style.font,
                anchor,
                style.line_height,
                c,
                &mut glyph,
                &mut info,
            ) {
                accept(self, i, style.indent, style.env_sync, &mut *out);
                ui.memory_mut(|m| m.request_focus(id));
            }
        }
    }
}
