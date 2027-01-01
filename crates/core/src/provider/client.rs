//! One model call through rig's OpenAI-compatible client (ADR 0007). Each call has its own
//! runtime, so a stopped reply closes its connection; content is never recorded in spans.

use std::fmt;
use std::future::Future;
use std::ops::ControlFlow;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rig_core::completion::{CompletionRequest, CompletionResponse, FinishReason as RigFinish};
use rig_core::providers::openai::OpenAIConfig;
use rig_core::streaming::{Item, PartKind, StreamEvent};
use serde_json::Value;

use super::cassette::{RecordingProvider, ReplayProvider};
use super::config::{DEFAULT_TIMEOUT_SECS, is_on_this_mac};
use super::mock::MockProvider;
use super::transport::{CallTag, CallTransport, Transport};
use super::{
    ApiKey, ChatRequest, ChatResponse, ContentPart, FinishReason, ProviderError, ToolCall, Usage,
    normalise_tool_arguments,
};
use crate::telemetry::elapsed_ms;

mod errors;
use errors::error_detail;
pub(crate) use errors::map_error;

mod request;
use request::{rig_request, unanswered_tool_call};

/// For usage estimates: a common rule of thumb for English text.
const CHARS_PER_TOKEN: usize = 4;

/// Guessed prompt tokens per image, for usage estimates: a floor from the provider spike
/// (~240–320 for a small image), for the owner to tune.
const IMAGE_TOKENS_GUESS: u32 = 300;

/// Asked before each call; `false` stops it as cancelled with nothing sent. The app uses
/// it to hold every call until the user has seen the first-run notice (spec §11).
pub type BeforeSend = Arc<dyn Fn() -> bool + Send + Sync>;

/// `true` once the user has pressed Stop. Asked before a call is sent and while its reply
/// is awaited, so a stalled call ends too.
pub type StopCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// How often a call waiting for its reply asks the `StopCheck`.
const STOP_POLL: Duration = Duration::from_millis(100);

/// Told the usage and latency (ms) of every reply. Also told of every sent call the user
/// stopped, with estimated usage and no latency. For the app's status bar.
pub type AfterCall = Arc<dyn Fn(&ChatRequest, Usage, Option<u64>) + Send + Sync>;

/// Told the HTTP status and the server's own error text when a call fails. Only for the
/// owner's live probe: that text may quote the request, so it must never reach logs or traces.
/// The API key is already hidden in it.
pub type ErrorProbe = Arc<dyn Fn(&str) + Send + Sync>;

/// Sends model calls through rig. Cheap to clone: clones share the mock script, the
/// cassette folder and the hooks.
#[derive(Clone)]
pub struct Provider {
    name: String,
    base_url: String,
    /// Empty for the mock and replay, which never send it anywhere.
    key: String,
    transport: Transport,
    before_send: Option<BeforeSend>,
    stop_check: Option<StopCheck>,
    after_call: Option<AfterCall>,
    error_probe: Option<ErrorProbe>,
}

