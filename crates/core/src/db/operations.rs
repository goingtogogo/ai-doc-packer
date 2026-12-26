//! The operations log (spec §7.7): what each apply created and what undo did.
use super::DbError;
use super::IndexDb;
use super::unix_seconds;
use rusqlite::{OptionalExtension, params};
use std::path::PathBuf;
use std::time::SystemTime;

/// Where a file an apply created stands, as the operations log records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoggedFileState {
    /// Created by the apply and not yet removed by an undo.
    Created,
    /// Deleted by an undo.
    Removed,
    /// An undo found it already gone (the user deleted or moved it).
    Missing,
    /// The user moved or renamed it in the list: it is theirs now, so undo keeps it (ADR 0009).
    Moved,
}

impl LoggedFileState {
    fn as_str(self) -> &'static str {
        match self {
            LoggedFileState::Created => "created",
            LoggedFileState::Removed => "removed",
            LoggedFileState::Missing => "missing",
            LoggedFileState::Moved => "moved",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "created" => Some(LoggedFileState::Created),
            "removed" => Some(LoggedFileState::Removed),
            "missing" => Some(LoggedFileState::Missing),
            "moved" => Some(LoggedFileState::Moved),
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

    /// The id of the newest apply that made a file, if any. One that failed or was cut short
    /// before its first file left nothing to undo.
    pub fn latest_apply(&self) -> Result<Option<i64>, DbError> {
        let id =
            self.conn
                .query_row("SELECT MAX(operation_id) FROM operation_files", [], |row| {
                    row.get(0)
                })?;
        Ok(id)
    }

    /// Log one file of the apply, in the same step as it gets its name, so undo knows it even
    /// if the run fails part-way.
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

    /// The files apply `operation_id` created, in the order it made them, or `None` if
    /// there is no such apply. A user's move or copy is not an apply, so this never undoes one.
    pub fn operation_files(&self, operation_id: i64) -> Result<Option<Vec<LoggedFile>>, DbError> {
        let exists = self
            .conn
            .query_row(
                "SELECT 1 FROM operations WHERE id = ?1 AND kind = 'apply'",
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

    /// True if a later apply also created `path` and still has it: the file is that apply's
    /// now, so undoing the earlier one must leave it alone even if the bytes match.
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
