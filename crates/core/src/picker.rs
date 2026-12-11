//! Rules-only picking, no model: for `--no-planner`, and the fallback when an agent run on
//! a pack fails (spec §7). It only orders and narrows; the rules live in `rules`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::NaiveDate;

use crate::db::{DbError, IndexDb};
use crate::dupes::near_duplicate;
use crate::extract::{Page, extraction_version};
use crate::packs::{Pack, Requirement, Rule};
use crate::rules::set::{
    Candidate, check_requirement, last_months_window, latest_complete_tax_year,
};
use crate::rules::{Check, Outcome, OwnerProfile, RuleResult};
use crate::verify::{ItemStatus, VerifiedItem, VerifiedPlan, Warning};

/// A file that may fill a slot. Each copy of one hash gets one, so later copies can be
/// listed as duplicates.
#[derive(Clone)]
pub struct Offered {
    pub path: String,
    pub candidate: Candidate,
    /// The extracted text, for the near-duplicate check. Empty if none is cached.
    pub text: String,
    /// Some page was read by the vision model: a scan or a photo. When a scan and a PDF
    /// hold the same document, the PDF is kept.
    pub transcribed: bool,
}

/// A file still in the running for a slot, with the results of its own checks.
pub type Kept = Vec<(Offered, Vec<RuleResult>)>;

/// A file the picker left out, and why.
pub struct Rejected {
    pub offered: Offered,
    pub results: Vec<RuleResult>,
    /// A stable code from `docs/cli.md` (the `REJECT_*` constants).
    pub code: &'static str,
    pub message: String,
}

// The `rejected_because` codes. They are part of the contract: evals match on them.
pub const REJECT_FAILED_CHECK: &str = "failed_check";
pub const REJECT_OTHER_PERSON: &str = "other_person";
pub const REJECT_DUPLICATE: &str = "duplicate";
pub const REJECT_ENDS_AFTER_AS_OF: &str = "ends_after_as_of";
pub const REJECT_NOT_LATEST_TAX_YEAR: &str = "not_latest_tax_year";
pub const REJECT_OUTSIDE_WINDOW: &str = "outside_window";
pub const REJECT_NOT_NEWEST: &str = "not_newest";
pub const REJECT_NOT_CHOSEN: &str = "not_chosen";

pub const EXACT_COPY_MESSAGE: &str = "same content as another file offered for this slot";
pub const NEAR_COPY_MESSAGE: &str =
    "the same document as another file offered for this slot (a scan, photo or re-saved copy)";

/// What the picker decided for one requirement.
pub struct Picked {
    pub status: ItemStatus,
    pub set_checks: Vec<RuleResult>,
    pub chosen: Kept,
    pub rejected: Vec<Rejected>,
    /// The planner's reason; `None` from the rules-only picker.
    pub rationale: Option<String>,
}

/// Every classified file of the latest run, by path, with its text, plus how many hashes
/// had no classification.
pub fn classified_files(db: &IndexDb) -> Result<(Vec<Offered>, usize), DbError> {
    let mut files = db.current_files()?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let version = extraction_version();

    let mut offered: Vec<Offered> = Vec::new();
    let mut unclassified = 0;
    let mut seen_hashes = HashSet::new();
    for file in files {
        let first_copy = seen_hashes.insert(file.hash.clone());
        let classification = db.classification(&file.hash)?;
        let Some(classification) = classification else {
            // Two copies of an unclassified file are one file to classify.
            if first_copy {
                unclassified += 1;
            }
            continue;
        };
        let pages = db.extraction(&file.hash, &version)?.unwrap_or_default();
        offered.push(Offered {
            path: path_text(&file.path),
            candidate: Candidate {
                hash: file.hash,
                fields: classification.fields,
            },
            text: page_text(&pages),
            transcribed: pages
                .iter()
                .any(|page| matches!(page, Page::Transcribed { .. })),
        });
    }
    Ok((offered, unclassified))
}

