//! "What's new" (WhatsNew.svelte, whatsNew.ts): shown once after an update, what people can do now
//! that they couldn't before. Only releases with something worth showing have an entry.

use crate::icons;
use crate::theme::{self, Palette};
use crate::widgets::{self, Button, Kind};
use eframe::egui::{self, FontId, RichText, Ui, vec2};
use std::cmp::Ordering;

pub struct Release {
    pub version: &'static str,
    pub highlights: &'static [(&'static str, &'static str)],
}

/// Newest first.
pub const RELEASES: &[Release] = &[
    Release {
        version: "4.4.0",
        highlights: &[
            (
                "Cite sources without a DOI",
                "Insert citation > Manual entry adds a website, repository, report, book, article, thesis or dataset. Paste a link and it fills in what it says; CITATION.cff or the page title is read only when you click. The entry fits your bibliography tool and is cited at the cursor.",
            ),
            (
                "Your first citation sets up the bibliography",
                "In a project without one, adding the first reference also creates refs.bib and adds biblatex, \\addbibresource and \\printbibliography (or \\bibliography for BibTeX) to the main file. The dialog lists what it adds first.",
            ),
            (
                "A calmer maths preview",
                "In long align or gather blocks the preview shows only the row you're on, at that line. Esc hides it for the formula, Preferences can turn it off, and rows around \\intertext no longer run together.",
            ),
        ],
    },
    Release {
        version: "4.3.0",
        highlights: &[
            (
                "Overleaf-parity workflows & publishing",
                "Zero-friction Overleaf Git sync with OS keyring storage, Zotero collection live-sync, an in-editor Git conflict resolver, Git-aware latexdiff PDF previews, co-author review comments, submission preflight & arXiv 00README.json export, and custom user templates.",
            ),
            (
                "Smarter LaTeX editing, math & tables",
                "Tab-to-accept autocomplete with project-wide package ranking, LaTeX-aware auto-closing and paired-environment rename, macro-aware live math previews, math-safe spreadsheet paste and column alignment, two-tier user/project dictionaries, and Alt+Enter quick fixes.",
            ),
            (
                "Faster navigation, PDF reading & presenter tools",
                "Offline Go to Definition (F12) and Find References (Shift+F12), Back/Forward jump history, unified command palette prefix modes and instant project switch, PDF internal link history and right-click review anchoring, plus presenter monitor swap and live recompile sync.",
            ),
            (
                "Rock-solid builds, SyncTeX & large-thesis speed",
                "Automatic BibTeX/Biber detection, preserved last-good PDF/SyncTeX on failed builds, 2D multi-column & Beamer SyncTeX accuracy, incremental syntax/prose caching for 20k-line files, hardened untrusted-project sandboxing, and over 200 bug fixes.",
            ),
        ],
    },
    Release {
        version: "4.1.0",
        highlights: &[
            (
                "Studio-dark presenter view overhaul",
                "A redesigned presenter console with draggable pane splitters, target-duration countdown and dual-track pacing bar, a collapsible bottom slide filmstrip, Whiteout (W), Freeze (F), and a ? shortcuts sheet.",
            ),
            (
                "Live laser pointer, spotlight and slide pen",
                "Point with a synced red laser (L) or spotlight (S), or draw derivations live in three ink colors (D) with per-slide undo and clear.",
            ),
            (
                "Editable speaker notes & annotated PDF export",
                "Write per-slide speaker notes right in presenter view (or pre-seed from \\note{} and % NOTE:) and export annotated slides—with or without speaker notes—during or after your talk without touching your .tex files.",
            ),
            (
                "Polished viewers and dialogs",
                "Image viewer tabs now show a dedicated Fit/100% toolbar instead of the LaTeX bar, and Keyboard shortcuts, Word count, Report a problem, History diff, What's new, and the update toast have all been refined.",
            ),
        ],
    },
    Release {
        version: "4.0.0",
        highlights: &[
            (
                "A refreshed interface and new icon",
                "Every screen—Library, Workspace, Preferences, dialogs, and panels—has been redesigned with cleaner visual hierarchy, calmer surfaces, and the new Typeset Split icon.",
            ),
            (
                "Guided Welcome & TeX setup",
                "A new four-step setup flow walks through your TeX engine, visual System/Light/Dark theme and typography previews, writing workflow, and first project.",
            ),
            (
                "Faster editing, builds, SyncTeX and Git",
                "Cross-frame editor line caching, zero-idle-CPU background behavior, cached .bib parsing, streaming SyncTeX, fewer build directory walks, and faster Git & History operations.",
            ),
            (
                "Smaller install footprint",
                "Gzip-compressed bundled dictionaries, OS-gated GPU backends, and tuned release profiles cut disk and installer size without removing any features.",
            ),
        ],
    },
    Release {
        version: "3.3.0",
        highlights: &[
            (
                "Build targets in the toolbar",
                "Projects with more than one main file (such as a paper and its slides) get a target switcher right in the toolbar, remembering each target's compiler.",
            ),
            (
                "Notification center and richer logs",
                "Past notices stay in the status bar's notification bell instead of disappearing, and the Raw log tab now scrolls smoothly with search and Copy.",
            ),
            (
                "Stronger Git and presentation tools",
                "The Git panel adds pull/merge/rebase conflict controls, stash, remote branches, and inline diffs. Presentation mode adds blackout (B), jump-to-slide digits, and a slide overview grid (G).",
            ),
            (
                "Safer editing, smarter completion and responsive layout",
                "Project-wide replace asks before overwriting files, texlab diagnostics show exact spans and quick fixes, and compact windows clamp menus and dialogs cleanly.",
            ),
        ],
    },
    Release {
        version: "3.2.0",
        highlights: &[
            (
                "You decide which projects may run programs",
                "The first time you open a folder, Lemmata asks whether you trust its authors. A trusted project builds as before, with its latexmkrc, shell escape and Git. A restricted one is built without running anything from the folder. Change it any time in Project settings.",
            ),
            (
                "Long documents stay quick",
                "Typing in a thesis-sized file, long bibliographies, the outline and project search all do less work per key.",
            ),
            (
                "More in the command palette",
                "Find, Go to line, Next problem, Fold everything and other actions that only had a shortcut are in the palette (Ctrl+Shift+P) too.",
            ),
            (
                "Other languages aren't marked as misspelled",
                "Text in \\foreignlanguage or an otherlanguage environment is left out of spell checking. The window's zoom (Ctrl+plus, Ctrl+minus) is kept for next time.",
            ),
        ],
    },
    Release {
        version: "3.0.0",
        highlights: &[
            (
                "A native app",
                "Lemmata no longer runs inside a web view. It is one program drawn by your graphics card, and the download is about a third smaller.",
            ),
            (
                "Smooth touchpad scrolling",
                "A flick keeps the page moving and slows down after you lift your fingers, and pinching over the PDF zooms the pages, not the window. Ctrl and scroll zooms too.",
            ),
            (
                "Mistakes show as you type",
                "An unclosed brace, a reference to a label that doesn't exist or a citation key that isn't in your bibliography is marked in the editor right away, before you build.",
            ),
            (
                "Your own shortcuts",
                "Open Keyboard shortcuts (F1), click a shortcut's keys and press the ones you want.",
            ),
            (
                "Everything comes along",
                "Your settings, recent projects, library folders and where you were in each project are all still here.",
            ),
        ],
    },
    Release {
        version: "2.0.0",
        highlights: &[
            (
                "Git, built in",
                "Commit, pull and push from the Git panel, switch branches, and clone a project from GitHub, GitLab or Overleaf.",
            ),
            (
                "Review every change",
                "Compare your project with an earlier snapshot and keep or undo each change, or get a PDF with the changes marked.",
            ),
            (
                "Compile without installing TeX",
                "No TeX on this computer? Lemmata can download a small engine and compile right away.",
            ),
            (
                "A template for every occasion",
                "Journal and conference papers, a full thesis, a book, a poster, slides, an exam, a cover letter and more.",
            ),
            (
                "Spell check in many more languages",
                "Besides English, German and French, you can now check Spanish, Italian, Portuguese, Dutch, Polish, Swedish, Danish, Norwegian, Czech, Russian, Ukrainian, Turkish and Greek. Pick one in Preferences and it downloads once.",
            ),
        ],
    },
    Release {
        version: "1.5.0",
        highlights: &[
            (
                "Find references online",
                "Search for papers by title and add them to your bibliography, then tidy it in the bibliography manager.",
            ),
            (
                "Hover to see what you refer to",
                "Point at a reference, citation or figure to see the equation, the paper or the image.",
            ),
            (
                "Comments and TODOs",
                "Leave comments on any part of the text and keep track of your TODOs in one list.",
            ),
            (
                "Grammar checking",
                "Turn on LanguageTool in Preferences to catch grammar mistakes as you write.",
            ),
            (
                "Clearer errors",
                "Many more TeX errors now come with a plain explanation of what went wrong and how to fix it.",
            ),
        ],
    },
];

