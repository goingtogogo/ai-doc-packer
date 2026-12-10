//! `aidm pack <id>`: choose files for each requirement of a pack and check them with the
//! deterministic rules. Output contract: `docs/cli.md`.
//!
//! Two pickers fill the slots:
//! - the planner (spec §7.4): a model picks files through tools, and the verify step
//!   (spec §7.5) re-runs every rule on its proposal, so the model never decides a status;
//! - the rules-only picker below, used with `--no-planner`, and as the fallback when the
//!   planner run fails (spec §7, "Fallback chain").
//!
//! Either way the result is saved as a plan, which `aidm apply <plan-id>` copies. The
//! rules themselves live in core and are never re-implemented here.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use aidm_core::db::IndexDb;
use aidm_core::dupes::near_duplicate;
use aidm_core::extract::{Page, extraction_version};
use aidm_core::packs::{Pack, Requirement, Rule, load_pack};
use aidm_core::planner::{Plan, PlanError, PlanInput, Planner, load_documents};
use aidm_core::pricing::Pricing;
use aidm_core::provider::{ModelRole, ProviderConfig};
use aidm_core::rules::set::{
    Candidate, check_requirement, last_months_window, latest_complete_tax_year,
};
use aidm_core::rules::{Check, Outcome, OwnerProfile, RuleResult};
use aidm_core::telemetry::{Step, TraceContext};
use aidm_core::verify::{ItemStatus, VerifiedItem, VerifiedPlan, Warning, verify};
use anyhow::{Context, bail};
use chrono::NaiveDate;
use serde::Serialize;

use crate::classify_cmd::{ProviderChoice, app_data_dir, finish_backend, make_backend};
use crate::index_cmd::default_db_path;

/// Everything `aidm pack` was given on the command line.
pub struct PackArgs {
    pub pack_id: String,
    /// Already resolved: `main` puts today's date here when `--as-of` is left out.
    pub as_of: NaiveDate,
    pub packs_dir: PathBuf,
    pub owner: String,
    pub owner_aliases: Vec<String>,
    pub db: Option<PathBuf>,
    /// `None` with `--no-planner`: rules only, no model.
    pub planner: Option<PlannerArgs>,
    pub json: bool,
}

/// The provider flags, as for `aidm classify`.
pub struct PlannerArgs {
    pub config: Option<PathBuf>,
    pub provider: Option<ProviderChoice>,
    pub mock_script: Option<PathBuf>,
    pub record: Option<PathBuf>,
    pub replay: Option<PathBuf>,
}

