use super::*;
use crate::apply::{self, ApplyPlan, PlanItem};
use tempfile::TempDir;

/// An added folder `docs/` holding `passport.pdf` and an empty `visa/`, indexed.
struct Setup {
    _dir: TempDir,
    outside: PathBuf,
    root: PathBuf,
    db: IndexDb,
}

impl Setup {
    fn new() -> Setup {
        let dir = TempDir::new().unwrap();
        // Canonical, as the app stores added folders (macOS temp dirs sit behind a link).
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("docs");
        fs::create_dir_all(root.join("visa")).unwrap();
        fs::write(root.join("passport.pdf"), b"passport bytes").unwrap();
        let outside = base.join("elsewhere");
        fs::create_dir_all(&outside).unwrap();
        let mut db = IndexDb::open_in_memory().unwrap();
        db.reindex(&[&root]).unwrap();
        Setup {
            _dir: dir,
            outside,
            root,
            db,
        }
    }

    fn roots(&self) -> Vec<PathBuf> {
        vec![self.root.clone()]
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn indexed_paths(&self) -> Vec<PathBuf> {
        self.db
            .current_files()
            .unwrap()
            .into_iter()
            .map(|f| f.path)
            .collect()
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_move_takes_the_file_and_its_index_row_to_the_folder() {
    let s = Setup::new();
    let report = move_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();

    assert_eq!(
        report.done,
        vec![DoneFile {
            from: s.path("passport.pdf"),
            to: s.path("visa/passport.pdf"),
        }]
    );
    assert!(!s.path("passport.pdf").exists());
    assert_eq!(
        fs::read(s.path("visa/passport.pdf")).unwrap(),
        b"passport bytes"
    );
    assert_eq!(s.indexed_paths(), vec![s.path("visa/passport.pdf")]);
}

#[test]
fn a_move_never_overwrites_it_adds_a_suffix() {
    let s = Setup::new();
    fs::write(s.path("visa/passport.pdf"), b"another passport").unwrap();
    let report = move_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();

    assert_eq!(report.done[0].to, s.path("visa/passport-2.pdf"));
    assert_eq!(
        fs::read(s.path("visa/passport.pdf")).unwrap(),
        b"another passport"
    );
    assert_eq!(
        fs::read(s.path("visa/passport-2.pdf")).unwrap(),
        b"passport bytes"
    );
}

#[test]
fn a_move_into_its_own_folder_does_nothing() {
    let s = Setup::new();
    let report = move_files(&s.db, &s.roots(), &[s.path("passport.pdf")], &s.root).unwrap();
    assert!(report.done.is_empty());
    assert_eq!(report.skipped[0].reason, SkipReason::AlreadyThere);
    assert!(s.path("passport.pdf").exists());
}

#[test]
fn nothing_outside_the_added_folders_is_touched() {
    let s = Setup::new();
    let err = move_files(&s.db, &s.roots(), &[s.path("passport.pdf")], &s.outside).unwrap_err();
    assert!(matches!(err, ActionError::TargetOutside { .. }), "{err}");

    let stranger = s.outside.join("letter.pdf");
    fs::write(&stranger, b"letter").unwrap();
    let report = move_files(
        &s.db,
        &s.roots(),
        std::slice::from_ref(&stranger),
        &s.path("visa"),
    )
    .unwrap();
    assert_eq!(report.skipped[0].reason, SkipReason::OutsideFolders);
    assert!(stranger.exists());
    assert!(s.path("passport.pdf").exists());
}

#[test]
fn folders_and_links_are_not_moved() {
    let s = Setup::new();
    std::os::unix::fs::symlink(s.path("passport.pdf"), s.path("link.pdf")).unwrap();
    let report = move_files(
        &s.db,
        &s.roots(),
        &[s.path("visa"), s.path("link.pdf")],
        &s.root,
    )
    .unwrap();
    assert!(report.done.is_empty());
    assert_eq!(report.skipped[0].reason, SkipReason::NotAFile);
    assert_eq!(report.skipped[1].reason, SkipReason::Link);
}

#[test]
fn a_rename_keeps_the_folder_and_adds_a_suffix_on_a_clash() {
    let s = Setup::new();
    fs::write(s.path("old passport.pdf"), b"old").unwrap();
    let report = rename_file(
        &s.db,
        &s.roots(),
        &s.path("passport.pdf"),
        " old passport.pdf ",
    )
    .unwrap();

    assert_eq!(report.done[0].to, s.path("old passport-2.pdf"));
    assert_eq!(fs::read(s.path("old passport.pdf")).unwrap(), b"old");
    assert_eq!(
        fs::read(s.path("old passport-2.pdf")).unwrap(),
        b"passport bytes"
    );
}

#[test]
fn a_rename_that_only_changes_case_works() {
    let s = Setup::new();
    let report = rename_file(&s.db, &s.roots(), &s.path("passport.pdf"), "Passport.pdf").unwrap();

    assert_eq!(report.done[0].to, s.path("Passport.pdf"));
    assert_eq!(names(&s.root), vec!["Passport.pdf", "visa"]);
    assert_eq!(fs::read(s.path("Passport.pdf")).unwrap(), b"passport bytes");
}

#[test]
fn a_name_must_be_a_plain_visible_name() {
    let s = Setup::new();
    for bad in ["", "  ", ".", "..", ".hidden.pdf", "a/b.pdf"] {
        let err = rename_file(&s.db, &s.roots(), &s.path("passport.pdf"), bad).unwrap_err();
        assert!(matches!(err, ActionError::BadName(_)), "{bad}: {err}");
    }
    assert!(s.path("passport.pdf").exists());
}

#[test]
fn undo_puts_a_moved_file_back_with_its_index_row() {
    let s = Setup::new();
    let report = move_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();
    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();

    assert_eq!(undone.undone, vec![s.path("visa/passport.pdf")]);
    assert_eq!(fs::read(s.path("passport.pdf")).unwrap(), b"passport bytes");
    assert!(!s.path("visa/passport.pdf").exists());
    assert_eq!(s.indexed_paths(), vec![s.path("passport.pdf")]);

    let again = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(again.already_undone, 1);
}

#[test]
fn undo_keeps_a_moved_file_that_was_edited() {
    let s = Setup::new();
    let report = move_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();
    fs::write(s.path("visa/passport.pdf"), b"edited").unwrap();
    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();

    assert_eq!(undone.kept[0].reason, UndoKeep::Changed);
    assert_eq!(fs::read(s.path("visa/passport.pdf")).unwrap(), b"edited");
    assert!(!s.path("passport.pdf").exists());
}

#[test]
fn undo_never_overwrites_a_file_now_in_the_old_place() {
    let s = Setup::new();
    let report = rename_file(&s.db, &s.roots(), &s.path("passport.pdf"), "id.pdf").unwrap();
    fs::write(s.path("passport.pdf"), b"a new file").unwrap();
    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();

    assert_eq!(undone.kept[0].reason, UndoKeep::OldPlaceTaken);
    assert_eq!(fs::read(s.path("passport.pdf")).unwrap(), b"a new file");
    assert_eq!(fs::read(s.path("id.pdf")).unwrap(), b"passport bytes");
}

#[test]
fn a_copy_is_indexed_and_undo_removes_it() {
    let s = Setup::new();
    let report = copy_files(&s.db, &s.roots(), &[s.path("passport.pdf")], &s.root).unwrap();

    assert_eq!(report.done[0].to, s.path("passport-2.pdf"));
    assert_eq!(
        fs::read(s.path("passport-2.pdf")).unwrap(),
        b"passport bytes"
    );
    assert_eq!(
        s.indexed_paths(),
        vec![s.path("passport-2.pdf"), s.path("passport.pdf")]
    );

    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(undone.undone, vec![s.path("passport-2.pdf")]);
    assert!(!s.path("passport-2.pdf").exists());
    assert!(s.path("passport.pdf").exists());
    assert_eq!(s.indexed_paths(), vec![s.path("passport.pdf")]);
}

#[test]
fn undo_keeps_a_copy_that_was_edited_or_whose_source_is_gone() {
    let s = Setup::new();
    let edited = copy_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();
    fs::write(s.path("visa/passport.pdf"), b"edited").unwrap();
    let undone = undo_action(&s.db, &s.roots(), edited.operation_id).unwrap();
    assert_eq!(undone.kept[0].reason, UndoKeep::Changed);

    let orphan = copy_files(&s.db, &s.roots(), &[s.path("passport.pdf")], &s.root).unwrap();
    fs::remove_file(s.path("passport.pdf")).unwrap();
    let undone = undo_action(&s.db, &s.roots(), orphan.operation_id).unwrap();
    assert_eq!(undone.kept[0].reason, UndoKeep::SourceGone);
    assert!(s.path("passport-2.pdf").exists());
}

#[test]
fn undo_of_a_copy_follows_its_source_when_the_user_moves_it() {
    let s = Setup::new();
    let copied = copy_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();
    move_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();
    let undone = undo_action(&s.db, &s.roots(), copied.operation_id).unwrap();

    assert_eq!(undone.undone, vec![s.path("visa/passport.pdf")]);
    assert_eq!(
        fs::read(s.path("visa/passport-2.pdf")).unwrap(),
        b"passport bytes"
    );
}

fn apply_into(s: &Setup, target: &Path) -> apply::ApplyReport {
    let plan = ApplyPlan {
        title: "UK visa application".into(),
        items: vec![PlanItem {
            source: s.path("passport.pdf"),
            name: "passport".into(),
            label: "Passport".into(),
        }],
    };
    apply::apply(&s.db, &plan, target).unwrap()
}

#[test]
fn apply_undo_keeps_a_copy_the_user_moved_it_is_theirs_now() {
    let s = Setup::new();
    let applied = apply_into(&s, &s.path("visa"));
    move_files(
        &s.db,
        &s.roots(),
        &[s.path("visa/01-passport.pdf")],
        &s.root,
    )
    .unwrap();

    let undone = apply::undo(&s.db, applied.operation_id).unwrap();
    assert_eq!(
        undone.kept,
        vec![apply::KeptFile {
            path: s.path("visa/01-passport.pdf"),
            reason: apply::KeepReason::MovedByYou,
        }]
    );
    assert_eq!(undone.removed, vec![s.path("visa/README.txt")]);
    assert_eq!(
        fs::read(s.path("01-passport.pdf")).unwrap(),
        b"passport bytes"
    );
}

#[test]
fn undoing_the_users_move_gives_the_copy_back_to_its_apply() {
    let s = Setup::new();
    let applied = apply_into(&s, &s.path("visa"));
    let moved = rename_file(
        &s.db,
        &s.roots(),
        &s.path("visa/01-passport.pdf"),
        "mine.pdf",
    )
    .unwrap();
    undo_action(&s.db, &s.roots(), moved.operation_id).unwrap();

    let undone = apply::undo(&s.db, applied.operation_id).unwrap();
    assert!(undone.kept.is_empty(), "{undone:?}");
    assert!(!s.path("visa/01-passport.pdf").exists());
    assert!(!s.path("visa/mine.pdf").exists());
}

#[test]
fn undo_leaves_a_move_alone_once_its_folder_is_no_longer_added() {
    let s = Setup::new();
    let old = s.outside.join("old.pdf");
    fs::write(&old, b"old").unwrap();
    let both = vec![s.root.clone(), s.outside.clone()];
    let moved = move_files(&s.db, &both, std::slice::from_ref(&old), &s.root).unwrap();
    assert_eq!(moved.done.len(), 1);

    // The user then takes `elsewhere/` off the list.
    let undone = undo_action(&s.db, &s.roots(), moved.operation_id).unwrap();
    assert_eq!(undone.kept[0].reason, UndoKeep::OutsideFolders);
    assert!(!old.exists());
    assert_eq!(fs::read(s.path("old.pdf")).unwrap(), b"old");

    // Added again, the move can still be undone.
    let undone = undo_action(&s.db, &both, moved.operation_id).unwrap();
    assert_eq!(undone.undone.len(), 1);
    assert!(old.exists());
}

/// Moves the added `visa/` out to `elsewhere/visa` and leaves a symlink in its place.
#[cfg(unix)]
fn swap_visa_for_a_link_outside(s: &Setup) -> PathBuf {
    let moved_out = s.outside.join("visa");
    fs::rename(s.path("visa"), &moved_out).unwrap();
    std::os::unix::fs::symlink(&moved_out, s.path("visa")).unwrap();
    moved_out
}

#[cfg(unix)]
#[test]
fn undo_never_removes_a_copy_reached_through_a_folder_link() {
    let s = Setup::new();
    let copied = copy_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();
    let moved_out = swap_visa_for_a_link_outside(&s);

    let undone = undo_action(&s.db, &s.roots(), copied.operation_id).unwrap();

    assert_eq!(undone.kept[0].reason, UndoKeep::OutsideFolders);
    assert!(moved_out.join("passport.pdf").exists());
}

#[cfg(unix)]
#[test]
fn undo_never_puts_a_file_back_through_a_folder_link() {
    let s = Setup::new();
    fs::write(s.path("visa/brp.pdf"), b"brp").unwrap();
    let moved = move_files(&s.db, &s.roots(), &[s.path("visa/brp.pdf")], &s.root).unwrap();
    assert_eq!(moved.done.len(), 1);
    let moved_out = swap_visa_for_a_link_outside(&s);

    let undone = undo_action(&s.db, &s.roots(), moved.operation_id).unwrap();

    assert_eq!(undone.kept[0].reason, UndoKeep::OutsideFolders);
    assert!(s.path("brp.pdf").exists());
    assert!(!moved_out.join("brp.pdf").exists());
}

#[test]
fn a_disk_without_a_safe_rename_gets_its_own_reason() {
    let unsupported = io::Error::from_raw_os_error(libc::ENOTSUP);
    assert!(matches!(move_fail(unsupported), MoveFail::Unsupported));
    let taken = io::Error::from(io::ErrorKind::AlreadyExists);
    assert!(matches!(move_fail(taken), MoveFail::Taken));
}

#[test]
fn the_exclusive_rename_never_replaces_a_file() {
    let s = Setup::new();
    fs::write(s.path("visa/id.pdf"), b"keep me").unwrap();
    let err = rename_exclusive(&s.path("passport.pdf"), &s.path("visa/id.pdf")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(s.path("visa/id.pdf")).unwrap(), b"keep me");
    assert!(s.path("passport.pdf").exists());
}

#[test]
fn apply_undo_still_sees_a_source_the_user_renamed() {
    let s = Setup::new();
    let applied = apply_into(&s, &s.path("visa"));
    rename_file(&s.db, &s.roots(), &s.path("passport.pdf"), "id.pdf").unwrap();

    let undone = apply::undo(&s.db, applied.operation_id).unwrap();
    assert!(undone.kept.is_empty(), "{undone:?}");
    assert!(!s.path("visa/01-passport.pdf").exists());
    assert!(s.path("id.pdf").exists());
}

#[test]
fn an_apply_and_a_user_action_cannot_be_undone_as_each_other() {
    let s = Setup::new();
    let applied = apply_into(&s, &s.path("visa"));
    let moved = move_files(
        &s.db,
        &s.roots(),
        &[s.path("passport.pdf")],
        &s.path("visa"),
    )
    .unwrap();

    assert!(matches!(
        apply::undo(&s.db, moved.operation_id),
        Err(apply::ApplyError::UnknownOperation(_))
    ));
    assert!(matches!(
        undo_action(&s.db, &s.roots(), applied.operation_id),
        Err(ActionError::UnknownOperation(_))
    ));
    assert_eq!(s.db.latest_apply().unwrap(), Some(applied.operation_id));
}

/// `letter.pdf` in `elsewhere/`, which is not an added folder.
fn outside_letter(s: &Setup) -> PathBuf {
    let letter = s.outside.join("letter.pdf");
    fs::write(&letter, b"letter bytes").unwrap();
    letter
}

#[test]
fn a_dropped_file_is_copied_in_from_anywhere_and_undo_removes_only_the_copy() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    fs::write(s.path("visa/letter.pdf"), b"another letter").unwrap();
    let report = copy_dropped_files(
        &s.db,
        &s.roots(),
        std::slice::from_ref(&letter),
        &s.path("visa"),
    )
    .unwrap();

    let copy = s.path("visa/letter-2.pdf");
    assert_eq!(report.done[0].to, copy);
    assert_eq!(fs::read(&copy).unwrap(), b"letter bytes");
    assert_eq!(
        fs::read(s.path("visa/letter.pdf")).unwrap(),
        b"another letter"
    );
    assert_eq!(fs::read(&letter).unwrap(), b"letter bytes");

    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(undone.undone, vec![copy.clone()]);
    assert!(!copy.exists());
    assert!(letter.exists());
}

#[test]
fn a_drop_takes_only_documents_and_only_into_an_added_folder() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let notes = s.outside.join("notes.txt");
    fs::write(&notes, b"notes").unwrap();
    let link = s.outside.join("link.pdf");
    std::os::unix::fs::symlink(&letter, &link).unwrap();
    let folder = s.outside.join("scans.pdf");
    fs::create_dir(&folder).unwrap();

    let gone = s.outside.join("gone.pdf");
    let files = [notes, link, folder, gone];
    let report = copy_dropped_files(&s.db, &s.roots(), &files, &s.root).unwrap();
    assert!(report.done.is_empty());
    let reasons: Vec<&SkipReason> = report.skipped.iter().map(|skip| &skip.reason).collect();
    assert_eq!(
        reasons,
        [
            &SkipReason::NotADocument,
            &SkipReason::Link,
            &SkipReason::NotAFile,
            &SkipReason::Missing
        ]
    );
    assert_eq!(names(&s.root), vec!["passport.pdf", "visa"]);

    let err = copy_dropped_files(&s.db, &s.roots(), &[letter], &s.outside).unwrap_err();
    assert!(matches!(err, ActionError::TargetOutside { .. }), "{err}");
}

#[test]
fn copy_and_paste_still_refuses_a_file_outside_the_added_folders() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let report = copy_files(&s.db, &s.roots(), &[letter], &s.root).unwrap();
    assert_eq!(report.skipped[0].reason, SkipReason::OutsideFolders);
    assert!(!s.path("letter.pdf").exists());
}

