use super::migrations::MIGRATIONS;
use super::*;
use crate::classify::Classification;
use crate::extract::Page;
use crate::index::IndexedFile;
use crate::rules::Outcome;
use crate::types::{DocType, DocumentFields};
use crate::verify::{ItemStatus, VerifiedItem, VerifiedPlan, Warning};
use rusqlite::params;
use std::fs::{self, File};
use tempfile::TempDir;

mod duplicates_and_stale;
mod matches_disk;
mod migrations;
mod records;

fn write(root: &Path, rel: &str, content: &[u8]) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    path
}

fn stored_hash(db: &IndexDb, path: &Path) -> Option<String> {
    db.files()
        .unwrap()
        .into_iter()
        .find(|f| f.path == path)
        .map(|f| f.hash)
}

/// A database file in its own temp folder, apart from the scanned documents.
/// Keep the returned TempDir alive for as long as the database is used.
fn paths(files: Vec<IndexedFile>) -> Vec<PathBuf> {
    files.into_iter().map(|f| f.path).collect()
}

fn temp_db() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("index.sqlite");
    (dir, path)
}

fn user_version(db: &IndexDb) -> i64 {
    db.conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn reopen_shares_the_file_and_refuses_memory() {
    let dir = tempfile::tempdir().unwrap();
    let db = IndexDb::open(&dir.path().join("index.db")).unwrap();
    assert_eq!(db.latest_apply().unwrap(), None);
    let second = db.reopen().unwrap();
    let first = second.start_apply("/out/a").unwrap();
    let newest = second.start_apply("/out/b").unwrap();
    assert!(newest > first);
    let log = |operation, path| second.log_created_file(operation, path, None, "h", (1, 2));
    log(first, "/out/a/README.txt").unwrap();
    // The newest failed on its first file, so there is nothing of it to undo.
    assert_eq!(db.latest_apply().unwrap(), Some(first));
    log(newest, "/out/b/README.txt").unwrap();
    assert_eq!(db.latest_apply().unwrap(), Some(newest));
    let memory = IndexDb::open_in_memory().unwrap();
    assert!(matches!(memory.reopen(), Err(DbError::InMemory)));
}

#[test]
fn open_creates_the_files_table_and_reopen_keeps_rows() {
    let dir = TempDir::new().unwrap();
    let docs = dir.path().join("docs");
    write(&docs, "a.pdf", b"x");
    let db_path = dir.path().join("index.sqlite");

    let mut db = IndexDb::open(&db_path).unwrap();
    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    db.reindex(&[&docs]).unwrap();
    drop(db);

    let db = IndexDb::open(&db_path).unwrap();
    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert_eq!(db.files().unwrap().len(), 1);
}

#[test]
fn progress_reports_the_total_then_each_file() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"a");
    write(dir.path(), "b.pdf", b"b");
    write(dir.path(), "c.png", b"c");
    let mut db = IndexDb::open_in_memory().unwrap();

    let mut seen = Vec::new();
    let report = db
        .reindex_with_progress(&[dir.path()], |p| {
            if !p.walking {
                seen.push((p.done, p.total));
            }
            ReindexStep::Continue
        })
        .unwrap();

    assert_eq!(seen, vec![(0, 3), (1, 3), (2, 3), (3, 3)]);
    assert_eq!(report.added, 3);
    assert_eq!(db.files().unwrap().len(), 3);
}

#[test]
fn progress_on_an_empty_root_reports_zero_once() {
    let dir = TempDir::new().unwrap();
    let mut db = IndexDb::open_in_memory().unwrap();

    let mut seen = Vec::new();
    db.reindex_with_progress(&[dir.path()], |p| {
        if !p.walking {
            seen.push((p.done, p.total));
        }
        ReindexStep::Continue
    })
    .unwrap();

    assert_eq!(seen, vec![(0, 0)]);
}

