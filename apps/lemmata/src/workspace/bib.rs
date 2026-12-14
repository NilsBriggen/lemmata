//! The citation picker (CitePicker.svelte), the bibliography manager (BibManager.svelte with
//! bib/manager.ts) and the Zotero flows of App.svelte.

use super::{Notice, NoticeAction, Tone, Workspace};
use crate::backend::{Backend, Msg};
use crate::icons;
use crate::store::{Settings, ZoteroLink};
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind, Size};
use eframe::egui::{
    self, CornerRadius, FontId, Key, Margin, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind,
    Ui, pos2, vec2,
};
use lemmata_bib::Entry;
use lemmata_bib::manage::{Duplicate, Library, ManagedEntry};
use lemmata_bib::search::Hit;
use lemmata_bib::zotero::{Status, ZoteroCollection};
use std::collections::{HashMap, HashSet};

/// Width of a bibliography row's action buttons; the text column leaves exactly this much.
const ACTIONS_W: f32 = 332.0;

// ── bib/manager.ts ─────────────────────────────────────────────────────────────

/// The search's words, lowercased once for all the entries it is matched against.
fn terms(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Entries containing every search word in `hay`.
fn matches(hay: &str, terms: &[String]) -> bool {
    let hay = hay.to_lowercase();
    terms.iter().all(|t| hay.contains(t.as_str()))
}

/// What a search matches an entry against: all its authors, not only the ones shown.
fn haystack(e: &Entry) -> String {
    format!("{} {} {} {} {}", e.key, e.authors, e.names, e.title, e.year)
}

/// Entry indices sorted by key, author or year (newest first); missing values last, case
/// ignored. Each entry's sort key is made once, not once per comparison.
fn sort_entries(entries: &[ManagedEntry], idx: &mut [usize], by: &str) {
    use std::cmp::Reverse;
    let text = |s: &str| (s.is_empty(), s.to_lowercase());
    idx.sort_by_cached_key(|&i| {
        let e = &entries[i].entry;
        let first = match by {
            "author" => (
                e.authors.is_empty(),
                Reverse(String::new()),
                e.authors.to_lowercase(),
            ),
            "year" => (e.year.is_empty(), Reverse(e.year.clone()), String::new()),
            _ => (false, Reverse(String::new()), String::new()),
        };
        (first, text(&e.key))
    });
}

/// One duplicate warning for a bibliography entry: duplicate kind and indices of the other members.
type DuplicateWarning = (&'static str, Vec<usize>);
/// Duplicate warnings indexed by bibliography entry index.
type WarningsByEntry = HashMap<usize, Vec<DuplicateWarning>>;

/// For each entry index, the duplicate groups it is in: the kind and the other members.
fn warnings_by_entry(duplicates: &[Duplicate]) -> WarningsByEntry {
    let mut out: WarningsByEntry = HashMap::new();
    for d in duplicates {
        for &i in &d.entries {
            out.entry(i).or_default().push((
                d.kind,
                d.entries.iter().copied().filter(|&j| j != i).collect(),
            ));
        }
    }
    out
}

/// A key not in `taken` (without case): `key`, `keya`, `keyb`, …, `key2`, `key3`, …
fn free_key(base: &str, taken: &[&str]) -> String {
    let lower: HashSet<String> = taken.iter().map(|k| k.to_lowercase()).collect();
    if !lower.contains(&base.to_lowercase()) {
        return base.to_owned();
    }
    for c in b'a'..=b'z' {
        let key = format!("{base}{}", c as char);
        if !lower.contains(&key.to_lowercase()) {
            return key;
        }
    }
    for n in 2usize.. {
        let key = format!("{base}{n}");
        if !lower.contains(&key.to_lowercase()) {
            return key;
        }
    }
    unreachable!()
}

/// Whether BibTeX would accept the key (`valid_key` in lemmata-bib).
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && !key
            .chars()
            .any(|c| c.is_whitespace() || ",{}\"#%'()=\\".contains(c))
}

// ── The citation picker ────────────────────────────────────────────────────────

/// Caches `lemmata_bib::parse_pasted(query).len()` across frames keyed by `query` (`BUG-161`).
#[derive(Default)]
struct PastedCountCache {
    query: Option<String>,
    count: usize,
    #[cfg(test)]
    parses: usize,
}

impl PastedCountCache {
    fn count(&mut self, query: &str) -> usize {
        if self.query.as_deref() == Some(query) {
            return self.count;
        }
        let count = lemmata_bib::parse_pasted(query).len();
        self.query = Some(query.to_owned());
        self.count = count;
        #[cfg(test)]
        {
            self.parses += 1;
        }
        count
    }
}

#[derive(Default)]
pub struct CitePicker {
    entries: Vec<Entry>,
    files: Vec<String>,
    loading: bool,
    query: String,
    selected: usize,
    picked: Vec<String>,
    add_id: String,
    add_file: String,
    pub(super) adding: bool,
    /// Whether it worked, and what to say.
    add_msg: Option<(bool, String)>,
    online: Option<Vec<Hit>>,
    searching: bool,
    online_error: String,
    pub(super) adding_doi: String,
    zotero: Option<Status>,
    /// Popover listing Better BibTeX collections for linking (`OV-1`).
    collections_open: bool,
    collections_loading: bool,
    collections: Option<Result<Vec<ZoteroCollection>, String>>,
    collections_query: String,
    syncing_collection: bool,
    zotero_msg: Option<(bool, String)>,
    search_id: Option<egui::Id>,
    scroll: bool,
    /// The query and the entries it matched: asked several times a frame.
    found: std::cell::RefCell<Option<(String, Vec<usize>)>>,
    /// Cached count of BibTeX entries parsed from `query` (`BUG-161`).
    pasted: PastedCountCache,
    /// What adding the first reference adds to the main file; empty once it prints a bibliography.
    pub(super) setup: Vec<String>,
    /// The user unticked "Set it up".
    pub(super) skip_setup: bool,
    /// New entries are written for biblatex (else classic BibTeX).
    pub(super) biblatex: bool,
    /// The main file, relative to the project.
    pub(super) main: String,
    /// The hand-made entry form, while it's open.
    pub(crate) manual: Option<ManualForm>,
}

/// "Manual entry": a reference without a DOI or arXiv ID, typed in.
#[derive(Default)]
pub(crate) struct ManualForm {
    pub(crate) m: lemmata_bib::manual::Manual,
    pub(crate) key: String,
    /// The key was typed, so it no longer follows the fields.
    key_edited: bool,
    /// The link the fields were last filled from, and what it filled in.
    url_seen: String,
    filled: lemmata_bib::manual::Prefill,
    pub(super) fetching: bool,
    /// Whether it worked, and what to say.
    pub(super) msg: Option<(bool, String)>,
    pub(super) adding: bool,
}

impl ManualForm {
    /// Fills the fields a new link can tell about, without overwriting what was typed.
    fn follow_url(&mut self) {
        if self.m.url == self.url_seen {
            return;
        }
        self.url_seen = self.m.url.clone();
        let new = lemmata_bib::manual::prefill_from_url(&self.m.url).unwrap_or_default();
        let old = std::mem::replace(&mut self.filled, new.clone());
        for (field, was, now) in [
            (&mut self.m.authors, &old.authors, &new.authors),
            (&mut self.m.title, &old.title, &new.title),
            (&mut self.m.version, &old.version, &new.version),
            (&mut self.m.note, &old.note, &new.note),
        ] {
            if field.is_empty() || field == was {
                *field = now.clone();
            }
        }
        if new.github.is_some() && self.m.source != lemmata_bib::manual::Source::Software {
            self.m.source = lemmata_bib::manual::Source::Software;
        }
        if !self.m.url.trim().is_empty() && self.m.accessed.is_empty() {
            self.m.accessed = chrono::Local::now().format("%Y-%m-%d").to_string();
        }
        if self.m.year.is_empty() && new.github.is_some() {
            self.m.year = chrono::Local::now().format("%Y").to_string();
        }
    }

    /// Takes what a CITATION.cff or a page said, over the guesses from the link.
    pub(super) fn take(&mut self, title: &str, authors: &str, version: &str, year: &str) {
        for (field, v) in [
            (&mut self.m.title, title),
            (&mut self.m.authors, authors),
            (&mut self.m.version, version),
            (&mut self.m.year, year),
        ] {
            if !v.trim().is_empty() {
                *field = v.trim().to_owned();
            }
        }
    }
}

/// The most rows the picker draws; the rest are reached by searching.
const SHOWN: usize = 200;

enum Cite {
    Insert(Vec<String>),
    AddManual,
    /// Ask GitHub for the repository's CITATION.cff: `(owner/repo, ref)`.
    FetchCff(String, String),
    /// Read a web page's title and author.
    FetchPage(String),
    AddBibtex,
    SearchOnline,
    AddHit(String),
    AddReference,
    Zotero,
    LoadCollections,
    LinkCollection(ZoteroCollection, String),
    RefreshCollection,
    UnlinkCollection,
    ToggleAutoSync(bool),
}

impl CitePicker {
    /// `(main file, biblatex)` when adding a reference should also set up the bibliography.
    fn plan(&self) -> Option<(String, bool)> {
        (!self.setup.is_empty() && !self.skip_setup).then(|| (self.main.clone(), self.biblatex))
    }

    fn results(&self) -> Vec<&Entry> {
        let mut found = self.found.borrow_mut();
        if found.as_ref().is_none_or(|(q, _)| *q != self.query) {
            let terms = terms(&self.query);
            let hits = (0..self.entries.len())
                .filter(|&i| {
                    let e = &self.entries[i];
                    matches(&haystack(e), &terms)
                })
                .collect();
            *found = Some((self.query.clone(), hits));
        }
        found.as_ref().map_or_else(Vec::new, |(_, hits)| {
            hits.iter().map(|&i| &self.entries[i]).collect()
        })
    }

    fn toggle(&mut self, key: &str) {
        match self.picked.iter().position(|k| k == key) {
            Some(i) => {
                self.picked.remove(i);
            }
            None => self.picked.push(key.to_owned()),
        }
    }

    fn show(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        linked: Option<&ZoteroLink>,
    ) -> (bool, Option<Cite>) {
        if self.manual.is_some() {
            return self.manual_dialog(ctx, p);
        }
        let mut out = None;
        let manual = false;
        let r = widgets::modal_placed(
            ctx,
            p,
            "Insert citation",
            Some(if manual {
                "Add a source that has no DOI or arXiv ID."
            } else {
                "Search your bibliography by author, title, year or key."
            }),
            700.0,
            true,
            |ui| self.body(ui, p, linked, &mut out),
            None,
        );
        (r.closed, out)
    }

    fn body(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        linked: Option<&ZoteroLink>,
        out: &mut Option<Cite>,
    ) {
        ui.spacing_mut().item_spacing.y = 10.0;
        let zotero_avail = self.zotero.filter(|z| *z != Status::Unavailable);
        if zotero_avail.is_some() || linked.is_some() {
            self.zotero_bar(ui, p, zotero_avail, linked, out);
        }
        let results_len = self.results().len().min(SHOWN);
        // The list keys, while the search box has the focus.
        if self
            .search_id
            .is_some_and(|id| ui.memory(|m| m.has_focus(id)))
        {
            ui.input_mut(|i| {
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    self.selected = (self.selected + 1).min(results_len.saturating_sub(1));
                    self.scroll = true;
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    self.selected = self.selected.saturating_sub(1);
                    self.scroll = true;
                }
            });
            // Ctrl+Enter adds to the selection; Enter inserts.
            let ctrl = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
            let enter = !ctrl && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            if let Some(key) = self.results().get(self.selected).map(|e| e.key.clone()) {
                if ctrl {
                    self.toggle(&key);
                } else if enter {
                    *out = Some(Cite::Insert(if self.picked.is_empty() {
                        vec![key]
                    } else {
                        self.picked.clone()
                    }));
                }
            }
        }
        let before = self.query.clone();
        let r = widgets::text_input(
            ui,
            p,
            &mut self.query,
            "Search by author, title, year or key",
            false,
        );
        ui.ctx()
            .accesskit_node_builder(r.id, |n| n.set_label("Search the bibliography"));
        if self.search_id.is_none() {
            r.request_focus();
        }
        self.search_id = Some(r.id);
        if self.query != before {
            self.selected = 0;
            self.online = None;
            self.online_error.clear();
        }
        self.list(ui, p, out);
        let pasted = self.pasted.count(&self.query);
        if pasted > 0 {
            self.paste_part(ui, p, pasted, out);
        } else if !self.query.trim().is_empty() && !self.loading {
            self.online_part(ui, p, out);
        }
        // .hint
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let muted = |ui: &mut Ui, s: &str| {
                ui.label(RichText::new(s).size(12.0).color(p.muted));
            };
            widgets::kbd(ui, p, "Enter");
            muted(ui, "inserts ·");
            widgets::kbd(ui, p, "Ctrl");
            muted(ui, "+");
            widgets::kbd(ui, p, "Enter");
            muted(ui, "or the checkbox selects several");
            if !self.picked.is_empty() {
                muted(ui, "·");
                let l = ui.add(
                    egui::Label::new(
                        RichText::new(format!("Insert {} selected", self.picked.len()))
                            .size(12.0)
                            .underline()
                            .color(p.accent),
                    )
                    .sense(Sense::click()),
                );
                if l.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    *out = Some(Cite::Insert(self.picked.clone()));
                }
            }
        });
        self.add_form(ui, p, out);
    }

    fn zotero_bar(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        zotero: Option<Status>,
        linked: Option<&ZoteroLink>,
        out: &mut Option<Cite>,
    ) {
        let starting = zotero == Some(Status::Starting);
        ui.add_space(-4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            if let Some(link) = linked {
                widgets::chip(
                    ui,
                    p,
                    Some(icons::LINK),
                    &link.label,
                    widgets::ChipTone::Accent,
                )
                .on_hover_text(format!("Linked Zotero collection: {}", link.label));
                let sync_label = if self.syncing_collection {
                    "Syncing…"
                } else {
                    "Sync now"
                };
                if Button::new(sync_label)
                    .with_icon(icons::REFRESH_CW)
                    .icon_size(13.0)
                    .size(Size::Sm)
                    .enabled(!self.syncing_collection && !starting)
                    .show(ui, p)
                    .on_hover_text("Re-export this Zotero collection into zotero.bib")
                    .clicked()
                {
                    *out = Some(Cite::RefreshCollection);
                }
                let mut auto = link.auto_sync;
                if widgets::checkbox(ui, p, &mut auto, "Auto-sync on open").clicked() {
                    *out = Some(Cite::ToggleAutoSync(auto));
                }
                if Button::new("Change…")
                    .kind(Kind::Ghost)
                    .size(Size::Sm)
                    .enabled(!starting)
                    .on(self.collections_open)
                    .show(ui, p)
                    .clicked()
                {
                    self.collections_open = !self.collections_open;
                    if self.collections_open {
                        *out = Some(Cite::LoadCollections);
                    }
                }
                if Button::new("Unlink")
                    .kind(Kind::Ghost)
                    .size(Size::Sm)
                    .enabled(!self.syncing_collection)
                    .show(ui, p)
                    .clicked()
                {
                    self.collections_open = false;
                    *out = Some(Cite::UnlinkCollection);
                }
            } else if zotero.is_some()
                && Button::new("Link Zotero collection…")
                    .with_icon(icons::LINK)
                    .icon_size(13.0)
                    .size(Size::Sm)
                    .enabled(!starting)
                    .on(self.collections_open)
                    .show(ui, p)
                    .on_hover_text("Link a Zotero collection so zotero.bib stays in sync")
                    .clicked()
            {
                self.collections_open = !self.collections_open;
                if self.collections_open {
                    *out = Some(Cite::LoadCollections);
                }
            }
            if zotero.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if starting {
                        "Zotero is starting…"
                    } else {
                        "Cite from Zotero…"
                    };
                    if Button::new(label)
                        .with_icon(icons::BOOK_OPEN)
                        .size(Size::Sm)
                        .enabled(!starting)
                        .show(ui, p)
                        .on_hover_text("Opens Zotero's citation picker")
                        .clicked()
                    {
                        *out = Some(Cite::Zotero);
                    }
                });
            }
        });
        if self.collections_open {
            egui::Frame::new()
                .fill(p.surface_2)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(theme::R_MD)
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Link Zotero collection")
                                .font(FontId::new(12.5, theme::font::sans_600()))
                                .color(p.ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if Button::icon(icons::X, "Close collection picker")
                                .kind(Kind::Ghost)
                                .size(Size::Sm)
                                .icon_size(13.0)
                                .show_icon(ui, p)
                                .clicked()
                            {
                                self.collections_open = false;
                            }
                            if Button::icon(icons::REFRESH_CW, "Reload collections")
                                .kind(Kind::Ghost)
                                .size(Size::Sm)
                                .icon_size(13.0)
                                .enabled(!self.collections_loading)
                                .show_icon(ui, p)
                                .on_hover_text("Reload collections from Zotero")
                                .clicked()
                            {
                                *out = Some(Cite::LoadCollections);
                            }
                        });
                    });
                    if self.collections_loading {
                        ui.label(
                            RichText::new("Loading collections from Zotero…")
                                .size(12.0)
                                .color(p.muted),
                        );
                    } else if let Some(Err(err)) = &self.collections {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(err).size(12.0).color(p.error));
                            if Button::new("Retry")
                                .size(Size::Sm)
                                .kind(Kind::Ghost)
                                .show(ui, p)
                                .clicked()
                            {
                                *out = Some(Cite::LoadCollections);
                            }
                        });
                    } else if let Some(Ok(cols)) = &self.collections {
                        if cols.is_empty() {
                            ui.label(
                                RichText::new("No collections found in Zotero.")
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        } else {
                            if cols.len() > 6 {
                                widgets::search_input(
                                    ui,
                                    p,
                                    &mut self.collections_query,
                                    "Filter collections…",
                                );
                            }
                            let q = self.collections_query.trim().to_lowercase();
                            let mut items: Vec<(String, ZoteroCollection)> = cols
                                .iter()
                                .map(|c| (c.display_path(cols), c.clone()))
                                .filter(|(path, _)| {
                                    q.is_empty() || path.to_lowercase().contains(&q)
                                })
                                .collect();
                            items.sort_by_key(|a| a.0.to_lowercase());
                            if items.is_empty() {
                                ui.label(
                                    RichText::new(format!(
                                        "No collections match “{}”.",
                                        self.collections_query
                                    ))
                                    .size(12.0)
                                    .color(p.muted),
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("zotero-collections")
                                    .max_height(160.0)
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        for (label, col) in items {
                                            let active = linked.is_some_and(|l| {
                                                l.library_id == col.library_id
                                                    && l.collection_key == col.key
                                            });
                                            if widgets::side_row(
                                                ui,
                                                p,
                                                Some(icons::FOLDER),
                                                None,
                                                &label,
                                                active,
                                                None,
                                            )
                                            .clicked()
                                            {
                                                *out = Some(Cite::LinkCollection(col, label));
                                            }
                                        }
                                    });
                            }
                        }
                    }
                });
        }
        if let Some((ok, msg)) = &self.zotero_msg {
            ui.label(
                RichText::new(msg)
                    .size(12.0)
                    .color(if *ok { p.ok } else { p.error }),
            );
        }
    }

    fn list(&mut self, ui: &mut Ui, p: &Palette, out: &mut Option<Cite>) {
        let max_h = ui.ctx().content_rect().height() * 0.42;
        let all = self.results();
        let more = all.len().saturating_sub(SHOWN);
        let shown: Vec<Entry> = all.into_iter().take(SHOWN).cloned().collect();
        list_frame(ui, p, max_h, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("cite-list")
                .max_height(max_h)
                .min_scrolled_height(80.0f32.min(max_h))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let note = if self.loading {
                        Some("Reading the bibliography…".to_owned())
                    } else if self.entries.is_empty() {
                        Some("No entries yet. Add one by DOI or arXiv ID below.".to_owned())
                    } else if shown.is_empty() {
                        Some(format!("Nothing matches “{}”.", self.query))
                    } else {
                        None
                    };
                    if let Some(n) = note {
                        egui::Frame::new()
                            .inner_margin(Margin::symmetric(12, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.set_min_height(58.0);
                                ui.label(RichText::new(n).color(p.muted));
                            });
                    }
                    for (i, e) in shown.iter().enumerate() {
                        let (rect, row) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::click());
                        row.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, &e.key)
                        });
                        if row.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                            self.selected = i;
                        }
                        if i == self.selected && std::mem::take(&mut self.scroll) {
                            ui.scroll_to_rect(rect, None);
                        }
                        let pt = ui.painter();
                        if i == self.selected {
                            pt.rect_filled(rect, 0, p.accent_soft);
                        }
                        pt.hline(
                            rect.x_range(),
                            rect.bottom() - 0.5,
                            Stroke::new(1.0, p.border),
                        );
                        // The checkbox, then authors, year and the key at the right.
                        let bx = Rect::from_min_size(
                            pos2(rect.left() + 12.0, rect.top() + 9.0),
                            vec2(13.0, 13.0),
                        );
                        let on = self.picked.contains(&e.key);
                        let check = ui.interact(
                            bx.expand(3.0),
                            ui.scope_id().with(("pick", &e.key)),
                            Sense::click(),
                        );
                        check.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::CheckBox,
                                true,
                                on,
                                format!("Select {}", e.key),
                            )
                        });
                        if on {
                            pt.rect_filled(bx, CornerRadius::same(3), p.accent);
                            icons::paint(pt, bx.shrink(2.0), icons::CHECK, p.accent_ink);
                        } else {
                            pt.rect(
                                bx,
                                CornerRadius::same(3),
                                p.surface,
                                Stroke::new(1.0, p.faint),
                                StrokeKind::Inside,
                            );
                        }
                        let x = bx.right() + 8.0;
                        let y = rect.top() + 7.0;
                        let who = if e.authors.is_empty() {
                            "Unknown author"
                        } else {
                            &e.authors
                        };
                        let key_g =
                            pt.layout_no_wrap(e.key.clone(), FontId::monospace(11.0), p.muted);
                        let key_w = key_g.size().x.min((rect.width() * 0.32).max(60.0));
                        let key_x = (rect.right() - 12.0 - key_w).max(x + 80.0);
                        let year_g = (!e.year.is_empty()).then(|| {
                            pt.layout_no_wrap(e.year.clone(), FontId::proportional(13.0), p.muted)
                        });
                        let year_w = year_g.as_ref().map_or(0.0, |yg| yg.size().x + 8.0);
                        let author_max = (key_x - x - year_w - 10.0).max(40.0);
                        let mut author_job = egui::text::LayoutJob::simple_singleline(
                            who.to_owned(),
                            FontId::new(13.0, theme::font::sans_600()),
                            p.ink,
                        );
                        author_job.wrap.max_width = author_max;
                        author_job.wrap.max_rows = 1;
                        author_job.wrap.overflow_character = Some('…');
                        let g = ui.fonts_mut(|f| f.layout_job(author_job));
                        let w = g.size().x.min(author_max);
                        let pt = ui.painter();
                        pt.galley(pos2(x, y), g, p.ink);
                        if let Some(yg) = year_g {
                            let yx = x + w + 8.0;
                            if yx + yg.size().x <= key_x - 6.0 {
                                pt.galley(pos2(yx, y), yg, p.muted);
                            }
                        }
                        let key_clip = pt.with_clip_rect(Rect::from_min_max(
                            pos2(key_x, rect.top()),
                            pos2(rect.right() - 10.0, rect.bottom()),
                        ));
                        key_clip.galley(pos2(key_x, y + 3.0), key_g, p.muted);
                        let title = if e.title.is_empty() {
                            "(no title)"
                        } else {
                            &e.title
                        };
                        let mut title_job = egui::text::LayoutJob::simple_singleline(
                            title.to_owned(),
                            FontId::proportional(12.0),
                            p.muted,
                        );
                        title_job.wrap.max_width = (rect.width() - 24.0).max(40.0);
                        title_job.wrap.max_rows = 1;
                        title_job.wrap.overflow_character = Some('…');
                        let tg = ui.fonts_mut(|f| f.layout_job(title_job));
                        ui.painter().galley(
                            pos2(rect.left() + 12.0, rect.top() + 28.0),
                            tg,
                            p.muted,
                        );
                        if check.clicked() {
                            self.toggle(&e.key);
                        } else if row.clicked() {
                            *out = Some(Cite::Insert(vec![e.key.clone()]));
                        }
                    }
                    if more > 0 {
                        ui.label(
                            RichText::new(format!("{more} more, refine your search."))
                                .color(p.muted),
                        );
                    }
                });
        });
    }

    /// The search box holds BibTeX (pasted from Google Scholar, a publisher or a mail).
    fn paste_part(&mut self, ui: &mut Ui, p: &Palette, n: usize, out: &mut Option<Cite>) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let label = match (self.adding, n) {
                (true, _) => "Adding…".to_owned(),
                (_, 1) => "Add this entry".to_owned(),
                _ => format!("Add these {n} entries"),
            };
            if Button::new(&label)
                .size(Size::Sm)
                .kind(Kind::Primary)
                .enabled(!self.adding)
                .show(ui, p)
                .clicked()
            {
                *out = Some(Cite::AddBibtex);
            }
            ui.label(
                RichText::new(format!(
                    "That looks like BibTeX. It goes into {} (change the file below).",
                    self.add_file
                ))
                .size(11.0)
                .color(p.muted),
            );
        });
        if let Some((ok, text)) = &self.add_msg {
            ui.label(RichText::new(text).color(if *ok { p.ok } else { p.error }));
        }
    }

    fn online_part(&mut self, ui: &mut Ui, p: &Palette, out: &mut Option<Cite>) {
        let few = self.results().len() < 3;
        let q = self.query.trim().to_owned();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let label = if self.searching {
                "Searching…"
            } else {
                "Search online"
            };
            if Button::new(label)
                .size(Size::Sm)
                .kind(if few { Kind::Primary } else { Kind::Default })
                .enabled(!self.searching)
                .show(ui, p)
                .clicked()
            {
                *out = Some(Cite::SearchOnline);
            }
            ui.label(
                RichText::new(format!(
                    "{}Sends “{q}” to Crossref, only when you click.",
                    if few { "Few matches here. " } else { "" }
                ))
                .size(11.0)
                .color(p.muted),
            );
        });
        if !self.online_error.is_empty() {
            ui.label(RichText::new(&self.online_error).color(p.error));
        }
        let Some(hits) = &self.online else { return };
        if hits.is_empty() {
            ui.label(RichText::new(format!("Crossref found nothing for “{q}”.")).color(p.muted));
            return;
        }
        let max_h = ui.ctx().content_rect().height() * 0.28;
        let busy = !self.adding_doi.is_empty();
        list_frame(ui, p, max_h, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("cite-online")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for h in hits {
                        let r = egui::Frame::new()
                            .inner_margin(Margin::symmetric(12, 6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let w = ui.available_width() - 70.0;
                                    ui.allocate_ui_with_layout(
                                        vec2(w, 0.0),
                                        egui::Layout::top_down(egui::Align::Min),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 8.0;
                                                ui.label(
                                                    RichText::new(if h.authors.is_empty() {
                                                        "Unknown author"
                                                    } else {
                                                        &h.authors
                                                    })
                                                    .font(FontId::new(
                                                        13.0,
                                                        theme::font::sans_600(),
                                                    ))
                                                    .color(p.ink),
                                                );
                                                if !h.year.is_empty() {
                                                    ui.label(RichText::new(&h.year).color(p.muted));
                                                }
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(&h.doi)
                                                                .font(FontId::monospace(11.0))
                                                                .color(p.muted),
                                                        );
                                                    },
                                                );
                                            });
                                            let mut t = if h.title.is_empty() {
                                                "(no title)".to_owned()
                                            } else {
                                                h.title.clone()
                                            };
                                            if !h.venue.is_empty() {
                                                t += &format!(" · {}", h.venue);
                                            }
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(t).size(12.0).color(p.muted),
                                                )
                                                .wrap(),
                                            );
                                        },
                                    );
                                    let label = if self.adding_doi == h.doi {
                                        "Adding…"
                                    } else {
                                        "Add"
                                    };
                                    if Button::new(label)
                                        .size(Size::Sm)
                                        .enabled(!busy)
                                        .show(ui, p)
                                        .on_hover_text(format!(
                                            "Adds it to {} and inserts the citation",
                                            self.add_file
                                        ))
                                        .clicked()
                                    {
                                        *out = Some(Cite::AddHit(h.doi.clone()));
                                    }
                                });
                            });
                        let b = r.response.rect;
                        ui.painter().hline(
                            b.x_range(),
                            b.bottom() - 0.5,
                            Stroke::new(1.0, p.border),
                        );
                    }
                });
        });
        ui.label(
            RichText::new(format!(
                "Add puts the reference in {} (change the file below) and inserts the citation.",
                self.add_file
            ))
            .size(11.0)
            .color(p.muted),
        );
    }

    fn add_form(&mut self, ui: &mut Ui, p: &Palette, out: &mut Option<Cite>) {
        let top = ui.cursor().top();
        ui.painter().hline(
            ui.max_rect().x_range(),
            top - 0.5,
            Stroke::new(1.0, p.border),
        );
        ui.add_space(10.0);
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(
            RichText::new("ADD A REFERENCE BY DOI OR ARXIV ID")
                .font(FontId::new(11.0, theme::font::mono_500()))
                .color(p.muted),
        );
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let files = if self.files.is_empty() {
                vec!["refs.bib".to_owned()]
            } else {
                self.files.clone()
            };
            let add_w = 60.0;
            let sel_w = 150.0;
            let w = ui.available_width() - add_w - sel_w - 16.0;
            let mut submit = false;
            ui.allocate_ui(vec2(w, 32.0), |ui| {
                let r = widgets::text_input(
                    ui,
                    p,
                    &mut self.add_id,
                    "10.1038/nature14539 or arXiv:1707.06347",
                    false,
                );
                ui.ctx().accesskit_node_builder(r.id, |n| {
                    n.set_label("Add a reference by DOI or arXiv ID")
                });
                submit = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            });
            let opts: Vec<(&str, &str)> = files.iter().map(|f| (f.as_str(), f.as_str())).collect();
            ui.allocate_ui(vec2(sel_w, 32.0), |ui| {
                widgets::select(ui, p, "Bibliography file", &mut self.add_file, &opts)
            });
            let label = if self.adding { "Looking up…" } else { "Add" };
            let ok = !self.adding && !self.add_id.trim().is_empty();
            if (Button::new(label).enabled(ok).show(ui, p).clicked() || submit) && ok {
                *out = Some(Cite::AddReference);
            }
        });
        if let Some((ok, text)) = &self.add_msg {
            ui.label(RichText::new(text).color(if *ok { p.ok } else { p.error }));
        }
        ui.label(
            RichText::new("Looks the reference up on doi.org. Lemmata goes online for references only when you click.")
                .size(11.0)
                .color(p.muted),
        );
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("No DOI? A website, repository, report or dataset:")
                    .size(12.0)
                    .color(p.muted),
            );
            if Button::icon(icons::SQUARE_PEN, "Manual entry…")
                .size(Size::Sm)
                .kind(Kind::Ghost)
                .show(ui, p)
                .clicked()
            {
                self.manual = Some(ManualForm::default());
            }
        });
        self.setup_banner(ui, p);
    }

    /// "This project has no bibliography yet": what adding the first reference also does.
    fn setup_banner(&mut self, ui: &mut Ui, p: &Palette) {
        if self.setup.is_empty() {
            return;
        }
        egui::Frame::new()
            .fill(p.accent_soft)
            .corner_radius(theme::R_LG)
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 4.0;
                let mut on = !self.skip_setup;
                widgets::checkbox(
                    ui,
                    p,
                    &mut on,
                    &format!(
                        "This project has no bibliography yet. Adding a reference also sets it up in {}:",
                        self.main
                    ),
                );
                self.skip_setup = !on;
                for line in &self.setup {
                    ui.label(
                        RichText::new(line.replace('\n', " "))
                            .font(FontId::monospace(12.0))
                            .color(if on { p.ink_2 } else { p.muted }),
                    );
                }
                if !self.files.iter().any(|f| f == &self.add_file) && self.files.is_empty() {
                    ui.label(
                        RichText::new(format!("and creates {}.", self.add_file))
                            .size(12.0)
                            .color(p.muted),
                    );
                }
            });
    }

    /// "Add a source": the same two-pane dialog as New project. Source types on the left, the
    /// link, fields and preview on the right, and the key, the target file, the bibliography setup
    /// and the buttons in a bar that never scrolls away. Escape goes back to the search.
    fn manual_dialog(&mut self, ctx: &egui::Context, p: &Palette) -> (bool, Option<Cite>) {
        use lemmata_bib::manual::Source;
        let mut out = None;
        let mut closed = false;
        let mut back = false;
        let screen = ctx.content_rect();
        let w = 900.0f32.min(screen.width() - 40.0).max(360.0);
        let h = 640.0f32.min(screen.height() - 40.0).max(380.0);
        let compact = w < 700.0;
        let previous_focus = widgets::modal_focus_enter(ctx, "cite-manual-modal");
        let any_popup_open = egui::Popup::is_any_open(ctx);
        egui::Area::new(egui::Id::unique("cite-manual-backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    0,
                    egui::Color32::from_rgba_unmultiplied(12, 17, 22, 92),
                );
            });
        let area = egui::Area::new(egui::Id::unique("cite-manual-modal"))
            .kind(egui::UiKind::Modal)
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_CENTER)
            .fixed_pos(screen.center());
        let layer = area.layer();
        ctx.memory_mut(|m| m.set_modal_layer(layer));
        let setup = !self.setup.is_empty();
        let resp = area.show(ctx, |ui| {
            let (outer, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            let rad = CornerRadius::same(theme::R_XL);
            ui.painter().add(p.shadow_lg.as_shape(outer, rad));
            ui.painter().rect(
                outer,
                rad,
                p.surface,
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
            let inner = outer.shrink(1.0);
            let foot_h = if setup { 158.0 } else { 120.0 };
            let foot = Rect::from_min_max(pos2(inner.left(), inner.bottom() - foot_h), inner.max);
            let top = Rect::from_min_max(inner.min, pos2(inner.right(), foot.top()));
            ui.painter().rect_filled(
                foot,
                CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: theme::R_XL - 1,
                    se: theme::R_XL - 1,
                },
                p.surface_2,
            );
            ui.painter()
                .hline(foot.x_range(), foot.top() + 0.5, Stroke::new(1.0, p.border));
            let (nav_rect, main_rect) = if compact {
                let nr = Rect::from_min_size(top.min, vec2(top.width(), 88.0));
                (
                    nr,
                    Rect::from_min_max(pos2(top.left(), nr.bottom()), top.max),
                )
            } else {
                let nr = Rect::from_min_size(top.min, vec2(232.0, top.height()));
                (nr, Rect::from_min_max(pos2(nr.right(), top.top()), top.max))
            };
            ui.painter().rect_filled(
                nav_rect,
                CornerRadius {
                    nw: theme::R_XL - 1,
                    ne: if compact { theme::R_XL - 1 } else { 0 },
                    sw: 0,
                    se: 0,
                },
                p.surface_2,
            );
            if compact {
                ui.painter().hline(
                    nav_rect.x_range(),
                    nav_rect.bottom() - 0.5,
                    Stroke::new(1.0, p.border),
                );
            } else {
                ui.painter().vline(
                    nav_rect.right() - 0.5,
                    nav_rect.y_range(),
                    Stroke::new(1.0, p.border),
                );
            }

            // The source types, as New project lists its categories.
            let Some(f) = &mut self.manual else { return };
            let mut nav =
                ui.new_child(egui::UiBuilder::new().max_rect(nav_rect.shrink2(vec2(12.0, 14.0))));
            let title = |ui: &mut Ui, size: f32| {
                ui.label(
                    RichText::new("Add a source")
                        .font(FontId::new(size, theme::font::display()))
                        .color(p.ink),
                );
            };
            if compact {
                nav.spacing_mut().item_spacing.y = 6.0;
                title(&mut nav, 18.0);
                egui::ScrollArea::horizontal()
                    .id_salt("cite-sources-h")
                    .show(&mut nav, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for s in Source::ALL {
                                if Button::new(s.label())
                                    .kind(Kind::Ghost)
                                    .size(Size::Sm)
                                    .on(f.m.source == s)
                                    .show(ui, p)
                                    .clicked()
                                {
                                    f.m.source = s;
                                }
                            }
                        });
                    });
            } else {
                nav.spacing_mut().item_spacing.y = 2.0;
                nav.horizontal(|ui| {
                    ui.add_space(6.0);
                    title(ui, 20.0);
                });
                nav.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Without a DOI or arXiv ID")
                            .size(12.0)
                            .color(p.muted),
                    );
                });
                nav.add_space(10.0);
                for s in Source::ALL {
                    if widgets::side_row(
                        &mut nav,
                        p,
                        Some(source_icon(s)),
                        None,
                        s.label(),
                        f.m.source == s,
                        None,
                    )
                    .clicked()
                    {
                        f.m.source = s;
                    }
                }
            }

            // The link leads, like the search box in New project: it fills in the rest.
            let topbar = Rect::from_min_size(main_rect.min, vec2(main_rect.width(), 56.0));
            let mut tb = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(topbar.shrink2(vec2(16.0, 12.0)))
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            tb.spacing_mut().item_spacing.x = 8.0;
            if Button::icon(icons::X, "Close")
                .kind(Kind::Ghost)
                .size(Size::Md)
                .show_icon(&mut tb, p)
                .clicked()
            {
                closed = true;
            }
            tb.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let lw = ui.available_width();
                ui.allocate_ui(vec2(lw, 32.0), |ui| {
                    let r = widgets::text_input(
                        ui,
                        p,
                        &mut f.m.url,
                        "Paste a link: it fills in what it can",
                        true,
                    );
                    ui.ctx()
                        .accesskit_node_builder(r.id, |n| n.set_label("Link to the source"));
                });
            });
            f.follow_url();

            let content =
                Rect::from_min_max(pos2(main_rect.left(), topbar.bottom()), main_rect.max);
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(content));
            egui::ScrollArea::vertical()
                .id_salt("cite-manual-fields")
                .auto_shrink([false, false])
                .show(&mut cui, |ui| {
                    egui::Frame::NONE
                        .inner_margin(Margin {
                            left: 16,
                            right: 16,
                            top: 0,
                            bottom: 16,
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            self.manual_fields(ui, p, &mut out);
                        });
                });

            // The bar: key and file, the setup, the buttons (Folder name / Location / Create).
            let files = if self.files.is_empty() {
                vec!["refs.bib".to_owned()]
            } else {
                self.files.clone()
            };
            let biblatex = self.biblatex;
            let mut fui =
                ui.new_child(egui::UiBuilder::new().max_rect(foot.shrink2(vec2(18.0, 12.0))));
            fui.spacing_mut().item_spacing.y = 8.0;
            let Some(f) = &mut self.manual else { return };
            let key_before = f.key.clone();
            let add_file = &mut self.add_file;
            fui.columns(2, |cols| {
                cols[0].spacing_mut().item_spacing.y = 4.0;
                widgets::field(&mut cols[0], p, "Citation key", |ui| {
                    widgets::text_input(ui, p, &mut f.key, "key", true)
                });
                cols[1].spacing_mut().item_spacing.y = 4.0;
                let opts: Vec<(&str, &str)> =
                    files.iter().map(|x| (x.as_str(), x.as_str())).collect();
                widgets::field(&mut cols[1], p, "Add to", |ui| {
                    widgets::select(ui, p, "Bibliography file", add_file, &opts)
                });
            });
            if f.key != key_before {
                f.key_edited = true;
            }
            let ready =
                lemmata_bib::manage::valid_key(f.key.trim()) && !f.m.title.trim().is_empty();
            let adding = f.adding;
            let kind = lemmata_bib::manual::entry(&f.m, "k", biblatex)
                .split('{')
                .next()
                .unwrap_or("")
                .to_owned();
            if setup {
                let mut on = !self.skip_setup;
                widgets::checkbox(
                    &mut fui,
                    p,
                    &mut on,
                    &format!("Also set up the bibliography in {}", self.main),
                );
                self.skip_setup = !on;
                let mut what: Vec<String> = self
                    .setup
                    .iter()
                    .map(|l| l.lines().map(str::trim).collect::<Vec<_>>().join(" "))
                    .collect();
                if self.files.is_empty() {
                    what.insert(0, format!("creates {}", self.add_file));
                }
                fui.label(
                    RichText::new(what.join("  ·  "))
                        .font(FontId::monospace(11.5))
                        .color(if on { p.ink_2 } else { p.muted }),
                );
            }
            fui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if Button::new(if adding { "Adding…" } else { "Add and cite" })
                    .kind(Kind::Primary)
                    .enabled(ready && !adding)
                    .show(ui, p)
                    .clicked()
                {
                    out = Some(Cite::AddManual);
                }
                if Button::new("Back").enabled(!adding).show(ui, p).clicked() {
                    back = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let status = if ready {
                        format!(
                            "Entry: {kind} · {}",
                            if biblatex { "biblatex" } else { "BibTeX" }
                        )
                    } else {
                        "A title and a key without spaces are needed.".to_owned()
                    };
                    ui.label(RichText::new(status).size(12.5).color(p.muted));
                });
            });
        });
        resp.response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Dialog, true, "Add a source"));
        if ctx.memory(|m| m.top_modal_layer() == Some(layer))
            && !any_popup_open
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            back = true;
        }
        if back {
            self.manual = None;
        }
        if closed || back {
            widgets::modal_focus_restore(ctx, "cite-manual-modal", previous_focus);
        }
        (closed, out)
    }

    /// The form's body: going online, the fields this source type asks for, and the entry.
    fn manual_fields(&mut self, ui: &mut Ui, p: &Palette, out: &mut Option<Cite>) {
        use lemmata_bib::manual::Field;
        let biblatex = self.biblatex;
        let Some(f) = &mut self.manual else { return };
        ui.spacing_mut().item_spacing.y = 8.0;
        let w = ui.available_width();
        // Going online is a click, and the button says where to.
        let online = if let Some((repo, git_ref)) = f.filled.github.clone() {
            Some((
                "Read CITATION.cff from github.com".to_owned(),
                Cite::FetchCff(repo, git_ref),
            ))
        } else {
            reqwest_free_host(&f.m.url).map(|host| {
                (
                    format!("Read the title from {host}"),
                    Cite::FetchPage(f.m.url.trim().to_owned()),
                )
            })
        };
        if let Some((label, act)) = online {
            ui.horizontal(|ui| {
                let label = if f.fetching {
                    "Asking…".to_owned()
                } else {
                    label
                };
                if Button::icon(icons::EXTERNAL_LINK, &label)
                    .size(Size::Sm)
                    .enabled(!f.fetching)
                    .show(ui, p)
                    .clicked()
                {
                    f.fetching = true;
                    f.msg = None;
                    *out = Some(act);
                }
                ui.label(
                    RichText::new("Goes online only now.")
                        .size(11.0)
                        .color(p.muted),
                );
            });
        }
        if let Some((ok, text)) = &f.msg {
            ui.label(
                RichText::new(text)
                    .size(12.0)
                    .color(if *ok { p.ok } else { p.error }),
            );
        }
        widgets::field(ui, p, "Authors", |ui| {
            widgets::text_input(
                ui,
                p,
                &mut f.m.authors,
                "Doe, Jane; Smith, John; {ACME Lab}",
                false,
            )
        });
        ui.label(
            RichText::new(
                "Separate authors with ;. One word, or a name in {braces}, stays whole (an organisation).",
            )
            .size(11.0)
            .color(p.muted),
        );
        widgets::field(ui, p, "Title", |ui| {
            widgets::text_input(ui, p, &mut f.m.title, "Required", false)
        });
        let s = f.m.source;
        let mut row: Vec<(&str, &mut String, &str)> = Vec::new();
        if s.has(Field::Version) {
            row.push(("Version or commit", &mut f.m.version, "v1.2 or 3f2a1c9"));
        }
        row.push(("Year", &mut f.m.year, "2026"));
        if s.has(Field::Accessed) {
            row.push(("Accessed", &mut f.m.accessed, "YYYY-MM-DD"));
        }
        if s.has(Field::Publisher) {
            row.push(("Publisher", &mut f.m.publisher, "Optional"));
        }
        if s.has(Field::Institution) {
            row.push(("Institution", &mut f.m.institution, "University or lab"));
        }
        if s.has(Field::Journal) {
            row.push(("Journal", &mut f.m.journal, "Journal name"));
        }
        let n = row.len().max(1) as f32;
        let cell = (w - 12.0 * (n - 1.0)) / n;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            for (label, value, hint) in row {
                ui.allocate_ui(vec2(cell, 56.0), |ui| {
                    widgets::field(ui, p, label, |ui| {
                        widgets::text_input(ui, p, value, hint, false)
                    })
                });
            }
        });
        if s.has(Field::PhdThesis) {
            widgets::checkbox(ui, p, &mut f.m.phd, "PhD thesis (else a master's thesis)");
        }
        widgets::field(ui, p, "Note", |ui| {
            widgets::text_input(ui, p, &mut f.m.note, "Optional", false)
        });
        if !f.key_edited {
            f.key = lemmata_bib::manual::suggest_key(&f.m);
        }
        let text = lemmata_bib::manual::entry(&f.m, f.key.trim(), biblatex);
        ui.label(
            RichText::new(if biblatex {
                "Entry (biblatex)"
            } else {
                "Entry (BibTeX)"
            })
            .size(12.0)
            .color(p.muted),
        );
        egui::Frame::new()
            .fill(p.surface_2)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(theme::R_LG)
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(
                    egui::Label::new(
                        RichText::new(&text)
                            .font(FontId::monospace(12.0))
                            .color(p.ink_2),
                    )
                    .wrap(),
                );
            });
    }
}

