//! The verify step (spec §7.5): every rule re-runs on the plan the model proposed.
//!
//! The model proposes; the rules decide. A rule that fails becomes a warning on the
//! Plan card, and nothing the model wrote (its rationale included) can clear it: the
//! status of an item comes from the rule results alone.
//!
//! Like the rules, verify takes an explicit `as_of` date and never reads the clock.
//! Warnings may hold document dates, so they stay on this machine: they go into the
//! local database with the saved plan, never into a trace (spec §11).

use std::collections::HashMap;

use chrono::NaiveDate;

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
    /// The plan names a file that is not among the documents given. The planner only
    /// proposes files from that list, so this is a caller bug. Names the requirement
    /// only, never the hash.
    #[error("the plan for requirement `{requirement_id}` names a document that is not indexed")]
    UnknownDocument { requirement_id: String },
}

/// Re-runs every rule of `pack` on `plan`.
///
/// Walks the pack's requirements, not the plan's items, so a requirement the plan left
/// out still gets an item (`missing` if it is required). An item for a requirement the
/// pack does not have is ignored; `propose_plan` already refuses one.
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

/// `most_recent` over the whole index, not only the proposed files: the rules engine
/// only sees what it is given, so a model that proposes an older passport and leaves the
/// newer one out would pass a check on the proposal alone. Compares the newest proposed
/// file with every other document of the owner's of the same type as a proposed file. `None` when nothing
/// was left out that could be newer, or when no owner's file was proposed (the slot is
/// then missing, and the count check says so).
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
mod tests {
    use super::*;
    use crate::planner::PlanItem;
    use crate::planner::fixtures::{as_of, date, documents, owner, pack};
    use crate::types::DocType;

    fn item(requirement_id: &str, hashes: &[&str], rationale: &str) -> PlanItem {
        PlanItem {
            requirement_id: requirement_id.into(),
            doc_ids: Vec::new(),
            hashes: hashes.iter().map(|h| h.to_string()).collect(),
            rationale: rationale.into(),
        }
    }

    fn plan(items: Vec<PlanItem>) -> Plan {
        Plan { items, turns: 1 }
    }

    const PAYSLIPS: [&str; 3] = ["hash-payslip-01", "hash-payslip-02", "hash-payslip-03"];

    /// The fixture documents, with payslips that end on the last day of January to
    /// March 2026, so the three cover the last three months whole as of 2026-04-10.
    fn docs() -> Vec<PlanDoc> {
        let mut docs = documents();
        for (doc, end) in docs[1..]
            .iter_mut()
            .zip(["2026-01-31", "2026-02-28", "2026-03-31"])
        {
            doc.fields.period_end = date(end);
        }
        docs
    }

    fn run(plan: &Plan, docs: &[PlanDoc]) -> VerifiedPlan {
        verify(&pack(), plan, docs, as_of(), &owner()).unwrap()
    }

    fn checks(item: &VerifiedItem) -> Vec<(&str, Outcome, Option<usize>)> {
        item.warnings
            .iter()
            .map(|w| (w.check.as_str(), w.outcome, w.file))
            .collect()
    }

    #[test]
    fn a_plan_that_keeps_every_rule_is_ok_with_no_warnings() {
        let verified = run(
            &plan(vec![
                item("passport", &["hash-passport"], "Valid passport."),
                item("payslips", &PAYSLIPS, "Last three months."),
            ]),
            &docs(),
        );

        assert_eq!(verified.pack_id, "test");
        assert_eq!(verified.as_of, as_of());
        for item in &verified.items {
            assert_eq!(item.status, ItemStatus::Ok, "{item:?}");
            assert!(item.warnings.is_empty());
        }
        assert_eq!(verified.items[1].hashes, PAYSLIPS);
        assert_eq!(
            verified.items[0].rationale.as_deref(),
            Some("Valid passport.")
        );
    }

    #[test]
    fn an_expired_passport_is_a_problem_whatever_the_model_says() {
        let mut docs = docs();
        docs[0].fields.expiry_date = date("2026-03-01");
        let verified = run(
            &plan(vec![
                item(
                    "passport",
                    &["hash-passport"],
                    "Checked: this passport is valid.",
                ),
                item("payslips", &PAYSLIPS, "Last three months."),
            ]),
            &docs,
        );

        let passport = &verified.items[0];
        assert_eq!(passport.status, ItemStatus::Problem);
        assert_eq!(checks(passport), [("not_expired", Outcome::Fail, Some(1))]);
        assert!(passport.warnings[0].reason.contains("2026-03-01"));
        // The model's words are kept for the card, but they cleared nothing.
        assert_eq!(
            passport.rationale.as_deref(),
            Some("Checked: this passport is valid.")
        );
    }

