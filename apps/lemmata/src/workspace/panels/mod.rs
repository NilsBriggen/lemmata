//! Left-sidebar tool panels: review comments, TODOs, Git, plus the `SidePanel` switcher that
//! keeps every workspace tool beside the editor without replacing the PDF.
//! History lives in history.rs; Search in search.rs; Problems in pdf/problems.rs.

use crate::backend::Backend;
use crate::theme::{self, Palette};
use crate::workspace::{Workspace, chrome};
use eframe::egui::{self, FontId, Rect, Ui, pos2, vec2};

mod comments;
mod git;
#[cfg(test)]
mod tests;
mod todos;

pub use self::comments::Comments;
pub use self::git::Git;
pub use self::todos::Todos;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidePanel {
    Files,
    Outline,
    Search,
    Problems,
    Git,
    History,
    Comments,
    Todos,
    Ai,
}

impl SidePanel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Outline => "outline",
            Self::Search => "search",
            Self::Problems => "problems",
            Self::Git => "git",
            Self::History => "history",
            Self::Comments => "comments",
            Self::Todos => "todos",
            Self::Ai => "ai",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "outline" => Self::Outline,
            "search" => Self::Search,
            "problems" => Self::Problems,
            "git" => Self::Git,
            "history" => Self::History,
            "comments" => Self::Comments,
            "todos" => Self::Todos,
            "ai" => Self::Ai,
            _ => Self::Files,
        }
    }

    /// Files and Outline use the compact 232 px width; tool panels use 312 px.
    pub fn is_wide(self) -> bool {
        !matches!(self, Self::Files | Self::Outline)
    }
}

/// Quiet sidebar header on `--app` with an uppercase 11 px `faint` title and right actions, sized by
/// `theme::space` (32 px, or 28 px in a short window). The title truncates before it can run under
/// the actions. Returns the remaining rect underneath.
pub(crate) fn side_head(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    right: impl FnOnce(&mut Ui),
) -> Rect {
    let rect = ui.max_rect();
    let height = theme::space::panel_header_h(ui.ctx().content_rect().height());
    let head = Rect::from_min_size(rect.min, vec2(rect.width(), height));
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &title.to_uppercase(),
        0.0,
        egui::TextFormat {
            font_id: FontId::new(11.0, theme::font::sans_600()),
            color: p.faint,
            extra_letter_spacing: 0.77,
            ..Default::default()
        },
    );
    let bounds = Rect::from_min_max(
        pos2(head.left() + theme::space::PANEL_INSET, head.top()),
        pos2(
            head.right() - theme::space::PANEL_ACTIONS_INSET,
            head.bottom(),
        ),
    );
    let mut acts = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bounds)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    acts.spacing_mut().item_spacing.x = theme::space::PANEL_ACTIONS_GAP;
    // Every panel gets the same dock button, rightmost, so the header never differs by panel.
    super::dock::header_button(&mut acts, p);
    right(&mut acts);
    // Where the actions begin (the full width when there are none).
    let cut = acts.min_rect().left();
    let cut = if cut.is_finite() {
        cut - theme::space::XS
    } else {
        bounds.right()
    };
    let mut left = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                bounds.min,
                pos2(cut.clamp(bounds.left(), bounds.right()), bounds.bottom()),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left.add(egui::Label::new(job).truncate());
    Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max)
}

impl Workspace {
    /// Opens a panel in the left sidebar without replacing the PDF pane.
    pub fn open_side(
        &mut self,
        panel: SidePanel,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        self.panels.side_panel = panel;
        self.focus_mode = false;
        settings.sidebar_open = true;
        settings.side_panel = panel.as_str().into();
        match panel {
            SidePanel::Todos => self.load_todos(backend),
            SidePanel::Git => self.load_git(backend),
            SidePanel::History => self.load_history(backend),
            SidePanel::Search => {
                if self.panels.search.is_none() {
                    self.panels.search = Some(Default::default());
                }
                if let Some(s) = &mut self.panels.search {
                    s.focus();
                }
            }
            SidePanel::Files
            | SidePanel::Outline
            | SidePanel::Problems
            | SidePanel::Comments
            | SidePanel::Ai => {}
        }
        true
    }

    pub fn toggle_side(
        &mut self,
        panel: SidePanel,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        if settings.sidebar_open && !self.focus_mode && self.panels.side_panel == panel {
            settings.sidebar_open = false;
            self.panels.comments.draft = None;
            self.panels.comments.want_sidebar = false;
            true
        } else {
            self.open_side(panel, backend, settings)
        }
    }

    /// Draws the active left-sidebar panel into `ui`. Returns true if settings changed.
    pub fn show_side_panel(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &mut crate::store::Settings,
    ) -> bool {
        match self.panels.side_panel {
            SidePanel::Files => chrome::files_panel(ui, p, self, settings, backend),
            SidePanel::Outline => {
                chrome::outline_panel(ui, p, self, backend);
                false
            }
            SidePanel::Search => {
                self.search_panel(ui, p, backend, settings);
                false
            }
            SidePanel::Problems => self.problems_sidebar(ui, p, backend, settings),
            SidePanel::Git => {
                self.git_panel(ui, p, backend, settings);
                false
            }
            SidePanel::History => self.history_panel(ui, p, backend, settings),
            SidePanel::Comments => {
                self.review_panel(ui, p, backend, settings);
                false
            }
            SidePanel::Todos => {
                self.todos_panel(ui, p, backend);
                false
            }
            SidePanel::Ai => self.ai_panel(ui, p, backend, settings),
        }
    }
}
