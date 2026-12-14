//! What the app remembers between runs: settings, recently opened projects and the library's
//! folders. Settings keep tauri-plugin-store's file and format (`settings.json` in the config folder,
//! `{"settings": {…}}`), so an existing install keeps its settings.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Tauri's bundle identifier; the config, data and cache folders are named after it.
pub const IDENTIFIER: &str = "dev.briggen.lemmata";

pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

impl Dirs {
    /// The folders Tauri used, so files from the Tauri app are found.
    pub fn system() -> Self {
        let base = |d: Option<PathBuf>| d.unwrap_or_else(std::env::temp_dir).join(IDENTIFIER);
        Self {
            config: base(dirs::config_dir()),
            data: base(dirs::data_dir()),
            cache: base(dirs::cache_dir()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snippet {
    pub trigger: String,
    /// Text to insert; `${}` or `${name}` marks a tab stop.
    pub body: String,
    pub description: String,
}

/// Machine-local link from a project to a Zotero / Better BibTeX collection (`OV-1`).
/// Kept in `settings.json` (keyed by canonical project path via [`trust_key`]) rather than
/// committed `lemmata.toml` so co-authors' local Zotero library IDs never churn Git.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroLink {
    #[serde(alias = "library_id")]
    pub library_id: u64,
    #[serde(alias = "collection_key")]
    pub collection_key: String,
    pub label: String,
    #[serde(default, alias = "auto_sync")]
    pub auto_sync: bool,
}

/// App-wide settings. Project-specific options live in lemmata.toml instead.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// "system", "light" or "dark".
    pub theme: String,
    pub font_size: f64,
    /// Delay after the last keystroke before saving; 0 saves only on Ctrl+S.
    pub autosave_ms: f64,
    /// Compile after every save, or only with Ctrl+S or an explicit Recompile.
    pub auto_compile: bool,
    pub auto_close: bool,
    /// Enter on a `\item` line inside a list inserts the next `\item`.
    #[serde(default)]
    pub auto_item: bool,
    pub autocomplete: bool,
    pub env_sync: bool,
    pub folding: bool,
    /// The rendered preview above maths while the caret is in it.
    #[serde(default = "yes")]
    pub math_preview: bool,
    pub word_wrap: bool,
    /// One indentation level: 2, 4 or 8 spaces, or "tab".
    pub indent: Value,
    /// "plex" (bundled look), "system" or a font family name.
    pub font_family: String,
    pub line_height: f64,
    pub check_for_updates: bool,
    /// Also offer beta releases (GitHub pre-releases from the beta branch) as updates.
    pub beta_updates: bool,
    /// A TeX bin folder chosen during onboarding.
    pub tex_dir: Option<String>,
    pub pdf_dark: bool,
    /// "split", "editor" or "pdf".
    pub layout: String,
    pub sidebar_open: bool,
    pub sidebar_width: f64,
    /// Width of tool panels (Search, Problems, Git, History, Comments, To-dos) in the sidebar.
    #[serde(default = "default_tool_sidebar_width")]
    pub tool_sidebar_width: f64,
    /// Active left-sidebar panel: "files", "outline", "search", "problems", "git", "history", "comments", "todos".
    #[serde(default = "default_side_panel")]
    pub side_panel: String,
    /// Where the side panel lives: "left", "right" or "float" (undocked, over the editor).
    #[serde(default = "default_side_dock")]
    pub side_dock: String,
    /// Width of the PDF pane in split layout.
    pub pdf_width: f64,
    /// Spell-check language for projects that don't choose one.
    pub spell_default: String,
    /// "list" or "grid".
    pub library_view: String,
    /// "opened" or "name".
    pub library_sort: String,
    /// "name", "type", "modified" or "size".
    pub tree_sort: String,
    pub tree_folders_first: bool,
    /// "project" keeps deleted files in .lemmata/trash so Undo works; "system" uses the OS trash.
    pub trash_mode: String,
    pub snippets: Vec<Snippet>,
    pub first_run_done: bool,
    /// Project folders the user trusts: they may run programs (a latexmkrc, shell escape when
    /// their lemmata.toml asks for it, the repository's git hooks).
    pub trusted_projects: Vec<String>,
    /// Project folders the user chose to open restricted, so the question isn't asked again.
    pub restricted_projects: Vec<String>,
    /// "off", "local" or "custom".
    pub grammar: String,
    pub grammar_url: String,
    /// "single", "spread" or "spread-first".
    pub pdf_layout: String,
    /// The app version last started, for the "What's new" window after an update.
    pub last_seen_version: String,
    /// Shortcut id → the keys the user chose instead ("Mod-Shift-b"); "" turns one off.
    pub keybindings: std::collections::BTreeMap<String, String>,
    /// Canonical project path (`trust_key`) → machine-local Zotero collection link (`OV-1`).
    #[serde(default)]
    pub zotero_links: std::collections::BTreeMap<String, ZoteroLink>,
    /// settings.json was there but couldn't be read: it is kept as settings.json.bak, and the
    /// app says so instead of losing the user's choices without a word.
    #[serde(skip)]
    pub damaged: bool,
    /// settings.json exists but could not be read at all (permissions, a lock, a damaged
    /// device): saving would replace it with defaults, so it is left alone until it reads.
    #[serde(skip)]
    pub keep_file: bool,
    /// Transitions and smooth scrolls happen at once.
    pub reduce_motion: bool,
    pub line_numbers: bool,
    /// The whole window's zoom (Ctrl+plus, Ctrl+minus, Ctrl+0).
    pub ui_zoom: f64,
    /// Optional AI integration settings (off by default: zero UI footprint until enabled).
    #[serde(default)]
    pub ai: lemmata_ai::AiSettings,
    /// Share for review (an end-to-end encrypted link through lemmata-relay). Off until the user
    /// asks for it, in the one-time privacy card or in Preferences.
    #[serde(default)]
    pub share_enabled: bool,
    /// Offer to send a crash report to the relay after a crash. Off until the user asks for it;
    /// nothing is ever sent without a click on "Send crash report".
    #[serde(default)]
    pub crash_reporting_enabled: bool,
    /// The relay both features talk to: the author's own, or a self-hosted one.
    #[serde(default = "default_relay_url")]
    pub relay_url: String,
    /// The one-time privacy card was answered: it is shown once, on a fresh install or on the
    /// upgrade that brought relay support.
    #[serde(default)]
    pub relay_onboarding_seen: bool,
    /// Canonical project path (`trust_key`) → its active share. Machine-local like the Zotero
    /// links: the record holds the decryption key and the owner token, so it must not sit in a
    /// project folder that gets committed or zipped.
    #[serde(default)]
    pub shares: std::collections::BTreeMap<String, lemmata_relay::ShareRecord>,
}

fn default_relay_url() -> String {
    lemmata_relay::DEFAULT_RELAY_URL.to_owned()
}

fn default_tool_sidebar_width() -> f64 {
    312.0
}

fn yes() -> bool {
    true
}

fn default_side_dock() -> String {
    "left".into()
}

fn default_side_panel() -> String {
    "files".into()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            font_size: 13.0,
            autosave_ms: 600.0,
            auto_compile: true,
            auto_close: true,
            auto_item: false,
            autocomplete: true,
            env_sync: true,
            folding: true,
            math_preview: true,
            word_wrap: true,
            indent: Value::from(4),
            font_family: "plex".into(),
            line_height: 1.65,
            check_for_updates: true,
            beta_updates: false,
            tex_dir: None,
            pdf_dark: false,
            layout: "split".into(),
            sidebar_open: true,
            sidebar_width: 232.0,
            tool_sidebar_width: 312.0,
            side_panel: "files".into(),
            side_dock: "left".into(),
            pdf_width: 560.0,
            spell_default: "auto".into(),
            library_view: "list".into(),
            library_sort: "opened".into(),
            tree_sort: "name".into(),
            tree_folders_first: true,
            trash_mode: "project".into(),
            snippets: Vec::new(),
            first_run_done: false,
            trusted_projects: Vec::new(),
            restricted_projects: Vec::new(),
            grammar: "off".into(),
            grammar_url: "http://localhost:8081".into(),
            pdf_layout: "single".into(),
            last_seen_version: String::new(),
            keybindings: Default::default(),
            zotero_links: Default::default(),
            damaged: false,
            keep_file: false,
            reduce_motion: false,
            line_numbers: true,
            ui_zoom: 1.0,
            ai: lemmata_ai::AiSettings::default(),
            share_enabled: false,
            crash_reporting_enabled: false,
            relay_url: default_relay_url(),
            relay_onboarding_seen: false,
            shares: Default::default(),
        }
    }
}