fn source_icon(s: lemmata_bib::manual::Source) -> crate::icons::Icon {
    use lemmata_bib::manual::Source::*;
    match s {
        Website => icons::EXTERNAL_LINK,
        Software => icons::CODE,
        Report => icons::FILE_TEXT,
        Book => icons::BOOK_OPEN,
        Article => icons::SCROLL_TEXT,
        Thesis => icons::GRADUATION_CAP,
        Dataset => icons::TABLE,
    }
}

/// The host of an http(s) link, for "Read the title from example.org".
fn reqwest_free_host(url: &str) -> Option<String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?.trim();
    (host.contains('.') && !host.contains(char::is_whitespace)).then(|| host.to_owned())
}

/// A bordered list box (`ul` with --border and --r-lg), up to `max_h` tall. The room is given
/// explicitly: a modal's area only offers the height it had last frame, so the list could never grow.
fn list_frame(ui: &mut Ui, p: &Palette, max_h: f32, add: impl FnOnce(&mut Ui)) {
    let w = ui.available_width();
    ui.allocate_ui(vec2(w, max_h + 2.0), |ui| {
        egui::Frame::new()
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(theme::R_LG)
            .inner_margin(Margin::same(1))
            .show(ui, |ui| {
                ui.set_width(w - 2.0);
                add(ui);
            });
    });
}

