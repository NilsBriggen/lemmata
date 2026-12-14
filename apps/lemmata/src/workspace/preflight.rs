//! The Pre-Flight Check: one modal that answers "is this ready to submit?" before the arXiv
//! bundle is made (`v4.9.0`).
//!
//! The runner ([`run`]) is pure: it turns the last build's diagnostics, the project's TODOs, the
//! unused figure files, the page and word counts and two optional limits into [`Check`]s with a
//! pass/warn/fail [`Status`] and the `.tex` lines behind it. Gathering the inputs is a background
//! job; the dialog only draws and jumps.

use super::*;
use crate::widgets::ChipTone;
use lemmata_log::{Diagnostic, Kind as LogKind};
use lemmata_shell::tools::Todo;

/// Project file the page and word limits are remembered in (never touches the user's `.tex`).
pub const LIMITS_FILE: &str = ".lemmata/preflight.json";

/// How many places one check lists before "show all".
const HITS_SHOWN: usize = 5;
/// A cap on what one check keeps, so a runaway log can't make the dialog crawl.
const HITS_KEPT: usize = 500;
/// Extensions of files `unused_files` reports that count as figures.
const FIGURE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "pdf", "svg", "eps", "gif", "tif", "tiff", "webp", "bmp",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Status {
    Pass,
    Warn,
    Fail,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
        }
    }

    fn tone(self) -> ChipTone {
        match self {
            Status::Pass => ChipTone::Ok,
            Status::Warn => ChipTone::Warn,
            Status::Fail => ChipTone::Error,
        }
    }

    fn icon(self) -> crate::icons::Icon {
        match self {
            Status::Pass => icons::CIRCLE_CHECK,
            Status::Warn => icons::TRIANGLE_ALERT,
            Status::Fail => icons::CIRCLE_X,
        }
    }

    fn color(self, p: &Palette) -> egui::Color32 {
        match self {
            Status::Pass => p.ok,
            Status::Warn => p.warn,
            Status::Fail => p.error,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CheckId {
    Settings,
    References,
    Citations,
    Overfull,
    Todos,
    UnusedFigures,
    Pages,
    Words,
}

/// One place a check points at; a `line` of `None` opens the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub file: Option<String>,
    pub line: Option<usize>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub id: CheckId,
    pub status: Status,
    pub title: &'static str,
    pub summary: String,
    pub hits: Vec<Hit>,
    /// More places than `HITS_KEPT` kept.
    pub more: usize,
}

/// Page and word limits of the venue; 0 means none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Limits {
    pub pages: u32,
    pub words: u32,
}

/// What the runner reads. `todos`, `unused`, `words` are `Err` with the reason when they could
/// not be gathered.
pub struct Inputs<'a> {
    pub diagnostics: &'a [Diagnostic],
    /// A build has finished in this session: without one nothing is known about refs and boxes.
    pub built: bool,
    pub todos: Result<&'a [Todo], &'a str>,
    pub unused: Result<&'a [String], &'a str>,
    /// Pages of the PDF on show, or `None` without one.
    pub pages: Option<usize>,
    pub words: Result<u32, &'a str>,
    pub limits: Limits,
    pub draft: bool,
    pub include_only: &'a [String],
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Pushes `hit` unless `list` is full, counting the ones dropped.
fn keep(list: &mut Vec<Hit>, more: &mut usize, hit: Hit) {
    if list.len() < HITS_KEPT {
        list.push(hit);
    } else {
        *more += 1;
    }
}

fn diag_hits(
    diags: &[Diagnostic],
    wanted: impl Fn(&Diagnostic) -> bool,
    text: impl Fn(&Diagnostic) -> String,
) -> (Vec<Hit>, usize) {
    let mut seen = std::collections::HashSet::new();
    let mut hits = Vec::new();
    let mut more = 0;
    for d in diags.iter().filter(|d| !d.secondary && wanted(d)) {
        let t = text(d);
        if !seen.insert((d.file.clone(), d.line, t.clone())) {
            continue;
        }
        keep(
            &mut hits,
            &mut more,
            Hit {
                file: d.file.clone(),
                line: d.line.map(|l| l as usize),
                text: t,
            },
        );
    }
    (hits, more)
}

fn not_built(id: CheckId, title: &'static str, what: &str) -> Check {
    Check {
        id,
        status: Status::Warn,
        title,
        summary: format!("Build the project to check {what}."),
        hits: Vec::new(),
        more: 0,
    }
}

fn unreadable(id: CheckId, title: &'static str, why: &str) -> Check {
    Check {
        id,
        status: Status::Warn,
        title,
        summary: format!("Couldn't check: {why}"),
        hits: Vec::new(),
        more: 0,
    }
}

