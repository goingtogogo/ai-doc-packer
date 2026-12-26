//! Pack Apply and its undo, in the moments that once lost or cut off a file.

use super::file_safety::{save_as_new, with_db_file};
use super::*;
use crate::apply::{ApplyError, KeepReason};
use std::fs::File;
use std::time::Duration;

/// A plan that copies `source` as `01-letter.pdf`.
fn letter_plan(source: &Path) -> ApplyPlan {
    ApplyPlan {
        title: "Visa".into(),
        items: vec![PlanItem {
            source: source.to_path_buf(),
            name: "letter".into(),
            label: "Letter".into(),
        }],
    }
}

fn states(s: &Setup, operation_id: i64) -> Vec<LoggedFileState> {
    let files = s.db.operation_files(operation_id).unwrap().unwrap();
    files.iter().map(|file| file.state).collect()
}

#[test]
fn a_pack_on_a_disk_without_a_safe_rename_is_whole_and_can_be_undone() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let visa = s.path("visa");
    fs::write(visa.join("README.txt"), b"my notes").unwrap();
    NO_SAFE_RENAME.set(true);
    let applied = apply::apply(&s.db, &letter_plan(&letter), &visa).unwrap();

    let ours = ["01-letter.pdf", "README-2.txt", "README.txt"];
    assert_eq!(names(&visa), ours);
    assert_eq!(fs::read(&applied.files[0].path).unwrap(), b"letter bytes");
    let readme = fs::read_to_string(&applied.files[1].path).unwrap();
    assert!(readme.contains("[x] 01-letter.pdf  Letter"), "{readme}");
    assert!(s.db.unfinished_copies().unwrap().is_empty());
    assert!(s.db.half_written_copies().unwrap().is_empty());

    let undone = apply::undo(&s.db, applied.operation_id).unwrap();
    assert_eq!(undone.removed.len(), 2, "{undone:?}");
    assert_eq!(names(&visa), ["README.txt"]);
}

/// Makes one file of an Apply while the log is busy the whole time, and saves the user's own
/// file at its name `name` during the wait. Returns what is at that name afterwards.
fn save_while_apply_waits(content: Content, stem: &str, ext: &str) -> (SkipReason, Vec<u8>) {
    let mut s = Setup::new();
    let other_app = with_db_file(&mut s);
    let visa = s.path("visa");
    let theirs = visa.join(format!("{stem}.{ext}"));
    let job = Job {
        db: &s.db,
        operation_id: s.db.start_apply(visa.to_str().unwrap()).unwrap(),
        content,
        folder: &visa,
        stem,
        ext,
        log_as: LogAs::Apply,
    };
    let mut hidden = start_copy(&job).unwrap();
    other_app.execute_batch("BEGIN IMMEDIATE").unwrap();
    let failed = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            save_as_new(&theirs, b"their own file");
        });
        copy::finish_copy(&job, &mut hidden).unwrap_err()
    });
    assert_eq!(states(&s, job.operation_id), []);
    (failed, fs::read(&theirs).unwrap())
}

#[test]
fn a_file_saved_while_apply_waits_for_the_log_is_never_deleted() {
    let dir = TempDir::new().unwrap();
    let letter = dir.path().join("letter.pdf");
    fs::write(&letter, b"letter bytes").unwrap();
    let copy = Content::CopyOf(letter.to_str().unwrap());
    let (failed, left) = save_while_apply_waits(copy, "01-letter", "pdf");
    assert_eq!(left, b"their own file");
    assert!(matches!(failed, SkipReason::Failed(_)), "{failed:?}");

    let readme = Content::Bytes(b"the checklist");
    let (_, left) = save_while_apply_waits(readme, "README", "txt");
    assert_eq!(left, b"their own file");
}

