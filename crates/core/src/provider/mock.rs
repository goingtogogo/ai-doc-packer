//! Scripted replies with no network, for tests and CI (CLAUDE.md "Money"). Streamed like a
//! real server's below rig, so rig reads them as real.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use rig_core::http_client::{self, HeaderMap, StatusCode, StreamingResponse};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::transport::{MockTimeout, event_stream, silent_stream};
use super::{ChatRequest, ChatResponse, FinishReason};

/// What the next call returns. Bad JSON and cut-off replies are `Reply`s, as a real
/// provider sends them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MockStep {
    Reply(ChatResponse),
    Timeout,
    Http {
        status: u16,
        message: String,
    },
    Network {
        message: String,
    },
    /// The server accepts the call and then sends nothing.
    Stall,
}

/// Why a script file could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum MockScriptError {
    #[error("cannot read mock script: {0}")]
    Read(#[from] std::io::Error),
    #[error("mock script is not valid: {0}")]
    Parse(#[from] serde_json::Error),
}

/// A script file: one list for every call (the original format), or one list per role
/// so stored classifications skipped on a second run cannot shift the agent's replies.
#[derive(Deserialize)]
#[serde(untagged)]
enum ScriptFile {
    Shared(Vec<MockStep>),
    ByRole(RoleScripts),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleScripts {
    #[serde(default)]
    classify: Vec<MockStep>,
    #[serde(default)]
    agent: Vec<MockStep>,
}

/// Which list a call takes its step from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockRole {
    /// Calls with no tools: classify, vision and transcribe.
    Classify,
    /// Agent turns, the only calls that send tools.
    Agent,
}

enum Script {
    Shared(VecDeque<MockStep>),
    ByRole {
        classify: VecDeque<MockStep>,
        agent: VecDeque<MockStep>,
    },
}

impl Default for Script {
    fn default() -> Script {
        Script::Shared(VecDeque::new())
    }
}

impl Script {
    /// The next step for `role`, or the name of the list that ran out.
    fn next(&mut self, role: MockRole) -> Result<MockStep, &'static str> {
        let (queue, name) = match self {
            Script::Shared(queue) => (queue, "script"),
            Script::ByRole { classify, .. } if role == MockRole::Classify => {
                (classify, "classify list")
            }
            Script::ByRole { agent, .. } => (agent, "agent list"),
        };
        queue.pop_front().ok_or(name)
    }

    fn remaining(&self, role: Option<MockRole>) -> usize {
        match (self, role) {
            (Script::Shared(queue), _) => queue.len(),
            (Script::ByRole { classify, agent }, None) => classify.len() + agent.len(),
            (Script::ByRole { classify, .. }, Some(MockRole::Classify)) => classify.len(),
            (Script::ByRole { agent, .. }, Some(MockRole::Agent)) => agent.len(),
        }
    }
}

/// Returns its script's steps in order, one per call. Use it through `Provider::mock`.
/// Clones share the script and the request log.
#[derive(Clone, Default)]
pub struct MockProvider {
    script: Arc<Mutex<Script>>,
    requests: Arc<Mutex<Vec<ChatRequest>>>,
    bodies: Arc<Mutex<Vec<Value>>>,
    /// Set by `without_log`: nothing goes into `requests` or `bodies`.
    no_log: bool,
}

impl MockProvider {
    /// One list for every call, in the order the calls are made.
    pub fn new(script: Vec<MockStep>) -> MockProvider {
        MockProvider::with_script(Script::Shared(script.into()))
    }

    /// One list per role: classify calls and agent turns each take the next step of
    /// their own list.
    pub fn by_role(classify: Vec<MockStep>, agent: Vec<MockStep>) -> MockProvider {
        MockProvider::with_script(Script::ByRole {
            classify: classify.into(),
            agent: agent.into(),
        })
    }

    fn with_script(script: Script) -> MockProvider {
        MockProvider {
            script: Arc::new(Mutex::new(script)),
            requests: Arc::new(Mutex::new(Vec::new())),
            bodies: Arc::new(Mutex::new(Vec::new())),
            no_log: false,
        }
    }

    /// The same script, keeping no request log. For the app's mock mode: one mock serves
    /// the whole session, and the log would keep every request (and its history) forever.
    pub fn without_log(mut self) -> MockProvider {
        self.no_log = true;
        self
    }

