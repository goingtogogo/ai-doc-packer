//! Traces of model calls (spec §9): one `TraceRecord` per call, stored in the `traces`
//! table of the local SQLite database, plus `tracing` spans around each pipeline step so
//! logs and trace rows line up.
//!
//! Privacy: a trace holds metadata only. It never holds document text, names, paths or
//! filenames, so it can be uploaded later without leaking anything. That is why the record
//! is built from numbers, enums and config strings (provider, model, prompt version) and
//! never from a message or an error's text: `ProviderError::Http.message` is server text
//! that may quote the request, so only its status code is kept. The same goes for spans
//! and log events here: they carry the step, ids and labels, never an error's `Display`.

use std::ops::ControlFlow;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::pricing::Pricing;
use crate::provider::{
    ChatRequest, ChatResponse, ContentPart, ErrorKind, LlmProvider, ProviderError, error_kind,
};

/// A pipeline step that can make model calls (spec §7, §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Extract,
    Classify,
    Plan,
    Verify,
}

impl Step {
    /// The name stored in SQLite and shown in spans.
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Extract => "extract",
            Step::Classify => "classify",
            Step::Plan => "plan",
            Step::Verify => "verify",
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

/// One model call, as stored in the `traces` table (spec §9).
///
/// The three id fields are private to core (read them with `call_id()`, `request_id()`
/// and `parent_id()`): only `traced_chat` and `TraceContext` make records, so no caller can
/// put a file name or path where an id goes. `IndexDb::insert_trace` checks their shape too.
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
    /// From `LlmProvider::name()`, for example `nebius` or `mock`.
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