/// The whole `--json` document. Field names and types are part of the contract.
#[derive(Serialize)]
struct JsonOutput {
    pack: JsonPack,
    as_of: String,
    complete: bool,
    requirements: Vec<JsonRequirement>,
    stats: JsonStats,
    /// The saved plan, for `aidm apply <plan-id>`.
    plan_id: i64,
    /// Who chose the files: `model` (the planner) or `rules` (the rules-only picker).
    planned_by: &'static str,
    warnings: Vec<JsonWarning>,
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
    /// The planner's reason for its choice; `null` from the rules-only picker.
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
    /// Always `null`: the planner gives one reason per requirement, not per file.
    /// Kept so a per-file reason can be added without changing the shape.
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

/// Something the user should know about how the plan was made. Also printed on stderr.
#[derive(Serialize)]
struct JsonWarning {
    /// A stable code from `docs/cli.md` (the `WARN_*` constants).
    code: &'static str,
    message: String,
}

// The warning codes. Part of the contract.
const WARN_PLANNER_FAILED: &str = "planner_failed";
const WARN_PLANNER_SKIPPED: &str = "planner_skipped";

/// A file that may fill a slot: its path, its classification and its text. Copies of
/// the same content (same hash) each get one, so the picker can list the later ones as
/// duplicates.
#[derive(Clone)]
struct Offered {
    path: String,
    candidate: Candidate,
    /// The extracted text, for the near-duplicate check. Empty if none is cached.
    text: String,
    /// Some page was read by the vision model: a scan or a photo. When a scan and a PDF
    /// hold the same document, the PDF is kept.
    transcribed: bool,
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
const REJECT_OTHER_PERSON: &str = "other_person";
const REJECT_DUPLICATE: &str = "duplicate";
const REJECT_ENDS_AFTER_AS_OF: &str = "ends_after_as_of";
const REJECT_NOT_LATEST_TAX_YEAR: &str = "not_latest_tax_year";
const REJECT_OUTSIDE_WINDOW: &str = "outside_window";
const REJECT_NOT_NEWEST: &str = "not_newest";
const REJECT_NOT_CHOSEN: &str = "not_chosen";

const EXACT_COPY_MESSAGE: &str = "same content as another file offered for this slot";
const NEAR_COPY_MESSAGE: &str =
    "the same document as another file offered for this slot (a scan, photo or re-saved copy)";

/// What the picker decided for one requirement.
struct Picked {
    status: ItemStatus,
    set_checks: Vec<RuleResult>,
    chosen: Kept,
    rejected: Vec<Rejected>,
    /// The planner's reason; `None` from the rules-only picker.
    rationale: Option<String>,
}

pub fn run(args: PackArgs) -> anyhow::Result<()> {
    let pack = find_pack(&args.packs_dir, &args.pack_id)?;
    let mut db = open_index(args.db, "run `aidm index` and `aidm classify` first")?;

    let (offered, unclassified_files) = classified_files(&db)?;
    if offered.is_empty() {
        eprintln!("warning: no classified files; run `aidm classify` first");
    }
    let owner = OwnerProfile {
        name: args.owner,
        aliases: args.owner_aliases,
    };

    // The planner's verified plan, or `None` for the rules-only picker.
    let mut warnings = Vec::new();
    let mut verified = None;
    let mut backend = None;
    if let Some(planner_args) = args.planner {
        let documents = load_documents(&db).context("cannot read the index")?;
        if documents.is_empty() {
            // Nothing to choose from: a model call would only cost money.
            warnings.push(JsonWarning {
                code: WARN_PLANNER_SKIPPED,
                message: "no classified files, so the planner was not run".to_string(),
            });
        } else {
            let config = load_config(planner_args.config)?;
            let run_backend = make_backend(
                planner_args.provider,
                planner_args.mock_script.as_deref(),
                planner_args.record,
                planner_args.replay,
                &config,
            )?;
            let pricing = Pricing::bundled()?;
            let planner = Planner {
                provider: run_backend.provider(),
                role: config.role(ModelRole::Plan),
                pricing: &pricing,
            };
            let input = PlanInput {
                pack: &pack,
                documents: &documents,
                as_of: args.as_of,
                owner: &owner,
            };
            match run_planner(&planner, &db, &input)? {
                Ok(plan) => {
                    // The model proposes; verify re-runs every rule and sets the status.
                    let checked = verify(&pack, &plan, &documents, args.as_of, &owner)
                        .context("cannot verify the plan")?;
                    verified = Some(checked);
                }
                Err(message) => warnings.push(JsonWarning {
                    code: WARN_PLANNER_FAILED,
                    message,
                }),
            }
            backend = Some(run_backend);
        }
    }

    let mut picks = Vec::new();
    for (index, req) in pack.requirements.iter().enumerate() {
        let picked = match &verified {
            Some(plan) => from_plan(req, &plan.items[index], &offered, args.as_of, &owner)?,
            None => pick(req, &offered, args.as_of, &owner),
        };
        picks.push(picked);
    }
    let planned_by = if verified.is_some() { "model" } else { "rules" };

    // The rules-only result is saved too, so `aidm apply` works the same after it.
    let saved = match verified {
        Some(plan) => plan,
        None => rules_plan(&pack, &picks, args.as_of),
    };
    let plan_id = db.save_plan(&saved).context("cannot save the plan")?;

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
        plan_id,
        planned_by,
        warnings,
    };
    for (req, picked) in pack.requirements.iter().zip(picks) {
        match picked.status {
            ItemStatus::Ok => output.stats.ok += 1,
            ItemStatus::Problem => output.stats.problem += 1,
            ItemStatus::Missing => output.stats.missing += 1,
        }
        output.requirements.push(json_requirement(req, picked));
    }
    output.complete = output.stats.problem == 0 && output.stats.missing == 0;

    for warning in &output.warnings {
        eprintln!("warning: {}", warning.message);
    }
    // The rule outcomes are the answer, not an error: exit 0 even when the pack is not
    // complete.
    if args.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        print_summary(&output);
    }
    // As in `aidm classify`: the result is printed first, then the cassettes are checked.
    match &backend {
        Some(backend) => finish_backend(backend),
        None => Ok(()),
    }
}

/// Opens the index database, which must exist: opening a missing file would create an
/// empty index and report every slot missing. `hint` says what to run first.
pub(crate) fn open_index(db: Option<PathBuf>, hint: &str) -> anyhow::Result<IndexDb> {
    let db_path = match db {
        Some(path) => path,
        None => default_db_path()?,
    };
    if !db_path.exists() {
        bail!("no index database at {}; {hint}", db_path.display());
    }
    IndexDb::open(&db_path)
        .with_context(|| format!("cannot open index database {}", db_path.display()))
}

