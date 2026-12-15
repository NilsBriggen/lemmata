use super::toolbar::engine_name;
use crate::backend::Backend;
use crate::icons::{self, Icon};
use crate::shortcuts::{display, keys_of};
use crate::store::Settings;
use crate::theme::{self, Palette};
use crate::widgets::{self, ChipTone};
use crate::workspace::panels::SidePanel;
use crate::workspace::{Menu, Tone, Workspace, tree};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2,
};

// ── Status bar ─────────────────────────────────────────────────────────────
/// Compact clickable chip for `< 340 px` status bars so Tier 1 active exceptions (`OV-8`
/// chapters, `Restricted`) survive narrow widths without clipping or overlapping.
#[allow(clippy::too_many_arguments)]
pub(super) fn status_chip(
    ui: &mut Ui,
    p: &Palette,
    icon: Option<Icon>,
    text: &str,
    a11y_label: &str,
    tone: ChipTone,
    compact: bool,
) -> egui::Response {
    if !compact {
        return widgets::chip_button(ui, p, icon, text, a11y_label, tone);
    }
    let (bg, fg) = tone.soft_colors(p);
    let g = ui.painter().layout_no_wrap(
        text.to_owned(),
        FontId::new(10.5, theme::font::sans_600()),
        fg,
    );
    let icon_w = if icon.is_some() { 11.0 + 3.0 } else { 0.0 };
    let pad = 5.0;
    let width = (pad * 2.0 + icon_w + g.size().x).max(20.0);
    let (rect, r) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, a11y_label));
    if ui.is_rect_visible(rect) {
        let fill = if r.hovered() {
            bg.lerp_to_gamma(fg, 0.08)
        } else {
            bg
        };
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
        let mut x = rect.left() + pad;
        if let Some(ico) = icon {
            icons::paint(
                ui.painter(),
                Rect::from_min_size(pos2(x, rect.center().y - 5.5), Vec2::splat(11.0)),
                ico,
                fg,
            );
            x += 14.0;
        }
        ui.painter()
            .galley(pos2(x, rect.center().y - g.size().y / 2.0), g, fg);
        widgets::focus_ring(ui, &r, rect, p, 6);
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Clickable `WF-5` current-heading breadcrumb pill (`§ <title>`), strictly capped at `<= 160 px`.
pub(super) fn heading_breadcrumb(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    max_w: f32,
    tip: &str,
) -> StatusLink {
    let display_title = if title.is_empty() {
        "(untitled)"
    } else {
        title
    };
    let text = format!("§ {display_title}");
    let cap = max_w.clamp(40.0, 160.0);
    let pad_x = 6.0;
    let mut job = egui::text::LayoutJob::simple_singleline(
        text,
        FontId::new(11.5, theme::font::sans_500()),
        p.muted,
    );
    job.wrap.max_width = (cap - pad_x * 2.0).max(16.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let g = ui.fonts_mut(|f| f.layout_job(job));
    let w = (g.size().x + pad_x * 2.0).min(cap);
    let (rect, r) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
    let a11y = format!("Current section: {display_title}");
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &a11y));
    let keyboard = r.has_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space));
    if r.hovered() || r.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::R_SM), p.surface_3);
    }
    let ink = if r.hovered() || r.has_focus() {
        p.ink
    } else {
        p.muted
    };
    ui.painter().with_clip_rect(rect).galley(
        pos2(rect.left() + pad_x, rect.center().y - g.size().y / 2.0),
        g,
        ink,
    );
    widgets::focus_ring(ui, &r, rect, p, theme::R_SM);
    StatusLink(
        r.on_hover_text(tip)
            .on_hover_cursor(egui::CursorIcon::PointingHand),
        keyboard,
    )
}