/// Compares "1.5.2" and "2.0.0-rc.1" style versions; a pre-release comes before its release.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parse = |v: &str| {
        let (main, pre) = match v.split_once('-') {
            Some((m, p)) => (m.to_owned(), Some(p.to_owned())),
            None => (v.to_owned(), None),
        };
        let nums: Vec<u64> = main.split('.').map(|n| n.parse().unwrap_or(0)).collect();
        (nums, pre)
    };
    let ((x, xp), (y, yp)) = (parse(a), parse(b));
    for i in 0..3 {
        let o = x.get(i).unwrap_or(&0).cmp(y.get(i).unwrap_or(&0));
        if o != Ordering::Equal {
            return o;
        }
    }
    match (xp, yp) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        // Numeric parts compare as numbers: rc.10 after rc.9.
        (Some(a), Some(b)) => {
            let key = |s: &str| {
                s.split('.')
                    .map(|p| {
                        p.parse::<u64>()
                            .map_or((1, 0, p.to_owned()), |n| (0, n, String::new()))
                    })
                    .collect::<Vec<_>>()
            };
            key(&a).cmp(&key(&b))
        }
    }
}

/// The releases to show after updating from `last` to `current`: newer than `last`, up to
/// `current`. A pre-release of 2.0.0 already shows 2.0.0's entry, and its final release doesn't
/// show it again.
pub fn releases_since(last: &str, current: &str) -> Vec<&'static Release> {
    let base = |v: &str| v.split('-').next().unwrap_or(v).to_owned();
    RELEASES
        .iter()
        .filter(|r| {
            compare_versions(r.version, &base(last)) == Ordering::Greater
                && compare_versions(r.version, &base(current)) != Ordering::Greater
        })
        .collect()
}

