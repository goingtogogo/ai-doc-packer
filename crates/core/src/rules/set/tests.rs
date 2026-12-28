use super::*;
use crate::types::DocType;

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

fn fields(doc_type: DocType) -> DocumentFields {
    DocumentFields {
        doc_type,
        confidence: 0.9,
        person_name: None,
        issue_date: None,
        expiry_date: None,
        period_start: None,
        period_end: None,
        issuer: None,
        evidence: None,
    }
}

/// A candidate whose hash is `hash` (any text: only equality matters here).
fn cand(hash: &str, fields: DocumentFields) -> Candidate {
    Candidate {
        hash: hash.to_string(),
        fields,
    }
}

/// A document of `doc_type` covering `start..=end`.
fn period(hash: &str, doc_type: DocType, start: NaiveDate, end: NaiveDate) -> Candidate {
    cand(
        hash,
        DocumentFields {
            period_start: Some(start),
            period_end: Some(end),
            ..fields(doc_type)
        },
    )
}

/// A payslip or statement for one whole calendar month.
fn month(hash: &str, doc_type: DocType, y: i32, m: u32) -> Candidate {
    let start = date(y, m, 1);
    let end = start
        .checked_add_months(Months::new(1))
        .unwrap()
        .pred_opt()
        .unwrap();
    period(hash, doc_type, start, end)
}

fn requirement(doc_types: &[DocType], count: u32, rules: &[Rule]) -> Requirement {
    Requirement {
        id: "r".to_string(),
        label: "R".to_string(),
        doc_types: doc_types.to_vec(),
        count,
        optional: false,
        by_file: false,
        rules: rules.to_vec(),
    }
}

fn owner() -> OwnerProfile {
    OwnerProfile {
        name: "Alex Example".to_string(),
        aliases: vec![],
    }
}

fn as_of() -> NaiveDate {
    date(2026, 3, 15)
}

fn check(req: &Requirement, candidates: &[Candidate], as_of: NaiveDate) -> RequirementCheck {
    check_requirement(req, candidates, as_of, &owner())
}

/// The set result for `wanted`; panics if the engine did not produce one.
fn set_result(out: &RequirementCheck, wanted: Check) -> &RuleResult {
    out.set_results
        .iter()
        .find(|r| r.check == wanted)
        .unwrap_or_else(|| panic!("no result for {wanted:?}: {out:?}"))
}

// --- latest_complete_tax_year ---

#[test]
fn tax_year_on_5_april_is_the_year_before() {
    // On 5 April 2026 the 2025-26 tax year has not ended yet.
    assert_eq!(
        latest_complete_tax_year(date(2026, 4, 5)),
        (date(2024, 4, 6), date(2025, 4, 5))
    );
}

#[test]
fn tax_year_on_6_april_is_the_one_just_ended() {
    assert_eq!(
        latest_complete_tax_year(date(2026, 4, 6)),
        (date(2025, 4, 6), date(2026, 4, 5))
    );
}

#[test]
fn tax_year_in_january_and_december() {
    assert_eq!(
        latest_complete_tax_year(date(2026, 1, 10)).1,
        date(2025, 4, 5)
    );
    assert_eq!(
        latest_complete_tax_year(date(2026, 12, 31)).1,
        date(2026, 4, 5)
    );
}

// --- latest_tax_year through the requirement ---

fn p60_req() -> Requirement {
    requirement(&[DocType::P60], 1, &[Rule::LatestTaxYear])
}

fn p60(hash: &str, end_year: i32) -> Candidate {
    period(
        hash,
        DocType::P60,
        date(end_year - 1, 4, 6),
        date(end_year, 4, 5),
    )
}

#[test]
fn p60_for_the_latest_tax_year_passes_across_the_boundary() {
    let tax_year = Check::Rule(Rule::LatestTaxYear);
    // The 2024-25 P60 is the latest on 5 April 2026 ...
    let out = check(&p60_req(), &[p60("a", 2025)], date(2026, 4, 5));
    assert_eq!(set_result(&out, tax_year).outcome, Outcome::Pass);
    // ... and out of date one day later, when 2025-26 has ended.
    let out = check(&p60_req(), &[p60("a", 2025)], date(2026, 4, 6));
    let r = set_result(&out, tax_year);
    assert_eq!(r.outcome, Outcome::Fail);
    assert!(
        r.reason.contains("2025-04-06 to 2026-04-05"),
        "{}",
        r.reason
    );
    let out = check(&p60_req(), &[p60("b", 2026)], date(2026, 4, 6));
    assert_eq!(set_result(&out, tax_year).outcome, Outcome::Pass);
}