/// Runs every check. The order is the order of the dialog: what blocks a submission first.
pub fn run(i: &Inputs) -> Vec<Check> {
    let mut out = Vec::new();

    // Build settings that change what the bundle contains.
    let (status, summary) = if i.draft {
        (
            Status::Fail,
            "Fast (draft) mode is on and leaves figures out of the build.".to_owned(),
        )
    } else if !i.include_only.is_empty() {
        (
            Status::Warn,
            format!(
                "Only {} is built (include_only); the other chapters would be missing.",
                i.include_only.join(", ")
            ),
        )
    } else {
        (
            Status::Pass,
            "A full build: draft mode is off and every chapter is included.".to_owned(),
        )
    };
    out.push(Check {
        id: CheckId::Settings,
        status,
        title: "Build settings",
        summary,
        hits: Vec::new(),
        more: 0,
    });

    // Unresolved references and citations.
    for (id, title, what, noun, is_ref) in [
        (
            CheckId::References,
            "Unresolved references",
            "references",
            "reference",
            true,
        ),
        (
            CheckId::Citations,
            "Unresolved citations",
            "citations",
            "citation",
            false,
        ),
    ] {
        if !i.built {
            out.push(not_built(id, title, what));
            continue;
        }
        let (hits, more) = diag_hits(
            i.diagnostics,
            |d| match &d.kind {
                LogKind::UndefinedReference { .. } => is_ref,
                LogKind::UndefinedCitation { .. } => !is_ref,
                _ => false,
            },
            |d| match &d.kind {
                LogKind::UndefinedReference { key } | LogKind::UndefinedCitation { key } => {
                    format!("`{key}` is not defined")
                }
                _ => d.message.clone(),
            },
        );
        let n = hits.len() + more;
        out.push(Check {
            id,
            status: if n == 0 { Status::Pass } else { Status::Fail },
            title,
            summary: if n == 0 {
                format!("Every {noun} resolves.")
            } else {
                if n == 1 {
                    format!("1 {noun} is undefined and prints as ?? in the PDF.")
                } else {
                    format!("{n} {noun}s are undefined and print as ?? in the PDF.")
                }
            },
            hits,
            more,
        });
    }

    // Overfull boxes: text running into the margin.
    if i.built {
        let (hits, more) = diag_hits(
            i.diagnostics,
            |d| d.kind == LogKind::BadBox && d.message.starts_with("Overfull"),
            |d| d.message.clone(),
        );
        let n = hits.len() + more;
        out.push(Check {
            id: CheckId::Overfull,
            status: if n == 0 { Status::Pass } else { Status::Warn },
            title: "Overfull boxes",
            summary: if n == 0 {
                "No line sticks out into the margin.".to_owned()
            } else {
                format!("{} stick out into the margin.", plural(n, "line", "lines"))
            },
            hits,
            more,
        });
    } else {
        out.push(not_built(
            CheckId::Overfull,
            "Overfull boxes",
            "overfull boxes",
        ));
    }

    // TODO, FIXME and XXX left in the source.
    out.push(match i.todos {
        Err(why) => unreadable(CheckId::Todos, "Open TODOs", why),
        Ok(todos) => {
            let mut hits = Vec::new();
            let mut more = 0;
            for t in todos {
                keep(
                    &mut hits,
                    &mut more,
                    Hit {
                        file: Some(t.file.clone()),
                        line: Some(t.line),
                        text: if t.text.is_empty() {
                            t.kind.clone()
                        } else {
                            format!("{}: {}", t.kind, t.text)
                        },
                    },
                );
            }
            let n = hits.len() + more;
            Check {
                id: CheckId::Todos,
                status: if n == 0 { Status::Pass } else { Status::Warn },
                title: "Open TODOs",
                summary: if n == 0 {
                    "No TODO, FIXME or XXX notes in the source.".to_owned()
                } else {
                    format!("{} left in the source.", plural(n, "note is", "notes are"))
                },
                hits,
                more,
            }
        }
    });

    // Figures nothing includes: they would ride along in the bundle.
    out.push(match i.unused {
        Err(why) => unreadable(CheckId::UnusedFigures, "Unused figures", why),
        Ok(files) => {
            let figures: Vec<&String> = files
                .iter()
                .filter(|f| {
                    std::path::Path::new(f.as_str())
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| FIGURE_EXTS.iter().any(|x| e.eq_ignore_ascii_case(x)))
                })
                .collect();
            let mut hits = Vec::new();
            let mut more = 0;
            for f in &figures {
                keep(
                    &mut hits,
                    &mut more,
                    Hit {
                        file: Some((*f).clone()),
                        line: None,
                        text: "Not used by any .tex file".to_owned(),
                    },
                );
            }
            let n = hits.len() + more;
            Check {
                id: CheckId::UnusedFigures,
                status: if n == 0 { Status::Pass } else { Status::Warn },
                title: "Unused figures",
                summary: if n == 0 {
                    "Every figure file is used.".to_owned()
                } else {
                    format!("{} no .tex file includes.", plural(n, "figure", "figures"))
                },
                hits,
                more,
            }
        }
    });

    // Page and word limits.
    out.push(limit_check(
        CheckId::Pages,
        "Page limit",
        i.pages
            .map(|p| p as u32)
            .ok_or("Build the project to count pages."),
        i.limits.pages,
        "page",
        "pages",
    ));
    out.push(limit_check(
        CheckId::Words,
        "Word limit",
        i.words,
        i.limits.words,
        "word",
        "words",
    ));
    out
}

