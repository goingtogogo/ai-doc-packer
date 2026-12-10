//! A model call's log line must sit inside its step's span, with the step, model and
//! fallback level on it (spec §9).
//!
//! A separate test binary with one test. Tracing caches, once per process, whether each
//! span or event is wanted. With only one subscriber alive, it asks whatever subscriber
//! the registering thread has, so a parallel test with no subscriber that reached
//! `traced_chat` first cached "never", and this test then saw no lines at all.
//! A per-thread subscriber (`with_default`) did not prevent that; a process of its own does.

use std::io::Write;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use aidm_core::pricing::Pricing;
use aidm_core::provider::{
    ChatRequest, ChatResponse, FinishReason, Message, MockProvider, MockStep, Usage,
};
use aidm_core::telemetry::{Step, TraceContext, step_span, traced_chat};

/// Collects everything the subscriber writes, so the test can search it.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_model_call_span_nests_inside_the_step_span() {
    let logs = CapturedLogs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();

    let context = TraceContext::new_run(Step::Classify).with_fallback_level(2);
    let provider = MockProvider::new(vec![MockStep::Reply(ChatResponse {
        content: "hi".into(),
        tool_calls: Vec::new(),
        usage: Usage {
            input_tokens: 1,
            output_tokens: 1,
            estimated: false,
        },
        finish_reason: FinishReason::Stop,
        latency_ms: 42,
        ttft_ms: Some(7),
    })]);
    let request = ChatRequest::new("MiniMaxAI/MiniMax-M3.1-Flash", vec![Message::user("hello")]);
    let pricing = Pricing::bundled().unwrap();

    // Scoped, not global, so nothing outlives the test; safe here as no other test runs.
    tracing::subscriber::with_default(subscriber, || {
        let _step = step_span(&context).entered();
        let _ = traced_chat(
            &provider,
            &request,
            &mut |_| ControlFlow::Continue(()),
            &context,
            &pricing,
        );
    });

    let written = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    let line = written
        .lines()
        .find(|line| line.contains("model call finished"))
        .unwrap_or_else(|| panic!("no model call line in:\n{written}"));
    let step_at = line.find("step{").expect(line);
    let call_at = line.find("}:model_call{").expect(line);
    assert!(step_at < call_at, "{line}");
    assert!(line.contains("step=\"classify\""), "{line}");
    assert!(line.contains("fallback_level=2"), "{line}");
    assert!(
        line.contains("model=\"MiniMaxAI/MiniMax-M3.1-Flash\""),
        "{line}"
    );
    assert_eq!(line.matches("step{").count(), 1, "{line}");
}