#[test]
fn a_drop_that_cannot_be_read_or_saved_says_which_and_leaves_nothing_behind() {
    use std::os::unix::fs::PermissionsExt;
    let set_mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let s = Setup::new();
    let letter = outside_letter(&s);
    let drop_into_visa = || {
        let files = std::slice::from_ref(&letter);
        let report = copy_dropped_files(&s.db, &s.roots(), files, &s.path("visa")).unwrap();
        report.skipped[0].reason.clone()
    };

    set_mode(&letter, 0o000);
    assert_eq!(drop_into_visa(), SkipReason::NoPermission);
    set_mode(&letter, 0o644);

    set_mode(&s.path("visa"), 0o555);
    assert_eq!(drop_into_visa(), SkipReason::FolderRefused);
    set_mode(&s.path("visa"), 0o755);

    assert!(names(&s.path("visa")).is_empty());
}

#[test]
fn a_full_disk_has_its_own_reason() {
    let full = |path: &str| ApplyError::Io {
        path: path.into(),
        source: io::Error::from(io::ErrorKind::StorageFull),
    };
    assert_eq!(copy_reason(full("/a.pdf")), SkipReason::DiskFull);
    assert_eq!(create_reason(full("/a.pdf")), SkipReason::DiskFull);
}

#[test]
fn a_file_dropped_on_its_own_folder_is_left_alone() {
    let s = Setup::new();
    let passport = [s.path("passport.pdf")];
    let report = copy_dropped_files(&s.db, &s.roots(), &passport, &s.root).unwrap();
    assert!(report.done.is_empty());
    assert_eq!(report.skipped[0].reason, SkipReason::AlreadyThere);
    assert_eq!(names(&s.root), vec!["passport.pdf", "visa"]);

    // Another added folder is a normal copy.
    let report = copy_dropped_files(&s.db, &s.roots(), &passport, &s.path("visa")).unwrap();
    assert_eq!(report.done[0].to, s.path("visa/passport.pdf"));
}

