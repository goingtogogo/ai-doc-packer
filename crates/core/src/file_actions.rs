//! The user's own moves, renames and copies in the file list (ADR 0009), and the filled copies
//! of forms they save (ADR 0010). Pack Apply shares only `make_file` and `remove_copy`; the
//! agent calls nothing here.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rusqlite::Connection;

use crate::apply::{ApplyError, MAX_SUFFIX, meta_id, suffixed_name};
pub use crate::db::ActionKind;
use crate::db::{
    DbError, IndexDb, LoggedAction, Original, follow_move, give_back_to_apply, log_action,
    set_undone, unindex,
};
use crate::index::{self, file_name, has_supported_extension, is_hidden_name};
use crate::preview::{shortened, text_length};

mod copy;

use copy::copy_one;
pub(crate) use copy::{Content, Job, LogAs, make_file};
pub use copy::{KeptCopy, remove_unfinished_copies};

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

/// Why one file was left where it was. The short texts are for the command line; the app has
/// its own, which also say what to do.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkipReason {
    /// A folder. Only files are moved for now.
    #[error("it is not a file")]
    NotAFile,
    /// A symlink: it could lead anywhere.
    #[error("it is a link")]
    Link,
    /// Gone, or its disk is not connected.
    #[error("it could not be found")]
    Missing,
    /// macOS does not let the app read it.
    #[error("no permission to read it")]
    NoPermission,
    /// The target folder does not take new files.
    #[error("files can't be saved in the target folder")]
    FolderRefused,
    #[error("the disk is full")]
    DiskFull,
    /// The target folder was moved or renamed, or its disk ejected, during the copy.
    #[error("the target folder was moved or renamed, or its disk was disconnected")]
    FolderMoved,
    /// Another app changed the file now at this path while it was being copied or moved. It
    /// was left as it is, and it is not logged.
    #[error("another app changed {} at the same time, so it was left there and is not logged", .0.display())]
    ChangedMeanwhile(PathBuf),
    /// Not inside a folder the user added.
    #[error("it is not in an added folder")]
    OutsideFolders,
    /// Dropped from Finder, but not a PDF or a photo, so the list would never show it.
    #[error("it is not a PDF or a photo")]
    NotADocument,
    /// Dropped from Finder with a hidden name (`.scan.pdf`), so the list would never show it.
    #[error("its name is hidden")]
    HiddenName,
    /// Paths are stored as text in the log.
    #[error("its path is not plain text")]
    NotUtf8,
    /// It is already in that folder with that name.
    #[error("it is already there")]
    AlreadyThere,
    /// A move to another disk would copy the bytes; the user can copy instead.
    #[error("the target is on another disk")]
    OtherDisk,
    /// The disk cannot rename without the risk of overwriting (some exFAT or network disks).
    #[error("this disk cannot rename files safely")]
    DiskCannotMove,
    /// Another app was writing the index for longer than we wait.
    #[error("the index is in use by another copy of the app or docpack")]
    IndexBusy,
    /// Anything else, with the raw error: for the code, not for the user.
    #[error("{0}")]
    Failed(String),
}

/// What [`undo_action`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionUndoReport {
    /// What was undone, so the caller can say "put back" or "removed".
    pub kind: ActionKind,
    /// Moved from `to` back to `from` (move, rename), or removed from `to` (copy).
    pub undone: Vec<DoneFile>,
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
    /// A filled form. No other file holds what the user typed (ADR 0010).
    OnlyCopy,
    /// Another file (another inode) now sits at the path.
    Replaced,
    /// It could not be opened to check it.
    Unreadable,
    /// A copy whose source is gone or changed: it may be the last one, so it stays.
    SourceGone,
    /// A copy whose source can't be read right now, e.g. its drive is ejected: undo can be
    /// tried again once it can.
    SourceUnreadable,
    /// The same, but because the app is not allowed to read the source.
    SourceNoPermission,
    /// The file itself is on a drive that is not connected.
    DriveMissing,
    /// Same inode and bytes, but the disk has another number since it was reconnected, so it
    /// may be another file.
    DiskChanged,
    /// Another app was writing the index for longer than we wait. Nothing was deleted.
    IndexBusy,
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

