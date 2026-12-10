//! The OpenAI-compatible HTTP provider (spec §7 "Providers", ADR 0003): Nebius by default,
//! any base URL and key work.
//!
//! The HTTP side is the `async-openai` crate. We use its `byot` ("bring your own types")
//! calls: we build the request JSON ourselves and read the reply into our own small structs.
//! Two reasons:
//! - the crate's typed request has no slot for extra fields such as
//!   `chat_template_kwargs`, which the thinking models need (spec §7);
//! - the crate's `FinishReason` enum fails on values it does not know, and servers send
//!   others (for example vLLM's `abort`); ours keeps them as `FinishReason::Other`.
//!
//! The crate is async. This module owns a small single-thread tokio runtime and blocks on
//! it, so `chat()` stays a plain blocking call and no other core code sees async.
//!
//! Every call is streamed, so `on_token` gets text as it arrives and the stop button can
//! end a reply early. The request sends text, images (as base64 data URLs), tool
//! definitions, earlier tool calls and their answers, a budget, a JSON schema and extra
//! fields. Tool calls in the reply arrive in pieces and are put back together here.
//!
//! Privacy: request and reply bodies hold document text. The crate's `tracing` can't be
//! turned off (its API feature needs it), and two of its log lines print a body: one for a
//! 5xx answer, one for a body or stream event it fails to parse. `CheckedTransport` below
//! sees every answer first: error answers never reach the crate, and in an event stream
//! every event the crate parses is JSON, so those two lines can't run.

use std::fmt;
use std::future::Future;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_openai::Client;
use async_openai::config::OpenAIConfig;
use async_openai::error::{ApiError, ApiErrorResponse, OpenAIError};
use async_openai::middleware::{HttpRequestFactory, ReqwestService};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::config::DEFAULT_TIMEOUT_SECS;
use super::{
    ApiKey, ChatRequest, ChatResponse, ContentPart, FinishReason, LlmProvider, Message,
    ProviderError, Role, ToolCall, Usage,
};

/// Server error text longer than this is cut, so an HTML error page doesn't fill a trace.
const MAX_ERROR_MESSAGE_CHARS: usize = 300;

/// For usage estimates: a common rule of thumb for English text.
const CHARS_PER_TOKEN: usize = 4;

/// For usage estimates: what one image is guessed to cost in prompt tokens. The provider
/// spike measured ~240–320 per 642×378 image (`docs/spikes/provider.md`); a real document
/// photo is larger, so this is a floor for the owner to tune, not a measured cost.
const IMAGE_TOKENS_GUESS: u32 = 300;

/// A provider that talks to any OpenAI-compatible `/chat/completions` endpoint.
pub struct OpenAiProvider {
    base_url: String,
    client: Client<OpenAIConfig>,
    runtime: tokio::runtime::Runtime,
}

impl OpenAiProvider {
    /// A provider for `base_url` (the part before `/chat/completions`, for example
    /// `https://api.tokenfactory.nebius.com/v1`) using `key`.
    ///
    /// Fails only if the runtime can't start, which means the system is out of resources.
    pub fn new(base_url: &str, key: &ApiKey) -> Result<OpenAiProvider, std::io::Error> {
        // The crate adds `/chat/completions` to the base as-is, so a trailing slash would
        // make `//chat/completions`, which some servers answer with 404.
        let base_url = base_url.trim_end_matches('/').to_string();
        let config = OpenAIConfig::new()
            .with_api_base(base_url.clone())
            .with_api_key(key.secret())
            // `OpenAIConfig::new()` fills these from OPENAI_ORG_ID / OPENAI_PROJECT_ID and
            // sends them as headers. Cleared so an OpenAI account id never goes to another
            // provider such as Nebius.
            .with_org_id("")
            .with_project_id("");
        // One thread is enough: each `chat()` call waits for its own reply anyway.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(OpenAiProvider {
            base_url,
            // The default client retries 429 and 5xx itself (four requests in a row). Our
            // transport sends each request once, so the spec's own retry and fallback chain
            // decide (spec §7), and a long backoff can't turn a 429 into a timeout.
            client: Client::with_config(config).with_http_service(CheckedTransport::default()),
            runtime,
        })
    }

    /// Sends the request and reads the event stream to its end, passing text to
    /// `on_token` as it arrives.
    async fn read_stream(
        &self,
        body: Value,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
        started: Instant,
    ) -> Result<ChatResponse, ProviderError> {
        let mut stream = self
            .client
            .chat()
            .create_stream_byot::<Value, Value>(body)
            .await
            .map_err(map_error)?;

        let mut reply = StreamedReply::default();
        let mut ttft_ms = None;
        while let Some(chunk) = stream.next().await {
            let text = reply.add_chunk(chunk.map_err(map_error)?)?;
            if ttft_ms.is_none() && reply.has_output() {
                ttft_ms = Some(elapsed_ms(started));
            }
            // Called for every piece, even one with no text (a tool call piece passes ""),
            // so a reply that is only tool calls can still be stopped.
            if on_token(&text).is_break() {
                // Returning drops the stream, which closes the connection (see `chat`).
                return Err(ProviderError::Cancelled {
                    usage: reply.usage_or_estimate(request),
                    latency_ms: elapsed_ms(started),
                });
            }
        }

        // The crate ends the stream quietly both at `[DONE]` and when the connection
        // closes early, so a missing finish reason is how a cut-off stream shows.
        let Some(finish_reason) = reply.finish_reason.clone() else {
            return Err(ProviderError::Network(
                "the stream ended before the reply finished".to_string(),
            ));
        };
        let usage = reply.usage_or_estimate(request);
        // Tool arguments are normalised by `LlmProvider::chat`, the step every provider
        // shares, not here.
        Ok(ChatResponse {
            content: reply.content,
            tool_calls: reply.tool_calls,
            usage,
            finish_reason,
            latency_ms: elapsed_ms(started),
            ttft_ms,
        })
    }
}

// Written by hand so the API key inside the client config can never be printed.
impl fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl LlmProvider for OpenAiProvider {
    fn name(&self) -> &str {
        "openai"
    }

    /// Blocks until the reply has streamed in. Must not be called from inside an async
    /// runtime (tokio panics on a nested `block_on`); the app calls it from a background
    /// thread.
    fn send(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        // The server answers 400 when a tool call has no answer (spec §7.4). Caught here so
        // the bug shows without a network round trip; 400 because that is what it is.
        if let Some(id) = unanswered_tool_call(&request.messages) {
            return Err(ProviderError::Http {
                status: 400,
                message: format!("tool call '{id}' has no tool message answering it (not sent)"),
            });
        }
        let body = request_body(request);
        let timeout = Duration::from_secs(request.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS));
        let started = Instant::now();

