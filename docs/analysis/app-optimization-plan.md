# App optimization plan (non-build)

> Baseline: v4.6.0-beta.3, 2026-12-08. The status notes below (for example Bundle 4 as "uncommitted
> on `beta`") were written earlier: check them against the code before relying on them.

Source: a 40-agent tournament (haiku contestants, six sonnet judges with spot checks, one merge). 66 entries, 14 thrown out as refuted, fabricated or feature-removing, 29 kept. Constraint: no feature cut or degraded. Honest summary: the app is already tuned (thin LTO, `strip = true`, per-crate opt-level, lazy texlab/spell/git, xz-repacked `.deb`), so gains are small.

## Done (Bundle 4, uncommitted on `beta`)

| Item | Change | Effect |
| --- | --- | --- |
| AI thread list at project open | `crates/lemmata-ai/src/sessions.rs`: order by mtime, parse newest-first until 100 valid threads, then sort and keep 50 | Bounded parse cost for heavy AI users (was every `*.json` file). Test with 200+ files. |
| Dark-mode PDF pages | `apps/lemmata/src/pdf/engine.rs`: darken in place, no `to_vec()` copy | One full-page pixmap copy less per dark render. Test: equals light render + darken. |
| File tree rows | `apps/lemmata/src/workspace/tree.rs`: build each row field by field | No subtree clone per row on rebuild. |
| Downloaded dictionaries | `crates/lemmata-spell/src/remote.rs`: store `index.aff.gz`/`index.dic.gz` after the raw-byte SHA-256 check | 66-75% less disk (measured on bundled dictionaries); about 0.1 s more load for the largest (estimate). Plain installs still load. |
| Update download buffer | `crates/lemmata-shell/src/update.rs`: pre-size from Content-Length, capped at `MAX_DOWNLOAD` | Fewer reallocations, transient only. |

## Not done

- AppImage xz repack: the AppImage is built by cargo-packager with an unpinned appimagetool, and no built AppImage or `unsquashfs` was available, so the current compressor is unconfirmed. Check a release AppImage with `unsquashfs -s`; repack only if it is gzip (estimated 8-22% smaller Linux download).
- Strip check: release builds are stripped (same-settings test crate; CI uses `cargo build --release`). The local binary with symbols was built unstripped on purpose for size analysis. Confirm once on a shipped artifact.

## Leaderboard (verified points)

File tree, command palette, project search and AI panel lenses tied at 6; packaging 5; optional downloads and PDF pane 4. Five lenses scored 0 (GPU/window init, repaint policy, popups, idle CPU, disk I/O, Windows/macOS), because the judges found the claims wrong or already handled. Nobody was disqualified.

## Skipped (below 1% or not user-visible)

Recompressing embedded fonts, icon or `pkgmap` (installers already compress the binary); duplicate dependency versions (no lever in this repo); palette, editor-line and search-column micro-allocations; settings double validation; sessions.json caching; deferring recents loads; theme-switch formula caching. Optional if large-project users complain: virtualized file-tree rows, narrowed file watching, parallel project search.