#[test]
fn stop_rolls_back_the_whole_run() {
    let dir = TempDir::new().unwrap();
    let old = write(dir.path(), "old.pdf", b"old");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();
    let before = db.files().unwrap();

    // A second run that would add two files, change one and remove one.
    fs::write(&old, b"changed").unwrap();
    write(dir.path(), "new1.pdf", b"1");
    write(dir.path(), "new2.pdf", b"2");
    let other = TempDir::new().unwrap();

    let result = db.reindex_with_progress(&[dir.path(), other.path()], |p| {
        // Stop after the first file was stored inside the transaction.
        if p.done == 1 {
            ReindexStep::Stop
        } else {
            ReindexStep::Continue
        }
    });

    assert!(matches!(result, Err(DbError::Stopped)));
    assert_eq!(db.files().unwrap(), before);
    assert!(db.stale_files().unwrap().is_empty());
}

#[test]
fn the_walk_reports_files_found_so_far() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"a");
    write(dir.path(), "b.pdf", b"b");
    let mut db = IndexDb::open_in_memory().unwrap();

    let mut found = Vec::new();
    db.reindex_with_progress(&[dir.path()], |p| {
        if p.walking {
            assert_eq!(p.done, 0);
            found.push(p.total);
        }
        ReindexStep::Continue
    })
    .unwrap();

    // Never goes down, and reaches 1 before the walk sees the second file.
    assert!(found.windows(2).all(|w| w[0] <= w[1]));
    assert!(found.contains(&1));
}

#[test]
fn stop_during_the_walk_leaves_the_index_untouched() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"a");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();
    let before = db.files().unwrap();
    write(dir.path(), "b.pdf", b"b");

    let mut hashing_started = false;
    let result = db.reindex_with_progress(&[dir.path()], |p| {
        if p.walking {
            ReindexStep::Stop
        } else {
            hashing_started = true;
            ReindexStep::Continue
        }
    });

    assert!(matches!(result, Err(DbError::Stopped)));
    assert!(!hashing_started);
    assert_eq!(db.files().unwrap(), before);
}

#[test]
fn stop_before_any_file_leaves_the_index_untouched() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"a");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();
    let before = db.files().unwrap();

    // Stopping a run over no roots would otherwise empty the table.
    let empty: [&Path; 0] = [];
    let result = db.reindex_with_progress(&empty, |_| ReindexStep::Stop);

    assert!(matches!(result, Err(DbError::Stopped)));
    assert_eq!(db.files().unwrap(), before);
}

#[test]
fn plain_reindex_matches_reindex_with_progress() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"a");
    write(dir.path(), "sub/b.jpg", b"b");

    let mut plain = IndexDb::open_in_memory().unwrap();
    let plain_report = plain.reindex(&[dir.path()]).unwrap();
    let mut with_progress = IndexDb::open_in_memory().unwrap();
    let progress_report = with_progress
        .reindex_with_progress(&[dir.path()], |_| ReindexStep::Continue)
        .unwrap();

    assert_eq!(plain.files().unwrap(), with_progress.files().unwrap());
    assert_eq!(plain_report.added, progress_report.added);
    assert_eq!(plain_report.added, 2);
}

#[test]
fn refuses_a_database_from_a_newer_version() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("index.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    drop(conn);

    let result = IndexDb::open(&db_path);

    assert!(matches!(
        result,
        Err(DbError::NewerSchema {
            found: 99,
            supported
        }) if supported == MIGRATIONS.len() as i64
    ));
}

#[test]
fn new_files_are_added_with_size_mtime_and_hash() {
    let dir = TempDir::new().unwrap();
    let path = write(dir.path(), "doc.pdf", b"hello");
    let (_db_dir, db_path) = temp_db();
    let mut db = IndexDb::open(&db_path).unwrap();

    let report = db.reindex(&[dir.path()]).unwrap();

    assert_eq!(report.added, 1);
    assert_eq!(
        (report.updated, report.unchanged, report.removed),
        (0, 0, 0)
    );
    let files = db.files().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, path);
    assert_eq!(files[0].size, 5);
    assert_eq!(
        files[0].mtime,
        fs::metadata(&path).unwrap().modified().unwrap()
    );
    assert_eq!(
        files[0].hash,
        "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f"
    );
}

