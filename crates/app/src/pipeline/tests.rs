use super::*;
use crate::backend::packs_dir;
use crate::meter::SessionMeter;
use doc_packer_core::packs::parse_pack;
use doc_packer_core::provider::{
    ChatResponse, FinishReason, MockProvider, MockStep, ProviderConfig, ReplayProvider, ToolCall,
    Usage,
};
use doc_packer_core::verify::ItemStatus;
use std::fs;
use std::path::Path;
use std::sync::mpsc;
use tempfile::TempDir;

/// Synthetic corpus files (spec: repo holds synthetic documents only).
fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1/jordan")
}

const PACK_YAML: &str = "
id: test
name: Test pack
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
    rules: [not_expired, name_matches_owner]
  - id: p60
    label: P60
    doc_types: [p60]
    count: 1
    rules: [name_matches_owner]
";

fn turn(content: &str, tool_calls: Vec<ToolCall>) -> MockStep {
    let finish_reason = if tool_calls.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    };
    MockStep::Reply(ChatResponse {
        content: content.to_string(),
        tool_calls,
        usage: Usage::default(),
        finish_reason,
        latency_ms: 1,
        ttft_ms: None,
    })
}

fn call(name: &str, arguments: &str) -> Vec<ToolCall> {
    vec![ToolCall {
        id: format!("call-{name}"),
        name: name.to_string(),
        arguments: arguments.to_string(),
    }]
}

fn classified(doc_type: &str, expiry: Option<&str>) -> MockStep {
    let json = serde_json::json!({
        "doc_type": doc_type,
        "confidence": 0.95,
        "person_name": "Jordan Fixture",
        "issue_date": null,
        "expiry_date": expiry,
        "period_start": null,
        "period_end": null,
        "issuer": null,
        "evidence": "synthetic"
    });
    turn(&json.to_string(), Vec::new())
}

const PLAN: &str = r#"{"pack_id": "test", "items": [
    {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "The only passport [d1], 2020-01-01."},
    {"requirement_id": "p60", "doc_ids": ["d2"], "rationale": "The only P60."}
]}"#;

/// Classifies the two files, then the agent searches, proposes and closes.
fn pack_script() -> Vec<MockStep> {
    vec![
        classified("passport", Some("2020-01-01")),
        classified("p60", None),
        turn("Looking.", call("search_documents", "{}")),
        turn("", call("propose_pack", PLAN)),
        turn("Picked the passport and the P60.", Vec::new()),
    ]
}

/// A folder with two synthetic text PDFs from the corpus: `a-passport.pdf` and
/// `b-p60.pdf`, so path order is passport first (`d1`).
struct Setup {
    _docs: TempDir,
    _data: TempDir,
    input: RunInput,
}

fn setup() -> Setup {
    let docs = TempDir::new().unwrap();
    fs::copy(
        corpus().join("passport.pdf"),
        docs.path().join("a-passport.pdf"),
    )
    .unwrap();
    fs::copy(
        corpus().join("p60-2025-26.pdf"),
        docs.path().join("b-p60.pdf"),
    )
    .unwrap();
    let data = TempDir::new().unwrap();
    let input = RunInput {
        db_path: data.path().join("index.sqlite"),
        folders: vec![fs::canonicalize(docs.path()).unwrap()],
        request: Request::Pack(parse_pack(PACK_YAML).unwrap()),
        history: Vec::new(),
        plan: None,
        packs_dir: packs_dir(None),
        owner: OwnerProfile {
            name: "Jordan Fixture".into(),
            aliases: Vec::new(),
        },
        as_of: "2026-12-10".parse().unwrap(),
        classify: ClassifySetup {
            cache_dir: data.path().join("cache"),
            config: ProviderConfig::default(),
            local_model: None,
            meter: Arc::new(SessionMeter::default()),
        },
        files: crate::follow::Follower::default().within_limit(),
    };
    Setup {
        _docs: docs,
        _data: data,
        input,
    }
}

fn run(input: &RunInput, provider: &Provider) -> (anyhow::Result<RunEnd>, Vec<Event>) {
    let (tx, rx) = mpsc::channel();
    // Answered already: these tests are about the steps, not the notice.
    let result = run_message(
        input,
        provider,
        &Arc::new(Consent::allowed()),
        &Arc::new(AtomicBool::new(false)),
        &tx,
    );
    drop(tx);
    (result, rx.into_iter().collect())
}

