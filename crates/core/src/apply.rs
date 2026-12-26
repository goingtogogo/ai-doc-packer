//! Apply and undo (spec §7.7, ADR 0004). Sources are only read; new files use `create_new`
//! so nothing is overwritten; undo deletes only unchanged files this apply logged.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::db::{DbError, IndexDb, LoggedFile, LoggedFileState};
use crate::index::{self, file_name};

/// The documents to copy, in order. The planner (spec §7.4) will build this; until then
/// callers fill it in by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyPlan {
    /// The first line of `README.txt`, e.g. "UK visa application".
    pub title: String,
    pub items: Vec<PlanItem>,
}

/// One document to copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    /// The user's file. Only read.
    pub source: PathBuf,
    /// The name part of the copy, e.g. "passport" or "p60 2025-26". It is made safe for
    /// a filename and numbered: the first item becomes `01-passport.pdf`.
    pub name: String,
    /// The checklist line in `README.txt`, e.g. "Passport".
    pub label: String,
}

/// One file an apply created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedFile {
    pub path: PathBuf,
    /// The file it was copied from; `None` for `README.txt`.
    pub source: Option<PathBuf>,
    /// BLAKE3 hex digest of the bytes written.
    pub hash: String,
}

/// What [`apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// Pass this to [`undo`].
    pub operation_id: i64,
    /// The copies in plan order, then `README.txt`.
    pub files: Vec<CreatedFile>,
}

/// What [`undo`] did with each file the apply created.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UndoReport {
    /// Deleted: the hash still matched.
    pub removed: Vec<PathBuf>,
    /// Already gone when undo looked (the user deleted or moved it).
    pub missing: Vec<PathBuf>,
    /// Left in place, with the reason. A later undo of the same operation looks at these
    /// again, so a file the user changed back can still be removed.
    pub kept: Vec<KeptFile>,
    /// Files an earlier undo already removed or found missing; not looked at again.
    pub already_undone: usize,
}

/// A file undo left in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptFile {
    pub path: PathBuf,
    pub reason: KeepReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepReason {
    /// Its content no longer matches what the apply wrote: the user edited it.
    Changed,
    /// A different file now sits at the path (another device or inode), even if its bytes
    /// match: the user or another program put it there, so it is not ours to delete.
    Replaced,
    /// A later apply created a file at the same path, so the file there is not ours.
    UsedByLaterApply,
    /// It could not be read to check its hash (no permission, or now a symlink).
    Unreadable,
    /// The file it was copied from is gone or has changed, so this copy may be the last
    /// one of that document. Undo never removes it (spec §7.7, ADR 0004).
    SourceGone,
    /// The user moved or renamed it in the file list, so it is theirs now (ADR 0009).
    MovedByYou,
    /// It matched, but deleting it failed (for example a read-only folder). Undo went on
    /// with the other files; a later undo tries again.
    CouldNotRemove,
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error(transparent)]
    Db(#[from] DbError),
    /// Paths are stored as text in the operations log; refuse before copying anything.
    #[error("path is not valid UTF-8: {}", path.display())]
    NotUtf8 { path: PathBuf },
    /// Checked before anything is copied, so a missing source leaves nothing behind.
    #[error("source is not a readable file: {}", path.display())]
    BadSource { path: PathBuf },
    #[error("I/O error at {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    /// Every name from `-2` up to the limit was taken. Not expected in practice.
    #[error("no free name for {} in the target folder", name)]
    NoFreeName { name: String },
    /// The apply failed after it had started copying. Every file it created is logged
    /// under `operation_id`, so `undo(operation_id)` removes them.
    #[error("apply stopped part-way; undo operation {operation_id} to remove its copies: {cause}")]
    Incomplete {
        operation_id: i64,
        cause: Box<ApplyError>,
    },
    #[error("no apply operation with id {0}")]
    UnknownOperation(i64),
}

/// How many suffixes to try on a name clash before giving up.
pub(crate) const MAX_SUFFIX: u32 = 999;

/// Copy every item of `plan` into `target_dir` (created if needed) and write
/// `README.txt`. See the module docs for the safety rules.
pub fn apply(db: &IndexDb, plan: &ApplyPlan, target_dir: &Path) -> Result<ApplyReport, ApplyError> {
    // Everything that can be checked up front is, so a bad plan copies nothing.
    for item in &plan.items {
        check_source(&item.source)?;
    }
    fs::create_dir_all(target_dir).map_err(|source| ApplyError::Io {
        path: target_dir.to_path_buf(),
        source,
    })?;
    // Absolute and without `..`, so the log names the files the same way from any
    // working directory.
    let target_dir = target_dir.canonicalize().map_err(|source| ApplyError::Io {
        path: target_dir.to_path_buf(),
        source,
    })?;
    let target_text = utf8(&target_dir)?.to_owned();

    let operation_id = db.start_apply(&target_text)?;
    let mut files = Vec::new();
    match copy_all(db, operation_id, plan, &target_dir, &mut files) {
        Ok(()) => Ok(ApplyReport {
            operation_id,
            files,
        }),
        Err(cause) => Err(ApplyError::Incomplete {
            operation_id,
            cause: Box::new(cause),
        }),
    }
}

