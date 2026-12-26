//! The moments when another app, or the user, changes a file while a copy or an undo runs.
//! Each test once lost a file.

use super::copy::{copy_to_final_name, finish_copy};
use super::*;
use std::fs::File;
use std::time::Duration;

/// Saves `bytes` as a new file at `path`, the way most apps do.
pub(super) fn save_as_new(path: &Path, bytes: &[u8]) {
    let new = path.with_extension("tmp");
    fs::write(&new, bytes).unwrap();
    fs::rename(&new, path).unwrap();
}

/// A database file, and a second connection that can keep it busy like another app's re-index.
pub(super) fn with_db_file(s: &mut Setup) -> Connection {
    let path = s.outside.join("index.sqlite");
    s.db = IndexDb::open(&path).unwrap();
    // The app waits 5 seconds; a test need not.
    let wait = Duration::from_millis(400);
    s.db.transaction().unwrap().busy_timeout(wait).unwrap();
    Connection::open(path).unwrap()
}

#[test]
fn a_disk_without_a_safe_rename_still_gets_the_copy_and_nothing_is_overwritten() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    fs::write(s.path("visa/letter.pdf"), b"another letter").unwrap();
    NO_SAFE_RENAME.set(true);
    let report = drop_into(&s, &[letter], &s.path("visa"));

    let copy = s.path("visa/letter-2.pdf");
    assert_eq!(report.done[0].to, copy);
    assert_eq!(fs::read(&copy).unwrap(), b"letter bytes");
    assert_eq!(
        fs::read(s.path("visa/letter.pdf")).unwrap(),
        b"another letter"
    );
    assert_eq!(names(&s.path("visa")), vec!["letter-2.pdf", "letter.pdf"]);
    assert!(s.db.unfinished_copies().unwrap().is_empty());
    assert!(s.db.half_written_copies().unwrap().is_empty());

    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(undone_paths(&undone), [copy]);
}

#[test]
fn two_files_with_one_name_are_both_copied_and_both_moved() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    fs::write(s.path("letter.pdf"), b"another letter").unwrap();
    let files = [letter, s.path("letter.pdf")];
    let report = drop_into(&s, &files, &s.path("visa"));
    assert_eq!(report.done.len(), 2, "{report:?}");
    assert_eq!(names(&s.path("visa")), vec!["letter-2.pdf", "letter.pdf"]);

    fs::create_dir(s.path("other")).unwrap();
    let files = [s.path("letter.pdf"), s.path("visa/letter.pdf")];
    let report = move_files(&s.db, &s.roots(), &files, &s.path("other")).unwrap();
    assert_eq!(report.done.len(), 2, "{report:?}");
    assert_eq!(names(&s.path("other")), vec!["letter-2.pdf", "letter.pdf"]);
}

/// The part of a copy of `letter.pdf` that gives it its real name in `visa/`, with the log
/// busy the whole time. `meanwhile` runs during the wait. Returns what is at that name after.
fn name_a_copy_while_the_log_is_busy(
    second_write: bool,
    meanwhile: impl Fn(&Path) + Sync,
) -> (SkipReason, Option<Vec<u8>>) {
    let mut s = Setup::new();
    let other_app = with_db_file(&mut s);
    let letter = outside_letter(&s);
    let visa = s.path("visa");
    let copy = visa.join("letter.pdf");
    let job = copy_job(&s, letter.to_str().unwrap(), &visa);
    let mut hidden = start_copy(&job).unwrap();
    if second_write {
        fs::write(&hidden.path, b"letter bytes").unwrap();
    }

    other_app.execute_batch("BEGIN IMMEDIATE").unwrap();
    let failed = std::thread::scope(|scope| {
        scope.spawn(|| {
            // The second write is at the real name as soon as its first byte is.
            let started = || fs::metadata(&copy).is_ok_and(|meta| meta.len() > 0);
            while second_write && !started() {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(100));
            meanwhile(&copy);
        });
        if second_write {
            copy_to_final_name(&job, &hidden.path).unwrap_err()
        } else {
            finish_copy(&job, &mut hidden).unwrap_err()
        }
    });
    (failed, fs::read(&copy).ok())
}

