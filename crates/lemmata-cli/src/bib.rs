//! `lemmata bib`: the project's bibliography, with unused and missing keys.

use crate::open;
use lemmata_bib::manage::{Library, ManagedEntry};
use lemmata_project::{Entry, Project};
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Unused,
    Missing,
}

impl Filter {
    pub fn from_flags(unused: bool, missing: bool) -> Filter {
        match (unused, missing) {
            (_, true) => Filter::Missing,
            (true, _) => Filter::Unused,
            _ => Filter::All,
        }
    }
}

/// Prints the chosen list and returns whether it is free of problems.
/// Only `Missing` counts as a problem: an unused entry is a tidying chore.
pub fn run(dir: &Path, filter: Filter, json: bool) -> anyhow::Result<bool> {
    let project = open(dir)?;
    if filter == Filter::Missing {
        let missing = missing_keys(&project);
        if json {
            println!("{}", serde_json::to_string_pretty(&missing)?);
        } else {
            for key in &missing {
                println!("{}", crate::plain(key));
            }
        }
        return Ok(missing.is_empty());
    }

    let files = lemmata_bib::bib_files(&project);
    let cited = lemmata_bib::cited_keys(&project);
    let lib: Library = lemmata_bib::manage::library(&project.root, project.trusted, &files, &cited);
    let entries: Vec<&ManagedEntry> = lib
        .entries
        .iter()
        .filter(|e| filter == Filter::All || !e.cited)
        .collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else {
        for e in &entries {
            println!(
                "{:<28} {:<4}  {}  ({}:{})",
                crate::plain(&e.entry.key),
                crate::plain(&e.entry.year),
                crate::plain(&e.entry.title),
                crate::plain(&e.entry.file),
                e.line
            );
        }
    }
    Ok(true)
}

/// Keys the .tex files cite but neither a .bib file, a hand-written
/// `thebibliography` (`\bibitem`), nor a compiled `.bbl` defines.
pub fn missing_keys(project: &Project) -> Vec<String> {
    let files = lemmata_bib::bib_files(project);
    let cited = lemmata_bib::cited_keys(project);
    let own = bibitem_keys(project);
    lemmata_bib::manage::library(&project.root, project.trusted, &files, &cited)
        .missing
        .into_iter()
        .filter(|k| !own.contains(k))
        .collect()
}

/// Keys written as `\bibitem[label]{key}` in the project's `.tex` files or in compiled `.bbl`
/// files (including biblatex `\entry{key}{type}{...}` blocks).
fn bibitem_keys(project: &Project) -> HashSet<String> {
    fn tex(entries: &[Entry], out: &mut Vec<String>) {
        for e in entries {
            if e.is_dir {
                tex(&e.children, out);
            } else if Path::new(&e.path)
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("tex") || x.eq_ignore_ascii_case("bbl"))
            {
                out.push(e.path.clone());
            }
        }
    }
    let mut files = Vec::new();
    tex(
        &lemmata_project::tree_with_trust(&project.root, &project.config.outdir, project.trusted),
        &mut files,
    );
    let mut paths: Vec<std::path::PathBuf> =
        files.into_iter().map(|f| project.root.join(f)).collect();
    // Also check the compiled `.bbl` in the build output directory.
    let stem = project.main.file_stem().unwrap_or_default();
    let mut bbl_name = stem.to_os_string();
    bbl_name.push(".bbl");
    let built_bbl = project.outdir_abs().join(bbl_name);
    if built_bbl.is_file() {
        paths.push(built_bbl);
    }

    let mut keys = HashSet::new();
    for path in paths {
        if !lemmata_env::fs::may_read(&project.root, project.trusted, &path) {
            continue;
        }
        let Ok(text) = lemmata_env::fs::read_text(&path) else {
            continue;
        };
        let is_bbl = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("bbl"));
        extract_bibitem_keys(&text, is_bbl, &mut keys);
    }
    keys
}

/// True when the backslash at `pos` is preceded by an odd number of backslashes (e.g. `\\bibitem`
/// is a line break followed by literal text, not `\bibitem`).
fn is_escaped_backslash(bytes: &[u8], pos: usize) -> bool {
    bytes[..pos]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 1
}