/// The part of [`apply`] that creates files. Each file is logged as soon as it exists.
fn copy_all(
    db: &IndexDb,
    operation_id: i64,
    plan: &ApplyPlan,
    target_dir: &Path,
    files: &mut Vec<CreatedFile>,
) -> Result<(), ApplyError> {
    // (file name, label) for the checklist, in plan order.
    let mut checklist = Vec::new();

    for (index, item) in plan.items.iter().enumerate() {
        let stem = format!("{:02}-{}", index + 1, slug(&item.name));
        let ext = extension(&item.source);
        let (path, mut dest) = create_new_with_suffix(target_dir, &stem, &ext)?;
        let copied = copy_and_hash(&item.source, &mut dest).and_then(|hash| {
            let id = file_id(&dest).map_err(|source| ApplyError::Io {
                path: path.clone(),
                source,
            })?;
            Ok((hash, id))
        });
        let (hash, id) = match copied {
            Ok(copied) => copied,
            Err(err) => {
                // A half-written copy we made a moment ago with `create_new`: it is ours,
                // has no valid hash to log, and must not be left behind unlogged.
                let _ = fs::remove_file(&path);
                return Err(err);
            }
        };
        record(db, operation_id, &path, Some(&item.source), hash, id, files)?;
        checklist.push((file_name(&path), item.label.clone()));
    }

    let readme = readme_text(&plan.title, &checklist);
    let (path, mut dest) = create_new_with_suffix(target_dir, "README", "txt")?;
    let id = match dest
        .write_all(readme.as_bytes())
        .and_then(|()| file_id(&dest))
    {
        Ok(id) => id,
        Err(source) => {
            let _ = fs::remove_file(&path);
            return Err(ApplyError::Io { path, source });
        }
    };
    let hash = blake3::hash(readme.as_bytes()).to_hex().to_string();
    record(db, operation_id, &path, None, hash, id, files)
}

/// Log a created file and add it to the report. If the log write fails the file is
/// removed again, so no file we made is ever left unlogged.
fn record(
    db: &IndexDb,
    operation_id: i64,
    path: &Path,
    source: Option<&Path>,
    hash: String,
    id: (u64, u64),
    files: &mut Vec<CreatedFile>,
) -> Result<(), ApplyError> {
    // Both were checked for UTF-8 before the apply started.
    let source_text = source.map(|s| s.to_string_lossy());
    let logged = db.log_created_file(
        operation_id,
        &path.to_string_lossy(),
        source_text.as_deref(),
        &hash,
        id,
    );
    if let Err(err) = logged {
        let _ = fs::remove_file(path);
        return Err(err.into());
    }
    files.push(CreatedFile {
        path: path.to_path_buf(),
        source: source.map(Path::to_path_buf),
        hash,
    });
    Ok(())
}

/// Remove the files `operation_id` created, where unchanged. Safe to call again: removed
/// files are skipped and kept ones checked again.
pub fn undo(db: &IndexDb, operation_id: i64) -> Result<UndoReport, ApplyError> {
    let files = db
        .operation_files(operation_id)?
        .ok_or(ApplyError::UnknownOperation(operation_id))?;

    let mut report = UndoReport::default();
    for file in files {
        if file.state == LoggedFileState::Moved {
            report.kept.push(KeptFile {
                path: file.path,
                reason: KeepReason::MovedByYou,
            });
            continue;
        }
        if file.state != LoggedFileState::Created {
            report.already_undone += 1;
            continue;
        }
        let path_text = file.path.to_string_lossy();
        if db.path_owned_by_later_apply(operation_id, &path_text)? {
            report.kept.push(KeptFile {
                path: file.path,
                reason: KeepReason::UsedByLaterApply,
            });
            continue;
        }
        let reason = match keep_reason(&file) {
            Ok(reason) => reason,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                db.set_file_state(operation_id, &path_text, LoggedFileState::Missing)?;
                report.missing.push(file.path);
                continue;
            }
            // `open_no_follow` refuses a symlink, so a file swapped for a link lands here
            // and is kept, never followed.
            Err(_) => Some(KeepReason::Unreadable),
        };
        if let Some(reason) = reason {
            report.kept.push(KeptFile {
                path: file.path,
                reason,
            });
            continue;
        }
        // An edit between the check and this delete would be lost. Accepted in ADR 0004: closing
        // the gap needs OS file locks, for a microsecond window on our own copy.
        match fs::remove_file(&file.path) {
            Ok(()) => {
                db.set_file_state(operation_id, &path_text, LoggedFileState::Removed)?;
                report.removed.push(file.path);
            }
            // One file that cannot be deleted must not stop the rest of the undo.
            Err(_) => report.kept.push(KeptFile {
                path: file.path,
                reason: KeepReason::CouldNotRemove,
            }),
        }
    }
    Ok(report)
}

