//! Project template discovery and bounded, symlink-safe project scaffolding (`OV-9`).
//!
//! Shared between the desktop app (`lemmata-shell`) and the `lemmata` CLI (`lemmata new` /
//! `lemmata init`) so template listing and copying work identically everywhere.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Metadata file inside each template folder; never copied into created projects.
pub const META_FILE: &str = "template.toml";
/// Gallery thumbnail shipped with bundled/online templates; excluded when copying bundled templates.
pub const PREVIEW_FILE: &str = "preview.png";
/// Cached page-1 thumbnail stored in user template folders; excluded on copy so it never collides
/// with a user project's own `preview.png`.
pub const USER_PREVIEW_FILE: &str = ".lemmata-preview.png";
/// Bundled example folder name; offered separately rather than in the template gallery.
pub const EXAMPLE_ID: &str = "example";
/// Prefix for user-saved template IDs so they never clash with bundled ones.
pub const USER_PREFIX: &str = "user:";
/// Prefix for online collection template IDs.
pub const ONLINE_PREFIX: &str = "online:";
/// Gallery category label for user-saved templates.
pub const USER_CATEGORY: &str = "My templates";
/// Maximum directory recursion depth when copying a template into a new project.
pub const MAX_COPY_DEPTH: usize = 32;

/// Where a discovered template comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TemplateSource {
    Bundled,
    Online,
    User,
}

/// Manifest stored in `template.toml` inside a template folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateMeta {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub order: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// Metadata and on-disk location of a discovered project template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TemplateInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub tags: Vec<String>,
    pub order: u32,
    pub source: TemplateSource,
    pub preview: Option<PathBuf>,
    pub dir: PathBuf,
}

/// Outcome of [`init_project`]: which starter files were created and which already existed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InitResult {
    pub dir: PathBuf,
    pub created: Vec<String>,
    pub skipped: Vec<String>,
}

/// Minimal `main.tex` created by [`init_project`] when none exists yet.
const INIT_MAIN_TEX: &str = "\
\\documentclass{article}

\\title{Untitled}
\\author{}
\\date{\\today}

\\begin{document}
\\maketitle

\\section{Introduction}

\\end{document}
";

/// Minimal `lemmata.toml` created by [`init_project`] when none exists yet.
const INIT_CONFIG_TOML: &str = "\
main = \"main.tex\"
engine = \"pdflatex\"
";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// Lists valid templates inside `dir` for the given `source`, sorted by `(order, name, id)`.
///
/// Folders without a readable, valid `template.toml` (and the bundled `example` folder) are
/// silently skipped.
pub fn list_dir(dir: &Path, source: TemplateSource) -> Vec<TemplateInfo> {
    let user = source == TemplateSource::User;
    let mut found: Vec<TemplateInfo> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| source != TemplateSource::Bundled || e.file_name() != EXAMPLE_ID)
        .filter_map(|e| {
            let path = e.path();
            let ft = e.file_type().ok()?;
            if !ft.is_dir() {
                return None;
            }
            let text = lemmata_env::fs::read_to_string(path.join(META_FILE)).ok()?;
            let meta: TemplateMeta = toml::from_str(&text).ok()?;
            let folder = e.file_name().to_string_lossy().into_owned();
            let id = match source {
                TemplateSource::User => format!("{USER_PREFIX}{folder}"),
                TemplateSource::Online => format!("{ONLINE_PREFIX}{folder}"),
                TemplateSource::Bundled => folder,
            };
            let category = match (user, meta.category) {
                (false, Some(c)) if !c.trim().is_empty() => c,
                (false, _) => "Other".to_string(),
                (true, _) => USER_CATEGORY.to_string(),
            };
            let preview_file = if user {
                USER_PREVIEW_FILE
            } else {
                PREVIEW_FILE
            };
            let preview_path = path.join(preview_file);
            let preview = preview_path.is_file().then_some(preview_path);
            Some(TemplateInfo {
                id,
                name: meta.name,
                description: meta.description,
                category,
                tags: meta.tags,
                order: meta.order,
                source,
                preview,
                dir: path,
            })
        })
        .collect();
    found.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    found
}

