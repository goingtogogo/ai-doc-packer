//! The user's own moves, renames and copies in the file list (ADR 0009). The agent and
//! Apply never call these. Only inside added folders, nothing is overwritten, every file
//! is logged, and undo acts only on a file that is still the one it left.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use uuid::Uuid;

use crate::apply::{
    ApplyError, MAX_SUFFIX, copy_and_hash, create_new_with_suffix, file_id, suffixed_name,
};
pub use crate::db::ActionKind;
use crate::db::{
    DbError, IndexDb, LoggedAction, follow_move, give_back_to_apply, index_copy, log_action,
    set_undone, unindex,
};
use crate::index::{self, IndexedFile, file_name, has_supported_extension, is_hidden_name};

/// What a move, rename or copy did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionReport {
    /// Pass this to [`undo_action`].
    pub operation_id: i64,
    pub done: Vec<DoneFile>,
    pub skipped: Vec<SkippedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoneFile {
    pub from: PathBuf,
    /// Where it is now (move, rename) or the new copy; may carry a `-2` suffix.
    pub to: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFile {
    pub path: PathBuf,
    pub reason: SkipReason,
}

/// Why one file was left where it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// A folder. Only files are moved for now.
    NotAFile,
    /// A symlink: it could lead anywhere.
    Link,
    /// Gone, or its disk is not connected.
    Missing,
    /// macOS does not let the app read it.
    NoPermission,
    /// The target folder does not take new files.
    FolderRefused,
    DiskFull,
    /// Not inside a folder the user added.
    OutsideFolders,
    /// Dropped from Finder, but not a PDF or a photo, so the list would never show it.
    NotADocument,
    /// Dropped from Finder with a hidden name (`.scan.pdf`), so the list would never show it.
    HiddenName,
    /// Paths are stored as text in the log.
    NotUtf8,
    /// It is already in that folder with that name.
    AlreadyThere,
    /// A move to another disk would copy the bytes; the user can copy instead.
    OtherDisk,
    /// The disk cannot rename without the risk of overwriting (some exFAT or network disks).
    DiskCannotMove,
    /// Anything else, with the raw error: for the code, not for the user.
    Failed(String),
}

/// What [`undo_action`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionUndoReport {
    /// What was undone, so the caller can say "put back" or "removed".
    pub kind: ActionKind,
    /// Moved back to where it was (move, rename) or removed (copy).
    pub undone: Vec<PathBuf>,
    pub kept: Vec<KeptAction>,
    /// Files an earlier undo already dealt with.
    pub already_undone: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptAction {
    pub path: PathBuf,
    pub reason: UndoKeep,
}

/// Why undo left a file alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoKeep {
    /// Nothing is there any more.
    Gone,
    /// Its content changed since the action.
    Changed,
    /// Another file (another inode) now sits at the path.
    Replaced,
    /// It could not be opened to check it.
    Unreadable,
    /// A copy whose source is gone or changed: it may be the last one, so it stays.
    SourceGone,
    /// A copy whose source can't be read right now, e.g. its drive is ejected: undo can be
    /// tried again once it can.
    SourceUnreadable,
    /// Something else now has the name the file had before the move.
    OldPlaceTaken,
    /// The file, or where it would go back to, is no longer in a folder the user added.
    OutsideFolders,
    /// The OS refused, with its message.
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ActionError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("not a folder you added: {}", path.display())]
    TargetOutside { path: PathBuf },
    #[error("not a folder: {}", path.display())]
    TargetNotFolder { path: PathBuf },
    #[error("path is not valid UTF-8: {}", path.display())]
    NotUtf8 { path: PathBuf },
    /// Empty, `.` or `..`, holds a `/`, or starts with a dot (hidden files are not listed).
    #[error("\"{0}\" cannot be a file name")]
    BadName(String),
    #[error("no move, rename or copy with id {0}")]
    UnknownOperation(i64),
}

