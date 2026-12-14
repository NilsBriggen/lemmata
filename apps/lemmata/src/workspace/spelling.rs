//! Spelling and grammar state shared by the editors: the active checkers, the language last
//! asked for, and the queue of paragraphs waiting for LanguageTool.

use std::collections::HashSet;

/// Everything the spell checker and grammar checker keep between frames.
#[derive(Default)]
pub struct Spelling {
    /// Spelling and grammar, shared by the editors.
    pub(crate) checks: crate::writing::Checks,
    /// The spell-check language last asked for, with the project's words then.
    pub(super) spell_asked: Option<(String, Vec<String>)>,
    /// The open file's `% !TeX spellcheck`, and the (path, text version) it came from.
    pub(super) spell_magic: Option<((String, u64), Option<String>)>,
    /// Languages whose missing dictionary was offered this session.
    pub(super) dictionaries_offered: HashSet<String>,
    /// Paragraphs waiting for LanguageTool, and how many requests are out.
    pub(super) grammar_queue: Vec<String>,
    pub(super) grammar_out: usize,
}
