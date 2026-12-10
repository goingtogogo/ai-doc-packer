//! Integration tests for `aidm pack`. They pin the `--json` contract (docs/cli.md) the
//! eval harness depends on. Classifications come from `aidm classify` with the mock
//! provider, never a live model (CLAUDE.md "Money"). The files are synthetic text-layer
//! PDFs from the fixture corpus, copied under new names into a temp folder: what they
//! "are" is set by the mock replies, so each test controls every date and name.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::{Value, json};
use tempfile::TempDir;

fn aidm() -> Command {
    Command::cargo_bin("aidm").expect("aidm binary not built")
}

/// A §7.3 reply. `dates` = [issue, expiry, period start, period end].
fn reply(doc_type: &str, name: &str, dates: [Option<&str>; 4]) -> Value {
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
type File = (&'static str, &'static str, Value);

/// The main scenario. The two `c-p60` files are the same content: one document, and
/// `c-p60 (1).pdf` is how a browser names a re-download.
fn basic_files() -> Vec<File> {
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
fn period(doc_type: &str, start: &'static str, end: &'static str) -> Value {
    reply(
        doc_type,
        "Priya Example",
        [Some(end), None, Some(start), Some(end)],
    )
}

/// Slots that take several files, as of 2026-12-10: payslips with an old gap (no July),
/// a re-issued old month and one from the future; an old bank statement next to a
/// current quarterly one; P60s for two tax years.
fn multi_files() -> Vec<File> {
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
fn repo_packs() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs")
}

/// A temp folder with the copied files indexed, and (if asked) classified by the mock.
struct Setup {
    tmp: TempDir,
    db: PathBuf,
}

impl Setup {
    fn new(classify: bool) -> Setup {
        Setup::with(basic_files(), classify)
    }

    fn with(mut files: Vec<File>, classify: bool) -> Setup {
        // `aidm classify` takes files in path order, so the replies must be too.
        files.sort_by(|a, b| a.0.cmp(b.0));
        let tmp = TempDir::new().unwrap();
        let docs = tmp.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1");
        for (name, source, _) in &files {
            fs::copy(corpus.join(source), docs.join(name)).unwrap();
        }
        let db = tmp.path().join("index.sqlite");
        aidm()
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
            aidm()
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

    /// `aidm pack <args> --db ..`, with the repo's packs unless `args` names a folder,
    /// and rules only (`--no-planner`) unless `args` names a provider or `--replay`.
    fn pack(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = aidm();
        cmd.arg("pack").args(args).arg("--db").arg(&self.db);
        if !args.contains(&"--packs-dir") {
            cmd.arg("--packs-dir").arg(repo_packs());
        }
        if !args.contains(&"--provider") && !args.contains(&"--replay") {
            cmd.arg("--no-planner");
        }
        cmd.output().expect("failed to run aidm")
    }

    /// `aidm pack <id> --as-of <date> --owner "Priya Example" --json` plus `extra`.
    fn pack_json(&self, id: &str, as_of: &str, extra: &[&str]) -> Value {
        let mut args = vec![id, "--as-of", as_of, "--owner", "Priya Example", "--json"];
        args.extend_from_slice(extra);
        let output = self.pack(&args);
        assert!(output.status.success(), "aidm failed: {}", stderr(&output));
        serde_json::from_slice(&output.stdout).expect("stdout is not one JSON document")
    }
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

/// The requirement with this id.
fn req<'a>(out: &'a Value, id: &str) -> &'a Value {
    out["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no requirement {id}"))
}

/// The file names in a requirement's `chosen` or `rejected` list.
fn names(files: &Value) -> Vec<String> {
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

fn check<'a>(checks: &'a Value, name: &str) -> &'a Value {
    checks
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == name)
        .unwrap_or_else(|| panic!("no check {name}"))
}

#[test]
fn json_shape_is_pinned() {
    let setup = Setup::new(true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);

    assert_eq!(
        keys(&out),
        [
            "as_of",
            "complete",
            "pack",
            "plan_id",
            "planned_by",
            "requirements",
            "stats",
            "warnings"
        ]
    );
    assert!(out["plan_id"].as_i64().unwrap() > 0);
    assert_eq!(out["planned_by"], "rules");
    assert_eq!(out["warnings"], json!([]));
    assert_eq!(
        out["pack"],
        json!({ "id": "uk-visa", "name": "UK visa application" })
    );
    assert_eq!(out["as_of"], "2026-12-10");
    assert_eq!(out["complete"], false);
    assert_eq!(
        out["stats"],
        json!({ "ok": 3, "problem": 0, "missing": 3, "unclassified_files": 0 })
    );

    // Requirements come in pack order.
    let ids: Vec<&str> = out["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "passport",
            "right_to_work",
            "p60",
            "payslips",
            "bank_statements",
            "proof_of_address"
        ]
    );

    let passport = req(&out, "passport");
    assert_eq!(
        keys(passport),
        [
            "checks",
            "chosen",
            "id",
            "label",
            "optional",
            "rationale",
            "rejected",
            "status"
        ]
    );
    assert_eq!(passport["label"], "Passport");
    assert_eq!(passport["optional"], false);
    assert_eq!(passport["status"], "ok");
    assert_eq!(passport["rationale"], Value::Null);

    let chosen = &passport["chosen"][0];
    assert_eq!(
        keys(chosen),
        [
            "checks",
            "doc_type",
            "hash",
            "path",
            "rationale",
            "rejected_because",
            "rejected_message"
        ]
    );
    assert!(
        chosen["path"]
            .as_str()
            .unwrap()
            .ends_with("a-passport-new.pdf")
    );
    assert_eq!(chosen["hash"].as_str().unwrap().len(), 64);
    assert_eq!(chosen["doc_type"], "passport");
    assert_eq!(chosen["rejected_because"], Value::Null);
    assert_eq!(chosen["rejected_message"], Value::Null);
    assert_eq!(chosen["rationale"], Value::Null);

    let not_expired = check(&chosen["checks"], "not_expired");
    assert_eq!(keys(not_expired), ["check", "outcome", "reason", "value"]);
    assert_eq!(not_expired["outcome"], "pass");
    assert_eq!(not_expired["value"], Value::Null);
    assert!(
        not_expired["reason"]
            .as_str()
            .unwrap()
            .contains("2032-05-31")
    );

    // Set checks: count (with its number), duplicates, then the multi-document rules.
    let set_checks: Vec<&str> = passport["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["check"].as_str().unwrap())
        .collect();
    assert_eq!(set_checks, ["count", "no_duplicate_files", "most_recent"]);
    assert_eq!(check(&passport["checks"], "count")["value"], 1);
}