/// Saved values of the wrong type (a damaged or hand-edited file) fall back to the defaults, key by key.
fn valid_settings(saved: &Map<String, Value>) -> Map<String, Value> {
    let defaults = default_settings();
    let kind = |v: &Value| std::mem::discriminant(v);
    let shaped: Map<String, Value> = saved
        .iter()
        .filter_map(|(k, v)| {
            let matches_kind = match defaults.get(k) {
                None => false,
                // A number or "tab"; `valid_indent` checks it. (The Svelte app dropped "tab" here, so a
                // tab indent never survived a restart.)
                Some(_) if k.as_str() == "indent" => true,
                Some(Value::Null) => v.is_null() || v.is_string(),
                Some(d) => kind(d) == kind(v),
            };
            if !matches_kind {
                return None;
            }
            // One bad keybinding or Zotero link entry must not cost all other entries: salvage
            // valid entries before validating the Settings shape.
            let candidate = if k.as_str() == "keybindings"
                && let Value::Object(map) = v
            {
                Value::Object(
                    map.iter()
                        .filter(|(_, val)| val.is_string())
                        .map(|(bk, bv)| (bk.clone(), bv.clone()))
                        .collect(),
                )
            } else if k.as_str() == "zoteroLinks"
                && let Value::Object(map) = v
            {
                Value::Object(
                    map.iter()
                        .filter(|(_, val)| {
                            serde_json::from_value::<ZoteroLink>((*val).clone()).is_ok()
                        })
                        .map(|(zk, zv)| (zk.clone(), zv.clone()))
                        .collect(),
                )
            } else if k.as_str() == "shares"
                && let Value::Object(map) = v
            {
                // One damaged record must not cost every other project's share.
                Value::Object(
                    map.iter()
                        .filter(|(_, val)| {
                            serde_json::from_value::<lemmata_relay::ShareRecord>((*val).clone())
                                .is_ok()
                        })
                        .map(|(sk, sv)| (sk.clone(), sv.clone()))
                        .collect(),
                )
            } else {
                v.clone()
            };
            Some((k.clone(), candidate))
        })
        .collect();
    // The right kind of value can still be the wrong shape inside (a snippet without its
    // description). One parse of everything salvaged is enough in the common case; only a
    // damaged file pays for finding the bad keys one by one.
    let mut merged = defaults.clone();
    for (k, v) in &shaped {
        merged.insert(k.clone(), v.clone());
    }
    if serde_json::from_value::<Settings>(Value::Object(merged)).is_ok() {
        return shaped;
    }
    shaped
        .into_iter()
        .filter(|(k, v)| {
            let mut one = defaults.clone();
            one.insert(k.clone(), v.clone());
            serde_json::from_value::<Settings>(Value::Object(one)).is_ok()
        })
        .collect()
}

fn default_settings() -> Map<String, Value> {
    let Value::Object(defaults) = serde_json::to_value(Settings::default()).unwrap() else {
        unreachable!()
    };
    defaults
}

/// Keeps a file that could not be read as what it should hold before the next save replaces it.
pub(crate) fn backup_unreadable(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > 0) {
        let _ = std::fs::copy(path, path.with_extension("json.bak"));
    }
}

impl Settings {
    pub fn load(dirs: &Dirs) -> Self {
        let path = dirs.config.join("settings.json");
        let read = read_json_checked(&path);
        // A file that exists but can't be read is not an empty file: saving over it would
        // replace trust lists, keybindings and Zotero links with defaults.
        let unreadable = read.is_err();
        let saved = read
            .ok()
            .flatten()
            .and_then(|v| v.get("settings").cloned())
            .and_then(|v| v.as_object().cloned());
        // A value of the wrong shape is dropped alone, but the file is kept as it was.
        let defaults = default_settings();
        let bad_value = saved.as_ref().is_some_and(|s| {
            let valid = valid_settings(s);
            s.keys()
                .any(|k| defaults.contains_key(k) && !valid.contains_key(k))
        });
        let damaged = unreadable
            || ((saved.is_none() || bad_value)
                && std::fs::metadata(&path).is_ok_and(|m| m.len() > 0)
                && std::fs::copy(&path, path.with_extension("json.bak")).is_ok());
        Self {
            damaged,
            keep_file: unreadable,
            ..Self::from_saved(&saved.unwrap_or_default())
        }
    }