/// The releases to show on this start, if any. `used_before`: someone who already used the app
/// is updating to this version, even when the old one didn't remember its version.
pub fn to_show(last: &str, current: &str, used_before: bool) -> Vec<&'static Release> {
    if last == current {
        return Vec::new();
    }
    let updated = !last.is_empty() || used_before;
    let releases = if updated {
        releases_since(if last.is_empty() { "0.0.0" } else { last }, current)
    } else {
        Vec::new()
    };
    // Unknown previous version: only this release's news, not the whole history.
    if last.is_empty() {
        releases.into_iter().take(1).collect()
    } else {
        releases
    }
}

/// The dialog. Returns true when it was closed.
pub fn show(
    ctx: &egui::Context,
    p: &Palette,
    releases: &[&'static Release],
    version: &str,
) -> bool {
    let mut done = false;
    let subtitle = format!("You're now on version {version}.");
    let r = widgets::modal_with(
        ctx,
        p,
        "What's new in Lemmata",
        Some(&subtitle),
        500.0,
        |ui| {
            let max_h = (ui.ctx().content_rect().height() * 0.6).min(460.0);
            let w = ui.available_width();
            ui.allocate_ui(vec2(w, max_h), |ui| {
                egui::ScrollArea::vertical()
                    .max_height(max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 14.0;
                        for r in releases {
                            section(ui, p, r, releases.len() > 1);
                        }
                    });
            });
        },
        Some(&mut |ui: &mut Ui| {
            if Button::new("Got it")
                .kind(Kind::Primary)
                .show(ui, p)
                .clicked()
            {
                done = true;
            }
        }),
    );
    r.closed || done
}

