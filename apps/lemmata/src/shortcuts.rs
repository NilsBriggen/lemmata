//! Every keyboard shortcut in one table (lib/shortcuts.ts): the app registers its global ones from
//! here, the editor takes its keys from here, and the shortcut sheet lists them, so the three can't
//! disagree. Keys use CodeMirror's notation: "Mod-Shift-p", where Mod is Ctrl (⌘ on a Mac).

use eframe::egui::{self, Key, Modifiers};
use std::collections::HashMap;

pub struct Shortcut {
    pub id: &'static str,
    /// Empty for pointer actions in the "Mouse" group: shown, never matched.
    pub keys: &'static str,
    /// A second key for the same action, e.g. F1 next to Ctrl+Shift+/.
    pub alt: Option<&'static str>,
    pub label: &'static str,
    pub group: &'static str,
}

const fn s(
    id: &'static str,
    keys: &'static str,
    label: &'static str,
    group: &'static str,
) -> Shortcut {
    Shortcut {
        id,
        keys,
        alt: None,
        label,
        group,
    }
}

pub const SHORTCUTS: &[Shortcut] = &[
    s("recompile", "Mod-Enter", "Recompile", "Project"),
    s("save", "Mod-s", "Save all files", "Project"),
    s("snapshot", "Mod-Shift-s", "Save a snapshot", "Project"),
    s("palette", "Mod-Shift-p", "Command palette", "Navigation"),
    s("quick-open", "Mod-p", "Open a file by name", "Navigation"),
    s("search", "Mod-Shift-f", "Search in project", "Navigation"),
    s("focus", "F11", "Focus mode", "Navigation"),
    s("close-tab", "Mod-w", "Close tab", "Navigation"),
    s("next-tab", "Ctrl-Tab", "Next tab", "Navigation"),
    s("prev-tab", "Ctrl-Shift-Tab", "Previous tab", "Navigation"),
    s(
        "goto-heading",
        "Mod-Shift-o",
        "Go to a section",
        "Navigation",
    ),
    s(
        "goto-symbol",
        "Mod-t",
        "Go to label or citation",
        "Navigation",
    ),
    s(
        "nav-back",
        if MAC { "Ctrl--" } else { "Alt-[" },
        "Go back",
        "Navigation",
    ),
    s(
        "nav-forward",
        if MAC { "Ctrl-Shift--" } else { "Alt-]" },
        "Go forward",
        "Navigation",
    ),
    s(
        "next-search-result",
        "F4",
        "Next search result",
        "Navigation",
    ),
    s(
        "prev-search-result",
        "Shift-F4",
        "Previous search result",
        "Navigation",
    ),
    s(
        "reopen-tab",
        "Mod-Shift-t",
        "Reopen the last closed tab",
        "Navigation",
    ),
    Shortcut {
        id: "shortcuts",
        keys: "Mod-Shift-/",
        alt: Some("F1"),
        label: "Keyboard shortcuts",
        group: "Navigation",
    },
    s("cite", "Mod-Shift-c", "Insert citation", "Writing"),
    s("symbols", "Mod-Shift-m", "Insert symbol", "Writing"),
    s("bold", "Mod-b", "Bold", "Writing"),
    // Not Ctrl+Alt+\: on many layouts AltGr types the backslash, and Windows reports AltGr as Ctrl+Alt.
    s("reindent", "Mod-Shift-i", "Reindent lines", "Writing"),
    s("italic", "Mod-i", "Italic", "Writing"),
    s("comment", "Mod-/", "Comment or uncomment lines", "Writing"),
    s(
        "wrap-env",
        "Mod-Shift-e",
        "Wrap selection in an environment",
        "Writing",
    ),
    s(
        "heading-down",
        "Mod-]",
        "Make heading one level deeper",
        "Writing",
    ),
    s(
        "heading-up",
        "Mod-[",
        "Make heading one level higher",
        "Writing",
    ),
    s("next-problem", "F8", "Next problem", "Editing"),
    s("prev-problem", "Shift-F8", "Previous problem", "Editing"),
    s("next-todo", "F7", "Next TODO", "Editing"),
    s("prev-todo", "Shift-F7", "Previous TODO", "Editing"),
    s("next-comment", "F9", "Next review comment", "Editing"),
    s(
        "prev-comment",
        "Shift-F9",
        "Previous review comment",
        "Editing",
    ),
    s("find", "Mod-f", "Find in file", "Editing"),
    Shortcut {
        id: "find-next",
        keys: "Mod-g",
        alt: Some("F3"),
        label: "Find next",
        group: "Editing",
    },
    Shortcut {
        id: "find-prev",
        keys: "Mod-Shift-g",
        alt: Some("Shift-F3"),
        label: "Find previous",
        group: "Editing",
    },
    s(
        "select-all-matches",
        "Mod-Shift-l",
        "Select all matches",
        "Editing",
    ),
    s("select-line", "Alt-l", "Select line", "Editing"),
    s("goto-line", "Mod-Alt-g", "Go to line", "Editing"),
    s("add-comment", "Mod-Alt-m", "Add a comment", "Editing"),
    s("move-line-up", "Alt-ArrowUp", "Move line up", "Editing"),
    s(
        "move-line-down",
        "Alt-ArrowDown",
        "Move line down",
        "Editing",
    ),
    s(
        "copy-line-up",
        "Shift-Alt-ArrowUp",
        "Duplicate line above",
        "Editing",
    ),
    s(
        "copy-line-down",
        "Shift-Alt-ArrowDown",
        "Duplicate line",
        "Editing",
    ),
    s(
        "add-cursor-above",
        "Mod-Alt-ArrowUp",
        "Add cursor above",
        "Editing",
    ),
    s(
        "add-cursor-below",
        "Mod-Alt-ArrowDown",
        "Add cursor below",
        "Editing",
    ),
    s(
        "match-bracket",
        "Mod-Shift-\\",
        "Jump to matching bracket",
        "Editing",
    ),
    s("delete-line", "Mod-Shift-k", "Delete line", "Editing"),
    s("select-next", "Mod-d", "Select next occurrence", "Editing"),
    s("undo", "Mod-z", "Undo", "Editing"),
    Shortcut {
        id: "redo",
        keys: "Mod-Shift-z",
        alt: Some("Mod-y"),
        label: "Redo",
        group: "Editing",
    },
    s("fold", "Ctrl-Shift-[", "Fold", "Editing"),
    s("unfold", "Ctrl-Shift-]", "Unfold", "Editing"),
    s("fold-all", "Ctrl-Alt-[", "Fold everything", "Editing"),
    s("unfold-all", "Ctrl-Alt-]", "Unfold everything", "Editing"),
    s("sync", "Mod-j", "Show this line in the PDF", "PDF"),
    s(
        "pdf-search",
        "Mod-f",
        "Search the PDF (when it has focus)",
        "PDF",
    ),
    s("definition", "F12", "Go to definition", "Editing"),
    s("references", "Shift-F12", "Find references", "Editing"),
    s("rename", "F2", "Rename symbol", "Editing"),
    Shortcut {
        id: "quick-fix",
        keys: "Alt-Enter",
        alt: if MAC { Some("Mod-.") } else { None },
        label: "Quick fix (spelling & grammar)",
        group: "Editing",
    },
    s("tree-rename", "F2", "Rename the selected file", "Files"),
    s(
        "tree-delete",
        "Delete",
        "Delete the selected files",
        "Files",
    ),
    s("tree-cut", "Mod-x", "Cut files", "Files"),
    s("tree-copy", "Mod-c", "Copy files", "Files"),
    s("tree-paste", "Mod-v", "Paste files", "Files"),
    s("tree-duplicate", "Mod-d", "Duplicate files", "Files"),
    s(
        "tree-undo",
        "Mod-z",
        "Undo the last file operation",
        "Files",
    ),
    s("tree-select-all", "Mod-a", "Select all files", "Files"),
    s(
        "tree-new-file",
        "Mod-n",
        "New file in the selected folder",
        "Files",
    ),
    s("tree-new-folder", "Mod-Shift-n", "New folder", "Files"),
    s(
        "mouse-dblclick",
        "",
        "Double-click in the PDF: jump to the source",
        "Mouse",
    ),
    s(
        "mouse-ctrl-click",
        "",
        if MAC {
            "⌘+click in the PDF: jump to the source"
        } else {
            "Ctrl+click in the PDF: jump to the source"
        },
        "Mouse",
    ),
    s(
        "mouse-right-file",
        "",
        "Right-click a file: file actions",
        "Mouse",
    ),
    s(
        "mouse-right-word",
        "",
        "Right-click a misspelled word: suggestions",
        "Mouse",
    ),
    s("present-view", "P", "Open presenter console", "Presenting"),
    s(
        "present-swap",
        "X",
        "Swap audience and presenter screens",
        "Presenting",
    ),
    s("present-overview", "G", "Slide overview grid", "Presenting"),
    s(
        "present-filmstrip",
        "M",
        "Toggle slide filmstrip",
        "Presenting",
    ),
    s("present-notes", "N", "Toggle speaker notes", "Presenting"),
    s(
        "present-whiteboard",
        "K",
        "Insert blank whiteboard slide",
        "Presenting",
    ),
    Shortcut {
        id: "present-blackout",
        keys: "B",
        alt: Some("."),
        label: "Blackout audience screen",
        group: "Presenting",
    },
    s(
        "present-whiteout",
        "W",
        "Whiteout audience screen",
        "Presenting",
    ),
    s("present-freeze", "F", "Freeze audience slide", "Presenting"),
    s("present-laser", "L", "Laser pointer", "Presenting"),
    s("present-spotlight", "S", "Spotlight cursor", "Presenting"),
    s("present-zoom", "Z", "Zoom lens", "Presenting"),
    s("present-pen", "D", "Draw slide annotations", "Presenting"),
    s(
        "present-highlighter",
        "U",
        "Translucent highlighter",
        "Presenting",
    ),
    s(
        "present-stroke-down",
        "[",
        "Smaller pen or highlighter stroke",
        "Presenting",
    ),
    s(
        "present-stroke-up",
        "]",
        "Larger pen or highlighter stroke",
        "Presenting",
    ),
    s(
        "present-clear",
        "Shift-C",
        "Clear slide annotations",
        "Presenting",
    ),
    s(
        "present-undo",
        "Mod-z",
        "Undo stroke or clear",
        "Presenting",
    ),
    s("present-timer", "T", "Start or pause timer", "Presenting"),
    s("present-reset", "R", "Reset timer", "Presenting"),
    Shortcut {
        id: "present-help",
        keys: "H",
        alt: Some("?"),
        label: "Presenter shortcuts help",
        group: "Presenting",
    },
    s(
        "present-next-section",
        "Shift-ArrowRight",
        "Next section",
        "Presenting",
    ),
    s(
        "present-prev-section",
        "Shift-ArrowLeft",
        "Previous section",
        "Presenting",
    ),
];