        self.runtime.block_on(async {
            // The timeout covers the whole stream, not just the wait for the first byte.
            let outcome =
                tokio::time::timeout(timeout, self.read_stream(body, request, on_token, started))
                    .await;
            let_dropped_streams_close().await;
            match outcome {
                Ok(result) => result,
                Err(_elapsed) => Err(ProviderError::Timeout),
            }
        })
    }
}

/// By now the stream is dropped (finished, stopped or timed out). The crate reads it in a
/// task of its own, and on our single-thread runtime tasks only run inside `block_on`.
/// Yielding here lets that task see the drop and close the connection now. Otherwise the
/// connection stays open until the next call, and the server keeps writing (billed) tokens
/// after the user pressed stop.
async fn let_dropped_streams_close() {
    // One yield was enough in tests (`stopping_closes_the_connection...`); a few spare
    // ones cost nothing and cover a slower hand-off between the crate's and hyper's tasks.
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The id of the first assistant tool call that no later `Tool` message answers, if any.
fn unanswered_tool_call(messages: &[Message]) -> Option<&str> {
    for (position, message) in messages.iter().enumerate() {
        for call in &message.tool_calls {
            let answered = messages[position + 1..].iter().any(|later| {
                later.role == Role::Tool && later.tool_call_id.as_deref() == Some(&call.id)
            });
            if !answered {
                return Some(&call.id);
            }
        }
    }
    None
}

/// The JSON body for `/chat/completions`, in the shape the provider spike tested
/// (`spikes/provider/probe.sh`), streaming with usage in the last event included.
fn request_body(request: &ChatRequest) -> Value {
    // Extra fields go in first, so the fields set below always win: an `extra` entry can
    // add `chat_template_kwargs` or `temperature`, but can't replace the model or messages.
    let mut body: Map<String, Value> = request.extra.clone();
    body.insert("model".into(), json!(request.model));
    let messages: Vec<Value> = request.messages.iter().map(message_json).collect();
    body.insert("messages".into(), Value::Array(messages));
    body.insert("stream".into(), json!(true));
    // Without this a stream carries no token counts at all.
    body.insert("stream_options".into(), json!({"include_usage": true}));
    if let Some(max_tokens) = request.max_tokens {
        body.insert("max_tokens".into(), json!(max_tokens));
    }
    if let Some(schema) = &request.json_schema {
        body.insert(
            "response_format".into(),
            json!({
                "type": "json_schema",
                "json_schema": {"name": schema.name, "strict": true, "schema": schema.schema},
            }),
        );
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    },
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    Value::Object(body)
}

/// One message as the API expects it.
fn message_json(message: &Message) -> Value {
    let mut out = Map::new();
    out.insert("role".into(), json!(message.role));
    out.insert("content".into(), content_json(message));
    if !message.tool_calls.is_empty() {
        let calls: Vec<Value> = message
            .tool_calls
            .iter()
            .map(|call| {
                json!({
                    "id": call.id,
                    "type": "function",
                    "function": {"name": call.name, "arguments": call.arguments},
                })
            })
            .collect();
        out.insert("tool_calls".into(), Value::Array(calls));
    }
    if let Some(id) = &message.tool_call_id {
        out.insert("tool_call_id".into(), json!(id));
    }
    Value::Object(out)
}

/// A message's content: a plain string when it is only text (the shape every server
/// takes), a list of parts when it has an image.
fn content_json(message: &Message) -> Value {
    let has_image = message
        .content
        .iter()
        .any(|part| matches!(part, ContentPart::Image { .. }));
    if has_image {
        let parts: Vec<Value> = message
            .content
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => json!({"type": "text", "text": text}),
                ContentPart::Image {
                    mime_type,
                    data_base64,
                } => json!({
                    "type": "image_url",
                    "image_url": {"url": format!("data:{mime_type};base64,{data_base64}")},
                }),
            })
            .collect();
        return Value::Array(parts);
    }
    if message.content.is_empty() && !message.tool_calls.is_empty() {
        // A turn that is only tool calls: `null`, as OpenAI itself sends it. Some servers
        // reject an empty string here.
        return Value::Null;
    }
    let texts: Vec<&str> = message
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } => None,
        })
        .collect();
    json!(texts.join("\n"))
}

/// The parts of one stream event we use. Unknown fields are ignored, so extra fields a
/// server adds (for example `reasoning_content`) don't break parsing. Fields that servers
/// send as `null` are `Option`s.
#[derive(Deserialize)]
struct WireChunk {
    #[serde(default)]
    choices: Vec<WireChoice>,
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireChoice {
    delta: Option<WireDelta>,
    finish_reason: Option<FinishReason>,
}

#[derive(Deserialize)]
struct WireDelta {
    content: Option<String>,
    tool_calls: Option<Vec<WireToolCallDelta>>,
}

/// A piece of one tool call. The first piece carries the id and name; later pieces add
/// to the arguments. `index` says which call a piece belongs to when there are several.
#[derive(Deserialize)]
struct WireToolCallDelta {
    index: Option<usize>,
    id: Option<String>,
    function: Option<WireFunctionDelta>,
}

#[derive(Deserialize)]
struct WireFunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u32,
    #[serde(default)]
    completion_tokens: u32,
}

/// The reply so far, built up one stream event at a time.
#[derive(Default)]
struct StreamedReply {
    content: String,
    tool_calls: Vec<ToolCall>,
    /// Which wire `index` each entry of `tool_calls` came from, as (index, position)
    /// pairs. Servers number calls as they like (not always 0, 1, 2), so the index is
    /// looked up here rather than used as a position.
    slots: Vec<(usize, usize)>,
    usage: Option<Usage>,
    finish_reason: Option<FinishReason>,
}

