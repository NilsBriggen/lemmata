//! Comparing the current PDF with an earlier one: the previous build (kept in memory as builds
//! replace each other) or a snapshot the author kept (`v4.9.0`). The drawing and the lock-step
//! scrolling live in `pdf::compare`; this is what feeds it and what it asks for.

use super::*;
use crate::pdf::compare::{Action as CompareAction, Baseline, Compare};
use std::path::Path;
use std::sync::Arc;

/// Where kept PDFs go, inside the project's own `.lemmata` folder (never zipped or exported).
pub const SNAPSHOT_DIR: &str = ".lemmata/pdf-snapshots";
/// Older snapshots are removed past this many.
pub const KEEP: usize = 5;
const STAMP: &str = "%Y%m%d-%H%M%S";

#[derive(Default)]
pub struct CompareState {
    /// The PDF the last build replaced.
    pub previous: Option<Baseline>,
    /// When the PDF on show arrived, as "HH:MM": the detail of the next "previous build".
    pub current_since: Option<String>,
    /// The build whose PDF was noted last: its early and final PDFs are one build.
    last_seq: Option<u64>,
    /// Kept PDFs, newest first; their bytes are read when one is picked.
    pub snapshots: Vec<Baseline>,
    /// The comparison on show.
    pub open: Option<Compare>,
}

impl CompareState {
    /// The choices in the order they are listed: the previous build, then snapshots.
    pub fn baselines(&self) -> Vec<Baseline> {
        self.previous
            .iter()
            .chain(self.snapshots.iter())
            .cloned()
            .collect()
    }

    /// A build's PDF arrived. `old` is what was on show before it. An early PDF and the final
    /// one of the same build (`seq`) count once, and a rebuild that changed nothing keeps the
    /// earlier "previous build" instead of comparing a PDF with itself.
    pub fn note_build(&mut self, seq: u64, old: Option<Arc<Vec<u8>>>, new: Arc<Vec<u8>>, at: &str) {
        if self.last_seq != Some(seq) {
            if let Some(old) = old
                && *old != *new
            {
                self.previous = Some(Baseline {
                    id: "previous".to_owned(),
                    title: "Previous build".to_owned(),
                    detail: self
                        .current_since
                        .as_ref()
                        .map(|t| format!("built {t}"))
                        .unwrap_or_default(),
                    path: None,
                    bytes: Some(old),
                });
            }
            self.last_seq = Some(seq);
            self.current_since = Some(at.to_owned());
        }
        if self.open.is_some() {
            let baselines = self.baselines();
            if let Some(c) = &mut self.open {
                c.set_current(new);
                c.set_baselines(baselines);
            }
        }
    }
}

/// The snapshot a file name stands for (`20261214-194233.pdf`), or `None` for anything else.
pub fn snapshot_baseline(dir: &Path, file_name: &str) -> Option<Baseline> {
    let stem = file_name.strip_suffix(".pdf")?;
    let at = chrono::NaiveDateTime::parse_from_str(stem, STAMP).ok()?;
    Some(Baseline {
        id: file_name.to_owned(),
        title: "Snapshot".to_owned(),
        detail: at.format("%-d %b %H:%M").to_string(),
        path: Some(dir.join(file_name)),
        bytes: None,
    })
}

/// The kept PDFs of a project, newest first.
pub fn list_snapshots(root: &Path) -> Vec<Baseline> {
    let dir = root.join(SNAPSHOT_DIR);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| snapshot_baseline(&dir, n).is_some())
        .collect();
    // The stamp sorts as time does.
    names.sort_unstable_by(|a, b| b.cmp(a));
    names
        .iter()
        .take(KEEP)
        .filter_map(|n| snapshot_baseline(&dir, n))
        .collect()
}

/// Keeps `bytes` as the snapshot of `stamp`, and removes the oldest past [`KEEP`].
pub fn write_snapshot(root: &Path, bytes: &[u8], stamp: &str) -> std::io::Result<()> {
    let dir = root.join(SNAPSHOT_DIR);
    std::fs::create_dir_all(&dir)?;
    let name = format!("{stamp}.pdf");
    let tmp = dir.join(format!("{name}.part"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dir.join(&name))?;
    let mut all: Vec<String> = std::fs::read_dir(&dir)?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| snapshot_baseline(&dir, n).is_some())
        .collect();
    all.sort_unstable_by(|a, b| b.cmp(a));
    for old in all.iter().skip(KEEP) {
        let _ = std::fs::remove_file(dir.join(old));
    }
    Ok(())
}

