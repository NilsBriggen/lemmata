//! The logic behind the file tree (treeModel.ts): sorting, the rows on screen and which files open.

use crate::screens::library::natural_cmp;
use lemmata_project::Entry;
use std::collections::HashSet;

use crate::paths::FileKey;

fn ext(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => name[i + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// A sorted copy of the tree: "name", "type", "modified" or "size". Folders always sort by name;
/// `folders_first` keeps them above files.
/// The tree as drawn: each entry (a folder without its children), its depth and, for a folder,
/// how many files it holds; and what it was made from.
pub struct Rows {
    pub sort: String,
    pub folders_first: bool,
    pub collapsed: HashSet<FileKey>,
    pub rows: std::rc::Rc<Vec<(Entry, usize, usize)>>,
}

impl Rows {
    pub fn new(
        entries: &[Entry],
        sort: &str,
        folders_first: bool,
        collapsed: &HashSet<FileKey>,
    ) -> Self {
        let sorted = sort_entries(entries, sort, folders_first);
        let rows = flatten(&sorted, collapsed)
            .into_iter()
            .map(|(e, depth)| {
                let count = if e.is_dir { count_files(e) } else { 0 };
                let bare = Entry {
                    name: e.name.clone(),
                    path: e.path.clone(),
                    is_dir: e.is_dir,
                    size: e.size,
                    modified: e.modified,
                    children: Vec::new(),
                    path_os: e.path_os.clone(),
                    name_os: e.name_os.clone(),
                };
                (bare, depth, count)
            })
            .collect();
        Self {
            sort: sort.to_owned(),
            folders_first,
            collapsed: collapsed.clone(),
            rows: std::rc::Rc::new(rows),
        }
    }

    pub fn fits(&self, sort: &str, folders_first: bool, collapsed: &HashSet<FileKey>) -> bool {
        self.sort == sort && self.folders_first == folders_first && self.collapsed == *collapsed
    }
}

pub fn sort_entries(entries: &[Entry], mode: &str, folders_first: bool) -> Vec<Entry> {
    let mut v: Vec<Entry> = entries
        .iter()
        .map(|e| {
            if e.is_dir {
                Entry {
                    children: sort_entries(&e.children, mode, folders_first),
                    ..e.clone()
                }
            } else {
                e.clone()
            }
        })
        .collect();
    v.sort_by(|a, b| {
        if folders_first && a.is_dir != b.is_dir {
            return if a.is_dir {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
        }
        let by_name = || natural_cmp(&a.name, &b.name);
        // Mixed with files, folders sort by the same key, or the order isn't total.
        if folders_first && a.is_dir && b.is_dir {
            return by_name();
        }
        match mode {
            "type" => ext(&a.name).cmp(&ext(&b.name)).then_with(by_name),
            "modified" => b.modified.cmp(&a.modified).then_with(by_name),
            "size" => b.size.cmp(&a.size).then_with(by_name),
            _ => by_name(),
        }
    });
    v
}

/// The rows on screen, top to bottom, with their depth, skipping collapsed folders' insides.
pub fn flatten<'a>(entries: &'a [Entry], collapsed: &HashSet<FileKey>) -> Vec<(&'a Entry, usize)> {
    fn walk<'a>(
        list: &'a [Entry],
        collapsed: &HashSet<FileKey>,
        depth: usize,
        out: &mut Vec<(&'a Entry, usize)>,
    ) {
        for e in list {
            out.push((e, depth));
            // By the exact key: a non-UTF-8 folder's lossy `path` is not its key (F10).
            let folded = e
                .path_exact()
                .map(FileKey::from_rel)
                .is_some_and(|k| collapsed.contains(&k));
            if e.is_dir && !folded {
                walk(&e.children, collapsed, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(entries, collapsed, 0, &mut out);
    out
}

pub fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Files the editor opens as text. Everything that opens anywhere uses this.
pub fn is_text_file(path: &str) -> bool {
    is_text_file_path(std::path::Path::new(path))
}

/// [`is_text_file`] on the exact path: the extension decides, so an invalid byte in the
/// stem still opens (`bad\xff.tex`), and a name that isn't valid UTF-8 is never guessed.
pub fn is_text_file_path(path: &std::path::Path) -> bool {
    const EXT: &[&str] = &[
        "tex", "bib", "sty", "cls", "bst", "bbx", "cbx", "tikz", "txt", "md", "markdown", "toml",
        "csv", "tsv", "json", "yml", "yaml", "xml", "ini", "cfg", "conf", "py", "r", "m", "jl",
        "sh", "lua",
    ];
    const NAMES: &[&str] = &[
        ".latexmkrc",
        "latexmkrc",
        "makefile",
        "readme",
        "license",
        "changelog",
        ".gitignore",
        ".gitattributes",
        ".editorconfig",
    ];
    ext_is_path(path, EXT)
        || path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| NAMES.iter().any(|w| n.eq_ignore_ascii_case(w)))
}

/// Whether the exact name's extension is one of `wanted`.
fn ext_is_path(path: &std::path::Path, wanted: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| wanted.iter().any(|w| e.eq_ignore_ascii_case(w)))
}

/// Whether `name`'s extension is one of `wanted`, compared without lowercasing the whole name.
fn ext_is(name: &str, wanted: &[&str]) -> bool {
    let Some(i) = name.rfind('.') else {
        return false;
    };
    i > 0 && wanted.iter().any(|w| name[i + 1..].eq_ignore_ascii_case(w))
}

/// Images and PDFs open in a read-only viewer tab.
pub fn is_viewer_file(path: &str) -> bool {
    is_viewer_file_path(std::path::Path::new(path))
}

/// [`is_viewer_file`] on the exact path.
pub fn is_viewer_file_path(path: &std::path::Path) -> bool {
    ext_is_path(
        path,
        &[
            "png", "jpg", "jpeg", "gif", "webp", "svg", "pdf", "tif", "tiff", "bmp",
        ],
    )
}

pub fn is_tex(path: &str) -> bool {
    is_tex_path(std::path::Path::new(path))
}

/// [`is_tex`] on the exact path.
pub fn is_tex_path(path: &std::path::Path) -> bool {
    ext_is_path(path, &["tex", "sty", "cls"])
}

/// Files (not folders) under an entry, for the folder badge.
pub fn count_files(e: &Entry) -> usize {
    if e.is_dir {
        e.children.iter().map(count_files).sum()
    } else {
        1
    }
}

pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 - 512 {
        // Up to the last 512 bytes: those round to "1024 KB", and are shown as MB.
        let k = bytes as f64 / 1024.0;
        if bytes < 10 * 1024 {
            format!("{k:.1} KB")
        } else {
            format!("{k:.0} KB")
        }
    } else {
        format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

pub fn find<'a>(entries: &'a [Entry], path: &str) -> Option<&'a Entry> {
    for e in entries {
        if e.path == path {
            return Some(e);
        }
        if e.is_dir && path.starts_with(&format!("{}/", e.path)) {
            return find(&e.children, path);
        }
    }
    None
}

/// [`find`] by exact key: a non-UTF-8 entry is found by its bytes, never by its lossy path.
pub fn find_exact<'a>(entries: &'a [Entry], key: &FileKey) -> Option<&'a Entry> {
    for e in entries {
        let Some(rel) = e.path_exact() else {
            continue;
        };
        if rel.eq_path(key.rel().as_path()) {
            return Some(e);
        }
        if e.is_dir
            && key.rel().as_path().starts_with(rel.as_path())
            && let Some(found) = find_exact(&e.children, key)
        {
            return Some(found);
        }
    }
    None
}

/// A row's name for display: the exact bytes as text, invalid ones as `\xNN`, so two
/// look-alike names still differ (UTF-8 names are shown unchanged).
pub fn display_name(e: &Entry) -> String {
    lemmata_env::fs::display_escaped(std::path::Path::new(e.name_exact()))
}

/// The icon kind of a file, by extension (Tree.svelte `kind`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Tex,
    Bib,
    Image,
    Code,
    Config,
    File,
}

