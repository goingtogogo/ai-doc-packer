//! `docpack pack` tests: they pin the `--json` contract. The mock classify replies say what
//! each copied fixture "is", so every test controls every date and name.

use std::fs;
use tempfile::TempDir;

use serde_json::{Value, json};

mod common;
use common::*;

#[test]
fn json_shape_is_pinned() {
    let setup = Setup::new(true);
    let args = [
        "uk-visa",
        "--as-of",
        "2026-12-10",
        "--owner",
        "Priya Example",
        "--json",
    ];
    let output = setup.pack(&args);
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
    assert!(
        output.status.success(),
        "docpack failed: {}",
        stderr(&output)
    );
    assert!(stderr(&output).contains("no classified files; run `docpack classify` first"));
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
    assert!(
        output.status.success(),
        "docpack failed: {}",
        stderr(&output)
    );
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

    // Payslips: the re-issue is a near duplicate; the future one and those before the
    // 3-month window are dropped, which removes the gap.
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
    assert!(
        output.status.success(),
        "docpack failed: {}",
        stderr(&output)
    );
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
    let output = docpack()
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
    assert!(stderr(&output).contains("run `docpack index` and `docpack classify` first"));
    assert!(!missing.exists());
}

// ---- Custom packs (`--types`) ----

#[test]
fn a_custom_pack_has_one_slot_per_type_with_its_default_rules() {
    let setup = Setup::new(true);
    let out = setup.pack_json("--types=passport,evisa", "2026-12-10", &[]);
    assert_eq!(out["pack"]["id"], "custom");
    let ids: Vec<&str> = out["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["passport", "evisa"]);
    let passport = req(&out, "passport");
    assert_eq!(names(&passport["chosen"]), ["a-passport-new.pdf"]);
    // The defaults for a passport: the expired one fails `not_expired`.
    assert_eq!(passport["rejected"][0]["rejected_because"], "failed_check");
    assert_eq!(req(&out, "evisa")["status"], "ok");

    // `docpack apply` labels the copies from the same custom pack.
    let to = setup.tmp.path().join("custom-out");
    let plan_id = out["plan_id"].as_i64().unwrap().to_string();
    setup.apply_json(&plan_id, &to);
    let readme = fs::read_to_string(to.join("README.txt")).unwrap();
    assert!(readme.contains("Custom pack: passport, evisa"), "{readme}");
    assert!(to.join("02-evisa.pdf").exists());
}

#[test]
fn a_custom_pack_is_planned_by_the_agent_too() {
    let setup = Setup::new(true);
    let propose = json!({
        "kind": "reply",
        "content": "",
        "tool_calls": [{
            "id": "call-1",
            "name": "propose_pack",
            "arguments": json!({ "doc_types": ["passport"], "items": [
                { "requirement_id": "passport", "doc_ids": ["d1"], "rationale": "Valid." }
            ]}).to_string()
        }],
        "finish_reason": "tool_calls",
        "usage": { "input_tokens": 900, "output_tokens": 80 }
    });
    let script = setup.script(json!([propose, done()]));
    let mut args = setup.planner_args(&script);
    args[0] = "--types".to_string();
    args.insert(1, "passport".to_string());
    let output = setup.pack_owned(&args);
    assert!(output.status.success(), "{}", stderr(&output));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["planned_by"], "model");
    assert_eq!(out["pack"]["id"], "custom");
    assert_eq!(req(&out, "passport")["rationale"], "Valid.");
    assert_eq!(req(&out, "passport")["status"], "ok");
}

#[test]
fn bad_types_are_refused() {
    let setup = Setup::new(true);
    let unknown = setup.pack(&["--types", "mortgage", "--owner", "P"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(
        stderr(&unknown).contains("not a document type"),
        "{}",
        stderr(&unknown)
    );
    let unchecked = setup.pack(&["--types", "other", "--owner", "P"]);
    assert_eq!(unchecked.status.code(), Some(1));
    let both = setup.pack(&["uk-visa", "--types", "passport", "--owner", "P"]);
    assert_eq!(both.status.code(), Some(2));
}
