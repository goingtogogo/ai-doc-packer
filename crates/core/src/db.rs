//! The local index store (spec §7.1, §8; ADR 0005): a SQLite database that remembers every
//! indexed file, so a re-index only hashes files that are new or changed.
//!
//! The `files` table mirrors the roots of the last [`IndexDb::reindex`] call: rows for
//! files that are no longer found there are removed. A path that could not be read this
//! time keeps its row, so an unplugged drive or a locked folder does not wipe the index.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};

use crate::index::{self, IndexedFile, ScanError};

/// Schema changes, applied in order. The database's `user_version` counts how many have
/// run, so opening an older database brings it up to date. Only ever append to this list.
const MIGRATIONS: [&str; 1] = [
    // mtime_ns: nanoseconds since the Unix epoch, so an unchanged file compares equal
    // exactly. indexed_at: seconds since the Unix epoch.
    "CREATE TABLE files (
        path       TEXT PRIMARY KEY NOT NULL,
        size       INTEGER NOT NULL,
        mtime_ns   INTEGER NOT NULL,
        hash       TEXT NOT NULL,
        indexed_at INTEGER NOT NULL
    );
    CREATE INDEX files_by_hash ON files (hash);",
];

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Opened by a newer version of the app. Refuse rather than guess at its tables.
    #[error("database schema version {found} is newer than this version supports ({supported})")]
    NewerSchema { found: i64, supported: i64 },
    /// Rows are keyed by path text, so a relative root would store paths that change
    /// meaning with the working directory. Callers canonicalize roots first.
    #[error("index root must be an absolute path: {root}")]
    RelativeRoot { root: PathBuf },
}

/// What one re-index did. `errors` lists paths that could not be read; their rows are kept.
#[derive(Debug, Default)]
pub struct ReindexReport {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub errors: Vec<ScanError>,
}

/// Files that share one BLAKE3 hash: byte-for-byte copies of each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub hash: String,
    /// Sorted, at least two.
    pub paths: Vec<PathBuf>,
}

/// An open index database.
pub struct IndexDb {
    conn: Connection,
}

impl IndexDb {
    /// Open (or create) the database file at `path` and bring its schema up to date.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        Self::from_connection(Connection::open(path)?)
    }

    /// A database that lives only in memory, for tests and one-off CLI runs.
    pub fn open_in_memory() -> Result<Self, DbError> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(mut conn: Connection) -> Result<Self, DbError> {
        migrate(&mut conn)?;
        Ok(IndexDb { conn })
    }

    /// Walk `roots` and bring the `files` table in line with what is there now.
    ///
    /// A file whose size and mtime match its row is not read again. New and changed files
    /// are hashed and stored. Rows for files no longer found are removed, except under a
    /// path that failed to read (see the module docs). Everything runs in one transaction,
    /// so a failure leaves the previous index untouched.
    ///
    /// `roots` must be absolute (the CLI canonicalizes them) and must be the full list of
    /// folders the user added: rows outside them are removed, so `reindex(&[])` empties
    /// the table.
    pub fn reindex<P: AsRef<Path>>(&mut self, roots: &[P]) -> Result<ReindexReport, DbError> {
        for root in roots {
            let root = root.as_ref();
            if !root.is_absolute() {
                return Err(DbError::RelativeRoot {
                    root: root.to_path_buf(),
                });
            }
        }

        let walked = index::walk(roots);
        let mut report = ReindexReport {
            errors: walked.errors,
            ..ReindexReport::default()
        };
        let indexed_at = unix_seconds(SystemTime::now());

        let tx = self.conn.transaction()?;

        // Everything already indexed: path -> (size, mtime_ns).
        let mut known: HashMap<String, (i64, i64)> = HashMap::new();
        {
            let mut stmt = tx.prepare("SELECT path, size, mtime_ns FROM files")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?;
            for row in rows {
                let (path, stamp) = row?;
                known.insert(path, stamp);
            }
        }

        let mut seen: HashSet<String> = HashSet::new();
        for found in walked.files {
            let Some(path_text) = found.path.to_str() else {
                report.errors.push(ScanError::NotUtf8 { path: found.path });
                continue;
            };
            let path_text = path_text.to_owned();
            // Mark it seen before hashing: if hashing fails, the old row must survive.
            // Already seen means overlapping roots (`/docs` and `/docs/sub`) found it
            // twice: count and hash it once.
            if !seen.insert(path_text.clone()) {
                continue;
            }

            let is_update = match known.get(&path_text) {
                Some(&(size, mtime_ns)) => {
                    if size == size_to_db(found.size) && mtime_ns == unix_nanos(found.mtime) {
                        report.unchanged += 1;
                        continue;
                    }
                    true
                }
                None => false,
            };

            let file = match index::hash_file(&found.path) {
                Ok(file) => file,
                Err(source) => {
                    report.errors.push(ScanError::Io {
                        path: found.path,
                        source,
                    });
                    continue;
                }
            };
            tx.execute(
                "INSERT INTO files (path, size, mtime_ns, hash, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (path) DO UPDATE SET
                    size = excluded.size,
                    mtime_ns = excluded.mtime_ns,
                    hash = excluded.hash,
                    indexed_at = excluded.indexed_at",
                params![
                    path_text,
                    size_to_db(file.size),
                    unix_nanos(file.mtime),
                    file.hash,
                    indexed_at
                ],
            )?;
            if is_update {
                report.updated += 1;
            } else {
                report.added += 1;
            }
        }

        // Paths we could not read this time. Rows at or under them are kept: we cannot
        // tell "deleted" from "temporarily unreadable".
        let mut protected: Vec<&Path> = Vec::new();
        let mut unknown_failure = false;
        for error in &report.errors {
            match error {
                ScanError::Io { path, .. } => protected.push(path),
                ScanError::Walk {
                    path: Some(path), ..
                } => protected.push(path),
                // The walker failed somewhere it cannot name: keep every row this time.
                ScanError::Walk { path: None, .. } => unknown_failure = true,
                // Never stored, so nothing to protect.
                ScanError::NotUtf8 { .. } => {}
            }
        }

        if !unknown_failure {
            for path_text in known.keys() {
                if seen.contains(path_text) {
                    continue;
                }
                let path = Path::new(path_text);
                if protected.iter().any(|p| path.starts_with(p)) {
                    continue;
                }
                tx.execute("DELETE FROM files WHERE path = ?1", params![path_text])?;
                report.removed += 1;
            }
        }

        tx.commit()?;
        Ok(report)
    }

    /// Every indexed file, sorted by path.
    pub fn files(&self) -> Result<Vec<IndexedFile>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, size, mtime_ns, hash FROM files ORDER BY path")?;
        let rows = stmt.query_map([], |row| {
            Ok(IndexedFile {
                path: PathBuf::from(row.get::<_, String>(0)?),
                size: size_from_db(row.get(1)?),
                mtime: from_unix_nanos(row.get(2)?),
                hash: row.get(3)?,
            })
        })?;
        let mut files = Vec::new();
        for row in rows {
            files.push(row?);
        }
        Ok(files)
    }

    /// Groups of two or more files with the same hash (spec §7.1: exact duplicates =
    /// same hash). Sorted by hash, paths sorted inside each group. Empty files are left
    /// out: they all share one hash but are not copies of a document.
    pub fn exact_duplicates(&self) -> Result<Vec<DuplicateGroup>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT hash, path FROM files
             WHERE size > 0
               AND hash IN (SELECT hash FROM files GROUP BY hash HAVING COUNT(*) > 1)
             ORDER BY hash, path",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;

        // Rows arrive ordered by hash, so a new group starts whenever the hash changes.
        let mut groups: Vec<DuplicateGroup> = Vec::new();
        for row in rows {
            let (hash, path) = row?;
            match groups.last_mut() {
                Some(group) if group.hash == hash => group.paths.push(PathBuf::from(path)),
                _ => groups.push(DuplicateGroup {
                    hash,
                    paths: vec![PathBuf::from(path)],
                }),
            }
        }
        Ok(groups)
    }
}