    fn from_saved(saved: &Map<String, Value>) -> Self {
        let mut valid = valid_settings(saved);
        // One bad entry must not cost all the settings: only text values are keys.
        if let Some(Value::Object(k)) = valid.get_mut("keybindings") {
            k.retain(|_, v| v.is_string());
        }
        // Before 1.0, "compile as I type" and "save as I type" were one switch.
        if !valid.contains_key("autoCompile")
            && valid.get("autosaveMs").and_then(Value::as_f64) == Some(0.0)
        {
            valid.insert("autoCompile".into(), Value::Bool(false));
        }
        let Value::Object(mut all) = serde_json::to_value(Settings::default()).unwrap() else {
            unreachable!()
        };
        all.extend(valid);
        let mut settings: Settings = serde_json::from_value(Value::Object(all)).unwrap_or_default();
        settings.indent = valid_indent(&settings.indent);
        // Before 3.2 only projects allowed shell escape counted as trusted; they still are.
        if let Some(Value::Array(old)) = saved.get("shellEscapeProjects") {
            for root in old.iter().filter_map(Value::as_str) {
                settings.set_trust(root, Some(true));
            }
        }
        // Trust keys written before the shared codec used `\0hex:`; re-encode them so the
        // exact-path lookups below see them (a JSON key is text either way).
        for list in [
            &mut settings.trusted_projects,
            &mut settings.restricted_projects,
        ] {
            for k in list.iter_mut() {
                *k = migrate_key(k);
            }
            list.dedup();
        }
        let links = std::mem::take(&mut settings.zotero_links);
        for (k, v) in links {
            settings.zotero_links.insert(migrate_key(&k), v);
        }
        crate::shortcuts::choose(&settings.keybindings);
        settings
    }

    pub fn save(&self, dirs: &Dirs) -> std::io::Result<()> {
        if self.keep_file {
            // The old file could not be read: leave it for the next run that can.
            return Err(std::io::Error::other(
                "settings.json could not be read, so it was left as it is",
            ));
        }
        crate::shortcuts::choose(&self.keybindings);
        write_json(
            &dirs.config.join("settings.json"),
            &serde_json::json!({ "settings": self }),
        )
    }

    /// Whether the user trusts the project in `root`: None when they haven't been asked.
    pub fn trust_of(&self, root: impl AsRef<Path>) -> Option<bool> {
        let key = trust_key(root.as_ref());
        let listed = |list: &[String]| {
            list.iter()
                .any(|r| r == &key || trust_key(Path::new(r)) == key)
        };
        if listed(&self.trusted_projects) {
            Some(true)
        } else if listed(&self.restricted_projects) {
            Some(false)
        } else {
            None
        }
    }

    /// Records the answer for `root`; None forgets it (the project was trashed or forgotten).
    pub fn set_trust(&mut self, root: impl AsRef<Path>, trusted: Option<bool>) {
        let key = trust_key(root.as_ref());
        let stale = |r: &String| r == &key || trust_key(Path::new(r)) == key;
        self.trusted_projects.retain(|r| !stale(r));
        self.restricted_projects.retain(|r| !stale(r));
        match trusted {
            Some(true) => self.trusted_projects.push(key),
            Some(false) => self.restricted_projects.push(key),
            None => {}
        }
    }

    /// The colour scheme this setting asks for, given the system's.
    pub fn dark(&self, system_dark: bool) -> bool {
        match self.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => system_dark,
        }
    }

    /// Returns the machine-local Zotero collection linked to `root`, matching through
    /// canonicalized project paths (`trust_key`) so symlinked folders stay linked (`OV-1`).
    #[allow(dead_code)]
    pub fn zotero_link(&self, root: impl AsRef<Path>) -> Option<&ZoteroLink> {
        let root = root.as_ref();
        let key = trust_key(root);
        self.zotero_links.get(&key).or_else(|| {
            self.zotero_links
                .iter()
                .find(|(k, _)| trust_key(Path::new(k)) == key)
                .map(|(_, v)| v)
        })
    }

    /// Associates a machine-local Zotero collection link with `root` under its canonical
    /// `trust_key`, removing any older non-canonical alias for the same folder (`OV-1`).
    #[allow(dead_code)]
    pub fn set_zotero_link(&mut self, root: impl AsRef<Path>, link: ZoteroLink) {
        let key = trust_key(root.as_ref());
        self.zotero_links
            .retain(|k, _| k != &key && trust_key(Path::new(k)) != key);
        self.zotero_links.insert(key, link);
    }

    /// Removes any machine-local Zotero collection link associated with `root` (`OV-1`).
    #[allow(dead_code)]
    pub fn remove_zotero_link(&mut self, root: impl AsRef<Path>) -> Option<ZoteroLink> {
        let key = trust_key(root.as_ref());
        let mut removed = self.zotero_links.remove(&key);
        let aliases: Vec<String> = self
            .zotero_links
            .keys()
            .filter(|k| trust_key(Path::new(k)) == key)
            .cloned()
            .collect();
        for alias in aliases {
            let val = self.zotero_links.remove(&alias);
            if removed.is_none() {
                removed = val;
            }
        }
        removed
    }

    /// The active share of the project in `root`, if it has one.
    pub fn share_of(&self, root: impl AsRef<Path>) -> Option<&lemmata_relay::ShareRecord> {
        self.shares.get(&trust_key(root.as_ref()))
    }

    /// Remembers `record` as the project's share (one project has one share at a time).
    pub fn set_share(&mut self, root: impl AsRef<Path>, record: lemmata_relay::ShareRecord) {
        self.shares.insert(trust_key(root.as_ref()), record);
    }

    pub fn clear_share(&mut self, root: impl AsRef<Path>) -> Option<lemmata_relay::ShareRecord> {
        self.shares.remove(&trust_key(root.as_ref()))
    }

    /// The relay address to talk to: what Preferences holds, or the default if that is not a
    /// usable address.
    pub fn relay_base(&self) -> String {
        lemmata_relay::normalize_relay_url(&self.relay_url)
            .unwrap_or_else(|_| lemmata_relay::DEFAULT_RELAY_URL.to_owned())
    }
}

/// The key a project's trust answer is stored under: its canonical folder, found through the
/// parent when the folder itself is already gone (trashed), encoded for JSON exactly.
pub fn trust_key(path: &Path) -> String {
    let canonical = |p: &Path| lemmata_project::canonical(p).ok();
    match canonical(path).or_else(|| Some(canonical(path.parent()?)?.join(path.file_name()?))) {
        // A JSON key is text: the shared codec keeps a UTF-8 path as itself and encodes the
        // exact bytes of anything else, so two projects can never share a lossy key and one
        // be trusted in place of the other (F10).
        Some(c) => lemmata_project::encode_path_key(&c),
        None => lemmata_project::encode_path_key(path),
    }
}