// ── The bibliography manager ───────────────────────────────────────────────────

pub struct BibManager {
    lib: Option<Library>,
    /// Monotonic generation incremented whenever `lib` is loaded/replaced (`BUG-161`).
    lib_gen: u64,
    pub(super) loading: bool,
    pub(super) busy: bool,
    error: String,
    query: String,
    sort: String,
    show: String,
    /// `file:line` of the entry asking "Delete entry / Keep".
    confirming: String,
    /// Inline confirmation for `"Remove all N uncited…"` (`OV-2`).
    confirm_uncited: bool,
    renaming: Option<(String, String)>,
    expanded: HashSet<String>,
    /// Each row's height when last drawn: a row out of view takes that space without being built.
    heights: std::collections::HashMap<String, f32>,
    /// The rows for (query, show, sort), until the library is read again.
    rows: Option<((String, String, String), Vec<usize>)>,
    /// Cached count of BibTeX entries parsed from `query` (`BUG-161`).
    pasted: PastedCountCache,
    /// Cached `warnings_by_entry(&lib.duplicates)` keyed by `lib_gen` (`BUG-161`).
    warnings_cache: Option<(u64, WarningsByEntry)>,
    #[cfg(test)]
    warnings_builds: usize,
}

enum Manage {
    /// BibTeX from the search box, added to the first .bib file.
    AddBibtex(String),
    Open(String, usize),
    Remove(usize),
    Rename(usize, String),
    /// Clickable chip for a missing cited key -> opens citation picker (`OV-2`).
    FindMissing(String),
    /// `Keep this & merge` on `"doi"`/`"title"` duplicate groups (`OV-2`).
    MergeDuplicates {
        kept: usize,
        discarded: Vec<usize>,
    },
    /// Confirmed bulk removal of all uncited entries (`OV-2`).
    RemoveAllUncited,
}

