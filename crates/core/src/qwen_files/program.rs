//! llama.cpp's `llama-server`, the program that runs Qwen (ADR 0012, part 2): unpacking it, and
//! where it is then.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;

use flate2::read::GzDecoder;
use sha2::{Digest as _, Sha256};
use walkdir::WalkDir;

use super::{
    ModelFile, ModelFileError, ModelFolders, Place, find, find_known, missing, plain_size, to_hex,
};

/// The one folder in the archive. It stays whole: the program needs the files next to it.
const FOLDER: &str = "llama-b10964";
const PROGRAM: &str = "llama-server";
const LICENCE: &str = "LICENSE";

/// The archive with the program, for Apple silicon and macOS 13.3 or later. Download it like a
/// model file, then [`find_program`] unpacks it.
pub fn llama_server() -> ModelFile {
    let name = format!("{FOLDER}-bin-macos-arm64.tar.gz");
    ModelFile {
        url: format!("https://github.com/ggml-org/llama.cpp/releases/download/b10964/{name}"),
        name,
        size: 11_149_739,
        sha256: "033c845c1df9bf945ff37bb193238b40910b2244be3e1e637b2ceb5878f1a6f5".to_string(),
    }
}

impl ModelFolders {
    pub(super) fn unpacked(&self) -> PathBuf {
        self.downloads.join(FOLDER)
    }

    /// Where the archive is unpacked. Whatever is in it is never used.
    pub(super) fn half_unpacked(&self) -> PathBuf {
        self.downloads.join(format!("{FOLDER}.part"))
    }
}

/// Where the program from `archive` is, ready to start. Unpacks it if that is still to do.
pub fn find_program(
    archive: &ModelFile,
    folders: &ModelFolders,
    stop: &AtomicBool,
) -> Result<Place, ModelFileError> {
    if let Some(program) = unpacked_program(folders) {
        return Ok(Place::Here(program));
    }
    match find(archive, folders, stop) {
        Ok(Place::Here(path)) => Ok(Place::Here(unpack(archive, &path, folders)?)),
        // Nobody is asked to put an archive in their own folder, so this is no problem to report.
        Err(ModelFileError::Unreadable) => Ok(missing(archive, folders)),
        other => other,
    }
}

/// Whether [`find_program`] would find it. Quick, so the UI thread may ask.
pub fn has_program(archive: &ModelFile, folders: &ModelFolders) -> bool {
    unpacked_program(folders).is_some()
        || matches!(
            find_known(archive, folders),
            Ok(None | Some(Place::Here(_)))
        )
}

fn unpacked_program(folders: &ModelFolders) -> Option<PathBuf> {
    folders.check_downloads().ok()?;
    program_in(&folders.unpacked())
}

/// The program in an unpacked folder, if its licence is there too.
fn program_in(folder: &Path) -> Option<PathBuf> {
    let program = folder.join(PROGRAM);
    let is_whole = is_real_folder(folder)
        && plain_size(&program).is_some()
        && plain_size(&folder.join(LICENCE)).is_some();
    is_whole.then_some(program)
}

fn is_real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Unpacks next to the final folder and renames at the end, so the final name means "complete".
fn unpack(
    archive: &ModelFile,
    path: &Path,
    folders: &ModelFolders,
) -> Result<PathBuf, ModelFileError> {
    folders.create_downloads()?;
    unpack_open(File::open(path)?, archive, path, folders)
}

/// `source` is the open archive. `path` is never opened again: another file may be there by now.
pub(super) fn unpack_open(
    source: File,
    archive: &ModelFile,
    path: &Path,
    folders: &ModelFolders,
) -> Result<PathBuf, ModelFileError> {
    // Two at once would delete each other's half. The second one waits, and finds it done.
    source.lock()?;
    if let Some(program) = unpacked_program(folders) {
        return Ok(program);
    }
    let Some(content) = read_tested(&source, archive)? else {
        // Only the app's own copy. The next download then starts from zero.
        if path == folders.downloaded(archive) {
            fs::remove_file(path)?;
        }
        return Err(ModelFileError::Damaged);
    };
    remove_unpacked(folders)?;
    let half = folders.half_unpacked();
    let unpacked = unpack_into(&half, &content)
        .and_then(|()| Ok(fs::rename(half.join(FOLDER), folders.unpacked())?));
    // Empty by now, or not complete. If it can't be deleted, the next unpacking tries again.
    let _ = remove_folder(&half);
    unpacked?;
    Ok(folders.unpacked().join(PROGRAM))
}

/// The content of `source` if it is the tested archive. Checked in memory, so what is unpacked
/// is exactly what was checked.
pub(super) fn read_tested(source: impl Read, archive: &ModelFile) -> io::Result<Option<Vec<u8>>> {
    let mut content = Vec::new();
    // One byte more than expected is enough to know that it is another file.
    source.take(archive.size + 1).read_to_end(&mut content)?;
    let is_tested =
        content.len() as u64 == archive.size && to_hex(&Sha256::digest(&content)) == archive.sha256;
    Ok(is_tested.then_some(content))
}

fn unpack_into(half: &Path, content: &[u8]) -> Result<(), ModelFileError> {
    fs::create_dir(half)?;
    let mut archive = tar::Archive::new(GzDecoder::new(content));
    for entry in archive.entries().map_err(without_path)? {
        let mut entry = entry.map_err(without_path)?;
        let is_written = is_expected(&entry).map_err(without_path)?
            && entry.unpack_in(half).map_err(without_path)?;
        if !is_written {
            return Err(ModelFileError::BadArchive);
        }
    }
    let folder = half.join(FOLDER);
    if program_in(&folder).is_none() {
        return Err(ModelFileError::BadArchive);
    }
    // The final name means "complete", so the bytes must be on the disk before it.
    for file in WalkDir::new(&folder) {
        let file = file.map_err(|err| without_path(err.into()))?;
        if file.file_type().is_file() {
            File::open(file.path())?.sync_all()?;
        }
    }
    Ok(())
}

/// Only folders, files and links to a file next to them, all inside [`FOLDER`].
fn is_expected(entry: &tar::Entry<impl Read>) -> io::Result<bool> {
    let path = entry.path()?;
    let is_inside = path.starts_with(FOLDER) && has_only_names(&path);
    let kind = entry.header().entry_type();
    let is_known = if kind.is_symlink() {
        entry
            .link_name()?
            .is_some_and(|target| has_only_names(&target) && target.components().count() == 1)
    } else {
        kind.is_file() || kind.is_dir()
    };
    Ok(is_inside && is_known)
}

/// No `..` and no `/` at the start: those lead out of the folder.
fn has_only_names(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, Component::Normal(_)))
}

/// Their own text holds the path of the file, which must not reach a log.
fn without_path(err: io::Error) -> ModelFileError {
    io::Error::from(err.kind()).into()
}

/// Deletes the unpacked program, and what an interrupted unpacking left.
pub(super) fn remove_unpacked(folders: &ModelFolders) -> io::Result<()> {
    let (whole, half) = (folders.unpacked(), folders.half_unpacked());
    remove_folder(&half)?;
    if is_real_folder(&whole) {
        // Deleted only half way under its own name, it would still look complete.
        fs::rename(&whole, &half)?;
    }
    remove_folder(&half)
}

/// A link with this name is not from the app, so it stays.
fn remove_folder(path: &Path) -> io::Result<()> {
    if is_real_folder(path) {
        fs::remove_dir_all(path)?;
    }
    Ok(())
}