#[test]
fn p60_without_a_period_start_still_matches_on_its_end() {
    let doc = DocumentFields {
        period_end: Some(date(2025, 4, 5)),
        ..fields(DocType::P60)
    };
    let out = check(&p60_req(), &[cand("a", doc)], as_of());
    let r = set_result(&out, Check::Rule(Rule::LatestTaxYear));
    assert_eq!(r.outcome, Outcome::Pass);
}

#[test]
fn p60_without_any_period_is_unknown() {
    let out = check(&p60_req(), &[cand("a", fields(DocType::P60))], as_of());
    let r = set_result(&out, Check::Rule(Rule::LatestTaxYear));
    assert_eq!(r.outcome, Outcome::Unknown);
    assert!(r.reason.contains("candidate 1"), "{}", r.reason);
}

#[test]
fn old_p60_plus_one_without_a_period_is_unknown() {
    // Candidate 1 is for the wrong year, but candidate 2 has no period end and
    // might be the right one: ask the user rather than fail.
    let undated = cand("b", fields(DocType::P60));
    let out = check(&p60_req(), &[p60("a", 2023), undated], as_of());
    let r = set_result(&out, Check::Rule(Rule::LatestTaxYear));
    assert_eq!(r.outcome, Outcome::Unknown);
    assert!(r.reason.contains("candidate 2"), "{}", r.reason);
}

#[test]
fn p45_offered_for_a_p60_requirement_fails() {
    // A P45 for the same tax year: its dates look right, its type does not.
    let p45 = period("a", DocType::P45, date(2024, 4, 6), date(2025, 4, 5));
    let out = check(&p60_req(), &[p45], as_of());

    let type_check = &out.per_candidate[0];
    assert_eq!(type_check.len(), 1, "no further checks on a wrong type");
    assert_eq!(type_check[0].check, Check::DocType);
    assert_eq!(type_check[0].outcome, Outcome::Fail);
    assert!(type_check[0].reason.contains("p45 is not an accepted type"));
    assert!(type_check[0].reason.contains("accepts: p60"));

    let count = set_result(&out, Check::Count(1));
    assert_eq!(count.outcome, Outcome::Fail);
    assert!(count.reason.contains("0 usable"), "{}", count.reason);
    let tax_year = set_result(&out, Check::Rule(Rule::LatestTaxYear));
    assert_eq!(tax_year.outcome, Outcome::Fail);
}

// --- count ---

fn payslip_req() -> Requirement {
    requirement(
        &[DocType::Payslip],
        3,
        &[Rule::CoversLastMonths(3), Rule::ConsecutiveMonths],
    )
}

fn payslips(months: &[(i32, u32)]) -> Vec<Candidate> {
    months
        .iter()
        .map(|(y, m)| month(&format!("{y}-{m}"), DocType::Payslip, *y, *m))
        .collect()
}

#[test]
fn count_is_a_minimum() {
    let req = payslip_req();
    let two = payslips(&[(2026, 1), (2026, 2)]);
    let r = set_result(&check(&req, &two, as_of()), Check::Count(3)).clone();
    assert_eq!(r.outcome, Outcome::Fail);
    assert_eq!(r.reason, "2 usable file(s), needs at least 3");

    let three = payslips(&[(2025, 12), (2026, 1), (2026, 2)]);
    let out = check(&req, &three, as_of());
    assert_eq!(set_result(&out, Check::Count(3)).outcome, Outcome::Pass);

    let four = payslips(&[(2025, 11), (2025, 12), (2026, 1), (2026, 2)]);
    let out = check(&req, &four, as_of());
    assert_eq!(set_result(&out, Check::Count(3)).outcome, Outcome::Pass);
}

#[test]
fn a_duplicate_file_does_not_count_twice() {
    let mut cands = payslips(&[(2026, 1), (2026, 2)]);
    cands.push(cands[1].clone());
    let out = check(&payslip_req(), &cands, as_of());
    let r = set_result(&out, Check::Count(3));
    assert_eq!(r.outcome, Outcome::Fail);
    assert!(r.reason.contains("1 not counted"), "{}", r.reason);
}

