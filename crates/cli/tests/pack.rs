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

/// The main scenario. The two `c-p60` files are the same content: one document.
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
        ("c-p60-copy.pdf", "priya/p60-2025-26.pdf", p60.clone()),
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

    /// `aidm pack <args> --db ..`, with the repo's packs unless `args` names a folder.
    fn pack(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = aidm();
        cmd.arg("pack").args(args).arg("--db").arg(&self.db);
        if !args.contains(&"--packs-dir") {
            cmd.arg("--packs-dir").arg(repo_packs());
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
        ["as_of", "complete", "pack", "requirements", "stats"]
    );
    assert_eq!(
        out["pack"],
        json!({ "id": "uk-visa", "name": "UK visa application" })
    );
    assert_eq!(out["as_of"], "2026-12-10");
    assert_eq!(out["complete"], false);
    assert_eq!(
        out["stats"],
        json!({ "ok": 3, "problem": 1, "missing": 2, "unclassified_files": 0 })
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
fn a_second_copy_of_a_file_is_offered_once() {
    let setup = Setup::new(true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);
    let p60 = req(&out, "p60");
    assert_eq!(p60["status"], "ok");
    // The first path in sorted order stands for the content.
    assert_eq!(names(&p60["chosen"]), ["c-p60-copy.pdf"]);
    assert_eq!(p60["rejected"], json!([]));
    assert_eq!(
        check(&p60["checks"], "no_duplicate_files")["outcome"],
        "pass"
    );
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
fn name_mismatch_is_a_problem_and_an_alias_fixes_it() {
    let setup = Setup::new(true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);
    let address = req(&out, "proof_of_address");
    assert_eq!(address["status"], "problem");
    assert_eq!(names(&address["rejected"]), ["d-bill.pdf"]);
    let bill = &address["rejected"][0];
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
    assert!(stdout.contains("UK visa application as of 2026-12-10"));
    assert!(stdout.contains("passport: ok (a-passport-new.pdf)"));
    assert!(stdout.contains("payslips: missing ()"));
    assert!(stdout.contains("3 ok, 1 problem, 2 missing."));
}

#[test]
fn multi_file_slots_keep_only_what_the_rules_need() {
    let setup = Setup::with(multi_files(), true);
    let out = setup.pack_json("uk-visa", "2026-12-10", &[]);

    // Payslips: the future one is left out first, then everything before the 3-month
    // window back from the newest end (2026-11-30), which drops the old gap and the
    // re-issued old month. What is left passes `consecutive_months`.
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
            ("pay-2026-05.pdf".to_string(), &json!("outside_window")),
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
