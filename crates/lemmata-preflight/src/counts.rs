//! Page and word counts against the profile's bounds.

use crate::Ctx;
use crate::build::Build;
use crate::report::{CheckId, Item, Status};
use lemmata_project::Project;
use std::path::Path;

/// The largest PDF read to count its pages when the log has no count.
const PDF_LIMIT: u64 = 128 << 20;

/// Pages of the last build: from TeX's log, else from the PDF itself.
pub(crate) fn pages(project: &Project, build: &Build) -> Option<u32> {
    if build.pages_in_log.is_some() {
        return build.pages_in_log;
    }
    let mut name = project.main.file_stem().unwrap_or_default().to_os_string();
    name.push(".pdf");
    let rel = Path::new(&project.config.outdir).join(name);
    let bytes =
        lemmata_env::fs::read_project_bytes(&project.root, project.trusted, &rel, PDF_LIMIT)
            .ok()?;
    count_pdf_pages(&bytes)
}

/// Counts `/Type /Page` objects. A PDF that packs its objects into object streams (most
/// modern ones) hides them from a byte scan, and then there is no answer.
pub(crate) fn count_pdf_pages(pdf: &[u8]) -> Option<u32> {
    if !pdf.starts_with(b"%PDF") || find(pdf, b"/ObjStm").is_some() {
        return None;
    }
    let mut count = 0u32;
    let mut at = 0;
    while let Some(i) = find(&pdf[at..], b"/Type") {
        let mut j = at + i + b"/Type".len();
        while pdf.get(j).is_some_and(u8::is_ascii_whitespace) {
            j += 1;
        }
        if pdf[j..].starts_with(b"/Page")
            && !pdf
                .get(j + b"/Page".len())
                .is_some_and(u8::is_ascii_alphanumeric)
        {
            count += 1;
        }
        at = j;
    }
    (count > 0).then_some(count)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub(crate) fn check_pages(ctx: &Ctx, pages: Option<u32>, out: &mut Vec<Item>) {
    let p = ctx.profile;
    if p.max_pages.is_none() && p.min_pages.is_none() {
        return;
    }
    let Some(pages) = pages else {
        out.push(
            Item::new(
                CheckId::Pages,
                Status::Warn,
                "The page count is unknown, so the page limit could not be checked",
            )
            .hint("Build the project first, or run `lemmata preflight --build`."),
        );
        return;
    };
    out.push(bound(
        CheckId::Pages,
        pages,
        p.min_pages,
        p.max_pages,
        "page",
        ctx.profile.name.as_str(),
    ));
}

pub(crate) fn check_words(ctx: &Ctx, words: u32, out: &mut Vec<Item>) {
    let p = ctx.profile;
    if p.max_words.is_none() && p.min_words.is_none() {
        return;
    }
    out.push(bound(
        CheckId::Words,
        words,
        p.min_words,
        p.max_words,
        "word",
        ctx.profile.name.as_str(),
    ));
}

fn bound(
    check: CheckId,
    n: u32,
    min: Option<u32>,
    max: Option<u32>,
    unit: &str,
    profile: &str,
) -> Item {
    let plural = |n: u32| if n == 1 { "" } else { "s" };
    if let Some(max) = max
        && n > max
    {
        return Item::new(
            check,
            Status::Fail,
            format!(
                "{n} {unit}{} is over the limit of {max} ({profile} profile)",
                plural(n)
            ),
        )
        .hint(format!(
            "Cut {} {unit}{}, or raise `max_{unit}s` under [preflight] in lemmata.toml if the venue allows more.",
            n - max,
            plural(n - max)
        ));
    }
    if let Some(min) = min
        && n < min
    {
        return Item::new(
            check,
            Status::Fail,
            format!(
                "{n} {unit}{} is under the minimum of {min} ({profile} profile)",
                plural(n)
            ),
        )
        .hint(format!(
            "Lower `min_{unit}s` under [preflight] in lemmata.toml if this is intended."
        ));
    }
    let range = match (min, max) {
        (Some(lo), Some(hi)) => format!("between {lo} and {hi}"),
        (None, Some(hi)) => format!("at most {hi}"),
        (Some(lo), None) => format!("at least {lo}"),
        (None, None) => String::new(),
    };
    Item::pass(check, format!("{n} {unit}{}, within {range}", plural(n)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_pages_are_counted_but_pages_trees_and_object_streams_are_not() {
        let pdf = b"%PDF-1.4\n1 0 obj<</Type /Pages /Count 2>>endobj\n2 0 obj<</Type/Page>>endobj\n3 0 obj<< /Type /Page /Parent 1 0 R>>endobj\n%%EOF";
        assert_eq!(count_pdf_pages(pdf), Some(2));
        let packed =
            b"%PDF-1.5\n4 0 obj<</Type/ObjStm>>stream\nendstream\n5 0 obj<</Type/Page>>endobj";
        assert_eq!(count_pdf_pages(packed), None);
        assert_eq!(count_pdf_pages(b"not a pdf /Type/Page"), None);
        assert_eq!(count_pdf_pages(b"%PDF-1.4\n"), None);
    }

    #[test]
    fn bounds_report_which_side_was_broken() {
        let id = CheckId::Pages;
        let over = bound(id, 9, None, Some(8), "page", "ieee");
        assert_eq!(over.status, Status::Fail);
        assert!(over.message.contains("9 pages") && over.message.contains("limit of 8"));
        assert!(over.hint.unwrap().contains("max_pages"));

        let under = bound(id, 1, Some(2), None, "page", "x");
        assert_eq!(under.status, Status::Fail);
        assert!(under.message.contains("1 page ") && under.message.contains("minimum of 2"));

        let edge = bound(id, 8, Some(8), Some(8), "page", "x");
        assert_eq!(edge.status, Status::Pass, "bounds are inclusive");
    }
}
