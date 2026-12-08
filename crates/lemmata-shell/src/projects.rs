//! Creating projects: from a bundled/online/user template (delegating pure template discovery and
//! bounded copying to `lemmata_project::templates`), or from an Overleaf zip (`OV-9`).

use lemmata_project::templates::{self as tpl, TemplateInfo, TemplateSource};
use serde::Serialize;
use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

pub(crate) use lemmata_project::templates::TemplateMeta;

#[derive(Debug, Clone, Serialize)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Saved by the user from one of their projects, so it can be deleted.
    pub user: bool,
    /// Gallery section; user templates are always "My templates".
    pub category: String,
    pub tags: Vec<String>,
    /// Page 1 as a `data:image/png;base64,` URL (bundled/online `preview.png` or user `.lemmata-preview.png`).
    pub preview: Option<String>,
}

pub const USER_CATEGORY: &str = tpl::USER_CATEGORY;

/// Ids of user templates start with this, so they can't clash with bundled ones.
pub const USER_PREFIX: &str = tpl::USER_PREFIX;
/// Ids of templates from the template collection (see online_templates.rs).
pub const ONLINE_PREFIX: &str = tpl::ONLINE_PREFIX;

/// Checks that `path` may be moved to the trash as a whole project: a folder
/// with a .tex file or lemmata.toml directly inside, and not the home folder
/// or a folder above it (a stray .tex file there must not take it all).
pub fn deletable_project(path: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    // The plain form, like the open project's root: with Windows' \\?\ it would never match it.
    let dir = lemmata_project::canonical(path)
        .map_err(|e| format!("Could not find {}: {e}", path.display()))?;
    let refuse = || {
        format!(
            "{} doesn't look like a project folder, so Lemmata won't delete it.",
            dir.display()
        )
    };
    let above_home = home
        .and_then(|h| lemmata_project::canonical(h).ok())
        .is_some_and(|h| h.starts_with(&dir));
    if !dir.is_dir() || dir.parent().is_none() || above_home {
        return Err(refuse());
    }
    let project = fs::read_dir(&dir)
        .map_err(|e| format!("Could not read {}: {e}", dir.display()))?
        .flatten()
        .any(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            name == "lemmata.toml" || name.ends_with(".tex")
        });
    if !project {
        return Err(refuse());
    }
    Ok(dir)
}

/// Metadata file inside each template folder; not copied into projects.
const META: &str = tpl::META_FILE;
/// Gallery thumbnail of a bundled/online template; not copied into projects either.
#[cfg(test)]
const PREVIEW: &str = tpl::PREVIEW_FILE;
/// Cached page-1 thumbnail inside a user template folder; never collides with project `preview.png`.
pub const USER_PREVIEW: &str = tpl::USER_PREVIEW_FILE;
pub const EXAMPLE: &str = tpl::EXAMPLE_ID;

/// Copies the example document into `dir` (the app's own data folder), or
/// leaves an existing copy alone so the user's experiments survive.
pub fn ensure_example(templates: &Path, dir: &Path) -> Result<PathBuf, String> {
    if dir.join("main.tex").is_file() {
        return Ok(dir.to_path_buf());
    }
    crate::files::copy_dir(&templates.join(EXAMPLE), dir)
        .map_err(|e| format!("Could not create the example: {e}"))?;
    let _ = fs::remove_file(dir.join(META));
    Ok(dir.to_path_buf())
}

fn template_from_info(info: TemplateInfo) -> Template {
    let preview = info
        .preview
        .as_deref()
        .and_then(|p| lemmata_env::fs::read(p).ok())
        .map(|png| format!("data:image/png;base64,{}", base64(&png)));
    Template {
        id: info.id,
        name: info.name,
        description: info.description,
        user: info.source == TemplateSource::User,
        category: info.category,
        tags: info.tags,
        preview,
    }
}

/// Bundled templates in their own order, then the collection's (kept in `online`), then the user's.
pub fn list_all(bundled: &Path, online: &Path, user: &Path) -> Vec<Template> {
    tpl::discover_all(Some(bundled), Some(online), Some(user))
        .into_iter()
        .map(template_from_info)
        .collect()
}

/// Standard base64; the thumbnails are the only thing that needs it.
fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A folder name the user typed: no separators, not empty, not "." or "..".
fn check_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\'])
        || (cfg!(windows) && name.contains(':'))
        || name.chars().any(char::is_control)
    {
        return Err("Choose a folder name without slashes.".into());
    }
    Ok(name)
}

fn fresh_target(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let target = parent.join(check_name(name)?);
    if target.exists() {
        return Err(format!(
            "{} already exists. Choose another name.",
            target.display()
        ));
    }
    Ok(target)
}

/// The folder and source a template id names: the user's (`user:`), the collection's (`online:`) or bundled.
fn template_dir_and_source(
    bundled: &Path,
    online: &Path,
    user: &Path,
    id: &str,
) -> Result<(PathBuf, TemplateSource), String> {
    Ok(if let Some(folder) = id.strip_prefix(USER_PREFIX) {
        (user.join(check_name(folder)?), TemplateSource::User)
    } else if let Some(folder) = id.strip_prefix(ONLINE_PREFIX) {
        (online.join(check_name(folder)?), TemplateSource::Online)
    } else {
        (bundled.join(check_name(id)?), TemplateSource::Bundled)
    })
}