/// The text of every page that has some. Only its words matter to the near-duplicate
/// check, so the separator does not.
fn page_text(pages: &[Page]) -> String {
    let texts: Vec<&str> = pages
        .iter()
        .filter_map(|page| match page {
            Page::Text(text) => Some(text.as_str()),
            Page::Transcribed { text, .. } => Some(text.as_str()),
            Page::NoTextLayer => None,
        })
        .collect();
    texts.join("\n\n")
}

/// The copy to use per hash: the first without a ` (n)` suffix (a browser adds ` (1)` on
/// a re-download), else the first by path.
pub fn preferred_paths<'a>(
    paths: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashMap<String, String> {
    let mut sorted: Vec<(&str, &str)> = paths.collect();
    sorted.sort();
    let mut chosen: HashMap<String, String> = HashMap::new();
    for (path, hash) in sorted {
        match chosen.get(hash) {
            None => {
                chosen.insert(hash.to_string(), path.to_string());
            }
            Some(kept) if is_numbered_copy(kept) && !is_numbered_copy(path) => {
                chosen.insert(hash.to_string(), path.to_string());
            }
            Some(_) => {}
        }
    }
    chosen
}

/// Rules-only picking: offer one copy per document, drop files failing their own checks
/// (`unknown` doesn't reject), narrow by the set rules, then check the kept set again.
pub fn pick(
    req: &Requirement,
    offered: &[Offered],
    as_of: NaiveDate,
    owner: &OwnerProfile,
) -> Picked {
    let of_type: Vec<&Offered> = offered
        .iter()
        .filter(|o| req.doc_types.contains(&o.candidate.fields.doc_type))
        .collect();
    let preferred = preferred_paths(
        of_type
            .iter()
            .map(|o| (o.path.as_str(), o.candidate.hash.as_str())),
    );
    let mut accepted: Vec<Offered> = Vec::new();
    let mut duplicates: Vec<Offered> = Vec::new();
    for o in of_type {
        if preferred.get(&o.candidate.hash) == Some(&o.path) {
            accepted.push(o.clone());
        } else {
            duplicates.push(o.clone());
        }
    }

    let first = check_requirement(req, &candidates(&accepted), as_of, owner);
    // A duplicate has the same content, so it shows the first copy's results.
    let mut results_by_hash: HashMap<String, Vec<RuleResult>> = HashMap::new();
    for (o, results) in accepted.iter().zip(&first.per_candidate) {
        results_by_hash.insert(o.candidate.hash.clone(), results.clone());
    }
    let mut rejected = Vec::new();
    for o in duplicates {
        let results = results_by_hash
            .get(&o.candidate.hash)
            .cloned()
            .unwrap_or_default();
        rejected.push(Rejected {
            offered: o,
            results,
            code: REJECT_DUPLICATE,
            message: EXACT_COPY_MESSAGE.to_string(),
        });
    }
    let near_copies = near_copies(&accepted);

    // Each kept file carries its first-run results, shown if a later step drops it.
    let mut kept: Kept = Vec::new();
    // Files of an accepted type that are not someone else's: with none, the owner has
    // no such document, so the slot is `missing` rather than a `problem`.
    let mut owner_files = 0;
    for ((o, results), near_copy) in accepted.iter().zip(first.per_candidate).zip(near_copies) {
        if near_copy {
            // Same document, so the same fields and results as the file it copies: it
            // adds nothing to the owner's files.
            rejected.push(Rejected {
                offered: o.clone(),
                results,
                code: REJECT_DUPLICATE,
                message: NEAR_COPY_MESSAGE.to_string(),
            });
            continue;
        }
        if !is_other_person(&results) {
            owner_files += 1;
        }
        match failed_check_rejection(&results) {
            None => kept.push((o.clone(), results)),
            Some((code, message)) => rejected.push(Rejected {
                offered: o.clone(),
                results,
                code,
                message,
            }),
        }
    }

    for rule in &req.rules {
        kept = match *rule {
            Rule::LatestTaxYear => keep_latest_tax_year(kept, &mut rejected, as_of),
            Rule::CoversLastMonths(months) => keep_last_months(kept, &mut rejected, as_of, months),
            Rule::MostRecent => keep_newest(kept, &mut rejected),
            // These pick nothing: they are checked file by file, or (consecutive months)
            // on whatever the window kept.
            Rule::NotExpired
            | Rule::MaxAgeDays(_)
            | Rule::NameMatchesOwner
            | Rule::ConsecutiveMonths => kept,
        };
    }

    let kept: Vec<Offered> = kept.into_iter().map(|(o, _)| o).collect();
    let second = check_requirement(req, &candidates(&kept), as_of, owner);
    let set_ok = second
        .set_results
        .iter()
        .all(|r| r.outcome == Outcome::Pass);
    let files_ok = second
        .per_candidate
        .iter()
        .flatten()
        .all(|r| r.outcome == Outcome::Pass);
    let status = if owner_files == 0 && !req.optional {
        ItemStatus::Missing
    } else if set_ok && files_ok {
        ItemStatus::Ok
    } else {
        ItemStatus::Problem
    };

    // Rejected files are listed in path order, whichever step left them out.
    rejected.sort_by(|a, b| a.offered.path.cmp(&b.offered.path));
    Picked {
        status,
        set_checks: second.set_results,
        chosen: kept.into_iter().zip(second.per_candidate).collect(),
        rejected,
        rationale: None,
    }
}