/// Runs the planner. `Ok(Err(message))` is a failed run: the caller falls back to the
/// rules-only picker with `message` as the warning. `Err` stops the command.
fn run_planner(
    planner: &Planner,
    db: &IndexDb,
    input: &PlanInput,
) -> anyhow::Result<Result<Plan, String>> {
    let trace = TraceContext::new_run(Step::Plan);
    // The CLI has no stop button: never cancel.
    let result = planner.plan(db, input, &trace, &mut |_| ControlFlow::Continue(()));
    // Only an error's own message is shown, never its source: the provider's HTTP text
    // may quote the request.
    match result {
        Ok(plan) => Ok(Ok(plan)),
        // Spec §7: a cancel or a replay miss ends the run with its own error, and no
        // fallback, not even the rules-only picker. A stale cassette must fail CI.
        Err(error @ (PlanError::Cancelled | PlanError::ReplayMiss(_))) => bail!("{error}"),
        Err(PlanError::Db(error)) => Err(anyhow::Error::new(error).context("planning failed")),
        // No `_ =>` arm on purpose: a new planner error must be sorted by hand.
        Err(
            error @ (PlanError::Provider { .. }
            | PlanError::CutOff
            | PlanError::NoPlan
            | PlanError::TurnLimit),
        ) => Ok(Err(format!(
            "the planner gave no plan ({error}), so the files were picked by the rules only"
        ))),
    }
}

fn load_config(path: Option<PathBuf>) -> anyhow::Result<ProviderConfig> {
    let path = match path {
        Some(path) => path,
        None => ProviderConfig::path_in(&app_data_dir()?),
    };
    Ok(ProviderConfig::load(&path)?)
}
/// Parses `--as-of`. A bad date is bad usage (exit 2), reported by clap.
pub fn parse_as_of(text: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .map_err(|_| format!("`{text}` is not a date in the form YYYY-MM-DD"))
}