/// Saves `pdf`, the form at `original` with the user's values in it, next to it as
/// `form (filled).pdf`; a taken name gets a suffix. The original is not even opened.
pub fn save_filled_copy(
    db: &IndexDb,
    roots: &[PathBuf],
    original: &Path,
    pdf: &[u8],
) -> Result<ActionReport, ActionError> {
    let folder = check_target(original.parent().unwrap_or(Path::new("")), roots)?;
    let original_text = utf8(original)?;
    let name = file_name(original);
    let (stem, ext) = split_name(&name);
    let save = |operation_id, _: &Path| {
        let made = make_file(&Job {
            db,
            operation_id,
            content: Content::Filled {
                original: original_text,
                pdf,
            },
            folder: &folder,
            stem: &filled_name(stem, ext),
            ext,
            // Left out of the index, so the next re-index finds it as new and it gets a label.
            log_as: LogAs::UserCopy {
                add_to_index: false,
            },
        })?;
        Ok(DoneFile {
            from: original.to_path_buf(),
            to: made.path,
        })
    };
    run_each(
        db,
        ActionKind::Fill,
        &folder,
        &[original.to_path_buf()],
        save,
    )
}

/// The name of a filled copy, without its ending. Shortened if the form's own name is so long
/// that no disk would take the new one.
fn filled_name(stem: &str, ext: &str) -> String {
    const LONGEST: usize = 255;
    const ADDED: &str = " (filled)";
    let after = format!("{ADDED}-{MAX_SUFFIX}.{ext}");
    let room = LONGEST.saturating_sub(text_length(&after));
    format!("{}{ADDED}", shortened(stem, room).trim_end())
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

/// Undo a move, rename or copy: put each moved file back, or remove each copy, if it is still the
/// same file with the same bytes and inside the added `roots`. A filled copy always stays. Safe
/// to call again.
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
        let is_move = matches!(kind, ActionKind::Move | ActionKind::Rename);
        let moved_back_outside = is_move && !still_inside(&file.from);
        let outcome = if kind == ActionKind::Fill {
            Err(why_filled_copy_stays(&file.to))
        } else if !still_inside(&file.to) || moved_back_outside {
            Err(UndoKeep::OutsideFolders)
        } else {
            match kind {
                ActionKind::Copy => undo_copy(db, operation_id, file),
                _ => undo_move(db, operation_id, file),
            }
        };
        match outcome {
            Ok(()) => report.undone.push(DoneFile {
                from: file.from.clone(),
                to: file.to.clone(),
            }),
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
    let (stamp, hash) = identify(&from).map_err(io_reason)?;
    let (stem, ext) = split_name(&name);
    for n in 1..=MAX_SUFFIX {
        let to = folder.join(suffixed_name(stem, ext, n));
        let to_text = to.to_str().ok_or(SkipReason::NotUtf8)?.to_owned();
        let from_text = from.to_str().ok_or(SkipReason::NotUtf8)?;
        let logged = move_logged(db, &from, &to, |conn| {
            log_action(conn, operation_id, from_text, &to_text, &hash, stamp.id)?;
            follow_move(conn, from_text, &to_text)
        });
        match logged {
            Ok(()) => return Ok(DoneFile { from, to }),
            Err(MoveFail::Taken) => continue,
            Err(MoveFail::OtherDisk) => return Err(SkipReason::OtherDisk),
            Err(MoveFail::Unsupported) => return Err(SkipReason::DiskCannotMove),
            Err(MoveFail::Refused(err)) => return Err(failed(err)),
            Err(MoveFail::LeftAsIs) => return Err(SkipReason::ChangedMeanwhile(to)),
            Err(MoveFail::Failed(err)) => return Err(log_reason(err)),
        }
    }
    Err(SkipReason::Failed(format!("no free name for {name}")))
}

fn undo_move(db: &IndexDb, operation_id: i64, file: &LoggedAction) -> Result<(), UndoKeep> {
    check_same(&file.to, &file.hash, (file.dev, file.ino))?;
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
        Err(MoveFail::Refused(err)) => Err(UndoKeep::Failed(err.to_string())),
        Err(MoveFail::LeftAsIs) => Err(UndoKeep::Changed),
        Err(MoveFail::Failed(err)) => Err(log_keep(err)),
    }
}

