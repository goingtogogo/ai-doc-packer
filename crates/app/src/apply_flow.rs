//! Apply and Undo for the Plan card. The safety rules live in core's `apply` (ADR 0004);
//! no GPUI types here, so it unit-tests without a window. Both calls block.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use doc_packer_core::apply::{
    ApplyError, ApplyPlan, KeepReason, PlanItem, UndoReport, apply, undo,
};
use doc_packer_core::db::IndexDb;
use doc_packer_core::file_actions::SkipReason;
use doc_packer_core::index::{file_name, file_stem, hash_file};
use doc_packer_core::packs::Pack;
use doc_packer_core::picker::preferred_file_paths;
use doc_packer_core::verify::{ItemStatus, files_to_copy};

use crate::user_actions::{count_text, error_text, skip_text};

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
            let copies = report
                .files
                .iter()
                .filter(|file| file.source.is_some())
                .count();
            let readme = report.files.iter().find(|file| file.source.is_none());
            let mut lines = vec![format!(
                "Copied {} into {}. Undo (⌘Z) removes them.",
                files_and_readme(copies, readme.map(|file| file.path.as_path())),
                target.display()
            )];
            if not_ok > 0 {
                // Copied anyway, as the CLI does: the user may want what there is.
                lines.push(format!(
                    "{not_ok} items of the plan are not ok; the Plan card lists them."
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
        }) => failed(stopped_text(&cause), Some(operation_id)),
        Err(err) => failed(
            format!("Nothing was copied: {}", error_text(&err.into())),
            None,
        ),
    }
}

fn stopped_text(cause: &ApplyError) -> String {
    let why = match cause {
        ApplyError::NotCopied { path, reason } => {
            format!("{}: {}", file_name(path), skip_text("copied", reason))
        }
        ApplyError::NoReadme(SkipReason::Failed(_)) => {
            "README.txt: it could not be saved; try again".into()
        }
        ApplyError::NoReadme(reason) => format!("README.txt: {}", skip_text("saved", reason)),
        other => other.to_string(),
    };
    format!("The apply stopped part-way. {why}. Undo (⌘Z) removes what was copied before that.")
}

