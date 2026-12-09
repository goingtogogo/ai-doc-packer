//! Rules over the set of documents offered for one requirement (spec §5, §7.5).
//!
//! This is the "verify" step of spec §7: the planner proposes some files for a slot,
//! and these checks re-run on that proposal. The model cannot override them.
//! Like the single-document rules, everything takes an explicit `as_of` date and
//! never reads the clock.
//!
//! Reasons call documents "candidate 1", "candidate 2", ... (their place in the list
//! passed in), never by path or filename.

use std::collections::HashSet;

use chrono::{Datelike, Months, NaiveDate};

use super::{Check, Outcome, OwnerProfile, RuleResult, check_single};
use crate::packs::{Requirement, Rule};
use crate::types::DocumentFields;

/// One document offered for a requirement.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// The file's BLAKE3 hash, as in `IndexedFile.hash`. Two candidates with the same
    /// hash are the same file, even when they sit in different folders.
    pub hash: String,
    pub fields: DocumentFields,
}

/// Every result for one requirement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequirementCheck {
    /// Checks on the set as a whole: count, no duplicate files, then the pack's
    /// multi-document rules in the order the pack lists them.
    pub set_results: Vec<RuleResult>,
    /// One list per candidate, in the order the candidates were given: the doc-type
    /// check, then the pack's single-document rules for that candidate.
    pub per_candidate: Vec<Vec<RuleResult>>,
}

/// Checks the documents offered for one requirement.
///
/// Candidates of a type the requirement does not accept, and second copies of a file
/// already offered, still get their own results, but they are left out of the set
/// rules: a P45 must not fill a P60 slot, and one file offered twice must not count
/// as two.
pub fn check_requirement(
    req: &Requirement,
    candidates: &[Candidate],
    as_of: NaiveDate,
    owner: &OwnerProfile,
) -> RequirementCheck {
    let mut per_candidate = Vec::new();
    // The candidates the set rules look at: right type, first copy of each file.
    let mut usable: Vec<(usize, &DocumentFields)> = Vec::new();
    let mut seen_hashes = HashSet::new();

    for (i, candidate) in candidates.iter().enumerate() {
        let type_result = doc_type_matches(req, &candidate.fields);
        let right_type = type_result.outcome == Outcome::Pass;
        let mut results = vec![type_result];
        // A document of the wrong type gets no further checks: whether a P45 has
        // expired says nothing useful about a P60 slot.
        if right_type {
            for rule in &req.rules {
                if let Some(r) = check_single(*rule, &candidate.fields, as_of, owner) {
                    results.push(r);
                }
            }
        }
        per_candidate.push(results);

        let first_copy = seen_hashes.insert(candidate.hash.as_str());
        if right_type && first_copy {
            usable.push((i + 1, &candidate.fields));
        }
    }

    let mut set_results = vec![
        count(req, candidates.len(), usable.len()),
        no_duplicate_files(candidates),
    ];
    // An optional slot left empty is fine: there is nothing for the set rules to judge.
    let skip_set_rules = req.optional && candidates.is_empty();
    if !skip_set_rules {
        for rule in &req.rules {
            let result = match *rule {
                Rule::MostRecent => Some(most_recent(&usable)),
                Rule::LatestTaxYear => Some(latest_tax_year(&usable, as_of)),
                Rule::ConsecutiveMonths => Some(consecutive_months(&usable)),
                Rule::CoversLastMonths(n) => Some(covers_last_months(&usable, as_of, n)),
                // Checked per candidate above.
                Rule::NotExpired | Rule::MaxAgeDays(_) | Rule::NameMatchesOwner => None,
            };
            set_results.extend(result);
        }
    }

    RequirementCheck {
        set_results,
        per_candidate,
    }
}

fn result(check: Check, outcome: Outcome, reason: String) -> RuleResult {
    RuleResult {
        check,
        outcome,
        reason,
    }
}

