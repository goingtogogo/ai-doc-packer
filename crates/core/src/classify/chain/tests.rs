use super::*;
use crate::provider::RecordingProvider;
use crate::provider::{
    ChatRequest, ChatResponse, ContentPart, FinishReason, MockProvider, MockStep, ModelRole,
    ReplayProvider, Role, Usage,
};
use crate::telemetry::{HEURISTIC, Step, TraceRecord};
use std::sync::Arc;

const P60_TEXT: &str = "P60 End of Year Certificate\nTax year to 5 April 2025\n\
        Employee: Alex Example\nEmployer: Example Ltd";

const GOOD: &str = r#"{"doc_type": "p60", "confidence": 0.93,
        "person_name": "Alex Example", "issue_date": "2025-05-20", "expiry_date": null,
        "period_start": "2024-04-06", "period_end": "2025-04-05", "issuer": "Example Ltd",
        "evidence": "Title 'P60 End of Year Certificate'"}"#;

fn reply(content: &str, finish_reason: FinishReason) -> MockStep {
    MockStep::Reply(ChatResponse {
        content: content.into(),
        tool_calls: Vec::new(),
        usage: Usage {
            input_tokens: 300,
            output_tokens: 150,
            estimated: false,
        },
        finish_reason,
        latency_ms: 20,
        ttft_ms: Some(4),
    })
}

fn ok(content: &str) -> MockStep {
    reply(content, FinishReason::Stop)
}

fn http(status: u16) -> MockStep {
    MockStep::Http {
        status,
        message: "server text".into(),
    }
}

/// The database, configs and pricing a chain test needs.
struct Setup {
    db: IndexDb,
    primary: RoleConfig,
    secondary: RoleConfig,
    pricing: Pricing,
    retry_backoff: Duration,
}

impl Setup {
    fn new() -> Setup {
        Setup {
            db: IndexDb::open_in_memory().unwrap(),
            primary: RoleConfig::default_for(ModelRole::Classify),
            secondary: RoleConfig::default_secondary(),
            pricing: Pricing::bundled().unwrap(),
            retry_backoff: Duration::ZERO,
        }
    }

