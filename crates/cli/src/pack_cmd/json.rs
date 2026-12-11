//! The `aidm pack` JSON and text output. Field names are spelled out here, not taken from
//! core, so a rename in core can't silently change the contract.

use std::path::Path;

use aidm_core::packs::Requirement;
use aidm_core::picker::{Offered, Picked, Rejected, check_name};
use aidm_core::rules::{Outcome, RuleResult};
use serde::Serialize;

/// The whole `--json` document. Field names and types are part of the contract.
#[derive(Serialize)]
pub(super) struct JsonOutput {
    pub(super) pack: JsonPack,
    pub(super) as_of: String,
    pub(super) complete: bool,
    pub(super) requirements: Vec<JsonRequirement>,
    pub(super) stats: JsonStats,
    /// The saved plan, for `aidm apply <plan-id>`.
    pub(super) plan_id: i64,
    /// Who chose the files: `model` (the planner) or `rules` (the rules-only picker).
    pub(super) planned_by: &'static str,
    pub(super) warnings: Vec<JsonWarning>,
}

#[derive(Serialize)]
pub(super) struct JsonPack {
    pub(super) id: String,
    pub(super) name: String,
}

#[derive(Serialize)]
pub(super) struct JsonRequirement {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) optional: bool,
    /// `ok`, `problem` or `missing`.
    pub(super) status: &'static str,
    /// Checks on the chosen set as a whole (count, duplicates, multi-document rules).
    pub(super) checks: Vec<JsonCheck>,
    pub(super) chosen: Vec<JsonFile>,
    pub(super) rejected: Vec<JsonFile>,
    /// The planner's reason for its choice; `null` from the rules-only picker.
    pub(super) rationale: Option<String>,
}

/// One file offered for a requirement. Spelled out (not core's types) so a rename in
/// core cannot silently change the contract.
#[derive(Serialize)]
pub(super) struct JsonFile {
    pub(super) path: String,
    pub(super) hash: String,
    pub(super) doc_type: String,
    /// The checks on this file alone: doc type, then the pack's single-document rules.
    pub(super) checks: Vec<JsonCheck>,
    /// Why a rejected file was left out, as a stable code; `null` for a chosen file.
    pub(super) rejected_because: Option<&'static str>,
    /// The same, for a person to read (may hold dates, never a name); `null` for a
    /// chosen file. Wording may change: match on `rejected_because`.
    pub(super) rejected_message: Option<String>,
    /// Always `null`: the planner gives one reason per requirement, not per file.
    /// Kept so a per-file reason can be added without changing the shape.
    pub(super) rationale: Option<String>,
}

#[derive(Serialize)]
pub(super) struct JsonCheck {
    /// The rule name as written in pack YAML, or `count`, `no_duplicate_files`, `doc_type`.
    pub(super) check: &'static str,
    /// The rule's number (`max_age_days`, `covers_last_months`, `count`), else `null`.
    pub(super) value: Option<u32>,
    /// `pass`, `fail` or `unknown`.
    pub(super) outcome: &'static str,
    pub(super) reason: String,
}

#[derive(Serialize)]
pub(super) struct JsonStats {
    pub(super) ok: usize,
    pub(super) problem: usize,
    pub(super) missing: usize,
    /// Distinct files (by hash) in the latest index run with no stored classification,
    /// so they could not be offered for any requirement.
    pub(super) unclassified_files: usize,
}

/// Something the user should know about how the plan was made. Also printed on stderr.
#[derive(Serialize)]
pub(super) struct JsonWarning {
    /// A stable code from `docs/cli.md` (the `WARN_*` constants).
    pub(super) code: &'static str,
    pub(super) message: String,
}

// The warning codes. Part of the contract.
pub(super) const WARN_PLANNER_FAILED: &str = "planner_failed";
pub(super) const WARN_PLANNER_SKIPPED: &str = "planner_skipped";

pub(super) fn json_requirement(req: &Requirement, picked: Picked) -> JsonRequirement {
    JsonRequirement {
        id: req.id.clone(),
        label: req.label.clone(),
        optional: req.optional,
        status: picked.status.as_str(),
        checks: picked.set_checks.iter().map(json_check).collect(),
        chosen: picked
            .chosen
            .iter()
            .map(|(o, results)| json_file(o, results, None))
            .collect(),
        rejected: picked
            .rejected
            .iter()
            .map(|r| json_file(&r.offered, &r.results, Some(r)))
            .collect(),
        rationale: picked.rationale,
    }
}

pub(super) fn json_file(
    o: &Offered,
    results: &[RuleResult],
    rejected: Option<&Rejected>,
) -> JsonFile {
    JsonFile {
        path: o.path.clone(),
        hash: o.candidate.hash.clone(),
        doc_type: o.candidate.fields.doc_type.as_str().to_string(),
        checks: results.iter().map(json_check).collect(),
        rejected_because: rejected.map(|r| r.code),
        rejected_message: rejected.map(|r| r.message.clone()),
        rationale: None,
    }
}

pub(super) fn json_check(result: &RuleResult) -> JsonCheck {
    let (check, value) = check_name(result.check);
    JsonCheck {
        check,
        value,
        outcome: match result.outcome {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::Unknown => "unknown",
        },
        reason: result.reason.clone(),
    }
}

pub(super) fn print_summary(output: &JsonOutput) {
    println!(
        "{} as of {} (plan {}, picked by {})",
        output.pack.name, output.as_of, output.plan_id, output.planned_by
    );
    for req in &output.requirements {
        let files: Vec<&str> = req.chosen.iter().map(|f| file_name(&f.path)).collect();
        println!("{}: {} ({})", req.id, req.status, files.join(", "));
        if let Some(rationale) = &req.rationale {
            println!("  why: {rationale}");
        }
        for check in req
            .checks
            .iter()
            .chain(req.chosen.iter().flat_map(|f| f.checks.iter()))
            .filter(|c| c.outcome != "pass")
        {
            println!("  {} {}: {}", check.outcome, check.check, check.reason);
        }
    }
    println!(
        "{} ok, {} problem, {} missing.",
        output.stats.ok, output.stats.problem, output.stats.missing
    );
}

pub(super) fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}