/// The candidate's type must be one the requirement lists.
fn doc_type_matches(req: &Requirement, doc: &DocumentFields) -> RuleResult {
    let accepted: Vec<&str> = req.doc_types.iter().map(|t| t.as_str()).collect();
    let accepted = accepted.join(", ");
    if req.doc_types.contains(&doc.doc_type) {
        result(
            Check::DocType,
            Outcome::Pass,
            format!("{} is an accepted type", doc.doc_type.as_str()),
        )
    } else {
        result(
            Check::DocType,
            Outcome::Fail,
            format!(
                "{} is not an accepted type (accepts: {accepted})",
                doc.doc_type.as_str()
            ),
        )
    }
}

/// `count: N` is a minimum (owner decision, 2026-12-09): at least N distinct files of
/// an accepted type. More is fine, e.g. extra payslips.
fn count(req: &Requirement, offered: usize, usable: usize) -> RuleResult {
    let check = Check::Count(req.count);
    if req.optional && offered == 0 {
        return result(check, Outcome::Pass, "optional slot left empty".to_string());
    }
    let needed = req.count as usize;
    let mut reason = format!("{usable} usable file(s), needs at least {needed}");
    let left_out = offered - usable;
    if left_out > 0 {
        reason.push_str(&format!(
            " ({left_out} not counted: wrong type or duplicate)"
        ));
    }
    let outcome = if usable >= needed {
        Outcome::Pass
    } else {
        Outcome::Fail
    };
    result(check, outcome, reason)
}

/// The same file (same hash) must not be offered twice. Copying it twice would put two
/// identical files in the pack.
fn no_duplicate_files(candidates: &[Candidate]) -> RuleResult {
    let mut first_seen: Vec<(&str, usize)> = Vec::new();
    let mut repeats = Vec::new();
    for (i, candidate) in candidates.iter().enumerate() {
        match first_seen.iter().find(|(hash, _)| *hash == candidate.hash) {
            Some((_, first)) => repeats.push(format!("candidate {} = candidate {first}", i + 1)),
            None => first_seen.push((&candidate.hash, i + 1)),
        }
    }
    if repeats.is_empty() {
        result(
            Check::NoDuplicateFiles,
            Outcome::Pass,
            "no file offered twice".to_string(),
        )
    } else {
        result(
            Check::NoDuplicateFiles,
            Outcome::Fail,
            format!("same file offered twice: {}", repeats.join(", ")),
        )
    }
}

/// `most_recent`: names the newest candidate by issue date, so the planner keeps
/// that one. It fails only when no candidate is usable; with several candidates and a
/// missing issue date it cannot tell which is newest, so the answer is Unknown.
fn most_recent(usable: &[(usize, &DocumentFields)]) -> RuleResult {
    let check = Check::Rule(Rule::MostRecent);
    match usable {
        [] => result(check, Outcome::Fail, "no usable candidate".to_string()),
        [(n, _)] => result(
            check,
            Outcome::Pass,
            format!("candidate {n} is the only one"),
        ),
        _ => {
            if let Some((n, _)) = usable.iter().find(|(_, doc)| doc.issue_date.is_none()) {
                return result(
                    check,
                    Outcome::Unknown,
                    format!("candidate {n} has no issue date, so the newest is unclear"),
                );
            }
            // `max_by_key` keeps the last of equal dates; any of them is "the newest".
            let newest = usable.iter().max_by_key(|(_, doc)| doc.issue_date);
            match newest {
                Some((n, doc)) => {
                    let issued = doc.issue_date.map(|d| d.to_string()).unwrap_or_default();
                    result(
                        check,
                        Outcome::Pass,
                        format!("candidate {n} is the newest, issued {issued}"),
                    )
                }
                None => result(check, Outcome::Fail, "no usable candidate".to_string()),
            }
        }
    }
}