fn drop_into(s: &Setup, files: &[PathBuf], target: &Path) -> ActionReport {
    copy_dropped_files(&s.db, &s.roots(), files, target).unwrap()
}

/// A copy cut short in `visa/`: half the bytes are written and the app is gone.
fn cut_off_copy(s: &Setup) -> PathBuf {
    use std::io::Write;
    let mut copy = running_copy(s);
    copy.file.write_all(b"half of the by").unwrap();
    copy.path
}

fn running_copy(s: &Setup) -> Unfinished {
    let visa = s.path("visa");
    let operation =
        s.db.start_action(ActionKind::Copy, visa.to_str().unwrap())
            .unwrap();
    start_copy(&s.db, operation, "/usb/letter.pdf", &visa).unwrap()
}

#[test]
fn a_cut_off_copy_is_never_a_document_and_the_next_start_removes_only_it() {
    let mut s = Setup::new();
    let cut_off = cut_off_copy(&s);
    // Looks like ours, but no copy logged it.
    let stranger = s.path("visa/.doc-packer-notes.part");
    fs::write(&stranger, b"mine").unwrap();

    let root = s.root.clone();
    s.db.reindex(&[&root]).unwrap();
    assert_eq!(s.indexed_paths(), vec![s.path("passport.pdf")]);
    assert!(cut_off.exists());

    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(!cut_off.exists());
    assert!(s.db.unfinished_copies().unwrap().is_empty());
    assert_eq!(fs::read(&stranger).unwrap(), b"mine");
    assert_eq!(names(&s.root), vec!["passport.pdf", "visa"]);
}

