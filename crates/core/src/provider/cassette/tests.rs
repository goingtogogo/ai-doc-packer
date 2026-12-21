use super::*;
use crate::provider::{
    ApiKey, ChatRequest, ChatResponse, FinishReason, JsonSchema, Message, MockProvider, MockStep,
    ProviderError, ToolCall, ToolDef, Usage,
};
use serde_json::json;
use std::ops::ControlFlow;

fn reply(content: &str) -> ChatResponse {
    ChatResponse {
        content: content.to_string(),
        tool_calls: Vec::new(),
        usage: Usage {
            input_tokens: 20,
            output_tokens: 4,
            estimated: false,
        },
        finish_reason: FinishReason::Stop,
        latency_ms: 0,
        ttft_ms: None,
    }
}

fn request(text: &str) -> ChatRequest {
    let mut request = ChatRequest::new("test-model", vec![Message::user(text)]);
    request.prompt_version = Some("classify-v1".to_string());
    request
}

fn no_tokens() -> impl FnMut(&str) -> ControlFlow<()> {
    |_| ControlFlow::Continue(())
}

fn recorder(steps: Vec<MockStep>, dir: &Path) -> RecordingProvider {
    RecordingProvider::new(Provider::mock(&MockProvider::new(steps)), dir)
}

/// Records `request` with a mock reply and returns the file it was saved as.
fn record_one(request: &ChatRequest, dir: &Path) -> PathBuf {
    let before = files_in(dir);
    let recording = recorder(vec![MockStep::Reply(reply("ok"))], dir);
    Provider::recording(&recording)
        .chat(request, &mut no_tokens())
        .unwrap();
    let after = files_in(dir);
    after
        .into_iter()
        .find(|file| !before.contains(file))
        .expect("a new cassette")
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
        Err(_) => Vec::new(),
    }
}

// Normalises timings, which a replay measures afresh.
fn without_timings(mut response: ChatResponse) -> ChatResponse {
    response.latency_ms = 0;
    response.ttft_ms = None;
    response
}

