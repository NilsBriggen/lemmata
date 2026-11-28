//! In-editor Git conflict marker scanner and single-edit resolver (`OV-4`).
//!
//! Recognizes strict column-0 7-character Git conflict markers (`<<<<<<< `, optional diff3
//! `||||||| `, `=======`, `>>>>>>> `) while skipping multi-line verbatim environments via
//! [`lemmata_project::CodeScanner`]. Resolution helpers are disabled whenever any marker is
//! unbalanced so malformed conflict regions never silently corrupt a file.

use lemmata_project::CodeScanner;

/// One well-formed Git conflict region in a text document.
///
/// Line numbers (`start_line`, `base_line`, `sep_line`, `end_line`) are 0-based, matching
/// [`crate::editor::buffer::Doc`]. Byte and char ranges cover the entire conflict block from
/// column 0 of `<<<<<<<` through the end of the `>>>>>>>` line (including its trailing `\n`,
/// if present).
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictBlock {
    pub start_line: usize,
    pub base_line: Option<usize>,
    pub sep_line: usize,
    pub end_line: usize,
    pub ours_label: String,
    pub theirs_label: String,
    pub byte_from: usize,
    pub byte_to: usize,
    pub char_from: usize,
    pub char_to: usize,
}

/// Result of scanning a document for Git conflict markers.
#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanResult {
    pub blocks: Vec<ConflictBlock>,
    /// True when any conflict marker is unclosed, stray, nested, duplicated, or out of order.
    /// Resolution actions must be disabled when `unbalanced` is true.
    pub unbalanced: bool,
}

#[allow(dead_code)]
impl ScanResult {
    /// Whether one-click conflict resolution is safe to enable for this scan.
    pub fn can_resolve(&self) -> bool {
        !self.unbalanced && !self.blocks.is_empty()
    }

    /// True when the document has neither valid conflict blocks nor unbalanced markers.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && !self.unbalanced
    }
}

/// Which side(s) of a conflict block to keep when resolving.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Ours,
    Theirs,
    Both,
}

/// Context-aware button labels for `(ours, theirs)` given Git's active `operation`
/// (`Some("merge")`, `Some("rebase")`, or fallback).
///
/// During `git rebase`, Git swaps the semantic roles of HEAD (upstream) and the replayed commit
/// (the user's own commit), so labeling must reflect `repo.operation` (`OV-4`).
#[allow(dead_code)]
pub fn button_labels(operation: Option<&str>) -> (&'static str, &'static str) {
    match operation {
        Some("merge") => ("Keep mine (HEAD)", "Keep theirs"),
        Some("rebase") => ("Keep upstream (HEAD)", "Keep my commit"),
        _ => ("Keep top", "Keep bottom"),
    }
}

enum Marker<'a> {
    Start(&'a str),
    Base,
    Sep,
    End(&'a str),
}

/// Matches strict column-0 7-character Git conflict markers on a line stripped of `\r`/`\n`.
fn parse_marker(line: &str) -> Option<Marker<'_>> {
    if line == "<<<<<<<" {
        Some(Marker::Start(""))
    } else if let Some(rest) = line.strip_prefix("<<<<<<< ") {
        Some(Marker::Start(rest.trim()))
    } else if line == "|||||||" || line.starts_with("||||||| ") {
        Some(Marker::Base)
    } else if line == "=======" {
        Some(Marker::Sep)
    } else if line == ">>>>>>>" {
        Some(Marker::End(""))
    } else {
        line.strip_prefix(">>>>>>> ")
            .map(|rest| Marker::End(rest.trim()))
    }
}

struct OpenBlock {
    start_line: usize,
    base_line: Option<usize>,
    sep_line: Option<usize>,
    ours_label: String,
    byte_from: usize,
    char_from: usize,
}