#[test]
fn a_copy_still_being_written_is_not_a_leftover() {
    let s = Setup::new();
    let running = running_copy(&s);
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(running.path.exists());
    assert_eq!(s.db.unfinished_copies().unwrap(), vec![running.path]);

    // Nor is it a file undo could act on: this is the first action in the log.
    let (_, files) = s.db.action_files(1).unwrap().unwrap();
    assert!(files.is_empty(), "{files:?}");
}

#[test]
fn a_leftover_waits_until_its_folder_is_added_and_its_drive_is_back() {
    let s = Setup::new();
    let cut_off = cut_off_copy(&s);
    remove_unfinished_copies(&s.db, std::slice::from_ref(&s.outside)).unwrap();
    assert!(cut_off.exists());

    let ejected = s.outside.join("visa");
    fs::rename(s.path("visa"), &ejected).unwrap();
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    fs::rename(&ejected, s.path("visa")).unwrap();
    assert!(cut_off.exists());

    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(!cut_off.exists());
}

#[test]
fn a_leftover_swapped_for_a_link_or_reached_through_one_is_left_alone() {
    let s = Setup::new();
    let cut_off = cut_off_copy(&s);
    fs::remove_file(&cut_off).unwrap();
    std::os::unix::fs::symlink(s.path("passport.pdf"), &cut_off).unwrap();
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(fs::symlink_metadata(&cut_off).unwrap().is_symlink());

    let s = Setup::new();
    let cut_off = cut_off_copy(&s);
    let moved_out = swap_visa_for_a_link_outside(&s);
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(moved_out.join(cut_off.file_name().unwrap()).exists());
}

