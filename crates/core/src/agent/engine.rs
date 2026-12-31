//! One agent run on rig's loop: we set the limits, stream text and trace every turn. No
//! retry or fallback model (spec §7): a failed turn ends the run.

use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rig_agent::AgentBuilder;
use rig_agent::agent::{
    AgentHook, CompletionCallAction, CompletionCallEvent, DispatchAction, DispatchEvent,
    HookContext, MultiTurnStreamItem, OutcomeAction, OutcomeEvent,
};
use rig_agent::completion::PromptError;
use rig_agent::run::{InvalidToolCallAction, InvalidToolCallContext, InvalidToolCallReason};
use rig_core::completion::{CompletionRequest, CompletionResponse};
use rig_core::effect::{Answered, EffectKind};
use rig_core::error::{ErrorKind as RigErrorKind, ErrorReport};
use rig_core::message::Message;
use rig_core::streaming::{Item, PartKind, StreamEvent};

use crate::db::{DbError, IndexDb};
use crate::pricing::Pricing;
use crate::provider::{
    CallTag, ChatRequest, ErrorKind, Provider, ProviderError, RoleConfig, Usage, chat_response,
    map_error, tokens_for,
};
use crate::telemetry::{TraceContext, call_record, elapsed_ms, step_span};

/// The most model turns one user message may take (spec §7.4). Counts turns, not tools.
pub const MAX_TURNS: usize = 10;