/// A trust key written before the shared codec: NUL, `hex:` and the encoded bytes in hex.
fn decode_legacy_key(key: &str) -> Option<PathBuf> {
    let hex = key.strip_prefix("\u{0}hex:")?;
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        let _ = bytes;
        None
    }
}

/// Re-encodes an old `\0hex:` trust key with the shared codec; anything else is unchanged.
fn migrate_key(key: &str) -> String {
    decode_legacy_key(key).map_or_else(|| key.to_owned(), |p| lemmata_project::encode_path_key(&p))
}

/// Settings saved by hand or by older versions may hold anything.
fn valid_indent(v: &Value) -> Value {
    match v {
        Value::String(s) if s == "tab" => v.clone(),
        Value::Number(n) if matches!(n.as_f64(), Some(2.0 | 4.0 | 8.0)) => {
            Value::from(n.as_f64().unwrap() as u64)
        }
        _ => Value::from(4),
    }
}

/// A recently opened project folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recent {
    pub path: String,
    /// Milliseconds since the Unix epoch, as the Svelte app stored it.
    pub last_opened: f64,
}

const MAX_RECENT: usize = 200;

/// Recently opened project folders, newest first.
#[derive(Debug, Default, PartialEq)]
pub struct Recents(pub Vec<Recent>);

impl Recents {
    pub fn load(dirs: &Dirs) -> Self {
        let path = dirs.config.join("recent.json");
        let v = read_json(&path);
        if !matches!(v, Some(Value::Array(_))) {
            backup_unreadable(&path);
        }
        Self::parse(v)
    }

    /// Older versions stored plain paths; those still load. Anything damaged is skipped.
    pub(crate) fn parse(v: Option<Value>) -> Self {
        let Some(Value::Array(items)) = v else {
            return Self::default();
        };
        Self(
            items
                .into_iter()
                .filter_map(|e| match e {
                    Value::String(path) => Some(Recent {
                        path,
                        last_opened: 0.0,
                    }),
                    other => serde_json::from_value(other).ok(),
                })
                .collect(),
        )
    }

    pub fn save(&self, dirs: &Dirs) {
        // A list that can't be remembered is not worth an error: it is rebuilt as projects open.
        let _ = write_json(
            &dirs.config.join("recent.json"),
            &serde_json::to_value(&self.0).unwrap(),
        );
    }

    pub fn remember(&mut self, path: &str, now: f64) {
        self.remember_all(&[path.to_owned()], now);
    }

    /// Adds several projects at once, keeping their order.
    pub fn remember_all(&mut self, paths: &[String], now: f64) {
        for p in paths.iter().rev() {
            self.0.retain(|e| &e.path != p);
            self.0.insert(
                0,
                Recent {
                    path: p.clone(),
                    last_opened: now,
                },
            );
        }
        self.0.truncate(MAX_RECENT);
    }

    pub fn forget(&mut self, path: &str) {
        self.0.retain(|e| e.path != path);
    }
}

/// A folder on the start screen. It only organises the list; project folders on disk never move.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Groups {
    pub groups: Vec<Group>,
    /// Project path → the id of its group. A project in no group is absent.
    pub members: BTreeMap<String, String>,
}

pub const MAX_GROUP_NAME: usize = 40;

/// What the start screen shows: the top level (folders and the projects in none), or one folder.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Root,
    Group(String),
}

impl Groups {
    pub fn load(dirs: &Dirs) -> Self {
        let path = dirs.config.join("groups.json");
        let v = read_json(&path);
        if !v
            .as_ref()
            .is_some_and(|v| v.get("groups").is_some_and(Value::is_array))
        {
            backup_unreadable(&path);
        }
        Self::parse(v)
    }

    pub(crate) fn parse(v: Option<Value>) -> Self {
        let Some(raw) = v else { return Self::default() };
        let groups: Vec<Group> = match raw.get("groups") {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|g| serde_json::from_value(g.clone()).ok())
                .collect(),
            _ => return Self::default(),
        };
        let members = raw
            .get("members")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(path, id)| {
                        let id = id.as_str()?;
                        groups
                            .iter()
                            .any(|g| g.id == id)
                            .then(|| (path.clone(), id.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self { groups, members }
    }

    pub fn save(&self, dirs: &Dirs) {
        // A folder list that can't be remembered is not worth an error.
        let _ = write_json(
            &dirs.config.join("groups.json"),
            &serde_json::to_value(self).unwrap(),
        );
    }

    /// Why `name` can't be used, or None when it can. `except` is the group being renamed.
    pub fn name_problem(&self, name: &str, except: Option<&str>) -> Option<String> {
        let n = name.trim();
        if n.is_empty() {
            return Some("Give the folder a name.".into());
        }
        if n.chars().count() > MAX_GROUP_NAME {
            return Some(format!("Use at most {MAX_GROUP_NAME} characters."));
        }
        if self
            .groups
            .iter()
            .any(|g| Some(g.id.as_str()) != except && g.name.to_lowercase() == n.to_lowercase())
        {
            return Some("A folder with that name exists.".into());
        }
        None
    }

    /// The new folder's id, or None when the name can't be used.
    pub fn create(&mut self, name: &str, id: Option<String>) -> Option<String> {
        if self.name_problem(name, None).is_some() {
            return None;
        }
        let id = match id {
            Some(id) => {
                if self.groups.iter().any(|g| g.id == id) {
                    return None;
                }
                id
            }
            None => self.unique_id_with(new_id),
        };
        self.groups.push(Group {
            id: id.clone(),
            name: name.trim().into(),
        });
        Some(id)
    }

    /// Generates an unused group ID via `next` so 32-bit hash collisions never duplicate or
    /// overwrite an existing group (`BUG-203`).
    fn unique_id_with(&self, mut next: impl FnMut() -> String) -> String {
        loop {
            let candidate = next();
            if !self.groups.iter().any(|g| g.id == candidate) {
                return candidate;
            }
        }
    }

    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        if self.name_problem(name, Some(id)).is_some() {
            return false;
        }
        let Some(g) = self.groups.iter_mut().find(|g| g.id == id) else {
            return false;
        };
        g.name = name.trim().into();
        true
    }

    /// Removes the folder; its projects go back to "no folder".
    pub fn delete(&mut self, id: &str) {
        self.members.retain(|_, g| g != id);
        self.groups.retain(|g| g.id != id);
    }

    /// Puts back a folder that `delete` removed, with its projects. `before` is the state from
    /// before the delete. Changes made since win over the old membership.
    pub fn restore(&mut self, before: &Groups, id: &str) {
        let Some(pos) = before.groups.iter().position(|g| g.id == id) else {
            return;
        };
        if self.groups.iter().any(|g| g.id == id) {
            return;
        }
        self.groups
            .insert(pos.min(self.groups.len()), before.groups[pos].clone());
        for (path, g) in &before.members {
            if g == id {
                self.members
                    .entry(path.clone())
                    .or_insert_with(|| g.clone());
            }
        }
    }

    /// Puts a project in a folder, or in none with `None`. A folder that doesn't exist means none.
    pub fn move_project(&mut self, path: &str, id: Option<&str>) {
        match id {
            Some(id) if self.groups.iter().any(|g| g.id == id) => {
                self.members.insert(path.into(), id.into());
            }
            _ => {
                self.members.remove(path);
            }
        }
    }

    pub fn forget(&mut self, path: &str) {
        self.members.remove(path);
    }

    pub fn in_view(&self, path: &str, view: &View) -> bool {
        match view {
            View::Root => !self.members.contains_key(path),
            View::Group(id) => self.members.get(path) == Some(id),
        }
    }
}

fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    format!("{:08x}", h.finish() as u32)
}