#[test]
fn a_recorded_reply_replays_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let mut answer = reply("Plan: copy three files.");
    answer.finish_reason = FinishReason::ToolCalls;
    answer.tool_calls = vec![ToolCall {
        id: "call_1".into(),
        name: "search_index".into(),
        arguments: r#"{"doc_types":["p60"]}"#.into(),
    }];
    let recording = recorder(vec![MockStep::Reply(answer.clone())], dir.path());
    let recorded = Provider::recording(&recording)
        .chat(&request("hello"), &mut no_tokens())
        .unwrap();
    assert_eq!(without_timings(recorded), answer);
    assert!(recording.take_write_errors().is_empty());

    let replay = ReplayProvider::new(dir.path());
    let mut pieces = Vec::new();
    let replayed = Provider::replay(&replay)
        .chat(&request("hello"), &mut |piece| {
            pieces.push(piece.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(without_timings(replayed), answer);
    assert_eq!(pieces.concat(), answer.content);
    assert!(replay.misses().is_empty());
}

#[test]
fn cassettes_hold_the_raw_reply_and_replay_normalises_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut answer = reply("");
    answer.tool_calls = vec![ToolCall {
        id: "call_1".into(),
        name: "search_index".into(),
        arguments: r#"{"doc_types": ["P60"]}"#.into(),
    }];
    let recording = recorder(vec![MockStep::Reply(answer)], dir.path());
    Provider::recording(&recording)
        .chat(&request("a"), &mut no_tokens())
        .unwrap();
    let text = std::fs::read_to_string(&files_in(dir.path())[0]).unwrap();
    assert!(text.contains("P60"), "{text}");

    let replayed = Provider::replay(&ReplayProvider::new(dir.path()))
        .chat(&request("a"), &mut no_tokens())
        .unwrap();
    assert_eq!(replayed.tool_calls[0].arguments, r#"{"doc_types":["p60"]}"#);
}

#[test]
fn a_request_with_no_cassette_fails_and_is_listed_as_a_miss() {
    let dir = tempfile::tempdir().unwrap();
    let replay = ReplayProvider::new(dir.path());
    let outcome = Provider::replay(&replay).chat(&request("never recorded"), &mut no_tokens());
    let misses = replay.misses();
    assert_eq!(misses.len(), 1);
    assert_eq!(misses[0].model, "test-model");
    assert_eq!(misses[0].prompt_version.as_deref(), Some("classify-v1"));
    assert_eq!(
        outcome,
        Err(ProviderError::ReplayMiss {
            cassette: misses[0].hash(),
            reason: "no cassette".into(),
        })
    );
    assert_eq!(
        crate::provider::error_kind(&outcome, false),
        crate::provider::ErrorKind::ReplayMiss
    );
}

#[test]
fn errors_and_stopped_replies_are_not_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let recording = recorder(
        vec![MockStep::Timeout, MockStep::Reply(reply("one two three"))],
        dir.path(),
    );
    let provider = Provider::recording(&recording);
    assert_eq!(
        provider.chat(&request("a"), &mut no_tokens()),
        Err(ProviderError::Timeout)
    );
    let stopped = provider.chat(&request("b"), &mut |_| ControlFlow::Break(()));
    assert!(matches!(stopped, Err(ProviderError::Cancelled { .. })));
    assert!(files_in(dir.path()).is_empty());
}

#[test]
fn replay_can_be_stopped_like_a_live_stream() {
    let dir = tempfile::tempdir().unwrap();
    record_one(&request("a"), dir.path());
    let replay = ReplayProvider::new(dir.path());
    let stopped = Provider::replay(&replay).chat(&request("a"), &mut |_| ControlFlow::Break(()));
    assert!(matches!(stopped, Err(ProviderError::Cancelled { .. })));
    assert!(replay.misses().is_empty());
}

#[test]
fn model_prompt_version_input_and_budget_each_change_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut other_model = request("hello");
    other_model.model = "other-model".into();
    let mut other_prompt = request("hello");
    other_prompt.prompt_version = Some("classify-v2".into());
    let mut other_budget = request("hello");
    other_budget.max_tokens = Some(500);
    let requests = [
        request("hello"),
        other_model,
        other_prompt,
        request("hello!"),
        other_budget,
    ];
    for request in &requests {
        record_one(request, dir.path());
    }
    assert_eq!(files_in(dir.path()).len(), requests.len());
}

#[test]
fn timeout_and_the_order_of_extra_fields_do_not_change_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = request("hello");
    first.extra.insert("a".into(), json!(1));
    first.extra.insert("b".into(), json!({"y": 2, "x": 1}));
    let mut second = request("hello");
    second.extra.insert("b".into(), json!({"x": 1, "y": 2}));
    second.extra.insert("a".into(), json!(1));
    second.timeout_secs = Some(99);
    record_one(&first, dir.path());
    let replayed =
        Provider::replay(&ReplayProvider::new(dir.path())).chat(&second, &mut no_tokens());
    assert!(replayed.is_ok(), "{replayed:?}");
}