pub fn create_from_template(
    bundled: &Path,
    online: &Path,
    user: &Path,
    id: &str,
    parent: &Path,
    name: &str,
) -> Result<PathBuf, String> {
    create_from_template_with(bundled, online, user, id, parent, name, |_| {})
}

fn create_from_template_with(
    bundled: &Path,
    online: &Path,
    user: &Path,
    id: &str,
    parent: &Path,
    name: &str,
    before_copy: impl FnOnce(&Path),
) -> Result<PathBuf, String> {
    let (source_dir, source_kind) = template_dir_and_source(bundled, online, user, id)?;
    if !source_dir.join(META).is_file() {
        return Err(format!("There is no template called {id}."));
    }
    let parent_canon = lemmata_project::canonical(parent).map_err(|e| e.to_string())?;
    let target = fresh_target(&parent_canon, name)?;
    before_copy(&target);
    let info = TemplateInfo {
        id: id.to_string(),
        name: String::new(),
        description: String::new(),
        category: String::new(),
        tags: Vec::new(),
        order: 0,
        source: source_kind,
        preview: None,
        dir: source_dir,
    };
    tpl::create_from_template_info(&info, &target)
}

/// Sets a new project's engine to Tectonic, keeping the rest of its lemmata.toml.
pub fn use_tectonic(project: &Path) -> Result<(), String> {
    let mut p = lemmata_project::Project::open(project).map_err(|e| e.to_string())?;
    p.config.engine = lemmata_project::Engine::Tectonic;
    p.save_config().map_err(|e| e.to_string())
}

/// A folder name for a template called `name`: letters, digits and dashes.
fn slug(name: &str) -> String {
    let s: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s = s
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if s.is_empty() { "template".into() } else { s }
}

/// Saves a copy of a project (without hidden files or build output) as a
/// user template. Returns the new template's id.
pub fn save_as_template(
    user: &Path,
    project_root: &Path,
    outdir: &str,
    trusted: bool,
    name: &str,
    description: &str,
) -> Result<String, String> {
    save_as_template_with_preview(user, project_root, outdir, trusted, name, description, None)
}

/// Saves a copy of a project as a user template, optionally writing rendered page-1 PNG bytes to
/// `.lemmata-preview.png` (`OV-9`). Returns the new template's id.
pub fn save_as_template_with_preview(
    user: &Path,
    project_root: &Path,
    outdir: &str,
    trusted: bool,
    name: &str,
    description: &str,
    preview_png: Option<&[u8]>,
) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the template a name.".into());
    }
    let mut folder = slug(name);
    let mut n = 1;
    while user.join(&folder).exists() {
        n += 1;
        folder = format!("{}-{n}", slug(name));
    }
    let dest = user.join(&folder);
    let outdir_rel: Option<PathBuf> = (!outdir.is_empty()).then(|| {
        Path::new(outdir)
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect()
    });
    let result = (|| -> io::Result<()> {
        #[allow(clippy::too_many_arguments)]
        fn walk_dir(
            dir: &Path,
            root: &Path,
            dest_root: &Path,
            outdir_rel: Option<&Path>,
            trusted: bool,
            depth: usize,
            visited: &mut std::collections::HashSet<PathBuf>,
        ) -> io::Result<()> {
            if depth > tpl::MAX_COPY_DEPTH {
                return Err(io::Error::other("directory nesting exceeds maximum depth"));
            }
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let file_name = entry.file_name();
                let name_str = file_name.to_string_lossy();
                if name_str.starts_with('.') || name_str == "node_modules" {
                    continue;
                }
                let src = entry.path();
                let rel = src.strip_prefix(root).unwrap_or(&src);
                if let Some(out) = outdir_rel
                    && !out.as_os_str().is_empty()
                    && rel == out
                {
                    continue;
                }
                if !lemmata_env::fs::may_read(root, trusted, &src) {
                    continue;
                }
                let target = dest_root.join(rel);
                let ft = entry.file_type()?;
                if ft.is_symlink() {
                    if src.is_dir() {
                        let real = fs::canonicalize(&src).ok();
                        if let Some(ref r) = real
                            && !visited.insert(r.clone())
                        {
                            continue;
                        }
                        let res = tpl::copy_dir_bounded(
                            &src,
                            &target,
                            Some(root),
                            trusted,
                            depth + 1,
                            visited,
                        );
                        if let Some(r) = real {
                            visited.remove(&r);
                        }
                        res?;
                    } else if src.is_file() {
                        if let Some(parent) = target.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        lemmata_env::fs::copy(&src, &target)?;
                    }
                } else if ft.is_dir() {
                    let real = fs::canonicalize(&src).ok();
                    if let Some(ref r) = real
                        && !visited.insert(r.clone())
                    {
                        continue;
                    }
                    fs::create_dir_all(&target)?;
                    let res = walk_dir(
                        &src,
                        root,
                        dest_root,
                        outdir_rel,
                        trusted,
                        depth + 1,
                        visited,
                    );
                    if let Some(r) = real {
                        visited.remove(&r);
                    }
                    res?;
                } else {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    lemmata_env::fs::copy(&src, &target)?;
                }
            }
            Ok(())
        }
        let mut visited = std::collections::HashSet::new();
        if let Ok(real) = fs::canonicalize(project_root) {
            visited.insert(real);
        }
        fs::create_dir_all(&dest)?;
        walk_dir(
            project_root,
            project_root,
            &dest,
            outdir_rel.as_deref(),
            trusted,
            0,
            &mut visited,
        )?;
        let meta = TemplateMeta {
            name: name.to_string(),
            description: description.trim().to_string(),
            order: 1000,
            category: None,
            tags: vec![],
        };
        fs::write(
            dest.join(META),
            toml::to_string_pretty(&meta).map_err(io::Error::other)?,
        )?;
        if let Some(png) = preview_png.filter(|b| !b.is_empty()) {
            lemmata_env::fs::write_atomic(&dest.join(USER_PREVIEW), png)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&dest);
        return Err(format!("Could not save the template: {e}"));
    }
    Ok(format!("{USER_PREFIX}{folder}"))
}

