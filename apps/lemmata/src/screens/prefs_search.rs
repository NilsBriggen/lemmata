//! Searching Preferences: an index of every app-wide setting (its title, the section it lives in and
//! the words people look it up by), the matcher over it, and the results list the Preferences window
//! shows while the search box has text. The command palette reads the same index, so a setting
//! has one name in both places.

use super::prefs::AppSection;
use crate::theme::{self, Palette};
use crate::widgets;
use eframe::egui::{self, CornerRadius, FontId, RichText, Sense, Ui, pos2, vec2};

/// One setting: where it is and what it is called there.
pub struct Entry {
    pub section: AppSection,
    /// The row's title exactly as Preferences shows it.
    pub title: &'static str,
    /// Other words someone may type for it.
    pub keywords: &'static str,
}

const fn e(section: AppSection, title: &'static str, keywords: &'static str) -> Entry {
    Entry {
        section,
        title,
        keywords,
    }
}

/// Every setting of the app-wide scope, in the order of the window.
pub const INDEX: &[Entry] = &[
    e(
        AppSection::Appearance,
        "Theme",
        "dark light system mode colour color night",
    ),
    e(
        AppSection::Appearance,
        "Editor font",
        "typeface monospace mono plex family",
    ),
    e(
        AppSection::Appearance,
        "Editor text size",
        "font size zoom bigger smaller",
    ),
    e(
        AppSection::Appearance,
        "Line height",
        "spacing leading lines",
    ),
    e(
        AppSection::Appearance,
        "Dark PDF pages",
        "night invert preview pdf dark mode",
    ),
    e(
        AppSection::Appearance,
        "Reduce motion",
        "animation accessibility fade smooth scrolling transitions",
    ),
    e(
        AppSection::Editing,
        "Save",
        "autosave automatically typing manual",
    ),
    e(AppSection::Editing, "Save delay", "autosave pause wait"),
    e(
        AppSection::Editing,
        "Compile",
        "build recompile autosave ctrl+s live preview",
    ),
    e(
        AppSection::Editing,
        "Suggestions while typing",
        "autocomplete completion commands environments labels citations",
    ),
    e(
        AppSection::Editing,
        "Snippets",
        "templates tab expand trigger abbreviation",
    ),
    e(
        AppSection::Editing,
        "Rename matching \\end{…}",
        "begin environment pair",
    ),
    e(
        AppSection::Editing,
        "Close brackets and $ automatically",
        "auto pair parentheses braces dollar",
    ),
    e(
        AppSection::Editing,
        "Code folding",
        "fold sections environments gutter collapse",
    ),
    e(
        AppSection::Editing,
        "Maths preview",
        "math equation render hover formula",
    ),
    e(
        AppSection::Editing,
        "Indentation",
        "tabs spaces indent width",
    ),
    e(
        AppSection::Editing,
        "Wrap long lines",
        "word wrap soft wrapping",
    ),
    e(AppSection::Editing, "Line numbers", "gutter"),
    e(
        AppSection::Editing,
        "Continue \\item on Enter",
        "list itemize enumerate bullet",
    ),
    e(
        AppSection::Language,
        "Spell check",
        "dictionary spelling language words typo",
    ),
    e(
        AppSection::Language,
        "Grammar check",
        "languagetool proofreading prose style",
    ),
    e(
        AppSection::Language,
        "Server address",
        "languagetool url grammar host",
    ),
    e(
        AppSection::Files,
        "Deleted files",
        "trash bin recently deleted recover restore",
    ),
    e(
        AppSection::Tex,
        "TeX installation",
        "latex texlive compiler path engine find folder",
    ),
    e(
        AppSection::Ai,
        "Enable AI assistant",
        "assistant chat model claude gemini codex opencode llm",
    ),
    e(
        AppSection::Ai,
        "External MCP bridge (lemmata mcp)",
        "model context protocol agent tools",
    ),
    e(
        AppSection::Ai,
        "Allow gated tools over external MCP",
        "permissions agent write tools",
    ),
    e(
        AppSection::Ai,
        "Provider profiles",
        "api key model provider openai anthropic ollama endpoint",
    ),
    e(
        AppSection::Privacy,
        "Share for review",
        "relay encrypted link collaborators feedback reviewers",
    ),
    e(
        AppSection::Privacy,
        "Crash reports",
        "telemetry diagnostics privacy send errors",
    ),
    e(
        AppSection::Privacy,
        "Relay address",
        "server url host lemmata-relay self-hosted",
    ),
    e(AppSection::Privacy, "Privacy policy", "data terms legal"),
    e(AppSection::Privacy, "Default relay", "reset server address"),
    e(
        AppSection::Updates,
        "Check for updates automatically",
        "upgrade release version startup",
    ),
    e(
        AppSection::Updates,
        "Beta updates",
        "prerelease preview channel testing",
    ),
    e(
        AppSection::Updates,
        "Current version",
        "check now release about",
    ),
];

