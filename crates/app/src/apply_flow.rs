//! Apply and Undo for the Plan card (spec §6, §7.7): copy a saved plan's files into a
//! folder the user picks, and take those copies away again. Every safety rule (copy,
//! never move; never overwrite; undo removes only unchanged copies and never the last
//! copy of a document) lives in core's `apply` module (ADR 0004); this file only turns a
//! saved plan into core's input and core's reports into lines for the panel.
//!
//! Kept free of GPUI types so it can be unit-tested without opening a window. Both calls
//! block: run them on a background thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use aidm_core::apply::{ApplyError, ApplyPlan, KeepReason, PlanItem, UndoReport, apply, undo};
use aidm_core::db::IndexDb;
use aidm_core::index::hash_file;
use aidm_core::packs::Pack;
use aidm_core::verify::ItemStatus;
use anyhow::{Context as _, bail};

/// What an apply did, for the panel.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplyOutcome {
    /// The operation to undo. Also set when the apply stopped part-way: its copies are
    /// logged under this id, so Undo can remove them.
    pub operation_id: Option<i64>,
    /// Lines to show under the Plan card.
    pub lines: Vec<String>,
    /// True if the apply failed (the lines then say why).
    pub failed: bool,
}

/// Copies plan `plan_id`'s files into `target`. Never fails as a whole: a failure is an
/// outcome with `failed` set, because a part-way apply still leaves an operation to undo.
pub fn apply_saved_plan(db_path: &Path, plan_id: i64, pack: &Pack, target: &Path) -> ApplyOutcome {
    let failed = |message: String, operation_id: Option<i64>| ApplyOutcome {
        operation_id,
        lines: vec![message],
        failed: true,
    };
    let db = match IndexDb::open(db_path) {
        Ok(db) => db,
        Err(err) => return failed(format!("Cannot open the index: {err}"), None),
    };
    let (plan, not_ok) = match build_apply_plan(&db, plan_id, pack) {
        Ok(built) => built,
        Err(err) => return failed(format!("Nothing was copied: {err:#}"), None),
    };
    match apply(&db, &plan, target) {
        Ok(report) => {
            // The README is a file the apply made too; the user counts their documents.
            let copies = report
                .files
                .iter()
                .filter(|file| file.source.is_some())
                .count();
            let mut lines = vec![format!(
                "Copied {copies} files and a README.txt checklist into {}. Undo (⌘Z) removes them.",
                target.display()
            )];
            if not_ok > 0 {
                // Copied anyway, as the CLI does: the user may want what there is.
                lines.push(format!(
                    "{not_ok} items of the plan are not ok; their gaps are listed in README.txt."
                ));
            }
            ApplyOutcome {
                operation_id: Some(report.operation_id),
                lines,
                failed: false,
            }
        }
        Err(ApplyError::Incomplete {
            operation_id,
            cause,
        }) => failed(
            format!("The apply stopped part-way ({cause}). Undo (⌘Z) removes what it copied."),
            Some(operation_id),
        ),
        Err(err) => failed(format!("Nothing was copied: {err}"), None),
    }
}

/// Core's input for plan `plan_id`, and how many of its items are not ok. Labels come from
/// `pack`. Fails, before anything is copied, if a file is gone from the index or changed
/// since it was indexed: the copy would not be what the rules checked.
pub fn build_apply_plan(
    db: &IndexDb,
    plan_id: i64,
    pack: &Pack,
) -> anyhow::Result<(ApplyPlan, usize)> {
    let Some(plan) = db
        .saved_plan(plan_id)
        .context("cannot read the saved plan")?
    else {
        bail!("the plan is no longer saved; run the pack again");
    };
    let sources = source_paths(db)?;

    let mut items = Vec::new();
    let mut not_ok = 0;
    for item in &plan.items {
        if item.status != ItemStatus::Ok {
            not_ok += 1;
        }
        let label = pack
            .requirements
            .iter()
            .find(|r| r.id == item.requirement_id)
            .map(|r| r.label.clone())
            .unwrap_or_else(|| item.requirement_id.clone());
        for (n, hash) in item.hashes.iter().enumerate() {
            let Some(source) = sources.get(hash) else {
                bail!("a file of the plan is no longer indexed; run the pack again");
            };
            let now =
                hash_file(source).with_context(|| format!("cannot read {}", source.display()))?;
            if &now.hash != hash {
                bail!(
                    "{} changed since it was checked; run the pack again",
                    source.display()
                );
            }
            // Same names as `aidm apply`: `passport`, or `payslips-1`, `payslips-2`.
            let name = if item.hashes.len() == 1 {
                item.requirement_id.clone()
            } else {
                format!("{}-{}", item.requirement_id, n + 1)
            };
            items.push(PlanItem {
                source: source.clone(),
                name,
                label: label.clone(),
            });
        }
    }
    if items.is_empty() {
        bail!("the plan has no files to copy");
    }
    let plan = ApplyPlan {
        title: pack.name.clone(),
        items,
    };
    Ok((plan, not_ok))
}