/// Which accepted files are near duplicates of a kept one. A text-layer copy is kept over
/// a scan, then a name without ` (n)`, then by path (capitals sort first).
fn near_copies(accepted: &[Offered]) -> Vec<bool> {
    let mut order: Vec<usize> = (0..accepted.len()).collect();
    order.sort_by_key(|&i| {
        let o = &accepted[i];
        (o.transcribed, is_numbered_copy(&o.path), o.path.clone())
    });
    let mut copies = vec![false; accepted.len()];
    let mut kept: Vec<&Offered> = Vec::new();
    for i in order {
        let o = &accepted[i];
        let copy_of_kept = kept.iter().any(|k| is_near_copy(k, o));
        if copy_of_kept {
            copies[i] = true;
        } else {
            kept.push(o);
        }
    }
    copies
}

pub fn is_near_copy(a: &Offered, b: &Offered) -> bool {
    near_duplicate(&a.candidate.fields, &a.text, &b.candidate.fields, &b.text).is_some()
}

/// True when `name_matches_owner` fails: the document is someone else's.
fn is_other_person(results: &[RuleResult]) -> bool {
    results
        .iter()
        .any(|r| r.check == Check::Rule(Rule::NameMatchesOwner) && r.outcome == Outcome::Fail)
}

/// The rejection for a file whose own checks fail, or `None` if none fails.
pub fn failed_check_rejection(results: &[RuleResult]) -> Option<(&'static str, String)> {
    let failed: Vec<Check> = results
        .iter()
        .filter(|r| r.outcome == Outcome::Fail)
        .map(|r| r.check)
        .collect();
    if failed.is_empty() {
        None
    } else if is_other_person(results) {
        // Someone else's document is never the owner's, whatever else fails, so this
        // code wins over `failed_check`. The message holds no name (spec §11).
        Some((
            REJECT_OTHER_PERSON,
            "the name on it does not match the owner".to_string(),
        ))
    } else {
        let names: Vec<&str> = failed.iter().map(|c| check_name(*c).0).collect();
        Some((REJECT_FAILED_CHECK, format!("failed: {}", names.join(", "))))
    }
}

/// The rules-only result as a plan to save, with the picker's own statuses, so the saved
/// plan says what the JSON said.
pub fn rules_plan(pack: &Pack, picks: &[Picked], as_of: NaiveDate) -> VerifiedPlan {
    let mut items = Vec::new();
    for (req, picked) in pack.requirements.iter().zip(picks) {
        let mut warnings = Vec::new();
        for result in &picked.set_checks {
            push_warning(&mut warnings, result, None);
        }
        for (i, (_, results)) in picked.chosen.iter().enumerate() {
            for result in results {
                push_warning(&mut warnings, result, Some(i + 1));
            }
        }
        items.push(VerifiedItem {
            requirement_id: req.id.clone(),
            status: picked.status,
            hashes: picked
                .chosen
                .iter()
                .map(|(o, _)| o.candidate.hash.clone())
                .collect(),
            rationale: None,
            warnings,
        });
    }
    VerifiedPlan {
        pack_id: pack.id.clone(),
        as_of,
        items,
    }
}

