//! Verify (spec §7.5): every rule re-runs on the model's plan, and an item's status comes
//! from rule results alone. Warnings may hold dates, so they never go in a trace.

use std::collections::{HashMap, HashSet};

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
    /// The exact file the user asked for, of a type that has no checks. Nothing is wrong
    /// with it, but nothing was checked either.
    NotChecked,
}

impl ItemStatus {
    /// The same words `docpack pack` uses for a slot's status.
    pub fn as_str(self) -> &'static str {
        match self {
            ItemStatus::Ok => "ok",
            ItemStatus::Missing => "missing",
            ItemStatus::Problem => "problem",
            ItemStatus::NotChecked => "not_checked",
        }
    }

    /// Whether the user should look at the item before using the pack.
    pub fn is_not_ok(self) -> bool {
        matches!(self, ItemStatus::Missing | ItemStatus::Problem)
    }

    /// Reads a stored status back; `None` for a word this version does not know.
    pub fn parse(text: &str) -> Option<ItemStatus> {
        match text {
            "ok" => Some(ItemStatus::Ok),
            "missing" => Some(ItemStatus::Missing),
            "problem" => Some(ItemStatus::Problem),
            "not_checked" => Some(ItemStatus::NotChecked),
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
    let in_slots = hashes_in_pack(pack, plan, &docs_by_hash, false);
    let exact_files = hashes_in_pack(pack, plan, &docs_by_hash, true);

    let mut items = Vec::new();
    for req in &pack.requirements {
        let proposed = plan.items.iter().find(|item| item.requirement_id == req.id);
        let hashes = proposed.map(|item| item.hashes.clone()).unwrap_or_default();

        let mut docs = Vec::new();
        for hash in &hashes {
            let Some(doc) = docs_by_hash.get(hash.as_str()) else {
                return Err(VerifyError::UnknownDocument {
                    requirement_id: req.id.clone(),
                });
            };
            docs.push(*doc);
        }
        let copy_of = copies_in_slot(&docs);
        // Copies stay out of every rule, so a scan never counts as a second payslip.
        let mut candidates = Vec::new();
        let mut positions = Vec::new();
        for (i, doc) in docs.iter().enumerate() {
            if copy_of[i].is_none() {
                candidates.push(Candidate {
                    hash: doc.hash.clone(),
                    fields: doc.fields.clone(),
                });
                positions.push(i + 1);
            }
        }

        let check = check_requirement(req, &candidates, as_of, owner);

        let mut warnings = Vec::new();
        for result in &check.set_results {
            push_warning(&mut warnings, result, None);
        }
        if req.rules.contains(&Rule::MostRecent)
            && let Some(warning) =
                newer_left_out(req, &candidates, documents, &in_slots, &exact_files, owner)
        {
            warnings.push(warning);
        }
        warnings.extend(copy_warnings(&copy_of));
        // The owner's files of an accepted type: with none, the slot is missing, not a
        // problem, as in `docpack pack`. Another person's passport never fills the slot.
        let mut owner_files = 0;
        let mut file_warnings = Vec::new();
        for (results, &file) in check.per_candidate.iter().zip(&positions) {
            for result in results {
                // `is_copied` leaves a file out by its own warnings. An exact file goes in
                // whatever fails, so there they are about the slot.
                let file = (!req.by_file).then_some(file);
                push_warning(&mut file_warnings, result, file);
            }
            if is_owner_file(results) {
                owner_files += 1;
            }
        }

        if req.by_file {
            // What is wrong with the file itself comes first: "expired" says more than "a
            // newer one was left out".
            warnings.splice(0..0, file_warnings);
        } else {
            warnings.extend(file_warnings);
        }

        let status = if !req.optional && !req.by_file && owner_files == 0 {
            ItemStatus::Missing
        } else if !warnings.is_empty() {
            ItemStatus::Problem
        } else if req.by_file && req.rules.is_empty() {
            ItemStatus::NotChecked
        } else {
            ItemStatus::Ok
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

/// For each proposed file, the file (counted from 1) it is a copy of, or `None`. Of two
/// copies the one with a text layer is kept, then the earlier: a photo never beats its PDF.
fn copies_in_slot(docs: &[&PlanDoc]) -> Vec<Option<usize>> {
    let mut order: Vec<usize> = (0..docs.len()).collect();
    order.sort_by_key(|&i| (docs[i].transcribed, i));
    let mut copy_of = vec![None; docs.len()];
    let mut kept: Vec<usize> = Vec::new();
    for i in order {
        match kept.iter().find(|&&k| same_document(docs[k], docs[i])) {
            Some(&k) => copy_of[i] = Some(k + 1),
            None => kept.push(i),
        }
    }
    copy_of
}

fn same_document(a: &PlanDoc, b: &PlanDoc) -> bool {
    a.hash == b.hash || near_duplicate(&a.fields, &a.text, &b.fields, &b.text).is_some()
}

/// One `no_duplicate_files` warning for the slot, then one on each copy, which is what
/// `files_to_copy` reads to leave it out. Positions only: a reason never holds a file name.
fn copy_warnings(copy_of: &[Option<usize>]) -> Vec<Warning> {
    let warning = |reason: String, file| Warning {
        check: Check::NoDuplicateFiles.name().to_string(),
        outcome: Outcome::Fail,
        reason,
        file,
    };
    let mut pairs = Vec::new();
    let mut on_files = Vec::new();
    for (i, original) in copy_of.iter().enumerate() {
        let Some(original) = *original else {
            continue;
        };
        let copy = i + 1;
        let (first, second) = (original.min(copy), original.max(copy));
        pairs.push(format!(
            "files {first} and {second} are the same document (a scan, photo or re-saved \
             copy); file {copy} is left out"
        ));
        on_files.push(warning(
            format!(
                "a copy of file {original} (a scan, photo or re-saved copy), so it is left out"
            ),
            Some(copy),
        ));
    }
    if pairs.is_empty() {
        return Vec::new();
    }
    let mut warnings = vec![warning(pairs.join("; "), None)];
    warnings.extend(on_files);
    warnings
}

/// The hashes the plan puts in a slot that accepts their type: in the slots for an exact file
/// (`by_file`), or in the others.
fn hashes_in_pack<'a>(
    pack: &Pack,
    plan: &'a Plan,
    docs_by_hash: &HashMap<&str, &PlanDoc>,
    by_file: bool,
) -> HashSet<&'a str> {
    let mut in_pack = HashSet::new();
    for item in &plan.items {
        let slot = pack
            .requirements
            .iter()
            .find(|req| req.id == item.requirement_id);
        for hash in &item.hashes {
            if let (Some(req), Some(doc)) = (slot, docs_by_hash.get(hash.as_str()))
                && req.by_file == by_file
                && req.doc_types.contains(&doc.fields.doc_type)
            {
                in_pack.insert(hash.as_str());
            }
        }
    }
    in_pack
}

/// `most_recent` over the whole index: otherwise a model could propose an old passport
/// and leave the newer one out. A newer one among `exact_files` still counts for a slot
/// picked by type: the user asked for that file, not for an older one in this slot.
fn newer_left_out(
    req: &Requirement,
    proposed: &[Candidate],
    documents: &[PlanDoc],
    in_slots: &HashSet<&str>,
    exact_files: &HashSet<&str>,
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
    let left_out: Vec<&PlanDoc> = documents
        .iter()
        .filter(|doc| is_owners(&doc.fields))
        .filter(|doc| {
            proposed_owners
                .iter()
                .any(|f| f.doc_type == doc.fields.doc_type)
        })
        .filter(|doc| !in_slots.contains(doc.hash.as_str()))
        .filter(|doc| !req.by_file || !exact_files.contains(doc.hash.as_str()))
        .collect();
    if proposed_dates.is_empty() || left_out.is_empty() {
        return None;
    }

    let where_it_is = |doc: &PlanDoc| match exact_files.contains(doc.hash.as_str()) {
        true => "is in this pack as an exact file, not in this slot",
        false => "was left out",
    };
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
            "a proposed file has no issue date, so a document not in this slot may be newer"
                .to_string(),
        ));
    }
    let newest_proposed = proposed_dates.iter().flatten().max().copied()?;
    let newest_left_out = left_out
        .iter()
        .filter_map(|doc| Some((doc.fields.issue_date?, doc)))
        .max_by_key(|(issued, _)| *issued);
    if let Some((newer, doc)) = newest_left_out
        && newer > newest_proposed
    {
        return Some(warning(
            Outcome::Fail,
            format!(
                "a newer document, issued {newer}, {} (newest proposed issued \
                 {newest_proposed})",
                where_it_is(doc)
            ),
        ));
    }
    if let Some(doc) = left_out.iter().find(|doc| doc.fields.issue_date.is_none()) {
        return Some(warning(
            Outcome::Unknown,
            format!(
                "a document with no issue date {}, so it may be newer",
                where_it_is(doc)
            ),
        ));
    }
    None
}

