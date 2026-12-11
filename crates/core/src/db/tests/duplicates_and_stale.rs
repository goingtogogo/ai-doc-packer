//! Exact duplicates, and rows kept stale when a path cannot be read.

use super::*;

#[test]
fn exact_duplicates_groups_files_sharing_a_hash() {
    let dir = TempDir::new().unwrap();
    let a = write(dir.path(), "a.pdf", b"same");
    let b = write(dir.path(), "copy/b.pdf", b"same");
    write(dir.path(), "c.pdf", b"unique");
    let d = write(dir.path(), "d.png", b"pair");
    let e = write(dir.path(), "e.jpg", b"pair");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();

    let groups = db.exact_duplicates().unwrap();

    let mut paths: Vec<Vec<PathBuf>> = groups.iter().map(|g| g.paths.clone()).collect();
    paths.sort();
    assert_eq!(paths, [vec![a.clone(), b], vec![d, e]]);
    // Each group carries the hash its files share.
    assert_eq!(groups.iter().find(|g| g.paths[0] == a).unwrap().hash, {
        stored_hash(&db, &a).unwrap()
    });
}

#[test]
fn a_stale_copy_is_not_a_duplicate() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let drive = dir.path().join("drive");
    write(&home, "a.pdf", b"same");
    write(&drive, "b.pdf", b"same");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[&home, &drive]).unwrap();
    assert_eq!(db.exact_duplicates().unwrap().len(), 1);

    // The drive is unplugged: its copy is kept as a stale row, but is no duplicate.
    fs::rename(&drive, dir.path().join("elsewhere")).unwrap();
    db.reindex(&[&home, &drive]).unwrap();

    assert_eq!(db.stale_files().unwrap().len(), 1);
    assert!(db.exact_duplicates().unwrap().is_empty());
}

#[test]
fn empty_files_are_not_duplicates() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "empty1.pdf", b"");
    write(dir.path(), "empty2.pdf", b"");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();

    assert_eq!(db.files().unwrap().len(), 2);
    assert!(db.exact_duplicates().unwrap().is_empty());
}

#[test]
fn no_duplicates_gives_an_empty_list() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"one");
    write(dir.path(), "b.pdf", b"two");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();

    assert!(db.exact_duplicates().unwrap().is_empty());
}

#[test]
fn rows_kept_for_a_missing_root_are_stale_and_the_rest_current() {
    let dir = TempDir::new().unwrap();
    // Named so that results, sorted by path, list a.pdf first.
    let home = dir.path().join("a-home");
    let drive = dir.path().join("b-drive");
    let a = write(&home, "a.pdf", b"x");
    let b = write(&drive, "b.pdf", b"y");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[&home, &drive]).unwrap();
    assert_eq!(paths(db.current_files().unwrap()), [a.clone(), b.clone()]);
    assert!(db.stale_files().unwrap().is_empty());

    // Unplug the drive and re-index: a.pdf is unchanged (not re-hashed) and must
    // still count as seen, so the unchanged path has to refresh last_seen too.
    fs::rename(&drive, dir.path().join("elsewhere")).unwrap();
    let report = db.reindex(&[&home, &drive]).unwrap();

    assert_eq!(report.unchanged, 1);
    assert_eq!(paths(db.current_files().unwrap()), std::slice::from_ref(&a));
    assert_eq!(paths(db.stale_files().unwrap()), std::slice::from_ref(&b));
    assert_eq!(db.files().unwrap().len(), 2);

    // Plugged back in: nothing is stale any more.
    fs::rename(dir.path().join("elsewhere"), &drive).unwrap();
    db.reindex(&[&home, &drive]).unwrap();
    assert_eq!(paths(db.current_files().unwrap()), [a, b]);
    assert!(db.stale_files().unwrap().is_empty());
}

#[test]
fn a_reindex_marker_passes_a_previous_one_from_the_future() {
    let dir = TempDir::new().unwrap();
    let path = write(dir.path(), "a.pdf", b"x");
    let mut db = IndexDb::open_in_memory().unwrap();
    // A previous run stamped an hour ahead, as after a clock set back. Without the guard the
    // file this run found would look stale.
    let future = unix_nanos(SystemTime::now() + Duration::from_secs(3600));
    db.conn
        .execute(
            "INSERT INTO reindex_runs (id, seen_at) VALUES (1, ?1)",
            params![future],
        )
        .unwrap();

    let report = db.reindex(&[dir.path()]).unwrap();

    assert!(report.seen_at > from_unix_nanos(future));
    assert_eq!(paths(db.current_files().unwrap()), [path]);
    assert!(db.stale_files().unwrap().is_empty());
}

#[test]
fn the_marker_survives_a_reopen() {
    let dir = TempDir::new().unwrap();
    let docs = dir.path().join("docs");
    let drive = dir.path().join("drive");
    write(&docs, "a.pdf", b"x");
    let b = write(&drive, "b.pdf", b"y");
    let (_db_dir, db_path) = temp_db();
    let mut db = IndexDb::open(&db_path).unwrap();
    db.reindex(&[&docs, &drive]).unwrap();
    fs::remove_dir_all(&drive).unwrap();
    db.reindex(&[&docs, &drive]).unwrap();
    drop(db);

    // Like the next app launch, before any re-index.
    let db = IndexDb::open(&db_path).unwrap();
    assert_eq!(paths(db.stale_files().unwrap()), [b]);
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_is_stale() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let path = write(dir.path(), "doc.pdf", b"old");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();

    fs::write(&path, b"new and longer").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if File::open(&path).is_ok() {
        return; // running as root: the file is still readable
    }

    db.reindex(&[dir.path()]).unwrap();

    // Its stored hash is from before the change, so it must not pass as current.
    assert_eq!(paths(db.stale_files().unwrap()), [path]);
    assert!(db.current_files().unwrap().is_empty());
}