#[test]
fn a_file_saved_while_the_log_is_busy_is_never_deleted() {
    let theirs = b"their own letter";
    let save = |copy: &Path| save_as_new(copy, theirs);
    let (failed, left) = name_a_copy_while_the_log_is_busy(false, save);
    assert_eq!(left.as_deref(), Some(&theirs[..]));
    assert_eq!(failed, SkipReason::IndexBusy);

    // The second one writes into our own file, so it keeps its inode.
    let write_into = |copy: &Path| fs::write(copy, theirs).unwrap();
    let ways: [&(dyn Fn(&Path) + Sync); 2] = [&save, &write_into];
    for change in ways {
        let (failed, left) = name_a_copy_while_the_log_is_busy(true, change);
        assert_eq!(left.as_deref(), Some(&theirs[..]));
        assert!(
            matches!(failed, SkipReason::ChangedMeanwhile(_)),
            "{failed:?}"
        );
    }
}

#[test]
fn a_copy_that_could_not_be_logged_is_not_left_behind() {
    for second_write in [false, true] {
        let (_, left) = name_a_copy_while_the_log_is_busy(second_write, |_| {});
        assert_eq!(left, None);
    }
}

/// Fails only when it is committed, so after the rename.
fn log_that_cannot_be_saved(conn: &Connection) -> Result<(), DbError> {
    conn.pragma_update(None, "defer_foreign_keys", true)?;
    log_action(conn, 999, "/a", "/b", "", (0, 0))
}

#[test]
fn a_move_whose_log_cannot_be_saved_is_taken_back() {
    let s = Setup::new();
    let (from, to) = (s.path("passport.pdf"), s.path("visa/passport.pdf"));
    let failed = move_logged(&s.db, &from, &to, log_that_cannot_be_saved);
    assert!(matches!(failed, Err(MoveFail::Failed(_))));
    assert_eq!(fs::read(&from).unwrap(), b"passport bytes");
    assert!(!to.exists());
}

#[test]
fn a_file_changed_after_the_rename_is_not_taken_back() {
    let ways: [fn(&Path, &[u8]); 2] = [|path, bytes| fs::write(path, bytes).unwrap(), save_as_new];
    for change in ways {
        let s = Setup::new();
        let (hidden, to) = (s.path("visa/.hidden.part"), s.path("visa/letter.pdf"));
        fs::write(&hidden, b"letter bytes").unwrap();
        let stamp = Stamp::at(&hidden).unwrap();
        fs::rename(&hidden, &to).unwrap();
        change(&to, b"their own letter");

        let failed = take_back(&hidden, &to, &stamp, DbError::InMemory);
        assert!(matches!(failed, MoveFail::LeftAsIs));
        assert_eq!(fs::read(&to).unwrap(), b"their own letter");
    }
}

#[test]
fn a_folder_that_moves_during_the_copy_is_named_as_the_problem() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let visa = s.path("visa");
    let job = copy_job(&s, letter.to_str().unwrap(), &visa);
    let mut hidden = start_copy(&job).unwrap();
    fs::rename(&visa, s.path("visa 2026")).unwrap();
    let failed = finish_copy(&job, &mut hidden).unwrap_err();
    assert_eq!(failed, SkipReason::FolderMoved);
}

