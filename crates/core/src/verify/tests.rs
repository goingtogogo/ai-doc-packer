use std::path::Path;

use super::*;
use crate::packs::Packs;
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
    assert!(found.contains(&("no_duplicate_files", Outcome::Fail, Some(3))));
    assert_eq!(
        files_to_copy(payslips),
        ["hash-payslip-01", "hash-payslip-02"]
    );
}

/// The September payslip as a PDF and as a scan (`transcribed`), with fixture text;
/// `tests/dupes_v1.rs` checks the real v1 pairs.
fn with_scanned_payslip() -> Vec<PlanDoc> {
    let text = "Payslip Example Ltd Alex Example September 2026 net pay 2,100.00 tax code 1257L";
    let mut docs = docs();
    let mut pdf = docs[1].clone();
    pdf.hash = "hash-payslip-2026-09.pdf".into();
    pdf.text = text.into();
    let mut scan = pdf.clone();
    scan.hash = "hash-Scan 14.pdf".into();
    scan.text = format!("{text} ");
    scan.transcribed = true;
    docs.push(pdf);
    docs.push(scan);
    docs
}

fn duplicate_warnings(item: &VerifiedItem) -> Vec<&Warning> {
    item.warnings
        .iter()
        .filter(|w| w.check == "no_duplicate_files")
        .collect()
}

#[test]
fn a_scan_of_a_proposed_payslip_is_flagged_and_not_copied() {
    let plan = plan(vec![item(
        "payslips",
        &["hash-payslip-2026-09.pdf", "hash-Scan 14.pdf"],
        "Two payslips.",
    )]);

    let verified = run(&plan, &with_scanned_payslip());

    let payslips = &verified.items[1];
    assert_eq!(payslips.status, ItemStatus::Problem);
    let flagged = duplicate_warnings(payslips);
    assert_eq!(flagged.len(), 2, "{:?}", payslips.warnings);
    assert_eq!(flagged[0].file, None);
    assert!(
        flagged[0].reason.contains("files 1 and 2"),
        "{}",
        flagged[0].reason
    );
    assert_eq!(flagged[1].file, Some(2));
    assert!(
        flagged[1].reason.contains("a copy of file 1"),
        "{}",
        flagged[1].reason
    );
    assert_eq!(files_to_copy(payslips), ["hash-payslip-2026-09.pdf"]);
}

#[test]
fn the_pdf_is_kept_when_the_scan_is_listed_first() {
    let plan = plan(vec![item(
        "payslips",
        &[
            "hash-Scan 14.pdf",
            "hash-payslip-2026-09.pdf",
            "hash-passport",
        ],
        "Two payslips.",
    )]);

    let verified = run(&plan, &with_scanned_payslip());

    let payslips = &verified.items[1];
    let flagged = duplicate_warnings(payslips);
    assert_eq!(flagged[1].file, Some(1), "{flagged:?}");
    assert!(flagged[1].reason.contains("a copy of file 2"));
    // With the scan left out of the rules, file 3's results must still say file 3.
    assert!(checks(payslips).contains(&("doc_type", Outcome::Fail, Some(3))));
    assert_eq!(files_to_copy(payslips), ["hash-payslip-2026-09.pdf"]);
}

