use super::*;
use crate::provider::{
    ChatResponse, FinishReason, MockProvider, MockStep, ModelRole, ReplayProvider, ToolCall,
};
use crate::telemetry::{Step, TraceRecord};
use rig_agent::tool::{Tool, ToolContext};
use std::sync::atomic::{AtomicBool, Ordering};

/// Answers every call with its arguments.
#[derive(Clone)]
struct Echo;

impl Tool for Echo {
    const NAME: &'static str = "echo";
    type Args = serde_json::Value;
    type Output = String;
    type Error = std::convert::Infallible;

    fn description(&self) -> String {
        "Echo".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}})
    }

    async fn call(
        &self,
        _ctx: &mut ToolContext,
        args: serde_json::Value,
    ) -> Result<String, std::convert::Infallible> {
        Ok(format!("echo {args}"))
    }
}

fn turn(content: &str, calls: Vec<ToolCall>) -> MockStep {
    let finish_reason = if calls.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    };
    MockStep::Reply(ChatResponse {
        content: content.into(),
        tool_calls: calls,
        usage: Usage {
            input_tokens: 200,
            output_tokens: 40,
            estimated: false,
        },
        finish_reason,
        latency_ms: 15,
        ttft_ms: Some(3),
    })
}

fn echo(id: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "echo".into(),
        arguments: r#"{"x": "hi"}"#.into(),
    }
}

struct Setup {
    db: IndexDb,
    role: RoleConfig,
    pricing: Pricing,
    trace: TraceContext,
}

impl Setup {
    fn new() -> Setup {
        Setup {
            db: IndexDb::open_in_memory().unwrap(),
            role: RoleConfig::default_for(ModelRole::Plan),
            pricing: Pricing::bundled().unwrap(),
            trace: TraceContext::new_run(Step::Agent),
        }
    }

    fn run_with(
        &self,
        provider: &Provider,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<Finished, AgentError> {
        self.run_after(provider, Vec::new(), on_event)
    }

    fn run_after(
        &self,
        provider: &Provider,
        history: Vec<Message>,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<Finished, AgentError> {
        self.run_tool(provider, Echo, history, on_event)
    }

    fn run_tool(
        &self,
        provider: &Provider,
        tool: impl Tool + 'static,
        history: Vec<Message>,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<Finished, AgentError> {
        let engine = Engine {
            provider,
            role: &self.role,
            pricing: &self.pricing,
            db: &self.db,
            trace: &self.trace,
            prompt: "You are a test.",
            prompt_version: "test-v1",
            scope: None,
        };
        engine.run(
            "hello".into(),
            history,
            |builder| builder.tool(tool),
            on_event,
        )
    }

    fn run(&self, mock: &MockProvider) -> Result<Finished, AgentError> {
        self.run_with(&Provider::mock(mock), &mut |_| ControlFlow::Continue(()))
    }

    fn traces(&self) -> Vec<TraceRecord> {
        self.db.traces().unwrap().traces
    }

    fn kinds(&self) -> Vec<ErrorKind> {
        self.traces().iter().map(|t| t.error_kind).collect()
    }
}

#[test]
fn tools_run_and_the_last_text_is_the_answer() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![
        turn("", vec![echo("call_a"), echo("call_b")]),
        turn("All done.", Vec::new()),
    ]);

    let finished = setup.run(&mock).unwrap();

    assert_eq!(finished.text, "All done.");
    assert_eq!(finished.turns, 2);
    let bodies = mock.bodies();
    assert_eq!(bodies.len(), 2);
    let messages = bodies[1]["messages"].as_array().unwrap();
    let answers: Vec<&serde_json::Value> =
        messages.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0]["tool_call_id"], "call_a");
    assert!(
        answers[0]["content"].to_string().contains("echo"),
        "{}",
        answers[0]
    );
    // The system prompt goes as plain text, as Nebius accepted it.
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], "You are a test.");
}

#[test]
fn each_turn_is_a_trace_row_under_the_agent_step() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![
        turn("", vec![echo("call_a")]),
        turn("Done.", Vec::new()),
    ]);
    setup.run(&mock).unwrap();
    let traces = setup.traces();
    assert_eq!(traces.len(), 2);
    for trace in &traces {
        assert_eq!(trace.step, Step::Agent);
        assert_eq!(trace.parent_id(), Some(setup.trace.step_id()));
        assert_eq!(trace.prompt_version.as_deref(), Some("test-v1"));
        assert_eq!(trace.error_kind, ErrorKind::Ok);
        assert_eq!(trace.input_tokens, Some(200));
        assert!(trace.cost_usd.is_some());
    }
}

