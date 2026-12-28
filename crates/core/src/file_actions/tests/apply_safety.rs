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
            not_ticked: None,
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
    assert_eq!(failed, SkipReason::IndexBusy);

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
        use std::os::unix::fs::OpenOptionsExt;
        scope.spawn(|| {
            use std::io::Write;
            let mut original = File::options().write(true).open(&letter).unwrap();
            fs::write(&copy, b"signed by the user").unwrap();
            let _ = original.write_all(b"letter bytes");
        });
        let undone = apply::undo(&s.db, applied.operation_id).unwrap();
        // If undo never read the original, the thread above would wait for a reader forever.
        let mut reader = File::options();
        let _ = reader
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&letter);
        undone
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

/// A pack Apply into `folder` that was cut short: its hidden file, half written.
fn cut_off_apply(s: &Setup, folder: &Path) -> PathBuf {
    use std::io::Write;
    let letter = outside_letter(s);
    let mut hidden = start_copy(&Job {
        db: &s.db,
        operation_id: s.db.start_apply(folder.to_str().unwrap()).unwrap(),
        content: Content::CopyOf(letter.to_str().unwrap()),
        folder,
        stem: "01-letter",
        ext: "pdf",
        log_as: LogAs::Apply,
    })
    .unwrap();
    hidden.file.write_all(b"letter by").unwrap();
    app_is_gone(hidden)
}

#[test]
fn the_next_start_cleans_the_picked_folder_and_touches_nothing_next_to_it() {
    let s = Setup::new();
    let cut_off = cut_off_apply(&s, &s.outside);
    // Named like ours, but not in the log.
    let stranger = s.outside.join(".doc-packer-notes.part");
    fs::write(&stranger, b"mine").unwrap();
    let letter = outside_letter(&s);
    let before = [Stamp::at(&stranger).unwrap(), Stamp::at(&letter).unwrap()];

    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(!cut_off.exists());
    assert!(s.db.unfinished_copies().unwrap().is_empty());
    let after = [Stamp::at(&stranger).unwrap(), Stamp::at(&letter).unwrap()];
    assert_eq!(after, before);
}

#[test]
fn a_leftover_outside_added_folders_is_kept_unless_that_apply_was_writing_it() {
    // The list's own copies stay inside added folders.
    let s = Setup::new();
    let hidden = start_copy(&copy_job(&s, "/usb/letter.pdf", &s.outside)).unwrap();
    let of_the_list = app_is_gone(hidden);
    // Logged by an Apply, but not directly in its folder.
    let deeper = s.outside.join("deeper");
    fs::create_dir(&deeper).unwrap();
    let not_in_its_folder = deeper.join(".doc-packer-1.part");
    fs::write(&not_in_its_folder, b"half").unwrap();
    let operation = s.db.start_apply(s.outside.to_str().unwrap()).unwrap();
    s.db.log_unfinished(operation, "", not_in_its_folder.to_str().unwrap(), None)
        .unwrap();

    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(of_the_list.exists());
    assert!(not_in_its_folder.exists());
}

#[test]
fn a_picked_folder_swapped_for_a_link_is_not_cleaned() {
    let s = Setup::new();
    let pack = s.outside.join("pack");
    fs::create_dir(&pack).unwrap();
    let cut_off = cut_off_apply(&s, &pack);
    let moved = s.outside.join("elsewhere");
    fs::rename(&pack, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &pack).unwrap();

    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(cut_off.exists());
    assert_eq!(s.db.unfinished_copies().unwrap(), [cut_off]);
}

#[test]
fn a_leftover_another_app_is_still_writing_is_kept() {
    let s = Setup::new();
    let folder = s.outside.clone();
    let hidden = start_copy(&Job {
        db: &s.db,
        operation_id: s.db.start_apply(folder.to_str().unwrap()).unwrap(),
        content: Content::Bytes(b""),
        folder: &folder,
        stem: "README",
        ext: "txt",
        log_as: LogAs::Apply,
    })
    .unwrap();
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(hidden.path.exists());
}

#[test]
fn undo_of_an_apply_tells_an_ejected_original_and_a_changed_disk_apart() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let applied = apply::apply(&s.db, &letter_plan(&letter), &s.path("visa")).unwrap();
    let set = |change: &str| {
        let tx = s.db.transaction().unwrap();
        tx.execute(change, []).unwrap();
        tx.commit().unwrap();
    };
    let reasons = || -> Vec<KeepReason> {
        let undone = apply::undo(&s.db, applied.operation_id).unwrap();
        undone.kept.iter().map(|kept| kept.reason).collect()
    };
    set("UPDATE operation_files SET dev = dev + 1");
    let disk_changed = KeepReason::DiskChanged;
    assert_eq!(reasons(), [disk_changed, disk_changed]);
    set("UPDATE operation_files SET dev = dev - 1");
    set(
        "UPDATE operation_files SET source_path = '/Volumes/doc-packer not there/letter.pdf'
         WHERE source_path IS NOT NULL",
    );
    assert_eq!(reasons(), [KeepReason::SourceUnreadable]);
    assert_eq!(names(&s.path("visa")), ["01-letter.pdf"]);
}
