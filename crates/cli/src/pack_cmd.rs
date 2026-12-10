//! `aidm pack <id>`: pick files for each requirement of a pack from the stored
//! classifications, and check them with the deterministic rules. No model is called.
//! Output contract: `docs/cli.md`.
//!
//! The picker here is rules only, a stand-in until the Week 3 planner (spec §7.4) chooses
//! files with a model; it then moves into core next to the planner. The rules themselves
//! live in core and are never re-implemented here.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use aidm_core::db::IndexDb;
use aidm_core::packs::{Pack, Requirement, Rule, load_pack};
use aidm_core::rules::set::{
    Candidate, check_requirement, last_months_window, latest_complete_tax_year,
};
use aidm_core::rules::{Check, Outcome, OwnerProfile, RuleResult};
use anyhow::{Context, bail};
use chrono::NaiveDate;
use serde::Serialize;

use crate::index_cmd::default_db_path;

/// A requirement's status. `missing`: no file of an accepted type was found (an empty
/// optional slot is `ok`). `problem`: files were found, but a check failed or is unknown.
const STATUS_OK: &str = "ok";
const STATUS_PROBLEM: &str = "problem";
const STATUS_MISSING: &str = "missing";

/// Everything `aidm pack` was given on the command line.
pub struct PackArgs {
    pub pack_id: String,
    /// Already resolved: `main` puts today's date here when `--as-of` is left out.
    pub as_of: NaiveDate,
    pub packs_dir: PathBuf,
    pub owner: String,
    pub owner_aliases: Vec<String>,
    pub db: Option<PathBuf>,
    pub json: bool,
}

/// The whole `--json` document. Field names and types are part of the contract.
#[derive(Serialize)]
struct JsonOutput {
    pack: JsonPack,
    as_of: String,
    complete: bool,
    requirements: Vec<JsonRequirement>,
    stats: JsonStats,
}

#[derive(Serialize)]
struct JsonPack {
    id: String,
    name: String,
}

#[derive(Serialize)]
struct JsonRequirement {
    id: String,
    label: String,
    optional: bool,
    /// `ok`, `problem` or `missing`.
    status: &'static str,
    /// Checks on the chosen set as a whole (count, duplicates, multi-document rules).
    checks: Vec<JsonCheck>,
    chosen: Vec<JsonFile>,
    rejected: Vec<JsonFile>,
    /// Filled by the Week 3 planner; always `null` until then. Pinned now so adding the
    /// planner does not change the shape.
    rationale: Option<String>,
}

/// One file offered for a requirement. Spelled out (not core's types) so a rename in
/// core cannot silently change the contract.
#[derive(Serialize)]
struct JsonFile {
    path: String,
    hash: String,
    doc_type: String,
    /// The checks on this file alone: doc type, then the pack's single-document rules.
    checks: Vec<JsonCheck>,
    /// Why a rejected file was left out, as a stable code; `null` for a chosen file.
    rejected_because: Option<&'static str>,
    /// The same, for a person to read (may hold dates, never a name); `null` for a
    /// chosen file. Wording may change: match on `rejected_because`.
    rejected_message: Option<String>,
    /// Filled by the Week 3 planner; always `null` until then.
    rationale: Option<String>,
}

#[derive(Serialize)]
struct JsonCheck {
    /// The rule name as written in pack YAML, or `count`, `no_duplicate_files`, `doc_type`.
    check: &'static str,
    /// The rule's number (`max_age_days`, `covers_last_months`, `count`), else `null`.
    value: Option<u32>,
    /// `pass`, `fail` or `unknown`.
    outcome: &'static str,
    reason: String,
}

#[derive(Serialize)]
struct JsonStats {
    ok: usize,
    problem: usize,
    missing: usize,
    /// Distinct files (by hash) in the latest index run with no stored classification,
    /// so they could not be offered for any requirement.
    unclassified_files: usize,
}

/// A file that may fill a slot: its first path (sorted) and its classification.
#[derive(Clone)]
struct Offered {
    path: String,
    candidate: Candidate,
}

/// A file still in the running for a slot, with the results of its own checks.
type Kept = Vec<(Offered, Vec<RuleResult>)>;

/// A file the picker left out, and why.
struct Rejected {
    offered: Offered,
    results: Vec<RuleResult>,
    /// A stable code from `docs/cli.md` (the `REJECT_*` constants).
    code: &'static str,
    message: String,
}

// The `rejected_because` codes. They are part of the contract: evals match on them.
const REJECT_FAILED_CHECK: &str = "failed_check";
const REJECT_ENDS_AFTER_AS_OF: &str = "ends_after_as_of";
const REJECT_NOT_LATEST_TAX_YEAR: &str = "not_latest_tax_year";
const REJECT_OUTSIDE_WINDOW: &str = "outside_window";
const REJECT_NOT_NEWEST: &str = "not_newest";

