//! Unified Settings window: app-wide preferences (Lemmata scope) and per-project settings
//! (`lemmata.toml`, Project scope), plus the user's snippets sub-dialog.

use crate::icons::{self, Icon};
use crate::store::Snippet;
use crate::workspace::project_settings::{ProjectSection, ProjectSettings};
use eframe::egui::{self};
use lemmata_spell::Available;

mod modal;
mod rows;
mod sections;
mod snippets;
#[cfg(test)]
mod tests;

pub use self::modal::show;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    App,
    Project,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AppSection {
    #[default]
    Appearance,
    Editing,
    Language,
    Files,
    Tex,
    Ai,
    Privacy,
    Updates,
}

impl AppSection {
    pub(crate) const ALL: [Self; 8] = [
        Self::Appearance,
        Self::Editing,
        Self::Language,
        Self::Files,
        Self::Tex,
        Self::Ai,
        Self::Privacy,
        Self::Updates,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Editing => "Editing",
            Self::Language => "Language",
            Self::Files => "Files",
            Self::Tex => "TeX",
            Self::Ai => "AI",
            Self::Privacy => "Relay / Privacy",
            Self::Updates => "Updates",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Appearance => icons::SUN,
            Self::Editing => icons::SQUARE_PEN,
            Self::Language => icons::SPARKLES,
            Self::Files => icons::FILES,
            Self::Tex => icons::SIGMA,
            Self::Ai => icons::SPARKLES,
            Self::Privacy => icons::LINK,
            Self::Updates => icons::DOWNLOAD,
        }
    }
}

pub struct Prefs {
    pub scope: Scope,
    pub app_section: AppSection,
    pub project_section: ProjectSection,
    /// What is typed in the search box; results replace the section while it has text.
    pub search: String,
    /// Shown when switching from dirty Project scope to Lemmata scope.
    pub unsaved_prompt: bool,
    /// Close the window once an async project settings save succeeds; false when "Save & switch".
    pub close_after_project_save: bool,
    /// Spell-check languages; the ones not installed are fetched when chosen.
    pub dicts: Vec<Available>,
    pub downloading: Option<String>,
    pub spell_error: Option<String>,
    /// User-global personal dictionary words from `<app_data>/personal.dic`, loaded via `Shell` (`WR-8`).
    pub personal_words: Option<Vec<String>>,
    pub personal_words_open: bool,
    /// True while a personal-dictionary load or remove op is in flight on `Backend`.
    pub personal_words_busy: bool,
    /// Monotonic id for personal-dictionary ops so stale responses are ignored.
    pub personal_words_op: u64,
    pub personal_words_error: Option<String>,
    pub grammar_status: Option<String>,
    pub snippets: Option<Vec<Snippet>>,
    /// Stable monotonic row IDs parallel to `snippets` so deleting a row never shifts `TextEdit` state (`BUG-156`).
    snippet_ids: Vec<u64>,
    next_snippet_id: u64,
    /// Opened for the snippets alone (the palette's "Edit snippets…"): closing them closes all.
    pub only_snippets: bool,
    pub checking_updates: bool,
    pub update_message: Option<String>,
    grammar_url_dirty: bool,
    /// The relay address being typed; `None` while the saved one is shown.
    relay_url_edit: Option<String>,
    /// Why the typed relay address was not taken.
    relay_url_error: Option<String>,
    /// Cached local AI CLI harness detection (`claude`, `gemini`, `codex`, `opencode`).
    pub ai_harnesses: Option<Vec<lemmata_ai::DetectedHarness>>,
    /// Per-profile transient API key input buffer (never persisted to settings.json).
    pub ai_key_inputs: std::collections::HashMap<String, String>,
    /// Per-profile dynamically discovered models (`list_models`).
    pub ai_models: std::collections::HashMap<String, AiModelState>,
    /// Profiles whose `Advanced` settings section is currently expanded.
    pub ai_advanced_open: std::collections::HashSet<String>,
    /// Profiles where the user selected `"Custom model ID…"` in the model dropdown.
    pub ai_custom_model: std::collections::HashSet<String>,
    ai_model_tx: std::sync::mpsc::Sender<AiModelFetchMsg>,
    ai_model_rx: std::sync::mpsc::Receiver<AiModelFetchMsg>,
    pub ai_status_note: Option<String>,
}

type AiModelFetchMsg = (String, String, Result<Vec<lemmata_ai::ModelInfo>, String>);