    fn run_with(
        &self,
        provider: &Provider,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<Classification, ClassifyError> {
        let classifier = Classifier {
            provider,
            primary: &self.primary,
            secondary: &self.secondary,
            pricing: &self.pricing,
            retry_backoff: self.retry_backoff,
        };
        let trace = TraceContext::new_run(Step::Classify);
        classifier.classify(&self.db, "h1", "p60-2025.pdf", P60_TEXT, &trace, on_token)
    }

    fn run(&self, provider: &MockProvider) -> Result<Classification, ClassifyError> {
        self.run_with(
            &Provider::mock(provider),
            &mut |_| ControlFlow::Continue(()),
        )
    }

    fn traces(&self) -> Vec<TraceRecord> {
        self.db.traces().unwrap().traces
    }

    /// (fallback_level, error_kind) of every stored trace, oldest first.
    fn hops(&self) -> Vec<(u8, ErrorKind)> {
        self.traces()
            .iter()
            .map(|t| (t.fallback_level, t.error_kind))
            .collect()
    }
}

fn text_of(message: &Message) -> String {
    match &message.content[..] {
        [ContentPart::Text { text }] => text.clone(),
        other => panic!("expected one text part, got {other:?}"),
    }
}

fn expected_good() -> DocumentFields {
    DocumentFields {
        doc_type: DocType::P60,
        confidence: 0.93,
        person_name: Some("Alex Example".into()),
        issue_date: NaiveDate::from_ymd_opt(2025, 5, 20),
        expiry_date: None,
        period_start: NaiveDate::from_ymd_opt(2024, 4, 6),
        period_end: NaiveDate::from_ymd_opt(2025, 4, 5),
        issuer: Some("Example Ltd".into()),
        evidence: Some("Title 'P60 End of Year Certificate'".into()),
    }
}

#[test]
fn a_type_set_by_hand_wins_over_a_new_model_answer() {
    let setup = Setup::new();
    setup.db.set_user_type("h1", DocType::Payslip).unwrap();
    let provider = MockProvider::new(vec![ok(GOOD)]);

    let result = setup.run(&provider).unwrap();

    // The model still said p60 and was asked: only the type is the user's.
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(result.fields.doc_type, DocType::Payslip);
    assert!(result.by_hand);
    assert_eq!(result.fields.issuer.as_deref(), Some("Example Ltd"));
    assert_eq!(setup.db.classification("h1").unwrap(), Some(result));
}

#[test]
fn only_dates_printed_in_the_document_can_be_answered() {
    let dates = dates_in("Signed on 20 November 2025");
    let schema = classification_schema(&dates).schema;
    let allowed = &schema["properties"]["issue_date"]["enum"];
    assert_eq!(*allowed, json!(["2025-11-20", null]));
    let message = message_with_dates("text", &dates);
    assert!(message.ends_with("Dates found in this document: 2025-11-20"));
}

#[test]
fn level_0_the_primary_answers_with_the_prompt_file_and_schema() {
    let setup = Setup::new();
    let provider = MockProvider::new(vec![ok(GOOD)]);

    let result = setup.run(&provider).unwrap();

    assert_eq!(result.fields, expected_good());
    assert_eq!(result.fallback_level, 0);
    assert_eq!(result.model, setup.primary.model);
    assert_eq!(
        result.prompt_version.as_deref(),
        Some(CLASSIFY_PROMPT_VERSION)
    );
    assert_eq!(setup.db.classification("h1").unwrap(), Some(result));

    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    let request: &ChatRequest = &requests[0];
    assert_eq!(request.model, setup.primary.model);
    assert_eq!(
        request.prompt_version.as_deref(),
        Some(CLASSIFY_PROMPT_VERSION)
    );
    let dates = dates_in(P60_TEXT);
    assert_eq!(request.json_schema, Some(classification_schema(&dates)));
    assert_eq!(request.messages[0].role, Role::System);
    assert_eq!(text_of(&request.messages[0]), CLASSIFY_PROMPT);
    // The document text is sent; the file name is not.
    assert!(text_of(&request.messages[1]).starts_with(P60_TEXT));
    assert!(!format!("{request:?}").contains("p60-2025.pdf"));

    assert_eq!(setup.hops(), [(0, ErrorKind::Ok)]);
    assert_eq!(setup.traces()[0].step, Step::Classify);
}

/// Covers the primary, the repair turn (with the bad reply as an assistant turn) and
/// the secondary with its extra fields.
#[test]
fn the_classify_bodies_are_the_ones_nebius_accepted_before_rig() {
    let provider = MockProvider::new(vec![ok(GOOD)]);
    Setup::new().run(&provider).unwrap();
    crate::provider::old_wire::assert_same_wire("classify", &provider);

    let provider = MockProvider::new(vec![
        ok("Sure! {\"doc_type\": "),
        ok("still not json"),
        ok(GOOD),
    ]);
    let result = Setup::new().run(&provider).unwrap();
    assert_eq!(result.fallback_level, 2);
    crate::provider::old_wire::assert_same_wire("classify-fallback", &provider);
}

#[test]
fn level_1_invalid_json_gets_one_repair_that_shows_the_bad_reply() {
    let setup = Setup::new();
    let provider = MockProvider::new(vec![ok("Sure! {\"doc_type\": "), ok(GOOD)]);

    let result = setup.run(&provider).unwrap();

    assert_eq!(result.fallback_level, 1);
    assert_eq!(result.model, setup.primary.model);
    let requests = provider.requests();
    let repair = &requests[1];
    assert_eq!(repair.model, setup.primary.model);
    assert_eq!(repair.messages.len(), 4);
    assert_eq!(repair.messages[2].role, Role::Assistant);
    assert_eq!(text_of(&repair.messages[2]), "Sure! {\"doc_type\": ");
    assert_eq!(text_of(&repair.messages[3]), REPAIR_INSTRUCTION);
    assert_eq!(
        setup.hops(),
        [(0, ErrorKind::InvalidJson), (1, ErrorKind::Ok)]
    );
    assert_eq!(provider.remaining(), 0);
}

#[test]
fn json_of_the_wrong_shape_is_relabelled_invalid_json_and_repaired() {
    let out_of_range = GOOD.replace("0.93", "1.5");
    let unknown_type = GOOD.replace("\"p60\"", "\"library_card\"");
    let missing_key = GOOD.replace("\"expiry_date\": null,", "");
    let extra_key = GOOD.replace(
        "\"expiry_date\": null,",
        "\"expiry_date\": null, \"notes\": \"x\",",
    );
    assert_ne!(missing_key, GOOD);
    assert_ne!(extra_key, GOOD);
    for bad in [
        r#"{"foo": 1}"#,
        out_of_range.as_str(),
        unknown_type.as_str(),
        missing_key.as_str(),
        extra_key.as_str(),
    ] {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![ok(bad), ok(GOOD)]);
        let result = setup.run(&provider).unwrap();
        assert_eq!(result.fallback_level, 1, "{bad}");
        assert_eq!(
            setup.hops(),
            [(0, ErrorKind::InvalidJson), (1, ErrorKind::Ok)],
            "{bad}"
        );
    }
}

