//! `docpack index` tests: they pin the `--json` contract, on synthetic files in a temp folder
//! with an explicit `--db`.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

fn docpack() -> Command {
    Command::cargo_bin("docpack").expect("docpack binary not built")
}

/// Run `docpack index <roots> --db <db> --json` and parse stdout as JSON.
fn index_json(db: &Path, roots: &[&Path]) -> Value {
    let output = docpack()
        .arg("index")
        .args(roots)
        .arg("--db")
        .arg(db)
        .arg("--json")
        .output()
        .expect("failed to run docpack");
    assert!(
        output.status.success(),
        "docpack failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // stdout must be nothing but the JSON document.
    serde_json::from_slice(&output.stdout).expect("stdout is not one JSON document")
}

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .expect("not a JSON object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

fn stat(output: &Value, name: &str) -> u64 {
    output["stats"][name]
        .as_u64()
        .expect("stat is not a number")
}

fn file_paths(output: &Value) -> Vec<String> {
    output["files"]
        .as_array()
        .expect("files is not an array")
        .iter()
        .map(|f| f["path"].as_str().expect("path is not a string").to_owned())
        .collect()
}

/// The path as the index stores it. On macOS temp folders live under a symlink
/// (/var -> /private/var), and the CLI canonicalizes roots.
fn canonical(path: &Path) -> String {
    fs::canonicalize(path)
        .expect("cannot canonicalize")
        .to_string_lossy()
        .into_owned()
}

fn write(path: &Path, content: &[u8]) -> PathBuf {
    fs::create_dir_all(path.parent().expect("no parent")).expect("cannot create folder");
    fs::write(path, content).expect("cannot write file");
    path.to_path_buf()
}

#[test]
fn json_shape_is_pinned() {
    let tmp = TempDir::new().unwrap();
    let docs = tmp.path().join("docs");
    let passport = write(&docs.join("passport.pdf"), b"synthetic passport");
    write(&docs.join("notes.txt"), b"not a supported type");
    let db = tmp.path().join("index.sqlite");

    let output = index_json(&db, &[&docs]);

    assert_eq!(keys(&output), ["files", "stats"]);
    assert_eq!(
        keys(&output["stats"]),
        [
            "changed",
            "errors",
            "new",
            "removed",
            "scanned",
            "unchanged"
        ]
    );

    let files = output["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let file = &files[0];
    assert_eq!(keys(file), ["hash", "mtime", "path", "size"]);
    assert_eq!(file["path"], canonical(&passport));
    assert_eq!(file["size"], 18);
    // Pin the unit: whole seconds, not nanoseconds (both would be valid i64s).
    let mtime_secs = fs::metadata(&passport)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(file["mtime"].as_u64(), Some(mtime_secs));
    let hash = file["hash"].as_str().unwrap();
    assert_eq!(hash, blake3_hex(b"synthetic passport"));

    assert_eq!(stat(&output, "scanned"), 1);
    assert_eq!(stat(&output, "new"), 1);
    assert_eq!(stat(&output, "changed"), 0);
    assert_eq!(stat(&output, "unchanged"), 0);
    assert_eq!(stat(&output, "removed"), 0);
    assert_eq!(stat(&output, "errors"), 0);
}

#[test]
fn second_run_is_incremental() {
    let tmp = TempDir::new().unwrap();
    let docs = tmp.path().join("docs");
    write(&docs.join("keep.pdf"), b"unchanged");
    let edited = write(&docs.join("edit.png"), b"before");
    let deleted = write(&docs.join("gone.jpg"), b"will be deleted");
    let db = tmp.path().join("index.sqlite");

    let first = index_json(&db, &[&docs]);
    assert_eq!(stat(&first, "new"), 3);

    // A different size marks the file changed whatever the filesystem's mtime resolution.
    write(&edited, b"after, and longer");
    fs::remove_file(&deleted).unwrap();
    let added = write(&docs.join("new.heic"), b"new file");

    let second = index_json(&db, &[&docs]);
    assert_eq!(stat(&second, "scanned"), 3);
    assert_eq!(stat(&second, "new"), 1);
    assert_eq!(stat(&second, "changed"), 1);
    assert_eq!(stat(&second, "unchanged"), 1);
    assert_eq!(stat(&second, "removed"), 1);
    assert_eq!(stat(&second, "errors"), 0);

    let mut expected = vec![
        canonical(&edited),
        canonical(&docs.join("keep.pdf")),
        canonical(&added),
    ];
    expected.sort();
    assert_eq!(file_paths(&second), expected);
}

#[test]
fn overlapping_roots_index_each_file_once() {
    let tmp = TempDir::new().unwrap();
    let docs = tmp.path().join("Docs");
    let visa = docs.join("Visa");
    write(&docs.join("lease.pdf"), b"lease");
    write(&visa.join("passport.pdf"), b"passport");
    let db = tmp.path().join("index.sqlite");

    // Inner folder first, then the outer one twice.
    let output = index_json(&db, &[&visa, &docs, &docs]);

    assert_eq!(stat(&output, "scanned"), 2);
    assert_eq!(stat(&output, "new"), 2);
    // Sorted, so a duplicate row would show up as an extra entry here.
    assert_eq!(
        file_paths(&output),
        [
            canonical(&docs.join("Visa/passport.pdf")),
            canonical(&docs.join("lease.pdf")),
        ]
    );
}

#[test]
fn relative_root_is_stored_as_absolute_path() {
    let tmp = TempDir::new().unwrap();
    let passport = write(&tmp.path().join("docs/passport.pdf"), b"passport");
    let db = tmp.path().join("index.sqlite");

    let output = docpack()
        .current_dir(tmp.path())
        .args(["index", "docs", "--json", "--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(output.status.success());
    let output: Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(file_paths(&output), [canonical(&passport)]);
}

#[test]
fn missing_folder_fails_and_names_it() {
    let tmp = TempDir::new().unwrap();
    let docs = tmp.path().join("docs");
    write(&docs.join("passport.pdf"), b"passport");
    let missing = tmp.path().join("missing");
    let db = tmp.path().join("index.sqlite");

    let output = docpack()
        .arg("index")
        .arg(&docs)
        .arg(&missing)
        .arg("--db")
        .arg(&db)
        .arg("--json")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&*missing.to_string_lossy()),
        "got: {stderr}"
    );
    // Nothing was indexed and no database was created.
    assert!(!db.exists());
}

// chmod-based: root ignores permissions, but CI runners and dev machines do not run as root.
#[cfg(unix)]
#[test]
fn unreadable_file_is_a_warning_and_keeps_its_row() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let docs = tmp.path().join("docs");
    let ok = write(&docs.join("a.pdf"), b"readable");
    let locked = write(&docs.join("b.pdf"), b"before");
    let db = tmp.path().join("index.sqlite");
    index_json(&db, &[&docs]);

    // Change the size so the re-index must read it again, then make it unreadable.
    write(&locked, b"after, and longer");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    let output = docpack()
        .arg("index")
        .arg(&docs)
        .arg("--db")
        .arg(&db)
        .arg("--json")
        .output()
        .unwrap();
    // Restore before asserting, so TempDir can clean up even if an assert fails.
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();

    assert!(output.status.success());
    let json: Value = serde_json::from_slice(&output.stdout).expect("stdout is not JSON");
    assert_eq!(stat(&json, "errors"), 1);
    assert_eq!(stat(&json, "scanned"), 1);
    assert_eq!(stat(&json, "removed"), 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("warning:"), "got: {stderr}");
    // The unreadable file keeps its (now stale) row.
    let mut expected = vec![canonical(&ok), canonical(&locked)];
    expected.sort();
    assert_eq!(file_paths(&json), expected);
}

#[test]
fn human_output_without_json() {
    let tmp = TempDir::new().unwrap();
    let docs = tmp.path().join("docs");
    write(&docs.join("passport.pdf"), b"passport");
    let db = tmp.path().join("index.sqlite");

    let output = docpack()
        .arg("index")
        .arg(&docs)
        .arg("--db")
        .arg(&db)
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.starts_with("Indexed 1 files: 1 new"),
        "got: {stdout}"
    );
}

#[test]
fn default_db_lives_in_app_data_folder() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir(&home).unwrap();
    let docs = tmp.path().join("docs");
    write(&docs.join("passport.pdf"), b"passport");

    // Point the data folder at the temp home so the real one is never touched.
    docpack()
        .env("HOME", &home)
        .env_remove("XDG_DATA_HOME")
        .arg("index")
        .arg(&docs)
        .arg("--json")
        .assert()
        .success();

    let expected = data_dir_in(&home).join("ai-doc-packer/index.sqlite");
    assert!(expected.is_file(), "no database at {}", expected.display());
}