/// It is only looked for, never opened or changed.
fn why_filled_copy_stays(copy: &Path) -> UndoKeep {
    match fs::symlink_metadata(copy) {
        Err(err) if err.kind() == io::ErrorKind::NotFound && !on_missing_drive(copy) => {
            UndoKeep::Gone
        }
        _ => UndoKeep::OnlyCopy,
    }
}

fn undo_copy(db: &IndexDb, operation_id: i64, file: &LoggedAction) -> Result<(), UndoKeep> {
    let to = file.to.to_str().ok_or(UndoKeep::Unreadable)?;
    let copy = CopyToRemove {
        path: &file.to,
        originals: &[Original {
            path: file.from.clone(),
            hash: file.hash.clone(),
        }],
        hash: &file.hash,
        id: (file.dev, file.ino),
    };
    remove_copy(db, &copy, |conn| {
        set_undone(conn, operation_id, to)?;
        unindex(conn, to)
    })
}

/// A file the app made, as the log describes it.
pub(crate) struct CopyToRemove<'a> {
    pub(crate) path: &'a Path,
    /// The user's documents it holds: one for a copy, all of them for an exported PDF, none
    /// for Apply's `README.txt`.
    pub(crate) originals: &'a [Original],
    pub(crate) hash: &'a str,
    pub(crate) id: (u64, u64),
}

/// Deletes `copy` and writes `log` in the same step, but only if it is unchanged and its
/// original still holds the same bytes. Otherwise it stays, with the reason.
pub(crate) fn remove_copy(
    db: &IndexDb,
    copy: &CopyToRemove,
    log: impl FnOnce(&Connection) -> Result<(), DbError>,
) -> Result<(), UndoKeep> {
    // The originals first, since reading them can take long; the copy last, right before it goes.
    let originals: Result<Vec<(&Path, Stamp)>, UndoKeep> = (copy.originals.iter())
        .map(|original| {
            let stamp = check_source(&original.path, &original.hash, copy.id)?;
            Ok((original.path.as_path(), stamp))
        })
        .collect();
    let copy_stamp = check_same(copy.path, copy.hash, copy.id)?;
    let originals = originals?;
    let tx = db.transaction().map_err(log_keep)?;
    log(&tx).map_err(log_keep)?;
    // Any of them may have been saved again or deleted during the checks, or while the log waited.
    if originals.iter().any(|(path, stamp)| !stamp.still_at(path)) {
        return Err(UndoKeep::SourceGone);
    }
    if !copy_stamp.still_at(copy.path) {
        return Err(UndoKeep::Changed);
    }
    // Dropping `tx` on an error rolls the log back, so the copy stays logged.
    fs::remove_file(copy.path).map_err(|err| UndoKeep::Failed(err.to_string()))?;
    // It is gone now, so a failed log changes nothing: the next undo finds it missing.
    let _ = tx.commit();
    Ok(())
}

