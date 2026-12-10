//! Step 1 of the pipeline (spec §7.1): walk the folders the user added and fingerprint
//! every supported document with BLAKE3. The hash drives exact-duplicate detection,
//! incremental re-index, the extraction cache and hash-checked undo.
//!
//! Privacy (spec §11): only the given roots are read. Symlinks are never followed, so a
//! link inside a root cannot lead the walker into a folder the user did not add.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use walkdir::{DirEntry, WalkDir};

/// File types the pipeline can extract (spec §7.2). Compared lower-case.
const SUPPORTED_EXTENSIONS: [&str; 5] = ["pdf", "png", "jpg", "jpeg", "heic"];

/// Folder extensions macOS shows as a single item (a "package"): apps, photo libraries,
/// bundles. Their insides are app data, not the user's documents, so the walk does not go
/// in. Compared lower-case. The exact answer would come from Launch Services
/// (CoreServices), which is a native dependency we avoid, so this list covers the common
/// kinds instead.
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

/// Walk every root and fingerprint each supported file.
///
/// Hidden and system entries are skipped (dot-files such as `.DS_Store`, dot-dirs, Office
/// `~$` lock files, anything macOS marks hidden, package folders such as `.app` and
/// `.photoslibrary`). Symlinks are skipped, not followed. Files come back in
/// a stable order (by root, then by name) so output is reproducible.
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

/// [`walk`] that can be stopped part-way, for a UI's Cancel button.
///
/// `should_stop` is called before each entry the walk visits, with the number of supported
/// files found so far. Once it returns true the walk ends and returns `None`. A large
/// folder tree can take a while to list even before any file is hashed, so the check runs
/// per entry, not per root.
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

