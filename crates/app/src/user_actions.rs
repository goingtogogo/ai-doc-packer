//! The user's own moves, renames, copies (ADR 0009) and hand-set types (#156) from the
//! file list: run on a background thread through core, and put into words for the status.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use doc_packer_core::db::IndexDb;
use doc_packer_core::file_actions::{
    ActionKind, ActionReport, ActionUndoReport, SkipReason, UndoKeep, copy_dropped_files,
    copy_files, move_files, rename_file, undo_action,
};
use doc_packer_core::index::{file_name, hash_file};
use doc_packer_core::types::DocType;

/// What the user asked the list to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    /// Drag onto a folder, or ⌘X then ⌘V.
    Move {
        files: Vec<PathBuf>,
        target: PathBuf,
    },
    /// ⌘C then ⌘V.
    Copy {
        files: Vec<PathBuf>,
        target: PathBuf,
    },
    /// Dropped from Finder: copied, from any folder.
    CopyDropped {
        files: Vec<PathBuf>,
        target: PathBuf,
    },
    /// Enter, a new name, Enter.
    Rename { file: PathBuf, new_name: String },
    /// A type picked from the tag's menu. Only the index changes, never the file.
    SetType { file: PathBuf, doc_type: DocType },
}

/// What an action did, for the status line and ⌘Z.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionOutcome {
    /// Set when at least one file moved or was copied, so there is something to undo.
    pub operation_id: Option<i64>,
    /// The action's paths inside the added folders, so ⌘Z can forget it when one is removed.
    pub paths: Vec<PathBuf>,
    pub message: String,
}

/// Runs `action` inside the added `roots`. Blocking: call it on a background thread.
pub fn run_action(
    db_path: &Path,
    roots: &[PathBuf],
    action: &FileAction,
) -> anyhow::Result<ActionOutcome> {
    let db = IndexDb::open(db_path)?;
    let (verb, report) = match action {
        FileAction::SetType { file, doc_type } => return set_type(&db, file, *doc_type),
        FileAction::Move { files, target } => ("Moved", move_files(&db, roots, files, target)?),
        FileAction::Copy { files, target } => ("Copied", copy_files(&db, roots, files, target)?),
        FileAction::CopyDropped { files, target } => {
            let report = copy_dropped_files(&db, roots, files, target)?;
            let mut outcome = outcome("Copied", &report);
            // The originals may be outside the added folders, and ⌘Z must not forget those.
            outcome.paths = report.done.into_iter().map(|done| done.to).collect();
            return Ok(outcome);
        }
        FileAction::Rename { file, new_name } => {
            ("Renamed", rename_file(&db, roots, file, new_name)?)
        }
    };
    Ok(outcome(verb, &report))
}

/// Saves `doc_type` for `file`'s content, so every copy of it shows the new type. There is
/// no undo step: picking again from the tag changes it back.
fn set_type(db: &IndexDb, file: &Path, doc_type: DocType) -> anyhow::Result<ActionOutcome> {
    let indexed = db
        .files()?
        .into_iter()
        .find(|indexed| indexed.path == file)
        .ok_or_else(|| anyhow::anyhow!("{} is not in the index", file_name(file)))?;
    // Types are kept by content: saved under an old hash, the pick would be lost unseen.
    let now = hash_file(file).with_context(|| format!("cannot read {}", file_name(file)))?;
    let message = if now.hash != indexed.hash {
        format!(
            "{} changed since it was indexed, so its type was not saved; \
             index again (⌘O), then pick it",
            file_name(file)
        )
    } else {
        db.set_user_type(&indexed.hash, doc_type)?;
        format!(
            "{} is now tagged {}",
            file_name(file),
            crate::rows::type_label(doc_type)
        )
    };
    Ok(ActionOutcome {
        operation_id: None,
        paths: Vec::new(),
        message,
    })
}

