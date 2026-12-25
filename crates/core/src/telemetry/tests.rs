use super::*;
use crate::db::IndexDb;
use crate::provider::{FinishReason, Message, MockProvider, MockStep, Usage};

fn context(step: Step) -> TraceContext {
    TraceContext::new_run(step)
}

fn reply(content: &str, input: u32, output: u32) -> MockStep {
    MockStep::Reply(ChatResponse {
        content: content.into(),
        tool_calls: Vec::new(),
        usage: Usage {
            input_tokens: input,
            output_tokens: output,
            estimated: false,
        },
        finish_reason: FinishReason::Stop,
        latency_ms: 42,
        ttft_ms: Some(7),
    })
}

fn call(step: MockStep, request: &ChatRequest) -> TraceRecord {
    let provider = MockProvider::new(vec![step]);
    let pricing = Pricing::bundled().unwrap();
    let (_, record) = traced_chat(
        &Provider::mock(&provider),
        request,
        &mut |_| ControlFlow::Continue(()),
        &context(Step::Classify),
        &pricing,
    );
    record
}

fn request() -> ChatRequest {
    let mut request = ChatRequest::new(
        "deepseek-ai/DeepSeek-V4.1-Flash-1017",
        vec![Message::user("hello")],
    );
    request.prompt_version = Some("classify-v1".into());
    request
}

#[test]
fn step_names_round_trip() {
    for step in [
        Step::Extract,
        Step::Classify,
        Step::Plan,
        Step::Verify,
        Step::Agent,
    ] {
        assert_eq!(Step::from_name(step.as_str()), Some(step));
    }
    assert_eq!(Step::from_name("nope"), None);
}

#[test]
fn an_ok_call_records_usage_cost_and_timings() {
    let record = call(reply("hi", 1_000_000, 1_000_000), &request());
    assert_eq!(record.error_kind, ErrorKind::Ok);
    assert_eq!(record.status(), "ok");
    assert_eq!(record.provider, "mock");
    assert_eq!(record.model, "deepseek-ai/DeepSeek-V4.1-Flash-1017");
    assert_eq!(record.prompt_version.as_deref(), Some("classify-v1"));
    assert_eq!(record.input_tokens, Some(1_000_000));
    // Timings are measured, so only their order can be checked.
    assert!(record.ttft_ms.is_some_and(|ttft| ttft <= record.latency_ms));
    assert!(!record.usage_estimated);
    // $0.30 in + $1.20 out per 1M tokens.
    let cost = record.cost_usd.unwrap();
    assert!((cost - 1.50).abs() < 1e-9, "{cost}");
    assert_eq!(record.app_version, crate::version());
    assert_eq!(record.os, std::env::consts::OS);
}

#[test]
fn an_http_error_keeps_the_status_and_no_tokens() {
    let step = MockStep::Http {
        status: 503,
        message: "busy".into(),
    };
    let record = call(step, &request());
    assert_eq!(record.error_kind, ErrorKind::Http5xx);
    assert_eq!(record.status(), "error");
    assert_eq!(record.http_status, Some(503));
    assert_eq!(record.input_tokens, None);
    assert_eq!(record.cost_usd, None);
}

#[test]
fn a_timeout_has_no_http_status() {
    let record = call(MockStep::Timeout, &request());
    assert_eq!(record.error_kind, ErrorKind::Timeout);
    assert_eq!(record.http_status, None);
}

#[test]
fn a_cut_off_reply_is_length() {
    let MockStep::Reply(mut response) = reply("{\"doc", 10, 10) else {
        unreachable!()
    };
    response.finish_reason = FinishReason::Length;
    let record = call(MockStep::Reply(response), &request());
    assert_eq!(record.error_kind, ErrorKind::Length);
}

