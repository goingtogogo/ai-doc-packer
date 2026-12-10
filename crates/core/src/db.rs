//! The local index store (spec §7.1, §8; ADR 0005): a SQLite database that remembers every
//! indexed file, so a re-index only hashes files that are new or changed.
//!
//! The `files` table mirrors the roots of the last [`IndexDb::reindex`] call: rows for
//! files that are no longer found there are removed. A path that could not be read this
//! time keeps its row, so an unplugged drive or a locked folder does not wipe the index.
//! Such a kept row is *stale*: its `last_seen` is older than the last re-index, so callers
//! can tell it apart with [`IndexDb::current_files`] and [`IndexDb::stale_files`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use chrono::NaiveDate;

use crate::classify::Classification;
use crate::extract::Page;
use crate::index::{self, IndexedFile, ScanError};
use crate::provider::ErrorKind;
use crate::rules::Outcome;
use crate::telemetry::{Step, TraceRecord, is_uuid};
use crate::types::{DocType, DocumentFields};
use crate::verify::{ItemStatus, VerifiedItem, VerifiedPlan, Warning};

/// Schema changes, applied in order. The database's `user_version` counts how many have
/// run, so opening an older database brings it up to date. Only ever append to this list.
const MIGRATIONS: [&str; 7] = [
    // 1. mtime_ns: nanoseconds since the Unix epoch, so an unchanged file compares equal
    // exactly. indexed_at: seconds since the Unix epoch.
    "CREATE TABLE files (
        path       TEXT PRIMARY KEY NOT NULL,
        size       INTEGER NOT NULL,
        mtime_ns   INTEGER NOT NULL,
        hash       TEXT NOT NULL,
        indexed_at INTEGER NOT NULL
    );
    CREATE INDEX files_by_hash ON files (hash);",
    // 2. last_seen: the marker of the last re-index that found the file (nanoseconds since
    // the Unix epoch). reindex_runs holds the marker of the latest re-index, one row.
    // Rows from before this migration count as seen when they were last indexed, and
    // with no run recorded yet no row is stale.
    "ALTER TABLE files ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0;
    UPDATE files SET last_seen = indexed_at * 1000000000;
    CREATE TABLE reindex_runs (
        id      INTEGER PRIMARY KEY CHECK (id = 1),
        seen_at INTEGER NOT NULL
    );",
    // 3. One row per model call (spec §9; see telemetry.rs). Metadata only: no column may
    // hold document text, names, paths or filenames. call_id, request_id and parent_id
    // are random ids made by core (telemetry.rs), so they stay unique after upload;
    // parent_id names the step (or call) this call nests under. error_kind and step have no CHECK on purpose: SQLite cannot
    // change a CHECK without rebuilding the table, and new kinds will be added; the Rust
    // enums decide what is valid. created_at: seconds since the Unix epoch.
    "CREATE TABLE traces (
        id              INTEGER PRIMARY KEY,
        call_id         TEXT NOT NULL UNIQUE,
        request_id      TEXT NOT NULL,
        parent_id       TEXT,
        step            TEXT NOT NULL,
        provider        TEXT NOT NULL,
        model           TEXT NOT NULL,
        prompt_version  TEXT,
        input_tokens    INTEGER,
        output_tokens   INTEGER,
        cost_usd        REAL,
        usage_estimated INTEGER NOT NULL CHECK (usage_estimated IN (0, 1)),
        latency_ms      INTEGER NOT NULL,
        ttft_ms         INTEGER,
        status          TEXT NOT NULL,
        error_kind      TEXT NOT NULL,
        http_status     INTEGER,
        fallback_level  INTEGER NOT NULL CHECK (fallback_level BETWEEN 0 AND 3),
        app_version     TEXT NOT NULL,
        os              TEXT NOT NULL,
        created_at      INTEGER NOT NULL
    );
    CREATE INDEX traces_by_request ON traces (request_id);",
    // 4. Extracted text, one row per page, cached by file hash (spec §7.2), so a file is
    // only read or sent to the model once. Keyed by hash, not path: copies share one
    // extraction. version names the extractor and prompt that made the rows
    // (`extract::EXTRACTION_VERSION`), so a new prompt or extractor misses the cache
    // instead of reusing old text. page counts from 1; an image is page 1.
    // source is `text_layer`, `vision` or `no_text_layer` (a scanned PDF page, text NULL
    // until it is rendered and transcribed). prompt_version is set for `vision` rows only.
    // This table holds document text: it stays in the local database and never goes into
    // a trace. created_at: seconds since the Unix epoch.
    "CREATE TABLE extractions (
        hash           TEXT NOT NULL,
        version        TEXT NOT NULL,
        page           INTEGER NOT NULL CHECK (page >= 1),
        source         TEXT NOT NULL,
        text           TEXT,
        prompt_version TEXT,
        created_at     INTEGER NOT NULL,
        PRIMARY KEY (hash, version, page)
    );",
    // 5. One classification per file hash (spec §7.3), replaced when the file is
    // classified again. Holds names, dates and issuers read from the document, so like
    // `extractions` it stays in the local database and never goes into a trace. Dates are
    // ISO `YYYY-MM-DD`. fallback_level is the hop that produced the answer (0-3); model is
    // `heuristic` at level 3, where prompt_version is NULL. created_at: seconds since the
    // Unix epoch.
    "CREATE TABLE classifications (
        hash           TEXT PRIMARY KEY NOT NULL,
        doc_type       TEXT NOT NULL,
        confidence     REAL NOT NULL CHECK (confidence BETWEEN 0 AND 1),
        person_name    TEXT,
        issue_date     TEXT,
        expiry_date    TEXT,
        period_start   TEXT,
        period_end     TEXT,
        issuer         TEXT,
        evidence       TEXT,
        fallback_level INTEGER NOT NULL CHECK (fallback_level BETWEEN 0 AND 3),
        model          TEXT NOT NULL,
        prompt_version TEXT,
        created_at     INTEGER NOT NULL
    );",
    // 6. The operations log (spec §7.7, ADR 0004): one `operations` row per apply, and one
    // `operation_files` row per file that apply created (copies and the README), with the
    // hash of the bytes it wrote. Undo deletes a file only if its hash still matches.
    // dev and ino name the file itself (device and inode), so undo can tell our file from
    // one with the same bytes written at the same path later; stored as the bits of the
    // u64, since SQLite integers are signed. source_path is NULL for the README. state is `created` (still there, as far as we
    // know), `removed` (undo deleted it) or `missing` (undo found it already gone); a file
    // undo kept because it changed stays `created`, so a later undo looks at it again.
    // Paths stay in this local database only, like `files`. created_at: seconds since the
    // Unix epoch.
    "CREATE TABLE operations (
        id         INTEGER PRIMARY KEY,
        kind       TEXT NOT NULL,
        target_dir TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE operation_files (
        operation_id INTEGER NOT NULL REFERENCES operations (id),
        path         TEXT NOT NULL,
        source_path  TEXT,
        hash         TEXT NOT NULL,
        dev          INTEGER NOT NULL,
        ino          INTEGER NOT NULL,
        state        TEXT NOT NULL,
        PRIMARY KEY (operation_id, path)
    );
    CREATE INDEX operation_files_by_path ON operation_files (path);",
    // 7. Saved plans (spec §7.5, §8): one `plans` row per verified plan, and one
    // `plan_items` row per requirement of the pack, in the pack's order (position from 1).
    // as_of is the ISO date every rule was judged on. status is `ok`, `missing` or
    // `problem` (no CHECK, as for traces: the Rust enum decides). hashes is a JSON array
    // of the proposed files' BLAKE3 hashes, never paths. rationale is the model's reason,
    // NULL when the plan had no item for the requirement; it is model output, so it may
    // hold names, dates or document text. warnings is a JSON array of
    // `{check, outcome, reason, file}`, file being the place in hashes (from 1) or null
    // for a check on the whole set; reasons may hold document dates. Both stay in this
    // local database only, like `classifications`, and are never copied into a trace or
    // into eval output. created_at: seconds since the Unix epoch.
    "CREATE TABLE plans (
        id         INTEGER PRIMARY KEY,
        pack_id    TEXT NOT NULL,
        as_of      TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE plan_items (
        plan_id        INTEGER NOT NULL REFERENCES plans (id),
        position       INTEGER NOT NULL CHECK (position >= 1),
        requirement_id TEXT NOT NULL,
        status         TEXT NOT NULL,
        hashes         TEXT NOT NULL,
        rationale      TEXT,
        warnings       TEXT NOT NULL,
        PRIMARY KEY (plan_id, position)
    );",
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
    /// An extraction row holds a `source` this version does not know. Names the page
    /// only, never the hash or the text.
    #[error("extraction page {page} has an unknown source")]
    UnknownExtractionSource { page: u32 },
    /// A trace id is not a UUID made by core. Names the field only: the bad value could be
    /// a path or a name, which must never reach a log.
    #[error("trace {field} is not a UUID")]
    InvalidTraceId { field: &'static str },
    /// A classification row holds a value this version cannot read (an unknown doc type,
    /// a malformed date). Names the column only, never the value.
    #[error("stored classification has an unreadable {column}")]
    BadClassification { column: &'static str },
    /// An `operation_files` row holds a `state` this version does not know.
    #[error("operations log has an unknown file state")]
    UnknownOperationState,
    /// A saved plan item holds a value this version cannot read (an unknown status or
    /// outcome, malformed JSON or date). Names the column only, never the value.
    #[error("saved plan has an unreadable {column}")]
    BadPlan { column: &'static str },
    /// The caller's progress callback asked to stop. The run's transaction was rolled
    /// back, so the index is exactly as it was before the run.
    #[error("re-index stopped before it finished")]
    Stopped,
}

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

/// The stored traces, for the debug panel (spec §9).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredTraces {
    /// Oldest first.
    pub traces: Vec<TraceRecord>,
    /// Rows left out because they hold a `step` or `error_kind` this version does not know
    /// (written by a newer app). Counted, so the panel can say some are hidden.
    pub skipped: usize,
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
        self.reindex_with_progress(roots, |_| ReindexStep::Continue)
    }

    /// [`Self::reindex`], reporting progress to `on_progress` so a UI can show it and stop
    /// the run.
    ///
    /// `on_progress` is called for each entry the walk visits (`walking` true), once after
    /// the walk (`done` 0, so the caller learns the total) and then after each file. If it returns [`ReindexStep::Stop`], the run's
    /// transaction is rolled back and the call returns [`DbError::Stopped`]: the index is
    /// left exactly as it was. Hashing is the slow part, so stopping between files keeps
    /// the wait after a stop short.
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
        let Some(walked) = walked else {
            return Err(DbError::Stopped);
        };
        let now = SystemTime::now();
        let indexed_at = unix_seconds(now);

        let tx = self.conn.transaction()?;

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
            // Mark it seen before hashing: if hashing fails, the old row must survive.
            // Already seen means overlapping roots (`/docs` and `/docs/sub`) found it
            // twice: count and hash it once.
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

    /// Groups of two or more files with the same hash (spec §7.1: exact duplicates =
    /// same hash). Sorted by hash, paths sorted inside each group. Empty files are left
    /// out: they all share one hash but are not copies of a document. Stale rows are left
    /// out too: the latest re-index did not find them, so they may be gone or changed,
    /// and a pack decision must not rest on them.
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

impl IndexDb {
    /// Store one trace record. `status` is worked out from `error_kind` here, so the two
    /// never disagree. Storing the same `call_id` twice is an error.
    ///
    /// Every id must be a UUID: core makes them all (telemetry.rs), so anything else is a
    /// bug, and refusing it keeps a stray path or name out of a row that may be uploaded.
    pub fn insert_trace(&self, trace: &TraceRecord) -> Result<(), DbError> {
        check_trace_id("call_id", Some(trace.call_id()))?;
        check_trace_id("request_id", Some(trace.request_id()))?;
        check_trace_id("parent_id", trace.parent_id())?;
        self.conn.execute(
            "INSERT INTO traces (
                call_id, request_id, parent_id, step, provider, model, prompt_version,
                input_tokens, output_tokens, cost_usd, usage_estimated, latency_ms, ttft_ms,
                status, error_kind, http_status, fallback_level, app_version, os, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                      ?17, ?18, ?19, ?20)",
            params![
                trace.call_id,
                trace.request_id,
                trace.parent_id,
                trace.step.as_str(),
                trace.provider,
                trace.model,
                trace.prompt_version,
                trace.input_tokens,
                trace.output_tokens,
                trace.cost_usd,
                trace.usage_estimated,
                millis_to_db(trace.latency_ms),
                trace.ttft_ms.map(millis_to_db),
                trace.status(),
                trace.error_kind.as_str(),
                trace.http_status,
                trace.fallback_level,
                trace.app_version,
                trace.os,
                trace.created_at,
            ],
        )?;
        Ok(())
    }

    /// Every stored trace this version can read, oldest first.
    pub fn traces(&self) -> Result<StoredTraces, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT call_id, request_id, parent_id, step, provider, model, prompt_version,
                    input_tokens, output_tokens, cost_usd, usage_estimated, latency_ms,
                    ttft_ms, error_kind, http_status, fallback_level, app_version, os,
                    created_at
             FROM traces ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        let mut stored = StoredTraces {
            traces: Vec::new(),
            skipped: 0,
        };
        while let Some(row) = rows.next()? {
            let step_text: String = row.get(3)?;
            let kind_text: String = row.get(13)?;
            // A newer app may add kinds; one such row must not hide all the others.
            let (Some(step), Some(error_kind)) = (
                Step::from_name(&step_text),
                ErrorKind::from_name(&kind_text),
            ) else {
                stored.skipped += 1;
                continue;
            };
            let latency_ms: i64 = row.get(11)?;
            let ttft_ms: Option<i64> = row.get(12)?;
            stored.traces.push(TraceRecord {
                call_id: row.get(0)?,
                request_id: row.get(1)?,
                parent_id: row.get(2)?,
                step,
                provider: row.get(4)?,
                model: row.get(5)?,
                prompt_version: row.get(6)?,
                input_tokens: row.get(7)?,
                output_tokens: row.get(8)?,
                cost_usd: row.get(9)?,
                usage_estimated: row.get(10)?,
                latency_ms: millis_from_db(latency_ms),
                ttft_ms: ttft_ms.map(millis_from_db),
                error_kind,
                http_status: row.get(14)?,
                fallback_level: row.get(15)?,
                app_version: row.get(16)?,
                os: row.get(17)?,
                created_at: row.get(18)?,
            });
        }
        Ok(stored)
    }
}