#[test]
fn expired_passport_is_rejected_and_newest_is_chosen() {
    let setup = Setup::new(true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);
    let passport = req(&out, "passport");
    assert_eq!(names(&passport["chosen"]), ["a-passport-new.pdf"]);
    assert_eq!(names(&passport["rejected"]), ["b-passport-old.pdf"]);
    let old = &passport["rejected"][0];
    assert_eq!(old["rejected_because"], "failed_check");
    assert_eq!(old["rejected_message"], "failed: not_expired");
    assert_eq!(check(&old["checks"], "not_expired")["outcome"], "fail");
}

#[test]
fn most_recent_keeps_only_the_newest_valid_file() {
    let setup = Setup::new(true);
    // Before 2022-01-01 both passports are valid, so `most_recent` picks between them.
    let out = setup.pack_json("uk-visa", "2021-12-01", &[]);
    let passport = req(&out, "passport");
    assert_eq!(passport["status"], "ok");
    assert_eq!(names(&passport["chosen"]), ["a-passport-new.pdf"]);
    assert_eq!(passport["rejected"][0]["rejected_because"], "not_newest");
    assert_eq!(
        passport["rejected"][0]["rejected_message"],
        "a file issued 2022-06-01 is newer"
    );
}

#[test]
fn a_second_copy_of_a_file_is_rejected_as_a_duplicate() {
    let setup = Setup::new(true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);
    let p60 = req(&out, "p60");
    assert_eq!(p60["status"], "ok");
    // `c-p60 (1).pdf` sorts first (space before dot), but the name without ` (1)` is kept.
    assert_eq!(names(&p60["chosen"]), ["c-p60.pdf"]);
    assert_eq!(names(&p60["rejected"]), ["c-p60 (1).pdf"]);
    let copy = &p60["rejected"][0];
    assert_eq!(copy["rejected_because"], "duplicate");
    assert_eq!(
        copy["rejected_message"],
        "same content as another file offered for this slot"
    );
    assert_eq!(copy["hash"], p60["chosen"][0]["hash"]);
    // It shows the first copy's checks: the same content gives the same results.
    assert_eq!(copy["checks"], p60["chosen"][0]["checks"]);
    assert_eq!(
        check(&p60["checks"], "no_duplicate_files")["outcome"],
        "pass"
    );
}

#[test]
fn when_every_copy_is_numbered_the_first_by_path_is_kept() {
    let p60 = period("p60", "2025-04-06", "2026-04-05");
    let files: Vec<File> = vec![
        ("p60 (2).pdf", "priya/p60-2025-26.pdf", p60.clone()),
        ("p60 (1).pdf", "priya/p60-2025-26.pdf", p60),
    ];
    let setup = Setup::with(files, true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);
    let p60 = req(&out, "p60");
    assert_eq!(names(&p60["chosen"]), ["p60 (1).pdf"]);
    assert_eq!(names(&p60["rejected"]), ["p60 (2).pdf"]);
    assert_eq!(p60["rejected"][0]["rejected_because"], "duplicate");
}

#[test]
fn slot_with_no_accepted_file_is_missing() {
    let setup = Setup::new(true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);
    let payslips = req(&out, "payslips");
    assert_eq!(payslips["status"], "missing");
    assert_eq!(payslips["chosen"], json!([]));
    assert_eq!(check(&payslips["checks"], "count")["value"], 3);
    assert_eq!(check(&payslips["checks"], "count")["outcome"], "fail");
    assert_eq!(check(&payslips["checks"], "covers_last_months")["value"], 3);
}

#[test]
fn another_persons_file_is_rejected_and_an_alias_fixes_it() {
    let setup = Setup::new(true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);
    let address = req(&out, "proof_of_address");
    // Only someone else's bill: the owner has none, so the slot is missing.
    assert_eq!(address["status"], "missing");
    assert_eq!(names(&address["rejected"]), ["d-bill.pdf"]);
    let bill = &address["rejected"][0];
    assert_eq!(bill["rejected_because"], "other_person");
    assert_eq!(
        bill["rejected_message"],
        "the name on it does not match the owner"
    );
    assert_eq!(
        check(&bill["checks"], "name_matches_owner")["outcome"],
        "fail"
    );
    // The reason never holds a name (spec §11).
    assert!(!bill.to_string().contains("Sam Other"));

    let out = setup.pack_json("uk-visa", "2026-12-10", &["--owner-alias", "Sam Other"]);
    assert_eq!(req(&out, "proof_of_address")["status"], "ok");
}

