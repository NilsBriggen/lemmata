# Changelog

All notable changes to Lemmata.

## 4.9.0 (2026-12-14)

A major milestone bringing optional zero-knowledge cloud review & crash reporting, a Journal/Conference Pre-Flight Checker, Side-by-Side PDF Diff, dockable panels, and deep core hardening.

### Added
- **Optional Zero-Knowledge Relay (`lemmata-relay`, off by default):**
  - **Share for review:** One-click AES-256-GCM encrypted PDF sharing where the decryption key lives only in the URL `#k=` fragment (never sent to the server), with optional password protection, one-click in-place draft updates on the same link, and SyncTeX-mapped comment syncing back into Lemmata's Comments panel.
  - **Opt-in crash reporting:** Send path-scrubbed crash reports with an expandable exact-payload preview, plus a one-time privacy-first onboarding card and configurable self-hosted relay URL in Preferences.
- **Journal & Conference Pre-Flight Checker:** Built-in submission profiles (`arxiv`, `ieee`, `acm`, `thesis`, `generic`) with `lemmata.toml` overrides, available both in-app (with click-to-jump and one-click arXiv export) and via `lemmata preflight` CLI.
- **Side-by-Side PDF Compare:** Compare your current PDF against a snapshot or previous build with lock-step scrolling and zoom.
- **Beamer Presenter Mode 2.0:** Elapsed/countdown presenter timer, next-slide preview polish, and cleaner ink/notes controls.
- **Dockable & Resizable Side Panels:** Dock/undock and resize side panels cleanly, plus quick `latexdiff` against any Git commit or snapshot and two-way review comment resolution.
- **Searchable Preferences & AI Markdown Tables:** Filterable Preferences screen, searchable preferences + `"Share for review"` in the Command Palette, and GFM Markdown table rendering in the AI panel.

### Improved & Hardened
- **Unified semantic theme tokens:** Replaced all hardcoded RGB literals outside `theme.rs` with semantic tokens and spacing scales.
- **Core architecture & safety:** Consolidated all `write_atomic` implementations into `lemmata-env`'s symlink-guarded version, documented all `unsafe` blocks with `SAFETY:` comments, enabled `split-debuginfo` symbolication, unified OS branches into `lemmata-env::platform`, added a bounded UI job runner, and split monolithic `build.rs`, `editor/view`, `chrome`, `panels`, and `prefs` modules.
- **Quality & CI:** Verified all 26 P0 bugs fixed with regression tests, fixed `BUG-098` stale instance-claim race, made `cargo deny` blocking, pinned Windows MiKTeX CI, added coverage floors and binary-size/perf tracking, and made onboarding/welcome snapshots version-independent.

### Fixed
- Clear the `session.running` marker cleanly in `App::on_exit` so self-update restarts are not misreported as crashes.
- App tests no longer hit the live template collection.

## 4.9.0-beta.3 (2026-12-14)

### Fixed
- End the session marker in on_exit so a self-update restart is not reported as a crash

## 4.9.0-beta.2 (2026-12-14)

### Fixed
- Remove duplicate preflight entry in COMMANDS

## 4.9.0-beta.1 (2026-12-14)

### Added
- Journal and conference pre-flight checker (v4.9.0)
- Pre-Flight Check, side-by-side PDF compare, presenter timer and preview polish

### Fixed
- Remove duplicate preflight menu and palette arm

## 4.8.0-beta.1 (2026-12-14)

### Added
- Dockable side panels, reply-and-resolve review, quick latexdiff, shared bar tokens

## 4.7.0-beta.2 (2026-12-14)

### Fixed
- Privacy card waits for the TeX check; macOS-safe staged-write test; tighter coverage floors

## 4.7.0-beta.1 (2026-12-14)

### Added
- Optional lemmata-relay client for encrypted Share for review and opt-in crash reports
- Semantic theme tokens, searchable Preferences, Share for review command, AI Markdown tables

### Fixed
- Align client wire protocol, HKDF info, cursor, x/y fractions and symbol upload with live lemmata-relay
- Take over a stale instance.starting claim under an advisory lock (BUG-098)

## 4.6.0 (2026-12-14)

### Added
- Crash reports in the data folder, message box on a fatal panic or failed start, 8 MiB main-thread stack

### Fixed
- Throbber while a turn runs, keep content inside the panel, render Markdown
- Lemmata.toml main with a ./ component no longer panics on open; Windows-only lint fixes

## 4.6.0-beta.4 (2026-12-10)

A full code review, fixed: steadier, faster typing in long documents, and safer with files.

### Fixed
- Certain non-English characters near the top of a document (a spell-check magic comment, comments in the preamble) no longer crash the app.
- Presenter notes and ink, settings and open-tab sessions are never overwritten when their file can't be read; a failed save says so.
- An untrusted project can no longer read or write files outside its folder through a symbolic link, and the AI assistant's file writes stay inside the project.
- A planted file in the build folder can no longer hang Lemmata when opening a project.
- On Linux, files whose names aren't valid UTF-8 are listed, opened, saved, renamed and deleted by their exact name, never confused with a look-alike.
- Searching the PDF after clearing the search finds every match again.
- AI assistant: a cancelled session no longer keeps a CPU core busy, prompts are no longer visible in the system's process list, and shell commands time out.

### Faster
- Typing in long documents: lines aren't laid out again on every keystroke, and environments, completion and Find no longer rescan the whole document.
- The window stays responsive when files change outside Lemmata, when revealing a file in the file manager, and while a presentation saves its notes.
- PDFs share one memory budget, each PDF is parsed once, and searching and presenting are smoother.
- Builds skip redundant rescans of the project and the bibliography.

### Changed
- Settings from an older version are copied over in the background on first start.

## 4.6.0-beta.3 (2026-12-02)

Clearer reviewing and Git, and settings that say what they do.

### Changed
- Reviewing changes since a snapshot: a tidier header, −/+ on every changed line, and the changed words highlighted. Accept is the stronger button; Reject is red.
- Git says "not connected to a server" in plain words, offers "Connect a server…", and hides Pull and Push until there is one.
- Problems show a code excerpt once per line, even when several problems point at it; the error line is visible in the dark theme.
- Preferences: Compile has its own choices, "Every save" and "Only on Ctrl+S"; the selected option has a coloured edge.
- New project: the reason "Create project" is unavailable sits right beside it.
- Library cards without a preview say "Open it to see a preview".

### Fixed
- A stale test screenshot that failed CI.

## 4.6.0-beta.2 (2026-12-02)

A pass over every screen: clearer labels, fewer surprises, and fixes from a code review.

### Added
- One problem count everywhere ("1 error, 4 warnings") instead of different numbers per indicator.
- Disabled buttons say why; Bibliography and Comments keep Delete in a "…" menu.
- Clone shows the folder it will create and refuses a name that is already taken.
- Preferences fades at the bottom when more settings are below.
- Clearer dark theme: card edges, selected states and toggles are easier to see.

### Changed
- Problem excerpts wrap at spaces, never mid-word; the error line stands out in both themes.
- Git: a labelled "New branch" button; Push is off only when no server is set; the commit box hides when nothing changed.
- Presenter: "Talk length" instead of "Target".
- AI switches read positively: "AI for everyone on this project" and "AI for this project, on this computer only".
- Welcome: a visible "Skip setup" button and plain shortcut labels.

### Fixed
- Bugs from the code review: AI streams split inside a character, silent AI errors, long streams cut off, the MCP lockout, TikZ highlighting, multi-line citations, continuing a merge or rebase, and Beamer note drift.
- Bibliography rows no longer drift out of line.

### Documentation
- The Git and Comments sections of the guide match the app.

## 4.6.0-beta.1 (2026-12-02)

The first beta: a PDF that keeps up with your typing in long documents, and opt-in beta updates.

### Added
- **Beta updates (off by default):** Preferences → Updates → **Beta updates** also offers test versions like this one before they are released. Lemmata then offers whichever is newer, the latest beta or the latest release. Turning it off doesn't go back to an older version.
- **Where the build time goes:** hover over *Compiled N s* to see how long each step took (pdflatex passes, biber, latexmk) and whether the preamble was precompiled, and if not, why. `lemmata build` prints the same line, and `lemmata build --warm` waits until the preamble is precompiled, so the next build starts faster.

### Faster
- **Only the chapter you are editing:** in a document split into chapters with `\include`, the builds that follow your typing compile only the current chapter; page numbers and references to other chapters stay as they were. The status reads *Compiled … · one chapter*. Saving with Ctrl+S, Recompile and exporting build all chapters, and a chapter filter you set yourself always wins. On a 169-page thesis, an edit went from 0.94 s to 0.54 s.
- **The first pass's PDF right away:** when an edit changes references, the contents or the bibliography, the PDF of the first pass is shown at once while Lemmata finishes the remaining passes (about 1 s instead of 1.9 s on the same thesis).
- **Builds with an error in the document:** while you fix a LaTeX error, builds no longer start over through latexmk: the first one takes 2.3 s instead of 4.2 s and the ones after 1.3 s instead of 3.1 s on the thesis.
- **Builds start sooner:** after an autosave the build starts after 0.3 s instead of 0.8 s.
- **Unchanged bibliographies:** a reference manager writing the same `.bib` file again (Better BibTeX does, on every library change) no longer reruns biber or BibTeX.
- **The assistant's builds** reuse the last good build when nothing changed, instead of always building from scratch.
- **Smaller and lighter:** opening a project reads only the newest AI conversations, dark-mode PDF pages use less memory, downloaded spell-check dictionaries take 66 to 75% less disk space, and the file tree rebuilds with less work.