/// Run every migration the database has not seen yet, in one transaction.
fn migrate(conn: &mut Connection) -> Result<(), DbError> {
    let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let supported = MIGRATIONS.len() as i64;
    if found > supported {
        return Err(DbError::NewerSchema { found, supported });
    }

    let tx = conn.transaction()?;
    for (done, sql) in MIGRATIONS.iter().enumerate().skip(found as usize) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (done + 1) as i64)?;
    }
    tx.commit()?;
    Ok(())
}

// SQLite integers are signed 64-bit. No real file is over 8 EiB, so these conversions only
// clamp values that cannot occur.
fn size_to_db(size: u64) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

fn size_from_db(size: i64) -> u64 {
    u64::try_from(size).unwrap_or(0)
}

/// Nanoseconds since the Unix epoch, negative before it. Saturates past the year 2262,
/// which no real file reaches.
fn unix_nanos(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_nanos()).unwrap_or(i64::MAX),
    }
}

fn from_unix_nanos(nanos: i64) -> SystemTime {
    let offset = Duration::from_nanos(nanos.unsigned_abs());
    if nanos >= 0 {
        UNIX_EPOCH + offset
    } else {
        UNIX_EPOCH - offset
    }
}

/// Seconds since the Unix epoch; 0 for a clock set before 1970.
fn unix_seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use tempfile::TempDir;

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
    fn open_creates_the_files_table_and_reopen_keeps_rows() {
        let dir = TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        write(&docs, "a.pdf", b"x");
        let db_path = dir.path().join("index.sqlite");

        let mut db = IndexDb::open(&db_path).unwrap();
        assert_eq!(user_version(&db), 1);
        db.reindex(&[&docs]).unwrap();
        drop(db);

        let db = IndexDb::open(&db_path).unwrap();
        assert_eq!(user_version(&db), 1);
        assert_eq!(db.files().unwrap().len(), 1);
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
                supported: 1
            })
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
        assert!(matches!(&report.errors[..], [ScanError::NotUtf8 { path }] if *path == bad));
    }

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
    fn mtime_round_trips_through_nanoseconds() {
        for time in [
            UNIX_EPOCH,
            UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789),
            UNIX_EPOCH - Duration::new(86_400, 5),
        ] {
            assert_eq!(from_unix_nanos(unix_nanos(time)), time);
        }
    }
}