#[test]
fn other_person_wins_over_a_failed_check_in_every_slot() {
    // Someone else's expired passport, current P60 and payslips.
    let other = "Sam Other";
    let files: Vec<File> = vec![
        (
            "a-passport.pdf",
            "priya/passport.pdf",
            reply(
                "passport",
                "Priya Example",
                [Some("2022-06-01"), Some("2032-05-31"), None, None],
            ),
        ),
        (
            "b-passport-other-expired.pdf",
            "jordan/passport-old.pdf",
            reply(
                "passport",
                other,
                [Some("2012-01-01"), Some("2022-01-01"), None, None],
            ),
        ),
        (
            "p60-other.pdf",
            "jordan/p60-2025-26.pdf",
            reply(
                "p60",
                other,
                [None, None, Some("2025-04-06"), Some("2026-04-05")],
            ),
        ),
        (
            "pay-other.pdf",
            "jordan/payslip-2026-11.pdf",
            reply(
                "payslip",
                other,
                [None, None, Some("2026-11-01"), Some("2026-11-30")],
            ),
        ),
    ];
    let setup = Setup::with(files, true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);

    let passport = req(&out, "passport");
    assert_eq!(names(&passport["chosen"]), ["a-passport.pdf"]);
    let old = &passport["rejected"][0];
    assert_eq!(old["rejected_because"], "other_person");
    assert_eq!(check(&old["checks"], "not_expired")["outcome"], "fail");
    assert_eq!(
        check(&old["checks"], "name_matches_owner")["outcome"],
        "fail"
    );

    for id in ["p60", "payslips"] {
        let slot = req(&out, id);
        assert_eq!(slot["chosen"], json!([]), "{id}");
        assert_eq!(slot["status"], "missing", "{id}");
        assert_eq!(slot["rejected"][0]["rejected_because"], "other_person");
    }
    assert!(!out.to_string().contains(other));
}

#[test]
fn the_as_of_date_decides_the_outcome() {
    let setup = Setup::new(true);
    let before = setup.pack_json("uk-visa", "2026-12-10", &[]);
    assert_eq!(req(&before, "p60")["status"], "ok");
    // After 5 April 2027 the latest complete tax year is 2026-27: the P60 is too old.
    let after = setup.pack_json("uk-visa", "2027-05-01", &[]);
    let p60 = req(&after, "p60");
    assert_eq!(p60["status"], "problem");
    assert_eq!(check(&p60["checks"], "latest_tax_year")["outcome"], "fail");
}

#[test]
fn an_empty_optional_slot_is_ok() {
    let setup = Setup::new(true);
    let out = setup.pack_json("rental", "2026-12-10", &[]);
    assert_eq!(out["pack"]["id"], "rental");
    let letter = req(&out, "employment_letter");
    assert_eq!(letter["optional"], true);
    assert_eq!(letter["status"], "ok");
    assert_eq!(letter["chosen"], json!([]));
}

#[test]
fn before_classify_every_slot_is_missing() {
    let setup = Setup::new(false);
    let output = setup.pack(&["uk-visa", "--as-of", "2026-12-10", "--owner", "P", "--json"]);
    assert!(output.status.success(), "aidm failed: {}", stderr(&output));
    assert!(stderr(&output).contains("no classified files; run `aidm classify` first"));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["stats"]["missing"], 6);
    // Six files, but the two P60 copies are one content.
    assert_eq!(out["stats"]["unclassified_files"], 5);
}