#[test]
fn a_scan_does_not_count_as_another_payslip() {
    // Three files, but two hold the September payslip: the count must fail.
    let plan = plan(vec![item(
        "payslips",
        &[
            "hash-payslip-02",
            "hash-payslip-2026-09.pdf",
            "hash-Scan 14.pdf",
        ],
        "Three payslips.",
    )]);

    let verified = run(&plan, &with_scanned_payslip());

    let payslips = &verified.items[1];
    let count = payslips.warnings.iter().find(|w| w.check == "count");
    assert!(
        count.is_some_and(|w| w.reason.starts_with("2 usable")),
        "{:?}",
        payslips.warnings
    );
    // Results for the kept files still name their place in the model's list.
    assert!(
        payslips
            .warnings
            .iter()
            .all(|w| w.file != Some(3) || w.check == "no_duplicate_files")
    );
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

/// Both passports as exact files the user asked for (#167), then only the older one.
#[test]
fn a_newer_passport_in_the_pack_too_was_not_left_out() {
    let packs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
    let packs = Packs::open(&packs).unwrap();
    let mut docs = two_passports();
    let statuses = |docs: &[PlanDoc], hashes: &[&str]| {
        let types = vec![DocType::Passport; hashes.len()];
        let pack = packs.with_files(None, &types).unwrap();
        let slots = pack.requirements.iter().zip(hashes);
        let items = slots.map(|(req, hash)| item(&req.id, &[hash], "Asked for."));
        let plan = plan(items.collect());
        verify(&pack, &plan, docs, as_of(), &owner()).unwrap().items
    };

    let both = statuses(&docs, &["hash-old", "hash-new"]);
    assert_eq!(both[0].status, ItemStatus::Ok, "{both:?}");
    assert_eq!(both[1].status, ItemStatus::Ok, "{both:?}");

    let old = statuses(&docs, &["hash-old"]);
    assert_eq!(checks(&old[0]), [("most_recent", Outcome::Fail, None)]);

    // The Plan card shows the first failure: what is wrong with the file itself.
    docs[0].fields.expiry_date = date("2021-04-01");
    let expired = statuses(&docs, &["hash-old"]);
    let failed: Vec<&str> = checks(&expired[0]).iter().map(|c| c.0).collect();
    assert_eq!(failed, ["not_expired", "most_recent"]);
}

/// A slot picked by type keeps its warning: the user asked for one file, not for an old
/// passport as the photo ID.
#[test]
fn an_exact_file_does_not_turn_a_slot_with_an_older_passport_green() {
    let packs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
    let packs = Packs::open(&packs).unwrap();
    let by_type = packs.custom(&[DocType::Passport]).unwrap();
    let pack = packs
        .with_files(Some(by_type), &[DocType::Passport])
        .unwrap();
    let ids: Vec<&str> = pack.requirements.iter().map(|r| r.id.as_str()).collect();
    let mut docs = two_passports();
    let slots = |docs: &[PlanDoc]| {
        let plan = plan(vec![
            item(ids[0], &["hash-old"], "Valid."),
            item(ids[1], &["hash-new"], "Asked for."),
        ]);
        verify(&pack, &plan, docs, as_of(), &owner()).unwrap().items
    };

    let dated = slots(&docs);
    assert_eq!(dated[0].status, ItemStatus::Problem, "{dated:?}");
    let reason = &dated[0].warnings[0].reason;
    assert!(
        reason.contains("2024-05-01") && reason.contains("is in this pack as an exact file"),
        "{reason}"
    );
    assert!(!reason.contains("left out"), "{reason}");
    assert_eq!(dated[1].status, ItemStatus::Ok, "{dated:?}");

    docs[1].fields.issue_date = None;
    let undated = slots(&docs);
    let warning = &undated[0].warnings[0];
    assert_eq!(warning.outcome, Outcome::Unknown);
    assert!(
        warning.reason.contains("as an exact file"),
        "{}",
        warning.reason
    );
}

/// Apply never copies a passport from a slot for payslips, so it is not in the pack.
#[test]
fn a_newer_passport_in_a_slot_of_another_type_was_left_out() {
    let mut pack = newest_passport_pack();
    let mut payslips = pack.requirements[0].clone();
    payslips.id = "payslips".into();
    payslips.doc_types = vec![DocType::Payslip];
    pack.requirements.push(payslips);
    let plan = plan(vec![
        item("passport", &["hash-old"], "Valid."),
        item("payslips", &["hash-new"], "Wrong slot."),
    ]);
    let verified = verify(&pack, &plan, &two_passports(), as_of(), &owner()).unwrap();
    let passport = &verified.items[0];
    assert_eq!(checks(passport), [("most_recent", Outcome::Fail, None)]);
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

#[test]
fn a_missing_slot_stuffed_with_other_files_copies_none() {
    let verified = run(
        &plan(vec![
            item("passport", &["hash-payslip-01", "hash-payslip-02"], "Here."),
            item("payslips", &PAYSLIPS, "Last three months."),
        ]),
        &docs(),
    );

    assert_eq!(verified.items[0].status, ItemStatus::Missing);
    assert!(files_to_copy(&verified.items[0]).is_empty());
    assert_eq!(files_to_copy(&verified.items[1]), PAYSLIPS);
}

#[test]
fn a_wrong_type_file_in_a_problem_slot_is_not_copied() {
    let mut hashes = PAYSLIPS.to_vec();
    hashes.insert(1, "hash-passport");
    let verified = run(
        &plan(vec![
            item("passport", &["hash-passport"], "Valid passport."),
            item("payslips", &hashes, "Last three months."),
        ]),
        &docs(),
    );

    let payslips = &verified.items[1];
    assert_eq!(payslips.status, ItemStatus::Problem);
    assert_eq!(payslips.hashes.len(), 4, "verify keeps what the model said");
    assert_eq!(files_to_copy(payslips), PAYSLIPS);
}

#[test]
fn a_file_whose_name_could_not_be_checked_is_still_copied() {
    let mut docs = docs();
    docs[0].fields.person_name = None;
    let verified = run(
        &plan(vec![item(
            "passport",
            &["hash-passport"],
            "Valid passport.",
        )]),
        &docs,
    );

    let passport = &verified.items[0];
    assert!(checks(passport).contains(&("name_matches_owner", Outcome::Unknown, Some(1))));
    assert_eq!(files_to_copy(passport), ["hash-passport"]);
}

#[test]
fn a_file_is_not_ticked_for_its_own_reason_else_its_slots() {
    let warning = |check: &str, reason: &str, file| Warning {
        check: check.into(),
        outcome: Outcome::Fail,
        reason: reason.into(),
        file,
    };
    let mut slot = VerifiedItem {
        requirement_id: "payslips".into(),
        status: ItemStatus::Problem,
        hashes: vec!["a".into(), "b".into()],
        rationale: None,
        warnings: vec![
            warning("no_duplicate_files", "file 3 is a copy of file 1", None),
            warning("max_age_days", "too old", Some(2)),
        ],
    };
    assert_eq!(why_not_ticked(&slot, "a"), None);
    assert_eq!(why_not_ticked(&slot, "b").as_deref(), Some("too old"));

    slot.warnings.push(warning("count", "2 of 3 files", None));
    assert_eq!(why_not_ticked(&slot, "a").as_deref(), Some("2 of 3 files"));
    assert_eq!(why_not_ticked(&slot, "b").as_deref(), Some("too old"));
    assert_eq!(
        why_not_ok(&slot).as_deref(),
        Some("file 3 is a copy of file 1; too old; 2 of 3 files")
    );

    slot.status = ItemStatus::Missing;
    assert_eq!(why_not_ok(&slot).as_deref(), Some("missing"));
    slot.warnings.clear();
    slot.status = ItemStatus::NotChecked;
    assert_eq!(why_not_ticked(&slot, "a").as_deref(), Some("not checked"));
    assert_eq!(why_not_ok(&slot), None);
}
