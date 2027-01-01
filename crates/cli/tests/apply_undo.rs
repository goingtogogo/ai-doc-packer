//! `docpack apply` and `docpack undo` on plans saved by `docpack pack`.

use std::fs;

use doc_packer_core::db::IndexDb;
use doc_packer_core::packs::Packs;
use doc_packer_core::planner::{Plan, PlanItem, load_documents};
use doc_packer_core::rules::{Outcome, OwnerProfile};
use doc_packer_core::verify::{ItemStatus, VerifiedItem, VerifiedPlan, Warning, verify};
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

/// A pack made in the app's chat: a right to rent and two exact files (#167).
#[test]
fn apply_copies_exact_files_under_their_own_names() {
    let other = || reply("other", "Priya Example", [None; 4]);
    let rent = reply(
        "right_to_rent",
        "Priya Example",
        [Some("2026-10-05"), Some("2029-08-31"), None, None],
    );
    let setup = Setup::with(
        vec![
            ("form (filled).pdf", "priya/employment-letter.pdf", other()),
            ("gym.pdf", "priya/tenancy-agreement.pdf", other()),
            ("parking.pdf", "priya/council-tax-2026-27.pdf", other()),
            ("rent.pdf", "priya/right-to-rent-check.pdf", rent),
        ],
        true,
    );
    let mut db = IndexDb::open(&setup.db).unwrap();
    let hashes: Vec<String> = load_documents(&db)
        .unwrap()
        .into_iter()
        .map(|doc| doc.hash)
        .collect();
    let item = |id: &str, status, hash: &String| VerifiedItem {
        requirement_id: id.into(),
        status,
        hashes: vec![hash.clone()],
        rationale: None,
        warnings: Vec::new(),
    };
    let form = item("file", ItemStatus::NotChecked, &hashes[0]);
    let gym = item("file-2", ItemStatus::NotChecked, &hashes[1]);
    let rent = item("right_to_rent", ItemStatus::Ok, &hashes[3]);
    let mut save = |items: Vec<VerifiedItem>| {
        let plan = VerifiedPlan {
            pack_id: "custom".into(),
            as_of: "2026-12-10".parse().unwrap(),
            items,
        };
        db.save_plan(&plan).unwrap().to_string()
    };
    let mixed = save(vec![rent, form.clone(), gym.clone()]);
    let files_only = save(vec![form, gym]);
    // An exact file goes in even when it expired and is in another person's name.
    let mut failed = item("passport", ItemStatus::Problem, &hashes[2]);
    for check in ["not_expired", "name_matches_owner"] {
        failed.warnings.push(Warning {
            check: check.into(),
            outcome: Outcome::Fail,
            reason: "failed".into(),
            file: None,
        });
    }
    let failed = save(vec![failed]);
    let first = item("passport", ItemStatus::Ok, &hashes[0]);
    let mut second = item("passport-2", ItemStatus::Problem, &hashes[2]);
    second.warnings.push(Warning {
        check: "not_expired".into(),
        outcome: Outcome::Fail,
        reason: "expired 2020-01-01".into(),
        file: None,
    });
    let gym = item("file", ItemStatus::NotChecked, &hashes[1]);
    let two_passports = save(vec![first, second, gym]);

    let target = setup.tmp.path().join("mixed");
    let out = setup.apply_json(&mixed, &target);
    assert_eq!(
        names(&out["files"]),
        [
            "01-right-to-rent.pdf",
            "02-form-filled.pdf",
            "03-gym.pdf",
            "README.txt"
        ]
    );
    let readme = fs::read_to_string(target.join("README.txt")).unwrap();
    assert!(
        readme.starts_with("Custom pack: right to rent, 2 files\n"),
        "{readme}"
    );
    assert!(
        readme.contains("02-form-filled.pdf  form (filled).pdf"),
        "{readme}"
    );

    let out = setup.apply_json(&files_only, &setup.tmp.path().join("files"));
    assert_eq!(
        names(&out["files"]),
        ["01-form-filled.pdf", "02-gym.pdf", "README.txt"]
    );

    let out = setup.apply_json(&failed, &setup.tmp.path().join("failed"));
    assert_eq!(names(&out["files"]), ["01-passport.pdf", "README.txt"]);

    let target = setup.tmp.path().join("two");
    let packs = repo_packs();
    let applied = setup.run(&[
        "apply",
        &two_passports,
        "--to",
        target.to_str().unwrap(),
        "--packs-dir",
        packs.to_str().unwrap(),
    ]);
    let warnings = stderr(&applied);
    assert!(
        warnings.contains("(not ok: passport-2 (expired 2020-01-01));"),
        "{warnings}"
    );
    assert!(
        warnings.contains("nothing checked these files, so look at them yourself: gym.pdf\n"),
        "{warnings}"
    );
    let readme = fs::read_to_string(target.join("README.txt")).unwrap();
    assert!(
        readme.starts_with("Custom pack: passport, passport, 1 file\n"),
        "{readme}"
    );
    let list: Vec<&str> = readme.lines().filter(|l| l.starts_with('[')).collect();
    assert_eq!(
        list,
        [
            "[x] 01-passport.pdf  passport",
            "[ ] 02-passport-2.pdf  passport: expired 2020-01-01",
            "[ ] 03-gym.pdf  gym.pdf: not checked",
        ]
    );
}

