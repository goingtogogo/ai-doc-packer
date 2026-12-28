//! Helpers shared by the pack, agent, apply and ask tests. Each test file uses only some.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::{Value, json};
use tempfile::TempDir;

pub fn docpack() -> Command {
    let mut cmd = Command::cargo_bin("docpack").expect("docpack binary not built");
    // No test may reach the real key, also one that runs `--provider live` by mistake.
    cmd.env("AIDM_KEYCHAIN_SERVICE", NO_KEY_SERVICE);
    cmd
}

/// A §7.3 reply. `dates` = [issue, expiry, period start, period end].
pub fn reply(doc_type: &str, name: &str, dates: [Option<&str>; 4]) -> Value {
    let content = json!({
        "doc_type": doc_type,
        "confidence": 0.95,
        "person_name": name,
        "issue_date": dates[0],
        "expiry_date": dates[1],
        "period_start": dates[2],
        "period_end": dates[3],
        "issuer": "Example issuer",
        "evidence": "synthetic"
    });
    json!({
        "kind": "reply",
        "content": content.to_string(),
        "finish_reason": "stop",
        "usage": { "input_tokens": 500, "output_tokens": 60 }
    })
}

/// One file for a test: (name in the temp folder, corpus file it is copied from, the
/// mock reply that classifies it). Distinct corpus files have distinct content (hash).
pub type File = (&'static str, &'static str, Value);

/// The main scenario. The two `c-p60` files are the same content: one document, and
/// `c-p60 (1).pdf` is how a browser names a re-download.
pub fn basic_files() -> Vec<File> {
    let p60 = reply(
        "p60",
        "Priya Example",
        [
            Some("2026-05-20"),
            None,
            Some("2025-04-06"),
            Some("2026-04-05"),
        ],
    );
    vec![
        (
            "a-passport-new.pdf",
            "priya/passport.pdf",
            reply(
                "passport",
                "Priya Example",
                [Some("2022-06-01"), Some("2032-05-31"), None, None],
            ),
        ),
        // Expired: left out by `not_expired`.
        (
            "b-passport-old.pdf",
            "priya/driving-licence.pdf",
            reply(
                "passport",
                "Priya Example",
                [Some("2012-01-01"), Some("2022-01-01"), None, None],
            ),
        ),
        ("c-p60 (1).pdf", "priya/p60-2025-26.pdf", p60.clone()),
        ("c-p60.pdf", "priya/p60-2025-26.pdf", p60),
        // Someone else's name: `name_matches_owner` fails.
        (
            "d-bill.pdf",
            "priya/utility-bill-2026-11.pdf",
            reply(
                "utility_bill",
                "Sam Other",
                [Some("2026-11-01"), None, None, None],
            ),
        ),
        (
            "e-evisa.pdf",
            "priya/evisa-status.pdf",
            reply(
                "evisa",
                "Priya Example",
                [Some("2026-10-05"), Some("2029-08-31"), None, None],
            ),
        ),
    ]
}

/// A monthly payslip or statement for `start` to `end`.
pub fn period(doc_type: &str, start: &'static str, end: &'static str) -> Value {
    reply(
        doc_type,
        "Priya Example",
        [Some(end), None, Some(start), Some(end)],
    )
}

/// Multi-file slots as of 2026-12-10: payslips with a gap, a re-issue and one from the
/// future; an old and a current statement; P60s for two years.
pub fn multi_files() -> Vec<File> {
    vec![
        (
            "pay-2026-05.pdf",
            "jordan/payslip-2026-09.pdf",
            period("payslip", "2026-05-01", "2026-05-31"),
        ),
        (
            "pay-2026-05-reissued.pdf",
            "jordan/payslip-2026-10.pdf",
            period("payslip", "2026-05-01", "2026-05-31"),
        ),
        (
            "pay-2026-06.pdf",
            "jordan/payslip-2026-11.pdf",
            period("payslip", "2026-06-01", "2026-06-30"),
        ),
        (
            "pay-2026-09.pdf",
            "jordan/bank-statement-2026-09.pdf",
            period("payslip", "2026-09-01", "2026-09-30"),
        ),
        (
            "pay-2026-10.pdf",
            "jordan/bank-statement-2026-10.pdf",
            period("payslip", "2026-10-01", "2026-10-31"),
        ),
        (
            "pay-2026-11.pdf",
            "jordan/bank-statement-2026-11.pdf",
            period("payslip", "2026-11-01", "2026-11-30"),
        ),
        (
            "pay-2026-12.pdf",
            "jordan/brp.pdf",
            period("payslip", "2026-12-01", "2026-12-31"),
        ),
        (
            "statement-2025-q4.pdf",
            "jordan/tenancy-agreement.pdf",
            period("bank_statement", "2025-10-01", "2025-12-31"),
        ),
        (
            "statement-2026-q3.pdf",
            "jordan/employment-letter.pdf",
            period("bank_statement", "2026-09-01", "2026-11-30"),
        ),
        (
            "p60-2024-25.pdf",
            "jordan/p45-old-mill-sample-co.pdf",
            period("p60", "2024-04-06", "2025-04-05"),
        ),
        (
            "p60-2025-26.pdf",
            "jordan/p60-2025-26.pdf",
            period("p60", "2025-04-06", "2026-04-05"),
        ),
    ]
}

