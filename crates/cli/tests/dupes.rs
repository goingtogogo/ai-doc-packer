//! Integration tests for `aidm dupes`. They pin the `--json` contract (docs/cli.md).
//! The near-duplicate path on real extractions is covered by `replay_v1.rs`; here no
//! file is classified, so only exact duplicates (same bytes) can be found.

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::{Value, json};
use tempfile::TempDir;

fn aidm() -> Command {
    Command::cargo_bin("aidm").expect("aidm binary not built")
}

/// `aidm index <dir> --db <db>`.
fn index(dir: &Path, db: &Path) {
    aidm()
        .arg("index")
        .arg(dir)
        .arg("--db")
        .arg(db)
        .assert()
        .success();
}

#[test]
fn a_missing_database_fails_and_is_not_created() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("index.sqlite");
    let output = aidm()
        .args(["dupes", "--json", "--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("aidm index"), "{stderr}");
    assert!(!db.exists(), "dupes must not create a database");
}

#[test]
fn unclassified_copies_are_exact_groups_with_a_warning() {
    let tmp = TempDir::new().unwrap();
    let docs = tmp.path().join("docs");
    fs::create_dir_all(&docs).unwrap();
    // Three copies of one content, one other file, and two empty files (which share a
    // hash but are not copies of a document).
    for name in ["a.pdf", "a (1).pdf", "a (2).pdf"] {
        fs::write(docs.join(name), b"%PDF-1.4 statement").unwrap();
    }
    fs::write(docs.join("b.pdf"), b"%PDF-1.4 other").unwrap();
    fs::write(docs.join("empty-1.pdf"), b"").unwrap();
    fs::write(docs.join("empty-2.pdf"), b"").unwrap();
    let db = tmp.path().join("index.sqlite");
    index(&docs, &db);

    let output = aidm()
        .args(["dupes", "--json", "--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("run `aidm classify`"), "{stderr}");

    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    let docs = fs::canonicalize(&docs).unwrap();
    let path = |name: &str| docs.join(name).to_string_lossy().into_owned();
    let exact = |first: &str, second: &str| json!({ "first": path(first), "second": path(second), "kind": "exact", "overlap": null });
    // The whole document, so a renamed or extra field fails here.
    let expected = json!({
        "groups": [
            {
                "files": [path("a (1).pdf"), path("a (2).pdf"), path("a.pdf")],
                "pairs": [
                    exact("a (1).pdf", "a (2).pdf"),
                    exact("a (1).pdf", "a.pdf"),
                    exact("a (2).pdf", "a.pdf"),
                ]
            }
        ],
        "stats": {
            "files": 4,
            "groups": 1,
            "exact_pairs": 3,
            "near_pairs": 0,
            "unclassified_files": 2
        }
    });
    assert_eq!(out, expected);
}

#[test]
fn an_empty_index_has_no_groups_and_no_warning() {
    let tmp = TempDir::new().unwrap();
    let docs = tmp.path().join("docs");
    fs::create_dir_all(&docs).unwrap();
    let db = tmp.path().join("index.sqlite");
    index(&docs, &db);

    let output = aidm()
        .args(["dupes", "--json", "--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["groups"], json!([]));
    assert_eq!(out["stats"]["files"], 0);
}
