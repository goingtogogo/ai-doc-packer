//! `docpack pack` with the chat agent choosing (mock or replayed replies, never live).

use std::fs;

use serde_json::{Value, json};

mod common;
use common::*;

// Agent ids follow classified files in path order, one per content: d1 a-passport-new,
// d2 b-passport-old, d3 the P60, d4 d-bill (someone else's), d5 e-evisa.

#[test]
fn a_plan_by_the_agent_has_a_rationale_and_verify_sets_the_status() {
    let setup = Setup::new(true);
    let (out, _) = setup.plan_json(json!([visa_plan(), done()]));
    assert_eq!(out["planned_by"], "model");
    assert_eq!(out["warnings"], json!([]));
    assert!(out["plan_id"].as_i64().unwrap() > 0);

    let passport = req(&out, "passport");
    assert_eq!(passport["status"], "ok");
    assert_eq!(passport["rationale"], "Chosen by the pack's rules.");
    assert_eq!(names(&passport["chosen"]), ["a-passport-new.pdf"]);
    // One reason per requirement: a file's own rationale stays null.
    assert_eq!(passport["chosen"][0]["rationale"], Value::Null);
    // A file the rules left out is listed with the reason.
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
fn a_file_nobody_asked_for_is_refused_and_the_plan_stays() {
    let setup = Setup::new(true);
    // The expired passport, as a file the user never asked for: refused, so the plan stays.
    let expired = propose(json!({
        "pack_id": "uk-visa",
        "files": [{ "id": "d2", "user_words": "my passport" }]
    }));
    let (out, _) = setup.plan_json(json!([visa_plan(), expired, done()]));
    assert_eq!(out["planned_by"], "model");
    let passport = req(&out, "passport");
    assert_eq!(passport["status"], "ok");
    assert_eq!(names(&passport["chosen"]), ["a-passport-new.pdf"]);
    assert_eq!(names(&passport["rejected"]), ["b-passport-old.pdf"]);
    assert_eq!(
        check(&passport["rejected"][0]["checks"], "not_expired")["outcome"],
        "fail"
    );
    assert_eq!(out["complete"], false);
}

/// The rules pick the valid passport, and verify still says that a newer one was left out.
#[test]
fn a_newer_passport_that_is_not_in_the_plan_shows_in_most_recent() {
    for (issued, outcome) in [(Some("2023-01-01"), "fail"), (None, "unknown")] {
        let mut files = basic_files();
        for (name, _, answer) in &mut files {
            if *name == "b-passport-old.pdf" {
                let dates = [issued, Some("2024-01-01"), None, None];
                *answer = reply("passport", "Priya Example", dates);
            }
        }
        let setup = Setup::with(files, true);
        let (out, _) = setup.plan_json(json!([visa_plan(), done()]));
        assert_eq!(out["planned_by"], "model");
        let passport = req(&out, "passport");
        assert_eq!(names(&passport["chosen"]), ["a-passport-new.pdf"]);
        assert_eq!(passport["status"], "problem");
        let most_recent = check(&passport["checks"], "most_recent");
        assert_eq!(most_recent["outcome"], outcome, "{most_recent}");
    }
}

/// Apply copies what is in `chosen`, so a file of the wrong type must not be there.
#[test]
fn a_file_the_agent_relabels_is_not_in_chosen() {
    let setup = Setup::new(true);
    let relabel = json!({
        "kind": "reply",
        "content": "",
        "tool_calls": [{
            "id": "call-c",
            "name": "classify_document",
            "arguments": json!({ "id": "d1" }).to_string()
        }],
        "finish_reason": "tool_calls",
        "usage": { "input_tokens": 900, "output_tokens": 10 }
    });
    let licence = reply("driving_licence", "Priya Example", [None; 4]);
    let (out, _) = setup.plan_json(json!({
        "classify": [licence],
        "agent": [relabel, visa_plan(), done()]
    }));
    assert_eq!(out["planned_by"], "model");
    let chosen = names(&req(&out, "passport")["chosen"]);
    assert!(!chosen.contains(&"a-passport-new.pdf".to_string()), "{out}");
}

#[test]
fn a_near_copy_of_a_chosen_file_is_listed_as_a_duplicate() {
    let mut files = multi_files();
    // The re-issued payslip and its original, now for a month the pack asks for.
    files.retain(|(name, ..)| *name != "pay-2026-11.pdf");
    for (name, _, reply) in &mut files {
        if name.starts_with("pay-2026-05") {
            *reply = period("payslip", "2026-11-01", "2026-11-30");
        }
    }
    let setup = Setup::with(files, true);
    let (out, _) = setup.plan_json(json!([visa_plan(), done()]));
    assert_eq!(out["planned_by"], "model");
    let payslips = req(&out, "payslips");
    assert_eq!(payslips["status"], "ok", "{payslips}");
    assert_eq!(payslips["chosen"].as_array().unwrap().len(), 3);
    let rejected = |name: &str| {
        let files = payslips["rejected"].as_array().unwrap();
        files
            .iter()
            .find(|f| f["path"].as_str().unwrap().ends_with(name))
            .unwrap_or_else(|| panic!("{name}: {payslips}"))
    };
    let copy = rejected("pay-2026-05.pdf");
    assert_eq!(copy["rejected_because"], "duplicate");
    assert!(
        copy["rejected_message"]
            .as_str()
            .unwrap()
            .contains("scan, photo or re-saved copy")
    );
    // Nothing is wrong with the June one: the pack only needs the last three months.
    assert_eq!(
        rejected("pay-2026-06.pdf")["rejected_because"],
        "not_chosen"
    );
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
    assert!(err.contains("warning: the agent gave no plan"), "{err}");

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
    assert!(message.contains("without proposing a plan"), "{message}");
}

#[test]
fn a_planner_that_runs_out_of_turns_falls_back_to_the_rules() {
    let setup = Setup::new(true);
    // Ten turns, each leaving out a slot the pack does not have: refused every time.
    let refused = propose(json!({ "pack_id": "uk-visa", "leave_out": ["tent"] }));
    let (out, _) = setup.plan_json(Value::from(vec![refused; 10]));
    assert_eq!(out["planned_by"], "rules");
    assert_eq!(out["warnings"][0]["code"], "planner_failed");
    let message = out["warnings"][0]["message"].as_str().unwrap();
    assert!(message.contains("within 10 model turns"), "{message}");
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
        stderr(&output).contains("replay has no cassette for an agent call"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_recorded_plan_replays_the_same() {
    let setup = Setup::new(true);
    let cassettes = setup.tmp.path().join("cassettes");
    let script = setup.script(json!([visa_plan(), done()]));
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

/// Spec §10: a replay run with no date or owner uses the cassette folder's stored ones,
/// so a recording made on one day still replays on the next. A given `--as-of` wins.
#[test]
fn a_replay_with_no_date_or_owner_uses_the_cassette_folders_defaults() {
    let setup = Setup::new(true);
    let cassettes = setup.tmp.path().join("cassettes");
    let script = setup.script(json!([visa_plan(), done()]));
    let cassettes_arg = cassettes.to_string_lossy().into_owned();
    let mut args = setup.planner_args(&script);
    args.extend(["--record".to_string(), cassettes_arg.clone()]);
    let recorded = setup.pack_owned(&args);
    assert!(recorded.status.success(), "{}", stderr(&recorded));
    fs::write(
        cassettes.join("defaults.toml"),
        "as_of = \"2026-12-10\"\n[owner]\nname = \"Priya Example\"\n",
    )
    .unwrap();

    let config = setup.tmp.path().join("provider.toml");
    let base = vec![
        "uk-visa".to_string(),
        "--json".to_string(),
        "--config".to_string(),
        config.to_string_lossy().into_owned(),
        "--replay".to_string(),
        cassettes_arg,
    ];
    let replayed = setup.pack_owned(&base);
    assert!(replayed.status.success(), "{}", stderr(&replayed));
    let replayed: Value = serde_json::from_slice(&replayed.stdout).unwrap();
    assert_eq!(replayed["as_of"], "2026-12-10");
    assert_eq!(replayed["planned_by"], "model");

    // Another date changes the request, so it misses: the flag was used, not the file.
    let mut later = base.clone();
    later.extend(["--as-of".to_string(), "2026-12-11".to_string()]);
    let missed = setup.pack_owned(&later);
    assert_eq!(missed.status.code(), Some(1), "{}", stderr(&missed));
}

#[test]
fn a_replay_with_no_owner_and_no_defaults_says_what_to_pass() {
    let setup = Setup::new(true);
    let empty = setup.tmp.path().join("no-defaults");
    fs::create_dir_all(&empty).unwrap();
    let output = setup.pack(&["uk-visa", "--replay", empty.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("--owner"), "{}", stderr(&output));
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
    let output = docpack()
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
        let output = docpack()
            .args(["pack", "uk-visa", "--owner", "P", "--no-planner"])
            .args(flag)
            .arg("--db")
            .arg(&setup.db)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{flag:?}");
    }
}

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
    let output = docpack()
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
