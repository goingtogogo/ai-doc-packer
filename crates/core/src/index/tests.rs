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
    assert!(matches!(&report.errors[0], ScanError::Walk { path: Some(p), .. } if *p == missing));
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