#[test]
fn a_stopped_call_is_cancelled_with_estimated_usage() {
    let provider = MockProvider::new(vec![reply("one two three", 100, 30)]);
    let pricing = Pricing::bundled().unwrap();
    let (outcome, record) = traced_chat(
        &Provider::mock(&provider),
        &request(),
        &mut |_| ControlFlow::Break(()),
        &context(Step::Plan),
        &pricing,
    );
    assert!(matches!(outcome, Err(ProviderError::Cancelled { .. })));
    assert_eq!(record.error_kind, ErrorKind::Cancelled);
    assert_eq!(record.status(), "cancelled");
    assert_eq!(record.step, Step::Plan);
    assert!(record.input_tokens.is_some());
    assert!(record.cost_usd.is_some());
    assert!(record.usage_estimated);
}

#[test]
fn ids_are_made_by_core_and_calls_nest_under_their_step() {
    let run = context(Step::Classify);
    let next = run.next_step(Step::Plan);
    assert_eq!(next.request_id(), run.request_id());
    assert_ne!(next.step_id(), run.step_id());
    assert_ne!(context(Step::Classify).request_id(), run.request_id());
    // UUID v4 text: 36 characters, nothing a caller chose.
    assert_eq!(run.request_id().len(), 36);

    let provider = MockProvider::new(vec![reply("a", 1, 1), reply("b", 1, 1)]);
    let pricing = Pricing::bundled().unwrap();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let (_, record) = traced_chat(
            &Provider::mock(&provider),
            &request(),
            &mut |_| ControlFlow::Continue(()),
            &next,
            &pricing,
        );
        assert_eq!(record.request_id, run.request_id());
        assert_eq!(record.parent_id.as_deref(), Some(next.step_id()));
        assert_eq!(record.step, Step::Plan);
        ids.push(record.call_id);
    }
    assert_ne!(ids[0], ids[1]);
}

#[test]
#[should_panic(expected = "fallback_level must be 0-3")]
fn a_fallback_level_over_3_is_a_caller_bug() {
    let _ = context(Step::Classify).with_fallback_level(9);
}

#[test]
fn an_unpriced_model_has_tokens_but_no_cost() {
    let mut request = request();
    request.model = "someone/unpriced".into();
    let record = call(reply("hi", 10, 10), &request);
    assert_eq!(record.input_tokens, Some(10));
    assert_eq!(record.cost_usd, None);
}

#[test]
fn images_in_the_request_are_counted() {
    let mut request = request();
    request
        .messages
        .push(Message::user_with_image("read this", "image/jpeg", "AAAA"));
    request
        .messages
        .push(Message::user_with_image("and this", "image/png", "BBBB"));
    assert_eq!(count_images(&request), 2);
}

#[test]
fn records_round_trip_through_sqlite() {
    let db = IndexDb::open_in_memory().unwrap();
    // A stopped call: estimated usage, so a true usage_estimated is stored too.
    let provider = MockProvider::new(vec![reply("one two three", 100, 30)]);
    let pricing = Pricing::bundled().unwrap();
    let (_, stopped) = traced_chat(
        &Provider::mock(&provider),
        &request(),
        &mut |_| ControlFlow::Break(()),
        &context(Step::Plan),
        &pricing,
    );
    assert!(stopped.usage_estimated);
    db.insert_trace(&stopped).unwrap();

    let failed = call(
        MockStep::Http {
            status: 400,
            message: "bad".into(),
        },
        &request(),
    );
    db.insert_trace(&failed).unwrap();

    let stored = db.traces().unwrap();
    assert_eq!(stored.skipped, 0);
    assert_eq!(stored.traces, [stopped, failed]);
}

#[test]
fn the_same_call_id_cannot_be_stored_twice() {
    let db = IndexDb::open_in_memory().unwrap();
    let record = call(reply("hi", 1, 1), &request());
    db.insert_trace(&record).unwrap();
    assert!(db.insert_trace(&record).is_err());
}

