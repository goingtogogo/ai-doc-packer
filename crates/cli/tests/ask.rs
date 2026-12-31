//! `docpack ask`, and that neither ask nor pack ever runs an undo.

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

mod common;
use common::*;

#[test]
fn ask_prints_the_answer_and_the_documents_it_cites() {
    let setup = Setup::new(true);
    let search = json!({
        "kind": "reply",
        "content": "",
        "tool_calls": [{
            "id": "call-1",
            "name": "search_documents",
            "arguments": r#"{"doc_types": ["passport"]}"#
        }],
        "finish_reason": "tool_calls",
        "usage": { "input_tokens": 900, "output_tokens": 30 }
    });
    let answer = json!({
        "kind": "reply",
        "content": "Your newer passport [d1] is valid; the older one [d2] has expired.",
        "finish_reason": "stop",
        "usage": { "input_tokens": 1000, "output_tokens": 30 }
    });
    let output = setup.ask("Is my passport valid?", json!([search, answer]));
    assert!(output.status.success(), "{}", stderr(&output));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        keys(&out),
        ["answer", "as_of", "documents", "pack", "turns", "undo"]
    );
    assert_eq!(out["undo"], Value::Null);
    assert_eq!(out["as_of"], "2026-12-10");
    assert_eq!(out["turns"], 2);
    assert!(out["answer"].as_str().unwrap().contains("[d1]"));
    let docs = out["documents"].as_array().unwrap();
    assert_eq!(docs.len(), 2);
    assert_eq!(keys(&docs[0]), ["doc_type", "hash", "id", "path"]);
    assert_eq!(docs[0]["id"], "d1");
    assert_eq!(docs[0]["doc_type"], "passport");
    assert!(
        docs[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("a-passport-new.pdf")
    );
    assert!(
        docs[1]["path"]
            .as_str()
            .unwrap()
            .ends_with("b-passport-old.pdf")
    );
}

#[test]
fn a_second_message_sees_the_first_answer_and_comes_last() {
    let setup = Setup::new(true);
    let reply = |text: &str| {
        json!({
            "kind": "reply", "content": text, "finish_reason": "stop",
            "usage": { "input_tokens": 900, "output_tokens": 30 }
        })
    };
    let script = setup.script(json!([reply("First."), reply("Second.")]));
    let output = docpack()
        .args(["ask", "When does it expire?", "--then", "and the old one?"])
        .args(["--owner", "Priya Example", "--as-of", "2026-12-10"])
        .args(["--json", "--provider", "mock", "--mock-script"])
        .arg(&script)
        .arg("--packs-dir")
        .arg(repo_packs())
        .arg("--config")
        .arg(setup.tmp.path().join("provider.toml"))
        .arg("--db")
        .arg(&setup.db)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["answer"], "Second.");
    assert_eq!(out["earlier"][0]["answer"], "First.");
}

#[test]
fn a_history_file_that_is_no_list_of_turns_is_refused() {
    let setup = Setup::new(true);
    let history = setup.tmp.path().join("history.json");
    fs::write(&history, r#"{"user": "hello"}"#).unwrap();
    let output = docpack()
        .args(["ask", "and the old one?", "--owner", "Priya Example"])
        .args(["--provider", "live", "--history"])
        .arg(&history)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("not a list of turns"));
}

#[test]
fn ask_fails_when_the_model_call_fails() {
    let setup = Setup::new(true);
    let output = setup.ask(
        "Is my passport valid?",
        json!([{ "kind": "http", "status": 500, "message": "secret request text" }]),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let err = stderr(&output);
    assert!(err.contains("the agent model call failed"), "{err}");
    assert!(!err.contains("secret request text"), "{err}");
}

#[test]
fn a_custom_pack_proposal_for_other_types_falls_back_to_the_rules() {
    let setup = Setup::new(true);
    // Asked for passport and evisa; the model proposes a passport-only pack.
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
    args.insert(1, "passport,evisa".to_string());
    let output = setup.pack_owned(&args);
    assert!(output.status.success(), "{}", stderr(&output));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["planned_by"], "rules");
    assert_eq!(out["warnings"][0]["code"], "planner_failed");
    assert_eq!(req(&out, "evisa")["status"], "ok");
}

#[test]
fn ask_and_pack_never_undo_an_apply_and_ask_shows_the_proposal() {
    let setup = Setup::new(true);
    let to = setup.tmp.path().join("out");
    let applied = setup.apply_json(&setup.saved_plan(), &to);
    let operation_id = applied["operation_id"].clone();
    let copies: Vec<PathBuf> = fs::read_dir(&to)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert!(!copies.is_empty());

    let reply = json!({
        "kind": "reply",
        "content": "Please confirm the undo.",
        "finish_reason": "stop",
        "usage": { "input_tokens": 950, "output_tokens": 10 }
    });
    let output = setup.ask("Undo the last pack.", json!([undo_call(), reply]));
    assert!(output.status.success(), "{}", stderr(&output));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["undo"]["operation_id"], operation_id, "{out}");
    assert_eq!(out["undo"]["files"], copies.len());

    let (out, err) = setup.plan_json(json!([undo_call(), visa_plan("d1"), done()]));
    assert_eq!(out["planned_by"], "model");
    assert!(err.contains("run `docpack undo"), "{err}");

    for copy in &copies {
        assert!(copy.exists(), "{}", copy.display());
    }
}
