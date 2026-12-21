//! The planner's verified plan as the picker's `Picked`, so both print the same way.

use anyhow::bail;
use chrono::NaiveDate;
use doc_packer_core::packs::Requirement;
use doc_packer_core::picker::{
    EXACT_COPY_MESSAGE, NEAR_COPY_MESSAGE, Offered, Picked, REJECT_DUPLICATE, REJECT_NOT_CHOSEN,
    Rejected, candidates, failed_check_rejection, is_near_copy, preferred_paths,
};
use doc_packer_core::rules::set::check_requirement;
use doc_packer_core::rules::{Check, Outcome, OwnerProfile};
use doc_packer_core::verify::{VerifiedItem, is_copied};

/// One requirement as the agent chose it. `chosen` is what Apply copies; the rest of what
/// the model listed is rejected. Status comes from verify; checks are re-run to list them.
pub(super) fn from_plan(
    req: &Requirement,
    item: &VerifiedItem,
    offered: &[Offered],
    as_of: NaiveDate,
    owner: &OwnerProfile,
) -> anyhow::Result<Picked> {
    // The planner sees one document per hash; show it under the copy the picker uses.
    let preferred = preferred_paths(
        offered
            .iter()
            .map(|o| (o.path.as_str(), o.candidate.hash.as_str())),
    );
    let mut chosen = Vec::new();
    // Files the model listed that Apply leaves out, and whether verify found them a copy.
    let mut left_out = Vec::new();
    for (i, hash) in item.hashes.iter().enumerate() {
        let found = preferred
            .get(hash)
            .and_then(|path| offered.iter().find(|o| &o.path == path));
        let Some(file) = found else {
            // `load_documents` and `classified_files` read the same rows, so this is a bug.
            bail!(
                "the plan for `{}` names a file that is not classified",
                req.id
            );
        };
        // A hash the model listed twice is one file: shown once.
        let seen = chosen.iter().any(|c: &Offered| c.path == file.path)
            || left_out
                .iter()
                .any(|(o, _): &(Offered, bool)| o.path == file.path);
        if seen {
            continue;
        }
        let n = i + 1;
        if is_copied(item, n) {
            chosen.push(file.clone());
        } else {
            left_out.push((file.clone(), is_listed_copy(item, n)));
        }
    }

    let checked = check_requirement(req, &candidates(&chosen), as_of, owner);
    let mut set_checks = checked.set_results;
    // Verify also checks `most_recent` against files the model left out; show that finding
    // so the checks agree with the status.
    for warning in item.warnings.iter().filter(|w| w.file.is_none()) {
        for result in set_checks.iter_mut() {
            if result.check.name() == warning.check && result.outcome == Outcome::Pass {
                result.outcome = warning.outcome;
                result.reason = warning.reason.clone();
            }
        }
    }

    let listed: Vec<Offered> = left_out.iter().map(|(o, _)| o.clone()).collect();
    let listed_results = check_requirement(req, &candidates(&listed), as_of, owner).per_candidate;
    let mut rejected = Vec::new();
    for ((o, copy), results) in left_out.into_iter().zip(listed_results) {
        let (code, message) = if copy {
            let exact = chosen.iter().any(|c| c.candidate.hash == o.candidate.hash);
            let message = if exact {
                EXACT_COPY_MESSAGE
            } else {
                NEAR_COPY_MESSAGE
            };
            (REJECT_DUPLICATE, message.to_string())
        } else if let Some(rejection) = failed_check_rejection(&results) {
            rejection
        } else {
            (
                REJECT_NOT_CHOSEN,
                "verify left it out of the pack".to_string(),
            )
        };
        rejected.push(Rejected {
            offered: o,
            results,
            code,
            message,
        });
    }

    let others: Vec<Offered> = offered
        .iter()
        .filter(|o| req.doc_types.contains(&o.candidate.fields.doc_type))
        .filter(|o| !chosen.iter().any(|c| c.path == o.path))
        .filter(|o| !listed.iter().any(|l| l.path == o.path))
        .cloned()
        .collect();
    let other_results = check_requirement(req, &candidates(&others), as_of, owner).per_candidate;
    for (o, results) in others.into_iter().zip(other_results) {
        let (code, message) = if item.hashes.contains(&o.candidate.hash) {
            (REJECT_DUPLICATE, EXACT_COPY_MESSAGE.to_string())
        } else if chosen.iter().any(|c| is_near_copy(c, &o)) {
            (REJECT_DUPLICATE, NEAR_COPY_MESSAGE.to_string())
        } else if let Some(rejection) = failed_check_rejection(&results) {
            rejection
        } else {
            (
                REJECT_NOT_CHOSEN,
                "the planner did not choose it".to_string(),
            )
        };
        rejected.push(Rejected {
            offered: o,
            results,
            code,
            message,
        });
    }
    rejected.sort_by(|a, b| a.offered.path.cmp(&b.offered.path));

    Ok(Picked {
        status: item.status,
        set_checks,
        chosen: chosen.into_iter().zip(checked.per_candidate).collect(),
        rejected,
        rationale: item.rationale.clone(),
    })
}

/// True if verify left file `n` out as a copy of another file in the slot.
fn is_listed_copy(item: &VerifiedItem, n: usize) -> bool {
    item.warnings
        .iter()
        .any(|w| w.file == Some(n) && w.check == Check::NoDuplicateFiles.name())
}