#[test]
fn unchanged_size_and_mtime_skip_the_rehash() {
    let dir = TempDir::new().unwrap();
    let path = write(dir.path(), "doc.pdf", b"aaaa");
    let (_db_dir, db_path) = temp_db();
    let mut db = IndexDb::open(&db_path).unwrap();
    db.reindex(&[dir.path()]).unwrap();
    let old_hash = stored_hash(&db, &path).unwrap();
    let old_mtime = fs::metadata(&path).unwrap().modified().unwrap();

    // Same length, different bytes, old mtime put back: only a re-hash could notice.
    fs::write(&path, b"bbbb").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();

    // A fresh connection, like the next app launch: the old size and mtime must have
    // been persisted for the skip to happen.
    drop(db);
    let mut db = IndexDb::open(&db_path).unwrap();
    let report = db.reindex(&[dir.path()]).unwrap();

    assert_eq!(report.unchanged, 1);
    assert_eq!((report.added, report.updated, report.removed), (0, 0, 0));
    assert_eq!(stored_hash(&db, &path).unwrap(), old_hash);
}

#[test]
fn changed_files_are_rehashed_and_updated() {
    let dir = TempDir::new().unwrap();
    let path = write(dir.path(), "doc.pdf", b"short");
    let (_db_dir, db_path) = temp_db();
    let mut db = IndexDb::open(&db_path).unwrap();
    db.reindex(&[dir.path()]).unwrap();
    let old_hash = stored_hash(&db, &path).unwrap();

    // A different size is a change even if the mtime tick has not moved.
    fs::write(&path, b"much longer content").unwrap();
    let report = db.reindex(&[dir.path()]).unwrap();

    assert_eq!(report.updated, 1);
    assert_eq!((report.added, report.unchanged, report.removed), (0, 0, 0));
    let files = db.files().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].size, 19);
    assert_ne!(files[0].hash, old_hash);
}

#[test]
fn same_size_with_a_new_mtime_is_rehashed() {
    let dir = TempDir::new().unwrap();
    let path = write(dir.path(), "doc.pdf", b"aaaa");
    let (_db_dir, db_path) = temp_db();
    let mut db = IndexDb::open(&db_path).unwrap();
    db.reindex(&[dir.path()]).unwrap();
    let old_hash = stored_hash(&db, &path).unwrap();
    let old_mtime = fs::metadata(&path).unwrap().modified().unwrap();

    // Same length, new bytes, mtime one second later: the mtime alone must trigger it.
    fs::write(&path, b"bbbb").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old_mtime + Duration::from_secs(1))
        .unwrap();
    let report = db.reindex(&[dir.path()]).unwrap();

    assert_eq!(report.updated, 1);
    assert_eq!((report.added, report.unchanged, report.removed), (0, 0, 0));
    assert_ne!(stored_hash(&db, &path).unwrap(), old_hash);
}

#[test]
fn overlapping_roots_index_each_file_once() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "top.pdf", b"x");
    write(dir.path(), "sub/inner.pdf", b"y");
    let sub = dir.path().join("sub");
    let mut db = IndexDb::open_in_memory().unwrap();

    let report = db.reindex(&[dir.path(), &sub]).unwrap();

    assert_eq!(report.added, 2);
    assert_eq!(db.files().unwrap().len(), 2);

    let again = db.reindex(&[dir.path(), &sub]).unwrap();
    assert_eq!((again.unchanged, again.added, again.updated), (2, 0, 0));
}

#[test]
fn relative_roots_are_refused() {
    let mut db = IndexDb::open_in_memory().unwrap();

    let result = db.reindex(&[Path::new("docs")]);

    assert!(matches!(result, Err(DbError::RelativeRoot { root }) if root == Path::new("docs")));
}

#[test]
fn reindex_with_no_roots_empties_the_table() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"x");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();

    let report = db.reindex::<&Path>(&[]).unwrap();

    assert_eq!(report.removed, 1);
    assert!(db.files().unwrap().is_empty());
}

#[test]
fn deleted_files_lose_their_row() {
    let dir = TempDir::new().unwrap();
    let keep = write(dir.path(), "keep.pdf", b"x");
    let gone = write(dir.path(), "sub/gone.pdf", b"y");
    let (_db_dir, db_path) = temp_db();
    let mut db = IndexDb::open(&db_path).unwrap();
    db.reindex(&[dir.path()]).unwrap();

    fs::remove_file(&gone).unwrap();
    let report = db.reindex(&[dir.path()]).unwrap();

    assert_eq!(report.removed, 1);
    assert_eq!(report.unchanged, 1);
    let paths: Vec<PathBuf> = db.files().unwrap().into_iter().map(|f| f.path).collect();
    assert_eq!(paths, [keep]);
}