fn entry_id(e: &ManagedEntry) -> String {
    format!("{}:{}", e.entry.file, e.line)
}

impl BibManager {
    /// Installs a freshly loaded library, precomputing duplicate warnings once per library
    /// generation (`BUG-161`).
    fn set_library(&mut self, lib: Library) {
        self.lib_gen = self.lib_gen.wrapping_add(1);
        let warnings = warnings_by_entry(&lib.duplicates);
        self.warnings_cache = Some((self.lib_gen, warnings));
        #[cfg(test)]
        {
            self.warnings_builds += 1;
        }
        self.lib = Some(lib);
        self.rows = None;
    }

    fn show(&mut self, ctx: &egui::Context, p: &Palette) -> (bool, Option<Manage>) {
        let mut out = None;
        let r = widgets::modal_placed(
            ctx,
            p,
            "Bibliography",
            Some("Every reference in your .bib files, with duplicates and unused entries."),
            880.0,
            false,
            |ui| self.body(ui, p, &mut out),
            None,
        );
        (r.closed, out)
    }

    fn describe(lib: &Library, kind: &str, others: &[usize]) -> String {
        let names = others
            .iter()
            .map(|&j| &lib.entries[j])
            .map(|o| format!("{} ({}:{})", o.entry.key, o.entry.file, o.line))
            .collect::<Vec<_>>()
            .join(", ");
        match kind {
            "key" => format!("Same key as {names}"),
            "doi" => format!("Same DOI as {names}"),
            _ => format!("Same title as {names}"),
        }
    }

