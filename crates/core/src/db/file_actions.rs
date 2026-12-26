//! The log of the user's own moves, renames and copies in the file list (ADR 0009). Each
//! one is an `operations` row; its files are rows of `file_actions`.
use super::DbError;
use super::IndexDb;
use super::{LATEST_RUN, size_to_db, unix_nanos, unix_seconds};
use crate::apply::meta_id;
use crate::index::{FoundFile, IndexedFile};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::PathBuf;
use std::time::SystemTime;

/// What the user did, as stored in `operations.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Move,
    Rename,
    Copy,
    /// A filled form saved as a new file (ADR 0010).
    Fill,
}

impl ActionKind {
    fn as_str(self) -> &'static str {
        match self {
            ActionKind::Move => "move",
            ActionKind::Rename => "rename",
            ActionKind::Copy => "copy",
            ActionKind::Fill => "fill",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "move" => Some(ActionKind::Move),
            "rename" => Some(ActionKind::Rename),
            "copy" => Some(ActionKind::Copy),
            "fill" => Some(ActionKind::Fill),
            _ => None,
        }
    }
}

/// One file of an action, as logged. For a move or rename `from` is where it was; for a
/// copy it is the file copied, and for a filled copy the empty form; both stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedAction {
    pub from: PathBuf,
    pub to: PathBuf,
    /// BLAKE3 hex digest of the file at `to` when the action was done.
    pub hash: String,
    pub dev: u64,
    pub ino: u64,
    /// False once an undo has put it back (move) or removed it (copy). Undo never touches a
    /// filled copy.
    pub done: bool,
}

impl IndexDb {
    /// Start a new action into `target_dir` and return its operation id.
    pub(crate) fn start_action(&self, kind: ActionKind, target_dir: &str) -> Result<i64, DbError> {
        self.conn.execute(
            "INSERT INTO operations (kind, target_dir, created_at) VALUES (?1, ?2, ?3)",
            params![kind.as_str(), target_dir, unix_seconds(SystemTime::now())],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// A transaction the caller commits once the file on disk is where the log says.
    pub(crate) fn transaction(&self) -> Result<Transaction<'_>, DbError> {
        Ok(self.conn.unchecked_transaction()?)
    }

    /// The kind and files of action `operation_id`, or `None` if it is not a move, rename
    /// or copy (an apply, or no such operation).
    pub fn action_files(
        &self,
        operation_id: i64,
    ) -> Result<Option<(ActionKind, Vec<LoggedAction>)>, DbError> {
        let kind: Option<String> = self
            .conn
            .query_row(
                "SELECT kind FROM operations WHERE id = ?1",
                params![operation_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(kind) = kind.as_deref().and_then(ActionKind::parse) else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare(
            "SELECT from_path, to_path, hash, dev, ino, state FROM file_actions
             WHERE operation_id = ?1 AND state IN ('done', 'undone') ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![operation_id], |row| {
            Ok(LoggedAction {
                from: PathBuf::from(row.get::<_, String>(0)?),
                to: PathBuf::from(row.get::<_, String>(1)?),
                hash: row.get(2)?,
                dev: row.get::<_, i64>(3)? as u64,
                ino: row.get::<_, i64>(4)? as u64,
                done: row.get::<_, String>(5)? == "done",
            })
        })?;
        let mut files = Vec::new();
        for row in rows {
            files.push(row?);
        }
        Ok(Some((kind, files)))
    }

    /// Note the hidden file a copy is about to be written to, before it exists, so whatever
    /// a quit leaves there is known to be ours. `form` is the finished file if it is a filled
    /// form. Its size goes into `dev`, as a file that is not there yet is on no disk.
    pub(crate) fn log_unfinished(
        &self,
        operation_id: i64,
        from: &str,
        unfinished: &str,
        form: Option<&Finished>,
    ) -> Result<(), DbError> {
        let (hash, size) = form.map_or(("", 0), |form| (form.hash.as_str(), form.size));
        self.conn.execute(
            "INSERT INTO file_actions (operation_id, from_path, to_path, hash, dev, ino, state)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 'copying')",
            params![operation_id, from, unfinished, hash, size as i64],
        )?;
        Ok(())
    }

    /// The hidden files of copies that never finished, and of any running now.
    pub(crate) fn unfinished_copies(&self) -> Result<Vec<PathBuf>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT to_path FROM file_actions WHERE state = 'copying'")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(PathBuf::from(row?));
        }
        Ok(paths)
    }

    /// Note that the complete `hidden` copy is being copied once more to its real name `to`.
    pub(crate) fn log_half_written(
        &self,
        operation_id: i64,
        hidden: &str,
        to: &str,
        ino: u64,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO file_actions (operation_id, from_path, to_path, hash, dev, ino, state)
             VALUES (?1, ?2, ?3, '', 0, ?4, 'half-written')",
            params![operation_id, hidden, to, ino as i64],
        )?;
        Ok(())
    }