/// Keys the user chose instead of the default (Preferences → the shortcut sheet), by id. An
/// empty spec turns a shortcut off.
type Chosen = std::sync::RwLock<Vec<(&'static str, String)>>;

#[cfg(not(test))]
fn chosen_keys() -> &'static Chosen {
    static CHOSEN: Chosen = std::sync::RwLock::new(Vec::new());
    &CHOSEN
}

/// One per test thread: tests that load settings run side by side.
#[cfg(test)]
fn chosen_keys() -> &'static Chosen {
    thread_local!(static CHOSEN: &'static Chosen = Box::leak(Box::default()));
    CHOSEN.with(|c| *c)
}

/// Shortcuts whose keys come from the system (copy, cut, paste) or from arrow combinations the
/// editor handles together: shown, not changeable.
const FIXED: &[&str] = &[
    "move-line-up",
    "move-line-down",
    "copy-line-up",
    "copy-line-down",
    "add-cursor-above",
    "add-cursor-below",
    "match-bracket",
    "tree-cut",
    "tree-copy",
    "tree-paste",
];

pub fn editable(s: &Shortcut) -> bool {
    !s.keys.is_empty() && s.group != "Presenting" && !FIXED.contains(&s.id)
}

/// Bumped whenever the user's shortcut choices change, so the parsed-key cache is rebuilt (`E-13`).
fn key_generation() -> &'static std::sync::atomic::AtomicU64 {
    static G: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    &G
}