/// Why a run gave no answer. Messages are fixed text: a provider error, whose HTTP text
/// may quote the request, is only the `source`.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("the agent run was cancelled by the user")]
    Cancelled,
    /// A `--replay` run had no cassette for an agent turn: the cassettes are stale.
    #[error("replay has no cassette for an agent call")]
    ReplayMiss(#[source] ProviderError),
    #[error("the agent model call failed ({kind})")]
    Provider {
        kind: ErrorKind,
        #[source]
        source: ProviderError,
    },
    #[error("the agent model reply was cut off at max_tokens")]
    CutOff,
    #[error("the agent did not finish within {MAX_TURNS} model turns")]
    TurnLimit,
    /// A pack request ended without a valid `propose_pack`.
    #[error("the agent finished without proposing a plan")]
    NoPlan,
    /// rig ended the run for a reason of its own. Its text is not kept: it may quote the
    /// model's reply.
    #[error("the agent loop stopped ({0})")]
    Loop(&'static str),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// What a run tells its caller as it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentEvent<'a> {
    /// A piece of the model's text. Empty while a tool call streams.
    Text(&'a str),
    /// The model called this tool (spec §6: each tool call is shown as a step).
    ToolCall(&'a str),
    /// The text so far had a wrong date: hide it, a corrected answer follows.
    TakeBack,
}

/// What one run needs from the caller.
pub(crate) struct Engine<'a> {
    pub provider: &'a Provider,
    /// The plan role's config: the agent's model, budget, timeout and extra fields.
    pub role: &'a RoleConfig,
    pub pricing: &'a Pricing,
    /// Where the trace rows go.
    pub db: &'a IndexDb,
    pub trace: &'a TraceContext,
    pub prompt: &'a str,
    pub prompt_version: &'a str,
    /// Part of every cassette key of the run (see `CallTag`).
    pub scope: Option<String>,
}

/// What a run gave back.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Finished {
    /// The model's last text: its answer to the user.
    pub text: String,
    pub turns: usize,
}

/// One model turn as the hook saw it.
struct Turn {
    started: Instant,
    ttft_ms: Option<u64>,
    latency_ms: u64,
    /// What was sent and how much the model wrote, to estimate a stopped turn's usage.
    request: Option<Arc<CompletionRequest>>,
    written_chars: usize,
    outcome: Option<Result<Arc<CompletionResponse>, ErrorReport>>,
}

type Turns = Arc<Mutex<Vec<Turn>>>;

fn lock(turns: &Turns) -> std::sync::MutexGuard<'_, Vec<Turn>> {
    turns
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Notes each turn's start, request and answer for its trace row. Holds a turn the user has
/// not yet agreed to send, and sends none after Stop (the provider's `may_send`).
struct TraceHook {
    provider: Provider,
    turns: Turns,
}

impl AgentHook for TraceHook {
    async fn on_completion_call(
        &self,
        _ctx: &HookContext,
        _event: CompletionCallEvent<'_>,
    ) -> CompletionCallAction {
        if !self.provider.may_send() {
            return CompletionCallAction::stop("not sent");
        }
        lock(&self.turns).push(Turn {
            started: Instant::now(),
            ttft_ms: None,
            latency_ms: 0,
            request: None,
            written_chars: 0,
            outcome: None,
        });
        CompletionCallAction::continue_run()
    }

    async fn on_dispatch(&self, _ctx: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        if let EffectKind::Completion { request, .. } = event.kind
            && let Some(turn) = lock(&self.turns).last_mut()
        {
            turn.request = Some(request.clone());
        }
        DispatchAction::proceed()
    }

    async fn on_outcome(&self, _ctx: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        if !matches!(event.kind, EffectKind::Completion { .. }) {
            return OutcomeAction::proceed();
        }
        let mut turns = lock(&self.turns);
        if let Some(turn) = turns.last_mut() {
            turn.latency_ms = elapsed_ms(turn.started);
            turn.outcome = Some(match event.outcome {
                Ok(Answered::Completion(response)) => Ok(response.clone()),
                Ok(_) => Err(ErrorReport::new(RigErrorKind::Internal, "not a completion")),
                Err(report) => Err(report.clone()),
            });
        }
        OutcomeAction::proceed()
    }

    /// A call to a tool that does not exist gets an error answer, so the model can correct
    /// itself on its next turn; rig's default would end the run.
    async fn on_invalid_tool_call(
        &self,
        _ctx: &HookContext,
        event: &InvalidToolCallContext,
    ) -> Option<InvalidToolCallAction> {
        match &event.reason {
            InvalidToolCallReason::UnknownTool => Some(InvalidToolCallAction::skip(format!(
                "{{\"error\": \"unknown tool `{}`; the tools are {}\"}}",
                event.tool_name,
                event.available_tools.join(", ")
            ))),
            _ => None,
        }
    }
}

impl Engine<'_> {
    /// Runs the agent on `message` after `history`. Returning `Break` from `on_event` stops
    /// it; every turn's trace row is stored, also when the run fails.
    pub fn run(
        &self,
        message: String,
        history: Vec<Message>,
        add_tools: impl FnOnce(AgentBuilder) -> AgentBuilder,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<Finished, AgentError> {
        let span = step_span(self.trace);
        let _entered = span.enter();
        let turns: Turns = Arc::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| AgentError::Loop("cannot start the runtime"))?;
        let ended = runtime.block_on(self.drive(message, history, add_tools, on_event, &turns));
        // Either way a stopped run's connection closes before the rows are written.
        if lock(&turns)
            .last()
            .is_some_and(|turn| turn.outcome.is_none())
        {
            // Ended during a model call: dropping would wait for a slow name lookup.
            runtime.shutdown_background();
        } else {
            // A tool may still be running: wait, so it never works on after the run.
            drop(runtime);
        }
        self.store_traces(&turns, &ended)?;
        match ended {
            Ended::Done(text) => {
                let turns = lock(&turns).len();
                Ok(Finished { text, turns })
            }
            Ended::Failed(error) => Err(error),
        }
    }

    async fn drive(
        &self,
        message: String,
        history: Vec<Message>,
        add_tools: impl FnOnce(AgentBuilder) -> AgentBuilder,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
        turns: &Turns,
    ) -> Ended {
        let tag = CallTag {
            prompt_version: Some(self.prompt_version.to_string()),
            scope: self.scope.clone(),
        };
        let model = match self.provider.rig_model(&self.role.model, tag) {
            Ok(model) => model,
            Err(source) => return failed_call(source),
        };
        let mut builder = AgentBuilder::new(model)
            .preamble(self.prompt)
            .max_tokens(u64::from(self.role.max_tokens));
        if !self.role.extra.is_empty() {
            builder = builder.additional_params(serde_json::Value::Object(self.role.extra.clone()));
        }
        let agent = add_tools(builder)
            .add_hook(TraceHook {
                provider: self.provider.clone(),
                turns: turns.clone(),
            })
            .build();
        let mut runner = agent.prompt(message).max_turns(MAX_TURNS);
        // Only when there is some: an empty history must send the same request as before,
        // or every recorded cassette key changes.
        if !history.is_empty() {
            runner = runner.history(history);
        }
        let mut stream = runner.stream();
        let idle = Duration::from_secs(self.role.timeout_secs);

        loop {
            let next = tokio::time::timeout(idle, stream.next());
            let item = match self.provider.unless_stopped(next).await {
                None => return Ended::Failed(AgentError::Cancelled),
                Some(Err(_elapsed)) => return failed_call(ProviderError::Timeout),
                Some(Ok(None)) => return Ended::Failed(AgentError::Loop("no final answer")),
                Some(Ok(Some(item))) => item,
            };
            let tool_name;
            let text;
            let mut argument_chars = 0;
            let event = match item {
                Ok(MultiTurnStreamItem::FinalResponse(response)) => {
                    return match lock(turns).last().and_then(|turn| turn.outcome.clone()) {
                        Some(Ok(reply)) if is_cut_off(&reply) => Ended::Failed(AgentError::CutOff),
                        _ => Ended::Done(response.output().to_string()),
                    };
                }
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(event))) => match event {
                    StreamEvent::Text { text: piece, .. } => {
                        text = piece;
                        AgentEvent::Text(&text)
                    }
                    StreamEvent::Start {
                        kind: PartKind::ToolCall,
                        name: Some(name),
                        ..
                    } => {
                        tool_name = name;
                        AgentEvent::ToolCall(tool_name.as_str())
                    }
                    // Sent so the stop button is checked while a tool call streams.
                    StreamEvent::Arguments { json, .. } => {
                        argument_chars = json.chars().count();
                        AgentEvent::Text("")
                    }
                    StreamEvent::Start { .. } => AgentEvent::Text(""),
                    _ => continue,
                },
                Ok(_) => continue,
                Err(error) => return Ended::Failed(run_error(error)),
            };
            if let Some(turn) = lock(turns).last_mut() {
                if turn.ttft_ms.is_none() {
                    turn.ttft_ms = Some(elapsed_ms(turn.started));
                }
                if let AgentEvent::Text(piece) | AgentEvent::ToolCall(piece) = event {
                    turn.written_chars += piece.chars().count() + argument_chars;
                }
            }
            if on_event(event).is_break() {
                // Dropping the stream (when this returns) closes the connection.
                return Ended::Failed(AgentError::Cancelled);
            }
        }
    }

    /// One trace row per turn. A turn with no answer of its own is the one the run's
    /// error ended.
    fn store_traces(&self, turns: &Turns, ended: &Ended) -> Result<(), AgentError> {
        let mut request = ChatRequest::new(self.role.model.clone(), Vec::new());
        request.max_tokens = Some(self.role.max_tokens);
        request.prompt_version = Some(self.prompt_version.to_string());
        for turn in lock(turns).iter() {
            let outcome = match &turn.outcome {
                Some(Ok(reply)) => chat_response(reply, &request, turn.latency_ms, turn.ttft_ms),
                Some(Err(report)) => Err(report_error(report, ended)),
                None => Err(unanswered_error(turn, ended)),
            };
            self.provider.tell_after_call(&request, &outcome);
            let measured_ms = elapsed_ms(turn.started);
            let record = call_record(
                self.provider.name(),
                &request,
                &outcome,
                self.trace,
                self.pricing,
                measured_ms,
            );
            let span = tracing::info_span!(
                "model_call",
                model = request.model.as_str(),
                fallback_level = 0,
                call_id = record.call_id()
            );
            // Labels only: an error's text may quote the request, so it is never logged.
            span.in_scope(|| {
                tracing::info!(
                    error_kind = record.error_kind.as_str(),
                    http_status = record.http_status,
                    latency_ms = record.latency_ms,
                    "model call finished"
                );
            });
            self.db.insert_trace(&record)?;
        }
        Ok(())
    }
}