fn limit_check(
    id: CheckId,
    title: &'static str,
    value: Result<u32, &str>,
    limit: u32,
    one: &str,
    many: &str,
) -> Check {
    let unit = |n: u32| if n == 1 { one } else { many }.to_owned();
    let (status, summary) = match value {
        Err(why) => (Status::Warn, why.to_owned()),
        Ok(n) if limit == 0 => (Status::Pass, format!("{n} {} (no limit set).", unit(n))),
        Ok(n) if n > limit => (
            Status::Fail,
            format!("{n} {}: {} over the limit of {limit}.", unit(n), n - limit),
        ),
        // Within 5 % of the limit one edit tips it over.
        Ok(n) if u64::from(n) * 100 >= u64::from(limit) * 95 => (
            Status::Warn,
            format!("{n} of {limit} {}: nearly at the limit.", unit(limit)),
        ),
        Ok(n) => (Status::Pass, format!("{n} of {limit} {}.", unit(limit))),
    };
    Check {
        id,
        status,
        title,
        summary,
        hits: Vec::new(),
        more: 0,
    }
}

/// The worst status of `checks`.
pub fn overall(checks: &[Check]) -> Status {
    checks
        .iter()
        .map(|c| c.status)
        .max()
        .unwrap_or(Status::Pass)
}

/// `(pass, warn, fail)`.
pub fn tally(checks: &[Check]) -> (usize, usize, usize) {
    let n = |s| checks.iter().filter(|c| c.status == s).count();
    (n(Status::Pass), n(Status::Warn), n(Status::Fail))
}

/// What the background job brings back.
pub struct Gathered {
    pub todos: Result<Vec<Todo>, String>,
    pub unused: Result<Vec<String>, String>,
    pub words: Result<u32, String>,
    pub limits: Limits,
}

/// What the checks were last run for: build diagnostics generation, limits, built, pages, data
/// generation, draft, and how many chapters `include_only` names.
type RunKey = (u64, Limits, bool, Option<usize>, u64, bool, usize);

/// The dialog's state.
pub struct Preflight {
    pub gathered: Option<Gathered>,
    pub limits: Limits,
    pub checks: Vec<Check>,
    /// What `checks` were run for, so they are only run again when it changes.
    key: Option<RunKey>,
    /// Sections the user opened or closed against their default (open when not passing).
    toggled: std::collections::HashSet<CheckId>,
    /// Sections listing every place instead of the first few.
    all: std::collections::HashSet<CheckId>,
    /// Bumps with every gather, so a late answer is dropped.
    seq: u64,
    /// Counts bumps whenever the gathered data replaces the old.
    gen_: u64,
}

impl Preflight {
    fn new(seq: u64) -> Self {
        Self {
            gathered: None,
            limits: Limits::default(),
            checks: Vec::new(),
            key: None,
            toggled: Default::default(),
            all: Default::default(),
            seq,
            gen_: 0,
        }
    }

    #[cfg(test)]
    pub fn check(&self, id: CheckId) -> Option<&Check> {
        self.checks.iter().find(|c| c.id == id)
    }

    /// Whether `c`'s places are listed: failing and warning checks start open.
    pub fn is_open(&self, c: &Check) -> bool {
        (c.status != Status::Pass) != self.toggled.contains(&c.id)
    }

    fn toggle(&mut self, id: CheckId) {
        if !self.toggled.remove(&id) {
            self.toggled.insert(id);
        }
    }
}

/// `{ "pages": 8, "words": 4000 }` as remembered for the project.
pub fn parse_limits(json: &str) -> Limits {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let n = |k: &str| {
        v.get(k)
            .and_then(serde_json::Value::as_u64)
            .map_or(0, |n| n.min(100_000) as u32)
    };
    Limits {
        pages: n("pages"),
        words: n("words"),
    }
}