    /// The trace row for the heuristic hop (`fallback_level` 3). No model is called, but
    /// the hop still gets a row so fallback rates can be read from the traces alone
    /// (spec §7: "each hop is recorded in the trace"). Provider and model are both
    /// `heuristic`; there are no tokens, cost or prompt version.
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

/// True when `id` is a UUID in its usual 36-character form with hyphens, the only form
/// core writes. `Uuid::parse_str` alone also takes the braced, `urn:` and 32-character
/// forms, so the length is checked too.
pub(crate) fn is_uuid(id: &str) -> bool {
    id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()
}

/// A `tracing` span for one pipeline step. The caller enters it around the whole step
/// (spec §9), so every model call and log line inside nests under it. Fields are metadata
/// only (see the module docs).
pub fn step_span(context: &TraceContext) -> tracing::Span {
    tracing::info_span!(
        "step",
        step = context.step.as_str(),
        request_id = context.request_id.as_str(),
        step_id = context.step_id.as_str()
    )
}

/// Makes one model call inside a `model_call` span and builds its trace record. Call it
/// inside the step's `step_span`.
///
/// The record is returned, not stored, so the caller can relabel it (for example
/// `InvalidJson` after its own schema check) and then pass it to `IndexDb::insert_trace`.
pub fn traced_chat(
    provider: &dyn LlmProvider,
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
mod tests {
    use super::*;
    use crate::db::IndexDb;
    use crate::provider::{FinishReason, Message, MockProvider, MockStep, Usage};

    fn context(step: Step) -> TraceContext {
        TraceContext::new_run(step)
    }

    fn reply(content: &str, input: u32, output: u32) -> MockStep {
        MockStep::Reply(ChatResponse {
            content: content.into(),
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: input,
                output_tokens: output,
                estimated: false,
            },
            finish_reason: FinishReason::Stop,
            latency_ms: 42,
            ttft_ms: Some(7),
        })
    }

    fn call(step: MockStep, request: &ChatRequest) -> TraceRecord {
        let provider = MockProvider::new(vec![step]);
        let pricing = Pricing::bundled().unwrap();
        let (_, record) = traced_chat(
            &provider,
            request,
            &mut |_| ControlFlow::Continue(()),
            &context(Step::Classify),
            &pricing,
        );
        record
    }

    fn request() -> ChatRequest {
        let mut request =
            ChatRequest::new("MiniMaxAI/MiniMax-M3.1-Flash", vec![Message::user("hello")]);
        request.prompt_version = Some("classify-v1".into());
        request
    }

    #[test]
    fn step_names_round_trip() {
        for step in [Step::Extract, Step::Classify, Step::Plan, Step::Verify] {
            assert_eq!(Step::from_name(step.as_str()), Some(step));
        }
        assert_eq!(Step::from_name("nope"), None);
    }

    #[test]
    fn an_ok_call_records_usage_cost_and_timings() {
        let record = call(reply("hi", 1_000_000, 1_000_000), &request());
        assert_eq!(record.error_kind, ErrorKind::Ok);
        assert_eq!(record.status(), "ok");
        assert_eq!(record.provider, "mock");
        assert_eq!(record.model, "MiniMaxAI/MiniMax-M3.1-Flash");
        assert_eq!(record.prompt_version.as_deref(), Some("classify-v1"));
        assert_eq!(record.input_tokens, Some(1_000_000));
        assert_eq!(record.latency_ms, 42);
        assert_eq!(record.ttft_ms, Some(7));
        assert!(!record.usage_estimated);
        // $0.15 in + $0.60 out per 1M tokens.
        let cost = record.cost_usd.unwrap();
        assert!((cost - 0.75).abs() < 1e-9, "{cost}");
        assert_eq!(record.app_version, crate::version());
        assert_eq!(record.os, std::env::consts::OS);
    }

    #[test]
    fn an_http_error_keeps_the_status_and_no_tokens() {
        let step = MockStep::Http {
            status: 503,
            message: "busy".into(),
        };
        let record = call(step, &request());
        assert_eq!(record.error_kind, ErrorKind::Http5xx);
        assert_eq!(record.status(), "error");
        assert_eq!(record.http_status, Some(503));
        assert_eq!(record.input_tokens, None);
        assert_eq!(record.cost_usd, None);
    }

    #[test]
    fn a_timeout_has_no_http_status() {
        let record = call(MockStep::Timeout, &request());
        assert_eq!(record.error_kind, ErrorKind::Timeout);
        assert_eq!(record.http_status, None);
    }

    #[test]
    fn a_cut_off_reply_is_length() {
        let MockStep::Reply(mut response) = reply("{\"doc", 10, 10) else {
            unreachable!()
        };
        response.finish_reason = FinishReason::Length;
        let record = call(MockStep::Reply(response), &request());
        assert_eq!(record.error_kind, ErrorKind::Length);
    }

    #[test]
    fn a_stopped_call_is_cancelled_with_estimated_usage() {
        let provider = MockProvider::new(vec![reply("one two three", 100, 30)]);
        let pricing = Pricing::bundled().unwrap();
        let (outcome, record) = traced_chat(
            &provider,
            &request(),
            &mut |_| ControlFlow::Break(()),
            &context(Step::Plan),
            &pricing,
        );
        assert!(matches!(outcome, Err(ProviderError::Cancelled { .. })));
        assert_eq!(record.error_kind, ErrorKind::Cancelled);
        assert_eq!(record.status(), "cancelled");
        assert_eq!(record.step, Step::Plan);
        assert!(record.input_tokens.is_some());
        assert!(record.cost_usd.is_some());
        assert!(record.usage_estimated);
    }

    #[test]
    fn ids_are_made_by_core_and_calls_nest_under_their_step() {
        let run = context(Step::Classify);
        let next = run.next_step(Step::Plan);
        assert_eq!(next.request_id(), run.request_id());
        assert_ne!(next.step_id(), run.step_id());
        assert_ne!(context(Step::Classify).request_id(), run.request_id());
        // UUID v4 text: 36 characters, nothing a caller chose.
        assert_eq!(run.request_id().len(), 36);

        let provider = MockProvider::new(vec![reply("a", 1, 1), reply("b", 1, 1)]);
        let pricing = Pricing::bundled().unwrap();
        let mut ids = Vec::new();
        for _ in 0..2 {
            let (_, record) = traced_chat(
                &provider,
                &request(),
                &mut |_| ControlFlow::Continue(()),
                &next,
                &pricing,
            );
            assert_eq!(record.request_id, run.request_id());
            assert_eq!(record.parent_id.as_deref(), Some(next.step_id()));
            assert_eq!(record.step, Step::Plan);
            ids.push(record.call_id);
        }
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    #[should_panic(expected = "fallback_level must be 0-3")]
    fn a_fallback_level_over_3_is_a_caller_bug() {
        let _ = context(Step::Classify).with_fallback_level(9);
    }

    #[test]
    fn an_unpriced_model_has_tokens_but_no_cost() {
        let mut request = request();
        request.model = "someone/unpriced".into();
        let record = call(reply("hi", 10, 10), &request);
        assert_eq!(record.input_tokens, Some(10));
        assert_eq!(record.cost_usd, None);
    }

    #[test]
    fn images_in_the_request_are_counted() {
        let mut request = request();
        request
            .messages
            .push(Message::user_with_image("read this", "image/jpeg", "AAAA"));
        request
            .messages
            .push(Message::user_with_image("and this", "image/png", "BBBB"));
        assert_eq!(count_images(&request), 2);
    }

    #[test]
    fn records_round_trip_through_sqlite() {
        let db = IndexDb::open_in_memory().unwrap();
        // A stopped call: estimated usage, so a true usage_estimated is stored too.
        let provider = MockProvider::new(vec![reply("one two three", 100, 30)]);
        let pricing = Pricing::bundled().unwrap();
        let (_, stopped) = traced_chat(
            &provider,
            &request(),
            &mut |_| ControlFlow::Break(()),
            &context(Step::Plan),
            &pricing,
        );
        assert!(stopped.usage_estimated);
        db.insert_trace(&stopped).unwrap();

        let failed = call(
            MockStep::Http {
                status: 400,
                message: "bad".into(),
            },
            &request(),
        );
        db.insert_trace(&failed).unwrap();

        let stored = db.traces().unwrap();
        assert_eq!(stored.skipped, 0);
        assert_eq!(stored.traces, [stopped, failed]);
    }

    #[test]
    fn the_same_call_id_cannot_be_stored_twice() {
        let db = IndexDb::open_in_memory().unwrap();
        let record = call(reply("hi", 1, 1), &request());
        db.insert_trace(&record).unwrap();
        assert!(db.insert_trace(&record).is_err());
    }

    #[test]
    fn every_error_kind_can_be_stored_including_replay_miss() {
        let db = IndexDb::open_in_memory().unwrap();
        let mut record = call(reply("hi", 1, 1), &request());
        let mut kinds_stored = 0;
        for kind in [
            ErrorKind::Ok,
            ErrorKind::Timeout,
            ErrorKind::InvalidJson,
            ErrorKind::Length,
            ErrorKind::Http4xx,
            ErrorKind::Http5xx,
            ErrorKind::Network,
            ErrorKind::Cancelled,
            ErrorKind::ReplayMiss,
        ] {
            record.error_kind = kind;
            record.call_id = new_id();
            db.insert_trace(&record).unwrap();
            kinds_stored += 1;
        }
        let kinds: Vec<ErrorKind> = db
            .traces()
            .unwrap()
            .traces
            .into_iter()
            .map(|trace| trace.error_kind)
            .collect();
        assert_eq!(kinds.len(), kinds_stored);
        assert_eq!(kinds[8], ErrorKind::ReplayMiss);
    }

    #[test]
    fn the_heuristic_hop_gets_its_own_trace_row_at_level_3() {
        let run = context(Step::Classify);
        let record = run.clone().with_fallback_level(3).heuristic_record(2);
        assert!(is_uuid(record.call_id()));
        assert_eq!(record.request_id(), run.request_id());
        assert_eq!(record.parent_id(), Some(run.step_id()));
        assert_eq!(record.fallback_level, 3);
        assert_eq!(record.provider, HEURISTIC);
        assert_eq!(record.model, HEURISTIC);
        assert_eq!(record.error_kind, ErrorKind::Ok);
        assert_eq!((record.input_tokens, record.cost_usd), (None, None));
        assert_eq!(record.latency_ms, 2);
        let db = IndexDb::open_in_memory().unwrap();
        db.insert_trace(&record).unwrap();
        assert_eq!(db.traces().unwrap().traces, [record]);
    }

    #[test]
    fn only_the_hyphenated_uuid_form_counts_as_an_id() {
        let id = new_id();
        assert!(is_uuid(&id));
        assert!(!is_uuid(&id.replace('-', "")));
        assert!(!is_uuid(&format!("{{{id}}}")));
        assert!(!is_uuid(&format!("urn:uuid:{id}")));
        assert!(!is_uuid("/Users/alex/Documents/p60.pdf"));
    }

    #[test]
    fn insert_trace_refuses_an_id_that_is_not_a_uuid_and_never_quotes_it() {
        let db = IndexDb::open_in_memory().unwrap();
        let good = call(reply("hi", 1, 1), &request());
        let path = "/Users/alex/Documents/p60.pdf".to_string();

        let mut bad_call = good.clone();
        bad_call.call_id = path.clone();
        let mut bad_run = good.clone();
        bad_run.request_id = path.clone();
        let mut bad_parent = good.clone();
        bad_parent.parent_id = Some(path.clone());
        for (record, field) in [
            (bad_call, "call_id"),
            (bad_run, "request_id"),
            (bad_parent, "parent_id"),
        ] {
            let err = db.insert_trace(&record).unwrap_err();
            assert_eq!(err.to_string(), format!("trace {field} is not a UUID"));
            assert!(!err.to_string().contains("p60"));
        }
        assert!(db.traces().unwrap().traces.is_empty());

        // No parent is fine.
        let mut no_parent = good;
        no_parent.parent_id = None;
        db.insert_trace(&no_parent).unwrap();
    }

    #[test]
    fn a_replay_miss_is_traced_as_replay_miss() {
        // Built directly: the mock has no replay step, and the real replay provider is
        // tested in cassette.rs.
        let outcome = Err(ProviderError::ReplayMiss {
            cassette: "abc".into(),
            reason: "no cassette".into(),
        });
        let pricing = Pricing::bundled().unwrap();
        let record = build_record(
            new_id(),
            "replay",
            &request(),
            &outcome,
            &context(Step::Classify),
            &pricing,
            3,
        );
        assert_eq!(record.error_kind, ErrorKind::ReplayMiss);
        assert_eq!(record.status(), "error");
        assert_eq!(record.latency_ms, 3);
    }
}