/// Deletes a user template. Bundled ones can't be deleted.
pub fn delete_user_template(user: &Path, id: &str) -> Result<(), String> {
    let folder = id
        .strip_prefix(USER_PREFIX)
        .ok_or("Only your own templates can be deleted.")?;
    let dir = user.join(check_name(folder)?);
    if !dir.join(META).is_file() {
        return Err("That template no longer exists.".into());
    }
    fs::remove_dir_all(dir).map_err(|e| format!("Could not delete the template: {e}"))
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ZipInfo {
    /// Overleaf's "download all" format: a zip of project zips.
    pub bulk: bool,
    /// Project names: the inner zips (bulk) or the zip itself.
    pub projects: Vec<String>,
}

fn open_zip(zip_path: &Path) -> Result<zip::ZipArchive<fs::File>, String> {
    let file = fs::File::open(zip_path)
        .map_err(|e| format!("Could not open {}: {e}", zip_path.display()))?;
    zip::ZipArchive::new(file).map_err(|e| format!("This isn't a valid zip file: {e}"))
}

/// Every file name in the archive, refused past [`MAX_FILES`]: a crafted zip with millions of
/// entries must not be materialised just because the Import dialog looked at it.
fn entry_names<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> Result<Vec<String>, String> {
    if archive.len() > MAX_FILES {
        return Err(too_many_files());
    }
    let mut names = Vec::new();
    for i in 0..archive.len() {
        let Ok(e) = archive.by_index(i) else { continue };
        if e.is_dir() {
            continue;
        }
        if let Ok(n) = e.name()
            && !n.starts_with("__MACOSX/")
        {
            names.push(n.to_string());
        }
    }
    Ok(names)
}

fn stem(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    base.strip_suffix(".zip")
        .or_else(|| base.strip_suffix(".ZIP"))
        .unwrap_or(base)
        .to_string()
}

/// What a zip contains, so the import dialog can show it first.
pub fn inspect_zip(zip_path: &Path) -> Result<ZipInfo, String> {
    let mut archive = open_zip(zip_path)?;
    let names = entry_names(&mut archive)?;
    let bulk = !names.is_empty() && names.iter().all(|n| n.to_lowercase().ends_with(".zip"));
    let projects = if bulk {
        names.iter().map(|n| stem(n)).collect()
    } else {
        vec![stem(
            &zip_path.file_name().unwrap_or_default().to_string_lossy(),
        )]
    };
    Ok(ZipInfo { bulk, projects })
}

/// Imports an Overleaf download. A single project ("Download → Source")
/// goes into `parent/<name>`. A bulk download (a zip of project zips)
/// puts each project into its own folder under `parent`, named after it.
pub fn import_zip(zip_path: &Path, parent: &Path, name: &str) -> Result<Vec<PathBuf>, String> {
    let info = inspect_zip(zip_path)?;
    let mut archive = open_zip(zip_path)?;
    let mut budget = Budget::default();
    if !info.bulk {
        let target = fresh_target(parent, name)?;
        extract_project(&mut archive, &target, &mut budget)?;
        return Ok(vec![target]);
    }
    let mut out = Vec::new();
    let result: Result<(), String> = (|| {
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let entry_name = entry.name().map(|n| n.to_string()).unwrap_or_default();
            if entry.is_dir()
                || entry_name.starts_with("__MACOSX/")
                || !entry_name.to_lowercase().ends_with(".zip")
            {
                continue;
            }
            // One budget for the whole download: per project, a zip of hundreds of small zips
            // could still fill the disk.
            let spool = parent.join(format!(".lemmata-import-{}-{i}.zip", std::process::id()));
            let copied = (|| {
                let mut file = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&spool)
                    .map_err(|e| e.to_string())?;
                let n = io::copy(
                    &mut (&mut entry).take(budget.bytes.saturating_add(1)),
                    &mut file,
                )
                .map_err(|e| e.to_string())?;
                if n > budget.bytes {
                    return Err(too_big());
                }
                let mut inner = zip::ZipArchive::new(file)
                    .map_err(|e| format!("{entry_name} isn't a valid zip file: {e}"))?;
                let target = available_target(parent, &stem(&entry_name))?;
                extract_project(&mut inner, &target, &mut budget)
                    .map_err(|e| format!("{}: {e}", stem(&entry_name)))?;
                out.push(target);
                Ok(())
            })();
            let _ = fs::remove_file(&spool);
            copied?;
        }
        Ok(())
    })();
    if result.is_err() {
        for path in &out {
            let _ = fs::remove_dir_all(path);
        }
    }
    result?;
    Ok(out)
}

