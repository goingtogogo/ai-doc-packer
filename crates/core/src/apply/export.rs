//! Export a pack as one PDF (issue #113): the plan's documents in pack order, no cover page.
//! Logged like an apply, so [`super::undo`] removes it. Fully local: no model sees it.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use super::{ApplyError, ApplyPlan, CreatedFile, check_source, slug, utf8};
use crate::db::{IndexDb, Original};
use crate::extract::FileKind;
use crate::file_actions::{Content, Job, LogAs, SkipReason, make_file};
use crate::index::open_no_follow;

/// What [`export_pdf`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// Pass this to [`super::undo`].
    pub operation_id: i64,
    pub file: CreatedFile,
    pub pages: usize,
    /// The size of the PDF in bytes.
    pub size: u64,
    /// Documents that are not in the PDF.
    pub skipped: Vec<SkippedDocument>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedDocument {
    pub source: PathBuf,
    pub reason: ExportSkip,
}

/// Why a document was left out of the PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportSkip {
    /// Password-protected. We never ask for passwords.
    Locked,
    /// macOS cannot read it as a PDF or an image, or cannot draw one of its pages.
    Unreadable,
    /// A page of it would not look the same in the PDF.
    LooksDifferent,
    /// A tick shows in some apps and not in others, so the PDF could show the wrong one.
    UnclearTick,
    /// The same for the text in a box.
    UnclearText,
    /// It has form boxes that only PDFKit can read, so it can't be told what other apps show.
    Unchecked,
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error(transparent)]
    Apply(#[from] ApplyError),
    #[error("none of the documents can go into the PDF")]
    NothingToExport(Vec<SkippedDocument>),
    #[error("macOS could not build the PDF")]
    MergeFailed,
    #[error("the PDF was not saved: {0}")]
    NotSaved(SkipReason),
    #[error("exporting a PDF is not supported on this platform")]
    NotSupported,
}

/// Joins the documents of `plan` into one new PDF in `target_dir`, named after the pack.
/// Nothing is written until the whole PDF is ready.
pub fn export_pdf(
    db: &IndexDb,
    plan: &ApplyPlan,
    target_dir: &Path,
) -> Result<ExportReport, ExportError> {
    let mut documents = Vec::new();
    let mut originals = Vec::new();
    for item in &plan.items {
        check_source(&item.source)?;
        // The index holds only these kinds, so another one is a file that is not ours to read.
        let kind = FileKind::of(&item.source).ok_or_else(|| ApplyError::BadSource {
            path: item.source.clone(),
        })?;
        let bytes = read_source(&item.source)?;
        originals.push(Original {
            path: item.source.clone(),
            hash: blake3::hash(&bytes).to_hex().to_string(),
        });
        documents.push((kind, bytes));
    }
    let merged = merge(documents)?;
    let mut skipped = Vec::new();
    // From the end, so the positions of the others stay the same.
    for (index, reason) in merged.skipped.into_iter().rev() {
        let source = originals.remove(index).path;
        skipped.insert(0, SkippedDocument { source, reason });
    }
    if merged.pages == 0 {
        return Err(ExportError::NothingToExport(skipped));
    }
    let (operation_id, file) = save(db, &plan.title, target_dir, &merged.bytes, &originals)?;
    Ok(ExportReport {
        operation_id,
        file,
        pages: merged.pages,
        size: merged.bytes.len() as u64,
        skipped,
    })
}

#[cfg(target_os = "macos")]
use super::merge_pdf::merge;

/// Elsewhere there is no PDFKit, so core still builds and the export says so.
#[cfg(not(target_os = "macos"))]
fn merge(_documents: Vec<(FileKind, Vec<u8>)>) -> Result<Merged, ExportError> {
    Err(ExportError::NotSupported)
}

#[cfg(not(target_os = "macos"))]
struct Merged {
    bytes: Vec<u8>,
    pages: usize,
    skipped: Vec<(usize, ExportSkip)>,
}

fn read_source(path: &Path) -> Result<Vec<u8>, ApplyError> {
    let mut bytes = Vec::new();
    open_no_follow(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(|source| ApplyError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(bytes)
}

/// Writes `bytes` as a new, logged file in `target_dir`, which must exist. `originals` are the
/// documents in it.
pub(crate) fn save(
    db: &IndexDb,
    title: &str,
    target_dir: &Path,
    bytes: &[u8],
    originals: &[Original],
) -> Result<(i64, CreatedFile), ExportError> {
    // As in `apply`: the log names the file the same way from any working directory.
    let target_dir = target_dir.canonicalize().map_err(|source| ApplyError::Io {
        path: target_dir.to_path_buf(),
        source,
    })?;
    let operation_id = db.start_apply(utf8(&target_dir)?).map_err(ApplyError::Db)?;
    // Before the PDF exists, so a quit at any moment leaves nothing the index would take in.
    let hash = blake3::hash(bytes).to_hex().to_string();
    db.log_export(operation_id, &hash, originals)
        .map_err(ApplyError::Db)?;
    let made = make_file(&Job {
        db,
        operation_id,
        content: Content::Bytes(bytes),
        folder: &target_dir,
        stem: &slug(title),
        ext: "pdf",
        log_as: LogAs::Apply,
    })
    .map_err(ExportError::NotSaved)?;
    let file = CreatedFile {
        path: made.path,
        source: None,
        hash: made.hash,
    };
    Ok((operation_id, file))
}

#[cfg(test)]
mod tests;