/// Move `files` into `target_dir`. A file whose name is taken there gets a suffix.
/// `roots` are the added folders, already canonical.
pub fn move_files(
    db: &IndexDb,
    roots: &[PathBuf],
    files: &[PathBuf],
    target_dir: &Path,
) -> Result<ActionReport, ActionError> {
    let target = check_target(target_dir, roots)?;
    run_each(
        db,
        ActionKind::Move,
        &target,
        files,
        |operation_id, file| move_one(db, operation_id, roots, file, &target, None),
    )
}

/// Give `file` the name `new_name` in the same folder, with a suffix if it is taken.
pub fn rename_file(
    db: &IndexDb,
    roots: &[PathBuf],
    file: &Path,
    new_name: &str,
) -> Result<ActionReport, ActionError> {
    let new_name = check_name(new_name)?;
    let parent = file.parent().unwrap_or(Path::new(""));
    let folder = check_target(parent, roots)?;
    let files = [file.to_path_buf()];
    run_each(
        db,
        ActionKind::Rename,
        &folder,
        &files,
        |operation_id, file| move_one(db, operation_id, roots, file, &folder, Some(new_name)),
    )
}

/// Copy `files` into `target_dir`; a taken name gets a suffix, so copying into the
/// file's own folder makes `passport-2.pdf`. The copies are added to the index.
pub fn copy_files(
    db: &IndexDb,
    roots: &[PathBuf],
    files: &[PathBuf],
    target_dir: &Path,
) -> Result<ActionReport, ActionError> {
    let target = check_target(target_dir, roots)?;
    run_each(
        db,
        ActionKind::Copy,
        &target,
        files,
        |operation_id, file| {
            let from = check_file(file, roots)?;
            copy_one(db, operation_id, from, &target, true)
        },
    )
}

/// Copy `files` the user dropped from Finder into `target_dir`. Like [`copy_files`], but a
/// file may come from anywhere: the user picked it by hand.
pub fn copy_dropped_files(
    db: &IndexDb,
    roots: &[PathBuf],
    files: &[PathBuf],
    target_dir: &Path,
) -> Result<ActionReport, ActionError> {
    let target = check_target(target_dir, roots)?;
    run_each(
        db,
        ActionKind::Copy,
        &target,
        files,
        |operation_id, file| {
            let from = plain_file(file)?;
            if !has_supported_extension(&from) {
                return Err(SkipReason::NotADocument);
            }
            if from.file_name().is_some_and(is_hidden_name) {
                return Err(SkipReason::HiddenName);
            }
            if from.parent() == Some(target.as_path()) {
                return Err(SkipReason::AlreadyThere);
            }
            // Left out of the index, so the next re-index finds it as new and it gets a label.
            copy_one(db, operation_id, from, &target, false)
        },
    )
}

/// Logs one operation of `kind` into `folder`, then runs `one` on each file. A file it
/// refuses is skipped and reported; the others go on.
fn run_each(
    db: &IndexDb,
    kind: ActionKind,
    folder: &Path,
    files: &[PathBuf],
    one: impl Fn(i64, &Path) -> Result<DoneFile, SkipReason>,
) -> Result<ActionReport, ActionError> {
    let operation_id = db.start_action(kind, utf8(folder)?)?;
    let mut report = ActionReport {
        operation_id,
        done: Vec::new(),
        skipped: Vec::new(),
    };
    for file in files {
        match one(operation_id, file) {
            Ok(done) => report.done.push(done),
            Err(reason) => report.skipped.push(SkippedFile {
                path: file.clone(),
                reason,
            }),
        }
    }
    Ok(report)
}

