//! Replays the live answers for #167 (`evals/cassettes/any-file`): files the user asks for go
//! in as exactly those files, and a request that fits two files gets a question. Then #180
//! (`evals/cassettes/two-bills`): a bill added "too" goes next to the first one.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use doc_packer_core::agent::{Agent, Answer, Chat, ChatTurn, Context};
use doc_packer_core::db::IndexDb;
use doc_packer_core::packs::Packs;
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::{
    ChatResponse, FinishReason, MockProvider, MockStep, ModelRole, Provider, ProviderConfig,
    ReplayProvider, ToolCall, Usage,
};
use doc_packer_core::rules::OwnerProfile;
use doc_packer_core::telemetry::{Step, TraceContext};
use doc_packer_core::verify::verify;
use serde_json::{Value, json};

mod common;
use common::{docpack, repo_packs};

fn repo_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

const AS_OF: &str = "2026-12-10";

fn owner() -> OwnerProfile {
    OwnerProfile {
        name: "Jordan Fixture".into(),
        aliases: Vec::new(),
    }
}

fn replayed(question: &str) -> Answer {
    let replay = ReplayProvider::new(repo_path("evals/cassettes/any-file"));
    asked(question, &Provider::replay(&replay))
}

/// The answer to `question` over `fixtures/any-file`. In path order its documents are gym,
/// parking, old passport, right to rent, the filled form (d5) and the blank one (d6).
fn asked(question: &str, provider: &Provider) -> Answer {
    let mut answers = conversation("fixtures/any-file", &[question], provider);
    answers.remove(0)
}

/// The answer to each message, sent one after the other as in one chat over `folder`.
fn conversation(folder: &str, messages: &[&str], provider: &Provider) -> Vec<Answer> {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("index.sqlite");
    docpack()
        .arg("index")
        .arg(repo_path(folder))
        .arg("--db")
        .arg(&db_path)
        .assert()
        .success();
    docpack()
        .args(["classify", "--provider", "mock", "--mock-script"])
        .arg(repo_path(folder).join("classify-mock.json"))
        .arg("--config")
        .arg(tmp.path().join("provider.toml"))
        .arg("--db")
        .arg(&db_path)
        .assert()
        .success();

    let db = IndexDb::open(&db_path).unwrap();
    let packs = Packs::open(&repo_packs()).unwrap();
    let config = ProviderConfig::default();
    let pricing = Pricing::bundled().unwrap();
    let agent = Agent {
        provider,
        role: config.role(ModelRole::Plan),
        classify: config.role(ModelRole::Classify),
        secondary: &config.secondary,
        pricing: &pricing,
    };
    let context = Context {
        packs: Some(&packs),
        as_of: AS_OF.parse().unwrap(),
        owner: &owner(),
    };
    let mut history = Vec::new();
    let mut plan = None;
    let mut answers = Vec::new();
    for message in messages {
        let trace = TraceContext::new_run(Step::Agent);
        let chat = Chat {
            history: &history,
            plan: plan.as_ref(),
        };
        let answer = agent
            .ask_about_plan(&db, &context, &chat, message, &trace, &mut |_| {
                ControlFlow::Continue(())
            })
            .unwrap();
        history.push(ChatTurn {
            user: message.to_string(),
            assistant: answer.text.clone(),
        });
        plan = answer.proposal.clone().or(plan);
        answers.push(answer);
    }
    answers
}

/// What `search_documents` answers for `text` over the same files.
fn searched(text: &str) -> Vec<Value> {
    let reply = |content: &str, tool_calls| {
        MockStep::Reply(ChatResponse {
            content: content.into(),
            tool_calls,
            finish_reason: FinishReason::Stop,
            usage: Usage::default(),
            latency_ms: 1,
            ttft_ms: None,
        })
    };
    let call = ToolCall {
        id: "a".into(),
        name: "search_documents".into(),
        arguments: json!({ "text": text }).to_string(),
    };
    let mock = MockProvider::new(vec![reply("", vec![call]), reply("Done.", Vec::new())]);
    asked("a pack", &Provider::mock(&mock));
    let messages = mock.bodies()[1]["messages"].clone();
    let answer = messages.as_array().unwrap().last().unwrap()["content"].clone();
    let answer: Value = serde_json::from_str(answer.as_str().unwrap()).unwrap();
    answer["documents"].as_array().unwrap().clone()
}