#[test]
fn optional_slot_may_stay_empty() {
    let mut req = requirement(&[DocType::EmploymentLetter], 1, &[Rule::MostRecent]);
    req.optional = true;
    let out = check(&req, &[], as_of());
    assert_eq!(set_result(&out, Check::Count(1)).outcome, Outcome::Pass);
    // Nothing offered, so the set rules have nothing to judge.
    assert_eq!(out.set_results.len(), 2, "{out:?}");

    // The same slot when required fails.
    req.optional = false;
    let out = check(&req, &[], as_of());
    assert_eq!(set_result(&out, Check::Count(1)).outcome, Outcome::Fail);
}

// --- no duplicate files ---

#[test]
fn no_duplicate_files_passes_on_distinct_hashes() {
    let out = check(&payslip_req(), &payslips(&[(2026, 1), (2026, 2)]), as_of());
    let r = set_result(&out, Check::NoDuplicateFiles);
    assert_eq!(r.outcome, Outcome::Pass);
}

#[test]
fn no_duplicate_files_names_the_repeated_candidates() {
    let a = month("same", DocType::Payslip, 2026, 1);
    let b = month("other", DocType::Payslip, 2026, 2);
    let out = check(&payslip_req(), &[a.clone(), b, a], as_of());
    let r = set_result(&out, Check::NoDuplicateFiles);
    assert_eq!(r.outcome, Outcome::Fail);
    assert_eq!(
        r.reason,
        "same file offered twice: candidate 3 = candidate 1"
    );
}

// --- consecutive_months ---

#[test]
fn consecutive_months_pass_across_a_new_year() {
    let out = check(
        &payslip_req(),
        &payslips(&[(2026, 1), (2025, 12), (2026, 2)]),
        as_of(),
    );
    let r = set_result(&out, Check::Rule(Rule::ConsecutiveMonths));
    assert_eq!(r.outcome, Outcome::Pass, "{}", r.reason);
    assert_eq!(r.reason, "consecutive months 2025-12 to 2026-02");
}

#[test]
fn a_gap_month_fails_consecutive_and_coverage() {
    // December and February, but no January payslip.
    let cands = payslips(&[(2025, 11), (2025, 12), (2026, 2)]);
    let out = check(&payslip_req(), &cands, as_of());

    let r = set_result(&out, Check::Rule(Rule::ConsecutiveMonths));
    assert_eq!(r.outcome, Outcome::Fail);
    assert_eq!(r.reason, "gap: nothing between 2025-12 and 2026-02");

    let r = set_result(&out, Check::Rule(Rule::CoversLastMonths(3)));
    assert_eq!(r.outcome, Outcome::Fail);
    assert!(
        r.reason.contains("2026-01-01 is not covered"),
        "{}",
        r.reason
    );
    // Count alone is satisfied: three distinct payslips.
    assert_eq!(set_result(&out, Check::Count(3)).outcome, Outcome::Pass);
}

#[test]
fn two_documents_for_one_month_are_not_consecutive() {
    let mut cands = payslips(&[(2025, 12), (2026, 1)]);
    cands.push(month("jan-again", DocType::Payslip, 2026, 1));
    let out = check(&payslip_req(), &cands, as_of());
    let r = set_result(&out, Check::Rule(Rule::ConsecutiveMonths));
    assert_eq!(r.outcome, Outcome::Fail);
    assert!(r.reason.contains("both for 2026-01"), "{}", r.reason);
}

#[test]
fn consecutive_months_is_unknown_without_a_period() {
    let mut cands = payslips(&[(2026, 1)]);
    cands.push(cand("x", fields(DocType::Payslip)));
    let out = check(&payslip_req(), &cands, as_of());
    let r = set_result(&out, Check::Rule(Rule::ConsecutiveMonths));
    assert_eq!(r.outcome, Outcome::Unknown);
    assert!(r.reason.contains("candidate 2"), "{}", r.reason);
}

// --- covers_last_months ---

fn bank_req() -> Requirement {
    requirement(&[DocType::BankStatement], 1, &[Rule::CoversLastMonths(3)])
}

fn covers(out: &RequirementCheck) -> &RuleResult {
    set_result(out, Check::Rule(Rule::CoversLastMonths(3)))
}

#[test]
fn window_counts_back_from_the_newest_end() {
    // The owner's example: newest ends 19 Feb gives 20 Nov to 19 Feb.
    assert_eq!(
        last_months_window(date(2026, 2, 19), 3),
        Some((date(2025, 11, 20), date(2026, 2, 19)))
    );
    // A month-end gives whole calendar months, leap February included.
    assert_eq!(
        last_months_window(date(2026, 2, 28), 3),
        Some((date(2025, 12, 1), date(2026, 2, 28)))
    );
    assert_eq!(
        last_months_window(date(2024, 2, 29), 1),
        Some((date(2024, 2, 1), date(2024, 2, 29)))
    );
}