#[test]
fn canonical_json_sorts_keys_at_every_depth() {
    let value = json!({"b": [{"d": 1, "c": 2}], "a": null});
    assert_eq!(canonical_json(&value), r#"{"a":null,"b":[{"c":2,"d":1}]}"#);
}

#[test]
fn a_cassette_under_the_wrong_name_is_a_miss_not_a_reply() {
    let dir = tempfile::tempdir().unwrap();
    let a_file = record_one(&request("a"), dir.path());
    // Find b's name from its miss, then copy a's cassette there.
    let replay = ReplayProvider::new(dir.path());
    let _ = Provider::replay(&replay).chat(&request("b"), &mut no_tokens());
    let b_file = dir.path().join(replay.misses()[0].file_name());
    std::fs::copy(a_file, b_file).unwrap();

    let replay = ReplayProvider::new(dir.path());
    match Provider::replay(&replay).chat(&request("b"), &mut no_tokens()) {
        Err(ProviderError::ReplayMiss { reason, .. }) => {
            assert!(reason.contains("different key"), "{reason}")
        }
        other => panic!("expected a miss, got {other:?}"),
    }
    assert_eq!(replay.misses().len(), 1);
}

#[test]
fn errors_name_the_cassette_by_hash_never_by_path() {
    let dir = tempfile::tempdir().unwrap();
    let file = record_one(&request("a"), dir.path());
    std::fs::write(&file, "not json").unwrap();
    let outcome =
        Provider::replay(&ReplayProvider::new(dir.path())).chat(&request("a"), &mut no_tokens());
    let Err(ProviderError::ReplayMiss { reason, .. }) = outcome else {
        panic!("expected a miss, got {outcome:?}");
    };
    assert!(
        !reason.contains(&dir.path().display().to_string()),
        "{reason}"
    );
    assert!(reason.contains("not valid"), "{reason}");
}

#[test]
fn re_recording_a_key_keeps_the_existing_cassette_and_counts_it() {
    let dir = tempfile::tempdir().unwrap();
    record_one(&request("a"), dir.path());
    let recording = recorder(vec![MockStep::Reply(reply("second"))], dir.path());
    let answer = Provider::recording(&recording)
        .chat(&request("a"), &mut no_tokens())
        .unwrap();
    assert_eq!(answer.content, "second");
    assert_eq!(recording.skipped(), 1);
    let replayed = Provider::replay(&ReplayProvider::new(dir.path()))
        .chat(&request("a"), &mut no_tokens())
        .unwrap();
    assert_eq!(replayed.content, "ok");
}

#[test]
fn two_threads_recording_one_key_save_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let recording = recorder(
        vec![MockStep::Reply(reply("x")), MockStep::Reply(reply("x"))],
        dir.path(),
    );
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let provider = Provider::recording(&recording);
            std::thread::spawn(move || provider.chat(&request("a"), &mut no_tokens()))
        })
        .collect();
    for handle in handles {
        handle.join().unwrap().unwrap();
    }
    assert_eq!(files_in(dir.path()).len(), 1);
    assert_eq!(recording.skipped(), 1);
    assert!(recording.take_write_errors().is_empty());
}

#[test]
fn a_failed_write_still_returns_the_reply_and_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    // A file where the folder should be: the cassette can't be written.
    let blocked = dir.path().join("blocked");
    std::fs::write(&blocked, "").unwrap();
    let recording = recorder(vec![MockStep::Reply(reply("kept"))], &blocked);
    let answer = Provider::recording(&recording)
        .chat(&request("a"), &mut no_tokens())
        .unwrap();
    assert_eq!(answer.content, "kept");
    assert_eq!(recording.take_write_errors().len(), 1);
}

#[test]
fn recording_keeps_the_wrapped_providers_name() {
    let dir = tempfile::tempdir().unwrap();
    let recording = recorder(Vec::new(), dir.path());
    assert_eq!(Provider::recording(&recording).name(), "mock");
    let live = Provider::live("http://127.0.0.1:9/v1", &ApiKey::new("k").unwrap());
    let recording = RecordingProvider::new(live, dir.path());
    assert_eq!(Provider::recording(&recording).name(), "openai");
}

