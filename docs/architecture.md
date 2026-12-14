# Lemmata architecture

Lemmata is a native Rust desktop LaTeX editor built with **egui** on **wgpu** (`eframe`). There is no embedded browser or JavaScript runtime. All domain logic lives in UI-independent Rust crates under `crates/`, shared between the desktop app (`apps/lemmata`) and the command-line tool (`crates/lemmata-cli`).

## Workspace layout

```
apps/
  lemmata/              Native desktop app (egui + wgpu, binary `lemmata-app`)
    src/
      app.rs            Root application state, layout, window & event wiring
      theme.rs          Light/dark palette tokens, typography & spacing metrics
      editor/           Custom ropey-backed code editor, LaTeX highlighter,
                        line-layout cache, folding, completion, hover, spell,
                        grammar, comments, inline RaTeX math preview
      pdf/              hayro PDF renderer, text layer, links, outline,
                        thumbnails, SyncTeX mapping, full-screen presenter
      workspace/        Activity rail, file tree, outline, search, problems,
                        git, history, comments, TODOs, command palette, modals,
                        citation picker and Add a source (bib.rs), the AI
                        sidebar, hunk review and approvals (ai.rs). The big
                        modules are directories: chrome/ (rail, toolbar, files,
                        outline, tabs, edit bar, status bar, menus), panels/
                        (comments, to-dos, git); dock.rs holds the panel dock and
                        width model, quick_diff.rs the latexdiff picker.
      screens/          Library start screen, New project gallery, dialogs,
                        Settings (prefs/: one file per section), 4-step welcome setup (welcome.rs),
                        TeX setup (onboarding.rs), What's new, updates
      writing/          Maths preview parsing and rendering, images, tables
      store.rs          Settings, recent projects, trust decisions, sessions
    tests/snapshots/    Headless wgpu kittest UI snapshots

crates/
  lemmata-shell/        UI-independent app backend: projects, files, trash/undo,
                        build orchestration, texlab LSP client, online
                        templates, updater, argv & `lemmata://` URL handling
  lemmata-tex/          TeX Live / MiKTeX / Tectonic detection and build runner
  lemmata-log/          TeX / BibTeX / biber log parser and plain-language hints
  lemmata-synctex/      Streaming `.synctex.gz` / `.synctex` forward & inverse search
  lemmata-project/      `lemmata.toml`, main-file detection, outline, labels,
                        prose extraction, word counts, ZIP/arXiv export
  lemmata-history/      Project snapshots on a private Git ref, diff & restore
  lemmata-git/          Git status, staging, commit, pull, push, branches, clone
  lemmata-spell/        Hunspell spell checking (gzip-compressed bundled dicts)
  lemmata-grammar/      Optional LanguageTool HTTP client
  lemmata-bib/          `.bib` parser, duplicate detection, DOI/arXiv/Crossref
                        lookup, manual entries (CITATION.cff, page titles),
                        first-citation setup, Zotero Better BibTeX bridge
  lemmata-ai/           Optional AI assistant: direct API providers, Claude Code
                        and ACP harnesses, tool policy and approvals, sessions,
                        keychain secrets, authenticated loopback MCP server
  lemmata-relay/        Optional lemmata-relay client: end-to-end encrypted Share
                        for review (AES-256-GCM, key only in the link fragment)
                        and opt-in crash reports (docs/relay-protocol.md)
  lemmata-pkgmap/       Maps missing LaTeX files to TeX Live & distro packages
  lemmata-preflight/    Submission profiles (arxiv, ieee, acm, thesis, generic) and the
                        pre-flight checks: refs, cites, overfull boxes, unused files,
                        TODOs, page/word bounds, arXiv hygiene; one PreflightReport
                        for the CLI and the app
  lemmata-env/          Restores host library paths when launching tools from AppImage
  lemmata-cli/          Standalone `lemmata` CLI for scripts and CI, and the
                        `lemmata mcp` stdio bridge to a running window

data/
  dictionaries/         Gzip-compressed bundled Hunspell dictionaries (en, en-GB, de, fr)
  install.toml          Per-OS TeX install commands (shared with the website)
  distro-packages.toml  Distro package names for missing TeX packages