impl Workspace {
    /// Opens the comparison of the PDF on show with an earlier one. `false` without a PDF.
    pub fn open_pdf_compare(&mut self, backend: &Backend) -> bool {
        let Some(current) = self.pane.view.shown_bytes() else {
            self.notice(
                "Build the project first: there is no PDF to compare.",
                Tone::Info,
            );
            return false;
        };
        self.build.raw_log_open = false;
        self.panels.history.clear_viewer();
        let compare = Compare::new(
            backend.ctx(),
            self.compare.baselines(),
            current,
            "Current build".to_owned(),
        );
        self.compare.open = Some(compare);
        self.refresh_snapshots(backend);
        true
    }

    pub fn close_pdf_compare(&mut self) {
        self.compare.open = None;
    }

    /// Reads which snapshots are kept, off the UI thread.
    fn refresh_snapshots(&mut self, backend: &Backend) {
        let root = self.root.clone();
        Self::job(
            backend,
            move |_| list_snapshots(&root),
            |ws, _, list| ws.set_snapshots(list),
        );
    }

    fn set_snapshots(&mut self, list: Vec<Baseline>) {
        // What is loaded stays loaded.
        let loaded: Vec<Baseline> = std::mem::take(&mut self.compare.snapshots);
        self.compare.snapshots = list
            .into_iter()
            .map(|mut b| {
                b.bytes = loaded
                    .iter()
                    .find(|l| l.id == b.id)
                    .and_then(|l| l.bytes.clone());
                b
            })
            .collect();
        let baselines = self.compare.baselines();
        if let Some(c) = &mut self.compare.open {
            c.set_baselines(baselines);
        }
    }

    /// Keeps the PDF on show as a snapshot.
    pub fn pin_pdf_snapshot(&mut self, backend: &Backend) {
        let Some(bytes) = self.pane.view.shown_bytes() else {
            self.notice(
                "Build the project first: there is no PDF to keep.",
                Tone::Info,
            );
            return;
        };
        let root = self.root.clone();
        let stamp = chrono::Local::now().format(STAMP).to_string();
        Self::job(
            backend,
            move |_| {
                write_snapshot(&root, &bytes, &stamp)
                    .map(|()| list_snapshots(&root))
                    .map_err(|e| e.to_string())
            },
            |ws, _, r| match r {
                Ok(list) => {
                    ws.set_snapshots(list);
                    ws.notice("Kept this build as a snapshot to compare with.", Tone::Ok);
                }
                Err(e) => ws.notice(format!("Couldn't keep a snapshot: {e}"), Tone::Error),
            },
        );
    }

    /// Reads a snapshot that was picked.
    fn load_snapshot(&mut self, backend: &Backend, i: usize) {
        let Some(b) = self.compare.baselines().get(i).cloned() else {
            return;
        };
        let Some(path) = b.path.clone() else {
            return;
        };
        let id = b.id.clone();
        Self::job(
            backend,
            move |_| std::fs::read(&path).map_err(|e| e.to_string()),
            move |ws, _, r| match r {
                Ok(bytes) => {
                    let bytes = Arc::new(bytes);
                    if let Some(s) = ws.compare.snapshots.iter_mut().find(|s| s.id == id) {
                        s.bytes = Some(bytes.clone());
                    }
                    if let Some(c) = &mut ws.compare.open {
                        c.loaded(&id, bytes);
                    }
                }
                Err(e) => ws.notice(format!("Couldn't read the snapshot: {e}"), Tone::Error),
            },
        );
    }

    /// Draws the comparison in place of the PDF pane; `true` when it is on show.
    pub(crate) fn pdf_compare_pane(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) -> bool {
        let Some(c) = &mut self.compare.open else {
            return false;
        };
        let actions = c.show(ui, p, settings.pdf_dark && p.dark);
        for a in actions {
            match a {
                CompareAction::Close => self.close_pdf_compare(),
                CompareAction::PinSnapshot => self.pin_pdf_snapshot(backend),
                CompareAction::Load(i) => self.load_snapshot(backend, i),
            }
        }
        true
    }

