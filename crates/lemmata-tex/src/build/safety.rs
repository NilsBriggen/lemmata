use super::*;

/// A project the user hasn't trusted never gets shell escape, whatever its lemmata.toml asks
/// for. Returns the changed copy when there is something to change.
pub fn restrict(project: &Project) -> Option<Project> {
    (!project.trusted && project.config.shell_escape).then(|| {
        let mut p = project.clone();
        p.config.shell_escape = false;
        p
    })
}

/// Whether `main` contains characters TeX interprets inside `\input{...}` (`{`, `}`, `%`, `#`,
/// `~`, or `\`), which could inject TeX code or break `\input{<main>}` under `draft`/`include_only`.
pub fn main_has_tex_active_chars(main: &Path) -> bool {
    main.components().any(|c| match c {
        std::path::Component::Normal(s) => s
            .to_string_lossy()
            .contains(['{', '}', '%', '#', '~', '\\']),
        _ => false,
    })
}

/// Refuses a project whose main file name holds control characters (or TeX-active characters when
/// `draft`/`include_only` injects a `pretex` wrapper), or whose build folder (or a folder on the
/// way to it) is invalid or links out of the project: the build would write where the link points.
pub fn refuse_unsafe(project: &Project) -> Result<(), Error> {
    if project.main.to_string_lossy().chars().any(char::is_control) {
        return Err(Error::Refused(
            "The main file's name holds control characters. Rename it to build the project.".into(),
        ));
    }
    if !pretex(project).is_empty() && main_has_tex_active_chars(&project.main) {
        return Err(Error::Refused(
            "The main file's name contains TeX-active characters ({, }, %, #, ~, or \\), which cannot be used with Fast (draft) mode or chapter filtering (\\includeonly). Rename the file, or turn off Fast mode and chapter filtering.".into(),
        ));
    }
    if outdir_leaves_project(project) {
        return Err(Error::Refused(format!(
            "The build folder {} links to somewhere outside the project, so nothing is built there. Remove the link.",
            project.config.outdir
        )));
    }
    Ok(())
}

pub fn outdir_leaves_project(project: &Project) -> bool {
    if !lemmata_project::valid_outdir(&project.config.outdir) {
        return true;
    }
    let Ok(root) = lemmata_project::canonical(&project.root) else {
        return true;
    };
    let mut p = project.root.clone();
    for c in Path::new(&project.config.outdir).components() {
        if matches!(c, std::path::Component::CurDir) {
            continue;
        }
        p.push(c);
        match lemmata_project::canonical(&p) {
            Ok(real) if !real.starts_with(&root) || real == root => return true,
            Ok(_) => {}
            // A link to nowhere: creating the folder would follow it.
            Err(_) if p.symlink_metadata().is_ok() => return true,
            // Not there yet: prepare_outdir makes it inside the project.
            Err(_) => break,
        }
    }
    false
}
