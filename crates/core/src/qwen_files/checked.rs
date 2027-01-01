//! Remembers the checksums of the user's own files. Reading them takes about 11 seconds, so a
//! file is read again only when its size or date changes (ADR 0012, part 3).

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::{ModelFileError, ModelFolders, sha256_of};

/// In the app's own folder, as the user's is only read.
const FILE: &str = "checked.json";

#[derive(Serialize, Deserialize)]
struct Checked {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    /// What the file has, not what it should have: a wrong file is remembered too.
    sha256: String,
}

/// The checksum of `path`, if it was read before and has not changed since.
pub(super) fn remembered(path: &Path, folders: &ModelFolders) -> Option<String> {
    let (size, modified) = size_and_date(path).ok()?;
    load(folders)
        .into_iter()
        .find(|file| file.path == path && file.size == size && file.modified == modified)
        .map(|file| file.sha256)
}

/// Reads `path` to the end for its checksum, and remembers it.
pub(super) fn read(
    path: &Path,
    folders: &ModelFolders,
    stop: &AtomicBool,
) -> Result<String, ModelFileError> {
    let before = size_and_date(path)?;
    let sha256 = sha256_of(path, stop)?;
    // Changed while it was read: this checksum may fit neither the old nor the new content.
    if size_and_date(path)? == before {
        let (size, modified) = before;
        // Not saved only means that the next start reads the file again.
        let _ = remember(
            Checked {
                path: path.to_path_buf(),
                size,
                modified,
                sha256: sha256.clone(),
            },
            folders,
        );
    }
    Ok(sha256)
}

fn size_and_date(path: &Path) -> io::Result<(u64, SystemTime)> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.len(), metadata.modified()?))
}

/// Nothing if there is no list yet, or it can't be read: the files are then checked again.
fn load(folders: &ModelFolders) -> Vec<Checked> {
    fs::read(folders.downloads.join(FILE))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

fn remember(checked: Checked, folders: &ModelFolders) -> Result<(), ModelFileError> {
    folders.create_downloads()?;
    let mut list = load(folders);
    list.retain(|file| file.path != checked.path);
    list.push(checked);
    let text = serde_json::to_vec(&list).map_err(io::Error::from)?;
    // Written next to it and renamed, so nobody reads half a list.
    let mut new = tempfile::NamedTempFile::new_in(&folders.downloads)?;
    new.write_all(&text)?;
    new.persist(folders.downloads.join(FILE))
        .map_err(|err| err.error)?;
    Ok(())
}
