//! Traces of model calls (spec §9), metadata only, so they can be uploaded safely: never
//! text, names, paths, or an error's `Display`, which may quote the request.

use std::ops::ControlFlow;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::pricing::Pricing;
use crate::provider::{
    ChatRequest, ChatResponse, ContentPart, ErrorKind, Provider, ProviderError, error_kind,
};

/// A pipeline step that can make model calls (spec §7, §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Extract,
    Classify,
    Plan,
    Verify,
    /// The chat agent's model turns (spec §7.4).
    Agent,
}

impl Step {
    /// The name stored in SQLite and shown in spans.
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Extract => "extract",
            Step::Classify => "classify",
            Step::Plan => "plan",
            Step::Verify => "verify",
            Step::Agent => "agent",
        }
    }

    /// The reverse of `as_str`; `None` for a name this version does not know.
    pub fn from_name(name: &str) -> Option<Step> {
        serde_json::from_value(serde_json::Value::String(name.to_owned())).ok()
    }
}

/// A fresh random id (UUID v4, as text). Core makes every id itself, so no caller can put
/// a file name or path where an id goes, and ids stay unique after upload to the server.
fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// One model call's trace row. Ids are private to core, so no caller can put a path or
/// name where an id goes.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceRecord {
    /// This call's own id, made by core.
    pub(crate) call_id: String,
    /// The pipeline run this call belongs to, made by `TraceContext::new_run`.
    pub(crate) request_id: String,
    /// The id this call nests under: its step's id (`TraceContext::step_id`), which is
    /// in the same id space as `call_id`.
    pub(crate) parent_id: Option<String>,
    pub step: Step,
    /// From `Provider::name()`: `openai`, `mock` or `replay`.
    pub provider: String,
    pub model: String,
    pub prompt_version: Option<String>,
    /// `None` when the call failed before any usage was known (timeout, HTTP or network
    /// error, replay miss).
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    /// `None` when the tokens are unknown or the model has no price in `pricing.toml`.
    pub cost_usd: Option<f64>,
    /// True when the token counts are our estimate, not the provider's (a stopped stream).
    pub usage_estimated: bool,
    pub latency_ms: u64,
    pub ttft_ms: Option<u64>,
    /// A caller whose own serde or schema check fails sets this to `InvalidJson` before
    /// storing the record (see `provider::error_kind`).
    pub error_kind: ErrorKind,
    /// Only for `ProviderError::Http`: the status code. The server's message is never kept.
    pub http_status: Option<u16>,
    /// 0 primary, 1 retry, 2 secondary, 3 heuristic (spec §7 "Fallback chain").
    pub fallback_level: u8,
    pub app_version: String,
    pub os: String,
    /// Seconds since the Unix epoch.
    pub created_at: i64,
}

impl TraceRecord {
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn parent_id(&self) -> Option<&str> {
        self.parent_id.as_deref()
    }

    /// The `status` column: `ok`, `cancelled` (the user stopped it; dashboards leave it out
    /// of error rates) or `error`. Worked out from `error_kind` so the two always agree.
    pub fn status(&self) -> &'static str {
        match self.error_kind {
            ErrorKind::Ok => "ok",
            ErrorKind::Cancelled => "cancelled",
            _ => "error",
        }
    }
}

/// Where a call sits in the pipeline: its run, its step and its fallback level. Every id
/// in it is made by core; the fields are private so no caller can set one to free text.
#[derive(Debug, Clone)]
pub struct TraceContext {
    request_id: String,
    step_id: String,
    step: Step,
    fallback_level: u8,
}

impl TraceContext {
    /// Starts a new pipeline run at `step`, with a fresh run id and step id.
    pub fn new_run(step: Step) -> TraceContext {
        TraceContext {
            request_id: new_id(),
            step_id: new_id(),
            step,
            fallback_level: 0,
        }
    }

    /// The next step of the same run: same run id, a fresh step id, fallback level 0.
    pub fn next_step(&self, step: Step) -> TraceContext {
        TraceContext {
            request_id: self.request_id.clone(),
            step_id: new_id(),
            step,
            fallback_level: 0,
        }
    }