/// Read one file's metadata and hash its content.
pub fn hash_file(path: &Path) -> io::Result<IndexedFile> {
    let file = open_no_follow(path)?;
    // Metadata and hash both come from this one open handle, so they always describe the
    // same file. Together with `open_no_follow` this means: if the path was swapped for a
    // symlink after the walk saw it, the open fails instead of reading the link's target.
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

/// Open a file for reading, refusing to follow a symlink at `path` itself.
///
/// The walk already skips symlinks, but a file could be replaced by a link between the
/// walk and this open. `O_NOFOLLOW` makes that open fail (ELOOP), so we never read
/// outside the roots. Only the last path component is checked: folders above it were
/// walked without following links.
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

fn is_hidden_or_system(entry: &DirEntry) -> bool {
    // Compare raw bytes so names that are not valid UTF-8 are still checked.
    let name = entry.file_name().as_encoded_bytes();
    if name.starts_with(b".") || name.starts_with(b"~$") {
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

fn has_supported_extension(path: &Path) -> bool {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => SUPPORTED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Create `rel` under `root` (with parent folders) holding `content`.
    fn write(root: &Path, rel: &str, content: &[u8]) -> PathBuf {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    /// File paths in the report, relative to `root`, for easy comparison.
    fn relative_paths(report: &ScanReport, root: &Path) -> Vec<String> {
        report
            .files
            .iter()
            .map(|f| {
                f.path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn keeps_supported_extensions_case_insensitively() {
        let dir = TempDir::new().unwrap();
        for name in [
            "a.pdf", "b.PNG", "c.jpg", "d.JPEG", "e.heic", "f.HeIc", "g.txt", "h.docx", "noext",
        ] {
            write(dir.path(), name, b"x");
        }

        let report = scan(&[dir.path()]);

        assert!(report.errors.is_empty());
        assert_eq!(
            relative_paths(&report, dir.path()),
            ["a.pdf", "b.PNG", "c.jpg", "d.JPEG", "e.heic", "f.HeIc"]
        );
    }

    #[test]
    fn skips_hidden_and_system_entries() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "keep.pdf", b"x");
        write(dir.path(), "sub/keep.png", b"x");
        write(dir.path(), ".DS_Store", b"x");
        write(dir.path(), ".hidden.pdf", b"x");
        write(dir.path(), "~$lock.pdf", b"x");
        write(dir.path(), ".git/inside.pdf", b"x");
        write(dir.path(), "sub/.cache/inside.jpg", b"x");

        let report = scan(&[dir.path()]);

        assert_eq!(
            relative_paths(&report, dir.path()),
            ["keep.pdf", "sub/keep.png"]
        );
    }

    #[test]
    fn skips_package_folders() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "keep.pdf", b"x");
        write(
            dir.path(),
            "Photos Library.photoslibrary/originals/a.jpg",
            b"x",
        );
        write(dir.path(), "Some.APP/Contents/Resources/icon.png", b"x");
        write(dir.path(), "sub/Notes.rtfd/scan.png", b"x");
        // A plain folder whose name only contains a package word is kept.
        write(dir.path(), "app/keep.png", b"x");

        let report = scan(&[dir.path()]);

        assert_eq!(
            relative_paths(&report, dir.path()),
            ["app/keep.png", "keep.pdf"]
        );
    }

    #[test]
    fn a_package_root_chosen_by_the_user_is_still_scanned() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("Scans.photoslibrary");
        write(&root, "p60.jpg", b"x");

        let report = scan(&[&root]);

        assert_eq!(relative_paths(&report, &root), ["p60.jpg"]);
    }

    /// Set the macOS hidden flag the way Finder and `chflags hidden` do.
    #[cfg(target_os = "macos")]
    fn set_hidden_flag(path: &Path) {
        let status = std::process::Command::new("chflags")
            .arg("hidden")
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn skips_entries_macos_marks_hidden() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "keep.pdf", b"x");
        write(dir.path(), "Library/inside.pdf", b"x");
        let flagged_file = write(dir.path(), "flagged.pdf", b"x");
        set_hidden_flag(&dir.path().join("Library"));
        set_hidden_flag(&flagged_file);

        let report = scan(&[dir.path()]);

        assert_eq!(relative_paths(&report, dir.path()), ["keep.pdf"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_root_macos_marks_hidden_is_still_scanned() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("Library");
        write(&root, "p60.pdf", b"x");
        set_hidden_flag(&root);

        let report = scan(&[&root]);

        assert_eq!(relative_paths(&report, &root), ["p60.pdf"]);
    }

    #[test]
    fn a_hidden_root_chosen_by_the_user_is_still_scanned() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join(".docs");
        write(&root, "p60.pdf", b"x");

        let report = scan(&[&root]);

        assert_eq!(relative_paths(&report, &root), ["p60.pdf"]);
    }

    #[test]
    fn walk_until_stops_when_asked() {
        let dir = TempDir::new().unwrap();
        for name in ["a.pdf", "b.pdf", "c.pdf"] {
            fs::write(dir.path().join(name), name).unwrap();
        }

        // Stop as soon as one file has been found.
        let stopped = walk_until(&[dir.path()], |found| found >= 1);
        assert!(stopped.is_none());

        let full = walk_until(&[dir.path()], |_| false).unwrap();
        assert_eq!(full.files.len(), 3);
        assert_eq!(full.files, walk(&[dir.path()]).files);
    }

    #[test]
    fn walk_lists_size_and_mtime_with_the_same_filters_as_scan() {
        let dir = TempDir::new().unwrap();
        let path = write(dir.path(), "doc.pdf", b"hello");
        write(dir.path(), ".hidden.pdf", b"x");
        write(dir.path(), "notes.txt", b"x");

        let report = walk(&[dir.path()]);

        assert!(report.errors.is_empty());
        assert_eq!(
            report.files,
            [FoundFile {
                mtime: fs::metadata(&path).unwrap().modified().unwrap(),
                path,
                size: 5,
            }]
        );
    }

    #[test]
    fn records_size_mtime_and_blake3_hash() {
        let dir = TempDir::new().unwrap();
        let path = write(dir.path(), "doc.pdf", b"hello");

        let report = scan(&[dir.path()]);

        let file = &report.files[0];
        assert_eq!(file.path, path);
        assert_eq!(file.size, 5);
        assert_eq!(file.mtime, fs::metadata(&path).unwrap().modified().unwrap());
        // Known BLAKE3 digest of "hello", so a change of hash function is caught.
        assert_eq!(
            file.hash,
            "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f"
        );
    }

    #[test]
    fn identical_content_gives_identical_hash() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "a.pdf", b"same bytes");
        write(dir.path(), "copy/b.pdf", b"same bytes");
        write(dir.path(), "c.pdf", b"other bytes");

        let report = scan(&[dir.path()]);

        let hash_of = |rel: &str| {
            let path = dir.path().join(rel);
            let file = report.files.iter().find(|f| f.path == path).unwrap();
            file.hash.clone()
        };
        assert_eq!(hash_of("a.pdf"), hash_of("copy/b.pdf"));
        assert_ne!(hash_of("a.pdf"), hash_of("c.pdf"));
    }

    #[test]
    fn walks_only_the_given_roots() {
        let dir = TempDir::new().unwrap();
        let chosen = dir.path().join("chosen");
        write(&chosen, "in.pdf", b"x");
        write(dir.path(), "sibling/out.pdf", b"x");
        write(dir.path(), "beside.pdf", b"x");

        let report = scan(&[&chosen]);

        assert_eq!(relative_paths(&report, &chosen), ["in.pdf"]);
    }

    #[test]
    fn scans_several_roots_in_order() {
        let dir = TempDir::new().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        write(&first, "z.pdf", b"x");
        write(&second, "a.pdf", b"x");

        let report = scan(&[&first, &second]);

        let paths: Vec<&Path> = report.files.iter().map(|f| f.path.as_path()).collect();
        assert_eq!(paths, [first.join("z.pdf"), second.join("a.pdf")]);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinks_out_of_the_root() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        write(&root, "real.pdf", b"x");
        write(&outside, "secret.pdf", b"x");
        symlink(&outside, root.join("link-to-dir")).unwrap();
        symlink(outside.join("secret.pdf"), root.join("link-to-file.pdf")).unwrap();

        let report = scan(&[&root]);

        assert!(report.errors.is_empty());
        assert_eq!(relative_paths(&report, &root), ["real.pdf"]);
    }

    #[test]
    fn missing_root_is_reported_not_fatal() {
        let dir = TempDir::new().unwrap();
        let good = dir.path().join("good");
        let missing = dir.path().join("missing");
        write(&good, "a.pdf", b"x");

        let report = scan(&[&missing, &good]);

        assert_eq!(report.files.len(), 1);
        assert_eq!(report.errors.len(), 1);
        assert!(
            matches!(&report.errors[0], ScanError::Walk { path: Some(p), .. } if *p == missing)
        );
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_file_is_reported_and_the_scan_continues() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        write(dir.path(), "a.pdf", b"x");
        let locked = write(dir.path(), "b.pdf", b"x");
        write(dir.path(), "c.pdf", b"x");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        // Root ignores file permissions (CI containers sometimes run as root), so the
        // file is not actually unreadable there: skip rather than give a false failure.
        if File::open(&locked).is_ok() {
            return;
        }

        let report = scan(&[dir.path()]);

        assert_eq!(relative_paths(&report, dir.path()), ["a.pdf", "c.pdf"]);
        assert_eq!(report.errors.len(), 1);
        assert!(matches!(&report.errors[0], ScanError::Io { path, .. } if *path == locked));
    }

    #[cfg(unix)]
    #[test]
    fn opening_refuses_a_symlink_at_the_hashed_path() {
        use std::os::unix::fs::symlink;

        // Simulates a file swapped for a link after the walk: hash_file must not read
        // the link's target.
        let dir = TempDir::new().unwrap();
        let target = write(dir.path(), "outside/secret.pdf", b"x");
        let link = dir.path().join("doc.pdf");
        symlink(&target, &link).unwrap();

        assert!(hash_file(&link).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_subfolder_is_reported_and_the_scan_continues() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        write(dir.path(), "a.pdf", b"x");
        write(dir.path(), "locked/x.pdf", b"x");
        write(dir.path(), "z.pdf", b"x");
        let locked = dir.path().join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        // Root can list the folder anyway (see the unreadable-file test): skip there.
        let readable_anyway = fs::read_dir(&locked).is_ok();
        let report = scan(&[dir.path()]);
        // Restore before TempDir drops, or it cannot delete the folder's contents.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if readable_anyway {
            return;
        }

        assert_eq!(relative_paths(&report, dir.path()), ["a.pdf", "z.pdf"]);
        assert_eq!(report.errors.len(), 1);
        assert!(matches!(&report.errors[0], ScanError::Walk { path: Some(p), .. } if *p == locked));
    }
}