    pub(crate) fn half_written_copies(&self) -> Result<Vec<HalfWritten>, DbError> {
        half_written(&self.conn)
    }

    /// The file that was being copied to the hidden `path`, empty if the app made the bytes
    /// itself. `None` if the log has no such copy.
    pub(crate) fn original_of(&self, path: &str) -> Result<Option<PathBuf>, DbError> {
        let original: Option<String> = self
            .conn
            .query_row(
                "SELECT from_path FROM file_actions WHERE to_path = ?1 AND state = 'copying'",
                params![path],
                |row| row.get(0),
            )
            .optional()?;
        Ok(original.map(PathBuf::from))
    }

    /// The filled form that was being written to the hidden `path`, or `None` if something else
    /// was.
    pub(crate) fn finished_form_at(&self, path: &str) -> Result<Option<Finished>, DbError> {
        let form = self
            .conn
            .query_row(
                "SELECT hash, dev FROM file_actions
                 WHERE to_path = ?1 AND state = 'copying' AND hash != ''",
                params![path],
                |row| {
                    Ok(Finished {
                        hash: row.get(0)?,
                        size: row.get::<_, i64>(1)? as u64,
                    })
                },
            )
            .optional()?;
        Ok(form)
    }

    /// The folder the user picked for the pack Apply that was writing the unfinished `path`,
    /// or `None` if a copy in the list was.
    pub(crate) fn apply_folder_of(&self, path: &str) -> Result<Option<PathBuf>, DbError> {
        let folder: Option<String> = self
            .conn
            .query_row(
                "SELECT target_dir FROM operations JOIN file_actions ON operation_id = id
                 WHERE to_path = ?1 AND state IN ('copying', 'half-written') AND kind = 'apply'",
                params![path],
                |row| row.get(0),
            )
            .optional()?;
        Ok(folder.map(PathBuf::from))
    }

    pub(crate) fn forget_unfinished(&self, path: &str) -> Result<(), DbError> {
        forget_unfinished(&self.conn, path)
    }
}

/// What a file will be once all its bytes are there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finished {
    pub hash: String,
    pub size: u64,
}

/// A copy that was at its real name `path` before all its bytes were.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HalfWritten {
    /// The complete copy its bytes come from.
    pub hidden: PathBuf,
    pub path: PathBuf,
    pub ino: u64,
}

fn half_written(conn: &Connection) -> Result<Vec<HalfWritten>, DbError> {
    let mut stmt = conn
        .prepare("SELECT from_path, to_path, ino FROM file_actions WHERE state = 'half-written'")?;
    let rows = stmt.query_map([], |row| {
        Ok(HalfWritten {
            hidden: PathBuf::from(row.get::<_, String>(0)?),
            path: PathBuf::from(row.get::<_, String>(1)?),
            ino: row.get::<_, i64>(2)? as u64,
        })
    })?;
    let mut copies = Vec::new();
    for row in rows {
        copies.push(row?);
    }
    Ok(copies)
}

/// Takes half-written copies out of `files`, so a cut-off document is never indexed. Another
/// file saved at such a path since has another inode, and stays.
pub(super) fn leave_out_half_written(
    conn: &Connection,
    files: &mut Vec<FoundFile>,
) -> Result<(), DbError> {
    let half_written = half_written(conn)?;
    files.retain(|file| {
        let half = half_written.iter().find(|half| half.path == file.path);
        !half.is_some_and(|half| {
            std::fs::symlink_metadata(&file.path).is_ok_and(|meta| meta_id(&meta).1 == half.ino)
        })
    });
    Ok(())
}

