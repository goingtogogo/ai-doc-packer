//! Verify (spec §7.5): every rule re-runs on the model's plan, and an item's status comes
//! from rule results alone. Warnings may hold dates, so they never go in a trace.

use std::collections::HashMap;

use chrono::NaiveDate;

use crate::dupes::near_duplicate;
use crate::packs::{Pack, Requirement, Rule};
use crate::planner::{Plan, PlanDoc};
use crate::rules::set::{Candidate, check_requirement};
use crate::rules::{Check, Outcome, OwnerProfile, RuleResult, name_matches_owner};
use crate::types::DocumentFields;

/// How one requirement of the pack stands after verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemStatus {
    /// Every check passed.
    Ok,
    /// A required slot has none of the owner's documents of an accepted type: nothing
    /// was proposed, or only files of the wrong type or another person's.
    Missing,
    /// Files were proposed, but at least one check failed or could not be decided.
    Problem,
}

impl ItemStatus {
    /// The same words `aidm pack` uses for a slot's status.
    pub fn as_str(self) -> &'static str {
        match self {
            ItemStatus::Ok => "ok",
            ItemStatus::Missing => "missing",
            ItemStatus::Problem => "problem",
        }
    }

    /// Reads a stored status back; `None` for a word this version does not know.
    pub fn parse(text: &str) -> Option<ItemStatus> {
        match text {
            "ok" => Some(ItemStatus::Ok),
            "missing" => Some(ItemStatus::Missing),
            "problem" => Some(ItemStatus::Problem),
            _ => None,
        }
    }
}

/// One check that did not pass. Kept as plain data (the check's name, not `Check`) so a
/// saved plan reads back exactly as it was stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// As in `Check::name`: `not_expired`, `count`, `no_duplicate_files`, ...
    pub check: String,
    /// `Fail` or `Unknown`. Kept apart: an unknown result means the data was not found,
    /// so the UI asks the user instead of rejecting the file.
    pub outcome: Outcome,
    /// The rule's reason. May hold dates, never a name or path.
    pub reason: String,
    /// Which file of the item it is about, counted from 1 in `VerifiedItem::hashes`;
    /// `None` for a check on the set as a whole (count, duplicates, months covered).
    pub file: Option<usize>,
}

/// One requirement of the pack, as verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedItem {
    pub requirement_id: String,
    pub status: ItemStatus,
    /// The proposed files' hashes, in the model's order. Empty for a slot left empty.
    pub hashes: Vec<String>,
    /// The model's reason for its choice. `None` when the plan had no item for this
    /// requirement at all.
    pub rationale: Option<String>,
    pub warnings: Vec<Warning>,
}

/// A whole verified plan: one item per requirement, in the pack's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPlan {
    pub pack_id: String,
    pub as_of: NaiveDate,
    pub items: Vec<VerifiedItem>,
}

#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    /// The plan names a file not among the documents given: a caller bug. Names the
    /// requirement only, never the hash.
    #[error("the plan for requirement `{requirement_id}` names a document that is not indexed")]
    UnknownDocument { requirement_id: String },
}

/// Re-runs every rule of `pack` on `plan`, walking the pack's requirements so one the
/// plan left out still gets an item.
pub fn verify(
    pack: &Pack,
    plan: &Plan,
    documents: &[PlanDoc],
    as_of: NaiveDate,
    owner: &OwnerProfile,
) -> Result<VerifiedPlan, VerifyError> {
    let docs_by_hash: HashMap<&str, &PlanDoc> = documents
        .iter()
        .map(|doc| (doc.hash.as_str(), doc))
        .collect();

    let mut items = Vec::new();
    for req in &pack.requirements {
        let proposed = plan.items.iter().find(|item| item.requirement_id == req.id);
        let hashes = proposed.map(|item| item.hashes.clone()).unwrap_or_default();

        let mut candidates = Vec::new();
        for hash in &hashes {
            let Some(doc) = docs_by_hash.get(hash.as_str()) else {
                return Err(VerifyError::UnknownDocument {
                    requirement_id: req.id.clone(),
                });
            };
            candidates.push(Candidate {
                hash: hash.clone(),
                fields: doc.fields.clone(),
            });
        }

        let check = check_requirement(req, &candidates, as_of, owner);

        let mut warnings = Vec::new();
        for result in &check.set_results {
            push_warning(&mut warnings, result, None);
        }
        if req.rules.contains(&Rule::MostRecent)
            && let Some(warning) = newer_left_out(req, &candidates, documents, owner)
        {
            warnings.push(warning);
        }
        if let Some(warning) = near_copy_proposed(&hashes, &docs_by_hash) {
            warnings.push(warning);
        }
        // The owner's files of an accepted type: with none, the slot is missing, not a
        // problem, as in `aidm pack`. Another person's passport never fills the slot.
        let mut owner_files = 0;
        for (i, results) in check.per_candidate.iter().enumerate() {
            for result in results {
                push_warning(&mut warnings, result, Some(i + 1));
            }
            if is_owner_file(results) {
                owner_files += 1;
            }
        }

        let status = if !req.optional && owner_files == 0 {
            ItemStatus::Missing
        } else if warnings.is_empty() {
            ItemStatus::Ok
        } else {
            ItemStatus::Problem
        };

        items.push(VerifiedItem {
            requirement_id: req.id.clone(),
            status,
            hashes,
            rationale: proposed.map(|item| item.rationale.clone()),
            warnings,
        });
    }

    Ok(VerifiedPlan {
        pack_id: pack.id.clone(),
        as_of,
        items,
    })
}

