//! Writing one copy so that quitting half-way, or a failure, never leaves a cut-off document
//! and never costs the user a file. When it is not certain that a file is ours, it stays.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use uuid::Uuid;

use super::{
    DoneFile, MoveFail, SkipReason, Stamp, check_source, copy_reason, create_reason, failed,
    inside, io_reason, is_unsupported, log_reason, move_logged, resolve_folder, split_name,
};
use crate::apply::{
    ApplyError, MAX_SUFFIX, copy_and_hash, create_new_with_suffix, file_id, suffixed_name,
};
use crate::db::{DbError, Finished, IndexDb, Original, forget_unfinished, index_copy, log_action};
use crate::index::{self, IndexedFile, file_name};

/// One new file: where its bytes come from, its name, and how it is logged once finished.
pub(crate) struct Job<'a> {
    pub(crate) db: &'a IndexDb,
    pub(crate) operation_id: i64,
    pub(crate) content: Content<'a>,
    pub(crate) folder: &'a Path,
    /// Its name; a taken one gets a suffix.
    pub(crate) stem: &'a str,
    pub(crate) ext: &'a str,
    pub(crate) log_as: LogAs,
}

pub(crate) enum Content<'a> {
    /// The path of the user's file to copy. Only read.
    CopyOf(&'a str),
    /// Bytes the app made itself, like Apply's `README.txt`.
    Bytes(&'a [u8]),
    /// The user's form at `original`, filled in. No other file holds what the user typed.
    Filled { original: &'a str, pdf: &'a [u8] },
}

impl Content<'_> {
    fn source(&self) -> Option<&str> {
        match self {
            Content::CopyOf(source) => Some(source),
            Content::Filled { original, .. } => Some(original),
            Content::Bytes(_) => None,
        }
    }

    /// What tells a whole filled form from a cut-off one after a quit.
    fn finished_if_filled(&self) -> Option<Finished> {
        match self {
            Content::Filled { pdf, .. } => Some(Finished {
                hash: blake3::hash(pdf).to_hex().to_string(),
                size: pdf.len() as u64,
            }),
            Content::CopyOf(_) | Content::Bytes(_) => None,
        }
    }
}

pub(crate) enum LogAs {
    /// A copy the user made in the list.
    UserCopy { add_to_index: bool },
    /// A file of a pack Apply.
    Apply,
}

pub(super) fn copy_one(
    db: &IndexDb,
    operation_id: i64,
    from: PathBuf,
    folder: &Path,
    add_to_index: bool,
) -> Result<DoneFile, SkipReason> {
    let name = file_name(&from);
    let (stem, ext) = split_name(&name);
    let made = make_file(&Job {
        db,
        operation_id,
        content: Content::CopyOf(from.to_str().ok_or(SkipReason::NotUtf8)?),
        folder,
        stem,
        ext,
        log_as: LogAs::UserCopy { add_to_index },
    })?;
    Ok(DoneFile {
        to: made.path,
        from,
    })
}

/// Makes and logs the new file. The folder must exist and be absolute.
pub(crate) fn make_file(job: &Job) -> Result<IndexedFile, SkipReason> {
    let mut hidden = start_copy(job)?;
    let made = finish_copy(job, &mut hidden);
    // After a rename this only clears the log row. Without one (exFAT, FAT, or a failure) the
    // hidden file is still there and goes too.
    discard_hidden(job.db, &hidden);
    made
}

/// A copy being written under a hidden name, which the index skips, so quitting half-way
/// never leaves a cut-off document. `file` is locked until it is closed.
pub(super) struct Hidden {
    pub(super) path: PathBuf,
    pub(super) file: File,
}

pub(super) fn start_copy(job: &Job) -> Result<Hidden, SkipReason> {
    let path = job
        .folder
        .join(format!(".doc-packer-{}.part", Uuid::new_v4()));
    let path_text = path.to_str().ok_or(SkipReason::NotUtf8)?;
    job.db
        .log_unfinished(
            job.operation_id,
            job.content.source().unwrap_or_default(),
            path_text,
            job.content.finished_if_filled().as_ref(),
        )
        .map_err(log_reason)?;
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(file) => {
            // Tells a second running app that this is no leftover. Some disks have no locks.
            let _ = file.try_lock();
            Ok(Hidden { path, file })
        }
        Err(source) => {
            let _ = job.db.forget_unfinished(path_text);
            Err(create_reason(ApplyError::Io { path, source }))
        }
    }
}

