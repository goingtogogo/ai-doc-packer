//! No request or reply body may ever reach the logs: bodies hold document text (spec §11).
//! The async-openai crate logs a 5xx body and any body or stream event it fails to parse;
//! the provider's transport must keep both from happening.
//!
//! A separate test binary with one test, so a global subscriber sees every log line.
//! (A per-thread subscriber missed lines when other tests ran in parallel.)

use std::io::Write;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use aidm_core::provider::{ApiKey, ChatRequest, LlmProvider, Message, OpenAiProvider};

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
fn no_body_ever_reaches_the_logs() {
    let logs = CapturedLogs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let key = ApiKey::new("test-key-not-real").unwrap();
    let request = ChatRequest::new("m", vec![Message::user("hi")]);
    let json = "application/json";
    let sse = "text/event-stream";
    for (status, content_type, body) in [
        (500, json, "SECRET in a 5xx"),
        (502, json, r#"{"error": {"message": "SECRET in JSON"}}"#),
        (400, json, "SECRET in a 4xx"),
        (200, json, "SECRET in a 2xx"),
        (200, json, r#"{"choices": "SECRET wrong shape"}"#),
        // In a stream: an event that is not JSON, one in the wrong shape, and one that
        // is cut off by the end of the body.
        (200, sse, "data: SECRET not json\n\ndata: [DONE]\n\n"),
        (200, sse, "data: {\"choices\": \"SECRET wrong shape\"}\n\n"),
        (
            200,
            sse,
            "data: {\"choices\": [{\"delta\": {\"content\": \"SECRET cut",
        ),
    ] {
        let mut server = mockito::Server::new();
        server
            .mock("POST", "/v1/chat/completions")
            .with_status(status)
            .with_header("content-type", content_type)
            .with_body(body)
            .create();
        let provider = OpenAiProvider::new(&format!("{}/v1", server.url()), &key).unwrap();
        let outcome = provider.chat(&request, &mut |_| ControlFlow::Continue(()));
        // Error messages go back to the caller; only the logs are checked here.
        assert!(outcome.is_err(), "{status}: {outcome:?}");
    }

    let written = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    // Proves the capture works, so a pass below means something.
    assert!(written.contains("hyper"), "nothing was captured");
    assert!(!written.contains("SECRET"), "{written}");
}