/// macOS can let a user add files to a shared folder but not delete or rename them there.
#[cfg(target_os = "macos")]
#[test]
fn a_folder_that_allows_no_renames_is_named_as_the_problem() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let visa = s.path("visa");
    let chmod = |change: &str| {
        let mut command = std::process::Command::new("/bin/chmod");
        let command = command
            .args([change, "everyone deny delete_child"])
            .arg(&visa);
        assert!(command.status().unwrap().success());
    };
    chmod("+a");
    let report = drop_into(&s, &[letter], &visa);
    chmod("-a");
    assert_eq!(report.skipped[0].reason, SkipReason::FolderRefused);
    assert!(!visa.join("letter.pdf").exists());

    // The hidden copy could not be deleted either; the next start can.
    assert_eq!(names(&visa).len(), 1);
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(names(&visa).is_empty());
}

#[test]
fn undo_keeps_the_only_file_when_the_original_is_now_a_link_to_the_copy() {
    let s = Setup::new();
    let scans = s.outside.join("scans");
    fs::create_dir(&scans).unwrap();
    fs::write(scans.join("letter.pdf"), b"letter bytes").unwrap();
    let report = drop_into(&s, &[scans.join("letter.pdf")], &s.path("visa"));
    fs::remove_dir_all(&scans).unwrap();
    std::os::unix::fs::symlink(s.path("visa"), &scans).unwrap();

    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert!(undone.undone.is_empty());
    assert_eq!(undone.kept[0].reason, UndoKeep::SourceGone);
    assert!(s.path("visa/letter.pdf").exists());
}

#[test]
fn undo_checks_the_copy_after_it_has_read_the_whole_original() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let report = drop_into(&s, std::slice::from_ref(&letter), &s.path("visa"));
    let copy = s.path("visa/letter.pdf");
    // A pipe, so the original is as slow to read as this test wants.
    fs::remove_file(&letter).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&letter).status();
    assert!(made.unwrap().success());

    let undone = std::thread::scope(|scope| {
        scope.spawn(|| {
            use std::io::Write;
            let mut original = File::options().write(true).open(&letter).unwrap();
            // Same size and date, so only reading the copy last can find it.
            let date = fs::metadata(&copy).unwrap().modified().unwrap();
            fs::write(&copy, b"LETTER BYTES").unwrap();
            let edited = File::options().write(true).open(&copy).unwrap();
            edited.set_modified(date).unwrap();
            original.write_all(b"letter bytes").unwrap();
        });
        undo_action(&s.db, &s.roots(), report.operation_id).unwrap()
    });
    assert_eq!(undone.kept[0].reason, UndoKeep::Changed);
    assert_eq!(fs::read(&copy).unwrap(), b"LETTER BYTES");
}

/// Undoes a drop while the log is busy; `meanwhile` runs once both files were checked.
fn undo_while_the_log_is_busy(meanwhile: impl Fn(&Path, &Path) + Sync) -> (UndoKeep, bool) {
    let mut s = Setup::new();
    let other_app = with_db_file(&mut s);
    let letter = outside_letter(&s);
    let report = drop_into(&s, std::slice::from_ref(&letter), &s.path("visa"));
    let copy = s.path("visa/letter.pdf");
    other_app.execute_batch("BEGIN IMMEDIATE").unwrap();
    let undone = std::thread::scope(|scope| {
        let (letter, copy, meanwhile) = (&letter, &copy, &meanwhile);
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            meanwhile(letter, copy);
            other_app.execute_batch("COMMIT").unwrap();
        });
        undo_action(&s.db, &s.roots(), report.operation_id).unwrap()
    });
    assert!(undone.undone.is_empty(), "{undone:?}");
    (undone.kept[0].reason.clone(), copy.exists())
}

#[test]
fn undo_looks_at_both_files_once_more_right_before_it_deletes() {
    let edited = undo_while_the_log_is_busy(|_, copy| fs::write(copy, b"edited").unwrap());
    assert_eq!(edited, (UndoKeep::Changed, true));
    let replaced = undo_while_the_log_is_busy(|_, copy| save_as_new(copy, b"letter bytes"));
    assert_eq!(replaced, (UndoKeep::Changed, true));
    let original_gone = undo_while_the_log_is_busy(|letter, _| fs::remove_file(letter).unwrap());
    assert_eq!(original_gone, (UndoKeep::SourceGone, true));
}