/// Discovers templates from the bundled and user template directories.
pub fn discover(bundled: Option<&Path>, user: Option<&Path>) -> Vec<TemplateInfo> {
    discover_all(bundled, None, user)
}

/// Discovers templates across bundled, online-collection, and user template directories.
pub fn discover_all(
    bundled: Option<&Path>,
    online: Option<&Path>,
    user: Option<&Path>,
) -> Vec<TemplateInfo> {
    let mut all = Vec::new();
    if let Some(dir) = bundled {
        all.extend(list_dir(dir, TemplateSource::Bundled));
    }
    if let Some(dir) = online {
        all.extend(list_dir(dir, TemplateSource::Online));
    }
    if let Some(dir) = user {
        all.extend(list_dir(dir, TemplateSource::User));
    }
    all
}

/// Finds a template matching `query` by exact id, case-insensitive id, bare user folder name, or
/// case-insensitive display name.
pub fn find_template<'a>(templates: &'a [TemplateInfo], query: &str) -> Option<&'a TemplateInfo> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    templates
        .iter()
        .find(|t| t.id == q)
        .or_else(|| templates.iter().find(|t| t.id.eq_ignore_ascii_case(q)))
        .or_else(|| {
            templates.iter().find(|t| {
                t.id.strip_prefix(USER_PREFIX)
                    .is_some_and(|bare| bare.eq_ignore_ascii_case(q))
            })
        })
        .or_else(|| templates.iter().find(|t| t.name.eq_ignore_ascii_case(q)))
}

/// Locates the bundled templates directory (`LEMMATA_TEMPLATES`, `LEMMATA_RESOURCES/templates`,
/// installed package locations relative to the executable, or the workspace's `templates/` folder).
pub fn default_bundled_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LEMMATA_TEMPLATES").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(res) = std::env::var_os("LEMMATA_RESOURCES").filter(|v| !v.is_empty()) {
        let cand = PathBuf::from(res).join("templates");
        if cand.is_dir() {
            return Some(cand);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for rel in [
            "templates",
            "../Resources/templates",
            "../lib/lemmata-app/templates",
            "../lib/Lemmata/templates",
            "../share/lemmata/templates",
        ] {
            let cand = dir.join(rel);
            if cand.is_dir() {
                return Some(cand);
            }
        }
        for ancestor in dir.ancestors().take(5) {
            let cand = ancestor.join("templates");
            if cand.join("article").join(META_FILE).is_file() {
                return Some(cand);
            }
        }
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
    dev.is_dir().then_some(dev)
}

/// Locates the user templates directory (`LEMMATA_USER_TEMPLATES`, or the platform Lemmata data
/// folder's `templates/` subdirectory).
pub fn default_user_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LEMMATA_USER_TEMPLATES").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let data = if cfg!(windows) {
        var("APPDATA")?
    } else if cfg!(target_os = "macos") {
        var("HOME")?.join("Library/Application Support")
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))?
    };
    Some(data.join("dev.briggen.lemmata").join("templates"))
}

/// Copies a template folder into a new project directory at `dest_dir`.
///
/// Fails if `dest_dir` already exists or lies inside `template_dir`. Excludes template metadata
/// (`template.toml`, `.lemmata-preview.png`, and bundled `preview.png`), skips symlinks that
/// point outside `template_dir` or to directories, enforces [`MAX_COPY_DEPTH`], and commits
/// atomically from a sibling staging directory.
pub fn create_from_template(template_dir: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    create_from_template_inner(template_dir, dest_dir, true)
}

/// Like [`create_from_template`], preserving a user template's own `preview.png` while still
/// excluding `template.toml` and `.lemmata-preview.png`.
pub fn create_from_template_info(info: &TemplateInfo, dest_dir: &Path) -> Result<PathBuf, String> {
    create_from_template_inner(&info.dir, dest_dir, info.source != TemplateSource::User)
}