pub fn limits_json(l: Limits) -> String {
    serde_json::json!({ "pages": l.pages, "words": l.words }).to_string()
}

fn read_limits(root: &std::path::Path) -> Limits {
    std::fs::read_to_string(root.join(LIMITS_FILE))
        .map(|s| parse_limits(&s))
        .unwrap_or_default()
}

fn write_limits(root: &std::path::Path, l: Limits) {
    let path = root.join(LIMITS_FILE);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, limits_json(l));
}

impl Workspace {
    /// Opens the Pre-Flight Check and gathers its inputs off the UI thread.
    pub fn open_preflight(&mut self, backend: &Backend) {
        self.overlays.arxiv_preflight = None;
        let seq = self.timers.preflight_seq + 1;
        self.timers.preflight_seq = seq;
        self.overlays.preflight = Some(Preflight::new(seq));
        self.gather_preflight(backend, seq);
    }

    fn gather_preflight(&mut self, backend: &Backend, seq: u64) {
        let root = self.root.clone();
        Self::job(
            backend,
            move |shell| Gathered {
                todos: shell.todos(),
                unused: shell.unused_files_exact().map(|v| {
                    v.iter()
                        .map(|p| p.display().replace('\\', "/"))
                        .collect::<Vec<_>>()
                }),
                words: shell.word_count().map(|c| c.total_words),
                limits: read_limits(&root),
            },
            move |ws, _, g| {
                if let Some(p) = &mut ws.overlays.preflight
                    && p.seq == seq
                {
                    p.limits = g.limits;
                    p.gathered = Some(g);
                    p.gen_ += 1;
                }
            },
        );
    }

    /// Runs the checks again when the build, the data or a limit changed.
    pub(super) fn refresh_preflight(&self, p: &mut Preflight) {
        let key = (
            self.build.diag_gen,
            p.limits,
            self.build.outcome.is_some(),
            self.pane.has_pdf().then(|| self.pane.view.page_count()),
            p.gen_,
            self.info.config.draft,
            self.info.config.include_only.len(),
        );
        if p.key == Some(key) {
            return;
        }
        let Some(g) = &p.gathered else {
            return;
        };
        p.checks = run(&Inputs {
            diagnostics: &self.build.diagnostics,
            built: key.2,
            todos: g.todos.as_deref().map_err(String::as_str),
            unused: g.unused.as_deref().map_err(String::as_str),
            pages: key.3,
            words: g.words.as_ref().copied().map_err(String::as_str),
            limits: p.limits,
            draft: key.5,
            include_only: &self.info.config.include_only,
        });
        p.key = Some(key);
    }

    /// Jumps to a place a check listed and closes the dialog.
    pub fn preflight_jump(&mut self, backend: &Backend, hit: &Hit) {
        self.overlays.preflight = None;
        match (&hit.file, hit.line) {
            (Some(f), Some(l)) => self.goto(backend, f, l),
            (Some(f), None) => self.open_file(backend, f),
            _ => {}
        }
    }

    /// The CTA: builds and exports the arXiv bundle with the recommended packaging.
    pub fn preflight_export(&mut self, backend: &Backend, settings: &Settings) {
        self.overlays.preflight = None;
        let include_readme = lemmata_project::export::should_include_readme_from_tree(
            self.info.config.engine,
            &self.info.tree,
        );
        self.export(
            backend,
            settings,
            crate::backend::Save::Arxiv {
                flatten: false,
                include_readme,
            },
        );
    }

