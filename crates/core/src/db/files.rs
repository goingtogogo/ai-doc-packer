//! The `files` table: re-index, file listings and exact duplicates.
use super::DbError;
use super::IndexDb;
use super::LATEST_RUN;
use super::file_actions::leave_out_half_written;
use super::from_unix_nanos;
use super::size_from_db;
use super::size_to_db;
use super::unix_nanos;
use super::unix_seconds;
use crate::index;
use crate::index::IndexedFile;
use crate::index::ScanError;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

/// How far a re-index has got, passed to the callback of
/// [`IndexDb::reindex_with_progress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReindexProgress {
    /// True while the folders are still being listed. `total` then counts the files found
    /// so far and `done` is 0.
    pub walking: bool,
    /// Files dealt with so far (unchanged, hashed or failed to read).
    pub done: usize,
    /// Supported files the walk found under all roots.
    pub total: usize,
}

/// What the progress callback wants the re-index to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReindexStep {
    Continue,
    /// Stop now and roll back: nothing from this run is stored.
    Stop,
}

/// What one re-index did. `errors` lists paths that could not be read; their rows are kept.
#[derive(Debug)]
pub struct ReindexReport {
    /// This run's `last_seen` marker: every row the run found now carries it.
    pub seen_at: SystemTime,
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

impl IndexDb {
    /// Bring the `files` table in line with `roots`, rehashing only new or changed files.
    /// `roots` must be absolute and complete: rows outside them are removed.
    pub fn reindex<P: AsRef<Path>>(&mut self, roots: &[P]) -> Result<ReindexReport, DbError> {
        self.reindex_with_progress(roots, |_| ReindexStep::Continue)
    }