/// Effective keys, already parsed, by shortcut id; `None` until first asked.
type ParsedCache = std::sync::RwLock<
    Option<(
        u64,
        std::collections::HashMap<&'static str, Vec<(Modifiers, Key)>>,
    )>,
>;

#[cfg(not(test))]
fn parsed_cache() -> &'static ParsedCache {
    static CACHE: ParsedCache = std::sync::RwLock::new(None);
    &CACHE
}

/// One per test thread, like `chosen_keys`.
#[cfg(test)]
fn parsed_cache() -> &'static ParsedCache {
    thread_local!(static CACHE: &'static ParsedCache = Box::leak(Box::default()));
    CACHE.with(|c| *c)
}

/// Takes the user's keys from the settings. Unknown ids, specs that don't parse and fixed
/// shortcuts are left out.
pub fn choose(chosen: &std::collections::BTreeMap<String, String>) {
    let list = SHORTCUTS
        .iter()
        .filter(|s| editable(s))
        .filter_map(|s| {
            let spec = chosen.get(s.id)?;
            (spec.is_empty() || parse(spec).is_some()).then(|| (s.id, spec.clone()))
        })
        .collect();
    if let Ok(mut c) = chosen_keys().write() {
        *c = list;
    }
    key_generation().fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn chosen(id: &str) -> Option<String> {
    chosen_keys()
        .read()
        .ok()?
        .iter()
        .find(|(i, _)| *i == id)
        .map(|(_, k)| k.clone())
}

/// The keys in effect: the user's, else the default and its second key.
pub fn specs(s: &Shortcut) -> Vec<String> {
    match chosen(s.id) {
        Some(k) if k.is_empty() => Vec::new(),
        Some(k) => vec![k],
        None => [Some(s.keys), s.alt]
            .into_iter()
            .flatten()
            .map(String::from)
            .collect(),
    }
}

/// Whether a key press is shortcut `id`, by any of its keys in effect.
pub fn pressed(id: &str, mods: Modifiers, key: Key) -> bool {
    with_parsed(id, |parsed| {
        parsed
            .iter()
            .any(|&(m, k)| matches_parsed(m, k, mods, key, MAC))
    })
}

/// The parsed keys in effect for `id`, from a cache rebuilt only when the user's choices change
/// (`E-13`): the key handler asks this dozens of times per keystroke.
fn with_parsed(id: &str, f: impl FnOnce(&[(Modifiers, Key)]) -> bool) -> bool {
    let generation = key_generation().load(std::sync::atomic::Ordering::Relaxed);
    {
        let cache = parsed_cache().read().unwrap();
        if let Some((g, map)) = cache.as_ref()
            && *g == generation
        {
            return map.get(id).is_some_and(|v| f(v));
        }
    }
    let map = build_parsed();
    let hit = map.get(id).is_some_and(|v| f(v));
    *parsed_cache().write().unwrap() = Some((generation, map));
    hit
}

fn build_parsed() -> HashMap<&'static str, Vec<(Modifiers, Key)>> {
    SHORTCUTS
        .iter()
        .map(|s| {
            let parsed = specs(s)
                .into_iter()
                .filter_map(|spec| parse(&spec))
                .collect();
            (s.id, parsed)
        })
        .collect()
}