/// Exception-prioritized 4-tier status bar (Contract 7 / `WF-5`):
/// - Tier 1 (Active Exceptions — ALWAYS survive even `< 340 px`): Errors, Restricted, Draft,
///   `OV-8` amber `N/M chapters` pill, failed save.
/// - Tier 2 (Core context): `Ln/Col`, save state, word count (`>= 340 px`).
/// - Tier 3 (Contextual breadcrumb — `>= 580 px` or Focus Mode `F11`): clickable `§ heading`
///   capped at `<= 160 px`.
/// - Tier 4 (Secondary indicators — hidden progressively at narrow widths): Compiler (`>= 340 px`),
///   spell language / grammar / Old TeX Live / LSP (`>= 430 px`).
///
/// True when a setting changed.
pub fn status_bar(
    ui: &mut Ui,
    p: &Palette,
    ws: &mut Workspace,
    settings: &mut Settings,
    backend: &Backend,
) -> bool {
    let mut changed = false;
    let rect = ui.max_rect();
    ui.painter().rect_filled(
        rect,
        CornerRadius {
            nw: 0,
            ne: 0,
            sw: theme::R_LG - 1,
            se: theme::R_LG - 1,
        },
        p.surface_2,
    );
    ui.painter()
        .hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, p.border));
    let bar_w = rect.width();
    let tight = bar_w < 340.0;
    let show_secondary_wide = bar_w >= 430.0;
    let show_breadcrumb = bar_w >= 580.0 || ws.focus_mode;
    let pad_x = if tight { 6.0 } else { 12.0 };
    let gap = if tight { 6.0 } else { 14.0 };
    let mut c = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(pad_x, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    c.spacing_mut().item_spacing.x = gap;
    let small = |t: String, color: Color32| {
        egui::RichText::new(t)
            .size(if tight { 10.5 } else { 11.5 })
            .color(color)
    };
    let is_editor = ws
        .tabs
        .active
        .as_deref()
        .is_some_and(|a| ws.tabs.editors.contains_key(a));

    // Precompute right-side Tier 1 Active Exceptions so they are always reserved and never
    // displaced by Tier 2/3/4 indicators.
    let chapters = ws.main_included_chapters();
    let has_chapters_pill = !ws.info.config.include_only.is_empty() && !chapters.is_empty();
    let chapters_text = if has_chapters_pill {
        format!(
            "{}/{} chapters",
            ws.info.config.include_only.len(),
            chapters.len()
        )
    } else {
        String::new()
    };
    let live_inc = has_chapters_pill && ws.main_has_live_includeonly();
    let has_restricted = !ws.trusted;
    let has_draft = ws.info.config.draft;
    let draft_text = if tight { "Draft" } else { "Draft mode" };
    let mut tier1_right_w = 0.0f32;
    let chip_est = |ui: &Ui, text: &str, has_icon: bool| -> f32 {
        let sz = if tight { 10.5 } else { 12.5 };
        let pad = if tight { 10.0 } else { 20.0 };
        let ico = if has_icon {
            if tight { 14.0 } else { 19.0 }
        } else {
            0.0
        };
        ui.painter()
            .layout_no_wrap(
                text.to_owned(),
                FontId::new(sz, theme::font::sans_600()),
                p.ink,
            )
            .size()
            .x
            + pad
            + ico
    };
    if has_restricted {
        tier1_right_w += chip_est(&c, "Restricted", false) + gap;
    }
    if has_chapters_pill {
        tier1_right_w += chip_est(&c, &chapters_text, live_inc) + gap;
    }
    if has_draft {
        tier1_right_w += c
            .painter()
            .layout_no_wrap(
                draft_text.to_owned(),
                FontId::proportional(if tight { 11.0 } else { 12.0 }),
                p.warn,
            )
            .size()
            .x
            + gap;
    }

    // Tier 2 (Left): Core cursor / file context + Save state.
    if is_editor {
        let line = if ws.cursor.0.is_empty() {
            1
        } else {
            ws.cursor.1
        };
        let col = ws.cursor_col.max(1);
        c.label(small(format!("Ln {line}, Col {col}"), p.muted));
        if ws.selection_words > 0 && !tight {
            c.label(small(format!("{} selected", ws.selection_words), p.muted))
                .on_hover_text("Words in the selection");
        }
        if let Some(a) = ws.tabs.active.clone() {
            let failed = ws.saves.buffers.failed.iter().any(|f| f == a.as_str());
            if failed {
                // Failed save is an active exception (Tier 1): always visible.
                c.label(
                    small("Not saved".into(), p.error)
                        .font(FontId::new(11.5, theme::font::sans_600())),
                );
            } else if !tight {
                let text = if ws.saves.buffers.is_dirty(&a) {
                    "Unsaved"
                } else {
                    "Saved"
                };
                c.label(small(text.into(), p.faint));
            }
        }
    } else if let Some(a) = ws.tabs.active.as_deref() {
        c.label(small(tree::base_name(a).to_owned(), p.muted));
    }

    // Tier 1 (Left): Active build errors / warnings ALWAYS survive even `< 340 px`.
    let errors = ws.build.errors();
    let warnings = ws.build.warnings();
    if errors > 0 || warnings > 0 {
        let mut parts = Vec::new();
        if errors > 0 {
            if tight {
                parts.push(format!("{errors} err"));
            } else {
                parts.push(format!(
                    "{errors} error{}",
                    if errors == 1 { "" } else { "s" }
                ));
            }
        }
        if warnings > 0 && (!tight || errors == 0) {
            if tight {
                parts.push(format!("{warnings} warn"));
            } else {
                parts.push(format!(
                    "{warnings} warning{}",
                    if warnings == 1 { "" } else { "s" }
                ));
            }
        }
        let col = if errors > 0 { p.error } else { p.warn };
        if status_link(&mut c, parts.join(" · "), col, "Show problems", errors > 0).clicked()
            && ws.open_side(SidePanel::Problems, backend, settings)
        {
            changed = true;
        }
    } else if ws.build.failed()
        && status_link(
            &mut c,
            if tight {
                "Failed".into()
            } else {
                "Build failed".into()
            },
            p.error,
            "Show problems",
            true,
        )
        .clicked()
        && ws.open_side(SidePanel::Problems, backend, settings)
    {
        changed = true;
    }

    // Tier 3 (Left): Contextual current heading breadcrumb (`>= 580 px` or Focus Mode `F11`),
    // capped at `<= 160 px` and never crowding out Tier 1 exceptions.
    if show_breadcrumb
        && let Some(idx) = ws.current_heading()
        && let Some(title) = ws.analysis.headings.get(idx).map(|h| h.title.clone())
    {
        let room = c.available_width() - tier1_right_w - 8.0;
        if room >= 48.0 {
            let tip = format!(
                "§ {} — click to jump to a section ({})",
                if title.is_empty() {
                    "(untitled)"
                } else {
                    title.as_str()
                },
                display(keys_of("goto-heading"))
            );
            if heading_breadcrumb(&mut c, p, &title, room.min(160.0), &tip).clicked() {
                ws.open_palette(crate::workspace::palette::Kind::Headings, settings);
            }
        }
    }

    // Right side (right-to-left): reserve space for Tier 1 exceptions so Tier 4/2 secondary items
    // hide progressively while Tier 1 (`Restricted`, `OV-8` chapters, `Draft`) always survive.
    c.with_layout(egui::Layout::right_to_left(egui::Align::Center), |c| {
        c.spacing_mut().item_spacing.x = gap;
        let text_w = |ui: &Ui, s: &str| {
            ui.painter()
                .layout_no_wrap(s.to_owned(), FontId::proportional(12.0), p.muted)
                .size()
                .x
        };
        let mut remaining_t1 = tier1_right_w;

        // Tier 4: Compiler (`>= 340 px`, drops if space needed for Tier 1).
        if !tight {
            let eng = engine_name(ws.info.config.engine);
            let need = text_w(c, eng) + gap + remaining_t1;
            if c.available_width() >= need
                && status_link(
                    c,
                    eng.into(),
                    p.muted,
                    "Compiler: change it in Project settings",
                    false,
                )
                .clicked()
            {
                ws.open_project_settings();
            }
        }
        // Tier 2: Word count (`>= 340 px`, drops only if space needed for Tier 1).
        if !tight && ws.analysis.total_words > 0 {
            let words_txt = format!("{} words", crate::workspace::sheets::group_digits(ws.analysis.total_words));
            let need = text_w(c, &words_txt) + gap + remaining_t1;
            if c.available_width() >= need
                && status_link(
                    c,
                    words_txt,
                    p.muted,
                    "Words in the document body, without commands, maths or comments. Click for the count per file.",
                    false,
                )
                .clicked()
            {
                ws.open_word_count(backend);
            }
        }
        // Tier 4: Spell language (`>= 430 px`, drops if space needed for Tier 1).
        let lang = ws.spell_language(settings);
        if show_secondary_wide && lang != "off" {
            let need = text_w(c, &lang) + gap + remaining_t1;
            if c.available_width() >= need
                && status_link(
                    c,
                    lang,
                    p.muted,
                    "Spell-check language: change it in Project settings",
                    false,
                )
                .clicked()
            {
                ws.open_project_settings();
            }
        }

        // Tier 1 Active Exceptions: ALWAYS rendered regardless of width (`< 340 px` included).
        if has_restricted {
            let est = chip_est(c, "Restricted", false) + gap;
            remaining_t1 = (remaining_t1 - est).max(0.0);
            if status_chip(
                c,
                p,
                None,
                "Restricted",
                "Restricted project: click to manage trust",
                ChipTone::Warn,
                tight,
            )
            .on_hover_text("Restricted project: external tools and git are disabled. Click to change in Project settings.")
            .clicked()
            {
                ws.open_project_trust_settings();
            }
        }
        if has_chapters_pill {
            let est = chip_est(c, &chapters_text, live_inc) + gap;
            remaining_t1 = (remaining_t1 - est).max(0.0);
            let n = ws.info.config.include_only.len();
            let m = chapters.len();
            let tip = if live_inc {
                format!(
                    "Partial build: {n} of {m} chapters selected (warning: main.tex also has \\includeonly{{…}}). Click to change chapters."
                )
            } else {
                format!(
                    "Partial build: only {n} of {m} chapters are compiled. Click to change or include all chapters."
                )
            };
            let pill = status_chip(
                c,
                p,
                live_inc.then_some(icons::TRIANGLE_ALERT),
                &chapters_text,
                &chapters_text,
                ChipTone::Warn,
                tight,
            )
            .on_hover_text(tip);
            if pill.clicked() {
                ws.menu = if matches!(ws.menu, Some(Menu::Chapters(_))) {
                    None
                } else {
                    Some(Menu::Chapters(pill.rect))
                };
            }
        }
        if has_draft {
            let est = text_w(c, draft_text) + gap;
            remaining_t1 = (remaining_t1 - est).max(0.0);
            if status_link(
                c,
                draft_text.into(),
                p.warn,
                "Figures are drawn as boxes. Click to build normally again.",
                false,
            )
            .clicked()
            {
                ws.set_config(backend, settings, |c| c.draft = false);
            }
        }

        // Tier 4 secondary statuses (`>= 430 px`, only when ample room remains).
        if show_secondary_wide
            && let Some(err) = ws.spelling.checks.grammar.error.clone()
            && c.available_width() >= text_w(c, "Grammar error") + gap + remaining_t1
            && status_link(
                c,
                "Grammar error".into(),
                p.warn,
                &format!("LanguageTool failed: {err}. Click to retry."),
                false,
            )
            .clicked()
        {
            ws.spelling.checks.grammar.error = None;
            ws.spelling.checks.grammar.asked.clear();
            ws.spelling.checks.grammar.generation += 1;
            ws.notice(format!("Retrying grammar check ({err})"), Tone::Info);
        }
        if show_secondary_wide
            && ws.tex_outdated
            && c.available_width() >= text_w(c, "Old TeX Live") + gap + remaining_t1
        {
            c.label(small("Old TeX Live".into(), p.warn))
                .on_hover_text("Some packages may lack newer features");
        }
        if show_secondary_wide {
            match &ws.lsp.state {
                crate::lsp::State::Starting
                    if c.available_width()
                        >= text_w(c, "Starting completion") + 24.0 + gap + remaining_t1 =>
                {
                    let r = c
                        .label(small("Starting completion".into(), p.muted))
                        .on_hover_text("The language server is starting");
                    let ring = Rect::from_center_size(
                        pos2(r.rect.left() - 10.0, r.rect.center().y),
                        vec2(8.0, 8.0),
                    );
                    let t = c.input(|i| i.time) as f32;
                    c.painter().add(egui::Shape::Path(egui::epaint::PathShape::line(
                        (0..=12)
                            .map(|k| {
                                let a = t * std::f32::consts::TAU / 0.8 + k as f32 * 0.4;
                                ring.center() + vec2(a.cos(), a.sin()) * 3.5
                            })
                            .collect(),
                        Stroke::new(1.5, p.muted),
                    )));
                    c.add_space(8.0);
                    c.ctx().request_repaint_after(theme::ANIMATION_FRAME);
                }
                crate::lsp::State::Failed(_)
                    if c.available_width() >= text_w(c, "No completion") + gap + remaining_t1
                        && status_link(
                            c,
                            "No completion".into(),
                            p.muted,
                            "Why is completion off?",
                            false,
                        )
                        .clicked() =>
                {
                    ws.notice("Completion, hover and go to definition come from texlab, which Lemmata downloads the first time it's needed but couldn't start. Check the internet connection, or install texlab yourself (your package manager, or cargo install texlab), then reopen the project.", Tone::Info);
                }
                _ => {}
            }
        }
    });
    changed
}

pub(super) struct StatusLink(egui::Response, bool);

impl StatusLink {
    pub(super) fn clicked(&self) -> bool {
        self.0.clicked() || self.1
    }
}

/// `.status-link`: plain text until hovered or focused, then underlined (`.bad` ones always are).
pub(super) fn status_link(
    ui: &mut Ui,
    text: String,
    color: Color32,
    tip: &str,
    bad: bool,
) -> StatusLink {
    let r = ui.add(
        egui::Label::new(egui::RichText::new(text).size(12.0).color(color)).sense(Sense::click()),
    );
    let keyboard = r.has_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space));
    if bad || r.hovered() || r.has_focus() {
        ui.painter().hline(
            r.rect.x_range(),
            r.rect.bottom() - 1.0,
            Stroke::new(1.0, color),
        );
    }
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    StatusLink(
        r.on_hover_text(tip)
            .on_hover_cursor(egui::CursorIcon::PointingHand),
        keyboard,
    )
}
