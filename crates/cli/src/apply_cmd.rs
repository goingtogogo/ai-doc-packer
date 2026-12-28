//! `docpack apply <plan-id>` and `docpack undo <operation-id>`. The safety rules live in core's
//! `apply` (ADR 0004). Output contract: `docs/cli.md`.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use doc_packer_core::apply::{ApplyPlan, KeepReason, PlanItem, apply, undo};
use doc_packer_core::index::{file_name, file_stem, hash_file};
use doc_packer_core::verify::{
    ItemStatus, VerifiedPlan, files_to_copy, why_not_ok, why_not_ticked,
};
use serde::Serialize;

use doc_packer_core::packs::{CUSTOM_PACK_ID, Pack, Packs};
use doc_packer_core::picker::preferred_file_paths;
use doc_packer_core::types::DocType;

use crate::pack_cmd::{find_pack, open_index};
use crate::path_text;

/// Everything `docpack apply` was given on the command line.
pub struct ApplyArgs {
    pub plan_id: i64,
    pub to: PathBuf,
    pub packs_dir: PathBuf,
    pub db: Option<PathBuf>,
    pub json: bool,
}

/// The `docpack apply --json` document. Field names and types are part of the contract.
#[derive(Serialize)]
struct JsonApply {
    plan_id: i64,
    /// Pass this to `docpack undo`.
    operation_id: i64,
    /// The copies in plan order, then `README.txt`.
    files: Vec<JsonCreated>,
}

#[derive(Serialize)]
struct JsonCreated {
    path: String,
    /// The file it was copied from; `null` for `README.txt`.
    source: Option<String>,
    hash: String,
}

/// The `docpack undo --json` document.
#[derive(Serialize)]
struct JsonUndo {
    operation_id: i64,
    removed: Vec<String>,
    missing: Vec<String>,
    kept: Vec<JsonKept>,
    already_undone: usize,
}

#[derive(Serialize)]
struct JsonKept {
    path: String,
    /// A stable code (see `keep_reason`).
    reason: &'static str,
}

/// The pack a plan was made for: its title and labels go in the README. A plan keeps only the
/// slots' ids, so the slots of exact files and custom packs are made again from those.
fn pack_of(plan: &VerifiedPlan, packs_dir: &Path) -> anyhow::Result<Pack> {
    let named = match plan.pack_id.as_str() {
        CUSTOM_PACK_ID => None,
        id => Some(find_pack(packs_dir, id)?),
    };
    let is_in_pack = |id: &str| {
        let slots = named.iter().flat_map(|pack| &pack.requirements);
        slots.into_iter().any(|req| req.id == id)
    };
    let types: Vec<DocType> = plan
        .items
        .iter()
        .filter(|item| !is_in_pack(&item.requirement_id))
        .filter_map(|item| slot_type(&item.requirement_id))
        .collect();
    if types.is_empty()
        && let Some(pack) = named
    {
        return Ok(pack);
    }
    Ok(Packs::open(packs_dir)?.with_files(named, &types)?)
}

/// The type a slot was named after: `passport-2` is the second passport, `file` a file of a
/// type without checks.
fn slot_type(id: &str) -> Option<DocType> {
    let name = match id.rsplit_once('-') {
        Some((name, number)) if number.parse::<u32>().is_ok() => name,
        _ => id,
    };
    match name {
        "file" => Some(DocType::Other),
        name => DocType::from_name(name),
    }
}