    pub(crate) fn preflight_dialog(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        backend: &Backend,
        settings: &Settings,
    ) {
        let Some(mut st) = self.overlays.preflight.take() else {
            return;
        };
        self.refresh_preflight(&mut st);
        let draft = self.info.config.draft;
        let rerun = std::cell::Cell::new(false);
        let export = std::cell::Cell::new(false);
        let options = std::cell::Cell::new(false);
        let jump: std::cell::RefCell<Option<Hit>> = Default::default();
        let limits_changed = std::cell::Cell::new(false);

        let r = widgets::modal_with(
            ctx,
            p,
            "Pre-Flight Check",
            Some("Catch what a submission trips over before you upload it."),
            620.0,
            |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                if st.gathered.is_none() {
                    ui.label(
                        egui::RichText::new("Running checks…")
                            .size(12.5)
                            .color(p.muted),
                    );
                    return;
                }
                summary_strip(ui, p, &st.checks, &rerun);
                limits_row(ui, p, &mut st.limits, &limits_changed);
                let mut toggle = None;
                let mut all = None;
                egui::ScrollArea::vertical()
                    .id_salt("preflight-checks")
                    .max_height(330.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width().max(80.0));
                        ui.spacing_mut().item_spacing.y = 6.0;
                        for c in &st.checks {
                            let open = st.is_open(c);
                            let every = st.all.contains(&c.id);
                            check_card(ui, p, c, open, every, &mut toggle, &mut all, &jump);
                        }
                    });
                if let Some(id) = toggle {
                    st.toggle(id);
                }
                if let Some(id) = all
                    && !st.all.remove(&id)
                {
                    st.all.insert(id);
                }
            },
            Some(&mut |ui: &mut Ui| {
                let cta = Button::new("Export arXiv bundle")
                    .kind(Kind::Primary)
                    .with_icon(icons::DOWNLOAD)
                    .enabled(!draft)
                    .show(ui, p);
                let cta = if draft {
                    cta.on_disabled_hover_text("Turn off Fast (draft) mode before exporting")
                } else {
                    cta.on_hover_text(
                        "Build and zip the project for arXiv with the recommended options",
                    )
                };
                if cta.clicked() {
                    export.set(true);
                }
                if Button::new("arXiv options…").show(ui, p).clicked() {
                    options.set(true);
                }
            }),
        );

        if limits_changed.get() {
            let (root, l) = (self.root.clone(), st.limits);
            std::thread::spawn(move || write_limits(&root, l));
        }
        if let Some(hit) = jump.into_inner() {
            self.preflight_jump(backend, &hit);
        } else if export.get() {
            self.preflight_export(backend, settings);
        } else if options.get() {
            self.overlays.preflight = None;
            self.open_arxiv_export(backend, false);
        } else if rerun.get() {
            let seq = self.timers.preflight_seq + 1;
            self.timers.preflight_seq = seq;
            st.seq = seq;
            st.gathered = None;
            st.key = None;
            self.overlays.preflight = Some(st);
            self.gather_preflight(backend, seq);
        } else if !r.closed {
            self.overlays.preflight = Some(st);
        }
    }
}

fn summary_strip(ui: &mut Ui, p: &Palette, checks: &[Check], rerun: &std::cell::Cell<bool>) {
    let worst = overall(checks);
    let (pass, warn, fail) = tally(checks);
    let (title, tone_fill) = match worst {
        Status::Pass => ("Ready to submit", p.ok_soft),
        Status::Warn => ("Almost there", p.warn_soft),
        Status::Fail => ("Not ready yet", p.error_soft),
    };
    let color = worst.color(p);
    egui::Frame::new()
        .fill(tone_fill)
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.3)))
        .corner_radius(theme::R_MD)
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().max(80.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                icons::show(ui, worst.icon(), 16.0, color);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(
                        egui::RichText::new(title)
                            .font(FontId::new(13.0, theme::font::sans_600()))
                            .color(p.ink),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "{fail} failing · {warn} {} · {pass} passing",
                            if warn == 1 { "warning" } else { "warnings" }
                        ))
                        .size(12.0)
                        .color(p.ink_2),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if Button::icon(icons::REFRESH_CW, "Run checks again")
                        .size(widgets::Size::Sm)
                        .show_icon(ui, p)
                        .on_hover_text("Run the checks again")
                        .clicked()
                    {
                        rerun.set(true);
                    }
                });
            });
        });
}