/// Core's input for `plan_id`, and how many items are not ok. Fails before copying if a
/// file is gone or changed: the copy would not be what the rules checked.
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
    // The same copy as `docpack apply` and the Plan card: the original over a ` (1)` copy.
    let files = db.current_files().context("cannot read the index")?;
    let sources = preferred_file_paths(&files);

    let mut items = Vec::new();
    let mut not_ok = 0;
    for item in &plan.items {
        if item.status.is_not_ok() {
            not_ok += 1;
        }
        let label = pack
            .requirements
            .iter()
            .find(|r| r.id == item.requirement_id)
            .map(|r| r.label.clone())
            .unwrap_or_else(|| item.requirement_id.clone());
        // Only the files the Plan card lists: a missing slot the model filled anyway, or
        // a file of the wrong type, is never copied.
        let hashes = files_to_copy(item);
        for (n, hash) in hashes.iter().enumerate() {
            let Some(source) = sources.get(hash).map(PathBuf::from) else {
                bail!("a file of the plan is no longer indexed; run the pack again");
            };
            let now =
                hash_file(&source).with_context(|| format!("cannot read {}", source.display()))?;
            if &now.hash != hash {
                bail!(
                    "{} changed since it was checked; run the pack again",
                    source.display()
                );
            }
            // Same names as `docpack apply`: `passport`, or `payslips-1`, `payslips-2`, or
            // the file's own name if nothing checked it.
            let (name, label) = if item.status == ItemStatus::NotChecked {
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

/// What an undo did, for the panel.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoOutcome {
    pub lines: Vec<String>,
    /// Some files were kept for a reason a second undo may clear (a failed delete, a disk
    /// that is not connected), so Undo stays available.
    pub retry_possible: bool,
}

/// Undoes operation `operation_id`.
pub fn undo_operation(db_path: &Path, operation_id: i64) -> anyhow::Result<UndoOutcome> {
    let db = IndexDb::open(db_path).context("cannot open the index")?;
    // The README is the one logged file with no source; on a name clash it is README-2.txt.
    let readme = db
        .operation_files(operation_id)
        .context("cannot read the apply log")?
        .unwrap_or_default()
        .into_iter()
        .find(|file| file.source.is_none())
        .map(|file| file.path);
    let report = undo(&db, operation_id)?;
    Ok(undo_outcome(&report, readme.as_deref()))
}

/// One summary line, then one line per kept file with its reason. `readme` is the README
/// the apply wrote, so the summary counts it as Apply's did.
pub fn undo_outcome(report: &UndoReport, readme: Option<&Path>) -> UndoOutcome {
    let removed_readme = report
        .removed
        .iter()
        .find(|path| Some(path.as_path()) == readme);
    let copies = report.removed.len() - usize::from(removed_readme.is_some());
    let mut summary = format!(
        "Undo removed {}.",
        files_and_readme(copies, removed_readme.map(PathBuf::as_path))
    );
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
    let retry_possible = report.kept.iter().any(|kept| {
        matches!(
            kept.reason,
            KeepReason::CouldNotRemove
                | KeepReason::Unreadable
                | KeepReason::SourceUnreadable
                | KeepReason::DriveMissing
                | KeepReason::DiskChanged
                | KeepReason::IndexBusy
        )
    });
    UndoOutcome {
        lines,
        retry_possible,
    }
}

/// "2 files and README.txt", or "2 files" with no README. Apply and Undo both say it this
/// way, so their counts match.
fn files_and_readme(copies: usize, readme: Option<&Path>) -> String {
    let files = count_text(copies);
    match readme.and_then(Path::file_name) {
        Some(name) => format!("{files} and {}", name.to_string_lossy()),
        None => files,
    }
}

/// Why undo kept a file, in plain words.
pub fn keep_reason_text(reason: KeepReason) -> &'static str {
    // No `_ =>` arm on purpose: a new reason must get its own sentence.
    match reason {
        KeepReason::Changed => "kept, it was edited after the copy",
        KeepReason::Replaced => "kept, another file now sits at this path",
        KeepReason::UsedByLaterApply => "kept, a later apply made this file",
        KeepReason::Unreadable => {
            "kept, it could not be read to check it; allow the app to read it in Finder (⌘I), \
             then Undo again; earlier steps wait for this one; to skip it, restart the app"
        }
        KeepReason::SourceGone => {
            "kept, its original is gone or changed, so this may be the last copy"
        }
        KeepReason::SourceUnreadable => {
            "kept, its original can't be read right now; connect its disk, or allow the app to \
             read it in Finder (⌘I), then Undo again; earlier steps wait for this one; to \
             skip it, move this copy to the Trash, then Undo again"
        }
        KeepReason::DriveMissing => {
            "kept, its disk is not connected; connect it, then Undo again; earlier steps wait for \
             this one; to skip it, restart the app"
        }
        KeepReason::DiskChanged => {
            "kept, macOS counts its disk as another one since it was reconnected or the Mac \
             restarted, so the app can't be sure it is still the same file; if you don't need it, move it to the Trash, then Undo again; earlier steps \
             wait for this one; to skip it, restart the app"
        }
        KeepReason::IndexBusy => {
            "kept, another copy of the app or docpack is using the index; wait for it to finish, \
             then Undo again"
        }
        KeepReason::CouldNotRemove => "kept, deleting it failed; Undo again to retry",
        KeepReason::MovedByYou => "kept, you moved or renamed it, so it is yours now",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc_packer_core::packs::parse_pack;
    use doc_packer_core::verify::{VerifiedItem, VerifiedPlan};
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
            applied.lines[0].starts_with("Copied 2 files and README.txt into "),
            "{:?}",
            applied.lines
        );
        assert_eq!(files_in(&target).len(), 3, "two copies and README.txt");
        // Copy, never move: the originals are still there.
        assert_eq!(files_in(setup.docs.path()), vec!["p60.pdf", "passport.pdf"]);

        let undone = undo_operation(&setup.db_path, applied.operation_id.unwrap()).unwrap();
        assert_eq!(
            undone.lines,
            vec!["Undo removed 2 files and README.txt.".to_string()]
        );
        assert!(!undone.retry_possible);
        assert!(files_in(&target).is_empty());
        assert_eq!(files_in(setup.docs.path()), vec!["p60.pdf", "passport.pdf"]);
    }

    #[test]
    fn apply_and_undo_name_the_readme_it_wrote_on_a_name_clash() {
        let setup = setup(ItemStatus::Ok);
        let target = setup.data.path().join("pack");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("README.txt"), b"the user's own").unwrap();

        let applied = apply_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, &target);
        assert!(
            applied.lines[0].starts_with("Copied 2 files and README-2.txt into "),
            "{:?}",
            applied.lines
        );
        let undone = undo_operation(&setup.db_path, applied.operation_id.unwrap()).unwrap();
        assert_eq!(
            undone.lines,
            vec!["Undo removed 2 files and README-2.txt.".to_string()]
        );
        assert_eq!(files_in(&target), vec!["README.txt"]);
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
        assert_eq!(
            undone.lines[0],
            "Undo removed 1 file and README.txt. Kept 1:"
        );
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
        assert!(applied.lines[0].contains("Undo (⌘Z) removes what was copied before that"));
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
    fn missing_slots_the_model_filled_anyway_copy_nothing_and_the_card_agrees() {
        // The owner's 12 vs 3: every slot named the same files, and verify marked the extra
        // slots missing.
        let setup = setup(ItemStatus::Ok);
        let mut db = IndexDb::open(&setup.db_path).unwrap();
        let mut plan = db.saved_plan(setup.plan_id).unwrap().unwrap();
        let every_file: Vec<String> = plan.items.iter().flat_map(|i| i.hashes.clone()).collect();
        plan.items.push(VerifiedItem {
            requirement_id: "payslips".into(),
            status: ItemStatus::Missing,
            hashes: every_file,
            rationale: Some("Best I could find.".into()),
            warnings: Vec::new(),
        });
        let plan_id = db.save_plan(&plan).unwrap();
        let names = crate::plan_card::file_names(&db).unwrap();
        let card = crate::plan_card::plan_card(&setup.pack, &plan, plan_id, &names, None);

        let (apply_plan, not_ok) = build_apply_plan(&db, plan_id, &setup.pack).unwrap();
        assert_eq!(not_ok, 1);
        assert_eq!(card.file_count(), 2);
        assert_eq!(apply_plan.items.len(), card.file_count());
        let target = setup.data.path().join("pack");
        let applied = apply_saved_plan(&setup.db_path, plan_id, &setup.pack, &target);
        assert!(
            applied.lines[0].starts_with("Copied 2 files"),
            "{:?}",
            applied.lines
        );
        assert_eq!(files_in(&target).len(), 3, "two copies and README.txt");
    }

    #[test]
    fn apply_and_the_card_take_the_original_over_a_numbered_copy() {
        let setup = setup(ItemStatus::Ok);
        // Same content; ` (1)` sorts first (space before dot), as a re-download names it.
        let docs = setup.docs.path();
        fs::copy(docs.join("p60.pdf"), docs.join("p60 (1).pdf")).unwrap();
        let mut db = IndexDb::open(&setup.db_path).unwrap();
        db.reindex(&[docs]).unwrap();
        let plan = db.saved_plan(setup.plan_id).unwrap().unwrap();

        let (apply_plan, _) = build_apply_plan(&db, setup.plan_id, &setup.pack).unwrap();
        assert!(apply_plan.items[1].source.ends_with("p60.pdf"));
        let names = crate::plan_card::file_names(&db).unwrap();
        let card = crate::plan_card::plan_card(&setup.pack, &plan, setup.plan_id, &names, None);
        assert_eq!(card.items[1].files, vec!["p60.pdf".to_string()]);
    }

    #[test]
    fn a_file_from_a_removed_folder_is_never_copied() {
        let setup = setup(ItemStatus::Ok);
        let old = TempDir::new().unwrap();
        fs::write(old.path().join("other.pdf"), b"only in the old folder").unwrap();
        let mut db = IndexDb::open(&setup.db_path).unwrap();
        db.reindex(&[setup.docs.path(), old.path()]).unwrap();
        let old_hash = hash_file(&old.path().join("other.pdf")).unwrap().hash;
        let mut plan = db.saved_plan(setup.plan_id).unwrap().unwrap();
        plan.items[1].hashes.push(old_hash);
        let plan_id = db.save_plan(&plan).unwrap();

        // The user removes the old folder; the next run re-indexes without it.
        db.reindex(&[setup.docs.path()]).unwrap();

        let target = setup.data.path().join("pack");
        let applied = apply_saved_plan(&setup.db_path, plan_id, &setup.pack, &target);
        assert!(applied.failed);
        assert!(
            applied.lines[0].contains("no longer indexed"),
            "{:?}",
            applied.lines
        );
        assert!(!target.exists());
    }

    #[test]
    fn an_original_that_cannot_be_read_now_leaves_undo_available() {
        use std::os::unix::fs::PermissionsExt;
        let setup = setup(ItemStatus::Ok);
        let target = setup.data.path().join("pack");
        let applied = apply_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, &target);
        let operation_id = applied.operation_id.unwrap();
        let passport = setup.docs.path().join("passport.pdf");
        fs::set_permissions(&passport, fs::Permissions::from_mode(0o000)).unwrap();

        let undone = undo_operation(&setup.db_path, operation_id).unwrap();
        assert!(undone.retry_possible, "{:?}", undone.lines);
        assert!(undone.lines[1].contains("its original can't be read right now"));
        assert!(undone.lines[1].contains("earlier steps wait for this one; to skip it"));
        assert_eq!(files_in(&target), vec!["01-passport.pdf"]);

        fs::set_permissions(&passport, fs::Permissions::from_mode(0o600)).unwrap();
        let undone = undo_operation(&setup.db_path, operation_id).unwrap();
        assert!(!undone.retry_possible);
        assert!(files_in(&target).is_empty());
    }

    #[test]
    fn a_disk_that_is_not_connected_leaves_undo_available() {
        let report = UndoReport {
            kept: vec![doc_packer_core::apply::KeptFile {
                path: PathBuf::from("/Volumes/stick/01-passport.pdf"),
                reason: KeepReason::DriveMissing,
            }],
            ..UndoReport::default()
        };
        let outcome = undo_outcome(&report, None);
        assert!(outcome.retry_possible);
        assert!(outcome.lines[1].contains("connect it, then Undo again; earlier steps wait"));
    }

    #[test]
    fn an_apply_that_stops_says_which_file_and_what_to_do() {
        let full = ApplyError::NotCopied {
            path: PathBuf::from("/docs/p60.pdf"),
            reason: SkipReason::DiskFull,
        };
        assert_eq!(
            stopped_text(&full),
            "The apply stopped part-way. p60.pdf: not copied, the disk is full; free some \
             space, then try again. Undo (⌘Z) removes what was copied before that."
        );
    }

    #[test]
    fn a_failed_readme_is_not_blamed_on_a_document() {
        let busy = stopped_text(&ApplyError::NoReadme(SkipReason::IndexBusy));
        assert!(
            busy.contains("README.txt: not saved, another copy of the app or docpack is using"),
            "{busy}"
        );
        let failed = stopped_text(&ApplyError::NoReadme(SkipReason::Failed("raw".into())));
        assert!(failed.contains("README.txt: it could not be saved; try again."));
        assert!(!failed.contains("raw"));
    }

    #[test]
    fn a_file_undo_could_not_check_keeps_its_step_and_names_the_way_out() {
        for (reason, says) in [
            (KeepReason::Unreadable, "to skip it, restart the app"),
            (KeepReason::DriveMissing, "to skip it, restart the app"),
            (
                KeepReason::DiskChanged,
                "can't be sure it is still the same file",
            ),
            (KeepReason::IndexBusy, "wait for it to finish"),
        ] {
            let report = UndoReport {
                kept: vec![doc_packer_core::apply::KeptFile {
                    path: PathBuf::from("/Volumes/stick/01-passport.pdf"),
                    reason,
                }],
                ..UndoReport::default()
            };
            let outcome = undo_outcome(&report, None);
            assert!(outcome.retry_possible, "{reason:?}");
            assert!(outcome.lines[1].contains(says), "{:?}", outcome.lines);
        }
    }

    #[test]
    fn a_failed_delete_leaves_undo_available() {
        let report = UndoReport {
            removed: Vec::new(),
            missing: Vec::new(),
            kept: vec![doc_packer_core::apply::KeptFile {
                path: PathBuf::from("/pack/01-passport.pdf"),
                reason: KeepReason::CouldNotRemove,
            }],
            already_undone: 0,
        };
        let outcome = undo_outcome(&report, None);
        assert!(outcome.retry_possible);
        assert!(outcome.lines[1].ends_with("Undo again to retry"));
    }
}