/// Undo a move, rename or copy: put each moved file back, or remove each copy, if it is
/// still the same file with the same bytes and inside the added `roots`. Safe to call again.
pub fn undo_action(
    db: &IndexDb,
    roots: &[PathBuf],
    operation_id: i64,
) -> Result<ActionUndoReport, ActionError> {
    let (kind, files) = db
        .action_files(operation_id)?
        .ok_or(ActionError::UnknownOperation(operation_id))?;
    let mut report = ActionUndoReport {
        kind,
        undone: Vec::new(),
        kept: Vec::new(),
        already_undone: 0,
    };
    // Newest first, the reverse of the order they were done.
    for file in files.iter().rev() {
        if !file.done {
            report.already_undone += 1;
            continue;
        }
        // A folder taken off the list, or swapped for a link to elsewhere, is not ours.
        let still_inside = |path: &Path| inside(&resolve_folder(path), roots);
        let moved_back_outside = kind != ActionKind::Copy && !still_inside(&file.from);
        let outcome = if !still_inside(&file.to) || moved_back_outside {
            Err(UndoKeep::OutsideFolders)
        } else {
            match kind {
                ActionKind::Copy => undo_copy(db, operation_id, file),
                ActionKind::Move | ActionKind::Rename => undo_move(db, operation_id, file),
            }
        };
        match outcome {
            Ok(()) => report.undone.push(file.to.clone()),
            Err(reason) => report.kept.push(KeptAction {
                path: file.to.clone(),
                reason,
            }),
        }
    }
    Ok(report)
}

fn move_one(
    db: &IndexDb,
    operation_id: i64,
    roots: &[PathBuf],
    file: &Path,
    folder: &Path,
    new_name: Option<&str>,
) -> Result<DoneFile, SkipReason> {
    let from = check_file(file, roots)?;
    let name = match new_name {
        Some(name) => name.to_string(),
        None => file_name(&from),
    };
    if folder.join(&name) == from {
        return Err(SkipReason::AlreadyThere);
    }
    let (id, hash) = identify(&from).map_err(io_reason)?;
    let (stem, ext) = split_name(&name);
    for n in 1..=MAX_SUFFIX {
        let to = folder.join(suffixed_name(stem, ext, n));
        let to_text = to.to_str().ok_or(SkipReason::NotUtf8)?.to_owned();
        let from_text = from.to_str().ok_or(SkipReason::NotUtf8)?;
        let logged = move_logged(db, &from, &to, |conn| {
            log_action(conn, operation_id, from_text, &to_text, &hash, id)?;
            follow_move(conn, from_text, &to_text)
        });
        match logged {
            Ok(()) => return Ok(DoneFile { from, to }),
            Err(MoveFail::Taken) => continue,
            Err(MoveFail::OtherDisk) => return Err(SkipReason::OtherDisk),
            Err(MoveFail::Unsupported) => return Err(SkipReason::DiskCannotMove),
            Err(MoveFail::Failed(message)) => return Err(SkipReason::Failed(message)),
        }
    }
    Err(SkipReason::Failed(format!("no free name for {name}")))
}

fn copy_one(
    db: &IndexDb,
    operation_id: i64,
    from: PathBuf,
    folder: &Path,
    add_to_index: bool,
) -> Result<DoneFile, SkipReason> {
    let from_text = from.to_str().ok_or(SkipReason::NotUtf8)?;
    let mut unfinished = start_copy(db, operation_id, from_text, folder)?;
    let copied = finish_copy(
        db,
        operation_id,
        from_text,
        folder,
        &mut unfinished,
        add_to_index,
    );
    // After a success the hidden name is free already, and this only clears its log row.
    discard_unfinished(db, &unfinished.path);
    Ok(DoneFile { to: copied?, from })
}

/// A copy being written under a hidden name, which the index skips, so quitting half-way
/// never leaves a cut-off document. `file` is locked until it is closed.
struct Unfinished {
    path: PathBuf,
    file: File,
}

