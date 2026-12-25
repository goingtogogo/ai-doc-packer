use super::errors::MAX_ERROR_MESSAGE_CHARS;
use super::*;
use crate::provider::{ErrorKind, JsonSchema, Message, MockStep, ToolDef, error_kind};
use mockito::{Matcher, Mock, Server, ServerGuard};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

const PATH: &str = "/v1/chat/completions";

fn key() -> ApiKey {
    ApiKey::new("test-key-not-real").unwrap()
}

fn provider(server: &ServerGuard) -> Provider {
    Provider::live(&format!("{}/v1", server.url()), &key())
}

fn request() -> ChatRequest {
    let mut request = ChatRequest::new("m", vec![Message::user("hi")]);
    request.timeout_secs = Some(5);
    request
}

fn chunk(delta: Value, finish_reason: Option<&str>) -> Value {
    json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "m",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    })
}

fn usage_chunk() -> Value {
    json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "m",
        "choices": [],
        "usage": {"prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15},
    })
}

fn sse(events: &[Value]) -> String {
    let mut body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    body
}

fn completion(content: &str, finish_reason: &str) -> String {
    sse(&[
        chunk(json!({"role": "assistant", "content": content}), None),
        chunk(json!({}), Some(finish_reason)),
        usage_chunk(),
    ])
}

fn stream_mock(server: &mut ServerGuard, body: &str) -> Mock {
    server
        .mock("POST", PATH)
        .with_header("content-type", "text/event-stream")
        .with_body(body)
        .create()
}

fn chat(provider: &Provider, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
    provider.chat(request, &mut |_| ControlFlow::Continue(()))
}

fn chat_with_stream(request: &ChatRequest, body: &str) -> Result<ChatResponse, ProviderError> {
    let mut server = Server::new();
    stream_mock(&mut server, body);
    chat(&provider(&server), request)
}

fn error_reply(status: usize, body: &str) -> Result<ChatResponse, ProviderError> {
    let mut server = Server::new();
    server
        .mock("POST", PATH)
        .with_status(status)
        .with_header("content-type", "application/json")
        .with_body(body)
        .create();
    chat(&provider(&server), &request())
}