/// How the run ended, before its trace rows are written.
enum Ended {
    Done(String),
    Failed(AgentError),
}

fn failed_call(source: ProviderError) -> Ended {
    Ended::Failed(provider_error(source))
}

fn provider_error(source: ProviderError) -> AgentError {
    match source {
        ProviderError::Cancelled { .. } => AgentError::Cancelled,
        error @ ProviderError::ReplayMiss { .. } => AgentError::ReplayMiss(error),
        source => {
            let kind = crate::provider::error_kind(&Err(source.clone()), false);
            AgentError::Provider { kind, source }
        }
    }
}

/// rig's error for the run, as ours.
fn run_error(error: PromptError) -> AgentError {
    match error {
        PromptError::MaxTurns { .. } => AgentError::TurnLimit,
        PromptError::Cancelled { .. } => AgentError::Cancelled,
        PromptError::Provider(error) => provider_error(map_error(error)),
        PromptError::Report(report) => provider_error(error_from_report(&report)),
        _ => AgentError::Loop("rig error"),
    }
}

/// A failed turn's error, as far as rig's report tells it. Its text may quote the
/// request, so only the kind and status are kept.
fn error_from_report(report: &ErrorReport) -> ProviderError {
    // rig keeps our transports' own errors only as text inside the report.
    let texts = || std::iter::once(&report.message).chain(&report.source_chain);
    if texts().any(|text| text.contains(REPLAY_MISS_MARK)) {
        return ProviderError::ReplayMiss {
            cassette: String::new(),
            reason: "no cassette".to_string(),
        };
    }
    match (report.kind, report.http_status) {
        _ if texts().any(|text| text.contains(MOCK_TIMEOUT_MARK)) => ProviderError::Timeout,
        (_, Some(status)) => ProviderError::Http {
            status,
            message: format!("status {status}"),
        },
        (RigErrorKind::Timeout, None) => ProviderError::Timeout,
        (RigErrorKind::Cancelled, None) => ProviderError::Cancelled {
            usage: Usage::default(),
            latency_ms: 0,
        },
        _ => ProviderError::Network("the agent model call failed".to_string()),
    }
}

