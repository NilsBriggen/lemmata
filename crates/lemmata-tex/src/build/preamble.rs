use super::*;

/// TeX code that runs before the main file: draft mode, `minted` `outputdir` (when `shell_escape`
/// is on and no `outputdir=` is set across the `\input`-traversed preamble), and `\includeonly`.
pub fn pretex(project: &Project) -> String {
    match MEMO.try_with(|m| m.borrow_mut().pretex(project)) {
        Ok(p) => p,
        Err(_) => pretex_with(project, &mut BuildMemo::default()),
    }
}

pub fn pretex_with(project: &Project, memo: &mut BuildMemo) -> String {
    let c = &project.config;
    let mut pre = String::new();
    if c.draft {
        pre.push_str("\\PassOptionsToPackage{draft}{graphicx}");
    }
    if c.shell_escape
        && let Some(outdir_opt) = minted_outputdir_option(project, memo)
    {
        pre.push_str(&format!(
            "\\PassOptionsToPackage{{outputdir={outdir_opt}}}{{minted}}"
        ));
    }
    let names = c.include_only_names();
    if !names.is_empty() {
        pre.push_str(&format!("\\includeonly{{{}}}", names.join(",")));
    }
    pre
}

pub fn minted_outputdir_option(project: &Project, memo: &mut BuildMemo) -> Option<String> {
    // Avoid injecting pretex (which wraps `\input{<main>}`) when `main` holds TeX-active chars;
    // `TEXMF_OUTPUT_DIRECTORY` still covers minted v3 without refusing the build.
    if main_has_tex_active_chars(&project.main) {
        return None;
    }
    let outdir_fwd = project.config.outdir.replace('\\', "/");
    let trimmed = outdir_fwd.trim_end_matches('/');
    let safe_ascii = !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "._-/".contains(ch));
    if !safe_ascii {
        return None;
    }
    let state = memo.minted(project);
    (state.loads_minted && !state.has_outputdir).then(|| trimmed.to_string())
}

#[derive(Default, Clone, Copy)]
pub struct MintedPreamble {
    loads_minted: bool,
    has_outputdir: bool,
}

pub fn options_have_outputdir(opts: &str) -> bool {
    opts.split(',').any(|part| {
        part.trim_start()
            .strip_prefix("outputdir")
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    })
}

pub fn take_balanced(s: &str, open: char, close: char) -> Option<(&str, &str)> {
    let rest = s.trim_start();
    if !rest.starts_with(open) {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((&rest[open.len_utf8()..idx], &rest[idx + close.len_utf8()..]));
            }
        }
    }
    None
}