/// Hash → the file to copy: the first in path order, the same one the Plan card names.
fn source_paths(db: &IndexDb) -> anyhow::Result<HashMap<String, PathBuf>> {
    let mut files = db.current_files().context("cannot read the index")?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut sources = HashMap::new();
    for file in files {
        sources.entry(file.hash).or_insert(file.path);
    }
    Ok(sources)
}

/// What an undo did, for the panel.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoOutcome {
    pub lines: Vec<String>,
    /// Some files were kept for a reason a second undo may clear (a failed delete), so
    /// Undo stays available.
    pub retry_possible: bool,
}

/// Undoes operation `operation_id`.
pub fn undo_operation(db_path: &Path, operation_id: i64) -> anyhow::Result<UndoOutcome> {
    let db = IndexDb::open(db_path).context("cannot open the index")?;
    let report = undo(&db, operation_id)?;
    Ok(undo_outcome(&report))
}

/// One summary line, then one line per kept file with its reason.
pub fn undo_outcome(report: &UndoReport) -> UndoOutcome {
    let mut summary = format!("Undo removed {} files.", report.removed.len());
    if !report.missing.is_empty() {
        summary.push_str(&format!(" {} were already gone.", report.missing.len()));
    }
    if report.already_undone > 0 {
        summary.push_str(&format!(
            " {} were removed by an earlier undo.",
            report.already_undone
        ));
    }
    if !report.kept.is_empty() {
        summary.push_str(&format!(" Kept {}:", report.kept.len()));
    }
    let mut lines = vec![summary];
    for kept in &report.kept {
        lines.push(format!(
            "{}: {}",
            kept.path.display(),
            keep_reason_text(kept.reason)
        ));
    }
    let retry_possible = report
        .kept
        .iter()
        .any(|kept| kept.reason == KeepReason::CouldNotRemove);
    UndoOutcome {
        lines,
        retry_possible,
    }
}