fn reply(result: anyhow::Result<RunEnd>) -> Reply {
    match result.unwrap() {
        RunEnd::Replied(reply) => *reply,
        RunEnd::Stopped => panic!("expected a reply"),
    }
}

fn shown(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Note(text) | Event::Text(text) => Some(text.clone()),
            Event::Tool(name) => Some(format!("[{name}]")),
            _ => None,
        })
        .collect()
}

#[test]
fn a_pack_request_streams_the_steps_and_ends_with_a_plan_card() {
    let setup = setup();
    let mock = MockProvider::new(pack_script());

    let (result, events) = run(&setup.input, &Provider::mock(&mock));

    let reply = reply(result);
    assert_eq!(reply.text, "Picked the passport and the P60.");
    let card = reply.card.unwrap();
    assert_eq!(card.pack.name, "Test pack");
    assert_eq!(card.warning, None);
    let passport = &card.items[0];
    assert_eq!(passport.label, "Passport");
    assert_eq!(passport.files, vec!["a-passport.pdf"]);
    // The model's reason reads like its answers: a file name for the id, the list's dates.
    assert_eq!(
        passport.rationale.as_deref(),
        Some("The only passport a-passport.pdf, Jan 1, 2020.")
    );
    // Expired in 2020: the rule makes it a problem whatever the model said.
    assert_eq!(passport.status, ItemStatus::Problem);
    // One short reason, without the check's name.
    let reason = passport.reason.as_deref().unwrap();
    assert!(reason.starts_with("a-passport.pdf: expire"), "{reason}");
    assert_eq!(card.items[1].status, ItemStatus::Ok);
    let text = shown(&events);
    assert!(text.contains("Classified 2 of 2 new documents."), "{text}");
    assert!(
        text.contains("Looking.[search_documents][propose_pack]Picked the passport"),
        "{text}"
    );
    // Saved for Apply; nothing is copied until the user clicks it.
    let db = IndexDb::open(&setup.input.db_path).unwrap();
    assert!(db.saved_plan(card.plan_id).unwrap().is_some());
    assert_eq!(db.latest_apply().unwrap(), None);
}

#[test]
fn a_second_message_does_not_classify_again() {
    let setup = setup();
    run(
        &setup.input,
        &Provider::mock(&MockProvider::new(pack_script())),
    )
    .0
    .unwrap();

    // Only the agent's turns are scripted: a classify call would get the mock's 400.
    let second = MockProvider::new(pack_script().split_off(2));
    let (result, events) = run(&setup.input, &Provider::mock(&second));

    assert!(reply(result).card.is_some());
    assert_eq!(second.remaining(), 0);
    assert!(!shown(&events).contains("Classified"), "{}", shown(&events));
}

#[test]
fn a_failed_agent_run_on_a_pack_falls_back_to_the_rules_with_a_warning() {
    let setup = setup();
    let mut script = pack_script();
    script.truncate(3);
    script.push(MockStep::Timeout);
    let mock = MockProvider::new(script);

    let (result, _) = run(&setup.input, &Provider::mock(&mock));

    let reply = reply(result);
    assert_eq!(reply.text, "");
    let card = reply.card.unwrap();
    let warning = card.warning.unwrap();
    assert!(warning.starts_with("The agent gave no plan"), "{warning}");
    assert!(warning.contains("picked by the rules only"), "{warning}");
    // The rules still pick and check every slot: the expired passport is not picked.
    assert!(card.items[0].files.is_empty());
    assert_eq!(card.items[0].status, ItemStatus::Problem);
    assert_eq!(card.items[1].files, vec!["b-p60.pdf"]);
    assert_eq!(card.items[1].status, ItemStatus::Ok);
    let db = IndexDb::open(&setup.input.db_path).unwrap();
    assert!(db.saved_plan(card.plan_id).unwrap().is_some());
}

#[test]
fn a_replay_miss_on_a_pack_is_an_error_with_no_fallback() {
    let setup = setup();
    // Classifications already stored, so only the agent's call reaches the empty folder.
    run(
        &setup.input,
        &Provider::mock(&MockProvider::new(pack_script())),
    )
    .0
    .unwrap();
    let cassettes = TempDir::new().unwrap();
    let replay = ReplayProvider::new(cassettes.path());

    let (result, _) = run(&setup.input, &Provider::replay(&replay));

    let err = result.unwrap_err().to_string();
    assert_eq!(err, "replay has no cassette for an agent call");
}

