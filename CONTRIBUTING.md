# Contributing to Lemmata

Thanks for helping. Bug reports, fixes for install instructions and code are all welcome.

## Getting started

See [README.md](README.md#building-from-source) for the toolchain. Then:

```bash
cargo run -p lemmata-app
```

Before opening a pull request, run what CI runs:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build -p lemmata-cli && scripts/check-fixtures.sh target/debug/lemmata
```

## Where things live

[docs/architecture.md](docs/architecture.md) explains the architecture. In short: Rust crates under `crates/` do the work (TeX, logs, SyncTeX, history, spelling, bibliography, the optional AI assistant), `crates/lemmata-shell` ties them together for the app, and `apps/lemmata` is the interface, drawn with egui on wgpu.

## Dependency opt-levels

`[profile.release.package."*"]` builds every dependency for size (`opt-level = "s"`). A dependency that runs on a hot path (every frame, keystroke or PDF render) needs its own `opt-level = 3` entry in the root `Cargo.toml`, or it silently gets the size setting: check the list there when you add one.

## Unsafe code and atomic writes

Every `unsafe` block, `unsafe impl` and `unsafe extern` block carries a `// SAFETY:` comment saying why its preconditions hold; clippy denies a block without one (`undocumented_unsafe_blocks`). Write files with `lemmata_env::fs::write_atomic` (or `stage` / `copy_atomic`), never with a copy of it: it keeps a symlinked file a symlink, refuses a planted temp-file link, and syncs before the rename.

## Release symbols

The release profile keeps line tables and does not strip (`Cargo.toml`). `scripts/package-app.sh` calls `scripts/split-debuginfo.sh`, which moves them out of the app into a `.debug` (Linux) or `.dSYM` (macOS) file, or checks the `.pdb` (Windows), so the installers stay stripped and `scripts/upload-symbols.sh` can send the symbols to lemmata-relay. A plain `cargo build --release` is therefore bigger than what ships.

## Size and speed budgets

CI measures the command-line tool's size and cold start on every push, the app's stripped size on `main` and at every release tag, and the wall time of the timed tests (`scripts/perf_report.py`, numbers in each run's summary). A size more than 15% over its baseline in `scripts/perf-budget.json` fails the job; timings only warn. If a change makes a binary grow for good, raise its baseline in the same pull request and say why; when one shrinks, lower it, or the slack hides the next growth.

## Coverage floors

CI's `coverage` job fails when line coverage of lemmata-tex's build logic, lemmata-git, lemmata-env (and its `platform.rs` alone) or lemmata-relay drops under the floor in `scripts/coverage_floor.py`. New code there comes with tests.

## Easy first contributions

- **Install commands** for your distro in [data/install.toml](data/install.toml) and [data/distro-packages.toml](data/distro-packages.toml). No Rust needed.
- **Error explanations**: add a plain-language hint for a TeX error in `classify_error` in [crates/lemmata-log/src/lib.rs](crates/lemmata-log/src/lib.rs), with a real log excerpt under `tests/fixtures/logs/` and a test.
- **Templates** in [templates/](templates/). Each needs a `template.toml` and must compile with the recommended TeX Live set.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org/) (`feat:`, `fix:`, `docs:` …). The changelog is generated from them.

## Licence

By contributing you agree that your work is released under the [GPL-3.0](LICENSE).
