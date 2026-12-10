//! Model providers (spec §7 "Providers", ADR 0003): the plain types every model call uses,
//! the `LlmProvider` trait, and the error kinds traced in spec §9.
//!
//! The trait is blocking on purpose: core has no async. The HTTP provider (`openai.rs`)
//! uses an async client inside its own module, but callers only ever see `chat()`.

use std::fmt;
use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::types::DocType;

pub mod cassette;
pub mod config;
pub mod key;
pub mod mock;
pub mod openai;

pub use cassette::{CassetteError, CassetteKey, RecordingProvider, ReplayProvider};
pub use config::{ConfigError, ModelRole, ProviderConfig, RoleConfig};
pub use key::{ApiKey, KeyError, KeySource, KeychainKeySource};
pub use mock::{MockProvider, MockStep};
pub use openai::OpenAiProvider;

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
    /// The arguments as the JSON string the model wrote. Kept as text because the model
    /// may write invalid JSON, and the planner decides what to do about that. Every
    /// provider's `chat()` passes valid JSON through `normalise_tool_arguments` first, so
    /// `doc_type` values arrive in their snake_case form.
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
    /// How long to wait for the whole reply. Each role sets its own (spec §7); `None`
    /// means the provider's default. The mock provider ignores it.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// The version id of the prompt file this request was built from (spec §7
    /// "Providers"), for example `classify-v1`. Never sent to the server: it is part of
    /// the cassette key (spec §10) and goes into the trace record (spec §9).
    #[serde(default)]
    pub prompt_version: Option<String>,
    /// Splits cassettes for requests that are identical but belong to different runs, for
    /// example the planner's first turn for two owners of the same pack (the owner name
    /// is never sent). Never sent to the server: it is only part of the cassette key
    /// (spec §10). `None` leaves the key as it was before scopes existed.
    #[serde(default)]
    pub cassette_scope: Option<String>,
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
            timeout_secs: None,
            prompt_version: None,
            cassette_scope: None,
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

/// Token counts for one call. Cost is worked out later from `pricing.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// True when the counts are our own guess, not the provider's: a stopped stream ends
    /// before the server sends usage, and some servers never send it. The trace copies
    /// this flag so dashboards can tell guessed cost from billed cost.
    #[serde(default)]
    pub estimated: bool,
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
    /// Any non-2xx HTTP status. `message` is the server's error text, and a server may
    /// quote the request in it, so it can hold document text. It must never be stored in a
    /// trace row or logged: traces keep only `error_kind` and `status` (spec §9).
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
    ///
    /// A stopped stream ends before the server sends its usage, so `usage` is usually an
    /// estimate (`usage.estimated` is true): about four characters per token for the text
    /// sent and received, plus a fixed guess per image.
    #[error("cancelled by the user")]
    Cancelled { usage: Usage, latency_ms: u64 },
    /// Replay found no usable cassette for the request (spec §10). Its own kind so a
    /// replay run never shows a made-up HTTP error in traces. `cassette` is the key hash
    /// (the file name without `.json`), never a path; `reason` says what was wrong.
    #[error("replay: {reason} for cassette {cassette}")]
    ReplayMiss { cassette: String, reason: String },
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
    /// A replay run had no cassette for the call. A test-setup fault, not a provider one.
    #[serde(rename = "replay_miss")]
    ReplayMiss,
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
            ErrorKind::ReplayMiss => "replay_miss",
        }
    }

    /// The reverse of `as_str`, for reading trace rows back from SQLite. `None` for a name
    /// this version does not know. Goes through serde so a new variant needs no edit here.
    pub fn from_name(name: &str) -> Option<ErrorKind> {
        serde_json::from_value(Value::String(name.to_owned())).ok()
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
        Err(ProviderError::ReplayMiss { .. }) => ErrorKind::ReplayMiss,
        Ok(response) if response.finish_reason == FinishReason::Length => ErrorKind::Length,
        Ok(response)
            if expects_json && serde_json::from_str::<Value>(&response.content).is_err() =>
        {
            ErrorKind::InvalidJson
        }
        Ok(_) => ErrorKind::Ok,
    }
}

/// `value` with object keys sorted at every depth. Use it for any JSON that is turned into
/// text for a model request (a prompt, a tool answer): that text is part of the cassette
/// key. serde_json keeps insertion order instead when some crate in the build turns on its
/// `preserve_order` feature, and the app's UI crates do, while the CLI's build does not.
/// Without this, the app sent the same plan request as the CLI with its keys in another
/// order, and missed every recorded plan reply. Sorted output is what the CLI's build
/// always wrote, so the recorded cassettes still match.
pub fn sorted_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let by_key: std::collections::BTreeMap<&String, Value> = map
                .iter()
                .map(|(key, child)| (key, sorted_json(child)))
                .collect();
            let mut out = Map::new();
            for (key, child) in by_key {
                out.insert(key.clone(), child);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_json).collect()),
        other => other.clone(),
    }
}

