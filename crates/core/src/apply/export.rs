//! Export a pack as one PDF (issue #113): the plan's documents in pack order, no cover page.
//! Logged like an apply, so [`super::undo`] removes it. Fully local: no model sees it.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use super::{
    ApplyError, ApplyPlan, CreatedFile, check_source, create_new_with_suffix, file_id, record,
    slug, utf8,
};
use crate::db::IndexDb;
use crate::extract::FileKind;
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
    /// macOS cannot open it as a PDF or an image.
    Unreadable,
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error(transparent)]
    Apply(#[from] ApplyError),
    #[error("none of the files can be opened (damaged or locked with a password)")]
    NothingToExport,
    #[error("macOS could not build the PDF")]
    MergeFailed,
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
    for item in &plan.items {
        check_source(&item.source)?;
        // The index holds only these kinds, so another one is a file that is not ours to read.
        let kind = FileKind::of(&item.source).ok_or_else(|| ApplyError::BadSource {
            path: item.source.clone(),
        })?;
        documents.push((kind, read_source(&item.source)?));
    }
    let merged = merge(&documents)?;
    let (operation_id, file) = save(db, &plan.title, target_dir, &merged.bytes)?;
    Ok(ExportReport {
        operation_id,
        file,
        pages: merged.pages,
        size: merged.bytes.len() as u64,
        skipped: merged
            .skipped
            .into_iter()
            .map(|(index, reason)| SkippedDocument {
                source: plan.items[index].source.clone(),
                reason,
            })
            .collect(),
    })
}

#[cfg(target_os = "macos")]
use super::merge_pdf::merge;

/// Elsewhere there is no PDFKit, so core still builds and the export says so.
#[cfg(not(target_os = "macos"))]
fn merge(_documents: &[(FileKind, Vec<u8>)]) -> Result<Merged, ExportError> {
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

/// Writes `bytes` as a new, logged file in `target_dir`, which must exist.
fn save(
    db: &IndexDb,
    title: &str,
    target_dir: &Path,
    bytes: &[u8],
) -> Result<(i64, CreatedFile), ApplyError> {
    // As in `apply`: the log names the file the same way from any working directory.
    let target_dir = target_dir.canonicalize().map_err(|source| ApplyError::Io {
        path: target_dir.to_path_buf(),
        source,
    })?;
    let target_text = utf8(&target_dir)?;

    let (path, mut file) = create_new_with_suffix(&target_dir, &slug(title), "pdf")?;
    let written = file.write_all(bytes).and_then(|()| file_id(&file));
    let id = match written {
        Ok(id) => id,
        Err(source) => {
            // Our own half-written file, made a moment ago: never left behind unlogged.
            let _ = std::fs::remove_file(&path);
            return Err(ApplyError::Io { path, source });
        }
    };
    let operation_id = match db.start_apply(target_text) {
        Ok(operation_id) => operation_id,
        Err(err) => {
            let _ = std::fs::remove_file(&path);
            return Err(err.into());
        }
    };
    let hash = blake3::hash(bytes).to_hex().to_string();
    // No source: like the README it is a file we made, not a copy of one document.
    let mut files = Vec::new();
    record(db, operation_id, &path, None, hash.clone(), id, &mut files)?;
    let file = CreatedFile {
        path,
        source: None,
        hash,
    };
    Ok((operation_id, file))
}

#[cfg(test)]
mod tests;