/// The main key in effect for `id` ("" when there is none).
pub fn keys_of(id: &str) -> String {
    SHORTCUTS
        .iter()
        .find(|s| s.id == id)
        .and_then(|s| specs(s).first().cloned())
        .unwrap_or_default()
}

/// A key press as a spec, for recording a shortcut: "Mod-Shift-p". None for a letter, digit or
/// sign without Ctrl, ⌘ or Alt, which would stop that key from typing.
pub fn spec_of(mods: Modifiers, key: Key) -> Option<String> {
    let typed = key.name().chars().count() == 1
        || matches!(
            key,
            Key::Space
                | Key::Enter
                | Key::Tab
                | Key::Backspace
                | Key::Delete
                | Key::ArrowUp
                | Key::ArrowDown
                | Key::ArrowLeft
                | Key::ArrowRight
                | Key::Home
                | Key::End
                | Key::PageUp
                | Key::PageDown
                | Key::Escape
        );
    if typed && !(mods.command || mods.mac_cmd || mods.ctrl || mods.alt) {
        return None;
    }
    let mut parts = Vec::new();
    if mods.command || mods.mac_cmd || (!MAC && mods.ctrl) {
        parts.push("Mod");
    }
    if MAC && mods.ctrl {
        parts.push("Ctrl");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }
    let name = match key {
        Key::Slash => "/".to_owned(),
        Key::Questionmark if mods.shift => "/".to_owned(),
        Key::OpenBracket => "[".to_owned(),
        Key::OpenCurlyBracket if mods.shift => "[".to_owned(),
        Key::CloseBracket => "]".to_owned(),
        Key::CloseCurlyBracket if mods.shift => "]".to_owned(),
        Key::Backslash => "\\".to_owned(),
        Key::Minus => "-".to_owned(),
        Key::Equals => "=".to_owned(),
        Key::Comma => ",".to_owned(),
        Key::Period => ".".to_owned(),
        other => {
            let n = other.name();
            if n.chars().count() == 1 {
                n.to_lowercase()
            } else {
                n.to_owned()
            }
        }
    };
    parts.push(&name);
    let spec = parts.join("-");
    parse(&spec).is_some().then_some(spec)
}

/// True when two shortcut specs would match the same key press (accounting for aliases such as
/// `Mod-Shift-?` vs `Mod-Shift-/` or `Shift-[` vs `{`).
pub fn specs_clash(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let Some((ma, ka)) = parse(a) else {
        return false;
    };
    let Some((mb, kb)) = parse(b) else {
        return false;
    };
    matches_spec(a, mb, kb) || matches_spec(b, ma, ka)
}

const MAC: bool = lemmata_env::platform::IS_MACOS;

/// "Mod-Shift-p" → "Ctrl+Shift+P" (or ⌘⇧P on a Mac).
pub fn display(keys: impl AsRef<str>) -> String {
    let parts = split(keys.as_ref());
    let (key, mods) = parts.split_last().unwrap_or((&"", &[]));
    let mods: Vec<&str> = mods
        .iter()
        .map(|m| match (*m, MAC) {
            ("Mod", true) => "⌘",
            ("Mod", false) | ("Ctrl", false) => "Ctrl",
            ("Shift", true) => "⇧",
            ("Alt", true) => "⌥",
            ("Ctrl", true) => "⌃",
            (m, _) => m,
        })
        .collect();
    let shown = if key.chars().count() == 1 {
        key.to_uppercase()
    } else {
        (*key).to_owned()
    };
    let mut all: Vec<String> = mods.into_iter().map(String::from).collect();
    all.push(shown);
    all.join(if MAC { "" } else { "+" })
}