/// Writes the bytes, then gives the copy its real name and logs it.
pub(super) fn finish_copy(job: &Job, hidden: &mut Hidden) -> Result<IndexedFile, SkipReason> {
    let hash = match job.content {
        Content::CopyOf(source) => {
            copy_and_hash(Path::new(source), &mut hidden.file).map_err(copy_reason)?
        }
        Content::Bytes(bytes) | Content::Filled { pdf: bytes, .. } => {
            hidden.file.write_all(bytes).map_err(io_reason)?;
            blake3::hash(bytes).to_hex().to_string()
        }
    };
    save_to_disk(&hidden.file).map_err(io_reason)?;
    let (mut copy, id) = describe(&hidden.file, hash).map_err(failed)?;
    for n in 1..=MAX_SUFFIX {
        copy.path = job.folder.join(suffixed_name(job.stem, job.ext, n));
        let named = move_logged(job.db, &hidden.path, &copy.path, |conn| {
            log_copy(conn, job, &copy, id)
        });
        return match named {
            Ok(()) => Ok(copy),
            Err(MoveFail::Taken) => continue,
            Err(MoveFail::Unsupported) => copy_to_final_name(job, &hidden.path),
            Err(MoveFail::OtherDisk) => Err(SkipReason::OtherDisk),
            Err(MoveFail::Refused(err)) => Err(folder_reason(err)),
            Err(MoveFail::LeftAsIs) => Err(SkipReason::ChangedMeanwhile(copy.path)),
            Err(MoveFail::Failed(err)) => Err(log_reason(err)),
        };
    }
    Err(SkipReason::Failed(format!("no free name for {}", job.stem)))
}

/// For disks that cannot rename without the risk of overwriting (exFAT and FAT USB sticks):
/// the complete hidden copy is copied once more, straight to its real name.
pub(super) fn copy_to_final_name(job: &Job, hidden: &Path) -> Result<IndexedFile, SkipReason> {
    let (to, mut file) =
        create_new_with_suffix(job.folder, job.stem, job.ext).map_err(create_reason)?;
    let reason = match write_final(job, hidden, &to, &mut file) {
        Ok(copy) => return Ok(copy),
        Err(reason) => reason,
    };
    let removed = match file_id(&file) {
        Ok((_, ino)) => remove_half_written(hidden, &to, ino),
        Err(_) => Removal::CannotTell,
    };
    let to_text = to.to_string_lossy();
    match removed {
        Removal::Gone => {
            let _ = job.db.forget_unfinished(&to_text);
            Err(reason)
        }
        Removal::NotOurs => {
            let _ = job.db.forget_unfinished(&to_text);
            Err(SkipReason::ChangedMeanwhile(to))
        }
        // The row stays, so the next start tries again.
        Removal::CannotTell => Err(reason),
    }
}

/// Writes and logs the copy at its real name `to`, marked as half-written until it is done.
fn write_final(
    job: &Job,
    hidden: &Path,
    to: &Path,
    file: &mut File,
) -> Result<IndexedFile, SkipReason> {
    let _ = file.try_lock();
    // These disks give a file its lasting inode with its first byte, so that goes first.
    let mut first_byte = index::open_no_follow(hidden).map_err(io_reason)?.take(1);
    io::copy(&mut first_byte, file).map_err(io_reason)?;
    let (_, ino) = file_id(file).map_err(failed)?;
    // The folder and the file name were both checked for UTF-8 before.
    let to_text = to.to_string_lossy();
    job.db
        .log_half_written(job.operation_id, &hidden.to_string_lossy(), &to_text, ino)
        .map_err(log_reason)?;

    file.rewind().map_err(io_reason)?;
    let hash = copy_and_hash(hidden, file).map_err(copy_reason)?;
    save_to_disk(file).map_err(io_reason)?;
    let (mut copy, id) = describe(file, hash).map_err(failed)?;
    copy.path = to.to_path_buf();
    let tx = job.db.transaction().map_err(log_reason)?;
    forget_unfinished(&tx, &to_text).map_err(log_reason)?;
    log_copy(&tx, job, &copy, id).map_err(log_reason)?;
    tx.commit().map_err(|err| log_reason(err.into()))?;
    Ok(copy)
}