#[test]
fn a_reply_streams_text_then_carries_usage_and_finish_reason() {
    let mut server = Server::new();
    let body = sse(&[
        chunk(json!({"role": "assistant", "content": "Hel"}), None),
        chunk(json!({"content": "lo"}), None),
        chunk(json!({}), Some("stop")),
        usage_chunk(),
    ]);
    let mock = stream_mock(&mut server, &body);
    let mut pieces = Vec::new();
    let reply = provider(&server)
        .chat(&request(), &mut |piece| {
            pieces.push(piece.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();
    mock.assert();
    assert_eq!(pieces.concat(), "Hello");
    assert_eq!(reply.content, "Hello");
    assert_eq!(reply.finish_reason, FinishReason::Stop);
    assert_eq!(
        reply.usage,
        Usage {
            input_tokens: 12,
            output_tokens: 3,
            estimated: false
        }
    );
    assert!(reply.ttft_ms.is_some_and(|ttft| ttft <= reply.latency_ms));
}

#[test]
fn the_request_carries_model_budget_schema_and_extra_fields() {
    let mut server = Server::new();
    let mock = server
        .mock("POST", PATH)
        .match_header("authorization", "Bearer test-key-not-real")
        .match_body(Matcher::PartialJson(json!({
            "model": "deepseek-ai/DeepSeek-V4.1-Flash-1017",
            "max_tokens": 4000,
            "stream": true,
            "stream_options": {"include_usage": true},
            "chat_template_kwargs": {"enable_thinking": false},
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": "classification", "strict": true},
            },
        })))
        .with_header("content-type", "text/event-stream")
        .with_body(completion("{}", "stop"))
        .create();
    let mut request = ChatRequest::new(
        "deepseek-ai/DeepSeek-V4.1-Flash-1017",
        vec![Message::system("rules"), Message::user("text")],
    );
    request.max_tokens = Some(4000);
    request.extra.insert(
        "chat_template_kwargs".into(),
        json!({"enable_thinking": false}),
    );
    request.json_schema = Some(JsonSchema {
        name: "classification".into(),
        schema: json!({"type": "object", "properties": {"doc_type": {"type": "string"}},
                           "required": ["doc_type"], "additionalProperties": false}),
    });
    let reply = chat(&provider(&server), &request);
    assert!(reply.is_ok(), "{reply:?}");
    mock.assert();
}

#[test]
fn the_prompt_version_and_cassette_scope_are_never_sent() {
    let mut server = Server::new();
    let mock = server
        .mock("POST", PATH)
        .match_body(Matcher::Regex("secret-version|secret-scope".into()))
        .expect(0)
        .create();
    stream_mock(&mut server, &completion("ok", "stop"));
    let mut request = request();
    request.prompt_version = Some("secret-version".into());
    request.cassette_scope = Some("secret-scope".into());
    assert!(chat(&provider(&server), &request).is_ok());
    mock.assert();
}

#[test]
fn tools_are_sent_as_functions_and_images_as_data_urls() {
    let mut server = Server::new();
    let mock = server
        .mock("POST", PATH)
        .match_body(Matcher::AllOf(vec![
            Matcher::PartialJson(json!({"tools": [{"type": "function", "function": {
                    "name": "search_index", "description": "Find documents."}}]})),
            Matcher::Regex(r#""url":"data:image/jpeg;base64,AAAA""#.into()),
        ]))
        .with_header("content-type", "text/event-stream")
        .with_body(completion("ok", "stop"))
        .create();
    let mut request = ChatRequest::new(
        "m",
        vec![Message::user_with_image(
            "Transcribe.",
            "image/jpeg",
            "AAAA",
        )],
    );
    request.tools = vec![ToolDef {
        name: "search_index".into(),
        description: "Find documents.".into(),
        parameters: json!({"type": "object", "properties": {}}),
    }];
    let reply = chat(&provider(&server), &request);
    assert!(reply.is_ok(), "{reply:?}");
    mock.assert();
}

#[test]
fn parallel_tool_calls_are_put_together_from_pieces() {
    let call = |index: u32, id: Option<&str>, name: Option<&str>, args: &str| {
        let mut function = json!({"arguments": args});
        if let Some(name) = name {
            function["name"] = json!(name);
        }
        let mut piece = json!({"index": index, "function": function});
        if let Some(id) = id {
            piece["id"] = json!(id);
            piece["type"] = json!("function");
        }
        chunk(json!({"tool_calls": [piece]}), None)
    };
    let body = sse(&[
        call(0, Some("call_a"), Some("search_index"), "{\"doc_types\":"),
        call(1, Some("call_b"), Some("search_index"), "{\"doc_types\":"),
        call(0, None, None, "[\"P60\"]}"),
        call(1, None, None, "[\"payslip\"]}"),
        chunk(json!({}), Some("tool_calls")),
        usage_chunk(),
    ]);
    let reply = chat_with_stream(&request(), &body).unwrap();
    assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
    assert_eq!(
        reply.tool_calls,
        vec![
            ToolCall {
                id: "call_a".into(),
                name: "search_index".into(),
                // Normalised: `P60` becomes the `p60` the rules match.
                arguments: r#"{"doc_types":["p60"]}"#.into(),
            },
            ToolCall {
                id: "call_b".into(),
                name: "search_index".into(),
                arguments: r#"{"doc_types":["payslip"]}"#.into(),
            },
        ]
    );
}

#[test]
fn every_tool_call_is_answered_in_the_next_request() {
    let mut server = Server::new();
    let mock = server
        .mock("POST", PATH)
        .match_body(Matcher::PartialJson(json!({"messages": [
            {"role": "user"},
            {"role": "assistant", "tool_calls": [{"id": "call_a"}, {"id": "call_b"}]},
            {"role": "tool", "tool_call_id": "call_a"},
            {"role": "tool", "tool_call_id": "call_b"},
        ]})))
        .with_header("content-type", "text/event-stream")
        .with_body(completion("done", "stop"))
        .create();
    let calls = vec![
        ToolCall {
            id: "call_a".into(),
            name: "search_index".into(),
            arguments: "{}".into(),
        },
        ToolCall {
            id: "call_b".into(),
            name: "check_rules".into(),
            arguments: "{}".into(),
        },
    ];
    let mut request = ChatRequest::new(
        "m",
        vec![
            Message::user("hi"),
            Message::assistant("", calls),
            Message::tool_result("call_a", "[]"),
            Message::tool_result("call_b", "{}"),
        ],
    );
    // rig writes tool history as plain text when a request offers no tools.
    request.tools = ["search_index", "check_rules"]
        .iter()
        .map(|name| ToolDef {
            name: name.to_string(),
            description: "A tool.".into(),
            parameters: json!({"type": "object", "properties": {}}),
        })
        .collect();
    let reply = chat(&provider(&server), &request);
    assert!(reply.is_ok(), "{reply:?}");
    mock.assert();
}

#[test]
fn a_tool_call_without_an_answer_is_refused_before_sending() {
    let mut server = Server::new();
    let mock = server.mock("POST", PATH).expect(0).create();
    let call = ToolCall {
        id: "call_a".into(),
        name: "search_index".into(),
        arguments: "{}".into(),
    };
    let request = ChatRequest::new(
        "m",
        vec![Message::user("hi"), Message::assistant("", vec![call])],
    );
    let outcome = chat(&provider(&server), &request);
    assert!(matches!(
        outcome,
        Err(ProviderError::Http { status: 400, .. })
    ));
    mock.assert();
}

#[test]
fn a_reply_without_usage_gets_an_estimate() {
    let body = sse(&[
        chunk(json!({"role": "assistant", "content": "12345678"}), None),
        chunk(json!({}), Some("stop")),
    ]);
    let reply = chat_with_stream(&request(), &body).unwrap();
    assert_eq!(
        reply.usage,
        Usage {
            input_tokens: 1,
            output_tokens: 2,
            estimated: true
        }
    );
}

#[test]
fn a_trailing_slash_on_the_base_url_is_ignored() {
    let mut server = Server::new();
    let mock = stream_mock(&mut server, &completion("ok", "stop"));
    let provider = Provider::live(&format!("{}/v1/", server.url()), &key());
    assert!(chat(&provider, &request()).is_ok());
    mock.assert();
}

#[test]
fn a_cut_off_reply_is_labelled_length_and_odd_reasons_are_kept() {
    let cut = chat_with_stream(&request(), &completion("{\"doc_ty", "length"));
    assert_eq!(error_kind(&cut, true), ErrorKind::Length);
    let odd = chat_with_stream(&request(), &completion("x", "abort")).unwrap();
    assert_eq!(odd.finish_reason, FinishReason::Other("abort".into()));
}

#[test]
fn a_stream_that_ends_before_finishing_is_network() {
    let body = format!(
        "data: {}\n\n",
        chunk(json!({"role": "assistant", "content": "SECRET"}), None)
    );
    let outcome = chat_with_stream(&request(), &body);
    assert!(
        matches!(outcome, Err(ProviderError::Network(_))),
        "{outcome:?}"
    );
}

#[test]
fn an_event_that_is_not_json_is_network_without_its_text() {
    let outcome = chat_with_stream(&request(), "data: SECRET not json\n\ndata: [DONE]\n\n");
    let Err(ProviderError::Network(message)) = outcome else {
        panic!("expected Network, got {outcome:?}");
    };
    assert!(!message.contains("SECRET"), "{message}");
}

#[test]
fn http_errors_keep_their_status_and_a_short_message() {
    let not_found = error_reply(404, r#"{"error": {"message": "no such model"}}"#);
    assert_eq!(
        not_found,
        Err(ProviderError::Http {
            status: 404,
            message: "no such model".into()
        })
    );
    assert_eq!(error_kind(&not_found, true), ErrorKind::Http4xx);
    let busy = error_reply(503, &"x".repeat(1000));
    let Err(ProviderError::Http { status, message }) = &busy else {
        panic!("expected Http, got {busy:?}");
    };
    assert_eq!(*status, 503);
    assert!(message.chars().count() <= MAX_ERROR_MESSAGE_CHARS + 1);
    assert_eq!(error_kind(&busy, true), ErrorKind::Http5xx);
}

#[test]
fn error_bodies_that_echo_the_request_are_not_shown() {
    let validation = error_reply(
        422,
        r#"{"detail": [{"msg": "field required", "input": "SECRET"}]}"#,
    );
    assert_eq!(
        validation,
        Err(ProviderError::Http {
            status: 422,
            message: "field required".into()
        })
    );
    let unknown = error_reply(400, r#"{"echo": "SECRET"}"#);
    assert_eq!(
        unknown,
        Err(ProviderError::Http {
            status: 400,
            message: "no error message".into()
        })
    );
}

#[test]
fn a_rate_limit_is_not_retried() {
    let mut server = Server::new();
    let mock = server
        .mock("POST", PATH)
        .with_status(429)
        .with_body(r#"{"error": {"message": "slow down"}}"#)
        .expect(1)
        .create();
    let outcome = chat(&provider(&server), &request());
    assert!(matches!(
        outcome,
        Err(ProviderError::Http { status: 429, .. })
    ));
    mock.assert();
}

#[test]
fn a_closed_port_is_network() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let provider = Provider::live(&format!("http://127.0.0.1:{port}/v1"), &key());
    let outcome = chat(&provider, &request());
    assert_eq!(
        error_kind(&outcome, false),
        ErrorKind::Network,
        "{outcome:?}"
    );
}

#[test]
fn a_server_that_never_answers_times_out() {
    // The OS accepts the connection into the backlog, but nobody ever replies.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let provider = Provider::live(&format!("http://127.0.0.1:{port}/v1"), &key());
    let mut request = request();
    request.timeout_secs = Some(1);
    let started = Instant::now();
    assert_eq!(chat(&provider, &request), Err(ProviderError::Timeout));
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// A one-request server that sends `first_event` then goes quiet, like a model thinking.
/// The receiver hears when the client closes the connection.
fn stalling_server(first_event: String) -> (String, mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (closed, closed_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        read_request(&mut socket);
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                        transfer-encoding: chunked\r\n\r\n";
        let event = format!("data: {first_event}\n\n");
        let chunked = format!("{:x}\r\n{event}\r\n", event.len());
        socket.write_all(head.as_bytes()).unwrap();
        socket.write_all(chunked.as_bytes()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // Read returns 0 once the client has closed its end.
        let mut buf = [0u8; 1024];
        if let Ok(0) = socket.read(&mut buf) {
            let _ = closed.send(());
        }
    });
    (base_url, closed_rx)
}

/// Reads one HTTP request (head and body) off `socket`.
fn read_request(socket: &mut std::net::TcpStream) {
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = socket.read(&mut buf).unwrap();
        seen.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&seen).to_string();
        if let Some(head_end) = text.find("\r\n\r\n") {
            let length: usize = text[..head_end]
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .unwrap_or(0);
            if seen.len() >= head_end + 4 + length {
                return;
            }
        }
    }
}

#[test]
fn stopping_closes_the_connection_and_estimates_usage() {
    let (base_url, closed) =
        stalling_server(chunk(json!({"role": "assistant", "content": "hello"}), None).to_string());
    let provider = Provider::live(&base_url, &key());
    let mut tokens = 0;
    let outcome = provider.chat(&request(), &mut |_| {
        tokens += 1;
        ControlFlow::Break(())
    });
    assert_eq!(tokens, 1);
    let Err(ProviderError::Cancelled { usage, .. }) = outcome else {
        panic!("expected Cancelled, got {outcome:?}");
    };
    // The server sent no usage before the stop: "hi" and "hello", guessed.
    assert_eq!(
        usage,
        Usage {
            input_tokens: 1,
            output_tokens: 2,
            estimated: true
        }
    );
    // The server must not keep generating billed tokens for a reply nobody reads.
    assert!(
        closed.recv_timeout(Duration::from_secs(2)).is_ok(),
        "the connection was left open after the stop"
    );
}

#[test]
fn a_stream_that_stalls_times_out_and_closes_the_connection() {
    let (base_url, closed) =
        stalling_server(chunk(json!({"role": "assistant", "content": "hel"}), None).to_string());
    let provider = Provider::live(&base_url, &key());
    let mut request = request();
    request.timeout_secs = Some(1);
    assert_eq!(chat(&provider, &request), Err(ProviderError::Timeout));
    assert!(
        closed.recv_timeout(Duration::from_secs(2)).is_ok(),
        "the connection was left open after the timeout"
    );
}

#[test]
fn a_call_that_ended_does_not_wait_for_a_slow_name_lookup() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let started = Instant::now();
    run_to_end(runtime, async {
        // tokio looks names up on its blocking pool, as here.
        let (begun, has_begun) = mpsc::channel();
        tokio::task::spawn_blocking(move || {
            begun.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(3));
        });
        has_begun.recv().unwrap();
    });
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_reply_with_pauses_longer_than_the_stop_poll_arrives_whole() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        read_request(&mut socket);
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                    connection: close\r\n\r\n";
        let first = chunk(json!({"role": "assistant", "content": "slow "}), None);
        for part in [
            head.to_string(),
            format!("data: {first}\n\n"),
            completion("reply", "stop"),
        ] {
            std::thread::sleep(STOP_POLL * 5 / 2);
            socket.write_all(part.as_bytes()).unwrap();
        }
    });
    let provider = Provider::live(&base_url, &key()).with_stop_check(Arc::new(|| false));

    let reply = chat(&provider, &request()).unwrap();

    server.join().unwrap();
    assert_eq!(reply.content, "slow reply");
    assert_eq!(reply.finish_reason, FinishReason::Stop);
}