#[test]
fn level_1_a_timeout_retries_the_same_request() {
    let setup = Setup::new();
    let provider = MockProvider::new(vec![MockStep::Timeout, ok(GOOD)]);

    let result = setup.run(&provider).unwrap();

    assert_eq!(result.fallback_level, 1);
    let requests = provider.requests();
    assert_eq!(requests[1], requests[0]);
    assert_eq!(setup.hops(), [(0, ErrorKind::Timeout), (1, ErrorKind::Ok)]);
    assert_eq!(provider.remaining(), 0);
}

#[test]
fn level_2_a_cut_off_reply_skips_the_retry_and_goes_to_the_secondary() {
    let mut setup = Setup::new();
    let extra = serde_json::json!({"chat_template_kwargs": {"enable_thinking": false}});
    setup.secondary.extra = extra.as_object().unwrap().clone();
    let provider = MockProvider::new(vec![
        reply("{\"doc_type\": \"p6", FinishReason::Length),
        ok(GOOD),
    ]);

    let result = setup.run(&provider).unwrap();

    assert_eq!(result.fallback_level, 2);
    assert_eq!(result.model, setup.secondary.model);
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].model, setup.secondary.model);
    // The secondary's own settings, extra fields included, and the original messages.
    assert_eq!(requests[1].extra, setup.secondary.extra);
    assert_eq!(requests[1].messages, requests[0].messages);
    // Traced as a budget problem, not as bad JSON.
    assert_eq!(setup.hops(), [(0, ErrorKind::Length), (2, ErrorKind::Ok)]);
    assert_eq!(provider.remaining(), 0);
}

#[test]
fn level_2_the_secondary_answers_after_the_primary_and_its_retry_fail() {
    let setup = Setup::new();
    let provider = MockProvider::new(vec![http(503), MockStep::Timeout, ok(GOOD)]);

    let result = setup.run(&provider).unwrap();

    assert_eq!(result.fallback_level, 2);
    assert_eq!(result.fields, expected_good());
    assert_eq!(
        setup.hops(),
        [
            (0, ErrorKind::Http5xx),
            (1, ErrorKind::Timeout),
            (2, ErrorKind::Ok)
        ]
    );
    assert_eq!(provider.remaining(), 0);
}

#[test]
fn level_3_the_heuristic_answers_when_every_model_fails() {
    let setup = Setup::new();
    let provider = MockProvider::new(vec![
        http(503),
        MockStep::Network {
            message: "offline".into(),
        },
        MockStep::Timeout,
    ]);

    let result = setup.run(&provider).unwrap();

    assert_eq!(result.fallback_level, 3);
    assert_eq!(result.model, HEURISTIC);
    assert_eq!(result.prompt_version, None);
    // Only doc_type, confidence and evidence at level 3 (spec §7).
    let fields = &result.fields;
    assert_eq!(fields.doc_type, DocType::P60);
    assert!(fields.confidence > 0.0 && fields.confidence <= 0.9);
    assert!(fields.evidence.is_some());
    assert_eq!(fields.person_name, None);
    assert_eq!(fields.issuer, None);
    assert_eq!(fields.issue_date, None);
    assert_eq!(fields.period_end, None);
    assert_eq!(setup.db.classification("h1").unwrap(), Some(result));

    assert_eq!(
        setup.hops(),
        [
            (0, ErrorKind::Http5xx),
            (1, ErrorKind::Network),
            (2, ErrorKind::Timeout),
            (3, ErrorKind::Ok)
        ]
    );
    let heuristic = &setup.traces()[3];
    assert_eq!(heuristic.provider, HEURISTIC);
    assert_eq!(heuristic.input_tokens, None);
    assert_eq!(heuristic.prompt_version, None);
    assert_eq!(provider.remaining(), 0);
}