/// Scans `text` for strict column-0 Git conflict markers, skipping verbatim environments via
/// [`lemmata_project::CodeScanner`].
#[allow(dead_code)]
pub fn scan(text: &str) -> ScanResult {
    let mut scanner = CodeScanner::default();
    let mut blocks = Vec::new();
    let mut unbalanced = false;
    let mut open: Option<OpenBlock> = None;

    let mut byte_pos = 0usize;
    let mut char_pos = 0usize;

    for (line_no, piece) in text.split_inclusive('\n').enumerate() {
        let piece_bytes = piece.len();
        let piece_chars = piece.chars().count();
        let next_byte = byte_pos + piece_bytes;
        let next_char = char_pos + piece_chars;

        let line = piece
            .strip_suffix('\n')
            .unwrap_or(piece)
            .strip_suffix('\r')
            .unwrap_or_else(|| piece.strip_suffix('\n').unwrap_or(piece));

        let in_verbatim = scanner.in_verbatim();
        let marker = if in_verbatim {
            None
        } else {
            parse_marker(line)
        };

        match marker {
            Some(Marker::Start(label)) => {
                if open.is_some() {
                    unbalanced = true;
                }
                open = Some(OpenBlock {
                    start_line: line_no,
                    base_line: None,
                    sep_line: None,
                    ours_label: label.to_owned(),
                    byte_from: byte_pos,
                    char_from: char_pos,
                });
            }
            Some(Marker::Base) => {
                if let Some(cur) = &mut open
                    && cur.base_line.is_none()
                    && cur.sep_line.is_none()
                {
                    cur.base_line = Some(line_no);
                } else {
                    unbalanced = true;
                }
            }
            Some(Marker::Sep) => {
                if let Some(cur) = &mut open
                    && cur.sep_line.is_none()
                {
                    cur.sep_line = Some(line_no);
                } else {
                    unbalanced = true;
                }
            }
            Some(Marker::End(label)) => {
                if let Some(cur) = open.take() {
                    if let Some(sep_line) = cur.sep_line {
                        blocks.push(ConflictBlock {
                            start_line: cur.start_line,
                            base_line: cur.base_line,
                            sep_line,
                            end_line: line_no,
                            ours_label: cur.ours_label,
                            theirs_label: label.to_owned(),
                            byte_from: cur.byte_from,
                            byte_to: next_byte,
                            char_from: cur.char_from,
                            char_to: next_char,
                        });
                    } else {
                        unbalanced = true;
                    }
                } else {
                    unbalanced = true;
                }
            }
            None => {
                let _ = scanner.comment_start(line);
            }
        }

        byte_pos = next_byte;
        char_pos = next_char;
    }

    if open.is_some() {
        unbalanced = true;
    }

    ScanResult { blocks, unbalanced }
}

/// Returns the exact replacement string for `block.char_from..block.char_to` (suitable as a
/// single undoable edit in [`crate::editor::buffer::Doc`]).
///
/// For diff3 blocks (`|||||||`), the common-ancestor section between `base_line` and `sep_line`
/// is excluded from `Ours`, `Theirs`, and `Both`.
#[allow(dead_code)]
pub fn resolve_replacement(text: &str, block: &ConflictBlock, choice: ConflictChoice) -> String {
    let Some(slice) = text.get(block.byte_from..block.byte_to) else {
        return String::new();
    };
    let ours_end = block.base_line.unwrap_or(block.sep_line);
    let mut ours = String::new();
    let mut theirs = String::new();
    for (offset, piece) in slice.split_inclusive('\n').enumerate() {
        let line_no = block.start_line + offset;
        if line_no > block.start_line && line_no < ours_end {
            ours.push_str(piece);
        } else if line_no > block.sep_line && line_no < block.end_line {
            theirs.push_str(piece);
        }
    }
    match choice {
        ConflictChoice::Ours => ours,
        ConflictChoice::Theirs => theirs,
        ConflictChoice::Both => {
            ours.push_str(&theirs);
            ours
        }
    }
}