/// What the picker decided for one requirement.
struct Picked {
    status: &'static str,
    set_checks: Vec<RuleResult>,
    chosen: Kept,
    rejected: Vec<Rejected>,
}

pub fn run(args: PackArgs) -> anyhow::Result<()> {
    let pack = find_pack(&args.packs_dir, &args.pack_id)?;

    let db_path = match args.db {
        Some(path) => path,
        None => default_db_path()?,
    };
    // Opening a missing file would create an empty index and report every slot missing.
    if !db_path.exists() {
        bail!(
            "no index database at {}; run `aidm index` and `aidm classify` first",
            db_path.display()
        );
    }
    let db = IndexDb::open(&db_path)
        .with_context(|| format!("cannot open index database {}", db_path.display()))?;

    let (offered, unclassified_files) = classified_files(&db)?;
    if offered.is_empty() {
        eprintln!("warning: no classified files; run `aidm classify` first");
    }

    let owner = OwnerProfile {
        name: args.owner,
        aliases: args.owner_aliases,
    };
    let mut output = JsonOutput {
        pack: JsonPack {
            id: pack.id.clone(),
            name: pack.name.clone(),
        },
        as_of: args.as_of.to_string(),
        complete: true,
        requirements: Vec::new(),
        stats: JsonStats {
            ok: 0,
            problem: 0,
            missing: 0,
            unclassified_files,
        },
    };
    for req in &pack.requirements {
        let picked = pick(req, &offered, args.as_of, &owner);
        match picked.status {
            STATUS_OK => output.stats.ok += 1,
            STATUS_PROBLEM => output.stats.problem += 1,
            _ => output.stats.missing += 1,
        }
        output.requirements.push(json_requirement(req, picked));
    }
    output.complete = output.stats.problem == 0 && output.stats.missing == 0;

    // The rule outcomes are the answer, not an error: exit 0 even when the pack is not
    // complete.
    if args.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        print_summary(&output);
    }
    Ok(())
}

/// Parses `--as-of`. A bad date is bad usage (exit 2), reported by clap.
pub fn parse_as_of(text: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .map_err(|_| format!("`{text}` is not a date in the form YYYY-MM-DD"))
}

/// Loads `<packs_dir>/<id>.yaml`. Packs are read at run time, not built in, so an edited
/// or new pack takes effect without a rebuild (spec §5).
fn find_pack(packs_dir: &Path, id: &str) -> anyhow::Result<Pack> {
    // Only plain ids, so an id like `../x` can never read a file outside the folder.
    let plain = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !plain {
        bail!("pack id `{id}` may only hold a-z, 0-9 and `-`");
    }
    let path = packs_dir.join(format!("{id}.yaml"));
    if !path.is_file() {
        let available = available_packs(packs_dir)?;
        bail!(
            "unknown pack `{id}` in {} (available: {})",
            packs_dir.display(),
            available.join(", ")
        );
    }
    let pack = load_pack(&path).with_context(|| format!("pack `{id}` is not valid"))?;
    // The file name is how a pack is asked for; a different `id:` inside would mean
    // evals and the app could name the same pack two ways.
    if pack.id != id {
        bail!(
            "{} has `id: {}`; it must match the file name",
            path.display(),
            pack.id
        );
    }
    Ok(pack)
}

/// The ids of the `*.yaml` files in the packs folder, sorted.
fn available_packs(packs_dir: &Path) -> anyhow::Result<Vec<String>> {
    let entries = std::fs::read_dir(packs_dir).with_context(|| {
        format!(
            "cannot read the packs folder {}; pass --packs-dir",
            packs_dir.display()
        )
    })?;
    let mut ids = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "yaml")
            && let Some(stem) = path.file_stem()
        {
            ids.push(stem.to_string_lossy().into_owned());
        }
    }
    ids.sort();
    Ok(ids)
}

/// Every file of the latest index run that has a stored classification, sorted by path,
/// one entry per file content: a second copy (same hash) is the same document, so only
/// its first path is offered. Also returns how many files had no classification.
fn classified_files(db: &IndexDb) -> anyhow::Result<(Vec<Offered>, usize)> {
    let mut files = db.current_files().context("cannot read the index")?;
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let mut offered: Vec<Offered> = Vec::new();
    let mut unclassified = 0;
    let mut seen_hashes = HashSet::new();
    for file in files {
        if !seen_hashes.insert(file.hash.clone()) {
            continue;
        }
        let classification = db
            .classification(&file.hash)
            .context("cannot read the stored classifications")?;
        match classification {
            Some(classification) => offered.push(Offered {
                path: path_text(&file.path),
                candidate: Candidate {
                    hash: file.hash,
                    fields: classification.fields,
                },
            }),
            None => unclassified += 1,
        }
    }
    Ok((offered, unclassified))
}

