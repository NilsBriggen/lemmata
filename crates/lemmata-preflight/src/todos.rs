//! `TODO`, `FIXME` and `XXX` comments, `\todo{…}` notes and `TODO` written into the text.

use crate::Ctx;
use crate::report::{CheckId, Item, push_findings};
use regex::Regex;
use std::sync::LazyLock;

/// A comment that starts with a marker: `% todo: …`, `%% FIXME`.
static COMMENT_LEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^%+\s*(?:todo|fixme|xxx)\b").unwrap());
/// An upper-case marker anywhere in a comment or in the text: `% see below, TODO`.
static LOUD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:TODO|FIXME)\b").unwrap());
/// The `todonotes` macro.
static TODO_MACRO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\todo(?:\[[^\]]*\])?\s*\{").unwrap());

/// A real command: an even number of backslashes before the one at `at` (`\\todo{` is a line
/// break and the word `todo`).
fn is_command(code: &str, at: usize) -> bool {
    code.as_bytes()[..at]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 0
}

fn snippet(text: &str) -> String {
    let text = text.trim();
    let mut short: String = text.chars().take(80).collect();
    if text.chars().count() > 80 {
        short.push('…');
    }
    short
}

pub(crate) fn check(ctx: &Ctx, out: &mut Vec<Item>) {
    let Some(status) = ctx.profile.todos.status() else {
        return;
    };
    let mut found = Vec::new();
    for source in ctx.sources.files.iter().filter(|s| s.is_tex) {
        for (i, line) in source.lines.iter().enumerate() {
            let in_comment = line
                .comment
                .as_deref()
                .filter(|c| COMMENT_LEAD.is_match(c) || LOUD.is_match(c));
            let in_code = LOUD.is_match(&line.code)
                || TODO_MACRO
                    .find_iter(&line.code)
                    .any(|m| is_command(&line.code, m.start()));
            let shown = match (in_comment, in_code) {
                (Some(c), _) => c,
                (None, true) => line.code.as_str(),
                (None, false) => continue,
            };
            found.push(
                Item::new(
                    CheckId::Todos,
                    status,
                    format!("Unfinished marker: {}", snippet(shown)),
                )
                .at(&source.rel, Some(i as u32 + 1)),
            );
        }
    }
    push_findings(out, CheckId::Todos, status, found, || {
        "No TODO or FIXME markers".into()
    });
}