impl StreamedReply {
    /// Adds one stream event and returns the new text it carried (often empty).
    fn add_chunk(&mut self, chunk: Value) -> Result<String, ProviderError> {
        if chunk.get(NOT_JSON_MARKER).is_some() {
            return Err(ProviderError::Network(NOT_JSON.to_string()));
        }
        // Some servers report a failure mid-stream as an event, after the 200 status.
        if chunk.get("error").is_some() {
            return Err(ProviderError::Network(format!(
                "the server reported an error mid-stream: {}",
                message_from_json(&chunk)
            )));
        }
        // The serde error is left out on purpose: its text can quote the event, which is
        // derived from document text and must not reach logs or traces.
        let wire: WireChunk = serde_json::from_value(chunk).map_err(|_| {
            ProviderError::Network("a stream event is not a chat completion chunk".to_string())
        })?;

        if let Some(usage) = wire.usage {
            self.usage = Some(Usage {
                input_tokens: usage.prompt_tokens,
                output_tokens: usage.completion_tokens,
                estimated: false,
            });
        }
        // We never ask for more than one choice. The last event, with the usage, has none.
        let Some(choice) = wire.choices.into_iter().next() else {
            return Ok(String::new());
        };
        let mut text = String::new();
        if let Some(delta) = choice.delta {
            if let Some(piece) = delta.content {
                self.content.push_str(&piece);
                text = piece;
            }
            for piece in delta.tool_calls.unwrap_or_default() {
                self.add_tool_call_piece(piece);
            }
        }
        if let Some(reason) = choice.finish_reason {
            self.finish_reason = Some(reason);
        }
        Ok(text)
    }

    fn add_tool_call_piece(&mut self, piece: WireToolCallDelta) {
        let slot = match piece.index {
            Some(index) => match self.slots.iter().find(|(seen, _)| *seen == index) {
                Some((_, position)) => *position,
                // An index we haven't seen starts a new call.
                None => {
                    self.slots.push((index, self.tool_calls.len()));
                    self.new_tool_call()
                }
            },
            // Some servers leave out `index`: a new id starts a new call, and a piece
            // without one continues the last call.
            None => match (&piece.id, self.tool_calls.last()) {
                (Some(id), Some(last)) if *id != last.id => self.new_tool_call(),
                (_, Some(_)) => self.tool_calls.len() - 1,
                (_, None) => self.new_tool_call(),
            },
        };
        let call = &mut self.tool_calls[slot];
        // Id and name are set once: some servers repeat them in every piece.
        if let Some(id) = piece.id
            && call.id.is_empty()
        {
            call.id = id;
        }
        if let Some(function) = piece.function {
            if let Some(name) = function.name
                && call.name.is_empty()
            {
                call.name = name;
            }
            if let Some(arguments) = function.arguments {
                call.arguments.push_str(&arguments);
            }
        }
    }

    /// Adds an empty tool call and returns its position.
    fn new_tool_call(&mut self) -> usize {
        self.tool_calls.push(ToolCall {
            id: String::new(),
            name: String::new(),
            arguments: String::new(),
        });
        self.tool_calls.len() - 1
    }

    /// True once any text or tool call has arrived: the moment `ttft_ms` measures.
    fn has_output(&self) -> bool {
        !self.content.is_empty() || !self.tool_calls.is_empty()
    }

    /// The usage the server sent, or our estimate if it sent none (a stopped stream, or a
    /// server that ignores `include_usage`).
    fn usage_or_estimate(&self, request: &ChatRequest) -> Usage {
        self.usage
            .unwrap_or_else(|| estimate_usage(request, &self.content, &self.tool_calls))
    }
}

/// A rough token count for a call the server sent no usage for, marked as estimated.
/// Counts everything that goes into the prompt (messages, tools, schema) and everything
/// streamed back so far.
fn estimate_usage(request: &ChatRequest, content: &str, tool_calls: &[ToolCall]) -> Usage {
    let mut input_chars = 0;
    let mut images: u32 = 0;
    for message in &request.messages {
        for part in &message.content {
            match part {
                ContentPart::Text { text } => input_chars += text.chars().count(),
                ContentPart::Image { .. } => images = images.saturating_add(1),
            }
        }
        input_chars += tool_call_chars(&message.tool_calls);
    }
    for tool in &request.tools {
        input_chars += tool.name.chars().count()
            + tool.description.chars().count()
            + tool.parameters.to_string().chars().count();
    }
    if let Some(schema) = &request.json_schema {
        input_chars += schema.schema.to_string().chars().count();
    }
    let output_chars = content.chars().count() + tool_call_chars(tool_calls);
    Usage {
        input_tokens: tokens_for(input_chars)
            .saturating_add(images.saturating_mul(IMAGE_TOKENS_GUESS)),
        output_tokens: tokens_for(output_chars),
        estimated: true,
    }
}

fn tool_call_chars(calls: &[ToolCall]) -> usize {
    calls
        .iter()
        .map(|call| call.name.chars().count() + call.arguments.chars().count())
        .sum()
}

fn tokens_for(chars: usize) -> u32 {
    u32::try_from(chars.div_ceil(CHARS_PER_TOKEN)).unwrap_or(u32::MAX)
}

/// What we say about a stream event that is not JSON.
const NOT_JSON: &str = "the server's answer is not JSON";

/// What we say about a 2xx answer that is not an event stream.
const NOT_EVENT_STREAM: &str = "the server's answer is not an event stream";

/// `EventFilter` puts this key in place of an event that is not JSON.
const NOT_JSON_MARKER: &str = "aidm_not_json";
const NOT_JSON_EVENT: &[u8] = b"data: {\"aidm_not_json\": true}";

/// The HTTP transport we give the crate: the plain one (no retries), plus a check on every
/// answer before the crate sees it.
///
/// - Any non-2xx answer becomes `OpenAIError::ApiError` with its status here, whatever the
///   body looks like. Left to the crate, a 4xx whose body is not `{"error": {...}}` loses
///   its status and would be traced as `network`.
/// - A 2xx answer that is not an event stream becomes an error here, without its body.
/// - A 2xx event stream passes through `EventFilter`, as it arrives, so the crate never
///   parses an event that isn't JSON.
///
/// Either way the crate never parses or logs a body it can't read (see the module notes).
#[derive(Clone, Default)]
struct CheckedTransport {
    inner: ReqwestService,
}

impl tower::Service<HttpRequestFactory> for CheckedTransport {
    type Response = reqwest::Response;
    type Error = OpenAIError;
    type Future = Pin<Box<dyn Future<Output = Result<reqwest::Response, OpenAIError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), OpenAIError>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: HttpRequestFactory) -> Self::Future {
        let sent = self.inner.call(request);
        Box::pin(async move {
            let response = sent.await?;
            let status = response.status();

            if !status.is_success() {
                let body = response.bytes().await?;
                return Err(OpenAIError::ApiError(ApiErrorResponse {
                    status_code: status,
                    api_error: ApiError {
                        message: error_message(&body),
                        ..ApiError::default()
                    },
                }));
            }
            if !is_event_stream(response.headers()) {
                return Err(OpenAIError::InvalidArgument(NOT_EVENT_STREAM.to_string()));
            }

            // Hand the crate the same answer, with its body read through the filter.
            let headers = response.headers().clone();
            let mut checked =
                http::Response::new(reqwest::Body::wrap_stream(checked_events(response)));
            *checked.status_mut() = status;
            *checked.headers_mut() = headers;
            Ok(reqwest::Response::from(checked))
        })
    }
}