/// What an undo did, for the status line and ⌘Z.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub message: String,
    /// A file was kept only because the OS refused, so ⌘Z may try again.
    pub retry_possible: bool,
}

/// Undoes action `operation_id`. Blocking: call it on a background thread.
pub fn undo(db_path: &Path, roots: &[PathBuf], operation_id: i64) -> anyhow::Result<UndoOutcome> {
    let db = IndexDb::open(db_path)?;
    let report = undo_action(&db, roots, operation_id)?;
    Ok(UndoOutcome {
        message: undo_message(&report),
        retry_possible: report
            .kept
            .iter()
            .any(|kept| matches!(kept.reason, UndoKeep::Failed(_))),
    })
}

fn outcome(verb: &str, report: &ActionReport) -> ActionOutcome {
    let mut parts = Vec::new();
    match report.done.as_slice() {
        [] => {}
        [one] => parts.push(format!(
            "{verb} {} to {}",
            file_name(&one.from),
            where_to(verb, &one.from, &one.to)
        )),
        many => parts.push(format!(
            "{verb} {} files to {}",
            many.len(),
            folder_name(&many[0].to)
        )),
    }
    for skip in &report.skipped {
        parts.push(format!(
            "{}: {}",
            file_name(&skip.path),
            skip_text(verb, &skip.reason)
        ));
    }
    if !report.done.is_empty() {
        parts.push("⌘Z undoes it".to_string());
    }
    ActionOutcome {
        operation_id: (!report.done.is_empty()).then_some(report.operation_id),
        paths: report
            .done
            .iter()
            .flat_map(|done| [done.from.clone(), done.to.clone()])
            .collect(),
        message: parts.join(" · "),
    }
}

/// A rename names the new file; a move or copy names the folder, and the new name if a
/// clash gave it a suffix.
fn where_to(verb: &str, from: &Path, to: &Path) -> String {
    if verb == "Renamed" {
        file_name(to)
    } else if file_name(from) == file_name(to) {
        folder_name(to)
    } else {
        format!("{} as {}", folder_name(to), file_name(to))
    }
}

fn skip_text(verb: &str, reason: &SkipReason) -> String {
    let verb = verb.to_lowercase();
    match reason {
        SkipReason::NotAFile => format!("not {verb}, only files can be {verb}"),
        SkipReason::OutsideFolders => "not in a folder you added".into(),
        SkipReason::NotADocument => {
            format!("not {verb}, only PDFs and photos (PNG, JPG, HEIC) can be added")
        }
        SkipReason::NotUtf8 => "its path is not plain text".into(),
        SkipReason::AlreadyThere => "already there".into(),
        SkipReason::OtherDisk => "on another disk; copy it instead (⌘C, ⌘V)".into(),
        SkipReason::DiskCannotMove => {
            "this disk cannot move files without risking an overwrite; copy it instead (⌘C, ⌘V)"
                .into()
        }
        SkipReason::Failed(message) => message.clone(),
    }
}

fn undo_message(report: &ActionUndoReport) -> String {
    let verb = match report.kind {
        ActionKind::Copy => "removed the copy of",
        ActionKind::Move | ActionKind::Rename => "put back",
    };
    let mut parts = vec![format!("Undo {verb} {}", count_text(report.undone.len()))];
    for kept in &report.kept {
        parts.push(format!(
            "{}: kept, {}",
            file_name(&kept.path),
            keep_text(&kept.reason)
        ));
    }
    parts.join(" · ")
}

fn keep_text(reason: &UndoKeep) -> String {
    match reason {
        UndoKeep::Gone => "it is no longer there".into(),
        UndoKeep::Changed => "it was edited after".into(),
        UndoKeep::Replaced => "another file is there now".into(),
        UndoKeep::Unreadable => "it could not be read".into(),
        UndoKeep::SourceGone => "its original is gone or changed".into(),
        UndoKeep::OldPlaceTaken => "another file now has its old name".into(),
        UndoKeep::OutsideFolders => "its folder is no longer added".into(),
        UndoKeep::Failed(message) => message.clone(),
    }
}