/// Checks that the original still holds the bytes with this `hash`: what may be the last copy
/// of a document is never removed. `copy_id` is the file that would go.
fn check_source(source: &Path, hash: &str, copy_id: (u64, u64)) -> Result<Stamp, UndoKeep> {
    match identify(source) {
        // The original's path leads to the copy itself now, through a link for example.
        Ok((stamp, _)) if stamp.id == copy_id => Err(UndoKeep::SourceGone),
        Ok((stamp, found)) if found == hash => Ok(stamp),
        Ok(_) => Err(UndoKeep::SourceGone),
        Err(err) if err.kind() == io::ErrorKind::NotFound && !on_missing_drive(source) => {
            Err(UndoKeep::SourceGone)
        }
        // A link or a folder has its place now, so the original is not coming back by itself.
        Err(_) if fs::symlink_metadata(source).is_ok_and(|meta| !meta.is_file()) => {
            Err(UndoKeep::SourceGone)
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            Err(UndoKeep::SourceNoPermission)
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

/// Checks that the file at `path` is still the one that was logged there.
fn check_same(path: &Path, hash: &str, id: (u64, u64)) -> Result<Stamp, UndoKeep> {
    let (stamp, found) = identify(path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound if on_missing_drive(path) => UndoKeep::DriveMissing,
        io::ErrorKind::NotFound => UndoKeep::Gone,
        // `open_no_follow` refuses a symlink, so a file swapped for a link lands here.
        _ => UndoKeep::Unreadable,
    })?;
    if stamp.id.1 != id.1 {
        return Err(UndoKeep::Replaced);
    }
    if found != hash {
        return Err(UndoKeep::Changed);
    }
    if stamp.id.0 != id.0 {
        return Err(UndoKeep::DiskChanged);
    }
    Ok(stamp)
}

/// Which file it is, its size and its date: one of them changes when a file is saved again
/// or replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    id: (u64, u64),
    size: u64,
    modified: SystemTime,
}

impl Stamp {
    fn of(meta: &fs::Metadata) -> io::Result<Stamp> {
        Ok(Stamp {
            id: meta_id(meta),
            size: meta.len(),
            modified: meta.modified()?,
        })
    }

    fn at(path: &Path) -> io::Result<Stamp> {
        Stamp::of(&fs::symlink_metadata(path)?)
    }

    fn still_at(&self, path: &Path) -> bool {
        Stamp::at(path).is_ok_and(|now| now == *self)
    }
}

/// Why a move could not give the file its new name.
enum MoveFail {
    /// Something already has that name.
    Taken,
    OtherDisk,
    /// The disk has no rename that refuses to overwrite.
    Unsupported,
    /// The rename failed for another reason.
    Refused(io::Error),
    /// The log failed, and the file at the new name was changed before it could be taken
    /// back: it stays there, not logged.
    LeftAsIs,
    /// The log failed; the file is where it was.
    Failed(DbError),
}

/// Move `from` to `to` without touching anything at `to`, and write `log` in the same
/// step: the log is committed only once the disk matches it, or the move is taken back.
fn move_logged(
    db: &IndexDb,
    from: &Path,
    to: &Path,
    log: impl FnOnce(&Connection) -> Result<(), DbError>,
) -> Result<(), MoveFail> {
    // Only spares a log row that would clash; the rename below is what never overwrites.
    if fs::symlink_metadata(to).is_ok() && !same_file_other_case(from, to) {
        return Err(MoveFail::Taken);
    }
    let tx = db.transaction().map_err(MoveFail::Failed)?;
    // Before the rename: this may wait for another app's re-index, and a file waiting under
    // its new name could be replaced by then.
    log(&tx).map_err(MoveFail::Failed)?;
    let stamp = Stamp::at(from).map_err(MoveFail::Refused)?;
    give_name(from, to).map_err(move_fail)?;
    tx.commit()
        .map_err(|err| take_back(from, to, &stamp, err.into()))
}

/// Undoes a rename whose log failed, but only if `to` is still the file that was renamed.
fn take_back(from: &Path, to: &Path, stamp: &Stamp, err: DbError) -> MoveFail {
    if stamp.still_at(to) && give_name(to, from).is_ok() {
        MoveFail::Failed(err)
    } else {
        MoveFail::LeftAsIs
    }
}

fn move_fail(err: io::Error) -> MoveFail {
    match err.kind() {
        io::ErrorKind::AlreadyExists => MoveFail::Taken,
        io::ErrorKind::CrossesDevices => MoveFail::OtherDisk,
        _ if is_unsupported(&err) => MoveFail::Unsupported,
        _ => MoveFail::Refused(err),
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
    #[cfg(test)]
    if tests::NO_SAFE_RENAME.get() {
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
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
        (Ok(a), Ok(b)) => meta_id(&a) == meta_id(&b),
        _ => false,
    }
}

/// The stamp, taken before reading, and the hash, both from one open handle.
fn identify(path: &Path) -> io::Result<(Stamp, String)> {
    let mut handle = index::open_no_follow(path)?;
    let stamp = Stamp::of(&handle.metadata()?)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(&mut handle)?;
    Ok((stamp, hasher.finalize().to_hex().to_string()))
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

/// Why a file was not copied or moved, when only the log failed.
fn log_reason(err: DbError) -> SkipReason {
    if err.is_busy() {
        SkipReason::IndexBusy
    } else {
        failed(err)
    }
}

/// The same for a file undo left alone.
fn log_keep(err: DbError) -> UndoKeep {
    if err.is_busy() {
        UndoKeep::IndexBusy
    } else {
        UndoKeep::Failed(err.to_string())
    }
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
        SkipReason::Missing => SkipReason::FolderMoved,
        _ => SkipReason::FolderRefused,
    }
}

#[cfg(test)]
mod tests;
