//! The agent's tools, called directly, and whole runs on the mock provider.

use std::ops::ControlFlow;
use std::path::Path;

use serde_json::{Value, json};

use super::tools::*;
use super::*;
use crate::apply::{ApplyPlan, PlanItem as CopyItem, apply};
use crate::picker::Offered;
use crate::planner::fixtures::*;
use crate::provider::{MockProvider, ModelRole};
use crate::rules::set::Candidate;
use crate::types::DocType;

fn shipped_packs() -> Packs {
    Packs::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs")).unwrap()
}

/// The fixture documents as the picker sees them: one file each, no copies.
fn offered(documents: &[PlanDoc]) -> Vec<Offered> {
    documents
        .iter()
        .map(|doc| Offered {
            path: format!("/docs/{}.pdf", doc.id),
            candidate: Candidate {
                hash: doc.hash.clone(),
                fields: doc.fields.clone(),
            },
            text: doc.text.clone(),
            transcribed: false,
        })
        .collect()
}

fn classify_setup(provider: Provider) -> ClassifySetup {
    ClassifySetup {
        provider,
        primary: RoleConfig::default_for(ModelRole::Classify),
        secondary: RoleConfig::default_secondary(),
        pricing: Pricing::bundled().unwrap(),
        trace: TraceContext::new_run(Step::Classify),
    }
}

fn session_with(documents: Vec<PlanDoc>, db: Option<IndexDb>, provider: Provider) -> Session {
    Session::new(SessionInput {
        offered: offered(&documents),
        documents,
        pack: Some(pack()),
        packs: Some(shipped_packs()),
        as_of: as_of(),
        owner: owner(),
        db,
        classify: classify_setup(provider),
    })
}

fn session() -> Session {
    session_with(
        documents(),
        None,
        Provider::mock(&MockProvider::new(Vec::new())),
    )
}

fn answer(session: &Session, name: &str, arguments: Value) -> Value {
    serde_json::from_str(&session.run(name, &arguments)).unwrap()
}