#[test]
fn a_finished_or_failed_copy_leaves_no_hidden_file_and_no_log_of_one() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let report = drop_into(&s, std::slice::from_ref(&letter), &s.path("visa"));
    assert_eq!(report.done.len(), 1);
    assert_eq!(names(&s.path("visa")), vec!["letter.pdf"]);
    assert!(s.db.unfinished_copies().unwrap().is_empty());

    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&letter, fs::Permissions::from_mode(0o000)).unwrap();
    let report = drop_into(&s, &[letter], &s.path("visa"));
    assert_eq!(report.skipped[0].reason, SkipReason::NoPermission);
    assert_eq!(names(&s.path("visa")), vec!["letter.pdf"]);
    assert!(s.db.unfinished_copies().unwrap().is_empty());
}

#[test]
fn a_disk_without_a_safe_rename_still_gets_the_copy_and_nothing_is_overwritten() {
    let s = Setup::new();
    fs::write(s.path("visa/letter.pdf"), b"another letter").unwrap();
    let complete = s.path("visa/.complete.part");
    fs::write(&complete, b"letter bytes").unwrap();

    let mut logged = None;
    let to = copy_to_final_name(&complete, &s.path("visa"), "letter.pdf", |copy, _| {
        logged = Some((copy.path.clone(), copy.hash.clone()));
        Ok(())
    })
    .unwrap();
    assert_eq!(to, s.path("visa/letter-2.pdf"));
    assert_eq!(fs::read(&to).unwrap(), b"letter bytes");
    let hash = blake3::hash(b"letter bytes").to_hex().to_string();
    assert_eq!(logged, Some((to, hash)));
    assert_eq!(
        fs::read(s.path("visa/letter.pdf")).unwrap(),
        b"another letter"
    );

    let refused = copy_to_final_name(&complete, &s.path("visa"), "letter.pdf", |_, _| {
        Err(DbError::InMemory)
    });
    assert!(refused.is_err());
    assert!(!s.path("visa/letter-3.pdf").exists());
}

