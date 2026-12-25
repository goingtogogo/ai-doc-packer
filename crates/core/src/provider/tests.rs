use super::*;

fn reply(content: &str, finish_reason: FinishReason) -> Result<ChatResponse, ProviderError> {
    Ok(ChatResponse {
        content: content.to_string(),
        tool_calls: Vec::new(),
        usage: Usage::default(),
        finish_reason,
        latency_ms: 0,
        ttft_ms: None,
    })
}

#[test]
fn error_kind_serializes_to_the_trace_names_in_spec_section_9() {
    let all = [
        (ErrorKind::Ok, "ok"),
        (ErrorKind::Timeout, "timeout"),
        (ErrorKind::InvalidJson, "invalid_json"),
        (ErrorKind::Length, "length"),
        (ErrorKind::Http4xx, "http_4xx"),
        (ErrorKind::Http5xx, "http_5xx"),
        (ErrorKind::Network, "network"),
        (ErrorKind::Cancelled, "cancelled"),
        (ErrorKind::ReplayMiss, "replay_miss"),
    ];
    for (kind, name) in all {
        assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{name}\""));
        assert_eq!(kind.as_str(), name);
        assert_eq!(kind.to_string(), name);
        let back: ErrorKind = serde_json::from_str(&format!("\"{name}\"")).unwrap();
        assert_eq!(back, kind);
        assert_eq!(ErrorKind::from_name(name), Some(kind));
    }
    assert_eq!(ErrorKind::from_name("no_such_kind"), None);
}

#[test]
fn error_kind_labels_failed_calls() {
    assert_eq!(
        error_kind(&Err(ProviderError::Timeout), true),
        ErrorKind::Timeout
    );
    let http = |status| {
        Err(ProviderError::Http {
            status,
            message: "x".into(),
        })
    };
    assert_eq!(error_kind(&http(400), true), ErrorKind::Http4xx);
    assert_eq!(error_kind(&http(429), false), ErrorKind::Http4xx);
    assert_eq!(error_kind(&http(500), true), ErrorKind::Http5xx);
    assert_eq!(error_kind(&http(503), false), ErrorKind::Http5xx);
    let offline = Err(ProviderError::Network("connection refused".into()));
    assert_eq!(error_kind(&offline, true), ErrorKind::Network);
    let stopped = Err(ProviderError::Cancelled {
        usage: Usage::default(),
        latency_ms: 0,
    });
    assert_eq!(error_kind(&stopped, true), ErrorKind::Cancelled);
    let miss = Err(ProviderError::ReplayMiss {
        cassette: "abc".into(),
        reason: "no cassette".into(),
    });
    assert_eq!(error_kind(&miss, true), ErrorKind::ReplayMiss);
}

#[test]
fn only_a_4xx_has_a_refusal_text() {
    let http = |status| ProviderError::Http {
        status,
        message: "server text".into(),
    };
    let text = |status| http(status).refusal_text("example/model");
    assert_eq!(
        text(404).unwrap(),
        "The model example/model isn't available at the provider. Pick another in Settings."
    );
    assert_eq!(
        text(400).unwrap(),
        "The provider refused the request (400)."
    );
    assert_eq!(text(302), None);
    assert_eq!(text(500), None);
    assert_eq!(ProviderError::Timeout.refusal_text("example/model"), None);
}

