//! Derived project analysis: headings and outline, word count, completion lookups, spell language
//! detection and the caches that keep re-analysis off the UI thread.

use super::*;

/// Wholesale-recomputed project data and its caches.
#[derive(Default)]
pub struct Analysis {
    pub headings: Vec<Heading>,
    /// Precomputed O(N) outline subtree totals and fold keys (`BUG-162`).
    pub outline_meta: chrome::OutlineMeta,
    pub total_words: u32,
    /// Labels, citation keys, packages, files and snippets, for completion and hover cards.
    pub lookups: crate::editor::complete::Lookups,
    /// The main file's language from babel or polyglossia, for "auto".
    pub(super) detected: &'static str,
    /// Cached `\include` chapters from `info.main` so Project Settings and the Chapters menu avoid
    /// UI-thread disk I/O when `main.tex` is closed (`BUG-163`, `OV-8`).
    pub(super) cached_main_chapters: Option<Vec<String>>,
    /// Cached detection of an uncommented `\includeonly{...}` in `info.main` when closed (`OV-8`).
    pub(super) cached_main_has_includeonly: bool,
    /// Per-version cache of `(main_path, doc_version, included_chapters, has_live_includeonly)`
    /// for an open `main.tex` buffer (`OV-8`).
    pub(super) live_main_scan: std::cell::RefCell<Option<LiveMainScan>>,
    /// Cached `\input`/`\include`/`\subfile` include graph of `info.main` for offline duplicate-label
    /// tie-breaking without UI-thread disk I/O (`WF-1`).
    pub(super) target_include_graph: HashSet<String>,
    /// Last project-analysis `macro_text` (included preamble files + main preamble, `WR-1`).
    pub(super) analysis_macro_text: String,
    /// On-disk preamble of `info.main` so live main edits replace it cleanly while preserving
    /// `\input`'d preamble files (`WR-1`).
    pub(super) disk_main_preamble: Option<String>,
    /// Last on-disk contents of non-main `.tex`/`.sty`/`.cls` preamble buffers (`WR-1`).
    pub(super) disk_preamble_files: HashMap<String, String>,
    /// Non-main buffers that have contributed live macro definitions (so deleting their last
    /// definition still re-syncs cleanly, `WR-1`).
    pub(super) live_preamble_paths: HashSet<String>,
    /// Last combined macro source sent to `writing::render::set_macro_defs` (`WR-1`).
    pub(super) last_synced_macro_text: String,
}

impl Workspace {
    pub fn refresh_analysis(&mut self, backend: &Backend) {
        self.timers.analysis_seq += 1;
        let seq = self.timers.analysis_seq;
        self.spawn(backend, move |shell| {
            Msg::Analysis(seq, shell.analyze_project())
        });
    }

    pub(super) fn apply_analysis(
        &mut self,
        backend: &Backend,
        analysis: lemmata_shell::ProjectAnalysis,
        build: bool,
    ) {
        // The settings stay: an analysis started before a Compile menu change would put the old
        // ones back. Settings come from the opening analysis, settings writes and on_info, except
        // `% !TeX program` engine updates when `lemmata.toml` does not pin `engine` (`BD-5`).
        let config = std::mem::take(&mut self.info.config);
        let magic_engine = analysis.info.config.engine;
        let root = analysis.info.root.clone();
        self.info = analysis.info;
        self.info.config = config;
        if self.info.config.engine != magic_engine {
            Self::job(
                backend,
                move |_| !lemmata_project::config_sets_key(&root, "engine"),
                move |ws, _, may_apply| {
                    if may_apply {
                        ws.apply_magic_engine(magic_engine);
                    }
                },
            );
        }
        self.analysis.headings = analysis.outline.headings;
        self.analysis.outline_meta = chrome::OutlineMeta::from_headings(&self.analysis.headings);
        self.analysis.total_words = analysis.outline.total_words;
        self.analysis.lookups.labels = analysis.labels;
        self.analysis.lookups.cites = analysis.cites;
        // Preserve live entry line numbers for any dirty open `.bib` buffers (`WF-1`).
        let dirty_bibs: Vec<(String, String)> = self
            .tabs
            .editors
            .iter()
            .filter(|(p, _)| {
                p.to_ascii_lowercase().ends_with(".bib") && self.saves.buffers.is_dirty(p)
            })
            .map(|(p, ed)| (p.as_str().to_owned(), ed.doc.text()))
            .collect();
        for (p, text) in dirty_bibs {
            self.analysis.lookups.sync_dirty_bib(&p, &text);
        }
        for h in &self.analysis.headings {
            self.analysis.target_include_graph.insert(h.file.clone());
        }
        self.analysis
            .target_include_graph
            .insert(self.info.main.clone());
        self.refresh_include_graph(backend);
        self.analysis.lookups.loaded_packages = analysis.loaded_packages.into_iter().collect();
        self.analysis.analysis_macro_text = analysis.macro_text;
        let has_dirty_preamble = self.saves.buffers.is_dirty(&self.info.main)
            || self
                .analysis
                .live_preamble_paths
                .iter()
                .chain(self.analysis.disk_preamble_files.keys())
                .any(|p| self.saves.buffers.is_dirty(p));
        if has_dirty_preamble {
            let main = self.info.main.clone();
            self.sync_live_macros(&main);
        } else {
            self.analysis.last_synced_macro_text = self.analysis.analysis_macro_text.clone();
            crate::writing::render::set_macro_defs(crate::writing::math::collect_macro_defs(
                &self.analysis.analysis_macro_text,
            ));
        }
        self.analysis.lookups.graphicspaths =
            parse_graphicspaths(&self.analysis.last_synced_macro_text, &self.info.main);
        if !self.analysis.analysis_macro_text.is_empty() {
            let detected =
                crate::writing::spell::detect_language(&self.analysis.analysis_macro_text);
            if detected != "en" || self.analysis.detected == "en" {
                self.analysis.detected = detected;
            }
        }
        self.pdf_current = analysis.pdf_current;
        fn files(list: &[lemmata_project::Entry], out: &mut Vec<String>) {
            for e in list {
                if e.is_dir {
                    files(&e.children, out);
                } else {
                    out.push(e.path.clone());
                }
            }
        }
        let mut f = Vec::new();
        files(&self.info.tree, &mut f);
        self.analysis.lookups.files = f;
        self.analysis.lookups.root = self.info.root.clone();
        self.analysis.lookups.trusted = self.trusted;
        self.analysis.lookups.generation += 1;
        if build && !self.pdf_current {
            self.build_soon(false, false);
        }
    }