pub fn run_apply(args: ApplyArgs) -> anyhow::Result<()> {
    let db = open_index(
        args.db,
        "run `docpack index`, `docpack classify` and `docpack pack` first",
    )?;
    let plan_id = args.plan_id;
    let Some(plan) = db
        .saved_plan(plan_id)
        .context("cannot read the saved plan")?
    else {
        bail!("no saved plan with id {plan_id}; `docpack pack` prints the id of the plan it saves");
    };
    let pack = pack_of(&plan, &args.packs_dir)?;

    let files = db.current_files().context("cannot read the index")?;
    let source_by_hash = preferred_file_paths(&files);

    let mut items = Vec::new();
    let mut not_ok = Vec::new();
    let mut not_checked = Vec::new();
    for item in &plan.items {
        if let Some(why) = why_not_ok(item) {
            not_ok.push(format!("{} ({why})", item.requirement_id));
        }
        let label = pack
            .requirements
            .iter()
            .find(|r| r.id == item.requirement_id)
            .map(|r| r.label.clone())
            // The pack file was edited since the plan was made: the id still says what
            // the slot is.
            .unwrap_or_else(|| item.requirement_id.clone());
        // Only the owner's files of an accepted type: none for a missing slot.
        let hashes = files_to_copy(item);
        for (n, hash) in hashes.iter().enumerate() {
            let Some(source) = source_by_hash.get(hash) else {
                bail!(
                    "a file of plan {plan_id} is no longer in the index; run `docpack index` \
                     and `docpack pack` again"
                );
            };
            let source = PathBuf::from(source);
            check_unchanged(&source, hash)?;
            // One file: `01-passport.pdf`. Several: `03-payslips-1.pdf`, `04-payslips-2.pdf`.
            // A file nothing checked keeps its own name: its slot says only "file".
            let (name, label) = if item.status == ItemStatus::NotChecked {
                not_checked.push(file_name(&source));
                (file_stem(&source), file_name(&source))
            } else if hashes.len() == 1 {
                (item.requirement_id.clone(), label.clone())
            } else {
                (format!("{}-{}", item.requirement_id, n + 1), label.clone())
            };
            items.push(PlanItem {
                source,
                name,
                label,
                not_ticked: why_not_ticked(item, hash),
            });
        }
    }
    if items.is_empty() {
        bail!("plan {plan_id} has no files to copy");
    }
    if !not_ok.is_empty() {
        // Copied anyway: the user may want what there is, and fill the gaps later.
        eprintln!(
            "warning: plan {plan_id} is not complete (not ok: {}); copying the files it has",
            not_ok.join(", ")
        );
    }
    if !not_checked.is_empty() {
        eprintln!(
            "warning: nothing checked these files, so look at them yourself: {}",
            not_checked.join(", ")
        );
    }

    let apply_plan = ApplyPlan {
        title: pack.name.clone(),
        items,
    };
    let report = apply(&db, &apply_plan, &args.to)?;

    let output = JsonApply {
        plan_id,
        operation_id: report.operation_id,
        files: report
            .files
            .iter()
            .map(|f| JsonCreated {
                path: path_text(&f.path),
                source: f.source.as_deref().map(path_text),
                hash: f.hash.clone(),
            })
            .collect(),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        for file in &output.files {
            println!("created {}", file.path);
        }
        println!(
            "Copied plan {plan_id} as operation {}; `docpack undo {}` removes the copies.",
            output.operation_id, output.operation_id
        );
    }
    Ok(())
}

/// The plan was verified on the file as it was indexed. If it has changed since, the copy
/// would not be what was checked, so nothing is copied.
fn check_unchanged(source: &Path, hash: &str) -> anyhow::Result<()> {
    let now = hash_file(source).with_context(|| format!("cannot read {}", source.display()))?;
    if now.hash != hash {
        bail!(
            "{} changed since it was indexed; run `docpack index`, `docpack classify` and \
             `docpack pack` again",
            source.display()
        );
    }
    Ok(())
}

pub fn run_undo(operation_id: i64, db: Option<PathBuf>, json: bool) -> anyhow::Result<()> {
    let db = open_index(db, "run `docpack apply` first")?;
    let report = undo(&db, operation_id)?;
    let output = JsonUndo {
        operation_id,
        removed: report.removed.iter().map(|p| path_text(p)).collect(),
        missing: report.missing.iter().map(|p| path_text(p)).collect(),
        kept: report
            .kept
            .iter()
            .map(|k| JsonKept {
                path: path_text(&k.path),
                reason: keep_reason(k.reason),
            })
            .collect(),
        already_undone: report.already_undone,
    };
    // Kept files are an answer, not an error: exit 0.
    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        for path in &output.removed {
            println!("removed {path}");
        }
        for kept in &output.kept {
            println!("kept {} ({})", kept.path, kept.reason);
        }
        println!(
            "{} removed, {} already gone, {} kept, {} undone before.",
            output.removed.len(),
            output.missing.len(),
            output.kept.len(),
            output.already_undone
        );
    }
    Ok(())
}

/// The contract name of a reason a file was kept.
fn keep_reason(reason: KeepReason) -> &'static str {
    // No `_ =>` arm on purpose: a new reason must get its contract name by hand.
    match reason {
        KeepReason::Changed => "changed",
        KeepReason::Replaced => "replaced",
        KeepReason::UsedByLaterApply => "used_by_later_apply",
        KeepReason::Unreadable => "unreadable",
        KeepReason::SourceGone => "source_gone",
        KeepReason::SourceUnreadable => "source_unreadable",
        KeepReason::DriveMissing => "drive_missing",
        KeepReason::DiskChanged => "disk_changed",
        KeepReason::IndexBusy => "index_busy",
        KeepReason::CouldNotRemove => "could_not_remove",
        KeepReason::MovedByYou => "moved_by_you",
    }
}