#[test]
fn an_apply_that_cannot_log_leaves_no_file_and_says_which_one_failed() {
    let mut s = Setup::new();
    let letter = outside_letter(&s);
    let visa = s.path("visa");
    let other = with_db_file(&mut s);
    // Fails only the final log row, after the copy was written in full.
    other
        .execute_batch(
            "CREATE TRIGGER no_log BEFORE INSERT ON operation_files
             BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END",
        )
        .unwrap();
    for no_safe_rename in [false, true] {
        NO_SAFE_RENAME.set(no_safe_rename);
        let err = apply::apply(&s.db, &letter_plan(&letter), &visa).unwrap_err();
        let ApplyError::Incomplete { cause, .. } = err else {
            panic!("expected Incomplete, got {err:?}");
        };
        assert!(matches!(*cause, ApplyError::NotCopied { path, .. } if path == letter));
        assert!(names(&visa).is_empty(), "{:?}", names(&visa));
    }
}

#[test]
fn undo_of_an_apply_keeps_the_only_file_when_the_original_leads_to_the_copy() {
    let s = Setup::new();
    let scans = s.outside.join("scans");
    fs::create_dir(&scans).unwrap();
    // Named like its copy, so the path finds the copy once `scans` is a link to the pack.
    let original = scans.join("01-letter.pdf");
    fs::write(&original, b"letter bytes").unwrap();
    let visa = s.path("visa");
    let applied = apply::apply(&s.db, &letter_plan(&original), &visa).unwrap();
    fs::remove_dir_all(&scans).unwrap();
    std::os::unix::fs::symlink(&visa, &scans).unwrap();

    let undone = apply::undo(&s.db, applied.operation_id).unwrap();
    assert_eq!(undone.kept[0].reason, KeepReason::SourceGone);
    assert_eq!(
        fs::read(visa.join("01-letter.pdf")).unwrap(),
        b"letter bytes"
    );
}

#[test]
fn undo_of_an_apply_checks_the_copy_after_it_has_read_the_whole_original() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let applied = apply::apply(&s.db, &letter_plan(&letter), &s.path("visa")).unwrap();
    let copy = applied.files[0].path.clone();
    // A pipe, so the original is as slow to read as this test wants.
    fs::remove_file(&letter).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&letter).status();
    assert!(made.unwrap().success());

    let undone = std::thread::scope(|scope| {
        scope.spawn(|| {
            use std::io::Write;
            let mut original = File::options().write(true).open(&letter).unwrap();
            fs::write(&copy, b"signed by the user").unwrap();
            original.write_all(b"letter bytes").unwrap();
        });
        apply::undo(&s.db, applied.operation_id).unwrap()
    });
    assert_eq!(undone.kept[0].reason, KeepReason::Changed);
    assert_eq!(fs::read(&copy).unwrap(), b"signed by the user");
}

#[test]
fn undo_of_an_apply_looks_at_the_copy_once_more_right_before_it_deletes() {
    let mut s = Setup::new();
    let other_app = with_db_file(&mut s);
    let letter = outside_letter(&s);
    let applied = apply::apply(&s.db, &letter_plan(&letter), &s.path("visa")).unwrap();
    let copy = &applied.files[0].path;
    other_app.execute_batch("BEGIN IMMEDIATE").unwrap();
    let undone = std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            fs::write(copy, b"signed by the user").unwrap();
            other_app.execute_batch("COMMIT").unwrap();
        });
        apply::undo(&s.db, applied.operation_id).unwrap()
    });
    assert_eq!(undone.kept[0].reason, KeepReason::Changed);
    assert_eq!(fs::read(copy).unwrap(), b"signed by the user");
    assert_eq!(
        states(&s, applied.operation_id)[0],
        LoggedFileState::Created
    );
}

#[test]
fn undo_of_an_apply_can_be_tried_again_when_its_drive_is_back() {
    let s = Setup::new();
    let stick = "/Volumes/doc-packer test drive that is not there";
    let operation = s.db.start_apply(stick).unwrap();
    let copy = format!("{stick}/01-letter.pdf");
    s.db.log_created_file(operation, &copy, None, "hash", (1, 2))
        .unwrap();

    let undone = apply::undo(&s.db, operation).unwrap();
    assert!(undone.missing.is_empty(), "{undone:?}");
    assert_eq!(undone.kept[0].reason, KeepReason::DriveMissing);
    assert_eq!(states(&s, operation), [LoggedFileState::Created]);
}