templates/              Six built-in starter templates (article, thesis, slides, cv, letter, homework)
scripts/                Release, packaging, and fixture-check scripts
```

## Key subsystems

### Editor (`apps/lemmata/src/editor/`)
- Backed by `ropey` with a per-line `LineLayout` cache (keyed by line text, font, wrap width, theme, and diagnostics) so large theses stay responsive.
- Hand-written LaTeX tokenizer, environment pairing (`\begin`/`\end`), indentation guides, section/environment/comment folding, and live diagnostics.
- **Completion & hover:** built-in LaTeX, label, citation, path, package, and math-symbol completion, augmented by `texlab` (from `PATH` or downloaded on first use with pinned checksums).
- **Inline math preview:** parsed and laid out in pure Rust with `ratex-parser` + `ratex-layout` and painted directly via `epaint` using bundled KaTeX fonts.
- **Spell & grammar checking:** persistent background spellcheck worker using `lemmata-spell` (bundled dictionaries are stored `.gz` and decompressed on load); optional LanguageTool client in `lemmata-grammar`.

### PDF viewer (`apps/lemmata/src/pdf/`)
- Pure-Rust rendering via `hayro` on a worker thread, uploaded as `wgpu` textures at the current zoom and DPI.
- Light-mode pages upload zero-copy directly to `egui::ColorImage`; dark-page mode applies a luminance inversion pass.
- Text selection, search, clickable links, document outline, thumbnails, SyncTeX forward/inverse navigation, and a multi-window Beamer presenter view.

### Rendering & footprint
- Reactive rendering: unfocused windows pause background repaint loops to keep idle CPU at zero.
- `wgpu` backends are OS-gated in `apps/lemmata/Cargo.toml` (Metal on macOS; Vulkan + GLES on Linux; DX12 + Vulkan + GLES on Windows).
- Release builds use ThinLTO, `panic = "unwind"` (so a PDF that crashes the renderer is caught) and line-table debug info; the CLI has its own `release-cli` profile that aborts on panic, optimises for size and is stripped (`Cargo.toml`). The shipped app is stripped too: `scripts/split-debuginfo.sh` moves its symbols into a `.debug` file (Linux), `.dSYM` (macOS) or `.pdb` (Windows), which `scripts/upload-symbols.sh` sends to lemmata-relay for crash symbolication.

### AI assistant (`crates/lemmata-ai`, `apps/lemmata/src/workspace/ai.rs`)
- Off by default (`AiSettings.enabled = false`): no UI, shortcuts, servers or network traffic until enabled. A project can opt out in `lemmata.toml` (`[ai] disabled = true`) or per machine.
- Providers: Anthropic, OpenAI, OpenAI-compatible and Gemini over HTTPS, or local harnesses (Claude Code `stream-json`, ACP) spawned from user-level profiles only. API keys live in the OS keychain.
- Every tool has a policy (`tools.rs`): read-only, auto in Agent mode (live-buffer edits with hunk review, builds, citations), or approval-gated (delete, `lemmata.toml`, Git commits, snapshots, shell). Writes to build-influencing paths (`latexmkrc`, `lemmata.toml`, `.git/**`, agent instruction files) always need approval (`is_sensitive_write_path`).
- Restricted projects force read-only Ask mode with direct APIs only (`effective_mode`).
- The external bridge listens on `127.0.0.1` only, with a random bearer token in a 0600 file that `lemmata mcp` reads.

## Testing and verification

- `cargo test --workspace` runs unit tests across all crates plus headless `wgpu` UI scenarios and snapshot comparisons (`egui_kittest`) in `apps/lemmata`.
- `UPDATE_SNAPSHOTS=1 cargo test -p lemmata-app` regenerates reference PNGs under `apps/lemmata/tests/snapshots/`.
- `scripts/check-fixtures.sh` validates the CLI against `tests/fixtures/`.
- Release packaging is handled by `scripts/package-app.sh` and `.github/workflows/release.yml`, with `scripts/finalize-release.py` renaming artifacts to match the contract in [website-handoff.md](website-handoff.md).