/// Waits until the bytes are on the disk, so a power cut never leaves a named but empty copy.
fn save_to_disk(file: &File) -> io::Result<()> {
    match file.sync_all() {
        // Some network disks cannot be asked to.
        Err(err) if is_unsupported(&err) || err.raw_os_error() == Some(libc::ENOTTY) => Ok(()),
        other => other,
    }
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
    job: &Job,
    copy: &IndexedFile,
    id: (u64, u64),
) -> Result<(), DbError> {
    let to = copy.path.to_string_lossy();
    let source = job.content.source();
    match job.log_as {
        // `conn` is this same connection, so the row is part of the caller's transaction.
        LogAs::Apply => job
            .db
            .log_created_file(job.operation_id, &to, source, &copy.hash, id),
        LogAs::UserCopy { add_to_index } => {
            let from = source.unwrap_or_default();
            log_action(conn, job.operation_id, from, &to, &copy.hash, id)?;
            if add_to_index {
                index_copy(conn, copy, &to)?;
            }
            Ok(())
        }
    }
}

/// Why the finished hidden copy could not get its real name: the folder, not the original.
fn folder_reason(err: io::Error) -> SkipReason {
    match err.kind() {
        io::ErrorKind::NotFound => SkipReason::FolderMoved,
        io::ErrorKind::PermissionDenied => SkipReason::FolderRefused,
        _ => io_reason(err),
    }
}

/// A leftover the clean-up kept, because it may be the last copy of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptCopy {
    /// The user's file that was being copied, or the first such document of the pack PDF that
    /// was being saved. It is gone, changed or can't be read.
    pub original: PathBuf,
    pub is_pack_pdf: bool,
    /// The hidden file with what was copied; all of it if there is a `cut_off` file.
    pub hidden: PathBuf,
    /// The cut-off file at the copy's real name (exFAT and FAT disks only).
    pub cut_off: Option<PathBuf>,
    /// The hidden file is a filled form (ADR 0010), and `original` the empty one.
    pub filled: bool,
}

/// Removes what a quit left of the copies in the log, where [`may_clean`] allows it and the
/// original still holds the same bytes. A filled form stays unless it was cut off, as no other
/// file holds what the user typed. Returns what it kept.
pub fn remove_unfinished_copies(db: &IndexDb, roots: &[PathBuf]) -> Result<Vec<KeptCopy>, DbError> {
    let mut kept = Vec::new();
    // Filled forms that are also there, whole, under their real name.
    let mut saved_forms = Vec::new();
    // Before the hidden copies, which show whether these are ours.
    for half in db.half_written_copies()? {
        if !may_clean(db, &half.path, roots)? {
            continue;
        }
        // Locked: another running app is still writing it.
        if index::open_no_follow(&half.path).is_ok_and(|file| file.try_lock().is_err()) {
            continue;
        }
        // As long as the whole copy, so not cut off: a document the user may count on.
        let whole = match (Stamp::at(&half.path), Stamp::at(&half.hidden)) {
            (Ok(half), Ok(hidden)) => half.size == hidden.size,
            _ => false,
        };
        let filled = db.finished_form_at(&half.hidden.to_string_lossy())?;
        let checked = if whole {
            if filled.as_ref().is_some_and(|form| form.is_at(&half.path)) {
                saved_forms.push(half.hidden.clone());
            }
            Err(Removal::NotOurs)
        } else {
            check_half_written(&half.hidden, &half.path, half.ino)
        };
        let removed = match checked {
            Ok(stamp) => {
                let Some(original) = db.original_of(&half.hidden.to_string_lossy())? else {
                    continue;
                };
                if let Some(lost) = lost_original(db, original, &half.hidden, true)? {
                    kept.push(KeptCopy {
                        cut_off: Some(half.path),
                        filled: filled.is_some(),
                        ..lost
                    });
                    continue;
                }
                remove_checked(&half.path, &stamp)
            }
            Err(removal) => removal,
        };
        if !matches!(removed, Removal::CannotTell) {
            db.forget_unfinished(&half.path.to_string_lossy())?;
        }
    }

    let half_written = db.half_written_copies()?;
    for path in db.unfinished_copies()? {
        let still_needed = half_written.iter().any(|half| half.hidden == path);
        if still_needed || !may_clean(db, &path, roots)? {
            continue;
        }
        match index::open_no_follow(&path) {
            Ok(file) => {
                let is_file = file.metadata().is_ok_and(|meta| meta.is_file());
                if !is_file || file.try_lock().is_err() {
                    continue;
                }
                let path_text = path.to_string_lossy();
                let lost = match (
                    db.original_of(&path_text)?,
                    db.finished_form_at(&path_text)?,
                ) {
                    (None, _) => None,
                    (Some(original), None) => lost_original(db, original, &path, false)?,
                    (Some(original), Some(form)) => {
                        // The user may have edited it since: the footer told them where it is.
                        let is_saved = saved_forms.contains(&path) && form.is_at(&path);
                        let not_needed = is_saved || form.is_cut_off_at(&path);
                        (!not_needed).then(|| KeptCopy {
                            original,
                            is_pack_pdf: false,
                            hidden: path.clone(),
                            cut_off: None,
                            filled: true,
                        })
                    }
                };
                match lost {
                    Some(lost) => kept.push(lost),
                    None => discard_hidden(db, &Hidden { path, file }),
                }
            }
            Err(err) if is_gone(&err, &path) => db.forget_unfinished(&path.to_string_lossy())?,
            Err(_) => {}
        }
    }
    Ok(kept)
}

