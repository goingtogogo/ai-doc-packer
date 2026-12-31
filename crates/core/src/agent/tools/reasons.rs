//! Why a slot is empty or incomplete, in sentences a small model can pass on. The rules'
//! own words ("no usable candidate") made it call an expired passport just "missing".

use chrono::{Datelike, Months, NaiveDate};

use crate::packs::{Requirement, Rule};
use crate::picker::Picked;
use crate::planner::PlanDoc;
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
                "the {kind} [{id}] is in a different name, {name}, not {}. If that is also their \
                 name, they can add it in Settings",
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
    let last = match newest_end {
        Some(end) => end.with_day(15)?,
        None => as_of.with_day(15)? - Months::new(1),
    };
    let missing: Vec<String> = (0..months)
        .rev()
        .map(|back| last - Months::new(back))
        .filter(|middle| {
            !chosen.iter().any(|doc| {
                let (start, end) = (doc.fields.period_start, doc.fields.period_end);
                start.is_some_and(|start| start <= *middle) && end.is_some_and(|end| end >= *middle)
            })
        })
        .map(|middle| middle.format("%B %Y").to_string())
        .collect();
    let kind = type_words(*req.doc_types.first()?);
    (!missing.is_empty()).then(|| format!("there is no {kind} for {}", missing.join(" and ")))
}
