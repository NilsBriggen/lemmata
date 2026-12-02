# Website update for Lemmata 4.4 and 4.5: handoff for the server agent

**For:** the agent that maintains `https://lemmata.briggen.dev` on the server.
**Goal:** bring the site's text in line with Lemmata 4.5.0 (released 2 December 2026). The release data, download page and changelog already update themselves from GitHub Releases; this is about the homepage copy and images.
**Read first:** [website-handoff.md](website-handoff.md), the standing contract (pages, asset names, updater redirects, brand, tone). This file is the one-off list of changes on top of it. The source of truth for every feature claim is [guide.md](guide.md) at commit `main` after this handoff lands.

When you're done, delete nothing in this repository; report back what you changed on the site.

## What changed since the site was last written

| Version | What users get | Guide section |
|---|---|---|
| 4.4.0 | **Cite sources without a DOI:** *Manual entry…* in the citation picker opens *Add a source* (website, software or repository, report, book, article, thesis, dataset). A pasted link fills in what it can; for GitHub: owner, repository, folder, commit or branch. CITATION.cff or a page title is read only on a click. The entry fits biblatex or BibTeX and is cited at the cursor. | Citations and references |
| 4.4.0 | **The first citation sets up the bibliography:** creates `refs.bib` and adds biblatex + `\addbibresource` + `\printbibliography` (or `\bibliographystyle` + `\bibliography`), plus `csquotes`/`url` where needed. The dialog lists what it adds first. | Citations and references |
| 4.4.0 | **Calmer maths preview:** in long `align`/`gather` blocks it shows only the current row, at that line; Esc hides it; it can be turned off. | The editor → Maths |
| 4.5.0 | **Optional AI assistant, off by default:** Anthropic, OpenAI, Gemini APIs; local models (Ollama, LM Studio, vLLM, OpenRouter); or coding assistants already installed (Claude Code, Gemini CLI, Codex, OpenCode) with no API key. Ask mode only reads; Agent mode edits with per-change Keep / Reject, checkpoints, and approval before risky actions. Restricted projects stay read-only. `[ai] disabled = true` in `lemmata.toml` turns it off for a project. `lemmata mcp` connects terminal agents to the open window. | The AI assistant (optional) |

## Homepage changes (`/`)

Keep the existing structure, tone and brand. Each item says where, what is wrong now, and suggested copy. Edit the copy freely as long as every claim stays inside the guide.

1. **"Offline" badge under the hero buttons** and the **"OFFLINE FIRST" paragraph.**
   - **Wrong now:** the list of times Lemmata goes online is incomplete: it lacks Crossref search, the update check, a grammar server, and the AI provider.
   - **Change the badge** to "Local first" (or keep "Offline" only if it links to the paragraph below).
   - **Suggested paragraph:** "Your files stay yours. Projects are ordinary folders on your disk, and documents compile on your machine. Lemmata goes online only when you ask it to: to look up a reference, fetch a template, dictionary or Tectonic, check for updates, sync with a Git remote, or, if you turn it on, talk to the AI provider you choose. A local model keeps even that on your computer."

2. **Card "03 · Citations".**
   - **Wrong now:** it lists only DOI, arXiv and Zotero.
   - **Suggested title:** "Cite anything, even without a DOI".
   - **Suggested body:** "Search your .bib files, paste a DOI, arXiv ID or BibTeX entry, cite from Zotero, or add a website, GitHub repository, dataset or report from a form that a pasted link fills in. Your first citation sets up the bibliography for you."
   - **Example strip:** `github.com/owner/repo  →  @software{owner2026repo}`, or keep the arXiv one.

3. **New section for 4.5, the optional AI assistant.** Place it after "THE EDITOR" or replace one of the two "NEW IN 4.0" blocks (item 4).
   - **Suggested eyebrow:** "NEW IN 4.5 · OPTIONAL".
   - **Suggested title:** "An AI assistant, if you want one".
   - **Suggested body:** "Off until you turn it on. Use the Anthropic, OpenAI or Gemini API, a local model through Ollama or LM Studio, or the coding assistant you already pay for (Claude Code, Gemini CLI, Codex, OpenCode) with no extra key. Ask it about your project, or let it fix a build error, edit a section or add a citation: every change can be kept or rejected one by one, and deleting files, changing build settings or committing always asks first. Restricted projects stay read-only, and a project can switch it off for all co-authors."
   - **Image:** `docs/website-assets/ai-panel.png` (the AI sidebar next to the editor). Crop to the left half if it reads better. `ai-prefs-collapsed.png` shows the settings, if you want a second image.
   - **Must say "optional" or "off by default" in the heading or first sentence.** Do not call it a core feature, and do not claim specific model names beyond the providers listed.

4. **The two "NEW IN 4.0" eyebrows** ("GUIDED SETUP" and "Redesigned, faster, and lighter").
   - **Wrong now:** those are now three releases old.
   - **Fix:** drop "NEW IN 4.0" from the eyebrows, so they read "GUIDED SETUP" and "DESIGN & PERFORMANCE". The content stays correct.

5. **Command-line sentence** ("lemmata build, watch, lint, wordcount, bib, outline, export and doctor").
   - **Fix:** add `mcp`: "… export, doctor, and mcp to connect terminal AI agents to the open window."

6. **"THE EDITOR" list.**
   - **Optional addition:** "A rendered maths preview above the cursor that follows you row by row through long align blocks."

7. **Hero screenshot.** No change needed. The current workspace look matches 4.5.

## Images

New images are in `docs/website-assets/` in this repository (main branch). They are rendered by the app's own tests at 1400×900, light theme:

| File | Shows |
|---|---|
| `ai-panel.png` | The AI sidebar (left), editor and PDF; Ask / Agent switch and provider picker at the bottom |
| `ai-prefs-collapsed.png`, `ai-prefs-expanded.png` | Settings → AI: enable switch, local harnesses found, provider profiles |
| `add-a-source.png` | *Add a source* filled in from a GitHub link, with the entry preview and the bibliography setup line |

- **Optimisation:** convert to WebP or AVIF as the site does for its other images, and give each a short alt text.
- **Dark versions:** there are none. Use the light images in both themes inside a framed card, as the site does elsewhere, or skip a dark variant.

## Pages that need no change

- **`/download`, `/changelog`:** generated from GitHub Releases. 4.5.0 is already listed. The asset names are unchanged from the contract.
- **`/tex`:** generated from `data/install.toml`, which is unchanged.
- **Updater redirects:** `/update/latest.json` and `/update/beta.json` must keep returning `302` as in the contract. Please confirm they still do.

## Checks before you publish

- [ ] Every new sentence matches [guide.md](guide.md). Nothing claims Lemmata never goes online.
- [ ] The AI section says "optional" or "off by default" up front.
- [ ] Light and dark themes both look right, and the page works at phone width.
- [ ] The CSP still blocks third-party scripts. No analytics have been added.
- [ ] `curl -sI https://lemmata.briggen.dev/update/latest.json` returns `302` to the GitHub `latest.json`.