pub fn kind(name: &str) -> Kind {
    // Compared in place: this runs for every row every frame.
    if ext_is(name, &["tex"]) {
        Kind::Tex
    } else if ext_is(name, &["bib"]) {
        Kind::Bib
    } else if ext_is(
        name,
        &[
            "png", "jpg", "jpeg", "pdf", "eps", "svg", "gif", "tif", "tiff", "bmp",
        ],
    ) {
        Kind::Image
    } else if ext_is(name, &["sty", "cls", "bst", "bbx", "cbx", "tikz"]) {
        Kind::Code
    } else if ext_is(name, &["toml"]) {
        Kind::Config
    } else {
        Kind::File
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_just_below_a_megabyte_is_not_1024_kb() {
        assert_eq!(format_size(1_048_575), "1.0 MB");
        assert_eq!(format_size(1_040_000), "1016 KB");
    }

    fn f(path: &str, size: u64, modified: u64) -> Entry {
        Entry {
            name: base_name(path).into(),
            path: path.into(),
            is_dir: false,
            size,
            modified,
            children: vec![],
            path_os: None,
            name_os: None,
        }
    }
    fn d(path: &str, children: Vec<Entry>) -> Entry {
        Entry {
            name: base_name(path).into(),
            path: path.into(),
            is_dir: true,
            size: 0,
            modified: 0,
            children,
            path_os: None,
            name_os: None,
        }
    }

    #[test]
    fn folders_mixed_with_files_sort_by_the_same_key() {
        let mut a = d("a", vec![]);
        a.modified = 1;
        let mut b = d("b", vec![]);
        b.modified = 5;
        let tree = vec![a, f("f.tex", 1, 3), b];
        let names: Vec<_> = sort_entries(&tree, "modified", false)
            .iter()
            .map(|e| e.name.clone())
            .collect();
        assert_eq!(names, ["b", "f.tex", "a"]);
    }

    #[test]
    fn sorts_by_mode_with_folders_first() {
        let tree = vec![
            f("b.tex", 10, 3),
            d("figs", vec![f("figs/z.png", 1, 1), f("figs/a.png", 1, 2)]),
            f("a10.tex", 30, 1),
            f("a2.bib", 20, 2),
        ];
        let names = |v: &[Entry]| v.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(&sort_entries(&tree, "name", true)),
            ["figs", "a2.bib", "a10.tex", "b.tex"]
        );
        assert_eq!(
            names(&sort_entries(&tree, "type", true)),
            ["figs", "a2.bib", "a10.tex", "b.tex"]
        );
        assert_eq!(
            names(&sort_entries(&tree, "size", false)),
            ["a10.tex", "a2.bib", "b.tex", "figs"]
        );
        assert_eq!(
            names(&sort_entries(&tree, "modified", true)),
            ["figs", "b.tex", "a2.bib", "a10.tex"]
        );
        assert_eq!(
            names(&sort_entries(&tree, "name", true)[0].children),
            ["a.png", "z.png"]
        );
    }

    #[test]
    fn flattens_skipping_collapsed_folders() {
        let tree = vec![d("ch", vec![f("ch/a.tex", 1, 1)]), f("main.tex", 1, 1)];
        let rows = |c: &HashSet<FileKey>| {
            flatten(&tree, c)
                .into_iter()
                .map(|(e, depth)| (e.path.clone(), depth))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(&HashSet::new()),
            vec![
                ("ch".into(), 0),
                ("ch/a.tex".into(), 1),
                ("main.tex".into(), 0)
            ]
        );
        assert_eq!(
            rows(&HashSet::from([FileKey::from("ch")])),
            vec![("ch".into(), 0), ("main.tex".into(), 0)]
        );
        assert_eq!(count_files(&tree[0]), 1);
        assert_eq!(
            find(&tree, "ch/a.tex").map(|e| e.name.as_str()),
            Some("a.tex")
        );
    }

    #[cfg(unix)]
    #[test]
    fn collapse_is_by_exact_key_not_the_lossy_path() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let rel =
            lemmata_project::RelPath::parse(std::path::Path::new(OsStr::from_bytes(b"ch/bad\xff")))
                .unwrap();
        let dir = Entry {
            name: "bad\u{fffd}".into(),
            path: rel.display().into_owned(),
            is_dir: true,
            size: 0,
            modified: 0,
            children: vec![f("child.tex", 1, 1)],
            path_os: Some(rel.clone()),
            name_os: None,
        };
        let tree = vec![dir];
        let key = FileKey::from_rel(rel);
        // The exact key folds the folder...
        assert_eq!(flatten(&tree, &HashSet::from([key])).len(), 1);
        // ...while the lossy display name (a different key) does not.
        assert_eq!(
            flatten(&tree, &HashSet::from([FileKey::from("ch/bad\u{fffd}")])).len(),
            2
        );
    }

    #[test]
    fn knows_what_opens() {
        assert!(
            is_text_file("chapters/intro.tex")
                && is_text_file("Makefile")
                && is_text_file(".latexmkrc")
        );
        assert!(
            !is_text_file("fig.png") && is_viewer_file("fig.PNG") && !is_viewer_file("main.tex")
        );
        assert_eq!(format_size(900), "900 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(48_300), "47 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
    }
}