/// Scans past a balanced LaTeX optional argument `[...]` starting right after the opening `[`.
/// Tracks nested `{...}` (which protect inner brackets) and nested `[...]`, as well as `\`
/// escapes, returning the remaining slice immediately after the matching `]`.
fn skip_balanced_brackets(s: &str) -> Option<&str> {
    let mut bracket_depth: usize = 1;
    let mut brace_depth: usize = 0;
    let mut chars = s.char_indices();
    while let Some((i, ch)) = chars.next() {
        match ch {
            '\\' => {
                // Skip the escaped character (`\[`, `\]`, `\{`, `\}`, `\\`, etc.).
                let _ = chars.next();
            }
            '{' => brace_depth += 1,
            '}' => brace_depth = brace_depth.saturating_sub(1),
            '[' if brace_depth == 0 => bracket_depth += 1,
            ']' if brace_depth == 0 => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    return Some(&s[i + 1..]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Extracts citation keys from `\bibitem[...]{key}` (and `\entry{key}` in `.bbl` files) after
/// masking comments and verbatim environments via `CodeScanner`.
fn extract_bibitem_keys(text: &str, is_bbl: bool, keys: &mut HashSet<String>) {
    let mut scanner = lemmata_project::CodeScanner::default();
    let code = text
        .lines()
        .map(|line| scanner.mask_line(line).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    let bytes = code.as_bytes();

    let mut offset = 0;
    while let Some(rel) = code[offset..].find("\\bibitem") {
        let abs = offset + rel;
        let cmd_end = abs + "\\bibitem".len();
        offset = cmd_end;
        // Reject escaped `\\bibitem` and longer control sequences such as `\bibitemsep` (`BUG-183`).
        if is_escaped_backslash(bytes, abs)
            || bytes.get(cmd_end).is_some_and(u8::is_ascii_alphabetic)
        {
            continue;
        }
        let mut after = code[cmd_end..].trim_start();
        if let Some(opt) = after.strip_prefix('[') {
            let Some(rest_after_opt) = skip_balanced_brackets(opt) else {
                continue;
            };
            after = rest_after_opt.trim_start();
        }
        if let Some((key, _)) = after.strip_prefix('{').and_then(|a| a.split_once('}')) {
            let key = key.trim();
            if !key.is_empty() {
                keys.insert(key.to_string());
            }
        }
    }

    if is_bbl {
        let mut offset = 0;
        while let Some(rel) = code[offset..].find("\\entry{") {
            let abs = offset + rel;
            let key_start = abs + "\\entry{".len();
            offset = key_start;
            if is_escaped_backslash(bytes, abs) {
                continue;
            }
            if let Some((key, _)) = code[key_start..].split_once('}') {
                let key = key.trim();
                if !key.is_empty() {
                    keys.insert(key.to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bibitem_keys_handles_nested_brackets_and_command_boundaries() {
        let tex = r#"
\bibitem{plain} Plain item
\bibitem[{[1]}]{knuth1984} Braced bracket label
\bibitem[{\cite[p.~1]{a}}]{nested_cite} Nested cite in braced optional arg
\bibitem[\cite[p.~1]{a}]{nested_bare} Nested bracket without outer braces
\bibitem[{a]b}]{unbalanced_in_braces} Unbalanced bracket inside braces
\bibitem[Author \[2020\]]{escaped_brackets} Escaped brackets
\bibitem[{Multi,
  Line [2021]}]%
  {multiline_key} Multiline optional arg
\bibitemsep{10pt}
\bibitemindent{2em}
line break \\bibitem{not_a_bibitem}
% \bibitem{commented}
\bibitem[unclosed{should_not_match}
"#;
        let mut keys = HashSet::new();
        extract_bibitem_keys(tex, false, &mut keys);
        let expected: HashSet<String> = [
            "plain",
            "knuth1984",
            "nested_cite",
            "nested_bare",
            "unbalanced_in_braces",
            "escaped_brackets",
            "multiline_key",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(keys, expected);

        let bbl = "\\entry{biblatex_key}{article}{}\n\\\\entry{not_an_entry}{article}{}\n";
        let mut bbl_keys = HashSet::new();
        extract_bibitem_keys(bbl, true, &mut bbl_keys);
        assert_eq!(bbl_keys, HashSet::from(["biblatex_key".to_string()]));
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_missing_keys_ignores_external_symlinks() {
        let proj = crate::test_support::tempdir().unwrap();
        let outside = crate::test_support::tempdir().unwrap();
        std::fs::write(
            outside.path().join("secret.bib"),
            "@misc{extbib, title={Secret}}\n",
        )
        .unwrap();
        std::fs::write(
            outside.path().join("secret.bbl"),
            "\\bibitem{extbbl} External\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.bib"),
            proj.path().join("refs.bib"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.bbl"),
            proj.path().join("main.bbl"),
        )
        .unwrap();
        std::fs::write(
            proj.path().join("main.tex"),
            "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\cite{extbib, extbbl}\n\\end{document}\n",
        )
        .unwrap();

        let mut p = Project::open(proj.path()).unwrap();
        assert!(!p.trusted);
        assert_eq!(missing_keys(&p), vec!["extbib", "extbbl"]);

        p.trusted = true;
        assert!(missing_keys(&p).is_empty());
    }
}
