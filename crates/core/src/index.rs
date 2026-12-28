//! Walk the added folders and hash every supported document with BLAKE3 (spec §7.1).
//! Symlinks are never followed, so a link can't lead outside the folders the user added.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use walkdir::{DirEntry, WalkDir};

/// File types the pipeline can extract (spec §7.2). Compared lower-case.
const SUPPORTED_EXTENSIONS: [&str; 5] = ["pdf", "png", "jpg", "jpeg", "heic"];

/// Folders macOS shows as one item (apps, photo libraries): app data, so not walked.
/// Launch Services would know exactly, but it's a native dependency we avoid.
const PACKAGE_EXTENSIONS: [&str; 15] = [
    "app",
    "bundle",
    "fcpbundle",
    "framework",
    "imovielibrary",
    "kext",
    "logicx",
    "musiclibrary",
    "photoslibrary",
    "plugin",
    "rtfd",
    "sparsebundle",
    "tvlibrary",
    "xcodeproj",
    "xcworkspace",
];

/// One supported document found under a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedFile {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
    /// BLAKE3 digest as 64 lower-case hex characters.
    pub hash: String,
}

/// Why one path could not be indexed. These are collected, not returned early: one
/// unreadable file must not stop the rest of the scan.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The walker itself failed (e.g. a missing root or a folder we may not list). The
    /// path is `None` only when walkdir does not know it; its message names it anyway.
    #[error("cannot walk folder: {source}")]
    Walk {
        path: Option<PathBuf>,
        #[source]
        source: walkdir::Error,
    },
    /// The index database stores paths as text, so a path that is not valid UTF-8 cannot
    /// be stored. Rare on macOS (APFS names are UTF-8), possible on Linux.
    #[error("cannot index {path}: path is not valid UTF-8")]
    NotUtf8 { path: PathBuf },
}

/// Result of a scan: everything indexed plus everything that went wrong.
#[derive(Debug, Default)]
pub struct ScanReport {
    pub files: Vec<IndexedFile>,
    pub errors: Vec<ScanError>,
}

/// A supported file found by the walk, before hashing. Size and mtime are enough for the
/// incremental re-index to decide whether the file needs hashing again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
}

/// Result of a walk: the supported files found plus everything that went wrong.
#[derive(Debug, Default)]
pub struct WalkReport {
    pub files: Vec<FoundFile>,
    pub errors: Vec<ScanError>,
}

/// Walk every root, skipping hidden, system and package entries and symlinks. Files come
/// back by root, then name, so output is reproducible.
pub fn scan<P: AsRef<Path>>(roots: &[P]) -> ScanReport {
    let walked = walk(roots);
    let mut report = ScanReport {
        files: Vec::new(),
        errors: walked.errors,
    };

    for found in walked.files {
        match hash_file(&found.path) {
            Ok(file) => report.files.push(file),
            Err(source) => report.errors.push(ScanError::Io {
                path: found.path,
                source,
            }),
        }
    }

    report
}

/// Walk every root and list each supported file with its size and mtime, without reading
/// its content. Same skipping rules and order as [`scan`].
pub fn walk<P: AsRef<Path>>(roots: &[P]) -> WalkReport {
    // A walk that is never asked to stop always returns `Some`.
    walk_until(roots, |_| false).unwrap_or_default()
}

