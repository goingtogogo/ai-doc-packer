//! `docpack classify` tests: they pin the `--json` contract. Mock or `--replay` only, with an
//! explicit `--db` and `--config`, so nothing outside the temp folder is touched.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::{Value, json};
use tempfile::TempDir;

fn docpack() -> Command {
    let mut cmd = Command::cargo_bin("docpack").expect("docpack binary not built");
    // No test may reach the real key, also one that runs `--provider live` by mistake.
    cmd.env("AIDM_KEYCHAIN_SERVICE", NO_KEY_SERVICE);
    cmd
}

/// Text-layer PDFs only: extracting them makes no model call, so the mock script holds
/// only classify replies, in path order.
const PDFS: [&str; 2] = ["p60-2025-26.pdf", "passport.pdf"];

/// A temp folder holding copies of `PDFS`, an index of them, and a config path that does
/// not exist (so the built-in defaults are used, never the owner's real config).
struct Setup {
    tmp: TempDir,
    db: PathBuf,
    config: PathBuf,
}

impl Setup {
    fn new() -> Setup {
        let tmp = TempDir::new().unwrap();
        let docs = tmp.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1/priya");
        for name in PDFS {
            fs::copy(corpus.join(name), docs.join(name)).unwrap();
        }
        let db = tmp.path().join("index.sqlite");
        docpack()
            .arg("index")
            .arg(&docs)
            .arg("--db")
            .arg(&db)
            .assert()
            .success();
        let config = tmp.path().join("provider.toml");
        Setup { tmp, db, config }
    }

    /// Writes a mock script and returns its path.
    fn script(&self, steps: &Value) -> PathBuf {
        let path = self.tmp.path().join("script.json");
        fs::write(&path, steps.to_string()).unwrap();
        path
    }

    /// `docpack classify --db .. --config .. --json` plus `args`.
    fn classify(&self, args: &[&str]) -> std::process::Output {
        docpack()
            .arg("classify")
            .arg("--db")
            .arg(&self.db)
            .arg("--config")
            .arg(&self.config)
            .arg("--json")
            .args(args)
            .output()
            .expect("failed to run docpack")
    }
}

/// A complete, valid §7.3 reply: the strict schema check wants every key present.
fn reply(doc_type: &str, confidence: f64) -> Value {
    let content = json!({
        "doc_type": doc_type,
        "confidence": confidence,
        "person_name": "Priya Example",
        "issue_date": "2026-05-20",
        "expiry_date": null,
        "period_start": "2025-04-06",
        "period_end": "2026-04-05",
        "issuer": "Example Ltd",
        "evidence": "synthetic"
    });
    json!({
        "kind": "reply",
        "content": content.to_string(),
        "finish_reason": "stop",
        "usage": { "input_tokens": 500, "output_tokens": 60 }
    })
}

fn invalid_reply() -> Value {
    json!({ "kind": "reply", "content": "not json", "finish_reason": "stop" })
}