fn is_event_stream(headers: &http::HeaderMap) -> bool {
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

/// The response body, passed through an `EventFilter` piece by piece.
fn checked_events(
    response: reqwest::Response,
) -> impl Stream<Item = Result<Vec<u8>, reqwest::Error>> + Send + 'static {
    let start = Some((Box::pin(response.bytes_stream()), EventFilter::default()));
    futures_util::stream::unfold(start, |state| async move {
        let (mut body, mut filter) = state?;
        match body.next().await {
            Some(Ok(bytes)) => Some((Ok(filter.push(&bytes)), Some((body, filter)))),
            Some(Err(error)) => Some((Err(error), None)),
            // The end: let out whatever is left, then stop.
            None => Some((Ok(filter.finish()), None)),
        }
    })
}

/// Rewrites a server-sent event stream so that every event's data is JSON or `[DONE]`.
/// An event whose data is anything else is replaced, whole, by `NOT_JSON_EVENT`, so its
/// text never reaches the crate's parser (or its log line).
///
/// Events end at a blank line and may arrive split across network reads, so incomplete
/// text waits in `pending` until the rest comes.
#[derive(Default)]
struct EventFilter {
    pending: Vec<u8>,
}

impl EventFilter {
    /// Takes the next bytes and returns the events they completed, checked.
    fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        // CR is dropped so `\r\n` line ends look like `\n`. JSON never needs a raw CR.
        self.pending
            .extend(bytes.iter().copied().filter(|byte| *byte != b'\r'));
        let mut out = Vec::new();
        while let Some(end) = self.pending.windows(2).position(|pair| pair == b"\n\n") {
            let event: Vec<u8> = self.pending.drain(..end + 2).collect();
            out.extend(checked_event(&event[..end]));
            out.extend_from_slice(b"\n\n");
        }
        out
    }

    /// The stream ended: checks whatever is left as one last event.
    fn finish(&mut self) -> Vec<u8> {
        let rest = std::mem::take(&mut self.pending);
        let rest = rest.trim_ascii_end();
        if rest.is_empty() {
            return Vec::new();
        }
        let mut out = checked_event(rest);
        out.extend_from_slice(b"\n\n");
        out
    }
}

/// One event (its lines, without the blank line that ends it), or `NOT_JSON_EVENT` in its
/// place if its data is not JSON.
fn checked_event(event: &[u8]) -> Vec<u8> {
    let mut data_lines: Vec<&[u8]> = Vec::new();
    for line in event.split(|byte| *byte == b'\n') {
        if let Some(rest) = line.strip_prefix(b"data:") {
            data_lines.push(rest.strip_prefix(b" ").unwrap_or(rest));
        }
    }
    // Comments (`: keep-alive`) and events without data are never parsed by the crate.
    if data_lines.is_empty() {
        return event.to_vec();
    }
    // An event's data lines are joined with newlines, as the SSE format says.
    let data = data_lines.join(&b'\n');
    if data == b"[DONE]" || serde_json::from_slice::<Value>(&data).is_ok() {
        event.to_vec()
    } else {
        NOT_JSON_EVENT.to_vec()
    }
}

/// The readable part of an error answer, in the shapes servers use: OpenAI's
/// `{"error": {"message": ...}}`, `{"error": "..."}`, FastAPI/vLLM's `{"detail": ...}`, a
/// top-level `{"message": ...}`, or plain text.
fn error_message(body: &[u8]) -> String {
    match serde_json::from_slice::<Value>(body) {
        Ok(value) => message_from_json(&value),
        Err(_) => shorten(String::from_utf8_lossy(body).trim()),
    }
}

/// The readable part of an error in JSON (see `error_message`).
fn message_from_json(value: &Value) -> String {
    let message = match (&value["error"], &value["detail"]) {
        (Value::Object(error), _) => error.get("message").and_then(Value::as_str),
        (Value::String(error), _) => Some(error.as_str()),
        (_, Value::String(detail)) => Some(detail.as_str()),
        // FastAPI validation errors: a list of `{"msg": ..., "input": ...}`. Only `msg` is
        // kept, because `input` echoes the request, which holds document text.
        (_, Value::Array(details)) => {
            let msgs: Vec<&str> = details.iter().filter_map(|d| d["msg"].as_str()).collect();
            return shorten(&msgs.join("; "));
        }
        _ => value["message"].as_str(),
    };
    // A JSON body in an unknown shape is not shown: it may echo the request.
    shorten(message.unwrap_or("no error message"))
}

/// Turns the crate's error into ours, so `error_kind()` can label it (spec §9). Every HTTP
/// status arrives as `ApiError` (see `CheckedTransport`), so `network` is left for answers
/// that never came or can't be read.
fn map_error(error: OpenAIError) -> ProviderError {
    match error {
        OpenAIError::ApiError(response) => ProviderError::Http {
            status: response.status_code.as_u16(),
            message: response.api_error.message,
        },
        OpenAIError::Reqwest(e) if e.is_timeout() => ProviderError::Timeout,
        OpenAIError::InvalidArgument(message) if message == NOT_EVENT_STREAM => {
            ProviderError::Network(message)
        }
        // The connection broke mid-stream, or the stream is not valid SSE. The crate's
        // text is left out: it can quote the stream.
        OpenAIError::StreamError(_) => {
            ProviderError::Network("the event stream broke off or could not be read".to_string())
        }
        // Not expected after `CheckedTransport`; the body is still left out if it happens.
        OpenAIError::JSONDeserialize(..) => ProviderError::Network(NOT_JSON.to_string()),
        other => ProviderError::Network(other.to_string()),
    }
}