/// The latest UK tax year (6 April to 5 April) that has fully ended on `as_of`.
///
/// On 5 April the current tax year still has a day to run, so it is not complete yet;
/// from 6 April it is.
pub fn latest_complete_tax_year(as_of: NaiveDate) -> (NaiveDate, NaiveDate) {
    let year = as_of.year();
    // `end_year` is the calendar year in which the latest complete tax year ended.
    let end_year = if (as_of.month(), as_of.day()) >= (4, 6) {
        year
    } else {
        year - 1
    };
    // 6 April and 5 April exist in every year, so these never fall back.
    let start = NaiveDate::from_ymd_opt(end_year - 1, 4, 6).unwrap_or(NaiveDate::MIN);
    let end = NaiveDate::from_ymd_opt(end_year, 4, 5).unwrap_or(NaiveDate::MIN);
    (start, end)
}

/// `latest_tax_year`: at least one candidate's period is the latest complete tax year.
/// The period end must match exactly; the start too, when the document has one.
fn latest_tax_year(usable: &[(usize, &DocumentFields)], as_of: NaiveDate) -> RuleResult {
    let check = Check::Rule(Rule::LatestTaxYear);
    let (start, end) = latest_complete_tax_year(as_of);
    let wanted = format!("tax year {start} to {end}");
    if usable.is_empty() {
        return result(
            check,
            Outcome::Fail,
            format!("no usable candidate for {wanted}"),
        );
    }

    // The first candidate without a period end: it might be the right year, so if
    // nothing else matches the answer is Unknown (ask the user), not Fail.
    let mut missing_period = None;
    for (n, doc) in usable {
        let Some(period_end) = doc.period_end else {
            missing_period = missing_period.or(Some(*n));
            continue;
        };
        let start_ok = doc.period_start.is_none_or(|s| s == start);
        if period_end == end && start_ok {
            return result(
                check,
                Outcome::Pass,
                format!("candidate {n} covers {wanted}"),
            );
        }
    }
    match missing_period {
        Some(n) => result(
            check,
            Outcome::Unknown,
            format!("candidate {n} has no period end date, so it may cover {wanted}"),
        ),
        None => result(
            check,
            Outcome::Fail,
            format!("no candidate covers {wanted}"),
        ),
    }
}

/// The calendar month a document belongs to, as (year, month).
///
/// Taken from the period end: a monthly payslip or statement ends inside the month it
/// is for, while its start can be the last day of the month before.
fn period_month(doc: &DocumentFields) -> Option<(i32, u32)> {
    doc.period_end.map(|d| (d.year(), d.month()))
}

/// Months counted from year 0, so "the next month" is just `+ 1`.
fn month_number((year, month): (i32, u32)) -> i64 {
    i64::from(year) * 12 + i64::from(month) - 1
}

/// `consecutive_months`: one candidate per month, with no month missing between the
/// first and the last.
fn consecutive_months(usable: &[(usize, &DocumentFields)]) -> RuleResult {
    let check = Check::Rule(Rule::ConsecutiveMonths);
    if usable.is_empty() {
        return result(check, Outcome::Fail, "no usable candidate".to_string());
    }

    let mut months = Vec::new();
    for (n, doc) in usable {
        match period_month(doc) {
            Some(m) => months.push((m, *n)),
            None => {
                return result(
                    check,
                    Outcome::Unknown,
                    format!("candidate {n} has no period end date"),
                );
            }
        }
    }
    months.sort();

    for pair in months.windows(2) {
        let ((prev, prev_n), (next, next_n)) = (pair[0], pair[1]);
        let step = month_number(next) - month_number(prev);
        if step == 0 {
            return result(
                check,
                Outcome::Fail,
                format!(
                    "candidates {prev_n} and {next_n} are both for {}-{:02}",
                    next.0, next.1
                ),
            );
        }
        if step > 1 {
            return result(
                check,
                Outcome::Fail,
                format!(
                    "gap: nothing between {}-{:02} and {}-{:02}",
                    prev.0, prev.1, next.0, next.1
                ),
            );
        }
    }

    let (first, last) = (months[0].0, months[months.len() - 1].0);
    result(
        check,
        Outcome::Pass,
        format!(
            "consecutive months {}-{:02} to {}-{:02}",
            first.0, first.1, last.0, last.1
        ),
    )
}