/// The repo's `packs/` folder. Tests run from `crates/cli`, where the default `packs`
/// does not exist, so every run names it unless the test gives its own.
pub fn repo_packs() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs")
}

/// A temp folder with the copied files indexed, and (if asked) classified by the mock.
pub struct Setup {
    pub tmp: TempDir,
    pub db: PathBuf,
}

impl Setup {
    pub fn new(classify: bool) -> Setup {
        Setup::with(basic_files(), classify)
    }

    pub fn with(mut files: Vec<File>, classify: bool) -> Setup {
        // `docpack classify` takes files in path order, so the replies must be too.
        files.sort_by(|a, b| a.0.cmp(b.0));
        let tmp = TempDir::new().unwrap();
        let docs = tmp.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1");
        for (name, source, _) in &files {
            fs::copy(corpus.join(source), docs.join(name)).unwrap();
        }
        let db = tmp.path().join("index.sqlite");
        docpack()
            .arg("index")
            .arg(&docs)
            .arg("--db")
            .arg(&db)
            .assert()
            .success();
        if classify {
            let replies: Vec<Value> = files.into_iter().map(|(_, _, reply)| reply).collect();
            let script = tmp.path().join("script.json");
            fs::write(&script, Value::from(replies).to_string()).unwrap();
            docpack()
                .arg("classify")
                .arg("--db")
                .arg(&db)
                // Missing on purpose: the built-in defaults, never the owner's config.
                .arg("--config")
                .arg(tmp.path().join("provider.toml"))
                .args(["--provider", "mock", "--mock-script"])
                .arg(&script)
                .assert()
                .success();
        }
        Setup { tmp, db }
    }

    /// `docpack pack <args> --db ..`, with the repo's packs unless `args` names a folder,
    /// and rules only (`--no-planner`) unless `args` names a provider or `--replay`.
    pub fn pack(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = docpack();
        cmd.arg("pack").args(args).arg("--db").arg(&self.db);
        if !args.contains(&"--packs-dir") {
            cmd.arg("--packs-dir").arg(repo_packs());
        }
        if !args.contains(&"--provider") && !args.contains(&"--replay") {
            cmd.arg("--no-planner");
        }
        cmd.output().expect("failed to run docpack")
    }

    /// `docpack pack <id> --as-of <date> --owner "Priya Example" --json` plus `extra`.
    pub fn pack_json(&self, id: &str, as_of: &str, extra: &[&str]) -> Value {
        let mut args = vec![id, "--as-of", as_of, "--owner", "Priya Example", "--json"];
        args.extend_from_slice(extra);
        let output = self.pack(&args);
        assert!(
            output.status.success(),
            "docpack failed: {}",
            stderr(&output)
        );
        serde_json::from_slice(&output.stdout).expect("stdout is not one JSON document")
    }
}

pub fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

pub fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

/// The requirement with this id.
pub fn req<'a>(out: &'a Value, id: &str) -> &'a Value {
    out["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no requirement {id}"))
}

/// The file names in a requirement's `chosen` or `rejected` list.
pub fn names(files: &Value) -> Vec<String> {
    files
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let path = f["path"].as_str().unwrap();
            Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

pub fn check<'a>(checks: &'a Value, name: &str) -> &'a Value {
    checks
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == name)
        .unwrap_or_else(|| panic!("no check {name}"))
}

/// A mock model turn that calls `propose_pack` for `uk-visa` with these items:
/// (requirement id, doc ids, rationale).
pub fn propose(items: &[(&str, &[&str], &str)]) -> Value {
    let items: Vec<Value> = items
        .iter()
        .map(|(id, docs, why)| json!({ "requirement_id": id, "doc_ids": docs, "rationale": why }))
        .collect();
    json!({
        "kind": "reply",
        "content": "",
        "tool_calls": [{
            "id": "call-1",
            "name": "propose_pack",
            "arguments": json!({ "pack_id": "uk-visa", "items": items }).to_string()
        }],
        "finish_reason": "tool_calls",
        "usage": { "input_tokens": 900, "output_tokens": 80 }
    })
}

/// The agent's closing turn after a proposal: text, no tool call.
pub fn done() -> Value {
    json!({
        "kind": "reply",
        "content": "The pack is planned.",
        "finish_reason": "stop",
        "usage": { "input_tokens": 950, "output_tokens": 10 }
    })
}

