//! `docpack apply` and `docpack undo` on plans saved by `docpack pack`.

use std::fs;

use serde_json::Value;

mod common;
use common::*;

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
    // `c-p60 (1).pdf` sorts first, but the original name is copied.
    assert!(
        out["files"][2]["source"]
            .as_str()
            .unwrap()
            .ends_with("/c-p60.pdf")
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

#[test]
fn apply_skips_files_the_model_put_in_missing_slots() {
    // The owner's 12 vs 3: the model named the same three files for every slot.
    let setup = Setup::new(true);
    let every: &[&str] = &["d1", "d5", "d3"];
    let (out, _) = setup.plan_json(serde_json::json!([
        propose(&[
            ("passport", &["d1"], "Passport."),
            ("right_to_work", &["d5"], "eVisa."),
            ("p60", &["d3"], "P60."),
            ("payslips", every, "All I have."),
            ("bank_statements", every, "All I have."),
            ("proof_of_address", every, "All I have."),
        ]),
        done()
    ]));
    assert_eq!(req(&out, "payslips")["status"], "missing");
    let plan_id = out["plan_id"].to_string();

    let applied = setup.apply_json(&plan_id, &setup.tmp.path().join("out"));
    assert_eq!(
        names(&applied["files"]),
        [
            "01-passport.pdf",
            "02-right-to-work.pdf",
            "03-p60.pdf",
            "README.txt"
        ]
    );
}