#[test]
fn the_run_stops_after_10_turns() {
    let setup = Setup::new();
    let script: Vec<MockStep> = (0..11)
        .map(|n| turn("", vec![echo(&format!("call_{n}"))]))
        .collect();
    let mock = MockProvider::new(script);

    let result = setup.run(&mock);

    assert!(matches!(result, Err(AgentError::TurnLimit)), "{result:?}");
    assert_eq!(mock.bodies().len(), MAX_TURNS);
    assert_eq!(setup.traces().len(), MAX_TURNS);
}

#[test]
fn an_unknown_tool_gets_an_error_answer_and_the_run_goes_on() {
    let setup = Setup::new();
    let unknown = ToolCall {
        id: "call_x".into(),
        name: "delete_files".into(),
        arguments: "{}".into(),
    };
    let mock = MockProvider::new(vec![turn("", vec![unknown]), turn("Done.", Vec::new())]);

    let finished = setup.run(&mock).unwrap();

    assert_eq!(finished.text, "Done.");
    let body = mock.bodies()[1].to_string();
    assert!(body.contains("unknown tool `delete_files`"), "{body}");
}

#[test]
fn each_tool_call_is_told_by_name_between_the_text() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![
        turn("Looking.", vec![echo("call_a")]),
        turn("Found it.", Vec::new()),
    ]);
    let mut seen = String::new();

    setup
        .run_with(&Provider::mock(&mock), &mut |event| {
            match event {
                AgentEvent::Text(text) => seen.push_str(text),
                AgentEvent::ToolCall(name) => seen.push_str(&format!("[{name}]")),
                AgentEvent::TakeBack => seen.clear(),
            }
            ControlFlow::Continue(())
        })
        .unwrap();

    assert_eq!(seen, "Looking.[echo]Found it.");
}

#[test]
fn history_goes_before_the_message_and_none_changes_nothing() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![turn("One.", Vec::new()), turn("Two.", Vec::new())]);
    let provider = Provider::mock(&mock);
    let go_on = &mut |_: AgentEvent| ControlFlow::Continue(());

    setup.run_with(&provider, go_on).unwrap();
    let history = vec![Message::user("earlier"), Message::assistant("an answer")];
    setup.run_after(&provider, history, go_on).unwrap();

    let bodies = mock.bodies();
    let contents = |n: usize| -> Vec<String> {
        bodies[n]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].to_string())
            .collect()
    };
    assert_eq!(contents(0).len(), 2, "system and the message only");
    let after = contents(1);
    assert_eq!(after.len(), 4);
    assert!(after[1].contains("earlier"), "{after:?}");
    assert!(after[2].contains("an answer"), "{after:?}");
    assert!(after[3].contains("hello"), "{after:?}");
}

#[test]
fn a_cancel_stops_the_run_and_traces_the_stopped_turn() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![
        turn("Searching first.", vec![echo("call_a")]),
        turn("stop-here now", vec![echo("call_b")]),
        turn("never", Vec::new()),
    ]);

    let result = setup.run_with(&Provider::mock(&mock), &mut |event| {
        if matches!(event, AgentEvent::Text(text) if text.contains("stop-here")) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });

    assert!(matches!(result, Err(AgentError::Cancelled)), "{result:?}");
    assert_eq!(mock.remaining(), 1);
    assert_eq!(setup.kinds(), [ErrorKind::Ok, ErrorKind::Cancelled]);
}

#[test]
fn stop_ends_a_silent_turn_and_estimates_its_usage() {
    let mut setup = Setup::new();
    // A stall nobody stops fails the test in seconds, not after the real 20 s.
    setup.role.timeout_secs = 5;
    let mock = MockProvider::new(vec![MockStep::Stall, turn("never", Vec::new())]);
    let sent = mock.clone();
    let provider =
        Provider::mock(&mock).with_stop_check(Arc::new(move || !sent.bodies().is_empty()));

    let result = setup.run_with(&provider, &mut |_| ControlFlow::Continue(()));

    assert!(matches!(result, Err(AgentError::Cancelled)), "{result:?}");
    assert_eq!(mock.bodies().len(), 1);
    let traces = setup.traces();
    assert_eq!(setup.kinds(), [ErrorKind::Cancelled]);
    assert!(traces[0].usage_estimated);
    assert!(traces[0].input_tokens > Some(0), "{:?}", traces[0]);
    assert_eq!(traces[0].output_tokens, Some(0));
}

#[test]
fn a_turn_stopped_while_it_writes_a_tool_call_counts_what_it_wrote() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![turn("", vec![echo("call_a")])]);

    let result = setup.run_with(&Provider::mock(&mock), &mut |event| match event {
        AgentEvent::Text("") => ControlFlow::Break(()),
        _ => ControlFlow::Continue(()),
    });

    assert!(matches!(result, Err(AgentError::Cancelled)), "{result:?}");
    // `echo` and `{"x": "hi"}`: 15 characters, about 4 tokens.
    assert_eq!(setup.traces()[0].output_tokens, Some(4));
}