fn start_copy(
    db: &IndexDb,
    operation_id: i64,
    from: &str,
    folder: &Path,
) -> Result<Unfinished, SkipReason> {
    let path = folder.join(format!(".doc-packer-{}.part", Uuid::new_v4()));
    let path_text = path.to_str().ok_or(SkipReason::NotUtf8)?;
    db.log_unfinished(operation_id, from, path_text)
        .map_err(failed)?;
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(file) => {
            // Tells a second running app that this is no leftover. Some disks have no locks.
            let _ = file.try_lock();
            Ok(Unfinished { path, file })
        }
        Err(source) => {
            let _ = db.forget_unfinished(path_text);
            Err(create_reason(ApplyError::Io { path, source }))
        }
    }
}

/// Writes the bytes, then gives the copy its real name and logs it. Returns the new path.
fn finish_copy(
    db: &IndexDb,
    operation_id: i64,
    from: &str,
    folder: &Path,
    unfinished: &mut Unfinished,
    add_to_index: bool,
) -> Result<PathBuf, SkipReason> {
    let hash = copy_and_hash(Path::new(from), &mut unfinished.file).map_err(copy_reason)?;
    let (mut copy, id) = describe(&unfinished.file, hash).map_err(failed)?;
    let name = file_name(Path::new(from));
    let (stem, ext) = split_name(&name);
    for n in 1..=MAX_SUFFIX {
        copy.path = folder.join(suffixed_name(stem, ext, n));
        let named = move_logged(db, &unfinished.path, &copy.path, |conn| {
            log_copy(conn, operation_id, from, &copy, id, add_to_index)
        });
        match named {
            Ok(()) => return Ok(copy.path),
            Err(MoveFail::Taken) => continue,
            Err(MoveFail::Unsupported) => {
                return copy_to_final_name(&unfinished.path, folder, &name, |copy, id| {
                    let tx = db.transaction()?;
                    log_copy(&tx, operation_id, from, copy, id, add_to_index)?;
                    Ok(tx.commit()?)
                });
            }
            Err(MoveFail::OtherDisk) => return Err(SkipReason::OtherDisk),
            Err(MoveFail::Failed(message)) => return Err(SkipReason::Failed(message)),
        }
    }
    Err(SkipReason::Failed(format!("no free name for {name}")))
}

/// For disks that cannot rename without the risk of overwriting (exFAT and FAT USB sticks):
/// the complete hidden copy is copied once more, straight to its real name.
fn copy_to_final_name(
    complete: &Path,
    folder: &Path,
    name: &str,
    log: impl FnOnce(&IndexedFile, (u64, u64)) -> Result<(), DbError>,
) -> Result<PathBuf, SkipReason> {
    let (stem, ext) = split_name(name);
    let (to, mut file) = create_new_with_suffix(folder, stem, ext).map_err(create_reason)?;
    let copied = copy_and_hash(complete, &mut file)
        .map_err(copy_reason)
        .and_then(|hash| describe(&file, hash).map_err(failed))
        .and_then(|(mut copy, id)| {
            copy.path = to.clone();
            log(&copy, id).map_err(failed)
        });
    if let Err(reason) = copied {
        // Our own new copy, made a moment ago with `create_new`: never left unlogged.
        let _ = fs::remove_file(&to);
        return Err(reason);
    }
    Ok(to)
}

/// A finished copy as the index stores it, with its device and inode. The caller sets the path.
fn describe(file: &File, hash: String) -> io::Result<(IndexedFile, (u64, u64))> {
    let meta = file.metadata()?;
    let copy = IndexedFile {
        path: PathBuf::new(),
        size: meta.len(),
        mtime: meta.modified()?,
        hash,
    };
    Ok((copy, file_id(file)?))
}

fn log_copy(
    conn: &Connection,
    operation_id: i64,
    from: &str,
    copy: &IndexedFile,
    id: (u64, u64),
    add_to_index: bool,
) -> Result<(), DbError> {
    // The folder and the file name were both checked for UTF-8 before.
    let to = copy.path.to_string_lossy();
    log_action(conn, operation_id, from, &to, &copy.hash, id)?;
    if add_to_index {
        index_copy(conn, copy, &to)?;
    }
    Ok(())
}