/// The position of the setting titled `title` in `INDEX`.
pub fn index_of(title: &str) -> Option<usize> {
    INDEX.iter().position(|e| e.title == title)
}

/// How well `query` fits `e`: `None` if some word of it appears nowhere. Every word must hit the
/// title, its section or its keywords; a title hit counts most, a title that starts with the word more.
fn score(e: &Entry, words: &[String]) -> Option<u32> {
    let title = e.title.to_lowercase();
    let section = e.section.title().to_lowercase();
    let keywords = e.keywords.to_lowercase();
    let mut total = 0;
    for w in words {
        total += if title.starts_with(w.as_str()) {
            8
        } else if title.split_whitespace().any(|t| t.starts_with(w.as_str())) {
            6
        } else if title.contains(w.as_str()) {
            4
        } else if keywords
            .split_whitespace()
            .any(|k| k.starts_with(w.as_str()))
        {
            3
        } else if section.contains(w.as_str()) || keywords.contains(w.as_str()) {
            2
        } else {
            return None;
        };
    }
    Some(total)
}

/// The indices into `INDEX` that `query` finds, best first and in window order among equals.
/// An empty (or blank) query finds nothing.
pub fn search(query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u32, usize)> = INDEX
        .iter()
        .enumerate()
        .filter_map(|(i, e)| score(e, &words).map(|s| (s, i)))
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    hits.into_iter().map(|(_, i)| i).collect()
}

/// The search box, the same 32 px field as the library's.
pub fn field(ui: &mut Ui, p: &Palette, query: &mut String) -> egui::Response {
    widgets::search_input(ui, p, query, "Search settings")
}

/// What the results say above the list.
pub fn summary(query: &str, hits: usize) -> String {
    match hits {
        0 => format!("Nothing matches “{}”.", query.trim()),
        1 => format!("1 setting matches “{}”.", query.trim()),
        n => format!("{n} settings match “{}”.", query.trim()),
    }
}