/// What to keep and report if a document may be lost without `hidden`. `original` is the file
/// it was copied from, or empty if the app made the bytes itself.
fn lost_original(
    db: &IndexDb,
    original: PathBuf,
    hidden: &Path,
    whole: bool,
) -> Result<Option<KeptCopy>, DbError> {
    let originals = db.originals_of_unfinished(&hidden.to_string_lossy())?;
    let is_pack_pdf = !originals.is_empty();
    let lost = if is_pack_pdf {
        lost_from_pdf(originals, hidden)
    } else {
        (!original_has(&original, hidden, whole)).then_some(original)
    };
    Ok(lost.map(|original| KeptCopy {
        original,
        is_pack_pdf,
        hidden: hidden.to_path_buf(),
        cut_off: None,
        filled: false,
    }))
}

/// The first document of the pack PDF at `hidden` that is not as it was when it went in. An
/// empty PDF holds none yet.
fn lost_from_pdf(originals: Vec<Original>, hidden: &Path) -> Option<PathBuf> {
    let pdf = Stamp::at(hidden).ok();
    if pdf.is_some_and(|pdf| pdf.size == 0) {
        return None;
    }
    let is_lost = |original: &Original| match pdf {
        Some(pdf) => check_source(&original.path, &original.hash, pdf.id).is_err(),
        None => true,
    };
    originals.into_iter().find(is_lost).map(|lost| lost.path)
}

impl Finished {
    fn is_at(&self, path: &Path) -> bool {
        index::hash_file(path).is_ok_and(|file| file.hash == self.hash)
    }