/// Removes the hidden files that copies left behind when the app quit or crashed half-way.
/// Only a path the log says a copy was writing, and only inside the added `roots`.
pub fn remove_unfinished_copies(db: &IndexDb, roots: &[PathBuf]) -> Result<(), DbError> {
    for path in db.unfinished_copies()? {
        // A folder taken off the list, or swapped for a link to elsewhere, is not ours.
        if !inside(&resolve_folder(&path), roots) {
            continue;
        }
        let ours = match index::open_no_follow(&path) {
            // Locked: another running app is still writing it.
            Ok(file) => file.metadata().is_ok_and(|meta| meta.is_file()) && file.try_lock().is_ok(),
            // Never made, or already named: only the log row is left.
            Err(err) => err.kind() == io::ErrorKind::NotFound,
        };
        if ours {
            discard_unfinished(db, &path);
        }
    }
    Ok(())
}

/// Removes a copy's hidden file, if it is still there, and its log row. The row stays while
/// the file may still be there (its disk was ejected), so the next start tries again.
fn discard_unfinished(db: &IndexDb, path: &Path) {
    let gone = match fs::remove_file(path) {
        Ok(()) => true,
        Err(err) => {
            err.kind() == io::ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir)
        }
    };
    if gone {
        let _ = db.forget_unfinished(&path.to_string_lossy());
    }
}

fn undo_move(db: &IndexDb, operation_id: i64, file: &LoggedAction) -> Result<(), UndoKeep> {
    check_same(file)?;
    let (Some(from), Some(to)) = (file.from.to_str(), file.to.to_str()) else {
        return Err(UndoKeep::Unreadable);
    };
    let logged = move_logged(db, &file.to, &file.from, |conn| {
        set_undone(conn, operation_id, to)?;
        follow_move(conn, to, from)?;
        give_back_to_apply(conn, from)
    });
    match logged {
        Ok(()) => Ok(()),
        Err(MoveFail::Taken) => Err(UndoKeep::OldPlaceTaken),
        Err(MoveFail::OtherDisk) => Err(UndoKeep::Failed("it is on another disk now".into())),
        Err(MoveFail::Unsupported) => Err(UndoKeep::Failed(
            "this disk cannot rename files without risking an overwrite".into(),
        )),
        Err(MoveFail::Failed(message)) => Err(UndoKeep::Failed(message)),
    }
}

fn undo_copy(db: &IndexDb, operation_id: i64, file: &LoggedAction) -> Result<(), UndoKeep> {
    check_same(file)?;
    check_source(&file.from, &file.hash)?;
    let to = file.to.to_str().ok_or(UndoKeep::Unreadable)?;
    let as_failed = |err: DbError| UndoKeep::Failed(err.to_string());
    let tx = db.transaction().map_err(as_failed)?;
    set_undone(&tx, operation_id, to).map_err(as_failed)?;
    unindex(&tx, to).map_err(as_failed)?;
    // Dropping `tx` on an error rolls the log back, so the copy stays logged.
    fs::remove_file(&file.to).map_err(|err| UndoKeep::Failed(err.to_string()))?;
    tx.commit().map_err(|err| as_failed(err.into()))
}

/// Why undo must keep a copy of `source`, if so. Like Apply's undo, it never removes what may
/// be the last copy of a document.
fn check_source(source: &Path, hash: &str) -> Result<(), UndoKeep> {
    match index::hash_file(source) {
        Ok(found) if found.hash == hash => Ok(()),
        Ok(_) => Err(UndoKeep::SourceGone),
        Err(err) if err.kind() == io::ErrorKind::NotFound && !on_missing_drive(source) => {
            Err(UndoKeep::SourceGone)
        }
        // A link or a folder has its place now, so the original is not coming back by itself.
        Err(_) if fs::symlink_metadata(source).is_ok_and(|meta| !meta.is_file()) => {
            Err(UndoKeep::SourceGone)
        }
        Err(_) => Err(UndoKeep::SourceUnreadable),
    }
}