impl IndexDb {
    /// The `files` row for `path`, stale or not, or `None` if the path is not indexed.
    /// Extraction reads only files found here (spec §11: only folders the user added).
    pub fn indexed_file(&self, path: &Path) -> Result<Option<IndexedFile>, DbError> {
        // A path that is not UTF-8 is never stored (see `reindex`), so it is not indexed.
        let Some(path_text) = path.to_str() else {
            return Ok(None);
        };
        let file = self
            .conn
            .query_row(
                "SELECT path, size, mtime_ns, hash FROM files WHERE path = ?1",
                params![path_text],
                |row| {
                    Ok(IndexedFile {
                        path: PathBuf::from(row.get::<_, String>(0)?),
                        size: size_from_db(row.get(1)?),
                        mtime: from_unix_nanos(row.get(2)?),
                        hash: row.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(file)
    }

    /// The cached pages for a file `hash` made by extractor `version`, in page order, or
    /// `None` if there are none (spec §7.2: cache by hash).
    pub fn extraction(&self, hash: &str, version: &str) -> Result<Option<Vec<Page>>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT page, source, text, prompt_version FROM extractions
             WHERE hash = ?1 AND version = ?2 ORDER BY page",
        )?;
        let mut rows = stmt.query(params![hash, version])?;
        let mut pages = Vec::new();
        while let Some(row) = rows.next()? {
            let page: u32 = row.get(0)?;
            let source: String = row.get(1)?;
            let text: Option<String> = row.get(2)?;
            let prompt_version: Option<String> = row.get(3)?;
            // A text column that is NULL where text is expected means a broken row; read
            // it as empty text rather than fail the whole file.
            let page_value = match source.as_str() {
                "text_layer" => Page::Text(text.unwrap_or_default()),
                "vision" => Page::Transcribed {
                    text: text.unwrap_or_default(),
                    prompt_version: prompt_version.unwrap_or_default(),
                },
                "no_text_layer" => Page::NoTextLayer,
                _ => return Err(DbError::UnknownExtractionSource { page }),
            };
            pages.push(page_value);
        }
        if pages.is_empty() {
            Ok(None)
        } else {
            Ok(Some(pages))
        }
    }

    /// Store every page of one file's extraction by extractor `version`, replacing any
    /// earlier rows for `hash`, whatever their version: only the newest is ever read.
    /// One transaction, so the cache never holds half a file.
    pub fn store_extraction(
        &mut self,
        hash: &str,
        version: &str,
        pages: &[Page],
    ) -> Result<(), DbError> {
        let created_at = unix_seconds(SystemTime::now());
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM extractions WHERE hash = ?1", params![hash])?;
        for (index, page) in pages.iter().enumerate() {
            let (source, text, prompt_version) = match page {
                Page::Text(text) => ("text_layer", Some(text.as_str()), None),
                Page::Transcribed {
                    text,
                    prompt_version,
                } => ("vision", Some(text.as_str()), Some(prompt_version.as_str())),
                Page::NoTextLayer => ("no_text_layer", None, None),
            };
            tx.execute(
                "INSERT INTO extractions
                    (hash, version, page, source, text, prompt_version, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    hash,
                    version,
                    index as i64 + 1,
                    source,
                    text,
                    prompt_version,
                    created_at
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

impl IndexDb {
    /// Store the classification of the file with `hash`, replacing any earlier one.
    pub fn store_classification(
        &self,
        hash: &str,
        classification: &Classification,
    ) -> Result<(), DbError> {
        let fields = &classification.fields;
        // NaiveDate writes and reads ISO `YYYY-MM-DD`.
        let date = |d: Option<NaiveDate>| d.map(|d| d.to_string());
        self.conn.execute(
            "INSERT OR REPLACE INTO classifications (
                hash, doc_type, confidence, person_name, issue_date, expiry_date,
                period_start, period_end, issuer, evidence, fallback_level, model,
                prompt_version, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                hash,
                fields.doc_type.as_str(),
                fields.confidence,
                fields.person_name,
                date(fields.issue_date),
                date(fields.expiry_date),
                date(fields.period_start),
                date(fields.period_end),
                fields.issuer,
                fields.evidence,
                classification.fallback_level,
                classification.model,
                classification.prompt_version,
                unix_seconds(SystemTime::now()),
            ],
        )?;
        Ok(())
    }

    /// The stored classification of the file with `hash`, or `None` if it has none.
    pub fn classification(&self, hash: &str) -> Result<Option<Classification>, DbError> {
        let row = self
            .conn
            .query_row(
                "SELECT doc_type, confidence, person_name, issue_date, expiry_date,
                        period_start, period_end, issuer, evidence, fallback_level, model,
                        prompt_version
                 FROM classifications WHERE hash = ?1",
                params![hash],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, f64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        [
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, Option<String>>(5)?,
                            row.get::<_, Option<String>>(6)?,
                        ],
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, u8>(9)?,
                        row.get::<_, String>(10)?,
                        row.get::<_, Option<String>>(11)?,
                    ))
                },
            )
            .optional()?;
        let Some((doc_type, confidence, person_name, dates, issuer, evidence, level, model, pv)) =
            row
        else {
            return Ok(None);
        };
        let doc_type = DocType::from_name(&doc_type)
            .ok_or(DbError::BadClassification { column: "doc_type" })?;
        let [issue_date, expiry_date, period_start, period_end] = dates;
        Ok(Some(Classification {
            fields: DocumentFields {
                doc_type,
                confidence,
                person_name,
                issue_date: date_from_db("issue_date", issue_date)?,
                expiry_date: date_from_db("expiry_date", expiry_date)?,
                period_start: date_from_db("period_start", period_start)?,
                period_end: date_from_db("period_end", period_end)?,
                issuer,
                evidence,
            },
            fallback_level: level,
            model,
            prompt_version: pv,
        }))
    }
}

/// Refuses a trace id that is not a UUID. `None` is fine (a record with no parent).
fn check_trace_id(field: &'static str, id: Option<&str>) -> Result<(), DbError> {
    match id {
        Some(id) if !is_uuid(id) => Err(DbError::InvalidTraceId { field }),
        _ => Ok(()),
    }
}

/// Where a file an apply created stands, as the operations log records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoggedFileState {
    /// Created by the apply and not yet removed by an undo.
    Created,
    /// Deleted by an undo.
    Removed,
    /// An undo found it already gone (the user deleted or moved it).
    Missing,
}

impl LoggedFileState {
    fn as_str(self) -> &'static str {
        match self {
            LoggedFileState::Created => "created",
            LoggedFileState::Removed => "removed",
            LoggedFileState::Missing => "missing",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "created" => Some(LoggedFileState::Created),
            "removed" => Some(LoggedFileState::Removed),
            "missing" => Some(LoggedFileState::Missing),
            _ => None,
        }
    }
}

/// One file an apply created, as logged in `operation_files`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedFile {
    pub path: PathBuf,
    /// The file it was copied from; `None` for the generated `README.txt`.
    pub source: Option<PathBuf>,
    /// BLAKE3 hex digest of the bytes the apply wrote.
    pub hash: String,
    /// The device and inode of the file the apply created (0 where the OS has none).
    pub dev: u64,
    pub ino: u64,
    pub state: LoggedFileState,
}