#[test]
fn debug_output_never_shows_the_key() {
    let provider = Provider::live("http://localhost/v1", &key());
    assert!(!format!("{provider:?}").contains("test-key-not-real"));
}

#[test]
fn the_error_probe_hears_the_status_and_the_servers_own_text() {
    let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
    let probe = {
        let heard = heard.clone();
        Provider::live("http://unused", &key()).with_error_probe(Arc::new(move |detail| {
            heard.lock().unwrap().push(detail.to_string());
        }))
    };
    let body = r#"{"error": {"message": "Unknown field: title"}}"#;
    for (status, content_type, reply) in [
        (400, "application/json", body.to_string()),
        (200, "text/event-stream", format!("data: {body}\n\n")),
    ] {
        let mut server = Server::new();
        server
            .mock("POST", PATH)
            .with_status(status)
            .with_header("content-type", content_type)
            .with_body(reply)
            .create();
        let mut provider = probe.clone();
        provider.base_url = format!("{}/v1", server.url());
        assert!(chat(&provider, &request()).is_err());
    }
    let heard = heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 2, "{heard:?}");
    assert!(heard[0].starts_with("HTTP 400"), "{heard:?}");
    assert!(
        heard[1].starts_with("error inside the stream: "),
        "{heard:?}"
    );
    assert!(heard.iter().all(|h| h.contains("Unknown field: title")));
}