/// Adds `result` to `warnings` unless it passed, as verify does.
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

/// True for a name like `payslip (1).pdf` or `scan (12)`: the ` (n)` a browser or Finder
/// adds to a second copy, just before the extension.
fn is_numbered_copy(path: &str) -> bool {
    let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some(inside) = stem
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
        .map(|(_, number)| number)
    else {
        return false;
    };
    !inside.is_empty() && inside.chars().all(|c| c.is_ascii_digit())
}

/// Splits `kept` with `keep`: the files it refuses go to `rejected` with `code` and the
/// message it returns.
fn split(
    kept: Kept,
    rejected: &mut Vec<Rejected>,
    code: &'static str,
    keep: impl Fn(&Offered) -> Result<(), String>,
) -> Kept {
    let mut still_kept = Vec::new();
    for (offered, results) in kept {
        match keep(&offered) {
            Ok(()) => still_kept.push((offered, results)),
            Err(message) => rejected.push(Rejected {
                offered,
                results,
                code,
                message,
            }),
        }
    }
    still_kept
}

/// `latest_tax_year`: when some file is for the latest complete tax year, keep only
/// those. When none is, keep them all, so the rule reports what is wrong.
fn keep_latest_tax_year(kept: Kept, rejected: &mut Vec<Rejected>, as_of: NaiveDate) -> Kept {
    let (start, end) = latest_complete_tax_year(as_of);
    // The same test as the rule in core: the end must match, and the start when known.
    let is_latest = |o: &Offered| {
        let fields = &o.candidate.fields;
        fields.period_end == Some(end) && fields.period_start.is_none_or(|s| s == start)
    };
    if !kept.iter().any(|(o, _)| is_latest(o)) {
        return kept;
    }
    split(kept, rejected, REJECT_NOT_LATEST_TAX_YEAR, |o| {
        if is_latest(o) {
            Ok(())
        } else {
            Err(format!("not for the tax year {start} to {end}"))
        }
    })
}

/// `covers_last_months(n)`: drop periods ending after `as_of` or before the window. A
/// file without a full period is kept, so the rule reports it.
fn keep_last_months(
    kept: Kept,
    rejected: &mut Vec<Rejected>,
    as_of: NaiveDate,
    months: u32,
) -> Kept {
    let kept = split(kept, rejected, REJECT_ENDS_AFTER_AS_OF, |o| {
        match o.candidate.fields.period_end {
            Some(end) if end > as_of => {
                Err(format!("period ends {end}, after the as-of date {as_of}"))
            }
            _ => Ok(()),
        }
    });

    // Only full periods count, as in the rule.
    let full_period_end = |o: &Offered| {
        let fields = &o.candidate.fields;
        fields.period_start.and(fields.period_end)
    };
    let newest_end = kept.iter().filter_map(|(o, _)| full_period_end(o)).max();
    let Some((window_start, window_end)) =
        newest_end.and_then(|end| last_months_window(end, months))
    else {
        return kept;
    };
    split(
        kept,
        rejected,
        REJECT_OUTSIDE_WINDOW,
        |o| match full_period_end(o) {
            Some(end) if end < window_start => Err(format!(
                "period ends {end}, before the {months}-month window {window_start} to {window_end}"
            )),
            _ => Ok(()),
        },
    )
}

/// `most_recent`: keep the newest by issue date. With a date missing all are kept and the
/// rule says `unknown`; on a tie the first path wins.
fn keep_newest(kept: Kept, rejected: &mut Vec<Rejected>) -> Kept {
    if kept.len() < 2 {
        return kept;
    }
    let mut best: Option<(usize, NaiveDate)> = None;
    for (i, (o, _)) in kept.iter().enumerate() {
        let Some(date) = o.candidate.fields.issue_date else {
            return kept;
        };
        match best {
            Some((_, best_date)) if best_date >= date => {}
            _ => best = Some((i, date)),
        }
    }
    let Some((newest_at, newest_date)) = best else {
        return kept;
    };
    let mut still_kept = Vec::new();
    for (i, (offered, results)) in kept.into_iter().enumerate() {
        if i == newest_at {
            still_kept.push((offered, results));
        } else {
            rejected.push(Rejected {
                offered,
                results,
                code: REJECT_NOT_NEWEST,
                message: format!("a file issued {newest_date} is newer"),
            });
        }
    }
    still_kept
}