/// Adds `result` to `warnings` unless it passed.
pub(crate) fn push_warning(warnings: &mut Vec<Warning>, result: &RuleResult, file: Option<usize>) {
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

/// The hashes of `item` that go into the pack, in the model's order.
pub fn files_to_copy(item: &VerifiedItem) -> Vec<String> {
    item.hashes
        .iter()
        .enumerate()
        .filter(|(i, _)| is_copied(item, i + 1))
        .map(|(_, hash)| hash.clone())
        .collect()
}

/// Whether file `n` (counted from 1) of `item` goes into the pack: an owner's file of an
/// accepted type, one copy of each document. A missing slot copies none, so a model that
/// stuffs every slot with every file copies nothing extra. Read from the stored warnings,
/// so a saved plan agrees.
pub fn is_copied(item: &VerifiedItem, n: usize) -> bool {
    if item.status == ItemStatus::Missing || n == 0 || n > item.hashes.len() {
        return false;
    }
    let doc_type = Check::DocType.name();
    let name_matches = Check::Rule(Rule::NameMatchesOwner).name();
    let copy = Check::NoDuplicateFiles.name();
    !item.warnings.iter().any(|w| {
        w.file == Some(n)
            && (w.check == doc_type
                || w.check == copy
                || (w.check == name_matches && w.outcome == Outcome::Fail))
    })
}

/// Why `README.txt` doesn't tick the copied file `hash` of `item`; `None` if every check
/// passed. A file with nothing wrong in it still says what is wrong with its slot.
pub fn why_not_ticked(item: &VerifiedItem, hash: &str) -> Option<String> {
    if item.status == ItemStatus::NotChecked {
        return Some("not checked".to_string());
    }
    let file = item.hashes.iter().position(|h| h == hash).map(|i| i + 1);
    let own = reasons(item, |w| w.file.is_some() && w.file == file);
    // That a copy of it was left out is no fault of this file.
    let copy = Check::NoDuplicateFiles.name();
    own.or_else(|| reasons(item, |w| w.file.is_none() && w.check != copy))
}

/// What is wrong with an item that is not ok, in a few words; `None` for the others.
pub fn why_not_ok(item: &VerifiedItem) -> Option<String> {
    match item.status {
        ItemStatus::Missing => Some("missing".to_string()),
        ItemStatus::Problem => {
            Some(reasons(item, |_| true).unwrap_or_else(|| "a check failed".to_string()))
        }
        ItemStatus::Ok | ItemStatus::NotChecked => None,
    }
}

/// The reasons of the warnings that `counts` picks, each once.
fn reasons(item: &VerifiedItem, counts: impl Fn(&Warning) -> bool) -> Option<String> {
    let mut reasons: Vec<&str> = Vec::new();
    for warning in item.warnings.iter().filter(|w| counts(w)) {
        if !reasons.contains(&warning.reason.as_str()) {
            reasons.push(&warning.reason);
        }
    }
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

#[cfg(test)]
mod tests;