/// The three recorded questions rely on these searches.
#[test]
fn the_searches_behind_the_recorded_questions_find_the_right_files() {
    let ids = |found: &[Value]| -> Vec<String> {
        let ids = found.iter().map(|doc| doc["id"].as_str().unwrap());
        ids.map(str::to_string).collect()
    };
    let filled = searched("filled form");
    assert_eq!(ids(&filled), ["d5"]);
    assert_eq!(filled[0]["name_match"], json!(["filled"]));

    let passport = searched("passport-old.pdf");
    assert_eq!(ids(&passport), ["d3"]);
    assert_eq!(passport[0]["whole_name"], true);

    let either = searched("tenancy application form");
    assert_eq!(ids(&either), ["d5", "d6"]);
    assert_eq!(either[0]["name_match"], either[1]["name_match"]);
}

/// Each file of the proposed pack with its status after verify.
fn chosen(answer: &Answer) -> Vec<(String, &'static str)> {
    let proposed = answer
        .proposal
        .as_ref()
        .expect("the model proposed no pack");
    let verified = verify(
        &proposed.pack,
        &proposed.plan,
        &proposed.documents,
        AS_OF.parse().unwrap(),
        &owner(),
    )
    .unwrap();
    let mut chosen = Vec::new();
    for item in &verified.items {
        // An empty slot is one nobody asked for.
        assert!(!item.hashes.is_empty(), "{item:?}");
        for hash in &item.hashes {
            let mut documents = proposed.documents.iter();
            let doc = documents.find(|doc| &doc.hash == hash).unwrap();
            chosen.push((doc.id.clone(), item.status.as_str()));
        }
    }
    chosen.sort();
    chosen
}

#[test]
fn the_filled_form_goes_in_the_pack_and_no_other_file_does() {
    let answer = replayed("a pack that includes my filled form and right to rent");

    let expected = [("d4".to_string(), "ok"), ("d5".to_string(), "not_checked")];
    assert_eq!(chosen(&answer), expected);
}

#[test]
fn an_expired_passport_asked_for_by_name_goes_in_and_the_reply_says_it_expired() {
    let answer = replayed("a pack with passport-old.pdf and my right to rent");

    let expected = [("d3".to_string(), "problem"), ("d4".to_string(), "ok")];
    assert_eq!(chosen(&answer), expected);
    // As the exact file, not in a slot picked by type: there a failing file stays out.
    let proposed = answer.proposal.as_ref().unwrap();
    let mut items = proposed.plan.items.iter();
    let passport = items.find(|item| item.doc_ids == ["d3"]).unwrap();
    let mut slots = proposed.pack.requirements.iter();
    let slot = slots.find(|req| req.id == passport.requirement_id);
    assert!(slot.unwrap().by_file, "{passport:?}");
    let reply = answer.text.to_lowercase();
    assert!(reply.contains("expired"), "{reply}");
}

#[test]
fn a_request_that_fits_two_files_gets_a_question_that_names_both() {
    let answer = replayed("a pack with my tenancy application form and right to rent");

    assert_eq!(answer.proposal, None);
    let cited: Vec<&str> = answer.cited.iter().map(|doc| doc.id.as_str()).collect();
    assert!(
        cited.contains(&"d5") && cited.contains(&"d6"),
        "{}",
        answer.text
    );
}

/// In path order the documents are the council tax bill (d1) and the electricity bill (d2).
#[test]
fn a_bill_added_too_goes_next_to_the_first_one() {
    let replay = ReplayProvider::new(repo_path("evals/cassettes/two-bills"));
    let answers = conversation(
        "fixtures/two-bills",
        &[
            "make my rental pack",
            "leave out the council tax bill",
            "add my council tax bill too",
        ],
        &Provider::replay(&replay),
    );
    let bills = |answer: &Answer| {
        let proposed = answer.proposal.as_ref().expect("the plan did not change");
        let mut items = proposed.plan.items.iter();
        let slot = items.find(|item| item.requirement_id == "proof_of_address");
        slot.unwrap().doc_ids.clone()
    };
    assert_eq!(bills(&answers[1]), ["d2"]);
    assert_eq!(bills(&answers[2]), ["d2", "d1"]);
}