#[test]
fn human_output_without_json() {
    let setup = Setup::new(true);
    let output = setup.pack(&[
        "uk-visa",
        "--as-of",
        "2026-12-10",
        "--owner",
        "Priya Example",
    ]);
    assert!(output.status.success(), "aidm failed: {}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("UK visa application as of 2026-12-10 (plan 1, picked by rules)"));
    assert!(stdout.contains("passport: ok (a-passport-new.pdf)"));
    assert!(stdout.contains("payslips: missing ()"));
    assert!(stdout.contains("3 ok, 0 problem, 3 missing."));
}

#[test]
fn multi_file_slots_keep_only_what_the_rules_need() {
    let setup = Setup::with(multi_files(), true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);

    // Payslips: the re-issued old month is a near duplicate of the old month. The future
    // one is left out first, then everything before the 3-month window back from the
    // newest end (2026-11-30), which drops the old gap. What is left passes
    // `consecutive_months`.
    let payslips = req(&out, "payslips");
    assert_eq!(payslips["status"], "ok", "{payslips:#}");
    assert_eq!(
        names(&payslips["chosen"]),
        ["pay-2026-09.pdf", "pay-2026-10.pdf", "pay-2026-11.pdf"]
    );
    let rejected: Vec<(String, &Value)> = names(&payslips["rejected"])
        .into_iter()
        .zip(payslips["rejected"].as_array().unwrap())
        .map(|(name, file)| (name, &file["rejected_because"]))
        .collect();
    assert_eq!(
        rejected,
        [
            (
                "pay-2026-05-reissued.pdf".to_string(),
                &json!("outside_window")
            ),
            // Same template, person and month as the re-issued one: a near duplicate.
            // The first by path is kept (both are PDFs with a text layer).
            ("pay-2026-05.pdf".to_string(), &json!("duplicate")),
            ("pay-2026-06.pdf".to_string(), &json!("outside_window")),
            ("pay-2026-12.pdf".to_string(), &json!("ends_after_as_of")),
        ]
    );
    assert_eq!(
        payslips["rejected"][2]["rejected_message"],
        "period ends 2026-06-30, before the 3-month window 2026-09-01 to 2026-11-30"
    );
    assert_eq!(
        payslips["rejected"][3]["rejected_message"],
        "period ends 2026-12-31, after the as-of date 2026-12-10"
    );
    assert_eq!(
        check(&payslips["checks"], "consecutive_months")["outcome"],
        "pass"
    );

    // Bank statements: the old one is outside the window of the current quarterly one.
    let statements = req(&out, "bank_statements");
    assert_eq!(statements["status"], "ok");
    assert_eq!(names(&statements["chosen"]), ["statement-2026-q3.pdf"]);
    assert_eq!(names(&statements["rejected"]), ["statement-2025-q4.pdf"]);
    assert_eq!(
        statements["rejected"][0]["rejected_because"],
        "outside_window"
    );

    // P60: only the latest complete tax year is kept.
    let p60 = req(&out, "p60");
    assert_eq!(p60["status"], "ok");
    assert_eq!(names(&p60["chosen"]), ["p60-2025-26.pdf"]);
    assert_eq!(names(&p60["rejected"]), ["p60-2024-25.pdf"]);
    assert_eq!(
        p60["rejected"][0]["rejected_because"],
        "not_latest_tax_year"
    );
    assert_eq!(
        p60["rejected"][0]["rejected_message"],
        "not for the tax year 2025-04-06 to 2026-04-05"
    );
}

#[test]
fn with_no_p60_for_the_latest_year_all_are_kept_and_the_rule_reports_it() {
    let setup = Setup::with(multi_files(), true);
    // On 2027-05-01 the latest complete tax year is 2026-27: neither P60 matches.
    let out = setup.pack_json("uk-visa", "2027-05-01", &[]);
    let p60 = req(&out, "p60");
    assert_eq!(p60["status"], "problem");
    assert_eq!(
        names(&p60["chosen"]),
        ["p60-2024-25.pdf", "p60-2025-26.pdf"]
    );
    assert_eq!(check(&p60["checks"], "latest_tax_year")["outcome"], "fail");
}

#[test]
fn as_of_defaults_to_today() {
    let setup = Setup::new(true);
    let output = setup.pack(&["uk-visa", "--owner", "Priya Example", "--json"]);
    assert!(output.status.success(), "aidm failed: {}", stderr(&output));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    let as_of = out["as_of"].as_str().unwrap();
    // Checked by shape only: comparing with the test's own clock could break at midnight.
    let parts: Vec<&str> = as_of.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [4, 2, 2],
        "{as_of}"
    );
    assert!(
        as_of.chars().all(|c| c.is_ascii_digit() || c == '-'),
        "{as_of}"
    );
}

#[test]
fn a_new_pack_in_the_packs_dir_works_without_a_rebuild() {
    let setup = Setup::new(true);
    let packs = setup.tmp.path().join("my-packs");
    fs::create_dir_all(&packs).unwrap();
    fs::write(
        packs.join("id-only.yaml"),
        "id: id-only\nname: Just ID\nrequirements:\n  - id: passport\n    label: Passport\n    doc_types: [passport]\n    count: 1\n    rules: [not_expired]\n",
    )
    .unwrap();
    let packs_arg = packs.to_str().unwrap();
    let out = setup.pack_json("id-only", "2026-12-10", &["--packs-dir", packs_arg]);
    assert_eq!(out["pack"], json!({ "id": "id-only", "name": "Just ID" }));
    assert_eq!(out["requirements"].as_array().unwrap().len(), 1);
    // No `most_recent` in this pack: both valid passports would stay, but the old one
    // has expired, so only the new one is chosen.
    assert_eq!(
        names(&req(&out, "passport")["chosen"]),
        ["a-passport-new.pdf"]
    );
    assert_eq!(out["complete"], true);
}