/// [`walk`] with a stop check before each entry, since listing a large tree takes a while
/// even before hashing.
pub fn walk_until<P: AsRef<Path>>(
    roots: &[P],
    mut should_stop: impl FnMut(usize) -> bool,
) -> Option<WalkReport> {
    let mut report = WalkReport::default();

    for root in roots {
        let walker = WalkDir::new(root.as_ref())
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            // Depth 0 is the root the user chose: never filter it out, even if it is
            // hidden or a package.
            .filter_entry(|entry| entry.depth() == 0 || !is_hidden_or_system(entry));

        for entry in walker {
            if should_stop(report.files.len()) {
                return None;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    report.errors.push(ScanError::Walk {
                        path: err.path().map(Path::to_path_buf),
                        source: err,
                    });
                    continue;
                }
            };

            // With follow_links(false) a symlink reports as a symlink, not a file, so this
            // also drops links (to files or folders) without reading their target.
            if !entry.file_type().is_file() || !has_supported_extension(entry.path()) {
                continue;
            }

            // Not following links, so this is the file's own metadata (lstat).
            let metadata = entry.metadata().map_err(io::Error::from);
            match metadata.and_then(|m| Ok((m.len(), m.modified()?))) {
                Ok((size, mtime)) => report.files.push(FoundFile {
                    path: entry.path().to_path_buf(),
                    size,
                    mtime,
                }),
                Err(source) => report.errors.push(ScanError::Io {
                    path: entry.path().to_path_buf(),
                    source,
                }),
            }
        }
    }

    Some(report)
}

/// The last part of `path` as text ("passport.pdf"), or "" if it has none.
pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `file_name` without the extension.
pub fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Read one file's metadata and hash its content.
pub fn hash_file(path: &Path) -> io::Result<IndexedFile> {
    let file = open_no_follow(path)?;
    // Metadata and hash from one handle, so they describe the same file, and a path swapped
    // for a symlink after the walk fails to open.
    let metadata = file.metadata()?;
    let mut hasher = blake3::Hasher::new();
    // Streams the file in chunks, so a large scan never loads a whole PDF into memory.
    hasher.update_reader(file)?;

    Ok(IndexedFile {
        path: path.to_path_buf(),
        size: metadata.len(),
        mtime: metadata.modified()?,
        hash: hasher.finalize().to_hex().to_string(),
    })
}

/// Open without following a symlink at `path` (`O_NOFOLLOW`), in case a file became a
/// link after the walk. Folders above were already walked without following links.
#[cfg(unix)]
pub(crate) fn open_no_follow(path: &Path) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Non-unix builds (none ship yet) fall back to a plain open.
#[cfg(not(unix))]
pub(crate) fn open_no_follow(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// A name the walk skips: hidden, or an Office lock file (`~$lease.docx`).
pub(crate) fn is_hidden_name(name: &OsStr) -> bool {
    // Compare raw bytes so names that are not valid UTF-8 are still checked.
    let name = name.as_encoded_bytes();
    name.starts_with(b".") || name.starts_with(b"~$")
}

fn is_hidden_or_system(entry: &DirEntry) -> bool {
    if is_hidden_name(entry.file_name()) {
        return true;
    }
    (entry.file_type().is_dir() && is_package_name(entry.path())) || has_hidden_flag(entry)
}

/// True if the folder's extension is one of [`PACKAGE_EXTENSIONS`].
fn is_package_name(path: &Path) -> bool {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => PACKAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()),
        None => false,
    }
}

/// True if Finder hides this entry (`chflags hidden`, the UF_HIDDEN flag), like `~/Library`.
/// Its name gives no hint, so the flag has to be read from the entry's own metadata.
#[cfg(target_os = "macos")]
fn has_hidden_flag(entry: &DirEntry) -> bool {
    use std::os::macos::fs::MetadataExt;

    // Not following links, so this is the entry's own lstat. If it cannot be read, keep
    // the entry: the walk reports the real error when it tries to use it.
    match entry.metadata() {
        Ok(metadata) => metadata.st_flags() & libc::UF_HIDDEN != 0,
        Err(_) => false,
    }
}

/// Only macOS has the hidden flag.
#[cfg(not(target_os = "macos"))]
fn has_hidden_flag(_entry: &DirEntry) -> bool {
    false
}

/// True if the pipeline can extract this type of file, judged by its name alone.
pub fn has_supported_extension(path: &Path) -> bool {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => SUPPORTED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()),
        None => false,
    }
}

#[cfg(test)]
mod tests;
