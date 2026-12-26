//! The local index (spec §7.1, ADR 0005). A path that can't be read keeps its row as
//! *stale*, so an unplugged drive doesn't wipe the index.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::NaiveDate;
use rusqlite::Connection;

mod classifications;
mod extractions;
mod file_actions;
mod files;
mod migrations;
mod operations;
mod plans;
mod traces;

pub use file_actions::{ActionKind, LoggedAction};
pub(crate) use file_actions::{
    Finished, follow_move, forget_unfinished, give_back_to_apply, index_copy, log_action,
    set_undone, unindex,
};
pub use files::{DuplicateGroup, ReindexProgress, ReindexReport, ReindexStep};
use migrations::migrate;
pub(crate) use operations::Original;
pub use operations::{LoggedFile, LoggedFileState};
pub use traces::StoredTraces;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("an in-memory index cannot be opened a second time")]
    InMemory,
    /// Opened by a newer version of the app. Refuse rather than guess at its tables.
    #[error("database schema version {found} is newer than this version supports ({supported})")]
    NewerSchema { found: i64, supported: i64 },
    #[error("database migration failed: {0}")]
    Migration(#[from] rusqlite_migration::Error),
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

impl DbError {
    /// Another app or `docpack` was writing the index for longer than we wait.
    pub fn is_busy(&self) -> bool {
        matches!(self, DbError::Sqlite(err)
            if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy))
    }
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

    /// A second connection to the same database file, for work on another thread (the
    /// agent's tools). An in-memory database has no file to share, so it is refused.
    pub fn reopen(&self) -> Result<Self, DbError> {
        match self.conn.path() {
            Some(path) if !path.is_empty() => Self::open(Path::new(path)),
            _ => Err(DbError::InMemory),
        }
    }

    fn from_connection(mut conn: Connection) -> Result<Self, DbError> {
        migrate(&mut conn)?;
        Ok(IndexDb { conn })
    }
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
mod tests;
