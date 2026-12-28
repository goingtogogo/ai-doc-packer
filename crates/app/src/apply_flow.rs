//! Apply, Export and Undo for the Plan card. The safety rules live in core's `apply` (ADR 0004);
//! no GPUI types here, so it unit-tests without a window. Both calls block.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use doc_packer_core::apply::export::{
    ExportError, ExportReport, ExportSkip, SkippedDocument, export_pdf,
};
use doc_packer_core::apply::{
    ApplyError, ApplyPlan, KeepReason, PlanItem, UndoReport, apply, undo,
};
use doc_packer_core::db::IndexDb;
use doc_packer_core::file_actions::SkipReason;
use doc_packer_core::index::{file_name, file_stem, hash_file};
use doc_packer_core::packs::Pack;
use doc_packer_core::picker::preferred_file_paths;
use doc_packer_core::verify::{ItemStatus, files_to_copy, why_not_ticked};

use crate::user_actions::{count_text, error_text, skip_text};

/// What an apply or an export did, for the panel.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplyOutcome {
    /// The operation to undo. Also set when the apply stopped part-way: its copies are
    /// logged under this id, so Undo can remove them.
    pub operation_id: Option<i64>,
    /// Lines to show under the Plan card.
    pub lines: Vec<String>,
    /// True if it failed (the lines then say why).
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
            // Copied anyway, as the CLI does: the user may want what there is.
            lines.extend(not_ok_line(not_ok));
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

/// Joins plan `plan_id`'s files into one new PDF in `target`. Like [`apply_saved_plan`], a
/// failure is an outcome, not an error.
pub fn export_saved_plan(db_path: &Path, plan_id: i64, pack: &Pack, target: &Path) -> ApplyOutcome {
    let exported = IndexDb::open(db_path)
        .context("cannot open the index")
        .and_then(|db| {
            let (plan, not_ok) = build_apply_plan(&db, plan_id, pack)?;
            Ok((export_pdf(&db, &plan, target)?, not_ok))
        });
    match exported {
        Ok((report, not_ok)) => ApplyOutcome {
            operation_id: Some(report.operation_id),
            lines: export_lines(&report, not_ok),
            failed: false,
        },
        Err(err) => ApplyOutcome {
            operation_id: None,
            lines: no_pdf_lines(err),
            failed: true,
        },
    }
}

fn no_pdf_lines(err: anyhow::Error) -> Vec<String> {
    let err = match err.downcast::<ExportError>() {
        Ok(ExportError::NothingToExport(skipped)) => {
            let mut lines =
                vec!["No PDF was made, as none of the documents can go into it.".into()];
            lines.extend(skipped.iter().map(skip_line));
            return lines;
        }
        Ok(ExportError::NotSaved(SkipReason::Failed(_))) => {
            return vec!["The PDF could not be saved; try again.".into()];
        }
        Ok(ExportError::NotSaved(reason)) => {
            return vec![format!("The pack PDF: {}.", skip_text("saved", &reason))];
        }
        Ok(ExportError::Apply(err)) => err.into(),
        Ok(other) => other.into(),
        Err(err) => err,
    };
    vec![format!("No PDF was made: {}", error_text(&err))]
}

fn export_lines(report: &ExportReport, not_ok: usize) -> Vec<String> {
    let pages = match report.pages {
        1 => "1 page".to_string(),
        n => format!("{n} pages"),
    };
    let mut lines = vec![format!(
        "Saved {} ({pages}, {}). Undo (⌘Z) removes it.",
        report.file.path.display(),
        size_text(report.size)
    )];
    lines.extend(report.skipped.iter().map(skip_line));
    lines.extend(not_ok_line(not_ok));
    lines
}

/// Why a document is not in the PDF, and what to do about it.
fn skip_line(skip: &SkippedDocument) -> String {
    let reason = match skip.reason {
        ExportSkip::Locked => {
            "it is locked with a password. Save a copy without the password, then ask for the pack again"
        }
        ExportSkip::Unreadable => {
            "it is damaged, and not all of it can be read. Get a new copy of it, then ask for the pack again"
        }
        ExportSkip::UnclearTick => {
            "a tick in it shows in some apps and not in others. Check its ticks, then send this document separately"
        }
        ExportSkip::UnclearText => {
            "the text in one of its boxes is not the same in every app. Check what its boxes say, then send this document separately"
        }
        ExportSkip::Unchecked => {
            "its form boxes could not be checked. Look through them, then send this document separately"
        }
        ExportSkip::LooksDifferent => {
            "a page of it would not look the same there. Send this document separately"
        }
    };
    format!("{} is not in the PDF: {reason}.", file_name(&skip.source))
}

