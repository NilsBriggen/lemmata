# Lemmata user guide

Lemmata is a LaTeX editor that builds your document as you write and shows the PDF next to the source. Projects are ordinary folders. Lemmata goes online only when you ask it to: for references you look up or search for, the template collection, spell-check dictionaries and Tectonic that you download, a grammar server you choose, git remotes, the update check, and the AI assistant if you turn it on and choose an online provider.

## First launch

On first launch, a 4-step **Welcome** setup walks you through checking your TeX installation, choosing a theme (**System**, **Light**, or **Dark**) and editor typography with a live preview, setting auto-save and spell-check defaults, and creating or opening your first project. You can re-open it later from **Show welcome screen** at the bottom of the start screen sidebar.

Lemmata needs a TeX distribution (TeX Live, or MiKTeX on Windows). If it can't find one, it shows the install command for your system. **Open terminal** shows that command in a terminal and waits for you to press Enter; Lemmata never installs anything by itself. Afterwards click **Check again**. If TeX is installed somewhere unusual, choose its `bin` folder. **Continue without compiling** opens Lemmata without TeX: nothing compiles until TeX is found, and Lemmata checks again when you come back to its window. A notice offers **Set up TeX** to return to these steps.

**No TeX and no wish to install it?** On the same screen, **Use Tectonic (no install)** downloads Tectonic, a small LaTeX engine (the button shows the size: about 10 MB on Linux, 22 MB on macOS and Windows). You can also pick **Tectonic** as the *Compiler* in project settings, or put `% !TeX program = tectonic` in the first lines of the main file; the comment counts only when `lemmata.toml` doesn't set a compiler. The first build downloads the packages your document needs, so it needs an internet connection and can take a minute or two (the PDF pane counts the files as they arrive); later builds are fast. On a computer with Tectonic and no TeX distribution, new projects start with Tectonic as their compiler. Tectonic runs BibTeX itself. biblatex with biber often fails because Tectonic bundles an older biblatex, so use BibTeX. Fast (draft) mode has no effect with Tectonic. The PDF of the changes in History needs `latexdiff` and `latexmk`, so it needs TeX Live or MiKTeX.

**Windows with MiKTeX:** MiKTeX does not include Perl, and `latexmk` is a Perl script. Also run `winget install StrawberryPerl.StrawberryPerl` and restart Lemmata. The first build downloads the packages your document needs, which can take a minute. If MiKTeX refuses to run because it hasn't checked for updates (in any language, "major issue"), open MiKTeX Console, choose Updates and check for updates, or run `miktex packages update-package-database`; Lemmata shows this command when it happens. If Windows blocks Perl itself (an application control policy such as Smart App Control, error 4551), latexmk can't start; Lemmata then runs `pdflatex` and `biber` directly, with the same extra passes, and says so in the Problems panel. If a build fails before TeX starts, the Problems panel shows what `latexmk` printed.

## Projects

**Folders and views on the start screen.** The start screen has a sidebar for **All projects**, **Recent**, **Templates**, your folders, and project actions (**Open folder…**, **Clone a repository…**, **Import from Overleaf…**, **Example document**). Switch between card **Grid** and **List** views next to the search box, or sort by name or last opened. Your folders appear first, then projects that aren't in one. *New folder* makes one. Drag a project onto a folder to put it there, or use *Move to folder…* in its menu. Click a folder to open it; drag a project onto *Your projects* at the top to take it out again. Inside a folder, *Rename* and *Delete folder* are next to the search box, and a folder's ⋯ button (or right-click) has them too. A search looks through every folder. New and imported projects land in the folder you are in. Deleting a folder doesn't delete anything: its projects go back to the top level, and **Undo** brings the folder back for about eight seconds. Folders only arrange the list: the project folders on disk don't move. The list remembers up to 200 projects.

**Project menu.** Right-click a project on the start screen, or use its ⋯ button, to open it, show it in your file manager, save it as a template, move it to a folder, remove it from the list (the files stay on disk), or *Delete project…*, which moves the whole project folder to your system's trash after asking. Lemmata only deletes folders that hold a `.tex` file or `lemmata.toml` directly, never your home folder or a folder above it.