    #[test]
    fn a_required_item_left_out_of_the_plan_is_missing() {
        let verified = run(
            &plan(vec![item(
                "passport",
                &["hash-passport"],
                "Valid passport.",
            )]),
            &docs(),
        );

        let payslips = &verified.items[1];
        assert_eq!(payslips.requirement_id, "payslips");
        assert_eq!(payslips.status, ItemStatus::Missing);
        assert!(payslips.hashes.is_empty());
        assert_eq!(payslips.rationale, None);
        assert!(checks(payslips).contains(&("count", Outcome::Fail, None)));
    }

    #[test]
    fn a_required_item_with_no_files_is_missing() {
        let verified = run(
            &plan(vec![
                item("passport", &[], "No passport found."),
                item("payslips", &PAYSLIPS, "Last three months."),
            ]),
            &docs(),
        );

        let passport = &verified.items[0];
        assert_eq!(passport.status, ItemStatus::Missing);
        assert_eq!(passport.rationale.as_deref(), Some("No passport found."));
    }

    #[test]
    fn another_persons_passport_leaves_the_slot_missing_with_the_name_warning() {
        let mut docs = docs();
        docs[0].fields.person_name = Some("Sam Other".into());
        let verified = run(
            &plan(vec![
                item("passport", &["hash-passport"], "Valid passport."),
                item("payslips", &PAYSLIPS, "Last three months."),
            ]),
            &docs,
        );

        let passport = &verified.items[0];
        assert_eq!(passport.status, ItemStatus::Missing);
        assert_eq!(
            checks(passport),
            [("name_matches_owner", Outcome::Fail, Some(1))]
        );
        // The reason never carries the name on the document.
        assert!(!passport.warnings[0].reason.contains("Sam"));
    }

    #[test]
    fn the_same_file_twice_is_flagged_and_counts_once() {
        let verified = run(
            &plan(vec![
                item("passport", &["hash-passport"], "Valid passport."),
                item(
                    "payslips",
                    &["hash-payslip-01", "hash-payslip-02", "hash-payslip-02"],
                    "Three payslips.",
                ),
            ]),
            &docs(),
        );

        let payslips = &verified.items[1];
        assert_eq!(payslips.status, ItemStatus::Problem);
        let found = checks(payslips);
        assert!(found.contains(&("count", Outcome::Fail, None)), "{found:?}");
        assert!(found.contains(&("no_duplicate_files", Outcome::Fail, None)));
    }

    #[test]
    fn a_file_of_the_wrong_type_is_flagged() {
        let verified = run(
            &plan(vec![
                item("passport", &["hash-payslip-01"], "A passport."),
                item("payslips", &PAYSLIPS, "Last three months."),
            ]),
            &docs(),
        );

        let passport = &verified.items[0];
        assert_eq!(passport.status, ItemStatus::Missing);
        assert!(checks(passport).contains(&("doc_type", Outcome::Fail, Some(1))));
    }

    #[test]
    fn a_gap_in_the_months_is_a_problem() {
        let verified = run(
            &plan(vec![
                item("passport", &["hash-passport"], "Valid passport."),
                item(
                    "payslips",
                    &["hash-payslip-01", "hash-payslip-03"],
                    "Recent payslips.",
                ),
            ]),
            &docs(),
        );

        let payslips = &verified.items[1];
        assert_eq!(payslips.status, ItemStatus::Problem);
        let found = checks(payslips);
        assert!(found.contains(&("count", Outcome::Fail, None)));
        assert!(found.contains(&("covers_last_months", Outcome::Fail, None)));
    }

    #[test]
    fn a_missing_expiry_date_is_an_unknown_warning_not_a_pass() {
        let mut docs = docs();
        docs[0].fields.expiry_date = None;
        let verified = run(
            &plan(vec![
                item("passport", &["hash-passport"], "Valid passport."),
                item("payslips", &PAYSLIPS, "Last three months."),
            ]),
            &docs,
        );

        let passport = &verified.items[0];
        assert_eq!(passport.status, ItemStatus::Problem);
        assert_eq!(
            checks(passport),
            [("not_expired", Outcome::Unknown, Some(1))]
        );
    }