const KILLED_COPY_DIR: &str = "DOC_PACKER_TEST_KILLED_COPY_DIR";

/// Not a test of its own: the other process of the test below, which kills it.
#[test]
#[ignore = "started by quitting_half_way_leaves_no_cut_off_document"]
fn copy_a_huge_file_until_killed() {
    let Some(dir) = std::env::var_os(KILLED_COPY_DIR).map(PathBuf::from) else {
        return;
    };
    let db = IndexDb::open(&dir.join("index.sqlite")).unwrap();
    let docs = dir.join("docs");
    let files = [dir.join("huge.pdf")];
    copy_dropped_files(&db, std::slice::from_ref(&docs), &files, &docs).unwrap();
}

#[test]
fn quitting_half_way_leaves_no_cut_off_document() {
    use std::time::{Duration, Instant};
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let docs = base.join("docs");
    fs::create_dir(&docs).unwrap();
    // Takes no room on disk, and far longer to copy than this test waits.
    let huge = File::create(base.join("huge.pdf")).unwrap();
    huge.set_len(64 << 30).unwrap();
    let db = IndexDb::open(&base.join("index.sqlite")).unwrap();

    let mut other_app = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--ignored"])
        .arg("file_actions::tests::copy_a_huge_file_until_killed")
        .env(KILLED_COPY_DIR, &base)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let copying = || {
        let mut files = fs::read_dir(&docs).unwrap();
        files.any(|file| file.unwrap().metadata().is_ok_and(|meta| meta.len() > 0))
    };
    while !copying() && started.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(5));
    }
    other_app.kill().unwrap();
    other_app.wait().unwrap();

    let left = names(&docs);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].starts_with(".doc-packer-"), "{left:?}");
    remove_unfinished_copies(&db, std::slice::from_ref(&docs)).unwrap();
    assert!(names(&docs).is_empty());
}