/// Computes `(char_from, char_to, replacement)` for resolving `scan.blocks[block_idx]`, returning
/// `None` whenever `scan.unbalanced` is true or `block_idx` is out of range (`OV-4`).
#[allow(dead_code)]
pub fn resolve_edit(
    text: &str,
    scan: &ScanResult,
    block_idx: usize,
    choice: ConflictChoice,
) -> Option<(usize, usize, String)> {
    if scan.unbalanced {
        return None;
    }
    let block = scan.blocks.get(block_idx)?;
    Some((
        block.char_from,
        block.char_to,
        resolve_replacement(text, block, choice),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::buffer::{Change, ChangeSet, Doc, EditKind, Selection};

    #[test]
    fn button_labels_reflect_merge_rebase_and_fallback() {
        assert_eq!(
            button_labels(Some("merge")),
            ("Keep mine (HEAD)", "Keep theirs")
        );
        assert_eq!(
            button_labels(Some("rebase")),
            ("Keep upstream (HEAD)", "Keep my commit")
        );
        assert_eq!(button_labels(None), ("Keep top", "Keep bottom"));
        assert_eq!(
            button_labels(Some("cherry-pick")),
            ("Keep top", "Keep bottom")
        );
    }

    #[test]
    fn scans_and_resolves_standard_two_way_conflict_as_single_undoable_edit() {
        let src =
            "intro α\n<<<<<<< HEAD\nours line\n=======\ntheirs line\n>>>>>>> feature\noutro\n";
        let res = scan(src);
        assert!(!res.unbalanced);
        assert!(res.can_resolve());
        assert_eq!(res.blocks.len(), 1);
        let b = &res.blocks[0];
        assert_eq!(b.start_line, 1);
        assert_eq!(b.base_line, None);
        assert_eq!(b.sep_line, 3);
        assert_eq!(b.end_line, 5);
        assert_eq!(b.ours_label, "HEAD");
        assert_eq!(b.theirs_label, "feature");
        // Verify UTF-8 byte vs char offsets differ because of `α` (2 bytes, 1 char).
        assert_eq!(b.byte_from, "intro α\n".len());
        assert_eq!(b.char_from, "intro α\n".chars().count());
        assert_eq!(
            &src[b.byte_from..b.byte_to],
            "<<<<<<< HEAD\nours line\n=======\ntheirs line\n>>>>>>> feature\n"
        );

        // Apply each choice to a real Doc and verify single-step undo restores exact source.
        for (choice, expected) in [
            (ConflictChoice::Ours, "intro α\nours line\noutro\n"),
            (ConflictChoice::Theirs, "intro α\ntheirs line\noutro\n"),
            (
                ConflictChoice::Both,
                "intro α\nours line\ntheirs line\noutro\n",
            ),
        ] {
            let mut doc = Doc::new(src);
            let (from, to, insert) = resolve_edit(src, &res, 0, choice).unwrap();
            let cs = ChangeSet::new(vec![Change { from, to, insert }]);
            doc.apply(cs, Selection::cursor(from), EditKind::Other);
            assert_eq!(doc.text(), expected);
            assert!(doc.undo(), "resolution must be a single undoable edit");
            assert_eq!(doc.text(), src);
        }
    }

    #[test]
    fn scans_and_resolves_diff3_excluding_common_ancestor() {
        let src = "\
<<<<<<< HEAD
mine 1
mine 2
||||||| merged common ancestors
ancestor line
=======
incoming
>>>>>>> branch-x
";
        let res = scan(src);
        assert!(!res.unbalanced);
        assert_eq!(res.blocks.len(), 1);
        let b = &res.blocks[0];
        assert_eq!(b.start_line, 0);
        assert_eq!(b.base_line, Some(3));
        assert_eq!(b.sep_line, 5);
        assert_eq!(b.end_line, 7);
        assert_eq!(
            resolve_replacement(src, b, ConflictChoice::Ours),
            "mine 1\nmine 2\n"
        );
        assert_eq!(
            resolve_replacement(src, b, ConflictChoice::Theirs),
            "incoming\n"
        );
        assert_eq!(
            resolve_replacement(src, b, ConflictChoice::Both),
            "mine 1\nmine 2\nincoming\n"
        );
    }

    #[test]
    fn skips_conflict_markers_inside_verbatim_environments_via_code_scanner() {
        let src = "\
\\begin{verbatim}
<<<<<<< HEAD
fake ours
=======
fake theirs
>>>>>>> branch
\\end{verbatim}
\\begin{lstlisting}
<<<<<<< not a real conflict
\\end{lstlisting}
\\begin{minted}{diff}
=======
>>>>>>> end
\\end{minted}
% \\begin{verbatim}
<<<<<<< HEAD
real ours
=======
real theirs
>>>>>>> branch
";
        let res = scan(src);
        assert!(
            !res.unbalanced,
            "verbatim fake markers must not mark unbalanced"
        );
        assert_eq!(res.blocks.len(), 1);
        let b = &res.blocks[0];
        assert_eq!(b.start_line, 15);
        assert_eq!(
            resolve_replacement(src, b, ConflictChoice::Ours),
            "real ours\n"
        );
        assert_eq!(
            resolve_replacement(src, b, ConflictChoice::Theirs),
            "real theirs\n"
        );
    }

    #[test]
    fn enforces_strict_col0_and_exact_7_char_markers() {
        let src = concat!(
            "  <<<<<<< HEAD\n",
            "<<<<<<<< HEAD\n",
            "<<<<<<<nospace\n",
            "========\n",
            "======= trailing\n",
            ">>>>>>>nospace\n",
            ">>>>>>>> branch\n",
        );
        let res = scan(src);
        assert!(res.is_empty());
        assert!(!res.unbalanced);
        assert!(res.blocks.is_empty());
    }

    #[test]
    fn flags_unbalanced_markers_and_disables_resolution() {
        // Unclosed block at EOF.
        let unclosed = "<<<<<<< HEAD\nours\n=======\ntheirs\n";
        let r1 = scan(unclosed);
        assert!(r1.unbalanced);
        assert!(!r1.can_resolve());

        // Stray separator.
        let stray = "hello\n=======\nworld\n";
        assert!(scan(stray).unbalanced);

        // Nested start marker.
        let nested = "<<<<<<< A\n<<<<<<< B\nx\n=======\ny\n>>>>>>> B\n=======\nz\n>>>>>>> A\n";
        let r_nested = scan(nested);
        assert!(r_nested.unbalanced);
        assert!(!r_nested.can_resolve());
        assert!(resolve_edit(nested, &r_nested, 0, ConflictChoice::Ours).is_none());

        // End before separator.
        let no_sep = "<<<<<<< HEAD\nours\n>>>>>>> other\n";
        assert!(scan(no_sep).unbalanced);

        // Duplicate separator.
        let dup_sep = "<<<<<<< HEAD\na\n=======\nb\n=======\nc\n>>>>>>> other\n";
        assert!(scan(dup_sep).unbalanced);

        // Base marker after separator.
        let late_base = "<<<<<<< HEAD\na\n=======\n||||||| base\nb\n>>>>>>> other\n";
        assert!(scan(late_base).unbalanced);

        // One valid block plus a stray marker disables resolution for the whole scan.
        let mixed = "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> other\n>>>>>>> stray\n";
        let r_mixed = scan(mixed);
        assert_eq!(r_mixed.blocks.len(), 1);
        assert!(r_mixed.unbalanced);
        assert!(!r_mixed.can_resolve());
        assert!(resolve_edit(mixed, &r_mixed, 0, ConflictChoice::Ours).is_none());
    }

    #[test]
    fn handles_crlf_empty_sides_and_eof_without_trailing_newline() {
        let crlf = "a\r\n<<<<<<< HEAD\r\n=======\r\nb\r\n>>>>>>> topic";
        let res = scan(crlf);
        assert!(!res.unbalanced);
        assert_eq!(res.blocks.len(), 1);
        let b = &res.blocks[0];
        assert_eq!(resolve_replacement(crlf, b, ConflictChoice::Ours), "");
        assert_eq!(
            resolve_replacement(crlf, b, ConflictChoice::Theirs),
            "b\r\n"
        );
        assert_eq!(resolve_replacement(crlf, b, ConflictChoice::Both), "b\r\n");
    }
}