/// "1 file" or "3 files".
pub(crate) fn count_text(count: usize) -> String {
    if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

fn folder_name(path: &Path) -> String {
    path.parent().map(file_name).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// An added folder `docs/` with `passport.pdf` and `visa/`, and its index database.
    fn setup() -> (TempDir, PathBuf, PathBuf) {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap().join("docs");
        fs::create_dir_all(root.join("visa")).unwrap();
        fs::write(root.join("passport.pdf"), b"passport").unwrap();
        let db_path = dir.path().join("index.sqlite");
        IndexDb::open(&db_path).unwrap().reindex(&[&root]).unwrap();
        (dir, root, db_path)
    }

    #[test]
    fn a_move_says_where_the_file_went_and_undo_puts_it_back() {
        let (_dir, root, db) = setup();
        let action = FileAction::Move {
            files: vec![root.join("passport.pdf")],
            target: root.join("visa"),
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(done.message, "Moved passport.pdf to visa · ⌘Z undoes it");
        assert!(root.join("visa/passport.pdf").exists());

        let undone = undo(&db, std::slice::from_ref(&root), done.operation_id.unwrap()).unwrap();
        assert_eq!(undone.message, "Undo put back 1 file");
        assert!(!undone.retry_possible);
        assert!(root.join("passport.pdf").exists());
    }

    #[test]
    fn a_copy_and_a_rename_go_through_core() {
        let (_dir, root, db) = setup();
        let roots = std::slice::from_ref(&root);
        let copy = FileAction::Copy {
            files: vec![root.join("passport.pdf")],
            target: root.clone(),
        };
        let copied = run_action(&db, roots, &copy).unwrap();
        assert!(
            copied.message.contains("as passport-2.pdf"),
            "{}",
            copied.message
        );
        let undone = undo(&db, roots, copied.operation_id.unwrap()).unwrap();
        assert_eq!(undone.message, "Undo removed the copy of 1 file");
        let copied = run_action(&db, roots, &copy).unwrap();
        assert!(copied.operation_id.is_some());

        let rename = FileAction::Rename {
            file: root.join("passport-2.pdf"),
            new_name: "spare.pdf".into(),
        };
        let renamed = run_action(&db, roots, &rename).unwrap();
        assert!(
            renamed
                .message
                .starts_with("Renamed passport-2.pdf to spare.pdf"),
            "{}",
            renamed.message
        );
        assert_eq!(fs::read(root.join("spare.pdf")).unwrap(), b"passport");
    }

    #[test]
    fn a_copy_or_move_of_several_files_acts_on_all_of_them() {
        let (_dir, root, db) = setup();
        let roots = std::slice::from_ref(&root);
        fs::write(root.join("lease.pdf"), b"lease").unwrap();
        IndexDb::open(&db).unwrap().reindex(&[&root]).unwrap();
        let files = vec![root.join("passport.pdf"), root.join("lease.pdf")];

        let copy = FileAction::Copy {
            files: files.clone(),
            target: root.join("visa"),
        };
        let copied = run_action(&db, roots, &copy).unwrap();
        assert_eq!(copied.message, "Copied 2 files to visa · ⌘Z undoes it");
        assert!(root.join("visa/passport.pdf").exists() && root.join("passport.pdf").exists());
        undo(&db, roots, copied.operation_id.unwrap()).unwrap();

        let r#move = FileAction::Move {
            files,
            target: root.join("visa"),
        };
        let moved = run_action(&db, roots, &r#move).unwrap();
        assert_eq!(moved.message, "Moved 2 files to visa · ⌘Z undoes it");
        assert!(root.join("visa/lease.pdf").exists() && !root.join("lease.pdf").exists());
    }

    #[test]
    fn a_type_picked_by_hand_is_saved_and_the_row_shows_it() {
        let (_dir, root, db) = setup();
        let action = FileAction::SetType {
            file: root.join("passport.pdf"),
            doc_type: DocType::BankStatement,
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(done.operation_id, None);
        assert_eq!(done.message, "passport.pdf is now tagged bank statement");

        // The list shows a type once the file has a model answer; the hand-set one wins.
        let index = IndexDb::open(&db).unwrap();
        let hash = index.files().unwrap()[0].hash.clone();
        index
            .store_classification(&hash, &passport_answer())
            .unwrap();
        let rows = crate::indexer::read_rows(&db, None).unwrap();
        assert_eq!(rows[0].doc_type, "bank statement");
        assert_eq!(rows[0].confidence, crate::rows::Confidence::ByHand);
        assert_eq!(fs::read(root.join("passport.pdf")).unwrap(), b"passport");
    }

    #[test]
    fn a_file_changed_since_the_index_keeps_no_type_and_says_so() {
        let (_dir, root, db) = setup();
        fs::write(root.join("passport.pdf"), b"edited").unwrap();
        let action = FileAction::SetType {
            file: root.join("passport.pdf"),
            doc_type: DocType::BankStatement,
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert!(
            done.message.contains("changed since it was indexed"),
            "{}",
            done.message
        );
        let index = IndexDb::open(&db).unwrap();
        for file in index.files().unwrap() {
            assert_eq!(index.user_type(&file.hash).unwrap(), None);
        }
    }

    fn passport_answer() -> doc_packer_core::classify::Classification {
        doc_packer_core::classify::Classification {
            fields: doc_packer_core::types::DocumentFields {
                doc_type: DocType::Passport,
                confidence: 0.4,
                person_name: None,
                issue_date: None,
                expiry_date: None,
                period_start: None,
                period_end: None,
                issuer: None,
                evidence: None,
            },
            fallback_level: 0,
            model: "m".into(),
            prompt_version: None,
            by_hand: false,
        }
    }

    #[test]
    fn a_folder_in_the_selection_is_named_and_nothing_is_left_to_undo() {
        let (_dir, root, db) = setup();
        let action = FileAction::Move {
            files: vec![root.join("visa")],
            target: root.clone(),
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(done.operation_id, None);
        assert_eq!(done.message, "visa: not moved, only files can be moved");
    }

    #[test]
    fn a_drop_from_finder_says_what_was_copied_and_what_was_not() {
        let (dir, root, db) = setup();
        let desktop = dir.path().join("desktop");
        fs::create_dir_all(desktop.join("scans")).unwrap();
        fs::write(desktop.join("lease.pdf"), b"lease").unwrap();
        fs::write(desktop.join("notes.txt"), b"notes").unwrap();
        let action = FileAction::CopyDropped {
            files: ["lease.pdf", "scans", "notes.txt"]
                .map(|name| desktop.join(name))
                .to_vec(),
            target: root.join("visa"),
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(
            done.message,
            "Copied lease.pdf to visa · scans: not copied, only files can be copied · \
             notes.txt: not copied, only PDFs and photos (PNG, JPG, HEIC) can be added · \
             ⌘Z undoes it"
        );
        // Only the copy: a path outside the added folders would make ⌘Z forget the drop.
        assert_eq!(done.paths, vec![root.join("visa/lease.pdf")]);
        assert!(desktop.join("lease.pdf").exists());
    }

    #[test]
    fn a_target_outside_the_added_folders_is_an_error() {
        let (dir, root, db) = setup();
        let action = FileAction::Move {
            files: vec![root.join("passport.pdf")],
            target: dir.path().to_path_buf(),
        };
        let err = run_action(&db, std::slice::from_ref(&root), &action).unwrap_err();
        assert!(
            format!("{err:#}").contains("not a folder you added"),
            "{err:#}"
        );
        assert!(root.join("passport.pdf").exists());
    }
}