/// The app's classify requests must match the CLI's byte for byte, or recordings miss.
/// Text PDFs only: scans and HEIC bytes vary by macOS version.
#[test]
fn replay_v1_classifies_corpus_pdfs_then_stops_at_the_agent() {
    let mut setup = setup();
    let docs = TempDir::new().unwrap();
    for name in ["passport.pdf", "p60-2025-26.pdf", "payslip-2026-11.pdf"] {
        fs::copy(corpus().join(name), docs.path().join(name)).unwrap();
    }
    setup.input.folders = vec![fs::canonicalize(docs.path()).unwrap()];
    let cassettes = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/cassettes/v1");
    let replay = ReplayProvider::new(cassettes);

    let (result, events) = run(&setup.input, &Provider::replay(&replay));

    let text = shown(&events);
    assert!(text.contains("Classified 3 of 3 new documents."), "{text}");
    let err = result.unwrap_err().to_string();
    assert_eq!(err, "replay has no cassette for an agent call");
}

/// Classifies both files and stores them, so a question run needs agent turns only.
fn classified_setup() -> Setup {
    let setup = setup();
    let mock = MockProvider::new(pack_script());
    run(&setup.input, &Provider::mock(&mock)).0.unwrap();
    setup
}

#[test]
fn a_question_is_answered_with_links_to_the_files_it_cites() {
    let mut setup = classified_setup();
    setup.input.request = Request::Question("When does my passport expire?".into());
    let mock = MockProvider::new(vec![
        turn(
            "",
            call("search_documents", r#"{"doc_types": ["passport"]}"#),
        ),
        turn("Your passport [d1] expired on 2020-01-01.", Vec::new()),
    ]);

    let (result, events) = run(&setup.input, &Provider::mock(&mock));

    let reply = reply(result);
    assert_eq!(reply.card, None);
    assert_eq!(reply.links.len(), 1);
    let link = &reply.links[0];
    assert_eq!(
        (link.id.as_str(), link.name.as_str()),
        ("d1", "a-passport.pdf")
    );
    assert!(link.path.is_file());
    assert!(shown(&events).starts_with("[search_documents]Your passport"));

    // The panel names the file for the id, with the file list's dates.
    let mut transcript = crate::chat::Transcript::default();
    for event in &events {
        transcript.apply(event);
    }
    transcript.end_reply(&reply.text);
    assert!(
        transcript
            .text()
            .ends_with("Your passport a-passport.pdf expired on Jan 1, 2020.\n\n"),
        "{}",
        transcript.text()
    );
    // The model's own words keep the id, so a follow-up can still cite it.
    assert_eq!(reply.text, "Your passport [d1] expired on 2020-01-01.");
}

/// A question to the model on this Mac, answered by `mock`.
fn asked_on_this_mac(mock: &MockProvider, provider: &Provider) -> String {
    let mut setup = classified_setup();
    setup.input.request = Request::Question("When does my passport expire?".into());
    setup.input.classify.local_model = Some(crate::local_model::LocalModel::default());
    let (result, _) = run(&setup.input, provider);
    assert_eq!(mock.bodies().len(), 1);
    result.unwrap_err().to_string()
}

#[test]
fn a_chat_too_long_for_the_model_on_this_mac_says_what_to_do() {
    let mock = MockProvider::new(vec![MockStep::Http {
        status: 400,
        message: "exceeds the available context size".into(),
    }]);
    let message = asked_on_this_mac(&mock, &Provider::mock(&mock));
    assert!(message.contains("Click New chat"), "{message}");
}

#[test]
fn a_model_on_this_mac_that_ends_by_itself_is_an_error_not_a_stop() {
    let mock = MockProvider::new(vec![MockStep::Stall]);
    let sent = mock.clone();
    let gone = Provider::mock(&mock).with_stop_check(Arc::new(move || !sent.bodies().is_empty()));
    let message = asked_on_this_mac(&mock, &gone);
    assert!(message.contains("AI on this Mac stopped"), "{message}");
}

#[test]
fn a_follow_up_sends_the_history_and_its_proposal_becomes_a_plan_card() {
    let mut setup = classified_setup();
    setup.input.request = Request::Question("Only the passport and the P60, please".into());
    setup.input.history = vec![ChatTurn {
        user: "A pack with my documents".into(),
        assistant: "Which ones?".into(),
    }];
    let custom = r#"{"doc_types": ["passport", "p60"], "items": [
        {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"},
        {"requirement_id": "p60", "doc_ids": ["d2"], "rationale": "b"}
    ]}"#;
    let mock = MockProvider::new(vec![
        turn("", call("propose_pack", custom)),
        turn("Here it is.", Vec::new()),
    ]);

    let (result, _) = run(&setup.input, &Provider::mock(&mock));

    let card = reply(result).card.unwrap();
    assert_eq!(card.pack.id, "custom");
    assert_eq!(card.items.len(), 2);
    assert_eq!(card.items[1].files, vec!["b-p60.pdf"]);
    let sent = mock.bodies()[0]["messages"].to_string();
    assert!(sent.contains("Which ones?"), "{sent}");
}