/// The operations log (spec §7.7). Only the apply module writes it; paths are passed as
/// text because the caller has already refused paths that are not UTF-8.
impl IndexDb {
    /// Start a new apply into `target_dir` and return its operation id.
    pub(crate) fn start_apply(&self, target_dir: &str) -> Result<i64, DbError> {
        self.conn.execute(
            "INSERT INTO operations (kind, target_dir, created_at) VALUES ('apply', ?1, ?2)",
            params![target_dir, unix_seconds(SystemTime::now())],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Log one file the apply has just created. Called right after each file is written,
    /// so a run that fails part-way still leaves every file it made undoable.
    pub(crate) fn log_created_file(
        &self,
        operation_id: i64,
        path: &str,
        source: Option<&str>,
        hash: &str,
        (dev, ino): (u64, u64),
    ) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO operation_files (operation_id, path, source_path, hash, dev, ino,
                                          state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                operation_id,
                path,
                source,
                hash,
                // Bit casts, read back with `as u64`: only equality matters.
                dev as i64,
                ino as i64,
                LoggedFileState::Created.as_str()
            ],
        )?;
        Ok(())
    }

    /// The files operation `operation_id` created, in the order it made them, or `None`
    /// if there is no such operation.
    pub fn operation_files(&self, operation_id: i64) -> Result<Option<Vec<LoggedFile>>, DbError> {
        let exists = self
            .conn
            .query_row(
                "SELECT 1 FROM operations WHERE id = ?1",
                params![operation_id],
                |_| Ok(()),
            )
            .optional()?;
        if exists.is_none() {
            return Ok(None);
        }

        let mut stmt = self.conn.prepare(
            "SELECT path, source_path, hash, dev, ino, state FROM operation_files
             WHERE operation_id = ?1 ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![operation_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let mut files = Vec::new();
        for row in rows {
            let (path, source, hash, dev, ino, state) = row?;
            let state = LoggedFileState::parse(&state).ok_or(DbError::UnknownOperationState)?;
            files.push(LoggedFile {
                path: PathBuf::from(path),
                source: source.map(PathBuf::from),
                hash,
                dev: dev as u64,
                ino: ino as u64,
                state,
            });
        }
        Ok(Some(files))
    }

    /// Record what an undo did with one logged file.
    pub(crate) fn set_file_state(
        &self,
        operation_id: i64,
        path: &str,
        state: LoggedFileState,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE operation_files SET state = ?3 WHERE operation_id = ?1 AND path = ?2",
            params![operation_id, path, state.as_str()],
        )?;
        Ok(())
    }

    /// True if an apply after `operation_id` also created `path` and has not had it
    /// removed: the file there now belongs to that later apply, so an undo of the earlier
    /// one must leave it alone, even if the bytes match.
    pub(crate) fn path_owned_by_later_apply(
        &self,
        operation_id: i64,
        path: &str,
    ) -> Result<bool, DbError> {
        let found = self
            .conn
            .query_row(
                "SELECT 1 FROM operation_files
                 WHERE path = ?1 AND operation_id > ?2 AND state = ?3 LIMIT 1",
                params![path, operation_id, LoggedFileState::Created.as_str()],
                |_| Ok(()),
            )
            .optional()?;
        Ok(found.is_some())
    }
}

/// Saved plans (spec §7.5): a verified plan, kept so the Plan card can be shown again
/// and applied later without asking the model again.
impl IndexDb {
    /// Store a verified plan and return its id. One transaction, so a plan is never
    /// stored without some of its items.
    pub fn save_plan(&mut self, plan: &VerifiedPlan) -> Result<i64, DbError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO plans (pack_id, as_of, created_at) VALUES (?1, ?2, ?3)",
            params![
                plan.pack_id,
                plan.as_of.to_string(),
                unix_seconds(SystemTime::now())
            ],
        )?;
        let plan_id = tx.last_insert_rowid();
        for (i, item) in plan.items.iter().enumerate() {
            let warnings: Vec<_> = item
                .warnings
                .iter()
                .map(|w| {
                    serde_json::json!({
                        "check": w.check,
                        "outcome": w.outcome.name(),
                        "reason": w.reason,
                        "file": w.file,
                    })
                })
                .collect();
            tx.execute(
                "INSERT INTO plan_items (plan_id, position, requirement_id, status, hashes,
                                         rationale, warnings)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    plan_id,
                    (i + 1) as i64,
                    item.requirement_id,
                    item.status.as_str(),
                    serde_json::json!(item.hashes).to_string(),
                    item.rationale,
                    serde_json::Value::Array(warnings).to_string(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(plan_id)
    }

    /// The saved plan with `plan_id`, items in the pack's order, or `None` if there is
    /// no such plan.
    pub fn saved_plan(&self, plan_id: i64) -> Result<Option<VerifiedPlan>, DbError> {
        let header = self
            .conn
            .query_row(
                "SELECT pack_id, as_of FROM plans WHERE id = ?1",
                params![plan_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((pack_id, as_of)) = header else {
            return Ok(None);
        };
        let as_of = as_of
            .parse::<NaiveDate>()
            .map_err(|_| DbError::BadPlan { column: "as_of" })?;

        let mut stmt = self.conn.prepare(
            "SELECT requirement_id, status, hashes, rationale, warnings FROM plan_items
             WHERE plan_id = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map(params![plan_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let (requirement_id, status, hashes, rationale, warnings) = row?;
            let status = ItemStatus::parse(&status).ok_or(DbError::BadPlan { column: "status" })?;
            let hashes: Vec<String> =
                serde_json::from_str(&hashes).map_err(|_| DbError::BadPlan { column: "hashes" })?;
            items.push(VerifiedItem {
                requirement_id,
                status,
                hashes,
                rationale,
                warnings: warnings_from_db(&warnings)?,
            });
        }
        Ok(Some(VerifiedPlan {
            pack_id,
            as_of,
            items,
        }))
    }
}

/// A stored warning, as `save_plan` writes it.
#[derive(serde::Deserialize)]
struct StoredWarning {
    check: String,
    outcome: String,
    reason: String,
    file: Option<usize>,
}

/// Reads the `warnings` JSON of a plan item back.
fn warnings_from_db(text: &str) -> Result<Vec<Warning>, DbError> {
    let stored: Vec<StoredWarning> =
        serde_json::from_str(text).map_err(|_| DbError::BadPlan { column: "warnings" })?;
    let mut warnings = Vec::new();
    for w in stored {
        let outcome = Outcome::parse(&w.outcome).ok_or(DbError::BadPlan { column: "warnings" })?;
        warnings.push(Warning {
            check: w.check,
            outcome,
            reason: w.reason,
            file: w.file,
        });
    }
    Ok(warnings)
}

/// Reads an ISO date column back; a malformed one is an error naming the column.
fn date_from_db(column: &'static str, text: Option<String>) -> Result<Option<NaiveDate>, DbError> {
    match text {
        None => Ok(None),
        Some(text) => text
            .parse::<NaiveDate>()
            .map(Some)
            .map_err(|_| DbError::BadClassification { column }),
    }
}

/// SQL for the latest re-index's marker; 0 before the first run, so no row is stale then.
const LATEST_RUN: &str = "COALESCE((SELECT seen_at FROM reindex_runs WHERE id = 1), 0)";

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

// A call never takes 292 million years, so these only clamp values that cannot occur.
fn millis_to_db(millis: u64) -> i64 {
    i64::try_from(millis).unwrap_or(i64::MAX)
}

fn millis_from_db(millis: i64) -> u64 {
    u64::try_from(millis).unwrap_or(0)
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

    fn paths(files: Vec<IndexedFile>) -> Vec<PathBuf> {
        files.into_iter().map(|f| f.path).collect()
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
        // A previous run stamped one hour ahead, like a clock that was later set back.
        // Without the guard this run would get the plain clock time, lower than the
        // stored marker, and the file it just found would look stale.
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

    #[test]
    fn migrating_a_version_1_database_keeps_rows_and_marks_none_stale() {
        let (_db_dir, db_path) = temp_db();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO files (path, size, mtime_ns, hash, indexed_at)
             VALUES ('/docs/a.pdf', 1, 0, 'h', 1700000000)",
            [],
        )
        .unwrap();
        drop(conn);

        let db = IndexDb::open(&db_path).unwrap();

        assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
        assert_eq!(
            paths(db.current_files().unwrap()),
            [PathBuf::from("/docs/a.pdf")]
        );
        assert!(db.stale_files().unwrap().is_empty());
        let last_seen: i64 = db
            .conn
            .query_row("SELECT last_seen FROM files", [], |row| row.get(0))
            .unwrap();
        assert_eq!(last_seen, 1_700_000_000_000_000_000);
    }

    #[test]
    fn migrating_a_version_2_database_keeps_files_and_adds_an_empty_traces_table() {
        let (_db_dir, db_path) = temp_db();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch(MIGRATIONS[1]).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute(
            "INSERT INTO files (path, size, mtime_ns, hash, indexed_at, last_seen)
             VALUES ('/docs/a.pdf', 1, 0, 'h', 1700000000, 1)",
            [],
        )
        .unwrap();
        drop(conn);

        let db = IndexDb::open(&db_path).unwrap();

        assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
        assert_eq!(paths(db.files().unwrap()), [PathBuf::from("/docs/a.pdf")]);
        assert!(db.traces().unwrap().traces.is_empty());
    }

    #[test]
    fn migrating_a_version_3_database_keeps_traces_and_adds_an_empty_extractions_table() {
        let (_db_dir, db_path) = temp_db();
        let conn = Connection::open(&db_path).unwrap();
        for sql in &MIGRATIONS[..3] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute(
            "INSERT INTO files (path, size, mtime_ns, hash, indexed_at, last_seen)
             VALUES ('/docs/a.pdf', 1, 0, 'h', 1700000000, 1)",
            [],
        )
        .unwrap();
        drop(conn);

        let db = IndexDb::open(&db_path).unwrap();

        assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
        assert_eq!(paths(db.files().unwrap()), [PathBuf::from("/docs/a.pdf")]);
        assert_eq!(db.extraction("h", "v1").unwrap(), None);
    }

    #[test]
    fn migrating_a_version_4_database_keeps_extractions_and_adds_classifications() {
        let (_db_dir, db_path) = temp_db();
        let conn = Connection::open(&db_path).unwrap();
        for sql in &MIGRATIONS[..4] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute(
            "INSERT INTO extractions (hash, version, page, source, text, created_at)
             VALUES ('h', 'v', 1, 'text_layer', 'kept', 0)",
            [],
        )
        .unwrap();
        drop(conn);

        let db = IndexDb::open(&db_path).unwrap();

        assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
        assert_eq!(
            db.extraction("h", "v").unwrap(),
            Some(vec![Page::Text("kept".into())])
        );
        assert_eq!(db.classification("h").unwrap(), None);
    }

    #[test]
    fn migrating_a_version_5_database_keeps_classifications_and_adds_the_operations_log() {
        let (_db_dir, db_path) = temp_db();
        let conn = Connection::open(&db_path).unwrap();
        for sql in &MIGRATIONS[..5] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 5).unwrap();
        conn.execute(
            "INSERT INTO classifications (hash, doc_type, confidence, fallback_level, model,
                                          created_at)
             VALUES ('h', 'p60', 0.5, 3, 'heuristic', 0)",
            [],
        )
        .unwrap();
        drop(conn);

        let db = IndexDb::open(&db_path).unwrap();

        assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
        assert!(db.classification("h").unwrap().is_some());
        assert_eq!(db.operation_files(1).unwrap(), None);
    }

    #[test]
    fn migrating_a_version_6_database_keeps_the_operations_log_and_adds_plans() {
        let (_db_dir, db_path) = temp_db();
        let conn = Connection::open(&db_path).unwrap();
        for sql in &MIGRATIONS[..6] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 6).unwrap();
        conn.execute(
            "INSERT INTO operations (kind, target_dir, created_at) VALUES ('apply', '/out', 0)",
            [],
        )
        .unwrap();
        drop(conn);

        let db = IndexDb::open(&db_path).unwrap();

        assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
        assert_eq!(db.operation_files(1).unwrap(), Some(Vec::new()));
        assert_eq!(db.saved_plan(1).unwrap(), None);
    }

    fn verified_plan() -> VerifiedPlan {
        VerifiedPlan {
            pack_id: "uk-visa".into(),
            as_of: NaiveDate::from_ymd_opt(2026, 4, 10).unwrap(),
            items: vec![
                VerifiedItem {
                    requirement_id: "passport".into(),
                    status: ItemStatus::Problem,
                    hashes: vec!["h1".into()],
                    rationale: Some("Valid passport.".into()),
                    warnings: vec![Warning {
                        check: "not_expired".into(),
                        outcome: Outcome::Fail,
                        reason: "expired 2026-03-01, before the as-of date 2026-04-10".into(),
                        file: Some(1),
                    }],
                },
                VerifiedItem {
                    requirement_id: "payslips".into(),
                    status: ItemStatus::Missing,
                    hashes: Vec::new(),
                    rationale: None,
                    warnings: vec![Warning {
                        check: "count".into(),
                        outcome: Outcome::Fail,
                        reason: "0 usable file(s), needs at least 3".into(),
                        file: None,
                    }],
                },
                VerifiedItem {
                    requirement_id: "p60".into(),
                    status: ItemStatus::Ok,
                    hashes: vec!["h2".into(), "h3".into()],
                    rationale: Some("Latest tax year.".into()),
                    warnings: vec![Warning {
                        check: "name_matches_owner".into(),
                        outcome: Outcome::Unknown,
                        reason: "no name found".into(),
                        file: Some(2),
                    }],
                },
            ],
        }
    }

    #[test]
    fn a_saved_plan_reads_back_as_it_was_stored() {
        let mut db = IndexDb::open_in_memory().unwrap();
        let plan = verified_plan();

        let first = db.save_plan(&plan).unwrap();
        let second = db.save_plan(&plan).unwrap();

        assert_ne!(first, second);
        assert_eq!(db.saved_plan(first).unwrap(), Some(plan.clone()));
        assert_eq!(db.saved_plan(second).unwrap(), Some(plan));
        assert_eq!(db.saved_plan(second + 1).unwrap(), None);
    }

    #[test]
    fn a_saved_plan_item_with_an_unknown_status_is_an_error_naming_the_column() {
        let mut db = IndexDb::open_in_memory().unwrap();
        let id = db.save_plan(&verified_plan()).unwrap();
        db.conn
            .execute(
                "UPDATE plan_items SET status = 'done' WHERE position = 1",
                [],
            )
            .unwrap();

        let error = db.saved_plan(id).unwrap_err();

        assert!(matches!(error, DbError::BadPlan { column: "status" }));
    }

    #[test]
    fn a_saved_plan_with_unreadable_warnings_is_an_error_naming_the_column() {
        let mut db = IndexDb::open_in_memory().unwrap();
        let id = db.save_plan(&verified_plan()).unwrap();
        db.conn
            .execute(
                "UPDATE plan_items SET warnings = '[{\"check\": \"count\", \"outcome\": \"maybe\", \"reason\": \"\", \"file\": null}]'",
                [],
            )
            .unwrap();

        let error = db.saved_plan(id).unwrap_err();

        assert!(matches!(error, DbError::BadPlan { column: "warnings" }));
    }

    #[test]
    fn the_operations_log_keeps_files_in_order_with_their_state() {
        let db = IndexDb::open_in_memory().unwrap();
        let op = db.start_apply("/out").unwrap();
        db.log_created_file(
            op,
            "/out/01-a.pdf",
            Some("/docs/a.pdf"),
            "h1",
            (1, u64::MAX),
        )
        .unwrap();
        db.log_created_file(op, "/out/README.txt", None, "h2", (1, 2))
            .unwrap();
        db.set_file_state(op, "/out/README.txt", LoggedFileState::Removed)
            .unwrap();

        let files = db.operation_files(op).unwrap().unwrap();

        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, PathBuf::from("/out/01-a.pdf"));
        assert_eq!(files[0].source, Some(PathBuf::from("/docs/a.pdf")));
        assert_eq!(files[0].state, LoggedFileState::Created);
        // A u64 above i64::MAX survives the signed column.
        assert_eq!(files[0].ino, u64::MAX);
        assert_eq!(files[1].source, None);
        assert_eq!(files[1].state, LoggedFileState::Removed);
    }

    #[test]
    fn a_path_is_owned_by_a_later_apply_only_while_that_apply_keeps_it() {
        let db = IndexDb::open_in_memory().unwrap();
        let first = db.start_apply("/out").unwrap();
        db.log_created_file(first, "/out/01-a.pdf", None, "h", (1, 2))
            .unwrap();
        assert!(
            !db.path_owned_by_later_apply(first, "/out/01-a.pdf")
                .unwrap()
        );

        let second = db.start_apply("/out").unwrap();
        db.log_created_file(second, "/out/01-a.pdf", None, "h", (1, 2))
            .unwrap();
        assert!(
            db.path_owned_by_later_apply(first, "/out/01-a.pdf")
                .unwrap()
        );
        assert!(
            !db.path_owned_by_later_apply(second, "/out/01-a.pdf")
                .unwrap()
        );

        db.set_file_state(second, "/out/01-a.pdf", LoggedFileState::Removed)
            .unwrap();
        assert!(
            !db.path_owned_by_later_apply(first, "/out/01-a.pdf")
                .unwrap()
        );
    }

    fn sample_classification(level: u8) -> Classification {
        Classification {
            fields: DocumentFields {
                doc_type: DocType::P60,
                confidence: 0.93,
                person_name: Some("Alex Example".into()),
                issue_date: NaiveDate::from_ymd_opt(2025, 5, 20),
                expiry_date: None,
                period_start: NaiveDate::from_ymd_opt(2024, 4, 6),
                period_end: NaiveDate::from_ymd_opt(2025, 4, 5),
                issuer: Some("Example Ltd".into()),
                evidence: Some("Title 'P60 End of Year Certificate'".into()),
            },
            fallback_level: level,
            model: "MiniMaxAI/MiniMax-M3.1-Flash".into(),
            prompt_version: Some("classify-v1".into()),
        }
    }

    #[test]
    fn a_classification_round_trips_and_a_new_one_replaces_it() {
        let db = IndexDb::open_in_memory().unwrap();
        let first = sample_classification(0);
        db.store_classification("h1", &first).unwrap();
        assert_eq!(db.classification("h1").unwrap(), Some(first));
        assert_eq!(db.classification("other").unwrap(), None);

        let mut second = sample_classification(2);
        second.model = "Qwen/Qwen3.8-27B".into();
        db.store_classification("h1", &second).unwrap();
        assert_eq!(db.classification("h1").unwrap(), Some(second));
    }

    #[test]
    fn the_classifications_table_refuses_a_fallback_level_over_3() {
        let db = IndexDb::open_in_memory().unwrap();
        assert!(
            db.store_classification("h1", &sample_classification(4))
                .is_err()
        );
    }

    #[test]
    fn an_unreadable_classification_names_the_column_not_the_value() {
        let db = IndexDb::open_in_memory().unwrap();
        db.store_classification("h1", &sample_classification(0))
            .unwrap();
        db.conn
            .execute(
                "UPDATE classifications SET issue_date = 'secret 20 May' WHERE hash = 'h1'",
                [],
            )
            .unwrap();
        let err = db.classification("h1").unwrap_err();
        assert!(matches!(
            err,
            DbError::BadClassification {
                column: "issue_date"
            }
        ));
        assert!(!err.to_string().contains("secret"));

        db.conn
            .execute(
                "UPDATE classifications SET doc_type = 'library_card' WHERE hash = 'h1'",
                [],
            )
            .unwrap();
        assert!(matches!(
            db.classification("h1").unwrap_err(),
            DbError::BadClassification { column: "doc_type" }
        ));
    }

    #[test]
    fn an_extraction_round_trips_in_page_order() {
        let mut db = IndexDb::open_in_memory().unwrap();
        let pages = vec![
            Page::Text("typed letter".into()),
            Page::NoTextLayer,
            Page::Transcribed {
                text: "scanned page".into(),
                prompt_version: "transcribe-v1".into(),
            },
        ];

        db.store_extraction("h1", "v1", &pages).unwrap();

        assert_eq!(db.extraction("h1", "v1").unwrap(), Some(pages));
        assert_eq!(db.extraction("other", "v1").unwrap(), None);
        // Another extractor or prompt version is a cache miss.
        assert_eq!(db.extraction("h1", "v2").unwrap(), None);
    }

    #[test]
    fn storing_an_extraction_again_replaces_every_page() {
        let mut db = IndexDb::open_in_memory().unwrap();
        db.store_extraction("h1", "v1", &[Page::NoTextLayer, Page::NoTextLayer])
            .unwrap();

        // #58 fills in rendered pages by storing the whole file again.
        let filled = vec![Page::Transcribed {
            text: "page one".into(),
            prompt_version: "transcribe-v1".into(),
        }];
        db.store_extraction("h1", "v2", &filled).unwrap();

        assert_eq!(db.extraction("h1", "v2").unwrap(), Some(filled));
        assert_eq!(db.extraction("h1", "v1").unwrap(), None);
    }

    #[test]
    fn indexed_file_finds_only_indexed_paths() {
        let dir = TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        let path = write(&docs, "a.pdf", b"x");
        let mut db = IndexDb::open_in_memory().unwrap();
        db.reindex(&[&docs]).unwrap();

        let found = db.indexed_file(&path).unwrap().unwrap();

        assert_eq!(Some(found.hash), stored_hash(&db, &path));
        assert_eq!(db.indexed_file(&docs.join("b.pdf")).unwrap(), None);
    }

    #[test]
    fn an_unknown_extraction_source_is_an_error_naming_the_page_only() {
        let db = IndexDb::open_in_memory().unwrap();
        db.conn
            .execute(
                "INSERT INTO extractions (hash, version, page, source, text, created_at)
                 VALUES ('h1', 'v1', 2, 'telepathy', 'secret text', 0)",
                [],
            )
            .unwrap();

        let err = db.extraction("h1", "v1").unwrap_err();

        assert!(matches!(err, DbError::UnknownExtractionSource { page: 2 }));
        assert!(!err.to_string().contains("secret"));
    }

    #[test]
    fn the_traces_table_refuses_a_fallback_level_over_3() {
        let db = IndexDb::open_in_memory().unwrap();
        let result = db.conn.execute(
            "INSERT INTO traces (call_id, request_id, step, provider, model, usage_estimated,
                latency_ms, status, error_kind, fallback_level, app_version, os, created_at)
             VALUES ('c', 'r', 'classify', 'mock', 'm', 0, 1, 'ok', 'ok', 4, '0.1.0', 'macos',
                0)",
            [],
        );
        assert!(result.is_err());
    }

    #[test]
    fn trace_rows_with_an_unknown_step_or_error_kind_are_skipped_and_counted() {
        let db = IndexDb::open_in_memory().unwrap();
        for (call_id, step, kind) in [
            ("c1", "classify", "ok"),
            ("c2", "classify", "from_the_future"),
            ("c3", "summarise", "ok"),
        ] {
            db.conn
                .execute(
                    "INSERT INTO traces (call_id, request_id, step, provider, model,
                        usage_estimated, latency_ms, status, error_kind, fallback_level,
                        app_version, os, created_at)
                     VALUES (?1, 'r', ?2, 'mock', 'm', 0, 1, 'ok', ?3, 0, '9.0.0', 'macos', 0)",
                    params![call_id, step, kind],
                )
                .unwrap();
        }
        let stored = db.traces().unwrap();
        assert_eq!(stored.skipped, 2);
        assert_eq!(stored.traces.len(), 1);
        assert_eq!(stored.traces[0].call_id, "c1");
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
}