/// The newest statement may end at most this many days before `as_of` (owner
/// decision, PR #25). A month-old statement is still current; an older one means the
/// latest statement is missing.
const MAX_NEWEST_AGE_DAYS: i64 = 31;

/// The window `covers_last_months(n)` must cover: the `n` months back from the newest
/// period end. It is counted from the day after that end, so a statement ending
/// 2026-02-19 gives 2025-11-20 to 2026-02-19, and one ending on the last day of a
/// month gives whole calendar months (2026-02-28 gives 2025-12-01 to 2026-02-28).
pub fn last_months_window(newest_end: NaiveDate, months: u32) -> Option<(NaiveDate, NaiveDate)> {
    let start = newest_end
        .succ_opt()?
        .checked_sub_months(Months::new(months))?;
    Some((start, newest_end))
}

/// `covers_last_months(n)` (owner decision, PR #25):
/// - no period may end after `as_of`: a statement from the future means a misread date;
/// - the newest period must end no more than 31 days before `as_of`;
/// - the periods, put together, must cover every day of the `n` months back from that
///   newest end (see `last_months_window`).
///
/// Periods are joined, not added up, so two statements for the same month cover one
/// month, not two. One quarterly statement or three monthly ones both pass (owner
/// decision, 2026-12-09). Parts of a period outside the window are ignored.
fn covers_last_months(
    usable: &[(usize, &DocumentFields)],
    as_of: NaiveDate,
    months: u32,
) -> RuleResult {
    let check = Check::Rule(Rule::CoversLastMonths(months));
    if usable.is_empty() {
        return result(check, Outcome::Fail, "no usable candidate".to_string());
    }

    let mut periods = Vec::new();
    let mut missing_period = None;
    for (n, doc) in usable {
        match (doc.period_start, doc.period_end) {
            (Some(_), Some(e)) if e > as_of => {
                return result(
                    check,
                    Outcome::Fail,
                    format!("candidate {n} ends {e}, after the as-of date {as_of}"),
                );
            }
            (Some(s), Some(e)) => periods.push((s, e)),
            _ => missing_period = missing_period.or(Some(*n)),
        }
    }

    let Some(newest_end) = periods.iter().map(|(_, e)| *e).max() else {
        // Every candidate lacks a full period: the user has to tell us.
        return result(
            check,
            Outcome::Unknown,
            "no full period found on any candidate".to_string(),
        );
    };
    let age = (as_of - newest_end).num_days();
    if age > MAX_NEWEST_AGE_DAYS {
        // An undated candidate might be the newer one: ask, don't reject.
        let outcome = if missing_period.is_some() {
            Outcome::Unknown
        } else {
            Outcome::Fail
        };
        return result(
            check,
            outcome,
            format!(
                "newest period ends {newest_end}, {age} days before {as_of} \
                 (limit {MAX_NEWEST_AGE_DAYS})"
            ),
        );
    }

    let Some((start, end)) = last_months_window(newest_end, months) else {
        return result(
            check,
            Outcome::Unknown,
            "cannot work out the date window".to_string(),
        );
    };
    let window = format!("{start} to {end}");

    // Walk the window day by day (about 90 days for 3 months): plain and easy to check.
    let mut day = start;
    while day <= end {
        let covered = periods.iter().any(|(s, e)| *s <= day && day <= *e);
        if !covered {
            // A candidate without a full period might cover the gap: ask, don't reject.
            if let Some(n) = missing_period {
                return result(
                    check,
                    Outcome::Unknown,
                    format!("candidate {n} has no full period, and {day} is not covered"),
                );
            }
            return result(
                check,
                Outcome::Fail,
                format!("{day} is not covered (window {window})"),
            );
        }
        match day.succ_opt() {
            Some(next) => day = next,
            None => break,
        }
    }
    result(check, Outcome::Pass, format!("covers {window}"))
}

#[cfg(test)]
mod tests {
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
}
