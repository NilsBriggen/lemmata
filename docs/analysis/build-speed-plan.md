# Build speed plan

Goal: shorter edit-to-PDF time. Rewriting the TeX engine is out (macro expansion, fonts and reruns dominate, not the engine loop). The full bundled plan, including app-level work, is in `app-optimization-plan.md` and the approved plan file; this page holds the build-speed measurements.

## Already in place

- Precompiled preamble `.fmt`, pdflatex and pdflatex draft only (`crates/lemmata-tex/src/format.rs`; XeLaTeX/LuaLaTeX, shell escape, MiKTeX and `\includeonly` are refused).
- Up-to-date check that skips the build entirely (`up_to_date_hashed`, `build.rs`).
- Fast (draft) mode, manual chapter filter (`\includeonly`), 800 ms auto-compile debounce with cancel-on-edit.
- makeindex/biber stamps so unchanged bibliographies are not rerun; `MAX_PASSES = 5`.
- Since Bundle 1: every `Outcome` carries a `Profile` (each tool's wall time, and whether the preamble was precompiled or why not). Shown on hover over "Compiled N s" and printed by `lemmata build`. `lemmata build --warm` waits for the background format so warm builds can be measured from the CLI.

## Measured (Bundle 1)

`scripts/bench-corpus.sh 3` on this machine (24 cores, TeX Live, pdflatex), median of 3 runs, build time as Lemmata reports it. Corpus: generated thesis, 169 pages, 12 chapters, TikZ figure per chapter, a pgfplots data chapter, biblatex/biber, listings appendix, hyperref. Same text in three layouts.

| Layout | Clean | No-op | One-sentence edit | Edit adding a section + label |
| --- | --- | --- | --- | --- |
| `\include` chapters | 5659 ms (latexmk) | 5 ms | 986 ms (1 pass, precompiled) | 1918 ms (2 passes) |
| `\input` chapters | 5482 ms | 5 ms | 930 ms | 1864 ms |
| single file | 5455 ms | 6 ms | 935 ms | 1866 ms |

Focus-build probe on the `\include` layout (lemmata.toml `include_only = ["chapters/ch05"]`, edit in chapter 5, 3 runs):

| Build | Time | Preamble |
| --- | --- | --- |
| Full warm edit | 937-962 ms | precompiled |
| One chapter only | 534-542 ms | read again (chapter filter refuses the format) |

What this says:
- A warm edit costs about 0.95 s for 169 pages, whatever the layout. The precompiled preamble is already doing most of the work.
- Auto focus build (Bundle 2 item 1) measured **~43% faster** (0.94 s to 0.54 s) even though it loses the format. A focus build that keeps the format (item 2 spike) should land well below that, since the preamble (TikZ, pgfplots, biblatex, hyperref) is most of the remaining 0.54 s. Not measured yet.
- Early first-pass PDF (Bundle 2 item 3): edits that trigger a rerun take 2 passes (1.9 s); showing pass 1 would put a PDF on screen at ~0.95 s, **~50% faster to first view** for those edits, nothing for plain edits.
- Clean builds (5.5 s, mostly latexmk + biber) happen once per session or after a preamble change; not the edit loop.
- The assistant's `build_project` no longer forces a cold build: a repeat check with no change now costs ~5 ms instead of a full latexmk run (5.5 s on the corpus).
- LuaLaTeX/XeLaTeX font caches already persist: builds keep `HOME`/`TEXMFVAR` (only AppImage variables are stripped), cache at `~/.texlive/texmf-var/luatex-cache`. Nothing to do.
- The `.ist` fingerprint item was dropped: the direct build runs plain `makeindex <stem>.idx` (no project style file) and the system `nomencl.ist`, so there is nothing project-side to fingerprint.

## Bundle 2 (done, uncommitted on `beta`)

1. **Auto focus build.** Autosave-triggered builds in an `\include` project build only the chapter in the active editor (`Shell::build_focus`, which sets `include_only` on an in-memory copy; `lemmata.toml` is untouched). Ctrl+S (even with nothing left to save), Recompile, exports and the assistant build everything, and a chapter filter the user set wins. The status reads "Compiled … · one chapter". The up-to-date hash now includes the chapter filter, so a partial build never passes for a full one (exports then offer to build first). Measured: 0.94 s to 0.54 s per edit on the corpus (~43%).
2. **Spike: precompiled preamble on focus builds: dropped.** Any TeX code before the main file (`\includeonly{…}\input{main}`, or `\AtBeginDocument` tricks) aborts a run from the mylatexformat format ("no legal \end found"): it skips the start of the job up to `\begin{document}`. Only changing the dumped format's `\everyjob` could carry a per-build filter; not worth the risk for the remaining gain.
3. **Early first-pass PDF.** When pass 1 shows another pass is needed (rerun markers, a changed contents list, or a changed bibliography), the direct build copies its PDF to `<stem>.early.pdf` and the app shows it at once ("Updating references…"); the final PDF replaces it under the same build number. Measured ceiling on the corpus: first view at ~1.0 s instead of 1.9 s for edits that add labels or sections; nothing changes for plain edits. Only warm direct builds do this (latexmk runs its passes out of sight).

Tests: `a_build_of_some_chapters_is_not_one_of_all`, `a_build_that_reruns_hands_over_its_first_pdf` (real TeX), `only_autosave_builds_of_an_included_chapter_build_it_alone` (app).

## Bundle 3 (gated; done, uncommitted on `beta`)

| Item | Gate | Result |
| --- | --- | --- |
| Auto-compile wait 800 ms to 300 ms (`AUTO_COMPILE_DELAY`) | Passed: in the editor the autosave waits 600 ms after typing, then the build waited 800 ms more, as long as a warm build (0.95 s) | 0.5 s less from last keystroke to build start on every edit. Edits still cancel a running build at once. The watcher's own debounce applies to changes from other programs only, so it never stacked with this. |
| Builds while the document has an error | Passed: measured 4.2 s for the first error build (warm pass fails, then latexmk runs everything) and 3.1 s for each one after (cold, since warm builds needed the last build to succeed) | Warm builds now keep going past errors themselves (they already exclude what only latexmk handles). A failure that started from the precompiled preamble reruns once directly without it instead of through latexmk. A failed build that still wrote a valid PDF leaves `.lemmata-partial`, so the next builds stay direct (without the format). Measured on the corpus: first error build 2.3 s, later ones 1.3 s, the fix 1.3 s, then back to 1.0 s with the format. |
| `.bib` by content | Passed (cheap; biber + a rerun pass is ~1.4 s on the corpus) | Project `.bib` files and the sources the tool's log names are hashed by content up to 32 MiB, so a reference manager rewriting an unchanged file (Better BibTeX does) no longer reruns biber/bibtex. |
| pdfLaTeX hint, slow-build coach | Not built | The timing profile on hover already names the slow step. An engine hint risks false positives (Unicode text and fonts that need LuaLaTeX/XeLaTeX) for few projects. |
| Background work yields to the build | Not built | Can't show contention on this 24-core machine; revisit with a report from a 2-4 core laptop. |
| Let long builds finish instead of cancelling | Not built | Warm builds are now ~1 s (0.5 s focused), so cancel-and-restart costs little. |

Test note: the real-TeX tests in `lemmata-tex` fail now and then when run in parallel (a cold latexmk run printing nothing). Measured 1 in 8 suite runs both at `HEAD` and with these changes, so it predates this work.