/// Fixed text in every `transport::ReplayMissed` and `transport::MockTimeout` message.
const REPLAY_MISS_MARK: &str = "replay: ";
const MOCK_TIMEOUT_MARK: &str = "the mock timed out";

fn report_error(report: &ErrorReport, ended: &Ended) -> ProviderError {
    match ended {
        Ended::Failed(AgentError::ReplayMiss(error)) => error.clone(),
        Ended::Failed(AgentError::Provider { source, .. }) => source.clone(),
        _ => error_from_report(report),
    }
}

/// The error for a turn that never got its answer: the run ended while it was on.
fn unanswered_error(turn: &Turn, ended: &Ended) -> ProviderError {
    match ended {
        Ended::Failed(AgentError::ReplayMiss(error)) => error.clone(),
        Ended::Failed(AgentError::Provider { source, .. }) => source.clone(),
        Ended::Failed(AgentError::Cancelled) => ProviderError::Cancelled {
            usage: estimated_usage(turn),
            latency_ms: elapsed_ms(turn.started),
        },
        _ => ProviderError::Network("the agent run ended during this call".to_string()),
    }
}

/// A rough guess, as the server sends no usage for a stopped turn: the size of the messages
/// and tools that were sent, and of the text and tool calls that came back.
fn estimated_usage(turn: &Turn) -> Usage {
    let Some(request) = &turn.request else {
        return Usage::default();
    };
    let sent = serde_json::to_string(&(&request.chat_history, &request.tools)).unwrap_or_default();
    Usage {
        input_tokens: tokens_for(sent.chars().count()),
        output_tokens: tokens_for(turn.written_chars),
        estimated: true,
    }
}

fn is_cut_off(reply: &CompletionResponse) -> bool {
    matches!(
        reply.finish_reason(),
        Some(rig_core::completion::FinishReason::Length)
    )
}

#[cfg(test)]
mod tests;
