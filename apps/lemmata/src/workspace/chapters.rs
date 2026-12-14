//! Chapters, live `\includeonly` detection and build targets (`OV-8`).

use super::*;

impl Workspace {
    // ── OV-8: Chapters, live `\includeonly`, and build targets ───────────────

    /// `\include` chapters declared in `info.main` without blocking UI-thread disk I/O (`OV-8`).
    pub(crate) fn main_included_chapters(&self) -> Vec<String> {
        if let Some(ed) = self.tabs.editors.get(&self.info.main) {
            self.ensure_live_main_scan(ed);
            return self
                .analysis
                .live_main_scan
                .borrow()
                .as_ref()
                .map(|scan| scan.chapters.clone())
                .unwrap_or_default();
        }
        self.analysis
            .cached_main_chapters
            .clone()
            .unwrap_or_default()
    }

    /// True if `info.main` contains an uncommented `\includeonly{...}` command (`OV-8`).
    pub(crate) fn main_has_live_includeonly(&self) -> bool {
        if let Some(ed) = self.tabs.editors.get(&self.info.main) {
            self.ensure_live_main_scan(ed);
            return self
                .analysis
                .live_main_scan
                .borrow()
                .as_ref()
                .is_some_and(|scan| scan.has_includeonly);
        }
        self.analysis.cached_main_has_includeonly
    }

    fn ensure_live_main_scan(&self, ed: &Editor) {
        let needs = self
            .analysis
            .live_main_scan
            .borrow()
            .as_ref()
            .is_none_or(|scan| scan.path != self.info.main || scan.version != ed.doc.version);
        if needs {
            let text = ed.doc.text();
            let chapters = lemmata_project::included_chapters(&text);
            let has_includeonly = has_live_includeonly(&text);
            *self.analysis.live_main_scan.borrow_mut() = Some(LiveMainScan {
                path: self.info.main.clone(),
                version: ed.doc.version,
                chapters,
                has_includeonly,
            });
        }
    }

    pub(super) fn refresh_main_chapters_async(&self, backend: &Backend) {
        let main_rel = self.info.main.clone();
        let main_path = self.info.root.join(&main_rel);
        Self::job(
            backend,
            move |_| {
                lemmata_env::fs::read_text(main_path).ok().map(|text| {
                    (
                        lemmata_project::included_chapters(&text),
                        has_live_includeonly(&text),
                    )
                })
            },
            move |ws, _, info| {
                if ws.info.main != main_rel {
                    return;
                }
                if let Some((chapters, has_inc)) = info {
                    ws.analysis.cached_main_chapters = Some(chapters);
                    ws.analysis.cached_main_has_includeonly = has_inc;
                }
            },
        );
    }

    /// Clears `config.include_only` (back to `"All chapters"`), writes `lemmata.toml`, and
    /// triggers a recompile (`OV-8`, shared with `OV-6`).
    pub(crate) fn clear_include_only(&mut self, backend: &Backend, settings: &Settings) {
        self.set_config(backend, settings, |c| c.include_only.clear());
    }

    /// Toggles `chapter` inside `config.include_only` (preserving chapter order and normalizing
    /// selecting-all back to empty `"All chapters"`), writes `lemmata.toml`, and recompiles (`OV-8`).
    pub(crate) fn toggle_include_only_chapter(
        &mut self,
        backend: &Backend,
        settings: &Settings,
        chapter: &str,
    ) {
        let all_chapters = self.main_included_chapters();
        let target = chapter.to_owned();
        self.set_config(backend, settings, move |c| {
            if c.include_only.iter().any(|x| x == &target) {
                c.include_only.retain(|x| x != &target);
            } else {
                c.include_only.push(target);
            }
            if all_chapters.len() > 1
                && all_chapters
                    .iter()
                    .all(|ch| c.include_only.iter().any(|x| x == ch))
            {
                c.include_only.clear();
            }
        });
    }

    /// Whether `path` can be added via `"Add as build target"` in the file-tree context menu (`OV-8`).
    pub(crate) fn can_add_build_target(&self, path: &str) -> bool {
        path.to_ascii_lowercase().ends_with(".tex")
            && path != self.info.main
            && !self.info.config.targets.iter().any(|t| t.main == path)
    }

    /// Appends `path` as a named `Target` in `config.targets`, persists via serialized
    /// `write_config`, and confirms with a notice (`OV-8`).
    pub(crate) fn add_build_target(&mut self, backend: &Backend, path: &str) -> bool {
        if !self.can_add_build_target(path) {
            return false;
        }
        let stem = std::path::Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(path);
        let mut name = stem.to_owned();
        let mut suffix = 2usize;
        while self
            .info
            .config
            .targets
            .iter()
            .any(|t| t.name.eq_ignore_ascii_case(&name))
        {
            name = format!("{stem} {suffix}");
            suffix += 1;
        }
        let target_main = path.to_owned();
        let target_name = name.clone();
        self.update_config(backend, move |c| {
            c.targets.push(lemmata_project::Target {
                name: target_name,
                main: target_main,
                engine: None,
            });
        });
        self.notice(
            format!("Added \"{name}\" ({path}) as a build target."),
            Tone::Ok,
        );
        true
    }
}