pub fn mask_tex_lines(text: &str) -> String {
    let mut scanner = lemmata_project::CodeScanner::default();
    text.lines()
        .map(|l| scanner.mask_line(l).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn preamble_slice_or_all(text: &str) -> &str {
    let mut offset = 0;
    let mut scanner = lemmata_project::CodeScanner::default();
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let code = scanner.mask_line(line);
        if let Some((pos, _)) = code.match_indices("\\begin{document}").find(|(pos, _)| {
            code.as_bytes()[..*pos]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count()
                % 2
                == 0
        }) {
            return &text[..offset + pos];
        }
        offset += raw.len();
    }
    text
}

/// Traverses `project.main`'s preamble (and `\input`/`\include`/`\import`/`\subimport`/local `.sty`
/// files up to depth 8, sandboxed via `read_project_text`) to check whether `minted` is loaded and
/// whether any `outputdir=` option is already provided (`BD-6`).
pub fn scan_minted_preamble(project: &Project) -> MintedPreamble {
    let Ok(main_text) = lemmata_env::fs::read_project_text(
        &project.root,
        project.trusted,
        &project.main,
        lemmata_env::fs::TEXT_LIMIT,
    ) else {
        return MintedPreamble::default();
    };
    let main_dir = project
        .main
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut seen = HashSet::new();
    seen.insert(project.main.clone());
    let mut state = MintedPreamble::default();

    fn walk(
        project: &Project,
        text: &str,
        base: &Path,
        main_dir: &Path,
        seen: &mut HashSet<PathBuf>,
        state: &mut MintedPreamble,
        depth: usize,
    ) {
        if depth > 8 {
            return;
        }
        let masked = mask_tex_lines(text);
        let bytes = masked.as_bytes();
        let clean_rel = |p: PathBuf| -> PathBuf {
            p.components()
                .filter(|c| !matches!(c, std::path::Component::CurDir))
                .collect()
        };
        let append_ext = |p: &Path, ext: &str| -> PathBuf {
            let mut s = p.as_os_str().to_os_string();
            s.push(".");
            s.push(ext);
            PathBuf::from(s)
        };
        let read_if_file = |rel: &Path| -> Option<String> {
            lemmata_env::fs::read_project_text(
                &project.root,
                project.trusted,
                rel,
                lemmata_env::fs::TEXT_LIMIT,
            )
            .ok()
        };
        let mut i = 0;
        while let Some(rel_pos) = masked[i..].find('\\') {
            let bs = i + rel_pos;
            let preceding = bytes[..bs]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            if preceding % 2 == 1 {
                i = bs + 1;
                continue;
            }
            let rest = &masked[bs + 1..];
            let name_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
            let name = &rest[..name_len];
            let after = rest[name_len..].trim_start_matches('*');
            i = bs + 1 + name_len;

            match name {
                "documentclass" => {
                    let (opts, after_opts) = match take_balanced(after, '[', ']') {
                        Some((o, r)) => (Some(o), r),
                        None => (None, after),
                    };
                    if opts.is_some_and(options_have_outputdir) {
                        state.has_outputdir = true;
                    }
                    if let Some((cls, _)) = take_balanced(after_opts, '{', '}') {
                        let cls = cls.trim();
                        if !cls.is_empty() {
                            let raw = Path::new(cls);
                            let found = [main_dir.join(raw), raw.to_path_buf()]
                                .into_iter()
                                .map(clean_rel)
                                .find_map(|p| {
                                    let mut cands = Vec::with_capacity(2);
                                    if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("cls"))
                                    {
                                        cands.push(append_ext(&p, "cls"));
                                    }
                                    cands.push(p);
                                    cands
                                        .into_iter()
                                        .find_map(|c| read_if_file(&c).map(|body| (c, body)))
                                });
                            if let Some((child, body)) = found
                                && seen.insert(child.clone())
                            {
                                let next_base =
                                    child.parent().map(Path::to_path_buf).unwrap_or_default();
                                walk(project, &body, &next_base, main_dir, seen, state, depth + 1);
                            }
                        }
                    }
                }
                "tcbuselibrary" => {
                    if let Some((libs, _)) = take_balanced(after, '{', '}')
                        && libs.split(',').any(|l| l.trim() == "minted")
                    {
                        state.loads_minted = true;
                    }
                }
                "PassOptionsToPackage" => {
                    if let Some((opts, after_opts)) = take_balanced(after, '{', '}')
                        && let Some((pkgs, _)) = take_balanced(after_opts, '{', '}')
                        && pkgs.split(',').any(|p| p.trim() == "minted")
                        && options_have_outputdir(opts)
                    {
                        state.has_outputdir = true;
                    }
                }
                "usepackage" | "RequirePackage" => {
                    let (opts, after_opts) = match take_balanced(after, '[', ']') {
                        Some((o, r)) => (Some(o), r),
                        None => (None, after),
                    };
                    if let Some((pkgs, _)) = take_balanced(after_opts, '{', '}') {
                        for pkg in pkgs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            if pkg == "minted" {
                                state.loads_minted = true;
                                if opts.is_some_and(options_have_outputdir) {
                                    state.has_outputdir = true;
                                }
                                continue;
                            }
                            if pkg == "tcolorbox"
                                && opts.is_some_and(|o| {
                                    o.split(',').any(|part| part.trim() == "minted")
                                })
                            {
                                state.loads_minted = true;
                            }
                            let raw = Path::new(pkg);
                            let found = [main_dir.join(raw), raw.to_path_buf()]
                                .into_iter()
                                .map(clean_rel)
                                .find_map(|p| {
                                    let mut cands = Vec::with_capacity(2);
                                    if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("sty"))
                                    {
                                        cands.push(append_ext(&p, "sty"));
                                    }
                                    cands.push(p);
                                    cands
                                        .into_iter()
                                        .find_map(|c| read_if_file(&c).map(|body| (c, body)))
                                });
                            if let Some((child, body)) = found
                                && seen.insert(child.clone())
                            {
                                let next_base =
                                    child.parent().map(Path::to_path_buf).unwrap_or_default();
                                walk(project, &body, &next_base, main_dir, seen, state, depth + 1);
                            }
                        }
                    }
                }
                "input" | "include" | "import" | "subimport" => {
                    let target = if name == "import" || name == "subimport" {
                        take_balanced(after, '{', '}').and_then(|(dir, after_dir)| {
                            take_balanced(after_dir, '{', '}')
                                .map(|(file, _)| format!("{}{}", dir.trim(), file.trim()))
                        })
                    } else {
                        take_balanced(after, '{', '}').map(|(t, _)| t.trim().to_string())
                    };
                    let Some(target) = target.filter(|t| !t.is_empty()) else {
                        continue;
                    };
                    let raw = Path::new(&target);
                    let bases: [&Path; 3] = if name == "subimport" {
                        [base, main_dir, Path::new("")]
                    } else {
                        [main_dir, Path::new(""), base]
                    };
                    let found = bases
                        .into_iter()
                        .map(|b| clean_rel(b.join(raw)))
                        .find_map(|p| {
                            let mut cands = Vec::with_capacity(2);
                            if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("tex")) {
                                cands.push(append_ext(&p, "tex"));
                            }
                            cands.push(p);
                            cands
                                .into_iter()
                                .find_map(|c| read_if_file(&c).map(|body| (c, body)))
                        });
                    if let Some((child, body)) = found
                        && seen.insert(child.clone())
                    {
                        let next_base = child.parent().map(Path::to_path_buf).unwrap_or_default();
                        walk(project, &body, &next_base, main_dir, seen, state, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    walk(
        project,
        preamble_slice_or_all(&main_text),
        &main_dir,
        &main_dir,
        &mut seen,
        &mut state,
        0,
    );
    state
}
