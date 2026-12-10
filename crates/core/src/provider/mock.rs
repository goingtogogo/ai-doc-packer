//! A provider that plays back scripted replies, with no network. Tests and CI use it so
//! they never call a live model (CLAUDE.md "Money").

use std::collections::VecDeque;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::{ChatRequest, ChatResponse, LlmProvider, ProviderError, play_back};

/// One scripted answer: what the next call returns.
///
/// Bad JSON and cut-off replies are scripted as `Reply`s (garbage `content`, or
/// `finish_reason: length`), because a real provider returns them as replies too.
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

/// Returns its script's steps in order, one per `chat()` call.
pub struct MockProvider {
    // `chat()` takes `&self` (so one provider can be shared between threads), so the
    // script and the request log need a lock to change.
    script: Mutex<VecDeque<MockStep>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl MockProvider {
    pub fn new(script: Vec<MockStep>) -> MockProvider {
        MockProvider {
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Reads a script from JSON: an array of steps, for example
    /// `[{"kind": "reply", "content": "hi", "finish_reason": "stop"}, {"kind": "timeout"}]`.
    /// Lets CLI tests keep their scripts in fixture files.
    pub fn from_json(json: &str) -> Result<MockProvider, serde_json::Error> {
        let script: Vec<MockStep> = serde_json::from_str(json)?;
        Ok(MockProvider::new(script))
    }

    /// Reads a script from a JSON file (format as in `from_json`). A CLI test runs `aidm`
    /// as its own process, so it can only hand over a script as a file (#44 adds the flag).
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

    /// How many scripted steps are left.
    pub fn remaining(&self) -> usize {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl LlmProvider for MockProvider {
    fn name(&self) -> &str {
        "mock"
    }

    fn send(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());

        let step = self
            .script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();

        match step {
            Some(MockStep::Reply(response)) => play_back(response, on_token),
            Some(MockStep::Timeout) => Err(ProviderError::Timeout),
            Some(MockStep::Http { status, message }) => {
                Err(ProviderError::Http { status, message })
            }
            Some(MockStep::Network { message }) => Err(ProviderError::Network(message)),
            // Running out is a test bug, so fail loudly rather than invent a reply. 400
            // because, like a bad request, retrying the same call cannot help.
            None => Err(ProviderError::Http {
                status: 400,
                message: "mock provider: script has no steps left".to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{FinishReason, Message, Role, ToolCall, Usage};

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
        // The tokens used before the stop are kept for the trace and cost.
        assert_eq!(
            result,
            Err(ProviderError::Cancelled {
                usage: Usage {
                    input_tokens: 10,
                    output_tokens: 2,
                    estimated: true,
                },
                latency_ms: 0,
            })
        );
        assert_eq!(seen, vec!["one ", "two "]);
    }

    #[test]
    fn network_step_is_a_network_error() {
        let mock = MockProvider::new(vec![MockStep::Network {
            message: "connection refused".into(),
        }]);
        assert_eq!(
            mock.chat(&request(), &mut |_| ControlFlow::Continue(())),
            Err(ProviderError::Network("connection refused".into()))
        );
    }

    #[test]
    fn scripted_tool_arguments_are_normalised_like_live_ones() {
        // The shared step in `LlmProvider::chat` runs for every provider, so a planner
        // tested on the mock sees the same `doc_type` names as one on the live API.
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
        assert_eq!(assistant.tool_calls, calls);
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
    fn works_as_a_shared_trait_object() {
        // The app holds the provider as `Box<dyn LlmProvider>` and calls it from a
        // background thread; this only compiles if the trait allows that.
        let provider: std::sync::Arc<dyn LlmProvider> =
            std::sync::Arc::new(MockProvider::new(vec![text_reply("ok")]));
        let handle = std::thread::spawn(move || {
            provider.chat(&request(), &mut |_| ControlFlow::Continue(()))
        });
        assert_eq!(handle.join().unwrap().unwrap().content, "ok");
    }
}