fn limits_row(ui: &mut Ui, p: &Palette, limits: &mut Limits, changed: &std::cell::Cell<bool>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(
            egui::RichText::new("Limits")
                .font(FontId::new(12.0, theme::font::sans_600()))
                .color(p.ink_2),
        );
        for (label, value, max, step) in [
            ("Pages", &mut limits.pages, 500, 1.0),
            ("Words", &mut limits.words, 100_000, 50.0),
        ] {
            ui.label(egui::RichText::new(label).size(12.0).color(p.muted));
            // The stock dark chip reads as a pressed button: a quiet field on the card tokens.
            let v = ui.visuals_mut();
            for w in [
                &mut v.widgets.inactive,
                &mut v.widgets.hovered,
                &mut v.widgets.active,
            ] {
                w.weak_bg_fill = p.surface_2;
                w.bg_fill = p.surface_2;
                w.bg_stroke = Stroke::new(1.0, p.border_strong);
                w.fg_stroke = Stroke::new(1.0, p.ink);
                w.corner_radius = egui::CornerRadius::same(theme::R);
            }
            v.widgets.hovered.weak_bg_fill = p.surface_3;
            v.widgets.hovered.bg_fill = p.surface_3;
            v.widgets.active.weak_bg_fill = p.surface_3;
            v.widgets.active.bg_fill = p.surface_3;
            let r = ui
                .add(
                    egui::DragValue::new(value)
                        .range(0..=max)
                        .speed(step)
                        .custom_formatter(|n, _| {
                            if n == 0.0 {
                                "none".to_owned()
                            } else {
                                format!("{n}")
                            }
                        }),
                )
                .on_hover_text(format!("{label} limit of the venue; 0 means none"));
            r.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::SpinButton, true, format!("{label} limit"))
            });
            if r.drag_stopped() || r.lost_focus() && r.changed() {
                changed.set(true);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn check_card(
    ui: &mut Ui,
    p: &Palette,
    c: &Check,
    open: bool,
    every: bool,
    toggle: &mut Option<CheckId>,
    all: &mut Option<CheckId>,
    jump: &std::cell::RefCell<Option<Hit>>,
) {
    let has_hits = !c.hits.is_empty();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(theme::R_MD)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().max(80.0));
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let chip = widgets::chip(
                    ui,
                    p,
                    Some(c.status.icon()),
                    c.status.label(),
                    c.status.tone(),
                );
                chip.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Label,
                        true,
                        format!("{} status: {}", c.title, c.status.label()),
                    )
                });
                ui.label(
                    egui::RichText::new(c.title)
                        .font(FontId::new(12.5, theme::font::sans_600()))
                        .color(p.ink),
                );
                if has_hits {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = (c.hits.len() + c.more).to_string();
                        if Button::new(&label)
                            .trailing_icon(if open {
                                icons::CHEVRON_UP
                            } else {
                                icons::CHEVRON_DOWN
                            })
                            .kind(Kind::Ghost)
                            .size(widgets::Size::Sm)
                            .icon_size(12.5)
                            .show(ui, p)
                            .on_hover_text(if open {
                                "Hide the places"
                            } else {
                                "Show the places"
                            })
                            .clicked()
                        {
                            *toggle = Some(c.id);
                        }
                    });
                }
            });
            ui.add(
                egui::Label::new(egui::RichText::new(&c.summary).size(12.0).color(p.muted)).wrap(),
            );
            if has_hits && open {
                let shown = if every {
                    c.hits.len()
                } else {
                    HITS_SHOWN.min(c.hits.len())
                };
                for hit in c.hits.iter().take(shown) {
                    if hit_row(ui, p, hit).clicked() {
                        *jump.borrow_mut() = Some(hit.clone());
                    }
                }
                let rest = c.hits.len() + c.more - shown;
                let flip = if rest > 0 {
                    Button::new(&format!("Show {rest} more"))
                        .kind(Kind::Ghost)
                        .size(widgets::Size::Sm)
                        .show(ui, p)
                        .clicked()
                } else if every && c.hits.len() > HITS_SHOWN {
                    Button::new("Show fewer")
                        .kind(Kind::Ghost)
                        .size(widgets::Size::Sm)
                        .show(ui, p)
                        .clicked()
                } else {
                    false
                };
                if flip {
                    *all = Some(c.id);
                }
            }
        });
}

/// `file:line  text`, a button that jumps there.
fn hit_row(ui: &mut Ui, p: &Palette, hit: &Hit) -> egui::Response {
    let place = match (&hit.file, hit.line) {
        (Some(f), Some(l)) => format!("{f}:{l}"),
        (Some(f), None) => f.clone(),
        _ => String::new(),
    };
    let h = 24.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::click());
    let label = format!("{place} {}", hit.text);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(6), p.rail_active);
    }
    let place_g =
        ui.painter()
            .layout_no_wrap(place.clone(), FontId::monospace(11.5), p.accent_text);
    let place_w = place_g.size().x.min(rect.width() * 0.45);
    let mut place_job =
        egui::text::LayoutJob::simple_singleline(place, FontId::monospace(11.5), p.accent_text);
    place_job.wrap.max_width = place_w;
    place_job.wrap.max_rows = 1;
    place_job.wrap.overflow_character = Some('…');
    let pg = ui.fonts_mut(|f| f.layout_job(place_job));
    ui.painter().galley(
        pos2(rect.left() + 8.0, rect.center().y - pg.size().y * 0.5),
        pg,
        p.accent_text,
    );
    let mut job = egui::text::LayoutJob::simple_singleline(
        hit.text.clone(),
        FontId::proportional(12.0),
        p.ink,
    );
    job.wrap.max_width = (rect.width() - place_w - 28.0).max(40.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let g = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(
        pos2(
            rect.left() + 8.0 + place_w + 10.0,
            rect.center().y - g.size().y * 0.5,
        ),
        g,
        p.ink,
    );
    widgets::focus_ring(ui, &resp, rect, p, 6);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Go to this place")
}