/// The matches as rows: title, and the section they are in. Returns the index of the clicked one.
pub fn results(ui: &mut Ui, p: &Palette, query: &str) -> Option<usize> {
    let hits = search(query);
    if hits.is_empty() {
        ui.add_space(8.0);
        ui.label(
            RichText::new(
                "No setting has that name. Try a shorter word, such as “font”, “save” or “share”.",
            )
            .size(12.5)
            .color(p.muted),
        );
        return None;
    }
    let mut picked = None;
    for (n, &i) in hits.iter().enumerate() {
        let entry = &INDEX[i];
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
        let label = format!("{}, in {}", entry.title, entry.section.title());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        if r.hovered() {
            ui.painter().rect_filled(
                rect.shrink2(vec2(0.0, 2.0)),
                CornerRadius::same(theme::R_MD),
                p.surface_2,
            );
        }
        let galley = ui.painter().layout_no_wrap(
            entry.title.to_owned(),
            FontId::new(13.5, theme::font::sans_500()),
            p.ink,
        );
        ui.painter()
            .galley(pos2(rect.left() + 10.0, rect.top() + 9.0), galley, p.ink);
        let galley = ui.painter().layout_no_wrap(
            entry.section.title().to_owned(),
            FontId::proportional(12.0),
            p.muted,
        );
        ui.painter()
            .galley(pos2(rect.left() + 10.0, rect.top() + 29.0), galley, p.muted);
        if n + 1 < hits.len() {
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                egui::Stroke::new(1.0, p.border),
            );
        }
        widgets::focus_ring(ui, &r, rect.shrink2(vec2(0.0, 2.0)), p, theme::R_MD);
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            picked = Some(i);
        }
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(query: &str) -> Vec<&'static str> {
        search(query).into_iter().map(|i| INDEX[i].title).collect()
    }

    #[test]
    fn a_blank_query_finds_nothing() {
        assert!(search("").is_empty());
        assert!(search("   ").is_empty());
    }

    #[test]
    fn titles_are_found_whatever_the_case_and_best_first() {
        assert_eq!(titles("DARK")[0], "Dark PDF pages");
        assert_eq!(titles("share")[0], "Share for review");
        assert_eq!(titles("spell")[0], "Spell check");
    }

    #[test]
    fn keywords_and_sections_find_a_setting_too() {
        assert!(titles("autosave").contains(&"Save delay"));
        assert!(titles("languagetool").contains(&"Grammar check"));
        assert!(titles("telemetry").contains(&"Crash reports"));
        // The section's name: everything in Updates.
        let updates = titles("updates");
        assert!(updates.contains(&"Beta updates") && updates.contains(&"Current version"));
    }

    #[test]
    fn every_word_must_match() {
        assert_eq!(titles("beta updates")[0], "Beta updates");
        assert!(titles("beta zzzzqq").is_empty());
        assert!(titles("zzzzqq").is_empty());
    }

    #[test]
    fn a_title_hit_outranks_a_keyword_hit() {
        // "font" is the title of Editor font and only a keyword of Editor text size.
        let t = titles("font");
        let font = t.iter().position(|x| *x == "Editor font").unwrap();
        let size = t.iter().position(|x| *x == "Editor text size").unwrap();
        assert!(font < size, "{t:?}");
    }

    #[test]
    fn the_index_is_unique_and_covers_every_app_section() {
        let mut seen = std::collections::HashSet::new();
        for entry in INDEX {
            assert!(seen.insert(entry.title), "{} is listed twice", entry.title);
        }
        for section in AppSection::ALL {
            assert!(
                INDEX.iter().any(|e| e.section == section),
                "{} has no searchable setting",
                section.title()
            );
        }
    }

    /// The index must not drift from the window: every title is a string in the Preferences code.
    #[test]
    fn every_indexed_title_is_a_row_in_preferences() {
        let source = [
            include_str!("prefs/mod.rs"),
            include_str!("prefs/modal.rs"),
            include_str!("prefs/rows.rs"),
            include_str!("prefs/sections/mod.rs"),
            include_str!("prefs/sections/appearance.rs"),
            include_str!("prefs/sections/editing.rs"),
            include_str!("prefs/sections/language.rs"),
            include_str!("prefs/sections/files.rs"),
            include_str!("prefs/sections/tex.rs"),
            include_str!("prefs/sections/ai.rs"),
            include_str!("prefs/sections/privacy.rs"),
            include_str!("prefs/sections/updates.rs"),
            include_str!("prefs/snippets.rs"),
        ]
        .join("\n");
        for entry in INDEX {
            let literal = format!("\"{}\"", entry.title.replace('\\', "\\\\"));
            assert!(
                source.contains(&literal),
                "{} is not a row in the prefs sources",
                entry.title
            );
        }
    }

    #[test]
    fn the_summary_counts_and_quotes_the_query() {
        assert_eq!(summary(" font ", 0), "Nothing matches “font”.");
        assert_eq!(summary("font", 1), "1 setting matches “font”.");
        assert_eq!(summary("font", 3), "3 settings match “font”.");
    }
}