#[test]
fn one_quarterly_statement_covers_three_months() {
    let quarterly = period(
        "q",
        DocType::BankStatement,
        date(2025, 12, 1),
        date(2026, 2, 28),
    );
    let out = check(&bank_req(), &[quarterly], as_of());
    assert_eq!(
        covers(&out).outcome,
        Outcome::Pass,
        "{}",
        covers(&out).reason
    );
    assert_eq!(set_result(&out, Check::Count(1)).outcome, Outcome::Pass);
}

#[test]
fn three_monthly_statements_cover_three_months() {
    let cands = [
        month("a", DocType::BankStatement, 2025, 12),
        month("b", DocType::BankStatement, 2026, 1),
        month("c", DocType::BankStatement, 2026, 2),
    ];
    let out = check(&bank_req(), &cands, as_of());
    assert_eq!(covers(&out).outcome, Outcome::Pass);
    assert_eq!(covers(&out).reason, "covers 2025-12-01 to 2026-02-28");
}

/// Statements from a bank whose periods run from the 20th to the 19th.
fn twentieth_to_nineteenth(hash: &str, y: i32, m: u32) -> Candidate {
    let start = date(y, m, 20);
    let end = start.checked_add_months(Months::new(1)).unwrap() - chrono::Days::new(1);
    period(hash, DocType::BankStatement, start, end)
}

#[test]
fn statements_running_20th_to_19th_pass() {
    // Newest ends 19 Feb, 24 days before as_of 15 Mar: window 20 Nov to 19 Feb.
    let cands = [
        twentieth_to_nineteenth("a", 2025, 11),
        twentieth_to_nineteenth("b", 2025, 12),
        twentieth_to_nineteenth("c", 2026, 1),
    ];
    let out = check(&bank_req(), &cands, as_of());
    assert_eq!(
        covers(&out).outcome,
        Outcome::Pass,
        "{}",
        covers(&out).reason
    );
    assert_eq!(covers(&out).reason, "covers 2025-11-20 to 2026-02-19");
}

#[test]
fn early_in_the_month_the_previous_statements_still_pass() {
    // On 2 March the February statement does not exist yet; January's ends 31 Jan.
    let cands = [
        month("a", DocType::BankStatement, 2025, 11),
        month("b", DocType::BankStatement, 2025, 12),
        month("c", DocType::BankStatement, 2026, 1),
    ];
    let out = check(&bank_req(), &cands, date(2026, 3, 2));
    assert_eq!(
        covers(&out).outcome,
        Outcome::Pass,
        "{}",
        covers(&out).reason
    );
    assert_eq!(covers(&out).reason, "covers 2025-11-01 to 2026-01-31");
}

#[test]
fn newest_statement_more_than_31_days_old_fails() {
    // Newest ends 31 Jan. As of 3 March that is 31 days: still fine.
    let cands = [
        month("a", DocType::BankStatement, 2025, 11),
        month("b", DocType::BankStatement, 2025, 12),
        month("c", DocType::BankStatement, 2026, 1),
    ];
    let out = check(&bank_req(), &cands, date(2026, 3, 3));
    assert_eq!(
        covers(&out).outcome,
        Outcome::Pass,
        "{}",
        covers(&out).reason
    );
    // As of 15 March it is 43 days: the February statement is missing.
    let out = check(&bank_req(), &cands, as_of());
    assert_eq!(covers(&out).outcome, Outcome::Fail);
    assert_eq!(
        covers(&out).reason,
        "newest period ends 2026-01-31, 43 days before 2026-03-15 (limit 31)"
    );
}

#[test]
fn a_period_ending_after_as_of_fails() {
    // Runs 20 Feb to 19 Mar, but as_of is 15 Mar: the date was misread.
    let cands = [
        twentieth_to_nineteenth("a", 2025, 12),
        twentieth_to_nineteenth("b", 2026, 1),
        twentieth_to_nineteenth("c", 2026, 2),
    ];
    let out = check(&bank_req(), &cands, as_of());
    assert_eq!(covers(&out).outcome, Outcome::Fail);
    assert_eq!(
        covers(&out).reason,
        "candidate 3 ends 2026-03-19, after the as-of date 2026-03-15"
    );
}

