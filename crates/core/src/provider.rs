//! Model calls (spec §7, ADR 0007). `Provider::chat` blocks on purpose: core has no async,
//! so each rig call runs on a small runtime of its own.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::types::DocType;

pub mod cassette;
mod client;
pub mod config;
pub mod key;
pub mod mock;
#[cfg(test)]
pub(crate) mod old_wire;
mod transport;

pub use cassette::{CassetteError, CassetteKey, RecordingProvider, ReplayDefaults, ReplayProvider};
pub use client::{AfterReply, BeforeSend, ErrorProbe, Provider};
pub(crate) use client::{chat_response, map_error};
pub use config::{ConfigError, ModelRole, ProviderConfig, RoleConfig};
pub use key::{ApiKey, KeyError, KeySource, KeychainKeySource};
pub use mock::{MockProvider, MockRole, MockStep};
pub(crate) use transport::CallTag;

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
    /// The arguments as the JSON text the model wrote. `Provider::chat` passes them through
    /// `normalise_tool_arguments` first, so `doc_type` values arrive in their snake_case form.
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
    /// Full model id, for example `MiniMaxAI/MiniMax-M3`.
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
    /// The prompt file's version id, e.g. `classify-v1`. Never sent: it goes into the
    /// cassette key (spec §10) and the trace (spec §9).
    #[serde(default)]
    pub prompt_version: Option<String>,
    /// Splits cassettes of identical requests from different runs (e.g. two owners of one
    /// pack). Never sent; `None` keeps the key as it was before scopes.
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
    /// Any other value, e.g. `content_filter`. `untagged` so it reads and writes as the plain
    /// string the server sent.
    #[serde(untagged)]
    Other(String),
}

/// Token counts for one call. Cost is worked out later from `pricing.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// Our own guess, not the provider's (a stopped stream ends before usage arrives), so
    /// dashboards can tell guessed cost from billed cost.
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
    /// Any non-2xx status. A server may quote the request in `message`, so it must never be
    /// logged or stored: traces keep only `error_kind` and `status` (spec §9).
    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },
    /// No usable HTTP answer (DNS, a broken stream, an unreadable body). Apart from `Http` so
    /// Wi-Fi off is not traced as a server fault.
    #[error("network error: {0}")]
    Network(String),
    /// The user stopped the reply. Carries the (usually estimated) usage so far, since those
    /// tokens are billed. Never retried or sent down the fallback chain.
    #[error("cancelled by the user")]
    Cancelled { usage: Usage, latency_ms: u64 },
    /// Replay found no usable cassette (spec §10). Its own kind so replay never shows a made-up
    /// HTTP error. `cassette` is the key hash, never a path.
    #[error("replay: {reason} for cassette {cassette}")]
    ReplayMiss { cassette: String, reason: String },
}

impl ProviderError {
    /// Plain words for a 4xx answer to a call to `model`, safe to show: never the server's
    /// text, which may quote the request. `None` for any other error.
    pub fn refusal_text(&self, model: &str) -> Option<String> {
        let ProviderError::Http { status, .. } = self else {
            return None;
        };
        match status {
            401 | 403 => Some("The provider rejected the API key.".to_string()),
            404 => Some(format!(
                "The model {model} isn't available at the provider. Pick another in Settings."
            )),
            429 => Some("Too many requests. Try again in a minute.".to_string()),
            400..=499 => Some(format!("The provider refused the request ({status}).")),
            _ => None,
        }
    }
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

/// Labels a call's outcome for its trace. Only parse errors count as `invalid_json`: a
/// caller whose schema check fails labels that itself. A cut-off reply is `length`.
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

/// `value` with keys sorted at every depth, for JSON sent to a model: serde_json's
/// `preserve_order` (on in the app's build) would change the cassette key.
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

/// Rewrites `doc_type(s)` values at any depth to snake_case (`"Bank Statement"` →
/// `"bank_statement"`): models write them loosely, rules match exactly.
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

#[cfg(test)]
mod tests;