#[test]
fn error_kind_labels_replies() {
    assert_eq!(
        error_kind(&reply(r#"{"a":1}"#, FinishReason::Stop), true),
        ErrorKind::Ok
    );
    assert_eq!(
        error_kind(&reply("not json", FinishReason::Stop), true),
        ErrorKind::InvalidJson
    );
    // Plain text is fine when no JSON was asked for.
    assert_eq!(
        error_kind(&reply("not json", FinishReason::Stop), false),
        ErrorKind::Ok
    );
}

#[test]
fn json_that_does_not_fit_the_schema_is_still_ok_here() {
    // Documented limit: callers label this invalid_json after their own parse fails.
    assert_eq!(
        error_kind(&reply(r#"{"foo": 1}"#, FinishReason::Stop), true),
        ErrorKind::Ok
    );
}

#[test]
fn finish_reason_round_trips_as_a_plain_string() {
    let other: FinishReason = serde_json::from_str("\"content_filter\"").unwrap();
    assert_eq!(other, FinishReason::Other("content_filter".into()));
    assert_eq!(serde_json::to_string(&other).unwrap(), "\"content_filter\"");
    // Known names still map to their own variants, not to `Other`.
    let length: FinishReason = serde_json::from_str("\"length\"").unwrap();
    assert_eq!(length, FinishReason::Length);
    assert_eq!(serde_json::to_string(&length).unwrap(), "\"length\"");
}

#[test]
fn cut_off_reply_is_length_not_invalid_json() {
    let cut = reply(r#"{"doc_type": "p6"#, FinishReason::Length);
    assert_eq!(error_kind(&cut, true), ErrorKind::Length);
}

#[test]
fn tool_result_message_carries_the_call_id() {
    let msg = Message::tool_result("call_1", "[]");
    assert_eq!(msg.role, Role::Tool);
    assert_eq!(msg.tool_call_id.as_deref(), Some("call_1"));
}

#[test]
fn assistant_turn_with_only_tool_calls_has_no_text_part() {
    let call = ToolCall {
        id: "call_1".into(),
        name: "search_index".into(),
        arguments: "{}".into(),
    };
    let msg = Message::assistant("", vec![call]);
    assert!(msg.content.is_empty());
    assert_eq!(msg.tool_calls.len(), 1);
}

fn same_json(a: &str, b: &str) -> bool {
    serde_json::from_str::<Value>(a).unwrap() == serde_json::from_str::<Value>(b).unwrap()
}

#[test]
fn doc_type_arguments_are_normalised_ignoring_case() {
    let fixed = normalise_tool_arguments(
        r#"{"doc_types": ["P60", "Bank Statement", "council-tax-bill"], "text": "P60"}"#,
    );
    // Only doc type values change: other strings that happen to name a type stay.
    assert!(same_json(
        &fixed,
        r#"{"doc_types": ["p60", "bank_statement", "council_tax_bill"], "text": "P60"}"#,
    ));
}

#[test]
fn doc_types_inside_nested_items_are_normalised() {
    let fixed = normalise_tool_arguments(
        r#"{"items": [{"doc_type": " PASSPORT ", "id": 1}, {"doc_type": "Payslip"}]}"#,
    );
    assert!(same_json(
        &fixed,
        r#"{"items": [{"doc_type": "passport", "id": 1}, {"doc_type": "payslip"}]}"#,
    ));
}

#[test]
fn arguments_that_need_no_change_are_returned_as_written() {
    // Key order and spacing kept: re-serialising would sort the keys.
    let clean = r#"{"text": "x",  "doc_type": "p60"}"#;
    assert_eq!(normalise_tool_arguments(clean), clean);
    let unknown = r#"{"doc_type": "Mortgage Offer"}"#;
    assert_eq!(normalise_tool_arguments(unknown), unknown);
    let broken = r#"{"doc_type": "P60""#;
    assert_eq!(normalise_tool_arguments(broken), broken);
}

#[test]
fn usage_from_older_json_is_not_estimated() {
    let usage: Usage = serde_json::from_str(r#"{"input_tokens": 1, "output_tokens": 2}"#).unwrap();
    assert!(!usage.estimated);
}

#[test]
fn user_with_image_has_text_then_image() {
    let msg = Message::user_with_image("Transcribe this.", "image/jpeg", "AAAA");
    assert_eq!(msg.content.len(), 2);
    assert!(matches!(msg.content[0], ContentPart::Text { .. }));
    assert!(matches!(msg.content[1], ContentPart::Image { .. }));
}