fn shorten(message: &str) -> String {
    if message.chars().count() <= MAX_ERROR_MESSAGE_CHARS {
        return message.to_string();
    }
    let cut: String = message.chars().take(MAX_ERROR_MESSAGE_CHARS).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{ErrorKind, JsonSchema, ModelRole, ProviderConfig, ToolDef, error_kind};
    use mockito::{Matcher, Mock, Server, ServerGuard};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    const PATH: &str = "/v1/chat/completions";

    fn key() -> ApiKey {
        ApiKey::new("test-key-not-real").unwrap()
    }

    fn provider(server: &ServerGuard) -> OpenAiProvider {
        OpenAiProvider::new(&format!("{}/v1", server.url()), &key()).unwrap()
    }

    fn request() -> ChatRequest {
        let mut request = ChatRequest::new("test-model", vec![Message::user("hi")]);
        request.timeout_secs = Some(5);
        request
    }

    /// One stream event with a delta for the first choice.
    fn chunk(delta: Value, finish_reason: Option<&str>) -> Value {
        json!({
            "id": "c1",
            "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
        })
    }

    /// The last event before `[DONE]`: no choices, only usage.
    fn usage_chunk() -> Value {
        json!({
            "id": "c1",
            "object": "chat.completion.chunk",
            "choices": [],
            "usage": {"prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15},
        })
    }

    /// Events as a server-sent event stream, ended by `[DONE]`.
    fn sse(events: &[Value]) -> String {
        let mut body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
        body.push_str("data: [DONE]\n\n");
        body
    }

    /// A streamed text reply: `content` word by word, then the finish reason and usage.
    fn completion(content: &str, finish_reason: &str) -> String {
        let mut events = vec![chunk(json!({"role": "assistant", "content": ""}), None)];
        for word in content.split_inclusive(' ') {
            events.push(chunk(json!({"content": word}), None));
        }
        events.push(chunk(json!({}), Some(finish_reason)));
        events.push(usage_chunk());
        sse(&events)
    }

    /// A mock that answers with `body` as an event stream.
    fn stream_mock(server: &mut ServerGuard, body: &str) -> Mock {
        server
            .mock("POST", PATH)
            .with_header("content-type", "text/event-stream")
            .with_body(body)
            .create()
    }

    fn chat(
        provider: &OpenAiProvider,
        request: &ChatRequest,
    ) -> Result<ChatResponse, ProviderError> {
        provider.chat(request, &mut |_| ControlFlow::Continue(()))
    }

    /// Sends `request` to a mock that streams `body`.
    fn chat_with_stream(request: &ChatRequest, body: &str) -> Result<ChatResponse, ProviderError> {
        let mut server = Server::new();
        stream_mock(&mut server, body);
        chat(&provider(&server), request)
    }

    #[test]
    fn a_reply_streams_text_then_carries_usage_and_finish_reason() {
        let mut server = Server::new();
        let mock = server
            .mock("POST", PATH)
            .match_header("authorization", "Bearer test-key-not-real")
            .match_header("openai-organization", Matcher::Missing)
            .match_header("openai-project", Matcher::Missing)
            .with_header("content-type", "text/event-stream")
            .with_body(completion("hello there", "stop"))
            .create();

        let mut tokens = Vec::new();
        let mut calls = 0;
        let reply = provider(&server)
            .chat(&request(), &mut |token| {
                calls += 1;
                if !token.is_empty() {
                    tokens.push(token.to_string());
                }
                ControlFlow::Continue(())
            })
            .unwrap();

        mock.assert();
        assert_eq!(tokens, vec!["hello ".to_string(), "there".to_string()]);
        // Also called for the pieces with no text (role, finish, usage), so stop works
        // on any of them.
        assert_eq!(calls, 5);
        assert_eq!(reply.content, "hello there");
        assert_eq!(reply.finish_reason, FinishReason::Stop);
        assert_eq!(
            reply.usage,
            Usage {
                input_tokens: 12,
                output_tokens: 3,
                estimated: false,
            }
        );
        let ttft = reply.ttft_ms.unwrap();
        assert!(ttft <= reply.latency_ms);
    }

    #[test]
    fn the_request_carries_model_budget_schema_and_extra_fields() {
        let mut server = Server::new();
        let config = ProviderConfig::from_toml(
            "[classify]\nmodel = \"m\"\n[classify.extra.chat_template_kwargs]\nenable_thinking = false\n",
        )
        .unwrap();
        let mut request = config
            .role(ModelRole::Classify)
            .request(vec![Message::system("be brief"), Message::user("classify")]);
        request.json_schema = Some(JsonSchema {
            name: "classification".into(),
            schema: json!({"type": "object"}),
        });
        let mock = server
            .mock("POST", PATH)
            .match_body(Matcher::Json(json!({
                "model": "m",
                "messages": [
                    {"role": "system", "content": "be brief"},
                    {"role": "user", "content": "classify"},
                ],
                "stream": true,
                "stream_options": {"include_usage": true},
                "max_tokens": 4000,
                "response_format": {
                    "type": "json_schema",
                    "json_schema": {
                        "name": "classification",
                        "strict": true,
                        "schema": {"type": "object"},
                    },
                },
                "chat_template_kwargs": {"enable_thinking": false},
            })))
            .with_header("content-type", "text/event-stream")
            .with_body(completion("{}", "stop"))
            .create();

        chat(&provider(&server), &request).unwrap();
        mock.assert();
    }

    #[test]
    fn the_prompt_version_is_never_sent() {
        // It is a cassette key and trace field, not an API field.
        let mut request = request();
        request.prompt_version = Some("classify-v1".into());
        let body = request_body(&request);
        assert!(body.get("prompt_version").is_none());
        assert!(!body.to_string().contains("classify-v1"));
    }

    #[test]
    fn the_cassette_scope_is_never_sent() {
        // It is only a cassette key part; the planner's is derived from the owner name.
        let mut request = request();
        request.cassette_scope = Some("scope-hash-123".into());
        let body = request_body(&request);
        assert!(body.get("cassette_scope").is_none());
        assert!(!body.to_string().contains("scope-hash-123"));
    }

    #[test]
    fn extra_fields_cannot_replace_the_model_messages_or_streaming() {
        let mut request = request();
        request.extra.insert("model".into(), json!("other"));
        request.extra.insert("messages".into(), json!([]));
        request.extra.insert("stream".into(), json!(false));
        request.extra.insert("temperature".into(), json!(0));
        let body = request_body(&request);
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(body["stream"], true);
        assert_eq!(body["temperature"], 0);
        // No tools asked for, so none sent.
        assert!(body.get("tools").is_none());
    }

    #[test]
    fn tools_are_sent_as_functions() {
        let mut request = request();
        request.tools = vec![ToolDef {
            name: "search_index".into(),
            description: "Find documents".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }];
        let body = request_body(&request);
        assert_eq!(
            body["tools"],
            json!([{
                "type": "function",
                "function": {
                    "name": "search_index",
                    "description": "Find documents",
                    "parameters": {"type": "object", "properties": {}},
                },
            }])
        );
    }

    #[test]
    fn an_image_is_sent_as_a_base64_data_url() {
        let request = ChatRequest::new(
            "m",
            vec![Message::user_with_image(
                "Transcribe.",
                "image/jpeg",
                "AAAA",
            )],
        );
        let body = request_body(&request);
        assert_eq!(
            body["messages"][0],
            json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": "Transcribe."},
                    {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AAAA"}},
                ],
            })
        );
    }

    #[test]
    fn parallel_tool_calls_are_put_together_from_pieces() {
        // Two calls streamed interleaved, arguments split mid-token, the name repeated in
        // a later piece (some servers do that), and loose doc type names.
        let events = [
            chunk(
                json!({"role": "assistant", "tool_calls": [
                    {"index": 0, "id": "call_a", "type": "function",
                     "function": {"name": "search_index", "arguments": ""}},
                ]}),
                None,
            ),
            chunk(
                json!({"tool_calls": [
                    {"index": 0, "function": {"arguments": "{\"doc_types\": [\"P6"}},
                    {"index": 1, "id": "call_b", "type": "function",
                     "function": {"name": "get_document", "arguments": "{\"id\""}},
                ]}),
                None,
            ),
            chunk(
                json!({"tool_calls": [
                    {"index": 0, "function": {"name": "search_index", "arguments": "0\"]}"}},
                    {"index": 1, "function": {"arguments": ": 7}"}},
                ]}),
                None,
            ),
            chunk(json!({}), Some("tool_calls")),
            usage_chunk(),
        ];
        let reply = chat_with_stream(&request(), &sse(&events)).unwrap();

        assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
        assert_eq!(reply.content, "");
        assert!(reply.ttft_ms.is_some());
        assert_eq!(reply.tool_calls.len(), 2);
        let (a, b) = (&reply.tool_calls[0], &reply.tool_calls[1]);
        assert_eq!((a.id.as_str(), a.name.as_str()), ("call_a", "search_index"));
        assert_eq!(a.arguments, r#"{"doc_types":["p60"]}"#);
        assert_eq!((b.id.as_str(), b.name.as_str()), ("call_b", "get_document"));
        assert_eq!(b.arguments, r#"{"id": 7}"#);
    }

    #[test]
    fn tool_call_indexes_need_not_start_at_zero_or_be_consecutive() {
        let events = [
            chunk(
                json!({"tool_calls": [
                    {"index": 1, "id": "a", "function": {"name": "x", "arguments": "{\"id\":"}},
                    {"index": 3, "id": "b", "function": {"name": "y", "arguments": "{\"id\":"}},
                ]}),
                None,
            ),
            chunk(
                json!({"tool_calls": [
                    {"index": 3, "function": {"arguments": " 2}"}},
                    {"index": 1, "function": {"arguments": " 1}"}},
                ]}),
                Some("tool_calls"),
            ),
        ];
        let reply = chat_with_stream(&request(), &sse(&events)).unwrap();
        let calls: Vec<(&str, &str, &str)> = reply
            .tool_calls
            .iter()
            .map(|c| (c.id.as_str(), c.name.as_str(), c.arguments.as_str()))
            .collect();
        assert_eq!(
            calls,
            vec![("a", "x", r#"{"id": 1}"#), ("b", "y", r#"{"id": 2}"#)]
        );
    }

    #[test]
    fn a_reply_of_only_tool_calls_can_be_stopped() {
        let tool_piece = chunk(
            json!({"tool_calls": [
                {"index": 0, "id": "a", "function": {"name": "search_index", "arguments": "{"}},
            ]}),
            None,
        );
        let (base_url, closed) = stalling_server(tool_piece.to_string());
        let provider = OpenAiProvider::new(&base_url, &key()).unwrap();

        let mut seen = Vec::new();
        let outcome = provider.chat(&request(), &mut |token| {
            seen.push(token.to_string());
            ControlFlow::Break(())
        });

        assert_eq!(seen, vec![String::new()]);
        let Err(ProviderError::Cancelled { usage, .. }) = outcome else {
            panic!("expected Cancelled, got {outcome:?}");
        };
        // "search_index" and "{" streamed so far: 13 characters, 4 tokens.
        assert_eq!(usage.output_tokens, 4);
        assert!(usage.estimated);
        assert!(
            closed.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the connection was left open after the stop"
        );
    }

    #[test]
    fn tool_call_pieces_without_an_index_follow_their_id() {
        let events = [
            chunk(
                json!({"tool_calls": [{"id": "a", "function": {"name": "x", "arguments": "{"}}]}),
                None,
            ),
            chunk(
                json!({"tool_calls": [{"function": {"arguments": "}"}}]}),
                None,
            ),
            chunk(
                json!({"tool_calls": [{"id": "b", "function": {"name": "y", "arguments": "{}"}}]}),
                Some("tool_calls"),
            ),
        ];
        let reply = chat_with_stream(&request(), &sse(&events)).unwrap();
        let ids: Vec<(&str, &str)> = reply
            .tool_calls
            .iter()
            .map(|c| (c.id.as_str(), c.arguments.as_str()))
            .collect();
        assert_eq!(ids, vec![("a", "{}"), ("b", "{}")]);
    }

    #[test]
    fn every_parallel_tool_call_is_answered_in_the_next_request() {
        let calls = vec![
            ToolCall {
                id: "call_a".into(),
                name: "search_index".into(),
                arguments: "{}".into(),
            },
            ToolCall {
                id: "call_b".into(),
                name: "get_document".into(),
                arguments: r#"{"id": 7}"#.into(),
            },
        ];
        let request = ChatRequest::new(
            "m",
            vec![
                Message::user("build the pack"),
                Message::assistant("", calls),
                Message::tool_result("call_a", "[]"),
                Message::tool_result("call_b", "{}"),
            ],
        );
        let mut server = Server::new();
        let mock = server
            .mock("POST", PATH)
            .match_body(Matcher::PartialJson(json!({"messages": [
                {"role": "user", "content": "build the pack"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_a", "type": "function",
                     "function": {"name": "search_index", "arguments": "{}"}},
                    {"id": "call_b", "type": "function",
                     "function": {"name": "get_document", "arguments": "{\"id\": 7}"}},
                ]},
                {"role": "tool", "tool_call_id": "call_a", "content": "[]"},
                {"role": "tool", "tool_call_id": "call_b", "content": "{}"},
            ]})))
            .with_header("content-type", "text/event-stream")
            .with_body(completion("done", "stop"))
            .create();

        chat(&provider(&server), &request).unwrap();
        mock.assert();
    }

    #[test]
    fn a_tool_call_without_an_answer_is_refused_before_sending() {
        let call = ToolCall {
            id: "call_b".into(),
            name: "get_document".into(),
            arguments: "{}".into(),
        };
        let request = ChatRequest::new(
            "m",
            vec![
                Message::user("go"),
                Message::assistant("", vec![call]),
                Message::tool_result("call_a", "[]"),
            ],
        );
        let mut server = Server::new();
        let mock = server.mock("POST", PATH).expect(0).create();
        let outcome = chat(&provider(&server), &request);
        mock.assert();
        let Err(ProviderError::Http { status, message }) = outcome else {
            panic!("expected HTTP 400, got {outcome:?}");
        };
        assert_eq!(status, 400);
        assert!(message.contains("call_b"), "{message}");
    }

    #[test]
    fn a_reply_without_usage_gets_an_estimate() {
        // A server that ignores `include_usage`.
        let events = [
            chunk(json!({"content": "abcdefgh"}), None),
            chunk(json!({}), Some("stop")),
        ];
        let reply = chat_with_stream(&request(), &sse(&events)).unwrap();
        assert_eq!(
            reply.usage,
            Usage {
                // "hi" is 2 characters: rounded up to one token.
                input_tokens: 1,
                output_tokens: 2,
                estimated: true,
            }
        );
    }

    #[test]
    fn estimates_count_images_tools_and_tool_calls() {
        let mut request = ChatRequest::new(
            "m",
            vec![Message::user_with_image("abcd", "image/png", "AAAA")],
        );
        request.tools = vec![ToolDef {
            name: "t".into(),
            description: "abc".into(),
            parameters: json!({}),
        }];
        let call = ToolCall {
            id: "c".into(),
            name: "t".into(),
            arguments: "{}".into(),
        };
        let usage = estimate_usage(&request, "", &[call]);
        // "abcd" (4) + tool "t" "abc" "{}" (6) = 10 chars, 3 tokens, plus one image.
        assert_eq!(usage.input_tokens, 3 + IMAGE_TOKENS_GUESS);
        // "t" + "{}" = 3 chars, 1 token.
        assert_eq!(usage.output_tokens, 1);
        assert!(usage.estimated);
    }

    #[test]
    fn a_trailing_slash_on_the_base_url_is_ignored() {
        let mut server = Server::new();
        let mock = stream_mock(&mut server, &completion("ok", "stop"));
        let provider = OpenAiProvider::new(&format!("{}/v1/", server.url()), &key()).unwrap();
        chat(&provider, &request()).unwrap();
        mock.assert();
    }

    #[test]
    fn a_cut_off_reply_is_labelled_length() {
        let outcome = chat_with_stream(&request(), &completion(r#"{"doc_type": "p6"#, "length"));
        assert_eq!(
            outcome.as_ref().unwrap().finish_reason,
            FinishReason::Length
        );
        assert_eq!(error_kind(&outcome, true), ErrorKind::Length);
    }

    #[test]
    fn an_unknown_finish_reason_is_kept() {
        let reply = chat_with_stream(&request(), &completion("", "content_filter")).unwrap();
        assert_eq!(
            reply.finish_reason,
            FinishReason::Other("content_filter".into())
        );
    }

    #[test]
    fn crlf_line_ends_are_read() {
        let body = completion("hello", "stop").replace('\n', "\r\n");
        let reply = chat_with_stream(&request(), &body).unwrap();
        assert_eq!(reply.content, "hello");
    }

    #[test]
    fn a_stream_that_ends_before_finishing_is_network() {
        // No finish reason and no `[DONE]`: the connection closed mid-reply.
        let body = format!("data: {}\n\n", chunk(json!({"content": "half a"}), None));
        let outcome = chat_with_stream(&request(), &body);
        assert_eq!(error_kind(&outcome, false), ErrorKind::Network);
    }

    #[test]
    fn an_event_that_is_not_json_is_network_without_its_text() {
        let body = "data: SECRET document text\n\n";
        let outcome = chat_with_stream(&request(), body);
        assert_eq!(outcome, Err(ProviderError::Network(NOT_JSON.to_string())));
    }

    #[test]
    fn an_event_in_the_wrong_shape_is_network_without_its_text() {
        let body = sse(&[json!({"choices": "SECRET document text"})]);
        let outcome = chat_with_stream(&request(), &body);
        let Err(ProviderError::Network(message)) = outcome else {
            panic!("expected Network, got {outcome:?}");
        };
        assert!(!message.contains("SECRET"), "{message}");
    }

    #[test]
    fn an_error_event_mid_stream_is_network_with_its_message() {
        let body = sse(&[
            chunk(json!({"content": "hel"}), None),
            json!({"error": {"message": "model overloaded", "code": 503}}),
        ]);
        let outcome = chat_with_stream(&request(), &body);
        assert_eq!(
            outcome,
            Err(ProviderError::Network(
                "the server reported an error mid-stream: model overloaded".into()
            ))
        );
    }

    #[test]
    fn a_2xx_that_is_not_an_event_stream_is_network_without_the_body() {
        let mut server = Server::new();
        server
            .mock("POST", PATH)
            .with_header("content-type", "application/json")
            .with_body(r#"{"choices": "SECRET document text"}"#)
            .create();
        let outcome = chat(&provider(&server), &request());
        assert_eq!(
            outcome,
            Err(ProviderError::Network(NOT_EVENT_STREAM.to_string()))
        );
    }

    #[test]
    fn a_4xx_with_a_json_error_is_http_4xx() {
        let mut server = Server::new();
        server
            .mock("POST", PATH)
            .with_status(400)
            .with_body(r#"{"error": {"message": "bad schema", "type": "invalid_request_error"}}"#)
            .create();
        let outcome = chat(&provider(&server), &request());
        assert_eq!(
            outcome,
            Err(ProviderError::Http {
                status: 400,
                message: "bad schema".into()
            })
        );
        assert_eq!(error_kind(&outcome, false), ErrorKind::Http4xx);
    }

    #[test]
    fn a_rate_limit_is_http_4xx_and_not_retried() {
        // A hidden retry would double the spec's own retry, and a long backoff could
        // turn a 429 into a `timeout` in the trace.
        let mut server = Server::new();
        let mock = server
            .mock("POST", PATH)
            .with_status(429)
            .with_body(r#"{"error": {"message": "slow down", "type": "rate_limit_error"}}"#)
            .expect(1)
            .create();
        let outcome = chat(&provider(&server), &request());
        mock.assert();
        assert_eq!(error_kind(&outcome, false), ErrorKind::Http4xx);
    }

    /// Sends one request to a mock that answers `status` with `body`.
    fn answer(status: usize, body: &str) -> Result<ChatResponse, ProviderError> {
        let mut server = Server::new();
        server
            .mock("POST", PATH)
            .with_status(status)
            .with_body(body)
            .create();
        chat(&provider(&server), &request())
    }

    fn http(status: u16, message: &str) -> Result<ChatResponse, ProviderError> {
        Err(ProviderError::Http {
            status,
            message: message.into(),
        })
    }

    #[test]
    fn every_4xx_body_shape_keeps_its_status() {
        assert_eq!(answer(404, "not found"), http(404, "not found"));
        assert_eq!(
            answer(401, r#"{"detail": "invalid key"}"#),
            http(401, "invalid key")
        );
        assert_eq!(
            answer(403, r#"{"error": "forbidden"}"#),
            http(403, "forbidden")
        );
        assert_eq!(
            answer(400, r#"{"message": "bad model"}"#),
            http(400, "bad model")
        );
        assert_eq!(answer(400, ""), http(400, ""));
        assert_eq!(
            error_kind(&answer(404, "<html>nope</html>"), false),
            ErrorKind::Http4xx
        );
    }

    #[test]
    fn every_5xx_body_shape_keeps_its_status() {
        assert_eq!(
            answer(500, r#"{"error": {"message": "boom"}}"#),
            http(500, "boom")
        );
        assert_eq!(
            answer(503, r#"{"detail": "overloaded"}"#),
            http(503, "overloaded")
        );
        assert_eq!(
            error_kind(&answer(504, "<html>gateway</html>"), false),
            ErrorKind::Http5xx
        );
    }

    #[test]
    fn validation_errors_keep_the_reason_but_not_the_echoed_input() {
        let body = json!({"detail": [
            {"msg": "field required", "input": "SECRET document text"},
            {"msg": "too long", "input": "SECRET again"},
        ]})
        .to_string();
        assert_eq!(answer(422, &body), http(422, "field required; too long"));
    }

    #[test]
    fn a_json_error_in_an_unknown_shape_is_not_shown() {
        let body = r#"{"oops": "SECRET document text"}"#;
        assert_eq!(answer(400, body), http(400, "no error message"));
    }

    #[test]
    fn a_5xx_is_http_5xx_with_a_short_message() {
        let mut server = Server::new();
        // `expect(1)`: the client must not retry on its own; the fallback chain decides.
        let mock = server
            .mock("POST", PATH)
            .with_status(502)
            .with_body("x".repeat(1000))
            .expect(1)
            .create();
        let outcome = chat(&provider(&server), &request());
        mock.assert();
        assert_eq!(error_kind(&outcome, false), ErrorKind::Http5xx);
        let Err(ProviderError::Http { status, message }) = outcome else {
            panic!("expected an HTTP error");
        };
        assert_eq!(status, 502);
        assert_eq!(message.chars().count(), MAX_ERROR_MESSAGE_CHARS + 1);
    }

    #[test]
    fn a_closed_port_is_network() {
        // Bind to get a free port, then close it so nothing listens there.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let provider = OpenAiProvider::new(&format!("http://127.0.0.1:{port}/v1"), &key()).unwrap();
        let outcome = chat(&provider, &request());
        assert_eq!(error_kind(&outcome, false), ErrorKind::Network);
    }

    #[test]
    fn a_server_that_never_answers_times_out() {
        // The OS accepts the connection into the listener's backlog, but nobody ever
        // reads the request or writes a reply.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let provider = OpenAiProvider::new(&format!("http://127.0.0.1:{port}/v1"), &key()).unwrap();
        let mut request = request();
        request.timeout_secs = Some(1);

        let started = Instant::now();
        let outcome = chat(&provider, &request);
        assert_eq!(outcome, Err(ProviderError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// A one-request server that sends event-stream headers and `first_event`, then goes
    /// quiet with the connection open, like a model that is still thinking. The receiver
    /// gets a message when the client closes the connection.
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
            stalling_server(chunk(json!({"content": "hello"}), None).to_string());
        let provider = OpenAiProvider::new(&base_url, &key()).unwrap();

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
                estimated: true,
            }
        );
        assert_eq!(
            error_kind(
                &Err(ProviderError::Cancelled {
                    usage,
                    latency_ms: 0
                }),
                false
            ),
            ErrorKind::Cancelled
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
            stalling_server(chunk(json!({"content": "hel"}), None).to_string());
        let provider = OpenAiProvider::new(&base_url, &key()).unwrap();
        let mut request = request();
        request.timeout_secs = Some(1);

        let started = Instant::now();
        let outcome = chat(&provider, &request);
        assert_eq!(outcome, Err(ProviderError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            closed.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the connection was left open after the timeout"
        );
    }

    #[test]
    fn the_event_filter_joins_events_split_across_reads() {
        let mut filter = EventFilter::default();
        let mut out = filter.push(b"data: {\"a\":");
        assert!(out.is_empty(), "an incomplete event must wait");
        out.extend(filter.push(b" 1}\r\n\r\ndata: [DO"));
        out.extend(filter.push(b"NE]\r\n\r\n"));
        out.extend(filter.finish());
        assert_eq!(out, b"data: {\"a\": 1}\n\ndata: [DONE]\n\n");
    }

    #[test]
    fn the_event_filter_replaces_only_events_that_are_not_json() {
        let mut filter = EventFilter::default();
        let out = filter
            .push(b": keep-alive\n\ndata: SECRET\n\ndata: {\"a\":\ndata: 1}\n\nevent: ping\n\n");
        let expected = [
            b": keep-alive\n\n".as_slice(),
            NOT_JSON_EVENT,
            b"\n\n",
            // Data split over two lines is joined before the check.
            b"data: {\"a\":\ndata: 1}\n\n",
            b"event: ping\n\n",
        ]
        .concat();
        assert_eq!(out, expected);
    }

    #[test]
    fn the_event_filter_checks_an_unfinished_last_event() {
        let mut filter = EventFilter::default();
        assert!(filter.push(b"data: SECRET cut off").is_empty());
        assert_eq!(filter.finish(), [NOT_JSON_EVENT, b"\n\n"].concat());
        assert!(filter.finish().is_empty());
    }

    #[test]
    fn debug_output_never_shows_the_key() {
        let provider = OpenAiProvider::new("http://127.0.0.1:1/v1", &key()).unwrap();
        let printed = format!("{provider:?}");
        assert!(!printed.contains("test-key-not-real"), "{printed}");
        assert!(printed.contains("127.0.0.1:1"), "{printed}");
    }
}