#[test]
fn undo_keeps_its_step_while_the_copys_own_drive_is_ejected() {
    let s = Setup::new();
    let stick = PathBuf::from("/Volumes/doc-packer test drive that is not there");
    let operation =
        s.db.start_action(ActionKind::Copy, stick.to_str().unwrap())
            .unwrap();
    let (from, to) = (stick.join("letter.pdf"), stick.join("letter-2.pdf"));
    let (from, to) = (from.to_str().unwrap(), to.to_str().unwrap());
    let tx = s.db.transaction().unwrap();
    log_action(&tx, operation, from, to, "hash", (1, 2)).unwrap();
    tx.commit().unwrap();

    let undone = undo_action(&s.db, &[stick], operation).unwrap();
    assert_eq!(undone.kept[0].reason, UndoKeep::DriveMissing);
}

#[test]
fn a_target_folder_that_is_gone_before_the_copy_starts_is_named_as_the_problem() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let visa = s.path("visa");
    fs::remove_dir(&visa).unwrap();
    let failed = start_copy(&copy_job(&s, letter.to_str().unwrap(), &visa));
    assert_eq!(failed.err(), Some(SkipReason::FolderMoved));
}

#[test]
fn undo_never_touches_a_file_on_a_disk_that_changed_its_number() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let copied = drop_into(&s, std::slice::from_ref(&letter), &s.path("visa"));
    let passport = [s.path("passport.pdf")];
    let moved = move_files(&s.db, &s.roots(), &passport, &s.path("visa")).unwrap();
    // As if macOS gave the reconnected disk another number.
    let tx = s.db.transaction().unwrap();
    tx.execute("UPDATE file_actions SET dev = dev + 1", [])
        .unwrap();
    tx.commit().unwrap();
    for operation in [copied.operation_id, moved.operation_id] {
        let undone = undo_action(&s.db, &s.roots(), operation).unwrap();
        assert_eq!(undone.kept[0].reason, UndoKeep::DiskChanged);
    }
    assert_eq!(names(&s.path("visa")), ["letter.pdf", "passport.pdf"]);

    // Edited too: that is the reason that matters.
    fs::write(s.path("visa/letter.pdf"), b"edited").unwrap();
    let undone = undo_action(&s.db, &s.roots(), copied.operation_id).unwrap();
    assert_eq!(undone.kept[0].reason, UndoKeep::Changed);
}

#[test]
fn a_copy_undo_deleted_is_never_called_kept_when_the_log_fails_after() {
    let mut s = Setup::new();
    let other_app = with_db_file(&mut s);
    let letter = outside_letter(&s);
    let report = drop_into(&s, &[letter], &s.path("visa"));
    // A reader lets undo write its log row, but not save it.
    other_app.execute_batch("BEGIN").unwrap();
    let count = "SELECT count(*) FROM operations";
    let _: i64 = other_app.query_row(count, [], |row| row.get(0)).unwrap();
    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(undone_paths(&undone), [s.path("visa/letter.pdf")]);
    assert!(!s.path("visa/letter.pdf").exists());
    other_app.execute_batch("COMMIT").unwrap();
    // The log really was not saved; the next undo finds the file gone.
    let again = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(again.kept[0].reason, UndoKeep::Gone);
}

#[test]
fn undo_says_when_the_index_is_busy_and_deletes_nothing() {
    let mut s = Setup::new();
    let other_app = with_db_file(&mut s);
    let letter = outside_letter(&s);
    let report = drop_into(&s, &[letter], &s.path("visa"));
    other_app.execute_batch("BEGIN IMMEDIATE").unwrap();
    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(undone.kept[0].reason, UndoKeep::IndexBusy);
    assert!(s.path("visa/letter.pdf").exists());
}