#[test]
fn the_next_message_can_change_the_plan_that_was_shown() {
    let mut setup = classified_setup();
    setup.input.request = Request::Question("A pack with my passport and P60".into());
    let mock = MockProvider::new(vec![
        turn(
            "",
            call("propose_pack", r#"{"doc_types": ["passport", "p60"]}"#),
        ),
        turn("The pack is ready.", Vec::new()),
        turn("", call("change_pack", r#"{"take_out": ["p60"]}"#)),
        turn("I took out the P60.", Vec::new()),
    ]);
    let provider = Provider::mock(&mock);
    let first = reply(run(&setup.input, &provider).0);
    setup.input.history = vec![crate::chat::history_turn(
        "A pack with my passport and P60",
        &first,
    )];
    setup.input.plan = first.plan;

    setup.input.request = Request::Question("without the P60".into());
    let second = reply(run(&setup.input, &provider).0);

    let sent = mock.bodies()[2]["messages"].to_string();
    assert!(
        sent.contains("The plan on their screen is `custom`"),
        "{sent}"
    );
    let files: Vec<String> = second
        .card
        .unwrap()
        .items
        .into_iter()
        .flat_map(|item| item.files)
        .collect();
    assert!(!files.contains(&"b-p60.pdf".to_string()), "{files:?}");
}

/// The owner's case (#167): the filled form is of type `other`, like three more files.
#[test]
fn a_filled_form_the_user_asks_for_goes_in_the_pack_as_not_checked() {
    let mut setup = setup();
    let docs = setup.input.folders[0].clone();
    for (source, name) in [
        ("employment-letter.pdf", "c-form (filled).pdf"),
        ("tenancy-agreement.pdf", "c-form.pdf"),
        ("utility-bill-2026-07.pdf", "d-gym.pdf"),
        ("utility-bill-2026-11.pdf", "e-parking.pdf"),
        ("right-to-rent-check.pdf", "f-rent.pdf"),
    ] {
        fs::copy(corpus().join(source), docs.join(name)).unwrap();
    }
    setup.input.request =
        Request::Question("a pack that includes my filled form and right to rent".into());
    let propose = r#"{"doc_types": ["right_to_rent"], "files": ["d3"], "items": [
        {"requirement_id": "right_to_rent", "doc_ids": ["d7"], "rationale": "Valid."}
    ]}"#;
    let mock = MockProvider::new(vec![
        classified("passport", Some("2031-05-01")),
        classified("p60", None),
        classified("other", None),
        classified("other", None),
        classified("other", None),
        classified("other", None),
        classified("right_to_rent", Some("2029-08-31")),
        turn("", call("search_documents", r#"{"text": "filled form"}"#)),
        turn("", call("propose_pack", propose)),
        turn("The form was not checked.", Vec::new()),
    ]);

    let (result, _) = run(&setup.input, &Provider::mock(&mock));

    let card = reply(result).card.unwrap();
    assert_eq!(card.items[0].status, ItemStatus::Ok, "{card:?}");
    let form = &card.items[1];
    assert_eq!(form.status, ItemStatus::NotChecked);
    assert_eq!(form.label, "c-form (filled).pdf");
    assert_eq!(form.reason, None);
    assert_eq!(card.file_count(), 2);

    let target = TempDir::new().unwrap();
    let applied = crate::apply_flow::apply_saved_plan(
        &setup.input.db_path,
        card.plan_id,
        &card.pack,
        target.path(),
    );
    // One line: nothing says that the form is not ok.
    assert_eq!(applied.lines.len(), 1, "{:?}", applied.lines);
    let copy = target.path().join("02-c-form-filled.pdf");
    assert!(copy.exists());
    let readme = fs::read_to_string(target.path().join("README.txt")).unwrap();
    assert!(
        readme.contains("[ ] 02-c-form-filled.pdf  c-form (filled).pdf: not checked"),
        "{readme}"
    );

    let undo = applied.operation_id.unwrap();
    crate::apply_flow::undo_operation(&setup.input.db_path, undo).unwrap();
    assert!(!copy.exists());
    assert!(docs.join("c-form (filled).pdf").exists());
}

#[test]
fn an_expired_passport_asked_for_by_name_goes_in_with_the_reason_on_the_card() {
    let mut setup = classified_setup();
    setup.input.request = Request::Question("a pack with a-passport.pdf".into());
    let propose = r#"{"files": ["d1"], "items": []}"#;
    let mock = MockProvider::new(vec![
        turn("", call("propose_pack", propose)),
        turn("It expired.", Vec::new()),
    ]);

    let (result, _) = run(&setup.input, &Provider::mock(&mock));

    let card = reply(result).card.unwrap();
    let passport = &card.items[0];
    assert_eq!(passport.status, ItemStatus::Problem);
    assert_eq!(passport.files, ["a-passport.pdf"]);
    let reason = passport.reason.as_deref().unwrap();
    assert!(reason.starts_with("expired 2020-01-01"), "{reason}");

    let target = TempDir::new().unwrap();
    let applied = crate::apply_flow::apply_saved_plan(
        &setup.input.db_path,
        card.plan_id,
        &card.pack,
        target.path(),
    );
    assert!(!applied.failed, "{:?}", applied.lines);
    assert!(target.path().join("01-passport.pdf").exists());
    let readme = fs::read_to_string(target.path().join("README.txt")).unwrap();
    assert!(
        readme.contains("[ ] 01-passport.pdf  passport: expired 2020-01-01"),
        "{readme}"
    );
}

#[test]
fn export_takes_an_unchecked_file_and_an_expired_exact_file() {
    let mut setup = setup();
    setup.input.request = Request::Question("a pack with a-passport.pdf and b-p60.pdf".into());
    let propose = r#"{"files": ["d1", "d2"], "items": []}"#;
    let mock = MockProvider::new(vec![
        classified("passport", Some("2020-01-01")),
        classified("other", None),
        turn("", call("propose_pack", propose)),
        turn("The passport expired.", Vec::new()),
    ]);
    let (result, _) = run(&setup.input, &Provider::mock(&mock));
    let card = reply(result).card.unwrap();
    let statuses: Vec<ItemStatus> = card.items.iter().map(|item| item.status).collect();
    assert_eq!(statuses, [ItemStatus::Problem, ItemStatus::NotChecked]);

    let target = TempDir::new().unwrap();
    let exported = crate::apply_flow::export_saved_plan(
        &setup.input.db_path,
        card.plan_id,
        &card.pack,
        target.path(),
    );

    assert!(!exported.failed, "{:?}", exported.lines);
    assert!(exported.lines[0].contains("(2 pages, "), "{exported:?}");
    // Only the passport is not ok, and no file was skipped.
    assert_eq!(exported.lines.len(), 2, "{exported:?}");
    assert!(exported.lines[1].starts_with("1 items"), "{exported:?}");
    crate::apply_flow::undo_operation(&setup.input.db_path, exported.operation_id.unwrap())
        .unwrap();
    assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
}

#[test]
fn a_failed_question_is_an_error_with_no_fallback() {
    let mut setup = classified_setup();
    setup.input.request = Request::Question("Do I have a P60?".into());
    let mock = MockProvider::new(vec![MockStep::Timeout]);

    let (result, _) = run(&setup.input, &Provider::mock(&mock));

    let err = result.unwrap_err().to_string();
    assert!(err.starts_with("the agent model call failed"), "{err}");
}

#[test]
fn an_undo_the_agent_proposes_is_handed_back_not_done() {
    let mut setup = setup();
    let (result, _) = run(
        &setup.input,
        &Provider::mock(&MockProvider::new(pack_script())),
    );
    let card = reply(result).card.unwrap();
    let target = TempDir::new().unwrap();
    let applied = crate::apply_flow::apply_saved_plan(
        &setup.input.db_path,
        card.plan_id,
        &card.pack,
        target.path(),
    );
    assert!(!applied.failed, "{:?}", applied.lines);
    setup.input.request = Request::Question("Undo that".into());
    let mock = MockProvider::new(vec![
        turn("", call("undo_last_apply", "{}")),
        turn("Confirm to undo.", Vec::new()),
    ]);

    let (result, _) = run(&setup.input, &Provider::mock(&mock));

    let undo = reply(result).undo.unwrap();
    assert_eq!(Some(undo.operation_id), applied.operation_id);
    assert!(target.path().join("README.txt").exists());
}

#[test]
fn stop_before_the_run_stops_at_indexing() {
    let setup = setup();
    let mock = MockProvider::new(Vec::new());
    let (tx, _rx) = mpsc::channel();

    let result = run_message(
        &setup.input,
        &Provider::mock(&mock),
        &Arc::new(Consent::default()),
        &Arc::new(AtomicBool::new(true)),
        &tx,
    );

    assert_eq!(result.unwrap(), RunEnd::Stopped);
    assert!(mock.requests().is_empty());
}

/// Runs `setup`'s message and presses Stop once `sent` calls are with the server.
fn run_and_stop(setup: &Setup, mock: &MockProvider, sent: usize) -> anyhow::Result<RunEnd> {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, _rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            run_message(
                &setup.input,
                &Provider::mock(mock),
                &Arc::new(Consent::allowed()),
                &stop,
                &tx,
            )
        });
        while mock.bodies().len() < sent && !worker.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap()
    })
}