// Written by hand so the API key can never be printed.
impl fmt::Debug for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Provider")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Provider {
    /// The live provider for `base_url` (the part before `/chat/completions`, for example
    /// `https://api.tokenfactory.nebius.com/v1`).
    pub fn live(base_url: &str, key: &ApiKey) -> Provider {
        Provider {
            // Kept from before rig, so trace rows stay comparable on the dashboard.
            name: "openai".to_string(),
            // rig adds `/chat/completions`; a trailing slash would make `//chat/...`.
            base_url: base_url.trim_end_matches('/').to_string(),
            key: key.secret().to_string(),
            transport: Transport::Live,
            before_send: None,
            stop_check: None,
            after_call: None,
            error_probe: None,
        }
    }

    /// Scripted replies, no network. What tests and CI use.
    pub fn mock(mock: &MockProvider) -> Provider {
        Provider::offline("mock", Transport::Mock(mock.clone()))
    }

    /// Recorded replies from a cassette folder, no network (spec §10).
    pub fn replay(replay: &ReplayProvider) -> Provider {
        Provider::offline("replay", Transport::Replay(replay.clone()))
    }

    /// `inner`'s calls, each whole reply saved as a cassette. Keeps `inner`'s name: the
    /// trace should say who really answered.
    pub fn recording(recording: &RecordingProvider) -> Provider {
        let mut provider = recording.inner_provider().clone();
        provider.transport = Transport::Record(recording.clone());
        provider
    }

    fn offline(name: &str, transport: Transport) -> Provider {
        Provider {
            name: name.to_string(),
            base_url: "http://offline.invalid/v1".to_string(),
            key: String::new(),
            transport,
            before_send: None,
            stop_check: None,
            after_call: None,
            error_probe: None,
        }
    }

    /// rig's model for `model`, sending through our transport. Build it inside the runtime
    /// that uses it: its pooled connections close with that runtime.
    pub(crate) fn rig_model(
        &self,
        model: &str,
        tag: CallTag,
    ) -> Result<RigChatModel, ProviderError> {
        // A client of its own, not rig's shared one, for the reason above.
        let mut live = rig_reqwest::reqwest::Client::builder()
            .redirect(rig_reqwest::reqwest::redirect::Policy::none());
        // The Mac's proxy settings would send the documents out of this computer.
        if is_on_this_mac(&self.base_url) {
            live = live.no_proxy();
        }
        let live = live
            .build()
            .map_err(|_| ProviderError::Network("cannot start the HTTP client".to_string()))?;
        let transport = CallTransport {
            transport: self.transport.clone(),
            live: live.into(),
            tag,
        };
        Ok(OpenAIConfig::new(self.key.clone())
            .with_base_url(self.base_url.clone())
            .connect(transport)
            .chat(model.to_string()))
    }

    /// Asked before each call; `false` means the call must not be sent.
    pub(crate) fn may_send(&self) -> bool {
        let allowed = self
            .before_send
            .as_ref()
            .is_none_or(|before_send| before_send());
        // Stop is asked second: it may be pressed while `before_send` waits for the user.
        allowed && !self.is_stopped()
    }

    /// Tells the `with_after_call` hook how a sent call ended. A failed call has no usage,
    /// so it is not told.
    pub(crate) fn tell_after_call(
        &self,
        request: &ChatRequest,
        outcome: &Result<ChatResponse, ProviderError>,
    ) {
        let Some(after_call) = &self.after_call else {
            return;
        };
        match outcome {
            Ok(reply) => after_call(request, reply.usage, Some(reply.latency_ms)),
            Err(ProviderError::Cancelled { usage, .. }) => after_call(request, *usage, None),
            Err(_) => {}
        }
    }

    pub(crate) fn transport(&self) -> &Transport {
        &self.transport
    }

    /// The same provider, asking `hook` before each call.
    pub fn with_before_send(mut self, hook: BeforeSend) -> Provider {
        self.before_send = Some(hook);
        self
    }

    /// The same provider, ending its calls as cancelled once `check` says Stop was pressed.
    /// An earlier check still counts: the model on this Mac brings one of its own.
    pub fn with_stop_check(mut self, check: StopCheck) -> Provider {
        self.stop_check = Some(match self.stop_check.take() {
            Some(earlier) => Arc::new(move || earlier() || check()),
            None => check,
        });
        self
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stop_check.as_ref().is_some_and(|check| check())
    }

    /// `work`'s result, or `None` as soon as Stop is pressed.
    pub(crate) async fn unless_stopped<F: Future>(&self, work: F) -> Option<F::Output> {
        run_unless_stopped(|| self.is_stopped(), work).await
    }

    /// Sleeps for `pause`, or until Stop is pressed.
    pub(crate) fn sleep_unless_stopped(&self, pause: Duration) {
        let started = Instant::now();
        while !self.is_stopped() {
            let left = pause.saturating_sub(started.elapsed());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(left.min(STOP_POLL));
        }
    }

    /// The same provider, telling `hook` about each reply and each stopped call.
    pub fn with_after_call(mut self, hook: AfterCall) -> Provider {
        self.after_call = Some(hook);
        self
    }

    /// The same provider, telling `hook` what the server said when a call fails.
    pub fn with_error_probe(mut self, hook: ErrorProbe) -> Provider {
        self.error_probe = Some(hook);
        self
    }

    /// The provider's name for traces: `openai`, `mock` or `replay`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Blocking: never call it inside an async runtime. `on_token` gets `""` for tool-call
    /// pieces, so the stop button works while tools are written.
    pub fn chat(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        if !self.may_send() {
            return Err(ProviderError::Cancelled {
                usage: Usage::default(),
                latency_ms: 0,
            });
        }
        // The server answers 400 when a tool call has no answer (spec §7.4). Caught here so
        // the bug shows without a network round trip.
        if let Some(id) = unanswered_tool_call(&request.messages) {
            return Err(ProviderError::Http {
                status: 400,
                message: format!("tool call '{id}' has no tool message answering it (not sent)"),
            });
        }
        if let Transport::Mock(mock) = &self.transport {
            mock.log_request(request);
        }
        let rig_request = rig_request(request)?;
        let mut outcome = self.send(request, rig_request, on_token);
        if let Ok(response) = &mut outcome {
            for call in &mut response.tool_calls {
                call.arguments = normalise_tool_arguments(&call.arguments);
            }
        }
        self.tell_after_call(request, &outcome);
        outcome
    }

    fn send(
        &self,
        request: &ChatRequest,
        rig_request: CompletionRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| ProviderError::Network("cannot start the model call".to_string()))?;
        let tag = CallTag {
            prompt_version: request.prompt_version.clone(),
            scope: request.cassette_scope.clone(),
        };
        let model = self.rig_model(&request.model, tag)?;
        let timeout = Duration::from_secs(request.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS));
        let started = Instant::now();

        run_to_end(runtime, async {
            // The timeout covers the whole stream, not just the wait for the first byte.
            let reading = read_stream(self, &model, rig_request, request, on_token, started);
            match tokio::time::timeout(timeout, reading).await {
                Ok(result) => result,
                Err(_elapsed) => Err(ProviderError::Timeout),
            }
        })
    }
}