#[test]
fn stop_as_the_last_model_fails_saves_no_guess() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![
        MockStep::Timeout,
        MockStep::Timeout,
        MockStep::Timeout,
    ]);
    // Stop is pressed once the secondary's call is with the server.
    let sent = mock.clone();
    let provider =
        Provider::mock(&mock).with_stop_check(Arc::new(move || sent.bodies().len() == 3));

    let result = setup.run_with(&provider, &mut |_| ControlFlow::Continue(()));

    assert!(
        matches!(result, Err(ClassifyError::Cancelled)),
        "{result:?}"
    );
    assert_eq!(mock.bodies().len(), 3);
    assert_eq!(setup.db.classification("h1").unwrap(), None);
}

#[test]
fn only_one_repair_bad_json_everywhere_ends_at_the_heuristic() {
    let setup = Setup::new();
    let provider = MockProvider::new(vec![ok("nope"), ok("still no"), ok("{}")]);

    let result = setup.run(&provider).unwrap();

    assert_eq!(result.fallback_level, 3);
    assert_eq!(provider.requests().len(), 3);
    // The secondary gets the original request, not another repair.
    assert_eq!(provider.requests()[2].messages.len(), 2);
    assert_eq!(
        setup.hops(),
        [
            (0, ErrorKind::InvalidJson),
            (1, ErrorKind::InvalidJson),
            (2, ErrorKind::InvalidJson),
            (3, ErrorKind::Ok)
        ]
    );
}

#[test]
fn a_cancel_never_retries_or_falls_back() {
    let setup = Setup::new();
    let provider = MockProvider::new(vec![ok(GOOD), ok(GOOD), ok(GOOD)]);

    let result = setup.run_with(&Provider::mock(&provider), &mut |_| ControlFlow::Break(()));

    assert!(matches!(result, Err(ClassifyError::Cancelled)));
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(provider.remaining(), 2);
    assert_eq!(setup.hops(), [(0, ErrorKind::Cancelled)]);
    assert_eq!(setup.db.classification("h1").unwrap(), None);
}