/// Rewrites `doc_type` and `doc_types` values in a tool call's arguments to their
/// snake_case names, ignoring case, spaces and hyphens: `"P60"` and `"Bank Statement"`
/// become `"p60"` and `"bank_statement"`. Models write the enum loosely, and the rules
/// match names exactly.
///
/// Keys are found at any depth, so the items inside `propose_plan` are covered too.
/// Invalid JSON and values that match no type come back unchanged: the planner decides
/// what to do with those. When nothing changes, the model's text is returned as-is.
pub fn normalise_tool_arguments(arguments: &str) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(arguments) else {
        return arguments.to_string();
    };
    if normalise_doc_types(&mut value) {
        // Sorted: this text goes back to the model in the next turn's messages.
        sorted_json(&value).to_string()
    } else {
        arguments.to_string()
    }
}

/// Walks `value` and fixes doc type names in place. Returns true if anything changed.
fn normalise_doc_types(value: &mut Value) -> bool {
    let mut changed = false;
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if key == "doc_type" || key == "doc_types" {
                    changed |= normalise_doc_type_value(child);
                } else {
                    changed |= normalise_doc_types(child);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                changed |= normalise_doc_types(item);
            }
        }
        _ => {}
    }
    changed
}

/// Fixes one `doc_type` string, or each string in a `doc_types` list.
fn normalise_doc_type_value(value: &mut Value) -> bool {
    match value {
        Value::String(name) => match loose_doc_type(name) {
            Some(doc_type) if doc_type.as_str() != name.as_str() => {
                *name = doc_type.as_str().to_string();
                true
            }
            _ => false,
        },
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= normalise_doc_type_value(item);
            }
            changed
        }
        _ => false,
    }
}

fn loose_doc_type(name: &str) -> Option<DocType> {
    let name = name.trim().to_lowercase().replace([' ', '-'], "_");
    DocType::from_name(&name)
}

/// Hands a finished reply to `on_token` word by word (each piece keeps its trailing
/// space), then returns it. Providers that already hold the whole reply (the mock, cassette
/// replay) use it, so callers exercise the same token path a real streaming provider drives.
///
/// If `on_token` asks to stop, returns `Cancelled`: the prompt was read in full, and output
/// stops at the pieces sent so far (one piece counts as one token here). Marked as
/// estimated, like a real stopped stream.
pub(crate) fn play_back(
    response: ChatResponse,
    on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
) -> Result<ChatResponse, ProviderError> {
    for (sent, piece) in response.content.split_inclusive(' ').enumerate() {
        if on_token(piece).is_break() {
            return Err(ProviderError::Cancelled {
                usage: Usage {
                    input_tokens: response.usage.input_tokens,
                    output_tokens: sent as u32 + 1,
                    estimated: true,
                },
                latency_ms: response.latency_ms,
            });
        }
    }
    Ok(response)
}

/// A model provider. Blocking: call it from a background thread when the UI must stay
/// responsive. `Send + Sync` so one provider can be shared with that thread.
pub trait LlmProvider: Send + Sync {
    /// The provider's name for traces, for example `mock` or `nebius`.
    fn name(&self) -> &str;

    /// Sends one request and waits for the full reply. This is what callers use.
    ///
    /// `on_token` is called with each piece of text as it arrives, so the agent panel can
    /// stream it (spec §6). Pass `&mut |_| ControlFlow::Continue(())` when you don't need
    /// it. It is a `dyn` callback rather than a generic so the trait can be used as
    /// `Box<dyn LlmProvider>`.
    ///
    /// A streaming provider also calls it with an empty string for each piece that has
    /// no text (for example a piece of a tool call), so the stop button works while the
    /// model is writing tool calls. Appending `""` to the panel changes nothing.
    ///
    /// Returning `ControlFlow::Break(())` stops the reply (the stop button): the provider
    /// sends no more tokens and returns `Err(ProviderError::Cancelled)` with the usage and
    /// latency so far.
    ///
    /// A call can fail after some tokens were already streamed (for example the
    /// connection drops). Then `chat()` returns the error and the UI drops the partial
    /// message it was showing: only an `Ok` reply is complete.
    ///
    /// Every provider's reply goes through the same shared steps here, after `send`:
    /// tool call arguments are normalised (`normalise_tool_arguments`). Providers
    /// implement `send` and leave this method alone.
    fn chat(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        let mut response = self.send(request, on_token)?;
        for call in &mut response.tool_calls {
            call.arguments = normalise_tool_arguments(&call.arguments);
        }
        Ok(response)
    }

    /// The provider's own work: makes the call and returns the reply as received. Callers
    /// use `chat`, which adds the shared steps. Same contract as `chat`.
    fn send(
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
        let usage: Usage =
            serde_json::from_str(r#"{"input_tokens": 1, "output_tokens": 2}"#).unwrap();
        assert!(!usage.estimated);
    }

    #[test]
    fn user_with_image_has_text_then_image() {
        let msg = Message::user_with_image("Transcribe this.", "image/jpeg", "AAAA");
        assert_eq!(msg.content.len(), 2);
        assert!(matches!(msg.content[0], ContentPart::Text { .. }));
        assert!(matches!(msg.content[1], ContentPart::Image { .. }));
    }
}