#[cfg(test)]
mod tests {
    use super::*;
    use lemmata_log::Severity;

    fn diag(kind: LogKind, msg: &str, file: &str, line: u32) -> Diagnostic {
        Diagnostic {
            severity: Severity::Warning,
            kind,
            file: Some(file.into()),
            line: Some(line),
            message: msg.into(),
            hint: None,
            fix: None,
            secondary: false,
        }
    }

    fn base<'a>() -> Inputs<'a> {
        Inputs {
            diagnostics: &[],
            built: true,
            todos: Ok(&[]),
            unused: Ok(&[]),
            pages: Some(6),
            words: Ok(3000),
            limits: Limits::default(),
            draft: false,
            include_only: &[],
        }
    }

    fn status(checks: &[Check], id: CheckId) -> Status {
        checks.iter().find(|c| c.id == id).unwrap().status
    }

    #[test]
    fn a_clean_project_passes_every_check() {
        let checks = run(&base());
        assert_eq!(checks.len(), 8);
        assert!(
            checks.iter().all(|c| c.status == Status::Pass),
            "{checks:?}"
        );
        assert_eq!(overall(&checks), Status::Pass);
        assert_eq!(tally(&checks), (8, 0, 0));
    }

    #[test]
    fn undefined_references_and_citations_fail_with_their_lines() {
        let diags = vec![
            diag(
                LogKind::UndefinedReference {
                    key: "fig:a".into(),
                },
                "Reference `fig:a' undefined",
                "intro.tex",
                12,
            ),
            // The same label twice on one line is listed once.
            diag(
                LogKind::UndefinedReference {
                    key: "fig:a".into(),
                },
                "Reference `fig:a' undefined",
                "intro.tex",
                12,
            ),
            diag(
                LogKind::UndefinedCitation {
                    key: "knuth84".into(),
                },
                "Citation `knuth84' undefined",
                "main.tex",
                30,
            ),
        ];
        let checks = run(&Inputs {
            diagnostics: &diags,
            ..base()
        });
        assert_eq!(status(&checks, CheckId::References), Status::Fail);
        assert_eq!(status(&checks, CheckId::Citations), Status::Fail);
        let refs = checks.iter().find(|c| c.id == CheckId::References).unwrap();
        assert_eq!(
            refs.hits,
            vec![Hit {
                file: Some("intro.tex".into()),
                line: Some(12),
                text: "`fig:a` is not defined".into(),
            }]
        );
        assert!(
            refs.summary.contains("1 reference is undefined"),
            "{}",
            refs.summary
        );
        assert_eq!(overall(&checks), Status::Fail);
    }

    #[test]
    fn only_overfull_boxes_warn_and_secondary_diagnostics_are_skipped() {
        let mut secondary = diag(
            LogKind::BadBox,
            "Overfull \\hbox (3pt too wide)",
            "a.tex",
            1,
        );
        secondary.secondary = true;
        let diags = vec![
            diag(
                LogKind::BadBox,
                "Underfull \\hbox (badness 10000)",
                "a.tex",
                4,
            ),
            diag(
                LogKind::BadBox,
                "Overfull \\hbox (12.5pt too wide)",
                "a.tex",
                9,
            ),
            secondary,
        ];
        let checks = run(&Inputs {
            diagnostics: &diags,
            ..base()
        });
        let c = checks.iter().find(|c| c.id == CheckId::Overfull).unwrap();
        assert_eq!(c.status, Status::Warn);
        assert_eq!(c.hits.len(), 1);
        assert_eq!(c.hits[0].line, Some(9));
    }

    #[test]
    fn nothing_is_claimed_about_a_log_that_does_not_exist_yet() {
        let checks = run(&Inputs {
            built: false,
            ..base()
        });
        for id in [CheckId::References, CheckId::Citations, CheckId::Overfull] {
            assert_eq!(status(&checks, id), Status::Warn, "{id:?}");
        }
        assert!(
            checks
                .iter()
                .find(|c| c.id == CheckId::References)
                .unwrap()
                .summary
                .contains("Build the project")
        );
    }

    #[test]
    fn todos_warn_and_point_at_their_lines() {
        let todos = vec![
            Todo {
                file: "a.tex".into(),
                line: 3,
                kind: "TODO".into(),
                text: "cite Knuth".into(),
            },
            Todo {
                file: "b.tex".into(),
                line: 8,
                kind: "FIXME".into(),
                text: String::new(),
            },
        ];
        let checks = run(&Inputs {
            todos: Ok(&todos),
            ..base()
        });
        let c = checks.iter().find(|c| c.id == CheckId::Todos).unwrap();
        assert_eq!(c.status, Status::Warn);
        assert_eq!(c.hits[0].text, "TODO: cite Knuth");
        assert_eq!(c.hits[1].text, "FIXME");
        assert_eq!(c.hits[1].file.as_deref(), Some("b.tex"));
    }