fn ids(answer: &Value) -> Vec<String> {
    answer["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|doc| doc["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn search_filters_by_type_person_date_and_text() {
    let session = session();
    let search = |args: Value| ids(&answer(&session, SEARCH_DOCUMENTS, args));
    assert_eq!(search(json!({})), ["d1", "d2", "d3", "d4"]);
    assert_eq!(search(json!(null)), ["d1", "d2", "d3", "d4"]);
    assert_eq!(search(json!({"doc_types": ["passport"]})), ["d1"]);
    // Loosely written types are normalised.
    assert_eq!(search(json!({"doc_types": ["Passport"]})), ["d1"]);
    assert!(search(json!({"person": "Sam Other"})).is_empty());
    assert_eq!(
        search(json!({"date_range": {"from": "2026-02-01", "to": "2026-02-28"}})),
        ["d3"]
    );
    assert_eq!(search(json!({"text": "MONTH 03"})), ["d4"]);
}

#[test]
fn no_answer_holds_a_path_text_beyond_the_excerpt_or_the_owner_profile() {
    let mut documents = documents();
    documents[0].text = format!("Début {} SECRET_TAIL", "é".repeat(EXCERPT_CHARS * 2));
    let session = session_with(
        documents,
        None,
        Provider::mock(&MockProvider::new(Vec::new())),
    );
    let mut all = String::new();
    for (name, args) in [
        (SEARCH_DOCUMENTS, json!({"text": "secret_tail"})),
        (READ_DOCUMENT, json!({"id": "d1"})),
        (CHECK_PACK, json!({"pack_id": "test"})),
        (PROPOSE_PACK, json!({"pack_id": "test", "items": []})),
    ] {
        all.push_str(&session.run(name, &args));
    }
    assert!(!all.contains("SECRET_TAIL"), "{all}");
    assert!(!all.contains("/docs/"), "{all}");
    assert!(!all.contains(".pdf"), "{all}");
    let read = answer(&session, READ_DOCUMENT, json!({"id": "d1"}));
    assert_eq!(
        read["excerpt"].as_str().unwrap().chars().count(),
        EXCERPT_CHARS
    );
    assert_eq!(read["excerpt_truncated"], true);
}

#[test]
fn reads_are_capped_per_run() {
    let session = session();
    for _ in 0..MAX_READS_PER_RUN {
        assert_eq!(
            answer(&session, READ_DOCUMENT, json!({"id": "d1"}))["id"],
            "d1"
        );
    }
    let refused = answer(&session, READ_DOCUMENT, json!({"id": "d1"}));
    assert!(
        refused["error"].as_str().unwrap().contains("at most"),
        "{refused}"
    );
}

#[test]
fn bad_arguments_and_unknown_ids_get_error_answers() {
    let session = session();
    for (name, args, expected) in [
        (READ_DOCUMENT, json!({"id": "d9"}), "`d9`"),
        (
            READ_DOCUMENT,
            json!({"id": "d1", "path": "/tmp/x"}),
            "bad arguments",
        ),
        (
            SEARCH_DOCUMENTS,
            json!({"doc_types": ["mortgage"]}),
            "bad arguments",
        ),
        (
            CHECK_PACK,
            json!({"pack_id": "test", "doc_types": ["passport"]}),
            "not both",
        ),
        (CHECK_PACK, json!({"pack_id": "mortgage"}), "unknown pack"),
        (PROPOSE_PACK, json!({"pack_id": "test"}), "bad arguments"),
        ("delete_files", json!({}), "unknown tool"),
    ] {
        let error = answer(&session, name, args)["error"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(error.contains(expected), "{name}: {error}");
    }
}

#[test]
fn check_pack_without_items_shows_what_the_rules_pick() {
    let session = session();
    let checked = answer(&session, CHECK_PACK, json!({"pack_id": "test"}));
    assert_eq!(checked["pack_id"], "test");
    let slots = checked["slots"].as_array().unwrap();
    assert_eq!(slots[0]["requirement_id"], "passport");
    assert_eq!(slots[0]["chosen"], json!(["d1"]));
    assert_eq!(slots[0]["status"], "ok");
    assert_eq!(slots[1]["chosen"], json!(["d2", "d3", "d4"]));
}

#[test]
fn check_pack_with_items_runs_the_rules_on_that_choice() {
    let mut documents = documents();
    documents[0].fields.expiry_date = Some(as_of());
    let session = session_with(
        documents,
        None,
        Provider::mock(&MockProvider::new(Vec::new())),
    );
    let checked = answer(
        &session,
        CHECK_PACK,
        json!({"pack_id": "test", "items": [
            {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"}
        ]}),
    );
    let passport = &checked["slots"][0];
    assert_eq!(passport["status"], "problem");
    assert_eq!(passport["warnings"][0]["check"], "not_expired");
    // A slot not in the items is missing, as verify reports it.
    assert_eq!(checked["slots"][1]["status"], "missing");
}

#[test]
fn a_custom_pack_is_checked_with_the_types_default_rules() {
    let session = session();
    let checked = answer(&session, CHECK_PACK, json!({"doc_types": ["passport"]}));
    assert_eq!(checked["pack_id"], "custom");
    assert_eq!(checked["slots"][0]["requirement_id"], "passport");
    assert_eq!(checked["slots"][0]["chosen"], json!(["d1"]));
    let refused = answer(&session, CHECK_PACK, json!({"doc_types": ["other"]}));
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("cannot be checked")
    );
}

#[test]
fn propose_pack_keeps_the_last_valid_plan_with_hashes() {
    let session = session();
    let refused = answer(
        &session,
        PROPOSE_PACK,
        json!({"pack_id": "test", "items": [
            {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"}
        ]}),
    );
    assert!(
        refused["error"].as_str().unwrap().contains("payslips"),
        "{refused}"
    );
    assert!(session.proposal().is_none());

    let twice = answer(
        &session,
        PROPOSE_PACK,
        json!({"pack_id": "test", "items": [
            {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"},
            {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "b"}
        ]}),
    );
    assert!(twice["error"].as_str().unwrap().contains("listed twice"));

    let mut plan: Value = serde_json::from_str(GOOD_PLAN).unwrap();
    plan["pack_id"] = json!("test");
    plan["target"] = json!("~/Documents/Visa 2027");
    let accepted = answer(&session, PROPOSE_PACK, plan);
    assert_eq!(accepted["accepted"], true);
    assert_eq!(accepted["slots"][0]["status"], "ok");
    let proposal = session.proposal().unwrap();
    assert_eq!(proposal.pack.id, "test");
    assert_eq!(proposal.items[0].hashes, ["hash-passport"]);
    assert_eq!(proposal.target.as_deref(), Some("~/Documents/Visa 2027"));
}

#[test]
fn classify_and_undo_need_a_file_index() {
    let session = session();
    for (name, args) in [
        (CLASSIFY_DOCUMENT, json!({"id": "d1"})),
        (UNDO_LAST_APPLY, json!({})),
    ] {
        let refused = answer(&session, name, args);
        assert!(
            refused["error"].as_str().unwrap().contains("not available"),
            "{refused}"
        );
    }
}

#[test]
fn classify_document_stores_and_answers_the_new_fields() {
    let dir = tempfile::tempdir().unwrap();
    let db = IndexDb::open(&dir.path().join("index.db")).unwrap();
    let reply = json!({
        "doc_type": "driving_licence", "confidence": 0.95, "person_name": "Alex Example",
        "issue_date": null, "expiry_date": "2031-01-01", "period_start": null,
        "period_end": null, "issuer": "DVLA", "evidence": "Title 'Driving licence'"
    });
    let mock = MockProvider::new(vec![turn(&reply.to_string(), Vec::new())]);
    let session = session_with(
        documents(),
        Some(db.reopen().unwrap()),
        Provider::mock(&mock),
    );

    let classified = answer(&session, CLASSIFY_DOCUMENT, json!({"id": "d1"}));

    assert_eq!(classified["doc_type"], "driving_licence");
    assert_eq!(classified["fallback_level"], 0);
    assert_eq!(
        session.documents()[0].fields.doc_type,
        DocType::DrivingLicence
    );
    let stored = db.classification("hash-passport").unwrap().unwrap();
    assert_eq!(stored.fields.doc_type, DocType::DrivingLicence);
    // The model saw the document's text, never a name or path.
    let sent = mock.bodies()[0].to_string();
    assert!(sent.contains("PASSPORT text of d1"), "{sent}");
}

/// Copies one file into `<dir>/pack` with a real apply, logged in `db`; returns the copy.
fn applied_copy(db: &IndexDb, dir: &Path) -> std::path::PathBuf {
    let source = dir.join("passport.pdf");
    std::fs::write(&source, "passport bytes").unwrap();
    let plan = ApplyPlan {
        title: "Test".into(),
        items: vec![CopyItem {
            source,
            name: "passport".into(),
            label: "Passport".into(),
        }],
    };
    apply(db, &plan, &dir.join("pack")).unwrap();
    dir.join("pack/01-passport.pdf")
}

#[test]
fn undo_last_apply_only_proposes_and_removes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = IndexDb::open(&dir.path().join("index.db")).unwrap();
    let copy = applied_copy(&db, dir.path());
    let session = session_with(
        documents(),
        Some(db.reopen().unwrap()),
        Provider::mock(&MockProvider::new(Vec::new())),
    );

    let proposed = answer(&session, UNDO_LAST_APPLY, json!({}));

    assert_eq!(proposed["proposed"], true, "{proposed}");
    assert_eq!(proposed["files"], 2, "{proposed}");
    assert_eq!(proposed["removed"], 0, "{proposed}");
    assert!(!proposed.to_string().contains("pack"), "{proposed}");
    assert!(copy.exists());
    assert!(dir.path().join("pack/README.txt").exists());
    let undo = session.undo_proposal().unwrap();
    assert_eq!(undo.files, 2);
    assert_eq!(Some(undo.operation_id), db.latest_apply().unwrap());
}

#[test]
fn cited_ids_are_found_once_each_in_order() {
    assert_eq!(
        cited_ids("Your passport [d3] expires in 2030; see also [d1, d3] and [x] [d]."),
        ["d3", "d1"]
    );
}

fn agent_run<T>(
    mock: &MockProvider,
    run: impl FnOnce(&Agent, &IndexDb, &Context) -> T,
) -> (T, IndexDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = IndexDb::open(&dir.path().join("index.db")).unwrap();
    let provider = Provider::mock(mock);
    let role = RoleConfig::default_for(ModelRole::Plan);
    let secondary = RoleConfig::default_secondary();
    let pricing = Pricing::bundled().unwrap();
    let agent = Agent {
        provider: &provider,
        role: &role,
        classify: &role,
        secondary: &secondary,
        pricing: &pricing,
    };
    let packs = shipped_packs();
    let owner = owner();
    let context = Context {
        packs: Some(&packs),
        as_of: as_of(),
        owner: &owner,
    };
    let result = run(&agent, &db, &context);
    (result, db)
}

#[test]
fn a_pack_run_returns_the_proposed_plan_and_the_closing_text() {
    let mut plan: Value = serde_json::from_str(GOOD_PLAN).unwrap();
    plan["pack_id"] = json!("test");
    let mock = MockProvider::new(vec![
        turn(
            "",
            vec![call("call_a", CHECK_PACK, r#"{"pack_id": "test"}"#)],
        ),
        turn("", vec![call("call_b", PROPOSE_PACK, &plan.to_string())]),
        turn("All four documents pass.", Vec::new()),
    ]);
    let (result, _db) = agent_run(&mock, |agent, db, context| {
        let trace = TraceContext::new_run(Step::Agent);
        agent.build_pack_from(db, context, &pack(), documents(), &trace, &mut |_| {
            ControlFlow::Continue(())
        })
    });
    let run = result.unwrap();
    assert_eq!(run.plan.turns, 3);
    assert_eq!(run.plan.items.len(), 2);
    assert_eq!(run.text, "All four documents pass.");

    let first = &mock.bodies()[0];
    let messages = first["messages"].as_array().unwrap();
    assert_eq!(messages[0]["content"], AGENT_PROMPT);
    let task = messages[1]["content"].to_string();
    assert!(task.contains("covers_last_months"), "{task}");
    assert!(task.contains("2026-04-10"), "{task}");
    assert!(!task.contains("Alex Example"), "{task}");
    let tools: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools.len(), 6, "{tools:?}");
}

#[test]
fn a_pack_run_with_no_proposal_is_no_plan() {
    let mock = MockProvider::new(vec![turn("Here is your pack.", Vec::new())]);
    let (result, _db) = agent_run(&mock, |agent, db, context| {
        let trace = TraceContext::new_run(Step::Agent);
        agent.build_pack_from(db, context, &pack(), documents(), &trace, &mut |_| {
            ControlFlow::Continue(())
        })
    });
    assert!(matches!(result, Err(AgentError::NoPlan)), "{result:?}");
}

#[test]
fn a_pack_run_that_calls_undo_removes_no_file() {
    let mut plan: Value = serde_json::from_str(GOOD_PLAN).unwrap();
    plan["pack_id"] = json!("test");
    let mock = MockProvider::new(vec![
        turn("", vec![call("call_a", UNDO_LAST_APPLY, "{}")]),
        turn("", vec![call("call_b", PROPOSE_PACK, &plan.to_string())]),
        turn("Done.", Vec::new()),
    ]);
    let files = tempfile::tempdir().unwrap();
    let (result, _db) = agent_run(&mock, |agent, db, context| {
        let copy = applied_copy(db, files.path());
        let trace = TraceContext::new_run(Step::Agent);
        let run = agent.build_pack_from(db, context, &pack(), documents(), &trace, &mut |_| {
            ControlFlow::Continue(())
        });
        (run, copy)
    });
    let (run, copy) = result;
    let run = run.unwrap();
    assert!(copy.exists());
    assert!(files.path().join("pack/README.txt").exists());
    // Handed back for the user to confirm, never done.
    assert_eq!(run.undo.unwrap().files, 2);
}

#[test]
fn a_custom_pack_proposal_for_other_types_is_no_plan() {
    let packs = shipped_packs();
    let asked = packs.custom(&[DocType::Passport, DocType::Evisa]).unwrap();
    let proposal = json!({"doc_types": ["passport"], "items": [
        {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"}
    ]});
    let mock = MockProvider::new(vec![
        turn(
            "",
            vec![call("call_a", PROPOSE_PACK, &proposal.to_string())],
        ),
        turn("Done.", Vec::new()),
    ]);
    let (result, _db) = agent_run(&mock, |agent, db, context| {
        let trace = TraceContext::new_run(Step::Agent);
        agent.build_pack_from(db, context, &asked, documents(), &trace, &mut |_| {
            ControlFlow::Continue(())
        })
    });
    assert!(matches!(result, Err(AgentError::NoPlan)), "{result:?}");
}

/// One classified passport file in `db`, so `ask` loads it as `d1`. Keep the folder
/// alive for the run.
fn index_one_passport(db: &IndexDb) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.pdf"), "passport bytes").unwrap();
    let mut writable = db.reopen().unwrap();
    writable.reindex(&[dir.path()]).unwrap();
    let hash = writable.current_files().unwrap()[0].hash.clone();
    let mut fields = documents()[0].fields.clone();
    fields.doc_type = DocType::Passport;
    writable
        .store_classification(
            &hash,
            &crate::classify::Classification {
                fields,
                fallback_level: 0,
                model: "m".into(),
                prompt_version: None,
            },
        )
        .unwrap();
    dir
}

#[test]
fn a_pack_proposed_while_answering_comes_back_with_the_answer() {
    let proposal = json!({"doc_types": ["passport"], "target": "~/Visa", "items": [
        {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "The newer one."}
    ]});
    let mock = MockProvider::new(vec![
        turn(
            "",
            vec![call("call_a", PROPOSE_PACK, &proposal.to_string())],
        ),
        turn("Here is the pack with your passport [d1].", Vec::new()),
    ]);
    let history = [ChatTurn {
        user: "A pack with my passport".to_string(),
        assistant: "Which passport?".to_string(),
    }];
    let (result, _db) = agent_run(&mock, |agent, db, context| {
        let _dir = index_one_passport(db);
        let trace = TraceContext::new_run(Step::Agent);
        agent.ask(
            db,
            context,
            &history,
            "Use the newer one",
            &trace,
            &mut |_| ControlFlow::Continue(()),
        )
    });
    let answer = result.unwrap();
    let proposed = answer.proposal.unwrap();
    assert_eq!(proposed.pack.id, "custom");
    assert_eq!(proposed.plan.items[0].doc_ids, ["d1"]);
    assert_eq!(
        proposed.plan.items[0].hashes,
        [proposed.documents[0].hash.clone()]
    );
    assert_eq!(proposed.target.as_deref(), Some("~/Visa"));

    let messages = mock.bodies()[0]["messages"].as_array().unwrap().clone();
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["system", "user", "assistant", "user"]);
    assert!(
        messages[2]["content"]
            .to_string()
            .contains("Which passport?")
    );
    assert!(
        messages[3]["content"]
            .to_string()
            .contains("Use the newer one")
    );
}

#[test]
fn a_question_is_answered_with_the_documents_it_cites() {
    let mock = MockProvider::new(vec![
        turn(
            "",
            vec![call(
                "call_a",
                SEARCH_DOCUMENTS,
                r#"{"doc_types": ["passport"]}"#,
            )],
        ),
        turn(
            "Your passport [d1] expires on 2030-01-01. [d99]",
            Vec::new(),
        ),
    ]);
    let (result, db) = agent_run(&mock, |agent, db, context| {
        let _dir = index_one_passport(db);
        let trace = TraceContext::new_run(Step::Agent);
        agent.ask(
            db,
            context,
            &[],
            "When does my passport expire?",
            &trace,
            &mut |_| ControlFlow::Continue(()),
        )
    });
    let answer = result.unwrap();
    assert_eq!(answer.proposal, None);
    assert_eq!(
        answer.text,
        "Your passport [d1] expires on 2030-01-01. [d99]"
    );
    let cited: Vec<&str> = answer.cited.iter().map(|doc| doc.id.as_str()).collect();
    assert_eq!(cited, ["d1"]);
    let question = mock.bodies()[0]["messages"][1]["content"].to_string();
    assert!(question.contains("As of 2026-04-10"), "{question}");
    let traces = db.traces().unwrap().traces;
    assert_eq!(traces.len(), 2);
    assert!(
        traces
            .iter()
            .all(|t| t.prompt_version.as_deref() == Some(AGENT_PROMPT_VERSION))
    );
}

#[test]
fn the_newest_prompt_file_is_the_one_built_in_and_names_every_tool() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts/agent");
    let newest = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.strip_prefix('v')?
                .strip_suffix(".md")?
                .parse::<u32>()
                .ok()
        })
        .max()
        .unwrap();
    assert_eq!(AGENT_PROMPT_VERSION, format!("agent-v{newest}"));
    let text = std::fs::read_to_string(dir.join(format!("v{newest}.md"))).unwrap();
    assert_eq!(text, AGENT_PROMPT);
    for (name, _, _) in definitions() {
        assert!(AGENT_PROMPT.contains(&format!("`{name}`")), "{name}");
    }
    assert!(AGENT_PROMPT.contains(&format!("at most {MAX_TURNS} turns")));
}

#[test]
fn the_cassette_scope_changes_with_owner_pack_and_date_and_hides_the_name() {
    let owner = owner();
    let context = Context {
        packs: None,
        as_of: as_of(),
        owner: &owner,
    };
    let base = super::cassette_scope(&context, "test");
    assert_eq!(base.len(), 64);
    assert!(!base.contains("Alex"));
    assert_ne!(base, super::cassette_scope(&context, "other"));
    let later = Context {
        as_of: as_of().succ_opt().unwrap(),
        ..context
    };
    assert_ne!(base, super::cassette_scope(&later, "test"));
}