#[test]
fn overlapping_statements_do_not_add_coverage() {
    // Two copies of January (different files) and February: December is missing.
    let cands = [
        month("a", DocType::BankStatement, 2026, 1),
        month("b", DocType::BankStatement, 2026, 1),
        month("c", DocType::BankStatement, 2026, 2),
    ];
    let out = check(&bank_req(), &cands, as_of());
    assert_eq!(covers(&out).outcome, Outcome::Fail);
    assert!(covers(&out).reason.contains("2025-12-01 is not covered"));
}

#[test]
fn a_statement_with_no_period_makes_a_gap_unknown() {
    let cands = [
        month("a", DocType::BankStatement, 2026, 1),
        month("b", DocType::BankStatement, 2026, 2),
        cand("c", fields(DocType::BankStatement)),
    ];
    let out = check(&bank_req(), &cands, as_of());
    assert_eq!(covers(&out).outcome, Outcome::Unknown);
    assert!(covers(&out).reason.contains("candidate 3"));
}

// --- most_recent ---

fn issued(hash: &str, y: i32, m: u32, d: u32) -> Candidate {
    cand(
        hash,
        DocumentFields {
            issue_date: Some(date(y, m, d)),
            expiry_date: Some(date(2035, 1, 1)),
            ..fields(DocType::Passport)
        },
    )
}

fn passport_req() -> Requirement {
    requirement(
        &[DocType::Passport],
        1,
        &[Rule::NotExpired, Rule::MostRecent],
    )
}

#[test]
fn most_recent_names_the_newest_candidate() {
    let cands = [issued("old", 2018, 5, 1), issued("new", 2024, 5, 1)];
    let out = check(&passport_req(), &cands, as_of());
    let r = set_result(&out, Check::Rule(Rule::MostRecent));
    assert_eq!(r.outcome, Outcome::Pass);
    assert_eq!(r.reason, "candidate 2 is the newest, issued 2024-05-01");
}

#[test]
fn most_recent_is_unknown_when_an_issue_date_is_missing() {
    let cands = [
        issued("a", 2018, 5, 1),
        cand("b", fields(DocType::Passport)),
    ];
    let out = check(&passport_req(), &cands, as_of());
    let r = set_result(&out, Check::Rule(Rule::MostRecent));
    assert_eq!(r.outcome, Outcome::Unknown);
}

#[test]
fn most_recent_with_one_candidate_passes() {
    let out = check(
        &passport_req(),
        &[cand("a", fields(DocType::Passport))],
        as_of(),
    );
    let r = set_result(&out, Check::Rule(Rule::MostRecent));
    assert_eq!(r.outcome, Outcome::Pass);
}

// --- the entry point as a whole ---

#[test]
fn single_document_rules_run_per_candidate() {
    let expired = cand(
        "b",
        DocumentFields {
            expiry_date: Some(date(2025, 1, 1)),
            ..fields(DocType::Passport)
        },
    );
    let out = check(
        &passport_req(),
        &[issued("a", 2024, 5, 1), expired],
        as_of(),
    );
    assert_eq!(out.per_candidate.len(), 2);
    let checks: Vec<Check> = out.per_candidate[0].iter().map(|r| r.check).collect();
    assert_eq!(checks, [Check::DocType, Check::Rule(Rule::NotExpired)]);
    assert_eq!(out.per_candidate[0][1].outcome, Outcome::Pass);
    assert_eq!(out.per_candidate[1][1].outcome, Outcome::Fail);
}

#[test]
fn set_results_follow_the_pack_order() {
    let out = check(&payslip_req(), &payslips(&[(2026, 1)]), as_of());
    let checks: Vec<Check> = out.set_results.iter().map(|r| r.check).collect();
    assert_eq!(
        checks,
        [
            Check::Count(3),
            Check::NoDuplicateFiles,
            Check::Rule(Rule::CoversLastMonths(3)),
            Check::Rule(Rule::ConsecutiveMonths),
        ]
    );
}

#[test]
fn the_shipped_packs_accept_one_quarterly_bank_statement() {
    // Owner decision 2026-12-09: bank statements are `count: 1` in both packs.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
    for file in ["uk-visa.yaml", "rental.yaml"] {
        let pack = crate::packs::load_pack(&root.join(file)).unwrap();
        let req = pack
            .requirements
            .iter()
            .find(|r| r.id == "bank_statements")
            .unwrap();
        let quarterly = period(
            "q",
            DocType::BankStatement,
            date(2025, 12, 1),
            date(2026, 2, 28),
        );
        let out = check(req, &[quarterly], as_of());
        for r in &out.set_results {
            assert_eq!(r.outcome, Outcome::Pass, "{file}: {r:?}");
        }
    }
}