/// Records the live provider (against a local mock server) and checks the cassette
/// holds neither the key nor any header, nor the request's text.
#[test]
fn an_http_cassette_never_holds_the_key_headers_or_request() {
    let mut server = mockito::Server::new();
    let body = concat!(
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"p60"},"finish_reason":null}]}"#,
        "\n\n",
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        "\n\n",
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":0,"model":"m","choices":[],"usage":{"prompt_tokens":12,"completion_tokens":1,"total_tokens":13}}"#,
        "\n\n",
        "data: [DONE]\n\n",
    );
    let mock = server
        .mock("POST", "/v1/chat/completions")
        .match_header("authorization", "Bearer sk-secret-test-key-123")
        .with_header("content-type", "text/event-stream")
        .with_body(body)
        .create();
    let key = ApiKey::new("sk-secret-test-key-123").unwrap();
    let live = Provider::live(&format!("{}/v1", server.url()), &key);

    let dir = tempfile::tempdir().unwrap();
    let recording = RecordingProvider::new(live, dir.path());
    let mut sent = request("Synthetic document text for Alex Example");
    sent.timeout_secs = Some(5);
    let response = Provider::recording(&recording)
        .chat(&sent, &mut no_tokens())
        .unwrap();
    mock.assert();
    assert_eq!(response.content, "p60");

    let files = files_in(dir.path());
    assert_eq!(files.len(), 1);
    let text = std::fs::read_to_string(&files[0]).unwrap().to_lowercase();
    for secret in [
        "sk-secret-test-key-123",
        "authorization",
        "bearer",
        "content-type",
        "alex example",
        &server.url().to_lowercase(),
    ] {
        assert!(!text.contains(secret), "cassette contains {secret:?}");
    }

    // And it replays with no server at all.
    drop(server);
    let replayed = Provider::replay(&ReplayProvider::new(dir.path()))
        .chat(&sent, &mut no_tokens())
        .unwrap();
    assert_eq!(without_timings(replayed), without_timings(response));
}

#[test]
fn a_scoped_reply_replays_only_for_its_own_scope() {
    let dir = tempfile::tempdir().unwrap();
    let mut scoped = request("same text");
    scoped.cassette_scope = Some("owner-a".into());
    record_one(&scoped, dir.path());
    let text = std::fs::read_to_string(&files_in(dir.path())[0]).unwrap();
    assert!(text.contains("owner-a"), "{text}");

    let replay = ReplayProvider::new(dir.path());
    let provider = Provider::replay(&replay);
    assert!(provider.chat(&scoped, &mut no_tokens()).is_ok());
    let mut other = scoped.clone();
    other.cassette_scope = Some("owner-b".into());
    assert!(provider.chat(&other, &mut no_tokens()).is_err());
    assert!(
        provider
            .chat(&request("same text"), &mut no_tokens())
            .is_err()
    );
    assert_eq!(replay.misses().len(), 2);
}

#[test]
fn an_unscoped_key_hashes_only_its_three_fields() {
    let key = CassetteKey {
        model: "m".into(),
        prompt_version: Some("p".into()),
        input_hash: "h".into(),
        scope: None,
    };
    let three = canonical_json(&json!({"model": "m", "prompt_version": "p", "input_hash": "h"}));
    assert_eq!(
        key.hash(),
        blake3::hash(three.as_bytes()).to_hex().to_string()
    );
    assert!(!serde_json::to_string(&key).unwrap().contains("scope"));
}

#[test]
fn a_folder_without_defaults_has_none() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(ReplayDefaults::load(dir.path()).unwrap(), None);
}

#[test]
fn a_folder_stores_its_default_date_and_owner() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(DEFAULTS_FILE_NAME),
        "as_of = \"2026-05-01\"\n[owner]\nname = \"Alex Example\"\naliases = [\"Al Example\"]\n",
    )
    .unwrap();
    let defaults = ReplayDefaults::load(dir.path()).unwrap().unwrap();
    assert_eq!(defaults.as_of, NaiveDate::from_ymd_opt(2026, 5, 1).unwrap());
    assert_eq!(defaults.owner.name, "Alex Example");
    assert_eq!(defaults.owner.aliases, vec!["Al Example".to_string()]);
}

#[test]
fn a_broken_defaults_file_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(DEFAULTS_FILE_NAME), "as_of = \"soon\"").unwrap();
    assert!(matches!(
        ReplayDefaults::load(dir.path()),
        Err(CassetteError::Defaults(_))
    ));
}

/// Small mock recordings committed next to the tests, made by `write_example_cassettes`.
fn example_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cassettes")
}

