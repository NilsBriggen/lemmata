//! Live preamble macro sync: the debounced re-scan of open `.tex`/`.sty` preamble
//! buffers and the combined macro source handed to the renderer (`WR-1`).

use super::*;

impl Workspace {
    /// Schedules a 400 ms debounced live preamble macro sync after a `.tex`/`.sty`/`.cls` edit
    /// (`WR-1`) so custom `\newcommand`/`\providecommand`/`\DeclarePairedDelimiter` edits take
    /// effect in inline math preview without waiting for a save or full project analysis.
    pub(crate) fn schedule_macro_sync(&mut self, path: &str, now: Instant) {
        if tree::is_tex(path) {
            self.timers.macro_sync_due = Some((path.to_owned(), now + PREAMBLE_SYNC_DEBOUNCE));
        }
    }

    /// Fires the debounced live preamble macro sync once its 400 ms deadline expires (`WR-1`).
    /// Returns `true` if a sync ran on this tick.
    pub(crate) fn poll_macro_sync(&mut self, ctx: &egui::Context, now: Instant) -> bool {
        let Some((_, due)) = self.timers.macro_sync_due.as_ref() else {
            return false;
        };
        if now >= *due {
            let (path, _) = self.timers.macro_sync_due.take().unwrap();
            self.sync_live_macros(&path);
            return true;
        }
        ctx.request_repaint_after(due.saturating_duration_since(now));
        false
    }

    pub(super) fn record_disk_tex_snapshot(&mut self, path: &str, text: &str) {
        if path == self.info.main {
            self.analysis.disk_main_preamble = Some(
                crate::writing::math::preamble_of(text)
                    .unwrap_or(text)
                    .to_owned(),
            );
            self.analysis.cached_main_chapters = Some(lemmata_project::included_chapters(text));
            self.analysis.cached_main_has_includeonly = has_live_includeonly(text);
        } else if tree::is_tex(path) && text.len() <= 256 * 1024 {
            let snap = crate::writing::math::preamble_of(text).unwrap_or(text);
            if path.ends_with(".sty")
                || path.ends_with(".cls")
                || (!snap.is_empty() && self.analysis.analysis_macro_text.contains(snap))
                || contains_macro_def_keyword(snap)
            {
                self.analysis
                    .disk_preamble_files
                    .insert(path.to_owned(), snap.to_owned());
            }
        }
    }

    fn included_macro_prefix(&self) -> String {
        if let Some(disk_main) = &self.analysis.disk_main_preamble
            && let Some(prefix) = self
                .analysis
                .analysis_macro_text
                .strip_suffix(disk_main.as_str())
        {
            return prefix.to_owned();
        }
        if let Some(idx) = self.analysis.analysis_macro_text.rfind("\\documentclass") {
            return self.analysis.analysis_macro_text[..idx].to_owned();
        }
        String::new()
    }

    pub(super) fn sync_live_macros(&mut self, edited_path: &str) {
        let mut combined = self.included_macro_prefix();
        let mut non_main: Vec<String> = self
            .tabs
            .editors
            .keys()
            .filter(|p| {
                p.as_str() != self.info.main
                    && tree::is_tex(p)
                    && (p.as_str() == edited_path
                        || self.analysis.live_preamble_paths.contains(p.as_str())
                        || self.analysis.disk_preamble_files.contains_key(p.as_str()))
            })
            .map(|p| p.as_str().to_owned())
            .collect();
        non_main.sort();
        for path in non_main {
            let Some(ed) = self.tabs.editors.get(&path) else {
                continue;
            };
            let is_style_or_known = path.ends_with(".sty")
                || path.ends_with(".cls")
                || self.analysis.live_preamble_paths.contains(&path)
                || self.analysis.disk_preamble_files.contains_key(&path);
            let Some(live_part) = extract_live_preamble(&ed.doc, false, is_style_or_known) else {
                continue;
            };
            self.analysis.live_preamble_paths.insert(path.clone());
            if let Some(old_disk) = self.analysis.disk_preamble_files.get(&path)
                && !old_disk.is_empty()
                && let Some(pos) = combined.find(old_disk.as_str())
            {
                combined.replace_range(pos..pos + old_disk.len(), &live_part);
            } else {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&live_part);
                combined.push('\n');
            }
        }
        if let Some(main_ed) = self.tabs.editors.get(&self.info.main) {
            if let Some(live_main) = extract_live_preamble(&main_ed.doc, true, true) {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&live_main);
            }
        } else if let Some(disk_main) = &self.analysis.disk_main_preamble {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(disk_main);
        } else if combined.is_empty() {
            combined = self.analysis.analysis_macro_text.clone();
        }
        if combined == self.analysis.last_synced_macro_text {
            return;
        }
        self.analysis.last_synced_macro_text = combined;
        let defs = crate::writing::math::collect_macro_defs(&self.analysis.last_synced_macro_text);
        crate::writing::render::set_macro_defs(defs);
        let gpaths = parse_graphicspaths(&self.analysis.last_synced_macro_text, &self.info.main);
        if gpaths != self.analysis.lookups.graphicspaths {
            self.analysis.lookups.graphicspaths = gpaths;
            self.analysis.lookups.generation += 1;
        }
    }
}