/// The status and cost of every model call traced so far, oldest first.
fn traced(setup: &Setup) -> Vec<(&'static str, Option<f64>)> {
    let db = IndexDb::open(&setup.input.db_path).unwrap();
    let traces = db.traces().unwrap().traces;
    traces.iter().map(|t| (t.status(), t.cost_usd)).collect()
}

#[test]
fn stop_ends_a_silent_chat_turn_and_its_cost_is_counted() {
    let mut setup = classified_setup();
    setup.input.request = Request::Question("When does my passport expire?".into());
    setup.input.classify.config.plan.timeout_secs = 5;
    setup.input.classify.meter = Arc::new(SessionMeter::default());
    let before = traced(&setup).len();
    let mock = MockProvider::new(vec![MockStep::Stall]);

    let result = run_and_stop(&setup, &mock, 1);

    assert_eq!(result.unwrap(), RunEnd::Stopped);
    let cost = setup.input.classify.meter.stats().cost_usd;
    assert!(cost > 0.0);
    assert_eq!(traced(&setup)[before..], [("cancelled", Some(cost))]);
}

#[test]
fn stop_while_the_agent_labels_a_file_again_starts_no_retry() {
    let mut setup = classified_setup();
    setup.input.request = Request::Question("Is that really a passport?".into());
    setup.input.classify.config.classify.timeout_secs = 5;
    let before = traced(&setup).len();
    let mock = MockProvider::by_role(
        vec![MockStep::Stall],
        vec![turn("", call("classify_document", r#"{"id": "d1"}"#))],
    );

    let result = run_and_stop(&setup, &mock, 2);

    assert_eq!(result.unwrap(), RunEnd::Stopped);
    assert_eq!(mock.bodies().len(), 2);
    let mut statuses: Vec<&str> = traced(&setup)[before..].iter().map(|t| t.0).collect();
    statuses.sort();
    assert_eq!(statuses, ["cancelled", "ok"]);
}

/// The agent's time limit passes while `classify_document` hangs; Stop comes after that.
fn stop_after_the_agent_timed_out(request: Request) -> anyhow::Result<RunEnd> {
    let mut setup = classified_setup();
    setup.input.request = request;
    setup.input.classify.config.plan.timeout_secs = 1;
    let mock = MockProvider::by_role(
        vec![MockStep::Stall],
        vec![turn("", call("classify_document", r#"{"id": "d1"}"#))],
    );
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, _rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            stop.store(true, Ordering::Relaxed);
        });
        run_message(
            &setup.input,
            &Provider::mock(&mock),
            &Arc::new(Consent::allowed()),
            &stop,
            &tx,
        )
    })
}

#[test]
fn stop_after_a_pack_request_timed_out_gives_no_rules_only_card() {
    let pack = Request::Pack(parse_pack(PACK_YAML).unwrap());
    let result = stop_after_the_agent_timed_out(pack);
    assert_eq!(result.unwrap(), RunEnd::Stopped);
}

#[test]
fn stop_after_a_question_timed_out_is_a_stop_not_an_error() {
    let question = Request::Question("Is that really a passport?".into());
    let result = stop_after_the_agent_timed_out(question);
    assert_eq!(result.unwrap(), RunEnd::Stopped);
}

#[test]
fn no_folders_is_an_error_and_leaves_the_index_alone() {
    let mut setup = setup();
    setup.input.folders.clear();
    let (result, events) = run(
        &setup.input,
        &Provider::mock(&MockProvider::new(Vec::new())),
    );
    assert!(result.unwrap_err().to_string().contains("add a folder"));
    assert!(events.is_empty());
}

#[test]
fn a_refused_image_file_is_counted_not_failed() {
    let mut setup = setup();
    let images = TempDir::new().unwrap();
    fs::copy(
        corpus().join("passport-photo.jpg"),
        images.path().join("photo.jpg"),
    )
    .unwrap();
    setup.input.folders = vec![fs::canonicalize(images.path()).unwrap()];
    let mock = MockProvider::new(Vec::new());
    let consent = Arc::new(Consent::default());
    consent.answer(false);
    let (tx, rx) = mpsc::channel();

    let result = run_message(
        &setup.input,
        &Provider::mock(&mock),
        &consent,
        &Arc::new(AtomicBool::new(false)),
        &tx,
    );
    drop(tx);
    let events: Vec<Event> = rx.into_iter().collect();

    // Nothing classified, so nothing for the agent to work with.
    assert!(result.unwrap_err().to_string().contains("no classified"));
    assert!(mock.requests().is_empty());
    let text = shown(&events);
    assert!(text.contains("1 images not sent"), "{text}");
}

#[test]
fn a_run_fills_the_meter() {
    let setup = setup();
    let mock = MockProvider::new(pack_script());
    let (result, _) = run(&setup.input, &Provider::mock(&mock));
    assert!(result.is_ok());
    let stats = setup.input.classify.meter.stats();
    assert!(stats.model.is_some());
    assert!(stats.last_latency_ms.is_some());
    assert!(!stats.fallback);
}

#[test]
fn typed_text_always_goes_to_the_agent_as_a_question() {
    for text in [
        "when does my visa expire?",
        "What is my rental deposit?",
        "Build my UK visa pack",
    ] {
        assert_eq!(
            Message::typed(text.to_string()).request(),
            Request::Question(text.to_string())
        );
    }
    let pack = parse_pack(PACK_YAML).unwrap();
    assert_eq!(Message::button(&pack).request(), Request::Pack(pack));
}

/// What one demo step shows: the answer, its file links, and the Plan card's pack and files.
#[derive(Debug, PartialEq)]
struct Shown {
    text: String,
    links: Vec<String>,
    card: Option<(String, Vec<Vec<String>>, bool)>,
}

/// The demo in `demo/README.md`: two typed questions, then the UK visa button. A fresh
/// mock each time, as the app reads the script once per launch.
fn run_demo(input: &mut RunInput) -> Vec<Shown> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("demo/mock-chat.json");
    let provider = Provider::mock(&MockProvider::from_file(&script).unwrap());
    let uk_visa = Packs::open(&input.packs_dir)
        .unwrap()
        .named("uk-visa")
        .unwrap();
    let messages = [
        Message::typed("When does my passport expire?".into()),
        Message::typed("Make a pack with my passport and eVisa".into()),
        Message::button(&uk_visa),
    ];
    input.history.clear();
    let mut shown = Vec::new();
    for message in messages {
        input.request = message.request();
        let reply = reply(run(input, &provider).0);
        input
            .history
            .push(crate::chat::history_turn(&message.text, &reply));
        shown.push(Shown {
            text: reply.text,
            links: reply.links.into_iter().map(|link| link.name).collect(),
            card: reply.card.map(|card| {
                let files = card.items.into_iter().map(|item| item.files).collect();
                (card.pack.id, files, card.warning.is_some())
            }),
        });
    }
    shown
}

#[test]
fn the_demo_gives_the_same_answers_when_every_file_is_already_classified() {
    let mut setup = setup();
    let docs = TempDir::new().unwrap();
    for name in ["evisa-status.pdf", "p60-2025-26.pdf", "passport.pdf"] {
        fs::copy(corpus().join(name), docs.path().join(name)).unwrap();
    }
    setup.input.folders = vec![fs::canonicalize(docs.path()).unwrap()];

    let first = run_demo(&mut setup.input);
    // Same data dir: the three classifications are stored now, so no classify call.
    let second = run_demo(&mut setup.input);

    assert_eq!(first, second);
    assert!(first[0].text.contains("1 May 2031"), "{:?}", first[0]);
    assert_eq!(first[0].links, vec!["passport.pdf"]);
    let (pack, files, rules_only) = first[1].card.clone().unwrap();
    assert_eq!(pack, "custom");
    assert_eq!(files, vec![vec!["passport.pdf"], vec!["evisa-status.pdf"]]);
    assert!(!rules_only);
    // Scripted to time out, so the rules pick the UK visa files.
    let (pack, _, rules_only) = first[2].card.clone().unwrap();
    assert_eq!(pack, "uk-visa");
    assert!(rules_only);
}

#[test]
fn a_message_never_sends_the_files_the_user_has_not_agreed_to() {
    use crate::indexer::{FilesToLabel, IndexJob, run_index};
    let mut setup = setup();
    let input = &mut setup.input;
    run_index(&input.db_path, &input.folders, &IndexJob::default(), None).unwrap();
    let db = IndexDb::open(&input.db_path).unwrap();
    let files = db.files().unwrap();
    input.request = Request::Question("When does my passport expire?".into());
    // The P60 waits for a yes; the passport may be labelled.
    input.files = FilesToLabel::WithinLimit {
        held: [files[1].hash.clone()].into(),
        agreed: Default::default(),
    };
    let mock = MockProvider::new(vec![
        classified("passport", Some("2031-05-01")),
        turn("In 2031.", Vec::new()),
    ]);

    let (result, _) = run(input, &Provider::mock(&mock));

    assert_eq!(reply(result).text, "In 2031.");
    // Agent turns are not in this list: one classify call, for the passport.
    assert_eq!(mock.requests().len(), 1);
    assert!(db.classification(&files[0].hash).unwrap().is_some());
    assert!(db.classification(&files[1].hash).unwrap().is_none());
}

#[test]
fn a_message_after_a_folder_was_classified_goes_straight_to_the_agent() {
    use crate::indexer::{ClassifyRun, IndexJob, run_classify, run_index};
    let setup = setup();
    let input = &setup.input;
    run_index(&input.db_path, &input.folders, &IndexJob::default(), None).unwrap();
    let on_add = MockProvider::new(vec![
        classified("passport", Some("2020-01-01")),
        classified("p60", None),
    ]);
    let on_add_run = ClassifyRun {
        backend: crate::backend::Backend::Mock(on_add),
        consent: Arc::new(Consent::allowed()),
        setup: ClassifySetup {
            cache_dir: input.classify.cache_dir.clone(),
            config: ProviderConfig::default(),
            local_model: None,
            meter: input.classify.meter.clone(),
        },
        keychain_service: None,
        files: crate::follow::Follower::default().within_limit(),
    };
    run_classify(&input.db_path, &on_add_run, &IndexJob::classifying(), None).unwrap();
    // Agent turns only: a classify request here would get a plan and fail the run.
    let chat = MockProvider::new(pack_script().split_off(2));

    let (result, events) = run(input, &Provider::mock(&chat));

    assert_eq!(reply(result).text, "Picked the passport and the P60.");
    assert!(!shown(&events).contains("Classified"));
    assert!(!events.iter().any(|e| matches!(e, Event::Progress { .. })));
}