/// The requests and mock replies the example cassettes were recorded from. Synthetic
/// text only. The model is named `mock-model` so nobody takes them for real replies.
fn examples() -> Vec<(ChatRequest, ChatResponse)> {
    let mut classify = ChatRequest::new(
        "mock-model",
        vec![
            Message::system("Classify the document. Answer with JSON only."),
            Message::user(
                "P60 End of Year Certificate. Tax year to 5 April 2025. Employer: Example Ltd. Employee: Alex Example.",
            ),
        ],
    );
    classify.prompt_version = Some("example-classify-v0".into());
    classify.max_tokens = Some(400);
    classify.json_schema = Some(JsonSchema {
        name: "classification".into(),
        schema: json!({"type": "object", "properties": {"doc_type": {"type": "string"}}, "required": ["doc_type"], "additionalProperties": false}),
    });
    let mut classified = reply(
        r#"{"doc_type":"p60","confidence":0.93,"issuer":"Example Ltd","evidence":"Title 'P60 End of Year Certificate'"}"#,
    );
    classified.usage.input_tokens = 61;
    classified.usage.output_tokens = 32;

    let mut plan = ChatRequest::new(
        "mock-model",
        vec![
            Message::system("Build the UK visa pack. Use the tools."),
            Message::user("Find my latest P60."),
        ],
    );
    plan.prompt_version = Some("example-plan-v0".into());
    plan.max_tokens = Some(800);
    plan.tools = vec![ToolDef {
        name: "search_index".into(),
        description: "Find indexed documents.".into(),
        parameters: json!({"type": "object", "properties": {"doc_types": {"type": "array"}}}),
    }];
    let mut planned = reply("");
    planned.finish_reason = FinishReason::ToolCalls;
    planned.tool_calls = vec![ToolCall {
        id: "call_1".into(),
        name: "search_index".into(),
        arguments: r#"{"doc_types":["p60"]}"#.into(),
    }];

    vec![(classify, classified), (plan, planned)]
}

fn record_examples(dir: &Path) {
    for (request, response) in examples() {
        let recording = recorder(vec![MockStep::Reply(response)], dir);
        Provider::recording(&recording)
            .chat(&request, &mut no_tokens())
            .unwrap();
        assert!(recording.take_write_errors().is_empty());
    }
}

/// Rewrites the committed example cassettes; delete the old files first, then run
/// `cargo test -p doc-packer-core write_example_cassettes -- --ignored`.
#[test]
#[ignore]
fn write_example_cassettes() {
    record_examples(&example_dir());
}

#[test]
fn the_committed_example_cassettes_replay() {
    let replay = ReplayProvider::new(example_dir());
    for (request, response) in examples() {
        let replayed = Provider::replay(&replay)
            .chat(&request, &mut no_tokens())
            .unwrap();
        assert_eq!(without_timings(replayed), response);
    }
    assert!(replay.misses().is_empty());
}

/// Recording the examples again gives the same bytes: they really are mock recordings,
/// and the key hash and file format have not drifted under committed cassettes.
#[test]
fn the_committed_example_cassettes_match_a_fresh_mock_recording() {
    let dir = tempfile::tempdir().unwrap();
    record_examples(dir.path());
    for fresh in files_in(dir.path()) {
        let name = fresh.file_name().unwrap();
        let committed = std::fs::read_to_string(example_dir().join(name))
            .unwrap_or_else(|_| panic!("missing example cassette {name:?}"));
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), committed);
    }
}

/// The app's build turns on serde_json's `preserve_order`; a cassette must still be
/// written with sorted keys, or it differs byte for byte from the CLI's.
#[test]
fn a_cassette_is_written_with_its_event_keys_sorted() {
    let dir = tempfile::tempdir().unwrap();
    let file = record_one(&request("hello"), dir.path());
    let text = std::fs::read_to_string(file).unwrap();
    let first_event = &text[text.find("\"events\"").unwrap()..];
    let choices = first_event.find("\"choices\"").unwrap();
    let id = first_event.find("\"id\"").unwrap();
    let object = first_event.find("\"object\"").unwrap();
    assert!(choices < id && id < object, "keys not sorted:\n{text}");
}