    /// Refreshes `.bib` entry lines in `self.analysis.lookups` when `path` is an open `.bib` buffer (`WF-1`).
    pub(super) fn sync_dirty_bib_lookups(&mut self, path: &str) {
        if path.to_ascii_lowercase().ends_with(".bib")
            && let Some(ed) = self.tabs.editors.get(path)
        {
            let text = ed.doc.text();
            self.analysis.lookups.sync_dirty_bib(path, &text);
        }
    }

    /// Computes the active target's `\input`/`\include`/`\subfile` include graph off-thread (`WF-1`).
    pub(super) fn refresh_include_graph(&self, backend: &Backend) {
        let root = self.info.root.clone();
        let trusted = self.trusted;
        let main_rel = self.info.main.clone();
        // Only buffers with unsaved edits differ from the disk: the worker reads the rest itself.
        let open_editors: HashMap<String, String> = self
            .tabs
            .editors
            .iter()
            .filter(|(k, _)| tree::is_tex(k) && self.saves.buffers.is_dirty(k))
            .map(|(k, e)| (k.as_str().to_owned(), e.doc.text()))
            .collect();
        let main_for_job = main_rel.clone();
        Self::job(
            backend,
            move |_| {
                collect_include_graph_with(&root, trusted, &main_for_job, |rel| {
                    open_editors.get(rel).cloned()
                })
            },
            move |ws, _, graph| {
                if ws.info.main == main_rel {
                    ws.analysis.target_include_graph = graph;
                }
            },
        );
    }

