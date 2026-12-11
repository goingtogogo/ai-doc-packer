//! The planner's verified plan as the picker's `Picked`, so both print the same way.

use aidm_core::packs::Requirement;
use aidm_core::picker::{
    EXACT_COPY_MESSAGE, NEAR_COPY_MESSAGE, Offered, Picked, REJECT_DUPLICATE, REJECT_NOT_CHOSEN,
    Rejected, candidates, failed_check_rejection, is_near_copy, preferred_paths,
};
use aidm_core::rules::set::check_requirement;
use aidm_core::rules::{Outcome, OwnerProfile};
use aidm_core::verify::VerifiedItem;
use anyhow::bail;
use chrono::NaiveDate;

/// One requirement as the agent chose it. Status comes from verify alone; checks are
/// re-run only to list them in full.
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
    for hash in &item.hashes {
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
        chosen.push(file.clone());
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

    let others: Vec<Offered> = offered
        .iter()
        .filter(|o| req.doc_types.contains(&o.candidate.fields.doc_type))
        .filter(|o| !chosen.iter().any(|c| c.path == o.path))
        .cloned()
        .collect();
    let other_results = check_requirement(req, &candidates(&others), as_of, owner).per_candidate;
    let mut rejected = Vec::new();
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