/// True if `path` is on a drive that is not connected: macOS shows each one as a folder in
/// `/Volumes`, which goes away with it. A deleted folder on a connected drive is just gone.
fn on_missing_drive(path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix("/Volumes") else {
        return false;
    };
    let drive = rest.iter().next();
    drive.is_some_and(|name| !Path::new("/Volumes").join(name).exists())
}

/// Why undo must not touch the file at `file.to`, if any.
fn check_same(file: &LoggedAction) -> Result<(), UndoKeep> {
    let (id, hash) = identify(&file.to).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => UndoKeep::Gone,
        // `open_no_follow` refuses a symlink, so a file swapped for a link lands here.
        _ => UndoKeep::Unreadable,
    })?;
    if id != (file.dev, file.ino) {
        return Err(UndoKeep::Replaced);
    }
    if hash != file.hash {
        return Err(UndoKeep::Changed);
    }
    Ok(())
}

/// Why a move could not give the file its new name.
enum MoveFail {
    /// Something already has that name.
    Taken,
    OtherDisk,
    /// The disk has no rename that refuses to overwrite.
    Unsupported,
    Failed(String),
}

/// Move `from` to `to` without touching anything at `to`, and write `log` in the same
/// step: the log is committed only once the disk matches it, or the move is taken back.
fn move_logged(
    db: &IndexDb,
    from: &Path,
    to: &Path,
    log: impl FnOnce(&Connection) -> Result<(), DbError>,
) -> Result<(), MoveFail> {
    give_name(from, to).map_err(move_fail)?;
    let take_back = |message: String| {
        // `from` was freed a moment ago, so this rename cannot hit anything.
        let _ = give_name(to, from);
        MoveFail::Failed(message)
    };
    let tx = db.transaction().map_err(|err| take_back(err.to_string()))?;
    log(&tx).map_err(|err| take_back(err.to_string()))?;
    tx.commit().map_err(|err| take_back(err.to_string()))
}

fn move_fail(err: io::Error) -> MoveFail {
    match err.kind() {
        io::ErrorKind::AlreadyExists => MoveFail::Taken,
        io::ErrorKind::CrossesDevices => MoveFail::OtherDisk,
        _ if is_unsupported(&err) => MoveFail::Unsupported,
        _ => MoveFail::Failed(err.to_string()),
    }
}

/// The disk cannot rename without the risk of overwriting (some FAT, exFAT or network disks).
#[cfg(unix)]
fn is_unsupported(err: &io::Error) -> bool {
    // Linux says EINVAL for a flag the file system does not know; we only rename files.
    matches!(
        err.raw_os_error(),
        Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
    )
}

#[cfg(not(unix))]
fn is_unsupported(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::Unsupported
}

/// Rename `from` to `to`, failing with `AlreadyExists` if `to` is taken.
fn give_name(from: &Path, to: &Path) -> io::Result<()> {
    match rename_exclusive(from, to) {
        // macOS ignores case, so `passport.pdf` -> `Passport.pdf` finds itself in the way.
        // Only then is a plain rename safe: what is "in the way" is this very file.
        Err(err)
            if err.kind() == io::ErrorKind::AlreadyExists && same_file_other_case(from, to) =>
        {
            fs::rename(from, to)
        }
        other => other,
    }
}

/// One atomic step that never replaces a file at `to`: macOS `renamex_np(RENAME_EXCL)`,
/// Linux `renameat2(RENAME_NOREPLACE)`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn rename_exclusive(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