fn section(ui: &mut Ui, p: &Palette, r: &Release, labelled: bool) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 12.0;
        if labelled {
            let v = r.version.strip_suffix(".0").unwrap_or(r.version);
            egui::Frame::new()
                .fill(p.surface_2)
                .stroke(egui::Stroke::new(1.0, p.border))
                .corner_radius(egui::CornerRadius::same(99))
                .inner_margin(egui::Margin::symmetric(9, 3))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("LEMMATA {v}"))
                            .font(FontId::new(11.0, theme::font::sans_600()))
                            .color(p.muted),
                    );
                });
        }
        for (title, text) in r.highlights {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                egui::Frame::new()
                    .fill(p.accent_soft)
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        icons::show(ui, icons::SPARKLES, 14.0, p.accent);
                    });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(
                        RichText::new(*title)
                            .font(FontId::new(13.5, theme::font::sans_600()))
                            .color(p.ink),
                    );
                    ui.add(egui::Label::new(RichText::new(*text).color(p.muted)).wrap());
                });
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn versions(last: &str, current: &str) -> Vec<&'static str> {
        releases_since(last, current)
            .iter()
            .map(|r| r.version)
            .collect()
    }

    // whatsNew.test.ts
    #[test]
    fn versions_order_and_releases_show_once() {
        assert_eq!(compare_versions("1.5.2", "1.10.0"), Ordering::Less);
        assert_eq!(compare_versions("2.0.0", "2.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("2.0.0-rc.2", "2.0.0"), Ordering::Less);
        assert_eq!(
            compare_versions("2.0.0-rc.10", "2.0.0-rc.9"),
            Ordering::Greater
        );
        assert_eq!(versions("1.4.0", "2.0.0"), ["2.0.0", "1.5.0"]);
        assert_eq!(versions("2.1.3", "3.0.0-rc.1"), ["3.0.0"]);
        assert_eq!(versions("1.5.2", "2.0.0"), ["2.0.0"]);
        assert!(versions("2.0.0", "2.0.1").is_empty());
        assert!(versions("2.0.0", "2.0.0").is_empty());
        assert_eq!(versions("1.5.2", "2.0.0-rc.1"), ["2.0.0"]);
        assert!(versions("2.0.0-rc.1", "2.0.0-rc.2").is_empty());
        assert!(versions("2.0.0-rc.2", "2.0.0").is_empty());
        // A first install sees the welcome, not the news; an old user without a remembered
        // version sees only this release's.
        assert!(to_show("", "2.0.0", false).is_empty());
        assert_eq!(to_show("", "2.0.0", true).len(), 1);
    }

    /// Fixed releases, so the picture doesn't change when the app's version does.
    #[test]
    fn two_releases_labelled() {
        let shown = releases_since("1.4.0", "2.0.0");
        let mut h = crate::testing::harness(theme::LIGHT, move |ui| {
            show(ui.ctx(), &theme::LIGHT, &shown, "2.0.0");
        });
        h.run();
        // Linux CI's software renderer draws the small bullet dots a few pixels differently.
        h.snapshot_options(
            "whats-new-2.0-light",
            &egui_kittest::SnapshotOptions::new()
                .max_failed_pixels(egui_kittest::OsThreshold::new(60).macos(2000).windows(2000)),
        );
    }
}