/// Picks the files for one requirement, rules only:
///
/// 1. Offer every file of an accepted type.
/// 2. Leave out a file that fails one of its own checks (e.g. an expired passport).
///    A check that is `unknown` (data not found) does not reject: the user decides.
/// 3. Narrow the rest to the files the pack's set rules ask for, in the order the pack
///    lists them: the latest tax year, the last N months, the newest. Extra files would
///    otherwise be copied into the pack, or make a rule fail (an old payslip leaves a gap).
/// 4. Check the kept set again: these are the results reported for the slot, as the
///    verify step of spec §7.5 re-runs the rules on a proposal.
fn pick(req: &Requirement, offered: &[Offered], as_of: NaiveDate, owner: &OwnerProfile) -> Picked {
    let accepted: Vec<Offered> = offered
        .iter()
        .filter(|o| req.doc_types.contains(&o.candidate.fields.doc_type))
        .cloned()
        .collect();

    let first = check_requirement(req, &candidates(&accepted), as_of, owner);
    // Each kept file carries its first-run results, shown if a later step drops it.
    let mut kept: Kept = Vec::new();
    let mut rejected = Vec::new();
    for (o, results) in accepted.iter().zip(first.per_candidate) {
        let failed: Vec<&str> = results
            .iter()
            .filter(|r| r.outcome == Outcome::Fail)
            .map(|r| check_name(r.check).0)
            .collect();
        if failed.is_empty() {
            kept.push((o.clone(), results));
        } else {
            let message = format!("failed: {}", failed.join(", "));
            rejected.push(Rejected {
                offered: o.clone(),
                results,
                code: REJECT_FAILED_CHECK,
                message,
            });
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
    let status = if accepted.is_empty() && !req.optional {
        STATUS_MISSING
    } else if set_ok && files_ok {
        STATUS_OK
    } else {
        STATUS_PROBLEM
    };

    // Rejected files are listed in path order, whichever step left them out.
    rejected.sort_by(|a, b| a.offered.path.cmp(&b.offered.path));
    Picked {
        status,
        set_checks: second.set_results,
        chosen: kept.into_iter().zip(second.per_candidate).collect(),
        rejected,
    }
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

/// `covers_last_months(n)`: leave out a period that ends after `as_of` (a misread date
/// or an old `as_of`), then every period that ends before the `n`-month window back from
/// the newest end. A file without a full period is kept: the rule then reports it.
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

/// `most_recent`: keep only the newest file by issue date. With a date missing the
/// newest is unclear: all are kept and the rule reports `unknown`. Of equal dates the
/// first path wins, so the choice never depends on luck.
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

fn candidates(offered: &[Offered]) -> Vec<Candidate> {
    offered.iter().map(|o| o.candidate.clone()).collect()
}

fn json_requirement(req: &Requirement, picked: Picked) -> JsonRequirement {
    JsonRequirement {
        id: req.id.clone(),
        label: req.label.clone(),
        optional: req.optional,
        status: picked.status,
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
        rationale: None,
    }
}

fn json_file(o: &Offered, results: &[RuleResult], rejected: Option<&Rejected>) -> JsonFile {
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

fn json_check(result: &RuleResult) -> JsonCheck {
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

/// The contract name of a check, and its number if it has one.
fn check_name(check: Check) -> (&'static str, Option<u32>) {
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

fn print_summary(output: &JsonOutput) {
    println!("{} as of {}", output.pack.name, output.as_of);
    for req in &output.requirements {
        let files: Vec<&str> = req.chosen.iter().map(|f| file_name(&f.path)).collect();
        println!("{}: {} ({})", req.id, req.status, files.join(", "));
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

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

/// Paths in the index are always valid UTF-8 (the database stores them as text).
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packs_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs")
    }

    #[test]
    fn the_shipped_packs_load_by_id() {
        for id in ["uk-visa", "rental"] {
            assert_eq!(find_pack(&packs_dir(), id).unwrap().id, id);
        }
    }

    #[test]
    fn a_pack_id_outside_a_z_0_9_dash_is_refused() {
        for id in ["../packs/uk-visa", "UK-visa", "uk_visa", ""] {
            let error = find_pack(&packs_dir(), id).unwrap_err().to_string();
            assert!(
                error.contains("may only hold a-z, 0-9 and `-`"),
                "{id}: {error}"
            );
        }
    }

    #[test]
    fn as_of_needs_an_iso_date() {
        assert_eq!(
            parse_as_of("2026-12-10"),
            Ok(NaiveDate::from_ymd_opt(2026, 12, 10).unwrap())
        );
        assert!(parse_as_of("2026-02-30").is_err());
        assert!(parse_as_of("10/12/2026").is_err());
    }
}