fn same_file_other_case(a: &Path, b: &Path) -> bool {
    let (a_text, b_text) = (a.to_string_lossy(), b.to_string_lossy());
    if a_text == b_text || a_text.to_lowercase() != b_text.to_lowercase() {
        return false;
    }
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => same_id(&a, &b),
        _ => false,
    }
}

#[cfg(unix)]
fn same_id(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn same_id(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    false
}

/// The device and inode, and the hash, read from one open handle.
fn identify(path: &Path) -> io::Result<((u64, u64), String)> {
    let mut handle = index::open_no_follow(path)?;
    let id = file_id(&handle)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(&mut handle)?;
    Ok((id, hasher.finalize().to_hex().to_string()))
}

/// The file's absolute path, if it is a plain file inside an added folder.
fn check_file(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, SkipReason> {
    let full = plain_file(path)?;
    if !inside(&full, roots) {
        return Err(SkipReason::OutsideFolders);
    }
    Ok(full)
}

/// The file's absolute path, if it is a plain file: not a folder or a link.
fn plain_file(path: &Path) -> Result<PathBuf, SkipReason> {
    let meta = fs::symlink_metadata(path).map_err(io_reason)?;
    if meta.is_symlink() {
        return Err(SkipReason::Link);
    }
    if !meta.is_file() {
        return Err(SkipReason::NotAFile);
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(SkipReason::NotAFile);
    };
    let parent = parent.canonicalize().map_err(io_reason)?;
    let full = parent.join(name);
    if full.to_str().is_none() {
        return Err(SkipReason::NotUtf8);
    }
    Ok(full)
}

/// The target folder, made absolute, if it is an added folder or inside one.
fn check_target(dir: &Path, roots: &[PathBuf]) -> Result<PathBuf, ActionError> {
    let full = dir
        .canonicalize()
        .map_err(|_| ActionError::TargetNotFolder {
            path: dir.to_path_buf(),
        })?;
    if !full.is_dir() {
        return Err(ActionError::TargetNotFolder { path: full });
    }
    if !inside(&full, roots) {
        return Err(ActionError::TargetOutside { path: full });
    }
    Ok(full)
}

/// `path` with its folder's links resolved; as logged if the folder is gone (undo then
/// finds nothing there).
fn resolve_folder(path: &Path) -> PathBuf {
    match (path.parent().map(Path::canonicalize), path.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

fn inside(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root))
}

/// A name the user typed, trimmed, if it can be a visible file's name.
fn check_name(name: &str) -> Result<&str, ActionError> {
    let name = name.trim();
    let bad = name.is_empty() || name.starts_with('.') || name.contains('/') || name.contains('\0');
    if bad {
        return Err(ActionError::BadName(name.to_string()));
    }
    Ok(name)
}

/// `passport.pdf` -> (`passport`, `pdf`); a name with no dot has no extension.
fn split_name(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

fn utf8(path: &Path) -> Result<&str, ActionError> {
    path.to_str().ok_or_else(|| ActionError::NotUtf8 {
        path: path.to_path_buf(),
    })
}

fn failed<E: ToString>(err: E) -> SkipReason {
    SkipReason::Failed(err.to_string())
}

fn io_reason(err: io::Error) -> SkipReason {
    match err.kind() {
        io::ErrorKind::NotFound => SkipReason::Missing,
        io::ErrorKind::PermissionDenied => SkipReason::NoPermission,
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => SkipReason::DiskFull,
        _ => failed(err),
    }
}

/// Why the bytes could not be copied.
fn copy_reason(err: ApplyError) -> SkipReason {
    match err {
        ApplyError::Io { source, .. } => io_reason(source),
        other => failed(other),
    }
}

/// Why the new file could not be made: here a refusal is about the folder, not the source.
fn create_reason(err: ApplyError) -> SkipReason {
    match copy_reason(err) {
        SkipReason::DiskFull => SkipReason::DiskFull,
        _ => SkipReason::FolderRefused,
    }
}

#[cfg(test)]
mod tests;