    fn body(&mut self, ui: &mut Ui, p: &Palette, out: &mut Option<Manage>) {
        ui.spacing_mut().item_spacing.y = 10.0;
        let Some(lib) = self.lib.take() else {
            if self.loading {
                ui.label(RichText::new("Reading the bibliography…").color(p.muted));
            } else if !self.error.is_empty() {
                ui.label(RichText::new(&self.error).color(p.error));
            }
            return;
        };
        let n = lib.entries.len();
        let uncited = lib.entries.iter().filter(|e| !e.cited).count();
        let plural = |n: usize, one: &str, many: &str| {
            if n == 1 {
                one.to_owned()
            } else {
                many.to_owned()
            }
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            ui.label(
                RichText::new(format!(
                    "{n} {} in {} {} · {} possible {} · {uncited} not cited",
                    plural(n, "entry", "entries"),
                    lib.files.len(),
                    plural(lib.files.len(), "file", "files"),
                    lib.duplicates.len(),
                    plural(lib.duplicates.len(), "duplicate", "duplicates"),
                ))
                .color(p.muted),
            );
            if uncited > 0 {
                if self.confirm_uncited {
                    ui.label(
                        RichText::new(format!(
                            "Remove all {uncited} uncited {}?",
                            plural(uncited, "entry", "entries")
                        ))
                        .size(12.0)
                        .color(p.error),
                    );
                    if Button::new(&format!("Remove {uncited}"))
                        .size(Size::Sm)
                        .kind(Kind::Danger)
                        .enabled(!self.busy)
                        .show(ui, p)
                        .clicked()
                    {
                        *out = Some(Manage::RemoveAllUncited);
                    }
                    if Button::new("Cancel")
                        .size(Size::Sm)
                        .kind(Kind::Ghost)
                        .enabled(!self.busy)
                        .show(ui, p)
                        .clicked()
                    {
                        self.confirm_uncited = false;
                    }
                } else if Button::new(&format!("Remove all {uncited} uncited…"))
                    .size(Size::Sm)
                    .kind(Kind::Ghost)
                    .enabled(!self.busy)
                    .show(ui, p)
                    .clicked()
                {
                    self.confirm_uncited = true;
                    self.confirming.clear();
                    self.renaming = None;
                }
            }
        });
        if !lib.missing.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                ui.label(
                    RichText::new("Cited but not in any .bib file:")
                        .size(13.0)
                        .color(p.error),
                );
                for key in &lib.missing {
                    if widgets::chip_button(
                        ui,
                        p,
                        Some(icons::SEARCH),
                        key,
                        &format!("Find {key}"),
                        widgets::ChipTone::Error,
                    )
                    .on_hover_text(format!(
                        "Open citation picker and search online for “{key}”"
                    ))
                    .clicked()
                    {
                        *out = Some(Manage::FindMissing(key.clone()));
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let w = ui.available_width() - 2.0 * 150.0 - 16.0;
            ui.allocate_ui(vec2(w, 32.0), |ui| {
                let r = widgets::text_input(
                    ui,
                    p,
                    &mut self.query,
                    "Search by author, title, year, key or DOI",
                    false,
                );
                ui.ctx()
                    .accesskit_node_builder(r.id, |n| n.set_label("Search the bibliography"));
            });
            ui.allocate_ui(vec2(150.0, 32.0), |ui| {
                widgets::select(
                    ui,
                    p,
                    "Show",
                    &mut self.show,
                    &[
                        ("all", "All entries"),
                        ("duplicates", "Duplicates"),
                        ("uncited", "Not cited"),
                    ],
                )
            });
            ui.allocate_ui(vec2(150.0, 32.0), |ui| {
                widgets::select(
                    ui,
                    p,
                    "Sort by",
                    &mut self.sort,
                    &[
                        ("key", "Sort by key"),
                        ("author", "Sort by author"),
                        ("year", "Sort by year"),
                    ],
                )
            });
        });
        if !self.error.is_empty() {
            ui.label(RichText::new(&self.error).color(p.error));
        }
        let pasted = self.pasted.count(&self.query);
        if pasted > 0 {
            ui.horizontal(|ui| {
                let label = if pasted == 1 {
                    "Add this entry".to_owned()
                } else {
                    format!("Add these {pasted} entries")
                };
                if Button::new(&label)
                    .size(Size::Sm)
                    .kind(Kind::Primary)
                    .enabled(!self.busy)
                    .show(ui, p)
                    .clicked()
                {
                    *out = Some(Manage::AddBibtex(self.query.trim().to_owned()));
                }
                ui.label(
                    RichText::new("That looks like BibTeX.")
                        .size(11.0)
                        .color(p.muted),
                );
            });
        }
        let warnings = match self.warnings_cache.take() {
            Some((g, w)) if g == self.lib_gen => w,
            _ => {
                #[cfg(test)]
                {
                    self.warnings_builds += 1;
                }
                warnings_by_entry(&lib.duplicates)
            }
        };
        let want = (self.query.clone(), self.show.clone(), self.sort.clone());
        let rows = match self.rows.take() {
            Some((k, rows)) if k == want => rows,
            _ => {
                let terms = terms(&self.query);
                let mut rows: Vec<usize> = (0..n)
                    .filter(|&i| {
                        let e = &lib.entries[i];
                        matches(&format!("{} {}", haystack(&e.entry), e.doi), &terms)
                            && match self.show.as_str() {
                                "duplicates" => warnings.contains_key(&i),
                                "uncited" => !e.cited,
                                _ => true,
                            }
                    })
                    .collect();
                sort_entries(&lib.entries, &mut rows, &self.sort);
                rows
            }
        };
        self.rows = Some((want, rows.clone()));
        let max_h = ui.ctx().content_rect().height() * 0.52;
        list_frame(ui, p, max_h, |ui| {
            egui::ScrollArea::vertical().id_salt("bib-list").max_height(max_h).min_scrolled_height(80.0f32.min(max_h)).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let empty = if n == 0 {
                    Some("No entries yet. Add references from the citation picker.")
                } else if rows.is_empty() {
                    Some("Nothing matches.")
                } else {
                    None
                };
                if let Some(t) = empty {
                    egui::Frame::new().inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height(58.0);
                        ui.label(RichText::new(t).color(p.muted));
                    });
                }
                for (k, &i) in rows.iter().enumerate() {
                    let e = &lib.entries[i];
                    let id = entry_id(e);
                    let ws = warnings.get(&i).map(Vec::as_slice).unwrap_or(&[]);
                    // A library of thousands: a row out of view (and not being edited) isn't laid out.
                    let quiet = !self.expanded.contains(&id)
                        && self.confirming != id
                        && self.renaming.as_ref().is_none_or(|(k, _)| *k != id);
                    if quiet && let Some(&h) = self.heights.get(&id) {
                        let w = ui.available_width();
                        if !ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, vec2(w, h))) {
                            ui.allocate_space(vec2(w, h));
                            continue;
                        }
                    }
                    let r = egui::Frame::new().inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 12.0;
                            let main_w = ui.available_width() - ACTIONS_W - 12.0;
                            ui.allocate_ui_with_layout(vec2(main_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                                ui.set_width(main_w);
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let who = if e.entry.authors.is_empty() { "Unknown author" } else { &e.entry.authors };
                                    ui.label(RichText::new(who).font(FontId::new(13.0, theme::font::sans_600())).color(p.ink));
                                    if !e.entry.year.is_empty() {
                                        ui.label(RichText::new(&e.entry.year).color(p.muted));
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(&e.entry.key).font(FontId::monospace(11.0)).color(p.muted));
                                    });
                                });
                                let title = if e.entry.title.is_empty() { "(no title)" } else { &e.entry.title };
                                ui.add(egui::Label::new(RichText::new(title).size(12.0).color(p.muted)).truncate());
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(RichText::new(format!("{}:{} · {}", e.entry.file, e.line, e.entry.kind)).size(11.0).color(p.muted));
                                    if !e.cited {
                                        widgets::chip(
                                            ui,
                                            p,
                                            None,
                                            "Not cited",
                                            widgets::ChipTone::Neutral,
                                        );
                                    }
                                    for (kind, others) in ws {
                                        let t = match *kind {
                                            "key" => "Duplicate key",
                                            "doi" => "Same DOI",
                                            _ => "Same title",
                                        };
                                        widgets::chip(ui, p, None, t, widgets::ChipTone::Error)
                                            .on_hover_text(Self::describe(&lib, kind, others));
                                    }
                                });
                                for (kind, others) in ws {
                                    ui.label(RichText::new(Self::describe(&lib, kind, others)).size(11.0).color(p.error));
                                }
                                if self.expanded.contains(&id) {
                                    egui::Grid::new(("fields", &id)).num_columns(2).spacing(vec2(10.0, 2.0)).show(ui, |ui| {
                                        for (name, value) in &e.fields {
                                            ui.label(RichText::new(name).font(FontId::monospace(12.0)).color(p.muted));
                                            ui.add(egui::Label::new(RichText::new(value).size(12.0).color(p.ink)).wrap());
                                            ui.end_row();
                                        }
                                    });
                                }
                                if let Some((rid, value)) = &mut self.renaming
                                    && *rid == id
                                {
                                    let mut cancel = false;
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        let mut go = false;
                                        ui.allocate_ui(vec2(180.0, 28.0), |ui| {
                                            let r = widgets::text_input(ui, p, value, "", true);
                                            ui.ctx().accesskit_node_builder(r.id, |n| n.set_label("New key"));
                                            go = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                        });
                                        if Button::new("Rename").size(Size::Sm).enabled(!self.busy).show(ui, p).clicked() || go {
                                            *out = Some(Manage::Rename(i, value.trim().to_owned()));
                                        }
                                        if Button::new("Cancel").size(Size::Sm).kind(Kind::Ghost).show(ui, p).clicked() {
                                            cancel = true;
                                        }
                                        ui.label(RichText::new("Citations in your .tex files are not changed.").size(11.0).color(p.muted));
                                    });
                                    if cancel {
                                        self.renaming = None;
                                    }
                                }
                            });
                            // .actions: one right-aligned line so Open sits in the same column on every row.
                            ui.allocate_ui_with_layout(vec2(ACTIONS_W, 0.0), egui::Layout::right_to_left(egui::Align::Min), |ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if Button::new("Open").size(Size::Sm).show(ui, p).clicked() {
                                    *out = Some(Manage::Open(e.entry.file.clone(), e.line));
                                }
                                let open = self.expanded.contains(&id);
                                if Button::new(if open { "Hide fields" } else { "Fields" }).size(Size::Sm).kind(Kind::Ghost).show(ui, p).clicked() {
                                    if open {
                                        self.expanded.remove(&id);
                                    } else {
                                        self.expanded.insert(id.clone());
                                    }
                                }
                                if ws.iter().any(|w| w.0 == "key")
                                    && Button::new("Rename key…").size(Size::Sm).enabled(!self.busy).show(ui, p).clicked()
                                {
                                    let taken: Vec<&str> = lib.entries.iter().map(|x| x.entry.key.as_str()).collect();
                                    self.renaming = Some((id.clone(), free_key(&e.entry.key, &taken)));
                                    self.confirming.clear();
                                    self.confirm_uncited = false;
                                }
                                let mut merge_others: Vec<usize> = Vec::new();
                                for (kind, others) in ws {
                                    if *kind == "doi" || *kind == "title" {
                                        for &j in others {
                                            if j != i && !merge_others.contains(&j) {
                                                merge_others.push(j);
                                            }
                                        }
                                    }
                                }
                                if !merge_others.is_empty()
                                    && Button::new("Keep this & merge")
                                        .size(Size::Sm)
                                        .enabled(!self.busy)
                                        .show(ui, p)
                                        .on_hover_text("Copy missing fields from duplicate entries into this one, rewrite \\cite keys, and remove duplicates")
                                        .clicked()
                                {
                                    *out = Some(Manage::MergeDuplicates {
                                        kept: i,
                                        discarded: merge_others,
                                    });
                                }
                                if self.confirming == id {
                                    if Button::new(if e.cited { "Delete cited entry" } else { "Delete entry" }).size(Size::Sm).kind(Kind::Danger).enabled(!self.busy).show(ui, p).clicked() {
                                        *out = Some(Manage::Remove(i));
                                    }
                                    if Button::new("Keep").size(Size::Sm).kind(Kind::Ghost).show(ui, p).clicked() {
                                        self.confirming.clear();
                                    }
                                } else {
                                    // Delete lives in the row's "…" menu so it doesn't compete with Open.
                                    let menu_id = egui::Id::unique(("bib-row-menu", &id));
                                    let was_open = ui.ctx().data(|d| d.get_temp::<bool>(menu_id)).unwrap_or(false);
                                    let more = Button::icon(icons::ELLIPSIS, "More actions for this entry")
                                        .size(Size::Sm)
                                        .kind(Kind::Ghost)
                                        .on(was_open)
                                        .enabled(!self.busy)
                                        .show_icon(ui, p)
                                        .on_hover_text("More actions");
                                    let mut open = was_open ^ more.clicked();
                                    if open {
                                        let items = [widgets::MenuItem::new(icons::TRASH, "Delete…").danger()];
                                        match widgets::drop_menu(ui.ctx(), p, menu_id.with("menu"), more.rect, true, &items) {
                                            widgets::MenuResult::Clicked(_) => {
                                                open = false;
                                                self.confirming = id.clone();
                                            }
                                            widgets::MenuResult::Closed => open = false,
                                            widgets::MenuResult::Open => {}
                                        }
                                    }
                                    ui.ctx().data_mut(|d| d.insert_temp(menu_id, open));
                                }
                            });
                        });
                    });
                    self.heights.insert(id.clone(), r.response.rect.height());
                    if k + 1 < rows.len() {
                        let b = r.response.rect;
                        ui.painter().hline(b.x_range(), b.bottom() - 0.5, Stroke::new(1.0, p.border));
                    }
                }
            });
        });
        self.warnings_cache = Some((self.lib_gen, warnings));
        self.lib = Some(lib);
    }
}

// ── Wiring ─────────────────────────────────────────────────────────────────────

impl Workspace {
    /// Opens the citation picker; `search_for` (from a hover card) is looked up online at once.
    pub fn open_cite(&mut self, backend: &Backend, search_for: Option<String>) {
        let mut c = CitePicker {
            loading: true,
            add_file: "refs.bib".into(),
            ..Default::default()
        };
        let online = search_for.is_some();
        c.query = search_for.unwrap_or_default();
        self.overlays.cite = Some(c);
        self.load_cite(backend);
        Workspace::job_async(
            backend,
            |s| async move { s.zotero_status().await },
            |ws, _, z| {
                if let Some(c) = &mut ws.overlays.cite {
                    c.zotero = Some(z);
                }
            },
        );
        if online {
            self.cite_online(backend);
        }
    }

    fn load_cite(&self, backend: &Backend) {
        Workspace::job(
            backend,
            |s| s.bib_entries(),
            |ws, _, r| {
                let Some(c) = &mut ws.overlays.cite else {
                    return;
                };
                c.loading = false;
                match r {
                    Ok(b) => {
                        if let Some(first) = b.files.first()
                            && !b.files.contains(&c.add_file)
                        {
                            c.add_file = first.clone();
                        }
                        c.entries = b.entries;
                        c.found = Default::default();
                        c.files = b.files;
                        c.setup = b.setup;
                        c.biblatex = b.biblatex;
                        c.main = b.main;
                    }
                    Err(e) => c.add_msg = Some((false, e)),
                }
            },
        );
    }

    /// Goes online only on this click, never while typing.
    fn cite_online(&mut self, backend: &Backend) {
        let Some(c) = &mut self.overlays.cite else {
            return;
        };
        c.searching = true;
        c.online_error.clear();
        c.online = None;
        let q = c.query.clone();
        Workspace::job_async(
            backend,
            move |s| async move { s.bib_search_online(q).await },
            |ws, _, r| {
                let Some(c) = &mut ws.overlays.cite else {
                    return;
                };
                c.searching = false;
                match r {
                    Ok(h) => c.online = Some(h),
                    Err(e) => c.online_error = e,
                }
            },
        );
    }

    /// Saves unsaved files (including `.bib`), then runs `then` when the writes are done
    /// (beforeBibChange), so a change on disk doesn't lose them (`BUG-084`).
    fn after_bib_saved(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        then: impl FnOnce(&mut Workspace, &Backend) + 'static,
    ) {
        self.after_saving(backend, settings, then);
    }