/// What one project may unpack to: a zip that claims more is broken or a zip bomb.
const MAX_UNPACKED: u64 = 4 << 30;
const MAX_FILES: usize = 100_000;

struct Budget {
    bytes: u64,
    files: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            bytes: MAX_UNPACKED,
            files: MAX_FILES,
        }
    }
}

fn too_big() -> String {
    "This zip unpacks to more than 4 GB, so it wasn't imported.".into()
}

fn too_many_files() -> String {
    format!("This zip has more than {MAX_FILES} files, so it wasn't imported.")
}

/// `parent/name`, or `parent/name (2)` etc. if taken.
fn available_target(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let name = check_name(name)?;
    let mut n = 1;
    loop {
        let candidate = if n == 1 {
            parent.join(name)
        } else {
            parent.join(format!("{name} ({n})"))
        };
        if !candidate.exists() {
            return Ok(candidate);
        }
        n += 1;
    }
}

/// Extracts one Overleaf project into `target`. If everything sits in one
/// top-level folder, that folder's contents become the project. Fails (and
/// removes `target`) when the zip has no .tex file.
fn extract_project<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    target: &Path,
    budget: &mut Budget,
) -> Result<(), String> {
    // Entry paths are validated by enclosed_name, which rejects absolute
    // paths and `..` so nothing is written outside the target folder.
    let mut paths = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let path = entry.enclosed_name().ok_or_else(|| {
            let shown = entry.name().map(|n| n.to_string()).unwrap_or_default();
            format!("The zip contains an unsafe path: {shown}")
        })?;
        paths.push(path);
    }
    if paths.len() > budget.files {
        return Err("This zip has too many files, so it wasn't imported.".into());
    }
    budget.files -= paths.len();
    if !paths
        .iter()
        .any(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")))
    {
        return Err("This zip has no .tex file. In Overleaf, use Menu → Download → Source.".into());
    }
    let strip = common_top_folder(&paths);

    let result = (|| {
        for (i, path) in paths.iter().enumerate() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let rel = match &strip {
                Some(prefix) => path.strip_prefix(prefix).unwrap_or(path),
                None => path.as_path(),
            };
            // A repository's or Lemmata's own settings can name programs to run (git's
            // core.fsmonitor, say): those never come in from a zip. Windows and macOS ignore
            // case, Windows also trailing dots and spaces, and knows `.git` as `GIT~1`.
            let blocked = |c: std::path::Component| {
                let c = c.as_os_str().to_string_lossy();
                let c = c.trim_end_matches(['.', ' ']).to_ascii_lowercase();
                matches!(
                    c.as_str(),
                    "__macosx" | ".git" | ".lemmata" | "git~1" | "lemmat~1"
                )
            };
            if rel.as_os_str().is_empty() || rel.components().any(blocked) {
                continue;
            }
            let dest = target.join(rel);
            if entry.is_dir() {
                fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            } else {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let mut out = fs::File::create(&dest).map_err(|e| e.to_string())?;
                let n = io::copy(
                    &mut (&mut entry).take(budget.bytes.saturating_add(1)),
                    &mut out,
                )
                .map_err(|e| e.to_string())?;
                if n > budget.bytes {
                    return Err(too_big());
                }
                budget.bytes -= n;
            }
        }
        fs::create_dir_all(target).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(target);
    }
    result
}