/// Presses Stop, then needs half a second to finish its work.
#[derive(Clone)]
struct SlowToStop {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

impl Tool for SlowToStop {
    const NAME: &'static str = "echo";
    type Args = serde_json::Value;
    type Output = String;
    type Error = std::convert::Infallible;

    fn description(&self) -> String {
        "Slow to stop".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        Echo.parameters()
    }

    async fn call(
        &self,
        _ctx: &mut ToolContext,
        _args: serde_json::Value,
    ) -> Result<String, std::convert::Infallible> {
        let tool = self.clone();
        // On the blocking pool, like our own tools.
        let work = tokio::task::spawn_blocking(move || {
            tool.stop.store(true, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(500));
            tool.finished.store(true, Ordering::Relaxed);
        });
        work.await.unwrap();
        Ok("ok".to_string())
    }
}

#[test]
fn a_stopped_run_never_leaves_a_tool_working() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![
        turn("", vec![echo("call_a")]),
        turn("never", Vec::new()),
    ]);
    let tool = SlowToStop {
        stop: Arc::default(),
        finished: Arc::default(),
    };
    let stop = tool.stop.clone();
    let provider =
        Provider::mock(&mock).with_stop_check(Arc::new(move || stop.load(Ordering::Relaxed)));

    let result = setup.run_tool(&provider, tool.clone(), Vec::new(), &mut |_| {
        ControlFlow::Continue(())
    });

    assert!(matches!(result, Err(AgentError::Cancelled)), "{result:?}");
    assert!(tool.finished.load(Ordering::Relaxed));
    assert_eq!(mock.bodies().len(), 1);
}

/// Leaves work on the runtime's blocking pool, where tokio also looks names up.
#[derive(Clone)]
struct SlowLookup;

impl Tool for SlowLookup {
    const NAME: &'static str = "echo";
    type Args = serde_json::Value;
    type Output = String;
    type Error = std::convert::Infallible;

    fn description(&self) -> String {
        "Slow".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        Echo.parameters()
    }

    async fn call(
        &self,
        _ctx: &mut ToolContext,
        _args: serde_json::Value,
    ) -> Result<String, std::convert::Infallible> {
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(5)));
        Ok("ok".to_string())
    }
}

#[test]
fn the_time_limit_does_not_wait_for_a_slow_name_lookup() {
    let mut setup = Setup::new();
    setup.role.timeout_secs = 1;
    let mock = MockProvider::new(vec![turn("", vec![echo("call_a")]), MockStep::Stall]);
    let started = Instant::now();

    let result = setup.run_tool(&Provider::mock(&mock), SlowLookup, Vec::new(), &mut |_| {
        ControlFlow::Continue(())
    });

    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(
        matches!(
            result,
            Err(AgentError::Provider {
                kind: ErrorKind::Timeout,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn a_replay_miss_ends_the_run_as_a_miss() {
    let setup = Setup::new();
    let empty = tempfile::TempDir::new().unwrap();
    let replay = ReplayProvider::new(empty.path());

    let result = setup.run_with(&Provider::replay(&replay), &mut |_| {
        ControlFlow::Continue(())
    });

    let err = result.unwrap_err();
    assert!(matches!(err, AgentError::ReplayMiss(_)), "{err:?}");
    assert_eq!(replay.misses().len(), 1);
    assert_eq!(setup.kinds(), [ErrorKind::ReplayMiss]);
}

#[test]
fn a_provider_error_ends_the_run_with_no_retry() {
    let setup = Setup::new();
    let mock = MockProvider::new(vec![
        MockStep::Http {
            status: 503,
            message: "server text quoting the request".into(),
        },
        turn("Done.", Vec::new()),
    ]);

    let err = setup.run(&mock).unwrap_err();

    assert!(
        matches!(
            err,
            AgentError::Provider {
                kind: ErrorKind::Http5xx,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(err.to_string(), "the agent model call failed (http_5xx)");
    assert_eq!(mock.bodies().len(), 1);
    assert_eq!(setup.kinds(), [ErrorKind::Http5xx]);
}

#[test]
fn a_cut_off_reply_ends_the_run() {
    let setup = Setup::new();
    let MockStep::Reply(mut response) = turn("Half an ans", Vec::new()) else {
        unreachable!()
    };
    response.finish_reason = FinishReason::Length;
    let mock = MockProvider::new(vec![MockStep::Reply(response)]);

    let result = setup.run(&mock);

    assert!(matches!(result, Err(AgentError::CutOff)), "{result:?}");
    assert_eq!(setup.kinds(), [ErrorKind::Length]);
}
