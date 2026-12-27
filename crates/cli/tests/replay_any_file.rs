//! Replays the live answers for #167 (`evals/cassettes/any-file`): files the user asks for go
//! in as exactly those files, and a request that fits two files gets a question.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use doc_packer_core::agent::{Agent, Answer, Context};
use doc_packer_core::db::IndexDb;
use doc_packer_core::packs::Packs;
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::{ModelRole, Provider, ProviderConfig, ReplayProvider};
use doc_packer_core::rules::OwnerProfile;
use doc_packer_core::telemetry::{Step, TraceContext};
use doc_packer_core::verify::verify;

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

/// The recorded answer to `question` over `fixtures/any-file`. In path order its documents
/// are gym, parking, old passport, right to rent, the filled form (d5) and the blank one (d6).
fn replayed(question: &str) -> Answer {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("index.sqlite");
    docpack()
        .arg("index")
        .arg(repo_path("fixtures/any-file"))
        .arg("--db")
        .arg(&db_path)
        .assert()
        .success();
    docpack()
        .args(["classify", "--provider", "mock", "--mock-script"])
        .arg(repo_path("fixtures/any-file/classify-mock.json"))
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
    let replay = ReplayProvider::new(repo_path("evals/cassettes/any-file"));
    let provider = Provider::replay(&replay);
    let agent = Agent {
        provider: &provider,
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
    let trace = TraceContext::new_run(Step::Agent);
    agent
        .ask(&db, &context, &[], question, &trace, &mut |_| {
            ControlFlow::Continue(())
        })
        .unwrap()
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
#[ignore = "needs evals/cassettes/any-file: see evals/cassettes/README.md"]
fn the_filled_form_goes_in_the_pack_and_no_other_file_does() {
    let answer = replayed("a pack that includes my filled form and right to rent");

    let expected = [("d4".to_string(), "ok"), ("d5".to_string(), "not_checked")];
    assert_eq!(chosen(&answer), expected);
}

#[test]
#[ignore = "needs evals/cassettes/any-file: see evals/cassettes/README.md"]
fn an_expired_passport_asked_for_by_name_goes_in_and_the_reply_says_it_expired() {
    let answer = replayed("a pack with passport-old.pdf and my right to rent");

    let expected = [("d3".to_string(), "problem"), ("d4".to_string(), "ok")];
    assert_eq!(chosen(&answer), expected);
    assert!(answer.text.contains("expired"), "{}", answer.text);
}

#[test]
#[ignore = "needs evals/cassettes/any-file: see evals/cassettes/README.md"]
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