/// Two files of one item holding the same document (scan, photo, re-save): the content
/// version of `no_duplicate_files`.
fn near_copy_proposed(
    hashes: &[String],
    docs_by_hash: &HashMap<&str, &PlanDoc>,
) -> Option<Warning> {
    let docs: Vec<Option<&&PlanDoc>> = hashes
        .iter()
        .map(|h| docs_by_hash.get(h.as_str()))
        .collect();
    for (j, later) in docs.iter().enumerate() {
        for (i, earlier) in docs[..j].iter().enumerate() {
            let (Some(a), Some(b)) = (earlier, later) else {
                continue;
            };
            if a.hash != b.hash && near_duplicate(&a.fields, &a.text, &b.fields, &b.text).is_some()
            {
                return Some(Warning {
                    check: Check::NoDuplicateFiles.name().to_string(),
                    outcome: Outcome::Fail,
                    reason: format!(
                        "files {} and {} are the same document (a scan, photo or re-saved copy)",
                        i + 1,
                        j + 1
                    ),
                    file: None,
                });
            }
        }
    }
    None
}

/// `most_recent` over the whole index: otherwise a model could propose an old passport
/// and leave the newer one out. `None` when nothing left out could be newer.
fn newer_left_out(
    req: &Requirement,
    proposed: &[Candidate],
    documents: &[PlanDoc],
    owner: &OwnerProfile,
) -> Option<Warning> {
    let is_owners = |fields: &DocumentFields| {
        req.doc_types.contains(&fields.doc_type)
            && name_matches_owner(fields, owner).outcome != Outcome::Fail
    };
    let proposed_owners: Vec<&DocumentFields> = proposed
        .iter()
        .map(|c| &c.fields)
        .filter(|fields| is_owners(fields))
        .collect();
    let proposed_dates: Vec<Option<NaiveDate>> =
        proposed_owners.iter().map(|f| f.issue_date).collect();
    // Only documents of a type that was proposed (lead decision on PR #95): a valid
    // passport for photo ID is a fine choice even if a newer driving licence exists.
    let left_out: Vec<Option<NaiveDate>> = documents
        .iter()
        .filter(|doc| is_owners(&doc.fields))
        .filter(|doc| {
            proposed_owners
                .iter()
                .any(|f| f.doc_type == doc.fields.doc_type)
        })
        .filter(|doc| !proposed.iter().any(|c| c.hash == doc.hash))
        .map(|doc| doc.fields.issue_date)
        .collect();
    if proposed_dates.is_empty() || left_out.is_empty() {
        return None;
    }

    let warning = |outcome, reason: String| Warning {
        check: Rule::MostRecent.name().to_string(),
        outcome,
        reason,
        file: None,
    };
    // A proposed file with no issue date cannot be compared with anything.
    if proposed_dates.iter().any(|d| d.is_none()) {
        return Some(warning(
            Outcome::Unknown,
            "a proposed file has no issue date, so a newer one may have been left out".to_string(),
        ));
    }
    let newest_proposed = proposed_dates.iter().flatten().max().copied()?;
    if let Some(newer) = left_out
        .iter()
        .flatten()
        .filter(|d| **d > newest_proposed)
        .max()
    {
        return Some(warning(
            Outcome::Fail,
            format!(
                "a newer document, issued {newer}, was left out (newest proposed issued \
                 {newest_proposed})"
            ),
        ));
    }
    if left_out.iter().any(|d| d.is_none()) {
        return Some(warning(
            Outcome::Unknown,
            "a document that was left out has no issue date, so it may be newer".to_string(),
        ));
    }
    None
}

/// Adds `result` to `warnings` unless it passed.
fn push_warning(warnings: &mut Vec<Warning>, result: &RuleResult, file: Option<usize>) {
    if result.outcome == Outcome::Pass {
        return;
    }
    warnings.push(Warning {
        check: result.check.name().to_string(),
        outcome: result.outcome,
        reason: result.reason.clone(),
        file,
    });
}

/// True if a file's own results say it is of an accepted type and not someone else's.
/// An `unknown` name (none found) still counts: the user decides.
fn is_owner_file(results: &[RuleResult]) -> bool {
    let right_type = results
        .iter()
        .any(|r| r.check == Check::DocType && r.outcome == Outcome::Pass);
    let other_person = results
        .iter()
        .any(|r| r.check == Check::Rule(Rule::NameMatchesOwner) && r.outcome == Outcome::Fail);
    right_type && !other_person
}

#[cfg(test)]
mod tests;