fn create_from_template_inner(
    template_dir: &Path,
    dest_dir: &Path,
    strip_preview_png: bool,
) -> Result<PathBuf, String> {
    if !template_dir.is_dir() {
        return Err(format!(
            "Template directory {} does not exist.",
            template_dir.display()
        ));
    }
    let source = crate::canonical(template_dir)
        .map_err(|e| format!("Could not access template {}: {e}", template_dir.display()))?;
    if dest_dir.symlink_metadata().is_ok() {
        return Err(format!(
            "{} already exists. Choose another folder.",
            dest_dir.display()
        ));
    }
    let name = dest_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| format!("Invalid destination path: {}", dest_dir.display()))?;
    let parent = match dest_dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if !parent.exists() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let parent_canon = crate::canonical(parent)
        .map_err(|e| format!("Could not access {}: {e}", parent.display()))?;
    let target = parent_canon.join(name);
    if target.symlink_metadata().is_ok() {
        return Err(format!(
            "{} already exists. Choose another folder.",
            target.display()
        ));
    }
    if target.starts_with(&source) {
        return Err("The new project must not be inside its template.".into());
    }

    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = parent_canon.join(format!(".{name}.lemmata-new-{}-{seq}", std::process::id()));
    if staging.symlink_metadata().is_ok() {
        return Err("Could not create the project: the staging directory already exists.".into());
    }
    fs::create_dir(&staging).map_err(|e| format!("Could not create the project: {e}"))?;

    let result = (|| {
        let mut visited = HashSet::new();
        visited.insert(source.clone());
        copy_template_dir(
            &source,
            &staging,
            &source,
            strip_preview_png,
            0,
            &mut visited,
        )
        .map_err(|e| format!("Could not create the project: {e}"))?;
        if target.symlink_metadata().is_ok() {
            return Err("Could not create the project: the destination already exists.".into());
        }
        fs::rename(&staging, &target).map_err(|e| format!("Could not create the project: {e}"))?;
        Ok(target.clone())
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// Copies a directory tree with cycle detection, [`MAX_COPY_DEPTH`] enforcement, symlinked
/// directory skipping, and optional containment enforcement via `lemmata_env::fs::may_read`.
pub fn copy_dir_bounded(
    from: &Path,
    to: &Path,
    boundary: Option<&Path>,
    trusted: bool,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
) -> io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Err(io::Error::other("directory nesting exceeds maximum depth"));
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dest = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if let Some(root) = boundary
                && !lemmata_env::fs::may_read(root, trusted, &src)
            {
                continue;
            }
            let real = fs::canonicalize(&src).ok();
            if let Some(ref r) = real
                && !visited.insert(r.clone())
            {
                continue;
            }
            let res = copy_dir_bounded(&src, &dest, boundary, trusted, depth + 1, visited);
            if let Some(r) = real {
                visited.remove(&r);
            }
            res?;
        } else if kind.is_symlink() && src.is_dir() {
            // Skip symlinked directories to avoid cycles and escaping directory trees.
        } else {
            if let Some(root) = boundary
                && !lemmata_env::fs::may_read(root, trusted, &src)
            {
                continue;
            }
            lemmata_env::fs::copy(&src, &dest)?;
        }
    }
    Ok(())
}

fn copy_template_dir(
    from: &Path,
    to: &Path,
    template_root: &Path,
    strip_preview_png: bool,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
) -> io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Err(io::Error::other("directory nesting exceeds maximum depth"));
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        // Never copy template metadata/thumbnails or embedded repository/Lemmata state.
        if depth == 0
            && (name == META_FILE
                || name == USER_PREVIEW_FILE
                || (strip_preview_png && name == PREVIEW_FILE))
        {
            continue;
        }
        if name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".lemmata") {
            continue;
        }
        let src = entry.path();
        let dest = to.join(&file_name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !lemmata_env::fs::may_read(template_root, false, &src) {
                continue;
            }
            let real = fs::canonicalize(&src).ok();
            if let Some(ref r) = real
                && !visited.insert(r.clone())
            {
                continue;
            }
            let res = copy_template_dir(
                &src,
                &dest,
                template_root,
                strip_preview_png,
                depth + 1,
                visited,
            );
            if let Some(r) = real {
                visited.remove(&r);
            }
            res?;
        } else if kind.is_symlink() {
            // Never follow symlinked directories or symlinks escaping the template folder.
            if !lemmata_env::fs::may_read(template_root, false, &src) || src.is_dir() {
                continue;
            }
            lemmata_env::fs::copy(&src, &dest)?;
        } else {
            lemmata_env::fs::copy(&src, &dest)?;
        }
    }
    Ok(())
}