#[test]
fn undo_keeps_the_copy_while_the_originals_drive_is_ejected() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let report = drop_into(&s, std::slice::from_ref(&letter), &s.path("visa"));
    let copy = s.path("visa/letter.pdf");
    let original_is_now_at = |old: &str, new: &str| {
        let tx = s.db.transaction().unwrap();
        follow_move(&tx, old, new).unwrap();
        tx.commit().unwrap();
    };
    let on_a_stick = "/Volumes/doc-packer test drive that is not there/letter.pdf";

    original_is_now_at(letter.to_str().unwrap(), on_a_stick);
    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(undone.kept[0].reason, UndoKeep::SourceUnreadable);
    assert!(copy.exists());

    // The drive is back.
    original_is_now_at(on_a_stick, letter.to_str().unwrap());
    let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
    assert_eq!(undone.undone, vec![copy.clone()]);
    assert!(!copy.exists());
}

#[test]
fn undo_tells_an_original_it_may_not_read_from_one_that_is_gone() {
    use std::os::unix::fs::PermissionsExt;
    let s = Setup::new();
    let letter = outside_letter(&s);
    let report = drop_into(&s, std::slice::from_ref(&letter), &s.path("visa"));
    let keep_reason = || {
        let undone = undo_action(&s.db, &s.roots(), report.operation_id).unwrap();
        undone.kept[0].reason.clone()
    };

    fs::set_permissions(&letter, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(keep_reason(), UndoKeep::SourceUnreadable);

    fs::remove_file(&letter).unwrap();
    std::os::unix::fs::symlink(s.path("passport.pdf"), &letter).unwrap();
    assert_eq!(keep_reason(), UndoKeep::SourceGone);

    // Its whole folder is deleted: nothing to wait for, so older steps are not blocked.
    fs::remove_dir_all(&s.outside).unwrap();
    assert_eq!(keep_reason(), UndoKeep::SourceGone);
    assert!(s.path("visa/letter.pdf").exists());
}

#[test]
fn a_dropped_file_with_a_hidden_name_is_refused() {
    let s = Setup::new();
    let files = [".scan.pdf", "~$scan.pdf"].map(|name| s.outside.join(name));
    for file in &files {
        fs::write(file, b"scan").unwrap();
    }
    let report = drop_into(&s, &files, &s.path("visa"));
    let reasons: Vec<&SkipReason> = report.skipped.iter().map(|skip| &skip.reason).collect();
    assert_eq!(reasons, [&SkipReason::HiddenName, &SkipReason::HiddenName]);
    assert!(names(&s.path("visa")).is_empty());
}

#[test]
fn a_drop_onto_a_linked_folder_that_leads_outside_is_refused() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let moved_out = swap_visa_for_a_link_outside(&s);
    let err = copy_dropped_files(&s.db, &s.roots(), &[letter], &s.path("visa")).unwrap_err();
    assert!(matches!(err, ActionError::TargetOutside { .. }), "{err}");
    assert!(names(&moved_out).is_empty());
}