    /// Only true if it is certain: shorter than it should be, and without the end of a PDF.
    fn is_cut_off_at(&self, path: &Path) -> bool {
        const END: &[u8] = b"%%EOF";
        let last_kilobyte = || -> io::Result<Vec<u8>> {
            let mut file = index::open_no_follow(path)?;
            let start = file.metadata()?.len().saturating_sub(1024);
            file.seek(io::SeekFrom::Start(start))?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        Stamp::at(path).is_ok_and(|now| now.size < self.size)
            && last_kilobyte().is_ok_and(|end| !end.windows(END.len()).any(|bytes| bytes == END))
    }
}

/// True if nothing is lost without `hidden`: `original` still holds all its bytes, and no
/// others if the copy was `whole`. Also true for an empty file and for bytes the app made.
fn original_has(original: &Path, hidden: &Path, whole: bool) -> bool {
    let Ok(copy) = Stamp::at(hidden) else {
        return false;
    };
    if original.as_os_str().is_empty() || copy.size == 0 {
        return true;
    }
    // The last check is for an original saved again while it was being compared.
    Stamp::at(original).is_ok_and(|stamp| {
        stamp.id != copy.id
            && (!whole || stamp.size == copy.size)
            && is_start_of(hidden, original).unwrap_or(false)
            && stamp.still_at(original)
    })
}

/// Inside the added `roots`, or directly in the folder the user picked for the Apply that was
/// writing it. A folder swapped for a link to elsewhere is not ours.
fn may_clean(db: &IndexDb, path: &Path, roots: &[PathBuf]) -> Result<bool, DbError> {
    let now = resolve_folder(path);
    if inside(&now, roots) {
        return Ok(true);
    }
    let picked = db.apply_folder_of(&path.to_string_lossy())?;
    Ok(picked.is_some() && now.parent() == picked.as_deref())
}

/// Removes a copy's hidden file, if it is still there, and its log row. The row stays while
/// the file may still be there (its disk was ejected), so the next start tries again.
fn discard_hidden(db: &IndexDb, hidden: &Hidden) {
    // Still needed to tell whether a half-written file is ours.
    let needed = match db.half_written_copies() {
        Ok(half_written) => half_written.iter().any(|half| half.hidden == hidden.path),
        Err(_) => true,
    };
    if needed {
        return;
    }
    let gone = match (Stamp::at(&hidden.path), file_id(&hidden.file)) {
        (Ok(stamp), Ok(id)) if stamp.id == id => fs::remove_file(&hidden.path).is_ok(),
        (Err(err), _) => is_gone(&err, &hidden.path),
        _ => false,
    };
    if gone {
        let _ = db.forget_unfinished(&hidden.path.to_string_lossy());
    }
}

/// The file is not there although its folder is. With the folder gone too, its disk may
/// only be ejected.
fn is_gone(err: &io::Error, path: &Path) -> bool {
    err.kind() == io::ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir)
}

enum Removal {
    /// Removed, or it was not there any more.
    Gone,
    /// Another file, or one with bytes we did not write: kept.
    NotOurs,
    /// It could not be checked or removed: kept.
    CannotTell,
}

/// Removes the half-written copy at `to`, if it is surely ours.
fn remove_half_written(hidden: &Path, to: &Path, ino: u64) -> Removal {
    match check_half_written(hidden, to, ino) {
        Ok(stamp) => remove_checked(to, &stamp),
        Err(removal) => removal,
    }
}

/// Checks that the file at `to` is ours. The inode is not enough: these disks give a new
/// file the number of a deleted one. So every byte in it must also be from the hidden copy.
fn check_half_written(hidden: &Path, to: &Path, ino: u64) -> Result<Stamp, Removal> {
    let stamp = match Stamp::at(to) {
        Ok(stamp) => stamp,
        Err(err) if is_gone(&err, to) => return Err(Removal::Gone),
        Err(_) => return Err(Removal::CannotTell),
    };
    if stamp.id.1 != ino {
        return Err(Removal::NotOurs);
    }
    match is_start_of(to, hidden) {
        Ok(true) => Ok(stamp),
        Ok(false) => Err(Removal::NotOurs),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Err(Removal::NotOurs),
        Err(_) => Err(Removal::CannotTell),
    }
}

fn remove_checked(to: &Path, stamp: &Stamp) -> Removal {
    // Saved again while it was being compared.
    if !stamp.still_at(to) {
        return Removal::NotOurs;
    }
    match fs::remove_file(to) {
        Ok(()) => Removal::Gone,
        Err(_) => Removal::CannotTell,
    }
}

/// True if `whole` begins with exactly the bytes in `part`.
fn is_start_of(part: &Path, whole: &Path) -> io::Result<bool> {
    let mut part = BufReader::with_capacity(64 * 1024, index::open_no_follow(part)?);
    let mut whole = BufReader::with_capacity(64 * 1024, index::open_no_follow(whole)?);
    loop {
        let bytes = part.fill_buf()?;
        if bytes.is_empty() {
            return Ok(true);
        }
        let mut same = vec![0; bytes.len()];
        match whole.read_exact(&mut same) {
            Ok(()) if same == bytes => {}
            Ok(()) => return Ok(false),
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(err) => return Err(err),
        }
        let read = bytes.len();
        part.consume(read);
    }
}
