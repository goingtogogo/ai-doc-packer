//! `matches_disk` must agree with what a re-index would do.
use super::*;

/// One indexed file, `a.pdf`, in a folder of its own.
fn indexed() -> (TempDir, IndexDb) {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"x");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();
    assert!(db.matches_disk(&[dir.path()]).unwrap());
    (dir, db)
}

#[test]
fn an_added_a_changed_and_a_removed_file_are_noticed() {
    let (dir, mut db) = indexed();
    let mut check_then_index = || {
        assert!(!db.matches_disk(&[dir.path()]).unwrap());
        db.reindex(&[dir.path()]).unwrap();
        assert!(db.matches_disk(&[dir.path()]).unwrap());
    };

    let b = write(dir.path(), "b.pdf", b"y");
    check_then_index();
    fs::write(&b, b"longer").unwrap();
    check_then_index();
    fs::remove_file(&b).unwrap();
    check_then_index();
}

#[test]
fn a_renamed_folder_is_noticed() {
    let (dir, mut db) = indexed();
    write(dir.path(), "old/c.pdf", b"z");
    db.reindex(&[dir.path()]).unwrap();

    fs::rename(dir.path().join("old"), dir.path().join("new")).unwrap();

    assert!(!db.matches_disk(&[dir.path()]).unwrap());
}

#[test]
fn hidden_and_unsupported_files_are_not_a_change() {
    let (dir, db) = indexed();
    write(dir.path(), ".DS_Store", b"finder");
    write(dir.path(), ".hidden.pdf", b"hidden");
    write(dir.path(), "notes.txt", b"text");

    assert!(db.matches_disk(&[dir.path()]).unwrap());
}

#[test]
fn an_unplugged_drive_is_a_change_once_and_again_when_it_returns() {
    let dir = TempDir::new().unwrap();
    let drive = dir.path().join("drive");
    let away = dir.path().join("away");
    write(&drive, "a.pdf", b"x");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[&drive]).unwrap();

    fs::rename(&drive, &away).unwrap();
    assert!(!db.matches_disk(&[&drive]).unwrap());
    db.reindex(&[&drive]).unwrap();
    assert!(db.matches_disk(&[&drive]).unwrap());

    fs::rename(&away, &drive).unwrap();
    assert!(!db.matches_disk(&[&drive]).unwrap());
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_opened_is_not_a_change_for_ever() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, mut db) = indexed();
    let locked = write(dir.path(), "locked.pdf", b"y");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if File::open(&locked).is_ok() {
        return; // running as root: the file is still readable
    }
    db.reindex(&[dir.path()]).unwrap();

    assert!(db.matches_disk(&[dir.path()]).unwrap());
}