/// Why undo kept a file, in plain words.
pub fn keep_reason_text(reason: KeepReason) -> &'static str {
    // No `_ =>` arm on purpose: a new reason must get its own sentence.
    match reason {
        KeepReason::Changed => "kept, it was edited after the copy",
        KeepReason::Replaced => "kept, another file now sits at this path",
        KeepReason::UsedByLaterApply => "kept, a later apply made this file",
        KeepReason::Unreadable => "kept, it could not be read to check it",
        KeepReason::SourceGone => {
            "kept, its original is gone or changed, so this may be the last copy"
        }
        KeepReason::CouldNotRemove => "kept, deleting it failed; Undo again to retry",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidm_core::packs::parse_pack;
    use aidm_core::verify::{VerifiedItem, VerifiedPlan};
    use std::fs;
    use tempfile::TempDir;

    const PACK_YAML: &str = "
id: test
name: Test pack
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
  - id: p60
    label: P60
    doc_types: [p60]
    count: 1
";

    fn corpus() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1/jordan")
    }

    /// Two synthetic PDFs, indexed, with a saved plan that picks both.
    struct Setup {
        docs: TempDir,
        data: TempDir,
        db_path: PathBuf,
        plan_id: i64,
        pack: Pack,
    }

    fn setup(p60_status: ItemStatus) -> Setup {
        let docs = TempDir::new().unwrap();
        fs::copy(
            corpus().join("passport.pdf"),
            docs.path().join("passport.pdf"),
        )
        .unwrap();
        fs::copy(
            corpus().join("p60-2025-26.pdf"),
            docs.path().join("p60.pdf"),
        )
        .unwrap();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        let mut db = IndexDb::open(&db_path).unwrap();
        db.reindex(&[docs.path()]).unwrap();
        let hash_of = |name: &str| hash_file(&docs.path().join(name)).unwrap().hash;
        let item = |id: &str, file: &str, status| VerifiedItem {
            requirement_id: id.into(),
            status,
            hashes: vec![hash_of(file)],
            rationale: None,
            warnings: Vec::new(),
        };
        let plan = VerifiedPlan {
            pack_id: "test".into(),
            as_of: "2026-12-10".parse().unwrap(),
            items: vec![
                item("passport", "passport.pdf", ItemStatus::Ok),
                item("p60", "p60.pdf", p60_status),
            ],
        };
        let plan_id = db.save_plan(&plan).unwrap();
        Setup {
            docs,
            data,
            db_path,
            plan_id,
            pack: parse_pack(PACK_YAML).unwrap(),
        }
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_saved_plan_becomes_numbered_copies_with_the_pack_labels() {
        let setup = setup(ItemStatus::Ok);
        let db = IndexDb::open(&setup.db_path).unwrap();
        let (plan, not_ok) = build_apply_plan(&db, setup.plan_id, &setup.pack).unwrap();
        assert_eq!(plan.title, "Test pack");
        assert_eq!(not_ok, 0);
        let names: Vec<&str> = plan.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["passport", "p60"]);
        assert_eq!(plan.items[1].label, "P60");
    }

    #[test]
    fn apply_copies_and_undo_removes_every_copy() {
        let setup = setup(ItemStatus::Ok);
        let target = setup.data.path().join("pack");

        let applied = apply_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, &target);
        assert!(!applied.failed, "{:?}", applied.lines);
        assert!(
            applied.lines[0].starts_with("Copied 2 files"),
            "{:?}",
            applied.lines
        );
        assert_eq!(files_in(&target).len(), 3, "two copies and README.txt");
        // Copy, never move: the originals are still there.
        assert_eq!(files_in(setup.docs.path()), vec!["p60.pdf", "passport.pdf"]);

        let undone = undo_operation(&setup.db_path, applied.operation_id.unwrap()).unwrap();
        assert_eq!(undone.lines, vec!["Undo removed 3 files.".to_string()]);
        assert!(!undone.retry_possible);
        assert!(files_in(&target).is_empty());
        assert_eq!(files_in(setup.docs.path()), vec!["p60.pdf", "passport.pdf"]);
    }

    #[test]
    fn undo_keeps_an_edited_copy_and_says_why() {
        let setup = setup(ItemStatus::Ok);
        let target = setup.data.path().join("pack");
        let applied = apply_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, &target);
        let edited = target.join("01-passport.pdf");
        assert!(edited.exists(), "{:?}", files_in(&target));
        fs::write(&edited, b"edited by the user").unwrap();

        let undone = undo_operation(&setup.db_path, applied.operation_id.unwrap()).unwrap();
        assert_eq!(undone.lines[0], "Undo removed 2 files. Kept 1:");
        // Core reports the canonical path (`/private/var/...` on macOS), so match the end.
        assert!(
            undone.lines[1].ends_with("/01-passport.pdf: kept, it was edited after the copy"),
            "{:?}",
            undone.lines
        );
        assert!(edited.exists());
    }

    #[test]
    fn a_plan_that_is_not_all_ok_is_copied_with_a_note() {
        let setup = setup(ItemStatus::Problem);
        let target = setup.data.path().join("pack");
        let applied = apply_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, &target);
        assert!(!applied.failed);
        assert!(applied.lines[1].starts_with("1 items of the plan are not ok"));
    }

    #[test]
    fn a_source_changed_since_indexing_copies_nothing() {
        let setup = setup(ItemStatus::Ok);
        fs::write(setup.docs.path().join("p60.pdf"), b"changed").unwrap();
        let target = setup.data.path().join("pack");

        let applied = apply_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, &target);
        assert!(applied.failed);
        assert_eq!(applied.operation_id, None);
        assert!(applied.lines[0].contains("changed since it was checked"));
        assert!(!target.exists());
    }

    #[test]
    fn a_part_way_apply_still_leaves_an_operation_to_undo() {
        use std::os::unix::fs::PermissionsExt as _;
        let setup = setup(ItemStatus::Ok);
        let target = setup.data.path().join("pack");
        fs::create_dir(&target).unwrap();
        // Read-only: core logs the operation, then the first copy fails.
        fs::set_permissions(&target, fs::Permissions::from_mode(0o555)).unwrap();

        let applied = apply_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, &target);
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(applied.failed);
        assert!(applied.operation_id.is_some(), "{:?}", applied.lines);
        assert!(applied.lines[0].contains("Undo (⌘Z) removes what it copied"));
        let undone = undo_operation(&setup.db_path, applied.operation_id.unwrap()).unwrap();
        assert_eq!(undone.lines, vec!["Undo removed 0 files.".to_string()]);
    }

    #[test]
    fn an_unknown_plan_is_a_failure_not_a_panic() {
        let setup = setup(ItemStatus::Ok);
        let target = setup.data.path().join("pack");
        let applied = apply_saved_plan(&setup.db_path, 999, &setup.pack, &target);
        assert!(applied.failed);
        assert!(applied.lines[0].contains("no longer saved"));
    }

    #[test]
    fn a_failed_delete_leaves_undo_available() {
        let report = UndoReport {
            removed: Vec::new(),
            missing: Vec::new(),
            kept: vec![aidm_core::apply::KeptFile {
                path: PathBuf::from("/pack/01-passport.pdf"),
                reason: KeepReason::CouldNotRemove,
            }],
            already_undone: 0,
        };
        let outcome = undo_outcome(&report);
        assert!(outcome.retry_possible);
        assert!(outcome.lines[1].ends_with("Undo again to retry"));
    }
}