/// Reads a JSON file, keeping apart "no file yet" (fine) from "there is one, but it can't be read"
/// (which must never be treated as empty and overwritten).
fn read_json_checked(path: &Path) -> std::io::Result<Option<Value>> {
    match lemmata_env::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_json(path: &Path) -> Option<Value> {
    read_json_checked(path).ok().flatten()
}

/// Written whole to a temporary file and renamed, so a crash never leaves half a file.
fn write_json(path: &Path, v: &Value) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    lemmata_env::fs::write_atomic(path, &serde_json::to_vec_pretty(v).unwrap()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_settings_are_kept_and_said() {
        let tmp = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: tmp.path().into(),
            data: tmp.path().into(),
            cache: tmp.path().into(),
        };
        assert!(
            !Settings::load(&dirs).damaged,
            "no file yet: nothing to say"
        );
        std::fs::write(
            tmp.path().join("settings.json"),
            "{\"settings\": {\"fontSize\": 1",
        )
        .unwrap();
        let s = Settings::load(&dirs);
        assert!(s.damaged);
        assert_eq!(s.font_size, Settings::default().font_size);
        assert!(tmp.path().join("settings.json.bak").is_file());
    }
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn an_unreadable_settings_file_is_neither_defaulted_nor_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: tmp.path().into(),
            data: tmp.path().into(),
            cache: tmp.path().into(),
        };
        let file = tmp.path().join("settings.json");
        let original = r#"{"settings":{"layout":"pdf","trustedProjects":["/p"]}}"#;
        std::fs::write(&file, original).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&file).is_ok() {
            // Running as root: permissions don't keep it from being read.
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            return;
        }
        let s = Settings::load(&dirs);
        assert!(
            s.damaged,
            "an unreadable file must be said, not silently defaulted"
        );
        assert!(s.keep_file);
        assert!(s.save(&dirs).is_err(), "saving over it would lose it");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        // Once it reads again, a save replaces it as usual.
        assert!(Settings::load(&dirs).save(&dirs).is_ok());
        assert_eq!(Settings::load(&dirs).layout, "pdf");
    }

    #[test]
    fn keeps_settings_of_the_right_type_and_drops_the_rest() {
        let saved = json!({ "fontSize": 15, "theme": 3, "snippets": "x", "texDir": null, "layout": "pdf", "unknown": 1, "trustedProjects": ["/p"] });
        let got = valid_settings(saved.as_object().unwrap());
        assert_eq!(
            Value::Object(got),
            json!({ "fontSize": 15, "texDir": null, "layout": "pdf", "trustedProjects": ["/p"] })
        );
        let got = valid_settings(json!({ "texDir": "/opt/tex" }).as_object().unwrap());
        assert_eq!(Value::Object(got), json!({ "texDir": "/opt/tex" }));
        assert!(Settings::default().trusted_projects.is_empty());
    }

    #[test]
    fn one_badly_shaped_value_costs_only_itself_and_keeps_a_backup() {
        let tmp = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: tmp.path().into(),
            data: tmp.path().into(),
            cache: tmp.path().into(),
        };
        let file = r#"{"settings":{"fontSize":17.0,"snippets":[{"trigger":"x","body":"y"}]}}"#;
        std::fs::write(tmp.path().join("settings.json"), file).unwrap();
        let s = Settings::load(&dirs);
        assert_eq!(s.font_size, 17.0);
        assert!(s.damaged);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("settings.json.bak")).unwrap(),
            file
        );
    }

    #[test]
    fn unreadable_folder_and_recent_lists_are_kept_as_a_backup() {
        let tmp = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: tmp.path().into(),
            data: tmp.path().into(),
            cache: tmp.path().into(),
        };
        for (name, bytes) in [("groups.json", "{"), ("recent.json", "[1,")] {
            std::fs::write(tmp.path().join(name), bytes).unwrap();
        }
        std::fs::write(tmp.path().join("other.json"), "{}").unwrap();
        Groups::load(&dirs);
        Recents::load(&dirs);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("groups.json.bak")).unwrap(),
            "{"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("recent.json.bak")).unwrap(),
            "[1,"
        );
        // An object without folders is as unreadable as no JSON at all.
        std::fs::write(tmp.path().join("groups.json"), "{}").unwrap();
        Groups::load(&dirs);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("groups.json.bak")).unwrap(),
            "{}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_trust_answer_is_found_through_a_linked_folder_even_after_the_project_is_gone() {
        let tmp = crate::testing::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(real.join("proj")).unwrap();
        std::os::unix::fs::symlink(&real, tmp.path().join("link")).unwrap();
        let via_link = tmp.path().join("link/proj").to_string_lossy().into_owned();
        let key = trust_key(Path::new(&via_link));
        assert!(key.ends_with("real/proj"), "{key}");
        std::fs::remove_dir_all(real.join("proj")).unwrap();
        assert_eq!(trust_key(Path::new(&via_link)), key);
    }

    /// Two folders whose names differ only in invalid bytes have the same lossy
    /// text: their trust keys must still differ, or one gets trusted as the other.
    // APFS (macOS) refuses non-UTF-8 names with EILSEQ, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_projects_get_distinct_trust_keys() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let tmp = crate::testing::tempdir().unwrap();
        for (real, link) in [(b"a\xff".as_slice(), "one"), (b"a\xfe".as_slice(), "two")] {
            let dir = tmp.path().join(OsStr::from_bytes(real));
            std::fs::create_dir(&dir).unwrap();
            std::os::unix::fs::symlink(&dir, tmp.path().join(link)).unwrap();
        }
        let one = trust_key(&tmp.path().join("one"));
        let two = trust_key(&tmp.path().join("two"));
        assert!(
            one.starts_with('\u{0}') && two.starts_with('\u{0}'),
            "{one} {two}"
        );
        assert_ne!(one, two);
    }

    #[test]
    fn projects_allowed_shell_escape_before_3_2_stay_trusted() {
        let saved = json!({ "shellEscapeProjects": ["/p", 3] });
        let s = Settings::from_saved(saved.as_object().unwrap());
        assert_eq!(s.trust_of("/p"), Some(true));
        assert_eq!(s.trust_of("/q"), None);
        let mut s = s;
        s.set_trust("/p", Some(false));
        assert_eq!(s.trust_of("/p"), Some(false));
        assert!(s.trusted_projects.is_empty());
        s.set_trust("/p", None);
        assert_eq!(s.trust_of("/p"), None);
    }

    /// A trust key written by an older version (`\0hex:` + bytes) is re-encoded with the shared
    /// codec when settings load, so the exact-path lookup still finds the project.
    #[cfg(unix)]
    #[test]
    fn legacy_hex_trust_keys_still_match_after_load() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let tmp = crate::testing::tempdir().unwrap();
        // Under the canonical temp root, so the key is the path itself, not a resolved alias.
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let p = root.join(OsStr::from_bytes(b"proj\xff"));
        let hex: String = p
            .as_os_str()
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let saved = json!({ "trustedProjects": [format!("\u{0}hex:{hex}")] });
        let mut s = Settings::from_saved(saved.as_object().unwrap());
        assert_eq!(
            s.trusted_projects,
            vec![lemmata_project::encode_path_key(&p)]
        );
        assert_eq!(s.trust_of(&p), Some(true));
        // Re-saving keeps the one migrated key, not the legacy alias.
        s.set_trust(&p, Some(true));
        assert_eq!(s.trusted_projects.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn set_trust_revokes_non_canonical_symlink_entries() {
        // BUG-032: trusting via `/link/proj` (stored uncanonicalized) then restricting via
        // `/real/proj` must remove the symlink alias so reopening via `/link/proj` stays restricted.
        let tmp = crate::testing::tempdir().unwrap();
        let real_parent = tmp.path().join("real");
        let real_proj = real_parent.join("proj");
        std::fs::create_dir_all(&real_proj).unwrap();
        std::os::unix::fs::symlink(&real_parent, tmp.path().join("link")).unwrap();

        let link_str = tmp.path().join("link/proj").to_string_lossy().into_owned();
        let real_str = lemmata_project::canonical(&real_proj)
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let mut s = Settings {
            trusted_projects: vec![link_str.clone()],
            ..Settings::default()
        };
        assert_eq!(s.trust_of(&link_str), Some(true));

        // Restricting by canonical path must clear the non-canonical symlink entry too.
        s.set_trust(&real_str, Some(false));
        assert!(s.trusted_projects.is_empty(), "{:?}", s.trusted_projects);
        assert_eq!(s.trust_of(&real_str), Some(false));
        assert_eq!(s.trust_of(&link_str), Some(false));

        // Forgetting trust (`None`) must also clear any symlink alias in restricted_projects.
        s.restricted_projects.push(link_str.clone());
        s.set_trust(&real_str, None);
        assert!(
            s.restricted_projects.is_empty(),
            "{:?}",
            s.restricted_projects
        );
        assert_eq!(s.trust_of(&link_str), None);
    }

    #[test]
    fn old_saving_switch_turns_auto_compile_off_and_bad_indent_falls_back() {
        let s = Settings::from_saved(json!({ "autosaveMs": 0, "indent": 3 }).as_object().unwrap());
        assert!(!s.auto_compile);
        assert_eq!(s.indent, json!(4));
        let s = Settings::from_saved(
            json!({ "indent": "tab", "fontSize": 15.5 })
                .as_object()
                .unwrap(),
        );
        assert_eq!((s.indent, s.font_size), (json!("tab"), 15.5));
    }

    #[test]
    fn settings_round_trip_in_the_plugin_store_format() {
        let dir = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: dir.path().into(),
            data: dir.path().into(),
            cache: dir.path().into(),
        };
        let s = Settings {
            layout: "pdf".into(),
            ..Settings::default()
        };
        s.save(&dirs).unwrap();
        let raw = read_json(&dir.path().join("settings.json")).unwrap();
        assert_eq!(raw["settings"]["layout"], "pdf");
        assert_eq!(Settings::load(&dirs), s);
    }

    #[test]
    fn recents_newest_first_without_duplicates() {
        let mut r = Recents::default();
        r.remember("/a", 1.0);
        r.remember("/b", 2.0);
        r.remember("/a", 3.0);
        let paths: Vec<_> = r.0.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["/a", "/b"]);
        assert_eq!(
            r.0[0],
            Recent {
                path: "/a".into(),
                last_opened: 3.0
            }
        );
    }

    #[test]
    fn recents_read_old_plain_paths_and_survive_corruption() {
        assert_eq!(
            Recents::parse(Some(json!(["/old"]))).0,
            vec![Recent {
                path: "/old".into(),
                last_opened: 0.0
            }]
        );
        assert_eq!(Recents::parse(None), Recents::default());
        assert_eq!(Recents::parse(Some(json!({"x": 1}))), Recents::default());
    }

    #[test]
    fn recents_add_several_keeping_order_and_forget() {
        let mut r = Recents::default();
        r.remember("/x", 1.0);
        r.remember_all(&["/p1".into(), "/p2".into()], 2.0);
        let paths = |r: &Recents| r.0.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        assert_eq!(paths(&r), ["/p1", "/p2", "/x"]);
        r.forget("/p1");
        assert_eq!(paths(&r), ["/p2", "/x"]);
    }

    #[test]
    fn folders_have_unique_trimmed_names() {
        let mut g = Groups::default();
        assert_eq!(g.create("  Thesis ", Some("t".into())), Some("t".into()));
        assert_eq!(
            g.groups,
            vec![Group {
                id: "t".into(),
                name: "Thesis".into()
            }]
        );
        assert_eq!(g.create("thesis", Some("x".into())), None);
        assert!(g.name_problem("", None).unwrap().contains("name"));
        assert!(
            g.name_problem(&"x".repeat(41), None)
                .unwrap()
                .contains("at most")
        );
        assert_eq!(g.name_problem("Thesis", Some("t")), None);
    }

    #[test]
    fn folders_rename_move_and_count() {
        let mut s = Groups::default();
        s.create("A", Some("a".into()));
        s.create("B", Some("b".into()));
        s.move_project("/p/one", Some("a"));
        s.move_project("/p/two", Some("a"));
        assert_eq!(s.members.values().filter(|g| *g == "a").count(), 2);
        s.move_project("/p/one", Some("b"));
        assert_eq!(s.members.values().filter(|g| *g == "a").count(), 1);
        assert!(!s.clone().rename("a", "B"));
        let mut r = s.clone();
        assert!(r.rename("a", "Courses"));
        assert_eq!(r.groups[0].name, "Courses");
        let mut m = s.clone();
        m.move_project("/p/two", None);
        assert_eq!(m.members, BTreeMap::from([("/p/one".into(), "b".into())]));
        // A folder that does not exist leaves the project unfiled.
        s.move_project("/p/two", Some("zzz"));
        assert!(!s.members.contains_key("/p/two"));
    }

    #[test]
    fn deleting_a_folder_unfiles_and_restoring_puts_it_back() {
        let mut s = Groups::default();
        s.create("A", Some("a".into()));
        s.create("B", Some("b".into()));
        s.move_project("/p/one", Some("a"));
        s.move_project("/p/two", Some("b"));
        let before = s.clone();
        s.delete("a");
        assert_eq!(s.groups.len(), 1);
        assert!(!s.members.contains_key("/p/one"));
        let mut restored = s.clone();
        restored.restore(&before, "a");
        assert_eq!(restored, before);
        // A folder already back, or one that never existed, changes nothing.
        let mut again = before.clone();
        again.restore(&before, "a");
        assert_eq!(again, before);
        let mut none = s.clone();
        none.restore(&before, "zzz");
        assert_eq!(none, s);
        // Changes made since the delete win over the old membership.
        let mut later = s.clone();
        later.move_project("/p/one", Some("b"));
        later.restore(&before, "a");
        assert_eq!(later.members.get("/p/one").map(String::as_str), Some("b"));
    }

    #[test]
    fn folders_filter_by_view_and_ignore_damaged_storage() {
        let mut s = Groups::default();
        s.create("A", Some("a".into()));
        s.move_project("/p/one", Some("a"));
        let in_view = |v: &View| {
            ["/p/one", "/p/two"]
                .into_iter()
                .filter(|p| s.in_view(p, v))
                .collect::<Vec<_>>()
        };
        assert_eq!(in_view(&View::Group("a".into())), ["/p/one"]);
        assert_eq!(in_view(&View::Root), ["/p/two"]);
        assert_eq!(Groups::parse(Some(serde_json::to_value(&s).unwrap())), s);
        assert_eq!(Groups::parse(Some(json!("x"))), Groups::default());
        let damaged = json!({ "groups": [{ "id": "a", "name": "A" }], "members": { "/p": "gone", "/q": "a" } });
        assert_eq!(
            Groups::parse(Some(damaged)).members,
            BTreeMap::from([("/q".into(), "a".into())])
        );
    }

    #[test]
    fn valid_settings_salvages_good_keybindings_when_one_is_malformed() {
        let saved: Map<String, Value> = serde_json::from_value(json!({
            "keybindings": {
                "recompile": "Mod-b",
                "broken": 42
            }
        }))
        .unwrap();
        let s = Settings::from_saved(&saved);
        assert_eq!(
            s.keybindings.get("recompile").map(String::as_str),
            Some("Mod-b")
        );
        assert!(!s.keybindings.contains_key("broken"));
    }

    #[test]
    fn float_indent_json_normalizes_to_integer() {
        for (raw, expected) in [(2.0, 2u64), (4.0, 4u64), (8.0, 8u64)] {
            let saved: Map<String, Value> =
                serde_json::from_value(json!({ "indent": raw })).unwrap();
            let s = Settings::from_saved(&saved);
            assert_eq!(s.indent.as_u64(), Some(expected));
        }
    }

    #[test]
    fn auto_item_defaults_false_on_legacy_json_and_round_trips() {
        let legacy: Map<String, Value> =
            serde_json::from_value(json!({ "autoClose": true })).unwrap();
        assert!(!Settings::from_saved(&legacy).auto_item);

        let enabled: Map<String, Value> =
            serde_json::from_value(json!({ "autoItem": true })).unwrap();
        assert!(Settings::from_saved(&enabled).auto_item);
    }

    #[test]
    fn zotero_links_serde_round_trip_and_salvage() {
        let dir = crate::testing::tempdir().unwrap();
        let proj = dir.path().join("paper");
        std::fs::create_dir_all(&proj).unwrap();
        let proj_str = proj.to_string_lossy().into_owned();
        let dirs = Dirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
            cache: dir.path().join("cache"),
        };

        let mut s = Settings::default();
        assert!(s.zotero_link(&proj_str).is_none());

        let link = ZoteroLink {
            library_id: 42,
            collection_key: "ABCD1234".into(),
            label: "My Library / Thesis".into(),
            auto_sync: true,
        };
        s.set_zotero_link(&proj_str, link.clone());
        assert_eq!(s.zotero_link(&proj_str), Some(&link));
        // Stored under canonical trust_key.
        assert!(
            s.zotero_links
                .contains_key(&trust_key(Path::new(&proj_str)))
        );

        s.save(&dirs).unwrap();
        let reloaded = Settings::load(&dirs);
        assert!(!reloaded.damaged);
        assert_eq!(reloaded.zotero_link(&proj_str), Some(&link));
        assert_eq!(reloaded, s);

        // Removing clears the link.
        let mut s2 = reloaded;
        assert_eq!(s2.remove_zotero_link(&proj_str), Some(link.clone()));
        assert!(s2.zotero_link(&proj_str).is_none());
        assert!(s2.zotero_links.is_empty());

        // Legacy settings JSON without zoteroLinks defaults cleanly to empty map.
        let legacy: Map<String, Value> =
            serde_json::from_value(json!({ "fontSize": 14.0 })).unwrap();
        assert!(Settings::from_saved(&legacy).zotero_links.is_empty());

        // Snake-case aliases also deserialize cleanly and default auto_sync to false.
        let snake: Map<String, Value> = serde_json::from_value(json!({
            "zoteroLinks": {
                "/proj/a": {
                    "library_id": 1,
                    "collection_key": "XYZ98765",
                    "label": "Refs"
                },
                "/proj/bad": {
                    "library_id": "not-a-number"
                }
            }
        }))
        .unwrap();
        let salvaged = Settings::from_saved(&snake);
        assert_eq!(salvaged.zotero_links.len(), 1);
        assert_eq!(
            salvaged.zotero_links.get("/proj/a"),
            Some(&ZoteroLink {
                library_id: 1,
                collection_key: "XYZ98765".into(),
                label: "Refs".into(),
                auto_sync: false,
            })
        );
    }

    #[test]
    fn relay_features_are_off_and_unseen_until_the_user_decides() {
        let s = Settings::default();
        assert!(!s.share_enabled, "Share for review starts off");
        assert!(!s.crash_reporting_enabled, "crash reports start off");
        assert!(
            !s.relay_onboarding_seen,
            "the privacy card is still to be shown"
        );
        assert_eq!(s.relay_url, "https://relay.lemmata.briggen.dev");
        assert!(s.shares.is_empty());

        // An install from before relay support (a real settings.json has none of the new keys):
        // everything stays off, and the card is due once.
        let old: Map<String, Value> =
            serde_json::from_value(json!({ "fontSize": 14.0, "firstRunDone": true })).unwrap();
        let upgraded = Settings::from_saved(&old);
        assert!(!upgraded.share_enabled && !upgraded.crash_reporting_enabled);
        assert!(!upgraded.relay_onboarding_seen);
        assert_eq!(upgraded.relay_url, lemmata_relay::DEFAULT_RELAY_URL);
    }

    #[test]
    fn relay_choices_survive_a_restart_independently() {
        let dir = crate::testing::tempdir().unwrap();
        let dirs = Dirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
            cache: dir.path().join("cache"),
        };
        let mut s = Settings {
            share_enabled: true,
            relay_url: "https://relay.example.org".into(),
            relay_onboarding_seen: true,
            ..Settings::default()
        };
        s.save(&dirs).unwrap();
        let back = Settings::load(&dirs);
        assert!(back.share_enabled && !back.crash_reporting_enabled);
        assert!(back.relay_onboarding_seen);
        assert_eq!(back.relay_url, "https://relay.example.org");
        s.crash_reporting_enabled = true;
        s.share_enabled = false;
        s.save(&dirs).unwrap();
        let back = Settings::load(&dirs);
        assert!(!back.share_enabled && back.crash_reporting_enabled);
        // Stored under the keys other Lemmata settings use (camelCase).
        let raw = std::fs::read_to_string(dirs.config.join("settings.json")).unwrap();
        for key in [
            "shareEnabled",
            "crashReportingEnabled",
            "relayUrl",
            "relayOnboardingSeen",
        ] {
            assert!(raw.contains(key), "{key} missing from {raw}");
        }
    }

    #[test]
    fn an_active_share_is_kept_per_project_and_a_damaged_one_costs_only_itself() {
        let dir = crate::testing::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let record = |id: &str| lemmata_relay::ShareRecord {
            share_id: id.into(),
            key: lemmata_relay::Key::from_bytes([3; 32]).to_base64url(),
            owner_token: "tok".into(),
            revision: 2,
            expires_at: 1_900_000_000,
            ttl_days: 14,
            relay_url: lemmata_relay::DEFAULT_RELAY_URL.into(),
            password_salt: None,
            effective_key: None,
            comment_cursor: None,
            imported: vec!["c1".into()],
        };
        let mut s = Settings::default();
        assert!(s.share_of(&a).is_none());
        s.set_share(&a, record("one"));
        s.set_share(&b, record("two"));
        assert_eq!(s.share_of(&a).unwrap().share_id, "one");
        assert_eq!(s.share_of(&b).unwrap().share_id, "two");
        assert_eq!(s.clear_share(&a).unwrap().share_id, "one");
        assert!(s.share_of(&a).is_none() && s.share_of(&b).is_some());

        // One record with a wrong shape is dropped alone.
        let mut saved = serde_json::to_value(&s).unwrap();
        saved["shares"]["/gone/bad"] = json!({ "shareId": 7 });
        let Value::Object(saved) = saved else {
            unreachable!()
        };
        let loaded = Settings::from_saved(&saved);
        assert_eq!(loaded.shares.len(), 1);
        assert_eq!(loaded.share_of(&b).unwrap().share_id, "two");
    }

    #[test]
    fn a_broken_relay_address_falls_back_to_the_default_for_use() {
        let mut s = Settings::default();
        assert_eq!(s.relay_base(), "https://relay.lemmata.briggen.dev");
        s.relay_url = "  https://relay.example.org/  ".into();
        assert_eq!(s.relay_base(), "https://relay.example.org");
        s.relay_url = "not a url".into();
        assert_eq!(s.relay_base(), lemmata_relay::DEFAULT_RELAY_URL);
    }

    #[cfg(unix)]
    #[test]
    fn zotero_links_follow_canonical_project_path_across_symlinks() {
        let dir = crate::testing::tempdir().unwrap();
        let real_parent = dir.path().join("real");
        let real_proj = real_parent.join("proj");
        std::fs::create_dir_all(&real_proj).unwrap();
        std::os::unix::fs::symlink(&real_parent, dir.path().join("link")).unwrap();

        let link_str = dir.path().join("link/proj").to_string_lossy().into_owned();
        let real_str = real_proj.to_string_lossy().into_owned();
        let entry = ZoteroLink {
            library_id: 7,
            collection_key: "KEY12345".into(),
            label: "Group / Paper".into(),
            auto_sync: false,
        };

        let mut s = Settings::default();
        s.set_zotero_link(&link_str, entry.clone());
        assert_eq!(s.zotero_link(&real_str), Some(&entry));
        assert_eq!(s.zotero_link(&link_str), Some(&entry));
        assert_eq!(s.remove_zotero_link(&real_str), Some(entry));
        assert!(s.zotero_link(&link_str).is_none());
    }

    #[test]
    fn bug203_rename_missing_group_returns_false_and_create_avoids_id_collisions() {
        let mut g = Groups::default();
        assert_eq!(
            g.create("Papers", Some("deadbeef".into())),
            Some("deadbeef".into())
        );
        // Renaming a nonexistent group ID must return false without mutating existing groups.
        assert!(!g.rename("missing", "Valid Name"));
        assert_eq!(g.groups.len(), 1);
        assert_eq!(g.groups[0].name, "Papers");

        // Explicit duplicate ID is rejected.
        assert_eq!(g.create("Other", Some("deadbeef".into())), None);

        // Collision loop skips existing IDs until a fresh ID is produced.
        let mut seq = ["deadbeef", "deadbeef", "cafebabe"].into_iter();
        let next = g.unique_id_with(|| seq.next().unwrap().to_owned());
        assert_eq!(next, "cafebabe");

        // Auto-generated IDs remain unique across many creations.
        let mut ids = std::collections::HashSet::from(["deadbeef".to_owned()]);
        for i in 0..32 {
            let id = g.create(&format!("Folder {i}"), None).unwrap();
            assert!(ids.insert(id), "generated duplicate group ID");
        }
    }
}