pub fn candidates(offered: &[Offered]) -> Vec<Candidate> {
    offered.iter().map(|o| o.candidate.clone()).collect()
}

/// The contract name of a check, and its number if it has one.
pub fn check_name(check: Check) -> (&'static str, Option<u32>) {
    // No `_ =>` arm on purpose: a new check or rule must get its contract name by hand.
    match check {
        Check::Count(n) => ("count", Some(n)),
        Check::NoDuplicateFiles => ("no_duplicate_files", None),
        Check::DocType => ("doc_type", None),
        Check::Rule(rule) => match rule {
            Rule::MaxAgeDays(n) | Rule::CoversLastMonths(n) => (rule.name(), Some(n)),
            Rule::NotExpired
            | Rule::MostRecent
            | Rule::NameMatchesOwner
            | Rule::LatestTaxYear
            | Rule::ConsecutiveMonths => (rule.name(), None),
        },
    }
}

/// Paths in the index are always valid UTF-8 (the database stores them as text).
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_numbered_copy_is_a_name_ending_in_space_bracketed_digits() {
        assert!(is_numbered_copy("/d/p60-2025-26 (1).pdf"));
        assert!(is_numbered_copy("/d/scan (12)"));
        assert!(!is_numbered_copy("/d/p60-2025-26.pdf"));
        assert!(!is_numbered_copy("/d/statement (draft).pdf"));
        assert!(!is_numbered_copy("/d/statement(1).pdf"));
        assert!(!is_numbered_copy("/d/statement ().pdf"));
    }

    #[test]
    fn the_preferred_copy_is_the_first_without_a_number() {
        let paths = [
            ("/d/b (1).pdf", "h1"),
            ("/d/b.pdf", "h1"),
            ("/d/a (2).pdf", "h2"),
            ("/d/a (1).pdf", "h2"),
        ];
        let preferred = preferred_paths(paths.into_iter());
        assert_eq!(preferred["h1"], "/d/b.pdf");
        assert_eq!(preferred["h2"], "/d/a (1).pdf");
    }

    /// A payslip with the given text, as read from a text layer or by the vision model.
    fn payslip(path: &str, text: &str, transcribed: bool) -> Offered {
        let date = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
        Offered {
            path: path.to_string(),
            candidate: Candidate {
                hash: format!("hash of {path}"),
                fields: crate::types::DocumentFields {
                    doc_type: crate::types::DocType::Payslip,
                    confidence: 0.9,
                    person_name: Some("Alex Example".into()),
                    issue_date: None,
                    expiry_date: None,
                    period_start: date("2026-09-01"),
                    period_end: date("2026-09-30"),
                    issuer: None,
                    evidence: None,
                },
            },
            text: text.to_string(),
            transcribed,
        }
    }

    #[test]
    fn of_a_scan_and_its_pdf_the_pdf_is_kept_though_the_scan_sorts_first() {
        let text = "Payslip Example Ltd September 2026 net pay 2,100.00";
        let accepted = [
            payslip("/d/Scan 14.pdf", text, true),
            payslip("/d/payslip-2026-09.pdf", text, false),
        ];
        assert_eq!(near_copies(&accepted), [true, false]);
    }

    #[test]
    fn of_two_text_layer_copies_the_unnumbered_one_is_kept() {
        let text = "Payslip Example Ltd September 2026 net pay 2,100.00";
        let accepted = [
            payslip("/d/pay (1).pdf", text, false),
            payslip("/d/pay-resaved.pdf", text, false),
        ];
        assert_eq!(near_copies(&accepted), [true, false]);
        // Different text is not a copy, whatever the fields say.
        let other = payslip("/d/other.pdf", "something else entirely", false);
        assert_eq!(near_copies(&[accepted[1].clone(), other]), [false, false]);
    }
}