    /// [`Self::reindex`] with progress. A `Stop` rolls the whole run back, and stopping
    /// between files keeps the wait short, since hashing is the slow part.
    pub fn reindex_with_progress<P: AsRef<Path>>(
        &mut self,
        roots: &[P],
        mut on_progress: impl FnMut(ReindexProgress) -> ReindexStep,
    ) -> Result<ReindexReport, DbError> {
        for root in roots {
            let root = root.as_ref();
            if !root.is_absolute() {
                return Err(DbError::RelativeRoot {
                    root: root.to_path_buf(),
                });
            }
        }

        // Listing a large tree takes a while too, so Stop is checked during the walk as
        // well. Nothing has been written yet, so there is nothing to roll back.
        let walked = index::walk_until(roots, |found| {
            let progress = ReindexProgress {
                walking: true,
                done: 0,
                total: found,
            };
            on_progress(progress) == ReindexStep::Stop
        });
        let Some(mut walked) = walked else {
            return Err(DbError::Stopped);
        };
        let now = SystemTime::now();
        let indexed_at = unix_seconds(now);

        let tx = self.conn.transaction()?;
        leave_out_half_written(&tx, &mut walked.files)?;

        // The marker must grow with every run, or a stale row could look current: two runs
        // in the same clock tick, or a clock set back, would otherwise share a value.
        let previous_run: Option<i64> = tx
            .query_row("SELECT seen_at FROM reindex_runs WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()?;
        let seen_at = match previous_run {
            Some(previous) => unix_nanos(now).max(previous.saturating_add(1)),
            None => unix_nanos(now),
        };
        tx.execute(
            "INSERT INTO reindex_runs (id, seen_at) VALUES (1, ?1)
             ON CONFLICT (id) DO UPDATE SET seen_at = excluded.seen_at",
            params![seen_at],
        )?;

        let mut report = ReindexReport {
            seen_at: from_unix_nanos(seen_at),
            added: 0,
            updated: 0,
            unchanged: 0,
            removed: 0,
            errors: walked.errors,
        };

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

        let exported = look_at_exports(&tx, roots, &walked.files)?;

        // Dropping `tx` without commit rolls it back, so each early `return` below undoes
        // the whole run, the `reindex_runs` marker included.
        let mut progress = ReindexProgress {
            walking: false,
            done: 0,
            total: walked.files.len(),
        };
        if on_progress(progress) == ReindexStep::Stop {
            return Err(DbError::Stopped);
        }

        let mut seen: HashSet<String> = HashSet::new();
        for found in walked.files {
            // The body below has several `continue`s (unchanged, unreadable, seen twice), so
            // the previous file is reported here at the top, and the last one after the loop.
            if progress.done > 0 && on_progress(progress) == ReindexStep::Stop {
                return Err(DbError::Stopped);
            }
            progress.done += 1;
            let Some(path_text) = found.path.to_str() else {
                report.errors.push(ScanError::NotUtf8 { path: found.path });
                continue;
            };
            let path_text = path_text.to_owned();
            // Not marked seen, so a row left by an older file at this path goes.
            if exported.paths.contains_key(&path_text) {
                continue;
            }
            // Mark it seen before hashing, so the old row survives a failed hash. Overlapping roots
            // can find a file twice: hash it once.
            if !seen.insert(path_text.clone()) {
                continue;
            }

            let is_update = match known.get(&path_text) {
                Some(&(size, mtime_ns)) => {
                    if size == size_to_db(found.size) && mtime_ns == unix_nanos(found.mtime) {
                        tx.execute(
                            "UPDATE files SET last_seen = ?1 WHERE path = ?2",
                            params![seen_at, path_text],
                        )?;
                        report.unchanged += 1;
                        continue;
                    }
                    true
                }
                None => false,
            };

            let file = match index::hash_file(&found.path) {
                Ok(file) => file,
                // The old row (if any) keeps its old last_seen: what it stores was not
                // confirmed this time, so it is stale until a run can read the file.
                Err(source) => {
                    report.errors.push(ScanError::Io {
                        path: found.path,
                        source,
                    });
                    continue;
                }
            };
            if exported.hashes.contains(&file.hash) {
                seen.remove(&path_text);
                continue;
            }
            tx.execute(
                "INSERT INTO files (path, size, mtime_ns, hash, indexed_at, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (path) DO UPDATE SET
                    size = excluded.size,
                    mtime_ns = excluded.mtime_ns,
                    hash = excluded.hash,
                    indexed_at = excluded.indexed_at,
                    last_seen = excluded.last_seen",
                params![
                    path_text,
                    size_to_db(file.size),
                    unix_nanos(file.mtime),
                    file.hash,
                    indexed_at,
                    seen_at
                ],
            )?;
            if is_update {
                report.updated += 1;
            } else {
                report.added += 1;
            }
        }

        // Report the last file (the loop reports each one when the next starts).
        if progress.done > 0 && on_progress(progress) == ReindexStep::Stop {
            return Err(DbError::Stopped);
        }

        // Rows at or under a path we could not read are kept: we cannot tell "deleted" from
        // "temporarily unreadable".
        if let Some(protected) = unreadable_paths(&report.errors) {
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

    /// True if a re-index of `roots` would change nothing. Writes nothing and reads names,
    /// sizes and times only (content just to spot a moved export), so it is cheap to ask often.
    pub fn matches_disk<P: AsRef<Path>>(&self, roots: &[P]) -> Result<bool, DbError> {
        let mut walked = index::walk(roots);
        leave_out_half_written(&self.conn, &mut walked.files)?;
        let exported = exported_pdfs(&self.conn)?;
        let has_news = |file: &index::FoundFile| {
            let stamp = file.path.to_str().and_then(|path| exported.paths.get(path));
            stamp.is_some_and(|stamp| *stamp != Some(stamp_of(file)))
                && index::open_no_follow(&file.path).is_ok()
        };
        if walked.files.iter().any(has_news) || !gone_exports(&exported, roots).is_empty() {
            return Ok(false);
        }
        let mut on_disk: HashMap<PathBuf, (u64, i64)> = walked
            .files
            .into_iter()
            // Never stored: see `ScanError::NotUtf8` and `exported_pdfs`.
            .filter(|file| {
                let path = file.path.to_str();
                path.is_some_and(|path| !exported.paths.contains_key(path))
            })
            .map(|file| (file.path, (file.size, unix_nanos(file.mtime))))
            .collect();
        for file in self.current_files()? {
            if on_disk.remove(&file.path) != Some((file.size, unix_nanos(file.mtime))) {
                return Ok(false);
            }
        }
        // What is left is new, or a re-index won't store it: it can't be opened, or it is an
        // export that was moved.
        for path in on_disk.keys() {
            let is_export = !exported.hashes.is_empty()
                && index::hash_file(path).is_ok_and(|file| exported.hashes.contains(&file.hash));
            if !is_export && index::open_no_follow(path).is_ok() {
                return Ok(false);
            }
        }
        let Some(protected) = unreadable_paths(&walked.errors) else {
            return Ok(true);
        };
        // A stale row stays only while its file or folder can't be read.
        let all_kept = self.stale_files()?.iter().all(|file| {
            on_disk.contains_key(&file.path) || protected.iter().any(|p| file.path.starts_with(p))
        });
        Ok(all_kept)
    }

    /// Every indexed file, sorted by path, stale rows included.
    pub fn files(&self) -> Result<Vec<IndexedFile>, DbError> {
        self.select_files("")
    }

    /// Files the latest re-index found, sorted by path: [`Self::files`] without stale rows.
    pub fn current_files(&self) -> Result<Vec<IndexedFile>, DbError> {
        self.select_files(&format!("WHERE last_seen >= {LATEST_RUN}"))
    }

    /// Rows the latest re-index kept but did not find (an unplugged drive, a locked folder
    /// or a file it could not read), sorted by path. Their data may be out of date.
    pub fn stale_files(&self) -> Result<Vec<IndexedFile>, DbError> {
        self.select_files(&format!("WHERE last_seen < {LATEST_RUN}"))
    }

    /// The `files` rows matching `filter` (a fixed SQL `WHERE` clause or ""), by path.
    fn select_files(&self, filter: &str) -> Result<Vec<IndexedFile>, DbError> {
        let sql = format!("SELECT path, size, mtime_ns, hash FROM files {filter} ORDER BY path");
        let mut stmt = self.conn.prepare(&sql)?;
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

    /// Groups of files sharing a hash. Empty files (one hash, not copies) and stale rows
    /// (maybe gone or changed) are left out.
    pub fn exact_duplicates(&self) -> Result<Vec<DuplicateGroup>, DbError> {
        let sql = format!(
            "SELECT hash, path FROM files
             WHERE size > 0
               AND last_seen >= {LATEST_RUN}
               AND hash IN (SELECT hash FROM files
                            WHERE last_seen >= {LATEST_RUN}
                            GROUP BY hash HAVING COUNT(*) > 1)
             ORDER BY hash, path"
        );
        let mut stmt = self.conn.prepare(&sql)?;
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

/// PDFs made by `apply::export`. They hold whole packs: indexed, one would be sent to the
/// model and offered as a document.
struct ExportedPdfs {
    /// Finds one that was moved in Finder, or left whole but not logged by a quit.
    hashes: HashSet<String>,
    /// Finds one that was signed in Preview, so its hash changed. With the size and time the
    /// last index run saw there.
    paths: HashMap<String, Option<(i64, i64)>>,
}

fn stamp_of(file: &index::FoundFile) -> (i64, i64) {
    (size_to_db(file.size), unix_nanos(file.mtime))
}

/// Remembers what became of the exported PDFs. A changed one is still a whole pack, also after
/// the user renames it. Where one is gone, the user may save a document of their own.
fn look_at_exports<P: AsRef<Path>>(
    conn: &Connection,
    roots: &[P],
    found: &[index::FoundFile],
) -> Result<ExportedPdfs, DbError> {
    let mut exported = exported_pdfs(conn)?;
    let here = "gone = 0 AND operation_id IN
         (SELECT operation_id FROM operation_files WHERE path = ?1 AND state = 'created')";
    for path in gone_exports(&exported, roots) {
        let sql = format!("UPDATE exports SET gone = 1 WHERE {here}");
        conn.execute(&sql, params![path])?;
        exported.paths.remove(&path);
    }
    for file in found {
        let Some(path) = file.path.to_str() else {
            continue;
        };
        let (size, mtime_ns) = stamp_of(file);
        match exported.paths.get(path) {
            Some(stamp) if *stamp != Some((size, mtime_ns)) => {}
            _ => continue,
        }
        // One that can't be read now is looked at again in the next run.
        let Ok(now) = index::hash_file(&file.path) else {
            continue;
        };
        conn.execute(
            "INSERT OR IGNORE INTO export_hashes (hash) VALUES (?1)",
            params![now.hash],
        )?;
        let sql = format!("UPDATE exports SET size = ?2, mtime_ns = ?3 WHERE {here}");
        conn.execute(&sql, params![path, size, mtime_ns])?;
        exported.hashes.insert(now.hash);
    }
    Ok(exported)
}

/// The paths in `roots` where there is no exported PDF any more. On a drive that is not plugged
/// in, the folder is missing too.
fn gone_exports<P: AsRef<Path>>(exported: &ExportedPdfs, roots: &[P]) -> Vec<String> {
    let is_gone = |path: &&String| {
        let path = Path::new(path);
        roots.iter().any(|root| path.starts_with(root))
            && path.parent().is_some_and(Path::is_dir)
            && matches!(path.symlink_metadata(), Err(err) if err.kind() == ErrorKind::NotFound)
    };
    exported.paths.keys().filter(is_gone).cloned().collect()
}

fn exported_pdfs(conn: &Connection) -> Result<ExportedPdfs, DbError> {
    let mut exported = ExportedPdfs {
        hashes: HashSet::new(),
        paths: HashMap::new(),
    };
    let mut stmt =
        conn.prepare("SELECT pdf_hash FROM exports UNION SELECT hash FROM export_hashes")?;
    for hash in stmt.query_map([], |row| row.get(0))? {
        exported.hashes.insert(hash?);
    }
    let mut stmt = conn.prepare(
        "SELECT path, exports.size, mtime_ns FROM operation_files JOIN exports USING (operation_id)
         WHERE state = 'created' AND gone = 0",
    )?;
    let rows = stmt.query_map([], |row| {
        let size: Option<i64> = row.get(1)?;
        Ok((row.get(0)?, size.zip(row.get(2)?)))
    })?;
    for row in rows {
        let (path, stamp) = row?;
        exported.paths.insert(path, stamp);
    }
    Ok(exported)
}

/// The paths a scan could not read; `None` if it failed somewhere it cannot name, so any
/// indexed file may still exist.
fn unreadable_paths(errors: &[ScanError]) -> Option<Vec<&Path>> {
    let mut paths: Vec<&Path> = Vec::new();
    for error in errors {
        match error {
            ScanError::Io { path, .. } => paths.push(path),
            ScanError::Walk { path, .. } => paths.push(path.as_deref()?),
            // Never stored, so nothing to protect.
            ScanError::NotUtf8 { .. } => {}
        }
    }
    Some(paths)
}