    /// A .bib file changed on disk (onBibChanged): read it again, and the citation keys.
    fn bib_changed(&mut self, backend: &Backend, files: &[String]) {
        for f in files {
            self.reload(backend, f);
        }
        self.spawn(backend, |shell| Msg::Info(shell.project_info_cmd()));
    }

    pub(crate) fn insert_citation(&mut self, keys: &[String]) {
        let Some(active) = self.tabs.active.clone() else {
            return;
        };
        if let Some(ed) = self.tabs.editors.get_mut(&active) {
            let before = ed.doc.version;
            ed.insert_citation(keys);
            if ed.doc.version != before {
                ed.mark_reported();
                let delay = self.saves.buffers.autosave_ms;
                self.saves
                    .buffers
                    .edit(&active, std::time::Instant::now(), delay);
            }
        }
    }

    /// Gives the main file what it needs to print a bibliography from `bib` (the first
    /// reference just went in), in its open buffer as one undo step, else on disk.
    fn setup_bibliography(
        &mut self,
        backend: &Backend,
        main: String,
        bib: String,
        biblatex: bool,
        needs_url: bool,
    ) {
        let say = |main: &str, added: &[String]| {
            format!(
                "Set up the bibliography in {main}: added {}.",
                added
                    .iter()
                    .map(|l| l.lines().map(str::trim).collect::<Vec<_>>().join(" "))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        if let Some(ed) = self.tabs.editors.get_mut(&main) {
            if let Some(s) = lemmata_bib::manual::setup(&ed.doc.text(), &bib, biblatex, needs_url) {
                ed.doc.replace_all(&s.text);
                ed.mark_reported();
                let delay = self.saves.buffers.autosave_ms;
                self.saves
                    .buffers
                    .edit(&main, std::time::Instant::now(), delay);
                self.notice(say(&main, &s.added), Tone::Ok);
            }
            return;
        }
        Workspace::job(
            backend,
            move |s| s.bib_setup(bib, needs_url),
            move |ws, b, r| match r {
                Ok(Some(done)) => {
                    ws.notice(say(&done.main, &done.added), Tone::Ok);
                    ws.bib_changed(b, &[]);
                }
                Ok(None) => {}
                Err(e) => ws.notice(
                    format!("The reference is in, but the bibliography couldn't be set up: {e}"),
                    Tone::Error,
                ),
            },
        );
    }

    pub(super) fn bib_dialogs(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &mut Settings,
    ) -> bool {
        let mut settings_changed = false;
        if let Some(c) = &mut self.overlays.cite {
            let linked = settings.zotero_link(&self.root).cloned();
            let (closed, act) = c.show(ctx, p, linked.as_ref());
            if closed {
                self.overlays.cite = None;
                if let Some(ed) = self.active_editor() {
                    ed.refocus = true;
                }
            }
            match act {
                None => {}
                Some(Cite::Insert(keys)) => {
                    self.overlays.cite = None;
                    self.insert_citation(&keys);
                }
                Some(Cite::SearchOnline) => self.cite_online(backend),
                Some(Cite::AddHit(doi)) => {
                    let Some(c) = &mut self.overlays.cite else {
                        return settings_changed;
                    };
                    c.adding_doi = doi.clone();
                    c.online_error.clear();
                    let file = c.add_file.clone();
                    let plan = c.plan();
                    self.after_bib_saved(backend, settings, move |ws, b| {
                        Workspace::job_async(
                            b,
                            move |s| async move { s.bib_add_reference(doi, file).await },
                            |ws, b, r| {
                                let Some(c) = &mut ws.overlays.cite else {
                                    return;
                                };
                                c.adding_doi.clear();
                                match r {
                                    Ok(a) => {
                                        ws.overlays.cite = None;
                                        ws.bib_changed(b, std::slice::from_ref(&a.file));
                                        ws.insert_citation(&[a.key]);
                                        if let Some((main, biblatex)) = plan {
                                            ws.setup_bibliography(b, main, a.file, biblatex, false);
                                        }
                                    }
                                    Err(e) => c.online_error = e,
                                }
                            },
                        );
                        let _ = ws;
                    });
                }
                Some(Cite::AddReference) => {
                    let Some(c) = &mut self.overlays.cite else {
                        return settings_changed;
                    };
                    c.adding = true;
                    c.add_msg = None;
                    let (id, file) = (c.add_id.trim().to_owned(), c.add_file.clone());
                    let plan = c.plan();
                    self.after_bib_saved(backend, settings, move |_, b| {
                        Workspace::job_async(
                            b,
                            move |s| async move { s.bib_add_reference(id, file).await },
                            |ws, b, r| {
                                let Some(c) = &mut ws.overlays.cite else {
                                    return;
                                };
                                c.adding = false;
                                match r {
                                    Ok(a) => {
                                        c.add_msg =
                                            Some((true, format!("Added {} to {}.", a.key, a.file)));
                                        c.add_id.clear();
                                        c.query = a.key;
                                        c.selected = 0;
                                        c.search_id = None;
                                        ws.bib_changed(b, std::slice::from_ref(&a.file));
                                        if let Some((main, biblatex)) = plan {
                                            ws.setup_bibliography(
                                                b,
                                                main,
                                                a.file.clone(),
                                                biblatex,
                                                false,
                                            );
                                        }
                                        ws.load_cite(b);
                                    }
                                    Err(e) => c.add_msg = Some((false, e)),
                                }
                            },
                        );
                    });
                }
                Some(Cite::AddBibtex) => {
                    let Some(c) = &mut self.overlays.cite else {
                        return settings_changed;
                    };
                    c.adding = true;
                    c.add_msg = None;
                    let (text, file) = (c.query.trim().to_owned(), c.add_file.clone());
                    let plan = c.plan();
                    self.after_bib_saved(backend, settings, move |_, b| {
                        Workspace::job(
                            b,
                            move |s| s.bib_add_bibtex(text, file),
                            |ws, b, r| {
                                let Some(c) = &mut ws.overlays.cite else {
                                    return;
                                };
                                c.adding = false;
                                match r {
                                    Ok(added) => {
                                        let keys: Vec<_> =
                                            added.iter().map(|a| a.key.as_str()).collect();
                                        c.add_msg =
                                            Some((true, format!("Added {}.", keys.join(", "))));
                                        c.query =
                                            keys.first().copied().unwrap_or_default().to_owned();
                                        c.selected = 0;
                                        c.search_id = None;
                                        let files: Vec<String> =
                                            added.into_iter().map(|a| a.file).collect();
                                        ws.bib_changed(b, &files);
                                        if let (Some((main, biblatex)), Some(f)) =
                                            (plan, files.first())
                                        {
                                            ws.setup_bibliography(
                                                b,
                                                main,
                                                f.clone(),
                                                biblatex,
                                                false,
                                            );
                                        }
                                        ws.load_cite(b);
                                    }
                                    Err(e) => c.add_msg = Some((false, e)),
                                }
                            },
                        );
                    });
                }
                Some(Cite::AddManual) => {
                    let Some(c) = &mut self.overlays.cite else {
                        return settings_changed;
                    };
                    let plan = c.plan();
                    let (biblatex, main, file) = (c.biblatex, c.main.clone(), c.add_file.clone());
                    let Some(f) = &mut c.manual else {
                        return settings_changed;
                    };
                    f.adding = true;
                    f.msg = None;
                    let key = f.key.trim().to_owned();
                    let text = lemmata_bib::manual::entry(&f.m, &key, biblatex);
                    // Classic BibTeX needs the url package for \url.
                    let needs_url = !biblatex && text.contains("\\url{");
                    self.after_bib_saved(backend, settings, move |_, b| {
                        Workspace::job(
                            b,
                            move |s| s.bib_add_manual(text, key, file),
                            move |ws, b, r| match r {
                                Ok(a) => {
                                    ws.overlays.cite = None;
                                    ws.bib_changed(b, std::slice::from_ref(&a.file));
                                    ws.insert_citation(std::slice::from_ref(&a.key));
                                    if plan.is_some() || needs_url {
                                        ws.setup_bibliography(b, main, a.file, biblatex, needs_url);
                                    }
                                }
                                Err(e) => {
                                    if let Some(f) =
                                        ws.overlays.cite.as_mut().and_then(|c| c.manual.as_mut())
                                    {
                                        f.adding = false;
                                        f.msg = Some((false, e));
                                    }
                                }
                            },
                        );
                    });
                }
                Some(Cite::FetchCff(repo, git_ref)) => Workspace::job_async(
                    backend,
                    move |s| async move { s.bib_cff(repo, git_ref).await },
                    |ws, _, r| {
                        let Some(f) = ws.overlays.cite.as_mut().and_then(|c| c.manual.as_mut())
                        else {
                            return;
                        };
                        f.fetching = false;
                        f.msg = Some(match r {
                            Ok(Some(c)) => {
                                f.take(&c.title, &c.authors, &c.version, &c.year);
                                (true, "Filled in from the repository's CITATION.cff.".into())
                            }
                            Ok(None) => (
                                false,
                                "This repository has no CITATION.cff; the fields come from the link."
                                    .into(),
                            ),
                            Err(e) => (false, e),
                        });
                    },
                ),
                Some(Cite::FetchPage(url)) => Workspace::job_async(
                    backend,
                    move |s| async move { s.bib_page(url).await },
                    |ws, _, r| {
                        let Some(f) = ws.overlays.cite.as_mut().and_then(|c| c.manual.as_mut())
                        else {
                            return;
                        };
                        f.fetching = false;
                        f.msg = Some(match r {
                            Ok((title, _)) if title.is_empty() => {
                                (false, "The page has no title to use.".into())
                            }
                            Ok((title, author)) => {
                                f.take(&title, &author, "", "");
                                (true, "Filled in from the page.".into())
                            }
                            Err(e) => (false, e),
                        });
                    },
                ),
                Some(Cite::Zotero) => {
                    self.overlays.cite = None;
                    self.cite_from_zotero(backend);
                }
                Some(Cite::LoadCollections) => {
                    if let Some(c) = &mut self.overlays.cite {
                        c.collections_loading = true;
                        c.collections = None;
                    }
                    Workspace::job_async(
                        backend,
                        |s| async move { s.zotero_collections().await },
                        |ws, _, res| {
                            if let Some(c) = &mut ws.overlays.cite {
                                c.collections_loading = false;
                                c.collections = Some(res);
                            }
                        },
                    );
                }
                Some(Cite::LinkCollection(col, label)) => {
                    let auto_sync = settings
                        .zotero_link(&self.root)
                        .is_some_and(|l| l.auto_sync);
                    let link = ZoteroLink {
                        library_id: col.library_id,
                        collection_key: col.key.clone(),
                        label,
                        auto_sync,
                    };
                    settings.set_zotero_link(&self.root, link);
                    settings_changed = true;
                    if let Some(c) = &mut self.overlays.cite {
                        c.collections_open = false;
                        c.collections_query.clear();
                    }
                    self.sync_zotero_collection(backend, col.library_id, col.key, true);
                }
                Some(Cite::RefreshCollection) => {
                    if let Some(link) = settings.zotero_link(&self.root).cloned() {
                        self.sync_zotero_collection(
                            backend,
                            link.library_id,
                            link.collection_key,
                            true,
                        );
                    }
                }
                Some(Cite::UnlinkCollection) => {
                    if settings.remove_zotero_link(&self.root).is_some() {
                        settings_changed = true;
                    }
                    if let Some(c) = &mut self.overlays.cite {
                        c.zotero_msg = Some((true, "Unlinked Zotero collection.".into()));
                    }
                }
                Some(Cite::ToggleAutoSync(auto_sync)) => {
                    if let Some(mut link) = settings.zotero_link(&self.root).cloned() {
                        link.auto_sync = auto_sync;
                        settings.set_zotero_link(&self.root, link);
                        settings_changed = true;
                    }
                }
            }
        }
        let Some(m) = &mut self.overlays.bib_manager else {
            return settings_changed;
        };
        let (closed, act) = m.show(ctx, p);
        let entry = match &act {
            Some(Manage::Remove(i) | Manage::Rename(i, _)) => {
                m.lib.as_ref().map(|l| l.entries[*i].clone())
            }
            _ => None,
        };
        let merge_args = match &act {
            Some(Manage::MergeDuplicates { kept, discarded }) => m.lib.as_ref().and_then(|l| {
                let k = l.entries.get(*kept)?;
                let disc: Vec<(String, String, usize)> = discarded
                    .iter()
                    .filter_map(|&j| l.entries.get(j))
                    .map(|d| (d.entry.file.clone(), d.entry.key.clone(), d.line))
                    .collect();
                (!disc.is_empty()).then_some((
                    k.entry.file.clone(),
                    k.entry.key.clone(),
                    k.line,
                    disc,
                ))
            }),
            _ => None,
        };
        let uncited_args = match &act {
            Some(Manage::RemoveAllUncited) => m.lib.as_ref().map(|l| {
                let targets: Vec<(String, String, usize)> = l
                    .entries
                    .iter()
                    .filter(|e| !e.cited)
                    .map(|e| (e.entry.file.clone(), e.entry.key.clone(), e.line))
                    .collect();
                let mut files: Vec<String> = targets.iter().map(|(f, _, _)| f.clone()).collect();
                files.sort();
                files.dedup();
                (targets, files)
            }),
            _ => None,
        };
        if let Some(Manage::Rename(_, value)) = &act
            && !valid_key(value)
        {
            m.error = "A key can't be empty or contain spaces, commas, braces or quotes.".into();
            return settings_changed;
        }
        if closed {
            self.overlays.bib_manager = None;
        }
        match (act, entry) {
            (Some(Manage::AddBibtex(text)), _) => {
                let file = match &self.overlays.bib_manager {
                    Some(m) => m.lib.as_ref().and_then(|l| l.files.first().cloned()),
                    None => None,
                }
                .unwrap_or_else(|| "refs.bib".into());
                if let Some(m) = &mut self.overlays.bib_manager {
                    m.query.clear();
                }
                self.bib_change(backend, settings, move |s| {
                    s.bib_add_bibtex(text, file)
                        .map(|a| a.into_iter().map(|a| a.file).collect())
                });
            }
            (Some(Manage::Open(file, line)), _) => {
                self.overlays.bib_manager = None;
                self.goto(backend, &file, line);
            }
            (Some(Manage::FindMissing(key)), _) => {
                self.overlays.bib_manager = None;
                self.open_cite(backend, Some(key));
            }
            (Some(Manage::Remove(_)), Some(e)) => {
                self.bib_change(backend, settings, move |s| {
                    s.bib_remove_entry(e.entry.file, e.entry.key, e.line)
                });
            }
            (Some(Manage::Rename(_, value)), Some(e)) => {
                self.bib_change(backend, settings, move |s| {
                    s.bib_rename_key(e.entry.file, e.entry.key, e.line, value)
                });
            }
            (Some(Manage::MergeDuplicates { .. }), _) => {
                if let Some((kept_file, kept_key, kept_line, discarded)) = merge_args {
                    if let Some(m) = &mut self.overlays.bib_manager {
                        m.busy = true;
                        m.error.clear();
                    }
                    let snap_label = format!("Before merging duplicates into {kept_key}");
                    self.after_bib_saved(backend, settings, move |_, b| {
                        Workspace::job(
                            b,
                            move |s| {
                                let _ = s.history_snapshot(snap_label);
                                s.bib_merge_duplicates(kept_file, kept_key, kept_line, discarded)
                            },
                            |ws, b, r| {
                                match r {
                                    Ok(res) => {
                                        ws.bib_changed(b, &res.changed_files);
                                        ws.load_history(b);
                                        if let Some(m) = &mut ws.overlays.bib_manager {
                                            m.confirming.clear();
                                            m.confirm_uncited = false;
                                            m.renaming = None;
                                        }
                                        let dup_s =
                                            if res.removed_entries == 1 { "" } else { "s" };
                                        let cite_s = if res.rewritten_citations == 1 {
                                            ""
                                        } else {
                                            "s"
                                        };
                                        ws.notice(
                                            format!(
                                                "Merged {} duplicate{dup_s} and updated {} citation{cite_s}.",
                                                res.removed_entries, res.rewritten_citations
                                            ),
                                            Tone::Ok,
                                        );
                                    }
                                    Err(e) => {
                                        if let Some(m) = &mut ws.overlays.bib_manager {
                                            m.error = e;
                                        }
                                    }
                                }
                                ws.load_library(b);
                            },
                        );
                    });
                }
            }
            (Some(Manage::RemoveAllUncited), _) => {
                if let Some((targets, files)) = uncited_args
                    && !targets.is_empty()
                {
                    if let Some(m) = &mut self.overlays.bib_manager {
                        m.busy = true;
                        m.error.clear();
                    }
                    let count = targets.len();
                    let snap_label = format!(
                        "Before removing {count} uncited {}",
                        if count == 1 { "entry" } else { "entries" }
                    );
                    self.after_bib_saved(backend, settings, move |_, b| {
                        Workspace::job(
                            b,
                            move |s| {
                                let _ = s.history_snapshot(snap_label);
                                s.bib_remove_entries(targets).map(|n| (n, files))
                            },
                            |ws, b, r| {
                                match r {
                                    Ok((removed, files)) => {
                                        ws.bib_changed(b, &files);
                                        ws.load_history(b);
                                        if let Some(m) = &mut ws.overlays.bib_manager {
                                            m.confirming.clear();
                                            m.confirm_uncited = false;
                                            m.renaming = None;
                                        }
                                        ws.notice(
                                            format!(
                                                "Removed {removed} uncited {}.",
                                                if removed == 1 { "entry" } else { "entries" }
                                            ),
                                            Tone::Ok,
                                        );
                                    }
                                    Err(e) => {
                                        if let Some(m) = &mut ws.overlays.bib_manager {
                                            m.error = e;
                                        }
                                    }
                                }
                                ws.load_library(b);
                            },
                        );
                    });
                }
            }
            _ => {}
        }
        settings_changed
    }

    /// Triggers a one-time automatic Zotero collection sync on project open when enabled (`OV-1`).
    pub(super) fn maybe_auto_sync_zotero(&mut self, backend: &Backend, settings: &Settings) {
        if self.zotero_auto_synced {
            return;
        }
        self.zotero_auto_synced = true;
        let Some(link) = settings
            .zotero_link(&self.root)
            .filter(|l| l.auto_sync)
            .cloned()
        else {
            return;
        };
        self.sync_zotero_collection(backend, link.library_id, link.collection_key, false);
    }

    fn sync_zotero_collection(
        &mut self,
        backend: &Backend,
        library_id: u64,
        collection_key: String,
        manual: bool,
    ) {
        if let Some(c) = &mut self.overlays.cite {
            c.syncing_collection = true;
            c.zotero_msg = None;
        }
        Workspace::job_async(
            backend,
            move |s| async move { s.zotero_sync_collection(library_id, collection_key).await },
            move |ws, b, r| {
                if let Some(c) = &mut ws.overlays.cite {
                    c.syncing_collection = false;
                }
                match r {
                    Ok(res) => {
                        if res.changed {
                            ws.bib_changed(b, &[lemmata_shell::bib::ZOTERO_BIB.to_owned()]);
                            ws.build_soon(false, false);
                        }
                        if ws.overlays.cite.is_some() {
                            ws.load_cite(b);
                        }
                        if ws.overlays.bib_manager.is_some() {
                            ws.load_library(b);
                        }
                        let summary = if res.changed {
                            format!(
                                "Synced {} {} from Zotero.",
                                res.entry_count,
                                if res.entry_count == 1 {
                                    "entry"
                                } else {
                                    "entries"
                                }
                            )
                        } else {
                            format!(
                                "Zotero collection is up to date ({} {}).",
                                res.entry_count,
                                if res.entry_count == 1 {
                                    "entry"
                                } else {
                                    "entries"
                                }
                            )
                        };
                        if let Some(c) = &mut ws.overlays.cite {
                            c.zotero_msg = Some((true, summary.clone()));
                        }
                        if res.large_warning {
                            ws.notice(
                                format!(
                                    "Zotero collection exported {} entries (> {}). Large .bib files can slow down LaTeX builds.",
                                    res.entry_count,
                                    lemmata_shell::bib::ZOTERO_LARGE_THRESHOLD
                                ),
                                Tone::Info,
                            );
                        }
                        if !res.linked {
                            ws.push_notice(
                                Notice::new(
                                    "Your document doesn't load zotero.bib yet.",
                                    Tone::Info,
                                )
                                .action(NoticeAction::LinkZotero),
                            );
                        } else if manual && !res.large_warning {
                            ws.notice(summary, if res.changed { Tone::Ok } else { Tone::Info });
                        }
                    }
                    Err(e) => {
                        if let Some(c) = &mut ws.overlays.cite {
                            c.zotero_msg = Some((false, e.clone()));
                        }
                        if manual {
                            ws.notice(e, Tone::Error);
                        } else {
                            ws.notice(format!("Zotero auto-sync skipped: {e}"), Tone::Info);
                        }
                    }
                }
            },
        );
    }

    pub fn open_bib_manager(&mut self, backend: &Backend, settings: &Settings) {
        self.overlays.bib_manager = Some(BibManager {
            lib: None,
            lib_gen: 0,
            loading: true,
            busy: false,
            error: String::new(),
            query: String::new(),
            sort: "key".into(),
            show: "all".into(),
            confirming: String::new(),
            confirm_uncited: false,
            renaming: None,
            expanded: HashSet::new(),
            heights: Default::default(),
            rows: None,
            pasted: PastedCountCache::default(),
            warnings_cache: None,
            #[cfg(test)]
            warnings_builds: 0,
        });
        // Line numbers must match what is on disk.
        self.after_bib_saved(backend, settings, |ws, b| ws.load_library(b));
    }

    fn load_library(&self, backend: &Backend) {
        Workspace::job(
            backend,
            |s| s.bib_library(),
            |ws, _, r| {
                let Some(m) = &mut ws.overlays.bib_manager else {
                    return;
                };
                m.loading = false;
                m.busy = false;
                match r {
                    Ok(l) => m.set_library(l),
                    Err(e) => m.error = e,
                }
            },
        );
    }

    fn bib_change(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        run: impl FnOnce(&lemmata_shell::Shell) -> Result<Vec<String>, String> + Send + 'static,
    ) {
        let Some(m) = &mut self.overlays.bib_manager else {
            return;
        };
        m.busy = true;
        m.error.clear();
        self.after_bib_saved(backend, settings, move |_, b| {
            Workspace::job(b, run, |ws, b, r| {
                match r {
                    Ok(paths) => {
                        ws.bib_changed(b, &paths);
                        if let Some(m) = &mut ws.overlays.bib_manager {
                            m.confirming.clear();
                            m.renaming = None;
                        }
                    }
                    Err(e) => {
                        if let Some(m) = &mut ws.overlays.bib_manager {
                            m.error = e;
                        }
                    }
                }
                // Lines moved (or the entry was stale): show what is on disk now.
                ws.load_library(b);
            });
        });
    }

    pub(super) fn cite_from_zotero(&mut self, backend: &Backend) {
        self.notice("Choose references in Zotero's picker…", Tone::Info);
        Workspace::job_async(
            backend,
            |s| async move { s.zotero_pick().await },
            |ws, b, r| match r {
                Ok(keys) if keys.is_empty() => {}
                Ok(keys) => {
                    ws.insert_citation(&keys);
                    // The citation must be on disk before zotero.bib is written for it.
                    for p in ws.saves.buffers.unsaved() {
                        ws.saves.no_build.insert(p.clone());
                        // The default settings only set the retry delay of a write already under way.
                        ws.write(b, &p, &Settings::default());
                    }
                    ws.saves
                        .after_writes
                        .push(Box::new(|ws, b| ws.sync_zotero(b, false)));
                }
                Err(e) => ws.notice(e, Tone::Error),
            },
        );
    }

    /// Writes zotero.bib for the cited keys; `report` shows a summary even when all went well.
    pub fn sync_zotero(&mut self, backend: &Backend, report: bool) {
        Workspace::job_async(
            backend,
            |s| async move { s.zotero_sync().await },
            move |ws, b, r| match r {
                Ok(r) => {
                    ws.bib_changed(b, &[lemmata_shell::bib::ZOTERO_BIB.to_owned()]);
                    if !r.linked {
                        ws.push_notice(
                            Notice::new("Your document doesn't load zotero.bib yet.", Tone::Info)
                                .action(NoticeAction::LinkZotero),
                        );
                    } else if !r.missing.is_empty() {
                        ws.notice(
                            format!("Not in Zotero: {}.", r.missing.join(", ")),
                            Tone::Error,
                        );
                    } else if report {
                        let s = if r.written == 1 { "" } else { "s" };
                        ws.notice(
                            format!("zotero.bib has {} reference{s}.", r.written),
                            Tone::Info,
                        );
                    }
                    ws.build_soon(false, false);
                }
                Err(e) => ws.notice(e, Tone::Error),
            },
        );
    }

    /// "Add it": loads zotero.bib in the main file.
    pub(super) fn link_zotero(&mut self, backend: &Backend, settings: &Settings) {
        let main = self.info.main.clone();
        self.after_saving(backend, settings, move |_, b| {
            Workspace::job(
                b,
                |s| s.zotero_link(),
                move |ws, b, r| match r {
                    Ok(()) => {
                        ws.reload(b, &main);
                        ws.build_soon(false, false);
                    }
                    Err(e) => ws.notice(e, Tone::Error),
                },
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(key: &str, authors: &str, year: &str, title: &str) -> ManagedEntry {
        ManagedEntry {
            entry: Entry {
                key: key.into(),
                kind: "misc".into(),
                title: title.into(),
                authors: authors.into(),
                names: authors.into(),
                year: year.into(),
                file: "refs.bib".into(),
                line: 1,
            },
            line: 1,
            doi: String::new(),
            fields: Default::default(),
            cited: false,
        }
    }

    // bib/manager.test.ts
    #[test]
    fn filters_sorts_and_finds_keys() {
        let list = [
            e("b", "Zed", "2001", "Graphs"),
            e("a", "", "", "Nothing"),
            e("c", "Abe", "2020", "Proofs"),
        ];
        let hay = |x: &ManagedEntry| {
            format!(
                "{} {} {} {}",
                x.entry.key, x.entry.authors, x.entry.title, x.entry.year
            )
        };
        assert_eq!(
            list.iter()
                .filter(|x| matches(&hay(x), &terms("Abe 2020")))
                .count(),
            1
        );
        assert!(list.iter().all(|x| matches(&hay(x), &terms(""))));
        let sorted = |by: &str| {
            let mut idx = vec![0, 1, 2];
            sort_entries(&list, &mut idx, by);
            idx.iter()
                .map(|&i| list[i].entry.key.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(sorted("key"), ["a", "b", "c"]);
        assert_eq!(sorted("author"), ["c", "b", "a"]);
        assert_eq!(sorted("year"), ["c", "b", "a"]);
        let w = warnings_by_entry(&[Duplicate {
            kind: "doi",
            value: "x".into(),
            entries: vec![0, 2],
        }]);
        assert_eq!(w[&0], [("doi", vec![2])]);
        assert!(!w.contains_key(&1));
        assert_eq!(free_key("k", &["K", "ka"]), "kb");
        let mut shown = e("s", "Schulman et al.", "2017", "Proximal policy");
        shown.entry.names = "Schulman, John and Wolski, Filip and Dhariwal, Prafulla".into();
        assert!(matches(&haystack(&shown.entry), &terms("wolski dhariwal")));
        assert!(valid_key("smith2020a"));
        assert!(!valid_key("bad key") && !valid_key(""));
    }

    #[test]
    fn cite_picker_long_key_and_authors_stay_within_row() {
        use egui_kittest::kittest::Queryable;
        let p = theme::LIGHT;
        let mut picker = CitePicker {
            entries: vec![Entry {
                key: "very_long_citation_key_2026_extremely_descriptive_identifier".into(),
                kind: "article".into(),
                title: "A Very Long Research Paper Title That Should Ellipsize On One Line Without Overflowing".into(),
                authors: "Alpha, Alice; Beta, Bob; Gamma, Grace; Delta, David; Epsilon, Eve".into(),
                names: String::new(),
                year: "2026".into(),
                file: "refs.bib".into(),
                line: 1,
            }],
            files: vec!["refs.bib".into()],
            ..Default::default()
        };
        let mut h = egui_kittest::Harness::builder()
            .with_size([900.0, 560.0])
            .with_context_setup(move |ctx| {
                theme::install_fonts(ctx);
                theme::apply(ctx, &p);
            })
            .build_ui(move |ui| {
                let _ = picker.show(ui.ctx(), &p, None);
            });
        h.run_steps(3);
        let screen = h.ctx.content_rect();
        let close_r = h.get_by_label("Close").rect();
        assert!(
            close_r.top() >= screen.top() && close_r.bottom() <= screen.bottom(),
            "CitePicker escaped 900x560: {close_r:?} vs {screen:?}"
        );
    }

    #[test]
    fn after_bib_saved_writes_dirty_bib_once_without_retry_deadline() {
        // BUG-084: after_bib_saved must delegate directly to after_saving without an extra
        // pre-write loop that hits `in_flight` and schedules a spurious 50 ms retry autosave.
        let tmp = crate::testing::tempdir().unwrap();
        let proj = tmp.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(proj.join("refs.bib"), "@misc{a, title={Old}}\n").unwrap();

        let dirs = crate::store::Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        let ctx = egui::Context::default();
        let backend = Backend::new(ctx, &dirs);
        let project = backend.next_project();
        let analysis = backend
            .shell
            .open_project(project, proj.to_string_lossy().into_owned(), true)
            .unwrap();
        let mut ws = Workspace::open(analysis, &dirs, &backend, true, project, true);
        let settings = Settings::default();

        let edited = "@misc{a, title={New}}\n";
        ws.tabs.editors.insert(
            "refs.bib".into(),
            crate::editor::view::Editor::new(edited, false),
        );
        ws.saves
            .buffers
            .loaded("refs.bib", "@misc{a, title={Old}}\n");
        ws.saves
            .buffers
            .edit("refs.bib", std::time::Instant::now(), 0);

        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran2 = ran.clone();
        ws.after_bib_saved(&backend, &settings, move |_, _| {
            ran2.store(true, std::sync::atomic::Ordering::SeqCst);
        });

        assert!(ws.saves.in_flight.contains("refs.bib"));
        assert!(
            ws.saves.buffers.next_deadline().is_none(),
            "BUG-084: single write must not schedule a spurious retry autosave deadline"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ws.writing() || !ws.saves.after_writes.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for refs.bib save"
            );
            while let Ok(msg) = backend.rx.try_recv() {
                ws.on_msg(&backend, &settings, msg);
            }
            if !ws.writing() && !ws.saves.after_writes.is_empty() {
                for then in std::mem::take(&mut ws.saves.after_writes) {
                    then(&mut ws, &backend);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            std::fs::read_to_string(proj.join("refs.bib")).unwrap(),
            edited
        );
    }

    #[test]
    fn pasted_count_and_warnings_caches_avoid_per_frame_recomputation() {
        // BUG-161: `CitePicker` and `BibManager` cache `parse_pasted` counts by query and
        // `warnings_by_entry` by library generation across frames.
        let mut cache = PastedCountCache::default();
        let bib1 = "@article{k1, title={One}, author={Ada}, year={2024}}";
        let bib2 = "@article{k1, title={One}}\n@book{k2, title={Two}}";
        assert_eq!(cache.count("plain search"), 0);
        assert_eq!(cache.count("plain search"), 0);
        assert_eq!(cache.parses, 1);
        assert_eq!(cache.count(bib1), 1);
        assert_eq!(cache.count(bib1), 1);
        assert_eq!(cache.count(bib1), 1);
        assert_eq!(cache.parses, 2);
        assert_eq!(cache.count(bib2), 2);
        assert_eq!(cache.parses, 3);

        // Render `CitePicker` across 5 frames with pasted BibTeX: only 1 parse_pasted call total!
        let p = theme::LIGHT;
        let picker = CitePicker {
            query: bib1.into(),
            files: vec!["refs.bib".into()],
            ..Default::default()
        };
        let mut h = crate::testing::cpu_harness_state(
            [900.0, 560.0],
            p,
            move |ui, state| {
                let _ = state.show(ui.ctx(), &p, None);
            },
            picker,
        );
        h.run_steps(5);
        assert_eq!(
            h.state().pasted.parses,
            1,
            "BUG-161: CitePicker must parse pasted BibTeX once per distinct query, not twice per frame"
        );

        // Render `BibManager` across 5 frames: `warnings_by_entry` and `parse_pasted` run once!
        let make_lib = || Library {
            files: vec!["refs.bib".into()],
            entries: vec![
                e("dup", "Ada", "2024", "Same"),
                e("dup", "Ada", "2024", "Same"),
            ],
            duplicates: vec![Duplicate {
                kind: "key",
                value: "dup".into(),
                entries: vec![0, 1],
            }],
            missing: Vec::new(),
        };
        let mut mgr = BibManager {
            lib: None,
            lib_gen: 0,
            loading: false,
            busy: false,
            error: String::new(),
            query: bib1.into(),
            sort: "key".into(),
            show: "all".into(),
            confirming: String::new(),
            confirm_uncited: false,
            renaming: None,
            expanded: HashSet::new(),
            heights: Default::default(),
            rows: None,
            pasted: PastedCountCache::default(),
            warnings_cache: None,
            warnings_builds: 0,
        };
        mgr.set_library(make_lib());
        assert_eq!(mgr.warnings_builds, 1);

        let mut h2 = crate::testing::cpu_harness_state(
            [960.0, 620.0],
            p,
            move |ui, state| {
                let _ = state.show(ui.ctx(), &p);
            },
            mgr,
        );
        h2.run_steps(5);
        assert_eq!(
            h2.state().pasted.parses,
            1,
            "BUG-161: BibManager must cache parse_pasted across frames"
        );
        assert_eq!(
            h2.state().warnings_builds,
            1,
            "BUG-161: BibManager must reuse cached warnings_by_entry across frames"
        );

        // Replacing the library bumps `lib_gen` and recomputes warnings once.
        h2.state_mut().set_library(make_lib());
        h2.run_steps(3);
        assert_eq!(h2.state().warnings_builds, 2);
    }

    #[test]
    fn ov1_cite_picker_zotero_link_sync_toggle_and_unlink() {
        use egui_kittest::kittest::Queryable;
        let p = theme::LIGHT;

        // 1. Unlinked state: clicking "Link Zotero collection…" opens popover & emits LoadCollections,
        // and clicking a loaded collection emits LinkCollection.
        let mut h = crate::testing::cpu_harness_state(
            [900.0, 560.0],
            p,
            move |ui, (picker, last): &mut (CitePicker, Option<Cite>)| {
                let (_, action) = picker.show(ui.ctx(), &p, None);
                if action.is_some() {
                    *last = action;
                }
            },
            (
                CitePicker {
                    files: vec!["refs.bib".into()],
                    zotero: Some(Status::Ready),
                    ..Default::default()
                },
                None,
            ),
        );
        h.run_steps(2);
        h.get_by_label("Link Zotero collection…").click();
        h.run_steps(2);
        assert!(matches!(h.state().1, Some(Cite::LoadCollections)));
        assert!(h.state().0.collections_open);

        h.state_mut().1 = None;
        h.state_mut().0.collections_loading = false;
        h.state_mut().0.collections = Some(Ok(vec![ZoteroCollection {
            library_id: 1,
            key: "ABCD1234".into(),
            name: "Thesis".into(),
            parent_key: None,
        }]));
        h.run_steps(2);
        h.get_by_label("Thesis").click();
        h.run_steps(2);
        assert!(matches!(
            &h.state().1,
            Some(Cite::LinkCollection(c, _)) if c.key == "ABCD1234" && c.library_id == 1
        ));

        // 2. Linked state: Sync now, Auto-sync on open toggle, and Unlink emit expected actions.
        let link = crate::store::ZoteroLink {
            library_id: 1,
            collection_key: "ABCD1234".into(),
            label: "Thesis".into(),
            auto_sync: true,
        };
        let mut h2 = crate::testing::cpu_harness_state(
            [900.0, 560.0],
            p,
            move |ui, (picker, last): &mut (CitePicker, Option<Cite>)| {
                let (_, action) = picker.show(ui.ctx(), &p, Some(&link));
                if action.is_some() {
                    *last = action;
                }
            },
            (
                CitePicker {
                    files: vec!["refs.bib".into()],
                    zotero: Some(Status::Ready),
                    ..Default::default()
                },
                None,
            ),
        );
        h2.run_steps(2);
        h2.get_by_label("Sync now").click();
        h2.run_steps(2);
        assert!(matches!(h2.state().1, Some(Cite::RefreshCollection)));

        h2.state_mut().1 = None;
        h2.get_by_label("Auto-sync on open").click();
        h2.run_steps(2);
        assert!(matches!(h2.state().1, Some(Cite::ToggleAutoSync(false))));

        h2.state_mut().1 = None;
        h2.get_by_label("Unlink").click();
        h2.run_steps(2);
        assert!(matches!(h2.state().1, Some(Cite::UnlinkCollection)));
    }

    #[test]
    fn ov2_bib_manager_missing_chips_merge_duplicates_and_remove_uncited() {
        use egui_kittest::kittest::Queryable;
        let p = theme::LIGHT;
        let mut e0 = e("alpha2025", "Ada", "2025", "Shared Title");
        e0.doi = "10.1000/test".into();
        e0.line = 1;
        let mut e1 = e("alpha2025b", "Ada", "2025", "Shared Title");
        e1.doi = "10.1000/test".into();
        e1.line = 6;
        let lib = Library {
            files: vec!["refs.bib".into()],
            entries: vec![e0, e1],
            duplicates: vec![Duplicate {
                kind: "doi",
                value: "10.1000/test".into(),
                entries: vec![0, 1],
            }],
            missing: vec!["missing2026".into()],
        };
        let mut mgr = BibManager {
            lib: None,
            lib_gen: 0,
            loading: false,
            busy: false,
            error: String::new(),
            query: String::new(),
            sort: "key".into(),
            show: "all".into(),
            confirming: String::new(),
            confirm_uncited: false,
            renaming: None,
            expanded: HashSet::new(),
            heights: Default::default(),
            rows: None,
            pasted: PastedCountCache::default(),
            warnings_cache: None,
            warnings_builds: 0,
        };
        mgr.set_library(lib);

        let mut h = crate::testing::cpu_harness_state(
            [960.0, 640.0],
            p,
            move |ui, (state, last): &mut (BibManager, Option<Manage>)| {
                let (_, action) = state.show(ui.ctx(), &p);
                if action.is_some() {
                    *last = action;
                }
            },
            (mgr, None),
        );
        h.run_steps(3);

        // 1. Clicking a missing key chip emits FindMissing.
        h.get_by_label("Find missing2026").click();
        h.run_steps(2);
        assert!(matches!(
            &h.state().1,
            Some(Manage::FindMissing(k)) if k == "missing2026"
        ));

        // 2. Clicking "Keep this & merge" on the first DOI duplicate emits MergeDuplicates.
        h.state_mut().1 = None;
        h.get_all_by_label("Keep this & merge")
            .next()
            .expect("Keep this & merge button")
            .click();
        h.run_steps(2);
        assert!(matches!(
            &h.state().1,
            Some(Manage::MergeDuplicates { kept: 0, discarded }) if discarded == &[1]
        ));

        // 3. Clicking "Remove all 2 uncited…" prompts confirmation, then emits RemoveAllUncited.
        h.state_mut().1 = None;
        h.get_by_label("Remove all 2 uncited…").click();
        h.run_steps(2);
        assert!(h.state().0.confirm_uncited);
        assert!(h.state().1.is_none());
        h.get_by_label("Remove 2").click();
        h.run_steps(2);
        assert!(matches!(h.state().1, Some(Manage::RemoveAllUncited)));
    }
}