#[test]
fn rows_outside_the_current_roots_are_removed() {
    let dir = TempDir::new().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    write(&first, "a.pdf", b"x");
    let b = write(&second, "b.pdf", b"y");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[&first, &second]).unwrap();

    let report = db.reindex(&[&second]).unwrap();

    assert_eq!(report.removed, 1);
    let paths: Vec<PathBuf> = db.files().unwrap().into_iter().map(|f| f.path).collect();
    assert_eq!(paths, [b]);
}

#[test]
fn a_missing_root_keeps_its_rows() {
    let dir = TempDir::new().unwrap();
    let drive = dir.path().join("drive");
    write(&drive, "a.pdf", b"x");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[&drive]).unwrap();

    // Like an external drive that is not plugged in this time.
    fs::rename(&drive, dir.path().join("elsewhere")).unwrap();
    let report = db.reindex(&[&drive]).unwrap();

    assert_eq!(report.removed, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(db.files().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn an_unreadable_folder_keeps_its_rows() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.pdf", b"x");
    let locked = dir.path().join("locked");
    write(&locked, "inside.pdf", b"y");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let listable = fs::read_dir(&locked).is_ok();
    let report = db.reindex(&[dir.path()]);
    // Restore first so TempDir can clean up, whatever happens below.
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    // Root ignores permissions (some CI containers): nothing to test there.
    if listable {
        return;
    }

    let report = report.unwrap();
    assert_eq!(report.removed, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(db.files().unwrap().len(), 2);
}

#[cfg(unix)]
#[test]
fn a_changed_file_that_cannot_be_read_keeps_its_old_row() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let path = write(dir.path(), "doc.pdf", b"old");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[dir.path()]).unwrap();
    let old_hash = stored_hash(&db, &path).unwrap();

    fs::write(&path, b"new and longer").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if File::open(&path).is_ok() {
        return; // running as root: the file is still readable
    }

    let report = db.reindex(&[dir.path()]).unwrap();

    assert_eq!(report.errors.len(), 1);
    assert_eq!((report.updated, report.removed), (0, 0));
    assert_eq!(stored_hash(&db, &path).unwrap(), old_hash);
}

#[cfg(target_os = "linux")]
#[test]
fn a_non_utf8_path_is_reported_not_stored() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = TempDir::new().unwrap();
    write(dir.path(), "ok.pdf", b"x");
    let bad = dir.path().join(OsStr::from_bytes(b"bad\xff.pdf"));
    if fs::write(&bad, b"y").is_err() {
        return; // this filesystem refuses non-UTF-8 names
    }
    let mut db = IndexDb::open_in_memory().unwrap();

    let report = db.reindex(&[dir.path()]).unwrap();

    assert_eq!(report.added, 1);
    assert!(
        matches!(&report.errors[..], [crate::index::ScanError::NotUtf8 { path }] if *path == bad)
    );
}

#[test]
fn rows_inside_a_package_folder_are_removed_on_reindex() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "keep.pdf", b"x");
    write(dir.path(), "Old.photoslibrary/a.jpg", b"y");
    let inside = dir.path().join("Old.photoslibrary/a.jpg");
    let mut db = IndexDb::open_in_memory().unwrap();
    // A row an older version indexed before package folders were skipped.
    db.conn
        .execute(
            "INSERT INTO files (path, size, mtime_ns, hash, indexed_at, last_seen)
                 VALUES (?1, 1, 0, 'h', 0, 0)",
            params![inside.to_str().unwrap()],
        )
        .unwrap();

    let report = db.reindex(&[dir.path()]).unwrap();

    assert_eq!((report.added, report.removed), (1, 1));
    assert_eq!(paths(db.files().unwrap()), [dir.path().join("keep.pdf")]);
}

#[test]
fn mtime_round_trips_through_nanoseconds() {
    for time in [
        UNIX_EPOCH,
        UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789),
        UNIX_EPOCH - Duration::new(86_400, 5),
    ] {
        assert_eq!(from_unix_nanos(unix_nanos(time)), time);
    }
}