#[derive(Clone, Debug, Default)]
pub struct AiModelState {
    pub loading: bool,
    pub fetched_sig: Option<String>,
    pub models: Vec<lemmata_ai::ModelInfo>,
    pub error: Option<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        let (ai_model_tx, ai_model_rx) = std::sync::mpsc::channel();
        Self {
            scope: Scope::App,
            app_section: AppSection::Appearance,
            project_section: ProjectSection::Build,
            search: String::new(),
            unsaved_prompt: false,
            close_after_project_save: true,
            dicts: Vec::new(),
            downloading: None,
            spell_error: None,
            personal_words: None,
            personal_words_open: false,
            personal_words_busy: false,
            personal_words_op: 0,
            personal_words_error: None,
            grammar_status: None,
            snippets: None,
            snippet_ids: Vec::new(),
            next_snippet_id: 1,
            only_snippets: false,
            checking_updates: false,
            update_message: None,
            grammar_url_dirty: false,
            relay_url_edit: None,
            relay_url_error: None,
            ai_harnesses: None,
            ai_key_inputs: Default::default(),
            ai_models: Default::default(),
            ai_advanced_open: Default::default(),
            ai_custom_model: Default::default(),
            ai_model_tx,
            ai_model_rx,
            ai_status_note: None,
        }
    }
}

fn spawn_ai_model_fetch(
    st: &mut Prefs,
    ctx: &egui::Context,
    prof: &lemmata_ai::AiProfile,
    sig: String,
    api_key: Option<String>,
) {
    let entry = st.ai_models.entry(prof.id.clone()).or_default();
    if entry.loading {
        return;
    }
    entry.loading = true;
    entry.error = None;
    let tx = st.ai_model_tx.clone();
    let profile = prof.clone();
    let id = prof.id.clone();
    let wake = ctx.clone();
    let queued = crate::jobs::submit(crate::jobs::Lane::Slow, move || {
        let res = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())
            .and_then(|rt| {
                rt.block_on(lemmata_ai::list_models(&profile, api_key.as_deref()))
                    .map_err(|e| e.to_string())
            });
        let _ = tx.send((id, sig, res));
        wake.request_repaint();
    });
    if queued.is_err() {
        // Every slow-lane thread is busy: say so instead of spinning on "loading".
        entry.loading = false;
        entry.error = Some("Too many requests in flight, try again in a moment.".into());
    }
}

impl Prefs {
    /// Opens the section that holds setting `index` of `prefs_search::INDEX` (a palette pick or a
    /// click in the results) and ends any search.
    pub fn jump_to_setting(&mut self, index: usize) {
        if let Some(entry) = crate::screens::prefs_search::INDEX.get(index) {
            self.scope = Scope::App;
            self.app_section = entry.section;
        }
        self.search.clear();
    }

    /// True while the search box has words in it: the window shows results, not a section.
    pub fn searching(&self) -> bool {
        self.scope == Scope::App && !self.search.trim().is_empty()
    }

    /// Starts a new personal-dictionary load or removal op and returns its monotonic op id.
    pub fn begin_personal_words_op(&mut self) -> u64 {
        self.personal_words_op = self.personal_words_op.wrapping_add(1).max(1);
        self.personal_words_busy = true;
        self.personal_words_error = None;
        self.personal_words_op
    }

    /// Applies the result of a personal-dictionary backend op, ignoring stale out-of-order replies.
    pub fn apply_personal_words(&mut self, op: u64, result: Result<Vec<String>, String>) {
        if op != self.personal_words_op {
            return;
        }
        self.personal_words_busy = false;
        match result {
            Ok(words) => {
                self.personal_words = Some(words);
                self.personal_words_error = None;
            }
            Err(e) => {
                self.personal_words_error = Some(e);
            }
        }
    }
}

/// Per-project context passed when a workspace is open.
pub struct ProjectCtx<'a> {
    pub name: &'a str,
    pub trust_key: &'a str,
    pub settings: Option<&'a mut ProjectSettings>,
    pub candidates: &'a [String],
    pub trusted: bool,
    pub was_shell_escape: bool,
}

pub enum Out {
    /// A Lemmata-wide setting changed: save it.
    Changed,
    Close,
    /// Flush pending edits (such as grammar_url) and close.
    CloseAndSave,
    ChooseTex,
    AutoTex,
    Download(String),
    LoadPersonalWords,
    RemovePersonalWord(String),
    TestGrammar,
    CheckUpdates,
    /// A link in Preferences (the relay's privacy policy).
    OpenUrl(String),
    /// User clicked the project scope tab while no project working copy was open yet.
    OpenProjectScope,
    /// User clicked Save (or Save & switch) for the project working copy.
    SaveProject,
    /// User switched from Project scope back to Lemmata scope (clean or discarding edits).
    DiscardProjectAndSwitchApp,
}
