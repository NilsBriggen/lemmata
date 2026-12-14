//! texlab for the open project: starting it, keeping it told about the open files, and acting
//! on its answers. The protocol itself is `crate::lsp`.

use super::{Tone, Workspace};
use crate::backend::{Backend, Msg};
use crate::paths::FileKey;
use std::collections::HashMap;

impl Workspace {
    pub(super) fn lsp_send(&self, _backend: &Backend, messages: Vec<String>) {
        if let Some(tx) = &self.lsp_tx {
            for body in messages {
                let _ = tx.send(body);
            }
        }
    }

    /// Ends texlab with the project.
    pub fn stop_lsp(&self, backend: &Backend) {
        if let Some(generation) = self.lsp.generation {
            self.spawn_async(backend, move |shell| async move {
                Msg::Done(shell.lsp_stop(generation).await)
            });
        }
    }

    /// Tells texlab about the open files' current text.
    pub(super) fn lsp_sync(&mut self, backend: &Backend) {
        if self.lsp.state != crate::lsp::State::Ready {
            return;
        }
        for what in self.lsp.expire(std::time::Duration::from_secs(10)) {
            match what {
                crate::lsp::Pending::Hover { .. } => self.analysis.lookups.hover = None,
                crate::lsp::Pending::CodeActions { .. } => self.analysis.lookups.code_actions = None,
                crate::lsp::Pending::Definition | crate::lsp::Pending::References => self.notice(
                    "texlab didn't answer, so this can't be answered now. \"Go to a label or citation…\" in the command palette finds them by name.",
                    Tone::Info,
                ),
                _ => {}
            }
        }
        let mut edits: HashMap<FileKey, _> = self
            .tabs
            .editors
            .iter_mut()
            .map(|(p, e)| (p.clone(), e.doc.take_lsp_edits()))
            .collect();
        #[allow(clippy::type_complexity)]
        let texts: Vec<(FileKey, u64, Box<dyn Fn() -> String + '_>)> = self
            .tabs
            .editors
            .iter()
            .map(|(p, e)| {
                (
                    p.clone(),
                    e.doc.version,
                    Box::new(move || e.doc.text()) as Box<dyn Fn() -> String>,
                )
            })
            .collect();
        let docs: Vec<crate::lsp::SyncDoc> = texts
            .iter()
            .map(|(p, v, f)| (p.clone(), *v, f.as_ref(), edits.remove(p).flatten()))
            .collect();
        let msgs = self.lsp.sync(&docs);
        drop(docs);
        drop(texts);
        self.lsp_send(backend, msgs);
    }

    pub(super) fn on_lsp(&mut self, backend: &Backend, a: crate::lsp::Answer) {
        use crate::lsp::Answer;
        match a {
            Answer::Ready => self.lsp_sync(backend),
            Answer::Completion {
                path,
                head,
                from,
                is_incomplete,
                items,
            } => {
                let prefix = self
                    .tabs
                    .editors
                    .get(&path)
                    .and_then(|ed| ed.server_prefix_for(from, head));
                if let Some(prefix) = prefix {
                    self.analysis.lookups.server = Some(crate::editor::complete::ServerCache {
                        path: path.as_str().to_owned(),
                        from,
                        prefix,
                        is_incomplete,
                        items,
                    });
                    self.analysis.lookups.generation += 1;
                }
            }
            Answer::Hover {
                path,
                version,
                line,
                col,
                text,
            } => {
                self.analysis.lookups.hover =
                    Some((path.as_str().to_owned(), version, line, col, text));
            }
            Answer::CodeActions {
                path,
                version,
                line,
                actions,
            } => {
                self.analysis.lookups.code_actions =
                    Some((path.as_str().to_owned(), version, line, actions));
            }
            // Editors take the new list with the build's (`problems_of`).
            Answer::Diagnostics(_) => {
                self.analysis.lookups.code_actions = None;
                self.build.diag_gen += 1;
            }
            Answer::Locations {
                references: false,
                places,
            } => {
                if let Some((path, line, utf16_col)) = places.into_iter().next() {
                    if let Some(e) = self.tabs.editors.get(&path)
                        && line >= 1
                        && line <= e.doc.line_count()
                    {
                        let line_text = e.doc.line(line - 1);
                        let col = crate::lsp::utf16_to_char(&line_text, utf16_col);
                        self.goto_col(backend, &path, line, col);
                    } else {
                        let root = self.info.root.clone();
                        let p = path.clone();
                        Self::job(
                            backend,
                            move |_| {
                                lemmata_env::fs::read_text(root.join(&p))
                                    .ok()
                                    .and_then(|t| {
                                        t.split('\n').nth(line.saturating_sub(1)).map(|l| {
                                            crate::lsp::utf16_to_char(
                                                l.trim_end_matches('\r'),
                                                utf16_col,
                                            )
                                        })
                                    })
                                    .unwrap_or(utf16_col)
                            },
                            move |ws, b, col| ws.goto_col(b, &path, line, col),
                        );
                    }
                }
            }
            Answer::Locations {
                references: true,
                places,
            } => {
                self.timers.references_seq = self.timers.references_seq.wrapping_add(1);
                let seq = self.timers.references_seq;
                let mut open_lines: HashMap<(String, usize), String> = HashMap::new();
                let mut need_disk = false;
                for (path, line, _) in &places {
                    if let Some(e) = self.tabs.editors.get(path)
                        && *line >= 1
                        && *line <= e.doc.line_count()
                    {
                        open_lines
                            .entry((path.clone(), *line))
                            .or_insert_with(|| e.doc.line(*line - 1));
                    } else {
                        need_disk = true;
                    }
                }
                if !need_disk {
                    let rows = places
                        .into_iter()
                        .map(|(path, line, utf16_col)| {
                            let text = open_lines
                                .get(&(path.clone(), line))
                                .cloned()
                                .unwrap_or_default();
                            let col = crate::lsp::utf16_to_char(&text, utf16_col);
                            (path, line, col, text.trim().to_owned())
                        })
                        .collect();
                    self.panels.references = Some(rows);
                } else {
                    let root = self.info.root.clone();
                    Self::job(
                        backend,
                        move |_| {
                            // Each unopened file is read once off the UI thread (UTF-8 or Latin-1).
                            let mut disk: HashMap<String, Vec<String>> = HashMap::new();
                            places
                                .into_iter()
                                .map(|(path, line, utf16_col)| {
                                    let text = match open_lines.get(&(path.clone(), line)) {
                                        Some(t) => t.clone(),
                                        None => disk
                                            .entry(path.clone())
                                            .or_insert_with(|| {
                                                lemmata_env::fs::read_text(root.join(&path))
                                                    .map(|t| {
                                                        t.split('\n')
                                                            .map(|l| {
                                                                l.trim_end_matches('\r').to_owned()
                                                            })
                                                            .collect()
                                                    })
                                                    .unwrap_or_default()
                                            })
                                            .get(line.saturating_sub(1))
                                            .cloned()
                                            .unwrap_or_default(),
                                    };
                                    let col = crate::lsp::utf16_to_char(&text, utf16_col);
                                    (path, line, col, text.trim().to_owned())
                                })
                                .collect::<Vec<_>>()
                        },
                        move |ws, _, rows| {
                            if ws.timers.references_seq == seq {
                                ws.panels.references = Some(rows);
                            }
                        },
                    );
                }
            }
        }
    }

    /// texlab's messages: it started or stopped, or it says something.
    pub(super) fn on_lsp_msg(&mut self, backend: &Backend, msg: Msg) {
        match msg {
            Msg::LspStarted(Ok(generation)) => {
                self.lsp.generation = Some(generation);
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                self.lsp_tx = Some(tx);
                let project = self.project;
                backend.spawn_async(move |shell| async move {
                    while let Some(body) = rx.recv().await {
                        if shell.lsp_send(generation, body).await.is_err() {
                            return Msg::Project(project, Box::new(Msg::LspLost(generation)));
                        }
                    }
                    Msg::Project(project, Box::new(Msg::Done(Ok(()))))
                });
                let init = self.lsp.initialize();
                self.lsp_send(backend, vec![init]);
            }
            // The newer start answers for itself.
            Msg::LspStarted(Err(e)) if e == lemmata_shell::LSP_SUPERSEDED => {}
            Msg::LspStarted(Err(e)) => self.lsp.state = crate::lsp::State::Failed(e),
            Msg::LspLost(generation) => {
                if Some(generation) == self.lsp.generation
                    && self.lsp.state == crate::lsp::State::Ready
                {
                    self.lsp.state = crate::lsp::State::Failed("texlab stopped.".into());
                    self.notice(
                        "The language server (texlab) stopped answering, so completion and hover may be missing. Reopen the project to restart it.",
                        Tone::Info,
                    );
                }
            }
            Msg::Event(lemmata_shell::Event::LspMessage { generation, body }) => {
                if Some(generation) == self.lsp.generation {
                    let (answer, replies) = self.lsp.on_message(&body);
                    self.lsp_send(backend, replies);
                    if let Some(a) = answer {
                        self.on_lsp(backend, a);
                    }
                }
            }
            Msg::Event(lemmata_shell::Event::LspExit { generation })
                if Some(generation) == self.lsp.generation =>
            {
                // Said once: the lost-server message above only comes while it is Ready.
                if self.lsp.state == crate::lsp::State::Ready {
                    self.notice(
                        "The language server (texlab) stopped, so completion and hover may be missing. Reopen the project to restart it.",
                        Tone::Info,
                    );
                }
                self.lsp.state = crate::lsp::State::Failed("texlab stopped.".into());
            }
            _ => {}
        }
    }
}