/// `work`'s result, or `None` as soon as `is_stopped` says so. Waits in short steps, so a
/// stop is noticed while the server sends nothing.
pub(crate) async fn run_unless_stopped<F: Future>(
    is_stopped: impl Fn() -> bool,
    work: F,
) -> Option<F::Output> {
    let mut work = pin!(work);
    while !is_stopped() {
        if let Ok(done) = tokio::time::timeout(STOP_POLL, &mut work).await {
            return Some(done);
        }
    }
    None
}

/// Runs one call and returns as soon as it ends. Dropping the runtime instead would wait for
/// a name lookup that is still going, which can take seconds on a bad network.
pub(crate) fn run_to_end<F: Future>(runtime: tokio::runtime::Runtime, call: F) -> F::Output {
    let result = runtime.block_on(call);
    runtime.shutdown_background();
    result
}

/// rig's Chat Completions model, as every call of ours uses it.
pub(crate) type RigChatModel = rig_core::Model<rig_core::providers::openai::wire::Chat>;

/// Reads the reply's events to the end, passing text to `on_token` as it arrives.
async fn read_stream(
    provider: &Provider,
    model: &RigChatModel,
    rig_request: CompletionRequest,
    request: &ChatRequest,
    on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    started: Instant,
) -> Result<ChatResponse, ProviderError> {
    let map_error = |error: rig_core::ProviderError| {
        if let Some(probe) = &provider.error_probe {
            probe(&error_detail(&error, &provider.key));
        }
        map_error(error)
    };
    let mut stream = model.stream(rig_request).map_err(map_error)?;
    let mut text = String::new();
    let mut ttft_ms = None;
    // Returning this drops the stream, and the runtime with it closes the connection.
    let cancelled = |text: &str| {
        Err(ProviderError::Cancelled {
            usage: estimate_usage(request, text, &[]),
            latency_ms: elapsed_ms(started),
        })
    };
    loop {
        let Some(next) = provider.unless_stopped(stream.next()).await else {
            return cancelled(&text);
        };
        let Some(item) = next else { break };
        let piece = match item.map_err(map_error)? {
            Item::Event(StreamEvent::Text { text, .. }) => text,
            // A tool call has no text, but the stop button must still work while it streams.
            Item::Event(StreamEvent::Start {
                kind: PartKind::ToolCall,
                ..
            })
            | Item::Event(StreamEvent::Arguments { .. }) => String::new(),
            _ => continue,
        };
        if ttft_ms.is_none() {
            ttft_ms = Some(elapsed_ms(started));
        }
        text.push_str(&piece);
        if on_token(&piece).is_break() {
            return cancelled(&text);
        }
    }
    let reply = stream.finish().await.map_err(map_error)?;
    chat_response(&reply, request, elapsed_ms(started), ttft_ms)
}

pub(crate) fn chat_response(
    reply: &CompletionResponse,
    request: &ChatRequest,
    latency_ms: u64,
    ttft_ms: Option<u64>,
) -> Result<ChatResponse, ProviderError> {
    let finish_reason = match reply.finish_reason() {
        Some(RigFinish::Stop) => FinishReason::Stop,
        Some(RigFinish::Length) => FinishReason::Length,
        Some(RigFinish::ToolCalls) => FinishReason::ToolCalls,
        Some(RigFinish::ContentFilter) => FinishReason::Other("content_filter".to_string()),
        Some(RigFinish::Other(other)) => FinishReason::Other(other),
        Some(other) => FinishReason::Other(format!("{other:?}").to_lowercase()),
        None => {
            return Err(ProviderError::Network(
                "the stream ended before the reply finished".to_string(),
            ));
        }
    };
    let content = reply.text();
    let tool_calls: Vec<ToolCall> = reply
        .tool_calls()
        .map(|call| ToolCall {
            id: call.id.wire().into_owned(),
            name: call.function.name.as_str().to_string(),
            // rig keeps arguments that are not a JSON object as text; the planner reads them.
            arguments: match &call.function.invalid_arguments {
                Some(raw) => raw.clone(),
                None => Value::Object(call.function.arguments.clone()).to_string(),
            },
        })
        .collect();
    let usage = match (reply.usage.input_tokens, reply.usage.output_tokens) {
        (Some(input), Some(output)) => Usage {
            input_tokens: u32::try_from(input).unwrap_or(u32::MAX),
            output_tokens: u32::try_from(output).unwrap_or(u32::MAX),
            estimated: false,
        },
        // A server that ignores `include_usage`: our own guess, marked as such.
        _ => estimate_usage(request, &content, &tool_calls),
    };
    Ok(ChatResponse {
        content,
        tool_calls,
        usage,
        finish_reason,
        latency_ms,
        ttft_ms,
    })
}

/// A rough token count for a call the server sent no usage for, marked as estimated.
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

pub(crate) fn tokens_for(chars: usize) -> u32 {
    u32::try_from(chars.div_ceil(CHARS_PER_TOKEN)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests;