## 4.5.0 (2026-12-01)

An optional, off-by-default AI assistant that works with both direct API models and your own local CLI subscriptions (Claude Code, Gemini CLI, Codex, OpenCode), plus a faster release pipeline.

### Added
- **Optional AI assistant (off by default):** Enable it in Preferences → AI. When disabled, no AI icons, shortcuts, error actions, or background servers appear. Projects can also opt out locally in Project Settings or across collaborators via `[ai] disabled = true` in `lemmata.toml`.
- **Direct APIs and local CLI harnesses:** Connect Anthropic, OpenAI, OpenAI-compatible endpoints (Ollama, LM Studio, vLLM, OpenRouter), Google Gemini, native Claude Code (`stream-json`), or any ACP-compatible harness (Gemini CLI, Codex, OpenCode). API keys are stored in the OS keychain.
- **Workspace integration & live hunk review:** Open the AI panel from the left rail, press `Mod+K` to attach the current selection, click **Fix with AI** on build diagnostics, or type `@` in the composer to attach files, outline sections, or rendered PDF pages (PNGs for vision models). Edits apply directly to live editor buffers with green diff shading, per-hunk **Keep / Reject** controls, a docked changed-files tray, and per-turn **Checkpoint** restore.
- **Trust & safety boundaries:** Restricted projects lock AI to read-only **Ask** mode with Direct APIs only (blocking local harnesses, mutations, and `AGENTS.md`/`CLAUDE.md`). Destructive or build-influencing actions (deleting files, writing `lemmata.toml`/`latexmkrc`/`.git/**`, Git commits, History snapshots, and opt-in shell commands) require explicit inline approval.
- **External MCP bridge (`lemmata mcp`):** Opt-in stdio bridge in `lemmata-cli` that lets external terminal agents connect to a running Lemmata window over an authenticated loopback MCP server with the same trust and live-buffer boundaries.

### Changed
- **Faster release builds:** Switched release builds to ThinLTO, deduplicated Windows/CLI jobs during release runs, added MiKTeX/Tectonic/CLI cache warming, and removed redundant DMG re-compression passes.

## 4.4.0 (2026-12-01)

Cite sources that have no DOI, get a working bibliography with your first citation, and a maths preview that stays out of the way.

### Added
- **Cite sources without a DOI:** Insert citation → **Manual entry…** opens **Add a source**, laid out like New project, which adds a website, software or repository, report, book, article, thesis or dataset. Pick the type and only its fields show. Pasting a link fills in what it says: for GitHub, the owner, repository, folder, and a commit or branch. **Read CITATION.cff from github.com** or **Read the title from …** fill in the rest, and go online only on that click. The entry follows the project's tool (`@software`, `@online` with `urldate` for biblatex; `@misc` with `\url` for BibTeX), is shown before it's added, gets a readable key, and is cited at the cursor.
- **The first citation sets up the bibliography:** in a project without one, adding the first reference (by hand, by DOI or arXiv ID, or pasted BibTeX) also creates `refs.bib` and adds what the document needs to main.tex: `biblatex` with `\addbibresource` and `\printbibliography`, or `\bibliographystyle` and `\bibliography` for BibTeX, plus `csquotes` or `url` where needed. The dialog lists exactly what it will add, and it can be unticked.

### Changed
- **Maths preview stays out of the way in long blocks:** in an `align`, `gather` or similar block with more than four rows, the preview shows only the row the cursor is on ("Row 4 of 26") and sits at that line, instead of rendering the whole block over half the editor.
- **Esc hides the maths preview** until the cursor leaves that formula. Preferences → Editing → **Maths preview** turns it off completely.

### Fixed
- **`\intertext` in the maths preview:** the rows around an `\intertext{…}` no longer run together ("= 8e = 3").

## 4.3.0 (2026-11-28)

A comprehensive stability, performance, and workflow release delivering Overleaf-parity collaboration and publishing tools, smarter LaTeX editor intelligence, stronger build and SyncTeX reliability, faster navigation and PDF reading, hardened untrusted-project sandboxing, and over 200 bug fixes across every crate.

### Added
- **Collaboration, Git & Overleaf workflows:**
  - **Overleaf Git sync:** Automatic Overleaf URL rewrite, OS keyring credential storage, and a clean sync state machine.
  - **In-editor Git conflict resolution & prose diffs:** Resolve merge conflicts right inside Lemmata with readable prose diffs.
  - **Git-aware `latexdiff` with built-in PDF preview:** Generate and inspect redlined diff PDFs across commits or snapshots directly inside the workspace.
  - **Co-author-ready review comments:** Author attribution, Markdown handoff export, and merge-safe Git storage.
- **References, publishing & templates:**
  - **Zotero live-sync & actionable Bibliography Manager:** Sync Zotero collections with in-picker search, merge duplicate fields, click missing citation keys, and bulk-prune unused entries.
  - **Submission preflight & arXiv export:** Built-in submission preflight checks and arXiv `00README.json` packaging.
  - **Multi-target & `\includeonly` builds:** Surface multi-target switching and `\includeonly` workflows across both the workspace and CLI.
  - **User templates & CLI scaffolding:** First-class custom user templates with thumbnails and escaped variables, plus `lemmata new` / `lemmata init` in the CLI.
- **Navigation, search, PDF reading & presenter upgrades:**
  - **Offline cross-reference & file navigation:** `F12` Go to Definition, `Shift+F12` Find All References, hover jumps, and a workspace Back/Forward navigation jump stack.
  - **Unified Command Palette & Project Quick-Switch:** Prefix modes, rich symbols, calibrated MRU ranking, and instant project switching.
  - **Project search & outline ergonomics:** Selection prefill, glob filters, dirty-buffer search, keyboard navigation, outline filtering, structural actions, and responsive status-bar breadcrumbs.
  - **PDF reading & review bridge:** 2D internal link history, keyboard navigation, and right-click PDF-to-source inverse sync & comment anchoring.
  - **Presenter multi-monitor swap & live recompile sync:** Swap presenter/audience monitors on the fly, stay synced across live recompiles, and inspect enhanced rehearsal summaries.
- **Writing, math & table ergonomics:**
  - **Math-safe table & image workflows:** Math-safe TSV spreadsheet paste, `TableDialog` column alignment, *Align Table Columns* command, non-blocking PNG paste, `FigureDialog` thumbnails with styled width slider, and asset metadata/reference jump in the image viewer.
  - **Two-tier dictionaries & keyboard quick-fixes:** User + project dictionaries, compound/case matching, streaming dictionary downloads, and `Alt+Enter` / `Cmd+.` quick-fixes with session ignore.

### Changed & Faster
- **Smarter LaTeX editor intelligence:** Name-aware environment pairing and synced paired-tag rename; Tab-to-accept completion with tail replacement, brace-aware snippet insertion (`$0`, balanced braces), prefix-reusable LSP caching with request cancellation, and project-wide loaded-package ranking; LaTeX-aware auto-closing (`$`, `\{`, `\(`, `\[`, `$$` promotion); smart `Enter` indentation and opt-in `\item` continuation.
- **Build reliability, SyncTeX & diagnostics:** Deterministic artifact-driven `Bib::Auto` (BibTeX/Biber) detection; direct-build support for `makeindex`, `nomencl`, and trusted `makeglossaries`; transparent `minted` `outdir` integration; stem-keyed `.last-good` PDF/SyncTeX preservation with tri-state freshness banners and collapsible cascade errors; 2D multi-column & Beamer `\pause` SyncTeX accuracy with relative `Input:` path resolution and anchor-preserving rebuilds; `.fls`-validated error attribution, expanded CTAN package typo suggestions, and one-click diagnostic fixes.
- **Large-thesis performance:** Incremental `LineStateCache<S>` shared across syntax highlighting and prose tokenization, verbatim-safe `O(log E)` folding and `O(N)` fold-all, viewport-scoped grammar checking, zero-syscall `\input` hover previews, selective transitive math macro extraction with persistent worker font caching, and a shared 32 MiB LRU image cache.

### Fixed
- **Security & stability hardening:** Enforced untrusted-project read/write sandboxing across builds, Git, bibliography, hover, CLI, and images; bounded HTTP streams, SyncTeX gzip-bomb rejection, BibTeX macro expansion cycle caps, and cross-platform subprocess cleanup (Unix process groups + Windows Job Objects).
- **Over 200 bug fixes across editor, PDF, Git, History, Presenter, CLI, and UI:** Resolved Quit-saving lockouts, Wayland pinch drop UAF, multi-cursor edit/caret mapping, dirty-file reload conflict preservation, Presenter VRAM cap and whiteboard indexing, Editor/PDF workspace card rounded-corner clipping, and all remaining P0–P3 issues from the full codebase audit.

## 4.2.1 (2026-11-27)