    /// Records a build's PDF as it replaces the one on show (`seq` is the build's).
    pub(crate) fn note_build_pdf(&mut self, seq: u64, old: Option<Arc<Vec<u8>>>) {
        if let Some(new) = self.pane.view.latest_bytes() {
            let at = chrono::Local::now().format("%H:%M").to_string();
            self.compare.note_build(seq, old, new, &at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn pdf(tag: &str) -> Arc<Vec<u8>> {
        Arc::new(format!("%PDF-1.4 {tag}").into_bytes())
    }

    #[test]
    fn a_rebuild_makes_the_replaced_pdf_the_previous_build() {
        let mut s = CompareState::default();
        // The first PDF of the session has nothing before it.
        s.note_build(1, None, pdf("a"), "10:00");
        assert!(s.previous.is_none());
        s.note_build(2, Some(pdf("a")), pdf("b"), "10:05");
        let prev = s.previous.as_ref().unwrap();
        assert_eq!(prev.title, "Previous build");
        assert_eq!(prev.detail, "built 10:00");
        assert_eq!(prev.bytes.as_deref(), Some(&pdf("a").to_vec()));
        s.note_build(3, Some(pdf("b")), pdf("c"), "10:09");
        let prev = s.previous.as_ref().unwrap();
        assert_eq!(prev.detail, "built 10:05");
        assert_eq!(prev.bytes.as_deref(), Some(&pdf("b").to_vec()));
    }

    #[test]
    fn the_early_and_final_pdf_of_one_build_are_one_build() {
        let mut s = CompareState::default();
        s.note_build(1, None, pdf("a"), "10:00");
        // Build 2: an early PDF, then the final one.
        s.note_build(2, Some(pdf("a")), pdf("early"), "10:05");
        s.note_build(2, Some(pdf("early")), pdf("final"), "10:06");
        let prev = s.previous.as_ref().unwrap();
        assert_eq!(prev.bytes.as_deref(), Some(&pdf("a").to_vec()));
        assert_eq!(prev.detail, "built 10:00");
        assert_eq!(s.current_since.as_deref(), Some("10:05"));
    }

    #[test]
    fn a_build_that_changed_nothing_keeps_the_earlier_previous_build() {
        let mut s = CompareState::default();
        s.note_build(1, None, pdf("a"), "10:00");
        s.note_build(2, Some(pdf("a")), pdf("b"), "10:05");
        s.note_build(3, Some(pdf("b")), pdf("b"), "10:07");
        assert_eq!(
            s.previous.as_ref().unwrap().bytes.as_deref(),
            Some(&pdf("a").to_vec())
        );
    }

    #[test]
    fn baselines_list_the_previous_build_before_the_snapshots() {
        let mut s = CompareState {
            snapshots: vec![
                snapshot_baseline(Path::new("/x"), "20261214-194233.pdf").unwrap(),
                snapshot_baseline(Path::new("/x"), "20261213-080000.pdf").unwrap(),
            ],
            ..CompareState::default()
        };
        assert_eq!(
            s.baselines()
                .iter()
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>(),
            ["20261214-194233.pdf", "20261213-080000.pdf"]
        );
        s.note_build(1, None, pdf("a"), "10:00");
        s.note_build(2, Some(pdf("a")), pdf("b"), "10:01");
        assert_eq!(s.baselines()[0].id, "previous");
        assert_eq!(s.baselines().len(), 3);
    }

    #[test]
    fn snapshot_names_parse_and_anything_else_is_ignored() {
        let b = snapshot_baseline(Path::new("/p"), "20261214-194233.pdf").unwrap();
        assert_eq!(b.title, "Snapshot");
        assert_eq!(b.detail, "14 Dec 19:42");
        assert_eq!(b.path, Some(PathBuf::from("/p/20261214-194233.pdf")));
        for bad in [
            "notes.pdf",
            "20261214-194233.pdf.part",
            "20261314-194233.pdf",
            "",
        ] {
            assert!(snapshot_baseline(Path::new("/p"), bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn kept_pdfs_are_listed_newest_first_and_only_the_newest_few_stay() {
        let tmp = crate::testing::tempdir().unwrap();
        let root = tmp.path();
        assert!(list_snapshots(root).is_empty());
        for n in 0..7 {
            write_snapshot(root, b"%PDF", &format!("2026121{}-100000", n)).unwrap();
        }
        let list = list_snapshots(root);
        assert_eq!(list.len(), KEEP);
        assert_eq!(list[0].id, "20261216-100000.pdf");
        assert_eq!(list[KEEP - 1].id, "20261212-100000.pdf");
        // The two oldest are gone from disk, and no half-written file is left behind.
        let on_disk: Vec<_> = std::fs::read_dir(root.join(SNAPSHOT_DIR))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(on_disk.len(), KEEP);
        assert!(
            on_disk
                .iter()
                .all(|e| !e.file_name().to_string_lossy().ends_with(".part"))
        );
    }
}