#[test]
fn index_moves_the_old_data_folder_to_the_new_name() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let docs = tmp.path().join("docs");
    write(&docs.join("passport.pdf"), b"passport");
    let old = data_dir_in(&home).join("ai-doc-manager");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("app.toml"), b"owner_name = \"Alex Example\"\n").unwrap();

    docpack()
        .env("HOME", &home)
        .env_remove("XDG_DATA_HOME")
        .arg("index")
        .arg(&docs)
        .assert()
        .success();

    let new = data_dir_in(&home).join("ai-doc-packer");
    assert!(!old.exists(), "old folder still at {}", old.display());
    assert_eq!(
        fs::read(new.join("app.toml")).unwrap(),
        b"owner_name = \"Alex Example\"\n"
    );
    assert!(new.join("index.sqlite").is_file());
}

/// The platform data folder under a fake `HOME`, as the `dirs` crate finds it.
fn data_dir_in(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        home.join(".local/share")
    }
}

#[test]
fn index_needs_at_least_one_folder() {
    docpack().arg("index").assert().failure().code(2);
}

#[test]
fn unknown_subcommand_fails() {
    docpack().arg("frobnicate").assert().failure().code(2);
}

/// BLAKE3 of `bytes` as lower-case hex, computed independently of the binary under test.
fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}