    #[test]
    fn an_optional_slot_left_empty_is_ok() {
        let pack = crate::packs::parse_pack(
            "
id: opt
name: Optional
requirements:
  - id: letter
    label: Employment letter
    doc_types: [employment_letter]
    count: 1
    optional: true
    rules: [most_recent, name_matches_owner]
",
        )
        .unwrap();
        let verified = verify(&pack, &plan(Vec::new()), &docs(), as_of(), &owner()).unwrap();

        assert_eq!(verified.items.len(), 1);
        assert_eq!(verified.items[0].status, ItemStatus::Ok);
        assert!(verified.items[0].warnings.is_empty());
    }

    #[test]
    fn a_document_that_is_not_indexed_is_an_error() {
        let result = verify(
            &pack(),
            &plan(vec![item("passport", &["hash-unknown"], "?")]),
            &docs(),
            as_of(),
            &owner(),
        );

        let error = result.unwrap_err();
        assert!(matches!(
            &error,
            VerifyError::UnknownDocument { requirement_id } if requirement_id == "passport"
        ));
        assert!(!error.to_string().contains("hash-unknown"));
    }

    /// A pack whose passport slot keeps only the newest passport.
    fn newest_passport_pack() -> Pack {
        crate::packs::parse_pack(
            "
id: newest
name: Newest
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
    rules: [not_expired, most_recent, name_matches_owner]
",
        )
        .unwrap()
    }

    /// Two valid passports of the owner's: `hash-old` issued 2016, `hash-new` 2024.
    fn two_passports() -> Vec<PlanDoc> {
        let mut docs = Vec::new();
        for (hash, issued) in [("hash-old", "2016-05-01"), ("hash-new", "2024-05-01")] {
            let mut doc = documents().remove(0);
            doc.hash = hash.into();
            doc.fields.issue_date = date(issued);
            docs.push(doc);
        }
        docs
    }

    fn verify_passport(docs: &[PlanDoc], hash: &str) -> VerifiedItem {
        let plan = plan(vec![item("passport", &[hash], "Valid passport.")]);
        verify(&newest_passport_pack(), &plan, docs, as_of(), &owner())
            .unwrap()
            .items
            .remove(0)
    }

    #[test]
    fn proposing_the_older_of_two_valid_passports_is_flagged() {
        let passport = verify_passport(&two_passports(), "hash-old");

        assert_eq!(passport.status, ItemStatus::Problem);
        assert_eq!(checks(&passport), [("most_recent", Outcome::Fail, None)]);
        assert!(passport.warnings[0].reason.contains("2024-05-01"));
    }

    #[test]
    fn proposing_the_newer_passport_passes_most_recent() {
        let passport = verify_passport(&two_passports(), "hash-new");

        assert_eq!(passport.status, ItemStatus::Ok, "{passport:?}");
    }

    #[test]
    fn a_left_out_passport_with_no_issue_date_is_unknown() {
        let mut docs = two_passports();
        docs[1].fields.issue_date = None;
        let passport = verify_passport(&docs, "hash-old");

        assert_eq!(passport.status, ItemStatus::Problem);
        assert_eq!(checks(&passport), [("most_recent", Outcome::Unknown, None)]);
    }

    #[test]
    fn another_persons_newer_passport_is_not_counted_as_left_out() {
        let mut docs = two_passports();
        docs[1].fields.person_name = Some("Sam Other".into());
        let passport = verify_passport(&docs, "hash-old");

        assert_eq!(passport.status, ItemStatus::Ok, "{passport:?}");
    }

    #[test]
    fn a_passport_for_photo_id_is_not_flagged_for_a_newer_driving_licence() {
        let pack = crate::packs::parse_pack(
            "
id: rental
name: Rental
requirements:
  - id: photo_id
    label: Photo ID
    doc_types: [passport, driving_licence]
    count: 1
    rules: [not_expired, most_recent, name_matches_owner]
",
        )
        .unwrap();
        let mut docs = two_passports();
        docs[1].fields.doc_type = DocType::DrivingLicence;
        let plan = plan(vec![item("photo_id", &["hash-old"], "Valid passport.")]);

        let photo_id = verify(&pack, &plan, &docs, as_of(), &owner())
            .unwrap()
            .items
            .remove(0);

        assert_eq!(photo_id.status, ItemStatus::Ok, "{photo_id:?}");
    }

    #[test]
    fn statuses_read_back_from_their_names() {
        for status in [ItemStatus::Ok, ItemStatus::Missing, ItemStatus::Problem] {
            assert_eq!(ItemStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(ItemStatus::parse("done"), None);
    }
}