fn parse(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("stdout is not one JSON document")
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

/// Two good replies, one per PDF, in path order (p60 first, then passport).
fn two_good_replies() -> Value {
    json!([reply("p60", 0.93), reply("passport", 0.97)])
}

#[test]
fn json_shape_is_pinned() {
    let setup = Setup::new();
    let script = setup.script(&two_good_replies());
    let output = setup.classify(&[
        "--provider",
        "mock",
        "--mock-script",
        script.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "docpack failed: {}",
        stderr(&output)
    );

    // The index stores canonical paths; the temp folder differs on every run.
    let tmp = setup.tmp.path().canonicalize().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    insta::assert_snapshot!(stdout.replace(tmp.to_str().unwrap(), "[TMP]"));
}

#[test]
fn bad_replies_fall_back_to_the_heuristic() {
    let setup = Setup::new();
    // p60: primary, repair retry and secondary all invalid, so the heuristic answers.
    let script = setup.script(&json!([
        invalid_reply(),
        invalid_reply(),
        invalid_reply(),
        reply("passport", 0.97)
    ]));
    let output = setup.classify(&[
        "--provider",
        "mock",
        "--mock-script",
        script.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "docpack failed: {}",
        stderr(&output)
    );
    let out = parse(&output);
    let p60 = &out["files"][0];
    assert_eq!(p60["fallback_level"], 3);
    assert_eq!(p60["model"], "heuristic");
    assert_eq!(p60["prompt_version"], Value::Null);
    assert_eq!(out["stats"]["fallback_levels"], json!([1, 0, 0, 1]));
}

#[test]
fn a_type_set_by_hand_is_reported_with_source_user() {
    let setup = Setup::new();
    let db = doc_packer_core::db::IndexDb::open(&setup.db).unwrap();
    let mut files = db.files().unwrap();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    // The p60 marked a bank statement by hand, as the app's type menu does.
    db.set_user_type(
        &files[0].hash,
        doc_packer_core::types::DocType::BankStatement,
    )
    .unwrap();
    drop(db);
    let script = setup.script(&json!([reply("p60", 0.93), reply("passport", 0.97)]));

    let output = setup.classify(&[
        "--provider",
        "mock",
        "--mock-script",
        script.to_str().unwrap(),
    ]);

    assert!(
        output.status.success(),
        "docpack failed: {}",
        stderr(&output)
    );
    let out = parse(&output);
    assert_eq!(out["files"][0]["doc_type"], "bank_statement");
    assert_eq!(out["files"][0]["source"], "user");
    assert_eq!(out["files"][1]["doc_type"], "passport");
    assert_eq!(out["files"][1]["source"], "model");
}

/// For the owner's live probe: `AIDM_SHOW_PROVIDER_ERRORS=1` prints what the server said
/// on stderr. Without it, the server's text is never shown.
#[test]
fn show_provider_errors_prints_the_status_and_server_text_on_stderr() {
    let rejected = json!({"kind": "http", "status": 400, "message": "Unknown field: title"});
    let steps = json!([
        rejected,
        rejected,
        reply("p60", 0.9),
        reply("passport", 0.9)
    ]);
    for show in [false, true] {
        let setup = Setup::new();
        let script = setup.script(&steps);
        let mut cmd = docpack();
        if show {
            cmd.env("AIDM_SHOW_PROVIDER_ERRORS", "1");
        }
        let output = cmd
            .arg("classify")
            .arg("--db")
            .arg(&setup.db)
            .arg("--config")
            .arg(&setup.config)
            .args(["--json", "--provider", "mock", "--mock-script"])
            .arg(&script)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        let printed = stderr(&output).contains("provider error: HTTP 400");
        assert_eq!(printed, show, "{}", stderr(&output));
        assert_eq!(stderr(&output).contains("Unknown field: title"), show);
    }
}

#[test]
fn start_line_on_stderr_has_counts_and_no_path() {
    let setup = Setup::new();
    let script = setup.script(&two_good_replies());
    let output = setup.classify(&[
        "--provider",
        "mock",
        "--mock-script",
        script.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "docpack failed: {}",
        stderr(&output)
    );
    let err = stderr(&output);
    assert!(
        err.contains("classify: 2 files, provider mock, this may take a few minutes"),
        "no start line in stderr: {err}"
    );
    // Counts only: no temp folder path and no file name on stderr.
    assert!(!err.contains(setup.tmp.path().to_str().unwrap()));
    for name in PDFS {
        assert!(!err.contains(name), "stderr names a file: {err}");
    }
    // stdout is still exactly one JSON document.
    parse(&output);
}

#[test]
fn record_then_replay_gives_the_same_answers() {
    let setup = Setup::new();
    let cassettes = setup.tmp.path().join("cassettes");
    let cassettes_arg = cassettes.to_str().unwrap();
    let script = setup.script(&two_good_replies());
    let script_arg = script.to_str().unwrap();

    let recorded = setup.classify(&[
        "--provider",
        "mock",
        "--mock-script",
        script_arg,
        "--record",
        cassettes_arg,
    ]);
    assert!(
        recorded.status.success(),
        "docpack failed: {}",
        stderr(&recorded)
    );
    assert!(stderr(&recorded).contains("record: 0 replies already had a cassette"));
    assert_eq!(fs::read_dir(&cassettes).unwrap().count(), 2);

    // Recording again over the same cassettes keeps them and says how many it skipped.
    let again = setup.classify(&[
        "--provider",
        "mock",
        "--mock-script",
        script_arg,
        "--record",
        cassettes_arg,
    ]);
    assert!(again.status.success(), "docpack failed: {}", stderr(&again));
    assert!(stderr(&again).contains("record: 2 replies already had a cassette"));

    let replayed = setup.classify(&["--replay", cassettes_arg]);
    assert!(
        replayed.status.success(),
        "docpack failed: {}",
        stderr(&replayed)
    );
    assert_eq!(parse(&replayed)["files"], parse(&recorded)["files"]);
}

#[test]
fn replay_miss_fails_the_run_with_the_count() {
    let setup = Setup::new();
    let empty = setup.tmp.path().join("no-cassettes");
    fs::create_dir_all(&empty).unwrap();
    let output = setup.classify(&["--replay", empty.to_str().unwrap()]);

    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("2 model calls had no cassette to replay"));
    // The partial result is still printed, with each missed file as an error.
    let out = parse(&output);
    assert_eq!(out["stats"]["classified"], 0);
    assert_eq!(out["stats"]["errors"], 2);
    assert_eq!(
        out["errors"][0]["reason"],
        "replay has no cassette for a classify call"
    );
}

#[test]
fn record_write_error_fails_the_run_with_the_count() {
    let setup = Setup::new();
    // A file where the cassette folder should be: no cassette can be written.
    let not_a_dir = setup.tmp.path().join("not-a-dir");
    fs::write(&not_a_dir, "x").unwrap();
    let script = setup.script(&two_good_replies());
    let output = setup.classify(&[
        "--provider",
        "mock",
        "--mock-script",
        script.to_str().unwrap(),
        "--record",
        not_a_dir.to_str().unwrap(),
    ]);

    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("2 cassettes could not be written"));
    // The replies themselves were fine, so both files are classified.
    assert_eq!(parse(&output)["stats"]["classified"], 2);
}

#[test]
fn record_and_replay_together_is_bad_usage() {
    let setup = Setup::new();
    let dir = setup.tmp.path().to_str().unwrap();
    let output = setup.classify(&["--replay", dir, "--record", dir]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn provider_is_required_without_replay() {
    let setup = Setup::new();
    let output = setup.classify(&[]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn mock_needs_a_script() {
    let setup = Setup::new();
    let output = setup.classify(&["--provider", "mock"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn missing_database_fails_before_any_call() {
    let tmp = TempDir::new().unwrap();
    let output = docpack()
        .arg("classify")
        .arg("--db")
        .arg(tmp.path().join("missing.sqlite"))
        .arg("--replay")
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("run `docpack index` first"));
    assert!(!tmp.path().join("missing.sqlite").exists());
}

#[test]
fn human_output_without_json() {
    let setup = Setup::new();
    let script = setup.script(&two_good_replies());
    let output = docpack()
        .arg("classify")
        .arg("--db")
        .arg(&setup.db)
        .arg("--config")
        .arg(&setup.config)
        .args(["--provider", "mock", "--mock-script"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "docpack failed: {}",
        stderr(&output)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("p60-2025-26.pdf: p60 (0.93, fallback level 0)"));
    assert!(stdout.contains("Classified 2 files, 0 errors."));
}

/// A Keychain service that must hold no key. The live test points the binary at it, so
/// even if the `--mock-script` guard regressed, no real key could be read.
const NO_KEY_SERVICE: &str = "aidm-test-no-such-key";

/// Fails the test if `NO_KEY_SERVICE` holds a Keychain item: then the live test could
/// read a real key. Off macOS there is no Keychain, so no key can be read at all.
fn assert_no_keychain_key() {
    if cfg!(target_os = "macos") {
        let found = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", NO_KEY_SERVICE])
            .output()
            .expect("cannot run security");
        assert!(
            !found.status.success(),
            "Keychain holds an item under {NO_KEY_SERVICE}; remove it before running tests"
        );
    }
}

/// `--provider live` with a script is refused before any key read. If that guard broke,
/// the key service is empty and the config points at a dead port.
#[test]
fn mock_script_with_live_is_refused() {
    assert_no_keychain_key();
    let setup = Setup::new();
    fs::write(&setup.config, "base_url = \"http://127.0.0.1:1\"\n").unwrap();
    let script = setup.script(&two_good_replies());
    let output = docpack()
        .arg("classify")
        .arg("--db")
        .arg(&setup.db)
        .arg("--config")
        .arg(&setup.config)
        .arg("--json")
        .args(["--provider", "live", "--mock-script"])
        .arg(&script)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("--mock-script only works with --provider mock"));
    assert!(output.stdout.is_empty());
}

/// Without the guard, the same setup stops at the key read: the fake service has no key.
#[test]
fn live_with_the_test_key_service_reads_no_key() {
    assert_no_keychain_key();
    let setup = Setup::new();
    fs::write(&setup.config, "base_url = \"http://127.0.0.1:1\"\n").unwrap();
    let output = docpack()
        .arg("classify")
        .arg("--db")
        .arg(&setup.db)
        .arg("--config")
        .arg(&setup.config)
        .arg("--json")
        .args(["--provider", "live"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    // Stopped at the key read (macOS: no item; elsewhere: no Keychain), before any call.
    let err = stderr(&output);
    assert!(
        err.contains("no API key in Keychain under service 'aidm-test-no-such-key'")
            || err.contains("needs the macOS Keychain"),
        "{err}"
    );
}

/// One unreadable file is an entry in `errors`; the others are still classified, and
/// the exit code is 0 (partial success, docs/cli.md).
#[test]
fn a_bad_file_is_an_error_entry_and_the_rest_are_classified() {
    let setup = Setup::new();
    // Not a PDF inside. Sorted first by path, so the script's replies still go to the
    // two good files in order.
    let broken = setup.tmp.path().join("docs/broken.pdf");
    fs::write(&broken, b"synthetic, not a pdf").unwrap();
    docpack()
        .arg("index")
        .arg(setup.tmp.path().join("docs"))
        .arg("--db")
        .arg(&setup.db)
        .assert()
        .success();
    let script = setup.script(&two_good_replies());
    let output = setup.classify(&[
        "--provider",
        "mock",
        "--mock-script",
        script.to_str().unwrap(),
    ]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let out = parse(&output);
    assert_eq!(out["stats"]["classified"], 2);
    assert_eq!(out["stats"]["errors"], 1);
    assert_eq!(keys(&out["errors"][0]), ["path", "reason"]);
    assert!(
        out["errors"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("broken.pdf")
    );
    assert_eq!(out["errors"][0]["reason"], "the PDF could not be read");
    assert_eq!(out["files"][0]["doc_type"], "p60");
    assert_eq!(out["files"][1]["doc_type"], "passport");
    assert!(stderr(&output).contains("warning: "));
}