/// Why undo must keep `file`, or `None` if it may delete it. An error means the file
/// could not be opened (`NotFound`: it is gone).
fn keep_reason(file: &LoggedFile) -> io::Result<Option<KeepReason>> {
    // Identity and hash come from one open handle, so they describe the same file.
    let mut handle = index::open_no_follow(&file.path)?;
    if file_id(&handle)? != (file.dev, file.ino) {
        return Ok(Some(KeepReason::Replaced));
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(&mut handle)?;
    if hasher.finalize().to_hex().as_str() != file.hash {
        return Ok(Some(KeepReason::Changed));
    }
    // A copy may be deleted only while its source still holds the same bytes, so undo
    // never removes the last copy of a document. The README has no source.
    if let Some(source) = &file.source
        && !source_unchanged(source, &file.hash)
    {
        return Ok(Some(KeepReason::SourceGone));
    }
    Ok(None)
}

/// The device and inode of an open file: which file it is, not what it holds.
#[cfg(unix)]
pub(crate) fn file_id(file: &File) -> io::Result<(u64, u64)> {
    Ok(meta_id(&file.metadata()?))
}

#[cfg(unix)]
pub(crate) fn meta_id(meta: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// Non-unix builds (none ship yet) have no inode; the hash check still applies.
#[cfg(not(unix))]
pub(crate) fn file_id(_file: &File) -> io::Result<(u64, u64)> {
    Ok((0, 0))
}

#[cfg(not(unix))]
pub(crate) fn meta_id(_meta: &fs::Metadata) -> (u64, u64) {
    (0, 0)
}

/// A source must be a plain file (not a folder or symlink) with a UTF-8 path.
fn check_source(path: &Path) -> Result<(), ApplyError> {
    utf8(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        _ => Err(ApplyError::BadSource {
            path: path.to_path_buf(),
        }),
    }
}

fn utf8(path: &Path) -> Result<&str, ApplyError> {
    path.to_str().ok_or_else(|| ApplyError::NotUtf8 {
        path: path.to_path_buf(),
    })
}

/// Create `stem.ext`, or `stem-2.ext`... on a clash. `create_new` makes check and create
/// one step, so a file appearing in between is never overwritten.
pub(crate) fn create_new_with_suffix(
    dir: &Path,
    stem: &str,
    ext: &str,
) -> Result<(PathBuf, File), ApplyError> {
    for n in 1..=MAX_SUFFIX {
        let path = dir.join(suffixed_name(stem, ext, n));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(source) => return Err(ApplyError::Io { path, source }),
        }
    }
    Err(ApplyError::NoFreeName {
        name: stem.to_string(),
    })
}

/// `stem.ext` for the first try, then `stem-2.ext`, `stem-3.ext`...
pub(crate) fn suffixed_name(stem: &str, ext: &str, n: u32) -> String {
    match (n, ext.is_empty()) {
        (1, true) => stem.to_string(),
        (1, false) => format!("{stem}.{ext}"),
        (_, true) => format!("{stem}-{n}"),
        (_, false) => format!("{stem}-{n}.{ext}"),
    }
}

/// Copy `source` into `dest`, hashing the bytes as they are written, so the logged hash
/// is exactly what landed in the copy.
pub(crate) fn copy_and_hash(source: &Path, dest: &mut File) -> Result<String, ApplyError> {
    let io_err = |path: &Path| {
        let path = path.to_path_buf();
        move |source| ApplyError::Io { path, source }
    };
    // Not `fs::copy`: it follows symlinks. This open refuses one swapped in after the check.
    let mut input = index::open_no_follow(source).map_err(io_err(source))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let read = input.read(&mut buf).map_err(io_err(source))?;
        if read == 0 {
            break;
        }
        dest.write_all(&buf[..read]).map_err(io_err(source))?;
        hasher.update(&buf[..read]);
    }
    dest.flush().map_err(io_err(source))?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// A name safe for any filesystem: lower-case ASCII letters and digits, with every other
/// run of characters turned into one `-`. "P60 2025/26" becomes "p60-2025-26".
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "document".to_string()
    } else {
        out.to_string()
    }
}

/// The source's extension, lower-cased, kept only if it is plain ASCII letters and digits.
fn extension(source: &Path) -> String {
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        ext
    } else {
        String::new()
    }
}

/// True while `source` still holds the bytes with `hash`, so a copy of it is not the last.
pub(crate) fn source_unchanged(source: &Path, hash: &str) -> bool {
    matches!(index::hash_file(source), Ok(found) if found.hash == hash)
}

/// The checklist written next to the copies.
fn readme_text(title: &str, checklist: &[(String, String)]) -> String {
    let mut text = format!("{title}\n\n");
    text.push_str("These files are copies. The originals were not changed.\n\n");
    for (name, label) in checklist {
        text.push_str(&format!("[x] {name}  {label}\n"));
    }
    text
}

#[cfg(test)]
mod tests;