#[test]
fn stop_ends_the_pause_before_the_retry_and_sends_no_more() {
    let mut setup = Setup::new();
    setup.retry_backoff = Duration::from_secs(5);
    let mock = MockProvider::new(vec![MockStep::Timeout, ok(GOOD), ok(GOOD)]);
    // The timeout comes back at once, so Stop is first seen in the pause.
    let sent = mock.clone();
    let provider =
        Provider::mock(&mock).with_stop_check(Arc::new(move || !sent.bodies().is_empty()));
    let started = Instant::now();

    let result = setup.run_with(&provider, &mut |_| ControlFlow::Continue(()));

    assert!(matches!(result, Err(ClassifyError::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(mock.bodies().len(), 1);
    assert_eq!(
        setup.hops(),
        [(0, ErrorKind::Timeout), (1, ErrorKind::Cancelled)]
    );
    assert_eq!(setup.db.classification("h1").unwrap(), None);
}

#[test]
fn a_cancel_at_the_secondary_stops_before_the_heuristic() {
    let setup = Setup::new();
    let provider = MockProvider::new(vec![
        reply("{\"doc", FinishReason::Length),
        ok("{\"stop-here\": true}"),
    ]);

    let result = setup.run_with(&Provider::mock(&provider), &mut |piece| {
        if piece.contains("stop-here") {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });

    assert!(matches!(result, Err(ClassifyError::Cancelled)));
    assert_eq!(
        setup.hops(),
        [(0, ErrorKind::Length), (2, ErrorKind::Cancelled)]
    );
    assert_eq!(setup.db.classification("h1").unwrap(), None);
}

#[test]
fn a_replay_miss_fails_the_run_without_falling_back() {
    let setup = Setup::new();
    let empty = tempfile::TempDir::new().unwrap();
    let provider = ReplayProvider::new(empty.path());

    let result = setup.run_with(&Provider::replay(&provider), &mut |_| {
        ControlFlow::Continue(())
    });

    let err = result.unwrap_err();
    assert!(matches!(err, ClassifyError::ReplayMiss(_)));
    // The message is fixed text; the cassette detail is only in the source.
    assert_eq!(
        err.to_string(),
        "replay has no cassette for a classify call"
    );
    // One call: no retry, no secondary, no heuristic, nothing stored.
    assert_eq!(provider.misses().len(), 1);
    assert_eq!(setup.hops(), [(0, ErrorKind::ReplayMiss)]);
    assert_eq!(setup.db.classification("h1").unwrap(), None);
}

#[test]
fn a_replay_miss_at_the_repair_retry_fails_the_run() {
    // Record level 0 only: an invalid reply. The repair request at level 1 has no
    // cassette, so replay misses there.
    let cassettes = tempfile::TempDir::new().unwrap();
    let recorder = RecordingProvider::new(
        Provider::mock(&MockProvider::new(vec![ok("not json")])),
        cassettes.path(),
    );
    let _ = Setup::new().run_with(&Provider::recording(&recorder), &mut |_| {
        ControlFlow::Continue(())
    });
    assert!(recorder.take_write_errors().is_empty());

    let setup = Setup::new();
    let replay = ReplayProvider::new(cassettes.path());
    let result = setup.run_with(&Provider::replay(&replay), &mut |_| {
        ControlFlow::Continue(())
    });

    assert!(matches!(result, Err(ClassifyError::ReplayMiss(_))));
    assert_eq!(
        setup.hops(),
        [(0, ErrorKind::InvalidJson), (1, ErrorKind::ReplayMiss)]
    );
    assert_eq!(replay.misses().len(), 1);
    assert_eq!(setup.db.classification("h1").unwrap(), None);
}

#[test]
fn the_newest_prompt_file_is_the_one_built_in() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts/classify");
    let newest = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let number = name.strip_prefix('v')?.strip_suffix(".md")?;
            number.parse::<u32>().ok()
        })
        .max()
        .unwrap();
    assert_eq!(CLASSIFY_PROMPT_VERSION, format!("classify-v{newest}"));
    let text = std::fs::read_to_string(dir.join(format!("v{newest}.md"))).unwrap();
    assert_eq!(text, CLASSIFY_PROMPT);
}

#[test]
fn the_prompt_defines_the_issuer_of_a_p60_and_p45_as_the_employer() {
    assert!(CLASSIFY_PROMPT.contains("`p60`, `p45`, `payslip`: the **employer**, not HMRC"));
    // Every doc type is named in the prompt, so the model knows each one.
    for doc_type in DocType::ALL {
        assert!(
            CLASSIFY_PROMPT.contains(&format!("`{}`", doc_type.as_str())),
            "{doc_type:?}"
        );
    }
}

#[test]
fn the_schema_lists_every_doc_type_and_requires_every_field() {
    let schema = classification_schema(&[]).schema;
    let names: Vec<&str> = schema["properties"]["doc_type"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let expected: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
    assert_eq!(names, expected);
    assert_eq!(schema["additionalProperties"], json!(false));

    // The required keys are exactly the fields of the §7.3 output.
    let example = serde_json::to_value(expected_good()).unwrap();
    let mut fields: Vec<&str> = example
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    let mut required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    fields.sort();
    required.sort();
    assert_eq!(required, fields);
}

#[test]
fn a_long_document_is_cut_only_for_a_model_with_a_limit() {
    let mut setup = Setup::new();
    let sent = |setup: &Setup| {
        let mock = MockProvider::new(vec![ok(GOOD)]);
        setup.run(&mock).unwrap();
        mock.bodies()[0]["messages"][1].to_string()
    };
    assert!(sent(&setup).contains("Example Ltd"));

    setup.primary.max_text_chars = Some(30);
    let cut = sent(&setup);
    assert!(cut.contains("P60 End of Year"), "{cut}");
    assert!(!cut.contains("Example Ltd"), "{cut}");
}