    /// Reads a script from JSON: an array of steps for every call, for example
    /// `[{"kind": "reply", "content": "hi", "finish_reason": "stop"}, {"kind": "timeout"}]`,
    /// or an object with one array per role: `{"classify": [...], "agent": [...]}`.
    pub fn from_json(json: &str) -> Result<MockProvider, serde_json::Error> {
        Ok(match serde_json::from_str(json)? {
            ScriptFile::Shared(steps) => MockProvider::new(steps),
            ScriptFile::ByRole(roles) => MockProvider::by_role(roles.classify, roles.agent),
        })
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

    /// How many scripted steps are left, in all lists.
    pub fn remaining(&self) -> usize {
        self.lock_script().remaining(None)
    }

    /// How many steps are left for `role`. With one shared list, that whole list.
    pub fn remaining_for(&self, role: MockRole) -> usize {
        self.lock_script().remaining(Some(role))
    }

    fn lock_script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn log_request(&self, request: &ChatRequest) {
        if self.no_log {
            return;
        }
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
    }

    /// The next step as the HTTP reply rig reads.
    pub(crate) fn answer(&self, body: &[u8]) -> http_client::Result<StreamingResponse> {
        let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let role = role_of(&body);
        if !self.no_log {
            self.bodies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(body);
        }
        let step = match self.lock_script().next(role) {
            Ok(step) => step,
            // Running out is a test bug, so fail loudly rather than invent a reply. 400
            // because, like a bad request, retrying the same call cannot help.
            Err(list) => {
                let message = format!("mock provider: {list} has no steps left");
                return Err(http_error(400, &message));
            }
        };
        match step {
            MockStep::Reply(response) => Ok(event_stream(&reply_events(&response))),
            MockStep::Timeout => Err(http_client::Error::transient(MockTimeout)),
            MockStep::Http { status, message } => Err(http_error(status, &message)),
            MockStep::Network { message } => Err(http_client::Error::transient(
                std::io::Error::other(message),
            )),
            MockStep::Stall => Ok(silent_stream()),
        }
    }
}

/// Only agent turns send tools, so a body with tools is the agent's.
fn role_of(body: &Value) -> MockRole {
    let has_tools = body["tools"]
        .as_array()
        .is_some_and(|tools| !tools.is_empty());
    if has_tools {
        MockRole::Agent
    } else {
        MockRole::Classify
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
    fn a_mock_without_log_still_answers_but_keeps_no_requests() {
        let mock = MockProvider::new(vec![text_reply("ok")]).without_log();
        let reply = mock.chat(&request(), &mut |_| ControlFlow::Continue(()));
        assert_eq!(reply.unwrap().content, "ok");
        assert!(mock.requests().is_empty());
        assert!(mock.bodies().is_empty());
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

    fn agent_request() -> ChatRequest {
        let mut req = request();
        req.tools = vec![crate::provider::ToolDef {
            name: "search_documents".into(),
            description: "Search.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }];
        req
    }

    fn content(mock: &MockProvider, req: &ChatRequest) -> String {
        mock.chat(req, &mut |_| ControlFlow::Continue(()))
            .unwrap()
            .content
    }

    #[test]
    fn requests_with_tools_take_the_agent_list_and_the_rest_the_classify_list() {
        let mock = MockProvider::by_role(
            vec![text_reply("classified")],
            vec![text_reply("agent one"), text_reply("agent two")],
        );
        // An agent turn first, as on a second run with every file already classified.
        assert_eq!(content(&mock, &agent_request()), "agent one");
        assert_eq!(content(&mock, &request()), "classified");
        assert_eq!(content(&mock, &agent_request()), "agent two");
        assert_eq!(mock.remaining(), 0);
    }

    #[test]
    fn unused_classify_replies_do_not_shift_the_agent_list() {
        let mock =
            MockProvider::by_role(vec![text_reply("classified")], vec![text_reply("answer")]);
        assert_eq!(content(&mock, &agent_request()), "answer");
        assert_eq!(mock.remaining_for(MockRole::Classify), 1);
        assert_eq!(mock.remaining_for(MockRole::Agent), 0);
    }

    #[test]
    fn an_empty_role_list_names_itself_in_the_error() {
        let mock = MockProvider::by_role(vec![text_reply("classified")], Vec::new());
        let err = mock
            .chat(&agent_request(), &mut |_| ControlFlow::Continue(()))
            .unwrap_err();
        let ProviderError::Http { status, message } = err else {
            panic!("expected an HTTP error, got {err:?}");
        };
        assert_eq!(status, 400);
        assert!(
            message.contains("agent list has no steps left"),
            "{message}"
        );
    }

    #[test]
    fn a_shared_list_serves_every_call_in_order() {
        let mock = MockProvider::new(vec![text_reply("first"), text_reply("second")]);
        assert_eq!(content(&mock, &agent_request()), "first");
        assert_eq!(content(&mock, &request()), "second");
        assert_eq!(mock.remaining_for(MockRole::Agent), 0);
    }

    #[test]
    fn script_with_one_list_per_role_loads_from_json() {
        let json = r#"{
            "classify": [{"kind": "reply", "content": "c", "finish_reason": "stop"}],
            "agent": [{"kind": "reply", "content": "a", "finish_reason": "stop"}]
        }"#;
        let mock = MockProvider::from_json(json).unwrap();
        assert_eq!(content(&mock, &agent_request()), "a");
        assert_eq!(content(&mock, &request()), "c");
    }

    #[test]
    fn script_with_an_unknown_list_is_an_error() {
        assert!(MockProvider::from_json(r#"{"chat": []}"#).is_err());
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
