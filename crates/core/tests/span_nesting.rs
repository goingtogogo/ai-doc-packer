//! A model call's log line sits in its step's span (spec §9). Own binary: tracing caches
//! per process whether a span is wanted, so another test could hide every line.

use std::io::Write;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::{
    ChatRequest, ChatResponse, FinishReason, Message, MockProvider, MockStep, Provider, Usage,
};
use doc_packer_core::telemetry::{Step, TraceContext, step_span, traced_chat};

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
    let request = ChatRequest::new(
        "deepseek-ai/DeepSeek-V4.1-Flash-1017",
        vec![Message::user("hello")],
    );
    let pricing = Pricing::bundled().unwrap();

    // Scoped, not global, so nothing outlives the test; safe here as no other test runs.
    tracing::subscriber::with_default(subscriber, || {
        let _step = step_span(&context).entered();
        let _ = traced_chat(
            &Provider::mock(&provider),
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
        line.contains("model=\"deepseek-ai/DeepSeek-V4.1-Flash-1017\""),
        "{line}"
    );
    assert_eq!(line.matches("step{").count(), 1, "{line}");
}