#[test]
fn every_error_kind_can_be_stored_including_replay_miss() {
    let db = IndexDb::open_in_memory().unwrap();
    let mut record = call(reply("hi", 1, 1), &request());
    let mut kinds_stored = 0;
    for kind in [
        ErrorKind::Ok,
        ErrorKind::Timeout,
        ErrorKind::InvalidJson,
        ErrorKind::Length,
        ErrorKind::Http4xx,
        ErrorKind::Http5xx,
        ErrorKind::Network,
        ErrorKind::Cancelled,
        ErrorKind::ReplayMiss,
    ] {
        record.error_kind = kind;
        record.call_id = new_id();
        db.insert_trace(&record).unwrap();
        kinds_stored += 1;
    }
    let kinds: Vec<ErrorKind> = db
        .traces()
        .unwrap()
        .traces
        .into_iter()
        .map(|trace| trace.error_kind)
        .collect();
    assert_eq!(kinds.len(), kinds_stored);
    assert_eq!(kinds[8], ErrorKind::ReplayMiss);
}

#[test]
fn the_heuristic_hop_gets_its_own_trace_row_at_level_3() {
    let run = context(Step::Classify);
    let record = run.clone().with_fallback_level(3).heuristic_record(2);
    assert!(is_uuid(record.call_id()));
    assert_eq!(record.request_id(), run.request_id());
    assert_eq!(record.parent_id(), Some(run.step_id()));
    assert_eq!(record.fallback_level, 3);
    assert_eq!(record.provider, HEURISTIC);
    assert_eq!(record.model, HEURISTIC);
    assert_eq!(record.error_kind, ErrorKind::Ok);
    assert_eq!((record.input_tokens, record.cost_usd), (None, None));
    assert_eq!(record.latency_ms, 2);
    let db = IndexDb::open_in_memory().unwrap();
    db.insert_trace(&record).unwrap();
    assert_eq!(db.traces().unwrap().traces, [record]);
}

#[test]
fn only_the_hyphenated_uuid_form_counts_as_an_id() {
    let id = new_id();
    assert!(is_uuid(&id));
    assert!(!is_uuid(&id.replace('-', "")));
    assert!(!is_uuid(&format!("{{{id}}}")));
    assert!(!is_uuid(&format!("urn:uuid:{id}")));
    assert!(!is_uuid("/Users/alex/Documents/p60.pdf"));
}

#[test]
fn insert_trace_refuses_an_id_that_is_not_a_uuid_and_never_quotes_it() {
    let db = IndexDb::open_in_memory().unwrap();
    let good = call(reply("hi", 1, 1), &request());
    let path = "/Users/alex/Documents/p60.pdf".to_string();

    let mut bad_call = good.clone();
    bad_call.call_id = path.clone();
    let mut bad_run = good.clone();
    bad_run.request_id = path.clone();
    let mut bad_parent = good.clone();
    bad_parent.parent_id = Some(path.clone());
    for (record, field) in [
        (bad_call, "call_id"),
        (bad_run, "request_id"),
        (bad_parent, "parent_id"),
    ] {
        let err = db.insert_trace(&record).unwrap_err();
        assert_eq!(err.to_string(), format!("trace {field} is not a UUID"));
        assert!(!err.to_string().contains("p60"));
    }
    assert!(db.traces().unwrap().traces.is_empty());

    // No parent is fine.
    let mut no_parent = good;
    no_parent.parent_id = None;
    db.insert_trace(&no_parent).unwrap();
}

#[test]
fn a_replay_miss_is_traced_as_replay_miss() {
    // Built directly: the mock has no replay step, and the real replay provider is
    // tested in cassette.rs.
    let outcome = Err(ProviderError::ReplayMiss {
        cassette: "abc".into(),
        reason: "no cassette".into(),
    });
    let pricing = Pricing::bundled().unwrap();
    let record = build_record(
        new_id(),
        "replay",
        &request(),
        &outcome,
        &context(Step::Classify),
        &pricing,
        3,
    );
    assert_eq!(record.error_kind, ErrorKind::ReplayMiss);
    assert_eq!(record.status(), "error");
    assert_eq!(record.latency_ms, 3);
}
