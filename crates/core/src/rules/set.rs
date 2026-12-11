//! Rules over the documents offered for one requirement: the verify step of spec §7.5.
//! Reasons say "candidate 1", never a path or file name.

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

/// Checks one requirement's candidates. Wrong-type files and second copies get their own
/// results but stay out of set rules, so a P45 can't fill a P60 slot.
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

/// `most_recent`: names the newest candidate. With a missing issue date it can't tell,
/// so the answer is `Unknown`.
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

/// The latest UK tax year (6 April to 5 April) fully ended on `as_of`: on 5 April the
/// current one still has a day to run.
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

/// The (year, month) a document is for, from its period end: the start can fall in the
/// month before.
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

/// How old the newest statement may be (owner decision, PR #25): older means the latest
/// one is missing.
const MAX_NEWEST_AGE_DAYS: i64 = 31;

/// The `n` months back from the newest period end, from the day after: 2026-02-19 gives
/// 2025-11-20 to 2026-02-19; a month end gives whole months.
pub fn last_months_window(newest_end: NaiveDate, months: u32) -> Option<(NaiveDate, NaiveDate)> {
    let start = newest_end
        .succ_opt()?
        .checked_sub_months(Months::new(months))?;
    Some((start, newest_end))
}

/// `covers_last_months(n)` (PR #25): nothing ends after `as_of`, the newest ends within
/// 31 days, and the joined periods cover the window (overlaps count once).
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
mod tests;
