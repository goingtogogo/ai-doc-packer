//! Apply and undo (spec §7.7, ADR 0004): copy a plan's files into a target folder under
//! numbered names, write a `README.txt` checklist, and log every created file with its
//! hash so an undo can remove exactly those files again.
//!
//! The safety rules, in one place:
//! - Sources are only ever read. Nothing here moves, renames, deletes or writes them.
//! - Every new file is opened with `create_new`, so an existing file is never
//!   overwritten: on a clash the name gets a suffix (`01-passport-2.pdf`).
//! - Undo deletes only files this apply logged, and only if the file is still the same
//!   one (device and inode) with the same hash, and its source still holds those bytes.
//!   Anything else is kept and reported, and one failed delete never stops the undo.
//!   Folders are never removed.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::db::{DbError, IndexDb, LoggedFile, LoggedFileState};
use crate::index;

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
const MAX_SUFFIX: u32 = 999;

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

/// Remove the files operation `operation_id` created, where they are unchanged.
///
/// Safe to call again: files already removed or missing are skipped, and kept files are
/// checked again.
pub fn undo(db: &IndexDb, operation_id: i64) -> Result<UndoReport, ApplyError> {
    let files = db
        .operation_files(operation_id)?
        .ok_or(ApplyError::UnknownOperation(operation_id))?;

    let mut report = UndoReport::default();
    for file in files {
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
        // The check above and this delete are two steps, so an edit landing between them
        // would be lost. Accepted and recorded in ADR 0004: closing the gap needs OS file
        // locks, and the window is a few microseconds on a copy we made.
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
    if let Some(source) = &file.source {
        let source_ok = matches!(index::hash_file(source), Ok(found) if found.hash == file.hash);
        if !source_ok {
            return Ok(Some(KeepReason::SourceGone));
        }
    }
    Ok(None)
}

/// The device and inode of an open file: which file it is, not what it holds.
#[cfg(unix)]
fn file_id(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

/// Non-unix builds (none ship yet) have no inode; the hash check still applies.
#[cfg(not(unix))]
fn file_id(_file: &File) -> io::Result<(u64, u64)> {
    Ok((0, 0))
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

/// Create `stem.ext` in `dir`, or `stem-2.ext`, `stem-3.ext`, ... if it exists.
/// `create_new` makes the "does it exist" check and the create one step, so a file that
/// appears in between is still never overwritten.
fn create_new_with_suffix(
    dir: &Path,
    stem: &str,
    ext: &str,
) -> Result<(PathBuf, File), ApplyError> {
    for n in 1..=MAX_SUFFIX {
        let name = match (n, ext.is_empty()) {
            (1, true) => stem.to_string(),
            (1, false) => format!("{stem}.{ext}"),
            (_, true) => format!("{stem}-{n}"),
            (_, false) => format!("{stem}-{n}.{ext}"),
        };
        let path = dir.join(name);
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

/// Copy `source` into `dest`, hashing the bytes as they are written, so the logged hash
/// is exactly what landed in the copy.
fn copy_and_hash(source: &Path, dest: &mut File) -> Result<String, ApplyError> {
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

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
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
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write(path: &Path, content: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn item(source: &Path, name: &str, label: &str) -> PlanItem {
        PlanItem {
            source: source.to_path_buf(),
            name: name.into(),
            label: label.into(),
        }
    }

    fn plan(items: Vec<PlanItem>) -> ApplyPlan {
        ApplyPlan {
            title: "UK visa application".into(),
            items,
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn hash_of(path: &Path) -> String {
        index::hash_file(path).unwrap().hash
    }

    /// Two sources in `docs/`, a database, and an `out/` target that does not exist yet.
    struct Setup {
        _dir: TempDir,
        docs: PathBuf,
        out: PathBuf,
        passport: PathBuf,
        p60: PathBuf,
        db: IndexDb,
    }

    fn setup() -> Setup {
        let dir = TempDir::new().unwrap();
        // Canonical, so paths compare equal to the ones apply logs (macOS /var -> /private/var).
        let root = dir.path().canonicalize().unwrap();
        let docs = root.join("docs");
        let passport = docs.join("scan 0012.PDF");
        let p60 = docs.join("p60.pdf");
        write(&passport, b"passport bytes");
        write(&p60, b"p60 bytes");
        Setup {
            docs,
            out: root.join("out"),
            passport,
            p60,
            db: IndexDb::open_in_memory().unwrap(),
            _dir: dir,
        }
    }

    impl Setup {
        fn plan(&self) -> ApplyPlan {
            plan(vec![
                item(&self.passport, "passport", "Passport"),
                item(&self.p60, "P60 2025/26", "P60 for the latest tax year"),
            ])
        }
    }

    #[test]
    fn apply_copies_with_numbered_names_and_writes_a_checklist() {
        let s = setup();

        let report = apply(&s.db, &s.plan(), &s.out).unwrap();

        assert_eq!(
            names(&s.out),
            ["01-passport.pdf", "02-p60-2025-26.pdf", "README.txt"]
        );
        assert_eq!(
            fs::read(s.out.join("01-passport.pdf")).unwrap(),
            b"passport bytes"
        );
        let readme = fs::read_to_string(s.out.join("README.txt")).unwrap();
        assert!(readme.starts_with("UK visa application\n"));
        assert!(readme.contains("[x] 01-passport.pdf  Passport\n"));
        assert!(readme.contains("[x] 02-p60-2025-26.pdf  P60 for the latest tax year\n"));

        // The report and the log agree, with the hash of what was written.
        assert_eq!(report.files.len(), 3);
        assert_eq!(
            report.files[0].source.as_deref(),
            Some(s.passport.as_path())
        );
        assert_eq!(report.files[2].source, None);
        let logged = s.db.operation_files(report.operation_id).unwrap().unwrap();
        assert_eq!(logged.len(), 3);
        for (file, log) in report.files.iter().zip(&logged) {
            assert_eq!(file.path, log.path);
            assert_eq!(file.hash, log.hash);
            assert_eq!(hash_of(&file.path), log.hash);
        }
    }

    #[test]
    fn apply_leaves_sources_untouched() {
        let s = setup();
        let before = (hash_of(&s.passport), hash_of(&s.p60));

        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        undo(&s.db, report.operation_id).unwrap();

        assert_eq!(names(&s.docs), ["p60.pdf", "scan 0012.PDF"]);
        assert_eq!((hash_of(&s.passport), hash_of(&s.p60)), before);
    }

    #[test]
    fn a_name_clash_gets_a_suffix_and_the_existing_file_is_not_overwritten() {
        let s = setup();
        write(&s.out.join("01-passport.pdf"), b"user's own file");
        write(&s.out.join("README.txt"), b"user's notes");

        let report = apply(&s.db, &s.plan(), &s.out).unwrap();

        assert_eq!(
            names(&s.out),
            [
                "01-passport-2.pdf",
                "01-passport.pdf",
                "02-p60-2025-26.pdf",
                "README-2.txt",
                "README.txt"
            ]
        );
        assert_eq!(
            fs::read(s.out.join("01-passport.pdf")).unwrap(),
            b"user's own file"
        );
        assert_eq!(fs::read(s.out.join("README.txt")).unwrap(), b"user's notes");
        // The checklist names the copy as it was actually written.
        let readme = fs::read_to_string(s.out.join("README-2.txt")).unwrap();
        assert!(readme.contains("[x] 01-passport-2.pdf  Passport\n"));

        // Undo removes the suffixed copies only.
        undo(&s.db, report.operation_id).unwrap();
        assert_eq!(names(&s.out), ["01-passport.pdf", "README.txt"]);
    }

    #[test]
    fn applying_twice_into_one_folder_never_overwrites_the_first_copies() {
        let s = setup();
        apply(&s.db, &s.plan(), &s.out).unwrap();
        apply(&s.db, &s.plan(), &s.out).unwrap();

        assert_eq!(names(&s.out).len(), 6);
        assert!(s.out.join("02-p60-2025-26-2.pdf").exists());
    }

    #[test]
    fn undo_removes_every_created_file_and_keeps_the_folder() {
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();

        let undone = undo(&s.db, report.operation_id).unwrap();

        assert_eq!(undone.removed.len(), 3);
        assert!(undone.kept.is_empty() && undone.missing.is_empty());
        assert!(names(&s.out).is_empty());
        assert!(s.out.is_dir());
    }

    #[test]
    fn undo_after_a_user_edit_keeps_the_changed_file_and_reports_it() {
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        let edited = s.out.join("01-passport.pdf");
        fs::write(&edited, b"annotated by the user").unwrap();

        let undone = undo(&s.db, report.operation_id).unwrap();

        assert_eq!(
            undone.kept,
            [KeptFile {
                path: edited.clone(),
                reason: KeepReason::Changed
            }]
        );
        assert_eq!(undone.removed.len(), 2);
        assert_eq!(fs::read(&edited).unwrap(), b"annotated by the user");
        assert_eq!(names(&s.out), ["01-passport.pdf"]);
    }

    #[test]
    fn undo_twice_removes_nothing_more_and_reports_the_earlier_undo() {
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        undo(&s.db, report.operation_id).unwrap();
        // The user puts a file with the same name back; the second undo must not touch it,
        // even though it holds the very bytes the apply wrote.
        fs::write(s.out.join("01-passport.pdf"), b"passport bytes").unwrap();

        let again = undo(&s.db, report.operation_id).unwrap();

        assert!(again.removed.is_empty() && again.kept.is_empty() && again.missing.is_empty());
        assert_eq!(again.already_undone, 3);
        assert_eq!(names(&s.out), ["01-passport.pdf"]);
    }

    #[test]
    fn undo_again_removes_a_kept_file_once_the_user_changes_it_back() {
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        let copy = s.out.join("01-passport.pdf");
        fs::write(&copy, b"edited").unwrap();
        undo(&s.db, report.operation_id).unwrap();
        fs::write(&copy, b"passport bytes").unwrap();

        let again = undo(&s.db, report.operation_id).unwrap();

        assert_eq!(again.removed, [copy]);
        assert_eq!(again.already_undone, 2);
    }

    #[test]
    fn undo_reports_a_file_the_user_already_deleted() {
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        let readme = s.out.join("README.txt");
        fs::remove_file(&readme).unwrap();

        let undone = undo(&s.db, report.operation_id).unwrap();

        assert_eq!(undone.missing, [readme]);
        assert_eq!(undone.removed.len(), 2);
    }

    #[test]
    fn undo_keeps_a_file_a_later_apply_created_at_the_same_path() {
        let s = setup();
        let first = apply(&s.db, &s.plan(), &s.out).unwrap();
        let copy = s.out.join("01-passport.pdf");
        // The first undo keeps the edited copy; the user then deletes it, and a second
        // apply writes the same bytes to the same path.
        fs::write(&copy, b"edited").unwrap();
        undo(&s.db, first.operation_id).unwrap();
        fs::remove_file(&copy).unwrap();
        let second = apply(&s.db, &s.plan(), &s.out).unwrap();
        assert_eq!(second.files[0].path, copy);

        let again = undo(&s.db, first.operation_id).unwrap();

        assert_eq!(again.kept[0].reason, KeepReason::UsedByLaterApply);
        assert!(copy.exists());
        // The later apply's own undo still removes it.
        let undone = undo(&s.db, second.operation_id).unwrap();
        assert!(undone.removed.contains(&copy));
    }

    #[cfg(unix)]
    #[test]
    fn undo_keeps_a_copy_the_user_swapped_for_a_symlink() {
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        let copy = s.out.join("01-passport.pdf");
        fs::remove_file(&copy).unwrap();
        // The link points at a file with the very bytes the apply wrote.
        std::os::unix::fs::symlink(&s.passport, &copy).unwrap();

        let undone = undo(&s.db, report.operation_id).unwrap();

        assert_eq!(undone.kept[0].reason, KeepReason::Unreadable);
        assert!(fs::symlink_metadata(&copy).is_ok());
        assert!(s.passport.exists());
    }

    #[test]
    fn undo_keeps_identical_bytes_rewritten_at_the_same_path() {
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        let copy = s.out.join("01-passport.pdf");
        // Another program writes the same bytes to a new file and moves it into place:
        // same path, same hash, but not the file the apply made.
        let other = s.out.join("other.tmp");
        fs::write(&other, b"passport bytes").unwrap();
        fs::rename(&other, &copy).unwrap();

        let undone = undo(&s.db, report.operation_id).unwrap();

        assert_eq!(
            undone.kept,
            [KeptFile {
                path: copy.clone(),
                reason: KeepReason::Replaced
            }]
        );
        assert_eq!(fs::read(&copy).unwrap(), b"passport bytes");
    }

    #[test]
    fn undo_keeps_a_copy_whose_source_is_gone_or_changed() {
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        // Synthetic temp files only: the "user" deletes one source and edits the other.
        fs::remove_file(&s.passport).unwrap();
        fs::write(&s.p60, b"a newer p60").unwrap();

        let undone = undo(&s.db, report.operation_id).unwrap();

        let reasons: Vec<KeepReason> = undone.kept.iter().map(|k| k.reason).collect();
        assert_eq!(reasons, [KeepReason::SourceGone, KeepReason::SourceGone]);
        assert_eq!(undone.removed, [s.out.join("README.txt")]);
        assert_eq!(names(&s.out), ["01-passport.pdf", "02-p60-2025-26.pdf"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_removed_is_kept_and_undo_goes_on() {
        use std::os::unix::fs::PermissionsExt;
        let s = setup();
        let report = apply(&s.db, &s.plan(), &s.out).unwrap();
        // A read-only folder: its files can be read but not deleted.
        fs::set_permissions(&s.out, fs::Permissions::from_mode(0o555)).unwrap();

        let undone = undo(&s.db, report.operation_id);
        // Restore before asserting, so a failure still lets TempDir clean up.
        fs::set_permissions(&s.out, fs::Permissions::from_mode(0o755)).unwrap();
        let undone = undone.unwrap();

        assert_eq!(undone.kept.len(), 3);
        assert!(
            undone
                .kept
                .iter()
                .all(|k| k.reason == KeepReason::CouldNotRemove)
        );
        assert_eq!(names(&s.out).len(), 3);
        // Once the folder is writable again, a second undo finishes the job.
        let again = undo(&s.db, report.operation_id).unwrap();
        assert_eq!(again.removed.len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_at_the_destination_name_is_never_followed_or_replaced() {
        let s = setup();
        fs::create_dir_all(&s.out).unwrap();
        let decoy = s.docs.join("decoy.pdf");
        write(&decoy, b"decoy");
        let link = s.out.join("01-passport.pdf");
        std::os::unix::fs::symlink(&decoy, &link).unwrap();
        // A dangling link too: `create_new` must not create its target.
        let dangling = s.out.join("02-p60-2025-26.pdf");
        let nowhere = s.docs.join("nowhere.pdf");
        std::os::unix::fs::symlink(&nowhere, &dangling).unwrap();

        let report = apply(&s.db, &s.plan(), &s.out).unwrap();

        assert_eq!(report.files[0].path, s.out.join("01-passport-2.pdf"));
        assert_eq!(report.files[1].path, s.out.join("02-p60-2025-26-2.pdf"));
        assert_eq!(fs::read(&decoy).unwrap(), b"decoy");
        assert!(!nowhere.exists());
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        undo(&s.db, report.operation_id).unwrap();
        assert_eq!(fs::read(&decoy).unwrap(), b"decoy");
        assert!(fs::symlink_metadata(&link).is_ok());
    }

    #[test]
    fn a_target_that_is_the_source_folder_copies_beside_the_originals() {
        let s = setup();
        // A source already carries the name the copy would get.
        let named = s.docs.join("01-passport.pdf");
        write(&named, b"already numbered");
        let before: Vec<String> = [&named, &s.p60].iter().map(|p| hash_of(p)).collect();
        let plan = plan(vec![
            item(&named, "passport", "Passport"),
            item(&s.p60, "p60", "P60"),
        ]);

        let report = apply(&s.db, &plan, &s.docs).unwrap();

        assert_eq!(report.files[0].path, s.docs.join("01-passport-2.pdf"));
        assert_eq!(
            fs::read(s.docs.join("01-passport-2.pdf")).unwrap(),
            b"already numbered"
        );

        undo(&s.db, report.operation_id).unwrap();

        assert_eq!(
            names(&s.docs),
            ["01-passport.pdf", "p60.pdf", "scan 0012.PDF"]
        );
        let after: Vec<String> = [&named, &s.p60].iter().map(|p| hash_of(p)).collect();
        assert_eq!(after, before);
    }

    #[test]
    fn a_target_inside_a_source_folder_works_and_undo_spares_the_sources() {
        let s = setup();
        let target = s.docs.join("visa pack");

        let report = apply(&s.db, &s.plan(), &target).unwrap();
        assert_eq!(names(&target).len(), 3);

        undo(&s.db, report.operation_id).unwrap();

        assert!(names(&target).is_empty());
        assert_eq!(names(&s.docs), ["p60.pdf", "scan 0012.PDF", "visa pack"]);
    }

    #[test]
    fn a_missing_source_is_refused_before_anything_is_copied() {
        let s = setup();
        let mut plan = s.plan();
        plan.items
            .push(item(&s.docs.join("gone.pdf"), "gone", "Gone"));

        let err = apply(&s.db, &plan, &s.out).unwrap_err();

        assert!(matches!(err, ApplyError::BadSource { .. }));
        assert!(!s.out.exists());
    }

    #[test]
    fn a_failure_part_way_is_logged_so_undo_removes_what_was_copied() {
        let s = setup();
        // The second item's name has no free slot left: every suffix is taken.
        fs::create_dir_all(&s.out).unwrap();
        write(&s.out.join("02-p60.pdf"), b"x");
        for n in 2..=MAX_SUFFIX {
            write(&s.out.join(format!("02-p60-{n}.pdf")), b"x");
        }
        let plan = plan(vec![
            item(&s.passport, "passport", "Passport"),
            item(&s.p60, "p60", "P60"),
        ]);

        let err = apply(&s.db, &plan, &s.out).unwrap_err();

        let ApplyError::Incomplete {
            operation_id,
            cause,
        } = err
        else {
            panic!("expected Incomplete, got {err:?}");
        };
        assert!(matches!(*cause, ApplyError::NoFreeName { .. }));
        assert!(s.out.join("01-passport.pdf").exists());
        let undone = undo(&s.db, operation_id).unwrap();
        assert_eq!(undone.removed, [s.out.join("01-passport.pdf")]);
        assert!(!s.out.join("01-passport.pdf").exists());
    }

    #[test]
    fn undo_of_an_unknown_operation_is_an_error() {
        let db = IndexDb::open_in_memory().unwrap();
        assert!(matches!(
            undo(&db, 42),
            Err(ApplyError::UnknownOperation(42))
        ));
    }

    #[test]
    fn slug_keeps_letters_and_digits_and_joins_the_rest_with_dashes() {
        assert_eq!(slug("P60 2025/26"), "p60-2025-26");
        assert_eq!(slug("  Bank statement — March  "), "bank-statement-march");
        assert_eq!(slug("ÄÖ"), "document");
        assert_eq!(slug(""), "document");
    }

    #[test]
    fn extension_is_lower_cased_and_dropped_when_odd() {
        assert_eq!(extension(Path::new("/a/Scan.PDF")), "pdf");
        assert_eq!(extension(Path::new("/a/noext")), "");
        assert_eq!(extension(Path::new("/a/b.p d f")), "");
    }

    #[test]
    fn a_source_without_an_extension_is_copied_without_one() {
        let s = setup();
        let bare = s.docs.join("letter");
        write(&bare, b"letter");

        apply(&s.db, &plan(vec![item(&bare, "letter", "Letter")]), &s.out).unwrap();

        assert_eq!(names(&s.out), ["01-letter", "README.txt"]);
    }
}