#[test]
fn the_error_probe_never_hears_the_key_even_where_the_text_is_cut() {
    // In the second body the 4000-character cut falls inside the key.
    for before in ["bad key ".to_string(), "x".repeat(3975)] {
        let heard = Arc::new(std::sync::Mutex::new(String::new()));
        let mut server = Server::new();
        server
            .mock("POST", PATH)
            .with_status(400)
            .with_body(format!("{before}test-key-not-real, try again"))
            .create();
        let probe = {
            let heard = heard.clone();
            provider(&server).with_error_probe(Arc::new(move |detail| {
                *heard.lock().unwrap() = detail.to_string();
            }))
        };
        assert!(chat(&probe, &request()).is_err());
        let heard = heard.lock().unwrap().clone();
        assert!(heard.contains(&before), "{heard}");
        assert!(!heard.contains("tes"), "{heard}");
        if before.starts_with("bad") {
            assert!(heard.contains("bad key <key hidden>, try again"), "{heard}");
        }
    }
}

#[test]
fn a_reply_and_a_stopped_call_are_reported_and_a_refused_one_is_not() {
    let mut server = Server::new();
    let mock = stream_mock(&mut server, &completion("ok", "stop")).expect(1);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let told: AfterCall = Arc::new(move |request, usage, _latency_ms| {
        log.lock()
            .unwrap()
            .push((request.model.clone(), usage.estimated));
    });

    let refused = provider(&server)
        .with_before_send(Arc::new(|| false))
        .with_after_call(told.clone());
    assert!(matches!(
        chat(&refused, &request()),
        Err(ProviderError::Cancelled { .. })
    ));
    assert_eq!(*seen.lock().unwrap(), []);

    let allowed = provider(&server)
        .with_before_send(Arc::new(|| true))
        .with_after_call(told.clone());
    chat(&allowed, &request()).unwrap();
    mock.assert();
    let reply = ("m".to_string(), false);
    assert_eq!(*seen.lock().unwrap(), std::slice::from_ref(&reply));

    let stalled = MockProvider::new(vec![MockStep::Stall]);
    let sent = stalled.clone();
    let stopped = Provider::mock(&stalled)
        .with_stop_check(Arc::new(move || !sent.bodies().is_empty()))
        .with_after_call(told);
    assert!(matches!(
        chat(&stopped, &request()),
        Err(ProviderError::Cancelled { .. })
    ));
    assert_eq!(*seen.lock().unwrap(), [reply, ("m".to_string(), true)]);
}