/// "840 KB" or "3.4 MB", counted in thousands as Finder and upload forms do.
fn size_text(bytes: u64) -> String {
    if bytes < 1_000_000 {
        format!("{} KB", bytes.div_ceil(1000))
    } else {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    }
}

fn not_ok_line(not_ok: usize) -> Option<String> {
    (not_ok > 0)
        .then(|| format!("{not_ok} items of the plan are not ok; the Plan card lists them."))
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
                not_ticked: why_not_ticked(item, hash),
            });
        }
    }
    if items.is_empty() {
        bail!("the plan has no files");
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
    // The files with no source are the ones we made: Apply's README.txt (README-2.txt on a
    // name clash) or an exported PDF.
    let made = db
        .operation_files(operation_id)
        .context("cannot read the apply log")?
        .unwrap_or_default()
        .into_iter()
        .find(|file| file.source.is_none())
        .map(|file| file.path);
    let report = undo(&db, operation_id)?;
    Ok(undo_outcome(&report, made.as_deref()))
}

/// One summary line, then one line per kept file with its reason. `made` is the README or
/// the exported PDF: named in the summary, not counted as a copy.
pub fn undo_outcome(report: &UndoReport, made: Option<&Path>) -> UndoOutcome {
    let removed_made = report
        .removed
        .iter()
        .find(|path| Some(path.as_path()) == made);
    let copies = report.removed.len() - usize::from(removed_made.is_some());
    let removed = match removed_made {
        Some(path) if is_pdf(path) => file_name(path),
        path => files_and_readme(copies, path.map(PathBuf::as_path)),
    };
    let is_export = made.is_some_and(is_pdf);
    let mut summary = match (is_export, report.kept.is_empty()) {
        (true, false) => "Undo did not remove the PDF.".to_string(),
        _ => format!("Undo removed {removed}."),
    };
    if !report.missing.is_empty() {
        summary.push_str(&format!(" {} were already gone.", report.missing.len()));
    }
    if report.already_undone > 0 {
        summary.push_str(&format!(
            " {} were removed by an earlier undo.",
            report.already_undone
        ));
    }
    if !report.kept.is_empty() && !is_export {
        summary.push_str(&format!(" Kept {}:", report.kept.len()));
    }
    let mut lines = vec![summary];
    for kept in &report.kept {
        lines.push(format!(
            "{}: {}",
            kept.path.display(),
            match is_export {
                true => keep_pdf_text(kept.reason),
                false => keep_reason_text(kept.reason),
            }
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

fn is_pdf(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "pdf")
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

/// [`keep_reason_text`] for an exported PDF, which holds many documents and is no copy.
fn keep_pdf_text(reason: KeepReason) -> &'static str {
    match reason {
        KeepReason::Changed => "kept, it was edited after the export",
        KeepReason::SourceGone => {
            "kept, one of its original documents is gone or changed, so this PDF may hold the \
             last copy; if you don't need it, move it to the Trash"
        }
        KeepReason::SourceUnreadable => {
            "kept, one of its original documents can't be read right now; connect its disk, or \
             allow the app to read it in Finder (⌘I), then Undo again; earlier steps wait for \
             this one; to skip it, move this PDF to the Trash, then Undo again"
        }
        other => keep_reason_text(other),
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
    fn export_saves_one_pdf_and_undo_names_it() {
        let setup = setup(ItemStatus::Problem);
        let target = TempDir::new().unwrap();

        let exported = export_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, target.path());

        assert!(!exported.failed, "{:?}", exported.lines);
        assert_eq!(files_in(target.path()), vec!["test-pack.pdf"]);
        assert!(
            exported.lines[0].contains("/test-pack.pdf (2 pages, "),
            "{:?}",
            exported.lines
        );
        assert!(exported.lines[1].starts_with("1 items of the plan are not ok"));
        assert_eq!(files_in(setup.docs.path()), vec!["p60.pdf", "passport.pdf"]);

        let undone = undo_operation(&setup.db_path, exported.operation_id.unwrap()).unwrap();
        assert_eq!(
            undone.lines,
            vec!["Undo removed test-pack.pdf.".to_string()]
        );
        assert!(files_in(target.path()).is_empty());
    }

    #[test]
    fn undo_keeps_the_pdf_and_says_so_when_an_original_is_gone() {
        let setup = setup(ItemStatus::Ok);
        let target = TempDir::new().unwrap();
        let exported = export_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, target.path());
        fs::remove_file(setup.docs.path().join("p60.pdf")).unwrap();

        let undone = undo_operation(&setup.db_path, exported.operation_id.unwrap()).unwrap();

        assert_eq!(undone.lines[0], "Undo did not remove the PDF.");
        assert!(
            undone.lines[1].contains("/test-pack.pdf: kept, one of its original documents is gone"),
            "{:?}",
            undone.lines
        );
        assert!(!undone.retry_possible, "⌘Z goes on to the step before");
        assert_eq!(files_in(target.path()), vec!["test-pack.pdf"]);
    }

    #[test]
    fn a_pdf_that_cannot_be_saved_says_what_to_do() {
        let text = |reason| no_pdf_lines(ExportError::NotSaved(reason).into()).concat();
        assert_eq!(
            text(SkipReason::DiskFull),
            "The pack PDF: not saved, the disk is full; free some space, then try again."
        );
        let failed = text(SkipReason::Failed("raw".into()));
        assert_eq!(failed, "The PDF could not be saved; try again.");
    }

    #[test]
    fn export_of_a_changed_source_makes_no_pdf() {
        let setup = setup(ItemStatus::Ok);
        fs::write(setup.docs.path().join("p60.pdf"), b"changed").unwrap();
        let target = TempDir::new().unwrap();

        let exported = export_saved_plan(&setup.db_path, setup.plan_id, &setup.pack, target.path());

        assert!(exported.failed);
        assert_eq!(exported.operation_id, None);
        assert!(exported.lines[0].contains("changed since it was checked"));
        assert!(files_in(target.path()).is_empty());
    }

    #[test]
    fn a_skipped_file_is_named_with_its_reason() {
        let report = ExportReport {
            operation_id: 1,
            file: doc_packer_core::apply::CreatedFile {
                path: PathBuf::from("/out/test-pack.pdf"),
                source: None,
                hash: String::new(),
            },
            pages: 1,
            size: 3_440_000,
            skipped: vec![
                SkippedDocument {
                    source: PathBuf::from("/docs/statement.pdf"),
                    reason: ExportSkip::Locked,
                },
                SkippedDocument {
                    source: PathBuf::from("/docs/form.pdf"),
                    reason: ExportSkip::LooksDifferent,
                },
                SkippedDocument {
                    source: PathBuf::from("/docs/ticks.pdf"),
                    reason: ExportSkip::UnclearTick,
                },
            ],
        };
        assert_eq!(
            export_lines(&report, 0),
            vec![
                "Saved /out/test-pack.pdf (1 page, 3.4 MB). Undo (⌘Z) removes it.",
                "statement.pdf is not in the PDF: it is locked with a password. Save a copy without the password, then ask for the pack again.",
                "form.pdf is not in the PDF: a page of it would not look the same there. Send this document separately.",
                "ticks.pdf is not in the PDF: a tick in it shows in some apps and not in others. Check its ticks, then send this document separately.",
            ]
        );
    }

    #[test]
    fn when_every_document_is_left_out_each_is_named_with_its_true_reason() {
        let skipped = [
            ("ticks.pdf", ExportSkip::UnclearTick),
            ("text.pdf", ExportSkip::UnclearText),
            ("form.pdf", ExportSkip::Unchecked),
            ("cut.jpg", ExportSkip::Unreadable),
        ];
        let skipped = skipped.map(|(name, reason)| SkippedDocument {
            source: Path::new("/docs").join(name),
            reason,
        });
        let lines = no_pdf_lines(ExportError::NothingToExport(skipped.to_vec()).into());
        assert_eq!(
            lines,
            [
                "No PDF was made, as none of the documents can go into it.",
                "ticks.pdf is not in the PDF: a tick in it shows in some apps and not in others. Check its ticks, then send this document separately.",
                "text.pdf is not in the PDF: the text in one of its boxes is not the same in every app. Check what its boxes say, then send this document separately.",
                "form.pdf is not in the PDF: its form boxes could not be checked. Look through them, then send this document separately.",
                "cut.jpg is not in the PDF: it is damaged, and not all of it can be read. Get a new copy of it, then ask for the pack again.",
            ]
        );
    }

    #[test]
    fn sizes_read_like_finder() {
        assert_eq!(size_text(1), "1 KB");
        assert_eq!(size_text(840_000), "840 KB");
        assert_eq!(size_text(12_345_678), "12.3 MB");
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