/// "Ctrl+Shift+/ / F1": both keys of an entry, as the sheet shows them.
pub fn key_label(s: &Shortcut) -> String {
    specs(s)
        .into_iter()
        .filter(|k| !k.is_empty())
        .map(display)
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Does a search-box query match a shortcut's label or its key text?
pub fn matches_query(s: &Shortcut, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let keys = format!("{} {}", specs(s).join(" "), key_label(s)).to_lowercase();
    s.label.to_lowercase().contains(&q) || keys.contains(&q)
}

/// Splits on `-` that separate parts, so "Mod--" (the minus key) still works.
fn split(spec: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let b = spec.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'-' && i > start && i + 1 < b.len() {
            out.push(&spec[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    out.push(&spec[start..]);
    out
}

fn key_of(name: &str) -> Option<Key> {
    Some(match name {
        "/" => Key::Slash,
        "?" => Key::Questionmark,
        "[" => Key::OpenBracket,
        "]" => Key::CloseBracket,
        "\\" => Key::Backslash,
        "-" => Key::Minus,
        "=" => Key::Equals,
        "," => Key::Comma,
        "." => Key::Period,
        n if n.chars().count() == 1 => Key::from_name(&n.to_uppercase())?,
        n => Key::from_name(n)?,
    })
}

/// The key and modifiers a spec stands for.
pub fn parse(spec: &str) -> Option<(Modifiers, Key)> {
    parse_for(spec, MAC)
}

fn parse_for(spec: &str, mac: bool) -> Option<(Modifiers, Key)> {
    let parts = split(spec);
    let (key, mods) = parts.split_last()?;
    let mut m = Modifiers::NONE;
    for p in mods {
        match *p {
            "Mod" => m.command = true,
            "Ctrl" => m.ctrl = true,
            "Shift" => m.shift = true,
            "Alt" => m.alt = true,
            _ => return None,
        }
    }
    if m.command {
        if mac {
            m.mac_cmd = true;
        } else {
            m.ctrl = true;
        }
    }
    Some((m, key_of(key)?))
}

/// Does this key press match the spec? Mod-Shift-/ also matches with the key reported as "?".
pub fn matches_spec(spec: &str, mods: Modifiers, key: Key) -> bool {
    matches_spec_for(spec, mods, key, MAC)
}

fn matches_spec_for(spec: &str, mods: Modifiers, key: Key, mac: bool) -> bool {
    let Some((want, want_key)) = parse_for(spec, mac) else {
        return false;
    };
    matches_parsed(want, want_key, mods, key, mac)
}

/// The matching half of [`matches_spec_for`], on already-parsed keys (`E-13`).
fn matches_parsed(want: Modifiers, want_key: Key, mods: Modifiers, key: Key, mac: bool) -> bool {
    let primary_ok = if mac {
        // On macOS, Cmd (`mac_cmd`/`Mod`) and Ctrl (`ctrl`) are distinct modifiers (`BUG-034`).
        let cmd = mods.mac_cmd || (mods.command && !mods.ctrl);
        let want_cmd = want.mac_cmd || want.command;
        cmd == want_cmd && mods.ctrl == want.ctrl
    } else {
        let ctrl = mods.ctrl || mods.mac_cmd || mods.command;
        let want_ctrl = want.ctrl || want.mac_cmd || want.command;
        ctrl == want_ctrl
    };
    // German and French keyboards type `/` with Shift+7: Mod-/ arrives with Shift held, so a
    // shifted slash is Mod-/, and Mod-Shift-/ is the `?` key (Shift+/ on US keyboards).
    let shifted_slash = want_key == Key::Slash && !want.shift && mods.shift && key == Key::Slash;
    primary_ok
        && (mods.shift == want.shift || shifted_slash)
        && mods.alt == want.alt
        && if want_key == Key::Slash && want.shift {
            key == Key::Questionmark
        } else {
            key == want_key
                || (want_key == Key::Slash && key == Key::Questionmark)
                // Shift-[ arrives as `{` on most layouts.
                || (want_key == Key::OpenBracket && key == Key::OpenCurlyBracket)
                || (want_key == Key::CloseBracket && key == Key::CloseCurlyBracket)
        }
}

/// Takes the key press of shortcut `id` out of this frame's input, if there is one.
pub fn consume(ctx: &egui::Context, id: &str) -> bool {
    if !SHORTCUTS.iter().any(|s| s.id == id) {
        return false;
    }
    ctx.input_mut(|i| {
        let mut hit = false;
        i.events.retain(|e| match e {
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if !hit && pressed(id, *modifiers, *key) => {
                hit = true;
                false
            }
            _ => true,
        });
        hit
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_shifted_slash_is_the_comment_shortcut() {
        let ctrl_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        assert!(matches_spec("Mod-/", ctrl_shift, Key::Slash));
        assert!(!matches_spec("Mod-Shift-/", ctrl_shift, Key::Slash));
        assert!(matches_spec("Mod-Shift-/", ctrl_shift, Key::Questionmark));
        assert!(matches_spec("Mod-/", Modifiers::COMMAND, Key::Slash));
    }

    use super::*;

    // shortcuts.test.ts: shortcut search
    #[test]
    fn recorded_keys_read_back_and_replace_the_default() {
        let press = |m: Modifiers, k: Key| spec_of(m, k);
        let shift = Modifiers::SHIFT;
        assert_eq!(
            press(Modifiers::COMMAND | shift, Key::P).as_deref(),
            Some("Mod-Shift-p")
        );
        assert_eq!(press(Modifiers::NONE, Key::F2).as_deref(), Some("F2"));
        assert_eq!(
            press(Modifiers::COMMAND, Key::Slash).map(|s| parse(&s).is_some()),
            Some(true)
        );
        assert_eq!(
            press(Modifiers::NONE, Key::X),
            None,
            "a bare letter would stop typing"
        );
        assert_eq!(press(shift, Key::X), None);
        assert_eq!(
            press(Modifiers::NONE, Key::Backspace),
            None,
            "bare Backspace cannot be bound"
        );
        assert_eq!(
            press(Modifiers::NONE, Key::Delete),
            None,
            "bare Delete cannot be bound"
        );

        // A shortcut no other test presses; set back at the end.
        let mut chosen = std::collections::BTreeMap::new();
        chosen.insert("goto-heading".to_string(), "Mod-Alt-h".to_string());
        chosen.insert("tree-copy".to_string(), "Mod-Alt-c".to_string());
        chosen.insert("nonsense".to_string(), "Mod-Alt-n".to_string());
        choose(&chosen);
        let owned: String = keys_of("goto-heading");
        assert_eq!(owned, "Mod-Alt-h");
        assert_eq!(
            keys_of("tree-copy"),
            "Mod-c",
            "fixed shortcuts keep their keys"
        );
        let ctx = egui::Context::default();
        let key = |k: Key, m: Modifiers| egui::Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: m,
        };
        let frame = |events: Vec<egui::Event>, id: &str| {
            let mut hit = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| hit = consume(ui.ctx(), id),
            );
            out.textures_delta.clear();
            hit
        };
        let alt_cmd = Modifiers::COMMAND | Modifiers::ALT;
        assert!(frame(vec![key(Key::H, alt_cmd)], "goto-heading"));
        assert!(!frame(
            vec![key(Key::O, Modifiers::COMMAND | shift)],
            "goto-heading"
        ));
        chosen.insert("goto-heading".to_string(), String::new());
        choose(&chosen);
        assert_eq!(keys_of("goto-heading"), "", "turned off");
        choose(&Default::default());
        assert_eq!(keys_of("goto-heading"), "Mod-Shift-o");
    }

    #[test]
    fn the_sheet_searches_labels_and_keys() {
        let find = |q: &str| {
            SHORTCUTS
                .iter()
                .filter(|s| matches_query(s, q))
                .map(|s| s.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(find("").len(), SHORTCUTS.len());
        assert!(find("KEYBOARD").contains(&"shortcuts"));
        assert!(find("f1").contains(&"shortcuts"));
        assert!(find("shift-f8").contains(&"prev-problem"));
        assert!(find("no such thing at all").is_empty());
        let s = SHORTCUTS.iter().find(|x| x.id == "shortcuts").unwrap();
        assert!(key_label(s).ends_with(" / F1"));
    }

    #[test]
    fn specs_parse_and_match() {
        let mod_shift = Modifiers {
            ctrl: !MAC,
            mac_cmd: MAC,
            shift: true,
            command: true,
            ..Modifiers::NONE
        };
        assert!(matches_spec("Mod-Shift-p", mod_shift, Key::P));
        assert!(!matches_spec("Mod-p", mod_shift, Key::P));
        assert!(matches_spec("Mod-Shift-/", mod_shift, Key::Questionmark));
        assert!(matches_spec("F8", Modifiers::NONE, Key::F8));
        assert!(matches_spec(
            "Mod-]",
            Modifiers {
                ctrl: !MAC,
                mac_cmd: MAC,
                command: true,
                ..Modifiers::NONE
            },
            Key::CloseBracket
        ));
        assert!(matches_spec(
            "Shift-Alt-ArrowDown",
            Modifiers {
                shift: true,
                alt: true,
                ..Modifiers::NONE
            },
            Key::ArrowDown
        ));
        assert_eq!(split("Mod--"), vec!["Mod", "-"]);
    }

    #[test]
    fn macos_ctrl_and_cmd_are_matched_separately() {
        // BUG-034: on macOS, Ctrl+key must not match Mod-key and Cmd+key must not match Ctrl-key.
        let mac_cmd = Modifiers {
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        let mac_ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        let mac_both = Modifiers {
            ctrl: true,
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        assert!(matches_spec_for("Mod-w", mac_cmd, Key::W, true));
        assert!(!matches_spec_for("Mod-w", mac_ctrl, Key::W, true));
        assert!(!matches_spec_for("Mod-w", mac_both, Key::W, true));
        assert!(matches_spec_for("Ctrl-Tab", mac_ctrl, Key::Tab, true));
        assert!(!matches_spec_for("Ctrl-Tab", mac_cmd, Key::Tab, true));
        assert!(!matches_spec_for("Ctrl-Tab", mac_both, Key::Tab, true));
        assert!(matches_spec_for("Mod-Ctrl-w", mac_both, Key::W, true));
        assert!(!matches_spec_for("Mod-Ctrl-w", mac_cmd, Key::W, true));
        assert!(!matches_spec_for("Mod-Ctrl-w", mac_ctrl, Key::W, true));
        // Non-macOS keeps Mod == Ctrl.
        assert!(matches_spec_for("Mod-w", mac_ctrl, Key::W, false));
        assert!(matches_spec_for("Ctrl-Tab", mac_ctrl, Key::Tab, false));
    }

    #[test]
    fn bare_navigation_and_escape_keys_cannot_be_bound() {
        // BUG-112: bare navigation and Escape keys (with or without Shift) are rejected by spec_of.
        for key in [
            Key::ArrowUp,
            Key::ArrowDown,
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
            Key::Escape,
        ] {
            assert_eq!(spec_of(Modifiers::NONE, key), None, "bare {key:?}");
            assert_eq!(spec_of(Modifiers::SHIFT, key), None, "shift {key:?}");
            // With Alt or Command, binding is still permitted.
            assert!(
                spec_of(Modifiers::ALT, key).is_some(),
                "Alt+{key:?} should still be bindable"
            );
        }
    }

    #[test]
    fn display_reads_like_the_svelte_sheet() {
        if !MAC {
            assert_eq!(display("Mod-Shift-p"), "Ctrl+Shift+P");
            assert_eq!(display("F11"), "F11");
            assert_eq!(display("Alt-ArrowUp"), "Alt+ArrowUp");
        }
    }

    #[test]
    fn spec_canonicalization_and_clash_symmetry() {
        let mod_shift = Modifiers {
            command: true,
            ctrl: !MAC,
            mac_cmd: MAC,
            shift: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            spec_of(mod_shift, Key::Questionmark).as_deref(),
            Some("Mod-Shift-/")
        );
        assert!(specs_clash("Mod-Shift-?", "Mod-Shift-/"));
        assert!(specs_clash("Mod-Shift-/", "Mod-Shift-?"));
        assert!(specs_clash("Mod-Shift-[", "Mod-Shift-{"));
        assert!(!specs_clash("Mod-s", "Mod-b"));
    }

    #[test]
    fn wr10_quick_fix_shortcut_uses_alt_enter_and_avoids_linux_ctrl_period() {
        let alt = Modifiers {
            alt: true,
            ..Modifiers::NONE
        };
        assert!(pressed("quick-fix", alt, Key::Enter));
        assert!(matches_spec_for("Alt-Enter", alt, Key::Enter, true));
        assert!(matches_spec_for("Alt-Enter", alt, Key::Enter, false));
        // macOS also supports Cmd+.; non-macOS intentionally does NOT bind Ctrl+. (Linux IBus emoji hijack).
        let mac_cmd = Modifiers {
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        let linux_ctrl = Modifiers {
            ctrl: true,
            command: true,
            ..Modifiers::NONE
        };
        assert!(matches_spec_for("Mod-.", mac_cmd, Key::Period, true));
        if !MAC {
            assert!(!pressed("quick-fix", linux_ctrl, Key::Period));
        }
    }

    /// True iff some concrete `(Modifiers, Key)` press simultaneously matches BOTH `a` and `b`.
    fn specs_clash_for(a: &str, b: &str, mac: bool) -> bool {
        let candidates = |spec: &str| -> Vec<(Modifiers, Key)> {
            let Some((m, k)) = parse_for(spec, mac) else {
                return Vec::new();
            };
            let mut out = vec![(m, k)];
            match k {
                Key::Slash => out.push((m, Key::Questionmark)),
                Key::OpenBracket => out.push((m, Key::OpenCurlyBracket)),
                Key::CloseBracket => out.push((m, Key::CloseCurlyBracket)),
                _ => {}
            }
            out
        };
        candidates(a)
            .into_iter()
            .chain(candidates(b))
            .any(|(m, k)| matches_spec_for(a, m, k, mac) && matches_spec_for(b, m, k, mac))
    }

    #[test]
    fn shortcuts_have_unique_ids_valid_specs_and_no_same_scope_collisions() {
        let mut ids = std::collections::HashSet::new();
        for sc in SHORTCUTS {
            assert!(ids.insert(sc.id), "duplicate shortcut id: {}", sc.id);
        }

        // Scope buckets where bindings compete simultaneously.
        let scope_of = |sc: &Shortcut| -> &'static str {
            match sc.group {
                "Project" | "Navigation" | "Writing" | "Editing" => "global-editor",
                "PDF" if sc.id == "sync" => "global-editor",
                "PDF" => "pdf",
                "Files" => "files",
                "Presenting" => "presenting",
                "Mouse" => "mouse",
                other => panic!("unexpected shortcut group: {other}"),
            }
        };

        for mac in [false, true] {
            let mut by_scope: std::collections::HashMap<&'static str, Vec<(&'static str, String)>> =
                std::collections::HashMap::new();
            for sc in SHORTCUTS {
                let mut entries: Vec<String> = Vec::new();
                // Verify both platform variants of nav-back / nav-forward regardless of host OS.
                let primary = match sc.id {
                    "nav-back" => {
                        if mac {
                            "Ctrl--"
                        } else {
                            "Alt-["
                        }
                    }
                    "nav-forward" => {
                        if mac {
                            "Ctrl-Shift--"
                        } else {
                            "Alt-]"
                        }
                    }
                    _ => sc.keys,
                };
                if !primary.is_empty() {
                    assert!(
                        parse_for(primary, mac).is_some(),
                        "shortcut {} primary spec {:?} failed to parse (mac={mac})",
                        sc.id,
                        primary
                    );
                    entries.push(primary.to_owned());
                }
                let alt = match sc.id {
                    "quick-fix" => mac.then_some("Mod-."),
                    _ => sc.alt,
                };
                if let Some(a) = alt {
                    assert!(
                        parse_for(a, mac).is_some(),
                        "shortcut {} alt spec {:?} failed to parse (mac={mac})",
                        sc.id,
                        a
                    );
                    entries.push(a.to_owned());
                }
                let scope = scope_of(sc);
                let bucket = by_scope.entry(scope).or_default();
                for spec in entries {
                    for (prev_id, prev_spec) in bucket.iter() {
                        assert!(
                            !specs_clash_for(prev_spec, &spec, mac),
                            "shortcut collision in scope {scope:?} (mac={mac}): {prev_id} ({prev_spec}) vs {} ({spec})",
                            sc.id
                        );
                    }
                    bucket.push((sc.id, spec));
                }
            }
        }

        // Verify Phase 5 additions parse & match cleanly on both platforms.
        assert!(matches_spec_for(
            "Alt-[",
            Modifiers::ALT,
            Key::OpenBracket,
            false
        ));
        assert!(matches_spec_for(
            "Alt-]",
            Modifiers::ALT,
            Key::CloseBracket,
            false
        ));
        assert!(matches_spec_for(
            "Ctrl--",
            Modifiers::CTRL,
            Key::Minus,
            true
        ));
        assert!(matches_spec_for(
            "Ctrl-Shift--",
            Modifiers::CTRL | Modifiers::SHIFT,
            Key::Minus,
            true
        ));
        assert!(matches_spec_for("F4", Modifiers::NONE, Key::F4, false));
        assert!(matches_spec_for(
            "Shift-F4",
            Modifiers::SHIFT,
            Key::F4,
            false
        ));
        assert!(matches_spec_for("Shift-C", Modifiers::SHIFT, Key::C, false));
        assert!(!matches_spec_for("Shift-C", Modifiers::NONE, Key::C, false));
        assert!(matches_spec_for(
            "?",
            Modifiers::NONE,
            Key::Questionmark,
            false
        ));
        assert!(
            SHORTCUTS
                .iter()
                .any(|sc| sc.id == "present-swap" && sc.keys == "X")
        );
        assert!(
            SHORTCUTS
                .iter()
                .any(|sc| sc.id == "present-clear" && sc.keys == "Shift-C")
        );
        assert!(
            SHORTCUTS
                .iter()
                .any(|sc| sc.id == "goto-symbol" && sc.keys == "Mod-t")
        );
    }
}
