//! Model providers (spec §7 "Providers", ADR 0003): the plain types every model call uses,
//! the `LlmProvider` trait, and the error kinds traced in spec §9.
//!
//! The trait is blocking on purpose: core has no async. A future HTTP provider may use an
//! async client inside its own module, but callers only ever see `chat()`.

use std::fmt;
use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub mod config;
pub mod key;
pub mod mock;

pub use config::{ConfigError, ModelRole, ProviderConfig, RoleConfig};
pub use key::{ApiKey, KeyError, KeySource, KeychainKeySource};
pub use mock::{MockProvider, MockStep};

/// Who wrote a message, in OpenAI chat terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    /// The answer to one tool call; the message carries the call's `tool_call_id`.
    Tool,
}

/// One piece of a message. A user message can mix text and images (vision role).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    /// An image sent inline. Images always go to the provider as base64, never as a path,
    /// so nothing on disk is named in the request.
    Image {
        /// For example `image/jpeg` (HEIC is converted to JPEG before this point, spec §7.2).
        mime_type: String,
        data_base64: String,
    },
}

/// A tool call the model asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Must be echoed back in the `Tool` message that answers this call, or the API
    /// returns 400 (spec §7.4).
    pub id: String,
    pub name: String,
    /// The arguments as the raw JSON string the model wrote. Kept as text because the
    /// model may write invalid JSON, and the planner decides what to do about that.
    pub arguments: String,
}

/// One chat message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentPart>,
    /// Only on assistant messages: the tool calls that turn made (may be several).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Only on `Tool` messages: which call this message answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Message {
        Message::plain(Role::System, text)
    }

    pub fn user(text: impl Into<String>) -> Message {
        Message::plain(Role::User, text)
    }

    /// A user message with a prompt and one image, for the vision role.
    pub fn user_with_image(
        text: impl Into<String>,
        mime_type: impl Into<String>,
        data_base64: impl Into<String>,
    ) -> Message {
        Message {
            role: Role::User,
            content: vec![
                ContentPart::Text { text: text.into() },
                ContentPart::Image {
                    mime_type: mime_type.into(),
                    data_base64: data_base64.into(),
                },
            ],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// The assistant turn as the model returned it, so the agent loop can send it back.
    pub fn assistant(text: impl Into<String>, tool_calls: Vec<ToolCall>) -> Message {
        let text = text.into();
        // An assistant turn with only tool calls has no text; an empty text part would
        // be sent as `""`, which some servers reject.
        let content = if text.is_empty() {
            Vec::new()
        } else {
            vec![ContentPart::Text { text }]
        };
        Message {
            role: Role::Assistant,
            content,
            tool_calls,
            tool_call_id: None,
        }
    }

    /// The result of running one tool call.
    pub fn tool_result(tool_call_id: impl Into<String>, text: impl Into<String>) -> Message {
        Message {
            tool_call_id: Some(tool_call_id.into()),
            ..Message::plain(Role::Tool, text)
        }
    }

    fn plain(role: Role, text: impl Into<String>) -> Message {
        Message {
            role,
            content: vec![ContentPart::Text { text: text.into() }],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}

/// A tool the model may call. `parameters` is a JSON schema object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Strict structured output: the reply must match `schema` (spec §7.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonSchema {
    /// The schema's name, required by the OpenAI `response_format` field.
    pub name: String,
    pub schema: Value,
}

/// Everything needed for one model call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Full model id, for example `MiniMaxAI/MiniMax-M3.1-Flash`.
    pub model: String,
    pub messages: Vec<Message>,
    /// Each role sets its own budget (spec §7): thinking models need room or they stop
    /// with `finish_reason=length`.
    pub max_tokens: Option<u32>,
    pub json_schema: Option<JsonSchema>,
    #[serde(default)]
    pub tools: Vec<ToolDef>,
    /// Extra request fields passed through as-is, for example
    /// `chat_template_kwargs: {enable_thinking: false}`.
    #[serde(default)]
    pub extra: Map<String, Value>,
}

impl ChatRequest {
    /// A request with no budget, schema, tools or extra fields; set those fields after.
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> ChatRequest {
        ChatRequest {
            model: model.into(),
            messages,
            max_tokens: None,
            json_schema: None,
            tools: Vec::new(),
            extra: Map::new(),
        }
    }
}

/// Why the model stopped writing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    /// Cut off at `max_tokens`. Traced as `error_kind = length` (spec §7.3, §9).
    Length,
    ToolCalls,
    /// Anything else a server sends (for example `content_filter`), kept for the trace.
    /// `untagged` so it reads and writes as the plain string the server sent, not as
    /// `{"other": "content_filter"}`.
    #[serde(untagged)]
    Other(String),
}

