//! Unresolved `\ref`-family commands (`\ref`, `\pageref`, `\eqref`, `\cref`…) and `\cite`s.

use crate::Ctx;
use crate::report::{CheckId, Item, Status, push_findings};
use lemmata_project::symbols::{self, Kind, Role};
use std::collections::HashSet;

pub(crate) fn check(ctx: &Ctx, out: &mut Vec<Item>) {
    let occurrences = symbols::scan(ctx.project);
    let defined: HashSet<&str> = occurrences
        .iter()
        .filter(|o| o.kind == Kind::Label && o.role == Role::Def)
        .map(|o| o.name.as_str())
        .collect();
    // The scan misses labels a macro makes. When the build is current, its own "undefined"
    // warnings decide; without that, the scan alone does.
    let confirmed = ctx.build.undefined_labels();
    let missing_cites: HashSet<String> = lemmata_bib::bibitem::missing_keys(ctx.project)
        .into_iter()
        .collect();

    let mut seen: HashSet<(bool, &str)> = HashSet::new();
    let (mut refs, mut cites) = (Vec::new(), Vec::new());
    for o in occurrences.iter().filter(|o| o.role == Role::Use) {
        if o.name == "*" || !seen.insert((o.kind == Kind::Cite, o.name.as_str())) {
            continue;
        }
        match o.kind {
            Kind::Label => {
                let unresolved = !defined.contains(o.name.as_str())
                    && confirmed
                        .as_ref()
                        .is_none_or(|c| c.contains(o.name.as_str()));
                if unresolved {
                    refs.push(
                        Item::new(
                            CheckId::UnresolvedRefs,
                            Status::Fail,
                            format!("Reference to label `{}`, which is never defined", o.name),
                        )
                        .at(&o.file, Some(o.line))
                        .hint("Check the spelling, or add a \\label with this name."),
                    );
                }
            }
            Kind::Cite => {
                if missing_cites.contains(&o.name) {
                    cites.push(
                        Item::new(
                            CheckId::UnresolvedCites,
                            Status::Fail,
                            format!("Citation `{}` is in no .bib file", o.name),
                        )
                        .at(&o.file, Some(o.line))
                        .hint("Check the spelling, or add the entry to a .bib file."),
                    );
                }
            }
        }
    }
    push_findings(out, CheckId::UnresolvedRefs, Status::Fail, refs, || {
        "Every \\ref, \\pageref and \\eqref points at a defined label".into()
    });
    push_findings(out, CheckId::UnresolvedCites, Status::Fail, cites, || {
        "Every \\cite key is defined".into()
    });
}