#[test]
fn a_pack_whose_id_does_not_match_its_file_is_refused() {
    let setup = Setup::new(false);
    let packs = setup.tmp.path().join("my-packs");
    fs::create_dir_all(&packs).unwrap();
    let yaml = fs::read_to_string(repo_packs().join("rental.yaml")).unwrap();
    fs::write(packs.join("renting.yaml"), yaml).unwrap();
    let output = setup.pack(&[
        "renting",
        "--as-of",
        "2026-12-10",
        "--owner",
        "P",
        "--packs-dir",
        packs.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("has `id: rental`; it must match the file name"));
}

#[test]
fn unknown_pack_fails_and_lists_the_packs() {
    let setup = Setup::new(false);
    let output = setup.pack(&["mortgage", "--as-of", "2026-12-10", "--owner", "P"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("(available: rental, uk-visa)"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_pack_id_with_a_path_in_it_is_refused() {
    let setup = Setup::new(false);
    let output = setup.pack(&["../packs/uk-visa", "--as-of", "2026-12-10", "--owner", "P"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("may only hold a-z, 0-9 and `-`"));
}

#[test]
fn bad_date_is_bad_usage() {
    let setup = Setup::new(false);
    let output = setup.pack(&["uk-visa", "--as-of", "10/12/2026", "--owner", "P"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("YYYY-MM-DD"));
}

#[test]
fn owner_is_required() {
    let setup = Setup::new(false);
    let output = setup.pack(&["uk-visa", "--as-of", "2026-12-10"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn missing_database_fails() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("missing.sqlite");
    let output = aidm()
        .args([
            "pack",
            "uk-visa",
            "--as-of",
            "2026-12-10",
            "--owner",
            "P",
            "--no-planner",
            "--db",
        ])
        .arg(&missing)
        .arg("--packs-dir")
        .arg(repo_packs())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("run `aidm index` and `aidm classify` first"));
    assert!(!missing.exists());
}

// ---- The planner (spec §7.4, §7.5), with the mock provider only ----
//
// The planner names documents `d1`, `d2`, ... over the classified files in path order,
// one per content. In `basic_files`: d1 a-passport-new, d2 b-passport-old, d3 the P60
// (both copies), d4 d-bill (someone else's), d5 e-evisa.

/// A mock model turn that calls `propose_plan` with these items:
/// (requirement id, doc ids, rationale).
fn propose(items: &[(&str, &[&str], &str)]) -> Value {
    let items: Vec<Value> = items
        .iter()
        .map(|(id, docs, why)| json!({ "requirement_id": id, "doc_ids": docs, "rationale": why }))
        .collect();
    json!({
        "kind": "reply",
        "content": "",
        "tool_calls": [{
            "id": "call-1",
            "name": "propose_plan",
            "arguments": json!({ "items": items }).to_string()
        }],
        "finish_reason": "tool_calls",
        "usage": { "input_tokens": 900, "output_tokens": 80 }
    })
}

/// A plan for `uk-visa` over `basic_files`, with `passport` as given.
fn visa_plan(passport: &str) -> Value {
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
    fn script(&self, steps: Value) -> PathBuf {
        let path = self.tmp.path().join("plan-script.json");
        fs::write(&path, steps.to_string()).unwrap();
        path
    }

    /// The `pack_json` run with the planner answered by `steps`.
    fn plan_json(&self, steps: Value) -> (Value, String) {
        let script = self.script(steps);
        let output = self.pack_owned(&self.planner_args(&script));
        assert!(output.status.success(), "aidm failed: {}", stderr(&output));
        let out = serde_json::from_slice(&output.stdout).expect("stdout is not one JSON document");
        (out, stderr(&output))
    }

    /// `uk-visa` as of 2026-12-10 with the mock planner, plus the config flag.
    fn planner_args(&self, script: &Path) -> Vec<String> {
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
    fn config_args(&self) -> Vec<String> {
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

    fn pack_owned(&self, args: &[String]) -> std::process::Output {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.pack(&args)
    }
}

#[test]
fn the_planner_fills_the_rationale_and_verify_sets_the_status() {
    let setup = Setup::new(true);
    let (out, _) = setup.plan_json(json!([visa_plan("d1")]));
    assert_eq!(out["planned_by"], "model");
    assert_eq!(out["warnings"], json!([]));
    assert!(out["plan_id"].as_i64().unwrap() > 0);

    let passport = req(&out, "passport");
    assert_eq!(passport["status"], "ok");
    assert_eq!(passport["rationale"], "The passport the owner has.");
    assert_eq!(names(&passport["chosen"]), ["a-passport-new.pdf"]);
    // One reason per requirement: a file's own rationale stays null.
    assert_eq!(passport["chosen"][0]["rationale"], Value::Null);
    // A file the model left out is listed with why the rules would leave it out too.
    assert_eq!(names(&passport["rejected"]), ["b-passport-old.pdf"]);
    assert_eq!(passport["rejected"][0]["rejected_because"], "failed_check");

    // The planner saw one P60; it is shown under the copy without ` (1)`.
    let p60 = req(&out, "p60");
    assert_eq!(p60["status"], "ok");
    assert_eq!(names(&p60["chosen"]), ["c-p60.pdf"]);
    assert_eq!(p60["rejected"][0]["rejected_because"], "duplicate");

    let address = req(&out, "proof_of_address");
    assert_eq!(address["status"], "missing");
    assert_eq!(address["rejected"][0]["rejected_because"], "other_person");
    assert_eq!(
        out["stats"],
        json!({ "ok": 3, "problem": 0, "missing": 3, "unclassified_files": 0 })
    );
}

#[test]
fn the_model_cannot_override_a_rule() {
    let setup = Setup::new(true);
    // The expired passport, with a confident reason.
    let (out, _) = setup.plan_json(json!([visa_plan("d2")]));
    assert_eq!(out["planned_by"], "model");
    let passport = req(&out, "passport");
    assert_eq!(passport["status"], "problem");
    assert_eq!(names(&passport["chosen"]), ["b-passport-old.pdf"]);
    assert_eq!(
        check(&passport["chosen"][0]["checks"], "not_expired")["outcome"],
        "fail"
    );
    // Verify finds the newer passport the model left out; the set check says so.
    let most_recent = check(&passport["checks"], "most_recent");
    assert_eq!(most_recent["outcome"], "fail");
    assert!(
        most_recent["reason"]
            .as_str()
            .unwrap()
            .contains("issued 2022-06-01"),
        "{most_recent}"
    );
    // The valid one the model passed over.
    assert_eq!(passport["rejected"][0]["rejected_because"], "not_chosen");
    assert_eq!(
        passport["rejected"][0]["rejected_message"],
        "the planner did not choose it"
    );
    assert_eq!(out["complete"], false);
}

#[test]
fn a_near_copy_of_a_file_the_model_chose_is_listed_as_a_duplicate() {
    // In `multi_files`: d1, d2 the P60s; d3 pay-2026-05-reissued, d4 pay-2026-05 (the
    // same month from the same template), d5 June, d6 to d8 September to November.
    let setup = Setup::with(multi_files(), true);
    let (out, _) = setup.plan_json(json!([propose(&[
        ("passport", &[], "No passport was found."),
        ("right_to_work", &[], "Nothing shows the right to work."),
        ("p60", &["d2"], "P60 for the latest tax year."),
        ("payslips", &["d4", "d5", "d6"], "Three payslips."),
        ("bank_statements", &["d11"], "The current statement."),
        ("proof_of_address", &[], "No bill was found."),
    ])]));
    assert_eq!(out["planned_by"], "model");
    let payslips = req(&out, "payslips");
    assert_eq!(
        names(&payslips["chosen"]),
        ["pay-2026-05.pdf", "pay-2026-06.pdf", "pay-2026-09.pdf"]
    );
    // A gap (no July or August): verify says so, whatever the model thought.
    assert_eq!(payslips["status"], "problem");
    let reissued = payslips["rejected"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| {
            f["path"]
                .as_str()
                .unwrap()
                .ends_with("pay-2026-05-reissued.pdf")
        })
        .unwrap();
    assert_eq!(reissued["rejected_because"], "duplicate");
    assert!(
        reissued["rejected_message"]
            .as_str()
            .unwrap()
            .contains("scan, photo or re-saved copy")
    );
}

/// Pins today's behaviour: verify does not look for near duplicates, so a document and
/// its re-saved copy, both chosen by the model, are both kept. #98 changes this on
/// purpose; update this test with it.
#[test]
fn a_document_and_its_near_copy_both_chosen_by_the_model_are_both_kept() {
    let setup = Setup::with(multi_files(), true);
    // d3 pay-2026-05-reissued and d4 pay-2026-05 are the same month from one template.
    let (out, _) = setup.plan_json(json!([propose(&[
        ("passport", &[], "No passport was found."),
        ("right_to_work", &[], "Nothing shows the right to work."),
        ("p60", &["d2"], "P60 for the latest tax year."),
        ("payslips", &["d3", "d4", "d5"], "Three payslips."),
        ("bank_statements", &["d11"], "The current statement."),
        ("proof_of_address", &[], "No bill was found."),
    ])]));
    let payslips = req(&out, "payslips");
    assert_eq!(
        names(&payslips["chosen"]),
        [
            "pay-2026-05-reissued.pdf",
            "pay-2026-05.pdf",
            "pay-2026-06.pdf"
        ]
    );
    // The hashes differ, so the duplicate check passes.
    assert_eq!(
        check(&payslips["checks"], "no_duplicate_files")["outcome"],
        "pass"
    );
}

/// The rules-only answer for `basic_files`, for comparing a fallback run with.
fn rules_only(setup: &Setup) -> Value {
    setup.pack_json("uk-visa", "2026-12-10", &[])
}

#[test]
fn a_failed_planner_call_falls_back_to_the_rules_with_a_warning() {
    let setup = Setup::new(true);
    let (out, err) = setup.plan_json(json!([
        { "kind": "http", "status": 500, "message": "server said: secret request text" }
    ]));
    assert_eq!(out["planned_by"], "rules");
    let warning = &out["warnings"][0];
    assert_eq!(warning["code"], "planner_failed");
    let message = warning["message"].as_str().unwrap();
    assert!(message.contains("picked by the rules only"), "{message}");
    // The provider's own text may quote the request: never shown.
    assert!(!out.to_string().contains("secret request text"));
    assert!(!err.contains("secret request text"));
    assert!(err.contains("warning: the planner gave no plan"), "{err}");

    let rules = rules_only(&setup);
    assert_eq!(out["requirements"], rules["requirements"]);
    assert_eq!(out["stats"], rules["stats"]);
}

#[test]
fn a_cut_off_planner_reply_falls_back_to_the_rules() {
    let setup = Setup::new(true);
    let (out, _) = setup.plan_json(json!([{
        "kind": "reply",
        "content": "Let me think about",
        "finish_reason": "length",
        "usage": { "input_tokens": 900, "output_tokens": 2048 }
    }]));
    assert_eq!(out["planned_by"], "rules");
    assert_eq!(out["warnings"][0]["code"], "planner_failed");
    assert!(
        out["warnings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("cut off at max_tokens")
    );
}

#[test]
fn a_reply_with_no_plan_falls_back_to_the_rules() {
    let setup = Setup::new(true);
    let (out, _) = setup.plan_json(json!([{
        "kind": "reply",
        "content": "Here is my plan: take the passport.",
        "finish_reason": "stop",
        "usage": { "input_tokens": 900, "output_tokens": 20 }
    }]));
    assert_eq!(out["planned_by"], "rules");
    assert_eq!(out["warnings"][0]["code"], "planner_failed");
    let message = out["warnings"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("without calling propose_plan"),
        "{message}"
    );
}

#[test]
fn a_planner_that_runs_out_of_turns_falls_back_to_the_rules() {
    let setup = Setup::new(true);
    // Eight turns, each a plan that leaves out required slots: refused every time.
    let partial = propose(&[("passport", &["d1"], "The passport.")]);
    let (out, _) = setup.plan_json(Value::from(vec![partial; 8]));
    assert_eq!(out["planned_by"], "rules");
    assert_eq!(out["warnings"][0]["code"], "planner_failed");
    let message = out["warnings"][0]["message"].as_str().unwrap();
    assert!(message.contains("within 8 turns"), "{message}");
}

#[test]
fn a_replay_miss_fails_the_run_with_no_fallback() {
    let setup = Setup::new(true);
    let empty = setup.tmp.path().join("no-cassettes");
    fs::create_dir_all(&empty).unwrap();
    let mut args = setup.config_args();
    args.push("--replay".to_string());
    args.push(empty.to_string_lossy().into_owned());
    let output = setup.pack_owned(&args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        stderr(&output).contains("replay has no cassette for a plan call"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_recorded_plan_replays_the_same() {
    let setup = Setup::new(true);
    let cassettes = setup.tmp.path().join("cassettes");
    let script = setup.script(json!([visa_plan("d1")]));
    let cassettes_arg = cassettes.to_string_lossy().into_owned();
    let mut args = setup.planner_args(&script);
    args.extend(["--record".to_string(), cassettes_arg.clone()]);
    let recorded = setup.pack_owned(&args);
    assert!(recorded.status.success(), "{}", stderr(&recorded));
    let recorded: Value = serde_json::from_slice(&recorded.stdout).unwrap();

    let mut args = setup.config_args();
    args.extend(["--replay".to_string(), cassettes_arg]);
    let replayed = setup.pack_owned(&args);
    assert!(replayed.status.success(), "{}", stderr(&replayed));
    let replayed: Value = serde_json::from_slice(&replayed.stdout).unwrap();
    assert_eq!(replayed["planned_by"], "model");
    assert_eq!(replayed["requirements"], recorded["requirements"]);
    // Each run saves its own plan.
    assert_ne!(replayed["plan_id"], recorded["plan_id"]);
}

#[test]
fn with_nothing_classified_the_planner_is_not_called() {
    let setup = Setup::new(false);
    // An empty script: any model call would fail and show up as `planner_failed`.
    let (out, _) = setup.plan_json(json!([]));
    assert_eq!(out["planned_by"], "rules");
    assert_eq!(out["warnings"][0]["code"], "planner_skipped");
    assert_eq!(out["stats"]["missing"], 6);
}

#[test]
fn the_provider_is_required_unless_no_planner_or_replay() {
    let setup = Setup::new(false);
    let output = aidm()
        .args(["pack", "uk-visa", "--owner", "P", "--db"])
        .arg(&setup.db)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("--provider"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn no_planner_with_a_provider_flag_is_bad_usage() {
    let setup = Setup::new(false);
    for flag in [["--provider", "mock"], ["--replay", "cassettes"]] {
        let output = aidm()
            .args(["pack", "uk-visa", "--owner", "P", "--no-planner"])
            .args(flag)
            .arg("--db")
            .arg(&setup.db)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{flag:?}");
    }
}

/// A Keychain service that must hold no key (as in the classify tests).
const NO_KEY_SERVICE: &str = "aidm-test-no-such-key";

/// `--provider live` stops at the key read: the test service holds no key, and the
/// config points at a dead local port, so no call can be made even if that broke.
#[test]
fn live_planner_with_the_test_key_service_reads_no_key() {
    if cfg!(target_os = "macos") {
        let found = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", NO_KEY_SERVICE])
            .output()
            .expect("cannot run security");
        assert!(!found.status.success(), "Keychain holds {NO_KEY_SERVICE}");
    }
    let setup = Setup::new(true);
    let config = setup.tmp.path().join("dead-port.toml");
    fs::write(&config, "base_url = \"http://127.0.0.1:1\"\n").unwrap();
    let output = aidm()
        .env("AIDM_KEYCHAIN_SERVICE", NO_KEY_SERVICE)
        .args(["pack", "uk-visa", "--as-of", "2026-12-10", "--owner", "P"])
        .args(["--json", "--provider", "live", "--db"])
        .arg(&setup.db)
        .arg("--config")
        .arg(&config)
        .arg("--packs-dir")
        .arg(repo_packs())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let err = stderr(&output);
    assert!(
        err.contains("no API key in Keychain under service 'aidm-test-no-such-key'")
            || err.contains("needs the macOS Keychain"),
        "{err}"
    );
}

// ---- `aidm apply` and `aidm undo` ----

impl Setup {
    /// Runs `aidm <args> --db ..`.
    fn run(&self, args: &[&str]) -> std::process::Output {
        aidm()
            .args(args)
            .arg("--db")
            .arg(&self.db)
            .output()
            .expect("failed to run aidm")
    }

    /// A rules-only `uk-visa` plan for `basic_files`; returns its id.
    fn saved_plan(&self) -> String {
        let out = self.pack_json("uk-visa", "2026-12-10", &[]);
        out["plan_id"].as_i64().unwrap().to_string()
    }

    /// `aidm apply <plan> --to <dir> --json`, which must succeed.
    fn apply_json(&self, plan_id: &str, to: &Path) -> Value {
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
        assert!(output.status.success(), "aidm failed: {}", stderr(&output));
        serde_json::from_slice(&output.stdout).expect("stdout is not one JSON document")
    }
}

#[test]
fn apply_copies_the_plan_and_never_overwrites() {
    let setup = Setup::new(true);
    let plan_id = setup.saved_plan();
    let target = setup.tmp.path().join("out");
    let out = setup.apply_json(&plan_id, &target);

    assert_eq!(keys(&out), ["files", "operation_id", "plan_id"]);
    assert_eq!(out["plan_id"].to_string(), plan_id);
    assert!(out["operation_id"].as_i64().unwrap() > 0);
    // The chosen files in pack order (passport, right to work, P60), then the README.
    assert_eq!(
        names(&out["files"]),
        [
            "01-passport.pdf",
            "02-right-to-work.pdf",
            "03-p60.pdf",
            "README.txt"
        ]
    );
    let first = &out["files"][0];
    assert_eq!(keys(first), ["hash", "path", "source"]);
    assert!(
        first["source"]
            .as_str()
            .unwrap()
            .ends_with("a-passport-new.pdf")
    );
    assert_eq!(out["files"][3]["source"], Value::Null);
    let readme = fs::read_to_string(target.join("README.txt")).unwrap();
    assert!(readme.contains("UK visa application"), "{readme}");
    assert!(readme.contains("Passport"), "{readme}");
    // Copied, not moved.
    assert!(setup.tmp.path().join("docs/a-passport-new.pdf").exists());

    // Again into the same folder: new names, the first copies untouched.
    let again = setup.apply_json(&plan_id, &target);
    assert_eq!(
        names(&again["files"]),
        [
            "01-passport-2.pdf",
            "02-right-to-work-2.pdf",
            "03-p60-2.pdf",
            "README-2.txt"
        ]
    );
    assert_ne!(again["operation_id"], out["operation_id"]);
}

#[test]
fn apply_names_several_files_of_one_slot_by_number() {
    let setup = Setup::with(multi_files(), true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);
    let plan_id = out["plan_id"].to_string();
    let applied = setup.apply_json(&plan_id, &setup.tmp.path().join("out"));
    let names = names(&applied["files"]);
    assert!(
        names.contains(&"02-payslips-1.pdf".to_string()),
        "{names:?}"
    );
    assert!(
        names.contains(&"04-payslips-3.pdf".to_string()),
        "{names:?}"
    );
}

#[test]
fn apply_refuses_a_file_that_changed_since_it_was_indexed() {
    let setup = Setup::new(true);
    let plan_id = setup.saved_plan();
    fs::write(setup.tmp.path().join("docs/a-passport-new.pdf"), "edited").unwrap();
    let target = setup.tmp.path().join("out");
    let packs = repo_packs();
    let output = setup.run(&[
        "apply",
        &plan_id,
        "--to",
        target.to_str().unwrap(),
        "--packs-dir",
        packs.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("changed since it was indexed"));
    // Checked before anything is copied.
    assert!(!target.exists());
}

#[test]
fn apply_of_an_incomplete_plan_copies_what_it_has_and_warns() {
    let setup = Setup::new(true);
    let plan_id = setup.saved_plan();
    let target = setup.tmp.path().join("out");
    let packs = repo_packs();
    let output = setup.run(&[
        "apply",
        &plan_id,
        "--to",
        target.to_str().unwrap(),
        "--packs-dir",
        packs.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stderr(&output).contains(&format!(
            "warning: plan {plan_id} is not complete (not ok: payslips, bank_statements, \
             proof_of_address); copying the files it has"
        )),
        "{}",
        stderr(&output)
    );
    assert!(target.join("01-passport.pdf").exists());
}

#[test]
fn apply_refuses_a_file_no_longer_in_the_index() {
    let setup = Setup::new(true);
    let plan_id = setup.saved_plan();
    let docs = setup.tmp.path().join("docs");
    fs::remove_file(docs.join("a-passport-new.pdf")).unwrap();
    let index = setup.run(&["index", docs.to_str().unwrap()]);
    assert!(index.status.success(), "{}", stderr(&index));

    let target = setup.tmp.path().join("out");
    let packs = repo_packs();
    let output = setup.run(&[
        "apply",
        &plan_id,
        "--to",
        target.to_str().unwrap(),
        "--packs-dir",
        packs.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("is no longer in the index"));
    assert!(!target.exists());
}

#[test]
fn apply_of_a_plan_with_no_files_fails() {
    // Nothing classified: every slot is empty.
    let setup = Setup::new(false);
    let output = setup.pack(&["uk-visa", "--as-of", "2026-12-10", "--owner", "P", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    let plan_id = out["plan_id"].to_string();

    let target = setup.tmp.path().join("out");
    let packs = repo_packs();
    let output = setup.run(&[
        "apply",
        &plan_id,
        "--to",
        target.to_str().unwrap(),
        "--packs-dir",
        packs.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains(&format!("plan {plan_id} has no files to copy")));
    assert!(!target.exists());
}

#[test]
fn apply_of_an_unknown_plan_fails() {
    let setup = Setup::new(true);
    let output = setup.run(&["apply", "99", "--to", "out"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("no saved plan with id 99"));
}

#[test]
fn undo_removes_the_copies_and_keeps_an_edited_one() {
    let setup = Setup::new(true);
    let plan_id = setup.saved_plan();
    let target = setup.tmp.path().join("out");
    let applied = setup.apply_json(&plan_id, &target);
    let operation = applied["operation_id"].to_string();
    // The user edits one copy: undo must keep it.
    fs::write(target.join("03-p60.pdf"), "my notes").unwrap();

    let output = setup.run(&["undo", &operation, "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        keys(&out),
        [
            "already_undone",
            "kept",
            "missing",
            "operation_id",
            "removed"
        ]
    );
    assert_eq!(out["operation_id"].to_string(), operation);
    let removed: Vec<&str> = out["removed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().rsplit('/').next().unwrap())
        .collect();
    assert_eq!(
        removed,
        ["01-passport.pdf", "02-right-to-work.pdf", "README.txt"]
    );
    assert_eq!(out["kept"][0]["reason"], "changed");
    assert!(
        out["kept"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("03-p60.pdf")
    );
    assert!(target.join("03-p60.pdf").exists());
    assert!(!target.join("01-passport.pdf").exists());
    // The user's own files are never touched.
    assert!(setup.tmp.path().join("docs/a-passport-new.pdf").exists());

    // Again: the removed files are done; the edited one is looked at again and kept.
    let output = setup.run(&["undo", &operation, "--json"]);
    let again: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(again["already_undone"], 3);
    assert_eq!(again["kept"][0]["reason"], "changed");
}

#[test]
fn undo_of_an_unknown_operation_fails() {
    let setup = Setup::new(true);
    let output = setup.run(&["undo", "99"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("no apply operation with id 99"));
}