/// Token counts the provider reported. Cost is worked out later from `pricing.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

/// The model's answer to one request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatResponse {
    /// The full text; the same text was also passed to `on_token` piece by piece.
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub usage: Usage,
    pub finish_reason: FinishReason,
    /// Wall time of the whole call.
    #[serde(default)]
    pub latency_ms: u64,
    /// Time to the first token (spec §9). `None` if no token arrived.
    #[serde(default)]
    pub ttft_ms: Option<u64>,
}

/// A failed call. A reply that arrived but is unusable (bad JSON, cut off) is not an
/// error here: it is a `ChatResponse`, and `error_kind()` labels it.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProviderError {
    #[error("the model did not answer in time")]
    Timeout,
    /// Any non-2xx HTTP status. `message` is the server's error text, never document text.
    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },
    /// No usable HTTP answer: DNS or connection failure, a stream that broke off, or a
    /// body that is not the API's response format. Kept apart from `Http` so Wi-Fi off
    /// is not traced as a server or request fault.
    #[error("network error: {0}")]
    Network(String),
    /// `on_token` returned `ControlFlow::Break`: the user stopped the reply. Carries what
    /// the call used up to that point, because those tokens are still billed and the
    /// trace records them. Never retried and never sent down the fallback chain: the user
    /// asked to stop (spec §7).
    #[error("cancelled by the user")]
    Cancelled { usage: Usage, latency_ms: u64 },
}

/// The `error_kind` value of a trace record (spec §9). `Ok` is included so every call
/// gets exactly one label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorKind {
    // Explicit names: `rename_all = "snake_case"` would write `http4xx`, not `http_4xx`.
    #[serde(rename = "ok")]
    Ok,
    #[serde(rename = "timeout")]
    Timeout,
    #[serde(rename = "invalid_json")]
    InvalidJson,
    #[serde(rename = "length")]
    Length,
    #[serde(rename = "http_4xx")]
    Http4xx,
    #[serde(rename = "http_5xx")]
    Http5xx,
    #[serde(rename = "network")]
    Network,
    /// The user stopped the reply. Not a provider fault: dashboards leave it out of
    /// error rates (spec §9).
    #[serde(rename = "cancelled")]
    Cancelled,
}