    /// Live active target include graph combining the cached off-thread graph, headings, and any
    /// open editor buffers (zero UI-thread disk I/O, `WF-1`).
    fn active_include_graph(&self) -> HashSet<String> {
        let mut graph = self.analysis.target_include_graph.clone();
        graph.insert(self.info.main.clone());
        for h in &self.analysis.headings {
            graph.insert(h.file.clone());
        }
        // Overlay live `\input`/`\include`/`\subfile` edges from open editors in memory.
        let mut queue: VecDeque<String> = VecDeque::new();
        queue.push_back(self.info.main.clone());
        let mut visited: HashSet<String> = HashSet::new();
        while let Some(cur) = queue.pop_front() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            graph.insert(cur.clone());
            if let Some(ed) = self.tabs.editors.get(&cur) {
                for child in extract_include_targets(&ed.doc.text()) {
                    if let Some(resolved) = crate::editor::hover::resolve_file(
                        &child,
                        Some(cur.as_str()),
                        &[],
                        &self.analysis.lookups.files,
                        crate::editor::hover::INPUT_EXTS,
                    ) {
                        if graph.insert(resolved.clone()) {
                            queue.push_back(resolved);
                        }
                    } else if graph.insert(child.clone()) {
                        queue.push_back(child);
                    }
                }
            }
        }
        graph
    }

    pub(super) fn symbol_at_pos(
        &self,
        path: &str,
        line_0based: usize,
        col_0based: usize,
    ) -> Option<(lemmata_project::symbols::Kind, String)> {
        let ed = self.tabs.editors.get(path)?;
        if line_0based >= ed.doc.line_count() {
            return None;
        }
        let line_text = ed.doc.line(line_0based);
        let is_bib = path.to_ascii_lowercase().ends_with(".bib");
        rename::symbol_at(&line_text, col_0based, is_bib).or_else(|| {
            if is_bib {
                return None;
            }
            crate::editor::hover::target_at(&line_text, col_0based).and_then(|t| match t.kind {
                crate::editor::hover::Kind::Ref => {
                    Some((lemmata_project::symbols::Kind::Label, t.name))
                }
                crate::editor::hover::Kind::Cite => {
                    Some((lemmata_project::symbols::Kind::Cite, t.name))
                }
                _ => None,
            })
        })
    }

    /// Offline fallback for Go to Definition (`F12`) when texlab is absent or returns empty (`WF-1`).
    /// Returns `true` if a target was resolved (jumped directly or opened the disambiguation picker).
    pub fn offline_definition(
        &mut self,
        backend: &Backend,
        path: &str,
        line_0based: usize,
        col_0based: usize,
    ) -> bool {
        let Some(line_text) = self
            .tabs
            .editors
            .get(path)
            .filter(|ed| line_0based < ed.doc.line_count())
            .map(|ed| ed.doc.line(line_0based))
        else {
            return false;
        };
        let is_bib = path.to_ascii_lowercase().ends_with(".bib");
        let target = if is_bib {
            None
        } else {
            crate::editor::hover::target_at(&line_text, col_0based).or_else(|| {
                rename::symbol_at(&line_text, col_0based, false).map(|(kind, name)| {
                    crate::editor::hover::Target {
                        kind: match kind {
                            lemmata_project::symbols::Kind::Label => {
                                crate::editor::hover::Kind::Ref
                            }
                            lemmata_project::symbols::Kind::Cite => {
                                crate::editor::hover::Kind::Cite
                            }
                        },
                        name,
                        extra_keys: Vec::new(),
                        from: col_0based,
                        to: col_0based,
                    }
                })
            })
        };
        let Some(target) = target else {
            return false;
        };
        match target.kind {
            crate::editor::hover::Kind::Ref => {
                let matches: Vec<lemmata_project::extras::Label> = self
                    .analysis
                    .lookups
                    .labels
                    .iter()
                    .filter(|l| l.label == target.name)
                    .cloned()
                    .collect();
                if matches.is_empty() {
                    return false;
                }
                if matches.len() == 1 {
                    let m = &matches[0];
                    self.goto(backend, &m.file, (m.line as usize).max(1));
                    return true;
                }
                // Duplicate-label tie-breaking: active file > active target include graph > picker.
                let in_active: Vec<lemmata_project::extras::Label> =
                    matches.iter().filter(|l| l.file == path).cloned().collect();
                if in_active.len() == 1 {
                    let m = &in_active[0];
                    self.goto(backend, &m.file, (m.line as usize).max(1));
                    return true;
                }
                let graph = self.active_include_graph();
                let in_graph: Vec<lemmata_project::extras::Label> = matches
                    .iter()
                    .filter(|l| graph.contains(&l.file))
                    .cloned()
                    .collect();
                if in_graph.len() == 1 {
                    let m = &in_graph[0];
                    self.goto(backend, &m.file, (m.line as usize).max(1));
                    return true;
                }
                let pick = if in_active.len() > 1 {
                    in_active
                } else if in_graph.len() > 1 {
                    in_graph
                } else {
                    matches
                };
                let rows = pick
                    .into_iter()
                    .map(|l| {
                        let preview = if !l.context.is_empty() {
                            l.context
                        } else if !l.snippet.is_empty() {
                            l.snippet
                        } else {
                            format!("\\label{{{}}}", l.label)
                        };
                        (l.file, (l.line as usize).max(1), 0, preview)
                    })
                    .collect();
                self.panels.references = Some(rows);
                self.panels.references_selected = 0;
                self.panels.references_focused = true;
                self.panels.references_scroll = true;
                self.panels.references_symbol =
                    Some((lemmata_project::symbols::Kind::Label, target.name));
                true
            }
            crate::editor::hover::Kind::Cite => {
                let exact: Vec<lemmata_bib::Entry> = self
                    .analysis
                    .lookups
                    .cites
                    .iter()
                    .filter(|e| e.key == target.name)
                    .cloned()
                    .collect();
                let matches = if !exact.is_empty() {
                    exact
                } else {
                    self.analysis
                        .lookups
                        .cites
                        .iter()
                        .filter(|e| e.key.eq_ignore_ascii_case(&target.name))
                        .cloned()
                        .collect()
                };
                if matches.is_empty() {
                    return false;
                }
                if matches.len() == 1 {
                    let e = &matches[0];
                    self.goto(backend, &e.file, (e.line as usize).max(1));
                    return true;
                }
                let rows = matches
                    .into_iter()
                    .map(|e| {
                        let preview = if e.title.is_empty() {
                            format!("@{}{{{},}}", e.kind, e.key)
                        } else {
                            format!("{} — {}", e.key, e.title)
                        };
                        (e.file, (e.line as usize).max(1), 0, preview)
                    })
                    .collect();
                self.panels.references = Some(rows);
                self.panels.references_selected = 0;
                self.panels.references_focused = true;
                self.panels.references_scroll = true;
                self.panels.references_symbol =
                    Some((lemmata_project::symbols::Kind::Cite, target.name));
                true
            }
            crate::editor::hover::Kind::Input => {
                let Some(f) = crate::editor::hover::resolve_file(
                    &target.name,
                    Some(path),
                    &[],
                    &self.analysis.lookups.files,
                    crate::editor::hover::INPUT_EXTS,
                ) else {
                    return false;
                };
                self.open_file(backend, &f);
                true
            }
            crate::editor::hover::Kind::Graphic => {
                let Some(f) = crate::editor::hover::resolve_file(
                    &target.name,
                    Some(path),
                    &self.analysis.lookups.graphicspaths,
                    &self.analysis.lookups.files,
                    crate::editor::hover::GRAPHIC_EXTS,
                ) else {
                    return false;
                };
                self.open_file(backend, &f);
                true
            }
        }
    }

    /// Offline fallback for Find References (`Shift+F12`) via `rename::symbol_at` +
    /// `shell.symbol_uses`, overlaying unsaved open editor buffers (`WF-1`).
    pub fn offline_references(
        &mut self,
        backend: &Backend,
        path: &str,
        line_0based: usize,
        col_0based: usize,
    ) -> bool {
        let Some((kind, name)) = self.symbol_at_pos(path, line_0based, col_0based) else {
            return false;
        };
        self.timers.references_seq = self.timers.references_seq.wrapping_add(1);
        let seq = self.timers.references_seq;
        let dirty_open: HashMap<String, String> = self
            .tabs
            .editors
            .iter()
            .filter(|(p, _)| self.saves.buffers.is_dirty(p))
            .map(|(p, ed)| (p.as_str().to_owned(), ed.doc.text()))
            .collect();
        let name_for_cb = name.clone();
        Self::job(
            backend,
            move |shell| {
                let mut occs = shell.symbol_uses(kind, name.clone())?;
                if !dirty_open.is_empty() {
                    occs.retain(|o| !dirty_open.contains_key(&o.file));
                    for (file, text) in &dirty_open {
                        let is_bib = file.to_ascii_lowercase().ends_with(".bib");
                        let is_tex = file.to_ascii_lowercase().ends_with(".tex");
                        if !is_bib && !is_tex {
                            continue;
                        }
                        for o in lemmata_project::symbols::scan_text(file, text, is_bib) {
                            if o.kind == kind && o.name == name {
                                occs.push(o);
                            }
                        }
                    }
                    occs.sort_by(|a, b| {
                        a.file
                            .cmp(&b.file)
                            .then_with(|| a.line.cmp(&b.line))
                            .then_with(|| a.col.cmp(&b.col))
                    });
                }
                Ok::<_, String>(occs)
            },
            move |ws, _, res| {
                if ws.timers.references_seq != seq {
                    return;
                }
                match res {
                    Ok(occs) if occs.is_empty() => {
                        ws.notice(
                            format!("No references found for \"{name_for_cb}\"."),
                            Tone::Info,
                        );
                    }
                    Ok(occs) => {
                        let rows = occs
                            .into_iter()
                            .map(|o| (o.file, (o.line as usize).max(1), o.col as usize, o.text))
                            .collect();
                        ws.panels.references = Some(rows);
                        ws.panels.references_selected = 0;
                        ws.panels.references_focused = true;
                        ws.panels.references_scroll = true;
                        ws.panels.references_symbol = Some((kind, name_for_cb));
                    }
                    Err(e) => ws.notice(e, Tone::Error),
                }
            },
        );
        true
    }

    /// Index of the heading the cursor is under.
    pub fn current_heading(&self) -> Option<usize> {
        let (file, line) = &self.cursor;
        self.analysis
            .headings
            .iter()
            .enumerate()
            .rfind(|(_, h)| &h.file == file && h.line as usize <= *line)
            .map(|(i, _)| i)
    }
}