    #[test]
    fn only_unused_figure_files_count_not_unused_tex() {
        let unused = vec![
            "figs/old.PNG".to_owned(),
            "chapters/b.tex".to_owned(),
            "plot.pdf".to_owned(),
            "notes.txt".to_owned(),
        ];
        let checks = run(&Inputs {
            unused: Ok(&unused),
            ..base()
        });
        let c = checks
            .iter()
            .find(|c| c.id == CheckId::UnusedFigures)
            .unwrap();
        assert_eq!(c.status, Status::Warn);
        let files: Vec<_> = c.hits.iter().filter_map(|h| h.file.as_deref()).collect();
        assert_eq!(files, ["figs/old.PNG", "plot.pdf"]);
        assert!(c.hits.iter().all(|h| h.line.is_none()));
    }

    #[test]
    fn page_and_word_limits_pass_warn_and_fail() {
        let at = |pages, words, lp, lw| {
            let checks = run(&Inputs {
                pages: Some(pages),
                words: Ok(words),
                limits: Limits {
                    pages: lp,
                    words: lw,
                },
                ..base()
            });
            (
                status(&checks, CheckId::Pages),
                status(&checks, CheckId::Words),
            )
        };
        assert_eq!(at(6, 3000, 0, 0), (Status::Pass, Status::Pass));
        assert_eq!(at(6, 3000, 8, 4000), (Status::Pass, Status::Pass));
        assert_eq!(at(8, 3900, 8, 4000), (Status::Warn, Status::Warn));
        assert_eq!(at(9, 4001, 8, 4000), (Status::Fail, Status::Fail));
        let checks = run(&Inputs {
            pages: Some(9),
            limits: Limits { pages: 8, words: 0 },
            ..base()
        });
        let c = checks.iter().find(|c| c.id == CheckId::Pages).unwrap();
        assert_eq!(c.summary, "9 pages: 1 over the limit of 8.");
    }

    #[test]
    fn without_a_pdf_the_page_count_is_unknown_not_zero() {
        let checks = run(&Inputs {
            pages: None,
            limits: Limits { pages: 8, words: 0 },
            ..base()
        });
        assert_eq!(status(&checks, CheckId::Pages), Status::Warn);
    }

    #[test]
    fn draft_mode_fails_and_include_only_warns() {
        let only = vec!["ch1".to_owned()];
        let checks = run(&Inputs {
            draft: true,
            include_only: &only,
            ..base()
        });
        assert_eq!(status(&checks, CheckId::Settings), Status::Fail);
        let checks = run(&Inputs {
            include_only: &only,
            ..base()
        });
        assert_eq!(status(&checks, CheckId::Settings), Status::Warn);
    }

    #[test]
    fn a_source_that_failed_is_a_warning_with_its_reason() {
        let checks = run(&Inputs {
            todos: Err("disk on fire"),
            ..base()
        });
        let c = checks.iter().find(|c| c.id == CheckId::Todos).unwrap();
        assert_eq!(c.status, Status::Warn);
        assert!(c.summary.contains("disk on fire"));
    }

    #[test]
    fn hits_are_capped_and_the_rest_counted() {
        let diags: Vec<Diagnostic> = (0..HITS_KEPT as u32 + 25)
            .map(|n| {
                diag(
                    LogKind::UndefinedReference {
                        key: format!("k{n}"),
                    },
                    "undefined",
                    "a.tex",
                    n + 1,
                )
            })
            .collect();
        let checks = run(&Inputs {
            diagnostics: &diags,
            ..base()
        });
        let c = checks.iter().find(|c| c.id == CheckId::References).unwrap();
        assert_eq!(c.hits.len(), HITS_KEPT);
        assert_eq!(c.more, 25);
    }

    #[test]
    fn limits_round_trip_and_survive_garbage() {
        let l = Limits {
            pages: 12,
            words: 6000,
        };
        assert_eq!(parse_limits(&limits_json(l)), l);
        assert_eq!(parse_limits("not json"), Limits::default());
        assert_eq!(
            parse_limits(r#"{"pages": -3, "words": "many"}"#),
            Limits::default()
        );
        assert_eq!(parse_limits(r#"{"pages": 99999999}"#).pages, 100_000);
    }
}