impl ErrorKind {
    /// The same name serde writes, for logs and SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Ok => "ok",
            ErrorKind::Timeout => "timeout",
            ErrorKind::InvalidJson => "invalid_json",
            ErrorKind::Length => "length",
            ErrorKind::Http4xx => "http_4xx",
            ErrorKind::Http5xx => "http_5xx",
            ErrorKind::Network => "network",
            ErrorKind::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Labels a call's outcome for its trace record.
///
/// `expects_json` is true when the caller asked for structured output: only then can a
/// reply be `invalid_json`. A reply cut off at `max_tokens` is `length` even if its text
/// is broken JSON, so budget problems show up as budget problems (spec §7.3).
///
/// This only checks that the text parses as JSON. A reply that is JSON but does not fit
/// the caller's type or schema (for example `{"foo": 1}` to a classify request) comes
/// back `ok` here: the caller must label the call `invalid_json` itself when its own
/// serde or schema check fails.
///
/// A call the user stopped is `cancelled`, its own label, so dashboards can leave it out
/// of error rates.
pub fn error_kind(outcome: &Result<ChatResponse, ProviderError>, expects_json: bool) -> ErrorKind {
    match outcome {
        Err(ProviderError::Timeout) => ErrorKind::Timeout,
        // Treat anything below 500 as the client's fault; a 3xx never reaches us
        // because HTTP clients follow redirects.
        Err(ProviderError::Http { status, .. }) if *status >= 500 => ErrorKind::Http5xx,
        Err(ProviderError::Http { .. }) => ErrorKind::Http4xx,
        Err(ProviderError::Network(_)) => ErrorKind::Network,
        Err(ProviderError::Cancelled { .. }) => ErrorKind::Cancelled,
        Ok(response) if response.finish_reason == FinishReason::Length => ErrorKind::Length,
        Ok(response)
            if expects_json && serde_json::from_str::<Value>(&response.content).is_err() =>
        {
            ErrorKind::InvalidJson
        }
        Ok(_) => ErrorKind::Ok,
    }
}

/// A model provider. Blocking: call it from a background thread when the UI must stay
/// responsive. `Send + Sync` so one provider can be shared with that thread.
pub trait LlmProvider: Send + Sync {
    /// The provider's name for traces, for example `mock` or `nebius`.
    fn name(&self) -> &str;

    /// Sends one request and waits for the full reply.
    ///
    /// `on_token` is called with each piece of text as it arrives, so the agent panel can
    /// stream it (spec §6). Pass `&mut |_| ControlFlow::Continue(())` when you don't need
    /// it. It is a `dyn` callback rather than a generic so the trait can be used as
    /// `Box<dyn LlmProvider>`.
    ///
    /// Returning `ControlFlow::Break(())` stops the reply (the stop button): the provider
    /// sends no more tokens and returns `Err(ProviderError::Cancelled)` with the usage and
    /// latency so far.
    ///
    /// A call can fail after some tokens were already streamed (for example the
    /// connection drops). Then `chat()` returns the error and the UI drops the partial
    /// message it was showing: only an `Ok` reply is complete.
    fn chat(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError>;
}

/// Which provider to use, as named in config or on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// Scripted replies, no network. What tests and CI use.
    Mock,
    // The OpenAI-compatible HTTP provider is added in its own issue.
}

impl ProviderKind {
    /// Every kind, used to list valid names in error messages.
    pub const ALL: [ProviderKind; 1] = [ProviderKind::Mock];

    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Mock => "mock",
        }
    }

    /// Looks up a provider by the name used in config or `--provider`.
    pub fn from_name(name: &str) -> Result<ProviderKind, UnknownProvider> {
        ProviderKind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == name)
            .ok_or_else(|| UnknownProvider(name.to_string()))
    }
}

/// A provider name that is not one of `ProviderKind::ALL`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown provider '{0}' (valid: {valid})", valid = valid_provider_names())]
pub struct UnknownProvider(pub String);

fn valid_provider_names() -> String {
    let names: Vec<&str> = ProviderKind::ALL.iter().map(|kind| kind.as_str()).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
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
        ];
        for (kind, name) in all {
            assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{name}\""));
            assert_eq!(kind.as_str(), name);
            assert_eq!(kind.to_string(), name);
            let back: ErrorKind = serde_json::from_str(&format!("\"{name}\"")).unwrap();
            assert_eq!(back, kind);
        }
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
    fn provider_kind_is_selected_by_name() {
        assert_eq!(ProviderKind::from_name("mock"), Ok(ProviderKind::Mock));
        let err = ProviderKind::from_name("openai").unwrap_err();
        assert_eq!(err.to_string(), "unknown provider 'openai' (valid: mock)");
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

    #[test]
    fn user_with_image_has_text_then_image() {
        let msg = Message::user_with_image("Transcribe this.", "image/jpeg", "AAAA");
        assert_eq!(msg.content.len(), 2);
        assert!(matches!(msg.content[0], ContentPart::Text { .. }));
        assert!(matches!(msg.content[1], ContentPart::Image { .. }));
    }
}
