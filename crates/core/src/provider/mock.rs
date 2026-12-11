//! Scripted replies with no network, for tests and CI (CLAUDE.md "Money"). Streamed like a
//! real server's below rig, so rig reads them as real.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use rig_core::http_client::{self, HeaderMap, StatusCode, StreamingResponse};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::transport::{MockTimeout, event_stream};
use super::{ChatRequest, ChatResponse, FinishReason};

/// What the next call returns. Bad JSON and cut-off replies are `Reply`s, as a real
/// provider sends them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MockStep {
    Reply(ChatResponse),
    Timeout,
    Http { status: u16, message: String },
    Network { message: String },
}

/// Why a script file could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum MockScriptError {
    #[error("cannot read mock script: {0}")]
    Read(#[from] std::io::Error),
    #[error("mock script is not valid: {0}")]
    Parse(#[from] serde_json::Error),
}

/// Returns its script's steps in order, one per call. Use it through `Provider::mock`.
/// Clones share the script and the request log.
#[derive(Clone, Default)]
pub struct MockProvider {
    script: Arc<Mutex<VecDeque<MockStep>>>,
    requests: Arc<Mutex<Vec<ChatRequest>>>,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl MockProvider {
    pub fn new(script: Vec<MockStep>) -> MockProvider {
        MockProvider {
            script: Arc::new(Mutex::new(script.into())),
            requests: Arc::new(Mutex::new(Vec::new())),
            bodies: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Reads a script from JSON: an array of steps, for example
    /// `[{"kind": "reply", "content": "hi", "finish_reason": "stop"}, {"kind": "timeout"}]`.
    pub fn from_json(json: &str) -> Result<MockProvider, serde_json::Error> {
        let script: Vec<MockStep> = serde_json::from_str(json)?;
        Ok(MockProvider::new(script))
    }

    /// Reads a script from a JSON file (format as in `from_json`), for CLI tests.
    pub fn from_file(path: &Path) -> Result<MockProvider, MockScriptError> {
        let json = std::fs::read_to_string(path)?;
        Ok(MockProvider::from_json(&json)?)
    }

    /// Every request received so far, oldest first, so tests can check what was sent.
    pub fn requests(&self) -> Vec<ChatRequest> {
        // A poisoned lock only means another thread panicked mid-call; the data is still
        // usable, and tests want to see it.
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The JSON body of every HTTP request rig built, oldest first: exactly what a live
    /// server would get, so tests can pin the wire shape.
    pub fn bodies(&self) -> Vec<Value> {
        self.bodies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many scripted steps are left.
    pub fn remaining(&self) -> usize {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub(crate) fn log_request(&self, request: &ChatRequest) {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
    }

    /// The next step as the HTTP reply rig reads.
    pub(crate) fn answer(&self, body: &[u8]) -> http_client::Result<StreamingResponse> {
        let body = serde_json::from_slice(body).unwrap_or(Value::Null);
        self.bodies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(body);
        let step = self
            .script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        match step {
            Some(MockStep::Reply(response)) => Ok(event_stream(&reply_events(&response))),
            Some(MockStep::Timeout) => Err(http_client::Error::transient(MockTimeout)),
            Some(MockStep::Http { status, message }) => Err(http_error(status, &message)),
            Some(MockStep::Network { message }) => Err(http_client::Error::transient(
                std::io::Error::other(message),
            )),
            // Running out is a test bug, so fail loudly rather than invent a reply. 400
            // because, like a bad request, retrying the same call cannot help.
            None => Err(http_error(400, "mock provider: script has no steps left")),
        }
    }
}

fn http_error(status: u16, message: &str) -> http_client::Error {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = json!({ "error": { "message": message } }).to_string();
    http_client::Error::non_success_with_details(status, HeaderMap::new(), body)
}

/// `response` as the stream events an OpenAI-compatible server sends: the text word by
/// word, each tool call, the finish reason, then the usage.
pub(crate) fn reply_events(response: &ChatResponse) -> Vec<Value> {
    let chunk = |delta: Value, finish_reason: Value| {
        json!({
            "id": "mock",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "mock",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish_reason }],
        })
    };
    let mut events = vec![chunk(json!({ "role": "assistant" }), Value::Null)];
    for piece in response.content.split_inclusive(' ') {
        events.push(chunk(json!({ "content": piece }), Value::Null));
    }
    for (index, call) in response.tool_calls.iter().enumerate() {
        let delta = json!({ "tool_calls": [{
            "index": index,
            "id": call.id,
            "type": "function",
            "function": { "name": call.name, "arguments": call.arguments },
        }] });
        events.push(chunk(delta, Value::Null));
    }
    let finish = match &response.finish_reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::Other(other) => other.as_str(),
    };
    events.push(chunk(json!({}), json!(finish)));
    events.push(json!({
        "id": "mock",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [],
        "usage": {
            "prompt_tokens": response.usage.input_tokens,
            "completion_tokens": response.usage.output_tokens,
            "total_tokens": response.usage.input_tokens + response.usage.output_tokens,
        },
    }));
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Message, Provider, ProviderError, Role, ToolCall, Usage};
    use std::ops::ControlFlow;

    trait Chat {
        fn chat(
            &self,
            request: &ChatRequest,
            on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
        ) -> Result<ChatResponse, ProviderError>;
    }

    // Lets the tests below call the mock as before, through a `Provider`.
    impl Chat for MockProvider {
        fn chat(
            &self,
            request: &ChatRequest,
            on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
        ) -> Result<ChatResponse, ProviderError> {
            Provider::mock(self).chat(request, on_token)
        }
    }

    fn text_reply(content: &str) -> MockStep {
        MockStep::Reply(ChatResponse {
            content: content.to_string(),
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 3,
                estimated: false,
            },
            finish_reason: FinishReason::Stop,
            latency_ms: 0,
            ttft_ms: None,
        })
    }

    fn request() -> ChatRequest {
        ChatRequest::new("test-model", vec![Message::user("hello")])
    }

    #[test]
    fn replies_come_back_in_script_order() {
        let mock = MockProvider::new(vec![text_reply("first"), text_reply("second")]);
        let first = mock
            .chat(&request(), &mut |_| ControlFlow::Continue(()))
            .unwrap();
        let second = mock
            .chat(&request(), &mut |_| ControlFlow::Continue(()))
            .unwrap();
        assert_eq!(first.content, "first");
        assert_eq!(second.content, "second");
        assert_eq!(first.usage.output_tokens, 3);
        assert_eq!(mock.remaining(), 0);
    }

    #[test]
    fn content_is_streamed_in_pieces_that_join_back() {
        let mock = MockProvider::new(vec![text_reply("Plan: copy three files.")]);
        let mut pieces = Vec::new();
        let response = mock
            .chat(&request(), &mut |piece| {
                pieces.push(piece.to_string());
                ControlFlow::Continue(())
            })
            .unwrap();
        assert_eq!(pieces.len(), 4);
        assert_eq!(pieces.concat(), response.content);
    }

    #[test]
    fn scripted_failures_are_returned_as_errors() {
        let mock = MockProvider::new(vec![
            MockStep::Timeout,
            MockStep::Http {
                status: 503,
                message: "busy".into(),
            },
        ]);
        assert_eq!(
            mock.chat(&request(), &mut |_| ControlFlow::Continue(())),
            Err(ProviderError::Timeout)
        );
        assert_eq!(
            mock.chat(&request(), &mut |_| ControlFlow::Continue(())),
            Err(ProviderError::Http {
                status: 503,
                message: "busy".into()
            })
        );
    }

    #[test]
    fn break_from_on_token_cancels_the_reply() {
        let mock = MockProvider::new(vec![text_reply("one two three four")]);
        let mut seen = Vec::new();
        let result = mock.chat(&request(), &mut |piece| {
            seen.push(piece.to_string());
            // The stop button is pressed after the second token.
            if seen.len() == 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        // The server sends usage last, so a stopped reply carries our estimate.
        let Err(ProviderError::Cancelled { usage, .. }) = result else {
            panic!("expected a cancel, got {result:?}");
        };
        assert!(usage.estimated);
        assert_eq!(usage.output_tokens, 2);
        assert_eq!(seen, vec!["one ", "two "]);
    }

    #[test]
    fn network_step_is_a_network_error() {
        let mock = MockProvider::new(vec![MockStep::Network {
            message: "connection refused".into(),
        }]);
        assert_eq!(
            mock.chat(&request(), &mut |_| ControlFlow::Continue(())),
            Err(ProviderError::Network(
                "the connection failed or broke off".into()
            ))
        );
    }

    #[test]
    fn scripted_tool_arguments_are_normalised_like_live_ones() {
        // `Provider::chat` normalises every reply, so a planner tested on the mock sees the
        // same `doc_type` names as one on the live API.
        let call = ToolCall {
            id: "call_a".into(),
            name: "search_index".into(),
            arguments: r#"{"doc_types": ["P60", "Bank Statement"]}"#.into(),
        };
        let mock = MockProvider::new(vec![MockStep::Reply(ChatResponse {
            content: String::new(),
            tool_calls: vec![call],
            usage: Usage::default(),
            finish_reason: FinishReason::ToolCalls,
            latency_ms: 0,
            ttft_ms: None,
        })]);
        let turn = mock
            .chat(&request(), &mut |_| ControlFlow::Continue(()))
            .unwrap();
        assert_eq!(
            turn.tool_calls[0].arguments,
            r#"{"doc_types":["p60","bank_statement"]}"#
        );
    }

    #[test]
    fn parallel_tool_calls_are_each_answered_in_the_next_request() {
        // Spec §7.4: one turn may carry several tool calls; the loop answers each with
        // its own `role: tool` message, in order, or the real API returns 400.
        let calls = vec![
            ToolCall {
                id: "call_a".into(),
                name: "search_index".into(),
                arguments: r#"{"doc_types": ["p60"]}"#.into(),
            },
            ToolCall {
                id: "call_b".into(),
                name: "search_index".into(),
                arguments: r#"{"doc_types": ["payslip"]}"#.into(),
            },
        ];
        let mock = MockProvider::new(vec![
            MockStep::Reply(ChatResponse {
                content: String::new(),
                tool_calls: calls.clone(),
                usage: Usage::default(),
                finish_reason: FinishReason::ToolCalls,
                latency_ms: 0,
                ttft_ms: None,
            }),
            text_reply("done"),
        ]);

        let first_request = request();
        let turn = mock
            .chat(&first_request, &mut |_| ControlFlow::Continue(()))
            .unwrap();
        assert_eq!(turn.tool_calls.len(), 2);

        let mut messages = first_request.messages.clone();
        messages.push(Message::assistant(turn.content, turn.tool_calls.clone()));
        for call in &turn.tool_calls {
            messages.push(Message::tool_result(call.id.clone(), "[]"));
        }
        let follow_up = ChatRequest::new("test-model", messages);
        mock.chat(&follow_up, &mut |_| ControlFlow::Continue(()))
            .unwrap();

        let sent = &mock.requests()[1].messages;
        let assistant = &sent[sent.len() - 3];
        assert_eq!(assistant.role, Role::Assistant);
        // rig reads arguments as JSON, so they come back written compactly.
        let compact: Vec<ToolCall> = calls
            .iter()
            .map(|call| ToolCall {
                arguments: call.arguments.replace(": ", ":"),
                ..call.clone()
            })
            .collect();
        assert_eq!(assistant.tool_calls, compact);
        let answered: Vec<Option<&str>> = sent[sent.len() - 2..]
            .iter()
            .map(|m| {
                assert_eq!(m.role, Role::Tool);
                m.tool_call_id.as_deref()
            })
            .collect();
        assert_eq!(answered, vec![Some("call_a"), Some("call_b")]);
    }

    #[test]
    fn script_loads_from_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("script.json");
        std::fs::write(
            &path,
            r#"[{"kind": "reply", "content": "hi", "finish_reason": "content_filter"}]"#,
        )
        .unwrap();
        let mock = MockProvider::from_file(&path).unwrap();
        let reply = mock
            .chat(&request(), &mut |_| ControlFlow::Continue(()))
            .unwrap();
        assert_eq!(
            reply.finish_reason,
            FinishReason::Other("content_filter".into())
        );
    }

    #[test]
    fn missing_script_file_is_a_read_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = MockProvider::from_file(&dir.path().join("nope.json")).err();
        assert!(matches!(err, Some(MockScriptError::Read(_))));
    }

    #[test]
    fn empty_script_returns_an_error_instead_of_panicking() {
        let mock = MockProvider::new(Vec::new());
        let err = mock
            .chat(&request(), &mut |_| ControlFlow::Continue(()))
            .unwrap_err();
        assert!(matches!(err, ProviderError::Http { status: 400, .. }));
    }

    #[test]
    fn requests_are_recorded() {
        let mock = MockProvider::new(vec![text_reply("ok")]);
        let mut req = request();
        req.max_tokens = Some(512);
        mock.chat(&req, &mut |_| ControlFlow::Continue(())).unwrap();
        assert_eq!(mock.requests(), vec![req]);
    }

    #[test]
    fn script_loads_from_json() {
        let json = r#"[
            {"kind": "reply", "content": "", "finish_reason": "tool_calls",
             "tool_calls": [{"id": "call_1", "name": "search_index", "arguments": "{}"}]},
            {"kind": "reply", "content": "{\"doc_type\": \"p6", "finish_reason": "length"},
            {"kind": "http", "status": 429, "message": "slow down"},
            {"kind": "timeout"}
        ]"#;
        let mock = MockProvider::from_json(json).unwrap();
        assert_eq!(mock.remaining(), 4);

        let first = mock
            .chat(&request(), &mut |_| ControlFlow::Continue(()))
            .unwrap();
        assert_eq!(
            first.tool_calls,
            vec![ToolCall {
                id: "call_1".into(),
                name: "search_index".into(),
                arguments: "{}".into(),
            }]
        );
        let second = mock
            .chat(&request(), &mut |_| ControlFlow::Continue(()))
            .unwrap();
        assert_eq!(second.finish_reason, FinishReason::Length);
    }

    #[test]
    fn bad_script_json_is_an_error() {
        assert!(MockProvider::from_json(r#"[{"kind": "nope"}]"#).is_err());
    }

    #[test]
    fn works_from_another_thread() {
        // The app calls the provider from a background thread.
        let provider = Provider::mock(&MockProvider::new(vec![text_reply("ok")]));
        let handle = std::thread::spawn(move || {
            provider.chat(&request(), &mut |_| ControlFlow::Continue(()))
        });
        assert_eq!(handle.join().unwrap().unwrap().content, "ok");
    }
}