/// The chat adds exact files to a named pack too, and their slots are not in its file.
#[test]
fn an_exact_file_in_a_named_pack_keeps_its_label() {
    let setup = Setup::new(true);
    let mut db = IndexDb::open(&setup.db).unwrap();
    let saved: i64 = setup.saved_plan().parse().unwrap();
    let mut plan = db.saved_plan(saved).unwrap().unwrap();
    let mut second = plan.items[0].clone();
    assert_eq!(second.requirement_id, "passport");
    second.requirement_id = "passport-2".into();
    plan.items.push(second);
    let plan_id = db.save_plan(&plan).unwrap().to_string();

    let target = setup.tmp.path().join("out");
    setup.apply_json(&plan_id, &target);
    let readme = fs::read_to_string(target.join("README.txt")).unwrap();
    assert!(readme.starts_with("UK visa"), "{readme}");
    assert!(readme.contains("04-passport-2.pdf  passport\n"), "{readme}");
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
            "warning: plan {plan_id} is not complete (not ok: payslips (missing), \
             bank_statements (missing), proof_of_address (missing)); copying the files it has"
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
fn apply_skips_wrong_files_in_missing_slots() {
    // The owner's 12 vs 3: a plan that names the same three files for every slot.
    let setup = Setup::new(true);
    let mut db = IndexDb::open(&setup.db).unwrap();
    let documents = load_documents(&db).unwrap();
    let hashes = |ids: &[&str]| -> Vec<String> {
        ids.iter()
            .map(|id| documents.iter().find(|d| d.id == *id).unwrap().hash.clone())
            .collect()
    };
    let pack = Packs::open(&repo_packs())
        .unwrap()
        .named("uk-visa")
        .unwrap();
    let items = pack.requirements.iter().map(|req| {
        let ids: &[&str] = match req.id.as_str() {
            "passport" => &["d1"],
            "right_to_work" => &["d5"],
            "p60" => &["d3"],
            _ => &["d1", "d5", "d3"],
        };
        PlanItem {
            requirement_id: req.id.clone(),
            doc_ids: ids.iter().map(|id| id.to_string()).collect(),
            hashes: hashes(ids),
            rationale: "All I have.".into(),
        }
    });
    let plan = Plan {
        items: items.collect(),
        turns: 1,
    };
    let owner = OwnerProfile {
        name: "Priya Example".into(),
        aliases: Vec::new(),
    };
    let as_of = "2026-12-10".parse().unwrap();
    let verified = verify(&pack, &plan, &documents, as_of, &owner).unwrap();
    let payslips = verified
        .items
        .iter()
        .find(|i| i.requirement_id == "payslips");
    assert_eq!(payslips.unwrap().status, ItemStatus::Missing);
    let plan_id = db.save_plan(&verified).unwrap().to_string();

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