/// Loads `<packs_dir>/<id>.yaml`. Packs are read at run time, not built in, so an edited
/// or new pack takes effect without a rebuild (spec §5).
pub(crate) fn find_pack(packs_dir: &Path, id: &str) -> anyhow::Result<Pack> {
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
/// with its extracted text. Every copy is returned (the picker reports the later ones as
/// duplicates). Also returns how many distinct contents (by hash) had no classification.
fn classified_files(db: &IndexDb) -> anyhow::Result<(Vec<Offered>, usize)> {
    let mut files = db.current_files().context("cannot read the index")?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let version = extraction_version();

    let mut offered: Vec<Offered> = Vec::new();
    let mut unclassified = 0;
    let mut seen_hashes = HashSet::new();
    for file in files {
        let first_copy = seen_hashes.insert(file.hash.clone());
        let classification = db
            .classification(&file.hash)
            .context("cannot read the stored classifications")?;
        let Some(classification) = classification else {
            // Two copies of an unclassified file are one file to classify.
            if first_copy {
                unclassified += 1;
            }
            continue;
        };
        let pages = db
            .extraction(&file.hash, &version)
            .context("cannot read the stored extractions")?
            .unwrap_or_default();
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

/// For each content (hash), the path of the copy to use: the first one without a ` (n)`
/// suffix, since that is the name the user gave it (a browser adds ` (1)` on a
/// re-download). If every copy has a suffix, the first by path. `paths` may be in any
/// order.
pub(crate) fn preferred_paths<'a>(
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

/// Picks the files for one requirement, rules only:
///
/// 1. Offer every file of an accepted type. Copies with the same hash are one document:
///    one is offered (as in `preferred_paths`) and the rest are left out as duplicates,
///    so no file is ever picked twice. So is a near duplicate (`dupes::near_duplicate`):
///    a scan or photo of a document that is also there as a PDF.
/// 2. Leave out a file that fails one of its own checks: another person's document
///    (`name_matches_owner`), or e.g. an expired passport. A check that is `unknown`
///    (data not found) does not reject: the user decides.
/// 3. Narrow the rest to the files the pack's set rules ask for, in the order the pack
///    lists them: the latest tax year, the last N months, the newest. Extra files would
///    otherwise be copied into the pack, or make a rule fail (an old payslip leaves a gap).
/// 4. Check the kept set again: these are the results reported for the slot, as the
///    verify step of spec §7.5 re-runs the rules on a proposal.
fn pick(req: &Requirement, offered: &[Offered], as_of: NaiveDate, owner: &OwnerProfile) -> Picked {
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

/// For each file of `accepted` (one per hash), whether it is a near duplicate of another
/// one that is kept. Of a pair, the file read from a text layer is kept over a scan or
/// photo (the cleaner copy), then a name without ` (n)`, then the first by path. Path
/// order alone would keep `Scan 14.pdf` over `payslip-2026-09.pdf`: capitals sort first.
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

fn is_near_copy(a: &Offered, b: &Offered) -> bool {
    near_duplicate(&a.candidate.fields, &a.text, &b.candidate.fields, &b.text).is_some()
}

/// True when `name_matches_owner` fails: the document is someone else's.
fn is_other_person(results: &[RuleResult]) -> bool {
    results
        .iter()
        .any(|r| r.check == Check::Rule(Rule::NameMatchesOwner) && r.outcome == Outcome::Fail)
}

/// The rejection for a file whose own checks fail, or `None` if none fails.
fn failed_check_rejection(results: &[RuleResult]) -> Option<(&'static str, String)> {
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

/// One requirement as the planner chose it, after verify. The status comes from verify
/// alone; the checks are run again here only to list them in full (verify keeps only
/// those that did not pass). Files of an accepted type the model did not choose are
/// listed as rejected.
fn from_plan(
    req: &Requirement,
    item: &VerifiedItem,
    offered: &[Offered],
    as_of: NaiveDate,
    owner: &OwnerProfile,
) -> anyhow::Result<Picked> {
    // The planner sees one document per hash; show it under the copy the picker uses.
    let preferred = preferred_paths(
        offered
            .iter()
            .map(|o| (o.path.as_str(), o.candidate.hash.as_str())),
    );
    let mut chosen = Vec::new();
    for hash in &item.hashes {
        let found = preferred
            .get(hash)
            .and_then(|path| offered.iter().find(|o| &o.path == path));
        let Some(file) = found else {
            // `load_documents` and `classified_files` read the same rows, so this is a bug.
            bail!(
                "the plan for `{}` names a file that is not classified",
                req.id
            );
        };
        chosen.push(file.clone());
    }

    let checked = check_requirement(req, &candidates(&chosen), as_of, owner);
    let mut set_checks = checked.set_results;
    // Verify also checks `most_recent` against files the model left out, which the
    // rules engine never saw. Show its finding in place of the engine's `pass`, so the
    // checks agree with the status.
    for warning in item.warnings.iter().filter(|w| w.file.is_none()) {
        for result in set_checks.iter_mut() {
            if result.check.name() == warning.check && result.outcome == Outcome::Pass {
                result.outcome = warning.outcome;
                result.reason = warning.reason.clone();
            }
        }
    }

    let others: Vec<Offered> = offered
        .iter()
        .filter(|o| req.doc_types.contains(&o.candidate.fields.doc_type))
        .filter(|o| !chosen.iter().any(|c| c.path == o.path))
        .cloned()
        .collect();
    let other_results = check_requirement(req, &candidates(&others), as_of, owner).per_candidate;
    let mut rejected = Vec::new();
    for (o, results) in others.into_iter().zip(other_results) {
        let (code, message) = if item.hashes.contains(&o.candidate.hash) {
            (REJECT_DUPLICATE, EXACT_COPY_MESSAGE.to_string())
        } else if chosen.iter().any(|c| is_near_copy(c, &o)) {
            (REJECT_DUPLICATE, NEAR_COPY_MESSAGE.to_string())
        } else if let Some(rejection) = failed_check_rejection(&results) {
            rejection
        } else {
            (
                REJECT_NOT_CHOSEN,
                "the planner did not choose it".to_string(),
            )
        };
        rejected.push(Rejected {
            offered: o,
            results,
            code,
            message,
        });
    }
    rejected.sort_by(|a, b| a.offered.path.cmp(&b.offered.path));

    Ok(Picked {
        status: item.status,
        set_checks,
        chosen: chosen.into_iter().zip(checked.per_candidate).collect(),
        rejected,
        rationale: item.rationale.clone(),
    })
}

/// The rules-only result as a plan to save, with the picker's own statuses, so the saved
/// plan says what the JSON said.
fn rules_plan(pack: &Pack, picks: &[Picked], as_of: NaiveDate) -> VerifiedPlan {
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
                fields: aidm_core::types::DocumentFields {
                    doc_type: aidm_core::types::DocType::Payslip,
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