### Added
- **3-step Pen & Highlighter size controls (`Fine` · `Medium` · `Bold`):** Added a three-dot thickness selector right beside the ink color swatches whenever **Pen** (`D`) or **Highlight** (`U`) is active (also adjustable on the fly with `[` / `]`), persisted independently per tool in `.lemmata/presenter.json` and matched in annotated PDF export.

### Fixed
- **Uniform anti-aliased Highlighter rendering:** Replaced `epaint` polyline tessellation on translucent highlighter strokes with pixel-aligned, native-resolution `tiny-skia` alpha masks cached per slide view size—eliminating darker half-circles at start/end caps, darker overlapping shards on tight bends and loops, and blurry or snapping strokes while dragging across simultaneous stage and filmstrip views.

## 4.2.0 (2026-11-27)

A complete redesign of Presenter View matching Lemmata's active light and dark themes, paired with customizable stage panels and five new live-presentation tools.

### Added
- **Customizable Presenter Console & `View` popover:** Rebuilt Presenter View around Lemmata's active Light/Dark palette and shared card/toolbar components, with a **View** popover to toggle **Speaker notes**, **Next slide**, **Filmstrip**, **Notes on right**, and **Dark stage**, plus smart auto-hide when slides have no speaker notes and one-click panel width reset.
- **Insertable drawable whiteboard slides (`K`):** Insert blank drawable whiteboard pages anywhere in the deck via the footer **+ Blank** button, the **View** popover, or `K` (keeping **Whiteout** (`W`) as a clean whiteout screen). Automatically arms the Pen, supports an optional **Grid** background and **Remove** button, persists per-slide strokes in `.lemmata/presenter.json`, and exports cleanly in interleaved order in annotated PDFs.
- **Section & appendix quick-jump:** Click the current section label in the header to open a quick-jump popover across PDF outline bookmarks, browse sections along a horizontal strip in **Overview** (`G`), or step between sections directly with `Shift+←` / `Shift+→`.
- **Translucent Highlighter (`U`) & `Shift`-straight lines:** Added a semi-transparent **Highlighter** (`U`) alongside the 4-color **Pen** (`Crimson`, `Sky`, `Amber`, `Emerald`), exported as true translucent PDF graphics states (`/ExtGState`) in annotated PDFs. Hold `Shift` while dragging with Pen or Highlighter to draw crisp straight lines with automatic horizontal/vertical snapping.
- **Synced Slide Magnifier (`Z`):** Click and hold with the **Zoom** lens (`Z`) to inspect fine equations, plots, or tables at 2.4× magnification—synced live across both Presenter and Audience screens with high-resolution PDF rendering.
- **Rehearsal per-slide timing breakdown:** Tracks cumulative time spent on each slide while the timer runs, showing live per-slide time in the **CURRENT SLIDE** header, duration badges on **Overview** thumbnails, and a **LONGEST SLIDES** top-3 breakdown in the final-slide **TALK SUMMARY**.

### Changed
- **Richer presenter workflows:** Added an audience-freeze alert outline with one-click **Push slide** when browsing ahead while frozen, an **UP NEXT NOTES** preview teaser, double-click speaker note editing with `# Heading` styling and `From .tex` / `Edited` / `Reset` origin controls, automatic filmstrip centering on the active slide, an audience floating-HUD laser toggle, and a grouped **Shortcuts** overlay.

## 4.1.2 (2026-11-27)

### Changed
- **Progressive PDF toolbar layout:** Replaced the single `660 px` collapse cliff in the PDF toolbar with progressive width thresholds so **Present full screen**, **Document outline**, **Page thumbnails**, and **Open in external viewer** stay visible directly on the bar whenever there is room (zoom `−`/`+` hide below `580 px`, outline/thumbnails/external move to `⋯` below `520 px`, Present moves below `450 px`, and page arrows below `405 px`).
- **Click-to-light Laser & Spotlight:** Laser pointer (`L`) and Spotlight (`S`) now only light while pressing and holding the mouse button on the slide (synced live across Presenter and Audience windows), so you can keep either tool armed without leaving a persistent dot or dimmed slide on screen.
- **Focused Spotlight size:** Replaced the oversized Spotlight circle stroke with an exact compact annulus cutout (`8.5%` of slide height, capped at `76 px` radius) so Spotlight cleanly highlights a single formula or bullet instead of the whole slide.
- **Faster Windows CI:** Split the Windows workflow into parallel unit/UI tests (`--test-threads=4`), 2-thread app integration tests, and 1-thread MiKTeX scenarios.

## 4.1.1 (2026-11-27)

Bug-fix and stability release hardening Presenter View, modals, History restore, Word Count, viewers, and Windows path handling—paired with proactive UI geometry, modal isolation, and boundary tests.

### Fixed
- **Presenter View bottom bar flicker & interaction:** Fixed a 60 Hz hover-oscillation loop in the audience floating HUD caused by gating visibility on background stage hover (`r.hovered()`), added click-blocking on HUD pill padding, and kept the HUD accessible while hovered even with stage tools active.
- **Presenter View rendering, overlays & layout:**
  - Raised the per-page render cache limit to eliminate an unbounded re-render loop when Presenter Console, Filmstrip, and Beamer second-screen notes are open together.
  - Made the Presenter Shortcuts overlay scrollable and tall enough so all 14 shortcut rows stay inside the card.
  - Moved target-duration and PDF-export popovers onto full-window click-absorbing scrims so outside clicks never leak through to underlying controls, prevented narrow-width clamp panics and target-popover overflow, and blocked stage shortcuts behind open overlays/popovers.
  - Cleared presenter-only transient states when closing the presenter window or navigating to Overview / Beamer-notes slides, prevented clicks during Frozen + Pen from advancing slides behind the frozen screen, kept single-screen laser/spotlight fade animations smooth, and exited single-screen fullscreen before opening the OS Save dialog.
  - Made presenter header, stage splitters, speaker notes card, and HUD layout strictly non-overlapping and non-negative across all viewport sizes, aligned countdown overtime display so `"+0:00"` never flashes, protected malformed `.lemmata/presenter.json` files from being overwritten, and improved `.tex` `\note{}` extraction (escaped `\%`, multi-byte UTF-8, `\input`/`\include` files, non-shadowing fallback).
  - Unified annotated PDF handout wrapping width, split long unbreakable tokens (such as URLs), added ellipsis on truncated notes, and rejected degenerate zero-dimension PDF pages cleanly.
- **History restore & open tabs:** Restoring a snapshot that removes an open file now closes its tab cleanly without emitting a spurious `"changed outside Lemmata"` error toast, and open image/PDF viewer tabs are refreshed or closed alongside text editors.
- **Modal & keyboard precedence:** Guarded the References panel (`Escape`), Raw TeX Log / PDF pane (`Ctrl+F` / `F3`), Notices drawer (`Escape`), and unresolved file-conflict modals so background panels never steal keys from foreground dialogs or shortcut recording; restored previous widget focus automatically even when closing modals via footer buttons.
- **Dialogs, viewers, shortcuts & Word Count:**
  - Stacked *Later* and *Install and restart* below wrapped text in the Update toast so long errors never push buttons off-screen.
  - Canonicalized punctuation shortcuts (`Mod-Shift-?` / `Mod-Shift-/`, `Shift-[` / `{`) for clash detection, stripped paste/copy/cut events during shortcut recording, and truncated long shortcut labels against right-aligned key chips.
  - Hardened the Image viewer toolbar, status pill, and fit scaling against narrow panes and zero-dimension images, and scheduled idle repaint for the *Report a problem* `"Copied"` button reset.
  - Fixed Word Count to ignore commented `% \begin{document}`, count prose/commands on the `\begin{document}` line, and count only real LaTeX `\...cite` commands (ignoring words like `excite{...}`).