/// The copy to `path` is finished or gone: drop the note that it was being written.
pub(crate) fn forget_unfinished(conn: &Connection, path: &str) -> Result<(), DbError> {
    conn.execute(
        "DELETE FROM file_actions WHERE to_path = ?1 AND state IN ('copying', 'half-written')",
        params![path],
    )?;
    Ok(())
}

/// Log one file of an action.
pub(crate) fn log_action(
    conn: &Connection,
    operation_id: i64,
    from: &str,
    to: &str,
    hash: &str,
    (dev, ino): (u64, u64),
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO file_actions (operation_id, from_path, to_path, hash, dev, ino, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'done')",
        // Bit casts, read back with `as u64`: only equality matters.
        params![operation_id, from, to, hash, dev as i64, ino as i64],
    )?;
    Ok(())
}

/// Mark one file of an action as undone.
pub(crate) fn set_undone(conn: &Connection, operation_id: i64, to: &str) -> Result<(), DbError> {
    conn.execute(
        "UPDATE file_actions SET state = 'undone' WHERE operation_id = ?1 AND to_path = ?2",
        params![operation_id, to],
    )?;
    Ok(())
}

/// A file moved from `from` to `to`: the index row and the user's own log rows take the new
/// path, so its labels stay. A copy an apply made is the user's once they move it, so that
/// apply's undo keeps it; a moved apply source is followed, so its copies are not orphans.
/// `OR IGNORE`: a clash can only be an old row nobody can act on any more.
pub(crate) fn follow_move(conn: &Connection, from: &str, to: &str) -> Result<(), DbError> {
    conn.execute("DELETE FROM files WHERE path = ?1", params![to])?;
    conn.execute(
        "UPDATE files SET path = ?2 WHERE path = ?1",
        params![from, to],
    )?;
    conn.execute(
        "UPDATE operation_files SET state = 'moved' WHERE path = ?1 AND state = 'created'",
        params![from],
    )?;
    conn.execute(
        "UPDATE operation_files SET source_path = ?2 WHERE source_path = ?1",
        params![from, to],
    )?;
    // Not followed on a clash: undo then finds the original gone, and keeps the PDF.
    conn.execute(
        "UPDATE OR IGNORE export_originals SET path = ?2 WHERE path = ?1",
        params![from, to],
    )?;
    conn.execute(
        "UPDATE OR IGNORE file_actions SET to_path = ?2 WHERE to_path = ?1 AND state = 'done'",
        params![from, to],
    )?;
    // A copy's `from` is its source, which must still be found for its undo.
    conn.execute(
        "UPDATE file_actions SET from_path = ?2 WHERE from_path = ?1 AND state = 'done'
           AND operation_id IN (SELECT id FROM operations WHERE kind = 'copy')",
        params![from, to],
    )?;
    Ok(())
}

/// Undoing the user's move put a file back where an apply made it: that apply owns it again.
/// Its undo still checks the inode and hash, so a different file there is never removed.
pub(crate) fn give_back_to_apply(conn: &Connection, path: &str) -> Result<(), DbError> {
    conn.execute(
        "UPDATE operation_files SET state = 'created' WHERE path = ?1 AND state = 'moved'",
        params![path],
    )?;
    Ok(())
}

/// Add a new copy to the index, as found by the latest re-index, so it shows in the list.
pub(crate) fn index_copy(conn: &Connection, file: &IndexedFile, path: &str) -> Result<(), DbError> {
    conn.execute(
        &format!(
            "INSERT OR REPLACE INTO files (path, size, mtime_ns, hash, indexed_at, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, {LATEST_RUN})"
        ),
        params![
            path,
            size_to_db(file.size),
            unix_nanos(file.mtime),
            file.hash,
            unix_seconds(SystemTime::now())
        ],
    )?;
    Ok(())
}

/// Take an undone copy out of the index.
pub(crate) fn unindex(conn: &Connection, path: &str) -> Result<(), DbError> {
    conn.execute("DELETE FROM files WHERE path = ?1", params![path])?;
    Ok(())
}