- **New project** starts with six kinds of document: Papers, School, Theses & reports, Presentations, Posters and Letters & CV. Click one to see its templates, a few in each, and pick one. Below them, **My templates** holds the templates you saved, and **Journals & conferences** the templates with a publisher's own class (IEEE, ACM, Springer, Elsevier, APS, AMS, ACS). Six templates come with Lemmata: Article, Thesis, Slides, CV, Letter and Homework. The others come from the Lemmata template collection, 30 carefully made templates that are fetched when you open the gallery: this needs an internet connection the first time, after which they also work offline. If they can't be loaded, the gallery says so and shows the ones it has. Every file is checked before it is used.
- **Clone a repository…** copies a git repository from GitHub, GitLab, Overleaf or any other git URL to your computer and opens it. See [Git](#git).
- **Open folder…** works with any folder containing a `.tex` file with `\documentclass`. If there are several, Lemmata asks which one is the main document. If there are none, it offers **Create main.tex and open**.
- **Import from Overleaf…** takes the zip from Overleaf's *Menu → Download → Source*. If you select several projects in Overleaf and download them together, each one gets its own folder.
- **Example document** opens a short tour of what Lemmata can do.
- **Sort** the list by name or by last opened, with the sort menu next to the search box.

Per-project settings (main file, compiler, bibliography tool, spell-check language, shell escape, build timeout, build folder and build targets) are stored in `lemmata.toml` in the project folder, so they travel with it.

**Several documents in one project.** Under *Project settings → Build targets* you can name more than one main file, for example a paper and its slides, each with its own compiler if you like. With two or more targets, a picker next to the project name in the toolbar switches what Recompile builds.

**Your own templates.** *Save as template…*, in a project's ⋯ menu on the start screen or in the main menu of the open project, copies the project (without hidden files or build output) so that *New project* offers it next to the built-in ones. Tick *Then move the project to the trash* when the project was only ever meant to be a template. Your templates are under *My templates* in the New project gallery; the trash button on one deletes it.

**Opening files from your system.** Lemmata is registered for `.tex` files, so you can double-click one or choose **Open with Lemmata**. You can also pass a file or a folder on the command line, as in `lemmata-app notes.tex` or `lemmata-app ~/thesis`. A folder opens as a project. For a file, Lemmata uses the nearest folder above it with a `lemmata.toml` as the project; if there is none, the folder of the main file named by a `% !TeX root = ../main.tex` comment in the file's first lines; and otherwise the file's own folder. The file opens in that project. If Lemmata is already running, the project opens in the running window. `.bib`, `.sty` and `.cls` files work the same way.

**Links that open Lemmata.** Web pages and other programs can open Lemmata with a `lemmata://` link: `lemmata://new?template=ieee` opens the New project gallery with that template chosen, `lemmata://clone?url=https://github.com/you/paper.git` opens Clone a repository with the address filled in, and `lemmata://open?path=/home/you/thesis` opens a project. Clone links must use `https`. These links go to the start screen and close the project you have open. For `new` and `clone`, nothing is created or cloned until you confirm in the dialog.

**Git marks.** If the project folder is in a git repository, changed files in the file tree get a letter (M modified, A added, D deleted, R renamed, U conflicted, ? not tracked) and folders with changes get a dot. The marks only read the repository's status. To commit, pull and push, use the Git panel (see [Git](#git)). History snapshots live on a private reference of their own and don't touch your branches.

## Writing and building

Lemmata saves shortly after you stop typing and builds after each save. In **Preferences** you can choose *With Ctrl+S* instead of saving as you type, and turn off *Compile after every save* (the **Recompile** menu has the same choice, *Only when I recompile*), so the document only builds when you press Recompile. The Recompile menu also switches the compiler. The build output goes to `.lemmata/build`. History snapshots leave it out; to keep it out of your own git commits, list `.lemmata/` in your `.gitignore`. Under *Project settings → Build folder* you can choose another folder inside the project.

The Recompile menu also has:

- **Fast (draft)**: figures are drawn as empty boxes, which makes big documents build quicker. Switch back to Normal for the final PDF.
- **Stop at the first error**: instead of pushing on to a complete PDF.
- **Clear cached files**: deletes auxiliary files, for the odd case where a stale `.aux` confuses LaTeX. It only empties Lemmata's own build folder; a build folder that Lemmata didn't create is left alone.

With pdflatex, Lemmata precompiles the preamble (everything before `\begin{document}`) in the background, so rebuilds after an edit start faster. A precompiled preamble is used only after one build with it gave exactly the same PDF as one without it, and it is made again whenever the preamble or a file it reads changes. Recompile always builds without it. To turn it off, set `fast_preamble = false` in `lemmata.toml`.

In a document split into chapters with `\include`, the builds that follow your typing cover only the chapter you are editing; page numbers and references to other chapters stay as they were. The status then reads *Compiled … · one chapter*. Saving with Ctrl+S, Recompile and exporting build all chapters, and a chapter filter you set yourself always wins. When an edit changes references, the contents or the bibliography, the first pass's PDF is shown right away while Lemmata finishes the remaining passes. Hover over *Compiled* to see how long each step took.

A build that runs longer than five minutes is stopped and explained. Change the limit under *Project settings → Stop a build after N seconds* (10 to 3600), or set `timeout_secs` in `lemmata.toml`; 0 means no limit.

If a build fails but an older PDF is still there, the PDF pane keeps that PDF and shows a banner with **Show logs**. Clicking the red build result in the status bar also opens the logs. While a build runs, the Recompile button reads **Stop**.

Errors and warnings appear in the **Problems** panel in plain language, with a few lines of source and a hint where one is known. Click one to jump to its line (**F8** and **Shift+F8** step through problems in the editor). Some come with a one-click fix: **Add `\usepackage{amssymb}`** when a command like `\mathbb` is undefined, or the exact install command when a package is missing from your TeX installation. Problems from the bibliography tool (a missing `.bib` file, a broken entry) are listed too. Many common TeX errors also come with a one-sentence explanation of what went wrong and, where there is one, a fix.

**TODOs** (in the left activity rail or the command palette) lists every `% TODO`, `% FIXME` and `% XXX` comment and every `\todo{…}` note in the project, grouped by file. Click one to go to its line, or press **F7** to step through them. Past notices and warnings can be reviewed in the **Notifications** panel from the bell icon at the bottom of the activity rail.

**Resize, dock or float a panel.** Drag the edge of the panel beside the editor to resize it (double-click it to go back to the default width, or focus it and use the arrow keys, 16 px at a time, 64 with Shift). The button at the right end of every panel's header opens a menu: **Dock on the left**, **Dock on the right**, or **Undock**, which floats the panel over the editor without taking its room (the editor and PDF stay usable beside it); **Reset width** is there too. Files and Outline share one width, the tool panels another, and the AI panel keeps its own. On a small window the panels may get narrower than usual so the editor keeps its room, and in a very narrow window (1000 px or less) the panel is always a drawer over the editor.

If a save fails, the tab stays open with your text, the status bar says **Not saved** in red, and the error stays on screen until you dismiss it. With autosave on, closing the window saves unsaved files first. If a file can't be saved, or autosave is off, Lemmata asks before it closes. Switching projects saves first too, and stays where it is if a save fails.

## The editor

- **Environments.** Typing `\be` offers `\begin` first; choosing it types `\begin{` and opens the list of environments, the common ones first. Picking one fills in its name, its `\end{…}` and a body to start from. Choosing `table` or `tabular` (also after typing `\begin{`) inserts a small sample table, header and cells included, and Tab steps through the placeholders. Typing `\en` offers `\end{…}` for the innermost environment that is still open.
- **Environments stay paired.** Type `\begin{itemize` and accept the suggestion: Lemmata adds the body and the matching `\end{itemize}`. Rename either half and the other follows. After a `\begin{name}` with no `\end`, **Enter** adds it.
- **Indentation** is 4 spaces per level by default. Choose 2, 4 or 8 spaces, or a Tab character, under *Preferences → Indentation*; Tab, Enter after `\begin`, and the figures and tables Lemmata inserts all follow it. Existing files are not reformatted.
- **Completion** suggests environments, commands, `\ref` labels from every file, `\cite` keys (with author and title), file names for `\input` and `\includegraphics`, and package names for `\usepackage`. texlab adds more: the one on your `PATH`, or a pinned build Lemmata downloads the first time it is needed.
- **Maths**: inside `$…$`, `\[…\]` or an equation environment, typing `\` suggests symbols and structures first (`\alpha`, `\frac`, `\sum`), each with a rendered preview and a larger one for the highlighted entry; Tab moves between the fields of a template like `\frac{}{}`. In prose, text commands come first. The rendered formula above the cursor works for `$…$`, `$$…$$`, `\[…\]` and the maths environments, also while you're still typing, and keeps the last good version when an expression is incomplete. In a long `align`, `gather` or similar block (more than four rows) it shows only the row you're on, labelled *Row 4 of 26*, right at that line instead of covering the editor. **Esc** hides the preview until the cursor leaves that formula; *Preferences → Editing → Maths preview* turns it off.
- **Folding**: click the arrow in the gutter to fold a section, environment or block of comments.
- **Formatting**: Ctrl+B and Ctrl+I toggle bold and italic, Ctrl+/ comments lines, Ctrl+] and Ctrl+[ change a heading's level, Ctrl+Shift+E wraps the selection in an environment. The toolbar above the editor has buttons for these, headings, links, figures, tables, lists and citations.
- **Insert dialogs**: **Figure** (pick an image from the project or your computer, caption, label, width), **Table** (choose the size on a grid) and **Symbols** (about 300 maths symbols, Ctrl+Shift+M).
- Completion, paired environments, automatic closing of brackets and dollar signs, and folding can be switched off in **Preferences → Editor**, together with the font, line height and line wrapping.
- **Format document** (main menu or command palette) re-indents the open file with `tex-fmt` or `latexindent` (part of TeX Live), whichever is installed, using your indentation setting. The change is a single edit, so Ctrl+Z brings the old layout back.
- **Indentation as you type.** Enter inside an environment indents one level more than its `\begin`, and typing `\end{…}` lines it up with its `\begin` (lines directly in `document` keep their own indentation, so both styles work). **Reindent lines** (main menu, command palette or `Ctrl+Shift+I`, `⌘⇧I` on a Mac) does the same for the selected lines, or the whole file when nothing is selected, without an external formatter. Long lines wrap under their own indentation, and faint guides show the nesting.
- **Hover cards.** Hover over `\ref`, `\eqref` or `\cref` to see what it points to: the rendered equation, the figure with its caption and image, the table caption or the section heading. Over `\cite`, you see the entry. Over `\includegraphics` or `\input`, you see the file. A citation key that's in no `.bib` file offers **Search online**, and a label that doesn't exist offers **Search the project**.
- **Review comments.** Select the text, then click **Comment** in the editor toolbar or press Ctrl+Alt+M (**Add a comment** in the palette). The text is highlighted and the Comments panel opens for you to write. The **Comments** icon in the left activity rail opens the panel at any time; its badge shows how many comments are open, and **F9** steps through them. In the panel you can reply, **Resolve** a thread and **Reopen** it later, or **Delete** it (a second click, **Delete for good**, confirms). The **Open**, **Needs reply** and **Resolved** switch at the top picks which threads you see. **Needs reply** lists open threads whose last message, the comment or the newest reply, is from somebody else, such as a co-author's remark that came in with a `git pull`; it goes by your Git user name, so it stays empty without one. Type an answer in the reply box and **Reply & resolve** sends it and closes the thread in one step (**Reply** alone keeps it open). Comments follow the text as you edit it. Each thread is saved in its own file, `.lemmata/comments/<id>.json`, in the project; an older single `.lemmata/comments.json` is moved over to this layout when the project opens, and renamed to `comments.json.migrated` once every comment made it across. The **⋯** menu in the Comments panel has **Copy open comments as Markdown** and **Share comments in Git**. Share in Git makes the comment files visible to git: it changes a `.lemmata/` rule in your `.gitignore` (and in `.git/info/exclude`, if it has one) to `.lemmata/*` and adds `!.lemmata/comments/`, so only the comments are tracked and the rest of `.lemmata/` stays ignored. It needs a trusted project. Afterwards the comment files show up as *Untracked* in the Git panel, so you commit and push them like any other file, and a teammate who pulls sees the same threads.

## The PDF

- **Double-click** (or Ctrl+click) in the PDF to jump to the source line.
- **Ctrl+J** in the editor, or the **Show in PDF** button in the editor toolbar, shows the current line in the PDF.
- Text in the PDF can be **selected and copied**. **Ctrl+F** with the PDF focused searches it and highlights every match.
- Links in the PDF work: `\ref`, the table of contents and URLs.
- The **outline** button lists the PDF's bookmarks (load `hyperref` to get them).
- The **page thumbnails** button shows a strip of every page beside the document; click one to go to it.
- **Compare with an earlier PDF…** (zoom menu and command palette) shows the current build beside the previous build, or a snapshot you kept with the pin button, with a "+1 page" style length note. **Sync** keeps both sides scrolled to the same place and at the same zoom; switch it off to read them apart. Snapshots are saved under `.lemmata/pdf-snapshots` (the newest five are kept).
- Zoom the PDF with Ctrl and the mouse wheel, or by pinching on a touchpad over it; the rest of the window stays as it is.
- The zoom menu (the percentage button) has **Two pages**, which lays pages out side by side with page 1 on its own, like a book, and **Start with two pages**, which pairs pages 1 and 2, 3 and 4, and so on.
- **Open in external viewer** (in the PDF toolbar) opens the PDF in your system's PDF viewer.
- *Dark PDF pages* in Preferences → Appearance shows the pages (and thumbnails) dark. It applies only while the app has a dark theme, so it is greyed out in a light one.
- **Present full screen** shows one page at a time for Beamer slides: arrow keys, Space or a click move on, `B` (or `.`) blacks out the screen, `W` whites out the screen, `G` opens the slide overview grid, and `Esc` leaves. Moving the pointer reveals a quick floating bar. It's also in the command palette. When the PDF pane is narrow, zoom, outline, thumbnails, presenting and the external viewer move into its **⋯** menu.
- **Presenter view** (press **P** while presenting) opens a studio-dark second window for you: the current slide (with live synced **Laser** `L`, **Spotlight** `S`, and **Pen** `D` annotation tools), the next slide, speaker notes, a **Timer** (Start, Pause, Reset; `T` and `R`) that counts up or, with a **Talk length**, counts down and shows **OVERTIME** in red (click the word under the digits to switch), a visual pacing bar, a wall clock, **Freeze** (`F`, hold the audience on the current slide while browsing ahead), a collapsible bottom **Filmstrip** (`M`), resizable panes, and `?` for the shortcut sheet. Drag the presenter window to your own screen on a dual-display setup.
- **Speaker notes & annotated PDF export.** If your PDF uses Beamer's `\setbeameroption{show notes on second screen=right}` (or `left` with **Swap L/R**), Lemmata shows the compiled notes half automatically. For any other deck, click **Edit** in the Notes card to write per-slide talking points (or pre-seed them from `\note{…}` and `% NOTE:` comments) with `A−`/`A+` font sizing. Annotations and speaker notes are saved automatically in `.lemmata/presenter.json` without touching your `.tex` source. Click **Save PDF** during the presentation — or confirm the prompt when ending a presentation with annotations — to export **Annotated slides only** or a **Slides + speaker notes** handout PDF for sharing. You can also export anytime from the command palette (*Export annotated slides with notes…*).

## Shortcuts

Press **Ctrl+Shift+/** or **F1** for the full list inside Lemmata. It has a search box, lists mouse actions (such as double-clicking in the PDF), and lets you rebind any shortcut by clicking its keys and pressing the ones you want. The most used:

| Keys | Action |
|---|---|
| Ctrl+Enter | Recompile |
| Ctrl+S | Save now |
| Ctrl+P | Open a file by name |
| Ctrl+Shift+P | Command palette: every action |
| Ctrl+Shift+F | Search and replace in the project |
| Ctrl+Shift+C | Insert a citation |
| Ctrl+Shift+M | Insert a symbol |
| Ctrl+Shift+S | Save a named snapshot |
| Ctrl+B / Ctrl+I | Bold / italic |
| Ctrl+/ | Comment or uncomment |
| Ctrl+W, Ctrl+Tab | Close tab, next tab |
| Ctrl+J | Show this line in the PDF |
| Ctrl+Alt+M | Add a comment on the selection |
| Ctrl+K | Ask the AI assistant about the selection (when it's on) |
| F8 / Shift+F8 | Next / previous problem |
| F12 / Shift+F12 | Go to definition / find references (labels, citations, files) |
| F2 | Rename a label everywhere |
| F11 | Focus mode |

On macOS, use Cmd instead of Ctrl.

## Citations and references

**Cite** in the editor toolbar, or **Ctrl+Shift+C**, searches your `.bib` files by author, title, year or key. Inside an open `\cite{` it adds the key; elsewhere it inserts a new `\cite{…}`.

To add a reference, paste a DOI (`10.1038/nature14539`) or an arXiv ID (`arXiv:1707.06347`) into the picker. Lemmata looks it up on doi.org, gives it a readable key such as `schulman2017proximal` and appends it to the `.bib` file you choose. A whole BibTeX entry pasted into the search box is added as it is.

Don't have the DOI? Type a title or author in the picker and click **Search online**. That sends your search to Crossref, and only when you click it; nothing is sent while you type. Pick a result to add it to your `.bib` file and cite it.

**No DOI at all?** A website, a GitHub repository, software, a report, a book, an article, a thesis or a dataset: click **Manual entry…** in the picker. **Add a source** lists the kinds of source on the left; pick one and only its fields show. Paste a link first: for a GitHub link Lemmata fills in the owner as author, the repository and folder as title, a commit as the version (or the branch as a note) and today as the accessed date. **Read CITATION.cff from github.com** (for repositories) or **Read the title from …** (for other pages) fills in the rest, and goes online only when you click it. The entry follows your bibliography tool (`@software` or `@online` with `urldate` for biblatex; `@misc` with `\url{…}` for BibTeX), is shown before it's added, gets a readable key you can change, and **Add and cite** puts it in your `.bib` file and cites it at the cursor.

**Your first citation sets up the bibliography.** In a project that doesn't print a bibliography yet, adding the first reference (in any of the ways above) also creates `refs.bib` and adds what the main file needs: `\usepackage[backend=biber]{biblatex}`, `\addbibresource{refs.bib}` and `\printbibliography` for biblatex, or `\bibliographystyle{plain}` and `\bibliography{refs}` for BibTeX, plus `csquotes` (with babel) or `url` where needed. A choice the document already shows wins over the project setting, and Tectonic projects get BibTeX. The dialog lists exactly what it will add, and you can untick it. If the main file is open, the change is one Ctrl+Z.

Lemmata goes online for references only for these lookups (doi.org, Crossref, and a repository's CITATION.cff or a page title when you click), and only when you click. Zotero, below, talks only to Zotero on your computer.

**Bibliography manager…** (main menu or command palette) lists every entry in your `.bib` files, with the file each one is in. It marks **Duplicate key**, **Same DOI** and **Same title** entries and **Not cited** ones, and lists keys that are cited but in no `.bib` file at the top. The menu next to the search box shows all entries, only the duplicates or only the uncited ones, and another menu sorts by key, author or year. On each row, **Open** goes to the entry, **Fields** shows its fields and **Delete…** removes it after you confirm. Entries with a duplicate key also have **Rename key…**, which changes the key in the `.bib` file only; to change it in your `.tex` files too, use *Rename label or citation key…*.

### Zotero

With Zotero and the [Better BibTeX](https://retorque.re/zotero-better-bibtex/) plugin running, **Cite from Zotero** opens Zotero's own citation picker. Lemmata then writes `zotero.bib` with every reference you cite that isn't in your other `.bib` files, and offers to add it to the document. Run **Sync zotero.bib from Zotero** from the command palette after changing references in Zotero.

## Figures, tables and maths

- **Drag image files** onto the editor, or **paste a screenshot**. Lemmata copies them into `figures/` and inserts a figure with a caption and label.
- **Paste cells** copied from LibreOffice, Excel or Google Sheets to get a formatted table. Changed your mind? Click **Paste as text instead**.
- Put the cursor inside **maths** to see it rendered above the line. Your own `\newcommand` and `\DeclareMathOperator` definitions work there too.

If one of these needs a package your document doesn't load yet (`graphicx`, `booktabs`), Lemmata offers to add it.

**Going places and renaming.** `Ctrl+Shift+O` jumps to a section by name. *Go to a label or citation…* in the command palette lists every `\label` and every entry in your `.bib` files. *Rename label or citation key…* changes a label or key everywhere at once: the definition, every `\ref`, `\cref` or `\cite` that uses it, and the `.bib` entry. It shows each place first and saves a snapshot, so History can undo it. Put the cursor on the name before opening it and the dialog is filled in for you.

**Snippets.** *Preferences → Snippets* lets you define short triggers that expand to longer text. You can also open it with *Edit snippets…* in the command palette. Type the trigger (two or more letters) and pick it from the completion list; `${}` in the text marks places Tab jumps to.

## Spelling and word count

A file can choose its own language with a comment in its first lines, such as `% !TeX spellcheck = de_DE` (or `% !TeX lang = fr`), which beats the project setting for that file.

Misspelled words get a wavy underline. Commands, labels, citation keys, file names, maths and comments are skipped. Right-click a word for suggestions or **Add to dictionary**; added words are saved in `lemmata.toml`, and **Project settings** lists them with a button to remove each.

Dictionaries: English (US and UK), German, Swiss German (with ss instead of ß) and French come with Lemmata. By default (*Match the document's language* in Preferences) Lemmata guesses the language from `babel` or `polyglossia`. You can choose one in Preferences for every project, set it in project settings for one project, or turn spell check off.

**More languages.** Spanish, Italian, Portuguese (Portugal and Brazil), Dutch, Polish, Swedish, Danish, Norwegian Bokmål, Czech, Russian, Ukrainian, Turkish and Greek are downloaded when you need them. In **Preferences → Spell check**, the languages that still have to be fetched show their download size, for example *(downloads 5 MB)*. Choose one and Lemmata downloads it once; after that it works offline. The language codes for `% !TeX spellcheck` are `es`, `it`, `pt-PT`, `pt-BR`, `nl`, `pl`, `sv`, `da`, `nb`, `cs`, `ru`, `uk`, `tr` and `el`. If a project or a `% !TeX spellcheck` comment asks for a language that isn't downloaded yet, a notice offers **Download** (once per session); until then that language isn't checked.

**Grammar checking** is off by default. Choose a mode under **Preferences → Grammar check**: **LanguageTool on this computer** (a server at `http://localhost:8081`), or **LanguageTool at an address…** for a server you run or trust. Lemmata sends the prose of the document to that server, a paragraph at a time, and nowhere else. Preferences shows where the text goes, and **Test the connection** checks that a server answers. Lemmata doesn't start one for you; to run one for a session, start it in Docker with `docker run -p 8081:8010 erikvl87/languagetool`, or with the standalone jar with `java -cp languagetool-server.jar org.languagetool.server.HTTPServer --port 8081`, and stop it with Ctrl+C when you're done. Findings get a dotted underline. Hover over one to see its suggestions as buttons, or **Ignore this rule**. Ignored rules are saved with the project; **Project settings** lists them, and **Check again** brings one back. Grammar checking covers English (US and UK), German (Germany and Switzerland) and French, following the spell-check language; other languages are not grammar-checked.

The status bar shows the word count of the document body, and the number of words in your selection. Click the word count in the status bar (or **Word count** in the command palette) for a breakdown by file; it also counts headings, maths, figures, tables and citations. The outline shows words per section and folds.

## History

**History** keeps snapshots of the project in git: one when you start working, then every 10 minutes while you edit, and named ones with **Ctrl+Shift+S**. Select a snapshot to see which files changed, and a file to compare it with the current version, or **compare it with another snapshot**. You can **rename** a snapshot, restore one file with **Restore this version**, or **Restore project** to put every file back. Restoring first snapshots the current state, so it can always be undone.

**Review changes.** The bar at the top of History turns it into a way to review edits, for example after a co-author changed your text. Choose a starting point in *Review changes since* (by default your last review) and click **Review changes**. Every changed text file is listed as separate changes with the old lines in red and the new lines in green. **Accept** keeps the current text for that change; **Reject** puts the old text back for that change only, and Ctrl+Z in the file undoes it. Each file and the whole list also have **Accept all** and **Reject all**. Accepted changes are hidden. **Mark as reviewed** takes a snapshot called *Reviewed* where your next review starts.

**PDF of the changes.** In a trusted project, **PDF of the changes** compiles the old and the current version with `latexdiff` into one PDF with insertions and deletions marked, then offers **Open PDF of the changes**. It opens in your PDF viewer. It needs `latexdiff` (part of TeX Live; with MiKTeX it also needs Perl), `latexmk` and the LaTeX package `ulem`. If one is missing, Lemmata says how to install it.

**Quick compare.** **Compare the PDF with a commit or snapshot (latexdiff)…** in the command palette lists the last commit, your recent commits and your snapshots, and takes any revision you type (a hash, a tag, a branch, `HEAD~3`); pick one to get the PDF of the changes without opening History. **Compare the PDF with the last commit (latexdiff)** does the common case in one step.

History is on for every project; it only needs git to be installed. A project that is a git repository keeps its snapshots on a private ref of its own, so your branches, commits and staged changes are never touched. Any other project gets a small snapshot store in its hidden `.lemmata` folder; the project folder doesn't become a git repository and nothing else in it changes. Without git, History is off, and replacing or renaming across the project says that it can't be undone.

## Git

Lemmata works with the git on your computer; install git first if you don't have it. The panel is on for trusted projects (see [Trusted and restricted projects](#trusted-and-restricted-projects)). Open the panel with the **Git** icon in the left activity rail; its badge counts the files that changed since the last commit. It's also in the command palette.

- **Turn this project into a git repository** appears when the project isn't in one. It runs `git init`, adds a `.gitignore` containing `.lemmata/` if there is none, and makes a first commit of everything.
- **Changes** are listed as *Staged*, *Changes* and *Untracked*. Tick a file to stage it and untick it to unstage it. **Stage all** stages every change in one go. Click a filename to see its diff right there, or **Expand** for a larger view. Files with merge conflicts are listed under *Conflicts* instead; see *Conflicts* below.
- **Commit** needs a message and at least one staged file. **Ctrl+Enter** in the message box commits too. Lemmata saves your open files first.
- **Fetch**, **Pull** and **Push** talk to the remote. The numbers next to Pull and Push are the commits you are behind and ahead. **Pull** only fast-forwards. When both sides have changed, **Pull (merge)** and **Pull (rebase)** appear next to it, and you choose how to combine them; if you pull anyway, Lemmata tells you to pick one. The first push of a branch sets up its link to the remote. A repository without a remote shows **Add remote…** next to the branch status, which asks for a name and URL.
- **Branch** menu at the top switches branches; the **+** button next to it creates a branch from where you are. Commit your changes before switching.
- **Branches** lists your local branches, with a delete button for merged ones, and the branches that only exist on the remote, each with **Checkout**.
- **Stashes** (shown when you have changes or a stash): **Stash changes** puts your uncommitted and untracked files aside, with an optional message, and **Pop** brings back the newest stash.
- **History** at the bottom lists the last 50 commits. **Diff PDF from here** on a commit builds the PDF of the changes between that commit and your files now.

Lemmata uses your normal git settings, SSH keys and credential helper. If a push or pull asks for a password it can't give, run `git push` or `git pull` once in a terminal in the project folder to sign in.

If git doesn't know your name and email yet, the panel shows the two commands to run once in a terminal:

```
git config --global user.name "Your Name"
git config --global user.email "you@example.com"
```

**Conflicts.** If a merge or a rebase stops on conflicts, the panel says *A git merge is in progress* (or rebase) with an **Abort** button, and lists the files under *Conflicts*, each with how many conflicts are left. Click a file to open it at its first conflict. In the editor, every conflict has buttons to keep your side, the other side or both (the labels follow what you are doing: *Keep mine (HEAD)* and *Keep theirs* in a merge, *Keep upstream (HEAD)* and *Keep my commit* in a rebase). If the markers are damaged, the file says *Unbalanced* and you fix it by hand. When a file has no conflicts left, click **Stage** next to it, and when every file is staged, commit to finish.

**Overleaf.** In a project whose remote is Overleaf, the panel has an Overleaf card. **Set token** stores your Overleaf Git token in the system keyring (or for this session only, if the system has no keyring); the card shows which. **Sync with Overleaf** fetches, brings in Overleaf's changes (a rebase if you have commits of your own) and pushes yours. Overleaf's branch is `master`: if you are on another one, Lemmata offers **Switch to master**. If you have uncommitted changes, you choose **Commit & sync** (with a message) or **Stash, sync & restore**. If the sync stops on conflicts, resolve them as above, or use **Abort sync**.

**Clone a repository.** **Clone a repository…** on the start screen asks for the repository URL (https or ssh, from GitHub, GitLab, Overleaf or your own server), where to put it and the folder name, which follows the URL until you type one. Lemmata then opens the new folder. For Overleaf, create a token under *Account settings → Git integration* and use `https://git:TOKEN@git.overleaf.com/ID` as the URL, or sign in once with `git clone` in a terminal. A token in the URL stays in the project's git settings.

History snapshots and the Git panel don't interfere: snapshots live on a private reference and never touch your branches, commits or staged files.

## Files

Right-click in the file tree to create, rename, duplicate or delete files and folders, copy a path, set the main file, or show a file in your file manager. Drag files from your computer onto a folder to add them.

**Selecting.** Click a row, Ctrl-click (⌘-click on a Mac) to add or remove rows, Shift-click for a range. **Drag** the selection onto a folder to move it. Renaming or moving a chapter or figure offers to update the `\input`, `\include` and `\includegraphics` lines that refer to it. Renaming or moving a file or folder also updates the main document and build targets that point to it, and changing only the capitalisation of a name works on Windows and macOS.

**Keyboard.** Click the tree, then use the arrow keys to move, Left and Right to fold and unfold folders, Enter to open, `F2` to rename, `Delete` to delete, `Ctrl+X`, `Ctrl+C` and `Ctrl+V` to cut, copy and paste, `Ctrl+D` to duplicate, `Ctrl+A` to select all, `Ctrl+N` and `Ctrl+Shift+N` for a new file or folder, and `Ctrl+Z` to undo. Typing a few letters jumps to a matching name. **Shift+F10** or the **Menu** key opens the menu for the selected file or the focused tab.

**Undo.** Moves, renames, deletes, duplicates, pastes and new files can be undone with the *Undo* button in the notice, `Ctrl+Z` in the tree, or *Undo the last file operation* in the command palette. Deleted files wait in `.lemmata/trash` inside the project for a week, then disappear. Until then, *Recently deleted…* (right-click empty space in the file tree, or the command palette) lists them and **Restore** puts them back, also after Lemmata was closed. If you prefer your computer's trash, choose *System trash* under *Deleted files* in Preferences; those deletions can't be undone from Lemmata.

**Sorting and cleaning up.** The sort button above the tree orders files by name, type, last modified or size, with folders first or mixed in, and collapses or expands every folder. Hover a file to see its size and modification time. *Find unused files* lists images, `.tex` parts and bibliographies that no command in the project refers to, so you can delete them in one go. *Show the open file in the file tree* in the command palette scrolls to the file you are editing. Which folders are collapsed is remembered for each project.

**Tabs.** Right-click a tab to pin it: pinned tabs stay at the left, show a pin instead of a close button, and survive *Close others* and *Close all*. `Ctrl+Shift+T` reopens the last closed tab. Folded sections are remembered per file.

Images and PDFs in the project open in a viewer tab. Text formats such as `csv`, `json`, `yaml`, `py`, `Makefile` and `.latexmkrc` open in the editor, and project search covers them too. Tabs can be dragged to reorder; middle-click or Ctrl+W closes one.

Files changed by other programs (another editor, `git pull`) reload automatically, unless you have unsaved changes to the same file. Then autosave pauses for that file and Lemmata asks: **Keep my version** or **Load the version on disk**. Nothing is saved until you choose. Lemmata never mistakes its own autosaves for outside changes. If a file or folder is deleted outside Lemmata, its tabs close and a short notice tells you.

## Exporting

- **Export PDF** saves a copy of the PDF.
- **Export project (.zip)** packs every file of the project (not hidden files or the build folder) plus the latest PDF, for a backup or to send to someone.
- **Pre-Flight Check…** (Export menu and command palette) answers "is this ready to submit?" before you upload: unresolved references and citations (failing), overfull boxes, open TODOs and unused figure files (warnings), draft or `include_only` builds, and optional **page and word limits** you set for the venue (remembered per project in `.lemmata/preflight.json`). Each check shows a PASS, WARN or FAIL badge and lists the `.tex` lines behind it; click one to jump there. **Export arXiv bundle** builds and zips with the recommended options in one click, and **arXiv options…** opens the full packaging dialog.
- **Export for arXiv** builds the project, then zips exactly the files the build used plus the compiled bibliography (`.bbl`), with comments removed (but not a `%` inside verbatim environments, `\verb` or URLs). If the document doesn't build without errors, Lemmata warns first and offers **Export anyway**. That's ready to upload to arXiv.
- **Export for arXiv as one .tex file** (in the command palette and the app menu) does the same, but puts the whole document into the main file: `\input`, `\include`, `\subfile` and `\import` are replaced by the text of the file they load, and with BibTeX the `.bbl` text replaces `\bibliography`. The files that were merged are left out of the zip. With biblatex, `\printbibliography` stays and the `.bbl` is in the zip. An input that can't be found, or that lies outside the project, is left as it is.

### Pre-flight check

**Pre-flight check…** (command palette, app menu) and `lemmata preflight` check the project against a submission profile before you send it off. They read the last build, so build first (`lemmata preflight --build` builds for you). Each finding is a pass, a warning or a failure, with `file:line` where it has a place; in the app, click it to go there.

| Check | Fails or warns on |
|---|---|
| Unresolved references | `\ref`, `\pageref`, `\eqref`, `\cref`… to a label that is never defined (always a failure) |
| Unresolved citations | `\cite`… of a key in no `.bib` file, `\bibitem` or `.bbl` (always a failure) |
| Missing input files | `\input`, `\include`, `\includegraphics`, `\bibliography`… of a file that is not there (always a failure) |
| Overfull boxes | `Overfull \hbox` in the build log, wider than the profile's tolerance |
| Unused figures, unused `.bib` entries | Image files no `\includegraphics` uses; entries nothing cites |
| TODO markers | `% TODO`, `% FIXME`, `% XXX`, `\todo{…}` and `TODO`/`FIXME` in the text |
| Page and word count | More or fewer than the profile allows (a failure) |
| Bundle hygiene (`arxiv` only) | `.DS_Store`, build by-products, editor backups, archives, the compiled main PDF, file names arXiv rejects |

The profiles: `generic` (the default; only references, citations and missing files fail), `arxiv` (adds bundle hygiene), `ieee` (at most 8 pages; TODO markers fail; any overfull box is reported), `acm` (the same, 10 pages) and `thesis` (TODO markers fail). The page limits are common defaults, not the rules of a particular call for papers: set `max_pages` for yours. Pick a profile with `--profile`, or in `lemmata.toml`, where every value can also be overridden:

```toml
[preflight]
profile = "ieee"          # arxiv, ieee, acm, thesis or generic
max_pages = 6             # also min_pages, max_words, min_words
allow_todos = true        # TODO markers are still listed, but never fail
allow_unused_figures = true
allow_unused_bib = true
overfull_tolerance_pt = 2 # overfull boxes up to 2pt are not reported
```

Without a build log the page count and the overfull boxes cannot be checked, which is a warning; so is a log older than the sources. `--strict` makes warnings fail too, and `--json` prints the report for scripts. This is not the arXiv export's own check (**Export for arXiv…** also checks sizes and `00README.json`).

## The AI assistant (optional)

Lemmata has an AI assistant that is **off until you turn it on** in *Preferences → AI → Enable AI assistant*. While it's off there are no AI buttons, shortcuts or background servers, and nothing is sent anywhere.

**Providers.** *Local CLI harnesses* lists the coding assistants it finds on your computer (Claude Code, Gemini CLI, Codex, OpenCode): click one to use your existing subscription, with no API key. Under *Provider profiles* the buttons add one or more of: the Anthropic, OpenAI or Google Gemini API; an OpenAI-compatible server such as Ollama, LM Studio, vLLM or OpenRouter (*Local / Ollama*); or a coding assistant you already use on your computer: **Claude Code** (`claude`) or any ACP harness such as Gemini CLI, Codex or OpenCode (set its program and arguments). API keys are saved in your system's keychain with **Save key**, never in the settings file. Pick the model from the list (**Refresh available models**) or type its ID. What you send goes to the provider you chose and nowhere else; a local model or harness keeps it on your computer.

**Using it.** The **AI** icon in the left activity rail opens the panel. **Ctrl+K** opens it with the selected text attached, **Fix with AI** on a problem in the Problems panel sends that error and its source, and typing `@` in the message box attaches a file, a section of the outline or a page of the PDF (as an image, for models that can see). Two modes, at the bottom of the panel:

- **Ask** only reads: it answers questions about your project and changes nothing.
- **Agent** can also edit files, build, add citations and packages, and leave review comments. Edits go into your open files with the changes shaded green; **Keep** or **Reject** each change, or **Keep all**, and every turn has a **Checkpoint** to go back to. Deleting a file, editing `lemmata.toml`, `latexmkrc`, `.git` or agent instruction files, Git commits, History snapshots and shell commands always ask you first, in the panel. Shell commands are off unless you allow them in the profile (*Allow approval-gated shell commands in trusted projects*).

In a trusted project the assistant also reads `AGENTS.md` or `CLAUDE.md` from the project folder as instructions.

**Turning it off for a project.** *Project settings → Disable AI for this project* writes `[ai] disabled = true` to `lemmata.toml`, so it stays off for everyone who opens the project. *Disable AI on this computer* in the project's settings does the same only for you.

**Terminal agents.** With *External MCP bridge (lemmata mcp)* on, an assistant running in a terminal (Claude Code, Codex, Gemini CLI) can work with the open Lemmata window: point it at `lemmata mcp` in the project folder. It talks to Lemmata over an authenticated connection on your own computer and gets the same tools and the same rules as the panel. *Allow gated tools over external MCP* also offers the tools that ask first.

## Trusted and restricted projects

A LaTeX project can run programs on your computer: a `latexmkrc` file is a Perl program, shell escape lets the document run commands, and a git repository can bring hooks that run when it is used. So the first time you open a folder, Lemmata asks whether you trust its authors.

- **Trust** for projects you made yourself or got from people you trust. They build with `latexmk` as usual, with their `latexmkrc`, with shell escape when `lemmata.toml` turns it on, and with the Git panel and *PDF of the changes*.
- **Open restricted** for anything else. The project still builds and shows its PDF, but nothing of its own runs: Lemmata calls the TeX engine and the bibliography tool itself instead of `latexmk`, leaves the `latexmkrc` out and keeps shell escape off. The Git panel and *PDF of the changes* are off, and History uses only a snapshot store Lemmata made itself. Documents that need an index or glossary tool, a `latexmkrc` or shell escape say so in the Problems panel. The AI assistant stays in read-only **Ask** mode with API profiles only (a local Ollama server counts): no edits, no Claude Code or other harnesses, and the project's `AGENTS.md` and `CLAUDE.md` are not read.

Projects you create with **New project** are trusted unless the template holds a `latexmkrc` or turns on shell escape. Cloned and imported projects always ask. Your answer is kept on this computer, not in the project. Change it any time with *Trust this project* in *Project settings*; forgetting or deleting a project also forgets the answer.

**Shell escape.** Some packages (`minted`, `svg`) need to run programs during the build. It's off unless the project's `lemmata.toml` turns it on (*Project settings → Allow the document to run programs*), and even then only for a trusted project.

## Updates

Lemmata checks for updates on start and every six hours, and asks before installing. You can turn the check off with *Check for updates automatically* in Preferences, or run **Check now** there. After an update, a short **What's new** window lists what the new version lets you do, once; it doesn't appear on a fresh install. Betas (versions such as `4.7.0-beta.1`) are test versions from the beta branch, published on GitHub as pre-releases. The updater offers them only when you turn on *Beta updates* in Preferences → Updates, and then offers whichever is newer, the latest beta or the latest release; it looks up betas on api.github.com. Turning beta updates off doesn't go back to an older version: you stay on the beta until a newer release comes out.

## Reporting a problem

Run **Report a problem** from the command palette. It shows the details it will include (version, system, TeX distribution, the last errors, with file paths removed), then opens a GitHub issue for you to review and submit.

## The command line

`lemmata build [dir]` compiles a project once and prints its problems and where the time went (with `--warm` it also waits until the preamble is precompiled, so the next build starts faster), `lemmata watch [dir]` rebuilds whenever a file changes, and `lemmata doctor` checks your TeX installation. The other commands check and export a project without the editor, for scripts and CI. The commands that compile (`build`, `watch`, `lint` and `export --arxiv`) use `latexmk` from TeX Live or MiKTeX, or Tectonic when the project's compiler is Tectonic or no TeX is installed (the one Lemmata downloaded, or one on your PATH). The `lemmata` command is not part of the app's installer: each release also has it on its own, as `lemmata-cli_<version>_<platform>` (Linux, macOS, Windows), for scripts and CI. Unpack it and put `lemmata` on your PATH. Like a restricted project in the app, the commands ignore a project's `latexmkrc` and shell escape unless you add `--trust` (for example `lemmata --trust build`). From the source repository, `cargo install --path crates/lemmata-cli` builds it too.

| Command | What it does |
|---|---|
| `lemmata lint [dir]` | Compiles, then reports errors, citations missing from every `.bib` file and undefined labels. Exits 1 on errors; `--strict` makes warnings fail too. |
| `lemmata preflight [dir]` | Checks the project against a submission profile (`--profile arxiv`, `ieee`, `acm`, `thesis`, `generic`): unresolved references and citations, missing files, overfull boxes, unused figures and `.bib` entries, TODO markers, page and word limits. Reads the last build; `--build` compiles first. Exits 1 on failures; `--strict` makes warnings fail too. See [Pre-flight check](#pre-flight-check). |
| `lemmata wordcount [dir]` | Counts words in the document body, in total and per file. |
| `lemmata bib [dir]` | Lists the bibliography entries. `--unused` lists entries no `.tex` file cites. `--missing` lists keys that are cited but in no `.bib` file, and exits 1 if there are any. |
| `lemmata outline [dir]` | Shows the section tree with line numbers and word counts. |
| `lemmata export --zip out.zip [dir]` | Zips the project's source files, without hidden files, build output or the PDF. |
| `lemmata mcp [dir]` | Connects an assistant running in a terminal to the open Lemmata window for that project (needs *External MCP bridge* on; see [The AI assistant](#the-ai-assistant-optional)). |
| `lemmata export --arxiv out.zip [dir]` | Builds, then zips the files the build used plus the compiled bibliography, with comments removed, like Export for arXiv in the app. `--flatten` merges `\input` and `\include` files into the main file, `--keep-comments` keeps the comments, `--anyway` exports even if the build has errors. |

`dir` is the project folder and defaults to the current folder. `build`, `watch`, `lint`, `preflight`, `wordcount`, `bib`, `outline` and `export` take `--json` for machine-readable output. The exit status is 0 on success, 1 when a check finds problems or a build fails (`doctor` exits 1 when TeX is not ready), and 2 for a usage error such as an unknown option. For example, `lemmata lint --strict && lemmata bib --missing` fails a CI job on any warning or missing citation.

## Not in Lemmata

Lemmata is a local editor, so there is no real-time collaboration and no rich-text (visual) editor. To work with others, use review comments, Git and the History review. Open an issue if one of the missing features matters to you.