/// A plan for `uk-visa` over `basic_files`, with `passport` as given.
pub fn visa_plan(passport: &str) -> Value {
    propose(&[
        ("passport", &[passport], "The passport the owner has."),
        (
            "right_to_work",
            &["d5"],
            "The eVisa shows the right to work.",
        ),
        ("p60", &["d3"], "P60 for the latest tax year."),
        ("payslips", &[], "No payslips were found."),
        ("bank_statements", &[], "No statements were found."),
        ("proof_of_address", &[], "The only bill is in another name."),
    ])
}

impl Setup {
    /// Writes a mock script (an array of steps) and returns its path.
    pub fn script(&self, steps: Value) -> PathBuf {
        let path = self.tmp.path().join("plan-script.json");
        fs::write(&path, steps.to_string()).unwrap();
        path
    }

    /// The `pack_json` run with the planner answered by `steps`.
    pub fn plan_json(&self, steps: Value) -> (Value, String) {
        let script = self.script(steps);
        let output = self.pack_owned(&self.planner_args(&script));
        assert!(
            output.status.success(),
            "docpack failed: {}",
            stderr(&output)
        );
        let out = serde_json::from_slice(&output.stdout).expect("stdout is not one JSON document");
        (out, stderr(&output))
    }

    /// `uk-visa` as of 2026-12-10 with the mock planner, plus the config flag.
    pub fn planner_args(&self, script: &Path) -> Vec<String> {
        let mut args = self.config_args();
        args.extend(
            ["--provider", "mock", "--mock-script"]
                .iter()
                .map(|a| a.to_string()),
        );
        args.push(script.to_string_lossy().into_owned());
        args
    }

    /// `uk-visa --as-of 2026-12-10 --owner .. --json --config <missing file>`: a missing
    /// config means the built-in defaults, never the owner's config.
    pub fn config_args(&self) -> Vec<String> {
        let config = self.tmp.path().join("provider.toml");
        let mut args: Vec<String> = [
            "uk-visa",
            "--as-of",
            "2026-12-10",
            "--owner",
            "Priya Example",
            "--json",
            "--config",
        ]
        .iter()
        .map(|a| a.to_string())
        .collect();
        args.push(config.to_string_lossy().into_owned());
        args
    }

    pub fn pack_owned(&self, args: &[String]) -> std::process::Output {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.pack(&args)
    }
}

/// The rules-only answer for `basic_files`, for comparing a fallback run with.
pub fn rules_only(setup: &Setup) -> Value {
    setup.pack_json("uk-visa", "2026-12-10", &[])
}

/// A Keychain service that must hold no key (as in the classify tests).
pub const NO_KEY_SERVICE: &str = "aidm-test-no-such-key";

impl Setup {
    /// Runs `docpack <args> --db ..`.
    pub fn run(&self, args: &[&str]) -> std::process::Output {
        docpack()
            .args(args)
            .arg("--db")
            .arg(&self.db)
            .output()
            .expect("failed to run docpack")
    }

    /// A rules-only `uk-visa` plan for `basic_files`; returns its id.
    pub fn saved_plan(&self) -> String {
        let out = self.pack_json("uk-visa", "2026-12-10", &[]);
        out["plan_id"].as_i64().unwrap().to_string()
    }

    /// `docpack apply <plan> --to <dir> --json`, which must succeed.
    pub fn apply_json(&self, plan_id: &str, to: &Path) -> Value {
        let packs = repo_packs();
        let output = self.run(&[
            "apply",
            plan_id,
            "--to",
            to.to_str().unwrap(),
            "--packs-dir",
            packs.to_str().unwrap(),
            "--json",
        ]);
        assert!(
            output.status.success(),
            "docpack failed: {}",
            stderr(&output)
        );
        serde_json::from_slice(&output.stdout).expect("stdout is not one JSON document")
    }
}

impl Setup {
    /// `docpack ask <question> --json` as of 2026-12-10, answered by the mock `steps`.
    pub fn ask(&self, question: &str, steps: Value) -> std::process::Output {
        let script = self.script(steps);
        docpack()
            .args([
                "ask",
                question,
                "--as-of",
                "2026-12-10",
                "--owner",
                "Priya Example",
            ])
            .args(["--json", "--provider", "mock", "--mock-script"])
            .arg(&script)
            .arg("--config")
            .arg(self.tmp.path().join("provider.toml"))
            .arg("--packs-dir")
            .arg(repo_packs())
            .arg("--db")
            .arg(&self.db)
            .output()
            .expect("failed to run docpack")
    }
}

/// A model turn that calls `undo_last_apply`.
pub fn undo_call() -> Value {
    json!({
        "kind": "reply",
        "content": "",
        "tool_calls": [{ "id": "call-u", "name": "undo_last_apply", "arguments": "{}" }],
        "finish_reason": "tool_calls",
        "usage": { "input_tokens": 900, "output_tokens": 10 }
    })
}