/// Initializes a minimal LaTeX project in `dir`, writing `main.tex` and `lemmata.toml` only when
/// those files do not already exist (never overwriting existing files).
pub fn init_project(dir: &Path) -> Result<InitResult, String> {
    if !dir.exists() {
        fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    } else if !dir.is_dir() {
        return Err(format!("{} is not a folder.", dir.display()));
    }
    let dir_canon =
        crate::canonical(dir).map_err(|e| format!("Could not access {}: {e}", dir.display()))?;

    let mut created = Vec::new();
    let mut skipped = Vec::new();
    for (name, body) in [
        ("main.tex", INIT_MAIN_TEX),
        (crate::CONFIG_FILE, INIT_CONFIG_TOML),
    ] {
        let path = dir_canon.join(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(body.as_bytes())
                    .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
                created.push(name.to_string());
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                skipped.push(name.to_string());
            }
            Err(e) => {
                return Err(format!("Could not create {}: {e}", path.display()));
            }
        }
    }
    Ok(InitResult {
        dir: dir_canon,
        created,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_bundled_and_user_templates_sorted() {
        let tmp = tempfile::tempdir().unwrap();
        let bundled = tmp.path().join("bundled");
        let user = tmp.path().join("user");

        // Bundled templates + example (skipped)
        for (folder, toml_body, preview) in [
            (
                "zeta",
                "name = \"Zeta\"\ndescription = \"Z\"\norder = 2\ncategory = \"Papers\"\n",
                true,
            ),
            (
                "alpha",
                "name = \"Alpha\"\ndescription = \"A\"\norder = 1\ncategory = \"Papers\"\n",
                false,
            ),
            (
                EXAMPLE_ID,
                "name = \"Example\"\ndescription = \"Tour\"\norder = 0\n",
                false,
            ),
        ] {
            let dir = bundled.join(folder);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(META_FILE), toml_body).unwrap();
            fs::write(dir.join("main.tex"), "\\documentclass{article}\n").unwrap();
            if preview {
                fs::write(dir.join(PREVIEW_FILE), b"png").unwrap();
            }
        }

        // User template with .lemmata-preview.png and its own preview.png
        let my_tpl = user.join("my-paper");
        fs::create_dir_all(&my_tpl).unwrap();
        fs::write(
            my_tpl.join(META_FILE),
            "name = \"My Paper\"\ndescription = \"Custom\"\n",
        )
        .unwrap();
        fs::write(my_tpl.join("main.tex"), "\\documentclass{article}\n").unwrap();
        fs::write(my_tpl.join(PREVIEW_FILE), b"user-asset").unwrap();
        fs::write(my_tpl.join(USER_PREVIEW_FILE), b"thumb").unwrap();

        let all = discover(Some(&bundled), Some(&user));
        let ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["alpha", "zeta", "user:my-paper"]);
        assert_eq!(all[0].preview, None);
        assert_eq!(
            all[1].preview,
            Some(bundled.join("zeta").join(PREVIEW_FILE))
        );
        assert_eq!(
            all[2].preview,
            Some(user.join("my-paper").join(USER_PREVIEW_FILE))
        );
        assert_eq!(all[2].category, USER_CATEGORY);

        assert_eq!(find_template(&all, "alpha").unwrap().id, "alpha");
        assert_eq!(
            find_template(&all, "user:my-paper").unwrap().id,
            "user:my-paper"
        );
        assert_eq!(find_template(&all, "my-paper").unwrap().id, "user:my-paper");
        assert_eq!(find_template(&all, "My Paper").unwrap().id, "user:my-paper");
        assert!(find_template(&all, "missing").is_none());
    }

    #[test]
    fn create_from_template_copies_safely_and_strips_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let tpl = tmp.path().join("tpl");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(tpl.join("chapters")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            tpl.join(META_FILE),
            "name = \"Test\"\ndescription = \"Desc\"\n",
        )
        .unwrap();
        fs::write(tpl.join(PREVIEW_FILE), b"thumb").unwrap();
        fs::write(tpl.join(USER_PREVIEW_FILE), b"uthumb").unwrap();
        fs::write(
            tpl.join("main.tex"),
            "\\documentclass{article}\n\\input{chapters/ch1}\n",
        )
        .unwrap();
        fs::write(tpl.join("chapters/ch1.tex"), "Hello.\n").unwrap();
        fs::write(outside.join("secret.txt"), "top secret").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), tpl.join("leak.tex")).unwrap();
            std::os::unix::fs::symlink(tpl.join("chapters"), tpl.join("loop_dir")).unwrap();
            std::os::unix::fs::symlink(tpl.join("chapters/ch1.tex"), tpl.join("in_link.tex"))
                .unwrap();
        }

        let dest = tmp.path().join("new-project");
        let created = create_from_template(&tpl, &dest).unwrap();
        assert!(created.join("main.tex").is_file());
        assert!(created.join("chapters/ch1.tex").is_file());
        assert!(!created.join(META_FILE).exists());
        assert!(!created.join(PREVIEW_FILE).exists());
        assert!(!created.join(USER_PREVIEW_FILE).exists());
        #[cfg(unix)]
        {
            assert!(
                !created.join("leak.tex").exists(),
                "escaping symlink must be skipped"
            );
            assert!(
                !created.join("loop_dir").exists(),
                "symlinked dir must be skipped"
            );
            assert!(
                created.join("in_link.tex").is_file(),
                "in-template file symlink copied"
            );
        }

        // Refuses existing destination and destination inside template.
        assert!(create_from_template(&tpl, &dest).is_err());
        assert!(create_from_template(&tpl, &tpl.join("nested")).is_err());
    }

    #[test]
    fn create_from_template_enforces_depth_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let tpl = tmp.path().join("deep-tpl");
        let mut cur = tpl.clone();
        for i in 0..=MAX_COPY_DEPTH + 2 {
            cur = cur.join(format!("d{i}"));
        }
        fs::create_dir_all(&cur).unwrap();
        fs::write(cur.join("leaf.tex"), "deep\n").unwrap();

        let dest = tmp.path().join("out");
        let err = create_from_template(&tpl, &dest).unwrap_err();
        assert!(err.contains("maximum depth"), "{err}");
        assert!(
            !dest.exists(),
            "failed copy must not leave partial destination"
        );
    }

    #[test]
    fn init_project_creates_minimal_files_without_overwriting() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("fresh");
        let first = init_project(&dir).unwrap();
        assert_eq!(first.created, ["main.tex", "lemmata.toml"]);
        assert!(first.skipped.is_empty());
        assert!(crate::Project::open(&dir).is_ok());

        // Modify main.tex and re-run init: must not overwrite main.tex or lemmata.toml.
        fs::write(
            dir.join("main.tex"),
            "% custom draft\n\\documentclass{book}\n",
        )
        .unwrap();
        let second = init_project(&dir).unwrap();
        assert!(second.created.is_empty());
        assert_eq!(second.skipped, ["main.tex", "lemmata.toml"]);
        assert!(
            fs::read_to_string(dir.join("main.tex"))
                .unwrap()
                .contains("% custom draft")
        );
    }

    #[test]
    fn bundled_workspace_templates_are_discoverable() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let list = list_dir(&dir, TemplateSource::Bundled);
        let ids: Vec<&str> = list.iter().map(|t| t.id.as_str()).collect();
        assert!(ids.contains(&"article"), "{ids:?}");
        assert!(ids.contains(&"thesis"), "{ids:?}");
        assert!(!ids.contains(&EXAMPLE_ID), "{ids:?}");
    }
}