    /// The same step at another hop of the fallback chain: 0 primary, 1 retry,
    /// 2 secondary, 3 heuristic (spec §7).
    pub fn with_fallback_level(mut self, level: u8) -> TraceContext {
        // A level over 3 is a caller bug: fail loudly in tests, and in a release build
        // still keep the trace (the table only accepts 0–3).
        debug_assert!(level <= 3, "fallback_level must be 0-3, got {level}");
        self.fallback_level = level.min(3);
        self
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// The step's id: the `parent_id` of every model call made in this step.
    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    pub fn step(&self) -> Step {
        self.step
    }

    pub fn fallback_level(&self) -> u8 {
        self.fallback_level
    }

    /// The heuristic hop's row: no model, but fallback rates can then be read from traces
    /// alone (spec §7).
    pub fn heuristic_record(&self, latency_ms: u64) -> TraceRecord {
        TraceRecord {
            call_id: new_id(),
            request_id: self.request_id.clone(),
            parent_id: Some(self.step_id.clone()),
            step: self.step,
            provider: HEURISTIC.to_owned(),
            model: HEURISTIC.to_owned(),
            prompt_version: None,
            input_tokens: None,
            output_tokens: None,
            cost_usd: None,
            usage_estimated: false,
            latency_ms,
            ttft_ms: None,
            error_kind: ErrorKind::Ok,
            http_status: None,
            fallback_level: 3,
            app_version: crate::version().to_owned(),
            os: std::env::consts::OS.to_owned(),
            created_at: unix_seconds_now(),
        }
    }
}

/// Provider and model name of a heuristic hop's trace row.
pub const HEURISTIC: &str = "heuristic";

/// The filter every log subscriber (CLI, app) must use. rig logs a server's
/// error text at WARN, and that text may quote a document (spec §11).
pub fn log_filter() -> tracing_subscriber::filter::Targets {
    tracing_subscriber::filter::Targets::new()
        .with_default(tracing::Level::DEBUG)
        .with_target("rig_core", tracing::Level::ERROR)
}

/// Milliseconds since `started`, for a call's latency.
pub(crate) fn elapsed_ms(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// True for the 36-character hyphenated UUID core writes; `Uuid::parse_str` also takes
/// other forms, so the length is checked too.
pub(crate) fn is_uuid(id: &str) -> bool {
    id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()
}

/// A span around one pipeline step, so every call and log line inside nests under it.
/// Fields are metadata only.
pub fn step_span(context: &TraceContext) -> tracing::Span {
    tracing::info_span!(
        "step",
        step = context.step.as_str(),
        request_id = context.request_id.as_str(),
        step_id = context.step_id.as_str()
    )
}

/// One model call inside a `model_call` span. The record is returned, not stored, so the
/// caller can relabel it (e.g. `InvalidJson`) before `IndexDb::insert_trace`.
pub fn traced_chat(
    provider: &Provider,
    request: &ChatRequest,
    on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    context: &TraceContext,
    pricing: &Pricing,
) -> (Result<ChatResponse, ProviderError>, TraceRecord) {
    let call_id = new_id();
    let span = tracing::info_span!(
        "model_call",
        model = request.model.as_str(),
        fallback_level = context.fallback_level,
        call_id = call_id.as_str()
    );
    let _entered = span.enter();

    let started = Instant::now();
    let outcome = provider.chat(request, on_token);
    let measured_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let record = build_record(
        call_id,
        provider.name(),
        request,
        &outcome,
        context,
        pricing,
        measured_ms,
    );
    // Labels only: an error's text may quote the request, so it is never logged here.
    tracing::info!(
        error_kind = record.error_kind.as_str(),
        http_status = record.http_status,
        latency_ms = record.latency_ms,
        "model call finished"
    );
    (outcome, record)
}

/// The trace record for one call that was not sent through `traced_chat`: the agent's
/// turns, which rig sends. `measured_ms` is used when the outcome carries no latency.
pub(crate) fn call_record(
    provider_name: &str,
    request: &ChatRequest,
    outcome: &Result<ChatResponse, ProviderError>,
    context: &TraceContext,
    pricing: &Pricing,
    measured_ms: u64,
) -> TraceRecord {
    build_record(
        new_id(),
        provider_name,
        request,
        outcome,
        context,
        pricing,
        measured_ms,
    )
}

/// Builds the trace record for a finished call. `measured_ms` is our own wall time, used
/// when the outcome carries none (a failed call).
fn build_record(
    call_id: String,
    provider_name: &str,
    request: &ChatRequest,
    outcome: &Result<ChatResponse, ProviderError>,
    context: &TraceContext,
    pricing: &Pricing,
    measured_ms: u64,
) -> TraceRecord {
    let kind = error_kind(outcome, request.json_schema.is_some());

    // Usage, latency and time to first token, as far as the outcome knows them.
    let (usage, latency_ms, ttft_ms) = match outcome {
        Ok(response) => (Some(response.usage), response.latency_ms, response.ttft_ms),
        Err(ProviderError::Cancelled { usage, latency_ms }) => (Some(*usage), *latency_ms, None),
        Err(_) => (None, measured_ms, None),
    };
    let http_status = match outcome {
        Err(ProviderError::Http { status, .. }) => Some(*status),
        _ => None,
    };

    let images = count_images(request);
    let cost_usd = usage.and_then(|usage| {
        pricing.cost_usd(
            &request.model,
            usage.input_tokens,
            usage.output_tokens,
            images,
        )
    });

    TraceRecord {
        call_id,
        request_id: context.request_id.clone(),
        parent_id: Some(context.step_id.clone()),
        step: context.step,
        provider: provider_name.to_owned(),
        model: request.model.clone(),
        prompt_version: request.prompt_version.clone(),
        input_tokens: usage.map(|usage| usage.input_tokens),
        output_tokens: usage.map(|usage| usage.output_tokens),
        cost_usd,
        usage_estimated: usage.is_some_and(|usage| usage.estimated),
        latency_ms,
        ttft_ms,
        error_kind: kind,
        http_status,
        fallback_level: context.fallback_level,
        app_version: crate::version().to_owned(),
        os: std::env::consts::OS.to_owned(),
        created_at: unix_seconds_now(),
    }
}

/// How many images the request sends, for the per-image price.
fn count_images(request: &ChatRequest) -> u32 {
    let count = request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|part| matches!(part, ContentPart::Image { .. }))
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn unix_seconds_now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
        // A clock set before 1970: the trace still matters more than its timestamp.
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests;