- **Windows paths, PDF view & settings:** Fixed a UTF-8 byte-index panic in Library path formatting on non-ASCII Windows paths outside `\Users\`, guarded `PdfView` / `Engine` against zero or non-finite PDF page sizes, and normalized float-encoded `indent` JSON values (`2.0`/`4.0`/`8.0`) so Preferences displays the true indentation.

## 4.1.0 (2026-11-27)

A major overhaul of Presenter View and presentation mode—built for live lectures and academic talks—alongside a 4.0 polish pass across all remaining dialogs and viewers.

### Added
- **Studio-dark Presenter Console overhaul:** Layered obsidian stage design, crisp Lucide icon controls, live audience status badges (`LIVE ON STAGE`, `BLACKOUT`, `WHITEOUT`, `FROZEN`), draggable splitters between Current Slide / Right Column and Next Slide / Speaker Notes, presenter fullscreen toggle, and a collapsible bottom **Slide Filmstrip** (`M`).
- **Smart timer, target countdown & dual-track pacing bar:** Set a target talk duration (`5m`–`60m` or `−1m`/`+1m`), click the timer to toggle Elapsed vs. Remaining/Overtime, view estimated finish time next to the wall clock, and track slide progress against time pace on the header pacing bar.
- **Synced stage tools (Laser, Spotlight, Freehand Pen):** Point on the presenter preview or audience slide with a live red **Laser** (`L`) + fading trail, focus attention with **Spotlight** (`S`), or annotate slides in Red, Blue, or Amber **Pen** ink (`D`) with per-slide persistence, **Undo** (`Ctrl+Z`), and **Clear** (`C`).
- **Audience screen controls & shortcuts overlay:** Added **Whiteout** (`W`), **Freeze** (`F` — hold the audience on the current slide while browsing ahead or reading notes), an auto-hiding interactive floating HUD on the audience window, PDF bookmark section headings in the header and **Overview Grid** (`G`), and a translucent **`?` Presenter Shortcuts** overlay.
- **Editable speaker notes & annotated PDF export (during or after presentation):**
  - Supports Beamer second-screen PDF notes (with **Swap L/R** for `second screen=left`) *and* native per-slide speaker notes stored in `.lemmata/presenter.json` (auto-seeded from `\note{...}` and `% NOTE:` comments) with podium-readable `A−`/`A+` font sizing.
  - Export **Slides + speaker notes (handout)** or **Annotated slides only** as a crisp PDF (with native PDF vector paths for all drawn ink strokes) right during the talk (**Save PDF**), from the post-presentation **Save annotated PDF?** prompt, or anytime from the command palette (*Export annotated slides with notes…*) without modifying your `.tex` source files.

### Changed
- **Image & PDF viewer tabs:** Replaced the misplaced LaTeX formatting bar on viewer tabs with a dedicated compact image viewer toolbar (`filename`, dimensions, `Fit` / `100%`) and dark-mode-aware transparency checkerboard.
- **Keyboard shortcuts sheet:** Added a **Presenting** shortcuts section, sculpted keycap pills with accent recording rings, Lucide clear/reset icon buttons, and a **Reset all** action.
- **Word count dialog:** Upgraded to rounded stat tiles, estimated reading and speaking times, and proportional per-file bars.
- **Dialogs, History diff & Update toast:** Added **Copy details** + system summary chips to *Report a problem*, version pills and tinted icon badges to *What's new*, an elevated header and `−`/`+` gutter markers to History diff, and an inline download progress bar to the update toast.
- **Documentation:** Replaced superseded v1–v3 planning docs with [docs/architecture.md](docs/architecture.md) and updated [docs/guide.md](docs/guide.md), [docs/website-handoff.md](docs/website-handoff.md), [docs/release-checklist.md](docs/release-checklist.md), and [CONTRIBUTING.md](CONTRIBUTING.md).

## 4.0.0 (2026-11-26)

A major visual refresh paired with a comprehensive performance, security, and install-size overhaul—with zero features removed.

### Added
- **Refreshed interface across all screens:** Redesigned Library (grid and list views, sidebar navigation, search, folder organization), Workspace chrome, Preferences, Project settings, Bibliography manager, Symbols, and modal dialogs, paired with the new **Typeset Split** app icon set.
- **Guided 4-step Welcome & TeX setup:** New two-column setup shell with an animated miniature split-workspace preview, visual System/Light/Dark theme cards with live typography preview, grouped workflow preferences, starter action cards, and a unified TeX Live / Tectonic onboarding flow.

### Changed
- **Smaller install footprint:** Bundled Hunspell dictionaries (`en`, `en-GB`, `de`, `fr`) now ship gzip-compressed (cutting dictionary disk usage by ~70%), `wgpu` GPU backends are gated per target OS, release profiles are tuned for size on cold crates (plus a dedicated `panic = "abort"` profile for `lemmata-cli`), and `.rpm`/NSIS/tarball packaging uses stronger compression.
- **Tighter trust and path boundaries:** Hardened project path validation, canonicalized project trust lookups across Windows and Unix, and strengthened shell/latexdiff command safety, SVG decompression guards, and settings persistence.

### Faster
- **Editor & UI responsiveness:** Cross-frame `LineLayout` (`Arc<Galley>`) caching, zero-copy `LayoutJob` slicing, in-place height updates on same-line edits, memoized bracket matching and math-under-cursor lookup, and a fast-path LaTeX syntax highlighter.
- **Zero idle CPU when unfocused:** Caret blink stops waking the app when the window is unfocused or minimized, redundant 30 ms PDF polling and per-frame `tectonic` disk `stat()` syscalls are removed, and toast timers wake once at exact expiry.
- **PDF, Math & SVG rendering:** Eliminated full-page pixel copies in light-mode PDF rendering, throttled multi-page GPU texture uploads, switched math preview cache to O(1) LRU ticks, and cached the SVG viewer's font database.
- **LaTeX builds, SyncTeX, BibTeX & Git:** Eliminated up to 9 redundant directory walks and double `.log` reads per build, offloaded build file hashing to blocking threads with `(len, mtime)` for binary assets, cached parsed `.bib` files across `.tex` autosaves, streamed `.synctex.gz` line-by-line to cut peak RAM, cached Git repo metadata with adaptive command backoff, sped up History full-project restore with `diff-tree`, and moved spellchecking to a persistent worker thread with a 2-entry dictionary LRU.

### Fixed
- Resolved dozens of UI state, accessibility, editor/PDF interaction, Windows trust-key/CRLF, and macOS trackpad momentum/packaging edge cases identified across the full codebase audit and release candidate cycle.

## 4.0.0-rc.5 (2026-11-25)

A major visual refresh paired with a comprehensive performance, security, and install-size overhaul—with zero features removed.

### Fixed (since rc.4)
- Awaited async `save_project_config` completion via `wait_for` in `build_targets_toolbar_picker_switches_main_and_engine` instead of a fixed 3-frame step count.

## 4.0.0-rc.4 (2026-11-25)

A major visual refresh paired with a comprehensive performance, security, and install-size overhaul—with zero features removed.

### Fixed (since rc.3)
- Normalized CRLF line endings across all assertions in the Windows figure/table insertion test and added retries for transient macOS `hdiutil: Resource busy` DMG packaging errors.

## 4.0.0-rc.3 (2026-11-25)

A major visual refresh paired with a comprehensive performance, security, and install-size overhaul—with zero features removed.

### Fixed (since rc.2)
- Fixed macOS Find-bar test flake caused by an async startup toast overlapping the bottom Find bar and normalized CRLF line endings in the Windows table-insertion test.

## 4.0.0-rc.2 (2026-11-25)

A major visual refresh paired with a comprehensive performance, security, and install-size overhaul—with zero features removed.

### Fixed (since rc.1)
- Canonicalized project trust lookups in `Settings::trust_of` / `set_trust` so Windows path normalization matches migrated pre-3.2 entries consistently.
- Fixed macOS & Linux CI test portability (synthetic momentum test gating on macOS, deterministic Welcome shortcut labels under tests, software-renderer pixel thresholds, and Find/notification test stability).

## 4.0.0-rc.1 (2026-11-25)

A major visual refresh paired with a comprehensive performance, security, and install-size overhaul—with zero features removed.

### Added
- **Refreshed UI across all screens:** Redesigned Library (grid and list views, sidebar navigation, search, folder organization), Workspace chrome, Preferences, Project settings, Bibliography manager, Symbols, and modal dialogs, paired with the new **Typeset Split** app icon set.
- **Guided 4-step Welcome & TeX setup:** New two-column setup shell with an animated miniature split-workspace preview, visual System/Light/Dark theme cards with live typography preview, grouped workflow preferences, starter action cards, and a unified TeX Live / Tectonic onboarding flow.

### Changed
- **Smaller install footprint:** Bundled Hunspell dictionaries (`en`, `en-GB`, `de`, `fr`) are now shipped gzip-compressed (cutting dictionary disk usage by ~70%), `wgpu` GPU backends are gated per target OS, release profiles are tuned for size on cold crates (plus a dedicated `panic = "abort"` profile for `lemmata-cli`), and `.rpm`/tarball/NSIS packaging uses stronger compression.
- **Tighter trust and path boundaries:** Hardened project path validation, shell/latexdiff command safety, SVG decompression guards, and settings persistence.

### Faster
- **Editor & UI responsiveness:** Cross-frame `LineLayout` (`Arc<Galley>`) caching, zero-copy `LayoutJob` slicing, in-place height updates on same-line edits, memoized bracket matching and math-under-cursor lookup, and a fast-path LaTeX syntax highlighter.
- **Zero idle CPU when unfocused:** Caret blink stops waking the app when the window is unfocused or minimized, redundant 30 ms PDF polling and per-frame `tectonic` disk `stat()` syscalls are removed, and toast timers wake once at exact expiry.
- **PDF, Math & SVG rendering:** Eliminated full-page pixel copies in light-mode PDF rendering, throttled multi-page GPU texture uploads, switched math preview cache to O(1) LRU ticks, and cached the SVG viewer's font database.
- **LaTeX builds, SyncTeX, BibTeX & Git:** Eliminated up to 9 redundant directory walks and double `.log` reads per build, offloaded build file hashing to blocking threads with `(len, mtime)` for binary assets, cached parsed `.bib` files across `.tex` autosaves, streamed `.synctex.gz` line-by-line to cut peak RAM, cached Git repo metadata with adaptive command backoff, sped up History full-project restore with `diff-tree`, and moved spellchecking to a persistent worker thread with a 2-entry dictionary LRU.

### Fixed
- Resolved dozens of UI state, accessibility, PDF/editor interaction, and edge-case bugs identified during a full codebase audit.

## 3.3.0 (2026-11-24)

A release of fixes and smaller features from a review of the whole app: more than 200 problems, from wrong clicks in the Compile menu to text that could be lost in rare cases.

### Added
- A Code block button in the edit bar. It lists common languages and inserts a `lstlisting` block, which needs no shell escape; when your document already loads minted, it inserts a minted block. The language names also complete after `\begin{minted}{`, `\mintinline{`, `\inputminted{` and `language=`.
- A warning before building when your document loads minted but shell escape can't run (it is off, the project isn't trusted, or the engine is Tectonic), with a button to Project settings.
- `\begin{` offers the environments of packages such as minted, algorithm, tcolorbox and mdframed, and offers to load the package.
- Build only some chapters: Project settings lists the chapters your main file `\include`s, and ticking some builds only those (`\includeonly`), trusted or not.
- Paste a BibTeX entry into the citation picker or the bibliography manager to add it. A key already taken gets a letter added; a DOI already in your library isn't added twice, also not from an online search.
- Right-click in the editor keeps the selection and offers Cut, Copy and Paste, plus the suggestions on a misspelled word.
- With word wrap off, long lines scroll sideways and the view follows the cursor.
- PDF text selection runs over page breaks, Ctrl+A selects the whole PDF, and copying waits for the text of pages that weren't loaded yet. Email links in a PDF open, and links work in PDF tabs too.
- TIFF and BMP figures open, pictures are turned as their camera recorded, and the real size is shown for pictures over 8192 pixels.
- History pages back past the newest 200 snapshots, takes a snapshot when you open a project that changed outside Lemmata, and says when a manual snapshot had nothing new.
- Citations are found by any co-author or title in the picker and in `\cite` completion.
- The command palette lists Undo and Redo and hides editor commands when no file is open.
- With many tabs open they narrow and scroll to the active one, show their folder when two have the same name, and show their path on hover. Closing a tab shows its neighbour.

### Changed
- Releases stop before publishing anything if a publishing secret or the release notes are missing, instead of publishing only in part.
- Saving a latin1 (Windows-1252) file keeps it latin1, also after all its special characters were deleted.
- Replace all saves unsaved edits and searches again first, so it changes exactly the lines it lists. When results stop at 2000, it says so and replaces only the listed ones.
- Git commands get ten minutes before they're stopped, a stopped command gets to remove its lock files, and the Git panel lists and stages only the project's folder when the repository is bigger.
- The raw log view shows the start and the end of logs over 1 MB.
- Dialogs with unsaved changes no longer close on a click beside them, and their × button no longer gets focus first.

### Faster
- PDF: pages land on screen first after a far jump or while searching, a PDF that fails to reload keeps showing the old pages, and the presentation keeps fewer textures.
- The editor no longer copies the whole text for screen readers when none is running, fold arrows don't scan whole sections on each key, and search no longer builds a table the size of the file.
- Comparing two very different versions of a file in History no longer takes up to a gigabyte of memory.
- Analysing the project after a save waits two seconds after the last one.

### Fixed
- The Compile menu did the wrong thing from "Normal" on: Fast (draft) turned draft off, Clear cached files turned on Stop at the first error, and Stop compiling did nothing.
- Projects that use BibTeX and aren't trusted got no bibliography on TeX Live; citations in `\include`d chapters are now found too.
- Enter after `\begin{X}` adds `\end{X}` also when arguments follow (`\begin{minted}{python}`, `\begin{figure}[h]`) and when the cursor is still before the closing brace.
- Typing in a long wrapped paragraph no longer makes the view jump, and Down walks through its rows.
- Code in verbatim, lstlisting and minted blocks and in `\verb` is no longer coloured or paired as LaTeX, and `\begin`/`\end` pairs with different names are underlined.
- One duplicate key, undefined `@string` or broken entry no longer hides a whole `.bib` file, and entries using `@string` macros show their fields.
- Arguments such as `[htbp]` and `{lcr}` after `\begin` are no longer spell checked, the spell-check language is read from `\documentclass` options and `main=`, and text sent for grammar keeps its numbers.
- Latin1 files are found by project search, rename, Find unused files and the bibliography manager.
- Restoring a snapshot never deletes a file just because Git couldn't read it.
- Builds without latexmk rerun when the contents or the lists of figures change and keep going past errors when you asked them to; `.bib` errors from biber or BibTeX are shown; a fatal error with no other message is explained.
- `!pdfTeX error`, font warnings and missing characters are reported, and errors after an overfull box point at the right file.
- Switching projects during a build no longer waits for that build to finish.
- Project replace with a pattern that can match nothing changes only what it found; editing the replacement keeps the lines you unticked.
- Quick changes in the Compile menu land in `lemmata.toml` in order and stay on screen.
- A PDF no longer loses its selection and reloads its pages when another PDF is open at the same time (a PDF tab or a presentation).
- Reloading a file changed outside keeps your cursors and folds; CRLF files keep CRLF line breaks; "Load the version on disk" that can't be read keeps your edits.
- Image and PDF tabs reload when their file changes and close when it's deleted.
- Deleting a file whose save failed says its edits are gone; a partial Undo of a move keeps the rest for later.
- Review comments pulled from Git are no longer overwritten by the next save.
- Ctrl+Shift+7 comments lines on German and French keyboards.
- On Windows, Lemmata's icon shows in Explorer, the Start menu, pinned taskbar entries and the window, instead of the generic one.
- Format document says which Perl module latexindent is missing (on Arch, for example) and how to install it, instead of printing Perl's search path.
- Completion offers the open environment first after `\end{`, leaves `\href` alone and keeps snippets out of paths and key lists.
- A clone can be left with Cancel again and is added to the library if it finishes later.
- Settings files that can't be read are kept as `.bak` before being replaced, and one badly shaped setting no longer resets all of them.
- Many smaller fixes in the editor, search, the file tree, the library, the PDF view, presentations, exports and the command-line tool.

## 3.3.0-rc.1 (2026-11-24)

A release of fixes and smaller features from a review of the whole app: more than 200 problems, from wrong clicks in the Compile menu to text that could be lost in rare cases.

### Added
- A Code block button in the edit bar. It lists common languages and inserts a `lstlisting` block, which needs no shell escape; when your document already loads minted, it inserts a minted block. The language names also complete after `\begin{minted}{`, `\mintinline{`, `\inputminted{` and `language=`.
- A warning before building when your document loads minted but shell escape can't run (it is off, the project isn't trusted, or the engine is Tectonic), with a button to Project settings.
- `\begin{` offers the environments of packages such as minted, algorithm, tcolorbox and mdframed, and offers to load the package.
- Build only some chapters: Project settings lists the chapters your main file `\include`s, and ticking some builds only those (`\includeonly`), trusted or not.
- Paste a BibTeX entry into the citation picker or the bibliography manager to add it. A key already taken gets a letter added; a DOI already in your library isn't added twice, also not from an online search.
- Right-click in the editor keeps the selection and offers Cut, Copy and Paste, plus the suggestions on a misspelled word.
- With word wrap off, long lines scroll sideways and the view follows the cursor.
- PDF text selection runs over page breaks, Ctrl+A selects the whole PDF, and copying waits for the text of pages that weren't loaded yet. Email links in a PDF open, and links work in PDF tabs too.
- TIFF and BMP figures open, pictures are turned as their camera recorded, and the real size is shown for pictures over 8192 pixels.
- History pages back past the newest 200 snapshots, takes a snapshot when you open a project that changed outside Lemmata, and says when a manual snapshot had nothing new.
- Citations are found by any co-author or title in the picker and in `\cite` completion.
- The command palette lists Undo and Redo and hides editor commands when no file is open.
- With many tabs open they narrow and scroll to the active one, show their folder when two have the same name, and show their path on hover. Closing a tab shows its neighbour.

### Changed
- Releases stop before publishing anything if a publishing secret or the release notes are missing, instead of publishing only in part.
- Saving a latin1 (Windows-1252) file keeps it latin1, also after all its special characters were deleted.
- Replace all saves unsaved edits and searches again first, so it changes exactly the lines it lists. When results stop at 2000, it says so and replaces only the listed ones.
- Git commands get ten minutes before they're stopped, a stopped command gets to remove its lock files, and the Git panel lists and stages only the project's folder when the repository is bigger.
- The raw log view shows the start and the end of logs over 1 MB.
- Dialogs with unsaved changes no longer close on a click beside them, and their × button no longer gets focus first.

### Faster
- PDF: pages land on screen first after a far jump or while searching, a PDF that fails to reload keeps showing the old pages, and the presentation keeps fewer textures.
- The editor no longer copies the whole text for screen readers when none is running, fold arrows don't scan whole sections on each key, and search no longer builds a table the size of the file.
- Comparing two very different versions of a file in History no longer takes up to a gigabyte of memory.
- Analysing the project after a save waits two seconds after the last one.

### Fixed
- The Compile menu did the wrong thing from "Normal" on: Fast (draft) turned draft off, Clear cached files turned on Stop at the first error, and Stop compiling did nothing.
- Projects that use BibTeX and aren't trusted got no bibliography on TeX Live; citations in `\include`d chapters are now found too.
- Enter after `\begin{X}` adds `\end{X}` also when arguments follow (`\begin{minted}{python}`, `\begin{figure}[h]`) and when the cursor is still before the closing brace.
- Typing in a long wrapped paragraph no longer makes the view jump, and Down walks through its rows.
- Code in verbatim, lstlisting and minted blocks and in `\verb` is no longer coloured or paired as LaTeX, and `\begin`/`\end` pairs with different names are underlined.
- One duplicate key, undefined `@string` or broken entry no longer hides a whole `.bib` file, and entries using `@string` macros show their fields.
- Arguments such as `[htbp]` and `{lcr}` after `\begin` are no longer spell checked, the spell-check language is read from `\documentclass` options and `main=`, and text sent for grammar keeps its numbers.
- Latin1 files are found by project search, rename, Find unused files and the bibliography manager.
- Restoring a snapshot never deletes a file just because Git couldn't read it.
- Builds without latexmk rerun when the contents or the lists of figures change and keep going past errors when you asked them to; `.bib` errors from biber or BibTeX are shown; a fatal error with no other message is explained.
- `!pdfTeX error`, font warnings and missing characters are reported, and errors after an overfull box point at the right file.
- Switching projects during a build no longer waits for that build to finish.
- Project replace with a pattern that can match nothing changes only what it found; editing the replacement keeps the lines you unticked.
- Quick changes in the Compile menu land in `lemmata.toml` in order and stay on screen.
- A PDF no longer loses its selection and reloads its pages when another PDF is open at the same time (a PDF tab or a presentation).
- Reloading a file changed outside keeps your cursors and folds; CRLF files keep CRLF line breaks; "Load the version on disk" that can't be read keeps your edits.
- Image and PDF tabs reload when their file changes and close when it's deleted.
- Deleting a file whose save failed says its edits are gone; a partial Undo of a move keeps the rest for later.
- Review comments pulled from Git are no longer overwritten by the next save.
- Ctrl+Shift+7 comments lines on German and French keyboards.
- Completion offers the open environment first after `\end{`, leaves `\href` alone and keeps snippets out of paths and key lists.
- A clone can be left with Cancel again and is added to the library if it finishes later.
- Settings files that can't be read are kept as `.bak` before being replaced, and one badly shaped setting no longer resets all of them.
- Many smaller fixes in the editor, search, the file tree, the library, the PDF view, presentations, exports and the command-line tool.

## 3.2.0 (2026-11-19)

A security and reliability release. Opening a project you got from someone else can no longer run code on your computer or write outside the project's folder.

### Changed
- Opening a project for the first time asks whether you trust its authors, before anything in it is read or run. Your answer is kept per folder and can be changed in Project settings. Projects you create from a bundled template are trusted without asking, unless the template brings a `latexmkrc` or turns on shell escape. Projects you already use ask once after the update, except those you had allowed shell escape for, which stay trusted.
- A restricted (untrusted) project still builds, but runs nothing of its own: the TeX engine is run directly instead of through latexmk, shell escape is off whatever `lemmata.toml` says, texlab can't run the project's `latexmkrc`, and the Git panel and "PDF of the changes" are off until you trust it.
- The command-line tool treats projects as restricted too: `lemmata build`, `watch`, `lint` and `export` honour a project's `latexmkrc` and shell escape only with `--trust`.
- History only uses a snapshot store Lemmata created on this computer. A store a project brings along is used once you trust the project.
- Git commands Lemmata runs on its own (snapshots, status, the Git panel's view) never run a repository's hooks or helpers and never reach the network.

### Added
- The command palette has the actions that only had a shortcut: Save, Close tab, Find, Go to line, Select all matches, Next and Previous problem, Next TODO, Next comment, Go to definition, Find references, Bold, Italic, heading level up and down, Fold all and Unfold all.
- `.bib` files are highlighted: entry types, keys, field names, braces and comments.
- Words in `\foreignlanguage` and `otherlanguage` are counted but not spell checked.
- The window's zoom is kept for the next start.

### Faster
- Saving no longer reads and hashes every project file up to three times: a build hashes once, and files over 1 MB (figures, data) are compared by size and modification time.
- Long lists draw only the rows in view: project search, the outline and the bibliography manager. The citation picker matches once per search instead of four times a frame.
- Typing in very long files: renaming an environment in a 20,000-line file is about five times faster per key, and review comments no longer slow every key down.

### Fixed
- Two cursors whose deletions overlap (for example Ctrl+Backspace with two cursors in one word) no longer crash the app.
- "Sync from Zotero" with Zotero closed no longer empties `zotero.bib`.
- A file another program changed is reloaded without being counted as an unsaved edit, so it is no longer written back, and after a Git branch switch the old branch's text can't overwrite the new one.
- Deleting a file saves what you typed since the last save first, so Undo brings back the latest version.
- A main file with a dot in its name (`paper.v2.tex`) shows its PDF.
- Deleted files leave the project's trash after a week, as the delete dialog says.
- Replace all no longer replaces at stale positions after the text changed since the search.
- Undo in the file tree waits for saves, so undoing a new file or a rename leaves no copy behind.
- Cut with a selection and an empty cursor no longer deletes a character the clipboard never got.
- Review comments move with a renamed or moved file.
- Files that aren't UTF-8 (Latin-1 or Windows-1252) open, are saved back in Windows-1252, and are exported to arXiv unchanged.
- An edit to a file outside the project that the document reads (`\input{../common}`, a `.sty` in TEXMFHOME, `~/library.bib`) counts as a change, and the fast rebuild reruns biber or BibTeX for a changed outside `.bib`.
- Warnings point at the right file when its name contains spaces.
- Session restore finishes when a tab's file can't be read or all tabs are images and PDFs.
- F12 says why when texlab can't answer yet; renaming a label says when History can't undo it.
- A cursor between the two characters of a Windows line break no longer crashes word moves or Enter, and a completion from before an edit is no longer applied at old positions.
- A grammar check that answers after the text got shorter no longer crashes the app.
- Saving a project as a template copies the files of linked folders.
- `lemmata watch` keeps watching after a failed build.
- `lemmata build` with nothing changed says the PDF is up to date instead of "no PDF written".
- Opening the last project at start no longer says "TeX isn't installed yet" while TeX is still being found.
- PDF pages sometimes stayed blank after switching documents quickly.
- On Windows, moving a project to the trash right after closing it no longer fails because its language server or a background preamble build was still running in the folder.
- On Windows, the outline of a restricted project follows `\input` files in subfolders.
- Security: project files that are crafted to harm, such as deeply nested or looping bibliographies, absurdly sized PDF pages and images, oversized SyncTeX files, links to endless files or named pipes, and unusual file names, can no longer crash the app, fill memory, hang it or reach outside the project; file saves can't be redirected by links planted in a project, and in a restricted project no write follows a link out of it; `lemmata://open` links refuse network paths; and the updater only installs a build signed after the running version.

## 3.2.0-rc.1 (2026-11-19)

The first release candidate for 3.2.0. A security and reliability release. Opening a project you got from someone else can no longer run code on your computer or write outside the project's folder.

### Changed
- Opening a project for the first time asks whether you trust its authors, before anything in it is read or run. Your answer is kept per folder and can be changed in Project settings. Projects you create from a bundled template are trusted without asking, unless the template brings a `latexmkrc` or turns on shell escape. Projects you already use ask once after the update, except those you had allowed shell escape for, which stay trusted.
- A restricted (untrusted) project still builds, but runs nothing of its own: the TeX engine is run directly instead of through latexmk, shell escape is off whatever `lemmata.toml` says, texlab can't run the project's `latexmkrc`, and the Git panel and "PDF of the changes" are off until you trust it.
- The command-line tool treats projects as restricted too: `lemmata build`, `watch`, `lint` and `export` honour a project's `latexmkrc` and shell escape only with `--trust`.
- History only uses a snapshot store Lemmata created on this computer. A store a project brings along is used once you trust the project.
- Git commands Lemmata runs on its own (snapshots, status, the Git panel's view) never run a repository's hooks or helpers and never reach the network.

### Added
- The command palette has the actions that only had a shortcut: Save, Close tab, Find, Go to line, Select all matches, Next and Previous problem, Next TODO, Next comment, Go to definition, Find references, Bold, Italic, heading level up and down, Fold all and Unfold all.
- `.bib` files are highlighted: entry types, keys, field names, braces and comments.
- Words in `\foreignlanguage` and `otherlanguage` are counted but not spell checked.
- The window's zoom is kept for the next start.

### Faster
- Saving no longer reads and hashes every project file up to three times: a build hashes once, and files over 1 MB (figures, data) are compared by size and modification time.
- Long lists draw only the rows in view: project search, the outline and the bibliography manager. The citation picker matches once per search instead of four times a frame.
- Typing in very long files: renaming an environment in a 20,000-line file is about five times faster per key, and review comments no longer slow every key down.

### Fixed
- Two cursors whose deletions overlap (for example Ctrl+Backspace with two cursors in one word) no longer crash the app.
- "Sync from Zotero" with Zotero closed no longer empties `zotero.bib`.
- A file another program changed is reloaded without being counted as an unsaved edit, so it is no longer written back, and after a Git branch switch the old branch's text can't overwrite the new one.
- Deleting a file saves what you typed since the last save first, so Undo brings back the latest version.
- A main file with a dot in its name (`paper.v2.tex`) shows its PDF.
- Deleted files leave the project's trash after a week, as the delete dialog says.
- Replace all no longer replaces at stale positions after the text changed since the search.
- Undo in the file tree waits for saves, so undoing a new file or a rename leaves no copy behind.
- Cut with a selection and an empty cursor no longer deletes a character the clipboard never got.
- Review comments move with a renamed or moved file.
- Files that aren't UTF-8 (Latin-1 or Windows-1252) open, are saved back in Windows-1252, and are exported to arXiv unchanged.
- An edit to a file outside the project that the document reads (`\input{../common}`, a `.sty` in TEXMFHOME, `~/library.bib`) counts as a change, and the fast rebuild reruns biber or BibTeX for a changed outside `.bib`.
- Warnings point at the right file when its name contains spaces.
- Session restore finishes when a tab's file can't be read or all tabs are images and PDFs.
- F12 says why when texlab can't answer yet; renaming a label says when History can't undo it.
- A cursor between the two characters of a Windows line break no longer crashes word moves or Enter, and a completion from before an edit is no longer applied at old positions.
- A grammar check that answers after the text got shorter no longer crashes the app.
- Saving a project as a template copies the files of linked folders.
- `lemmata watch` keeps watching after a failed build.
- `lemmata build` with nothing changed says the PDF is up to date instead of "no PDF written".
- Opening the last project at start no longer says "TeX isn't installed yet" while TeX is still being found.
- PDF pages sometimes stayed blank after switching documents quickly.
- On Windows, moving a project to the trash right after closing it no longer fails because its language server or a background preamble build was still running in the folder.
- On Windows, the outline of a restricted project follows `\input` files in subfolders.
- Security: project files that are crafted to harm, such as deeply nested or looping bibliographies, absurdly sized PDF pages and images, oversized SyncTeX files, links to endless files or named pipes, and unusual file names, can no longer crash the app, fill memory, hang it or reach outside the project; file saves can't be redirected by links planted in a project, and in a restricted project no write follows a link out of it; `lemmata://open` links refuse network paths; and the updater only installs a build signed after the running version.

## 3.1.1 (2026-11-08)

A bugfix release.

### Fixed
- Accept a completion by clicking it: the list no longer closes before the click lands.
- Export a just-built PDF without being told it is out of date: an autosave just before Ctrl+S builds no longer counts as an unbuilt edit. Freshness now compares file contents with what the last good build read, so a Ctrl+S with nothing changed also reuses that PDF.
- Choose "Build and export" or "Export older PDF" in one notice when the PDF really is out of date.

## 3.1.0 (2026-11-04)

A reliability, performance, and preview release.

### Added
- Navigate build problems across files with F8 and Shift+F8: stable file/line ordering, wraparound, destination focus, and an accessible “Problem N of M” status.
- Preview SVG figures in viewer tabs and hover cards with bundled fonts, transparency, embedded PNG support, offline rendering, and hard input/pixel limits.
- Download smaller ARM64 or Intel macOS DMGs alongside the existing universal alternative; Homebrew selects the correct architecture automatically.

### Faster
- Virtualize PDF page and thumbnail traversal, with unchanged-frame medians falling from 0.384 ms to 0.103 ms for pages and 4.779 ms to 0.130 ms for thumbnails.
- Cache accessibility snapshots, PDF search text, thumbnail geometry, and texture budgets to reduce repeated work and memory use.
- Reuse one source snapshot for outline, labels, and bibliography discovery.
- Align direct skrifa with hayro at 0.49, removing the duplicate 0.46 stack and shrinking the stripped binary and package.

### Fixed
- Preserve edits across project opens, fresh exports, stale responses, save retries, external conflicts, and failed writes.
- Make Add package and template operations transactional; preserve backups after install-and-restore double failures.
- Keep PDF/SyncTeX errors visible, repair toolbar and status controls, stop CLI watch output loops, and complete migration only after a successful scan.
- Harden project and preview lifecycle: stale preflights/export dialogs cannot affect newer projects, rollback preserves external destinations, and legacy read failures do not write empty defaults.
- Block external SVG resources and reject compressed SVG before unbounded decompression.

### Notes
- AppImage xz, editor offset caching, and latest-only automatic build queueing were evaluated and rejected because they did not meet their performance gates.
- MSI compression and Apple/Windows signing require upstream support and organizational credentials; this release retains existing updater minisign behavior.

### Verification
- 646 tests pass; clippy passes with warnings denied. Native macOS/Windows installation and hardware-specific validation remain to be checked separately.

## 3.0.1-rc.6 (2026-11-03)

## 3.0.1-rc.5 (2026-11-03)

### Added
- Improve PDF and compile workflows

## 3.0.1-rc.4 (2026-11-03)

## 3.0.1-rc.3 (2026-11-03)

### Fixed
- Render every active PDF document

## 3.0.1-rc.2 (2026-11-03)

## 3.0.1-rc.1 (2026-11-03)

### Fixed
- Harden project work and desktop performance

## 3.0.0 (2026-10-23)

Lemmata 3 is the same editor rebuilt as one native program, without a web view. Your settings, recent projects, library folders and where you were in each project carry over from 2.x.

### Changed
- Lemmata is a native app (egui on wgpu): the download is about a third smaller, and texlab downloads on first use instead of shipping with every copy.
- Lemmata checks for and installs updates itself, from the same signed manifest. On Linux the AppImage updates itself; .deb and .rpm installs update through the package manager. On a Mac an update downloads only that Mac's architecture.
- It runs on computers without Vulkan or DirectX 12 (virtual machines, older graphics) through OpenGL.

### Added
- Problems show as you type: an unclosed brace, a reference to a missing label or a citation key that isn't in your bibliography is marked before you build.
- Your own keyboard shortcuts: in Keyboard shortcuts (F1), click a shortcut's keys and press new ones.
- F7 and F9 step through TODOs and review comments; Ctrl+Shift+I reindents.
- Preferences for line numbers, Reduce motion, and how soon after typing a save happens.
- Touchpad scrolling coasts after you lift your fingers, and a pinch over the PDF zooms the pages (on Linux under X11, Ctrl and scroll does).

### Fixed
- A downloaded project can't run programs or delete files outside itself: not through its git settings, its main file's name, its build folder or a zip, nor through its latexmkrc until you trust it.
- Unsaved edits survive a file deleted by another program, switching projects and a crash during a save.
- A PDF is rebuilt when a file was deleted or synced in with an old date, and biber runs again after a .bib edit made during a build.
- PDFs made with MiKTeX's bitmap fonts can be searched, and their text selected.
- On Windows, reviewing changes since a snapshot no longer marks every line of a file with Windows line endings, and the library shows every project's thumbnail.

### Faster
- Typing in a 20,000-line file takes milliseconds, and resizing the window stays quick.
- Pages after a rebuild draw side by side, and dark pages draw faster.
- Lemmata starts sooner on Windows, and dictionaries and templates download compressed.

### Removed
- The Vim keymap. A saved Vim setting is ignored.

## 3.0.0-rc.4 (2026-10-21)

### Faster
- A running build takes less CPU to show its progress.
- Undo, typing and resizing the window stay quick in very long files.
- The file tree and the bibliography stay quick in projects with thousands of files or entries.

### Smaller
- Lemmata holds less memory over a long session: maths previews, images in hover cards and the PDF's SyncTeX index are kept within bounds.
- The program is about 350 KB smaller.

## 3.0.0-rc.3 (2026-10-21)

### Fixed
- An open project no longer wakes the app every second on Linux.

### Faster
- Lemmata starts sooner on Windows, and the start screen no longer waits for project thumbnails.
- Dark PDF pages draw faster, and the page in view is drawn before the ones around it.
- Dictionaries and templates download compressed: 36 MB becomes 14 MB for Turkish.

### Smaller
- The .deb is 28% smaller.
- The macOS disk image is smaller, and an update on a Mac downloads only that Mac's architecture, about half the size.

## 3.0.0-rc.2 (2026-10-21)

### Fixed
- Touchpad scrolling coasts and pinch zooms the PDF on Wayland, the editor toolbar stays clear of the PDF, labels and the folder header behave

## 3.0.0-rc.1 (2026-10-21)

Lemmata 3 is the same editor rebuilt as one native program, without a web view. This release candidate is for trying it before 3.0.0; the updater offers it to nobody.

### Changed
- Lemmata is a native app (egui on wgpu): the download is about a third smaller, and texlab downloads on first use instead of shipping with every copy.
- Settings, recent projects, library folders and where you were in each project carry over from 2.x.
- A touchpad pinch over the PDF zooms the pages on every system, and no longer the whole window on Linux.
- Lemmata checks for and installs updates itself, from the same signed manifest. On Linux only the AppImage updates itself; .deb and .rpm installs update through the package manager.

### Removed
- The Vim keymap. A saved Vim setting is ignored.

### Fixed
- A downloaded project can't run programs through its latexmkrc until you trust it, and damaged files can't crash the app.
- Edits survive project switches, reloads and failed saves, and restoring, deleting and moving files behave under real use.

## 2.1.3 (2026-10-20)

### Fixed
- On Windows, saving while a build reads the file no longer fails with "Access is denied"

## 2.1.2 (2026-10-19)

### Fixed
- The window no longer slides up out of view; the editor's tooltip layer made the page twice as tall

## 2.1.1 (2026-10-19)

### Fixed
- Project settings save again when the build timeout is the default
- Spelling, error and grammar underlines show again in the Linux AppImage

### Documentation
- A README that describes Lemmata 2.1

## 2.1.0 (2026-10-16)

### Added
- Long lines wrap under their own indentation, and faint guides show how environments nest
- Indentation follows environments as you type: Enter inside one indents a level, and a typed `\end{…}` lines up with its `\begin`
- Reindent lines (main menu, command palette or Ctrl+Alt+\) cleans up the indentation of the selection, or of the whole file
- The start screen shows your folders first, then the projects in none: drag a project onto a folder, or use Move to folder… in its menu

## 2.0.3 (2026-10-16)

### Fixed
- On Linux, a touchpad pinch zooms the PDF instead of magnifying the whole window

## 2.0.2 (2026-10-16)

### Fixed
- Linux AppImage: git push and pull also work after updating from inside the app (2.0.1 only fixed a fresh start)
- The maths preview is no longer cut off by the PDF next to the editor
- A zoomed-in PDF scrolls to its left edge too
- Autocomplete offers the commands of loaded packages, like \Needspace (none of the language server's commands were shown before)
- Completion and go-to-definition work when texlab takes more than 5 seconds to start (they were off for the session, with errors)
- Windows: a closed project can be deleted or saved as a template right away; texlab kept running in its folder until the next project opened
- No internal error when switching to a file without autocomplete (like a .bib file) right after typing

## 2.0.1 (2026-10-15)

### Fixed
- Linux AppImage: git push, pull and clone over HTTPS work again. Programs Lemmata starts (git, latexmk, texlab, the terminal, the PDF viewer, the browser) now use the system's libraries instead of the AppImage's

## 2.0.0 (2026-10-15)

### Added
- Git, built in: commit, pull, push and switch branches from the Git panel, and clone a project from GitHub, GitLab or Overleaf
- Review changes against a snapshot and keep or undo each one, or get a PDF with the changes marked (latexdiff)
- Tectonic as an optional engine, downloaded on demand: compile without installing TeX, on Linux, macOS and Windows
- 30 templates from the Lemmata template collection (papers, theses, posters, slides, exams, letters, and journal and conference classes), with the six basic ones built in; New project starts with six kinds of document
- Save any project as a template from its menu, and optionally move the project to the trash
- 14 more spell-check languages, downloaded on demand, and an offer to download one when a file asks for it
- Open .tex files and project folders from the system, and lemmata:// links that open, clone or start a project
- Export for arXiv as one .tex file
- The command-line tool on every release on its own, with lint, wordcount, bib, outline and export (--zip, --arxiv)
- A short What's new window after an update
- \be offers \begin on its own, then the list of environments
- Git and Cite buttons, a grouped main menu, side panels that always show, a ⋯ menu in a narrow PDF toolbar, and a clickable word count, compiler and language in the status bar
- Recently deleted restores deleted files, also after a restart; Project settings lists the dictionary's words and ignored grammar rules so they can be removed
- Hover cards for an unknown citation or label offer a search

### Fixed
- Only one cursor after a snippet that typed in two places, such as \begin{…}…\end{…}
- A build after a stopped or failed one always runs, so the PDF and the jump to the source stay current
- Opening a project trusts its PDF only if nothing changed after its build began
- A very large image after another one is no longer blank in the PDF
- Images in the project open instead of loading forever
- Inserted figures, tables and lists keep the cursor's indentation
- Git asks for a name and email instead of guessing them
- Ctrl+Alt+M adds a review comment, and Ctrl+/ only comments lines
- A missing biber is explained on Windows too, and the jump between PDF and source explains a missing synctex file
- Offers to act stay on screen until answered; deleting the open project works on Windows

## 1.5.2 (2026-10-15)

### Fixed
- An edit saved during a build was left out of the next one
## 1.5.1 (2026-10-15)

### Fixed
- Editor styles were blocked; PDFs failed on older WebView2
- Reading a file no longer counts as a change
- Jump from the PDF to a file in a subfolder
## 1.5.0 (2026-10-15)

### Added
- Search for references online and manage the bibliography
- Grammar checking with LanguageTool (opt-in)
- Hover cards for references, citations and figures
- TODO list and Format document
- Page thumbnails, two-page view and open in another PDF viewer
- Review comments anchored in the text
- Wire up the 1.5 writing features
- Plain-language explanations for 31 more TeX errors
- % !TeX root and % !TeX program magic comments

### Fixed
- Grammar settings apply at once; scenarios for hover cards and grammar

### Faster
- Precompile the preamble for warm rebuilds (40–60% faster)

### Documentation
- Guide for 1.5
## 1.4.0 (2026-10-15)

### Faster
- Read SyncTeX data in process
- Faster start and rebuilds
- Lighter PDF viewer, loaded when needed
- Incremental spell checking
- No git outside repositories; thumbnails as they come into view
- Open projects and complete without waiting
## 1.3.1 (2026-10-15)

### Fixed
- Stopping a build only signals the build's own processes
## 1.3.0 (2026-10-15)

### Added
- History is on for every project; restores keep unsaved edits
- Open file and tab menus from the keyboard
- Undo folder delete, sort by name, visible controls on the start screen
- Searchable shortcut sheet, F1, mouse actions and a Go to PDF button
- Work without TeX, clearer build state, start a folder with no main file

### Fixed
- Save before closing, run commands off the UI thread, stricter paths
- Never overwrite a change another program made to an open file
- No edits lost when tabs close, and failures say so
- Builds with the main file in a subfolder, stuck builds stop, safer clean
- ArXiv export keeps % in verbatim, \verb and URLs
- Renames follow the config, multi-file edits are all or nothing
- Lemmata.toml keeps its comments; clear errors for a missing main file
- Find TinyTeX and MacPorts; no Xcode tools prompt on macOS
- Presenting survives a rebuild and a quick Esc
- Readable contrast and proper roles for menus and the palette
- Stale builds don't run, shell escape needs approval, settings are checked
- No console window for SyncTeX on Windows; \verb isn't prose

### Faster
- Load dialogs, KaTeX and Vim when first needed

### Documentation
- Guide for 1.3
## 1.2.3 (2026-10-14)

### Added
- One menu per project on the start screen, with Delete project

### Fixed
- File tree menu actions did nothing
- Table templates put the caption below the table
## 1.2.2 (2026-10-14)

### Fixed
- The build without latexmk skips what has not changed
## 1.2.1 (2026-10-14)

### Fixed
- Build without latexmk when it cannot start; start without waiting for TeX detection
- Identify TeX from its install path instead of launching it
## 1.2.0 (2026-10-14)

### Added
- Presenter view with speaker notes

### Fixed
- Presenting no longer uses the browser's Fullscreen API
## 1.1.4 (2026-10-14)

### Fixed
- Recognise MiKTeX's update prompt in any language
## 1.1.3 (2026-10-14)

### Added
- Environment completion fills in tables and offers every \begin block
- Folders on the start screen

### Fixed
- Tables ask for booktabs, and the label goes below the table
## 1.1.2 (2026-10-14)

### Added
- New tables come prefilled, with Tab stepping through the cells

### Fixed
- A build folder can't point outside the project; one build at a time
- Editor, notices and docs from the review
## 1.1.1 (2026-10-14)

### Added
- Choose the indentation width, 4 spaces by default

### Fixed
- The PDF comes back after switching to Editor only and back
## 1.1.0 (2026-10-14)

### Added
- File manager, project navigation and build targets

### Fixed
- Explain builds that stop before TeX starts, and MiKTeX without Perl
## 1.0.0 (2026-10-13)

### Added
- Editor, live PDF preview, SyncTeX and TeX setup (M0)
- Install commands for missing packages
- Completion, hover and go to definition via texlab, plus an outline
- Project library, templates, Overleaf import and project settings
- Project history with snapshots, diffs and restore
- Spell check and word count
- Preferences, auto-update, Vim keys and dark PDF pages
- Writing aids: citation picker, references by DOI, figures, tables, math preview
- Project tools and comfort features
- Zotero citations through Better BibTeX
- Report a problem, user guide and end-to-end tests
- Overleaf-style redesign and first-run welcome
- Environment pairing, project-aware completion, folding, shortcuts
- Formatting toolbar, insert figure/table/symbol dialogs, word count, shortcut sheet
- Lazy rendering, text selection, search, links, outline, presentation mode
- Draft mode, stop on first error, timeout, clear cache; package fixes and .blg diagnostics
- File tree drag-to-move, viewer tabs, tab strip, whole-project restore, snapshot compare
- Notification history, completion status, lemmata watch
- Draft-mode indicator, focusable PDF pane; handoff update
- Homework template; fix the PDF-click e2e point

### Fixed
- Builds with \include'd chapters in subfolders
- Fetch-texlab.sh works with macOS's bash 3.2
- Provide per-architecture texlab for universal macOS builds
- Sign macOS builds ad hoc until a Developer ID exists
- Import Overleaf bulk downloads
- Wait for the completion list; click the PDF by event
- Say so when a PDF click can't be resolved to source; e2e reports why
- Autosave no longer looks like an outside change; deleted folders close quietly

### Documentation
- Plan, website handoff and pitch
- 1.0 guide and readme; new fixtures and e2e cases