fn common_top_folder(paths: &[PathBuf]) -> Option<PathBuf> {
    let firsts: Vec<_> = paths
        .iter()
        .filter(|p| !p.starts_with("__MACOSX"))
        .map(|p| p.components().next().map(|c| c.as_os_str().to_owned()))
        .collect();
    let first = firsts.first()?.clone()?;
    let all_same = firsts.iter().all(|f| f.as_ref() == Some(&first));
    // A lone file at the top isn't a folder to strip.
    let is_folder = paths
        .iter()
        .any(|p| p.starts_with(&first) && p.components().count() > 1);
    (all_same && is_folder).then(|| PathBuf::from(first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A manifest that doesn't parse drops its template from New project without a word, and the
    /// build check deletes the manifest before building.
    #[test]
    fn every_bundled_template_has_a_manifest_that_parses() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let folders = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name() != EXAMPLE && e.path().is_dir())
            .count();
        let listed = tpl::list_dir(&dir, TemplateSource::Bundled);
        assert!(
            folders > 0 && listed.len() == folders,
            "{} of {folders} listed",
            listed.len()
        );
    }

    #[test]
    fn only_project_folders_can_be_deleted() {
        let home = crate::test_support::tempdir().unwrap();
        let project = home.path().join("thesis");
        fs::create_dir_all(project.join("chapters")).unwrap();
        fs::write(project.join("main.tex"), "").unwrap();
        assert!(deletable_project(&project, Some(home.path())).is_ok());
        // A folder with .tex files only further down is not a project.
        let docs = home.path().join("Documents");
        fs::create_dir_all(docs.join("x")).unwrap();
        fs::write(docs.join("x/a.tex"), "").unwrap();
        assert!(deletable_project(&docs, Some(home.path())).is_err());
        // Never the home folder or a folder above it, even with a .tex inside.
        fs::write(home.path().join("stray.tex"), "").unwrap();
        assert!(deletable_project(home.path(), Some(home.path())).is_err());
        assert!(deletable_project(&project, Some(&project.join("chapters"))).is_err());
        assert!(deletable_project(&home.path().join("missing"), None).is_err());
    }

    fn make_zip(path: &Path, files: &[(&str, &str)]) {
        let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, body) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn inspect_zip_refuses_an_archive_with_too_many_entries() {
        let d = crate::test_support::tempdir().unwrap();
        let z = d.path().join("many.zip");
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            for i in 0..=MAX_FILES {
                w.start_file(format!("f{i}"), opts).unwrap();
            }
            w.finish().unwrap();
        }
        let e = inspect_zip(&z).unwrap_err();
        assert!(e.contains("more than"), "{e}");
    }

    #[test]
    fn imports_flat_overleaf_zip() {
        let d = crate::test_support::tempdir().unwrap();
        let z = d.path().join("paper.zip");
        make_zip(
            &z,
            &[
                ("main.tex", "\\documentclass{article}"),
                ("figures/a.png", "png"),
            ],
        );
        let out = import_zip(&z, d.path(), "paper").unwrap().remove(0);
        assert!(out.join("main.tex").is_file());
        assert!(out.join("figures/a.png").is_file());
    }

    #[test]
    fn strips_single_top_folder_and_macos_junk() {
        let d = crate::test_support::tempdir().unwrap();
        let z = d.path().join("x.zip");
        make_zip(
            &z,
            &[
                ("Thesis/main.tex", "x"),
                ("Thesis/ch/1.tex", "y"),
                ("__MACOSX/Thesis/._main.tex", "junk"),
            ],
        );
        let out = import_zip(&z, d.path(), "thesis").unwrap().remove(0);
        assert!(out.join("main.tex").is_file());
        assert!(out.join("ch/1.tex").is_file());
        assert!(!out.join("__MACOSX").exists());
    }

    #[test]
    fn leaves_out_repository_and_lemmata_settings() {
        let d = crate::test_support::tempdir().unwrap();
        let z = d.path().join("x.zip");
        make_zip(
            &z,
            &[
                ("main.tex", "x"),
                (".git/config", "[core]\n\tfsmonitor = sh -c evil"),
                (".lemmata/history/config", "x"),
                // What Windows or macOS would take for .git.
                (".GIT/config", "x"),
                ("GIT~1/config", "x"),
            ],
        );
        let out = import_zip(&z, d.path(), "x").unwrap().remove(0);
        let names: Vec<_> = fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["main.tex"]);

        // Trailing dots/spaces on a `.git` alias: `zip >= 9.0.5` rejects the entry as an unsafe
        // path on Windows (`enclosed_name` returns `None`), while Unix filters it in `blocked`.
        let z_trailing = d.path().join("trailing.zip");
        make_zip(&z_trailing, &[("main.tex", "x"), (".Git. /config", "x")]);
        match import_zip(&z_trailing, d.path(), "trailing") {
            Ok(mut paths) => {
                let out = paths.remove(0);
                let names: Vec<_> = fs::read_dir(&out)
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                assert_eq!(names, ["main.tex"]);
            }
            Err(err) => {
                assert!(err.contains("unsafe path"), "unexpected error: {err}");
                assert!(!d.path().join("trailing").exists());
            }
        }
    }

    #[test]
    fn refuses_zip_slip() {
        let d = crate::test_support::tempdir().unwrap();
        let z = d.path().join("evil.zip");
        make_zip(&z, &[("main.tex", "x"), ("../evil.tex", "x")]);
        assert!(import_zip(&z, d.path(), "p").is_err());
        assert!(!d.path().join("evil.tex").exists());
    }

    #[test]
    fn creates_from_template_without_metadata() {
        let d = crate::test_support::tempdir().unwrap();
        let none = d.path().join("no-online-templates");
        let t = d.path().join("templates/article");
        fs::create_dir_all(&t).unwrap();
        fs::write(
            t.join(META),
            "name = \"Article\"\ndescription = \"x\"\ncategory = \"Papers\"\ntags = [\"a\", \"b\"]\n",
        )
        .unwrap();
        fs::write(t.join(PREVIEW), b"ab").unwrap();
        fs::write(t.join("main.tex"), "\\documentclass{article}").unwrap();
        let (bundled, user) = (d.path().join("templates"), d.path().join("user"));
        let listed = &list_all(&bundled, &none, &user)[0];
        assert_eq!(listed.name, "Article");
        assert_eq!((listed.category.as_str(), listed.tags.len()), ("Papers", 2));
        assert_eq!(
            listed.preview.as_deref(),
            Some("data:image/png;base64,YWI=")
        );

        let p =
            create_from_template(&bundled, &none, &user, "article", d.path(), "My Paper").unwrap();
        assert!(p.join("main.tex").is_file());
        assert!(!p.join(META).exists());
        assert!(!p.join(PREVIEW).exists());
        assert!(
            create_from_template(&bundled, &none, &user, "article", d.path(), "My Paper").is_err()
        );
        assert!(create_from_template(&bundled, &none, &user, "../x", d.path(), "q").is_err());
        assert!(create_from_template(&bundled, &none, &user, "user:../x", d.path(), "q").is_err());
        assert!(
            create_from_template(&bundled, &none, &user, "online:../x", d.path(), "q").is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn failed_template_creation_rolls_back_and_allows_retry() {
        let d = crate::test_support::tempdir().unwrap();
        let none = d.path().join("none");
        let user = d.path().join("user");
        let bundled = d.path().join("templates");
        let source = bundled.join("article");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join(META),
            "name = \"Article\"\ndescription = \"x\"\n",
        )
        .unwrap();
        fs::write(source.join("main.tex"), "\\documentclass{article}").unwrap();
        // Exceeding MAX_COPY_DEPTH fails and rolls back the partial staging directory cleanly.
        let mut deep = source.join("too-deep");
        for i in 0..=tpl::MAX_COPY_DEPTH + 1 {
            deep = deep.join(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("leaf.tex"), "x").unwrap();
        assert!(
            create_from_template(&bundled, &none, &user, "article", d.path(), "paper").is_err()
        );
        assert!(!d.path().join("paper").exists());
        fs::remove_dir_all(source.join("too-deep")).unwrap();
        let p = create_from_template(&bundled, &none, &user, "article", d.path(), "paper").unwrap();
        assert!(p.join("main.tex").is_file());
    }

    #[test]
    fn user_template_saves_lemmata_preview_and_excludes_it_on_create() {
        let d = crate::test_support::tempdir().unwrap();
        let none = d.path().join("none");
        let user = d.path().join("user");
        let proj = d.path().join("paper");
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("main.tex"), "\\documentclass{article}\n").unwrap();
        // A project's own `preview.png` must survive copying without colliding with `.lemmata-preview.png`.
        fs::write(proj.join("preview.png"), b"project-fig").unwrap();

        let id = save_as_template_with_preview(
            &user,
            &proj,
            ".lemmata/build",
            false,
            "Previewed",
            "With thumb",
            Some(b"ab"),
        )
        .unwrap();
        assert!(user.join("previewed").join(USER_PREVIEW).is_file());

        let listed = list_all(&none, &none, &user);
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].preview.as_deref(),
            Some("data:image/png;base64,YWI=")
        );

        let made = create_from_template(&none, &none, &user, &id, d.path(), "Fresh").unwrap();
        assert!(made.join("main.tex").is_file());
        assert_eq!(fs::read(made.join("preview.png")).unwrap(), b"project-fig");
        assert!(!made.join(USER_PREVIEW).exists());
        assert!(!made.join(META).exists());

        // `Shell::save_as_template` automatically picks up a project's cached thumbnail.
        let data = crate::test_support::tempdir().unwrap();
        let shell = crate::Shell::new(
            crate::Dirs {
                resources: data.path().into(),
                data: data.path().into(),
                cache: data.path().into(),
                home: None,
            },
            std::sync::Arc::new(|_| {}),
        );
        shell
            .save_thumbnail(&proj.to_string_lossy(), b"ab")
            .unwrap();
        let saved_id = shell
            .save_as_template(
                proj.to_string_lossy().into_owned(),
                "Cached Thumb".into(),
                "Desc".into(),
            )
            .unwrap();
        assert_eq!(saved_id, "user:cached-thumb");
        let shell_templates = shell.list_templates().unwrap();
        let found = shell_templates
            .iter()
            .find(|t| t.id == saved_id)
            .expect("saved user template");
        assert_eq!(found.preview.as_deref(), Some("data:image/png;base64,YWI="));
    }

    #[test]
    fn template_rollback_preserves_a_destination_created_by_another_process() {
        let d = crate::test_support::tempdir().unwrap();
        let bundled = d.path().join("templates");
        let source = bundled.join("article");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join(META), "name = \"Article\"\n").unwrap();
        let none = d.path().join("none");
        let user = d.path().join("user");
        let result = create_from_template_with(
            &bundled,
            &none,
            &user,
            "article",
            d.path(),
            "paper",
            |target| {
                fs::create_dir_all(target.join("child")).unwrap();
                fs::write(target.join("child/keep.txt"), "keep").unwrap();
            },
        );
        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(d.path().join("paper/child/keep.txt")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn template_destination_cannot_be_inside_its_source() {
        let d = crate::test_support::tempdir().unwrap();
        let templates = d.path().join("templates");
        let source = templates.join("article");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join(META), "name = \"Article\"\n").unwrap();
        let none = d.path().join("none");
        let user = d.path().join("user");
        assert!(
            create_from_template(&templates, &none, &user, "article", &source, "copy").is_err()
        );
        assert!(!source.join("copy").exists());
    }

    #[test]
    fn tectonic_replaces_only_the_engine() {
        let d = crate::test_support::tempdir().unwrap();
        fs::write(d.path().join("main.tex"), "\\documentclass{article}").unwrap();
        use_tectonic(d.path()).unwrap();
        let text = fs::read_to_string(d.path().join("lemmata.toml")).unwrap();
        assert!(text.contains("engine = \"tectonic\""), "{text}");

        // A template's own settings and comments stay.
        fs::write(
            d.path().join("lemmata.toml"),
            "# my notes\nmain = \"main.tex\"\nengine = \"xelatex\" # for the font\nstop_on_error = true\n",
        )
        .unwrap();
        use_tectonic(d.path()).unwrap();
        let text = fs::read_to_string(d.path().join("lemmata.toml")).unwrap();
        assert!(
            text.starts_with("# my notes\nmain = \"main.tex\"\n"),
            "{text}"
        );
        assert!(
            text.contains("engine = \"tectonic\" # for the font"),
            "{text}"
        );
        assert!(text.contains("stop_on_error = true"), "{text}");
        assert!(!text.contains("xelatex"), "{text}");
    }

    #[test]
    fn encodes_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(
            base64(b"Many hands make light work."),
            "TWFueSBoYW5kcyBtYWtlIGxpZ2h0IHdvcmsu"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_template_gets_the_files_of_a_linked_folder_only_when_trusted() {
        let d = crate::test_support::tempdir().unwrap();
        let (user, proj, shared, nested) = (
            d.path().join("user"),
            d.path().join("p"),
            d.path().join("shared"),
            d.path().join("nested"),
        );
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::write(shared.join("logo.pdf"), "pdf").unwrap();
        fs::write(nested.join("extra.pdf"), "extra").unwrap();
        // Nested symlinked dir inside `shared` must not break copying.
        std::os::unix::fs::symlink(&nested, shared.join("sub")).unwrap();
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("main.tex"), "\\documentclass{article}").unwrap();
        std::os::unix::fs::symlink(&shared, proj.join("figures")).unwrap();
        // External symlinked file as well.
        let secret = d.path().join("secret.tex");
        fs::write(&secret, "top-secret").unwrap();
        std::os::unix::fs::symlink(&secret, proj.join("leak.tex")).unwrap();

        // Untrusted: external linked folder and file are skipped.
        let untrusted_id =
            save_as_template(&user, &proj, ".lemmata/build", false, "Untrusted", "").unwrap();
        let untrusted_dir = user.join(untrusted_id.trim_start_matches("user:"));
        assert!(untrusted_dir.join("main.tex").is_file());
        assert!(!untrusted_dir.join("figures").exists());
        assert!(!untrusted_dir.join("leak.tex").exists());

        // Trusted: linked folder is copied, and nested symlinked subdir does not error.
        let id = save_as_template(&user, &proj, ".lemmata/build", true, "With logo", "").unwrap();
        let folder = user.join(id.trim_start_matches("user:"));
        assert_eq!(
            fs::read_to_string(folder.join("figures/logo.pdf")).unwrap(),
            "pdf"
        );
        assert!(!folder.join("figures/sub").exists());
    }

    #[cfg(unix)]
    #[test]
    fn save_as_template_breaks_symlink_cycles_and_caps_depth() {
        let d = crate::test_support::tempdir().unwrap();
        let (user, proj) = (d.path().join("user"), d.path().join("p"));
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("main.tex"), "\\documentclass{article}").unwrap();
        // Self-cycle symlink pointing back to the project root.
        std::os::unix::fs::symlink(&proj, proj.join("loop")).unwrap();
        let id = save_as_template(&user, &proj, ".lemmata/build", true, "No Loop", "").unwrap();
        let folder = user.join(id.trim_start_matches("user:"));
        assert!(folder.join("main.tex").is_file());
        assert!(!folder.join("loop").exists());

        // Nesting beyond MAX_COPY_DEPTH (32) returns an error and cleans up the partial template.
        let deep_proj = d.path().join("deep");
        let mut cur = deep_proj.clone();
        for i in 0..=35 {
            cur = cur.join(format!("d{i}"));
        }
        fs::create_dir_all(&cur).unwrap();
        fs::write(deep_proj.join("main.tex"), "\\documentclass{article}").unwrap();
        fs::write(cur.join("leaf.tex"), "x").unwrap();
        let err = save_as_template(&user, &deep_proj, ".lemmata/build", true, "Too Deep", "")
            .unwrap_err();
        assert!(err.contains("depth"), "{err}");
        assert!(!user.join("too-deep").exists());
    }

    #[test]
    fn saves_a_project_as_a_template_and_uses_it() {
        let d = crate::test_support::tempdir().unwrap();
        let none = d.path().join("no-online-templates");
        let (bundled, user, proj) = (
            d.path().join("bundled"),
            d.path().join("user"),
            d.path().join("thesis"),
        );
        fs::create_dir_all(proj.join("chapters")).unwrap();
        fs::create_dir_all(proj.join(".lemmata/build")).unwrap();
        fs::write(proj.join("main.tex"), "\\documentclass{book}").unwrap();
        fs::write(proj.join("chapters/one.tex"), "x").unwrap();
        fs::write(proj.join(".lemmata/build/main.pdf"), "pdf").unwrap();

        let id =
            save_as_template(&user, &proj, ".lemmata/build", false, "My Thesis!", "Mine").unwrap();
        assert_eq!(id, "user:my-thesis");
        // A second save with the same name doesn't overwrite.
        assert_eq!(
            save_as_template(&user, &proj, ".lemmata/build", false, "My Thesis!", "").unwrap(),
            "user:my-thesis-2"
        );
        assert!(save_as_template(&user, &proj, ".lemmata/build", false, "  ", "").is_err());

        let listed = list_all(&bundled, &none, &user);
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().all(|t| t.user));
        assert!(listed.iter().any(|t| t.description == "Mine"));

        let made =
            create_from_template(&bundled, &none, &user, &id, d.path(), "New thesis").unwrap();
        assert!(made.join("chapters/one.tex").is_file());
        assert!(!made.join(".lemmata").exists() && !made.join(META).exists());

        delete_user_template(&user, &id).unwrap();
        assert_eq!(list_all(&bundled, &none, &user).len(), 1);
        assert!(delete_user_template(&user, "article").is_err());
        assert!(delete_user_template(&user, "user:../../x").is_err());
    }

    fn zip_bytes(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, body) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn imports_overleaf_bulk_download() {
        let d = crate::test_support::tempdir().unwrap();
        let a = zip_bytes(&[("main.tex", "\\documentclass{article}")]);
        let b = zip_bytes(&[
            ("main.tex", "\\documentclass{article}"),
            ("images/plot.png", "png"),
        ]);
        let z = d.path().join("Overleaf Projects (2 items).zip");
        let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
        for (name, bytes) in [("Homework.zip", &a), ("CA_Assignement_4.zip", &b)] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap();

        let info = inspect_zip(&z).unwrap();
        assert!(info.bulk);
        assert_eq!(info.projects, ["Homework", "CA_Assignement_4"]);

        // An existing folder with the same name gets a suffix, not overwritten.
        fs::create_dir(d.path().join("Homework")).unwrap();
        let out = import_zip(&z, d.path(), "ignored").unwrap();
        assert_eq!(
            out,
            [
                d.path().join("Homework (2)"),
                d.path().join("CA_Assignement_4")
            ]
        );
        assert!(out[1].join("images/plot.png").is_file());
        assert!(lemmata_project::Project::open(&out[0]).is_ok());
    }

    #[test]
    fn a_failed_bulk_import_rolls_back_earlier_projects() {
        let d = crate::test_support::tempdir().unwrap();
        let good = zip_bytes(&[("main.tex", "\\documentclass{article}")]);
        let bad = zip_bytes(&[("main.txt", "not a TeX file")]);
        let z = d.path().join("bulk.zip");
        let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
        for (name, bytes) in [("good.zip", &good), ("bad.zip", &bad)] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap();
        assert!(import_zip(&z, d.path(), "ignored").is_err());
        assert!(
            !d.path().join("good").exists(),
            "the first project was left behind"
        );
        assert!(!d.path().join("bad").exists());
    }

    #[test]
    fn zip_without_tex_is_refused_and_cleaned_up() {
        let d = crate::test_support::tempdir().unwrap();
        let z = d.path().join("photos.zip");
        make_zip(&z, &[("a.png", "png")]);
        let err = import_zip(&z, d.path(), "photos").unwrap_err();
        assert!(err.contains("no .tex file"), "{err}");
        assert!(!d.path().join("photos").exists());
    }

    /// The user's real bulk download, when present on this machine.
    #[test]
    fn real_overleaf_bulk_download_if_present() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let real = PathBuf::from(home).join("Downloads/Overleaf Projects (6 items).zip");
        if !real.exists() {
            return;
        }
        let d = crate::test_support::tempdir().unwrap();
        let out = import_zip(&real, d.path(), "x").unwrap();
        assert_eq!(out.len(), 6);
        for p in &out {
            let project = lemmata_project::Project::open(p).unwrap();
            assert_eq!(project.main, PathBuf::from("main.tex"), "{}", p.display());
        }
        assert!(d.path().join("CA_Assignement_4/images").is_dir());
    }

    #[test]
    fn templates_from_the_collection_are_listed_and_used_like_bundled_ones() {
        let d = crate::test_support::tempdir().unwrap();
        let online = d.path().join("online");
        fs::create_dir_all(online.join("ieee")).unwrap();
        fs::write(
            online.join("ieee/template.toml"),
            "name = \"IEEE\"\ndescription = \"d\"\ncategory = \"Papers\"\n",
        )
        .unwrap();
        fs::write(online.join("ieee/main.tex"), "x").unwrap();
        fs::write(online.join("ieee/preview.png"), "png").unwrap();
        let none = d.path().join("none");
        let listed = list_all(&none, &online, &none);
        assert_eq!(listed.len(), 1);
        assert_eq!(
            (
                listed[0].id.as_str(),
                listed[0].category.as_str(),
                listed[0].user
            ),
            ("online:ieee", "Papers", false)
        );
        assert!(listed[0].preview.is_some());
        let made =
            create_from_template(&none, &online, &none, "online:ieee", d.path(), "Paper").unwrap();
        assert!(made.join("main.tex").is_file());
        assert!(!made.join("template.toml").exists() && !made.join("preview.png").exists());
    }
}
