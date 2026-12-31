//! Why a slot is empty or incomplete, in sentences a small model can pass on. The rules'
//! own words ("no usable candidate") made it call an expired passport just "missing".

use chrono::{Datelike, Days, Months, NaiveDate};

use crate::packs::{Requirement, Rule};
use crate::picker::Picked;
use crate::planner::PlanDoc;
use crate::rules::set::last_months_window;
use crate::rules::{Check, Outcome, OwnerProfile, RuleResult, plain_words};
use crate::types::{DocType, DocumentFields};

/// The most reasons given for one slot: a few old bills are enough to make the point.
const MAX_REASONS: usize = 3;

pub(super) fn day(date: NaiveDate) -> String {
    date.format("%-d %B %Y").to_string()
}

pub(super) fn type_words(doc_type: DocType) -> String {
    doc_type.as_str().replace('_', " ")
}

/// Why the rules found nothing for `req`: the files they refused, each with its reason.
pub(super) fn why_empty(
    req: &Requirement,
    picked: &Picked,
    documents: &[PlanDoc],
    owner: &OwnerProfile,
) -> Vec<String> {
    let mut why: Vec<String> = Vec::new();
    for refused in &picked.rejected {
        let candidate = &refused.offered.candidate;
        let Some(doc) = documents.iter().find(|doc| doc.hash == candidate.hash) else {
            continue;
        };
        // Someone else's document explains nothing, unless it may be the owner's other name.
        let other_person = refused
            .results
            .iter()
            .any(|r| r.check == Check::Rule(Rule::NameMatchesOwner) && r.outcome == Outcome::Fail);
        if other_person && !shares_a_name(&doc.fields, owner) {
            continue;
        }
        for reason in failed_checks(doc, &refused.results, owner) {
            if !why.contains(&reason) {
                why.push(reason);
            }
        }
    }
    why.truncate(MAX_REASONS);
    if why.is_empty() {
        let types: Vec<String> = req.doc_types.iter().map(|t| type_words(*t)).collect();
        why.push(format!("the user has no {}", types.join(" or ")));
    }
    why
}

/// One document's failed checks, naming it as `[d3]`.
pub(super) fn failed_checks(
    doc: &PlanDoc,
    results: &[RuleResult],
    owner: &OwnerProfile,
) -> Vec<String> {
    let id = &doc.id;
    let kind = type_words(doc.fields.doc_type);
    results
        .iter()
        .filter(|result| result.outcome == Outcome::Fail)
        .map(|result| match (result.check, &doc.fields) {
            (
                Check::Rule(Rule::NotExpired),
                DocumentFields {
                    expiry_date: Some(expiry),
                    ..
                },
            ) => format!("the {kind} [{id}] expired on {}", day(*expiry)),
            (
                Check::Rule(Rule::MaxAgeDays(limit)),
                DocumentFields {
                    issue_date: Some(issued),
                    ..
                },
            ) => format!(
                "the {kind} [{id}] is too old: it is from {}, and it must be from the last {limit} days",
                day(*issued)
            ),
            (
                Check::Rule(Rule::NameMatchesOwner),
                DocumentFields {
                    person_name: Some(name),
                    ..
                },
            ) => format!(
                "the {kind} [{id}] is in a different name, {name}, not {}",
                owner.name
            ),
            _ => format!("the {kind} [{id}]: {}", result.reason),
        })
        .collect()
}

fn shares_a_name(fields: &DocumentFields, owner: &OwnerProfile) -> bool {
    let on_document = plain_words(fields.person_name.as_deref().unwrap_or_default());
    plain_words(&owner.name)
        .iter()
        .any(|word| on_document.contains(word))
}

/// The months a "last 3 months" slot needs and `chosen` does not cover.
pub(super) fn missing_months(
    req: &Requirement,
    chosen: &[&PlanDoc],
    as_of: NaiveDate,
) -> Option<String> {
    let months = req.rules.iter().find_map(|rule| match rule {
        Rule::CoversLastMonths(months) => Some(*months),
        _ => None,
    })?;
    let newest_end = chosen
        .iter()
        .filter_map(|doc| doc.fields.period_end)
        .max()
        .filter(|end| (0..=31).contains(&(as_of - *end).num_days()));
    // With no recent file, the last whole month before the as-of date is the newest needed.
    let newest_end = match newest_end {
        Some(end) => end,
        None => as_of.with_day(1)?.pred_opt()?,
    };
    // Some pay periods run from the 6th to the 5th: those have no month to name.
    let by_month = chosen
        .iter()
        .filter_map(|doc| doc.fields.period_start)
        .all(|start| start.day() == 1);
    let mut missing = Vec::new();
    for back in (0..months).rev() {
        let (start, _) = last_months_window(newest_end, back + 1)?;
        let end = start.checked_add_months(Months::new(1))?.pred_opt()?;
        let middle = start + Days::new(14);
        let covered = chosen.iter().any(|doc| {
            let (from, to) = (doc.fields.period_start, doc.fields.period_end);
            from.is_some_and(|from| from <= middle) && to.is_some_and(|to| to >= middle)
        });
        if !covered {
            missing.push(if by_month {
                middle.format("%B %Y").to_string()
            } else {
                format!("{} to {}", day(start), day(end))
            });
        }
    }
    let kind = type_words(*req.doc_types.first()?);
    (!missing.is_empty()).then(|| format!("there is no {kind} for {}", missing.join(" and ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packs::parse_pack;
    use crate::planner::fixtures::{date, documents, fields};

    const PACK: &str = "
id: test
name: Test
requirements:
  - id: payslips
    label: Payslips
    doc_types: [payslip]
    count: 3
    rules: [{ covers_last_months: 3 }]
";

    fn missing(periods: &[(&str, &str)], as_of: &str) -> Option<String> {
        let payslips: Vec<PlanDoc> = periods
            .iter()
            .map(|(from, to)| {
                let mut payslip = documents()[0].clone();
                payslip.fields = fields(DocType::Payslip);
                payslip.fields.period_start = date(from);
                payslip.fields.period_end = date(to);
                payslip
            })
            .collect();
        let pack = parse_pack(PACK).unwrap();
        let chosen: Vec<&PlanDoc> = payslips.iter().collect();
        missing_months(&pack.requirements[0], &chosen, as_of.parse().unwrap())
    }

    #[test]
    fn a_missing_pay_period_is_named_by_its_own_dates() {
        let february = ("2026-02-06", "2026-03-05");
        let march = ("2026-03-06", "2026-04-05");
        assert_eq!(
            missing(&[february, march], "2026-04-10").unwrap(),
            "there is no payslip for 6 January 2026 to 5 February 2026"
        );
        let january = ("2026-01-06", "2026-02-05");
        assert_eq!(missing(&[january, february, march], "2026-04-10"), None);
    }

    #[test]
    fn a_missing_calendar_month_is_named_by_its_name() {
        let february = ("2026-02-01", "2026-02-28");
        let march = ("2026-03-01", "2026-03-31");
        assert_eq!(
            missing(&[february, march], "2026-04-10").unwrap(),
            "there is no payslip for January 2026"
        );
    }
}
